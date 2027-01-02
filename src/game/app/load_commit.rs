//! Admission, staged uploads, recovery and the single loaded-world commit.

use super::{
    AppState, FrameLoop, Game, PackageRevision, StartupPhase, apply_screen_request,
    apply_spawn_override, audio_runtime, flashlight, game, item_runtime, journal, loader, loading,
    log_prop_usage, logging, pause_requested, perf, spawn_override_from_env, ui,
};

/// A graphics refresh retains the current simulation. Play installs a new one.
#[derive(Clone, Copy, Debug)]
pub(super) enum LoadIntent {
    Play,
    Graphics,
}

pub(super) struct PendingCommit {
    playback: Option<Box<audio_runtime::Playback>>,
    cargo: crate::game::travel::cargo::Ledger,
    pub(super) id: u64,
    pub(super) loaded: std::sync::Arc<loader::LoadedLevel>,
    pub(super) canonical: Option<std::path::PathBuf>,
    pub(super) revision: PackageRevision,
    pub(super) campaign: Option<game::persistence::campaign::Binding>,
    pub(super) collision: game::session::PreparedCollision,
    pub(super) resumed: Option<Box<game::Game>>,
    pub(super) checkpoint: Option<crate::game::persistence::checkpoint::Snapshot>,
    pub(super) physical: Option<item_runtime::PreparedItems>,
    pub(super) intent: LoadIntent,
    lease: loading::PreparedLease,
    transport: Option<std::sync::Arc<crate::engine::lighting::transport::TransportScene>>,
}

