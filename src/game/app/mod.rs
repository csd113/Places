//! Native game application: startup, window, loading, input and frame coordination.

mod actions;
mod audio_runtime;
mod authoring_trace;
mod auto_quality;
mod carry_runtime;
mod checkpoints;
mod commands;
mod console_input;
mod diagnostics;
mod elevator_cargo;
mod elevator_runtime;
mod events;
mod flashlight;
mod hands;
mod item_input;
mod item_runtime;
mod lan;
mod load_commit;
mod loading;
mod mannequin_bowling;
mod map_import;
mod menu;
mod present;
mod ragdoll_runtime;
mod startup;
mod tools;
mod video;
mod window;

use diagnostics::{
    apply_spawn_override, begin_player_trace, capture_frame_from_env, capture_path_from_env,
    capture_time_from_env, interact_overrides_from_env, log_effective_settings, log_package,
    log_prop_usage, log_ready_catalog, move_script_from_env, open_state_log, pause_requested,
    spawn_override_from_env, write_capture,
};
use load_commit::{LoadIntent, PendingCommit};
use menu::{apply_screen_request, new_ui_state};
use present::PresentationState;
use window::{DisplayConfirmation, configure_vsync, create_renderer, create_sdl_and_window};

use crate::engine::diagnostics::journal;
use crate::engine::entities::LevelTransition;
use crate::engine::entities::horde::SpawnRejection;
use crate::engine::package::world::PackageRevision;
use crate::engine::{level, loader, logging, perf, quality, render};
use crate::game::perf_overlay::PerfOverlay;
use crate::game::{self, bench, console, display, input, settings, ui, world_labels};

use std::cmp::Ordering;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use glam::Vec3;
use sdl3::event::{Event, WindowEvent};
use sdl3::keyboard::Keycode;
use sdl3::mouse::{MouseButton, MouseWheelDirection};
use sdl3::video::{Display, DisplayMode, FullscreenType, Window};
use sdl3::{EventPump, Sdl, VideoSubsystem};

use bench::Bench;
use display::{DisplayModeInfo, DisplayStatus};
use game::{AppState, CollisionWorld, Game};
use input::{InputHandler, MenuNavEvent, ScriptedHold, keycode_to_str, parse_move_script};
use render::{DrawableSize, GraphicsTransition, Renderer, Vertex};
use settings::{Settings, WindowMode};
use ui::{
    SettingsAction, SettingsPage, UiGeometryCache, UiState, activate_settings_item,
    activate_settings_row,
};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Where startup is in bringing up the first world.
///
/// Optional initial-world preparation precedes the ordinary menu. An empty
/// installation or a failed package reveals the usable menu without a world.
#[derive(Clone, Copy, PartialEq, Eq)]
enum StartupPhase {
    /// First world requested and not yet committed: menu hidden, input gated.
    Preparing,
    /// The ordinary menu experience applies, with or without a world.
    Ready,
}

