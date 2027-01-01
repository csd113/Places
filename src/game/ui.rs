use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::engine::font::{get_char_uv, get_white_uv};
use crate::engine::level::PresentationLocks;
use crate::engine::render::{DrawableSize, Vertex};
use crate::game::AppState;
use crate::game::display::{
    DisplayStatus, GraphicsState, format_resolution, monitor_label, refresh_label,
    requested_fullscreen_mode, resolution_label, select_fullscreen_mode, step_display_mode,
    step_resolution,
};
use crate::game::multiplayer::lobby::{Choice, Phase, Snapshot};
use crate::game::multiplayer::{
    DownloadRetention, LanLifecycle, LocalGame, PackageOffer, PlayerName,
};
use crate::game::settings::{AudioVolume, KeyBindings, Settings, WindowMode};

mod health;
pub(crate) use health::pistol_ammo_label;
pub use health::{
    append_flashlight_status, append_pistol_ammo, append_player_health, flashlight_status,
};
mod menu;
pub(crate) use menu::{
    CapturedVolumeMotion, EXPLORE_ACTION_COUNT, PAUSE_ACTION_COUNT, SEARCH_LOCAL_ACTION,
    level_icon_bounds, lobby_icon_bounds,
};
mod subtitles;
pub(crate) use subtitles::Subtitles;
mod pointer;
pub use menu::{MenuHit, MenuIntent, MenuLayout, menu_layout};
pub use pointer::MenuPointer;

/// Which Settings screen is open.
///
/// The root is a table of contents; the sections group the actual
/// options. Both entry points (the main menu's Settings and the pause menu's
/// Settings) share this screen, so the page is state, not a separate
/// `AppState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    /// Settings sections, Restore Defaults and Back.
    #[default]
    Root,
    /// Rendering and visual-quality options.
    Graphics,
    /// Window mode and resolution.
    Display,
    /// Volume levels and mute.
    Audio,
    /// Bindings and control preferences.
    Controls,
    /// Local multiplayer identity, appearance and download preferences.
    Multiplayer,
}

impl SettingsPage {
    /// Page title drawn at the top of the panel.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Root => "SETTINGS",
            Self::Graphics => "GRAPHICS",
            Self::Display => "DISPLAY",
            Self::Audio => "AUDIO",
            Self::Controls => "CONTROLS",
            Self::Multiplayer => "MULTIPLAYER",
        }
    }

    /// Number of selectable rows on this page.
    ///
    /// Advanced adds scene scale, textures, filtering, reflections and character shadows.
    #[must_use]
    pub const fn item_count(self, advanced_expanded: bool) -> usize {
        match self {
            Self::Root => SETTINGS_SECTIONS.len().saturating_add(3),
            Self::Audio => 8,
            Self::Display => 6,
            Self::Multiplayer => 4,
            Self::Graphics => {
                if advanced_expanded {
                    16
                } else {
                    11
                }
            }
            Self::Controls => KeyBindings::ACTIONS.len().saturating_add(7),
        }
    }
}

/// One selectable row on a Settings page.
///
/// The row list is the single source of truth for both drawing and behaviour:
/// [`activate_settings_item`] dispatches on the row's [`SettingsRowKind`], so a
/// row can never do something other than what it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsRow {
    pub label: String,
    pub value: String,
    pub kind: SettingsRowKind,
}

/// What activating or adjusting a row does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsRowKind {
    /// A value changed with left/right (Enter adjusts one step too).
    Value(SettingsValue),
    /// The Graphics page's collapsible Advanced group header.
    ///
    /// Enter/Activate expands or collapses the group; left/right is ignored.
    /// The expansion state is session-only UI state, never persisted.
    Advanced,
    /// A player-rebindable gameplay binding.
    Binding(&'static str),
    /// Edit the name shown to other local players.
    MultiplayerName,
    /// Toggle whether new multiplayer downloads are retained.
    KeepDownloadedMaps,
    /// A section entry that opens another page.
    Open(SettingsPage),
    /// Restore every persisted preference to its default.
    RestoreDefaults,
    /// Open the credits panel without leaving Settings.
    Credits,
    /// Leave the screen (or return to the root page).
    Back,
}

/// The adjustable options, named so behaviour never depends on a row index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsValue {
    PlayerColour,
    GraphicsQuality,
    AutoQuality,
    RenderScale,
    Textures,
    VisualStyle,
    Bloom,
    AntiAliasing,
    Blood,
    Reflections,
    RealCharacterSelfShadows,
    Lighting,
    Vsync,
    Filtering,
    WindowMode,
    Resolution,
    RefreshRate,
    OutputResolution,
    Monitor,
    SpatialAudio,
    Volume(AudioVolume),
    Mute,
    LookSpeedH,
    LookSpeedV,
    InvertLook,
    DeveloperConsole,
    MouseSensitivity,
    WalkSpeed,
    Fov,
}

/// What activating a Settings row asks the screen to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    /// No persisted preference changed.
    None,
    /// Persist the adjusted preference.
    Save,
    /// Leave Settings (the root page's Back row).
    Back,
    /// Open another Settings page.
    Open(SettingsPage),
    /// Open the Multiplayer Name editor.
    EditMultiplayerName,
}

/// The row owns the gesture until release or focus loss, regardless of hover.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VolumeDrag {
    control: AudioVolume,
    initial: f32,
}

#[derive(Debug, Clone, Hash)]
pub(super) enum LobbyView {
    Picking {
        count: usize,
        selected: Vec<usize>,
        checking: bool,
    },
    Room {
        choices: std::sync::Arc<[Choice]>,
        host: bool,
        state: Option<Snapshot>,
    },
}

impl LobbyView {
    pub(super) fn choices(&self) -> Option<&[Choice]> {
        match self {
            Self::Picking {
                count: _,
                selected: _,
                checking: _,
            } => None,
            Self::Room {
                choices,
                host: _,
                state: _,
            } => Some(choices),
        }
    }

    pub(super) fn count(&self) -> usize {
        match self {
            Self::Picking {
                count,
                selected: _,
                checking: _,
            } => *count,
            Self::Room {
                choices,
                state: _,
                host: _,
            } => choices.len(),
        }
    }

    pub(super) fn primary(&self) -> bool {
        match self {
            Self::Picking {
                count: _,
                selected: _,
                checking: _,
            } => true,
            Self::Room {
                host,
                state,
                choices: _,
            } => {
                *host
                    && state
                        .as_ref()
                        .is_some_and(|snapshot| snapshot.phase == Phase::Waiting)
            }
        }
    }
}

#[derive(Debug, Clone, Default, Hash)]
pub(super) struct LocalGames {
    pub(super) lobby: Option<LobbyView>,
    pub(super) entries: Vec<LocalGame>,
    pub(super) selection: usize,
    pub(super) searching: bool,
    scroll: usize,
    pub(super) join: Option<JoinDialog>,
}

impl LocalGames {
    fn rows(&self) -> usize {
        self.lobby
            .as_ref()
            .map_or(self.entries.len(), LobbyView::count)
    }

    pub(super) fn item_count(&self) -> usize {
        self.lobby.as_ref().map_or_else(
            || self.entries.len().saturating_add(3),
            |view| {
                view.count()
                    .saturating_add(1)
                    .saturating_add(usize::from(view.primary()))
            },
        )
    }
}

#[derive(Debug, Clone, Default, Hash)]
pub(super) enum LocalHostStatus {
    #[default]
    Closed,
    Open,
    Hosting(PlayerName),
    Joining,
    Guest(PlayerName),
    Stopped(String),
}

impl LocalHostStatus {
    pub(super) const fn can_regroup(&self) -> bool {
        matches!(self, Self::Guest(_))
    }
}

impl From<&LanLifecycle> for LocalHostStatus {
    fn from(lifecycle: &LanLifecycle) -> Self {
        match lifecycle {
            LanLifecycle::Closed => Self::Closed,
            LanLifecycle::HostOpen => Self::Open,
            LanLifecycle::Hosting(name) => Self::Hosting(name.clone()),
            LanLifecycle::GuestJoining => Self::Joining,
            LanLifecycle::Guest(name) => Self::Guest(name.clone()),
            LanLifecycle::Stopped(message) => Self::Stopped(message.clone()),
        }
    }
}

