//! One held sphere and one unrelated body protect the handoff ownership
//! transaction: wrong/repeated handovers cannot release, clone or consume items.
//! No assets, GPU, map bake or simulation campaign; cost is milliseconds.

use glam::Vec3;

use crate::engine::collision_index::CollisionIndex;
use crate::engine::entities::{EntityWorld, WorldContext};
use crate::engine::interact::nearest_target;
use crate::engine::level::{ActionDef, LevelDef, WalkableFloor};
use crate::engine::physics::{BodyMotion, ItemWorld, PhysicsDef, ShapeDef};

#[test]
fn handoff_transfers_only_the_exact_currently_held_body_once() -> Result<(), String> {
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"carry","name":"Carry","spawn":{"x":0,"z":0}}"#).map_err(|error| error.to_string())?;
    let mut world = ItemWorld::from_level(&level, &[]);
    let definition = PhysicsDef {
        motion: BodyMotion::Dynamic,
        pickup: true,
        shape: Some(ShapeDef::Sphere { radius: 0.1 }),
        ..PhysicsDef::default()
    };
    let bounds = (Vec3::new(-0.1, 0.0, -0.1), Vec3::new(0.1, 0.2, 0.1));
    world.spawn_authored(1, &definition, bounds, Vec3::new(0.0, 1.4, -1.0), 0.0, 1.0)?;
    world.spawn_authored(2, &definition, bounds, Vec3::new(2.0, 1.4, -1.0), 0.0, 1.0)?;
    assert!(
        !world.transfer_held(1),
        "an unheld body cannot be claimed by an NPC"
    );
    assert!(
        world.pickup(1, Vec3::new(0.0, 1.5, 0.0), Vec3::NEG_Z, 0.0),
        "fixture sphere is reachable"
    );
    assert!(
        !world.transfer_held(2),
        "the wrong object must leave ownership intact"
    );
    assert_eq!(
        world.held(),
        Some(1),
        "a refusal must preserve the player's actual hold"
    );
    assert!(
        world.transfer_held(1),
        "the exact held item transfers atomically"
    );
    assert!(world.held().is_none(), "no stale player ownership remains");
    assert!(
        !world.contains_body(1),
        "the handed item no longer has pickup or simulation ownership"
    );
    assert!(world.contains_body(2), "unrelated items remain physical");
    assert!(
        !world.transfer_held(1),
        "repeated interaction cannot consume another item"
    );
    Ok(())
}

#[test]
fn retired_carry_actor_reset_restores_interaction_navigation_and_empty_hands() -> Result<(), String>
{
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"carry_reset","name":"Carry reset","spawn":{"x":0,"z":0},"rooms":[{"x":-2,"z":-4,"width":12,"depth":8}],"props":[
      {"id":"caretaker","model":"mannequin","x":0,"z":-2,"size":[0.6,1.8,0.4],"solid":false,"components":[
        {"component":"interactable","prompt":"Talk"},
        {"component":"nav_agent","radius":0.2,"speed_mps":1,"height":1.8},
        {"component":"ai","behavior":"idler"},
        {"component":"carry","item":"requested","socket":"hand.R","idle_clip":"carry_idle","walk_clip":"carry_walk"}
      ]},
      {"id":"requested","model":"core:crate","x":2,"physics":{"motion":"dynamic","pickup":true}}
    ],"sequences":[{"id":"leave","steps":[{"step":"move","x":6,"z":-2,"speed":3}]}]}"#).map_err(|error| error.to_string())?;
    let mut world = EntityWorld::from_level(&level);
    let handle = world.handle_of("caretaker").ok_or("missing caretaker")?;
    world.confirm_handoff("caretaker", "requested");
    move_caretaker(&mut world, &WalkableFloor::from_level(&level));
    assert_eq!(
        aimed_at(&world, 6.0),
        Some("caretaker"),
        "ordinary movement must publish the caretaker at the destination"
    );
    assert!(
        aimed_at(&world, 0.0).is_none(),
        "ordinary movement must clear the authored aim position before reset"
    );
    world.confirm_carry_retired("caretaker");
    assert!(
        world
            .components()
            .carries
            .get(handle)
            .is_some_and(|carry| carry.retired),
        "hidden retirement is recorded"
    );
    world.reset_runtime();
    let carry = world
        .components()
        .carries
        .get(handle)
        .ok_or("missing reset carry")?;
    assert!(
        !carry.retired && carry.item.is_none(),
        "full reset restores authored ownership"
    );
    assert!(
        world
            .ai()
            .agent("caretaker")
            .is_some_and(|agent| !agent.frozen()),
        "the authored AI survives retirement and resets"
    );
    assert!(
        world
            .interactables()
            .items()
            .iter()
            .any(|item| item.id == "caretaker" && item.enabled),
        "the player can repeat the quest after reset"
    );
    assert_eq!(
        aimed_at(&world, 0.0),
        Some("caretaker"),
        "reset must restore aim bounds immediately, even for a freshly idle AI"
    );
    assert!(
        aimed_at(&world, 6.0).is_none(),
        "the departed interaction proxy cannot survive reset"
    );
    Ok(())
}

