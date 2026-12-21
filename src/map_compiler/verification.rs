//! Read-only currentness checks of standalone maps and complete projects.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::Serialize;

use super::publication::ProjectInputs;
use crate::engine::package::{PackageReader, archive, hash, project as package_project, world};
use crate::engine::project::{ProjectManifest, ProjectPath};

use super::{
    AssetInputs, LightmapQuality, Manifest, VerifyReport, check_cached_lighting,
    collect_dependencies, fingerprint, lighting_stage_fingerprint, open_package,
    package_fingerprint, package_input_differences, prepare_build_inputs, probe_inputs_match,
    progress, project, read_build_inputs_from, validate_appearance_textures,
    verify_non_variant_entries,
};

/// Recomputes the build fingerprint of `source` and compares it with a package.
/// # Errors
/// Returns source, asset or package validation errors.
pub fn verify(source: &Path, package: &Path, asset_root: &Path) -> Result<VerifyReport, String> {
    verify_selected(source, None, package, asset_root)
}

/// Verifies an explicitly selected project level, or a standalone source.
/// # Errors
/// Returns source, asset or package validation errors.
pub fn verify_selected(
    source: &Path,
    selected: Option<&str>,
    package: &Path,
    asset_root: &Path,
) -> Result<VerifyReport, String> {
    crate::engine::paths::configure_assets(asset_root)?;
    let assets = AssetInputs::read(crate::engine::paths::assets()?)?;
    let report = verify_selected_with_assets(source, selected, package, &assets, true)?;
    assets.check()?;
    Ok(report)
}

pub(super) fn verify_selected_with_assets(
    source: &Path,
    selected: Option<&str>,
    package: &Path,
    assets: &AssetInputs,
    capture_probes: bool,
) -> Result<VerifyReport, String> {
    let _asset_scope = assets.scope();
    verify_snapshot(
        source,
        package,
        assets,
        capture_probes,
        project::read_source(source, selected)?,
    )
}

pub(super) fn verify_snapshot(
    source: &Path,
    package: &Path,
    assets: &AssetInputs,
    capture_probes: bool,
    snapshot: project::SourceSnapshot,
) -> Result<VerifyReport, String> {
    let _asset_scope = assets.scope();
    let mut reader = open_package(package)?;
    package_project::select(&mut reader, Some(&snapshot.level.id))?;
    let manifest = world::read_manifest(&mut reader)?;
    if manifest.id != snapshot.level.id {
        return Err(format!(
            "Package manifest does not describe requested level '{}'",
            snapshot.level.id
        ));
    }
    Verification {
        source,
        package,
        assets,
        capture_probes,
    }
    .member(snapshot, manifest, &mut reader, verify_non_variant_entries)
}

/// Project freshness includes recoverable sources that do not affect a playable member.
#[derive(Debug, Serialize)]
pub struct ProjectVerifyReport {
    pub current: bool,
    pub integrity_valid: bool,
    pub source_differences: Vec<SourceDifference>,
    pub members: Vec<VerifyReport>,
}

/// Missing and extra are relative to the exact captured set expected in the archive.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceDifference {
    Missing { path: ProjectPath },
    Extra { path: ProjectPath },
    Stale { path: ProjectPath },
    Corrupt { path: ProjectPath, error: String },
}

impl SourceDifference {
    pub(super) const fn is_corrupt(&self) -> bool {
        matches!(self, Self::Corrupt { path: _, error: _ })
    }
}

impl fmt::Display for SourceDifference {
    fn fmt(&self, writer: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => write!(
                writer,
                "missing editable source '{}' in package",
                path.as_str()
            ),
            Self::Extra { path } => write!(
                writer,
                "extra editable source '{}' in package",
                path.as_str()
            ),
            Self::Stale { path } => write!(writer, "stale editable source '{}'", path.as_str()),
            Self::Corrupt { path, error } => write!(
                writer,
                "editable source '{}' failed integrity checks: {error}",
                path.as_str()
            ),
        }
    }
}

type CheckedRecords<'a> = BTreeMap<&'a str, Result<(), String>>;

