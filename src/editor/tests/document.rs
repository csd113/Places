//! Three essential regressions protect editor data preservation, independent
//! savepoint/history state and failure safety. They reuse two tiny JSON levels,
//! perform no bake/render/resource discovery, and cost only a few file writes
//! in one temporary folder per test. These behaviors have no engine-level
//! coverage: they belong to the editor's raw document and publication boundary.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::editor::document::{Document, ObjectId, ObjectKind};
use crate::engine::assets::AssetCatalog;

static FIXTURE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Result<Self, String> {
        let sequence = FIXTURE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "places-editor-document-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).map_err(|error| error.to_string())?;
        let levels = path.join("levels");
        fs::create_dir(&levels).map_err(|error| error.to_string())?;
        write_json(
            &path.join("places.project.json"),
            &serde_json::json!({
                "schema":"places-project", "project_format":1_u32, "id":"document", "name":"Document fixture",
                "entry_level":"entry", "levels":[
                    {"id":"entry", "source":"levels/entry.json"},
                    {"id":"second", "source":"levels/second.json"}
                ]
            }),
        )?;
        for id in ["entry", "second"] {
            write_json(&levels.join(format!("{id}.json")), &scene(id))?;
        }
        Ok(Self(path))
    }

    fn source(&self, id: &str) -> PathBuf {
        self.0.join("levels").join(format!("{id}.json"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleanup = fs::remove_dir_all(&self.0);
    }
}

fn write_json(path: &std::path::Path, value: &Value) -> Result<(), String> {
    fs::write(
        path,
        serde_json::to_vec(value).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())
}

fn scene(id: &str) -> Value {
    serde_json::json!({
        "schema":"places-level", "format_version":1_u32, "id":id, "name":"Tiny fixture",
        "spawn":{"x":2.0_f32,"z":3.0_f32,"future_spawn":{"preserve":[1_u32,2_u32,"three"]}},
        "rooms":[{"width":4.0_f32,"depth":4.0_f32,"height":2.7_f32,
            "ceiling":{"kind":"gable","ridge":"x","ridge_rise":1.25_f32},
            "future_room":{"opaque":true}}],
        "props":[
            {"model":"core:chair","x":1.0_f32,"z":1.0_f32,"future_prop":{"nested":[false,{"id":"keep"}]}},
            {"model":"core:chair","x":3.0_f32,"z":1.0_f32}
        ],
        "future_scene":{"arbitrary":[null,true,1.25_f32,"unchanged"]}
    })
}

fn check_release_metadata(folder: &std::path::Path) -> Result<(), String> {
    // Reuse this document fixture to protect author-editable release roundtrip
    // and refusal preservation; no extra project, bake or native process.
    let mut version_document = Document::open(folder)?;
    version_document.update_manifest("package_version", "1.10.0")?;
    assert_eq!(
        Document::open(folder)?
            .manifest()
            .package_version
            .to_string(),
        "1.10.0"
    );
    assert!(
        version_document
            .update_manifest("package_version", "invalid")
            .is_err(),
        "invalid release must refuse"
    );
    assert_eq!(
        Document::open(folder)?
            .manifest()
            .package_version
            .to_string(),
        "1.10.0"
    );
    Ok(())
}

#[test]
fn edits_history_and_reopen_preserve_unknown_data() -> Result<(), String> {
    let fixture = Fixture::new()?;
    check_release_metadata(&fixture.0)?;
    let source_text =
        fs::read_to_string(fixture.source("entry")).map_err(|error| error.to_string())?;
    fs::write(
        fixture.source("entry"),
        source_text.replacen(
            "\"future_scene\":",
            "\"future_small\":1e-06,\"future_scene\":",
            1,
        ),
    )
    .map_err(|error| error.to_string())?;
    let manifest_before =
        fs::read(fixture.0.join("places.project.json")).map_err(|error| error.to_string())?;
    let mut document = Document::open(&fixture.0)?;
    let initial = document.raw().clone();
    let baked = crate::engine::package::hash::sha256_file(&fixture.source("entry"))?;
    assert!(document.matches_bake("entry", &baked));
    assert!(!document.matches_bake("second", &baked));
    let mut moved = document.transform(ObjectId::Prop(0))?;
    moved.position = [1.5_f32, 0.0_f32, 1.25_f32];
    moved.yaw_degrees = 90.0_f32;
    moved.size = [1.25_f32; 3];
    document.set_transform(ObjectId::Prop(0), moved)?;
    assert!(!document.matches_bake("entry", &baked));
    assert!(
        document.is_dirty(),
        "a transform must mark the document dirty"
    );
    assert!(document.undo(), "the transform is undoable");
    assert_eq!(document.raw(), &initial, "undo restores unknown fields too");
    assert!(!document.is_dirty(), "undo reaches the original savepoint");
    assert!(document.redo(), "the transform is redoable");
    let changed = document.raw().clone();
    document.save_all()?;
    assert!(
        !document.matches_bake("entry", &baked),
        "saving invalidates the old bake digest"
    );
    assert!(
        document.matches_bake(
            "entry",
            &crate::engine::package::hash::sha256_file(&fixture.source("entry"))?
        ),
        "a fresh bake can match the new save"
    );
    assert!(
        !document.is_dirty(),
        "save marks the exact current revision clean"
    );
    assert!(document.undo(), "history remains available after saving");
    assert!(
        document.is_dirty(),
        "undo away from a savepoint becomes dirty"
    );
    assert!(document.redo(), "redo can return to the saved revision");
    assert!(
        !document.is_dirty(),
        "redo reaches the saved revision exactly"
    );
    let reopened = Document::open(&fixture.0)?;
    assert_eq!(
        reopened.raw(),
        &changed,
        "reopening preserves exact JSON values"
    );
    for key in ["spawn", "rooms", "future_scene", "future_small"] {
        assert_eq!(
            reopened.raw().get(key),
            initial.get(key),
            "untouched source data must survive saving"
        );
    }
    assert_eq!(
        fs::read(fixture.0.join("places.project.json")).map_err(|error| error.to_string())?,
        manifest_before,
        "editing a level never rewrites project metadata"
    );
    // Deletion must not silently renumber chair_2 to chair_1: gameplay targets
    // refer to the engine's implicit identity, not an editor array index.
    document.delete(ObjectId::Prop(0))?;
    assert_eq!(
        document.level().prop_instance_ids(),
        vec!["chair_2"],
        "surviving implicit identities remain stable"
    );
    assert!(document.undo(), "deletion is one atomic history entry");
    assert_eq!(
        document.raw(),
        &changed,
        "undo also removes ID-pinning changes"
    );
    let wall = document.add(ObjectKind::Wall, [0.0_f32, 0.0_f32, 0.0_f32], None)?;
    let duplicate = document.duplicate(wall)?;
    assert_ne!(
        wall, duplicate,
        "duplicate creates a separate supported object"
    );
    Ok(())
}

#[test]
fn level_switch_retains_independent_history_and_savepoints() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut document = Document::open(&fixture.0)?;
    let mut first = document.transform(ObjectId::Room(0))?;
    first.size = [5.0_f32, 2.7_f32, 4.0_f32];
    document.set_transform(ObjectId::Room(0), first)?;
    let entry_changed = document.raw().clone();
    document.select_level("second")?;
    assert!(
        document.is_dirty(),
        "another level's unsaved edit remains visible"
    );
    assert!(
        !document.selected_is_dirty(),
        "newly selected source has its own savepoint"
    );
    let catalog = AssetCatalog::from_json_str(
        r#"{"format_version":2,"assets":[
        {"id":"core:chair","display_name":"Wide chair","asset_class":"core","asset_type":"prop",
         "source":"file","model":"shared/chair.glb","size":[1.8,0.95,0.75],"solid":false}
    ]}"#,
    )?;
    let prop = document.add_with_catalog(
        ObjectKind::Prop,
        [2.0_f32, 0.0_f32, 2.0_f32],
        Some("core:chair"),
        &catalog,
    )?;
    let added = document.level().props.last().ok_or("New prop is missing")?;
    let size = added.size.ok_or("New prop has no collision dimensions")?;
    assert!(
        size.into_iter()
            .zip([1.8_f32, 0.95_f32, 0.75_f32])
            .all(|(actual, expected)| (actual - expected).abs() <= f32::EPSILON),
        "new instances retain real catalog collision dimensions"
    );
    assert!(
        !added.solid && added.physics.is_none(),
        "catalog solidity is retained without activating physics"
    );
    document.set_model(prop, "core:chair")?;
    let second_changed = document.raw().clone();
    document.save_all()?;
    assert!(
        !document.is_dirty(),
        "save-all saves every visited dirty source"
    );
    assert!(document.undo(), "second level keeps its own undo history");
    assert_eq!(
        document.level().props.len(),
        2,
        "prop insertion and catalog collision data undo together"
    );
    assert!(
        document.selected_is_dirty(),
        "second history leaves its own savepoint"
    );
    document.select_level("entry")?;
    assert_eq!(
        document.raw(),
        &entry_changed,
        "switching restores the first document's edit"
    );
    assert!(
        !document.selected_is_dirty(),
        "first level savepoint is independent"
    );
    assert!(document.undo(), "first level keeps its original history");
    assert!(document.redo(), "first level can reach its saved revision");
    let mut reopened = Document::open(&fixture.0)?;
    assert_eq!(
        reopened.raw(),
        &entry_changed,
        "first saved source is exact"
    );
    reopened.select_level("second")?;
    assert_eq!(
        reopened.raw(),
        &second_changed,
        "save-all published the other level too"
    );
    Ok(())
}

