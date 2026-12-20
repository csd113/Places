//! CPU footprint geometry feeds the GPU direct integrator. The GPU decides
//! which footprints require finer visibility integration and traces all taps.
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::super::rtx_bake::{
    self, DirectReport, RtxBakeReport,
    transport::direct::{DirectReceiver, DirectTransport},
};
use super::super::{MAX_TRANSPORT_WORKERS, add_scaled};
use super::{
    AtomicBool, DirectSample, Footprint, FootprintGeometry, FootprintPass, LightmapFailure,
    stencil_offset,
};

pub(super) fn solve(
    pass: &FootprintPass<'_>,
    workers: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<DirectSample>>, LightmapFailure> {
    let Some(mut report) = rtx_bake::request().filter(|report| report.full_transport) else {
        return Ok(None);
    };
    match run(pass, workers, cancel, &mut report) {
        Ok((results, stats)) => {
            rtx_bake::record(report);
            rtx_bake::record_full_direct(stats);
            Ok(Some(results))
        }
        Err(reason) => {
            let failure = format!("direct transport: {reason}");
            report.full_direct_fallbacks.push(failure.clone());
            rtx_bake::record(report);
            if cancelled(cancel) {
                return Err(LightmapFailure::FillSize);
            }
            crate::engine::logging::warn(format_args!("[bake-rtx] GPU failure: {failure}"));
            if rtx_bake::full_transport_required() {
                return Err(LightmapFailure::RtxRequired);
            }
            Ok(None)
        }
    }
}

fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

struct DirectBatch<'a> {
    pass: &'a FootprintPass<'a>,
    number: usize,
    first: usize,
    end: usize,
    report: &'a mut RtxBakeReport,
}

impl DirectBatch<'_> {
    fn context(&self, stage: &str, error: &str) -> String {
        format!(
            "{stage} stencil batch {} within rows [{}..{}): {error}",
            self.number, self.first, self.end
        )
    }

    fn record(&mut self, local: usize, stage: &str) {
        let index = self.first.saturating_add(local);
        if let Some(receiver) = self.pass.receivers.get(index) {
            let diagnostic = self
                .report
                .coverage_failure
                .get_or_insert_with(Box::default);
            diagnostic.missing(rtx_bake::MissingSample::receiver(
                self.pass.scene,
                receiver,
                index,
                self.first,
                self.end,
                self.number,
                format!("Direct {stage} receiver"),
            ));
        }
    }
}

