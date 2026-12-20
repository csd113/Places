//! RTX diffuse solve. Geometry, radiance and directional moments stay on the
//! device through every bounce order. Readback returns the complete field.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, atomic::Ordering, mpsc};
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use wgpu::{BufferUsages as Usage, util::DeviceExt as _};

use super::super::{
    Accumulator, AtomicBool, LightFalloff, RadianceCache, SolveOptions, TransportReceiver,
    TransportScene, WaterShape, add_scaled, hemisphere_sequence, patch_normal,
    surface_gather_rotation,
};
use super::{DiffuseReport, HardwareBackend, RtxBakeReport, device};

pub(super) mod chart_water;
pub(in super::super) mod direct;
pub(in super::super) mod indirect;
pub(super) mod material_albedo;
mod materials;
pub(in crate::engine::lighting) mod post;
pub(in super::super) mod probes;
pub(super) mod wall_shadows;

#[cfg(test)]
#[path = "../../../tests/transport_diffuse.rs"]
mod tests;

// Dense bounce commands can be aborted by Metal for impacting interactivity.
// Count both layers in the work budget and keep at most four commands in flight.
fn diffuse_batch(hardware: HardwareBackend, layers: usize) -> Result<(u32, usize), String> {
    let logical_rows: usize = match hardware {
        HardwareBackend::Metal => 256,
        HardwareBackend::Vulkan => 4_096,
    };
    let rows = logical_rows
        .checked_div(layers)
        .filter(|&size| size > 0)
        .ok_or("invalid diffuse batch")?;
    Ok((index(rows)?, logical_rows.saturating_mul(4)))
}

const fn bounce_kernel(hardware: HardwareBackend) -> &'static str {
    match hardware {
        HardwareBackend::Metal => "bounce_metal",
        HardwareBackend::Vulkan => "bounce",
    }
}

const DIRECTIONS_PER_ORDER: usize = super::super::MAX_BOUNCE_RAYS;
const LIGHT_UPLOAD_CHUNK: usize = 262_144;
const READBACK_TILE: usize = 262_144;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuReceiver {
    position_surface: [f32; 4],
    origin: [f32; 4],
    normal: [f32; 4],
    attenuation: [f32; 4],
    rotation_01: [f32; 4],
    rotation_2: [f32; 4],
}