#[test]
fn invalid_edits_and_external_changes_leave_sources_and_history_safe() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut document = Document::open(&fixture.0)?;
    let initial = document.raw().clone();
    let mut invalid = document.transform(ObjectId::Room(0))?;
    invalid.size = [-1.0_f32, 2.7_f32, 4.0_f32];
    assert!(
        document.set_transform(ObjectId::Room(0), invalid).is_err(),
        "invalid geometry is rejected before history mutation"
    );
    assert_eq!(
        document.raw(),
        &initial,
        "failed edits retain the exact document"
    );
    assert!(!document.can_undo(), "failed edits create no history entry");
    let mut changed = document.transform(ObjectId::Prop(0))?;
    changed.position = [1.5_f32, 0.0_f32, 1.5_f32];
    document.set_transform(ObjectId::Prop(0), changed)?;
    let entry_before = fs::read(fixture.source("entry")).map_err(|error| error.to_string())?;
    document.select_level("second")?;
    let external = b"{\"external editor owns this now\":true}";
    fs::write(fixture.source("second"), external).map_err(|error| error.to_string())?;
    assert!(
        document.save_all().is_err(),
        "all documents are preflighted before any source overwrite"
    );
    assert_eq!(
        fs::read(fixture.source("second")).map_err(|error| error.to_string())?,
        external,
        "conflicting external content is never overwritten"
    );
    assert_eq!(
        fs::read(fixture.source("entry")).map_err(|error| error.to_string())?,
        entry_before,
        "save-all conflict leaves earlier sources untouched"
    );
    assert!(document.is_dirty(), "failed save retains unsaved work");
    document.select_level("entry")?;
    assert!(document.undo(), "failed save retains usable undo history");
    assert_eq!(
        document.raw(),
        &initial,
        "undo still restores the complete original document"
    );
    assert!(
        Document::create(&fixture.0, "other", "Other").is_err(),
        "new-project never overwrites an existing folder"
    );
    assert_eq!(
        fs::read(fixture.source("second")).map_err(|error| error.to_string())?,
        external,
        "failed project creation preserves user files"
    );
    let original_text = String::from_utf8(entry_before).map_err(|error| error.to_string())?;
    for unsupported in [
        "184467440737095516161234567890",
        "0.123456789012345678901234567890",
    ] {
        let precise = original_text.replacen(
            "\"future_scene\":",
            &format!("\"future_precision\":{unsupported},\"future_scene\":"),
            1,
        );
        fs::write(fixture.source("entry"), &precise).map_err(|error| error.to_string())?;
        let error = Document::open(&fixture.0)
            .err()
            .ok_or("Lossy source was accepted")?;
        assert!(
            error.contains("numeric precision"),
            "unsupported precision needs a useful error"
        );
        assert_eq!(
            fs::read_to_string(fixture.source("entry"))
                .map_err(|read_error| read_error.to_string())?,
            precise,
            "refusing excessive precision never rewrites source"
        );
    }
    let ambiguous = original_text.replacen(
        "\"future_scene\":",
        "\"future_scene\":false,\"future_scene\":",
        1,
    );
    fs::write(fixture.source("entry"), &ambiguous).map_err(|error| error.to_string())?;
    assert!(
        Document::open(&fixture.0).is_err(),
        "duplicate unknown keys are refused before they could be silently lost"
    );
    assert_eq!(
        fs::read_to_string(fixture.source("entry")).map_err(|error| error.to_string())?,
        ambiguous,
        "refusing an ambiguous source never rewrites it"
    );
    Ok(())
}

