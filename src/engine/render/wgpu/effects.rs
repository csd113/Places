//! Ambient effect billboards on wgpu: the GPU side of
//! [`EffectScene`](crate::engine::render::common::effects::EffectScene).
//!
//! The neutral scene owns the emitters, resolves their materials and evaluates
//! every particle's pose as a pure function of the animation clock. This
//! module owns exactly three GPU things:
//!
//! * **one vertex/index buffer pair, sized once to the level budget** — the
//!   scene reserves its actual steam plus weather budget once, bounded by
//!   the two schema caps; a frame only writes the
//!   *used* vertex range with `Queue::write_buffer`;
//! * **one uploaded sheet per distinct effect material**, resolved through the
//!   shared [`TextureCache`] exactly like a prop or fixture sheet (the cache's
//!   layout is the pipeline's group 1, and the sheet's own clamp/repeat and
//!   filtering policy travels with it);
//! * **one pipeline per colour target format**, built from [`EffectsPipeline`]:
//!   straight-alpha blending (`SrcAlpha`/`OneMinusSrcAlpha`), `LessEqual` depth
//!   with **writes off**, and no culling (a billboard is visible from both
//!   sides).
//!
//! Nothing here is created per frame: [`WgpuEffects::sync`] rewrites the
//! vertex buffer's used range and the encode draws the scene's fixed,
//! material-contiguous index ranges. Snow uses the same pipeline and buffers,
//! but only uploads/draws flakes surviving its camera and shelter culling.

use std::sync::Arc;

use super::surface::DEPTH_FORMAT;
use super::texture::{CacheOutcome, GpuTexture, TextureCache, TextureFiltering, TextureSemantic};
use super::world::{CAMERA_UNIFORM_SIZE, CameraUniform, camera_uniform_changed};
use crate::engine::quality::{QualityLevel, TextureQuality};
use crate::engine::render::common::effects::{
    EffectScene, EffectVertex, INDICES_PER_PARTICLE, MAX_EFFECT_INDICES_PER_LEVEL,
    MAX_EFFECT_VERTICES_PER_LEVEL, VERTS_PER_PARTICLE,
};

/// The effect shader source, committed beside this module.
pub const EFFECTS_SHADER_SRC: &str = include_str!("effects.wgsl");

/// The shader's vertex entry point.
pub const EFFECTS_VERTEX_ENTRY: &str = "vs_main";

/// The shader's fragment entry point.
pub const EFFECTS_FRAGMENT_ENTRY: &str = "fs_main";

/// Bytes between consecutive effect vertices.
pub const EFFECT_VERTEX_STRIDE: u64 = super::buffer_element_bytes::<EffectVertex>();

/// Vertex attribute locations, matching `effects.wgsl`'s `VertexIn`.
const EFFECT_ATTRIB_POSITION: u32 = 0;
const EFFECT_ATTRIB_COLOR: u32 = 1;
const EFFECT_ATTRIB_UV: u32 = 2;

const EFFECT_VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 3] = wgpu::vertex_attr_array![
    EFFECT_ATTRIB_POSITION => Float32x3,
    EFFECT_ATTRIB_COLOR => Float32x4,
    EFFECT_ATTRIB_UV => Float32x2,
];

/// The explicit effect vertex buffer layout: position, colour/alpha, UV, in
/// that byte order and 4-byte-granular offsets (0, 12, 28), stride 36.
#[must_use]
pub const fn effect_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: EFFECT_VERTEX_STRIDE,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &EFFECT_VERTEX_ATTRIBUTES,
    }
}

/// The reference's translucent blend state, written out explicitly.
///
/// Exactly the world translucent variant's state: `SrcAlpha`/`OneMinusSrcAlpha`
/// with `FUNC_ADD` for both the colour and the alpha channel. WebGPU's
/// convenience `ALPHA_BLENDING` uses `ONE`/`ONE_MINUS_SRC_ALPHA` for the alpha
/// channel, which is a different (if rarely visible) contract, so it is not
/// used.
const EFFECT_BLEND: wgpu::BlendState = wgpu::BlendState {
    color: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
    alpha: wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    },
};

