//! One tiny in-memory triangle-pair test protects the new measured highlight
//! payload and a specific regression risk: a suppressed warning must not
//! attach its geometry to the previous finding. No map, assets or bake run.

use super::{Checker, Severity, SurfaceKey, SurfaceKind, Tri};
use crate::engine::level::LevelDef;

// Essential room-flood regressions: closed/open door poses and an upper floor
// above a sealed lower storey previously had the wrong leak result. These tiny
// in-memory rooms invoke only collision/flood logic, with no mesh or asset load.
#[test]
fn room_leaks_use_authored_doors_and_the_room_own_storey() -> Result<(), String> {
    use super::authored_colliders;
    use crate::engine::level::LevelSurfaces;

    let mut raw = serde_json::json!({
        "schema":"places-level","format_version":1_u32,"id":"door_leak","name":"Door leak",
        "spawn":{"x":1.0_f32,"z":1.0_f32},
        "rooms":[{"width":2.0_f32,"depth":2.0_f32,"height":4.0_f32}],
        "walls":[
            {"x":-0.2_f32,"z":0.0_f32,"width":0.2_f32,"depth":2.0_f32,"height":2.5_f32},
            {"x":2.0_f32,"z":0.0_f32,"width":0.2_f32,"depth":2.0_f32,"height":2.5_f32},
            {"x":0.0_f32,"z":2.0_f32,"width":2.0_f32,"depth":0.2_f32,"height":2.5_f32}
        ],
        "doors":[{"id":"edge_leaf","x":0.0_f32,"z":0.0_f32,"width":2.0_f32,"height":2.5_f32}]
    });
    let leaks = |source: &serde_json::Value| -> Result<Vec<super::Finding>, String> {
        let level: LevelDef =
            serde_json::from_value(source.clone()).map_err(|error| error.to_string())?;
        let surfaces = LevelSurfaces::new(&level);
        let mut checker = Checker::new(&level);
        checker.check_rooms(&surfaces, &authored_colliders(&level, &surfaces));
        Ok(checker
            .findings
            .into_iter()
            .filter(|entry| entry.check == "room-leak")
            .collect())
    };
    assert!(
        leaks(&raw)?.is_empty(),
        "a closed leaf must seal the lower room's flood"
    );
    let open_door = raw
        .get_mut("doors")
        .and_then(serde_json::Value::as_array_mut)
        .and_then(|doors| doors.first_mut())
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("door")?;
    let _previous_closed_state = open_door.insert(
        "initial_state".into(),
        serde_json::Value::String("open".into()),
    );
    assert_eq!(
        leaks(&raw)?.len(),
        1,
        "the open starting pose exposes a real void route"
    );
    let closed_door = raw
        .get_mut("doors")
        .and_then(serde_json::Value::as_array_mut)
        .and_then(|doors| doors.first_mut())
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("door")?;
    let _previous_open_state = closed_door.insert(
        "initial_state".into(),
        serde_json::Value::String("closed".into()),
    );
    raw.get_mut("rooms")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or("rooms")?
        .push(
            serde_json::json!({"width":2.0_f32,"depth":2.0_f32,"height":4.0_f32,"floor_y":3.0_f32}),
        );
    let upper = leaks(&raw)?;
    assert_eq!(
        upper.len(),
        1,
        "the sealed lower room cannot hide an unguarded upper-floor leak"
    );
    assert!(
        upper.iter().all(|entry| entry.id == "room 1"
            && entry
                .position
                .get(1)
                .is_some_and(|height| *height > 2.9_f32)),
        "upper-floor evidence must use that room's own height"
    );
    Ok(())
}

