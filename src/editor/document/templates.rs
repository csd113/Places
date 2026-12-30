//! Atomic event-template module creation: validate the scene link before writing.
use super::{Document, ObjectId, objects};
use crate::engine::level::MAX_BINDINGS_PER_ENTITY;
use serde_json::{Value, json};
impl Document {
    pub(crate) fn create_event_template(
        &mut self,
        source: &str,
        owner: Option<ObjectId>,
        event: &str,
        once: bool,
        references_props: bool,
    ) -> Result<String, String> {
        let mut raw = self.raw().clone();
        if references_props {
            // Luau addresses these instances by their current derived IDs.
            objects::pin_prop_ids(&mut raw, self.level())?;
        }
        if event != "start" {
            let id = owner.ok_or("Select the event owner first, then reopen the template")?;
            if !(event == "interact" && matches!(id, ObjectId::Prop(_) | ObjectId::Door(_))
                || matches!(event, "enter_volume" | "exit_volume")
                    && matches!(id, ObjectId::Trigger(_)))
            {
                return Err(
                    "Interact requires a prop/door; enter/exit requires a trigger volume".into(),
                );
            }
            if event == "interact" {
                let components = objects::object_mut(&mut raw, id)?
                    .entry("components")
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or("Invalid components")?;
                if let Some(component) = components
                    .iter()
                    .find(|v| v.get("component").and_then(Value::as_str) == Some("interactable"))
                {
                    if component.get("enabled").and_then(Value::as_bool) == Some(false) {
                        return Err("Enable Interactable on the event owner before linking.".into());
                    }
                } else {
                    components.push(json!({"component":"interactable","prompt":"Interact"}));
                }
            }
        }
        self.create_script_edit(raw, source, |candidate, path| {
            if event != "start" {
                let id = owner.ok_or("Select the event owner")?;
                let object = objects::object_mut(candidate, id)?;
                let policy = object.get("editor_trigger_policy").cloned();
                let bindings = object
                    .entry("bindings")
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .ok_or("Invalid bindings")?;
                if bindings.len() >= MAX_BINDINGS_PER_ENTITY {
                    return Err("Event owner already has 16 bindings".into());
                }
                let mut binding = if bindings.is_empty() {
                    policy.unwrap_or_else(|| json!({}))
                } else {
                    json!({})
                };
                let record = binding
                    .as_object_mut()
                    .ok_or("Invalid pending trigger policy")?;
                drop(record.insert("on".into(), json!(event)));
                drop(record.insert("once".into(), json!(once)));
                let _cooldown = record
                    .entry("cooldown_seconds")
                    .or_insert_with(|| json!(0.5_f32));
                drop(record.insert(
                    "actions".into(),
                    json!([{"action":"run_script","script":path,"handler":"handle_event"}]),
                ));
                bindings.push(binding);
                if bindings.len() == 1 {
                    drop(object.remove("editor_trigger_policy"));
                }
            }
            Ok(())
        })
    }
}
