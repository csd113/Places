//! Explicit project metadata operations, guarded by ordinary saves/conflict checks.
use super::{Document, member_publication, persistence};
use crate::engine::project::{
    MANIFEST_NAME, ProjectFolder, ProjectLevel, ProjectManifest, ProjectPath,
};
use std::io::Write as _;
use std::path::Path;

use crate::engine::level::{LEVEL_FORMAT_VERSION, LEVEL_SCHEMA, LevelDef, MAX_LEVEL_JSON_BYTES};

#[derive(Clone)]
pub(in crate::editor) struct NewLevel {
    pub id: String,
    pub title: String,
}

impl NewLevel {
    pub(in crate::editor) fn parse(input: &str) -> Result<Self, String> {
        if input.bytes().any(|b| !(32..=126).contains(&b)) {
            return Err(
                "Use printable ASCII only. The editor font cannot show other characters.".into(),
            );
        }
        let title = input.trim();
        if title.is_empty() || title.len() > 96 || !title.bytes().any(|b| b.is_ascii_alphanumeric())
        {
            return Err("Enter a name of up to 96 characters with a letter or number.".into());
        }
        if title.contains('/') || ProjectPath::new(title.into()).is_err() {
            return Err("Choose a portable name without path separators, reserved filenames or a final dot.".into());
        }
        let id = title.to_ascii_lowercase().replace(
            |c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'),
            "_",
        );
        crate::engine::project::validate_id(&id)?;
        Ok(Self {
            id,
            title: title.into(),
        })
    }

    pub(in crate::editor) fn check_folder(&self, parent: &Path) -> Result<(), String> {
        require_unused(parent, &self.id)
    }

    pub(in crate::editor) fn create(&self, parent: &Path) -> Result<Document, String> {
        self.check_folder(parent)?;
        let path = parent.join(&self.id);
        persistence::create_project(&path, &self.id, &self.title, Some(&self.title))?;
        Document::open(&path)
    }
}

fn require_unused(parent: &Path, name: &str) -> Result<(), String> {
    for entry in std::fs::read_dir(parent).map_err(|error| error.to_string())? {
        let item = entry.map_err(|error| error.to_string())?;
        if item.file_name().eq_ignore_ascii_case(name) {
            return Err(format!(
                "{} already exists. Choose a different name.",
                item.path().display()
            ));
        }
    }
    Ok(())
}

struct StandaloneImport {
    bytes: Vec<u8>,
    level: LevelDef,
    upgraded: bool,
}

impl StandaloneImport {
    fn read(path: &Path) -> Result<Self, String> {
        let read = || {
            let mut bytes = crate::engine::project::read_bounded_file(path, MAX_LEVEL_JSON_BYTES)?;
            if super::source::opening_charge(&bytes)? > super::MAX_DOCUMENT_HEAP_CHARGE {
                return Err(super::document_memory_error());
            }
            let mut raw = crate::engine::project::source::read_raw_level_source(&bytes)?;
            let upgraded = if let Some(object) = raw.as_object_mut()
                && !object.contains_key("schema")
            {
                // The October 2026 revision reset changed only this header in
                // the format-3 authored sources. Do not guess earlier layouts.
                if object
                    .get("format_version")
                    .and_then(serde_json::Value::as_u64)
                    != Some(3)
                    || object.contains_key("room")
                {
                    return Err("Unsupported legacy level header. Only standalone format 3 can be upgraded to places-level revision 1.".into());
                }
                drop(object.insert("schema".into(), LEVEL_SCHEMA.into()));
                drop(object.insert("format_version".into(), LEVEL_FORMAT_VERSION.into()));
                bytes = persistence::scene_bytes(&raw, true)?;
                true
            } else {
                false
            };
            let level = member_publication::standalone_level(&bytes)?;
            Ok(Self {
                bytes,
                level,
                upgraded,
            })
        };
        read().map_err(|error| format!("{}: {error}", path.display()))
    }

    fn member(&self) -> Result<ProjectLevel, String> {
        let level = &self.level;
        Ok(ProjectLevel {
            id: level.id.clone(),
            source: ProjectPath::new(format!("levels/{}.json", level.id))?,
            display_name: level.name.clone(),
            description: String::new(),
            thumbnail: None,
            scripts: Vec::new(),
        })
    }
}

