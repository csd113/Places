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

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, UVec2, Vec2, Vec4};
use wgpu::util::DeviceExt;

use super::character::CharacterPass;
use super::material::WorldMaterials;
use super::surface::DEPTH_FORMAT;
use super::texture::{
    CacheOutcome, GpuTexture, TextureCache, TextureFiltering, TextureKey, TextureSemantic,
    TextureUploadRequest,
};
use crate::engine::materials::{MaterialTable, ResolvedTexture, TextureOrigin};
use crate::engine::quality::TextureQuality;
use crate::engine::render::RenderCamera;
use crate::engine::render::common::materials::{
    BatchPass, MaterialRenderState, batch_pass_for, resolve_surface_material,
};
use crate::engine::render::common::mesh::{
    LevelMesh, LevelMeshRange, MaterialIndex, SurfaceKey, SurfaceKind, SurfaceShine, Vertex,
};
use crate::engine::render::common::view::DrawableSize;
use crate::engine::render::common::water::WaterSheets;
use crate::engine::render::common::{MeshChunk, MeshPacker};
use crate::engine::spatial::{Aabb, DepthRange, Frustum};

/// The assembled world shader, including lighting-owned surface optics.
pub const WORLD_SHADER_SRC: &str = concat!(
    include_str!("storm.wgsl"),
    "\n",
    include_str!("posed_visibility_layout.wgsl"),
    include_str!("../../lighting/tracing.wgsl"),
    include_str!("../../lighting/posed_traversal.wgsl"),
    include_str!("../../lighting/tracing_scene.wgsl"),
    include_str!("attached_lights.wgsl"),
    include_str!("../../lighting/attached_light_visibility.wgsl"),
    include_str!("../../lighting/flashlight_visibility.wgsl"),
    include_str!("../../lighting/flashlight_caster.wgsl"),
    include_str!("../../lighting/cabin.wgsl"),
    "\n",
    include_str!("../../lighting/entity_light.wgsl"),
    include_str!("world.wgsl"),
    include_str!("lighting/lights.wgsl"),
    include_str!("lighting/emitter.wgsl"),
    include_str!("lighting/shadow_blockers.wgsl"),
    include_str!("lighting/shadow_memo.wgsl"),
    include_str!("lighting/direct.wgsl"),
    include_str!("../../lighting/probe_grid.wgsl"),
    include_str!("lighting/indirect.wgsl"),
    include_str!("../../lighting/probe_sampling.wgsl"),
    include_str!("../../lighting/world_diffuse.wgsl"),
    include_str!("world_material.wgsl"),
    include_str!("../../lighting/world_reflection_weight.wgsl"),
    include_str!("../../lighting/reflections/sampling.wgsl"),
    include_str!("world_reflection_capture.wgsl"),
    include_str!("../../lighting/world_emission.wgsl"),
    include_str!("world_shaded.wgsl"),
    include_str!("../../lighting/world_ultraviolet.wgsl"),
    include_str!("world_fragment.wgsl"),
    include_str!("atmosphere.wgsl"),
    "\n",
    include_str!("caustics.wgsl"),
    include_str!("../../lighting/caustics.wgsl"),
    include_str!("water_surface_nodes.wgsl"),
    include_str!("refraction.wgsl"),
    include_str!("water.wgsl"),
    "\n",
    include_str!("../../lighting/water_optics.wgsl")
);

// Group declarations are validated against device limits even if an entry point
// is unused. Five-group devices must never receive the instance shader module.
pub(super) fn world_shader_source(instanced: bool) -> std::borrow::Cow<'static, str> {
    #[cfg(feature = "visual-diagnostics")]
    let mut source = super::diagnostics::world_shader_source(WORLD_SHADER_SRC);
    #[cfg(not(feature = "visual-diagnostics"))]
    let mut source: std::borrow::Cow<'static, str> = WORLD_SHADER_SRC.into();
    if instanced {
        source
            .to_mut()
            .push_str(include_str!("prop_instances.wgsl"));
    }
    source
}

/// Name of the world vertex entry point.
pub const WORLD_VERTEX_ENTRY: &str = "vs_main";
/// Name of the opaque and translucent world fragment entry point for the sRGB
/// surface (the direct path).
pub const WORLD_FRAGMENT_ENTRY: &str = "fs_main";
/// Name of the alpha-tested world fragment entry point for the sRGB surface.
pub const WORLD_CUTOUT_FRAGMENT_ENTRY: &str = "fs_cutout";
/// Name of the opaque and translucent entry point for a raw (non-sRGB) scene or
/// reflection target, which writes linear HDR values.
pub const WORLD_FRAGMENT_ENTRY_RAW: &str = "fs_main_raw";
/// Name of the alpha-tested entry point for a raw target.
pub const WORLD_CUTOUT_FRAGMENT_ENTRY_RAW: &str = "fs_cutout_raw";
/// Name of the emissive-pass opaque fragment entry point.
pub const WORLD_EMISSION_FRAGMENT_ENTRY: &str = "fs_emission";
/// Name of the emissive-pass alpha-tested fragment entry point.
pub const WORLD_EMISSION_CUTOUT_FRAGMENT_ENTRY: &str = "fs_emission_cutout";

/// Vertex attribute locations of [`WorldVertex`]. These must match the WGSL.
pub const WORLD_ATTRIB_POSITION: u32 = 0;
pub const WORLD_ATTRIB_NORMAL: u32 = 1;
pub const WORLD_ATTRIB_UV: u32 = 2;
pub const WORLD_ATTRIB_COLOR: u32 = 3;
pub const WORLD_ATTRIB_TANGENT: u32 = 4;
pub const WORLD_ATTRIB_HANDEDNESS: u32 = 5;
/// World attributes shared by opaque, translucent, skinned and shadow passes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WorldVertex {
    /// World-space position in metres.
    pub position: [f32; 3],
    /// Unit geometric surface normal (right-hand rule over the triangle).
    pub normal: [f32; 3],
    /// World-space tiling UV, one repeat per material tiling period.
    pub uv: [f32; 2],
    /// Linear RGBA material factor.
    pub color: [f32; 4],
    /// Unit UV-u tangent, orthogonalised against the normal.
    pub tangent: [f32; 3],
    /// Bitangent sign: `cross(normal, tangent) * handedness` is UV-v.
    pub handedness: f32,
    /// Static water tag: zero is dry; one is uncached water; larger exact
    /// integers add a one-based node hint. The vertex shader restores the
    /// original 0/1 coverage before interpolation, without adding mesh bytes.
    pub water_surface: f32,
}

impl From<&Vertex> for WorldVertex {
    fn from(vertex: &Vertex) -> Self {
        Self {
            position: vertex.pos,
            normal: vertex.normal,
            uv: vertex.uv,
            color: vertex.color,
            tangent: vertex.tangent,
            handedness: vertex.handedness,
            water_surface: 0.0,
        }
    }
}

impl From<Vertex> for WorldVertex {
    fn from(vertex: Vertex) -> Self {
        Self::from(&vertex)
    }
}

const WORLD_VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 7] = wgpu::vertex_attr_array![
    WORLD_ATTRIB_POSITION => Float32x3,
    WORLD_ATTRIB_NORMAL => Float32x3,
    WORLD_ATTRIB_UV => Float32x2,
    WORLD_ATTRIB_COLOR => Float32x4,
    WORLD_ATTRIB_TANGENT => Float32x3,
    WORLD_ATTRIB_HANDEDNESS => Float32,
    10 => Float32,
];

/// Bytes between consecutive world vertices.
pub const WORLD_VERTEX_STRIDE: u64 = super::buffer_element_bytes::<WorldVertex>();

/// The explicit world vertex buffer layout.
///
/// One interleaved buffer: position, normal, UV, in that byte order and
/// 4-byte-granular offsets (12, 24, 32), which every native backend accepts.
#[must_use]
pub const fn world_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: WORLD_VERTEX_STRIDE,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &WORLD_VERTEX_ATTRIBUTES,
    }
}

/// The one clip-space conversion from the Places/OpenGL convention to wgpu.
///
/// Places builds its view-projection with `glam::camera::rh::proj::opengl::perspective`, so a
/// view-space point maps to OpenGL clip space with `z_ndc` in `[-1, 1]`
/// (near `-1`, far `+1`). The desktop backends rasterise
/// `z` in `[0, 1]` (near `0`, far `1`), so this matrix maps
/// `z' = 0.5 z + 0.5`, `w' = w`, leaving `x` and `y` untouched:
///
/// * the depth range is converted without changing the near/far planes;
/// * the Y axis is *not* negated. WebGPU NDC has +Y up and its framebuffer
///   Y-flip is the viewport transform's job, exactly like OpenGL's; negating Y
///   here would mirror the world;
/// * winding is *not* reversed. WebGPU classifies a triangle's orientation in
///   framebuffer coordinates with the same handedness result OpenGL's
///   `glFrontFace(GL_CCW)` gives for a right-handed projection.
///
/// This is the only OpenGL -> wgpu correction in the world path.
#[must_use]
pub const fn clip_correction() -> Mat4 {
    Mat4::from_cols(
        Vec4::new(1.0, 0.0, 0.0, 0.0),
        Vec4::new(0.0, 1.0, 0.0, 0.0),
        Vec4::new(0.0, 0.0, 0.5, 0.0),
        Vec4::new(0.0, 0.0, 0.5, 1.0),
    )
}

/// Project conservative world bounds to a padded, clamped rectangle.
/// Use the whole attachment when any corner crosses the eye plane.
pub(super) fn projected_region(
    matrix: Mat4,
    size: DrawableSize,
    bounds: Aabb,
    padding: f32,
) -> ([u32; 2], DrawableSize) {
    let corners = [bounds.min[0], bounds.max[0]]
        .into_iter()
        .flat_map(move |x| {
            [bounds.min[1], bounds.max[1]]
                .into_iter()
                .flat_map(move |y| [bounds.min[2], bounds.max[2]].map(|z| glam::Vec3::new(x, y, z)))
        });
    projected_points(matrix, size, corners, padding)
}

pub(super) fn projected_points(
    matrix: Mat4,
    size: DrawableSize,
    points: impl IntoIterator<Item = glam::Vec3>,
    padding: f32,
) -> ([u32; 2], DrawableSize) {
    let full = ([0, 0], size);
    let mut minimum = [1.0_f32; 2];
    let mut maximum = [0.0_f32; 2];
    for point in points {
        let clip = matrix.mul_vec4(point.extend(1.0));
        if !clip.is_finite() || clip.w <= 0.0001 {
            return full;
        }
        let uv = [
            (clip.x / clip.w).mul_add(0.5, 0.5),
            (clip.y / clip.w).mul_add(-0.5, 0.5),
        ];
        for ((low, high), value) in minimum.iter_mut().zip(&mut maximum).zip(uv) {
            *low = low.min(value);
            *high = high.max(value);
        }
    }
    // GPU texture dimensions fit exact f32 integers. Conversion back is
    // bounded to the image before the external numeric conversion.
    let dimensions = glam::UVec2::new(size.width, size.height).as_vec2();
    let low = glam::Vec2::new(
        minimum[0].mul_add(dimensions.x, -padding),
        minimum[1].mul_add(dimensions.y, -padding),
    )
    .floor()
    .clamp(glam::Vec2::ZERO, dimensions)
    .as_uvec2();
    let high = glam::Vec2::new(
        maximum[0].mul_add(dimensions.x, padding),
        maximum[1].mul_add(dimensions.y, padding),
    )
    .ceil()
    .clamp(glam::Vec2::ZERO, dimensions)
    .as_uvec2();
    let extent = DrawableSize::new(high.x.saturating_sub(low.x), high.y.saturating_sub(low.y));
    if extent.is_empty() {
        full
    } else {
        ([low.x, low.y], extent)
    }
}

/// One frame's world-space matrices, in the spaces the GPU path consumes.
#[derive(Clone, Copy, Debug)]
pub struct WorldFrame {
    /// View-projection in wgpu clip space (`z` in `[0, 1]`).
    pub view_projection: Mat4,
    /// Frustum extracted with the Places depth convention. The near/far planes
    /// are view-space distances, so the clip-space conversion does not affect
    /// what it culls.
    pub frustum: Frustum,
    /// Eye position in world metres, for the translucent pass's back-to-front
    /// sort (the reference sorts by squared distance from the body camera).
    pub eye: glam::Vec3,
    pub occlusion: crate::engine::render::common::occlusion::OcclusionView,
    pub clip_plane: [f32; 4],
}

/// Reject only boxes wholly outside the shader's retained half-space. The
/// support point is exact for an AABB; rounding/touching/crossing stays visible.
fn retained_by_clip_plane(bounds: &Aabb, coefficients: [f32; 4]) -> bool {
    let plane = Vec4::from_array(coefficients);
    if !plane.is_finite() || bounds.is_empty() {
        return true;
    }
    let normal = plane.truncate();
    let minimum = glam::Vec3::from_array(bounds.min);
    let maximum = glam::Vec3::from_array(bounds.max);
    let support = glam::Vec3::select(normal.cmpge(glam::Vec3::ZERO), maximum, minimum);
    let magnitude = normal.abs().dot(minimum.abs().max(maximum.abs())) + plane.w.abs();
    let margin = magnitude.mul_add(8.0 * f32::EPSILON, 1.0e-4 * normal.length());
    let distance = plane.dot(support.extend(1.0));
    !distance.is_finite() || distance >= -margin
}

impl WorldFrame {
    /// Cull to a scissored region of an existing wgpu projection. Keep the
    /// original matrix for rasterization, occlusion, clustering and sampling.
    /// The two extra pixels per side guard against rounding at the boundary.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "The scissor is inside a nonempty target, with two pixels of guard per edge."
    )]
    pub(super) fn restrict_culling(
        &mut self,
        size: DrawableSize,
        (origin, extent): super::refraction::CopyRegion,
    ) {
        if extent == size || size.is_empty() {
            return;
        }
        let dims = UVec2::new(size.width, size.height).as_vec2();
        let pixels = UVec2::new(extent.width, extent.height).as_vec2();
        let center = (UVec2::from_array(origin).as_vec2() * 2.0 + pixels) / dims - Vec2::ONE;
        let scale = dims / (pixels + Vec2::splat(4.0));
        let shift = Vec2::new(-center.x, center.y) * scale;
        let mut crop = Mat4::from_scale(scale.extend(1.0));
        crop.w_axis = shift.extend(0.0).extend(1.0);
        self.frustum =
            Frustum::from_view_projection(&(crop * self.view_projection), DepthRange::ZeroToOne);
    }

    pub(super) fn occlusion_enabled() -> bool {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| {
            std::env::var("PLACES_BENCH").as_deref() != Ok("1")
                || std::env::var("PLACES_BENCH_OCCLUSION").as_deref() != Ok("off")
        })
    }

    pub fn with_occlusion(self, world: Option<&WgpuWorldGeometry>, enabled: bool) -> Self {
        self.with_clipped_occlusion(world, enabled, [0.0; 4])
    }

    /// A clipped capture may use only wholly retained opaque occluders.
    pub fn with_clipped_occlusion(
        mut self,
        world: Option<&WgpuWorldGeometry>,
        enabled: bool,
        clip_plane: [f32; 4],
    ) -> Self {
        self.clip_plane = clip_plane;
        if enabled
            && Self::occlusion_enabled()
            && let Some(geometry) = world
        {
            self.occlusion = if clip_plane.map(f32::to_bits) == [0; 4] {
                geometry.occluders.view(self.eye, self.view_projection)
            } else {
                geometry.occluders.clipped_view(
                    self.eye,
                    self.view_projection,
                    glam::Vec4::from_array(clip_plane),
                )
            };
        }
        self
    }

    pub fn visible(&self, bounds: &Aabb) -> bool {
        retained_by_clip_plane(bounds, self.clip_plane)
            && self.frustum.intersects_aabb(bounds)
            && !self.occlusion.hides(bounds)
    }
}

/// Prepares the frame's matrices from the shared Places camera.
///
/// The camera and the aspect handling are renderer-neutral
/// ([`RenderCamera::view_projection`]); this function adds only the clip-space
/// correction.
#[must_use]
pub fn prepare_world_frame(camera: RenderCamera, render_size: DrawableSize) -> WorldFrame {
    let (view_projection, frustum) = camera.view_projection(render_size);
    // `glam` matrix products are per-element `f32` arithmetic with no overflow
    // or panic path.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "`glam` matrix products are per-element `f32` arithmetic with no integer overflow or panic path."
    )]
    let corrected = clip_correction() * view_projection;
    WorldFrame {
        view_projection: corrected,
        frustum,
        eye: camera.position,
        occlusion: crate::engine::render::common::occlusion::OcclusionView::EMPTY,
        clip_plane: [0.0; 4],
    }
}

/// The frame camera uniform: the corrected view-projection and the eye.
///
/// WGSL layout
///
/// ```text
/// offset  0  view_projection  mat4x4<f32>  64 bytes
/// offset 64  position         vec3<f32>    12 bytes
/// offset 76  view_mode f32
/// ------------------------------------------------ 80 bytes, align 16
/// ```
///
/// The eye position completes the reference's sheen term: it computes its view
/// vector from `u_camera_pos - v_world_pos`, and the world fragment stage needs
/// the same world-space camera point. `align(16)` makes the Rust layout
/// the WGSL uniform layout explicitly instead of relying on the default
/// alignment of an `[[f32; 4]; 4]` array.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct CameraUniform {
    /// Column-major view-projection, as WGSL's `mat4x4<f32>` expects.
    pub view_projection: [[f32; 4]; 4],
    /// World-space eye position, the reference's `u_camera_pos`.
    pub position: [f32; 3],
    /// Negative for neutral editor inspection, zero for normal play.
    pub view_mode: f32,
    /// World half-space retained by a planar capture; zero disables clipping.
    pub clip_plane: [f32; 4],
}

impl CameraUniform {
    /// The uniform value for one prepared frame: matrix and eye.
    #[must_use]
    pub const fn new(matrix: Mat4, eye: glam::Vec3) -> Self {
        Self {
            view_projection: matrix.to_cols_array_2d(),
            position: [eye.x, eye.y, eye.z],
            view_mode: 0.0,
            clip_plane: [0.0; 4],
        }
    }

    /// Retains the supplied world half-space without changing projection/depth.
    #[must_use]
    pub const fn with_clip_plane(mut self, plane: [f32; 4]) -> Self {
        self.clip_plane = plane;
        self
    }

