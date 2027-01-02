//! Native presentation adapter for the shared entity command protocol.
use super::Session;
use crate::engine::audio::{AudioSystem, PlayRequest, SourceId, TimeDomain};
use crate::engine::entities::WorldCommand;
use crate::engine::entities::horde::SpawnRejection;
use crate::engine::physics::AimedItemAction;
use crate::engine::render::{DrawableSize, RenderCamera, Renderer, Vertex};
use crate::engine::scene::GestureKind;
use crate::game::session::CarriedItemTarget;
use crate::game::session::audio::Handling;
use crate::game::zombie_horde::RepairTarget;

#[derive(Clone, Copy)]
enum Target {
    World(usize, f32),
    Pickup(u64),
    Activate(u64, f32),
    RepairBoard(RepairTarget),
    Drop,
}

impl Session {
    pub(in crate::editor) fn reward_prompt(&self) -> Option<&str> {
        let Some(Target::World(index, _)) = self.target() else {
            return None;
        };
        let _reward = self.game.entities().horde_reward_at(index)?;
        self.game.interaction_prompt(index)
    }
    fn target(&self) -> Option<Target> {
        let eye = self.game.player_position;
        let direction = self.game.view_direction();
        let reach = crate::engine::interact::MAX_INTERACTION_REACH_M;
        if let Some(target) = self.game.carried_item_target(&self.physics.world) {
            return Some(match target {
                CarriedItemTarget::World { index, distance } => Target::World(index, distance),
                CarriedItemTarget::Repair(repair) => Target::RepairBoard(repair),
                CarriedItemTarget::Drop { key: _ } => Target::Drop,
            });
        }
        let world = self.game.interaction_target_hit();
        if let Some((key, distance)) = self.physics.world.first_body_hit(eye, direction, reach)
            && world.is_none_or(|(_, obstacle)| distance < obstacle)
        {
            return self
                .physics
                .world
                .aimed_item_action(eye, direction, key)
                .map(|action| match action {
                    AimedItemAction::Pickup => Target::Pickup(key),
                    AimedItemAction::Activate => Target::Activate(key, distance),
                });
        }
        world.map(|(index, distance)| Target::World(index, distance))
    }

    pub(super) fn target_snapshot(&self) -> serde_json::Value {
        match self.target() {
            Some(Target::World(index, _)) => {
                serde_json::json!({"kind":"world", "index":index, "id":self.game.interactables().items().get(index).map(|item| &item.id)})
            }
            Some(Target::Pickup(key)) => serde_json::json!({"kind":"pickup", "key":key}),
            Some(Target::Activate(key, _)) => serde_json::json!({"kind":"activate", "key":key}),
            Some(Target::RepairBoard(target)) => target.snapshot(),
            Some(Target::Drop) => serde_json::json!({"kind":"drop"}),
            None => serde_json::Value::Null,
        }
    }

