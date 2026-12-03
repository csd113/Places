//! A four-actor, asset-free room tests that shots and damage use the explicit
//! live target and sight gate, including a player blocking the line.
use super::*;
use crate::engine::{collision::WallAabb, collision_index::CollisionIndex, level::WalkableFloor};
use serde_json::json;

fn step(session: &mut EntityWorld, seconds: f32, feet: Vec3, walls: &[WallAabb]) -> usize {
    let index = CollisionIndex::build(walls);
    session.tick_npc_pistols(&WorldContext {
        delta_seconds: seconds,
        player_walk_speed: 3.75,
        feet_from: feet,
        feet,
        eye: feet,
        body_height: 1.8,
        body_half: 0.3,
        form_model: None,
        walls,
        index: &index,
        floor: &WalkableFloor::default(),
        nav: None,
    });
    session
        .take_commands()
        .into_iter()
        .filter(|command| {
            matches!(command, WorldCommand::NpcPistolShot {
            source, target, origin: _, aim: _,
        } if source == "robot" && target == "listed")
        })
        .count()
}

#[test]
fn explicit_npc_target_list_respects_sight_cadence_and_liveness() -> Result<(), String> {
    let actor = |id, x, z, health, pistol: Option<serde_json::Value>| {
        let mut components = vec![
            health,
            json!({"component":"nav_agent","radius":0.3_f32,"height":1.8_f32,"speed_mps":1_u16}),
            json!({"component":"ai","behavior":"idler","sight_range":0_u16,"hearing_range":0_u16}),
        ];
        components.extend(pistol);
        json!({"id":id,"model":"mannequin","x":x,"z":z,"components":components})
    };
    let finite = json!({"component":"health","max_hp":4_u16,"starting_hp":4_u16});
    let immortal = json!({"component":"health","max_hp":4_u16,"starting_hp":4_u16,"immortal":true});
    let mut level = LevelDef::from_json(&json!({
        "schema":"places-level","format_version":1_u16,"id":"pistol_npc","name":"Tiny NPC pistol fixture",
        "spawn":{"x":20_u16,"z":20_u16},"health":{"enabled":true,"damage_cooldown_seconds":5_u16},
        "props":[
            actor("robot",0_i32,0_i32,finite.clone(),Some(json!({"component":"npc_pistol","enabled":true,"targets":["missing","listed"]}))),
            actor("listed",4_i32,0_i32,finite.clone(),None),
            actor("unlisted",1_i32,3_i32,finite.clone(),None),
            actor("empty_list",0_i32,4_i32,finite,Some(json!({"component":"npc_pistol","enabled":true,"targets":[]}))),
            actor("blocker",2_i32,0_i32,immortal,None),
        ]
    }).to_string()).map_err(|error| error.to_string())?;
    validate(&level)?;
    let mut blocked_world = EntityWorld::from_level(&level);
    let away = Vec3::splat(20.0);
    assert_eq!(
        step(&mut blocked_world, 0.1, away, &[]),
        0,
        "A living immortal NPC still occludes"
    );
    let blocker = level.props.pop().ok_or("Missing immortal blocker")?;
    assert_eq!(blocker.id.as_deref(), Some("blocker"));
    let mut world = EntityWorld::from_level(&level);
    let wall = WallAabb::with_y(1.95, 0.0, -1.0, 0.1, 2.5, 2.0);
    assert_eq!(
        step(&mut world, 0.1, away, &[wall]),
        0,
        "A solid wall blocks shots"
    );
    assert_eq!(
        step(&mut world, 0.1, Vec3::new(2.0, 0.0, 0.0), &[]),
        0,
        "Player cannot be selected or shot through"
    );
    assert_eq!(
        step(&mut world, 0.1, away, &[]),
        1,
        "The robot fires exactly once at the listed target"
    );
    assert_eq!(
        world
            .entity_health("listed")
            .map(crate::engine::health::HealthState::current_hp),
        Some(2),
        "One shot removes one heart"
    );
    assert_eq!(
        step(&mut world, 0.1, away, &[]),
        0,
        "Following tick stays on the NPC cadence"
    );
    world.reset_runtime();
    assert_eq!(
        step(&mut world, 0.1, away, &[]),
        1,
        "A placed NPC starts with a fresh firing clock after reset"
    );
    let listed = world.handle_of("listed").ok_or("Missing listed target")?;
    let _damage = world
        .apply_entity_health(
            listed,
            crate::engine::health::HealthAction::Damage { hp: 1 },
        )
        .map_err(|error| error.to_string())?;
    assert_eq!(
        step(&mut world, 0.7, away, &[]),
        1,
        "Next shot hits the explicit target during ordinary contact protection"
    );
    assert_eq!(
        step(&mut world, 1.0, away, &[]),
        0,
        "A dead target never falls back to an unlisted actor"
    );
    assert_eq!(
        world
            .entity_health("unlisted")
            .map(crate::engine::health::HealthState::current_hp),
        Some(4),
        "The unlisted NPC stays unharmed"
    );
    Ok(())
}
