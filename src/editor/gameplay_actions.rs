//! Contextual authoring commands share engine definitions and one undo history.

use serde_json::{Value, json};

use super::App;
use super::actions::Popup;
use super::document::{GameplaySetting, ObjectId, ObjectKind};
use super::ui::Action;
use crate::engine::level::LevelSurfaces;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GameplayChoice {
    Fixture,
    Sound,
    EntityModel,
    EntityBehavior,
    CharacterAppearance,
    SpawnTemplate,
    Filter,
    SoundAction,
    DoorAction,
    MechanismAction,
    SpawnAction,
    PhysicsAction,
    TransitionAction,
    HealthKitAction,
}

const NUMBER_SETTINGS: [(GameplaySetting, &str); 21] = [
    (GameplaySetting::Brightness, "Power"),
    (GameplaySetting::Range, "Range m"),
    (GameplaySetting::Red, "Red"),
    (GameplaySetting::Green, "Green"),
    (GameplaySetting::Blue, "Blue"),
    (GameplaySetting::Emission, "Face glow"),
    (GameplaySetting::Gain, "Gain"),
    (GameplaySetting::Mass, "Mass kg"),
    (GameplaySetting::Swing, "Swing deg"),
    (GameplaySetting::Speed, "Speed deg/s"),
    (GameplaySetting::Cooldown, "Cooldown s"),
    (GameplaySetting::FogDensity, "Density / m"),
    (GameplaySetting::FogFalloff, "Edge fade m"),
    (GameplaySetting::Lifetime, "Lifetime s"),
    (GameplaySetting::AudioNear, "Near m"),
    (GameplaySetting::AudioFar, "Far m"),
    (GameplaySetting::ZoneCooldown, "Cooldown s"),
    (GameplaySetting::ZoneCount, "Count"),
    (GameplaySetting::ZoneWidth, "Width m"),
    (GameplaySetting::ZoneDepth, "Depth m"),
    (GameplaySetting::SpawnScale, "Model scale"),
];

pub(super) fn number_setting(field: usize) -> Option<(GameplaySetting, &'static str)> {
    NUMBER_SETTINGS.get(field.checked_sub(100)?).copied()
}

pub(super) fn number_field(setting: GameplaySetting) -> Option<usize> {
    NUMBER_SETTINGS
        .iter()
        .position(|(kind, _)| *kind == setting)
        .map(|index| index.saturating_add(100))
}

pub(super) fn number_label(setting: GameplaySetting) -> &'static str {
    number_field(setting)
        .and_then(number_setting)
        .map_or_else(|| setting.key(), |(_, label)| label)
}

