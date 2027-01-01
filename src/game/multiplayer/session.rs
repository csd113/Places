//! Cancellable, single-peer LAN session and join handshake.

use super::discovery::Incoming;
use super::horde::Scene;
use super::package::{self, DownloadRetention, ReadyPackage, SourceMap};
use super::play::{ChatText, Colours, Peer, PeerPose, PeerVisit, Pose};
use super::prop_hunt;
use super::protocol::LocalGame;
use super::scene::{LevelScene, SceneUpdate, Scenes};
use super::shared_world::{Intent, WorldFrame};
use super::transport::{Connection, Control, PackageOffer, VERSION};
use super::wave::{Mailbox, PeerWave};
use super::{PlayerName, lobby};
use crate::engine::{
    package::archive::{InstallLocation, InstallRoot},
    resources,
};
use crate::game::player_colour::PlayerColour;
use std::collections::VecDeque;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const HELLO_TIMEOUT: Duration = Duration::from_secs(6);
const OFFER_TIMEOUT: Duration = Duration::from_secs(45);
const CONSENT_TIMEOUT: Duration = Duration::from_secs(120);
const HOST_CONSENT_TIMEOUT: Duration = Duration::from_secs(240);
const PREPARE_TIMEOUT: Duration = Duration::from_secs(180);
const RELIABLE_EVENTS: usize = 64;
const WORLD_EVENTS: usize = 256;
const PENDING_EVENTS: usize = 512;
const EVENT_STALL_TIMEOUT: Duration = Duration::from_secs(30);
#[path = "active.rs"]
mod active;
#[path = "lobby_session.rs"]
mod lobby_session;

pub(super) enum Target {
    Map(SourceMap),
    Lobby(Arc<[lobby::Choice]>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::game) enum Role {
    Host,
    Guest,
}

pub(in crate::game) enum Command {
    Vote(usize),
    Lobby(lobby::Snapshot),
    Launch(Box<SourceMap>),
    Download(DownloadRetention),
    Ready,
    Travel {
        member: String,
        regroup: bool,
    },
    Arrived(String),
    Regroup,
    DeclineRegroup,
    Chat(ChatText),
    WorldIntent {
        member: String,
        intent: Intent,
    },
    WorldState {
        member: String,
        epoch: u32,
        frame: WorldFrame,
    },
    HordeIntent {
        member: String,
        intent: super::horde::Intent,
    },
    HuntUse {
        member: String,
        intent: prop_hunt::Intent,
        pose: Pose,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::game) enum EndReason {
    LocalLeave,
    PeerLeft,
}

impl Command {
    const fn is_world_bulk(&self) -> bool {
        matches!(
            self,
            Self::WorldIntent {
                member: _,
                intent: Intent::Motion {
                    slot: _,
                    version: _,
                    body: _,
                    released: false
                }
            }
        ) || matches!(
            self,
            Self::WorldState {
                member: _,
                epoch: _,
                frame,
            } if frame.is_bulk()
        )
    }
}

pub(in crate::game) enum SessionEvent {
    LobbyJoined(PlayerName),
    Vote(usize, Instant),
    Ballot(Arc<[lobby::Choice]>),
    Lobby(lobby::Snapshot),
    Consent(PackageOffer),
    Verifying,
    Package(Box<ReadyPackage>),
    Connected(Peer),
    Chat(ChatText),
    Regroup(Option<String>),
    WorldIntent {
        member: String,
        epoch: u32,
        intent: Intent,
    },
    WorldState {
        member: String,
        epoch: u32,
        frame: WorldFrame,
    },
    WorldEntered {
        member: String,
        epoch: u32,
    },
    WorldDeparted {
        member: String,
        epoch: u32,
    },
    HordeIntent {
        member: String,
        epoch: u32,
        intent: super::horde::Intent,
    },
    HuntUse {
        member: String,
        epoch: u32,
        intent: prop_hunt::Intent,
        pose: PeerPose,
    },
    Ended(Result<EndReason, String>),
}

pub(in crate::game) struct Session {
    role: Role,
    commands: mpsc::SyncSender<Command>,
    world_commands: mpsc::SyncSender<Command>,
    events: mpsc::Receiver<SessionEvent>,
    world_events: mpsc::Receiver<SessionEvent>,
    pending_events: Arc<Mutex<PendingEvents>>,
    outcome: Arc<Mutex<Option<Result<EndReason, String>>>>,
    poses: Arc<active::Poses>,
    waves: Arc<Mailbox>,
    horde_scenes: Arc<Scenes<Scene>>,
    hunt_scenes: Arc<Scenes<prop_hunt::Snapshot>>,
    level_scenes: Arc<Scenes<LevelScene>>,
    cancelled: Arc<AtomicBool>,
    leave_requested: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
    stopping: bool,
}

impl Session {
    pub(super) fn host(
        incoming: Incoming,
        name: PlayerName,
        colour: PlayerColour,
        target: Target,
    ) -> Result<Self, String> {
        Self::spawn(Role::Host, move |worker| {
            worker.host(incoming, &name, colour, target)
        })
    }

