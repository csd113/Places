//! Native join dialog and exact level-load lifecycle hooks.

use super::{AppState, FrameLoop, LoadIntent, MenuNavEvent, loading};
use crate::engine::logging;
use crate::game::multiplayer::{Command, ReadyPackage, Role, Session, SessionEvent};
use crate::game::ui::{JoinDialog, JoinStage, LocalHostStatus};

impl FrameLoop<'_> {
    pub(super) fn start_local_join(&mut self) {
        let games = &self.ui_state.local_games;
        let Some(game) = games.entries.get(games.selection).cloned() else {
            return;
        };
        let result = self
            .multiplayer
            .start_guest(game, self.settings.multiplayer_name.clone());
        match result {
            Ok(()) => {
                self.ui_state.local_games.searching = false;
                self.ui_state.clear_status();
                self.show_join_stage(JoinStage::Contacting);
            }
            Err(error) => self.ui_state.set_status(error, true),
        }
    }

    pub(super) fn join_menu_nav(&mut self, nav: MenuNavEvent) -> bool {
        let Some(join) = &mut self.ui_state.local_games.join else {
            return false;
        };
        match nav {
            MenuNavEvent::Activate => self.activate_join_dialog(),
            MenuNavEvent::Back => self.cancel_local_join(),
            MenuNavEvent::Up | MenuNavEvent::Down | MenuNavEvent::Left | MenuNavEvent::Right => {
                if join.can_download() {
                    join.download_selected = !join.download_selected;
                }
            }
        }
        true
    }

    pub(super) fn activate_join_dialog(&mut self) {
        let Some(JoinDialog {
            stage: JoinStage::Consent(offer),
            download_selected: true,
        }) = &self.ui_state.local_games.join
        else {
            self.cancel_local_join();
            return;
        };
        let confirmed = offer.clone();
        match self.session_request(Command::Download) {
            Ok(()) => self.show_join_stage(JoinStage::Downloading {
                offer: confirmed,
                received: 0,
            }),
            Err(error) => {
                self.cancel_local_join();
                self.ui_state.set_status(error, true);
            }
        }
    }

    fn show_join_stage(&mut self, stage: JoinStage) {
        self.ui_state.local_games.join = Some(JoinDialog::new(stage));
        self.ui_state.pointer.invalidate();
    }

    fn cancel_local_join(&mut self) {
        let awaiting = self
            .ui_state
            .local_games
            .join
            .as_ref()
            .is_some_and(|join| matches!(join.stage, JoinStage::AwaitingHost));
        self.stop_local_session(false);
        self.ui_state.local_games.join = None;
        if matches!(self.ui_state.local_host_status, LocalHostStatus::Joining) {
            self.ui_state.local_host_status = LocalHostStatus::Closed;
        }
        self.ui_state.pointer.invalidate();
        if awaiting {
            self.goto(AppState::MainMenu);
        }
    }

    pub(super) fn is_local_guest(&self) -> bool {
        self.multiplayer
            .session
            .as_ref()
            .is_some_and(|session| session.role() == Role::Guest && !session.stopping())
            && matches!(
                self.game.app_state(),
                AppState::Playing | AppState::Paused | AppState::PauseSettings
            )
    }

    pub(super) fn stop_local_session(&mut self, graceful: bool) {
        if let Some(session) = &mut self.multiplayer.session
            && !session.stopping()
        {
            session.stop(graceful);
        }
    }

    pub(super) fn cancel_pending_host_join(&mut self) {
        if matches!(self.ui_state.local_host_status, LocalHostStatus::Open)
            && self
                .multiplayer
                .session
                .as_ref()
                .is_some_and(|session| session.role() == Role::Host)
        {
            self.stop_local_session(false);
        }
    }

    pub(super) fn local_session_finished(&self) -> bool {
        self.multiplayer
            .session
            .as_ref()
            .is_none_or(Session::has_finished)
    }

    pub(super) fn poll_join_session(&mut self) {
        let stale_load = self
            .multiplayer
            .pending_join
            .as_ref()
            .is_some_and(|(generation, _)| {
                *generation != self.load_generation || self.load_intent.is_none()
            });
        if stale_load {
            self.multiplayer.pending_join = None;
            self.cancel_local_join();
        }
        let Some(session) = &self.multiplayer.session else {
            return;
        };
        if let Some(JoinDialog {
            stage: JoinStage::Downloading { received, offer: _ },
            download_selected: _,
        }) = &mut self.ui_state.local_games.join
        {
            *received = session.bytes_received();
        }
        for _ in 0..8_u8 {
            let Some(active) = &self.multiplayer.session else {
                break;
            };
            let Some(event) = active.poll() else { break };
            self.apply_join_event(event, active.role(), active.stopping());
        }
    }

    fn apply_join_event(&mut self, event: SessionEvent, role: Role, stopping: bool) {
        match event {
            SessionEvent::Ended(result) => self.local_session_ended(role, stopping, result),
            SessionEvent::Consent(offer) if !stopping => {
                self.show_join_stage(JoinStage::Consent(offer));
            }
            SessionEvent::Verifying if !stopping => self.show_join_stage(JoinStage::Verifying),
            SessionEvent::Package(package) if !stopping => self.load_join_package(*package),
            SessionEvent::Connected(name) if !stopping => {
                self.ui_state.local_host_status = match role {
                    Role::Host => LocalHostStatus::Hosting(name),
                    Role::Guest => {
                        self.close_local_games();
                        self.goto(AppState::Playing);
                        LocalHostStatus::Guest(name)
                    }
                };
                logging::info("[multiplayer] local guest joined");
            }
            SessionEvent::Consent(_)
            | SessionEvent::Verifying
            | SessionEvent::Package(_)
            | SessionEvent::Connected(_) => {}
        }
    }

    fn load_join_package(&mut self, package: ReadyPackage) {
        let source = loading::Source::exact(
            package.source.entry.clone(),
            package.source.revision.clone(),
        );
        self.checkpoints.resume = None;
        self.ui_state.local_games.join = None;
        if self.try_request_load(source, LoadIntent::Play) {
            self.multiplayer.pending_join = Some((self.load_generation, package));
            self.ui_state.local_host_status = LocalHostStatus::Joining;
        } else {
            self.stop_local_session(false);
        }
    }

    pub(super) fn local_world_committed(&mut self, generation: u64) {
        if self
            .multiplayer
            .pending_join
            .as_ref()
            .is_some_and(|(pending, _)| *pending == generation)
        {
            // The file stays pinned through world installation and ready signaling.
            let verified_package = self.multiplayer.pending_join.take();
            self.close_local_games();
            self.game.set_app_state(AppState::Paused);
            self.show_join_stage(JoinStage::AwaitingHost);
            if let Err(error) = self.session_request(Command::Ready) {
                self.local_guest_offline(error);
            }
            if let Some((_, package)) = verified_package {
                self.multiplayer.joined_archive = Some(package.source.entry.path);
                drop(package.guard);
            }
        }
    }

    fn session_request(&self, command: Command) -> Result<(), String> {
        self.multiplayer
            .session
            .as_ref()
            .ok_or("The local multiplayer connection already closed")?
            .request(command)
    }

    fn local_session_ended(&mut self, role: Role, stopping: bool, result: Result<(), String>) {
        self.multiplayer.session = None;
        let was_loading = self.multiplayer.pending_join.take().is_some();
        if was_loading && self.load_intent.is_some() {
            self.cancel_loading();
        }
        match role {
            Role::Host => {
                if matches!(self.ui_state.local_host_status, LocalHostStatus::Hosting(_)) {
                    self.ui_state.local_host_status = LocalHostStatus::Open;
                }
                if !stopping && let Err(error) = result {
                    logging::warn(format!("[multiplayer] guest connection ended: {error}"));
                }
            }
            Role::Guest => {
                self.close_local_games();
                if !stopping {
                    let notice = result
                        .err()
                        .unwrap_or_else(|| "The host left local multiplayer".into());
                    if self.game.app_state() == AppState::LocalGames {
                        self.ui_state.set_status(notice, true);
                    } else {
                        self.local_guest_offline(notice);
                    }
                }
            }
        }
    }

    fn local_guest_offline(&mut self, notice: String) {
        self.close_local_games();
        self.goto(AppState::Paused);
        self.ui_state.pause_menu_idx = 0;
        self.ui_state.local_host_status = LocalHostStatus::Offline(notice);
    }
}
