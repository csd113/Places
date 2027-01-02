//! Prepare the camera and cache per-view culling and visible instance runs.

use super::super as gpu;
use super::{WgpuWorldGeometry, WorldDrawTotals, WorldEncodeInputs};
use crate::engine::render::RenderCamera;
use crate::engine::render::cpu::view::DrawableSize;
use crate::engine::spatial::{Aabb, DepthRange, Frustum};
use glam::{Mat4, UVec2, Vec2, Vec4};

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
pub(in crate::engine::render::wgpu) fn projected_region(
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

pub(in crate::engine::render::wgpu) fn projected_points(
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
    pub occlusion: crate::engine::render::cpu::occlusion::OcclusionView,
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
    pub(in crate::engine::render::wgpu) fn restrict_culling(
        &mut self,
        size: DrawableSize,
        (origin, extent): gpu::refraction::CopyRegion,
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

    pub(in crate::engine::render::wgpu) fn occlusion_enabled() -> bool {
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
        occlusion: crate::engine::render::cpu::occlusion::OcclusionView::EMPTY,
        clip_plane: [0.0; 4],
    }
}

/// One visible instance stream per group and view. Reuse its runs for all
/// material primitives and for both receiver and colour passes.
#[derive(Default)]
pub(super) struct VisibleInstances {
    runs: Vec<std::ops::Range<u32>>,
    pub(super) count: usize,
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

    pub(super) fn encode(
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

/// Scratch rebuilt before each view's first pass, including captures.
/// Record only box visibility. Materials, opacity, exclusions and ordering
/// are still decided by each draw pass. Shadows and tools bypass this list.
#[derive(Default)]
pub(in crate::engine::render::wgpu) struct ViewVisibility {
    pub(super) world: Vec<bool>,
    pub(super) props: Vec<bool>,
    pub(super) dynamic: Vec<bool>,
    rigid: Vec<VisibleInstances>,
    pub(super) characters: Vec<bool>,
}

impl ViewVisibility {
    pub(in crate::engine::render::wgpu) fn prepare(
        &mut self,
        frame: &WorldFrame,
        world: Option<&WgpuWorldGeometry>,
        props: Option<&gpu::props::WgpuProps>,
        dynamic: Option<&gpu::dynamic::WgpuDynamic>,
        characters: Option<&gpu::character::WgpuCharacters>,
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

impl WorldEncodeInputs<'_> {
    pub(super) fn rigid_runs<'v>(
        &'v self,
        dynamic: &gpu::dynamic::WgpuDynamic,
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

    pub(super) fn visible(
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

impl WgpuWorldGeometry {
    /// Source geometry visibility, independent of instancing and alpha-class commands.
    pub fn geometry_visibility(
        &self,
        frame: &WorldFrame,
        cull: bool,
    ) -> crate::engine::render::cpu::stats::GeometryVisibility {
        let mut result = crate::engine::render::cpu::stats::GeometryVisibility::default();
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