impl From<&TransportReceiver> for GpuReceiver {
    fn from(receiver: &TransportReceiver) -> Self {
        let (sin0, cos0) = surface_gather_rotation(receiver.position, 0);
        let (sin1, cos1) = surface_gather_rotation(receiver.position, 1);
        let (sin2, cos2) = surface_gather_rotation(receiver.position, 2);
        Self {
            position_surface: vector(receiver.position, f32::from_bits(receiver.surface)),
            origin: vector(receiver.ray_origin, 0.0),
            normal: vector(receiver.normal, 0.0),
            attenuation: vector(receiver.attenuation, 0.0),
            rotation_01: [sin0, cos0, sin1, cos1],
            rotation_2: [sin2, cos2, 0.0, 0.0],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuLight {
    irradiance: [f32; 4],
    red: [f32; 4],
    green: [f32; 4],
    blue: [f32; 4],
    surface: [f32; 4],
}

impl From<&Accumulator> for GpuLight {
    fn from(light: &Accumulator) -> Self {
        let [red, green, blue] = light.moment;
        Self {
            irradiance: vector(light.irradiance, 0.0),
            red: vector(red, 0.0),
            green: vector(green, 0.0),
            blue: vector(blue, 0.0),
            surface: vector(light.surface_light, 0.0),
        }
    }
}

impl From<GpuLight> for Accumulator {
    fn from(light: GpuLight) -> Self {
        Self {
            irradiance: xyz(light.irradiance),
            moment: [xyz(light.red), xyz(light.green), xyz(light.blue)],
            surface_light: xyz(light.surface),
        }
    }
}

const fn vector([x, y, z]: [f32; 3], w: f32) -> [f32; 4] {
    [x, y, z, w]
}

const fn xyz([x, y, z, _]: [f32; 4]) -> [f32; 3] {
    [x, y, z]
}

fn index(value: usize) -> Result<u32, String> {
    u32::try_from(value).map_err(|error| error.to_string())
}

#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct Parameters {
    dispatch: [u32; 4],
    surfaces: [u32; 4],
    sources: [u32; 4],
    grid: [u32; 4],
    dimensions: [u32; 4],
    volume: [u32; 4],
    min_cell: [f32; 4],
    sky: [f32; 4],
    selected: [u32; 4],
    recovery: [u32; 4],
    materials: [u32; 4],
    window: [u32; 4],
}

#[derive(Default)]
struct SceneData(Vec<[f32; 4]>);

impl SceneData {
    fn append(&mut self, data: impl IntoIterator<Item = [f32; 4]>) -> Result<u32, String> {
        let start = index(self.0.len())?;
        self.0.extend(data);
        Ok(start)
    }

    fn append_indices(&mut self, values: impl IntoIterator<Item = u32>) -> Result<u32, String> {
        self.append(
            values
                .into_iter()
                .map(|entry| [f32::from_bits(entry), 0.0, 0.0, 0.0]),
        )
    }

    fn add_surface_triangles(&mut self, scene: &TransportScene) -> Result<u32, String> {
        self.append(scene.triangles.iter().flat_map(|tri| {
            let [a, b, c] = tri.shading_normals;
            [tri.p0, tri.normal, a, b, c, tri.albedo].map(|data| vector(data, 0.0))
        }))
    }

    fn add_surfaces(&mut self, cache: &RadianceCache) -> Result<[u32; 4], String> {
        let surface = cache
            .surface
            .as_ref()
            .ok_or("RTX gather requires the surface chart cache")?;
        let charts = index(self.0.len())?;
        for &(patch, chart, first) in surface.charts() {
            let (width, height) = patch.extent_m();
            let _offset = self.append([
                vector(patch.origin, f32::from(u8::from(patch.is_triangular()))),
                vector(patch.u_axis, width),
                vector(patch.v_axis, height),
                vector(patch.diagonal_correction, 0.0),
                vector(patch_normal(&patch), 0.0),
                [
                    f32::from_bits(index(first)?),
                    f32::from_bits(chart.width),
                    f32::from_bits(chart.height),
                    0.0,
                ],
            ])?;
        }
        let mut chart_indices = Vec::new();
        let mut ranges = Vec::new();
        for entries in surface.charts_by_surface() {
            let first = index(chart_indices.len())?;
            for &chart in entries {
                chart_indices.push(index(chart)?);
            }
            ranges.push([
                f32::from_bits(first),
                f32::from_bits(index(chart_indices.len())?),
                0.0,
                0.0,
            ]);
        }
        Ok([
            0, // Triangles start at zero in the immutable geometry binding.
            charts,
            self.append(ranges)?,
            self.append_indices(chart_indices)?,
        ])
    }

    fn add_cells(&mut self, cache: &RadianceCache) -> Result<(u32, u32), String> {
        let mut sample_data = Vec::new();
        let mut ranges = Vec::new();
        for cell in &cache.cells {
            let first = index(sample_data.len())?;
            for entry in cell {
                sample_data.push([
                    f32::from_bits(index(entry.receiver)?),
                    entry.distance,
                    0.0,
                    0.0,
                ]);
            }
            ranges.push([
                f32::from_bits(first),
                f32::from_bits(index(sample_data.len())?),
                0.0,
                0.0,
            ]);
        }
        Ok((self.append(ranges)?, self.append(sample_data)?))
    }

    fn add_sources(
        &mut self,
        scene: &TransportScene,
        emitters: &[usize],
        global: bool,
        taps: u8,
    ) -> Result<[u32; 4], String> {
        let tap = usize::from(taps.clamp(1, 3).saturating_sub(1));
        let local_start = index(self.0.len())?;
        for &id in emitters {
            let light = scene.emitters.get(id).ok_or("invalid RTX local emitter")?;
            let prepared = scene
                .prepared_emitters
                .get(id)
                .ok_or("missing RTX emitter samples")?;
            let (horizontal_x, horizontal_z) = prepared.horizontal_extents;
            let mode = match light.falloff {
                LightFalloff::Smooth => 0_u32,
                LightFalloff::Linear => 1,
                LightFalloff::Constant => 2,
            };
            let _offset = self.append([
                vector(light.position, light.range),
                vector(light.color, prepared.strength),
                [
                    horizontal_x,
                    horizontal_z,
                    f32::from_bits(mode),
                    f32::from_bits(u32::from(light.directional)),
                ],
            ])?;
            let samples = prepared.samples.get(tap).ok_or("invalid RTX tap count")?;
            let weight = 1.0
                / f32::from(
                    u8::try_from(samples.len())
                        .map_err(|error| error.to_string())?
                        .max(1),
                );
            let _samples = self.append((0..9).map(|item| {
                samples
                    .get(item)
                    .map_or([0.0; 4], |&sample| vector(sample, weight))
            }))?;
        }
        let global_start = index(self.0.len())?;
        let mut count = 0_usize;
        if global {
            for (light, prepared) in scene
                .global_lights
                .iter()
                .zip(&scene.prepared_global_lights)
            {
                let directions = prepared
                    .directions
                    .get(tap)
                    .ok_or("invalid RTX global taps")?;
                let weight = *prepared
                    .weights
                    .get(tap)
                    .ok_or("missing RTX global weight")?;
                let shadow = f32::from(u8::from(light.cast_shadows));
                let _offset = self.append(
                    directions
                        .iter()
                        .flat_map(|&direction| [vector(direction, shadow), vector(weight, 0.0)]),
                )?;
                count = count.saturating_add(directions.len());
            }
        }
        Ok([
            local_start,
            index(emitters.len())?,
            global_start,
            index(count)?,
        ])
    }

    fn add_water(&mut self, scene: &TransportScene, sky: bool) -> Result<[u32; 4], String> {
        let first = self.append(scene.water.iter().flat_map(|body| {
            let radius = if body.shape == WaterShape::Circle {
                body.radius
            } else {
                0.0
            };
            [
                [body.x0, body.x1, body.z0, body.z1],
                [body.surface_y, body.bottom_y, radius, 0.0],
                vector(body.extinction, 0.0),
            ]
        }))?;
        Ok([first, index(scene.water.len())?, u32::from(sky), 0])
    }
}

pub(in super::super) struct DiffuseInput<'a> {
    pub scene: &'a TransportScene,
    pub receivers: &'a [TransportReceiver],
    pub emitters: &'a [usize],
    pub cache: &'a RadianceCache,
    pub options: SolveOptions,
    pub global: bool,
    pub cancel: Option<&'a AtomicBool>,
}

#[derive(Default)]
struct Resident {
    geometry: Option<Arc<materials::Geometry>>,
    device: Option<wgpu::Device>,
    pipelines: BTreeMap<&'static str, wgpu::ComputePipeline>,
}

thread_local! {
    static RESIDENT: RefCell<Option<Resident>> = const { RefCell::new(None) };
}

/// Restores the caller's resident pipelines and structures when one attempt ends.
pub(in crate::engine::lighting) struct ResidentScope(Option<Resident>);

impl ResidentScope {
    pub(in crate::engine::lighting) fn new() -> Self {
        Self(RESIDENT.with(|slot| slot.replace(Some(Resident::default()))))
    }
}

impl Drop for ResidentScope {
    fn drop(&mut self) {
        RESIDENT.with(|slot| {
            let _previous = slot.replace(self.0.take());
        });
    }
}

fn resident_pipeline(
    gpu: &wgpu::Device,
    entry: &'static str,
    build: impl FnOnce() -> Result<wgpu::ComputePipeline, String>,
) -> Result<wgpu::ComputePipeline, String> {
    let cached = RESIDENT.with(|slot| {
        slot.borrow().as_ref().and_then(|resident| {
            (resident.device.as_ref() == Some(gpu))
                .then(|| resident.pipelines.get(entry).cloned())
                .flatten()
        })
    });
    if let Some(pipeline) = cached {
        return Ok(pipeline);
    }
    let pipeline = build()?;
    RESIDENT.with(|slot| {
        if let Some(resident) = slot.borrow_mut().as_mut() {
            if resident.device.as_ref() != Some(gpu) {
                resident.device = Some(gpu.clone());
                resident.geometry = None;
                resident.pipelines.clear();
            }
            let _previous = resident.pipelines.insert(entry, pipeline.clone());
        }
    });
    Ok(pipeline)
}

pub(super) fn resident_geometry_bytes(device: &wgpu::Device) -> u64 {
    RESIDENT.with(|slot| {
        slot.borrow()
            .as_ref()
            .and_then(|resident| resident.geometry.as_ref())
            .filter(|geometry| geometry.device == *device)
            .map_or(0, |geometry| geometry.data.size())
    })
}

struct Compute {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    groups: [wgpu::BindGroup; 2],
    params: wgpu::Buffer,
    receivers: wgpu::Buffer,
    scene: wgpu::Buffer,
    geometry: Arc<materials::Geometry>,
    probe_activation: Option<wgpu::Buffer>,
    counter_readback: wgpu::Buffer,
    total: wgpu::Buffer,
    auxiliary: wgpu::Buffer,
    counters: wgpu::Buffer,
    failed: Arc<AtomicBool>,
}

fn bytes<T: Pod>(count: usize) -> u64 {
    u64::try_from(count.saturating_mul(std::mem::size_of::<T>())).unwrap_or(u64::MAX)
}

fn upload<T: Pod>(
    device: &wgpu::Device,
    label: &'static str,
    data: &[T],
    usage: Usage,
) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage,
    })
}

