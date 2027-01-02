//! Native menu actions, pointer handling and resident menu images.

use super::{
    AppState, Command, DrawableSize, Event, FrameLoop, Game, Instant, LoadIntent, MenuNavEvent,
    MouseButton, MouseWheelDirection, Ordering, Settings, SettingsAction, SettingsPage,
    StartupPhase, Stdio, UiState, Vec3, Window, activate_settings_item, activate_settings_row,
    console, editor_owned_player, flashlight, game, level, loader, logging, quality, render, ui,
};

/// Items in the fixed main menu: Explore, Settings, Build/Edit Levels, Exit.
const MAIN_MENU_ITEM_COUNT: usize = 4;

/// Previous index in a `len`-item cyclic list, wrapping to the last item.
const fn menu_prev(index: usize, len: usize) -> usize {
    match index.checked_sub(1) {
        Some(previous) => previous,
        None => len.saturating_sub(1),
    }
}

/// Next index in a `len`-item cyclic list, wrapping to the first item.
const fn menu_next(index: usize, len: usize) -> usize {
    let next = index.saturating_add(1);
    if next < len { next } else { 0 }
}

/// Display names of the installed levels, in discovery order.
fn level_entry_names(level_manager: &loader::LevelManager) -> Vec<String> {
    level_manager.menu_names()
}

fn settings_save_problem(error: &std::io::Error) -> String {
    let path =
        Settings::default_path().map_or_else(|problem| problem, |path| path.display().to_string());
    format!(
        "Your preferences could not be saved.\nCheck that the settings file and its folder are writable, then try again.\n\nSettings file:\n{path}\n\nTechnical details:\n{error}"
    )
}

/// UI state seeded with the installed level names.
pub(super) fn new_ui_state(level_manager: &loader::LevelManager) -> UiState {
    UiState {
        level_entries: level_entry_names(level_manager),
        import_directory: crate::engine::paths::user()
            .map_or_else(|error| error, |paths| paths.imports().display().to_string()),
        ..UiState::new()
    }
}

/// Opens one screen on the first frame for a capture, from `PLACES_SCREEN`.
///
/// Developer diagnostic like `PLACES_PAUSE`: `settings`, `graphics`, `display`
/// or `advanced` (the Graphics page with the Advanced group expanded) opens
/// that screen so the one-shot capture can show it without a keyboard. Inert
/// unless the variable names a screen; it changes nothing about how a screen
/// draws.
pub(super) fn apply_screen_request(game: &mut Game, ui_state: &mut UiState) {
    let Ok(request) = std::env::var("PLACES_SCREEN") else {
        return;
    };
    match request.trim().to_ascii_lowercase().as_str() {
        "explore" => game.set_app_state(AppState::LevelSelect),
        "settings" => {
            ui_state.settings_page = SettingsPage::Root;
            game.set_app_state(AppState::Settings);
        }
        "graphics" | "advanced" => {
            ui_state.settings_page = SettingsPage::Graphics;
            ui_state.advanced_expanded = request.trim().eq_ignore_ascii_case("advanced");
            game.set_app_state(AppState::Settings);
        }
        "display" => {
            ui_state.settings_page = SettingsPage::Display;
            game.set_app_state(AppState::Settings);
        }
        _ => {}
    }
}

