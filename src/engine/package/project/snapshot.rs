//! Validated editable inputs for one operation. Keep exact source bytes
//! separate from the typed snapshots consumed by the compiler.
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::{MAX_SOURCE_BYTES, source_limit, validate_thumbnail};
use crate::engine::level::LevelDef;
use crate::engine::project::{
    LevelSource, MANIFEST_NAME, ProjectFolder, ProjectManifest, ProjectPath, links::ProjectLinks,
    read_bounded_file,
};

pub type SourceFiles = BTreeMap<ProjectPath, Vec<u8>>;
pub type CapturedMembers = BTreeMap<String, CapturedMember>;

// A compact file can expand substantially into inline typed records. Limit
// retained decoded inputs; overflow members keep validated bytes and lazily
// decode only their typed view, without repeating source admission.
const MAX_RETAINED_LEVEL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct CapturedMember {
    level: Option<Box<LevelDef>>,
    scripts: Vec<ProjectPath>,
}

impl CapturedMember {
    // Do not retain a separate owned copy of every shared module per level.
    // Rehydrate only the member being used from the exact checked bytes.
    pub(crate) fn into_level(self, bytes: &[u8], files: &SourceFiles) -> Result<LevelDef, String> {
        let mut level = match self.level {
            Some(level) => *level,
            None => crate::engine::project::source::decode_level(bytes)?,
        };
        for path in self.scripts {
            level
                .script_sources
                .push(crate::engine::scripting::ScriptSource {
                    source: script_text(files.get(&path).ok_or("Missing captured script")?, &path)?,
                    path,
                });
        }
        Ok(level)
    }
}

fn script_text(bytes: &[u8], path: &ProjectPath) -> Result<String, String> {
    std::str::from_utf8(bytes)
        .map(str::to_owned)
        .map_err(|error| format!("{}: {error}", path.as_str()))
}

pub struct CapturedSources {
    pub files: SourceFiles,
    pub members: CapturedMembers,
    pub audio: BTreeSet<String>,
    pub selected_audio: crate::engine::audio::LevelAudio,
}

/// Validates and snapshots the complete declared editable file set without compiling.
/// # Errors
/// Returns confined source, script, transition or thumbnail errors.
pub fn snapshot(
    project: &ProjectFolder,
    check: &impl Fn() -> Result<(), String>,
) -> Result<BTreeMap<ProjectPath, Vec<u8>>, String> {
    let manifest = ProjectPath::new(MANIFEST_NAME.into())?;
    let bytes = read_bounded_file(&project.resolve(&manifest)?, source_limit(&manifest)?)?;
    if ProjectManifest::from_json(&bytes)? != *project.manifest() {
        return Err("Project manifest changed during validation; reopen and retry".into());
    }
    let captured = CapturedSources::capture(project, bytes, |_, _| false, check)?;
    if !CapturedSources::unchanged(project.root(), project, &captured.files, check)? {
        return Err("Project sources changed during validation. Reopen and retry.".into());
    }
    Ok(captured.files)
}

