//! The hardware denoiser and authored recovery share a resident texel buffer.
//! The atlas writer reuses that buffer and returns packed upload-ready pages.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::super::super::{
    Chart, LightmapPatch, LightmapTexel, SolvedChart, chart_fill_eligibility, filter,
};
use super::super::{SurfacePostReport, record, request};
use super::{
    Accumulator, AtomicBool, GpuLight, GpuReceiver, Instant, Ordering, Parameters, Pod,
    RtxBakeReport, SceneData, TransportReceiver, TransportScene, Usage, Zeroable, buffer_binding,
    bytes, device, download, elapsed_ms, index, map_copies, pipeline_and_acceleration, upload,
    vector, xyz,
};

mod atlas;
pub(in crate::engine::lighting) use atlas::assemble_resident_atlas;

thread_local! {
    static RESIDENT: RefCell<BTreeMap<usize, Resident>> = const { RefCell::new(BTreeMap::new()) };
}

pub(in crate::engine::lighting) struct ResidentScope(BTreeMap<usize, Resident>);

impl ResidentScope {
    pub(in crate::engine::lighting) fn new() -> Self {
        Self(RESIDENT.with(RefCell::take))
    }
}

impl Drop for ResidentScope {
    fn drop(&mut self) {
        RESIDENT.with(|resident| {
            let _previous = resident.replace(std::mem::take(&mut self.0));
        });
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuTap {
    indices: [u32; 4],
    weights: [f32; 4],
    position: [f32; 4],
}

impl GpuTap {
    fn from_tap(sample: Option<filter::SurfaceTap>) -> Self {
        sample.map_or_else(
            || Self {
                indices: [u32::MAX; 4],
                ..Self::zeroed()
            },
            |tap| Self {
                indices: tap
                    .indices
                    .map(|index| u32::try_from(index).unwrap_or(u32::MAX)),
                weights: tap.weights,
                position: vector(tap.position, 0.0),
            },
        )
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuTexel {
    irradiance: [f32; 4],
    direction: [f32; 4],
}

pub(in super::super::super) struct PostInput<'a> {
    pub(in super::super::super) scene: &'a TransportScene,
    pub(in super::super::super) charts: &'a [(LightmapPatch, Chart)],
    pub(in super::super::super) receivers: &'a [TransportReceiver],
    pub(in super::super::super) indirect: &'a [Accumulator],
    pub(in super::super::super) direct: &'a [Accumulator],
    pub(in super::super::super) workers: usize,
    pub(in super::super::super) apply_fill: bool,
    pub(in super::super::super) cancel: Option<&'a AtomicBool>,
}

pub(in super::super::super) struct Resident {
    device: wgpu::Device,
    queue: wgpu::Queue,
    texels: wgpu::Buffer,
    count: usize,
}

fn key(charts: &[SolvedChart]) -> Option<usize> {
    charts.first().map(|chart| chart.texels.as_ptr().addr())
}

pub(in super::super::super) fn retain(charts: &[SolvedChart], resident: Resident) {
    if let Some(key) = key(charts) {
        RESIDENT.with(|buffers| {
            let _old = buffers.borrow_mut().insert(key, resident);
        });
    }
}

pub(in super::super::super) fn process(
    input: &PostInput<'_>,
) -> Option<(Vec<LightmapTexel>, Resident, f64, f64)> {
    let mut report = request().filter(|report| report.full_transport)?;
    let output = match execute(input, &mut report) {
        Ok((values, resident, stats)) => {
            let denoise = stats.planning_ms + stats.setup_ms + stats.denoise_ms;
            let fill = stats.fill_ms;
            crate::engine::logging::info(format_args!(
                "[bake-rtx-post] denoised={} denoise_rays={} fill_targets={} filled={} fill_rays={} readback_batches=1",
                stats.denoised_texels,
                stats.denoise_rays,
                stats.fill_target_texels,
                stats.filled_texels,
                stats.fill_rays,
            ));
            report.surface_post.push(stats);
            Some((values, resident, denoise, fill))
        }
        Err(reason) => {
            crate::engine::logging::warn(format_args!("[bake-rtx-post] using CPU: {reason}"));
            report.surface_post_fallbacks.push(reason);
            None
        }
    };
    record(report);
    output
}

fn execute(
    input: &PostInput<'_>,
    report: &mut RtxBakeReport,
) -> Result<(Vec<LightmapTexel>, Resident, SurfacePostReport), String> {
    let start = Instant::now();
    check_cancel(input.cancel)?;
    check_mode()?;
    let count = input.receivers.len();
    if count == 0 || count != input.indirect.len() || count != input.direct.len() {
        return Err("unaligned RTX filter input".into());
    }
    let (vertices, _) = device::ProofIndex::transport_geometry(input.scene)?;
    let plan = filter::plan_taps(
        input.scene,
        input.charts,
        input.receivers,
        input.workers,
        input.cancel,
    )
    .map_err(|error| error.name().to_owned())?;
    let taps = plan
        .into_iter()
        .flatten()
        .map(GpuTap::from_tap)
        .collect::<Vec<_>>();
    let mut stats = SurfacePostReport {
        planning_ms: elapsed_ms(start),
        ..SurfacePostReport::default()
    };
    let setup = Instant::now();
    let apply_fill = input.apply_fill && input.scene.receiver_target.len() == count;
    let (packed, parameters) = pack_recovery(input, apply_fill)?;
    let (device, queue, failed) = device::open_device(report)?;
    let lights = input
        .indirect
        .iter()
        .chain(input.direct)
        .map(GpuLight::from)
        .collect::<Vec<_>>();
    let receivers = input
        .receivers
        .iter()
        .map(|receiver| GpuReceiver {
            position_surface: vector(receiver.position, 0.0),
            origin: vector(receiver.ray_origin, 0.0),
            normal: vector(receiver.normal, 0.0),
            attenuation: vector(receiver.attenuation, 0.0),
            ..GpuReceiver::zeroed()
        })
        .collect::<Vec<_>>();
    let buffers = PostBuffers::new(&device, &packed, &lights, &receivers, &taps)?;
    let (denoise, acceleration) =
        pipeline_and_acceleration(&device, &queue, &vertices, "denoise_surfaces")?;
    let recovery_program = apply_fill.then(|| recovery_pipeline(&device)).transpose()?;
    stats.setup_ms = elapsed_ms(setup);
    let start_denoise = Instant::now();
    crate::engine::progress::stage("RTX filtering indirect light");
    buffers.run(
        &device,
        &queue,
        &denoise,
        &acceleration,
        count,
        parameters,
        input.cancel,
        true,
    )?;
    stats.denoise_ms = elapsed_ms(start_denoise);
    if let Some(recovery) = recovery_program.as_ref() {
        crate::engine::progress::stage("RTX receiver recovery");
        let start_fill = Instant::now();
        buffers.run(
            &device,
            &queue,
            recovery,
            &acceleration,
            count,
            parameters,
            input.cancel,
            false,
        )?;
        stats.fill_ms = elapsed_ms(start_fill);
    }
    let readback = Instant::now();
    let values = buffers.finish(&device, &queue, count, &mut stats)?;
    if failed.load(Ordering::Relaxed) {
        return Err("Vulkan device failed during lightmap post-processing".into());
    }
    stats.readback_ms = elapsed_ms(readback);
    Ok((
        values,
        Resident {
            device,
            queue,
            texels: buffers.texels,
            count,
        },
        stats,
    ))
}

fn check_mode() -> Result<(), String> {
    if crate::engine::lighting::transport::diagnostics::enabled() {
        return Err("the per-stage diagnostic dump requires the CPU filter".into());
    }
    if matches!(
        std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref(),
        Ok("dispatch" | "post")
    ) {
        return Err("injected RTX surface post failure".into());
    }
    Ok(())
}

fn pack_recovery(
    input: &PostInput<'_>,
    apply_fill: bool,
) -> Result<(SceneData, Parameters), String> {
    let mut packed = SceneData::default();
    let mut parameters = Parameters {
        grid: [0, 0, 0, index(input.receivers.len())?],
        ..Parameters::default()
    };
    if apply_fill {
        parameters.sources =
            packed.add_sources(input.scene, &baseline_emitters(input.scene), false, 3)?;
        parameters.grid[2] = packed.append(
            chart_fill_eligibility(input.charts)
                .zip(&input.scene.receiver_target)
                .map(|(eligible, &target)| vector(if eligible { target } else { [0.0; 3] }, 0.0)),
        )?;
        parameters.volume[0] = u32::from(input.scene.emitters.is_empty());
    } else {
        let _unused = packed.append([[0.0; 4]])?;
    }
    Ok((packed, parameters))
}

pub(super) fn baseline_emitters(scene: &TransportScene) -> Vec<usize> {
    scene
        .emitters
        .iter()
        .enumerate()
        .filter(|(_, light)| light.switchable.is_none() && light.intensity > 0.0)
        .map(|(index, _)| index)
        .collect()
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), String> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("RTX lightmap post-processing cancelled".into());
    }
    Ok(())
}

fn recovery_pipeline(device: &wgpu::Device) -> Result<wgpu::ComputePipeline, String> {
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::include_wgsl!("../full_transport.wgsl"));
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("Places RTX authored baseline recovery"),
        layout: None,
        module: &shader,
        entry_point: Some("recover_surfaces"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    if let Some(error) = pollster::block_on(scope.pop()) {
        return Err(error.to_string());
    }
    Ok(pipeline)
}

struct PostBuffers {
    scene: wgpu::Buffer,
    receivers: wgpu::Buffer,
    lights: wgpu::Buffer,
    taps: wgpu::Buffer,
    parameters: wgpu::Buffer,
    texels: wgpu::Buffer,
    counters: wgpu::Buffer,
}

impl PostBuffers {
    fn new(
        gpu: &wgpu::Device,
        scene: &SceneData,
        lights: &[GpuLight],
        receivers: &[GpuReceiver],
        taps: &[GpuTap],
    ) -> Result<Self, String> {
        let count = receivers.len();
        let limit = gpu.limits().max_storage_buffer_binding_size;
        if [
            bytes::<[f32; 4]>(scene.0.len()),
            bytes::<GpuLight>(lights.len()),
            bytes::<GpuReceiver>(count),
            bytes::<GpuTap>(taps.len()),
            bytes::<GpuTexel>(count),
        ]
        .into_iter()
        .any(|size| size > limit)
        {
            return Err("RTX post-processing input exceeds the storage binding limit".into());
        }
        let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let loaded = Self {
            scene: upload(gpu, "RTX post scene", &scene.0, Usage::STORAGE),
            receivers: upload(gpu, "RTX post receivers", receivers, Usage::STORAGE),
            lights: upload(gpu, "RTX post incoming light", lights, Usage::STORAGE),
            taps: upload(gpu, "RTX post stencil samples", taps, Usage::STORAGE),
            parameters: device::storage(
                gpu,
                bytes::<Parameters>(1),
                "RTX post parameters",
                Usage::UNIFORM | Usage::COPY_DST,
            ),
            texels: device::storage(
                gpu,
                bytes::<GpuTexel>(count),
                "RTX processed lightmap texels",
                Usage::STORAGE | Usage::COPY_SRC,
            ),
            counters: device::storage(
                gpu,
                bytes::<u32>(8),
                "RTX post counts",
                Usage::STORAGE | Usage::COPY_SRC,
            ),
        };
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok(loaded)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The two kernels share buffers and cancellation, with distinct layouts and dispatch parameters."
    )]
    fn run(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pipeline: &wgpu::ComputePipeline,
        acceleration: &wgpu::Tlas,
        receivers: usize,
        mut parameters: Parameters,
        cancel: Option<&AtomicBool>,
        denoise: bool,
    ) -> Result<(), String> {
        let layout = pipeline.get_bind_group_layout(0);
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: acceleration.as_binding(),
            },
            buffer_binding(1, &self.receivers),
            buffer_binding(5, &self.parameters),
            buffer_binding(6, &self.counters),
            buffer_binding(9, &self.texels),
        ];
        if denoise {
            entries.extend([
                buffer_binding(3, &self.lights),
                buffer_binding(8, &self.taps),
            ]);
        } else {
            entries.push(buffer_binding(2, &self.scene));
        }
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Places RTX lightmap post"),
            layout: &layout,
            entries: &entries,
        });
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(error.to_string());
        }
        let count = index(receivers)?;
        for first in (0..count).step_by(65_536) {
            check_cancel(cancel)?;
            let batch = count.saturating_sub(first).min(65_536);
            parameters.dispatch = [first, batch, 0, 0];
            queue.write_buffer(&self.parameters, 0, bytemuck::bytes_of(&parameters));
            let mut encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(batch.div_ceil(64), 1, 1);
            }
            device::wait(device, queue.submit([encoder.finish()]))?;
        }
        Ok(())
    }

    fn finish(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        count: usize,
        stats: &mut SurfacePostReport,
    ) -> Result<Vec<LightmapTexel>, String> {
        let buffers = [
            (&self.texels, self.texels.size()),
            (&self.counters, self.counters.size()),
        ];
        map_copies(device, queue, &buffers, |mapped| {
            Self::decode(mapped, count, stats)
        })
    }

    fn decode(
        mapped: &[u8],
        count: usize,
        stats: &mut SurfacePostReport,
    ) -> Result<Vec<LightmapTexel>, String> {
        let split = usize::try_from(bytes::<GpuTexel>(count)).map_err(|error| error.to_string())?;
        let (texels, counters) = mapped
            .split_at_checked(split)
            .ok_or("truncated RTX post readback")?;
        let values =
            bytemuck::try_cast_slice::<_, GpuTexel>(texels).map_err(|error| error.to_string())?;
        let counts =
            bytemuck::try_cast_slice::<_, u32>(counters).map_err(|error| error.to_string())?;
        let [
            invalid,
            denoise_rays,
            fill_rays,
            filled,
            denoised,
            fill_targets,
            ..,
        ] = counts
        else {
            return Err("RTX post-processing counters are incomplete".into());
        };
        if *invalid != 0 || *denoised != index(count)? || values.len() != count {
            return Err("RTX post-processing coverage or directional energy check failed".into());
        }
        stats.denoised_texels = *denoised;
        stats.denoise_rays = *denoise_rays;
        stats.fill_rays = *fill_rays;
        stats.filled_texels = *filled;
        stats.fill_target_texels = *fill_targets;
        values
            .iter()
            .map(|value| {
                let texel = LightmapTexel {
                    irradiance: xyz(value.irradiance),
                    direction: xyz(value.direction),
                    axis: [0.5, 0.5],
                };
                if texel.is_finite() && texel.irradiance.iter().all(|channel| *channel >= 0.0) {
                    Ok(texel)
                } else {
                    Err("non-finite or negative RTX lightmap".into())
                }
            })
            .collect()
    }
}
