//! Complete project export. A member is planned once from the captured inputs.
//! Current records stay in the opened archive until a rewrite is necessary.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use crate::engine::package::{
    PackageReader, archive, hash,
    project::{self, CapturedMembers, SourceFiles},
};
use crate::engine::project::{ProjectFolder, ProjectLevel};

use super::project_spool::ProjectSpool;
use super::publication::ProjectInputs;
use super::{
    AssetInputs, BuildReport, BuildRequest, CacheDecision, build::MemberPlan, progress,
    record_phase,
};

/// Builds all levels, deduplicates records and atomically publishes one project package.
/// # Errors
/// Returns project/build errors, unsafe output conflicts or cancellation.
pub fn export(request: &BuildRequest) -> Result<BuildReport, String> {
    super::job::execute(
        request,
        super::job::Operation::Export {
            expected_index: None,
        },
        &progress::Context::default(),
    )
    .map_err(|error| error.to_string())
}

pub(super) fn export_with_expectation(
    request: &BuildRequest,
    expected_index: Option<&str>,
    context: &progress::Context,
) -> Result<BuildReport, String> {
    let started = Instant::now();
    super::job::check_assets(&request.asset_root)?;
    let assets = AssetInputs::read(crate::engine::paths::assets()?)?;
    let _asset_scope = assets.scope();
    progress::stage("validating complete project sources");
    if !super::project::is_project(&request.source) {
        return Err("Project export requires a project folder or manifest".into());
    }
    let (guard, members) =
        super::publication::Guard::capture(&request.source, &request.out, |_, _| true)?;
    let inputs = guard.project().ok_or("Expected captured project sources")?;
    let mut report = BuildReport::for_request(request);
    record_phase(&mut report.phases, "capture_project", started);
    let previous_started = Instant::now();
    let previous = Previous::open(request, inputs, expected_index)?;
    guard.check()?;
    record_phase(&mut report.phases, "project_destination", previous_started);
    let check = || {
        if let Some(expected) = expected_index {
            let (index, actual) =
                project::editor_package_index(&request.out, &progress::check_cancelled)?;
            if actual != expected || index.project.id != inputs.folder.manifest().id {
                return Err(opened_changed());
            }
        }
        guard.check_assets(&assets)
    };
    let mut staging = Staging::default();
    let export = Export {
        request,
        assets: &assets,
        inputs,
        staging: &mut staging,
        previous,
        prepared: BTreeMap::new(),
    };
    let result = export.run(context, members, report, check, started);
    staging.finish(result)
}

fn opened_changed() -> String {
    "The opened package changed outside the editor. Original retained. Reopen it before updating."
        .into()
}

struct Previous {
    reader: PackageReader<File>,
    index: project::ProjectPackage,
    fingerprint: String,
    sources_current: bool,
}

impl Previous {
    fn open(
        request: &BuildRequest,
        inputs: &ProjectInputs,
        expected_index: Option<&str>,
    ) -> Result<Option<Self>, String> {
        match request.out.symlink_metadata() {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {}
            Ok(_) => return Err("Export refuses nonregular/symlink output".into()),
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound && expected_index.is_none() =>
            {
                return Ok(None);
            }
            Err(error) => return Err(format!("Cannot check project export target: {error}")),
        }
        let (mut reader, previous) = PackageReader::new_indexed(archive::open_file(&request.out)?)
            .map_err(|error| format!("Cannot update project export: {error}"))?;
        let index =
            previous.ok_or("Export would overwrite an ordinary map, choose another filename")?;
        crate::engine::package::release::admit_places_version(&index.places_version)?;
        if index.project.id != inputs.folder.manifest().id {
            return Err("Export would overwrite another project, choose another filename".into());
        }
        let fingerprint = project::index_fingerprint(&mut reader)?;
        if expected_index.is_some_and(|expected| expected != fingerprint) {
            return Err(opened_changed());
        }
        let differences = super::verification::compare_project_sources(
            &mut reader,
            &index,
            &inputs.files,
            &mut BTreeMap::new(),
        )?;
        if let Some(corrupt) = differences
            .iter()
            .find(|difference| difference.is_corrupt())
        {
            return Err(corrupt.to_string());
        }
        let sources_current = differences.is_empty()
            && index.project == *inputs.folder.manifest()
            && index.places_version == crate::engine::package::release::PLACES_VERSION;
        Ok(Some(Self {
            reader,
            index,
            fingerprint,
            sources_current,
        }))
    }
}

