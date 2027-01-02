//! Build provenance, compiler fingerprints and ordered differences between captured inputs.

use super::dependencies::dependency_kind_name;
use crate::engine::level::LevelDef;
use crate::engine::package::FORMAT_VERSION;
use crate::engine::package::catalog_inputs::BuildInputs;
use crate::engine::package::hash::sha256_hex;
use crate::engine::package::manifest::{Manifest, PackageDependency};
use crate::engine::render::GEOMETRY_REVISION;
use crate::map_compiler::COMPILER_NAME;
use crate::map_compiler::asset_inputs::AssetInputs;
use crate::map_compiler::validation::{open_package, read_declared_entry};
use std::collections::BTreeMap;
use std::path::Path;

impl BuildInputs {
    pub(in crate::map_compiler) fn matches_preparation(&self, other: &Self) -> bool {
        self.revision == other.revision
            && self.source_sha256 == other.source_sha256
            && self.catalog_inputs == other.catalog_inputs
            && self.compiler_code_sha256 == other.compiler_code_sha256
            && self.compact == other.compact
    }
}

pub(super) const BUILD_INPUTS_ENTRY: &str = BuildInputs::ENTRY;

pub(super) fn build_inputs(
    level: &LevelDef,
    assets: &AssetInputs,
    source_hash: &str,
    compact: bool,
) -> Result<BuildInputs, String> {
    Ok(BuildInputs {
        revision: BuildInputs::REVISION,
        catalog_inputs: assets.catalog_inputs(level),
        compiler_code_sha256: env!("PLACES_COMPILER_CODE_SHA256").into(),
        source_sha256: source_hash.into(),
        catalog_sha256: assets.catalog_hash().into(),
        tool_sha256: compiler_tool_sha256()?.into(),
        compact,
    })
}

/// Versioned catalogue identity surrounds both complete and reusable stage
/// keys. No map record or package schema changes; old keys miss safely once.
fn fingerprint_with_catalog(input: &str, catalog_hash: &str) -> String {
    // Input-key revision 1 belongs to the current pre-release schema.
    sha256_hex(format!("asset_inputs_v1\ninput {input}\ncatalog {catalog_hash}\n").as_bytes())
}

/// Hash the installed tool once, independent of checkout paths or source access.
fn compiler_tool_sha256() -> Result<&'static str, String> {
    static IDENTITY: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            use sha2::Digest as _;
            use std::io::Read as _;
            let executable = std::env::current_exe()
                .map_err(|error| format!("could not locate compiler executable: {error}"))?;
            let mut reader = std::fs::File::open(&executable)
                .map_err(|error| format!("could not open compiler executable: {error}"))?;
            let mut hasher = sha2::Sha256::new();
            let mut buffer = [0_u8; 8192];
            loop {
                let count = reader
                    .read(&mut buffer)
                    .map_err(|error| format!("could not hash compiler executable: {error}"))?;
                if count == 0 {
                    break;
                }
                hasher.update(
                    buffer
                        .get(..count)
                        .ok_or_else(|| "compiler hash read exceeded its buffer".to_string())?,
                );
            }
            Ok(crate::engine::package::hash::digest_hex(&hasher.finalize()))
        })
        .as_ref()
        .map(String::as_str)
        .map_err(Clone::clone)
}

pub(super) fn package_fingerprint(input: &str, inputs: &BuildInputs) -> Result<String, String> {
    let catalogued = fingerprint_with_catalog(input, &inputs.catalog_inputs.identity()?);
    Ok(sha256_hex(
        format!(
            "compiler_inputs_v{}\ninput {catalogued}\ntool {}\n",
            inputs.revision, inputs.compiler_code_sha256,
        )
        .as_bytes(),
    ))
}

