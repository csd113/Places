//! Small reference-space layouts shared by rendering and pointer input.
use super::{
    LocalHostStatus, SettingsPage, SettingsRowKind, SettingsValue, UiState, add_rect,
    add_rect_rgba, draw_text, fit_text, row_y, settings_rows, text_width, wrap_text,
};
use crate::{
    engine::render::{DrawableSize, Vertex},
    game::AppState,
    game::display::DisplayStatus,
    game::settings::{AudioVolume, PlayerName, Settings, WindowMode},
};

mod draw;
mod lan;
mod layout;
mod navigation;
pub use draw::level_icon_bounds;
pub(super) use draw::loading;
use draw::{
    checkpoint_geometry, draw_description, draw_empty_state, draw_error, draw_modals,
    draw_page_help, draw_rows, draw_status, main_geometry, multiplayer_name_geometry, panel,
    small_line,
};
pub use layout::{MenuLayout, MenuRect, MenuRow, menu_layout};
use layout::{clean_setting_value, rect, row, visible_offset};
pub use navigation::CapturedVolumeMotion;

pub use lan::lobby_icon_bounds;

const TEXT: [f32; 3] = [1.0, 0.95, 0.84];
const MUTED: [f32; 3] = [0.65, 0.65, 0.59];
const ACCENT: [f32; 3] = [1.0, 0.86, 0.25];
const LEFT: f32 = 36.0;
const RIGHT: f32 = 444.0;
const DETAILS_BUTTON: MenuRect = rect(344.0, 237.0, RIGHT, 249.0);
const MAIN_LABEL_SCALE: f32 = 1.4;
const LOCAL_GAME_VISIBLE_ROWS: usize = 4;
const VOLUME_LEFT: f32 = 324.0;
const VOLUME_RIGHT: f32 = 420.0;
const VOLUME_WIDTH: f32 = VOLUME_RIGHT - VOLUME_LEFT;

