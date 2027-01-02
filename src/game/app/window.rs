//! SDL window creation, display selection, confirmation and rollback.

use super::{
    Bench, Display, DisplayMode, DisplayModeInfo, DrawableSize, FrameLoop, FullscreenType, Instant,
    Renderer, Sdl, Settings, VideoSubsystem, Window, WindowMode, bench, display, logging, perf,
};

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
pub(super) fn create_sdl_and_window(
    settings: &mut Settings,
) -> Result<(Sdl, VideoSubsystem, Window), String> {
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

/// Builds the renderer for the initial level and applies the persisted texture
/// filtering plus the three benchmark submission switches.
///
/// The switches keep the level build, the batching, the draw order and the
/// shader identical and change exactly one submission decision each, which is
/// how a single build measures what culling, indexing and vertex packing are
/// each worth on real hardware.
pub(super) fn create_renderer(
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
pub(super) fn configure_vsync(renderer: &mut Renderer, bench: &mut Bench, settings: &Settings) {
    let swap_interval = renderer.set_swap_interval(settings.vsync_enabled());
    bench.set_reported_swap_interval(swap_interval);
}

#[derive(Clone, Copy)]
struct DisplayRestore {
    mode: WindowMode,
    window_size: (u32, u32),
    position: (i32, i32),
    display_id: u32,
    fullscreen: Option<DisplayModeInfo>,
}

pub(super) struct DisplayConfirmation {
    restore: DisplayRestore,
    expires: Instant,
}

const DISPLAY_CONFIRM_SECONDS: u32 = 10;

impl FrameLoop<'_> {
    /// Applies the subsystem updates a settings change owes.
    ///
    /// This is the only place the menu's mutations reach the renderer or the
    /// window: `activate_settings_item` updates the authoritative [`Settings`]
    /// and records what that implies, and this performs the minimum work for
    /// each affected system. Nothing here reloads a level or resets the game:
    /// a graphics rebuild re-uploads GPU resources from the level definition
    /// already resident, leaving the player, camera and pause state untouched.
    pub(super) fn apply_pending_settings(&mut self) {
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

    /// Performs one scripted window action from `PLACES_BENCH_WINDOW_CYCLE`.
    ///
    /// The action is a real SDL window operation â€” `set_size`, `minimize` or
    /// `restore` â€” so the platform emits its own resize/iconify events and the
    /// normal frame loop observes the resulting drawable size. Errors are
    /// ignored like every other benchmark override: the run continues and the
    /// resulting drawable is whatever the window now reports.
    pub(super) fn apply_window_action(&mut self, action: bench::WindowAction) {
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
    pub(super) fn refresh_display_status(&mut self) {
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

    pub(super) fn confirm_display_mode(&mut self) {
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

    pub(super) fn revert_display_mode(&mut self) {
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

    pub(super) fn update_display_confirmation(&mut self) {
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
}
