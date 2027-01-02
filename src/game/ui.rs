pub use crate::engine::render::text::{fit_text, text_width, wrap_text};

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::engine::font::{get_char_uv, get_white_uv};
use crate::engine::level::PresentationLocks;
use crate::engine::render::{DrawableSize, Vertex};
use crate::game::AppState;
use crate::game::display::DisplayStatus;
use crate::game::multiplayer::lobby::{Choice, Phase, Snapshot};
use crate::game::multiplayer::{
    DownloadRetention, LanLifecycle, LocalGame, PackageOffer, PlayerName,
};
use crate::game::settings::{AudioVolume, Settings};

mod health;
pub(super) mod horde;
mod hud;
mod menu;
pub(super) mod menu_background;
pub mod perf_overlay;
mod pointer;
mod presence;
mod settings;
mod subtitles;
pub mod world_labels;

pub(crate) use hud::{GuidanceNavigation, guidance_navigation};
pub use hud::{
    append_crosshair, append_guidance, append_interaction_hint, append_interaction_prompt,
    append_run_feedback, append_transition_loading, wrap_guidance,
};
pub use settings::{
    SETTINGS_SECTIONS, SettingsAction, SettingsPage, SettingsRow, SettingsRowKind, SettingsValue,
    activate_settings_item, activate_settings_row, any_graphics_override, settings_rows,
};

pub(crate) use health::pistol_ammo_label;
pub use health::{
    append_flashlight_status, append_pistol_ammo, append_player_health, flashlight_status,
};
pub(crate) use menu::{
    CapturedVolumeMotion, EXPLORE_ACTION_COUNT, PAUSE_ACTION_COUNT, SEARCH_LOCAL_ACTION,
    level_icon_bounds, lobby_icon_bounds,
};
pub use menu::{MenuHit, MenuIntent, MenuLayout, menu_layout};
pub use pointer::MenuPointer;
pub(crate) use subtitles::Subtitles;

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

/// Count of fully readable description pages in Explore.
#[must_use]
pub fn description_pages(text: &str) -> usize {
    menu::wrap(text, 56).len().div_ceil(12).max(1)
}