    /// Apply the neutral authoring view to the editor camera only.
    #[must_use]
    pub const fn with_inspection(mut self, inspect: bool) -> Self {
        self.view_mode = if inspect { -1.0 } else { 0.0 };
        self
    }

    /// Positive selectors are reserved for development diagnostics.
    #[cfg(feature = "visual-diagnostics")]
    #[must_use]
    fn with_visual_diagnostic(mut self, mode: super::diagnostics::VisualDiagnosticMode) -> Self {
        if mode.code() != 0 {
            self.view_mode = f32::from(mode.code());
        }
        self
    }
}

/// Bytes one camera uniform occupies.
pub const CAMERA_UNIFORM_SIZE: u64 = super::buffer_element_bytes::<CameraUniform>();

/// True when the two uniforms carry the same bits for every field the shader
/// reads.
///
/// Bit comparison rather than `==` keeps the predicate exact (a one-ULP camera
/// change still updates the buffer), including switches with a stationary eye.
fn camera_uniform_same_bits(left: &CameraUniform, right: &CameraUniform) -> bool {
    let bits = |matrix: [[f32; 4]; 4]| matrix.map(|column| column.map(f32::to_bits));
    bits(left.view_projection) == bits(right.view_projection)
        && left.position.map(f32::to_bits) == right.position.map(f32::to_bits)
        && left.clip_plane.map(f32::to_bits) == right.clip_plane.map(f32::to_bits)
        && left.view_mode.to_bits() == right.view_mode.to_bits()
}

/// True when `next` must be written over `previous`.
///
/// A still camera and unchanged presentation mode need no buffer write.
#[must_use]
pub fn camera_uniform_changed(previous: Option<CameraUniform>, next: CameraUniform) -> bool {
    previous.is_none_or(|previous_uniform| !camera_uniform_same_bits(&previous_uniform, &next))
}

/// One regional fog volume, as the fragment shader reads it: 64 bytes.
///
/// In WGSL, `min_falloff` is the box minimum corner and
/// the horizontal soft edge in metres (`.w`); `max_top` the box maximum corner
/// and the world Y the layer fades to zero at (`.w`); `color_density` the
/// colour the layer mixes towards and its density per metre (`.a`);
/// `ground_pad.x` the world Y the full-density ground layer starts at. The
/// padding lanes are never read.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct FogRegionUniform {
    /// `xyz` the box minimum corner, `w` the horizontal falloff in metres.
    pub min_falloff: [f32; 4],
    /// `xyz` the box maximum corner, `w` the fade-to-zero world Y.
    pub max_top: [f32; 4],
    /// `rgb` the mix-to colour, `a` the density per metre.
    pub color_density: [f32; 4],
    /// `x` the ground layer base; `yzw` never read.
    pub ground_pad: [f32; 4],
}

impl FogRegionUniform {
    /// The all-zero value an unused slot carries.
    pub const ZERO: Self = Self {
        min_falloff: [0.0; 4],
        max_top: [0.0; 4],
        color_density: [0.0; 4],
        ground_pad: [0.0; 4],
    };

    /// Packs one resolved region.
    #[must_use]
    pub const fn new(region: &crate::engine::render::common::atmosphere::FogRegion) -> Self {
        Self {
            min_falloff: [
                region.min[0],
                region.min[1],
                region.min[2],
                region.falloff_m,
            ],
            max_top: [region.max[0], region.max[1], region.max[2], region.top_y],
            color_density: [
                region.color[0],
                region.color[1],
                region.color[2],
                region.density,
            ],
            ground_pad: [region.ground_y, 0.0, 0.0, 0.0],
        }
    }
}

/// Group 3, binding 0, mirrored by `Environment` in world.wgsl.
/// Transforms and actor offsets vary per draw. Direct and indirect lighting
/// are shared by all surfaces through the live scene buffers.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct EnvironmentUniform {
    // Keep all receiver fields in one aligned prefix in both Rust and
    // world.wgsl. The atmosphere starts at fog_color.
    /// The reference's `u_model`: the object transform. The identity for the
    /// static world and for props (whose vertices are already in world space);
    /// the moving transform for a dynamic object.
    pub model: [[f32; 4]; 4],
    /// Padded columns of the inverse-transpose model matrix.
    pub normal_model: [[f32; 4]; 3],
    /// Current actor's visibility root, or zero for non-actors.
    pub posed_root: f32,
    /// One-based offset into current posed vertex accessibility.
    pub posed_ambient_base: f32,
    /// Per-instance opacity multiplier, `0..=1`. `1.0` for the static world and
    /// for every draw without a fade; a character instance installs its
    /// clamped fade opacity here, which the shader multiplies into the fragment
    /// alpha. Straight-alpha scene and bloom blending apply that coverage once.
    pub opacity: f32,
    /// Rigid instances can change scale without rebuilding the material.
    pub local_probes: u32,
    /// The reference's `u_fog_color`.
    pub fog_color: [f32; 3],
    /// The reference's `u_fog_density`.
    pub fog_density: f32,
    /// The reference's `u_fog_reference_y`.
    pub fog_reference_y: f32,
    /// The reference's `u_fog_height_gain`.
    pub fog_height_gain: f32,
    /// Number of valid entries in [`Self::fog_regions`], `0..=MAX_FOG_REGIONS`.
    /// The quality preset decides how many authored regions are uploaded; the
    /// shader loop is bounded by this word, so a preset change is a uniform
    /// write with no rebuild.
    pub fog_region_count: u32,
    /// One-based index into the frame's entity lobes. Zero selects world lighting.
    pub entity_slot: u32,
    /// The reference's `u_planar_matrix`: the mirrored view-projection, or the
    /// identity when no plane is active.
    pub planar_matrix: [[f32; 4]; 4],
    /// The reference's `u_planar_plane`: `xyz` the unit normal, `w` the offset.
    /// `[0, 0, 1, 0]` when no plane is active.
    pub planar_plane: [f32; 4],
    /// The level's regional fog volumes, the live ones first in authoring
    /// order. Every unused slot is [`FogRegionUniform::ZERO`], so a shader that
    /// read past `fog_region_count` would add no fog.
    pub fog_regions: [FogRegionUniform; crate::engine::level::MAX_FOG_REGIONS],
    pub storm: crate::engine::render::common::storm::StormUniform,
}

impl EnvironmentUniform {
    #[must_use]
    pub const fn new(fog: crate::engine::render::common::atmosphere::FogState) -> Self {
        Self {
            fog_color: fog.color,
            fog_density: fog.density,
            fog_reference_y: fog.reference_y,
            fog_height_gain: fog.height_gain,
            posed_root: 0.0,
            posed_ambient_base: 0.0,
            planar_matrix: Mat4::IDENTITY.to_cols_array_2d(),
            planar_plane: [0.0, 0.0, 1.0, 0.0],
            model: Mat4::IDENTITY.to_cols_array_2d(),
            normal_model: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            opacity: 1.0,
            fog_region_count: 0,
            local_probes: 0,
            entity_slot: 0,
            fog_regions: [FogRegionUniform::ZERO; crate::engine::level::MAX_FOG_REGIONS],
            storm: crate::engine::render::common::storm::StormUniform {
                color_density: [0.0; 4],
                count: [0; 4],
                shelters: [crate::engine::render::common::storm::StormShelter {
                    min: [0.0; 4],
                    max: [0.0; 4],
                    roof: [0.0; 4],
                }; crate::engine::weather::MAX_STORM_SHELTERS],
            },
        }
    }

    /// Selects this receiving character's current opaque posed geometry.
    #[must_use]
    pub const fn with_posed_visibility_root(mut self, root: f32) -> Self {
        // Zero disables it; a negative root records unavailable geometry.
        self.posed_root = root;
        self
    }

    /// Vertex accessibility base plus one; zero preserves the fragment fallback.
    #[must_use]
    pub const fn with_posed_ambient_base(mut self, base: f32) -> Self {
        self.posed_ambient_base = base;
        self
    }

    /// The same environment with the level's regional fog installed.
    ///
    /// `regions` is the resolved authoring-order list and `cap` the quality
    /// preset's upload budget; only the first `min(len, cap)` entries reach the
    /// shader, the count word bounds the fragment loop, and every further slot
    /// is cleared. A level with no regions leaves the word at zero and the
    /// whole array zeroed, which is the historical environment bit for bit.
    #[must_use]
    pub fn with_fog_regions(
        mut self,
        regions: &[crate::engine::render::common::atmosphere::FogRegion],
        cap: usize,
    ) -> Self {
        self.fog_regions = [FogRegionUniform::ZERO; crate::engine::level::MAX_FOG_REGIONS];
        let count = regions
            .len()
            .min(cap)
            .min(crate::engine::level::MAX_FOG_REGIONS);
        self.fog_region_count = u32::try_from(count).unwrap_or(u32::MAX);
        for (slot, region) in self.fog_regions.iter_mut().zip(regions.iter().take(count)) {
            *slot = FogRegionUniform::new(region);
        }
        self
    }

    /// The same environment with one frame's active planar mirror installed.
    #[must_use]
    pub const fn with_planar(mut self, matrix: Mat4, plane: [f32; 4]) -> Self {
        self.planar_matrix = matrix.to_cols_array_2d();
        self.planar_plane = plane;
        self
    }

    /// The same environment with an object transform installed (dynamic path).
    #[must_use]
    pub fn with_model(mut self, model: Mat4) -> Self {
        self.set_model(model);
        self
    }

    pub(super) fn set_model(&mut self, model: Mat4) {
        self.model = model.to_cols_array_2d();
        let inverse = crate::engine::render::common::normal::inverse_transpose(model)
            .unwrap_or(Mat4::IDENTITY);
        let columns = inverse.to_cols_array_2d();
        let [x, y, z, _translation] = columns;
        self.normal_model = [x, y, z];
    }

    /// The same environment with a per-instance opacity multiplier installed
    /// (the character path's fade).
    ///
    /// The value is clamped to `0..=1`; a non-finite value is treated as fully
    /// opaque so a malformed fade can never blank a draw or poison the uniform.
    /// `1.0` — the static world's value — leaves every shader term unchanged.
    #[must_use]
    pub const fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = Self::clamp_opacity(opacity);
        self
    }

    pub(super) const fn clamp_opacity(opacity: f32) -> f32 {
        if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        }
    }
}

/// Bytes one environment uniform occupies.
pub const ENVIRONMENT_UNIFORM_SIZE: u64 = super::buffer_element_bytes::<EnvironmentUniform>();

/// Projection of the local beam's dedicated depth map. Both beams' actual
/// radiometry and membership live in the common source buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct BeamUniform {
    pub view_projection: [[f32; 4]; 4],
    pub position_range: [f32; 4],
}

impl BeamUniform {
    pub fn new(
        beam: Option<crate::engine::render::common::Flashlight>,
        depth: Option<&super::flashlight::FlashlightShadow>,
    ) -> Self {
        let Some((light, shadow)) = beam.zip(depth) else {
            return Self::zeroed();
        };
        Self {
            view_projection: shadow.frame.view_projection.to_cols_array_2d(),
            position_range: light.position.extend(light.range).to_array(),
        }
    }
}

/// Bytes one dynamic-lights uniform occupies.
pub const BEAM_UNIFORM_SIZE: u64 = super::buffer_element_bytes::<BeamUniform>();

fn world_camera_bind_group_layout(device: &wgpu::Device, shadow: bool) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-wgpu-world-camera-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                // The fragment stage reads `camera.position` for the sheen's
                // view vector, so the uniform is visible to both stages.
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: shadow,
                    min_binding_size: wgpu::BufferSize::new(CAMERA_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(super::buffer_element_bytes::<
                        super::water::Uniform,
                    >()),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 5,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(
                        super::lighting::receiver_history::RECORD_BYTES,
                    ),
                },
                count: None,
            },
        ],
    })
}

/// The group-4 bind group layout: the frame's attached-light uniform.
///
/// Created once per world pipeline rebuild and shared by every pipeline that
/// samples the world shader; the bind group below is rebuilt with it because a
/// buffer binding is tied to one device buffer.
#[must_use]
const fn readonly_storage_entry(
    binding: u32,
    visibility: wgpu::ShaderStages,
    size: u64,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: wgpu::BufferSize::new(size),
        },
        count: None,
    }
}

pub fn dynamic_lights_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-wgpu-world-lights-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(BEAM_UNIFORM_SIZE),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                count: None,
            },
            readonly_storage_entry(3, wgpu::ShaderStages::FRAGMENT, 16),
            readonly_storage_entry(4, wgpu::ShaderStages::FRAGMENT, 16),
            readonly_storage_entry(5, wgpu::ShaderStages::FRAGMENT, 48),
            readonly_storage_entry(6, wgpu::ShaderStages::FRAGMENT, 48),
            readonly_storage_entry(8, wgpu::ShaderStages::FRAGMENT, 96),
            readonly_storage_entry(9, wgpu::ShaderStages::FRAGMENT, 16),
            readonly_storage_entry(7, wgpu::ShaderStages::VERTEX, 16),
            readonly_storage_entry(
                16,
                wgpu::ShaderStages::VERTEX,
                super::lighting::entities::LIGHT_BYTES,
            ),
            readonly_storage_entry(10, wgpu::ShaderStages::FRAGMENT, super::lighting::MIN_BYTES),
            readonly_storage_entry(11, wgpu::ShaderStages::FRAGMENT, 4),
            wgpu::BindGroupLayoutEntry {
                binding: 13,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 14,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(super::lighting::VIEW_BYTES),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 15,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 12,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2Array,
                    multisampled: false,
                },
                count: None,
            },
        ],
    })
}

/// The group-3 layout exposes transforms, fog, reflection images and lighting resources.
///
/// Created once per renderer and shared by every world pipeline rebuild, so a
/// changed surface format never invalidates an environment binding.
#[must_use]
pub fn environment_bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    environment_layout_with_buffer(device, wgpu::BufferBindingType::Uniform)
}

pub(super) fn environment_storage_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    environment_layout_with_buffer(device, wgpu::BufferBindingType::Storage { read_only: true })
}

fn environment_layout_with_buffer(
    device: &wgpu::Device,
    buffer_kind: wgpu::BufferBindingType,
) -> wgpu::BindGroupLayout {
    let texture =
        |binding: u32, dimension: wgpu::TextureViewDimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: dimension,
                multisampled: false,
            },
            count: None,
        };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-wgpu-environment-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                // The vertex stage reads `model`; the fragment stage reads the
                // light switch, scale, fog and planar mirror.
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: buffer_kind,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(ENVIRONMENT_UNIFORM_SIZE),
                },
                count: None,
            },
            texture(1, wgpu::TextureViewDimension::Cube),
            texture(4, wgpu::TextureViewDimension::Cube),
            texture(5, wgpu::TextureViewDimension::D2),
            wgpu::BindGroupLayoutEntry {
                binding: 7,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(super::caustics::MIN_BUFFER_BYTES),
                },
                count: None,
            },
            texture(8, wgpu::TextureViewDimension::D2),
            wgpu::BindGroupLayoutEntry {
                binding: 9,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 6,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

/// Builds one group-3 bind group from the environment's textures and uniform.
///
/// The live view has both local cubes. Capture passes use fallback images.
#[must_use]
#[expect(
    clippy::too_many_arguments,
    reason = "one group-3 binding assembler; every view is a distinct slot"
)] // one group-3 binding assembler; every view is a distinct slot
pub fn environment_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniform: &wgpu::Buffer,
    [probe, other]: [&wgpu::TextureView; 2],
    planar: &wgpu::TextureView,
    reflection_sampler: &wgpu::Sampler,
    caustics: &super::caustics::Caustics,
    caustics_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("places-wgpu-environment"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(other),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(probe),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(planar),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Sampler(reflection_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: caustics.buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: wgpu::BindingResource::TextureView(caustics.texture.view()),
            },
            wgpu::BindGroupEntry {
                binding: 9,
                resource: wgpu::BindingResource::Sampler(caustics_sampler),
            },
        ],
    })
}

/// True when a renderer-neutral range belongs to the wgpu static world draw set.
///
/// The rule is the reference static world's own draw set: the architectural
/// families (floors, ceilings and walls, including every piece the neutral
/// builder emits under those kinds — ramps, stairs, half walls, columns,
/// archways, guardrails, thresholds, baseboards, reveals and window panes), the
/// fixture families (`Light`: luminous faces and housings) and the placeholder
/// boxes of props whose model could not be drawn (`PropFallback`).
/// `Decal` ranges are their own pass with their own depth bias and stay out.
///
/// Material-defined cut-out and translucent ranges are part of the set: their
/// pass is [`WorldDraw::pass`], and the pipelines differ, not the membership.
#[must_use]
pub const fn is_world_range(range: &LevelMeshRange) -> bool {
    matches!(
        range.key.kind,
        SurfaceKind::Floor
            | SurfaceKind::Ceiling
            | SurfaceKind::Wall
            | SurfaceKind::Light
            | SurfaceKind::PropFallback
    )
}

/// The pass one range draws in, from its key and the resolved material alphas.
#[must_use]
fn range_pass(range: &LevelMeshRange, materials: &MaterialRenderState) -> BatchPass {
    let alpha = materials
        .alphas
        .get(usize::try_from(range.key.material).unwrap_or(usize::MAX))
        .copied();
    batch_pass_for(range.key.kind, range.key.has_material(), alpha)
}

/// One 16-bit-indexable GPU buffer pair.
pub struct WorldChunk {
    /// Interleaved [`WorldVertex`] data.
    pub vertex_buffer: wgpu::Buffer,
    /// `u16` triangle indices into `vertex_buffer`.
    pub index_buffer: wgpu::Buffer,
    /// Distinct vertices the chunk holds.
    pub vertex_count: u32,
    /// Indices the chunk holds in total.
    pub index_count: u32,
}