fn buffer_binding(binding: u32, buffer: &wgpu::Buffer) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry {
        binding,
        resource: buffer.as_entire_binding(),
    }
}

fn order_groups(
    gpu: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    shared: &[wgpu::BindGroupEntry<'_>],
    activation: Option<&wgpu::Buffer>,
    first: &wgpu::Buffer,
    auxiliary: &wgpu::Buffer,
    total: Option<&wgpu::Buffer>,
) -> [wgpu::BindGroup; 2] {
    [[first, auxiliary], [auxiliary, first]].map(|[read, write]| {
        let mut entries = shared.to_vec();
        entries.extend([buffer_binding(3, read), buffer_binding(4, write)]);
        if let Some(buffer) = total {
            entries.push(buffer_binding(7, buffer));
        }
        if let Some(buffer) = activation {
            entries.push(buffer_binding(11, buffer));
        }
        gpu.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Places RTX transport order"),
            layout,
            entries: &entries,
        })
    })
}

fn transport_pipeline(
    gpu: &wgpu::Device,
    entry: &'static str,
) -> Result<wgpu::ComputePipeline, String> {
    resident_pipeline(gpu, entry, || {
        let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = gpu.create_shader_module(wgpu::include_wgsl!("full_transport.wgsl"));
        let pipeline = gpu.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Places offline lighting transport"),
            layout: None,
            module: &module,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        validation_error
            .or(memory_error)
            .map_or(Ok(pipeline), |error| Err(error.to_string()))
    })
}

