//! Bounded production base-stencil batches for the optional hardware solver.
//! Coverage weights, refinement decisions and accumulation order are shared
//! with the CPU path. Fine stencils and directional light still run on CPU.

use std::sync::atomic::Ordering;

use super::super::rtx_bake::{self, RtxBakeReport, device::HardwareQueries};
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
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

pub(super) fn solve(
    pass: &FootprintPass<'_>,
    workers: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<DirectSample>>, LightmapFailure> {
    if !rtx_bake::requested() || !pass.global || pass.taps < 3 || pass.emitters.is_empty() {
        return Ok(None);
    }
    let mut report = RtxBakeReport::default();
    let result = solve_batches(pass, workers, cancel, &mut report);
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
    let work = crate::engine::progress::Work::current(pass.receivers.len());
    let mut result = Vec::with_capacity(pass.receivers.len());
    for first in (0..pass.receivers.len()).step_by(TILE_RECEIVERS) {
        if is_cancelled(cancel) {
            return Err("RTX direct pass interrupted".into());
        }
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
                entry.plan(pass);
            }
        });
        let mut rays = Vec::new();
        for entry in &mut entries {
            entry.first = rays.len();
            rays.extend(entry.segments.iter().map(|segment| segment.prepared));
        }
        let decisions = device.trace(pass.scene, &rays, &executor, report, cancel)?;
        if decisions.len() != rays.len() {
            return Err("incomplete hardware shadow batch".into());
        }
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
        work.advance(entries.len());
        result.extend(entries.into_iter().map(|entry| entry.result));
    }
    work.finish();
    Ok(result)
}

fn same_point(a: [f32; 3], b: [f32; 3]) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

impl Entry<'_> {
    fn plan(&mut self, pass: &FootprintPass<'_>) {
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
                    self.segments.push(Segment {
                        from: a,
                        to: b,
                        prepared: FiniteShadowRay::between(a, b),
                    });
                });
        }
    }

    fn apply(&mut self, pass: &FootprintPass<'_>, decisions: &[bool]) {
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
                let Some((segment, &blocker)) = ordered.next() else {
                    consistent = false;
                    return pass.scene.transmittance(a, b);
                };
                if !same_point(segment.from, a) || !same_point(segment.to, b) {
                    consistent = false;
                    return pass.scene.transmittance(a, b);
                }
                if blocker {
                    0.0
                } else {
                    pass.scene.transmittance(a, b)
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