/// The native loop keeps the displayed world live until a candidate commits.
#[expect(
    clippy::struct_excessive_bools,
    reason = "These independent window, input and display flags describe separate runtime states; folding them into enums would not simplify the frame loop."
)]
struct FrameLoop<'a> {
    editor_launch: Option<Command>,
    menu_background: Option<game::ui::menu_background::MenuBackground>,
    checkpoints: checkpoints::Session,
    campaign: crate::game::persistence::campaign::CampaignSave,
    diagnostic_tick: Instant,
    diagnostic_state: Option<AppState>,
    window: &'a mut Window,
    /// The SDL context, for the mouse-capture reconciliation.
    sdl: &'a Sdl,
    video_subsystem: &'a VideoSubsystem,
    event_pump: &'a mut EventPump,
    renderer: &'a mut Renderer,
    level_manager: &'a mut loader::LevelManager,
    game: &'a mut Game,
    bench: &'a mut Bench,
    input_handler: &'a mut InputHandler,
    settings: &'a mut Settings,
    ui_state: &'a mut UiState,
    perf_overlay: &'a mut PerfOverlay,
    console: console::Console,
    console_runtime: console::runtime::Runtime,
    flashlight: flashlight::Power,
    outcome: Option<(bool, String, String)>,
    message: Option<(String, Vec<String>)>,
    message_page: usize,
    subtitles: ui::Subtitles,
    items: item_runtime::Items,
    audio: audio_runtime::Audio,
    video: Option<video::Recording>,
    ui_cache: &'a mut UiGeometryCache,
    ui_scratch: &'a mut Vec<Vertex>,
    capture_path: &'a mut Option<PathBuf>,
    capture_at_frame: u64,
    /// `PLACES_CAPTURE_TIME`'s ready-world simulation second, when set; it
    /// takes precedence over the frame count.
    capture_at_seconds: Option<f32>,
    state_log: &'a mut Option<std::fs::File>,
    spawn_pos: &'a mut Vec3,
    spawn_yaw: &'a mut f32,
    /// The level definition currently uploaded to the renderer, kept so a live
    /// texture quality change can rebuild its GPU resources without
    /// re-reading the file and without touching the game's player state.
    current_level: &'a mut Option<std::sync::Arc<loader::LoadedLevel>>,
    /// What the windowing backend reports: actual window state, used by the
    /// Display screen and refreshed once per frame.
    display_status: &'a mut DisplayStatus,
    display_refresh_due: bool,
    display_confirmation: Option<DisplayConfirmation>,
    /// True on the frame a windowed size was just applied, so the size read
    /// back from the backend is not mistaken for a player resize.
    window_apply_in_flight: bool,
    /// Last `(window_w, window_h, drawable_w, drawable_h)` pair logged, so a
    /// HiDPI/backing-scale change is reported exactly once.
    last_logged_window: (u32, u32, u32, u32),
    /// True while the window has keyboard focus; a focused window is what
    /// allows relative mouse mode during gameplay. Starts assumed focused so a
    /// boot straight into `PLACES_LEVEL` captures as soon as Playing begins.
    window_focused: bool,
    /// Set when the active backend reported a fatal GPU error: the loop stops
    /// and `main` exits with this message.
    fatal_error: Option<String>,
    loader: loading::Loader,
    map_import: map_import::MapImport,
    multiplayer: game::multiplayer::LocalMultiplayer,
    load_intent: Option<LoadIntent>,
    elevator_arrival: Option<crate::game::travel::elevator::Arrival>,
    linked_arrival: Option<crate::engine::entities::logic::LinkedArrival>,
    elevator_cargo: crate::game::travel::cargo::Ledger,
    pending_commit: Option<PendingCommit>,
    /// Active-world ownership is independent of the worker's bounded LRU.
    displayed_lease: Option<loading::PreparedLease>,
    retired_worlds: std::collections::VecDeque<(String, loading::LifetimeProbe)>,
    load_source: Option<loading::Source>,
    /// Retains only the exact source/identity, never a second prepared world.
    retry_source: Option<loading::Source>,
    load_generation: u64,
    load_return_state: AppState,
    load_phase: Option<loading::Phase>,
    /// An explicitly requested startup map keeps input gated during preparation.
    /// The static menu goes directly to `Ready`.
    startup: StartupPhase,
    launch_overrides: bool,
    ready_frames: u64,
    presentation: PresentationState,
    trace: perf::loading::LoadTrace,
    actions: Option<actions::Actions>,
    /// The graphics request that most recently failed to apply.
    ///
    /// The player's selection stands (it is never rewritten to hide a failed
    /// transition); this only keeps the state-driven reconciliation from
    /// retrying the same request every frame. An explicit selection clears it.
    failed_graphics: Option<quality::GraphicsSpec>,
    auto_quality: auto_quality::State,
    /// The exact "Applying ..." hint currently owned by
    /// [`Self::refresh_graphics_status_hint`], so it is cleared only when it is
    /// still the message on screen.
    graphics_hint: Option<String>,
    /// `PLACES_NAV_DEBUG`'s directory, when set: a developer dump of the live
    /// navigation mesh and AI state is written there, from the real runtime
    /// data. Unset means no work at all.
    nav_debug_dir: Option<PathBuf>,
    /// Frames since the last AI state dump.
    nav_debug_age: u64,
    /// `PLACES_INTERACT`'s instance ids, dispatched one by one on the first
    /// Playing frame after a world commit. Empty in ordinary play.
    dev_interactions: Vec<String>,
    /// `PLACES_MOVE_SCRIPT`'s control holds, applied against the ready-world
    /// simulation seconds before the player update. Empty in ordinary play.
    move_script: Vec<ScriptedHold>,
    /// Simulation seconds accumulated since the world became ready, the clock
    /// `move_script` is scheduled against.
    ready_seconds: f32,
    /// One publication drives the displayed eye, listener and capture metadata.
    effective_camera: Option<(render::RenderCamera, bool)>,
    cinematic_token: Option<crate::engine::entities::cinematics::CinematicToken>,
}

