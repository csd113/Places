//! The offline map compiler.
//!
//! The compiler owns the source-to-package pipeline. Places Editor invokes the
//! same operations from a background job or a headless command. The player
//! consumes the prepared records through the shared engine readers.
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
mod build;
pub mod distribution;
pub mod events;
pub mod geometry_check;
pub(crate) mod job;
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
mod validation;
mod verification;

pub use application::run as run_cli;
pub(crate) use build::{SceneAssets, prepare_navigation, scene_assets};
pub use source::prepare_level;
pub use validation::{inspect, validate};
pub use verification::{
    ProjectVerifyReport, SourceDifference, verify, verify_project, verify_selected,
};

use asset_inputs::AssetInputs;

use crate::engine::package::PACKAGE_EXTENSION;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// The compiler's product identity, for `created_by`.
pub const COMPILER_NAME: &str = concat!("places-editor compile ", env!("CARGO_PKG_VERSION"));

/// Shared maximum CPU allocation for a compiler job.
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
    /// Private source handles for Open. Absent from logs, receipts and protocol output.
    #[serde(skip)]
    pub(crate) recovered: Vec<crate::engine::package::project::RecoveredSource>,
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
    job::check_assets(&request.asset_root)?;
    crate::engine::paths::assets()
        .and_then(AssetInputs::read)
        .and_then(|assets| build::build_inner(request, &assets))
}

impl BuildReport {
    fn for_request(request: &BuildRequest) -> Self {
        Self {
            source: request.source.display().to_string(),
            out: request.out.display().to_string(),
            rebuilt: true,
            reuse_reason: String::new(),
            bytes: 0,
            millis: 0.0,
            warnings: Vec::new(),
            fingerprint: String::new(),
            phases: Vec::new(),
            cache_decisions: Vec::new(),
            recovered: Vec::new(),
        }
    }

    fn finish_package(&mut self, path: &Path, started: Instant) {
        self.millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
        // Publication cannot be rolled back or reclassified by a late cancel
        // or a filesystem change while collecting receipt details.
        match std::fs::metadata(path) {
            Ok(metadata) => self.bytes = metadata.len(),
            Err(error) => self
                .warnings
                .push(format!("Could not read final package size: {error}")),
        }
    }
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
