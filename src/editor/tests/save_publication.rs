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

#[test]
fn compact_scene_at_the_exact_limit_survives_a_failed_save_and_reopens() -> Result<(), String> {
    use crate::engine::level::MAX_LEVEL_JSON_BYTES;

    let (_project, mut doc) = Project::create("scene-size")?;
    let source = doc.root().join("levels/entry.json");
    let original = read(&source)?;
    let mut raw = doc.raw().clone();
    *raw.get_mut("name").ok_or("Missing scene name")? = json!("Edited scene");
    let light = raw
        .pointer_mut("/ceiling_lights/0")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("Missing starter light")?;
    drop(light.insert(
        "future_light".into(),
        json!({"wide": u64::MAX, "fraction": 0.125_f64}),
    ));
    drop(raw.as_object_mut().ok_or("Missing scene object")?.insert(
        "future_scene".into(),
        json!({"escaped": "é\n\\\"", "padding": ""}),
    ));
    let empty_size = serde_json::to_vec(&raw)
        .map_err(|error| error.to_string())?
        .len();
    let limit = usize::try_from(MAX_LEVEL_JSON_BYTES).map_err(|error| error.to_string())?;
    let padding = limit
        .checked_sub(empty_size)
        .ok_or("Fixture exceeds source limit")?;
    // Escapes count as two serialized bytes each but need only one in the
    // retained JSON, keeping this exact-boundary fixture in the heap budget.
    *raw.pointer_mut("/future_scene/padding")
        .ok_or("Missing padding")? = json!(format!(
        "{}{}",
        "\\".repeat(padding / 2),
        "x".repeat(padding % 2)
    ));
    doc.accept_edit(raw)?;
    FAIL_REPLACEMENT.set(Some(source.clone()));
    let failure = doc
        .save()
        .err()
        .ok_or("Replacement unexpectedly succeeded")?;
    assert!(
        failure.contains("Injected atomic replacement failure"),
        "{failure}"
    );
    assert_eq!(
        read(&source)?,
        original,
        "a failed save preserves the previous bytes"
    );
    assert!(
        doc.selected_is_dirty(),
        "a failed save keeps the accepted edit"
    );

    doc.save_all()?;
    let compact = serde_json::to_vec(doc.raw()).map_err(|error| error.to_string())?;
    assert_eq!(
        compact.len(),
        limit,
        "fixture exercises the inclusive byte limit"
    );
    assert_eq!(
        read(&source)?,
        compact,
        "fallback uses exact deterministic compact JSON"
    );
    let reopened = Document::open(doc.root())?;
    assert!(
        reopened.raw() == doc.raw(),
        "reopen preserves edited values and nested unknown fields"
    );
    drop(reopened);

    let mut too_large = doc.raw().clone();
    *too_large.get_mut("name").ok_or("Missing scene name")? = json!("Edited scenex");
    let oversize = doc
        .accept_edit(too_large)
        .err()
        .ok_or("Oversized edit accepted")?;
    assert!(
        oversize.contains("Level source exceeds the engine source limit"),
        "{oversize}"
    );
    assert!(
        !doc.selected_is_dirty(),
        "a rejected edit leaves the savepoint clean"
    );
    assert_eq!(
        read(&source)?,
        compact,
        "oversize rejection cannot replace the prior scene"
    );
    Ok(())
}

#[test]
fn compact_fallback_preserves_the_prior_scene_if_fresh_open_would_refuse() -> Result<(), String> {
    use crate::engine::level::MAX_LEVEL_JSON_BYTES;
    use serde_json::Value;

    // The open prescan charges four Values for each array separator. About
    // 27 MiB of actual Values therefore adds over 96 MiB to the 160 MiB
    // prescan charge for the exact-size compact file.
    const NULLS: usize = 27 * 1024 * 1024 / std::mem::size_of::<Value>();
    let (_project, mut doc) = Project::create("compact-reopen-budget")?;
    let source = doc.root().join("levels/entry.json");
    let original = read(&source)?;
    let mut raw = doc.raw().clone();
    let scene = raw.as_object_mut().ok_or("Missing scene object")?;
    drop(scene.insert(
        "future_array".into(),
        Value::Array(vec![Value::Null; NULLS]),
    ));
    drop(scene.insert("future_padding".into(), json!("")));
    let size = serde_json::to_vec(&raw)
        .map_err(|error| error.to_string())?
        .len();
    let limit = usize::try_from(MAX_LEVEL_JSON_BYTES).map_err(|error| error.to_string())?;
    let padding = limit
        .checked_sub(size)
        .ok_or("Fixture exceeds source limit")?;
    *raw.get_mut("future_padding").ok_or("Missing padding")? = json!("x".repeat(padding));

    doc.accept_edit(raw)?;
    let rejected = doc
        .save_all()
        .err()
        .ok_or("Unreopenable compact scene was written")?;
    assert!(rejected.contains("reopen memory budget"), "{rejected}");
    assert_eq!(read(&source)?, original, "refusal must precede publication");
    assert!(
        doc.selected_is_dirty(),
        "refusal keeps the accepted edit available"
    );
    assert!(
        Document::open(doc.root()).is_ok(),
        "the previous scene still reopens"
    );
    Ok(())
}

