//! Essential regression: a recessed/ramped cell must pick its emitted surface,
//! never the obsolete original room plane. No renderer, assets, bake or I/O;
//! one tiny scene and four rays cost well below a millisecond.

use super::{floor_distance, terrain_objects};
use crate::editor::document::ObjectId;
use crate::engine::level::LevelDef;
use glam::Vec3;

#[test]
fn picking_tracks_recess_depth_and_signed_ramp_surface() -> Result<(), String> {
    let level: LevelDef = serde_json::from_value(serde_json::json!({
        "schema":"places-level", "format_version":1_u32,"id":"pick","name":"Pick", "spawn":{"x":0.5_f32,"z":0.5_f32},
        "rooms":[{"width":6.0_f32,"depth":6.0_f32,"height":4.0_f32}],
        "floor_regions":[{"x":1.0_f32,"z":1.0_f32,"width":2.0_f32,"depth":2.0_f32,"offset_y":-1.5_f32}],
        "ramps":[{"x":3.0_f32,"z":1.0_f32,"width":2.0_f32,"depth":1.0_f32,"offset_y":1.0_f32,"rise":-1.0_f32}]
    })).map_err(|error|error.to_string())?;
    let objects = terrain_objects(&level);
    for (x, z, expected, distance) in [
        (2.0_f32, 2.0_f32, ObjectId::FloorRegion(0), 11.5_f32),
        (3.5_f32, 1.5_f32, ObjectId::Ramp(0), 9.25_f32),
        (4.5_f32, 1.5_f32, ObjectId::Ramp(0), 9.75_f32),
        (0.5_f32, 0.5_f32, ObjectId::Room(0), 10.0_f32),
    ] {
        let found = objects
            .iter()
            .filter_map(|object| {
                object
                    .distance(Vec3::new(x, 10.0_f32, z), -Vec3::Y)
                    .map(|hit| (object.id, hit))
            })
            .min_by(|first, second| first.1.total_cmp(&second.1))
            .ok_or("No surface picked")?;
        assert_eq!(
            found.0, expected,
            "Picking must select the emitted terrain owner"
        );
        assert!(
            (floor_distance(&objects, Vec3::new(x, 10.0_f32, z), -Vec3::Y)
                .ok_or("No floor occluder picked")?
                - distance)
                .abs()
                < 0.0001_f32,
            "Picking must respect actual surface height"
        );
    }
    Ok(())
}

#[test]
fn clamped_eave_wall_picks_to_the_actual_high_endpoint() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"eave","name":"Eave",
        "spawn":{"x":1,"z":1},"rooms":[{"width":4,"depth":4,"height":3}],
        "walls":[{"x":-0.25,"z":-0.25,"width":0.75,"depth":0.25}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    level.rooms.first_mut().ok_or("room")?.ceiling =
        crate::engine::level::CeilingProfileDef::Gable {
            ridge: crate::engine::level::WallAxis::Z,
            ridge_rise: 2.0,
        };
    crate::engine::loader::validate_level(&level)?;
    let objects = super::objects(
        &level,
        &super::PropCatalog::builtin(),
        &mut super::PropAssets::load_default(),
        &crate::engine::lighting::FixturePlacement::new(&level),
    );
    let wall = objects
        .iter()
        .find(|o| o.id == ObjectId::Wall(0))
        .ok_or("no wall")?;
    for (y, hit) in [(3.48_f32, true), (3.51, false)] {
        assert_eq!(
            wall.distance(Vec3::new(0.495, y, 1.0), Vec3::NEG_Z)
                .is_some(),
            hit
        );
    }
    Ok(())
}

#[test]
fn picks_the_exposed_tread_instead_of_the_room_or_covered_flight() -> Result<(), String> {
    let level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"treads","name":"Treads",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"width":5,"depth":4,"height":4}],
        "stairs":[{"x":1,"z":1,"width":3,"depth":1,"steps":3,"rise":0.6},
                  {"x":1,"z":1,"width":2,"depth":1,"steps":2,"reverse":true,"offset_y":-0.4,"rise":0.4}]
    }"#).map_err(|e|e.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let objects = terrain_objects(&level);
    for (x, distance) in [(0.97_f32, 2.0_f32), (1.5, 2.0), (2.5, 2.2), (3.5, 1.4)] {
        let hit = floor_distance(&objects, Vec3::new(x, 2.0, 1.42), Vec3::NEG_Y)
            .ok_or("missing tread")?;
        assert!((hit - distance).abs() < 1e-5, "pick at {x} reached {hit}");
    }
    Ok(())
}

