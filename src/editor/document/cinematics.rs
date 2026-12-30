//! Atomic cinematic resource and exact helper-event wiring edits.
use super::{Document, EditRevision, ObjectId, PreparedEdit, objects};
use serde_json::{Value, json};

impl Document {
    /// The ordinary controller owns either player entry or explicit interaction.
    pub(crate) fn cinematic_controller(&self, owner: ObjectId) -> Option<(String, &'static str)> {
        if let ObjectId::Trigger(index) = owner {
            return self
                .level()
                .volume_instance_ids()
                .get(index)
                .cloned()
                .map(|id| (id, "enter_volume"));
        }
        if let ObjectId::Prop(index) = owner
            && self
                .component_object(owner)?
                .get("components")?
                .as_array()?
                .iter()
                .any(|c| {
                    value_at(c, "/component") == "interactable"
                        && value_at(c, "/enabled").as_bool().unwrap_or(true)
                })
        {
            return self
                .level()
                .prop_instance_ids()
                .get(index)
                .cloned()
                .map(|id| (id, "interact"));
        }
        None
    }

    pub(in crate::editor) fn prepare_cinematic(
        &self,
        expected: EditRevision,
        original: Option<&str>,
        sequence: &Value,
        controller: Option<ObjectId>,
        destination: Option<&str>,
        once: bool,
    ) -> Result<PreparedEdit, String> {
        if self.revision() != expected {
            return Err(
                "Scene changed. Select the saved sequence again (or New); nothing was applied."
                    .into(),
            );
        }
        let id = value_at(sequence, "/id")
            .as_str()
            .ok_or("Missing cinematic id")?;
        if original.is_some_and(|old| old != id) {
            return Err("Existing cinematic IDs are stable and cannot be renamed".into());
        }
        check_cues(self, sequence)?;
        let previous = value_at(self.raw(), "/sequences")
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|row| value_at(row, "/id").as_str() == original)
            })
            .unwrap_or(&Value::Null);
        if original.is_some() && previous.is_null() {
            return Err("Sequence no longer exists".into());
        }
        let managed = value_at(previous, "/editor_cinematic/owner").as_str();
        let mut raw = self.raw().clone();
        let Some(owner) = controller else {
            if managed.is_some() || original.is_none() || destination.is_some() {
                return Err(
                    "Choose a player trigger or an enabled interactable prop as controller".into(),
                );
            }
            // A hand-authored sequence can already be launched from Events.
            // Editing a camera cue must not install another start binding.
            let existing = raw
                .get_mut("sequences")
                .and_then(Value::as_array_mut)
                .and_then(|rows| {
                    rows.iter_mut()
                        .find(|row| value_at(row, "/id").as_str() == Some(id))
                })
                .ok_or("Sequence no longer exists")?;
            existing.clone_from(sequence);
            return self.prepare_candidate(raw);
        };
        let (owner_id, event) = self
            .cinematic_controller(owner)
            .ok_or("Choose a player trigger or an enabled interactable prop as controller")?;
        if managed.is_some_and(|old| old != owner_id) {
            return Err("Existing cinematic controller cannot be changed implicitly".into());
        }
        self.cinematic_transition(&mut raw, destination)?;
        write_managed(
            &mut raw,
            sequence,
            id,
            original.is_some(),
            &owner_id,
            destination,
            once,
        )?;
        let object = objects::object_mut(&mut raw, owner)?;
        if object.get("editor_hidden").and_then(Value::as_bool) == Some(true) {
            return Err("Show the controller in Layers before editing".into());
        }
        let bindings = object
            .entry("bindings")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Invalid bindings")?;
        let previous_destination = value_at(previous, "/editor_cinematic/destination").as_str();
        let prop = event == "interact";
        wire_bindings(
            bindings,
            id,
            managed == Some(owner_id.as_str()),
            previous_destination,
            destination,
            once,
            (
                prop.then_some(owner_id.as_str()),
                value_at(previous, "/editor_cinematic/once")
                    .as_bool()
                    .unwrap_or(true),
            ),
        )?;
        if prop {
            wire_prop_state(&mut raw, owner, id, managed == Some(owner_id.as_str()))?;
        }
        self.prepare_candidate(raw)
    }

    fn cinematic_transition(
        &self,
        raw: &mut Value,
        destination: Option<&str>,
    ) -> Result<(), String> {
        if let Some(target) = destination {
            let _level = self.manifest().level(Some(target))?;
            let transitions = raw
                .as_object_mut()
                .ok_or("Invalid level")?
                .entry("transitions")
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or("Invalid transitions")?;
            if !transitions.iter().any(|v| v.as_str() == Some(target)) {
                transitions.push(json!(target));
            }
        }
        Ok(())
    }

    pub(in crate::editor) fn remove_cinematic(
        &mut self,
        expected: EditRevision,
        id: &str,
    ) -> Result<(), String> {
        if self.revision() != expected {
            return Err("Scene changed; select the saved sequence again".into());
        }
        // Removal is deliberately conservative: all references must be removed explicitly first.
        if references(self.raw(), id) {
            return Err("Remove this sequence's start/completion event references in Events before removing it".into());
        }
        let mut raw = self.raw().clone();
        value_at_mut(&mut raw, "/sequences")?
            .as_array_mut()
            .ok_or("No sequences")?
            .retain(|v| value_at(v, "/id").as_str() != Some(id));
        self.accept_edit(raw)
    }
}

