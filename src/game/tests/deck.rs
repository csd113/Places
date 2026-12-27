//! A small compiled-collision fixture exercises the real player controller.
//! It protects the flush seam and the same grade under the deck, not a mesh
//! approximation. Three bounded walks, no assets, GPU, or bake.
use glam::Vec3;

use crate::engine::level::LevelDef;
use crate::engine::package::collision::{CompiledCollision, read_collision, write_collision};
use crate::game::input::{Control, InputState, ScriptedHold};
use crate::game::{AppState, CollisionWorld, EYE_HEIGHT, Game, Settings, VERTICAL_SUBSTEP};

#[test]
fn suspended_deck_walks_flush_both_ways_and_keeps_ground_walkable() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"deck_fixture","name":"Deck fixture",
        "spawn":{"x":-0.75,"z":1.5},
        "rooms":[
            {"x":-2,"z":-1,"width":8,"depth":5,"height":8},
            {"x":-2,"z":0,"width":2,"depth":3,"floor_y":3.5,"height":4.5},
            {"x":4,"z":0,"width":2,"depth":3,"floor_y":3.5,"height":4.5}
        ],
        "void_walls":[{"min":[0,3.25,0],"max":[4,3.5,3],"faces":"outward",
            "material":"home:wall_paint_offwhite_01","deck_material":"core:pool_tile_deck_01"}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let encoded = write_collision(&CompiledCollision::from_level(&level))?;
    let decoded = read_collision(&encoded)?;
    assert_eq!(
        decoded.walls,
        level.collision_aabbs(),
        "one existing box collider"
    );
    let below = crate::engine::collision::lowest_underside(2.0, 1.5, 0.2, 0.0, &decoded.walls)
        .ok_or("missing slab underside")?;
    assert!(
        (below - 3.25).abs() < 0.001,
        "underside must honor authored thickness"
    );
    check_route_over_deck(&level, &decoded)?;
    let restored = CollisionWorld::from_compiled(&level, decoded, None);
    let height = restored
        .floor
        .height_below(2.0, 1.5, 3.5)
        .ok_or("missing compiled deck support")?;
    assert!(
        (height - 3.5).abs() < 0.001,
        "prepared floor queries retain the tagged top"
    );
    for (start, goal, elevation, direction) in [
        (-0.75, 4.75, 3.5, Control::StrafeRight),
        (4.75, -0.75, 3.5, Control::StrafeLeft),
        (-0.75, 4.75, 0.0, Control::StrafeRight),
    ] {
        let world = CollisionWorld::from_compiled(&level, read_collision(&encoded)?, None);
        let mut game = Game::new(Vec3::new(start, elevation + EYE_HEIGHT, 1.5), 0.0, world);
        game.set_app_state(AppState::Playing);
        let mut input = InputState::default();
        input.apply_move_script(
            &[ScriptedHold {
                control: direction,
                first_seconds: 0.0,
                last_seconds: 2.0,
            }],
            1.0,
        );
        let sign = (goal - start).signum();
        for _ in 0_u16..360 {
            game.sim_delta_seconds = VERTICAL_SUBSTEP;
            let _origin = game.update_playing_frame(&input, &Settings::default(), (0.0, 0.0));
            let feet = game.trigger_feet();
            assert!(
                (feet.y - elevation).abs() < 0.015,
                "floor changed at {feet:?}"
            );
            if (feet.x - goal) * sign >= 0.0 {
                break;
            }
        }
        let feet = game.trigger_feet();
        assert!(
            (feet.x - goal) * sign >= 0.0,
            "seam obstructed movement at {feet:?}"
        );
    }
    Ok(())
}

fn check_route_over_deck(level: &LevelDef, record: &CompiledCollision) -> Result<(), String> {
    use crate::engine::loader::{validate_installed_level, validate_level};
    let mut routed = level.clone();
    routed.props.push(serde_json::from_str(
        r#"{"id":"actor","model":"core:plant","x":-0.75,"z":1.5,"y":3.5,"size":[0.2,1,0.2],"solid":false}"#
    ).map_err(|e|e.to_string())?);
    routed.routes.push(
        serde_json::from_str(
            r#"{"id":"actor","steps":[{"step":"move_to","x":4.75,"z":1.5,"speed":1}]}"#,
        )
        .map_err(|e| e.to_string())?,
    );
    validate_level(&routed)?;
    validate_installed_level(&routed, record)?;
    routed.void_walls.clear();
    assert!(
        validate_installed_level(&routed, record).is_err(),
        "a slab without a deck tag cannot support a route"
    );
    Ok(())
}
