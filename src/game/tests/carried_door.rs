//! One tiny metadata collision world protects exact carried-door selection,
//! fallback set-down and real wall/body obstruction, without rendering or bake.
use crate::engine::collision::WallAabb;
use crate::engine::level::{ActionDef, LevelDef};
use crate::game::{CollisionWorld, EYE_HEIGHT, Game};
use glam::Vec3;

#[test]
fn carried_door_target_preserves_reach_occlusion_and_set_down() -> Result<(), String> {
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"carried","name":"Carried","spawn":{"x":0.5,"z":1},"doors":[{"id":"door","x":0,"z":0,"width":1,"height":2,"thickness":0.05,"components":[{"component":"interactable"}],"bindings":[{"on":"interact","actions":[{"action":"toggle"}]}]}]}"#).map_err(|error| error.to_string())?;
    let mut game = Game::new(
        Vec3::new(0.5, EYE_HEIGHT, 1.0),
        0.0,
        CollisionWorld::from_level(&level),
    );
    let target = game.carried_door_target(None).ok_or("aimed door missing")?;
    assert!(target.1 < 1.1, "uses the leaf surface");
    let _lock = game.dispatch_actions(
        &[ActionDef::Lock {
            target: Some("door".into()),
        }],
        None,
    );
    assert!(
        game.carried_door_target(None).is_none(),
        "locked door must preserve set-down onto a receiver in front of it"
    );
    let _unlock = game.dispatch_actions(
        &[ActionDef::Unlock {
            target: Some("door".into()),
        }],
        None,
    );
    assert!(
        game.carried_door_target(None).is_some(),
        "unlocking restores contextual door priority"
    );
    assert!(
        game.carried_door_target(Some(0.25)).is_none(),
        "nearer physical obstruction retains drop"
    );
    assert!(
        game.carried_door_target(Some(2.0)).is_some(),
        "body behind door cannot steal interaction"
    );
    let delta = 0.01_f32;
    game.set_benchmark_simulation_delta(delta);
    game.update_doors(delta);
    let _open = game
        .dispatch_interaction_at(Some(target.0))
        .ok_or("door refused")?;
    game.start_interaction_doors();
    let door = game.doors().get(0).ok_or("missing leaf")?;
    let step = door.def.open_speed_degrees * delta;
    assert!(
        (door.angle().abs() - step).abs() < 1.0e-5,
        "first frame uses authored speed"
    );
    assert_eq!(
        game.door_colliders().first(),
        Some(&door.collider()),
        "first pose collides"
    );
    game.update_doors(delta);
    let _close = game
        .dispatch_interaction_at(Some(target.0))
        .ok_or("reverse refused")?;
    game.start_interaction_doors();
    let angle = game.doors().get(0).ok_or("missing reversed leaf")?.angle();
    assert!(
        2.0f32.mul_add(-step, angle.abs()).abs() < 1.0e-5,
        "reversing cannot spend the frame twice"
    );
    game.player_yaw = std::f32::consts::PI;
    assert!(
        game.carried_door_target(None).is_none(),
        "looking away deliberately selects drop"
    );
    game.player_yaw = 0.0;
    game.player_position.z = 10.0;
    assert!(
        game.carried_door_target(None).is_none(),
        "carrying cannot extend door reach"
    );
    game.player_position.z = 1.0;
    game.set_walls(vec![WallAabb {
        min_x: -1.0,
        max_x: 2.0,
        min_y: 0.0,
        max_y: 3.0,
        min_z: 0.4,
        max_z: 0.5,
        step_up: 0.0,
    }]);
    assert!(
        game.carried_door_target(None).is_none(),
        "wall occlusion remains authoritative"
    );
    Ok(())
}
