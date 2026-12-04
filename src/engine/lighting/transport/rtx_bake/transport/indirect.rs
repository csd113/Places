//! Separate direct light from the cumulative field without changing bounce order.

use super::super::{self as rtx_bake, IndirectReport};
use super::{
    Accumulator, AtomicBool, GpuLight, Instant, Ordering, RtxBakeReport, Usage, buffer_binding,
    bytes, device, elapsed_ms, index, map_copies, transport_pipeline, upload,
};
use crate::engine::lighting::lightmap::LightmapFailure;

const TILE: usize = 65_536;
const WORKGROUP_SIZE: u32 = 64;

pub(in super::super::super) fn solve(
    combined: &[Accumulator],
    direct: &[Accumulator],
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<Accumulator>>, LightmapFailure> {
    let Some(mut report) = rtx_bake::request().filter(|report| report.full_transport) else {
        return Ok(None);
    };
    match run(combined, direct, cancel, &mut report) {
        Ok((field, stats)) => {
            crate::engine::logging::info(format_args!(
                "[bake-gpu-indirect] gpu_texels={} dispatches={} milliseconds={:.3}",
                stats.gpu_texels, stats.dispatches, stats.milliseconds
            ));
            report.indirect.push(stats);
            rtx_bake::record(report);
            Ok(Some(field))
        }
        Err(reason) => {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(LightmapFailure::FillSize);
            }
            crate::engine::logging::warn(format_args!("[bake-gpu-indirect] {reason}"));
            report.indirect_fallbacks.push(reason);
            rtx_bake::record(report);
            if rtx_bake::full_transport_required() {
                return Err(LightmapFailure::RtxRequired);
            }
            Ok(None)
        }
    }
}

fn run(
    combined: &[Accumulator],
    direct: &[Accumulator],
    cancel: Option<&AtomicBool>,
    report: &mut RtxBakeReport,
) -> Result<(Vec<Accumulator>, IndirectReport), String> {
    if combined.len() != direct.len() || combined.is_empty() {
        return Err("GPU indirect separation needs aligned nonempty fields".into());
    }
    let started = Instant::now();
    let (gpu, queue, failed) = device::open_device(report)?;
    let field_bytes = bytes::<GpuLight>(combined.len().min(TILE));
    let counter_bytes = bytes::<u32>(1);
    device::check_storage(
        &gpu,
        "indirect separation",
        &[
            ("combined field tile", field_bytes),
            ("direct field tile", field_bytes),
            ("indirect field tile", field_bytes),
            ("texel count", counter_bytes),
        ],
        field_bytes.saturating_add(counter_bytes),
    )?;
    let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
    let pipeline = transport_pipeline(&gpu, "separate_indirect");
    if let Some(error) = pollster::block_on(validation.pop()) {
        return Err(error.to_string());
    }
    let mut result = Vec::with_capacity(combined.len());
    let mut gpu_texels = 0_usize;
    let mut dispatches = 0_usize;
    for (combined_tile, direct_tile) in combined.chunks(TILE).zip(direct.chunks(TILE)) {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err("GPU indirect separation cancelled".into());
        }
        let written = dispatch(
            &gpu,
            &queue,
            &pipeline,
            combined_tile,
            direct_tile,
            &mut result,
        )?;
        if failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during indirect separation".into());
        }
        gpu_texels = gpu_texels.saturating_add(written);
        dispatches = dispatches.saturating_add(1);
    }
    Ok((
        result,
        IndirectReport {
            gpu_texels,
            dispatches,
            milliseconds: elapsed_ms(started),
        },
    ))
}

fn dispatch(
    gpu: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &wgpu::ComputePipeline,
    combined: &[Accumulator],
    direct: &[Accumulator],
    result: &mut Vec<Accumulator>,
) -> Result<usize, String> {
    let count = index(combined.len())?;
    let size = bytes::<GpuLight>(combined.len());
    let counter_bytes = bytes::<u32>(1);
    let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
    let combined_buffer = upload(
        gpu,
        "Cumulative light",
        &combined.iter().map(GpuLight::from).collect::<Vec<_>>(),
        Usage::STORAGE,
    );
    let direct_buffer = upload(
        gpu,
        "Direct light",
        &direct.iter().map(GpuLight::from).collect::<Vec<_>>(),
        Usage::STORAGE,
    );
    let output = device::storage(
        gpu,
        size,
        "Indirect light",
        Usage::STORAGE | Usage::COPY_SRC,
    );
    let counter = device::storage(
        gpu,
        counter_bytes,
        "Indirect hardware texel count",
        Usage::STORAGE | Usage::COPY_SRC,
    );
    let group = gpu.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("GPU indirect separation"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            buffer_binding(3, &combined_buffer),
            buffer_binding(4, &output),
            buffer_binding(6, &counter),
            buffer_binding(10, &direct_buffer),
        ],
    });
    let mut encoder = gpu.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(count.div_ceil(WORKGROUP_SIZE), 1, 1);
    }
    let _submission = queue.submit([encoder.finish()]);
    let validation_error = pollster::block_on(validation.pop());
    let memory_error = pollster::block_on(memory.pop());
    if let Some(error) = validation_error.or(memory_error) {
        return Err(error.to_string());
    }
    map_copies(
        gpu,
        queue,
        &[(&output, size), (&counter, counter_bytes)],
        |mapped| read_tile(mapped, size, count, result),
    )
}

fn read_tile(
    mapped: &[u8],
    field_bytes: u64,
    expected: u32,
    result: &mut Vec<Accumulator>,
) -> Result<usize, String> {
    let split = usize::try_from(field_bytes).map_err(|error| error.to_string())?;
    let (packed_light, counter) = mapped
        .split_at_checked(split)
        .ok_or("GPU indirect readback was incomplete")?;
    let written = *bytemuck::try_from_bytes::<u32>(counter).map_err(|error| error.to_string())?;
    if written != expected {
        return Err(format!(
            "GPU indirect separation wrote {written} of {expected} texels"
        ));
    }
    let values = bytemuck::try_cast_slice::<u8, GpuLight>(packed_light)
        .map_err(|error| error.to_string())?;
    for &packed in values {
        let light = Accumulator::from(packed);
        if !light.is_finite() {
            return Err("GPU indirect readback contains non-finite light".into());
        }
        result.push(light);
    }
    usize::try_from(written).map_err(|error| error.to_string())
}