/// One drawable range inside a chunk.
///
/// Groups the chunk plus its index range with the material-stage fields: the
/// range's [`MaterialIndex`], its per-surface shine override and the
/// [`BatchPass`] its alpha contract implies. Those are the same values the
/// neutral `SurfaceKey` already carries, not a complete material: the renderer
/// resolves them through the existing material table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldDraw {
    /// Which [`WorldChunk`] the range lives in.
    pub chunk: usize,
    /// First index in the chunk's index buffer.
    pub index_start: u32,
    /// Indices the draw covers.
    pub index_count: u32,
    /// Distinct vertices the range indexes.
    pub vertex_count: u32,
    /// World-space bounds the CPU frustum test uses.
    pub bounds: Aabb,
    /// The surface family, kept for the load-time family breakdown.
    pub kind: SurfaceKind,
    /// The range's material key, resolved to the material at upload.
    ///
    /// [`crate::engine::render::MATERIAL_NONE`] for an architectural range without a
    /// level material; such a draw samples the shared fallback sheet with the
    /// plain material state.
    pub material: MaterialIndex,
    /// The per-surface shine override the range authoried, if any. Part of the
    /// material identity: two surfaces sharing a material with different shine
    /// resolve to different GPU materials.
    pub shine: Option<SurfaceShine>,
    /// Per-pane diffusion override, copied from the prepared range.
    pub frosting: Option<crate::engine::level::GlassFrosting>,
    /// Whether the authored surface participates in lighting visibility.
    occludes: bool,
    /// Index of the renderer-neutral mesh range this draw came from.
    ///
    /// Keeps the range's reflection-plane identity available at material
    /// resolution, so one material used on two planes never collapses to a
    /// single GPU material state.
    pub range: usize,
    /// First triangle of the original range in this placement.
    first_triangle: usize,
    /// All indexed corners belong to a water surface.
    water_only: bool,
    /// The material-defined pass this range draws in.
    pub pass: BatchPass,
}

impl WorldDraw {
    fn water_sheet(&self) -> Option<(u32, MaterialIndex)> {
        let y = self.bounds.min[1].to_bits();
        (self.water_only && y == self.bounds.max[1].to_bits()).then_some((y, self.material))
    }

    pub(super) const fn surface_key(&self) -> SurfaceKey {
        SurfaceKey {
            kind: self.kind,
            material: self.material,
            shine: self.shine,
            frosting: self.frosting,
            occludes: self.occludes,
        }
    }
}

/// What one upload produced, as plain counters.
///
/// The load-time log records neutral and uploaded mesh counts together
/// so the two draw sets can be compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldGeometryStats {
    /// Distinct vertices in the renderer-neutral static mesh.
    pub mesh_vertices: usize,
    /// Indices in the renderer-neutral static mesh.
    pub mesh_indices: usize,
    /// Ranges in the renderer-neutral static mesh (every surface family).
    pub mesh_ranges: usize,
    /// Distinct vertices actually uploaded to the GPU (the world draw set).
    pub uploaded_vertices: usize,
    /// Indices actually uploaded to the GPU.
    pub uploaded_indices: usize,
    /// Draw ranges the upload produced.
    pub draws: usize,
    /// GPU buffer pairs the upload produced.
    pub chunks: usize,
    /// Bytes resident in world vertex buffers.
    pub vertex_bytes: usize,
    /// Bytes resident in world index buffers.
    pub index_bytes: usize,
}

/// Packs the world draw set of one renderer-neutral static mesh.
///
/// GPU-free so the draw set's coverage and counts are unit-testable: the
/// returned packer holds exactly the chunks the upload will turn into buffers,
/// and every [`WorldDraw`] addresses one placement of one selected range. The
/// neutral [`MeshPacker`] retains the original triangle boundaries.
/// An index is always 16-bit and a range can split across chunk buffers without
/// re-basing at draw time. An empty draw set produces no chunks or draws.
#[must_use]
pub fn pack_world_ranges(
    mesh: &LevelMesh,
    materials: &MaterialRenderState,
    water: &WaterSheets,
) -> (MeshPacker, Vec<WorldDraw>) {
    let mut packer = MeshPacker::default();
    let mut draws: Vec<WorldDraw> = Vec::new();
    for (range_index, range) in mesh.ranges.iter().enumerate() {
        if !is_world_range(range) {
            continue;
        }
        let pass = range_pass(range, materials);
        let wet = water.range(range_index);
        let placements = if pass == BatchPass::Translucent
            && !wet.is_empty()
            && wet.len().saturating_mul(3) < range.indices.len()
        {
            packer.push_partitioned(&range.vertices, &range.indices, |ordinal| {
                wet.binary_search_by_key(&ordinal, |item| item.triangle)
                    .is_ok()
            })
        } else {
            packer.push(&range.vertices, &range.indices)
        };
        append_world_draws(&mut draws, placements, range, range_index, pass);
    }
    (packer, draws)
}

/// Refinement keeps adjacent placements in one draw per original range/chunk.
fn append_world_draws(
    draws: &mut Vec<WorldDraw>,
    placements: Vec<crate::engine::render::common::mesh::PackedRange>,
    range: &LevelMeshRange,
    range_index: usize,
    pass: BatchPass,
) {
    let mut cursor = 0_usize;
    for packed in placements {
        let index_start = u32::try_from(packed.index_start).unwrap_or(u32::MAX);
        let index_count = u32::try_from(packed.index_count).unwrap_or(u32::MAX);
        let first_triangle = cursor;
        cursor = cursor.saturating_add(usize::try_from(index_count / 3).unwrap_or(usize::MAX));
        let vertex_count = u32::try_from(packed.vertex_count).unwrap_or(u32::MAX);
        if let Some(previous) = draws.last_mut()
            && previous.range == range_index
            && previous.chunk == packed.chunk
            && previous.index_start.saturating_add(previous.index_count) == index_start
        {
            previous.index_count = previous.index_count.saturating_add(index_count);
            previous.vertex_count = previous.vertex_count.saturating_add(vertex_count);
            continue;
        }
        draws.push(WorldDraw {
            chunk: packed.chunk,
            index_start,
            index_count,
            vertex_count,
            bounds: range.bounds,
            kind: range.key.kind,
            material: range.key.material,
            shine: range.key.shine,
            frosting: range.key.frosting,
            occludes: range.key.occludes,
            range: range_index,
            first_triangle,
            water_only: false,
            pass,
        });
    }
}

/// The static world mesh uploaded for the loaded level.
///
/// Persistent for the level's lifetime: one-time conversion at upload, never a
/// per-frame rebuild. Dropping it releases the GPU buffers.
pub struct WgpuWorldGeometry {
    chunks: Vec<WorldChunk>,
    editor_cutaway: bool,
    draws: Vec<WorldDraw>,
    pass_indices: WorldPassIndices,
    water_surfaces: Vec<super::water::WaterSurface>,
    glass_surfaces: Vec<super::refraction::GlassSurface>,
    pub occluders: crate::engine::render::common::occlusion::Occluders,
    stats: WorldGeometryStats,
}

/// Private staging owns at most one converted 16-bit chunk. Conversion yields
/// after 256 vertices or four milliseconds; no partial world is ever published.
pub(in crate::engine::render) struct WorldUpload {
    packer: MeshPacker,
    world: WgpuWorldGeometry,
    cursor: usize,
    vertices: Vec<WorldVertex>,
    wrote_upload: bool,
    water_hints: Option<Vec<u16>>,
    water: WaterSheets,
}
impl WorldUpload {
    pub(in crate::engine::render) fn occluder_source(
        &self,
    ) -> crate::engine::render::common::occlusion::OccluderSource {
        self.world.occluders.source()
    }

    pub(super) const fn water_sheets(&self) -> &WaterSheets {
        &self.water
    }

    pub fn new(
        mesh: &LevelMesh,
        materials: &MaterialRenderState,
        editor_cutaway: bool,
        water: WaterSheets,
        reuse: Option<crate::engine::render::common::occlusion::Occluders>,
    ) -> Self {
        let (packer, draws) = pack_world_ranges(mesh, materials, &water);
        crate::engine::perf::startup_mark("world geometry: pack");

        let chunks = Vec::new();
        let uploaded_vertices: usize = packer.chunks.iter().map(|chunk| chunk.vertices.len()).sum();
        let uploaded_indices: usize = packer.chunks.iter().map(|chunk| chunk.indices.len()).sum();
        let stats = WorldGeometryStats {
            mesh_vertices: mesh.vertex_count,
            mesh_indices: mesh.index_count,
            mesh_ranges: mesh.ranges.len(),
            uploaded_vertices,
            uploaded_indices,
            draws: draws.len(),
            chunks: packer.chunks.len(),
            vertex_bytes: uploaded_vertices
                .saturating_mul(usize::try_from(WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX)),
            index_bytes: packer
                .chunks
                .iter()
                .map(|chunk| index_buffer_bytes(chunk.indices.len()))
                .fold(0, usize::saturating_add),
        };
        let occluders = reuse.unwrap_or_else(|| {
            crate::engine::render::common::occlusion::Occluders::new(
                mesh.ranges
                    .iter()
                    .filter(|range| {
                        matches!(
                        range.key.kind,
                        SurfaceKind::Floor | SurfaceKind::Ceiling | SurfaceKind::Wall
                    ) && range_pass(range, materials) == BatchPass::Opaque
                        // Editor cutaway can discard ceilings that would
                        // otherwise prove coverage over visible windows.
                        && !(editor_cutaway && range.key.kind == SurfaceKind::Ceiling)
                        // The active mirror is absent from its own capture.
                        // It cannot prove coverage shared with reflected views.
                        && !materials
                            .reflections
                            .get(usize::try_from(range.key.material).unwrap_or(usize::MAX))
                            .is_some_and(|reflection| reflection.mode.is_planar())
                    })
                    .flat_map(|range| {
                        range
                            .indices
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .filter_map(|&[a, b, c]| {
                                Some((
                                    [
                                        range.vertices.get(usize::from(a))?.pos,
                                        range.vertices.get(usize::from(b))?.pos,
                                        range.vertices.get(usize::from(c))?.pos,
                                    ],
                                    range.key.casts_shadow(),
                                ))
                            })
                    }),
            )
        });
        let pass_indices = WorldPassIndices::new(&draws);
        let world = WgpuWorldGeometry {
            chunks,
            editor_cutaway,
            draws,
            pass_indices,
            water_surfaces: Vec::new(),
            glass_surfaces: Vec::new(),
            occluders,
            stats,
        };
        Self {
            packer,
            world,
            cursor: 0,
            vertices: Vec::new(),
            wrote_upload: false,
            water_hints: None,
            water,
        }
    }
    pub fn advance(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        water_source: Option<(&crate::engine::level::LevelDef, &MaterialTable)>,
    ) -> bool {
        self.wrote_upload = false;
        if self.water_hints.is_none() {
            let _work = crate::engine::perf::workload::span("water_hints", 1);
            self.water_hints = water_source.map(|(level, _)| super::caustics::surface_hints(level));
        }
        let began = std::time::Instant::now();
        let Some(chunk) = self.packer.chunks.get_mut(self.cursor) else {
            return true;
        };
        let conversion = crate::engine::perf::workload::span(
            "world_convert",
            chunk.vertices.len().saturating_sub(self.vertices.len()),
        );
        while self.vertices.len() < chunk.vertices.len() {
            let end = self
                .vertices
                .len()
                .saturating_add(256)
                .min(chunk.vertices.len());
            for vertex in chunk
                .vertices
                .get(self.vertices.len()..end)
                .unwrap_or_default()
            {
                self.vertices.push(WorldVertex::from(vertex));
            }
            if began.elapsed() >= std::time::Duration::from_millis(4) {
                return false;
            }
        }
        drop(conversion);
        self.wrote_upload = true;
        let _work = crate::engine::perf::workload::span(
            "world_copy",
            self.vertices.len().saturating_mul(size_of::<WorldVertex>()),
        );
        mark_water_surfaces(
            &mut self.vertices,
            chunk,
            &mut self.world.draws,
            self.cursor,
            self.water_hints.as_deref().unwrap_or_default(),
            &self.water,
            &mut self.world.water_surfaces,
        );
        self.world
            .glass_surfaces
            .extend(super::refraction::glass_surfaces(
                &self.vertices,
                &chunk.indices,
                &self.world.draws,
                self.cursor,
                water_source.map(|(_, table)| table),
            ));
        if !self.world.water_surfaces.is_empty() || !self.world.glass_surfaces.is_empty() {
            self.world.occluders.enable_refraction_quads();
        }
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-world-vertices"),
            size: u64::try_from(self.vertices.len())
                .unwrap_or(u64::MAX)
                .saturating_mul(WORLD_VERTEX_STRIDE)
                .max(4),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !self.vertices.is_empty() {
            queue.write_buffer(&vertex_buffer, 0, bytemuck::cast_slice(&self.vertices));
        }
        let index_buffer = upload_index_buffer(device, &chunk.indices, "places-wgpu-world-indices");
        self.world.chunks.push(WorldChunk {
            vertex_buffer,
            index_buffer,
            vertex_count: u32::try_from(chunk.vertices.len()).unwrap_or(u32::MAX),
            index_count: u32::try_from(chunk.indices.len()).unwrap_or(u32::MAX),
        });
        // Release each packed CPU chunk as soon as its queue write owns the data.
        *chunk = MeshChunk::default();
        self.vertices.clear();
        self.cursor = self.cursor.saturating_add(1);
        self.cursor >= self.packer.chunks.len()
    }
    pub(super) const fn wrote_upload(&self) -> bool {
        self.wrote_upload
    }

    pub const fn geometry_bytes(&self) -> usize {
        self.world
            .stats
            .vertex_bytes
            .saturating_add(self.world.stats.index_bytes)
    }
    pub fn finish(mut self) -> WgpuWorldGeometry {
        self.world.stats.uploaded_vertices = self
            .world
            .chunks
            .iter()
            .map(|chunk| usize::try_from(chunk.vertex_count).unwrap_or(usize::MAX))
            .sum();
        self.world.stats.uploaded_indices = self
            .world
            .chunks
            .iter()
            .map(|chunk| usize::try_from(chunk.index_count).unwrap_or(usize::MAX))
            .sum();
        self.world
    }
}

/// Immutable classification shared by scene, emission and visibility draws.
/// Keep packed order within each class; only translucent submission sorts it.
#[derive(Default)]
struct WorldPassIndices {
    opaque: Vec<u32>,
    cutout: Vec<u32>,
    translucent: Vec<u32>,
}

impl WorldPassIndices {
    fn new(draws: &[WorldDraw]) -> Self {
        let mut indices = Self::default();
        for (index, draw) in draws.iter().enumerate() {
            let draw_index = u32::try_from(index).unwrap_or(u32::MAX);
            match draw.pass {
                BatchPass::Opaque => indices.opaque.push(draw_index),
                BatchPass::Cutout => indices.cutout.push(draw_index),
                BatchPass::Translucent => indices.translucent.push(draw_index),
            }
        }
        indices
    }

    fn for_pass(&self, pass: BatchPass) -> &[u32] {
        match pass {
            BatchPass::Opaque => &self.opaque,
            BatchPass::Cutout => &self.cutout,
            BatchPass::Translucent => &self.translucent,
        }
    }
}

impl WgpuWorldGeometry {
    /// Transfer the exact uploaded water footprint to its presentation owner.
    pub(super) fn take_water_surfaces(&mut self) -> Vec<super::water::WaterSurface> {
        std::mem::take(&mut self.water_surfaces)
    }

    pub fn take_glass_surfaces(&mut self) -> Vec<super::refraction::GlassSurface> {
        std::mem::take(&mut self.glass_surfaces)
    }

    #[must_use]
    pub fn draws(&self) -> &[WorldDraw] {
        &self.draws
    }

    /// The upload counters.
    #[must_use]
    pub const fn stats(&self) -> WorldGeometryStats {
        self.stats
    }

    /// Draw ranges per surface family, in [`SurfaceKind::ALL`] order.
    #[must_use]
    pub fn family_breakdown(&self) -> [usize; SurfaceKind::ALL.len()] {
        let mut breakdown = [0usize; SurfaceKind::ALL.len()];
        for draw in &self.draws {
            if let Some(slot) = breakdown.get_mut(draw.kind.index()) {
                *slot = slot.saturating_add(1);
            }
        }
        breakdown
    }
}

/// The base texture one world draw samples, or `None` for the fallback.
///
/// A thin view of the neutral [`resolve_surface_material`] result: the resolved
/// base-colour texture index, looked up in the existing neutral
/// [`MaterialTable`]. Fixtures, prop placeholders and decals are not part of the
/// world draw set; an empty material key (`MATERIAL_NONE`, which is
/// `u16::MAX`) resolves to the fallback.
#[must_use]
pub fn resolve_base_texture<'a>(
    draw: &WorldDraw,
    materials: &MaterialRenderState,
    table: &'a MaterialTable,
) -> Option<&'a ResolvedTexture> {
    let key = draw.surface_key();
    resolve_surface_material(key, materials, table, true)
        .texture
        .and_then(|slot| {
            table
                .textures()
                .get(usize::try_from(slot).unwrap_or(usize::MAX))
        })
}

/// What one level's world texture resolution did, as plain counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldTextureStats {
    /// World draws the level holds.
    pub draws: usize,
    /// Draws that resolved a base texture.
    pub textured_draws: usize,
    /// Draws that sample the shared fallback sheet.
    pub fallback_draws: usize,
    /// Draws that sample a fixture family's luminous-face sheet.
    pub fixture_draws: usize,
    /// Distinct base textures the draw set uses.
    pub unique: usize,
    /// GPU uploads this level load performed.
    pub uploads: usize,
    /// Lookups the renderer's cache already held.
    pub cache_hits: usize,
    /// Base textures that are the diagnostic missing-texture pattern.
    pub missing: usize,
    /// Texel storage all sampled textures occupy, mip levels included.
    pub resident_bytes: usize,
    /// The longest level-0 edge among the sampled textures.
    pub max_edge: u32,
}

/// The per-draw GPU textures of one uploaded world.
///
/// Resolved once per level load, never per frame. Each draw maps to one entry;
/// every surface that shares a texture shares the entry (and therefore one GPU
/// upload and one bind group). The `Arc`s keep the GPU textures alive even when
/// the cache is cleared for a profile change, so a frame between the release
/// and the level rebuild can still draw.
pub struct WorldTextures {
    /// Distinct GPU textures the draw set uses, in first-use order.
    entries: Vec<Arc<GpuTexture>>,
    /// Entry index per [`WorldDraw`], in draw order.
    per_draw: Vec<usize>,
    stats: WorldTextureStats,
}

