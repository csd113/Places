//! Encode the semantic record, inventory blobs and assemble the validated package manifest.

use super::MemberPlan;
use super::capabilities::required_capabilities;
use super::identity::BUILD_INPUTS_ENTRY;
use super::world::prepare_world;
use crate::engine::package::FORMAT_VERSION;
use crate::engine::package::archive::PendingEntry;
use crate::engine::package::hash::sha256_checked;
use crate::engine::package::manifest::{Manifest, PackageEntry, WorldEntries};
use crate::engine::package::props::PropsEncodingStats;
use crate::map_compiler::asset_inputs::AssetInputs;
use crate::map_compiler::{BuildReport, BuildRequest, COMPILER_NAME, progress, record_phase};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

/// The ordinary writer and complete-project spool consume identical records.
pub(in crate::map_compiler) fn prepare_entries(
    request: &BuildRequest,
    assets: &AssetInputs,
    plan: MemberPlan,
    exported_cache: Option<&Path>,
    report: &mut BuildReport,
) -> Result<Vec<PendingEntry>, String> {
    let MemberPlan {
        hunt,
        snapshot,
        dependencies,
        inputs,
        fingerprint,
    } = plan;
    let level = snapshot.level;
    let semantics_started = Instant::now();

    // Canonical bytes: the semantic record is part of the package's identity
    // and two builds of the same content must publish identical archives.
    let semantics = crate::engine::canonical_json::canonical_json_bytes(&level)
        .map_err(|error| format!("could not serialize semantics: {error}"))?;
    record_phase(&mut report.phases, "semantics", semantics_started);
    let (world, mut blobs) = prepare_world(
        request,
        assets,
        &level,
        hunt.as_deref(),
        exported_cache,
        report,
    )?;
    let manifest_started = Instant::now();
    progress::stage("hashing records and validating manifest");
    let input_bytes = crate::engine::canonical_json::canonical_json_bytes(&inputs)
        .map_err(|error| format!("could not serialize compiler input provenance: {error}"))?;
    drop(insert_plain_blob(
        &mut blobs,
        BUILD_INPUTS_ENTRY,
        input_bytes,
        "compiler-inputs",
    )?);
    let mut entries: Vec<PendingEntry> = Vec::with_capacity(blobs.len().saturating_add(2));
    let mut package_entries: Vec<PackageEntry> = Vec::with_capacity(blobs.len().saturating_add(2));
    for (name, record) in blobs {
        progress::check_cancelled()?;
        let BlobRecord {
            bytes,
            role,
            sha256,
        } = record;
        package_entries.push(PackageEntry {
            name: name.clone(),
            role,
            bytes: u64::try_from(bytes.len()).unwrap_or(u64::MAX),
            sha256,
        });
        entries.push(PendingEntry { name, bytes });
    }
    package_entries.push(PackageEntry {
        name: "semantics.json".to_string(),
        role: "semantics".to_string(),
        bytes: u64::try_from(semantics.len()).unwrap_or(u64::MAX),
        sha256: sha256_checked(&semantics)?,
    });
    entries.push(PendingEntry {
        name: "semantics.json".to_string(),
        bytes: semantics,
    });

    let required = required_capabilities(&level, &entries)?;
    let manifest = Manifest {
        schema: crate::engine::package::PACKAGE_SCHEMA.to_string(),
        package_format: FORMAT_VERSION,
        id: level.id,
        package_id: snapshot.package_id,
        package_version: snapshot.package_version,
        places_version: crate::engine::package::release::PLACES_VERSION.into(),
        name: level.name,
        author: level.author,
        presentation: level.presentation,
        created_by: COMPILER_NAME.to_string(),
        compiler_fingerprint: fingerprint,
        required_capabilities: required,
        dependencies,
        entries: package_entries,
        world,
    };
    let manifest_bytes = manifest.to_json()?;
    let mut all_names: Vec<String> = entries.iter().map(|entry| entry.name.clone()).collect();
    all_names.push("manifest.json".to_string());
    all_names.sort();
    manifest.validate(&all_names)?;
    entries.push(PendingEntry {
        name: "manifest.json".to_string(),
        bytes: manifest_bytes,
    });
    record_phase(
        &mut report.phases,
        "record_hashes_manifest",
        manifest_started,
    );
    Ok(entries)
}

/// One prepared record with its exact byte and manifest identities.
pub(in crate::map_compiler) struct BlobRecord {
    pub(in crate::map_compiler) bytes: Vec<u8>,
    pub(in crate::map_compiler) role: String,
    pub(in crate::map_compiler) sha256: String,
}

/// Prepared records keyed by their content-addressed blob name.
pub(in crate::map_compiler) type BlobMap = BTreeMap<String, BlobRecord>;

pub(super) fn profile_blobs(stage: &str, blobs: &BlobMap) {
    if std::env::var_os("PLACES_COMPILER_MEMORY").is_some() {
        let bytes = blobs.values().fold(0_usize, |total, record| {
            total.saturating_add(record.bytes.capacity())
        });
        crate::engine::logging::info(format_args!(
            "[compiler-memory] stage={stage} encoded_blob_capacity_bytes={bytes} records={}",
            blobs.len()
        ));
    }
}

pub(super) fn report_record_storage(
    entries: &WorldEntries,
    blobs: &BlobMap,
    props: PropsEncodingStats,
) {
    let size = |name: &str| blobs.get(name).map_or(0, |record| record.bytes.len());
    let unique_bytes = blobs.values().fold(0_usize, |sum, record| {
        sum.saturating_add(record.bytes.len())
    });
    crate::engine::logging::info(format_args!(
        "[compile-storage] mesh_bytes={} props_bytes={} collision_bytes={} navigation_bytes={} prop_input_slots={} prop_stored_slots={} prop_duplicate_slots={} unique_record_bytes={}",
        size(&entries.mesh),
        size(&entries.props),
        size(&entries.collision)
            .saturating_add(entries.oriented_collision.as_deref().map_or(0, size)),
        size(&entries.navigation),
        props.input_vertex_slots,
        props.stored_vertex_slots,
        props.duplicate_slots,
        unique_bytes,
    ));
}

pub(in crate::map_compiler) fn insert_blob(
    blobs: &mut BlobMap,
    bytes: Vec<u8>,
    suffix: &str,
    role: impl Into<String>,
) -> Result<String, String> {
    let sha256 = sha256_checked(&bytes)?;
    Ok(insert_record(
        blobs,
        format!("blobs/{sha256}{suffix}"),
        bytes,
        role,
        sha256,
    ))
}

pub(super) fn insert_plain_blob(
    blobs: &mut BlobMap,
    name: impl Into<String>,
    bytes: Vec<u8>,
    role: impl Into<String>,
) -> Result<String, String> {
    let sha256 = sha256_checked(&bytes)?;
    Ok(insert_record(blobs, name.into(), bytes, role, sha256))
}

pub(in crate::map_compiler) fn insert_record(
    blobs: &mut BlobMap,
    name: String,
    bytes: Vec<u8>,
    role: impl Into<String>,
    sha256: String,
) -> String {
    let _interned_blob = blobs.entry(name.clone()).or_insert_with(|| BlobRecord {
        bytes,
        role: role.into(),
        sha256,
    });
    name
}
