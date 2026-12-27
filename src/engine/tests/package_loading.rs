//! Tiny package-boundary regressions: impossible collection headers must fail
//! before large reservations, and independently reopened worlds must retain
//! the semantic manifest's identity. No maps are baked or assets resolved.

use std::io::{Cursor, Write as _};

use crate::engine::package::binary::Writer;
use crate::engine::package::manifest::Manifest;
use crate::engine::package::{MAX_MESH_RANGES, MAX_PROP_BATCHES, hash, mesh, props, world};
use crate::engine::props::PropAssets;

#[test]
fn impossible_package_collection_counts_fail_before_reservation() -> Result<(), String> {
    let mut mesh_header = Writer::new();
    mesh_header.bytes(&mesh::MESH_MAGIC);
    mesh_header.u16(mesh::MESH_RECORD_VERSION);
    mesh_header.u32(u32::try_from(MAX_MESH_RANGES).map_err(|error| error.to_string())?);
    for _ in 0..12_usize {
        mesh_header.i32(0);
    }
    mesh_header.u32(0);
    mesh_header.u32(0);
    let mesh_error = mesh::read_mesh(mesh_header.as_slice())
        .err()
        .ok_or("impossible mesh ranges were accepted")?;
    assert!(
        mesh_error.contains("mesh range count") && mesh_error.contains("requiring at least"),
        "mesh collection must be rejected from its encoded size before reserving ranges: {mesh_error}"
    );

    let mut prop_header = Writer::new();
    prop_header.bytes(&props::PROPS_MAGIC);
    prop_header.u16(props::PROPS_RECORD_VERSION);
    prop_header.u32(u32::try_from(MAX_PROP_BATCHES).map_err(|error| error.to_string())?);
    let prop_error = props::read_props(prop_header.as_slice())
        .err()
        .ok_or("impossible prop batches were accepted")?;
    assert!(
        prop_error.contains("prop batch count") && prop_error.contains("requiring at least"),
        "prop collection must be rejected from its encoded size before reserving batches: {prop_error}"
    );
    Ok(())
}

#[test]
fn world_load_rejects_a_replaced_manifest_before_decoding() -> Result<(), String> {
    let original = minimal_manifest()?;
    let mut replacement = original.clone();
    replacement.name = "Replacement snapshot".to_string();
    let bytes = fixture_archive(&replacement)?;
    let error = world_error(&bytes, &original)?;
    assert!(
        error.contains("changed while loading"),
        "identity mismatch must precede the deliberately undecodable payload: {error}"
    );
    Ok(())
}

#[test]
fn manifest_declarations_must_match_the_archive_before_decoding() -> Result<(), String> {
    for (hash_disagrees, expected_error) in [
        (true, "content hash disagrees with the manifest"),
        (false, "bytes in the manifest but 0 in the archive"),
    ] {
        let mut manifest = minimal_manifest()?;
        let entry = manifest
            .entries
            .first_mut()
            .ok_or("missing fixture entry")?;
        if hash_disagrees {
            entry.sha256 = "1".repeat(64);
        } else {
            entry.bytes = 1;
        }
        let bytes = fixture_archive(&manifest)?;
        let error = world_error(&bytes, &manifest)?;
        assert!(
            error.contains(expected_error),
            "inconsistent declaration must fail before its payload is decoded: {error}"
        );
    }
    // Repeating a large installed dependency must not multiply hashing work;
    // case aliases also collide on supported portable installations. No I/O.
    let mut duplicate_manifest = minimal_manifest()?;
    let dependency = crate::engine::package::PackageDependency {
        kind: crate::engine::package::DependencyKind::Model,
        path: "models/shared.glb".into(),
        bytes: 0,
        sha256: hash::sha256_hex(&[]),
    };
    let mut alias = dependency.clone();
    alias.path = alias.path.to_ascii_uppercase();
    duplicate_manifest.dependencies = vec![dependency, alias];
    let names = archive_names(&duplicate_manifest);
    assert!(
        duplicate_manifest.validate(&names).is_err(),
        "duplicate installed reads must be rejected at manifest admission"
    );
    Ok(())
}

fn archive_names(manifest: &Manifest) -> Vec<String> {
    let mut names: Vec<_> = manifest
        .entries
        .iter()
        .map(|entry| entry.name.clone())
        .collect();
    names.push("manifest.json".into());
    names.sort();
    names
}

