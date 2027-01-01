//! Installed-world diffuse transport. Off-screen light assignment, tracing
//! and history publication are ordered on the same queue as shadow raster.

use crate::engine::spatial::Aabb;
use bytemuck::{Pod, Zeroable};

use super::super::compute::{group, pipeline};
use super::super::{gpu_timing::GpuTimer, posed_visibility::PosedVisibility, world::WorldFrame};
use super::Bindings;
use crate::engine::lighting::indirect::{
    Change, Field, FineFilter, INITIAL_PASSES, MAX_UPDATES, RAYS,
};
use crate::engine::lighting::sources::LiveLight;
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
    sites: [[f32; 4]; 2],
    near_min: [i32; 3],
    fixed_locals: u32,
    far_min: [i32; 3],
    clustered: u32,
    geometry_version: u32,
    lamp_version: u32,
    binary_mobile: u32,
    switch_pages: u32,
    shadows: ShadowEpoch,
    pose_sweep: [[f32; 4]; 2],
    dirty_faces: [[u32; 4]; 4],
    spacing: [f32; 4],
    sky: [f32; 3],
    fine_filter: u32,
    region: [f32; 4],
    counts: [u32; 4],
    controls: [u32; 4],
    reflections: [[f32; 4]; 2],
    previous: [[i32; 4]; 2],
}
// Each probe has room for all four interleaved sets of 8² visibility
// directions, followed by four rows of metadata and lobe coefficients.
// The same 20.125 MiB budget fits 6,784 32-byte headers with 64 hits
// and path records each. A multiple of 128 keeps odd probe strides
// distinct. A simultaneous switch uses at most 512 × 8 pages.
const HIT_PAGES: u64 = 6_784;
// Last word of page zero's 32-byte header. Both probe passes share
// this field-wide dependency stamp, independently of page ownership.
const CHANGE_OFFSET: u64 = 28;
pub(super) const INTERSECTION_BYTES: u64 = HIT_PAGES * (32 + 64 * (32 + 16));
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
    pub(in crate::engine::render::wgpu) const fn is_empty(&self) -> bool {
        self.header[0] == 0
    }

    /// Check each old and new extent independently. Overflow or unknown
    /// motion cannot certify that any view is unchanged.
    pub(in crate::engine::render::wgpu) fn affects(
        &self,
        mut visible: impl FnMut(&Aabb) -> bool,
    ) -> bool {
        let count = usize::try_from(self.header[0]).unwrap_or(usize::MAX);
        self.regions.get(..count).is_none_or(|regions| {
            regions.iter().any(|&[low, high]| {
                visible(&Aabb {
                    min: glam::Vec4::from_array(low).truncate().to_array(),
                    max: glam::Vec4::from_array(high).truncate().to_array(),
                })
            })
        })
    }

    // The refit callback includes both old and new leaf bounds. An empty
    // list or the overflow/invalid sentinel cannot certify a changed tree.
    fn sweep(&self) -> Option<Aabb> {
        let count = usize::try_from(self.header[0]).ok()?;
        self.regions
            .get(..count)?
            .iter()
            .map(|&[low, high]| Aabb {
                min: glam::Vec4::from_array(low).truncate().to_array(),
                max: glam::Vec4::from_array(high).truncate().to_array(),
            })
            .reduce(|a, b| a.union(&b))
    }

    pub(super) const fn for_receivers(mut self, endpoints: bool) -> Self {
        self.header[2] = if endpoints { 1 } else { 0 };
        self
    }

    pub(super) fn bytes(&self) -> &[u8] {
        // Both unknown motion and an idle frame need only the header.
        let count = usize::try_from(self.header[0]).unwrap_or_default();
        let bounds = self.regions.get(..count).unwrap_or_default();
        let len = size_of_val(&self.header).saturating_add(size_of_val(bounds));
        let bytes = bytemuck::bytes_of(self);
        bytes.get(..len).unwrap_or(bytes)
    }

    pub(in crate::engine::render::wgpu) fn invalidate(&mut self, bounds: Option<Aabb>) {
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum Endpoints {
    #[default]
    Moving,
    Replace,
    Ready,
}

// Screen visibility depends on projection and depth. Probe-hit sums
// additionally depend on radiance, so they retain their own lamp version.
#[repr(C)]
#[derive(Clone, Copy, Default, Pod, Zeroable)]
struct ShadowEpoch {
    version: u32,
    padding: u32,
    moving: MovingLights,
}

// ShadowMask stores exactly two words. Later lights always query live depth.
#[repr(transparent)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Pod, Zeroable)]
pub(super) struct MovingLights([u32; 2]);

impl MovingLights {
    pub(super) fn exclude(&mut self, slot: usize) {
        if let Some(word) = self.0.get_mut(slot / 32) {
            *word |= 1 << (slot % 32);
        }
    }
}

// Zero is invalid. After overflow a generation stays disabled until
// the field, its textures and all intersection pages are replaced.
#[derive(Default)]
struct Generations {
    geometry: u32,
    lamps: u32,
    shadows: ShadowEpoch,
    last_geometry: u32,
    projection: Option<glam::Mat4>,
    endpoints: Endpoints,
    // Union since this geometry version began. A page can be many
    // submissions old when its site is selected again.
    sweep: Option<Aabb>,
    dirty_faces: [[u32; 4]; 4],
    pose_revision: Option<u64>,
    inputs_changed: bool,
    exhausted: bool,
}

impl Generations {
    fn sync_projection(&mut self, projection: glam::Mat4) {
        if self.projection.replace(projection) != Some(projection) {
            self.endpoints = Endpoints::Moving;
        } else if self.endpoints == Endpoints::Moving {
            self.endpoints = Endpoints::Replace;
        }
    }

    // A skipped drawable cannot warm endpoint records. A steady view
    // must actually replace the old keys before any later view can read.
    const fn finish_receivers(&mut self) {
        if matches!(self.endpoints, Endpoints::Replace) {
            self.endpoints = Endpoints::Ready;
        }
    }

    const fn endpoint_mode(&self) -> i32 {
        if self.exhausted {
            return -1;
        }
        match self.endpoints {
            Endpoints::Moving => 0,
            Endpoints::Replace => 1,
            Endpoints::Ready => 2,
        }
    }

    const fn reset_geometry(&mut self) {
        self.sweep = None;
        self.inputs_changed = true;
        Self::advance(&mut self.geometry);
    }

    fn refit(&mut self, region: Aabb) {
        self.inputs_changed = true;
        self.sweep = Some(self.sweep.map_or(region, |old| old.union(&region)));
    }

    fn sync_geometry(
        &mut self,
        revision: u64,
        motion: Option<Aabb>,
        rigid: Option<Aabb>,
        replaced: bool,
    ) {
        let previous = self.pose_revision.replace(revision);
        if replaced || revision == u64::MAX {
            self.reset_geometry();
            return;
        }
        if previous != Some(revision) {
            // Only consecutive refits have a complete record of occupied
            // and vacated space. Membership, repaint or gaps reset all hits.
            if previous.is_some()
                && previous == revision.checked_sub(1)
                && let Some(bounds) = motion
                && !bounds.is_empty()
                && bounds.min.into_iter().chain(bounds.max).all(f32::is_finite)
            {
                self.refit(bounds);
            } else {
                self.reset_geometry();
                return;
            }
        } else if rigid.is_none() && self.sweep.is_some() {
            // Motion stopped. Begin a fresh version without spatial exclusions.
            self.reset_geometry();
        }
        if let Some(bounds) = rigid {
            self.refit(bounds);
        }
    }

    fn sync_depth(&mut self, updated: impl Iterator<Item = (usize, u8)>) {
        // The epoch fixes the set of volatile faces. Folding higher light
        // indices onto the first 64 can only rule out extra cache hits.
        let mut faces = [[0_u32; 4]; 4];
        for (source, mask) in updated {
            let index = source & 63;
            if let Some(word) = faces
                .get_mut(index >> 4_u32)
                .and_then(|group| group.get_mut((index >> 2_u32) & 3))
            {
                *word |= u32::from(mask) << ((index & 3) << 3_u32);
            }
        }
        if self.dirty_faces != faces {
            self.dirty_faces = faces;
            Self::advance(&mut self.lamps);
            Self::advance(&mut self.shadows.version);
        }
    }

    fn pose_bounds(&self) -> [[f32; 4]; 2] {
        self.sweep.map_or([[0.0; 4]; 2], |bounds| {
            [
                glam::Vec3::from_array(bounds.min).extend(1.0).to_array(),
                glam::Vec3::from_array(bounds.max).extend(1.0).to_array(),
            ]
        })
    }

    const fn advance(value: &mut u32) {
        if *value != 0 {
            *value = value.wrapping_add(1);
        }
    }
}

// A short attachment tail is cheaper to test in order at the hit than
// to rebuild the full grid as a beam moves. Retain the grid for crowds.
const fn clustered_count(fixed: u32, locals: u32) -> u32 {
    if locals.saturating_sub(fixed) <= 4 {
        fixed
    } else {
        locals
    }
}

pub struct Probes {
    motion: Motion,
    // Captures also depend on emitters, posed actors and shadow updates.
    // Keep their bounds separate from the rigid ray index on the GPU.
    pub(in crate::engine::render::wgpu) reflection_changes: Motion,
    generations: Generations,

    fixed_locals: u32,
    clustered: u32,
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
    pub(super) masks: wgpu::Buffer,
    visible_hits: wgpu::Buffer,
    region: Option<[f32; 4]>,
    assign: bool,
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
        hits: &wgpu::Buffer,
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
                    hits.as_entire_binding(),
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
        let fixed_locals = plan.fixed_locals;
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
        let visible_hits = storage(device, "probe-first-hit", INTERSECTION_BYTES);
        let publish = Self::publish_pass(device, pool, &scratch, &visible_hits, programs);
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
            reflection_changes: Motion {
                header: [u32::MAX, 0, 0, 0],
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
            visible_hits,
            region: None,
            assign: true,
            fixed_locals,
            clustered: clustered_count(fixed_locals, plan.header.counts[0]),
            generations: Generations {
                geometry: 1,
                lamps: 1,
                shadows: ShadowEpoch {
                    version: 1,
                    ..ShadowEpoch::default()
                },
                inputs_changed: true,
                ..Generations::default()
            },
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

    pub(super) const fn inherit_live(&mut self, previous: &mut Self, shared_volume: bool) {
        if shared_volume {
            // Transfer the latest slot owners, age and dirty state at commit.
            // Only the live grid wrote this history during shadow prefill.
            // Intersection pages and receiver caches start cold on new depth.
            let profile = self.field.profile;
            std::mem::swap(&mut self.field, &mut previous.field);
            self.field.profile = profile;
            self.generations.exhausted = previous.generations.exhausted;
        }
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
        let rigid_changed = self.revision != Some(dynamic.revision()) || retinted;
        let mut refit = None;
        if rigid_changed {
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
            // Bridge at most 1 KiB per avoided driver call. The CPU tree is
            // authoritative for intermediate branches, including their tint.
            let max_gap = const { 1024 / std::mem::size_of::<Branch>() };
            for (start, run) in self.tree.changed_runs(max_gap) {
                let offset = u64::try_from(start)
                    .unwrap_or_default()
                    .saturating_mul(super::super::buffer_element_bytes::<Branch>());
                let _work =
                    crate::engine::perf::workload::span("probe_write", std::mem::size_of_val(run));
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
            } else if !retinted
                && self.revision.and_then(|v| v.checked_add(1)) == Some(dynamic.revision())
            {
                // Only in-place refits keep the same mesh and branch addresses.
                // Use the whole sweep, independent of the scheduler's local halo.
                refit = self.motion.sweep();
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
                let region = dynamic.albedo_region_since(self.albedo_revision);
                self.reflection_changes.invalidate(region);
                self.field.changed(Change::Radiance(region));
                self.albedo_revision = dynamic.albedo_revision();
            }
            self.revision = Some(dynamic.revision());
        }
        self.generations.sync_geometry(
            posed.revision,
            posed.motion,
            refit,
            (rigid_changed && refit.is_none()) || self.pose_generation != Some(posed.generation),
        );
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
        self.reflection_changes.invalidate(bounds);
        self.generations.reset_geometry();
        self.field.changed(Change::Geometry(bounds));
    }

    pub(super) fn light_changed(&mut self, light: &LiveLight) {
        self.reflection_changes
            .invalidate(light.reflection_bounds());
        self.field.light_changed(light);
    }

    pub(in crate::engine::render::wgpu) fn clear_reflection_changes(&mut self) {
        self.reflection_changes = Motion::zeroed();
    }

    pub(in crate::engine::render::wgpu) const fn moving_view(&self) -> bool {
        self.generations.endpoint_mode() == 0
    }

    pub(in crate::engine::render::wgpu) const fn motion(&self) -> &Motion {
        &self.motion
    }

    pub(in crate::engine::render::wgpu) fn clear_motion(&mut self) {
        self.motion = Motion::zeroed();
        self.generations.finish_receivers();
    }

    pub(super) const fn wake(&mut self) {
        self.generations.inputs_changed = true;
    }

    pub(super) const fn sync_locals(&mut self, locals: u32) {
        // Retire masks before the header can remove or recycle a slot.
        Generations::advance(&mut self.generations.shadows.version);
        let clustered = clustered_count(self.fixed_locals, locals);
        if self.clustered != clustered {
            self.clustered = clustered;
            self.region = None;
        }
    }

    pub(super) fn invalidate_membership(&mut self, index: usize) {
        if u32::try_from(index).is_ok_and(|slot| slot < self.clustered) {
            self.region = None;
        }
    }

    pub(super) fn sync_depth(&mut self, updated: impl Iterator<Item = (usize, u8)>) {
        self.generations.sync_depth(updated);
    }

    // A reflected image contains radiance, even where a receiver can
    // keep its visibility masks across a change of lamp colour.
    pub(in crate::engine::render::wgpu) const fn lamp_epoch(&self) -> u32 {
        if self.mode == 0 {
            self.generations.lamps
        } else {
            0
        }
    }

    pub(in crate::engine::render::wgpu) const fn shadow_epoch(&self) -> u32 {
        if self.mode == 0 {
            self.generations.shadows.version
        } else {
            0
        }
    }

    pub(super) const fn lamps_changed(&mut self, shadow_changed: bool) {
        Generations::advance(&mut self.generations.lamps);
        if shadow_changed {
            Generations::advance(&mut self.generations.shadows.version);
        }
    }

    // An attached light can move continuously without discarding the
    // masks of its stationary neighbours. A transition in either direction
    // retires all records that could still refer to its former projection.
    pub(super) fn sync_moving_lights(&mut self, moving: MovingLights) {
        let shadows = &mut self.generations.shadows;
        if shadows.moving != moving {
            shadows.moving = moving;
            Generations::advance(&mut shadows.version);
        }
    }

    fn wake_dependents(&mut self, queue: &wgpu::Queue) {
        // A newly installed field starts with empty history. After a frame
        // counter wrap keep tracing normally instead of accepting an old tag.
        if !self.generations.exhausted
            && (self.generations.inputs_changed
                || self.scrolled
                || self.assign
                || self.field.frame == u32::MAX)
        {
            let stamp = self.field.frame;
            queue.write_buffer(
                &self.visible_hits,
                CHANGE_OFFSET,
                bytemuck::bytes_of(&stamp),
            );
            self.generations.exhausted = stamp == u32::MAX;
            self.generations.inputs_changed = false;
        }
    }

    fn bind_trace(&mut self, device: &wgpu::Device, bindings: &Bindings, posed: &PosedVisibility) {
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
    }

    // The job list covers both publications of a switched site. During
    // priming, scrolls, support fades or geometry changes it cannot prove
    // that an old receiver answer is still current.
    const fn can_reuse_receivers(&self) -> bool {
        !self.moving_view()
            && !self.scrolled
            && self.motion.is_empty()
            && self.mode == 0
            && !self.generations.exhausted
            && self.generations.geometry != 0
            && self.generations.geometry == self.generations.last_geometry
            && self.field.jobs.len() <= MAX_UPDATES
    }

    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bindings: &Bindings,
        frame: &WorldFrame,
        posed: &PosedVisibility,
        capture_due: bool,
    ) -> Result<bool, String> {
        self.bind_trace(device, bindings, posed);
        let previous_support = self.field.support;
        let previous = self.field.lower;
        let initialized = self.field.initialized();
        self.seed = None;
        if initialized || self.mode == 1 {
            self.field.schedule(frame.eye, &frame.frustum, capture_due);
        } else {
            self.field.prime(frame.eye, &frame.frustum);
        }
        self.scrolled = initialized && previous != self.field.lower;
        let [near, far] = self.field.profile.dimensions;
        let [offset, _] = self.field.profile.cells();
        let lower = self.field.lower;
        let [sx, sy, sz] = REGION;
        let region = self
            .field
            .light_grid_origin(frame.eye, REGION, CELL)
            .extend(CELL)
            .to_array();
        let [switched, phases] = self.field.switch_groups();
        self.assign = self.region != Some(region);
        self.wake_dependents(queue);
        self.generations.sync_projection(frame.view_projection);
        let stable =
            initialized && previous_support == self.field.support && self.can_reuse_receivers();
        self.generations.last_geometry = self.generations.geometry;
        let view = View {
            size_frame: near.extend(self.field.frame).to_array(),
            outer_size: far.extend(offset).to_array(),
            support: self
                .field
                .support
                .map(|ends| ends.map(|p| p.extend(0.0).to_array())),
            sites: self.field.site_bounds.map(|p| p.extend(0.0).to_array()),
            near_min: lower[0].to_array(),
            fixed_locals: self.fixed_locals,
            far_min: lower[1].to_array(),
            clustered: self.clustered,
            geometry_version: self.generations.geometry,
            lamp_version: self.generations.lamps,
            binary_mobile: u32::from(
                !self.tree.has_blend && (posed.node_count == 0 || !posed.has_blend),
            ),
            switch_pages: switched.saturating_mul(phases),
            shadows: self.generations.shadows,
            pose_sweep: self.generations.pose_bounds(),
            dirty_faces: self.generations.dirty_faces,
            spacing: self.field.profile.spacing,
            sky: self.field.sky,
            fine_filter: match self.field.profile.filter {
                FineFilter::Trilinear => 0,
                FineFilter::Tetrahedral => 1,
                FineFilter::Balanced => 2,
            },
            // A receiver can move on an idle probe frame. Only advertise the
            // grid that was actually assigned, or a zero pitch if invalidated.
            region: if self.field.jobs.is_empty() || self.mode == 1 {
                self.region.unwrap_or_default()
            } else {
                region
            },
            counts: [
                count(self.tree.branches.len())?,
                count(posed.node_count)?,
                count(posed.triangle_count)?,
                count(self.field.jobs.len())?,
            ],
            controls: [self.mode, sx, sy, sz],
            reflections: self.reflections,
            previous: [
                previous[0].extend(i32::from(stable)).to_array(),
                previous[1]
                    .extend(self.generations.endpoint_mode())
                    .to_array(),
            ],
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
        if self.assign && self.clustered != 0 {
            dispatch(
                encoder,
                labelled("world-clusters"),
                &self.assignment.program,
                &self.assignment.group,
                REGION
                    .into_iter()
                    .fold(1_u32, u32::saturating_mul)
                    .div_ceil(64),
                self.clustered.div_ceil(32),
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

#[cfg(test)]
#[path = "../../../tests/probe_reuse.rs"]
mod tests;
