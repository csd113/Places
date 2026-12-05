//! Essential reconstruction regression: actual Luau closure locals and once-only
//! startup and full-precision numeric locals survive disk JSON and a fresh VM,
//! plus held item ownership survives fresh solver keys and a loose prop moved
//! inside the player hull by restoration refuses admission.
//! Existing scripting/hold tests cover live sessions, not reconstruction. Tiny CPU worlds
//! and a single sphere each, no filesystem, model decode, render or map bake.
use crate::engine::{
    collision_index::CollisionIndex,
    entities::{EntityWorld, WorldContext},
    level::{ActionDef, LevelDef, WalkableFloor},
    physics::{BodyMotion, ItemPose, ItemWorld, PhysicsDef, PlayerContext, ShapeDef},
    project::ProjectPath,
    scripting::ScriptSource,
};
use glam::{Quat, Vec3};

#[test]
fn checkpoint_reconstructs_luau_locals_without_replaying_start() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"checkpoint_script","name":"Checkpoint","spawn":{"x":2,"z":2},"rooms":[{"width":4,"depth":4}],"props":[{"id":"quest","model":"core:chair","x":1,"z":1,"components":[{"component":"state","name":"count","value":0}]}]}"#).map_err(|problem|problem.to_string())?;
    let path = ProjectPath::new("scripts/quest.luau".into())?;
    level.script_sources.push(ScriptSource {path:path.clone(),source:"local count=0; local ratio=0.12345678901234567; return {start=function(api) api.set_state('quest','count',100) end, entered=function(api) if ratio ~= 0.12345678901234567 then error('Checkpoint lost number precision') end; count+=1; api.set_state('quest','count',count) end,checkpoint_state=function() return {count=count,ratio=ratio} end,restore_state=function(saved) count=saved.count; ratio=saved.ratio end}".into()});
    let mut original = EntityWorld::from_level(&level);
    tick(&mut original, &level);
    let _request = original.dispatch_on(
        "quest",
        &[ActionDef::RunScript {
            script: path.clone(),
            handler: "entered".into(),
        }],
    );
    tick(&mut original, &level);
    let encoded =
        serde_json::to_vec(&original.checkpoint()?).map_err(|problem| problem.to_string())?;
    let snapshot = serde_json::from_slice(&encoded).map_err(|problem| problem.to_string())?;
    let mut restored = EntityWorld::from_level(&level);
    restored.restore_checkpoint(&snapshot)?;
    let _publication = restored.take_commands();
    tick(&mut restored, &level);
    let handle = restored.handle_of("quest").ok_or("Missing quest")?;
    let count = |world: &EntityWorld| {
        world
            .components()
            .states
            .get(handle)
            .and_then(|bag| bag.get("count"))
            .and_then(crate::engine::entities::components::StateValue::as_int)
    };
    assert_eq!(
        count(&restored),
        Some(1),
        "startup actions must not run again after resume"
    );
    let _next = restored.dispatch_on(
        "quest",
        &[ActionDef::RunScript {
            script: path,
            handler: "entered".into(),
        }],
    );
    assert_eq!(
        count(&restored),
        Some(2),
        "closure state must continue from its saved value"
    );
    let mut malformed = serde_json::to_value(snapshot).map_err(|problem| problem.to_string())?;
    drop(
        malformed
            .get_mut("entities")
            .and_then(serde_json::Value::as_array_mut)
            .and_then(|records| records.first_mut())
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("Missing entity")?
            .insert("state".into(), serde_json::Value::Null),
    );
    let candidate = serde_json::from_value(malformed).map_err(|problem| problem.to_string())?;
    let mut refused = EntityWorld::from_level(&level);
    assert!(
        refused.restore_checkpoint(&candidate).is_err(),
        "a missing component cannot silently reset saved progression"
    );
    Ok(())
}

fn tick(world: &mut EntityWorld, level: &LevelDef) {
    let floor = WalkableFloor::from_level(level);
    let index = CollisionIndex::build(&[]);
    let _tick = world.tick(&WorldContext {
        player_walk_speed: 3.75,
        delta_seconds: 0.016,
        feet_from: Vec3::new(2.0, 0.0, 2.0),
        feet: Vec3::new(2.0, 0.0, 2.0),
        eye: Vec3::new(2.0, 1.6, 2.0),
        body_height: 1.8,
        body_half: crate::engine::collision::PLAYER_RADIUS,
        form_model: None,
        walls: &[],
        index: &index,
        floor: &floor,
        nav: None,
    });
    let _commands = world.take_commands();
}