impl Compute {
    #[expect(
        clippy::too_many_lines,
        reason = "one probe setup with explicit Full memory admission"
    )]
    fn new(
        prepared: &[GpuReceiver],
        initial_light: &[GpuLight],
        probes: usize,
        packed: &SceneData,
        plan: materials::Plan,
        entry: &'static str,
    ) -> Result<Self, String> {
        let count = prepared.len();
        let light_bytes = bytes::<GpuLight>(count);
        let probe_bytes = bytes::<GpuLight>(probes);
        let activation_bytes = bytes::<[f32; 4]>(probes);
        let counter_bytes = bytes::<u32>(9);
        // The persistent counter staging buffer is live throughout. Activation
        // receipts and their copy retire before the activation field is read.
        let temporary = activation_bytes.max(bytes::<u32>(8).saturating_mul(2));
        let admitted = plan.admit(
            device::check_storage_full,
            "probe",
            &[
                ("receivers", bytes::<GpuReceiver>(count)),
                ("scene", bytes::<[f32; 4]>(packed.0.len())),
                ("previous order", light_bytes),
                ("next order", probe_bytes),
                ("accumulated light", probe_bytes),
                ("probe activation", activation_bytes),
                ("probe counters", counter_bytes),
            ],
            counter_bytes
                .saturating_add(bytes::<Parameters>(1))
                .saturating_add(temporary),
        )?;
        let geometry = admitted.build()?;
        let (device, queue, failed) = geometry.context();
        let pipeline = transport_pipeline(&device, entry)?;
        let memory_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let bindings_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let receivers = upload(&device, "Transport receivers", prepared, Usage::STORAGE);
        let counter_readback = staging(&device, counter_bytes);
        let probe_activation = (activation_bytes > 0).then(|| {
            device::storage(
                &device,
                activation_bytes,
                "GPU probe activation",
                Usage::STORAGE | Usage::COPY_SRC,
            )
        });
        let scene = upload(
            &device,
            "Transport scene data",
            &packed.0,
            Usage::STORAGE | Usage::COPY_DST,
        );
        let first = upload(
            &device,
            "Previous transport light",
            initial_light,
            Usage::STORAGE,
        );
        let auxiliary = device::storage(
            &device,
            probe_bytes,
            "Next transport light",
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let probe_initial = initial_light
            .get(initial_light.len().saturating_sub(probes)..)
            .unwrap_or_default();
        let total = upload(
            &device,
            "Transport accumulated light",
            probe_initial,
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let params = device::storage(
            &device,
            bytes::<Parameters>(1),
            "Transport parameters",
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let counters = device::storage(
            &device,
            counter_bytes,
            "Transport hardware counts",
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let groups = order_groups(
            &device,
            &pipeline.get_bind_group_layout(0),
            &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: geometry.acceleration.as_binding(),
                },
                buffer_binding(1, &receivers),
                buffer_binding(2, &scene),
                buffer_binding(18, &geometry.data),
                buffer_binding(5, &params),
                buffer_binding(6, &counters),
            ],
            probe_activation.as_ref(),
            &first,
            &auxiliary,
            Some(&total),
        );
        let validation_error = pollster::block_on(bindings_scope.pop());
        let memory_error = pollster::block_on(memory_scope.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok(Self {
            device,
            queue,
            pipeline,
            groups,
            params,
            receivers,
            scene,
            geometry,
            probe_activation,
            counter_readback,
            total,
            auxiliary,
            counters,
            failed,
        })
    }

    fn dispatch(
        &self,
        params: &Parameters,
        group: &wgpu::BindGroup,
    ) -> Result<wgpu::SubmissionIndex, String> {
        self.queue
            .write_buffer(&self.params, 0, bytemuck::bytes_of(params));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, group, &[]);
            let [_, count, _, _] = params.dispatch;
            pass.dispatch_workgroups(count, 1, 1);
        }
        encoder.copy_buffer_to_buffer(
            &self.counters,
            0,
            &self.counter_readback,
            0,
            self.counters.size(),
        );
        self.queue
            .submit([encoder.finish()])
            .ok_or_else(|| "GPU probe transport submission failed".into())
    }

    fn download<T: Pod>(&self, source: &wgpu::Buffer) -> Result<Vec<T>, String> {
        download(&self.device, &self.queue, source, source.size())
    }
}

