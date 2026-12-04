//! Bounded Metal batches for the unchanged base-stencil accumulation order.

use std::time::Instant;

use super::super::ShadowSegment;
use super::super::metal_bake::{
    self, MISS, Proof, cancelled,
    device::{HardwareQueries, TILE_RAYS},
    millis,
};
use super::{
    AtomicBool, DirectSample, Footprint, FootprintPass, LightmapFailure, TransportReceiver,
    integrate_stencil, stencil_offset,
};

const RECEIVERS_PER_BATCH: usize = 128;
const MAX_EMITTERS: usize = 24;

#[derive(Default)]
struct Counters {
    slots: usize,
    hits: usize,
    misses: usize,
    certified: usize,
    batches: usize,
}

impl Counters {
    fn finish(&self, started: Instant, complete: bool, rays: Option<usize>) {
        let used = if complete { self.certified } else { 0 };
        let status = if used > 0 { "assisted" } else { "cpu" };
        crate::engine::logging::info(format_args!(
            "[bake-metal] status={status} pass_complete={complete} gpu_batches={} gpu_slots={} raw_gpu_hits={} raw_gpu_misses={} certified_candidates={} certified_used={used} coarse_cpu_fallback={} total_cpu_direct_rays={rays:?} elapsed_ms={:.3}",
            self.batches,
            self.slots,
            self.hits,
            self.misses,
            self.certified,
            self.slots.saturating_sub(used),
            millis(started),
        ));
    }

    fn record(
        &mut self,
        rays: &[Option<ShadowSegment>],
        ids: &[u32],
        proof: &Proof,
    ) -> Result<(), String> {
        if rays.len() != ids.len() {
            return Err("incomplete Metal candidate batch".into());
        }
        self.batches = self.batches.saturating_add(1);
        self.slots = self.slots.saturating_add(rays.len());
        for (ray, &id) in rays.iter().zip(ids) {
            if ray.is_none() {
                continue;
            }
            if id == MISS {
                self.misses = self.misses.saturating_add(1);
            } else if usize::try_from(id).is_ok_and(|primitive| primitive < proof.primitive_count())
            {
                self.hits = self.hits.saturating_add(1);
            } else {
                return Err("Metal returned an unknown BLAS primitive ID".into());
            }
        }
        Ok(())
    }
}

pub(super) fn solve(
    pass: &FootprintPass<'_>,
    workers: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<DirectSample>>, LightmapFailure> {
    if !metal_bake::requested() || !pass.global || pass.base_axis() != 4 {
        return Ok(None);
    }
    let started = Instant::now();
    let mut report = Counters::default();
    match run(pass, workers, cancel, &mut report) {
        Ok(samples) => {
            let total = samples
                .iter()
                .fold(0_usize, |sum, sample| sum.saturating_add(sample.rays));
            report.finish(started, true, Some(total.saturating_sub(report.certified)));
            if report.certified > 0 {
                metal_bake::record_assistance();
            }
            Ok(Some(samples))
        }
        Err(reason) if cancelled(cancel) => {
            crate::engine::logging::info(format_args!("[bake-metal] cancelled: {reason}"));
            report.finish(started, false, None);
            Err(LightmapFailure::FillSize)
        }
        Err(reason) => {
            crate::engine::logging::warn(format_args!("[bake-metal] CPU fallback: {reason}"));
            report.finish(started, false, None);
            crate::engine::progress::stage("base direct visibility");
            Ok(None)
        }
    }
}

fn run(
    pass: &FootprintPass<'_>,
    workers: usize,
    cancel: Option<&AtomicBool>,
    report: &mut Counters,
) -> Result<Vec<DirectSample>, String> {
    check_cancel(cancel)?;
    if pass.emitters.is_empty() || pass.emitters.len() > MAX_EMITTERS {
        return Err(format!(
            "base stencil needs between 1 and {MAX_EMITTERS} local emitters"
        ));
    }
    let executor = crate::engine::runtime_work::RuntimeWork::new(
        workers.clamp(1, super::super::MAX_TRANSPORT_WORKERS),
    )?;
    let (proof, vertices) = Proof::build(pass.scene, cancel)?;
    check_cancel(cancel)?;
    let gpu = HardwareQueries::new(&vertices)?;
    drop(vertices);

    let work = crate::engine::progress::Work::current(pass.receivers.len());
    let mut result = Vec::with_capacity(pass.receivers.len());
    for first in (0..pass.receivers.len()).step_by(RECEIVERS_PER_BATCH) {
        check_cancel(cancel)?;
        let end = first
            .saturating_add(RECEIVERS_PER_BATCH)
            .min(pass.receivers.len());
        let mut entries: Vec<_> = (first..end)
            .map(|index| Entry {
                index,
                ..Entry::default()
            })
            .collect();
        executor.for_each_mut(&mut entries, 16, |entry| {
            if !cancelled(cancel) {
                entry.plan(pass);
            }
        });
        let mut inputs = Vec::new();
        for entry in &mut entries {
            entry.first = inputs.len();
            inputs.extend(entry.queue.iter().map(|sample| sample.ray));
        }
        let mut ids = Vec::with_capacity(inputs.len());
        for tile in inputs.chunks(TILE_RAYS) {
            check_cancel(cancel)?;
            let output = gpu.query(tile)?;
            report.record(tile, &output, &proof)?;
            ids.extend(output);
        }
        executor.for_each_mut(&mut entries, 16, |entry| {
            if !cancelled(cancel) {
                entry.resolve(pass, &proof, &ids);
            }
        });
        check_cancel(cancel)?;
        for entry in entries {
            let resolved = entry
                .resolved
                .ok_or("Metal ray plan disagrees with CPU emitter order")?;
            report.certified = report.certified.saturating_add(resolved.certified);
            result.push(resolved.sample);
        }
        work.advance(end.saturating_sub(first));
    }
    work.finish();
    Ok(result)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancelled(cancel) {
        Err("Metal base direct visibility was interrupted".into())
    } else {
        Ok(())
    }
}

struct Queued {
    origin: [f32; 3],
    endpoint: [f32; 3],
    ray: Option<ShadowSegment>,
}

struct Resolved {
    sample: DirectSample,
    certified: usize,
}

#[derive(Default)]
struct Entry<'a> {
    index: usize,
    footprint: Option<Footprint<'a>>,
    samples: Vec<TransportReceiver>,
    queue: Vec<Queued>,
    first: usize,
    resolved: Option<Resolved>,
}