impl FrameLoop<'_> {
    /// Open the menu without preparing a world unless a map was requested.
    fn start(&mut self, editor_error: Option<String>) {
        self.sync_auto_quality(true);
        if let Some(error) = editor_error {
            self.game.set_app_state(AppState::MainMenu);
            self.ui_state.set_status(error, true);
            self.mark_main_menu_ready();
        } else if let Some(entry) = initial_level(self.level_manager) {
            self.request_load(loading::Source::entry(entry), LoadIntent::Play);
        } else {
            self.mark_main_menu_ready();
        }
        self.run();
    }

    /// Runs frames until the game stops.
    fn run(&mut self) {
        while self.game.is_running() {
            self.frame();
        }
        self.stop_menu_background();
        self.stop_local_host();
        // An active guest quitting the app owes the same Leave as a menu exit.
        // Joins still in progress need cancellation, not a gameplay frame.
        self.stop_local_session(self.multiplayer.presence.peer.is_some());
        self.close_local_games();
        self.audio.system.clear_world();
        self.trace.record(
            "audio_shutdown",
            self.load_generation,
            &serde_json::to_string(&self.audio.system.stats()).unwrap_or_default(),
        );
        self.audio.finish();
        self.loader.shutdown();
        self.map_import.shutdown();
        if let Some(actions) = &mut self.actions {
            actions.shutdown();
        }
        self.trace
            .record("shutdown_requested", self.load_generation, "");
        // Release provisional receipt guards before draining queued writes.
        self.pending_commit = None;
        self.checkpoints.resume = None;
        while !self.poll_saves(true)
            || !self.loader.is_finished()
            || !self.map_import.is_finished()
            || !self.local_session_finished()
            || self
                .actions
                .as_ref()
                .is_some_and(|actions| !actions.is_finished())
            || !self.renderer.retire_startup_pipelines()
        {
            self.pump_events();
            if self.fatal_error.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(16));
                continue;
            }
            self.game.reset_timing();
            self.ui_state
                .set_status("Stopping level preparation...".to_string(), false);
            let (width, height) = self.window.size_in_pixels();
            let _drawable_size_changed = self
                .renderer
                .set_drawable_size(DrawableSize::new(width, height));
            self.renderer.render_scene(render::RenderCamera::new(
                *self.spawn_pos,
                *self.spawn_yaw,
                0.0,
                self.settings.fov_degrees,
            ));
            let vertices = self.ui_cache.get(
                AppState::MainMenu,
                self.ui_state,
                self.settings,
                self.display_status,
                APP_VERSION,
                DrawableSize::new(width, height),
            );
            self.renderer.render_ui(vertices);
            let _present_status = self.renderer.present(self.window);
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        if let Err(error) = self.campaign.finish() {
            self.fatal_error = Some(error);
        }
        if let Err(error) = self.loader.join_finished() {
            self.fatal_error = Some(error);
        }
        self.release_local_download_owners();
        if let Err(error) = self.map_import.join_finished() {
            self.fatal_error = Some(error);
        }
        if let Some(actions) = &mut self.actions
            && let Err(error) = actions.join_finished()
        {
            self.fatal_error = Some(error);
        }
        self.trace
            .record("shutdown_complete", self.load_generation, "");
    }

    /// One complete frame: input, simulation, render, present, telemetry.
    // one cohesive frame: input, update, draw
    fn frame(&mut self) {
        self.record_diagnostic_context();
        // A fatal GPU condition must stop the process through the normal
        // shutdown path instead of issuing more work on a lost device.
        if self.stop_on_fatal_renderer_error() {
            return;
        }
        // Frame boundary for the benchmark harness: everything from here to the
        // end of the buffer swap is one complete frame, swap included.
        let frame_begin = Instant::now();
        // The cadence baseline advances every loop, sampled or not: loading and
        // transition frames are excluded from the steady-state samples but must
        // not be charged to the next sample as one long interval.
        self.bench.begin_frame(frame_begin);
        self.game.update_timing();

        self.game.entities_mut().begin_script_frame();
        let _saves_idle = self.poll_saves(false);
        self.trace.record("event_pump", self.load_generation, "");
        self.pump_events();
        if !self.game.is_running() {
            return;
        }
        self.sync_gpu_timing(self.perf_overlay.is_visible());
        self.perf_overlay.update(self.game.delta_seconds());
        // After queued button-up events had the chance to sample the release,
        // also recover a lost release even if the pointer has not moved.
        if self.ui_state.volume_drag_active()
            && let Some(changed) = self
                .ui_state
                .recover_volume_drag(self.settings, self.event_pump.mouse_state().left())
        {
            self.complete_volume_drag(changed);
        }
        // Relative mouse mode follows the app state and window focus exactly;
        // the reconciliation is one per frame and only calls SDL on a change.
        self.sync_mouse_capture();

        if self.input_handler.quit_requested() {
            self.game.stop();
        }

        // Apply whatever the player changed in Settings before this frame
        // simulates or draws, then refresh what the windowing backend actually
        // did (a window change, a monitor move, a HiDPI backing-scale change).
        // Scripted changes follow the same transactions as player input,
        // including SDL window events and staged texture replacement.
        if self.bench.enabled()
            && self.load_intent.is_none()
            && self.current_level.is_some()
            && let Some(level) = self
                .bench
                .quality_cycle_at(self.ready_frames.saturating_add(1))
        {
            let _quality_changed = self.set_bench_quality(level);
        }
        if self.bench.enabled()
            && self.load_intent.is_none()
            && self.current_level.is_some()
            && let Some(change) = self
                .bench
                .graphics_cycle_at(self.ready_frames.saturating_add(1))
        {
            self.apply_bench_graphics_change(change);
        }
        if self.bench.enabled()
            && self.load_intent.is_none()
            && self.current_level.is_some()
            && let Some(action) = self
                .bench
                .window_cycle_at(self.ready_frames.saturating_add(1))
        {
            self.apply_window_action(action);
        }
        self.sync_auto_quality(false);
        self.apply_pending_settings();
        self.poll_local_multiplayer();
        self.advance_loading();
        self.poll_map_import();
        // Both staged texture uploads and shadow preparation can finish on any frame.
        self.refresh_graphics_status_hint();
        self.refresh_display_status();
        self.update_display_confirmation();
        self.reconcile_console();
        self.reconcile_local_chat();
        self.sync_menu_pointer();
        self.sync_mouse_capture();
        self.update_menu_background();
        if self.game.frame_count() == 1 {
            perf::startup_mark("input responsive");
        }

        if self.prop_hunt_active() {
            self.update_round_frame();
        } else {
            self.update_ordinary_world();
        }
        self.publish_frame_camera();
        self.update_audio_mix();
        self.update_game_audio();
        self.write_nav_debug(false);
        if self.gameplay_active() {
            self.subtitles.tick(self.game.delta_seconds());
        }
        let frame_update_done = Instant::now();
        self.render_and_present(frame_begin, frame_update_done);
    }

    /// Round authority advances before input, including while a menu owns
    /// local focus. No local world script, pickup, clock or cheat can dispatch
    /// a second action for the same press or alter the host's playing field.
    fn update_round_frame(&mut self) {
        self.prop_hunt_tick();
        if !self.prop_hunt_active() {
            return;
        }
        self.items.input.invalidate();
        self.items.target = None;
        self.renderer.set_visual_style(
            self.effective_presentation().visual_style.shader_value(),
            self.ready_seconds,
        );
        if self.gameplay_active() && !self.prop_hunt_locked() {
            self.game.walk_round(
                self.input_handler.state_mut(),
                self.settings,
                &mut self.items.world,
            );
        } else {
            self.input_handler.clear_gameplay_inputs();
            let _pressed = self.game.take_interact_press();
        }
        self.prop_hunt_sync();
        if self.game.take_interact_press() && self.gameplay_active() && !self.prop_hunt_locked() {
            let _consumed = self.prop_hunt_use();
        }
        if !self.prop_hunt_active() {
            return;
        }
        self.log_player_state();
        self.sync_local_avatar(self.visual_delta_seconds());
        self.sync_shared_world();
        self.advance_weather();
        self.renderer
            .update_water_player(self.game.player_position, self.game.feet_y());
        let _stats = self.renderer.update_dynamic(self.visual_delta_seconds());
        self.renderer.sync_characters();
    }

    fn update_ordinary_world(&mut self) {
        self.subtitles.synchronize_conversation(self.game);
        self.update_simulation_frame();
        self.reconcile_gameplay_reset();
        self.dispatch_remote_horde_actions();
        self.log_player_state();
        self.reconcile_cinematic_input();
        self.publish_frame_camera();
        // One press is one interaction: consume the edge the movement update
        // latched, resolve the object under the crosshair and run its
        // map-authored actions. `window_focused` gates the key the same way it
        // gates relative mouse mode.
        self.dispatch_player_interactions();
        self.advance_pistol();
        self.dispatch_dev_interactions();
        self.game.start_interaction_doors();
        self.reconcile_cinematic_input();
        self.reconcile_gameplay_reset();
        // Door leaves follow the gameplay state: the drawn slab and the
        // physical collider read the same angle, so a door can never stop the
        // player where it is not drawn.
        self.sync_mechanisms();
        // Send changed circuit states to the renderer so source power and
        // fixture emission follow the same gameplay frame.
        let guest_fixtures = self.shared_role() == Some(game::multiplayer::Role::Guest);
        if !guest_fixtures {
            self.sync_fixture_state();
        }
        // The entity runtime's spawn/despawn/move/material/audio commands are
        // applied before this frame draws, so a spawn requested by a trigger
        // or interaction is visible on the frame it happened.
        self.apply_live_scene_commands();
        if guest_fixtures {
            self.sync_fixture_state();
        }
        self.reconcile_cinematic_input();
        // Publish dynamic transforms once per frame.
        self.update_world_presentation();
    }

    /// Shared clock gate keeps the camera, NPCs and physical world running together.
    fn update_simulation_frame(&mut self) {
        if self.load_intent.is_some() && self.game.app_state() == AppState::Playing {
            self.game.set_app_state(AppState::Paused);
            self.clear_loading_inputs(matches!(self.load_intent, Some(LoadIntent::Graphics)));
            self.game.reset_timing();
        }
        // Update player movement (only active during AppState::Playing)
        if self.load_intent.is_none()
            && self.current_level.is_some()
            && let Some(delta) = self.bench.fixed_delta_seconds()
        {
            self.game.set_benchmark_simulation_delta(delta);
        }
        if !self.simulation_active() {
            self.game.reset_timing();
        }
        self.renderer.set_visual_style(
            self.effective_presentation().visual_style.shader_value(),
            self.ready_seconds,
        );
        let _clock_updated = self
            .game
            .set_world_time_scale(self.items.world.simulation_state().time_scale);
        self.update_local_horde_role();
        let replica = self.shared_role() == Some(game::multiplayer::Role::Guest)
            && !self.game.entities().has_horde()
            && self.shared_live_member().is_some_and(|member| {
                self.multiplayer
                    .session
                    .as_ref()
                    .and_then(game::multiplayer::Session::peer_visit)
                    .is_some_and(|visit| visit.is_here(member))
            });
        self.game.set_replica_mechanisms(replica);
        if !self.console.is_open() || self.hosted_horde_clock_active() {
            self.update_player_input();
        }
        if self.lan_world_active()
            && matches!(
                self.game.app_state(),
                AppState::Paused | AppState::PauseSettings
            )
            && self.local_horde_role() != Some(game::multiplayer::Role::Host)
        {
            self.ready_seconds = (self.ready_seconds + self.game.sim_delta_seconds()).min(1.0e6);
            self.game.update_paused_world(&self.items.world);
        }
    }

    fn reconcile_gameplay_reset(&mut self) {
        self.reconcile_gameplay_reset_with_layout(false);
    }

    fn reconcile_gameplay_reset_with_layout(&mut self, restore_horde_layout: bool) {
        let held = self.items.world.held();
        self.console_runtime.reconcile_player_reset(
            self.game,
            self.renderer,
            &mut self.items.world,
        );
        if held != self.items.world.held() {
            self.items.input.invalidate();
            self.items.target = None;
        }
        if self.reconcile_audio_reset() {
            self.checkpoints.pending = None;
            self.checkpoints.request = None;
            self.checkpoints.last_requested = None;
            self.items
                .pistol
                .reset(self.renderer, &mut self.items.world);
            if !restore_horde_layout && self.game.barricades.has_boards() {
                self.synchronize_physical_player();
                if let Err(problem) = self
                    .game
                    .barricades
                    .reset(&mut self.items.world, self.renderer)
                {
                    self.reload_blocked_barricades(&problem);
                    return;
                }
            }
            self.clear_mannequin_pins();
            self.reset_carry_assemblies();
            if restore_horde_layout && self.fatal_error.is_some() {
                return;
            }
            if restore_horde_layout
                && let Err(problem) = self
                    .game
                    .reset_horde_physics(&mut self.items.world, self.renderer)
            {
                self.reload_blocked_barricades(&problem);
                return;
            }
            self.flashlight = flashlight::Power::Off;
            self.outcome = None;
            self.message = None;
            self.subtitles.clear();
            self.subtitles.guidance_requested = None;
            self.update_item_triggers(true);
        }
    }

    fn reload_blocked_barricades(&mut self, problem: &str) {
        crate::engine::logging::warn(format!(
            "Zombie Horde reset will reload the level: {problem}"
        ));
        let source = self.current_level.as_ref().map(|loaded| {
            self.checkpoints.live_revision.as_ref().map_or_else(
                || loading::Source::retained(loaded.clone()),
                |revision| loading::Source::exact(loaded.entry.clone(), revision.clone()),
            )
        });
        self.unload_world_for_menu();
        self.checkpoints.resume = None;
        self.startup = StartupPhase::Ready;
        self.game.set_app_state(AppState::MainMenu);
        if let Some(restart) = source {
            self.request_load(restart, LoadIntent::Play);
        } else {
            self.ui_state
                .set_status(format!("Zombie Horde run could not reset: {problem}"), true);
        }
    }

    fn gameplay_controls_blocked(&self) -> bool {
        self.prop_hunt_locked()
            || (self.game.health_settings().enabled && self.game.player_health().is_dead())
            || self.cinematic_controls_blocked()
    }

    fn cinematic_controls_blocked(&self) -> bool {
        self.game.cinematic_owns_controls()
            || self
                .effective_camera
                .is_some_and(|(_, cinematic)| cinematic)
    }

    fn simulation_active(&self) -> bool {
        (self.playing_world_active() && (self.window_focused || self.hosting_guest_here()))
            || self.hosted_horde_clock_active()
            || (self.lan_world_active()
                && matches!(
                    self.game.app_state(),
                    AppState::Paused | AppState::PauseSettings
                ))
    }

    /// True while both peers have an active local session and this client is
    /// on the shared level. A pause is local input suspension only.
    fn lan_world_active(&self) -> bool {
        self.multiplayer.presence.peer.is_some()
            && self.load_intent.is_none()
            && (self.multiplayer.host.is_some()
                || self.multiplayer.session.as_ref().is_some_and(|session| {
                    session.role() == crate::game::multiplayer::Role::Guest && !session.stopping()
                }))
    }

    /// A connected guest on this level still needs the host's clock after focus loss.
    fn hosting_guest_here(&self) -> bool {
        self.multiplayer.host.is_some()
            && self.multiplayer.presence.peer.is_some()
            && self.shared_live_member().is_some_and(|member| {
                self.multiplayer.world.delivery.guest.as_deref() == Some(member)
            })
    }

    fn gameplay_active(&self) -> bool {
        self.window_focused && self.playing_world_active()
    }

    fn playing_world_active(&self) -> bool {
        self.outcome.is_none()
            && self.message.is_none()
            && !self.ui_state.status_is_error
            && !self.console.is_open()
            && self.load_intent.is_none()
            && self.game.app_state() == AppState::Playing
    }

    /// Stops the frame loop when the active backend hit a fatal GPU error.
    ///
    /// The backend reported the error itself (once); this only ends the
    /// process through the ordinary shutdown path and keeps the message for
    /// `main` to exit with.
    fn stop_on_fatal_renderer_error(&mut self) -> bool {
        let Some(error) = self.renderer.fatal_error().map(str::to_string) else {
            return false;
        };
        self.fatal_error = Some(error);
        self.game.stop();
        true
    }
}