#[derive(Debug, Clone, Hash)]
pub(super) enum JoinStage {
    Contacting,
    Consent {
        offer: PackageOffer,
        retention: DownloadRetention,
    },
    Downloading {
        offer: PackageOffer,
        received: u64,
    },
    Verifying,
    AwaitingHost,
}

#[derive(Debug, Clone, Hash)]
pub(super) struct JoinDialog {
    pub(super) stage: JoinStage,
    pub(super) download_selected: bool,
}

impl JoinDialog {
    pub(super) const fn new(stage: JoinStage) -> Self {
        Self {
            stage,
            download_selected: false,
        }
    }

    pub(super) const fn can_download(&self) -> bool {
        matches!(
            self.stage,
            JoinStage::Consent {
                offer: _,
                retention: _
            }
        )
    }
}

/// Reading, geometry, collision, characters, visibility and GPU installation.
pub(super) const LOADING_STEPS: u8 = 6;

/// Menu selection state across screens.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub resume_offer: Option<(String, bool)>,
    pub resume_index: usize,
    pub main_menu_idx: usize,
    pub level_select_idx: usize,
    pub pause_menu_idx: usize,
    pub settings_idx: usize,
    /// Which Settings page is open (the root by default).
    pub settings_page: SettingsPage,
    /// Time left to keep the current display mode before automatic rollback.
    pub(crate) display_revert_seconds: Option<u64>,
    /// Whether the Graphics page's Advanced group is expanded.
    ///
    /// Session-only UI state: collapsed by default, reset whenever a Settings
    /// screen is opened, and never persisted. Texture Filtering and Reflections
    /// are hidden while collapsed.
    pub advanced_expanded: bool,
    /// The loaded map's presentation locks. Empty outside a map and while the
    /// player is on a menu background.
    pub map_presentation: PresentationLocks,
    pub rebinding_action: Option<&'static str>,
    pub status_message: Option<String>,
    /// True when [`Self::status_message`] describes a failure, so screens can
    /// colour it without parsing their own text.
    pub status_is_error: bool,
    pub(crate) import_report: Option<()>,
    /// Admission recovery offers an explicit unload/restart instead of discarding play.
    pub load_retry: Option<()>,
    pub level_entries: Vec<String>,
    pub import_directory: String,
    pub current_map: Option<String>,
    pub level_scroll: usize,
    pub settings_scroll: usize,
    pub pointer: MenuPointer,
    pub loading_map: bool,
    /// Completed preparation milestones; the final milestone is a playable world.
    pub loading_step: u8,
    /// Activity animation; never contributes to the completed-stage fill.
    pub loading_activity: u8,
    pub details_open: Option<()>,
    pub credits: Option<()>,
    pub status_page: usize,
    pub level_description: String,
    pub description_page: usize,
    pub description_index: Option<usize>,
    pub(crate) volume_drag: Option<VolumeDrag>,
    /// The active reset prompt's selection, with Cancel as the initial choice.
    pub(crate) restore_confirmation: Option<bool>,
    pub(super) local_games: LocalGames,
    pub(super) local_host_status: LocalHostStatus,
    pub(super) multiplayer_name_draft: Option<String>,
}

impl UiState {
    pub(super) const fn pause_action_count(&self) -> usize {
        if self.local_host_status.can_regroup() {
            PAUSE_ACTION_COUNT.saturating_add(1)
        } else {
            PAUSE_ACTION_COUNT
        }
    }

    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) const fn volume_drag_active(&self) -> bool {
        self.volume_drag.is_some()
    }

    pub(crate) const fn start_volume_drag(&mut self, control: AudioVolume, settings: &Settings) {
        self.volume_drag = Some(VolumeDrag {
            control,
            initial: settings.audio_volume(control),
        });
    }

    pub(crate) fn update_volume_drag(&self, settings: &mut Settings, x: f32) {
        if let Some(drag) = self.volume_drag {
            let _changed = settings.set_audio_volume(drag.control, menu::volume_at(x));
        }
    }

    /// Consumes the gesture so a late release after focus loss cannot save it twice.
    pub(crate) fn finish_volume_drag(&mut self, settings: &Settings) -> bool {
        self.volume_drag.take().is_some_and(|drag| {
            drag.initial.to_bits() != settings.audio_volume(drag.control).to_bits()
        })
    }

    /// When SDL no longer sees a press, commit the last held sample and clear
    /// the click latch even if the corresponding button-up never arrived.
    pub(crate) fn recover_volume_drag(
        &mut self,
        settings: &Settings,
        left_held: bool,
    ) -> Option<bool> {
        if left_held || !self.volume_drag_active() {
            return None;
        }
        self.pointer.focus(false);
        Some(self.finish_volume_drag(settings))
    }

    pub(crate) const fn cancel_restore_defaults(&mut self) {
        self.restore_confirmation = None;
        self.pointer.invalidate();
    }

    pub(crate) fn resolve_restore_defaults(&mut self, settings: &mut Settings) -> bool {
        let confirmed = self.restore_confirmation == Some(true);
        self.cancel_restore_defaults();
        if confirmed {
            settings.restore_defaults();
            self.set_status("Restored default settings", false);
        }
        confirmed
    }

    /// Sets the one-line status shown by the level list and settings screens.
    pub fn set_status(&mut self, message: impl Into<String>, is_error: bool) {
        self.load_retry = None;
        self.status_message = Some(message.into());
        self.status_is_error = is_error;
        self.import_report = None;
        self.status_page = 0;
    }

    pub(crate) fn set_import_report(&mut self, message: String) {
        self.set_status(message, false);
        self.import_report = Some(());
    }

    pub(crate) const fn status_is_modal(&self) -> bool {
        self.status_is_error || self.import_report.is_some()
    }

    /// Logs recoverable prop/physics problems while making their modal opt-in.
    pub(crate) fn developer_diagnostic(&mut self, message: String, enabled: bool) {
        crate::engine::logging::warn(&message);
        if enabled {
            self.set_status(message, true);
        }
    }

    /// Drops any status message (used on screen transitions and retry).
    pub fn clear_status(&mut self) {
        self.load_retry = None;
        self.status_message = None;
        self.status_is_error = false;
        self.import_report = None;
    }

    pub fn cancel_rebinding(&mut self) {
        self.rebinding_action = None;
        self.clear_status();
    }
}

const fn app_state_tag(state: AppState) -> u8 {
    match state {
        AppState::MainMenu => 0,
        AppState::LevelSelect => 1,
        AppState::Settings => 2,
        AppState::Playing => 3,
        AppState::Paused => 4,
        AppState::PauseSettings => 5,
        AppState::LocalGames => 6,
    }
}

