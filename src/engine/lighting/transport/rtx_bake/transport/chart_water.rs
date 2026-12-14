//! Resolve the biased chart positions once for the shared receiver set.

use std::borrow::Cow;

use super::{
    Arc, AtomicBool, Ordering, Parameters, RtxBakeReport, SceneData, TransportReceiver,
    TransportScene, Usage, buffer_binding, bytes, device, index, map_copies, upload, vector, xyz,
};
use crate::engine::lighting::transport::rtx_bake::ChartWaterReport;

const TILE_ROWS: usize = 16_384;
const WATER_TESTS_PER_TILE: usize = 1 << 20;
const LANES: u32 = 64;
const SHADER: &str = concat!(
    include_str!("../full_transport.wgsl"),
    include_str!("chart_water.wgsl"),
);

#[cfg(test)]
#[path = "../../../../tests/transport_chart_water.rs"]
mod tests;

pub(in super::super) fn apply(
    scene: &TransportScene,
    receivers: &mut [TransportReceiver],
    cancel: Option<&AtomicBool>,
    report: &mut RtxBakeReport,
) -> Result<ChartWaterReport, String> {
    let mut stage = ChartWaterReport {
        receiver_rows: receivers.len(),
        water_bodies: scene.water.len(),
        ..ChartWaterReport::default()
    };
    if receivers.is_empty() || scene.water.is_empty() {
        return Ok(stage);
    }
    check_cancel(cancel)?;
    crate::engine::progress::stage("preparing chart receiver water on GPU");
    let capacity = receivers.len().min(TILE_ROWS).min(
        WATER_TESTS_PER_TILE
            .checked_div(scene.water.len())
            .unwrap_or(1)
            .max(1),
    );
    let gpu = ChartWater::new(scene, capacity, report)?;
    let mut positions = Vec::with_capacity(capacity);
    for tile in receivers.chunks_mut(capacity) {
        check_cancel(cancel)?;
        positions.clear();
        positions.extend(tile.iter().map(|receiver| vector(receiver.position, 0.0)));
        stage.attenuated_rows = stage
            .attenuated_rows
            .saturating_add(gpu.run(&positions, tile)?);
        stage.gpu_rows = stage.gpu_rows.saturating_add(tile.len());
        stage.readback_batches = stage.readback_batches.saturating_add(1);
    }
    check_cancel(cancel)?;
    stage.applied = true;
    Ok(stage)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("chart receiver water preparation cancelled".into());
    }
    Ok(())
}

struct ChartWater {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    positions: wgpu::Buffer,
    output: wgpu::Buffer,
    params: wgpu::Buffer,
    counters: wgpu::Buffer,
    volume: [u32; 4],
    failed: Arc<AtomicBool>,
}

