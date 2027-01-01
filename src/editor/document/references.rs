//! Check deleted targets and update positional water IDs in known reference
//! slots. Water has no authored ID in v1, and opaque JSON and Luau are not
//! rewritten.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::engine::entities::logic::{LogicKind, linked_exits};
use crate::engine::level::{ActionDef, LevelDef, WaterVolumeDef};
use crate::engine::project::links::{ArrivalTargets, ProjectLinks};

use super::{Document, ObjectId, objects::array_mut};

impl Document {
    /// Refuse an identity loss that could silently redirect another member or
    /// an opaque, dynamically constructed script reference.
    pub(super) fn check_reference_changes(
        &self,
        raw: &Value,
        level: &LevelDef,
    ) -> Result<(), String> {
        self.check_member_changes(raw, level)?;
        let changed = |key: &str| self.raw().get(key) != raw.get(key);
        let Some(module) = self.script_paths().into_iter().find(|path| {
            !self.level().scripts.iter().any(|old| old.as_str() == path)
                || level.scripts.iter().any(|current| current.as_str() == path)
        }) else {
            return Ok(());
        };
        for collection in [
            "props",
            "doors",
            "ceiling_lights",
            "sound_emitters",
            "logic_nodes",
            "effects",
            "water",
            "sequences",
            "arrivals",
            "volumes",
            "timers",
            "spawn_points",
            "elevators",
            "spawn_templates",
            "spawn_groups",
        ] {
            if !changed(collection) {
                continue;
            }
            if let Some(removed) =
                missing_runtime_id(collection, self.level(), level, self.raw(), raw)
            {
                return Err(format!(
                    "Cannot remove or rename {collection} target '{removed}' while '{module}' is linked. Luau may resolve that target dynamically. Unlink the module first."
                ));
            }
        }
        Ok(())
    }

    pub(super) fn check_restored_links(&self, raw: &Value, level: &LevelDef) -> Result<(), String> {
        use crate::engine::loader::script_calls;
        self.check_member_changes(raw, level)?;
        self.check_restored_script_owners(raw, level)?;
        // A script may be under active editing. Check handler resolution when
        // restoring a dependency, without making an unrelated undo run Luau.
        let calls = script_calls(level);
        if !calls.is_empty() {
            let previous = script_calls(self.level());
            if level.scripts != self.level().scripts
                || calls.iter().any(|call| !previous.contains(call))
            {
                self.check_scope_sources(self.manifest(), level.clone())?;
            }
        }
        Ok(())
    }

    fn check_member_changes(&self, raw: &Value, level: &LevelDef) -> Result<(), String> {
        let changed = |key: &str| self.raw().get(key) != raw.get(key);
        let before = self.level();
        let removed = changed("arrivals")
            && before
                .arrivals
                .iter()
                .any(|arrival| !level.arrivals.iter().any(|new| new.id == arrival.id))
            || changed("logic_nodes")
                && before.logic_nodes.iter().any(|node| {
                    node.kind == LogicKind::Latch
                        && !level
                            .logic_nodes
                            .iter()
                            .any(|new| new.id == node.id && new.kind == LogicKind::Latch)
                })
            || changed("elevators")
                && before
                    .elevators
                    .iter()
                    .any(|lift| !level.elevators.iter().any(|new| new.id == lift.id));
        if removed {
            let targets = ArrivalTargets::from(level);
            for sibling in self.level_ids().filter(|id| *id != level.id) {
                let source = self.member_level(sibling)?;
                for exit in linked_exits(&source).filter(|exit| exit.id() == level.id) {
                    targets.validate(sibling, exit)?;
                }
                check_lift_destinations(&source, level)?;
            }
        }
        if changed("transitions")
            || changed("elevators")
            || linked_exits(before).ne(linked_exits(level))
        {
            self.check_destinations(level)?;
        }
        Ok(())
    }

    pub(super) fn check_destinations(&self, level: &LevelDef) -> Result<(), String> {
        for id in &level.transitions {
            let target = if *id == level.id {
                Cow::Borrowed(level)
            } else {
                self.member_level(id)?
            };
            let arrivals = ArrivalTargets::from(target.as_ref());
            for exit in linked_exits(level).filter(|exit| exit.id() == id) {
                arrivals.validate(&level.id, exit)?;
            }
            check_lift_destinations(level, &target)?;
        }
        Ok(())
    }

