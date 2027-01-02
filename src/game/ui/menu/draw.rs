//! Rows, cards, descriptions and modal overlays.

use super::{
    ACCENT, AppState, AudioVolume, DETAILS_BUTTON, DisplayStatus, DrawableSize, LEFT,
    LocalHostStatus, MAIN_LABEL_SCALE, MUTED, MenuHit, MenuIntent, MenuLayout, MenuRow, RIGHT,
    SEARCH_LOCAL_ACTION, Settings, SettingsPage, SettingsRowKind, SettingsValue, TEXT, UiState,
    VOLUME_LEFT, VOLUME_RIGHT, VOLUME_WIDTH, Vertex, WindowMode, add_rect, add_rect_rgba,
    clean_setting_value, draw_text, fit_text, lan, menu_layout, row_y, selected_index,
    settings_rows, text_width, wrap, wrap_text,
};

pub(super) fn panel(vertices: &mut Vec<Vertex>, title: &str, subtitle: &str, transparent: bool) {
    let opacity = if transparent { 0.0 } else { 0.94 };
    add_rect_rgba(
        vertices,
        20.0,
        12.0,
        460.0,
        260.0,
        [0.06, 0.06, 0.05, opacity],
    );
    add_rect_rgba(
        vertices,
        22.0,
        14.0,
        458.0,
        258.0,
        [0.12, 0.11, 0.10, opacity],
    );
    draw_text(vertices, title, LEFT, 26.0, 2.0, ACCENT);
    for (line, text) in wrap_text(subtitle, 408.0, 0.75).iter().take(2).enumerate() {
        draw_text(vertices, text, LEFT, row_y(line, 7.0, 49.0), 0.75, MUTED);
    }
    add_rect(vertices, LEFT, 62.0, RIGHT, 63.0, [0.25, 0.24, 0.19]);
}

pub(super) fn small_line(vertices: &mut Vec<Vertex>, text: &str, y: f32, color: [f32; 3]) {
    draw_text(
        vertices,
        &fit_text(text, 408.0, 0.875),
        LEFT,
        y,
        0.875,
        color,
    );
}

/// Menu icon placement shares visible-row scrolling and hit layout.
#[must_use]
pub fn level_icon_bounds(row: &MenuRow) -> [f32; 4] {
    [row.bounds.left + 8.0, row.bounds.top + 10.5, 80.0, 45.0]
}

fn draw_icon_fallback(vertices: &mut Vec<Vertex>, row: &MenuRow) {
    let [left, top, width, height] = level_icon_bounds(row);
    add_rect(
        vertices,
        left,
        top,
        left + width,
        top + height,
        [0.12, 0.14, 0.16],
    );
    draw_text(
        vertices,
        "P",
        width.mul_add(0.5, left) - 4.0,
        height.mul_add(0.5, top) - 4.0,
        1.0,
        MUTED,
    );
}

pub(super) fn draw_rows(
    vertices: &mut Vec<Vertex>,
    layout: &MenuLayout,
    state: AppState,
    ui: &UiState,
) {
    let selected = selected_index(state, ui);
    for entry in &layout.rows {
        let bounds = entry.bounds;
        let active = entry.index == selected;
        if state == AppState::LevelSelect && entry.index < ui.level_entries.len() {
            add_rect_rgba(
                vertices,
                bounds.left,
                bounds.top,
                bounds.right,
                bounds.bottom,
                [0.08, 0.10, 0.11, 0.95],
            );
        }
        if state == AppState::LevelSelect
            && entry.index == ui.level_entries.len().saturating_add(SEARCH_LOCAL_ACTION)
            && ui.resume_offer.is_none()
        {
            add_rect_rgba(
                vertices,
                bounds.left,
                bounds.top,
                bounds.right,
                bounds.bottom,
                [0.18, 0.17, 0.12, 0.95],
            );
        }
        if active {
            add_rect_rgba(
                vertices,
                bounds.left,
                bounds.top,
                bounds.right,
                bounds.bottom,
                if state == AppState::MainMenu {
                    [0.035, 0.045, 0.05, 0.45]
                } else {
                    [0.25, 0.23, 0.16, 1.0]
                },
            );
            add_rect(
                vertices,
                bounds.left,
                bounds.top,
                bounds.left + 2.0,
                bounds.bottom,
                ACCENT,
            );
        }
        let color = if !entry.enabled {
            MUTED
        } else if active {
            ACCENT
        } else {
            TEXT
        };
        if state == AppState::LocalGames
            && ui.local_games.join.is_none()
            && let Some(view) = &ui.local_games.lobby
            && entry.index < view.count()
        {
            lan::draw_choice(vertices, entry, view, color);
            continue;
        }
        if state == AppState::LocalGames
            && ui.local_games.join.is_none()
            && let Some(game) = ui.local_games.entries.get(entry.index)
        {
            lan::draw_game(vertices, bounds, game, color);
            continue;
        }
        draw_row_label(vertices, entry, state, ui, color);
        draw_value(vertices, entry, state, ui, color);
    }
    for (heading, y) in &layout.headings {
        draw_text(vertices, heading, LEFT + 8.0, *y, 0.75, MUTED);
    }
    draw_scroll(vertices, layout, ui);
}

