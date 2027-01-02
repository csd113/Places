//! Portable rule changes and level-local starts share the same candidate
//! admission as every other editor command. Patch only the requested values.
use super::{Document, PreparedEdit, record_array_mut};
use crate::editor::tools::prop_hunt::{Edit, Slot};
use crate::engine::{
    game_mode::{self, PropHuntRules},
    level::{SpawnDef, zombie_horde},
};
use serde_json::{Map, Value, json};

fn object<'a>(raw: &'a mut Value, key: &str) -> Result<&'a mut Value, String> {
    let value = raw
        .as_object_mut()
        .ok_or("Expected an object")?
        .entry(key)
        .or_insert(Value::Null);
    if value.is_null() {
        *value = json!({});
    }
    if !value.is_object() {
        return Err(format!("Invalid {key} settings"));
    }
    Ok(value)
}

fn rules(raw: &mut Value) -> Result<&mut Map<String, Value>, String> {
    raw.pointer_mut("/game_mode/prop_hunt")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "Enable Prop Hunt first.".into())
}

fn adjust_mode(raw: &mut Value, enabled: bool) -> Result<(), String> {
    let mode = object(raw, "game_mode")?
        .as_object_mut()
        .ok_or("Invalid game mode")?;
    if enabled {
        drop(mode.insert("prop_hunt".into(), json!(PropHuntRules::default())));
        let _starts = object(raw, "prop_hunt")?;
    } else {
        drop(mode.remove("prop_hunt"));
        if mode.is_empty() {
            let _removed = raw
                .as_object_mut()
                .and_then(|root| root.remove("game_mode"));
        }
    }
    Ok(())
}

fn toggle_model(raw: &mut Value, id: &str) -> Result<(), String> {
    let models = rules(raw)?
        .get_mut("models")
        .and_then(Value::as_array_mut)
        .ok_or("Invalid allowed model list")?;
    match models.binary_search_by(|entry| entry.as_str().unwrap_or_default().cmp(id)) {
        Ok(position) => drop(models.remove(position)),
        Err(position) => models.insert(position, Value::String(id.into())),
    }
    Ok(())
}

fn update_start(
    raw: &mut Value,
    slot: Slot,
    previous: Option<&SpawnDef>,
    replacement: Option<&SpawnDef>,
) -> Result<(), String> {
    let starts = record_array_mut(object(raw, "prop_hunt")?, slot.team.key())?;
    if let Some(pose) = replacement {
        if ![pose.x, pose.z, pose.yaw_degrees]
            .into_iter()
            .all(f32::is_finite)
        {
            return Err("Start coordinates and facing must be finite numbers.".into());
        }
        if let Some(old) = previous {
            let item = starts
                .get_mut(slot.index)
                .and_then(Value::as_object_mut)
                .ok_or("Choose an existing team start.")?;
            for (key, before, next) in [
                ("x", old.x, pose.x),
                ("z", old.z, pose.z),
                ("yaw_degrees", old.yaw_degrees, pose.yaw_degrees),
            ] {
                // Keep original JSON numbers (and omitted defaults) for axes
                // untouched by a move or turn.
                if before.to_bits() != next.to_bits() {
                    drop(item.insert(key.into(), json!(next)));
                }
            }
        } else if slot.index == starts.len() {
            starts.push(json!(pose));
        } else {
            return Err("Choose the next available team start.".into());
        }
    } else if slot.index < starts.len() {
        drop(starts.remove(slot.index));
    } else {
        return Err("Choose an existing team start.".into());
    }
    Ok(())
}

impl Document {
    pub(in crate::editor) fn hunt_candidate(&self, edit: Edit<'_>) -> Result<PreparedEdit, String> {
        let active = game_mode::prop_hunt_enabled(self.level());
        if !active && !matches!(edit, Edit::Enabled(true)) {
            return Err("Enable Prop Hunt first.".into());
        }
        let mut raw = self.raw().clone();
        match edit {
            Edit::Enabled(enabled) => {
                if active == enabled {
                    return Err("The Prop Hunt setting already has that value.".into());
                }
                if enabled && zombie_horde::enabled(self.level()) {
                    return Err("Disable Zombie Horde before enabling Prop Hunt.".into());
                }
                adjust_mode(&mut raw, enabled)?;
            }
            Edit::Duration(phase, seconds) => {
                drop(rules(&mut raw)?.insert(phase.key().into(), json!(seconds)));
            }
            Edit::Model(id) => toggle_model(&mut raw, id)?,
            Edit::Start(slot, replacement) => {
                update_start(&mut raw, slot, slot.pose(self.level()), replacement)?;
            }
        }
        self.prepare_candidate(raw)
    }
}
