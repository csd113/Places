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
use sdl3::event::Event;
use std::hash::{Hash, Hasher};

#[path = "lan.rs"]
mod lan;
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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl MenuRect {
    pub fn contains(self, point: [f32; 2]) -> bool {
        point[0].is_finite()
            && point[1].is_finite()
            && point[0] >= self.left
            && point[0] < self.right
            && point[1] >= self.top
            && point[1] < self.bottom
    }
}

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

#[derive(Debug)]
pub struct MenuRow {
    pub index: usize,
    pub bounds: MenuRect,
    pub label: String,
    pub value: String,
    pub adjustable: bool,
    pub enabled: bool,
    /// Measured width available to a non-adjustable value on its row.
    pub value_max: f32,
    pub slider: Option<(AudioVolume, f32)>,
}

#[derive(Debug, Default)]
pub struct MenuLayout {
    pub rows: Vec<MenuRow>,
    /// Non-interactive group labels drawn above their first row.
    pub headings: Vec<(String, f32)>,
    pub scroll: Option<(usize, usize, usize)>,
    pub rebinding: bool,
    pub loading: bool,
    pub overlay: Option<bool>,
    pub load_retry: Option<()>,
    pub details: bool,
    pub details_available: Option<()>,
}

impl MenuLayout {
    pub(crate) fn contains_scroll_area(&self, point: [f32; 2]) -> bool {
        self.scroll.is_some() && rect(LEFT, 64.0, 458.0, 224.0).contains(point)
    }

    /// Tests the very same row rectangles the geometry draws. Arrow controls
    /// have fixed generous bounds; text length never changes their hit region.
    #[must_use]
    pub fn hit_test(&self, point: [f32; 2]) -> Option<MenuHit> {
        if let Some(error) = self.overlay {
            let intent =
                if self.load_retry.is_some() && rect(36.0, 232.0, 260.0, 252.0).contains(point) {
                    MenuIntent::RetryLoad
                } else if error && rect(36.0, 206.0, 444.0, 228.0).contains(point) {
                    MenuIntent::Page(if point[0] < 240.0 { -1 } else { 1 })
                } else {
                    MenuIntent::Dismiss
                };
            return rect(20.0, 12.0, 460.0, 260.0)
                .contains(point)
                .then_some(MenuHit { index: 0, intent });
        }
        if self.loading {
            return rect(LEFT, 172.0, RIGHT, 192.0)
                .contains(point)
                .then_some(MenuHit {
                    index: 0,
                    intent: MenuIntent::CancelLoad,
                });
        }
        if self.rebinding {
            return rect(LEFT, 172.0, RIGHT, 192.0)
                .contains(point)
                .then_some(MenuHit {
                    index: 0,
                    intent: MenuIntent::CancelRebind,
                });
        }
        if self.details {
            return rect(20.0, 12.0, 460.0, 260.0)
                .contains(point)
                .then_some(MenuHit {
                    index: 0,
                    intent: if point[1] >= 232.0 {
                        MenuIntent::Details
                    } else {
                        MenuIntent::Page(if point[1] < 120.0 { -1 } else { 1 })
                    },
                });
        }
        if self.details_available.is_some() && DETAILS_BUTTON.contains(point) {
            return Some(MenuHit {
                index: 0,
                intent: MenuIntent::Details,
            });
        }
        if let Some((offset, visible, total)) = self.scroll {
            for (top, direction, enabled) in [
                (64.0, -1_i32, offset > 0),
                (186.0, 1_i32, offset.saturating_add(visible) < total),
            ] {
                if enabled && rect(444.0, top, 458.0, top + 16.0).contains(point) {
                    return Some(MenuHit {
                        index: 0,
                        intent: MenuIntent::Scroll(direction),
                    });
                }
            }
        }
        self.rows
            .iter()
            .find(|row| row.bounds.contains(point))
            .map(|row| {
                let intent = if let Some((control, _)) = row.slider
                    && (VOLUME_LEFT..=VOLUME_RIGHT).contains(&point[0])
                {
                    MenuIntent::Volume(control)
                } else if row.adjustable && row.enabled && point[0] >= 300.0 && point[0] < 324.0 {
                    MenuIntent::Adjust(-1)
                } else if row.adjustable && row.enabled && point[0] >= 420.0 {
                    MenuIntent::Adjust(1)
                } else {
                    MenuIntent::Activate
                };
                MenuHit {
                    index: row.index,
                    intent,
                }
            })
    }
}

