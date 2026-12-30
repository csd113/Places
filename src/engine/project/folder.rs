use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::{MANIFEST_NAME, MAX_MANIFEST_BYTES, ProjectLevel, ProjectManifest, ProjectPath};
use crate::engine::level::LevelDef;

const MAX_SCRIPT_BYTES: u64 = crate::engine::scripting::MAX_SOURCE_BYTES;
const MAX_THUMBNAIL_BYTES: u64 = 4 * 1024 * 1024;

pub struct LevelSource {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
    pub raw: serde_json::Value,
    pub level: LevelDef,
}

/// Validated project metadata and its canonical root. No global current project
/// or working-directory changes: callers explicitly carry this value.
#[derive(Clone, Debug)]
pub struct ProjectFolder {
    root: PathBuf,
    manifest: ProjectManifest,
}

impl ProjectFolder {
    /// Opens a project directory or its named manifest; validates every declared
    /// file's confinement, type and size. Does not compile maps or execute code.
    ///
    /// # Errors
    /// Reports missing/unsupported metadata, unsafe symbolic links or bad files.
    pub fn open(input: &Path) -> Result<Self, String> {
        Self::open_snapshot(input).map(|(project, _)| project)
    }

    /// Returns the bytes used for both the parsed manifest and editor conflicts.
    pub(crate) fn open_snapshot(input: &Path) -> Result<(Self, Vec<u8>), String> {
        let (root, canonical) = Self::resolve_manifest(input)?;
        let bytes = read_bounded_file(&canonical, MAX_MANIFEST_BYTES)?;
        let manifest = ProjectManifest::from_json(&bytes)?;
        let project = Self { root, manifest };
        project.validate_files(None)?;
        Ok((project, bytes))
    }

    pub(crate) fn resolve_manifest(input: &Path) -> Result<(PathBuf, PathBuf), String> {
        let path = if input.is_dir() {
            input.join(MANIFEST_NAME)
        } else {
            input.to_path_buf()
        };
        if path.file_name().is_none_or(|name| name != MANIFEST_NAME) {
            return Err(format!("project manifest must be named {MANIFEST_NAME}"));
        }
        let root = fs::canonicalize(
            path.parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new(".")),
        )
        .map_err(|error| format!("project root {}: {error}", path.display()))?;
        if fs::symlink_metadata(&path)
            .map_err(|e| e.to_string())?
            .file_type()
            .is_symlink()
        {
            return Err("Project manifest must not be a symlink".into());
        }
        let canonical =
            fs::canonicalize(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        if !canonical.starts_with(&root) {
            return Err("project manifest symlink escapes project root".into());
        }
        Ok((root, canonical))
    }

    /// Preflights a manifest using the current root and the staged size of a
    /// single new member that has not been published yet.
    pub(crate) fn with_manifest(
        &self,
        bytes: &[u8],
        new_level: Option<(&ProjectPath, u64)>,
    ) -> Result<Self, String> {
        let manifest = ProjectManifest::from_json(bytes)?;
        let candidate = Self {
            root: self.root.clone(),
            manifest,
        };
        candidate.validate_files(new_level)?;
        Ok(candidate)
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Readers outside the editor lock must never consume a partly published
    /// set of project sources. Even a dangling symlink blocks admission.
    pub(crate) fn ensure_saved(&self) -> Result<(), String> {
        let marker = self.root.join(super::PENDING_EDITOR_SAVE);
        match fs::symlink_metadata(&marker) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Cannot check {}: {error}", marker.display())),
            Ok(_) => Err(format!(
                "Save pending in {}. Wait for it to finish or reopen the project in Places Editor to recover it.",
                self.root.display()
            )),
        }
    }

    #[must_use]
    pub const fn manifest(&self) -> &ProjectManifest {
        &self.manifest
    }

    /// Resolves an existing regular file while rejecting symbolic-link escapes.
    ///
    /// # Errors
    /// Returns a missing, nonregular or escaped file error with its path.
    pub fn resolve(&self, path: &ProjectPath) -> Result<PathBuf, String> {
        let mut component_path = self.root.clone();
        for component in path.as_str().split('/') {
            component_path.push(component);
            if fs::symlink_metadata(&component_path)
                .map_err(|e| e.to_string())?
                .file_type()
                .is_symlink()
            {
                return Err(format!(
                    "Project references must not traverse symlinks: {}",
                    path.as_str()
                ));
            }
        }
        let resolved = fs::canonicalize(self.root.join(path.as_str()))
            .map_err(|error| format!("project file '{}': {error}", path.as_str()))?;
        if !resolved.starts_with(&self.root) || !resolved.is_file() {
            return Err(format!(
                "project file '{}' escapes root or is not a regular file",
                path.as_str()
            ));
        }
        Ok(resolved)
    }

