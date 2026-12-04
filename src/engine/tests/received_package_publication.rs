//! Tiny local files exercise real no-overwrite publication and cleanup.

use super::InstallLocation;
use crate::engine::package::archive;
use std::fs;
use std::io::Write as _;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, symlink};
use std::path::Path;
use std::sync::Arc;

fn with_storage(run: impl FnOnce(&Path, &Path) -> Result<(), String>) -> Result<(), String> {
    let root = archive::create_temporary_directory(
        &std::env::temp_dir().join("places-received-package-test"),
    )?;
    let result = (|| {
        let levels = root.join("levels");
        let assets = root.join("assets");
        fs::create_dir(&levels).map_err(|error| error.to_string())?;
        fs::create_dir(&assets).map_err(|error| error.to_string())?;
        run(&levels, &assets)
    })();
    fs::remove_dir_all(root).map_err(|error| error.to_string())?;
    result
}

#[cfg(unix)]
#[test]
fn replaced_download_directory_cannot_redirect_publication_or_cleanup() -> Result<(), String> {
    with_storage(|path, assets| {
        let levels = InstallLocation::capture(path, assets)?.open()?;
        let mut pending = levels.stage("multiplayer", "shared.placesmap", "temporary")?;
        pending
            .file()
            .write_all(b"candidate")
            .map_err(|error| error.to_string())?;
        pending.verify(|_| Ok(()))?;
        let directory = path.join("multiplayer");
        let original = path.join("previous");
        fs::rename(&directory, &original).map_err(|error| error.to_string())?;
        fs::create_dir(&directory).map_err(|error| error.to_string())?;
        let sentinel = directory.join(".temporary.partial");
        fs::write(&sentinel, b"independent file").map_err(|error| error.to_string())?;

        assert!(
            pending.publish(|| Ok(())).is_err(),
            "the replacement must not receive the package"
        );
        assert_eq!(
            fs::read(&sentinel).map_err(|error| error.to_string())?,
            b"independent file"
        );
        assert!(
            !directory.join("shared.placesmap").exists(),
            "the replacement must not receive a published file"
        );
        assert!(
            !original.join(".temporary.partial").exists(),
            "cleanup must remove its own staged file"
        );
        Ok(())
    })
}

// The configured Levels name can change before any network staging is open.
// One empty directory and one link cover both redirect and identity refusal.
#[cfg(unix)]
#[test]
fn replaced_levels_name_cannot_authorize_multiplayer_storage() -> Result<(), String> {
    with_storage(|levels, assets| {
        assert!(
            InstallLocation::capture(levels, levels).is_err(),
            "installed assets cannot authorize LAN writes"
        );
        let receipt = InstallLocation::capture(levels, assets)?;
        let original = levels.with_file_name("original-levels");
        fs::rename(levels, &original).map_err(|error| error.to_string())?;
        symlink(&original, levels).map_err(|error| error.to_string())?;
        assert!(
            receipt.open().is_err(),
            "the configured final link must be refused"
        );
        fs::remove_file(levels).map_err(|error| error.to_string())?;
        fs::create_dir(levels).map_err(|error| error.to_string())?;
        assert!(
            receipt.open().is_err(),
            "a normal replacement is not the startup directory"
        );
        Ok(())
    })
}

// A queued reader's lease keeps the temporary archive available. A retained
// archive with the same filename survives byte for byte after final release.
#[test]
fn session_archive_is_removed_only_after_its_last_lease() -> Result<(), String> {
    with_storage(|levels, assets| {
        let root = InstallLocation::capture(levels, assets)?.open()?;
        let mut retained = root.stage("multiplayer", "shared.placesmap", "kept")?;
        retained
            .file()
            .write_all(b"kept version")
            .map_err(|error| error.to_string())?;
        retained.verify(|_| Ok(()))?;
        let kept = retained.publish(|| Ok(()))?;
        assert!(
            kept.temporary.is_none(),
            "saved archives must have no deletion owner"
        );

        let mut pending = root.stage_session("shared.placesmap", "session")?;
        pending
            .file()
            .write_all(b"visiting version")
            .map_err(|error| error.to_string())?;
        pending.verify(|_| Ok(()))?;
        let published = pending.publish(|| Ok(()))?;
        let directory = published
            .path
            .parent()
            .ok_or("Missing temporary directory")?;
        let visitor = Arc::new(published.temporary.ok_or("Missing temporary owner")?);
        let loader = Arc::clone(&visitor);
        drop(visitor);
        assert!(
            published.path.is_file(),
            "an in-flight reader still owns the package"
        );
        drop(loader);
        assert!(
            !published.path.exists(),
            "the final lease removes the temporary package"
        );
        assert!(
            !directory.exists(),
            "cleanup also removes the empty owned folder"
        );
        assert_eq!(
            fs::read(kept.path).map_err(|error| error.to_string())?,
            b"kept version"
        );
        Ok(())
    })
}