const fn rect(left: f32, top: f32, right: f32, bottom: f32) -> MenuRect {
    MenuRect {
        left,
        top,
        right,
        bottom,
    }
}

pub(super) fn visible_offset(
    scroll: usize,
    selected: usize,
    total: usize,
    visible: usize,
) -> usize {
    let bounded = scroll.min(total.saturating_sub(visible));
    if selected >= total {
        bounded
    } else if selected < bounded {
        selected
    } else if selected >= bounded.saturating_add(visible) {
        selected.saturating_sub(visible.saturating_sub(1))
    } else {
        bounded
    }
}

fn row(index: usize, label: String, value: String, top: f32, height: f32) -> MenuRow {
    MenuRow {
        index,
        label,
        value,
        bounds: rect(LEFT, top, RIGHT, top + height),
        adjustable: false,
        enabled: true,
        value_max: 140.0,
        slider: None,
    }
}

fn checkpoint_layout(ui: &UiState) -> Option<MenuLayout> {
    let mut layout = MenuLayout::default();
    if let Some((_, available)) = &ui.resume_offer {
        layout.details = false;
        layout.details_available = None;
        for (index, label) in ["Continue checkpoint", "Start new", "Back"]
            .into_iter()
            .enumerate()
        {
            let mut entry = row(
                index,
                label.into(),
                String::new(),
                row_y(index, 27.0, 121.0),
                22.0,
            );
            entry.enabled = index != 0 || *available;
            layout.rows.push(entry);
        }
        return Some(layout);
    }
    None
}

fn base_layout(state: AppState, ui: &UiState) -> MenuLayout {
    MenuLayout {
        rebinding: ui.rebinding_action.is_some(),
        loading: ui.loading_map,
        details: state == AppState::LevelSelect && ui.details_open.is_some(),
        details_available: (state == AppState::LevelSelect
            && ui.level_select_idx < ui.level_entries.len())
        .then_some(()),
        load_retry: ui.load_retry,
        overlay: if ui.status_is_modal() {
            Some(true)
        } else if ui.credits.is_some() {
            Some(false)
        } else {
            None
        },
        ..MenuLayout::default()
    }
}

/// All selectable rows, including pinned trailing actions and scroll controls.
#[must_use]
pub fn menu_layout(
    state: AppState,
    ui: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
) -> MenuLayout {
    if let Some(draft) = &ui.multiplayer_name_draft {
        let mut save = row(0, "Save".into(), String::new(), 139.0, 22.0);
        save.enabled = PlayerName::parse(draft).is_some();
        return MenuLayout {
            rows: vec![save, row(1, "Cancel".into(), String::new(), 166.0, 22.0)],
            ..MenuLayout::default()
        };
    }
    if let Some(join) = &ui.local_games.join
        && !ui.loading_map
    {
        let mut layout = MenuLayout::default();
        lan::dialog_layout(&mut layout, join);
        return layout;
    }
    if matches!(state, AppState::Settings | AppState::PauseSettings)
        && ui.restore_confirmation.is_some()
        && !ui.loading_map
    {
        return MenuLayout {
            rows: vec![
                row(0, "Cancel".into(), String::new(), 100.0, 22.0),
                row(1, "Restore Defaults".into(), String::new(), 127.0, 22.0),
            ],
            ..MenuLayout::default()
        };
    }
    let mut layout = base_layout(state, ui);
    if let Some(resume) = checkpoint_layout(ui) {
        return resume;
    }
    match state {
        AppState::Playing => {}
        AppState::MainMenu => {
            for (index, label) in ["Explore", "Settings", "Build/Edit Levels", "Exit"]
                .into_iter()
                .enumerate()
            {
                let mut entry = row(
                    index,
                    label.to_string(),
                    String::new(),
                    row_y(index, 19.0, 76.0),
                    18.0,
                );
                entry.bounds.left = 24.0;
                entry.bounds.right = 232.0;
                layout.rows.push(entry);
            }
        }
        AppState::Paused => {
            let multiplayer = lan::pause_action(&ui.local_host_status);
            let actions: [&str; PAUSE_ACTION_COUNT] = [
                lan::resume_action(&ui.local_host_status),
                "Settings",
                "Return to main menu",
                multiplayer,
            ];
            for (index, label) in actions.into_iter().enumerate() {
                layout.rows.push(row(
                    index,
                    label.to_string(),
                    String::new(),
                    row_y(index, 30.0, 88.0),
                    24.0,
                ));
            }
            if ui.local_host_status.can_regroup() {
                layout.rows.push(row(
                    PAUSE_ACTION_COUNT,
                    "Regroup with Host".into(),
                    String::new(),
                    row_y(PAUSE_ACTION_COUNT, 30.0, 88.0),
                    24.0,
                ));
            }
        }
        AppState::LevelSelect => level_select_layout(&mut layout, ui),
        AppState::LocalGames => local_games_layout(&mut layout, ui),
        AppState::Settings | AppState::PauseSettings => {
            settings_layout(&mut layout, ui, settings, display);
        }
    }
    layout
}

