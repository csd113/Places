//! Editor-created starter scenes exercise the shared gates, then small negative
//! input mutations check for drift. No assets, GPU, build outputs or bake needed.

use crate::editor::document::{Document, ObjectId, flicker::Flicker};
use crate::engine::{package::project::snapshot, project::ProjectFolder};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

use super::super::project::read_source;

use super::Fixture;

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

// The sequence and binding name different arrivals, so skipping either traversal
// would let one of the edits through. No compiled payload needs to be prepared.
#[test]
fn linked_exits_resolve_after_all_members_even_without_retaining_levels() -> Result<(), String> {
    use super::super::{BuildRequest, distribution, verify_project};

    let fixture = Fixture::new()?;
    let project = fixture.0.join("project");
    let mut author = Document::create(&project, "entry", "Linked exits")?;
    let mut entry = author.raw().clone();
    author.add_level("Second")?;
    let fields = entry.as_object_mut().ok_or("Missing entry object")?;
    drop(fields.insert("transitions".into(), json!(["second"])));
    drop(fields.insert("logic_nodes".into(), json!([{
        "id":"powered","kind":"latch","bindings":[{"on":"object_state","key":"on",
        "actions":[{"action":"change_level","level":{"id":"second","marker":"gate","flags":["powered"]}}]}]
    }])));
    drop(fields.insert("sequences".into(), json!([{"id":"travel","steps":[
        {"step":"action","action":{"action":"change_level","level":{"id":"second","marker":"dock"}}},
        {"step":"action","action":{"action":"change_level","level":"second"}}
    ]}])));
    let source = project.join("levels/entry.json");
    write(&source, &encode(&entry)?)?;
    drop(read_source(&source, None)?);
    let destination = project.join("levels/second.json");
    let mut second = author.raw().clone();
    let targets = second.as_object_mut().ok_or("Missing second object")?;
    let gate = json!({"id":"gate","x":1_u32,"z":1_u32});
    let dock = json!({"id":"dock","x":2_u32,"z":2_u32});
    drop(targets.insert("arrivals".into(), json!([gate, dock])));
    drop(targets.insert(
        "logic_nodes".into(),
        json!([{"id":"powered","kind":"latch"}]),
    ));

    let request = BuildRequest {
        source: project.clone(),
        project_level: None,
        out: super::project_archive::project_for_publication(&fixture.0)?,
        asset_root: crate::engine::paths::assets()?.into(),
        variants: vec![crate::engine::quality::LightmapQuality::Off],
        workers: 1,
        force: false,
        compact: false,
        capture_probes: false,
    };
    let previous = read(&request.out)?;
    let mut manifest = crate::engine::package::project::inspect(&request.out)?
        .ok_or("Missing previous project")?
        .project;
    for _ in 0..2_usize {
        write(
            &project.join(crate::engine::project::MANIFEST_NAME),
            &serde_json::to_vec(&manifest).map_err(|error| error.to_string())?,
        )?;
        write(&destination, &encode(&second)?)?;
        project_snapshot(&project)?;
        for (pointer, edit, missing) in [
            ("/arrivals/0/id", json!("renamed"), "gate"),
            ("/arrivals", json!([gate]), "dock"),
            ("/logic_nodes", json!([]), "powered"),
            ("/logic_nodes/0/kind", json!("any"), "powered"),
        ] {
            let mut changed = second.clone();
            *changed
                .pointer_mut(pointer)
                .ok_or("Missing destination field")? = edit;
            let mut bytes = encode(&changed)?;
            if missing == "dock" {
                // Cross the 4 MiB retention limit with whitespace, not a large scene.
                bytes.resize(4 * 1024 * 1024 + 1, b' ');
            }
            write(&destination, &bytes)?;
            drop(read_source(&project, Some("second"))?);
            let reject_link = |error: Option<String>| -> Result<(), String> {
                let message = error.ok_or_else(|| format!("Accepted broken link to {missing}"))?;
                for name in ["entry", "second", missing] {
                    assert!(message.contains(name), "missing {name} in {message}");
                }
                Ok(())
            };
            reject_link(project_snapshot(&project).err())?;
            reject_link(distribution::export(&request).err())?;
            reject_link(verify_project(&project, &request.out, &request.asset_root).err())?;
            assert_eq!(
                read(&request.out)?,
                previous,
                "failed export replaced a package"
            );
        }
        manifest.levels.reverse();
    }
    Ok(())
}

#[test]
fn shared_level_source_checks_preserve_unknown_data_and_reject_invalid_input() -> Result<(), String>
{
    let fixture = Fixture::new()?;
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
    let fixture = Fixture::new()?;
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