impl ChartWater {
    fn new(
        scene: &TransportScene,
        capacity: usize,
        report: &mut RtxBakeReport,
    ) -> Result<Self, String> {
        let mut packed = SceneData::default();
        let volume = packed.add_water(scene, false)?;
        let (gpu, queue, failed) = device::open_device(report)?;
        let tile_bytes = bytes::<[f32; 4]>(capacity);
        let counter_bytes = bytes::<[u32; 4]>(1);
        device::check_storage(
            &gpu,
            "chart receiver water",
            &[
                ("water", bytes::<[f32; 4]>(packed.0.len())),
                ("positions", tile_bytes),
                ("output", tile_bytes),
            ],
            tile_bytes.saturating_add(counter_bytes.saturating_mul(2)),
        )?;
        if index(capacity)?.div_ceil(LANES) > gpu.limits().max_compute_workgroups_per_dimension {
            return Err("chart receiver water exceeds device dispatch capacity".into());
        }
        let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let execution = gpu.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = gpu.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Places chart receiver water"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
        });
        let pipeline = gpu.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Places chart receiver water"),
            layout: None,
            module: &module,
            entry_point: Some("prepare_chart_water"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let water = upload(
            &gpu,
            "Chart receiver water bodies",
            &packed.0,
            Usage::STORAGE,
        );
        let positions = device::storage(
            &gpu,
            tile_bytes,
            "Chart receiver positions",
            Usage::STORAGE | Usage::COPY_DST,
        );
        let output = device::storage(
            &gpu,
            tile_bytes,
            "Chart receiver attenuation",
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let params = device::storage(
            &gpu,
            bytes::<Parameters>(1),
            "Chart receiver water range",
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let counters = device::storage(
            &gpu,
            counter_bytes,
            "Chart receiver water coverage",
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let group = gpu.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Chart receiver water bindings"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                buffer_binding(2, &water),
                buffer_binding(5, &params),
                buffer_binding(6, &counters),
                buffer_binding(14, &positions),
                buffer_binding(15, &output),
            ],
        });
        let validation_error = pollster::block_on(validation.pop());
        let execution_error = pollster::block_on(execution.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(execution_error).or(memory_error) {
            return Err(error.to_string());
        }
        Ok(Self {
            device: gpu,
            queue,
            pipeline,
            group,
            positions,
            output,
            params,
            counters,
            volume,
            failed,
        })
    }

    fn run(&self, positions: &[[f32; 4]], tile: &mut [TransportReceiver]) -> Result<usize, String> {
        let count = index(tile.len())?;
        let params = Parameters {
            dispatch: [0, count, 0, 0],
            volume: self.volume,
            ..Parameters::default()
        };
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.queue
            .write_buffer(&self.positions, 0, bytemuck::cast_slice(positions));
        self.queue
            .write_buffer(&self.params, 0, bytemuck::bytes_of(&params));
        self.queue
            .write_buffer(&self.counters, 0, bytemuck::bytes_of(&[0_u32; 4]));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        // Clear the per-row marker so a tile cannot accept stale readback.
        encoder.clear_buffer(&self.output, 0, None);
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(count.div_ceil(LANES), 1, 1);
        }
        let submission = self.queue.submit([encoder.finish()]);
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        let _submission = submission.ok_or("GPU water chart classification submission failed")?;
        let ticket = crate::engine::progress::submitted(
            crate::engine::progress::BakeStep::Water,
            tile.iter().map(|receiver| (receiver.position, None)),
        );
        let data_bytes = bytes::<[f32; 4]>(tile.len());
        let result = map_copies(
            &self.device,
            &self.queue,
            &[
                (&self.output, data_bytes),
                (&self.counters, self.counters.size()),
            ],
            |mapped| {
                drop(ticket);
                decode(mapped, data_bytes, tile)
            },
        )?;
        if self.failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during chart receiver water preparation".into());
        }
        Ok(result)
    }
}

fn decode(mapped: &[u8], data_bytes: u64, tile: &mut [TransportReceiver]) -> Result<usize, String> {
    let split = usize::try_from(data_bytes).map_err(|error| error.to_string())?;
    let (data, receipt) = mapped
        .split_at_checked(split)
        .ok_or("truncated chart receiver water readback")?;
    let [rows, wet, faults, reserved] =
        bytemuck::try_pod_read_unaligned::<[u32; 4]>(receipt).map_err(|error| error.to_string())?;
    let values =
        bytemuck::try_cast_slice::<u8, [f32; 4]>(data).map_err(|error| error.to_string())?;
    let attenuated = values
        .iter()
        .filter(|row| xyz(**row).iter().any(|channel| *channel < 1.0))
        .count();
    if rows != index(tile.len())?
        || faults != 0
        || reserved != 0
        || wet != index(attenuated)?
        || values.len() != tile.len()
        || values.iter().any(|&row| {
            row[3].to_bits() != 1.0_f32.to_bits()
                || xyz(row)
                    .iter()
                    .any(|channel| !(0.0..=1.0).contains(channel))
        })
    {
        return Err("incomplete or invalid GPU chart receiver water readback".into());
    }
    for (receiver, &row) in tile.iter_mut().zip(values) {
        receiver.attenuation = xyz(row);
    }
    Ok(attenuated)
}
