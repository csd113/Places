//! A single CPU-only check for the production copy planner. Glass needs a larger
//! sampling margin than water, and both consumers must share one containing
//! rectangle. No graphics device or map.
use super::{glass_scene_scale, scene_copy_region};
use crate::engine::{render::DrawableSize, spatial::Aabb};
use glam::Mat4;

#[test]
fn mixed_snapshot_contains_glass_filter_footprint_and_water_crop() {
    let drawable = DrawableSize::new(256, 256);
    let glass = Aabb {
        min: [-0.75, -0.25, 0.5],
        max: [-0.5, 0.25, 0.5],
    };
    let water = Aabb {
        min: [0.5, -0.25, 0.5],
        max: [0.75, 0.125, 0.5],
    };
    let plan = |wet, pane| scene_copy_region(Mat4::IDENTITY, drawable, wet, pane);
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