/// The camera bind group layout: one frame uniform at binding 0, visible to
/// the vertex stage (the fragment stage has no view-dependent term).
fn camera_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-wgpu-effects-camera-layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(CAMERA_UNIFORM_SIZE),
            },
            count: None,
        }],
    })
}

/// Builds one effect pipeline for one colour target format.
fn build_effect_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    pipeline_layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("places-wgpu-effects"),
        layout: Some(pipeline_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(EFFECTS_VERTEX_ENTRY),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(effect_vertex_layout())],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            // A billboard is a two-sided quad: the CPU orients it towards the
            // camera, but a cull would make a puff pop when the camera crosses
            // its plane.
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            // Steam is translucent: it tests against the opaque world's depth
            // but never writes depth, exactly like the world translucent pass.
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(EFFECTS_FRAGMENT_ENTRY),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &super::surface::color_target_constants(format),
                ..Default::default()
            },
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(EFFECT_BLEND),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// The effect pass pipeline, its camera uniform and the group-1 texture layout
/// it expects.
///
/// One pipeline is built per colour target format (the main surface and the
/// offscreen scene target); the camera buffer and bind group are
/// format-independent and persist for the pipeline's lifetime, exactly like
/// [`super::world::WorldPipeline`] and [`super::decals::DecalPipeline`].
pub struct EffectsPipeline {
    pipeline: wgpu::RenderPipeline,
    camera_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// The last uploaded camera state, so a still camera writes nothing.
    uploaded: Option<CameraUniform>,
}

impl EffectsPipeline {
    /// Builds the effect pipeline for one colour target format.
    ///
    /// `texture_layout` is the shared [`TextureCache`] layout (group 1): the
    /// sheet bind groups the cache already built are bound unchanged, exactly
    /// like the world and decal passes.
    #[must_use]
    pub fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        texture_layout: &wgpu::BindGroupLayout,
    ) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("places-wgpu-effects-shader"),
            source: wgpu::ShaderSource::Wgsl(EFFECTS_SHADER_SRC.into()),
        });
        let camera_layout = camera_bind_group_layout(device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("places-wgpu-effects-pipeline-layout"),
            bind_group_layouts: &[Some(&camera_layout), Some(texture_layout)],
            immediate_size: 0,
        });
        let camera_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-effects-camera"),
            size: CAMERA_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("places-wgpu-effects-camera"),
            layout: &camera_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_buffer.as_entire_binding(),
            }],
        });
        let pipeline = build_effect_pipeline(device, format, &pipeline_layout, &shader);
        Self {
            pipeline,
            camera_buffer,
            bind_group,
            uploaded: None,
        }
    }

    /// Uploads the frame's corrected view-projection and eye position when they
    /// changed.
    ///
    /// The same one-uniform, compare-before-write contract as
    /// [`super::world::WorldPipeline::upload_camera`]: a still camera never
    /// touches the buffer, and any change to either field reaches the shader.
    pub fn upload_camera(
        &mut self,
        queue: &wgpu::Queue,
        view_projection: glam::Mat4,
        eye: glam::Vec3,
    ) {
        let uniform = CameraUniform::new(view_projection, eye);
        if !camera_uniform_changed(self.uploaded, uniform) {
            return;
        }
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&uniform));
        self.uploaded = Some(uniform);
    }
}

/// One material-contiguous draw range of the uploaded vertex/index buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EffectsGroupGpu {
    /// Index into [`WgpuEffects::textures`].
    texture: usize,
    /// First index into the shared index buffer.
    first_index: u32,
    /// Indices this group draws (a multiple of six).
    index_count: u32,
    /// Vertices this group draws.
    vertex_count: u32,
    globe: bool,
}

/// What one upload or frame submitted, as plain counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EffectGpuStats {
    /// Live emitters in the uploaded scene.
    pub emitters: usize,
    /// Particles the scene can draw.
    pub particles: usize,
    /// Distinct effect sheets uploaded this level load.
    pub texture_uploads: usize,
    /// Effect sheets the shared cache already held.
    pub texture_cache_hits: usize,
    /// Draw calls one frame submits (one per distinct material).
    pub draws: usize,
    /// Vertices one frame writes.
    pub vertices: usize,
}

