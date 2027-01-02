//! Contextual authoring commands share engine definitions and one undo history.

use serde_json::{Value, json};

use crate::editor::App;
use crate::editor::actions::Popup;
use crate::editor::document::{GameplaySetting, ObjectId, ObjectKind};
use crate::editor::ui::Action;
use crate::engine::level::LevelSurfaces;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum GameplayChoice {
    Fixture,
    NewEntity,
    NewSpawn,
    NewSound,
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

pub(in crate::editor) fn number_setting(field: usize) -> Option<(GameplaySetting, &'static str)> {
    NUMBER_SETTINGS.get(field.checked_sub(100)?).copied()
}

pub(in crate::editor) fn number_field(setting: GameplaySetting) -> Option<usize> {
    NUMBER_SETTINGS
        .iter()
        .position(|(kind, _)| *kind == setting)
        .map(|index| index.saturating_add(100))
}

pub(in crate::editor) fn number_label(setting: GameplaySetting) -> &'static str {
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
    pub(in crate::editor) fn gameplay_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::AddCheckpoint => self.add_checkpoint_tool()?,
            Action::TriggerCheckpoint => self.set_trigger_checkpoint()?,
            Action::ToggleFeltlingElf => self.toggle_feltling_outfit()?,
            Action::MountSurface => self.start_mount()?,
            Action::MountTarget(target) => self.preview_mount(target)?,
            Action::MountApply => self.apply_mount()?,
            Action::ToggleLightMount => self.draft_light_mount()?,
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
                self.browser.reset_picker();
                self.popup = Some(Popup::GameplayChoices { choice, page: 0 });
            }
            Action::GameChoose(choice, index) => self.choose_gameplay(choice, index)?,
            Action::EmitterClock | Action::EmitterReset => self.change_emitter(action)?,
            Action::GameSetting(setting) => {
                if let Some(field) = number_field(setting) {
                    self.open_number(field)?;
                } else {
                    let id = self.selected.ok_or("Select an object first")?;
                    let doc = self.document.as_mut().ok_or("Open a project first")?;
                    let current = doc.gameplay_value(id, setting, &self.sound_catalog);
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
                    doc.set_gameplay_value(id, setting, value, &self.catalog, &self.sound_catalog)?;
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
        let position = self.supported_position(false)?;
        let doc = self.document.as_mut().ok_or("Open a project first")?;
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

    pub(in crate::editor) fn gameplay_choices(
        &self,
        choice: GameplayChoice,
    ) -> std::rc::Rc<[String]> {
        use crate::editor::browser::ChoiceKind;
        let Some(doc) = self.document.as_ref() else {
            return Vec::new().into();
        };
        match choice {
            GameplayChoice::Fixture => return self.browser.choices(ChoiceKind::Fixtures),
            GameplayChoice::NewEntity => return self.browser.choices(ChoiceKind::Entities),
            GameplayChoice::NewSpawn => return self.browser.choices(ChoiceKind::Models),
            GameplayChoice::EntityModel => {
                return self.browser.choices(
                    if matches!(self.selected, Some(ObjectId::SpawnPoint(_))) {
                        ChoiceKind::Models
                    } else {
                        ChoiceKind::Entities
                    },
                );
            }
            GameplayChoice::NewSound | GameplayChoice::Sound => self.sound_cues.clone(),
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
            GameplayChoice::Filter => trigger_choices(doc.level(), &self.catalog),
        }
        .into()
    }

    fn choose_gameplay(&mut self, choice: GameplayChoice, index: usize) -> Result<(), String> {
        if matches!(choice, GameplayChoice::Sound | GameplayChoice::NewSound) {
            self.preview_audio.clear_world();
            self.sound_preview_until = None;
        }
        let value = self
            .gameplay_choices(choice)
            .get(index)
            .cloned()
            .ok_or("Choice expired")?;
        let Some(id) = self.selected else {
            return self.add_chosen_gameplay(choice, &value);
        };
        let binding = self.selected_binding();
        let event = self.selected_event();
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        match choice {
            GameplayChoice::NewEntity | GameplayChoice::NewSpawn | GameplayChoice::NewSound => {
                return self.add_chosen_gameplay(choice, &value);
            }
            GameplayChoice::Fixture => return Err("Use Place or Apply".into()),
            GameplayChoice::Sound | GameplayChoice::EntityModel => {
                doc.set_gameplay_asset(id, &value, &self.catalog)?;
            }
            GameplayChoice::CharacterAppearance => {
                doc.set_character_appearance(id, index, &self.catalog)?;
            }
            GameplayChoice::EntityBehavior => doc.set_entity_behavior(id, index, &self.catalog)?,
            GameplayChoice::SpawnTemplate => doc.set_spawn_template(id, &value)?,
            GameplayChoice::Filter => {
                let filter = trigger_filter(index, &value, doc.level())?;
                doc.set_trigger_filter(id, filter)?;
            }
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
        self.finish_gameplay_choice(choice);
        Ok(())
    }

    fn finish_gameplay_choice(&mut self, choice: GameplayChoice) {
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
            Some(Popup::Components {
                page: crate::editor::ui::components::Section::Actions.first(),
            })
        } else {
            Some(Popup::Gameplay { page: 0 })
        };
        self.status = "Updated gameplay configuration. Cmd/Ctrl Z to undo.".into();
    }

    pub(in crate::editor) fn supported_position(&self, relative: bool) -> Result<[f32; 3], String> {
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let surfaces = LevelSurfaces::new(doc.level());
        let [mut x, _, mut z] = self.viewport.target();
        if self.view.snap {
            x = (x / self.step).round() * self.step;
            z = (z / self.step).round() * self.step;
        }
        let floor = surfaces
            .floor_near(x, z, self.placement_floor())
            .ok_or("Frame a room floor before adding an object here.")?;
        let base = if relative {
            surfaces
                .floor_y_at(x, z)
                .ok_or("The position has no supporting room.")?
        } else {
            0.0
        };
        Ok([x, floor - base, z])
    }

    pub(in crate::editor) fn add_gameplay(&mut self, kind: ObjectKind) -> Result<(), String> {
        let (choice, status) = match kind {
            ObjectKind::Entity => (
                GameplayChoice::NewEntity,
                "Choose an entity model to place on the active floor.",
            ),
            ObjectKind::SpawnPoint => (
                GameplayChoice::NewSpawn,
                "Choose a model for a new ungrouped spawn and its template.",
            ),
            ObjectKind::Audio => (
                GameplayChoice::NewSound,
                "Choose a sound. The new emitter starts stopped.",
            ),
            ObjectKind::Light => {
                return self.start_placement(crate::editor::tools::construction::Tool::Light);
            }
            ObjectKind::Trigger | ObjectKind::GroundFog | ObjectKind::FogRegion => {
                return self.place_gameplay(kind, None);
            }
            ObjectKind::Door
            | ObjectKind::FloorRegion
            | ObjectKind::Ramp
            | ObjectKind::Prop
            | ObjectKind::Room
            | ObjectKind::Wall => return Err("Use the corresponding construction tool.".into()),
        };
        self.browser.reset_picker();
        self.popup = Some(Popup::GameplayChoices { choice, page: 0 });
        self.status = status.into();
        Ok(())
    }

    fn add_chosen_gameplay(&mut self, choice: GameplayChoice, value: &str) -> Result<(), String> {
        let kind = if choice == GameplayChoice::NewEntity {
            ObjectKind::Entity
        } else if choice == GameplayChoice::NewSpawn {
            ObjectKind::SpawnPoint
        } else if choice == GameplayChoice::NewSound {
            ObjectKind::Audio
        } else {
            return Err("Select an object first.".into());
        };
        self.place_gameplay(kind, Some(value))
    }

    fn place_gameplay(&mut self, kind: ObjectKind, asset: Option<&str>) -> Result<(), String> {
        let position = self.supported_position(kind == ObjectKind::Entity)?;
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        let id = if kind == ObjectKind::Entity {
            doc.add_mounted_model(
                kind,
                position,
                asset.ok_or("Choose an actor first.")?,
                &self.catalog,
                self.view.snap.then_some(self.step),
                |path| self.viewport.placement_model(path),
            )?
        } else {
            doc.add_with_catalog(kind, position, asset, &self.catalog)?
        };
        self.selected = Some(id);
        self.changed();
        self.popup = Some(Popup::Gameplay { page: 0 });
        self.status = "Added to the active floor. Edit properties or close to move it.".into();
        Ok(())
    }

    fn change_emitter(&mut self, action: Action) -> Result<(), String> {
        let id = self.selected.ok_or("Select a sound emitter.")?;
        let doc = self.document.as_mut().ok_or("Open a project first.")?;
        if action == Action::EmitterClock {
            doc.toggle_audio_clock(id)?;
        } else {
            doc.reset_audio_range(id, &self.sound_catalog)?;
        }
        self.changed();
        Ok(())
    }

    pub(in crate::editor) fn gameplay_number(&self, field: usize) -> Result<f32, String> {
        let (setting, _label) = number_setting(field).ok_or("Unknown gameplay value")?;
        let value = self
            .document
            .as_ref()
            .ok_or("Open a project first")?
            .gameplay_value(
                self.selected.ok_or("Select an object")?,
                setting,
                &self.sound_catalog,
            );
        serde_json::from_value::<f32>(value).map_err(|e| e.to_string())
    }

    pub(in crate::editor) fn apply_gameplay_number(
        &mut self,
        field: usize,
        value: f32,
    ) -> Result<(), String> {
        let (setting, _label) = number_setting(field).ok_or("Unknown gameplay value")?;
        self.document
            .as_mut()
            .ok_or("Open a project first")?
            .set_gameplay_value(
                self.selected.ok_or("Select an object")?,
                setting,
                Value::from(value),
                &self.catalog,
                &self.sound_catalog,
            )?;
        self.changed();
        Ok(())
    }
}

fn emitter_loops(doc: &crate::editor::document::Document, id: &str) -> bool {
    doc.level()
        .sound_emitters
        .iter()
        .any(|emitter| emitter.id == id && emitter.looped)
}

fn trigger_choices(
    level: &crate::engine::level::LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Vec<String> {
    let mut choices = vec![
        "Player".into(),
        "Any player or item".into(),
        "Any physical item".into(),
        "Carryable prop".into(),
        "NPC".into(),
    ];
    let ids = level.prop_instance_ids();
    let items = level
        .props
        .iter()
        .zip(&ids)
        .filter(|(prop, _)| prop.is_physics_movable());
    choices.extend(items.clone().map(|(_, id)| format!("Item: {id}")));
    choices.extend(
        level
            .props
            .iter()
            .zip(&ids)
            .filter(|(prop, _)| {
                prop.animated_door.is_none()
                    || prop.model != crate::engine::entities::volumes::PRESSURE_PLATE
            })
            .map(|(_, id)| format!("Entity: {id}")),
    );
    choices.extend(
        level
            .doors
            .iter()
            .map(|door| format!("Entity: {}", door.id)),
    );
    choices.extend(level.light_ids().map(|id| format!("Entity: {id}")));
    choices.extend(
        level
            .water_instance_ids()
            .into_iter()
            .map(|id| format!("Entity: {id}")),
    );
    choices.extend(
        level
            .sound_emitters
            .iter()
            .map(|sound| format!("Entity: {}", sound.id)),
    );
    choices.extend(level.effects.iter().enumerate().map(|(index, effect)| {
        crate::engine::level::authored_instance_id(effect.id.as_deref()).map_or_else(
            || format!("Entity: effect_{}", index.saturating_add(1)),
            |id| format!("Entity: {id}"),
        )
    }));
    choices.extend(
        level
            .spawn_points
            .iter()
            .map(|point| format!("Entity: {}", point.id)),
    );
    let mut names = crate::engine::loader::named_spawn_ids(level)
        .into_iter()
        .collect::<Vec<_>>();
    names.sort_unstable();
    choices.extend(names.into_iter().map(|id| format!("Entity: {id}")));
    choices.extend(items.map(|(_, id)| format!("Item with model: {id}")));
    choices.extend(
        catalog
            .placeable_entries()
            .into_iter()
            .map(|entry| format!("Item model: {}", entry.id)),
    );
    choices
}

fn trigger_filter(
    index: usize,
    value: &str,
    level: &crate::engine::level::LevelDef,
) -> Result<Value, String> {
    Ok(match index {
        0 => json!({"kind":"player"}),
        1 => json!({"kind":"any"}),
        2 => json!({"kind":"item"}),
        3 => json!({"kind":"carryable"}),
        4 => json!({"kind":"npc"}),
        _ => {
            if let Some(instance) = value.strip_prefix("Item: ") {
                json!({"kind":"item","instance":instance})
            } else if let Some(asset) = value.strip_prefix("Item model: ") {
                json!({"kind":"item","asset":asset})
            } else if let Some(instance) = value.strip_prefix("Item with model: ") {
                let (prop, _) = level
                    .props
                    .iter()
                    .zip(level.prop_instance_ids())
                    .find(|(prop, id)| prop.is_physics_movable() && id == instance)
                    .ok_or("The selected physical item no longer exists")?;
                json!({"kind":"item","asset":prop.model,"instance":instance})
            } else {
                json!({"kind":"entity","instance":value.strip_prefix("Entity: ").ok_or("Invalid entity filter")?})
            }
        }
    })
}