// Both operations use the actual Windows filesystem and the usual digest
// filename length. A retained-name collision must preserve the first bytes
// and clean the losing .partial instead of falling back to replacement.
#[cfg(windows)]
#[test]
fn retained_windows_publication_is_atomic_and_does_not_overwrite() -> Result<(), String> {
    with_storage(|levels, assets| {
        let root = InstallLocation::capture(levels, assets)?.open()?;
        let name = format!("{}.placesmap", "a".repeat(64));
        let mut original = root.stage("multiplayer", &name, "first")?;
        original
            .file()
            .write_all(b"existing package")
            .map_err(|error| error.to_string())?;
        original.verify(|_| Ok(()))?;
        let first = original.publish(|| Ok(()))?;

        let mut candidate = root.stage("multiplayer", &name, "second")?;
        candidate
            .file()
            .write_all(b"other package")
            .map_err(|error| error.to_string())?;
        candidate.verify(|_| Ok(()))?;
        let partial = candidate.path();
        let second = candidate.publish(|| Ok(()))?;

        assert_eq!(
            second.path, first.path,
            "collision must reuse the retained path"
        );
        assert_eq!(
            fs::read(&first.path).map_err(|error| error.to_string())?,
            b"existing package"
        );
        assert!(
            !partial.exists(),
            "collision cleans only the losing partial"
        );
        Ok(())
    })
}

// A local file arriving at the session leaf during validation is unowned.
#[test]
fn session_publication_never_claims_an_occupied_destination() -> Result<(), String> {
    with_storage(|levels, assets| {
        let root = InstallLocation::capture(levels, assets)?.open()?;
        let mut pending = root.stage_session("shared.placesmap", "session")?;
        pending
            .file()
            .write_all(b"candidate")
            .map_err(|error| error.to_string())?;
        pending.verify(|_| Ok(()))?;
        let staged = pending.path();
        let occupied = staged.with_file_name("shared.placesmap");
        fs::write(&occupied, b"independent").map_err(|error| error.to_string())?;
        assert!(
            pending.publish(|| Ok(())).is_err(),
            "only a newly published file can be session-owned"
        );
        assert!(
            !staged.exists(),
            "only the owned partial file is cleaned up"
        );
        assert_eq!(
            fs::read(occupied).map_err(|error| error.to_string())?,
            b"independent"
        );
        Ok(())
    })
}

// Keep the unlinked original inode alive for cleanup. A substitute at the
// published name belongs to its creator and the session must leave it alone.
#[cfg(unix)]
#[test]
fn session_cleanup_preserves_a_replacement_archive() -> Result<(), String> {
    with_storage(|levels, assets| {
        let root = InstallLocation::capture(levels, assets)?.open()?;
        let mut pending = root.stage_session("shared.placesmap", "session")?;
        pending
            .file()
            .write_all(b"downloaded version")
            .map_err(|error| error.to_string())?;
        pending.verify(|_| Ok(()))?;
        let published = pending.publish(|| Ok(()))?;
        let owner = published.temporary.ok_or("Missing temporary owner")?;
        let original = fs::metadata(&published.path).map_err(|error| error.to_string())?;
        fs::remove_file(&published.path).map_err(|error| error.to_string())?;
        fs::write(&published.path, b"independent version").map_err(|error| error.to_string())?;

        let pinned = owner
            .ownership
            .metadata()
            .map_err(|error| error.to_string())?;
        assert_eq!(pinned.ino(), original.ino());
        assert_eq!(pinned.nlink(), 0);
        drop(owner);
        assert_eq!(
            fs::read(&published.path).map_err(|error| error.to_string())?,
            b"independent version"
        );
        Ok(())
    })
}