/// Boots SDL, logs resolved paths, loads the
/// persisted settings (with any startup overrides) and creates the window.
fn bootstrap() -> Result<(Sdl, VideoSubsystem, Window, Settings, Bench), String> {
    log_package()?;
    perf::startup_mark("package root");
    // The app identifier is what X11/Wayland use to associate the window with
    // Places; it must be set before `sdl3::init()`.
    sdl3::set_app_metadata(
        Some("Places"),
        Some(APP_VERSION),
        Some("io.github.csd113.places"),
    )
    .map_err(|error| format!("Failed to set app metadata: {error}"))?;

    // The benchmark harness is parsed first because `PLACES_VSYNC` is its
    // switch and has to be folded into the settings before the swap interval is
    // configured.
    let bench = Bench::new();
    let mut settings = Settings::load_or_default()?;
    settings.apply_startup_overrides(bench.vsync_override());
    settings.ensure_saved()?;
    log_effective_settings(&settings);
    perf::startup_mark("settings");

    let (sdl_context, video_subsystem, window) = create_sdl_and_window(&mut settings)?;
    perf::startup_mark("window");
    // Boot applies every setting explicitly (window, swap interval, renderer),
    // so no pending work is owed after it.
    let _cleared_pending_apply = settings.take_pending_apply();
    Ok((sdl_context, video_subsystem, window, settings, bench))
}

