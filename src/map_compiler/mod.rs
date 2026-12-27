//! The offline map compiler.
//!
//! Map Compiler owns the source-to-package pipeline and its command-line
//! application. The editor is its visual interface. The player loads the resulting records;
//! source preparation stays here. All three applications share the record layouts.
//!
//! What a build does, in order:
//!
//! 1. Read and validate the authoring source, then run the semantic authoring
//!    preparation (`prepare_level`: fixture alignment, decal snapping,
//!    automatic baseboards). The result is the *semantics* record the package
//!    carries; the player never repeats this step.
//! 2. Resolve the level's logical materials and the content dependencies it
//!    names (placed and runtime-template models, surface and fixture textures), with SHA-256
//!    identities.
//! 3. Prepare one geometric world with surface frames, fixture placement,
//!    reusable prop streams, static collision and navigation.
//! 4. Assemble the manifest and publish the archive atomically. A failed build
//!    leaves the previous package untouched.
//!
//! Developer rebuild identity is the `compiler_fingerprint`: source bytes,
//! dependency identities, record versions and compiler preparation code.
//! It controls reuse. The player validates the actual records.

mod application;
mod asset_inputs;
pub mod distribution;
pub mod events;
pub mod geometry_check;
pub mod navigation;
mod navigation_cache;
mod package_debug;
pub mod progress;
pub mod project;
mod project_cache;
mod project_spool;
mod publication;
pub mod source;
mod storage;
/// Compatibility path for the shared attachment validator.
pub mod trim {
    pub use crate::engine::level::trim::validate_attachments;
}
mod verification;

pub use application::run;
pub use source::prepare_level;
pub use verification::{
    ProjectVerifyReport, SourceDifference, verify, verify_project, verify_selected,
};

use asset_inputs::AssetInputs;
use storage::factor_prepared_props;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::engine::level::LevelDef;
use crate::engine::materials::{MaterialTable, TextureCache};
use crate::engine::package::archive::PendingEntry;
use crate::engine::package::collision::{CompiledCollision, write_collision};
use crate::engine::package::hash::sha256_hex;
use crate::engine::package::manifest::{
    DependencyKind, Manifest, PackageDependency, PackageEntry, WorldEntries,
};
use crate::engine::package::mesh::write_mesh;
use crate::engine::package::props::{PropsEncodingStats, write_props_with_stats};
use crate::engine::package::world::{self, read_manifest};
use crate::engine::package::{FORMAT_VERSION, PACKAGE_EXTENSION};
use crate::engine::render::{GEOMETRY_REVISION, prepare_compiled_level_geometry};

/// The compiler's product identity, for `created_by`.
pub const COMPILER_NAME: &str = concat!("places-map-compiler ", env!("CARGO_PKG_VERSION"));

/// Shared maximum CPU allocation for one offline compiler process.
pub const MAX_WORKERS: usize = 12;

/// One map build request.
#[derive(Clone, Debug)]
pub struct BuildRequest {
    /// Standalone authoring JSON, project directory or `places.project.json`.
    pub source: PathBuf,
    /// Exact project level ID; omitted selects the manifest's entry level.
    /// Standalone JSON sources require `None`.
    pub project_level: Option<String>,
    /// Output package path.
    pub out: PathBuf,
    /// Asset root holding `catalog.json` and the asset tree.
    pub asset_root: PathBuf,
    /// Shared CPU budget; `1` selects serial execution, capped at [`MAX_WORKERS`].
    pub workers: usize,
    /// Rebuild even when the fingerprint matches.
    pub force: bool,
    /// Spend more encoding time on a lossless final-delivery archive.
    pub compact: bool,
}

/// What one build did.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildReport {
    /// Source path.
    pub source: String,
    /// Output package path.
    pub out: String,
    /// True when the output was (re)written.
    pub rebuilt: bool,
    /// Why a matching package was reused.
    pub reuse_reason: String,
    /// Package size in bytes.
    pub bytes: u64,
    /// Wall-clock build time in milliseconds.
    pub millis: f64,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
    /// Developer rebuild fingerprint.
    pub fingerprint: String,
    /// Timings for major pipeline phases.
    #[serde(default)]
    pub phases: Vec<BuildPhase>,
    /// Validated cache decisions, with actionable input or integrity reasons.
    #[serde(default)]
    pub cache_decisions: Vec<CacheDecision>,
}

/// A hit, miss or explicit bypass of one existing compiler cache stage.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheDecision {
    /// Package or navigation preparation.
    pub stage: String,
    /// `hit`, `miss` or `bypass`.
    pub status: String,
    /// Inputs or validation results responsible for this decision.
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BuildInputs {
    revision: u32,
    source_sha256: String,
    catalog_sha256: String,
    #[serde(default)]
    catalog_inputs: Option<crate::engine::package::catalog_inputs::CatalogInputs>,
    #[serde(default)]
    compiler_code_sha256: Option<String>,
    tool_sha256: String,
    #[serde(default)]
    compact: bool,
}

const BUILD_INPUTS_ENTRY: &str = "build-inputs.json";

/// Wall time of one compiler phase, excluding phases it does not invoke.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BuildPhase {
    /// Stage name.
    pub phase: String,
    /// Elapsed wall time in milliseconds.
    pub millis: f64,
}

fn record_phase(phases: &mut Vec<BuildPhase>, phase: impl Into<String>, started: Instant) {
    let phase_name = phase.into();
    let millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
    crate::engine::logging::info(format_args!(
        "[compiler-timing] phase={phase_name} millis={millis:.3}"
    ));
    phases.push(BuildPhase {
        phase: phase_name,
        millis,
    });
}

/// A validation report for one package.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValidationReport {
    /// Package path.
    pub package: String,
    /// Level id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Package format version.
    pub format_version: u32,
    /// Archive entries checked.
    pub entries: usize,
    /// Total uncompressed record bytes.
    pub bytes: u64,
    /// Dependencies checked.
    pub dependencies: usize,
    /// True when every declared dependency exists with its recorded size.
    pub dependencies_intact: bool,
    /// Developer fingerprint stored in the package.
    pub fingerprint: String,
    /// Non-fatal notes.
    pub warnings: Vec<String>,
}

/// Why a package is (not) current with a source.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VerifyReport {
    /// Selected member, including non-entry project levels.
    pub id: String,
    /// Source path.
    pub source: String,
    /// Package path.
    pub package: String,
    /// Package fingerprint.
    pub package_fingerprint: String,
    /// Fingerprint the source and assets would produce now.
    pub current_fingerprint: String,
    /// True when they match.
    pub current: bool,
    /// Input differences that made the build stale.
    pub differences: Vec<String>,
    /// Every declared payload passed integrity validation. Resource drift is
    /// reported separately among input differences.
    pub integrity_valid: bool,
    /// Stable state for editor admission: current, rebuild, invalid.
    pub status: String,
}