fn aimed_at(world: &EntityWorld, x: f32) -> Option<&str> {
    let items = world.interactables().items();
    nearest_target(Vec3::new(x, 1.5, 0.0), Vec3::NEG_Z, items, &[], &[])
        .and_then(|index| items.get(index))
        .map(|item| item.id.as_str())
}

// Run the ordinary sequence so the reset begins with a displaced aim proxy.
fn move_caretaker(world: &mut EntityWorld, floor: &WalkableFloor) {
    let report = world.dispatch_on(
        "caretaker",
        &[ActionDef::StartSequence {
            sequence: "leave".to_string(),
            target: None,
        }],
    );
    assert_eq!(report.sequences_started, 1);
    let index = CollisionIndex::empty();
    let context = WorldContext {
        player_walk_speed: 3.75,
        delta_seconds: 0.05,
        feet_from: Vec3::ZERO,
        feet: Vec3::ZERO,
        eye: Vec3::new(0.0, 1.6, 0.0),
        body_height: 1.8,
        body_half: crate::engine::collision::PLAYER_RADIUS,
        form_model: None,
        walls: &[],
        index: &index,
        floor,
        nav: None,
    };
    // The six-metre route at 3 m/s needs two seconds plus a completion tick.
    assert!(
        (0_u8..48).any(|_| world.tick(&context).sequences_completed == 1),
        "the caretaker must finish the leave sequence"
    );
}

// Repeated pickup/putdown must reuse one key and reset to the original source
// location, not the last socket. One small sphere, no renderer or map bake.
#[test]
fn released_npc_item_keeps_original_reset_pose_and_single_key() -> Result<(), String> {
    use crate::engine::physics::ItemPose;
    let level=LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"release","name":"Release","spawn":{"x":8,"z":8}}"#).map_err(|error|error.to_string())?;
    let mut physics = ItemWorld::from_level(&level, &[]);
    let definition = PhysicsDef {
        motion: BodyMotion::Dynamic,
        pickup: true,
        reset_group: Some("parcel".into()),
        shape: Some(ShapeDef::Sphere { radius: 0.1 }),
        ..PhysicsDef::default()
    };
    let bounds = (Vec3::splat(-0.1), Vec3::splat(0.1));
    let authored = ItemPose {
        position: Vec3::new(0.0, 1.0, 0.0),
        rotation: glam::Quat::IDENTITY,
    };
    let live = ItemPose {
        position: Vec3::new(2.0, 1.0, 0.0),
        ..authored
    };
    physics.restore_transferred(7, &definition, bounds, authored, live, 1.0)?;
    assert_eq!(
        physics.snapshots().len(),
        1,
        "one original key, one solver body"
    );
    assert!(
        physics
            .restore_transferred(7, &definition, bounds, authored, live, 1.0)
            .is_err(),
        "duplicate release cannot replace live ownership"
    );
    let report = physics.reset_group("parcel")?;
    assert_eq!(report.reset_count, 1);
    let body = physics
        .snapshots()
        .into_iter()
        .next()
        .ok_or("missing released body")?;
    assert!(
        body.pose.position.distance(authored.position) < 0.001,
        "reset retains original source placement"
    );
    Ok(())
}

