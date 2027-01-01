//! Contextual properties and trigger wiring preserve raw source extensions.

use super::super::objects::{array_mut, object_mut};
use super::super::{Document, ObjectId, objects};
use super::triggers::set_trigger_policy;
use super::{GameplaySetting, unused_physics_group};
use crate::engine::assets::{AssetCatalog, AssetEntry};
use crate::engine::audio::{AudioCatalog, TimeDomain};
use crate::engine::physics::config::{BodyMotion, PhysicsDef};
use serde_json::{Value, json};

impl Document {
    /// Reads the contextual property without replacing unsupported source data.
    #[must_use]
    pub fn gameplay_value(
        &self,
        id: ObjectId,
        setting: GameplaySetting,
        audio: &AudioCatalog,
    ) -> Value {
        if let Some(value) = self
            .escalator_setting_value(id, setting)
            .or_else(|| self.spawn_zone_value(id, setting))
            .or_else(|| self.audio_setting(id, setting, audio))
            .or_else(|| self.template_setting(id, setting))
        {
            return value;
        }
        if let Some(number) = resolved_light_value(self.level(), id, setting) {
            return json!(number);
        }
        let (collection, index) = id.collection();
        let Some(object) = self.raw().get(collection).and_then(|v| v.get(index)) else {
            return Value::Null;
        };
        let source = if matches!(
            setting,
            GameplaySetting::Once | GameplaySetting::Cooldown | GameplaySetting::ExitEvent
        ) {
            object
                .get("bindings")
                .and_then(|v| v.get(0))
                .or_else(|| object.get("editor_trigger_policy"))
                .unwrap_or(&Value::Null)
        } else if setting.is_physics_profile() {
            object.get("physics").unwrap_or(&Value::Null)
        } else {
            object
        };
        if matches!(
            setting,
            GameplaySetting::Red | GameplaySetting::Green | GameplaySetting::Blue
        ) {
            let channel = if setting == GameplaySetting::Green {
                1
            } else if setting == GameplaySetting::Blue {
                2
            } else {
                0
            };
            return source
                .get("color")
                .and_then(|v| v.get(channel))
                .cloned()
                .unwrap_or_else(|| {
                    json!(
                        effective_color(self.level(), id)
                            .get(channel)
                            .copied()
                            .unwrap_or(1.0_f32)
                    )
                });
        }
        source
            .get(setting.key())
            .cloned()
            .unwrap_or_else(|| match setting {
                GameplaySetting::Enabled
                | GameplaySetting::Spatial
                | GameplaySetting::StartActive => json!(true),
                GameplaySetting::Brightness
                | GameplaySetting::Emission
                | GameplaySetting::Gain
                | GameplaySetting::Mass => json!(1.0_f32),
                GameplaySetting::FogFalloff => json!(crate::engine::level::DEFAULT_FOG_FALLOFF_M),
                GameplaySetting::Range => json!(crate::engine::lighting::DEFAULT_LIGHT_RANGE_M),
                GameplaySetting::Swing => json!(90.0_f32),
                GameplaySetting::Speed => json!(120.0_f32),
                GameplaySetting::FogDensity => json!(0.06_f32),
                GameplaySetting::Cooldown => json!(0.0_f32),
                GameplaySetting::Aggregate => json!("per_actor"),
                GameplaySetting::ExitEvent => json!("enter_volume"),
                GameplaySetting::EscalatorDirection
                | GameplaySetting::EscalatorInitialRunning
                | GameplaySetting::AudioNear
                | GameplaySetting::AudioFar => Value::Null,
                GameplaySetting::Red
                | GameplaySetting::Green
                | GameplaySetting::Blue
                | GameplaySetting::Switchable
                | GameplaySetting::Loop
                | GameplaySetting::Playing
                | GameplaySetting::Physics
                | GameplaySetting::Pickup
                | GameplaySetting::NpcOnlyMovement
                | GameplaySetting::Solid
                | GameplaySetting::ShadowOnly
                | GameplaySetting::Bidirectional
                | GameplaySetting::Locked
                | GameplaySetting::Once
                | GameplaySetting::Lifetime
                | GameplaySetting::SpawnScale
                | GameplaySetting::SpawnZone
                | GameplaySetting::ZoneCooldown
                | GameplaySetting::ZoneCount
                | GameplaySetting::ZoneWidth
                | GameplaySetting::ZoneDepth => json!(false),
            })
    }