/// An installed map only bypasses the menu when explicitly requested.
fn initial_level(level_manager: &loader::LevelManager) -> Option<loader::LevelEntry> {
    let requested = std::env::var("PLACES_LEVEL").ok()?;
    let name = requested.trim();
    if name.is_empty() {
        return None;
    }
    let entries = level_manager.entries();
    let entry = entries.iter().find(|entry| entry.id == name).or_else(|| {
        entries
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
    });
    if entry.is_none() {
        logging::warn(
            "Requested map is not installed. Open Explore to choose or import a .placesmap.",
        );
    }
    entry.cloned()
}

#[expect(clippy::print_stdout, reason = "explicit path/import CLI output")]
fn dispatch_paths_cli(args: &[String]) -> Result<bool, String> {
    if args.first().is_some_and(|arg| arg == "--paths") {
        if args.len() != 1 {
            return Err("Usage: places --paths".into());
        }
        let user = crate::engine::paths::user()?;
        println!(
            "{}",
            serde_json::json!({
                "assets": crate::engine::paths::assets()?, "data": user.data,
                "config": user.config, "cache": user.cache, "settings": user.settings(),
                "levels": user.levels(), "import": user.imports(), "projects": user.projects(),
                "saves": user.saves()
            })
        );
        return Ok(true);
    }
    if args.first().is_some_and(|arg| arg == "--import") {
        let [_, source] = args else {
            return Err("Usage: places --import <file.placesmap|file.zip>".into());
        };
        let mut manager = loader::LevelManager::new()?;
        let path = Path::new(source);
        if loader::is_map_zip(path) {
            println!("{}", manager.import_zip(path)?);
            return Ok(true);
        }
        let import = manager.import_file(path)?;
        println!(
            "{}\t{}\t{}",
            import.entry.id,
            import.entry.path.display(),
            import.outcome.label()
        );
        return Ok(true);
    }
    Ok(false)
}

