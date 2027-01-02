//! Physics placement defaults and sparse edits to an existing prop's properties.

use std::collections::BTreeMap;

use super::{Document, ObjectId, ObjectKind, PreparedEdit, gameplay, objects};
use crate::engine::assets::{AssetCatalog, AssetSource, AssetType};
use crate::engine::level::{
    AnimatedDoorBox, AnimatedDoorDef, LightDef, PropEmissionDef, PropFloatDef, PropSpanDef,
};
use crate::engine::physics::{BodyMotion, PhysicsDef, ShapeDef};
use crate::engine::props::{PropAssets, rigid_model_bounds};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct Options {
    pub locked: bool,
    pub allow_pickup: bool,
    pub npc_only_movement: bool,
}

pub(super) fn music_box_preset(model: &str) -> Option<Value> {
    (model == "christmas:windup_music_box").then(|| {
        json!({
            "display_name": "Wind-up Music Box",
            "components": [
                {"component":"interactable","reach":1.8_f64,"prompt":"Wind music box"},
                {"component":"audio","sound":"christmas_music_box_wind"}
            ],
            "bindings": [{"on":"interact","actions":[{"action":"play_sound"}]}]
        })
    })
}

pub(in crate::editor) fn defaults(catalog: &AssetCatalog, model: &str) -> Result<Options, String> {
    let profile = placement_profile(catalog, model)?;
    Ok(Options {
        locked: false,
        allow_pickup: profile.pickup,
        npc_only_movement: false,
    })
}

pub(in crate::editor) fn placement_profile(
    catalog: &AssetCatalog,
    model: &str,
) -> Result<PhysicsDef, String> {
    let entry = catalog
        .placeable(model)
        .ok_or("Choose a catalog prop first")?;
    if entry.asset_type.as_str() != AssetType::PROP || entry.source != AssetSource::File {
        return Err("A Physics Prop requires a file-backed rigid prop, not an entity".into());
    }
    if !entry.editor_placement_lights.is_empty() {
        return Err("Use ordinary placement for a prop with catalog light sources".into());
    }
    if model == crate::engine::escalator::MODEL
        || model == crate::engine::electrical_panel::MODEL
        || crate::engine::animated_door::preset(model).is_some()
        || music_box_preset(model).is_some()
    {
        return Err("Use ordinary placement for this built-in mechanism".into());
    }
    let profiles = [
        entry.editor_placement_physics.as_ref(),
        entry.physics.as_ref(),
    ];
    if profiles
        .into_iter()
        .flatten()
        .any(|profile| profile.motion != BodyMotion::Dynamic)
    {
        return Err("This catalog model's physics are reserved. Use ordinary placement".into());
    }
    let mut profile = profiles
        .into_iter()
        .flatten()
        .next()
        .cloned()
        .unwrap_or_else(|| PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            ..PhysicsDef::default()
        });
    // An editor preset cannot enable pickup for an explicitly restricted asset.
    profile.pickup = profiles
        .into_iter()
        .flatten()
        .all(|candidate| candidate.pickup);
    Ok(profile)
}

/// Indices track surviving sources independently of their order in the edited list.
pub(in crate::editor) struct Source {
    pub original: Option<usize>,
    pub light: LightDef,
}

/// The source slot survives duplication and removal. Each edited contact
/// patches its own original record, including omitted grounding and exact axes.
pub(in crate::editor) struct Contact {
    pub original: usize,
    pub shape: AnimatedDoorBox,
}

#[derive(serde::Serialize)]
pub(in crate::editor) struct Door {
    pub clip: String,
    pub initial_open: bool,
    pub locked: bool,
    #[serde(skip)]
    pub contacts: Vec<Contact>,
}

impl From<&AnimatedDoorDef> for Door {
    fn from(door: &AnimatedDoorDef) -> Self {
        Self {
            clip: door.clip.clone(),
            initial_open: door.initial_open,
            locked: door.locked,
            contacts: door
                .boxes
                .iter()
                .cloned()
                .enumerate()
                .map(|(original, shape)| Contact { original, shape })
                .collect(),
        }
    }
}

