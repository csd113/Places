//! Visual behavior edits target the shared AI contracts. A dedicated Luau copy
//! can own execution; switching back is explicit and keeps every source file.
use super::{Document, ObjectId, objects, persistence};
use crate::engine::ai::{
    AiDef,
    authoring::{SenseRule, TaskRequest},
};
use crate::engine::{
    entities::{sequences::SequenceStepDef, spawn::SpawnTemplateDef},
    level::{ActionDef, ComponentDef, LevelDef},
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

pub(in crate::editor) fn visit_named_spawns(
    level: &LevelDef,
    mut visit: impl FnMut(&str, &SpawnTemplateDef),
) {
    let templates: HashMap<_, _> = level
        .spawn_templates
        .iter()
        .map(|template| (template.id.trim(), template))
        .collect();
    if templates.is_empty() {
        return;
    }
    let points: HashMap<_, _> = level
        .spawn_points
        .iter()
        .map(|point| (point.id.trim(), point.template.trim()))
        .collect();
    let mut add = |action: &ActionDef, owner: Option<&str>| {
        let ActionDef::SpawnEntity {
            name: Some(name),
            template,
            point,
            group: _,
        } = action
        else {
            return;
        };
        let source = template.as_deref().map(str::trim).or_else(|| {
            let id = point.as_deref().map(str::trim).or(owner)?;
            points.get(id).copied()
        });
        let id = name.trim();
        if let Some(definition) = source.and_then(|key| templates.get(key)) {
            visit(id, definition);
        }
    };
    for action in level
        .all_bindings()
        .into_iter()
        .flatten()
        .flat_map(|binding| &binding.actions)
    {
        add(action, None);
    }
    // A spawn point can omit the point in its own bindings. A sequence
    // inherits all statically known owners, including indirect starts.
    for point in &level.spawn_points {
        for action in point.bindings.iter().flat_map(|binding| &binding.actions) {
            add(action, Some(point.id.trim()));
        }
    }
    let owners = crate::engine::loader::collect_sequence_owners(level);
    for sequence in &level.sequences {
        for step in &sequence.steps {
            if let SequenceStepDef::Action { action } = step {
                add(action, None);
                for owner in owners.get(sequence.id.trim()).into_iter().flatten() {
                    add(action, Some(owner));
                }
            }
        }
    }
}

/// Choices for perception and tasks follow the same split as the runtime
/// between live actors, observed objects and physically movable items.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum NpcTarget {
    Follow,
    Object,
    ObjectType,
    Item,
    ItemType,
    Door,
    Interaction,
    Shelf,
}

impl NpcTarget {
    pub(in crate::editor) fn for_field(root: &Value, path: &str) -> Option<Self> {
        let (parent, key) = path.rsplit_once('/')?;
        let owner = root.pointer(parent)?;
        let tag = |name: &str| owner.get(name).and_then(Value::as_str);
        match key {
            "target" if tag("task") == Some("follow") => Some(Self::Follow),
            "target" if parent.ends_with("/destination") || parent.ends_with("/point") => {
                Some(Self::use_point(
                    tag("kind").unwrap_or("interact"),
                    parent.ends_with("/destination"),
                ))
            }
            "objects" => Some(Self::Object),
            "object_types" => Some(Self::ObjectType),
            "value" if tag("match") == Some("object_type") => Some(Self::ItemType),
            "value" if tag("match") == Some("id") => Some(Self::Item),
            _ => None,
        }
    }

    fn use_point(kind: &str, delivery: bool) -> Self {
        match kind {
            "door" => Self::Door,
            "shelf" if delivery => Self::Shelf,
            "chair" => Self::Object,
            _ => Self::Interaction,
        }
    }

    fn accepts(self, components: &[ComponentDef]) -> bool {
        let agent = components
            .iter()
            .any(|item| matches!(item, ComponentDef::Ai(_)));
        if agent || self == Self::Follow {
            return agent && self == Self::Follow;
        }
        self != Self::Interaction
            || components.iter().any(|item| {
                matches!(
                    item,
                    ComponentDef::Interactable {
                        enabled: _,
                        prompt: _,
                        reach: _,
                        label: _
                    }
                )
            })
    }

