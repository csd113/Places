//! Native game application: startup, window, loading, input and frame coordination.

mod actions;
mod audio_runtime;
mod authoring_trace;
mod auto_quality;
pub mod carry_runtime;
mod checkpoints;
mod console_input;
pub(super) mod elevator_cargo;
mod elevator_runtime;
pub(super) mod flashlight;
mod hands;
mod item_input;
mod item_runtime;
mod loading;
mod local_horde;
mod local_join;
mod local_play;
mod local_prop_hunt;
mod local_world;
mod mannequin_bowling;
mod map_import;
mod multiplayer;
mod ragdoll_runtime;
mod startup;
mod tools;
mod video;

use crate::engine::diagnostics::journal as diagnostics;
use crate::engine::entities::LevelTransition;
use crate::engine::entities::horde::SpawnRejection;
use crate::engine::package::world::PackageRevision;
use crate::engine::{level, loader, logging, perf, quality, render};
use crate::game::perf_overlay::PerfOverlay;
use crate::game::{self, bench, console, display, input, settings, ui, world_labels};

use std::cmp::Ordering;
use std::io::{Read as _, Write};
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

/// How often `PLACES_STATE_LOG` records the player state, in frames.
const STATE_LOG_INTERVAL: u64 = 5;

/// Items in the fixed main menu: Explore, Settings, Build/Edit Levels, Exit.
const MAIN_MENU_ITEM_COUNT: usize = 4;

/// Previous index in a `len`-item cyclic list, wrapping to the last item.
const fn menu_prev(index: usize, len: usize) -> usize {
    match index.checked_sub(1) {
        Some(previous) => previous,
        None => len.saturating_sub(1),
    }
}

/// Next index in a `len`-item cyclic list, wrapping to the first item.
const fn menu_next(index: usize, len: usize) -> usize {
    let next = index.saturating_add(1);
    if next < len { next } else { 0 }
}

/// Logs the loaded models, world geometry and draw counts.
///
/// Developer telemetry: only printed when `PLACES_VERBOSE` is set.
// Startup CLI output that has no logger to route through.
#[expect(
    clippy::print_stdout,
    reason = "Startup CLI output that has no logger to route through."
)]
fn log_prop_usage(renderer: &Renderer) {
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
fn log_package() -> Result<(), String> {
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

/// The usable work area of one display, in logical pixels.
///
/// `(0, 0)` when the backend cannot report it, which the pure fitting rule
/// treats as "unknown" rather than "nothing fits". `Display` is a small `Copy`
/// handle, so it is taken by value.
fn usable_display_bounds(display: Display) -> (u32, u32) {
    display
        .get_usable_bounds()
        .map_or((0, 0), |rect| (rect.width(), rect.height()))
}

/// The full resolution of one display, in logical pixels.
///
/// `(0, 0)` when the backend cannot report it; the Display screen then shows
/// "Follows Display" instead of a stale number.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "SDL reports positive pixel dimensions and a finite refresh; the value is clamped before conversion."
)]
fn display_mode_info(mode: DisplayMode) -> Option<DisplayModeInfo> {
    let width = u32::try_from(mode.w).ok().filter(|width| *width > 0)?;
    let height = u32::try_from(mode.h).ok().filter(|height| *height > 0)?;
    let refresh = (f64::from(mode.refresh_rate) * 1000.0).round();
    let refresh_millihz = if refresh.is_finite() && refresh > 0.0_f64 {
        refresh.clamp(0.0, f64::from(u32::MAX)) as u32
    } else {
        0
    };
    Some(DisplayModeInfo::new(width, height, refresh_millihz))
}

fn find_display_mode(modes: &[DisplayMode], target: DisplayModeInfo) -> Option<DisplayMode> {
    modes
        .iter()
        .copied()
        .find(|mode| display_mode_info(*mode) == Some(target))
}

fn select_exclusive_mode(
    display: Display,
    saved: Option<(u32, u32, u32)>,
) -> Result<(DisplayMode, DisplayModeInfo), String> {
    let modes = display.get_fullscreen_modes().unwrap_or_default();
    let current = display.get_mode().ok().and_then(display_mode_info);
    let reported = modes
        .iter()
        .copied()
        .filter_map(display_mode_info)
        .collect::<Vec<_>>();
    let selected = display::select_fullscreen_mode(&reported, saved, current)
        .ok_or("The active monitor reports no fullscreen mode")?;
    if let Some(mode) = find_display_mode(&modes, selected) {
        return Ok((mode, selected));
    }
    if let Ok(mode) = display.get_mode()
        && display_mode_info(mode) == Some(selected)
    {
        return Ok((mode, selected));
    }
    Err(format!(
        "The active monitor no longer reports {}",
        selected.label()
    ))
}

/// The window's display, falling back to the primary one.
///
/// SDL3 identifies displays with opaque `SDL_DisplayID`s rather than a small
/// integer index; a window that cannot report its display therefore falls back
/// explicitly, never to an invalid zero id.
fn window_display(window: &Window, video: &VideoSubsystem) -> Option<Display> {
    window
        .get_display()
        .or_else(|_| video.get_primary_display())
        .ok()
}

fn apply_exclusive_mode(
    window: &mut Window,
    video: &VideoSubsystem,
    settings: &mut Settings,
) -> Result<(), String> {
    let display = window_display(window, video).ok_or("Cannot identify the active display")?;
    let (mode, selected) = select_exclusive_mode(display, settings.fullscreen_mode())?;
    window
        .set_display_mode(Some(mode))
        .map_err(|error| format!("Cannot select {}: {error}", selected.label()))?;
    window
        .set_fullscreen(true)
        .map_err(|error| format!("Cannot enter exclusive fullscreen: {error}"))?;
    let selected_identity = (selected.width, selected.height, selected.refresh_millihz);
    if settings.fullscreen_mode() != Some(selected_identity) {
        settings.adopt_fullscreen_mode(
            selected_identity.0,
            selected_identity.1,
            selected_identity.2,
        );
    }
    Ok(())
}

/// Creates the game window from the effective display settings.
///
/// The window opens at the saved windowed resolution ([`crate::game::settings::DEFAULT_WINDOW_WIDTH`]
/// x [`crate::game::settings::DEFAULT_WINDOW_HEIGHT`] on a fresh install), reduced to
/// fit the active display's work area when necessary, as borderless fullscreen,
/// or as the selected exclusive mode. `high_pixel_density` keeps the drawable
/// at the Retina backing scale; the renderer reads the pixel size, never the
/// logical size.
///
/// A size that had to be reduced to fit is adopted back into `settings` (and
/// therefore persisted and shown in Display), so the menu and the window never
/// disagree.
fn create_window(video: &VideoSubsystem, settings: &mut Settings) -> Result<Window, String> {
    let requested = settings.window_size();
    let usable = video
        .get_primary_display()
        .map_or((0, 0), usable_display_bounds);
    let (width, height) = display::fit_window_to_bounds(requested, usable);
    if (width, height) != requested {
        logging::info(format!(
            "[display] requested windowed {} does not fit the display work area ({}); \
             opening {} instead",
            display::format_resolution(requested),
            display::format_resolution(usable),
            display::format_resolution((width, height))
        ));
    }

    let mode = settings.window_mode();
    let mut builder = video.window("Places", width, height);
    let _configured_position_centered =
        builder.position_centered().resizable().high_pixel_density();
    if mode == WindowMode::Borderless {
        let _configured_fullscreen = builder.fullscreen();
    }
    let mut window = builder
        .build()
        .map_err(|e| format!("Failed to create window: {e}"))?;
    if mode == WindowMode::Fullscreen
        && let Err(exclusive_error) = apply_exclusive_mode(&mut window, video, settings)
    {
        logging::warn(format!(
            "[display] could not restore exclusive fullscreen: {exclusive_error}"
        ));
        window
            .set_display_mode(None::<DisplayMode>)
            .map_err(|error| error.to_string())?;
        window
            .set_fullscreen(false)
            .map_err(|error| error.to_string())?;
        let _changed = settings.set_window_mode(WindowMode::Windowed);
        settings.clear_pending_window();
    }

    if mode.covers_display() {
        // SDL3 applies window state asynchronously: the fullscreen request made
        // through the builder is finalized after the window exists, so the boot
        // frame, the drawable the renderer configures and a first-frame capture
        // would all otherwise see the windowed size. `SDL_SyncWindow` is the
        // documented barrier for pending window state; without it the first
        // frames render (and a capture would take) the windowed size and the
        // window visibly resizes once the request lands. A timed-out sync is
        // not fatal: the request is still pending and the per-frame display
        // poll adopts whatever the platform reports.
        if !window.sync() {
            logging::warn(
                "[display] fullscreen did not finalize before the first frame; \
                 the window will resize when the platform applies it"
                    .to_string(),
            );
        }
    }

    let actual = window.size();
    if mode == WindowMode::Windowed
        && actual.0 > 0
        && actual.1 > 0
        && actual != settings.window_size()
    {
        settings.adopt_window_size(actual.0, actual.1);
    }
    Ok(window)
}

