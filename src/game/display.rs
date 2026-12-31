//! Desktop display configuration: window modes, monitor modes, and the
//! work-area fitting rule.
//!
//! Everything here is pure except [`DisplayStatus`], which is a snapshot of
//! what the windowing backend reports. Keeping the policy pure means the
//! resolution list and the fit rule are unit-testable without creating a
//! window, while `main` owns the actual SDL calls.
//!
//! ## Window size versus drawable size
//!
//! Windowed sizes here are **logical window dimensions** (what the player sees
//! and drags). On a Retina/high-DPI display the GPU drawable is larger — see
//! [`crate::engine::render::DrawableSize`] — and the renderer always uses the
//! drawable for viewports, framebuffers and projection. Exclusive fullscreen
//! modes retain their reported physical pixels and are never mixed with the
//! logical window size.

use crate::game::settings::{DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, Settings, WindowMode};

/// Common window client sizes in logical pixels, independent of fullscreen modes.
const WINDOW_SIZES: [(u32, u32); 15] = [
    (960, 540),
    (1024, 768),
    (1280, 720),
    (1280, 800),
    (1366, 768),
    (1440, 900),
    (1600, 900),
    (1920, 1080),
    (1920, 1200),
    (2560, 1080),
    (2560, 1440),
    (2560, 1600),
    (3440, 1440),
    (3840, 2160),
    (5120, 1440),
];

/// One fullscreen display mode reported by the active monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DisplayModeInfo {
    /// Physical mode width in pixels.
    pub width: u32,
    /// Physical mode height in pixels.
    pub height: u32,
    /// Refresh rate in thousandths of a hertz; zero when unreported.
    pub refresh_millihz: u32,
}

impl DisplayModeInfo {
    #[must_use]
    pub const fn new(width: u32, height: u32, refresh_millihz: u32) -> Self {
        Self {
            width,
            height,
            refresh_millihz,
        }
    }

    /// Player-facing mode label (`3840 x 2160 @ 60 Hz`).
    #[must_use]
    pub fn label(self) -> String {
        let size = format_resolution((self.width, self.height));
        match self.refresh_millihz {
            0 => size,
            refresh if refresh % 1000 == 0 => format!("{size} @ {} Hz", refresh / 1000),
            refresh if refresh % 10 == 0 => {
                format!(
                    "{size} @ {}.{:02} Hz",
                    refresh / 1000,
                    (refresh % 1000) / 10
                )
            }
            refresh => format!("{size} @ {}.{:03} Hz", refresh / 1000, refresh % 1000),
        }
    }

    /// Compact label (`3840x2160@60`) for the one-line monitor summary.
    #[must_use]
    pub fn compact_label(self) -> String {
        let size = format!("{}x{}", self.width, self.height);
        match self.refresh_millihz {
            0 => size,
            refresh if refresh % 1000 == 0 => format!("{size}@{}", refresh / 1000),
            refresh if refresh % 10 == 0 => {
                format!("{size}@{}.{:02}", refresh / 1000, (refresh % 1000) / 10)
            }
            refresh => format!("{size}@{}.{:03}", refresh / 1000, refresh % 1000),
        }
    }
}

/// State of the requested bundle while the resident world can still differ.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GraphicsState {
    #[default]
    Ready,
    Applying,
    Rejected,
}

/// A snapshot of the display configuration the window is actually running on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DisplayStatus {
    /// Windowed, borderless or exclusive fullscreen, as the backend currently
    /// reports it (not just what `settings.json` asks for).
    pub mode: WindowMode,
    /// Surface mode selected by the renderer, once the window is running.
    pub present_mode: Option<&'static str>,
    pub graphics: GraphicsState,
    pub anisotropy_supported: bool,
    /// Actual logical window size.
    pub window_size: (u32, u32),
    /// Actual drawable size in physical pixels.
    pub drawable_size: (u32, u32),
    /// The active display's usable work area, in logical pixels. `(0, 0)` when
    /// the backend could not report it.
    pub usable_bounds: (u32, u32),
    /// Opaque backend display identity, for detecting a monitor move.
    pub display_id: u32,
    /// The active monitor's current desktop mode in physical pixels.
    pub desktop_mode: Option<DisplayModeInfo>,
    /// The exclusive mode actually in force, when one is active.
    pub active_mode: Option<DisplayModeInfo>,
    pub modes: Vec<DisplayModeInfo>,
}

impl Default for DisplayStatus {
    fn default() -> Self {
        Self {
            mode: WindowMode::default(),
            present_mode: None,
            graphics: GraphicsState::Ready,
            anisotropy_supported: true,
            window_size: (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT),
            drawable_size: (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT),
            usable_bounds: (0, 0),
            display_id: 0,
            desktop_mode: None,
            active_mode: None,
            modes: Vec::new(),
        }
    }
}

