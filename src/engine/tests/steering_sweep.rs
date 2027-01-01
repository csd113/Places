use super::{AiBehavior, AiTarget, EntityHandle, NavAgentProfile, Vec3, movement};

#[test]
fn steering_preserves_vertical_rechecks_and_escape_from_overlap() {
    let body = NavAgentProfile::reference();
    let target = AiTarget {
        handle: EntityHandle::from_parts(2, 0),
        instance_id: String::new(),
        role: None,
        behavior: AiBehavior::Idler,
        position: Vec3::ZERO,
        radius: 0.3,
        height: 1.,
        caught: false,
    };
    for (blocker, elevation, expected) in [
        (Vec3::X, 0., false),
        (Vec3::new(1., body.height, 0.), 0., true),
        (Vec3::new(1., body.height, 0.), 0.2, false),
        (Vec3::new(1., -1., 0.), -0.2, false),
        (Vec3::new(-0.1, 0., 0.), 0., true),
        (Vec3::new(0.1, 0., 0.), 0., false),
    ] {
        let result = movement::steering_probe(
            Vec3::ZERO,
            2.,
            0.,
            |to| target.clears_segment(None, body, Vec3::ZERO, to, blocker),
            || Some(elevation),
            |_| true,
        );
        assert_eq!(
            result,
            expected.then_some(Vec3::new(2., elevation, 0.)),
            "{blocker:?} to {elevation}"
        );
    }
}
