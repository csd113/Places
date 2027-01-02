//! Reference-space page geometry and pointer hit testing.

use super::{
    AppState, AudioVolume, DETAILS_BUTTON, DisplayStatus, LEFT, LEVEL_IMPORT_ACTIONS,
    LOCAL_GAME_VISIBLE_ROWS, MenuHit, MenuIntent, PAUSE_ACTION_COUNT, PlayerName, RIGHT,
    SEARCH_LOCAL_ACTION, Settings, SettingsPage, SettingsRowKind, SettingsValue, UiState,
    VOLUME_LEFT, VOLUME_RIGHT, WindowMode, lan, row_y, settings_rows, text_width, wrap_text,
};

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

pub(super) const fn rect(left: f32, top: f32, right: f32, bottom: f32) -> MenuRect {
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

pub(super) fn row(index: usize, label: String, value: String, top: f32, height: f32) -> MenuRow {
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

pub(super) fn clean_setting_value(value: &str, adjustable: bool) -> String {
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
