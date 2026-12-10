//! Complete project orchestration through the existing ordinary map compiler.
use std::collections::BTreeMap;
use std::fs::{self, File};

use crate::engine::package::{
    PackageReader, archive, hash,
    project::{self, CapturedMembers, SourceFiles},
};
use crate::engine::project::ProjectFolder;

use super::project::SourceSnapshot;
use super::project_spool::ProjectSpool;
use super::publication::ProjectInputs;
use super::{
    AssetInputs, BuildReport, BuildRequest, LightingBakeBackend, ProjectMemberLighting,
    full_bake_backend_key, progress,
};

pub(super) fn operation_report(request: &BuildRequest) -> BuildReport {
    BuildReport {
        source: request.source.display().to_string(),
        out: request.out.display().to_string(),
        rebuilt: true,
        reuse_reason: String::new(),
        variants: Vec::new(),
        bytes: 0,
        millis: 0.0,
        warnings: Vec::new(),
        fingerprint: String::new(),
        variant_stats: Vec::new(),
        phases: Vec::new(),
        cache_decisions: Vec::new(),
        project_full_lighting: Vec::new(),
    }
}

/// Builds all levels, deduplicates records and atomically publishes one project package.
/// # Errors
/// Returns project/build errors, unsafe output conflicts or cancellation.
pub fn export(request: &BuildRequest) -> Result<BuildReport, String> {
    export_with_expectation(request, None)
}

pub(super) fn export_with_expectation(
    request: &BuildRequest,
    expected_index: Option<&str>,
) -> Result<BuildReport, String> {
    crate::engine::paths::configure_assets(&request.asset_root)?;
    let scope = progress::BuildScope::start(&request.source, Some("project export"));
    let result = export_inner(request, expected_index);
    scope.finish(&result);
    result
}

fn export_inner(
    request: &BuildRequest,
    expected_index: Option<&str>,
) -> Result<BuildReport, String> {
    let started = std::time::Instant::now();
    let backend = super::select_bake_backend(request)?;
    let full_bake_backend = full_bake_backend_key(request, backend);
    let assets = AssetInputs::read(crate::engine::paths::assets()?)?;
    let _asset_scope = assets.scope();
    progress::stage("validating complete project sources");
    let (publication_guard, mut members) = capture_export(request)?;
    let inputs = publication_guard
        .project()
        .ok_or("Expected captured project sources")?;
    let folder = &inputs.folder;
    check_destination(&request.out, &folder.manifest().id, expected_index)?;
    publication_guard.check()?;
    let check_publication = || publication_guard.check_assets(&assets);
    if !request.force
        && request.out.exists()
        && project_is_current(request, inputs, &members, &assets, full_bake_backend)?
    {
        check_publication()?;
        return current_project_report(
            request,
            folder,
            started,
            expected_index,
            full_bake_backend.is_some(),
        );
    }
    let staging = archive::OwnedStaging::reserve(&request.out)?;
    let result = (|| {
        let (index, blobs, report) = stage_members(
            request,
            inputs,
            &mut members,
            &assets,
            &staging,
            full_bake_backend,
        )?;
        let publication = progress::BuildScope::start(&request.source, Some("project export"));
        progress::stage("checking source snapshot and publishing project");
        staging.with_path(|root| {
            let check = || staging.with_path(|_| check_publication());
            let outcome = publish(request, &index, blobs, root, report, check, started);
            publication.finish(&outcome);
            outcome
        })
    })();
    finish_staging(result, &staging)
}

