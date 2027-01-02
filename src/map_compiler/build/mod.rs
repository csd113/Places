//! Capture and resolve a member once, check reuse, then prepare and publish only on a miss.

mod capabilities;
mod dependencies;
mod entries;
mod identity;
mod reuse;
mod world;

pub use dependencies::{SceneAssets, scene_assets};
pub(super) use dependencies::{collect_dependencies, dependency_kind_name, resolve_hunt};
pub(super) use entries::{BlobMap, BlobRecord, insert_blob, insert_record, prepare_entries};
pub(super) use identity::{package_input_differences, read_build_inputs_from};
pub use world::prepare_navigation;

use super::{
    BuildPhase, BuildReport, BuildRequest, CacheDecision, progress, project, publication,
    record_phase,
};
use crate::engine::package::catalog_inputs::BuildInputs;
use crate::engine::package::manifest::PackageDependency;
use crate::map_compiler::asset_inputs::AssetInputs;
use crate::map_compiler::validation::admit_build_level;
use dependencies::validate_runtime_assets;
use identity::{build_inputs, fingerprint, package_fingerprint};
use reuse::reuse_current;
use std::time::Instant;

/// Prepared once from a bounded source capture. Cache checks borrow this plan;
/// only a real miss moves it into world preparation and storage.
pub(super) struct MemberPlan {
    pub(super) hunt: Option<std::sync::Arc<crate::engine::prop_hunt::Forms>>,
    pub(super) snapshot: project::SourceSnapshot,
    pub(super) dependencies: Vec<PackageDependency>,
    pub(super) inputs: BuildInputs,
    pub(super) fingerprint: String,
}

impl MemberPlan {
    pub(super) fn resolve(
        mut snapshot: project::SourceSnapshot,
        assets: &AssetInputs,
        compact: bool,
        warnings: &mut Vec<String>,
        phases: &mut Vec<BuildPhase>,
    ) -> Result<Self, String> {
        let started = Instant::now();
        progress::check_cancelled()?;
        let level = &mut snapshot.level;
        admit_build_level(level, assets.catalog())?;
        progress::stage("resolving assets and dependency identities");
        let dependencies = collect_dependencies(level, assets, warnings)?;
        let hunt = assets.with_prepared(|models, textures| {
            models.synchronize_dependencies(&dependencies);
            validate_runtime_assets(level, assets, models)?;
            resolve_hunt(level, assets, models, textures)
        })?;
        record_phase(phases, "load_validate_prepare_dependencies", started);
        let tool_started = Instant::now();
        progress::stage("hashing compiler identity");
        let inputs = build_inputs(level, assets, &snapshot.source_hash, compact)?;
        record_phase(phases, "compiler_tool_identity", tool_started);
        let phase_started = Instant::now();
        let fingerprint =
            package_fingerprint(&fingerprint(&snapshot.source_hash, &dependencies), &inputs)?;
        record_phase(phases, "fingerprints", phase_started);
        Ok(Self {
            hunt,
            snapshot,
            dependencies,
            inputs,
            fingerprint,
        })
    }
}

pub(super) fn build_inner(
    request: &BuildRequest,
    assets: &AssetInputs,
) -> Result<BuildReport, String> {
    progress::check_cancelled()?;
    let started = Instant::now();
    if request.workers == 0 {
        return Err("--workers must be at least 1".to_string());
    }
    let _asset_scope = assets.scope();
    let (guard, mut members) =
        publication::Guard::capture(&request.source, &request.out, |manifest, id| {
            id == request
                .project_level
                .as_deref()
                .unwrap_or(&manifest.entry_level)
        })?;
    let snapshot = guard.member(request.project_level.as_deref(), &mut members)?;
    publication::check_map_destination(&request.out, &snapshot.level.id, &snapshot.package_id)?;
    guard.check()?;
    let mut report = BuildReport::for_request(request);
    record_phase(&mut report.phases, "capture_source", started);
    let plan = MemberPlan::resolve(
        snapshot,
        assets,
        request.compact,
        &mut report.warnings,
        &mut report.phases,
    )?;
    let integrity_started = Instant::now();
    progress::stage("checking current package integrity");
    let current = if request.force {
        Err(vec!["forced rebuild requested".to_string()])
    } else {
        reuse_current(&request.out, &plan)
    };
    record_phase(
        &mut report.phases,
        "current_package_integrity",
        integrity_started,
    );
    report.fingerprint.clone_from(&plan.fingerprint);
    match current {
        Ok(reason) => {
            guard.check_assets(assets)?;
            report.cache_decisions.push(CacheDecision {
                stage: "package".to_string(),
                status: "hit".to_string(),
                reasons: vec![reason.clone()],
            });
            report.rebuilt = false;
            report.reuse_reason = reason;
        }
        Err(reasons) => {
            report.cache_decisions.push(CacheDecision {
                stage: "package".to_string(),
                status: if request.force { "bypass" } else { "miss" }.to_string(),
                reasons,
            });
            let exported = guard
                .project()
                .map(|inputs| project::exported_cache(&inputs.folder));
            let entries = prepare_entries(request, assets, plan, exported.as_deref(), &mut report)?;
            let publication_started = Instant::now();
            progress::check_cancelled()?;
            progress::stage("compressing and publishing archive");
            crate::engine::package::archive::write_archive_with_level_guarded(
                &request.out,
                entries,
                progress::check_cancelled,
                || guard.check_assets(assets),
                if request.compact { 19 } else { 6 },
            )?;
            record_phase(
                &mut report.phases,
                "archive_compress_publish",
                publication_started,
            );
        }
    }
    report.finish_package(&request.out, started);
    Ok(report)
}