/// The counters one encode contributes to the frame's totals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EffectDrawTotals {
    /// Draw calls submitted.
    pub draws: usize,
    /// Vertices drawn.
    pub vertices: usize,
    /// Index elements in the submitted triangle-list draws.
    pub indices: usize,
    /// Texture bindings issued.
    pub texture_binds: usize,
}

/// The level's effect billboards on the GPU.
///
/// Buffers reserve the actual authored budget once. The index buffer remains
/// fixed; material ranges are rebuilt in reserved scratch to reflect enabled
/// steam and visible snow. Every nonempty frame is one vertex-buffer write.
pub struct WgpuEffects {
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    /// CPU scratch, reserved to the level budget once. Never grows per frame.
    vertices: Vec<EffectVertex>,
    /// Material-contiguous ranges, aligned with the scene's draw groups.
    groups: Vec<EffectsGroupGpu>,
    /// One uploaded sheet per distinct effect material.
    textures: Vec<Arc<GpuTexture>>,
    /// Indices the last sync made drawable.
    index_count: u32,
    /// Vertices the last sync wrote.
    vertex_count: u32,
    stats: EffectGpuStats,
    weather_trace: Option<std::fs::File>,
}

impl WgpuEffects {
    /// Uploads the scene's sheets and sizes its buffers to the level budget.
    ///
    /// The index pattern is the fixed per-particle quad pattern
    /// (`0 1 2 0 2 3` offset by four per particle); the vertex buffer is filled
    /// per frame by [`Self::sync`]. Both buffers reserve every authored particle,
    /// including disabled steam, so no frame can overrun them.
    #[must_use]
    pub fn upload(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        cache: &mut TextureCache,
        scene: &EffectScene,
        level: TextureQuality,
    ) -> Self {
        let mut stats = EffectGpuStats {
            emitters: scene
                .emitters()
                .len()
                .saturating_add(usize::from(scene.snow().is_some())),
            particles: scene.buffer_particles(),
            ..EffectGpuStats::default()
        };
        let mut textures: Vec<Arc<GpuTexture>> = Vec::with_capacity(scene.textures().len());
        for material in scene.textures() {
            let (outcome, texture) = cache.get_or_upload(
                device,
                queue,
                &material.texture,
                TextureSemantic::BaseColorDisplay,
                level,
            );
            match outcome {
                CacheOutcome::Uploaded => {
                    stats.texture_uploads = stats.texture_uploads.saturating_add(1);
                }
                CacheOutcome::Reused => {
                    stats.texture_cache_hits = stats.texture_cache_hits.saturating_add(1);
                }
            }
            textures.push(texture);
        }

        let vertex_bytes = u64::try_from(
            scene
                .buffer_particles()
                .saturating_mul(VERTS_PER_PARTICLE)
                .min(MAX_EFFECT_VERTICES_PER_LEVEL.saturating_add(
                    crate::engine::weather::MAX_SNOW_PARTICLES.saturating_mul(VERTS_PER_PARTICLE),
                )),
        )
        .unwrap_or(u64::MAX)
        .saturating_mul(EFFECT_VERTEX_STRIDE)
        .max(4);
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-effects-vertices"),
            size: vertex_bytes,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let indices = effect_quad_indices(scene.buffer_particles());
        let index_bytes = u64::try_from(
            scene
                .buffer_particles()
                .saturating_mul(INDICES_PER_PARTICLE)
                .min(MAX_EFFECT_INDICES_PER_LEVEL.saturating_add(
                    crate::engine::weather::MAX_SNOW_PARTICLES.saturating_mul(INDICES_PER_PARTICLE),
                )),
        )
        .unwrap_or(u64::MAX)
        .saturating_mul(u64::try_from(std::mem::size_of::<u16>()).unwrap_or(u64::MAX))
        .max(4);
        let index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-effects-indices"),
            size: index_bytes,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !indices.is_empty() {
            queue.write_buffer(&index_buffer, 0, bytemuck::cast_slice(&indices));
        }

        let mut groups: Vec<EffectsGroupGpu> =
            Vec::with_capacity(scene.draw_groups().len().saturating_add(1));
        let mut first_index = 0_u32;
        for group in scene.draw_groups() {
            let index_count = u32::try_from(group.index_count()).unwrap_or(u32::MAX);
            let vertex_count = u32::try_from(group.vertex_count()).unwrap_or(u32::MAX);
            groups.push(EffectsGroupGpu {
                texture: group.texture,
                first_index,
                index_count,
                vertex_count,
                globe: false,
            });
            first_index = first_index.saturating_add(index_count);
        }

        Self {
            vertex_buffer,
            index_buffer,
            vertices: Vec::with_capacity(
                scene.buffer_particles().saturating_mul(VERTS_PER_PARTICLE),
            ),
            groups,
            textures,
            index_count: first_index,
            vertex_count: 0,
            stats,
            weather_trace: weather_trace(scene.snow().is_some()),
        }
    }