/// Reserve disk only on a miss or a source-only change. Keep the owner even
/// when spool creation fails so its cleanup result always reaches the caller.
#[derive(Default)]
struct Staging {
    owner: Option<Rc<archive::OwnedStaging>>,
    records: Option<ProjectSpool>,
}

impl Staging {
    fn spool(&mut self, out: &Path) -> Result<(&archive::OwnedStaging, &mut ProjectSpool), String> {
        if self.owner.is_none() {
            self.owner = Some(Rc::new(archive::OwnedStaging::reserve(out)?));
        }
        let owner = self.owner.as_ref().ok_or("Missing project staging")?;
        owner.check()?;
        if self.records.is_none() {
            self.records = Some(ProjectSpool::new_owned(Rc::clone(owner))?);
        }
        Ok((owner, self.records.as_mut().ok_or("Missing project spool")?))
    }

    fn finish(self, result: Result<BuildReport, String>) -> Result<BuildReport, String> {
        if let Some(owner) = self.owner {
            finish_staging(result, &owner)
        } else {
            result
        }
    }
}

struct Export<'a> {
    request: &'a BuildRequest,
    inputs: &'a ProjectInputs,
    assets: &'a AssetInputs,
    staging: &'a mut Staging,
    previous: Option<Previous>,
    // An absent member here is a verified hit in the original archive.
    prepared: BTreeMap<String, project::ProjectMap>,
}

