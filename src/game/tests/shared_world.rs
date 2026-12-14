//! Host ownership and disconnected/re-entered baselines without sockets or maps.

use super::{MemberWorld, Role, SharedBody, SharedItem, SharedLighting, SharedWorld, WorldFrame};
use crate::engine::entities::horde::RoundStatus;
use glam::{Quat, Vec3};
use std::collections::{BTreeMap, BTreeSet};

fn peer_fixture() -> crate::engine::entities::horde::PeerStatus {
    crate::engine::entities::horde::PeerStatus {
        health: crate::engine::health::HealthState::default(),
        points: 0,
        ammo: crate::engine::rules::pistol::MagazineState::default().readout(),
        notice: None,
        request: 0,
    }
}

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

#[test]
fn group_reset_revokes_only_committed_props_and_supersedes_guest_motion() -> Result<(), String> {
    let mut member = layout();
    let guest = member
        .claim(Role::Guest, 7, 0)
        .ok_or("Guest claim refused")?;
    let unrelated = SharedItem {
        slot: 8,
        native_key: 80,
        holder: None,
        driver: Role::Host,
        ..guest
    };
    let _old = member.items.insert(unrelated.slot, unrelated);
    let _claimed = member.delta();
    let moved = SharedBody::placed(Vec3::X, Quat::IDENTITY);
    let _motion = member.motion(Role::Guest, 7, guest.version, moved, false);
    member.reset_items(&[70], |_| Some(guest.body))?;
    assert!(!member.motion_allowed(7, guest.version, moved));
    assert!(
        member
            .motion(Role::Guest, 7, guest.version, moved, true)
            .is_none()
    );
    assert!(member.claim(Role::Guest, 7, guest.version).is_none());
    assert_eq!(member.items.get(&8), Some(&unrelated));
    let Some(WorldFrame::Records {
        items,
        lights: _,
        light_version: _,
        ready: false,
    }) = member.delta()
    else {
        return Err("Missing reset delta".into());
    };
    assert_eq!(
        items,
        [SharedItem {
            version: guest.version.saturating_add(1),
            driver: Role::Host,
            holder: None,
            ..guest
        }]
    );
    assert!(member.delta().is_none());
    Ok(())
}