fn submitted(
    footprints: &[Option<Footprint<'_>>],
) -> Option<std::sync::Arc<crate::engine::progress::Batch>> {
    use crate::engine::progress::{self, BakeStep};
    progress::submitted(
        BakeStep::Direct,
        footprints.iter().flatten().map(|footprint| {
            let receiver = match footprint {
                Footprint::Point(receiver)
                | Footprint::Area {
                    receiver,
                    domain: _,
                    point: _,
                } => receiver,
            };
            (receiver.position, None)
        }),
    )
}

fn run(
    pass: &FootprintPass<'_>,
    workers: usize,
    cancel: Option<&AtomicBool>,
    report: &mut RtxBakeReport,
) -> Result<(Vec<DirectSample>, DirectReport), String> {
    let started = Instant::now();
    let mut stats = DirectReport::default();
    let gpu = DirectTransport::new(pass.scene, pass.emitters, pass.global, pass.taps, report)?;
    let executor = crate::engine::runtime_work::RuntimeWork::new(
        workers.clamp(1, MAX_TRANSPORT_WORKERS.min(8)),
    )?;
    let work = crate::engine::progress::Work::current(pass.receivers.len());
    let mut fine_rect_rays = 0_usize;
    let mut gpu_water_taps = 0_usize;
    let mut output = Vec::with_capacity(pass.receivers.len());
    let base_axis = pass.base_axis();
    let batch_size = gpu.batch_size();
    // The next base stencil depends only on geometry. Prepare at most one
    // host batch while the device owns the previous upload. Refinement still
    // waits for that row's complete, validated direct result.
    let prepare_base = |first: usize| {
        let end = first.saturating_add(batch_size).min(pass.receivers.len());
        let prepare_started = Instant::now();
        let footprints = (first..end)
            .map(|index| pass.footprint(index))
            .collect::<Vec<_>>();
        let rows = prepare(pass, &footprints, base_axis, &executor);
        (
            footprints,
            rows,
            prepare_started.elapsed().as_secs_f64() * 1_000.0_f64,
        )
    };
    let mut next = None;
    for (number, first) in (0..pass.receivers.len()).step_by(batch_size).enumerate() {
        if cancelled(cancel) {
            return Err("RTX direct transport cancelled".into());
        }
        let (footprints, rows, prepare_ms) = next.take().unwrap_or_else(|| prepare_base(first));
        stats.prepare_ms += prepare_ms;
        let mut batch = DirectBatch {
            pass,
            number,
            first,
            end: first.saturating_add(rows.len()),
            report,
        };
        let mut base = gpu
            .run(
                &rows,
                usize::from(base_axis.pow(2)),
                &mut stats,
                || {
                    let ticket = submitted(&footprints);
                    let start = first.saturating_add(batch_size);
                    if start < pass.receivers.len() && !cancelled(cancel) {
                        next = Some(prepare_base(start));
                    }
                    ticket
                },
                |local| batch.record(local, "base"),
            )
            .map_err(|error| batch.context("base", &error))?;
        drop(rows);
        if cancelled(cancel) {
            return Err("RTX direct transport cancelled".into());
        }
        if pass.taps >= 3 {
            refine_rows(
                &mut batch,
                &footprints,
                &mut base,
                &gpu,
                &executor,
                &mut stats,
            )?;
        }
        output.extend(base.into_iter().map(|value| {
            fine_rect_rays = fine_rect_rays.saturating_add(value.fine_rect_rays);
            gpu_water_taps = gpu_water_taps.saturating_add(value.water_taps);
            DirectSample {
                light: value.light,
                rays: value.rays,
                visibility: 0,
            }
        }));
        work.advance(footprints.len());
    }
    work.finish();
    crate::engine::logging::info(format_args!(
        "[bake-receiver-water] stage=direct gpu_water_taps={gpu_water_taps} receivers={}",
        output.len(),
    ));
    let rays = output
        .iter()
        .fold(0_usize, |total, sample| total.saturating_add(sample.rays));
    Ok((
        output,
        DirectReport {
            receiver_rows: pass.receivers.len(),
            skipped: None,
            rays,
            fine_rect_rays,
            milliseconds: started.elapsed().as_secs_f64() * 1_000.0,
            ..stats
        },
    ))
}

fn refine_rows(
    batch: &mut DirectBatch<'_>,
    footprints: &[Option<Footprint<'_>>],
    base: &mut [DirectReceiver],
    gpu: &DirectTransport,
    executor: &crate::engine::runtime_work::RuntimeWork,
    stats: &mut DirectReport,
) -> Result<(), String> {
    let pass = batch.pass;
    let fine_started = Instant::now();
    let refine = footprints
        .iter()
        .zip(base.iter())
        .enumerate()
        .filter_map(|(index, (footprint, sample))| {
            (sample.refined
                && matches!(
                    footprint,
                    Some(Footprint::Area {
                        domain: _,
                        receiver: _,
                        point: _
                    })
                ))
            .then_some((index, *footprint))
        })
        .collect::<Vec<_>>();
    let fine_footprints = refine
        .iter()
        .map(|(_, footprint)| *footprint)
        .collect::<Vec<_>>();
    let fine_rows = prepare(pass, &fine_footprints, 8, executor);
    stats.prepare_ms = fine_started
        .elapsed()
        .as_secs_f64()
        .mul_add(1_000.0, stats.prepare_ms);
    let output = gpu
        .run(
            &fine_rows,
            64,
            stats,
            || submitted(&fine_footprints),
            |row| {
                if let Some((local, _)) = refine.get(row) {
                    batch.record(*local, "refined");
                }
            },
        )
        .map_err(|error| batch.context("refined", &error))?;
    for ((index, _), fine) in refine.into_iter().zip(output) {
        let sample = base.get_mut(index).ok_or("missing RTX base stencil")?;
        let base_light = std::mem::take(&mut sample.light);
        add_scaled(&mut sample.light, &base_light, 0.2);
        add_scaled(&mut sample.light, &fine.light, 0.8);
        sample.rays = sample.rays.saturating_add(fine.rays);
        sample.fine_rect_rays = sample.fine_rect_rays.saturating_add(fine.fine_rect_rays);
        sample.water_taps = sample.water_taps.saturating_add(fine.water_taps);
        stats.refined_receivers = stats.refined_receivers.saturating_add(1);
    }
    Ok(())
}

fn prepare(
    pass: &FootprintPass<'_>,
    footprints: &[Option<Footprint<'_>>],
    axis: u16,
    executor: &crate::engine::runtime_work::RuntimeWork,
) -> Vec<Vec<FootprintGeometry>> {
    let mut rows = footprints
        .iter()
        .copied()
        .map(|footprint| (footprint, Vec::new()))
        .collect::<Vec<_>>();
    executor.for_each_mut(&mut rows, 16, |(footprint, samples)| match footprint {
        None => {}
        Some(Footprint::Point(receiver)) => samples.push(FootprintGeometry::from(*receiver)),
        Some(Footprint::Area {
            domain,
            receiver,
            point,
        }) => {
            samples.reserve_exact(usize::from(axis.pow(2)));
            let mut intervals = Vec::with_capacity(8);
            for v in 0..axis {
                for u in 0..axis {
                    samples.push(pass.footprint_geometry(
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
    });
    rows.into_iter().map(|(_, samples)| samples).collect()
}