fn draw_row_label(
    vertices: &mut Vec<Vertex>,
    entry: &MenuRow,
    state: AppState,
    ui: &UiState,
    color: [f32; 3],
) {
    let bounds = entry.bounds;
    let has_icon = state == AppState::LevelSelect
        && ui.resume_offer.is_none()
        && entry.index < ui.level_entries.len();
    if has_icon {
        draw_level_card(vertices, entry, color);
        return;
    }
    if matches!(state, AppState::Settings | AppState::PauseSettings)
        && draw_warning_label(vertices, entry, color)
    {
        return;
    }
    let settings_page = matches!(state, AppState::Settings | AppState::PauseSettings);
    let main = state == AppState::MainMenu;
    let width = if main {
        bounds.right - bounds.left - 16.0
    } else if state == AppState::LevelSelect && ui.resume_offer.is_none() {
        bounds.right - bounds.left - 8.0
    } else if settings_page {
        388.0
    } else if entry.value.is_empty() {
        360.0
    } else {
        236.0
    };
    let scale = if main { MAIN_LABEL_SCALE } else { 1.0 };
    let tall = settings_page && bounds.bottom - bounds.top > 20.0;
    draw_text(
        vertices,
        &fit_text(&entry.label, width, scale),
        bounds.left + 8.0,
        if tall {
            bounds.top + 4.0
        } else {
            bounds.top + 5.0
        },
        scale,
        color,
    );
}

fn draw_level_card(vertices: &mut Vec<Vertex>, entry: &MenuRow, color: [f32; 3]) {
    draw_icon_fallback(vertices, entry);
    let bounds = entry.bounds;
    let left = bounds.left + 100.0;
    let width = bounds.right - left - 8.0;
    let lines = wrap(&entry.label, 14);
    for (line, text) in lines.iter().take(3).enumerate() {
        let fitted_title = if line == 2 && lines.len() > 3 {
            fit_text(&lines.get(2..).unwrap_or_default().join(" "), width, 0.75)
        } else {
            fit_text(text, width, 0.75)
        };
        draw_text(
            vertices,
            &fitted_title,
            left,
            row_y(line, 10.0, bounds.top + 18.0),
            0.75,
            color,
        );
    }
}
/// Keep the complete opt-in warning on two lines inside its taller hit target.
fn draw_warning_label(vertices: &mut Vec<Vertex>, entry: &MenuRow, color: [f32; 3]) -> bool {
    let Some((label, warning)) = entry.label.split_once(" (WARNING ") else {
        return false;
    };
    let bounds = entry.bounds;
    draw_text(
        vertices,
        label,
        bounds.left + 8.0,
        bounds.top + 4.0,
        1.0,
        color,
    );
    draw_text(
        vertices,
        &format!("(WARNING {warning}"),
        bounds.left + 8.0,
        bounds.top + 15.0,
        0.75,
        color,
    );
    true
}

fn draw_scroll(vertices: &mut Vec<Vertex>, layout: &MenuLayout, ui: &UiState) {
    if let Some((offset, visible, total)) = layout.scroll {
        let first = offset.saturating_add(1);
        let last = offset.saturating_add(visible).min(total);
        // Count lives on the right of the subtitle, while its title stays short.
        let count = format!("{first}-{last} / {total}");
        draw_text(
            vertices,
            &count,
            RIGHT - text_width(&count, 0.875),
            50.0,
            0.875,
            MUTED,
        );
        for (top, direction, enabled, symbol) in [
            (64.0, -1_i32, offset > 0, "^"),
            (186.0, 1_i32, last < total, "v"),
        ] {
            let hover = ui.pointer.hover
                == Some(MenuHit {
                    index: 0,
                    intent: MenuIntent::Scroll(direction),
                });
            add_rect(
                vertices,
                444.0,
                top,
                458.0,
                top + 16.0,
                if hover && enabled {
                    [0.36, 0.32, 0.19]
                } else {
                    [0.18, 0.17, 0.13]
                },
            );
            draw_text(
                vertices,
                symbol,
                447.0,
                top + 4.0,
                1.0,
                if enabled { ACCENT } else { [0.37, 0.36, 0.31] },
            );
        }
    }
}