/// Builds one map package, reusing a current package unless `force`.
///
/// # Errors
///
/// Returns an error when the source cannot be read or validated, the asset root
/// or catalog is missing, any preparation step fails, a record cannot be
/// encoded, or the archive cannot be published. A failed build never replaces
/// an existing package.
pub fn build(request: &BuildRequest) -> Result<BuildReport, String> {
    build_with_catalog_cache(request, &mut asset_inputs::CatalogCache::default())
}

fn build_with_catalog_cache(
    request: &BuildRequest,
    catalog_cache: &mut asset_inputs::CatalogCache,
) -> Result<BuildReport, String> {
    // Direct editor/API builds must use the same resource tree as fixture and
    // renderer consumers, just as compiler CLI builds do.
    crate::engine::paths::configure_assets(&request.asset_root)?;
    let scope = progress::BuildScope::start(&request.source, request.project_level.as_deref());
    let result = crate::engine::paths::assets()
        .and_then(|root| AssetInputs::read_cached(root, catalog_cache))
        .and_then(|assets| build_inner(request, &assets, None));
    scope.finish(&result);
    result
}

fn build_captured_member(
    request: &BuildRequest,
    assets: &AssetInputs,
    snapshot: project::SourceSnapshot,
    owner: CapturedOwner<'_>,
) -> Result<BuildReport, String> {
    let scope = progress::BuildScope::start(&request.source, request.project_level.as_deref());
    let result = build_inner(request, assets, Some((snapshot, owner)));
    scope.finish(&result);
    result
}

// Private staged outputs depend on the outer export's live-input guard.
#[derive(Clone, Copy)]
enum CapturedOwner<'a> {
    Staging(&'a crate::engine::package::archive::OwnedStaging),
    Project(&'a publication::ProjectInputs),
}

enum BuildPublication<'a> {
    Live(publication::Guard),
    Captured(publication::Destination, CapturedOwner<'a>),
}

impl BuildPublication<'_> {
    fn check(&self) -> Result<(), String> {
        match self {
            Self::Live(guard) => guard.check(),
            Self::Captured(destination, CapturedOwner::Staging(staging)) => {
                staging.with_path(|_| destination.check())
            }
            Self::Captured(destination, CapturedOwner::Project(inputs)) => {
                destination.check()?;
                inputs.check()
            }
        }
    }

    fn check_assets(&self, assets: &AssetInputs) -> Result<(), String> {
        if !matches!(self, Self::Captured(_, CapturedOwner::Staging(_))) {
            assets.check()?;
        }
        self.check()?;
        assets.check_reads()
    }

    fn project(&self) -> Option<&publication::ProjectInputs> {
        match self {
            Self::Live(guard) => guard.project(),
            Self::Captured(_, CapturedOwner::Staging(_)) => None,
            Self::Captured(_, CapturedOwner::Project(inputs)) => Some(inputs),
        }
    }
}