    pub(super) fn guest(
        game: LocalGame,
        name: PlayerName,
        colour: PlayerColour,
        location: InstallLocation,
    ) -> Result<Self, String> {
        if !game.joinable() {
            return Err("That local game cannot be joined right now.".into());
        }
        Self::spawn(Role::Guest, move |worker| {
            worker.guest(&game, &name, colour, &location.open()?)
        })
    }

    fn spawn(
        role: Role,
        run: impl FnOnce(&Worker) -> Result<EndReason, String> + Send + 'static,
    ) -> Result<Self, String> {
        let (commands, requests) = mpsc::sync_channel(8);
        let (world_commands, world_requests) = mpsc::sync_channel(8);
        let (updates, events) = mpsc::sync_channel(RELIABLE_EVENTS);
        let (world_updates, world_events) = mpsc::sync_channel(WORLD_EVENTS);
        let cancelled = Arc::new(AtomicBool::new(false));
        let leave_requested = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        let poses = Arc::new(active::Poses::default());
        let waves = Arc::new(Mailbox::default());
        let horde_scenes = Arc::new(Scenes::default());
        let hunt_scenes = Arc::new(Scenes::default());
        let level_scenes = Arc::new(Scenes::default());
        let outcome = Arc::new(Mutex::new(None));
        let pending_events = Arc::new(Mutex::new(PendingEvents::default()));
        let worker = Worker {
            cancelled: Arc::clone(&cancelled),
            leave_requested: Arc::clone(&leave_requested),
            progress: Arc::clone(&progress),
            poses: Arc::clone(&poses),
            waves: Arc::clone(&waves),
            horde_scenes: Arc::clone(&horde_scenes),
            hunt_scenes: Arc::clone(&hunt_scenes),
            level_scenes: Arc::clone(&level_scenes),
            updates,
            world_updates,
            pending_events: Arc::clone(&pending_events),
            requests,
            world_requests,
        };
        let result_slot = Arc::clone(&outcome);
        let thread = thread::Builder::new()
            .name("places-lan".into())
            .spawn(move || {
                let _budget = resources::enter(Some(resources::DecodeBudget::new(Arc::clone(
                    &worker.cancelled,
                ))));
                let result = run(&worker);
                if let Ok(mut slot) = result_slot.lock() {
                    *slot = Some(result);
                }
            })
            .map_err(|error| format!("Could not start local multiplayer: {error}"))?;
        Ok(Self {
            role,
            commands,
            world_commands,
            events,
            world_events,
            pending_events,
            outcome,
            poses,
            waves,
            horde_scenes,
            hunt_scenes,
            level_scenes,
            cancelled,
            leave_requested,
            progress,
            thread: Some(thread),
            stopping: false,
        })
    }

