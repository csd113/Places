//! On-demand opaque scene snapshots for transmissive world surfaces.
use glam::{Mat4, UVec2, Vec2, Vec3};

use crate::engine::materials::MaterialTable;
use crate::engine::render::DrawableSize;
use crate::engine::render::common::{
    materials::BatchPass,
    mesh::{SurfaceKey, SurfaceKind},
};
use crate::engine::spatial::Aabb;

use super::world::{WorldDraw, WorldFrame, WorldVertex};

pub const GLASS_DISPLACEMENT: f32 = 12.0;
pub const LEGACY_GLASS_FROST_RADIUS: f32 = 1.5;
pub const MAX_GLASS_FROST_RADIUS: f32 = 36.0;

#[derive(Clone, Copy)]
pub(super) struct GlassOptics {
    pub ribbed: bool,
    /// Matches the GPU record: negative is the legacy ribbed default.
    pub frosting: f32,
}

impl GlassOptics {
    pub(super) fn for_surface(ribbed_material: Option<u32>, key: SurfaceKey) -> Self {
        let ribbed = key.kind == SurfaceKind::Wall && ribbed_material == Some(key.material);
        Self {
            ribbed,
            frosting: key.frosting.map_or_else(
                || if ribbed { -1.0 } else { 0.0 },
                crate::engine::level::GlassFrosting::unit,
            ),
        }
    }

    fn sample_radius(self) -> f32 {
        let bend = if self.ribbed { GLASS_DISPLACEMENT } else { 0.0 };
        let spread = if self.frosting < 0.0 {
            LEGACY_GLASS_FROST_RADIUS
        } else {
            self.frosting * MAX_GLASS_FROST_RADIUS
        };
        bend + spread
    }
}
// Water's three-pixel clamp uses the same filter and rounding margin.
const WATER_PADDING: f32 = 5.0;
pub type CopyRegion = ([u32; 2], DrawableSize);

/// Conservative source box plus the actual installed triangle when available.
#[derive(Clone, Copy)]
pub struct Surface {
    pub(super) bounds: Aabb,
    triangle: Option<[[f32; 3]; 3]>,
}

impl Surface {
    pub const fn from_bounds(bounds: Aabb) -> Self {
        Self {
            bounds,
            triangle: None,
        }
    }

    pub(super) fn from_triangle(triangle: [[f32; 3]; 3]) -> Self {
        Self {
            bounds: triangle
                .iter()
                .fold(Aabb::EMPTY, |bounds, point| bounds.expanded(*point)),
            triangle: Some(triangle),
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite vector plane clipping uses floating-point arithmetic only"
    )]
    pub(super) fn visible_bounds(self, frame: &super::world::WorldFrame) -> Option<Aabb> {
        if !frame.visible(&self.bounds) {
            return None;
        }
        if !frame.view_projection.is_finite() {
            return Some(self.bounds);
        }
        let Some(triangle) = self.triangle else {
            return Some(self.bounds);
        };
        let matrix = frame.view_projection.transpose();
        let [x, y, z, w] = matrix.to_cols_array_2d().map(glam::Vec4::from_array);
        let Some(clipped) = crate::engine::render::common::occlusion::clip_polygon(
            &triangle.map(Vec3::from_array),
            &[w + x, w - x, w + y, w - y, z, w - z],
        ) else {
            return Some(self.bounds);
        };
        let points = clipped.points();
        if points.is_empty() || frame.occlusion.hides_polygon(points) {
            return None;
        }
        // Preserve the established full-copy safety fallback when the source
        // triangle crosses the eye/near plane, even after visibility clipping.
        if triangle.iter().any(|point| {
            frame
                .view_projection
                .mul_vec4(Vec3::from_array(*point).extend(1.0))
                .w
                <= 0.0001
        }) {
            return Some(self.bounds);
        }
        Some(points.iter().fold(Aabb::EMPTY, |bounds, point| {
            bounds.expanded(point.to_array())
        }))
    }
}

