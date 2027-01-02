//! Player interaction dispatch and application of queued world commands.

use super::{
    FrameLoop, LevelTransition, LoadIntent, SpawnRejection, Vec3, game, item_runtime, loading,
    logging,
};

impl FrameLoop<'_> {
    /// Runs the current interaction and reports what it did.
    ///
    /// The dispatcher itself is engine state ([`Game`](crate::game::Game)); this only narrates
    /// the outcome to the developer log, and never reaches into the renderer.
    pub(super) fn dispatch_interaction(&mut self) {
        if self.gameplay_controls_blocked() {
            return;
        }
        self.observe_held_item();
        if self.dispatch_item_interaction() {
            return;
        }
        let Some(item_runtime::InteractionTarget::World { index, distance }) = self.items.target
        else {
            return;
        };
        if self.shared_switch(index) {
            return;
        }
        if self.game.is_horde_guest() && self.game.entities().horde_reward_at(index).is_some() {
            self.send_local_horde_action(game::multiplayer::horde::Action::Purchase);
            return;
        }
        if self.game.try_horde_purchase(index) {
            self.game.reward_gesture(index, distance);
            game::session::audio::Handling::reward_switch(&mut self.audio.system, self.game, index);
            self.multiplayer.publish_action();
            self.trace_world("horde_purchase");
            return;
        }
        if self.shared_guest_interaction(index) {
            return;
        }
        let guest_lift = (self.shared_role() == Some(game::multiplayer::Role::Guest))
            .then(|| self.game.interactables().get(index))
            .flatten()
            .and_then(|item| self.game.entities().linked_elevator_destination(&item.id))
            .map(str::to_owned);
        let Some(report) = self.game.dispatch_interaction_at(Some(index)) else {
            return;
        };
        if report.interaction_refused {
            self.subtitles
                .push("Interact".into(), &["Busy. Try again in a moment.".into()]);
            return;
        }
        game::session::audio::Handling::authored_switch(
            &mut self.audio.system,
            self.game,
            index,
            &report,
        );
        if report.actions_run > 0 {
            self.multiplayer.publish_action();
        }
        if let Some(lift) = guest_lift
            && report.actions_run > 0
        {
            self.game.begin_guest_lift_travel(lift);
        }
        if report.player_reset {
            crate::engine::logging::info(
                "[interact] reset_to_start: returned to the authored spawn",
            );
        } else if report.labels_toggled() > 0 {
            let verb = if report.labels_shown > 0 {
                "shown"
            } else {
                "hidden"
            };
            crate::engine::logging::info(format!("[interact] label {verb}"));
        } else if report.animations_started > 0 {
            crate::engine::logging::info("[interact] animation cue set");
        } else if report.spawned > 0 {
            crate::engine::logging::info("[interact] entity spawned");
        } else if report.unsupported > 0 {
            crate::engine::logging::warn(
                "[interact] action is not implemented; validation should have rejected it",
            );
        } else if report.missing_targets > 0 {
            crate::engine::logging::warn("[interact] action target names no placed instance");
        }
    }

    fn start_world_transition(&mut self, transition: &LevelTransition) -> bool {
        let level = transition.level();
        let source = self.exact_local_destination(level, false).map(|exact| {
            exact.or_else(|| {
                let loaded = self.current_level.as_ref()?;
                self.level_manager
                    .entries()
                    .iter()
                    .find(|entry| entry.path == loaded.entry.path && entry.id == level)
                    .cloned()
                    .map(loading::Source::entry)
            })
        });
        let Ok(Some(destination)) = source else {
            self.game.entities_mut().recover_elevators();
            let problem = source.err().unwrap_or_else(|| {
                format!("Transition destination '{level}' is unavailable in this package")
            });
            if matches!(transition, LevelTransition::Elevator(_)) {
                self.elevator_notice(&problem);
            } else {
                self.subtitles
                    .push("EXIT UNAVAILABLE".into(), std::slice::from_ref(&problem));
                logging::warn(problem);
            }
            return false;
        };
        match self.game.transition_elevator_arrival(transition) {
            Ok(arrival) => self.elevator_arrival = arrival,
            Err(problem) => {
                self.game.entities_mut().recover_elevators();
                self.elevator_notice(&problem);
                return false;
            }
        }
        self.checkpoints.resume = None;
        let accepted = self.try_request_load(destination, LoadIntent::Play);
        if accepted {
            if let LevelTransition::Linked(arrival) = transition {
                self.linked_arrival = Some(arrival.clone());
            }
            self.for_each_link(|app| app.begin_local_travel(level, false));
        }
        accepted
    }

    pub(super) fn show_authored_message(&mut self, title: String, lines: Vec<String>) {
        if self.subtitles.guidance_requested.is_none() && self.outcome.is_none() {
            self.subtitles.push(title, &lines);
            self.trace_world("subtitle_queued");
        } else if self.message.is_none() && self.outcome.is_none() {
            self.message_page = 0;
            self.message = Some((title, lines));
            self.input_handler.clear_gameplay_inputs();
            self.items.input.invalidate();
            self.items.target = None;
            self.game.reset_timing();
            self.trace_world("guidance_shown");
        }
    }

    /// Applies the entity runtime's render and audio commands.
    ///
    /// The world never names a GPU object: it emits typed commands keyed by a
    /// stable runtime key, and this is the one place they become renderer
    /// calls. A failed spawn is counted in the world and reported once per
    /// model here, never retried in a loop.
    #[expect(
        clippy::too_many_lines,
        reason = "one command dispatcher, one arm per command"
    )] // one command dispatcher, one arm per command
    pub(super) fn apply_world_commands(&mut self, mut transition_accepted: bool) -> bool {
        // Departed projects may still own dirty progress even in a script-free
        // visit. CampaignSave bounds retries and keeps repeated failures quiet.
        if let Some(problem) = self.campaign.flush() {
            self.checkpoint_notice(&problem);
        }
        let commands = self.game.entities_mut().take_commands();
        for command in commands {
            match command {
                crate::engine::entities::WorldCommand::PlayerHealth { action } => {
                    if let Err(problem) = self
                        .game
                        .apply_health_action(&crate::engine::health::HealthTarget::Player, action)
                    {
                        crate::engine::logging::warn(format!("Health action refused: {problem}"));
                    }
                }
                crate::engine::entities::WorldCommand::SaveCheckpoint { name } => {
                    self.checkpoints.request = Some(name);
                }
                crate::engine::entities::WorldCommand::ResumeCheckpoint => {
                    self.resume_current_checkpoint();
                }
                crate::engine::entities::WorldCommand::ShowMessage { title, lines } => {
                    self.show_authored_message(title, lines);
                }
                crate::engine::entities::WorldCommand::ShowConversation {
                    actors,
                    title,
                    line,
                } => {
                    if self.message.is_none() && self.outcome.is_none() {
                        self.subtitles.begin_conversation(title, line, actors);
                        self.subtitles.synchronize_conversation(self.game);
                    }
                }
                crate::engine::entities::WorldCommand::EndRun { won, title, detail } => {
                    if self.outcome.is_none() {
                        self.game.entities_mut().cancel_cinematic();
                        self.outcome = Some((won, title, detail));
                        self.subtitles.clear();
                        self.input_handler.clear_gameplay_inputs();
                        self.items.input.invalidate();
                        self.items.target = None;
                        self.game.reset_timing();
                        self.trace_world("run_finished");
                    }
                }
                crate::engine::entities::WorldCommand::ChangeLevel(transition) => {
                    if !transition_accepted && self.start_world_transition(&transition) {
                        transition_accepted = true;
                        break;
                    }
                }
                crate::engine::entities::WorldCommand::AiPutdown { token, contact } => {
                    self.release_ai_item(token, Vec3::from_array(contact));
                }
                crate::engine::entities::WorldCommand::AiUse { token, point } => {
                    self.request_ai_contact(token, point);
                }
                crate::engine::entities::WorldCommand::AiPickup { token, item } => {
                    self.pickup_ai_item(token, &item);
                }
                crate::engine::entities::WorldCommand::HandoffItem { target } => {
                    self.handoff_item(&target);
                }
                crate::engine::entities::WorldCommand::ReleaseItem { target } => {
                    self.release_carried_item(&target);
                }
                crate::engine::entities::WorldCommand::RetireHidden { target } => {
                    self.request_carry_retirement(&target);
                }
                crate::engine::entities::WorldCommand::Blood { emission } => {
                    self.renderer.set_blood_enabled(self.settings.blood);
                    self.renderer.emit_blood(emission);
                }
                crate::engine::entities::WorldCommand::NpcPistolShot {
                    source,
                    target,
                    origin,
                    aim,
                } => {
                    let audio = &mut self.audio;
                    crate::game::session::pistol::npc_shot(
                        self.renderer,
                        &mut self.items.world,
                        &source,
                        origin,
                        aim,
                        |cue, position| {
                            let _played = audio.play_pistol(cue, position);
                        },
                    );
                    if self.trace.will_record("npc_pistol_shot") {
                        self.trace.record("npc_pistol_shot", self.load_generation,
                            &serde_json::json!({"source":source,"target":target,"origin":origin,"aim":aim}).to_string());
                    }
                }
                crate::engine::entities::WorldCommand::PlayerForm { model, scale } => {
                    self.apply_player_form(model, scale);
                }
                crate::engine::entities::WorldCommand::ActorMembership { id, active } => {
                    self.renderer.cancel_ragdoll(&id, &mut self.items.world);
                    if !self.renderer.set_actor_membership(&id, active) {
                        crate::engine::logging::warn(format!("No posed character for actor {id}"));
                    }
                }
                crate::engine::entities::WorldCommand::RetireRagdoll { target } => {
                    self.renderer.cancel_ragdoll(&target, &mut self.items.world);
                    let _hidden = self.renderer.set_character_visible(&target, false);
                }
                crate::engine::entities::WorldCommand::Ragdoll {
                    target,
                    enabled,
                    velocity,
                } => {
                    if !enabled || self.game.entities().handle_of(&target).is_some() {
                        self.apply_ragdoll(&target, enabled, Vec3::from_array(velocity));
                    }
                }
                crate::engine::entities::WorldCommand::MannequinPins {
                    group,
                    enabled,
                    target,
                } => {
                    if let Err(error) = self.set_mannequin_pins(&group, enabled, &target) {
                        self.ui_state.developer_diagnostic(
                            format!("Miniature pins: {error}"),
                            self.settings.developer_console,
                        );
                    }
                }
                crate::engine::entities::WorldCommand::ActivatePhysicsGroup { group } => {
                    self.activate_item_group(&group);
                }
                crate::engine::entities::WorldCommand::ResetPhysicsGroup { group } => {
                    self.reset_item_group(&group);
                }
                crate::engine::entities::WorldCommand::SetWeatherAlternate { alternate } => {
                    let _weather_changed = self.renderer.set_weather_alternate(alternate);
                }
                crate::engine::entities::WorldCommand::SetWeatherStrength {
                    strength,
                    transition_seconds,
                } => {
                    let _weather_changed = self
                        .renderer
                        .set_weather_strength(strength, transition_seconds);
                }
                crate::engine::entities::WorldCommand::SetWeatherCycle { enabled } => {
                    let _weather_changed = self.renderer.set_weather_cycle(enabled);
                }
                crate::engine::entities::WorldCommand::SpawnDynamic {
                    entity,
                    model,
                    character_texture,
                    position,
                    yaw_degrees,
                    scale,
                } => {
                    // A model with a rig renders through the character path so
                    // it animates; anything else stays a dynamic object. Both
                    // lanes key off the same entity lifecycle.
                    let horde_spawn = self.game.entities().is_horde_spawn(entity);
                    let reward_robot = self.game.prepare_horde_robot_render(entity);
                    let horde_character = horde_spawn || reward_robot;
                    if horde_character
                        && !crate::game::zombie_horde::admits_horde_character(
                            self.renderer,
                            usize::from(reward_robot).saturating_add(self.reserved_horde_slots()),
                        )
                    {
                        let entities = self.game.entities_mut();
                        if !entities.finish_horde_robot_spawn(entity, false) {
                            let _deferred = entities
                                .reject_horde_spawn(entity, SpawnRejection::CharacterBudget);
                        }
                        continue;
                    }
                    let instance_id = self
                        .game
                        .entities()
                        .handle_for_dynamic_key(entity)
                        .and_then(|handle| self.game.entities().instance_id_of(handle))
                        .map(str::to_string);
                    let mut spawned_character = false;
                    if let Some(character_id) = instance_id.as_deref() {
                        match self.renderer.spawn_runtime_character(
                            character_id,
                            &model,
                            position.to_array(),
                            yaw_degrees,
                            scale,
                        ) {
                            Ok(()) => {
                                spawned_character = true;
                                if let Err(error) = self.renderer.set_runtime_character_texture(
                                    character_id,
                                    character_texture.as_deref(),
                                ) {
                                    if horde_character {
                                        spawned_character = false;
                                        let _removed =
                                            self.renderer.despawn_runtime_character(character_id);
                                    }
                                    crate::engine::logging::warn(format_args!(
                                        "[characters] {error}"
                                    ));
                                }
                            }
                            Err(reason) => {
                                crate::engine::logging::info(format_args!(
                                    "[characters] `{model}` spawns through the dynamic path: \
                                     {reason}"
                                ));
                            }
                        }
                    }
                    if reward_robot {
                        let _settled = self
                            .game
                            .entities_mut()
                            .finish_horde_robot_spawn(entity, spawned_character);
                        self.trace_world("horde_robot_admission");
                        continue;
                    }
                    let shadow_only = self
                        .game
                        .entities()
                        .handle_for_dynamic_key(entity)
                        .and_then(|handle| {
                            self.game.entities().components().renderables.get(handle)
                        })
                        .is_some_and(|renderable| renderable.shadow_only);
                    if !spawned_character
                        && (horde_spawn
                            || shadow_only
                            || !self.renderer.spawn_runtime_model(
                                entity,
                                &model,
                                position.to_array(),
                                yaw_degrees,
                                scale,
                            ))
                    {
                        let entities = self.game.entities_mut();
                        entities.note_spawn_failure();
                        if !entities.reject_horde_spawn(entity, SpawnRejection::RenderAdmission) {
                            crate::engine::logging::warn_once(
                                format!("runtime-spawn:{model}"),
                                format!(
                                    "[entities] runtime spawn of `{model}` failed; the entity exists \
                                     but draws nothing"
                                ),
                            );
                        }
                    }
                }
                crate::engine::entities::WorldCommand::DespawnDynamic {
                    entity,
                    instance_id,
                } => {
                    let _despawn_runtime_model_status = self.renderer.despawn_runtime_model(entity);
                    if !instance_id.is_empty() {
                        let _ragdoll_removed = self.items.world.remove_ragdoll(&instance_id);
                        let _despawn_runtime_character_status =
                            self.renderer.despawn_runtime_character(&instance_id);
                    }
                }
                crate::engine::entities::WorldCommand::SetDynamicTransform {
                    entity,
                    position,
                    yaw_degrees,
                } => {
                    let _runtime_transform_changed = self.renderer.set_runtime_transform(
                        entity,
                        position.to_array(),
                        yaw_degrees,
                    );
                    if let Some(instance_id) = self
                        .game
                        .entities()
                        .handle_for_dynamic_key(entity)
                        .and_then(|handle| self.game.entities().instance_id_of(handle))
                    {
                        let _runtime_character_transform_changed =
                            self.renderer.set_runtime_character_transform(
                                instance_id,
                                position.to_array(),
                                yaw_degrees,
                            );
                    }
                }
                crate::engine::entities::WorldCommand::SetDynamicEmission { entity, scale } => {
                    let _runtime_emission_changed =
                        self.renderer.set_runtime_emission(entity, scale);
                }
                crate::engine::entities::WorldCommand::PlaySound {
                    entity,
                    sound,
                    gain,
                    looped,
                    time_domain,
                } => {
                    self.play_authored_sound(entity, &sound, gain, looped, time_domain);
                }
                crate::engine::entities::WorldCommand::StopSound { entity } => {
                    self.audio
                        .stop_authored(crate::engine::audio::SourceId(entity));
                }
                crate::engine::entities::WorldCommand::SetEffectEnabled { index, enabled } => {
                    let effect_index = usize::try_from(index).unwrap_or(usize::MAX);
                    let _effect_enabled_changed =
                        self.renderer.set_effect_enabled(effect_index, enabled);
                }
                crate::engine::entities::WorldCommand::SetWaterEnabled { index, enabled } => {
                    let water_index = usize::try_from(index).unwrap_or(usize::MAX);
                    self.game.set_water_enabled(water_index, enabled);
                }
            }
        }
        self.subtitles.guidance_requested = None;
        transition_accepted
    }
}
