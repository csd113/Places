//! Screen receivers for the installed diffuse field. The main image and
//! each capture target own their scratch for exactly their target lifetime.
//! Only the main view keeps a bounded world-space triangle index.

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
    refine: wgpu::ComputePipeline,
    support: wgpu::ComputePipeline,
}

impl Programs {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        // The primary kernel mixes ready pixels and divergent tree walks.
        // Keep its dispatch and specialization tied to a single choice.
        let primary_edge = primary_edge(device);
        Self {
            primary_edge,
            refresh: pipeline(device, "probe-paths", REFRESH),
            primary: pipeline_with_constants(
                device,
                "receiver-beams",
                PRIMARY,
                &[("receiver_edge", f64::from(primary_edge))],
            ),
            support: pipeline(device, "receiver-support", SUPPORT),
            refine: pipeline(device, "receiver-secondary", REFINE),
        }
    }
}

pub(super) const SLOT_BYTES: u64 = 128;
const SLOTS: u32 = 262_144;
const EXPANDED_SLOTS: u32 = 2 * SLOTS;
const MOTION_BYTES: u64 = super::super::buffer_element_bytes::<Motion>();
// Two {count, x, y, z} dispatches and an aligned request count.
pub(super) const HEADER: u64 = 2 * 16 + 8;
const SUPPORT_BYTES: u64 = 131_072 * 8;
const CELL_BYTES: u64 = 8 * 65_536;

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

enum Dispatch {
    Direct(u32, u32),
    Indirect(u64),
}

struct Allocation {
    slots: u32,
    queue: u64,
    motion: u64,
}

impl Allocation {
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
                .saturating_add(CELL_BYTES)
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
        .saturating_add(plan.motion)
        .saturating_add(plan.queue)
        .saturating_add(HEADER)
}

struct Groups {
    refresh: Option<wgpu::BindGroup>,
    primary: wgpu::BindGroup,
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
    motion: Option<wgpu::Buffer>,
    idle: std::cell::Cell<bool>,
    // Opaque and transparent passes bind different queue ranges.
    groups: [std::cell::RefCell<Option<Groups>>; 2],
    history: wgpu::Buffer,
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
        if plan.queue > limit {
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
            dispatch: buffer(
                "receiver-dispatch",
                HEADER,
                wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::INDIRECT,
            ),
            idle: std::cell::Cell::new(false),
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
            slots: plan.slots,
        })
    }

    pub fn update(&self, queue: &wgpu::Queue, movement: &Motion) {
        if let Some(buffer) = &self.motion {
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
            ],
        )
    }

    fn bind(
        &self,
        device: &wgpu::Device,
        programs: &Programs,
        scene: &StaticVisibility,
        blend: bool,
    ) -> Groups {
        let field = &scene.live.volume;
        let refresh = self
            .motion
            .as_ref()
            .filter(|_| !blend)
            .map(|buffer| self.refresh_group(device, programs, scene, buffer));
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
            self.history.as_entire_binding(),
            TextureView(&field.pool),
            Sampler(&field.sampler),
        ];
        // Only the two refinement passes use the sampler.
        let [primary @ .., _] = &inputs;
        let extended = !blend && self.jobs.size() > work_bytes(self.size);
        Groups {
            refresh,
            primary: group(device, &programs.primary, primary.clone()),
            refinement: group(device, &programs.refine, inputs.clone()),
            support: extended.then(|| group(device, &programs.support, inputs)),
        }
    }

    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        programs: &Programs,
        scene: &StaticVisibility,
        timer: Option<&GpuTimer>,
        blend: bool,
    ) {
        encoder.clear_buffer(&self.jobs, 0, Some(HEADER));
        let mut dispatch = |label,
                            pipeline: &wgpu::ComputePipeline,
                            resources: &wgpu::BindGroup,
                            grid: Dispatch| {
            if matches!(grid, Dispatch::Indirect(_)) {
                // Refinement writes exact answers into the queue's history
                // tail. An indirect dispatch cannot also use that buffer
                // as writable storage, so copy just its arguments.
                encoder.copy_buffer_to_buffer(&self.jobs, 0, &self.dispatch, 0, HEADER);
            }
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(label),
                timestamp_writes: timer.and_then(|t| t.compute_writes(label)),
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, resources, &[]);
            match grid {
                Dispatch::Direct(m, n) => pass.dispatch_workgroups(m, n, 1),
                Dispatch::Indirect(offset) => {
                    pass.dispatch_workgroups_indirect(&self.dispatch, offset);
                }
            }
        };
        let [opaque, transparent] = &self.groups;
        let mut cache = if blend { transparent } else { opaque }.borrow_mut();
        let groups = cache.get_or_insert_with(|| self.bind(device, programs, scene, blend));
        if let Some(paths) = &groups.refresh {
            dispatch(
                "probe-paths",
                &programs.refresh,
                paths,
                Dispatch::Direct(self.slots.div_ceil(64), 1),
            );
        }
        let (first, second) = if blend {
            (
                "transparent-receiver-beams",
                "transparent-receiver-secondary",
            )
        } else if self.motion.is_some() {
            ("receiver-beams", "receiver-secondary")
        } else {
            ("cube-near", "cube-secondary")
        };
        dispatch(
            first,
            &programs.primary,
            &groups.primary,
            Dispatch::Direct(
                self.size.width.div_ceil(programs.primary_edge),
                self.size.height.div_ceil(programs.primary_edge),
            ),
        );
        // A moving surface can generate a screenful of first visits to
        // just a few new patches. Commit those requests once for this
        // frame before the queue resorts to per-pixel tree walks.
        if let Some(group) = &groups.refresh {
            // One row for the full refresh, two for a scan of pending
            // requests, four for a compact list with overflow recovery.
            let grid = if groups.support.is_some() {
                Dispatch::Direct(self.slots.div_ceil(256), 4)
            } else {
                Dispatch::Direct(self.slots.div_ceil(128), 2)
            };
            dispatch("probe-requests", &programs.refresh, group, grid);
        }
        dispatch(
            second,
            &programs.refine,
            &groups.refinement,
            Dispatch::Indirect(4),
        );
        if let Some(support) = &groups.support {
            dispatch(
                "receiver-support",
                &programs.support,
                support,
                Dispatch::Indirect(20),
            );
        }
    }
}
