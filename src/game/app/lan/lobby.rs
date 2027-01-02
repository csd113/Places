//! Menu actions and the handoff from the host ballot to staged world admission.

use super::super::{AppState, FrameLoop, LoadIntent, loading};
use crate::game::multiplayer::lobby::{Choice, HOST, Lobby, MAX_CHOICES, Phase, Snapshot};
use crate::game::multiplayer::{Command, Host, LanLifecycle};
use crate::game::ui::LobbyView;
use std::sync::Arc;
use std::time::Instant;

impl FrameLoop<'_> {
    pub(in crate::game::app) fn pick_lobby_maps(&mut self) {
        if self.map_import.refreshing()
            || self.multiplayer.session.is_some()
            || self
                .multiplayer
                .others
                .iter()
                .any(|link| link.session.is_some())
        {
            self.ui_state
                .set_status("Please wait a moment and try again.", true);
            return;
        }
        self.close_local_games();
        self.ui_state.clear_status();
        self.ui_state.local_games.lobby = Some(LobbyView::Picking {
            count: self.level_manager.menu_entries().len(),
            selected: Vec::new(),
            checking: false,
        });
    }

    pub(in crate::game::app) fn activate_lobby(&mut self) {
        let games = &mut self.ui_state.local_games;
        let index = games.selection;
        if index.saturating_add(1) == games.item_count() {
            self.leave_lobby();
            return;
        }
        match &mut games.lobby {
            Some(LobbyView::Picking {
                count,
                selected,
                checking,
            }) if !*checking => {
                if index < *count {
                    if selected.contains(&index) {
                        selected.retain(|&row| row != index);
                    } else if selected.len() < MAX_CHOICES {
                        selected.push(index);
                    }
                } else if !selected.is_empty() {
                    match self.map_import.prepare_lobby(
                        self.level_manager,
                        selected.clone(),
                        self.settings.multiplayer_name.clone(),
                    ) {
                        Ok(()) => *checking = true,
                        Err(problem) => self.ui_state.set_status(problem, true),
                    }
                }
            }
            Some(LobbyView::Room {
                choices,
                state: Some(snapshot),
                host,
            }) => {
                if *host && index == choices.len() && snapshot.phase == Phase::Waiting {
                    if let Some(room) = &mut self.multiplayer.lobby {
                        room.start(Instant::now());
                    }
                } else if index < choices.len() && matches!(snapshot.phase, Phase::Voting(_)) {
                    if let Some(room) = &mut self.multiplayer.lobby {
                        room.vote(HOST, index, Instant::now());
                    } else if let Err(problem) = self.session_request(Command::Vote(index)) {
                        self.ui_state.set_status(problem, true);
                    }
                }
            }
            Some(
                LobbyView::Picking {
                    count: _,
                    selected: _,
                    checking: _,
                }
                | LobbyView::Room {
                    state: None,
                    choices: _,
                    host: _,
                },
            )
            | None => {}
        }
    }

    pub(in crate::game::app) fn open_lobby(&mut self, room: Lobby) {
        if self.game.app_state() != AppState::LocalGames
            || !matches!(
                self.ui_state.local_games.lobby,
                Some(LobbyView::Picking {
                    count: _,
                    selected: _,
                    checking: _
                })
            )
            || self.load_intent.is_some()
        {
            return;
        }
        match Host::open(&self.settings.multiplayer_name, "Map voting lobby") {
            Ok(host) => {
                self.show_lobby(Arc::clone(&room.choices), true);
                self.multiplayer.host = Some(host);
                self.multiplayer.lobby = Some(room);
                self.multiplayer.lifecycle = LanLifecycle::HostOpen;
            }
            Err(problem) => self
                .ui_state
                .set_status(format!("Could not open lobby: {problem}"), true),
        }
    }

    pub(in crate::game::app) fn show_lobby(&mut self, choices: Arc<[Choice]>, host: bool) {
        self.close_local_games();
        self.ui_state.clear_status();
        self.ui_state.local_games.selection = if host { choices.len() } else { 0 };
        self.ui_state.local_games.lobby = Some(LobbyView::Room {
            choices,
            host,
            state: None,
        });
    }

    pub(in crate::game::app) fn show_lobby_state(&mut self, snapshot: Snapshot) {
        let games = &mut self.ui_state.local_games;
        if let Some(LobbyView::Room {
            state,
            choices: _,
            host: _,
        }) = &mut games.lobby
        {
            if matches!(snapshot.phase, Phase::Voting(_))
                && !state
                    .as_ref()
                    .is_some_and(|old| matches!(old.phase, Phase::Voting(_)))
            {
                games.selection = 0;
                self.ui_state.pointer.invalidate();
            }
            if let Phase::Winner(index) = snapshot.phase {
                games.selection = index;
                self.ui_state.pointer.invalidate();
            }
            if self.trace.is_recording() {
                self.trace.record(
                    "lobby",
                    self.load_generation,
                    &format!(
                        "{:?} players={} votes={:?} mine={:?}",
                        snapshot.phase,
                        snapshot.players.len(),
                        snapshot.totals,
                        snapshot.mine
                    ),
                );
            }
            *state = Some(snapshot);
        }
    }

    pub(in crate::game::app) fn leave_lobby(&mut self) {
        match self.ui_state.local_games.lobby {
            Some(LobbyView::Picking {
                count: _,
                selected: _,
                checking: _,
            }) => self.map_import.leave(),
            Some(LobbyView::Room {
                host: true,
                choices: _,
                state: _,
            }) => self.stop_local_host(),
            Some(LobbyView::Room {
                host: false,
                choices: _,
                state: _,
            }) => self.cancel_local_join(),
            None => return self.goto(AppState::LevelSelect),
        }
        self.search_local_games();
    }

    pub(in crate::game::app) fn poll_lobby(&mut self) {
        if self.multiplayer.lobby.is_none() {
            return;
        }
        // Drain all links before expiring the ballot. A closed worker may still
        // have queued inputs, but it no longer owns a vote.
        self.for_each_link(|app| {
            if let Some(session) = &app.multiplayer.session
                && (session.stopping() || session.has_finished())
                && let Some(room) = &mut app.multiplayer.lobby
            {
                room.leave(app.multiplayer.world.delivery.connection);
            }
        });
        let Some(room) = &mut self.multiplayer.lobby else {
            return;
        };
        if let Some(id) = room.loading {
            if self.load_generation != id || self.load_intent.is_none() {
                self.stop_local_host();
            }
            return;
        }
        let now = Instant::now();
        match room.update(now) {
            Ok(Some(phase)) => {
                if let Some(state) = room.snapshot(phase, HOST) {
                    self.show_lobby_state(state);
                }
                self.for_each_link(|app| app.publish_lobby(phase));
            }
            Ok(None) => {}
            Err(problem) => {
                self.stop_local_host();
                self.ui_state.set_status(problem, true);
                return;
            }
        }
        self.load_lobby_winner(now);
    }

    fn load_lobby_winner(&mut self, now: Instant) {
        if let Some(map) = self
            .multiplayer
            .lobby
            .as_ref()
            .and_then(|lobby| lobby.destination(now))
        {
            let source = loading::Source::exact(map.entry.clone(), map.revision.clone());
            self.checkpoints.resume = None;
            if self.try_request_load(source, LoadIntent::Play) {
                if let Some(room) = &mut self.multiplayer.lobby {
                    room.loading = Some(self.load_generation);
                }
            } else {
                self.stop_local_host();
            }
        }
    }

    fn publish_lobby(&mut self, phase: Phase) {
        let (Some(room), Some(session)) = (&self.multiplayer.lobby, &self.multiplayer.session)
        else {
            return;
        };
        if session.stopping() {
            return;
        }
        let connection = self.multiplayer.world.delivery.connection;
        if let Some(state) = room.snapshot(phase, connection) {
            if let Err(problem) = session.request(Command::Lobby(state)) {
                self.local_gameplay_error(problem);
            }
        } else if !room.open() {
            // An invitation still in its handshake when voting closed never joined.
            self.stop_local_session(false);
        }
    }

    pub(in crate::game::app) fn launch_lobby(&mut self, generation: u64) {
        if self
            .multiplayer
            .lobby
            .as_ref()
            .is_none_or(|room| room.loading != Some(generation))
        {
            return;
        }
        let Some(room) = self.multiplayer.lobby.take() else {
            return;
        };
        let Some(map) = room.destination(Instant::now()) else {
            self.stop_local_host();
            return;
        };
        self.multiplayer.group_host = true;
        self.close_local_games();
        self.for_each_link(|app| {
            if let Some(session) = &app.multiplayer.session
                && !session.stopping()
                && room.contains(app.multiplayer.world.delivery.connection)
                && let Err(problem) = session.request(Command::Launch(Box::new(map.clone())))
            {
                app.local_gameplay_error(problem);
            }
        });
    }
}