// Essential persistence regression: map defaults use document history while the
// project's separate entry policy survives save/reopen and false stays omitted.
// Two existing tiny files, no assets/GPU/bake; only a few local writes.
#[test]
fn crosshair_default_survives_history_and_reopen() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut document = Document::open(&fixture.0)?;
    assert!(document.level().crosshair, "omitted setting defaults on");
    document.set_crosshair(false)?;
    assert!(!document.level().crosshair, "editor disables this map");
    assert!(document.undo(), "map setting participates in undo");
    assert!(document.level().crosshair, "undo restores omission");
    assert!(document.redo(), "map setting participates in redo");
    document.select_level("second")?;
    assert!(
        document.level().crosshair,
        "other map keeps its own default"
    );
    document.save_all()?;
    let mut reopened = Document::open(&fixture.0)?;
    assert!(!reopened.level().crosshair, "saved entry remains disabled");
    reopened.select_level("second")?;
    assert!(reopened.level().crosshair, "other map remains enabled");
    assert!(
        !reopened.manifest().menu_entry_only,
        "existing projects retain all menu rows"
    );
    reopened.set_menu_entry_only(true)?;
    let mut policy = Document::open(&fixture.0)?;
    assert!(
        policy.manifest().menu_entry_only,
        "entry-only policy survives reopening"
    );
    policy.set_menu_entry_only(false)?;
    let restored = Document::open(&fixture.0)?;
    assert!(
        !restored.manifest().menu_entry_only,
        "all-map policy can be restored"
    );
    let raw: Value = serde_json::from_slice(
        &fs::read(fixture.0.join("places.project.json")).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    assert!(
        raw.get("menu_entry_only").is_none(),
        "false policy remains omitted"
    );
    Ok(())
}

