//! Empty triggers retain validated editor policy until their first action.

use super::super::objects::object_mut;
use super::super::{Document, ObjectId, objects};
use super::{GameplaySetting, binding_mut};
use serde_json::{Value, json};

impl Document {
    /// Replaces only the trigger occupant selector; actions and bounds survive.
    ///
    /// # Errors
    /// Rejects malformed selectors and missing referenced instances.
    pub fn set_trigger_filter(&mut self, id: ObjectId, mut filter: Value) -> Result<(), String> {
        use crate::engine::level::TriggerFilterDef;
        use serde::Deserialize as _;
        let ObjectId::Trigger(index) = id else {
            return Err("Select a trigger".into());
        };
        let level = self.level();
        let current = &level.volumes.get(index).ok_or("Missing trigger")?.filter;
        if filter.get("kind").and_then(Value::as_str) == Some("item")
            && filter.get("held").is_none()
            && let TriggerFilterDef::Item {
                held: Some(held),
                asset: _,
                instance: _,
            } = current
        {
            drop(
                filter
                    .as_object_mut()
                    .ok_or("Invalid filter")?
                    .insert("held".into(), Value::Bool(*held)),
            );
        }
        let requested = TriggerFilterDef::deserialize(&filter)
            .map_err(|error| format!("Invalid trigger selector: {error}"))?;
        if current == &requested {
            return Ok(());
        }
        let mut raw = self.raw().clone();
        if let Some(instance) = filter.get("instance").and_then(Value::as_str) {
            objects::pin_referenced_id(&mut raw, level, instance)?;
        }
        drop(object_mut(&mut raw, id)?.insert("filter".into(), filter));
        self.accept_edit(raw)
    }

    /// Adds one typed action to the trigger's first binding.
    ///
    /// # Errors
    /// Shared validation rejects incompatible targets or action budget overflow.
    pub fn add_trigger_action(&mut self, id: ObjectId, action: Value) -> Result<(), String> {
        if !matches!(id, ObjectId::Trigger(_)) {
            return Err("Select a trigger".into());
        }
        let mut raw = self.raw().clone();
        self.declare_transition(&mut raw, &action)?;
        let binding = binding_mut(&mut raw, id)?;
        binding
            .entry("actions")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Invalid actions")?
            .push(action);
        drop(object_mut(&mut raw, id)?.remove("editor_trigger_policy"));
        self.accept_edit(raw)
    }

    /// Removes one action without changing other bindings or source extensions.
    ///
    /// # Errors
    /// Rejects stale action indices.
    pub fn remove_trigger_action(&mut self, id: ObjectId, index: usize) -> Result<(), String> {
        let mut raw = self.raw().clone();
        let actions = binding_mut(&mut raw, id)?
            .get_mut("actions")
            .and_then(Value::as_array_mut)
            .ok_or("No actions")?;
        if index >= actions.len() {
            return Err("Action no longer exists".into());
        }
        drop(actions.remove(index));
        if actions.is_empty() {
            let object = object_mut(&mut raw, id)?;
            let bindings = object
                .get_mut("bindings")
                .and_then(Value::as_array_mut)
                .ok_or("Invalid bindings")?;
            let mut policy = bindings
                .remove(0)
                .as_object()
                .cloned()
                .ok_or("Invalid binding policy")?;
            drop(policy.remove("actions"));
            drop(object.insert("editor_trigger_policy".into(), Value::Object(policy)));
        }
        self.accept_edit(raw)
    }
}

pub(super) fn set_trigger_policy(
    raw: &mut Value,
    id: ObjectId,
    setting: GameplaySetting,
    value: Value,
) -> Result<(), String> {
    if !matches!(id, ObjectId::Trigger(_)) {
        return Err("Select a trigger".into());
    }
    let object = object_mut(raw, id)?;
    if let Some(binding) = object
        .get_mut("bindings")
        .and_then(Value::as_array_mut)
        .and_then(|bindings| bindings.first_mut())
        .and_then(Value::as_object_mut)
    {
        drop(binding.insert(setting.key().into(), value));
    } else {
        let policy = object
            .entry("editor_trigger_policy")
            .or_insert_with(|| json!({"on":"enter_volume"}))
            .as_object_mut()
            .ok_or("Invalid editor trigger policy")?;
        drop(policy.insert(setting.key().into(), value));
    }
    Ok(())
}