impl Document {
    /// Imports one standalone JSON map under its stable ID. Current authored
    /// bytes are unchanged. A supported legacy header is upgraded in the copy.
    ///
    /// # Errors
    /// Refuses duplicate IDs/files, invalid source, undeclared destinations and
    /// external script dependencies. A selection error can follow a successful commit.
    pub fn import_level(&mut self, source: &Path) -> Result<String, String> {
        let imported = StandaloneImport::read(source)?;
        let mut manifest = self.manifest().clone();
        let member = imported.member()?;
        let target = member.source.clone();
        manifest.levels.push(member);
        manifest.validate()?;
        for destination in &imported.level.transitions {
            let _declared = manifest.level(Some(destination))?;
        }
        self.save_all()?;
        self.publish_member(&manifest, &target, &imported.bytes, Some(&imported.level))?;
        self.select_published_level(&imported.level.id)?;
        Ok(imported.level.id)
    }

    pub(in crate::editor) fn open_json_copy(
        source: &Path,
        target: &Path,
    ) -> Result<(Self, bool), String> {
        let imported = StandaloneImport::read(source)?;
        if !imported.level.transitions.is_empty() {
            return Err("This map declares destinations in an owning project. Open that project folder or import into a project containing those maps.".into());
        }
        let level = &imported.level;
        let member = imported.member()?;
        let manifest = ProjectManifest {
            schema: crate::engine::project::PROJECT_SCHEMA.into(),
            project_format: crate::engine::project::PROJECT_FORMAT_VERSION,
            package_version: level.package_version,
            id: level.id.clone(),
            name: level.name.clone(),
            author: level.author.clone(),
            description: String::new(),
            thumbnail: None,
            entry_level: level.id.clone(),
            menu_entry_only: false,
            levels: vec![member],
            scripts: Vec::new(),
        };
        manifest.validate()?;
        let manifest_bytes =
            serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
        let staging = crate::engine::package::archive::create_temporary_directory(target)?;
        let result = (|| {
            std::fs::create_dir(staging.join("levels")).map_err(|error| error.to_string())?;
            persistence::atomic_create(
                &staging.join(manifest.level(None)?.source.as_str()),
                &imported.bytes,
            )?;
            drop(super::game_modes::publish_copy(&staging, level)?);
            persistence::atomic_create(&staging.join(MANIFEST_NAME), &manifest_bytes)?;
            drop(Self::open(&staging)?);
            crate::engine::package::archive::rename_noreplace(&staging, target)
                .map_err(|error| format!("Could not create project {}: {error}", target.display()))
        })();
        if let Err(error) = result {
            return match std::fs::remove_dir_all(&staging) {
                Ok(()) => Err(error),
                Err(cleanup) => Err(format!(
                    "{error}; could not clean staging {}: {cleanup}",
                    staging.display()
                )),
            };
        }
        Self::open(target).map(|document| (document, imported.upgraded))
    }

    /// Updates explicit permitted destinations in the ordinary per-level history.
    /// # Errors
    /// Refuses unknown or duplicate IDs and breaking existing action references.
    pub fn set_transitions(&mut self, value: &str) -> Result<(), String> {
        let targets: Vec<_> = value
            .split(',')
            .map(str::trim)
            .filter(|candidate| !candidate.is_empty())
            .collect();
        for target in &targets {
            let _declared = self.manifest().level(Some(target))?;
        }
        let mut raw = self.raw().clone();
        drop(
            raw.as_object_mut()
                .ok_or("Invalid level")?
                .insert("transitions".into(), serde_json::json!(targets)),
        );
        self.accept_edit(raw)
    }

