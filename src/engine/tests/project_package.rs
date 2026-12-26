//! Essential archive regressions: selected-level isolation, exact editable recovery,
//! and refusal/cancellation without publication. Two tiny JSON levels and one shared
//! placeholder prepared record protect these boundaries without baking or decoding a
//! world. Cost: a few KiB of ZIP/JSON and short-lived files; no GPU/assets required.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::engine::package::{
    archive::{self, PendingEntry},
    hash, project, world,
};
use crate::engine::project::{ProjectManifest, ProjectPath};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Fixture {
    root: PathBuf,
    index: project::ProjectPackage,
    blobs: BTreeMap<String, Vec<u8>>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleanup = fs::remove_dir_all(&self.root);
    }
}

fn blob(blobs: &mut BTreeMap<String, Vec<u8>>, bytes: Vec<u8>) -> String {
    let name = hash::blob_name(&bytes, ".record");
    let _old = blobs.insert(name.clone(), bytes);
    name
}

fn fixture() -> Result<Fixture, String> {
    fixture_with_menu_policy(false)
}

fn fixture_with_menu_policy(entry_only: bool) -> Result<Fixture, String> {
    let root = std::env::temp_dir().join(format!(
        "places-project-package-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).map_err(|e| e.to_string())?;
    let mut manifest = serde_json::json!({"schema":"places-project","project_format":1_u32,"id":"roundtrip","name":"Round trip","entry_level":"second","levels":[{"id":"entry","source":"levels/entry.json","display_name":"Friendly inactive map"},{"id":"second","source":"levels/second.json"}]});
    if entry_only {
        drop(
            manifest
                .as_object_mut()
                .ok_or("Invalid manifest fixture")?
                .insert("menu_entry_only".into(), true.into()),
        );
    }
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    let authored = ProjectManifest::from_json(&manifest_bytes)?;
    let mut blobs = BTreeMap::new();
    let mut index = project::ProjectPackage {
        schema: "places-project-package".into(),
        package_format: project::PROJECT_FORMAT_VERSION,
        places_version: crate::engine::package::release::PLACES_VERSION.into(),
        project: authored,
        levels: Vec::new(),
        sources: BTreeMap::new(),
    };
    let manifest_blob = blob(&mut blobs, manifest_bytes);
    let _old = index.sources.insert(
        ProjectPath::new("places.project.json".into())?,
        manifest_blob,
    );
    let prepared = b"placeholder; discovery must not decode geometry".to_vec();
    let shared_blob = blob(&mut blobs, prepared.clone());
    for id in ["entry", "second"] {
        let mut source = serde_json::json!({"schema":"places-level","format_version":1_u32,"id":id,"name":id,"spawn":{"x":1_u32,"z":1_u32},"rooms":[{"width":2_u32,"depth":2_u32,"height":2.5_f32,"editor_instance_id":"stable_room"}],"editor_placement_intent":{"version":1_u32,"ignores":[]},"future_setting":{"preserved":true}});
        if entry_only {
            drop(
                source
                    .as_object_mut()
                    .ok_or("Invalid source fixture")?
                    .insert(
                        "transitions".into(),
                        serde_json::json!([if id == "entry" { "second" } else { "entry" }]),
                    ),
            );
        }
        let source_bytes = serde_json::to_vec_pretty(&source).map_err(|e| e.to_string())?;
        let semantics = hash::blob_name(&source_bytes, ".record");
        let _old_source = index.sources.insert(
            ProjectPath::new(format!("levels/{id}.json"))?,
            blob(&mut blobs, source_bytes.clone()),
        );
        let capabilities: Vec<&str> = if entry_only {
            vec!["project-transitions-v1"]
        } else {
            Vec::new()
        };
        let mut entries = vec![
            serde_json::json!({"name":"semantics.json","role":"semantics","bytes":source_bytes.len(),"sha256":hash::sha256_hex(&source_bytes)}),
        ];
        let mut records = BTreeMap::from([("semantics.json".into(), semantics)]);
        let mut world = BTreeMap::new();
        for role in ["mesh", "props", "collision", "navigation"] {
            let name = hash::blob_name(&prepared, &format!(".{role}"));
            entries.push(serde_json::json!({"name":name,"role":role,"bytes":prepared.len(),"sha256":hash::sha256_hex(&prepared)}));
            drop(records.insert(name.clone(), shared_blob.clone()));
            drop(world.insert(role, name));
        }
        let inner = serde_json::json!({
            "schema":"places-map","package_format":crate::engine::package::FORMAT_VERSION,
            "package_id":index.project.id,"package_version":index.project.package_version,
            "places_version":index.places_version,"id":id,"name":id,"required_capabilities":capabilities,
            "entries":entries, "world":world
        });
        let inner_blob = blob(
            &mut blobs,
            serde_json::to_vec(&inner).map_err(|e| e.to_string())?,
        );
        drop(records.insert("manifest.json".into(), inner_blob));
        index.levels.push(project::ProjectMap {
            id: id.into(),
            records,
        });
    }
    Ok(Fixture { root, index, blobs })
}

impl Fixture {
    fn write(&self) -> Result<PathBuf, String> {
        let path = self.root.join("campaign.placesmap");
        let mut index = self.index.clone();
        let mut blobs = self.blobs.clone();
        let manifest_path = ProjectPath::new("places.project.json".into())?;
        let previous = index
            .sources
            .get(&manifest_path)
            .ok_or("Missing source manifest")?;
        if ProjectManifest::from_json(blobs.get(previous).ok_or("Missing manifest bytes")?)?
            != index.project
        {
            let current_manifest =
                serde_json::to_vec_pretty(&index.project).map_err(|e| e.to_string())?;
            let old_manifest = index
                .sources
                .insert(manifest_path, blob(&mut blobs, current_manifest));
            if let Some(old) = old_manifest {
                drop(blobs.remove(&old));
            }
        }
        let mut entries: Vec<_> = blobs
            .iter()
            .map(|(name, bytes)| PendingEntry {
                name: name.clone(),
                bytes: bytes.clone(),
            })
            .collect();
        entries.push(PendingEntry {
            name: project::INDEX.into(),
            bytes: serde_json::to_vec(&index).map_err(|e| e.to_string())?,
        });
        archive::write_archive(&path, entries)?;
        Ok(path)
    }
}

#[test]
fn editable_linked_exits_are_checked_even_with_valid_compiled_members() -> Result<(), String> {
    let mut fixture = fixture_with_menu_policy(true)?;
    project::validate(&fixture.write()?, &|| Ok(()))?;
    let source = fixture
        .index
        .sources
        .get_mut(&ProjectPath::new("levels/entry.json".into())?)
        .ok_or("Missing editable member")?;
    let mut editable: serde_json::Value =
        serde_json::from_slice(fixture.blobs.get(source).ok_or("Missing source bytes")?)
            .map_err(|error| error.to_string())?;
    drop(editable.as_object_mut().ok_or("Invalid member")?.insert(
        "sequences".into(), serde_json::json!([{"id":"return","steps":[
            {"step":"action","action":{"action":"change_level","level":{"id":"second","marker":"dock"}}}
        ]}])
    ));
    *source = blob(
        &mut fixture.blobs,
        serde_json::to_vec(&editable).map_err(|error| error.to_string())?,
    );
    let error = project::validate(&fixture.write()?, &|| Ok(()))
        .err()
        .ok_or("Broken editable exit was admitted")?;
    assert!(
        error.contains("entry") && error.contains("second") && error.contains("dock"),
        "{error}"
    );
    Ok(())
}

fn check_default_menu(fixture: &Fixture) -> Result<(), String> {
    use crate::engine::loader::LevelManager;
    let manager = LevelManager::with_paths(
        fixture.root.clone(),
        fixture.root.join("installed"),
        fixture.root.join("import"),
    );
    assert_eq!(
        manager.entries(),
        manager.menu_entries(),
        "existing projects retain every menu row by default"
    );
    assert_eq!(
        manager
            .entries()
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Round trip", "Round trip / Friendly inactive map"],
        "entry title and inactive display-name behavior remain unchanged"
    );
    assert!(
        serde_json::to_value(&fixture.index.project)
            .map_err(|error| error.to_string())?
            .get("menu_entry_only")
            .is_none(),
        "the default false policy does not rewrite existing manifests"
    );

    Ok(())
}

// Exercise the same disk layout as LAN joins and the real Explore refresh.
// An existing tiny project fixture supplies two members and no prepared GPU data.
#[test]
fn explore_loads_retained_but_not_session_packages() -> Result<(), String> {
    use crate::engine::loader::LevelManager;
    use std::io::Write as _;

    let fixture = fixture_with_menu_policy(true)?;
    let package = fixture.write()?;
    let bytes = fs::read(&package).map_err(|error| error.to_string())?;
    let name = format!("{}.placesmap", hash::sha256_hex(&bytes));
    let levels = fixture.root.join("levels");
    let bundled = fixture.root.join("bundled");
    fs::create_dir(&levels).map_err(|error| error.to_string())?;
    fs::create_dir(&bundled).map_err(|error| error.to_string())?;
    let storage = archive::InstallLocation::capture(&levels, &bundled)?.open()?;
    let fresh =
        || LevelManager::with_paths(bundled.clone(), levels.clone(), fixture.root.join("import"));
    let mut manager = fresh();

    let mut session = storage.stage_session(&name, "visiting")?;
    session
        .file()
        .write_all(&bytes)
        .map_err(|error| error.to_string())?;
    session.verify(world::validate_import_file)?;
    let visiting = session
        .publish(|| Ok(()))?
        .temporary
        .ok_or("Missing session owner")?;
    manager.refresh();
    assert!(
        manager.menu_entries().is_empty(),
        "session downloads are invisible even with a live lease"
    );

    let mut retained = storage.stage(archive::RETAINED_DOWNLOADS, &name, "keeping")?;
    retained
        .file()
        .write_all(&bytes)
        .map_err(|error| error.to_string())?;
    retained.verify(world::validate_import_file)?;
    let kept = retained.publish(|| Ok(()))?;
    manager.refresh();
    assert_eq!(manager.menu_entries().len(), 1);
    let menu = manager
        .get_menu_entry(0)
        .ok_or("Retained map missing in Explore")?;
    assert_eq!(menu.path, kept.path);
    assert_eq!(manager.load_level(menu)?.level.id, "second");
    assert_eq!(
        fresh().menu_entries(),
        manager.menu_entries(),
        "restart shows the same retained entry"
    );

    let original = kept.path.with_extension("original");
    fs::rename(&kept.path, &original).map_err(|error| error.to_string())?;
    let _replacement = fs::copy(&package, &kept.path).map_err(|error| error.to_string())?;
    assert!(
        world::PackageRevision::inspect_entry(menu).is_err(),
        "a catalog selection must refuse a new file before reading its world"
    );
    assert!(
        manager.load_level(menu).is_err(),
        "even a valid byte-identical file replacement needs a fresh Explore selection"
    );
    fs::remove_file(&kept.path).map_err(|error| error.to_string())?;
    fs::rename(original, &kept.path).map_err(|error| error.to_string())?;

    let ordinary = levels.join("ordinary.placesmap");
    let _copied = fs::copy(&package, ordinary).map_err(|error| error.to_string())?;
    manager.refresh();
    assert_eq!(manager.menu_entries().len(), 1);
    let direct = manager
        .get_menu_entry(0)
        .ok_or("Ordinary map hidden by retained copy")?;
    assert_ne!(
        direct.path, kept.path,
        "the ordinary installation wins a collision"
    );
    drop(visiting);
    assert!(
        kept.path.is_file(),
        "session cleanup cannot remove the retained archive"
    );
    Ok(())
}

#[test]
fn entry_only_menu_retains_internal_routes_diagnostics_and_import_conflicts() -> Result<(), String>
{
    // Reuse two tiny discovery-only worlds to protect menu-index separation,
    // reciprocal internal membership and conflict ownership. A few KiB of ZIP
    // records are read; no asset, geometry decode, renderer or bake is involved.
    use crate::engine::loader::LevelManager;

    let ordinary = fixture()?;
    let _ordinary_package = ordinary.write()?;
    check_default_menu(&ordinary)?;

    let collection = fixture_with_menu_policy(true)?;
    let package = collection.write()?;
    project::validate(&package, &|| Ok(()))?;
    let mut manager = LevelManager::with_paths(
        collection.root.clone(),
        collection.root.join("installed"),
        collection.root.join("import"),
    );
    assert_eq!(
        manager.entries().len(),
        2,
        "all members remain discoverable"
    );
    assert_eq!(
        manager.menu_entries().len(),
        1,
        "Explore has one project row"
    );
    assert_eq!(
        manager.get_menu_entry(0).map(|entry| entry.id.as_str()),
        Some("second"),
        "visible index zero selects the declared entry, not the first source"
    );
    assert!(
        manager.get_menu_entry(1).is_none(),
        "hidden members have no menu index"
    );
    for (source, destination) in [("entry", "second"), ("second", "entry")] {
        let opened = world::open_level(&package, source)?;
        assert_eq!(
            opened.level.id, source,
            "direct diagnostics can open hidden members"
        );
        assert_eq!(opened.level.transitions, vec![destination.to_string()]);
        assert!(
            manager
                .entries()
                .iter()
                .any(|entry| entry.path == package && entry.id == destination),
            "both transition directions resolve within their own package"
        );
    }

    // An ordinary incoming map conflicts only with the hidden member's ID.
    let incoming = ordinary.root.join("hidden-member.placesmap");
    let records = &ordinary
        .index
        .levels
        .first()
        .ok_or("Missing incoming map")?
        .records;
    let pending = records
        .iter()
        .map(|(name, record)| {
            Ok(PendingEntry {
                name: name.clone(),
                bytes: ordinary
                    .blobs
                    .get(record)
                    .ok_or("Missing incoming record")?
                    .clone(),
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    archive::write_archive(&incoming, pending)?;
    let error = manager
        .import_file(&incoming)
        .err()
        .ok_or("Hidden member conflict was accepted")?;
    assert!(
        error.contains("Map id 'entry'"),
        "hidden membership owns its ID: {error}"
    );
    assert!(
        !collection
            .root
            .join("installed/hidden-member.placesmap")
            .exists(),
        "conflict refusal publishes no incoming package"
    );
    check_ambiguous_package_paths(&collection.root, &package, &incoming)?;
    Ok(())
}

fn check_ambiguous_package_paths(
    root: &std::path::Path,
    package: &std::path::Path,
    incoming: &std::path::Path,
) -> Result<(), String> {
    use crate::engine::loader::LevelManager;
    // Direct drops must exclude both complete paths, including a bundle's
    // otherwise unique hidden member; partial discovery could mix releases.
    let installed = root.join("installed");
    let _bundle_bytes =
        fs::copy(package, installed.join("bundle.placesmap")).map_err(|error| error.to_string())?;
    let _member_bytes = fs::copy(incoming, installed.join("single.placesmap"))
        .map_err(|error| error.to_string())?;
    let ambiguous =
        LevelManager::with_paths(root.join("no-bundled"), installed, root.join("import"));
    assert!(
        ambiguous.entries().is_empty(),
        "a conflicting package cannot leave unique hidden members playable"
    );
    let bundled = LevelManager::with_paths(
        root.to_path_buf(),
        root.join("installed"),
        root.join("import"),
    );
    assert!(
        bundled
            .entries()
            .iter()
            .all(|entry| entry.source_type == crate::engine::loader::LevelSourceType::Bundled),
        "bundled ownership excludes complete conflicting community packages"
    );
    Ok(())
}

#[test]
fn project_recovers_exact_sources_and_refuses_existing_destination() -> Result<(), String> {
    let fixture = fixture()?;
    let package = fixture.write()?;
    project::validate(&package, &|| Ok(()))?;
    assert_eq!(
        world::open(&package)?.level.id,
        "second",
        "entry selection follows the explicit manifest rather than declaration order"
    );
    // The exact session member uses its project title, with the ordinary
    // semantic name for a member that has no authored display override.
    let (revision, _) = world::PackageRevision::inspect(&package, "second")?;
    let opened = revision.open_related_level(&package, "entry")?;
    assert_eq!(
        opened.project_map_name.as_deref(),
        Some("Friendly inactive map")
    );
    assert_eq!(
        revision.related_title(&package, "entry")?,
        "Friendly inactive map"
    );
    assert_eq!(revision.related_title(&package, "second")?, "second");
    let restored = fixture.root.join("restored");
    project::recover(&package, &restored, &|| Ok(()))?;
    for (path, record) in &fixture.index.sources {
        assert_eq!(
            fs::read(restored.join(path.as_str())).map_err(|e| e.to_string())?,
            *fixture
                .blobs
                .get(record)
                .ok_or("Missing source fixture blob")?,
            "raw source and all editor/unknown data survive byte-exact recovery"
        );
    }
    assert!(
        project::recover(&package, &restored, &|| Ok(())).is_err(),
        "repeated recovery must refuse an existing project"
    );
    Ok(())
}

#[test]
fn selected_level_does_not_read_other_level_payloads_but_import_checks_them() -> Result<(), String>
{
    let mut fixture = fixture()?;
    let corrupt = fixture
        .index
        .levels
        .first()
        .and_then(|level| level.records.get("semantics.json"))
        .ok_or("Missing semantics")?
        .clone();
    fixture
        .blobs
        .get_mut(&corrupt)
        .ok_or("Missing corrupt fixture record")?
        .fill(b'X');
    let package = fixture.write()?;
    assert_eq!(
        project::inspect(&package)?
            .ok_or("Missing project index")?
            .project
            .level(Some("entry"))?
            .display_name,
        "Friendly inactive map",
        "menu metadata must survive corrupt inactive semantics"
    );
    assert_eq!(
        world::open_level(&package, "second")?.level.id,
        "second",
        "selected load must not decompress another level"
    );
    assert_eq!(
        world::inspect_level(&package, "entry")?.id,
        "entry",
        "cache identity reads only a manifest, even when selected semantic bytes are corrupt"
    );
    assert!(
        world::open_level(&package, "entry").is_err(),
        "loading the damaged level verifies its own record hash"
    );
    assert!(
        project::validate(&package, &|| Ok(())).is_err(),
        "full import validation rejects corrupt inactive records"
    );
    let restored = fixture.root.join("restored");
    assert!(
        project::recover(&package, &restored, &|| Ok(())).is_err() && !restored.exists(),
        "failed recovery publishes no folder"
    );
    Ok(())
}

// Essential recovery race regression: replacing the caller's input after the
// bounded copy must not switch the validated source snapshot. Reuses the tiny
// discovery fixture; no prepared-world decoding, assets or baking.
#[test]
fn recovery_validates_and_publishes_one_owned_archive_snapshot() -> Result<(), String> {
    let fixture = fixture()?;
    let package = fixture.write()?;
    let size = fs::metadata(&package).map_err(|e| e.to_string())?.len();
    let target = fixture.root.join("snapshot");
    let replaced = std::cell::Cell::new(false);
    project::recover(&package, &target, &|| {
        if !replaced.get()
            && fs::metadata(fixture.root.join("snapshot.partial/.recovery-package"))
                .is_ok_and(|metadata| metadata.len() == size)
        {
            let replacement = fixture.root.join("replacement");
            fs::write(&replacement, b"caller replaced this path").map_err(|e| e.to_string())?;
            fs::rename(replacement, &package).map_err(|e| e.to_string())?;
            replaced.set(true);
        }
        Ok(())
    })?;
    assert!(
        replaced.get(),
        "fixture must replace the caller's source during recovery"
    );
    assert!(target.join("places.project.json").is_file());
    assert!(
        !target.join(".recovery-package").exists(),
        "owned transport staging is not part of the recovered project"
    );
    Ok(())
}

// Special-file admission must finish without opening a blocking FIFO. One tiny
// owned filesystem entry; no child process, payload allocation or map bake.
#[cfg(unix)]
#[test]
fn package_paths_refuse_fifo_before_any_archive_read() -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt as _;
    let fixture = fixture()?;
    let path = fixture.root.join("named-pipe.placesmap");
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: name is an owned NUL-terminated path; this creates an inert FIFO
    // inside the exclusively owned test directory and retains no pointer.
    if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0_i32 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    assert!(archive::open_file(&path).is_err());
    assert!(project::inspect(&path).is_err());
    assert!(
        crate::engine::package::dependencies::identity(
            &fixture.root,
            "named-pipe.placesmap",
            crate::engine::package::DependencyKind::Model
        )
        .is_err()
    );
    Ok(())
}

// Essential installed-asset boundary regression: declared hashes/sizes do not
// authorize escaping the asset root or unbounded installed-file reads. Two
// tiny files plus one confined symlink; no model/PNG decode or map bake.
#[test]
fn installed_dependency_identity_is_confined_streamed_and_size_bounded() -> Result<(), String> {
    use crate::engine::package::{DependencyKind, PackageDependency, dependencies};
    let fixture = fixture()?;
    let root = fixture.root.join("assets");
    fs::create_dir(&root).map_err(|e| e.to_string())?;
    let bytes = b"tiny installed model bytes";
    fs::write(root.join("model.glb"), bytes).map_err(|e| e.to_string())?;
    let mut dependency = PackageDependency {
        kind: DependencyKind::Model,
        path: "model.glb".into(),
        bytes: u64::try_from(bytes.len()).map_err(|e| e.to_string())?,
        sha256: hash::sha256_hex(bytes),
    };
    dependencies::validate(&root, &dependency)?;
    dependency.bytes = u64::try_from(crate::engine::gltf::MAX_ENCODED_GLB_BYTES)
        .map_err(|e| e.to_string())?
        .saturating_add(1);
    assert!(
        dependencies::validate(&root, &dependency).is_err(),
        "oversized claims are refused before hashing"
    );
    dependency.bytes = u64::try_from(bytes.len()).map_err(|e| e.to_string())?;
    fs::write(root.join("model.glb"), b"changed model bytes").map_err(|e| e.to_string())?;
    assert!(
        dependencies::validate(&root, &dependency).is_err(),
        "installed substitutions do not satisfy the recorded identity"
    );
    assert!(dependencies::identity(&root, "../outside.glb", DependencyKind::Model).is_err());
    #[cfg(unix)]
    {
        let outside = fixture.root.join("outside.glb");
        fs::write(&outside, bytes).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(&outside, root.join("escape.glb")).map_err(|e| e.to_string())?;
        assert!(
            dependencies::identity(&root, "escape.glb", DependencyKind::Model).is_err(),
            "an asset symlink cannot read outside the selected installation"
        );
    }
    Ok(())
}

#[test]
fn project_index_and_cancellation_refuse_unsafe_or_partial_publication() -> Result<(), String> {
    let mut fixture = fixture()?;
    let package = fixture.write()?;
    let target = fixture.root.join("cancelled");
    assert!(
        project::recover(&package, &target, &|| Err("cancelled".into())).is_err()
            && !target.exists(),
        "cancellation must not publish source recovery"
    );
    fixture.index.package_format = project::PROJECT_FORMAT_VERSION.saturating_add(1);
    let unsupported = fixture.write()?;
    assert!(
        project::inspect(&unsupported).is_err(),
        "unsupported versions require a real conversion, never a guessed upgrade"
    );
    // One tiny index write/read protects the newly supported transport revision.
    fixture.index.package_format = project::PROJECT_FORMAT_VERSION;
    let supported = fixture.write()?;
    assert!(
        project::inspect(&supported).is_ok(),
        "the current transport revision is explicitly supported"
    );
    fixture.index.package_format = project::PROJECT_FORMAT_VERSION;
    let _unsafe_record = fixture
        .index
        .levels
        .first_mut()
        .ok_or("Missing level")?
        .records
        .insert("../outside".into(), hash::blob_name(b"unsafe", ".record"));
    let unsafe_path = fixture.write()?;
    assert!(
        project::inspect(&unsafe_path).is_err(),
        "virtual archive paths cannot traverse"
    );
    assert!(
        project::validate_thumbnail(b"not a PNG").is_err(),
        "invalid thumbnail bytes must never be accepted as image metadata"
    );
    Ok(())
}

// Protects whole-bundle admission from a mismatched inactive member. Two tiny
// manifests prove discovery/selected-load cannot overlook incompatible release
// metadata; payloads are placeholders, with no world bake or asset/GPU work.
#[test]
fn bundle_release_context_is_checked_on_every_member_before_selection() -> Result<(), String> {
    use crate::engine::package::release;
    for field in ["package_id", "package_version", "places_version"] {
        let mut fixture = fixture()?;
        let path = fixture.write()?;
        let descriptor = release::inspect(&path)?;
        assert_eq!(descriptor.package_id, "roundtrip");
        assert_eq!(descriptor.member_ids, vec!["entry", "second"]);
        let record = fixture
            .index
            .levels
            .first_mut()
            .ok_or("Missing inactive member")?;
        let previous = record
            .records
            .get("manifest.json")
            .ok_or("Missing manifest")?
            .clone();
        let mut manifest: serde_json::Value =
            serde_json::from_slice(fixture.blobs.get(&previous).ok_or("Missing bytes")?)
                .map_err(|error| error.to_string())?;
        let changed = match field {
            "package_id" => "another_project",
            "package_version" => "1.1.0",
            "places_version" => "999.0.0",
            _ => return Err("Invalid test field".into()),
        };
        let _old = manifest
            .as_object_mut()
            .ok_or("Invalid manifest")?
            .insert(field.into(), changed.into());
        let bytes = serde_json::to_vec(&manifest).map_err(|error| error.to_string())?;
        let replacement = blob(&mut fixture.blobs, bytes);
        let _old_record = record.records.insert("manifest.json".into(), replacement);
        drop(fixture.blobs.remove(&previous));
        let incompatible = fixture.write()?;
        assert!(
            project::inspect(&incompatible).is_err(),
            "discovery must check inactive {field}"
        );
        assert!(
            world::open_level(&incompatible, "second").is_err(),
            "selected load must check inactive {field}"
        );
        assert!(
            project::recover(&incompatible, &fixture.root.join("refused"), &|| Ok(())).is_err(),
            "recovery must refuse invalid {field}"
        );
    }
    let metadata_fixture = fixture()?;
    let mut raw =
        serde_json::to_value(&metadata_fixture.index).map_err(|error| error.to_string())?;
    let _removed = raw
        .get_mut("project")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("Missing project")?
        .remove("package_version");
    assert!(
        serde_json::from_value::<project::ProjectPackage>(raw).is_err(),
        "compiled project release is mandatory even though editable sources have a default"
    );
    let mut fixture = fixture()?;
    fixture.index.places_version = "999.0.0".into();
    assert!(
        project::inspect(&fixture.write()?).is_err(),
        "outer target is independently admitted"
    );
    Ok(())
}

// Essential menu regression: icons must follow selected-map/entry fallback and
// must be readable without any prepared/semantic world. Tiny ZIP placeholders
// plus two PNGs; the maximum supported 1280x720 PNG checks the separate UI bound
// that world-texture decoding would wrongly reject (about 4 MiB, no bake/GPU).
fn thumbnail_png(width: u32, height: u32, shade: u8) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().map_err(|error| error.to_string())?;
    let count = usize::try_from(width.saturating_mul(height)).map_err(|error| error.to_string())?;
    let pixels = [shade, 20, 40, 160].repeat(count);
    writer
        .write_image_data(&pixels)
        .map_err(|error| error.to_string())?;
    writer.finish().map_err(|error| error.to_string())?;
    Ok(bytes)
}

#[test]
fn menu_icons_are_bounded_associated_and_independent_of_world_payloads() -> Result<(), String> {
    let mut fixture = fixture()?;
    let package_image = ProjectPath::new("thumbnails/package.png".into())?;
    let level_image = ProjectPath::new("thumbnails/entry.png".into())?;
    fixture.index.project.thumbnail = Some(package_image.clone());
    fixture
        .index
        .project
        .levels
        .first_mut()
        .ok_or("Missing level")?
        .thumbnail = Some(level_image.clone());
    drop(fixture.index.sources.insert(
        package_image,
        blob(&mut fixture.blobs, thumbnail_png(16, 9, 200)?),
    ));
    let image_blob = blob(&mut fixture.blobs, thumbnail_png(1280, 720, 80)?);
    drop(
        fixture
            .index
            .sources
            .insert(level_image, image_blob.clone()),
    );
    // Every semantic blob is corrupt: thumbnail browsing must not touch it.
    for level in &fixture.index.levels {
        let name = level
            .records
            .get("semantics.json")
            .ok_or("Missing semantics")?;
        fixture
            .blobs
            .get_mut(name)
            .ok_or("Missing semantic blob")?
            .fill(b'X');
    }
    let path = fixture.write()?;
    let image = project::menu_thumbnail(&path, "entry")?.ok_or("Missing per-level image")?;
    assert_eq!(
        (image.width, image.height),
        (1280, 720),
        "UI image maximum is accepted independently of world texture edges"
    );
    assert_eq!(image.rgba.first(), Some(&80), "selected level image wins");
    let fallback =
        project::menu_thumbnail(&path, "second")?.ok_or("Missing entry/package fallback")?;
    assert_eq!(
        fallback.rgba.first(),
        Some(&200),
        "package fallback belongs only to the entry map"
    );
    fixture
        .index
        .project
        .levels
        .first_mut()
        .ok_or("Missing level")?
        .thumbnail = None;
    assert!(
        project::menu_thumbnail(&fixture.write()?, "entry")?.is_none(),
        "non-entry map never inherits another map's package image"
    );
    fixture
        .index
        .project
        .levels
        .first_mut()
        .ok_or("Missing level")?
        .thumbnail = Some(ProjectPath::new("thumbnails/entry.png".into())?);
    fixture
        .blobs
        .get_mut(&image_blob)
        .ok_or("Missing PNG")?
        .fill(0);
    assert!(
        project::menu_thumbnail(&fixture.write()?, "entry").is_err(),
        "tampered image refuses decoding so caller can use fallback"
    );
    assert!(
        project::decode_thumbnail(&thumbnail_png(16, 16, 0)?).is_err(),
        "wrong aspect is rejected"
    );
    Ok(())
}

/// Protects Windows project export's directory/file temporary-name collision.
/// Existing archive coverage did not reserve the spool directory first. This
/// adds two tiny sentinels and one exclusive file; no map preparation or GPU.
#[test]
fn archive_temporary_preserves_occupied_spool_directory_and_file() -> Result<(), String> {
    let fixture = fixture()?;
    let output = fixture.root.join("distribution.placesmap");
    let spool = archive::create_temporary_directory(&output)?;
    let sentinel = spool.join("spooled-record");
    fs::write(&sentinel, b"preserve directory data").map_err(|error| error.to_string())?;
    let occupied_file = fixture.root.join("distribution.placesmap.partial-1");
    fs::write(&occupied_file, b"preserve interrupted file").map_err(|error| error.to_string())?;
    let (temporary, file) = archive::create_temporary(&output)?;
    drop(file);
    assert_ne!(temporary, spool);
    assert_ne!(temporary, occupied_file);
    assert_eq!(temporary.parent(), output.parent());
    assert_eq!(
        fs::read(&sentinel).map_err(|error| error.to_string())?,
        b"preserve directory data"
    );
    assert_eq!(
        fs::read(&occupied_file).map_err(|error| error.to_string())?,
        b"preserve interrupted file"
    );
    assert!(temporary.is_file());
    Ok(())
}

/// Protects the new shared receipt's unique boundary: a replacement changing
/// only project metadata (not the selected semantic manifest) must refresh
/// descriptions, and a cancelled scan must retain the prior complete list.
/// Reuses the two-level KiB fixture; three archive writes, no bake/assets/GPU.
#[test]
fn metadata_receipt_replacement_and_cancelled_discovery() -> Result<(), String> {
    use crate::engine::loader::LevelManager;
    use crate::engine::resources::{DecodeBudget, enter};
    use std::sync::{Arc, atomic::AtomicBool};

    let mut fixture = fixture()?;
    fixture.index.project.description = "first receipt".into();
    let path = fixture.write()?;
    let timestamp = fs::metadata(&path)
        .and_then(|metadata| metadata.modified())
        .map_err(|error| error.to_string())?;
    let mut manager = LevelManager::with_paths(
        fixture.root.clone(),
        fixture.root.join("installed"),
        fixture.root.join("import"),
    );
    let fork = manager.fork_for_loading();
    assert_eq!(
        manager.menu_names(),
        vec!["Round trip", "Friendly inactive map"],
        "startup names retain the existing project-prefix policy"
    );
    assert_eq!(
        fork.menu_names(),
        manager.menu_names(),
        "the existing loader fork shares the discovered snapshot"
    );
    assert!(
        manager.menu_description(0).contains("first receipt"),
        "initial metadata receipt supplies the entry description"
    );
    let old_identity = world::discovery_identity(&path)?;
    let old_manifest = world::package_identity(manager.get_menu_entry(0).ok_or("missing entry")?)?;
    fixture.index.project.description = "other receipt".into();
    let _replacement = fixture.write()?;
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .and_then(|file| file.set_times(fs::FileTimes::new().set_modified(timestamp)))
        .map_err(|error| error.to_string())?;
    assert_eq!(
        world::package_identity(manager.get_menu_entry(0).ok_or("missing entry")?)?,
        old_manifest,
        "this replacement cannot be detected from the selected semantic manifest"
    );
    assert_ne!(
        world::discovery_identity(&path)?,
        old_identity,
        "the full project index is part of receipt identity"
    );
    for snapshot in [&manager, &fork] {
        assert!(
            snapshot.menu_description(0).contains("other receipt"),
            "both forks reject stale metadata despite a restored timestamp"
        );
    }
    let entries = manager.entries().to_vec();
    fixture.index.project.name = "Replacement title".into();
    let _renamed = fixture.write()?;
    let cancelled = Arc::new(AtomicBool::new(true));
    {
        let _scope = enter(Some(DecodeBudget::new(cancelled)));
        manager.refresh();
        assert_eq!(
            manager.entries(),
            entries,
            "cancelled discovery publishes no partial replacement"
        );
    }
    manager.refresh();
    assert_eq!(
        manager.menu_names().first().map(String::as_str),
        Some("Replacement title"),
        "retry replaces the complete metadata snapshot"
    );
    Ok(())
}

// The anonymous cache snapshot must retain its bytes after a source rewrite
// and only remove a name it created exclusively. Two tiny files, no ZIP or GPU.
#[cfg(unix)]
#[test]
fn ordinary_snapshot_retains_opened_bytes_and_preserves_occupied_stage() -> Result<(), String> {
    use std::io::Read as _;
    let fixture = fixture()?;
    let root = fs::canonicalize(&fixture.root).map_err(|error| error.to_string())?;
    let source = root.join("source.placesmap");
    let staging = archive::OwnedStaging::reserve(&root.join("out.placesmap"))?;
    fs::write(&source, b"original").map_err(|error| error.to_string())?;
    let occupied = staging.path()?.join("ordinary-snapshot");
    fs::write(&occupied, b"unrelated").map_err(|error| error.to_string())?;
    assert!(archive::snapshot_ordinary_file(&source, staging.directory(), &|| Ok(())).is_err());
    assert_eq!(
        fs::read(&occupied).map_err(|error| error.to_string())?,
        b"unrelated"
    );
    fs::remove_file(&occupied).map_err(|error| error.to_string())?;

    let mut snapshot = archive::snapshot_ordinary_file(&source, staging.directory(), &|| Ok(()))?;
    fs::write(&source, b"updated").map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    let _length = snapshot
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    assert_eq!(bytes, b"original");
    assert!(
        fs::read_dir(staging.path()?)
            .map_err(|error| error.to_string())?
            .next()
            .is_none()
    );
    Ok(())
}

// Two ordinary temporary directories protect writer ownership on cleanup.
// A separately created directory at the retired name must keep its contents.
#[cfg(unix)]
#[test]
fn owned_staging_refuses_cleanup_when_the_reserved_directory_moved() -> Result<(), String> {
    let fixture = fixture()?;
    let root = fs::canonicalize(&fixture.root).map_err(|error| error.to_string())?;
    let staging = archive::OwnedStaging::reserve(&root.join("export.placesmap"))?;
    let reserved = staging.path()?.to_path_buf();
    fs::write(reserved.join("compiler-record"), b"compiled").map_err(|error| error.to_string())?;
    let retired = root.join("retired");
    fs::rename(&reserved, &retired).map_err(|error| error.to_string())?;
    fs::create_dir(&reserved).map_err(|error| error.to_string())?;
    fs::write(reserved.join("notes"), b"unrelated").map_err(|error| error.to_string())?;

    assert!(staging.path().is_err());
    let refusal = staging.cleanup().err().ok_or("Unowned stage was cleaned")?;
    assert!(refusal.contains("retained artifacts"));
    assert_eq!(
        fs::read(reserved.join("notes")).map_err(|error| error.to_string())?,
        b"unrelated"
    );
    assert_eq!(
        fs::read(retired.join("compiler-record")).map_err(|error| error.to_string())?,
        b"compiled"
    );
    Ok(())
}

// An ordinary directory placed inside the stage without a creation record
// must survive cleanup even though it has the same filesystem user.
#[cfg(unix)]
#[test]
fn owned_staging_does_not_descend_into_an_unrecorded_directory() -> Result<(), String> {
    let fixture = fixture()?;
    let root = fs::canonicalize(&fixture.root).map_err(|error| error.to_string())?;
    let staging = archive::OwnedStaging::reserve(&root.join("export.placesmap"))?;
    staging.create_directories(std::path::Path::new("records"))?;
    let foreign = staging.path()?.join("unrecorded");
    fs::create_dir(&foreign).map_err(|error| error.to_string())?;
    fs::write(foreign.join("notes"), b"retain").map_err(|error| error.to_string())?;

    let refusal = staging
        .cleanup()
        .err()
        .ok_or("Unrecorded directory was cleaned")?;
    assert!(refusal.contains("Unrecorded staged subdirectory"));
    assert_eq!(
        fs::read(foreign.join("notes")).map_err(|error| error.to_string())?,
        b"retain"
    );
    Ok(())
}

// A source-bearing package targeting a verified older compiler is editable,
// but neither player admission nor normal package validation is relaxed.
#[test]
fn editor_recovers_previous_target_without_admitting_it_to_player() -> Result<(), String> {
    check_editor_recovery("0.13.1", false)?;
    check_editor_recovery(crate::engine::package::release::PLACES_VERSION, true)
}

fn check_editor_recovery(places: &str, previous_format: bool) -> Result<(), String> {
    let mut fixture = fixture_with_menu_policy(true)?;
    fixture.index.places_version = places.into();
    for member in &mut fixture.index.levels {
        let previous = member
            .records
            .get("manifest.json")
            .ok_or("Missing manifest")?
            .clone();
        let mut manifest: serde_json::Value = serde_json::from_slice(
            fixture
                .blobs
                .get(&previous)
                .ok_or("Missing manifest bytes")?,
        )
        .map_err(|error| error.to_string())?;
        let fields = manifest
            .as_object_mut()
            .ok_or("Expected a manifest object")?;
        drop(fields.insert("places_version".into(), places.into()));
        if previous_format {
            drop(fields.insert("package_format".into(), 2_u32.into()));
            let world = fields.remove("world").ok_or("Missing fixture world")?;
            drop(fields.insert(
                "variants".into(),
                serde_json::json!([
                    {"lightmap_quality":"off","quality_profile":"low","entries":world}
                ]),
            ));
        }
        let manifest_bytes = serde_json::to_vec(&manifest).map_err(|error| error.to_string())?;
        drop(member.records.insert(
            "manifest.json".into(),
            blob(&mut fixture.blobs, manifest_bytes),
        ));
        drop(fixture.blobs.remove(&previous));
    }
    let archive = fixture.write()?;
    let original = hash::sha256_file(&archive)?;
    assert!(world::open_level(&archive, "second").is_err());
    assert!(project::validate(&archive, &|| Ok(())).is_err());

    assert_eq!(
        project::recovery_project_id(&archive)?,
        fixture.index.project.id
    );
    let recovered = fixture.root.join("opened");
    let fingerprint = project::recover_for_editor(&archive, &recovered, &|| Ok(()))?;
    assert_eq!(
        project::editor_package_index(&archive, &|| Ok(()))?.1,
        fingerprint
    );
    for (path, record) in &fixture.index.sources {
        let bytes = fs::read(recovered.join(path.as_str())).map_err(|error| error.to_string())?;
        assert_eq!(
            &bytes,
            fixture.blobs.get(record).ok_or("Missing source record")?
        );
    }
    assert_eq!(hash::sha256_file(&archive)?, original);
    Ok(())
}