fn draw_value(
    vertices: &mut Vec<Vertex>,
    entry: &MenuRow,
    state: AppState,
    ui: &UiState,
    color: [f32; 3],
) {
    let bounds = entry.bounds;
    if let Some((_, amount)) = entry.slider {
        let y = bounds.top + 10.0;
        let x = amount.mul_add(VOLUME_WIDTH, VOLUME_LEFT);
        add_rect(
            vertices,
            VOLUME_LEFT,
            y,
            VOLUME_RIGHT,
            y + 2.0,
            [0.3, 0.3, 0.27],
        );
        add_rect(vertices, VOLUME_LEFT, y, x, y + 2.0, ACCENT);
        add_rect(vertices, x - 2.0, y - 3.0, x + 2.0, y + 5.0, TEXT);
        draw_text(
            vertices,
            &format!("{:.0}%", amount * 100.0),
            278.0,
            bounds.top + 5.0,
            0.75,
            color,
        );
        for (marker_x, intent, symbol) in [
            (308.0, MenuIntent::Adjust(-1), "<"),
            (428.0, MenuIntent::Adjust(1), ">"),
        ] {
            if ui.pointer.hover
                == Some(MenuHit {
                    index: entry.index,
                    intent,
                })
            {
                add_rect(
                    vertices,
                    marker_x - 8.0,
                    bounds.top,
                    marker_x + 16.0,
                    bounds.bottom,
                    [0.36, 0.32, 0.19],
                );
            }
            draw_text(vertices, symbol, marker_x, bounds.top + 5.0, 1.0, color);
        }
        return;
    }
    if !entry.value.is_empty() {
        let clean = clean_setting_value(&entry.value, entry.adjustable);
        let tall = matches!(state, AppState::Settings | AppState::PauseSettings)
            && bounds.bottom - bounds.top > 20.0
            && !entry.label.contains(" (WARNING ");
        if tall {
            let value_area = if entry.adjustable { 248.0 } else { 388.0 };
            for (line, text) in wrap_text(&clean, value_area, 0.75).iter().enumerate() {
                draw_text(
                    vertices,
                    text,
                    bounds.left + 8.0,
                    row_y(line, 10.0, bounds.top + 15.0),
                    0.75,
                    color,
                );
            }
            if entry.adjustable && entry.enabled {
                draw_adjust_arrows(vertices, entry, ui, color, bounds.top + 15.0);
            }
            return;
        }
        if entry.adjustable && entry.enabled {
            let value = fit_text(&clean, 96.0, 0.875);
            draw_text(
                vertices,
                &value,
                (96.0 - text_width(&value, 0.875)).mul_add(0.5, 324.0),
                bounds.top + 5.0,
                0.875,
                color,
            );
            draw_adjust_arrows(vertices, entry, ui, color, bounds.top + 5.0);
        } else {
            let value = fit_text(&clean, entry.value_max.max(1.0), 0.875);
            draw_text(
                vertices,
                &value,
                RIGHT - text_width(&value, 0.875) - 8.0,
                bounds.top + 5.0,
                0.875,
                color,
            );
        }
    }
}

fn draw_adjust_arrows(
    vertices: &mut Vec<Vertex>,
    entry: &MenuRow,
    ui: &UiState,
    color: [f32; 3],
    y: f32,
) {
    let bounds = entry.bounds;
    for (x, intent, symbol) in [
        (308.0, MenuIntent::Adjust(-1), "<"),
        (428.0, MenuIntent::Adjust(1), ">"),
    ] {
        if ui.pointer.hover
            == Some(MenuHit {
                index: entry.index,
                intent,
            })
        {
            add_rect(
                vertices,
                x - 8.0,
                bounds.top,
                x + 16.0,
                bounds.bottom,
                [0.36, 0.32, 0.19],
            );
        }
        draw_text(vertices, symbol, x, y, 1.0, color);
    }
}

