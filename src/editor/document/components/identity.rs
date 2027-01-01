//! Identity changes update typed source references but never rewrite opaque Luau.

use super::super::{Document, ObjectId, objects};
use serde_json::Value;

pub(super) mod slots;

const OWNERS: [&str; 10] = [
    "props",
    "doors",
    "ceiling_lights",
    "sound_emitters",
    "volumes",
    "timers",
    "logic_nodes",
    "effects",
    "spawn_templates",
    "spawn_points",
];

impl Document {
    pub(super) fn component_identity(&self, id: ObjectId) -> Option<String> {
        if let Some(name) = crate::engine::level::authored_instance_id(
            self.component_object(id)?.get("id").and_then(Value::as_str),
        ) {
            return Some(name.to_string());
        }
        if let ObjectId::Prop(index) = id {
            return self.level().prop_instance_ids().into_iter().nth(index);
        }
        self.reference_identity(id)
    }

    pub(crate) fn rename_instance(&mut self, id: ObjectId, identity: &str) -> Result<(), String> {
        if !matches!(
            id,
            ObjectId::Prop(_)
                | ObjectId::Door(_)
                | ObjectId::Light(_)
                | ObjectId::Audio(_)
                | ObjectId::Trigger(_)
                | ObjectId::SpawnPoint(_)
        ) {
            return Err("Only gameplay instances have runtime identities".into());
        }
        if identity.len() > 96
            || identity.trim() != identity
            || !crate::engine::assets::is_valid_asset_id(identity)
        {
            return Err("Identity requires 1..96 letters, digits, colon, dot, underscore or hyphen, with no leading colon".into());
        }
        let previous = self
            .component_identity(id)
            .ok_or("Instance has no runtime identity")?;
        if previous == identity {
            return Ok(());
        }
        // Scripts can construct ids dynamically. Guessing replacements would silently
        // change gameplay, so establish stable ids before linking a module.
        if !self.script_paths().is_empty() {
            return Err("This map has Luau modules. Keep its stable identity, or update scripted references explicitly before renaming.".into());
        }
        let mut raw = self.raw().clone();
        objects::pin_referenced_id(&mut raw, self.level(), &previous)?;
        drop(objects::object_mut(&mut raw, id)?.insert("id".into(), identity.into()));
        Self::retarget_instance(&mut raw, id, &previous, identity);
        self.accept_rename(id, raw)
    }

    pub(in crate::editor) fn retarget_instance(
        raw: &mut Value,
        owner: ObjectId,
        previous: &str,
        identity: &str,
    ) {
        if matches!(owner, ObjectId::Prop(_) | ObjectId::SpawnPoint(_)) {
            for route in raw
                .get_mut("routes")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if let Some(id) = route.get_mut("id")
                    && same(id, previous)
                {
                    *id = identity.into();
                }
            }
        }
        if let Some(encounter) = raw.get_mut("encounter").and_then(Value::as_object_mut) {
            let key = if matches!(owner, ObjectId::SpawnPoint(_)) {
                "companion_point"
            } else {
                "control"
            };
            if encounter.get(key).and_then(Value::as_str) == Some(previous) {
                drop(encounter.insert(key.into(), identity.into()));
            }
        }
        for collection in OWNERS.into_iter().chain(["sequences"]) {
            for record in raw
                .get_mut(collection)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if let Some(prey) = record.pointer_mut("/tall_guest/prey_targets") {
                    replace_list(prey, previous, identity);
                }
                for key in [
                    "components",
                    "bindings",
                    "steps",
                    "filter",
                    "editor_trigger_policy",
                ] {
                    if let Some(value) = record.get_mut(key) {
                        replace_references(value, previous, identity);
                    }
                }
            }
        }
    }

    pub(super) fn rename_state(
        &mut self,
        id: ObjectId,
        index: usize,
        name: &str,
    ) -> Result<(), String> {
        let mut raw = self.raw().clone();
        let state = super::values::record_mut(
            super::capability_object_mut(&mut raw, id)?,
            super::Target::State(index),
        )?;
        let previous = state
            .get("name")
            .and_then(Value::as_str)
            .ok_or("State has no name")?
            .to_string();
        if previous == name {
            return Ok(());
        }
        if !self.script_paths().is_empty() {
            return Err("This map has Luau modules. Keep declared state names stable, or update scripted references explicitly before renaming.".into());
        }
        drop(state.insert("name".into(), name.into()));
        self.retarget_component_slot(&mut raw, id, slots::Slot::State, &previous, name)?;
        self.accept_edit(raw)
    }
}

fn same(value: &Value, expected: &str) -> bool {
    value.as_str().is_some_and(|name| name.trim() == expected)
}

fn replace_list(list: &mut Value, previous: &str, identity: &str) {
    for entry in list.as_array_mut().into_iter().flatten() {
        if same(entry, previous) {
            *entry = identity.into();
        }
    }
}

// Follow only fields in the entity-reference contract. A message, material,
// script path, component state or other extension may contain the same text.
fn replace_references(root: &mut Value, previous: &str, identity: &str) {
    if let Some(list) = root.as_array_mut() {
        for entry in list {
            replace_references(entry, previous, identity);
        }
        return;
    }
    let Some(record) = root.as_object_mut() else {
        return;
    };
    let entity = record.get("kind").and_then(Value::as_str) == Some("entity");
    let item = record.get("match").and_then(Value::as_str) == Some("id");
    let action = record.get("action").and_then(Value::as_str);
    let scoped = matches!(action, Some("set_active" | "reset_scope"));
    let route = action == Some("actor_route");
    let spawn = record.get("action").and_then(Value::as_str) == Some("spawn_entity");
    let carry = record.get("component").and_then(Value::as_str) == Some("carry");
    let pistol = record.get("component").and_then(Value::as_str) == Some("npc_pistol");
    let conversation = record.get("action").and_then(Value::as_str) == Some("show_conversation");
    let sight = record.get("sense").and_then(Value::as_str) == Some("see");
    for (key, value) in record {
        let scalar = match key.as_str() {
            "target" | "instance" => true,
            "id" => entity,
            "value" => item,
            "point" => spawn,
            "route" => route,
            "item" => carry,
            _ => false,
        };
        if scalar && same(value, previous) {
            *value = identity.into();
        } else if (key == "actors" && conversation)
            || (key == "objects" && sight)
            || (key == "targets" && (pistol || scoped))
        {
            replace_list(value, previous, identity);
        } else if matches!(
            key.as_str(),
            "actions"
                | "action"
                | "when"
                | "tasks"
                | "senses"
                | "rules"
                | "request"
                | "definition"
                | "filter"
                | "response"
                | "steps"
                | "item"
                | "point"
                | "destination"
                | "motion"
                | "aim"
                | "target"
        ) {
            replace_references(value, previous, identity);
        }
    }
}
