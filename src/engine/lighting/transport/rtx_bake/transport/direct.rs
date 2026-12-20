//! Bounded receiver stencil batches for the all-RTX direct integrator.
use crate::engine::lighting::transport::{
    COARSE_RECT_AXIS, FINE_RECT_AXIS,
    coverage::FootprintGeometry,
    rtx_bake::{DirectReport, HardwareBackend},
};

use super::{
    Accumulator, Arc, AtomicBool, GpuLight, GpuReceiver, Ordering, Parameters, RtxBakeReport,
    SceneData, TransportScene, Usage, Zeroable, bytes, device, index, read_mapped, upload, vector,
};

const COMPLETED_ROW: u32 = 1 << 31;

#[cfg(test)]
#[path = "../../../../tests/transport_direct.rs"]
mod tests;

pub(super) const fn stencil_kernel(hardware: HardwareBackend) -> &'static str {
    match hardware {
        HardwareBackend::Metal => "direct_stencil_metal",
        HardwareBackend::Vulkan => "direct_stencil",
    }
}

// Metal aborted both base batches and dense 128-row refinements. Size the
// entire batch for its worst case of 64 footprint taps per selected row.
const fn direct_batch(hardware: HardwareBackend) -> usize {
    match hardware {
        HardwareBackend::Metal => 64,
        HardwareBackend::Vulkan => 4_096,
    }
}

pub(in super::super::super) struct DirectTransport {
    batch_size: usize,
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    receivers: wgpu::Buffer,
    parameters: wgpu::Buffer,
    light: wgpu::Buffer,
    metrics: wgpu::Buffer,
    readback: wgpu::Buffer,
    config: Parameters,
    failed: Arc<AtomicBool>,
}

pub(in super::super::super) struct DirectReceiver {
    pub light: Accumulator,
    pub refined: bool,
    pub rays: usize,
    pub fine_rect_rays: usize,
    pub water_taps: usize,
}

const fn packed_receiver(receiver: &FootprintGeometry) -> GpuReceiver {
    GpuReceiver {
        position_surface: vector(receiver.position, 0.0),
        origin: vector(receiver.ray_origin, 0.0),
        normal: vector(receiver.normal, 0.0),
        attenuation: [0.0; 4],
        rotation_01: [0.0; 4],
        rotation_2: [0.0; 4],
    }
}

fn pack_fine_sources(
    packed: &mut SceneData,
    scene: &TransportScene,
    emitters: &[usize],
    taps: u8,
) -> Result<u32, String> {
    if taps != COARSE_RECT_AXIS {
        return Ok(0);
    }
    let mut offsets = Vec::with_capacity(emitters.len());
    for &id in emitters {
        let prepared = scene
            .prepared_emitters
            .get(id)
            .ok_or("missing RTX direct emitter")?;
        let offset = match prepared.fine_rect_samples.len() {
            0 => 0,
            count if count == FINE_RECT_AXIS.pow(2) => packed.append(
                prepared
                    .fine_rect_samples
                    .iter()
                    .map(|&sample| vector(sample, 0.0)),
            )?,
            _ => return Err("invalid RTX fine rectangle stencil".into()),
        };
        offsets.push(offset);
    }
    if offsets.iter().any(|&offset| offset != 0) {
        packed.append_indices(offsets)
    } else {
        Ok(0)
    }
}

impl DirectTransport {
    pub(in super::super::super) const fn batch_size(&self) -> usize {
        self.batch_size
    }