/// Headless player CLI: `places --list-levels` prints what discovery found and
/// exits before any window is created.
///
/// One tab-separated row per playable entry: level id, source (`bundled`,
/// `installed`) and package path.
/// Includes internal project members hidden by `menu_entry_only`, so diagnostic
/// selection and complete installed membership can be checked without a display
/// or GPU. Returns true when the flag was handled.
// Startup CLI output has no logger to route through.
#[expect(
    clippy::print_stdout,
    reason = "Startup CLI output has no logger to route through."
)]
fn dispatch_list_levels_cli(args: &[String]) -> Result<bool, String> {
    if !args.iter().any(|argument| argument == "--list-levels") {
        return Ok(false);
    }
    let manager = loader::LevelManager::new()?;
    for entry in manager.entries() {
        println!(
            "{}\t{}\t{}",
            entry.id,
            entry.source_type.label(),
            entry.path.display()
        );
    }
    Ok(true)
}

/// Runs the Places player: window, renderer, discovery, loading and the frame loop.
///
/// Native arguments select installed-level discovery before opening a window.
/// Legacy source geometry commands are dispatched by the executable entry point.
///
/// # Errors
/// Returns an error when the input is malformed, out of bounds or unsupported.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    if super::movement_probe::dispatch_debug(args)? {
        return Ok(());
    }
    let mut startup_timer = perf::loading::StageTimer::new("pretrace");
    let preparation = crate::engine::assets::validate_installation()
        .and_then(|()| crate::engine::paths::initialize_user().map(|_| ()));
    startup_timer.step("installation-and-paths");
    if let Err(message) = preparation {
        if args.is_empty() {
            journal::show_notice("Places could not start", &message);
        }
        return Err(message.into());
    }
    if dispatch_paths_cli(args)? || dispatch_list_levels_cli(args)? {
        return Ok(());
    }
    let interrupted = journal::start();
    startup_timer.step("journal");
    let result = run_desktop(interrupted);
    let error = result.as_ref().err().map(ToString::to_string);
    if let Some(message) = error.as_deref() {
        journal::show_notice("Places could not continue", message);
    }
    journal::finish(error.as_deref());
    result
}

