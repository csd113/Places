//! Detached pickup, switch and sweep regressions without a loaded map or socket.

use super::{
    Aim, BTreeMap, CollisionIndex, MemberSight, Mutex, SharedItem, SharedPickupShape, WallAabb,
};
use crate::engine::interact::Interactable;
use crate::engine::physics::{PhysicsDef, SharedBody};
use crate::engine::spatial::Aabb;
use crate::game::multiplayer::Role;
use glam::{Quat, Vec3};

fn sample(position: Vec3) -> SharedBody {
    SharedBody::placed(position, Quat::IDENTITY)
}

fn fixture() -> Result<(MemberSight, SharedItem), String> {
    let shape = SharedPickupShape::new(
        &PhysicsDef::default(),
        (Vec3::splat(-0.2), Vec3::splat(0.2)),
        1.0,
    )?;
    let item = SharedItem {
        slot: 7,
        native_key: 70,
        version: 0,
        holder: None,
        driver: Role::Host,
        body: sample(Vec3::new(0.0, 0.8, -1.6)),
    };
    let sight = MemberSight {
        walls: Vec::new(),
        index: Mutex::new(CollisionIndex::build(&[])),
        motion_walls: Vec::new(),
        motion_index: Mutex::new(CollisionIndex::build(&[])),
        doors: Vec::new(),
        items: BTreeMap::from([(item.slot, shape)]),
        fixed: BTreeMap::new(),
        switches: BTreeMap::new(),
        targets: Vec::new(),
    };
    Ok((sight, item))
}

#[test]
fn detached_pickup_requires_both_an_exact_hit_and_a_clear_room() -> Result<(), String> {
    let (mut sight, item) = fixture()?;
    let eye = Vec3::new(0.0, 0.8, 0.0);
    let direct = Aim::new(eye, Vec3::NEG_Z);
    let miss = Aim::new(eye, Vec3::new(0.40, 0.0, -1.0).normalize());
    assert!(sight.pickup_visible(direct, item.slot, std::iter::once(item)));
    assert!(!sight.pickup_visible(miss, item.slot, std::iter::once(item)));
    sight
        .walls
        .push(WallAabb::with_y(-1.0, 0.0, -1.0, 2.0, 2.0, 0.15));
    sight.index = Mutex::new(CollisionIndex::build(&sight.walls));
    assert!(!sight.pickup_visible(direct, item.slot, std::iter::once(item)));
    Ok(())
}

// Both endpoints clear the thin wall. Only the continuous sweep catches it.
// Sliding with normal millimetre-scale floor contact must remain possible.
#[test]
fn detached_prop_sweep_rejects_tunnelling_and_accepts_support_contact() -> Result<(), String> {
    let (mut sight, item) = fixture()?;
    let source = sample(Vec3::new(-0.7, 0.198, 0.0));
    let destination = sample(Vec3::new(0.7, 0.198, 0.0));
    sight
        .motion_walls
        .push(WallAabb::with_y(-2.0, -0.2, -2.0, 4.0, 0.2, 4.0));
    sight.motion_index = Mutex::new(CollisionIndex::build(&sight.motion_walls));
    assert!(sight.motion_clear(item.slot, source, destination, std::iter::once(item)));
    sight
        .motion_walls
        .push(WallAabb::with_y(-0.01, 0.0, -1.0, 0.02, 2.0, 2.0));
    sight.motion_index = Mutex::new(CollisionIndex::build(&sight.motion_walls));
    assert!(sight.motion_clear(item.slot, source, source, std::iter::once(item)));
    assert!(sight.motion_clear(item.slot, destination, destination, std::iter::once(item)));
    assert!(!sight.motion_clear(item.slot, source, destination, std::iter::once(item)));
    Ok(())
}

// A second shared crate is solid to a detached sweep, including when both
// endpoints are clear. The same crate can still be used as a support surface.
#[test]
fn detached_motion_respects_committed_prop_shapes_and_stack_contact() -> Result<(), String> {
    let (mut sight, item) = fixture()?;
    let other = SharedItem {
        slot: 8,
        native_key: 80,
        body: sample(Vec3::new(0.0, 0.2, 0.0)),
        ..item
    };
    let shape = SharedPickupShape::new(
        &PhysicsDef::default(),
        (Vec3::splat(-0.2), Vec3::splat(0.2)),
        1.0,
    )?;
    let _previous = sight.items.insert(other.slot, shape);
    let start = sample(Vec3::new(-0.7, 0.2, 0.0));
    let end = sample(Vec3::new(0.7, 0.2, 0.0));
    assert!(sight.motion_clear(item.slot, start, start, [item, other].into_iter()));
    assert!(sight.motion_clear(item.slot, end, end, [item, other].into_iter()));
    assert!(!sight.motion_clear(item.slot, start, end, [item, other].into_iter()));

    let above = sample(Vec3::new(-0.7, 0.598, 0.0));
    let past = sample(Vec3::new(0.7, 0.598, 0.0));
    assert!(sight.motion_clear(item.slot, above, past, [item, other].into_iter()));
    Ok(())
}

fn control(id: &str, z: f32) -> Interactable {
    Interactable {
        id: id.into(),
        display_name: id.into(),
        prompt: String::new(),
        reach: 4.0,
        anchor: Vec3::new(0.0, 1.0, z),
        bounds: Aabb {
            min: [-0.15, 0.6, z - 0.05],
            max: [0.15, 1.0, z + 0.05],
        },
        yaw_degrees: 0.0,
        size: [0.30, 0.40, 0.10],
        own_box: None,
        door_index: None,
        leaf_range: None,
        body_range: None,
        enabled: true,
    }
}

#[test]
fn detached_switch_respects_the_first_prop_or_interactable() -> Result<(), String> {
    let (mut sight, item) = fixture()?;
    let direct = Aim::new(Vec3::new(0.0, 0.8, 0.0), Vec3::NEG_Z);
    let _previous = sight.switches.insert(5, "switch".into());
    sight.targets.push(control("switch", -2.0));
    assert!(sight.switch_visible(direct, 5, std::iter::empty()));
    assert!(!sight.switch_visible(direct, 5, std::iter::once(item)));
    sight.targets.push(control("other", -1.0));
    assert!(!sight.switch_visible(direct, 5, std::iter::empty()));
    Ok(())
}