/// Hashes every input that can change the generated menu/settings geometry, so
/// an unchanged screen can be reused instead of rebuilt each frame.
fn ui_signature(
    app_state: AppState,
    ui_state: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
    version: &str,
) -> u64 {
    let mut hasher = DefaultHasher::new();
    app_state_tag(app_state).hash(&mut hasher);
    ui_state.main_menu_idx.hash(&mut hasher);
    settings.visual_style.hash(&mut hasher);
    ui_state.map_presentation.hash(&mut hasher);
    settings.blood.hash(&mut hasher);
    ui_state.credits.hash(&mut hasher);
    ui_state.status_page.hash(&mut hasher);
    ui_state.level_description.hash(&mut hasher);
    ui_state.description_page.hash(&mut hasher);
    ui_state.level_select_idx.hash(&mut hasher);
    ui_state.pause_menu_idx.hash(&mut hasher);
    ui_state.settings_idx.hash(&mut hasher);
    ui_state.settings_page.hash(&mut hasher);
    ui_state.display_revert_seconds.hash(&mut hasher);
    ui_state.restore_confirmation.hash(&mut hasher);
    ui_state.advanced_expanded.hash(&mut hasher);
    ui_state.rebinding_action.hash(&mut hasher);
    ui_state.status_message.as_deref().hash(&mut hasher);
    ui_state.status_is_error.hash(&mut hasher);
    ui_state.import_report.hash(&mut hasher);
    ui_state.load_retry.hash(&mut hasher);
    ui_state.level_entries.hash(&mut hasher);
    ui_state.import_directory.hash(&mut hasher);
    ui_state.current_map.hash(&mut hasher);
    ui_state.level_scroll.hash(&mut hasher);
    ui_state.local_games.hash(&mut hasher);
    ui_state.local_host_status.hash(&mut hasher);
    ui_state.multiplayer_name_draft.hash(&mut hasher);
    ui_state.settings_scroll.hash(&mut hasher);
    ui_state.pointer.hover.hash(&mut hasher);
    ui_state.loading_map.hash(&mut hasher);
    ui_state.loading_step.hash(&mut hasher);
    ui_state.loading_activity.hash(&mut hasher);
    ui_state.details_open.hash(&mut hasher);
    ui_state.resume_offer.hash(&mut hasher);
    ui_state.resume_index.hash(&mut hasher);
    if ui_state.settings_page == SettingsPage::Display {
        display.current_mode().hash(&mut hasher);
        display.desktop_mode.hash(&mut hasher);
        display.drawable_size.hash(&mut hasher);
        display.modes.hash(&mut hasher);
        settings.fullscreen_mode().hash(&mut hasher);
    }
    version.hash(&mut hasher);

    settings.player_colour.hash(&mut hasher);
    settings.multiplayer_name.hash(&mut hasher);
    settings.keep_downloaded_maps.hash(&mut hasher);
    let b = &settings.bindings;
    b.forward.hash(&mut hasher);
    b.backward.hash(&mut hasher);
    b.strafe_left.hash(&mut hasher);
    b.strafe_right.hash(&mut hasher);
    b.look_up.hash(&mut hasher);
    b.look_down.hash(&mut hasher);
    b.look_left.hash(&mut hasher);
    b.look_right.hash(&mut hasher);
    b.jump.hash(&mut hasher);
    b.crouch.hash(&mut hasher);
    b.interact.hash(&mut hasher);
    b.flashlight.hash(&mut hasher);
    b.console.hash(&mut hasher);
    settings.look_speed_h.to_bits().hash(&mut hasher);
    settings.look_speed_v.to_bits().hash(&mut hasher);
    settings.mouse_sensitivity.to_bits().hash(&mut hasher);
    settings.master_volume.to_bits().hash(&mut hasher);
    settings.effects_volume.to_bits().hash(&mut hasher);
    settings.ambient_volume.to_bits().hash(&mut hasher);
    settings.prop_sound_volume.to_bits().hash(&mut hasher);
    settings.music_volume.to_bits().hash(&mut hasher);
    settings.muted.hash(&mut hasher);
    settings.spatial_audio.hash(&mut hasher);
    settings.walk_speed.to_bits().hash(&mut hasher);
    settings.fov_degrees.to_bits().hash(&mut hasher);
    settings.invert_look.hash(&mut hasher);
    settings.developer_console.hash(&mut hasher);
    // The *effective* values: a startup override changes what the screen says.
    settings.vsync_enabled().hash(&mut hasher);
    display.present_mode.hash(&mut hasher);
    settings.bloom_enabled().hash(&mut hasher);
    settings.anti_aliasing.hash(&mut hasher);
    settings.reflection_quality().hash(&mut hasher);
    settings.lighting_quality().hash(&mut hasher);
    settings.quality_level().hash(&mut hasher);
    settings.auto_quality.hash(&mut hasher);
    settings.auto_candidate.is_some().hash(&mut hasher);
    settings.scene_scale().hash(&mut hasher);
    settings.textures().hash(&mut hasher);
    settings.overrides.hash(&mut hasher);
    display.graphics.hash(&mut hasher);
    display.anisotropy_supported.hash(&mut hasher);
    settings.use_low_quality_lighting.hash(&mut hasher);
    settings.real_character_self_shadows.hash(&mut hasher);
    settings.window_mode().hash(&mut hasher);
    settings.texture_filtering_preset().hash(&mut hasher);
    settings.window_size().hash(&mut hasher);
    hasher.finish()
}

/// Caches 2D menu/settings UI geometry.
///
/// A simple signature comparison avoids rebuilding (and re-uploading) identical
/// vertices every frame while a menu is open, without a retained-mode GUI.
#[derive(Default)]
pub struct UiGeometryCache {
    vertices: Vec<Vertex>,
    signature: u64,
    initialized: bool,
    drawable: Option<DrawableSize>,
}

impl UiGeometryCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the UI vertices for the current state, rebuilding only when a
    /// relevant input changed.
    pub fn get(
        &mut self,
        app_state: AppState,
        ui_state: &UiState,
        settings: &Settings,
        display: &DisplayStatus,
        version: &str,
        drawable: DrawableSize,
    ) -> &[Vertex] {
        let signature = ui_signature(app_state, ui_state, settings, display, version);
        if !self.initialized || signature != self.signature || self.drawable != Some(drawable) {
            self.vertices =
                build_ui_geometry(app_state, ui_state, settings, display, version, drawable);
            self.signature = signature;
            self.initialized = true;
            self.drawable = Some(drawable);
        }
        &self.vertices
    }
}

fn add_ui_quad(
    vertices: &mut Vec<Vertex>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: [f32; 4],
    uv: [f32; 4],
) {
    let u0 = uv[0];
    let v0 = uv[1];
    let u1 = uv[2];
    let v1 = uv[3];

    let p0 = [x0, y0, 0.0];
    let p1 = [x1, y0, 0.0];
    let p2 = [x1, y1, 0.0];
    let p3 = [x0, y1, 0.0];

    vertices.push(Vertex {
        pos: p0,
        color,
        uv: [u0, v0],
        ..Vertex::UNLIT
    });
    vertices.push(Vertex {
        pos: p1,
        color,
        uv: [u1, v0],
        ..Vertex::UNLIT
    });
    vertices.push(Vertex {
        pos: p2,
        color,
        uv: [u1, v1],
        ..Vertex::UNLIT
    });
    vertices.push(Vertex {
        pos: p0,
        color,
        uv: [u0, v0],
        ..Vertex::UNLIT
    });
    vertices.push(Vertex {
        pos: p2,
        color,
        uv: [u1, v1],
        ..Vertex::UNLIT
    });
    vertices.push(Vertex {
        pos: p3,
        color,
        uv: [u0, v1],
        ..Vertex::UNLIT
    });
}

pub fn add_rect_rgba(
    vertices: &mut Vec<Vertex>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    color: [f32; 4],
) {
    add_ui_quad(vertices, x0, y0, x1, y1, color, get_white_uv());
}

pub fn add_rect(vertices: &mut Vec<Vertex>, x0: f32, y0: f32, x1: f32, y1: f32, color: [f32; 3]) {
    add_rect_rgba(
        vertices,
        x0,
        y0,
        x1,
        y1,
        [color[0], color[1], color[2], 1.0],
    );
}

pub fn draw_text(
    vertices: &mut Vec<Vertex>,
    text: &str,
    mut x: f32,
    y: f32,
    scale: f32,
    color: [f32; 3],
) {
    let char_w = 8.0 * scale;
    let char_h = 8.0 * scale;

    for ch in text.chars() {
        if let Some(uv) = get_char_uv(ch)
            && ch != ' '
        {
            add_ui_quad(
                vertices,
                x,
                y,
                x + char_w,
                y + char_h,
                [color[0], color[1], color[2], 1.0],
                uv,
            );
        }
        x += char_w;
    }
}

/// Pixel width of `text` at `scale` in the 480x272 reference space.
///
/// Every glyph — including an unsupported character — advances exactly
/// `8 * scale` pixels, so this is exact rather than an estimate.
#[must_use]
pub fn text_width(text: &str, scale: f32) -> f32 {
    let characters = u16::try_from(text.chars().count()).unwrap_or(u16::MAX);
    f32::from(characters).mul_add(8.0 * scale, 0.0)
}

/// Truncates `text` with a trailing `...` so it fits `max_width` pixels.
///
/// Level names and loader diagnostics are arbitrary strings; a name that would
/// run past the panel is shortened rather than allowed to bleed over the
/// screen edge (there is no scissor rectangle on the UI pass).
#[must_use]
pub fn fit_text(text: &str, max_width: f32, scale: f32) -> String {
    /// Upper bound on the characters a single fitted line may occupy.
    const MAX_FITTED_CHARS: usize = 512;
    let char_w = 8.0 * scale;
    if char_w <= 0.0 {
        return text.to_string();
    }
    let mut max_chars = 0usize;
    let mut used = 0.0_f32;
    while used + char_w <= max_width && max_chars < MAX_FITTED_CHARS {
        used += char_w;
        max_chars = max_chars.saturating_add(1);
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return ".".repeat(max_chars);
    }
    let kept: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{kept}...")
}