const fn volume_description(control: AudioVolume) -> &'static str {
    match control {
        AudioVolume::Master => "Overall sound level. Mute keeps your volume choices.",
        AudioVolume::Effects => "Movement, doors and general effects.",
        AudioVolume::Ambient => "Environmental sounds around you.",
        AudioVolume::PropSound => "Sounds emitted by props, including impacts.",
        AudioVolume::Music => "Room music. Turn it down to hear the space on its own.",
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "One exhaustive description table keeps every menu row's help next to its behavior."
)]
fn description(
    state: AppState,
    ui: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
) -> &'static str {
    match state {
        AppState::MainMenu => match ui.main_menu_idx {
            0 => "Choose a place to explore at your own pace.",
            1 => "Graphics, display, audio, controls and player appearance.",
            2 => "Open the Places level editor.",
            _ => "Close Places.",
        },
        AppState::Paused => pause_description(ui),
        AppState::LevelSelect | AppState::LocalGames | AppState::Playing => "",
        AppState::Settings | AppState::PauseSettings => {
            let rows = settings_rows(
                ui.settings_page,
                settings,
                display,
                ui.advanced_expanded,
                ui.map_presentation,
            );
            match rows.get(ui.settings_idx).map(|row| &row.kind) {
                Some(SettingsRowKind::Open(SettingsPage::Graphics)) => {
                    "Image quality, lighting and effects."
                }
                Some(SettingsRowKind::Open(SettingsPage::Display)) => {
                    "Window mode and window size."
                }
                Some(SettingsRowKind::Open(SettingsPage::Audio)) => {
                    "Master, environmental, prop and effects volume."
                }
                Some(SettingsRowKind::Open(SettingsPage::Controls)) => {
                    "Key bindings, mouse look and movement."
                }
                Some(SettingsRowKind::Open(SettingsPage::Multiplayer)) => {
                    "Local player name, appearance and download preferences."
                }
                Some(SettingsRowKind::MultiplayerName) => "Name shown to local players.",
                Some(SettingsRowKind::KeepDownloadedMaps) => "Applies to future downloads.",
                Some(SettingsRowKind::Credits) => "Project credits and license information.",
                Some(SettingsRowKind::RestoreDefaults) => {
                    "Restore all preferences, including audio and controls."
                }
                Some(SettingsRowKind::Binding(_)) => {
                    "Select a binding, then press a key. Esc cancels."
                }
                Some(SettingsRowKind::Advanced) => {
                    "Render scale, textures, filtering, reflections and character shadows."
                }
                Some(SettingsRowKind::Value(value)) => match value {
                    SettingsValue::VisualStyle if ui.map_presentation.visual_style.is_some() => {
                        "Controlled by this map. Your saved visual style returns when you leave."
                    }
                    SettingsValue::VisualStyle => {
                        "Standard, CRT, Legacy or VHS. Applies immediately; quality stays independent."
                    }
                    SettingsValue::GraphicsQuality => {
                        "Use arrows to change presets. Select to restore this preset and turn Auto off."
                    }
                    SettingsValue::AutoQuality => {
                        "Tune for 60 FPS during play. Manual quality edits turn Auto off."
                    }
                    SettingsValue::RenderScale => {
                        "Resolution of the 3D scene. Menus stay at full resolution."
                    }
                    SettingsValue::Textures => {
                        "Maximum texture edge. Use 512 px to reduce memory use."
                    }
                    SettingsValue::AntiAliasing => {
                        "Smooth 3D edges before the visual style and UI are drawn."
                    }
                    SettingsValue::Blood => {
                        "Dynamic blood marks and droplets. Turning off clears all existing effects."
                    }
                    SettingsValue::Bloom => "A soft glow around bright surfaces.",
                    SettingsValue::Vsync => "Match frame presentation to your display.",
                    SettingsValue::Filtering if ui.map_presentation.texture_filtering.is_some() => {
                        "Controlled by this map. Your saved texture filtering is unchanged."
                    }
                    SettingsValue::Filtering => {
                        "Clarity of textures viewed at a distance or angle."
                    }
                    SettingsValue::Lighting => "Shadow detail, bounced light and contact shading.",
                    SettingsValue::Reflections => "Reflected surroundings on shiny surfaces.",
                    SettingsValue::RealCharacterSelfShadows => {
                        "Realtime body and mouth self shadows. Major performance hit; floor shadows stay enabled."
                    }
                    SettingsValue::WindowMode => {
                        "Windowed, borderless, or a monitor-reported fullscreen mode."
                    }
                    SettingsValue::Resolution
                        if settings.window_mode() == WindowMode::Fullscreen =>
                    {
                        "Choose a supported fullscreen resolution; select refresh rate separately."
                    }
                    SettingsValue::Resolution
                        if settings.window_mode() == WindowMode::Borderless =>
                    {
                        "Borderless uses the active monitor's current mode."
                    }
                    SettingsValue::Resolution => {
                        "Common window sizes that fit this display. Output pixels account for scaling."
                    }
                    SettingsValue::RefreshRate => {
                        "Exclusive fullscreen refresh rate. Windowed and borderless follow the desktop."
                    }
                    SettingsValue::OutputResolution => {
                        "Actual drawable pixels, before the independent 3D render scale."
                    }
                    SettingsValue::Monitor => {
                        "The current display mode. The desktop mode is shown when it differs."
                    }
                    SettingsValue::SpatialAudio => {
                        "Choose stereo speakers or measured headphone HRTF."
                    }
                    SettingsValue::Volume(control) => volume_description(*control),
                    SettingsValue::Mute => "Silence all sound; keep your volume choices.",
                    SettingsValue::MouseSensitivity => {
                        "How far the camera turns with mouse movement."
                    }
                    SettingsValue::LookSpeedH | SettingsValue::LookSpeedV => {
                        "Camera turning speed for the look keys."
                    }
                    SettingsValue::InvertLook => "Reverse vertical mouse and key look.",
                    SettingsValue::DeveloperConsole => {
                        "Enable testing commands. Press backtick during play."
                    }
                    SettingsValue::WalkSpeed => "Your movement speed while walking.",
                    SettingsValue::PlayerColour => "Choose a colour for your mannequin.",
                    SettingsValue::Fov => "How much of your surroundings you can see.",
                },
                Some(SettingsRowKind::Back | SettingsRowKind::Open(SettingsPage::Root)) | None => {
                    ""
                }
            }
        }
    }
}

