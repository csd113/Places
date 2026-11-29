//! Source checks shared by the editor and both compiler entry points.

use serde_json::Value;

use crate::engine::level::LevelDef;

pub fn read_raw_level_source(bytes: &[u8]) -> Result<Value, String> {
    super::check_editable_source(bytes)?;
    serde_json::from_slice(bytes).map_err(|error| format!("Level JSON: {error}"))
}

pub fn read_level_source(bytes: &[u8]) -> Result<(Value, LevelDef), String> {
    let raw = read_raw_level_source(bytes)?;
    let level = decode_level(bytes)?;
    validate_level_source(&raw, &level)?;
    Ok((raw, level))
}

pub fn decode_level(bytes: &[u8]) -> Result<LevelDef, String> {
    serde_json::from_slice(bytes).map_err(|error| format!("Unsupported or invalid scene: {error}"))
}

pub fn validate_level_source(raw: &Value, level: &LevelDef) -> Result<(), String> {
    crate::engine::package::manifest::validate_display_identity(&level.name, &level.author)?;
    super::metadata::validate_raw(raw)?;
    super::metadata::validate_drafts(raw)?;
    crate::engine::loader::validate_level(level)?;
    super::flicker::validate(raw, level)
}
