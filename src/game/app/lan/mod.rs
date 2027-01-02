//! Native menu and world lifecycle hooks for the multiplayer runtime.

mod horde;
mod join;
mod lobby;
mod play;
mod prop_hunt;
mod world;

use super::{AppState, Event, FrameLoop, Instant, Keycode};
use crate::engine::logging;
use crate::game::multiplayer::{Discovery, Host, LanLifecycle, PlayerName, Role};
use crate::game::ui::{LocalGames, LocalHostStatus};
use sdl3::keyboard::Mod;

impl FrameLoop<'_> {
    /// Shared simulation runs outside this traversal. Per-link callbacks are
    /// synchronous, so no action can outlive its selected connection.
    pub(super) fn for_each_link(&mut self, mut dispatch: impl FnMut(&mut Self)) {
        self.game
            .entities_mut()
            .select_horde_peer(self.multiplayer.world.delivery.connection);
        dispatch(self);
        for index in 0..self.multiplayer.others.len() {
            if self
                .multiplayer
                .others
                .get(index)
                .is_none_or(|link| link.session.is_none())
            {
                continue;
            }
            self.multiplayer.switch_link(index);
            self.game
                .entities_mut()
                .select_horde_peer(self.multiplayer.world.delivery.connection);
            dispatch(self);
            self.multiplayer.switch_link(index);
        }
        self.game
            .entities_mut()
            .select_horde_peer(self.multiplayer.world.delivery.connection);
    }

    pub(super) fn toggle_local_host(&mut self) {
        if self.is_local_guest() {
            self.stop_local_session(true);
            self.multiplayer.lifecycle = LanLifecycle::Closed;
            self.ui_state.local_host_status = LocalHostStatus::from(&self.multiplayer.lifecycle);
            self.goto(AppState::MainMenu);
            return;
        }
        if self.multiplayer.host.is_some() {
            self.stop_local_host();
            return;
        }
        if self.load_intent.is_some() {
            self.ui_state
                .set_status("Wait until your map has loaded.", true);
            return;
        }
        let Some(loaded) = self.current_level.as_ref() else {
            self.ui_state.set_status("Load a map before hosting.", true);
            return;
        };
        let layout = match self.shared_host_layout(&loaded.level) {
            Ok(world) => world,
            Err(error) => {
                self.ui_state.set_status(error, true);
                return;
            }
        };
        match Host::open(&self.settings.multiplayer_name, loaded.display_name()) {
            Ok(host) => {
                self.multiplayer.host = Some(host);
                let _previous = self
                    .multiplayer
                    .world
                    .members
                    .insert(loaded.level.id.clone(), layout);
                self.multiplayer.lifecycle = LanLifecycle::HostOpen;
                self.ui_state.local_host_status =
                    LocalHostStatus::from(&self.multiplayer.lifecycle);
            }
            Err(error) => self
                .ui_state
                .set_status(format!("Could not open local multiplayer: {error}"), true),
        }
    }

    pub(super) fn stop_local_host(&mut self) {
        let was_hosting = self.multiplayer.host.take().is_some();
        let lobby = self.multiplayer.lobby.take().is_some();
        self.multiplayer.group_host = false;
        if lobby {
            self.ui_state.local_games = LocalGames::default();
            self.ui_state.pointer.invalidate();
        }
        self.for_each_link(|app| {
            if app
                .multiplayer
                .session
                .as_ref()
                .is_some_and(|session| session.role() == Role::Host)
            {
                app.stop_local_session(lobby || app.multiplayer.presence.peer.is_some());
            }
        });
        if was_hosting {
            self.prop_hunt_reset();
            self.shared_departed_guest();
            self.multiplayer.world.members.clear();
            self.multiplayer.member_sights.clear();
        }
        self.multiplayer.lifecycle = LanLifecycle::Closed;
        self.ui_state.local_host_status = LocalHostStatus::from(&self.multiplayer.lifecycle);
    }

    pub(super) fn update_local_game_description(&mut self) {
        if let (Some(host), Some(loaded)) =
            (&mut self.multiplayer.host, self.current_level.as_ref())
        {
            host.update_description(&self.settings.multiplayer_name, loaded.display_name());
        }
    }

    pub(super) fn search_local_games(&mut self) {
        self.goto(AppState::LocalGames);
        self.close_local_games();
        self.ui_state.clear_status();
        match Discovery::start(Instant::now()) {
            Ok(search) => {
                self.multiplayer.discovery = Some(search);
                self.ui_state.local_games.searching = true;
            }
            Err(error) => self
                .ui_state
                .set_status(format!("Could not search for local games: {error}"), true),
        }
    }

    pub(super) fn close_local_games(&mut self) {
        self.multiplayer.discovery = None;
        self.ui_state.local_games = LocalGames::default();
        self.ui_state.pointer.invalidate();
    }

    pub(super) fn activate_local_game(&mut self) {
        if self.ui_state.local_games.join.is_some() {
            self.activate_join_dialog();
            return;
        }
        if self.ui_state.local_games.lobby.is_some() {
            self.activate_lobby();
            return;
        }
        let games = &self.ui_state.local_games;
        match games.selection.cmp(&games.entries.len()) {
            std::cmp::Ordering::Less => self.start_local_join(),
            std::cmp::Ordering::Equal => self.search_local_games(),
            std::cmp::Ordering::Greater
                if games.selection == games.entries.len().saturating_add(1) =>
            {
                self.pick_lobby_maps();
            }
            std::cmp::Ordering::Greater => self.goto(AppState::LevelSelect),
        }
    }

    pub(super) fn poll_local_multiplayer(&mut self) {
        let now = Instant::now();
        let source = if self.multiplayer.lobby.is_none()
            && self.load_intent.is_none()
            && self.local_horde_has_headroom()
        {
            self.current_level
                .as_ref()
                .zip(self.checkpoints.live_revision.as_ref())
                .map(|(loaded, revision)| (&loaded.entry, revision, loaded.display_name()))
        } else {
            None
        };
        let world_seats = self
            .current_level
            .as_ref()
            .and_then(|loaded| crate::engine::game_mode::prop_hunt(&loaded.level))
            .map_or_else(
                || {
                    if self.multiplayer.group_host || self.game.entities().has_horde() {
                        4
                    } else {
                        2
                    }
                },
                |(_, starts)| starts.capacity(),
            );
        let seats = self
            .multiplayer
            .lobby
            .as_ref()
            .map_or(world_seats, |room| room.seats);
        if let Err(error) = self.multiplayer.poll_host(
            now,
            seats,
            source,
            &self.settings.multiplayer_name,
            self.settings.player_colour,
        ) {
            if self.multiplayer.session.is_some() {
                logging::warn_once(
                    "multiplayer-host-discovery",
                    format!("[multiplayer] LAN discovery fault ignored while connected: {error}"),
                );
            } else {
                self.stop_local_host();
                let message = format!("Local multiplayer stopped: {error}");
                logging::warn(&message);
                self.multiplayer.lifecycle = LanLifecycle::Stopped(message.clone());
                self.ui_state.local_host_status =
                    LocalHostStatus::from(&self.multiplayer.lifecycle);
                self.ui_state.set_status(message, true);
            }
        }
        self.for_each_link(Self::poll_join_session);
        self.multiplayer.prefer_resident();
        self.poll_lobby();
        self.game
            .entities_mut()
            .select_horde_peer(self.multiplayer.world.delivery.connection);
        self.refresh_local_games(now);
    }

    fn refresh_local_games(&mut self, now: Instant) {
        if self.game.app_state() == AppState::LocalGames
            && self.load_intent.is_none()
            && let Some(search) = &mut self.multiplayer.discovery
            && self.ui_state.local_games.join.is_none()
        {
            let games = &mut self.ui_state.local_games;
            let before = games.entries.len();
            let previous = games.entries.get(games.selection).map(|game| game.endpoint);
            let action = games.selection.saturating_sub(before);
            let result = search.poll(now, &mut games.entries);
            let total = games.entries.len();
            games.selection = if let Some(endpoint) = previous {
                games
                    .entries
                    .iter()
                    .position(|game| game.endpoint == endpoint)
                    .unwrap_or(total)
            } else {
                total.saturating_add(action)
            };
            if total != before {
                self.ui_state.pointer.invalidate();
            }
            match result {
                Ok(searching) => games.searching = searching,
                Err(error) => {
                    self.multiplayer.discovery = None;
                    games.searching = false;
                    games.entries.clear();
                    games.selection = 0;
                    self.ui_state
                        .set_status(format!("Local game search stopped: {error}"), true);
                }
            }
        }
    }

    pub(super) fn edit_multiplayer_name(&mut self) {
        self.ui_state.clear_status();
        self.ui_state.multiplayer_name_draft =
            Some(self.settings.multiplayer_name.as_str().to_owned());
        self.ui_state.pointer.invalidate();
    }

    pub(super) fn finish_multiplayer_name_edit(&mut self, save: bool) {
        if !save {
            self.ui_state.multiplayer_name_draft = None;
        } else if let Some(name) = self
            .ui_state
            .multiplayer_name_draft
            .as_deref()
            .and_then(PlayerName::parse)
        {
            self.ui_state.multiplayer_name_draft = None;
            if name != self.settings.multiplayer_name {
                self.settings.multiplayer_name = name;
                self.save_settings();
            }
        }
    }

    pub(super) fn handle_multiplayer_name_event(&mut self, event: &Event) -> bool {
        let Some(draft) = &mut self.ui_state.multiplayer_name_draft else {
            return false;
        };
        if let Event::TextInput {
            text,
            timestamp: _,
            window_id: _,
        } = event
        {
            PlayerName::append_input(draft, text);
        }
        if let Event::KeyDown {
            keycode: Some(key),
            keymod,
            repeat,
            timestamp: _,
            window_id: _,
            scancode: _,
            which: _,
            raw: _,
        } = event
        {
            let command =
                keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD);
            if *key == Keycode::A && command {
                draft.clear();
            } else if *key == Keycode::V && command {
                if let Ok(text) = self.video_subsystem.clipboard().clipboard_text() {
                    PlayerName::append_input(draft, &text);
                }
            } else if *key == Keycode::Backspace {
                let _removed = draft.pop();
            } else if !repeat && matches!(*key, Keycode::Return | Keycode::KpEnter) {
                self.finish_multiplayer_name_edit(true);
            } else if !repeat && *key == Keycode::Escape {
                self.finish_multiplayer_name_edit(false);
            }
        }
        true
    }
}