    /// Copies a validated landscape PNG into the project's thumbnail folder and links it.
    /// # Errors
    /// Rejects malformed pixels or existing conflicting files without overwriting them.
    pub fn attach_thumbnail(&mut self, source: &std::path::Path) -> Result<(), String> {
        self.save_all()?;
        let bytes = crate::engine::project::read_bounded_file(
            source,
            crate::engine::package::project::MAX_THUMBNAIL_BYTES,
        )?;
        crate::engine::package::project::validate_thumbnail(&bytes)?;
        let name = format!(
            "thumbnails/{}.png",
            crate::engine::package::hash::sha256_hex(&bytes)
        );
        let directory = self.root().join("thumbnails");
        if directory
            .symlink_metadata()
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            return Err("Thumbnail directory must not be a symlink".into());
        }
        std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
        let destination = self.root().join(&name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&destination)
        {
            Ok(mut file) => file
                .write_all(&bytes)
                .and_then(|()| file.sync_all())
                .map_err(|e| e.to_string())?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if destination
                    .symlink_metadata()
                    .map_err(|e| e.to_string())?
                    .file_type()
                    .is_symlink()
                    || crate::engine::project::read_bounded_file(
                        &destination,
                        crate::engine::package::project::MAX_THUMBNAIL_BYTES,
                    )? != bytes
                {
                    return Err("Thumbnail destination conflict".into());
                }
            }
            Err(error) => return Err(error.to_string()),
        }
        self.update_manifest("thumbnail", &name)
    }
    /// Removes the selected map image and its entry-only package fallback.
    /// Existing PNG files remain available to other map references and recovery.
    /// # Errors
    /// Refuses conflicts or invalid project metadata before publication.
    pub fn remove_thumbnail(&mut self) -> Result<(), String> {
        self.save_all()?;
        let mut manifest = self.manifest().clone();
        manifest
            .levels
            .iter_mut()
            .find(|level| level.id == self.level_id())
            .ok_or("Missing selected level")?
            .thumbnail = None;
        if self.level_id() == manifest.entry_level {
            manifest.thumbnail = None;
        }
        self.publish_manifest(&manifest)
    }

    /// Saves edits and atomically changes supported project metadata.
    /// # Errors
    /// Refuses conflicts or invalid metadata without changing the manifest.
    pub fn update_manifest(&mut self, field: &str, value: &str) -> Result<(), String> {
        self.save_all()?;
        let mut manifest = self.manifest().clone();
        match field {
            "name" => manifest.name = value.into(),
            "display_name" => {
                manifest
                    .levels
                    .iter_mut()
                    .find(|level| level.id == self.level_id())
                    .ok_or("Missing selected level")?
                    .display_name = value.into();
            }
            "author" => manifest.author = value.into(),
            "package_version" => manifest.package_version = value.to_string().try_into()?,
            "description" => manifest.description = value.into(),
            "entry_level" => manifest.entry_level = value.into(),
            "thumbnail" => {
                let path = if value.is_empty() {
                    None
                } else {
                    Some(ProjectPath::new(value.into())?)
                };
                if let Some(thumbnail_path) = &path {
                    thumbnail_path.require_role("thumbnails", "png")?;
                    let bytes = crate::engine::project::read_bounded_file(
                        &self.project.resolve(thumbnail_path)?,
                        crate::engine::package::project::MAX_THUMBNAIL_BYTES,
                    )?;
                    crate::engine::package::project::validate_thumbnail(&bytes)?;
                }
                manifest
                    .levels
                    .iter_mut()
                    .find(|level| level.id == self.level_id())
                    .ok_or("Missing selected level")?
                    .thumbnail = path;
            }
            _ => return Err("Unsupported project metadata field".into()),
        }
        self.publish_manifest(&manifest)
    }

    /// Saves edits and changes only the project's visible menu membership.
    /// # Errors
    /// Refuses external manifest changes or invalid metadata before publication.
    pub fn set_menu_entry_only(&mut self, entry_only: bool) -> Result<(), String> {
        self.save_all()?;
        let mut manifest = self.manifest().clone();
        manifest.menu_entry_only = entry_only;
        self.publish_manifest(&manifest)
    }

    /// Creates a starter level with a portable ID derived once from its title.
    /// # Errors
    /// Refuses existing files/IDs. A late failure preserves the unlisted source.
    pub fn add_level(&mut self, name: &str) -> Result<(), String> {
        let NewLevel { id, title } = NewLevel::parse(name)?;
        if self
            .manifest()
            .levels
            .iter()
            .any(|level| level.display_name.trim().eq_ignore_ascii_case(&title))
        {
            return Err("A level already has that title. Choose a different name.".into());
        }
        let mut manifest = self.manifest().clone();
        let source = ProjectPath::new(format!("levels/{id}.json"))?;
        manifest.levels.push(ProjectLevel {
            id: id.clone(),
            source: source.clone(),
            display_name: title.clone(),
            description: String::new(),
            thumbnail: None,
            scripts: Vec::new(),
        });
        let bytes = persistence::starter_scene_bytes(&id, &title)?;
        let size = u64::try_from(bytes.len()).map_err(|error| error.to_string())?;
        member_publication::check_levels_directory(self.root())?;
        drop(self.prepare_manifest(&manifest, Some((&source, size)))?);
        require_unused(&self.root().join("levels"), &format!("{id}.json"))?;
        self.save_all()?;
        self.publish_member(&manifest, &source, &bytes, None)?;
        self.select_published_level(&id)
    }

    fn publish_member(
        &mut self,
        manifest: &ProjectManifest,
        source: &ProjectPath,
        bytes: &[u8],
        imported: Option<&crate::engine::level::LevelDef>,
    ) -> Result<(), String> {
        let root = self.root().to_path_buf();
        let _writer = member_publication::lock(&root)?;
        member_publication::check_levels_directory(&root)?;
        let size = u64::try_from(bytes.len()).map_err(|error| error.to_string())?;
        let (candidate, manifest_bytes) = self.prepare_manifest(manifest, Some((source, size)))?;
        let path = root.join(source.as_str());
        match path.symlink_metadata() {
            Ok(_) => return Err(format!("Level source already exists: {}", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("Could not inspect {}: {error}", path.display())),
        }
        let member = manifest.levels.last().ok_or("Missing new project member")?;
        if imported.is_none() {
            require_unused(&root.join("levels"), &format!("{}.json", member.id))?;
        }
        member_publication::stage(&root, &self.manifest_bytes, &manifest_bytes, member, bytes)?;
        let publication = (|| {
            if let Some(level) = imported {
                drop(super::game_modes::publish_copy(&root, level)?);
                persistence::atomic_create(&path, bytes)?;
            } else {
                persistence::write_unlisted_member(&path, bytes)?;
            }
            // Preserve the source when the current session cannot finish.
            self.commit_manifest(candidate, manifest_bytes)
                .map_err(|error| {
                    format!(
                        "{error}; Inspect the unlisted source at {} before retrying",
                        path.display()
                    )
                })
        })();
        match publication {
            Ok(()) => {
                // An already-committed record can be retired on the next open.
                self.recovery_notice = member_publication::finish(&root).err();
                Ok(())
            }
            Err(error) => Err(member_publication::cancel(&root, error)),
        }
    }

    fn select_published_level(&mut self, id: &str) -> Result<(), String> {
        self.select_level(id).map_err(|error| {
            format!("Level '{id}' was published, but could not be selected: {error}")
        })
    }

    fn publish_manifest(&mut self, manifest: &ProjectManifest) -> Result<(), String> {
        let _writer = member_publication::lock(self.root())?;
        let (candidate, bytes) = self.prepare_manifest(manifest, None)?;
        self.commit_manifest(candidate, bytes)
    }

    fn prepare_manifest(
        &self,
        manifest: &ProjectManifest,
        new_level: Option<(&ProjectPath, u64)>,
    ) -> Result<(ProjectFolder, Vec<u8>), String> {
        self.check_manifest()?;
        let bytes = serde_json::to_vec_pretty(manifest).map_err(|error| error.to_string())?;
        let candidate = self.project.with_manifest(&bytes, new_level)?;
        Ok((candidate, bytes))
    }

    pub(super) fn check_manifest(&self) -> Result<(), String> {
        if !self
            .root()
            .join(MANIFEST_NAME)
            .symlink_metadata()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            return Err("Project manifest must be a regular file".into());
        }
        if persistence::read_manifest(&self.project)? != self.manifest_bytes {
            return Err("Manifest changed outside the editor; reopen first".into());
        }
        Ok(())
    }

    pub(super) fn commit_manifest(
        &mut self,
        candidate: ProjectFolder,
        bytes: Vec<u8>,
    ) -> Result<(), String> {
        candidate.validate_files(None)?;
        self.check_manifest()?;
        persistence::atomic_replace(&self.root().join(MANIFEST_NAME), &bytes)?;
        self.project = candidate;
        self.published_edits |= self.manifest_bytes != bytes;
        self.manifest_bytes = bytes;
        Ok(())
    }
}
