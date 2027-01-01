//! Shadow layers with guarded full-size faces or 2×2 half-size tiles.
//! Every pass uses the normal geometry, including off-camera casters.

use glam::{Mat4, Vec3};

use super::super::character::{CharacterPass, WgpuCharacters};
use super::super::gpu_timing::GpuTimer;
use super::super::world::{
    CameraUniform, WorldEncodeInputs, WorldFrame, WorldPipeline, clip_correction, projected_region,
};
use crate::engine::lighting::shadows::{
    Budget, GUARD, NEAR, Projection, SUN_DEPTH, ShadowCache, sun_frame, sun_tile,
};
use crate::engine::render::DrawableSize;
use crate::engine::render::common::character::CharacterScene;
use crate::engine::render::common::dynamic_visibility::DynamicVisibility;
use crate::engine::spatial::{Aabb, DepthRange, Frustum};

#[derive(Clone, Copy, PartialEq)]
enum PoseUse {
    World,
    Handheld,
    ReflectionOnly,
}

#[derive(Clone, Copy, PartialEq)]
struct Pose {
    actor: u64,
    revision: u64,
    transform: Mat4,
    opacity: u32,
    albedo: u64,
    usage: PoseUse,
    bounds: Aabb,
}

#[derive(Default)]
pub struct Casters {
    dynamic_revision: u64,
    poses: Vec<Pose>,
    changes: Vec<Aabb>,
    handheld_only: Vec<Aabb>,
}

impl Casters {
    pub fn changes(
        &mut self,
        dynamic: &DynamicVisibility,
        actors: &CharacterScene,
        uploaded: Option<&WgpuCharacters>,
        reflected: &mut super::probes::Motion,
    ) -> (Option<&[Aabb]>, &[Aabb]) {
        self.changes.clear();
        self.handheld_only.clear();
        let mut complete = true;
        if self.dynamic_revision != dynamic.revision() {
            if let Some(regions) = dynamic.changed_regions_since(self.dynamic_revision) {
                self.changes.extend_from_slice(regions);
            } else {
                complete = false;
            }
            self.dynamic_revision = dynamic.revision();
        }
        let poses = uploaded
            .into_iter()
            .flat_map(|gpu| gpu.posed_characters(actors))
            .filter(|(character, _)| actors.real_self_shadows() || character.shadow_only())
            .filter(|(character, _)| character.is_visible() || character.casts_flashlight_shadow())
            .map(|(character, bounds)| Pose {
                actor: character.blood_identity(),
                revision: character.animator().revision(),
                transform: character.transform(),
                opacity: character.opacity().to_bits(),
                albedo: character.albedo_revision(),
                usage: if character.casts_world_shadow() {
                    PoseUse::World
                } else if character.casts_flashlight_shadow() {
                    PoseUse::Handheld
                } else {
                    PoseUse::ReflectionOnly
                },
                bounds,
            });
        self.record_poses(poses, reflected);
        (complete.then_some(&self.changes), &self.handheld_only)
    }

    fn record_poses(
        &mut self,
        poses: impl Iterator<Item = Pose>,
        reflected: &mut super::probes::Motion,
    ) {
        let mut invalidate = |pose: Pose| match pose.usage {
            PoseUse::World => self.changes.push(pose.bounds),
            PoseUse::Handheld => self.handheld_only.push(pose.bounds),
            PoseUse::ReflectionOnly => reflected.invalidate(Some(pose.bounds)),
        };
        let mut count = 0_usize;
        for (index, pose) in poses.enumerate() {
            // The prefix already matches the next frame. Normally the
            // first remaining entry is the right one. Only a membership
            // change can move a surviving caster farther along the list.
            let found = self
                .poses
                .iter_mut()
                .enumerate()
                .skip(index)
                .find(|(_, old)| old.actor == pose.actor);
            if let Some((slot, previous)) = found {
                if *previous != pose {
                    invalidate(*previous);
                    if previous.bounds != pose.bounds || previous.usage != pose.usage {
                        invalidate(pose);
                    }
                    *previous = pose;
                }
                if slot != index {
                    self.poses.swap(index, slot);
                }
            } else {
                invalidate(pose);
                self.poses.insert(index, pose);
            }
            count = index.saturating_add(1);
        }
        for pose in self.poses.drain(count..) {
            invalidate(pose);
        }
    }
}

