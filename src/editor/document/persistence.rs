use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use super::{SaveProgress, history::History};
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
    pub(super) objects: Vec<super::ObjectInfo>,
    dirty: bool,
    path: PathBuf,
    saved: Value,
    disk_bytes: Vec<u8>,
    disk_hash: std::sync::OnceLock<String>,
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
            saved: raw.clone(),
            raw,
            level,
            byte_count,
            history: History::default(),
            path,
            disk_bytes,
            disk_hash: std::sync::OnceLock::new(),
        };
        admit(opened.heap_charge())?;
        Ok(opened)
    }

    pub(super) fn matches_bake(&self, hash: &str) -> bool {
        !self.is_dirty()
            && self
                .disk_hash
                .get_or_init(|| crate::engine::package::hash::sha256_hex(&self.disk_bytes))
                == hash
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
    pub(super) fn install_edit(&mut self, edited: Value, level: LevelDef, byte_count: usize) {
        let mut timing = crate::engine::perf::loading::StageTimer::new("editor-edit-install");
        let old = std::mem::replace(&mut self.raw, edited);
        self.history.edit(old, self.byte_count);
        self.byte_count = byte_count;
        self.level = level;
        timing.step("history-install");
        self.update_view();
        timing.step("dirty-enumerate");
    }

    pub(super) fn restore_history(&mut self, redo: bool) -> bool {
        let mut timing = crate::engine::perf::loading::StageTimer::new("editor-history");
        let Some(candidate) = self.history.candidate(redo) else {
            return false;
        };
        // Validate before moving either history cursor so even an unexpected
        // validation failure cannot consume an undo/redo revision.
        let Ok((level, _)) = validate_raw(candidate, &self.level.id) else {
            return false;
        };
        timing.step("validation");
        let Some(byte_count) = self.history.restore(redo, &mut self.raw, self.byte_count) else {
            return false;
        };
        timing.step("restore");
        self.level = level;
        self.update_view();
        self.byte_count = byte_count;
        timing.step("dirty-enumerate-install");
        true
    }

    fn update_view(&mut self) {
        self.dirty = self.raw != self.saved;
        self.objects = super::objects::enumerate(&self.level);
    }

    pub(super) fn heap_charge(&self) -> usize {
        super::history::value_heap_charge(&self.raw)
            .saturating_add(super::history::value_heap_charge(&self.saved))
            .saturating_add(self.disk_bytes.capacity())
            .saturating_add(self.byte_count.saturating_mul(2))
            .saturating_add(self.history.heap_charge())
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

    fn check_links(&self, project: &ProjectFolder) -> Result<(), String> {
        super::game_modes::verify_saved_copy(project, &self.saved)?;
        let check = || {
            crate::engine::loader::validate_live_level_assets(&self.level)?;
            project.verify_flicker_scripts(&self.raw)
        };
        check().map_err(|error| format!("{}: {error}", self.path.display()))
    }

    pub(super) fn preflight(&self, project: &ProjectFolder) -> Result<(), String> {
        self.check_source(project)?;
        self.check_links(project)
    }

    pub(super) fn save_bytes(&self) -> Result<Vec<u8>, String> {
        scene_bytes(&self.raw, true)
            .map_err(|error| format!("Could not save level {}: {error}", self.path.display()))
    }

    pub(super) fn save(
        &mut self,
        project: &ProjectFolder,
        bytes: Vec<u8>,
        progress: &mut SaveProgress,
    ) -> Result<(), String> {
        if self.level.game_mode.is_some() {
            self.preflight(project)?;
            if let Some(path) = super::game_modes::publish_copy(project.root(), &self.level)? {
                progress.new_mode_copies.push(path);
            }
        }
        atomic_replace_checked(&self.path, &bytes, || {
            self.check_links(project)?;
            self.check_source(project)
        })
        .map_err(|error| format!("Could not save level {}: {error}", self.path.display()))?;
        self.disk_bytes = bytes;
        let _previous = self.disk_hash.take();
        self.saved = self.raw.clone();
        self.dirty = false;
        progress.saved.push(self.path.clone());
        Ok(())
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

#[cfg(test)]
thread_local! {
    // Count at the serialize/parse boundary, independently for each test thread.
    pub(super) static RAW_VALIDATION_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn validate_raw(raw: &Value, expected_id: &str) -> Result<(LevelDef, usize), String> {
    #[cfg(test)]
    RAW_VALIDATION_CALLS.set(RAW_VALIDATION_CALLS.get().saturating_add(1));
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
    drop(ProjectManifest::from_json(&manifest_bytes)?);
    let source_bytes = starter_scene_bytes(id, name)?;
    fs::create_dir(path).map_err(|error| format!("New project {}: {error}", path.display()))?;
    let levels = path.join("levels");
    let source = levels.join(format!("{id}.json"));
    let manifest_path = path.join(MANIFEST_NAME);
    let mut created_files = Vec::new();
    let mut created_levels = false;
    let result = (|| {
        fs::create_dir(&levels).map_err(|error| error.to_string())?;
        created_levels = true;
        for (destination, bytes) in [(&source, &source_bytes), (&manifest_path, &manifest_bytes)] {
            let mut file = open_new(destination)?;
            created_files.push(destination);
            write_contents(&mut file, destination, bytes)?;
        }
        Ok(())
    })();
    if result.is_err() {
        // Remove only files this operation created. Never recursively remove
        // a chosen path or anything concurrently added by the user.
        for owned in created_files {
            let _cleanup = fs::remove_file(owned);
        }
        if created_levels {
            let _cleanup_levels = fs::remove_dir(&levels);
        }
        let _cleanup_root = fs::remove_dir(path);
    }
    result
}

pub(super) fn starter_scene_bytes(id: &str, name: &str) -> Result<Vec<u8>, String> {
    let scene = starter_scene(id, name);
    drop(validate_raw(&scene, id)?);
    scene_bytes(&scene, false)
}

pub(super) fn starter_scene(id: &str, name: &str) -> Value {
    serde_json::json!({
        "schema": "places-level", "format_version": 1_u32,
        "id": id, "name": name,
        "spawn": {"x": 3.0_f32, "z": 4.5_f32, "yaw_degrees": 0.0_f32},
        "rooms": [{"x": 0.0_f32, "z": 0.0_f32, "width": 6.0_f32, "depth": 6.0_f32, "height": 2.7_f32}],
        "walls": [], "props": [],
        "ceiling_lights": [{"id": "editor_light", "fixture": "core:fluorescent_panel_01", "x": 3.0_f32, "z": 3.0_f32}]
    })
}

fn open_new(path: &Path) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn write_contents(file: &mut File, path: &Path, bytes: &[u8]) -> Result<(), String> {
    file.write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("{}: {error}", path.display()))
}

pub(super) fn write_unlisted_member(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut file = open_new(path)?;
    write_contents(&mut file, path, bytes).map_err(|error| {
        format!(
            "{error}; inspect the unlisted source at {} before retrying",
            path.display()
        )
    })
}

#[cfg(test)]
thread_local! {
    // Fail just one destination at the rename boundary, after staging real bytes.
    pub(super) static FAIL_REPLACEMENT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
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
        #[cfg(test)]
        if FAIL_REPLACEMENT.with(|target| target.borrow().as_deref() == Some(path)) {
            FAIL_REPLACEMENT.set(None);
            return Err(format!(
                "Injected atomic replacement failure for {}",
                path.display()
            ));
        }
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

pub(super) fn atomic_create_by_rename(path: &Path, chunks: &[&[u8]]) -> Result<(), String> {
    let parent = path.parent().ok_or("Source has no parent folder")?;
    let (temporary, mut file) = reserve_temporary(parent)?;
    let staged = (|| {
        for bytes in chunks {
            file.write_all(bytes)?;
        }
        file.sync_all()
    })();
    drop(file);
    let result =
        staged.and_then(|()| crate::engine::package::archive::rename_noreplace(&temporary, path));
    if result.is_err() {
        let _cleanup = fs::remove_file(&temporary);
    }
    result.map_err(|error| format!("Could not create {}: {error}", path.display()))
}

fn reserve_temporary(parent: &Path) -> Result<(PathBuf, File), String> {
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
