//! The hardware denoiser and authored recovery share a resident texel buffer.
//! The atlas writer reuses that buffer and returns packed upload-ready pages.

use std::cell::RefCell;
use std::collections::BTreeMap;

use super::super::super::{
    Chart, LightmapFailure, LightmapPatch, LightmapTexel, SolvedChart, chart_fill_eligibility,
    filter,
};
use super::super::{SurfacePostReport, full_transport_required, record, request};
use super::{
    Accumulator, Arc, AtomicBool, GpuLight, GpuReceiver, Instant, Ordering, Parameters, Pod,
    RtxBakeReport, SceneData, TransportReceiver, TransportScene, Usage, Zeroable, buffer_binding,
    bytes, device, download, elapsed_ms, index, map_copies, transport_pipeline, upload, vector,
    xyz,
};

const TEXELS_PER_TILE: usize = 65_536;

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
    pub(in super::super::super) filter_index: &'a std::sync::OnceLock<filter::SurfaceIndex>,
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
    failed: Arc<AtomicBool>,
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

/// Each completed layer moves its unique texel allocation into this map.
/// Atlas assembly removes its input first, then charges it as a batch binding.
pub(in super::super) fn retained_bytes(device: &wgpu::Device) -> u64 {
    RESIDENT.with(|buffers| {
        buffers
            .borrow()
            .values()
            .filter(|layer| layer.device == *device)
            .map(|layer| layer.texels.size())
            .fold(0, u64::saturating_add)
    })
}

type PostResult = (Vec<LightmapTexel>, Resident, f64);

pub(in super::super::super) fn process(
    input: &PostInput<'_>,
) -> Result<Option<PostResult>, LightmapFailure> {
    let Some(mut report) = request().filter(|report| report.full_transport) else {
        return Ok(None);
    };
    let output = match execute(input, &mut report) {
        Ok((values, resident, stats)) => {
            let total = stats.planning_ms
                + stats.setup_ms
                + stats.packing_ms
                + stats.upload_wait_ms
                + stats.encode_submit_ms
                + stats.tile_wait_ms
                + stats.readback_ms;
            crate::engine::logging::info(format_args!(
                "[bake-rtx-post] denoised={} denoise_rays={} fill_targets={} filled={} fill_rays={} readback_batches=1",
                stats.denoised_texels,
                stats.denoise_rays,
                stats.fill_target_texels,
                stats.filled_texels,
                stats.fill_rays,
            ));
            report.surface_post.push(stats);
            Some((values, resident, total))
        }
        Err(reason) => {
            crate::engine::logging::warn(format_args!("[bake-rtx-post] GPU failure: {reason}"));
            report
                .surface_post_fallbacks
                .push(format!("surface filter and fill: {reason}"));
            None
        }
    };
    record(report);
    if output.is_none() && full_transport_required() {
        return Err(LightmapFailure::RtxRequired);
    }
    Ok(output)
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
    let geometry_plan = super::materials::Plan::new(input.scene, report)?;
    let surface_index = input
        .filter_index
        .get_or_init(|| filter::SurfaceIndex::new(input.charts, input.receivers));
    let stencil =
        filter::SurfaceFilter::new(input.scene, input.charts, input.receivers, surface_index);
    let mut stats = SurfacePostReport {
        planning_ms: elapsed_ms(start),
        ..SurfacePostReport::default()
    };
    let setup = Instant::now();
    let apply_fill = input.apply_fill && input.scene.receiver_target.len() == count;
    let (packed, mut parameters) = pack_recovery(input, apply_fill)?;
    parameters.materials = geometry_plan.layout().materials;
    let (buffers, geometry) = PostBuffers::new(geometry_plan, &packed, count)?;
    let (device, queue, failed) = geometry.context();
    let denoise = transport_pipeline(&device, "denoise_surfaces")?;
    drop(packed);
    let recovery = apply_fill.then(|| recovery_pipeline(&device)).transpose()?;
    let denoise_group = buffers.bind(&device, &denoise, &geometry, true)?;
    let recovery_group = recovery
        .as_ref()
        .map(|pipeline| buffers.bind(&device, pipeline, &geometry, false))
        .transpose()?;
    stats.setup_ms = elapsed_ms(setup);
    buffers.upload_indirect(&device, &queue, input.indirect, input.cancel, &mut stats)?;
    let mut pending = None;
    for (tile_index, receiver_tile) in input.receivers.chunks(TEXELS_PER_TILE).enumerate() {
        let first = tile_index.saturating_mul(TEXELS_PER_TILE);
        let end = first.saturating_add(receiver_tile.len());
        crate::engine::progress::stage(format!(
            "RTX lightmap post tile {}/{}",
            tile_index.saturating_add(1),
            count.div_ceil(TEXELS_PER_TILE)
        ));
        let plan_started = Instant::now();
        // Only host planning overlaps the prior tile. Drain it even when
        // planning fails or is cancelled, before reusing any GPU inputs.
        let plan = stencil.plan_taps(
            first,
            receiver_tile.len(),
            input.workers,
            input.cancel,
            GpuTap::from_tap,
        );
        stats.planning_ms += elapsed_ms(plan_started);
        if let Some((submission, ticket)) = pending.take() {
            PostBuffers::wait(&device, &failed, submission, &mut stats)?;
            drop(ticket);
        }
        check_cancel(input.cancel)?;
        let taps = plan.map_err(|error| error.name().to_owned())?;
        let packing = Instant::now();
        let direct = input
            .direct
            .get(first..end)
            .ok_or("RTX direct tile outside input")?;
        buffers.upload_tile(&queue, receiver_tile, direct, taps.as_flattened());
        let mut dispatch = parameters;
        let tile_count = index(receiver_tile.len())?;
        dispatch.dispatch = [index(first)?, tile_count, 0, 0];
        queue.write_buffer(&buffers.parameters, 0, bytemuck::bytes_of(&dispatch));
        stats.packing_ms += elapsed_ms(packing);
        let submission = PostBuffers::run(
            &device,
            &queue,
            (&denoise, &denoise_group),
            recovery.as_ref().zip(recovery_group.as_ref()),
            tile_count,
            &mut stats,
        )?;
        pending = Some((submission, filter_ticket(receiver_tile)));
    }
    if let Some((submission, ticket)) = pending {
        PostBuffers::wait(&device, &failed, submission, &mut stats)?;
        drop(ticket);
    }
    check_cancel(input.cancel)?;
    let readback = Instant::now();
    let values = buffers.finish(&device, &queue, count, &mut stats)?;
    if failed.load(Ordering::Relaxed) {
        return Err("GPU device failed during lightmap post-processing".into());
    }
    stats.readback_ms = elapsed_ms(readback);
    Ok((
        values,
        Resident {
            device,
            queue,
            texels: buffers.texels,
            count,
            failed,
        },
        stats,
    ))
}