    pub(super) fn interact(&mut self, audio: &mut AudioSystem) -> Result<(), String> {
        self.interactions = self.interactions.saturating_add(1);
        match self.target() {
            Some(Target::Pickup(key)) => {
                let picked = self.physics.world.pickup(
                    key,
                    self.game.player_position,
                    self.game.view_direction(),
                    self.game.player_yaw,
                );
                self.status = if picked {
                    self.game.cancel_hand_gesture();
                    let model = self
                        .physics
                        .authored
                        .iter()
                        .find_map(|(body, _, model)| (*body == key).then_some(model.as_str()));
                    if let Some(cue) = model.and_then(crate::game::session::audio::prop_cue) {
                        let _played = audio.play(
                            cue,
                            PlayRequest {
                                position: self.physics.world.body_center(key),
                                gain: 0.7,
                                time_domain: TimeDomain::Real,
                                bus: crate::engine::audio::AudioBus::Prop,
                                ..PlayRequest::default()
                            },
                        );
                    } else {
                        Handling::Grip.play(audio, self.physics.world.body_center(key));
                    }
                    format!(
                        "Picked up item. {} drops. Left click throws.",
                        self.settings.bindings.interact
                    )
                } else {
                    "Pickup blocked".into()
                };
            }
            Some(Target::Activate(key, distance)) => {
                self.status = if self.physics.world.activate(key) {
                    self.game.activate_gesture(distance);
                    Handling::Touch.play(audio, self.physics.world.body_center(key));
                    "Activated physics item"
                } else {
                    "Physics activation blocked"
                }
                .into();
            }
            Some(Target::RepairBoard(target)) => {
                self.status = if self
                    .game
                    .repair_carried_board(&mut self.physics.world, target.key)
                {
                    self.game.repair_gesture(&target);
                    Handling::Board.play(audio, self.physics.world.body_center(target.key));
                    "Reinstalled board"
                } else {
                    "Board repair blocked"
                }
                .into();
            }
            Some(Target::Drop) => {
                self.status = if self.game.drop_carried_item(&mut self.physics.world) {
                    self.game.release_gesture(GestureKind::Drop);
                    Handling::Release.play(audio, None);
                    "Dropped item"
                } else {
                    "Drop blocked: move the item clear"
                }
                .into();
            }
            Some(Target::World(index, distance)) => {
                if self.game.try_horde_purchase(index) {
                    self.game.reward_gesture(index, distance);
                    Handling::reward_switch(audio, &self.game, index);
                    return Ok(());
                }
                if let Some(report) = self.game.dispatch_interaction_at(Some(index)) {
                    Handling::authored_switch(audio, &self.game, index, &report);
                    self.status = format!(
                        "Used object: {} action(s), {} door(s), {} light(s)",
                        report.actions_run, report.doors_acted, report.lights_toggled
                    );
                    if report.unsupported > 0 || report.missing_targets > 0 {
                        return Err(format!(
                            "Interaction has {} unsupported action(s), {} missing target(s)",
                            report.unsupported, report.missing_targets
                        ));
                    }
                }
            }
            None => self.status = "No usable object in reach".into(),
        }
        Ok(())
    }

    pub(in crate::editor) fn append_board_repair_preview(
        &self,
        vertices: &mut Vec<Vertex>,
        camera: &RenderCamera,
        drawable: DrawableSize,
        layout: crate::editor::ui::layout::Layout,
    ) {
        if self.physics.world.held_mounted_item().is_none()
            || self.gameplay_controls_blocked()
            || self.message_view().is_some()
        {
            return;
        }
        if let Some(Target::RepairBoard(target)) = self.target() {
            use crate::editor::ui::{INK, Paint, rect, text};

            target.append_outline(vertices, camera, drawable);
            let prompt_start = vertices.len();
            let prompt = target.prompt(&self.settings.bindings.interact);
            let width = crate::engine::render::text::text_width(&prompt, 0.5);
            let left = width.mul_add(-0.5, 240.0);
            let prompt_y = if self.subtitles().is_some() {
                191.0
            } else {
                232.0
            };
            let mut paint = Paint(vertices);
            rect(
                &mut paint,
                [left - 5.0, prompt_y, width + 10.0, 12.0],
                [0.06, 0.07, 0.075, 0.9],
            );
            text(&mut paint, &prompt, left, prompt_y + 2.0, INK, 64);
            for vertex in vertices.iter_mut().skip(prompt_start) {
                let [x, y] = layout.point([vertex.pos[0], vertex.pos[1]], true);
                vertex.pos[0] = x;
                vertex.pos[1] = y;
            }
        }
    }

    pub(super) fn apply_commands(
        &mut self,
        renderer: &mut Renderer,
        audio: &mut AudioSystem,
    ) -> Result<(), String> {
        for position in self.game.entities_mut().take_switch_clicks() {
            let _played = audio.play(
                "switch_click",
                PlayRequest {
                    position: Some(position),
                    gain: 0.8,
                    time_domain: TimeDomain::Real,
                    ..PlayRequest::default()
                },
            );
        }
        let result = self
            .game
            .entities_mut()
            .take_commands()
            .into_iter()
            .try_for_each(|command| self.apply_command(command, renderer, audio));
        self.speech.finish_commands();
        result
    }