    pub(in crate::game) fn poll(&self) -> Option<SessionEvent> {
        let reliable_closed = match self.events.try_recv() {
            Ok(event) => return Some(event),
            Err(mpsc::TryRecvError::Empty) => false,
            Err(mpsc::TryRecvError::Disconnected) => true,
        };
        if reliable_closed
            && let Ok(mut pending) = self.pending_events.lock()
            && let Some((event, _)) = pending.reliable.pop_front()
        {
            return Some(event);
        }
        match self.world_events.try_recv() {
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Disconnected) if reliable_closed => self
                .pending_events
                .lock()
                .ok()
                .and_then(|mut pending| pending.world.pop_front())
                .map_or_else(|| Some(self.ended()), |(event, _)| Some(event)),
            Err(mpsc::TryRecvError::Disconnected | mpsc::TryRecvError::Empty) => None,
        }
    }

    fn ended(&self) -> SessionEvent {
        let result = self.outcome.lock().ok().and_then(|mut slot| slot.take());
        SessionEvent::Ended(
            result.unwrap_or_else(|| Err("The local multiplayer worker stopped".into())),
        )
    }

    pub(in crate::game) fn share_pose(&self, member: &str, pose: Pose, reset: u64) {
        self.poses.share(member, pose, reset);
    }

    pub(in crate::game) fn share_wave(&self, member: &str, reset: u64) {
        if !self.stopping {
            self.waves.request(member, reset, Instant::now());
        }
    }

    pub(in crate::game) fn set_wave_receiving(&self, allowed: bool) {
        self.waves.set_receiving(allowed && !self.stopping);
    }

    pub(in crate::game) fn take_peer_wave(&self, member: &str, reset: u64) -> Option<PeerWave> {
        if self.stopping {
            return None;
        }
        self.waves.take_received(member, reset, Instant::now())
    }

    pub(in crate::game) fn share_horde(&self, member: String, epoch: u32, scene: Scene) -> bool {
        if self.role != Role::Host || self.stopping {
            return false;
        }
        let Ok(mut slot) = self.horde_scenes.outgoing.lock() else {
            return false;
        };
        *slot = Some(SceneUpdate {
            member,
            epoch,
            host_epoch: 0,
            scene: Box::new(scene),
        });
        true
    }

    pub(in crate::game) fn take_peer_horde(&self) -> Option<(String, u32, Scene)> {
        let SceneUpdate {
            member,
            epoch,
            host_epoch: _,
            scene,
        } = self.horde_scenes.incoming.lock().ok()?.take()?;
        Some((member, epoch, *scene))
    }

    pub(in crate::game) fn share_hunt(
        &self,
        member: &str,
        epoch: u32,
        snapshot: prop_hunt::Snapshot,
    ) {
        if self.role == Role::Host
            && !self.stopping
            && let Ok(mut slot) = self.hunt_scenes.outgoing.lock()
        {
            *slot = Some(SceneUpdate {
                member: member.into(),
                epoch,
                host_epoch: 0,
                scene: Box::new(snapshot),
            });
        }
    }

    pub(in crate::game) fn take_hunt(&self) -> Option<(String, u32, u32, prop_hunt::Snapshot)> {
        if self.stopping {
            return None;
        }
        let SceneUpdate {
            member,
            epoch,
            host_epoch,
            scene,
        } = self.hunt_scenes.incoming.lock().ok()?.take()?;
        Some((member, epoch, host_epoch, *scene))
    }

    pub(in crate::game) fn share_scene(&self, member: String, epoch: u32, scene: LevelScene) {
        if self.role == Role::Host
            && !self.stopping
            && let Ok(mut slot) = self.level_scenes.outgoing.lock()
        {
            *slot = Some(SceneUpdate {
                member,
                epoch,
                host_epoch: 0,
                scene: Box::new(scene),
            });
        }
    }

