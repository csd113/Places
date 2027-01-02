//! Geometry-derived reflection routing and capture integration.

use super::mesh::{LevelMesh, LevelMeshRange, MATERIAL_NONE, SurfaceKind};
use super::view::{DrawableSize, PLANAR_REFLECTION_SCALE_DIVISOR};
use crate::engine::materials::MaterialReflection;
use crate::engine::quality::{QualityLevel, ReflectionQuality};
use crate::engine::spatial::Frustum;

pub use crate::engine::lighting::reflections::{ReflectionPlane, ReflectionRouting, nearest_probe};
use crate::engine::lighting::reflections::{ReflectionSurface, route_surfaces};

/// Convert existing draw ranges to lighting inputs without copying any vertices.
#[must_use]
pub fn routing_from_mesh(
    mesh: &LevelMesh,
    reflections: &[MaterialReflection],
    material_count: usize,
) -> ReflectionRouting {
    route_mesh(mesh, reflections, material_count, |_, _| false)
}

/// Add water reflection routing while retaining the dry surface routes.
pub fn routing_for_world(
    mesh: &LevelMesh,
    sheets: &super::geometry::water::WaterSheets,
    materials: &crate::engine::materials::MaterialTable,
) -> ReflectionRouting {
    use crate::engine::level::DEFAULT_WATER_MATERIAL;
    let reflections: Vec<_> = materials
        .entries()
        .iter()
        .map(|entry| entry.reflection)
        .collect();
    route_mesh(mesh, &reflections, reflections.len(), |index, range| {
        range.key.kind == SurfaceKind::Floor
            && materials.entry(range.key.material).is_some_and(|entry| {
                matches!(
                    entry.id.as_str(),
                    DEFAULT_WATER_MATERIAL | "core:water_pool_01_damaged_1"
                )
            })
            && pool_range(range, sheets.range(index).len())
    })
}

/// A legacy range may combine disjoint sheets. Every triangle must belong
/// to one pool and the entire draw must be at a single authored height.
fn pool_range(range: &LevelMeshRange, wet: usize) -> bool {
    let Some(first) = range.vertices.first() else {
        return false;
    };
    wet != 0
        && wet.saturating_mul(3) == range.indices.len()
        && range
            .vertices
            .iter()
            .all(|v| v.normal[1] > 0.99 && (v.pos[1] - first.pos[1]).abs() <= 0.0)
}

fn route_mesh(
    mesh: &LevelMesh,
    reflections: &[MaterialReflection],
    material_count: usize,
    is_pool: impl Fn(usize, &LevelMeshRange) -> bool,
) -> ReflectionRouting {
    route_surfaces(
        mesh.ranges
            .iter()
            .enumerate()
            .map(|(index, range)| ReflectionSurface {
                pool: is_pool(index, range),
                // Keep range indices aligned, but never use a fixture or
                // decal sheet index to select a level material's reflection.
                material: match range.key.kind {
                    SurfaceKind::Floor | SurfaceKind::Ceiling | SurfaceKind::Wall => {
                        range.key.material
                    }
                    SurfaceKind::Light | SurfaceKind::Decal | SurfaceKind::PropFallback => {
                        MATERIAL_NONE
                    }
                },
                bounds: range.bounds,
                normal: range.vertices.first().map(|vertex| vertex.normal),
                positions: range.vertices.iter().map(|vertex| vertex.pos),
            }),
        reflections,
        material_count,
    )
}

/// The renderer supplies view-dependent culling for the lighting selection.
#[must_use]
pub fn nearest_visible_reflection_plane(
    routing: &ReflectionRouting,
    camera: [f32; 3],
    visible_pool: Option<usize>,
    frustum: &Frustum,
    occlusion: &super::occlusion::OcclusionView,
) -> Option<usize> {
    crate::engine::lighting::reflections::nearest_visible_plane(routing, camera, false, |bounds| {
        frustum.intersects_aabb(bounds) && !occlusion.hides(bounds)
    })
    .or(visible_pool)
}

