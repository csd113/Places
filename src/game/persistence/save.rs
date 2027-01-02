//! File and parent synchronization shared by checkpoint and collection saves.
use std::io::Write as _;
use std::path::Path;

pub(super) fn atomic(
    kind: &str,
    path: &Path,
    bytes: &[u8],
    check: &impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let _work = crate::engine::perf::workload::span("save_atomic", bytes.len());
    let parent = path.parent().ok_or("Save path has no parent")?;
    std::fs::create_dir_all(parent).map_err(|problem| problem.to_string())?;
    let temporary = parent.join(format!(
        ".{kind}-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|problem| problem.to_string())?;
    let result = (|| {
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|problem| problem.to_string())?;
        drop(file);
        check()?;
        std::fs::rename(&temporary, path).map_err(|problem| problem.to_string())
    })();
    if result.is_err()
        && let Err(problem) = std::fs::remove_file(&temporary)
        && problem.kind() != std::io::ErrorKind::NotFound
    {
        crate::engine::logging::warn(format!("Save temporary cleanup: {problem}"));
    }
    result
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::game) enum WriteOutcome {
    Written,
    WrittenUnconfirmed(String),
}

pub(super) fn open_directory(parent: &Path) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    let _access = options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FlushFileBuffers requires write access; BACKUP_SEMANTICS permits
        // opening a directory handle. A refusal is a save error.
        let _directory_access = options.write(true).custom_flags(0x0200_0000);
    }
    options
        .open(parent)
        .map_err(|problem| format!("Cannot open the save directory for synchronization: {problem}"))
}

pub(super) fn sync_directory(directory: &std::fs::File) -> Result<(), String> {
    let _work = crate::engine::perf::workload::span("directory_sync", 1);
    // macOS File::sync_all uses F_FULLFSYNC on ordinary files; fsync is the
    // directory operation. Windows reports whether FlushFileBuffers succeeded.
    #[cfg(unix)]
    let result = rustix::fs::fsync(directory);
    #[cfg(windows)]
    let result = directory.sync_all();
    result.map_err(|problem| format!("Cannot synchronize the save directory: {problem}"))
}
