//! Eleven 19 cm risers between flat landings. A newly planted descending
//! foot must lower the support posture before checking reach.
use crate::engine::collision_index::CollisionIndex;
use crate::engine::entities::{EntityWorld, WorldContext};
use crate::engine::level::{LevelDef, WalkableFloor};
use glam::Vec3;

#[test]
fn native_stair_contacts_acquire_support_before_validation() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
      "schema":"places-level","format_version":1,"id":"native_stair_contact",
      "name":"Native stair contact","spawn":{"x":0,"z":0},
      "rooms":[{"x":-4,"z":-11,"width":8,"depth":15,"height":8}],
      "floor_regions":[{"x":-3,"z":-10,"width":6,"depth":2,"offset_y":2.1}],
      "stairs":[{"x":-1.5,"z":-8,"width":3,"depth":6,"rise":2.1,"steps":11,"reverse":true}],
      "props":[{"id":"guest","model":"tall-guest","x":-2,"z":0,
        "rotation_degrees":90,"solid":false,
        "tall_guest":{"patrol":[[-2,0,0],[0,0,0],[0,0,-2],[0,2.1,-9],[0,0,0]]}}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    let floor = WalkableFloor::from_level(&level);
    let nav = super::navigation_ai::creature_nav(
        &level,
        &floor,
        crate::engine::tall_guest::navigation_class(),
        0.2,
    )?;
    let mut path = crate::engine::nav::Path::new();
    let _result = nav.path_into(
        &crate::engine::nav::PathQuery {
            class: 0,
            start: Vec3::ZERO,
            goal: Vec3::new(0.0, 2.1, -9.0),
            can_open_doors: false,
            max_expansions: 4096,
            doors: &crate::engine::nav::NoDoors,
        },
        &mut crate::engine::nav::NavScratch::new(),
        &mut path,
    );
    assert!(path.complete, "stair route is incomplete: {path:?}");
    let index = CollisionIndex::empty();
    let distant = Vec3::new(90.0, 0.0, 90.0);
    let mut world = EntityWorld::from_level(&level);
    let mut reached_landing = false;
    let mut last_position = Vec3::ZERO;
    for tick in 0_u16..2400 {
        let _report = world.tick(&WorldContext {
            delta_seconds: 1.0 / 60.0,
            player_walk_speed: 3.75,
            feet_from: distant,
            feet: distant,
            eye: distant + Vec3::Y * 1.6,
            body_height: 1.8,
            body_half: 0.4,
            form_model: None,
            walls: &[],
            index: &index,
            floor: &floor,
            nav: Some(&nav),
        });
        let _commands = world.take_commands();
        let _sounds = world.take_guest_sounds();
        if !tick.is_multiple_of(12) {
            continue;
        }
        let diagnostic = world.guest_diagnostics();
        let state = diagnostic
            .pointer("/0/state")
            .ok_or("native Guest absent")?;
        let position: [f32; 3] =
            serde_json::from_value(state.get("position").cloned().ok_or("missing position")?)
                .map_err(|error| error.to_string())?;
        last_position = Vec3::from(position);
        reached_landing |= last_position.y >= 2.09 && last_position.z < -8.0;
        if reached_landing && last_position.y < 0.05 && last_position.z >= -0.1 {
            return Ok(());
        }
    }
    Err(format!(
        "Native stair traversal stalled at {last_position:?}; landing reached={reached_landing}"
    ))
}