    pub(in crate::editor) fn choices(self, level: &LevelDef) -> BTreeSet<String> {
        let mut options = BTreeSet::new();
        if self == Self::Follow {
            let _added = options.insert("player".into());
        }
        for (prop, id) in level.props.iter().zip(level.prop_instance_ids()) {
            if !self.accepts(&prop.components) {
                continue;
            }
            let name = match self {
                Self::Item | Self::ItemType if !prop.is_physics_movable() => continue,
                Self::Door if prop.animated_door.is_none() => continue,
                Self::ItemType | Self::ObjectType => prop.model.clone(),
                Self::Follow
                | Self::Object
                | Self::Item
                | Self::Door
                | Self::Interaction
                | Self::Shelf => id,
            };
            let _added = options.insert(name);
        }
        if matches!(self, Self::Item | Self::ItemType) {
            return valid_names(options);
        }
        if self != Self::ObjectType {
            options.extend(
                level
                    .doors
                    .iter()
                    .filter(|door| self.accepts(&door.components))
                    .map(|door| door.id.trim().to_owned()),
            );
        }
        if matches!(self, Self::Object | Self::ObjectType) {
            if self == Self::Object {
                options.extend(level.light_instance_ids());
                options.extend(level.water_instance_ids());
                options.extend(
                    level
                        .sound_emitters
                        .iter()
                        .map(|emitter| emitter.id.clone()),
                );
                options.extend(level.spawn_point_instance_ids());
                options.extend(level.effects.iter().filter_map(|effect| {
                    crate::engine::level::authored_instance_id(effect.id.as_deref())
                        .map(str::to_owned)
                }));
            } else {
                // Observations without a renderable report the engine's generic type.
                let _added = options.insert("entity".into());
                options.extend(
                    level
                        .spawn_templates
                        .iter()
                        .filter(|template| self.accepts(&template.components))
                        .map(|template| template.model.clone()),
                );
            }
        }
        if !matches!(self, Self::Door | Self::ObjectType) {
            visit_named_spawns(level, |name, template| {
                if self.accepts(&template.components) {
                    let _added = options.insert(name.to_owned());
                }
            });
        }
        valid_names(options)
    }
}

fn valid_names(mut choices: BTreeSet<String>) -> BTreeSet<String> {
    choices.retain(|name| crate::engine::ai::authoring::name_valid(name));
    choices
}

fn visual_ai(object: &Value) -> Option<&Value> {
    object
        .get("components")?
        .as_array()?
        .iter()
        .find(|component| component.get("component").and_then(Value::as_str) == Some("ai"))
}

