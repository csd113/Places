//! Camera, graphics preferences, scene overlays and frame presentation.

use super::{
    APP_VERSION, AppState, DrawableSize, FrameLoop, GraphicsTransition, Instant, LoadIntent,
    StartupPhase, Vec3, actions, game, item_runtime, level, loading, logging, perf, quality,
    render, ui, world_labels,
};

#[derive(Default)]
pub(super) struct PresentationState {
    pub(super) has_presented: bool,
    pub(super) pending_scene: Option<u64>,
    pub(super) pending_graphics: Option<u64>,
    pub(super) pending_input: Option<u64>,
}

impl PresentationState {
    pub(super) fn installed(&mut self, intent: LoadIntent, generation: u64, trace: bool) {
        // Graphics swaps resources within the same visit. Keep the pending first
        // scene and capture counter if this is the world's first presentation.
        if matches!(intent, LoadIntent::Graphics) {
            self.pending_graphics = Some(generation);
        } else {
            self.pending_scene = Some(generation);
            self.pending_graphics = None;
        }
        self.pending_input = trace.then_some(generation);
    }
}

impl FrameLoop<'_> {
    pub(super) fn crosshair_visible(&self) -> bool {
        self.game.app_state() == AppState::Playing
            && !self.gameplay_controls_blocked()
            && self.load_intent.is_none()
            && self.outcome.is_none()
            && self.message.is_none()
            && !self.console.is_open()
            && self.current_level.as_ref().is_some_and(|loaded| {
                self.console_runtime
                    .crosshair_enabled(loaded.level.crosshair)
            })
    }

    pub(super) fn publish_frame_camera(&mut self) {
        self.effective_camera = None;
        if self.game.player_is_dead() {
            self.game.entities_mut().cancel_cinematic();
        }
        self.game.entities_mut().refresh_cinematic_view();
        let cinematic = self.game.cinematic_owns_controls();
        self.effective_camera = Some((self.select_frame_camera(), cinematic));
    }

    pub(super) fn update_world_presentation(&mut self) {
        let player_visual_delta = self.visual_delta_seconds();
        let visual_delta = self.game.scale_world_delta(player_visual_delta);
        self.sync_local_avatar(player_visual_delta);
        self.sync_shared_world();
        let _representation_synced = self.console_runtime.representation.sync(
            self.renderer,
            Vec3::new(
                self.game.player_position.x,
                self.game.feet_y(),
                self.game.player_position.z,
            ),
            self.game.player_yaw,
            self.game.locomotion_snapshot(),
            player_visual_delta,
        );
        self.console_runtime
            .sync_visuals(self.renderer, &self.items.world);
        self.advance_weather();
        // Each actor owns its pose. Completed one-shot cues feed back to
        // entity sequences and animation_complete bindings.
        self.renderer.sync_ragdolls(&self.items.world);
        for (id, position, bounds) in self.items.world.ragdoll_roots() {
            self.game
                .entities_mut()
                .publish_ragdoll(id, position, bounds);
        }
        self.publish_local_horde();
        let remote_frames = if self.shared_role() == Some(game::multiplayer::Role::Guest)
            && !self.game.entities().has_horde()
        {
            self.current_level
                .as_ref()
                .zip(self.multiplayer.remote_scene.as_ref())
                .filter(|(loaded, remote)| {
                    remote.member == loaded.entry.id
                        && remote.epoch == self.multiplayer.world.local_epoch
                        && self
                            .multiplayer
                            .session
                            .as_ref()
                            .and_then(game::multiplayer::Session::peer_visit)
                            .is_some_and(|visit| visit.matches(&remote.member, remote.host_epoch))
                })
                .map(|(_, remote)| remote.frames.as_slice())
        } else {
            None
        };
        let remote_frames_active = remote_frames.is_some();
        let characters = if let Some(frames) = remote_frames {
            self.renderer.advance_characters(visual_delta, frames)
        } else if let Some(scene) = &self.multiplayer.horde_scene {
            let mut frames = self.game.entity_frames().to_vec();
            scene.append_frames(&mut frames);
            self.renderer.advance_characters(visual_delta, &frames)
        } else {
            self.renderer
                .advance_characters(visual_delta, self.game.entity_frames())
        };
        let external_player_view = self.bench.camera_position_override().is_some()
            || (!self.game.player_is_dead() && self.cinematic_controls_blocked());
        self.console_runtime.player_model.refresh(
            self.game,
            self.renderer,
            self.settings.fov_degrees,
            external_player_view,
        );
        self.sync_world_tools(remote_frames_active);
        self.update_carry_contacts(visual_delta);
        self.update_carry_attachments(visual_delta);
        // Publish every final pose once. Water, props and characters observe
        // the same visibility, including this frame's socket attachments.
        self.renderer
            .update_water_player(self.game.player_position, self.game.feet_y());
        let _update_stats = self.renderer.update_dynamic(visual_delta);
        self.renderer.sync_characters();
        if !remote_frames_active {
            for instance_id in &characters.finished {
                self.game
                    .entities_mut()
                    .notify_animation_complete(instance_id, "");
            }
        }
        self.finish_checkpoint();
    }

    /// Advances weather controls only while the loaded world is playing.
    pub(super) fn advance_weather(&mut self) {
        let delta = if self.simulation_active() {
            self.game.world_delta_seconds()
        } else {
            0.0
        };
        self.renderer.update_weather(delta);
        self.game
            .world_mut()
            .set_weather_state(self.renderer.weather_state());
    }

    /// Advances controlled visual time only while the diagnostic world is playing.
    pub(super) fn visual_delta_seconds(&self) -> f32 {
        if !self.simulation_active() {
            return 0.0;
        }
        self.bench
            .fixed_delta_seconds()
            .unwrap_or_else(|| self.game.delta_seconds())
    }

    pub(super) fn requested_graphics(&self) -> quality::GraphicsSpec {
        let mut spec = self.settings.graphics_spec();
        // Keep the current
        // world's lock until install_live_level commits the destination.
        spec.filtering = self.effective_presentation().texture_filtering;
        spec
    }

    /// The loaded map's authored locks; empty outside a map.
    pub(super) fn presentation_locks(&self) -> level::PresentationLocks {
        self.current_level
            .as_ref()
            .map_or_default(|loaded| loaded.level.presentation)
    }

    /// The presentation this player should see right now.
    ///
    /// Every renderer, diagnostic and settings-screen path resolves through
    /// this one helper, so a map lock cannot affect one surface and not another.
    pub(super) fn effective_presentation(&self) -> game::presentation::EffectivePresentation {
        game::presentation::resolve(self.settings, self.presentation_locks())
    }

    /// Applies exactly the loaded map's policy without changing saved settings.
    ///
    /// The destination lock is installed at the same boundary as the live world.
    pub(super) fn apply_map_presentation(&mut self, locks: level::PresentationLocks) {
        let effective = game::presentation::resolve(self.settings, locks);
        logging::info(format!(
            "[settings] map presentation: visual style {} ({}), texture filtering {} ({})",
            effective.visual_style.label(),
            if effective.visual_style_locked {
                "map"
            } else {
                "player"
            },
            effective.texture_filtering,
            if effective.texture_filtering_locked {
                "map"
            } else {
                "player"
            },
        ));
        self.ui_state.map_presentation = locks;
        self.renderer
            .set_visual_style(effective.visual_style.shader_value(), self.ready_seconds);
        self.renderer
            .set_texture_filtering(effective.texture_filtering);
    }

    /// Reconciles the requested graphics configuration against the renderer.
    ///
    /// Runs every frame: a graphics transition is a non-blocking background
    /// job, so the game loop is the one place that can guarantee the last
    /// selection eventually wins. The decision itself is
    /// [`quality::graphics_action`]; this only performs it on the live
    /// systems.
    pub(super) fn reconcile_graphics(&mut self) {
        let action = quality::graphics_action(
            self.requested_graphics(),
            self.renderer.graphics_applied(),
            self.renderer.staged_graphics(),
            self.failed_graphics,
            self.load_intent.is_some(),
        );
        match action {
            quality::GraphicsAction::Settled => self.failed_graphics = None,
            // An outstanding install of a superseded configuration would
            // overwrite the configuration the player asked for again.
            quality::GraphicsAction::CancelStale => {
                if matches!(self.load_intent, Some(LoadIntent::Graphics)) {
                    self.cancel_graphics_transition();
                }
            }
            quality::GraphicsAction::Schedule => {
                if self
                    .load_intent
                    .is_none_or(|intent| matches!(intent, LoadIntent::Graphics))
                {
                    self.schedule_graphics_transition();
                }
            }
            quality::GraphicsAction::AwaitCommit | quality::GraphicsAction::Held => {}
        }
    }

    /// Abandons an outstanding graphics transition, keeping the selection.
    ///
    /// Used when a newer selection makes the outstanding install stale. The
    /// settings are untouched (the player asked for them), the renderer is
    /// left holding the resident configuration, and the state-driven
    /// reconciliation picks the remaining transition up on a later frame.
    fn cancel_graphics_transition(&mut self) {
        self.loader.cancel();
        self.renderer.abort_graphics_request();
        self.pending_commit = None;
        self.load_intent = None;
        self.load_source = None;
        self.load_phase = None;
        self.game.set_app_state(self.load_return_state);
        self.ui_state.clear_status();
        self.trace
            .record("graphics_cancelled", self.load_generation, "");
    }

    /// Texture changes need the existing staged upload path. Lighting and
    /// reflections can change in place, keeping current world state.
    fn schedule_graphics_transition(&mut self) {
        // Any explicit schedule is a fresh attempt at the current request.
        self.failed_graphics = None;
        if self.renderer.graphics_requested() != self.requested_graphics() {
            self.request_renderer_graphics();
        }
        self.schedule_requested_graphics();
    }

    /// Publishes the selected configuration after a failed request may have
    /// restored the renderer's request to its previous resident configuration.
    pub(super) fn request_renderer_graphics(&mut self) {
        self.renderer
            .set_image_budgets(self.settings.textures(), self.settings.scene_scale());
        self.renderer
            .set_lighting_quality(self.settings.lighting_quality());
        self.renderer
            .set_reflection_quality(self.settings.reflection_quality());
        self.renderer
            .set_real_character_self_shadows(self.settings.real_character_self_shadows);
        self.renderer
            .set_bloom_enabled(self.settings.bloom_enabled());
        let _accepted = self.admit_settings_anti_aliasing();
        self.renderer
            .request_texture_filtering(self.requested_graphics().filtering);
    }

    fn schedule_requested_graphics(&mut self) {
        let applied = self.load_intent.is_none()
            && match self.renderer.apply_frame_graphics() {
                Ok(applied) => applied,
                Err(error) => {
                    self.failed_graphics = Some(self.requested_graphics());
                    self.renderer.abort_graphics_request();
                    self.ui_state.set_status(error.clone(), true);
                    self.trace
                        .record("settings_rejected", self.load_generation, &error);
                    return;
                }
            };
        if applied {
            logging::info(format_args!(
                "[settings] applied {:?} ready={}",
                self.renderer.graphics_applied(),
                self.ready_frames
            ));
            self.trace.record(
                "settings_applied",
                self.load_generation,
                &serde_json::json!({
                    "quality": self.settings.quality_level().name(),
                    "lighting": self.settings.lighting_quality().name(),
                    "use_low_quality_lighting": self.settings.use_low_quality_lighting,
                    "real_character_self_shadows": self.settings.real_character_self_shadows,
                    "reflections": self.settings.reflection_quality().name(),
                    "bloom": self.settings.bloom_enabled(),
                    "filtering": self.requested_graphics().filtering,
                })
                .to_string(),
            );
            return;
        }
        if self.load_intent.is_none()
            && self.renderer.graphics_applied().textures == self.requested_graphics().textures
        {
            // A frame-only change can yield on a fence or shadow prefill.
            // Never promote that wait into a world upload.
            return;
        }
        let source = self.load_source.clone().or_else(|| {
            self.current_level
                .as_ref()
                .map(|level| loading::Source::retained(level.clone()))
        });
        let Some(rebuild_source) = source else {
            // Nothing to rebuild from: the request cannot be scheduled here.
            // Hold it so the reconciliation does not retry every frame; the
            // next world commit makes the request schedulable again.
            self.failed_graphics = Some(self.requested_graphics());
            return;
        };
        let intent = self.load_intent.unwrap_or(LoadIntent::Graphics);
        // The transition starts here: the harness measures settings changes
        // from this mark to the completion mark (the world commit).
        self.trace.record(
            "settings_change",
            self.load_generation,
            &serde_json::json!({
                "quality": self.settings.quality_level().name(),
                "lighting": self.settings.lighting_quality().name(),
                "use_low_quality_lighting": self.settings.use_low_quality_lighting,
                "real_character_self_shadows": self.settings.real_character_self_shadows,
                "reflections": self.settings.reflection_quality().name(),
                "bloom": self.settings.bloom_enabled(),
                "filtering": self.requested_graphics().filtering,
            })
            .to_string(),
        );
        self.request_load(rebuild_source, intent);
    }

    /// Keeps the one-line "Applying ..." hint in step with the renderer.
    ///
    /// A texture quality change prepares new resources while the previous
    /// world keeps rendering; the game loop stays interactive, so a subtle
    /// status line is the only feedback the settings screen needs. The hint is
    /// shown only when nothing else is being reported, and it is cleared only
    /// when it is the message still on screen, so a genuine status (a saved
    /// binding, a load failure) is never overwritten or dropped.
    pub(super) fn refresh_graphics_status_hint(&mut self) {
        match self.renderer.graphics_transition_status() {
            GraphicsTransition::Preparing(stage) => {
                if self.ui_state.status_message.is_none() {
                    let hint = format!("Applying {stage}...");
                    self.ui_state.set_status(hint.clone(), false);
                    self.graphics_hint = Some(hint);
                }
            }
            GraphicsTransition::Idle => {
                // Clear exactly the hint this function installed, even if a
                // screen kept it on show across frames; a genuine status that
                // replaced it stays.
                if self.graphics_hint.is_some()
                    && self.graphics_hint.as_deref() == self.ui_state.status_message.as_deref()
                {
                    self.ui_state.clear_status();
                }
                self.graphics_hint = None;
            }
        }
    }

    pub(super) fn sync_fixture_state(&mut self) {
        self.reconcile_guest_shared_lights();
        let toggles = self.game.take_light_toggles();
        if !toggles.is_empty() {
            self.audio.light_toggles(&toggles);
            self.renderer.apply_light_toggles(&toggles);
        }
    }

    /// Submits the UI pass: cached menu/settings geometry, the debug overlay
    /// when visible, and â€” while playing â€” the world-anchored interaction
    /// labels and the aimed-at prompt through the same text pipeline.
    fn render_guidance(&mut self) -> bool {
        let Some((title, lines)) = &self.message else {
            return false;
        };

        self.ui_scratch.clear();
        let wrapped = ui::wrap_guidance(lines);
        let pages = wrapped.len().div_ceil(6).max(1);
        let heading = if pages > 1 {
            format!("{title} ({}/{pages})", self.message_page.saturating_add(1))
        } else {
            title.clone()
        };
        let start = self.message_page.saturating_mul(6).min(wrapped.len());
        ui::append_guidance(
            self.ui_scratch,
            &heading,
            wrapped
                .get(start..start.saturating_add(6).min(wrapped.len()))
                .unwrap_or_default(),
        );
        if pages > 1 {
            ui::draw_text(
                self.ui_scratch,
                "PAGE UP / PAGE DOWN - READ MORE",
                24.0,
                205.0,
                0.875,
                [0.6, 0.68, 0.7],
            );
        }
        self.renderer.render_ui(self.ui_scratch);
        true
    }

    fn append_interaction_hint(&mut self) {
        if let Some(notice) = self.multiplayer.world.request_notice()
            && !matches!(
                self.items.target,
                Some(item_runtime::InteractionTarget::RepairBoard(_))
            )
            && self
                .items
                .release_hint(self.settings.developer_console)
                .is_none()
        {
            ui::append_interaction_prompt(self.ui_scratch, notice);
        } else if self.items.hand_visible() {
            if let Some(item_runtime::InteractionTarget::World { index, distance: _ }) =
                self.items.target
                && let Some(prompt) = self.game.interaction_prompt(index)
            {
                ui::append_interaction_prompt(self.ui_scratch, prompt);
            }
            ui::append_interaction_hint(self.ui_scratch, &self.settings.bindings.interact);
        }
    }

    fn append_play_labels(
        &mut self,
        drawable: DrawableSize,
        cam_pos: Vec3,
        cam_yaw: f32,
        cam_pitch: f32,
    ) {
        if self.prop_hunt_active() {
            self.append_prop_hunt_hud();
            if !self.prop_hunt_locked() && self.gameplay_active() {
                ui::append_crosshair(self.ui_scratch, drawable);
            }
            return;
        }
        let flashlight_lit = self.flashlight_is_lit();
        let pistol_ammo = self.game.pistol_ammo();
        let health_settings = self.game.health_settings();
        ui::append_player_health(self.ui_scratch, self.game.player_health(), health_settings);
        if let Some(ammo) = pistol_ammo {
            ui::append_pistol_ammo(
                self.ui_scratch,
                ammo,
                self.game.player_health(),
                health_settings,
            );
        }
        ui::append_flashlight_status(self.ui_scratch, health_settings, flashlight_lit);
        if let Some(subtitle) = self.game.entities().encounter_subtitle() {
            ui::draw_text(self.ui_scratch, subtitle, 160.0, 235.0, 1.0, [1.0; 3]);
        }
        self.append_local_horde_hud();
        if let Some(prompt) = self
            .game
            .death_retry_prompt(&self.settings.bindings.interact)
        {
            ui::draw_text(self.ui_scratch, &prompt, 165.0, 155.0, 1.0, [1.0; 3]);
        }
        if self.gameplay_controls_blocked() {
            return;
        }
        if self.crosshair_visible() {
            ui::append_crosshair(self.ui_scratch, drawable);
        }
        world_labels::append_world_labels_with_hint(
            self.ui_scratch,
            self.game,
            &render::RenderCamera::new(cam_pos, cam_yaw, cam_pitch, self.settings.fov_degrees),
            drawable,
            false,
            &self.settings.bindings.interact,
        );
        let hand_start = self.ui_scratch.len();
        self.append_interaction_hint();
        if self.subtitles.active() {
            for vertex in self.ui_scratch.iter_mut().skip(hand_start) {
                vertex.pos[1] -= 48.0;
            }
        }
        if matches!(
            self.items.target,
            Some(item_runtime::InteractionTarget::RepairBoard(_))
        ) && let Some(game::session::CarriedItemTarget::Repair(target)) =
            self.game.carried_item_target(&self.items.world)
        {
            let camera = self.frame_camera();
            target.append_outline(self.ui_scratch, &camera, drawable);
            let prompt_start = self.ui_scratch.len();
            ui::append_interaction_prompt(
                self.ui_scratch,
                &target.prompt(&self.settings.bindings.interact),
            );
            if self.subtitles.active() {
                for vertex in self.ui_scratch.iter_mut().skip(prompt_start) {
                    vertex.pos[1] -= 48.0;
                }
            }
        }
        let release_start = self.ui_scratch.len();
        self.items
            .append_release_hint(self.ui_scratch, self.settings.developer_console);
        if self.subtitles.active() {
            for vertex in self.ui_scratch.iter_mut().skip(release_start) {
                vertex.pos[1] -= 64.0;
            }
        }
        if self.console_runtime.trigger_labels_visible() {
            self.items.append_authoring_debug(
                self.ui_scratch,
                self.game,
                &render::RenderCamera::new(cam_pos, cam_yaw, cam_pitch, self.settings.fov_degrees),
                drawable,
            );

            world_labels::append_trigger_labels(
                self.ui_scratch,
                &self
                    .console_runtime
                    .visible_trigger_labels(self.game, self.renderer),
                &render::RenderCamera::new(cam_pos, cam_yaw, cam_pitch, self.settings.fov_degrees),
                drawable,
            );
        }
    }

    fn submit_ui(
        &mut self,
        drawable: DrawableSize,
        cam_pos: Vec3,
        cam_yaw: f32,
        cam_pitch: f32,
        skip_render: bool,
    ) {
        self.sync_menu_images();
        if skip_render {
            // `PLACES_BENCH_NORENDER=1`: measure the presentation path alone.
            return;
        }
        if self.startup != StartupPhase::Ready {
            // The preparation screen shows progress for an explicit startup load.
            let vertices = ui::loading_geometry(self.ui_state, APP_VERSION);
            self.renderer.render_ui(&vertices);
            return;
        }
        if self.renderer.transition_frozen() {
            self.ui_scratch.clear();
            ui::append_transition_loading(self.ui_scratch);
            self.renderer.render_ui(self.ui_scratch);
            return;
        }
        if self.render_guidance() {
            return;
        }
        if let Some((won, title, detail)) = &self.outcome {
            self.ui_scratch.clear();
            ui::append_run_feedback(self.ui_scratch, *won, title, detail);
            self.renderer.render_ui(self.ui_scratch);
            return;
        }
        let ui_vertices = self.ui_cache.get(
            self.game.app_state(),
            self.ui_state,
            self.settings,
            self.display_status,
            APP_VERSION,
            drawable,
        );
        // Labels are only appended while actually playing, never in a menu or a
        // pause; the overlay is appended on demand.
        let show_labels = self.game.app_state() == AppState::Playing && !self.console.is_open();
        if show_labels || self.perf_overlay.is_visible() || self.console.is_open() {
            self.ui_scratch.clear();
            self.ui_scratch.extend_from_slice(ui_vertices);
            if show_labels {
                self.append_play_labels(drawable, cam_pos, cam_yaw, cam_pitch);
                self.subtitles.append(self.ui_scratch);
                self.draw_local_play(
                    render::RenderCamera::new(
                        cam_pos,
                        cam_yaw,
                        cam_pitch,
                        self.settings.fov_degrees,
                    ),
                    drawable,
                );
            }
            if self.perf_overlay.is_visible() {
                self.ui_scratch
                    .extend_from_slice(self.perf_overlay.cached_vertices());
            }
            if self.game.noclip_enabled() && !self.console.is_open() {
                ui::draw_text(
                    self.ui_scratch,
                    "NOCLIP",
                    12.0,
                    12.0,
                    1.0,
                    [1.0, 0.88, 0.62],
                );
            }
            if self.console.is_open() {
                self.ui_scratch
                    .extend_from_slice(self.console.vertices(self.game.noclip_enabled()));
            }
            self.renderer.render_ui(self.ui_scratch);
        } else {
            self.renderer.render_ui(ui_vertices);
        }
    }

    fn notify_presented(&mut self, ready: bool, presented: bool) {
        if ready
            && presented
            && self.presentation.pending_graphics.is_some()
            && self.renderer.graphics_applied() == self.requested_graphics()
            && let Some(generation) = self.presentation.pending_graphics.take()
            && let Some(loaded) = self.current_level.as_ref()
        {
            self.trace
                .record("graphics_presented", generation, &loaded.level.id);
        }
        if ready
            && presented
            && let Some(generation) = self.presentation.pending_scene.take()
            && let Some(loaded) = self.current_level.as_ref()
        {
            self.trace
                .record("scene_presented", generation, &loaded.level.id);
        }
        if ready
            && self.ready_frames == 1
            && let Some(loaded) = self.current_level.as_ref()
            && let Some(actions) = &self.actions
            && let Err(error) = actions.notify(&format!("ready:{}", loaded.level.id))
        {
            self.fatal_error = Some(error);
            self.game.stop();
        }
        if let Some(actions) = &mut self.actions
            && let Err(error) = actions.join_finished()
        {
            self.fatal_error = Some(error);
            self.game.stop();
        }
    }

    /// Presents or yields when the native surface is temporarily unavailable.
    fn present_frame(&mut self, frame_begin: Instant) -> bool {
        let presented = !self.bench.skip_swap() && self.renderer.present(self.window);
        if !self.bench.skip_swap() && !presented {
            // An occluded surface can reject acquisition immediately despite
            // a nonzero drawable and VSync. Yield instead of spinning until
            // the window becomes available; successful frames keep VSync pacing.
            let pause = std::time::Duration::from_millis(16).saturating_sub(frame_begin.elapsed());
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }
        }
        self.bench.pace_frame(frame_begin);
        presented
    }

    /// Draws the frame, handles the one-shot capture, presents and records it.
    pub(super) fn frame_camera(&self) -> render::RenderCamera {
        self.effective_camera
            .map_or_else(|| self.select_frame_camera(), |(camera, _)| camera)
    }

    pub(super) fn listener_pose(&self) -> (Vec3, Vec3) {
        match self.effective_camera {
            Some((camera, cinematic))
                if cinematic || self.game.player_is_dead() || self.prop_hunt_active() =>
            {
                (
                    camera.position,
                    Vec3::new(
                        camera.yaw.sin() * camera.pitch.cos(),
                        camera.pitch.sin(),
                        -camera.yaw.cos() * camera.pitch.cos(),
                    ),
                )
            }
            Some((_, _)) | None => (self.game.player_position, self.game.view_direction()),
        }
    }

    pub(super) fn select_frame_camera(&self) -> render::RenderCamera {
        if self.prop_hunt_active() {
            return self.prop_hunt_camera().unwrap_or_else(|| {
                render::RenderCamera::new(
                    self.game.view_position(),
                    self.game.player_yaw,
                    self.game.player_pitch,
                    self.settings.fov_degrees,
                )
            });
        }
        if self.bench.camera_override().is_none()
            && self.bench.camera_position_override().is_none()
            && let Some(camera) = self.console_runtime.player_model.camera()
        {
            return camera;
        }
        let representation_camera = self.console_runtime.representation.camera(
            Vec3::new(
                self.game.player_position.x,
                self.game.feet_y(),
                self.game.player_position.z,
            ),
            self.game.player_yaw,
            self.game.player_pitch,
            self.settings.fov_degrees,
            self.game.eye_offset(),
            |start, end, radius| {
                let static_end = self.game.camera_sweep(start, end, radius);
                self.items
                    .world
                    .camera_sweep(start, static_end, radius)
                    .unwrap_or(static_end)
            },
        );
        let (cam_pos, cam_yaw, cam_pitch) = match self.game.app_state() {
            AppState::Playing | AppState::Paused | AppState::PauseSettings => self
                .game
                .entities()
                .cinematic_view()
                .map(|view| {
                    render::RenderCamera::new(
                        view.position,
                        view.yaw,
                        view.pitch,
                        self.settings.fov_degrees,
                    )
                })
                .or(representation_camera)
                .map_or_else(
                    || {
                        (
                            self.game.view_position(),
                            self.game.player_yaw,
                            self.game.player_pitch,
                        )
                    },
                    |camera| (camera.position, camera.yaw, camera.pitch),
                ),
            AppState::MainMenu
            | AppState::LevelSelect
            | AppState::LocalGames
            | AppState::Settings => (*self.spawn_pos, *self.spawn_yaw, 0.0),
        };
        // `PLACES_CAMERA=yaw[,pitch]` pins the camera so a hardware benchmark
        // measures the same view twice; it never changes gameplay.
        let (render_yaw, render_pitch) = match self.bench.camera_override() {
            Some((yaw, pitch)) => (yaw.to_radians(), pitch.to_radians()),
            None => (cam_yaw, cam_pitch),
        };
        let render_position = self
            .bench
            .camera_position_override()
            .map_or(cam_pos, Vec3::from_array);

        render::RenderCamera::new(
            render_position,
            render_yaw,
            render_pitch,
            self.settings.fov_degrees,
        )
    }

    pub(super) fn sync_gpu_timing(&mut self, overlay_visible: bool) {
        let settling = self.auto_quality.sampling() && self.auto_gameplay();
        self.renderer.set_gpu_timing_requested(
            overlay_visible || self.bench.enabled() || self.trace.is_recording() || settling,
        );
        self.perf_overlay.set_gpu_timing(self.renderer.gpu_timing());
    }

    pub(super) fn render_and_present(&mut self, frame_begin: Instant, frame_update_done: Instant) {
        // Use the physical drawable size (SDL3's window size in pixels), not
        // the logical window size, so HiDPI (Retina) backing scale and monitor
        // changes are handled automatically.
        let (drawable_width, drawable_height) = self.window.size_in_pixels();
        let drawable = DrawableSize::new(drawable_width, drawable_height);

        // Minimized/hidden windows report a zero-sized drawable. Skip rendering
        // rather than submitting a zero-sized frame, and keep timing fresh so
        // restoring does not jump.
        if drawable.is_empty() {
            self.auto_quality.interrupt();
            self.game.reset_timing();
            std::thread::sleep(std::time::Duration::from_millis(16));
            return;
        }

        if self.renderer.set_drawable_size(drawable) {
            self.auto_quality.interrupt();
        }

        // Render scene
        let frame_camera = self.frame_camera();
        let render_position = frame_camera.position;
        let render_yaw = frame_camera.yaw;
        let render_pitch = frame_camera.pitch;

        let skip_render = self.bench.skip_render();
        if !skip_render && self.menu_background.is_some() {
            self.renderer.render_menu_backdrop();
        } else if !skip_render && self.prop_hunt_concealed() {
            self.renderer.render_backdrop();
        } else if !skip_render && self.prop_hunt_active() {
            self.renderer.render_scene(frame_camera);
        } else if !skip_render {
            let mut camera = self.prepare_flashlight(render_position, render_yaw, render_pitch);
            camera.up = frame_camera.up;
            self.publish_tool_view();
            self.renderer.set_blood_enabled(self.settings.blood);
            self.renderer.render_scene(camera);
        }
        let frame_render_done = Instant::now();
        if self.game.frame_count() == 1 && !skip_render {
            perf::startup_mark("first scene attempted");
        }
        // Menu/settings UI geometry is cached and only rebuilt when its inputs
        // change. Floating interaction labels and the aimed-at prompt are
        // appended to the same submission.
        self.submit_ui(
            drawable,
            render_position,
            render_yaw,
            render_pitch,
            skip_render,
        );
        // `PLACES_BENCH_FINISH=1`: force submitted GPU work to drain before the
        // swap timing point, so `render_ms` is renderer completion time rather
        // than "how much of the frame the driver happened to absorb".
        if self.bench.finish_before_swap() {
            self.renderer.finish();
        }
        let frame_ui_done = Instant::now();
        if self.game.frame_count() == 1 {
            perf::startup_mark("first UI attempted");
        }

        let ready = self.current_level.is_some() && self.load_intent.is_none();
        self.capture_ready_screen(ready, frame_begin);

        // Swap window buffer (double buffered, VSync synchronized). The
        // renderer presents its acquired surface texture.
        let presented = self.present_frame(frame_begin);
        let frame_swap_done = Instant::now();
        self.notify_presented(ready, presented);
        if self.auto_quality.sampling() {
            self.observe_auto_frame(
                frame_begin,
                frame_ui_done,
                frame_swap_done,
                ready && presented,
            );
        }
        self.trace_presentation(ready, presented);

        if self.bench.enabled() && ready {
            self.bench.set_gpu_timing(self.renderer.gpu_timing());
            self.bench.record_frame(
                frame_begin,
                frame_update_done,
                frame_render_done,
                frame_ui_done,
                frame_swap_done,
                self.renderer.render_stats(),
            );
            if self.ready_frames == 1 || self.bench.is_complete() {
                logging::info(format_args!(
                    "[bench] ready={} renderer_frame={} applied={:?}",
                    self.ready_frames,
                    self.renderer.frame_id(),
                    self.renderer.graphics_applied()
                ));
            }
            if self.bench.is_complete()
                && self.actions.as_ref().is_none_or(actions::Actions::complete)
                && self.items.captures.is_empty()
            {
                self.trace_world("benchmark_complete");
                self.bench.finish();
                self.game.stop();
            }
        }
    }
}