#[test]
fn measured_surfaces_survive_reports_without_leaking_from_suppressed_warnings() -> Result<(), String>
{
    let level: LevelDef = serde_json::from_value(serde_json::json!({
        "schema":"places-level","format_version":1_u32,"id":"surface_highlight","name":"Tiny pair",
        "spawn":{"x":0.0_f32,"z":0.0_f32},"rooms":[{"width":2.0_f32,"depth":2.0_f32}],
        "geometry_intent":[{"x":0.0_f32,"z":0.0_f32,"width":2.0_f32,"depth":2.0_f32,"check":"overlap-emission"}]
    })).map_err(|error| error.to_string())?;
    let triangle = Tri {
        key: SurfaceKey::new(SurfaceKind::Floor, 0),
        points: [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]],
        normal: [0.0, 1.0, 0.0],
        centroid: [0.333, 0.0, 0.333],
        area: 0.5,
    };
    let mut checker = Checker::new(&level);
    checker.push(
        "sentinel",
        Severity::Warning,
        "mesh",
        "unrelated prior finding",
        [3.0; 3],
    );
    checker.push_surfaces(
        "overlap-emission",
        Severity::Warning,
        "Floor m0",
        "intentional paired floor",
        [&triangle, &triangle],
    );
    assert_eq!(
        checker.findings.len(),
        1,
        "annotated overlap must remain suppressed"
    );
    assert!(
        checker
            .findings
            .first()
            .is_some_and(|finding| finding.surfaces.is_empty()),
        "suppressed surface findings must never alter the previous record"
    );
    checker.push_surfaces(
        "duplicate-surface",
        Severity::Error,
        "Wall m0",
        "measured pair",
        [&triangle, &triangle],
    );
    let measured = checker.findings.last().ok_or("missing measured finding")?;
    assert_eq!(
        measured.surfaces,
        vec![triangle.points, triangle.points],
        "reported surface highlights must preserve both exact measured triangles"
    );
    let encoded = serde_json::to_value(measured).map_err(|error| error.to_string())?;
    assert!(
        encoded.get("surfaces").is_some(),
        "additive nonempty surface payload must survive protocol serialization"
    );
    Ok(())
}

// The menu's basin exposed duplicated structural bands over ordinary terrain
// skirts. Two 4 m² recesses protect deep and shallow steps without assets,
// transport solving, GPU work or a full shipped-map bake (milliseconds).
#[test]
fn recessed_floor_skirt_owns_the_upper_structural_band() -> Result<(), String> {
    for offset in [-0.65_f32, -0.08_f32] {
        let level:LevelDef=serde_json::from_value(serde_json::json!({
            "schema":"places-level","format_version":1_u32,"id":"recess_band","name":"Recess band",
            "spawn":{"x":0.25_f32,"z":0.25_f32},"rooms":[{"width":2.0_f32,"depth":2.0_f32}],
            "floor_regions":[{"x":0.5_f32,"z":0.5_f32,"width":1.0_f32,"depth":1.0_f32,"offset_y":offset}]
        })).map_err(|error|error.to_string())?;
        let report = super::check_level(&level, "in-memory recess", true);
        assert!(
            !report
                .findings
                .iter()
                .any(|entry| entry.check == "duplicate-surface"),
            "terrain and backing must have one face owner at offset {offset}"
        );
    }
    Ok(())
}

// Essential largest-map regression: 1024 separated sheets share X spans. The
// old sweep exhausted 4000 comparisons before reaching later Z rows. This
// millisecond in-memory test proves complete coverage without raising the pair
// cap, then verifies coincident adversarial input still stops at that cap.
#[test]
fn separated_sheets_complete_with_bounded_coplanar_work() {
    let triangle = |x: f32, z: f32| Tri {
        key: SurfaceKey::new(SurfaceKind::Floor, 0),
        points: [[x, 0.0, z], [x + 1.0, 0.0, z], [x, 0.0, z + 1.0]],
        normal: [0.0, 1.0, 0.0],
        centroid: [x + 0.333, 0.0, z + 0.333],
        area: 0.5,
    };
    let mut separated = Vec::new();
    for x in 0_u16..32 {
        for z in 0_u16..32 {
            separated.push(triangle(f32::from(x) * 10.0, f32::from(z) * 10.0));
        }
    }
    let far_duplicate = separated.len();
    separated.push(triangle(310.0, 310.0));
    let (pairs, complete) = super::coplanar_candidates(&separated, 4_000);
    assert!(
        complete,
        "separated rows must not consume a quadratic X-only budget"
    );
    assert_eq!(
        pairs,
        vec![(far_duplicate.saturating_sub(1), far_duplicate)],
        "the later far-row duplicate must still be inspected"
    );
    let coincident: Vec<_> = (0_u16..256).map(|_| triangle(0.0, 0.0)).collect();
    let (limited_pairs, limited_complete) = super::coplanar_candidates(&coincident, 64);
    assert!(
        !limited_complete,
        "adversarial overlap must still exhaust a finite budget"
    );
    assert_eq!(limited_pairs.len(), 64, "the pair cap must remain exact");
}