fn filter_ticket(
    tile: &[crate::engine::lighting::transport::TransportReceiver],
) -> Option<std::sync::Arc<crate::engine::progress::Batch>> {
    crate::engine::progress::submitted(
        crate::engine::progress::BakeStep::Filter,
        tile.iter().map(|receiver| (receiver.position, None)),
    )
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
    let mut parameters = Parameters::default();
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
    transport_pipeline(device, "recover_surfaces")
}

struct PostBuffers {
    scene: wgpu::Buffer,
    receivers: wgpu::Buffer,
    lights: wgpu::Buffer,
    direct: wgpu::Buffer,
    taps: wgpu::Buffer,
    parameters: wgpu::Buffer,
    texels: wgpu::Buffer,
    counters: wgpu::Buffer,
}

impl PostBuffers {
    fn new(
        plan: super::materials::Plan,
        scene: &SceneData,
        count: usize,
    ) -> Result<(Self, Arc<super::materials::Geometry>), String> {
        let tile = count.min(TEXELS_PER_TILE);
        let texel_bytes = bytes::<GpuTexel>(count);
        let counter_bytes = bytes::<u32>(8);
        let readback_bytes = texel_bytes.saturating_add(counter_bytes);
        super::check_readback(plan.device(), readback_bytes)?;
        let admitted = plan.admit(
            device::check_storage_full,
            "surface-post",
            &[
                (
                    "scene and recovery targets",
                    bytes::<[f32; 4]>(scene.0.len()),
                ),
                (
                    "indirect light including cross-tile neighbors",
                    bytes::<GpuLight>(count),
                ),
                ("receiver tile", bytes::<GpuReceiver>(tile)),
                ("direct tile", bytes::<GpuLight>(tile)),
                ("filter taps", bytes::<GpuTap>(tile.saturating_mul(4))),
                ("processed texels", texel_bytes),
                ("post counters", counter_bytes),
            ],
            readback_bytes.saturating_add(bytes::<Parameters>(1)),
        )?;
        let geometry = admitted.build()?;
        let gpu = &geometry.device;
        let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let loaded = Self {
            scene: upload(gpu, "RTX post scene", &scene.0, Usage::STORAGE),
            receivers: device::storage(
                gpu,
                bytes::<GpuReceiver>(tile),
                "RTX post receiver tile",
                Usage::STORAGE | Usage::COPY_DST,
            ),
            lights: device::storage(
                gpu,
                bytes::<GpuLight>(count),
                "RTX post indirect light",
                Usage::STORAGE | Usage::COPY_DST,
            ),
            direct: device::storage(
                gpu,
                bytes::<GpuLight>(tile),
                "RTX post direct light tile",
                Usage::STORAGE | Usage::COPY_DST,
            ),
            taps: device::storage(
                gpu,
                bytes::<GpuTap>(tile.saturating_mul(4)),
                "RTX post stencil sample tile",
                Usage::STORAGE | Usage::COPY_DST,
            ),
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
                counter_bytes,
                "RTX post counts",
                Usage::STORAGE | Usage::COPY_SRC,
            ),
        };
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok((loaded, geometry))
    }

    fn upload_indirect(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        input: &[Accumulator],
        cancel: Option<&AtomicBool>,
        stats: &mut SurfacePostReport,
    ) -> Result<(), String> {
        // Chart seams can address texels anywhere in the source atlas. Keep the
        // complete indirect field resident instead of clipping the stencil at
        // tile boundaries. Only the receiver, direct and tap data are tiled.
        // Borrow at most the staging space a single admitted filter tile uses.
        // No tile writes overlap these disjoint uploads. Keep the existing
        // light upload bound even if the device allows a much larger buffer.
        let staging = self
            .receivers
            .size()
            .saturating_add(self.direct.size())
            .saturating_add(self.taps.size())
            .min(device.limits().max_buffer_size)
            .min(bytes::<GpuLight>(super::LIGHT_UPLOAD_CHUNK));
        let chunks = staging
            .checked_div(bytes::<GpuLight>(TEXELS_PER_TILE))
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(1)
            .max(1);
        let mut packed = Vec::with_capacity(TEXELS_PER_TILE.min(input.len()));
        let mut offset = 0;
        for window in input.chunks(chunks.saturating_mul(TEXELS_PER_TILE)) {
            let packing = Instant::now();
            for values in window.chunks(TEXELS_PER_TILE) {
                check_cancel(cancel)?;
                packed.clear();
                packed.extend(values.iter().map(GpuLight::from));
                queue.write_buffer(&self.lights, offset, bytemuck::cast_slice(&packed));
                offset = offset.saturating_add(bytes::<GpuLight>(packed.len()));
            }
            stats.packing_ms += elapsed_ms(packing);
            let submit = Instant::now();
            let submission = queue
                .submit([])
                .ok_or("GPU post upload submission failed")?;
            stats.encode_submit_ms += elapsed_ms(submit);
            stats.upload_submissions = stats.upload_submissions.saturating_add(1);
            let wait = Instant::now();
            device::wait(device, submission)?;
            stats.upload_wait_ms += elapsed_ms(wait);
        }
        Ok(())
    }

    fn upload_tile(
        &self,
        queue: &wgpu::Queue,
        input: &[TransportReceiver],
        direct: &[Accumulator],
        taps: &[GpuTap],
    ) {
        let receivers = input
            .iter()
            .map(|receiver| GpuReceiver {
                position_surface: vector(receiver.position, 0.0),
                origin: vector(receiver.ray_origin, 0.0),
                normal: vector(receiver.normal, 0.0),
                attenuation: vector(receiver.attenuation, 0.0),
                ..GpuReceiver::zeroed()
            })
            .collect::<Vec<_>>();
        let packed_direct = direct.iter().map(GpuLight::from).collect::<Vec<_>>();
        queue.write_buffer(&self.receivers, 0, bytemuck::cast_slice(&receivers));
        queue.write_buffer(&self.direct, 0, bytemuck::cast_slice(&packed_direct));
        queue.write_buffer(&self.taps, 0, bytemuck::cast_slice(taps));
    }

    fn bind(
        &self,
        device: &wgpu::Device,
        pipeline: &wgpu::ComputePipeline,
        geometry: &super::materials::Geometry,
        denoise: bool,
    ) -> Result<wgpu::BindGroup, String> {
        let layout = pipeline.get_bind_group_layout(0);
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: geometry.acceleration.as_binding(),
            },
            buffer_binding(1, &self.receivers),
            buffer_binding(18, &geometry.data),
            buffer_binding(5, &self.parameters),
            buffer_binding(6, &self.counters),
            buffer_binding(9, &self.texels),
        ];
        if denoise {
            entries.extend([
                buffer_binding(3, &self.lights),
                buffer_binding(8, &self.taps),
                buffer_binding(10, &self.direct),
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
        Ok(group)
    }

    fn run(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        denoise: (&wgpu::ComputePipeline, &wgpu::BindGroup),
        recovery: Option<(&wgpu::ComputePipeline, &wgpu::BindGroup)>,
        count: u32,
        stats: &mut SurfacePostReport,
    ) -> Result<wgpu::SubmissionIndex, String> {
        let start = Instant::now();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        // Recovery reads the denoised texels. End the first pass before
        // opening the second, keeping the tile inputs immutable through both.
        for (pipeline, group) in std::iter::once(denoise).chain(recovery) {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(count.div_ceil(64), 1, 1);
            stats.dispatches = stats.dispatches.saturating_add(1);
        }
        let submission = queue
            .submit([encoder.finish()])
            .ok_or("GPU postprocess submission failed")?;
        stats.encode_submit_ms += elapsed_ms(start);
        stats.tile_submissions = stats.tile_submissions.saturating_add(1);
        Ok(submission)
    }

    fn wait(
        device: &wgpu::Device,
        failed: &AtomicBool,
        submission: wgpu::SubmissionIndex,
        stats: &mut SurfacePostReport,
    ) -> Result<(), String> {
        let wait = Instant::now();
        device::wait(device, submission)?;
        stats.tile_wait_ms += elapsed_ms(wait);
        if failed.load(Ordering::Relaxed) {
            return Err(format!(
                "GPU device failed on lightmap post tile {}",
                stats.tile_submissions
            ));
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
