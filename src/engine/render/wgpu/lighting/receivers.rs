//! Screen receivers for the installed diffuse field. The main image and
//! each capture target own their scratch for exactly their target lifetime.
//! The main view owns a bounded world-space triangle index. Reflection
//! captures may use it first, after exactly the same motion refresh.

use super::super::compute::{group, pipeline, pipeline_with_constants};
use super::super::{gpu_timing::GpuTimer, lighting_visibility::StaticVisibility};
use super::probes::Motion;
use crate::engine::render::common::view::DrawableSize;
use wgpu::BindingResource::{Sampler, TextureView};

macro_rules! paths {
    ($($chunk:expr),+) => {
        concat!(
            include_str!("../posed_visibility_layout.wgsl"),
            include_str!("../../../lighting/tracing.wgsl"),
            include_str!("../../../lighting/posed_traversal.wgsl"),
            include_str!("../../../lighting/tracing_scene.wgsl"),
            include_str!("../../../lighting/probe_grid.wgsl"),
            include_str!("../../../lighting/attached_light_visibility.wgsl"),
            include_str!("../../../lighting/probe_paths.wgsl"),
            "@group(0) @binding(0) var<storage,read> world_geometry: array<vec4<u32>>;\n",
            "@group(0) @binding(1) var<storage,read> rigid_geometry: array<vec4<u32>>;\n",
            $($chunk),+
        )
    };
}

pub(super) const REFRESH: &str = paths!(
    include_str!("receiver_queue.wgsl"),
    include_str!("receiver_refresh.wgsl")
);
pub(super) const PRIMARY: &str = paths!(
    include_str!("body_buffers.wgsl"),
    include_str!("receiver_queue.wgsl"),
    include_str!("receiver_lookup.wgsl"),
    include_str!("../../../lighting/probe_sampling.wgsl"),
    include_str!("receiver_visibility.wgsl")
);
pub(super) const REFINE: &str = paths!(
    include_str!("body_buffers.wgsl"),
    include_str!("receiver_queue.wgsl"),
    include_str!("receiver_lookup.wgsl"),
    include_str!("../../../lighting/probe_sampling.wgsl"),
    include_str!("receiver_refine.wgsl")
);
pub(super) const SUPPORT: &str = paths!(
    include_str!("body_buffers.wgsl"),
    include_str!("receiver_queue.wgsl"),
    include_str!("receiver_lookup.wgsl"),
    include_str!("../../../lighting/probe_sampling.wgsl"),
    include_str!("receiver_support.wgsl")
);

// These are scheduling and shader specialization choices only. The same
// receiver data, intersection tests and support tiers run on every backend.
pub(in crate::engine::render::wgpu) fn metal_tuning(device: &wgpu::Device) -> bool {
    cfg!(target_arch = "aarch64")
        && device.adapter_info().backend == wgpu::Backend::Metal
        && std::env::var_os("PLACES_METAL_LIGHTING_TUNING").is_none_or(|value| value == "1")
}

const ORIGIN_BYTES: u64 = 8;
const SMALL_EDGE: u32 = 8;
const DEFAULT_EDGE: u32 = 16;

fn primary_edge(device: &wgpu::Device) -> u32 {
    if metal_tuning(device) {
        SMALL_EDGE
    } else {
        DEFAULT_EDGE
    }
}

pub struct Programs {
    primary_edge: u32,
    refresh: wgpu::ComputePipeline,
    primary: wgpu::ComputePipeline,
    moving: Option<wgpu::ComputePipeline>,
    refine: wgpu::ComputePipeline,
    support: Option<wgpu::ComputePipeline>,
    empty_history: wgpu::Buffer,
}