    /// Rewrites every billboard vertex for the scene's current clock and the
    /// camera, writing only the used range of the pre-sized vertex buffer.
    ///
    /// The caller runs this before encoding the frame; a still clock and a
    /// still camera still rewrite identical bytes, which is cheaper than the
    /// bookkeeping to prove otherwise for a bounded particle set.
    pub fn sync(
        &mut self,
        queue: &wgpu::Queue,
        scene: &EffectScene,
        camera_position: [f32; 3],
        projection: glam::Mat4,
        frustum: &crate::engine::spatial::Frustum,
        quality: QualityLevel,
    ) {
        let started = self
            .weather_trace
            .as_ref()
            .map(|_| std::time::Instant::now());
        let capacity = self.vertices.capacity();
        let group_capacity = self.groups.capacity();
        let steam_particles = scene.build_billboards(camera_position, &mut self.vertices);
        self.groups.clear();
        let mut first_index = 0_u32;
        for group in scene.draw_groups() {
            let index_count = u32::try_from(group.index_count()).unwrap_or(u32::MAX);
            self.groups.push(EffectsGroupGpu {
                texture: group.texture,
                first_index,
                index_count,
                vertex_count: u32::try_from(group.vertex_count()).unwrap_or(u32::MAX),
                globe: false,
            });
            first_index = first_index.saturating_add(index_count);
        }
        let globe = scene.append_globe_billboards(camera_position, &mut self.vertices);
        let globe_count = globe.map_or(0, |(texture, count)| {
            let index_count =
                u32::try_from(count.saturating_mul(INDICES_PER_PARTICLE)).unwrap_or(u32::MAX);
            self.groups.push(EffectsGroupGpu {
                texture,
                first_index,
                index_count,
                vertex_count: u32::try_from(count.saturating_mul(VERTS_PER_PARTICLE))
                    .unwrap_or(u32::MAX),
                globe: true,
            });
            first_index = first_index.saturating_add(index_count);
            count
        });
        let snow = scene.snow().map_or_else(
            crate::engine::render::common::snow::SnowStats::default,
            |weather| {
                let stats = weather.append(
                    scene.clock(),
                    glam::Vec3::from_array(camera_position),
                    started.map(|_| projection),
                    frustum,
                    quality,
                    &mut self.vertices,
                );
                if stats.submitted > 0 {
                    self.groups.push(EffectsGroupGpu {
                        texture: weather.texture,
                        first_index,
                        index_count: u32::try_from(
                            stats.submitted.saturating_mul(INDICES_PER_PARTICLE),
                        )
                        .unwrap_or(u32::MAX),
                        vertex_count: u32::try_from(
                            stats.submitted.saturating_mul(VERTS_PER_PARTICLE),
                        )
                        .unwrap_or(u32::MAX),
                        globe: false,
                    });
                }
                stats
            },
        );
        self.vertex_count = u32::try_from(self.vertices.len()).unwrap_or(u32::MAX);
        self.index_count = u32::try_from(
            steam_particles
                .saturating_add(globe_count)
                .saturating_add(snow.submitted)
                .saturating_mul(INDICES_PER_PARTICLE),
        )
        .unwrap_or(u32::MAX);
        if !self.vertices.is_empty() {
            queue.write_buffer(&self.vertex_buffer, 0, bytemuck::cast_slice(&self.vertices));
        }
        let capacity_growth = self
            .vertices
            .capacity()
            .saturating_sub(capacity)
            .saturating_add(self.groups.capacity().saturating_sub(group_capacity));
        self.write_weather_trace(scene, camera_position, &snow, started, capacity_growth);
    }

