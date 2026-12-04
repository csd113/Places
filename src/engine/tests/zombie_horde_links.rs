//! In-memory source fixtures exercise link identity and the play boundary.
use super::{entries, same_authored_links, validate_playable};
use crate::engine::{level::LevelDef, project::source::read_level_source};

const LEVEL: &str = r#"{
    "schema":"places-level","format_version":1,"id":"horde","name":"Horde",
    "game_mode":{"zombie_horde":{}},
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
