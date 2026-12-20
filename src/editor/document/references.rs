//! Check deleted targets and update positional water IDs in known reference
//! slots. Water has no authored ID in v1, and opaque JSON and Luau are not
//! rewritten.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::engine::level::{ActionDef, LevelDef, WaterVolumeDef};

use super::{Document, ObjectId, objects::array_mut};

impl Document {
    pub(in crate::editor) fn delete_water_candidate(&self, index: usize) -> Result<Value, String> {
        let count = self.level().water.len();
        if index >= count {
            return Err("No saved water volume to delete".into());
        }
        if index.saturating_add(1) < count && !self.script_paths().is_empty() {
            return Err("Cannot shift positional water IDs while Luau modules are linked. Their references cannot be rewritten safely.".into());
        }
        let mut raw = self.raw().clone();
        delete_water(&mut raw, index)?;
        Ok(raw)
    }
}

pub(super) fn check_deleted_target(
    raw: &mut Value,
    level: &LevelDef,
    id: ObjectId,
) -> Result<(), String> {
    check_deleted_targets(raw, super::gameplay::reference_identity(level, id))
}

pub(in crate::editor) fn check_deleted_targets(
    raw: &mut Value,
    removed: impl IntoIterator<Item = String>,
) -> Result<(), String> {
    let changes: Changes = removed.into_iter().map(|id| (id, None)).collect();
    if changes.is_empty() {
        return Ok(());
    }
    remap(raw, &changes)
}

fn delete_water(raw: &mut Value, index: usize) -> Result<(), String> {
    let volumes = array_mut(raw, "water")?;
    let count = volumes.len();
    if index >= count {
        return Err("No saved water volume to delete".into());
    }
    drop(volumes.remove(index));
    let changes = (index..count)
        .map(|old| {
            (
                WaterVolumeDef::instance_id(old),
                (old != index).then(|| WaterVolumeDef::instance_id(old.saturating_sub(1))),
            )
        })
        .collect();
    remap(raw, &changes)
}

#[cfg(test)]
#[path = "../tests/reference_edits.rs"]
mod tests;

type Changes = BTreeMap<String, Option<String>>;

#[derive(Clone, Copy)]
enum MatchId {
    Exact,
    Trimmed,
}

fn update(
    value: &mut Value,
    changes: &Changes,
    location: &str,
    policy: MatchId,
) -> Result<(), String> {
    let Some(original) = value.as_str() else {
        return Ok(());
    };
    let id = match policy {
        MatchId::Exact => original,
        MatchId::Trimmed => original.trim(),
    };
    if let Some(change) = changes.get(id) {
        let replacement = change
            .as_ref()
            .ok_or_else(|| format!("Cannot delete {id}: it is referenced by {location}"))?;
        *value = if original == id {
            replacement.clone().into()
        } else {
            // Conditions are admitted using trimmed IDs, but the runtime reads
            // the original string exactly. Preserve padding when renumbering.
            let without_leading = original.trim_start();
            let leading = original.strip_suffix(without_leading).unwrap_or_default();
            let trailing = without_leading.strip_prefix(id).unwrap_or_default();
            format!("{leading}{replacement}{trailing}").into()
        };
    }
    Ok(())
}

fn update_at(
    record: &mut Value,
    path: &str,
    changes: &Changes,
    location: &str,
    policy: MatchId,
) -> Result<(), String> {
    if let Some(value) = record.pointer_mut(path) {
        update(value, changes, location, policy)?;
    }
    Ok(())
}

fn records<'a>(value: &'a mut Value, key: &str) -> impl Iterator<Item = &'a mut Value> {
    value
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

