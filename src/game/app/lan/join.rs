//! Native join dialog and exact level-load lifecycle hooks.

use super::super::{AppState, FrameLoop, LoadIntent, MenuNavEvent, loading};
use crate::engine::logging;
use crate::game::multiplayer::{
    Command, DownloadRetention, EndReason, INITIAL_WORLD_TIMEOUT, JoinPhase, JoinedArchive,
    LanLifecycle, ReadyPackage, Role, Session, SessionEvent,
};
use crate::game::ui::{JoinDialog, JoinStage, LocalHostStatus};
use std::time::Instant;

impl FrameLoop<'_> {
    pub(in crate::game::app) fn start_local_join(&mut self) {
        let games = &self.ui_state.local_games;
        let Some(game) = games
            .entries
            .get(games.selection)
            .filter(|game| game.joinable())
            .cloned()
        else {
            return;
        };
        self.clear_remote_scene();
        let result = self.multiplayer.start_guest(
            game,
            self.settings.multiplayer_name.clone(),
            self.settings.player_colour,
        );
        match result {
            Ok(()) => {
                self.multiplayer.world.local_epoch = 0;
                self.multiplayer.lifecycle = LanLifecycle::GuestJoining;
                self.ui_state.local_games.searching = false;
                self.ui_state.clear_status();
                self.show_join_stage(JoinStage::Contacting);
            }
            Err(error) => self.ui_state.set_status(error, true),
        }
    }

    pub(in crate::game::app) fn join_menu_nav(&mut self, nav: MenuNavEvent) -> bool {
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

    pub(in crate::game::app) fn activate_join_dialog(&mut self) {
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
        if let Some(join) = &mut self.multiplayer.join {
            join.phase = JoinPhase::Downloading;
        }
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
        self.ui_state.local_games.lobby = None;
        self.ui_state.local_games.join = Some(JoinDialog::new(stage));
        self.ui_state.pointer.invalidate();
    }

    pub(in crate::game::app) fn cancel_local_join(&mut self) {
        let awaiting = self
            .ui_state
            .local_games
            .join
            .as_ref()
            .is_some_and(|join| matches!(join.stage, JoinStage::AwaitingHost));
        self.stop_local_session(self.ui_state.local_games.lobby.is_some());
        self.multiplayer.join = None;
        self.ui_state.local_games.join = None;
        if matches!(
            self.multiplayer.lifecycle,
            LanLifecycle::GuestJoining | LanLifecycle::Guest(_)
        ) {
            self.multiplayer.lifecycle = LanLifecycle::Closed;
        }
        self.ui_state.local_host_status = LocalHostStatus::from(&self.multiplayer.lifecycle);
        self.ui_state.pointer.invalidate();
        if awaiting {
            self.goto(AppState::MainMenu);
        } else if self.game.app_state() == AppState::LocalGames {
            self.multiplayer.joined_archive = None;
        }
    }

    pub(in crate::game::app) fn is_local_guest(&self) -> bool {
        self.multiplayer
            .session
            .as_ref()
            .is_some_and(|session| session.role() == Role::Guest && !session.stopping())
            && matches!(
                self.game.app_state(),
                AppState::Playing | AppState::Paused | AppState::PauseSettings
            )
    }

    pub(in crate::game::app) fn stop_local_session(&mut self, graceful: bool) {
        if let Some(session) = &mut self.multiplayer.session
            && !session.stopping()
        {
            let role = session.role();
            session.stop(graceful);
            self.shared_link_closed(role);
        }
        self.multiplayer.join = None;
        self.cancel_member_preparation();
        self.clear_remote_scene();
        if self.multiplayer.host.is_none() {
            for link in &mut self.multiplayer.others {
                if link.session.is_none() {
                    link.presence.clear(self.renderer);
                }
            }
        }
        self.retire_player_wave();
        self.multiplayer.presence.clear(self.renderer);
    }

    pub(in crate::game::app) fn cancel_pending_host_join(&mut self) {
        if self.multiplayer.lobby.is_none()
            && self.multiplayer.presence.peer.is_none()
            && self
                .multiplayer
                .session
                .as_ref()
                .is_some_and(|session| session.role() == Role::Host)
        {
            self.stop_local_session(false);
        }
    }

    pub(in crate::game::app) fn local_session_finished(&self) -> bool {
        self.multiplayer
            .session
            .as_ref()
            .is_none_or(Session::has_finished)
            && self
                .multiplayer
                .others
                .iter()
                .all(|link| link.session.as_ref().is_none_or(Session::has_finished))
    }

    pub(in crate::game::app) fn poll_join_session(&mut self) {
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
        if let Err(error) = self.poll_shared_member() {
            self.local_gameplay_error(error);
        }
        if let Some((member, epoch, host_epoch, scene)) = self
            .multiplayer
            .session
            .as_ref()
            .and_then(Session::take_peer_scene)
        {
            self.apply_local_level_scene(&member, epoch, host_epoch, &scene);
        }
        self.poll_local_horde();
        if self.is_local_guest() {
            self.shared_guest_ready();
        }
        self.sync_local_join_status();
        if self
            .multiplayer
            .join
            .as_ref()
            .and_then(|join| join.world_deadline)
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.local_gameplay_error(
                "The local host did not deliver the initial world state in time.".into(),
            );
        }
    }

    fn sync_local_join_status(&mut self) {
        // The menu is a projection of app lifecycle state, never the control
        // flow that decides whether a worker or listener exists.
        self.ui_state.local_host_status = LocalHostStatus::from(&self.multiplayer.lifecycle);
    }

    fn request_download_consent(&mut self, offer: crate::game::multiplayer::PackageOffer) {
        if let Some(join) = &mut self.multiplayer.join {
            join.phase = JoinPhase::Consent;
        }
        let retention = DownloadRetention::from_preference(self.settings.keep_downloaded_maps);
        self.show_join_stage(JoinStage::Consent { offer, retention });
    }

    fn apply_join_event(&mut self, event: SessionEvent, role: Role, stopping: bool) {
        if stopping {
            if let SessionEvent::Ended(result) = event {
                self.local_session_ended(role, true, result);
            }
            return;
        }
        match event {
            SessionEvent::LobbyJoined(name) => {
                if let Some(room) = &mut self.multiplayer.lobby {
                    room.join(self.multiplayer.world.delivery.connection, name);
                }
            }
            SessionEvent::Vote(index, received) => {
                if let Some(room) = &mut self.multiplayer.lobby {
                    room.vote(self.multiplayer.world.delivery.connection, index, received);
                }
            }
            SessionEvent::Ballot(choices) => self.show_lobby(choices, false),
            SessionEvent::Lobby(state) => self.show_lobby_state(state),
            SessionEvent::HuntUse {
                member,
                epoch,
                intent,
                pose,
            } => {
                self.receive_prop_hunt_use(&member, epoch, intent, &pose);
            }
            SessionEvent::Ended(result) => self.local_session_ended(role, false, result),
            SessionEvent::Consent(offer) => self.request_download_consent(offer),
            SessionEvent::Verifying => {
                if let Some(join) = &mut self.multiplayer.join {
                    join.phase = JoinPhase::Verifying;
                }
                self.show_join_stage(JoinStage::Verifying);
            }
            SessionEvent::Package(package) => {
                if let Some(join) = &mut self.multiplayer.join {
                    join.phase = JoinPhase::Loading;
                }
                self.load_join_package(*package);
            }
            SessionEvent::Connected(peer) => {
                self.multiplayer.presence.peer = Some(peer);
                self.local_link_ready(role);
            }
            SessionEvent::Chat(text) => {
                if self.prop_hunt_active() {
                    return;
                }
                self.multiplayer.presence.chat_received(&text);
                self.trace_world("multiplayer_chat_received");
            }
            SessionEvent::Regroup(member) => {
                if self.prop_hunt_active() {
                    return;
                }
                self.apply_local_regroup(member.as_deref());
            }
            SessionEvent::WorldIntent {
                member,
                epoch,
                intent,
            } if self.multiplayer.world.guest_epoch() == Some(epoch) => {
                self.apply_shared_intent(&member, epoch, intent);
            }
            SessionEvent::WorldState {
                member,
                epoch,
                frame,
            } => {
                self.apply_shared_frame(member, epoch, frame);
            }
            SessionEvent::WorldEntered { member, epoch } => {
                self.shared_member_entered(member, epoch);
            }
            SessionEvent::WorldDeparted { member, epoch } => {
                self.local_link_departed(role, &member, epoch);
            }
            SessionEvent::HordeIntent {
                member,
                epoch,
                intent,
            } if self.game.entities().has_horde()
                && self.multiplayer.world.guest_epoch() == Some(epoch) =>
            {
                self.multiplayer
                    .horde_actions
                    .push_back((member, epoch, intent));
            }
            SessionEvent::WorldIntent {
                member: _,
                epoch: _,
                intent: _,
            }
            | SessionEvent::HordeIntent {
                member: _,
                epoch: _,
                intent: _,
            } => {}
        }
    }

    fn local_link_ready(&mut self, role: Role) {
        self.retire_player_wave();
        if let Some(join) = &mut self.multiplayer.join {
            join.phase = JoinPhase::AwaitingWorld;
            join.world_deadline = Instant::now().checked_add(INITIAL_WORLD_TIMEOUT);
        }
        if role == Role::Host
            && let Some(peer) = &self.multiplayer.presence.peer
        {
            self.multiplayer.lifecycle = LanLifecycle::Hosting(peer.name.clone());
            logging::info("[multiplayer] local guest joined");
            self.trace_world("multiplayer_connected");
        }
    }

    fn local_link_departed(&mut self, role: Role, member: &str, epoch: u32) {
        match role {
            Role::Host => self.shared_departed_guest_visit(member, epoch),
            Role::Guest => {
                let previous_visits_cleared = self.clear_remote_scene_visit(member, epoch);
                if previous_visits_cleared || self.multiplayer.remote_scene.is_none() {
                    self.game.release_replica_lifts();
                }
                self.clear_local_horde_replica();
                self.multiplayer.horde_actions.clear();
            }
        }
    }

    fn load_join_package(&mut self, package: ReadyPackage) {
        let source = loading::Source::exact(
            package.source.entry.clone(),
            package.source.revision.clone(),
        );
        self.checkpoints.resume = None;
        self.ui_state.local_games.join = None;
        self.ui_state.local_games.lobby = None;
        self.multiplayer.joined_archive = Some(JoinedArchive {
            path: package.source.entry.path.clone(),
            temporary: package.temporary.clone(),
        });
        if self.try_request_load(source, LoadIntent::Play) {
            self.multiplayer.pending_join = Some((self.load_generation, package));
            self.multiplayer.lifecycle = LanLifecycle::GuestJoining;
        } else {
            self.stop_local_session(false);
            self.multiplayer.joined_archive = None;
            self.multiplayer.lifecycle = LanLifecycle::Closed;
        }
    }

    pub(in crate::game::app) fn local_world_committed(&mut self, generation: u64) {
        self.launch_lobby(generation);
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
            if let Some(join) = &mut self.multiplayer.join {
                join.phase = JoinPhase::AwaitingWorld;
                join.world_deadline = Instant::now().checked_add(INITIAL_WORLD_TIMEOUT);
            }
            let ready = self.session_request(Command::Ready);
            if let Some((_, package)) = verified_package {
                drop(package.guard);
            }
            if let Err(error) = ready {
                self.local_guest_offline(error, true);
            }
        }
    }

    pub(in crate::game::app) fn session_request(&self, command: Command) -> Result<(), String> {
        self.multiplayer
            .session
            .as_ref()
            .ok_or("The local multiplayer connection already closed")?
            .request(command)
    }

    fn local_session_ended(
        &mut self,
        role: Role,
        stopping: bool,
        result: Result<EndReason, String>,
    ) {
        self.multiplayer.session = None;
        if let Some(room) = &mut self.multiplayer.lobby {
            room.leave(self.multiplayer.world.delivery.connection);
        }
        if role == Role::Guest {
            for link in &mut self.multiplayer.others {
                link.presence.clear(self.renderer);
            }
        }
        self.multiplayer.join = None;
        self.cancel_member_preparation();
        self.retire_player_wave();
        self.clear_remote_scene();
        self.shared_link_closed(role);
        let traveling_guest = role == Role::Guest && self.multiplayer.presence.travel.is_some();
        self.multiplayer.presence.clear(self.renderer);
        let was_loading = self.multiplayer.pending_join.take().is_some();
        if (was_loading || traveling_guest) && self.load_intent.is_some() {
            self.cancel_loading();
        }
        match role {
            Role::Host => {
                self.multiplayer.lifecycle = if self.multiplayer.host.is_some() {
                    LanLifecycle::HostOpen
                } else {
                    LanLifecycle::Closed
                };
                if !stopping {
                    match result {
                        Ok(EndReason::PeerLeft) => {
                            logging::info("[multiplayer] guest left the game");
                        }
                        Ok(EndReason::LocalLeave) => {}
                        Err(error) => {
                            logging::warn(format!("[multiplayer] guest connection ended: {error}"));
                        }
                    }
                }
            }
            Role::Guest => {
                if !stopping || self.multiplayer.discovery.is_none() {
                    self.close_local_games();
                }
                if self.game.app_state() == AppState::LocalGames {
                    self.multiplayer.joined_archive = None;
                }
                if stopping {
                    self.multiplayer.lifecycle = LanLifecycle::Closed;
                    return;
                }
                let failed = result.is_err();
                let notice = match result {
                    Ok(EndReason::PeerLeft) => {
                        logging::info("[multiplayer] host left; returning to the main menu");
                        "The host left the game".into()
                    }
                    Ok(EndReason::LocalLeave) => "Local multiplayer ended".into(),
                    Err(error) => format!("Lost connection to the host: {error}"),
                };
                self.multiplayer.lifecycle = LanLifecycle::Closed;
                if self.game.app_state() == AppState::LocalGames {
                    self.ui_state.set_status(notice, failed);
                } else {
                    self.local_guest_offline(notice, failed);
                }
            }
        }
    }

    fn shared_link_closed(&mut self, role: Role) {
        match role {
            Role::Host => self.shared_departed_guest(),
            Role::Guest => {
                self.prop_hunt_reset();
                self.clear_shared_guest_world();
            }
        }
    }

    pub(in crate::game::app) fn shared_guest_ready(&mut self) {
        let horde = self.game.entities().has_horde();
        let horde_ready = !horde
            || self
                .multiplayer
                .horde_scene_visit
                .as_ref()
                .is_some_and(|(member, epoch)| {
                    self.shared_live_member() == Some(member.as_str())
                        && self.multiplayer.world.local_epoch == *epoch
                        && self.multiplayer.horde_scene.is_some()
                });
        if !self.multiplayer.join_waiting_for_world()
            || !self.multiplayer.world.guest_can_play()
            || !horde_ready
            || (self.prop_hunt_active() && self.multiplayer.hunt.received.is_none())
            || (!horde && !self.initial_scene_ready())
        {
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
            if let Some(join) = &mut self.multiplayer.join {
                join.phase = JoinPhase::Playing;
                join.world_deadline = None;
            }
            self.multiplayer.lifecycle = LanLifecycle::Guest(name);
            self.trace_world("multiplayer_connected");
        }
    }

    fn initial_scene_ready(&self) -> bool {
        self.shared_live_member()
            .zip(
                self.multiplayer
                    .session
                    .as_ref()
                    .and_then(Session::peer_visit),
            )
            .is_some_and(|(member, visit)| {
                !visit.is_here(member)
                    || self.multiplayer.remote_scene.as_ref().is_some_and(|scene| {
                        scene.member == member
                            && scene.epoch == self.multiplayer.world.local_epoch
                            && visit.matches(member, scene.host_epoch)
                    })
            })
    }

    pub(in crate::game::app) fn local_gameplay_error(&mut self, error: String) {
        let guest = self.is_local_guest();
        self.stop_local_session(false);
        if guest {
            self.local_guest_offline(error, true);
        } else {
            self.multiplayer.lifecycle = LanLifecycle::HostOpen;
            logging::warn(format!("[multiplayer] {error}"));
        }
    }

    fn local_guest_offline(&mut self, notice: String, error: bool) {
        self.multiplayer.join = None;
        self.close_local_games();
        // A joiner's world is session-owned even when its package happens to
        // exist locally. Always return to a fully usable menu rather than a
        // paused world whose authority has gone away.
        self.goto(AppState::MainMenu);
        self.ui_state.set_status(notice, error);
        self.multiplayer.lifecycle = LanLifecycle::Closed;
        self.ui_state.local_host_status = LocalHostStatus::from(&self.multiplayer.lifecycle);
    }

    pub(in crate::game::app) fn release_local_download_owners(&mut self) {
        self.multiplayer.session = None;
        self.multiplayer.join = None;
        self.cancel_member_preparation();
        self.multiplayer.pending_join = None;
        self.multiplayer.joined_archive = None;
    }
}