    fn escalator_setting_value(&self, id: ObjectId, setting: GameplaySetting) -> Option<Value> {
        if !matches!(
            setting,
            GameplaySetting::EscalatorDirection | GameplaySetting::EscalatorInitialRunning
        ) {
            return None;
        }
        let ObjectId::Prop(index) = id else {
            return Some(Value::Null);
        };
        Some(
            self.level()
                .props
                .get(index)
                .and_then(|prop| prop.escalator.as_ref())
                .map_or(Value::Null, |definition| {
                    if setting == GameplaySetting::EscalatorInitialRunning {
                        json!(definition.initial_running)
                    } else {
                        json!(definition.direction)
                    }
                }),
        )
    }

    fn audio_range(&self, id: ObjectId, audio: &AudioCatalog) -> Option<[f32; 2]> {
        let ObjectId::Audio(index) = id else {
            return None;
        };
        let emitter = self.level().sound_emitters.get(index)?;
        emitter.attenuation.or_else(|| {
            audio
                .hearing_profile(&emitter.sound)
                .map(|(_, range, _)| range)
        })
    }

    fn audio_setting(
        &self,
        id: ObjectId,
        setting: GameplaySetting,
        audio: &AudioCatalog,
    ) -> Option<Value> {
        if !matches!(
            setting,
            GameplaySetting::AudioNear | GameplaySetting::AudioFar
        ) {
            return None;
        }
        let index = usize::from(setting == GameplaySetting::AudioFar);
        Some(
            self.audio_range(id, audio)
                .and_then(|pair| pair.get(index).copied())
                .map_or(Value::Null, Value::from),
        )
    }

    pub(in crate::editor) fn reset_audio_range(
        &mut self,
        id: ObjectId,
        audio: &AudioCatalog,
    ) -> Result<(), String> {
        let ObjectId::Audio(index) = id else {
            return Err("Select a sound emitter.".into());
        };
        let emitter = self
            .level()
            .sound_emitters
            .get(index)
            .ok_or("Sound emitter changed.")?;
        if audio.hearing_profile(&emitter.sound).is_none() {
            return Err("Choose an installed sound before using its range.".into());
        }
        let mut raw = self.raw().clone();
        drop(object_mut(&mut raw, id)?.remove("attenuation"));
        self.accept_edit(raw)
    }

    pub(in crate::editor) fn toggle_audio_clock(&mut self, id: ObjectId) -> Result<(), String> {
        let ObjectId::Audio(index) = id else {
            return Err("Select a sound emitter.".into());
        };
        let emitter = self
            .level()
            .sound_emitters
            .get(index)
            .ok_or("Sound emitter changed.")?;
        let mut raw = self.raw().clone();
        let clock = match emitter.time_domain {
            TimeDomain::World => TimeDomain::Real,
            TimeDomain::Real => TimeDomain::World,
        };
        drop(object_mut(&mut raw, id)?.insert("time_domain".into(), json!(clock)));
        self.accept_edit(raw)
    }
    fn template_setting(&self, id: ObjectId, setting: GameplaySetting) -> Option<Value> {
        if let ObjectId::SpawnPoint(i) = id {
            let template = self.level().spawn_points.get(i).and_then(|point| {
                self.level()
                    .spawn_templates
                    .iter()
                    .find(|t| t.id == point.template)
            });
            if setting == GameplaySetting::ShadowOnly {
                return Some(json!(template.is_some_and(|t| t.shadow_only)));
            }
            if setting == GameplaySetting::SpawnScale {
                return template.map(|t| json!(t.scale));
            }
            if setting == GameplaySetting::Lifetime {
                return Some(json!(
                    template.and_then(|t| t.lifetime_seconds).unwrap_or(0.0)
                ));
            }
        }
        None
    }

    /// Stage the native light Power field without committing or changing history.
    pub(in crate::editor) fn stage_light_power(
        raw: &mut Value,
        light: usize,
        power: f32,
    ) -> Result<(), String> {
        if !power.is_finite() {
            return Err("Enter a finite number".into());
        }
        let object = object_mut(raw, ObjectId::Light(light))?;
        drop(object.insert(GameplaySetting::Brightness.key().into(), Value::from(power)));
        Ok(())
    }

    fn stage_audio_attenuation(
        &self,
        raw: &mut Value,
        id: ObjectId,
        setting: GameplaySetting,
        value: Value,
        audio: &AudioCatalog,
    ) -> Result<(), String> {
        if !matches!(id, ObjectId::Audio(_)) {
            return Err("Attenuation belongs to a standalone sound emitter".into());
        }
        let object = object_mut(raw, id)?;
        let mut distances = self
            .audio_range(id, audio)
            .ok_or("Select an installed cue before editing its range.")?;
        let component = distances
            .get_mut(usize::from(setting == GameplaySetting::AudioFar))
            .ok_or("Invalid attenuation vector")?;
        *component = serde_json::from_value(value).map_err(|error| error.to_string())?;
        drop(object.insert("attenuation".into(), json!(distances)));
        Ok(())
    }