pub(super) fn volume_at(x: f32) -> f32 {
    (((x - VOLUME_LEFT) / VOLUME_WIDTH).clamp(0.0, 1.0) * 100.0).round() / 100.0
}
pub const LEVEL_IMPORT_ACTIONS: [&str; 4] = ["Import file", "Scan folder", "Open folder", "Back"];
pub const SEARCH_LOCAL_ACTION: usize = LEVEL_IMPORT_ACTIONS.len();
pub const EXPLORE_ACTION_COUNT: usize = SEARCH_LOCAL_ACTION.saturating_add(1);
pub const PAUSE_ACTION_COUNT: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuIntent {
    Activate,
    Adjust(i32),
    Scroll(i32),
    CancelRebind,
    CancelLoad,
    Dismiss,
    RetryLoad,
    Page(i32),
    Volume(AudioVolume),
    Details,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MenuHit {
    pub index: usize,
    pub intent: MenuIntent,
}

fn selected_index(state: AppState, ui: &UiState) -> usize {
    if let Some(join) = &ui.local_games.join {
        return usize::from(!join.download_selected);
    }
    if ui.multiplayer_name_draft.is_some() {
        return ui.pointer.hover.map_or(0, |hit| hit.index);
    }
    if ui.resume_offer.is_some() {
        return ui.resume_index;
    }
    match state {
        AppState::MainMenu => ui.main_menu_idx,
        AppState::LevelSelect => ui.level_select_idx,
        AppState::LocalGames => ui.local_games.selection,
        AppState::Paused => ui.pause_menu_idx,
        AppState::Settings | AppState::PauseSettings => {
            ui.restore_confirmation.map_or(ui.settings_idx, usize::from)
        }
        AppState::Playing => 0,
    }
}

fn screen_titles(state: AppState, ui: &UiState) -> (&str, &str) {
    let (title, subtitle) = match state {
        AppState::MainMenu => ("Places", "an experience"),
        AppState::Paused => (
            "PAUSED",
            ui.current_map.as_deref().unwrap_or("Your current visit"),
        ),
        AppState::LevelSelect => ("EXPLORE", "Choose a place. Tab: details."),
        AppState::LocalGames => (
            "LOCAL GAMES",
            if ui.local_games.searching {
                "Searching your local network..."
            } else if ui.local_games.entries.is_empty() {
                "No games found. Search again or host a lobby."
            } else {
                "Map / Host"
            },
        ),
        AppState::Settings | AppState::PauseSettings => (
            ui.settings_page.title(),
            match ui.settings_page {
                SettingsPage::Root => "Preferences are saved as you change them.",
                SettingsPage::Graphics => "Settings / Graphics",
                SettingsPage::Display => "Settings / Display",
                SettingsPage::Audio => "Settings / Audio",
                SettingsPage::Multiplayer => "Settings / Multiplayer",
                SettingsPage::Controls => {
                    if ui.settings_idx < 11 {
                        "Key bindings"
                    } else {
                        "Look and movement"
                    }
                }
            },
        ),
        AppState::Playing => ("", ""),
    };
    (title, subtitle)
}

pub(super) fn geometry(
    state: AppState,
    ui: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
    version: &str,
    drawable: DrawableSize,
) -> Vec<Vertex> {
    if ui.loading_map {
        return loading(ui, version);
    }
    if state == AppState::Playing {
        return Vec::new();
    }
    let mut vertices = Vec::new();
    if state == AppState::MainMenu {
        return main_geometry(ui, settings, version, drawable);
    }
    if ui.resume_offer.is_some() {
        return checkpoint_geometry(state, ui, settings, display);
    }
    let layout = menu_layout(state, ui, settings, display);
    if let Some(dialog) = &ui.local_games.join {
        return lan::dialog_geometry(dialog, &layout, ui);
    }
    if state == AppState::LocalGames
        && let Some(view) = &ui.local_games.lobby
    {
        return lan::lobby_geometry(view, &layout, ui);
    }
    if let Some(draft) = &ui.multiplayer_name_draft {
        return multiplayer_name_geometry(draft, &layout, state, ui);
    }
    if matches!(state, AppState::Settings | AppState::PauseSettings)
        && ui.restore_confirmation.is_some()
    {
        panel(
            &mut vertices,
            "Restore Defaults?",
            "This replaces all saved preferences, including key bindings.",
            false,
        );
        draw_rows(&mut vertices, &layout, state, ui);
        small_line(
            &mut vertices,
            "Click / Enter: select   Esc: cancel",
            250.0,
            MUTED,
        );
        return vertices;
    }
    let (title, subtitle) = screen_titles(state, ui);
    panel(&mut vertices, title, subtitle, state == AppState::MainMenu);
    if state == AppState::LocalGames
        && !ui.local_games.searching
        && !ui.local_games.entries.is_empty()
    {
        draw_text(&mut vertices, "Session", 329.0, 50.0, 0.875, MUTED);
    }
    draw_rows(&mut vertices, &layout, state, ui);
    draw_empty_state(&mut vertices, state, ui);
    if layout.details_available.is_some() {
        draw_text(
            &mut vertices,
            "Details (Tab)",
            DETAILS_BUTTON.left + 4.0,
            238.0,
            0.875,
            ACCENT,
        );
    }
    if layout.details {
        draw_description(&mut vertices, ui);
        return vertices;
    }
    draw_page_help(&mut vertices, state, ui, settings, display, version);
    draw_modals(&mut vertices, ui);
    if ui.status_is_modal() {
        draw_error(&mut vertices, ui);
    }

    vertices
}

/// Character-boundary wrapping with preserved paragraph breaks.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty()
                && line
                    .chars()
                    .count()
                    .saturating_add(word.chars().count())
                    .saturating_add(1)
                    > width
            {
                lines.push(line.trim_end().to_string());
                line.clear();
            }
            for character in word.chars() {
                if line.chars().count() >= width {
                    lines.push(line.trim_end().to_string());
                    line.clear();
                }
                line.push(character);
            }
            line.push(' ');
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}
