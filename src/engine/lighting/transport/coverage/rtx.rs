//! Bounded production base-stencil batches for the optional hardware solver.
//! Coverage weights, refinement decisions and accumulation order are shared
//! with the CPU path. Fine stencils and directional light still run on CPU.

use std::sync::atomic::Ordering;
use std::time::Instant;

use super::super::rtx_bake::{self, RayDecision, RtxBakeReport, device::HardwareQueries};
use super::super::{FiniteShadowRay, MAX_TRANSPORT_WORKERS};
use super::{
    AtomicBool, DirectSample, Footprint, FootprintPass, LightmapFailure, TransportReceiver,
    integrate_stencil, stencil_offset,
};

const TILE_RECEIVERS: usize = 128;
const MAX_EMITTERS: usize = 24;

struct Segment {
    from: [f32; 3],
    to: [f32; 3],
    prepared: Option<FiniteShadowRay>,
}

#[derive(Default)]
struct Entry<'a> {
    footprint: Option<Footprint<'a>>,
    samples: Vec<TransportReceiver>,
    segments: Vec<Segment>,
    first: usize,
    result: DirectSample,
    consistent: bool,
    unsupported_material_rays: usize,
    cpu_fallbacks: usize,
    cpu_miss_rechecks: usize,
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

pub(super) fn solve(
    pass: &FootprintPass<'_>,
    workers: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<DirectSample>>, LightmapFailure> {
    if !pass.global || pass.taps < 3 || pass.emitters.is_empty() {
        return Ok(None);
    }
    let Some(mut report) = rtx_bake::request() else {
        return Ok(None);
    };
    let started = Instant::now();
    let result = solve_batches(pass, workers, cancel, &mut report);
    report.base_direct_ms = elapsed_ms(started);
    match result {
        Ok(refined) => {
            let all_rays = refined
                .iter()
                .fold(0_usize, |total, sample| total.saturating_add(sample.rays));
            report.finish(all_rays);
            rtx_bake::record(report);
            Ok(Some(refined))
        }
        Err(reason) if is_cancelled(cancel) => {
            report.fallback(reason);
            rtx_bake::record(report);
            Err(LightmapFailure::FillSize)
        }
        Err(reason) => {
            crate::engine::logging::warn(format_args!(
                "[bake-rtx] Full base-direct visibility is using CPU: {reason}"
            ));
            report.fallback(reason);
            rtx_bake::record(report);
            Ok(None)
        }
    }
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

fn solve_batches(
    pass: &FootprintPass<'_>,
    workers: usize,
    cancel: Option<&AtomicBool>,
    report: &mut RtxBakeReport,
) -> Result<Vec<DirectSample>, String> {
    if pass.emitters.len() > MAX_EMITTERS {
        return Err("base layer exceeds the RTX stencil emitter budget".into());
    }
    let executor = crate::engine::runtime_work::RuntimeWork::new(
        workers.clamp(1, MAX_TRANSPORT_WORKERS.min(8)),
    )?;
    let device = HardwareQueries::new(pass.scene, report)?;
    let unchecked_device = report.unchecked.then_some(&device);
    let work = crate::engine::progress::Work::current(pass.receivers.len());
    let mut result = Vec::with_capacity(pass.receivers.len());
    for first in (0..pass.receivers.len()).step_by(TILE_RECEIVERS) {
        if is_cancelled(cancel) {
            return Err("RTX direct pass interrupted".into());
        }
        let plan_started = Instant::now();
        let mut entries: Vec<_> = (0..pass
            .receivers
            .len()
            .saturating_sub(first)
            .min(TILE_RECEIVERS))
            .map(|local| Entry {
                footprint: pass.footprint(first.saturating_add(local)),
                ..Entry::default()
            })
            .collect();
        executor.for_each_mut(&mut entries, 16, |entry| {
            if !is_cancelled(cancel) {
                entry.plan(pass, unchecked_device);
            }
        });
        let mut rays = Vec::new();
        for entry in &mut entries {
            entry.first = rays.len();
            rays.extend(entry.segments.iter().map(|segment| segment.prepared));
            report.unsupported_material_rays = report
                .unsupported_material_rays
                .saturating_add(entry.unsupported_material_rays);
        }
        report.stencil_plan_ms += elapsed_ms(plan_started);
        let decisions = device.trace(pass.scene, &rays, &executor, report, cancel)?;
        if decisions.len() != rays.len() {
            return Err("incomplete hardware shadow batch".into());
        }
        let apply_started = Instant::now();
        executor.for_each_mut(&mut entries, 16, |entry| {
            if !is_cancelled(cancel) {
                entry.apply(pass, &decisions);
            }
        });
        if is_cancelled(cancel) {
            return Err("RTX direct pass interrupted".into());
        }
        if entries.iter().any(|entry| !entry.consistent) {
            return Err("base stencil shadow plan disagreed with exact CPU sample order".into());
        }
        for entry in &entries {
            report.query_cpu_fallbacks = report
                .query_cpu_fallbacks
                .saturating_add(entry.cpu_fallbacks);
            report.duplicate_cpu_rays = report
                .duplicate_cpu_rays
                .saturating_add(entry.cpu_miss_rechecks);
        }
        work.advance(entries.len());
        result.extend(entries.into_iter().map(|entry| entry.result));
        report.stencil_apply_ms += elapsed_ms(apply_started);
    }
    work.finish();
    Ok(result)
}

fn same_point(a: [f32; 3], b: [f32; 3]) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

impl Entry<'_> {
    fn plan(&mut self, pass: &FootprintPass<'_>, unchecked_device: Option<&HardwareQueries>) {
        match self.footprint {
            None => {}
            Some(Footprint::Point(receiver)) => self.samples.push(*receiver),
            Some(Footprint::Area {
                domain,
                receiver,
                point,
            }) => {
                let mut intervals = Vec::with_capacity(8);
                let axis = pass.base_axis();
                for v in 0..axis {
                    for u in 0..axis {
                        let sample = pass.footprint_receiver(
                            domain,
                            receiver,
                            point,
                            stencil_offset(u, axis, domain.pitch),
                            stencil_offset(v, axis, domain.pitch),
                            &mut intervals,
                        );
                        self.samples.push(sample);
                    }
                }
            }
        }
        for sample in &self.samples {
            pass.scene
                .for_local_shadow_segments(sample, pass.emitters, pass.taps, |a, b| {
                    let prepared = FiniteShadowRay::between(a, b).filter(|&ray| {
                        let unsupported = unchecked_device
                            .is_some_and(|device| device.needs_material_fallback(ray));
                        if unsupported {
                            self.unsupported_material_rays =
                                self.unsupported_material_rays.saturating_add(1);
                        }
                        !unsupported
                    });
                    self.segments.push(Segment {
                        from: a,
                        to: b,
                        prepared,
                    });
                });
        }
    }

    fn apply(&mut self, pass: &FootprintPass<'_>, decisions: &[RayDecision]) {
        self.consistent = true;
        let Some(footprint) = self.footprint else {
            return;
        };
        let Some(entry_decisions) =
            decisions.get(self.first..self.first.saturating_add(self.segments.len()))
        else {
            self.consistent = false;
            return;
        };
        let mut ordered = self.segments.iter().zip(entry_decisions);
        let mut samples = self.samples.iter();
        let mut consistent = true;
        let mut next_sample = || -> DirectSample {
            let Some(sample) = samples.next() else {
                consistent = false;
                return DirectSample::default();
            };
            let mut throughput = |a, b| {
                let Some((segment, &decision)) = ordered.next() else {
                    consistent = false;
                    return 0.0;
                };
                if !same_point(segment.from, a) || !same_point(segment.to, b) {
                    consistent = false;
                    return 0.0;
                }
                match decision {
                    RayDecision::Blocked => 0.0,
                    RayDecision::Visible => 1.0,
                    RayDecision::Cpu | RayDecision::CheckMissOnCpu => {
                        self.cpu_fallbacks = self.cpu_fallbacks.saturating_add(1);
                        if matches!(decision, RayDecision::CheckMissOnCpu) {
                            self.cpu_miss_rechecks = self.cpu_miss_rechecks.saturating_add(1);
                        }
                        pass.scene.transmittance(a, b)
                    }
                }
            };
            pass.scene.direct_sample_with(
                sample,
                pass.emitters,
                pass.global,
                pass.taps,
                &mut throughput,
            )
        };
        self.result = match footprint {
            Footprint::Point(_) => next_sample(),
            Footprint::Area {
                domain,
                receiver,
                point,
            } => {
                let (base, edge) = integrate_stencil(pass.base_axis(), |_, _| next_sample());
                pass.refine_area(
                    domain,
                    receiver,
                    point,
                    &mut Vec::with_capacity(8),
                    base,
                    edge,
                )
            }
        };
        self.consistent = consistent && samples.next().is_none() && ordered.next().is_none();
    }
}
