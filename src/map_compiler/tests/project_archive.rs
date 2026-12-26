//! Essential project-cache regression: non-entry provenance must resolve through
//! the project record view, and a cache seed must verify its bytes. Two tiny
//! manifests and one-triangle records require no external assets or GPU.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::package::{archive, hash, project};
use crate::engine::project::{ProjectManifest, ProjectPath};

use super::Fixture;

#[derive(Clone, Copy)]
enum Case {
    Compressed,
    Stored,
    TruncatedMesh,
}

pub(super) fn project_for_publication(root: &Path) -> Result<PathBuf, String> {
    write_fixture(root, Case::Compressed).map(|(path, _index)| path)
}

fn write_fixture(root: &Path, case: Case) -> Result<(PathBuf, project::ProjectPackage), String> {
    write_keyed_fixture(root, case, None)
}

struct CacheKeys<'a> {
    source: &'a str,
    package: &'a str,
}

fn write_keyed_fixture(
    root: &Path,
    case: Case,
    keys: Option<&CacheKeys<'_>>,
) -> Result<(PathBuf, project::ProjectPackage), String> {
    let project_bytes = br#"{"schema":"places-project","project_format":1,"id":"cache","name":"Cache","entry_level":"entry","levels":[{"id":"entry","source":"levels/entry.json"},{"id":"second","source":"levels/second.json"}]}"#;
    let manifest = ProjectManifest::from_json(project_bytes)?;
    let mut blobs = BTreeMap::new();
    let source_name = hash::blob_name(project_bytes, ".record");
    drop(blobs.insert(source_name.clone(), project_bytes.to_vec()));
    let mut index = project::ProjectPackage {
        schema: "places-project-package".into(),
        package_format: project::PROJECT_FORMAT_VERSION,
        places_version: crate::engine::package::release::PLACES_VERSION.into(),
        project: manifest,
        levels: Vec::new(),
        sources: BTreeMap::from([(ProjectPath::new("places.project.json".into())?, source_name)]),
    };
    for id in ["entry", "second"] {
        let inputs = serde_json::to_vec(&super::super::BuildInputs {
            revision: 1,
            catalog_inputs: None,
            compiler_code_sha256: None,
            source_sha256: keys.map_or(id, |cache| cache.source).into(),
            catalog_sha256: "catalog".into(),
            tool_sha256: "tool".into(),
            compact: false,
        })
        .map_err(|e| e.to_string())?;
        let blob = hash::blob_name(&inputs, ".record");
        drop(blobs.insert(blob.clone(), inputs.clone()));
        let mut records = BTreeMap::from([("build-inputs.json".to_owned(), blob)]);
        let (mut entries, world) = prepared_records(
            id,
            id == "second" && matches!(case, Case::TruncatedMesh),
            &mut records,
            &mut blobs,
        )?;
        entries.push(crate::engine::package::PackageEntry {
            name: "build-inputs.json".into(),
            role: "compiler-inputs".into(),
            bytes: u64::try_from(inputs.len()).map_err(|e| e.to_string())?,
            sha256: hash::sha256_hex(&inputs),
        });
        let mut inner = serde_json::json!({
            "schema":"places-map","package_format":crate::engine::package::FORMAT_VERSION,
            "package_id":index.project.id,"package_version":index.project.package_version,
            "places_version":index.places_version,"id":id,"name":id,
            "entries":entries,"world":world
        });
        if let Some(cache) = keys {
            let manifest_fields = inner.as_object_mut().ok_or("expected manifest object")?;
            drop(manifest_fields.insert(
                "compiler_fingerprint".into(),
                serde_json::json!(cache.package),
            ));
        }
        let inner_bytes = serde_json::to_vec(&inner).map_err(|e| e.to_string())?;
        let inner_blob = hash::blob_name(&inner_bytes, ".record");
        drop(blobs.insert(inner_blob.clone(), inner_bytes));
        drop(records.insert("manifest.json".into(), inner_blob));
        index.levels.push(project::ProjectMap {
            id: id.into(),
            records,
        });
    }
    let package = root.join("project.placesmap");
    let mut entries: Vec<_> = blobs
        .into_iter()
        .map(|(name, bytes)| archive::PendingEntry { name, bytes })
        .collect();
    entries.push(archive::PendingEntry {
        name: project::INDEX.into(),
        bytes: serde_json::to_vec(&index).map_err(|e| e.to_string())?,
    });
    if matches!(case, Case::Stored) {
        use std::io::Write as _;
        // Isolate the parser's allocation from the Zstd window reservation.
        let file = fs::File::create(&package).map_err(|error| error.to_string())?;
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for entry in entries {
            writer
                .start_file(entry.name, options)
                .map_err(|error| error.to_string())?;
            writer
                .write_all(&entry.bytes)
                .map_err(|error| error.to_string())?;
        }
        let _archive = writer.finish().map_err(|error| error.to_string())?;
    } else {
        archive::write_archive(&package, entries)?;
    }
    Ok((package, index))
}