impl FrameLoop<'_> {
    pub(super) fn mark_main_menu_ready(&mut self) {
        self.startup = StartupPhase::Ready;
        self.trace.record("menu_ready", 0, "controls available");
        if let Some(actions) = &self.actions
            && let Err(error) = actions.notify("checkpoint:main_menu")
        {
            self.fatal_error = Some(error);
            self.game.stop();
        }
    }

    pub(super) fn stop_menu_background(&mut self) {
        if let Some(mut background) = self.menu_background.take() {
            background.stop(self.renderer);
        }
    }

    pub(super) fn update_menu_background(&mut self) {
        let front_end = self.current_level.is_none()
            && self.load_intent.is_none()
            && self.startup == StartupPhase::Ready
            && matches!(
                self.game.app_state(),
                AppState::MainMenu
                    | AppState::LevelSelect
                    | AppState::LocalGames
                    | AppState::Settings
            );
        if front_end {
            let animated = self.settings.quality_level() != quality::QualityLevel::Low;
            self.menu_background.get_or_insert_default().update(
                self.renderer,
                animated,
                Instant::now(),
            );
        } else {
            self.stop_menu_background();
        }
    }

    pub(super) fn sync_menu_pointer(&mut self) {
        self.ui_state.loading_map = self.startup == StartupPhase::Ready
            && matches!(self.load_intent, Some(LoadIntent::Play));
        self.ui_state.keep_selection_visible(self.game.app_state());
        self.ui_state.sync_pointer_context(
            self.game.app_state(),
            self.window.size(),
            self.window.size_in_pixels(),
            self.window_focused && self.startup == StartupPhase::Ready,
        );
    }

    /// All menu clicks use the rendered layout and the renderer's actual
    /// viewport conversion. No desktop coordinates or hard-coded DPI factor.
    fn menu_pointer_target(&self, x: f32, y: f32) -> Option<(ui::MenuLayout, [f32; 2])> {
        if !self.window_focused
            || self.renderer.transition_frozen()
            || self.startup != StartupPhase::Ready
            || self.game.app_state() == AppState::Playing
        {
            return None;
        }
        let (width, height) = self.window.size_in_pixels();
        let point = DrawableSize::new(width, height).window_to_ui(self.window.size(), [x, y])?;
        Some((
            ui::menu_layout(
                self.game.app_state(),
                self.ui_state,
                self.settings,
                self.display_status,
            ),
            point,
        ))
    }

    fn menu_hit(&self, x: f32, y: f32) -> Option<ui::MenuHit> {
        let (layout, point) = self.menu_pointer_target(x, y)?;
        layout.hit_test(point)
    }

    pub(super) const fn is_mouse_motion(event: &Event) -> bool {
        matches!(
            event,
            Event::MouseMotion {
                timestamp: _,
                window_id: _,
                which: _,
                mousestate: _,
                x: _,
                y: _,
                xrel: _,
                yrel: _
            }
        )
    }

    pub(super) fn handle_menu_pointer(&mut self, event: &Event) -> bool {
        if self.game.app_state() == AppState::Playing && Self::is_mouse_motion(event) {
            return false;
        }
        self.sync_menu_pointer();
        if let Event::MouseButtonDown {
            mouse_btn: MouseButton::Left,
            x,
            y,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
        }
        | Event::MouseButtonUp {
            mouse_btn: MouseButton::Left,
            x,
            y,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
        } = event
        {
            let hit = self.menu_hit(*x, *y);
            let down = matches!(
                event,
                Event::MouseButtonDown {
                    timestamp: _,
                    window_id: _,
                    which: _,
                    mouse_btn: _,
                    clicks: _,
                    x: _,
                    y: _
                }
            );
            if !down && self.ui_state.volume_drag_active() {
                self.update_volume_drag(*x, *y);
                self.finish_volume_drag();
            }
            if let Some(clicked) = self.ui_state.pointer.button(down, hit) {
                self.activate_menu_hit(clicked, *x, *y);
                self.sync_menu_pointer();
                self.sync_mouse_capture();
            }
            return true;
        }
        if self.game.app_state() == AppState::Playing {
            return false;
        }
        if self.handle_menu_motion(event) {
            return true;
        }
        if let Event::MouseWheel {
            y,
            direction,
            mouse_x,
            mouse_y,
            timestamp: _,
            window_id: _,
            which: _,
            x: _,
            integer_x: _,
            integer_y: _,
        } = event
        {
            if !self.ui_state.loading_map
                && !self.ui_state.volume_drag_active()
                && self.ui_state.rebinding_action.is_none()
                && y.is_finite()
                && *y != 0.0
                && let Some((layout, point)) = self.menu_pointer_target(*mouse_x, *mouse_y)
            {
                let hit = layout.hit_test(point);
                let flipped = *direction == MouseWheelDirection::Flipped;
                let step = if (*y > 0.0) == flipped { 1_i32 } else { -1_i32 };
                let state = self.game.app_state();
                if hit.is_some_and(|target| {
                    self.ui_state.details_open.is_some()
                        || matches!(target.intent, ui::MenuIntent::Page(_))
                }) {
                    self.ui_state.scroll_details(step);
                } else if hit.is_some()
                    || (matches!(
                        state,
                        AppState::Settings | AppState::PauseSettings | AppState::LocalGames
                    ) && layout.contains_scroll_area(point))
                {
                    self.ui_state.scroll_menu(state, step, &layout);
                }
            }
            return true;
        }
        false
    }

    fn handle_menu_motion(&mut self, event: &Event) -> bool {
        if self.window_focused && self.ui_state.volume_drag_active() {
            let window: &Window = self.window;
            match self
                .ui_state
                .handle_captured_volume_motion(self.settings, event, |point| {
                    Self::volume_track_x(window, point)
                }) {
                ui::CapturedVolumeMotion::Unhandled => {}
                ui::CapturedVolumeMotion::Held => return true,
                ui::CapturedVolumeMotion::Recovered { changed } => {
                    self.complete_volume_drag(changed);
                    return true;
                }
            }
        }
        if let Event::MouseMotion {
            x,
            y,
            xrel,
            yrel,
            timestamp: _,
            window_id: _,
            which: _,
            mousestate: _,
        } = event
        {
            // SDL emits stationary/synthetic events when capture changes. They
            // must not replace keyboard selection or hover on menu opening.
            if self.window_focused && (xrel.abs() > 0.0 || yrel.abs() > 0.0) {
                let hit = self.menu_hit(*x, *y);
                if self.ui_state.pointer.motion([*x, *y], hit)
                    && let Some(hovered) = hit
                    && matches!(
                        hovered.intent,
                        ui::MenuIntent::Activate | ui::MenuIntent::Adjust(_)
                    )
                {
                    self.ui_state
                        .select_menu_index(self.game.app_state(), hovered.index);
                }
            }
            return true;
        }
        false
    }

    fn volume_track_x(window: &Window, point: [f32; 2]) -> Option<f32> {
        let (width, height) = window.size_in_pixels();
        DrawableSize::new(width, height)
            .window_to_ui_unclipped(window.size(), point)
            .map(|[track_x, _]| track_x)
    }

    fn update_volume_drag(&mut self, x: f32, y: f32) {
        if let Some(track_x) = Self::volume_track_x(self.window, [x, y]) {
            self.ui_state.update_volume_drag(self.settings, track_x);
        }
    }

    pub(super) fn finish_volume_drag(&mut self) {
        if self.ui_state.volume_drag_active() {
            let changed = self.ui_state.finish_volume_drag(self.settings);
            self.complete_volume_drag(changed);
        }
    }

    pub(super) fn complete_volume_drag(&mut self, changed: bool) {
        self.sdl.mouse().capture(false);
        if changed {
            self.save_settings();
        }
    }

    fn activate_menu_hit(&mut self, clicked: ui::MenuHit, x: f32, y: f32) {
        match clicked.intent {
            ui::MenuIntent::RetryLoad => self.retry_after_unload(),
            ui::MenuIntent::Dismiss => {
                self.retry_source = None;
                self.ui_state.clear_status();
                self.ui_state.credits = None;
            }
            ui::MenuIntent::Details => {
                self.ui_state.details_open = self.ui_state.details_open.is_none().then_some(());
                self.ui_state.description_page = 0;
                self.ui_state.pointer.invalidate();
            }
            ui::MenuIntent::Page(direction) => self.ui_state.scroll_details(direction),
            ui::MenuIntent::Volume(control) => {
                self.ui_state.start_volume_drag(control, self.settings);
                self.ui_state
                    .select_menu_index(self.game.app_state(), clicked.index);
                self.sdl.mouse().capture(true);
                self.update_volume_drag(x, y);
            }
            ui::MenuIntent::CancelRebind => self.ui_state.cancel_rebinding(),
            ui::MenuIntent::CancelLoad => self.cancel_loading(),
            ui::MenuIntent::Scroll(direction) => {
                if let Some((layout, _)) = self.menu_pointer_target(x, y) {
                    self.ui_state
                        .scroll_menu(self.game.app_state(), direction, &layout);
                }
            }
            ui::MenuIntent::Activate | ui::MenuIntent::Adjust(_) => {
                if self.ui_state.multiplayer_name_draft.is_some() {
                    self.finish_multiplayer_name_edit(clicked.index == 0);
                    return;
                }
                self.ui_state
                    .select_menu_index(self.game.app_state(), clicked.index);
                if let ui::MenuIntent::Adjust(direction) = clicked.intent {
                    self.adjust_settings(direction);
                } else {
                    self.activate();
                }
            }
        }
    }

    const fn handle_credits_nav(&mut self, nav: MenuNavEvent) -> bool {
        if self.ui_state.credits.is_none() {
            return false;
        }
        if matches!(nav, MenuNavEvent::Activate | MenuNavEvent::Back) {
            self.ui_state.credits = None;
            self.ui_state.pointer.invalidate();
        }
        true
    }

    /// Dispatches one menu navigation event for the current screen.
    pub(super) fn handle_menu_nav(&mut self, nav: MenuNavEvent) {
        self.checkpoints.waiting = None;
        if let Some(confirm) = self.ui_state.restore_confirmation {
            match nav {
                MenuNavEvent::Activate => self.activate_settings(),
                MenuNavEvent::Back => self.ui_state.cancel_restore_defaults(),
                MenuNavEvent::Up | MenuNavEvent::Down => {
                    self.ui_state.restore_confirmation = Some(!confirm);
                }
                MenuNavEvent::Left | MenuNavEvent::Right => {}
            }
            return;
        }
        if self.ui_state.resume_offer.is_some() {
            match nav {
                MenuNavEvent::Activate => self.activate_checkpoint_offer(),
                MenuNavEvent::Back => {
                    self.ui_state.resume_offer = None;
                    self.checkpoints.offered = None;
                }
                MenuNavEvent::Up | MenuNavEvent::Left => {
                    self.ui_state.resume_index = menu_prev(self.ui_state.resume_index, 3);
                }
                MenuNavEvent::Down | MenuNavEvent::Right => {
                    self.ui_state.resume_index = menu_next(self.ui_state.resume_index, 3);
                }
            }
            return;
        }
        if self.ui_state.status_is_modal() {
            if self.ui_state.load_retry.is_some() && matches!(nav, MenuNavEvent::Activate) {
                self.retry_after_unload();
                return;
            }
            if matches!(nav, MenuNavEvent::Activate | MenuNavEvent::Back) {
                self.retry_source = None;
            }
            match nav {
                MenuNavEvent::Activate | MenuNavEvent::Back => self.ui_state.clear_status(),
                MenuNavEvent::Up | MenuNavEvent::Left => {
                    self.ui_state.status_page = self.ui_state.status_page.saturating_sub(1);
                }
                MenuNavEvent::Down | MenuNavEvent::Right => {
                    self.ui_state.scroll_details(1);
                }
            }
            return;
        }
        if self.handle_credits_nav(nav) {
            return;
        }
        if self.ui_state.details_open.is_some() {
            match nav {
                MenuNavEvent::Activate | MenuNavEvent::Back => self.ui_state.details_open = None,
                MenuNavEvent::Up | MenuNavEvent::Left => self.ui_state.scroll_details(-1),
                MenuNavEvent::Down | MenuNavEvent::Right => self.ui_state.scroll_details(1),
            }
            self.ui_state.pointer.invalidate();
            return;
        }
        if self.join_menu_nav(nav) {
            return;
        }
        match nav {
            MenuNavEvent::Up | MenuNavEvent::Down => {
                let up = matches!(nav, MenuNavEvent::Up);
                if self.game.app_state() == AppState::LevelSelect {
                    self.ui_state.move_level_row(up);
                } else {
                    self.cycle_selection(up);
                }
            }
            MenuNavEvent::Left | MenuNavEvent::Right => {
                let left = matches!(nav, MenuNavEvent::Left);
                if matches!(
                    self.game.app_state(),
                    AppState::LevelSelect | AppState::LocalGames
                ) {
                    self.cycle_selection(left);
                } else {
                    self.adjust_settings(if left { -1 } else { 1 });
                }
            }
            MenuNavEvent::Activate => self.activate(),
            MenuNavEvent::Back => {
                if self.game.app_state() == AppState::LocalGames {
                    self.leave_lobby();
                    return;
                }
                let in_settings = matches!(
                    self.game.app_state(),
                    AppState::Settings | AppState::PauseSettings
                );
                if in_settings && !self.settings_back() {
                    // A sub-page stepped back to the Settings root.
                } else {
                    self.game.handle_escape();
                    self.reconcile_local_regroup();
                }
            }
        }
    }

    /// Moves the current menu's selection, wrapping at both ends.
    fn cycle_selection(&mut self, up: bool) {
        let level_count = self
            .ui_state
            .level_entries
            .len()
            .saturating_add(ui::EXPLORE_ACTION_COUNT);
        match (self.game.app_state(), up) {
            (AppState::MainMenu, true) => {
                self.ui_state.main_menu_idx =
                    menu_prev(self.ui_state.main_menu_idx, MAIN_MENU_ITEM_COUNT);
            }
            (AppState::MainMenu, false) => {
                self.ui_state.main_menu_idx =
                    menu_next(self.ui_state.main_menu_idx, MAIN_MENU_ITEM_COUNT);
            }
            (AppState::LevelSelect, true) => {
                self.ui_state.level_select_idx =
                    menu_prev(self.ui_state.level_select_idx, level_count);
            }
            (AppState::LevelSelect, false) => {
                self.ui_state.level_select_idx =
                    menu_next(self.ui_state.level_select_idx, level_count);
            }
            (AppState::LocalGames, _) => {
                let games = &mut self.ui_state.local_games;
                let count = games.item_count();
                games.selection = if up {
                    menu_prev(games.selection, count)
                } else {
                    menu_next(games.selection, count)
                };
            }
            (AppState::Paused, true) => {
                self.ui_state.pause_menu_idx = menu_prev(
                    self.ui_state.pause_menu_idx,
                    self.ui_state.pause_action_count(),
                );
            }
            (AppState::Paused, false) => {
                self.ui_state.pause_menu_idx = menu_next(
                    self.ui_state.pause_menu_idx,
                    self.ui_state.pause_action_count(),
                );
            }
            (AppState::Settings | AppState::PauseSettings, true) => {
                let count = self
                    .ui_state
                    .settings_page
                    .item_count(self.ui_state.advanced_expanded);
                self.ui_state.settings_idx = menu_prev(self.ui_state.settings_idx, count);
            }
            (AppState::Settings | AppState::PauseSettings, false) => {
                let count = self
                    .ui_state
                    .settings_page
                    .item_count(self.ui_state.advanced_expanded);
                self.ui_state.settings_idx = menu_next(self.ui_state.settings_idx, count);
            }
            (AppState::Playing, _) => {}
        }
    }

    /// Left/right adjusts values only. Actions require explicit activation.
    fn adjust_settings(&mut self, direction: i32) {
        if matches!(
            self.game.app_state(),
            AppState::Settings | AppState::PauseSettings
        ) {
            let page = self.ui_state.settings_page;
            let index = self.ui_state.settings_idx;
            if activate_settings_item(
                page,
                index,
                self.ui_state,
                self.settings,
                self.display_status,
                direction,
            ) == SettingsAction::Save
            {
                self.save_settings();
            }
        }
    }

    /// Validate the proposed AA, not the renderer's last accepted mode.
    /// Both immediate saves and the frame-driven graphics path use this gate.
    pub(super) fn admit_settings_anti_aliasing(&mut self) -> bool {
        let (width, height) = self.window.size_in_pixels();
        match self.renderer.try_set_anti_aliasing(
            self.settings.anti_aliasing,
            DrawableSize::new(width, height),
        ) {
            Ok(()) => true,
            Err(error) => {
                self.settings.anti_aliasing = self.renderer.anti_aliasing();
                self.ui_state.set_status(error, true);
                false
            }
        }
    }

    /// Persists settings after a change, surfacing a failure to the player.
    pub(super) fn save_settings(&mut self) {
        if self.settings.window_apply_pending()
            || self.display_confirmation.is_some()
            || !self.admit_settings_anti_aliasing()
        {
            return;
        }
        let (width, height) = self.window.size_in_pixels();
        if let Err(error) = self
            .renderer
            .check_drawable_admission(DrawableSize::new(width, height))
        {
            self.ui_state.set_status(error, true);
            return;
        }
        self.update_local_game_description();
        if let Err(error) = self.settings.save() {
            self.ui_state
                .set_status(settings_save_problem(&error), true);
        }
    }

    /// Backs out of Settings one level.
    ///
    /// A sub-page (Graphics/Display/Controls) returns to the Settings root and
    /// returns `false`; the root returns `true`, which means "leave the
    /// screen". This is what makes Escape walk the section tree before it
    /// resumes the game.
    fn settings_back(&mut self) -> bool {
        if self.ui_state.settings_page == SettingsPage::Root {
            true
        } else {
            self.ui_state.settings_page = SettingsPage::Root;
            self.ui_state.settings_idx = 0;
            self.ui_state.clear_status();
            false
        }
    }

    /// Activates the selected item on the current menu.
    pub(super) fn activate(&mut self) {
        if self.ui_state.local_games.join.is_some() {
            self.activate_join_dialog();
            return;
        }
        if self.ui_state.resume_offer.is_some() {
            self.activate_checkpoint_offer();
            return;
        }
        match self.game.app_state() {
            AppState::MainMenu => self.activate_main_menu(),
            AppState::LevelSelect => self.activate_level_select(),
            AppState::LocalGames => self.activate_local_game(),
            AppState::Paused => self.activate_pause_menu(),
            AppState::Settings | AppState::PauseSettings => self.activate_settings(),
            AppState::Playing => {}
        }
    }

    /// Activates one Settings row: opens a section, leaves the screen or
    /// adjusts/rebinds the selected option.
    fn activate_settings(&mut self) {
        if self.ui_state.restore_confirmation.is_some() {
            if self.ui_state.resolve_restore_defaults(self.settings) {
                self.save_settings();
            }
            return;
        }
        let page = self.ui_state.settings_page;
        let index = self.ui_state.settings_idx;
        let action = activate_settings_row(
            page,
            index,
            self.ui_state,
            self.settings,
            self.display_status,
        );
        match action {
            SettingsAction::Save => self.save_settings(),
            SettingsAction::EditMultiplayerName => self.edit_multiplayer_name(),
            SettingsAction::Open(next) => {
                self.ui_state.settings_page = next;
                self.ui_state.settings_idx = 0;
                // The Advanced group starts collapsed on every newly opened
                // settings screen; the expansion state is session UI only.
                self.ui_state.advanced_expanded = false;
                self.ui_state.clear_status();
            }
            SettingsAction::Back => {
                if self.settings_back() {
                    let target = if self.game.app_state() == AppState::PauseSettings {
                        AppState::Paused
                    } else {
                        AppState::MainMenu
                    };
                    self.goto(target);
                }
            }
            SettingsAction::None => {}
        }
    }

    /// Switches screens, dropping any status line that belonged to the old one.
    ///
    /// Without this, "FOV updated" from Settings would appear on the level list
    /// and "Load failed: ..." would appear in Settings, because one `UiState`
    /// field backs every screen's status line.
    pub(super) fn goto(&mut self, state: AppState) {
        self.checkpoints.waiting = None;
        self.close_console();
        self.close_local_chat();
        if self.load_intent.is_some() && state == AppState::Playing {
            return;
        }
        if self.load_intent.is_some() && state == AppState::MainMenu {
            self.cancel_loading();
        }
        if matches!(self.load_intent, Some(LoadIntent::Graphics)) {
            self.load_return_state = state;
        }
        if self.game.app_state() != state {
            self.ui_state.cancel_restore_defaults();
            self.ui_state.clear_status();
            self.ui_state.multiplayer_name_draft = None;
            if self.game.app_state() == AppState::LevelSelect {
                self.map_import.leave();
            }
            if self.game.app_state() == AppState::LocalGames {
                self.close_local_games();
            }
        }
        if state == AppState::MainMenu
            && matches!(
                self.game.app_state(),
                AppState::Playing | AppState::Paused | AppState::PauseSettings
            )
        {
            self.unload_world_for_menu();
            self.mark_main_menu_ready();
        }
        self.game.set_app_state(state);
        self.reconcile_local_regroup();
    }

    pub(super) fn unload_world_for_menu(&mut self) {
        self.checkpoints.waiting = None;
        self.prop_hunt_reset();
        // Hosts are closed by stop_local_host so its Hosting status owns the
        // graceful Leave frame. Calling the generic stop path first would
        // cancel the worker and turn the guest's confirmed exit into a lost
        // connection.
        if self.is_local_guest() {
            self.stop_local_session(true);
        }
        self.stop_local_host();
        self.effective_camera = None;
        self.elevator_cargo = crate::game::travel::cargo::Ledger::default();
        self.renderer.end_transition();
        self.elevator_arrival = None;
        self.linked_arrival = None;
        self.retry_source = None;
        self.startup = StartupPhase::Preparing;
        self.track_retired_world();
        self.loader.cancel();
        self.renderer.cancel_prepared_install();
        self.pending_commit = None;
        self.load_source = None;
        self.load_intent = None;
        self.load_phase = None;
        self.failed_graphics = None;
        self.presentation.pending_scene = None;
        self.presentation.pending_graphics = None;
        self.presentation.pending_input = None;
        self.ui_state.loading_map = false;
        self.ui_state.current_map = None;
        self.audio.clear_world();
        self.console_runtime = console::runtime::Runtime::default();
        self.unload_items();
        self.game
            .reset_level(Vec3::ZERO, 0.0, game::CollisionWorld::default());
        self.renderer.unload_level();
        *self.current_level = None;
        self.multiplayer.joined_archive = None;
        self.checkpoints.live_revision = None;
        self.displayed_lease = None;
        self.flashlight = flashlight::Power::Off;
        self.outcome = None;
        self.message = None;
        self.subtitles.clear();
        self.subtitles.guidance_requested = None;
        self.ready_frames = 0;
        self.ready_seconds = 0.0;
        self.input_handler.clear_gameplay_inputs();
        if let Err(error) = self.loader.release_retained() {
            logging::warn(error);
        }
        self.apply_map_presentation(level::PresentationLocks::default());
        self.trace_world("world_unloaded");
    }

    /// Main menu actions.
    fn activate_main_menu(&mut self) {
        match self.ui_state.main_menu_idx {
            0 => {
                // Discover newly installed external packages when Explore opens.
                self.goto(AppState::LevelSelect);
                self.refresh_explore();
            }
            1 => {
                self.ui_state.settings_page = SettingsPage::Root;
                self.ui_state.settings_idx = 0;
                // Every newly opened settings screen starts with the Advanced
                // group collapsed; the state is never persisted.
                self.ui_state.advanced_expanded = false;
                self.goto(AppState::Settings);
            }
            2 => self.open_level_editor(),
            3 => self.game.stop(),
            _ => {}
        }
    }

    fn open_level_editor(&mut self) {
        if !self.game.is_running() {
            return;
        }
        // Play Export runs under the original editor's lifetime and isolated
        // user paths. Closing the player returns to that open document.
        if editor_owned_player() {
            self.game.stop();
            return;
        }
        match Self::bundled_editor() {
            Ok(command) => {
                self.editor_launch = Some(command);
                self.game.stop();
            }
            Err(error) => {
                self.ui_state
                    .set_status(format!("Could not open the level editor: {error}"), true);
                self.ui_state.pointer.invalidate();
            }
        }
    }

    fn bundled_editor() -> Result<Command, String> {
        let game = std::env::current_exe()
            .map_err(|error| format!("Cannot locate the Places executable: {error}"))?;
        let editor = game.with_file_name(if cfg!(windows) {
            "places-editor.exe"
        } else {
            "places-editor"
        });
        if !editor.symlink_metadata().is_ok_and(|info| info.is_file()) {
            return Err("The editor is missing from this installation. Reinstall Places.".into());
        }
        let assets = crate::engine::paths::assets()?;
        let mut command = Command::new(editor);
        let _configured = command
            .arg("--notify-ready")
            .arg("--game")
            .arg(game)
            .arg("--asset-root")
            .arg(assets)
            .stdin(Stdio::null())
            .stdout(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // CREATE_NO_WINDOW keeps the console tool's terminal off the desktop.
            let _flags = command.creation_flags(0x0800_0000);
        }
        Ok(command)
    }

    /// Refreshes the cached level names from the manager.
    pub(super) fn refresh_level_entries(&mut self) {
        self.ui_state.description_index = None;
        self.ui_state.level_entries = level_entry_names(self.level_manager);
        self.ui_state.level_select_idx = self.ui_state.level_select_idx.min(
            self.ui_state
                .level_entries
                .len()
                .saturating_add(ui::EXPLORE_ACTION_COUNT.saturating_sub(1)),
        );
        self.ui_state.keep_selection_visible(AppState::LevelSelect);
    }

    /// Level list: load the selected level, import packs, or go back.
    fn activate_level_select(&mut self) {
        let num_levels = self.level_manager.menu_entries().len();
        let selected = self.ui_state.level_select_idx;
        match selected.cmp(&num_levels) {
            // One of the installed levels: load it.
            Ordering::Less => {
                if let Some(entry) = self.level_manager.get_menu_entry(selected).cloned()
                    && !self.map_import.defer_selection(&entry)
                {
                    self.offer_checkpoint(entry);
                }
            }
            Ordering::Equal => self.choose_import_file(),
            Ordering::Greater if selected == num_levels.saturating_add(1) => self.import_levels(),
            Ordering::Greater if selected == num_levels.saturating_add(2) => {
                if let Err(error) = open_import_folder() {
                    self.ui_state.set_status(error, true);
                }
            }
            Ordering::Greater if selected == num_levels.saturating_add(ui::SEARCH_LOCAL_ACTION) => {
                self.search_local_games();
            }
            Ordering::Greater => self.goto(AppState::MainMenu),
        }
    }

    /// Pause menu actions for the current visit.
    fn activate_pause_menu(&mut self) {
        match self.ui_state.pause_menu_idx {
            0 => {
                self.input_handler.clear_gameplay_inputs();
                self.goto(AppState::Playing);
            }
            1 => {
                self.ui_state.settings_page = SettingsPage::Root;
                self.ui_state.settings_idx = 0;
                // Every newly opened settings screen starts with the Advanced
                // group collapsed; the state is never persisted.
                self.ui_state.advanced_expanded = false;
                self.goto(AppState::PauseSettings);
            }
            2 => self.goto(AppState::MainMenu),
            3 => self.toggle_local_host(),
            4 if self.ui_state.local_host_status.can_regroup() => self.request_local_regroup(),
            _ => {}
        }
    }

    pub(super) fn sync_menu_images(&mut self) {
        if self.game.app_state() == AppState::LocalGames
            && self.ui_state.local_games.join.is_none()
            && !self.ui_state.loading_map
            && !self.ui_state.status_is_modal()
            && let Some(view) = &self.ui_state.local_games.lobby
        {
            let layout = ui::menu_layout(
                AppState::LocalGames,
                self.ui_state,
                self.settings,
                self.display_status,
            );
            let maps = layout.rows.iter().filter(|row| row.index < view.count());
            let choices = view.choices();
            let cards = if choices.is_none() {
                let rows = maps.clone().map(|row| row.index).collect();
                self.map_import.cards(
                    self.level_manager,
                    self.ui_state.local_games.selection,
                    rows,
                )
            } else {
                None
            };
            let images = maps
                .filter_map(|row| {
                    let image = match choices {
                        Some(options) => options.get(row.index)?.image.as_ref()?,
                        None => cards?.images.get(&row.index)?,
                    };
                    Some(render::UiImage {
                        bounds: ui::lobby_icon_bounds(row),
                        image: std::sync::Arc::clone(image),
                    })
                })
                .collect();
            self.renderer.set_ui_images(images);
            return;
        }
        if self.game.app_state() != AppState::LevelSelect
            || self.ui_state.resume_offer.is_some()
            || self.ui_state.loading_map
            || self.ui_state.status_is_modal()
            || self.ui_state.credits.is_some()
            || self.startup != StartupPhase::Ready
        {
            self.renderer.set_ui_images(Vec::new());
            return;
        }
        let selected = self.ui_state.level_select_idx;
        if self.ui_state.description_index != Some(selected) {
            self.ui_state.level_description.clear();
            self.ui_state.description_index = None;
        }
        let mut layout = ui::menu_layout(
            self.game.app_state(),
            self.ui_state,
            self.settings,
            self.display_status,
        );
        if self.ui_state.details_open.is_some() {
            layout.rows.clear();
        }
        let rows = layout.rows.iter().map(|row| row.index).collect();
        let Some(cards) = self.map_import.cards(self.level_manager, selected, rows) else {
            self.renderer.set_ui_images(Vec::new());
            return;
        };
        self.ui_state.description_index = Some(selected);
        if self.ui_state.level_description != cards.description {
            self.ui_state
                .level_description
                .clone_from(&cards.description);
            self.ui_state.description_page = 0;
        }
        let images = layout
            .rows
            .iter()
            .filter_map(|row| {
                Some(render::UiImage {
                    bounds: ui::level_icon_bounds(row),
                    image: std::sync::Arc::clone(cards.images.get(&row.index)?),
                })
            })
            .collect();
        self.renderer.set_ui_images(images);
    }
}

/// Opens only the resolved import directory, without a shell or arbitrary command.
fn open_import_folder() -> Result<(), String> {
    let directory = crate::engine::paths::user()?.imports();
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    let _child = std::process::Command::new(program)
        .arg(&directory)
        .spawn()
        .map_err(|error| format!("Cannot open {}: {error}", directory.display()))?;
    Ok(())
}
