//! Focused capability forms mutate raw source, then use ordinary semantic validation.
//! No typed level serialization replaces unknown authoring fields.

mod bindings;
mod identity;
mod values;

use serde_json::{Value, json};

use super::objects::object_mut;
use super::{Document, ObjectId, objects};

/// One supported form location. Component and source indices stay local to a selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Identity,
    Map,
    MapPresentation,
    Health,
    Tools,
    GameMode,
    ZombieHorde,
    HordeReward,
    Spawn,
    Defaults,
    Presentation,
    Fog,
    Object,
    Physics,
    Filter,
    Component(&'static str),
    State(usize),
    NewState,
    Light(usize),
    Binding(usize),
    Condition(usize, usize),
}

/// The field's explicit input type; absent optional strings remove the override.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Number,
    WholeNumber,
    Bool,
    Vector,
    InstanceIds,
    State,
    Choice(&'static [&'static str]),
}

/// A named scalar/vector editor field, never an arbitrary JSON source editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Field {
    pub target: Target,
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    pub default: &'static str,
}

impl Field {
    pub(crate) const fn new(
        target: Target,
        key: &'static str,
        label: &'static str,
        kind: Kind,
        default: &'static str,
    ) -> Self {
        Self {
            target,
            key,
            label,
            kind,
            default,
        }
    }

    pub(crate) fn fallback(self) -> Value {
        serde_json::from_str(self.default).unwrap_or(Value::Null)
    }
}

impl Document {
    pub(crate) fn component_object(&self, id: ObjectId) -> Option<&Value> {
        let (collection, index) = id.collection();
        self.raw().get(collection)?.get(index)
    }

    pub(crate) fn pistol_component_object(&self, id: ObjectId) -> Option<&Value> {
        if let ObjectId::SpawnPoint(index) = id {
            let template_id = &self.level().spawn_points.get(index)?.template;
            return self
                .raw()
                .get("spawn_templates")?
                .as_array()?
                .iter()
                .find(|record| record.get("id").and_then(Value::as_str) == Some(template_id));
        }
        self.component_object(id)
    }

    pub(crate) fn component_value(&self, id: ObjectId, field: Field) -> Value {
        if field.key == "checkpoint_name" {
            return self
                .checkpoint_name(id)
                .map_or(Value::Null, |name| json!(name));
        }
        if field.target == Target::Identity
            && let Some(identity) = self.reference_identity(id)
        {
            return identity.into();
        }
        let object = match field.target {
            Target::Map => Some(self.raw()),
            Target::MapPresentation => self.raw().get("presentation"),
            Target::Health => self.raw().get("health"),
            Target::Tools => self.raw().get("tools"),
            Target::GameMode => self.raw().get("game_mode"),
            Target::ZombieHorde => self.raw().pointer("/game_mode/zombie_horde"),
            Target::HordeReward => self
                .component_object(id)
                .and_then(|object| object.get("horde_reward")),
            Target::Spawn => self.raw().get("spawn"),
            Target::Defaults => self.raw().get("defaults"),
            Target::Presentation => self
                .raw()
                .get("environment")
                .and_then(|value| value.get("presentation")),
            Target::Fog => self
                .raw()
                .get("environment")
                .and_then(|value| value.get("fog")),
            Target::Component("npc_pistol") => self.pistol_component_object(id),
            Target::Identity
            | Target::Object
            | Target::Physics
            | Target::Filter
            | Target::Component(_)
            | Target::NewState
            | Target::State(_)
            | Target::Light(_)
            | Target::Binding(_)
            | Target::Condition(_, _) => self.component_object(id),
        };
        values::read(object, field)
    }

