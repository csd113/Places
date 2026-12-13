//! CPU-only checks for the production region planners. Glass needs a larger
//! sampling margin than water, and both consumers must share one containing
//! rectangle. No graphics device or map.
use super::{GlassBounds, GlassOptics, glass_scene_scale, scene_copy_region};
use crate::engine::level::GlassFrosting;
use crate::engine::render::{
    LevelMesh, LevelMeshBatches, LevelMeshRange, SurfaceKey, SurfaceKind, Vertex,
};
use crate::engine::{render::DrawableSize, spatial::Aabb};
use glam::Mat4;

#[test]
fn pool_capture_includes_displaced_samples_and_falls_back_at_the_eye() {
    let size = DrawableSize::new(1000, 500);
    let bounds = Aabb {
        min: [-0.25, 0.5, 0.5],
        max: [0.25, 0.75, 0.5],
    };
    // Projected footprint [375, 625] x [62.5, 125], with a 12-texel
    // ripple allowance on the longer axis plus two for filtering and rounding.
    assert_eq!(
        super::pool_capture_region(Mat4::IDENTITY, size, bounds),
        ([361, 48], DrawableSize::new(278, 91)),
    );
    assert_eq!(
        super::pool_capture_region(Mat4::ZERO, size, bounds),
        ([0, 0], size),
    );
}

#[test]
fn mixed_snapshot_contains_glass_filter_footprint_and_water_crop() {
    let drawable = DrawableSize::new(256, 256);
    let pane_bounds = Aabb {
        min: [-0.75, -0.25, 0.5],
        max: [-0.5, 0.25, 0.5],
    };
    let water = Aabb {
        min: [0.5, -0.25, 0.5],
        max: [0.75, 0.125, 0.5],
    };
    let plan = |wet, pane| scene_copy_region(Mat4::IDENTITY, drawable, wet, pane);
    let glass = GlassBounds {
        bounds: pane_bounds,
        sample_radius: GlassOptics::for_surface(Some(0), SurfaceKey::new(SurfaceKind::Wall, 0))
            .sample_radius(),
    };
    let native_scale = glass_scene_scale(drawable, drawable);
    let quarter_scale = glass_scene_scale(drawable, DrawableSize::new(1024, 1024));
    assert_eq!(plan(None, None), None);
    assert_eq!(
        plan(None, Some((glass, native_scale))),
        Some(([16, 80], DrawableSize::new(64, 96))),
    );
    assert_eq!(
        plan(None, Some((glass, quarter_scale))),
        Some(([26, 90], DrawableSize::new(44, 76))),
        "the frost taps must fit beyond the 12-display-pixel bend at quarter resolution",
    );
    assert_eq!(
        plan(Some(water), None),
        Some(([187, 107], DrawableSize::new(42, 58))),
    );
    assert_eq!(
        plan(Some(water), Some((glass, native_scale))),
        Some(([16, 80], DrawableSize::new(213, 96))),
    );
}

/// A few synthetic triangles cover the binary boundary where identical presets
/// could otherwise lose their distinct overrides or conflate zero with unset.
#[test]
fn compiled_glazing_keeps_frosting_per_pane_and_skips_unused_scene_reads() -> Result<(), String> {
    use crate::engine::package::mesh::{read_mesh, write_mesh};
    let bounds = Aabb::from_point([0.0; 3]);
    let ordinary = SurfaceKey::new(SurfaceKind::Wall, 1);
    let ribbed = SurfaceKey::new(SurfaceKind::Wall, 2);
    let zero = Some(GlassFrosting::try_from(0)?);
    let high = Some(GlassFrosting::try_from(100)?);
    let keys = [
        ordinary,
        SurfaceKey {
            frosting: zero,
            ..ordinary
        },
        SurfaceKey {
            frosting: high,
            ..ordinary
        },
        ribbed,
        SurfaceKey {
            frosting: zero,
            ..ribbed
        },
    ];
    let mesh = LevelMesh {
        ranges: keys
            .iter()
            .map(|&key| LevelMeshRange {
                key,
                vertices: vec![Vertex::UNLIT],
                indices: vec![0; 3],
                bounds,
            })
            .collect(),
        batches: LevelMeshBatches::default(),
        vertex_count: keys.len(),
        index_count: keys.len().saturating_mul(3),
    };
    let decoded = read_mesh(&write_mesh(&mesh)?)?;
    assert_eq!(decoded.ranges, mesh.ranges);
    let radii: Vec<_> = decoded
        .ranges
        .iter()
        .map(|range| {
            GlassOptics::for_surface(Some(2), range.key)
                .sample_radius()
                .to_bits()
        })
        .collect();
    assert_eq!(
        radii,
        [
            0.0,
            0.0,
            super::MAX_GLASS_FROST_RADIUS,
            super::GLASS_DISPLACEMENT + super::LEGACY_GLASS_FROST_RADIUS,
            super::GLASS_DISPLACEMENT,
        ]
        .map(f32::to_bits)
    );
    Ok(())
}