fn run_desktop(mut interrupted: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut editor_error = None;
    // Returning from run_player joins workers and drops the window, audio and
    // renderer before the editor claims them. A failed launch gets a fresh menu.
    while let Some(mut command) = run_player(interrupted, editor_error.take())? {
        match launch_editor(&mut command) {
            Ok(()) => break,
            Err(error) => {
                interrupted = false;
                editor_error = Some(format!("Could not open the level editor: {error}"));
            }
        }
    }
    Ok(())
}

fn launch_editor(command: &mut Command) -> Result<(), String> {
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    // Process creation can succeed even if the editor fails to load its
    // libraries or initialize the device. Bound the wait before handing off.
    let result = child
        .stdout
        .take()
        .ok_or_else(|| "No startup pipe.".to_owned())
        .and_then(editor_ready);
    if result.is_err() {
        // A failed or stuck bootstrap has no document yet. Retire that child
        // before the restored menu can launch another one.
        let _stopped = child.kill();
        let _status = child.wait().map_err(|error| error.to_string())?;
    }
    result
}

fn editor_ready(mut stdout: std::process::ChildStdout) -> Result<(), String> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let _reader = std::thread::Builder::new()
        .name("editor-startup".into())
        .spawn(move || {
            let mut signal = [0; 6];
            if stdout.read_exact(&mut signal).is_ok() && &signal == b"ready\n" {
                let _sent = sender.send(());
            }
        })
        .map_err(|error| error.to_string())?;
    receiver
        .recv_timeout(std::time::Duration::from_secs(60))
        .map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Disconnected => {
                "Editor startup failed. Check the installation and graphics driver.".to_owned()
            }
            std::sync::mpsc::RecvTimeoutError::Timeout => {
                "The editor did not finish starting within one minute.".to_owned()
            }
        })
}

fn editor_owned_player() -> bool {
    std::env::var("PLACES_EDITOR_PLAY").as_deref() == Ok("1")
        && std::env::var_os("PLACES_LEVEL").is_some()
}

fn native_inputs(
    sdl: &Sdl,
    window: &Window,
) -> Result<(EventPump, Option<actions::Actions>), String> {
    let pump = sdl
        .event_pump()
        .map_err(|error| format!("Failed to init event pump: {error}"))?;
    let action_events = sdl.event().map_err(|error| error.to_string())?;
    if editor_owned_player() {
        // The isolated editor player owns a private stdin pipe. A closed
        // writer means Stop or a closed editor, including during startup.
        let events = action_events.event_sender();
        let _monitor = std::thread::Builder::new()
            .name("places-editor-lifetime".into())
            .spawn(move || {
                let _closed = std::io::stdin().read_exact(&mut [0_u8]);
                let _quit = events.push_event(sdl3::event::Event::Quit { timestamp: 0 });
            })
            .map_err(|error| format!("Could not monitor the editor: {error}"))?;
    }
    actions::Actions::from_env(&action_events, window.id()).map(|actions| (pump, actions))
}

