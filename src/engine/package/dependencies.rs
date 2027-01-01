//! Installed dependency identities without unbounded reads or root escapes.

use std::io::{Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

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

/// Request-local immutable bytes. Never populate a cross-request cache,
/// or treat a packed descriptor as the identity of its external parts.
#[derive(Default)]
pub struct VerifiedInputs {
    metadata_only: bool,
    files: Vec<VerifiedFile>,
    bytes: usize,
}

struct VerifiedFile {
    name: PathBuf,
    resolved: PathBuf,
    stamp: super::world::PackageFileIdentity,
    kind: DependencyKind,
    relative: String,
    digest: String,
    data: Option<Arc<[u8]>>,
}

impl VerifiedInputs {
    pub(super) fn metadata_only() -> Self {
        Self {
            metadata_only: true,
            ..Self::default()
        }
    }
    fn buffer(
        &self,
        file: &std::fs::File,
        kind: DependencyKind,
    ) -> Option<(Vec<u8>, crate::engine::resources::Reservation)> {
        const MAX_BYTES: usize = 64 * 1024 * 1024;
        // Do not intercept compiler snapshots or skip a second open on
        // platforms without a change-time witness.
        if self.metadata_only
            || !cfg!(unix)
            || crate::engine::assets::reads::current().is_some()
            || !matches!(
                kind,
                DependencyKind::Texture | DependencyKind::Model | DependencyKind::Audio
            )
        {
            return None;
        }
        let size = usize::try_from(file.metadata().ok()?.len()).ok()?;
        if self.bytes.checked_add(size)? > MAX_BYTES {
            return None;
        }
        let charge = crate::engine::resources::optional_scratch(size.checked_mul(2)?)?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size).ok()?;
        Some((bytes, charge))
    }

    pub(super) fn release_bytes(mut self) -> Self {
        for entry in &mut self.files {
            entry.data = None;
        }
        self.bytes = 0;
        self
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        for entry in &self.files {
            crate::engine::resources::checkpoint()?;
            if !entry.stamp.matches_named_metadata(&entry.name)
                || std::fs::canonicalize(&entry.name).ok().as_ref() != Some(&entry.resolved)
            {
                return Err(format!(
                    "dependency '{}' changed during preparation",
                    entry.relative
                ));
            }
        }
        Ok(())
    }

    /// The audio owner also checks its narrower root and role-specific size.
    /// Only offer the digest with the exact allocation it authenticated.
    pub(in crate::engine) fn recording(&self, path: &Path) -> Option<(&[u8], &str)> {
        let source = self
            .files
            .iter()
            .find(|entry| entry.kind == DependencyKind::Audio && entry.resolved == path)?;
        Some((source.data.as_deref()?, &source.digest))
    }

    pub(super) fn inputs(&self, kind: DependencyKind) -> impl Iterator<Item = (&str, Arc<[u8]>)> {
        self.files
            .iter()
            .filter(move |entry| entry.kind == kind)
            .filter_map(|entry| Some((entry.relative.as_str(), Arc::clone(entry.data.as_ref()?))))
    }
}

/// Hash one confined regular installed resource using an 8 KiB buffer and the
/// same encoded byte limit its consumer applies, including growth.
pub fn identity(root: &Path, path: &str, kind: DependencyKind) -> Result<(u64, String), String> {
    read_identity(root, path, kind, None)
}

fn read_identity(
    root: &Path,
    path: &str,
    kind: DependencyKind,
    capture: Option<&mut VerifiedInputs>,
) -> Result<(u64, String), String> {
    let _work = crate::engine::perf::workload::span("dependency", 1);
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
    // Freshness must not depend on the optional byte cache fitting.
    let before = capture
        .as_ref()
        .map(|_| super::world::PackageFileIdentity::from_file(&file))
        .transpose()?;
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
    let mut snapshot = capture
        .as_deref()
        .and_then(|inputs| inputs.buffer(&file, kind));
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
        let part = buffer
            .get(..count)
            .ok_or("Dependency hash exceeded its buffer")?;
        hasher.update(part);
        if let Some((bytes, _)) = &mut snapshot {
            if bytes.capacity().saturating_sub(bytes.len()) < count {
                return Err(format!("dependency '{path}' grew during preparation"));
            }
            bytes.extend_from_slice(part);
        }
    }
    let digest = hash::digest_hex(&hasher.finalize());
    if let (Some(inputs), Some(stamp)) = (capture, before) {
        if super::world::PackageFileIdentity::from_file(&file)? != stamp {
            return Err(format!("dependency '{path}' changed during preparation"));
        }
        let data = snapshot.map(|(bytes, _charge)| {
            let _capture = crate::engine::perf::workload::span("verified_bytes", bytes.len());
            inputs.bytes = inputs.bytes.saturating_add(bytes.len());
            Arc::from(bytes)
        });
        inputs.files.push(VerifiedFile {
            name: root.join(path),
            resolved,
            stamp,
            kind,
            relative: path.to_owned(),
            digest: if kind == DependencyKind::Audio && data.is_some() {
                digest.clone()
            } else {
                String::new()
            },
            data,
        });
    }
    Ok((total, digest))
}

pub fn validate(root: &Path, dependency: &PackageDependency) -> Result<(), String> {
    validate_with(root, dependency, None)
}

pub(super) fn validate_with(
    root: &Path,
    dependency: &PackageDependency,
    capture: Option<&mut VerifiedInputs>,
) -> Result<(), String> {
    if dependency.bytes > limit(dependency.kind)? {
        return Err(format!(
            "dependency '{}' declares more than its encoded resource limit",
            dependency.path
        ));
    }
    let (bytes, sha256) =
        read_identity(root, &dependency.path, dependency.kind, capture).map_err(|error| {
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