#[test]
fn superseded_runtime_contract_requires_an_actionable_rebuild() -> Result<(), String> {
    let mut manifest = minimal_manifest()?;
    let names = archive_names(&manifest);
    manifest.package_format = 2;
    let mut value = serde_json::to_value(&manifest).map_err(|e| e.to_string())?;
    let fields = value.as_object_mut().ok_or("manifest")?;
    drop(fields.remove("world"));
    drop(fields.insert("variants".into(), serde_json::json!([])));
    let bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
    let error = Manifest::from_json(&bytes, &names)
        .err()
        .ok_or("legacy package passed")?;
    assert!(error.to_ascii_lowercase().contains("rebuild"), "{error}");
    Ok(())
}

fn minimal_manifest() -> Result<Manifest, String> {
    let entries = ["mesh", "props", "collision", "navigation", "semantics"].map(|role| {
        let name = if role == "semantics" {
            "semantics.json".to_owned()
        } else {
            hash::blob_name(&[], &format!(".{role}"))
        };
        serde_json::json!({"name":name,"role":role,"bytes":0_u64,"sha256":hash::sha256_hex(&[])})
    });
    serde_json::from_value(serde_json::json!({
        "schema": "places-map",
        "package_format": crate::engine::package::FORMAT_VERSION,
        "package_id": "package_snapshot", "package_version": "1.0.0",
        "places_version": crate::engine::package::release::PLACES_VERSION,
        "id": "package_snapshot",
        "name": "Original snapshot",
        "entries": entries,
        "world": {
            "mesh": hash::blob_name(&[], ".mesh"), "props": hash::blob_name(&[], ".props"),
            "collision": hash::blob_name(&[], ".collision"), "navigation": hash::blob_name(&[], ".navigation")
        }
    }))
    .map_err(|error| error.to_string())
}

#[test]
fn package_release_metadata_is_required_bounded_and_checked() -> Result<(), String> {
    use crate::engine::package::release::{PLACES_VERSION, ReleaseVersion, admit_places_version};
    let mut manifest = minimal_manifest()?;
    let names = archive_names(&manifest);
    manifest.validate(&names)?;
    for field in ["package_id", "package_version", "places_version"] {
        let mut raw = serde_json::to_value(&manifest).map_err(|error| error.to_string())?;
        let _removed = raw.as_object_mut().ok_or("Invalid fixture")?.remove(field);
        let error = Manifest::from_json(
            &serde_json::to_vec(&raw).map_err(|error| error.to_string())?,
            &names,
        )
        .err()
        .ok_or("Missing compiled release metadata was accepted")?;
        assert!(
            error.contains("recompile"),
            "old compiled contracts require explicit recompilation: {error}"
        );
    }
    for invalid in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "01.2.3",
        "-1.2.3",
        "1.2.3-dev",
        "4294967296.0.0",
        " 1.2.3",
    ] {
        assert!(
            ReleaseVersion::try_from(invalid.to_string()).is_err(),
            "invalid release must refuse: {invalid}"
        );
    }
    let older = ReleaseVersion::try_from("1.9.0".to_string())?;
    let newer = ReleaseVersion::try_from("1.10.0".to_string())?;
    assert!(newer > older, "release order must be numeric");
    admit_places_version(PLACES_VERSION)?;
    for unsupported in ["0.13.0", "999.0.0"] {
        manifest.places_version = unsupported.into();
        let error = manifest
            .validate(&names)
            .err()
            .ok_or("Unsupported target was admitted")?;
        assert!(
            error.contains("built for Places") && error.contains(PLACES_VERSION),
            "target mismatch is actionable: {error}"
        );
    }
    Ok(())
}

fn fixture_archive(manifest: &Manifest) -> Result<Vec<u8>, String> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    archive
        .start_file("manifest.json", options)
        .map_err(|error| error.to_string())?;
    archive
        .write_all(&manifest.to_json()?)
        .map_err(|error| error.to_string())?;
    for entry in &manifest.entries {
        archive
            .start_file(&entry.name, options)
            .map_err(|error| error.to_string())?;
    }
    Ok(archive
        .finish()
        .map_err(|error| error.to_string())?
        .into_inner())
}