fn write_managed(
    raw: &mut Value,
    sequence: &Value,
    id: &str,
    existing: bool,
    owner: &str,
    destination: Option<&str>,
    once: bool,
) -> Result<(), String> {
    let sequences = super::record_array_mut(raw, "sequences")?;
    let current = sequences
        .iter_mut()
        .find(|v| value_at(v, "/id").as_str() == Some(id));
    if !existing && current.is_some() {
        return Err("Sequence ID already exists".into());
    }
    let mut record = sequence.clone();
    let metadata = record
        .as_object_mut()
        .ok_or("Invalid sequence")?
        .entry("editor_cinematic")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Invalid cinematic metadata")?;
    drop(metadata.insert("owner".into(), json!(owner)));
    if destination.is_some() || metadata.contains_key("destination") {
        drop(metadata.insert("destination".into(), json!(destination)));
    }
    if !once || metadata.contains_key("once") || !existing {
        drop(metadata.insert("once".into(), json!(once)));
    }
    if let Some(row) = current {
        *row = record;
    } else {
        sequences.push(record);
    }
    Ok(())
}

fn check_cues(doc: &Document, sequence: &Value) -> Result<(), String> {
    let mut modules = std::collections::BTreeMap::new();
    for (index, step) in value_at(sequence, "/steps")
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if value_at(step, "/action/action") != "run_script" {
            continue;
        }
        let path = value_at(step, "/action/script")
            .as_str()
            .ok_or("Choose a linked script")?;
        let handler = value_at(step, "/action/handler")
            .as_str()
            .ok_or("Choose a linked handler")?;
        let exports = match modules.entry(path) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(doc.script_handlers(path)?)
            }
        };
        if !exports.iter().any(|name| name == handler) {
            return Err(format!(
                "Step {} needs an exported event handler from {path}",
                index.saturating_add(1)
            ));
        }
    }
    Ok(())
}

/// Optional source reads never index or mutate missing values.
pub fn value_at<'a>(value: &'a Value, path: &str) -> &'a Value {
    value.pointer(path).unwrap_or(&Value::Null)
}
pub fn value_at_mut<'a>(value: &'a mut Value, path: &str) -> Result<&'a mut Value, String> {
    value
        .pointer_mut(path)
        .ok_or_else(|| format!("Cinematic field no longer exists: {path}"))
}

