//! Explicit project metadata operations, guarded by ordinary saves/conflict checks.
use super::{Document, member_publication, persistence, save::Attachment};
use crate::engine::project::{
    MANIFEST_NAME, ProjectFolder, ProjectLevel, ProjectManifest, ProjectPath,
};
use std::path::Path;

use crate::engine::level::{LevelDef, MAX_LEVEL_JSON_BYTES};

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

pub(super) fn require_unused(parent: &Path, name: &str) -> Result<(), String> {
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
}

impl StandaloneImport {
    fn read(path: &Path, project: Option<&Document>) -> Result<Self, String> {
        let read = || {
            let bytes = crate::engine::project::read_bounded_file(path, MAX_LEVEL_JSON_BYTES)?;
            if super::source::opening_charge(&bytes)? > super::MAX_DOCUMENT_HEAP_CHARGE {
                return Err(super::document_memory_error());
            }
            let raw = crate::engine::project::source::read_raw_level_source(&bytes)?;
            let level = member_publication::standalone_source(&raw)?;
            if let Some(document) = project {
                document.check_restored_script_owners(&raw, &level)?;
            }
            Ok(Self { bytes, level })
        };
        read().map_err(|error| format!("{}: {error}", path.display()))
    }

    fn member(&self) -> Result<ProjectLevel, String> {
        new_member(&self.level)
    }
}

pub(super) fn new_member(level: &LevelDef) -> Result<ProjectLevel, String> {
    Ok(ProjectLevel {
        id: level.id.clone(),
        source: ProjectPath::new(format!("levels/{}.json", level.id))?,
        display_name: level.name.clone(),
        description: String::new(),
        thumbnail: None,
        scripts: Vec::new(),
    })
}