fn stage_members(
    request: &BuildRequest,
    inputs: &ProjectInputs,
    members: &mut CapturedMembers,
    assets: &AssetInputs,
    staging: &archive::OwnedStaging,
    full_bake_backend: Option<&str>,
) -> Result<(project::ProjectPackage, ProjectSpool, BuildReport), String> {
    let folder = &inputs.folder;
    let mut blobs = ProjectSpool::new_owned(staging)?;
    let mut index = stage_project_index(folder, &inputs.files, &mut blobs)?;
    let mut last_report = None;
    let mut warnings = Vec::new();
    let mut cache_decisions = Vec::new();
    let mut project_full_lighting = Vec::new();
    for level in &folder.manifest().levels {
        progress::check_cancelled()?;
        #[cfg(unix)]
        staging.check()?;
        let snapshot = inputs.member(Some(&level.id), members)?;
        if !request.force
            && request.out.exists()
            && member_current(request, snapshot.clone(), assets, full_bake_backend)
        {
            #[cfg(unix)]
            staging.check()?;
            index
                .levels
                .push(spool_current(request, &level.id, &mut blobs)?);
            cache_decisions.push(package_cache_hit(
                &level.id,
                "Verified current member compressed records reused; no seed/recompression or bake",
            ));
            project_full_lighting.extend(full_bake_backend.map(|_| reused_lighting(&level.id)));
            last_report = Some(operation_report(request));
            continue;
        }
        #[cfg(unix)]
        if !request.force
            && let Some(mut sibling) = super::project_cache::stage_current_sibling(
                request, folder, level, &snapshot, staging, assets,
            )?
        {
            staging.check()?;
            index
                .levels
                .push(spool_records(&mut sibling.reader, &level.id, &mut blobs)?);
            warnings.extend(sibling.warnings);
            cache_decisions.push(package_cache_hit(
                &level.id,
                "Verified current Final Build sibling reused",
            ));
            project_full_lighting.extend(full_bake_backend.map(|_| reused_lighting(&level.id)));
            let mut report = operation_report(request);
            report.variants = request
                .variants
                .iter()
                .map(|quality| quality.name().into())
                .collect();
            last_report = Some(report);
            continue;
        }
        let built = staging.with_path(|root| {
            let output = root.join(format!("{}.placesmap", level.id));
            build_staged(request, &output, snapshot, staging, assets)
        })?;
        warnings.extend(built.warnings.iter().cloned());
        cache_decisions.extend(built.cache_decisions.iter().cloned().map(|mut decision| {
            decision.stage = format!("{}/{}", level.id, decision.stage);
            decision
        }));
        if let Some(backend) = built.full_bake_backend() {
            let stats = built.full_bake_stats();
            project_full_lighting.push(ProjectMemberLighting {
                level: level.id.clone(),
                backend,
                transport: stats.and_then(|variant| variant.rtx_bake.clone()),
                reflection_prefilter: stats
                    .map_or_default(|variant| variant.reflection_prefilter.clone()),
            });
        }
        last_report = Some(built);
        #[cfg(unix)]
        staging.check()?;
        index
            .levels
            .push(spool_map(request, staging, &level.id, &mut blobs)?);
    }
    let mut report = last_report.ok_or("Project has no levels")?;
    report.warnings = warnings;
    report.cache_decisions = cache_decisions;
    report.project_full_lighting = project_full_lighting;
    Ok((index, blobs, report))
}

fn reused_lighting(id: &str) -> ProjectMemberLighting {
    ProjectMemberLighting {
        level: id.to_owned(),
        backend: LightingBakeBackend::Reused,
        transport: None,
        reflection_prefilter: Vec::new(),
    }
}

fn capture_export(
    request: &BuildRequest,
) -> Result<(super::publication::Guard, CapturedMembers), String> {
    if !super::project::is_project(&request.source) {
        return Err("Project export requires a project folder or manifest".into());
    }
    super::publication::Guard::capture(&request.source, &request.out, |_, _| true)
}

fn current_project_report(
    request: &BuildRequest,
    folder: &ProjectFolder,
    started: std::time::Instant,
    expected_index: Option<&str>,
    full: bool,
) -> Result<BuildReport, String> {
    let mut report = operation_report(request);
    report.fingerprint = expected_index.unwrap_or_default().into();
    report.rebuilt = false;
    report.reuse_reason =
        "Complete project sources, level dependencies and all records verified".into();
    report.bytes = fs::metadata(&request.out)
        .map_err(|error| error.to_string())?
        .len();
    report.millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
    if full {
        report.project_full_lighting = folder
            .manifest()
            .levels
            .iter()
            .map(|level| reused_lighting(&level.id))
            .collect();
    }
    Ok(report)
}