// Bounds the actual serialized scene shape, including the largest supported
// actor and board counts, without a renderer, network or authored map fixture.
#[test]
fn horde_scene_fits_the_dedicated_transport_frame() -> Result<(), String> {
    use serde_json::json;

    let actors: Vec<_> = (0..crate::engine::render::MAX_CHARACTERS.saturating_sub(2))
        .map(|offset| json!({
            "id": format!("horde:zombie:{}:{}", 10_000_000_000_000_000_000_u64.saturating_add(u64::try_from(offset).unwrap_or_default()), u64::MAX),
            "robot": false, "position": [-12_345.678_f32, 0.000_032_876_54_f32, 87_654.32_f32],
            "yaw": 357.302_12_f32,
            "cue": {"clip":"zombie", "speed": 2.134_235_f32, "swing": 0.785_210_5_f32, "flinch": 0.918_734_1_f32},
        }))
        .collect();
    let boards: Vec<_> = (0..crate::engine::level::MAX_LEVEL_PHYSICS_PROPS)
        .map(|offset| {
            json!({
                "key": u64::MAX.saturating_sub(u64::try_from(offset).unwrap_or_default()),
                "loose": {"position": [-12_345.678_f32, 0.000_032_876_54_f32, 87_654.32_f32],
                          "rotation": [0.5_f32, -0.5_f32, 0.5_f32, 0.5_f32]}
            })
        })
        .collect();
    let scene = serde_json::from_value::<super::horde::Scene>(json!({
        "state": {"version": 1_u8, "run": 1_u64, "round": 2_u16,
                  "total": 256_u16, "defeated": 0_u16, "stalled": false},
        "peer": peer_fixture(),
        "actors": actors, "boards": boards,
    }))
    .map_err(|error| error.to_string())?;
    assert!(scene.valid());
    let message = super::super::transport::Control::Play {
        event: super::super::transport::PlayMessage::Horde {
            epoch: u32::MAX,
            scene: Box::new(scene),
        },
    };
    let bytes = serde_json::to_vec(&message).map_err(|error| error.to_string())?;
    let len = u32::try_from(bytes.len()).map_err(|error| error.to_string())?;
    assert!(super::super::transport::is_frame_length_valid(3, len));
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
    assert_eq!(host.departed("annex", 1).len(), 1);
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

#[test]
fn peer_guidance_cannot_cross_a_rejoin() -> Result<(), String> {
    let mut host = SharedWorld::default();
    host.arrival("annex".into(), 1, None)?;
    let sender = host.guidance_sender().ok_or("Missing visit")?;
    let message = || super::PeerGuidance {
        title: "Hint".into(),
        lines: vec!["Marker".into()],
    };
    sender
        .try_send(message())
        .map_err(|error| error.to_string())?;
    let (_, epoch, frame) = host.outgoing().ok_or("Missing message")?;
    assert!(frame.valid() && frame.is_bulk());
    assert!(matches!(frame, WorldFrame::Guidance { title: _, lines: _ }));
    host.retry(frame);
    let _released = host.departed("annex", epoch);
    host.arrival("annex".into(), 2, None)?;
    assert!(sender.try_send(message()).is_err());
    assert!(host.outgoing().is_none());
    assert!(
        !WorldFrame::Guidance {
            title: "Hint".into(),
            lines: vec![]
        }
        .valid()
    );
    Ok(())
}

// Covers the independent Horde wire version and semantic bounds using only
// in-memory frames. The ordinary world frame tests do not exercise these fields.
#[test]
fn horde_baseline_rejects_incompatible_and_impossible_wire_state() -> Result<(), String> {
    use serde_json::{Value, json};

    let encoded = json!({
        "state": {"version": 1_u8, "run": 1_u64, "round": 2_u16,
                  "total": 256_u16, "defeated": 256_u16, "stalled": false},
        "peer": peer_fixture(),
        "actors": [], "boards": []
    });
    let valid = |value: Value| {
        serde_json::from_value::<super::horde::Scene>(value).is_ok_and(|scene| scene.valid())
    };
    assert!(valid(encoded.clone()));
    for (field, value) in [
        ("version", 2_u16),
        ("run", 0_u16),
        ("round", 0_u16),
        ("total", 257_u16),
        ("defeated", 257_u16),
    ] {
        let mut invalid = encoded.clone();
        *invalid
            .get_mut("state")
            .and_then(|state| state.get_mut(field))
            .ok_or("Missing Horde fixture field")? = json!(value);
        assert!(!valid(invalid), "accepted invalid Horde {field}");
    }
    Ok(())
}

// A few state transitions protect reset and rejoin from retaining or applying
// the wrong Horde run. No sockets, assets, or simulation are needed.
#[test]
fn horde_reset_and_rejoin_preserve_the_current_authoritative_run() -> Result<(), String> {
    let start = RoundStatus {
        number: 1,
        total: 2,
        defeated: 0,
        stalled: false,
    };
    let advanced = RoundStatus { number: 2, ..start };
    let mut host = SharedWorld::default();
    let mut guest = SharedWorld::default();
    let now = std::time::Instant::now();
    let later = now
        .checked_add(std::time::Duration::from_secs(1))
        .ok_or("Invalid fixture time")?;
    host.arrival("annex".into(), 3, None)?;
    assert_eq!(host.outgoing_horde("different", 0, advanced, now)?, None);
    let (epoch, _old) = host
        .outgoing_horde("annex", 0, advanced, now)?
        .ok_or("Missing first Horde baseline")?;
    assert_eq!(epoch, 3);
    host.horde_state_sent(now);
    guest.ready = true;
    assert!(guest.guest_can_play());
    assert_eq!(host.outgoing_horde("annex", 0, advanced, now)?, None);

    let (_, reset) = host
        .outgoing_horde("annex", 1, start, later)?
        .ok_or("Missing Horde reset baseline")?;
    host.horde_state_sent(later);

    assert_eq!(host.departed("annex", 3), []);
    guest.reset_baseline();
    assert!(!guest.guest_can_play());
    host.arrival("annex".into(), 0, None)?;
    assert_eq!(
        host.outgoing_horde("annex", 1, start, later)?,
        Some((0, reset))
    );

    host.replace_host_horde_world();
    let (_, replacement) = host
        .outgoing_horde("annex", 0, start, later)?
        .ok_or("Missing reloaded Horde baseline")?;
    assert_ne!(replacement, reset);
    Ok(())
}
