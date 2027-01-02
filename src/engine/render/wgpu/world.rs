//! Static geometry, indexed world passes and the shared lighting shader.
//!
//! Geometry is packed into 16-bit addressable chunks. Each draw resolves a
//! material, textures, coverage and pipeline state. Opaque and cutout passes
//! write depth. Translucent ranges and actors share a back-to-front order.
//! All evaluate current scene lighting and emission in linear HDR.
//!
//! Coordinate convention (one place, documented, tested):
//!
//! ```text
//! Places camera  ->  RenderCamera::view_projection  (glam, RH, GL clip z -1..1)
//!                ->  * CLIP_CORRECTION              (z -> 0.5 z + 0.5)
//!                ->  camera uniform (mat4x4<f32>)   (column-major, WGSL)
//!                ->  vertex shader position only
//! ```
//!
//! No other sign flips, no vertex-stage Y negation, no reversed winding: the
//! world geometry is already wound so that its front face is the side its
//! normal points to (right-hand rule over `p0 -> p1 -> p2`), which is wgpu's
//! `FrontFace::Ccw` for a right-handed projection. Architectural ranges remain
//! two-sided, including opaque panes and void shells.
//! Opaque entity primitives honor glTF sidedness when their transform path is
//! safe; reflected placements reverse the front-face convention. The shader
//! flips normals for intentional two-sided back faces.

mod bindings;
mod draw;
mod geometry;
mod pipelines;
mod textures;
mod transparency;
mod visibility;

use super::material::WorldMaterials;
use super::surface::DEPTH_FORMAT;
use super::texture::TextureFiltering;
use crate::engine::render::cpu::materials::BatchPass;
use pipelines::WorldPrograms;
use transparency::TransparentEntry;

pub use bindings::{
    BeamUniform, CAMERA_UNIFORM_SIZE, CameraUniform, ENVIRONMENT_UNIFORM_SIZE, EnvironmentUniform,
    FogRegionUniform, camera_uniform_changed, dynamic_lights_bind_group_layout,
    environment_bind_group, environment_bind_group_layout,
};
pub(super) use bindings::{
    create_dynamic_lights_binding, dynamic_lights_binding, environment_storage_layout,
};
pub(in crate::engine::render) use geometry::WorldUpload;
pub use geometry::{
    WORLD_VERTEX_STRIDE, WgpuWorldGeometry, WorldDraw, WorldVertex, world_vertex_layout,
};
pub(super) use geometry::{
    index_buffer_bytes, staged_index_buffer, upload_index_buffer, write_index_slice,
};
pub use pipelines::WORLD_SHADER_SRC;
pub(super) use pipelines::{
    CharacterBlendPreparation, PreparedCharacterBlend, culling_reflected, specialized_instances,
};
pub use textures::WorldTextures;
pub(super) use transparency::PreparedTransparency;
pub(super) use visibility::{ViewVisibility, projected_points, projected_region};
pub use visibility::{WorldFrame, clip_correction, prepare_world_frame};

/// What one frame's world submission did, for the neutral [`RenderStats`]
/// and the benchmark report.
///
/// [`RenderStats`]: crate::engine::render::RenderStats
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldDrawTotals {
    pub effect_geometry: crate::engine::render::cpu::stats::GeometryVisibility,
    /// `draw_indexed` calls issued.
    pub draw_calls: usize,
    /// Actual dynamic path submissions, including compatible instance runs.
    pub dynamic_draws: usize,
    /// Ranges that survived the frustum test.
    pub visible_batches: usize,
    /// Distinct vertices those ranges index.
    pub visible_vertices: usize,
    /// Index elements in the submitted triangle-list draws.
    pub visible_indices: usize,
    /// Texture bind-group changes applied (one per run of draws sharing a
    /// texture; zero for a world with no textures).
    pub texture_binds: usize,
    /// Material bind-group changes applied (one per run of draws sharing a
    /// resolved material state).
    pub material_binds: usize,
    /// Opaque draws submitted.
    pub opaque_draws: usize,
    /// Cut-out draws submitted.
    pub cutout_draws: usize,
    /// Translucent draws submitted.
    pub translucent_draws: usize,
    /// True when a draw whose material emits survived the cull; the bloom
    /// stages run only then, exactly like the reference's `emissive_visible`.
    pub emissive_visible: bool,
}

impl WorldDrawTotals {
    /// Count an object's indexed buffer only for an alpha class that submitted it.
    const fn record_object_vertices(&mut self, before_draws: usize, vertices: usize) {
        if self.draw_calls > before_draws {
            self.visible_vertices = self.visible_vertices.saturating_add(vertices);
        }
    }