#[test]
fn clamped_eave_uses_the_full_wall_solid_and_reports_a_short_box() -> Result<(), String> {
    use crate::engine::level::{LevelSurfaces, wall_solid_slices_profiled};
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
    let surfaces = LevelSurfaces::new(&level);
    let wall = level.walls.first().ok_or("wall")?;
    let generic = wall_solid_slices_profiled(
        wall,
        |at| surfaces.clear_ceiling_height_along(wall, at),
        &surfaces.wall_profile_breaks(wall),
    );
    let approximate = generic.first().ok_or("generic solid")?.top;
    assert_eq!(approximate, 3.46875);
    let inventory = super::level_wall_slices(&level, &surfaces);
    let slices = &inventory.first().ok_or("wall inventory")?.slices;
    assert_eq!(slices.first().ok_or("labelled span")?.top, 3.5);
    let colliders = super::authored_colliders(&level, &surfaces);
    let collider = colliders.first().ok_or("labelled box")?;
    assert_eq!(
        (collider.source.as_str(), collider.aabb.max_y),
        ("wall 0", 3.5)
    );
    let mut actual = level.collision_aabbs();
    let mismatch = |boxes: &[_]| {
        let mut checker = Checker::new(&level);
        checker.check_colliders(&colliders, boxes, &[], &super::SpatialHash::build(&[]));
        checker
            .findings
            .iter()
            .any(|f| f.check == "collision-mismatch")
    };
    assert!(!mismatch(&actual));
    actual.first_mut().ok_or("engine box")?.max_y = approximate;
    assert!(
        mismatch(&actual),
        "the independent checker must catch a real 31.25 mm gap"
    );
    Ok(())
}

#[test]
fn opening_warnings_match_the_surviving_cut_without_rewriting_old_panes() -> Result<(), String> {
    use crate::engine::level::{CeilingProfileDef, LevelSurfaces, WallAxis};
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"roof","name":"Roof",
        "spawn":{"x":1,"z":1},"rooms":[{"width":8,"depth":5,"height":3}],
        "walls":[{"x":0,"z":2,"width":8,"depth":0.2,"openings":[
          {"kind":"window","offset":2,"width":4,"sill":4.1,"height":0.5,"glass":"core:glass_window_clear_01"}
        ]}]
    }"#).map_err(|e|e.to_string())?;
    level.rooms.first_mut().ok_or("room")?.ceiling = CeilingProfileDef::Gable {
        ridge: WallAxis::Z,
        ridge_rise: 2.0,
    };
    for (sill, solid, bare, warning, top) in [
        (4.1_f32, false, false, Some("opening-unused"), None),
        (4.1, true, false, Some("opening-unused"), None),
        (3.8, false, false, Some("opening-partial"), Some(4.0_f32)),
        (3.8, false, true, Some("opening-partial"), Some(4.0)),
        (3.5, true, false, None, Some(4.0)),
        (3.5, false, true, None, Some(4.0)),
    ] {
        let opening = level
            .walls
            .first_mut()
            .and_then(|w| w.openings.first_mut())
            .ok_or("window")?;
        opening.sill = sill;
        opening.solid = solid;
        opening.glass = (!bare).then(|| "core:glass_window_clear_01".to_owned());
        crate::engine::loader::validate_level(&level)?;
        let surfaces = LevelSurfaces::new(&level);
        let wall = level.walls.first().ok_or("wall")?;
        assert_eq!(
            surfaces
                .wall_openings_at_centres(wall)
                .next()
                .map(|(_, cut)| cut.top),
            top
        );
        let boxes = level.collision_aabbs();
        let pane = boxes
            .iter()
            .find(|b| (b.max_z - b.min_z - 0.06).abs() < 0.0001);
        assert_eq!(pane.is_some(), solid);
        if let Some(b) = pane {
            assert_eq!((b.min_y, b.max_y), (sill, sill + 0.5));
        }
        let mesh = crate::engine::render::build_level_geometry(&level);
        let faces = mesh.triangles_for(SurfaceKind::Wall);
        let glass: Vec<_> = faces
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|tri| tri.iter().all(|v| (v.pos[2] - 2.1).abs() < 0.00001))
            .collect();
        assert_eq!(glass.len(), if bare { 0 } else { 2 });
        for v in glass.into_iter().flatten() {
            assert!((v.pos[1] - sill).abs() < 0.0001 || (v.pos[1] - sill - 0.5).abs() < 0.0001);
        }
        assert_eq!(
            boxes.iter().any(|b| b.min_x < 4.0
                && b.max_x >= 4.0
                && b.min_y <= sill + 0.1
                && b.max_y >= sill + 0.1
                && b.min_z < 2.01),
            top.is_none()
        );
        let mut checker = Checker::new(&level);
        checker.check_openings(&surfaces);
        assert_eq!(
            checker.findings.first().map(|f| f.check),
            warning,
            "sill {sill}, glass {}",
            !bare
        );
    }
    Ok(())
}