fn world_error(bytes: &[u8], manifest: &Manifest) -> Result<String, String> {
    world::load_world_bytes(bytes, manifest, &mut PropAssets::default())
        .err()
        .ok_or_else(|| "malformed package was accepted".to_string())
}

// Essential archive admission regression: reject ambiguous directory framing,
// encrypted/unsafe names and dishonest compressed sizes before publication.
// Every case derives from a <1 KiB ZIP; the decoded fixture is only 8 KiB.
#[test]
fn archive_framing_and_decompression_limits_fail_closed() -> Result<(), String> {
    use crate::engine::package::PackageReader;
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    writer
        .start_file(
            "payload",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .map_err(|e| e.to_string())?;
    writer.write_all(&[0; 8192]).map_err(|e| e.to_string())?;
    let original = writer.finish().map_err(|e| e.to_string())?.into_inner();
    let directory = original
        .windows(4)
        .position(|bytes| bytes == b"PK\x01\x02")
        .ok_or("Missing central directory")?;
    let end = original
        .len()
        .checked_sub(22)
        .ok_or("Missing archive end")?;
    for (offset, replacement) in [
        (end + 8, 2_u16.to_le_bytes().to_vec()),
        (end + 20, 1_u16.to_le_bytes().to_vec()),
        (directory + 8, 1_u16.to_le_bytes().to_vec()),
        (directory + 46, b"../file".to_vec()),
        (directory + 46, b"bad\0key".to_vec()),
        (directory + 38, (0o120_777_u32 << 16).to_le_bytes().to_vec()),
        (
            directory + 24,
            u32::try_from(crate::engine::package::MAX_TOTAL_BYTES.saturating_add(1))
                .map_err(|e| e.to_string())?
                .to_le_bytes()
                .to_vec(),
        ),
    ] {
        let mut corrupt = original.clone();
        corrupt
            .get_mut(offset..offset.saturating_add(replacement.len()))
            .ok_or("Mutation outside ZIP")?
            .copy_from_slice(&replacement);
        assert!(
            PackageReader::new(Cursor::new(corrupt)).is_err(),
            "archive mutation at {offset} must be rejected before a payload read"
        );
    }
    let mut dishonest = original;
    dishonest
        .get_mut(directory + 24..directory + 28)
        .ok_or("Missing size")?
        .copy_from_slice(&1_u32.to_le_bytes());
    let mut reader = PackageReader::new(Cursor::new(dishonest)).map_err(|e| e.to_string())?;
    assert!(
        reader.read_entry("payload", 1024).is_err(),
        "a lying decompressed size must not defeat the streaming hard cap"
    );
    Ok(())
}

#[test]
fn legacy_source_intent_roundtrips_and_item_receipts_require_capability() -> Result<(), String> {
    let mut level: crate::engine::level::LevelDef = serde_json::from_value(serde_json::json!({"schema":"places-level","format_version":1_u32,"id":"package_snapshot","name":"Full policy","spawn":{"x":0_u32,"z":0_u32}})).map_err(|e|e.to_string())?;
    let mut manifest = minimal_manifest()?;
    level.requires_full_lighting = true;
    let serialized = serde_json::to_value(&level).map_err(|error| error.to_string())?;
    assert_eq!(
        serialized
            .get("requires_full_lighting")
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    let reader =
        crate::engine::package::PackageReader::new(Cursor::new(fixture_archive(&manifest)?))
            .map_err(|e| e.to_string())?;
    world::validate_semantics(&reader, &manifest, &level)?;
    world::validate_item_receipts(&level, &manifest)?;
    level.volumes.push(
        serde_json::from_value(
            serde_json::json!({"id":"receipt","width":1_u32,"depth":1_u32,"item_receipt":"centre"}),
        )
        .map_err(|e| e.to_string())?,
    );
    assert!(world::validate_item_receipts(&level, &manifest).is_err());
    manifest
        .required_capabilities
        .push("item-receipts-v1".into());
    world::validate_item_receipts(&level, &manifest)?;
    level
        .volumes
        .first_mut()
        .ok_or("Missing receiver")?
        .item_receipt = crate::engine::level::ItemReceiptDef::SettledCentre;
    world::validate_item_receipts(&level, &manifest)?;
    Ok(())
}

// Older hosts otherwise ignore the new Boolean and expose the mesh. This
// tiny admission check covers placed and template-only sources without a bake.
#[test]
fn shadow_only_sources_require_an_explicit_host_capability() -> Result<(), String> {
    let mut manifest = minimal_manifest()?;
    let mut level = crate::engine::level::LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"shadow","name":"Shadow","spawn":{"x":0,"z":0},"props":[{"model":"mannequin","shadow_only":true}]}"#,
    ).map_err(|e|e.to_string())?;
    assert!(world::validate_shadow_only(&level, &manifest).is_err());
    manifest.required_capabilities.push("shadow-only-v1".into());
    world::validate_shadow_only(&level, &manifest)?;
    level.props.clear();
    level.spawn_templates.push(
        serde_json::from_value(serde_json::json!({
            "id":"hidden","model":"mannequin","shadow_only":true
        }))
        .map_err(|e| e.to_string())?,
    );
    manifest.required_capabilities.clear();
    assert!(world::validate_shadow_only(&level, &manifest).is_err());
    Ok(())
}

