//! Admit levels for building and validate stored records without publishing or repairing them.

use super::build::{collect_dependencies, dependency_kind_name, resolve_hunt};
use super::{ValidationReport, prepare_level, progress};
use crate::engine::level::LevelDef;
use crate::engine::package::hash::sha256_hex;
use crate::engine::package::manifest::{DependencyKind, Manifest, PackageEntry};
use crate::engine::package::world;
use crate::engine::package::world::read_manifest;
use crate::map_compiler::asset_inputs::AssetInputs;
use std::collections::BTreeSet;
use std::path::Path;

pub(super) fn admit_build_level(
    level: &mut LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
) -> Result<(), String> {
    crate::engine::level::zombie_horde::validate_playable(level)?;
    prepare_level(level, catalog.assets(), None);
    crate::engine::game_mode::validate_playable(level)?;
    level.check_prepared_decals()?;
    // Even an exact join changes the floor cut list and collision ordinals.
    // Keep prepared sections in source order. Rendering can group their faces.
    crate::engine::project::validate_level_assets(level, catalog.assets())?;
    if let Some(issue) = crate::engine::structure::clearances(level).first() {
        return Err(format!(
            "Structural clearance: room {} ceiling and room {} floor leave {:.3} m; need at least {:.2} m. Review in editor Safety; move no room automatically.",
            issue.lower,
            issue.upper,
            issue.gap,
            crate::engine::level::MIN_STRUCTURE_M
        ));
    }
    Ok(())
}

/// Opens a package, decodes every record and checks every dependency.
///
/// # Errors
///
/// Returns an error when the archive cannot be opened or any record fails its
/// structural or hash validation. Missing or resized dependencies are reported
/// in [`ValidationReport::dependencies_intact`] instead, because a read-only
/// install with a drifted asset tree can still report exactly what changed.
pub fn validate(path: &Path) -> Result<ValidationReport, String> {
    if let Some(index) = crate::engine::package::project::inspect(path)? {
        crate::engine::package::project::validate(path, &progress::check_cancelled)?;
        let mut combined: Option<ValidationReport> = None;
        let mut identities = BTreeSet::new();
        for level in &index.levels {
            progress::check_cancelled()?;
            let mut selected = open_package(path)?;
            crate::engine::package::project::select(&mut selected, Some(&level.id))?;
            let manifest = read_manifest(&mut selected)?;
            identities.extend(manifest.dependencies.iter().map(|dependency| {
                format!(
                    "{} {} {}",
                    dependency_kind_name(dependency.kind),
                    dependency.path,
                    dependency.sha256
                )
            }));
            let report = validate_reader(path, selected, &manifest)?;
            if let Some(aggregate) = &mut combined {
                aggregate.dependencies_intact &= report.dependencies_intact;
                aggregate.warnings.extend(report.warnings);
            } else {
                combined = Some(report);
            }
        }
        let mut report = combined.ok_or("Project has no levels")?;
        report.id = index.project.id;
        report.name = index.project.name;
        let physical = open_package(path)?;
        report.entries = physical.names().len();
        report.bytes = 0;
        for name in physical.names().to_vec() {
            report.bytes = report.bytes.saturating_add(physical.entry_size(&name)?);
        }
        report.dependencies = identities.len();
        return Ok(report);
    }
    let mut reader = open_package(path)?;
    let manifest = read_manifest(&mut reader)?;
    validate_reader(path, reader, &manifest)
}

fn validate_reader(
    path: &Path,
    mut reader: crate::engine::package::PackageReader<std::fs::File>,
    manifest: &Manifest,
) -> Result<ValidationReport, String> {
    let mut warnings = Vec::new();
    let level = world::read_semantic_level(&mut reader, manifest)?;
    world::validate_semantics(&reader, manifest, &level)?;
    check_dependencies(manifest, &mut warnings);
    let hunt = if crate::engine::game_mode::prop_hunt_enabled(&level) && warnings.is_empty() {
        let assets = AssetInputs::read(crate::engine::paths::assets()?)?;
        // Populate the same confined read set as preparation before measuring
        // the installed meshes. A missing receipt cannot authorize a new read.
        let dependencies = collect_dependencies(&level, &assets, &mut warnings)?;
        if dependencies != manifest.dependencies {
            return Err("Prop Hunt dependencies disagree with the packaged level".into());
        }
        let _scope = assets.scope();
        let forms = assets.with_prepared(|models, textures| {
            models.synchronize_dependencies(&dependencies);
            resolve_hunt(&level, &assets, models, textures)
        })?;
        assets.check()?;
        forms
    } else {
        None
    };
    world::prepared::inspect(&mut reader, manifest, Some(&level), hunt.as_deref())?;
    drop(level);
    let mut checked = prepared_records(manifest);
    let _inserted = checked.insert("semantics.json");
    let bytes = verify_remaining_entries(&mut reader, manifest, &checked)?;
    Ok(ValidationReport {
        package: path.display().to_string(),
        id: manifest.id.clone(),
        name: manifest.name.clone(),
        format_version: manifest.package_format,
        entries: manifest.entries.len().saturating_add(1),
        bytes,
        dependencies: manifest.dependencies.len(),
        dependencies_intact: !warnings
            .iter()
            .any(|warning| warning.starts_with("dependency ")),
        fingerprint: manifest.compiler_fingerprint.clone(),
        warnings,
    })
}