    /// One form edit is atomic and undoable, including all reference checks.
    pub(crate) fn set_component_field(
        &mut self,
        id: ObjectId,
        field: Field,
        text: &str,
    ) -> Result<(), String> {
        if field.key == "checkpoint_name" {
            return self.set_checkpoint_name(id, text);
        }
        if field.target == Target::HordeReward
            && !crate::engine::level::zombie_horde::enabled(self.level())
        {
            return Err("Enable Zombie Horde before editing reward switches".into());
        }
        let value = values::parse(field, text)?;
        if field.target == Target::NewState {
            return self.add_state(id, text);
        }
        if let Target::State(index) = field.target
            && field.key == "name"
        {
            return self.rename_state(id, index, text);
        }
        if field.target == Target::Identity {
            return self.rename_instance(id, value.as_str().ok_or("Identity must be text")?);
        }
        let mut raw = self.raw().clone();
        if !matches!(
            field.target,
            // Attached light parameters contain no object references. Like
            // adding/removing a source, leave unrelated implicit IDs alone.
            Target::Light(_)
                | Target::Map
                | Target::MapPresentation
                | Target::Health
                | Target::Tools
                | Target::GameMode
                | Target::ZombieHorde
                | Target::Spawn
                | Target::Defaults
                | Target::Presentation
                | Target::Fog
        ) {
            objects::pin_prop_ids(&mut raw, self.level())?;
            super::gameplay::pin_gameplay_ids(&mut raw, self.level())?;
        }
        let record = field_record_mut(&mut raw, field, id)?;
        set_field_value(record, field, text, value);
        if field.target == Target::MapPresentation {
            remove_empty_presentation(&mut raw);
        }
        if matches!(
            field.target,
            Target::Health | Target::Tools | Target::GameMode
        ) {
            let _mode = raw
                .as_object_mut()
                .ok_or("Invalid level")?
                .entry("game_mode")
                .or_insert_with(
                    || serde_json::json!(crate::engine::game_mode::ModeInfo::default()),
                );
        }
        self.accept_edit(raw)
    }

    pub(crate) fn add_component(&mut self, id: ObjectId, kind: &str) -> Result<(), String> {
        if !(matches!(id, ObjectId::Prop(_) | ObjectId::Door(_))
            || matches!(id, ObjectId::SpawnPoint(_)) && kind == "npc_pistol")
        {
            return Err("Capabilities belong to a prop or door".into());
        }
        let value = match kind {
            "npc_pistol" => json!({"component":"npc_pistol","enabled":false,"targets":[]}),
            "health" => json!({"component":"health","max_hp":6_u16,"starting_hp":6_u16}),
            "interactable" => {
                json!({"component":"interactable","prompt":"Interact","enabled":true})
            }
            "light" => {
                json!({"component":"light","enabled":true,"switchable":false,"emission_scale":1.0_f32})
            }
            "light_response" => {
                json!({"component":"light_response","enter_intensity":0.035_f32,"exit_intensity":0.005_f32,"release_seconds":0.2_f32})
            }
            "audio" => json!({"component":"audio","sound":"switch_click","gain":1.0_f32}),
            "carry" => {
                let identities = self.level().prop_instance_ids();
                let item =
                    self.level()
                        .props
                        .iter()
                        .zip(identities)
                        .find(|(prop, _)| {
                            prop.is_physics_movable()
                                && prop.physics.as_ref().is_some_and(
                                    crate::engine::physics::PhysicsDef::allows_npc_carry,
                                )
                        })
                        .map(|(_, identity)| identity)
                        .ok_or("Add a pickup item before its NPC handoff")?;
                json!({"component":"carry","item":item,"socket":"hand.R","offset":[0.0_f32,0.0_f32,0.0_f32],"rotation_degrees":[0.0_f32,0.0_f32,0.0_f32],"idle_clip":"carry_idle","walk_clip":"carry_walk"})
            }
            _ => return Err("Choose a supported capability".into()),
        };
        let mut raw = self.raw().clone();
        objects::pin_prop_ids(&mut raw, self.level())?;
        let owner = if kind == "npc_pistol" {
            pistol_owner_mut(&mut raw, id)?
        } else {
            object_mut(&mut raw, id)?
        };
        let components = component_array(owner)?;
        if components
            .iter()
            .any(|entry| entry.get("component").and_then(Value::as_str) == Some(kind))
        {
            return Err("The capability already exists".into());
        }
        components.push(value);
        self.accept_edit(raw)
    }

    pub(crate) fn remove_component(&mut self, id: ObjectId, kind: &str) -> Result<(), String> {
        let mut raw = self.raw().clone();
        let owner = if kind == "npc_pistol" {
            pistol_owner_mut(&mut raw, id)?
        } else {
            object_mut(&mut raw, id)?
        };
        component_array(owner)?
            .retain(|entry| entry.get("component").and_then(Value::as_str) != Some(kind));
        self.accept_edit(raw)
    }