    /// Folds another pass segment's counters in.
    ///
    /// The per-pass counters (`opaque_draws`, `cutout_draws`,
    /// `translucent_draws`) stay with the class that produced them; the
    /// splice-in paths accumulate only the totals.
    pub const fn absorb(&mut self, other: Self) {
        self.effect_geometry.absorb(other.effect_geometry);
        self.draw_calls = self.draw_calls.saturating_add(other.draw_calls);
        self.dynamic_draws = self.dynamic_draws.saturating_add(other.dynamic_draws);
        self.visible_batches = self.visible_batches.saturating_add(other.visible_batches);
        self.visible_vertices = self.visible_vertices.saturating_add(other.visible_vertices);
        self.visible_indices = self.visible_indices.saturating_add(other.visible_indices);
        self.texture_binds = self.texture_binds.saturating_add(other.texture_binds);
        self.material_binds = self.material_binds.saturating_add(other.material_binds);
        self.emissive_visible |= other.emissive_visible;
    }
}

/// The world material render pipelines and their camera + texture + material
/// bindings.
///
/// Created once per colour target format. The camera uniform buffer and bind
/// group are format-independent and persist for the renderer's lifetime; the
/// camera is written with `Queue::write_buffer` only when the matrix changed.
/// Groups 1 and 2 use the texture cache's and the renderer's shared layouts, so
/// per-texture and per-material bind groups created once at upload survive a
/// pipeline rebuild unchanged.
///
/// Three scene variants and three emissive variants:
///
/// * **opaque** — depth writes on, no blending, culling selected by the caller.
/// * **cut-out** — the same state with the `fs_cutout` fragment entry point,
///   which discards below the material's cut-off. Two-sided.
/// * **translucent** — straight-alpha blending, depth writes off, two-sided.
/// * **emission / emission-cutout** — the emissive term alone, depth writes off,
///   into the raw bloom source.
/// * **emission-blend** — straight coverage blending for transparent emission.
pub struct WorldPipeline {
    programs: std::sync::Arc<WorldPrograms>,
    pub(super) local_atlas: bool,
    bind_group: wgpu::BindGroup,
    camera_buffer: wgpu::Buffer,
    water_buffer: wgpu::Buffer,
    refraction_fallback: super::refraction::Snapshot,
    path_fallback: wgpu::TextureView,
    shadow_memo: wgpu::Buffer,
    memo_empty: wgpu::Buffer,
    path_views: [wgpu::TextureView; 3],
    refraction_binding: Option<wgpu::BindGroup>,
    refraction_views: Option<(wgpu::TextureView, wgpu::TextureView)>,
    /// The group-4 attached-light uniform, shared across this pipeline's draws.
    lights_buffer: wgpu::Buffer,
    /// The group-4 binding over `lights_buffer`.
    lights_bind_group: wgpu::BindGroup,
    lights_sampler: wgpu::Sampler,
    lighting_visibility_bound: Option<(u64, u32, u64)>,
    /// The last uploaded camera state, so a still camera writes nothing.
    uploaded: Option<CameraUniform>,
    uploaded_lights: Option<Box<BeamUniform>>,
    transparent_scratch: std::cell::RefCell<Vec<TransparentEntry>>,
    #[cfg(feature = "visual-diagnostics")]
    visual_diagnostic: super::diagnostics::VisualDiagnosticMode,
}

/// The resources and frame state one world submission needs.
///
/// Grouped so the encode entry point stays small and the caller cannot pass the
/// geometry, textures and materials of different levels by mistake.
#[derive(Clone, Copy)]
pub struct WorldEncodeInputs<'a> {
    /// Include flashlight-only silhouettes for this beam's depth view.
    pub handheld: bool,
    /// The level's uploaded geometry.
    pub geometry: &'a WgpuWorldGeometry,
    /// The level's per-draw base textures.
    pub textures: &'a WorldTextures,
    /// The level's per-draw materials.
    pub materials: &'a WorldMaterials,
    /// The frame and instance environment binding.
    pub environment: &'a wgpu::BindGroup,
    /// The level's uploaded prop batches, drawn between the static opaque and
    /// cut-out passes exactly like the reference body order.
    pub props: Option<&'a super::props::WgpuProps>,
    /// The level's live dynamic objects, drawn after the props exactly like the
    /// reference body order.
    pub dynamic: Option<&'a super::dynamic::WgpuDynamic>,
    /// The level's live characters, drawn after the dynamics.
    pub characters: Option<&'a super::character::WgpuCharacters>,
    /// The plane the current capture reflects, if any. Static batches whose
    /// material belongs to that plane are left out of the capture, exactly like
    /// the reference's `is_capture_mirror`.
    pub capture_plane: Option<usize>,
    /// The player's filtering setting.
    pub filtering: TextureFiltering,
    /// The prepared frame (matrices, frustum and eye).
    pub frame: &'a WorldFrame,
    /// Whether the CPU frustum test runs.
    pub cull: bool,
    pub(super) visibility: Option<&'a ViewVisibility>,
    /// True only for the refraction transparency pass with a read-only depth attachment.
    pub refraction: bool,
}

