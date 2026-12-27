//! Old and new coverage must survive a change of cast membership.

use super::{Casters, Pose};
use crate::engine::spatial::Aabb;
use glam::Mat4;

fn pose(actor: u64, x: f32) -> Pose {
    Pose {
        actor,
        revision: 1,
        transform: Mat4::IDENTITY,
        opacity: 1.0_f32.to_bits(),
        albedo: 0,
        world: true,
        bounds: Aabb::from_point([x, 1.0, 0.0]),
    }
}

#[test]
fn removing_an_actor_keeps_surviving_bounds_and_new_appearances_independent() {
    let mut casters = Casters::default();
    let [a, b, c] = [pose(1, -3.0), pose(2, 0.0), pose(3, 2.0)];
    casters.record_poses([a, b, c].into_iter());
    casters.changes.clear();
    casters.record_poses([b, c].into_iter());
    assert_eq!(casters.changes, [a.bounds]);

    casters.changes.clear();
    casters.record_poses([c, b].into_iter());
    assert_eq!(casters.changes, []);

    let shifted = pose(2, 0.5);
    let repainted = Pose { albedo: 1, ..c };
    let newcomer = pose(4, -3.0);
    casters.record_poses([newcomer, repainted, shifted].into_iter());
    for item in [newcomer, c, b, shifted] {
        assert!(casters.changes.contains(&item.bounds));
    }
    casters.changes.clear();
    casters.record_poses([newcomer, repainted, shifted].into_iter());
    assert_eq!(casters.changes, []);
}