#[expect(clippy::too_many_lines, reason = "one cohesive build pipeline")]
fn build_inner(
    request: &BuildRequest,
    asset_inputs: &AssetInputs,
    captured: Option<(project::SourceSnapshot, CapturedOwner<'_>)>,
) -> Result<BuildReport, String> {
    progress::check_cancelled()?;
    let started = Instant::now();
    let mut phases = Vec::new();
    if request.workers == 0 {
        return Err("--workers must be at least 1".to_string());
    }
    let mut warnings = Vec::new();

    let _asset_scope = asset_inputs.scope();
    let (snapshot, publication) = if let Some((snapshot, owner)) = captured {
        let destination = publication::Destination::new(&request.out)?;
        if let CapturedOwner::Project(inputs) = owner {
            destination.protect_project(inputs)?;
        }
        (snapshot, BuildPublication::Captured(destination, owner))
    } else {
        let (guard, mut members) =
            publication::Guard::capture(&request.source, &request.out, |manifest, id| {
                id == request
                    .project_level
                    .as_deref()
                    .unwrap_or(&manifest.entry_level)
            })?;
        let snapshot = guard.member(request.project_level.as_deref(), &mut members)?;
        (snapshot, BuildPublication::Live(guard))
    };
    publication::check_map_destination(&request.out, &snapshot.level.id, &snapshot.package_id)?;
    publication.check()?;
    let mut level = snapshot.level;
    let catalog = asset_inputs.catalog();
    admit_build_level(&mut level, catalog)?;
    let source_hash = snapshot.source_hash;
    let asset_root = asset_inputs.root();
    let mut assets = crate::engine::props::PropAssets::with_root(asset_root);
    let check_publication = || publication.check_assets(asset_inputs);
    let exported_cache = publication
        .project()
        .map(|inputs| project::exported_cache(&inputs.folder));

    progress::stage("resolving assets and dependency identities");
    let dependencies = collect_dependencies(&level, asset_inputs, &mut warnings)?;
    validate_appearance_textures(&level, catalog, asset_root)?;
    record_phase(&mut phases, "load_validate_prepare_dependencies", started);
    let tool_started = Instant::now();
    progress::stage("hashing compiler identity");
    let build_inputs = build_inputs(&level, asset_inputs, &source_hash, request.compact)?;
    record_phase(&mut phases, "compiler_tool_identity", tool_started);
    let phase_started = Instant::now();
    let fingerprint = package_fingerprint(&fingerprint(&source_hash, &dependencies), &build_inputs);
    record_phase(&mut phases, "fingerprints", phase_started);
    let integrity_started = Instant::now();
    progress::stage("checking current package integrity");

    let mut cache_decisions = Vec::new();
    let current = if request.force {
        Err(vec!["forced rebuild requested".to_string()])
    } else {
        reuse_current(
            &request.out,
            &fingerprint,
            &build_inputs,
            &dependencies,
            (&snapshot.package_id, snapshot.package_version),
            &level,
        )
    };
    if let Ok(reason) = current.as_ref() {
        check_publication()?;
        cache_decisions.push(CacheDecision {
            stage: "package".to_string(),
            status: "hit".to_string(),
            reasons: vec![reason.clone()],
        });
        record_phase(&mut phases, "current_package_integrity", integrity_started);
        return Ok(BuildReport {
            source: request.source.display().to_string(),
            out: request.out.display().to_string(),
            rebuilt: false,
            reuse_reason: reason.clone(),
            bytes: std::fs::metadata(&request.out).map_or(0, |metadata| metadata.len()),
            millis: started.elapsed().as_secs_f64() * 1000.0,
            warnings,
            fingerprint,
            phases,
            cache_decisions,
        });
    }
    if let Err(reasons) = current {
        cache_decisions.push(CacheDecision {
            stage: "package".to_string(),
            status: if request.force { "bypass" } else { "miss" }.to_string(),
            reasons,
        });
    }
    record_phase(&mut phases, "current_package_integrity", integrity_started);
    let semantics_started = Instant::now();

    // Canonical bytes: the semantic record is part of the package's identity
    // and two builds of the same content must publish identical archives.
    let semantics = crate::engine::canonical_json::canonical_json_bytes(&level)
        .map_err(|error| format!("could not serialize semantics: {error}"))?;
    record_phase(&mut phases, "semantics", semantics_started);
    let mut blobs: BlobMap = BTreeMap::new();
    let navigation_started = Instant::now();
    progress::check_cancelled()?;
    progress::stage("preparing navigation and collision inputs");
    let (navigation_bytes, _navigation_report, navigation_inputs, navigation_collision) =
        navigation_cache::prepare(
            request,
            exported_cache.as_deref(),
            &level,
            &mut warnings,
            &mut cache_decisions,
        )?;
    // Optional cache diagnostics must not make an otherwise valid large map
    // exceed the compiler-metadata record limit.
    if navigation_cache::fits_provenance_record(navigation_inputs.len()) {
        drop(insert_plain_blob(
            &mut blobs,
            navigation_cache::ENTRY,
            navigation_inputs,
            "compiler-inputs",
        ));
    }
    let navigation_name = insert_blob(&mut blobs, navigation_bytes, ".navigation", "navigation");
    record_phase(
        &mut phases,
        "navigation_collision_inputs",
        navigation_started,
    );
    progress::check_cancelled()?;
    progress::stage("preparing geometry and fixture placement");
    let geometry_started = Instant::now();
    let materials = resolve_build_materials(&level, catalog, asset_root)?;
    let build = prepare_compiled_level_geometry(&level, catalog, &mut assets, &materials)?;
    record_phase(&mut phases, "geometry", geometry_started);
    progress::check_cancelled()?;
    progress::stage("encoding world records");
    let encoding_started = Instant::now();
    let mesh = insert_blob(&mut blobs, write_mesh(&build.mesh)?, ".mesh", "mesh");
    let (props_bytes, stats) = write_props_with_stats(&build.batches)?;
    let props = insert_blob(&mut blobs, props_bytes, ".props", "props");
    let collision = insert_blob(
        &mut blobs,
        write_collision(&navigation_collision)?,
        ".collision",
        "collision",
    );
    let mut world = WorldEntries {
        mesh,
        props,
        collision,
        navigation: navigation_name,
    };
    report_record_storage(&world, &blobs, stats);
    drop(build);
    drop(materials);
    record_phase(&mut phases, "encode_records", encoding_started);
    if std::env::var_os("PLACES_COMPILER_MEMORY").is_some() {
        let asset_stats = assets.stats();
        crate::engine::logging::info(format_args!(
            "[compiler-memory] stage=build_assets_released model_geometry_skin_bytes={} model_texture_bytes={} encoded_input_bytes={}",
            asset_stats.geometry_and_skin_bytes,
            asset_stats.texture_bytes,
            asset_stats.encoded_input_bytes,
        ));
    }
    drop(assets);

    let sharing_started = Instant::now();
    progress::check_cancelled()?;
    progress::stage("sharing prepared prop records");
    factor_prepared_props(&mut world, &mut blobs, &request.out, request.compact)?;
    profile_blobs("factored_records", &blobs);
    record_phase(&mut phases, "share_prepared_props", sharing_started);

    let manifest_started = Instant::now();
    progress::stage("hashing records and validating manifest");
    let input_bytes = crate::engine::canonical_json::canonical_json_bytes(&build_inputs)
        .map_err(|error| format!("could not serialize compiler input provenance: {error}"))?;
    drop(insert_plain_blob(
        &mut blobs,
        BUILD_INPUTS_ENTRY,
        input_bytes,
        "compiler-inputs",
    ));
    let mut entries: Vec<PendingEntry> = Vec::with_capacity(blobs.len().saturating_add(2));
    let mut package_entries: Vec<PackageEntry> = Vec::with_capacity(blobs.len().saturating_add(2));
    for (name, record) in blobs {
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
        sha256: sha256_hex(&semantics),
    });
    entries.push(PendingEntry {
        name: "semantics.json".to_string(),
        bytes: semantics,
    });

    let mut required = vec![
        "zip-zstd-v1".to_string(),
        "geometry".to_string(),
        "props".to_string(),
        "collision".to_string(),
        "navigation".to_string(),
    ];
    if level.stairs.iter().any(|stair| stair.reverse) {
        required.push("reverse-stairs-v1".into());
    }
    if crate::engine::escalator::requires_fit_capability(&level) {
        required.push(crate::engine::escalator::CAPABILITY.into());
    }
    if level.encounter.is_some() || level.spawn_points.iter().any(|p| p.zone.is_some()) {
        required.push("encounter-v1".into());
    }
    if level
        .encounter
        .as_ref()
        .is_some_and(|e| e.companion_count > 1)
    {
        required.push("encounter-groups-v1".into());
    }
    if level.game_mode.is_some() {
        required.push("game-modes-v1".into());
    }
    if crate::engine::level::zombie_horde::enabled(&level) {
        required.push(crate::engine::level::zombie_horde::RUNTIME_CAPABILITY.into());
    }
    if crate::engine::level::zombie_horde::requires_economy(&level) {
        required.push(crate::engine::level::zombie_horde::ECONOMY_CAPABILITY.into());
    }
    if crate::engine::level::zombie_horde::requires_progression(&level) {
        required.push(crate::engine::level::zombie_horde::PROGRESSION_CAPABILITY.into());
    }
    if level.tools.crowbar {
        required.push("player-tools-v1".into());
    }
    if crate::engine::entities::npc_pistol::required(&level) {
        required.push(crate::engine::rules::pistol::CAPABILITY.into());
    }
    if level.requires_entity_health_rules() {
        required.push("entity-health-rules-v1".into());
    }
    if level
        .sequences
        .iter()
        .any(|sequence| sequence.cinematic.is_some())
    {
        required.push("live-cinematics-v1".to_string());
    }
    if level.saving
        || !level.script_sources.is_empty()
        || crate::engine::loader::validation_has_checkpoints(&level)
    {
        required.push("gameplay-checkpoints-v1".to_string());
    }
    if !level.script_sources.is_empty() {
        required.push("luau-v1".to_string());
        required.push("campaign-progress-v1".to_string());
        // Match the existing conservative host-API policy: a new scripted
        // package needs this player even when a dynamic call is not visible
        // through source text (aliases and computed table access are legal).
        required.push("campaign-reset-v1".to_string());
        required.push("world-observations-v1".to_string());
    }
    // New host calls and reveal-only semantics must not silently disappear
    // in an older player which understands the original Luau snapshot format.
    if !level.script_sources.is_empty()
        || level.props.iter().any(|prop| prop.components.iter().any(|component| {
            matches!(component, crate::engine::level::ComponentDef::LightResponse(response) if response.reveal_only)
        }))
        || level.spawn_templates.iter().any(|template| template.components.iter().any(|component| {
            matches!(component, crate::engine::level::ComponentDef::LightResponse(response) if response.reveal_only)
        }))
    {
        required.push("scene-actions-v1".to_string());
    }
    if !level.script_sources.is_empty()
        || level.props.iter().any(|prop| {
            prop.components
                .iter()
                .any(|component| matches!(component, crate::engine::level::ComponentDef::Carry(_)))
        })
        || level.spawn_templates.iter().any(|template| {
            template
                .components
                .iter()
                .any(|component| matches!(component, crate::engine::level::ComponentDef::Carry(_)))
        })
    {
        required.push("carry-assemblies-v1".to_string());
        if !level.script_sources.is_empty() {
            required.push("script-animation-v1".to_string());
        }
    }
    storage::declare_prop_storage(
        &mut required,
        entries
            .iter()
            .find(|entry| entry.name.ends_with(".props.recipe"))
            .map(|entry| entry.bytes.as_slice()),
    )?;
    if level
        .ceiling_lights
        .iter()
        .any(|fixture| fixture.switch_group.is_some())
    {
        required.push("light-circuits-v1".to_string());
    }
    if !level.elevators.is_empty() {
        required.push("elevators-v1".into());
    }
    if !level.transitions.is_empty() {
        required.push("project-transitions-v1".into());
    }
    if crate::engine::entities::logic::required(&level) {
        required.push(crate::engine::entities::logic::CAPABILITY.into());
    }
    if level
        .global_illuminators
        .iter()
        .any(|light| light.visual.is_some())
    {
        required.push("celestial-visuals-v1".into());
    }
    if level.has_character_textures() {
        required.push("character-textures-v1".into());
    }
    if level.has_mannequin_pins() {
        required.push("miniature-pins-v1".into());
    }
    if level.has_shadow_only_entities() {
        required.push("shadow-only-v1".into());
    }
    if level
        .volumes
        .iter()
        .any(|volume| volume.item_receipt != crate::engine::level::ItemReceiptDef::Overlap)
    {
        required.push("item-receipts-v1".into());
    }
    if !level.acoustic_materials.is_empty()
        || level
            .rooms
            .iter()
            .any(|room| room.acoustics != crate::engine::audio::acoustics::RoomAcoustics::default())
    {
        required.push("material-acoustics-v1".into());
    }
    if !level.water.is_empty() {
        required.push("water-motion-v1".into());
    }
    if level.props.iter().any(|prop| prop.animated_door.is_some()) {
        required.push("animated-door-v1".into());
        required.push("animated-door-actions-v1".into());
    }
    if crate::engine::electrical_panel::present(&level) {
        required.push(crate::engine::electrical_panel::CAPABILITY.into());
    }
    if level.props.iter().any(|prop| {
        prop.tall_guest
            .as_ref()
            .is_some_and(|guest| !guest.prey_targets.is_empty())
            || prop
                .feltling
                .as_ref()
                .is_some_and(|prey| prey.mode == crate::engine::feltling::Mode::Flee)
    }) {
        required.push("whole-prey-v1".into());
    }
    if level.props.iter().any(|prop| prop.tall_guest.is_some()) {
        required.push("tall-guest-v1".into());
    }
    if level.props.iter().any(|prop| prop.feltling.is_some()) {
        required.push("feltling-v1".into());
    }
    if crate::engine::ai::authoring::level_requires_shared_ai(&level) {
        required.push("shared-ai-v1".into());
    }
    let manifest = Manifest {
        schema: crate::engine::package::PACKAGE_SCHEMA.to_string(),
        package_format: FORMAT_VERSION,
        id: level.id.clone(),
        package_id: snapshot.package_id,
        package_version: snapshot.package_version,
        places_version: crate::engine::package::release::PLACES_VERSION.into(),
        name: level.name.clone(),
        author: level.author.clone(),
        presentation: level.presentation,
        created_by: COMPILER_NAME.to_string(),
        compiler_fingerprint: fingerprint.clone(),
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
    record_phase(&mut phases, "record_hashes_manifest", manifest_started);
    let publication_started = Instant::now();
    progress::check_cancelled()?;
    progress::stage("compressing and publishing archive");
    crate::engine::package::archive::write_archive_with_level_guarded(
        &request.out,
        entries,
        progress::check_cancelled,
        check_publication,
        if request.compact { 19 } else { 6 },
    )?;
    record_phase(&mut phases, "archive_compress_publish", publication_started);
    let bytes = std::fs::metadata(&request.out).map_or(0, |metadata| metadata.len());
    Ok(BuildReport {
        source: request.source.display().to_string(),
        out: request.out.display().to_string(),
        rebuilt: true,
        reuse_reason: String::new(),
        bytes,
        millis: started.elapsed().as_secs_f64() * 1000.0,
        warnings,
        fingerprint,
        phases,
        cache_decisions,
    })
}

fn admit_build_level(
    level: &mut LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
) -> Result<(), String> {
    crate::engine::level::zombie_horde::validate_playable(level)?;
    prepare_level(level, catalog.assets(), None);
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

fn build_inputs(
    level: &LevelDef,
    assets: &AssetInputs,
    source_hash: &str,
    compact: bool,
) -> Result<BuildInputs, String> {
    Ok(BuildInputs {
        revision: 2,
        catalog_inputs: Some(assets.catalog_inputs(level)),
        compiler_code_sha256: Some(env!("PLACES_COMPILER_CODE_SHA256").into()),
        source_sha256: source_hash.into(),
        catalog_sha256: assets.catalog_hash().into(),
        tool_sha256: compiler_tool_sha256()?.into(),
        compact,
    })
}

/// Builds every `*.json` source in one directory into sibling packages.
///
/// Structural failures are reported per source, so one broken map never blocks
/// an independent conversion.
///
/// # Errors
///
/// Returns an error only when the directory cannot be read.
pub type CollectionBuildResult = Result<BuildReport, (String, String)>;

/// # Errors
///
/// Returns an error only when the directory cannot be read; per-source failures
/// are returned inside the result list.
pub fn build_collection(
    directory: &Path,
    asset_root: &Path,
    workers: usize,
    force: bool,
) -> Result<Vec<CollectionBuildResult>, String> {
    let mut sources: Vec<PathBuf> = std::fs::read_dir(directory)
        .map_err(|error| format!("could not read {}: {error}", directory.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    sources.sort();
    let mut results = Vec::with_capacity(sources.len());
    let mut catalog_cache = asset_inputs::CatalogCache::default();
    for source in sources {
        progress::check_cancelled()?;
        let request = BuildRequest {
            source: source.clone(),
            project_level: None,
            out: package_path_for(&source),
            asset_root: asset_root.to_path_buf(),
            workers,
            force,
            compact: false,
        };
        results.push(
            build_with_catalog_cache(&request, &mut catalog_cache)
                .map_err(|error| (source.display().to_string(), error)),
        );
    }
    Ok(results)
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
    drop(level);
    world::prepared::inspect(&mut reader, manifest)?;
    let mut checked = prepared_records(manifest);
    let _inserted = checked.insert("semantics.json");
    let bytes = verify_remaining_entries(&mut reader, manifest, &checked)?;
    check_dependencies(manifest, &mut warnings);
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

/// The output path a source compiles to by default: the sibling `.placesmap`.
#[must_use]
pub fn package_path_for(source: &Path) -> PathBuf {
    source.with_extension(PACKAGE_EXTENSION)
}

/// Resolves the asset root for a compiler run.
///
/// # Errors
///
/// Returns an error when no candidate root holds a `catalog.json`.
pub fn resolve_asset_root(explicit: Option<&Path>) -> Result<PathBuf, String> {
    crate::engine::paths::PathConfig::from_env()?.resolve_assets(explicit)
}

fn resolve_build_materials(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    asset_root: &Path,
) -> Result<MaterialTable, String> {
    let materials = crate::engine::materials::resolve_materials(
        level,
        catalog.assets(),
        None,
        Some(asset_root),
        &mut TextureCache::new(),
    )?;
    crate::engine::materials::check_texture_budget(&materials)
        .map_err(|error| format!("level `{}`: {error}", level.id))?;
    Ok(materials)
}

fn open_package(
    path: &Path,
) -> Result<crate::engine::package::PackageReader<std::fs::File>, String> {
    let file = crate::engine::package::archive::open_file(path)?;
    crate::engine::package::PackageReader::new(file).map_err(|error| error.to_string())
}

/// Reads one declared entry and verifies both its manifest hash and, for a
/// content-addressed blob, the hash embedded in its name.
fn read_declared_entry<R: std::io::Read + std::io::Seek>(
    reader: &mut crate::engine::package::PackageReader<R>,
    entry: &PackageEntry,
) -> Result<Vec<u8>, String> {
    let bytes = reader.read_entry(&entry.name, entry.read_limit())?;
    check_declared_hash(entry, &sha256_hex(&bytes))?;
    Ok(bytes)
}

fn check_declared_hash(entry: &PackageEntry, actual: &str) -> Result<(), String> {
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

/// One prepared record with its exact byte and manifest identities.
struct BlobRecord {
    bytes: Vec<u8>,
    role: String,
    sha256: String,
}

/// Prepared records keyed by their content-addressed blob name.
type BlobMap = BTreeMap<String, BlobRecord>;

fn profile_blobs(stage: &str, blobs: &BlobMap) {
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

fn report_record_storage(entries: &WorldEntries, blobs: &BlobMap, props: PropsEncodingStats) {
    let size = |name: &str| blobs.get(name).map_or(0, |record| record.bytes.len());
    let unique_bytes = blobs.values().fold(0_usize, |sum, record| {
        sum.saturating_add(record.bytes.len())
    });
    crate::engine::logging::info(format_args!(
        "[compile-storage] mesh_bytes={} props_bytes={} collision_bytes={} navigation_bytes={} prop_input_slots={} prop_stored_slots={} prop_duplicate_slots={} unique_record_bytes={}",
        size(&entries.mesh),
        size(&entries.props),
        size(&entries.collision),
        size(&entries.navigation),
        props.input_vertex_slots,
        props.stored_vertex_slots,
        props.duplicate_slots,
        unique_bytes,
    ));
}

fn insert_blob(
    blobs: &mut BlobMap,
    bytes: Vec<u8>,
    suffix: &str,
    role: impl Into<String>,
) -> String {
    let sha256 = sha256_hex(&bytes);
    insert_record(
        blobs,
        format!("blobs/{sha256}{suffix}"),
        bytes,
        role,
        sha256,
    )
}

fn insert_plain_blob(
    blobs: &mut BlobMap,
    name: impl Into<String>,
    bytes: Vec<u8>,
    role: impl Into<String>,
) -> String {
    let sha256 = sha256_hex(&bytes);
    insert_record(blobs, name.into(), bytes, role, sha256)
}

fn insert_record(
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

fn character_texture_ids(level: &LevelDef) -> impl Iterator<Item = &str> {
    level
        .props
        .iter()
        .filter_map(|prop| prop.character_texture.as_deref())
        .chain(
            level
                .spawn_templates
                .iter()
                .filter_map(|template| template.character_texture.as_deref()),
        )
}

fn celestial_texture_ids(level: &LevelDef) -> impl Iterator<Item = &'static str> + '_ {
    level
        .global_illuminators
        .iter()
        .filter_map(crate::engine::level::GlobalIlluminatorDef::visual_texture)
}

fn validate_appearance_textures(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    asset_root: &Path,
) -> Result<(), String> {
    let mut assets = crate::engine::props::PropAssets::with_root(asset_root);
    for id in character_texture_ids(level) {
        let _validated_image = assets.character_texture(catalog.assets(), id)?;
    }
    for id in celestial_texture_ids(level) {
        let path = catalog
            .assets()
            .texture_path(id)
            .ok_or_else(|| format!("Missing celestial texture '{id}'"))?;
        let _validated_image = crate::engine::materials::load_celestial_relative(asset_root, path)?;
    }
    Ok(())
}

pub(crate) fn companion_models<'a>(
    level: &'a LevelDef,
    catalog: &'a crate::engine::loader::PropCatalog,
) -> impl Iterator<Item = &'static str> + 'a {
    let costumes = level
        .props
        .iter()
        .any(|prop| prop.feltling_costume.is_some())
        .then_some(crate::engine::props::feltling_costume::PARTS)
        .into_iter()
        .flatten()
        .map(|(_, path)| path);
    let motions = level
        .props
        .iter()
        .map(|prop| prop.model.as_str())
        .chain(
            level
                .spawn_templates
                .iter()
                .map(|template| template.model.as_str()),
        )
        .filter_map(|id| catalog.get(id).model)
        .flat_map(|model| crate::engine::props::motion_dependencies(&model));
    crate::engine::physics::prop_fracture::dependency_paths(level)
        .chain(costumes)
        .chain(motions)
        .chain(
            crate::engine::props::extractor_hood::present(level)
                .then_some(crate::engine::props::extractor_hood::DUCT_PATH),
        )
}

fn collect_dependencies(
    level: &LevelDef,
    assets: &AssetInputs,
    warnings: &mut Vec<String>,
) -> Result<Vec<PackageDependency>, String> {
    let catalog = assets.catalog();
    let mut identities = BTreeMap::new();
    let mut add = |kind: DependencyKind, path: &str| -> Result<(), String> {
        let key = (dependency_kind_name(kind), path.to_owned());
        if let std::collections::btree_map::Entry::Vacant(entry) = identities.entry(key) {
            let _inserted = entry.insert(assets.dependency(kind, path, warnings)?);
        }
        Ok(())
    };

    // All templates are eligible for a spawn action, including an override
    // different from a point's default. The runtime uses the placement lookup
    // for both routes. GLBs embed their PNGs and reject external images, so one
    // model identity covers its complete runtime texture/mesh closure.
    for path in level
        .props
        .iter()
        .map(|prop| &prop.model)
        .chain(level.spawn_templates.iter().map(|template| &template.model))
        .filter_map(|id| catalog.get(id).model)
        .chain(companion_models(level, catalog).map(str::to_owned))
    {
        add(DependencyKind::Model, &path)?;
    }
    collect_fixed_runtime_dependencies(level, catalog, assets.root(), &mut add)?;
    if crate::engine::props::extractor_hood::present(level) {
        validate_hood_assets(assets)?;
    }
    if crate::engine::electrical_panel::present(level) {
        let mut models = crate::engine::props::PropAssets::with_root(assets.root());
        for path in crate::engine::electrical_panel::asset_paths() {
            add(DependencyKind::Model, path)?;
            let part = models
                .resolve(path)
                .map_err(|error| format!("Electrical panel part '{path}': {error}"))?;
            if part.model.is_animatable() || part.model.bounds().is_none() {
                return Err(format!("Electrical panel part '{path}' needs a fixed mesh"));
            }
        }
    }
    let mut add_appearance = |id: &str| {
        let path = catalog
            .assets()
            .texture_path(id)
            .ok_or_else(|| format!("Missing appearance texture '{id}'"))?;
        add(DependencyKind::Texture, path)
    };
    character_texture_ids(level).try_for_each(&mut add_appearance)?;
    celestial_texture_ids(level).try_for_each(add_appearance)?;
    let mut material_ids = crate::engine::materials::referenced_material_ids(level);
    material_ids.sort();
    material_ids.dedup();
    for id in material_ids {
        // Runtime materials consume albedo, normal and emission-mask images.
        // Changing any of their bytes must invalidate the shared prepared stage.
        let material = catalog.assets().material(&id);
        for texture in [
            catalog.assets().material_texture(&id),
            material.and_then(|entry| entry.normal_texture.as_deref()),
            material.and_then(|entry| entry.emissive_mask.as_deref()),
            material.and_then(|entry| entry.uv_response_mask.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(path) = catalog.assets().texture_path(texture) {
                add(DependencyKind::Texture, path)?;
            }
        }
    }
    for light in &level.ceiling_lights {
        if let Some(model_id) = crate::engine::lighting::fixture_model_id(&light.fixture)
            && let Some(path) = catalog.get(model_id).model
        {
            add(DependencyKind::Model, &path)?;
        }
        if let Some(path) = catalog.assets().fixture_sheet_path(&light.fixture) {
            add(DependencyKind::Texture, path)?;
        }
    }
    for decal in &level.decals {
        if let Some(entry) = catalog.assets().get(&decal.material)
            && entry.asset_type.as_str() == crate::engine::assets::AssetType::DECAL
            && let Some(path) = entry.model.as_deref()
        {
            add(DependencyKind::Texture, path)?;
        }
    }
    // The sky sheet is a level dependency like any surface texture: editing it
    // must invalidate the prepared package.
    if let Some(path) = level
        .sky_background_texture()
        .and_then(|id| catalog.assets().texture_path(id))
    {
        add(DependencyKind::Texture, path)?;
    }
    if !level.water.is_empty() {
        add(
            DependencyKind::Texture,
            crate::engine::assets::CAUSTICS_MASK_PATH,
        )?;
    }
    let dependencies: Vec<_> = identities.into_values().flatten().collect();
    crate::engine::level::zombie_horde::validate_zombie_dependencies(level, &dependencies)?;
    Ok(dependencies)
}

fn validate_hood_assets(assets: &AssetInputs) -> Result<(), String> {
    use crate::engine::props::extractor_hood as hood;
    let catalog = assets.catalog().assets();
    for (id, path, placeable) in [
        (hood::MODEL, hood::BODY_PATH, true),
        (hood::DUCT_ID, hood::DUCT_PATH, false),
    ] {
        if catalog.get(id).is_none_or(|entry| {
            entry.model.as_deref() != Some(path) || entry.is_placeable() != placeable
        }) {
            return Err(format!(
                "Extractor hood stock '{id}' needs its catalog entry for '{path}'"
            ));
        }
    }
    hood::validate_models(&mut crate::engine::props::PropAssets::with_root(
        assets.root(),
    ))
}

fn collect_fixed_runtime_dependencies(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    root: &std::path::Path,
    add: &mut impl FnMut(DependencyKind, &str) -> Result<(), String>,
) -> Result<(), String> {
    use crate::engine::{entities::npc_pistol, level::zombie_horde, rules::pistol};
    if zombie_horde::enabled(level) {
        for (kind, path) in zombie_horde::zombie_dependencies(level) {
            add(kind, path)?;
        }
        // New exports pin the clip. Older packages use the installed supplement.
        add(DependencyKind::Model, zombie_horde::CLAMBER_MOTION)?;
        if root.join(pistol::NPC_MOTION).is_file() {
            add(DependencyKind::Model, pistol::NPC_MOTION)?;
        }
        let mut models = crate::engine::props::PropAssets::with_root(root);
        zombie_horde::validate_zombie_assets(level, catalog.assets(), &mut models)?;
    }
    if zombie_horde::has_boards(level) {
        add(DependencyKind::Model, zombie_horde::BOARD_MODEL_PATH)?;
        let mut models = crate::engine::props::PropAssets::with_root(root);
        zombie_horde::validate_board_mounts(
            level,
            &CompiledCollision::from_level(level),
            catalog.assets(),
            &mut models,
        )?;
    }
    for id in level
        .elevators
        .first()
        .into_iter()
        .flat_map(|_| crate::engine::elevator::MODEL_IDS)
    {
        let path = catalog
            .assets()
            .get(id)
            .and_then(|entry| entry.model.as_deref())
            .ok_or_else(|| format!("Missing elevator model {id}"))?;
        add(DependencyKind::Model, path)?;
    }
    if !npc_pistol::required(level) {
        return Ok(());
    }
    let mut assets = crate::engine::props::PropAssets::with_root(root);
    let player_models = level
        .tools
        .pistol
        .then_some(pistol::PLAYER_MODELS)
        .into_iter()
        .flatten();
    let npc_models = npc_pistol::used(level)
        .then_some(pistol::NPC_MODEL)
        .into_iter();
    for path in std::iter::once(pistol::CASING_MODEL)
        .chain(player_models)
        .chain(npc_models)
    {
        add(DependencyKind::Model, path)?;
        let model = assets.resolve(path)?;
        if model.model.bounds().is_none() || model.model.is_animatable() {
            return Err(format!(
                "Starter pistol part {path} requires a rigid drawable mesh"
            ));
        }
    }
    if npc_pistol::used(level) {
        add(DependencyKind::Model, pistol::NPC_MOTION)?;
        let model = assets.resolve("entities/mannequin/model/mannequin.glb")?;
        if !["pistol_idle", "pistol_walk"].into_iter().all(|clip| {
            model
                .model
                .animations
                .iter()
                .any(|animation| animation.name == clip)
        }) {
            return Err(
                "Mannequin pistol animation supplement is missing its idle or walk clip".into(),
            );
        }
    }
    add(DependencyKind::Texture, pistol::IMPACT_TEXTURE)?;
    let image = crate::engine::materials::load_image_relative(root, pistol::IMPACT_TEXTURE)?;
    if image.width != 128
        || image.height != 128
        || !image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|[_, _, _, alpha]| *alpha == 0)
    {
        return Err(
            "Starter pistol impact sheet needs 128 × 128 pixels with a transparent background"
                .into(),
        );
    }
    Ok(())
}

const fn dependency_kind_name(kind: DependencyKind) -> &'static str {
    match kind {
        DependencyKind::Model => "model",
        DependencyKind::Texture => "texture",
        DependencyKind::Embedded => "embedded",
    }
}

/// Bakes one level's navigation grid and reports placement problems.
///
/// Classes are the reference humanoid plus every distinct `nav_agent` body the
/// level authors (props and spawn templates); `nav_obstacle` components add
/// explicit boxes. A `nav_agent`-carrying entity or spawn point that has no
/// navigable cell for its class is reported as a build warning naming it,
/// because an actor that cannot navigate is an authoring defect, not a load
/// failure of an otherwise valid map.
pub(crate) fn bake_navigation(
    level: &LevelDef,
    workers: usize,
    warnings: &mut Vec<String>,
) -> Result<(Vec<u8>, crate::map_compiler::navigation::NavBakeReport), String> {
    let collision = CompiledCollision::from_level(level);
    bake_navigation_with_collision(level, &collision, workers, warnings)
}

#[expect(
    clippy::too_many_lines,
    reason = "one cohesive offline bake plus its diagnostics"
)]
pub(crate) fn bake_navigation_with_collision(
    level: &LevelDef,
    collision: &CompiledCollision,
    workers: usize,
    warnings: &mut Vec<String>,
) -> Result<(Vec<u8>, crate::map_compiler::navigation::NavBakeReport), String> {
    use crate::engine::level::ComponentDef;
    let doors = crate::engine::door::Doors::from_level(level);
    let surfaces = crate::engine::level::LevelSurfaces::new(level);
    let mut classes = vec![crate::engine::nav::reference_class()];
    let register_profile =
        |registered_classes: &mut Vec<crate::engine::package::navigation::NavClass>,
         class: crate::engine::package::navigation::NavClass|
         -> Result<(), String> {
            if registered_classes
                .iter()
                .any(|existing| existing.matches(&class))
            {
                return Ok(());
            }
            if registered_classes.len() >= crate::engine::package::MAX_NAV_CLASSES {
                return Err(format!(
                    "level authors more than {} distinct nav_agent bodies; the navigation record \
                 supports at most that many baked classes",
                    crate::engine::package::MAX_NAV_CLASSES
                ));
            }
            registered_classes.push(class);
            Ok(())
        };
    let profile_class =
        |component: &ComponentDef| -> Option<crate::engine::package::navigation::NavClass> {
            if let ComponentDef::NavAgent {
                radius,
                height,
                step_height,
                max_slope,
                speed_mps: _,
            } = component
            {
                return crate::engine::package::navigation::NavClass::new(
                    *radius,
                    *height,
                    *step_height,
                    *max_slope,
                );
            }
            None
        };
    let profile_of = |component: &ComponentDef| -> Option<crate::engine::nav::NavAgentProfile> {
        if let ComponentDef::NavAgent {
            radius,
            height,
            step_height,
            max_slope,
            speed_mps: _,
        } = component
        {
            return Some(crate::engine::nav::NavAgentProfile {
                radius: *radius,
                height: *height,
                step_height: *step_height,
                max_slope: *max_slope,
                can_open_doors: false,
            });
        }
        None
    };
    for prop in &level.props {
        if prop.feltling.is_some() {
            register_profile(&mut classes, crate::engine::feltling::navigation_class())?;
        }
        if prop.tall_guest.is_some() {
            register_profile(&mut classes, crate::engine::tall_guest::navigation_class())?;
        }
        for component in &prop.components {
            if let Some(class) = profile_class(component) {
                register_profile(&mut classes, class)?;
            }
        }
    }
    for template in &level.spawn_templates {
        for component in &template.components {
            if let Some(class) = profile_class(component) {
                register_profile(&mut classes, class)?;
            }
        }
    }
    let mut obstacles = crate::engine::elevator::navigation_obstacles(level);
    for prop in &level.props {
        for component in &prop.components {
            let ComponentDef::NavObstacle { size, affects_nav } = component else {
                continue;
            };
            if !*affects_nav {
                continue;
            }
            // Explicit obstacle dimensions have historically been world metres;
            // the default follows the prop's scale. Undo that scale only for
            // the explicit box before applying the shared placement matrix.
            let body_size = size.map_or_else(
                || {
                    prop.size
                        .unwrap_or(crate::engine::level::PROP_FALLBACK_SIZE)
                },
                |dimensions| dimensions.map(|value| value / prop.scale),
            );
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
            let bounds = prop.placement_bounds(base_y, body_size);
            obstacles.push(crate::engine::collision::WallAabb::with_y(
                bounds.min[0],
                bounds.min[1],
                bounds.min[2],
                bounds.max[0] - bounds.min[0],
                bounds.max[1] - bounds.min[1],
                bounds.max[2] - bounds.min[2],
            ));
        }
    }
    let navigation_floor = crate::engine::level::WalkableFloor::with_elevator_landings(level);
    let input = crate::map_compiler::navigation::NavBakeInput {
        level,
        walls: &collision.walls,
        floor: &navigation_floor,
        ceiling: &collision.ceiling,
        doors: &doors,
        classes: &classes,
        obstacles: &obstacles,
        walk_proxies: &[],
    };
    let options = crate::map_compiler::navigation::NavBakeOptions {
        cell_m: crate::map_compiler::navigation::DEFAULT_NAV_CELL_M,
        workers,
    };
    let (grid, report) = crate::map_compiler::navigation::bake(&input, &options)?;
    if report.walkable_cells.first().copied().unwrap_or(0) == 0 {
        warnings.push(format!("{} navigation baked no walkable cells", level.id));
    }
    // Placement diagnostics: every actor body and spawn point must have a
    // navigable cell, or the encounter that uses it can never move.
    if let Ok(mesh) = crate::engine::nav::NavMesh::from_record(grid.clone()) {
        let no_doors = crate::engine::nav::NoDoors;
        let check =
            |what: &str, profile: &crate::engine::nav::NavAgentProfile, position: glam::Vec3| {
                let mut placement_warnings = Vec::new();
                let Some(class) = mesh.class_index(&profile.class()) else {
                    placement_warnings.push(format!(
                        "{} navigation has no baked class for {what}",
                        level.id
                    ));
                    return placement_warnings;
                };
                if mesh
                    .nearest(class, position, 2.0, 2.0, &no_doors, profile.can_open_doors)
                    .is_none()
                {
                    placement_warnings.push(format!(
                        "{} navigation: {what} at ({:.2}, {:.2}) has no navigable placement",
                        level.id, position.x, position.z
                    ));
                }
                placement_warnings
            };
        let ids = level.prop_instance_ids();
        for (index, prop) in level.props.iter().enumerate() {
            let Some(profile) = prop.components.iter().find_map(&profile_of) else {
                continue;
            };
            let id = ids.get(index).map_or(prop.model.as_str(), String::as_str);
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y;
            warnings.extend(check(
                &format!("`{id}`"),
                &profile,
                glam::Vec3::new(prop.x, base_y, prop.z),
            ));
        }
        for point in &level.spawn_points {
            let Some(template) = level
                .spawn_templates
                .iter()
                .find(|template| template.id == point.template)
            else {
                continue;
            };
            let Some(profile) = template.components.iter().find_map(&profile_of) else {
                continue;
            };
            let base_y = point
                .y
                .filter(|y| y.is_finite())
                .unwrap_or_else(|| surfaces.floor_y_at(point.x, point.z).unwrap_or(0.0));
            warnings.extend(check(
                &format!("spawn point `{}`", point.id),
                &profile,
                glam::Vec3::new(point.x, base_y, point.z),
            ));
        }
    }
    let bytes = crate::engine::package::navigation::write_navigation(&grid)?;
    Ok((bytes, report))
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

fn package_fingerprint(input: &str, inputs: &BuildInputs) -> String {
    let catalog_identity = inputs
        .catalog_inputs
        .as_ref()
        .and_then(|closure| closure.identity().ok())
        .unwrap_or_else(|| inputs.catalog_sha256.clone());
    let catalogued = fingerprint_with_catalog(input, &catalog_identity);
    sha256_hex(
        format!(
            "compiler_inputs_v{}\ninput {catalogued}\ntool {}\n",
            inputs.revision,
            inputs
                .compiler_code_sha256
                .as_deref()
                .unwrap_or(&inputs.tool_sha256),
        )
        .as_bytes(),
    )
}

fn fingerprint(source_sha256: &str, dependencies: &[PackageDependency]) -> String {
    fingerprint_with_revision(source_sha256, dependencies, GEOMETRY_REVISION)
}

/// [`fingerprint`] with an explicit geometry revision.
///
/// Crate-visible so the fingerprint tests can prove a revision bump changes
/// the package key without editing the level source.
pub(crate) fn fingerprint_with_revision(
    source_sha256: &str,
    dependencies: &[PackageDependency],
    geometry_revision: u32,
) -> String {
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
        "records mesh {} props {} collision {} navigation {}",
        crate::engine::package::mesh::MESH_RECORD_VERSION,
        crate::engine::package::props::PROPS_RECORD_VERSION,
        crate::engine::package::collision::COLLISION_RECORD_VERSION,
        crate::engine::package::navigation::NAVIGATION_RECORD_VERSION,
    );
    // The emitted static geometry is a function of the emitter as well as of
    // the source, so the geometry revision is part of the package identity
    // even when the source bytes did not move.
    let _formatted_geometry_geometry = writeln!(canonical, "geometry {geometry_revision}");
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

/// Match the prepared source itself as well as the saved build inputs. A
/// self-consistent archive can still describe a different gameplay state.
fn check_prepared_source(manifest: &Manifest, level: &LevelDef) -> Result<(), String> {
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

fn reuse_current(
    out: &Path,
    fingerprint: &str,
    inputs: &BuildInputs,
    dependencies: &[PackageDependency],
    release: (&str, crate::engine::package::release::ReleaseVersion),
    level: &LevelDef,
) -> Result<String, Vec<String>> {
    if !out.exists() {
        return Err(vec!["no previous package".to_string()]);
    }
    let manifest = inspect(out).map_err(|error| vec![error])?;
    if manifest.package_id != release.0 || manifest.package_version != release.1 {
        return Err(vec![
            "package release metadata differs from authored source".into(),
        ]);
    }
    let previous = read_build_inputs(out, &manifest);
    let differences = package_input_differences(
        previous.as_ref(),
        &manifest,
        inputs,
        dependencies,
        fingerprint,
    );
    if !differences.is_empty() {
        return Err(differences);
    }
    if inputs.compact && !previous.is_ok_and(|provenance| provenance.compact) {
        return Err(vec!["compact delivery encoding requested".into()]);
    }
    check_prepared_source(&manifest, level)
        .and_then(|()| world::validate_member_semantics(&manifest, level))
        .map_err(|reason| vec![reason])?;
    // A fingerprint match is not enough: a package whose declared entry hashes
    // no longer match its bytes (a corrupt or half-written artifact) must be
    // rebuilt, never reused.
    match verify_prepared_entries(out, &manifest) {
        Ok(()) => Ok(format!(
            "{} is current for this source and asset identity",
            out.display()
        )),
        Err(error) => {
            crate::engine::logging::warn(format!(
                "[compiler] rebuilding {}: {error}",
                out.display()
            ));
            Err(vec![format!("package integrity failed: {error}")])
        }
    }
}

fn read_build_inputs(out: &Path, manifest: &Manifest) -> Result<BuildInputs, String> {
    let mut reader = open_package(out)?;
    crate::engine::package::project::select(&mut reader, Some(&manifest.id))?;
    read_build_inputs_from(&mut reader, manifest)
}

fn read_build_inputs_from<R: std::io::Read + std::io::Seek>(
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
    let inputs: BuildInputs = serde_json::from_slice(&bytes)
        .map_err(|error| format!("compiler input provenance is invalid: {error}"))?;
    if !matches!(inputs.revision, 1 | 2) {
        return Err("compiler input provenance revision is unsupported".to_string());
    }
    Ok(inputs)
}

fn package_input_differences(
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

/// Re-reads every declared entry and compares its bytes with the manifest and
/// blob-name hashes.
fn verify_declared_entries(path: &Path, manifest: &Manifest) -> Result<(), String> {
    let mut reader = open_package(path)?;
    crate::engine::package::project::select(&mut reader, Some(&manifest.id))?;
    verify_remaining_entries(&mut reader, manifest, &BTreeSet::new()).map(drop)
}

fn verify_prepared_entries(path: &Path, manifest: &Manifest) -> Result<(), String> {
    let mut reader = open_package(path)?;
    crate::engine::package::project::select(&mut reader, Some(&manifest.id))?;
    world::prepared::inspect(&mut reader, manifest)?;
    verify_non_world_entries(&mut reader, manifest)
}

fn prepared_records(manifest: &Manifest) -> BTreeSet<&str> {
    manifest
        .world
        .records()
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// The prepared reader has already verified every direct world record.
fn verify_non_world_entries<R: std::io::Read + std::io::Seek>(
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

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::prepared_package;