    /// Validate the exact view that will reach disk. Untouched siblings can
    /// depend on an edited marker, flag or elevator. Stream each once, keeping
    /// only names and exit references after releasing an unvisited scene.
    pub(super) fn check_saved_links(
        &self,
        all: bool,
        added: Option<&LevelDef>,
    ) -> Result<(), String> {
        let mut links = ProjectLinks::default();
        let mut cabins = BTreeMap::<&str, BTreeSet<String>>::new();
        let mut stops = Vec::new();
        for id in self.level_ids().chain(added.map(|level| level.id.as_str())) {
            let level = if let Some(new) = added.filter(|new| new.id == id) {
                Cow::Borrowed(new)
            } else if !all
                && self
                    .other_levels
                    .get(id)
                    .is_some_and(super::LevelDocument::is_dirty)
            {
                Cow::Owned(self.inspect_source(id)?.level)
            } else {
                self.member_level(id)?
            };
            for target in &level.transitions {
                if added.is_none_or(|new| new.id != *target) {
                    let _declared = self.manifest().level(Some(target))?;
                }
            }
            links.record(id, &level);
            for lift in &level.elevators {
                let _new = cabins.entry(id).or_default().insert(lift.id.clone());
                for stop in &lift.stops {
                    if let Some(destination) = &stop.level {
                        let cabin = stop.arrival_elevator.as_ref().unwrap_or(&lift.id);
                        stops.push((id, lift.id.clone(), destination.clone(), cabin.clone()));
                    }
                }
            }
        }
        links.validate(&|| Ok(()))?;
        for (id, lift, target, cabin) in stops {
            if !cabins
                .get(target.as_str())
                .is_some_and(|ids| ids.contains(&cabin))
            {
                return Err(missing_cabin(&lift, id, &cabin, &target));
            }
        }
        Ok(())
    }

    pub(in crate::editor) fn delete_effect_candidate(&self, index: usize) -> Result<Value, String> {
        let mut raw = self.raw().clone();
        let effects = array_mut(&mut raw, "effects")?;
        if index >= effects.len() {
            return Err("No existing effect to delete".into());
        }
        // Untitled emitters use the engine's one-based positional ID. Pin only
        // the shifted suffix, so references cannot quietly transfer to a peer.
        for (slot, effect) in effects.iter_mut().enumerate().skip(index.saturating_add(1)) {
            let fields = effect.as_object_mut().ok_or("Invalid effect record")?;
            if fields
                .get("id")
                .and_then(Value::as_str)
                .is_none_or(|id| id.trim().is_empty())
            {
                drop(fields.insert("id".into(), implicit_effect_id(slot).into()));
            }
        }
        drop(effects.remove(index));
        Ok(raw)
    }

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

fn implicit_effect_id(index: usize) -> String {
    format!("effect_{}", index.saturating_add(1))
}

fn missing_cabin(lift: &str, source: &str, cabin: &str, destination: &str) -> String {
    format!("Elevator '{lift}' in '{source}' needs arrival elevator '{cabin}' in '{destination}'.")
}

fn check_lift_destinations(level: &LevelDef, target: &LevelDef) -> Result<(), String> {
    for lift in &level.elevators {
        for stop in &lift.stops {
            if stop.level.as_deref() != Some(&target.id) {
                continue;
            }
            let id = stop.arrival_elevator.as_ref().unwrap_or(&lift.id);
            if !target
                .elevators
                .iter()
                .any(|destination| &destination.id == id)
            {
                return Err(missing_cabin(&lift.id, &level.id, id, &target.id));
            }
        }
    }
    Ok(())
}

fn missing_runtime_id(
    collection: &str,
    before: &LevelDef,
    after: &LevelDef,
    old: &Value,
    new: &Value,
) -> Option<String> {
    let identities = |level: &LevelDef, raw: &Value| match collection {
        "props" => level.prop_instance_ids(),
        "doors" => level.door_instance_ids(),
        "ceiling_lights" => level.light_instance_ids(),
        "volumes" => level.volume_instance_ids(),
        "timers" => level.timer_instance_ids(),
        "water" => level.water_instance_ids(),
        "effects" => level
            .effects
            .iter()
            .enumerate()
            .map(|(i, effect)| {
                effect
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map_or_else(|| implicit_effect_id(i), str::to_owned)
            })
            .collect(),
        "spawn_points" => level.spawn_point_instance_ids(),
        _ => raw
            .get(collection)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("id")?.as_str().map(str::to_owned))
            .collect(),
    };
    let retained: std::collections::BTreeSet<_> = identities(after, new).into_iter().collect();
    identities(before, old)
        .into_iter()
        .find(|id| !retained.contains(id))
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

type Changes = BTreeMap<String, Option<String>>;

/// Rebind only known entity slots. Display strings, custom metadata and
/// unrelated IDs that happen to spell an instance name stay unchanged.
pub(in crate::editor) fn rebind_prefab(
    record: &mut Value,
    collection: &str,
    index: usize,
    changes: &BTreeMap<String, Option<String>>,
) -> Result<(), String> {
    if matches!(collection, "props" | "doors" | "ceiling_lights") {
        update_at(record, "/id", changes, collection, MatchId::Exact)?;
        remap_record(record, collection, index, changes)?;
    }
    Ok(())
}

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
    if let ActionDef::SetActive { targets, active: _ } | ActionDef::ResetScope { targets } = &action
    {
        for index in 0..targets.len() {
            update_at(
                raw,
                &format!("/targets/{index}"),
                changes,
                location,
                MatchId::Exact,
            )?;
        }
    } else if matches!(
        action,
        ActionDef::ActorRoute {
            target: _,
            control: _
        }
    ) {
        update_at(raw, "/route", changes, location, MatchId::Exact)?;
    }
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