const fn pause_description(ui: &UiState) -> &'static str {
    match ui.pause_menu_idx {
        0 => "Continue from where you paused.",
        1 => "Adjust preferences while your place stays paused.",
        2 => "Leave this visit and choose another place.",
        4 if ui.local_host_status.can_regroup() => "Travel to the host's current map.",
        _ if matches!(ui.local_host_status, LocalHostStatus::Open) => {
            "Your map is visible in Search for Local Games."
        }
        _ if matches!(ui.local_host_status, LocalHostStatus::Hosting(_)) => {
            "End this local session and keep playing."
        }
        _ if matches!(
            ui.local_host_status,
            LocalHostStatus::Joining | LocalHostStatus::Guest(_)
        ) =>
        {
            "Leave this local session and return to the main menu."
        }
        _ => "Make this map visible to players on your local network.",
    }
}

pub(super) fn checkpoint_geometry(
    state: AppState,
    ui: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
) -> Vec<Vertex> {
    let mut vertices = Vec::new();
    if let Some((message, _)) = &ui.resume_offer {
        panel(
            &mut vertices,
            "CONTINUE YOUR VISIT",
            "Start new keeps the old save until another checkpoint.",
            false,
        );
        for (index, line) in wrap(message, 60).iter().take(4).enumerate() {
            draw_text(
                &mut vertices,
                line,
                36.0,
                row_y(index, 11.0, 64.0),
                0.875,
                MUTED,
            );
        }
        draw_rows(
            &mut vertices,
            &menu_layout(state, ui, settings, display),
            state,
            ui,
        );
        return vertices;
    }
    vertices
}

pub(super) fn draw_page_help(
    vertices: &mut Vec<Vertex>,
    state: AppState,
    ui: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
    version: &str,
) {
    if let Some(seconds) = ui.display_revert_seconds {
        small_line(
            vertices,
            &format!("Keep this display mode? Reverting in {seconds}s"),
            238.0,
            ACCENT,
        );
        small_line(
            vertices,
            "Esc to undo   Any other key or click to keep",
            250.0,
            TEXT,
        );
        return;
    }
    let help_y = if matches!(state, AppState::LevelSelect | AppState::LocalGames) {
        0.0
    } else {
        226.0
    };
    if help_y > 0.0 && !ui.status_is_error {
        let help = description(state, ui, settings, display);
        let wrapped = wrap_text(help, 408.0, 0.75);
        let start = if wrapped.len() > 1 {
            help_y - 4.0
        } else {
            help_y
        };
        for (line, text) in wrapped.iter().take(2).enumerate() {
            draw_text(vertices, text, LEFT, row_y(line, 8.0, start), 0.75, MUTED);
        }
    }
    draw_menu_status(vertices, state, ui, settings, version);
    let legend = if state == AppState::MainMenu {
        "Click / Enter: select   W/S or arrows: move"
    } else if state == AppState::Paused {
        "Click / Enter: select   Esc: resume"
    } else if matches!(state, AppState::Settings | AppState::PauseSettings)
        && ui.settings_page != SettingsPage::Root
    {
        "Click: select/change   Arrows: move/change   Esc: back"
    } else {
        "Click / Enter: select   W/S or arrows: move   Esc: back"
    };
    if !ui.loading_map && ui.rebinding_action.is_none() {
        small_line(vertices, legend, 250.0, MUTED);
    }
}