/// Word-wraps `text` to measured pixel width at the active glyph scale.
///
/// The bitmap font advances exactly `8 * scale` pixels per character, so this
/// is a real measurement rather than a character-count estimate. Long words
/// break at a character boundary; paragraph breaks are preserved as empty
/// lines. No text is discarded or ellipsized.
#[must_use]
pub fn wrap_text(text: &str, max_width: f32, scale: f32) -> Vec<String> {
    let advance = 8.0 * scale;
    if !advance.is_finite() || advance <= 0.0 || !max_width.is_finite() || max_width <= 0.0 {
        return vec![text.to_string()];
    }
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "A positive finite ratio is floored before conversion; any huge value saturates above the line width and is harmless."
    )]
    let max_chars = ((max_width / advance).floor() as usize).max(1);
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let word_len = word.chars().count();
            if !line.is_empty()
                && line
                    .chars()
                    .count()
                    .saturating_add(word_len)
                    .saturating_add(1)
                    > max_chars
            {
                lines.push(line.trim_end().to_string());
                line.clear();
            }
            if word_len > max_chars {
                for character in word.chars() {
                    if line.chars().count() >= max_chars {
                        lines.push(line.trim_end().to_string());
                        line.clear();
                    }
                    line.push(character);
                }
            } else {
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
        }
        lines.push(line.trim_end().to_string());
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

pub(super) fn fit_middle(text: &str, characters: usize) -> String {
    let length = text.chars().count();
    if length <= characters {
        return text.to_owned();
    }
    if characters <= 3 {
        return ".".repeat(characters);
    }
    let visible = characters.saturating_sub(3);
    let tail = visible / 3;
    let start: String = text.chars().take(visible.saturating_sub(tail)).collect();
    let end: String = text.chars().skip(length.saturating_sub(tail)).collect();
    format!("{start}...{end}")
}

/// Appends five small translucent white dots about the exact view centre.
/// Geometry only: target eligibility and all gameplay remain unchanged.
pub fn append_crosshair(vertices: &mut Vec<Vertex>, drawable: crate::engine::render::DrawableSize) {
    let [center_x, center_y] = drawable.view_center_in_ui();
    let uv = crate::engine::font::get_white_uv();
    for [dx, dy] in [[0.0, 0.0], [0.0, -2.5], [0.0, 2.5], [-2.5, 0.0], [2.5, 0.0]] {
        let center = [center_x + dx, center_y + dy, 0.0];
        for (radius, color) in [
            (0.62, [0.01, 0.015, 0.02, 0.28]),
            (0.45, [1.0, 1.0, 1.0, 0.4]),
        ] {
            for segment in 0..12_u16 {
                let first = f32::from(segment) * std::f32::consts::TAU / 12.0;
                let second = f32::from(segment.saturating_add(1)) * std::f32::consts::TAU / 12.0;
                for pos in [
                    center,
                    [
                        first.cos().mul_add(radius, center[0]),
                        first.sin().mul_add(radius, center[1]),
                        0.0,
                    ],
                    [
                        second.cos().mul_add(radius, center[0]),
                        second.sin().mul_add(radius, center[1]),
                        0.0,
                    ],
                ] {
                    vertices.push(Vertex {
                        pos,
                        color,
                        uv: [uv[0], uv[1]],
                        ..Vertex::UNLIT
                    });
                }
            }
        }
    }
}

/// Appends the committed hollow hand with the current binding inside the palm.
/// The caller owns target eligibility and gameplay visibility.
pub fn append_interaction_hint(vertices: &mut Vec<Vertex>, key: &str) {
    const PALM_CENTER: [f32; 2] = [240.0, 216.0];
    const INK: [f32; 3] = [0.96, 0.94, 0.88];
    const EDGE: [f32; 3] = [0.025, 0.03, 0.03];

    // A fixed square preserves the authored hand, even for long rebound names.
    // Sixteen reference pixels give approximately 30px of ink at 960x544.
    add_ui_quad(
        vertices,
        232.0,
        205.5,
        248.0,
        221.5,
        [1.0; 4],
        crate::engine::font::interaction_hand_uv(),
    );
    let label = fit_text(key, 128.0, 1.0);
    let scale = (7.0 / text_width(&label, 1.0).max(1.0)).min(0.5);
    let left = text_width(&label, scale).mul_add(-0.5, PALM_CENTER[0]);
    let top = scale.mul_add(-3.5, PALM_CENTER[1]);
    for [dx, dy] in [[-0.2, 0.0], [0.2, 0.0], [0.0, -0.2], [0.0, 0.2]] {
        draw_text(vertices, &label, left + dx, top + dy, scale, EDGE);
    }
    draw_text(vertices, &label, left, top, scale, INK);
}

/// Menu vertices and pointer regions share the same reference-space layout.
#[must_use]
pub fn build_ui_geometry(
    app_state: AppState,
    ui_state: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
    version: &str,
    drawable: DrawableSize,
) -> Vec<Vertex> {
    menu::geometry(app_state, ui_state, settings, display, version, drawable)
}

/// Startup preparation uses the same heading and status treatment as menus.
#[must_use]
pub fn loading_geometry(ui_state: &UiState, version: &str) -> Vec<Vertex> {
    menu::loading(ui_state, version)
}

/// Lossless row offsets for the small menu lists.
fn row_y(index: usize, line_h: f32, start_y: f32) -> f32 {
    f32::from(u16::try_from(index).unwrap_or(u16::MAX)).mul_add(line_h, start_y)
}

/// The section entries the Settings root offers, in menu order.
pub const SETTINGS_SECTIONS: [SettingsPage; 5] = [
    SettingsPage::Graphics,
    SettingsPage::Display,
    SettingsPage::Audio,
    SettingsPage::Controls,
    SettingsPage::Multiplayer,
];

impl SettingsPage {
    /// The player-facing label of a section entry.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Root => "Settings",
            Self::Graphics => "Graphics",
            Self::Display => "Display",
            Self::Audio => "Audio",
            Self::Controls => "Controls",
            Self::Multiplayer => "Multiplayer",
        }
    }
}

/// Suffix appended to a value pinned by a startup override.
const OVERRIDE_MARKER: &str = " *";

const fn on_off(value: bool) -> &'static str {
    if value { "On" } else { "Off" }
}

/// Name the requested sampler degree. Unsupported devices show the actual clamp too.
fn filtering_label(mode: &str) -> &'static str {
    match crate::game::settings::texture_filtering_name(mode) {
        "low" => "4x",
        "medium" => "8x",
        _ => "16x",
    }
}

fn preset_label(settings: &Settings, display: &DisplayStatus, locks: PresentationLocks) -> String {
    let base = settings.quality_level();
    let mut selected = settings.selected_preset();
    if locks.texture_filtering.is_some() {
        selected.filtering = base.preset().filtering;
    }
    let mut label = if selected == base.preset() {
        base.label().to_owned()
    } else {
        format!("Custom ({})", base.label())
    };
    match display.graphics {
        GraphicsState::Ready => {}
        GraphicsState::Applying => label.push_str(" (applying)"),
        GraphicsState::Rejected => label.push_str(" (not applied)"),
    }
    selector_with_override(&label, settings.quality_overridden())
}

/// The selector values a row wraps around, rendered as `< value >`.
fn selector(value: &str) -> String {
    format!("< {value} >")
}

/// A selector value with the startup-override marker when one is in force.
fn selector_with_override(value: &str, overridden: bool) -> String {
    if overridden {
        format!("{}{OVERRIDE_MARKER}", selector(value))
    } else {
        selector(value)
    }
}

/// A selector value the loaded map controls. The saved preference is untouched.
fn selector_with_map_lock(value: &str, locked: bool) -> String {
    if locked {
        format!("{} (map)", selector(value))
    } else {
        selector(value)
    }
}

/// True when any Graphics option is pinned by a startup override, so the
/// Graphics legend can explain the marker.
#[must_use]
pub const fn any_graphics_override(settings: &Settings) -> bool {
    settings.quality_overridden()
        || settings.bloom_overridden()
        || settings.lighting_quality_overridden()
        || settings.reflection_quality_overridden()
        || settings.vsync_overridden()
}