// A protected prop and one ordinary rigid body exercise actual solver contact,
// NPC transfer, checkpoint restore and reset in the same tiny in-memory room.
// These few steps need no assets, rendering or map bake.
#[test]
fn npc_only_prop_blocks_motion_until_npc_transfer_and_stays_at_release() -> Result<(), String> {
    use crate::engine::physics::{FIXED_STEP, ItemPose, PlayerContext};
    use glam::Quat;

    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"npc_item","name":"NPC item","spawn":{"x":2,"z":0},"rooms":[{"x":-3,"z":-3,"width":6,"depth":6,"height":4}]}"#).map_err(|error| error.to_string())?;
    let mut world = ItemWorld::from_level(&level, &[]);
    let mut fresh = ItemWorld::from_level(&level, &[]);
    let ordinary = PhysicsDef {
        motion: BodyMotion::Dynamic,
        pickup: true,
        shape: Some(ShapeDef::Cuboid {
            half_extents: [0.25; 3],
        }),
        ..PhysicsDef::default()
    };
    let protected = PhysicsDef {
        npc_only_movement: true,
        reset_group: Some("parcel".into()),
        ..ordinary.clone()
    };
    let bounds = (Vec3::splat(-0.25), Vec3::splat(0.25));
    let start = ItemPose {
        position: Vec3::new(0.0, 0.3, -1.0),
        rotation: Quat::IDENTITY,
    };
    let away = PlayerContext {
        half: crate::engine::collision::PLAYER_RADIUS,
        eye: Vec3::new(2.0, 1.6, 0.0),
        feet: Vec3::new(2.0, 0.0, 0.0),
        height: 1.8,
        view: Vec3::NEG_Z,
        yaw: 0.0,
        active: true,
    };

    world.spawn_authored(1, &protected, bounds, start.position, 0.0, 1.0)?;
    verify_npc_item_player_contact(&mut world, start.position, away)?;

    verify_npc_item_impact(&mut world, &ordinary, bounds, start.position, away)?;

    assert!(
        world.remove_movable(1),
        "NPC transfer must remove the fixed solver body"
    );
    let released = ItemPose {
        position: Vec3::new(-1.0, 1.1, 1.0),
        rotation: Quat::from_rotation_y(0.4),
    };
    world.restore_transferred(1, &protected, bounds, start, released, 1.0)?;
    for _ in 0_u8..20 {
        world.step(FIXED_STEP, away, &[]);
    }
    let snapshot = world
        .snapshots()
        .into_iter()
        .find(|body| body.key == 1)
        .ok_or("missing released item")?;
    assert_eq!(
        snapshot.pose.position, released.position,
        "gravity must not move the NPC's placed item"
    );
    assert!(
        snapshot
            .pose
            .rotation
            .abs_diff_eq(released.rotation, 1.0e-6),
        "release must preserve orientation"
    );
    assert!(
        snapshot.dormant,
        "release must restore the fixed solver state"
    );
    assert!(
        world
            .physical_bodies()
            .any(|body| body.key == 1 && body.sleeping)
    );
    let transitioned = world.npc_placed_pose(1).ok_or("Missing transition pose")?;

    fresh.spawn_authored(1, &protected, bounds, start.position, 0.0, 1.0)?;
    verify_npc_item_persistence(&mut world, &mut fresh, start.position, transitioned)
}

fn verify_npc_item_persistence(
    world: &mut ItemWorld,
    fresh: &mut ItemWorld,
    start: Vec3,
    transitioned: crate::engine::physics::ItemPose,
) -> Result<(), String> {
    let authored = [(1, "parcel".into(), "fixture".into())];
    assert!(
        world.remove(2),
        "remove the control body before checkpointing"
    );
    let saved = world.checkpoint(&authored)?;
    assert!(fresh.restore_npc_placed_pose(1, transitioned));
    assert_eq!(fresh.body_center(1), Some(transitioned.position));
    fresh.restore_checkpoint(&authored, &saved)?;
    assert_eq!(
        fresh.body_center(1),
        Some(transitioned.position),
        "restore must keep the released pose"
    );
    assert!(
        !fresh.activate(1),
        "restore must keep the movement restriction"
    );
    let reset = fresh.reset_group("parcel")?;
    assert_eq!(reset.reset_count, 1);
    assert_eq!(
        fresh.body_center(1),
        Some(start),
        "group reset must keep the authored pose"
    );
    assert!(
        fresh.body_is_dormant(1),
        "group reset must preserve fixed behavior"
    );
    Ok(())
}

fn verify_npc_item_player_contact(
    world: &mut ItemWorld,
    position: Vec3,
    away: crate::engine::physics::PlayerContext,
) -> Result<(), String> {
    use crate::engine::physics::{FIXED_STEP, PlayerContext};
    let probe_eye = Vec3::new(0.0, 0.3, 0.0);
    assert!(
        !world.pickup(1, probe_eye, Vec3::NEG_Z, 0.0),
        "player pickup must fail"
    );
    assert!(
        world.nearest_activation(probe_eye, Vec3::NEG_Z).is_none(),
        "Interact must not offer activation"
    );
    assert!(
        !world.strike_body(1, Vec3::NEG_Z, position),
        "player impulses must fail"
    );
    assert_eq!(
        world.activate_group("parcel")?.activated_count,
        0,
        "remote activation must keep it fixed"
    );

    let player = PlayerContext {
        eye: Vec3::new(0.0, 1.6, 0.0),
        feet: Vec3::ZERO,
        ..away
    };
    world.sync_context(player, &[]);
    let blocked_eye = world.constrain_player_eye(PlayerContext {
        eye: Vec3::new(0.0, 1.6, -1.2),
        feet: Vec3::new(0.0, 0.0, -1.2),
        ..player
    });
    assert!(blocked_eye.z > -0.75, "the fixed prop must stop the player");
    world.step(
        FIXED_STEP,
        PlayerContext {
            eye: blocked_eye,
            feet: Vec3::new(0.0, 0.0, blocked_eye.z),
            ..player
        },
        &[],
    );
    Ok(())
}

