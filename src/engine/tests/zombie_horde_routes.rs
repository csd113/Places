//! Bakes a small in-memory grid and checks exact exterior route endpoints.
use std::sync::atomic::AtomicBool;

use super::{ExteriorNavigation, resolve_routes, swimming_segment};
use crate::engine::{
    collision::{DoorCollider, index::CollisionIndex},
    door::Doors,
    level::LevelDef,
    nav::{NavDoorState, NavMesh, reference_class},
    package::{collision::CompiledCollision, navigation::read_navigation},
    project::source::read_level_source,
};
use glam::Vec3;

const LEVEL: &str = r#"{
    "schema":"places-level","format_version":1,"id":"horde","name":"Horde",
    "game_mode":{"zombie_horde":{}},
    "spawn":{"x":4,"z":-2},
    "rooms":[
        {"x":0,"z":-4,"width":6,"depth":4,"height":3},
        {"x":0,"z":0,"width":6,"depth":4,"height":3}
    ],
    "walls":[
        {"x":0,"z":0,"width":6,"depth":0.2,"height":3,"openings":[
            {"kind":"window","offset":1.5,"width":1,"height":1.2,"sill":1,
             "horde_entry":{"id":"yard","exterior":"min"}}
        ]},
        {"x":0,"z":-1.6,"width":6,"depth":0.2,"height":3,"openings":[
            {"kind":"passage","offset":1,"width":2,"height":2.4}
        ]}
    ],
    "zombie_horde_spawns":[{"id":"yard_spawn","position":[2.12,0,-2.5],"entry":"yard"}]
}"#;

fn navigation(level: &LevelDef, collision: &CompiledCollision) -> Result<NavMesh, String> {
    let (bytes, _) =
        crate::map_compiler::bake_navigation_with_collision(level, collision, 1, &mut Vec::new())?;
    NavMesh::from_record(read_navigation(&bytes)?)
}

#[test]
fn zombie_horde_routes_check_a_second_leaf_even_with_the_first_open() -> Result<(), String> {
    let (_, level) = read_level_source(LEVEL.as_bytes())?;
    let doors = Doors::from_level(&level);
    let cancelled = AtomicBool::new(false);
    let open = DoorCollider::from_pose([1.9, 0.0, -0.6], [1.0, 0.0], 0.7, 0.06, 2.4);
    let closed = DoorCollider::from_pose([2.15, 0.0, -0.55], [0.0, 1.0], 1.1, 0.06, 2.4);
    let body = reference_class();
    let start = Vec3::new(0.5, 0.0, 0.0);
    let end = Vec3::new(3.0, 0.0, 0.0);
    let open_only = [open];
    let both = [open, closed];
    let mut exterior = ExteriorNavigation {
        doors: &doors,
        leaves: &open_only,
        cancelled: &cancelled,
        index: CollisionIndex::empty(),
        blockers: Vec::new(),
    };
    assert!(!exterior.obstacle_segment_blocked(start, end, body.radius, body.height));
    exterior.leaves = &both;
    assert!(!exterior.obstacle_blocked(start, body.radius, body.height));
    assert!(!exterior.obstacle_blocked(end, body.radius, body.height));
    assert!(exterior.obstacle_segment_blocked(start, end, body.radius, body.height));
    Ok(())
}

#[test]
fn zombie_horde_routes_reject_swimming_at_exact_spawn_and_between_samples() -> Result<(), String> {
    let (_, mut level) = read_level_source(LEVEL.as_bytes())?;
    let water =
        serde_json::from_str(r#"{"x":2.115,"z":-2.505,"width":0.01,"depth":0.01,"surface_y":1}"#)
            .map_err(|error| error.to_string())?;
    level.water.push(water);
    let collision = CompiledCollision::from_level(&level);
    let mesh = navigation(&level, &collision)?;
    let error = resolve_routes(&level, &collision, &mesh)
        .err()
        .ok_or("spawn inside narrow swimming water was admitted")?;
    assert!(
        error.contains("'yard_spawn'") && error.contains("authored spawn"),
        "{error}"
    );

    let volume = level
        .water
        .first_mut()
        .ok_or("missing narrow swimming volume")?;
    let from = Vec3::new(2.105, 0.0, -2.5);
    let to = Vec3::new(2.135, 0.0, -2.5);
    assert!(!volume.contains(from.x, from.z) && !volume.contains(to.x, to.z));
    assert!(swimming_segment(
        volume,
        from,
        to,
        reference_class().step_height
    ));
    volume.swimming = false;
    assert!(!swimming_segment(
        volume,
        from,
        to,
        reference_class().step_height
    ));
    assert!(resolve_routes(&level, &collision, &mesh)?.contains_key("yard_spawn"));
    Ok(())
}

#[test]
fn zombie_horde_routes_reach_exact_exterior_endpoints_but_never_an_ordinary_window()
-> Result<(), String> {
    let (_, level) = read_level_source(LEVEL.as_bytes())?;
    let spawn = level.zombie_horde_spawns.first().ok_or("missing spawn")?;
    let collision = CompiledCollision::from_level(&level);
    let mesh = navigation(&level, &collision)?;
    let routes = resolve_routes(&level, &collision, &mesh)?;
    let route = routes.get("yard_spawn").ok_or("missing spawn route")?;
    let passage = route.passage;
    let waypoints = &route.exterior;
    assert_eq!(waypoints.first(), Some(&Vec3::from_array(spawn.position)));
    assert_eq!(waypoints.last(), Some(&passage.approach));
    assert!(waypoints.iter().all(|point| point.z <= -0.4));

    // The physical opening does not change, so the prior navigation record
    // still has a path through it. The Horde overlay must forbid that path.
    let mut changed = level.clone();
    let ordinary = changed
        .walls
        .last_mut()
        .and_then(|wall| wall.openings.first_mut())
        .ok_or("missing ordinary opening")?;
    ordinary.kind = "window".into();
    let blocked = resolve_routes(&changed, &collision, &mesh)
        .err()
        .ok_or("ordinary window was accepted as an exterior route")?;
    assert!(
        blocked.contains("'yard_spawn'") && blocked.contains("no complete exterior route"),
        "{blocked}"
    );
    Ok(())
}