#[derive(serde::Serialize)]
pub(in crate::editor) struct Properties {
    pub animated_door: Option<Door>,
    pub electrical_panel: Option<crate::engine::electrical_panel::Definition>,
    pub physics: Option<PhysicsDef>,
    pub editor_locked_pickup: Option<bool>,
    pub solid: bool,
    pub size: Option<[f32; 3]>,
    pub span: Option<PropSpanDef>,
    pub chimney_height: Option<f32>,
    pub float: Option<PropFloatDef>,
    pub display_name: Option<String>,
    pub character_texture: Option<String>,
    pub occludes: bool,
    pub material_overrides: BTreeMap<u16, String>,
    pub emission_overrides: BTreeMap<u16, PropEmissionDef>,
    #[serde(skip)]
    pub lights: Vec<Source>,
}

/// Compare the typed values to find the changed keys, but apply them to the
/// original record. Omitted defaults, aliases and extensions stay untouched.
fn patch_fields(
    target: &mut Map<String, Value>,
    before: &Value,
    after: &Value,
) -> Result<(), String> {
    let original = before.as_object().ok_or("Invalid property record")?;
    let edited = after.as_object().ok_or("Invalid property edits")?;
    for key in original.keys().filter(|key| !edited.contains_key(*key)) {
        drop(target.remove(key));
    }
    for (key, value) in edited {
        let previous = original.get(key).unwrap_or(&Value::Null);
        if previous == value {
            continue;
        }
        let name = if key == "intensity" && target.contains_key("brightness") {
            "brightness"
        } else {
            key
        };
        if value.is_null() {
            drop(target.remove(name));
        } else if previous.is_object()
            && value.is_object()
            && previous.get("kind") == value.get("kind")
            && let Some(fields) = target.get_mut(name).and_then(Value::as_object_mut)
        {
            patch_fields(fields, previous, value)?;
        } else if let (Some(source), Some(old), Some(new)) = (
            target.get_mut(name).and_then(Value::as_array_mut),
            previous.as_array(),
            value.as_array(),
        ) && source.len() == old.len()
            && old.len() == new.len()
            && old.iter().chain(new).all(Value::is_number)
        {
            for ((axis, before_axis), after_axis) in source.iter_mut().zip(old).zip(new) {
                if before_axis != after_axis {
                    axis.clone_from(after_axis);
                }
            }
        } else {
            drop(target.insert(name.into(), value.clone()));
        }
    }
    Ok(())
}

fn patch_contacts(
    record: &mut Map<String, Value>,
    previous: &Door,
    door: &Door,
) -> Result<(), String> {
    let boxes = record
        .get_mut("animated_door")
        .and_then(|value| value.get_mut("boxes"))
        .and_then(Value::as_array_mut)
        .ok_or("Animated door contacts are missing")?;
    let mut edited = Vec::with_capacity(door.contacts.len());
    for contact in &door.contacts {
        let original = previous
            .contacts
            .get(contact.original)
            .ok_or("The original door contact changed")?;
        let mut source = boxes
            .get(contact.original)
            .and_then(Value::as_object)
            .ok_or("The original door contact is unavailable")?
            .clone();
        patch_fields(
            &mut source,
            &encoded(&original.shape)?,
            &encoded(&contact.shape)?,
        )?;
        edited.push(Value::Object(source));
    }
    *boxes = edited;
    Ok(())
}