/// Compare physical bytes before selecting any member view. A shared blob is read
/// once, compared with every logical path and released before the next decode.
pub(super) fn compare_project_sources<'a>(
    reader: &mut Reader,
    index: &'a package_project::ProjectPackage,
    files: &package_project::SourceFiles,
    checked: &mut CheckedRecords<'a>,
) -> Result<Vec<SourceDifference>, String> {
    let mut differences = Vec::new();
    for path in files.keys() {
        progress::check_cancelled()?;
        if !index.sources.contains_key(path) {
            differences.push(SourceDifference::Missing { path: path.clone() });
        }
    }
    let mut aliases = BTreeMap::<&str, Vec<&ProjectPath>>::new();
    for (path, record) in &index.sources {
        aliases.entry(record).or_default().push(path);
    }
    for (record, paths) in aliases {
        progress::check_cancelled()?;
        // Index admission has already enforced every alias's role and size limit.
        let bytes = reader.read_blob(record, package_project::MAX_SOURCE_BYTES);
        for path in paths {
            progress::check_cancelled()?;
            let expected = files.get(path);
            if expected.is_none() {
                differences.push(SourceDifference::Extra { path: path.clone() });
            }
            match &bytes {
                Err(error) => differences.push(SourceDifference::Corrupt {
                    path: path.clone(),
                    error: error.clone(),
                }),
                Ok(actual) if expected.is_some_and(|source| source != actual) => {
                    differences.push(SourceDifference::Stale { path: path.clone() });
                }
                Ok(_) => {}
            }
        }
        drop(checked.insert(record, bytes.map(drop)));
    }
    Ok(differences)
}

/// Verifies all editable sources and members from one capture and one archive.
/// # Errors
/// Returns source, asset or package validation errors.
pub fn verify_project(
    source: &Path,
    package: &Path,
    asset_root: &Path,
) -> Result<ProjectVerifyReport, String> {
    crate::engine::paths::configure_assets(asset_root)?;
    let (inputs, mut members) = ProjectInputs::capture(source, |_, _| true)?;
    let folder = &inputs.folder;
    let (mut reader, project_index) = PackageReader::new_indexed(archive::open_file(package)?)
        .map_err(|error| error.to_string())?;
    let index = project_index.ok_or("verify-project requires a compiled project package")?;
    crate::engine::package::release::admit_places_version(&index.places_version)?;
    check_project_membership(folder.manifest(), &index.project)?;
    let mut checked_records = CheckedRecords::new();
    let source_differences =
        compare_project_sources(&mut reader, &index, &inputs.files, &mut checked_records)?;
    let assets = AssetInputs::read(crate::engine::paths::assets()?)?;
    let _asset_scope = assets.scope();
    let context = Verification {
        source,
        package,
        assets: &assets,
        capture_probes: true,
    };
    let reports: Vec<_> = folder
        .manifest()
        .levels
        .iter()
        .map(|level| {
            progress::check_cancelled()?;
            let snapshot = inputs.member(Some(&level.id), &mut members)?;
            let member = package_project::select_index(&mut reader, &index, Some(&level.id))?;
            let manifest = world::read_manifest(&mut reader)?;
            context.member(snapshot, manifest, &mut reader, |archive, manifest_ref| {
                verify_project_entries(archive, manifest_ref, member, &mut checked_records)
            })
        })
        .collect::<Result<_, _>>()?;
    assets.check()?;
    progress::check_cancelled()?;
    Ok(ProjectVerifyReport {
        current: source_differences.is_empty() && reports.iter().all(|report| report.current),
        integrity_valid: reports.iter().all(|report| report.integrity_valid)
            && !source_differences.iter().any(SourceDifference::is_corrupt),
        source_differences,
        members: reports,
    })
}

fn check_project_membership(
    authored: &ProjectManifest,
    indexed: &ProjectManifest,
) -> Result<(), String> {
    let authored_ids: BTreeSet<_> = authored
        .levels
        .iter()
        .map(|level| level.id.as_str())
        .collect();
    let indexed_ids: BTreeSet<_> = indexed
        .levels
        .iter()
        .map(|level| level.id.as_str())
        .collect();
    if authored_ids != indexed_ids {
        let missing: Vec<_> = authored_ids.difference(&indexed_ids).copied().collect();
        let extra: Vec<_> = indexed_ids.difference(&authored_ids).copied().collect();
        return Err(format!(
            "Package project membership differs from authored project: missing {missing:?}, extra {extra:?}"
        ));
    }
    // Other metadata changes are reported with the exact manifest bytes and paths.
    if authored.id != indexed.id {
        return Err("Package project ID differs from authored project".into());
    }
    Ok(())
}

type Reader = PackageReader<std::fs::File>;

struct Verification<'a> {
    source: &'a Path,
    package: &'a Path,
    assets: &'a AssetInputs,
    capture_probes: bool,
}

