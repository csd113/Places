//! The editor must retain an explicit CPU choice across restart and use it
//! even when the parent environment requests GPU lighting, while an inherited
//! CPU override must take precedence over a checked GPU setting. A tiny settings
//! file and an unspawned command cover this without running a map bake.

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use super::{BACKEND_ENV, Preferences};

struct SettingsDirectory(PathBuf);

impl Drop for SettingsDirectory {
    fn drop(&mut self) {
        let _cleanup = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn saved_bake_preference_controls_new_compiler_children() -> Result<(), String> {
    let directory =
        std::env::temp_dir().join(format!("places-editor-bakes-{}", std::process::id()));
    fs::create_dir(&directory).map_err(|error| error.to_string())?;
    let owned = SettingsDirectory(directory);
    let path = owned.0.join("editor-settings.json");
    let child_uses = |preferences: Preferences, inherited: Option<&str>, expected: &str| {
        let mut child = Command::new("places-map-compiler");
        let _legacy = child.env("PLACES_BAKE_METAL", "1");
        if let Some(backend) = inherited {
            let _configured = child.env(BACKEND_ENV, backend);
        }
        preferences
            .with_inherited(inherited.map(OsStr::new))
            .configure(&mut child);
        child
            .get_envs()
            .any(|(key, value)| key == BACKEND_ENV && value == Some(OsStr::new(expected)))
    };

    let mut preferences = Preferences::read(&path)?;
    assert!(child_uses(preferences, None, "auto"));
    assert!(child_uses(preferences, Some("cpu"), "cpu"));

    preferences.toggle_at(&path)?;
    let mut reopened = Preferences::read(&path)?;
    assert!(child_uses(reopened, Some("rtx-full-required"), "cpu"));

    reopened.toggle_at(&path)?;
    assert!(child_uses(Preferences::read(&path)?, None, "auto"));
    Ok(())
}