impl App {
    fn toggle_feltling_outfit(&mut self) -> Result<(), String> {
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .toggle_feltling_elf(self.selected.ok_or("Select a Feltling")?)?;
        self.changed();
        self.status = "Changed this Feltling's outfit.".into();
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Contextual gameplay commands are routed before the exhaustive application dispatcher."
    )]
    pub(super) fn gameplay_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::AddCheckpoint => self.add_checkpoint_tool()?,
            Action::TriggerCheckpoint => self.set_trigger_checkpoint()?,
            Action::ToggleFeltlingElf => self.toggle_feltling_outfit()?,
            Action::MountSurface => {
                self.document
                    .as_mut()
                    .ok_or("Open a project first")?
                    .mount_to_surface(
                        self.selected.ok_or("Select a prop or fixture")?,
                        self.view.snap.then_some(self.step),
                    )?;
                self.changed();
                self.status = "Mounted to the carrier surface. Cmd/Ctrl Z to undo.".into();
            }
            Action::ToggleLightMount => {
                self.document
                    .as_mut()
                    .ok_or("Open a project first")?
                    .toggle_light_mount(self.selected.ok_or("Select a fixture")?)?;
                self.changed();
                self.status =
                    "Carrier type changed. Use Mount surface to align with geometry.".into();
            }
            Action::Create => self.popup = Some(Popup::Create),
            Action::Gameplay if matches!(self.selected, Some(ObjectId::Decal(_))) => {
                self.popup = Some(Popup::WallSigns);
            }
            Action::Gameplay => {
                self.preview_audio.clear_world();
                self.sound_preview_until = None;
                self.popup = Some(Popup::Gameplay { page: 0 });
            }
            Action::GameplayActions => self.popup = Some(Popup::GameplayActions),
            Action::GamePick(choice) => {
                self.browser.popup_choice = None;
                self.browser.query.clear();
                self.browser.theme = 0;
                self.popup = Some(Popup::GameplayChoices { choice, page: 0 });
            }
            Action::GameChoose(choice, index) => self.choose_gameplay(choice, index)?,
            Action::GameSetting(setting) => {
                if let Some(field) = number_field(setting) {
                    self.open_number(field)?;
                } else {
                    let id = self.selected.ok_or("Select an object first")?;
                    let doc = self.document.as_mut().ok_or("Open a project first")?;
                    let current = doc.gameplay_value(id, setting);
                    let value = match setting {
                        GameplaySetting::Physics => json!(
                            matches!(id,ObjectId::Prop(i) if doc.level().props.get(i).is_some_and(|v|v.physics.is_none()))
                        ),
                        GameplaySetting::Aggregate => {
                            json!(if current.as_str() == Some("aggregate") {
                                "per_actor"
                            } else {
                                "aggregate"
                            })
                        }
                        GameplaySetting::ExitEvent => {
                            json!(match current.as_str() {
                                Some("exit_volume") => "dwell_volume",
                                Some("dwell_volume") => "enter_volume",
                                _ => "exit_volume",
                            })
                        }
                        GameplaySetting::EscalatorDirection => {
                            use crate::engine::escalator::Direction::{Down, Up};
                            json!(if current == json!(Down) { Up } else { Down })
                        }
                        _ => json!(!current.as_bool().unwrap_or(false)),
                    };
                    doc.set_gameplay_value(id, setting, value, &self.catalog)?;
                    self.changed();
                    self.status = "Gameplay property updated. Cmd/Ctrl Z to undo.".into();
                }
            }
            Action::RemoveTriggerStep(index) => {
                let binding = self.selected_binding();
                self.document
                    .as_mut()
                    .ok_or("Open a project first")?
                    .remove_binding_action(
                        self.selected.ok_or("Select an event owner")?,
                        binding,
                        index,
                    )?;
                self.changed();
            }
            Action::PreviewQuality => self.viewport.cycle_lighting(),
            Action::EnvironmentPreview => {
                self.viewport
                    .set_environment_preview(!self.viewport.environment_preview());
                self.changed();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn add_checkpoint_tool(&mut self) -> Result<(), String> {
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        let mut position = self.viewport.target();
        position[1] = LevelSurfaces::new(doc.level())
            .floor_y_at(position[0], position[2])
            .ok_or("Place checkpoints over a supported room floor")?;
        self.selected = Some(doc.add_checkpoint(position)?);
        self.changed();
        self.popup = Some(Popup::Gameplay { page: 0 });
        self.status="Checkpoint volume added. Resize/move normally; enable Gameplay saves in Project for this level.".into();

        Ok(())
    }

    fn set_trigger_checkpoint(&mut self) -> Result<(), String> {
        let id = self.selected.ok_or("Select a trigger")?;
        let doc = self.document.as_mut().ok_or("Open a project")?;
        if !matches!(id, ObjectId::Trigger(_)) {
            return Err("Select a trigger".into());
        }
        if doc.checkpoint_name(id).is_none() {
            let name = doc
                .component_object(id)
                .and_then(|object| object.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("Checkpoint")
                .to_string();
            doc.add_trigger_action(id, json!({"action":"save_checkpoint","name":name}))?;
        }
        self.changed();
        self.popup = Some(Popup::Gameplay { page: 0 });

        Ok(())
    }

    fn behavior_choices(&self) -> Vec<String> {
        let mut choices = [
            "Decorative / no AI",
            "Idle and observe",
            "Wander",
            "Follow player",
            "Flee player",
        ]
        .map(str::to_string)
        .to_vec();
        if matches!(self.selected, Some(ObjectId::SpawnPoint(_))) {
            choices.push("Scripted character / animation".into());
        }
        choices
    }

    pub(super) fn gameplay_choices(&self, choice: GameplayChoice) -> std::rc::Rc<[String]> {
        let Some(doc) = self.document.as_ref() else {
            return Vec::new().into();
        };
        match choice {
            GameplayChoice::Fixture => {
                return self.browser.choices(super::browser::ChoiceKind::Fixtures);
            }
            GameplayChoice::EntityModel => {
                use super::browser::ChoiceKind;
                return self.browser.choices(
                    if matches!(self.selected, Some(ObjectId::SpawnPoint(_))) {
                        ChoiceKind::Models
                    } else {
                        ChoiceKind::Entities
                    },
                );
            }
            GameplayChoice::Sound => self.sound_cues.clone(),
            GameplayChoice::CharacterAppearance => [
                "Original mannequin",
                "Black tint",
                "Man",
                "Woman",
                "Zombie",
                "Robot",
                "Scientist / lab coat",
            ]
            .map(str::to_string)
            .to_vec(),
            GameplayChoice::EntityBehavior => self.behavior_choices(),
            GameplayChoice::SpawnTemplate => doc
                .level()
                .spawn_templates
                .iter()
                .map(|template| template.id.clone())
                .collect(),
            GameplayChoice::HealthKitAction => (1..=6)
                .map(|hp| format!("Heal {hp} HP (1 HP = half a heart)"))
                .collect(),
            GameplayChoice::TransitionAction => doc.level_ids().map(str::to_string).collect(),
            GameplayChoice::SoundAction => doc
                .level()
                .sound_emitters
                .iter()
                .map(|v| v.id.clone())
                .collect(),
            GameplayChoice::DoorAction => doc.level().doors.iter().map(|v| v.id.clone()).collect(),
            GameplayChoice::MechanismAction => doc
                .level()
                .props
                .iter()
                .zip(doc.level().prop_instance_ids())
                .filter(|(prop, _)| prop.escalator.is_some() || prop.animated_door.is_some())
                .map(|(_, id)| id)
                .collect(),
            GameplayChoice::SpawnAction => doc
                .level()
                .spawn_points
                .iter()
                .map(|v| v.id.clone())
                .collect(),
            GameplayChoice::PhysicsAction => doc
                .level()
                .props
                .iter()
                .filter_map(|prop| prop.physics.as_ref()?.reset_group.clone())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect(),
            GameplayChoice::Filter => {
                let mut result = vec![
                    "Player".into(),
                    "Any player or item".into(),
                    "Any physical item".into(),
                    "Carryable prop".into(),
                    "NPC".into(),
                ];
                let ids = doc.level().prop_instance_ids();
                for (i, prop) in doc.level().props.iter().enumerate() {
                    if prop.physics.is_some() {
                        result.push(format!("Item: {}", ids.get(i).cloned().unwrap_or_default()));
                    }
                }
                for id in ids {
                    result.push(format!("Entity: {id}"));
                }
                result.extend(
                    doc.level()
                        .doors
                        .iter()
                        .map(|v| format!("Entity: {}", v.id)),
                );
                result
            }
        }
        .into()
    }

    fn choose_gameplay(&mut self, choice: GameplayChoice, index: usize) -> Result<(), String> {
        if choice == GameplayChoice::Sound {
            self.preview_audio.clear_world();
            self.sound_preview_until = None;
        }
        let value = self
            .gameplay_choices(choice)
            .get(index)
            .cloned()
            .ok_or("Choice expired")?;
        let id = self.selected.ok_or("Select an object")?;
        let binding = self.selected_binding();
        let event = self.selected_event();
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        match choice {
            GameplayChoice::Fixture => return Err("Use Place or Apply".into()),
            GameplayChoice::Sound | GameplayChoice::EntityModel => {
                doc.set_gameplay_asset(id, &value, &self.catalog)?;
            }
            GameplayChoice::CharacterAppearance => {
                doc.set_character_appearance(id, index, &self.catalog)?;
            }
            GameplayChoice::EntityBehavior => doc.set_entity_behavior(id, index, &self.catalog)?,
            GameplayChoice::SpawnTemplate => doc.set_spawn_template(id, &value)?,
            GameplayChoice::Filter => doc.set_trigger_filter(id, trigger_filter(index, &value)?)?,
            GameplayChoice::HealthKitAction => {
                let hp =
                    u16::try_from(index.saturating_add(1)).map_err(|error| error.to_string())?;
                doc.add_binding_action(id, binding, event, json!({"action":"health","target":{"kind":"player"},"change":{"kind":"health_kit","hp":hp}}))?;
            }
            GameplayChoice::TransitionAction => {
                doc.add_binding_action(
                    id,
                    binding,
                    event,
                    json!({"action":"change_level","level":value}),
                )?;
            }
            GameplayChoice::SoundAction => {
                let looping = emitter_loops(doc, &value);
                doc.add_binding_action(
                    id,
                    binding,
                    event,
                    json!({"action":"play_sound","target":value,"loop":looping}),
                )?;
            }
            GameplayChoice::DoorAction => {
                doc.add_binding_action(
                    id,
                    binding,
                    event,
                    json!({"action":"open","target":value}),
                )?;
            }
            GameplayChoice::MechanismAction => {
                let is_escalator = doc
                    .level()
                    .props
                    .iter()
                    .zip(doc.level().prop_instance_ids())
                    .any(|(prop, target)| target == value && prop.escalator.is_some());
                let action = if is_escalator {
                    json!({"action":"toggle_animation","target":value,"clip":crate::engine::escalator::CLIP})
                } else {
                    json!({"action":"toggle","target":value})
                };
                doc.add_binding_action(id, binding, event, action)?;
            }
            GameplayChoice::SpawnAction => {
                doc.add_binding_action(
                    id,
                    binding,
                    event,
                    json!({"action":"spawn_entity","point":value}),
                )?;
            }
            GameplayChoice::PhysicsAction => doc.add_binding_action(
                id,
                binding,
                event,
                json!({"action":"activate_physics_group","group":value}),
            )?,
        }
        self.changed();
        self.popup = if matches!(
            choice,
            GameplayChoice::SoundAction
                | GameplayChoice::DoorAction
                | GameplayChoice::MechanismAction
                | GameplayChoice::SpawnAction
                | GameplayChoice::PhysicsAction
                | GameplayChoice::TransitionAction
                | GameplayChoice::HealthKitAction
        ) {
            Some(Popup::Components { page: 4 })
        } else {
            Some(Popup::Gameplay { page: 0 })
        };
        self.status = "Updated gameplay configuration. Cmd/Ctrl Z to undo.".into();
        Ok(())
    }

    pub(super) fn add_gameplay(&mut self, kind: ObjectKind) -> Result<(), String> {
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        let mut position = self.viewport.target();
        position[1] = LevelSurfaces::new(doc.level())
            .floor_y_at(position[0], position[2])
            .unwrap_or(0.0);
        if self.view.snap {
            position = position.map(|v| (v / self.step).round() * self.step);
        }
        let asset = match kind {
            ObjectKind::Light => Some("core:fluorescent_panel_01"),
            ObjectKind::Audio => Some("empty_room"),
            ObjectKind::Entity | ObjectKind::SpawnPoint => Some("mannequin"),
            ObjectKind::Room
            | ObjectKind::Wall
            | ObjectKind::Prop
            | ObjectKind::Ramp
            | ObjectKind::FloorRegion
            | ObjectKind::Door
            | ObjectKind::Trigger
            | ObjectKind::FogRegion
            | ObjectKind::GroundFog => None,
        };
        self.selected = Some(doc.add_with_catalog(kind, position, asset, &self.catalog)?);
        let mount_error =
            if self.view.snap && matches!(kind, ObjectKind::Light | ObjectKind::Entity) {
                self.selected
                    .and_then(|id| doc.mount_to_surface(id, Some(self.step)).err())
            } else {
                None
            };
        self.changed();
        self.popup = Some(Popup::Gameplay { page: 0 });
        self.status =
            "Added object. Configure here; close to place and resize in the viewport.".into();
        if let Some(error) = mount_error {
            self.status = format!("Added object; adjust its mount: {error}");
        }
        Ok(())
    }

    pub(super) fn gameplay_number(&self, field: usize) -> Result<f32, String> {
        let (setting, _label) = number_setting(field).ok_or("Unknown gameplay value")?;
        let value = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .gameplay_value(self.selected.ok_or("Select an object")?, setting);
        serde_json::from_value::<f32>(value).map_err(|e| e.to_string())
    }

    pub(super) fn apply_gameplay_number(&mut self, field: usize, value: f32) -> Result<(), String> {
        let (setting, _label) = number_setting(field).ok_or("Unknown gameplay value")?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .set_gameplay_value(
                self.selected.ok_or("Select an object")?,
                setting,
                Value::from(value),
                &self.catalog,
            )?;
        self.changed();
        Ok(())
    }
}

fn emitter_loops(doc: &super::document::Document, id: &str) -> bool {
    doc.level()
        .sound_emitters
        .iter()
        .any(|emitter| emitter.id == id && emitter.looped)
}

fn trigger_filter(index: usize, value: &str) -> Result<Value, String> {
    Ok(match index {
        0 => json!({"kind":"player"}),
        1 => json!({"kind":"any"}),
        2 => json!({"kind":"item"}),
        3 => json!({"kind":"carryable"}),
        4 => json!({"kind":"npc"}),
        _ => {
            if let Some(instance) = value.strip_prefix("Item: ") {
                json!({"kind":"item","instance":instance})
            } else {
                json!({"kind":"entity","instance":value.strip_prefix("Entity: ").ok_or("Invalid entity filter")?})
            }
        }
    })
}
