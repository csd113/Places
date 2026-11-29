//! Two tiny editor-authored fixtures isolate real writer contention and late
//! publication failures without rendering, asset discovery, or a bake.

use super::{Document, persistence::FAIL_REPLACEMENT};
use crate::engine::game_mode::GameMode;
use serde_json::json;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

struct Project(PathBuf);

impl Project {
    fn create(scenario: &str) -> Result<(Self, Document), String> {
        let path =
            std::env::temp_dir().join(format!("places-save-{scenario}-{}", std::process::id()));
        let document = Document::create(&path, "entry", "Save test")?;
        Ok((Self(path), document))
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _cleanup = fs::remove_dir_all(&self.0);
    }
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn rename_level(document: &mut Document, name: &str) -> Result<(), String> {
    let mut raw = document.raw().clone();
    *raw.get_mut("name").ok_or("Starter name missing")? = json!(name);
    document.accept_edit(raw)
}

#[test]
fn ordinary_saves_refuse_a_separately_opened_writer_then_recheck_stale_bytes() -> Result<(), String>
{
    let (_project, mut winner) = Project::create("contention")?;
    winner.save()?;
    let mut stale = Document::open(winner.root())?;
    let source = winner.root().join("levels/entry.json");
    let original = read(&source)?;
    rename_level(&mut winner, "Winner")?;
    rename_level(&mut stale, "Unsaved stale edit")?;

    // An independently opened handle, not a clone of the writer's descriptor.
    let holder = OpenOptions::new()
        .read(true)
        .write(true)
        .open(winner.root().join(".places-editor-project.lock"))
        .map_err(|error| error.to_string())?;
    holder.try_lock().map_err(|error| error.to_string())?;
    for result in [winner.save(), stale.save_all()] {
        let busy = result.err().ok_or("Save unexpectedly passed a held lock")?;
        assert!(busy.contains("Another editor"), "{busy}");
    }
    assert_eq!(read(&source)?, original);
    assert!(
        winner.selected_is_dirty() && stale.selected_is_dirty(),
        "contention does not mark either buffer clean"
    );

    drop(holder);
    winner.save()?;
    let published = read(&source)?;
    assert_ne!(published, original);
    assert_eq!(Document::open(winner.root())?.raw(), winner.raw());
    let conflict = stale.save_all().err().ok_or("Stale retry succeeded")?;
    assert!(
        conflict.contains("Source changed outside the editor"),
        "{conflict}"
    );
    assert_eq!(read(&source)?, published);
    assert_eq!(stale.raw().get("name"), Some(&json!("Unsaved stale edit")));
    assert!(
        stale.selected_is_dirty(),
        "conflict preserves the dirty edit"
    );
    assert!(stale.undo(), "conflict preserves undo");
    assert!(
        !stale.selected_is_dirty(),
        "undo restores its original savepoint"
    );
    assert!(stale.redo(), "unsaved state is also redoable");
    assert!(stale.selected_is_dirty(), "redo restores the unsaved edit");
    Ok(())
}

fn script_is_dirty(doc: &Document, name: &str) -> Result<bool, String> {
    doc.scripts
        .get(name)
        .map(super::scripts::ScriptDocument::is_dirty)
        .ok_or_else(|| format!("Script buffer missing: {name}"))
}

fn check_script_history(
    doc: &mut Document,
    name: &str,
    before: &[u8],
    after: &str,
    was_saved: bool,
) -> Result<(), String> {
    assert_eq!(doc.script_text(name), Some(after));
    assert_eq!(script_is_dirty(doc, name)?, !was_saved);
    assert!(
        doc.script_history(name, false),
        "script {name} retains undo"
    );
    assert_eq!(doc.script_text(name).map(str::as_bytes), Some(before));
    assert_eq!(script_is_dirty(doc, name)?, was_saved);
    assert!(doc.script_history(name, true), "script {name} retains redo");
    assert_eq!(doc.script_text(name), Some(after));
    assert_eq!(script_is_dirty(doc, name)?, !was_saved);
    Ok(())
}

#[test]
fn save_all_reports_only_completed_replacements_and_new_sidecars() -> Result<(), String> {
    let (_project, mut doc) = Project::create("partial")?;
    let a = doc.create_script()?;
    let b = doc.create_script()?;
    doc.save_all()?;
    let level = doc.project.resolve(&doc.manifest().level(None)?.source)?;
    let script_a = doc.root().join(&a);
    let script_b = doc.root().join(&b);
    let old_level = read(&level)?;
    let old_a = read(&script_a)?;
    let old_b = read(&script_b)?;

    let mut mode = GameMode::from_level(doc.level());
    mode.mode.name = "Sidecar test".into();
    doc.apply_game_mode(&mode)?;
    let mode_path = mode.project_path()?;
    let sidecar = doc.root().join(mode_path.as_str());
    assert!(
        !sidecar.exists(),
        "the sidecar must be new on the first attempt"
    );
    let new_a = "-- first edit\nreturn {}\n";
    let new_b = "-- second edit\nreturn {}\n";
    doc.set_script_text(&a, new_a.into())?;
    doc.set_script_text(&b, new_b.into())?;
    let mut new_level = serde_json::to_vec_pretty(doc.raw()).map_err(|error| error.to_string())?;
    new_level.push(b'\n');

    FAIL_REPLACEMENT.set(Some(level.clone()));
    let mode_only = doc
        .save_all()
        .err()
        .ok_or("Level replacement did not fail")?;
    let mode_relative = sidecar
        .strip_prefix(doc.root())
        .map_err(|error| error.to_string())?;
    let mode_report = format!(
        "Save incomplete. Saved files: none. New game-mode sidecars: {mode_relative:?}. Could not save level "
    );
    assert!(mode_only.starts_with(&mode_report), "{mode_only}");
    assert_eq!(read(&level)?, old_level);
    assert_eq!(read(&script_a)?, old_a);
    assert_eq!(read(&script_b)?, old_b);
    assert_eq!(read(&sidecar)?, mode.bytes()?);
    assert!(
        doc.selected_is_dirty(),
        "publishing a sidecar is not saving a level"
    );

    FAIL_REPLACEMENT.set(Some(script_b.clone()));
    let partial = doc
        .save_all()
        .err()
        .ok_or("Second script replacement did not fail")?;
    let level_relative = level
        .strip_prefix(doc.root())
        .map_err(|error| error.to_string())?;
    let script_relative = script_a
        .strip_prefix(doc.root())
        .map_err(|error| error.to_string())?;
    let saved_report = format!(
        "Save incomplete. Saved files: {level_relative:?}, {script_relative:?}. New game-mode sidecars: none. Could not save script {}:",
        script_b.display()
    );
    assert!(partial.starts_with(&saved_report), "{partial}");
    assert_eq!(read(&level)?, new_level);
    assert_eq!(read(&script_a)?, new_a.as_bytes());
    assert_eq!(read(&script_b)?, old_b);
    assert_eq!(read(&sidecar)?, mode.bytes()?);
    assert!(
        !doc.selected_is_dirty(),
        "level replacement advances its savepoint"
    );
    assert!(
        doc.undo() && doc.selected_is_dirty(),
        "saved level retains undo"
    );
    assert!(
        doc.redo() && !doc.selected_is_dirty(),
        "redo returns to the saved level"
    );
    check_script_history(&mut doc, &a, &old_a, new_a, true)?;
    check_script_history(&mut doc, &b, &old_b, new_b, false)?;

    doc.save_all()?;
    assert!(!doc.is_dirty(), "retry saves the remaining buffer");
    assert_eq!(read(&level)?, new_level);
    assert_eq!(read(&script_a)?, new_a.as_bytes());
    assert_eq!(read(&script_b)?, new_b.as_bytes());
    let mut reopened = Document::open(doc.root())?;
    reopened.open_script(&b)?;
    assert_eq!(reopened.raw(), doc.raw());
    assert_eq!(reopened.script_text(&b), Some(new_b));
    Ok(())
}