fn encoded(value: &impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

impl Document {
    pub(in crate::editor) fn available_physics_group(&self) -> Result<String, String> {
        gameplay::unused_physics_group(self.level())
    }

    pub(in crate::editor) fn prop_properties(&self, index: usize) -> Result<Properties, String> {
        let prop = self
            .level()
            .props
            .get(index)
            .ok_or("Select an existing prop")?;
        let locked = self
            .raw()
            .get("props")
            .and_then(|props| props.get(index))
            .and_then(|record| record.get("editor_locked_pickup"))
            .and_then(Value::as_bool);
        Ok(Properties {
            animated_door: prop.animated_door.as_ref().map(Door::from),
            electrical_panel: prop.electrical_panel,
            physics: prop.physics.clone(),
            editor_locked_pickup: locked,
            solid: prop.solid,
            size: prop.size,
            span: prop.span,
            chimney_height: prop.chimney_height,
            float: prop.float,
            display_name: prop.display_name.clone(),
            character_texture: prop.character_texture.clone(),
            occludes: prop.occludes,
            material_overrides: prop.material_overrides.clone(),
            emission_overrides: prop.emission_overrides.clone(),
            lights: prop
                .lights
                .iter()
                .cloned()
                .enumerate()
                .map(|(ordinal, light)| Source {
                    original: Some(ordinal),
                    light,
                })
                .collect(),
        })
    }

    pub(in crate::editor) fn prepare_prop_properties(
        &self,
        index: usize,
        properties: &Properties,
    ) -> Result<PreparedEdit, String> {
        let previous = self.prop_properties(index)?;
        let mut raw = self.raw().clone();
        let record = objects::object_mut(&mut raw, ObjectId::Prop(index))?;
        patch_fields(record, &encoded(&previous)?, &encoded(properties)?)?;
        if let Some((before, after)) = previous
            .animated_door
            .as_ref()
            .zip(properties.animated_door.as_ref())
        {
            patch_contacts(record, before, after)?;
        }
        if !previous.lights.is_empty() || !properties.lights.is_empty() {
            let mut edited = Vec::with_capacity(properties.lights.len());
            for source in &properties.lights {
                let Some(ordinal) = source.original else {
                    edited.push(encoded(&source.light)?);
                    continue;
                };
                let prior = previous
                    .lights
                    .get(ordinal)
                    .ok_or("The original light changed")?;
                let mut preserved = record
                    .get("lights")
                    .and_then(|lights| lights.get(ordinal))
                    .and_then(Value::as_object)
                    .ok_or("The original light is unavailable")?
                    .clone();
                patch_fields(
                    &mut preserved,
                    &encoded(&prior.light)?,
                    &encoded(&source.light)?,
                )?;
                edited.push(Value::Object(preserved));
            }
            if edited.is_empty() {
                drop(record.remove("lights"));
            } else {
                drop(record.insert("lights".into(), Value::Array(edited)));
            }
        }
        self.prepare_candidate(raw)
    }
}

impl Document {
    pub(in crate::editor) fn add_physics_prop(
        &mut self,
        position: [f32; 3],
        model: &str,
        catalog: &AssetCatalog,
        options: Options,
    ) -> Result<ObjectId, String> {
        let mut profile = placement_profile(catalog, model)?;
        if options.allow_pickup && !profile.pickup {
            return Err("This catalog model does not allow pickup".into());
        }
        if options.locked && options.npc_only_movement {
            return Err("Unlock object physics to enable NPC-only movement".into());
        }
        profile.npc_only_movement = options.npc_only_movement;
        let (min, max) = rigid_model_bounds(&mut PropAssets::load_default(), catalog, model)?;
        let (mut raw, id) =
            self.catalog_add_candidate(ObjectKind::Prop, position, Some(model), catalog)?;
        let object = objects::object_mut(&mut raw, id)?;
        if options.locked {
            // A fixed block is never a runtime pickup. Keep its independently
            // saved authoring choice without asking the physics format to allow it.
            drop(object.insert("editor_locked_pickup".into(), json!(options.allow_pickup)));
            // The fixed rigid shape owns loose-prop contacts. The existing
            // solid box is still the player controller's fixed scenery path.
            drop(object.insert("solid".into(), json!(true)));
            profile.motion = BodyMotion::Fixed;
            profile.pickup = false;
            profile.water = None;
            profile.reset_group = None;
            if profile.shape.is_none() {
                #[expect(
                    clippy::arithmetic_side_effects,
                    reason = "decoded rigid model bounds are finite and shape validation bounds the resulting half extents"
                )]
                let half = (glam::Vec3::from_array(max) - glam::Vec3::from_array(min)) * 0.5;
                profile.shape = Some(ShapeDef::Cuboid {
                    half_extents: half.to_array(),
                });
            }
        } else {
            profile.pickup = options.allow_pickup;
            if profile.reset_group.is_none() {
                profile.reset_group = Some(gameplay::unused_physics_group(self.level())?);
            }
        }
        drop(object.insert(
            "physics".into(),
            serde_json::to_value(profile).map_err(|error| error.to_string())?,
        ));
        self.accept_edit(raw)?;
        Ok(id)
    }
}
