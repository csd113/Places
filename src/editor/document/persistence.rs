use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use super::{ChangeSet, history::History, identity::IdentityMap};
use crate::engine::level::{LevelDef, MAX_LEVEL_JSON_BYTES};
use crate::engine::project::{
    MANIFEST_NAME, MAX_MANIFEST_BYTES, ProjectFolder, ProjectManifest, read_bounded_file, source,
};

static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(super) struct LevelDocument {
    raw: Value,
    level: LevelDef,
    byte_count: usize,
    history: History,
    pub(super) identities: IdentityMap,
    pub(super) objects: Vec<super::ObjectInfo>,
    dirty: bool,
    pub(super) path: PathBuf,
    saved: Value,
    pub(super) disk_bytes: Vec<u8>,
}

impl LevelDocument {
    pub(super) fn open(
        project: &ProjectFolder,
        id: Option<&str>,
        mut admit: impl FnMut(usize) -> Result<(), String>,
    ) -> Result<Self, String> {
        let source = project
            .read_level_with_admission(id, |bytes| admit(super::source::opening_charge(bytes)?))?;
        let crate::engine::project::LevelSource {
            path,
            bytes: disk_bytes,
            raw,
            level,
        } = source;
        let byte_count = disk_bytes.len();
        admit(
            super::history::value_heap_charge(&raw)
                .saturating_mul(2)
                .saturating_add(disk_bytes.capacity())
                .saturating_add(byte_count.saturating_mul(2)),
        )?;
        let opened = Self {
            objects: super::objects::enumerate(&level),
            dirty: false,
            identities: IdentityMap::open(&raw),
            saved: raw.clone(),
            raw,
            level,
            byte_count,
            history: History::default(),
            path,
            disk_bytes,
        };
        admit(opened.heap_charge())?;
        Ok(opened)
    }

    pub(super) const fn raw(&self) -> &Value {
        &self.raw
    }

    pub(super) const fn level(&self) -> &LevelDef {
        &self.level
    }

    pub(super) const fn byte_count(&self) -> usize {
        self.byte_count
    }

    pub(super) const fn history(&self) -> &History {
        &self.history
    }

    // Only the edit gate and validated history restoration can install a new
    // raw/typed pair. Save uses that pair, but still checks live dependencies.
    pub(super) fn install_edit(
        &mut self,
        edited: Value,
        level: LevelDef,
        byte_count: usize,
        renamed: Option<super::ObjectId>,
    ) -> ChangeSet {
        let mut timing = crate::engine::perf::loading::StageTimer::new("editor-edit-install");
        let objects = super::objects::enumerate(&level);
        let identities = self.identities.remap(&self.raw, &edited, &objects, renamed);
        let changes = ChangeSet::between(
            &self.raw,
            &edited,
            &self.objects,
            &objects,
            identities.selected != self.identities.selected,
        );
        let old = std::mem::replace(&mut self.raw, edited);
        let ids = std::mem::replace(&mut self.identities, identities);
        self.history.edit(old, ids, self.byte_count);
        self.byte_count = byte_count;
        self.level = level;
        self.objects = objects;
        self.dirty = self.raw != self.saved;
        timing.step("history-install");
        changes
    }

    pub(super) fn restore_history(&mut self, redo: bool, level: LevelDef) -> Option<ChangeSet> {
        let mut timing = crate::engine::perf::loading::StageTimer::new("editor-history");
        let candidate = self.history.candidate(redo)?;
        let objects = super::objects::enumerate(&level);
        let changes = ChangeSet::between(&self.raw, candidate, &self.objects, &objects, true);
        timing.step("changes");
        self.byte_count =
            self.history
                .restore(redo, &mut self.raw, &mut self.identities, self.byte_count)?;
        self.level = level;
        self.objects = objects;
        self.dirty = self.raw != self.saved;
        timing.step("restore");
        Some(changes)
    }

    pub(super) fn heap_charge(&self) -> usize {
        super::history::value_heap_charge(&self.raw)
            .saturating_add(super::history::value_heap_charge(&self.saved))
            .saturating_add(self.disk_bytes.capacity())
            .saturating_add(self.byte_count.saturating_mul(2))
            .saturating_add(self.history.heap_charge())
            .saturating_add(self.identities.heap_charge())
    }

    pub(super) const fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn check_source(&self, project: &ProjectFolder) -> Result<(), String> {
        let source = &project.manifest().level(Some(&self.level.id))?.source;
        let resolved = project.resolve(source)?;
        if resolved != self.path {
            return Err(format!(
                "Source path changed outside the editor: {}",
                self.path.display()
            ));
        }
        if read_bounded_file(&resolved, MAX_LEVEL_JSON_BYTES)? != self.disk_bytes {
            return Err(format!(
                "Source changed outside the editor; reopen before saving: {}",
                self.path.display()
            ));
        }
        Ok(())
    }

