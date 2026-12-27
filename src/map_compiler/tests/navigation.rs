//! Essential layered-navigation regressions. These bake at most 1,200 tiny
//! in-memory spans and no external assets: overlapping floors must not merge,
//! a real side ramp must connect them, and a sub-cell thin solid must survive.

use glam::Vec3;

use crate::engine::door::Doors;
use crate::engine::level::LevelDef;
use crate::engine::nav::{NavMesh, NavScratch, NoDoors, PathQuery};
use crate::engine::package::collision::CompiledCollision;
use crate::engine::package::navigation::{NavClass, NavGrid};
use crate::map_compiler::navigation::{NavBakeInput, NavBakeOptions, bake};

fn tiny_level(geometry: serde_json::Value) -> Result<LevelDef, String> {
    let mut source = serde_json::json!({"schema":"places-level","format_version":1_u32,
        "id":"tiny_navigation","name":"Tiny navigation","spawn":{"x":0.5_f32,"z":0.5_f32}});
    let serde_json::Value::Object(entries) = geometry else {
        return Err("geometry is not an object".to_string());
    };
    for (key, value) in entries {
        let _previous = source
            .as_object_mut()
            .ok_or("source is not an object")?
            .insert(key, value);
    }
    serde_json::from_value(source).map_err(|error| error.to_string())
}

fn baked(level: &LevelDef, class: NavClass, workers: usize) -> Result<NavGrid, String> {
    let collision = CompiledCollision::from_level(level);
    let doors = Doors::from_level(level);
    let classes = [class];
    bake(
        &NavBakeInput {
            level,
            walls: &collision.walls,
            floor: &collision.floor,
            ceiling: &collision.ceiling,
            doors: &doors,
            classes: &classes,
            obstacles: &[],
            walk_proxies: &[],
        },
        &NavBakeOptions {
            cell_m: 0.2,
            workers,
        },
    )
    .map(|(grid, _)| grid)
}

fn complete(mesh: &NavMesh, start: Vec3, goal: Vec3) -> bool {
    let mut path = crate::engine::nav::Path::new();
    mesh.path_into(
        &PathQuery {
            class: 0,
            start,
            goal,
            can_open_doors: false,
            max_expansions: 4096,
            doors: &NoDoors,
        },
        &mut NavScratch::new(),
        &mut path,
    )
    .is_ok()
        && path.complete
}

#[test]
fn stacked_storeys_need_the_real_ramp_and_bake_identically_across_workers() -> Result<(), String> {
    let mut level = tiny_level(serde_json::json!({"rooms":[
        {"width":2_u32,"depth":4_u32,"height":2.6_f32},
        {"width":2_u32,"depth":4_u32,"floor_y":3_u32,"height":2.5_f32}
    ]}))?;
    let class = crate::engine::nav::reference_class();
    let start = Vec3::new(0.7, 0.0, 0.7);
    let goal = Vec3::new(0.7, 3.0, 0.7);
    let disconnected = NavMesh::from_record(baked(&level, class, 1)?)?;
    let (cx, cz) = disconnected
        .grid()
        .cell_at(start.x, start.z)
        .ok_or("missing column")?;
    assert_eq!(
        disconnected.grid().column_range(cx, cz).len(),
        2,
        "both overlapping floors must survive"
    );
    assert!(
        !complete(&disconnected, start, goal),
        "overlapping rooms must not fabricate a vertical route"
    );
    assert!(
        !disconnected.segment_clear(0, start, goal, &NoDoors, false),
        "smoothing must never change floor without traversing links"
    );
    level.rooms.push(
        serde_json::from_value(
            serde_json::json!({"x":2_u32,"width":2_u32,"depth":4_u32,"height":6_u32}),
        )
        .map_err(|error| error.to_string())?,
    );
    level.ramps.push(
        serde_json::from_value(
            serde_json::json!({"x":2_u32,"z":0_u32,"width":2_u32,"depth":4_u32,"rise":3_u32}),
        )
        .map_err(|error| error.to_string())?,
    );
    let serial = baked(&level, class, 1)?;
    assert_eq!(
        serial,
        baked(&level, class, 2)?,
        "layer ordering and links must be deterministic across workers"
    );
    let connected = NavMesh::from_record(serial)?;
    assert!(
        complete(&connected, start, goal),
        "the side ramp must connect the real lower and upper storeys"
    );
    Ok(())
}

#[test]
fn thin_solid_between_clear_cell_centres_blocks_traversal() -> Result<(), String> {
    let level = tiny_level(serde_json::json!({"rooms":[{"width":2_u32,"depth":1_u32}],
        "walls":[{"x":0.999_f32,"z":0_u32,"width":0.002_f32,"depth":1_u32,"height":3_u32}]}))?;
    let class = NavClass::new(0.01, 0.2, 0.1, 1.0).ok_or("invalid class")?;
    let mesh = NavMesh::from_record(baked(&level, class, 1)?)?;
    assert!(
        !complete(&mesh, Vec3::new(0.3, 0.0, 0.5), Vec3::new(1.7, 0.0, 0.5)),
        "exact swept links must preserve a two-millimetre wall missed by centre occupancy"
    );
    Ok(())
}