    fn write_weather_trace(
        &mut self,
        scene: &EffectScene,
        camera_position: [f32; 3],
        snow: &crate::engine::render::common::snow::SnowStats,
        started: Option<std::time::Instant>,
        capacity_growth: usize,
    ) {
        if let (Some(trace), Some(start)) = (self.weather_trace.as_mut(), started) {
            use std::io::Write as _;
            let (sky_mix, density, wind_x, wind_z) =
                scene.snow().map_or((0.0, 0.0, 0.0, 0.0), |weather| {
                    let [_, _, _, sky_mix] = weather.sky_storm();
                    let [_, _, _, density] = weather.storm.color_density;
                    let [wind_x, wind_z] = weather.wind();
                    (sky_mix, density, wind_x, wind_z)
                });
            let (strength, target, cycle_enabled) = scene.weather_state();
            if writeln!(
                trace,
                "{:.6},{},{},{},{},{},{},{},{:.6},{},{:.3},{},{},{},{},{},{},{},{},{},{},{},{}",
                scene.clock(),
                camera_position[0],
                camera_position[1],
                camera_position[2],
                snow.evaluated,
                snow.submitted,
                snow.sheltered,
                snow.culled,
                snow.coverage,
                capacity_growth,
                start.elapsed().as_secs_f64() * 1_000_000.0_f64,
                sky_mix,
                density,
                wind_x,
                wind_z,
                self.stats.particles,
                self.vertices.capacity(),
                self.groups.capacity(),
                self.textures.len(),
                strength,
                target,
                u8::from(cycle_enabled),
                scene.weather_control_seconds()
            )
            .is_err()
            {
                self.weather_trace = None;
            }
        }
    }

    /// Encodes the effect pass into an open colour+depth pass.
    ///
    /// One draw per distinct material; the pass decides ordering (this appends
    /// after the world and its decals), and the caller has already synced the
    /// vertices for this frame's camera.
    pub fn encode<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        pipeline: &'a EffectsPipeline,
        filtering: TextureFiltering,
        globes: bool,
    ) -> EffectDrawTotals {
        let mut totals = EffectDrawTotals::default();
        if self.index_count() == 0 || self.vertex_count() == 0 || self.textures.is_empty() {
            return totals;
        }
        pass.set_pipeline(&pipeline.pipeline);
        pass.set_bind_group(0, &pipeline.bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
        pass.set_index_buffer(self.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
        for group in self.groups.iter().filter(|group| group.globe == globes) {
            let Some(texture) = self.textures.get(group.texture) else {
                continue;
            };
            pass.set_bind_group(1, texture.bind_group(filtering), &[]);
            pass.draw_indexed(
                group.first_index..group.first_index.saturating_add(group.index_count),
                0,
                0..1,
            );
            totals.indices = totals
                .indices
                .saturating_add(usize::try_from(group.index_count).unwrap_or(usize::MAX));
            totals.draws = totals.draws.saturating_add(1);
            totals.texture_binds = totals.texture_binds.saturating_add(1);
            totals.vertices = totals
                .vertices
                .saturating_add(usize::try_from(group.vertex_count).unwrap_or(usize::MAX));
        }
        totals
    }

    /// Per-frame visible globe quads, available to native verification.
    pub(crate) fn globe_sample(&self) -> (u32, Option<[f32; 3]>) {
        self.groups.iter().find(|g| g.globe).map_or((0, None), |g| {
            let particle_offset = usize::try_from(g.first_index / 6).unwrap_or(usize::MAX);
            (
                g.vertex_count / 4,
                self.vertices
                    .get(particle_offset.saturating_mul(4))
                    .map(|v| v.position),
            )
        })
    }

    /// The upload and frame counters.
    #[must_use]
    pub const fn stats(&self) -> EffectGpuStats {
        self.stats
    }

    /// The vertices the last [`Self::sync`] wrote.
    #[must_use]
    pub const fn vertex_count(&self) -> u32 {
        self.vertex_count
    }

    /// The indices the last [`Self::sync`] made drawable.
    #[must_use]
    pub const fn index_count(&self) -> u32 {
        self.index_count
    }
}

/// One lazy fixed-size triangle buffer for dynamic surface marks and droplets.
pub struct WgpuBlood {
    buffer: wgpu::Buffer,
    texture: Arc<GpuTexture>,
    vertices: Vec<EffectVertex>,
}
impl WgpuBlood {
    pub fn new(device: &wgpu::Device, texture: Arc<GpuTexture>) -> Self {
        Self {
            buffer: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("places-blood-geometry"),
                size: u64::try_from(crate::engine::render::common::blood::MAX_VERTICES)
                    .unwrap_or(8192)
                    .saturating_mul(EFFECT_VERTEX_STRIDE),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            texture,
            vertices: Vec::with_capacity(crate::engine::render::common::blood::MAX_VERTICES),
        }
    }
    pub fn sync(
        &mut self,
        queue: &wgpu::Queue,
        scene: &crate::engine::render::common::blood::BloodScene,
        characters: &crate::engine::render::common::character::CharacterScene,
        dynamic: &crate::engine::render::common::dynamic::DynamicScene,
        eye: glam::Vec3,
    ) {
        scene.vertices(characters, dynamic, eye, &mut self.vertices);
        self.write_queue(queue);
    }
    pub fn sync_pistol(
        &mut self,
        queue: &wgpu::Queue,
        scene: &mut crate::engine::render::common::blood::BloodScene,
        characters: &crate::engine::render::common::character::CharacterScene,
        dynamic: &crate::engine::render::common::dynamic::DynamicScene,
    ) {
        scene.pistol_vertices(characters, dynamic, &mut self.vertices);
        self.write_queue(queue);
    }
    fn write_queue(&self, queue: &wgpu::Queue) {
        if !self.vertices.is_empty() {
            queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(&self.vertices));
        }
    }
    pub fn encode<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        pipeline: &'a EffectsPipeline,
        filtering: TextureFiltering,
    ) {
        if self.vertices.is_empty() {
            return;
        }
        pass.set_pipeline(&pipeline.pipeline);
        pass.set_bind_group(0, &pipeline.bind_group, &[]);
        pass.set_bind_group(1, self.texture.bind_group(filtering), &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(..));
        pass.draw(0..u32::try_from(self.vertices.len()).unwrap_or(0), 0..1);
    }
    pub const fn vertex_count(&self) -> usize {
        self.vertices.len()
    }
}

