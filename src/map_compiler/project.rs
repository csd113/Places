//! Project-to-map build planning. Each output remains an ordinary single-level
//! `.placesmap`; complete project orchestration lives in `distribution`.

use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::engine::level::LevelDef;
use crate::engine::package::{
    archive, hash,
    project::{CapturedSources, SourceFiles},
    world::PackageFileIdentity,
};
use crate::engine::project::{
    MANIFEST_NAME, ProjectFolder, ProjectPath, read_bounded_file, source,
};

pub(super) const CHANGED: &str = "Saved source changed during verification. Check again.";

/// Keep the verified archive alive through the final named-path check. This
/// catches replacement, including same-size archives, without hashing the ZIP
/// again after verifying all of its physical records.
pub(crate) fn with_verified_package<T>(
    path: &Path,
    read: impl FnOnce(std::fs::File) -> Result<T, String>,
) -> Result<T, String> {
    with_verified_file(path, read).map(|(result, _)| result)
}

pub(super) fn with_verified_file<T>(
    path: &Path,
    read: impl FnOnce(std::fs::File) -> Result<T, String>,
) -> Result<(T, PackageFileIdentity), String> {
    let file = archive::open_file(path)?;
    let before = PackageFileIdentity::from_file(&file)?;
    let result = read(file.try_clone().map_err(|error| error.to_string())?)?;
    if before != PackageFileIdentity::from_file(&file)? || before.check_named(path).is_err() {
        return Err(format!(
            "File changed during verification. Check {} again.",
            path.display()
        ));
    }
    Ok((result, before))
}

/// One validated member snapshot. Complete project metadata/source recovery is
/// tracked by the distribution index, independently of prepared member records.
pub(super) struct SourceSnapshot {
    pub package_id: String,
    pub package_version: crate::engine::package::release::ReleaseVersion,
    pub level: LevelDef,
    pub source_hash: String,
}

/// Recheck the exact bytes that supplied this member without parsing a
/// second scene or unnecessarily reading other members and thumbnails.
pub(super) fn with_source<T>(
    input: &Path,
    selected: Option<&str>,
    verify: impl FnOnce(SourceSnapshot) -> Result<T, String>,
) -> Result<T, String> {
    if is_project(input) {
        with_member(input, selected, verify)
    } else {
        if selected.is_some() {
            return Err("--level requires a project folder or places.project.json".into());
        }
        let path = input.canonicalize().map_err(|error| error.to_string())?;
        let bytes = read_bounded_file(&path, crate::engine::level::MAX_LEVEL_JSON_BYTES)?;
        let report = verify(standalone(input, &bytes)?)?;
        super::progress::check_cancelled()?;
        if input.canonicalize().map_err(|error| error.to_string())? != path
            || read_bounded_file(&path, crate::engine::level::MAX_LEVEL_JSON_BYTES)? != bytes
        {
            return Err(CHANGED.into());
        }
        Ok(report)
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
    })
}

fn with_member<T>(
    input: &Path,
    selected: Option<&str>,
    verify: impl FnOnce(SourceSnapshot) -> Result<T, String>,
) -> Result<T, String> {
    let (project, manifest) = ProjectFolder::open_snapshot(input)?;
    project.ensure_saved()?;
    let mut files = SourceFiles::from([(ProjectPath::new(MANIFEST_NAME.into())?, manifest)]);
    let member = project.manifest().level(selected)?;
    let crate::engine::project::LevelSource {
        bytes,
        mut level,
        raw: _,
        path: _,
    } = project.read_level_with(
        member,
        |_| Ok(()),
        |scene| {
            if scene.game_mode.is_some() {
                let mode = crate::engine::game_mode::GameMode::from_level(scene);
                let path = mode.project_path()?;
                let data = read_bounded_file(
                    &project.resolve(&path)?,
                    crate::engine::game_mode::MAX_MODE_BYTES,
                )?;
                mode.verify_copy(&data)?;
                drop(files.insert(path, data));
            }
            Ok(())
        },
    )?;
    project.attach_scripts(&mut level)?;
    crate::engine::scripting::check_level(&level)?;
    for module in &level.script_sources {
        drop(files.insert(module.path.clone(), module.source.as_bytes().to_vec()));
    }
    let snapshot = captured_member(&project, level, &bytes)?;
    drop(files.insert(member.source.clone(), bytes));
    project.ensure_saved()?;
    let report = verify(snapshot)?;
    if !CapturedSources::unchanged(input, &project, &files, &super::progress::check_cancelled)? {
        return Err(CHANGED.into());
    }
    Ok(report)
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
        project.ensure_saved()?;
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