/// Appends one row to a page's row list.
fn push_row(rows: &mut Vec<SettingsRow>, label: &str, value: String, kind: SettingsRowKind) {
    rows.push(SettingsRow {
        label: label.to_string(),
        value,
        kind,
    });
}

/// Every row of one Settings page, in menu order.
///
/// This is the single source of truth for the screen: the geometry draws these
/// rows and [`activate_settings_item`] dispatches on the same list, so the
/// current value can never be shown without also being the value that changes.
/// `advanced_expanded` only affects the Graphics page, whose Advanced group
/// hides Texture Filtering and Reflections while collapsed.
#[must_use]
pub fn settings_rows(
    page: SettingsPage,
    settings: &Settings,
    display: &DisplayStatus,
    advanced_expanded: bool,
    presentation: PresentationLocks,
) -> Vec<SettingsRow> {
    match page {
        SettingsPage::Root => root_rows(),
        SettingsPage::Graphics => graphics_rows(settings, display, advanced_expanded, presentation),
        SettingsPage::Display => display_rows(settings, display),
        SettingsPage::Audio => audio_rows(settings),
        SettingsPage::Controls => controls_rows(settings),
        SettingsPage::Multiplayer => multiplayer_rows(settings),
    }
}

fn multiplayer_rows(settings: &Settings) -> Vec<SettingsRow> {
    vec![
        SettingsRow {
            label: "Multiplayer Name".into(),
            value: settings.multiplayer_name.as_str().into(),
            kind: SettingsRowKind::MultiplayerName,
        },
        SettingsRow {
            label: "Keep downloaded maps".into(),
            value: if settings.keep_downloaded_maps {
                "[x]"
            } else {
                "[ ]"
            }
            .into(),
            kind: SettingsRowKind::KeepDownloadedMaps,
        },
        SettingsRow {
            label: "Body colour".into(),
            value: settings.player_colour.label().into(),
            kind: SettingsRowKind::Value(SettingsValue::PlayerColour),
        },
        SettingsRow {
            label: "Back".into(),
            value: String::new(),
            kind: SettingsRowKind::Back,
        },
    ]
}

/// The Settings root: sections, Restore Defaults, Credits and Back.
fn root_rows() -> Vec<SettingsRow> {
    let mut rows = Vec::with_capacity(SettingsPage::Root.item_count(false));
    for section in SETTINGS_SECTIONS {
        push_row(
            &mut rows,
            section.label(),
            ">".to_string(),
            SettingsRowKind::Open(section),
        );
    }
    push_row(
        &mut rows,
        "Restore Defaults",
        String::new(),
        SettingsRowKind::RestoreDefaults,
    );
    push_row(
        &mut rows,
        "Credits",
        String::new(),
        SettingsRowKind::Credits,
    );
    push_row(&mut rows, "Back", String::new(), SettingsRowKind::Back);
    rows
}

/// Graphics rows, with extra options under the collapsible Advanced group.
///
/// The advanced rows are the only place their values are offered; the
/// strings are the player-facing labels, never an internal parameter.
fn graphics_rows(
    settings: &Settings,
    display: &DisplayStatus,
    advanced_expanded: bool,
    presentation: PresentationLocks,
) -> Vec<SettingsRow> {
    let effective = crate::game::presentation::resolve(settings, presentation);
    let mut rows = Vec::with_capacity(SettingsPage::Graphics.item_count(advanced_expanded));
    push_row(
        &mut rows,
        "Visual Style",
        selector_with_map_lock(
            effective.visual_style.label(),
            effective.visual_style_locked,
        ),
        SettingsRowKind::Value(SettingsValue::VisualStyle),
    );
    push_row(
        &mut rows,
        "Graphics Quality",
        preset_label(settings, display, presentation),
        SettingsRowKind::Value(SettingsValue::GraphicsQuality),
    );
    push_row(
        &mut rows,
        "Auto Quality (60 FPS)",
        selector(if settings.auto_quality && settings.auto_suspended() {
            "On (overridden)"
        } else if settings.auto_candidate.is_some() {
            "On (tuning)"
        } else {
            on_off(settings.auto_quality)
        }),
        SettingsRowKind::Value(SettingsValue::AutoQuality),
    );
    push_row(
        &mut rows,
        "Anti-aliasing",
        selector(settings.anti_aliasing.label()),
        SettingsRowKind::Value(SettingsValue::AntiAliasing),
    );
    push_row(
        &mut rows,
        "Field of View",
        selector(&format!("{:.0} deg", settings.fov_degrees)),
        SettingsRowKind::Value(SettingsValue::Fov),
    );
    push_row(
        &mut rows,
        "Blood Effects",
        selector(on_off(settings.blood)),
        SettingsRowKind::Value(SettingsValue::Blood),
    );
    push_row(
        &mut rows,
        "Bloom",
        selector_with_override(
            on_off(settings.bloom_enabled()),
            settings.bloom_overridden(),
        ),
        SettingsRowKind::Value(SettingsValue::Bloom),
    );
    let vsync = match (settings.vsync_enabled(), display.present_mode) {
        (false, Some(mode)) if mode != "Immediate" => format!("Off (using {mode})"),
        (enabled, _) => on_off(enabled).to_owned(),
    };
    push_row(
        &mut rows,
        "VSync",
        selector_with_override(&vsync, settings.vsync_overridden()),
        SettingsRowKind::Value(SettingsValue::Vsync),
    );
    push_row(
        &mut rows,
        "Advanced",
        if advanced_expanded { "v" } else { ">" }.to_string(),
        SettingsRowKind::Advanced,
    );
    if advanced_expanded {
        advanced_graphics_rows(&mut rows, settings, effective, display);
    }
    push_row(
        &mut rows,
        "Lighting",
        selector_with_override(
            settings.lighting_quality().lighting_label(),
            settings.lighting_quality_overridden(),
        ),
        SettingsRowKind::Value(SettingsValue::Lighting),
    );
    push_row(&mut rows, "Back", String::new(), SettingsRowKind::Back);
    rows
}

/// Advanced graphics rows hidden while the group is collapsed.
fn advanced_graphics_rows(
    rows: &mut Vec<SettingsRow>,
    settings: &Settings,
    effective: crate::game::presentation::EffectivePresentation,
    display: &DisplayStatus,
) {
    push_row(
        rows,
        "Render Scale",
        selector_with_override(
            settings.scene_scale().label(),
            settings.overrides.scale.is_some(),
        ),
        SettingsRowKind::Value(SettingsValue::RenderScale),
    );
    push_row(
        rows,
        "Texture Resolution",
        selector_with_override(
            settings.textures().label(),
            settings.overrides.textures.is_some(),
        ),
        SettingsRowKind::Value(SettingsValue::Textures),
    );
    push_row(
        rows,
        "Real character self shadows (WARNING major performance hit)",
        selector(on_off(settings.real_character_self_shadows)),
        SettingsRowKind::Value(SettingsValue::RealCharacterSelfShadows),
    );
    let requested = filtering_label(effective.texture_filtering);
    let filtering = if display.anisotropy_supported {
        requested.to_owned()
    } else {
        format!("{requested} (using 1x)")
    };
    push_row(
        rows,
        "Texture Filtering",
        if effective.texture_filtering_locked {
            selector_with_map_lock(&filtering, true)
        } else {
            selector_with_override(&filtering, settings.overrides.filtering.is_some())
        },
        SettingsRowKind::Value(SettingsValue::Filtering),
    );
    push_row(
        rows,
        "Reflections",
        selector_with_override(
            settings.reflection_quality().label(),
            settings.reflection_quality_overridden(),
        ),
        SettingsRowKind::Value(SettingsValue::Reflections),
    );
}

fn display_rows(settings: &Settings, display: &DisplayStatus) -> Vec<SettingsRow> {
    let mut rows = Vec::with_capacity(SettingsPage::Display.item_count(false));
    push_row(
        &mut rows,
        "Window Mode",
        selector(settings.window_mode().label()),
        SettingsRowKind::Value(SettingsValue::WindowMode),
    );
    push_row(
        &mut rows,
        if settings.window_mode() == WindowMode::Windowed {
            "Window Size"
        } else {
            "Resolution"
        },
        selector(&resolution_label(settings, display)),
        SettingsRowKind::Value(SettingsValue::Resolution),
    );
    push_row(
        &mut rows,
        "Refresh Rate",
        selector(&refresh_label(settings, display)),
        SettingsRowKind::Value(SettingsValue::RefreshRate),
    );
    push_row(
        &mut rows,
        "Output Pixels",
        format_resolution(display.drawable_size),
        SettingsRowKind::Value(SettingsValue::OutputResolution),
    );
    push_row(
        &mut rows,
        "Monitor",
        monitor_label(display),
        SettingsRowKind::Value(SettingsValue::Monitor),
    );
    push_row(&mut rows, "Back", String::new(), SettingsRowKind::Back);
    rows
}

