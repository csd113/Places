//! Installed-world diffuse transport. Off-screen light assignment, tracing
//! and history publication are ordered on the same queue as shadow raster.

use bytemuck::{Pod, Zeroable};

use super::super::compute::{group, pipeline};
use super::super::{gpu_timing::GpuTimer, posed_visibility::PosedVisibility, world::WorldFrame};
use super::Bindings;
use crate::engine::lighting::indirect::{Change, Field, INITIAL_PASSES, MAX_UPDATES, RAYS};
use crate::engine::lighting::transport::tracing::bodies::{Branch, Tree};
use crate::engine::render::common::dynamic_visibility::DynamicVisibility;

pub(super) const REGION: [u32; 3] = [24, 12, 24];
const CELL: f32 = 4.0;
const TRACE: &str = concat!(
    include_str!("lights.wgsl"),
    include_str!("../../../lighting/cabin.wgsl"),
    include_str!("emitter.wgsl"),
    include_str!("../posed_visibility_layout.wgsl"),
    include_str!("ray_buffers.wgsl"),
    include_str!("body_buffers.wgsl"),
    include_str!("../../../lighting/tracing.wgsl"),
    include_str!("../../../lighting/posed_traversal.wgsl"),
    include_str!("../../../lighting/tracing_scene.wgsl"),
    include_str!("../../../lighting/probe_grid.wgsl"),
    include_str!("probe_bindings.wgsl"),
    include_str!("../../../lighting/probe_radiance.wgsl"),
    include_str!("../../../lighting/probe_update.wgsl"),
);
const SCROLL: &str = concat!(
    include_str!("../../../lighting/probe_grid.wgsl"),
    include_str!("scroll.wgsl"),
);
const PUBLISH: &str = concat!(
    include_str!("../../../lighting/probe_grid.wgsl"),
    include_str!("publish.wgsl"),
);
const WORLD_GRID: &str = concat!(
    include_str!("lights.wgsl"),
    include_str!("../../../lighting/probe_grid.wgsl"),
    include_str!("world_grid.wgsl"),
);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct View {
    size_frame: [u32; 4],
    outer_size: [u32; 4],
    support: [[[f32; 4]; 2]; 2],
    near_min: [i32; 4],
    far_min: [i32; 4],
    spacing: [f32; 4],
    sky: [f32; 4],
    region: [f32; 4],
    counts: [u32; 4],
    controls: [u32; 4],
    reflections: [[f32; 4]; 2],
    previous: [[i32; 4]; 2],
}
// Each probe has room for all four interleaved sets of 8² visibility
// directions, followed by four rows of metadata and lobe coefficients.
// 4,096 motion pages also cover all 512 switched jobs × eight phases.
// Each direction has one immutable hit and separate, same-frame switch
// scratch for the complete hit, primary RGB and bounce transmission.
pub(super) const INTERSECTION_BYTES: u64 = 4096 * (32 + 64 * (32 + 32 + 16));
pub(super) const SCRATCH: [u32; 2] = [16 * 32, 20 * 16];
pub(super) fn job_bytes() -> u64 {
    VIEW_BYTES.saturating_add(
        u64::try_from(MAX_UPDATES)
            .unwrap_or(u64::MAX)
            .saturating_mul(16),
    )
}

pub const VIEW_BYTES: u64 = super::super::buffer_element_bytes::<View>();

#[derive(Clone)]
pub struct Volume {
    pub info: wgpu::Buffer,
    pub pool: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
}

fn texture(device: &wgpu::Device, label: &str, [width, height]: [u32; 2]) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

impl Volume {
    pub fn new(device: &wgpu::Device, size: [u32; 2]) -> Self {
        let info = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lighting-probe-view"),
            size: job_bytes(),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lighting-moment-filter"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            info,
            pool: texture(device, "lighting-probe-history", size),
            sampler,
        }
    }
}

pub(super) struct Programs {
    publish: wgpu::ComputePipeline,
    scroll: wgpu::ComputePipeline,
    assign: wgpu::ComputePipeline,
    trace: wgpu::ComputePipeline,
}

impl Programs {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        Self {
            publish: pipeline(device, "lighting-probe-publish", PUBLISH),
            scroll: pipeline(device, "lighting-probe-scroll", SCROLL),
            assign: pipeline(device, "lighting-world-lights", WORLD_GRID),
            trace: pipeline(device, "lighting-probe-trace", TRACE),
        }
    }
}

struct Pass {
    program: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
}