impl Export<'_> {
    fn run(
        mut self,
        context: &progress::Context,
        mut members: CapturedMembers,
        mut report: BuildReport,
        check: impl Fn() -> Result<(), String>,
        started: Instant,
    ) -> Result<BuildReport, String> {
        let request = self.request;
        let folder = &self.inputs.folder;
        for level in &folder.manifest().levels {
            progress::check_cancelled()?;
            let result = context.member(&request.source, &level.id, || {
                let _budget = crate::engine::resources::batch_member_scope();
                self.prepare(level, &mut members)
            });
            merge_member(
                &mut report,
                &level.id,
                result.map_err(|error| format!("{}: {error}", level.id))?,
            );
        }
        if self.prepared.is_empty()
            && let Some(previous) = &self.previous
            && previous.sources_current
        {
            progress::stage("confirming complete project reuse");
            check()?;
            report.fingerprint.clone_from(&previous.fingerprint);
            report.rebuilt = false;
            report.reuse_reason =
                "Complete project sources, level dependencies and all records verified".into();
            report.finish_package(&request.out, started);
            return Ok(report);
        }
        progress::stage("staging exact sources and reusable records");
        let staging_started = Instant::now();
        let index = self.assemble()?;
        drop(self.previous);
        record_phase(&mut report.phases, "stage_project_records", staging_started);
        let owner = self
            .staging
            .owner
            .as_ref()
            .ok_or("Missing export staging")?;
        let records = self
            .staging
            .records
            .take()
            .ok_or("Missing export records")?;
        progress::stage("checking source snapshot and publishing project");
        let guarded = || owner.with_path(|_| check());
        publish(request, &index, records, owner, report, guarded, started)
    }

    fn prepare(
        &mut self,
        level: &ProjectLevel,
        members: &mut CapturedMembers,
    ) -> Result<BuildReport, String> {
        let id = &level.id;
        let mut report = BuildReport::for_request(self.request);
        let plan = MemberPlan::resolve(
            self.inputs.member(Some(id), members)?,
            self.assets,
            self.request.compact,
            &mut report.warnings,
            &mut report.phases,
        )?;
        let integrity_started = Instant::now();
        let reuse = self.check_previous(&plan, &report.warnings);
        progress::check_cancelled()?;
        record_phase(
            &mut report.phases,
            "current_package_integrity",
            integrity_started,
        );
        let reason = match reuse {
            Ok(warnings) => {
                report.warnings.extend(warnings);
                report.cache_decisions.push(package_cache_hit(
                    "Verified current compressed member records reused",
                ));
                return Ok(report);
            }
            Err(reason) => reason,
        };
        let (owner, blobs) = self.staging.spool(&self.request.out)?;
        #[cfg(unix)]
        if !self.request.force && report.warnings.is_empty() {
            let sibling_started = Instant::now();
            let staged = super::project_cache::stage_current_sibling(
                &self.inputs.folder,
                level,
                &plan,
                owner,
            )?;
            record_phase(
                &mut report.phases,
                "final_build_sibling_integrity",
                sibling_started,
            );
            if let Some(mut sibling) = staged {
                let spool_started = Instant::now();
                owner.check()?;
                let member = spool_records(&mut sibling.reader, id, blobs)?;
                drop(self.prepared.insert(id.clone(), member));
                report.warnings.extend(sibling.warnings);
                report.cache_decisions.push(package_cache_hit(
                    "Verified current Final Build sibling reused",
                ));
                record_phase(
                    &mut report.phases,
                    "stage_compressed_records",
                    spool_started,
                );
                return Ok(report);
            }
        }
        report.cache_decisions.push(CacheDecision {
            stage: "package".into(),
            status: if self.request.force { "bypass" } else { "miss" }.into(),
            reasons: vec![reason],
        });
        let entries =
            super::build::prepare_entries(self.request, self.assets, plan, None, &mut report)?;
        let spool_started = Instant::now();
        progress::stage(format!(
            "streaming {id} prepared records to owned disk staging"
        ));
        let member = owner.with_path(|_| spool_prepared(id, entries, blobs))?;
        drop(self.prepared.insert(id.clone(), member));
        record_phase(&mut report.phases, "stage_prepared_records", spool_started);
        progress::stage(format!(
            "spooled {id}: {} unique records, {} record bytes",
            blobs.len(),
            blobs.total()
        ));
        Ok(report)
    }

    fn check_previous(
        &mut self,
        plan: &MemberPlan,
        warnings: &[String],
    ) -> Result<Vec<String>, String> {
        if self.request.force {
            return Err("Forced rebuild requested".into());
        }
        if !warnings.is_empty() {
            return Err("Dependency diagnostics require fresh preparation".into());
        }
        let previous = self.previous.as_mut().ok_or("No previous project export")?;
        let id = &plan.snapshot.level.id;
        progress::stage(format!("verifying current project member {id}"));
        previous
            .reader
            .with_project_member(&previous.index, id, |reader| {
                super::project_cache::verify_member(reader, &self.inputs.folder, plan)
            })
    }

    fn assemble(&mut self) -> Result<project::ProjectPackage, String> {
        let folder = &self.inputs.folder;
        let (_, blobs) = self.staging.spool(&self.request.out)?;
        let mut index = stage_project_index(folder, &self.inputs.files, blobs)?;
        for level in &folder.manifest().levels {
            progress::check_cancelled()?;
            let id = &level.id;
            let member = if let Some(member) = self.prepared.remove(id) {
                member
            } else {
                let previous = self
                    .previous
                    .as_mut()
                    .ok_or("Missing current project member")?;
                progress::stage(format!("copying verified records for {id}"));
                previous
                    .reader
                    .with_project_member(&previous.index, id, |reader| {
                        spool_records(reader, id, blobs)
                    })?
            };
            index.levels.push(member);
        }
        Ok(index)
    }
}

fn merge_member(report: &mut BuildReport, id: &str, member: BuildReport) {
    report.warnings.extend(
        member
            .warnings
            .into_iter()
            .map(|message| format!("{id}: {message}")),
    );
    report
        .cache_decisions
        .extend(member.cache_decisions.into_iter().map(|mut decision| {
            decision.stage = format!("{id}/{}", decision.stage);
            decision
        }));
    report
        .phases
        .extend(member.phases.into_iter().map(|mut timing| {
            timing.phase = format!("{id}/{}", timing.phase);
            timing
        }));
}