/// The matrix that mirrors a world point through a plane.
///
/// `M = I - 2 * n nᵀ` with the translation `-2 d n`, so `M * p` is the
/// reflection of `p`. Applying it to a view-projection mirrors the camera
/// through the same plane: for a point *on* the plane `M * p == p`, which is
/// exactly what makes the reflected image line up with the surface.
#[must_use]
// Float-only arithmetic on finite inputs: no overflow and no panic path.
pub fn mirror_matrix(normal: [f32; 3], offset: f32) -> glam::Mat4 {
    let [nx, ny, nz] = normal;
    let scale = -2.0_f32;
    glam::Mat4::from_cols_array_2d(&[
        [
            (scale * nx).mul_add(nx, 1.0),
            scale * nx * ny,
            scale * nx * nz,
            0.0,
        ],
        [
            scale * ny * nx,
            (scale * ny).mul_add(ny, 1.0),
            scale * ny * nz,
            0.0,
        ],
        [
            scale * nz * nx,
            scale * nz * ny,
            (scale * nz).mul_add(nz, 1.0),
            0.0,
        ],
        [
            scale * nx * offset,
            scale * ny * offset,
            scale * nz * offset,
            1.0,
        ],
    ])
}

/// Mirrors one point through a plane.
#[must_use]
#[expect(clippy::arithmetic_side_effects, reason = "glam float math")] // glam float math
pub fn mirror_point(normal: [f32; 3], offset: f32, point: [f32; 3]) -> [f32; 3] {
    let n = glam::Vec3::new(normal[0], normal[1], normal[2]);
    let p = glam::Vec3::new(point[0], point[1], point[2]);
    let reflected = p - n * (2.0 * (n.dot(p) + offset));
    [reflected.x, reflected.y, reflected.z]
}

/// Size of the planar reflection target for a scene target of `scene_size`.
#[must_use]
// integer division by a small constant
pub fn planar_target_size(scene_size: DrawableSize) -> DrawableSize {
    if scene_size.is_empty() {
        return scene_size;
    }
    let divisor = PLANAR_REFLECTION_SCALE_DIVISOR.max(1);
    // Integer division by a small constant: no overflow, no panic.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Integer division by a small constant: no overflow, no panic."
    )]
    DrawableSize::new(
        (scene_size.width / divisor).max(1),
        (scene_size.height / divisor).max(1),
    )
}

/// Everything the renderer keeps between frames for reflections that is not a
/// GPU resource: where each reflective material reads from and whether the
/// reflection passes may run at all.
#[derive(Clone, Debug, Default)]
pub struct Reflections {
    /// Where each reflective material reads from.
    pub routing: ReflectionRouting,
    /// Effective setting including the session override. Defaults to Full.
    quality: ReflectionQuality,
}

impl Reflections {
    /// Applies the Reflections setting's gates.
    ///
    /// This records only the allow/gate decisions: the GPU probe cubemaps and
    /// the planar target are the renderer's (`ReflectionTargets`), retired and
    /// created there. Off disables both sources so no capture work can run;
    /// Medium and Full allow the planar pass.
    pub const fn set_quality(&mut self, quality: ReflectionQuality) {
        self.quality = quality;
    }

    /// The reflection control caps the lighting tier. Simple and Low use
    /// the existing environment probes without requesting a pool target.
    #[must_use]
    pub const fn pool_quality(&self, lighting: QualityLevel) -> Option<QualityLevel> {
        match (self.quality, lighting) {
            (ReflectionQuality::Off | ReflectionQuality::Simple, _) | (_, QualityLevel::Low) => {
                None
            }
            (ReflectionQuality::Medium, _) => Some(QualityLevel::Medium),
            (ReflectionQuality::Full, _) => Some(lighting),
        }
    }

    /// One target serves either a mirror or a pool. Size it once for the
    /// largest eligible consumer to avoid reallocations when switching views.
    #[must_use]
    pub fn planar_quality(&self, lighting: QualityLevel) -> Option<QualityLevel> {
        if !self.quality.draws_planar() {
            return None;
        }
        self.routing
            .planes
            .iter()
            .filter_map(|plane| {
                if plane.pool {
                    self.pool_quality(lighting)
                } else {
                    Some(QualityLevel::High)
                }
            })
            .max()
    }
}