    /// Changes one supported property in one validated undo step.
    ///
    /// # Errors
    /// Invalid capabilities or out-of-range values leave the document unchanged.
    pub fn set_gameplay_value(
        &mut self,
        id: ObjectId,
        setting: GameplaySetting,
        value: Value,
        catalog: &AssetCatalog,
        audio: &AudioCatalog,
    ) -> Result<(), String> {
        if setting.is_spawn_zone() {
            return self.set_spawn_zone(id, setting, value);
        }
        let mut raw = self.raw().clone();
        if let (ObjectId::Light(light), GameplaySetting::Brightness) = (id, setting) {
            let power = serde_json::from_value(value)
                .map_err(|error| format!("Invalid light Power: {error}"))?;
            Self::stage_light_power(&mut raw, light, power)?;
            return self.accept_edit(raw);
        }
        if matches!(
            setting,
            GameplaySetting::AudioNear | GameplaySetting::AudioFar
        ) {
            self.stage_audio_attenuation(&mut raw, id, setting, value, audio)?;
            return self.accept_edit(raw);
        }
        if setting == GameplaySetting::ShadowOnly {
            return self.set_shadow_only(id, value);
        }
        if matches!(
            setting,
            GameplaySetting::Lifetime | GameplaySetting::SpawnScale
        ) {
            let ObjectId::SpawnPoint(i) = id else {
                return Err("Select a spawn point template".into());
            };
            let point = self
                .level()
                .spawn_points
                .get(i)
                .ok_or("Spawn point no longer exists")?;
            let template = self
                .level()
                .spawn_templates
                .iter()
                .position(|v| v.id == point.template)
                .ok_or("Spawn template no longer exists")?;
            let definition = array_mut(&mut raw, "spawn_templates")?
                .get_mut(template)
                .and_then(Value::as_object_mut)
                .ok_or("Invalid template")?;
            if setting == GameplaySetting::Lifetime && value.as_f64() == Some(0.0_f64) {
                drop(definition.remove("lifetime_seconds"));
            } else {
                drop(definition.insert(setting.key().into(), value));
            }
        } else if setting == GameplaySetting::Physics {
            set_physics_enabled(
                &mut raw,
                self.level(),
                id,
                value.as_bool().unwrap_or(false),
                catalog,
            )?;
        } else if matches!(
            setting,
            GameplaySetting::Once | GameplaySetting::Cooldown | GameplaySetting::ExitEvent
        ) {
            set_trigger_policy(&mut raw, id, setting, value)?;
        } else if setting.is_physics_profile() {
            let object = object_mut(&mut raw, id)?
                .get_mut("physics")
                .and_then(Value::as_object_mut)
                .ok_or("Enable physics first")?;
            if setting == GameplaySetting::NpcOnlyMovement && value == json!(false) {
                drop(object.remove(setting.key()));
            } else {
                drop(object.insert(setting.key().into(), value));
            }
        } else if matches!(
            setting,
            GameplaySetting::EscalatorDirection | GameplaySetting::EscalatorInitialRunning
        ) {
            set_escalator_setting(&mut raw, id, setting, value)?;
        } else if matches!(
            setting,
            GameplaySetting::Red | GameplaySetting::Green | GameplaySetting::Blue
        ) {
            let channel = if setting == GameplaySetting::Green {
                1
            } else if setting == GameplaySetting::Blue {
                2
            } else {
                0
            };
            let object = object_mut(&mut raw, id)?;
            let default_color = effective_color(self.level(), id);
            let color = object
                .entry("color")
                .or_insert_with(|| json!(default_color))
                .as_array_mut()
                .ok_or("Invalid color")?;
            *color.get_mut(channel).ok_or("Invalid color channel")? = value;
        } else {
            drop(object_mut(&mut raw, id)?.insert(setting.key().into(), value));
        }
        self.accept_edit(raw)
    }