fn level_select_layout(layout: &mut MenuLayout, ui: &UiState) {
    let total = ui.level_entries.len();
    let offset = visible_offset(ui.level_scroll, ui.level_select_idx, total, 4);
    let mut search = row(
        total.saturating_add(SEARCH_LOCAL_ACTION),
        "Search for Local Games".into(),
        String::new(),
        28.0,
        18.0,
    );
    search.bounds.left = 250.0;
    layout.rows.push(search);
    for (position, (index, label)) in ui
        .level_entries
        .iter()
        .enumerate()
        .skip(offset)
        .take(4)
        .enumerate()
    {
        let col = f32::from(u8::try_from(position % 2).unwrap_or(0));
        let line = f32::from(u8::try_from(position / 2).unwrap_or(0));
        let mut entry = row(
            index,
            label.clone(),
            String::new(),
            line.mul_add(76.0, 66.0),
            66.0,
        );
        entry.bounds.left = col.mul_add(208.0, 30.0);
        entry.bounds.right = entry.bounds.left + 196.0;
        layout.rows.push(entry);
    }
    for (position, label) in LEVEL_IMPORT_ACTIONS.into_iter().enumerate() {
        let mut entry = row(
            total.saturating_add(position),
            label.to_string(),
            String::new(),
            218.0,
            18.0,
        );
        entry.bounds.left = row_y(position, 104.0, 30.0);
        entry.bounds.right = entry.bounds.left + 98.0;
        layout.rows.push(entry);
    }
    if total > 4 {
        layout.scroll = Some((offset, 4, total));
    }
}

fn local_games_layout(layout: &mut MenuLayout, ui: &UiState) {
    let games = &ui.local_games;
    if let Some(view) = &games.lobby {
        lan::lobby_layout(layout, ui, view);
        return;
    }
    let total = games.entries.len();
    let offset = visible_offset(
        games.scroll,
        games.selection,
        total,
        LOCAL_GAME_VISIBLE_ROWS,
    );
    for (position, (index, game)) in games
        .entries
        .iter()
        .enumerate()
        .skip(offset)
        .take(LOCAL_GAME_VISIBLE_ROWS)
        .enumerate()
    {
        let mut entry = row(
            index,
            String::new(),
            String::new(),
            row_y(position, 30.0, 68.0),
            28.0,
        );
        entry.enabled = game.joinable();
        layout.rows.push(entry);
    }
    layout.rows.push(row(
        total,
        "Search again".into(),
        String::new(),
        192.0,
        20.0,
    ));
    let mut host = row(
        total.saturating_add(1),
        "Host a lobby".into(),
        String::new(),
        214.0,
        20.0,
    );
    host.bounds.right = 298.0;
    layout.rows.push(host);
    let mut back = row(
        total.saturating_add(2),
        "Back".into(),
        String::new(),
        214.0,
        20.0,
    );
    back.bounds.left = 304.0;
    layout.rows.push(back);
    if total > LOCAL_GAME_VISIBLE_ROWS {
        layout.scroll = Some((offset, LOCAL_GAME_VISIBLE_ROWS, total));
    }
}

fn settings_scroll_offset(ui: &UiState, measured: &[(MenuRow, f32, f32)], total: usize) -> usize {
    let mut offset = ui.settings_scroll.min(total.saturating_sub(1));
    if ui.settings_idx >= total {
        return offset;
    }
    offset = offset.min(ui.settings_idx);
    let mut height: f32 = measured
        .iter()
        .take(ui.settings_idx.saturating_add(1))
        .skip(offset)
        .map(|(_, height, heading)| height + heading + 1.0)
        .sum();
    while height > 137.0 && offset < ui.settings_idx {
        let Some((_, row_height, heading)) = measured.get(offset) else {
            break;
        };
        height -= row_height + heading + 1.0;
        offset = offset.saturating_add(1);
    }
    offset
}