#[test]
fn manifest_publication_checks_exact_pretty_bytes_before_replacing_or_staging() -> Result<(), String>
{
    use crate::engine::project::{MANIFEST_NAME, MAX_MANIFEST_BYTES, ProjectLevel, ProjectPath};

    let (_project, starter) = Project::create("manifest-size")?;
    let mut manifest = starter.manifest().clone();
    let root = starter.root().to_path_buf();
    let destination = root.join(MANIFEST_NAME);
    drop(starter);
    manifest.description = "base".into();
    // Tiny starter scenes make a valid project whose descriptions can fill a
    // large manifest without introducing any large or baked scenes.
    for index in 0_u8..64 {
        let id = format!("member-{index}");
        let source = ProjectPath::new(format!("levels/{id}.json"))?;
        let scene = super::persistence::starter_scene_bytes(&id, &id)?;
        fs::write(root.join(source.as_str()), scene).map_err(|error| error.to_string())?;
        manifest.levels.push(ProjectLevel {
            id,
            source,
            display_name: String::new(),
            description: ".".into(),
            thumbnail: None,
            scripts: Vec::new(),
        });
    }
    let pretty = |value: &_| serde_json::to_vec_pretty(value).map_err(|error| error.to_string());
    let limit = usize::try_from(MAX_MANIFEST_BYTES).map_err(|error| error.to_string())?;
    let mut padding = limit
        .saturating_sub(1)
        .saturating_sub(pretty(&manifest)?.len());
    for member in manifest.levels.iter_mut().skip(1) {
        let fill = padding.min(4095);
        member.description.push_str(&"x".repeat(fill));
        padding = padding.saturating_sub(fill);
    }
    let before = pretty(&manifest)?;
    assert_eq!(
        before.len(),
        limit.saturating_sub(1),
        "fixture starts one byte below the manifest limit"
    );
    fs::write(&destination, before).map_err(|error| error.to_string())?;

    let mut doc = Document::open(&root)?;
    doc.update_manifest("description", "basex")?;
    let exact = read(&destination)?;
    assert_eq!(
        exact.len(),
        limit,
        "the exact pretty manifest limit is inclusive"
    );
    assert_eq!(Document::open(&root)?.manifest().description, "basex");

    let failure = doc
        .update_manifest("description", "basexx")
        .err()
        .ok_or("Oversized manifest published")?;
    assert!(
        failure.contains("project manifest exceeds 256 KiB"),
        "{failure}"
    );
    assert_eq!(
        read(&destination)?,
        exact,
        "oversized manifest must leave the previous file intact"
    );

    let add_error = doc
        .add_level("new")
        .err()
        .ok_or("Oversized member manifest published")?;
    assert!(
        add_error.contains("project manifest exceeds 256 KiB"),
        "{add_error}"
    );
    assert_eq!(
        read(&destination)?,
        exact,
        "a rejected Add cannot replace the prior manifest"
    );
    assert!(
        !root.join("levels/new.json").exists(),
        "Add preflights before publishing the new scene"
    );
    assert!(
        !root.join(".places-editor-pending-member").exists(),
        "Add preflights before staging recovery"
    );
    Ok(())
}

// Exercise the final disk boundary independently of the edit gate. Neither
// stale typed cache nor an otherwise valid project can admit bad raw identity.
#[test]
fn save_rechecks_authored_identity_before_replacing_source() -> Result<(), String> {
    let (_fixture, mut doc) = Project::create("identity")?;
    let path = doc.project.resolve(&doc.manifest().level(None)?.source)?;
    let before = read(&path)?;
    doc.set_crosshair(false)?;
    let valid = doc.raw().clone();
    for (field, invalid, message) in [
        (
            "name",
            "é".repeat(129),
            "package name is longer than 256 bytes",
        ),
        (
            "author",
            "Bad\nAuthor".into(),
            "package author contains control characters",
        ),
    ] {
        doc.selected.raw = valid.clone();
        drop(
            doc.selected
                .raw
                .as_object_mut()
                .ok_or("Invalid starter scene")?
                .insert(field.into(), json!(invalid)),
        );
        for result in [doc.save(), doc.save_all()] {
            let error = result
                .err()
                .ok_or("Invalid member identity was published")?;
            assert!(
                error.contains(&*path.to_string_lossy()) && error.contains(message),
                "{error}"
            );
        }
        assert_eq!(
            read(&path)?,
            before,
            "failure must leave prior bytes intact"
        );
        assert!(doc.selected_is_dirty(), "failure must retain pending edits");
    }
    doc.selected.raw = valid;
    doc.save()?;
    assert!(
        !Document::open(doc.root())?.level().crosshair,
        "valid control saves"
    );
    Ok(())
}