fn storage(device: &wgpu::Device, label: &'static str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    buffer: &mut wgpu::Buffer,
    data: &[u8],
    limit: u64,
) -> Result<bool, String> {
    if data.is_empty() {
        return Ok(false);
    }
    let bytes = u64::try_from(data.len()).map_err(|e| e.to_string())?;
    if bytes > limit {
        return Err("Dynamic ray data exceeds device storage limits".into());
    }
    let changed = bytes > buffer.size();
    if changed {
        *buffer = storage(
            device,
            "lighting-body-growth",
            bytes
                .checked_next_power_of_two()
                .unwrap_or(bytes)
                .min(limit),
        );
    }
    queue.write_buffer(buffer, 0, data);
    Ok(changed)
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(in crate::engine::render::wgpu) struct Motion {
    header: [u32; 4],
    regions: [[[f32; 4]; 2]; 32],
}

impl Motion {
    pub(super) const fn is_empty(&self) -> bool {
        self.header[0] == 0
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // Both unknown motion and an idle frame need only the header.
        let count = usize::try_from(self.header[0]).unwrap_or_default();
        let bounds = self.regions.get(..count).unwrap_or_default();
        let len = size_of_val(&self.header).saturating_add(size_of_val(bounds));
        let bytes = bytemuck::bytes_of(self);
        bytes.get(..len).unwrap_or(bytes)
    }

    fn invalidate(&mut self, bounds: Option<crate::engine::spatial::Aabb>) {
        let index = self.header[0];
        if let Some(b) = bounds
            && !b.is_empty()
            && b.min.iter().chain(&b.max).all(|n| n.is_finite())
            && let Ok(i) = usize::try_from(index)
            && let Some((active, remaining)) = self.regions.split_at_mut_checked(i)
        {
            // A box can leave one leaf slot and enter another. Count it
            // only once before deciding whether all paths must refresh.
            let region = [b.min, b.max].map(|[x, y, z]| [x, y, z, 0.0]);
            if active.contains(&region) {
                return;
            }
            if let Some(row) = remaining.first_mut() {
                *row = region;
                self.header[0] = index.saturating_add(1);
                return;
            }
        }
        self.header[0] = u32::MAX;
    }
}

pub struct Probes {
    motion: Motion,
    pub field: Field,
    pub reflections: [[f32; 4]; 2],
    pub(in crate::engine::render::wgpu) scene: wgpu::Buffer,
    pub(in crate::engine::render::wgpu) rigid: wgpu::Buffer,
    pub(in crate::engine::render::wgpu) instances: wgpu::Buffer,
    tree: Tree,
    revision: Option<u64>,
    albedo_revision: u64,
    pose_generation: Option<u64>,
    scratch: wgpu::TextureView,
    masks: wgpu::Buffer,
    visible_hits: wgpu::Buffer,
    region: Option<[f32; 4]>,
    surface_response: f32,
    assign: bool,
    words: u32,
    assignment: Pass,
    trace: wgpu::ComputePipeline,
    trace_group: Option<wgpu::BindGroup>,
    publish: Pass,
    scroll: Pass,
    scrolled: bool,
    seed: Option<wgpu::Buffer>,
    pub(in crate::engine::render::wgpu) mode: u32,
    #[cfg(feature = "visual-diagnostics")]
    direct_only: bool,
    limit: u64,
}

impl Probes {
    #[cfg(feature = "visual-diagnostics")]
    pub(in crate::engine::render::wgpu) const fn select(
        &mut self,
        diagnostic: super::super::diagnostics::VisualDiagnosticMode,
    ) {
        self.mode = diagnostic.lighting_control(self.direct_only);
    }

    fn publish_pass(
        device: &wgpu::Device,
        pool: &Volume,
        scratch: &wgpu::TextureView,
        programs: &Programs,
    ) -> Pass {
        let publisher = programs.publish.clone();
        Pass {
            group: group(
                device,
                &publisher,
                [
                    pool.info.as_entire_binding(),
                    wgpu::BindingResource::TextureView(scratch),
                    wgpu::BindingResource::TextureView(&pool.pool),
                ],
            ),
            program: publisher,
        }
    }

    fn scroll_pass(device: &wgpu::Device, pool: &Volume, programs: &Programs) -> Pass {
        let program = programs.scroll.clone();
        Pass {
            group: group(
                device,
                &program,
                [
                    pool.info.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&pool.pool),
                ],
            ),
            program,
        }
    }

    pub(super) fn new(
        device: &wgpu::Device,
        field: Field,
        geometry: wgpu::Buffer,
        bindings: &Bindings,
        plan: super::Plan,
        programs: &Programs,
    ) -> Self {
        let words = plan.header.grid[3];
        let bytes = plan.masks;
        let limit = plan.limit;
        let start = std::time::Instant::now();
        let masks = storage(device, "lighting-world-clusters", bytes);
        let pool = &bindings.volume;
        let program = programs.assign.clone();
        let assignment = Pass {
            group: group(
                device,
                &program,
                [
                    pool.info.as_entire_binding(),
                    bindings.lights.as_entire_binding(),
                    masks.as_entire_binding(),
                ],
            ),
            program,
        };
        let scratch = texture(device, "lighting-probe-updates", SCRATCH);
        let publish = Self::publish_pass(device, pool, &scratch, programs);
        let trace = programs.trace.clone();
        let [width, height] = field.profile.texture_size();
        #[cfg(feature = "visual-diagnostics")]
        let mode = u32::from(
            std::env::var("PLACES_BENCH").as_deref() == Ok("1")
                && std::env::var("PLACES_BENCH_DIRECT_ONLY").as_deref() == Ok("1"),
        );
        #[cfg(not(feature = "visual-diagnostics"))]
        let mode = 0;
        crate::engine::logging::info(format_args!(
            "[lighting-probes] geometry={} grids={} pool={} rays_per_group={RAYS} setup_ms={:.3} diagnostic={mode}",
            geometry.size(),
            bytes,
            u64::from(width)
                .saturating_mul(u64::from(height))
                .saturating_mul(8),
            start.elapsed().as_secs_f64() * 1_000.0_f64
        ));
        Self {
            motion: Motion {
                // Unknown body history and a new immutable world or
                // sampling grid. A target can outlive either replacement.
                header: [u32::MAX, 1, 0, 0],
                ..Motion::zeroed()
            },
            reflections: [[0.0; 4]; 2],
            field,
            scene: geometry,
            rigid: storage(device, "lighting-rigid", 16),
            instances: storage(
                device,
                "lighting-bodies",
                super::super::buffer_element_bytes::<Branch>(),
            ),
            tree: Tree::default(),
            revision: None,
            albedo_revision: 0,
            pose_generation: None,
            scratch,
            masks,
            visible_hits: storage(device, "probe-first-hit", INTERSECTION_BYTES),
            region: None,
            surface_response: f32::from(plan.quality.draws_surface_response()),
            assign: true,
            words,
            assignment,
            trace,
            trace_group: None,
            publish,
            scroll: Self::scroll_pass(device, pool, programs),
            scrolled: false,
            seed: None,
            mode,
            #[cfg(feature = "visual-diagnostics")]
            direct_only: mode == 1,
            limit,
        }
    }

    pub(super) const fn inherit_geometry(&mut self, previous: &mut Self) {
        std::mem::swap(&mut self.tree, &mut previous.tree);
        std::mem::swap(&mut self.instances, &mut previous.instances);
        std::mem::swap(&mut self.rigid, &mut previous.rigid);
        self.revision = previous.revision;
        self.albedo_revision = previous.albedo_revision;
    }

    pub(in crate::engine::render::wgpu) fn body_bytes(&self) -> u64 {
        self.instances.size().saturating_add(self.rigid.size())
    }

    pub(in crate::engine::render::wgpu) fn update_geometry(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        dynamic: &DynamicVisibility,
        posed: &PosedVisibility,
        available: u64,
    ) -> Result<(), String> {
        let retinted = self.albedo_revision != dynamic.albedo_revision();
        if self.revision != Some(dynamic.revision()) || retinted {
            use super::super::lighting_visibility::{bytes, capacity};
            let meshes = self
                .tree
                .update(dynamic.ray_instances(), self.limit, |bounds| {
                    self.motion.invalidate(Some(bounds));
                })?;
            let branches = capacity(
                self.instances.size(),
                bytes(&self.tree.branches),
                self.limit,
            )?;
            let geometry = capacity(
                self.rigid.size(),
                meshes.as_deref().map_or(0, bytes),
                self.limit,
            )?;
            let needed = branches.saturating_add(geometry);
            if needed > available {
                return Err(format!(
                    "Rigid visibility needs {needed} bytes, {available} available"
                ));
            }
            if branches > self.instances.size() {
                self.instances = storage(device, "lighting-body-growth", branches);
                self.trace_group = None;
            }
            for (start, run) in self.tree.changed_runs() {
                let offset = u64::try_from(start)
                    .unwrap_or_default()
                    .saturating_mul(super::super::buffer_element_bytes::<Branch>());
                queue.write_buffer(&self.instances, offset, bytemuck::cast_slice(run));
            }
            // Rigid path lists contain local mesh addresses. A new tree
            // or missed publication requires a full refresh. Posed
            // coverage is checked against the live roots each frame.
            if meshes.is_some()
                || self
                    .revision
                    .and_then(|v| dynamic.changed_regions_since(v))
                    .is_none()
            {
                self.motion.invalidate(None);
            }
            if let Some(rows) = meshes
                && upload(
                    device,
                    queue,
                    &mut self.rigid,
                    bytemuck::cast_slice(&rows),
                    self.limit,
                )?
            {
                self.trace_group = None;
            }
            if retinted {
                self.field.changed(Change::Radiance(
                    dynamic.albedo_region_since(self.albedo_revision),
                ));
                self.albedo_revision = dynamic.albedo_revision();
            }
            self.revision = Some(dynamic.revision());
        }
        if let Some(error) = &posed.error {
            return Err(format!("Unable to prepare posed ray geometry: {error}"));
        }
        if self.pose_generation != Some(posed.generation) {
            self.pose_generation = Some(posed.generation);
            self.trace_group = None;
        }
        Ok(())
    }

    pub(super) fn geometry_changed(&mut self, bounds: Option<crate::engine::spatial::Aabb>) {
        self.motion.invalidate(bounds);
        self.field.changed(Change::Geometry(bounds));
    }

    pub(in crate::engine::render::wgpu) fn take_motion(&mut self) -> Motion {
        std::mem::replace(&mut self.motion, Motion::zeroed())
    }

    pub(super) const fn invalidate_membership(&mut self, words: u32) {
        self.words = words;
        self.region = None;
    }

    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bindings: &Bindings,
        frame: &WorldFrame,
        posed: &PosedVisibility,
    ) -> Result<bool, String> {
        if self.trace_group.is_none() {
            self.trace_group = Some(group(
                device,
                &self.trace,
                [
                    self.scene.as_entire_binding(),
                    self.rigid.as_entire_binding(),
                    self.instances.as_entire_binding(),
                    posed.nodes.as_entire_binding(),
                    posed.triangles.as_entire_binding(),
                    bindings.lights.as_entire_binding(),
                    self.masks.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&bindings.depth),
                    wgpu::BindingResource::Sampler(&bindings.volume.sampler),
                    bindings.volume.info.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&bindings.volume.pool),
                    wgpu::BindingResource::TextureView(&self.scratch),
                    posed.materials.as_entire_binding(),
                    self.visible_hits.as_entire_binding(),
                ],
            ));
        }
        let previous = self.field.lower;
        let initialized = self.field.initialized();
        self.seed = None;
        if initialized || self.mode == 1 {
            self.field.schedule(frame.eye, &frame.frustum);
        } else {
            self.field.prime(frame.eye, &frame.frustum);
        }
        self.scrolled = initialized && previous != self.field.lower;
        let [near, far] = self.field.profile.dimensions;
        let [offset, _] = self.field.profile.cells();
        let lower = self.field.lower;
        let [sx, sy, sz] = REGION;
        let [cx, cy, cz] = frame.eye.to_array().map(|v| (v / CELL).floor() * CELL);
        let region = [
            12.0_f32.mul_add(-CELL, cx),
            6.0_f32.mul_add(-CELL, cy),
            12.0_f32.mul_add(-CELL, cz),
            CELL,
        ];
        self.assign = self.region != Some(region);
        let view = View {
            size_frame: near.extend(self.field.frame).to_array(),
            outer_size: far.extend(offset).to_array(),
            support: self
                .field
                .support
                .map(|ends| ends.map(|p| p.extend(0.0).to_array())),
            near_min: lower[0].extend(0).to_array(),
            far_min: lower[1].extend(0).to_array(),
            spacing: self.field.profile.spacing,
            sky: glam::Vec3::from_array(self.field.sky)
                .extend(self.surface_response)
                .to_array(),
            region,
            counts: [
                count(self.tree.branches.len())?,
                count(posed.node_count)?,
                count(posed.triangle_count)?,
                count(self.field.jobs.len())?,
            ],
            controls: [self.mode, sx, sy, sz],
            reflections: self.reflections,
            previous: previous.map(|low| low.extend(0).to_array()),
        };
        queue.write_buffer(&bindings.volume.info, 0, bytemuck::bytes_of(&view));
        if self.mode == 1 || self.field.jobs.is_empty() {
            return Ok(self.scrolled);
        }
        self.region = Some(region);
        if !initialized {
            use wgpu::util::DeviceExt;

            self.seed = Some(
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("lighting-initial-probes"),
                    contents: bytemuck::cast_slice(&self.field.jobs),
                    usage: wgpu::BufferUsages::COPY_SRC,
                }),
            );
            return Ok(true);
        }
        queue.write_buffer(
            &bindings.volume.info,
            VIEW_BYTES,
            bytemuck::cast_slice(&self.field.jobs),
        );
        Ok(true)
    }

    /// Include every initial batch and both passes over the switched prefix.
    #[cfg(feature = "visual-diagnostics")]
    pub(super) fn trace_groups(&self) -> u32 {
        if self.mode == 1 {
            return 0;
        }
        let groups = self.field.trace_groups();
        if self.seed.is_some() {
            return groups.saturating_mul(u32::from(INITIAL_PASSES));
        }
        let [switched, phases] = self.field.switch_groups();
        groups.saturating_add(switched.saturating_mul(phases))
    }

    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, timer: &GpuTimer, volume: &Volume) {
        let Some(resources) = &self.trace_group else {
            return;
        };
        let labelled = |label| (label, timer.compute_writes(label));
        if self.scrolled {
            let [near, far] = self.field.profile.cells();
            let cells = near.max(far);
            dispatch(
                encoder,
                labelled("probe-scroll"),
                &self.scroll.program,
                &self.scroll.group,
                cells.div_ceil(64),
                2,
            );
        }
        if self.field.jobs.is_empty() || self.mode == 1 {
            return;
        }
        if self.assign && self.words != 0 {
            dispatch(
                encoder,
                labelled("world-clusters"),
                &self.assignment.program,
                &self.assignment.group,
                REGION
                    .into_iter()
                    .fold(1_u32, u32::saturating_mul)
                    .div_ceil(64),
                self.words,
            );
        }
        let update =
            |commands: &mut wgpu::CommandEncoder, [trace, publish]: [_; 2], work, columns, rows| {
                dispatch(commands, trace, &self.trace, resources, columns, rows);
                dispatch(
                    commands,
                    publish,
                    &self.publish.program,
                    &self.publish.group,
                    work,
                    1,
                );
            };
        let [switched, phases] = self.field.switch_groups();
        if let Some(seed) = &self.seed {
            // Complete every angular stratum before the first scene reads
            // this volume. Process the full batch before exchanging bounce.
            let [mut start, mut end] = timer.compute_span("probe-seed");
            for step in 1..=INITIAL_PASSES {
                let mut base = 0_u64;
                let mut chunks = self.field.jobs.chunks(MAX_UPDATES);
                while let Some(batch) = chunks.next() {
                    let last = step == INITIAL_PASSES && chunks.len() == 0;
                    let count = u32::try_from(batch.len()).unwrap_or_default();
                    let size = u64::from(count).saturating_mul(16);
                    encoder.copy_buffer_to_buffer(seed, base, &volume.info, VIEW_BYTES, size);
                    update(
                        encoder,
                        [
                            ("probe-seed-trace", start.take()),
                            ("probe-seed-publish", if last { end.take() } else { None }),
                        ],
                        count,
                        count,
                        phases,
                    );
                    base = base.saturating_add(size);
                }
            }
            return;
        }
        if switched > 0 {
            update(
                encoder,
                [
                    labelled("probe-switch-trace"),
                    labelled("probe-switch-publish"),
                ],
                switched,
                switched,
                phases,
            );
        }
        let count = u32::try_from(self.field.jobs.len()).unwrap_or_default();
        update(
            encoder,
            [labelled("probe-trace"), labelled("probe-publish")],
            count,
            self.field.trace_groups(),
            1,
        );
    }
}

fn dispatch(
    commands: &mut wgpu::CommandEncoder,
    (label, timestamp_writes): (&str, Option<wgpu::ComputePassTimestampWrites<'_>>),
    pipeline: &wgpu::ComputePipeline,
    inputs: &wgpu::BindGroup,
    x: u32,
    y: u32,
) {
    let mut pass = commands.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some(label),
        timestamp_writes,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, inputs, &[]);
    pass.dispatch_workgroups(x, y, 1);
}

fn count(value: usize) -> Result<u32, String> {
    u32::try_from(value).map_err(|e| e.to_string())
}