impl Programs {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        // The primary kernel mixes ready pixels and divergent tree walks.
        // Keep its dispatch and specialization tied to a single choice.
        let primary_edge = primary_edge(device);
        let separate_support = !metal_tuning(device);
        let primary = |label, moving: bool| {
            pipeline_with_constants(
                device,
                label,
                PRIMARY,
                &[
                    ("receiver_edge", f64::from(primary_edge)),
                    ("transient_view", f64::from(u32::from(moving))),
                ],
            )
        };
        Self {
            primary_edge,
            empty_history: history(device, 16),
            refresh: pipeline(device, "probe-paths", REFRESH),
            primary: primary("receiver-beams", false),
            moving: (!separate_support).then(|| primary("moving-receiver-beams", true)),
            support: separate_support.then(|| pipeline(device, "receiver-support", SUPPORT)),
            refine: pipeline_with_constants(
                device,
                "receiver-secondary",
                REFINE,
                &[("separate_support", f64::from(u32::from(separate_support)))],
            ),
        }
    }

    fn primary_dispatch<'a>(
        &'a self,
        label: &'static str,
        groups: &'a Groups,
        size: DrawableSize,
        moving: bool,
    ) -> Dispatch<'a> {
        // Each specialization has its own inferred layout. The general
        // kernel checks the same motion flag at runtime on other adapters.
        let (pipeline, group) = self
            .moving
            .as_ref()
            .zip(groups.moving.as_ref())
            .filter(|_| moving)
            .unwrap_or((&self.primary, &groups.primary));
        Dispatch {
            label,
            pipeline,
            group,
            grid: Grid::Direct(
                size.width.div_ceil(self.primary_edge),
                size.height.div_ceil(self.primary_edge),
            ),
        }
    }
}

pub(super) const SLOT_BYTES: u64 = 128;
const SLOTS: u32 = 262_144;
const EXPANDED_SLOTS: u32 = 2 * SLOTS;
const MOTION_BYTES: u64 = super::super::buffer_element_bytes::<Motion>();
// Match Queue in receiver_queue.wgsl. Each batch is {count, x, y, z}.
const PRIMARY_ARGS: u64 = 4;
const SUPPORT_ARGS: u64 = 16 + 4;
const REQUEST_ARGS: u64 = 32 + 4;
pub(super) const HEADER: u64 = 3 * 16;
const SUPPORT_BYTES: u64 = 131_072 * 8;
const CELL_CAPACITY: u32 = 65_536;

pub(super) struct DiffuseHistory {
    pub buffer: wgpu::Buffer,
    mirror: Option<DrawableSize>,
}

// The cell change masks are shared by the three independent pixel
// ranges in receiver_lookup.wgsl. The main eye has two words of 8 bytes
// per pixel. Water adds three and an opaque mirror adds four at the end.
// Bind only the ranges that fit within the remaining budget.
pub(super) fn diffuse_history(
    device: &wgpu::Device,
    paths: &Receivers,
    spare: u64,
    water: bool,
    mirror: Option<&Receivers>,
) -> Option<DiffuseHistory> {
    if paths.jobs.size() <= work_bytes(paths.size) || !metal_tuning(device) {
        return None;
    }
    let pixels = u64::from(paths.size.width).saturating_mul(u64::from(paths.size.height));
    let bytes = pixels
        .saturating_mul(16)
        .saturating_add(u64::from(CELL_CAPACITY) * 8);
    let limits = device.limits();
    let limit = limits
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size);
    let available = spare.min(limit);
    let main = if water {
        bytes.saturating_add(pixels.saturating_mul(24))
    } else {
        bytes
    };
    // The shader indexes mirrors from the end of the binding. Keep the
    // allocation decision, since its size alone cannot identify the ranges.
    let paired = mirror.and_then(|view| {
        let area = u64::from(view.size.width).saturating_mul(u64::from(view.size.height));
        let total = main.saturating_add(area.saturating_mul(32));
        (total <= available).then_some((total, view.size))
    });
    let size = paired.map_or(
        if main <= available { main } else { bytes },
        |(total, _)| total,
    );
    (size <= available).then(|| DiffuseHistory {
        buffer: history(device, size),
        mirror: paired.map(|(_, extent)| extent),
    })
}

fn history(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("receiver-diffuse-history"),
        size,
        usage: wgpu::BufferUsages::STORAGE,
        mapped_at_creation: false,
    })
}

fn work_bytes(size: DrawableSize) -> u64 {
    HEADER.saturating_add(
        u64::from(size.width)
            .saturating_mul(u64::from(size.height))
            .saturating_mul(8),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    Main,
    ExpandedMain,
    Capture,
}

impl View {
    pub fn main(device: &wgpu::Device) -> Self {
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if metal_tuning(device) && u64::from(EXPANDED_SLOTS) * SLOT_BYTES <= limit {
            Self::ExpandedMain
        } else {
            Self::Main
        }
    }
}

enum Grid {
    Direct(u32, u32),
    Indirect(u64),
}

struct Dispatch<'a> {
    label: &'static str,
    pipeline: &'a wgpu::ComputePipeline,
    group: &'a wgpu::BindGroup,
    grid: Grid,
}

