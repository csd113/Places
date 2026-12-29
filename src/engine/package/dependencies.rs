//! Installed dependency identities without unbounded reads or root escapes.

use std::io::{Read as _, Seek as _};
use std::path::Path;

use sha2::{Digest as _, Sha256};

use super::{DependencyKind, PackageDependency, archive, hash};
use crate::engine::assets::{installed_storage, read_live_asset_bytes_at};

fn limit(kind: DependencyKind) -> Result<u64, String> {
    match kind {
        DependencyKind::Model => {
            u64::try_from(crate::engine::gltf::MAX_ENCODED_GLB_BYTES).map_err(|e| e.to_string())
        }
        DependencyKind::Texture => u64::try_from(crate::engine::materials::MAX_ENCODED_IMAGE_BYTES)
            .map_err(|e| e.to_string()),
        DependencyKind::Audio => Ok(crate::engine::audio::MAX_AUDIO_FILE_BYTES),
        DependencyKind::Embedded => {
            Err("Embedded dependencies are archive records, not installed files".into())
        }
    }
}

/// Hash one confined regular installed resource using an 8 KiB buffer and the
/// same encoded byte limit its consumer applies, including growth.
pub fn identity(root: &Path, path: &str, kind: DependencyKind) -> Result<(u64, String), String> {
    if super::normalize_entry_name(path).as_deref() != Some(path) {
        return Err(format!("Unsafe installed dependency path '{path}'"));
    }
    let canonical_root = std::fs::canonicalize(root).map_err(|e| e.to_string())?;
    let resolved = std::fs::canonicalize(canonical_root.join(path))
        .map_err(|e| format!("dependency '{path}' is missing/unreadable: {e}"))?;
    if !resolved.starts_with(&canonical_root) {
        return Err(format!(
            "dependency '{path}' escapes the installed asset root"
        ));
    }
    let limit = limit(kind)?;
    let mut file = archive::open_file(&resolved)?;
    if file.metadata().map_err(|e| e.to_string())?.len() > limit {
        return Err(format!(
            "dependency '{path}' exceeds its {limit}-byte encoded resource limit"
        ));
    }
    let mut signature = [0; installed_storage::MAGIC.len()];
    let packed = file.read_exact(&mut signature).is_ok() && &signature == installed_storage::MAGIC;
    if packed {
        let bytes = read_live_asset_bytes_at(
            &resolved,
            usize::try_from(limit).map_err(|error| error.to_string())?,
            Some(&canonical_root),
        )
        .map_err(|error| error.to_string())?;
        return Ok((
            u64::try_from(bytes.len()).map_err(|error| error.to_string())?,
            hash::sha256_hex(&bytes),
        ));
    }
    file.rewind().map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut total = 0_u64;
    let mut buffer = [0; 8192];
    let mut bounded = file.by_ref().take(limit.saturating_add(1));
    loop {
        crate::engine::resources::checkpoint()?;
        let count = bounded.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        total = total.saturating_add(u64::try_from(count).unwrap_or(u64::MAX));
        if total > limit {
            return Err(format!(
                "dependency '{path}' grew beyond its encoded resource limit"
            ));
        }
        hasher.update(
            buffer
                .get(..count)
                .ok_or("Dependency hash exceeded its buffer")?,
        );
    }
    Ok((total, hash::digest_hex(&hasher.finalize())))
}

pub fn validate(root: &Path, dependency: &PackageDependency) -> Result<(), String> {
    if dependency.bytes > limit(dependency.kind)? {
        return Err(format!(
            "dependency '{}' declares more than its encoded resource limit",
            dependency.path
        ));
    }
    let (bytes, sha256) = identity(root, &dependency.path, dependency.kind).map_err(|error| {
        format!(
            "dependency '{}' could not be verified: {error}",
            dependency.path
        )
    })?;
    if bytes != dependency.bytes || sha256 != dependency.sha256 {
        return Err(format!(
            "dependency '{}' content/size changed (recorded {} bytes); rebuild against the installed assets",
            dependency.path, dependency.bytes
        ));
    }
    Ok(())
}

/// A package can require only the exact installed recordings selected by its
/// typed room and water records. Check both missing and unsolicited paths.
pub fn validate_audio(
    level: &crate::engine::level::LevelDef,
    dependencies: &[PackageDependency],
) -> Result<(), String> {
    let selected = crate::engine::audio::LevelAudio::from(level);
    let recorded = dependencies
        .iter()
        .filter(|d| d.kind == DependencyKind::Audio);
    for path in selected.paths() {
        if !recorded.clone().any(|d| d.path == path) {
            return Err(format!(
                "Package is missing the selected audio dependency '{path}'"
            ));
        }
    }
    if recorded.count() != selected.paths().count() {
        return Err("Package declares audio outside the selected room and water sounds".into());
    }
    Ok(())
}
