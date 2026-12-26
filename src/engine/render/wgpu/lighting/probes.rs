//! Installed-world diffuse transport. Off-screen light assignment, tracing
//! and history publication are ordered on the same queue as shadow raster.

use bytemuck::{Pod, Zeroable};

use super::super::compute::{group, pipeline};
use super::super::{gpu_timing::GpuTimer, posed_visibility::PosedVisibility, world::WorldFrame};
use super::Bindings;
use crate::engine::lighting::indirect::{Field, MAX_UPDATES, RAYS, TILE_HEIGHT, TILE_WIDTH};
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
pub(super) const SCRATCH: [u32; 2] = [TILE_WIDTH * 32, TILE_HEIGHT * 16];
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

pub struct Probes {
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
    sampler: wgpu::Sampler,
    masks: wgpu::Buffer,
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
        let words = plan.grid.words;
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
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lighting-hit-visibility"),
            compare: Some(wgpu::CompareFunction::LessEqual),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let [width, height] = field.profile.texture_size();
        #[cfg(feature = "visual-diagnostics")]
        let mode = u32::from(
            std::env::var("PLACES_BENCH").as_deref() == Ok("1")
                && std::env::var("PLACES_BENCH_DIRECT_ONLY").as_deref() == Ok("1"),
        );
        #[cfg(not(feature = "visual-diagnostics"))]
        let mode = 0;
        crate::engine::logging::info(format_args!(
            "[lighting-probes] geometry={} grids={} pool={} rays_per_job={RAYS} setup_ms={:.3} diagnostic={mode}",
            geometry.size(),
            bytes,
            u64::from(width)
                .saturating_mul(u64::from(height))
                .saturating_mul(8),
            start.elapsed().as_secs_f64() * 1_000.0_f64
        ));
        Self {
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
            sampler,
            masks,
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
            let meshes = self.tree.update(dynamic.ray_instances(), self.limit)?;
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
            let changed = upload(
                device,
                queue,
                &mut self.instances,
                bytemuck::cast_slice(&self.tree.branches),
                self.limit,
            )?;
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
            if changed {
                self.trace_group = None;
            }
            if retinted {
                self.field
                    .changed(dynamic.albedo_region_since(self.albedo_revision), false);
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

    pub const fn source_changed(&mut self) {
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
                    wgpu::BindingResource::Sampler(&self.sampler),
                    bindings.volume.info.as_entire_binding(),
                    wgpu::BindingResource::TextureView(&bindings.volume.pool),
                    wgpu::BindingResource::TextureView(&self.scratch),
                    posed.materials.as_entire_binding(),
                ],
            ));
        }
        let previous = self.field.lower;
        let initialized = self.field.frame != 0;
        self.field.schedule(frame.eye, &frame.frustum);
        self.scrolled = initialized && previous != self.field.lower;
        let [x, y, z] = self.field.profile.dimensions;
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
            size_frame: [x, y, z, self.field.frame],
            near_min: lower[0].extend(self.field.fixed_edges()).to_array(),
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
        queue.write_buffer(
            &bindings.volume.info,
            VIEW_BYTES,
            bytemuck::cast_slice(&self.field.jobs),
        );
        Ok(true)
    }

    pub fn encode(&self, encoder: &mut wgpu::CommandEncoder, timer: &GpuTimer) {
        let Some(resources) = &self.trace_group else {
            return;
        };
        let mut run = |label: &'static str,
                       pipeline: &wgpu::ComputePipeline,
                       inputs: &wgpu::BindGroup,
                       x: u32,
                       y: u32| {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(label),
                timestamp_writes: timer.compute_writes(label),
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, inputs, &[]);
            pass.dispatch_workgroups(x, y, 1);
        };
        if self.scrolled {
            let cells = self
                .field
                .profile
                .dimensions
                .into_iter()
                .fold(1_u32, u32::saturating_mul);
            run(
                "probe-scroll",
                &self.scroll.program,
                &self.scroll.group,
                cells.div_ceil(64),
                2,
            );
        }
        if self.field.jobs.is_empty() || self.mode == 1 {
            return;
        }
        if self.assign {
            run(
                "world-clusters",
                &self.assignment.program,
                &self.assignment.group,
                REGION
                    .into_iter()
                    .fold(1_u32, u32::saturating_mul)
                    .div_ceil(64),
                self.words,
            );
        }
        let count = u32::try_from(self.field.jobs.len()).unwrap_or_default();
        run("probe-trace", &self.trace, resources, count, 1);
        run(
            "probe-publish",
            &self.publish.program,
            &self.publish.group,
            count,
            1,
        );
    }
}

fn count(value: usize) -> Result<u32, String> {
    u32::try_from(value).map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "../../../tests/probe_updates.rs"]
mod tests;