impl WorldTextures {
    /// Resolves every world draw to its base texture, uploading what the cache
    /// does not hold yet.
    ///
    /// Called from the level upload with the resolved material table the engine
    /// already owns. A draw without a resolvable base texture (an empty
    /// material key, a stale table, a placeholder box) samples the fallback
    /// sheet; a fixture draw samples its family's sheet from the already
    /// uploaded `fixture_sheets` list. Both are normal, deterministic outcomes,
    /// not errors.
    ///
    /// The distinct base textures are collected first, in first-use order, and
    /// their CPU preparation (fit + mip chain) runs in one parallel batch; the
    /// GPU uploads stay serial and on the caller's thread. The draw mapping,
    /// the entry order and every counter are identical to resolving one draw at
    /// a time.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "one resolution pass over the level's draws and materials"
    )] // one resolution pass over the level's draws and materials
    pub fn resolve(
        cache: &mut TextureCache,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draws: &[WorldDraw],
        materials: &MaterialRenderState,
        table: &MaterialTable,
        fixture_sheets: &[Arc<GpuTexture>],
        level: TextureQuality,
    ) -> Self {
        /// Which texture one draw samples during the mapping pass.
        enum DrawTexture {
            /// The fixture family's sheet slot, indexed by material.
            Fixture(usize),
            /// One entry of the batched base-texture request list.
            Base(usize),
            /// The shared fallback sheet.
            Fallback,
        }

        let mut stats = WorldTextureStats {
            draws: draws.len(),
            ..WorldTextureStats::default()
        };
        let mut requests: Vec<TextureUploadRequest<'_>> = Vec::new();
        let mut sources: Vec<DrawTexture> = Vec::with_capacity(draws.len());
        // The identity includes the lifetime, exactly like the cache's two maps:
        // the same key can legitimately be a catalog entry and a pack entry.
        let mut request_by_key: HashMap<(TextureKey, bool), usize> = HashMap::new();
        // Pass 1: classify every draw and collect the distinct base textures
        // (one request per semantic identity, in first-use order).
        for draw in draws {
            if draw.kind == SurfaceKind::Light
                && draw.material != crate::engine::render::common::mesh::MATERIAL_NONE
            {
                stats.fixture_draws = stats.fixture_draws.saturating_add(1);
                sources.push(DrawTexture::Fixture(
                    usize::try_from(draw.material).unwrap_or(usize::MAX),
                ));
                continue;
            }
            let Some(resolved) = resolve_base_texture(draw, materials, table) else {
                stats.fallback_draws = stats.fallback_draws.saturating_add(1);
                sources.push(DrawTexture::Fallback);
                continue;
            };
            stats.textured_draws = stats.textured_draws.saturating_add(1);
            if resolved.origin == TextureOrigin::Missing {
                stats.missing = stats.missing.saturating_add(1);
            }
            let key = TextureKey::new(resolved, TextureSemantic::BaseColorDisplay, level);
            let identity = (key.clone(), resolved.origin == TextureOrigin::Pack);
            let index = match request_by_key.entry(identity) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let index = requests.len();
                    let _configured_insert = entry.insert(index);
                    requests.push(TextureUploadRequest {
                        key,
                        image: resolved.image.as_ref(),
                        origin: resolved.origin,
                    });
                    index
                }
            };
            sources.push(DrawTexture::Base(index));
        }
        crate::engine::perf::startup_mark("world textures: plan");

        // One batch: cache hits are served from the maps, the misses are
        // prepared in parallel and uploaded serially in first-use order.
        let resolved_textures = cache.get_or_upload_batch(device, queue, &requests);
        crate::engine::perf::startup_mark("world textures: batch");

        // Pass 2: map each draw to its entry. The counters come from the batch
        // results: every miss uploads exactly once (its first draw), so the
        // remaining textured draws are cache hits, exactly like the serial
        // loop's outcome accounting.
        stats.uploads = resolved_textures
            .iter()
            .filter(|entry| entry.0 == CacheOutcome::Uploaded)
            .count();
        stats.cache_hits = stats.textured_draws.saturating_sub(stats.uploads);
        // Entries own these allocations through the whole plan, so pointer
        // identity is stable and slot order still follows first occurrence.
        let mut entries: Vec<Arc<GpuTexture>> = Vec::new();
        let mut slots = HashMap::new();
        let mut per_draw: Vec<usize> = Vec::with_capacity(draws.len());
        for source in &sources {
            let texture = match source {
                DrawTexture::Fixture(index) => fixture_sheets
                    .get(*index)
                    .map_or_else(|| cache.fallback(), Arc::clone),
                DrawTexture::Base(index) => resolved_textures
                    .get(*index)
                    .map_or_else(|| cache.fallback(), |entry| Arc::clone(&entry.1)),
                DrawTexture::Fallback => cache.fallback(),
            };
            let slot = *slots.entry(Arc::as_ptr(&texture)).or_insert_with(|| {
                entries.push(texture);
                entries.len().saturating_sub(1)
            });
            per_draw.push(slot);
        }
        stats.unique = entries.iter().filter(|entry| !entry.is_fallback()).count();
        stats.resident_bytes = entries
            .iter()
            .map(|entry| usize::try_from(entry.meta().resident_bytes).unwrap_or(usize::MAX))
            .sum();
        stats.max_edge = entries
            .iter()
            .map(|entry| entry.meta().max_edge())
            .max()
            .unwrap_or(0);
        Self {
            entries,
            per_draw,
            stats,
        }
    }

    /// The entry index one [`WorldDraw`] samples.
    #[must_use]
    pub fn slot_for_draw(&self, draw_index: usize) -> Option<usize> {
        self.per_draw.get(draw_index).copied()
    }

    /// The GPU texture of one entry index.
    #[must_use]
    pub fn entry(&self, slot: usize) -> Option<&GpuTexture> {
        self.entries.get(slot).map(Arc::as_ref)
    }

    /// The resolution counters.
    #[must_use]
    pub const fn stats(&self) -> WorldTextureStats {
        self.stats
    }
}

/// Account for each allocation separately. Padding an odd triangle extends
/// the buffer but does not extend the logical index range.
pub(super) const fn index_buffer_bytes(count: usize) -> usize {
    if count == 0 {
        4
    } else {
        count.div_ceil(2).saturating_mul(4)
    }
}

/// Uploads 16-bit indices with wgpu's required four-byte copy padding. An odd
/// triangle count has an odd index count; padding storage must not add indices
/// to the draw. Mapped initialization avoids an unaligned queue write.
pub(super) fn upload_index_buffer(
    device: &wgpu::Device,
    indices: &[u16],
    label: &str,
) -> wgpu::Buffer {
    let contents = if indices.is_empty() {
        &[0_u16; 2]
    } else {
        indices
    };
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(contents),
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
    })
}

/// Allocate the final index buffer without copying an entire primitive on the UI thread.
pub(super) fn staged_index_buffer(
    device: &wgpu::Device,
    count: usize,
    label: &str,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: u64::try_from(index_buffer_bytes(count)).unwrap_or(u64::MAX),
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// Callers use even offsets and bounded slices. Only the final odd u16 is padded.
pub(super) fn write_index_slice(
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    indices: &[u16],
    start: usize,
    end: usize,
) {
    let values = indices.get(start..end).unwrap_or_default();
    if values.is_empty() {
        return;
    }
    let offset = u64::try_from(start).unwrap_or(u64::MAX).saturating_mul(2);
    if values.len().is_multiple_of(2) {
        queue.write_buffer(buffer, offset, bytemuck::cast_slice(values));
    } else {
        let mut padded = values.to_vec();
        padded.push(0);
        queue.write_buffer(buffer, offset, bytemuck::cast_slice(&padded));
    }
}

/// Apply the preflight's triangle ownership to this upload placement.
/// Shared wet and dry corners have distinct indices at this point.
fn mark_water_surfaces(
    vertices: &mut [WorldVertex],
    chunk: &MeshChunk,
    draws: &mut [WorldDraw],
    chunk_index: usize,
    hints: &[u16],
    water: &WaterSheets,
    surfaces: &mut Vec<super::water::WaterSurface>,
) {
    for draw in draws.iter_mut().filter(|draw| {
        draw.chunk == chunk_index
            && draw.kind == SurfaceKind::Floor
            && draw.pass == BatchPass::Translucent
    }) {
        let wet = water.range(draw.range);
        if wet.is_empty() {
            continue;
        }
        let start = usize::try_from(draw.index_start).unwrap_or(usize::MAX);
        let end = start.saturating_add(usize::try_from(draw.index_count).unwrap_or(0));
        let Some(indices) = chunk.indices.get(start..end) else {
            continue;
        };
        let triangles = indices.as_chunks::<3>().0;
        for item in wet
            .iter()
            .skip_while(|item| item.triangle < draw.first_triangle)
        {
            let Some(triangle) = triangles.get(item.triangle.saturating_sub(draw.first_triangle))
            else {
                break;
            };
            for index in triangle {
                if let Some(vertex) = vertices.get_mut(usize::from(*index))
                    && vertex.water_surface <= 1.0
                {
                    vertex.water_surface =
                        1.0 + f32::from(hints.get(item.volume).copied().unwrap_or(0));
                }
            }
        }
        // The same material range can contain dry and wet triangles, and
        // the packer can split a range between multiple chunks.
        draw.water_only = !indices.is_empty()
            && indices.iter().all(|&index| {
                vertices
                    .get(usize::from(index))
                    .is_some_and(|vertex| vertex.water_surface > 0.5)
            });
        surfaces.extend(super::water::surface_bounds(vertices, indices, draw.range));
    }
}

/// What one frame's world submission did, for the neutral [`RenderStats`]
/// and the benchmark report.
///
/// [`RenderStats`]: crate::engine::render::RenderStats
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldDrawTotals {
    pub effect_geometry: crate::engine::render::common::stats::GeometryVisibility,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransparentItem {
    World(u32),
    Prop(usize),
    Dynamic(usize),
    Character(CharacterDraw),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CharacterDraw {
    character: usize,
    span: Option<super::character_transparency::CharacterSpan>,
}

#[derive(Clone, Copy, Debug)]
struct TransparentEntry {
    item: TransparentItem,
    distance: f32,
    ordinal: usize,
}

fn selected_slots(
    selected: Option<&[TransparentEntry]>,
    count: usize,
) -> impl Iterator<Item = usize> {
    (0..selected.map_or(count, <[_]>::len)).filter_map(move |slot| {
        let Some(run) = selected else {
            return Some(slot);
        };
        match run.get(slot)?.item {
            TransparentItem::Prop(index) | TransparentItem::Dynamic(index) => Some(index),
            TransparentItem::World(_) | TransparentItem::Character(_) => None,
        }
    })
}

fn transparency_order(left: &TransparentEntry, right: &TransparentEntry) -> std::cmp::Ordering {
    right
        .distance
        .total_cmp(&left.distance)
        .then_with(|| left.ordinal.cmp(&right.ordinal))
}

fn sort_transparency(items: &mut [TransparentEntry]) {
    // Exact original stable ties without an allocating stable-sort workspace.
    items.sort_unstable_by(transparency_order);
}

/// Merge only adjacent triangles of the same instance and material, after the
/// global sort. An intervening pane, water range or different actor breaks a run.
fn coalesce_character_triangles(items: &mut Vec<TransparentEntry>) {
    let mut written = 0_usize;
    for read in 0..items.len() {
        let Some(entry) = items.get(read).copied() else {
            continue;
        };
        if let TransparentItem::Character(next) = entry.item
            && let Some(previous) = written
                .checked_sub(1)
                .and_then(|index| items.get_mut(index))
            && let TransparentItem::Character(current) = &mut previous.item
            && (current.character == next.character
                || current.span.is_some_and(|span| {
                    span.batch.is_some()
                        && next
                            .span
                            .is_some_and(|next_span| next_span.batch == span.batch)
                }))
            && let (Some(current_span), Some(next_span)) = (&mut current.span, next.span)
            && current_span.append(next_span)
        {
            continue;
        }
        if let Some(target) = items.get_mut(written) {
            *target = entry;
        }
        written = written.saturating_add(1);
    }
    items.truncate(written);
}

/// Entity raster policy; unknown transforms stay conservatively two-sided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntityCullMode {
    TwoSided,
    Regular,
    Reflected,
}

const fn entity_cull_mode(
    pass: BatchPass,
    double_sided: bool,
    reflected: Option<bool>,
) -> EntityCullMode {
    match (pass, double_sided, reflected) {
        (BatchPass::Opaque, false, Some(false)) => EntityCullMode::Regular,
        (BatchPass::Opaque, false, Some(true)) => EntityCullMode::Reflected,
        _ => EntityCullMode::TwoSided,
    }
}

/// Transform parity used by entity pipelines. Singular or invalid matrices
/// cannot establish a front side and retain the two-sided fallback.
pub(super) fn culling_reflected(model: Mat4) -> Option<bool> {
    let determinant = model.determinant();
    (model.is_finite() && determinant.is_finite() && determinant.abs() > 1.0e-8)
        .then_some(determinant < 0.0)
}

/// Model materials cannot receive the editor-only ceiling-cutaway flag.
#[derive(Clone, Copy)]
enum WorldShaderKind {
    Architecture,
    Model,
    ResolvedModel,
    LocalAtlas,
    LocalBlend,
}

impl WorldShaderKind {
    const fn resolved(self) -> bool {
        matches!(self, Self::LocalAtlas | Self::ResolvedModel)
    }
}

/// One world pipeline variant's distinguishing state.
///
/// The six material passes share the shader module, vertex layout, depth
/// format, winding and bind group layouts; only these fields differ.
#[derive(Clone, Copy)]
enum WorldVertexKind {
    Standard,
    CharacterBlend,
}

#[derive(Clone, Copy)]
struct WorldPipelineVariant {
    label: &'static str,
    fragment_entry: &'static str,
    /// The same pass's entry point for a raw (non-sRGB) target.
    fragment_entry_raw: &'static str,
    blend: Option<wgpu::BlendState>,
    depth_write: bool,
    cull: Option<wgpu::Face>,
    instanced: bool,
    vertex_kind: WorldVertexKind,
    rigid: bool,
    shader_kind: WorldShaderKind,
}

/// The reference's translucent blend state, exactly.
///
/// The OpenGL reference calls `glBlendFunc(SRC_ALPHA, ONE_MINUS_SRC_ALPHA)`
/// once, which applies the same factors and `FUNC_ADD` to both the colour and
/// the alpha channel. wgpu's convenience `BlendState::ALPHA_BLENDING` uses
/// `ONE`/`ONE_MINUS_SRC_ALPHA` for the alpha channel instead, so the state is
/// written out explicitly rather than approximated.
const TRANSLUCENT_BLEND: wgpu::BlendState = wgpu::BlendState {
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

/// Six material-pass pipeline variants. Opaque scene and emission variants
/// share the requested sidedness. Cutout and blend retain their two-sided
/// coverage contract; callers select culled opaque variants per entity primitive.
/// Architectural and static-prop ranges use the two-sided set.
///
/// The emissive variants mirror the reference's `u_emission_only` path: the
/// same material states, the emissive term alone, written with depth writes off
/// into the raw bloom source. The cut-out variant keeps the reference's
/// `discard`.
#[must_use]
const fn world_pipeline_variants(cull_opaque: bool) -> [WorldPipelineVariant; 6] {
    [
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-opaque",
            fragment_entry: WORLD_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_FRAGMENT_ENTRY_RAW,
            blend: None,
            depth_write: true,
            cull: if cull_opaque {
                Some(wgpu::Face::Back)
            } else {
                None
            },
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-cutout",
            fragment_entry: WORLD_CUTOUT_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_CUTOUT_FRAGMENT_ENTRY_RAW,
            blend: None,
            depth_write: true,
            cull: None,
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-translucent",
            fragment_entry: WORLD_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_FRAGMENT_ENTRY_RAW,
            blend: Some(TRANSLUCENT_BLEND),
            depth_write: false,
            cull: None,
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-emission",
            fragment_entry: WORLD_EMISSION_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_EMISSION_FRAGMENT_ENTRY,
            blend: None,
            depth_write: false,
            cull: if cull_opaque {
                Some(wgpu::Face::Back)
            } else {
                None
            },
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-emission-blend",
            fragment_entry: "fs_emission_blend",
            fragment_entry_raw: "fs_emission_blend",
            blend: Some(TRANSLUCENT_BLEND),
            depth_write: false,
            cull: None,
        },
        WorldPipelineVariant {
            instanced: false,
            vertex_kind: WorldVertexKind::Standard,
            rigid: false,
            shader_kind: WorldShaderKind::Architecture,
            label: "places-wgpu-world-emission-cutout",
            fragment_entry: WORLD_EMISSION_CUTOUT_FRAGMENT_ENTRY,
            fragment_entry_raw: WORLD_EMISSION_CUTOUT_FRAGMENT_ENTRY,
            blend: None,
            depth_write: false,
            cull: None,
        },
    ]
}

fn build_character_blend_pipelines(
    device: &wgpu::Device,
    layouts: [&wgpu::BindGroupLayout; 4],
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool),
) -> Option<[wgpu::RenderPipeline; 2]> {
    let (format, front, raw) = state;
    if format == DEPTH_FORMAT {
        return None;
    }
    let extra = super::character::blend::layout(device);
    let [camera, texture, material, lights] = layouts;
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("places-character-blend-pipeline-layout"),
        bind_group_layouts: &[
            Some(camera),
            Some(texture),
            Some(material),
            Some(&extra),
            Some(lights),
        ],
        immediate_size: 0,
    });
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("places-character-blend-shader"),
        source: wgpu::ShaderSource::Wgsl(super::character::blend::shader_source()?.into()),
    });
    let [_, _, scene, _, emission, _] = world_pipeline_variants(false);
    Some([scene, emission].map(|mut variant| {
        variant.vertex_kind = WorldVertexKind::CharacterBlend;
        variant.shader_kind = WorldShaderKind::Model;
        build_world_pipeline(
            device,
            &layout,
            &shader,
            (format, front, raw),
            front,
            variant,
        )
    }))
}

/// Builds one world pipeline variant from the shared pipeline layout, shader
/// and target format.
pub(super) fn specialized_instances() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() != Ok("1")
            || std::env::var("PLACES_BENCH_INSTANCE_KIND").as_deref() != Ok("0")
    })
}

