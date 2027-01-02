//! Settings pages, rows, intents and value adjustments.

use crate::engine::level::PresentationLocks;

use crate::game::display::{
    DisplayStatus, GraphicsState, format_resolution, monitor_label, refresh_label,
    requested_fullscreen_mode, resolution_label, select_fullscreen_mode, step_display_mode,
    step_resolution,
};

use crate::game::settings::{AudioVolume, KeyBindings, Settings, WindowMode};

use super::UiState;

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