    fn apply_command(
        &mut self,
        command: WorldCommand,
        renderer: &mut Renderer,
        audio: &mut AudioSystem,
    ) -> Result<(), String> {
        match command {
            WorldCommand::ActorMembership { id,active } => {
                renderer.cancel_ragdoll(&id,&mut self.physics.world);
                if !renderer.set_actor_membership(&id,active) {return Err(format!("No posed character for actor {id}"));}
            }
            WorldCommand::PlayerHealth { action } => {
                self.game.apply_health_action(&crate::engine::health::HealthTarget::Player, action)?;
            }
            WorldCommand::ShowMessage { title, lines } => {
                self.enqueue_message(title, &lines, false);
            }
            WorldCommand::ShowConversation { actors, title, line } => {
                if self.speech.modal.is_empty() {
                    self.speech.subtitles.begin_conversation(title, line, actors);
                    self.speech.subtitles.synchronize_conversation(&mut self.game);
                }
            }
            WorldCommand::EndRun { won, title, detail } => {
                self.game.entities_mut().cancel_cinematic();
                let outcome = if won { "Completed." } else { "Run ended." };
                self.enqueue_message(title, &[outcome.into(), detail], true);
            }
            WorldCommand::SetWeatherAlternate { alternate } => { let _changed = renderer.set_weather_alternate(alternate); }
            WorldCommand::SetWeatherStrength { strength, transition_seconds } => { let _changed = renderer.set_weather_strength(strength, transition_seconds); }
            WorldCommand::SetWeatherCycle { enabled } => { let _changed = renderer.set_weather_cycle(enabled); }
            WorldCommand::Blood { emission } => renderer.emit_blood(emission),
            WorldCommand::NpcPistolShot { source, target: _, origin, aim } => {
                let world_audio = &mut self.audio;
                crate::game::session::pistol::npc_shot(renderer, &mut self.physics.world, &source, origin, aim, |cue, position| {
                    let _played = world_audio.play_pistol(audio, cue, position);
                });
            }
            WorldCommand::ActivatePhysicsGroup { group } => { let _report = self.physics.world.activate_group(&group)?; }
            WorldCommand::ResetPhysicsGroup { group } => { let _report = self.physics.world.reset_group(&group)?; }
            WorldCommand::SetEffectEnabled { index, enabled } => {
                let _changed = renderer.set_effect_enabled(usize::try_from(index).map_err(|error| error.to_string())?, enabled);
            }
            WorldCommand::SetWaterEnabled { index, enabled } => self.game.set_water_enabled(usize::try_from(index).map_err(|error| error.to_string())?, enabled),
            WorldCommand::SpawnDynamic { entity, model, character_texture, position, yaw_degrees, scale } => {
                self.apply_dynamic_spawn(entity, &model, character_texture.as_deref(), position.to_array(), yaw_degrees, scale, renderer)?;
            }
            WorldCommand::DespawnDynamic { entity, instance_id } => {
                let _removed_ragdoll = self.physics.world.remove_ragdoll(&instance_id);
                let _removed_model = renderer.despawn_runtime_model(entity);
                let _removed_character = renderer.despawn_runtime_character(&instance_id);
            }
            WorldCommand::SetDynamicTransform { entity, position, yaw_degrees } => {
                let _changed = renderer.set_runtime_transform(entity, position.to_array(), yaw_degrees);
                if let Some(id) = self.game.entities().handle_for_dynamic_key(entity).and_then(|handle| self.game.entities().instance_id_of(handle)) {
                    let _character_changed = renderer.set_runtime_character_transform(id, position.to_array(), yaw_degrees);
                }
            }
            WorldCommand::SetDynamicEmission { entity, scale } => { let _changed = renderer.set_runtime_emission(entity, scale); }
            WorldCommand::PlaySound { entity, sound, gain, looped, time_domain } => {
                let mix = self.game.entities().audio_source_mix(entity, looped);
                // Match player ownership: legacy HVAC actions retain their
                // entity identity; only placed duct stock supplies the hum.
                if sound == crate::game::session::audio::HVAC_CUE {
                    return Ok(());
                }
                let _played = self.audio.play_authored(audio, &sound, PlayRequest { direction: None,
                    source: Some(SourceId(entity)), position: self.game.entities().audio_source_position(entity), spatial: mix.spatial,
                    attenuation: mix.attenuation, gain, looping: Some(looped), time_domain,
                    bus: mix.bus,
                    perception: crate::engine::audio::PerceptionOwner::Playback,
                    cursor_seconds: 0.0, replacement_fade: 0.0,
                });
            }
            WorldCommand::StopSound { entity } => self.audio.stop_authored(audio, SourceId(entity)),
            WorldCommand::ChangeLevel(transition) => return Err(format!("Quick test reached transition to '{}'. Cross-level travel requires a final project package.", transition.level())),
            WorldCommand::SaveCheckpoint { name } => return Err(format!("Quick test requested checkpoint '{name}'. Persistent checkpoints require final package testing.")),
            WorldCommand::ResumeCheckpoint => return Err("Resuming saved checkpoints requires final package testing.".into()),
            WorldCommand::PlayerForm { model: _, scale: _ } => return Err("Player forms require final package testing.".into()),
            WorldCommand::Ragdoll { target: _, enabled: _, velocity: _ }
            | WorldCommand::RetireRagdoll { target: _ } => return Err("Ragdoll ownership requires final package testing.".into()),
            WorldCommand::MannequinPins { group: _, enabled: _, target: _ } => return Err("Mannequin pin games require final package testing.".into()),
            WorldCommand::AiPickup { token, item } => self.physics.carry.request_pickup(&self.game, renderer, token, item)?,
            WorldCommand::AiPutdown { token, contact } => self.physics.carry.request_putdown(&self.game, renderer, token, contact.into())?,
            WorldCommand::AiUse { token, point }
                if point.kind == crate::engine::ai::authoring::UseKind::Chair
                    || (point.kind == crate::engine::ai::authoring::UseKind::Shelf
                        && self.game.entities().ai().reserved_item(token).is_some()) =>
            {
                self.physics.carry.request_use_contact(token, point);
            }
            WorldCommand::AiUse { token: _, point: _ }
            | WorldCommand::HandoffItem { target: _ }
            | WorldCommand::ReleaseItem { target: _ }
            | WorldCommand::RetireHidden { target: _ } => return Err("Actor carry/use assemblies require final package testing. Player pickup/drop physics are available in quick testing.".into()),
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The spawn command supplies a complete render transform and appearance."
    )]
    fn apply_dynamic_spawn(
        &mut self,
        entity: u64,
        model: &str,
        texture: Option<&str>,
        position: [f32; 3],
        yaw: f32,
        scale: f32,
        renderer: &mut Renderer,
    ) -> Result<(), String> {
        let reward_robot = self.game.prepare_horde_robot_render(entity);
        if (reward_robot || self.game.entities().is_horde_spawn(entity))
            && !crate::game::zombie_horde::admits_horde_character(
                renderer,
                usize::from(reward_robot),
            )
        {
            let entities = self.game.entities_mut();
            if !entities.finish_horde_robot_spawn(entity, false) {
                let _deferred =
                    entities.reject_horde_spawn(entity, SpawnRejection::CharacterBudget);
            }
            return Ok(());
        }
        let spawned = self.spawn_dynamic(entity, model, texture, position, yaw, scale, renderer);
        if reward_robot {
            let _settled = self
                .game
                .entities_mut()
                .finish_horde_robot_spawn(entity, spawned.is_ok());
        } else if let Err(error) = spawned
            && !self
                .game
                .entities_mut()
                .reject_horde_spawn(entity, SpawnRejection::RenderAdmission)
        {
            return Err(error);
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The typed spawn command supplies its complete bounded transform and appearance to the shared renderer."
    )]
    fn spawn_dynamic(
        &self,
        key: u64,
        model: &str,
        texture: Option<&str>,
        position: [f32; 3],
        yaw: f32,
        scale: f32,
        renderer: &mut Renderer,
    ) -> Result<(), String> {
        let instance = self
            .game
            .entities()
            .handle_for_dynamic_key(key)
            .and_then(|handle| self.game.entities().instance_id_of(handle));
        if let Some(id) = instance
            && renderer
                .spawn_runtime_character(id, model, position, yaw, scale)
                .is_ok()
        {
            if let Err(error) = renderer.set_runtime_character_texture(id, texture) {
                let _removed = renderer.despawn_runtime_character(id);
                return Err(error);
            }
            return Ok(());
        }
        if !self.game.entities().is_horde_spawn(key)
            && !self.game.entities().is_horde_reward_robot(key)
            && renderer.spawn_runtime_model(key, model, position, yaw, scale)
        {
            Ok(())
        } else {
            Err(format!(
                "Cannot render spawned model '{model}' in the test resource budget"
            ))
        }
    }
}
