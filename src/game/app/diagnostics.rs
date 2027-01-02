//! Explicit acceptance actions, frame snapshots and benchmark instrumentation.

use super::{
    AppState, Event, FrameLoop, Game, Instant, Path, PathBuf, Renderer, ScriptedHold, Settings,
    StartupPhase, Vec3, WindowEvent, actions, bench, display, game, level, loader, loading,
    logging, parse_move_script, perf, quality,
};
use std::io::Write;

/// How often `PLACES_STATE_LOG` records the player state, in frames.
const STATE_LOG_INTERVAL: u64 = 5;

/// Logs the loaded models, world geometry and draw counts.
///
/// Developer telemetry: only printed when `PLACES_VERBOSE` is set.
// Startup CLI output that has no logger to route through.
#[expect(
    clippy::print_stdout,
    reason = "Startup CLI output that has no logger to route through."
)]
pub(super) fn log_prop_usage(renderer: &Renderer) {
    if !logging::verbose() {
        return;
    }
    let stats = renderer.prop_asset_stats();
    println!(
        "[props] {} models cached ({} failed), {} triangles, {} KiB of textures, {} draw call(s)",
        stats.models_loaded,
        stats.models_failed,
        stats.triangles,
        stats.texture_bytes / 1024,
        renderer.prop_draw_count()
    );
    let level = renderer.level_stats();
    let batches = renderer.static_batch_family_breakdown();
    println!(
        "[level] {} static vertices, {} prop vertices, {} prop draw call(s), built in {:.1} ms \
         (placement {:.1} + props {:.1} + surfaces {:.1})",
        level.static_vertices,
        level.prop_vertices,
        level.prop_draws,
        level.build_millis,
        level.placement_millis,
        level.props_millis,
        level.surfaces_millis
    );
    println!(
        "[spatial] {} static batch(es) (floor {} / ceiling {} / wall {} / light {} / prop box {} / decal {}), {} prop batch(es)",
        renderer.static_batch_count(),
        batches[0],
        batches[1],
        batches[2],
        batches[3],
        batches[4],
        batches[5],
        level.prop_draws
    );
    log_dynamic_scene(renderer);
}

/// Logs the neutral dynamic scene's size.
///
/// Printed at startup and after every level switch, so the demonstration
/// objects a level spawns (and the previous level's objects being cleared) are
/// visible in the developer telemetry.
// Startup CLI output that has no logger to route through.
#[expect(
    clippy::print_stdout,
    reason = "Startup CLI output that has no logger to route through."
)]
fn log_dynamic_scene(renderer: &Renderer) {
    if !logging::verbose() {
        return;
    }
    let (doors, doors_drawn) = renderer.door_render_counts();
    println!(
        "[dynamic] {} object(s): {} draw call(s), {} vertices in the moving scene, doors: {doors_drawn}/{doors}",
        renderer.dynamic_scene().len(),
        renderer.dynamic_scene().draw_count(),
        renderer.dynamic_scene().vertex_count()
    );
}

/// Parses `PLACES_SPAWN` overrides: `x,z,yaw_degrees` keeps the default eye
/// height above the local floor, `x,y,z,yaw_degrees` sets the eye explicitly.
/// Invalid input is ignored.
///
/// The three-number form returns `NAN` for Y, which the caller resolves against
/// the level's walkable floor (so the override works in elevated rooms too).
fn parse_spawn_override(value: &str) -> Option<[f32; 4]> {
    let parts: Vec<f32> = value
        .split(',')
        .map(|part| part.trim().parse::<f32>().ok())
        .collect::<Option<Vec<f32>>>()?;
    if !parts.iter().all(|number| number.is_finite()) {
        return None;
    }
    match parts.as_slice() {
        [x, z, yaw] => Some([*x, f32::NAN, *z, *yaw]),
        [x, y, z, yaw] => Some([*x, *y, *z, *yaw]),
        _ => None,
    }
}

/// Logs the same paths used by all resource and storage consumers.
pub(super) fn log_package() -> Result<(), String> {
    let assets = crate::engine::paths::assets()?;
    let user = crate::engine::paths::user()?;
    logging::event(format!(
        "[paths] assets={} data={} config={} cache={} import={} projects={}",
        assets.display(),
        user.data.display(),
        user.config.display(),
        user.cache.display(),
        user.imports().display(),
        user.projects().display()
    ));
    Ok(())
}

/// Logs one startup line for the asset catalog: how many logical assets it
/// declares and which environment themes organize them. Lookup itself is
/// resolved once per level load, never per frame.
///
/// Developer telemetry: only printed when `PLACES_VERBOSE` is set.
fn log_asset_catalog(level_manager: &loader::LevelManager) {
    if !logging::verbose() {
        return;
    }
    let catalog = level_manager.prop_catalog();
    let themes: Vec<&str> = catalog
        .themes()
        .iter()
        .map(|theme| theme.id.as_str())
        .collect();
    let available_themes = if themes.is_empty() {
        "(none)".to_string()
    } else {
        themes.join(", ")
    };
    logging::info(format!(
        "[assets] {} placeable asset(s) of {} catalog entries; themes: {available_themes}",
        catalog.len(),
        catalog.assets().len()
    ));
}

/// The one-shot framebuffer capture path from `PLACES_CAPTURE`, if set.
pub(super) fn capture_path_from_env() -> Option<PathBuf> {
    std::env::var("PLACES_CAPTURE")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The frame `PLACES_CAPTURE` should be taken on, 1-based.
///
/// The default is the first rendered frame, which is what every existing
/// capture does. `PLACES_CAPTURE_FRAME=n` waits for frame `n` first, so a
/// capture can show something that changes over time (the washer-drum
/// demonstration turns as the frame loop runs) without a second launch.
pub(super) fn capture_frame_from_env() -> u64 {
    std::env::var("PLACES_CAPTURE_FRAME")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|frame| *frame > 0)
        .unwrap_or(0)
}

/// The ready-world simulation second `PLACES_CAPTURE` should be taken on.
///
/// `PLACES_CAPTURE_TIME=seconds` waits for the first ready frame at or after
/// that accumulated simulation time, exactly like `PLACES_CAPTURE_FRAME` but
/// frame-rate independent, so a scripted capture shows the same in-world
/// moment on a 55 fps and a 120 fps run.
pub(super) fn capture_time_from_env() -> Option<f32> {
    std::env::var("PLACES_CAPTURE_TIME")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// The `PLACES_INTERACT` developer overrides: authored instance ids whose
/// interaction is dispatched once each, on the first Playing frame of a
/// committed world. It exists so a capture run can drive a switch without
/// input scripting; ordinary play never sets it.
pub(super) fn interact_overrides_from_env() -> Vec<String> {
    std::env::var("PLACES_INTERACT")
        .ok()
        .map_or_default(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string)
                .collect()
        })
}