fn settings_layout(
    layout: &mut MenuLayout,
    ui: &UiState,
    settings: &Settings,
    display: &DisplayStatus,
) {
    let rows = settings_rows(
        ui.settings_page,
        settings,
        display,
        ui.advanced_expanded,
        ui.map_presentation,
    );
    let total = rows.len().saturating_sub(1);
    let mut measured = Vec::with_capacity(total);
    for (index, setting) in rows.iter().take(total).enumerate() {
        let player_heading = ui.settings_page == SettingsPage::Multiplayer
            && setting.kind == SettingsRowKind::Value(SettingsValue::PlayerColour);
        let warning =
            setting.kind == SettingsRowKind::Value(SettingsValue::RealCharacterSelfShadows);
        let row_adjustable = matches!(setting.kind, SettingsRowKind::Value(_));
        let enabled = match setting.kind {
            SettingsRowKind::Value(SettingsValue::VisualStyle) => {
                ui.map_presentation.visual_style.is_none()
            }
            SettingsRowKind::Value(SettingsValue::Filtering) => {
                ui.map_presentation.texture_filtering.is_none()
            }
            SettingsRowKind::Value(SettingsValue::Resolution) => {
                settings.window_mode() != WindowMode::Borderless
            }
            SettingsRowKind::Value(SettingsValue::RefreshRate) => {
                settings.window_mode() == WindowMode::Fullscreen
            }
            SettingsRowKind::Value(SettingsValue::Monitor | SettingsValue::OutputResolution) => {
                false
            }
            SettingsRowKind::Value(_)
            | SettingsRowKind::Advanced
            | SettingsRowKind::Binding(_)
            | SettingsRowKind::MultiplayerName
            | SettingsRowKind::KeepDownloadedMaps
            | SettingsRowKind::Open(_)
            | SettingsRowKind::RestoreDefaults
            | SettingsRowKind::Credits
            | SettingsRowKind::Back => true,
        };
        let adjustable = row_adjustable && enabled;
        let label_width = text_width(&setting.label, 1.0);
        let clean = clean_setting_value(&setting.value, row_adjustable);
        let value_width = text_width(&clean, 0.875);
        let label_end = LEFT + 8.0 + label_width.min(388.0);
        let one_line_value = (RIGHT - 8.0 - label_end - 8.0).max(0.0);
        let value_area = if row_adjustable { 248.0 } else { 388.0 };
        let value_lines = wrap_text(&clean, value_area, 0.75);
        let two_line = label_width > 236.0
            || (adjustable && value_width > 96.0)
            || (!adjustable && value_width > one_line_value)
            || value_lines.len() > 1;
        let height = if warning {
            26.0
        } else if two_line {
            f32::from(u16::try_from(value_lines.len().saturating_sub(1)).unwrap_or(0))
                .mul_add(10.0, 26.0)
        } else if ui.settings_page == SettingsPage::Root {
            18.0
        } else {
            16.0
        };
        let mut entry = row(
            index,
            setting.label.clone(),
            setting.value.clone(),
            0.0,
            height,
        );
        entry.adjustable = row_adjustable;
        entry.value_max = one_line_value;
        if let SettingsRowKind::Value(SettingsValue::Volume(control)) = setting.kind {
            entry.slider = Some((control, settings.audio_volume(control)));
        }
        entry.enabled = enabled;
        measured.push((entry, height, if player_heading { 12.0 } else { 0.0 }));
    }
    let offset = settings_scroll_offset(ui, &measured, total);
    let mut top = 70.0;
    let mut visible = 0usize;
    for (mut entry, height, heading) in measured.into_iter().skip(offset) {
        if top + height + heading > 206.0 && visible > 0 {
            break;
        }
        if heading > 0.0 {
            layout.headings.push(("Player".to_string(), top + 1.0));
        }
        top += heading;
        entry.bounds = rect(LEFT, top, RIGHT, top + height);
        top += height + 1.0;
        visible = visible.saturating_add(1);
        layout.rows.push(entry);
    }
    layout
        .rows
        .push(row(total, "Back".to_string(), String::new(), 208.0, 16.0));
    if total > visible || offset > 0 {
        layout.scroll = Some((offset, visible.max(1), total));
    }
}