fn draw_menu_status(
    vertices: &mut Vec<Vertex>,
    state: AppState,
    ui: &UiState,
    settings: &Settings,
    version: &str,
) {
    if let Some(message) = &ui.status_message {
        if !ui.status_is_modal() {
            let right =
                if state == AppState::LevelSelect && ui.level_select_idx < ui.level_entries.len() {
                    DETAILS_BUTTON.left - 8.0
                } else {
                    RIGHT
                };
            draw_notice(vertices, message, right);
        }
    } else if state == AppState::Paused {
        lan::draw_session_status(vertices, &ui.local_host_status, &settings.bindings);
    } else if state == AppState::MainMenu {
        small_line(vertices, &format!("v{version}"), 238.0, MUTED);
    } else if ui.settings_page == SettingsPage::Graphics
        && matches!(state, AppState::Settings | AppState::PauseSettings)
        && super::super::any_graphics_override(settings)
    {
        small_line(vertices, "* Startup override", 238.0, MUTED);
    }
}

pub(super) fn multiplayer_name_geometry(
    draft: &str,
    layout: &MenuLayout,
    state: AppState,
    ui: &UiState,
) -> Vec<Vertex> {
    let mut vertices = Vec::new();
    panel(
        &mut vertices,
        "Multiplayer Name",
        "Enter up to 24 letters, numbers, spaces or punctuation.",
        false,
    );
    add_rect(&mut vertices, LEFT, 91.0, RIGHT, 119.0, [0.08, 0.08, 0.07]);
    draw_text(
        &mut vertices,
        &format!("{draft}_"),
        44.0,
        101.0,
        1.0,
        ACCENT,
    );
    draw_rows(&mut vertices, layout, state, ui);
    small_line(&mut vertices, "Enter: save   Esc: cancel", 250.0, MUTED);
    vertices
}

pub(super) fn draw_empty_state(vertices: &mut Vec<Vertex>, state: AppState, ui: &UiState) {
    if state == AppState::LevelSelect && ui.level_entries.is_empty() {
        small_line(vertices, "No maps installed.", 108.0, MUTED);
        small_line(
            vertices,
            "Import a compiled .placesmap or a ZIP of maps.",
            124.0,
            MUTED,
        );
        small_line(
            vertices,
            "Or copy .placesmap files to Import, then scan the folder.",
            136.0,
            MUTED,
        );
        small_line(
            vertices,
            &fit_text(&format!("Import: {}", ui.import_directory), 432.0, 0.7),
            152.0,
            MUTED,
        );
    } else if state == AppState::MainMenu && ui.level_entries.is_empty() {
        small_line(
            vertices,
            "No maps installed. Open Explore to add maps.",
            198.0,
            MUTED,
        );
    }
}

/// Errors get two bounded lines above the navigation legend. Full diagnostics
/// remain in the log; external names cannot push text off the panel.
pub(super) fn draw_status(vertices: &mut Vec<Vertex>, message: &str, is_error: bool) {
    if is_error {
        let split = message
            .chars()
            .take(58)
            .enumerate()
            .filter_map(|(index, character)| {
                (index >= 30 && character.is_whitespace()).then_some(index.saturating_add(1))
            })
            .last()
            .unwrap_or(58);
        let first: String = message.chars().take(split).collect();
        let rest: String = message.chars().skip(split).take(59).collect();
        small_line(vertices, first.trim_end(), 234.0, [1.0, 0.57, 0.43]);
        small_line(vertices, &rest, 242.0, [1.0, 0.57, 0.43]);
    } else {
        draw_notice(vertices, message, RIGHT);
    }
}

fn draw_notice(vertices: &mut Vec<Vertex>, message: &str, right: f32) {
    draw_text(
        vertices,
        &fit_text(message, right - LEFT, 0.875),
        LEFT,
        238.0,
        0.875,
        [0.68, 0.82, 0.63],
    );
}

