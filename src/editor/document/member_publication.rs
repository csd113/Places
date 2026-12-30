//! One writer lock for project saves, member additions and journal recovery.
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;

use super::persistence;
use crate::engine::level::LevelDef;

pub(super) fn lock(root: &Path) -> Result<File, String> {
    ensure_idle(root)?;
    let writer = writer_lock(root, true)?;
    super::save::ensure_idle(root)?;
    Ok(writer)
}

/// The transaction writer already created the lock. An untrusted recovery
/// record alone must never cause the editor to create a file.
pub(super) fn recovery_lock(root: &Path) -> Result<File, String> {
    writer_lock(root, false)
}

fn writer_lock(root: &Path, create: bool) -> Result<File, String> {
    if fs::canonicalize(root).map_err(|error| error.to_string())? != root {
        return Err("Project root changed; reopen before writing".into());
    }
    // Keep the lock name stable across writers. Removing it on release would
    // let another process open a different object while a waiter still uses it.
    let path = root.join(".places-editor-project.lock");
    let file = confined_open()
        .read(true)
        .write(true)
        .create(create)
        .truncate(false)
        .open(&path)
        .map_err(|error| {
            format!(
                "Could not open project writer lock {}: {error}",
                path.display()
            )
        })?;
    check_regular(&file, &path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => {
            Err("Another editor is publishing this project; try again".into())
        }
        Err(TryLockError::Error(error)) => {
            Err(format!("Could not lock the project for writing: {error}"))
        }
    }
}

fn confined_open() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        let _flags = options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // Permit readers and the created writer handle. Keep the checked
        // pathname from being renamed or deleted until the commit finishes.
        const SHARE_READ_WRITE: u32 = 3;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let _flags = options
            .share_mode(SHARE_READ_WRITE)
            .custom_flags(OPEN_REPARSE_POINT);
    }
    options
}

pub(super) fn open_regular(path: &Path) -> Result<File, String> {
    let file = confined_open()
        .read(true)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    check_regular(&file, path)?;
    Ok(file)
}

fn check_regular(file: &File, path: &Path) -> Result<(), String> {
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const REPARSE_POINT: u32 = 0x0000_0400;
        if metadata.file_attributes() & REPARSE_POINT != 0 {
            return Err(format!(
                "Project file {} must not be a reparse point",
                path.display()
            ));
        }
    }
    if !metadata.is_file() {
        return Err(format!(
            "Expected a regular project file at {}",
            path.display()
        ));
    }
    Ok(())
}

/// A separate member marker lacks a local save receipt. Never publish,
/// discard or reinterpret a project-supplied marker as a journal.
pub(super) fn ensure_idle(root: &Path) -> Result<(), String> {
    let path = root.join(".places-editor-pending-member");
    match path.symlink_metadata() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{}: {error}", path.display())),
        Ok(_) => Err(format!(
            "Unverified pending Add/Import at {}. Keep the marker and source files together for inspection. Resolve the interrupted edit before opening or saving this project.",
            path.display()
        )),
    }
}

pub(super) fn standalone_level(bytes: &[u8]) -> Result<LevelDef, String> {
    if super::source::opening_charge(bytes)? > super::MAX_DOCUMENT_HEAP_CHARGE {
        return Err(super::document_memory_error());
    }
    let raw = crate::engine::project::source::read_raw_level_source(bytes)?;
    standalone_source(&raw)
}

pub(super) fn standalone_source(raw: &serde_json::Value) -> Result<LevelDef, String> {
    let id = raw
        .get("id")
        .and_then(serde_json::Value::as_str)
        .ok_or("Imported map needs an explicit stable ID")?;
    let (level, _byte_count) = persistence::validate_raw(raw, id)?;
    if !level.scripts.is_empty()
        || !level.script_sources.is_empty()
        || crate::engine::project::flicker::linked_scripts(raw)
            .next()
            .is_some()
    {
        return Err("Standalone JSON import cannot resolve script dependencies; recover the owning project instead".into());
    }
    Ok(level)
}

pub(super) fn check_levels_directory(root: &Path) -> Result<(), String> {
    check_directory(&root.join("levels"))
}

fn check_directory(path: &Path) -> Result<(), String> {
    let metadata = path.symlink_metadata().map_err(|error| error.to_string())?;
    if !metadata.is_dir()
        || is_reparse_point(&metadata)
        || fs::canonicalize(path).map_err(|error| error.to_string())? != path
    {
        return Err(format!(
            "Expected a real directory inside this project at {}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt as _;
    const REPARSE_POINT: u32 = 0x0000_0400;
    metadata.file_attributes() & REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}