fn clean_setting_value(value: &str, adjustable: bool) -> String {
    if adjustable {
        value
            .strip_prefix("< ")
            .and_then(|selected| selected.split_once(" >"))
            .map_or_else(
                || value.to_string(),
                |(inner, marker)| format!("{inner}{marker}"),
            )
    } else {
        value.to_string()
    }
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

fn panel(vertices: &mut Vec<Vertex>, title: &str, subtitle: &str, transparent: bool) {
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

fn small_line(vertices: &mut Vec<Vertex>, text: &str, y: f32, color: [f32; 3]) {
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

fn draw_rows(vertices: &mut Vec<Vertex>, layout: &MenuLayout, state: AppState, ui: &UiState) {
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

fn checkpoint_geometry(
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

fn draw_page_help(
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
        && super::any_graphics_override(settings)
    {
        small_line(vertices, "* Startup override", 238.0, MUTED);
    }
}

fn multiplayer_name_geometry(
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

fn draw_empty_state(vertices: &mut Vec<Vertex>, state: AppState, ui: &UiState) {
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
fn draw_status(vertices: &mut Vec<Vertex>, message: &str, is_error: bool) {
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

fn draw_modals(vertices: &mut Vec<Vertex>, ui: &UiState) {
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

pub(super) fn loading(ui: &UiState, _version: &str) -> Vec<Vertex> {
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
    let right = (f32::from(ui.loading_step.min(super::LOADING_STEPS))
        / f32::from(super::LOADING_STEPS))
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
    if ui.loading_step < super::LOADING_STEPS {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapturedVolumeMotion {
    Unhandled,
    Held,
    Recovered { changed: bool },
}

impl UiState {
    /// An unpressed SDL motion ends a lost-release gesture before its
    /// coordinates can move the slider. The ordinary button-up path samples
    /// its release position separately.
    pub(crate) fn handle_captured_volume_motion(
        &mut self,
        settings: &mut Settings,
        event: &Event,
        track_x: impl FnOnce([f32; 2]) -> Option<f32>,
    ) -> CapturedVolumeMotion {
        if !self.volume_drag_active() {
            return CapturedVolumeMotion::Unhandled;
        }
        let Event::MouseMotion {
            x,
            y,
            xrel,
            yrel,
            mousestate,
            timestamp: _,
            window_id: _,
            which: _,
        } = event
        else {
            return CapturedVolumeMotion::Unhandled;
        };
        if let Some(changed) = self.recover_volume_drag(settings, mousestate.left()) {
            return CapturedVolumeMotion::Recovered { changed };
        }
        if (xrel.abs() > 0.0 || yrel.abs() > 0.0)
            && let Some(sample) = track_x([*x, *y])
        {
            self.update_volume_drag(settings, sample);
        }
        CapturedVolumeMotion::Held
    }

    /// Vertical grid movement never skips a pinned action on an odd last row.
    pub(crate) fn move_level_row(&mut self, up: bool) {
        let total = self.level_entries.len();
        let selected = self.level_select_idx;
        let search = total.saturating_add(SEARCH_LOCAL_ACTION);
        self.level_select_idx = if total == 0 {
            if up {
                selected.checked_sub(1).unwrap_or(search)
            } else if selected < search {
                selected.saturating_add(1)
            } else {
                0
            }
        } else if selected >= total {
            if up { total.saturating_sub(1) } else { 0 }
        } else if up {
            if selected >= 2 {
                selected.saturating_sub(2)
            } else {
                search
            }
        } else {
            selected.saturating_add(2).min(total)
        };
        self.keep_selection_visible(AppState::LevelSelect);
    }

    pub(crate) fn place_details(&self) -> String {
        let name = self
            .level_entries
            .get(self.level_select_idx)
            .map_or("", String::as_str);
        if self.level_description.lines().next() == Some(name) {
            self.level_description.clone()
        } else {
            format!("{name}\n\n{}", self.level_description)
        }
    }
    pub const fn select_menu_index(&mut self, state: AppState, index: usize) {
        if self.multiplayer_name_draft.is_some() {
            return;
        }
        if let Some(join) = &mut self.local_games.join {
            join.download_selected = join.can_download() && index == 0;
            return;
        }
        if self.resume_offer.is_some() {
            self.resume_index = if index > 2 { 2 } else { index };
            return;
        }
        match state {
            AppState::MainMenu => self.main_menu_idx = index,
            AppState::LevelSelect => self.level_select_idx = index,
            AppState::LocalGames => self.local_games.selection = index,
            AppState::Paused => self.pause_menu_idx = index,
            AppState::Settings | AppState::PauseSettings => {
                if self.restore_confirmation.is_some() {
                    self.restore_confirmation = Some(index == 1);
                } else {
                    self.settings_idx = index;
                }
            }
            AppState::Playing => {}
        }
    }

    pub fn keep_selection_visible(&mut self, state: AppState) {
        if state == AppState::LevelSelect {
            self.level_scroll = visible_offset(
                self.level_scroll,
                self.level_select_idx,
                self.level_entries.len(),
                4,
            );
        } else if state == AppState::LocalGames {
            let games = &mut self.local_games;
            games.scroll = visible_offset(
                games.scroll,
                games.selection,
                games.rows(),
                LOCAL_GAME_VISIBLE_ROWS,
            );
        }
    }

    pub fn scroll_details(&mut self, direction: i32) {
        if self.status_is_modal() {
            let maximum = wrap(self.status_message.as_deref().unwrap_or(""), 56)
                .len()
                .div_ceil(12)
                .saturating_sub(1);
            self.status_page = if direction < 0_i32 {
                self.status_page.saturating_sub(1)
            } else {
                self.status_page.saturating_add(1).min(maximum)
            };
        } else {
            let maximum = super::description_pages(&self.place_details()).saturating_sub(1);
            self.description_page = if direction < 0_i32 {
                self.description_page.saturating_sub(1)
            } else {
                self.description_page.saturating_add(1).min(maximum)
            };
        }
    }

    pub fn scroll_menu(&mut self, state: AppState, direction: i32, layout: &MenuLayout) {
        if self.status_is_modal() {
            self.scroll_details(direction);
            return;
        }
        self.keep_selection_visible(state);
        let (scroll, selection, total, visible) = if state == AppState::LevelSelect {
            (
                &mut self.level_scroll,
                &mut self.level_select_idx,
                self.level_entries.len(),
                4,
            )
        } else if state == AppState::LocalGames {
            let games = &mut self.local_games;
            let total = games.rows();
            (
                &mut games.scroll,
                &mut games.selection,
                total,
                LOCAL_GAME_VISIBLE_ROWS,
            )
        } else if matches!(state, AppState::Settings | AppState::PauseSettings) {
            let Some((offset, visible, total)) = layout.scroll else {
                return;
            };
            if self.restore_confirmation.is_some() {
                return;
            }
            self.settings_scroll = if direction < 0_i32 {
                offset.saturating_sub(1)
            } else if offset.saturating_add(visible) < total {
                offset.saturating_add(1)
            } else {
                offset
            };
            if self.settings_idx < total {
                self.settings_idx = self.settings_idx.clamp(
                    self.settings_scroll,
                    self.settings_scroll
                        .saturating_add(visible.saturating_sub(1))
                        .min(total.saturating_sub(1)),
                );
            }
            self.pointer.invalidate();
            return;
        } else {
            return;
        };
        *scroll = if direction < 0_i32 {
            scroll.saturating_sub(1)
        } else {
            scroll.saturating_add(1).min(total.saturating_sub(visible))
        };
        if *selection < total {
            *selection = (*selection).clamp(
                *scroll,
                scroll
                    .saturating_add(visible.saturating_sub(1))
                    .min(total.saturating_sub(1)),
            );
        }
        self.pointer.invalidate();
    }

    /// Selection changes do not invalidate hover. Structural changes do,
    /// including the exact logical/drawable size pair after a monitor move.
    pub fn sync_pointer_context(
        &mut self,
        state: AppState,
        window: (u32, u32),
        drawable: (u32, u32),
        interactive: bool,
    ) {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            super::app_state_tag(state),
            self.settings_page,
            self.advanced_expanded,
            (
                self.rebinding_action,
                self.restore_confirmation.is_some(),
                self.multiplayer_name_draft.is_some(),
            ),
            (
                self.level_entries.len(),
                self.local_games.entries.len(),
                self.local_games
                    .join
                    .as_ref()
                    .map(super::JoinDialog::can_download),
            ),
            (self.level_scroll, self.local_games.scroll),
            self.settings_scroll,
            (self.loading_map, self.details_open),
            (self.credits, self.status_is_error),
            window,
            drawable,
            interactive,
        )
            .hash(&mut hasher);
        if state == AppState::LocalGames {
            for game in &self.local_games.entries {
                game.endpoint.hash(&mut hasher);
                game.joinable().hash(&mut hasher);
            }
        }
        self.pointer.sync_context(hasher.finish());
    }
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
fn draw_description(vertices: &mut Vec<Vertex>, ui: &UiState) {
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

fn draw_error(vertices: &mut Vec<Vertex>, ui: &UiState) {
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
fn main_geometry(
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