// Essential new import-boundary regressions: preserve original bytes and one
// reviewed placement through admission, and refuse ambiguous/dependent/conflict
// inputs before publication. Existing document tests do not exercise import.
// Tiny JSON fixtures and a handful of file writes; no assets, renderer or bake.
#[test]
fn standalone_import_preserves_bytes_and_reviewed_placement() -> Result<(), String> {
    use crate::editor::safety::{SafetyCategory, SafetyFinding, SafetySeverity};
    use crate::engine::spatial::Aabb;

    let fixture = Fixture::new()?;
    let raw = scene("legacy");
    let finding = SafetyFinding {
        check: "reviewed-chair-placement",
        category: SafetyCategory::Collision,
        severity: SafetySeverity::Warning,
        title: "Intentional chair contact".into(),
        risk: "Synthetic placement review".into(),
        position: [1.0_f32, 0.0_f32, 1.0_f32],
        bounds: Aabb {
            min: [0.5_f32, 0.0_f32, 0.5_f32],
            max: [1.5_f32, 1.0_f32, 1.5_f32],
        },
        objects: vec![ObjectId::Prop(0)],
        surfaces: Vec::new(),
        fix: None,
        placement_ignore: None,
    };
    let reviewed = crate::editor::document::intent::ignore_in_raw(&raw, &finding)?;
    let mut bytes = serde_json::to_vec_pretty(&reviewed).map_err(|error| error.to_string())?;
    bytes.extend_from_slice(b"\n\n");
    let incoming = fixture.0.join("incoming.json");
    fs::write(&incoming, &bytes).map_err(|error| error.to_string())?;
    let mut document = Document::open(&fixture.0)?;
    assert_eq!(
        document.import_level(&incoming)?,
        "legacy",
        "existing map ID is retained"
    );
    assert_eq!(
        document.raw(),
        &reviewed,
        "unknown fields and placement intent survive admission"
    );
    document.save_all()?;
    assert_eq!(
        fs::read(fixture.source("legacy")).map_err(|error| error.to_string())?,
        bytes,
        "unmodified imported source retains original formatting and bytes"
    );
    let mut reopened = Document::open(&fixture.0)?;
    reopened.select_level("legacy")?;
    assert_eq!(
        reopened.raw(),
        &reviewed,
        "reopen retains stable instance and intent context"
    );
    assert_eq!(
        fs::read(&incoming).map_err(|error| error.to_string())?,
        bytes,
        "import never edits original source"
    );
    Ok(())
}