pub fn visible_bounds(surfaces: &[Surface], frame: &WorldFrame) -> Option<Aabb> {
    surfaces
        .iter()
        .filter_map(|surface| surface.visible_bounds(frame))
        .reduce(|left, right| left.union(&right))
}

#[derive(Clone, Copy)]
pub struct GlassSurface {
    surface: Surface,
    sample_radius: f32,
}

#[derive(Clone, Copy)]
pub struct GlassBounds {
    bounds: Aabb,
    sample_radius: f32,
}

pub fn visible_glass(surfaces: &[GlassSurface], frame: &WorldFrame) -> Option<GlassBounds> {
    surfaces
        .iter()
        .filter_map(|glass| {
            Some(GlassBounds {
                bounds: glass.surface.visible_bounds(frame)?,
                sample_radius: glass.sample_radius,
            })
        })
        .reduce(|left, right| GlassBounds {
            bounds: left.bounds.union(&right.bounds),
            sample_radius: left.sample_radius.max(right.sample_radius),
        })
}

fn copy_region(matrix: Mat4, size: DrawableSize, bounds: Aabb, padding: f32) -> CopyRegion {
    let full = ([0, 0], size);
    let mut minimum = [1.0_f32; 2];
    let mut maximum = [0.0_f32; 2];
    for x in [bounds.min[0], bounds.max[0]] {
        for y in [bounds.min[1], bounds.max[1]] {
            for z in [bounds.min[2], bounds.max[2]] {
                let clip = matrix.mul_vec4(glam::Vec4::new(x, y, z, 1.0));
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

/// Limit the mirrored draw to the pool's footprint in the capture. The shader
/// in `world_reflection_capture.wgsl` clamps ripple offsets to 0.012 UV per
/// axis. Include two more texels for bilinear taps and projection rounding.
pub(super) fn pool_capture_region(matrix: Mat4, size: DrawableSize, bounds: Aabb) -> CopyRegion {
    let edge = UVec2::new(size.width, size.height).as_vec2().max_element();
    copy_region(matrix, size, bounds, edge.mul_add(0.012, 2.0))
}

fn union_regions(([ax, ay], left): CopyRegion, ([bx, by], right): CopyRegion) -> CopyRegion {
    let x = ax.min(bx);
    let y = ay.min(by);
    let end_x = ax
        .saturating_add(left.width)
        .max(bx.saturating_add(right.width));
    let end_y = ay
        .saturating_add(left.height)
        .max(by.saturating_add(right.height));
    (
        [x, y],
        DrawableSize::new(end_x.saturating_sub(x), end_y.saturating_sub(y)),
    )
}

/// Converts display pixels to scene texels when the quality profile downsamples.
pub fn glass_scene_scale(scene: DrawableSize, drawable: DrawableSize) -> Vec2 {
    let scene_size = UVec2::new(scene.width, scene.height).as_vec2();
    let drawable_size = UVec2::new(drawable.width, drawable.height).as_vec2();
    let inverse_drawable = drawable_size.max(Vec2::ONE).recip();
    scene_size
        .mul_add(inverse_drawable, Vec2::ZERO)
        .min(Vec2::ONE)
}

/// Project each visible consumer with its own sample margin, then copy once.
pub fn scene_copy_region(
    matrix: Mat4,
    size: DrawableSize,
    water: Option<Aabb>,
    glass: Option<(GlassBounds, Vec2)>,
) -> Option<CopyRegion> {
    let water_region = water.map(|bounds| copy_region(matrix, size, bounds, WATER_PADDING));
    let glass_region = glass.map(|(visible, scale)| {
        // Include the frost taps beyond maximum displacement, one texel for
        // bilinear filtering, and one for raster/projection rounding.
        let padding = visible.sample_radius.mul_add(scale.max_element(), 2.0);
        copy_region(matrix, size, visible.bounds, padding)
    });
    match (water_region, glass_region) {
        (Some(wet), Some(pane)) => Some(union_regions(wet, pane)),
        _ => water_region.or(glass_region),
    }
}

pub fn glass_material(table: &MaterialTable) -> Option<u32> {
    table.index_of(crate::engine::level::RIBBED_WINDOW_GLASS)
}

pub fn glass_surfaces<'a>(
    vertices: &'a [WorldVertex],
    indices: &'a [u16],
    draws: &'a [WorldDraw],
    chunk: usize,
    ribbed_material: Option<u32>,
) -> impl Iterator<Item = GlassSurface> + 'a {
    // World packing appends placements in chunk order.
    let first_draw = draws.partition_point(|draw| draw.chunk < chunk);
    let past_draw = draws.partition_point(|draw| draw.chunk <= chunk);
    draws
        .get(first_draw..past_draw)
        .unwrap_or_default()
        .iter()
        .filter(|draw| draw.kind == SurfaceKind::Wall && draw.pass == BatchPass::Translucent)
        .filter_map(move |draw| {
            let radius =
                GlassOptics::for_surface(ribbed_material, draw.surface_key()).sample_radius();
            (radius > 0.0).then_some((draw, radius))
        })
        .flat_map(move |(draw, radius)| {
            let start = usize::try_from(draw.index_start).unwrap_or(usize::MAX);
            let end = start.saturating_add(usize::try_from(draw.index_count).unwrap_or(0));
            indices
                .get(start..end)
                .unwrap_or_default()
                .as_chunks::<3>()
                .0
                .iter()
                .map(move |triangle_indices| (triangle_indices, radius))
        })
        .filter_map(move |(&[a, b, c], radius)| {
            let triangle = [
                vertices.get(usize::from(a))?.position,
                vertices.get(usize::from(b))?.position,
                vertices.get(usize::from(c))?.position,
            ];
            Some(GlassSurface {
                surface: Surface::from_triangle(triangle),
                sample_radius: radius,
            })
        })
}

/// Reusable opaque colour plus the post chain's immutable depth view.
/// Only the disabled fallback owns a tiny private depth texture.
pub struct Snapshot {
    pub color: wgpu::Texture,
    _owned_depth: Option<wgpu::Texture>,
    pub color_view: wgpu::TextureView,
    pub depth_view: wgpu::TextureView,
    pub size: DrawableSize,
}

impl Snapshot {
    pub(super) fn shared(
        color: &wgpu::Texture,
        color_view: &wgpu::TextureView,
        depth: &wgpu::TextureView,
        size: DrawableSize,
    ) -> Self {
        Self {
            color: color.clone(),
            color_view: color_view.clone(),
            depth_view: depth.clone(),
            _owned_depth: None,
            size,
        }
    }

    pub fn fallback(device: &wgpu::Device) -> Self {
        Self::create(device, DrawableSize::new(1, 1), None)
    }

    fn create(
        device: &wgpu::Device,
        size: DrawableSize,
        scene_depth: Option<&wgpu::TextureView>,
    ) -> Self {
        let make = |label, format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size.width.max(1),
                    height: size.height.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                texture_binding_view_dimension: None,
                format,
                usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
        };
        let color = make(
            "places-refraction-opaque-color",
            super::postprocess::SCENE_FORMAT,
        );
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let (owned_depth, depth_view) = scene_depth.map_or_else(
            || {
                let depth = make(
                    "places-refraction-disabled-depth",
                    super::surface::DEPTH_FORMAT,
                );
                let view = depth.create_view(&wgpu::TextureViewDescriptor::default());
                (Some(depth), view)
            },
            |view| (None, view.clone()),
        );
        Self {
            color,
            _owned_depth: owned_depth,
            color_view,
            depth_view,
            size,
        }
    }
    /// Post targets can be replaced at the same size. Compare handle identity,
    /// not just dimensions, so old targets retire and sampling never goes stale.
    pub fn set_depth(&mut self, depth: &wgpu::TextureView) {
        if self.depth_view != *depth {
            self.depth_view = depth.clone();
        }
    }

    #[cfg(feature = "visual-diagnostics")]
    pub fn bytes(&self) -> u64 {
        super::postprocess::target_bytes(self.size, super::postprocess::SCENE_FORMAT)
    }
}

#[cfg(test)]
#[path = "../../tests/refraction.rs"]
mod tests;
