use super::Occluders;
use crate::engine::spatial::Aabb;
use glam::camera::rh::proj::opengl::{orthographic, perspective};

#[test]
fn perspective_shadow_occlusion_respects_coverage_and_texel_inset() {
    let matrix = perspective(std::f32::consts::FRAC_PI_2, 1.0, 0.015, 20.0);
    let triangle = [[-1.0, -1.0, -2.0], [1.0, -1.0, -2.0], [0.0, 1.0, -2.0]];
    let behind = Aabb {
        min: [-0.1, -0.1, -4.1],
        max: [0.1, 0.1, -4.0],
    };
    let mut ignored = Occluders::new(std::iter::once((triangle, false)));
    assert!(!ignored.shadow_view(matrix, 512, false).hides(&behind));

    let mut solid = Occluders::new(std::iter::once((triangle, true)));
    let full = solid.shadow_view(matrix, 512, true);
    assert!(full.hides(&behind));
    assert!(!full.hides(&Aabb {
        max: [0.1, 0.1, -1.9],
        ..behind
    }));
    // Reusing the wide view for a compact tile could hide a thin caster.
    let rim = Aabb {
        min: [-0.1, -1.94, -4.1],
        ..behind
    };
    assert!(full.hides(&rim));
    assert!(!solid.shadow_view(matrix, 128, true).hides(&rim));
    let sun = orthographic(-2.0, 2.0, -2.0, 2.0, 0.0, 3.5);
    assert!(!solid.shadow_view(sun, 512, true).hides(&behind));
}