/// Audio: independent volume levels and a mute switch that preserves them.
fn audio_rows(settings: &Settings) -> Vec<SettingsRow> {
    let mut rows = Vec::with_capacity(SettingsPage::Audio.item_count(false));
    for control in [
        AudioVolume::Master,
        AudioVolume::Ambient,
        AudioVolume::PropSound,
        AudioVolume::Effects,
        AudioVolume::Music,
    ] {
        push_row(
            &mut rows,
            control.label(),
            selector(&format!("{:.0}%", settings.audio_volume(control) * 100.0)),
            SettingsRowKind::Value(SettingsValue::Volume(control)),
        );
    }
    push_row(
        &mut rows,
        "Mute",
        selector(on_off(settings.muted)),
        SettingsRowKind::Value(SettingsValue::Mute),
    );
    push_row(
        &mut rows,
        "Output",
        selector(settings.spatial_audio.label()),
        SettingsRowKind::Value(SettingsValue::SpatialAudio),
    );
    push_row(&mut rows, "Back", String::new(), SettingsRowKind::Back);
    rows
}

/// Controls: every bindable action, the control preferences and Back.
fn controls_rows(settings: &Settings) -> Vec<SettingsRow> {
    let mut rows = Vec::with_capacity(SettingsPage::Controls.item_count(false));
    for action in KeyBindings::ACTIONS {
        let key = settings.bindings.get_key(action).unwrap_or("");
        push_row(
            &mut rows,
            crate::game::settings::action_label(action).as_str(),
            key.to_string(),
            SettingsRowKind::Binding(action),
        );
    }
    push_row(
        &mut rows,
        "Mouse sensitivity",
        selector(&format!("{:.2} deg/px", settings.mouse_sensitivity)),
        SettingsRowKind::Value(SettingsValue::MouseSensitivity),
    );
    push_row(
        &mut rows,
        "Look Speed H",
        selector(&format!("{:.0} deg/s", settings.look_speed_h)),
        SettingsRowKind::Value(SettingsValue::LookSpeedH),
    );
    push_row(
        &mut rows,
        "Look Speed V",
        selector(&format!("{:.0} deg/s", settings.look_speed_v)),
        SettingsRowKind::Value(SettingsValue::LookSpeedV),
    );
    push_row(
        &mut rows,
        "Invert Look",
        selector(on_off(settings.invert_look)),
        SettingsRowKind::Value(SettingsValue::InvertLook),
    );
    push_row(
        &mut rows,
        "Default Walk Speed",
        selector(&format!("{:.1} m/s", settings.walk_speed)),
        SettingsRowKind::Value(SettingsValue::WalkSpeed),
    );
    push_row(
        &mut rows,
        "Developer Console",
        selector(on_off(settings.developer_console)),
        SettingsRowKind::Value(SettingsValue::DeveloperConsole),
    );
    push_row(&mut rows, "Back", String::new(), SettingsRowKind::Back);
    rows
}

/// Cycles, toggles or rebinds the selected settings row.
///
/// `direction` is a left/right step (`-1`/`1`); `0` means Enter/Activate, which
/// steps a selector forward, toggles the Advanced group, starts a rebind or
/// opens a section. Persisting the change is the caller's job (as is applying
/// it to the running systems), so this stays a pure mutation of the
/// authoritative settings. Returns what the screen should do next.
///
/// A directional step over any non-value row is ignored.
pub fn activate_settings_item(
    page: SettingsPage,
    idx: usize,
    ui_state: &mut UiState,
    settings: &mut Settings,
    display: &DisplayStatus,
    direction: i32,
) -> SettingsAction {
    let rows = settings_rows(
        page,
        settings,
        display,
        ui_state.advanced_expanded,
        ui_state.map_presentation,
    );
    let Some(row) = rows.get(idx) else {
        return SettingsAction::None;
    };
    if direction != 0_i32 && !matches!(row.kind, SettingsRowKind::Value(_)) {
        return SettingsAction::None;
    }
    match &row.kind {
        SettingsRowKind::Binding(action) => {
            ui_state.rebinding_action = Some(action);
            ui_state.clear_status();
            SettingsAction::None
        }
        SettingsRowKind::Open(section) => SettingsAction::Open(*section),
        SettingsRowKind::MultiplayerName => SettingsAction::EditMultiplayerName,
        SettingsRowKind::KeepDownloadedMaps => {
            settings.keep_downloaded_maps = !settings.keep_downloaded_maps;
            ui_state.clear_status();
            SettingsAction::Save
        }
        SettingsRowKind::RestoreDefaults => {
            ui_state.clear_status();
            ui_state.restore_confirmation = Some(false);
            ui_state.pointer.invalidate();
            SettingsAction::None
        }
        SettingsRowKind::Credits => {
            ui_state.clear_status();
            ui_state.credits = Some(());
            ui_state.pointer.invalidate();
            SettingsAction::None
        }
        SettingsRowKind::Back => SettingsAction::Back,
        SettingsRowKind::Advanced => {
            ui_state.advanced_expanded = !ui_state.advanced_expanded;
            // Collapsing hides the rows after the header; keep the
            // selection on a row that still exists.
            let count = page.item_count(ui_state.advanced_expanded);
            ui_state.settings_idx = ui_state.settings_idx.min(count.saturating_sub(1));
            SettingsAction::None
        }
        SettingsRowKind::Value(value) => {
            if map_controls_setting(ui_state, *value) {
                return SettingsAction::None;
            }
            // Activating the preset row restores its bundle. Other selectors
            // keep their usual Enter-to-advance behavior.
            let step = if direction == 0 && *value != SettingsValue::GraphicsQuality {
                1
            } else {
                direction
            };
            adjust_value(*value, ui_state, settings, display, step);
            SettingsAction::Save
        }
    }
}

/// Activates the selected settings row with Enter.
///
/// This is the action path behind `MenuNavEvent::Activate`; it is exactly
/// [`activate_settings_item`] with the explicit "activate, not step" direction,
/// so the Advanced group toggles while left/right over it stays inert.
pub fn activate_settings_row(
    page: SettingsPage,
    idx: usize,
    ui_state: &mut UiState,
    settings: &mut Settings,
    display: &DisplayStatus,
) -> SettingsAction {
    activate_settings_item(page, idx, ui_state, settings, display, 0)
}

fn adjust_self_shadows(ui_state: &mut UiState, settings: &mut Settings) {
    let enabled = !settings.real_character_self_shadows;
    let _changed = settings.set_real_character_self_shadows(enabled);
    ui_state.set_status(
        format!("Real character self shadows: {}", on_off(enabled)),
        false,
    );
}

fn adjust_preset(ui_state: &mut UiState, settings: &mut Settings, direction: i32) {
    let current = settings.quality_level();
    let next = if direction == 0_i32 {
        current
    } else {
        Settings::quality_step(current, direction)
    };
    let _changed = settings.set_quality_for_map(next, ui_state.map_presentation);
    ui_state.set_status(format!("{} preset selected", next.label()), false);
}

fn toggle_auto_quality(ui_state: &mut UiState, settings: &mut Settings) {
    settings.set_auto_quality(!settings.auto_quality);
    ui_state.set_status(
        format!("Auto quality {}", on_off(settings.auto_quality)),
        false,
    );
}