    pub(super) fn preflight(&self, project: &ProjectFolder) -> Result<(), String> {
        self.check_source(project)?;
        super::game_modes::verify_saved_copy(project, &self.saved)?;
        crate::engine::loader::validate_live_level_assets(&self.level)
            .map_err(|error| format!("{}: {error}", self.path.display()))
    }

    pub(super) fn save_bytes(&self) -> Result<Vec<u8>, String> {
        scene_bytes(&self.raw, true)
            .map_err(|error| format!("Could not save level {}: {error}", self.path.display()))
    }

    pub(super) fn mark_saved(&mut self, bytes: Vec<u8>) {
        self.disk_bytes = bytes;
        self.saved.clone_from(&self.raw);
        self.dirty = false;
    }
}

// Bound the formatting attempt itself: nested values can make pretty JSON
// much larger than the compact form admitted by validate_raw.
struct SceneBytes {
    bytes: Vec<u8>,
    limit: u64,
}

impl SceneBytes {
    const fn new(limit: u64) -> Self {
        Self {
            bytes: Vec::new(),
            limit,
        }
    }
}

impl io::Write for SceneBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let size = self.bytes.len().saturating_add(bytes.len());
        if u64::try_from(size).unwrap_or(u64::MAX) > self.limit {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn scene_bytes(raw: &Value, trailing_newline: bool) -> Result<Vec<u8>, String> {
    let mut pretty =
        SceneBytes::new(MAX_LEVEL_JSON_BYTES.saturating_sub(u64::from(trailing_newline)));
    match serde_json::to_writer_pretty(&mut pretty, raw) {
        Ok(()) => {
            if trailing_newline {
                pretty.bytes.push(b'\n');
            }
            return Ok(pretty.bytes);
        }
        Err(error) if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) => {}
        Err(error) => return Err(format!("Level JSON: {error}")),
    }

    // Compact JSON has no trailing newline, so a valid scene whose compact
    // representation is exactly at the limit can still be saved and reopened.
    drop(pretty);
    let mut compact = SceneBytes::new(MAX_LEVEL_JSON_BYTES);
    serde_json::to_writer(&mut compact, raw).map_err(|error| {
        if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
            "Level source exceeds the engine source limit".into()
        } else {
            format!("Level JSON: {error}")
        }
    })?;
    // The fallback may allow a fragmented scene that previously could not
    // be published. Apply the same fresh-open admission before replacing it.
    if super::source::opening_charge(&compact.bytes)? > super::MAX_DOCUMENT_HEAP_CHARGE {
        return Err("Compact level source exceeds the editor's reopen memory budget".into());
    }
    Ok(compact.bytes)
}

pub(super) fn read_manifest(project: &ProjectFolder) -> Result<Vec<u8>, String> {
    let manifest = fs::canonicalize(project.root().join(MANIFEST_NAME))
        .map_err(|error| format!("Project manifest: {error}"))?;
    if !manifest.starts_with(project.root()) {
        return Err("Project manifest now escapes the project root".into());
    }
    read_bounded_file(&manifest, MAX_MANIFEST_BYTES)
}

pub(super) fn validate_raw(raw: &Value, expected_id: &str) -> Result<(LevelDef, usize), String> {
    let mut timing = crate::engine::perf::loading::StageTimer::new("editor-validate");
    let bytes = serde_json::to_vec(raw).map_err(|error| format!("Level JSON: {error}"))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_LEVEL_JSON_BYTES {
        return Err("Level source exceeds the engine source limit".into());
    }
    timing.step("serialize");
    let level = source::decode_level(&bytes)?;
    timing.step("deserialize");
    source::validate_level_source(raw, &level)?;
    if level.id != expected_id {
        return Err("The scene ID must match its project level ID".into());
    }
    timing.step("scene-and-metadata");
    Ok((level, bytes.len()))
}