pub(super) fn draw_modals(vertices: &mut Vec<Vertex>, ui: &UiState) {
    if ui.credits.is_some() {
        add_rect_rgba(
            vertices,
            20.0,
            12.0,
            460.0,
            260.0,
            [0.025, 0.035, 0.04, 0.97],
        );
        draw_text(vertices, "PLACES", 36.0, 32.0, 3.0, TEXT);
        for (line, text) in [
            "Built with Rust, wgpu, SDL3, Luau and Kira.",
            "License notices are in LICENSE,",
            "THIRD_PARTY_LICENSES.txt and SDL3-LICENSE.txt.",
            "On Mac, see Places.app/Contents/Resources.",
            "On Windows, see the folder with places.exe.",
        ]
        .into_iter()
        .enumerate()
        {
            draw_text(vertices, text, 36.0, row_y(line, 17.0, 84.0), 0.875, TEXT);
        }
        draw_text(
            vertices,
            "Enter / Esc / click: back",
            36.0,
            236.0,
            1.0,
            ACCENT,
        );
    }
    if let Some(action) = ui.rebinding_action {
        add_rect_rgba(vertices, 22.0, 14.0, 458.0, 258.0, [0.06, 0.06, 0.05, 0.94]);
        draw_text(vertices, "PRESS A KEY", LEFT, 100.0, 2.0, ACCENT);
        small_line(
            vertices,
            &format!("Binding: {}", crate::game::settings::action_label(action)),
            132.0,
            TEXT,
        );
        add_rect(vertices, LEFT, 172.0, RIGHT, 192.0, [0.25, 0.23, 0.16]);
        draw_text(vertices, "Cancel", 48.0, 178.0, 1.0, ACCENT);
        small_line(
            vertices,
            "Esc or click Cancel to keep the current binding.",
            208.0,
            MUTED,
        );
    }
}

pub(in crate::game::ui) fn loading(ui: &UiState, _version: &str) -> Vec<Vertex> {
    let mut vertices = Vec::new();
    add_rect(
        &mut vertices,
        -480.0,
        -272.0,
        960.0,
        544.0,
        [0.018, 0.026, 0.032],
    );
    let label = "Loading level...";
    draw_text(
        &mut vertices,
        label,
        (480.0 - text_width(label, 1.0)) * 0.5,
        116.0,
        1.0,
        TEXT,
    );
    add_rect(
        &mut vertices,
        120.0,
        140.0,
        360.0,
        144.0,
        [0.16, 0.19, 0.20],
    );
    // Stage completion, not an estimate of elapsed time. Decoding and the final
    // GPU fence have unknown duration; they never acquire invented percentages.
    let right = (f32::from(ui.loading_step.min(super::super::LOADING_STEPS))
        / f32::from(super::super::LOADING_STEPS))
    .mul_add(240.0, 120.0);
    if right > 120.0 {
        add_rect(
            &mut vertices,
            120.0,
            140.0,
            right,
            144.0,
            [0.83, 0.78, 0.55],
        );
    }
    if ui.loading_step < super::super::LOADING_STEPS {
        // Travelling activity has no percentage meaning. The solid completed
        // portion above changes only when a real preparation milestone finishes.
        let travel = (348.0 - right).max(0.0);
        let marker = (f32::from(ui.loading_activity) / 72.0).mul_add(travel, right);
        add_rect(
            &mut vertices,
            marker,
            140.0,
            (marker + 12.0).min(360.0),
            144.0,
            [0.48, 0.54, 0.55],
        );
    }
    if ui.loading_map {
        let hover = ui
            .pointer
            .hover
            .is_some_and(|hit| hit.intent == MenuIntent::CancelLoad);
        if hover {
            add_rect_rgba(
                &mut vertices,
                LEFT,
                172.0,
                RIGHT,
                192.0,
                [0.12, 0.15, 0.16, 1.0],
            );
        }
        let cancel = "Esc / click: cancel";
        draw_text(
            &mut vertices,
            cancel,
            (480.0 - text_width(cancel, 0.75)) * 0.5,
            179.0,
            0.75,
            MUTED,
        );
    }
    vertices
}

pub(super) fn draw_description(vertices: &mut Vec<Vertex>, ui: &UiState) {
    add_rect_rgba(
        vertices,
        20.0,
        12.0,
        460.0,
        260.0,
        [0.025, 0.035, 0.04, 1.0],
    );
    draw_text(vertices, "ABOUT THIS PLACE", 36.0, 30.0, 1.25, ACCENT);
    let lines = wrap(&ui.place_details(), 56);
    let pages = lines.len().div_ceil(12).max(1);
    let page = ui.description_page.min(pages.saturating_sub(1));
    for (line, text) in lines
        .iter()
        .skip(page.saturating_mul(12))
        .take(12)
        .enumerate()
    {
        draw_text(vertices, text, 36.0, row_y(line, 11.0, 63.0), 0.875, TEXT);
    }
    draw_text(
        vertices,
        &format!(
            "Details {}/{}   Arrows / wheel: scroll",
            page.saturating_add(1),
            pages
        ),
        36.0,
        212.0,
        0.875,
        MUTED,
    );
    add_rect(vertices, 36.0, 232.0, 444.0, 252.0, [0.22, 0.21, 0.15]);
    draw_text(
        vertices,
        "Tab / Enter / Esc / click: back",
        46.0,
        238.0,
        0.875,
        ACCENT,
    );
}

