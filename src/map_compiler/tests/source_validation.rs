//! Editor-created starter scenes exercise the shared gates, then small negative
//! input mutations check for drift. No assets, GPU, build outputs or bake needed.

use crate::editor::document::{Document, ObjectId, flicker::Flicker};
use crate::engine::{package::project::snapshot, project::ProjectFolder};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

use super::super::project::read_source;

struct Fixture(PathBuf);

impl Fixture {
    fn new(scenario: &str) -> Result<Self, String> {
        let root =
            std::env::temp_dir().join(format!("places-source-{scenario}-{}", std::process::id()));
        fs::create_dir(&root).map_err(|error| error.to_string())?;
        Ok(Self(
            fs::canonicalize(root).map_err(|error| error.to_string())?,
        ))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleanup = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    fs::write(path, bytes).map_err(|error| error.to_string())
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| error.to_string())
}

fn encode(value: &Value) -> Result<Vec<u8>, String> {
    serde_json::to_vec(value).map_err(|error| error.to_string())
}

fn reject<T>(result: Result<T, String>, source: &Path, field: &str) -> Result<(), String> {
    let error = result
        .err()
        .ok_or_else(|| format!("Accepted invalid {field}"))?;
    assert!(error.contains(&*source.to_string_lossy()), "{error}");
    assert!(error.contains(field), "{error}");
    Ok(())
}

fn project_snapshot(root: &Path) -> Result<(), String> {
    let project = ProjectFolder::open(root)?;
    drop(snapshot(&project, &|| Ok(()))?);
    Ok(())
}