#[test]
fn checkpoint_resolves_held_item_by_authored_id_in_a_fresh_solver() -> Result<(), String> {
    let mut original = sphere(7)?;
    assert!(
        original.pickup(7, Vec3::new(0.0, 1.5, 0.0), Vec3::NEG_Z, 0.0),
        "sphere is reachable"
    );
    let snapshot = original.checkpoint(&[(7, "item".into(), "fixture".into())])?;
    let player = crate::engine::physics::PlayerContext {
        eye: Vec3::new(0.0, 1.5, 0.0),
        feet: Vec3::ZERO,
        yaw: 0.0,
        view: Vec3::NEG_Z,
        height: 1.8,
        half: crate::engine::collision::PLAYER_RADIUS,
        active: true,
    };
    let authored = [(93, "item".into(), "fixture".into())];
    let mut restored = sphere(93)?;
    restored.restore_player_checkpoint(&authored, &snapshot, player)?;
    assert_eq!(
        restored.held(),
        Some(93),
        "new runtime key is resolved from the authored item identity"
    );
    let before = original
        .snapshots()
        .into_iter()
        .next()
        .ok_or("Missing original")?;
    let after = restored
        .snapshots()
        .into_iter()
        .next()
        .ok_or("Missing restored")?;
    assert_eq!(
        before.pose, after.pose,
        "held object does not teleport during reconstruction"
    );

    // The authored pose is clear. The obstruction is introduced during restore,
    // so checking before the solver's query refresh would miss it.
    let loose = sphere_at(7, Vec3::new(0.0, 0.5, 0.0))?;
    let obstructed = loose.checkpoint(&[(7, "item".into(), "fixture".into())])?;
    let mut candidate = sphere(93)?;
    assert!(
        candidate.player_pose_clear(player),
        "the spawn prop is clear"
    );
    let refusal = candidate.restore_player_checkpoint(&authored, &obstructed, player);
    assert!(
        refusal.is_err_and(|problem| problem.contains("physical item")),
        "a restored loose body inside the player hull must block admission"
    );
    Ok(())
}

fn sphere(key: u64) -> Result<ItemWorld, String> {
    sphere_at(key, Vec3::new(0.0, 1.4, -1.0))
}

fn sphere_at(key: u64, position: Vec3) -> Result<ItemWorld, String> {
    let mut world = ItemWorld::default();
    world.spawn_authored(
        key,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            shape: Some(ShapeDef::Sphere { radius: 0.1 }),
            ..PhysicsDef::default()
        },
        (Vec3::new(-0.1, 0.0, -0.1), Vec3::new(0.1, 0.2, 0.1)),
        position,
        0.0,
        1.0,
    )?;
    Ok(world)
}

#[test]
fn checkpoint_reconstructs_installed_mounts_and_refuses_loose_mounts() -> Result<(), String> {
    let authored = [(7, "item".into(), "fixture".into())];
    let key = 20;
    let position = Vec3::new(0.0, 0.8, 0.0);
    let install = |items: &mut ItemWorld| {
        items.spawn_mounted_item(
            key,
            &PhysicsDef {
                motion: BodyMotion::Dynamic,
                pickup: true,
                ..PhysicsDef::default()
            },
            (Vec3::new(-0.7, 0.0, -0.025), Vec3::new(0.7, 0.16, 0.025)),
            ItemPose {
                position,
                rotation: Quat::IDENTITY,
            },
            1.0,
        )
    };
    let mut original = sphere(7)?;
    install(&mut original)?;
    let player = PlayerContext {
        eye: Vec3::new(0.0, 1.6, 1.0),
        feet: Vec3::Z,
        yaw: 0.0,
        view: Vec3::NEG_Z,
        height: 1.8,
        half: crate::engine::collision::PLAYER_RADIUS,
        active: true,
    };
    let saved = original.checkpoint_for_player(&authored, player)?;
    assert_eq!(saved.len(), 1, "the mount is rebuilt from source");
    let mut candidate = sphere(7)?;
    install(&mut candidate)?;
    candidate.restore_player_checkpoint(&authored, &saved, player)?;
    assert!(candidate.mounted_item_installed(key));
    let blocked_player = PlayerContext {
        feet: Vec3::ZERO,
        eye: Vec3::new(0.0, 1.6, 0.0),
        ..player
    };
    assert!(
        original
            .checkpoint_for_player(&authored, blocked_player)
            .is_err_and(|problem| problem.contains("installed barricade board")),
        "a player overlapping a mount cannot replace a valid checkpoint"
    );
    assert!(
        candidate
            .restore_player_checkpoint(&authored, &saved, blocked_player)
            .is_err_and(|problem| problem.contains("player pose is obstructed"))
    );
    let mut obstructing_item = sphere_at(7, position)?;
    let obstructed = obstructing_item.checkpoint(&authored)?;
    install(&mut obstructing_item)?;
    assert!(
        obstructing_item
            .checkpoint_for_player(&authored, player)
            .is_err_and(|problem| problem.contains("overlaps an installed barricade board")),
        "a checkpoint that would fail restoration must also fail capture"
    );
    assert!(
        candidate
            .restore_player_checkpoint(&authored, &obstructed, player)
            .is_err_and(|problem| problem.contains("overlaps an installed barricade board"))
    );
    assert!(original.release_mounted_item(key, Vec3::Z));
    assert!(
        original
            .checkpoint_for_player(&authored, player)
            .is_err_and(|problem| problem.contains("barricade board is loose"))
    );
    Ok(())
}

