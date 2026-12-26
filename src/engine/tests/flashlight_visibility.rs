//! One triangle tests the flashlight's per-batch pose and placement lifetimes.
//! Unlike NPC observation tests, this exercises the actual posed transmittance
//! and receiver exclusion, without assets, animation ticks, or a native window.
use glam::{Mat4, Vec3};

use crate::engine::{
    lighting::{
        flashlight::{PosedBlocker, PosedVisibilityCache},
        transport::{TransportScene, TransportTriangle},
    },
    spatial::Aabb,
};

struct Pose {
    revision: u64,
    appearance: u64,
    local_x: f32,
    transform: Mat4,
}

fn describe(pose: &Pose) -> PosedBlocker<'_> {
    PosedBlocker {
        asset: 1,
        instance: Some("actor"),
        opacity: 1.0,
        revision: pose.revision,
        // Use deliberately overlapping conservative bounds so this exercises
        // the inverse transform and skinned mesh, not just the bounds gate.
        bounds: Aabb {
            min: [-4.0; 3],
            max: [4.0; 3],
        },
        model: pose.transform,
        appearance: pose.appearance,
    }
}

#[test]
fn flashlight_batch_preserves_self_exclusion_and_refreshes_after_pose_and_placement_changes() {
    let mut cache = PosedVisibilityCache::default();
    let mut pose = Pose {
        revision: 1,
        appearance: 0,
        local_x: 0.0,
        transform: Mat4::IDENTITY,
    };
    let mut check = |current: &Pose, expected: f32| {
        let mut batch = cache.batch(std::iter::once((1, current)), describe);
        let build = |active: &Pose| {
            let x = active.local_x;
            let triangle =
                TransportTriangle::new([x, -1.0, -1.0], [x, 1.0, -1.0], [x, 0.0, 1.0], [0.5; 3])?;
            TransportScene::new(vec![triangle])
        };
        let from = [-1.0, 0.0, 0.0];
        let to = [1.0, 0.0, 0.0];
        for (excluded, expected_value) in
            [(Some("actor"), 1.0_f32), (None, expected), (None, expected)]
        {
            assert_eq!(
                cache
                    .transmittance(&mut batch, build, from, to, excluded)
                    .to_bits(),
                expected_value.to_bits()
            );
        }
    };

    check(&pose, 0.0);
    pose.transform = Mat4::from_translation(Vec3::X * 2.0);
    check(&pose, 1.0);
    pose.transform = Mat4::IDENTITY;
    check(&pose, 0.0);
    pose.revision = 2;
    pose.local_x = 2.0;
    check(&pose, 1.0);
    // A material change invalidates coverage without an animation tick.
    pose.appearance = 1;
    pose.local_x = 0.0;
    check(&pose, 0.0);
}