    /// Reads a selected source through the engine's source parser and validator.
    ///
    /// # Errors
    /// Rejects unsupported/invalid maps, path errors and mismatching level IDs.
    pub fn read_level(&self, id: Option<&str>) -> Result<(PathBuf, Vec<u8>, LevelDef), String> {
        let source = self.read_level_with_admission(id, |_| Ok(()))?;
        Ok((source.path, source.bytes, source.level))
    }

    pub(crate) fn read_level_with_admission(
        &self,
        id: Option<&str>,
        admit: impl FnOnce(&[u8]) -> Result<(), String>,
    ) -> Result<LevelSource, String> {
        self.read_level_with(self.manifest.level(id)?, admit, |level| {
            self.verify_game_mode(level)
        })
    }

    pub(crate) fn read_level_with(
        &self,
        selected: &ProjectLevel,
        admit: impl FnOnce(&[u8]) -> Result<(), String>,
        verify_mode: impl FnOnce(&LevelDef) -> Result<(), String>,
    ) -> Result<LevelSource, String> {
        let path = self.resolve(&selected.source)?;
        let bytes = read_bounded_file(&path, crate::engine::level::MAX_LEVEL_JSON_BYTES)?;
        let validate = || {
            admit(&bytes)?;
            let (raw, level) = super::source::read_level_source(&bytes)?;
            verify_mode(&level)?;
            if !level.script_sources.is_empty() {
                return Err("script_sources is compiler-owned".into());
            }
            for target in &level.transitions {
                let _target = self
                    .manifest
                    .level(Some(target))
                    .map_err(|error| format!("transitions: {error}"))?;
            }
            if level.id != selected.id {
                return Err(format!(
                    "project level '{}' has source ID '{}'",
                    selected.id, level.id
                ));
            }
            self.verify_flicker_scripts(&raw)?;
            Ok((raw, level))
        };
        let (raw, level) =
            validate().map_err(|error: String| format!("{}: {error}", path.display()))?;
        Ok(LevelSource {
            path,
            bytes,
            raw,
            level,
        })
    }

    pub(crate) fn verify_flicker_scripts(&self, raw: &serde_json::Value) -> Result<(), String> {
        for (index, path) in super::flicker::linked_scripts(raw) {
            let verify = || {
                let reference = ProjectPath::new(path.into())?;
                reference.require_role("scripts", "luau")?;
                drop(self.resolve(&reference)?);
                Ok(())
            };
            verify().map_err(|error: String| {
                format!("ceiling_lights[{index}].editor_flicker.script: {path:?}: {error}")
            })?;
        }
        Ok(())
    }

    /// Snapshots only selected-level and shared declared scripts into semantics.
    /// # Errors
    /// Rejects unsafe references, oversized/invalid UTF-8 sources and inline code.
    pub fn attach_scripts(&self, level: &mut LevelDef) -> Result<(), String> {
        self.attach_scripts_from(level, |path| {
            let bytes = read_bounded_file(&self.resolve(path)?, MAX_SCRIPT_BYTES)?;
            String::from_utf8(bytes).map_err(|error| format!("{}: {error}", path.as_str()))
        })?;
        crate::engine::scripting::validate_sources(level)
    }

    // Capturing an export binds script checks to the same bytes it will recover.
    // The capture caller runs check_level (which also validates sources).
    pub(crate) fn attach_scripts_from(
        &self,
        level: &mut LevelDef,
        read_script: impl FnMut(&ProjectPath) -> Result<String, String>,
    ) -> Result<(), String> {
        Self::attach_manifest_scripts(&self.manifest, level, read_script)
    }