fn stage_project_index(
    folder: &ProjectFolder,
    sources: &SourceFiles,
    blobs: &mut ProjectSpool,
) -> Result<project::ProjectPackage, String> {
    let mut index = project::ProjectPackage {
        places_version: crate::engine::package::release::PLACES_VERSION.into(),
        schema: "places-project-package".into(),
        package_format: project::PROJECT_FORMAT_VERSION,
        project: folder.manifest().clone(),
        levels: Vec::new(),
        sources: BTreeMap::new(),
    };
    for (path, bytes) in sources {
        progress::check_cancelled()?;
        let name = blobs.add_bytes(bytes)?;
        let _old = index.sources.insert(path.clone(), name);
    }
    Ok(index)
}

fn package_cache_hit(id: &str, reason: &str) -> super::CacheDecision {
    super::CacheDecision {
        stage: format!("{id}/package"),
        status: "hit".into(),
        reasons: vec![reason.into()],
    }
}

fn finish_staging(
    result: Result<BuildReport, String>,
    staging: &archive::OwnedStaging,
) -> Result<BuildReport, String> {
    let cleanup = staging.cleanup();
    match (result, cleanup) {
        (Ok(mut report), Err(error)) => {
            report.warnings.push(format!(
                "Export published; staging cleanup {}: {error}",
                staging.display()
            ));
            Ok(report)
        }
        (Err(error), Err(cleanup_error)) => Err(format!(
            "{error}; staging cleanup {}: {cleanup_error}",
            staging.display()
        )),
        (outcome, Ok(())) => outcome,
    }
}

fn spool_current(
    request: &BuildRequest,
    id: &str,
    blobs: &mut ProjectSpool,
) -> Result<project::ProjectMap, String> {
    let mut reader = super::open_package(&request.out)?;
    project::select(&mut reader, Some(id))?;
    let manifest = super::read_manifest(&mut reader)?;
    super::check_cached_lighting(&mut reader, &manifest)?;
    spool_records(&mut reader, id, blobs)
}

fn spool_records(
    reader: &mut PackageReader<File>,
    id: &str,
    blobs: &mut ProjectSpool,
) -> Result<project::ProjectMap, String> {
    let mut records = BTreeMap::new();
    for name in reader.names().to_vec() {
        let physical = blobs.add_compressed_entry(reader, &name, &progress::check_cancelled)?;
        drop(records.insert(name, physical));
    }
    Ok(project::ProjectMap {
        id: id.into(),
        records,
    })
}

fn member_current(
    request: &BuildRequest,
    snapshot: SourceSnapshot,
    assets: &AssetInputs,
    full_bake_backend: Option<&str>,
) -> bool {
    let id = snapshot.level.id.clone();
    super::verification::verify_snapshot(
        &request.source,
        &request.out,
        assets,
        request.capture_probes,
        snapshot,
    )
    .is_ok_and(|report| report.current)
        && crate::engine::package::world::inspect_level(&request.out, &id).is_ok_and(|manifest| {
            if (request.compact || full_bake_backend.is_some())
                && !super::read_build_inputs(&request.out, &manifest).is_ok_and(|inputs| {
                    (!request.compact || inputs.compact)
                        && inputs.full_bake_backend.as_deref() == full_bake_backend
                })
            {
                return false;
            }
            manifest
                .variants
                .iter()
                .map(|variant| variant.lightmap_quality.as_str())
                .eq(request.variants.iter().map(|quality| quality.name()))
        })
}

