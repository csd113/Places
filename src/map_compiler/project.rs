//! Project-to-map build planning. Each output remains an ordinary single-level
//! `.placesmap`; complete project orchestration lives in `distribution`.

use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::engine::level::LevelDef;
use crate::engine::package::hash;
use crate::engine::project::{MANIFEST_NAME, ProjectFolder, read_bounded_file, source};

/// One validated member snapshot. Complete project metadata/source recovery is
/// tracked by the distribution index, independently of prepared member records.
#[derive(Clone)]
pub(super) struct SourceSnapshot {
    pub package_id: String,
    pub package_version: crate::engine::package::release::ReleaseVersion,
    pub level: LevelDef,
    pub source_hash: String,
    pub level_hash: String,
}

/// Reads either a standalone map or an explicitly selected project level.
pub(super) fn read_source(input: &Path, selected: Option<&str>) -> Result<SourceSnapshot, String> {
    if is_project(input) {
        let project = ProjectFolder::open(input)?;
        read_member(&project, selected)
    } else {
        if selected.is_some() {
            return Err("--level requires a project folder or places.project.json".into());
        }
        let bytes = read_bounded_file(input, crate::engine::level::MAX_LEVEL_JSON_BYTES)?;
        standalone(input, &bytes)
    }
}

pub(super) fn standalone(input: &Path, bytes: &[u8]) -> Result<SourceSnapshot, String> {
    let (_, level) = source::read_level_source(bytes)
        .map_err(|error| format!("{}: {error}", input.display()))?;
    if !level.scripts.is_empty() || !level.script_sources.is_empty() {
        return Err(format!(
            "{}: scripts/script_sources: Scripted maps must be built through their owning project",
            input.display()
        ));
    }
    Ok(SourceSnapshot {
        package_id: level.id.clone(),
        package_version: level.package_version,
        level,
        source_hash: hash::sha256_hex(bytes),
        level_hash: hash::sha256_hex(bytes),
    })
}

pub(super) fn read_member(
    project: &ProjectFolder,
    selected: Option<&str>,
) -> Result<SourceSnapshot, String> {
    let (_, bytes, mut level) = project.read_level(selected)?;
    project.attach_scripts(&mut level)?;
    crate::engine::scripting::check_level(&level)?;
    captured_member(project, level, &bytes)
}

pub(super) fn captured_member(
    project: &ProjectFolder,
    level: LevelDef,
    bytes: &[u8],
) -> Result<SourceSnapshot, String> {
    let mut identity = Sha256::new();
    identity.update(
        serde_json::to_vec(&(
            "project-member-v2",
            &project.manifest().id,
            project.manifest().package_version,
        ))
        .map_err(|error| error.to_string())?,
    );
    // Preserve the existing identity framing without copying the authored bytes.
    identity.update([0]);
    identity.update(bytes);
    identity.update([0]);
    identity.update(serde_json::to_vec(&level.script_sources).map_err(|error| error.to_string())?);
    Ok(SourceSnapshot {
        package_id: project.manifest().id.clone(),
        package_version: project.manifest().package_version,
        level,
        level_hash: hash::sha256_hex(bytes),
        source_hash: hash::digest_hex(&identity.finalize()),
    })
}

pub(super) fn is_project(input: &Path) -> bool {
    input.is_dir() || input.file_name().is_some_and(|name| name == MANIFEST_NAME)
}

/// Resolves the default single-map output without creating directories. Project
/// outputs are siblings of their source maps; explicit `--out` still wins.
///
/// # Errors
/// Rejects invalid projects, undeclared levels and unsafe project paths.
pub fn output_path(input: &Path, selected: Option<&str>) -> Result<PathBuf, String> {
    if is_project(input) {
        let project = ProjectFolder::open(input)?;
        let source = &project.manifest().level(selected)?.source;
        Ok(super::package_path_for(&project.resolve(source)?))
    } else if selected.is_some() {
        Err("--level requires a project folder or places.project.json".into())
    } else {
        Ok(super::package_path_for(input))
    }
}

/// Standard complete export is a read-only cache candidate for selected builds.
/// It is never replaced or extracted into the user's published output.
pub(super) fn exported_cache(folder: &ProjectFolder) -> PathBuf {
    folder
        .root()
        .join(format!("{}.placesmap", folder.manifest().id))
}

/// Plans one package per manifest level in declared order.
///
/// Planning validates every source before any output is written. The output directory is explicit
/// and must exist; no install or discovery policy is implied.
///
/// # Errors
/// Returns project/source errors or a nonexistent output directory.
pub fn build_plan(template: &super::BuildRequest) -> Result<Vec<super::BuildRequest>, String> {
    check_output_directory(template)?;
    let project = ProjectFolder::open(&template.source)?;
    for level in &project.manifest().levels {
        drop(project.read_level(Some(&level.id))?);
    }
    Ok(build_requests(template, &project))
}

pub(super) fn check_output_directory(template: &super::BuildRequest) -> Result<(), String> {
    if !template.out.is_dir() {
        return Err(format!(
            "project output directory does not exist: {}",
            template.out.display()
        ));
    }
    Ok(())
}

pub(super) fn build_requests(
    template: &super::BuildRequest,
    project: &ProjectFolder,
) -> Vec<super::BuildRequest> {
    let mut requests = Vec::with_capacity(project.manifest().levels.len());
    for level in &project.manifest().levels {
        let mut request = template.clone();
        request.project_level = Some(level.id.clone());
        request.out = template.out.join(format!("{}.placesmap", level.id));
        requests.push(request);
    }
    requests
}