/// Metal can fault hundreds of MiB into a fresh array on the first draw.
/// Recycle only the largest allocations briefly while stepping through presets.
/// Entries remain charged until claimed again or released behind the queue fence.
/// Neither the old face records nor their validity are reused.
struct Spare {
    budget: Budget,
    texture: wgpu::Texture,
    released: std::time::Instant,
}

#[derive(Default)]
pub struct Spares(Vec<Spare>);

impl Spares {
    fn index(&self, budget: Budget) -> Option<usize> {
        self.0
            .iter()
            .position(|item| item.budget.edge == budget.edge && item.budget.sets == budget.sets)
    }

    pub fn bytes(&self) -> u64 {
        self.0
            .iter()
            .map(|s| s.budget.depth_bytes())
            .fold(0, u64::saturating_add)
    }

    pub fn lookup(&self, budget: Budget) -> Option<wgpu::Texture> {
        self.0
            .get(self.index(budget)?)
            .map(|item| item.texture.clone())
    }

    pub fn claim(&mut self, budget: Budget) {
        if let Some(index) = self.index(budget) {
            drop(self.0.swap_remove(index));
        }
    }

    pub fn retain(&mut self, budget: Budget, depth: &wgpu::TextureView) -> u64 {
        let bytes = budget.depth_bytes();
        if bytes < 128 * 1024 * 1024 || self.0.len() >= 2 || self.index(budget).is_some() {
            return 0;
        }
        self.0.push(Spare {
            budget,
            texture: depth.texture().clone(),
            released: std::time::Instant::now(),
        });
        bytes
    }

    pub fn expire(&mut self) {
        self.0
            .retain(|s| s.released.elapsed() < std::time::Duration::from_secs(3));
    }
}

pub fn depth(device: &wgpu::Device, edge: u32, layers: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lighting-depth"),
        size: wgpu::Extent3d {
            width: edge,
            height: edge,
            depth_or_array_layers: layers,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: super::super::surface::DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

pub fn depth_array(texture: &wgpu::Texture) -> wgpu::TextureView {
    texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Finite projection and view operations use glam vectors and matrices."
)]
fn view(projection: Projection, face: u32) -> WorldFrame {
    if let Some(spot) = projection.spot {
        return super::super::flashlight::beam_frame(spot, projection.origin);
    }
    let (lens, eye, direction, up) = projection.sun.map_or_else(
        || {
            let direction = match face {
                0 => Vec3::X,
                1 => Vec3::NEG_X,
                2 => Vec3::Y,
                3 => Vec3::NEG_Y,
                4 => Vec3::Z,
                _ => Vec3::NEG_Z,
            };
            let up = if direction.y == 0.0 { Vec3::Y } else { Vec3::Z };
            let lens = glam::camera::rh::proj::opengl::perspective(
                2.0 * GUARD.atan(),
                1.0,
                NEAR,
                projection.reach,
            );
            (lens, projection.origin, direction, up)
        },
        |incoming| {
            let (origin, right, vertical) = sun_frame(incoming, projection.origin, projection.edge);
            let ([x, y], extent) = sun_tile(face, projection.edge);
            let center = origin + right * x + vertical * y;
            let lens = glam::camera::rh::proj::opengl::orthographic(
                -extent, extent, -extent, extent, 0.0, SUN_DEPTH,
            );
            (
                lens,
                center + incoming * (SUN_DEPTH * 0.5),
                -incoming,
                vertical,
            )
        },
    );
    let matrix = lens * glam::camera::rh::view::look_at_mat4(eye, eye + direction, up);
    WorldFrame {
        view_projection: clip_correction() * matrix,
        frustum: Frustum::from_view_projection(&matrix, DepthRange::NegativeOneToOne),
        eye,
        occlusion: crate::engine::render::common::occlusion::OcclusionView::EMPTY,
        clip_plane: [0.0; 4],
    }
}

/// WebGPU load operations apply to the entire attachment. A depth-only
/// triangle clears a single dirty tile without erasing cached neighbours.
pub(super) fn tile_clear(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("lighting-shadow-tile-clear"),
        source: wgpu::ShaderSource::Wgsl(
            "@vertex fn clear(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
                let xy = vec2<f32>(f32(i&1u),f32(i>>1u))*4.0-1.0;
                return vec4<f32>(xy,1.0,1.0);
            }"
            .into(),
        ),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("lighting-shadow-tile-clear"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("clear"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: super::super::surface::DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: None,
        multiview_mask: None,
        cache: None,
    })
}