/// Applies one left/right or Enter step to an adjustable option.
fn adjust_value(
    value: SettingsValue,
    ui_state: &mut UiState,
    settings: &mut Settings,
    display: &DisplayStatus,
    direction: i32,
) {
    match value {
        SettingsValue::GraphicsQuality => adjust_preset(ui_state, settings, direction),
        SettingsValue::AutoQuality => toggle_auto_quality(ui_state, settings),
        SettingsValue::RenderScale => {
            let scale = Settings::scale_step(settings.scene_scale(), direction);
            settings.set_render_scale(scale);
            ui_state.set_status(format!("Render scale {}", scale.label()), false);
        }
        SettingsValue::Textures => {
            let textures = Settings::texture_step(settings.textures(), direction);
            settings.set_textures(textures);
            ui_state.set_status(format!("Texture resolution {}", textures.label()), false);
        }
        SettingsValue::AntiAliasing => {
            let next = settings.step_anti_aliasing(direction >= 0_i32);
            ui_state.set_status(format!("Anti-aliasing: {}", next.label()), false);
        }
        SettingsValue::Blood => adjust_blood(ui_state, settings),
        SettingsValue::PlayerColour => adjust_player_colour(ui_state, settings, direction),
        SettingsValue::Bloom => adjust_bloom(ui_state, settings),
        SettingsValue::Reflections => {
            let next = Settings::reflection_quality_step(settings.reflection_quality(), direction);
            if settings.set_reflection_quality(next) {
                ui_state.set_status(format!("Reflections: {}", next.label()), false);
            }
        }
        SettingsValue::RealCharacterSelfShadows => adjust_self_shadows(ui_state, settings),
        SettingsValue::Lighting => adjust_lighting(ui_state, settings, direction),
        SettingsValue::Vsync => {
            let next = settings.toggle_vsync();
            ui_state.set_status(format!("VSync {}", on_off(next).to_lowercase()), false);
        }
        SettingsValue::Filtering => {
            let next = crate::game::settings::texture_filtering_step(
                settings.texture_filtering_preset(),
                direction,
            );
            if settings.set_texture_filtering(next) {
                ui_state.set_status(
                    format!("Texture filtering: {}", filtering_label(next)),
                    false,
                );
            }
        }
        SettingsValue::WindowMode => {
            let mode = settings.step_window_mode(direction);
            ui_state.set_status(format!("Window mode: {}", mode.label()), false);
        }
        SettingsValue::Resolution => adjust_resolution(ui_state, settings, display, direction),
        SettingsValue::RefreshRate => adjust_refresh_rate(ui_state, settings, display, direction),
        SettingsValue::Monitor | SettingsValue::OutputResolution => {}
        SettingsValue::VisualStyle => adjust_style(ui_state, settings, direction),
        SettingsValue::SpatialAudio => adjust_spatial_audio(ui_state, settings),
        SettingsValue::Volume(control) => {
            let next = step_volume(settings.audio_volume(control), direction);
            let _changed = settings.set_audio_volume(control, next);
            ui_state.set_status(format!("{}: {:.0}%", control.label(), next * 100.0), false);
        }
        SettingsValue::Mute => adjust_mute(ui_state, settings),
        SettingsValue::LookSpeedH => {
            step_range(&mut settings.look_speed_h, direction, 15.0, 45.0, 180.0);
            ui_state.set_status("Horizontal look speed updated", false);
        }
        SettingsValue::LookSpeedV => {
            step_range(&mut settings.look_speed_v, direction, 15.0, 30.0, 150.0);
            ui_state.set_status("Vertical look speed updated", false);
        }
        SettingsValue::DeveloperConsole => {
            settings.developer_console = !settings.developer_console;
            ui_state.set_status("Developer console: backtick opens during play", false);
        }
        SettingsValue::InvertLook => {
            settings.set_invert_look(!settings.invert_look);
            ui_state.set_status(
                format!("Invert vertical look: {}", on_off(settings.invert_look)),
                false,
            );
        }
        SettingsValue::MouseSensitivity => {
            step_range(
                &mut settings.mouse_sensitivity,
                direction,
                MOUSE_SENSITIVITY_STEP,
                crate::game::settings::MIN_MOUSE_SENSITIVITY,
                crate::game::settings::MAX_MOUSE_SENSITIVITY,
            );
            ui_state.set_status("Mouse sensitivity updated", false);
        }
        SettingsValue::WalkSpeed => {
            step_range(&mut settings.walk_speed, direction, 0.5, 1.5, 6.0);
            ui_state.set_status("Walk speed updated", false);
        }
        SettingsValue::Fov => {
            step_range(&mut settings.fov_degrees, direction, 15.0, 45.0, 90.0);
            ui_state.set_status("Field of view updated", false);
        }
    }
}

/// Consumes a settings action for an option the loaded map controls.
fn map_controls_setting(ui_state: &mut UiState, value: SettingsValue) -> bool {
    let (locked, message) = match value {
        SettingsValue::VisualStyle => (
            ui_state.map_presentation.visual_style.is_some(),
            "Visual style is controlled by this map; your saved preference is unchanged",
        ),
        SettingsValue::Filtering => (
            ui_state.map_presentation.texture_filtering.is_some(),
            "Texture filtering is controlled by this map; your saved preference is unchanged",
        ),
        SettingsValue::PlayerColour
        | SettingsValue::GraphicsQuality
        | SettingsValue::AutoQuality
        | SettingsValue::RenderScale
        | SettingsValue::Textures
        | SettingsValue::AntiAliasing
        | SettingsValue::Fov
        | SettingsValue::Blood
        | SettingsValue::Bloom
        | SettingsValue::Vsync
        | SettingsValue::Reflections
        | SettingsValue::RealCharacterSelfShadows
        | SettingsValue::Lighting
        | SettingsValue::WindowMode
        | SettingsValue::Resolution
        | SettingsValue::RefreshRate
        | SettingsValue::OutputResolution
        | SettingsValue::Monitor
        | SettingsValue::SpatialAudio
        | SettingsValue::Volume(_)
        | SettingsValue::Mute
        | SettingsValue::LookSpeedH
        | SettingsValue::LookSpeedV
        | SettingsValue::InvertLook
        | SettingsValue::DeveloperConsole
        | SettingsValue::MouseSensitivity
        | SettingsValue::WalkSpeed => return false,
    };
    if !locked {
        return false;
    }
    ui_state.set_status(message, false);
    true
}

fn adjust_player_colour(ui_state: &mut UiState, settings: &mut Settings, direction: i32) {
    settings.player_colour = settings.player_colour.step(direction);
    ui_state.set_status(
        format!("Player colour: {}", settings.player_colour.label()),
        false,
    );
}

fn adjust_blood(ui_state: &mut UiState, settings: &mut Settings) {
    settings.blood = !settings.blood;
    ui_state.set_status(format!("Blood effects {}", on_off(settings.blood)), false);
}

/// Selects the lighting path without changing texture preferences.
fn adjust_lighting(ui_state: &mut UiState, settings: &mut Settings, direction: i32) {
    let next = Settings::quality_step(settings.lighting_quality(), direction);
    if settings.set_lighting_quality(next) {
        ui_state.set_status(format!("Lighting: {}", next.lighting_label()), false);
    }
}

/// Mouse sensitivity step per left/right input, in degrees per pixel.
const MOUSE_SENSITIVITY_STEP: f32 = 0.02;

/// Changes volume by five percentage points without wrapping to the other end.
fn step_volume(volume: f32, direction: i32) -> f32 {
    let step = if direction < 0_i32 { -0.05 } else { 0.05 };
    (volume + step).clamp(0.0, 1.0)
}

/// Moves a scalar value one step and wraps it around `min`..=`max`.
fn step_range(value: &mut f32, direction: i32, step: f32, min: f32, max: f32) {
    *value += if direction < 0_i32 { -step } else { step };
    if *value > max {
        *value = min;
    } else if *value < min {
        *value = max;
    }
}

fn adjust_resolution(
    ui_state: &mut UiState,
    settings: &mut Settings,
    display: &DisplayStatus,
    direction: i32,
) {
    match settings.window_mode() {
        WindowMode::Windowed => {
            let choices = display.resolution_choices(settings.window_size());
            if let Some(next) = step_resolution(&choices, settings.window_size(), direction)
                && settings.set_window_size(next.0, next.1)
            {
                ui_state.set_status(
                    format!(
                        "Window size: {}",
                        crate::game::display::format_resolution(next)
                    ),
                    false,
                );
            }
        }
        WindowMode::Borderless => {
            ui_state.set_status("Borderless uses the active monitor's current mode", false);
        }
        WindowMode::Fullscreen => {
            if let Some(current) = requested_fullscreen_mode(settings, display)
                && let Some(next) = step_resolution(
                    &display.fullscreen_resolutions(),
                    (current.width, current.height),
                    direction,
                )
            {
                let choices = display.fullscreen_refresh_choices(next);
                if let Some(mode) = select_fullscreen_mode(
                    &choices,
                    Some((next.0, next.1, current.refresh_millihz)),
                    None,
                ) {
                    let _changed =
                        settings.set_fullscreen_mode(mode.width, mode.height, mode.refresh_millihz);
                    ui_state.set_status(format!("Fullscreen mode: {}", mode.label()), false);
                }
            } else {
                ui_state.set_status("This display reports no fullscreen modes", false);
            }
        }
    }
}

