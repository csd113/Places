//! In-memory source fixtures exercise link identity and the play boundary.
use super::{
    BoardSlot, ExteriorSide, WindowEntry, entries, same_authored_links, validate_authoring,
    validate_playable,
};
use crate::engine::{
    level::{LevelDef, LevelSurfaces, WallAxis},
    project::source::read_level_source,
};

const LEVEL: &str = r#"{
    "schema":"places-level","format_version":1,"id":"horde","name":"Horde",
    "game_mode":{"zombie_horde":{}},
    "health":{"enabled":true},
    "spawn":{"x":4,"z":4},
    "rooms":[{"x":0,"z":0,"width":10,"depth":10,"height":3}],
    "walls":[
        {"x":0,"z":0,"width":6,"depth":0.2,"height":3,"openings":[
            {"kind":"window","offset":1,"width":1,"height":1,"sill":1,
             "horde_entry":{"id":"north","exterior":"min"}},
            {"kind":"window","offset":3,"width":1,"height":1,"sill":1}
        ]},
        {"x":10,"z":2,"width":0.2,"depth":6,"height":3,"openings":[
            {"kind":"window","offset":1,"width":1,"height":1,"sill":1,
             "horde_entry":{"id":"east","exterior":"max"}}
        ]}
    ],
    "zombie_horde_spawns":[
        {"id":"north_spawn","position":[1.5,0,-2],"entry":"north"},
        {"id":"east_spawn","position":[12,0,3.5],"entry":"east"}
    ]
}"#;

fn read(level: &LevelDef) -> Result<LevelDef, String> {
    let bytes = serde_json::to_vec(level).map_err(|error| error.to_string())?;
    read_level_source(&bytes).map(|(_, decoded)| decoded)
}

#[test]
fn zombie_horde_links_follow_opening_identity_and_leave_ordinary_windows_unchanged()
-> Result<(), String> {
    let (_, source) = read_level_source(LEVEL.as_bytes())?;
    validate_playable(&source)?;
    assert_eq!(entries(&source).count(), 2);
    let mut reordered = source.clone();
    reordered.walls.reverse();
    for wall in &mut reordered.walls {
        wall.openings.reverse();
    }
    let reopened = read(&reordered)?;
    validate_playable(&reopened)?;
    assert!(same_authored_links(&source, &reopened));

    let north = reordered.walls.last_mut().ok_or("missing wall")?;
    let opening = north.openings.last_mut().ok_or("missing window")?;
    opening.offset = 1.25;
    assert!(!same_authored_links(&source, &read(&reordered)?));
    let unlinked_wall = reordered.walls.last_mut().ok_or("missing wall")?;
    let unlinked_opening = unlinked_wall.openings.last_mut().ok_or("missing window")?;
    unlinked_opening.horde_entry = None;
    let error = read(&reordered).err().ok_or("dangling link was accepted")?;
    assert!(error.contains("links to unknown entry 'north'"), "{error}");
    Ok(())
}

#[test]
fn zombie_horde_source_saves_a_draft_but_play_requires_a_link() -> Result<(), String> {
    let (_, mut draft) = read_level_source(LEVEL.as_bytes())?;
    let spawn = draft
        .zombie_horde_spawns
        .first_mut()
        .ok_or("missing spawn")?;
    spawn.entry = None;
    let reopened = read(&draft)?;
    assert!(same_authored_links(&reopened, &draft));
    let error = validate_playable(&reopened)
        .err()
        .ok_or("draft can build")?;
    assert!(
        error.contains("Link Zombie Horde spawn 'north_spawn'"),
        "{error}"
    );
    let (_, mut playable) = read_level_source(LEVEL.as_bytes())?;
    playable.health.enabled = false;
    let health_error = validate_playable(&read(&playable)?)
        .err()
        .ok_or("Horde with disabled health can play")?;
    assert!(
        health_error.contains("Game Modes > Health"),
        "{health_error}"
    );
    playable.health.enabled = true;
    playable.saving = true;
    let saving_error = validate_playable(&read(&playable)?)
        .err()
        .ok_or("Horde with in-game checkpoints can play")?;
    assert!(saving_error.contains("checkpoints"), "{saving_error}");
    draft.game_mode = None;
    validate_playable(&read(&draft)?)?;
    Ok(())
}

#[test]
fn zombie_horde_rejects_invalid_entries_and_spawn_links() -> Result<(), String> {
    for (before, after, message) in [
        (
            "\"id\":\"east\"",
            "\"id\":\"north\"",
            "Duplicate Zombie Horde window",
        ),
        (
            "\"id\":\"east_spawn\"",
            "\"id\":\"north_spawn\"",
            "Duplicate Zombie Horde spawn",
        ),
        (
            "\"id\":\"east_spawn\"",
            "\"id\":\"bad spawn\"",
            "Zombie Horde spawn: invalid",
        ),
        (
            "\"offset\":1,\"width\":1",
            "\"glass\":\"core:glass\",\"offset\":1,\"width\":1",
            "empty window",
        ),
        (
            "\"offset\":1,\"width\":1",
            "\"solid\":true,\"offset\":1,\"width\":1",
            "empty window",
        ),
        (
            "\"height\":1,\"sill\":1",
            "\"height\":1,\"sill\":4",
            "no clear opening",
        ),
        ("[1.5,0,-2]", "[1.5,0,2]", "designated exterior side"),
    ] {
        let invalid = LEVEL.replacen(before, after, 1);
        assert_ne!(invalid, LEVEL);
        let error = read_level_source(invalid.as_bytes()).err().ok_or(message)?;
        assert!(error.contains(message), "{error}");
    }
    Ok(())
}