    pub(in crate::game) fn take_peer_scene(&self) -> Option<(String, u32, u32, Box<LevelScene>)> {
        if self.stopping {
            return None;
        }
        let SceneUpdate {
            member,
            epoch,
            host_epoch,
            scene,
        } = self.level_scenes.incoming.lock().ok()?.take()?;
        Some((member, epoch, host_epoch, scene))
    }

    pub(in crate::game) fn peer_pose(&self, member: &str) -> Option<PeerPose> {
        self.poses.peer(member)
    }

    pub(in crate::game) fn peer_pose_for_action(
        &self,
        member: &str,
        epoch: u32,
        aim: super::shared_world::Aim,
    ) -> Option<PeerPose> {
        self.poses.peer_for_action(member, epoch, aim)
    }

    pub(in crate::game) fn peer_visit(&self) -> Option<PeerVisit> {
        self.poses.visit.lock().ok()?.clone()
    }

    pub(in crate::game) const fn role(&self) -> Role {
        self.role
    }

    pub(in crate::game) fn identity(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    pub(in crate::game) const fn stopping(&self) -> bool {
        self.stopping
    }

    pub(in crate::game) fn bytes_received(&self) -> u64 {
        self.progress.load(Ordering::Acquire)
    }

    pub(in crate::game) fn has_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }

    pub(in crate::game) fn request(&self, command: Command) -> Result<(), String> {
        if matches!(
            command,
            Command::Travel {
                member: _,
                regroup: _
            }
        ) {
            self.waves.depart();
        }
        let sender = if command.is_world_bulk() {
            &self.world_commands
        } else {
            &self.commands
        };
        sender
            .try_send(command)
            .map_err(|error| format!("Could not signal the multiplayer session: {error}"))
    }

    pub(in crate::game) fn stop(&mut self, graceful: bool) {
        self.stopping = true;
        self.waves.depart();
        if graceful {
            self.leave_requested.store(true, Ordering::Release);
        } else {
            self.cancelled.store(true, Ordering::Release);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take()
            && thread.is_finished()
        {
            drop(thread.join());
        }
    }
}

struct Worker {
    cancelled: Arc<AtomicBool>,
    leave_requested: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    poses: Arc<active::Poses>,
    waves: Arc<Mailbox>,
    horde_scenes: Arc<Scenes<Scene>>,
    hunt_scenes: Arc<Scenes<prop_hunt::Snapshot>>,
    level_scenes: Arc<Scenes<LevelScene>>,
    updates: mpsc::SyncSender<SessionEvent>,
    world_updates: mpsc::SyncSender<SessionEvent>,
    pending_events: Arc<Mutex<PendingEvents>>,
    requests: mpsc::Receiver<Command>,
    world_requests: mpsc::Receiver<Command>,
}

#[derive(Default)]
struct PendingEvents {
    reliable: VecDeque<(SessionEvent, Instant)>,
    world: VecDeque<(SessionEvent, Instant)>,
}

impl Worker {
    fn emit(&self, event: SessionEvent) -> Result<(), String> {
        let world = matches!(
            event,
            SessionEvent::WorldState {
                member: _,
                epoch: _,
                frame: _
            }
        );
        let Ok(mut pending) = self.pending_events.lock() else {
            return Err("The local multiplayer event queue is unavailable".into());
        };
        let queue = if world {
            &mut pending.world
        } else {
            &mut pending.reliable
        };
        if queue.len() >= PENDING_EVENTS {
            return Err("The local multiplayer event queue is full".into());
        }
        if queue.is_empty() {
            let sender = if world {
                &self.world_updates
            } else {
                &self.updates
            };
            match sender.try_send(event) {
                Ok(()) => return Ok(()),
                Err(mpsc::TrySendError::Full(pending_event)) => {
                    queue.push_back((pending_event, Instant::now()));
                    return Ok(());
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err("The local game stopped receiving multiplayer events".into());
                }
            }
        }
        queue.push_back((event, Instant::now()));
        Ok(())
    }