// Pre-release content is rebuilt to current capabilities, never silently
// admitted through an old-script fallback. A sub-KiB archive protects strict
// script and serialized-data admission without assets, baking or a GPU.
#[test]
fn scripts_and_shared_ai_data_require_current_capability() -> Result<(), String> {
    let mut manifest = minimal_manifest()?;
    manifest.required_capabilities.push("luau-v1".into());
    let bytes = fixture_archive(&manifest)?;
    let reader = crate::engine::package::PackageReader::new(Cursor::new(bytes))
        .map_err(|e| e.to_string())?;
    let mut level=crate::engine::level::LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"package_snapshot","name":"Legacy script","spawn":{"x":1,"z":1},"rooms":[{"width":4,"depth":4}]}"#).map_err(|e|e.to_string())?;
    let path = crate::engine::project::ProjectPath::new("scripts/legacy.luau".into())?;
    level.scripts.push(path.clone());
    level
        .script_sources
        .push(crate::engine::scripting::ScriptSource {
            path,
            source: "return {}".into(),
        });
    let missing = world::validate_semantics(&reader, &manifest, &level)
        .err()
        .ok_or("Script archive missing shared AI capability was admitted")?;
    assert!(missing.contains("shared-ai-v1"));
    manifest.required_capabilities.push("shared-ai-v1".into());
    world::validate_semantics(&reader, &manifest, &level)?;
    level.scripts.clear();
    level.script_sources.clear();
    manifest
        .required_capabilities
        .retain(|value| value != "shared-ai-v1");
    let configured=crate::engine::level::LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"package_snapshot","name":"Configured AI","spawn":{"x":1,"z":1},"rooms":[{"width":4,"depth":4}],"props":[{"id":"actor","model":"mannequin","x":2,"z":2,"components":[{"component":"nav_agent","radius":0.22,"height":1.8,"speed_mps":1.0},{"component":"ai","tasks":[{"key":"wait","priority":80,"definition":{"task":"wait","seconds":1}}]}]}]}"#).map_err(|e|e.to_string())?;
    level.props = configured.props;
    let refusal = world::validate_semantics(&reader, &manifest, &level)
        .err()
        .ok_or("New AI data without capability was accepted")?;
    assert!(refusal.contains("shared-ai-v1"));
    manifest.required_capabilities.push("shared-ai-v1".into());
    world::validate_semantics(&reader, &manifest, &level)?;
    Ok(())
}