pub(super) fn fingerprint(source_sha256: &str, dependencies: &[PackageDependency]) -> String {
    use std::fmt::Write as _;
    let mut canonical = String::with_capacity(1024);
    canonical.push_str(COMPILER_NAME);
    canonical.push('\n');
    let _formatted_format_format = writeln!(
        canonical,
        "schema {} format {FORMAT_VERSION}",
        crate::engine::package::PACKAGE_SCHEMA
    );
    // The semantics record is the authored level itself; a schema revision
    // changes what a package means even when nothing else moved, so the level
    // format version is part of the build identity.
    let _formatted_level_format = writeln!(
        canonical,
        "level_format {}",
        crate::engine::level::LEVEL_FORMAT_VERSION
    );
    let _formatted_source_source = writeln!(canonical, "source {source_sha256}");
    // Collision and navigation are prepared offline. A rim-width change must
    // invalidate packages even when their authored source and mesh are unchanged.
    let _formatted_rim_backing = writeln!(
        canonical,
        "rim_backing {}",
        crate::engine::level::RIM_BACKING.to_bits()
    );
    let _formatted_records_mesh = writeln!(
        canonical,
        "records mesh {} props {} collision {} oriented {} navigation {}",
        crate::engine::package::mesh::MESH_RECORD_VERSION,
        crate::engine::package::props::PROPS_RECORD_VERSION,
        crate::engine::package::collision::COLLISION_RECORD_VERSION,
        crate::engine::package::collision::SEGMENT_RECORD_VERSION,
        crate::engine::package::navigation::NAVIGATION_RECORD_VERSION,
    );
    // The emitted static geometry is a function of the emitter as well as of
    // the source, so the geometry revision is part of the package identity
    // even when the source bytes did not move.
    let _formatted_geometry_geometry = writeln!(canonical, "geometry {GEOMETRY_REVISION}");
    for dependency in dependencies {
        let _formatted_dep = writeln!(
            canonical,
            "dep {} {} {} {}",
            dependency_kind_name(dependency.kind),
            dependency.path,
            dependency.sha256,
            dependency.bytes
        );
    }
    sha256_hex(canonical.as_bytes())
}

pub(super) fn read_build_inputs(out: &Path, manifest: &Manifest) -> Result<BuildInputs, String> {
    let mut reader = open_package(out)?;
    crate::engine::package::project::select(&mut reader, Some(&manifest.id))?;
    read_build_inputs_from(&mut reader, manifest)
}

pub(in crate::map_compiler) fn read_build_inputs_from<R: std::io::Read + std::io::Seek>(
    reader: &mut crate::engine::package::PackageReader<R>,
    manifest: &Manifest,
) -> Result<BuildInputs, String> {
    let entry = manifest
        .entries
        .iter()
        .find(|entry| entry.name == BUILD_INPUTS_ENTRY)
        .ok_or_else(|| {
            "compiler input provenance is absent (one full rebuild required)".to_string()
        })?;
    if entry.role != "compiler-inputs" {
        return Err("compiler input provenance has an invalid declared role".to_string());
    }
    if entry.bytes > crate::engine::package::MAX_MANIFEST_BYTES {
        return Err("compiler input provenance exceeds the manifest byte limit".to_string());
    }
    let bytes = read_declared_entry(reader, entry)?;
    BuildInputs::decode(&bytes)
}

pub(in crate::map_compiler) fn package_input_differences(
    provenance: Result<&BuildInputs, &String>,
    manifest: &Manifest,
    inputs: &BuildInputs,
    dependencies: &[PackageDependency],
    fingerprint: &str,
) -> Vec<String> {
    let mut differences = Vec::new();
    match provenance {
        Ok(previous) => {
            for (changed, reason) in [
                (
                    previous.revision != inputs.revision,
                    "compiler input contract changed",
                ),
                (
                    previous.source_sha256 != inputs.source_sha256,
                    "source bytes changed",
                ),
                (
                    previous.catalog_inputs != inputs.catalog_inputs,
                    "referenced catalog definitions changed",
                ),
                (
                    previous.compiler_code_sha256 != inputs.compiler_code_sha256,
                    "compiler preparation code changed",
                ),
            ] {
                if changed {
                    differences.push(reason.to_string());
                }
            }
        }
        Err(error) => differences.push(error.clone()),
    }
    differences.extend(dependency_differences(&manifest.dependencies, dependencies));
    if fingerprint != manifest.compiler_fingerprint && differences.is_empty() {
        differences.push("compiler, geometry or record-format identity changed".to_string());
    }
    differences
}

fn dependency_differences(
    previous: &[PackageDependency],
    current: &[PackageDependency],
) -> Vec<String> {
    let index = |dependencies: &[PackageDependency]| -> BTreeMap<(String, String), (String, u64)> {
        dependencies
            .iter()
            .map(|dependency| {
                (
                    (
                        dependency_kind_name(dependency.kind).to_string(),
                        dependency.path.clone(),
                    ),
                    (dependency.sha256.clone(), dependency.bytes),
                )
            })
            .collect()
    };
    let previous_index = index(previous);
    let current_index = index(current);
    let mut differences = Vec::new();
    for ((kind, path), identity) in &current_index {
        match previous_index.get(&(kind.clone(), path.clone())) {
            Some(old_identity) if old_identity != identity => {
                differences.push(format!("dependency {kind} '{path}' changed"));
            }
            None => differences.push(format!("dependency {kind} '{path}' added")),
            Some(_) => {}
        }
    }
    for (kind, path) in previous_index.keys() {
        if !current_index.contains_key(&(kind.clone(), path.clone())) {
            differences.push(format!("dependency {kind} '{path}' removed"));
        }
    }
    differences
}