impl Dispatch<'_> {
    fn encode(self, pass: &mut wgpu::ComputePass<'_>, arguments: &wgpu::Buffer) {
        pass.set_pipeline(self.pipeline);
        pass.set_bind_group(0, self.group, &[]);
        match self.grid {
            Grid::Direct(x, y) => pass.dispatch_workgroups(x, y, 1),
            Grid::Indirect(offset) => pass.dispatch_workgroups_indirect(arguments, offset),
        }
    }
}

struct Allocation {
    slots: u32,
    queue: u64,
    motion: u64,
}

impl Allocation {
    fn occupancy_bytes(&self) -> u64 {
        u64::from(self.slots.div_ceil(32)) * 4
    }

    fn history_bytes(&self) -> u64 {
        u64::from(self.slots) * SLOT_BYTES
    }

    fn for_view(size: DrawableSize, view: View) -> Option<Self> {
        let area = u64::from(size.width).saturating_mul(u64::from(size.height));
        // Reserve the worst-case work queue first. Oversize targets
        // use the same forward lookup as a single-texel fallback.
        let prefix = work_bytes(size);
        let limits = wgpu::Limits::default();
        let groups = limits.max_compute_workgroups_per_dimension;
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if size.width <= 1
            || size.height == 0
            || prefix > limit
            || size.width.max(size.height).div_ceil(DEFAULT_EDGE) > groups
            || area.div_ceil(16_384) > u64::from(groups)
        {
            return None;
        }
        let extended = match view {
            // Both main indices use the same exact endpoints, shared
            // request/support list and per-cell path masks.
            View::Main | View::ExpandedMain => prefix
                .saturating_add(area.saturating_mul(16))
                .saturating_add(8 * u64::from(CELL_CAPACITY))
                .saturating_add(SUPPORT_BYTES),
            // Captures have no endpoint history or cell masks. Each
            // primary job can emit at most one structural support job.
            View::Capture => prefix.saturating_add(area.saturating_mul(8).min(SUPPORT_BYTES)),
        };
        let queue = if extended <= limit { extended } else { prefix };
        // During traversal old and newly exposed patches coexist. Grow
        // the power-of-two index only above four pixels per normal slot.
        let (slots, motion) = match view {
            View::Capture => (1, 0),
            View::ExpandedMain if area > 4 * u64::from(SLOTS) => (EXPANDED_SLOTS, MOTION_BYTES),
            View::Main | View::ExpandedMain => (SLOTS, MOTION_BYTES),
        };
        Some(Self {
            slots,
            queue,
            motion,
        })
    }
}

pub fn bytes(size: DrawableSize, view: View) -> u64 {
    let Some(plan) = Allocation::for_view(size, view) else {
        return 0;
    };
    // Two RGBA32Uint render targets and one RGBA16Float answer.
    let images = u64::from(size.width)
        .saturating_mul(u64::from(size.height))
        .saturating_mul(40);
    images
        .saturating_add(plan.history_bytes())
        .saturating_add(plan.occupancy_bytes())
        .saturating_add(plan.motion)
        .saturating_add(plan.queue)
        .saturating_add(HEADER)
        .saturating_add(ORIGIN_BYTES)
}

#[derive(Clone, Copy)]
pub enum Layer<'a> {
    Opaque,
    Blend,
    Capture(Option<&'a Receivers>),
    Mirror(Option<&'a Receivers>),
}

impl Layer<'_> {
    const fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Blend => (
                "transparent-receiver-beams",
                "transparent-receiver-secondary",
            ),
            Self::Opaque => ("receiver-beams", "receiver-secondary"),
            Self::Mirror(_) | Self::Capture(_) => ("cube-near", "cube-secondary"),
        }
    }
}

pub struct Inputs<'a> {
    pub moving: bool,
    pub scene: &'a StaticVisibility,
    pub history: &'a super::receiver_history::History,
    pub layer: Layer<'a>,
}

struct Groups {
    index: wgpu::Buffer,
    diffuse: wgpu::Buffer,
    refresh: Option<wgpu::BindGroup>,
    primary: wgpu::BindGroup,
    moving: Option<wgpu::BindGroup>,
    refinement: wgpu::BindGroup,
    support: Option<wgpu::BindGroup>,
}