fn world_fragment_constants(
    format: wgpu::TextureFormat,
    variant: WorldPipelineVariant,
    capture: bool,
) -> [(&'static str, f64); 9] {
    let [display] = super::surface::color_target_constants(format);
    let architectural = matches!(variant.shader_kind, WorldShaderKind::Architecture);
    let atlas = matches!(
        variant.shader_kind,
        WorldShaderKind::LocalAtlas | WorldShaderKind::LocalBlend
    );
    let resolved = variant.shader_kind.resolved();
    // Opaque, cutout and shadow programs have no scene-read optics.
    let blend = variant.blend.is_some() && format != DEPTH_FORMAT;
    [
        display,
        ("editor_ceiling_gate", f64::from(u8::from(architectural))),
        ("resolved_indirect", f64::from(u8::from(resolved))),
        ("local_atlas", f64::from(u8::from(atlas))),
        ("reflection_capture", f64::from(u8::from(capture))),
        ("water_blend_pass", f64::from(u8::from(blend))),
        (
            "ribbed_glass_displacement_pixels",
            if blend
                && (architectural || matches!(variant.shader_kind, WorldShaderKind::LocalBlend))
            {
                f64::from(super::refraction::GLASS_DISPLACEMENT)
            } else {
                0.0_f64
            },
        ),
        (
            "legacy_glass_frost_radius_pixels",
            f64::from(super::refraction::LEGACY_GLASS_FROST_RADIUS),
        ),
        (
            "max_glass_frost_radius_pixels",
            f64::from(super::refraction::MAX_GLASS_FROST_RADIUS),
        ),
    ]
}

fn world_fragment_entry(
    format: wgpu::TextureFormat,
    front_face: wgpu::FrontFace,
    raw_target: bool,
    variant: WorldPipelineVariant,
) -> (Option<&'static str>, bool, bool) {
    let shadow = format == DEPTH_FORMAT;
    // Only the main opaque pass produces screen-space inputs. Reflected
    // projections reverse winding, and transparent draws use forward shading.
    let receiver = format == super::postprocess::SCENE_FORMAT
        && raw_target
        && front_face == wgpu::FrontFace::Ccw
        && variant.depth_write;
    let beam = format == wgpu::TextureFormat::Rgba32Uint;
    let fragment_entry = if receiver || beam {
        match (beam, variant.fragment_entry == WORLD_CUTOUT_FRAGMENT_ENTRY) {
            (true, true) => "fs_probe_cutout",
            (true, false) if variant.depth_write && front_face == wgpu::FrontFace::Ccw => {
                "fs_probe_main"
            }
            (true, false) => "fs_probe",
            (false, true) => "fs_receiver_cutout",
            (false, false) => "fs_receiver",
        }
    } else if shadow {
        if variant.blend.is_some() {
            "fs_shadow_blend"
        } else if variant.fragment_entry.contains("cutout") {
            "fs_shadow_cutout"
        } else {
            // The only per-instance opacity is checked on the CPU.
            return (None, false, false);
        }
    } else if raw_target && front_face == wgpu::FrontFace::Cw && variant.depth_write {
        if variant.fragment_entry == WORLD_CUTOUT_FRAGMENT_ENTRY {
            "fs_reflection_cutout"
        } else {
            "fs_reflection"
        }
    } else if raw_target {
        variant.fragment_entry_raw
    } else {
        variant.fragment_entry
    };
    (Some(fragment_entry), receiver, beam)
}

fn build_world_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    target: (wgpu::TextureFormat, wgpu::FrontFace, bool),
    front_face: wgpu::FrontFace,
    variant: WorldPipelineVariant,
) -> wgpu::RenderPipeline {
    // Mirroring a model changes raster winding without changing the view,
    // its clipping plane or its output attachments.
    let (format, view_face, raw_target) = target;
    let shadow = format == DEPTH_FORMAT;
    let (fragment_entry, receiver, beam) =
        world_fragment_entry(format, view_face, raw_target, variant);
    let color = Some(wgpu::ColorTargetState {
        format,
        blend: if beam { None } else { variant.blend },
        write_mask: wgpu::ColorWrites::ALL,
    });
    let targets: &[Option<wgpu::ColorTargetState>] = if shadow {
        &[]
    } else if beam {
        &[color.clone(), color]
    } else if receiver {
        &[color, Some(super::screen::target(wgpu::ColorWrites::ALL))]
    } else {
        &[color]
    };
    // Use the view winding here. A mirrored instance can reverse its own
    // winding without changing whether this target is a reflection.
    let capture = raw_target && view_face == wgpu::FrontFace::Cw;
    let fragment_constants = world_fragment_constants(format, variant, capture);
    let instance_constants: [(&str, f64); 1] = [(
        "prop_kind",
        if specialized_instances() {
            if variant.rigid { 2.0 } else { 1.0 }
        } else {
            0.0
        },
    )];
    let vertex_layouts = [Some(world_vertex_layout())];
    let blend_layouts = [
        Some(world_vertex_layout()),
        Some(super::character::blend::vertex_layout()),
    ];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(variant.label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(if variant.instanced {
                "vs_prop_instance"
            } else {
                WORLD_VERTEX_ENTRY
            }),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: if variant.instanced {
                    &instance_constants
                } else {
                    &[]
                },
                ..Default::default()
            },
            buffers: match variant.vertex_kind {
                WorldVertexKind::Standard => &vertex_layouts,
                WorldVertexKind::CharacterBlend => &blend_layouts,
            },
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            // Places winding: the front side is the side the geometric normal
            // points to (right-hand rule over p0 -> p1 -> p2), and WebGPU's
            // `Ccw` is the right-handed convention. The planar capture reverses
            // it, exactly like the reference's `glFrontFace(GL_CW)`.
            front_face,
            cull_mode: variant.cull,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(world_depth_state(shadow, capture, variant)),
        multisample: wgpu::MultisampleState::default(),
        fragment: fragment_entry.map(|entry| wgpu::FragmentState {
            module: shader,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions {
                constants: &fragment_constants,
                ..Default::default()
            },
            targets,
        }),
        multiview_mask: None,
        cache: None,
    })
}

const fn world_depth_state(
    shadow: bool,
    capture: bool,
    variant: WorldPipelineVariant,
) -> wgpu::DepthStencilState {
    // The receiver pass already clipped the reflected view. With invariant
    // positions, equal depth selects its surviving surface before shading.
    let clipped = capture && variant.depth_write && variant.shader_kind.resolved();
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(shadow || (variant.depth_write && !clipped)),
        depth_compare: Some(if clipped {
            wgpu::CompareFunction::Equal
        } else {
            wgpu::CompareFunction::LessEqual
        }),
        stencil: wgpu::StencilState::default(),
        bias: if shadow {
            wgpu::DepthBiasState {
                constant: 2,
                // Projected receiver depths handle the filter radius.
                // Cover just the one-texel bilinear comparison footprint.
                slope_scale: 1.0,
                clamp: 0.0,
            }
        } else {
            wgpu::DepthBiasState::default()
        },
    }
}

fn build_world_variants(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool, bool),
) -> [wgpu::RenderPipeline; 6] {
    let (format, front_face, raw_target, cull_opaque) = state;
    let [
        opaque_variant,
        cutout_variant,
        translucent_variant,
        emission_variant,
        emission_blend_variant,
        emission_cutout_variant,
    ] = world_pipeline_variants(cull_opaque);
    let build = |variant| {
        build_world_pipeline(
            device,
            layout,
            shader,
            (format, front_face, raw_target),
            front_face,
            variant,
        )
    };
    let opaque = build(opaque_variant);
    let cutout = build(cutout_variant);
    let translucent = build(translucent_variant);
    let (emission, emission_cutout, emission_blend) = if format == DEPTH_FORMAT {
        (opaque.clone(), cutout.clone(), translucent.clone())
    } else {
        (
            build(emission_variant),
            build(emission_cutout_variant),
            build(emission_blend_variant),
        )
    };
    [
        opaque,
        cutout,
        translucent,
        emission,
        emission_blend,
        emission_cutout,
    ]
}

struct InstancePipelines {
    passes: [wgpu::RenderPipeline; 6],
    entities: [wgpu::RenderPipeline; 4],
    rigid: TwoSidedPipelines,
}

fn build_prop_pipelines(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layouts: [&wgpu::BindGroupLayout; 5],
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool),
) -> InstancePipelines {
    let [
        bind_group_layout,
        texture_layout,
        material_layout,
        environment_layout,
        lights_layout,
    ] = layouts;
    let (format, front_face, raw_target) = state;
    let instance_layout = super::prop_instances::layout(device);
    let instance_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("places-shared-props-pipeline-layout"),
        bind_group_layouts: &[
            Some(bind_group_layout),
            Some(texture_layout),
            Some(material_layout),
            Some(environment_layout),
            Some(lights_layout),
            Some(&instance_layout),
        ],
        immediate_size: 0,
    });
    let passes = world_pipeline_variants(false).map(|mut variant| {
        variant.instanced = true;
        // Alpha-tested/blended programs already need their coverage branches;
        // keep their established shader to avoid redundant specialization.
        if variant.blend.is_none() && !variant.fragment_entry.contains("cutout") {
            variant.shader_kind = WorldShaderKind::Model;
        }
        build_world_pipeline(
            device,
            &instance_pipeline_layout,
            shader,
            state,
            front_face,
            variant,
        )
    });
    let entities = build_entity_pipelines(
        device,
        &instance_pipeline_layout,
        shader,
        format,
        (front_face, raw_target, true),
    );
    let rigid = build_two_sided_pipelines(
        device,
        &instance_pipeline_layout,
        shader,
        format,
        (front_face, raw_target),
        true,
    );
    InstancePipelines {
        passes,
        entities,
        rigid,
    }
}

/// One visible instance stream per group and view. Reuse its runs for all
/// material primitives and for both receiver and colour passes.
#[derive(Default)]
struct VisibleInstances {
    runs: Vec<std::ops::Range<u32>>,
    count: usize,
}

impl VisibleInstances {
    fn prepare(&mut self, objects: &[usize], visible: impl Fn(usize) -> bool) {
        self.runs.clear();
        self.count = 0;
        for (index, &slot) in objects.iter().enumerate() {
            if visible(slot) {
                let first = u32::try_from(index).unwrap_or(u32::MAX);
                let end = first.saturating_add(1);
                if let Some(last) = self.runs.last_mut().filter(|run| run.end == first) {
                    last.end = end;
                } else {
                    self.runs.push(first..end);
                }
                self.count = self.count.saturating_add(1);
            }
        }
    }

    fn encode(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        indices: std::ops::Range<u32>,
    ) -> WorldDrawTotals {
        for run in &self.runs {
            pass.draw_indexed(indices.clone(), 0, run.clone());
        }
        WorldDrawTotals {
            draw_calls: self.runs.len(),
            visible_batches: self.count,
            visible_indices: indices.len().saturating_mul(self.count),
            ..WorldDrawTotals::default()
        }
    }
}

fn bind_rigid_geometry<'a>(
    pass: &mut wgpu::RenderPass<'a>,
    dynamic: &'a super::dynamic::WgpuDynamic,
    object_part: (usize, usize),
    bind: bool,
) -> Option<std::ops::Range<u32>> {
    let (object, submesh) = object_part;
    let (vertices, indices, first, count) = dynamic.geometry(object, submesh)?;
    if bind {
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint16);
    }
    Some(first..first.checked_add(count)?)
}

fn encode_prop_runs(
    pass: &mut wgpu::RenderPass<'_>,
    inputs: WorldEncodeInputs<'_>,
    chunk: &super::props::PropChunk,
    draw: &super::props::PropDraw,
) -> WorldDrawTotals {
    let mut totals = WorldDrawTotals::default();
    let Some(end) = draw.index_start.checked_add(draw.index_count) else {
        return totals;
    };
    let visible = |slot: u32| {
        !inputs.cull
            || chunk.shared.as_ref().is_none_or(|shared| {
                shared
                    .bounds
                    .get(usize::try_from(slot).unwrap_or(usize::MAX))
                    .is_none_or(|bounds| inputs.frame.visible(bounds))
            })
    };
    let mut cursor = draw.instances.start;
    while cursor < draw.instances.end {
        if !visible(cursor) {
            cursor = cursor.saturating_add(1);
            continue;
        }
        let first = cursor;
        cursor = cursor.saturating_add(1);
        while cursor < draw.instances.end && visible(cursor) {
            cursor = cursor.saturating_add(1);
        }
        pass.draw_indexed(draw.index_start..end, 0, first..cursor);
        let count = usize::try_from(cursor.saturating_sub(first)).unwrap_or(usize::MAX);
        totals.visible_indices = totals.visible_indices.saturating_add(
            usize::try_from(draw.index_count)
                .unwrap_or(usize::MAX)
                .saturating_mul(count),
        );
        totals.draw_calls = totals.draw_calls.saturating_add(1);
        totals.visible_batches = totals.visible_batches.saturating_add(count);
        totals.visible_vertices = totals.visible_vertices.saturating_add(
            usize::try_from(draw.vertex_count)
                .unwrap_or(usize::MAX)
                .saturating_mul(count),
        );
    }
    totals
}

/// Opaque scene/emission pipelines with matching ordinary and reflected facing.
fn build_entity_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    state: (wgpu::FrontFace, bool, bool),
) -> [wgpu::RenderPipeline; 4] {
    let (front, raw, instanced) = state;
    let [mut opaque, _, _, mut emission, _, _] = world_pipeline_variants(true);
    opaque.instanced = instanced;
    opaque.rigid = instanced;
    opaque.shader_kind = WorldShaderKind::Model;
    emission.instanced = instanced;
    emission.rigid = instanced;
    emission.shader_kind = WorldShaderKind::Model;
    let reflected = match front {
        wgpu::FrontFace::Ccw => wgpu::FrontFace::Cw,
        wgpu::FrontFace::Cw => wgpu::FrontFace::Ccw,
    };
    let build = |face, variant| {
        build_world_pipeline(device, layout, shader, (format, front, raw), face, variant)
    };
    if format == DEPTH_FORMAT {
        let regular = build(front, opaque);
        let mirrored = build(reflected, opaque);
        return [regular.clone(), regular, mirrored.clone(), mirrored];
    }
    [
        build(front, opaque),
        build(front, emission),
        build(reflected, opaque),
        build(reflected, emission),
    ]
}

struct TwoSidedPipelines {
    opaque: wgpu::RenderPipeline,
    resolved: Option<wgpu::RenderPipeline>,
    emission: wgpu::RenderPipeline,
}

struct ModelPipelines {
    two_sided: TwoSidedPipelines,
    local_atlas: Option<wgpu::RenderPipeline>,
    local_blend: Option<wgpu::RenderPipeline>,
    water_sheet: Option<wgpu::RenderPipeline>,
    opaque_culled: wgpu::RenderPipeline,
    emission_culled: wgpu::RenderPipeline,
    opaque_culled_reflected: wgpu::RenderPipeline,
    emission_culled_reflected: wgpu::RenderPipeline,
}

/// Two-sided opaque model programs retain all authored faces and material work,
/// while architecture alone keeps the editor ceiling-cutaway discard.
fn build_two_sided_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    state: (wgpu::FrontFace, bool),
    rigid: bool,
) -> TwoSidedPipelines {
    let [mut opaque, _, _, mut emission, _, _] = world_pipeline_variants(false);
    opaque.instanced = rigid;
    opaque.rigid = rigid;
    emission.instanced = rigid;
    emission.rigid = rigid;
    opaque.shader_kind = WorldShaderKind::Model;
    emission.shader_kind = WorldShaderKind::Model;
    let build = |variant| {
        build_world_pipeline(
            device,
            layout,
            shader,
            (format, state.0, state.1),
            state.0,
            variant,
        )
    };
    let scene = build(opaque);
    let bloom = if format == DEPTH_FORMAT {
        scene.clone()
    } else {
        build(emission)
    };
    // Gameplay geometry and two-sided models share this program. On
    // Apple GPUs the unused forward sampler spills registers even when
    // every pixel has a prepass answer. Reflections also bind their own
    // full-size answers. Keep the generic program for unbound targets.
    let scene_target = format == super::postprocess::SCENE_FORMAT && state.1;
    let resolved = (scene_target && super::lighting::receivers::metal_tuning(device)).then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::ResolvedModel,
            label: "places-wgpu-world-resolved",
            ..opaque
        })
    });
    TwoSidedPipelines {
        opaque: scene,
        resolved,
        emission: bloom,
    }
}

fn build_model_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    state: (wgpu::FrontFace, bool),
) -> ModelPipelines {
    let two_sided = build_two_sided_pipelines(device, layout, shader, format, state, false);
    let [opaque, _, blend, _, _, _] = world_pipeline_variants(false);
    let build = |variant| {
        build_world_pipeline(
            device,
            layout,
            shader,
            (format, state.0, state.1),
            state.0,
            variant,
        )
    };
    let [
        opaque_culled,
        emission_culled,
        opaque_culled_reflected,
        emission_culled_reflected,
    ] = build_entity_pipelines(device, layout, shader, format, (state.0, state.1, false));
    let scene_target = format == super::postprocess::SCENE_FORMAT && state.1;
    let main = scene_target && state.0 == wgpu::FrontFace::Ccw;
    let local_atlas = scene_target.then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::LocalAtlas,
            label: "places-wgpu-world-local-atlas",
            ..opaque
        })
    });
    // Only the last translucent layer owns the prepass answer. Specialize
    // direct lighting independently so other layers retain forward diffuse.
    let local_blend = main.then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::LocalBlend,
            label: "places-wgpu-world-local-blend",
            ..blend
        })
    });
    let water_sheet = main.then(|| {
        build(WorldPipelineVariant {
            shader_kind: WorldShaderKind::LocalAtlas,
            label: "places-wgpu-water-sheet",
            ..blend
        })
    });
    ModelPipelines {
        two_sided,
        local_atlas,
        local_blend,
        water_sheet,
        opaque_culled,
        emission_culled,
        opaque_culled_reflected,
        emission_culled_reflected,
    }
}

/// Immutable device/layout snapshot for the existing character worker. It
/// owns no map, surface, upload queue or SDL state.
#[derive(PartialEq)]
pub(super) struct CharacterBlendPreparation {
    camera: wgpu::BindGroupLayout,
    lights: wgpu::BindGroupLayout,
    state: (wgpu::TextureFormat, wgpu::FrontFace, bool),
}

pub(super) struct PreparedCharacterBlend {
    preparation: CharacterBlendPreparation,
    pipelines: Option<[wgpu::RenderPipeline; 2]>,
}

impl CharacterBlendPreparation {
    pub(super) fn build(
        self,
        device: &wgpu::Device,
        texture: &wgpu::BindGroupLayout,
        material: &wgpu::BindGroupLayout,
    ) -> PreparedCharacterBlend {
        let pipelines = build_character_blend_pipelines(
            device,
            [&self.camera, texture, material, &self.lights],
            self.state,
        );
        PreparedCharacterBlend {
            preparation: self,
            pipelines,
        }
    }
}

