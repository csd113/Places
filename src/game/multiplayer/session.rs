//! Cancellable, single-peer LAN session and join handshake.

use super::PlayerName;
use super::discovery::Incoming;
use super::horde::Scene;
use super::package::{self, DownloadRetention, ReadyPackage, SourceMap};
use super::play::{ChatText, Colours, Peer, PeerPose, PeerVisit, Pose};
use super::protocol::LocalGame;
use super::scene::{LevelScene, SceneUpdate, Scenes};
use super::shared_world::{Intent, MemberWorld, WorldFrame};
use super::transport::{Connection, Control, PackageOffer, VERSION};
use super::wave::{Mailbox, PeerWave};
use crate::engine::{
    package::archive::{InstallLocation, InstallRoot},
    resources,
};
use crate::game::player_colour::PlayerColour;
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
const HELLO_TIMEOUT: Duration = Duration::from_secs(6);
const OFFER_TIMEOUT: Duration = Duration::from_secs(45);
const CONSENT_TIMEOUT: Duration = Duration::from_secs(120);
const PREPARE_TIMEOUT: Duration = Duration::from_secs(180);
#[path = "active.rs"]
mod active;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::game) enum Role {
    Host,
    Guest,
}

#[derive(PartialEq)]
pub(in crate::game) enum Command {
    Download(DownloadRetention),
    Ready,
    Leave,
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
            } if frame.is_snapshot_or_delta()
        )
    }
}

pub(in crate::game) enum SessionEvent {
    Consent(PackageOffer),
    Verifying,
    Package(Box<ReadyPackage>),
    Connected(Peer),
    Chat(ChatText),
    Regroup(Option<String>),
    WorldIntent {
        member: String,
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
        layout: Option<Box<MemberWorld>>,
        sight: Arc<super::sight::MemberSight>,
    },
    WorldDeparted,
    HordeIntent {
        member: String,
        intent: super::horde::Intent,
    },
    Ended(Result<EndReason, String>),
}

pub(in crate::game) struct Session {
    role: Role,
    commands: mpsc::SyncSender<Command>,
    world_commands: mpsc::SyncSender<Command>,
    events: mpsc::Receiver<SessionEvent>,
    outcome: Arc<Mutex<Option<Result<EndReason, String>>>>,
    poses: Arc<active::Poses>,
    waves: Arc<Mailbox>,
    horde_scenes: Arc<Scenes<Scene>>,
    level_scenes: Arc<Scenes<LevelScene>>,
    cancelled: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    thread: JoinHandle<()>,
    stopping: bool,
}