fn verify_npc_item_impact(
    world: &mut ItemWorld,
    ordinary: &PhysicsDef,
    bounds: (Vec3, Vec3),
    position: Vec3,
    away: crate::engine::physics::PlayerContext,
) -> Result<(), String> {
    use crate::engine::physics::FIXED_STEP;
    let ordinary_position = Vec3::new(0.0, 0.3, 0.5);
    world.sync_context(away, &[]);
    world.spawn(2, ordinary, bounds, ordinary_position, 0.0, 1.0)?;
    assert_eq!(
        world.nearest_pickup(Vec3::new(0.0, 0.3, 1.5), Vec3::NEG_Z),
        Some(2),
        "ordinary prop still admits pickup"
    );
    assert!(world.set_fixture_velocity(2, Vec3::new(0.0, 0.0, -5.0), Vec3::ZERO));
    for _ in 0_u8..45 {
        world.step(FIXED_STEP, away, &[]);
    }
    let impacting = world.body_center(2).ok_or("missing ordinary body")?;
    assert!(
        (-0.55..0.0).contains(&impacting.z),
        "ordinary prop must travel and be stopped by contact, got {impacting:?}"
    );
    assert_eq!(
        world.body_center(1),
        Some(position),
        "player and body contact must leave the anchor exact"
    );

    Ok(())
}

// Explicit actor poses previously disappeared behind the idle AI cue. One
// asset-free actor protects pose ownership, completion, navigation and reset;
// no nav bake or renderer is needed, and two ticks cost milliseconds.
#[test]
fn explicit_actor_pose_releases_to_locomotion_and_reset() -> Result<(), String> {
    let level=LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"pose","name":"Pose","spawn":{"x":4,"z":4},"rooms":[{"width":5,"depth":5}],"props":[{"id":"actor","model":"mannequin","x":1,"z":1,"solid":false,"components":[{"component":"animation","clip":"pose_stand"},{"component":"nav_agent","radius":0.2,"speed_mps":1},{"component":"ai","behavior":"idler"}]}]}"#).map_err(|error|error.to_string())?;
    let mut world = EntityWorld::from_level(&level);
    let index = CollisionIndex::empty();
    let floor = WalkableFloor::from_level(&level);
    let context = WorldContext {
        player_walk_speed: 3.75,
        delta_seconds: 0.01,
        feet_from: Vec3::new(4.0, 0.0, 4.0),
        feet: Vec3::new(4.0, 0.0, 4.0),
        eye: Vec3::new(4.0, 1.6, 4.0),
        body_height: 1.8,
        body_half: crate::engine::collision::PLAYER_RADIUS,
        form_model: None,
        walls: &[],
        index: &index,
        floor: &floor,
        nav: None,
    };
    let action = ActionDef::PlayAnimation {
        target: Some("actor".into()),
        clip: Some("pick_up_floor".into()),
        looped: false,
    };
    let _performed = world.dispatch_actions(std::slice::from_ref(&action), None);
    let _first = world.tick(&context);
    assert!(
        world
            .ai()
            .agents()
            .iter()
            .any(crate::engine::ai::AiAgent::frozen),
        "explicit pose owns the actor"
    );
    world.notify_animation_complete("actor", "pick_up_floor");
    let _complete = world.tick(&context);
    assert!(
        world.ai().agents().iter().all(|agent| !agent.frozen()),
        "finished one-shot releases locomotion"
    );
    let _performed_again = world.dispatch_actions(&[action], None);
    let _second_pose = world.tick(&context);
    let _navigation = world.dispatch_actions(
        &[ActionDef::Navigate {
            target: "actor".into(),
            position: [2.0, 0.0, 1.0],
            speed_mps: None,
        }],
        None,
    );
    let _resumed = world.tick(&context);
    assert!(
        world.ai().agents().iter().all(|agent| !agent.frozen()),
        "navigation releases an authored pose"
    );
    world.reset_runtime();
    assert!(
        world.animation_override("actor").is_none(),
        "reset cancels pose ownership"
    );
    Ok(())
}