/// Creates the SDL video subsystem and the game window.
fn create_sdl_and_window(settings: &mut Settings) -> Result<(Sdl, VideoSubsystem, Window), String> {
    let sdl_context = crate::engine::runtime::init_desktop()?;
    let video_subsystem = sdl_context
        .video()
        .map_err(|e| format!("Failed to init video subsystem: {e}"))?;

    let window = create_window(&video_subsystem, settings)?;

    // SDL3 starts with text input disabled and scopes it per window. This
    // game consumes only raw key events, never composed text, so stopping text
    // input explicitly keeps the platform IME away from the keyboard path at no
    // behavioural cost.
    video_subsystem.text_input().stop(&window);
    Ok((sdl_context, video_subsystem, window))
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

/// Spawns dynamic fixture parts and effects from the installed content.
fn spawn_level_demonstration(renderer: &mut Renderer, loaded: &loader::LoadedLevel) {
    let _dynamic_demo_changed = renderer.set_dynamic_demo(&loaded.level);
    // Floating props are level content, not a demonstration: every level that
    // authors `float` gets them, and the spawn is idempotent. It runs after
    // the demo spawn because that one clears the whole dynamic scene first.
    let _floating_props_changed = renderer.set_floating_props(&loaded.level);
    // Ambient effects are level content too: the install already built the
    // steam plumes from the resolved material table, and this idempotent call
    // is the engine's explicit hand-off.
    let _level_effects_changed = renderer.set_level_effects(&loaded.level);
}

/// Builds the renderer for the initial level and applies the persisted texture
/// filtering plus the three benchmark submission switches.
///
/// The switches keep the level build, the batching, the draw order and the
/// shader identical and change exactly one submission decision each, which is
/// how a single build measures what culling, indexing and vertex packing are
/// each worth on real hardware.
fn create_renderer(
    window: &Window,
    settings: &Settings,
    bench: &Bench,
    pump: &mut impl FnMut() -> Result<(), String>,
) -> Result<Renderer, String> {
    let mut renderer = Renderer::new_pumped(window, pump)
        .map_err(|e| format!("Failed to initialize the renderer: {e}"))?;
    perf::startup_mark("renderer device");
    // Admit the first world with the player's independent graphics budgets.
    renderer.set_image_budgets(settings.textures(), settings.scene_scale());
    renderer.set_lighting_quality(settings.lighting_quality());
    renderer.set_reflection_quality(settings.reflection_quality());
    // Bloom and Texture Filtering are independent player preferences too (with
    // their `PLACES_*` startup overrides already folded in). Filtering is
    // recorded before the level upload so the load-time texture diagnostic
    // names the preset actually in force.
    renderer.set_real_character_self_shadows(settings.real_character_self_shadows);
    renderer.set_bloom_enabled(settings.bloom_enabled());
    renderer.set_texture_filtering(settings.texture_filtering_preset());
    renderer.set_culling(!bench.no_cull());
    if bench.enabled() {
        renderer.enable_render_stats();
    }
    #[cfg(feature = "visual-diagnostics")]
    if let Ok(selector) = std::env::var("PLACES_VISUAL_DIAGNOSTIC") {
        renderer.set_visual_diagnostic(&selector)?;
    }
    Ok(renderer)
}

/// Applies the effective `VSync` setting through the renderer.
///
/// The renderer translates the preference into a supported presentation mode.
/// The same helper is called at runtime whenever the player changes the
/// setting, so `VSync` applies immediately instead of at the next launch.
fn configure_vsync(renderer: &mut Renderer, bench: &mut Bench, settings: &Settings) {
    let swap_interval = renderer.set_swap_interval(settings.vsync_enabled());
    bench.set_reported_swap_interval(swap_interval);
}

/// Display names of the installed levels, in discovery order.
fn level_entry_names(level_manager: &loader::LevelManager) -> Vec<String> {
    level_manager.menu_names()
}

fn settings_save_problem(error: &std::io::Error) -> String {
    let path =
        Settings::default_path().map_or_else(|problem| problem, |path| path.display().to_string());
    format!(
        "Your preferences could not be saved.\nCheck that the settings file and its folder are writable, then try again.\n\nSettings file:\n{path}\n\nTechnical details:\n{error}"
    )
}

/// UI state seeded with the installed level names.
fn new_ui_state(level_manager: &loader::LevelManager) -> UiState {
    UiState {
        level_entries: level_entry_names(level_manager),
        import_directory: crate::engine::paths::user()
            .map_or_else(|error| error, |paths| paths.imports().display().to_string()),
        ..UiState::new()
    }
}

/// The one-shot framebuffer capture path from `PLACES_CAPTURE`, if set.
fn capture_path_from_env() -> Option<PathBuf> {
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
fn capture_frame_from_env() -> u64 {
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
fn capture_time_from_env() -> Option<f32> {
    std::env::var("PLACES_CAPTURE_TIME")
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
}

/// The `PLACES_INTERACT` developer overrides: authored instance ids whose
/// interaction is dispatched once each, on the first Playing frame of a
/// committed world. It exists so a capture run can drive a switch without
/// input scripting; ordinary play never sets it.
fn interact_overrides_from_env() -> Vec<String> {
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
fn move_script_from_env() -> Vec<ScriptedHold> {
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
fn spawn_override_from_env() -> Option<[f32; 4]> {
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
fn open_state_log() -> Option<std::fs::File> {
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
fn apply_spawn_override(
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

/// Opens one screen on the first frame for a capture, from `PLACES_SCREEN`.
///
/// Developer diagnostic like `PLACES_PAUSE`: `settings`, `graphics`, `display`
/// or `advanced` (the Graphics page with the Advanced group expanded) opens
/// that screen so the one-shot capture can show it without a keyboard. Inert
/// unless the variable names a screen; it changes nothing about how a screen
/// draws.
fn apply_screen_request(game: &mut Game, ui_state: &mut UiState) {
    let Ok(request) = std::env::var("PLACES_SCREEN") else {
        return;
    };
    match request.trim().to_ascii_lowercase().as_str() {
        "explore" => game.set_app_state(AppState::LevelSelect),
        "settings" => {
            ui_state.settings_page = SettingsPage::Root;
            game.set_app_state(AppState::Settings);
        }
        "graphics" | "advanced" => {
            ui_state.settings_page = SettingsPage::Graphics;
            ui_state.advanced_expanded = request.trim().eq_ignore_ascii_case("advanced");
            game.set_app_state(AppState::Settings);
        }
        "display" => {
            ui_state.settings_page = SettingsPage::Display;
            game.set_app_state(AppState::Settings);
        }
        _ => {}
    }
}

/// True when `PLACES_PAUSE` asks for the pause menu on the first frame.
fn pause_requested() -> bool {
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
fn write_capture(renderer: &mut Renderer, path: &Path) {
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

/// Every piece of mutable state the frame loop touches.
///
/// Grouping them keeps `main` a readable setup sequence and lets each step of a
/// frame be reviewed (and unit-tested) on its own.
#[derive(Clone, Copy, Debug)]
enum LoadIntent {
    Play,
    Graphics,
}

struct PendingCommit {
    playback: Option<Box<audio_runtime::Playback>>,
    cargo: elevator_cargo::Ledger,
    id: u64,
    loaded: std::sync::Arc<loader::LoadedLevel>,
    canonical: Option<std::path::PathBuf>,
    revision: PackageRevision,
    campaign: Option<game::campaign::Binding>,
    collision: game::PreparedCollision,
    resumed: Option<Box<game::Game>>,
    checkpoint: Option<crate::game::checkpoint::Snapshot>,
    physical: Option<item_runtime::PreparedItems>,
    intent: LoadIntent,
    lease: loading::PreparedLease,
    transport: Option<std::sync::Arc<crate::engine::lighting::transport::TransportScene>>,
}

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

#[derive(Default)]
struct PresentationState {
    has_presented: bool,
    pending_scene: Option<u64>,
    pending_graphics: Option<u64>,
    pending_input: Option<u64>,
}

impl PresentationState {
    fn installed(&mut self, intent: LoadIntent, generation: u64, trace: bool) {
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

#[derive(Clone, Copy)]
struct DisplayRestore {
    mode: WindowMode,
    window_size: (u32, u32),
    position: (i32, i32),
    display_id: u32,
    fullscreen: Option<DisplayModeInfo>,
}

struct DisplayConfirmation {
    restore: DisplayRestore,
    expires: Instant,
}

const DISPLAY_CONFIRM_SECONDS: u32 = 10;

#[expect(
    clippy::struct_excessive_bools,
    reason = "These independent window, input and display flags describe separate runtime states; folding them into enums would not simplify the frame loop."
)]
struct FrameLoop<'a> {
    editor_launch: Option<Command>,
    menu_background: Option<game::menu_background::MenuBackground>,
    checkpoints: checkpoints::Session,
    campaign: crate::game::campaign::CampaignSave,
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
    elevator_arrival: Option<super::elevator_transport::Arrival>,
    linked_arrival: Option<crate::engine::entities::logic::LinkedArrival>,
    elevator_cargo: elevator_cargo::Ledger,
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

    fn mark_main_menu_ready(&mut self) {
        self.startup = StartupPhase::Ready;
        self.trace.record("menu_ready", 0, "controls available");
        if let Some(actions) = &self.actions
            && let Err(error) = actions.notify("checkpoint:main_menu")
        {
            self.fatal_error = Some(error);
            self.game.stop();
        }
    }

    fn stop_menu_background(&mut self) {
        if let Some(mut background) = self.menu_background.take() {
            background.stop(self.renderer);
        }
    }

    fn update_menu_background(&mut self) {
        let front_end = self.current_level.is_none()
            && self.load_intent.is_none()
            && self.startup == StartupPhase::Ready
            && matches!(
                self.game.app_state(),
                AppState::MainMenu
                    | AppState::LevelSelect
                    | AppState::LocalGames
                    | AppState::Settings
            );
        if front_end {
            let animated = self.settings.quality_level() != quality::QualityLevel::Low;
            self.menu_background.get_or_insert_default().update(
                self.renderer,
                animated,
                Instant::now(),
            );
        } else {
            self.stop_menu_background();
        }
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

    fn record_diagnostic_context(&mut self) {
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

    fn crosshair_visible(&self) -> bool {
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

    fn reconcile_cinematic_input(&mut self) {
        let token = self.game.entities().cinematic_token();
        if self.cinematic_token != token {
            self.cinematic_token = token;
            self.input_handler.clear_gameplay_inputs();
            self.items.input.invalidate();
            self.items.target = None;
            let _changed = self.game.reconcile_cinematic_control();
            self.reset_movement_audio();
            self.trace_world(if token.is_some() {
                "cinematic_acquired"
            } else {
                "cinematic_released"
            });
        }
    }

    fn publish_frame_camera(&mut self) {
        self.effective_camera = None;
        if self.game.player_is_dead() {
            self.game.entities_mut().cancel_cinematic();
        }
        self.game.entities_mut().refresh_cinematic_view();
        let cinematic = self.game.cinematic_owns_controls();
        self.effective_camera = Some((self.select_frame_camera(), cinematic));
    }

    fn update_world_presentation(&mut self) {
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

    /// Advances weather controls only while the loaded world is playing.
    fn advance_weather(&mut self) {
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
    fn visual_delta_seconds(&self) -> f32 {
        if !self.simulation_active() {
            return 0.0;
        }
        self.bench
            .fixed_delta_seconds()
            .unwrap_or_else(|| self.game.delta_seconds())
    }

    /// Applies this ready-world frame's `PLACES_MOVE_SCRIPT` holds, if any.
    ///
    /// The script drives the player through real held controls with real press
    /// edges, in the ordinary input state, so a capture run can record a jump
    /// or a pool crossing without touching gameplay state; it is empty in
    /// ordinary play. Scheduling is by accumulated simulation seconds, so the
    /// same script produces the same in-world sequence at any frame rate.
    fn apply_move_script(&mut self) {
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
    fn dispatch_dev_interactions(&mut self) {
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

    /// Runs the current interaction and reports what it did.
    ///
    /// The dispatcher itself is engine state ([`Game`]); this only narrates
    /// the outcome to the developer log, and never reaches into the renderer.
    fn dispatch_interaction(&mut self) {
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
            game::audio::Handling::reward_switch(&mut self.audio.system, self.game, index);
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
        game::audio::Handling::authored_switch(&mut self.audio.system, self.game, index, &report);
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
        self.shared_before_departure();
        let accepted = self.try_request_load(destination, LoadIntent::Play);
        if accepted {
            if let LevelTransition::Linked(arrival) = transition {
                self.linked_arrival = Some(arrival.clone());
            }
            self.begin_local_travel(level, false);
        }
        accepted
    }

    fn show_authored_message(&mut self, title: String, lines: Vec<String>) {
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
    fn apply_world_commands(&mut self, mut transition_accepted: bool) -> bool {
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
                    crate::game::pistol::npc_shot(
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

    /// Applies the subsystem updates a settings change owes.
    ///
    /// This is the only place the menu's mutations reach the renderer or the
    /// window: `activate_settings_item` updates the authoritative [`Settings`]
    /// and records what that implies, and this performs the minimum work for
    /// each affected system. Nothing here reloads a level or resets the game:
    /// a graphics rebuild re-uploads GPU resources from the level definition
    /// already resident, leaving the player, camera and pause state untouched.
    fn apply_pending_settings(&mut self) {
        let apply = self.settings.take_pending_apply();
        if apply.window {
            let previous = self.display_restore();
            let requested = self.settings.window_mode();
            let fullscreen_changed = requested == WindowMode::Fullscreen
                && previous.mode == WindowMode::Fullscreen
                && previous.fullscreen
                    != self
                        .settings
                        .fullscreen_mode()
                        .map(|(width, height, refresh)| {
                            DisplayModeInfo::new(width, height, refresh)
                        });
            let should_confirm = (requested != previous.mode
                && (requested.covers_display() || previous.mode.covers_display()))
                || fullscreen_changed;
            match self.apply_window_settings() {
                Ok(()) => {
                    if should_confirm {
                        self.begin_display_confirmation(previous);
                    } else {
                        self.save_settings();
                    }
                }
                Err(error) => {
                    let _restored = self.restore_display(previous);
                    self.ui_state
                        .set_status(format!("Could not change the window: {error}"), true);
                }
            }
        }
        if apply.audio {
            self.renderer.set_visual_style(
                self.effective_presentation().visual_style.shader_value(),
                self.ready_seconds,
            );
            self.update_audio_mix();
        }
        if apply.vsync {
            let interval = self
                .renderer
                .set_swap_interval(self.settings.vsync_enabled());
            self.bench.set_reported_swap_interval(interval);
        }
        if apply.graphics {
            // An explicit graphics change is a fresh request: a previous
            // failure of the same configuration must not hold it back, and a
            // re-selection repairs a renderer that holds an older one.
            self.failed_graphics = None;
            self.request_renderer_graphics();
        }
        // State-driven: even with nothing pending, the requested configuration
        // may differ from what the renderer holds (a commit that delivered an
        // older configuration, a cancelled transition, a failed renderer
        // apply). This schedules the outstanding work and is a handful of
        // comparisons when there is none.
        self.reconcile_graphics();
    }

    fn requested_graphics(&self) -> quality::GraphicsSpec {
        let mut spec = self.settings.graphics_spec();
        // Keep the current
        // world's lock until install_live_level commits the destination.
        spec.filtering = self.effective_presentation().texture_filtering;
        spec
    }

    /// The loaded map's authored locks; empty outside a map.
    fn presentation_locks(&self) -> level::PresentationLocks {
        self.current_level
            .as_ref()
            .map_or_default(|loaded| loaded.level.presentation)
    }

    /// The presentation this player should see right now.
    ///
    /// Every renderer, diagnostic and settings-screen path resolves through
    /// this one helper, so a map lock cannot affect one surface and not another.
    fn effective_presentation(&self) -> game::presentation::EffectivePresentation {
        game::presentation::resolve(self.settings, self.presentation_locks())
    }

    /// Applies exactly the loaded map's policy without changing saved settings.
    ///
    /// The destination lock is installed at the same boundary as the live world.
    fn apply_map_presentation(&mut self, locks: level::PresentationLocks) {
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
    fn reconcile_graphics(&mut self) {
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
    fn request_renderer_graphics(&mut self) {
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
    fn refresh_graphics_status_hint(&mut self) {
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

    fn set_bench_quality(&mut self, level: quality::QualityLevel) -> bool {
        self.settings
            .set_quality_for_map(level, self.ui_state.map_presentation)
    }

    /// Applies one scripted `PLACES_BENCH_GRAPHICS_CYCLE` change.
    ///
    /// Each entry goes through the same [`Settings`] setter the menu uses, so a
    /// direct advanced change is an override: it never cascades the overall
    /// quality preset, exactly as a menu change to that row would not.
    fn apply_bench_graphics_change(&mut self, change: bench::GraphicsChange) {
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

    fn apply_bench_lighting_actions(&mut self) {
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

    /// Performs one scripted window action from `PLACES_BENCH_WINDOW_CYCLE`.
    ///
    /// The action is a real SDL window operation â€” `set_size`, `minimize` or
    /// `restore` â€” so the platform emits its own resize/iconify events and the
    /// normal frame loop observes the resulting drawable size. Errors are
    /// ignored like every other benchmark override: the run continues and the
    /// resulting drawable is whatever the window now reports.
    fn apply_window_action(&mut self, action: bench::WindowAction) {
        let result: Result<(), String> = match action {
            bench::WindowAction::Resize(width, height) => self
                .window
                .set_size(width, height)
                .map_err(|error| error.to_string()),
            bench::WindowAction::Minimize => {
                if self.window.minimize() {
                    Ok(())
                } else {
                    Err(sdl3::get_error().to_string())
                }
            }
            bench::WindowAction::Restore => {
                if self.window.restore() {
                    Ok(())
                } else {
                    Err(sdl3::get_error().to_string())
                }
            }
            bench::WindowAction::Raise => {
                if self.window.raise() {
                    Ok(())
                } else {
                    Err(sdl3::get_error().to_string())
                }
            }
        };
        if let Err(error) = result {
            crate::engine::logging::warn_once(
                "bench-window-cycle",
                format!("PLACES_BENCH_WINDOW_CYCLE: window action failed: {error}"),
            );
        }
    }

    /// Applies the window mode and size to the live window.
    ///
    /// A windowed size that does not fit the work area is reduced to fit and
    /// adopted back into the settings, so restoring from fullscreen always
    /// lands on a usable window and the menu shows the real one.
    fn apply_window_settings(&mut self) -> Result<(), String> {
        let mode = self.settings.window_mode();
        match mode {
            WindowMode::Windowed => {
                let was_fullscreen = self.window.fullscreen_state() != FullscreenType::Off;
                self.window
                    .set_fullscreen(false)
                    .map_err(|error| error.to_string())?;
                if was_fullscreen && !self.window.sync() {
                    return Err("The window did not exit fullscreen".to_string());
                }
                self.window
                    .set_display_mode(None::<DisplayMode>)
                    .map_err(|error| error.to_string())?;
                let requested = self.settings.window_size();
                let fitted =
                    display::fit_window_to_bounds(requested, self.display_status.usable_bounds);
                self.window
                    .set_size(fitted.0, fitted.1)
                    .map_err(|error| error.to_string())?;
                if fitted != requested {
                    self.settings.adopt_window_size(fitted.0, fitted.1);
                }
            }
            WindowMode::Borderless => {
                self.window
                    .set_fullscreen(false)
                    .map_err(|error| error.to_string())?;
                self.window
                    .set_display_mode(None::<DisplayMode>)
                    .map_err(|error| error.to_string())?;
                self.window
                    .set_fullscreen(true)
                    .map_err(|error| error.to_string())?;
            }
            WindowMode::Fullscreen => {
                self.window
                    .set_fullscreen(false)
                    .map_err(|error| error.to_string())?;
                apply_exclusive_mode(self.window, self.video_subsystem, self.settings)?;
            }
        }
        if !self.window.sync() {
            return Err("The window mode did not settle before GPU admission".into());
        }
        let (width, height) = self.window.size_in_pixels();
        self.renderer
            .check_drawable_admission(DrawableSize::new(width, height))?;
        // The backend may report the pre-apply size for a frame; do not mistake
        // that for a player resize (see `refresh_display_status`).
        self.window_apply_in_flight = true;
        Ok(())
    }

    fn refresh_display_modes(&mut self, display: Option<Display>, display_id: u32) {
        let Some(active_display) = display else {
            self.display_status.display_id = 0;
            self.display_status.desktop_mode = None;
            self.display_status.modes.clear();
            return;
        };
        self.display_status.display_id = display_id;
        let desktop = active_display.get_mode().ok();
        let modes = active_display.get_fullscreen_modes().unwrap_or_default();
        self.display_status.desktop_mode = desktop.and_then(display_mode_info);
        self.display_status.modes = modes
            .iter()
            .copied()
            .filter_map(display_mode_info)
            .collect();
        if logging::verbose() {
            let mode_list = self
                .display_status
                .modes
                .iter()
                .map(|reported| reported.label())
                .collect::<Vec<_>>()
                .join(", ");
            logging::info(format!(
                "[display] monitor {display_id} desktop {} modes [{mode_list}]",
                self.display_status
                    .desktop_mode
                    .map_or_else(|| "unknown".to_string(), DisplayModeInfo::label),
            ));
        }
    }

    fn graphics_state(&self) -> display::GraphicsState {
        if self.current_level.is_none() {
            display::GraphicsState::Ready
        } else if self.failed_graphics == Some(self.requested_graphics()) {
            display::GraphicsState::Rejected
        } else if self.renderer.graphics_applied() != self.requested_graphics()
            || !self.renderer.graphics_transition_status().is_idle()
        {
            display::GraphicsState::Applying
        } else {
            display::GraphicsState::Ready
        }
    }

    /// Refreshes the actual window/display state the Display screen reports.
    ///
    /// The backend is the source of truth: a fullscreen request the platform
    /// refused, a manual window resize, a monitor move and a display or
    /// backing-scale change all show up here (and a manual resize is adopted
    /// into the settings, so the menu and the persisted configuration follow
    /// the real window).
    fn refresh_display_status(&mut self) {
        let mode = match self.window.fullscreen_state() {
            FullscreenType::Off => WindowMode::Windowed,
            FullscreenType::True | FullscreenType::Desktop => {
                if self.window.display_mode().is_some() {
                    WindowMode::Fullscreen
                } else {
                    WindowMode::Borderless
                }
            }
        };
        let window_size = self.window.size();
        let pixels = self.window.size_in_pixels();
        let drawable_admission = self
            .renderer
            .check_drawable_admission(DrawableSize::new(pixels.0, pixels.1));
        if let Err(error) = &drawable_admission {
            logging::warn_once(
                format!("refused-window-size:{}x{}", pixels.0, pixels.1),
                error.clone(),
            );
        }
        if mode == WindowMode::Windowed
            && drawable_admission.is_ok()
            && !self.window_apply_in_flight
            && window_size.0 > 0
            && window_size.1 > 0
            && window_size != self.settings.window_size()
        {
            self.settings
                .adopt_window_size(window_size.0, window_size.1);
        }
        self.window_apply_in_flight = false;
        let display = window_display(self.window, self.video_subsystem);
        let display_id = display.map_or(0, |handle| handle.to_ll().0);
        let previous_id = self.display_status.display_id;
        let display_changed = previous_id != 0 && previous_id != display_id;
        if self.display_refresh_due || previous_id != display_id {
            self.display_refresh_due = false;
            self.refresh_display_modes(display, display_id);
        }
        let usable_bounds = display.map_or((0, 0), usable_display_bounds);
        self.display_status.usable_bounds = if usable_bounds == (0, 0) {
            self.display_status.usable_bounds
        } else {
            usable_bounds
        };
        if display_changed && self.display_confirmation.is_some() {
            self.revert_display_mode();
        } else if display_changed
            && self.settings.window_mode() == WindowMode::Fullscreen
            && let Err(error) = self.apply_window_settings()
        {
            logging::warn(format!(
                "[display] the moved window could not enter its fullscreen mode: {error}"
            ));
            let _changed = self.settings.set_window_mode(WindowMode::Windowed);
        }
        self.display_status.mode = mode;
        self.display_status.present_mode = Some(self.renderer.presentation_mode());
        self.display_status.anisotropy_supported = self.renderer.anisotropy_supported();
        self.display_status.graphics = self.graphics_state();
        self.display_status.window_size = window_size;
        self.display_status.active_mode = self.window.display_mode().and_then(display_mode_info);

        // Report the logical and drawable sizes (and their ratio) once per
        // change when telemetry is on: this is the line that proves the
        // renderer is using Retina pixels rather than the logical window size.
        let (drawable_width, drawable_height) = self.window.size_in_pixels();
        self.display_status.drawable_size = (drawable_width, drawable_height);
        let logged = (
            window_size.0,
            window_size.1,
            drawable_width,
            drawable_height,
        );
        if logged != self.last_logged_window {
            self.last_logged_window = logged;
            self.trace.record(
                "window_size_observed",
                self.load_generation,
                &serde_json::json!({"logical":[window_size.0,window_size.1],
                    "drawable":[drawable_width,drawable_height],
                    "mode": mode.name()})
                .to_string(),
            );
            logging::info(format!(
                "[window] logical {}x{} | drawable {}x{} pixels | backing scale {:.1} | {}",
                window_size.0,
                window_size.1,
                drawable_width,
                drawable_height,
                if window_size.0 == 0 {
                    0.0_f64
                } else {
                    f64::from(drawable_width) / f64::from(window_size.0)
                },
                mode.label(),
            ));
        }
    }

    fn display_restore(&self) -> DisplayRestore {
        DisplayRestore {
            mode: self.display_status.mode,
            window_size: if self.display_status.mode == WindowMode::Windowed {
                self.display_status.window_size
            } else {
                self.settings.window_size()
            },
            position: self.window.position(),
            display_id: self.display_status.display_id,
            fullscreen: if self.display_status.mode == WindowMode::Fullscreen {
                self.display_status.active_mode
            } else {
                self.settings
                    .fullscreen_mode()
                    .map(|(w, h, hz)| DisplayModeInfo::new(w, h, hz))
            },
        }
    }

    fn begin_display_confirmation(&mut self, restore: DisplayRestore) {
        let expires = Instant::now()
            .checked_add(std::time::Duration::from_secs(u64::from(
                DISPLAY_CONFIRM_SECONDS,
            )))
            .unwrap_or_else(Instant::now);
        self.display_confirmation = Some(DisplayConfirmation { restore, expires });
        logging::info(format!(
            "[display] confirming {} from {}",
            self.settings.window_mode().label(),
            restore.mode.label()
        ));
    }

    fn confirm_display_mode(&mut self) {
        let Some(confirmation) = self.display_confirmation.as_ref() else {
            return;
        };
        if !self.window.sync() || Instant::now() >= confirmation.expires {
            self.revert_display_mode();
            return;
        }
        let (width, height) = self.window.size_in_pixels();
        if let Err(error) = self
            .renderer
            .check_drawable_admission(DrawableSize::new(width, height))
        {
            self.revert_display_mode();
            self.ui_state.set_status(error, true);
            return;
        }
        let monitor_matches = self
            .window
            .get_display()
            .is_ok_and(|display| display.to_ll().0 == confirmation.restore.display_id);
        let fullscreen = self.window.fullscreen_state() != FullscreenType::Off;
        let selected = self.window.display_mode().and_then(display_mode_info);
        let mode_matches = match self.settings.window_mode() {
            WindowMode::Windowed => {
                !fullscreen && self.window.size() == self.settings.window_size()
            }
            WindowMode::Borderless => fullscreen && selected.is_none(),
            WindowMode::Fullscreen => {
                fullscreen
                    && selected.map(|mode| (mode.width, mode.height, mode.refresh_millihz))
                        == self.settings.fullscreen_mode()
            }
        };
        if monitor_matches && mode_matches {
            self.display_confirmation = None;
            logging::info("[display] fullscreen change confirmed by input");
            self.save_settings();
        } else {
            self.revert_display_mode();
        }
    }

    fn revert_display_mode(&mut self) {
        let Some(confirmation) = self.display_confirmation.take() else {
            return;
        };
        logging::info("[display] fullscreen change not confirmed; restoring previous mode");
        if self.restore_display(confirmation.restore) {
            self.ui_state
                .set_status("Previous display mode restored", false);
        }
    }

    fn restore_display(&mut self, restore: DisplayRestore) -> bool {
        let original_display = self
            .video_subsystem
            .displays()
            .unwrap_or_default()
            .into_iter()
            .find(|display| display.to_ll().0 == restore.display_id);
        let fallback_display = window_display(self.window, self.video_subsystem);
        if let Some(display) = original_display.or(fallback_display) {
            self.display_status.usable_bounds = usable_display_bounds(display);
        }
        let mode = if original_display.is_some() {
            restore.mode
        } else {
            WindowMode::Windowed
        };
        let _changed = self.settings.set_window_mode(mode);
        self.settings
            .adopt_window_size(restore.window_size.0, restore.window_size.1);
        let (width, height, refresh) = restore.fullscreen.map_or((0, 0, 0), |exclusive| {
            (exclusive.width, exclusive.height, exclusive.refresh_millihz)
        });
        self.settings.adopt_fullscreen_mode(width, height, refresh);

        let _exited = self.window.set_fullscreen(false);
        let _synced = self.window.sync();
        if original_display.is_some() {
            let _positioned = self
                .window
                .set_position(restore.position.0.into(), restore.position.1.into());
        }
        let result = self.apply_window_settings();
        self.settings.clear_pending_window();
        match result {
            Ok(()) => {
                self.save_settings();
                original_display.is_some()
            }
            Err(error) => {
                let _fallback_changed = self.settings.set_window_mode(WindowMode::Windowed);
                let fallback = self.apply_window_settings();
                self.settings.clear_pending_window();
                if fallback.is_ok() {
                    self.save_settings();
                }
                self.ui_state.set_status(
                    format!("Could not restore the previous display mode: {error}"),
                    true,
                );
                false
            }
        }
    }

    fn update_display_confirmation(&mut self) {
        let Some(pending) = &self.display_confirmation else {
            self.ui_state.display_revert_seconds = None;
            return;
        };
        let remaining = pending.expires.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.ui_state.display_revert_seconds = None;
            self.revert_display_mode();
        } else {
            let partial_second = u64::from(remaining.subsec_nanos() != 0);
            self.ui_state.display_revert_seconds =
                Some(remaining.as_secs().saturating_add(partial_second));
        }
    }

    /// `PLACES_STATE_LOG=file.csv`: append the player state every few frames.
    ///
    /// Development diagnostics for control validation on a real machine; it
    /// never changes gameplay and is inert unless the variable is set.
    fn log_player_state(&mut self) {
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

    /// Pumps the SDL event queue for this frame.
    fn pump_events(&mut self) {
        while let Some(event) = self.event_pump.poll_event() {
            if !self.handle_event(&event) {
                break;
            }
        }
    }

    /// Reconciles SDL's relative mouse mode with the game state.
    ///
    /// Relative mode is on exactly while gameplay is active and the window has
    /// focus: every menu, the pause screen and a focus loss release the cursor,
    /// and regaining focus while Playing captures it again. The cursor is never
    /// warped. SDL is polled for the real state rather than caching what the
    /// last call asked for: a platform can drop relative mode on its own (a
    /// focus change, an OS capture change), and the mode is re-asserted on the
    /// next frame whenever it differs from the desired one.
    fn sync_mouse_capture(&mut self) {
        let chatting = self.multiplayer.presence.draft.is_some();
        let desired = !self.console.is_open()
            && !chatting
            && ((self.load_intent.is_none() && self.game.app_state() == AppState::Playing)
                || self.renderer.transition_frozen())
            && self.window_focused;
        let captured = self.sdl.mouse().relative_mouse_mode(self.window);
        if !desired || !captured {
            self.items.input.invalidate();
        }
        if captured != desired {
            self.sdl
                .mouse()
                .set_relative_mouse_mode(self.window, desired);
        }
        let text_input = self.video_subsystem.text_input();
        let wants_text =
            (chatting || self.console.is_open() || self.ui_state.multiplayer_name_draft.is_some())
                && self.window_focused;
        if text_input.is_active(self.window) != wants_text {
            if wants_text {
                text_input.start(self.window);
            } else {
                text_input.stop(self.window);
            }
        }
        if self.sdl.mouse().is_cursor_showing() == desired {
            self.sdl.mouse().show_cursor(!desired);
        }
    }

    fn sync_menu_pointer(&mut self) {
        self.ui_state.loading_map = self.startup == StartupPhase::Ready
            && matches!(self.load_intent, Some(LoadIntent::Play));
        self.ui_state.keep_selection_visible(self.game.app_state());
        self.ui_state.sync_pointer_context(
            self.game.app_state(),
            self.window.size(),
            self.window.size_in_pixels(),
            self.window_focused && self.startup == StartupPhase::Ready,
        );
    }

    /// All menu clicks use the rendered layout and the renderer's actual
    /// viewport conversion. No desktop coordinates or hard-coded DPI factor.
    fn menu_pointer_target(&self, x: f32, y: f32) -> Option<(ui::MenuLayout, [f32; 2])> {
        if !self.window_focused
            || self.renderer.transition_frozen()
            || self.startup != StartupPhase::Ready
            || self.game.app_state() == AppState::Playing
        {
            return None;
        }
        let (width, height) = self.window.size_in_pixels();
        let point = DrawableSize::new(width, height).window_to_ui(self.window.size(), [x, y])?;
        Some((
            ui::menu_layout(
                self.game.app_state(),
                self.ui_state,
                self.settings,
                self.display_status,
            ),
            point,
        ))
    }

    fn menu_hit(&self, x: f32, y: f32) -> Option<ui::MenuHit> {
        let (layout, point) = self.menu_pointer_target(x, y)?;
        layout.hit_test(point)
    }

    const fn is_mouse_motion(event: &Event) -> bool {
        matches!(
            event,
            Event::MouseMotion {
                timestamp: _,
                window_id: _,
                which: _,
                mousestate: _,
                x: _,
                y: _,
                xrel: _,
                yrel: _
            }
        )
    }

    fn handle_menu_pointer(&mut self, event: &Event) -> bool {
        if self.game.app_state() == AppState::Playing && Self::is_mouse_motion(event) {
            return false;
        }
        self.sync_menu_pointer();
        if let Event::MouseButtonDown {
            mouse_btn: MouseButton::Left,
            x,
            y,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
        }
        | Event::MouseButtonUp {
            mouse_btn: MouseButton::Left,
            x,
            y,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
        } = event
        {
            let hit = self.menu_hit(*x, *y);
            let down = matches!(
                event,
                Event::MouseButtonDown {
                    timestamp: _,
                    window_id: _,
                    which: _,
                    mouse_btn: _,
                    clicks: _,
                    x: _,
                    y: _
                }
            );
            if !down && self.ui_state.volume_drag_active() {
                self.update_volume_drag(*x, *y);
                self.finish_volume_drag();
            }
            if let Some(clicked) = self.ui_state.pointer.button(down, hit) {
                self.activate_menu_hit(clicked, *x, *y);
                self.sync_menu_pointer();
                self.sync_mouse_capture();
            }
            return true;
        }
        if self.game.app_state() == AppState::Playing {
            return false;
        }
        if self.handle_menu_motion(event) {
            return true;
        }
        if let Event::MouseWheel {
            y,
            direction,
            mouse_x,
            mouse_y,
            timestamp: _,
            window_id: _,
            which: _,
            x: _,
            integer_x: _,
            integer_y: _,
        } = event
        {
            if !self.ui_state.loading_map
                && !self.ui_state.volume_drag_active()
                && self.ui_state.rebinding_action.is_none()
                && y.is_finite()
                && *y != 0.0
                && let Some((layout, point)) = self.menu_pointer_target(*mouse_x, *mouse_y)
            {
                let hit = layout.hit_test(point);
                let flipped = *direction == MouseWheelDirection::Flipped;
                let step = if (*y > 0.0) == flipped { 1_i32 } else { -1_i32 };
                let state = self.game.app_state();
                if hit.is_some_and(|target| {
                    self.ui_state.details_open.is_some()
                        || matches!(target.intent, ui::MenuIntent::Page(_))
                }) {
                    self.ui_state.scroll_details(step);
                } else if hit.is_some()
                    || (matches!(
                        state,
                        AppState::Settings | AppState::PauseSettings | AppState::LocalGames
                    ) && layout.contains_scroll_area(point))
                {
                    self.ui_state.scroll_menu(state, step, &layout);
                }
            }
            return true;
        }
        false
    }

    fn handle_menu_motion(&mut self, event: &Event) -> bool {
        if self.window_focused && self.ui_state.volume_drag_active() {
            let window: &Window = self.window;
            match self
                .ui_state
                .handle_captured_volume_motion(self.settings, event, |point| {
                    Self::volume_track_x(window, point)
                }) {
                ui::CapturedVolumeMotion::Unhandled => {}
                ui::CapturedVolumeMotion::Held => return true,
                ui::CapturedVolumeMotion::Recovered { changed } => {
                    self.complete_volume_drag(changed);
                    return true;
                }
            }
        }
        if let Event::MouseMotion {
            x,
            y,
            xrel,
            yrel,
            timestamp: _,
            window_id: _,
            which: _,
            mousestate: _,
        } = event
        {
            // SDL emits stationary/synthetic events when capture changes. They
            // must not replace keyboard selection or hover on menu opening.
            if self.window_focused && (xrel.abs() > 0.0 || yrel.abs() > 0.0) {
                let hit = self.menu_hit(*x, *y);
                if self.ui_state.pointer.motion([*x, *y], hit)
                    && let Some(hovered) = hit
                    && matches!(
                        hovered.intent,
                        ui::MenuIntent::Activate | ui::MenuIntent::Adjust(_)
                    )
                {
                    self.ui_state
                        .select_menu_index(self.game.app_state(), hovered.index);
                }
            }
            return true;
        }
        false
    }

    fn volume_track_x(window: &Window, point: [f32; 2]) -> Option<f32> {
        let (width, height) = window.size_in_pixels();
        DrawableSize::new(width, height)
            .window_to_ui_unclipped(window.size(), point)
            .map(|[track_x, _]| track_x)
    }

    fn update_volume_drag(&mut self, x: f32, y: f32) {
        if let Some(track_x) = Self::volume_track_x(self.window, [x, y]) {
            self.ui_state.update_volume_drag(self.settings, track_x);
        }
    }

    fn finish_volume_drag(&mut self) {
        if self.ui_state.volume_drag_active() {
            let changed = self.ui_state.finish_volume_drag(self.settings);
            self.complete_volume_drag(changed);
        }
    }

    fn complete_volume_drag(&mut self, changed: bool) {
        self.sdl.mouse().capture(false);
        if changed {
            self.save_settings();
        }
    }

    fn activate_menu_hit(&mut self, clicked: ui::MenuHit, x: f32, y: f32) {
        match clicked.intent {
            ui::MenuIntent::RetryLoad => self.retry_after_unload(),
            ui::MenuIntent::Dismiss => {
                self.retry_source = None;
                self.ui_state.clear_status();
                self.ui_state.credits = None;
            }
            ui::MenuIntent::Details => {
                self.ui_state.details_open = self.ui_state.details_open.is_none().then_some(());
                self.ui_state.description_page = 0;
                self.ui_state.pointer.invalidate();
            }
            ui::MenuIntent::Page(direction) => self.ui_state.scroll_details(direction),
            ui::MenuIntent::Volume(control) => {
                self.ui_state.start_volume_drag(control, self.settings);
                self.ui_state
                    .select_menu_index(self.game.app_state(), clicked.index);
                self.sdl.mouse().capture(true);
                self.update_volume_drag(x, y);
            }
            ui::MenuIntent::CancelRebind => self.ui_state.cancel_rebinding(),
            ui::MenuIntent::CancelLoad => self.cancel_loading(),
            ui::MenuIntent::Scroll(direction) => {
                if let Some((layout, _)) = self.menu_pointer_target(x, y) {
                    self.ui_state
                        .scroll_menu(self.game.app_state(), direction, &layout);
                }
            }
            ui::MenuIntent::Activate | ui::MenuIntent::Adjust(_) => {
                if self.ui_state.multiplayer_name_draft.is_some() {
                    self.finish_multiplayer_name_edit(clicked.index == 0);
                    return;
                }
                self.ui_state
                    .select_menu_index(self.game.app_state(), clicked.index);
                if let ui::MenuIntent::Adjust(direction) = clicked.intent {
                    self.adjust_settings(direction);
                } else {
                    self.activate();
                }
            }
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

    fn handle_scripted_action(&mut self, received: actions::Received) -> bool {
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

    fn handle_graphics_key_release(&mut self, event: &Event) -> bool {
        matches!(self.load_intent, Some(LoadIntent::Graphics))
            && self.load_return_state == AppState::Playing
            && self.game.app_state() == AppState::Paused
            && self.window_focused
            && self
                .input_handler
                .handle_graphics_key_release(event, &self.settings.bindings)
    }

    fn handle_menu_window_event(&mut self, event: &Event) -> bool {
        if let Event::Display {
            timestamp: _,
            display: _,
            display_event: _,
        } = event
        {
            self.display_refresh_due = true;
            return true;
        }
        if let Event::Window {
            win_event,
            timestamp: _,
            window_id: _,
        } = event
        {
            if matches!(win_event, WindowEvent::DisplayChanged(_)) {
                self.display_refresh_due = true;
            }
            if matches!(win_event, WindowEvent::FocusLost | WindowEvent::FocusGained) {
                self.items
                    .input
                    .focus_changed(self.event_pump.mouse_state().left());
            }
            if matches!(win_event, WindowEvent::FocusLost) {
                self.window_focused = false;
                self.multiplayer.presence.roster = None;
                self.finish_volume_drag();
                self.game.reset_timing();
                self.close_console();
                // A key released while another window had focus may never
                // deliver its KeyUp. Releasing everything keeps a held Jump,
                // Crouch or Interact from surviving the refocus.
                self.input_handler.clear_gameplay_inputs();
            } else if matches!(win_event, WindowEvent::FocusGained) {
                self.window_focused = true;
                self.game.reset_timing();
                self.ui_state
                    .pointer
                    .focus(self.event_pump.mouse_state().left());
            }
            self.ui_state.pointer.invalidate();
            self.sync_mouse_capture();
            return true;
        }

        false
    }

    const fn display_input_confirms(event: &Event) -> bool {
        matches!(
            event,
            Event::KeyDown {
                timestamp: _,
                window_id: _,
                keycode: _,
                scancode: _,
                keymod: _,
                repeat: false,
                which: _,
                raw: _,
            } | Event::MouseButtonDown {
                timestamp: _,
                window_id: _,
                which: _,
                mouse_btn: _,
                clicks: _,
                x: _,
                y: _,
            }
        )
    }

    /// Handles one SDL event; returns `false` when the pump should stop.
    fn handle_event(&mut self, event: &Event) -> bool {
        self.observe_item_mouse(event);
        self.update_display_confirmation();
        if self.display_confirmation.is_some() && Self::display_input_confirms(event) {
            if input::pressed_key(event) == Some(Keycode::Escape) {
                self.revert_display_mode();
            } else {
                self.confirm_display_mode();
            }
            return true;
        }
        if self.release_local_roster(event) {
            return true;
        }
        if let Some(received) = self
            .actions
            .as_ref()
            .and_then(|actions| actions.receive(event))
        {
            if self.prop_hunt_active() && !received.action.available_during_round() {
                return true;
            }
            return self.handle_scripted_action(received);
        }

        if let Event::Quit { timestamp: _ } = event {
            self.game.stop();
            return false;
        }

        if self.handle_menu_window_event(event) {
            return true;
        }

        if self.map_import.busy() {
            return true;
        }

        if self.handle_menu_pointer(event) {
            return true;
        }

        if !self.window_focused || self.ui_state.volume_drag_active() {
            return true;
        }

        // During an explicit startup load, the preparation screen owns input.
        if self.startup != StartupPhase::Ready {
            return true;
        }

        if self.load_intent.is_some()
            && matches!(
                event,
                Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    repeat: false,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    keymod: _,
                    which: _,
                    raw: _
                }
            )
        {
            // A graphics transition owns no screen and blocks nothing, so
            // Escape backs out of whatever screen is showing (or resumes the
            // game) and leaves the transition running; it must never rewrite
            // the player's saved selection with a rolled-back value. A level
            // load is still cancellable.
            if !matches!(self.load_intent, Some(LoadIntent::Graphics)) {
                self.cancel_loading();
                return true;
            }
        }

        // A map load has one Cancel action; keyboard and pointer cannot
        // start another operation behind the loading panel.
        if self.ui_state.loading_map || self.handle_outcome_event(event) {
            return true;
        }

        // Rebinding consumes keyboard input before overlay/menu/gameplay keys.
        if let Some(action) = self.ui_state.rebinding_action {
            self.handle_rebinding_event(event, action);
            return true;
        }

        if self.handle_multiplayer_name_event(event)
            || self.handle_local_chat(event)
            || self.handle_graphics_key_release(event)
            || self.handle_console_event(event)
            || self.handle_menu_details_key(event)
            || self.local_roster_key(event)
        {
            return true;
        }

        // Development diagnostics share the normal native capture path and
        // never request a level rebuild or alter the player's settings.
        #[cfg(feature = "visual-diagnostics")]
        if !self.prop_hunt_active() && self.handle_visual_diagnostic_event(event) {
            return true;
        }

        // Performance overlay toggle with '-' key (hidden by default, reserved
        // so it can never also be a gameplay binding)
        if let Event::KeyDown {
            keycode: Some(Keycode::Minus | Keycode::KpMinus),
            repeat: false,
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            which: _,
            raw: _,
        } = event
        {
            let visible = !self.perf_overlay.is_visible();
            self.sync_gpu_timing(visible);
            self.perf_overlay.set_visible(visible);
            return true;
        }

        self.handle_player_or_menu_event(event)
    }

    fn handle_player_or_menu_event(&mut self, event: &Event) -> bool {
        // Modals own navigation independently of gameplay bindings.
        if self.game.app_state() == AppState::Playing && !self.ui_state.status_is_error {
            // 3. Gameplay active (AppState::Playing)
            if let Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } = event
            {
                self.input_handler.clear_gameplay_inputs();
                self.multiplayer.presence.roster = None;
                self.game.handle_escape(); // Opens Pause menu
            } else if !self.gameplay_controls_blocked() {
                if self.prop_hunt_active() || !self.handle_tool_key(event) {
                    if self.presentation.pending_input.is_some()
                        && self.gameplay_active()
                        && crate::game::input::pressed_control(event, &self.settings.bindings)
                            .is_some()
                        && let Some(id) = self.presentation.pending_input.take()
                    {
                        self.trace.mark("input_accepted", id);
                    }
                    self.input_handler
                        .handle_gameplay_event(event, &self.settings.bindings);
                }
            } else if self.game.can_retry_after_death() {
                self.input_handler
                    .handle_gameplay_event(event, &self.settings.bindings);
            } else {
                self.input_handler.clear_gameplay_inputs();
            }
            if Self::is_mouse_motion(event) {
                return true;
            }
        } else if let Some(nav) = InputHandler::poll_menu_nav_event(event) {
            self.ui_state.pointer.keyboard();
            self.handle_menu_nav(nav);
        }
        self.sync_menu_pointer();
        self.sync_mouse_capture();
        true
    }

    fn handle_menu_details_key(&mut self, event: &Event) -> bool {
        if self.ui_state.resume_offer.is_none()
            && self.game.app_state() == AppState::LevelSelect
            && !self.ui_state.status_is_modal()
            && !self.ui_state.loading_map
            && matches!(
                event,
                Event::KeyDown {
                    keycode: Some(Keycode::Tab),
                    repeat: false,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    keymod: _,
                    which: _,
                    raw: _
                }
            )
        {
            self.ui_state.details_open = (self.ui_state.details_open.is_none()
                && self.ui_state.level_select_idx < self.ui_state.level_entries.len())
            .then_some(());
            self.ui_state.description_page = 0;
            self.ui_state.pointer.invalidate();
            return true;
        }
        false
    }

    fn handle_guidance_event(&mut self, event: &Event) -> bool {
        if self.message.is_none() {
            return false;
        }

        if let Event::KeyDown {
            keycode: Some(key),
            repeat: false,
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            which: _,
            raw: _,
        } = event
        {
            let rows = self
                .message
                .as_ref()
                .map_or(0, |(_, lines)| ui::wrap_guidance(lines).len());
            match ui::guidance_navigation(*key, self.message_page, rows) {
                ui::GuidanceNavigation::Page(page) => {
                    self.message_page = page;
                    return true;
                }
                ui::GuidanceNavigation::Ignored => return true,
                ui::GuidanceNavigation::Dismiss => {}
            }
            self.message = None;

            self.input_handler.clear_gameplay_inputs();
            self.items.input.invalidate();
            self.game.reset_timing();
            self.trace_world("guidance_dismissed");
        }
        true
    }

    fn handle_outcome_event(&mut self, event: &Event) -> bool {
        self.reconcile_local_chat();
        if crate::game::input::pressed_key(event) == Some(Keycode::Escape)
            && self.game.app_state() == AppState::Playing
            && self.message.is_none()
            && self.outcome.is_none()
            && !self.console.is_open()
            && self.cinematic_controls_blocked()
        {
            self.game.entities_mut().cancel_cinematic();
            self.effective_camera = None;
            self.subtitles.clear();
            self.reconcile_cinematic_input();
            self.publish_frame_camera();
            self.trace_world("cinematic_closed");
            return true;
        }
        if crate::game::input::pressed_key(event) == Some(Keycode::F1)
            && self.game.app_state() == AppState::Playing
            && self.outcome.is_none()
            && self.message.is_none()
            && self.multiplayer.presence.draft.is_none()
            && !self.gameplay_controls_blocked()
        {
            self.subtitles.guidance_requested = Some(());
            self.game.request_hint();
            let _transition_accepted = self.apply_world_commands(false);
            return true;
        }
        let cinematic = self.cinematic_controls_blocked();
        if self.game.app_state() == AppState::Playing
            && self.message.is_none()
            && self.outcome.is_none()
            && !self.console.is_open()
            && self.multiplayer.presence.draft.is_none()
            && crate::game::input::pressed_key(event)
                .is_some_and(|key| self.subtitles.navigate(key, cinematic))
        {
            return true;
        }
        if self.handle_guidance_event(event) {
            return true;
        }
        if self.outcome.is_some() {
            if let Event::KeyDown {
                keycode: Some(Keycode::Return),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } = event
            {
                self.outcome = None;
                self.game.reset_to_spawn();
                self.synchronize_physical_player();
                let groups = self.current_level.as_ref().map_or_default(|loaded| {
                    loaded
                        .level
                        .props
                        .iter()
                        .filter_map(|prop| {
                            prop.physics.as_ref().and_then(|p| p.reset_group.clone())
                        })
                        .collect::<std::collections::BTreeSet<_>>()
                });
                for group in groups {
                    self.reset_item_group(&group);
                }
                self.flashlight = flashlight::Power::Off;
                self.input_handler.clear_gameplay_inputs();
                self.reconcile_gameplay_reset();
                self.trace_world("run_restarted");
            } else if let Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } = event
            {
                self.outcome = None;
                self.goto(AppState::MainMenu);
            }
            return true;
        }

        false
    }

    /// Consumes the reserved development selector key after rebinding.
    #[cfg(feature = "visual-diagnostics")]
    fn handle_visual_diagnostic_event(&mut self, event: &Event) -> bool {
        if let Event::KeyDown {
            keycode: Some(Keycode::F8),
            repeat: false,
            timestamp: _,
            window_id: _,
            scancode: _,
            keymod: _,
            which: _,
            raw: _,
        } = event
        {
            self.renderer.cycle_visual_diagnostic();
            true
        } else {
            false
        }
    }

    /// Handles a key while the Controls screen is waiting for a binding.
    fn handle_rebinding_event(&mut self, event: &Event, action: &str) {
        if let Some(key) = input::pressed_key(event) {
            if key == Keycode::Escape {
                self.ui_state.cancel_rebinding();
            } else {
                let key_str = keycode_to_str(key);
                match self.settings.bindings.set_key(action, &key_str) {
                    Ok(()) => {
                        let label = crate::game::settings::action_label(action);
                        self.ui_state
                            .set_status(format!("Bound {label} to [{key_str}]"), false);
                        self.save_settings();
                    }
                    Err(err) => {
                        self.ui_state.set_status(err, true);
                    }
                }
                self.ui_state.rebinding_action = None;
            }
        }
    }

    const fn handle_credits_nav(&mut self, nav: MenuNavEvent) -> bool {
        if self.ui_state.credits.is_none() {
            return false;
        }
        if matches!(nav, MenuNavEvent::Activate | MenuNavEvent::Back) {
            self.ui_state.credits = None;
            self.ui_state.pointer.invalidate();
        }
        true
    }

    /// Dispatches one menu navigation event for the current screen.
    fn handle_menu_nav(&mut self, nav: MenuNavEvent) {
        self.checkpoints.waiting = None;
        if let Some(confirm) = self.ui_state.restore_confirmation {
            match nav {
                MenuNavEvent::Activate => self.activate_settings(),
                MenuNavEvent::Back => self.ui_state.cancel_restore_defaults(),
                MenuNavEvent::Up | MenuNavEvent::Down => {
                    self.ui_state.restore_confirmation = Some(!confirm);
                }
                MenuNavEvent::Left | MenuNavEvent::Right => {}
            }
            return;
        }
        if self.ui_state.resume_offer.is_some() {
            match nav {
                MenuNavEvent::Activate => self.activate_checkpoint_offer(),
                MenuNavEvent::Back => {
                    self.ui_state.resume_offer = None;
                    self.checkpoints.offered = None;
                }
                MenuNavEvent::Up | MenuNavEvent::Left => {
                    self.ui_state.resume_index = menu_prev(self.ui_state.resume_index, 3);
                }
                MenuNavEvent::Down | MenuNavEvent::Right => {
                    self.ui_state.resume_index = menu_next(self.ui_state.resume_index, 3);
                }
            }
            return;
        }
        if self.ui_state.status_is_modal() {
            if self.ui_state.load_retry.is_some() && matches!(nav, MenuNavEvent::Activate) {
                self.retry_after_unload();
                return;
            }
            if matches!(nav, MenuNavEvent::Activate | MenuNavEvent::Back) {
                self.retry_source = None;
            }
            match nav {
                MenuNavEvent::Activate | MenuNavEvent::Back => self.ui_state.clear_status(),
                MenuNavEvent::Up | MenuNavEvent::Left => {
                    self.ui_state.status_page = self.ui_state.status_page.saturating_sub(1);
                }
                MenuNavEvent::Down | MenuNavEvent::Right => {
                    self.ui_state.scroll_details(1);
                }
            }
            return;
        }
        if self.handle_credits_nav(nav) {
            return;
        }
        if self.ui_state.details_open.is_some() {
            match nav {
                MenuNavEvent::Activate | MenuNavEvent::Back => self.ui_state.details_open = None,
                MenuNavEvent::Up | MenuNavEvent::Left => self.ui_state.scroll_details(-1),
                MenuNavEvent::Down | MenuNavEvent::Right => self.ui_state.scroll_details(1),
            }
            self.ui_state.pointer.invalidate();
            return;
        }
        if self.join_menu_nav(nav) {
            return;
        }
        match nav {
            MenuNavEvent::Up | MenuNavEvent::Down => {
                let up = matches!(nav, MenuNavEvent::Up);
                if self.game.app_state() == AppState::LevelSelect {
                    self.ui_state.move_level_row(up);
                } else {
                    self.cycle_selection(up);
                }
            }
            MenuNavEvent::Left | MenuNavEvent::Right => {
                let left = matches!(nav, MenuNavEvent::Left);
                if matches!(
                    self.game.app_state(),
                    AppState::LevelSelect | AppState::LocalGames
                ) {
                    self.cycle_selection(left);
                } else {
                    self.adjust_settings(if left { -1 } else { 1 });
                }
            }
            MenuNavEvent::Activate => self.activate(),
            MenuNavEvent::Back => {
                if self.game.app_state() == AppState::LocalGames {
                    self.goto(AppState::LevelSelect);
                    return;
                }
                let in_settings = matches!(
                    self.game.app_state(),
                    AppState::Settings | AppState::PauseSettings
                );
                if in_settings && !self.settings_back() {
                    // A sub-page stepped back to the Settings root.
                } else {
                    self.game.handle_escape();
                    self.reconcile_local_regroup();
                }
            }
        }
    }

    /// Moves the current menu's selection, wrapping at both ends.
    const fn cycle_selection(&mut self, up: bool) {
        let level_count = self
            .ui_state
            .level_entries
            .len()
            .saturating_add(ui::EXPLORE_ACTION_COUNT);
        match (self.game.app_state(), up) {
            (AppState::MainMenu, true) => {
                self.ui_state.main_menu_idx =
                    menu_prev(self.ui_state.main_menu_idx, MAIN_MENU_ITEM_COUNT);
            }
            (AppState::MainMenu, false) => {
                self.ui_state.main_menu_idx =
                    menu_next(self.ui_state.main_menu_idx, MAIN_MENU_ITEM_COUNT);
            }
            (AppState::LevelSelect, true) => {
                self.ui_state.level_select_idx =
                    menu_prev(self.ui_state.level_select_idx, level_count);
            }
            (AppState::LevelSelect, false) => {
                self.ui_state.level_select_idx =
                    menu_next(self.ui_state.level_select_idx, level_count);
            }
            (AppState::LocalGames, _) => {
                let games = &mut self.ui_state.local_games;
                let count = games.item_count();
                games.selection = if up {
                    menu_prev(games.selection, count)
                } else {
                    menu_next(games.selection, count)
                };
            }
            (AppState::Paused, true) => {
                self.ui_state.pause_menu_idx = menu_prev(
                    self.ui_state.pause_menu_idx,
                    self.ui_state.pause_action_count(),
                );
            }
            (AppState::Paused, false) => {
                self.ui_state.pause_menu_idx = menu_next(
                    self.ui_state.pause_menu_idx,
                    self.ui_state.pause_action_count(),
                );
            }
            (AppState::Settings | AppState::PauseSettings, true) => {
                let count = self
                    .ui_state
                    .settings_page
                    .item_count(self.ui_state.advanced_expanded);
                self.ui_state.settings_idx = menu_prev(self.ui_state.settings_idx, count);
            }
            (AppState::Settings | AppState::PauseSettings, false) => {
                let count = self
                    .ui_state
                    .settings_page
                    .item_count(self.ui_state.advanced_expanded);
                self.ui_state.settings_idx = menu_next(self.ui_state.settings_idx, count);
            }
            (AppState::Playing, _) => {}
        }
    }

    /// Left/right adjusts values only. Actions require explicit activation.
    fn adjust_settings(&mut self, direction: i32) {
        if matches!(
            self.game.app_state(),
            AppState::Settings | AppState::PauseSettings
        ) {
            let page = self.ui_state.settings_page;
            let index = self.ui_state.settings_idx;
            if activate_settings_item(
                page,
                index,
                self.ui_state,
                self.settings,
                self.display_status,
                direction,
            ) == SettingsAction::Save
            {
                self.save_settings();
            }
        }
    }

    /// Validate the proposed AA, not the renderer's last accepted mode.
    /// Both immediate saves and the frame-driven graphics path use this gate.
    fn admit_settings_anti_aliasing(&mut self) -> bool {
        let (width, height) = self.window.size_in_pixels();
        match self.renderer.try_set_anti_aliasing(
            self.settings.anti_aliasing,
            DrawableSize::new(width, height),
        ) {
            Ok(()) => true,
            Err(error) => {
                self.settings.anti_aliasing = self.renderer.anti_aliasing();
                self.ui_state.set_status(error, true);
                false
            }
        }
    }

    /// Persists settings after a change, surfacing a failure to the player.
    fn save_settings(&mut self) {
        if self.settings.window_apply_pending()
            || self.display_confirmation.is_some()
            || !self.admit_settings_anti_aliasing()
        {
            return;
        }
        let (width, height) = self.window.size_in_pixels();
        if let Err(error) = self
            .renderer
            .check_drawable_admission(DrawableSize::new(width, height))
        {
            self.ui_state.set_status(error, true);
            return;
        }
        self.update_local_game_description();
        if let Err(error) = self.settings.save() {
            self.ui_state
                .set_status(settings_save_problem(&error), true);
        }
    }

    /// Backs out of Settings one level.
    ///
    /// A sub-page (Graphics/Display/Controls) returns to the Settings root and
    /// returns `false`; the root returns `true`, which means "leave the
    /// screen". This is what makes Escape walk the section tree before it
    /// resumes the game.
    fn settings_back(&mut self) -> bool {
        if self.ui_state.settings_page == SettingsPage::Root {
            true
        } else {
            self.ui_state.settings_page = SettingsPage::Root;
            self.ui_state.settings_idx = 0;
            self.ui_state.clear_status();
            false
        }
    }

    /// Activates the selected item on the current menu.
    fn activate(&mut self) {
        if self.ui_state.local_games.join.is_some() {
            self.activate_join_dialog();
            return;
        }
        if self.ui_state.resume_offer.is_some() {
            self.activate_checkpoint_offer();
            return;
        }
        match self.game.app_state() {
            AppState::MainMenu => self.activate_main_menu(),
            AppState::LevelSelect => self.activate_level_select(),
            AppState::LocalGames => self.activate_local_game(),
            AppState::Paused => self.activate_pause_menu(),
            AppState::Settings | AppState::PauseSettings => self.activate_settings(),
            AppState::Playing => {}
        }
    }

    /// Activates one Settings row: opens a section, leaves the screen or
    /// adjusts/rebinds the selected option.
    fn activate_settings(&mut self) {
        if self.ui_state.restore_confirmation.is_some() {
            if self.ui_state.resolve_restore_defaults(self.settings) {
                self.save_settings();
            }
            return;
        }
        let page = self.ui_state.settings_page;
        let index = self.ui_state.settings_idx;
        let action = activate_settings_row(
            page,
            index,
            self.ui_state,
            self.settings,
            self.display_status,
        );
        match action {
            SettingsAction::Save => self.save_settings(),
            SettingsAction::EditMultiplayerName => self.edit_multiplayer_name(),
            SettingsAction::Open(next) => {
                self.ui_state.settings_page = next;
                self.ui_state.settings_idx = 0;
                // The Advanced group starts collapsed on every newly opened
                // settings screen; the expansion state is session UI only.
                self.ui_state.advanced_expanded = false;
                self.ui_state.clear_status();
            }
            SettingsAction::Back => {
                if self.settings_back() {
                    let target = if self.game.app_state() == AppState::PauseSettings {
                        AppState::Paused
                    } else {
                        AppState::MainMenu
                    };
                    self.goto(target);
                }
            }
            SettingsAction::None => {}
        }
    }

    /// Switches screens, dropping any status line that belonged to the old one.
    ///
    /// Without this, "FOV updated" from Settings would appear on the level list
    /// and "Load failed: ..." would appear in Settings, because one `UiState`
    /// field backs every screen's status line.
    fn goto(&mut self, state: AppState) {
        self.checkpoints.waiting = None;
        self.close_console();
        self.close_local_chat();
        if self.load_intent.is_some() && state == AppState::Playing {
            return;
        }
        if self.load_intent.is_some() && state == AppState::MainMenu {
            self.cancel_loading();
        }
        if matches!(self.load_intent, Some(LoadIntent::Graphics)) {
            self.load_return_state = state;
        }
        if self.game.app_state() != state {
            self.ui_state.cancel_restore_defaults();
            self.ui_state.clear_status();
            self.ui_state.multiplayer_name_draft = None;
            if self.game.app_state() == AppState::LevelSelect {
                self.map_import.leave();
            }
            if self.game.app_state() == AppState::LocalGames {
                self.close_local_games();
            }
        }
        if state == AppState::MainMenu
            && matches!(
                self.game.app_state(),
                AppState::Playing | AppState::Paused | AppState::PauseSettings
            )
        {
            self.unload_world_for_menu();
            self.mark_main_menu_ready();
        }
        self.game.set_app_state(state);
        self.reconcile_local_regroup();
    }

    fn sync_fixture_state(&mut self) {
        self.reconcile_guest_shared_lights();
        let toggles = self.game.take_light_toggles();
        if !toggles.is_empty() {
            self.audio.light_toggles(&toggles);
            self.renderer.apply_light_toggles(&toggles);
        }
    }

    fn track_retired_world(&mut self) {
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

    fn unload_world_for_menu(&mut self) {
        self.checkpoints.waiting = None;
        self.prop_hunt_reset();
        // Hosts are closed by stop_local_host so its Hosting status owns the
        // graceful Leave frame. Calling the generic stop path first would
        // cancel the worker and turn the guest's confirmed exit into a lost
        // connection.
        if self.is_local_guest() {
            self.stop_local_session(true);
        }
        self.stop_local_host();
        self.effective_camera = None;
        self.elevator_cargo = elevator_cargo::Ledger::default();
        self.renderer.end_transition();
        self.elevator_arrival = None;
        self.linked_arrival = None;
        self.retry_source = None;
        self.startup = StartupPhase::Preparing;
        self.track_retired_world();
        self.loader.cancel();
        self.renderer.cancel_prepared_install();
        self.pending_commit = None;
        self.load_source = None;
        self.load_intent = None;
        self.load_phase = None;
        self.failed_graphics = None;
        self.presentation.pending_scene = None;
        self.presentation.pending_graphics = None;
        self.presentation.pending_input = None;
        self.ui_state.loading_map = false;
        self.ui_state.current_map = None;
        self.audio.clear_world();
        self.console_runtime = console::runtime::Runtime::default();
        self.unload_items();
        self.game
            .reset_level(Vec3::ZERO, 0.0, game::CollisionWorld::default());
        self.renderer.unload_level();
        *self.current_level = None;
        self.multiplayer.joined_archive = None;
        self.checkpoints.live_revision = None;
        self.displayed_lease = None;
        self.flashlight = flashlight::Power::Off;
        self.outcome = None;
        self.message = None;
        self.subtitles.clear();
        self.subtitles.guidance_requested = None;
        self.ready_frames = 0;
        self.ready_seconds = 0.0;
        self.input_handler.clear_gameplay_inputs();
        if let Err(error) = self.loader.release_retained() {
            logging::warn(error);
        }
        self.apply_map_presentation(level::PresentationLocks::default());
        self.trace_world("world_unloaded");
    }

    /// Main menu actions.
    fn activate_main_menu(&mut self) {
        match self.ui_state.main_menu_idx {
            0 => {
                // Discover newly installed external packages when Explore opens.
                self.goto(AppState::LevelSelect);
                self.refresh_explore();
            }
            1 => {
                self.ui_state.settings_page = SettingsPage::Root;
                self.ui_state.settings_idx = 0;
                // Every newly opened settings screen starts with the Advanced
                // group collapsed; the state is never persisted.
                self.ui_state.advanced_expanded = false;
                self.goto(AppState::Settings);
            }
            2 => self.open_level_editor(),
            3 => self.game.stop(),
            _ => {}
        }
    }

    fn open_level_editor(&mut self) {
        if !self.game.is_running() {
            return;
        }
        // Play Export runs under the original editor's lifetime and isolated
        // user paths. Closing the player returns to that open document.
        if editor_owned_player() {
            self.game.stop();
            return;
        }
        match Self::bundled_editor() {
            Ok(command) => {
                self.editor_launch = Some(command);
                self.game.stop();
            }
            Err(error) => {
                self.ui_state
                    .set_status(format!("Could not open the level editor: {error}"), true);
                self.ui_state.pointer.invalidate();
            }
        }
    }

    fn bundled_editor() -> Result<Command, String> {
        let game = std::env::current_exe()
            .map_err(|error| format!("Cannot locate the Places executable: {error}"))?;
        let editor = game.with_file_name(if cfg!(windows) {
            "places-editor.exe"
        } else {
            "places-editor"
        });
        if !editor.symlink_metadata().is_ok_and(|info| info.is_file()) {
            return Err("The editor is missing from this installation. Reinstall Places.".into());
        }
        let assets = crate::engine::paths::assets()?;
        let mut command = Command::new(editor);
        let _configured = command
            .arg("--notify-ready")
            .arg("--game")
            .arg(game)
            .arg("--asset-root")
            .arg(assets)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // CREATE_NO_WINDOW keeps the console tool's terminal off the desktop.
            let _flags = command.creation_flags(0x0800_0000);
        }
        Ok(command)
    }

    /// Refreshes the cached level names from the manager.
    fn refresh_level_entries(&mut self) {
        self.ui_state.description_index = None;
        self.ui_state.level_entries = level_entry_names(self.level_manager);
        self.ui_state.level_select_idx = self.ui_state.level_select_idx.min(
            self.ui_state
                .level_entries
                .len()
                .saturating_add(ui::EXPLORE_ACTION_COUNT.saturating_sub(1)),
        );
        self.ui_state.keep_selection_visible(AppState::LevelSelect);
    }

    /// Level list: load the selected level, import packs, or go back.
    fn activate_level_select(&mut self) {
        let num_levels = self.level_manager.menu_entries().len();
        let selected = self.ui_state.level_select_idx;
        match selected.cmp(&num_levels) {
            // One of the installed levels: load it.
            Ordering::Less => {
                if let Some(entry) = self.level_manager.get_menu_entry(selected).cloned()
                    && !self.map_import.defer_selection(&entry)
                {
                    self.offer_checkpoint(entry);
                }
            }
            Ordering::Equal => self.choose_import_file(),
            Ordering::Greater if selected == num_levels.saturating_add(1) => self.import_levels(),
            Ordering::Greater if selected == num_levels.saturating_add(2) => {
                if let Err(error) = open_import_folder() {
                    self.ui_state.set_status(error, true);
                }
            }
            Ordering::Greater if selected == num_levels.saturating_add(ui::SEARCH_LOCAL_ACTION) => {
                self.search_local_games();
            }
            Ordering::Greater => self.goto(AppState::MainMenu),
        }
    }

    /// Queues or reuses a level load without blocking event dispatch.
    fn load_level_at(&mut self, index: usize) -> bool {
        self.checkpoints.resume = None;
        let Some(entry) = self.level_manager.get_entry(index).cloned() else {
            return false;
        };
        self.try_request_load(loading::Source::entry(entry), LoadIntent::Play)
    }

    fn request_load(&mut self, source: loading::Source, intent: LoadIntent) {
        let _accepted = self.try_request_load(source, intent);
    }

    fn reusable_scene(&self, source: &loading::Source) -> Option<loading::Displayed> {
        self.displayed_lease
            .as_ref()?
            .reusable(self.current_level.as_ref()?, source)
    }

    /// Returns whether the loader accepted the request or reused a preparation.
    fn try_request_load(&mut self, source: loading::Source, intent: LoadIntent) -> bool {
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
        diagnostics::record(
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
    const fn clear_loading_inputs(&mut self, graphics: bool) {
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
            && self.multiplayer.active_temporary().is_none()
            && self.multiplayer.presence.travel != Some(id)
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

    fn retry_after_unload(&mut self) {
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

    fn cancel_loading(&mut self) {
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
        self.finish_local_travel(self.load_generation);
        self.trace.record("cancel", self.load_generation, "");
        self.trace_world("load_cancelled");
    }

    fn prepare_startup_pipelines(&mut self) -> bool {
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

    fn advance_loading(&mut self) {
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
                    let Some((resumed, checkpoint)) =
                        self.prepare_resume_or_report(id, &mut prepared)
                    else {
                        return;
                    };
                    self.trace_preparation_result(id, &prepared);
                    if let Err(error) = self.check_prepared_admission(id, intent, &prepared) {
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
                    if physical.is_some() {
                        self.renderer.stage_item_sheets();
                    }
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
        prepared: &loading::PreparedWorld,
    ) -> Result<(), String> {
        self.check_shared_admission(
            id,
            intent,
            &prepared.loaded.level,
            prepared.characters.characters().len(),
        )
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
            let upload = self.renderer.advance_prepared_install();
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
    fn recover_from_preparation_failure(&mut self, id: u64, error: &str) {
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
        self.finish_local_travel(id);
    }

    fn notify_upload(&mut self) -> Result<(), String> {
        self.ui_state.loading_step = self.ui_state.loading_step.max(5);
        if let (Some(actions), Some(pending)) = (&self.actions, &self.pending_commit) {
            actions.notify(&format!("upload:{}", pending.loaded.level.id))
        } else {
            Ok(())
        }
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
            "water_depth_level": self.game.water_depth_level(), "water_jump": self.game.water_exit.is_some(),
            "water_exit_support": self.game.water_exit.map(|exit| exit.support_y),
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

    fn trace_world(&mut self, event: &str) {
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

    fn record_world_snapshot(&mut self, event: &str) {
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

    fn install_resumed_game(
        &mut self,
        resumed: Option<Box<Game>>,
        collision: game::PreparedCollision,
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
        checkpoint: Option<crate::game::checkpoint::Snapshot>,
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

    fn apply_launch_overrides(&mut self, intent: LoadIntent, resuming_checkpoint: bool) {
        if self.launch_overrides {
            self.launch_overrides = false;
            if matches!(intent, LoadIntent::Play)
                && !resuming_checkpoint
                && !self.prop_hunt_active()
            {
                if let Ok(value) = std::env::var("PLACES_PLAY_HERE") {
                    let result = game::play_spawn::Pose::parse(&value)
                        .ok_or_else(|| "Invalid Play here launch pose".to_string())
                        .and_then(|pose| {
                            self.game.apply_play_pose(pose)?;
                            if !self
                                .items
                                .world
                                .player_pose_clear(item_runtime::player_context(self.game))
                            {
                                return Err(
                                    "Play here: a standing player overlaps a physical prop".into(),
                                );
                            }
                            Ok(pose)
                        });
                    match result {
                        Ok(pose) => {
                            *self.spawn_pos = pose.eye;
                            *self.spawn_yaw = pose.yaw;
                            logging::event(format!(
                                "[editor-play-here] eye={:?} yaw={} pitch={}",
                                pose.eye, pose.yaw, pose.pitch
                            ));
                        }
                        Err(error) => {
                            self.fatal_error = Some(error);
                            self.game.stop();
                            return;
                        }
                    }
                } else if let Some(spawn) = spawn_override_from_env() {
                    apply_spawn_override(self.game, self.spawn_pos, self.spawn_yaw, spawn);
                }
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
            self.prop_hunt_reset();
        }
        let guard = self.checkpoints.resume.take().map(|resume| resume.package);
        game::checkpoint::PackageGuard::through_commit(guard, || {
            self.install_loaded_world(pending);
        });
        if let Err(error) = self.install_shared_layout(generation) {
            self.multiplayer.pending_join = None;
            self.local_gameplay_error(error);
            return;
        }
        self.local_world_committed(generation);
        self.finish_local_travel(generation);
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
                self.cancel_pending_host_join();
            }
            self.checkpoints.live_revision = Some(revision);
        }
        *self.current_level = Some(loaded);
        self.apply_map_presentation(presentation);
    }

    fn set_installed_spawn(
        &mut self,
        level: &crate::engine::level::LevelDef,
        collision: &game::PreparedCollision,
        resumed: Option<&Game>,
    ) {
        if let Some(arrival) = resumed.filter(|_| self.linked_arrival.is_some()) {
            *self.spawn_pos = arrival.spawn_position();
            *self.spawn_yaw = arrival.player_yaw;
        } else {
            let floor = resumed.map_or_else(|| collision.floor(), |candidate| &candidate.floor);
            *self.spawn_pos = game::installed_spawn(level, floor);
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
        let resuming_checkpoint = checkpoint.is_some();
        let mut install_timer = perf::loading::StageTimer::new("game-install");
        self.trace.record("gpu_ready", id, &loaded.level.id);
        logging::info(format!("[loading] committed {}", loaded.level.id));
        self.failed_graphics = None;
        self.load_intent = None;
        if matches!(intent, LoadIntent::Graphics) {
            self.game.set_app_state(self.load_return_state);
        } else {
            if loaded.prop_hunt.is_none() {
                spawn_level_demonstration(self.renderer, &loaded);
            }
            install_timer.step("dynamic-content");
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
            if loaded.prop_hunt.is_none() {
                self.update_item_triggers(true);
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
        self.apply_launch_overrides(intent, resuming_checkpoint);
        self.ui_state.loading_step = ui::LOADING_STEPS;
        install_timer.step("finalize");
        self.trace.mark("game_installed", id);
        self.trace_world("world_committed");
        self.trace.record("ready", id, "");
        self.write_nav_debug(true);
    }

    /// Writes the developer navigation/AI inspection files when
    /// `PLACES_NAV_DEBUG` names a directory.
    ///
    /// The dump is generated from the live [`crate::engine::nav::NavMesh`] and
    /// [`crate::engine::ai::AiWorld`] the game is querying, not from a separate model,
    /// so it shows exactly the cells, regions, portals, paths, goals, contacts
    /// and catch radii the AI acts on. `force` writes the mesh once per world
    /// install; the AI state is refreshed periodically.
    fn write_nav_debug(&mut self, force: bool) {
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

    /// Pause menu actions for the current visit.
    fn activate_pause_menu(&mut self) {
        match self.ui_state.pause_menu_idx {
            0 => {
                self.input_handler.clear_gameplay_inputs();
                self.goto(AppState::Playing);
            }
            1 => {
                self.ui_state.settings_page = SettingsPage::Root;
                self.ui_state.settings_idx = 0;
                // Every newly opened settings screen starts with the Advanced
                // group collapsed; the state is never persisted.
                self.ui_state.advanced_expanded = false;
                self.goto(AppState::PauseSettings);
            }
            2 => self.goto(AppState::MainMenu),
            3 => self.toggle_local_host(),
            4 if self.ui_state.local_host_status.can_regroup() => self.request_local_regroup(),
            _ => {}
        }
    }

    fn sync_menu_images(&mut self) {
        if self.game.app_state() != AppState::LevelSelect
            || self.ui_state.resume_offer.is_some()
            || self.ui_state.loading_map
            || self.ui_state.status_is_modal()
            || self.ui_state.credits.is_some()
            || self.startup != StartupPhase::Ready
        {
            self.renderer.set_ui_images(Vec::new());
            return;
        }
        let selected = self.ui_state.level_select_idx;
        if self.ui_state.description_index != Some(selected) {
            self.ui_state.level_description.clear();
            self.ui_state.description_index = None;
        }
        let mut layout = ui::menu_layout(
            self.game.app_state(),
            self.ui_state,
            self.settings,
            self.display_status,
        );
        if self.ui_state.details_open.is_some() {
            layout.rows.clear();
        }
        let rows = layout.rows.iter().map(|row| row.index).collect();
        let Some(cards) = self.map_import.cards(self.level_manager, selected, rows) else {
            self.renderer.set_ui_images(Vec::new());
            return;
        };
        self.ui_state.description_index = Some(selected);
        if self.ui_state.level_description != cards.description {
            self.ui_state
                .level_description
                .clone_from(&cards.description);
            self.ui_state.description_page = 0;
        }
        let images = layout
            .rows
            .iter()
            .filter_map(|row| {
                Some(render::UiImage {
                    bounds: ui::level_icon_bounds(row),
                    image: std::sync::Arc::clone(cards.images.get(&row.index)?),
                })
            })
            .collect();
        self.renderer.set_ui_images(images);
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
        ) && let Some(game::CarriedItemTarget::Repair(target)) =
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
    fn capture_ready_screen(&mut self, world_ready: bool, frame_begin: Instant) {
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
    fn frame_camera(&self) -> render::RenderCamera {
        self.effective_camera
            .map_or_else(|| self.select_frame_camera(), |(camera, _)| camera)
    }

    fn listener_pose(&self) -> (Vec3, Vec3) {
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

    fn select_frame_camera(&self) -> render::RenderCamera {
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

    fn sync_gpu_timing(&mut self, overlay_visible: bool) {
        let settling = self.auto_quality.sampling() && self.auto_gameplay();
        self.renderer.set_gpu_timing_requested(
            overlay_visible || self.bench.enabled() || self.trace.is_recording() || settling,
        );
        self.perf_overlay.set_gpu_timing(self.renderer.gpu_timing());
    }

    fn trace_presentation(&mut self, ready: bool, presented: bool) {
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

    fn render_and_present(&mut self, frame_begin: Instant, frame_update_done: Instant) {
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

/// Logs the effective runtime settings at startup when telemetry is enabled.
///
/// This is the line that makes a startup override visible: it reports what the
/// process is really running with, not what the saved file says.
fn log_effective_settings(settings: &Settings) {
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

/// Opens only the resolved import directory, without a shell or arbitrary command.
fn open_import_folder() -> Result<(), String> {
    let directory = crate::engine::paths::user()?.imports();
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    let _child = std::process::Command::new(program)
        .arg(&directory)
        .spawn()
        .map_err(|error| format!("Cannot open {}: {error}", directory.display()))?;
    Ok(())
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
            diagnostics::show_notice("Places could not start", &message);
        }
        return Err(message.into());
    }
    if dispatch_paths_cli(args)? || dispatch_list_levels_cli(args)? {
        return Ok(());
    }
    let interrupted = diagnostics::start();
    startup_timer.step("journal");
    let result = run_desktop(interrupted);
    let error = result.as_ref().err().map(ToString::to_string);
    if let Some(message) = error.as_deref() {
        diagnostics::show_notice("Places could not continue", message);
    }
    diagnostics::finish(error.as_deref());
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

fn begin_player_trace() -> perf::loading::LoadTrace {
    let mut trace = perf::loading::LoadTrace::new();
    trace.record("entry", 0, "");
    perf::startup_begin();
    trace
}

fn log_ready_catalog(manager: &loader::LevelManager) {
    log_asset_catalog(manager);
    perf::startup_mark("asset catalog");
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
    diagnostics::previous_session_notice(interrupted);
    let menu_background = std::env::var_os("PLACES_LEVEL")
        .is_none()
        .then(game::menu_background::MenuBackground::preload_poster);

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
        campaign: crate::game::campaign::CampaignSave::default(),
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
        elevator_cargo: elevator_cargo::Ledger::default(),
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