fn adjust_refresh_rate(
    ui_state: &mut UiState,
    settings: &mut Settings,
    display: &DisplayStatus,
    direction: i32,
) {
    if settings.window_mode() != WindowMode::Fullscreen {
        ui_state.set_status(
            "Refresh rate follows the desktop in this window mode",
            false,
        );
        return;
    }
    let Some(current) = requested_fullscreen_mode(settings, display) else {
        return;
    };
    let choices = display.fullscreen_refresh_choices((current.width, current.height));
    if let Some(next) = step_display_mode(&choices, Some(current), direction)
        && settings.set_fullscreen_mode(next.width, next.height, next.refresh_millihz)
    {
        ui_state.set_status(
            format!("Refresh rate: {}", refresh_label(settings, display)),
            false,
        );
    }
}

fn adjust_mute(ui_state: &mut UiState, settings: &mut Settings) {
    let _changed = settings.set_muted(!settings.muted);
    ui_state.set_status(
        if settings.muted {
            "Audio muted"
        } else {
            "Audio unmuted"
        },
        false,
    );
}

/// A small modal run result using the ordinary game font and input conventions.
pub fn append_run_feedback(vertices: &mut Vec<Vertex>, won: bool, title: &str, detail: &str) {
    add_rect(
        vertices,
        -480.0,
        -272.0,
        960.0,
        544.0,
        [0.012, 0.016, 0.023],
    );
    let accent = if won {
        [0.65, 0.86, 0.73]
    } else {
        [0.9, 0.59, 0.5]
    };
    for (text, y, color) in [
        (title, 98.0, accent),
        ("ENTER - START AGAIN", 181.0, [0.8, 0.8, 0.8]),
        ("ESC - MENU", 204.0, [0.45, 0.48, 0.52]),
    ] {
        let fitted = fit_text(text, 432.0, 1.0);
        draw_text(
            vertices,
            &fitted,
            (480.0 - text_width(&fitted, 1.0)) * 0.5,
            y,
            1.0,
            color,
        );
    }
    for (index, line) in menu::wrap(detail, 54).iter().take(4).enumerate() {
        let y = f32::from(u8::try_from(index).unwrap_or(3)).mul_add(14.0, 127.0);
        draw_text(
            vertices,
            line,
            (480.0 - text_width(line, 1.0)) * 0.5,
            y,
            1.0,
            [0.72, 0.75, 0.78],
        );
    }
}

/// Dismissible opening instructions and optional contextual guidance.
pub fn append_guidance(vertices: &mut Vec<Vertex>, title: &str, lines: &[String]) {
    add_rect(
        vertices,
        -480.0,
        -272.0,
        960.0,
        544.0,
        [0.012, 0.016, 0.023],
    );
    let heading = fit_text(title, 432.0, 1.0);
    draw_text(vertices, &heading, 24.0, 53.0, 1.0, [0.75, 0.85, 0.8]);
    for (index, line) in lines.iter().take(6).enumerate() {
        let y = f32::from(u8::try_from(index).unwrap_or(6)).mul_add(18.0, 86.0);
        let fitted = fit_text(line, 432.0, 1.0);
        draw_text(vertices, &fitted, 24.0, y, 1.0, [0.76, 0.78, 0.8]);
    }
    draw_text(
        vertices,
        "ENTER / ESC - CONTINUE",
        24.0,
        223.0,
        1.0,
        [0.5, 0.58, 0.62],
    );
}

/// Word wraps authored guidance to the actual fixed-width panel. Long words
/// split safely at character boundaries; authored paragraph boundaries survive.
#[must_use]
pub fn wrap_guidance(lines: &[String]) -> Vec<String> {
    const WIDTH: usize = 54;
    let mut wrapped = Vec::new();
    for paragraph in lines.iter().flat_map(|line| line.split('\n')) {
        let mut row = String::new();
        for word in paragraph.split_whitespace() {
            if !row.is_empty()
                && row
                    .chars()
                    .count()
                    .saturating_add(1)
                    .saturating_add(word.chars().count())
                    > WIDTH
            {
                wrapped.push(std::mem::take(&mut row));
            }
            if !row.is_empty() {
                row.push(' ');
            }
            for character in word.chars() {
                if row.chars().count() >= WIDTH {
                    wrapped.push(std::mem::take(&mut row));
                }
                row.push(character);
            }
        }
        wrapped.push(row.trim_end().to_owned());
    }
    wrapped
}

/// Guidance keeps the established dismissal keys when wrapping creates pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuidanceNavigation {
    Dismiss,
    Page(usize),
    Ignored,
}
#[must_use]
pub(crate) fn guidance_navigation(
    key: sdl3::keyboard::Keycode,
    page: usize,
    rows: usize,
) -> GuidanceNavigation {
    use sdl3::keyboard::Keycode;
    if key == Keycode::Return || key == Keycode::Escape {
        GuidanceNavigation::Dismiss
    } else if key == Keycode::PageDown {
        GuidanceNavigation::Page(
            page.saturating_add(1)
                .min(rows.div_ceil(6).saturating_sub(1)),
        )
    } else if key == Keycode::PageUp {
        GuidanceNavigation::Page(page.saturating_sub(1))
    } else {
        GuidanceNavigation::Ignored
    }
}

/// Count of fully readable description pages in Explore.
#[must_use]
pub fn description_pages(text: &str) -> usize {
    menu::wrap(text, 56).len().div_ceil(12).max(1)
}

fn adjust_style(ui: &mut UiState, settings: &mut Settings, direction: i32) {
    settings.visual_style = settings.visual_style.step(direction);
    ui.set_status(
        format!("{} style applied", settings.visual_style.label()),
        false,
    );
}

fn adjust_spatial_audio(ui_state: &mut UiState, settings: &mut Settings) {
    settings.set_spatial_audio(settings.spatial_audio.toggled());
    ui_state.set_status(settings.spatial_audio.label(), false);
}

fn adjust_bloom(ui_state: &mut UiState, settings: &mut Settings) {
    let next = settings.toggle_bloom();
    ui_state.set_status(format!("Bloom {}", on_off(next).to_lowercase()), false);
}

/// Static Source-style transition card over the retained last gameplay image.
pub fn append_transition_loading(vertices: &mut Vec<Vertex>) {
    let label = "LOADING...";
    let width = text_width(label, 1.0);
    let left = (480.0 - width) * 0.5;
    add_rect_rgba(
        vertices,
        left - 7.0,
        125.0,
        left + width + 7.0,
        146.0,
        [0.08, 0.08, 0.07, 0.94],
    );
    draw_text(vertices, label, left, 132.0, 1.0, [0.85, 0.84, 0.75]);
}

/// Action feedback for the target under the crosshair.
pub fn append_interaction_prompt(vertices: &mut Vec<Vertex>, prompt: &str) {
    const MAX_WIDTH: f32 = 420.0;
    const SCALE: f32 = 0.875;
    let mut lines = wrap_text(prompt, MAX_WIDTH, SCALE);
    if lines.len() > 2 {
        lines = vec![fit_text(prompt, MAX_WIDTH, SCALE)];
    }
    let width = lines
        .iter()
        .map(|line| text_width(line, SCALE))
        .fold(0.0_f32, f32::max);
    let left = (480.0 - width) * 0.5;
    let plate_bottom = f32::from(u8::try_from(lines.len()).unwrap_or(1)).mul_add(9.0, 239.0);
    add_rect_rgba(
        vertices,
        left - 5.0,
        232.0,
        left + width + 5.0,
        plate_bottom,
        [0.06, 0.07, 0.075, 0.9],
    );
    for (line, text) in lines.iter().enumerate() {
        draw_text(
            vertices,
            text,
            (480.0 - text_width(text, SCALE)) * 0.5,
            row_y(line, 8.0, 235.0),
            SCALE,
            [0.88, 0.88, 0.82],
        );
    }
}