    pub(in super::super::super) fn new(
        scene: &TransportScene,
        emitters: &[usize],
        global: bool,
        taps: u8,
        report: &mut RtxBakeReport,
    ) -> Result<Self, String> {
        let plan = super::materials::Plan::new(scene, report)?;
        let mut packed = SceneData::default();
        let sources = packed.add_sources(scene, emitters, global, taps)?;
        let fine_sources = pack_fine_sources(&mut packed, scene, emitters, taps)?;
        let batch_size = direct_batch(report.hardware);
        let receiver_bytes = bytes::<GpuReceiver>(batch_size.saturating_mul(64));
        let materials = plan.layout().materials;
        let volume = packed.add_water(scene, false)?;
        let readback_bytes =
            bytes::<GpuLight>(batch_size).saturating_add(bytes::<[u32; 4]>(batch_size));
        let admitted = plan.admit(
            device::check_storage,
            "direct",
            &[
                ("scene", bytes::<[f32; 4]>(packed.0.len())),
                ("receiver tile", receiver_bytes),
            ],
            readback_bytes.saturating_mul(2),
        )?;
        let geometry = admitted.build()?;
        let (device, queue, failed) = geometry.context();
        crate::engine::logging::info(format_args!(
            "[bake-rtx-direct] emitters={} prepared_source_vectors={}",
            emitters.len(),
            packed.0.len(),
        ));
        let config = Parameters {
            dispatch: [0, 0, 0, fine_sources],
            sources,
            materials,
            volume,
            ..Parameters::default()
        };
        let pipeline = super::transport_pipeline(&device, stencil_kernel(report.hardware))?;
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let bindings_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let readback = super::staging(&device, readback_bytes);
        let layout = pipeline.get_bind_group_layout(0);
        let packed_scene = upload(&device, "Direct source data", &packed.0, Usage::STORAGE);
        let receivers = device::storage(
            &device,
            receiver_bytes,
            "Direct stencil receivers",
            Usage::STORAGE | Usage::COPY_DST,
        );
        let light = device::storage(
            &device,
            bytes::<GpuLight>(batch_size),
            "Direct light field",
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let metrics = device::storage(
            &device,
            bytes::<[u32; 4]>(batch_size),
            "Direct visibility edge, rays, fine rays and water taps",
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let parameters = device::storage(
            &device,
            bytes::<Parameters>(1),
            "Direct dispatch settings",
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("RTX direct stencils"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: geometry.acceleration.as_binding(),
                },
                super::buffer_binding(1, &receivers),
                super::buffer_binding(2, &packed_scene),
                super::buffer_binding(18, &geometry.data),
                super::buffer_binding(4, &light),
                super::buffer_binding(5, &parameters),
                super::buffer_binding(6, &metrics),
            ],
        });
        let validation_error = pollster::block_on(bindings_scope.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok(Self {
            batch_size,
            device,
            queue,
            pipeline,
            group,
            receivers,
            parameters,
            light,
            metrics,
            readback,
            config,
            failed,
        })
    }

    pub(in super::super::super) fn run(
        &self,
        rows: &[Vec<FootprintGeometry>],
        stride: usize,
        stats: &mut DirectReport,
        on_submit: impl FnOnce() -> Option<Arc<crate::engine::progress::Batch>>,
        missing: impl FnOnce(usize),
    ) -> Result<Vec<DirectReceiver>, String> {
        if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("dispatch") {
            return Err("injected RTX direct dispatch failure".into());
        }
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        if rows.len() > self.batch_size
            || !(1..=64).contains(&stride)
            || rows.iter().any(|row| row.len() > stride)
        {
            return Err("direct water stencil exceeds its bounded input range".into());
        }
        let packing = std::time::Instant::now();
        let mut data = Vec::with_capacity(rows.len().saturating_mul(stride));
        for row in rows {
            if row.is_empty() {
                stats.empty_rows = stats.empty_rows.saturating_add(1);
            }
            let first = data.len();
            data.extend(row.iter().map(packed_receiver));
            data.resize(first.saturating_add(stride), GpuReceiver::zeroed());
            if let Some(header) = data.get_mut(first) {
                header.rotation_2 = [
                    0.0,
                    0.0,
                    0.0,
                    f32::from(u8::try_from(row.len()).map_err(|error| error.to_string())?),
                ];
            }
        }
        stats.input_bytes = stats
            .input_bytes
            .saturating_add(bytes::<GpuReceiver>(data.len()));
        let count = index(rows.len())?;
        let settings = Parameters {
            dispatch: [0, count, index(stride)?, self.config.dispatch[3]],
            ..self.config
        };
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.queue
            .write_buffer(&self.receivers, 0, bytemuck::cast_slice(&data));
        self.queue
            .write_buffer(&self.parameters, 0, bytemuck::bytes_of(&settings));
        stats.packing_ms += super::elapsed_ms(packing);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.clear_buffer(&self.metrics, 0, Some(bytes::<[u32; 4]>(rows.len())));
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(count, 1, 1);
        }
        let light_bytes = bytes::<GpuLight>(rows.len());
        let metric_bytes = bytes::<[u32; 4]>(rows.len());
        encoder.copy_buffer_to_buffer(&self.light, 0, &self.readback, 0, light_bytes);
        encoder.copy_buffer_to_buffer(&self.metrics, 0, &self.readback, light_bytes, metric_bytes);
        let submission = self.queue.submit([encoder.finish()]);
        if let Some(error) = pollster::block_on(validation.pop()) {
            return Err(error.to_string());
        }
        let submitted = submission.ok_or("GPU direct light transport submission failed")?;
        drop(data);
        let ticket = on_submit();
        let readback = std::time::Instant::now();
        let field = read_mapped(
            &self.device,
            submitted,
            &self.readback,
            light_bytes.saturating_add(metric_bytes),
            |mapped| {
                drop(ticket);
                unpack_rows(mapped, light_bytes, rows, missing)
            },
        )?;
        stats.wait_decode_ms += super::elapsed_ms(readback);
        stats.dispatches = stats.dispatches.saturating_add(1);
        if self.failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during direct transport".into());
        }
        if field.iter().any(|value| !value.light.is_finite()) {
            return Err("RTX direct result failed finite-light validation".into());
        }
        Ok(field)
    }
}