pub struct Receivers {
    pub input: wgpu::TextureView,
    pub normals: wgpu::TextureView,
    pub answers: wgpu::TextureView,
    pub size: DrawableSize,
    jobs: wgpu::Buffer,
    dispatch: wgpu::Buffer,
    origin: wgpu::Buffer,
    pub(in crate::engine::render::wgpu) extent: std::cell::Cell<DrawableSize>,
    motion: Option<wgpu::Buffer>,
    idle: std::cell::Cell<bool>,
    needs_refresh: std::cell::Cell<bool>,
    // Opaque and transparent passes bind different queue ranges.
    groups: [std::cell::RefCell<Option<Groups>>; 2],
    history: wgpu::Buffer,
    occupied: wgpu::Buffer,
    slots: u32,
}

impl Receivers {
    pub fn new(device: &wgpu::Device, size: DrawableSize, view: View) -> Option<Self> {
        let mut plan = Allocation::for_view(size, view)?;
        // A downlevel adapter can advertise less than the portable
        // binding size. Its admission estimate stays conservative.
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if plan.queue > limit || (view == View::Capture && metal_tuning(device)) {
            plan.queue = work_bytes(size);
        }
        if plan.queue.max(plan.history_bytes()) > limit
            || size.width.max(size.height).div_ceil(primary_edge(device))
                > limits.max_compute_workgroups_per_dimension
        {
            return None;
        }
        let image = |format, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("probe-receivers"),
                    size: wgpu::Extent3d {
                        width: size.width,
                        height: size.height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    texture_binding_view_dimension: None,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | usage,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let buffer = |label, length, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: length,
                usage,
                mapped_at_creation: false,
            })
        };
        let receiver = || {
            image(
                wgpu::TextureFormat::Rgba32Uint,
                wgpu::TextureUsages::RENDER_ATTACHMENT,
            )
        };
        Some(Self {
            input: receiver(),
            normals: receiver(),
            answers: image(
                wgpu::TextureFormat::Rgba16Float,
                wgpu::TextureUsages::STORAGE_BINDING,
            ),
            size,
            jobs: buffer(
                "receiver-queue",
                plan.queue,
                wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_DST
                    | wgpu::BufferUsages::COPY_SRC,
            ),
            origin: buffer(
                "receiver-origin",
                ORIGIN_BYTES,
                wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            ),
            extent: std::cell::Cell::new(size),
            dispatch: buffer(
                "receiver-dispatch",
                HEADER,
                wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::INDIRECT,
            ),
            idle: std::cell::Cell::new(false),
            needs_refresh: std::cell::Cell::new(true),
            groups: <[_; 2]>::default(),
            motion: (view != View::Capture).then(|| {
                buffer(
                    "receiver-motion",
                    plan.motion,
                    wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                )
            }),
            history: buffer(
                "probe-paths",
                plan.history_bytes(),
                wgpu::BufferUsages::STORAGE,
            ),
            occupied: buffer(
                "receiver-path-occupancy",
                plan.occupancy_bytes(),
                wgpu::BufferUsages::STORAGE,
            ),
            slots: plan.slots,
        })
    }

    // Both planar passes share the raster scissor. Round out to whole 2x2
    // workgroup tiles so the leader permutation stays in full-image space.
    pub(in crate::engine::render::wgpu) fn set_capture_region(
        &self,
        queue: &wgpu::Queue,
        ([x, y], size): super::super::refraction::CopyRegion,
    ) {
        const TILE: u32 = 2 * DEFAULT_EDGE;
        let axis = |start: u32, length: u32, limit: u32| {
            let end = start.saturating_add(length);
            if length == 0 || end > limit {
                return (0, limit);
            }
            let low = start & !(TILE - 1);
            let high = end
                .checked_next_multiple_of(TILE)
                .unwrap_or(limit)
                .min(limit);
            (low, high.saturating_sub(low))
        };
        let (left, width) = axis(x, size.width, self.size.width);
        let (top, height) = axis(y, size.height, self.size.height);
        queue.write_buffer(&self.origin, 0, bytemuck::bytes_of(&[left, top]));
        self.extent.set(DrawableSize::new(width, height));
    }

    // Captures have no persistent pixel history in this queue. Its header
    // is cleared and the live job range overwritten after the depth pass.
    pub(in crate::engine::render::wgpu) fn capture_scratch(&self) -> Option<&wgpu::Buffer> {
        self.motion.is_none().then_some(&self.jobs)
    }

    pub fn update(&self, queue: &wgpu::Queue, movement: &Motion) {
        if let Some(buffer) = &self.motion {
            self.needs_refresh.set(true);
            let was_idle = self.idle.replace(movement.is_empty());
            if !was_idle || !movement.is_empty() {
                queue.write_buffer(buffer, 0, movement.bytes());
            }
        }
    }

    pub fn release_bindings(&self) {
        for groups in &self.groups {
            drop(groups.take());
        }
    }

    fn refresh_group(
        &self,
        device: &wgpu::Device,
        programs: &Programs,
        scene: &StaticVisibility,
        motion: &wgpu::Buffer,
        diffuse: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        group(
            device,
            &programs.refresh,
            [
                scene.scene.as_entire_binding(),
                scene.rigid.as_entire_binding(),
                scene.instances.as_entire_binding(),
                scene.posed.nodes.as_entire_binding(),
                scene.live.volume.info.as_entire_binding(),
                self.history.as_entire_binding(),
                motion.as_entire_binding(),
                scene.posed.materials.as_entire_binding(),
                self.jobs.as_entire_binding(),
                scene.posed.triangles.as_entire_binding(),
                self.occupied.as_entire_binding(),
                diffuse.as_entire_binding(),
                TextureView(&scene.live.volume.pool),
            ],
        )
    }

    fn bind(
        &self,
        device: &wgpu::Device,
        programs: &Programs,
        view: &Inputs<'_>,
        index: &Self,
        diffuse: &wgpu::Buffer,
    ) -> Groups {
        let scene = view.scene;
        let field = &scene.live.volume;
        let blend = matches!(view.layer, Layer::Blend);
        let paired = matches!(view.layer, Layer::Mirror(Some(_)))
            && view.history.diffuse.as_ref().and_then(|h| h.mirror) == Some(self.size);
        let refresh = index
            .motion
            .as_ref()
            .filter(|_| !blend)
            .map(|buffer| index.refresh_group(device, programs, scene, buffer, diffuse));
        let inputs = [
            scene.scene.as_entire_binding(),
            scene.rigid.as_entire_binding(),
            scene.instances.as_entire_binding(),
            scene.posed.nodes.as_entire_binding(),
            scene.posed.triangles.as_entire_binding(),
            scene.posed.materials.as_entire_binding(),
            field.info.as_entire_binding(),
            TextureView(&self.input),
            TextureView(&self.answers),
            TextureView(&self.normals),
            if blend {
                // Transparent layers must not replace opaque pixel history.
                wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &self.jobs,
                    offset: 0,
                    size: wgpu::BufferSize::new(work_bytes(self.size)),
                })
            } else {
                self.jobs.as_entire_binding()
            },
            index.history.as_entire_binding(),
            index.occupied.as_entire_binding(),
            TextureView(&field.pool),
            Sampler(&field.sampler),
            if self.motion.is_some() || paired {
                diffuse
            } else {
                &programs.empty_history
            }
            .as_entire_binding(),
            self.origin.as_entire_binding(),
        ];
        let [refine @ .., _] = inputs.clone();
        // The plane test runs only for the surviving receiver.
        let extended = !blend && self.jobs.size() > work_bytes(self.size);
        Groups {
            index: index.history.clone(),
            diffuse: diffuse.clone(),
            refresh,
            primary: group(device, &programs.primary, inputs.clone()),
            moving: programs.moving.as_ref().map(|p| group(device, p, inputs)),
            refinement: group(device, &programs.refine, refine.clone()),
            support: programs.support.as_ref().filter(|_| extended).map(|p| {
                let [base @ .., _] = refine;
                group(device, p, base)
            }),
        }
    }

    // Dispatches have independent usage scopes. Keep timestamped boundaries
    // when the timer has a slot, otherwise share the pass until the next copy.
    fn dispatch(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        timer: Option<&GpuTimer>,
        before: Option<Dispatch<'_>>,
        last: Dispatch<'_>,
    ) {
        if let Some(first) = before {
            let timestamp_writes = timer.and_then(|t| t.compute_writes(first.label));
            let shared = timestamp_writes.is_none();
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(first.label),
                timestamp_writes,
            });
            first.encode(&mut pass, &self.dispatch);
            if shared {
                last.encode(&mut pass, &self.dispatch);
                return;
            }
        }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some(last.label),
            timestamp_writes: timer.and_then(|t| t.compute_writes(last.label)),
        });
        last.encode(&mut pass, &self.dispatch);
    }

    fn classify(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::ComputePipeline,
        inputs: &Inputs<'_>,
    ) {
        let spatial = inputs.moving
            && inputs.history.spatial
            && matches!(inputs.layer, Layer::Opaque | Layer::Blend);
        if !spatial && (inputs.moving || !inputs.history.filling()) {
            return;
        }
        let history = match inputs.layer {
            Layer::Opaque | Layer::Blend => inputs.history.eye(),
            Layer::Mirror(_) => inputs.history.mirror(),
            Layer::Capture(_) => None,
        };
        if let Some(buffer) = history {
            super::receiver_history::classify(
                device,
                encoder,
                pipeline,
                inputs.scene,
                self,
                buffer,
                spatial,
            );
        }
    }

    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        lighting: &super::Programs,
        inputs: &Inputs<'_>,
        timer: Option<&GpuTimer>,
    ) {
        self.classify(device, encoder, &lighting.classify, inputs);
        let programs = &lighting.receivers;
        let &Inputs {
            scene: _,
            history,
            layer,
            moving,
        } = inputs;
        // Captures may run the refresh on behalf of the main eye. Only
        // the main opaque queue has endpoint history for individual pixels.
        let diffuse = history
            .diffuse
            .as_ref()
            .map_or(&programs.empty_history, |h| &h.buffer);
        let index = match layer {
            Layer::Mirror(Some(main)) | Layer::Capture(Some(main)) => main,
            Layer::Opaque | Layer::Blend | Layer::Mirror(None) | Layer::Capture(None) => self,
        };
        encoder.clear_buffer(&self.jobs, 0, Some(HEADER));
        let [opaque, transparent] = &self.groups;
        let mut cache = if matches!(layer, Layer::Blend | Layer::Capture(_)) {
            transparent
        } else {
            opaque
        }
        .borrow_mut();
        if cache
            .as_ref()
            .is_some_and(|g| g.index != index.history || g.diffuse != *diffuse)
        {
            *cache = None;
        }
        let groups =
            cache.get_or_insert_with(|| self.bind(device, programs, inputs, index, diffuse));
        let (first, second) = layer.labels();
        // Commit deferred claims and renew the static, rigid and posed
        // candidates once, before the first reader in this submission chain.
        let refresh = groups
            .refresh
            .as_ref()
            .filter(|_| index.needs_refresh.replace(false))
            .map(|group| Dispatch {
                label: "probe-paths",
                pipeline: &programs.refresh,
                group,
                grid: Grid::Direct(index.slots.div_ceil(8).max(CELL_CAPACITY).div_ceil(64), 1),
            });
        self.dispatch(
            encoder,
            timer,
            refresh,
            programs.primary_dispatch(first, groups, self.extent.get(), moving),
        );
        // The queue remains writable storage during indirect execution. Copy
        // both argument sets after primary. Requests never resize refinement.
        encoder.copy_buffer_to_buffer(&self.jobs, 0, &self.dispatch, 0, HEADER);
        // A capture's queue has no claim list. Its new keys use exact
        // traversal until the next refresh, like transparent requests.
        let requests = groups
            .refresh
            .as_ref()
            .filter(|_| self.motion.is_some())
            .map(|group| Dispatch {
                label: "probe-requests",
                pipeline: &programs.refresh,
                group,
                grid: if self.jobs.size() > work_bytes(self.size) {
                    Grid::Indirect(REQUEST_ARGS)
                } else {
                    Grid::Direct(self.slots.div_ceil(128), 2)
                },
            });
        self.dispatch(
            encoder,
            timer,
            requests,
            Dispatch {
                label: second,
                pipeline: &programs.refine,
                group: &groups.refinement,
                grid: Grid::Indirect(PRIMARY_ARGS),
            },
        );
        if let Some((support, pipeline)) = groups.support.as_ref().zip(programs.support.as_ref()) {
            // Only refinement knows the number of support jobs.
            encoder.copy_buffer_to_buffer(
                &self.jobs,
                SUPPORT_ARGS,
                &self.dispatch,
                SUPPORT_ARGS,
                12,
            );
            self.dispatch(
                encoder,
                timer,
                None,
                Dispatch {
                    label: "receiver-support",
                    pipeline,
                    group: support,
                    grid: Grid::Indirect(SUPPORT_ARGS),
                },
            );
        }
    }
}
