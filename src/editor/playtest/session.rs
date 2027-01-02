//! Disposable first-person mode: production simulation owners, no document or profile writes.
mod commands;
mod npc_carry;
mod physics;
mod speech;
mod tools;

pub(in crate::editor) use physics::PreparedPhysics;

use glam::Vec3;
use sdl3::event::Event;
use sdl3::keyboard::Keycode;
use sdl3::mouse::MouseButton;

use crate::engine::audio::{AudioSettings, AudioSystem, Listener};
use crate::engine::render::{RenderCamera, Renderer};
use crate::game::input::{Control, InputHandler, pressed_control};
use crate::game::presentation::EffectivePresentation;
use crate::game::session::spawn::Pose;
use crate::game::settings::Settings;
use crate::game::{AppState, Game};

pub(in crate::editor) const LOGIC_ROWS: usize = 13;

const LIMITATIONS: &str = "Quick test. Cross-level travel, saved checkpoints, player forms, NPC ragdolls, mannequin pin games, actor carry/use assemblies require a final package test.";

pub(in crate::editor) struct MessageView<'a> {
    pub title: &'a str,
    pub rows: &'a [String],
    pub page: usize,
    pub completed: bool,
}
pub(in crate::editor) struct Session {
    game: Game,
    player_model: crate::game::player_model::PlayerModel,
    physics: PreparedPhysics,
    input: InputHandler,
    settings: Settings,
    presentation: EffectivePresentation,
    presentation_time: f32,
    warning: String,
    status: String,
    speech: speech::Speech,
    tool_actions: std::collections::VecDeque<crate::game::session::pistol::ToolInput>,
    pistol: crate::game::session::pistol::Scene,
    pistol_reset: u64,
    attack_down: bool,
    flashlight: bool,
    interactions: u64,
    world_reset: u64,
    spawn_pitch: f32,
    logic_page: Option<usize>,
    seen_diagnostics: usize,
    audio_stats: crate::engine::audio::AudioStats,
    audio: crate::game::session::audio::WorldAudio,
    cinematic_token: Option<crate::engine::entities::cinematics::CinematicToken>,
    effective_camera: Option<(RenderCamera, bool)>,
}

impl Session {
    pub fn encounter_prompt(&self) -> Option<String> {
        self.game
            .death_retry_prompt(&self.settings.bindings.interact)
            .or_else(|| {
                self.game
                    .entities()
                    .encounter_subtitle()
                    .map(str::to_string)
            })
    }

    pub(in crate::editor) fn horde_status(&self) -> Option<String> {
        self.game.horde_status_label()
    }