#[test]
fn picking_a_coarse_arc_stops_at_both_faces_of_the_chord() -> Result<(), String> {
    let level = LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"picker","name":"Picker",
        "spawn":{"x":0,"z":0},"rooms":[{"x":-10,"z":-10,"width":20,"depth":20,"height":4}],
        "arc_walls":[{"x":0,"z":0,"radius":8,"height":3,"thickness":0.2,"start_degrees":30,"sweep_degrees":-180,"segments":3}]
    }"#).map_err(|e|e.to_string())?;
    let items = super::objects(
        &level,
        &super::PropCatalog::builtin(),
        &mut super::PropAssets::load_default(),
        &crate::engine::lighting::FixturePlacement::new(&level),
    );
    let arc = items
        .iter()
        .find(|o| o.id == ObjectId::ArcWall(0))
        .ok_or("arc")?;
    let inside = arc
        .distance(Vec3::new(0.0, 1.5, 0.0), Vec3::NEG_Z)
        .ok_or("inner")?;
    let outside = arc
        .distance(Vec3::new(0.0, 1.5, -9.0), Vec3::Z)
        .ok_or("outer")?;
    assert!((inside - 6.841_6).abs() < 1.0e-5, "inner face at {inside}");
    assert!(
        (9.0 - outside - 7.014_806).abs() < 1.0e-5,
        "outer face {outside} from -9"
    );
    assert!(
        arc.distance(Vec3::new(0.0, 3.01, 0.0), Vec3::NEG_Z)
            .is_none(),
        "above the cap"
    );
    Ok(())
}

#[test]
fn ceiling_vent_pick_and_safety_follow_the_prepared_receiver() -> Result<(), String> {
    let mut level = LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"vent","name":"Vent",
        "spawn":{"x":1,"z":1},
        "rooms":[{"width":8,"depth":4,"height":3,"ceiling_material":"core:ceiling_panel_01","ceiling_tile_rotation_degrees":90},
                 {"width":8,"z":4,"depth":4,"height":4}],
        "decals":[{"x":3.2,"z":3.15,"width":2,"height":0.4,"surface":"ceiling","align":"ceiling_grid","material":"core:decal_ceiling_vent_01"}]
    }"#).map_err(|e|e.to_string())?;
    let raw = serde_json::to_value(&level).map_err(|e| e.to_string())?;
    let report = crate::editor::safety::analyze(&level, &raw);
    let issue = report
        .findings
        .iter()
        .find(|f| f.check == "decal-receiver")
        .ok_or("missing safety finding")?;
    assert_eq!(issue.objects, vec![ObjectId::Decal(0)]);
    assert!(
        (issue.position[0] - 3.5).abs() < 1.0e-5 && (issue.position[2] - 3.5).abs() < 1.0e-5,
        "show issue at prepared centre"
    );
    let catalog = crate::engine::assets::AssetCatalog::load_default();
    level.decals.first_mut().ok_or("vent")?.z = 2.15;
    crate::map_compiler::prepare_level(&mut level, &catalog, None);
    let mut objects = Vec::new();
    super::decal_objects(&level, &mut objects);
    let vent = objects.first().ok_or("pick")?;
    assert_eq!(vent.id, ObjectId::Decal(0));
    let distance = vent
        .distance(Vec3::new(3.5, 0.0, 3.4), Vec3::Y)
        .ok_or("end of turned vent")?;
    assert!(
        (distance - (3.0 - crate::engine::render::DECAL_SURFACE_OFFSET_M)).abs() < 1.0e-5,
        "only one presentation offset"
    );
    assert!(
        vent.distance(Vec3::new(4.4, 0.0, 2.5), Vec3::Y).is_none(),
        "the raw axis is no longer a hit"
    );
    Ok(())
}