impl<'a> Entry<'a> {
    fn plan(&mut self, pass: &'a FootprintPass<'a>) {
        let footprint = pass.footprint(self.index);
        match &footprint {
            None => {}
            Some(Footprint::Point(receiver)) => self.samples.push(**receiver),
            Some(Footprint::Area {
                domain,
                receiver,
                point,
            }) => {
                let axis = pass.base_axis();
                let mut intervals = Vec::with_capacity(8);
                for v in 0..axis {
                    for u in 0..axis {
                        self.samples.push(pass.footprint_receiver(
                            domain,
                            receiver,
                            *point,
                            stencil_offset(u, axis, domain.pitch),
                            stencil_offset(v, axis, domain.pitch),
                            &mut intervals,
                        ));
                    }
                }
            }
        }
        for sample in &self.samples {
            pass.scene.coarse_shadow_segments(
                sample,
                pass.emitters,
                pass.taps,
                |origin, endpoint| {
                    self.queue.push(Queued {
                        origin,
                        endpoint,
                        ray: ShadowSegment::between(origin, endpoint),
                    });
                },
            );
        }
        self.footprint = footprint;
    }

    fn resolve(&mut self, pass: &FootprintPass<'_>, proof: &Proof, ids: &[u32]) {
        let Some(footprint) = &self.footprint else {
            self.resolved = Some(Resolved {
                sample: DirectSample::default(),
                certified: 0,
            });
            return;
        };
        let Some(output) = ids.get(self.first..self.first.saturating_add(self.queue.len())) else {
            return;
        };
        let mut planned = self.queue.iter().zip(output);
        let mut samples = self.samples.iter();
        let mut consistent = true;
        let mut certified = 0_usize;
        let mut next_sample = || {
            let Some(receiver) = samples.next() else {
                consistent = false;
                return DirectSample::default();
            };
            let mut throughput = |origin: [f32; 3], endpoint: [f32; 3]| {
                if let Some((queued, &id)) = planned.next()
                    && queued.origin.map(f32::to_bits) == origin.map(f32::to_bits)
                    && queued.endpoint.map(f32::to_bits) == endpoint.map(f32::to_bits)
                {
                    if id != MISS
                        && queued
                            .ray
                            .is_some_and(|ray| proof.certifies(pass.scene, ray, id))
                    {
                        certified = certified.saturating_add(1);
                        return 0.0;
                    }
                } else {
                    consistent = false;
                }
                pass.scene.transmittance(origin, endpoint)
            };
            pass.scene.direct_sample_with(
                receiver,
                pass.emitters,
                pass.global,
                pass.taps,
                &mut throughput,
            )
        };
        let sample = match footprint {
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
                    *point,
                    &mut Vec::with_capacity(8),
                    base,
                    edge,
                )
            }
        };
        if consistent && samples.next().is_none() && planned.next().is_none() {
            self.resolved = Some(Resolved { sample, certified });
        }
    }
}
