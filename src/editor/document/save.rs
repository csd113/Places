//! A save is one project operation. Serialize and check every member, stage
//! complete files beside their destinations, then advance all savepoints together.
mod staged;
use super::{ChangeSet, Document, LevelDocument, member_publication};
use crate::engine::game_mode::GameMode;
use crate::engine::level::LevelDef;
use crate::engine::project::{MANIFEST_NAME, ProjectManifest};
use std::fs;
use std::path::{Path, PathBuf};

enum Output {
    Companion,
    Script(String),
    Level(String),
    Manifest,
}

pub(super) enum Attachment<'a> {
    Thumbnail(PathBuf, Vec<u8>),
    Member {
        path: PathBuf,
        bytes: Vec<u8>,
        level: &'a LevelDef,
    },
}

impl<'a> Attachment<'a> {
    const fn level(&self) -> Option<&'a LevelDef> {
        match self {
            Self::Thumbnail(_, _) => None,
            Self::Member {
                level,
                path: _,
                bytes: _,
            } => Some(*level),
        }
    }
}

struct Write<'a> {
    output: Output,
    path: PathBuf,
    original: Option<&'a [u8]>,
    bytes: Vec<u8>,
}

fn pending(root: &Path) -> Result<bool, String> {
    let path = root.join(crate::engine::project::PENDING_EDITOR_SAVE);
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

pub(super) fn ensure_idle(root: &Path) -> Result<(), String> {
    if pending(root)? {
        return Err("A project save is pending. Reopen in Places Editor to recover it.".into());
    }
    Ok(())
}

pub(super) fn recover(root: &Path) -> Result<bool, String> {
    if !pending(root)? {
        return Ok(false);
    }
    let _writer = member_publication::recovery_lock(root)?;
    if !pending(root)? {
        return Ok(false);
    }
    member_publication::ensure_idle(root)?;
    staged::recover(root).map_err(|error| {
        format!(
            "Could not recover the interrupted save at {}. Keep the project and its staged files together. {error}",
            root.display()
        )
    })?;
    Ok(true)
}

/// New files always live one level below the canonical project root.
/// Reject a redirected parent or a case-only alias even on a case-sensitive disk.
pub(super) fn available(root: &Path, path: &Path) -> Result<bool, String> {
    let parent = path.parent().ok_or("Missing project folder")?;
    if parent.parent() != Some(root)
        || fs::canonicalize(root).map_err(|error| error.to_string())? != root
    {
        return Err("Project file must be inside the opened project".into());
    }
    let folder = parent.file_name().ok_or("Invalid project folder")?;
    let name = path.file_name().ok_or("Invalid project filename")?;
    match parent.symlink_metadata() {
        Ok(info) => {
            if !info.is_dir()
                || fs::canonicalize(parent).map_err(|error| error.to_string())? != parent
            {
                return Err(format!(
                    "{} is not an ordinary project folder",
                    parent.display()
                ));
            }
        }
        Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {
            for item in fs::read_dir(root).map_err(|error| error.to_string())? {
                let entry = item.map_err(|error| error.to_string())?;
                if entry.file_name().eq_ignore_ascii_case(folder) {
                    return Err(format!(
                        "Folder name conflicts with {}",
                        entry.path().display()
                    ));
                }
            }
            return Ok(true);
        }
        Err(error) => return Err(error.to_string()),
    }
    for item in fs::read_dir(parent).map_err(|error| error.to_string())? {
        if item
            .map_err(|error| error.to_string())?
            .file_name()
            .eq_ignore_ascii_case(name)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Document {
    fn members(&self, all: bool) -> impl Iterator<Item = &LevelDocument> {
        std::iter::once(&self.selected).chain(self.other_levels.values().filter(move |_| all))
    }

    fn preflight(&self, all: bool, added: Option<&LevelDef>) -> Result<(), String> {
        self.manifest().validate()?;
        self.check_manifest()?;
        for document in self.members(true) {
            document.preflight(&self.project)?;
            self.check_script_links(document)?;
        }
        self.check_saved_links(all, added)?;
        self.preflight_scripts()
    }

    fn write_mode(&self, level: &LevelDef, writes: &mut Vec<Write<'_>>) -> Result<(), String> {
        if level.game_mode.is_none() {
            return Ok(());
        }
        let mode = GameMode::from_level(level);
        let path = self.root().join(mode.project_path()?.as_str());
        if !available(self.root(), &path)? {
            self.project.verify_game_mode(level)?;
        } else if !writes.iter().any(|write| write.path == path) {
            writes.push(Write {
                output: Output::Companion,
                path,
                original: None,
                bytes: mode.bytes()?,
            });
        }
        Ok(())
    }

    fn writes(
        &self,
        all: bool,
        manifest: Option<Vec<u8>>,
        attachment: Option<Attachment<'_>>,
    ) -> Result<Vec<Write<'_>>, String> {
        let mut writes = Vec::new();
        if let Some(companion) = attachment {
            let (path, bytes) = match companion {
                Attachment::Thumbnail(path, bytes) => (path, bytes),
                Attachment::Member { path, bytes, level } => {
                    self.write_mode(level, &mut writes)?;
                    (path, bytes)
                }
            };
            writes.push(Write {
                output: Output::Companion,
                path,
                original: None,
                bytes,
            });
        }
        let mut levels = Vec::new();
        for document in self.members(all).filter(|member| member.is_dirty()) {
            let level = document.level();
            self.write_mode(level, &mut writes)?;
            levels.push(Write {
                output: Output::Level(level.id.clone()),
                path: document.path.clone(),
                original: Some(&document.disk_bytes),
                bytes: document.save_bytes()?,
            });
        }
        let candidate = manifest
            .as_deref()
            .map(ProjectManifest::from_json)
            .transpose()?;
        for (name, script) in &self.scripts {
            // A creation that has been undone keeps its text available to redo.
            // Hand-edited text is retained on explicit save even after unlinking.
            let added_to_manifest = candidate.as_ref().is_some_and(|project| {
                project
                    .scripts
                    .iter()
                    .chain(project.levels.iter().flat_map(|entry| &entry.scripts))
                    .any(|path| path.as_str() == name)
            });
            if script.is_dirty() || script.pending && (self.linked(name, all) || added_to_manifest)
            {
                writes.push(Write {
                    output: Output::Script(name.clone()),
                    path: script.path.clone(),
                    original: (!script.pending).then_some(script.disk.as_slice()),
                    bytes: script.text.as_bytes().to_vec(),
                });
            }
        }
        writes.append(&mut levels);
        if let Some(bytes) = manifest.filter(|bytes| bytes != &self.manifest_bytes) {
            writes.push(Write {
                output: Output::Manifest,
                path: self.root().join(MANIFEST_NAME),
                original: Some(&self.manifest_bytes),
                bytes,
            });
        }
        Ok(writes)
    }

    pub(super) fn save_documents(
        &mut self,
        all: bool,
        manifest: Option<Vec<u8>>,
        attachment: Option<Attachment<'_>>,
    ) -> Result<(), String> {
        let _writer = member_publication::lock(self.root())?;
        member_publication::ensure_idle(self.root())?;
        let added = attachment.as_ref().and_then(Attachment::level);
        self.preflight(all, added)?;
        let mut staged = self
            .writes(all, manifest, attachment)?
            .into_iter()
            .map(|write| staged::Staged::prepare(self.root(), write))
            .collect::<Result<Vec<_>, String>>()?;
        if staged.is_empty() {
            return Ok(());
        }
        self.preflight(all, added)?;
        let mut published_project = None;
        let metadata = staged
            .iter()
            .find(|item| matches!(item.output, Output::Manifest))
            .map(|item| item.bytes.clone());
        staged::publish(self.root(), &self.manifest_bytes, &mut staged, || {
            if let Some(bytes) = metadata.as_deref() {
                let candidate = self.project.with_manifest(bytes, None)?;
                if let Some(level) = added {
                    candidate.verify_game_mode(level)?;
                    self.check_member_scripts(candidate.manifest(), level)?;
                }
                published_project = Some(candidate);
            } else {
                self.check_manifest()?;
            }
            for member in self.members(all).filter(|member| member.is_dirty()) {
                self.project.verify_game_mode(member.level())?;
                self.project.verify_flicker_scripts(member.raw())?;
            }
            Ok(())
        })?;
        for item in staged {
            if let Some(observer) = self.saved_output.as_deref() {
                item.notify(observer);
            }
            match item.output {
                Output::Companion => {}
                Output::Script(name) => {
                    if let Some(script) = self.scripts.get_mut(&name) {
                        script.disk = item.bytes;
                        script.pending = false;
                    }
                }
                Output::Level(member) => {
                    if member == self.level_id() {
                        self.selected.mark_saved(item.bytes);
                    } else if let Some(level) = self.other_levels.get_mut(&member) {
                        level.mark_saved(item.bytes);
                    }
                }
                Output::Manifest => self.manifest_bytes = item.bytes,
            }
        }
        if let Some(project) = published_project {
            self.project = project;
            self.changed(ChangeSet::metadata());
        }
        self.published_edits = true;
        Ok(())
    }
}