impl DisplayStatus {
    /// The mode list including the desktop and active modes when the backend
    /// omits them from its fullscreen list.
    #[must_use]
    pub fn fullscreen_choices(&self) -> Vec<DisplayModeInfo> {
        let mut choices = self.modes.clone();
        for mode in [self.desktop_mode, self.active_mode].into_iter().flatten() {
            if !choices.contains(&mode) {
                choices.push(mode);
            }
        }
        choices.sort_unstable();
        choices.dedup();
        choices
    }

    /// The available window sizes: familiar sizes that fit this monitor, plus
    /// the actual current size (including a manually resized window).
    #[must_use]
    pub fn resolution_choices(&self, current: (u32, u32)) -> Vec<(u32, u32)> {
        let mut choices = WINDOW_SIZES
            .into_iter()
            .filter(|size| fits(*size, self.usable_bounds))
            .collect::<Vec<_>>();
        if !choices.contains(&current) {
            choices.push(current);
        }
        choices.sort_unstable();
        choices.dedup();
        choices
    }

    /// Unique resolutions reported by the active display, regardless of refresh rate.
    #[must_use]
    pub fn fullscreen_resolutions(&self) -> Vec<(u32, u32)> {
        let mut resolutions = self
            .fullscreen_choices()
            .into_iter()
            .map(|mode| (mode.width, mode.height))
            .collect::<Vec<_>>();
        resolutions.sort_unstable();
        resolutions.dedup();
        resolutions
    }

    /// The supported refresh rates at one exclusive fullscreen resolution.
    #[must_use]
    pub fn fullscreen_refresh_choices(&self, size: (u32, u32)) -> Vec<DisplayModeInfo> {
        self.fullscreen_choices()
            .into_iter()
            .filter(|mode| (mode.width, mode.height) == size)
            .collect()
    }

    /// The mode the active monitor currently uses.
    #[must_use]
    pub fn current_mode(&self) -> Option<DisplayModeInfo> {
        self.active_mode.or(self.desktop_mode)
    }
}

/// True when `size` fits inside `bounds`.
///
/// A zero bounds axis means "unknown" and matches everything, so a backend that
/// cannot report a work area never hides the standard modes.
#[must_use]
pub const fn fits(size: (u32, u32), bounds: (u32, u32)) -> bool {
    (bounds.0 == 0 || size.0 <= bounds.0) && (bounds.1 == 0 || size.1 <= bounds.1)
}

/// The windowed size a left/right input selects from `choices`.
///
/// Returns `None` when `choices` is empty (which [`DisplayStatus::resolution_choices`]
/// never produces); a current size that is not in the list selects the nearest
/// entry instead of being stuck.
#[must_use]
pub fn step_resolution(
    choices: &[(u32, u32)],
    current: (u32, u32),
    direction: i32,
) -> Option<(u32, u32)> {
    if choices.is_empty() {
        return None;
    }
    let index = choices
        .iter()
        .position(|size| *size == current)
        .unwrap_or_else(|| nearest_resolution_index(choices, current));
    let next = if direction < 0_i32 {
        index
            .checked_sub(1)
            .unwrap_or_else(|| choices.len().saturating_sub(1))
    } else {
        let next = index.saturating_add(1);
        if next < choices.len() { next } else { 0 }
    };
    choices.get(next).copied()
}

#[must_use]
pub fn step_display_mode(
    choices: &[DisplayModeInfo],
    current: Option<DisplayModeInfo>,
    direction: i32,
) -> Option<DisplayModeInfo> {
    if choices.is_empty() {
        return None;
    }
    let index = current
        .and_then(|mode| choices.iter().position(|candidate| *candidate == mode))
        .unwrap_or(0);
    let next = if direction < 0_i32 {
        index
            .checked_sub(1)
            .unwrap_or_else(|| choices.len().saturating_sub(1))
    } else {
        let next = index.saturating_add(1);
        if next < choices.len() { next } else { 0 }
    };
    choices.get(next).copied()
}

/// Selects the fullscreen mode to apply.
///
/// The saved mode wins only when the active monitor reports it. Otherwise the
/// monitor's current desktop mode is used, exactly like the fallback rule for a
/// moved window or a disconnected display.
#[must_use]
pub fn select_fullscreen_mode(
    choices: &[DisplayModeInfo],
    saved: Option<(u32, u32, u32)>,
    current: Option<DisplayModeInfo>,
) -> Option<DisplayModeInfo> {
    if let Some((width, height, refresh)) = saved {
        let mut matches = choices.iter().copied().filter(|mode| {
            mode.width == width
                && mode.height == height
                && (refresh == 0 || mode.refresh_millihz == refresh)
        });
        if refresh == 0 {
            if let Some(best) = matches.max_by_key(|mode| mode.refresh_millihz) {
                return Some(best);
            }
        } else if let Some(mode) = matches.next() {
            return Some(mode);
        }
    }
    current.or_else(|| choices.last().copied())
}