/// Immutable programs/layouts shared only by identical target/raster families.
/// Cameras, lighting bindings, water and sorting remain private to each view.
struct WorldPrograms {
    character_blend: std::sync::OnceLock<Option<[wgpu::RenderPipeline; 2]>>,
    front_face: wgpu::FrontFace,
    raw_target: bool,
    instanced: Option<InstancePipelines>,
    models: ModelPipelines,
    opaque: wgpu::RenderPipeline,
    cutout: wgpu::RenderPipeline,
    translucent: wgpu::RenderPipeline,
    emission: wgpu::RenderPipeline,
    emission_cutout: wgpu::RenderPipeline,
    emission_blend: wgpu::RenderPipeline,
    camera_layout: wgpu::BindGroupLayout,
    lights_layout: wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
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
impl WorldPipeline {
    /// One validated shader module shared by all four target/raster sets.
    /// It is dropped after construction; no process/global shader cache is added.
    pub(super) fn shader(device: &wgpu::Device) -> wgpu::ShaderModule {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("places-wgpu-world-shader"),
            source: wgpu::ShaderSource::Wgsl(world_shader_source(
                device.limits().max_bind_groups >= 6,
            )),
        })
    }

    /// Builds one world pipeline set with explicit raster state.
    ///
    /// The reflection capture sets use this: the probe set renders with no
    /// culling (the reference never enables it in a capture) and the planar set
    /// additionally reverses the front face, because mirroring the camera flips
    /// every triangle's winding and the reference's `glFrontFace(GL_CW)` during
    /// the planar capture is what keeps `gl_FrontFacing` (and therefore the
    /// shader's normal flip) meaning the same thing.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "one pipeline set's full raster state, all explicit"
    )] // one pipeline set's full raster state, all explicit
    pub fn with_state(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
        texture_layout: &wgpu::BindGroupLayout,
        material_layout: &wgpu::BindGroupLayout,
        environment_layout: &wgpu::BindGroupLayout,
        front_face: wgpu::FrontFace,
        cull_opaque: bool,
        raw_target: bool,
    ) -> Self {
        let bind_group_layout = world_camera_bind_group_layout(device, format == DEPTH_FORMAT);
        // Group 4 is the frame's attached-light array: created with the
        // pipeline set and shared by every variant, so binding it is one call
        // per pass.
        let lights_layout = dynamic_lights_bind_group_layout(device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("places-wgpu-world-pipeline-layout"),
            bind_group_layouts: &[
                Some(&bind_group_layout),
                Some(texture_layout),
                Some(material_layout),
                Some(environment_layout),
                Some(&lights_layout),
            ],
            immediate_size: 0,
        });
        let models = build_model_pipelines(
            device,
            &pipeline_layout,
            shader,
            format,
            (front_face, raw_target),
        );
        let model_layouts = [
            &bind_group_layout,
            texture_layout,
            material_layout,
            environment_layout,
            &lights_layout,
        ];
        let instanced = (device.limits().max_bind_groups >= 6).then(|| {
            build_prop_pipelines(
                device,
                shader,
                model_layouts,
                (format, front_face, raw_target),
            )
        });
        let [
            opaque,
            cutout,
            translucent,
            emission,
            emission_blend,
            emission_cutout,
        ] = build_world_variants(
            device,
            &pipeline_layout,
            shader,
            (format, front_face, raw_target, cull_opaque),
        );
        Self::from_programs(
            device,
            std::sync::Arc::new(WorldPrograms {
                character_blend: std::sync::OnceLock::new(),
                front_face,
                raw_target,
                instanced,
                models,
                opaque,
                cutout,
                translucent,
                emission,
                emission_cutout,
                emission_blend,
                camera_layout: bind_group_layout,
                lights_layout,
                format,
            }),
        )
    }

    /// Reuse immutable GPU programs while allocating independent view state.
    pub(super) fn fork(&self, device: &wgpu::Device) -> Self {
        Self::from_programs(device, std::sync::Arc::clone(&self.programs))
    }

    fn from_programs(device: &wgpu::Device, programs: std::sync::Arc<WorldPrograms>) -> Self {
        let camera_buffer = Self::camera_buffer(device);
        let water_buffer = super::water::uniform_buffer(device);
        let refraction_fallback = super::refraction::Snapshot::fallback(device);
        let zero = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("empty-paths"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba32Uint,
                texture_binding_view_dimension: None,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());
        let path_views = [
            zero.clone(),
            zero.clone(),
            refraction_fallback.color_view.clone(),
        ];
        let shadow_memo = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("empty-receiver-shadow-history"),
            size: super::lighting::receiver_history::RECORD_BYTES,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let bind_group = Self::camera_binding(
            device,
            &programs.camera_layout,
            &camera_buffer,
            &water_buffer,
            &refraction_fallback,
            &path_views,
            &shadow_memo,
        );
        // Zero-initialized capture buffers see no attached lights.
        let (lights_buffer, lights_bind_group, lights_sampler) =
            create_dynamic_lights_binding(device, &programs.lights_layout);
        Self {
            programs,
            local_atlas: false,
            bind_group,
            camera_buffer,
            water_buffer,
            refraction_fallback,
            path_fallback: zero,
            memo_empty: shadow_memo.clone(),
            shadow_memo,
            path_views,
            refraction_binding: None,
            refraction_views: None,
            lights_buffer,
            lights_bind_group,
            lights_sampler,
            lighting_visibility_bound: None,
            uploaded: None,
            uploaded_lights: None,
            transparent_scratch: std::cell::RefCell::new(Vec::new()),
            #[cfg(feature = "visual-diagnostics")]
            visual_diagnostic: super::diagnostics::VisualDiagnosticMode::Final,
        }
    }

    pub(super) fn character_blend_preparation(&self) -> Option<CharacterBlendPreparation> {
        (self.programs.character_blend.get().is_none() && self.programs.format != DEPTH_FORMAT)
            .then(|| CharacterBlendPreparation {
                camera: self.programs.camera_layout.clone(),
                lights: self.programs.lights_layout.clone(),
                state: (
                    self.programs.format,
                    self.programs.front_face,
                    self.programs.raw_target,
                ),
            })
    }

    pub(super) fn install_character_blend(&self, prepared: &PreparedCharacterBlend) {
        if self.programs.camera_layout == prepared.preparation.camera
            && self.programs.lights_layout == prepared.preparation.lights
            && (
                self.programs.format,
                self.programs.front_face,
                self.programs.raw_target,
            ) == prepared.preparation.state
        {
            let _installed = self
                .programs
                .character_blend
                .set(prepared.pipelines.clone());
        }
    }

    /// Compile the dedicated shader only for scenes with compatible BLEND
    /// characters; ordinary worlds retain their existing pipeline set.
    pub fn prepare_character_blend(
        &self,
        device: &wgpu::Device,
        texture: &wgpu::BindGroupLayout,
        material: &wgpu::BindGroupLayout,
    ) {
        if self.programs.character_blend.get().is_none() && self.programs.format != DEPTH_FORMAT {
            let _prepared = self.programs.character_blend.get_or_init(|| {
                build_character_blend_pipelines(
                    device,
                    [
                        &self.programs.camera_layout,
                        texture,
                        material,
                        &self.programs.lights_layout,
                    ],
                    (
                        self.programs.format,
                        self.programs.front_face,
                        self.programs.raw_target,
                    ),
                )
            });
        }
    }

    pub(super) fn shadow_cameras(
        &self,
        device: &wgpu::Device,
        cameras: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        Self::camera_binding(
            device,
            &self.programs.camera_layout,
            cameras,
            &self.water_buffer,
            &self.refraction_fallback,
            &self.path_views,
            &self.shadow_memo,
        )
    }

    fn camera_buffer(device: &wgpu::Device) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-world-camera"),
            size: CAMERA_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn camera_binding(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        camera: &wgpu::Buffer,
        water: &wgpu::Buffer,
        snapshot: &super::refraction::Snapshot,
        [positions, directions, answers]: &[wgpu::TextureView; 3],
        shadow_memo: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("places-world-refraction-camera"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: camera,
                        offset: 0,
                        size: wgpu::BufferSize::new(CAMERA_UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: water.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&snapshot.color_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&snapshot.depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(positions),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(directions),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(answers),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: shadow_memo.as_entire_binding(),
                },
            ],
        })
    }

    pub(super) fn bind_receivers(
        &mut self,
        device: &wgpu::Device,
        paths: Option<&super::lighting::receivers::Receivers>,
        history: Option<&wgpu::Buffer>,
    ) {
        let [input, normals, answers] = paths.map_or(
            [
                &self.path_fallback,
                &self.path_fallback,
                &self.refraction_fallback.color_view,
            ],
            |image| [&image.input, &image.normals, &image.answers],
        );
        let shadows = history.unwrap_or(&self.memo_empty);
        if &self.path_views[0] == input && shadows == &self.shadow_memo {
            return;
        }
        self.path_views = [input.clone(), normals.clone(), answers.clone()];
        self.shadow_memo = shadows.clone();
        self.refraction_binding = None;
        self.refraction_views = None;
        self.bind_group = Self::camera_binding(
            device,
            &self.programs.camera_layout,
            &self.camera_buffer,
            &self.water_buffer,
            &self.refraction_fallback,
            &self.path_views,
            &self.shadow_memo,
        );
    }

    /// Rebinds only on snapshot lifetime/size changes, never per object or frame.
    pub fn bind_refraction(
        &mut self,
        device: &wgpu::Device,
        snapshot: Option<&super::refraction::Snapshot>,
    ) {
        let unchanged = match (self.refraction_views.as_ref(), snapshot) {
            (None, None) => true,
            (Some((color, depth)), Some(image)) => {
                *color == image.color_view && *depth == image.depth_view
            }
            _ => false,
        };
        if unchanged {
            return;
        }
        self.refraction_binding = snapshot.map(|image| {
            Self::camera_binding(
                device,
                &self.programs.camera_layout,
                &self.camera_buffer,
                &self.water_buffer,
                image,
                &self.path_views,
                &self.shadow_memo,
            )
        });
        self.refraction_views =
            snapshot.map(|image| (image.color_view.clone(), image.depth_view.clone()));
    }

    /// Opaque draws never bind the scene depth as an SRV. The shared view is
    /// selected only in the explicitly read-only transparency pass.
    fn bind_camera<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, refraction: bool) {
        // A shadow face binds its dynamic offset once for every draw class.
        if self.programs.format != DEPTH_FORMAT {
            let binding = if refraction {
                self.refraction_binding.as_ref().unwrap_or(&self.bind_group)
            } else {
                &self.bind_group
            };
            pass.set_bind_group(0, binding, &[]);
        }
    }

    /// A retained pipeline must not sample the fallback with the prior level's controls.
    pub fn clear_refraction_controls(&self, queue: &wgpu::Queue) {
        self.upload_refraction(queue, &super::water::Uniform::zeroed());
    }

    pub fn upload_refraction(&self, queue: &wgpu::Queue, uniform: &super::water::Uniform) {
        queue.write_buffer(&self.water_buffer, 0, bytemuck::bytes_of(uniform));
    }

    /// The visibility pass uses the ordinary world draw and alpha contracts.
    #[must_use]
    pub fn shadow(
        device: &wgpu::Device,
        texture_layout: &wgpu::BindGroupLayout,
        material_layout: &wgpu::BindGroupLayout,
        environment_layout: &wgpu::BindGroupLayout,
    ) -> Self {
        let shader = Self::shader(device);
        Self::with_state(
            device,
            &shader,
            DEPTH_FORMAT,
            texture_layout,
            material_layout,
            environment_layout,
            wgpu::FrontFace::Ccw,
            false,
            true,
        )
    }

    /// Bind the shared shadow texture once per pipeline lifetime.
    pub fn bind_lighting_visibility(
        &mut self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
        visibility: &super::lighting_visibility::StaticVisibility,
        key: (u64, u32, u64),
    ) {
        if self.lighting_visibility_bound == Some(key) {
            return;
        }
        self.lights_bind_group = dynamic_lights_binding(
            device,
            &self.programs.lights_layout,
            &self.lights_buffer,
            view,
            &self.lights_sampler,
            visibility,
        );
        self.lighting_visibility_bound = Some(key);
    }

    /// Uploads only changed light state, including transitions to an empty set.
    pub fn update_light_uniform(&mut self, queue: &wgpu::Queue, uniform: &BeamUniform) {
        if self.uploaded_lights.as_deref() != Some(uniform) {
            queue.write_buffer(&self.lights_buffer, 0, bytemuck::bytes_of(uniform));
            *self
                .uploaded_lights
                .get_or_insert_with(|| Box::new(*uniform))
                .as_mut() = *uniform;
        }
    }

    /// The colour target format these pipelines' fragment state was built for.
    #[must_use]
    pub fn format(&self) -> wgpu::TextureFormat {
        self.programs.format
    }

    /// The pipeline one material pass submits through.
    fn prop_pipeline_for(&self, pass: BatchPass, emission: bool) -> &wgpu::RenderPipeline {
        let index = match (pass, emission) {
            (BatchPass::Opaque, false) => 0,
            (BatchPass::Cutout, false) => 1,
            (BatchPass::Translucent, false) => 2,
            (BatchPass::Opaque, true) => 3,
            (BatchPass::Translucent, true) => 4,
            (BatchPass::Cutout, true) => 5,
        };
        self.programs
            .instanced
            .as_ref()
            .and_then(|pipelines| pipelines.passes.get(index))
            .unwrap_or(&self.programs.opaque)
    }

    fn rigid_pipeline_for(
        &self,
        pass: BatchPass,
        emission: bool,
        double_sided: bool,
        reflected: Option<bool>,
    ) -> &wgpu::RenderPipeline {
        let index = match (entity_cull_mode(pass, double_sided, reflected), emission) {
            (EntityCullMode::Regular, false) => Some(0),
            (EntityCullMode::Regular, true) => Some(1),
            (EntityCullMode::Reflected, false) => Some(2),
            (EntityCullMode::Reflected, true) => Some(3),
            (EntityCullMode::TwoSided, _) if pass == BatchPass::Opaque => {
                if let Some(pipelines) = &self.programs.instanced {
                    return self.two_sided(&pipelines.rigid, emission);
                }
                None
            }
            (EntityCullMode::TwoSided, _) => None,
        };
        index
            .and_then(|slot| {
                self.programs
                    .instanced
                    .as_ref()
                    .and_then(|pipelines| pipelines.entities.get(slot))
            })
            .unwrap_or_else(|| self.prop_pipeline_for(pass, emission))
    }

    fn two_sided<'a>(
        &self,
        models: &'a TwoSidedPipelines,
        emission: bool,
    ) -> &'a wgpu::RenderPipeline {
        if emission {
            return &models.emission;
        }
        if self.path_views[0] != self.path_fallback
            && let Some(resolved) = &models.resolved
        {
            return resolved;
        }
        &models.opaque
    }

    pub(super) fn local_architecture(&self) -> bool {
        #[cfg(feature = "visual-diagnostics")]
        if !self.visual_diagnostic.is_final() {
            return false;
        }
        self.local_atlas && self.path_views[0] != self.path_fallback
    }

    fn architecture_pipeline(
        &self,
        pass: BatchPass,
        cutaway: bool,
        emission: bool,
    ) -> &wgpu::RenderPipeline {
        if emission {
            return self.emission_pipeline_for(pass);
        }
        if cutaway {
            return self.pipeline_for(pass);
        }
        if self.local_architecture() {
            let models = &self.programs.models;
            let local = match pass {
                BatchPass::Opaque => models.local_atlas.as_ref(),
                BatchPass::Translucent => models.local_blend.as_ref(),
                BatchPass::Cutout => None,
            };
            if let Some(program) = local {
                return program;
            }
        }
        // Gameplay architecture shares the two-sided opaque model layout.
        if pass == BatchPass::Opaque {
            self.two_sided(&self.programs.models.two_sided, false)
        } else {
            self.pipeline_for(pass)
        }
    }

    fn pipeline_for(&self, pass: BatchPass) -> &wgpu::RenderPipeline {
        match pass {
            BatchPass::Opaque => &self.programs.opaque,
            BatchPass::Cutout => &self.programs.cutout,
            BatchPass::Translucent => &self.programs.translucent,
        }
    }

    /// The emissive-pass pipeline matching one material pass.
    fn emission_pipeline_for(&self, pass: BatchPass) -> &wgpu::RenderPipeline {
        match pass {
            BatchPass::Cutout => &self.programs.emission_cutout,
            BatchPass::Opaque => &self.programs.emission,
            BatchPass::Translucent => &self.programs.emission_blend,
        }
    }

    /// Selects sidedness only for opaque entity materials with a safe transform.
    fn entity_pipeline_for(
        &self,
        pass: BatchPass,
        emission: bool,
        double_sided: bool,
        reflected: Option<bool>,
    ) -> &wgpu::RenderPipeline {
        match entity_cull_mode(pass, double_sided, reflected) {
            EntityCullMode::Regular if emission => &self.programs.models.emission_culled,
            EntityCullMode::Regular => &self.programs.models.opaque_culled,
            EntityCullMode::Reflected if emission => {
                &self.programs.models.emission_culled_reflected
            }
            EntityCullMode::Reflected => &self.programs.models.opaque_culled_reflected,
            EntityCullMode::TwoSided if matches!(pass, BatchPass::Opaque) && emission => {
                &self.programs.models.two_sided.emission
            }
            EntityCullMode::TwoSided if matches!(pass, BatchPass::Opaque) => {
                self.two_sided(&self.programs.models.two_sided, false)
            }
            EntityCullMode::TwoSided if emission => self.emission_pipeline_for(pass),
            EntityCullMode::TwoSided => self.pipeline_for(pass),
        }
    }

    /// Uploads the frame's corrected view-projection and eye position when they
    /// changed.
    ///
    /// Both are one uniform, so a moved camera updates the whole value; the
    /// comparison is by the packed uniform, which keeps a still camera's frame
    /// from touching the buffer at all. See [`camera_uniform_changed`].
    pub fn upload_camera(&mut self, queue: &wgpu::Queue, camera: CameraUniform) {
        #[cfg(feature = "visual-diagnostics")]
        let uniform = camera.with_visual_diagnostic(self.visual_diagnostic);
        #[cfg(not(feature = "visual-diagnostics"))]
        let uniform = camera;
        if !camera_uniform_changed(self.uploaded, uniform) {
            return;
        }
        queue.write_buffer(&self.camera_buffer, 0, bytemuck::bytes_of(&uniform));
        self.uploaded = Some(uniform);
    }

    /// Selects a development view for this pipeline's next camera upload.
    #[cfg(feature = "visual-diagnostics")]
    pub const fn set_visual_diagnostic(&mut self, mode: super::diagnostics::VisualDiagnosticMode) {
        self.visual_diagnostic = mode;
    }

    /// The exact selector last uploaded to this pipeline's camera binding.
    #[cfg(feature = "visual-diagnostics")]
    #[must_use]
    pub fn uploaded_visual_selector(&self) -> Option<f32> {
        self.uploaded.map(|uniform| uniform.view_mode)
    }
}