fn remap(raw: &mut Value, changes: &Changes) -> Result<(), String> {
    for collection in [
        "props",
        "doors",
        "ceiling_lights",
        "sound_emitters",
        "volumes",
        "effects",
        "timers",
        "logic_nodes",
        "spawn_points",
        "spawn_templates",
    ] {
        for (index, record) in records(raw, collection).enumerate() {
            remap_record(record, collection, index, changes)?;
        }
    }
    for (index, sequence) in records(raw, "sequences").enumerate() {
        if sequence
            .get("cinematic")
            .is_some_and(|camera| !camera.is_null())
        {
            update_at(
                sequence,
                "/editor_cinematic/owner",
                changes,
                &format!("sequences[{index}].editor_cinematic"),
                MatchId::Exact,
            )?;
        }
        for (slot, step) in records(sequence, "steps").enumerate() {
            let location = format!("sequences[{index}].steps[{slot}]");
            match step.get("step").and_then(Value::as_str) {
                Some("action") => {
                    if let Some(action) = step.get_mut("action") {
                        remap_action(action, changes, &location)?;
                    }
                }
                Some("camera") => {
                    for (path, kinds) in [
                        ("/motion", &["follow", "orbit"][..]),
                        ("/aim", &["look_at"][..]),
                    ] {
                        if let Some(view) = step.pointer_mut(path)
                            && view
                                .get("kind")
                                .and_then(Value::as_str)
                                .is_some_and(|kind| kinds.contains(&kind))
                            && view.pointer("/target/kind").and_then(Value::as_str)
                                == Some("entity")
                        {
                            update_at(view, "/target/id", changes, &location, MatchId::Exact)?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

fn remap_record(
    record: &mut Value,
    collection: &str,
    index: usize,
    changes: &Changes,
) -> Result<(), String> {
    let occupant = (collection == "volumes"
        && record.pointer("/filter/kind").and_then(Value::as_str) == Some("entity"))
    .then(|| {
        record
            .pointer("/filter/instance")
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
    .flatten();
    for (slot, binding) in records(record, "bindings").enumerate() {
        let location = format!("{collection}[{index}].bindings[{slot}]");
        for (action_index, action) in records(binding, "actions").enumerate() {
            remap_action(
                action,
                changes,
                &format!("{location}.actions[{action_index}]"),
            )?;
        }
        remap_conditions(binding, changes, &location)?;
        remap_occupant_key(binding, occupant.as_deref(), changes, &location)?;
    }
    if collection == "volumes" {
        let location = format!("{collection}[{index}]");
        if occupant.is_some() {
            update_at(
                record,
                "/filter/instance",
                changes,
                &format!("{location}.filter"),
                MatchId::Exact,
            )?;
        }
        if let Some(draft) = record.get_mut("editor_trigger_policy") {
            let policy_location = format!("{location}.editor_trigger_policy");
            remap_conditions(draft, changes, &policy_location)?;
            remap_occupant_key(draft, occupant.as_deref(), changes, &policy_location)?;
        }
    }
    if matches!(collection, "props" | "doors" | "spawn_templates") {
        for (slot, component) in records(record, "components").enumerate() {
            if component.get("component").and_then(Value::as_str) == Some("ai") {
                let location = format!("{collection}[{index}].components[{slot}]");
                for task in records(component, "tasks") {
                    if let Some(definition) = task.get_mut("definition") {
                        remap_task(definition, changes, &location)?;
                    }
                }
                remap_senses(component, "senses", changes, &location)?;
            }
        }
    }
    Ok(())
}

// Entity-filter triggers publish the occupant's ID as the enter/exit event
// key. Other kinds of event keys are user-defined strings, not references.
fn remap_occupant_key(
    binding: &mut Value,
    occupant: Option<&str>,
    changes: &Changes,
    location: &str,
) -> Result<(), String> {
    if !matches!(
        binding.get("on").and_then(Value::as_str),
        Some("enter_volume" | "exit_volume" | "dwell_volume")
    ) {
        return Ok(());
    }
    if let Some(original) = occupant
        && let Some(change) = changes.get(original)
        && let Some(key) = binding.get_mut("key")
        && let Some(spelling) = key.as_str().map(str::trim)
    {
        if spelling == original {
            update(key, changes, location, MatchId::Trimmed)?;
        } else if change.as_deref() == Some(spelling) {
            return Err(format!(
                "Cannot renumber {original}: it would activate a different event key at {location}"
            ));
        }
    }
    Ok(())
}

fn remap_conditions(binding: &mut Value, changes: &Changes, location: &str) -> Result<(), String> {
    for (index, condition) in records(binding, "when").enumerate() {
        update_at(
            condition,
            "/target",
            changes,
            &format!("{location}.when[{index}]"),
            MatchId::Trimmed,
        )?;
    }
    Ok(())
}

fn remap_action(raw: &mut Value, changes: &Changes, location: &str) -> Result<(), String> {
    // The variant owns the reference slot. In particular a future "target"
    // property on an action like show_message is not an entity reference.
    let action: ActionDef = serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
    if action.target().is_some() || matches!(action, ActionDef::DespawnEntity { target: _ }) {
        let path = if matches!(
            action,
            ActionDef::Health {
                target: _,
                action: _
            }
        ) {
            "/target/id"
        } else {
            "/target"
        };
        update_at(raw, path, changes, location, MatchId::Trimmed)?;
    }
    if matches!(
        action,
        ActionDef::AiTask {
            target: _,
            key: _,
            request: _
        }
    ) && let Some(task) = raw.pointer_mut("/request/definition")
    {
        remap_task(task, changes, location)?;
    }
    if matches!(
        action,
        ActionDef::AiSenses {
            target: _,
            rules: _
        }
    ) {
        remap_senses(raw, "rules", changes, location)?;
    }
    Ok(())
}

fn remap_senses(
    owner: &mut Value,
    key: &str,
    changes: &Changes,
    location: &str,
) -> Result<(), String> {
    for rule in records(owner, key) {
        if let Some(filter) = rule.get_mut("filter") {
            for target in records(filter, "objects") {
                update(target, changes, location, MatchId::Exact)?;
            }
        }
        if let Some(task) = rule.pointer_mut("/response/request/definition") {
            remap_task(task, changes, location)?;
        }
    }
    Ok(())
}

fn remap_task(task: &mut Value, changes: &Changes, location: &str) -> Result<(), String> {
    match task.get("task").and_then(Value::as_str) {
        Some("follow") => update_at(task, "/target", changes, location, MatchId::Exact)?,
        Some("use") => update_at(task, "/point/target", changes, location, MatchId::Exact)?,
        Some("fetch") => update_at(
            task,
            "/destination/target",
            changes,
            location,
            MatchId::Exact,
        )?,
        Some("routine") => {
            for step in records(task, "steps") {
                remap_task(step, changes, location)?;
            }
        }
        _ => {}
    }
    Ok(())
}