impl CapturedSources {
    /// The manifest bytes must be the ones used to open this folder.
    pub(crate) fn capture(
        project: &ProjectFolder,
        manifest_bytes: Vec<u8>,
        retain: impl Fn(&ProjectManifest, &str) -> bool,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<Self, String> {
        project.ensure_saved()?;
        let manifest = project.manifest();
        let mut inputs = Capture::default();
        inputs.insert(ProjectPath::new(MANIFEST_NAME.into())?, manifest_bytes)?;
        let mut members = BTreeMap::new();
        let mut links = ProjectLinks::default();
        let mut audio = BTreeSet::new();
        let mut selected_audio = crate::engine::audio::LevelAudio::default();
        let mut retained = 0_usize;
        for record in &manifest.levels {
            check()?;
            let LevelSource {
                bytes,
                mut level,
                path: _,
                raw: _,
            } = project.read_level_with(
                record,
                |_| Ok(()),
                |level| {
                    if level.game_mode.is_some() {
                        let mode = crate::engine::game_mode::GameMode::from_level(level);
                        mode.verify_copy(inputs.read(project, &mode.project_path()?, check)?)?;
                    }
                    Ok(())
                },
            )?;
            let level_bytes = bytes.len();
            inputs.insert(record.source.clone(), bytes)?;
            project.attach_scripts_from(&mut level, |path| {
                let module_bytes = inputs.read(project, path, check)?;
                script_text(module_bytes, path)
            })?;
            crate::engine::scripting::check_level(&level)?;
            links.record(&record.id, &level);
            selected_audio.include(&level);
            audio.extend(
                crate::engine::loader::authored_audio_references(&level)
                    .into_iter()
                    .map(str::to_owned),
            );
            if retain(manifest, &record.id) {
                let scripts = std::mem::take(&mut level.script_sources)
                    .into_iter()
                    .map(|source| source.path)
                    .collect();
                let retained_level =
                    if retained.saturating_add(level_bytes) <= MAX_RETAINED_LEVEL_BYTES {
                        retained = retained.saturating_add(level_bytes);
                        Some(Box::new(level))
                    } else {
                        None
                    };
                drop(members.insert(
                    record.id.clone(),
                    CapturedMember {
                        level: retained_level,
                        scripts,
                    },
                ));
            }
        }
        links.validate(check)?;
        for path in manifest
            .thumbnail
            .iter()
            .chain(manifest.levels.iter().flat_map(|record| &record.thumbnail))
        {
            let _bytes = inputs.read(project, path, check)?;
        }
        check()?;
        project.ensure_saved()?;
        Ok(Self {
            files: inputs.files,
            members,
            audio,
            selected_audio,
        })
    }

    /// Exact bytes on the same confined paths imply the same validation. Do
    /// not use mtimes, parsed equality or a second snapshot of different data.
    pub(crate) fn unchanged(
        input: &Path,
        project: &ProjectFolder,
        files: &SourceFiles,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<bool, String> {
        project.ensure_saved()?;
        let (root, _) = ProjectFolder::resolve_manifest(input)?;
        if root != project.root() {
            return Ok(false);
        }
        for (path, expected) in files {
            check()?;
            let current = read_bounded_file(&project.resolve(path)?, source_limit(path)?)?;
            if current != *expected {
                return Ok(false);
            }
        }
        project.ensure_saved()?;
        Ok(true)
    }
}

#[derive(Default)]
struct Capture {
    files: SourceFiles,
    portable: BTreeSet<String>,
    total: u64,
    scripts: usize,
}

impl Capture {
    fn insert(&mut self, path: ProjectPath, bytes: Vec<u8>) -> Result<(), String> {
        if !self.portable.insert(path.as_str().to_ascii_lowercase()) {
            return Err("Case-conflicting project source paths".into());
        }
        self.scripts = self
            .scripts
            .saturating_add(usize::from(path.as_str().starts_with("scripts/")));
        if self.portable.len() > 1024 || self.scripts > 256 {
            return Err("Project exceeds source/module file count limits".into());
        }
        self.total = self
            .total
            .saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
        if self.total > MAX_SOURCE_BYTES {
            return Err("Editable project sources exceed 64 MiB".into());
        }
        drop(self.files.insert(path, bytes));
        Ok(())
    }

    fn read(
        &mut self,
        project: &ProjectFolder,
        path: &ProjectPath,
        check: &impl Fn() -> Result<(), String>,
    ) -> Result<&[u8], String> {
        check()?;
        if !self.files.contains_key(path) {
            let bytes = read_bounded_file(&project.resolve(path)?, source_limit(path)?)?;
            if path.as_str().starts_with("thumbnails/") {
                validate_thumbnail(&bytes)?;
            }
            self.insert(path.clone(), bytes)?;
        }
        self.files
            .get(path)
            .map(Vec::as_slice)
            .ok_or_else(|| format!("Missing captured source: {}", path.as_str()))
    }
}