fn project_is_current(
    request: &BuildRequest,
    inputs: &ProjectInputs,
    members: &CapturedMembers,
    assets: &AssetInputs,
    full_bake_backend: Option<&str>,
) -> Result<bool, String> {
    let mut reader = super::open_package(&request.out)?;
    let Some(index) = project::read_index_metadata(&mut reader)? else {
        return Ok(false);
    };
    if index.places_version != crate::engine::package::release::PLACES_VERSION {
        return Ok(false);
    }
    if index.project != *inputs.folder.manifest() || index.sources.len() != inputs.files.len() {
        return Ok(false);
    }
    for (path, bytes) in &inputs.files {
        progress::check_cancelled()?;
        let Some(record) = index.sources.get(path) else {
            return Ok(false);
        };
        if reader.read_blob(record, project::MAX_SOURCE_BYTES)? != *bytes {
            return Ok(false);
        }
    }
    for member in &inputs.folder.manifest().levels {
        progress::check_cancelled()?;
        let level = members.get(&member.id).ok_or("Missing captured level")?;
        let bytes = inputs
            .files
            .get(&member.source)
            .ok_or("Missing captured level source")?;
        let snapshot = super::project::captured_member(
            &inputs.folder,
            level.clone().into_level(bytes, &inputs.files)?,
            bytes,
        )?;
        if !member_current(request, snapshot, assets, full_bake_backend) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn spool_map(
    request: &BuildRequest,
    staging: &archive::OwnedStaging,
    id: &str,
    spool: &mut ProjectSpool,
) -> Result<project::ProjectMap, String> {
    let scope = progress::BuildScope::start(&request.source, Some("project spool"));
    let result = (|| {
        progress::stage(format!(
            "streaming {id} prepared records to owned disk staging"
        ));
        let name = format!("{id}.placesmap");
        let mut reader = PackageReader::new(staging.take_member(std::ffi::OsStr::new(&name))?)
            .map_err(|error| error.to_string())?;
        let member = spool_records(&mut reader, id, spool)?;
        #[cfg(not(unix))]
        {
            drop(reader);
            staging.with_path(|root| {
                fs::remove_file(root.join(name)).map_err(|error| error.to_string())
            })?;
        }
        progress::stage(format!(
            "spooled {id}: {} unique records, {} record bytes",
            spool.len(),
            spool.total()
        ));
        Ok(member)
    })();
    scope.finish(
        &result
            .as_ref()
            .map(|_| operation_report(request))
            .map_err(Clone::clone),
    );
    result
}

fn build_staged(
    request: &BuildRequest,
    out: &std::path::Path,
    snapshot: SourceSnapshot,
    staging: &archive::OwnedStaging,
    assets: &AssetInputs,
) -> Result<BuildReport, String> {
    let level = snapshot.level.id.clone();
    let mut selected = request.clone();
    selected.project_level = Some(level.clone());
    selected.out = out.into();
    let rejected = if request.force {
        None
    } else {
        super::project_cache::seed(&request.out, &level, out).err()
    };
    let mut report = super::build_captured_member(
        &selected,
        assets,
        snapshot,
        super::CapturedOwner::Staging(staging),
    )?;
    if let Some(error) = rejected {
        report.warnings.push(format!(
            "Previous prepared cache for '{level}' was rejected: {error}"
        ));
    }
    Ok(report)
}

fn check_destination(
    output: &std::path::Path,
    id: &str,
    expected_index: Option<&str>,
) -> Result<(), String> {
    if let Some(expected) = expected_index {
        let (index, actual) = project::editor_package_index(output)
            .map_err(|error| format!("Cannot update the opened package: {error}"))?;
        if expected != actual || index.project.id != id {
            return Err("The opened package changed outside the editor; original retained. Reopen it before updating.".into());
        }
        return Ok(());
    }
    if output.extension().is_none_or(|e| e != "placesmap") {
        return Err("Project export requires a .placesmap output".into());
    }
    if output.symlink_metadata().is_ok() {
        let metadata = output.symlink_metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("Export refuses nonregular/symlink output".into());
        }
        let previous = project::inspect(output)?
            .ok_or("Export would overwrite an ordinary map; choose another filename")?;
        if previous.project.id != id {
            return Err("Export would overwrite another project; choose another filename".into());
        }
    }
    Ok(())
}

pub(super) fn package_entries(
    index: &project::ProjectPackage,
    blobs: ProjectSpool,
    temporary: &std::path::Path,
) -> Result<(Vec<archive::SpoolEntry>, String), String> {
    let index_bytes = serde_json::to_vec(index).map_err(|e| e.to_string())?;
    if u64::try_from(index_bytes.len()).unwrap_or(u64::MAX)
        > crate::engine::package::MAX_MANIFEST_BYTES
    {
        return Err("Project index exceeds 2 MiB".into());
    }
    let fingerprint = hash::sha256_hex(&index_bytes);
    let index_path = temporary.join("project.json");
    let mut index_file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&index_path)
        .map_err(|error| error.to_string())?;
    std::io::Write::write_all(&mut index_file, &index_bytes).map_err(|error| error.to_string())?;
    drop(index_file);
    let mut entries = blobs.into_entries();
    entries.push(archive::SpoolEntry {
        compressed: None,
        name: project::INDEX.into(),
        path: index_path,
        bytes: u64::try_from(index_bytes.len()).map_err(|error| error.to_string())?,
        sha256: fingerprint.clone(),
    });
    Ok((entries, fingerprint))
}