pub(super) fn create_dynamic_lights_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
) -> (wgpu::Buffer, wgpu::BindGroup, wgpu::Sampler) {
    let lights_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("places-wgpu-world-lights"),
        size: BEAM_UNIFORM_SIZE,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let fallback = super::flashlight::depth_texture(device, 1);
    let fallback_view = fallback.create_view(&wgpu::TextureViewDescriptor::default());
    let lights_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("places-flashlight-shadow-sampler"),
        compare: Some(wgpu::CompareFunction::LessEqual),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let visibility = super::lighting_visibility::StaticVisibility::new(device);
    let lights_bind_group = dynamic_lights_binding(
        device,
        layout,
        &lights_buffer,
        &fallback_view,
        &lights_sampler,
        &visibility,
    );
    (lights_buffer, lights_bind_group, lights_sampler)
}

pub(super) fn dynamic_lights_binding(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
    shadow: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    visibility: &super::lighting_visibility::StaticVisibility,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("places-wgpu-world-lights-binding"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(shadow),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: visibility.scene.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: visibility.rigid.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: visibility.posed.nodes.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: visibility.posed.triangles.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: visibility.instances.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 9,
                resource: visibility.posed.materials.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: visibility.posed.ambient.output.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 16,
                resource: visibility.live.entity_lobes.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 10,
                resource: visibility.live.lights.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 11,
                resource: visibility.live.clusters.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 12,
                resource: wgpu::BindingResource::TextureView(&visibility.live.depth),
            },
            wgpu::BindGroupEntry {
                binding: 13,
                resource: wgpu::BindingResource::TextureView(&visibility.live.volume.pool),
            },
            wgpu::BindGroupEntry {
                binding: 14,
                resource: visibility.live.volume.info.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 15,
                resource: wgpu::BindingResource::Sampler(&visibility.live.volume.sampler),
            },
        ],
    })
}

/// Scratch rebuilt before each view's first pass, including captures.
/// Record only box visibility. Materials, opacity, exclusions and ordering
/// are still decided by each draw pass. Shadows and tools bypass this list.
#[derive(Default)]
pub(super) struct ViewVisibility {
    world: Vec<bool>,
    props: Vec<bool>,
    dynamic: Vec<bool>,
    rigid: Vec<VisibleInstances>,
    characters: Vec<bool>,
}

impl ViewVisibility {
    pub(super) fn prepare(
        &mut self,
        frame: &WorldFrame,
        world: Option<&WgpuWorldGeometry>,
        props: Option<&super::props::WgpuProps>,
        dynamic: Option<&super::dynamic::WgpuDynamic>,
        characters: Option<&super::character::WgpuCharacters>,
    ) {
        self.world.clear();
        self.props.clear();
        self.dynamic.clear();
        self.characters.clear();
        if let Some(geometry) = world {
            self.world.extend(
                geometry
                    .draws
                    .iter()
                    .map(|draw| frame.visible(&draw.bounds)),
            );
        }
        if let Some(models) = props {
            self.props.extend(
                models
                    .draws()
                    .iter()
                    .map(|draw| frame.visible(&draw.bounds)),
            );
        }
        if let Some(objects) = dynamic {
            self.dynamic.extend((0..objects.object_count()).map(|i| {
                objects
                    .world_bounds(i)
                    .is_some_and(|bounds| frame.visible(&bounds))
            }));
            self.rigid
                .resize_with(objects.groups().len(), VisibleInstances::default);
            for (visible, group) in self.rigid.iter_mut().zip(objects.groups()) {
                visible.prepare(&group.objects, |i| self.dynamic.get(i) == Some(&true));
            }
        }
        if let Some(actors) = characters {
            self.characters
                .extend((0..actors.character_count()).map(|i| {
                    actors
                        .world_bounds(i)
                        .is_some_and(|bounds| frame.visible(&bounds))
                }));
        }
    }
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

impl WorldEncodeInputs<'_> {
    fn rigid_runs<'v>(
        &'v self,
        dynamic: &super::dynamic::WgpuDynamic,
        index: usize,
        objects: &[usize],
        scratch: &'v mut VisibleInstances,
    ) -> &'v VisibleInstances {
        // Shadow and tool views do not share the eye's frustum.
        self.visibility
            .filter(|_| self.cull)
            .and_then(|view| view.rigid.get(index))
            .unwrap_or_else(|| {
                scratch.prepare(objects, |slot| {
                    dynamic
                        .world_bounds(slot)
                        .is_some_and(|bounds| !self.cull || self.frame.visible(&bounds))
                });
                scratch
            })
    }

    fn visible(
        &self,
        bounds: &Aabb,
        cached: impl FnOnce(&ViewVisibility) -> Option<&bool>,
    ) -> bool {
        !self.cull
            || self
                .visibility
                .and_then(cached)
                .copied()
                .unwrap_or_else(|| self.frame.visible(bounds))
    }
}

/// Keep the exact view and geometry with their draw order. Borrowing the
/// scratch prevents another view from replacing it between passes.
pub(super) struct PreparedTransparency<'a> {
    inputs: WorldEncodeInputs<'a>,
    items: std::cell::RefMut<'a, Vec<TransparentEntry>>,
    resolved_sheet: Option<(u32, MaterialIndex)>,
}