fn prepared_records(
    id: &str,
    truncate: bool,
    records: &mut BTreeMap<String, String>,
    blobs: &mut BTreeMap<String, Vec<u8>>,
) -> Result<
    (
        Vec<crate::engine::package::PackageEntry>,
        crate::engine::package::WorldEntries,
    ),
    String,
> {
    use crate::engine::package::{PackageEntry, WorldEntries, collision, mesh, props};

    let mut entries = Vec::new();
    let mut insert = |role: &str, bytes: Vec<u8>| {
        let physical = hash::blob_name(&bytes, ".record");
        let name = if role == "semantics" {
            "semantics.json".into()
        } else {
            hash::blob_name(&bytes, &format!(".{role}"))
        };
        entries.push(PackageEntry {
            name: name.clone(),
            role: role.into(),
            bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            sha256: hash::sha256_hex(&bytes),
        });
        drop(records.insert(name.clone(), physical.clone()));
        drop(blobs.insert(physical, bytes));
        name
    };
    let mut level = crate::engine::level::LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"tiny","name":"Tiny","spawn":{"x":1,"z":1}}"#,
    ).map_err(|error| error.to_string())?;
    id.clone_into(&mut level.id);
    id.clone_into(&mut level.name);
    let _semantics = insert(
        "semantics",
        crate::engine::canonical_json::canonical_json_bytes(&level)?,
    );
    let collision = collision::CompiledCollision::from_level(&level);
    let (navigation, _) =
        super::super::bake_navigation_with_collision(&level, &collision, 1, &mut Vec::new())?;
    let mut data = mesh::write_mesh(&super::prepared_package::triangle())?;
    if truncate {
        let _last = data.pop();
    }
    let world = WorldEntries {
        mesh: insert("mesh", data),
        props: insert("props", props::write_props(&[])?),
        collision: insert("collision", collision::write_collision(&collision)?),
        navigation: insert("navigation", navigation),
    };
    Ok((entries, world))
}

#[test]
fn project_currentness_checks_each_member_even_with_valid_hashes() -> Result<(), String> {
    let root = Fixture::new()?;
    let (package, _) = write_fixture(&root.0, Case::TruncatedMesh)?;
    let first = crate::engine::package::world::inspect_level(&package, "entry")?;
    super::super::verify_prepared_entries(&package, &first)?;
    let selected = crate::engine::package::world::inspect_level(&package, "second")?;
    super::super::verify_declared_entries(&package, &selected)?;
    assert!(
        super::super::verify_prepared_entries(&package, &selected).is_err(),
        "Malformed non-entry mesh was current"
    );
    Ok(())
}

#[test]
fn project_currentness_reserves_parsed_mesh_memory() -> Result<(), String> {
    use crate::engine::package::{MAX_BINARY_BYTES, world};
    use crate::engine::resources::{DecodeBudget, enter};

    let root = Fixture::new()?;
    let (package, _) = write_fixture(&root.0, Case::Stored)?;
    let selected = world::inspect_level(&package, "second")?;
    let mut reader = super::super::open_package(&package)?;
    project::select(&mut reader, Some("second"))?;
    let bytes = reader.entry_size(&selected.world.mesh)?;
    {
        let _scope = enter(Some(DecodeBudget::with_test_limit(bytes)));
        drop(reader.read_blob(&selected.world.mesh, MAX_BINARY_BYTES)?);
        let reason = world::prepared::inspect(&mut reader, &selected)
            .err()
            .ok_or("Mesh parsing ignored the scoped reservation")?;
        assert!(reason.contains("Map memory budget exceeded"), "{reason}");
    }
    super::super::verify_prepared_entries(&package, &selected)?;
    Ok(())
}