// The landing-edge exception must never erase a slab directly over the body.
// This second two-room fixture is under 100 spans, with no assets or lighting.
#[test]
fn low_overlapping_slab_remains_a_headroom_obstacle() -> Result<(), String> {
    let level = tiny_level(serde_json::json!({"rooms":[
        {"width":1_u32,"depth":1_u32,"height":3_u32},
        {"width":1_u32,"depth":1_u32,"floor_y":0.3_f32,"height":3_u32}
    ]}))?;
    let grid = baked(&level, crate::engine::nav::reference_class(), 1)?;
    let (cx, cz) = grid.cell_at(0.5, 0.5).ok_or("missing slab column")?;
    let mut spans = grid.column_range(cx, cz);
    let lower = spans.next().ok_or("missing lower span")?;
    let upper = spans.next().ok_or("missing upper span")?;
    assert!(
        !grid.is_walkable(0, lower),
        "an upper floor below the humanoid head blocks the lower surface even within step reach"
    );
    assert!(
        grid.is_walkable(0, upper),
        "the upper floor itself remains a valid standing surface"
    );
    Ok(())
}

// Both storeys share X/Z. A marked deck must open the upper route without
// inventing stairs, while an old outward solid remains a box, not a nav floor.
// This uses a four-metre span and two small landings, no external assets.
#[test]
fn suspended_deck_navigation_keeps_both_levels_and_legacy_boxes() -> Result<(), String> {
    let mut level = tiny_level(serde_json::json!({
        "rooms":[
            {"x":-1_f32,"width":6_f32,"depth":2_f32,"height":6_f32},
            {"x":-1_f32,"width":1_f32,"depth":2_f32,"height":3_f32,"floor_y":3_f32},
            {"x":4_f32,"width":1_f32,"depth":2_f32,"height":3_f32,"floor_y":3_f32}
        ],
        "void_walls":[{"min":[0_f32,2.75_f32,0_f32],"max":[4_f32,3_f32,2_f32],"faces":"outward",
            "material":"home:wall_paint_offwhite_01"}]
    }))?;
    let wall = level.void_walls.first().ok_or("missing legacy box")?;
    assert!(
        serde_json::to_value(wall)
            .map_err(|err| err.to_string())?
            .get("deck_material")
            .is_none(),
        "legacy records do not serialize new keys"
    );
    let class = crate::engine::nav::reference_class();
    let upper_start = Vec3::new(-0.5, 3.0, 1.0);
    let upper_end = Vec3::new(4.5, 3.0, 1.0);
    let lower_start = Vec3::new(-0.5, 0.0, 1.0);
    let lower_end = Vec3::new(4.5, 0.0, 1.0);
    let legacy = NavMesh::from_record(baked(&level, class, 1)?)?;
    assert!(
        !complete(&legacy, upper_start, upper_end),
        "legacy box is not an upper navigation surface"
    );
    assert!(
        complete(&legacy, lower_start, lower_end),
        "legacy lower route is unaffected"
    );
    let walls = level.collision_aabbs();
    level
        .void_walls
        .first_mut()
        .ok_or("missing deck")?
        .deck_material = Some("core:pool_tile_deck_01".into());
    assert_eq!(
        walls,
        level.collision_aabbs(),
        "marking the top does not duplicate any body"
    );
    let bridge = NavMesh::from_record(baked(&level, class, 1)?)?;
    assert!(
        complete(&bridge, upper_start, upper_end),
        "west joins the elevated span"
    );
    assert!(
        complete(&bridge, upper_end, upper_start),
        "east joins the span in reverse"
    );
    assert!(
        complete(&bridge, lower_start, lower_end),
        "grade stays routable under the deck"
    );
    assert!(
        !complete(&bridge, lower_start, upper_end),
        "overlap alone is not a storey transition"
    );
    Ok(())
}

#[test]
fn nav_uses_the_first_chord_and_keeps_a_clear_strip_beyond_it() -> Result<(), String> {
    // Only the first, horizontal chord crosses this small room. Its
    // extent is z=2.985..3.158. Circular samples occupied z=1.9..2.37.
    let level = tiny_level(serde_json::json!({
        "rooms":[{"width":4_u32,"depth":5_u32,"height":4_u32}],
        "arc_walls":[{"x":2_u32,"z":10_u32,"radius":8_u32,"thickness":0.2_f32,"height":3_u32,
                     "start_degrees":-30_i32,"sweep_degrees":180_u32,"segments":3_u32}]
    }))?;
    crate::engine::loader::validate_level(&level)?;
    let grid = baked(&level, crate::engine::nav::reference_class(), 1)?;
    let nav = NavMesh::from_record(grid)?;
    let near = Vec3::new(2.1, 0.0, 1.1);
    let clear = Vec3::new(2.1, 0.0, 2.3);
    let far = Vec3::new(2.1, 0.0, 4.1);
    assert!(
        complete(&nav, near, clear) && nav.segment_clear(0, near, clear, &NoDoors, false),
        "room outside the actual chord stays navigable"
    );
    assert!(
        !complete(&nav, near, far) && !nav.segment_clear(0, near, far, &NoDoors, false),
        "neither links nor smoothing can pass the drawn chord"
    );
    Ok(())
}