impl Session {
    pub(super) fn host(
        incoming: Incoming,
        name: PlayerName,
        colour: PlayerColour,
        map: SourceMap,
    ) -> Result<Self, String> {
        Self::spawn(Role::Host, move |worker| {
            worker.host(&incoming, &name, colour, &map)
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
        let (updates, events) = mpsc::sync_channel(16);
        let cancelled = Arc::new(AtomicBool::new(false));
        let progress = Arc::new(AtomicU64::new(0));
        let poses = Arc::new(active::Poses::default());
        let waves = Arc::new(Mailbox::default());
        let horde_scenes = Arc::new(Scenes::default());
        let level_scenes = Arc::new(Scenes::default());
        let outcome = Arc::new(Mutex::new(None));
        let worker = Worker {
            cancelled: Arc::clone(&cancelled),
            progress: Arc::clone(&progress),
            poses: Arc::clone(&poses),
            waves: Arc::clone(&waves),
            horde_scenes: Arc::clone(&horde_scenes),
            level_scenes: Arc::clone(&level_scenes),
            updates,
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
            outcome,
            poses,
            waves,
            horde_scenes,
            level_scenes,
            cancelled,
            progress,
            thread,
            stopping: false,
        })
    }

    pub(in crate::game) fn poll(&self) -> Option<SessionEvent> {
        match self.events.try_recv() {
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                let result = self.outcome.lock().ok().and_then(|mut slot| slot.take());
                Some(SessionEvent::Ended(result.unwrap_or_else(|| {
                    Err("The local multiplayer worker stopped".into())
                })))
            }
        }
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
            scene: Box::new(scene),
        });
        true
    }

    pub(in crate::game) fn take_peer_horde(&self) -> Option<(String, u32, Scene)> {
        let SceneUpdate {
            member,
            epoch,
            scene,
        } = self.horde_scenes.incoming.lock().ok()?.take()?;
        Some((member, epoch, *scene))
    }

    pub(in crate::game) fn share_scene(&self, member: String, epoch: u32, scene: LevelScene) {
        if self.role == Role::Host
            && !self.stopping
            && let Ok(mut slot) = self.level_scenes.outgoing.lock()
        {
            *slot = Some(SceneUpdate {
                member,
                epoch,
                scene: Box::new(scene),
            });
        }
    }

    pub(in crate::game) fn take_peer_scene(&self) -> Option<(String, u32, Box<LevelScene>)> {
        if self.stopping {
            return None;
        }
        let SceneUpdate {
            member,
            epoch,
            scene,
        } = self.level_scenes.incoming.lock().ok()?.take()?;
        Some((member, epoch, scene))
    }

    pub(in crate::game) fn peer_pose(&self, member: &str) -> Option<PeerPose> {
        self.poses.peer(member)
    }

    pub(in crate::game) fn peer_visit(&self) -> Option<PeerVisit> {
        self.poses.visit.lock().ok()?.clone()
    }

    pub(in crate::game) const fn role(&self) -> Role {
        self.role
    }

    pub(in crate::game) const fn stopping(&self) -> bool {
        self.stopping
    }

    pub(in crate::game) fn bytes_received(&self) -> u64 {
        self.progress.load(Ordering::Acquire)
    }

    pub(in crate::game) fn has_finished(&self) -> bool {
        self.thread.is_finished()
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
        if !graceful || self.request(Command::Leave).is_err() {
            self.cancelled.store(true, Ordering::Release);
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

struct Worker {
    cancelled: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    poses: Arc<active::Poses>,
    waves: Arc<Mailbox>,
    horde_scenes: Arc<Scenes<Scene>>,
    level_scenes: Arc<Scenes<LevelScene>>,
    updates: mpsc::SyncSender<SessionEvent>,
    requests: mpsc::Receiver<Command>,
    world_requests: mpsc::Receiver<Command>,
}

impl Worker {
    fn emit(&self, event: SessionEvent) -> Result<(), String> {
        self.updates
            .try_send(event)
            .map_err(|error| error.to_string())
    }

    fn host(
        &self,
        incoming: &Incoming,
        name: &PlayerName,
        colour: PlayerColour,
        map: &SourceMap,
    ) -> Result<EndReason, String> {
        let stream = incoming.stream().map_err(|error| error.to_string())?;
        let mut connection =
            Connection::new(stream, &self.cancelled).map_err(|error| error.to_string())?;
        let Control::Hello {
            version: VERSION,
            invitation,
            name: peer_name,
            preferred_colour,
        } = connection.wait_control(HELLO_TIMEOUT)?
        else {
            return Err("Incompatible local multiplayer session".into());
        };
        if !incoming.claim(invitation) {
            connection.send(&Control::InvitationExpired)?;
            return Err("The multiplayer invitation expired".into());
        }
        let peer = PlayerName::parse(&peer_name).ok_or("The guest provided an invalid name")?;
        let preferred =
            PlayerColour::parse(&preferred_colour).ok_or("The guest provided an invalid colour")?;
        let colours = Colours::choose(colour, preferred);
        let (package, mut file) = match package::host_offer(map) {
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
        if !Self::host_prepare_guest(&mut connection, &package, &mut file)? {
            return Ok(EndReason::PeerLeft);
        }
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
        self.active(&mut connection, Role::Host, map, invitation)
    }

    fn host_prepare_guest(
        connection: &mut Connection<'_>,
        package: &PackageOffer,
        file: &mut std::fs::File,
    ) -> Result<bool, String> {
        let response = connection.wait_control(CONSENT_TIMEOUT)?;
        let preparing = if matches!(response, Control::Download) {
            package::send_package(connection, file, package.bytes)?;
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
        let mut connection =
            Connection::new(stream, &self.cancelled).map_err(|error| error.to_string())?;
        let invitation = game.invitation.ok_or("The LAN invitation is missing")?;
        connection.send(&Control::Hello {
            version: VERSION,
            invitation,
            name: name.as_str().into(),
            preferred_colour: colour.hex(),
        })?;
        let response = connection.wait_control(OFFER_TIMEOUT).map_err(|error| {
            format!("Could not join the local host: {error}. Search again for available games.")
        })?;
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
        let package = self.guest_package(&mut connection, &offer, levels)?;
        let map = package.source.clone();
        let _temporary_archive = package.temporary.clone();
        let _archive = map.revision.hold(&map.entry.path, &map.entry.id)?;
        connection.send(&Control::Preparing)?;
        self.emit(SessionEvent::Package(Box::new(package)))?;
        if self.wait_command(&mut connection, PREPARE_TIMEOUT)? != Command::Ready {
            return Err("The multiplayer map was not prepared".into());
        }
        connection.send(&Control::Ready {
            digest: offer.digest,
            member: offer.member,
        })?;
        self.emit(SessionEvent::Connected(read_host_profile(
            &mut connection,
            &map,
        )?))?;
        self.active(&mut connection, Role::Guest, &map, invitation)
    }

    fn guest_package(
        &self,
        connection: &mut Connection<'_>,
        offer: &PackageOffer,
        levels: &InstallRoot,
    ) -> Result<ReadyPackage, String> {
        let local = package::find_local(offer, levels)?;
        if let Some(package) = local.ready {
            return Ok(package);
        }
        self.emit(SessionEvent::Consent(offer.clone()))?;
        let Command::Download(retention) = self.wait_command(connection, CONSENT_TIMEOUT)? else {
            return Err("The multiplayer download was not confirmed".into());
        };
        if retention == DownloadRetention::Keep
            && let Some(error) = local.retained_error
        {
            return Err(format!("Could not keep the multiplayer map. {error}"));
        }
        resources::checkpoint()?;
        connection.send(&Control::Download)?;
        package::receive_package(connection, offer, levels, &self.progress, retention, || {
            self.emit(SessionEvent::Verifying)
        })
    }

    fn wait_command(
        &self,
        connection: &mut Connection<'_>,
        timeout: Duration,
    ) -> Result<Command, String> {
        let started = Instant::now();
        while started.elapsed() < timeout {
            let command = self.requests.try_recv().ok();
            if command == Some(Command::Leave) {
                connection.send(&Control::Leave)?;
                return Err("Local multiplayer cancelled".into());
            }
            if let Some(action) = command {
                return Ok(action);
            }
            if connection.poll_control()?.is_some() {
                return Err(
                    "The other player changed or closed the join before it was ready".into(),
                );
            }
        }
        Err("The local multiplayer join timed out".into())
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
