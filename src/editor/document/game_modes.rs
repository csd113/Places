//! Map-local mode snapshots are published before level sources, never linked to presets.
use super::{Document, persistence};
use std::io;
use std::path::{Path, PathBuf};

/// Check only the small rules value, without cloning/deserializing the saved
/// geometry again during every source conflict preflight.
pub(super) fn verify_saved_copy(
    project: &crate::engine::project::ProjectFolder,
    raw: &serde_json::Value,
) -> Result<(), String> {
    let Some(info) = raw.get("game_mode").filter(|value| !value.is_null()) else {
        return Ok(());
    };
    let mode = GameMode {
        schema: "places-game-mode".into(),
        format_version: 1,
        mode: serde_json::from_value(info.clone()).map_err(|error| error.to_string())?,
        health: serde_json::from_value(
            raw.get("health")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({})),
        )
        .map_err(|error| error.to_string())?,
        tools: serde_json::from_value(
            raw.get("tools")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({})),
        )
        .map_err(|error| error.to_string())?,
    };
    mode.verify_copy(&crate::engine::project::read_bounded_file(
        &project.resolve(&mode.project_path()?)?,
        crate::engine::game_mode::MAX_MODE_BYTES,
    )?)
}
use crate::engine::{
    game_mode::{GameMode, ModeInfo},
    level::{LevelDef, zombie_horde},
};
use serde_json::{Value, json};

impl Document {
    /// Applies a copied preset in one normal undoable edit.
    /// # Errors
    /// Rejects unsupported rules or any resulting invalid level.
    pub fn apply_game_mode(&mut self, mode: &GameMode) -> Result<(), String> {
        mode.validate()?;
        let mut raw = self.raw().clone();
        let object = raw.as_object_mut().ok_or("Invalid level")?;
        for (key, value) in [
            ("game_mode", serde_json::to_value(&mode.mode)),
            ("health", serde_json::to_value(mode.health)),
            ("tools", serde_json::to_value(mode.tools)),
        ] {
            drop(object.insert(key.into(), value.map_err(|error| error.to_string())?));
        }
        if zombie_horde::enabled(self.level()) && mode.mode.zombie_horde.is_none() {
            clear_horde_rewards(&mut raw);
        }
        self.accept_edit(raw)
    }

    /// Changes Horde rules and removes reward assignments when disabling the mode.
    pub(in crate::editor) fn set_zombie_horde_enabled(
        &mut self,
        enabled: bool,
    ) -> Result<(), String> {
        if zombie_horde::enabled(self.level()) == enabled {
            return Ok(());
        }
        let mut raw = self.raw().clone();
        let root = raw.as_object_mut().ok_or("Invalid level")?;
        if enabled {
            let mode = root.entry("game_mode").or_insert(Value::Null);
            if mode.is_null() {
                *mode = json!({});
            } else if mode
                .as_object()
                .is_some_and(|settings| settings.keys().all(|key| key == "zombie_horde"))
            {
                // An existing mode with no explicit motion fields still uses the mode defaults.
                *mode =
                    serde_json::to_value(ModeInfo::default()).map_err(|error| error.to_string())?;
            }
            let settings = mode.as_object_mut().ok_or("Invalid game mode")?;
            drop(settings.insert("zombie_horde".into(), json!({})));
        } else {
            let settings = root
                .get_mut("game_mode")
                .and_then(Value::as_object_mut)
                .ok_or("Invalid game mode")?;
            drop(settings.remove("zombie_horde"));
            if settings.is_empty() {
                drop(root.remove("game_mode"));
            }
            clear_horde_rewards(&mut raw);
        }
        self.accept_edit(raw)
    }
}

fn clear_horde_rewards(raw: &mut Value) {
    if let Some(doors) = raw.get_mut("doors").and_then(Value::as_array_mut) {
        for door in doors.iter_mut().filter_map(Value::as_object_mut) {
            drop(door.remove("horde_price"));
        }
    }
    for prop in raw
        .get_mut("props")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        drop(prop.remove("horde_reward"));
    }
}

/// Returns the path only if this call published a new copy.
pub(super) fn publish_copy(root: &Path, level: &LevelDef) -> Result<Option<PathBuf>, String> {
    if level.game_mode.is_none() {
        return Ok(None);
    }
    let mode = GameMode::from_level(level);
    let directory = root.join("game_modes");
    super::super::game_modes::safe_directory(&directory)?;
    let path = root.join(mode.project_path()?.as_str());
    match path.symlink_metadata() {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err("Game mode copies must not be symlinks".into());
            }
            mode.verify_copy(&crate::engine::project::read_bounded_file(
                &path,
                crate::engine::game_mode::MAX_MODE_BYTES,
            )?)?;
            Ok(None)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            persistence::atomic_create(&path, &mode.bytes()?)?;
            Ok(Some(path))
        }
        Err(error) => Err(format!(
            "Could not inspect game mode copy {}: {error}",
            path.display()
        )),
    }
}