    fn flush_events(&self) -> Result<(), String> {
        let Ok(mut pending) = self.pending_events.lock() else {
            return Err("The local multiplayer event queue is unavailable".into());
        };
        Self::flush_queue(&self.updates, &mut pending.reliable)?;
        Self::flush_queue(&self.world_updates, &mut pending.world)
    }

    fn flush_queue(
        sender: &mpsc::SyncSender<SessionEvent>,
        queue: &mut VecDeque<(SessionEvent, Instant)>,
    ) -> Result<(), String> {
        loop {
            let Some((pending_event, since)) = queue.pop_front() else {
                return Ok(());
            };
            match sender.try_send(pending_event) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(returned)) => {
                    queue.push_front((returned, since));
                    if since.elapsed() >= EVENT_STALL_TIMEOUT {
                        return Err("The game stopped accepting multiplayer events".into());
                    }
                    return Ok(());
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err("The local game stopped receiving multiplayer events".into());
                }
            }
        }
    }

    fn host(
        &self,
        incoming: Incoming,
        name: &PlayerName,
        colour: PlayerColour,
        target: Target,
    ) -> Result<EndReason, String> {
        let (stream, admission) = incoming.into_parts();
        let mut connection = Connection::new(stream, &self.cancelled, Role::Host, "handshake")
            .map_err(|error| error.to_string())?;
        let Control::Hello {
            version: VERSION,
            invitation,
            name: peer_name,
            preferred_colour,
        } = connection.wait_control(HELLO_TIMEOUT)?
        else {
            return Err("Incompatible local multiplayer session".into());
        };
        if !admission.claim(invitation) {
            connection.send(&Control::InvitationExpired)?;
            return Err("The multiplayer invitation expired".into());
        }
        let peer = PlayerName::parse(&peer_name).ok_or("The guest provided an invalid name")?;
        let preferred =
            PlayerColour::parse(&preferred_colour).ok_or("The guest provided an invalid colour")?;
        let colours = Colours::choose(colour, preferred);
        let map = match target {
            Target::Map(source) => source,
            Target::Lobby(choices) => {
                let Some(source) = self.host_lobby(&mut connection, &choices, peer.clone())? else {
                    return Ok(EndReason::PeerLeft);
                };
                source
            }
        };
        connection.set_phase("offer");
        let (package, mut file) = match package::host_offer(&map) {
            Ok(offer) => offer,
            Err(error) => {
                connection.send(&Control::PackageUnavailable)?;
                return Err(error);
            }
        };
        connection.send(&Control::Offer {
            version: VERSION,
            package: package.clone(),
        })?;
        connection.set_phase("consent");
        if !Self::host_prepare_guest(&mut connection, &package, &mut file)? {
            return Ok(EndReason::PeerLeft);
        }
        connection.set_phase("preparation");
        let received = connection.wait_control(PREPARE_TIMEOUT)?;
        if matches!(received, Control::Leave) {
            return Ok(EndReason::PeerLeft);
        }
        if !matches!(received, Control::Ready { digest, member } if digest == package.digest && member == package.member)
        {
            return Err("The guest did not confirm the offered package and map".into());
        }
        connection.send(&Control::Joined {
            name: name.as_str().into(),
            host_colour: colours.host.hex(),
            guest_colour: colours.guest.hex(),
        })?;
        self.emit(SessionEvent::Connected(Peer {
            name: peer,
            local_colour: colours.host,
            remote_colour: colours.guest,
            source: map.clone(),
        }))?;
        connection.set_phase("gameplay");
        self.active(&mut connection, Role::Host, &map, invitation)
    }