fn publish(
    request: &BuildRequest,
    index: &project::ProjectPackage,
    blobs: ProjectSpool,
    temporary: &std::path::Path,
    mut report: BuildReport,
    publish_check: impl Fn() -> Result<(), String>,
    started: std::time::Instant,
) -> Result<BuildReport, String> {
    let (entries, fingerprint) = package_entries(index, blobs, temporary)?;
    if request.compact {
        archive::write_project_archive_files_with_level_guarded(
            &request.out,
            entries,
            progress::check_cancelled,
            publish_check,
            19,
        )?;
    } else {
        archive::write_project_archive_files_guarded(
            &request.out,
            entries,
            progress::check_cancelled,
            publish_check,
        )?;
    }
    report.source = request.source.display().to_string();
    report.out = request.out.display().to_string();
    report.bytes = fs::metadata(&request.out).map_err(|e| e.to_string())?.len();
    report.fingerprint = fingerprint;
    report.variant_stats.clear();
    report.phases.clear();
    report.rebuilt = true;
    report.millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
    Ok(report)
}

/// Recovers editable sources through the same observed compiler job boundary.
/// # Errors
/// Returns malformed input, destination conflicts or cooperative cancellation.
pub fn recover(request: &BuildRequest) -> Result<BuildReport, String> {
    crate::engine::paths::configure_assets(&request.asset_root)?;
    let scope = progress::BuildScope::start(&request.source, Some("source recovery"));
    let result = project::recover(&request.source, &request.out, &progress::check_cancelled)
        .map(|()| operation_report(request));
    scope.finish(&result);
    result
}

pub(super) fn recover_for_editor(request: &BuildRequest) -> Result<BuildReport, String> {
    crate::engine::paths::configure_assets(&request.asset_root)?;
    let scope = progress::BuildScope::start(&request.source, Some("source recovery"));
    let result =
        project::recover_for_editor(&request.source, &request.out, &progress::check_cancelled).map(
            |fingerprint| {
                let mut report = operation_report(request);
                report.fingerprint = fingerprint;
                report
            },
        );
    scope.finish(&result);
    result
}

/// Validates supported source data without pretending a migration occurred.
/// # Errors
/// Returns unsupported schema, invalid source or cancellation errors.
pub fn check(request: &BuildRequest) -> Result<BuildReport, String> {
    crate::engine::paths::configure_assets(&request.asset_root)?;
    let scope = progress::BuildScope::start(&request.source, Some("project check"));
    let result = (|| {
        progress::stage("validating supported editable project data");
        let folder = ProjectFolder::open(&request.source)?;
        drop(project::snapshot(&folder, &progress::check_cancelled)?);
        Ok(operation_report(request))
    })();
    scope.finish(&result);
    result
}