    pub(in crate::editor) fn horde_purchase_message(&self) -> Option<&'static str> {
        self.game.horde_purchase_message()
    }

    pub(in crate::editor) const fn player_health(
        &self,
    ) -> (
        crate::engine::health::HealthState,
        crate::engine::health::HealthSettings,
    ) {
        (*self.game.player_health(), *self.game.health_settings())
    }

    pub(in crate::editor) fn flashlight_status(&self) -> Option<&'static str> {
        crate::game::ui::flashlight_status(self.game.health_settings(), self.flashlight)
    }

    pub(in crate::editor) fn pistol_ammo(
        &self,
    ) -> Option<crate::engine::rules::pistol::AmmoReadout> {
        self.game.pistol_hud_ammo()
    }

    pub fn new(
        mut prepared: crate::editor::playtest::prepare::PreparedTest,
        level: &crate::engine::level::LevelDef,
        pose: Option<Pose>,
        renderer: &mut Renderer,
        audio: &mut AudioSystem,
    ) -> Result<Self, String> {
        let spawn = crate::game::spawn_position(level);
        let yaw = level.spawn.yaw_degrees.to_radians();
        let mut game = Game::new(spawn, yaw, prepared.world);
        // Game recovery may choose a safe fallback for the player application.
        // Authoring must instead report the exact authored or temporary pose.
        game.apply_play_pose(pose.unwrap_or(Pose::new(spawn, yaw, 0.0)?))?;
        if !prepared
            .physics
            .world
            .player_pose_clear(physics::player_context(&game))
        {
            return Err("Test spawn overlaps a movable physics item. Choose a clear floor.".into());
        }
        if game.entities().script_failed() {
            return Err(format!(
                "Test script initialization: {}",
                game.entities().script_diagnostics().join(" | "),
            ));
        }
        prepared.physics.install(level, renderer)?;
        game.barricades = std::mem::take(&mut prepared.physics.barricades);
        audio.clear_world();
        audio.install_scene(prepared.acoustics)?;
        game.set_app_state(AppState::Playing);
        game.reset_timing();
        // Read appearance and controls without repairing the player's profile.
        let profile = Settings::load_or_default_from_path(Settings::default_path()?);
        let spawn_pitch = game.player_pitch;
        let settings = Settings {
            player_colour: profile.player_colour,
            music_volume: profile.music_volume,
            bindings: profile.bindings,
            quality: profile.quality,
            visual_style: profile.visual_style,
            texture_filtering: profile.texture_filtering,
            ..Settings::default()
        };
        let presentation = crate::game::presentation::resolve(&settings, level.presentation);
        let mut session = Self {
            game,
            player_model: crate::game::player_model::PlayerModel::default(),
            physics: prepared.physics,
            input: InputHandler::new(),
            settings,
            presentation,
            presentation_time: 0.0,
            warning: prepared.warning,
            status: String::new(),
            speech: speech::Speech::default(),
            tool_actions: std::collections::VecDeque::new(),
            pistol: crate::game::session::pistol::Scene::default(),
            pistol_reset: 0,
            attack_down: false,
            flashlight: false,
            interactions: 0,
            world_reset: 0,
            spawn_pitch,
            logic_page: (!level.logic_nodes.is_empty()).then_some(0),
            seen_diagnostics: 0,
            audio_stats: audio.stats(),
            audio: prepared.audio,
            cinematic_token: None,
            effective_camera: None,
        };
        session.pistol.install(level, renderer);
        let _ammo = session.game.pistol_ammo();
        session.audio.light_toggles(&session.game.light_states());
        session.physics.update_triggers(&mut session.game, true);
        session.apply_commands(renderer, audio)?;
        session.update_script_status()?;
        renderer.set_visual_style(session.presentation.visual_style.shader_value(), 0.0);
        renderer.set_texture_filtering(session.presentation.texture_filtering);
        Ok(session)
    }

    pub fn retire_player_model(&mut self, renderer: &mut Renderer) {
        self.player_model.reset(renderer, &mut self.physics.world);
        crate::game::companion_tool::clear(renderer);
    }

    /// Stage speech over a real encounter death for the native input witness.
    pub(in crate::editor) fn verification_respawn_speech(
        &mut self,
        modal: bool,
    ) -> Result<(), String> {
        if !self.game.player_is_dead() || !self.game.entities().has_encounter() {
            return Err("Respawn speech verification needs a dead encounter player".into());
        }
        self.speech.subtitles.guidance_requested = modal.then_some(());
        self.enqueue_message(
            "Respawn input witness".into(),
            &["Return closes this overlay.".into()],
            false,
        );
        self.speech.finish_commands();
        Ok(())
    }

    pub(in crate::editor) fn logic_page(&self) -> Option<(usize, Vec<String>)> {
        Some((self.logic_page?, self.game.entities().logic_readout()))
    }

    fn logic_key(&mut self, key: Option<Keycode>) -> bool {
        match key {
            Some(Keycode::F2) => self.logic_page = self.logic_page.is_none().then_some(0),
            Some(Keycode::PageUp) if self.logic_page.is_some() => {
                self.logic_page = self.logic_page.map(|p| p.saturating_sub(1));
            }
            Some(Keycode::PageDown) if self.logic_page.is_some() => {
                let last =
                    self.game.entities().logic_readout().len().saturating_sub(1) / LOGIC_ROWS;
                self.logic_page = self.logic_page.map(|p| p.saturating_add(1).min(last));
            }
            _ => return false,
        }
        true
    }

    pub fn event(&mut self, event: &Event, audio: &mut AudioSystem) {
        if self.observe_tool_event(event, audio) {
            return;
        }
        self.reconcile_cinematic_input();
        if self.message_event(event) {
            return;
        }

        let cinematic = self.cinematic_controls_blocked();
        if crate::game::input::pressed_key(event)
            .is_some_and(|key| self.speech.navigate(key, cinematic))
        {
            return;
        }
        if self.game.can_retry_after_death()
            && pressed_control(event, &self.settings.bindings) == Some(Control::Interact)
        {
            if let Err(error) = self.game.retry_after_death() {
                self.warning = error;
            }
            self.input.clear_gameplay_inputs();
            return;
        }
        if self.gameplay_controls_blocked() {
            self.input.clear_gameplay_inputs();
            self.tool_actions.clear();
            return;
        }

        if self.logic_key(crate::game::input::pressed_key(event)) {
            return;
        }
        if crate::game::input::pressed_key(event) == Some(Keycode::F1) {
            self.speech.subtitles.guidance_requested = Some(());
            return;
        }
        self.input
            .handle_gameplay_event(event, &self.settings.bindings);
        if matches!(
            event,
            Event::MouseButtonDown {
                mouse_btn: MouseButton::Left,
                timestamp: _,
                window_id: _,
                which: _,
                clicks: _,
                x: _,
                y: _,
            }
        ) {
            if !self.attack_down {
                self.tool_actions
                    .push_back(crate::game::session::pistol::ToolInput::Click {
                        held: self.physics.world.held(),
                    });
            }
            self.attack_down = true;
        }
    }

    fn handle_flashlight(&mut self, audio: &mut AudioSystem) {
        if !self.gameplay_controls_blocked() && self.input.state().was_pressed(Control::Flashlight)
        {
            self.flashlight = !self.flashlight;
            crate::game::session::audio::Handling::Flashlight.play(audio, None);
        }
    }

    fn advance_presentation_time(&mut self, seconds: f32, renderer: &mut Renderer) {
        self.presentation_time += seconds;
        renderer.set_visual_style(
            self.presentation.visual_style.shader_value(),
            self.presentation_time,
        );
    }

    pub fn update(
        &mut self,
        seconds: f32,
        renderer: &mut Renderer,
        audio: &mut AudioSystem,
    ) -> Result<(), String> {
        self.advance_presentation_time(seconds, renderer);
        self.reconcile_horde_retry(renderer, audio)?;
        let subtitles = &mut self.speech.subtitles;
        subtitles.synchronize_conversation(&mut self.game);
        self.game.entities_mut().begin_script_frame();
        self.reconcile_cinematic_input();
        if self.speech.subtitles.guidance_requested.is_some() {
            self.game.request_hint();
            self.apply_commands(renderer, audio)?;
        }
        if self.pause_for_message(audio) {
            return Ok(());
        }
        self.game.update_timing();
        self.game.set_benchmark_simulation_delta(seconds);
        self.game.sync_horde_character_slot(renderer, 0);
        self.handle_flashlight(audio);
        self.game
            .entities_mut()
            .sync_item_obstacles(&self.physics.world);
        self.game.update_player_movement_with_items(
            self.input.state_mut(),
            &self.settings,
            &mut self.physics.world,
        );
        if self.game.world_reset_count() != self.world_reset {
            return Err(
                "The world requested a complete reset. Return to editing and restart this test."
                    .into(),
            );
        }
        self.physics.world.sync_context(
            physics::player_context(&self.game),
            self.game.door_colliders(),
        );
        if self.game.take_interact_press() && !self.gameplay_controls_blocked() {
            self.interact(audio)?;
        }
        self.apply_commands(renderer, audio)?;
        self.reconcile_cinematic_input();
        self.update_script_status()?;
        if self.pause_for_message(audio) {
            return Ok(());
        }
        self.dispatch_mouse_actions(renderer, audio);
        self.audio.update_elevator_ride(&self.game, true, audio);
        for (position, cue) in self.game.entities_mut().take_elevator_sounds() {
            let _played = audio.play(
                cue,
                crate::engine::audio::PlayRequest {
                    position: Some(position),
                    spatial: Some(true),
                    attenuation: Some([1.5, 12.0]),
                    gain: 0.7,
                    ..crate::engine::audio::PlayRequest::default()
                },
            );
        }
        renderer.sync_doors(self.game.doors());
        renderer.sync_elevators(self.game.entities().elevators());
        renderer.sync_electrical_panels(self.game.entities().electrical_panels());
        let toggles = self.game.take_light_toggles();
        renderer.apply_light_toggles(&toggles);
        self.audio.light_toggles(&toggles);
        self.advance_tool_strike(renderer, audio);
        self.sync_player_model(seconds, renderer)?;
        self.physics
            .step(&mut self.game, seconds, renderer, audio, &mut self.audio);
        self.apply_commands(renderer, audio)?;
        self.reconcile_cinematic_input();
        self.update_script_status()?;
        if self.pause_for_message(audio) {
            return Ok(());
        }
        self.speech.tick(seconds);
        self.advance_presentation(seconds, renderer);
        self.publish_camera();
        self.player_model.publish_tool(renderer)?;
        self.update_world_audio(seconds, audio);
        self.update_script_status()?;
        if !self.game.is_running() {
            return Err("The test runtime stopped; all temporary state was discarded.".into());
        }
        Ok(())
    }

    fn update_world_audio(&mut self, seconds: f32, audio: &mut AudioSystem) {
        if let Some(step) = self
            .audio
            .footstep(&mut self.game, &self.physics.world, audio)
        {
            let _played = audio.play(step.cue, step.request());
        }
        self.audio.update_doors(
            self.game.entities(),
            self.game.delta_seconds(),
            audio,
            |_, _, _| {},
        );
        let (listener_position, _) = self.listener_pose();
        self.audio
            .update_environment(&self.game, listener_position, seconds, audio);
        self.audio
            .update_christmas(&self.game, &self.physics.world, audio);
        self.update_audio(audio, false);
    }

    fn reconcile_horde_retry(
        &mut self,
        renderer: &mut Renderer,
        audio: &mut AudioSystem,
    ) -> Result<(), String> {
        if self.game.world_reset_count() == self.world_reset || !self.game.entities().has_horde() {
            return Ok(());
        }
        self.retire_player_model(renderer);
        self.physics.carry.reset(&mut self.physics.world)?;
        self.pistol.reset(renderer, &mut self.physics.world);
        self.game.player_pitch = self.spawn_pitch;
        self.game
            .reset_horde_physics(&mut self.physics.world, renderer)?;
        self.world_reset = self.game.world_reset_count();
        self.pistol_reset = self.game.reset_count();
        self.physics.update_triggers(&mut self.game, true);
        self.input.clear_gameplay_inputs();
        self.tool_actions.clear();
        self.attack_down = false;
        self.flashlight = false;
        self.effective_camera = None;
        self.speech.clear();
        self.audio.restart_playback(audio, &self.game);
        self.status = "Horde restarted".into();
        Ok(())
    }

    fn sync_player_model(&mut self, seconds: f32, renderer: &mut Renderer) -> Result<(), String> {
        self.player_model.sync(
            &self.game,
            self.settings.player_colour,
            seconds,
            renderer,
            &mut self.physics.world,
        )
    }

    fn enqueue_message(&mut self, title: String, lines: &[String], completed: bool) {
        if self.speech.show(title, lines, completed) {
            self.input.clear_gameplay_inputs();
            self.tool_actions.clear();
            self.game.reset_timing();
        }
    }

    pub fn close_cinematic(&mut self) -> bool {
        if !self.cinematic_controls_blocked() {
            return false;
        }
        self.game.entities_mut().cancel_cinematic();
        self.effective_camera = None;
        self.speech.clear();
        self.reconcile_cinematic_input();
        self.publish_camera();
        true
    }

    pub fn subtitles(&self) -> Option<(&str, &[String])> {
        if self.speech.modal.is_empty() {
            self.speech.subtitles.current()
        } else {
            None
        }
    }

    fn message_event(&mut self, event: &Event) -> bool {
        let Some(message) = self.speech.modal.front_mut() else {
            return false;
        };
        let mut dismiss = false;
        if let Some(key) = crate::game::input::pressed_key(event) {
            match crate::game::ui::guidance_navigation(key, message.page, message.rows.len()) {
                crate::game::ui::GuidanceNavigation::Page(page) => message.page = page,
                crate::game::ui::GuidanceNavigation::Dismiss => {
                    // Escape belongs to the editor's Stop contract, including
                    // when this adapter is called by verification tooling.
                    dismiss = !message.completed && key == Keycode::Return;
                }
                crate::game::ui::GuidanceNavigation::Ignored => {}
            }
        }
        if dismiss {
            self.speech.dismiss_hint();
        }
        self.input.clear_gameplay_inputs();
        self.tool_actions.clear();
        self.game.reset_timing();
        true
    }

    fn pause_for_message(&mut self, audio: &mut AudioSystem) -> bool {
        if self.speech.modal.is_empty() {
            return false;
        }
        self.input.clear_gameplay_inputs();
        self.tool_actions.clear();
        self.game.reset_timing();
        self.audio.reset_movement();
        self.update_audio(audio, true);
        true
    }

    pub fn message_view(&self) -> Option<MessageView<'_>> {
        self.speech.modal.front().map(|message| MessageView {
            title: &message.title,
            rows: &message.rows,
            page: message.page,
            completed: message.completed,
        })
    }
    fn update_script_status(&mut self) -> Result<(), String> {
        let entities = self.game.entities();
        if entities.script_failed() {
            return Err(format!(
                "Test script: {}",
                entities.script_diagnostics().join(" | ")
            ));
        }
        let diagnostics = entities.script_diagnostics();
        if diagnostics.len() != self.seen_diagnostics {
            if let Some(notice) = diagnostics.last() {
                self.status.clone_from(notice);
            }
            self.seen_diagnostics = diagnostics.len();
        }
        Ok(())
    }

    fn advance_presentation(&mut self, seconds: f32, renderer: &mut Renderer) {
        let delta = self.game.scale_world_delta(seconds);
        let held = self.physics.world.held_grip();
        let tool = self.game.equipped_tool();
        let action =
            crate::game::player_model::HandAction::sample(&mut self.game, held, tool, seconds);
        let local = !self.game.cinematic_owns_controls();
        let hands = action.presentation(
            tool,
            self.game.view_position(),
            self.game.view_direction(),
            &self.game,
            local,
        );
        let allowed = local && !self.gameplay_controls_blocked() && !action.hides_tool();
        let view = self.game.tool_view_pose(
            self.camera(),
            self.settings.player_colour,
            allowed,
            renderer.drawable_size(),
        );
        self.player_model.pose_hands(renderer, hands, view);
        renderer.sync_ragdolls(&self.physics.world);
        let characters = renderer.advance_characters(delta, self.game.entity_frames());
        self.player_model.refresh(
            &self.game,
            renderer,
            self.settings.fov_degrees,
            !self.game.player_is_dead() && self.game.cinematic_owns_controls(),
        );
        if let Err(error) = crate::game::companion_tool::sync(self.game.entities(), renderer) {
            self.warning = error;
        }
        self.pistol.sync_npcs(self.game.entities(), renderer, None);
        self.physics
            .carry
            .update(&mut self.game, &mut self.physics.world, renderer, delta);
        renderer.update_water_player(self.game.player_position, self.game.feet_y());
        let _updated = renderer.update_dynamic(delta);
        renderer.sync_characters();
        for id in &characters.finished {
            self.game.entities_mut().notify_animation_complete(id, "");
        }
        // The native player shares this same attachment/visibility policy.
        let world_delta = self.game.world_delta_seconds();
        let eye = self.game.player_position;
        crate::game::session::flashlight::update(
            renderer,
            self.flashlight,
            eye,
            self.game.player_yaw,
            self.game.player_pitch,
            |sample| {
                self.game
                    .entities_mut()
                    .update_light_observations(world_delta, eye, sample);
            },
        );
    }

    fn update_audio(&mut self, audio: &mut AudioSystem, paused: bool) {
        let (position, forward) = self.listener_pose();
        audio.update(
            Listener {
                position,
                forward,
                up: self.camera().up,
            },
            paused,
            self.physics.world.simulation_state().time_scale,
            AudioSettings {
                music_volume: self.settings.music_volume,
                ..AudioSettings::default()
            },
        );
        audio.update_source_positions(|source| {
            self.audio
                .source_position(source, position)
                .or_else(|| self.game.entities().audio_source_position(source.0))
        });
        audio.update_acoustic_doors(self.game.doors());
        audio.update_acoustic_elevators(self.game.world().elevators());
        audio.drain_events(|event| self.game.entities_mut().observe_audio_start(event));
        self.audio_stats = audio.stats();
    }

    pub fn camera(&self) -> RenderCamera {
        self.effective_camera.map_or_else(
            || {
                self.player_model.camera().unwrap_or_else(|| {
                    RenderCamera::new(
                        self.game.player_position,
                        self.game.player_yaw,
                        self.game.player_pitch,
                        self.settings.fov_degrees,
                    )
                })
            },
            |(camera, _)| camera,
        )
    }

    pub fn gameplay_controls_blocked(&self) -> bool {
        (self.game.health_settings().enabled && self.game.player_health().is_dead())
            || self.cinematic_controls_blocked()
    }

    pub fn cinematic_controls_blocked(&self) -> bool {
        self.game.cinematic_owns_controls()
            || self
                .effective_camera
                .is_some_and(|(_, cinematic)| cinematic)
    }

    fn reconcile_cinematic_input(&mut self) {
        let token = self.game.entities().cinematic_token();
        if self.cinematic_token != token {
            self.cinematic_token = token;
            self.input.clear_gameplay_inputs();
            self.tool_actions.clear();
            self.audio.reset_movement();
            let _changed = self.game.reconcile_cinematic_control();
        }
    }

    fn publish_camera(&mut self) {
        self.effective_camera = None;
        if self.game.player_is_dead() {
            self.game.entities_mut().cancel_cinematic();
        }
        self.game.entities_mut().refresh_cinematic_view();
        let presentation = self.game.entities().cinematic_view();
        let camera = presentation.map_or_else(
            || self.camera(),
            |view| {
                RenderCamera::new(
                    view.position,
                    view.yaw,
                    view.pitch,
                    self.settings.fov_degrees,
                )
            },
        );
        self.effective_camera = Some((camera, presentation.is_some()));
    }

    fn listener_pose(&self) -> (Vec3, Vec3) {
        match self.effective_camera {
            Some((camera, cinematic)) if cinematic || self.game.player_is_dead() => (
                camera.position,
                Vec3::new(
                    camera.yaw.sin() * camera.pitch.cos(),
                    camera.pitch.sin(),
                    -camera.yaw.cos() * camera.pitch.cos(),
                ),
            ),
            Some((_, _)) | None => (self.game.player_position, self.game.view_direction()),
        }
    }

    pub fn warning(&self) -> &str {
        &self.warning
    }

    pub fn status(&self) -> &str {
        &self.status
    }

    /// Same live AI report consumed by the player diagnostics, kept in memory.
    pub fn trace(&self) -> String {
        let aimed = self
            .game
            .interaction_target()
            .and_then(|index| self.game.interactables().get(index))
            .map_or("-", |item| item.id.as_str());
        format!(
            "frame={} sim_time={:.2} stimuli={} sequences={} aimed={}\n{}",
            self.game.frame_count(),
            self.game.entities().sim_time(),
            self.game.entities().stimuli().len(),
            self.game.entities().active_sequences(),
            aimed,
            self.game.entities().ai().debug_report(),
        )
    }
    pub fn snapshot(&self) -> serde_json::Value {
        let stimuli: Vec<_> = self.game.entities().stimuli().iter().map(|noise| serde_json::json!({
            "position":noise.position.to_array(),"radius":noise.audible_radius(0.0),
            "category":noise.category,"source":noise.source.map(|handle|[handle.index(),handle.generation()]),
            "age":noise.age,"stance":noise.player_movement,"serial":noise.movement_serial,
        })).collect();
        let agents: Vec<_> = self.game.entities().ai().agents().iter().map(|agent| serde_json::json!({
            "id":agent.instance_id,"position":agent.position.to_array(),"clock":agent.clock,
            "perception_phase_time":agent.last_perception_at,
            "typed_sense_sample_time":agent.next_task_sense - crate::engine::ai::PERCEPTION_INTERVAL_S,
            "contact":agent.contact.as_ref().map(|contact|serde_json::json!({"position":contact.position.to_array(),"heard_only":contact.heard_only,"age":contact.age,"role":contact.role})),
            "tasks":agent.controller.runs.iter().map(|run|serde_json::json!({"key":run.request.key,"serial":run.token.serial})).collect::<Vec<_>>(),
        })).collect();
        let hearing = serde_json::json!({"time":self.game.entities().sim_time(),"stimuli":stimuli,"agents":agents});
        let mut snapshot = serde_json::json!({
            "logic": self.game.entities().logic_readout(),
            "hearing": hearing,
            "player_model": self.player_model.snapshot(),
            "tools": self.game.tool_snapshot(),
            "eye": self.game.player_position.to_array(),
            "cinematic_control_active": self.game.cinematic_owns_controls(),
            "effective_camera": {"position": self.camera().position.to_array(),
                "yaw": self.camera().yaw,"pitch":self.camera().pitch,"up":self.camera().up},
            "listener_position": self.listener_pose().0.to_array(),
            "yaw": self.game.player_yaw,
            "pitch": self.game.player_pitch,
            "feet_y": self.game.feet_y(),
            "doors": self.game.doors().checkpoint(),
            "escalators": self.game.entities().escalators().iter()
                .map(crate::engine::escalator::Escalator::diagnostics).collect::<Vec<_>>(),
            "physics": self.physics.world.stats(),
            "zombie_horde": self.game.entities().horde_snapshot(),
            "world_resets": self.game.world_reset_count(),
            "bodies": self.physics.world.snapshots(),
            "held_item": self.physics.world.held(),
            "held_controls": crate::game::input::ALL_CONTROLS.iter().filter(|control| self.input.state().is_held(**control)).count(),
            "interaction_count": self.interactions,
            "interaction_target": self.target_snapshot(),
            "scripts": self.game.entities().script_resources(),
            "script_diagnostics": self.game.entities().script_diagnostics(),
            "script_failed": self.game.entities().script_failed(),
            "navigation_ready": self.game.navigation().is_some(),
            "audio": self.audio_stats,
            "christmas_audio": self.audio.christmas_witness(),
            "bottle_audio": self.physics.bottle_audio,
            "warning": self.warning,
            "limitations": LIMITATIONS,
            "status": self.status(),
            "message": self.speech.modal.front().map(|message| serde_json::json!({
                "title": message.title, "rows": message.rows, "page": message.page,
                "page_count": message.rows.len().div_ceil(6).max(1),
                "completed": message.completed,
            })),
            "subtitles": self.speech.subtitles.snapshot(),
            "queued_messages": self.speech.modal.len().saturating_sub(1),
            "temporary": true,
        });
        if let Some(object) = snapshot.as_object_mut() {
            drop(object.insert(
                "feltlings".into(),
                self.game.entities().feltling_diagnostics(),
            ));
        }
        snapshot
    }

    pub fn stop(&mut self, audio: &mut AudioSystem) {
        self.game.entities_mut().cancel_cinematic();
        self.effective_camera = None;
        self.input.clear_gameplay_inputs();
        self.tool_actions.clear();
        self.speech.clear();
        audio.clear_world();
        self.audio = crate::game::session::audio::WorldAudio::default();
        self.audio_stats = audio.stats();
        self.game.stop();
    }
}