    pub(crate) fn add_state(&mut self, id: ObjectId, name: &str) -> Result<(), String> {
        if !matches!(id, ObjectId::Prop(_) | ObjectId::Door(_)) {
            return Err("State belongs to a prop or door".into());
        }
        let mut raw = self.raw().clone();
        objects::pin_prop_ids(&mut raw, self.level())?;
        component_array(object_mut(&mut raw, id)?)?
            .push(json!({"component":"state","name":name,"value":false}));
        self.accept_edit(raw)
    }

    pub(crate) fn remove_state(&mut self, id: ObjectId, index: usize) -> Result<(), String> {
        let mut raw = self.raw().clone();
        let components = component_array(object_mut(&mut raw, id)?)?;
        if components
            .get(index)
            .and_then(|entry| entry.get("component"))
            .and_then(Value::as_str)
            != Some("state")
        {
            return Err("State selection expired".into());
        }
        drop(components.remove(index));
        self.accept_edit(raw)
    }

    pub(crate) fn use_catalog_fixed_shape(
        &mut self,
        id: ObjectId,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<(), String> {
        let ObjectId::Prop(index) = id else {
            return Err("Select a prop".into());
        };
        let prop = self
            .level()
            .props
            .get(index)
            .ok_or("Prop selection expired")?;
        let raw = fixed_shape_candidate(self.raw(), &prop.model, id, catalog)?;
        self.accept_edit(raw)
    }

    pub(crate) fn add_attached_light(&mut self, id: ObjectId) -> Result<(), String> {
        if !matches!(id, ObjectId::Prop(_)) {
            return Err("Attached sources belong to fixed props".into());
        }
        let mut raw = self.raw().clone();
        let sources = object_mut(&mut raw, id)?
            .entry("lights")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("Invalid sources")?;
        if sources.len() >= crate::engine::level::MAX_PROP_LIGHTS {
            return Err("At most 16 attached sources are supported".into());
        }
        sources.push(json!({"shape":"point","offset":[0.0_f32,1.0_f32,0.0_f32],"intensity":1.0_f32,"range":5.0_f32,"color":[1.0_f32,1.0_f32,1.0_f32]}));
        self.accept_edit(raw)
    }

    pub(crate) fn remove_attached_light(
        &mut self,
        id: ObjectId,
        index: usize,
    ) -> Result<(), String> {
        let mut raw = self.raw().clone();
        let sources = object_mut(&mut raw, id)?
            .get_mut("lights")
            .and_then(Value::as_array_mut)
            .ok_or("No attached sources")?;
        if index >= sources.len() {
            return Err("Source selection expired".into());
        }
        drop(sources.remove(index));
        self.accept_edit(raw)
    }
}

fn atmosphere_record<'a>(
    raw: &'a mut Value,
    key: &str,
) -> Result<&'a mut serde_json::Map<String, Value>, String> {
    raw.as_object_mut()
        .ok_or("Invalid map")?
        .entry("environment")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Invalid environment")?
        .entry(key)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| "Invalid atmosphere".into())
}

fn field_record_mut(
    raw: &mut Value,
    field: Field,
    id: ObjectId,
) -> Result<&mut serde_json::Map<String, Value>, String> {
    match field.target {
        Target::Map => raw.as_object_mut().ok_or_else(|| "Invalid map".into()),
        Target::MapPresentation => raw
            .as_object_mut()
            .ok_or("Invalid map")?
            .entry("presentation")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| "Invalid presentation locks".into()),
        Target::ZombieHorde => raw
            .pointer_mut("/game_mode/zombie_horde")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| "Enable Zombie Horde before editing round rules".into()),
        Target::Health | Target::Tools | Target::GameMode | Target::Spawn | Target::Defaults => raw
            .as_object_mut()
            .ok_or("Invalid map")?
            .entry(if field.target == Target::GameMode {
                "game_mode"
            } else if field.target == Target::Tools {
                "tools"
            } else if field.target == Target::Health {
                "health"
            } else if field.target == Target::Spawn {
                "spawn"
            } else {
                "defaults"
            })
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| "Invalid map settings".into()),
        Target::Presentation => atmosphere_record(raw, "presentation"),
        Target::Fog => atmosphere_record(raw, "fog"),
        Target::Identity
        | Target::Object
        | Target::HordeReward
        | Target::Physics
        | Target::Filter
        | Target::Component(_)
        | Target::NewState
        | Target::State(_)
        | Target::Light(_)
        | Target::Binding(_)
        | Target::Condition(_, _) => {
            let owner = if field.target == Target::Component("npc_pistol") {
                pistol_owner_mut(raw, id)?
            } else {
                object_mut(raw, id)?
            };
            values::record_mut(owner, field.target)
        }
    }
}