/// The `PLACES_MOVE_SCRIPT` developer override: held controls for a run.
///
/// Entries are `control@first-last` in ready-world simulation seconds
/// (inclusive) and are applied without touching gameplay state, so a capture
/// run can drive the player through a real jump or pool crossing. Unknown or
/// malformed entries are rejected with one message; ordinary play never sets
/// the variable.
pub(super) fn move_script_from_env() -> Vec<ScriptedHold> {
    let Some(value) = std::env::var("PLACES_MOVE_SCRIPT").ok() else {
        return Vec::new();
    };
    let (script, rejected) = parse_move_script(&value);
    if !rejected.is_empty() {
        crate::engine::logging::warn(format!(
            "PLACES_MOVE_SCRIPT: ignored {} malformed entr{}: {}",
            rejected.len(),
            if rejected.len() == 1 { "y" } else { "ies" },
            rejected.join(", ")
        ));
    }
    script
}

/// The parsed `PLACES_SPAWN` override, if set.
pub(super) fn spawn_override_from_env() -> Option<[f32; 4]> {
    std::env::var("PLACES_SPAWN")
        .ok()
        .and_then(|value| parse_spawn_override(&value))
}

/// Opens the `PLACES_STATE_LOG` CSV file, reporting why it cannot be used.
// Startup CLI output that has no logger to route through.
#[expect(
    clippy::print_stderr,
    reason = "Startup CLI output that has no logger to route through."
)]
pub(super) fn open_state_log() -> Option<std::fs::File> {
    let path = std::env::var("PLACES_STATE_LOG")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| eprintln!("PLACES_STATE_LOG: cannot open {path}: {error}"))
        .ok()
}

/// Applies a `PLACES_SPAWN` override.
///
/// A three-number override keeps the standard eye height above the local floor;
/// a four-number one sets the eye explicitly for a shot.
pub(super) fn apply_spawn_override(
    game: &mut Game,
    spawn_pos: &mut Vec3,
    spawn_yaw: &mut f32,
    spawn: [f32; 4],
) {
    let [x, y, z, yaw] = spawn;
    let eye_y = if y.is_finite() {
        y
    } else {
        game::spawn_eye_y(&game.floor, x, z)
    };
    *spawn_pos = Vec3::new(x, eye_y, z);
    *spawn_yaw = yaw.to_radians();
    game.reset_spawn_point(*spawn_pos, *spawn_yaw);
}

/// True when `PLACES_PAUSE` asks for the pause menu on the first frame.
pub(super) fn pause_requested() -> bool {
    std::env::var("PLACES_PAUSE").is_ok_and(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "off"
        )
    })
}

/// Renders one frame of the running level to `path` as a PNG.
///
/// The `PLACES_CAPTURE=frame.png` developer path captures rendered pixels
/// directly for reproducible visual checks.
// CLI output that has no logger to route through.
#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "CLI output that has no logger to route through."
)]
pub(super) fn write_capture(renderer: &mut Renderer, path: &Path) {
    match renderer.capture_default_framebuffer() {
        Ok(image) => match loader::encode_png(&image) {
            Ok(bytes) => match std::fs::write(path, bytes) {
                Ok(()) => println!("PLACES_CAPTURE: wrote {}", path.display()),
                Err(error) => {
                    eprintln!("PLACES_CAPTURE: cannot write {}: {error}", path.display());
                }
            },
            Err(error) => eprintln!("PLACES_CAPTURE: {error}"),
        },
        Err(error) => eprintln!("PLACES_CAPTURE: {error}"),
    }
}

