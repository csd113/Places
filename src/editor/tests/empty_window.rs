//! A tiny numeric-form regression for append-only bare windows, support, and Undo.

use super::{Draft, Tool, generators};
use crate::editor::document::Document;
use crate::engine::level::LevelDef;
use crate::engine::level::zombie_horde::{ExteriorSide, is_empty_window};
use serde_json::{Value, json};

struct Fixture(std::path::PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleanup = std::fs::remove_dir_all(&self.0);
    }
}

fn draft(doc: &Document, offset: &str, sill: &str) -> Draft {
    let tool = Tool::EmptyWindow;
    let owner = Some(0);
    let index = generators::collection(doc.raw(), tool, owner)
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    Draft {
        tool,
        owner,
        index,
        native_cursor: 0,
        native_group: "patrol",
        fields: tool
            .fields()
            .into_iter()
            .map(|field| {
                let content = match field.path.as_ref() {
                    "/offset" => offset,
                    "/sill" => sill,
                    _ => field.default,
                };
                (field, content.into())
            })
            .collect(),
        active: None,
        page: 0,
        preview: false,
        frosting: None,
        frost_drag: None,
        slice_z: false,
        environment_before: false,
        expected: doc.raw().clone(),
        original: None,
    }
}

#[test]
fn empty_window_form_appends_clear_opening_and_undo_preserves_designation() -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("places-empty-window-{}", std::process::id()));
    std::fs::create_dir(&root).map_err(|error| error.to_string())?;
    let fixture = Fixture(root);
    let mut doc = Document::create(&fixture.0.join("map"), "map", "Empty windows")?;
    let (wall_source, _) = doc.wall_segment_candidate([0.5, 0.0, 2.0], [5.5, 0.0, 2.0])?;
    doc.apply_authoring_edit(&doc.raw().clone(), wall_source)?;
    let first = draft(&doc, "0.5", "0.6");
    let candidate = first.candidate(&doc)?;
    first.check_geometry(&doc, &doc.validate_candidate(&candidate)?)?;
    doc.apply_authoring_edit(&first.expected, candidate)?;
    doc.set_horde_window(0, 0, Some(ExteriorSide::Min))?;
    let entry = doc
        .raw()
        .pointer("/walls/0/openings/0/horde_entry/id")
        .and_then(Value::as_str)
        .ok_or("Missing designation")?;
    let mut linked = doc.raw().clone();
    drop(linked.as_object_mut().ok_or("Invalid level")?.insert(
        "zombie_horde_spawns".into(),
        json!([
            {"id":"yard", "position":[1.5_f32, 0.0_f32, 1.0_f32], "entry":entry}
        ]),
    ));
    doc.apply_authoring_edit(&doc.raw().clone(), linked)?;
    let before = doc.raw().clone();

    for (offset, sill) in [("1.0", "0.6"), ("2.1", "2.2")] {
        let invalid = draft(&doc, offset, sill);
        let preview = doc.validate_candidate(&invalid.candidate(&doc)?)?;
        assert!(invalid.check_geometry(&doc, &preview).is_err());
    }
    let second = draft(&doc, "2.1", "0.6");
    let added = second.candidate(&doc)?;
    let accepted = doc.validate_candidate(&added)?;
    second.check_geometry(&doc, &accepted)?;
    let opening = accepted
        .walls
        .first()
        .and_then(|wall| wall.openings.get(1))
        .ok_or("Missing empty window")?;
    assert!(is_empty_window(opening) && opening.horde_entry.is_none());
    assert_eq!(
        added.pointer("/walls/0/openings/0"),
        before.pointer("/walls/0/openings/0")
    );
    assert_eq!(
        added.get("zombie_horde_spawns"),
        before.get("zombie_horde_spawns")
    );
    assert_eq!(doc.raw(), &before, "preview cannot modify source");
    doc.apply_authoring_edit(&second.expected, added)?;
    assert!(doc.undo());
    assert_eq!(doc.raw(), &before);
    Ok(())
}

#[test]
fn empty_window_fits_above_an_arch_shoulder_but_rejects_a_contour_overlap() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level", "format_version":1, "id":"arch_test", "name":"Arch test",
        "spawn":{"x":1,"z":1}, "rooms":[{"width":6,"depth":4,"height":3}],
        "walls":[{"x":0,"z":2,"width":6,"depth":0.2,"height":3,"openings":[
            {"kind":"door","shape":"floor_arch","offset":2,"width":2,"height":2.5},
            {"kind":"window","offset":0.9,"width":1.2,"height":0.5,"sill":2.1}
        ]}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    generators::check_empty_window(&level, Some(0), 1)?;
    let window = level
        .walls
        .first_mut()
        .and_then(|wall| wall.openings.get_mut(1))
        .ok_or("Missing test window")?;
    window.sill = 0.9;
    assert!(generators::check_empty_window(&level, Some(0), 1).is_err());
    Ok(())
}

#[test]
fn empty_window_rejects_a_cut_clipped_at_roof_ownership_boundaries() -> Result<(), String> {
    // The low rooms come first so they own the shared endpoints of the tall span.
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level", "format_version":1, "id":"roof_test", "name":"Roof test",
        "spawn":{"x":1,"z":1}, "rooms":[
            {"x":0,"width":5,"depth":4,"height":2},
            {"x":7,"width":5,"depth":4,"height":2},
            {"x":5,"width":2,"depth":4,"height":3}
        ],
        "walls":[{"x":0,"z":2,"width":12,"depth":0.2,"openings":[
            {"kind":"window","offset":5,"width":2,"height":1.5,"sill":1}
        ]}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    assert!(generators::check_empty_window(&level, Some(0), 0).is_err());
    let window = level
        .walls
        .first_mut()
        .and_then(|wall| wall.openings.first_mut())
        .ok_or("Missing roof test window")?;
    window.height = 1.0;
    generators::check_empty_window(&level, Some(0), 0)
}