/// Use the actual padded viewport restriction when pricing a pending
/// update. Full redraws are priced directly by the scheduler.
pub(super) fn dirty_area(projection: Projection, face: u32, bounds: Aabb) -> u32 {
    let mut frame = view(projection, face);
    let size = DrawableSize::new(projection.edge, projection.edge);
    let extent = restrict_face(&mut frame, size, bounds).map_or(size, |(_, extent)| extent);
    extent.width.saturating_mul(extent.height)
}

// Keep the exact same depth projection and viewport. Only the broad-phase
// draw culling and the subrectangle cleared and written by the GPU change.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Finite world bounds and nonempty viewport rectangles use vector arithmetic."
)]
fn restrict_face(
    frame: &mut WorldFrame,
    size: DrawableSize,
    bounds: Aabb,
) -> Option<([u32; 2], DrawableSize)> {
    let low = Vec3::from_array(bounds.min);
    let high = Vec3::from_array(bounds.max);
    let margin = (low.abs().max(high.abs()) * 0.00001).max(Vec3::splat(0.001));
    let padded = Aabb {
        min: (low - margin).to_array(),
        max: (high + margin).to_array(),
    };
    let (origin, extent) = projected_region(frame.view_projection, size, padded, 2.0);
    if extent == size {
        return None;
    }
    frame.restrict_culling(size, (origin, extent));
    Some((origin, extent))
}

struct Face {
    frame: WorldFrame,
    handheld: bool,
    layer: u32,
    edge: u32,
    tile: u32,
    clear: Option<([u32; 2], DrawableSize)>,
}

// The device requests WebGPU's portable dynamic uniform alignment.
// Include padding in the upload stride and in lighting admission.
pub(super) const CAMERA_STRIDE: u32 = 256;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct CameraSlot {
    camera: CameraUniform,
    padding: [[u32; 4]; 10],
}

const _: () = assert!(
    size_of::<CameraSlot>() == 256,
    "Camera slot must match the dynamic stride"
);

pub struct Atlas {
    clear_tile: wgpu::RenderPipeline,
    views: Vec<wgpu::TextureView>,
    cameras: wgpu::Buffer,
    uniforms: Vec<CameraSlot>,
    camera_group: std::sync::OnceLock<wgpu::BindGroup>,
    #[cfg(feature = "visual-diagnostics")]
    pub(super) last_upload: u64,
    faces: Vec<Face>,
}

