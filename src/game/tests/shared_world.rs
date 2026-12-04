//! Host ownership and disconnected/re-entered baselines without sockets or maps.

use super::{MemberWorld, Role, SharedBody, SharedItem, SharedLighting, SharedWorld, WorldFrame};
use glam::{Quat, Vec3};
use std::collections::{BTreeMap, BTreeSet};

fn layout() -> MemberWorld {
    let item = SharedItem {
        slot: 7,
        native_key: 70,
        version: 0,
        holder: None,
        driver: Role::Host,
        body: SharedBody::placed(Vec3::ZERO, Quat::IDENTITY),
    };
    MemberWorld {
        items: BTreeMap::from([(item.slot, item)]),
        lights: SharedLighting::default(),
        light_version: 0,
        changed_items: BTreeSet::new(),
        changed_lights: BTreeMap::new(),
        motion_leases: BTreeMap::new(),
    }
}

// A second peer cannot take a granted prop, and a stale request or motion
// cannot change ownership or position after the accepted release.
#[test]
fn shared_prop_leases_are_exclusive_and_revision_bound() -> Result<(), String> {
    let mut member = layout();
    let held = member.claim(Role::Host, 7, 0).ok_or("Host claim refused")?;
    assert!(member.claim(Role::Guest, 7, held.version).is_none());
    let moved = SharedBody::placed(Vec3::X, Quat::IDENTITY);
    assert!(
        member
            .motion(Role::Guest, 7, held.version, moved, false)
            .is_none()
    );
    let released = member
        .motion(Role::Host, 7, held.version, moved, true)
        .ok_or("Release refused")?;
    assert!(member.claim(Role::Guest, 7, held.version).is_none());
    let guest = member
        .claim(Role::Guest, 7, released.version)
        .ok_or("Guest claim refused")?;
    assert_eq!(guest.holder, Some(Role::Guest));
    assert_eq!(guest.body, moved);
    let mut falling = moved;
    falling.linear = [0.0, -1.0, 0.0];
    falling.resting = false;
    let drop = member
        .motion(Role::Guest, 7, guest.version, falling, true)
        .ok_or("Guest release refused")?;
    let transferred = member
        .finish_remote_drop(7, false)
        .ok_or("Resident host handoff refused")?;
    assert_eq!(transferred.body, falling);
    assert_eq!(transferred.driver, Role::Host);
    assert!(transferred.version > drop.version);
    assert!(!member.motion_allowed(7, drop.version, falling));
    Ok(())
}

// Leaving a member releases the remote lease without discarding its last
// committed pose. A reconnect gets that pose in the new visit's snapshot.
#[test]
fn reconnect_baseline_retains_the_last_committed_prop_pose() -> Result<(), String> {
    let mut host = SharedWorld::default();
    host.arrival("annex".into(), 1, Some(layout()))?;
    let member = host
        .members
        .get_mut("annex")
        .ok_or("Missing shared member")?;
    let lease = member
        .claim(Role::Guest, 7, 0)
        .ok_or("Guest claim refused")?;
    let moved = SharedBody::placed(Vec3::X, Quat::IDENTITY);
    let _accepted = member
        .motion(Role::Guest, 7, lease.version, moved, false)
        .ok_or("Motion refused")?;
    assert_eq!(host.departed().len(), 1);
    host.arrival("annex".into(), 2, None)?;
    let (_, epoch, frame) = host.outgoing().ok_or("Missing reconnect baseline")?;
    assert_eq!(epoch, 2);
    let WorldFrame::Records {
        items,
        lights: _,
        light_version: _,
        ready: false,
    } = frame
    else {
        return Err("Missing baseline item frame".into());
    };
    let record = items.first().ok_or("No prop in reconnect baseline")?;
    assert_eq!(record.body, moved);
    assert_eq!(record.holder, None);
    assert_eq!(record.driver, Role::Host);
    assert!(record.version > lease.version);
    let mut guest = SharedWorld {
        replica: Some(layout()),
        ..SharedWorld::default()
    };
    assert!(
        !guest.validate_frame(&[], &[], true),
        "an early baseline terminator cannot open the visit"
    );
    assert!(guest.validate_frame(&items, &[], false));
    assert!(guest.validate_frame(&[], &[], true));
    Ok(())
}
