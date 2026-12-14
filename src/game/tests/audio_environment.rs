//! Footsteps require real grounded travel and must not inherit motion across pauses.
use glam::Vec3;

use crate::engine::level::LevelDef;

#[test]
fn footsteps_require_real_grounded_travel_and_reset_across_pauses() -> Result<(), String> {
    use super::WorldAudio;
    use crate::engine::physics::ItemWorld;
    use crate::game::{CollisionWorld, EYE_HEIGHT, Game};
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"stride","name":"Stride",
        "spawn":{"x":1,"z":1},"rooms":[{"width":16,"depth":4}],
        "floor_patches":[{"x":0,"z":0,"width":16,"depth":4,"material":"core:carpet_beige_01"}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    let mut game = Game::new(
        Vec3::new(1.0, EYE_HEIGHT, 1.0),
        0.0,
        CollisionWorld::from_level(&level),
    );
    game.grounded = true;
    let items = ItemWorld::from_level(&level, &[]);
    let mut audio = WorldAudio::default();
    assert!(
        audio.footstep(&mut game, &items).is_none(),
        "start cannot create a step"
    );
    for _ in 0_u8..2 {
        game.player_position.x += 0.7;
        let step = audio.footstep(&mut game, &items);
        if game.player_position.x > 2.0 {
            assert!(
                step.is_some_and(|emission| emission.cue == "footstep_carpet"
                    && (emission.request().gain - 0.65).abs() < 0.001),
                "stride must select actual floor material"
            );
        }
    }
    audio.reset_movement();
    game.player_position.x += 0.8;
    assert!(
        audio.footstep(&mut game, &items).is_none(),
        "resume cannot inherit travel during pause"
    );
    game.player_position.x += 4.0;
    assert!(
        audio.footstep(&mut game, &items).is_none(),
        "teleports cannot emit steps"
    );
    game.grounded = false;
    game.player_position.x += 0.8;
    assert!(
        audio.footstep(&mut game, &items).is_none(),
        "airborne movement must remain silent"
    );
    game.grounded = true;
    game.player_position.x += 0.8;
    assert!(
        audio.footstep(&mut game, &items).is_none(),
        "landing must not inherit airborne stride"
    );
    Ok(())
}