    fn host_prepare_guest(
        connection: &mut Connection<'_>,
        package: &PackageOffer,
        file: &mut std::fs::File,
    ) -> Result<bool, String> {
        let response = connection.wait_control(HOST_CONSENT_TIMEOUT)?;
        let preparing = if matches!(response, Control::Download) {
            connection.set_phase("transfer");
            package::send_package(connection, file, package.bytes)?;
            connection.set_phase("preparation");
            connection.wait_control(PREPARE_TIMEOUT)?
        } else {
            response
        };
        if matches!(preparing, Control::Leave) {
            return Ok(false);
        }
        if !matches!(preparing, Control::Preparing) {
            return Err("The guest did not choose a package preparation action".into());
        }
        Ok(true)
    }

    fn guest(
        &self,
        game: &LocalGame,
        name: &PlayerName,
        colour: PlayerColour,
        levels: &InstallRoot,
    ) -> Result<EndReason, String> {
        let stream = TcpStream::connect_timeout(&SocketAddr::V4(game.endpoint), CONNECT_TIMEOUT)
            .map_err(|error| {
                format!(
                    "Could not reach the local host: {error}. Search again to refresh the list."
                )
            })?;
        let mut connection = Connection::new(stream, &self.cancelled, Role::Guest, "handshake")
            .map_err(|error| error.to_string())?;
        let invitation = game.invitation.ok_or("The LAN invitation is missing")?;
        connection.send(&Control::Hello {
            version: VERSION,
            invitation,
            name: name.as_str().into(),
            preferred_colour: colour.hex(),
        })?;
        connection.set_phase("offer");
        let first = connection.wait_control(OFFER_TIMEOUT).map_err(|error| {
            format!("Could not join the local host: {error}. Search again for available games.")
        })?;
        let (response, winner) = if let Control::Ballot { choices } = first {
            let Some((next, choice)) = self.guest_lobby(&mut connection, choices)? else {
                return Ok(EndReason::PeerLeft);
            };
            (next, Some(choice))
        } else {
            (first, None)
        };
        if matches!(response, Control::Leave) {
            return Ok(EndReason::PeerLeft);
        }
        if matches!(response, Control::InvitationExpired) {
            return Err("The invitation expired. Search again and select the host.".into());
        }
        if matches!(response, Control::PackageUnavailable) {
            return Err("The host's current map package is unavailable".into());
        }
        let Control::Offer {
            version: VERSION,
            package: mut offer,
        } = response
        else {
            return Err("Incompatible response from the local host".into());
        };
        offer.validate()?;
        if winner.is_some_and(|choice| choice.member != offer.member || choice.title != offer.title)
        {
            return Err("The offered map does not match the lobby winner".into());
        }
        connection.set_phase("lookup");
        let started = Instant::now();
        let Some(package) = self.guest_package(&mut connection, &offer, levels)? else {
            return Ok(EndReason::LocalLeave);
        };
        let map = package.source.clone();
        let _temporary_archive = package.temporary.clone();
        let _archive = map.revision.hold(&map.entry.path, &map.entry.id)?;
        connection.set_phase("preparation");
        connection.send(&Control::Preparing)?;
        let preparing = Instant::now();
        crate::engine::logging::info(format!(
            "[multiplayer] role=Guest phase=preparation package_ready_ms={} bytes={}",
            started.elapsed().as_millis(),
            offer.bytes
        ));
        crate::engine::perf::workload::report("join", 0);
        self.emit(SessionEvent::Package(Box::new(package)))?;
        match self.wait_command(&mut connection, PREPARE_TIMEOUT)? {
            Some(Command::Ready) => {}
            None => return Ok(EndReason::LocalLeave),
            Some(_) => return Err("The multiplayer map was not prepared".into()),
        }
        connection.send(&Control::Ready {
            digest: offer.digest,
            member: offer.member,
        })?;
        crate::engine::logging::info(format!(
            "[multiplayer] role=Guest phase=preparation ready_ms={}",
            preparing.elapsed().as_millis()
        ));
        connection.set_phase("handshake");
        let mut timing = crate::engine::perf::loading::StageTimer::new("shared-join");
        self.emit(SessionEvent::Connected(read_host_profile(
            &mut connection,
            &map,
        )?))?;
        connection.set_phase("gameplay");
        timing.step("host-response");
        self.active(&mut connection, Role::Guest, &map, invitation)
    }

