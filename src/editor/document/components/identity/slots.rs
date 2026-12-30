//! State and material slots belong to an object, independent of binding IDs.
//! Implicit sequence actions must continue to work for every possible owner.
use super::{Document, OWNERS, ObjectId, Value, same};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor::document::components) enum Slot {
    State,
    Variant,
}

struct Rename<'a> {
    slot: Slot,
    owner: &'a str,
    previous: &'a str,
    next: &'a str,
    explicit: bool,
}

impl Rename<'_> {
    fn targets(&self, action: &Value, implicit: bool) -> bool {
        action
            .get("target")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map_or(implicit, |id| self.explicit && id == self.owner)
    }

    fn change(&self, record: &mut Value, key: &str) -> bool {
        if let Some(value) = record.get_mut(key)
            && same(value, self.previous)
        {
            *value = self.next.into();
            return true;
        }
        false
    }

    fn action(&self, action: &mut Value, implicit: bool) -> bool {
        if !self.targets(action, implicit) {
            return false;
        }
        match (self.slot, action.get("action").and_then(Value::as_str)) {
            (Slot::State, Some("set_state")) => self.change(action, "name"),
            (Slot::Variant, Some("change_material")) => self.change(action, "variant"),
            _ => false,
        }
    }

    fn binding(&self, binding: &mut Value, own: bool) {
        if self.slot == Slot::State {
            if own && binding.get("on").and_then(Value::as_str) == Some("object_state") {
                let _ = self.change(binding, "key");
            }
            for condition in binding
                .get_mut("when")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if condition.get("check").and_then(Value::as_str) == Some("state")
                    && self.targets(condition, false)
                {
                    let _ = self.change(condition, "name");
                }
            }
        }
        for action in binding
            .get_mut("actions")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let _ = self.action(action, own);
        }
    }

    fn sequence(
        &self,
        source: &mut Value,
        owners: &[String],
        ambiguous: bool,
    ) -> Result<(), String> {
        let implicit = owners.iter().any(|id| id == self.owner);
        for step in source
            .get_mut("steps")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let changed = match step.get("step").and_then(Value::as_str) {
                Some("set_state") if self.slot == Slot::State && implicit => {
                    self.change(step, "name")
                }
                Some("emit")
                    if self.slot == Slot::State
                        && implicit
                        && step.get("on").and_then(Value::as_str) == Some("object_state") =>
                {
                    self.change(step, "key")
                }
                Some("action") => step.get_mut("action").is_some_and(|action| {
                    let inherited = action
                        .get("target")
                        .and_then(Value::as_str)
                        .is_none_or(|id| id.trim().is_empty());
                    self.action(action, implicit) && inherited
                }),
                _ => false,
            };
            if changed && (ambiguous || owners.len() != 1) {
                return Err(format!(
                    "Sequence '{}' uses '{}' on multiple owners. Use a separate sequence or an explicit action target before renaming.",
                    source.get("id").and_then(Value::as_str).unwrap_or_default(),
                    self.previous
                ));
            }
        }
        Ok(())
    }
}

fn owner_collision(level: &crate::engine::level::LevelDef, id: &str) -> bool {
    if !level
        .spawn_templates
        .iter()
        .any(|entry| entry.id.trim() == id)
    {
        return false;
    }
    level.prop_instance_ids().iter().any(|value| value == id)
        || level.light_ids().any(|value| value == id)
        || level.volume_instance_ids().iter().any(|value| value == id)
        || level.water_instance_ids().iter().any(|value| value == id)
        || level.doors.iter().any(|door| door.id.trim() == id)
        || level.spawn_points.iter().any(|point| point.id.trim() == id)
        || level
            .sound_emitters
            .iter()
            .any(|sound| sound.id.trim() == id)
        || level.logic_nodes.iter().any(|node| node.id.trim() == id)
        || level.timers.iter().any(|timer| timer.id.trim() == id)
        || level.effects.iter().enumerate().any(|(index, effect)| {
            crate::engine::level::authored_instance_id(effect.id.as_deref()).map_or_else(
                || format!("effect_{}", index.saturating_add(1)) == id,
                |name| name == id,
            )
        })
}

impl Document {
    pub(in crate::editor::document::components) fn retarget_component_slot(
        &self,
        raw: &mut Value,
        id: ObjectId,
        slot: Slot,
        previous: &str,
        next: &str,
    ) -> Result<(), String> {
        let template = matches!(id, ObjectId::SpawnPoint(_));
        let identity = if template {
            self.capability_object(id)
                .and_then(|object| object.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        } else {
            self.component_identity(id)
        }
        .ok_or("Select an owner with a runtime identity.")?;
        // A live entity wins over a template with the same spelling.
        let ambiguous = owner_collision(self.level(), &identity);
        let rename = Rename {
            slot,
            owner: &identity,
            previous,
            next,
            explicit: !template || !ambiguous,
        };
        for collection in OWNERS {
            for (index, entry) in raw
                .get_mut(collection)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let own = if template {
                    collection == "spawn_templates"
                        && entry.get("id").and_then(Value::as_str) == Some(identity.as_str())
                } else {
                    (collection, index) == id.collection()
                };
                for binding in entry
                    .get_mut("bindings")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    rename.binding(binding, own);
                }
                if let Some(pending) = entry.get_mut("editor_trigger_policy") {
                    rename.binding(pending, own);
                }
            }
        }
        let owners = crate::engine::loader::collect_sequence_owners(self.level());
        for sequence in raw
            .get_mut("sequences")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let key = sequence
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let targets = owners.get(key).map_or(&[][..], Vec::as_slice);
            rename.sequence(sequence, targets, ambiguous)?;
        }
        Ok(())
    }
}