#[test]
fn zombie_horde_invalid_ids_use_bounded_diagnostics() -> Result<(), String> {
    for bad_id in ["x\u{1b}[0m\n".to_owned(), "x".repeat(1_024)] {
        let quoted = serde_json::to_string(&bad_id).map_err(|error| error.to_string())?;
        for (field, original, context) in [
            ("id", "north", "window entry"),
            ("id", "north_spawn", "spawn"),
            ("entry", "north", "spawn entry link"),
        ] {
            let invalid = LEVEL.replacen(
                &format!("\"{field}\":\"{original}\""),
                &format!("\"{field}\":{quoted}"),
                1,
            );
            let error = read_level_source(invalid.as_bytes())
                .err()
                .ok_or("invalid ID was accepted")?;
            assert_eq!(
                error,
                format!(
                    "Zombie Horde {context}: invalid ID; use 1–96 lowercase letters, digits, '_' or '-'"
                )
            );
        }
    }
    Ok(())
}

#[test]
fn zombie_horde_recovery_rejects_duplicate_and_ineligible_designations() -> Result<(), String> {
    let (_, editable) = read_level_source(LEVEL.as_bytes())?;
    let mut recovered = editable.clone();
    let duplicate_wall = recovered.walls.first_mut().ok_or("missing wall")?;
    let designated = duplicate_wall
        .openings
        .first()
        .ok_or("missing designated window")?;
    duplicate_wall.openings.push(designated.clone());
    assert!(!same_authored_links(&recovered, &editable));
    let wall = recovered.walls.first_mut().ok_or("missing wall")?;
    drop(wall.openings.pop());
    let glazed_window = wall
        .openings
        .first_mut()
        .ok_or("missing designated window")?;
    glazed_window.glass = Some("core:glass".into());
    assert!(!same_authored_links(&recovered, &editable));
    let arched_window = recovered
        .walls
        .first_mut()
        .and_then(|candidate| candidate.openings.first_mut())
        .ok_or("missing designated window")?;
    arched_window.glass = None;
    arched_window.shape = crate::engine::level::OpeningShape::Arch;
    assert!(!same_authored_links(&recovered, &editable));
    Ok(())
}

// This two-axis fixture protects installed orientation and recovery integrity
// without baking or loading a native map.
#[test]
fn zombie_horde_board_slots_round_trip_as_interior_mounts() -> Result<(), String> {
    let (_, mut authored) = read_level_source(LEVEL.as_bytes())?;
    for opening in authored
        .walls
        .iter_mut()
        .flat_map(|wall| &mut wall.openings)
    {
        let boards = WindowEntry::fit_boards(opening, 3)?;
        if let Some(entry) = &mut opening.horde_entry {
            entry.boards = boards;
        }
    }
    let reopened = read(&authored)?;
    assert!(same_authored_links(&authored, &reopened));
    let geometry = LevelSurfaces::new(&reopened);
    for (wall, opening, entry) in entries(&reopened) {
        let (_, slice) = geometry
            .wall_openings_at_centres(wall)
            .find(|(cutout, _)| std::ptr::eq(*cutout, opening))
            .ok_or("missing aperture")?;
        let poses: Vec<_> = entry.board_poses(wall, opening, slice).collect();
        let [low, middle, high] = poses.as_slice() else {
            return Err("expected all three installed board poses".into());
        };
        assert_eq!(low.axis, wall.axis());
        let bounds = low.bounds();
        match wall.axis() {
            WallAxis::X => {
                assert!(
                    bounds.min[2] > 0.2,
                    "board is on the inside of the north wall"
                );
                assert!((bounds.min[0] - 0.94).abs() < 1e-4);
                assert!((bounds.max[0] - 2.06).abs() < 1e-4);
            }
            WallAxis::Z => {
                assert!(
                    bounds.max[0] < 10.0,
                    "board is on the inside of the east wall"
                );
                assert!((bounds.min[2] - 2.94).abs() < 1e-4);
                assert!((bounds.max[2] - 4.06).abs() < 1e-4);
            }
        }
        assert!(bounds.min[1] > 1.0 && high.bounds().max[1] < 2.0);
        assert!(
            bounds.max[1] < middle.bounds().min[1] && middle.bounds().max[1] < high.bounds().min[1]
        );
    }
    let north = authored.walls.first_mut().ok_or("missing north wall")?;
    let ordinary = north.openings.last().ok_or("missing ordinary window")?;
    assert!(ordinary.horde_entry.is_none());
    let north_entry = north
        .openings
        .first_mut()
        .and_then(|opening| opening.horde_entry.as_mut())
        .ok_or("missing north entry")?;
    north_entry
        .boards
        .first_mut()
        .ok_or("missing first slot")?
        .bottom += 0.01;
    assert!(!same_authored_links(&reopened, &read(&authored)?));

    let east = authored.walls.last_mut().ok_or("missing east wall")?;
    east.depth = 8.0;
    for (wall, (offset, width)) in authored.walls.iter_mut().zip([(2.0, 0.58), (4.0, 2.68)]) {
        let opening = wall
            .openings
            .first_mut()
            .ok_or("missing width-boundary window")?;
        opening.offset = offset;
        opening.width = width;
        let boards = WindowEntry::fit_boards(opening, 1)?;
        let entry = opening.horde_entry.as_mut().ok_or("missing entry")?;
        entry.boards = boards;
    }
    assert!(same_authored_links(&authored, &read(&authored)?));
    Ok(())
}