#[test]
fn standalone_import_refuses_invalid_dependencies_and_existing_destinations() -> Result<(), String>
{
    let fixture = Fixture::new()?;
    let mut document = Document::open(&fixture.0)?;
    let manifest =
        fs::read(fixture.0.join("places.project.json")).map_err(|error| error.to_string())?;
    let incoming = fixture.0.join("incoming.json");
    for raw in [
        scene("entry"),
        {
            let mut raw = scene("legacy");
            drop(
                raw.as_object_mut()
                    .ok_or("Scene object")?
                    .insert("transitions".into(), serde_json::json!(["missing"])),
            );
            raw
        },
        {
            let mut raw = scene("legacy");
            drop(raw.as_object_mut().ok_or("Scene object")?.insert(
                "scripts".into(),
                serde_json::json!(["scripts/missing.luau"]),
            ));
            raw
        },
    ] {
        write_json(&incoming, &raw)?;
        assert!(
            document.import_level(&incoming).is_err(),
            "conflicts and unresolved dependencies are refused"
        );
    }
    fs::write(&incoming, br#"{"id":"legacy","id":"other"}"#).map_err(|error| error.to_string())?;
    assert!(
        document.import_level(&incoming).is_err(),
        "ambiguous duplicate keys are refused before parsing"
    );
    write_json(&incoming, &scene("legacy"))?;
    fs::write(fixture.source("legacy"), b"unowned existing source")
        .map_err(|error| error.to_string())?;
    assert!(
        document.import_level(&incoming).is_err(),
        "unlisted existing files are never replaced"
    );
    assert_eq!(
        fs::read(fixture.source("legacy")).map_err(|error| error.to_string())?,
        b"unowned existing source",
        "no-replace publication preserves the existing file"
    );
    assert_eq!(
        fs::read(fixture.0.join("places.project.json")).map_err(|error| error.to_string())?,
        manifest,
        "every refusal leaves project membership unchanged"
    );
    assert_eq!(
        document.level_id(),
        "entry",
        "refused import leaves selection intact"
    );
    Ok(())
}

// The entry-only open must still validate the unvisited member before a
// manifest or starter write. This reuses the existing two tiny level fixture.
#[test]
fn add_level_preflights_unvisited_member_and_can_retry_the_same_id() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut document = Document::open(&fixture.0)?;
    assert_eq!(document.level_id(), "entry");
    let manifest_path = fixture.0.join(crate::engine::project::MANIFEST_NAME);
    let before = fs::read(&manifest_path).map_err(|error| error.to_string())?;
    let incoming = fixture.0.join("third-incoming.json");
    write_json(&incoming, &scene("third"))?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        let unreadable = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(fixture.source("second"))
            .map_err(|error| error.to_string())?;
        let refused = document
            .import_level(&incoming)
            .err()
            .ok_or("Unreadable member was admitted")?;
        assert!(refused.contains("levels/second.json"), "{refused}");
        drop(unreadable);
    }
    let backup = fixture.0.join("second-aside.json");
    fs::rename(fixture.source("second"), &backup).map_err(|error| error.to_string())?;
    let add_error = document
        .add_level("third")
        .err()
        .ok_or("Missing member was admitted")?;
    assert!(add_error.contains("levels/second.json"), "{add_error}");
    let import_error = document
        .import_level(&incoming)
        .err()
        .ok_or("Import admitted a missing member")?;
    assert!(
        import_error.contains("levels/second.json"),
        "{import_error}"
    );
    assert_eq!(
        fs::read(&manifest_path).map_err(|error| error.to_string())?,
        before
    );
    assert!(
        !fixture.source("third").exists(),
        "preflight must precede source publication"
    );
    assert_eq!(document.level_id(), "entry");
    fs::rename(backup, fixture.source("second")).map_err(|error| error.to_string())?;
    document.add_level("third")?;
    assert_eq!(document.level_id(), "third");
    assert_eq!(
        Document::open(&fixture.0)?.level_ids().collect::<Vec<_>>(),
        ["entry", "second", "third"]
    );
    Ok(())
}

