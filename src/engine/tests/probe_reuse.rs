use super::{Aabb, Endpoints, Generations, Motion};
use bytemuck::Zeroable;

#[test]
fn skipped_stationary_frame_cannot_revive_old_endpoint_visibility() {
    let mut versions = Generations::default();
    let initial = glam::Mat4::IDENTITY;
    let moved = glam::Mat4::from_translation(glam::Vec3::X);
    versions.sync_projection(initial);
    versions.sync_projection(initial);
    versions.finish_receivers();
    assert_eq!(versions.endpoints, Endpoints::Ready);

    versions.sync_projection(moved);
    versions.finish_receivers();
    assert_eq!(versions.endpoints, Endpoints::Moving);
    // No drawable for the first stationary view. Its records were never written.
    versions.sync_projection(moved);
    versions.sync_projection(moved);
    assert_eq!(versions.endpoints, Endpoints::Replace);
    versions.finish_receivers();
    versions.sync_projection(moved);
    assert_eq!(versions.endpoints, Endpoints::Ready);
}

#[test]
fn probe_reuse_covers_skipped_refits_or_rejects_the_page() {
    let mut versions = Generations {
        geometry: 1,
        ..Generations::default()
    };
    let first = Aabb {
        min: [-4.0, 0.0, -1.0],
        max: [-2.0, 2.0, 1.0],
    };
    let last = Aabb {
        min: [1.0, 0.0, -1.0],
        max: [2.0, 2.0, 1.0],
    };
    versions.sync_geometry(1, None, None, true);
    let page = versions.geometry;
    // A probe can be absent from the schedule for many frames. A ray
    // crossing only the first actor's vacated space still needs a trace.
    versions.sync_geometry(2, Some(first), None, false);
    versions.sync_geometry(3, Some(last), None, false);
    assert_eq!(versions.geometry, page);
    assert_eq!(versions.sweep, Some(first.union(&last)));

    // The most recent motion alone cannot cover a missed revision.
    versions.sync_geometry(5, Some(last), None, false);
    assert_ne!(versions.geometry, page);
    let replacement = versions.geometry;
    versions.sync_geometry(6, Some(first), None, false);
    versions.sync_geometry(6, None, None, false);
    assert_ne!(versions.geometry, replacement);
    assert!(versions.sweep.is_none());

    // An idle skeleton must not end a continuing door sweep. A missing
    // publication, even after known refits, invalidates the old page.
    let original = versions.geometry;
    let mut door = Motion::zeroed();
    door.invalidate(Some(first));
    versions.sync_geometry(7, Some(last), door.sweep(), false);
    assert_eq!(versions.sweep, Some(first.union(&last)));
    let mut next = Motion::zeroed();
    next.invalidate(Some(last));
    versions.sync_geometry(7, None, next.sweep(), false);
    assert_eq!(versions.geometry, original);
    assert_eq!(versions.sweep, Some(first.union(&last)));
    next.invalidate(None);
    assert!(next.sweep().is_none());
    versions.sync_geometry(7, None, next.sweep(), true);
    assert_ne!(versions.geometry, original);
    assert!(versions.sweep.is_none());
}

#[test]
fn repainting_one_face_never_caches_an_aliased_lamp() {
    let mut versions = Generations {
        lamps: 1,
        ..Generations::default()
    };
    // Slots 3 and 67 share the top byte of the first shader word.
    // Both faces must be live, irrespective of scheduling order.
    versions.sync_depth([(3, 1), (67, 32)].into_iter());
    let both = versions.lamps;
    assert_eq!(versions.dirty_faces[0][0], 33_u32 << 24_u32);
    versions.sync_depth([(67, 32), (3, 1)].into_iter());
    assert_eq!(versions.lamps, both);
    versions.sync_depth(std::iter::once((67, 32)));
    let single = versions.lamps;
    assert_ne!(single, both);
    versions.sync_depth(std::iter::empty());
    assert_ne!(versions.lamps, single);
    assert_eq!(versions.dirty_faces, [[0; 4]; 4]);
}