#[expect(
    clippy::too_many_lines,
    reason = "The player constructor initializes the frame loop once; splitting it would separate fields from their ownership setup."
)]
fn run_player(
    interrupted: bool,
    editor_error: Option<String>,
) -> Result<Option<Command>, Box<dyn std::error::Error>> {
    let mut trace = begin_player_trace();
    let (sdl_context, video_subsystem, mut window, mut settings, mut bench) = bootstrap()?;
    journal::previous_session_notice(interrupted);
    let menu_background = std::env::var_os("PLACES_LEVEL")
        .is_none()
        .then(game::ui::menu_background::MenuBackground::preload_poster);

    let Some(mut started) =
        startup::start(&sdl_context, &mut window, &settings, &mut bench, &mut trace)?
    else {
        return Ok(None);
    };
    let mut level_manager = started.ready.manager;
    let mut ui_state = started.ready.ui;
    log_ready_catalog(&level_manager);
    let mut timing = perf::loading::StageTimer::new("player-bootstrap");
    let mut input_handler = InputHandler::new();
    let (mut spawn_pos, mut spawn_yaw) = (Vec3::ZERO, 0.0_f32);
    let mut game = Game::new(spawn_pos, spawn_yaw, CollisionWorld::default());
    let mut current_level = None;
    let mut display_status = DisplayStatus::default();

    // `PLACES_STATE_LOG=file.csv` records `frame,x,y,z,yaw,pitch` while the
    // game runs, so control and movement checks can assert real input results
    // from a running build instead of inferring them from screenshots.
    let mut state_log = open_state_log();

    if editor_error.is_none() {
        apply_screen_request(&mut game, &mut ui_state);
    }
    let mut perf_overlay = PerfOverlay::new();
    let mut ui_cache = UiGeometryCache::new();
    let mut ui_scratch: Vec<Vertex> = Vec::new();

    let audio = audio_runtime::Audio::new(started.ready.audio, &sdl_context);
    timing.step("audio");
    let mut frame_loop = FrameLoop {
        editor_launch: None,
        menu_background,
        checkpoints: checkpoints::Session::default(),
        campaign: crate::game::persistence::campaign::CampaignSave::default(),
        diagnostic_tick: Instant::now(),
        diagnostic_state: None,
        window: &mut window,
        sdl: &sdl_context,
        video_subsystem: &video_subsystem,
        event_pump: &mut started.event_pump,
        renderer: &mut started.renderer,
        level_manager: &mut level_manager,
        game: &mut game,
        bench: &mut bench,
        input_handler: &mut input_handler,
        settings: &mut settings,
        ui_state: &mut ui_state,
        perf_overlay: &mut perf_overlay,
        console: console::Console::default(),
        console_runtime: console::runtime::Runtime::default(),
        flashlight: flashlight::Power::Off,
        outcome: None,
        message: None,
        message_page: 0,
        subtitles: ui::Subtitles::default(),
        items: item_runtime::Items::new(),
        audio,
        video: video::Recording::from_env(),
        ui_cache: &mut ui_cache,
        ui_scratch: &mut ui_scratch,
        capture_path: &mut capture_path_from_env(),
        capture_at_frame: capture_frame_from_env(),
        capture_at_seconds: capture_time_from_env(),
        state_log: &mut state_log,
        spawn_pos: &mut spawn_pos,
        spawn_yaw: &mut spawn_yaw,
        current_level: &mut current_level,
        display_status: &mut display_status,
        display_refresh_due: true,
        display_confirmation: None,
        window_apply_in_flight: false,
        last_logged_window: (0, 0, 0, 0),
        window_focused: true,
        fatal_error: None,
        loader: started.loader,
        map_import: map_import::MapImport::default(),
        multiplayer: game::multiplayer::LocalMultiplayer::new(),
        load_intent: None,
        elevator_arrival: None,
        linked_arrival: None,
        elevator_cargo: crate::game::travel::cargo::Ledger::default(),
        pending_commit: None,
        displayed_lease: None,
        retired_worlds: std::collections::VecDeque::new(),
        load_source: None,
        retry_source: None,
        load_generation: 0,
        load_return_state: AppState::MainMenu,
        load_phase: None,
        startup: StartupPhase::Preparing,
        launch_overrides: true,
        ready_frames: 0,
        presentation: PresentationState::default(),
        trace,
        actions: started.actions,
        failed_graphics: None,
        auto_quality: auto_quality::State::Off,
        graphics_hint: None,
        nav_debug_dir: std::env::var_os("PLACES_NAV_DEBUG").map(PathBuf::from),
        nav_debug_age: 0,
        dev_interactions: interact_overrides_from_env(),
        move_script: move_script_from_env(),
        ready_seconds: 0.0,
        effective_camera: None,
        cinematic_token: None,
    };
    frame_loop.start(editor_error);
    let launch = frame_loop.editor_launch.take();
    finish_player(frame_loop.fatal_error.take(), &mut bench)?;
    Ok(launch)
}

fn finish_player(
    error: Option<String>,
    bench: &mut bench::Bench,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(problem) = error {
        return Err(problem.into());
    }
    if bench.enabled() {
        bench.finish();
    }
    Ok(())
}