struct BounceReceipt<'a> {
    input: &'a DiffuseInput<'a>,
    layer: usize,
    stamp: u32,
    batch: usize,
    pass: &'a str,
    missing: &'a mut super::CoverageFailure,
}

impl BounceReceipt<'_> {
    fn record(&mut self, index: usize) {
        let batch = index.checked_div(self.batch).unwrap_or_default();
        let first = batch.saturating_mul(self.batch);
        let receivers = self.input.receivers;
        if let Some(receiver) = receivers.get(index) {
            self.missing.missing(super::MissingSample::receiver(
                self.input.scene,
                receiver,
                index,
                first,
                first.saturating_add(self.batch).min(receivers.len()),
                batch,
                self.pass.into(),
            ));
        }
    }
}

/// Windowed diffuse bounce transport.
///
/// The receiver rows are uploaded in bounded windows, but the previous/next
/// light fields stay global. Every window of one bounce order is finished
/// before the next order starts, so a receiver's cache lookup always sees the
/// complete scene-wide previous field. Only the current pass is read back and
/// summed into the CPU accumulator, which removes the fourth full light field
/// from peak device storage.
struct Bounce {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    groups: [wgpu::BindGroup; 2],
    params: wgpu::Buffer,
    scene: wgpu::Buffer,
    first: wgpu::Buffer,
    readback: wgpu::Buffer,
    auxiliary: wgpu::Buffer,
    counters: wgpu::Buffer,
    failed: Arc<AtomicBool>,
}

impl Bounce {
    #[expect(
        clippy::too_many_lines,
        reason = "one Full transport setup with explicit memory admission"
    )]
    fn new(
        input: &DiffuseInput<'_>,
        packed: &SceneData,
        plan: materials::Plan,
        layers: usize,
        hardware: HardwareBackend,
    ) -> Result<Option<Self>, String> {
        let count = input.receivers.len();
        let light_bytes = bytes::<GpuLight>(count.saturating_mul(layers));
        let scene_bytes = bytes::<[f32; 4]>(packed.0.len());
        let receiver_bytes = bytes::<GpuReceiver>(count);
        let tile_bytes = bytes::<GpuLight>(READBACK_TILE.min(count.max(1)));
        let capacity = plan.admit(
            device::check_storage_full,
            "bounce",
            &[
                ("receivers", receiver_bytes),
                ("scene", scene_bytes),
                ("previous order", light_bytes),
                ("next order", light_bytes),
            ],
            tile_bytes,
        );
        let admitted = match capacity {
            Ok(admitted) => admitted,
            Err(reason) if layers == 1 => return Err(reason),
            Err(reason) => {
                crate::engine::logging::info(format_args!(
                    "[transport-work] sequential GPU layers due to paired capacity: {reason}"
                ));
                return Ok(None);
            }
        };
        let geometry = admitted.build()?;
        let (device, queue, failed) = geometry.context();
        crate::engine::logging::info(format_args!(
            "[bake-rtx-capacity] receivers={count} receiver_bytes={receiver_bytes} previous_bytes={light_bytes} next_bytes={light_bytes} readback_tile_bytes={tile_bytes} original_layout_bytes={} capacity_layout_bytes={}",
            bytes::<GpuReceiver>(count).saturating_add(light_bytes.saturating_mul(4)),
            receiver_bytes
                .saturating_add(light_bytes.saturating_mul(2))
                .saturating_add(scene_bytes)
                .saturating_add(tile_bytes),
        ));
        let pipeline = transport_pipeline(&device, bounce_kernel(hardware))?;
        let memory_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let bindings_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let first = device::storage(
            &device,
            light_bytes,
            "Previous transport light",
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let readback = staging(&device, tile_bytes);
        // Order zero evaluates the emitters at each hit directly. Only
        // subsequent orders sample previous, after a complete GPU write.
        let auxiliary = device::storage(
            &device,
            light_bytes,
            "Next transport light",
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let receivers = device::storage(
            &device,
            receiver_bytes,
            "Transport receivers",
            Usage::STORAGE | Usage::COPY_DST,
        );
        write_receiver_chunks(&queue, &receivers, input.receivers);
        let scene = upload(
            &device,
            "Transport scene data",
            &packed.0,
            Usage::STORAGE | Usage::COPY_DST,
        );
        let params = device::storage(
            &device,
            bytes::<Parameters>(1),
            "Transport parameters",
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let counters = device::storage(
            &device,
            bytes::<u32>(9),
            "Transport hardware counts",
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let groups = order_groups(
            &device,
            &pipeline.get_bind_group_layout(0),
            &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: geometry.acceleration.as_binding(),
                },
                buffer_binding(1, &receivers),
                buffer_binding(2, &scene),
                buffer_binding(18, &geometry.data),
                buffer_binding(5, &params),
                buffer_binding(6, &counters),
            ],
            None,
            &first,
            &auxiliary,
            None,
        );
        let validation_error = pollster::block_on(bindings_scope.pop());
        let memory_error = pollster::block_on(memory_scope.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok(Some(Self {
            device,
            queue,
            pipeline,
            groups,
            params,
            scene,
            first,
            readback,
            auxiliary,
            counters,
            failed,
        }))
    }

    fn dispatch(
        &self,
        params: &Parameters,
        group: &wgpu::BindGroup,
    ) -> Result<wgpu::SubmissionIndex, String> {
        self.queue
            .write_buffer(&self.params, 0, bytemuck::bytes_of(params));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, group, &[]);
            let [_, count, _, _] = params.dispatch;
            pass.dispatch_workgroups(count, 1, 1);
        }
        let submission = self.queue.submit([encoder.finish()]);
        if self.failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during diffuse transport".into());
        }
        submission.ok_or_else(|| "GPU diffuse bounce submission failed".into())
    }

    fn readback_accumulate(
        &self,
        source: &wgpu::Buffer,
        receipt: &mut BounceReceipt<'_>,
        result: &mut [Accumulator],
        cancel: Option<&AtomicBool>,
    ) -> Result<f64, String> {
        let started = Instant::now();
        let count = result.len();
        let tile = READBACK_TILE.min(count.max(1));
        let readback = &self.readback;
        let mut done = 0_usize;
        while done < count {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err("GPU bounce readback cancelled".into());
            }
            let rows = count.saturating_sub(done).min(tile);
            let copy_bytes = bytes::<GpuLight>(rows);
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            encoder.copy_buffer_to_buffer(
                source,
                bytes::<GpuLight>(receipt.layer.saturating_mul(count).saturating_add(done)),
                readback,
                0,
                copy_bytes,
            );
            let submission = self
                .queue
                .submit([encoder.finish()])
                .ok_or("GPU bounce readback submission failed")?;
            let slice = readback.slice(..copy_bytes);
            let (sent, received) = mpsc::sync_channel(1);
            slice.map_async(wgpu::MapMode::Read, move |mapped| {
                let _sent = sent.send(mapped);
            });
            device::wait(&self.device, submission)?;
            received
                .try_recv()
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?;
            let mapped = slice
                .get_mapped_range()
                .map_err(|error| error.to_string())?;
            let values = bytemuck::try_cast_slice::<u8, GpuLight>(&mapped)
                .map_err(|error| error.to_string())?;
            for (local, (slot, packed)) in result
                .get_mut(done..done.saturating_add(rows))
                .ok_or("bounce readback destination is short")?
                .iter_mut()
                .zip(values)
                .enumerate()
            {
                if packed.surface[3].to_bits() != receipt.stamp {
                    receipt.record(done.saturating_add(local));
                }
                add_scaled(slot, &Accumulator::from(*packed), 1.0);
            }
            drop(mapped);
            readback.unmap();
            done = done.saturating_add(rows);
        }
        Ok(elapsed_ms(started))
    }
}