#[test]
fn cinematic_semantics_require_capability_and_retain_geometry() -> Result<(), String> {
    let mut manifest = minimal_manifest()?;
    let bytes = fixture_archive(&manifest)?;
    let reader = crate::engine::package::PackageReader::new(Cursor::new(bytes))
        .map_err(|error| error.to_string())?;
    let mut level = crate::engine::level::LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"package_snapshot","name":"Cinematic","spawn":{"x":1,"z":1},"rooms":[{"width":4,"depth":4}],"sequences":[{"id":"shot","cinematic":{"start":{"position":[0,2,0],"yaw_degrees":0,"pitch_degrees":0}},"steps":[{"step":"camera","seconds":1,"motion":{"kind":"move","position":[2,2,0]}},{"step":"stop"}]}]}"#).map_err(|error| error.to_string())?;
    let error = world::validate_semantics(&reader, &manifest, &level)
        .err()
        .ok_or("cinematic admitted without capability")?;
    assert!(
        error.contains("live-cinematics-v1"),
        "old players must explicitly refuse unsupported camera semantics: {error}"
    );
    manifest
        .required_capabilities
        .push("live-cinematics-v1".into());
    world::validate_semantics(&reader, &manifest, &level)?;
    let geometry = |source: &crate::engine::level::LevelDef| {
        mesh::write_mesh(&crate::engine::render::build_level_geometry(source))
    };
    let before = geometry(&level)?;
    let sequence = level.sequences.first_mut().ok_or("missing sequence")?;
    sequence
        .cinematic
        .as_mut()
        .ok_or("missing start")?
        .start
        .position = [20.0, 3.0, 10.0];
    if let Some(crate::engine::entities::sequences::SequenceStepDef::Camera {
        seconds,
        motion: _,
        aim: _,
    }) = sequence.steps.first_mut()
    {
        *seconds = 10.0;
    }
    assert_eq!(
        before,
        geometry(&level)?,
        "camera positions and timing leave prepared geometry unchanged"
    );
    Ok(())
}

// One in-memory level distinguishes a standalone reader from a destination
// project and verifies both independent capability requirements without baking.
#[test]
fn project_transition_admission_requires_membership_and_checkpoint_capability() -> Result<(), String>
{
    let mut manifest = minimal_manifest()?;
    let mut level = crate::engine::level::LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"package_snapshot","name":"Fixture","spawn":{"x":1,"z":1},"rooms":[{"width":4,"depth":4}],"transitions":["other"],"saving":true}"#,
    )
    .map_err(|error| error.to_string())?;
    let declared = |id: &str| id == "other";
    assert!(world::validate_semantics_for_project(&manifest, &level, declared).is_err());
    manifest
        .required_capabilities
        .push("project-transitions-v1".into());
    assert!(world::validate_semantics_for_project(&manifest, &level, |_| false).is_err());
    let missing = world::validate_semantics_for_project(&manifest, &level, declared)
        .err()
        .ok_or("Checkpoint semantics admitted without capability")?;
    assert!(missing.contains("gameplay-checkpoints-v1"));
    manifest
        .required_capabilities
        .push("gameplay-checkpoints-v1".into());
    world::validate_semantics_for_project(&manifest, &level, declared)?;
    level.transitions.clear();
    world::validate_semantics_for_project(&manifest, &level, |_| false)
}

#[test]
fn stored_ceiling_vents_must_fit_a_supported_angle_contract() -> Result<(), String> {
    let mut level = crate::engine::level::LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"package_snapshot","name":"Vent",
        "spawn":{"x":1,"z":1},
        "rooms":[{"width":8,"depth":4,"height":3,"ceiling_tile_rotation_degrees":90},
                 {"width":8,"z":4,"depth":4,"height":4}],
        "decals":[{"x":3.5,"z":3.5,"width":2,"height":0.4,"surface":"ceiling","align":"ceiling_grid","material":"vent"}]
    }"#).map_err(|e|e.to_string())?;
    let manifest = minimal_manifest()?;
    world::validate_member_semantics(&manifest, &level)?;
    assert!(
        level.check_prepared_decals().is_err(),
        "historical receiver is recoverable but cannot be newly compiled"
    );
    level.decals.first_mut().ok_or("vent")?.rotation_degrees = 90.0;
    world::validate_member_semantics(&manifest, &level)?;
    level.check_prepared_decals()?;
    let mut mixed = level.clone();
    let mut other = mixed.decals.first().ok_or("vent")?.clone();
    other.x = 6.5;
    other.rotation_degrees = 0.0;
    mixed.decals.push(other);
    for _ in 0_u8..2 {
        assert!(
            world::validate_member_semantics(&manifest, &mixed).is_err(),
            "a member cannot combine mutually exclusive receiver contracts"
        );
        mixed.decals.reverse();
    }
    level.decals.first_mut().ok_or("vent")?.height = 2.0;
    assert!(
        world::validate_member_semantics(&manifest, &level)
            .is_err_and(|error| error.contains("height change")),
        "neither angle fits"
    );
    Ok(())
}