    /// Resolve a staged manifest and the selected scene with the same ordering,
    /// deduplication and bounds as the compiler's source capture.
    pub(crate) fn attach_manifest_scripts(
        manifest: &ProjectManifest,
        level: &mut LevelDef,
        mut read_script: impl FnMut(&ProjectPath) -> Result<String, String>,
    ) -> Result<(), String> {
        if !level.script_sources.is_empty() {
            return Err(
                "script_sources is compiler-owned; use project-local script references".into(),
            );
        }
        let selected = manifest.level(Some(&level.id))?;
        let mut paths = std::collections::BTreeSet::new();
        for path in manifest
            .scripts
            .iter()
            .chain(&selected.scripts)
            .chain(&level.scripts)
        {
            path.require_role("scripts", "luau")?;
            if !paths.insert(path.as_str()) {
                continue;
            }
            if level.script_sources.len() >= 16 {
                return Err("A map supports at most 16 Luau modules".into());
            }
            level
                .script_sources
                .push(crate::engine::scripting::ScriptSource {
                    path: path.clone(),
                    source: read_script(path)?,
                });
        }
        Ok(())
    }

    pub(crate) fn verify_game_mode(&self, level: &LevelDef) -> Result<(), String> {
        if level.game_mode.is_some() {
            let mode = crate::engine::game_mode::GameMode::from_level(level);
            mode.verify_copy(&read_bounded_file(
                &self.resolve(&mode.project_path()?)?,
                crate::engine::game_mode::MAX_MODE_BYTES,
            )?)?;
        }
        Ok(())
    }

    pub(crate) fn validate_files(
        &self,
        new_level: Option<(&ProjectPath, u64)>,
    ) -> Result<(), String> {
        let mut files = Vec::new();
        let mut staged = new_level;
        for level in &self.manifest.levels {
            let limit = crate::engine::level::MAX_LEVEL_JSON_BYTES;
            if let Some((path, size)) = staged
                && path == &level.source
            {
                validate_size(path, size, limit)?;
                staged = None;
            } else {
                files.push((&level.source, limit));
            }
            files.extend(level.scripts.iter().map(|path| (path, MAX_SCRIPT_BYTES)));
            files.extend(
                level
                    .thumbnail
                    .iter()
                    .map(|path| (path, MAX_THUMBNAIL_BYTES)),
            );
        }
        files.extend(
            self.manifest
                .scripts
                .iter()
                .map(|path| (path, MAX_SCRIPT_BYTES)),
        );
        files.extend(
            self.manifest
                .thumbnail
                .iter()
                .map(|path| (path, MAX_THUMBNAIL_BYTES)),
        );
        if staged.is_some() {
            return Err("Staged level is missing from the candidate manifest".into());
        }
        for (path, limit) in files {
            let resolved = self
                .resolve(path)
                .map_err(|error| format!("Project file '{}': {error}", path.as_str()))?;
            let unreadable =
                |error| format!("Could not read project file '{}': {error}", path.as_str());
            let mut options = fs::OpenOptions::new();
            let _read = options.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt as _;
                let _flags = options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let mut file = options.open(&resolved).map_err(unreadable)?;
            let metadata = file.metadata().map_err(unreadable)?;
            if !metadata.is_file() {
                return Err(format!(
                    "Project file '{}' is no longer a regular file",
                    path.as_str()
                ));
            }
            validate_size(path, metadata.len(), limit)?;
            let mut first_byte = [0_u8];
            file.read_exact(&mut first_byte).map_err(unreadable)?;
        }
        Ok(())
    }
}

fn validate_size(path: &ProjectPath, size: u64, limit: u64) -> Result<(), String> {
    if size == 0 || size > limit {
        return Err(format!(
            "project file '{}' must contain 1..={limit} bytes",
            path.as_str()
        ));
    }
    Ok(())
}

/// Reads a regular file through a hard byte cap, including if it grows after
/// opening. Used for both standalone map sources and project metadata.
///
/// # Errors
/// Reports file/type/read errors or exceeded limits without an unbounded read.
pub fn read_bounded_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let before = fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !before.is_file() || before.len() > limit {
        return Err(format!(
            "{} must be a regular file of at most {limit} bytes",
            path.display()
        ));
    }
    let file = crate::engine::paths::open_regular(path, crate::engine::paths::FileLinks::Follow)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !metadata.is_file() || metadata.len() > limit {
        return Err(format!(
            "{} must be a regular file of at most {limit} bytes",
            path.display()
        ));
    }
    let mut bytes = Vec::new();
    let _read = file
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > limit {
        return Err(format!("{} exceeds {limit} bytes", path.display()));
    }
    Ok(bytes)
}