fn write_receiver_chunks(queue: &wgpu::Queue, target: &wgpu::Buffer, values: &[TransportReceiver]) {
    let mut packed = Vec::with_capacity(LIGHT_UPLOAD_CHUNK.min(values.len()));
    let mut offset = 0_u64;
    for chunk in values.chunks(LIGHT_UPLOAD_CHUNK) {
        packed.clear();
        packed.extend(chunk.iter().map(GpuReceiver::from));
        queue.write_buffer(target, offset, bytemuck::cast_slice(&packed));
        offset = offset.saturating_add(bytes::<GpuReceiver>(packed.len()));
    }
}

fn download<T: Pod>(
    gpu: &wgpu::Device,
    queue: &wgpu::Queue,
    source: &wgpu::Buffer,
    size: u64,
) -> Result<Vec<T>, String> {
    map_copies(gpu, queue, &[(source, size)], |mapped| {
        bytemuck::try_cast_slice::<u8, T>(mapped)
            .map(<[T]>::to_vec)
            .map_err(|error| error.to_string())
    })
}

fn check_readback(gpu: &wgpu::Device, size: u64) -> Result<(), String> {
    let limit = gpu.limits().max_buffer_size;
    if size == 0 || size > limit {
        return Err(format!(
            "RTX readback requests {size} bytes, buffer limit is {limit}"
        ));
    }
    Ok(())
}