impl WorldPipeline {
    /// Encodes one frame's world draws into `pass`.
    ///
    /// Mirrors the OpenGL scene body: the opaque pass first, then the cut-out
    /// pass, then the translucent pass back to front. Within a pass the draw
    /// ranges keep their packed upload order; vertex/index buffers, the base
    /// texture and the material bind group are rebound only when a run of draws
    /// changes them. No reordering for batching.
    pub fn encode<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
    ) -> WorldDrawTotals {
        if self.programs.format == DEPTH_FORMAT {
            pass.set_bind_group(0, &self.bind_group, &[0]);
        }
        self.encode_all(pass, inputs)
    }

    pub(super) fn encode_shadow_face<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        cameras: &'a wgpu::BindGroup,
        offset: u32,
    ) -> WorldDrawTotals {
        pass.set_bind_group(0, cameras, &[offset]);
        self.encode_all(pass, inputs)
    }

    fn encode_all<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
    ) -> WorldDrawTotals {
        let mut totals = self.encode_opaque(pass, inputs);
        let transparent = self.encode_transparency(pass, inputs);
        totals.translucent_draws = transparent.visible_batches;
        totals.absorb(transparent);
        totals
    }

    /// Opaque/cutout phase, before the one shared refraction snapshot.
    pub fn encode_opaque<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        for pass_kind in [BatchPass::Opaque, BatchPass::Cutout] {
            let class = self.encode_class(
                pass,
                inputs,
                inputs
                    .geometry
                    .pass_indices
                    .for_pass(pass_kind)
                    .iter()
                    .copied(),
                pass_kind,
                false,
                None,
            );
            match pass_kind {
                BatchPass::Opaque => {
                    totals.opaque_draws = totals.opaque_draws.saturating_add(class.visible_batches);
                }
                BatchPass::Cutout => {
                    totals.cutout_draws = totals.cutout_draws.saturating_add(class.visible_batches);
                }
                BatchPass::Translucent => {
                    totals.translucent_draws = totals
                        .translucent_draws
                        .saturating_add(class.visible_batches);
                }
            }
            totals.draw_calls = totals.draw_calls.saturating_add(class.draw_calls);
            totals.visible_batches = totals.visible_batches.saturating_add(class.visible_batches);
            totals.visible_vertices = totals
                .visible_vertices
                .saturating_add(class.visible_vertices);
            totals.visible_indices = totals.visible_indices.saturating_add(class.visible_indices);
            totals.texture_binds = totals.texture_binds.saturating_add(class.texture_binds);
            totals.material_binds = totals.material_binds.saturating_add(class.material_binds);
            totals.emissive_visible |= class.emissive_visible;
            // The reference body order: static opaque, then props, then the
            // dynamic objects, then the characters, then the remaining static
            // classes. Model draws join their matching opaque/cutout class.
            if pass_kind != BatchPass::Translucent {
                totals.absorb(self.encode_extra_class(pass, inputs, false, pass_kind));
            }
        }
        totals
    }

    /// Independent views, including shadows, prepare and consume their own order.
    pub fn encode_transparency<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
    ) -> WorldDrawTotals {
        let prepared = self.prepare_transparency(inputs);
        self.encode_prepared_transparency(pass, &prepared, inputs.refraction)
    }

    /// Isolate emitted radiance for bloom. Fog, storm transmission and
    /// non-emitting foreground coverage still attenuate it.
    pub(super) fn encode_emissive<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        prepared: &PreparedTransparency<'a>,
    ) -> WorldDrawTotals {
        let inputs = prepared.inputs;
        let mut totals = WorldDrawTotals::default();
        for pass_kind in [BatchPass::Opaque, BatchPass::Cutout] {
            let class = self.encode_class(
                pass,
                inputs,
                inputs
                    .geometry
                    .pass_indices
                    .for_pass(pass_kind)
                    .iter()
                    .copied(),
                pass_kind,
                true,
                None,
            );
            totals.draw_calls = totals.draw_calls.saturating_add(class.draw_calls);
            totals.visible_batches = totals.visible_batches.saturating_add(class.visible_batches);
            totals.visible_vertices = totals
                .visible_vertices
                .saturating_add(class.visible_vertices);
            totals.visible_indices = totals.visible_indices.saturating_add(class.visible_indices);
            totals.texture_binds = totals.texture_binds.saturating_add(class.texture_binds);
            totals.material_binds = totals.material_binds.saturating_add(class.material_binds);
            totals.emissive_visible |= class.emissive_visible;
            if pass_kind != BatchPass::Translucent {
                totals.absorb(self.encode_extra_class(pass, inputs, true, pass_kind));
            }
        }
        // Include nonemitters that cover emission behind them.
        totals.absorb(self.encode_transparent_items(pass, inputs, prepared, true));
        totals
    }
}