impl FrameLoop<'_> {
    pub(super) fn track_retired_world(&mut self) {
        if !self.bench.enabled()
            || std::env::var("PLACES_BENCH_RESOURCE_TRACE").as_deref() != Ok("1")
        {
            return;
        }
        if let (Some(loaded), Some(lease)) = (self.current_level.as_ref(), &self.displayed_lease) {
            if self.retired_worlds.len() == 32 {
                drop(self.retired_worlds.pop_front());
            }
            self.retired_worlds
                .push_back((loaded.level.id.clone(), lease.lifetime_probe()));
        }
    }

    /// Queues or reuses a level load without blocking event dispatch.
    pub(super) fn load_level_at(&mut self, index: usize) -> bool {
        self.checkpoints.resume = None;
        let Some(entry) = self.level_manager.get_entry(index).cloned() else {
            return false;
        };
        self.try_request_load(loading::Source::entry(entry), LoadIntent::Play)
    }

    pub(super) fn request_load(&mut self, source: loading::Source, intent: LoadIntent) {
        let _accepted = self.try_request_load(source, intent);
    }

    fn reusable_scene(&self, source: &loading::Source) -> Option<loading::Displayed> {
        self.displayed_lease
            .as_ref()?
            .reusable(self.current_level.as_ref()?, source)
    }

    /// Returns whether the loader accepted the request or reused a preparation.
    pub(super) fn try_request_load(&mut self, source: loading::Source, intent: LoadIntent) -> bool {
        self.checkpoints.waiting = None;
        self.linked_arrival = None;
        self.checkpoints.request = None;
        self.checkpoints.pending = None;
        self.checkpoints.last_requested = None;
        if !matches!(intent, LoadIntent::Play)
            || self
                .checkpoints
                .resume
                .as_ref()
                .is_some_and(|resume| !resume.matches_source(&source))
        {
            self.checkpoints.resume = None;
        }
        self.retry_source = None;
        self.close_console();
        self.close_local_chat();
        // Promote an outstanding preparation for this world without losing progress.
        // A request for different content still replaces it.
        if self.checkpoints.resume.is_none() && self.reuse_outstanding_preparation(&source, intent)
        {
            return true;
        }
        let level_id = source.level_id().to_string();
        self.trace
            .record("activation", self.loader.next_generation(), &level_id);
        let (entry, identity) = match &source {
            loading::Source::Entry(entry, identity) => (entry, identity),
            loading::Source::Retained(loaded, identity) => (&loaded.entry, identity),
        };
        journal::record(
            "map_request",
            format_args!(
                "level={level_id} intent={intent:?} path={} identity={identity:?}",
                entry.path.display()
            ),
        );
        let cargo = match self.cargo_visit(&source) {
            Ok(visit) => visit,
            Err(problem) => {
                self.elevator_arrival = None;
                self.linked_arrival = None;
                self.game.entities_mut().recover_elevators();
                self.elevator_notice(&problem);
                return false;
            }
        };
        let request = loading::Request {
            recordings: (!matches!(intent, LoadIntent::Graphics))
                .then(|| self.audio.system.recording_plan()),
            previous: self.reusable_scene(&source),
            source: source.clone(),
            cargo,
            temporary_archive: self.multiplayer.temporary_for(&entry.path),
        };
        match self.loader.request(request, &self.trace) {
            Ok(id) => {
                if !matches!(intent, LoadIntent::Graphics) {
                    self.game.entities_mut().cancel_cinematic();
                    self.reconcile_cinematic_input();
                }
                if matches!(intent, LoadIntent::Play)
                    && self.game.app_state() == AppState::Playing
                    && self.current_level.is_some()
                    && self.startup == StartupPhase::Ready
                {
                    self.renderer.freeze_transition();
                }
                if self.load_intent.is_none() {
                    self.load_return_state = self.game.app_state();
                }
                self.renderer.cancel_prepared_install();
                self.multiplayer.clear_travel();
                self.multiplayer.world.pending_layout = None;
                self.pending_commit = None;
                self.stop_menu_background();
                self.load_generation = id;
                self.load_intent = Some(intent);
                self.load_source = Some(source);
                self.load_phase = None;
                self.ui_state.loading_step = 0;
                if self.game.app_state() == AppState::Playing {
                    self.game.set_app_state(AppState::Paused);
                }
                self.clear_loading_inputs(matches!(intent, LoadIntent::Graphics));
                self.game.reset_timing();
                self.ui_state
                    .set_status("Preparing level... Esc to cancel".to_string(), false);
                self.trace.record("request", id, &level_id);
                if let Some(actions) = &self.actions
                    && let Err(error) = actions.notify(&format!("request:{level_id}"))
                {
                    self.fatal_error = Some(error);
                    self.game.stop();
                }
                true
            }
            Err(error) => {
                self.recover_from_load_submission_failure(error);
                false
            }
        }
    }

    fn recover_from_load_submission_failure(&mut self, error: String) {
        self.checkpoints.resume = None;
        self.renderer.end_transition();
        self.elevator_arrival = None;
        self.linked_arrival = None;
        self.game.entities_mut().recover_elevators();
        self.ui_state.set_status(error, true);
        // Reveal the recovery screen when startup has no request to wait for.
        if self.startup != StartupPhase::Ready {
            self.startup = StartupPhase::Ready;
            self.game.set_app_state(self.load_return_state);
        }
    }

    /// A live graphics transaction retains only the current Interact hold.
    /// Ordinary loads, menus and unfocused windows still release everything.
    pub(super) const fn clear_loading_inputs(&mut self, graphics: bool) {
        if graphics && matches!(self.load_return_state, AppState::Playing) && self.window_focused {
            self.input_handler
                .clear_gameplay_inputs_preserving_interact();
        } else {
            self.input_handler.clear_gameplay_inputs();
        }
    }

    /// True when the request already being prepared covers `source` exactly.
    ///
    /// A staged GPU install may only be reused while the configuration it
    /// recorded still matches the requested texture budget. Frame settings
    /// reconcile in place after commit. CPU preparation is quality independent.
    fn reuse_outstanding_preparation(
        &mut self,
        source: &loading::Source,
        intent: LoadIntent,
    ) -> bool {
        if self
            .renderer
            .staged_graphics()
            .is_some_and(|staged| staged.textures != self.requested_graphics().textures)
        {
            return false;
        }
        let Some(active_intent) = self.load_intent else {
            return false;
        };
        let Some(active) = self.load_source.as_ref() else {
            return false;
        };
        if !active.same_preparation(source) {
            return false;
        }
        let promoted = match (active_intent, intent) {
            (LoadIntent::Play, _) => LoadIntent::Play,
            // Graphics-only preparation owns no new physics, gameplay wall
            // index or playback. Never promote an incomplete visit.
            (LoadIntent::Graphics, LoadIntent::Play) => return false,
            (LoadIntent::Graphics, LoadIntent::Graphics) => LoadIntent::Graphics,
        };
        self.load_intent = Some(promoted);
        if let Some(pending) = self.pending_commit.as_mut() {
            pending.intent = promoted;
        }
        if matches!(promoted, LoadIntent::Play) {
            self.ui_state
                .set_status("Preparing level... Esc to cancel".to_string(), false);
        }
        true
    }

    fn recover_from_admission_failure(
        &mut self,
        id: u64,
        intent: LoadIntent,
        error: crate::engine::resources::MapAdmissionError,
    ) {
        // Recovering a ride reopens the source cabin and clears its arrival.
        // An unload retry would then discard the live cargo and use the map spawn.
        let retry = (matches!(intent, LoadIntent::Play)
            && self.checkpoints.resume.is_none()
            && self.multiplayer.pending_join.is_none()
            && self.multiplayer.lobby.is_none()
            && self.multiplayer.active_temporary().is_none()
            && self.multiplayer.presence.travel.is_none()
            && self.elevator_arrival.is_none()
            && self.linked_arrival.is_none()
            && error.can_retry_after_unload())
        .then(|| self.load_source.clone())
        .flatten();
        self.recover_from_preparation_failure(id, &error.to_string());
        if let Some(source) = retry {
            self.retry_source = Some(source);
            self.ui_state.set_status(format!(
                                "This map fits the {} MiB budget, but keeping both worlds during reload does not ({} + {} MiB). Your current map and held items are safe. Enter unloads it and starts the requested map fresh; unsaved in-map progress restarts. Esc keeps the current map. If you cancel after unloading, Explore remains available.",
                                error.budget / (1024 * 1024), error.displayed / (1024 * 1024), error.incoming / (1024 * 1024)), true);
            self.ui_state.load_retry = Some(());
            if self.game.app_state() == AppState::Playing {
                self.game.set_app_state(AppState::Paused);
            }
            self.trace_world("load_retry_offered");
        }
    }

    pub(super) fn retry_after_unload(&mut self) {
        let Some(source) = self.retry_source.take() else {
            return;
        };
        self.ui_state.clear_status();
        self.unload_world_for_menu();
        self.startup = StartupPhase::Ready;
        // No background world is inserted between the two owners. Cancellation
        // after this explicit choice returns to Explore with no stale simulation.
        self.game.set_app_state(AppState::LevelSelect);
        self.request_load(source, LoadIntent::Play);
        self.trace_world("load_retry_started");
    }

    pub(super) fn cancel_loading(&mut self) {
        self.checkpoints.resume = None;
        // Before the first world exists, the outstanding preparation is the
        // only thing that can produce a usable background; cancelling it would
        // strand the process on an empty menu with nothing left to wait for.
        if self.startup != StartupPhase::Ready {
            return;
        }
        // A graphics transition is not a level load: it owns no screen, blocks
        // nothing, and cancelling it used to rewrite the player's saved
        // selection with the rolled-back value. Escape backs out of whatever
        // screen is showing and leaves the transition running instead.
        if matches!(self.load_intent, Some(LoadIntent::Graphics)) {
            return;
        }
        self.multiplayer.world.pending_layout = None;
        self.renderer.end_transition();
        self.elevator_arrival = None;
        self.linked_arrival = None;
        self.game.entities_mut().recover_elevators();
        self.loader.cancel();
        self.trace
            .record("cancel_disposal_begin", self.load_generation, "");
        self.renderer.cancel_prepared_install();
        self.renderer.abort_graphics_request();
        self.pending_commit = None;
        // CPU work may have completed before cancellation reached GPU upload.
        // Retire its idle cache even when there is no running worker to cancel.
        if let Err(error) = self.loader.release_retained() {
            crate::engine::logging::warn(format!(
                "[loading] could not retire canceled preparation: {error}"
            ));
        }
        self.trace
            .record("cancel_disposal_end", self.load_generation, "");
        // The player's graphics selection is never rewritten or saved here: an
        // outstanding change is re-scheduled by `reconcile_graphics` once this
        // cancellation is complete.
        self.load_intent = None;
        self.load_source = None;
        self.load_phase = None;
        self.launch_overrides = false;
        self.input_handler.clear_gameplay_inputs();
        self.game.reset_timing();
        self.game.set_app_state(self.load_return_state);
        self.ui_state.clear_status();
        self.multiplayer.clear_travel();
        self.trace.record("cancel", self.load_generation, "");
        self.trace_world("load_cancelled");
    }

    pub(super) fn prepare_startup_pipelines(&mut self) -> bool {
        match self.renderer.prepare_startup_pipelines() {
            Ok(true) => true,
            Ok(false) => {
                self.update_loading_progress();
                false
            }
            Err(error) => {
                self.fatal_error = Some(error);
                self.game.stop();
                false
            }
        }
    }

    fn poll_loading(&mut self) -> Option<(u64, Result<loading::PreparedWorld, String>)> {
        let deferred = self
            .checkpoints
            .resume
            .as_mut()
            .and_then(|resume| resume.deferred.take());
        let (id, outcome) = deferred
            .map(|(id, prepared)| (id, Ok(loading::Preparation::World(prepared))))
            .or_else(|| self.loader.poll())?;
        self.trace.mark("frame_pickup", id);
        if id != self.load_generation {
            return None;
        }
        let result = match outcome {
            Ok(loading::Preparation::Offer(offer)) => {
                self.show_checkpoint_offer(*offer);
                return None;
            }
            Ok(loading::Preparation::World(prepared)) => Ok(*prepared),
            Err(error) => Err(error),
        };
        let Some(resume) = self.checkpoints.resume.as_mut() else {
            return Some((id, result));
        };
        let Ok(prepared) = result else {
            return Some((id, result));
        };
        match resume.try_bind(&self.campaign) {
            Ok(true) => Some((id, Ok(prepared))),
            Ok(false) => {
                resume.deferred = Some((id, Box::new(prepared)));
                None
            }
            Err(error) => Some((id, Err(error))),
        }
    }

    pub(super) fn advance_loading(&mut self) {
        if !self.prepare_startup_pipelines() {
            return;
        }
        if let Some((id, result)) = self.poll_loading() {
            match result {
                Ok(mut prepared) => {
                    let Some(intent) = self.load_intent else {
                        return;
                    };
                    self.trace
                        .record("cpu_ready", id, &prepared.loaded.level.id);
                    let Some((mut resumed, checkpoint)) =
                        self.prepare_resume_or_report(id, &mut prepared)
                    else {
                        return;
                    };
                    self.trace_preparation_result(id, &prepared);
                    if let Err(error) = self.check_prepared_admission(
                        id,
                        intent,
                        &mut prepared,
                        resumed.as_deref_mut(),
                    ) {
                        self.recover_from_preparation_failure(id, &error);
                        return;
                    }
                    let loading::PreparedWorld {
                        playback,
                        cargo,
                        geometry,
                        caustics,
                        transport,
                        loaded: prepared_level,
                        canonical,
                        revision,
                        build,
                        collision,
                        physical,
                        characters,
                        assets,
                        lease,
                        preparation_millis: _,
                        cache_hit: _,
                    } = prepared;
                    // Recovery can restore the renderer's requested settings
                    // while the player's selection remains intact. A fresh
                    // level must stage its records with that current selection.
                    self.request_renderer_graphics();
                    let loaded = std::sync::Arc::new(prepared_level);
                    let admitted = match self.renderer.admit_shared(
                        std::sync::Arc::clone(&loaded),
                        build,
                        assets,
                        geometry,
                    ) {
                        Ok(world) => world,
                        Err(error) => {
                            match error {
                                crate::engine::resources::InstallError::Budget(budget) => {
                                    self.recover_from_admission_failure(id, intent, budget);
                                }
                                crate::engine::resources::InstallError::Limit(message) => {
                                    self.recover_from_preparation_failure(id, &message);
                                }
                            }
                            return;
                        }
                    };
                    admitted.install(characters, matches!(intent, LoadIntent::Graphics));
                    self.renderer.set_prepared_caustics(caustics);
                    let campaign = self.take_resume_binding();
                    self.pending_commit = Some(PendingCommit {
                        playback,
                        cargo,
                        id,
                        loaded,
                        canonical,
                        revision,
                        campaign,
                        collision,
                        resumed,
                        checkpoint,
                        physical,
                        intent,
                        lease,
                        transport,
                    });
                    if let Err(error) = self.notify_upload() {
                        self.fatal_error = Some(error);
                        self.game.stop();
                        return;
                    }
                }
                Err(error) => self.recover_from_preparation_failure(id, &error),
            }
        }
        self.advance_prepared_upload();
        self.update_loading_progress();
    }

    fn check_prepared_admission(
        &mut self,
        id: u64,
        intent: LoadIntent,
        prepared: &mut loading::PreparedWorld,
        resumed: Option<&mut Game>,
    ) -> Result<(), String> {
        if matches!(intent, LoadIntent::Play) {
            let level = &prepared.loaded.level;
            let items = prepared
                .physical
                .as_mut()
                .ok_or("Missing prepared physical world")?;
            let entities =
                resumed.map_or_else(|| prepared.collision.entities_mut(), Game::entities_mut);
            self.check_shared_admission(
                id,
                level,
                prepared.characters.characters().len(),
                entities,
                &mut items.world,
            )?;
            prepared
                .geometry
                .set_initial_items(items.initial_draws(level)?);
        }
        Ok(())
    }

    fn advance_prepared_upload(&mut self) {
        let ready = match self.prepare_campaign_upload() {
            Ok(ready) => ready,
            Err(error) => {
                let id = self
                    .pending_commit
                    .take()
                    .map_or(self.load_generation, |pending| pending.id);
                self.checkpoints.resume = None;
                self.recover_from_preparation_failure(id, &error);
                return;
            }
        };
        if ready {
            self.trace
                .record("upload_step_begin", self.load_generation, "");
            let upload = self.renderer.advance_prepared_install(|| {
                let pending = self
                    .pending_commit
                    .as_mut()
                    .ok_or("Missing game installation")?;
                pending.refresh_shared_layout(&mut self.multiplayer.world)
            });
            self.trace
                .record("upload_step_end", self.load_generation, "");
            match upload {
                Ok(true) => self.commit_loaded_world(),
                Ok(false) => {}
                Err(error) => {
                    let id = self
                        .pending_commit
                        .take()
                        .map_or(self.load_generation, |pending| pending.id);
                    self.recover_from_preparation_failure(id, &error);
                }
            }
        }
    }

    fn trace_preparation_result(&mut self, id: u64, prepared: &loading::PreparedWorld) {
        self.trace.record("preparation_result", id, &serde_json::json!({
            "level": prepared.loaded.level.id, "wall_ms": prepared.preparation_millis,
            "cache_hit": prepared.cache_hit,
            "placement_ms": if prepared.cache_hit { 0.0_f64 } else { prepared.build.timings.placement_millis },
            "props_ms": if prepared.cache_hit { 0.0_f64 } else { prepared.build.timings.props_millis },
            "surfaces_ms": if prepared.cache_hit { 0.0_f64 } else { prepared.build.timings.surfaces_millis },
            "retained_bytes": prepared.lease.retained_bytes(),
        }).to_string());
    }

    fn update_loading_progress(&mut self) {
        // Idle cache retirement uses the worker but owns no loading UI.
        if self.load_intent.is_some() {
            self.ui_state.loading_activity =
                u8::try_from(self.game.frame_count() % 72).unwrap_or(0);
        }
        let phase = self.load_intent.and_then(|_| self.loader.phase());
        if phase != self.load_phase {
            self.load_phase = phase;
            if let Some(active_phase) = phase {
                let label = match active_phase {
                    loading::Phase::Queued => "Waiting for previous preparation",
                    loading::Phase::Reading => "Reading level and assets",
                    loading::Phase::Geometry => "Assembling compiled world",
                    loading::Phase::Collision => "Decoding collision",
                    loading::Phase::Characters => "Preparing characters",
                    loading::Phase::Visibility => "Preparing visibility",
                    loading::Phase::Ready => "Uploading level",
                };
                let completed = match active_phase {
                    loading::Phase::Queued | loading::Phase::Reading => 0,
                    loading::Phase::Geometry => 1,
                    loading::Phase::Collision => 2,
                    loading::Phase::Characters => 3,
                    loading::Phase::Visibility => 4,
                    loading::Phase::Ready => 5,
                };
                self.ui_state.loading_step = self.ui_state.loading_step.max(completed);
                self.trace.record("loading_progress", self.load_generation, &serde_json::json!({"completed":self.ui_state.loading_step,"decoded_bytes":self.loader.decoded_bytes()}).to_string());
                logging::info(format!(
                    "[loading] {label}; {} decoded bytes",
                    self.loader.decoded_bytes()
                ));

                self.trace.record("phase", self.load_generation, label);
            }
        }
    }

    /// Handles one failed preparation.
    ///
    /// A failed *graphics* transition keeps the player's selection: the saved
    /// configuration is never rewritten to hide the failure (an unsupported
    /// quality is an actionable message, not a silent rollback), the renderer
    /// is left holding the resident configuration, and the failed request is
    /// remembered so the reconciliation does not retry it every frame. A
    /// failed *level* preparation still reveals the previous screen.
    pub(super) fn recover_from_preparation_failure(&mut self, id: u64, error: &str) {
        self.multiplayer.world.pending_layout = None;
        self.checkpoints.resume = None;
        let interrupted_play = self.renderer.transition_frozen();
        self.renderer.end_transition();
        self.elevator_arrival = None;
        self.linked_arrival = None;
        self.game.entities_mut().recover_elevators();
        if let (Some(actions), Some(source)) = (&self.actions, &self.load_source)
            && let Err(notify_error) = actions.notify(&format!("failed:{}", source.level_id()))
        {
            self.fatal_error = Some(notify_error);
            self.game.stop();
        }
        let graphics = matches!(self.load_intent, Some(LoadIntent::Graphics));
        if graphics {
            let spec = self.requested_graphics();
            self.failed_graphics = Some(spec);
            crate::engine::logging::warn(format!(
                "graphics change to {} did not apply: {error}",
                spec.textures.label()
            ));
        }
        self.renderer.abort_graphics_request();
        self.load_intent = None;
        self.load_source = None;
        self.trace_world("load_recovered");
        self.trace.record("failed", id, error);
        if graphics {
            // The error names the package and what it provides, which is the
            // actionable part: the selection stands and the player can pick a
            // supported one.
            self.ui_state.set_status(
                format!(
                    "Could not apply {}: {error}",
                    self.settings.textures().label()
                ),
                true,
            );
        } else {
            self.ui_state
                .set_status(format!("Could not load level: {error}"), true);
        }
        if interrupted_play {
            // The retained game has no error panel to dismiss. Its subtitle owns
            // the notice; a menu-only error latch would freeze the old cabin.
            self.ui_state.clear_status();
            self.subtitles.push(
                "LOAD FAILED".into(),
                &["The previous level is still active.".into(), error.into()],
            );
        }
        crate::engine::logging::warn(format!("Could not load map: {error}"));
        if self.startup != StartupPhase::Ready {
            self.startup = StartupPhase::Ready;
        }
        self.game.set_app_state(self.load_return_state);
        self.clear_loading_inputs(graphics);
        self.game.reset_timing();
        self.multiplayer.clear_travel();
    }

    fn notify_upload(&mut self) -> Result<(), String> {
        self.ui_state.loading_step = self.ui_state.loading_step.max(5);
        if let (Some(actions), Some(pending)) = (&self.actions, &self.pending_commit) {
            actions.notify(&format!("upload:{}", pending.loaded.level.id))
        } else {
            Ok(())
        }
    }

    fn install_resumed_game(
        &mut self,
        resumed: Option<Box<Game>>,
        collision: game::session::PreparedCollision,
        transport: Option<&crate::engine::lighting::transport::TransportScene>,
    ) {
        if let Some(candidate) = resumed {
            *self.game = *candidate;
        } else {
            self.game
                .install_collision(*self.spawn_pos, *self.spawn_yaw, collision);
        }
        if let Some(scene) = transport {
            self.game.entities_mut().fit_elevator_call_stations(scene);
        }
        self.console_runtime.adopt_world_reset_counters(self.game);
        self.elevator_arrival = None;
        self.linked_arrival = None;
    }
    fn install_checkpoint_presentation(
        &mut self,
        checkpoint: Option<crate::game::persistence::checkpoint::Snapshot>,
    ) {
        if let Some(snapshot) = checkpoint {
            self.flashlight = if snapshot.flashlight {
                flashlight::Power::On
            } else {
                flashlight::Power::Off
            };
            self.trace_world("checkpoint_resumed");
        }
    }

    fn apply_launch_overrides(&mut self, intent: LoadIntent, allow_spawn: bool) {
        if self.launch_overrides {
            self.launch_overrides = false;
            if matches!(intent, LoadIntent::Play)
                && allow_spawn
                && let Some(spawn) = spawn_override_from_env()
            {
                apply_spawn_override(self.game, self.spawn_pos, self.spawn_yaw, spawn);
            }
            if matches!(intent, LoadIntent::Play) && pause_requested() {
                self.game.set_app_state(AppState::Paused);
            }
            apply_screen_request(self.game, self.ui_state);
        }
    }

    fn commit_loaded_world(&mut self) {
        let Some(pending) = self.pending_commit.take() else {
            return;
        };
        let generation = pending.id;
        self.trace.mark("renderer_commit", generation);
        if !matches!(pending.intent, LoadIntent::Graphics) {
            if self.multiplayer.host.is_some() || self.multiplayer.presence.travel.is_some() {
                self.shared_before_departure();
            }
            self.prop_hunt_reset();
        }
        let guard = self.checkpoints.resume.take().map(|resume| resume.package);
        game::persistence::checkpoint::PackageGuard::through_commit(guard, || {
            self.install_loaded_world(pending);
        });
        self.local_world_committed(generation);
        self.for_each_link(|app| app.finish_local_travel(generation));
    }

    fn install_live_level(
        &mut self,
        loaded: std::sync::Arc<loader::LoadedLevel>,
        revision: PackageRevision,
        intent: LoadIntent,
    ) {
        let presentation = loaded.level.presentation;
        // Graphics-only installs keep the provenance of the running game.
        if !matches!(intent, LoadIntent::Graphics) {
            if self.current_level.as_ref().is_some_and(|current| {
                current.entry.path != loaded.entry.path || current.entry.id != loaded.entry.id
            }) || self.checkpoints.live_revision.as_ref() != Some(&revision)
            {
                self.for_each_link(Self::cancel_pending_host_join);
            }
            self.checkpoints.live_revision = Some(revision);
        }
        *self.current_level = Some(loaded);
        self.apply_map_presentation(presentation);
    }

    fn set_installed_spawn(
        &mut self,
        level: &crate::engine::level::LevelDef,
        collision: &game::session::PreparedCollision,
        resumed: Option<&Game>,
    ) {
        if let Some(candidate) = resumed {
            *self.spawn_pos = candidate.spawn_position();
            *self.spawn_yaw = candidate.spawn_yaw();
        } else {
            *self.spawn_pos = game::session::spawn::installed_spawn(level, collision.floor());
            *self.spawn_yaw = level.spawn.yaw_degrees.to_radians();
        }
    }

    fn install_loaded_world(&mut self, pending: PendingCommit) {
        let PendingCommit {
            playback,
            cargo,
            id,
            loaded,
            canonical: _,
            revision,
            campaign,
            collision,
            resumed,
            checkpoint,
            physical,
            intent,
            lease,
            transport,
        } = pending;
        self.elevator_cargo = cargo;
        if !matches!(intent, LoadIntent::Graphics) {
            // The installed bodies now own these poses. A lingering copy
            // could undo a reset on a same-level reload.
            self.elevator_cargo.forget_npc_residents(&loaded.level.id);
            self.console_runtime.reset_map_presentation();
            self.audio.clear_world();
            self.audio.pending = playback;
            if self.elevator_arrival.is_none() {
                self.flashlight = flashlight::Power::Off;
            }
            self.outcome = None;
            self.message = None;
            self.subtitles.clear();
            self.subtitles.guidance_requested = None;
            self.console_runtime
                .clear_given_props(self.renderer, &mut self.items.world);
        }
        self.renderer.end_transition();
        self.close_console();
        let allow_spawn = resumed.is_none() && loaded.prop_hunt.is_none();
        let mut install_timer = perf::loading::StageTimer::new("game-install");
        self.trace.record("gpu_ready", id, &loaded.level.id);
        logging::info(format!("[loading] committed {}", loaded.level.id));
        self.failed_graphics = None;
        self.load_intent = None;
        if matches!(intent, LoadIntent::Graphics) {
            self.game.set_app_state(self.load_return_state);
        } else {
            self.set_installed_spawn(&loaded.level, &collision, resumed.as_deref());
            self.install_resumed_game(resumed, collision, transport.as_deref());
            self.sync_mechanisms();
            if let Some(binding) = campaign {
                self.game
                    .entities_mut()
                    .attach_campaign(self.campaign.attach(binding));
            }
            install_timer.step("game-reset");
            if let Some(prepared_items) = physical {
                self.install_physical_items(&loaded.level, prepared_items);
            }
            install_timer.step("physical-items");
            self.install_shared_layout(id, &loaded.entry.id);
            if loaded.prop_hunt.is_none() {
                self.install_checkpoint_presentation(checkpoint);
            }
            if matches!(intent, LoadIntent::Play) {
                self.game.set_app_state(AppState::Playing);
            }
            self.ready_frames = 0;
            self.ready_seconds = 0.0;
        }
        // Installing a new scene restores the authored initial fixture states.
        // push the run's live switch states again so a rebuild can never
        // silently turn a switched-off light back on. An unchanged state is a
        // comparison and no GPU work.
        let light_states = self.game.light_states();
        if !light_states.is_empty() {
            self.renderer.apply_light_toggles(&light_states);
        }
        self.apply_launch_overrides(intent, allow_spawn);
        if matches!(intent, LoadIntent::Play) && loaded.prop_hunt.is_none() {
            self.sample_item_triggers(true, Some(&loaded.entry.id));
        }
        self.presentation
            .installed(intent, id, self.trace.is_recording());
        // What the renderer actually installed is the renderer's own answer,
        // never an assumption that the current settings were applied: a commit
        // can deliver an older configuration (an install that started before a
        // newer selection). The state-driven reconciliation compares the
        // request with the renderer's real state and schedules what remains.
        log_prop_usage(self.renderer);
        self.track_retired_world();
        self.install_live_level(loaded, revision, intent);
        self.displayed_lease = Some(lease);
        self.ui_state.current_map = self
            .current_level
            .as_ref()
            .map(|world| world.display_name().to_owned());
        self.update_local_game_description();
        // The requested world has committed, so gameplay can leave the startup screen.
        self.startup = StartupPhase::Ready;
        self.load_source = None;
        self.load_phase = None;
        self.ui_state.clear_status();
        self.clear_loading_inputs(matches!(intent, LoadIntent::Graphics));
        self.game.reset_timing();
        self.ui_state.loading_step = ui::LOADING_STEPS;
        install_timer.step("finalize");
        self.trace.mark("game_installed", id);
        self.trace_world("world_committed");
        self.trace.record("ready", id, "");
        self.write_nav_debug(true);
    }
}