fn map_copies<T>(
    gpu: &wgpu::Device,
    queue: &wgpu::Queue,
    buffers: &[(&wgpu::Buffer, u64)],
    read: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    let size = buffers
        .iter()
        .map(|(_, size)| *size)
        .fold(0, u64::saturating_add);
    check_readback(gpu, size)?;
    let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
    let readback = staging(gpu, size);
    let mut encoder = gpu.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let mut offset = 0_u64;
    for &(source, copy_size) in buffers {
        encoder.copy_buffer_to_buffer(source, 0, &readback, offset, copy_size);
        offset = offset.saturating_add(copy_size);
    }
    let submission = queue.submit([encoder.finish()]);
    let validation_error = pollster::block_on(validation.pop());
    let memory_error = pollster::block_on(memory.pop());
    if let Some(error) = validation_error.or(memory_error) {
        return Err(error.to_string());
    }
    let submitted = submission.ok_or("GPU buffer readback submission failed")?;
    read_mapped(gpu, submitted, &readback, size, read)
}

fn staging(gpu: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device::storage(
        gpu,
        size,
        "Transport readback",
        Usage::MAP_READ | Usage::COPY_DST,
    )
}

fn read_mapped<T>(
    gpu: &wgpu::Device,
    submitted: wgpu::SubmissionIndex,
    readback: &wgpu::Buffer,
    size: u64,
    read: impl FnOnce(&[u8]) -> Result<T, String>,
) -> Result<T, String> {
    let slice = readback.slice(..size);
    let (sent, received) = mpsc::sync_channel(1);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _sent = sent.send(result);
    });
    device::wait(gpu, submitted)?;
    received
        .try_recv()
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    let mapped = slice
        .get_mapped_range()
        .map_err(|error| error.to_string())?;
    let result = read(&mapped);
    drop(mapped);
    readback.unmap();
    result
}

fn elapsed_ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