impl Document {
    pub(crate) fn behavior_value(&self, id: ObjectId) -> Result<Value, String> {
        if !matches!(id, ObjectId::Prop(_) | ObjectId::SpawnPoint(_)) {
            return Err("Select a placed NPC or a spawn point.".into());
        }
        let object = self
            .capability_object(id)
            .ok_or("Choose an NPC or a spawn point with an assigned template.")?;
        let saved = matches!(id, ObjectId::Prop(_))
            .then_some(object)
            .and_then(|record| record.get("editor_behavior"))
            .and_then(|meta| meta.get("visual"));
        let ai = visual_ai(object);
        let plan = if self.behavior_script(id).is_some() {
            saved.or(ai)
        } else {
            ai.or(saved)
        }
        .cloned()
        .unwrap_or_else(|| json!({"component":"ai","behavior":"idler"}));
        if !plan.is_object() {
            return Err("Invalid AI component".into());
        }
        Ok(plan)
    }
    pub(crate) fn behavior_script(&self, id: ObjectId) -> Option<&str> {
        if !matches!(id, ObjectId::Prop(_)) {
            return None;
        }
        self.component_object(id)?
            .get("editor_behavior")?
            .get("script")?
            .as_str()
    }
    pub(crate) fn behavior_candidate(&self, id: ObjectId, plan: &Value) -> Result<Value, String> {
        validate_plan(self, plan)?;
        let mut raw = self.raw().clone();
        let actor = if let ObjectId::Prop(index) = id {
            self.level().prop_instance_ids().into_iter().nth(index)
        } else if matches!(id, ObjectId::SpawnPoint(_)) {
            None
        } else {
            return Err("Select a placed NPC or a spawn point.".into());
        };
        let mut references = crate::editor::tools::logic::referenced_ids(plan);
        references.extend(actor.as_deref());
        objects::pin_referenced_ids(&mut raw, self.level(), &references)?;
        let old_script = self.behavior_script(id).map(str::to_owned);
        if let Some(path) = old_script {
            unlink_owned_script(&mut raw, &path)?;
        }
        let object = super::components::capability_object_mut(&mut raw, id)?;
        let components = object
            .entry("components")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Invalid components")?;
        let has_nav = components
            .iter()
            .any(|c| c.get("component").and_then(Value::as_str) == Some("nav_agent"));
        if !has_nav {
            return Err("NPC needs a navigation body. Choose Configure > Behavior first to fit its body to the actual model.".into());
        }
        if let Some(previous) = components
            .iter_mut()
            .find(|c| c.get("component").and_then(Value::as_str) == Some("ai"))
        {
            previous.clone_from(plan);
        } else {
            components.push(plan.clone());
        }
        if matches!(id, ObjectId::Prop(_)) {
            let previous = object
                .get("editor_behavior")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let mut metadata = previous
                .as_object()
                .cloned()
                .ok_or("Invalid behavior metadata")?;
            drop(metadata.insert("visual".into(), plan.clone()));
            drop(metadata.insert("owner".into(), json!("visual")));
            drop(metadata.remove("script"));
            drop(object.insert("editor_behavior".into(), Value::Object(metadata)));
        }
        self.check_locked_edit(&raw)?;
        let _validated = persistence::validate_raw(&raw, self.level_id())?;
        Ok(raw)
    }
    pub(crate) fn apply_behavior(&mut self, id: ObjectId, plan: &Value) -> Result<(), String> {
        // An absent component still needs installing, and Use visual must
        // detach an execution owner even when the saved plan is identical.
        if self.behavior_script(id).is_none()
            && self.capability_object(id).and_then(visual_ai) == Some(plan)
        {
            return Ok(());
        }
        let raw = self.behavior_candidate(id, plan)?;
        self.accept_edit(raw)
    }
    pub(crate) fn generate_behavior_script(
        &mut self,
        id: ObjectId,
        plan: &Value,
    ) -> Result<String, String> {
        if !matches!(id, ObjectId::Prop(_)) {
            return Err(
                "A shared spawn template has no single runtime actor for a Luau copy.".into(),
            );
        }
        let mut raw = self.behavior_candidate(id, plan)?;
        let object = objects::object_mut(&mut raw, id)?;
        let identity = object
            .get("id")
            .and_then(Value::as_str)
            .ok_or("NPC needs a stable identity")?
            .to_string();
        let source = behavior_source(&identity, plan)?;
        let components = object
            .get_mut("components")
            .and_then(Value::as_array_mut)
            .ok_or("Invalid components")?;
        let ai = components
            .iter_mut()
            .find(|c| c.get("component").and_then(Value::as_str) == Some("ai"))
            .and_then(Value::as_object_mut)
            .ok_or("Missing AI")?;
        drop(ai.insert("tasks".into(), json!([])));
        drop(ai.insert("senses".into(), json!([])));
        self.create_script_edit(raw, &source, |candidate, path| {
            let meta = objects::object_mut(candidate, id)?
                .get_mut("editor_behavior")
                .and_then(Value::as_object_mut)
                .ok_or("Missing visual plan")?;
            drop(meta.insert("owner".into(), json!("script")));
            drop(meta.insert("script".into(), json!(path)));
            Ok(())
        })
    }
}
pub(super) fn unlink_owned_script(raw: &mut Value, path: &str) -> Result<(), String> {
    // Do not disable a module somebody has subsequently wired into another event.
    fn linked(value: &Value, path: &str) -> bool {
        match value {
            Value::Object(map) => {
                map.get("action").and_then(Value::as_str) == Some("run_script")
                    && map.get("script").and_then(Value::as_str) == Some(path)
                    || map.values().any(|v| linked(v, path))
            }
            Value::Array(values) => values.iter().any(|v| linked(v, path)),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
        }
    }
    if linked(raw, path) {
        return Err("This generated module now has event links. Remove those links before changing its execution owner; source is preserved.".into());
    }
    if let Some(paths) = raw.get_mut("scripts").and_then(Value::as_array_mut) {
        paths.retain(|v| v.as_str() != Some(path));
    }
    Ok(())
}
fn validate_plan(doc: &Document, plan: &Value) -> Result<(), String> {
    let ai: AiDef =
        serde_json::from_value(plan.clone()).map_err(|e| format!("Behavior fields: {e}"))?;
    if ai.tasks.len() > 16 || ai.senses.len() > 16 {
        return Err("At most 16 startup tasks and 16 perception rules per NPC".into());
    }
    for (index, task) in ai.tasks.iter().enumerate() {
        if !task.is_valid() {
            return Err(format!(
                "Task {}: invalid range, empty routine, or depth/node budget exceeded",
                index.saturating_add(1)
            ));
        }
        if ai
            .tasks
            .iter()
            .take(index)
            .any(|other| other.key == task.key)
        {
            return Err(format!(
                "Task {}: duplicate key {}",
                index.saturating_add(1),
                task.key
            ));
        }
    }
    for (index, rule) in ai.senses.iter().enumerate() {
        if !rule.is_valid() {
            return Err(format!(
                "Perception {}: invalid filter or response parameters",
                index.saturating_add(1)
            ));
        }
    }
    let mut ids = NpcTarget::Object.choices(doc.level());
    ids.extend(NpcTarget::Follow.choices(doc.level()));
    validate_references(plan, "NPC", &ids)
}
fn validate_references(value: &Value, path: &str, ids: &BTreeSet<String>) -> Result<(), String> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                if (key == "target"
                    || key == "value" && map.get("match").and_then(Value::as_str) == Some("id"))
                    && let Some(id) = child.as_str()
                    && !ids.contains(id)
                {
                    return Err(format!("{path}/{key}: missing target '{id}'"));
                }
                if key == "objects"
                    && let Some(objects) = child.as_array()
                {
                    for object in objects {
                        if object.as_str().is_none_or(|id| !ids.contains(id)) {
                            return Err(format!("{path}/objects: unknown object"));
                        }
                    }
                }
                validate_references(child, &format!("{path}/{key}"), ids)?;
            }
        }
        Value::Array(values) => {
            for (index, child) in values.iter().enumerate() {
                validate_references(child, &format!("{path}/{index}"), ids)?;
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
    Ok(())
}

pub fn behavior_source(id: &str, plan: &Value) -> Result<String, String> {
    let tasks: Vec<TaskRequest> =
        serde_json::from_value(plan.get("tasks").cloned().unwrap_or_else(|| json!([])))
            .map_err(|e| e.to_string())?;
    let senses: Vec<SenseRule> =
        serde_json::from_value(plan.get("senses").cloned().unwrap_or_else(|| json!([])))
            .map_err(|e| e.to_string())?;
    let target = luau(&json!(id), 0);
    let mut source = format!(
        "--!strict\n-- Shared AI: runtime owns navigation, perception, reservations and physical contact.\n-- Edit freely. Regenerate creates a NEW module; it never replaces this source.\n-- Routines run in order and stop on failure. Higher priorities win.\nlocal actor = {target}\nreturn {{\n    start = function(api, event)\n        if not api.exists(actor) then\n            api.notice(\"Behavior actor no longer exists: \" .. actor)\n            return\n        end\n        api.ai_senses(actor, {})\n",
        luau(&serde_json::to_value(senses).map_err(|e| e.to_string())?, 2)
    );
    for task in tasks {
        writeln!(
            source,
            "        api.ai_task(actor, {}, {})",
            luau(&json!(task.key), 0),
            luau(&serde_json::to_value(task).map_err(|e| e.to_string())?, 2)
        )
        .map_err(|e| e.to_string())?;
    }
    source.push_str("    end,\n    cancel = function(api, event)\n        if not api.exists(actor) then return end\n");
    for task in plan
        .get("tasks")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(key) = task.get("key") {
            writeln!(source, "        api.ai_task(actor, {}, nil)", luau(key, 0))
                .map_err(|e| e.to_string())?;
        }
    }
    source.push_str("        api.ai_senses(actor, {})\n    end,\n    checkpoint_state = function() return {} end,\n    restore_state = function(_state) end,\n}\n");
    Ok(source)
}
pub fn luau(value: &Value, depth: usize) -> String {
    let indent = "    ".repeat(depth.min(12));
    let child = "    ".repeat(depth.saturating_add(1).min(12));
    match value {
        Value::Null => "nil".into(),
        Value::Bool(_) | Value::Number(_) => value.to_string(),
        Value::String(s) => {
            let mut escaped = String::from("\"");
            for c in s.chars() {
                match c {
                    '\\' => escaped.push_str("\\\\"),
                    '"' => escaped.push_str("\\\""),
                    '\n' => escaped.push_str("\\n"),
                    '\r' => escaped.push_str("\\r"),
                    '\t' => escaped.push_str("\\t"),
                    _ => escaped.push(c),
                }
            }
            escaped.push('"');
            escaped
        }
        Value::Array(values) => format!(
            "{{\n{}\n{indent}}}",
            values
                .iter()
                .map(|v| format!("{child}{},", luau(v, depth.saturating_add(1))))
                .collect::<Vec<_>>()
                .join("\n")
        ),
        Value::Object(values) => format!(
            "{{\n{}\n{indent}}}",
            values
                .iter()
                .map(|(key, v)| format!(
                    "{child}[{}] = {},",
                    luau(&json!(key), 0),
                    luau(v, depth.saturating_add(1))
                ))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}