impl FrameLoop<'_> {
    pub(super) fn record_diagnostic_context(&mut self) {
        let state = self.game.app_state();
        let state_changed = self.diagnostic_state != Some(state);
        if !state_changed && self.diagnostic_tick.elapsed() < std::time::Duration::from_secs(15) {
            return;
        }
        self.diagnostic_state = Some(state);
        self.diagnostic_tick = Instant::now();
        if self.trace.is_recording() {
            self.trace_world("runtime_context");
        } else {
            self.record_journal_context("runtime_context", state);
        }
    }

    fn record_journal_context(&mut self, event: &str, state: AppState) {
        // The journal keeps 4 KiB per record. Keep the relevant identity
        // and settings visible even when a world has thousands of actors.
        // Recovery records are paired with the request's full failure detail.
        let (renderer_level, renderer_quality, renderer_lighting) =
            self.renderer.installed_identity();
        let detail = serde_json::json!({
            "snapshot_scope": if event == "runtime_context" { "periodic_journal" } else { "event_journal" },
            "requested_level_id": self.load_source.as_ref().map(loading::Source::level_id),
            "self_shadows": self.settings.real_character_self_shadows,
            "state": format!("{state:?}"),
            "frame": self.game.frame_count(),
            "current_level_id": self.current_level.as_ref().map(|loaded| loaded.level.id.as_str()),
            "renderer_level_id": renderer_level,
            "player_position": self.game.player_position.to_array(),
            "physics": {"held": self.items.world.held()},
            "quality": self.settings.quality_level().name(),
            "lighting": self.settings.lighting_quality().name(),
            "renderer_textures": renderer_quality.name(), "renderer_scale": self.renderer.graphics_applied().scale.percent(),
            "renderer_lighting": renderer_lighting.name(),
            "gpu_timing": format!("{:?}", self.renderer.gpu_timing()),
            "window_focused": self.window_focused,
            "transition_frozen": self.renderer.transition_frozen(),
            "loading_step": self.ui_state.loading_step,
            "rss_bytes": perf::process_resident_bytes(),
        });
        self.trace
            .record(event, self.load_generation, &detail.to_string());
    }

    /// Applies this ready-world frame's `PLACES_MOVE_SCRIPT` holds, if any.
    ///
    /// The script drives the player through real held controls with real press
    /// edges, in the ordinary input state, so a capture run can record a jump
    /// or a pool crossing without touching gameplay state; it is empty in
    /// ordinary play. Scheduling is by accumulated simulation seconds, so the
    /// same script produces the same in-world sequence at any frame rate.
    pub(super) fn apply_move_script(&mut self) {
        if self.startup != StartupPhase::Ready || !self.gameplay_active() {
            return;
        }
        self.ready_seconds = (self.ready_seconds + self.game.sim_delta_seconds()).min(1.0e6);
        self.input_handler
            .state_mut()
            .apply_move_script(&self.move_script, self.ready_seconds);
    }

    /// Dispatches the `PLACES_INTERACT` ids once each, on the first Playing
    /// frame after a world commit. Developer diagnostic; empty by default.
    pub(super) fn dispatch_dev_interactions(&mut self) {
        if self.dev_interactions.is_empty()
            || self.gameplay_controls_blocked()
            || self.game.app_state() != AppState::Playing
            || self.startup != StartupPhase::Ready
        {
            return;
        }
        for id in std::mem::take(&mut self.dev_interactions) {
            if self.gameplay_controls_blocked() {
                break;
            }
            let Some(index) = self.game.interactables().index_of(&id) else {
                crate::engine::logging::warn_once(
                    format!("interact-override:{id}"),
                    format!("PLACES_INTERACT: `{id}` is not interactable in this level"),
                );
                continue;
            };
            if let Some(report) = self.game.world_mut().dispatch_interaction(Some(index)) {
                crate::engine::logging::info(format_args!(
                    "PLACES_INTERACT: `{id}` ran {} action(s), spawned {}, unsupported {}",
                    report.actions_run, report.spawned, report.unsupported
                ));
            }
        }
    }

    pub(super) fn set_bench_quality(&mut self, level: quality::QualityLevel) -> bool {
        self.settings
            .set_quality_for_map(level, self.ui_state.map_presentation)
    }

    /// Applies one scripted `PLACES_BENCH_GRAPHICS_CYCLE` change.
    ///
    /// Each entry goes through the same [`Settings`] setter the menu uses, so a
    /// direct advanced change is an override: it never cascades the overall
    /// quality preset, exactly as a menu change to that row would not.
    pub(super) fn apply_bench_graphics_change(&mut self, change: bench::GraphicsChange) {
        match change {
            bench::GraphicsChange::Scale(scale) => self.settings.set_render_scale(scale),
            bench::GraphicsChange::Textures(textures) => self.settings.set_textures(textures),
            bench::GraphicsChange::Auto(enabled) => self.settings.set_auto_quality(enabled),
            bench::GraphicsChange::Filtering(name) => {
                if self.ui_state.map_presentation.texture_filtering.is_none() {
                    let _ = self.settings.set_texture_filtering(name);
                }
            }
            bench::GraphicsChange::Lighting(quality) => {
                let _ = self.settings.set_lighting_quality(quality);
            }
            bench::GraphicsChange::Reflections(quality) => {
                let _ = self.settings.set_reflection_quality(quality);
            }
            bench::GraphicsChange::Bloom(enabled) => {
                let _ = self.settings.set_bloom(enabled);
            }
            bench::GraphicsChange::SelfShadows(enabled) => {
                let _ = self.settings.set_real_character_self_shadows(enabled);
            }
            bench::GraphicsChange::LowLighting(enabled) => {
                let _ = self.settings.set_use_low_quality_lighting(enabled);
            }
        }
    }

    pub(super) fn apply_bench_lighting_actions(&mut self) {
        if self.load_intent.is_some() || self.current_level.is_none() {
            return;
        }
        for action in self
            .bench
            .lighting_actions_at(self.ready_frames.saturating_add(1))
        {
            let applied = match &action {
                bench::lighting_sequence::LightingAction::Camera {
                    position,
                    yaw,
                    pitch,
                } => self.bench.set_camera_override(*position, *yaw, *pitch),
                bench::lighting_sequence::LightingAction::Player {
                    position,
                    yaw,
                    pitch,
                } => {
                    self.game.set_benchmark_player_position(
                        Vec3::from_array(*position),
                        yaw.to_radians(),
                        pitch.to_radians(),
                    );
                    true
                }
                bench::lighting_sequence::LightingAction::Spawn {
                    key,
                    model,
                    character,
                    position,
                    yaw,
                    scale,
                } => {
                    if *character {
                        self.renderer
                            .spawn_runtime_character(
                                &format!("bench#{key}"),
                                model,
                                *position,
                                *yaw,
                                *scale,
                            )
                            .is_ok()
                    } else {
                        self.renderer
                            .spawn_runtime_model(*key, model, *position, *yaw, *scale)
                    }
                }
                bench::lighting_sequence::LightingAction::Move { key, position, yaw } => {
                    self.renderer.set_runtime_transform(*key, *position, *yaw)
                        || self.renderer.set_runtime_character_transform(
                            &format!("bench#{key}"),
                            *position,
                            *yaw,
                        )
                }
                bench::lighting_sequence::LightingAction::Presence { id, visible } => {
                    self.renderer.set_character_visible(id, *visible)
                }
                bench::lighting_sequence::LightingAction::Appearance { key, texture } => self
                    .renderer
                    .set_runtime_character_texture(&format!("bench#{key}"), texture.as_deref())
                    .is_ok(),
                bench::lighting_sequence::LightingAction::Despawn { key } => {
                    self.renderer.despawn_runtime_model(*key)
                        || self
                            .renderer
                            .despawn_runtime_character(&format!("bench#{key}"))
                }
                bench::lighting_sequence::LightingAction::ToggleFixture { fixture, enabled } => {
                    self.apply_bench_fixture(*fixture, *enabled)
                }
                bench::lighting_sequence::LightingAction::ResetToStart => {
                    let applied = self
                        .game
                        .dispatch_actions(&[level::ActionDef::ResetToStart], None)
                        .player_reset;
                    self.reconcile_gameplay_reset();
                    applied
                }
                bench::lighting_sequence::LightingAction::Door { id, open } => {
                    self.apply_bench_door(id, *open)
                }
            };
            crate::engine::logging::info(format!(
                "[lighting-sequence] frame={} action={action:?} applied={applied}",
                self.ready_frames.saturating_add(1)
            ));
            if !applied {
                self.fatal_error = Some("Native lighting sequence action failed".to_string());
                self.game.stop();
            }
        }
    }

    fn apply_bench_door(&mut self, id: &str, open: bool) -> bool {
        let target = Some(id.to_owned());
        let door_action = if open {
            level::ActionDef::Open { target }
        } else {
            level::ActionDef::Close { target }
        };
        let report = self.game.dispatch_actions(&[door_action], None);
        report.unsupported == 0 && report.missing_targets == 0 && report.doors_acted == 1
    }

    fn apply_bench_fixture(&mut self, fixture: usize, enabled: bool) -> bool {
        let Some(id) = self
            .current_level
            .as_ref()
            .and_then(|loaded| loaded.level.ceiling_lights.get(fixture))
            .and_then(|light| light.id.clone())
        else {
            return false;
        };
        let report = self.game.dispatch_actions(
            &[level::ActionDef::SetLight {
                target: Some(id),
                on: enabled,
            }],
            None,
        );
        let toggles = self.game.take_light_toggles();
        self.audio.light_toggles(&toggles);
        self.renderer.apply_light_toggles(&toggles);
        report.unsupported == 0 && report.missing_targets == 0 && report.lights_toggled == 1
    }

    /// `PLACES_STATE_LOG=file.csv`: append the player state every few frames.
    ///
    /// Development diagnostics for control validation on a real machine; it
    /// never changes gameplay and is inert unless the variable is set.
    pub(super) fn log_player_state(&mut self) {
        if let Some(log) = self.state_log.as_mut()
            && self.game.frame_count().is_multiple_of(STATE_LOG_INTERVAL)
            && let Err(error) = writeln!(
                log,
                "{},{:.4},{:.4},{:.4},{:.4},{:.4}",
                self.game.frame_count(),
                self.game.player_position.x,
                self.game.player_position.y,
                self.game.player_position.z,
                self.game.player_yaw,
                self.game.player_pitch
            )
        {
            logging::warn(format!("[state] could not write player state: {error}"));
            *self.state_log = None;
        }
    }

    fn scripted_health(
        &mut self,
        target: &crate::engine::health::HealthTarget,
        change: crate::engine::health::HealthAction,
    ) {
        if let Err(problem) = self.game.apply_health_action(target, change) {
            self.console
                .write(format!("Health action refused: {problem}"));
        }
    }

    fn scripted_health_rules(&mut self, rules: crate::engine::health::HealthSettings) {
        if let Err(problem) = self.game.set_health_settings(rules) {
            self.console
                .write(format!("Health rules refused: {problem}"));
        }
    }

    pub(super) fn handle_scripted_action(&mut self, received: actions::Received) -> bool {
        self.trace_scripted_action(&received);
        self.apply_item_script_action(&received.action);
        self.apply_scripted_caustics(&received.action);
        self.apply_scripted_navigation(&received.action);
        match received.action {
            actions::Action::Health { target, change } => self.scripted_health(&target, change),
            actions::Action::HealthRules { rules } => self.scripted_health_rules(rules),
            actions::Action::Load { level } => self.scripted_load_level(&level),
            actions::Action::Escape {} => {
                self.scripted_key("Escape", true);
                self.scripted_key("Escape", false);
            }
            actions::Action::ConsoleEnabled { enabled } => self.set_scripted_console(enabled),
            actions::Action::Ragdoll { id, enabled } => {
                self.apply_ragdoll(&id, enabled, Vec3::ZERO);
            }
            actions::Action::Key {
                key,
                pressed,
                repeat,
            } => self.scripted_key_event(&key, pressed, repeat),
            actions::Action::AimEntity {
                id,
                yaw_offset_degrees,
            } => self.scripted_aim_entity(&id, yaw_offset_degrees),
            actions::Action::View { yaw, pitch } => self.scripted_view(yaw, pitch),
            actions::Action::ViewAt { position } => self.scripted_view_at(position),
            actions::Action::Text { text, submit } => {
                self.scripted_text(text, submit);
            }
            actions::Action::NavigationGoal { id: _, position: _ }
            | actions::Action::Player {
                position: _,
                yaw: _,
                pitch: _,
            }
            | actions::Action::ItemPose {
                id: _,
                position: _,
                rotation: _,
            }
            | actions::Action::ItemVelocity {
                id: _,
                linear: _,
                angular: _,
            }
            | actions::Action::CausticsSource {
                id: _,
                on: _,
                intensity: _,
                color: _,
            }
            | actions::Action::CausticsWater {
                index: _,
                tint: _,
                speed: _,
                strength: _,
            }
            | actions::Action::Fixture { id: _, on: _ }
            | actions::Action::AimItem { id: _ }
            | actions::Action::Activate { id: _ }
            | actions::Action::Mouse {
                button: _,
                pressed: _,
                recapture: _,
            } => {}
            actions::Action::Audio(change) => self.scripted_audio(&change),
            actions::Action::Checkpoint { name } => self.scripted_checkpoint(&name),
            actions::Action::SaveCheckpoint { name } => self.checkpoints.request = Some(name),
            actions::Action::ResumeCheckpoint {} => self.resume_current_checkpoint(),
            actions::Action::Capture { name } => {
                self.items.captures.push_back(name);
            }
            actions::Action::Resize { width, height } => {
                self.resize_scripted_window(width, height);
            }
            actions::Action::Quality { level } => {
                if let Some(quality) = quality::QualityLevel::parse(&level)
                    && !self.set_bench_quality(quality)
                {
                    // The script asked for the configuration already stored:
                    // still an explicit request, so it may repair a renderer
                    // that holds an older one.
                    self.settings.request_graphics_reapply();
                }
            }
            actions::Action::Lighting { quality } => {
                if let Some(level) = quality::QualityLevel::parse(&quality) {
                    let _changed = self.settings.set_lighting_quality(level);
                }
            }
            actions::Action::LowLighting { enabled } => {
                if !self.settings.set_use_low_quality_lighting(enabled) {
                    self.settings.request_graphics_reapply();
                }
            }
            actions::Action::Focus { focused } => return self.scripted_focus(focused),
            actions::Action::Quit {} => return self.scripted_quit(),
        }
        self.trace_world("action_result");
        self.game.is_running()
    }

    fn apply_scripted_navigation(&mut self, action: &actions::Action) {
        if let actions::Action::NavigationGoal { id, position } = action {
            let accepted = self
                .game
                .entities_mut()
                .set_ai_navigation_goal(id, Vec3::from_array(*position));
            if !accepted {
                logging::warn(format!("[navigation] diagnostic goal refused for {id}"));
            }
        }
    }

    fn scripted_load_level(&mut self, level: &str) {
        if let Some(index) = self
            .level_manager
            .entries()
            .iter()
            .position(|entry| entry.id == level)
        {
            let _accepted = self.load_level_at(index);
        } else {
            self.fatal_error = Some(format!("Script requested unknown level {level}"));
            self.game.stop();
        }
    }

    fn apply_scripted_caustics(&mut self, action: &actions::Action) {
        let failure = if let actions::Action::CausticsSource {
            id,
            on,
            intensity,
            color,
        } = action
        {
            (!self
                .renderer
                .set_caustics_source(id, *on, *intensity, *color))
            .then(|| format!("Native caustics source refused for `{id}`"))
        } else if let actions::Action::CausticsWater {
            index,
            tint,
            speed,
            strength,
        } = action
        {
            (!self
                .renderer
                .set_caustics_water(*index, *tint, *speed, *strength))
            .then(|| format!("Native caustics water refused for index {index}"))
        } else {
            None
        };
        if let Some(error) = failure {
            self.fatal_error = Some(error);
            self.game.stop();
        }
    }

    fn scripted_focus(&mut self, focused: bool) -> bool {
        if focused {
            let raised = self.window.raise();
            self.trace.record("native_window_raise", self.load_generation, &serde_json::json!({"requested":raised,"observed_focus":self.window.has_input_focus()}).to_string());
        }
        self.handle_event(&Event::Window {
            timestamp: 0,
            window_id: self.window.id(),
            win_event: if focused {
                WindowEvent::FocusGained
            } else {
                WindowEvent::FocusLost
            },
        })
    }

    fn trace_scripted_action(&mut self, received: &actions::Received) {
        self.trace.record(
            "action",
            self.load_generation,
            &serde_json::json!({
                "id": received.id, "kind": format!("{:?}", received.action),
                "latency_ms": received.latency.as_secs_f64() * 1_000.0_f64,
            })
            .to_string(),
        );
    }

    fn script_door_snapshot(&self) -> Vec<serde_json::Value> {
        self.game
            .doors()
            .iter()
            .map(|door| {
                serde_json::json!({
                    "id": door.def.id, "angle_degrees": door.angle(),
                    "phase": format!("{:?}", door.phase()), "obstructed": door.obstructed,
                    "locked": self.game.doors().is_locked(&door.def.id),
                })
            })
            .collect()
    }

    fn trace_player_body(&self) -> serde_json::Value {
        serde_json::json!({
            "view_position": self.game.view_position().to_array(),
            "feet_y": self.game.feet_y(), "body_height": self.game.body_height(),
            "half_width": self.game.body_half(), "form": self.game.form_model(),
            "eye_height": self.game.player_position.y - self.game.feet_y(),
            "grounded": self.game.grounded, "crouched": self.game.is_crouched(),
            "swimming": self.game.is_swimming(), "underwater": self.game.is_underwater(),
            "water_depth_level": self.game.water_depth_level(), "water_jump": self.game.water_exit_support().is_some(),
            "water_exit_support": self.game.water_exit_support(),
            "velocity_y": self.game.vertical_velocity, "velocity_xz": self.game.horizontal_velocity.to_array(),
            "fluid_velocity_xz": self.game.player_fluid_velocity().to_array(), "reset_count": self.game.reset_count()
        })
    }

    /// Explicit bounded pose/collision witnesses for native acceptance.
    fn trace_moving_solids(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        drop(fields.insert(
            "animated_doors".into(),
            self.game.entities().animated_door_diagnostics(),
        ));
        drop(
            fields.insert(
                "escalators".into(),
                serde_json::Value::Array(
                    self.game
                        .entities()
                        .escalators()
                        .iter()
                        .map(crate::engine::escalator::Escalator::diagnostics)
                        .collect(),
                ),
            ),
        );
        drop(
            fields.insert(
                "physical_obstacles".into(),
                self.items
                    .world
                    .navigation_obstacles()
                    .map(|bounds| {
                        serde_json::json!([
                            [bounds.min_x, bounds.min_y, bounds.min_z],
                            [bounds.max_x, bounds.max_y, bounds.max_z]
                        ])
                    })
                    .collect::<Vec<_>>()
                    .into(),
            ),
        );
        drop(fields.insert("item_penetrations".into(), self.items.world.snapshots().iter().map(|body| {
        serde_json::json!({"key":body.key,"depth":self.items.world.body_penetration_depth(body.key)})
    }).collect::<Vec<_>>().into()));
    }

    fn trace_map_ownership(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        if self.bench.enabled()
            && std::env::var("PLACES_BENCH_RESOURCE_TRACE").as_deref() == Ok("1")
        {
            drop(fields.insert("map_ownership".into(), serde_json::json!({
                    "scheduled_cpu_work":self.loader.diagnostic_work(),
                    "cpu_images":self.displayed_lease.as_ref().zip(self.current_level.as_ref()).map(|(lease, loaded)|lease.image_breakdown(loaded)),
                    "cpu_allocations":self.displayed_lease.as_ref().map(loading::PreparedLease::memory_breakdown),
                    "process_heaps":crate::engine::resources::heap_diagnostics(),
                    "active_prepared_bytes":self.displayed_lease.as_ref().map_or(0,loading::PreparedLease::retained_bytes),
                    "benchmark_records":self.bench.diagnostic_retention(),
                    "retired": self.retired_worlds.iter().map(|(id,probe)|serde_json::json!({"level":id,"ownership":probe.snapshot()})).collect::<Vec<_>>(),
                    "scripts":self.game.entities().script_resources(),
                    "ai_agents":self.game.entities().ai().len(),
                    "preparation_phase":self.loader.phase().map(|phase|format!("{phase:?}")),
                    "pending_commit":self.pending_commit.is_some(),
                })));
        }
    }

    pub(super) fn trace_world(&mut self, event: &str) {
        let _work = crate::engine::perf::workload::span("snapshot", 1);
        if self.trace.is_recording() {
            self.record_world_snapshot(event);
        } else if self.trace.will_record(event) {
            self.record_journal_context(event, self.game.app_state());
        }
    }

    fn trace_character_preferences(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        drop(fields.insert(
            "real_character_self_shadows".into(),
            self.settings.real_character_self_shadows.into(),
        ));
    }

    fn trace_cinematic_camera(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        drop(fields.insert(
            "cinematic".into(),
            serde_json::json!({
                "control_active": self.game.cinematic_owns_controls(),
                "presented": self.effective_camera.is_some_and(|(_, cinematic)| cinematic),
                "camera": {"position": self.frame_camera().position.to_array(),
                    "yaw": self.frame_camera().yaw, "pitch": self.frame_camera().pitch,
                    "fov_degrees": self.frame_camera().vertical_fov_degrees},
                "listener_position": self.listener_pose().0.to_array(),
                "listener_forward": self.listener_pose().1.to_array(),
            }),
        ));
    }

    fn trace_runtime_snapshot_fields(
        &self,
        fields: &mut serde_json::Map<String, serde_json::Value>,
    ) {
        drop(fields.insert("logic".into(), self.game.entities().logic_readout().into()));
        self.trace_character_preferences(fields);
        self.trace_cinematic_camera(fields);
        self.trace_map_ownership(fields);
        self.trace_moving_solids(fields);
    }

    pub(super) fn record_world_snapshot(&mut self, event: &str) {
        let (renderer_level, renderer_quality, renderer_lighting) =
            self.renderer.installed_identity();
        let position = self.game.player_position.to_array();
        let doors = self.script_door_snapshot();
        let mut state = serde_json::json!({
            "physics": {"held": self.items.world.held(), "stats": self.items.world.stats(), "bodies": self.items.world.snapshots(), "contacts": self.items.world.contact_pairs(), "contact_impulses": self.items.world.contact_impulses(), "authored": self.items.authored, "lighting": self.item_lighting_snapshots()},
            "current_level_id": self.current_level.as_ref().map(|loaded| loaded.level.id.as_str()),
            "renderer_level_id": renderer_level,
            "walls": self.game.walls().len(), "interactables": self.game.interactables().len(),
            "routes": self.game.routes().len(), "triggers": self.game.volume_count(),
            "characters": self.renderer.character_count(), "dynamic_objects": self.renderer.dynamic_scene().len(),
            "entity_simulation": self.entity_simulation_snapshot(),
            "player_position": position, "quality": self.settings.quality_level().name(),
            "player_body": self.trace_player_body(),
            "view_direction": self.game.view_direction().to_array(),
            "interaction_target": self.interaction_target_snapshot(),
            "interaction_hand_visible": self.items.hand_visible() && !self.gameplay_controls_blocked(),
            "player_yaw": self.game.player_yaw, "player_pitch": self.game.player_pitch,
            "lighting": self.settings.lighting_quality().name(),
            "use_low_quality_lighting": self.settings.use_low_quality_lighting,
            "reflections": self.settings.reflection_quality().name(),
            "renderer_textures": renderer_quality.name(), "renderer_scale": self.renderer.graphics_applied().scale.percent(), "renderer_lighting": renderer_lighting.name(),
            "bloom": self.settings.bloom_enabled(), "window_focused": self.window_focused,
            "console_last": self.console.latest_message(), "console_scroll": self.console.scroll_offset(),
            "console_open": self.console.is_open(), "console_enabled": self.settings.developer_console, "noclip": self.game.noclip_enabled(),
            "relative_mouse": self.sdl.mouse().relative_mouse_mode(self.window),
            "input": format!("{:?}", self.input_handler.state()),
            "doors": doors, "light_states": self.game.light_states(),
            "state": format!("{:?}", self.game.app_state()), "frame": self.game.frame_count(),
            "filtering": self.requested_graphics().filtering, "rss_bytes": perf::process_resident_bytes(),
            "gpu_timing": format!("{:?}", self.renderer.gpu_timing()),
        });
        if let Some(fields) = state.as_object_mut() {
            self.trace_runtime_snapshot_fields(fields);
            self.trace_gameplay_state(fields);
            drop(fields.insert("crosshair_visible".into(), self.crosshair_visible().into()));
            drop(fields.insert(
                "crosshair_override".into(),
                serde_json::json!(self.console_runtime.crosshair_override),
            ));
            drop(fields.insert(
                "crosshair_map_default".into(),
                serde_json::json!(self.current_level.as_ref().map(|loaded| loaded.level.crosshair)),
            ));
            drop(fields.insert(
                "script_diagnostics".into(),
                serde_json::json!(self.game.entities().script_diagnostics()),
            ));
            drop(fields.insert(
                "carry_assemblies".into(),
                self.items.carry.diagnostics(self.renderer),
            ));
            self.trace_communication(fields);
            drop(fields.insert("controls".into(), serde_json::json!({
                "flashlight_on": self.flashlight.is_on(),
                "settings_page": format!("{:?}", self.ui_state.settings_page), "settings_index": self.ui_state.settings_idx,
                "rebinding_action": self.ui_state.rebinding_action, "bindings": self.settings.bindings,
            })));
            drop(fields.insert("caustics".into(), self.renderer.caustics_diagnostics()));
            self.trace_native_window(fields);
            drop(fields.insert(
                "audio_voices".into(),
                serde_json::json!(self.audio.system.voice_snapshot()),
            ));
            drop(fields.insert("audio".into(), serde_json::json!(self.audio.system.stats())));
            drop(fields.insert("audio_settings".into(), serde_json::json!({"master":self.settings.master_volume,"effects":self.settings.effects_volume,"ambience":self.settings.ambient_volume,"prop":self.settings.prop_sound_volume,"music":self.settings.music_volume,"muted":self.settings.muted,"spatial_audio":self.settings.spatial_audio})));
            drop(fields.insert("console_session".into(), self.console_runtime.snapshot()));
            let fixed_instances = self.current_level.as_ref().map_or_default(|loaded| {
                let ids=loaded.level.prop_instance_ids();
                loaded.level.props.iter().zip(ids).filter(|(prop,_)| !prop.is_physics_movable()).map(|(prop,id)| serde_json::json!({"id":id,"model":prop.model,"entity_live":self.game.entities().handle_of(&id).is_some()})).collect::<Vec<_>>()
            });
            drop(fields.insert("fixed_instances".into(), fixed_instances.into()));
            drop(fields.insert("menu_ui".into(),serde_json::json!({"level_count":self.ui_state.level_entries.len(),"level_index":self.ui_state.level_select_idx,"scroll":self.ui_state.level_scroll,"description_page":self.ui_state.description_page,"details_open":self.ui_state.details_open.is_some(),"status":self.ui_state.status_message,"status_is_error":self.ui_state.status_is_error,"status_page":self.ui_state.status_page,"credits":self.ui_state.credits.is_some(),"resume_offer":self.ui_state.resume_offer,"resume_index":self.ui_state.resume_index})));
            self.append_authoring_trace(fields);
            drop(fields.insert(
                "physics_clock".into(),
                serde_json::json!(self.items.world.simulation_state()),
            ));
            drop(fields.insert("representation".into(), serde_json::json!({"model":self.console_runtime.representation.selected_id(), "third_person":self.console_runtime.representation.is_third_person()})));
            drop(fields.insert(
                "trigger_labels".into(),
                serde_json::json!(
                        self.console_runtime
                            .visible_trigger_labels(self.game, self.renderer)
                            .iter()
                            .map(|label| label.id.as_str())
                            .collect::<Vec<_>>()
                    ),
            ));

            drop(fields.insert("blood".into(), self.renderer.blood_diagnostics()));
            self.append_character_trace(fields);
        }
        self.trace
            .record(event, self.load_generation, &state.to_string());
    }

    fn trace_communication(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        drop(fields.insert(
            "pistol".into(),
            serde_json::json!({
                "ammo": self.game.pistol_hud_ammo(), "decals":self.renderer.pistol_diagnostics()
            }),
        ));
        drop(fields.insert(
            "item_hint".into(),
            serde_json::json!({
                "held_movement_blocked": self.items.world.held_movement_blocked(),
                "auto_drop_distance": self.items.world.held_auto_drop_distance(),
                "text": self.items.release_hint(self.settings.developer_console),
            }),
        ));
        drop(fields.insert("outcome".into(), serde_json::json!(self.outcome)));
        drop(fields.insert("guidance".into(), serde_json::json!(self.message)));
        drop(fields.insert("subtitles".into(), self.subtitles.snapshot()));
        drop(fields.insert(
            "elevators".into(),
            crate::engine::elevator::diagnostic(self.game.entities().elevators()),
        ));
        drop(fields.insert(
            "transition_frozen".into(),
            self.renderer.transition_frozen().into(),
        ));
        drop(fields.insert("loading_step".into(), self.ui_state.loading_step.into()));
    }

    fn trace_native_window(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        drop(fields.insert("flashlight_on".to_string(), self.flashlight.is_on().into()));
        drop(fields.insert(
            "window_native_focus".into(),
            self.window.has_input_focus().into(),
        ));
        let flags = sdl3::video::WindowFlags::from(self.window.window_flags());
        let display = self
            .window
            .get_display()
            .ok()
            .and_then(|display| display.get_mode().ok());
        drop(fields.insert("window_native_state".into(), serde_json::json!({
            "id": self.window.id(), "flags": format!("{flags:?}"),
            "occluded": flags.contains(sdl3::video::WindowFlags::OCCLUDED),
            "logical": self.window.size(), "drawable": self.window.size_in_pixels(),
            "display": display.map(|mode| serde_json::json!({"size": [mode.w, mode.h], "hz": mode.refresh_rate, "hz_ratio": [mode.refresh_rate_numerator, mode.refresh_rate_denominator]})),
        })));
    }

    fn append_character_trace(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        drop(fields.insert(
            "solver_resources".into(),
            self.items.world.solver_resources(),
        ));
        drop(fields.insert(
            "ragdolls".into(),
            serde_json::json!(self.items.world.ragdoll_snapshots()),
        ));
        let light_responses: Vec<_> = self.game.entities().light_response_observations().map(|observation| {
            serde_json::json!({
                "instance_id": observation.instance_id,
                "position": observation.position.to_array(),
                // api.actor reads this same component transform; retain the
                // renderer-bound frame separately to audit idle reset agreement.
                "script_position": observation.position.to_array(),
                "render_position": self.game.entity_frames().iter().find(|frame| frame.instance_id == observation.instance_id).and_then(|frame| frame.transform).map(|(rendered_position, _)| rendered_position.to_array()),
                "yaw": self.game.entity_frames().iter().find(|frame| frame.instance_id == observation.instance_id).and_then(|frame| frame.transform).map(|(_, yaw)| yaw),
                "intensity": observation.intensity,
                "active": observation.active,
                "opacity": self.game.entity_frames().iter().find(|frame| frame.instance_id == observation.instance_id).map(|frame| frame.opacity),
                "pose": self.game.entity_frames().iter().find(|frame| frame.instance_id == observation.instance_id).and_then(|frame| frame.cue.as_ref()).map(|cue| format!("{cue:?}")),
            })
        }).collect();
        drop(fields.insert("light_responses".to_string(), light_responses.into()));
        if self.trace.is_recording() {
            drop(
                fields.insert(
                    "character_animations".into(),
                    self.renderer
                        .character_animation_diagnostics(self.game.entity_frames()),
                ),
            );
        }
    }

    /// Snapshot existing entity state only for explicit developer trace events.
    fn entity_simulation_snapshot(&self) -> serde_json::Value {
        let stimuli: Vec<_> = self.game.entities().stimuli().iter().map(|noise| serde_json::json!({
            "position":noise.position.to_array(),"radius":noise.audible_radius(0.0),
            "category":noise.category,"source":noise.source.map(|handle| [handle.index(), handle.generation()]),"age":noise.age,"stance":noise.player_movement,"serial":noise.movement_serial,
        })).collect();
        let agents = self.game.entities().ai().agents().iter().map(|agent| {
                serde_json::json!({
                    "id": agent.instance_id, "state": agent.state.name(),
                    "position": agent.position.to_array(), "yaw_degrees": agent.yaw_degrees,
                    "speed_mps": agent.speed_mps, "clock": agent.clock,
                    "last_seen_at": agent.last_seen_at,
                    "perception_phase_time": agent.last_perception_at,
                    "typed_sense_sample_time": agent.next_task_sense - crate::engine::ai::PERCEPTION_INTERVAL_S,
                    "search": agent.search.as_ref().map(|memory| serde_json::json!({
                        "stage": if agent.clock < memory.until { "investigate" } else { "search" },
                        "point": memory.point.to_array(), "until": memory.until,
                    })),
                    "last_known": agent.last_known.as_ref().map(|seen| seen.position.to_array()),
                    "contact": agent.contact.as_ref().map(|contact| serde_json::json!({
                        "position": contact.position.to_array(), "heard_only": contact.heard_only,
                        "age": contact.age, "role": contact.role,
                    })),
                    "path_age": agent.path_age, "waypoint": agent.current_waypoint,
                    "path_goal": agent.path_goal.map(|point| point.to_array()),
                    "path_waypoints": agent.path.waypoints.iter().map(Vec3::to_array).collect::<Vec<_>>(),
                    "path_complete": agent.path.complete, "stuck_seconds": agent.stuck_seconds,
                    "navigation_goal": agent.navigation_goal.map(|point| point.to_array()),
                    "path_queries": agent.path_queries,
                    "hidden_remaining": agent.hidden_remaining,
                    "opacity": agent.opacity(), "pose": format!("{:?}", agent.cue()),
                    "light_held": agent.light_look_target.is_some(),
                    "owner":agent.controller.owner,"last_result":agent.controller.last_result,
                    "senses":agent.def.senses,"sight_range":agent.def.sight_range,"body_radius":agent.profile.radius,
                    "tasks":agent.controller.runs.iter().map(|run|serde_json::json!({"key":run.request.key,"priority":run.request.priority,"serial":run.token.serial,"active":agent.controller.active==Some(run.token),"paused":run.paused,"progress":run.progress.snapshot()})).collect::<Vec<_>>(),
                })
            }).collect::<Vec<_>>();
        serde_json::json!({
            "states": self.game.entities().components().states.iter().map(|(handle,state)|serde_json::json!({"id":self.game.entities().id_of(handle),"values":state.values})).collect::<Vec<_>>(),
            "time": self.game.entities().sim_time(),
            "stimuli": stimuli,
            "sequences": self.game.entities().active_sequences(),
            "ai_runtime":self.game.entities().ai().resource_snapshot(),
            "agents": agents,
        })
    }

    /// Writes the developer navigation/AI inspection files when
    /// `PLACES_NAV_DEBUG` names a directory.
    ///
    /// The dump is generated from the live [`crate::engine::nav::NavMesh`] and
    /// [`crate::engine::ai::AiWorld`] the game is querying, not from a separate model,
    /// so it shows exactly the cells, regions, portals, paths, goals, contacts
    /// and catch radii the AI acts on. `force` writes the mesh once per world
    /// install; the AI state is refreshed periodically.
    pub(super) fn write_nav_debug(&mut self, force: bool) {
        const AI_DUMP_INTERVAL_FRAMES: u64 = 30;
        let Some(dir) = self.nav_debug_dir.clone() else {
            return;
        };
        self.nav_debug_age = self.nav_debug_age.saturating_add(1);
        if !force && self.nav_debug_age < AI_DUMP_INTERVAL_FRAMES {
            return;
        }
        self.nav_debug_age = 0;
        if std::fs::create_dir_all(&dir).is_err() {
            self.nav_debug_dir = None;
            return;
        }
        if force && let Some(mesh) = self.game.navigation() {
            for class in 0..mesh.grid().classes.len() {
                let text = mesh.debug_ascii(class, self.game.doors());
                let path = dir.join(format!("navmesh-class{class}.txt"));
                if std::fs::write(&path, text).is_err() {
                    self.nav_debug_dir = None;
                    return;
                }
            }
        }
        let aimed = self
            .game
            .interaction_target()
            .and_then(|index| self.game.interactables().get(index))
            .map_or_else(|| "-".to_string(), |item| item.id.clone());
        let mut report = format!(
            "frame={} sim_time={:.2} stimuli={} sequences={} aimed={}\n",
            self.game.frame_count(),
            self.game.entities().sim_time(),
            self.game.entities().stimuli().len(),
            self.game.entities().active_sequences(),
            aimed,
        );
        report.push_str(&self.game.entities().ai().debug_report());
        if std::fs::write(dir.join("ai-state.txt"), report).is_err() {
            self.nav_debug_dir = None;
        }
    }

    fn trace_gameplay_state(&self, fields: &mut serde_json::Map<String, serde_json::Value>) {
        if self.multiplayer.presence.peer.is_some() {
            drop(fields.insert("multiplayer".into(), self.multiplayer.presence.snapshot()));
        }
        drop(fields.insert(
            "encounter".into(),
            self.game.entities().encounter_snapshot(),
        ));
        drop(fields.insert("zombie_horde".into(), self.local_horde_diagnostic()));
        drop(fields.insert("tools".into(), self.game.tool_snapshot()));
        drop(fields.insert(
            "player_model".into(),
            self.console_runtime.player_model.snapshot(),
        ));
        let camera = self.frame_camera();
        drop(fields.insert("render_camera".into(), serde_json::json!({"position":camera.position,"yaw":camera.yaw,"pitch":camera.pitch,"up":camera.up})));
        drop(fields.insert(
            "player_health".into(),
            if self.game.health_settings().enabled {
                serde_json::json!(self.game.player_health())
            } else {
                serde_json::Value::Null
            },
        ));
        drop(fields.insert(
            "health_rules".into(),
            serde_json::json!(self.game.health_settings()),
        ));
    }

    fn trace_lighting_capture_state(&self, path: &Path) {
        if !self.bench.enabled() {
            return;
        }
        let player = self.game.player_position;
        let camera = self.frame_camera();
        let eye = camera.position.to_array();
        let (yaw, pitch) = (camera.yaw.to_degrees(), camera.pitch.to_degrees());
        let doors: Vec<_> = self
            .game
            .doors()
            .iter()
            .map(|door| {
                serde_json::json!({
                    "id": door.def.id, "angle_degrees": door.angle(),
                    "phase": format!("{:?}", door.phase()), "obstructed": door.obstructed,
                })
            })
            .collect();
        crate::engine::logging::info(format!(
            "[lighting-capture-state] {}",
            serde_json::json!({
                "capture_path": path,
                "character_animations": self.renderer.character_animation_diagnostics(self.game.entity_frames()),
                "ready_frame": self.ready_frames,
                "simulation_seconds": self.ready_seconds,
                "fixed_delta_seconds": self.bench.fixed_delta_seconds(),
                "player_eye": player.to_array(),
                "render_eye": eye,
                "render_yaw_pitch_degrees": [yaw, pitch],
                "fov_degrees": self.frame_camera().vertical_fov_degrees,
                "doors": doors,
                "light_states": self.game.light_states(),
            })
        ));
    }

    /// Frame-based screenshots also support the settled source-only menu.
    /// Timed lighting captures continue to require a prepared world.
    pub(super) fn capture_ready_screen(&mut self, world_ready: bool, frame_begin: Instant) {
        // Explicit loading captures inspect the actual frame without advancing
        // ready-world benchmark counters or recording time as playable work.
        if !world_ready && !self.items.captures.is_empty() {
            self.capture_item_frame();
        }
        let capture_ready = world_ready
            || ((self.capture_path.is_some() || !self.items.captures.is_empty())
                && self.capture_at_seconds.is_none()
                && self.current_level.is_none()
                && self.load_intent.is_none()
                && self.startup == StartupPhase::Ready
                && matches!(
                    self.game.app_state(),
                    AppState::MainMenu
                        | AppState::LevelSelect
                        | AppState::LocalGames
                        | AppState::Settings
                ));
        if capture_ready {
            self.ready_frames = self.ready_frames.saturating_add(1);
            self.capture_item_frame();
            self.record_video_frame(frame_begin);
        } else if self.renderer.transition_frozen() {
            // A native demonstration keeps the real frozen loading presentation.
            // Benchmark ready-world counters still exclude preparation time.
            self.record_video_frame(frame_begin);
        }
        self.capture_if_due(capture_ready);
    }

    /// Takes the one-shot `PLACES_CAPTURE` frame when it is due.
    ///
    /// The capture waits for a ready world or a settled source-only main menu
    /// so it records the finished screen, never a preparation frame. It is due
    /// at the ready frame named by
    /// `PLACES_CAPTURE_FRAME` or the ready-world second named by
    /// `PLACES_CAPTURE_TIME` (the first frame at or after it).
    fn capture_if_due(&mut self, ready: bool) {
        if ready && let Some(path) = self.bench.lighting_capture_at(self.ready_frames) {
            if path.exists() {
                self.fatal_error =
                    Some("Native lighting sequence refuses an existing capture".to_string());
                self.game.stop();
                return;
            }
            self.trace_lighting_capture_state(&path);
            write_capture(self.renderer, &path);
            crate::engine::logging::info(format!(
                "[lighting-sequence] capture_attempt ready_frame={} path={}",
                self.ready_frames,
                path.display()
            ));
        }
        if !ready
            || !self.items.captures.is_empty()
            || !self.actions.as_ref().is_none_or(actions::Actions::complete)
        {
            return;
        }
        let due = match self.capture_at_seconds {
            Some(seconds) => self.ready_seconds >= seconds,
            None => self.ready_frames >= self.capture_at_frame,
        };
        if !due {
            return;
        }
        let Some(path) = self.capture_path.take() else {
            return;
        };
        self.trace_lighting_capture_state(&path);
        write_capture(self.renderer, &path);
        perf::startup_mark("capture readback");
        self.game.stop();
    }

    pub(super) fn trace_presentation(&mut self, ready: bool, presented: bool) {
        self.trace.record(
            if presented {
                "present"
            } else {
                "surface_not_presented"
            },
            self.load_generation,
            if ready {
                "ready"
            } else if self.menu_background.is_some() {
                "menu"
            } else {
                "loading"
            },
        );
        if presented && !self.presentation.has_presented {
            self.presentation.has_presented = true;
            perf::startup_mark("first presented");
            // A summarized phase table when PLACES_VERBOSE is on; a release
            // launch with no developer switches prints nothing.
            perf::startup_report();
        }
    }
}

