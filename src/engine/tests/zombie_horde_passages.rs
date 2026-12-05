//! Small in-memory rooms exercise real cutouts, floor support and collision.
use super::Passage;
use crate::engine::{
    collision::{HorizontalWorld, index::CollisionIndex},
    level::{CeilingProfileDef, LevelDef},
    package::collision::CompiledCollision,
    project::source::read_level_source,
};

fn resolve_passages(
    level: &LevelDef,
) -> Result<std::collections::BTreeMap<&str, Vec<Passage>>, String> {
    let collision = CompiledCollision::from_level(level);
    let index = CollisionIndex::build(&collision.walls);
    super::resolve_passages(
        level,
        &HorizontalWorld {
            index: &index,
            walls: &collision.walls,
            doors: &[],
            ceiling: &collision.ceiling,
            floor: &collision.floor,
            debug: false,
        },
    )
}

const LEVEL: &str = r#"{
    "schema":"places-level","format_version":1,"id":"horde","name":"Horde",
    "game_mode":{"zombie_horde":{}},
    "spawn":{"x":4,"z":-2},
    "rooms":[
        {"x":0,"z":-5,"width":6,"depth":5,"height":3},
        {"x":0,"z":0,"width":6,"depth":5,"height":3,"floor_y":0.4}
    ],
    "walls":[
        {"x":0,"z":0,"width":6,"depth":0.2,"height":3,"openings":[
            {"kind":"window","offset":1.5,"width":1,"height":1.2,"sill":1,
             "horde_entry":{"id":"yard","exterior":"min"}}
        ]}
    ],
    "zombie_horde_spawns":[{"id":"yard_spawn","position":[2,0,-2],"entry":"yard"}]
}"#;

fn fixture() -> Result<LevelDef, String> {
    read_level_source(LEVEL.as_bytes()).map(|(_, level)| level)
}

#[test]
fn zombie_horde_passage_resolves_supported_raised_landing() -> Result<(), String> {
    let level = fixture()?;
    let passages = resolve_passages(&level)?;
    let route = passages
        .get("yard")
        .and_then(|routes| routes.first())
        .ok_or("missing window passage")?;
    assert!(route.approach.z < 0.0 && route.landing.z > 0.2);
    assert!(route.approach.y.abs() < 0.001);
    assert!((route.landing.y - 0.4).abs() < 0.001);
    assert!((route.crossing_y - 1.0).abs() < 0.001);
    Ok(())
}

#[test]
fn zombie_horde_passage_disregards_a_clear_disc_corner() -> Result<(), String> {
    let mut level = fixture()?;
    let corner =
        serde_json::from_str(r#"{"x":2.33,"z":-0.8,"width":0.14,"depth":0.07,"height":2}"#)
            .map_err(|error| error.to_string())?;
    // This box clips the square player's rear corner at the approach.
    // The circular actor and its entire forward crossing clear it.
    level.walls.push(corner);
    let passages = resolve_passages(&level)?;
    assert!(passages.contains_key("yard"));
    Ok(())
}

#[test]
fn zombie_horde_passage_considers_the_lower_supported_landing() -> Result<(), String> {
    let mut level = fixture()?;
    let lower = level.rooms.last_mut().ok_or("missing lower room")?;
    lower.ceiling = CeilingProfileDef::Open;
    let upper =
        serde_json::from_str(r#"{"x":0,"z":0,"width":6,"depth":5,"floor_y":2.8,"height":3}"#)
            .map_err(|error| error.to_string())?;
    level.rooms.push(upper);
    let wall = level.walls.first_mut().ok_or("missing wall")?;
    wall.height = Some(4.0);
    let window = wall.openings.first_mut().ok_or("missing window")?;
    window.sill = 1.65;
    window.height = 2.2;
    // The closer upper surface supports standing, but crossing to it exceeds
    // reach from the exterior. The lower route fits below the upper floor.
    let passages = resolve_passages(&level)?;
    let route = passages
        .get("yard")
        .and_then(|routes| routes.first())
        .ok_or("lower route was missed")?;
    assert!((route.landing.y - 0.4).abs() < 0.001);
    assert!((route.crossing_y - 1.65).abs() < 0.001);
    Ok(())
}

#[test]
fn zombie_horde_passage_rejects_missing_support_and_blocked_crossing() -> Result<(), String> {
    let mut missing = fixture()?;
    drop(missing.rooms.pop());
    let missing_support = resolve_passages(&missing)
        .err()
        .ok_or("missing landing was approved")?;
    assert!(
        missing_support.contains("'yard'")
            && missing_support.contains("supported interior landing"),
        "{missing_support}"
    );

    let mut blocked = fixture()?;
    let inside_wall =
        serde_json::from_str(r#"{"x":1.9,"z":0.06,"width":0.2,"depth":0.08,"height":2.5}"#)
            .map_err(|error| error.to_string())?;
    blocked.walls.push(inside_wall);
    let blocked_crossing = resolve_passages(&blocked)
        .err()
        .ok_or("blocked aperture was approved")?;
    assert!(
        blocked_crossing.contains("'yard'") && blocked_crossing.contains("blocks the clamber"),
        "{blocked_crossing}"
    );
    Ok(())
}

#[test]
fn zombie_horde_passage_rejects_a_wall_deeper_than_a_single_clamber() -> Result<(), String> {
    let mut level = fixture()?;
    let wall = level.walls.first_mut().ok_or("missing wall")?;
    wall.width = 250.0;
    wall.depth = 200.0;
    let error = resolve_passages(&level)
        .err()
        .ok_or("deep wall was approved")?;
    assert!(
        error.contains("'yard'") && error.contains("one humanoid body length"),
        "{error}"
    );
    Ok(())
}

#[test]
fn zombie_horde_rejects_a_blocking_board_beyond_strike_reach() -> Result<(), String> {
    let mut level = fixture()?;
    let wall = level.walls.first_mut().ok_or("missing wall")?;
    wall.depth = 1.5;
    let opening = wall.openings.first_mut().ok_or("missing opening")?;
    let slots = crate::engine::level::zombie_horde::WindowEntry::fit_boards(opening, 1)?;
    opening.horde_entry.as_mut().ok_or("missing entry")?.boards = slots;
    let problem = resolve_passages(&level)
        .err()
        .ok_or("distant board was accepted")?;
    assert!(problem.contains("strike reach"), "{problem}");
    Ok(())
}