fn remove_empty_presentation(raw: &mut Value) {
    if raw
        .get("presentation")
        .and_then(Value::as_object)
        .is_some_and(serde_json::Map::is_empty)
        && let Some(root) = raw.as_object_mut()
    {
        drop(root.remove("presentation"));
    }
}

fn set_field_value(
    record: &mut serde_json::Map<String, Value>,
    field: Field,
    text: &str,
    value: Value,
) {
    // A newly selected shape and its required dimensions must be validated
    // and installed as a single edit. Keep any previously authored dimensions
    // so switching back restores the original emitter.
    if matches!(field.target, Target::Light(_)) && field.key == "shape" {
        let mut supply = |key: &str, extent: f64| {
            let stored = record.entry(key).or_insert(Value::Null);
            if stored.is_null() {
                *stored = Value::from(extent);
            }
        };
        match value.as_str() {
            Some("rect") => {
                supply("half_width", 0.3_f64);
                supply("half_depth", 0.15_f64);
            }
            Some("line") => supply("length", 0.6_f64),
            _ => {}
        }
    }
    if (field.kind == Kind::Text && text.is_empty()) || value.is_null() {
        drop(record.remove(field.key));
    } else {
        drop(record.insert(field.key.into(), value));
    }
}

fn pistol_owner_mut(
    raw: &mut Value,
    id: ObjectId,
) -> Result<&mut serde_json::Map<String, Value>, String> {
    if let ObjectId::SpawnPoint(_) = id {
        let template = object_mut(raw, id)?
            .get("template")
            .and_then(Value::as_str)
            .ok_or("Spawn point needs an NPC template")?
            .to_string();
        return raw
            .get_mut("spawn_templates")
            .and_then(Value::as_array_mut)
            .and_then(|records| {
                records.iter_mut().find(|record| {
                    record.get("id").and_then(Value::as_str) == Some(template.as_str())
                })
            })
            .and_then(Value::as_object_mut)
            .ok_or_else(|| "Spawn template no longer exists".into());
    }
    object_mut(raw, id)
}

fn component_array(object: &mut serde_json::Map<String, Value>) -> Result<&mut Vec<Value>, String> {
    object
        .entry("components")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| "Invalid components".into())
}

fn fixed_shape_candidate(
    source: &Value,
    model: &str,
    id: ObjectId,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<Value, String> {
    let mut physics = catalog
        .placeable(model)
        .and_then(|entry| entry.physics.clone())
        .filter(|profile| profile.shape.is_some())
        .ok_or("This installed model has no fitted collision profile")?;
    physics.motion = crate::engine::physics::config::BodyMotion::Fixed;
    physics.pickup = false;
    physics.npc_only_movement = false;
    physics.reset_group = None;
    physics.water = None;
    let mut raw = source.clone();
    drop(object_mut(&mut raw, id)?.insert(
        "physics".into(),
        serde_json::to_value(physics).map_err(|error| error.to_string())?,
    ));
    Ok(raw)
}

pub(in crate::editor) fn catalog_collision_candidate(
    source: &Value,
    level: &crate::engine::level::LevelDef,
    index: usize,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<Value, String> {
    let prop = level.props.get(index).ok_or("Prop changed")?;
    if prop.physics.is_some() || prop.float.is_some() || prop.span.is_some() {
        return Err(
            "Authored physics, floating props and fitted spans require manual collision review"
                .into(),
        );
    }
    let id = ObjectId::Prop(index);
    if catalog
        .placeable(&prop.model)
        .and_then(|entry| entry.physics.as_ref())
        .is_some_and(|profile| profile.shape.is_some())
    {
        fixed_shape_candidate(source, &prop.model, id, catalog)
    } else {
        let mut result = source.clone();
        drop(object_mut(&mut result, id)?.insert("solid".into(), json!(true)));
        Ok(result)
    }
}