/// Optional bounded-run diagnostics. No trace file or timer in ordinary play.
fn weather_trace(enabled: bool) -> Option<std::fs::File> {
    use std::io::Write as _;
    if !enabled || std::env::var("PLACES_BENCH").as_deref() != Ok("1") {
        return None;
    }
    let path = std::env::var_os("PLACES_WEATHER_TRACE")?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
    let empty = file.metadata().ok()?.len() == 0;
    // Quality rebuilds open the replacement before dropping the old effect
    // scene. Write immediately so both handles observe one ordered CSV stream.
    let mut writer = file;
    if empty {
        writeln!(writer, "seconds,x,y,z,evaluated,submitted,sheltered,culled,quad_screen_coverage,capacity_growth,sync_us,sky_storm_mix,storm_density,wind_x,wind_z,particle_capacity,vertex_capacity,group_capacity,effect_textures,weather_strength,weather_target,weather_cycle_enabled,weather_control_seconds").ok()?;
    }
    Some(writer)
}

/// The fixed quad index pattern for `particles` billboards.
///
/// Particle `n` owns vertices `4n .. 4n + 3` and indices `0 1 2 0 2 3` offset
/// by `4n`, so one shared index buffer addresses every vertex the scene can
/// ever write. The caller draws only the scene's used prefix.
#[must_use]
fn effect_quad_indices(particles: usize) -> Vec<u16> {
    let mut indices: Vec<u16> = Vec::with_capacity(particles.saturating_mul(INDICES_PER_PARTICLE));
    for particle in 0..particles {
        let base = particle.saturating_mul(VERTS_PER_PARTICLE);
        let Some(index_base) = u16::try_from(base).ok() else {
            break;
        };
        for offset in [0_u16, 1, 2, 0, 2, 3] {
            let Some(index) = index_base.checked_add(offset) else {
                return indices;
            };
            indices.push(index);
        }
    }
    indices
}