// A second editor actually publishes a replacement. Stale Add and Import
// both refuse to replace it or publish a source, using only tiny files.
#[test]
fn stale_editor_cannot_replace_another_editors_manifest() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut stale = Document::open(&fixture.0)?;
    let mut competing = Document::open(&fixture.0)?;
    competing.add_level("competing")?;
    let manifest = fixture.0.join(crate::engine::project::MANIFEST_NAME);
    let committed = fs::read(&manifest).map_err(|error| error.to_string())?;
    let incoming = fixture.0.join("incoming.json");
    write_json(&incoming, &scene("imported"))?;
    assert!(
        stale
            .add_level("third")
            .err()
            .is_some_and(|problem| problem.contains("Manifest") || problem.contains("manifest")),
        "stale Add must report a manifest conflict"
    );
    assert!(
        stale
            .import_level(&incoming)
            .err()
            .is_some_and(|problem| problem.contains("Manifest") || problem.contains("manifest")),
        "stale Import must report a manifest conflict"
    );
    assert!(
        !fixture.source("third").exists(),
        "stale Add published a source"
    );
    assert!(
        !fixture.source("imported").exists(),
        "stale Import published a source"
    );
    assert_eq!(
        fs::read(&manifest).map_err(|error| error.to_string())?,
        committed,
        "competing manifest bytes"
    );
    assert_eq!(
        Document::open(&fixture.0)?.level_ids().collect::<Vec<_>>(),
        ["entry", "second", "competing"],
        "competing membership"
    );
    Ok(())
}

// Force the actual Windows replacement to fail. Add and Import must keep
// the unlisted bytes, refuse the same ID on reopen, and allow a fresh attempt
// after the owner has moved the unlisted file aside. The fixture has two rooms.
#[cfg(windows)]
#[test]
fn late_add_and_import_failure_preserve_unlisted_sources_for_manual_retry() -> Result<(), String> {
    check_manual_retry(false)?;
    check_manual_retry(true)
}

#[cfg(windows)]
fn check_manual_retry(import: bool) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt as _;
    let fixture = Fixture::new()?;
    let manifest = fixture.0.join(crate::engine::project::MANIFEST_NAME);
    let incoming = fixture.0.join("incoming.json");
    write_json(&incoming, &scene("third"))?;
    let publish = |document: &mut Document| {
        if import {
            document.import_level(&incoming).map(drop)
        } else {
            document.add_level("third")
        }
    };
    let before = fs::read(&manifest).map_err(|error| error.to_string())?;
    let mut editor = Document::open(&fixture.0)?;
    let blocker = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&manifest)
        .map_err(|error| error.to_string())?;
    let failed = publish(&mut editor)
        .err()
        .ok_or("Held manifest was replaced")?;
    assert!(failed.contains("unlisted source"), "{failed}");
    drop(blocker);
    drop(editor);
    assert_eq!(
        fs::read(&manifest).map_err(|error| error.to_string())?,
        before,
        "failed publication changed membership"
    );
    let source = fixture.source("third");
    let original = fs::read(&source).map_err(|error| error.to_string())?;
    let mut reopened = Document::open(&fixture.0)?;
    let refused = publish(&mut reopened)
        .err()
        .ok_or("Retry claimed an occupied source")?;
    assert!(refused.contains("already exists"), "{refused}");
    assert_eq!(
        fs::read(&source).map_err(|error| error.to_string())?,
        original,
        "retry altered unlisted bytes"
    );

    let saved = fixture.0.join("preserved-third.json");
    fs::rename(&source, &saved).map_err(|error| error.to_string())?;
    publish(&mut reopened)?;
    assert_eq!(
        reopened.level_id(),
        "third",
        "fresh retry did not select the committed member"
    );
    assert_eq!(
        fs::read(saved).map_err(|error| error.to_string())?,
        original,
        "fresh retry removed recovery data"
    );
    if import {
        assert_eq!(
            fs::read(source).map_err(|error| error.to_string())?,
            fs::read(incoming).map_err(|error| error.to_string())?,
            "Import changed source bytes"
        );
    }
    Ok(())
}

