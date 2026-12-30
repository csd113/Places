use super::{Projection, Resident};
use crate::engine::spatial::Aabb;
use glam::Vec3;

#[test]
fn deferred_depth_keeps_only_independent_faces() {
    let projection = Projection {
        origin: Vec3::ZERO,
        reach: 10.0,
        sun: None,
        spot: None,
        radius: 10.0,
        drop_m: 0.0,
        edge: 128,
    };
    // On the +X side of the diagonal, still inside the +Z guard band.
    let seam = Aabb {
        min: [2.0, 0.0, 1.96],
        max: [2.01, 0.1, 1.97],
    };
    let mut resident = Resident {
        layer: 0,
        projection,
        pending: projection.affected(seam),
    };
    assert_eq!(resident.pending, 0b01_0001);
    assert!(resident.readable(), "clean cube faces can still be sampled");
    resident.projection.sun = Some(Vec3::Y);
    assert!(
        !resident.readable(),
        "sun filters can cross cascade boundaries"
    );
    resident.projection = Projection {
        drop_m: 3.0,
        ..projection
    };
    resident.pending = 0b11_1011;
    assert!(
        !resident.readable(),
        "the unused upward face is not valid depth"
    );
}