/// Index of the choice closest to `current` by width, then height.
fn nearest_resolution_index(choices: &[(u32, u32)], current: (u32, u32)) -> usize {
    let mut best = 0usize;
    let mut best_distance = u64::MAX;
    for (index, size) in choices.iter().enumerate() {
        let width = u64::from(size.0.abs_diff(current.0));
        let height = u64::from(size.1.abs_diff(current.1));
        let distance = width
            .saturating_mul(width)
            .saturating_add(height.saturating_mul(height));
        if distance < best_distance {
            best_distance = distance;
            best = index;
        }
    }
    best
}

/// Reduces `size` until it fits inside `bounds`, preserving its aspect ratio.
///
/// A window that would not fit its display is created at a smaller size rather
/// than partly off-screen. The result is never zero-sized; an unknown (`0`)
/// bounds axis or a zero-sized input leaves the size alone.
#[must_use]
pub fn fit_window_to_bounds(size: (u32, u32), bounds: (u32, u32)) -> (u32, u32) {
    let (width, height) = size;
    if width == 0 || height == 0 {
        return (DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT);
    }
    let (max_width, max_height) = bounds;
    if max_width == 0 || max_height == 0 {
        return (width, height);
    }
    if width <= max_width && height <= max_height {
        return (width, height);
    }
    let scale =
        (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height));
    let fitted_width = scale_edge(width, scale).min(max_width);
    let fitted_height = scale_edge(height, scale).min(max_height);
    (fitted_width.max(1), fitted_height.max(1))
}

/// Scales one window edge, flooring to a whole pixel and never to zero.
fn scale_edge(edge: u32, factor: f64) -> u32 {
    let scaled = (f64::from(edge) * factor).floor();
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The floored nonnegative dimension is clamped within 1..=u32::MAX before conversion."
    )]
    // `edge` is a `u32` and `factor` is in `(0, 1]`, so the product is in
    // `[0, u32::MAX]` and non-negative; the clamp only guards the fractional
    // rounding.
    let clamped = scaled.clamp(1.0, f64::from(u32::MAX)) as u32;
    clamped
}

/// The display string for one windowed size (`1920 x 1080`).
///
/// The bitmap font is ASCII, so a plain `x` is used rather than `×`.
#[must_use]
pub fn format_resolution(size: (u32, u32)) -> String {
    format!("{} x {}", size.0, size.1)
}

/// The requested exclusive mode if available, otherwise the current display mode.
#[must_use]
pub fn requested_fullscreen_mode(
    settings: &Settings,
    status: &DisplayStatus,
) -> Option<DisplayModeInfo> {
    select_fullscreen_mode(
        &status.fullscreen_choices(),
        settings.fullscreen_mode(),
        status.current_mode(),
    )
}

/// The selected window size or exclusive fullscreen resolution, without refresh rate.
#[must_use]
pub fn resolution_label(settings: &Settings, status: &DisplayStatus) -> String {
    match settings.window_mode() {
        WindowMode::Windowed => format_resolution(settings.window_size()),
        WindowMode::Borderless => "Desktop (automatic)".to_string(),
        WindowMode::Fullscreen => requested_fullscreen_mode(settings, status).map_or_else(
            || "Unavailable".to_string(),
            |mode| format_resolution((mode.width, mode.height)),
        ),
    }
}

/// Refresh is selectable only in exclusive mode; other modes follow the desktop.
#[must_use]
pub fn refresh_label(settings: &Settings, status: &DisplayStatus) -> String {
    let mode = match settings.window_mode() {
        WindowMode::Fullscreen => requested_fullscreen_mode(settings, status),
        WindowMode::Windowed | WindowMode::Borderless => status.current_mode(),
    };
    match mode.map_or(0, |selected| selected.refresh_millihz) {
        0 => "Automatic".to_string(),
        refresh if refresh % 1000 == 0 => format!("{} Hz", refresh / 1000),
        refresh if refresh % 10 == 0 => {
            format!("{}.{:02} Hz", refresh / 1000, (refresh % 1000) / 10)
        }
        refresh => format!("{}.{:03} Hz", refresh / 1000, refresh % 1000),
    }
}

/// One monitor line: the current mode, with the desktop mode only when it
/// differs.
#[must_use]
pub fn monitor_label(status: &DisplayStatus) -> String {
    match (status.current_mode(), status.desktop_mode) {
        (Some(current), Some(desktop)) if current == desktop => {
            format!("{} desktop", current.compact_label())
        }
        (Some(current), Some(desktop)) => format!(
            "{}x{}/{}x{}",
            current.width, current.height, desktop.width, desktop.height
        ),
        (Some(current), None) => current.compact_label(),
        (None, Some(desktop)) => format!("Desktop {}", desktop.compact_label()),
        (None, None) => "Unavailable".to_string(),
    }
}