// Unique regression: new acoustic records survive the real document history and save path.
#[test]
fn acoustic_authoring_save_undo_and_reopen_preserve_exact_coefficients() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut document = Document::open(&fixture.0)?;
    let expected = document.raw().clone();
    let mut candidate = expected.clone();
    drop(candidate.as_object_mut().ok_or("level object")?.insert("acoustic_materials".into(),serde_json::json!([{"material":"core:carpet_beige_01","absorption":[0.2_f32,0.6_f32,0.9_f32],"transmission":0.12_f32}])));
    drop(
        candidate
            .pointer_mut("/rooms/0")
            .and_then(Value::as_object_mut)
            .ok_or("room object")?
            .insert(
                "acoustics".into(),
                serde_json::json!({"wet":0.12_f32,"decay_scale":0.8_f32}),
            ),
    );
    document.apply_authoring_edit(&expected, candidate.clone())?;
    document.save_all()?;
    assert!(
        document.undo(),
        "acoustic change must be one reversible edit"
    );
    assert_eq!(document.raw(), &expected);
    assert!(document.redo(), "redo must preserve acoustic coefficients");
    let reopened = Document::open(&fixture.0)?;
    assert_eq!(reopened.raw(), &candidate);
    assert_eq!(reopened.level().acoustic_materials.len(), 1);
    Ok(())
}

// Essential authoring contract: one trigger/option edit, no assets or bake.
// Guards the new checkpoint action and level switch through ordinary history and disk.
#[test]
fn checkpoint_authoring_retains_level_policy_and_action_through_history_and_reopen()
-> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut doc = Document::open(&fixture.0)?;
    doc.set_saving(true)?;
    let id = doc.add_checkpoint([2.0, 0.0, 2.0])?;
    doc.set_checkpoint_name(id, "Reception")?;
    assert_eq!(
        doc.checkpoint_name(id),
        Some("Reception"),
        "checkpoint action carries its readable name"
    );
    assert!(doc.undo(), "name edit participates in ordinary undo");
    assert!(doc.redo(), "name edit participates in ordinary redo");
    doc.save()?;
    let reopened = Document::open(&fixture.0)?;
    assert!(
        reopened.level().saving,
        "per-level option survives source persistence"
    );
    assert_eq!(
        reopened.checkpoint_name(id),
        Some("Reception"),
        "checkpoint source survives reopen"
    );
    Ok(())
}

// One tiny document, two preset additions and one reopen protect the unique
// editor boundary: choosing the art must install live collision/actions, while
// a model reassignment cannot erase an authored mechanism. No render or bake.
#[test]
fn exit_door_presets_are_live_atomic_and_survive_save_reopen() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let mut document = Document::open(&fixture.0)?;
    let catalog = AssetCatalog::load_default();
    for variant in ["single", "double"] {
        let model = format!("core:hollow_metal_exit_door_{variant}");
        let id =
            document.add_with_catalog(ObjectKind::Prop, [1.0, 0.0, 1.0], Some(&model), &catalog)?;
        let ObjectId::Prop(index) = id else {
            return Err("not prop".into());
        };
        let prop = document.level().props.get(index).ok_or("prop")?;
        assert!(
            !prop.solid && prop.animated_door.is_some(),
            "selection installs real mechanism, not broad static box"
        );
        let before = document.raw().clone();
        assert!(
            document
                .set_gameplay_asset(id, "core:chair", &catalog)
                .is_err(),
            "active door replacement is explicit, not silent data loss"
        );
        assert_eq!(document.raw(), &before, "failure atomic");
        assert!(document.undo(), "one undo removes whole preset");
        assert!(document.redo(), "one redo restores whole preset");
    }
    let expected = document.raw().clone();
    document.save_all()?;
    let reopened = Document::open(&fixture.0)?;
    assert_eq!(
        reopened.raw(),
        &expected,
        "named nodes/bindings retained exactly"
    );
    Ok(())
}

