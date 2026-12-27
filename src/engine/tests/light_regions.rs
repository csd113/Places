//! Conservative caster bounds, thin blockers between receiver lattice rays,
//! sloping light regions and fail-closed invalid inputs.

use super::{
    Aabb, directional_light_region_overlaps, finite_light_region_overlaps, transform_bounds,
};

#[test]
fn transformed_caster_bounds_enclose_the_exact_corners_after_shear_and_reflection() {
    use glam::{Mat4, Vec3};

    let transform = Mat4::from_cols_array_2d(&[
        [-0.03, 0.02, 0.0, 0.0],
        [0.1, 1.7, -0.4, 0.0],
        [-0.8, 0.0, 1.25, 0.0],
        [30_000.0, -20_000.0, 0.5, 1.0],
    ]);
    let local = Aabb {
        min: [999_999.94, -0.25, 0.0],
        max: [1_000_000.0, 0.6, 0.001],
    };
    let mut corners = Aabb::EMPTY;
    for x in [local.min[0], local.max[0]] {
        for y in [local.min[1], local.max[1]] {
            for z in [local.min[2], local.max[2]] {
                corners.expand(transform.transform_point3(Vec3::new(x, y, z)).to_array());
            }
        }
    }
    assert_eq!(transform_bounds(&local, &transform), corners);
    assert_eq!(transform_bounds(&Aabb::EMPTY, &transform), Aabb::EMPTY);
}

#[test]
fn thin_blocker_between_receiver_columns_intersects_both_light_regions() {
    let receivers = Aabb {
        min: [0.0, -0.988, -0.2],
        max: [0.4, -0.988, 0.2],
    };
    let blocker = Aabb {
        min: [0.17, 0.5, -0.05],
        max: [0.19, 0.55, 0.05],
    };
    assert!(
        finite_light_region_overlaps(Aabb::from_point([0.18, 2.0, 0.0]), receivers, blocker),
        "finite-source support must include a thin blocker between lattice columns"
    );
    assert!(
        directional_light_region_overlaps([0.0, 1.0, 0.0], receivers, blocker),
        "infinite sunlight support must include a thin blocker between lattice columns"
    );
    let outside = Aabb {
        min: [0.5, 0.5, -0.05],
        max: [0.6, 0.55, 0.05],
    };
    assert!(
        !finite_light_region_overlaps(Aabb::from_point([0.18, 2.0, 0.0]), receivers, outside)
            && !directional_light_region_overlaps([0.0, 1.0, 0.0], receivers, outside),
        "a genuinely separated blocker must leave both light regions clear"
    );
}

#[test]
fn sloping_light_regions_reject_boxes_inside_only_their_coarse_world_bounds() {
    let receivers = Aabb {
        min: [-0.2, 0.0, -0.2],
        max: [0.2, 0.0, 0.2],
    };
    let emitter = Aabb {
        min: [3.8, 4.0, -0.2],
        max: [4.2, 4.0, 0.2],
    };
    let outside = Aabb {
        min: [0.0, 3.0, -0.1],
        max: [0.1, 3.1, 0.1],
    };
    assert!(
        !finite_light_region_overlaps(emitter, receivers, outside),
        "finite emitter hull must reject space outside its sloping faces"
    );
    assert!(
        !directional_light_region_overlaps([1.0, 1.0, 0.0], receivers, outside),
        "infinite prism must reject space outside its sloping faces"
    );
    let distant = Aabb {
        min: [99.9, 99.9, -0.1],
        max: [100.1, 100.1, 0.1],
    };
    assert!(
        directional_light_region_overlaps([1.0, 1.0, 0.0], receivers, distant),
        "directional visibility has no arbitrary far-distance cutoff"
    );
    assert!(
        !finite_light_region_overlaps(emitter, receivers, distant),
        "finite light support stops at its actual source extent"
    );
}

#[test]
fn light_regions_keep_contact_and_invalid_inputs_conservatively_blocked() {
    let point = Aabb::from_point([0.0; 3]);
    assert!(
        finite_light_region_overlaps(point, point, point)
            && directional_light_region_overlaps([0.0, 1.0, 0.0], point, point),
        "boundary contact remains an overlap for the caller to resolve"
    );
    let invalid = Aabb {
        min: [f32::NAN, 0.0, 0.0],
        max: [1.0; 3],
    };
    assert!(
        finite_light_region_overlaps(invalid, point, point)
            && finite_light_region_overlaps(point, Aabb::EMPTY, point)
            && directional_light_region_overlaps([0.0, 1.0, 0.0], point, invalid)
            && directional_light_region_overlaps([0.0; 3], point, point)
            && directional_light_region_overlaps([f32::INFINITY, 1.0, 0.0], point, point),
        "nonfinite, inverted and zero-direction queries fail closed"
    );
}