// LSR-04: light hysteresis is gameplay time, independent of navigation state.
// One asset-free entity covers direct hold, dark tail, expiry, legacy and bounds.
#[test]
fn checkpoint_light_hold_preserves_remaining_time_and_rejects_invalid_tails() -> Result<(), String>
{
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"light_save","name":"Light","spawn":{"x":2,"z":2},"rooms":[{"width":8,"depth":8}],"props":[{"id":"npc","model":"core:chair","x":4,"z":4,"components":[{"component":"nav_agent","radius":0.3,"height":1.8,"speed_mps":1},{"component":"ai","behavior":"idler"},{"component":"light_response","release_seconds":1}]}]}"#).map_err(|e| e.to_string())?;
    let eye = Vec3::new(2.0, 1.6, 2.0);
    for elapsed in [0.0, 0.12, 1.0] {
        let mut original = EntityWorld::from_level(&level);
        original.update_light_observations(0.0, eye, |_, _| 1.0);
        if elapsed > 0.0 {
            original.update_light_observations(elapsed, eye, |_, _| 0.0);
        }
        let encoded = serde_json::to_value(original.checkpoint()?).map_err(|e| e.to_string())?;
        let saved = serde_json::from_value(encoded.clone()).map_err(|e| e.to_string())?;
        let mut fresh = EntityWorld::from_level(&level);
        fresh.restore_checkpoint(&saved)?;
        fresh.restore_checkpoint_light_holds(eye);
        let handle = fresh.handle_of("npc").ok_or("NPC")?;
        let response = fresh
            .components()
            .light_responses
            .get(handle)
            .ok_or("response")?;
        assert_eq!(response.active, elapsed < 1.0);
        assert!((response.release_remaining - (1.0 - elapsed)).abs() < 0.0001);
        assert_eq!(
            fresh
                .ai()
                .agent("npc")
                .ok_or("AI")?
                .light_look_target
                .is_some(),
            elapsed < 1.0
        );
        for delta in [0.2, 0.3, 0.4, 0.3] {
            original.update_light_observations(delta, eye, |_, _| 0.0);
            fresh.update_light_observations(delta, eye, |_, _| 0.0);
            assert_eq!(
                fresh.components().light_responses.get(handle),
                original.components().light_responses.get(handle)
            );
        }
        for invalid in [
            serde_json::json!([true, -0.1_f32]),
            serde_json::json!([true, 1.01_f32]),
            serde_json::json!([false, 0.5_f32]),
        ] {
            let mut malformed = encoded.clone();
            drop(checkpoint_entity_json(&mut malformed)?.insert("light_response".into(), invalid));
            let bad = serde_json::from_value(malformed).map_err(|e| e.to_string())?;
            assert!(
                EntityWorld::from_level(&level)
                    .restore_checkpoint(&bad)
                    .is_err()
            );
        }
        let mut legacy = encoded;
        let _removed = checkpoint_entity_json(&mut legacy)?.remove("light_response");
        let old = serde_json::from_value(legacy).map_err(|e| e.to_string())?;
        EntityWorld::from_level(&level).restore_checkpoint(&old)?;
    }
    Ok(())
}

fn checkpoint_entity_json(
    value: &mut serde_json::Value,
) -> Result<&mut serde_json::Map<String, serde_json::Value>, String> {
    value
        .get_mut("entities")
        .and_then(serde_json::Value::as_array_mut)
        .and_then(|entities| entities.first_mut())
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(|| "Missing checkpoint entity".to_string())
}