#[test]
fn shared_level_source_checks_preserve_unknown_data_and_reject_invalid_input() -> Result<(), String>
{
    let fixture = Fixture::new("data")?;
    let project = fixture.0.join("project");
    let starter = Document::create(&project, "entry", "Valid project title")?;
    let source = project.join("levels/entry.json");
    let mut import = Document::create(&fixture.0.join("import"), "other", "Import target")?;
    let baseline = String::from_utf8(read(&source)?).map_err(|error| error.to_string())?;
    let object_body = baseline
        .strip_prefix('{')
        .ok_or("Expected a starter object")?;
    let mut title = starter.raw().clone();
    // Only the member's title is invalid: this is 129 characters but 258 bytes.
    *title.get_mut("name").ok_or("Missing title")? = json!("é".repeat(129));
    let mut author = starter.raw().clone();
    drop(
        author
            .as_object_mut()
            .ok_or("Expected a starter object")?
            .insert("author".into(), json!("Bad\nAuthor")),
    );
    for (bytes, field) in [
        (
            format!(r#"{{"future":[{{"only_future":1,"only_future":2}}],{object_body}"#)
                .into_bytes(),
            "duplicate key 'only_future'",
        ),
        (
            format!(r#"{{"future":[{{"til~de/key":0.123456789012345678901}}],{object_body}"#)
                .into_bytes(),
            "#/future/0/til~0de~1key",
        ),
        (
            format!(r#"{{"editor_placement_intent":{{"version":2,"ignores":[]}}, {object_body}"#)
                .into_bytes(),
            "editor_placement_intent",
        ),
        (encode(&title)?, "package name is longer than 256 bytes"),
        (
            encode(&author)?,
            "package author contains control characters",
        ),
    ] {
        write(&source, &bytes)?;
        reject(Document::open(&project), &source, field)?;
        reject(import.import_level(&source), &source, field)?;
        reject(read_source(&source, None), &source, field)?;
        reject(read_source(&project, Some("entry")), &source, field)?;
        reject(project_snapshot(&project), &source, field)?;
    }

    let valid =
        format!(r#"{{"author":"","future":[{{"til~de/key":0.125}}],{object_body}"#).into_bytes();
    write(&source, &valid)?;
    let standalone = read_source(&source, None)?;
    assert!(
        standalone.level.author.is_empty(),
        "empty optional author is valid"
    );
    assert_eq!(
        standalone.source_hash,
        crate::engine::package::hash::sha256_hex(&valid),
        "standalone identity is exact bytes"
    );
    drop(read_source(&project, Some("entry"))?);
    project_snapshot(&project)?;
    let opened = Document::open(&project)?;
    assert_eq!(import.import_level(&source)?, "entry");
    let imported = import.root().join("levels/entry.json");
    assert_eq!(
        read(&imported)?,
        valid,
        "Import must retain byte-exact source"
    );
    import.set_crosshair(false)?;
    import.save()?;
    let mut reopened = Document::open(import.root())?;
    reopened.select_level("entry")?;
    assert_eq!(
        reopened.raw().get("future"),
        opened.raw().get("future"),
        "the same unknown nested field must survive import, save and reopen"
    );
    assert_eq!(
        reopened.raw().pointer("/future/0/til~0de~1key"),
        Some(&json!(0.125_f64)),
        "unique extension remains intact"
    );
    project_snapshot(import.root())
}

#[test]
fn linked_flicker_requires_current_members_and_a_project_luau_file() -> Result<(), String> {
    let fixture = Fixture::new("flicker")?;
    let project = fixture.0.join("project");
    let mut author = Document::create(&project, "entry", "Flicker link")?;
    author.apply_flicker(
        ObjectId::Light(0),
        &Flicker {
            enabled: true,
            ..Flicker::default()
        },
        false,
    )?;
    author.save_all()?;
    let source = project.join("levels/entry.json");
    let valid = read(&source)?;
    let mut opened = Document::open(&project)?;
    let valid_raw = opened.raw().clone();
    let module = opened
        .flicker_script(ObjectId::Light(0))?
        .ok_or("Expected a linked script")?;
    let script = project.join(&module);
    let compiler = read_source(&project, Some("entry"))?;
    assert_eq!(
        compiler.level.script_sources.len(),
        1,
        "project snapshots linked Luau"
    );
    project_snapshot(&project)?;
    reject(read_source(&source, None), &source, "owning project")?;
    let mut import = Document::create(&fixture.0.join("import"), "other", "Import target")?;
    reject(import.import_level(&source), &source, "owning project")?;

    for (pointer, replacement, field) in [
        (
            "/ceiling_lights/0/editor_flicker/members",
            json!(["removed_fixture"]),
            "editor_flicker.members",
        ),
        (
            "/ceiling_lights/0/editor_flicker/script",
            json!("scripts/unlinked.luau"),
            "editor_flicker.script",
        ),
    ] {
        let mut mutated = valid_raw.clone();
        *mutated
            .pointer_mut(pointer)
            .ok_or("Missing flicker metadata")? = replacement;
        write(&source, &encode(&mutated)?)?;
        reject(Document::open(&project), &source, field)?;
        reject(import.import_level(&source), &source, field)?;
        reject(read_source(&source, None), &source, field)?;
        reject(read_source(&project, Some("entry")), &source, field)?;
        reject(project_snapshot(&project), &source, field)?;
    }
    write(&source, &valid)?;

    opened.set_crosshair(false)?;
    opened.open_script(&module)?;
    let script_bytes = read(&script)?;
    fs::remove_file(&script).map_err(|error| error.to_string())?;
    for result in [opened.save(), opened.save_all()] {
        reject(result, &source, "editor_flicker.script")?;
    }
    assert!(
        opened.selected_is_dirty(),
        "refused save retains pending scene edits"
    );
    assert_eq!(
        read(&source)?,
        valid,
        "refused save leaves exact source intact"
    );
    reject(Document::open(&project), &source, &module)?;
    reject(read_source(&project, Some("entry")), &source, &module)?;
    reject(project_snapshot(&project), &source, &module)?;

    write(&script, &script_bytes)?;
    opened.save_all()?;
    let reopened = Document::open(&project)?;
    assert!(
        !reopened.level().crosshair,
        "valid edit saves when script is restored"
    );
    project_snapshot(&project)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn live_bake_tracks_outstanding_batches_and_rejects_stale_locations() -> Result<(), String> {
    use super::super::{
        activity::{Activity, Source},
        events::Progress,
    };
    use crate::engine::{
        level::LevelDef,
        progress::{BakeStep, Batch},
    };
    let level = LevelDef::from_json(include_str!(
        "../../../tests/fixtures/levels/architecture_after.json"
    ))
    .map_err(|error| error.to_string())?;
    let source = Source::new(&level, &"e".repeat(64));
    let mut progress = Progress {
        source: level.id.clone(),
        stage: "Diffuse bounce 1/2".into(),
        variant: "full".into(),
        elapsed_millis: 100,
        work: None,
    };
    assert!(
        Activity::sample(&source, &progress).is_none(),
        "preparation has no submitted rows"
    );
    let first = source.submissions.submit(Batch {
        step: BakeStep::Reflected,
        points: vec![([1.0, 1.0, 1.0], None); 4096],
    });
    let second = source.submissions.submit(Batch {
        step: BakeStep::Reflected,
        points: vec![([9.0, 1.0, 1.0], None), ([8.15, 1.0, 1.0], None)],
    });
    let live = Activity::sample(&source, &progress).ok_or("missing batch")?;
    assert_eq!(
        live.rooms,
        [0, 1],
        "each outstanding submission contributes its own room"
    );
    assert!(
        live.mixed,
        "the shared edge cannot be assigned to just one room"
    );
    assert!(
        live.points.len() <= 128 && live.points.contains(&[9.0, 1.0, 1.0]),
        "small batches survive bounded sampling"
    );
    drop(first);
    assert_eq!(
        Activity::sample(&source, &progress)
            .ok_or("missing second submission")?
            .rooms,
        [1]
    );
    drop(second);
    assert!(
        Activity::sample(&source, &progress).is_none(),
        "retired submissions must not persist"
    );
    let bytes = serde_json::to_vec(&live).map_err(|error| error.to_string())?;
    let mut decoded = Activity::decode(&bytes).ok_or("invalid activity")?;
    assert!(
        decoded.matches(&progress),
        "progress and locations share a tick"
    );
    progress.elapsed_millis = 200;
    assert!(
        !decoded.matches(&progress),
        "a stale record cannot color the next tick"
    );
    decoded.points.push([1.0e10, 0.0, 0.0]);
    assert!(
        Activity::decode(&serde_json::to_vec(&decoded).map_err(|error| error.to_string())?)
            .is_none(),
        "out-of-bounds coordinates must be rejected"
    );
    Ok(())
}
