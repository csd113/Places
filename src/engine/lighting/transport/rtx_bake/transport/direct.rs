//! Bounded receiver stencil batches for the all-RTX direct integrator.
use crate::engine::lighting::transport::{
    COARSE_RECT_AXIS, FINE_RECT_AXIS, coverage::FootprintGeometry,
};

use super::{
    Accumulator, Arc, AtomicBool, GpuLight, GpuReceiver, Ordering, Parameters, RtxBakeReport,
    SceneData, TransportScene, Usage, Zeroable, bytes, device, download, index, upload, vector,
};

pub(in super::super::super) const TILE: usize = 1024;

pub(in super::super::super) struct DirectTransport {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    receivers: wgpu::Buffer,
    parameters: wgpu::Buffer,
    light: wgpu::Buffer,
    metrics: wgpu::Buffer,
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
) -> Result<u32, String> {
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
    pub(in super::super::super) fn new(
        scene: &TransportScene,
        emitters: &[usize],
        global: bool,
        taps: u8,
        report: &mut RtxBakeReport,
    ) -> Result<Self, String> {
        let geometry = super::materials::MaterialGeometry::new(scene, report)?;
        let (device, queue, failed) = device::open_device(report)?;
        let mut packed = SceneData::default();
        let sources = packed.add_sources(scene, emitters, global, taps)?;
        let fine_sources = if taps == COARSE_RECT_AXIS {
            pack_fine_sources(&mut packed, scene, emitters)?
        } else {
            0
        };
        let materials = geometry.pack(&mut packed)?;
        let volume = packed.add_water(scene, false)?;
        device::check_storage(
            &device,
            "direct",
            &[
                ("scene", bytes::<[f32; 4]>(packed.0.len())),
                (
                    "receiver tile",
                    bytes::<GpuReceiver>(TILE.saturating_mul(64)),
                ),
            ],
            bytes::<GpuLight>(TILE).saturating_add(bytes::<[u32; 4]>(TILE)),
        )?;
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
        let (pipeline, accel) =
            super::pipeline_and_acceleration(&device, &queue, &geometry, "direct_stencil")?;
        let bindings_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let layout = pipeline.get_bind_group_layout(0);
        let packed_scene = upload(&device, "Direct source data", &packed.0, Usage::STORAGE);
        let receivers = device::storage(
            &device,
            bytes::<GpuReceiver>(TILE.saturating_mul(64)),
            "Direct stencil receivers",
            Usage::STORAGE | Usage::COPY_DST,
        );
        let light = device::storage(
            &device,
            bytes::<GpuLight>(TILE),
            "Direct light field",
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let metrics = device::storage(
            &device,
            bytes::<[u32; 4]>(TILE),
            "Direct visibility edge, rays, fine rays and water taps",
            Usage::STORAGE | Usage::COPY_SRC,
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
                    resource: accel.as_binding(),
                },
                super::buffer_binding(1, &receivers),
                super::buffer_binding(2, &packed_scene),
                super::buffer_binding(4, &light),
                super::buffer_binding(5, &parameters),
                super::buffer_binding(6, &metrics),
            ],
        });
        if let Some(error) = pollster::block_on(bindings_scope.pop()) {
            return Err(error.to_string());
        }
        Ok(Self {
            device,
            queue,
            pipeline,
            group,
            receivers,
            parameters,
            light,
            metrics,
            config,
            failed,
        })
    }

    pub(in super::super::super) fn run(
        &self,
        rows: &[Vec<FootprintGeometry>],
        stride: usize,
    ) -> Result<Vec<DirectReceiver>, String> {
        if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("dispatch") {
            return Err("injected RTX direct dispatch failure".into());
        }
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        if rows.len() > TILE
            || !(1..=64).contains(&stride)
            || rows.iter().any(|row| row.len() > stride)
        {
            return Err("direct water stencil exceeds its bounded input range".into());
        }
        let mut data = Vec::with_capacity(rows.len().saturating_mul(stride));
        for row in rows {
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
        let count = index(rows.len())?;
        let settings = Parameters {
            dispatch: [0, count, index(stride)?, self.config.dispatch[3]],
            ..self.config
        };
        self.queue
            .write_buffer(&self.receivers, 0, bytemuck::cast_slice(&data));
        self.queue
            .write_buffer(&self.parameters, 0, bytemuck::bytes_of(&settings));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(count, 1, 1);
        }
        device::wait(&self.device, self.queue.submit(Some(encoder.finish())))?;
        if self.failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during direct transport".into());
        }
        let light = download::<GpuLight>(
            &self.device,
            &self.queue,
            &self.light,
            bytes::<GpuLight>(rows.len()),
        )?;
        let metrics = download::<[u32; 4]>(
            &self.device,
            &self.queue,
            &self.metrics,
            bytes::<[u32; 4]>(rows.len()),
        )?;
        if light.len() != rows.len() || metrics.len() != rows.len() {
            return Err("RTX direct result has incomplete rows".into());
        }
        let field = light
            .into_iter()
            .zip(metrics)
            .zip(rows)
            .map(
                |((packed_light, [edge, rays, fine_rect_rays, water_taps]), row)| {
                    let actual_water_taps =
                        usize::try_from(water_taps).map_err(|error| error.to_string())?;
                    if actual_water_taps != row.len() {
                        return Err(
                            "GPU direct water coverage does not match the active taps".to_owned()
                        );
                    }
                    Ok(DirectReceiver {
                        light: packed_light.into(),
                        refined: edge != 0,
                        rays: usize::try_from(rays).unwrap_or(0),
                        fine_rect_rays: usize::try_from(fine_rect_rays).unwrap_or(0),
                        water_taps: actual_water_taps,
                    })
                },
            )
            .collect::<Result<Vec<_>, String>>()?;
        if field.iter().any(|value| !value.light.is_finite()) {
            return Err("RTX direct result failed finite-light validation".into());
        }
        Ok(field)
    }
}
