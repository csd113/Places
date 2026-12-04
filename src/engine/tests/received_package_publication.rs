//! Tiny local files verify ownership after a directory replacement.

use super::InstallLocation;
use crate::engine::package::archive;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::symlink;
use std::path::Path;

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