    /// Assigns an installed built-in fixture, model or sound identity.
    ///
    /// # Errors
    /// Rejects invalid resulting scenes without changing history.
    pub fn set_gameplay_asset(
        &mut self,
        id: ObjectId,
        asset: &str,
        catalog: &AssetCatalog,
    ) -> Result<(), String> {
        if let ObjectId::Light(light) = id {
            if self.level().ceiling_lights.get(light).is_none() {
                return Err("Select a light first, then apply this fixture.".into());
            }
            if catalog.get(asset).is_none_or(|entry| !entry.is_light()) {
                return Err("Choose a light fixture from the catalog".into());
            }
            let mut raw = self.asset_candidate_base()?;
            let fixture = object_mut(&mut raw, id)?;
            let mount = if crate::engine::lighting::fixture_profile(asset).kind
                == crate::engine::lighting::FixtureKind::WallSconce
            {
                "wall"
            } else {
                "ceiling"
            };
            drop(fixture.insert("mount".into(), mount.into()));
            drop(fixture.insert("fixture".into(), asset.into()));
            // The native commit gateway admits the draft before its only full validation.
            return self.accept_edit(raw);
        }
        let mut raw = self.asset_candidate_base()?;
        let key = match id {
            ObjectId::Light(_) => return Err("Select a light fixture".into()),
            ObjectId::Audio(_) => "sound",
            ObjectId::SpawnPoint(i) => {
                if catalog.placeable(asset).is_none() {
                    return Err("Choose a built-in model".into());
                }
                let point = self
                    .level()
                    .spawn_points
                    .get(i)
                    .ok_or("Spawn point no longer exists")?;
                let template = self
                    .level()
                    .spawn_templates
                    .iter()
                    .position(|v| v.id == point.template)
                    .ok_or("Template no longer exists")?;
                drop(
                    array_mut(&mut raw, "spawn_templates")?
                        .get_mut(template)
                        .and_then(Value::as_object_mut)
                        .ok_or("Invalid template")?
                        .insert("model".into(), asset.into()),
                );
                return self.accept_edit(raw);
            }
            ObjectId::Prop(index) => {
                let entry = self.prop_replacement_entry(index, asset, catalog)?;
                if let Some(size) = entry.size {
                    drop(object_mut(&mut raw, id)?.insert("size".into(), json!(size)));
                }
                drop(object_mut(&mut raw, id)?.insert("solid".into(), json!(entry.solid)));
                "model"
            }
            ObjectId::Decal(_)
            | ObjectId::Column(_)
            | ObjectId::Pillar(_)
            | ObjectId::ArcWall(_)
            | ObjectId::Room(_)
            | ObjectId::Wall(_)
            | ObjectId::WallSegment(_)
            | ObjectId::Ramp(_)
            | ObjectId::FloorRegion(_)
            | ObjectId::Door(_)
            | ObjectId::Trigger(_)
            | ObjectId::FogRegion(_)
            | ObjectId::GroundFog(_) => return Err("Choose a light, sound or entity".into()),
        };
        if matches!(id, ObjectId::Prop(_)) {
            let object = object_mut(&mut raw, id)?;
            clear_model_specific_fields(object, asset);
            objects::apply_mechanism_preset(&mut raw, id, asset)?;
        }
        drop(object_mut(&mut raw, id)?.insert(key.into(), asset.into()));
        self.accept_edit(raw)
    }

    pub(in crate::editor) fn prop_replacement_entry<'a>(
        &self,
        index: usize,
        asset: &str,
        catalog: &'a AssetCatalog,
    ) -> Result<&'a AssetEntry, &'static str> {
        let entry = catalog.placeable(asset).ok_or("Choose a built-in model")?;
        let prop = self
            .level()
            .props
            .get(index)
            .ok_or("Prop no longer exists")?;
        let source = self
            .raw()
            .get("props")
            .and_then(|records| records.get(index));
        if source.is_some_and(|record| {
            record.get("animated_door").is_some()
                || record.get("escalator").is_some_and(Value::is_object)
        }) {
            return Err("Do not replace a live mechanism's model; place another preset");
        }
        if prop.model != asset
            && (!entry.editor_placement_lights.is_empty()
                || (!prop.lights.is_empty()
                    && catalog
                        .placeable(&prop.model)
                        .is_some_and(|old| !old.editor_placement_lights.is_empty())))
        {
            return Err("Place a new prop to change a model with catalog light sources");
        }
        Ok(entry)
    }

    fn asset_candidate_base(&self) -> Result<Value, String> {
        let mut raw = self.raw().clone();
        objects::pin_prop_ids(&mut raw, self.level())?;
        super::pin_gameplay_ids(&mut raw, self.level())?;
        Ok(raw)
    }
}

fn clear_model_specific_fields(object: &mut serde_json::Map<String, Value>, model: &str) {
    for (compatible, field) in [
        (
            crate::engine::props::feltling_costume::FELTLING_ID,
            "feltling_costume",
        ),
        (
            crate::engine::props::extractor_hood::MODEL,
            "chimney_height",
        ),
    ] {
        if model != compatible {
            drop(object.remove(field));
        }
    }
}