#[expect(
    clippy::too_many_lines,
    reason = "one hardware diffuse pass with explicit batching, validation and counters"
)]
pub(in super::super) fn diffuse(
    input: &DiffuseInput<'_>,
    report: &mut RtxBakeReport,
    layers: &mut [Vec<Accumulator>],
    switched: Option<&[usize]>,
) -> Result<Option<DiffuseReport>, String> {
    if layers.len() != 1_usize.saturating_add(usize::from(switched.is_some()))
        || layers
            .iter()
            .any(|field| field.len() != input.receivers.len())
    {
        return Err("GPU bounce layer size mismatch".into());
    }
    let setup = Instant::now();
    let plan = materials::Plan::new(input.scene, report)?;
    let mut packed = SceneData::default();
    let surfaces = packed.add_surfaces(input.cache)?;
    let (cells, representatives) = packed.add_cells(input.cache)?;
    let sources = packed.add_sources(
        input.scene,
        input.emitters,
        input.global,
        input.options.taps_per_axis,
    )?;
    let volume = packed.add_water(input.scene, input.global)?;
    let materials = plan.layout().materials;
    let direction_start = packed.append([[0.0; 4]; DIRECTIONS_PER_ORDER])?;
    let [x, y, z] = input.cache.dims;
    let mut params = Parameters {
        surfaces,
        sources,
        grid: [cells, representatives, 0, direction_start],
        materials,
        dimensions: [index(x)?, index(y)?, index(z)?, 0],
        volume,
        min_cell: vector(input.cache.min, input.cache.cell),
        sky: vector(input.scene.sky_radiance, 0.0),
        ..Parameters::default()
    };
    let receiver_count = input.receivers.len();
    let count = index(receiver_count)?;
    let samples = input.options.gather_samples.clamp(1, DIRECTIONS_PER_ORDER);
    if let Some(emitters) = switched {
        params.selected =
            packed.add_sources(input.scene, emitters, false, input.options.taps_per_axis)?;
        params.window[1] = count;
    }
    let Some(bounce) = Bounce::new(input, &packed, plan, layers.len(), report.hardware)? else {
        return Ok(None);
    };
    drop(packed);
    let mut stats = DiffuseReport {
        setup_ms: elapsed_ms(setup),
        ..DiffuseReport::default()
    };
    let mut last_submission = None;
    let mut readback_ms = 0.0_f64;
    let mut missing = super::CoverageFailure::default();
    let (batch, max_queued_receivers) = diffuse_batch(report.hardware, layers.len())?;
    for order in 0..input.options.bounces {
        let pass = format!(
            "Diffuse bounce {}/{}",
            order.saturating_add(1),
            input.options.bounces
        );
        let work = crate::engine::progress::Work::start(&pass, receiver_count, "receivers");
        let started = Instant::now();
        let directions = hemisphere_sequence(samples, order)
            .into_iter()
            .map(|v| vector(v, 0.0))
            .collect::<Vec<_>>();
        let offset = u64::from(direction_start).saturating_mul(bytes::<[f32; 4]>(1));
        bounce
            .queue
            .write_buffer(&bounce.scene, offset, bytemuck::cast_slice(&directions));
        let group = bounce
            .groups
            .get(usize::from(order % 2))
            .ok_or("missing bounce bind group")?;
        let mut queued_receivers = 0_usize;
        let mut tickets = Vec::new();
        for start in (0..count).step_by(usize::try_from(batch).unwrap_or(1024)) {
            if input
                .cancel
                .is_some_and(|cancel| cancel.load(Ordering::Relaxed))
            {
                return Err("RTX diffuse transport cancelled".into());
            }
            if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("dispatch") {
                return Err("injected RTX diffuse dispatch failure".into());
            }
            let rows = count.saturating_sub(start).min(batch);
            params.dispatch = [start, rows, index(samples)?, u32::from(order)];
            last_submission = Some(bounce.dispatch(&params, group)?);
            let range = usize::try_from(start).unwrap_or_default()
                ..usize::try_from(start.saturating_add(rows)).unwrap_or_default();
            if let Some(tile) = input.receivers.get(range)
                && let Some(ticket) = crate::engine::progress::submitted(
                    crate::engine::progress::BakeStep::Reflected,
                    tile.iter().map(|receiver| (receiver.position, None)),
                )
            {
                tickets.push(ticket);
            }
            queued_receivers = queued_receivers.saturating_add(
                usize::try_from(rows)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(layers.len()),
            );
            if queued_receivers >= max_queued_receivers
                && let Some(submission) = last_submission.take()
            {
                device::wait(&bounce.device, submission)?;
                tickets.clear();
                work.advance(
                    queued_receivers
                        .checked_div(layers.len())
                        .unwrap_or_default(),
                );
                queued_receivers = 0;
                if bounce.failed.load(Ordering::Relaxed) {
                    return Err("GPU device failed during diffuse transport".into());
                }
            }
        }
        if let Some(submission) = last_submission.take() {
            device::wait(&bounce.device, submission)?;
            if bounce.failed.load(Ordering::Relaxed) {
                return Err("GPU device failed during diffuse transport".into());
            }
        }
        drop(tickets);
        work.advance(
            queued_receivers
                .checked_div(layers.len())
                .unwrap_or_default(),
        );
        work.finish();
        crate::engine::progress::stage(format!("{pass} / reading and checking lighting"));
        let output = if order % 2 == 0 {
            &bounce.auxiliary
        } else {
            &bounce.first
        };
        for (layer, result) in layers.iter_mut().enumerate() {
            let label = format!("{pass} / layer {}", layer.saturating_add(1));
            let mut receipt = BounceReceipt {
                input,
                layer,
                stamp: f32::from(order.saturating_add(1)).to_bits(),
                batch: usize::try_from(batch).unwrap_or(1024),
                pass: &label,
                missing: &mut missing,
            };
            readback_ms +=
                bounce.readback_accumulate(output, &mut receipt, result, input.cancel)?;
        }
        stats.dispatch_ms += elapsed_ms(started);
    }
    let counters = download(
        &bounce.device,
        &bounce.queue,
        &bounce.counters,
        bounce.counters.size(),
    )?;
    assign_counts(&counters, &mut stats)?;
    let expected_rows = u64::from(count)
        .saturating_mul(u64::from(input.options.bounces))
        .saturating_mul(u64::from(index(layers.len())?));
    if counters.get(8).copied().map(u64::from) != Some(expected_rows) {
        report.coverage_failure = Some(Box::new(missing));
        return Err(format!(
            "diffuse receiver coverage mismatch over {} bounces, {} layers: completed={} expected={expected_rows}",
            input.options.bounces,
            layers.len(),
            counters.get(8).copied().unwrap_or(0)
        ));
    }
    stats.receiver_rays = receiver_count
        .saturating_mul(samples)
        .saturating_mul(usize::from(input.options.bounces));
    crate::engine::logging::info(format_args!(
        "[transport-work] shared_layers={} geometric_gather_samples={} logical_gather_samples={}",
        layers.len(),
        stats.receiver_rays,
        stats.receiver_rays.saturating_mul(layers.len())
    ));
    stats.receiver_rays = stats.receiver_rays.saturating_mul(layers.len());
    stats.readback_ms = readback_ms;
    if stats.gpu_rays == 0
        || stats.gpu_rays != stats.hits.saturating_add(stats.misses)
        || bounce.failed.load(Ordering::Relaxed)
        || layers.iter().flatten().any(|value| !value.is_finite())
    {
        return Err("RTX diffuse result failed coverage or finite-light validation".into());
    }
    Ok(Some(stats))
}

fn assign_counts(counters: &[u32], stats: &mut DiffuseReport) -> Result<(), String> {
    let [
        rays,
        hits,
        misses,
        connections,
        ray_hi,
        hit_hi,
        miss_hi,
        connection_hi,
        ..,
    ] = counters
    else {
        return Err("missing RTX transport counters".into());
    };
    let widen = |low, high| u64::from(low) | (u64::from(high) << 32_u32);
    stats.gpu_rays = widen(*rays, *ray_hi);
    stats.hits = widen(*hits, *hit_hi);
    stats.misses = widen(*misses, *miss_hi);
    stats.shadow_and_connectivity_rays = widen(*connections, *connection_hi);
    Ok(())
}