#[test]
fn project_provenance_and_cache_seed_select_and_verify_exact_records() -> Result<(), String> {
    let root = Fixture::new()?;
    let (package, index) = write_fixture(&root.0, Case::Compressed)?;
    let selected = crate::engine::package::world::inspect_level(&package, "second")?;
    let inputs = super::super::read_build_inputs(&package, &selected)?;
    assert_eq!(
        inputs.source_sha256, "second",
        "selected provenance must not use the entry level or raw archive root"
    );
    super::super::verify_declared_entries(&package, &selected)?;
    super::super::verify_prepared_entries(&package, &selected)?;
    let mut changed = inputs.clone();
    changed.compiler_code_sha256 = Some("changed".into());
    assert_eq!(
        super::super::package_input_differences(
            Ok(&inputs),
            &selected,
            &changed,
            &[],
            &selected.compiler_fingerprint
        ),
        ["compiler preparation code changed"]
    );
    let staged = root.0.join("seed.placesmap");
    super::super::project_cache::seed(&package, "second", &staged)?;
    let seeded = super::super::inspect(&staged)?;
    assert_eq!(seeded.id, "second");
    assert_eq!(
        super::super::read_build_inputs(&staged, &seeded)?.source_sha256,
        "second"
    );
    // A hash-substituted record is refused before a seed can be published.
    let mut reader = super::super::open_package(&package)?;
    let mut corrupt = Vec::new();
    for name in reader.names().to_vec() {
        let mut bytes = reader.read_entry(&name, crate::engine::package::MAX_BINARY_BYTES)?;
        if index
            .levels
            .get(1)
            .and_then(|level| level.records.get("build-inputs.json"))
            == Some(&name)
        {
            bytes.fill(b'X');
        }
        corrupt.push(archive::PendingEntry { name, bytes });
    }
    archive::write_archive(&package, corrupt)?;
    let rejected = root.0.join("rejected.placesmap");
    assert!(
        super::super::project_cache::seed(&package, "second", &rejected).is_err()
            && !rejected.exists()
    );
    Ok(())
}

#[test]
fn shared_props_capability_tracks_the_stored_recipe_revision() -> Result<(), String> {
    use super::super::storage::declare_prop_storage;
    use crate::engine::package::{manifest::KNOWN_CAPABILITIES, props, shared_props};
    let original = props::write_props(&[])?;
    let mut required = vec!["props".to_string()];
    for version in [2, 4] {
        let factored = shared_props::factor_props_with_version(&[&original], version)?;
        let recipe = factored.recipes.first().ok_or("Missing recipe")?;
        declare_prop_storage(&mut required, Some(recipe))?;
        assert_eq!(
            required,
            [
                "props",
                "props-shared-streams",
                &format!("props-shared-streams-v{version}")
            ]
        );
        assert!(
            required
                .iter()
                .all(|name| KNOWN_CAPABILITIES.contains(&name.as_str()))
        );
        let mut invalid = recipe.clone();
        for unsupported in [1_u16, 3, u16::MAX] {
            invalid
                .get_mut(4..6)
                .ok_or("Missing recipe version")?
                .copy_from_slice(&unsupported.to_le_bytes());
            assert!(declare_prop_storage(&mut required, Some(&invalid)).is_err());
        }
    }
    declare_prop_storage(&mut required, None)?;
    assert_eq!(required, ["props"]);
    Ok(())
}

// A geometry revision invalidates the package even for identical source bytes.
#[test]
fn geometry_revision_invalidates_the_unchanged_source_package() -> Result<(), String> {
    use super::super::{fingerprint, fingerprint_with_revision, read_build_inputs, reuse_current};

    let root = Fixture::new()?;
    let unchanged = r#"{"schema":"places-level","format_version":1,"id":"entry","name":"entry","spawn":{"x":1,"z":1}}"#;
    let level =
        crate::engine::level::LevelDef::from_json(unchanged).map_err(|error| error.to_string())?;
    let source_hash = hash::sha256_hex(unchanged.as_bytes());
    let old_package = fingerprint_with_revision(&source_hash, &[], 9);
    let (archive, _) = write_keyed_fixture(
        &root.0,
        Case::Compressed,
        Some(&CacheKeys {
            source: &source_hash,
            package: &old_package,
        }),
    )?;
    let manifest = crate::engine::package::world::inspect_level(&archive, "entry")?;
    let inputs = read_build_inputs(&archive, &manifest)?;
    let release = (manifest.package_id.as_str(), manifest.package_version);
    assert_eq!(inputs.source_sha256, source_hash);
    let _old_package_hit = reuse_current(&archive, &old_package, &inputs, &[], release, &level)
        .map_err(|reasons| format!("old package should hit: {reasons:?}"))?;
    let package_miss = reuse_current(
        &archive,
        &fingerprint(&source_hash, &[]),
        &inputs,
        &[],
        release,
        &level,
    )
    .err()
    .ok_or("unchanged source reused a revision-9 package")?;
    assert_eq!(
        package_miss,
        ["compiler, geometry or record-format identity changed"],
        "only the package identity differs"
    );
    Ok(())
}