fn set_escalator_setting(
    raw: &mut Value,
    id: ObjectId,
    setting: GameplaySetting,
    value: Value,
) -> Result<(), String> {
    let ObjectId::Prop(_) = id else {
        return Err("Belt settings belong to an escalator".into());
    };
    let escalator = object_mut(raw, id)?
        .get_mut("escalator")
        .and_then(Value::as_object_mut)
        .ok_or("Belt settings belong to an escalator")?;
    drop(escalator.insert(setting.key().into(), value));
    Ok(())
}

fn set_physics_enabled(
    raw: &mut Value,
    level: &crate::engine::level::LevelDef,
    id: ObjectId,
    enabled: bool,
    catalog: &AssetCatalog,
) -> Result<(), String> {
    let ObjectId::Prop(index) = id else {
        return Err("Physics belongs to a prop".into());
    };
    objects::pin_prop_ids(raw, level)?;
    let object = object_mut(raw, id)?;
    if enabled {
        let prop = level.props.get(index).ok_or("Prop no longer exists")?;
        let mut profile = catalog
            .placeable(&prop.model)
            .and_then(|v| v.physics.clone())
            .unwrap_or_else(|| PhysicsDef {
                motion: BodyMotion::Dynamic,
                pickup: true,
                ..PhysicsDef::default()
            });
        if !profile.motion.is_movable() {
            profile.motion = BodyMotion::Dynamic;
        }
        if profile.reset_group.is_none() {
            profile.reset_group = Some(unused_physics_group(level)?);
        }
        drop(object.insert(
            "physics".into(),
            serde_json::to_value(profile).map_err(|e| e.to_string())?,
        ));
    } else {
        drop(object.remove("physics"));
    }
    Ok(())
}

fn effective_color(level: &crate::engine::level::LevelDef, id: ObjectId) -> [f32; 3] {
    let global = level.environment.unwrap_or_default().fog.color;
    match id {
        ObjectId::Light(index) => level
            .ceiling_lights
            .get(index)
            .map_or([1.0_f32; 3], |light| light.emitted_color().to_array()),
        ObjectId::FogRegion(index) => level
            .fog_regions
            .get(index)
            .and_then(|fog| fog.color)
            .unwrap_or(global),
        ObjectId::GroundFog(index) => level
            .ground_fog
            .get(index)
            .and_then(|fog| fog.color)
            .unwrap_or(global),
        ObjectId::Decal(_)
        | ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::Prop(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_)
        | ObjectId::Audio(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::SpawnPoint(_) => [1.0_f32; 3],
    }
}

fn resolved_light_value(
    level: &crate::engine::level::LevelDef,
    id: ObjectId,
    setting: GameplaySetting,
) -> Option<f32> {
    if let ObjectId::Light(index) = id
        && let Some(light) = level.ceiling_lights.get(index)
    {
        let color = light.emitted_color();
        let resolved = match setting {
            GameplaySetting::Brightness => Some(light.intensity()),
            GameplaySetting::Range => Some(light.range()),
            GameplaySetting::Emission => Some(light.emission_intensity()),
            GameplaySetting::Red => Some(color.r),
            GameplaySetting::Green => Some(color.g),
            GameplaySetting::Blue => Some(color.b),
            GameplaySetting::Enabled
            | GameplaySetting::Switchable
            | GameplaySetting::Gain
            | GameplaySetting::AudioNear
            | GameplaySetting::AudioFar
            | GameplaySetting::Loop
            | GameplaySetting::Playing
            | GameplaySetting::Spatial
            | GameplaySetting::Physics
            | GameplaySetting::Pickup
            | GameplaySetting::NpcOnlyMovement
            | GameplaySetting::Mass
            | GameplaySetting::Solid
            | GameplaySetting::StartActive
            | GameplaySetting::ShadowOnly
            | GameplaySetting::Bidirectional
            | GameplaySetting::EscalatorDirection
            | GameplaySetting::EscalatorInitialRunning
            | GameplaySetting::Locked
            | GameplaySetting::Swing
            | GameplaySetting::Speed
            | GameplaySetting::Once
            | GameplaySetting::Cooldown
            | GameplaySetting::Aggregate
            | GameplaySetting::ExitEvent
            | GameplaySetting::FogDensity
            | GameplaySetting::FogFalloff
            | GameplaySetting::Lifetime
            | GameplaySetting::SpawnScale
            | GameplaySetting::SpawnZone
            | GameplaySetting::ZoneCooldown
            | GameplaySetting::ZoneCount
            | GameplaySetting::ZoneWidth
            | GameplaySetting::ZoneDepth => None,
        };
        if let Some(number) = resolved {
            return Some(number);
        }
    }
    None
}