    fn guest_package(
        &self,
        connection: &mut Connection<'_>,
        offer: &PackageOffer,
        levels: &InstallRoot,
    ) -> Result<Option<ReadyPackage>, String> {
        let mut timing = crate::engine::perf::loading::StageTimer::new("shared-join");
        let local = package::find_local(offer, levels)?;
        timing.step("local-lookup");
        if let Some(package) = local.ready {
            crate::engine::logging::info(format!(
                "[multiplayer] role=Guest phase=lookup reused={} sha256={}",
                offer.bytes,
                crate::engine::package::hash::digest_hex(&offer.digest)
            ));
            return Ok(Some(package));
        }
        self.emit(SessionEvent::Consent(offer.clone()))?;
        connection.set_phase("consent");
        let retention = match self.wait_command(connection, CONSENT_TIMEOUT)? {
            Some(Command::Download(retention)) => retention,
            None => return Ok(None),
            Some(_) => return Err("The multiplayer download was not confirmed".into()),
        };
        timing.step("consent");
        if retention == DownloadRetention::Keep
            && let Some(error) = local.retained_error
        {
            return Err(format!(
                "Could not keep the multiplayer map. {error} Turn off Keep downloaded maps in Multiplayer settings and rejoin for a session-only copy."
            ));
        }
        resources::checkpoint()?;
        connection.set_phase("transfer");
        connection.send(&Control::Download)?;
        package::receive_package(connection, offer, levels, &self.progress, retention, || {
            self.emit(SessionEvent::Verifying)
        })
        .map(Some)
    }

    fn wait_command(
        &self,
        connection: &mut Connection<'_>,
        timeout: Duration,
    ) -> Result<Option<Command>, String> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or("The multiplayer join deadline overflowed")?;
        loop {
            if self.leave_requested.load(Ordering::Acquire) {
                connection.send(&Control::Leave)?;
                return Ok(None);
            }
            if Instant::now() >= deadline {
                return Err("The local multiplayer join timed out".into());
            }
            self.flush_events()?;
            connection.check_waiting_peer()?;
            // Consent and Ready are local commands. Wake on those commands
            // while bounding the delay to observe peer closure or Leave.
            match self
                .requests
                .recv_timeout(connection.command_wait(deadline))
            {
                // An input queued before the menu received the final tally cannot
                // act as download consent or as confirmation of world readiness.
                Ok(Command::Vote(_)) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Ok(action) => {
                    connection.check_waiting_peer()?;
                    if self.leave_requested.load(Ordering::Acquire) {
                        connection.send(&Control::Leave)?;
                        return Ok(None);
                    }
                    if Instant::now() >= deadline {
                        return Err("The local multiplayer join timed out".into());
                    }
                    return Ok(Some(action));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }
}

fn read_host_profile(connection: &mut Connection<'_>, map: &SourceMap) -> Result<Peer, String> {
    let Control::Joined {
        name,
        host_colour,
        guest_colour,
    } = connection.wait_control(HELLO_TIMEOUT)?
    else {
        return Err("The host did not complete the join".into());
    };
    let peer = Peer {
        name: PlayerName::parse(&name).ok_or("The host provided an invalid name")?,
        local_colour: PlayerColour::parse(&guest_colour)
            .ok_or("The host provided an invalid guest colour")?,
        remote_colour: PlayerColour::parse(&host_colour)
            .ok_or("The host provided an invalid host colour")?,
        source: map.clone(),
    };
    if peer.local_colour == peer.remote_colour {
        return Err("The host assigned the same multiplayer colour to both players".into());
    }
    Ok(peer)
}