fn unpack_rows(
    mapped: &[u8],
    light_bytes: u64,
    rows: &[Vec<FootprintGeometry>],
    missing: impl FnOnce(usize),
) -> Result<Vec<DirectReceiver>, String> {
    let split = usize::try_from(light_bytes).map_err(|error| error.to_string())?;
    let (light_bytes_mapped, metric_bytes_mapped) = mapped
        .split_at_checked(split)
        .ok_or("RTX direct readback was incomplete")?;
    let light = bytemuck::try_cast_slice::<u8, GpuLight>(light_bytes_mapped)
        .map_err(|error| error.to_string())?;
    let metrics = bytemuck::try_cast_slice::<u8, [u32; 4]>(metric_bytes_mapped)
        .map_err(|error| error.to_string())?;
    if light.len() != rows.len() || metrics.len() != rows.len() {
        return Err("RTX direct result has incomplete rows".into());
    }
    let mut record = Some(missing);
    light
        .iter()
        .zip(metrics)
        .zip(rows)
        .enumerate()
        .map(
            |(row_index, ((packed_light, [edge, rays, fine_rect_rays, water_taps]), row))| {
                if water_taps & COMPLETED_ROW == 0 {
                    if let Some(callback) = record.take() { callback(row_index); }
                    let completed = metrics.iter().filter(|entry| entry[3] & COMPLETED_ROW != 0).count();
                    return Err(format!("GPU direct stencil missing local row {row_index}: completed={completed} expected={}", rows.len()));
                }
                let actual_water_taps = usize::try_from(water_taps & !COMPLETED_ROW)
                    .map_err(|error| error.to_string())?;
                if actual_water_taps != row.len() {
                    if let Some(callback) = record.take() { callback(row_index); }
                    return Err(format!("GPU direct stencil row {row_index} used {actual_water_taps} taps, expected {}", row.len()));
                }
                Ok(DirectReceiver {
                    light: (*packed_light).into(),
                    refined: *edge != 0,
                    rays: usize::try_from(*rays).unwrap_or(0),
                    fine_rect_rays: usize::try_from(*fine_rect_rays).unwrap_or(0),
                    water_taps: actual_water_taps,
                })
            },
        )
        .collect::<Result<Vec<_>, String>>()
}