/// Reads only the manifest of a package.
///
/// # Errors
///
/// Returns an error when the archive cannot be opened or the manifest is
/// malformed.
pub fn inspect(path: &Path) -> Result<Manifest, String> {
    crate::engine::package::world::inspect(path)
}

pub(super) fn open_package(
    path: &Path,
) -> Result<crate::engine::package::PackageReader<std::fs::File>, String> {
    let file = crate::engine::package::archive::open_file(path)?;
    crate::engine::package::PackageReader::new(file).map_err(|error| error.to_string())
}

/// Reads one declared entry and verifies both its manifest hash and, for a
/// content-addressed blob, the hash embedded in its name.
pub(super) fn read_declared_entry<R: std::io::Read + std::io::Seek>(
    reader: &mut crate::engine::package::PackageReader<R>,
    entry: &PackageEntry,
) -> Result<Vec<u8>, String> {
    let bytes = reader.read_entry(&entry.name, entry.read_limit())?;
    check_declared_hash(entry, &sha256_hex(&bytes))?;
    Ok(bytes)
}

pub(super) fn check_declared_hash(entry: &PackageEntry, actual: &str) -> Result<(), String> {
    if actual != entry.sha256 {
        return Err(format!(
            "package entry '{}' has hash {actual}, manifest says {}",
            entry.name, entry.sha256
        ));
    }
    if entry.name.starts_with("blobs/") {
        let expected = crate::engine::package::hash::sha256_from_blob_name(&entry.name)
            .ok_or_else(|| format!("package blob '{}' has no content hash", entry.name))?;
        if expected != actual {
            return Err(format!(
                "package blob '{}' has hash {actual}, its name says {expected}",
                entry.name
            ));
        }
    }
    Ok(())
}

fn check_dependencies(manifest: &Manifest, warnings: &mut Vec<String>) {
    let asset_root = crate::engine::paths::assets();
    for dependency in &manifest.dependencies {
        if dependency.kind == DependencyKind::Embedded {
            warnings.push(format!(
                "dependency {} is embedded in the package",
                dependency.path
            ));
            continue;
        }
        let root = match &asset_root {
            Ok(root) => root,
            Err(error) => {
                warnings.push(format!(
                    "dependency {} cannot resolve: {error}",
                    dependency.path
                ));
                continue;
            }
        };
        if let Err(error) = crate::engine::package::dependencies::validate(root, dependency) {
            warnings.push(error);
        }
    }
}

/// Match the prepared source itself as well as the saved build inputs. A
/// self-consistent archive can still describe a different gameplay state.
pub(super) fn check_prepared_source(manifest: &Manifest, level: &LevelDef) -> Result<(), String> {
    let semantics = crate::engine::canonical_json::canonical_json_bytes(level)?;
    if manifest
        .entry("semantics.json")
        .is_none_or(|entry| entry.sha256 != sha256_hex(&semantics))
        || manifest.name != level.name
        || manifest.author != level.author
        || manifest.presentation != level.presentation
    {
        return Err("package semantics differ from the prepared source".into());
    }
    Ok(())
}

/// Re-reads every declared entry and compares its bytes with the manifest and
/// blob-name hashes.
pub(super) fn verify_declared_entries(path: &Path, manifest: &Manifest) -> Result<(), String> {
    let mut reader = open_package(path)?;
    crate::engine::package::project::select(&mut reader, Some(&manifest.id))?;
    verify_remaining_entries(&mut reader, manifest, &BTreeSet::new()).map(drop)
}

pub(super) fn verify_prepared_entries(
    path: &Path,
    manifest: &Manifest,
    level: &LevelDef,
    hunt: Option<&crate::engine::prop_hunt::Forms>,
) -> Result<(), String> {
    let mut reader = open_package(path)?;
    crate::engine::package::project::select(&mut reader, Some(&manifest.id))?;
    world::prepared::inspect(&mut reader, manifest, Some(level), hunt)?;
    verify_non_world_entries(&mut reader, manifest)
}

fn prepared_records(manifest: &Manifest) -> BTreeSet<&str> {
    manifest.world.records().map(|(name, _)| name).collect()
}

/// The prepared reader has already verified every direct world record.
pub(super) fn verify_non_world_entries<R: std::io::Read + std::io::Seek>(
    reader: &mut crate::engine::package::PackageReader<R>,
    manifest: &Manifest,
) -> Result<(), String> {
    verify_remaining_entries(reader, manifest, &prepared_records(manifest)).map(drop)
}

/// Enforce every alias's tightest bound. Stream the other declared hashes,
/// including shared segments and unused records, without retaining their bytes.
fn verify_remaining_entries<R: std::io::Read + std::io::Seek>(
    reader: &mut crate::engine::package::PackageReader<R>,
    manifest: &Manifest,
    checked: &BTreeSet<&str>,
) -> Result<u64, String> {
    let mut bytes = 0_u64;
    for entry in &manifest.entries {
        progress::check_cancelled()?;
        let limit = entry.read_limit();
        if entry.bytes > limit || reader.entry_size(&entry.name)? != entry.bytes {
            return Err(format!(
                "package entry '{}' has an invalid declared size {} (limit {limit})",
                entry.name, entry.bytes
            ));
        }
        if !checked.contains(entry.name.as_str()) {
            let (_, digest) = reader.copy_entry_to(
                &entry.name,
                limit,
                &mut std::io::sink(),
                &progress::check_cancelled,
            )?;
            check_declared_hash(entry, &digest)?;
        }
        bytes = bytes.saturating_add(entry.bytes);
    }
    Ok(bytes)
}