impl Document {
    /// Imports one standalone JSON map under its stable ID. Current authored
    /// bytes are copied unchanged after source and dependency validation.
    ///
    /// # Errors
    /// Refuses duplicate IDs/files, invalid source, undeclared destinations and
    /// external script dependencies. A selection error can follow a successful commit.
    pub fn import_level(
        &mut self,
        source: &Path,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<String, String> {
        let imported = StandaloneImport::read(source, Some(self))?;
        crate::engine::project::validate_level_assets(&imported.level, catalog)?;
        self.publish_member(&imported.level, imported.bytes)?;
        Ok(imported.level.id)
    }

    pub(in crate::editor) fn open_json_copy(
        source: &Path,
        target: &Path,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<Self, String> {
        let imported = StandaloneImport::read(source, None)?;
        if !imported.level.transitions.is_empty() {
            return Err("This map declares destinations in an owning project. Open that project folder or import into a project containing those maps.".into());
        }
        crate::engine::project::validate_level_assets(&imported.level, catalog)?;
        crate::engine::scripting::check_level(&imported.level)?;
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
        let mode = level
            .game_mode
            .as_ref()
            .map(|_| crate::engine::game_mode::GameMode::from_level(level));
        persistence::publish_project(target, &manifest_bytes, &imported.bytes, mode.as_ref())?;
        Self::open(target)
    }

    /// Updates explicit permitted destinations in the ordinary per-level history.
    /// # Errors
    /// Refuses unknown or duplicate IDs and breaking existing action references.
    pub fn set_transitions(&mut self, value: &str) -> Result<bool, String> {
        let targets: Vec<_> = value
            .split(',')
            .map(str::trim)
            .filter(|candidate| !candidate.is_empty())
            .collect();
        if self
            .level()
            .transitions
            .iter()
            .map(String::as_str)
            .eq(targets.iter().copied())
        {
            return Ok(false);
        }
        for target in &targets {
            let _declared = self.manifest().level(Some(target))?;
        }
        let mut raw = self.raw().clone();
        drop(
            raw.as_object_mut()
                .ok_or("Invalid level")?
                .insert("transitions".into(), serde_json::json!(targets)),
        );
        self.accept_edit(raw)?;
        Ok(true)
    }

    pub(in crate::editor) fn selected_thumbnail(&self) -> Option<&ProjectPath> {
        let manifest = self.manifest();
        let record = manifest.level(Some(self.level_id())).ok()?;
        record.thumbnail.as_ref().or_else(|| {
            (self.level_id() == manifest.entry_level)
                .then_some(manifest.thumbnail.as_ref())
                .flatten()
        })
    }

    /// Copies a validated landscape PNG into the project's thumbnail folder and links it.
    /// # Errors
    /// Rejects malformed pixels or existing conflicting files without overwriting them.
    pub fn attach_thumbnail(&mut self, source: &std::path::Path) -> Result<(), String> {
        let bytes = crate::engine::project::read_bounded_file(
            source,
            crate::engine::package::project::MAX_THUMBNAIL_BYTES,
        )?;
        crate::engine::package::project::validate_thumbnail(&bytes)?;
        let name = format!(
            "thumbnails/{}.png",
            crate::engine::package::hash::sha256_hex(&bytes)
        );
        let destination = self.root().join(&name);
        let path = ProjectPath::new(name)?;
        let attachment = if super::save::available(self.root(), &destination)? {
            Some(Attachment::Thumbnail(destination, bytes))
        } else {
            if crate::engine::project::read_bounded_file(
                &self.project.resolve(&path)?,
                crate::engine::package::project::MAX_THUMBNAIL_BYTES,
            )? != bytes
            {
                return Err("Thumbnail destination conflict".into());
            }
            None
        };
        let mut manifest = self.manifest().clone();
        manifest
            .levels
            .iter_mut()
            .find(|member| member.id == self.level_id())
            .ok_or("Missing selected level")?
            .thumbnail = Some(path);
        if self.manifest() == &manifest && attachment.is_none() {
            return Ok(());
        }
        self.save_documents(true, Some(self.manifest_output(&manifest)?), attachment)
    }
    /// Removes the selected map image and its entry-only package fallback.
    /// Existing PNG files remain available to other map references and recovery.
    /// # Errors
    /// Refuses conflicts or invalid project metadata before publication.
    pub fn remove_thumbnail(&mut self) -> Result<(), String> {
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
        let mut manifest = self.manifest().clone();
        match field {
            "name" => manifest.name = value.into(),
            "display_name" | "member_description" => {
                let member = manifest
                    .levels
                    .iter_mut()
                    .find(|level| level.id == self.level_id())
                    .ok_or("Missing selected level")?;
                if field == "member_description" {
                    member.description = value.into();
                } else {
                    member.display_name = value.into();
                }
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
        let mut manifest = self.manifest().clone();
        manifest.menu_entry_only = entry_only;
        self.publish_manifest(&manifest)
    }

    /// Creates a starter level with a portable ID derived once from its title.
    /// # Errors
    /// Refuses existing files and IDs before publishing any pending edits.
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
        let bytes = persistence::starter_scene_bytes(&id, &title)?;
        let level = member_publication::standalone_level(&bytes)?;
        self.publish_member(&level, bytes)
    }

    fn publish_member(&mut self, level: &LevelDef, bytes: Vec<u8>) -> Result<(), String> {
        let member = new_member(level)?;
        let source = member.source.clone();
        let path = self.root().join(source.as_str());
        let mut manifest = self.manifest().clone();
        manifest.levels.push(member);
        manifest.validate()?;
        member_publication::check_levels_directory(self.root())?;
        require_unused(&self.root().join("levels"), &format!("{}.json", level.id))?;
        self.check_destinations(level)?;
        self.check_member_scripts(&manifest, level)?;
        crate::engine::loader::validate_live_level_assets(level)?;
        let size = u64::try_from(bytes.len()).map_err(|error| error.to_string())?;
        let (_, manifest_bytes) = self.prepare_manifest(&manifest, Some((&source, size)))?;
        self.save_documents(
            true,
            Some(manifest_bytes),
            Some(Attachment::Member { path, bytes, level }),
        )?;
        self.select_published_level(&level.id)
    }

    pub(super) fn check_member_scripts(
        &self,
        manifest: &ProjectManifest,
        level: &LevelDef,
    ) -> Result<(), String> {
        if !crate::engine::loader::script_calls(level).is_empty()
            || level.saving && !manifest.scripts.is_empty()
        {
            self.check_scope_sources(manifest, level.clone())?;
        }
        Ok(())
    }

    fn select_published_level(&mut self, id: &str) -> Result<(), String> {
        self.select_level(id).map_err(|error| {
            format!("Level '{id}' was published, but could not be selected: {error}")
        })
    }

    fn publish_manifest(&mut self, manifest: &ProjectManifest) -> Result<(), String> {
        if self.manifest() == manifest {
            return Ok(());
        }
        let bytes = self.manifest_output(manifest)?;
        self.save_documents(true, Some(bytes), None)
    }

    /// Apply typed metadata differences to the original shape. Editing a title
    /// must not materialize omitted defaults or drop explicit empty values.
    pub(super) fn manifest_output(&self, manifest: &ProjectManifest) -> Result<Vec<u8>, String> {
        Self::manifest_delta(&self.manifest_bytes, self.manifest(), manifest)
    }

    pub(super) fn manifest_delta(
        original: &[u8],
        current: &ProjectManifest,
        manifest: &ProjectManifest,
    ) -> Result<Vec<u8>, String> {
        use serde_json::Value;
        fn merge(raw: &mut Value, before: &Value, after: &Value) {
            if before == after {
                return;
            }
            match (raw, before, after) {
                (Value::Object(source), Value::Object(old), Value::Object(new)) => {
                    for key in old.keys().filter(|key| !new.contains_key(*key)) {
                        drop(source.remove(key));
                    }
                    for (key, value) in new {
                        if old.get(key) == Some(value) {
                            continue;
                        }
                        if let Some((entry, original)) = source.get_mut(key).zip(old.get(key)) {
                            merge(entry, original, value);
                        } else {
                            drop(source.insert(key.clone(), value.clone()));
                        }
                    }
                }
                (Value::Array(source), Value::Array(old), Value::Array(new)) => {
                    for ((entry, original), value) in source.iter_mut().zip(old).zip(new) {
                        merge(entry, original, value);
                    }
                    source.truncate(new.len());
                    source.extend(new.iter().skip(old.len()).cloned());
                }
                (source, _, value) => source.clone_from(value),
            }
        }
        let mut raw = serde_json::from_slice(original).map_err(|error| error.to_string())?;
        let before = serde_json::to_value(current).map_err(|error| error.to_string())?;
        let after = serde_json::to_value(manifest).map_err(|error| error.to_string())?;
        merge(&mut raw, &before, &after);
        let bytes = serde_json::to_vec_pretty(&raw).map_err(|error| error.to_string())?;
        if &ProjectManifest::from_json(&bytes)? != manifest {
            return Err("Could not preserve project metadata while applying this edit".into());
        }
        Ok(bytes)
    }

    fn prepare_manifest(
        &self,
        manifest: &ProjectManifest,
        new_level: Option<(&ProjectPath, u64)>,
    ) -> Result<(ProjectFolder, Vec<u8>), String> {
        self.check_manifest()?;
        let bytes = self.manifest_output(manifest)?;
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
}