pub(super) fn draw_error(vertices: &mut Vec<Vertex>, ui: &UiState) {
    add_rect_rgba(
        vertices,
        20.0,
        12.0,
        460.0,
        260.0,
        [0.025, 0.035, 0.04, 0.99],
    );
    draw_text(
        vertices,
        if ui.import_report.is_some() {
            "MAP IMPORT RESULTS"
        } else if ui.load_retry.is_some() {
            "MAP NEEDS A FRESH START"
        } else {
            "SOMETHING WENT WRONG"
        },
        36.0,
        30.0,
        1.5,
        if ui.import_report.is_some() {
            ACCENT
        } else {
            [1.0, 0.63, 0.45]
        },
    );
    let lines = wrap(
        ui.status_message.as_deref().unwrap_or("Please try again."),
        56,
    );
    let pages = lines.len().div_ceil(12).max(1);
    let page = ui.status_page.min(pages.saturating_sub(1));
    for (line, text) in lines
        .iter()
        .skip(page.saturating_mul(12))
        .take(12)
        .enumerate()
    {
        draw_text(vertices, text, 36.0, row_y(line, 11.0, 63.0), 0.875, TEXT);
    }
    draw_text(
        vertices,
        &format!(
            "Details {}/{}   Arrows / wheel: scroll",
            page.saturating_add(1),
            pages
        ),
        36.0,
        212.0,
        0.875,
        MUTED,
    );
    if ui.load_retry.is_some() {
        add_rect(vertices, 36.0, 232.0, 260.0, 252.0, [0.22, 0.21, 0.15]);
        add_rect(vertices, 274.0, 232.0, 444.0, 252.0, [0.13, 0.18, 0.19]);
        draw_text(
            vertices,
            "Enter: unload + retry",
            46.0,
            238.0,
            0.875,
            ACCENT,
        );
        draw_text(vertices, "Esc: keep map", 286.0, 238.0, 0.875, TEXT);
        return;
    }
    add_rect(vertices, 36.0, 232.0, 444.0, 252.0, [0.22, 0.21, 0.15]);
    draw_text(
        vertices,
        if ui.import_report.is_some() {
            "Enter / Esc: close"
        } else {
            "Enter / Esc: dismiss and try again"
        },
        46.0,
        238.0,
        0.875,
        ACCENT,
    );
}
pub(super) fn main_geometry(
    ui: &UiState,
    settings: &Settings,
    version: &str,
    drawable: DrawableSize,
) -> Vec<Vertex> {
    let mut vertices = Vec::new();
    let [left, top, _, bottom] = drawable.ui_bounds();
    // Keep the existing fade at x=0..224; fill the aspect-fit margin at its
    // left-edge opacity so the scene cannot show through at full brightness.
    if left < 0.0 {
        add_rect_rgba(
            &mut vertices,
            left,
            top,
            0.0,
            bottom,
            [0.018, 0.026, 0.032, 0.74],
        );
    }
    let fade_start = vertices.len();
    // Interpolate alpha across one quad. Separate constant-alpha strips made
    // visible vertical bands over the otherwise continuous scene lighting.
    add_rect_rgba(
        &mut vertices,
        0.0,
        top,
        224.0,
        bottom,
        [0.018, 0.026, 0.032, 0.74],
    );
    for vertex in vertices.iter_mut().skip(fade_start) {
        vertex.color[3] = (1.0 - vertex.pos[0] / 224.0) * 0.74;
    }
    let logo_start = vertices.len();
    draw_text(&mut vertices, "Places", 23.0, 22.0, 5.0, TEXT);
    // Keep the reference's tall, compact wordmark proportions with the committed atlas.
    for vertex in vertices.iter_mut().skip(logo_start) {
        if let Some(x) = vertex.pos.first_mut() {
            *x = (*x - 23.0).mul_add(0.60, 23.0);
        }
    }

    let layout = menu_layout(AppState::MainMenu, ui, settings, &DisplayStatus::default());
    draw_rows(&mut vertices, &layout, AppState::MainMenu, ui);
    draw_text(
        &mut vertices,
        "Enter: select   Arrows: move",
        25.0,
        244.0,
        0.75,
        MUTED,
    );
    draw_text(
        &mut vertices,
        &format!("v{version}"),
        25.0,
        257.0,
        0.65,
        MUTED,
    );
    if ui.status_is_error {
        draw_error(&mut vertices, ui);
    }
    draw_modals(&mut vertices, ui);
    vertices
}