#[test]
fn curved_wall_check_measures_the_chords_of_the_installed_solid() -> Result<(), String> {
    let level = LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"chord","name":"Chord","spawn":{"x":1,"z":1},
        "rooms":[{"x":-10,"z":-10,"width":20,"depth":20,"height":5}],
        "arc_walls":[{"x":0,"z":0,"radius":8,"height":3,"thickness":0.2,
                      "start_degrees":-30,"sweep_degrees":180,"segments":3},
                     {"x":0,"z":0,"radius":2,"height":3,"thickness":0.01,
                      "start_degrees":7.5,"sweep_degrees":-90,"segments":6}]
    }"#).map_err(|e|e.to_string())?;
    let surfaces = crate::engine::level::LevelSurfaces::new(&level);
    let mut checker = Checker::new(&level);
    checker.check_curves(&surfaces);
    assert_eq!(
        checker
            .findings
            .iter()
            .filter(|f| f.check == "curve-coarse")
            .count(),
        1
    );
    assert!(
        checker
            .findings
            .iter()
            .all(|f| f.severity != Severity::Error),
        "sampling a true circle away from the chord gives false gaps: {:?}",
        checker.findings
    );
    Ok(())
}

#[test]
fn chord_checker_rejects_a_gap_between_probes_or_a_short_roof() {
    use crate::engine::level::ArchitectureBox;
    let mut boxes = [
        ArchitectureBox {
            min: [1.0, 0.0, -1.0],
            max: [4.0, 3.0, 1.0],
        },
        ArchitectureBox {
            min: [0.0, 0.0, -1.0],
            max: [1.0, 2.25, 1.0],
        },
    ];
    let mut spans = Vec::new();
    let mut gap = |colliders: &[ArchitectureBox]| {
        super::chord_gap(colliders, 0.0, [0.0, 2.0, 0.0], [4.0, 3.0, 0.0], &mut spans)
    };
    assert!(
        gap(&boxes).is_none(),
        "two boxes cover the grade in either order"
    );
    boxes[1].max[0] = 0.99;
    assert!(
        gap(&boxes).is_some_and(|p| p[0] > 0.99 && p[0] < 1.0),
        "midpoint-only probes miss this gap"
    );
    boxes[1].max[0] = 1.0;
    boxes[0].max[1] = 2.9;
    assert!(
        gap(&boxes).is_some_and(|p| p[1] > 2.9),
        "a box ending below the chord leaves a gap"
    );
}

#[test]
fn chord_coverage_survives_translation_and_the_maximum_segment_count() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"offset_arc","name":"Offset arc",
        "spawn":{"x":0,"z":0},"rooms":[{"x":-1,"z":-1,"width":2,"depth":2,"height":5}],
        "arc_walls":[{"x":4096,"z":-4096,"y":1,"radius":2,"height":3,"thickness":0.01,
                      "start_degrees":-7.5,"sweep_degrees":-360,"segments":128}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    for count in [6_u32, 128] {
        level.arc_walls.first_mut().ok_or("arc")?.segments = Some(count);
        crate::engine::loader::validate_level(&level)?;
        let surfaces = crate::engine::level::LevelSurfaces::new(&level);
        let mut checker = Checker::new(&level);
        checker.check_curves(&surfaces);
        let gap = checker
            .findings
            .iter()
            .find(|f| f.check == "curved-collision-gap");
        assert!(gap.is_none(), "{gap:?} at {count} segments");
    }
    Ok(())
}

#[test]
fn route_reports_a_visible_stair_sliver_inside_the_ceiling_without_disallowing_correction()
-> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"route","name":"Route",
        "spawn":{"x":1,"z":1},"rooms":[{"width":4,"depth":4,"height":3}],
        "stairs":[{"x":3.99995,"z":1,"width":4,"depth":1,"steps":4,"offset_y":3.1,"rise":0.8}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    for (offset, blocked) in [(3.1_f32, true), (0.0, false)] {
        level.stairs.first_mut().ok_or("flight")?.offset_y = offset;
        crate::engine::loader::validate_level(&level)?;
        let mut checker = Checker::new(&level);
        super::routes::check(&mut checker);
        assert_eq!(
            checker.findings.iter().any(|f| f.check == "route-headroom"),
            blocked
        );
    }
    Ok(())
}