// External and recovered source can supply arbitrary offsets. Validation
// must reject layouts that the Basic fit action would never emit.
#[test]
fn zombie_horde_rejects_board_slots_that_do_not_fit() -> Result<(), String> {
    let (_, level) = read_level_source(LEVEL.as_bytes())?;
    for (bottoms, message) in [
        (&[0.1, 0.3, 0.5, 0.7][..], "at most three"),
        (&[f32::NAN][..], "6 cm gap"),
        (&[0.01][..], "6 cm gap"),
        (&[0.8, 0.5][..], "order the boards"),
        (&[0.9][..], "6 cm gap"),
    ] {
        let mut candidate = level.clone();
        let candidate_entry = candidate
            .walls
            .first_mut()
            .and_then(|wall| wall.openings.first_mut())
            .and_then(|open| open.horde_entry.as_mut())
            .ok_or("missing candidate entry")?;
        candidate_entry.boards = bottoms.iter().map(|&bottom| BoardSlot { bottom }).collect();
        let error = validate_authoring(&candidate)
            .err()
            .ok_or("invalid boards accepted")?;
        assert!(error.contains(message), "{error}");
        assert!(!same_authored_links(&candidate, &level));
    }
    let mut adjacent = level;
    let wall = adjacent.walls.first_mut().ok_or("missing north wall")?;
    let [designated, ordinary] = wall.openings.as_mut_slice() else {
        return Err("missing the adjacent window".into());
    };
    let entry = designated.horde_entry.as_mut().ok_or("missing entry")?;
    entry.boards.push(BoardSlot { bottom: 0.4 });
    ordinary.offset = 2.03;
    let opening_error = validate_authoring(&adjacent)
        .err()
        .ok_or("board was allowed to obstruct the ordinary window")?;
    assert!(
        opening_error.contains("overlaps another opening"),
        "{opening_error}"
    );

    let neighbor = adjacent
        .walls
        .first_mut()
        .and_then(|carrier| carrier.openings.last_mut())
        .ok_or("missing adjacent window")?;
    neighbor.offset = 2.09;
    neighbor.horde_entry = Some(WindowEntry {
        id: "adjacent".into(),
        exterior: ExteriorSide::Min,
        boards: vec![BoardSlot { bottom: 0.4 }],
    });
    let board_error = validate_authoring(&adjacent)
        .err()
        .ok_or("overlapping mounts were accepted on the shared jamb")?;
    assert!(
        board_error.contains("overlaps another window's mounted board"),
        "{board_error}"
    );
    Ok(())
}

#[test]
fn an_interior_board_below_the_eave_keeps_its_historical_clearance() -> Result<(), String> {
    let (_, mut level) = read_level_source(LEVEL.as_bytes())?;
    level.rooms.first_mut().ok_or("room")?.ceiling =
        crate::engine::level::CeilingProfileDef::Gable {
            ridge: WallAxis::X,
            ridge_rise: 10.0,
        };
    let wall = level.walls.first_mut().ok_or("wall")?;
    wall.height = None;
    let window = wall.openings.first_mut().ok_or("window")?;
    window.height = 2.1;
    window
        .horde_entry
        .as_mut()
        .ok_or("entry")?
        .boards
        .push(BoardSlot { bottom: 0.5 });
    let geometry = LevelSurfaces::new(&level);
    let (north, opening, _) = entries(&level).next().ok_or("entry")?;
    assert!(
        !geometry.wall_contains_rectangular_opening(north, opening),
        "a new pane cannot span the entire thickness"
    );
    validate_playable(&read(&level)?)?;
    level
        .walls
        .first_mut()
        .ok_or("wall")?
        .openings
        .first_mut()
        .ok_or("window")?
        .height = 2.5;
    assert!(
        validate_authoring(&level).is_err(),
        "preserve the centreline head check"
    );
    Ok(())
}