/// Logs the effective runtime settings at startup when telemetry is enabled.
///
/// This is the line that makes a startup override visible: it reports what the
/// process is really running with, not what the saved file says.
pub(super) fn log_effective_settings(settings: &Settings) {
    logging::event(format!(
        "[settings] quality {} (saved {}){} | auto {} | scale {} | textures {} | lighting {}{} | bloom {} | reflections {}{} | vsync {} | filtering {} | window {} {}",
        settings.quality_level().name(),
        settings.quality,
        if settings.quality_overridden() {
            " [startup override]"
        } else {
            ""
        },
        on_off(settings.auto_quality),
        settings.scene_scale().label(),
        settings.textures().label(),
        settings.lighting_quality().name(),
        if settings.lighting_quality_overridden() {
            " [startup override]"
        } else {
            ""
        },
        on_off(settings.bloom_enabled()),
        settings.reflection_quality().name(),
        if settings.reflection_quality_overridden() {
            " [startup override]"
        } else {
            ""
        },
        on_off(settings.vsync_enabled()),
        settings.texture_filtering_preset(),
        settings.window_mode().label(),
        display::format_resolution(settings.window_size()),
    ));
}

const fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

pub(super) fn begin_player_trace() -> perf::loading::LoadTrace {
    let mut trace = perf::loading::LoadTrace::new();
    trace.record("entry", 0, "");
    perf::startup_begin();
    trace
}

pub(super) fn log_ready_catalog(manager: &loader::LevelManager) {
    log_asset_catalog(manager);
    perf::startup_mark("asset catalog");
}
