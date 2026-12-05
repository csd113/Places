//! Native join dialog and exact level-load lifecycle hooks.

use super::{AppState, FrameLoop, LoadIntent, MenuNavEvent, loading};
use crate::engine::logging;
use crate::game::multiplayer::{
    Command, DownloadRetention, JoinedArchive, ReadyPackage, Role, Session, SessionEvent,
};
use crate::game::ui::{JoinDialog, JoinStage, LocalHostStatus};

impl FrameLoop<'_> {
    pub(super) fn start_local_join(&mut self) {
        let games = &self.ui_state.local_games;
        let Some(game) = games
            .entries
            .get(games.selection)
            .filter(|game| game.joinable())
            .cloned()
        else {
            return;
        };
        let result = self.multiplayer.start_guest(
            game,
            self.settings.multiplayer_name.clone(),
            self.settings.player_colour,
        );
        match result {
            Ok(()) => {
                self.multiplayer.world.local_epoch = 0;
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
            stage:
                JoinStage::Consent {
                    offer,
                    retention: _,
                },
            download_selected: true,
        }) = &self.ui_state.local_games.join
        else {
            self.cancel_local_join();
            return;
        };
        let confirmed = offer.clone();
        let retention = DownloadRetention::from_preference(self.settings.keep_downloaded_maps);
        match self.session_request(Command::Download(retention)) {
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
        } else if self.game.app_state() == AppState::LocalGames {
            self.multiplayer.joined_archive = None;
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
            let role = session.role();
            session.stop(graceful);
            self.shared_link_closed(role);
        }
        self.retire_player_wave();
        self.multiplayer.presence.clear(self.renderer);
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
        self.reconcile_local_regroup();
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
        self.poll_local_horde();
    }

    fn apply_join_event(&mut self, event: SessionEvent, role: Role, stopping: bool) {
        match event {
            SessionEvent::Ended(result) => self.local_session_ended(role, stopping, result),
            SessionEvent::Consent(offer) if !stopping => {
                let retention =
                    DownloadRetention::from_preference(self.settings.keep_downloaded_maps);
                self.show_join_stage(JoinStage::Consent { offer, retention });
            }
            SessionEvent::Verifying if !stopping => self.show_join_stage(JoinStage::Verifying),
            SessionEvent::Package(package) if !stopping => self.load_join_package(*package),
            SessionEvent::Connected(peer) if !stopping => {
                self.retire_player_wave();
                let name = peer.name.clone();
                self.multiplayer.presence.peer = Some(peer);
                if role == Role::Host {
                    self.ui_state.local_host_status = LocalHostStatus::Hosting(name);
                    logging::info("[multiplayer] local guest joined");
                    self.trace_world("multiplayer_connected");
                }
            }
            SessionEvent::Chat(text) if !stopping => {
                self.multiplayer.presence.chat_received(&text);
                self.trace_world("multiplayer_chat_received");
            }
            SessionEvent::Regroup(member) if !stopping => {
                self.apply_local_regroup(member.as_deref());
            }
            SessionEvent::WorldIntent { member, intent } if !stopping => {
                self.apply_shared_intent(&member, intent);
            }
            SessionEvent::WorldState {
                member,
                epoch,
                frame,
            } if !stopping => {
                self.apply_shared_frame(member, epoch, frame);
            }
            SessionEvent::WorldEntered {
                member,
                epoch,
                layout,
                sight,
            } if !stopping => {
                match self
                    .multiplayer
                    .world
                    .arrival(member, epoch, layout.map(|world| *world))
                {
                    Ok(()) => self.multiplayer.world.guest_sight = Some(sight),
                    Err(error) => self.local_gameplay_error(error),
                }
            }
            SessionEvent::WorldDeparted if !stopping => self.shared_departed_guest(),
            SessionEvent::HordeIntent { member, intent } if !stopping => {
                self.multiplayer.horde_actions.push_back((member, intent));
            }
            SessionEvent::Consent(_)
            | SessionEvent::Verifying
            | SessionEvent::Package(_)
            | SessionEvent::Connected(_)
            | SessionEvent::Chat(_)
            | SessionEvent::Regroup(_)
            | SessionEvent::WorldIntent {
                member: _,
                intent: _,
            }
            | SessionEvent::WorldState {
                member: _,
                epoch: _,
                frame: _,
            }
            | SessionEvent::WorldEntered {
                member: _,
                epoch: _,
                layout: _,
                sight: _,
            }
            | SessionEvent::WorldDeparted
            | SessionEvent::HordeIntent {
                member: _,
                intent: _,
            } => {}
        }
    }

    fn load_join_package(&mut self, package: ReadyPackage) {
        let source = loading::Source::exact(
            package.source.entry.clone(),
            package.source.revision.clone(),
        );
        self.checkpoints.resume = None;
        self.ui_state.local_games.join = None;
        self.multiplayer.joined_archive = Some(JoinedArchive {
            path: package.source.entry.path.clone(),
            temporary: package.temporary.clone(),
        });
        if self.try_request_load(source, LoadIntent::Play) {
            self.multiplayer.pending_join = Some((self.load_generation, package));
            self.ui_state.local_host_status = LocalHostStatus::Joining;
        } else {
            self.stop_local_session(false);
            self.multiplayer.joined_archive = None;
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
            let ready = self.session_request(Command::Ready);
            if let Some((_, package)) = verified_package {
                drop(package.guard);
            }
            if let Err(error) = ready {
                self.local_guest_offline(error);
            }
        }
    }

    pub(super) fn session_request(&self, command: Command) -> Result<(), String> {
        self.multiplayer
            .session
            .as_ref()
            .ok_or("The local multiplayer connection already closed")?
            .request(command)
    }

    fn local_session_ended(&mut self, role: Role, stopping: bool, result: Result<(), String>) {
        self.multiplayer.session = None;
        self.retire_player_wave();
        self.shared_link_closed(role);
        let traveling_guest = role == Role::Guest && self.multiplayer.presence.travel.is_some();
        self.multiplayer.presence.clear(self.renderer);
        let was_loading = self.multiplayer.pending_join.take().is_some();
        if (was_loading || traveling_guest) && self.load_intent.is_some() {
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
                if self.game.app_state() == AppState::LocalGames {
                    self.multiplayer.joined_archive = None;
                }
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

    fn shared_link_closed(&mut self, role: Role) {
        match role {
            Role::Host => self.shared_departed_guest(),
            Role::Guest => self.clear_shared_guest_world(),
        }
    }

    pub(super) fn shared_guest_ready(&mut self) {
        if !matches!(self.ui_state.local_host_status, LocalHostStatus::Joining) {
            return;
        }
        if let Some(name) = self
            .multiplayer
            .presence
            .peer
            .as_ref()
            .map(|peer| peer.name.clone())
        {
            self.close_local_games();
            self.goto(AppState::Playing);
            self.ui_state.local_host_status = LocalHostStatus::Guest(name);
            self.trace_world("multiplayer_connected");
        }
    }

    pub(super) fn local_gameplay_error(&mut self, error: String) {
        let guest = self.is_local_guest();
        self.stop_local_session(false);
        if guest {
            self.local_guest_offline(error);
        } else {
            self.ui_state.local_host_status = LocalHostStatus::Open;
            logging::warn(format!("[multiplayer] {error}"));
        }
    }

    fn local_guest_offline(&mut self, notice: String) {
        self.close_local_games();
        if self.multiplayer.active_temporary().is_some() || self.game.entities().has_horde() {
            self.goto(AppState::MainMenu);
            if matches!(self.load_intent, Some(LoadIntent::Background)) {
                self.multiplayer.end_notice = Some((self.load_generation, notice));
            } else {
                if let Some(background_error) = self.ui_state.status_message.as_deref() {
                    logging::warn(background_error);
                }
                self.ui_state.set_status(notice, true);
            }
            return;
        }
        self.goto(AppState::Paused);
        self.ui_state.pause_menu_idx = 0;
        self.ui_state.local_host_status = LocalHostStatus::Offline(notice);
    }

    pub(super) fn world_loaded_status(&mut self, intent: LoadIntent, generation: u64) {
        self.ui_state.clear_status();
        if let Some((expected, notice)) = self.multiplayer.end_notice.take()
            && matches!(intent, LoadIntent::Background)
            && expected == generation
        {
            self.ui_state.set_status(notice, true);
        }
    }

    pub(super) fn discard_local_end_notice(&mut self, generation: u64) {
        drop(self.take_local_end_notice(generation));
    }

    pub(super) fn take_local_end_notice(&mut self, generation: u64) -> Option<String> {
        if self
            .multiplayer
            .end_notice
            .as_ref()
            .is_some_and(|(expected, _)| *expected == generation)
        {
            self.multiplayer.end_notice.take().map(|(_, notice)| notice)
        } else {
            None
        }
    }

    pub(super) fn release_local_download_owners(&mut self) {
        self.multiplayer.session = None;
        self.multiplayer.pending_join = None;
        self.multiplayer.joined_archive = None;
    }
}