fn spool_prepared(
    id: &str,
    entries: Vec<archive::PendingEntry>,
    blobs: &mut ProjectSpool,
) -> Result<project::ProjectMap, String> {
    let mut records = BTreeMap::new();
    for entry in entries {
        progress::check_cancelled()?;
        let physical = blobs.add_prepared(&entry)?;
        drop(records.insert(entry.name, physical));
    }
    Ok(project::ProjectMap {
        id: id.into(),
        records,
    })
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
        let name = blobs.add_source(bytes)?;
        let _old = index.sources.insert(path.clone(), name);
    }
    Ok(index)
}

fn package_cache_hit(reason: &str) -> CacheDecision {
    CacheDecision {
        stage: "package".into(),
        status: "hit".into(),
        reasons: vec![reason.into()],
    }
}

fn finish_staging(
    result: Result<BuildReport, String>,
    staging: &archive::OwnedStaging,
) -> Result<BuildReport, String> {
    let cleanup = staging
        .cleanup()
        .inspect_err(|_| crate::engine::progress::cleanup_incomplete());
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

fn package_entries(
    index: &project::ProjectPackage,
    blobs: ProjectSpool,
    temporary: &archive::OwnedStaging,
) -> Result<(Vec<archive::SpoolEntry>, String), String> {
    let index_bytes = serde_json::to_vec(index).map_err(|e| e.to_string())?;
    if u64::try_from(index_bytes.len()).unwrap_or(u64::MAX)
        > crate::engine::package::MAX_MANIFEST_BYTES
    {
        return Err("Project index exceeds 2 MiB".into());
    }
    let fingerprint = hash::sha256_hex(&index_bytes);
    let index_path = temporary.path()?.join("project.json");
    let mut index_file = temporary.create_file(&index_path)?;
    std::io::Write::write_all(&mut index_file, &index_bytes).map_err(|error| error.to_string())?;
    temporary.seal(&index_path, &index_file)?;
    drop(index_file);
    let mut entries = blobs.into_entries();
    entries.push(archive::SpoolEntry {
        kind: archive::RecordKind::Metadata,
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
    temporary: &archive::OwnedStaging,
    mut report: BuildReport,
    publish_check: impl Fn() -> Result<(), String>,
    started: std::time::Instant,
) -> Result<BuildReport, String> {
    let publication_started = Instant::now();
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
    report.fingerprint = fingerprint;
    record_phase(
        &mut report.phases,
        "archive_compress_publish",
        publication_started,
    );
    report.finish_package(&request.out, started);
    Ok(report)
}

/// Recovers editable sources through the same observed compiler job boundary.
/// # Errors
/// Returns malformed input, destination conflicts or cooperative cancellation.
pub fn recover(request: &BuildRequest) -> Result<BuildReport, String> {
    super::job::check_assets(&request.asset_root)?;
    project::recover(&request.source, &request.out, &progress::check_cancelled)
        .map(|()| BuildReport::for_request(request))
}

pub(super) fn recover_for_editor(request: &BuildRequest) -> Result<BuildReport, String> {
    // Source-only recovery verifies the complete current package without
    // resolving models, audio or other playable installation dependencies.
    project::recover_for_editor(&request.source, &request.out, &progress::check_cancelled).map(
        |recovery| {
            let mut report = BuildReport::for_request(request);
            report.fingerprint = recovery.fingerprint;
            report.recovered = recovery.sources;
            report
        },
    )
}

/// Validates all editable project sources without publishing.
/// # Errors
/// Returns unsupported schema, invalid source or cancellation errors.
pub fn check(request: &BuildRequest) -> Result<BuildReport, String> {
    super::job::check_assets(&request.asset_root)?;
    let started = Instant::now();
    progress::stage("validating supported editable project data");
    let folder = ProjectFolder::open(&request.source)?;
    drop(project::snapshot(&folder, &progress::check_cancelled)?);
    let mut report = BuildReport::for_request(request);
    report.rebuilt = false;
    report.millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
    Ok(report)
}