#[test]
fn explicit_physics_placement_round_trips_independent_lock_and_pickup() -> Result<(), String> {
    use crate::editor::document::physics_placement::{Options, defaults};
    use crate::engine::physics::BodyMotion;

    let fixture = Fixture::new()?;
    let catalog = AssetCatalog::load_default();
    // This ordinary model has no fitted profile. Locked placement must create a
    // real fixed shape, not a fixed record skipped by both runtime builders.
    let model = "core:chair";
    let initial = defaults(&catalog, model)?;
    assert_eq!(
        initial,
        Options {
            locked: false,
            allow_pickup: true,
            npc_only_movement: false,
        }
    );
    let mut doc = Document::open(&fixture.0)?;
    let existing = doc.level().props.len();
    for locked in [false, true] {
        for allow_pickup in [false, true] {
            let _placed = doc.add_physics_prop(
                [2.0, 0.0, 2.0],
                model,
                &catalog,
                Options {
                    locked,
                    allow_pickup,
                    npc_only_movement: false,
                },
            )?;
        }
    }
    assert!(doc.undo());
    assert_eq!(doc.level().props.len(), existing.saturating_add(3));
    assert!(doc.redo());
    let restricted = "janitor:janitor_cart";
    let blocked = defaults(&catalog, restricted)?;
    assert!(!blocked.locked && !blocked.allow_pickup);
    assert!(
        doc.add_physics_prop([2.0, 0.0, 2.0], restricted, &catalog, initial)
            .is_err()
    );
    assert!(defaults(&catalog, "janitor:utility_sink").is_err());
    let plain_id =
        doc.add_with_catalog(ObjectKind::Prop, [2.0, 0.0, 2.0], Some(model), &catalog)?;
    let ObjectId::Prop(plain) = plain_id else {
        return Err("Expected an ordinary prop".into());
    };
    doc.save()?;

    let reopened = Document::open(&fixture.0)?;
    let static_prop = reopened
        .level()
        .props
        .get(plain)
        .ok_or("Missing static prop")?;
    assert!(static_prop.physics.is_none());
    let placed = reopened
        .level()
        .props
        .get(existing..plain)
        .ok_or("Missing new placements")?;
    assert_eq!(placed.len(), 4);
    for (slot, prop) in placed.iter().enumerate() {
        let locked = slot >= 2;
        let pickup = slot % 2 == 1;
        let profile = prop
            .physics
            .as_ref()
            .ok_or("Physics disabled on new prop")?;
        assert_eq!(profile.motion == BodyMotion::Fixed, locked);
        assert_eq!(profile.pickup, pickup && !locked);
        assert_eq!(prop.has_fixed_physics_shape(), locked);
        if locked {
            assert!(prop.solid);
            let saved = reopened
                .raw()
                .get("props")
                .and_then(|props| props.get(existing.saturating_add(slot)))
                .and_then(|record| record.get("editor_locked_pickup"))
                .and_then(Value::as_bool);
            assert_eq!(saved, Some(pickup));
        } else {
            assert!(prop.is_physics_movable());
        }
    }
    Ok(())
}

// The standalone Open path has no existing project. Protect the known header
// upgrade, byte-for-byte current imports and refusal before publication. The
// tracked Test Room differs from its 0.11.0 source only in these header fields.
#[test]
fn open_standalone_json_wraps_only_supported_sources() -> Result<(), String> {
    let fixture = Fixture::new()?;
    let fs_error = |error: std::io::Error| error.to_string();
    let current = include_bytes!("../../../tests/fixtures/levels/test_room.json");
    let mut raw: Value = serde_json::from_slice(current).map_err(|error| error.to_string())?;
    let source = fixture.0.join("external.json");
    fs::write(&source, current).map_err(fs_error)?;
    let current_target = fixture.0.join("current");
    let (_, current_upgraded) = Document::open_json_copy(&source, &current_target)?;
    assert!(!current_upgraded);
    assert_eq!(
        fs::read(current_target.join("levels/test_room.json")).map_err(fs_error)?,
        current
    );

    let header = raw.as_object_mut().ok_or("Expected a level object")?;
    drop(header.remove("schema"));
    drop(header.insert("format_version".into(), 3_u32.into()));
    write_json(&source, &raw)?;
    let original = fs::read(&source).map_err(fs_error)?;
    let converted = fixture.0.join("converted");
    let (opened, upgraded) = Document::open_json_copy(&source, &converted)?;
    assert!(upgraded);
    let expected = serde_json::from_slice::<Value>(current).map_err(|error| error.to_string())?;
    assert_eq!(opened.raw(), &expected);
    assert_eq!(fs::read(&source).map_err(fs_error)?, original);
    assert!(Document::open_json_copy(&source, &converted).is_err());
    assert_eq!(Document::open(&converted)?.raw(), &expected);

    let refused = fixture.0.join("refused");
    for bytes in [
        br#"{"format_version":2,"id":"too_old"}"#.as_slice(),
        br#"{"schema":"alien","format_version":3,"id":"unknown"}"#,
        br#"{"format_version":3,"id":"no_spawn","name":"Broken"}"#,
        br#"{"format_version":3,"format_version":3}"#,
    ] {
        fs::write(&source, bytes).map_err(fs_error)?;
        assert!(Document::open_json_copy(&source, &refused).is_err());
        assert!(!refused.exists());
        assert_eq!(fs::read(&source).map_err(fs_error)?, bytes);
    }
    Ok(())
}