impl Atlas {
    pub fn new(
        device: &wgpu::Device,
        budget: Budget,
        texture: &wgpu::Texture,
        clear_tile: &wgpu::RenderPipeline,
    ) -> Self {
        let views = (0..budget.layers())
            .map(|base_array_layer| {
                texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let cameras = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lighting-shadow-cameras"),
            size: u64::from(budget.layers()).saturating_mul(u64::from(CAMERA_STRIDE)),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            clear_tile: clear_tile.clone(),
            views,
            cameras,
            uniforms: Vec::new(),
            camera_group: std::sync::OnceLock::new(),
            #[cfg(feature = "visual-diagnostics")]
            last_upload: 0,
            faces: Vec::new(),
        }
    }

    pub fn prepare(&mut self, queue: &wgpu::Queue, cache: &ShadowCache) {
        self.faces.clear();
        for update in &cache.updates {
            for face in 0..crate::engine::lighting::shadows::FACES {
                if update.mask & (1 << face) == 0 {
                    continue;
                }
                let resident = update.resident;
                let edge = resident.projection.edge;
                let size = DrawableSize::new(edge, edge);
                let compact = edge < cache.budget.edge;
                let mut frame = view(resident.projection, face);
                let region = usize::try_from(face)
                    .ok()
                    .and_then(|i| update.regions.get(i).copied().flatten());
                let clear = region
                    .and_then(|bounds| restrict_face(&mut frame, size, bounds))
                    .or_else(|| {
                        (compact && !update.replaces_layer(face)).then_some(([0, 0], size))
                    });
                self.faces.push(Face {
                    frame,
                    layer: resident
                        .layer
                        .saturating_add(if compact { face / 4 } else { face }),
                    edge,
                    tile: if compact { face % 4 } else { 0 },
                    clear,
                    handheld: resident.projection.spot.is_some(),
                });
            }
        }
        let cameras = self.faces.iter().map(|face| CameraSlot {
            camera: CameraUniform::new(face.frame.view_projection, face.frame.eye),
            padding: [[0; 4]; 10],
        });
        let uploaded = super::sync_records(
            queue,
            &self.cameras,
            0,
            &mut self.uniforms,
            cameras,
            |_, _, _| {},
        );
        #[cfg(feature = "visual-diagnostics")]
        {
            self.last_upload = uploaded;
        }
        #[cfg(not(feature = "visual-diagnostics"))]
        let _ = uploaded;
    }

    pub fn cull(&mut self, occluders: &mut crate::engine::render::common::occlusion::Occluders) {
        for face in &mut self.faces {
            face.frame.occlusion =
                occluders.shadow_view(face.frame.view_projection, face.edge, !face.handheld);
        }
    }

    pub fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        timer: &GpuTimer,
        pipeline: &WorldPipeline,
        inputs: WorldEncodeInputs<'_>,
    ) -> usize {
        if self.faces.is_empty() {
            return 0;
        }
        let start = timer.pass_checkpoint();
        let writes = timer.pass_writes("shadows");
        let mut draws = 0_usize;
        let camera_group = self
            .camera_group
            .get_or_init(|| pipeline.shadow_cameras(device, &self.cameras));
        // Probe-lit actors have no atlas draws. Check once for the
        // entire batch, retaining beam-only silhouettes for spot views.
        let casters = inputs
            .characters
            .filter(|actors| actors.has_draws(CharacterPass::Shadow));
        let mut face_index = 0_usize;
        // The scheduler emits consecutive faces of each layer in tile
        // order. Only the first tile can request an attachment clear.
        for layer in self.faces.chunk_by(|a, b| a.layer == b.layer) {
            let Some(head) = layer.first() else {
                continue;
            };
            let first = face_index == 0;
            let mut offset = u32::try_from(face_index)
                .unwrap_or_default()
                .saturating_mul(CAMERA_STRIDE);
            face_index = face_index.saturating_add(layer.len());
            let Some(target) = usize::try_from(head.layer)
                .ok()
                .and_then(|slot| self.views.get(slot))
            else {
                continue;
            };
            let last = face_index == self.faces.len();
            let timestamp_writes = writes.as_ref().filter(|_| first || last).map(|pair| {
                wgpu::RenderPassTimestampWrites {
                    query_set: pair.query_set,
                    beginning_of_pass_write_index: pair
                        .beginning_of_pass_write_index
                        .filter(|_| first),
                    end_of_pass_write_index: pair.end_of_pass_write_index.filter(|_| last),
                }
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lighting-shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: target,
                    depth_ops: Some(wgpu::Operations {
                        load: if head.tile == 0 && head.clear.is_none() {
                            wgpu::LoadOp::Clear(1.0)
                        } else {
                            wgpu::LoadOp::Load
                        },
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            for face in layer {
                let edge = u16::try_from(face.edge).unwrap_or(1);
                let x = if face.tile & 1 == 0 { 0 } else { edge };
                let y = if face.tile & 2 == 0 { 0 } else { edge };
                pass.set_viewport(x.into(), y.into(), edge.into(), edge.into(), 0.0, 1.0);
                // A partial tile may precede a full one in this same pass.
                let ([left, top], size) = face
                    .clear
                    .unwrap_or_else(|| ([0, 0], DrawableSize::new(face.edge, face.edge)));
                pass.set_scissor_rect(
                    u32::from(x).saturating_add(left),
                    u32::from(y).saturating_add(top),
                    size.width,
                    size.height,
                );
                if face.clear.is_some() {
                    pass.set_pipeline(&self.clear_tile);
                    pass.draw(0..3, 0..1);
                    draws = draws.saturating_add(1);
                }
                let totals = pipeline.encode_shadow_face(
                    &mut pass,
                    WorldEncodeInputs {
                        frame: &face.frame,
                        handheld: face.handheld,
                        characters: if face.handheld {
                            inputs.characters
                        } else {
                            casters
                        },
                        ..inputs
                    },
                    camera_group,
                    offset,
                );
                offset = offset.saturating_add(CAMERA_STRIDE);
                draws = draws.saturating_add(totals.draw_calls);
            }
        }
        timer.record_pass_draws(start, draws);
        draws
    }
}