fn references(value: &Value, id: &str) -> bool {
    match value {
        Value::Object(map) => {
            (map.get("sequence").and_then(Value::as_str) == Some(id))
                || (map.get("on").and_then(Value::as_str) == Some("sequence_complete")
                    && map.get("key").and_then(Value::as_str) == Some(id))
                || map.values().any(|v| references(v, id))
        }
        Value::Array(values) => values.iter().any(|v| references(v, id)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

fn wire_prop_state(
    raw: &mut Value,
    owner: ObjectId,
    id: &str,
    managed: bool,
) -> Result<(), String> {
    let object = objects::object_mut(raw, owner)?;
    let components = object
        .entry("components")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("Invalid components")?;
    let name = format!("cinematic_{id}_done");
    if let Some(state) = components.iter().find(|v| {
        value_at(v, "/component") == "state" && value_at(v, "/name").as_str() == Some(name.as_str())
    }) {
        if !managed || value_at(state, "/value") != false {
            return Err("Cinematic completion state is already authored; nothing changed".into());
        }
    } else if managed {
        return Err(
            "Cinematic completion state was removed; preserve intent through Events".into(),
        );
    } else {
        components.push(json!({"component":"state","name":name,"value":false}));
    }
    Ok(())
}

fn start_binding(id: &str, prop: Option<&str>, once: bool) -> Result<Value, String> {
    let start_id = format!("cinematic_{id}_start");
    let done = format!("cinematic_{id}_done");
    let mut start = json!({"id":start_id,"on":if prop.is_some() {"interact"} else {"enter_volume"},"once":once && prop.is_none(),"actions":[{"action":"start_sequence","sequence":id}]});
    if let Some(owner) = prop {
        let when = if once {
            json!([{"check":"state","target":owner,"name":done,"equals":false}])
        } else {
            json!([])
        };
        drop(
            start
                .as_object_mut()
                .ok_or("Invalid helper")?
                .insert("when".into(), when),
        );
    }
    Ok(start)
}

fn wire_bindings(
    bindings: &mut Vec<Value>,
    id: &str,
    managed: bool,
    previous_destination: Option<&str>,
    destination: Option<&str>,
    once: bool,
    (prop, previous_once): (Option<&str>, bool),
) -> Result<(), String> {
    let start_id = format!("cinematic_{id}_start");
    let end_id = format!("cinematic_{id}_complete");
    let done = format!("cinematic_{id}_done");
    let complete_actions = |target: Option<&str>| {
        let mut actions = Vec::new();
        if prop.is_some() {
            actions.push(json!({"action":"set_state","name":done,"value":true}));
        }
        if let Some(level) = target {
            actions.push(json!({"action":"change_level","level":level}));
        }
        actions
    };
    let start = start_binding(id, prop, once)?;
    for (binding_id, binding) in [
        (&start_id, start),
        (
            &end_id,
            json!({"id":end_id,"on":"sequence_complete","key":id,"actions":complete_actions(destination)}),
        ),
    ] {
        if let Some(index) = bindings
            .iter()
            .position(|v| value_at(v, "/id").as_str() == Some(binding_id))
        {
            if !managed {
                return Err(
                    "Helper binding ID already exists and is not owned by this cinematic sheet"
                        .into(),
                );
            }
            let expected = if binding_id == &start_id {
                start_binding(id, prop, previous_once)?
            } else if previous_destination.is_some() || prop.is_some() {
                json!({"id":end_id,"on":"sequence_complete","key":id,"actions":complete_actions(previous_destination)})
            } else {
                return Err(
                    "An authored completion event already uses this ID. Preserve it in Events."
                        .into(),
                );
            };
            let previous_record = bindings
                .get(index)
                .and_then(Value::as_object)
                .ok_or("Invalid helper event")?;
            for (key, value) in expected.as_object().ok_or("Invalid helper")? {
                if previous_record.get(key) != Some(value) {
                    return Err(format!(
                        "Helper event {binding_id} has a custom {key}. Edit the event in Events to preserve it."
                    ));
                }
            }
            if binding_id == &end_id && destination.is_none() && prop.is_none() {
                if previous_record
                    .keys()
                    .any(|key| !matches!(key.as_str(), "id" | "on" | "key" | "actions"))
                {
                    return Err("Completion event has additional authoring; remove it explicitly in Events to preserve your intent".into());
                }
                drop(bindings.remove(index));
                continue;
            }
            // Only the helper's authored fields change; extension fields survive.
            let previous = bindings
                .get_mut(index)
                .ok_or("Binding expired")?
                .as_object_mut()
                .ok_or("Invalid helper binding")?;
            for (key, value) in binding.as_object().ok_or("Invalid helper")? {
                drop(previous.insert(key.clone(), value.clone()));
            }
        } else if managed
            && (binding_id == &start_id || previous_destination.is_some() || prop.is_some())
        {
            return Err("A managed helper event was removed. Restore it through Events before editing this controller.".into());
        } else if binding_id != &end_id || destination.is_some() || prop.is_some() {
            bindings.push(binding);
        }
    }
    Ok(())
}