pub(super) fn create_project(
    path: &Path,
    id: &str,
    name: &str,
    title: Option<&str>,
) -> Result<(), String> {
    let relative = format!("levels/{id}.json");
    let member = title.map_or_else(
        || serde_json::json!({"id": id, "source": relative}),
        |display_name| serde_json::json!({"id": id, "source": relative, "display_name": display_name}),
    );
    let manifest = serde_json::json!({
        "schema": "places-project", "project_format": 1_u32,
        "package_version": "1.0.0",
        "id": id, "name": name, "entry_level": id,
        "levels": [member]
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|error| error.to_string())?;
    let source_bytes = starter_scene_bytes(id, name)?;
    publish_project(path, &manifest_bytes, &source_bytes, None)
}

/// Starter rooms and standalone copies share a no-clobber directory commit.
/// Only expose a complete project that the normal document reader accepts.
pub(super) fn publish_project(
    path: &Path,
    manifest_bytes: &[u8],
    source: &[u8],
    mode: Option<&crate::engine::game_mode::GameMode>,
) -> Result<(), String> {
    use crate::engine::package::archive;
    let manifest = ProjectManifest::from_json(manifest_bytes)?;
    let member = manifest.level(None)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let directory = fs::canonicalize(parent).map_err(|e| e.to_string())?;
    let name = path.file_name().ok_or("Choose a new project folder")?;
    let target = directory.join(name);
    let available = || -> Result<(), String> {
        if fs::canonicalize(parent).map_err(|e| e.to_string())? != directory {
            return Err("The destination folder changed while creating this project.".into());
        }
        if let Some(text) = name.to_str() {
            super::project::require_unused(&directory, text)?;
        }
        Ok(())
    };
    available()?;
    let staging = archive::OwnedStaging::reserve_recovery(&target)?;
    let write = |entry: &str, bytes: &[u8]| {
        let relative = Path::new(entry);
        staging.create_directories(relative.parent().ok_or("Invalid project filename")?)?;
        let output = staging.path()?.join(relative);
        let mut file = staging.create_file(&output)?;
        write_contents(&mut file, &output, bytes)?;
        staging.seal(&output, &file)
    };
    let result = (|| {
        write(member.source.as_str(), source)?;
        if let Some(snapshot) = mode {
            write(snapshot.project_path()?.as_str(), &snapshot.bytes()?)?;
        }
        write(MANIFEST_NAME, manifest_bytes)?;
        drop(super::Document::open(staging.path()?)?);
        staging.check_recovery(&|| Ok(()))?;
        available()?;
        archive::rename_noreplace(staging.path()?, &target)
            .map_err(|error| format!("Could not create project {}: {error}", path.display()))
    })();
    result.map_err(|error| match staging.cleanup() {
        Ok(()) => error,
        Err(cleanup) => format!(
            "{error}. Could not remove staging {}: {cleanup}",
            staging.display()
        ),
    })
}

pub(super) fn starter_scene_bytes(id: &str, name: &str) -> Result<Vec<u8>, String> {
    let mut scene = starter_scene(id, name);
    let (level, _) = validate_raw(&scene, id)?;
    let _count = super::wall_edit::perimeter::append(
        &level,
        &mut scene,
        &std::collections::BTreeSet::from([0]),
    )?;
    drop(validate_raw(&scene, id)?);
    scene_bytes(&scene, false)
}

pub(super) fn starter_scene(id: &str, name: &str) -> Value {
    serde_json::json!({
        "schema": "places-level", "format_version": 1_u32,
        "id": id, "name": name,
        "spawn": {"x": 3.0_f32, "z": 4.5_f32, "yaw_degrees": 0.0_f32},
        "rooms": [{"x": 0.0_f32, "z": 0.0_f32, "width": 6.0_f32, "depth": 6.0_f32, "height": 2.7_f32, "material": "core:carpet_beige_01"}],
        "walls": [], "props": [],
        "ceiling_lights": [{"id": "editor_light", "fixture": super::DEFAULT_FIXTURE, "x": 3.0_f32, "z": 3.0_f32}]
    })
}

pub(super) fn write_contents(file: &mut File, path: &Path, bytes: &[u8]) -> Result<(), String> {
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub(in crate::editor) fn atomic_replace(path: &Path, bytes: &[u8]) -> Result<(), String> {
    atomic_replace_checked(path, bytes, || Ok(()))
}

fn atomic_replace_checked(
    path: &Path,
    bytes: &[u8],
    check: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let parent = path.parent().ok_or("Source has no parent folder")?;
    let (temporary, mut file) = reserve_temporary(parent)?;
    let result = (|| {
        write_contents(&mut file, &temporary, bytes)?;
        let permissions = fs::metadata(path)
            .map_err(|error| error.to_string())?
            .permissions();
        fs::set_permissions(&temporary, permissions).map_err(|error| error.to_string())?;
        drop(file);
        check()?;
        fs::rename(&temporary, path)
            .map_err(|error| format!("Could not publish {} atomically: {error}", path.display()))
    })();
    if temporary.exists() {
        let _cleanup = fs::remove_file(&temporary);
    }
    result
}

pub(in crate::editor) fn atomic_create(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("Source has no parent folder")?;
    let (temporary, mut file) = reserve_temporary(parent)?;
    let result = (|| {
        write_contents(&mut file, &temporary, bytes)?;
        drop(file);
        // A same-directory hard link publishes complete bytes atomically and
        // refuses an existing destination, including a concurrent creation.
        fs::hard_link(&temporary, path).map_err(|error| {
            format!(
                "Could not create {} without replacement: {error}",
                path.display()
            )
        })
    })();
    let _cleanup = fs::remove_file(&temporary);
    result
}

pub(super) fn reserve_temporary(parent: &Path) -> Result<(PathBuf, File), String> {
    for _attempt in 0_u8..16 {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary = parent.join(format!(
            ".places-editor-{}-{sequence}.tmp",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("{}: {error}", temporary.display())),
        }
    }
    Err("Could not reserve an atomic-save temporary file".into())
}