impl PreparedTransparency<'_> {
    /// One horizontal sheet has a single world position per covered pixel.
    /// Give that sheet the last write in the unblended receiver pass only.
    /// Other layers retain the checked, forward fallback at intersections.
    pub(super) fn resolve_layers(
        &mut self,
        water: bool,
        encode: impl FnOnce(&Self) -> wgpu::LoadOp<f32>,
    ) {
        let draws = &self.inputs.geometry.draws;
        let sheet = |entry: &TransparentEntry| {
            let TransparentItem::World(index) = entry.item else {
                return None;
            };
            draws.get(usize::try_from(index).ok()?)?.water_sheet()
        };
        let chosen = if water && !self.inputs.geometry.editor_cutaway {
            self.items.iter().rev().find_map(sheet)
        } else {
            None
        };
        let Some(key) = chosen else {
            let _ = encode(self);
            return;
        };
        let preferred = |item: &TransparentEntry| sheet(item) == Some(key);
        let reorder = !self.items.is_sorted_by_key(preferred);
        if reorder {
            self.items.sort_unstable_by(|a, b| {
                preferred(a)
                    .cmp(&preferred(b))
                    .then_with(|| transparency_order(a, b))
            });
        }
        if matches!(encode(self), wgpu::LoadOp::Load) {
            self.resolved_sheet = Some(key);
        }
        if reorder {
            sort_transparency(&mut self.items);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn has_non_water(&self) -> bool {
        self.items.iter().any(|entry| match entry.item {
            TransparentItem::World(index) => usize::try_from(index)
                .ok()
                .and_then(|i| self.inputs.geometry.draws.get(i))
                .is_none_or(|draw| !draw.water_only),
            TransparentItem::Prop(_)
            | TransparentItem::Dynamic(_)
            | TransparentItem::Character(_) => true,
        })
    }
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

    /// The receiver, scene and emission passes share one order across all families.
    /// Animated BLEND triangles join the global order; other families retain
    /// their existing spatial ranges. Intersecting triangles still need splitting.
    pub(super) fn prepare_transparency<'a>(
        &'a self,
        inputs: WorldEncodeInputs<'a>,
    ) -> PreparedTransparency<'a> {
        let mut items = self.transparent_scratch.borrow_mut();
        Self::transparent_items(inputs, &mut items, self.programs.format == DEPTH_FORMAT);
        // Depth writes only need coverage. Shadow entries include whole posed
        // submeshes, never the per-triangle spans used by the colour order.
        if self.programs.format != DEPTH_FORMAT {
            sort_transparency(&mut items);
            coalesce_character_triangles(&mut items);
        }
        PreparedTransparency {
            inputs,
            items,
            resolved_sheet: None,
        }
    }

    pub(super) fn encode_prepared_transparency<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        prepared: &PreparedTransparency<'a>,
        refraction: bool,
    ) -> WorldDrawTotals {
        let inputs = WorldEncodeInputs {
            refraction,
            ..prepared.inputs
        };
        self.encode_transparent_items(pass, inputs, prepared, false)
    }

    fn encode_transparent_items<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        prepared: &PreparedTransparency<'a>,
        emission_only: bool,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        // Each run borrows the sorted stream in place. Family-local slot numbers
        // never cross a pipeline family boundary, and no draw changes position.
        for run in prepared
            .items
            .chunk_by(|a, b| std::mem::discriminant(&a.item) == std::mem::discriminant(&b.item))
        {
            let Some(first) = run.first() else { continue };
            match first.item {
                TransparentItem::World(_) => totals.absorb(self.encode_class(
                    pass,
                    inputs,
                    run.iter().filter_map(|entry| {
                        if let TransparentItem::World(index) = entry.item {
                            Some(index)
                        } else {
                            None
                        }
                    }),
                    BatchPass::Translucent,
                    emission_only,
                    prepared.resolved_sheet.filter(|_| !emission_only),
                )),
                TransparentItem::Prop(_) => {
                    if let Some(props) = inputs.props {
                        totals.absorb(self.encode_props(
                            pass,
                            inputs,
                            props,
                            emission_only,
                            BatchPass::Translucent,
                            Some(run),
                        ));
                    }
                }
                TransparentItem::Dynamic(_) => {
                    if let Some(dynamic) = inputs.dynamic {
                        totals.absorb(self.encode_dynamic(
                            pass,
                            inputs,
                            dynamic,
                            emission_only,
                            BatchPass::Translucent,
                            Some(run),
                        ));
                    }
                }
                TransparentItem::Character(_) => {
                    let Some(characters) = inputs.characters else {
                        continue;
                    };
                    self.bind_character_state(
                        pass,
                        emission_only,
                        BatchPass::Translucent,
                        inputs.refraction,
                    );
                    for entry in run {
                        if let TransparentItem::Character(selection) = entry.item {
                            totals.absorb(self.encode_character_submeshes(
                                pass,
                                inputs,
                                characters,
                                selection,
                                self.character_pass(inputs.handheld, emission_only),
                                BatchPass::Translucent,
                            ));
                        }
                    }
                }
            }
        }
        totals
    }

    fn transparent_items(
        inputs: WorldEncodeInputs<'_>,
        items: &mut Vec<TransparentEntry>,
        shadow: bool,
    ) {
        items.clear();
        let push = |target: &mut Vec<TransparentEntry>, item, centre| {
            target.push(TransparentEntry {
                item,
                distance: glam::Vec3::from_array(centre).distance_squared(inputs.frame.eye),
                ordinal: target.len(),
            });
        };
        // The shared stable sort already orders every family. Collect each in
        // packed/scene order so ties stay unchanged without sorting subsets.
        for index in inputs
            .geometry
            .pass_indices
            .for_pass(BatchPass::Translucent)
        {
            if let Ok(slot) = usize::try_from(*index)
                && let Some(draw) = inputs.geometry.draws.get(slot)
                && draw.index_count > 0
                && inputs.visible(&draw.bounds, |v| v.world.get(slot))
                && !inputs.capture_plane.is_some_and(|plane| {
                    inputs
                        .materials
                        .slot_for_draw(slot)
                        .and_then(|material| inputs.materials.material_plane(material))
                        == Some(plane)
                })
            {
                push(items, TransparentItem::World(*index), draw.bounds.centre());
            }
        }
        if let Some(props) = inputs.props {
            for (index, draw) in props.draws().iter().enumerate().filter(|(index, draw)| {
                draw.pass == BatchPass::Translucent
                    && draw.index_count > 0
                    && inputs.visible(&draw.bounds, |v| v.props.get(*index))
            }) {
                push(items, TransparentItem::Prop(index), draw.bounds.centre());
            }
        }
        if let Some(dynamic) = inputs.dynamic {
            for index in 0..dynamic.object_count() {
                if (0..dynamic.submesh_count(index)).any(|submesh| {
                    dynamic.submesh_pass(index, submesh) == Some(BatchPass::Translucent)
                }) && let Some(bounds) = dynamic.world_bounds(index)
                    && inputs.visible(&bounds, |v| v.dynamic.get(index))
                {
                    push(items, TransparentItem::Dynamic(index), bounds.centre());
                }
            }
        }
        if let Some(characters) = inputs.characters {
            for index in (0..characters.character_count())
                .filter(|index| characters.has_submesh_pass(*index, BatchPass::Translucent))
            {
                if let Some(bounds) = characters.world_bounds(index)
                    && inputs.visible(&bounds, |v| v.characters.get(index))
                {
                    if shadow {
                        items.push(TransparentEntry {
                            item: TransparentItem::Character(CharacterDraw {
                                character: index,
                                span: None,
                            }),
                            distance: glam::Vec3::from_array(bounds.centre())
                                .distance_squared(inputs.frame.eye),
                            ordinal: items.len(),
                        });
                        continue;
                    }
                    for (span, distance) in characters.transparent_spans(index) {
                        // Keys already describe the posed triangle in this view.
                        items.push(TransparentEntry {
                            item: TransparentItem::Character(CharacterDraw {
                                character: index,
                                span: Some(span),
                            }),
                            distance,
                            ordinal: items.len(),
                        });
                    }
                }
            }
            if !shadow {
                for (character, span, distance) in characters.batch_spans() {
                    items.push(TransparentEntry {
                        item: TransparentItem::Character(CharacterDraw {
                            character,
                            span: Some(span),
                        }),
                        distance,
                        ordinal: items.len(),
                    });
                }
            }
        }
    }

    /// Actual retained CPU ordering capacity for native memory receipts.
    #[cfg(feature = "visual-diagnostics")]
    pub fn transparency_scratch_bytes(&self) -> usize {
        self.transparent_scratch
            .borrow()
            .capacity()
            .saturating_mul(std::mem::size_of::<TransparentEntry>())
    }

    /// Releases map-sized scratch while keeping GPU pipeline objects reusable.
    pub fn release_frame_scratch(&mut self) {
        *self.transparent_scratch.get_mut() = Vec::new();
    }

    /// Encodes the opaque extras spliced after the static opaque class, in the
    /// reference body order: props, then dynamic objects, then characters.
    fn encode_extra_class<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        emission_only: bool,
        wanted: BatchPass,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        if let Some(props) = inputs.props {
            totals.absorb(self.encode_props(pass, inputs, props, emission_only, wanted, None));
        }
        if let Some(dynamic) = inputs.dynamic {
            totals.absorb(self.encode_dynamic(pass, inputs, dynamic, emission_only, wanted, None));
        }
        if let Some(characters) = inputs.characters {
            totals.absorb(self.encode_characters(pass, inputs, characters, emission_only, wanted));
        }
        totals
    }

    /// Select the dynamic pipeline for the material's alpha class and pass.
    /// Each instance binds its placement and the same live environment as the world.
    fn bind_dynamic_pipeline<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        dynamic: &'a super::dynamic::WgpuDynamic,
        object_part: (usize, usize),
        state: (BatchPass, bool),
        group: Option<&'a super::dynamic::RigidInstanceGroup>,
    ) {
        let (object, submesh) = object_part;
        let (wanted, emission_only) = state;
        if let Some(instances) = group {
            pass.set_pipeline(self.rigid_pipeline_for(
                wanted,
                emission_only,
                dynamic.submesh_double_sided(object, submesh),
                dynamic.culling_reflected(object),
            ));
            pass.set_bind_group(5, &instances.instances.binding, &[]);
        } else {
            pass.set_pipeline(self.entity_pipeline_for(
                wanted,
                emission_only,
                dynamic.submesh_double_sided(object, submesh),
                dynamic.culling_reflected(object),
            ));
        }
    }

    /// The first-person pair shares ordinary material/light response, but owns
    /// a separate depth pass and never submits world or capture geometry.
    pub fn encode_view_tool<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        dynamic: &'a super::dynamic::WgpuDynamic,
    ) -> WorldDrawTotals {
        let mut totals = self.encode_dynamic(pass, inputs, dynamic, false, BatchPass::Opaque, None);
        totals.absorb(self.encode_dynamic(pass, inputs, dynamic, false, BatchPass::Cutout, None));
        // Only the map-granted tool view draws arms, using its private depth.
        let Some(characters) = inputs.characters else {
            return totals;
        };
        let Some(character) = characters.view_arm_character() else {
            return totals;
        };
        for wanted in [BatchPass::Opaque, BatchPass::Cutout] {
            if characters.has_submesh_pass(character, wanted) {
                self.bind_character_state(pass, false, wanted, inputs.refraction);
                totals.absorb(self.encode_character_submeshes(
                    pass,
                    WorldEncodeInputs {
                        cull: false,
                        ..inputs
                    },
                    characters,
                    CharacterDraw {
                        character,
                        span: None,
                    },
                    CharacterPass::FirstPerson,
                    wanted,
                ));
            }
        }
        totals
    }

    fn encode_dynamic<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        dynamic: &'a super::dynamic::WgpuDynamic,
        emission_only: bool,
        wanted: BatchPass,
        selected: Option<&[TransparentEntry]>,
    ) -> WorldDrawTotals {
        let _work = crate::engine::perf::workload::span("encode_dynamic", dynamic.object_count());
        let mut totals = WorldDrawTotals::default();
        pass.set_pipeline(if emission_only {
            self.emission_pipeline_for(wanted)
        } else {
            self.pipeline_for(wanted)
        });
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        let (mut bound_texture, mut bound_material) = (None, None);
        let mut scratch = VisibleInstances::default();
        for slot in selected_slots(selected, dynamic.object_count()) {
            let Some(submission) = dynamic.submission(slot) else {
                continue;
            };
            let object = submission.object;
            if self.programs.format == DEPTH_FORMAT && !dynamic.occludes(object) {
                continue;
            }
            let visible = if let Some((index, group)) = submission.group {
                if wanted != BatchPass::Opaque && specialized_instances() {
                    continue;
                }
                let runs = inputs.rigid_runs(dynamic, index, &group.objects, &mut scratch);
                if runs.count == 0 {
                    continue;
                }
                Some(runs)
            } else {
                if !inputs.visible(&submission.bounds, |v| v.dynamic.get(object)) {
                    continue;
                }
                None
            };
            pass.set_bind_group(3, submission.environment, &[]);
            let mut geometry_bound = false;
            let before_draws = totals.draw_calls;
            for submesh in 0..dynamic.submesh_count(object) {
                if dynamic.submesh_pass(object, submesh) != Some(wanted) {
                    continue;
                }
                if emission_only
                    && wanted != BatchPass::Translucent
                    && !dynamic.submesh_emissive(object, submesh)
                {
                    continue;
                }
                self.bind_dynamic_pipeline(
                    pass,
                    dynamic,
                    (object, submesh),
                    (wanted, emission_only),
                    submission.group.map(|(_, group)| group),
                );
                totals.emissive_visible |= dynamic.submesh_emissive(object, submesh);
                let Some(material_slot) = dynamic.material_slot(object, submesh) else {
                    continue;
                };
                if bound_material != Some(material_slot) {
                    let Some(material) = dynamic.material(material_slot) else {
                        continue;
                    };
                    pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
                    totals.material_binds = totals.material_binds.saturating_add(1);
                    bound_material = Some(material_slot);
                }
                let Some(texture) = dynamic.submesh_texture(object, submesh) else {
                    continue;
                };
                let binding = texture.bind_group(inputs.filtering);
                if bound_texture != Some(binding) {
                    pass.set_bind_group(1, binding, &[]);
                    totals.texture_binds = totals.texture_binds.saturating_add(1);
                    bound_texture = Some(binding);
                }
                let Some(indices) =
                    bind_rigid_geometry(pass, dynamic, (object, submesh), !geometry_bound)
                else {
                    continue;
                };
                geometry_bound = true;
                if let Some(runs) = visible {
                    totals.absorb(runs.encode(pass, indices));
                } else {
                    totals.visible_indices = totals.visible_indices.saturating_add(indices.len());
                    pass.draw_indexed(indices, 0, 0..1);
                    totals.draw_calls = totals.draw_calls.saturating_add(1);
                    totals.visible_batches = totals.visible_batches.saturating_add(1);
                }
            }
            let visible_instances = visible.map_or(1, |runs| runs.count);
            totals.record_object_vertices(
                before_draws,
                dynamic
                    .object_vertex_count(object)
                    .saturating_mul(visible_instances),
            );
        }
        totals.dynamic_draws = totals.draw_calls;
        totals
    }

    fn character_pass(&self, handheld: bool, emission_only: bool) -> CharacterPass {
        if self.programs.format == DEPTH_FORMAT {
            if handheld {
                CharacterPass::FlashlightShadow
            } else {
                CharacterPass::Shadow
            }
        } else if emission_only {
            CharacterPass::Emission
        } else {
            CharacterPass::Surface
        }
    }

    /// Encodes the frame's character submeshes of one pass.
    ///
    /// One draw per character per primitive, culled by the character's
    /// world-space bounds. Each character binds its own group-3 environment,
    /// which carries the placement matrix and the instance opacity; its vertex
    /// buffer already holds the CPU-skinned model-space pose, so the shader
    /// path is exactly the prop path. `emission_only` is the emissive pass, and
    /// `wanted` filters the submesh's actual opaque/cutout alpha class; the translucent pass
    /// enters through [`Self::encode_transparency`].
    fn encode_characters<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        characters: &'a super::character::WgpuCharacters,
        emission_only: bool,
        wanted: BatchPass,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        self.bind_character_state(pass, emission_only, wanted, inputs.refraction);
        let kind = self.character_pass(inputs.handheld, emission_only);
        for character in 0..characters.character_count() {
            totals.absorb(self.encode_character_submeshes(
                pass,
                inputs,
                characters,
                CharacterDraw {
                    character,
                    span: None,
                },
                kind,
                wanted,
            ));
        }
        totals
    }

    /// Binds the character pass's pipeline and its frame-level groups.
    fn bind_character_state<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        emission_only: bool,
        wanted: BatchPass,
        water: bool,
    ) {
        if emission_only {
            pass.set_pipeline(self.emission_pipeline_for(wanted));
        } else {
            pass.set_pipeline(self.pipeline_for(wanted));
        }
        self.bind_camera(pass, water);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
    }

    fn character_pipeline_for(
        &self,
        characters: &super::character::WgpuCharacters,
        part: (usize, usize),
        state: (BatchPass, bool),
    ) -> &wgpu::RenderPipeline {
        let (character, submesh) = part;
        let (wanted, emission) = state;
        let sided = characters.submesh_double_sided(character, submesh);
        let reflected = characters.culling_reflected(character);
        self.entity_pipeline_for(wanted, emission, sided, reflected)
    }

    /// Encodes one character's submeshes of one pass.
    ///
    /// Each primitive selects its material-sidedness pipeline; frame-level
    /// camera and light groups were bound by the caller.
    fn encode_character_submeshes<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        characters: &'a super::character::WgpuCharacters,
        selection: CharacterDraw,
        kind: CharacterPass,
        wanted: BatchPass,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        let emission_only = kind == CharacterPass::Emission;
        if let Some(span) = selection.span.filter(|span| span.batch.is_some()) {
            return self.encode_character_blend_batch(
                pass,
                inputs,
                characters,
                (selection.character, span),
                emission_only,
            );
        }
        let character = selection.character;
        let Some(bounds) = characters.world_bounds(character) else {
            return totals;
        };
        if !inputs.visible(&bounds, |v| v.characters.get(character)) {
            return totals;
        }
        let Some(environment) = characters.environment(character) else {
            return totals;
        };
        pass.set_bind_group(3, environment, &[]);
        let mut bound_texture: Option<usize> = None;
        let mut bound_material: Option<usize> = None;
        let mut bound_geometry: Option<usize> = None;
        let range = selection.span.map_or_else(
            || 0..characters.submesh_count(character),
            |span| span.submesh..span.submesh.saturating_add(1),
        );
        for submesh in range {
            if characters.submesh_pass(character, submesh) != Some(wanted) {
                continue;
            }
            if emission_only
                && wanted != BatchPass::Translucent
                && !characters.submesh_emissive(character, submesh)
            {
                continue;
            }
            let Some((vertex_buffer, index_buffer, first_index, index_count)) =
                selection.span.map_or_else(
                    || characters.geometry(character, submesh, kind),
                    |span| {
                        characters
                            .transparent_geometry(character)
                            .map(|(vertices, indices)| {
                                (vertices, indices, span.first_index, span.index_count)
                            })
                    },
                )
            else {
                continue;
            };
            pass.set_pipeline(self.character_pipeline_for(
                characters,
                (character, submesh),
                (wanted, emission_only),
            ));
            totals.emissive_visible |= characters.submesh_emissive(character, submesh);
            let Some(material_slot) = characters.material_slot(character, submesh) else {
                continue;
            };
            if bound_material != Some(material_slot) {
                let Some(material) = characters.material(material_slot) else {
                    continue;
                };
                pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
                totals.material_binds = totals.material_binds.saturating_add(1);
                bound_material = Some(material_slot);
            }
            if bound_texture != Some(material_slot) {
                let Some(texture) = characters.submesh_texture(character, submesh) else {
                    continue;
                };
                pass.set_bind_group(1, texture.bind_group(inputs.filtering), &[]);
                totals.texture_binds = totals.texture_binds.saturating_add(1);
                bound_texture = Some(material_slot);
            }
            if bound_geometry != Some(character) {
                pass.set_vertex_buffer(0, vertex_buffer.slice(..));
                pass.set_index_buffer(index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                bound_geometry = Some(character);
            }
            let Some(end) = first_index.checked_add(index_count) else {
                continue;
            };
            pass.draw_indexed(first_index..end, 0, 0..1);
            totals.visible_indices = totals
                .visible_indices
                .saturating_add(usize::try_from(index_count).unwrap_or(usize::MAX));
            totals.draw_calls = totals.draw_calls.saturating_add(1);
            totals.visible_batches = totals.visible_batches.saturating_add(1);
        }
        // Split runs still represent one visible character, not a new copy of
        // all its vertices for every material/overlap boundary.
        if selection.span.is_none_or(|span| span.first_index == 0) {
            totals.record_object_vertices(0, characters.character_vertex_count(character));
        }
        totals
    }

    fn encode_character_blend_batch<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        characters: &'a super::character::WgpuCharacters,
        selected: (usize, super::character_transparency::CharacterSpan),
        emission: bool,
    ) -> WorldDrawTotals {
        let (character, span) = selected;
        let mut totals = WorldDrawTotals::default();
        let Some(batch) = span.batch.and_then(|slot| characters.blend_batch(slot)) else {
            return totals;
        };
        let Some(pipeline) = self
            .programs
            .character_blend
            .get()
            .and_then(Option::as_ref)
            .and_then(|pipelines| pipelines.get(usize::from(emission)))
        else {
            return totals;
        };
        let (Some(material), Some(texture)) = (
            characters
                .material_slot(character, 0)
                .and_then(|slot| characters.material(slot)),
            characters.submesh_texture(character, 0),
        ) else {
            return totals;
        };
        let Some(end) = span.first_index.checked_add(span.index_count) else {
            return totals;
        };
        pass.set_pipeline(pipeline);
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(1, texture.bind_group(inputs.filtering), &[]);
        pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
        pass.set_bind_group(3, &batch.binding, &[]);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        pass.set_vertex_buffer(0, batch.vertices.slice(..));
        pass.set_vertex_buffer(1, batch.attributes.slice(..));
        pass.set_index_buffer(batch.indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(span.first_index..end, 0, 0..1);
        totals.draw_calls = 1;
        totals.visible_batches = 1;
        totals.texture_binds = 1;
        totals.material_binds = 1;
        totals.visible_indices = usize::try_from(span.index_count).unwrap_or(usize::MAX);
        totals.emissive_visible = batch.emissive;
        if span.first_index == 0 {
            totals.visible_vertices = batch.visible_vertices;
        }
        totals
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

    /// Encodes the frame's prop draws.
    ///
    /// One draw per submesh, culled by its conservative draw bounds, with the prop's own
    /// clamped sheet on group 1 and its plain `(sheet, emission, alpha)`
    /// material on group 2. `emission_only` is the emissive pass: only submeshes
    /// whose material emits are submitted. A submesh whose glTF material is
    /// alpha-masked switches to the cutout pipeline; everything else stays
    /// opaque.
    fn encode_props<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        props: &'a super::props::WgpuProps,
        emission_only: bool,
        wanted: BatchPass,
        selected: Option<&[TransparentEntry]>,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        let mut bound_pipeline: Option<(BatchPass, bool)> = None;
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(3, inputs.environment, &[]);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        let mut bound_chunk: Option<usize> = None;
        let mut bound_texture: Option<usize> = None;
        let mut bound_material: Option<usize> = None;
        let draws = props.draws();
        let slots = selected_slots(selected, draws.len());
        for (index, draw) in slots
            .filter_map(|index| draws.get(index).map(|draw| (index, draw)))
            .filter(|(_, draw)| draw.pass == wanted)
        {
            if draw.index_count == 0 {
                continue;
            }
            if self.programs.format == DEPTH_FORMAT && !draw.casts_shadow {
                continue;
            }
            let emissive = props
                .material(draw.material)
                .is_some_and(super::material::GpuMaterial::is_emissive);
            if emission_only && wanted != BatchPass::Translucent && !emissive {
                continue;
            }
            if !inputs.visible(&draw.bounds, |v| v.props.get(index)) {
                continue;
            }
            let Some(chunk) = props.chunk(draw.chunk) else {
                continue;
            };
            let instanced = chunk.shared.is_some();
            if bound_pipeline != Some((draw.pass, instanced)) {
                if instanced {
                    pass.set_pipeline(self.prop_pipeline_for(draw.pass, emission_only));
                } else {
                    pass.set_pipeline(self.entity_pipeline_for(
                        draw.pass,
                        emission_only,
                        true,
                        None,
                    ));
                }
                bound_pipeline = Some((draw.pass, instanced));
                bound_chunk = None;
                bound_texture = None;
                bound_material = None;
            }
            totals.emissive_visible |= emissive;
            if bound_material != Some(draw.material) {
                let Some(material) = props.material(draw.material) else {
                    continue;
                };
                pass.set_bind_group(2, material.bind_group(inputs.filtering), &[]);
                totals.material_binds = totals.material_binds.saturating_add(1);
                bound_material = Some(draw.material);
            }
            if bound_texture != Some(draw.texture) {
                let Some(texture) = props.texture(draw.texture) else {
                    continue;
                };
                pass.set_bind_group(1, texture.bind_group(inputs.filtering), &[]);
                totals.texture_binds = totals.texture_binds.saturating_add(1);
                bound_texture = Some(draw.texture);
            }
            if bound_chunk != Some(draw.chunk) {
                pass.set_vertex_buffer(0, chunk.vertex_buffer.slice(..));
                pass.set_index_buffer(chunk.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                if let Some(shared) = &chunk.shared {
                    pass.set_bind_group(5, &shared.binding, &[]);
                }
                bound_chunk = Some(draw.chunk);
            }
            totals.absorb(encode_prop_runs(pass, inputs, chunk, draw));
        }
        totals
    }

    /// Encodes one pass's surviving draws.
    fn encode_class<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        inputs: WorldEncodeInputs<'a>,
        indices: impl Iterator<Item = u32>,
        pass_kind: BatchPass,
        emission_only: bool,
        resolved_sheet: Option<(u32, MaterialIndex)>,
    ) -> WorldDrawTotals {
        let mut draws = indices.peekable();
        if draws.peek().is_none() {
            return WorldDrawTotals::default();
        }
        let geometry = inputs.geometry;
        let materials = inputs.materials;
        let textures = inputs.textures;
        let filtering = inputs.filtering;
        let mut totals = WorldDrawTotals::default();
        let ordinary =
            self.architecture_pipeline(pass_kind, geometry.editor_cutaway, emission_only);
        pass.set_pipeline(ordinary);
        let sheet = resolved_sheet.zip(self.programs.models.water_sheet.as_ref());
        let mut using_sheet = false;
        self.bind_camera(pass, inputs.refraction);
        pass.set_bind_group(3, inputs.environment, &[]);
        pass.set_bind_group(4, &self.lights_bind_group, &[]);
        let mut bound_chunk: Option<usize> = None;
        let mut bound_texture: Option<usize> = None;
        let mut bound_material: Option<usize> = None;
        for index in draws {
            let Ok(vertex_index) = usize::try_from(index) else {
                continue;
            };
            let Some(draw) = geometry.draws.get(vertex_index) else {
                continue;
            };
            if let Some((key, program)) = sheet {
                let covered = draw.water_sheet() == Some(key);
                if using_sheet != covered {
                    pass.set_pipeline(if covered { program } else { ordinary });
                    using_sheet = covered;
                }
            }
            if draw.index_count == 0
                || (self.programs.format == DEPTH_FORMAT && !draw.surface_key().casts_shadow())
            {
                continue;
            }
            if !inputs.visible(&draw.bounds, |v| v.world.get(vertex_index)) {
                continue;
            }
            let Some(material_slot) = materials.slot_for_draw(vertex_index) else {
                continue;
            };
            // The mirror's own surface is left out of its reflection image,
            // exactly like the reference's `is_capture_mirror`: it is the
            // nearest thing to the mirrored camera and would otherwise fill the
            // image with the mirror's own colour.
            if let Some(plane) = inputs.capture_plane
                && materials.material_plane(material_slot) == Some(plane)
            {
                continue;
            }
            if emission_only
                && pass_kind != BatchPass::Translucent
                && !materials.is_emissive(material_slot)
            {
                continue;
            }
            if bound_material != Some(material_slot) {
                let Some(material) = materials.entry(material_slot) else {
                    continue;
                };
                pass.set_bind_group(2, material.bind_group(filtering), &[]);
                totals.material_binds = totals.material_binds.saturating_add(1);
                totals.emissive_visible |= material.is_emissive();
                bound_material = Some(material_slot);
            }
            let Some(slot) = textures.slot_for_draw(vertex_index) else {
                continue;
            };
            if bound_texture != Some(slot) {
                let Some(texture) = textures.entry(slot) else {
                    continue;
                };
                pass.set_bind_group(1, texture.bind_group(filtering), &[]);
                totals.texture_binds = totals.texture_binds.saturating_add(1);
                bound_texture = Some(slot);
            }
            if bound_chunk != Some(draw.chunk) {
                let Some(chunk) = geometry.chunks.get(draw.chunk) else {
                    continue;
                };
                pass.set_vertex_buffer(0, chunk.vertex_buffer.slice(..));
                pass.set_index_buffer(chunk.index_buffer.slice(..), wgpu::IndexFormat::Uint16);
                bound_chunk = Some(draw.chunk);
            }
            let Some(end) = draw.index_start.checked_add(draw.index_count) else {
                continue;
            };
            pass.draw_indexed(draw.index_start..end, 0, 0..1);
            totals.visible_indices = totals
                .visible_indices
                .saturating_add(usize::try_from(draw.index_count).unwrap_or(usize::MAX));
            totals.draw_calls = totals.draw_calls.saturating_add(1);
            totals.visible_batches = totals.visible_batches.saturating_add(1);
            totals.visible_vertices = totals
                .visible_vertices
                .saturating_add(usize::try_from(draw.vertex_count).unwrap_or(usize::MAX));
        }
        totals
    }
}

impl WgpuWorldGeometry {
    /// Source geometry visibility, independent of instancing and alpha-class commands.
    pub fn geometry_visibility(
        &self,
        frame: &super::world::WorldFrame,
        cull: bool,
    ) -> crate::engine::render::common::stats::GeometryVisibility {
        let mut result = crate::engine::render::common::stats::GeometryVisibility::default();
        for draw in self.draws.iter().filter(|draw| draw.index_count > 0) {
            result.record(
                usize::try_from(draw.vertex_count).unwrap_or(usize::MAX),
                1,
                !cull || frame.visible(&draw.bounds),
            );
        }
        result
    }
}