impl Verification<'_> {
    fn member(
        &self,
        snapshot: project::SourceSnapshot,
        manifest: Manifest,
        reader: &mut Reader,
        verify_hashes: impl FnOnce(&mut Reader, &Manifest) -> Result<(), String>,
    ) -> Result<VerifyReport, String> {
        let mut level = snapshot.level;
        let mut warnings = Vec::new();
        let catalog = self.assets.catalog();
        super::prepare_level(&mut level, catalog.assets(), None);
        let _stitched_sections = super::source::stitch_wall_sections(&mut level);
        crate::engine::project::validate_level_assets(&level, catalog.assets())?;
        let dependencies = collect_dependencies(&level, self.assets, &mut warnings)?;
        validate_appearance_textures(&level, catalog, self.assets.root())?;
        let variants: Vec<LightmapQuality> = manifest
            .variants
            .iter()
            .filter_map(|variant| match variant.lightmap_quality.as_str() {
                "off" => Some(LightmapQuality::Off),
                "medium" => Some(LightmapQuality::Medium),
                "full" => Some(LightmapQuality::Full),
                _ => None,
            })
            .collect();
        let previous = read_build_inputs_from(reader, &manifest);
        let mut build_inputs = prepare_build_inputs(
            &level,
            self.assets,
            &dependencies,
            &snapshot.source_hash,
            self.capture_probes,
        )?;
        // Verification compares the original build intent, independent of the caller's backend.
        build_inputs.full_bake_backend = previous
            .as_ref()
            .ok()
            .and_then(|record| record.full_bake_backend.clone());
        let current_fingerprint = package_fingerprint(
            &fingerprint(&build_inputs.source_sha256, &variants, &dependencies),
            &build_inputs,
        );
        let mut differences = warnings
            .into_iter()
            .filter(|warning| warning.starts_with("dependency "))
            .collect::<Vec<_>>();
        differences.extend(package_input_differences(
            previous.as_ref(),
            &manifest,
            &build_inputs,
            &dependencies,
            &variants,
            &current_fingerprint,
        ));
        if manifest.package_id != snapshot.package_id
            || manifest.package_version != snapshot.package_version
        {
            differences.push("package release metadata differs from authored source".into());
        }
        let integrity = check_cached_lighting(reader, &manifest)
            .and_then(|()| verify_hashes(reader, &manifest));
        let integrity_valid = integrity.is_ok()
            && !differences.iter().any(|reason| {
                reason.starts_with("dependency '") && reason.contains("could not be read")
            });
        if let Err(error) = integrity {
            differences.push(format!("package integrity failed: {error}"));
        }
        let prepared = lighting_stage_fingerprint(
            &level,
            &variants,
            &dependencies,
            &build_inputs,
            self.assets,
        )?;
        let prepared_reusable = integrity_valid
            && manifest.lighting_fingerprint.as_deref() == Some(&prepared)
            && previous.is_ok_and(|record| {
                super::preparation_inputs_match(&record, &build_inputs)
                    && manifest.variants.iter().all(|variant| {
                        probe_inputs_match(&record, &build_inputs, &variant.entries.probes)
                    })
            });
        let current = differences.is_empty();
        let status = if !integrity_valid {
            "invalid"
        } else if current {
            "current"
        } else if prepared_reusable {
            "refresh"
        } else {
            "bake"
        }
        .into();
        Ok(VerifyReport {
            id: level.id,
            source: self.source.display().to_string(),
            package: self.package.display().to_string(),
            package_fingerprint: manifest.compiler_fingerprint,
            current_fingerprint,
            current,
            differences,
            integrity_valid,
            bake_required: !prepared_reusable,
            status,
        })
    }
}

fn verify_project_entries<'a>(
    reader: &mut Reader,
    manifest: &Manifest,
    member: &'a package_project::ProjectMap,
    checked_records: &mut CheckedRecords<'a>,
) -> Result<(), String> {
    for entry in &manifest.entries {
        progress::check_cancelled()?;
        let physical = member
            .records
            .get(&entry.name)
            .ok_or_else(|| format!("Package entry '{}' has no physical record", entry.name))?;
        let limit = manifest.entry_read_limit(entry);
        if entry.bytes > limit {
            return Err(format!(
                "package entry '{physical}' declares {} bytes (limit {limit})",
                entry.bytes
            ));
        }

        // The index already validates the physical name and indexed size. The
        // manifest still constrains each alias, even when its payload is shared.
        let actual = hash::sha256_from_blob_name(physical)
            .ok_or_else(|| format!("Invalid project blob: {physical}"))?;
        let checked = checked_records
            .entry(physical)
            .or_insert_with(|| reader.verify_physical_record(physical, limit));
        if let Err(error) = checked {
            return Err(error.clone());
        }
        super::check_declared_hash(entry, &actual)?;
    }
    Ok(())
}
