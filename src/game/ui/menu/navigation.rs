//! Selection, scrolling and captured pointer gestures.

use super::{
    AppState, LOCAL_GAME_VISIBLE_ROWS, MenuLayout, SEARCH_LOCAL_ACTION, Settings, UiState,
    visible_offset, wrap,
};
use sdl3::event::Event;
use std::hash::{Hash, Hasher};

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
            let maximum = super::super::description_pages(&self.place_details()).saturating_sub(1);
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
            super::super::app_state_tag(state),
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
                    .map(super::super::JoinDialog::can_download),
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
