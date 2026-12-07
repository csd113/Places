//! Reliable gameplay controls and replaceable poses on the active LAN link.

use super::super::horde::{Intent as HordeIntent, Scene};
use super::super::play::{ChatText, PeerPose, PeerVisit, Pose, RegroupGrant, Visit};
use super::super::protocol::Invitation;
use super::super::scene::{LevelScene, SceneUpdate};
use super::super::shared_world::{Intent, MemberWorld, WorldPacket};
use super::super::sight::MemberSight;
use super::super::transport::PlayMessage;
use super::super::wave::{Actor, Clock, Visits, Wave};
use super::{Command, Connection, Control, EndReason, Role, SessionEvent, SourceMap, Worker};
use crate::engine::entities::SharedLighting;
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const HEARTBEAT: Duration = Duration::from_secs(2);
const IDLE_TIMEOUT: Duration = Duration::from_secs(12);
const POSE_INTERVAL: Duration = Duration::from_millis(33);
const SCENE_INTERVAL: Duration = Duration::from_millis(50);
const WORLD_INTERVAL: Duration = Duration::from_millis(30);

#[derive(Default)]
pub(super) struct Poses {
    local: Mutex<Option<LocalPose>>,
    peer: Mutex<Option<PeerPose>>,
    pub(super) visit: Mutex<Option<PeerVisit>>,
}

struct LocalPose {
    member: String,
    pose: Pose,
    reset: u64,
}

impl Poses {
    pub(super) fn share(&self, member: &str, pose: Pose, reset: u64) {
        if let Ok(mut slot) = self.local.lock() {
            if let Some(last) = slot.as_mut() {
                if last.member != member {
                    member.clone_into(&mut last.member);
                }
                last.pose = pose;
                last.reset = reset;
            } else {
                *slot = Some(LocalPose {
                    member: member.into(),
                    pose,
                    reset,
                });
            }
        }
    }

    pub(super) fn peer(&self, member: &str) -> Option<PeerPose> {
        self.peer
            .lock()
            .ok()?
            .as_ref()
            .filter(|pose| pose.member == member)
            .cloned()
    }

    fn set_visit(&self, visit: PeerVisit) {
        if let Ok(mut slot) = self.visit.lock() {
            *slot = Some(visit);
        }
    }

    fn clear_local(&self) {
        if let Ok(mut slot) = self.local.lock() {
            *slot = None;
        }
    }

    fn replace_peer(&self, pose: Option<PeerPose>) {
        if let Ok(mut slot) = self.peer.lock() {
            *slot = pose;
        }
    }
}

impl Worker {
    pub(super) fn active(
        &self,
        connection: &mut Connection<'_>,
        role: Role,
        package: &SourceMap,
        invitation: Invitation,
    ) -> Result<EndReason, String> {
        let mut game = ActiveGame::new(role, package, invitation);
        game.reset_waves(self, false);
        self.poses.set_visit(PeerVisit::Settled {
            member: package.entry.id.clone(),
            title: game.peer_title.clone(),
        });
        connection.use_gameplay_poll()?;
        if role == Role::Host {
            game.peer_world_entered(self)?;
        }
        let mut contact = Instant::now();
        let mut ping = contact;
        while contact.elapsed() < IDLE_TIMEOUT {
            if !game.send(self, connection)? {
                return Ok(EndReason::LocalLeave);
            }
            if ping.elapsed() >= HEARTBEAT {
                connection.send(&Control::Ping)?;
                ping = Instant::now();
            }
            if let Some(control) = connection.poll_play()? {
                contact = Instant::now();
                if !game.receive(self, connection, control)? {
                    return Ok(EndReason::PeerLeft);
                }
            }
        }
        Err("The other player stopped responding".into())
    }
}

struct ActiveGame<'a> {
    role: Role,
    package: &'a SourceMap,
    local: Visit,
    peer: Visit,
    peer_title: String,
    last_pose: Instant,
    wave_clock: Clock,
    last_world: Instant,
    last_scene: Instant,
    regroup: RegroupGrant,
    all_frames: Rate,
    chat_frames: Rate,
    travel_frames: Rate,
    world_controls: Rate,
    world_bulk: Rate,
    scene_frames: Rate,
    horde_frames: Rate,
    horde_intents: Rate,
    last_horde_intent: u64,
    member_layouts: BTreeSet<String>,
    sight_cache: VecDeque<(String, Arc<MemberSight>)>,
}

impl ActiveGame<'_> {
    fn new(role: Role, package: &SourceMap, invitation: Invitation) -> ActiveGame<'_> {
        let member = &package.entry.id;
        ActiveGame {
            role,
            package,
            local: Visit::new(member.clone()),
            peer: Visit::new(member.clone()),
            peer_title: super::super::protocol::map_display_name(&package.entry.name),
            last_pose: Instant::now(),
            wave_clock: Clock::new(invitation),
            last_world: Instant::now(),
            last_scene: Instant::now(),
            regroup: RegroupGrant::Idle,
            all_frames: Rate::new(96),
            chat_frames: Rate::new(5),
            travel_frames: Rate::new(8),
            world_controls: Rate::new(12),
            world_bulk: Rate::new(48),
            scene_frames: Rate::new(32),
            horde_frames: Rate::new(24),
            horde_intents: Rate::new(32),
            last_horde_intent: 0,
            member_layouts: BTreeSet::new(),
            sight_cache: VecDeque::new(),
        }
    }

    fn shared_visit(&self) -> Option<(&str, Visits)> {
        let member = self.local.settled()?;
        (self.peer.settled() == Some(member)).then_some((
            member,
            Visits {
                local: self.local.epoch(),
                peer: self.peer.epoch(),
            },
        ))
    }

    fn reset_waves(&mut self, worker: &Worker, local_arrival: bool) {
        self.wave_clock.clear_visit();
        let member = self.shared_visit().map(|(member, _)| member);
        worker.waves.set_member(member, local_arrival);
    }

    fn send(&mut self, worker: &Worker, connection: &mut Connection<'_>) -> Result<bool, String> {
        if let Ok(command) = worker.requests.try_recv() {
            if command == Command::Leave {
                connection.send(&Control::Leave)?;
                return Ok(false);
            }
            self.send_command(worker, connection, command)?;
        }
        if self.last_pose.elapsed() >= POSE_INTERVAL {
            let latest = worker
                .poses
                .local
                .lock()
                .ok()
                .and_then(|mut slot| slot.take());
            if let Some(LocalPose {
                member,
                pose,
                reset,
            }) = latest
                && self.local.settled() == Some(member.as_str())
                && pose.valid()
            {
                let now = Instant::now();
                let stamp = self.wave_clock.issue_pose(reset, now);
                let wave = self
                    .shared_visit()
                    .and_then(|(_, visits)| self.wave_clock.outgoing(visits, now))
                    .filter(|_| worker.waves.take_request(reset, now));
                connection.play(PlayMessage::Pose {
                    pose,
                    stamp,
                    reset,
                    wave,
                })?;
                self.last_pose = Instant::now();
            }
        }
        if self.last_world.elapsed() >= WORLD_INTERVAL
            && let Ok(command) = worker.world_requests.try_recv()
        {
            self.send_command(worker, connection, command)?;
            self.last_world = Instant::now();
        }
        if let Some(SceneUpdate {
            member,
            epoch,
            scene,
        }) = worker
            .horde_scenes
            .outgoing
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            && self.role == Role::Host
            && self.peer.epoch() == epoch
            && self.peer.settled() == Some(&member)
            && self.local.settled() == Some(&member)
        {
            connection.play(PlayMessage::Horde { epoch, scene })?;
        }

        if self.last_scene.elapsed() >= SCENE_INTERVAL
            && let Some(SceneUpdate {
                member,
                epoch,
                scene,
            }) = worker
                .level_scenes
                .outgoing
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            && self.role == Role::Host
            && self.peer.epoch() == epoch
            && self.peer.settled() == Some(&member)
            && self.local.settled() == Some(&member)
        {
            connection.play(PlayMessage::Scene {
                epoch,
                host_epoch: self.local.epoch(),
                scene,
            })?;
            self.last_scene = Instant::now();
        }
        Ok(true)
    }

    fn send_command(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        command: Command,
    ) -> Result<(), String> {
        let event = match command {
            Command::Chat(text) => PlayMessage::Chat {
                message: text.into_string(),
            },
            Command::Travel { member, regroup } => {
                worker.level_scenes.clear();
                if regroup {
                    self.accept_regroup(&member)?;
                }
                self.local.depart(self.package, member.clone(), regroup)?;
                worker.poses.clear_local();
                self.reset_waves(worker, false);
                PlayMessage::Travel { member, regroup }
            }
            Command::Arrived(member) => {
                let _changed = self.local.arrive(member.clone())?;
                worker.poses.clear_local();
                self.reset_waves(worker, true);
                PlayMessage::Arrived { member }
            }
            Command::Regroup if self.role == Role::Guest && self.regroup.request() => {
                PlayMessage::Regroup
            }
            Command::DeclineRegroup if self.role == Role::Guest && self.regroup.decline() => {
                PlayMessage::RegroupDeclined
            }
            Command::WorldIntent { member, intent }
                if self.role == Role::Guest && self.local.settled() == Some(member.as_str()) =>
            {
                PlayMessage::World {
                    packet: WorldPacket::Intent {
                        epoch: self.local.epoch(),
                        intent,
                    },
                }
            }
            Command::HordeIntent { member, intent }
                if self.role == Role::Guest
                    && self.local.settled() == Some(&member)
                    && self.peer.settled() == Some(&member) =>
            {
                PlayMessage::HordeIntent {
                    epoch: self.local.epoch(),
                    intent,
                }
            }
            Command::WorldState {
                member,
                epoch,
                frame,
            } if self.role == Role::Host
                && self.peer.settled() == Some(member.as_str())
                && self.peer.epoch() == epoch =>
            {
                PlayMessage::World {
                    packet: WorldPacket::State { epoch, frame },
                }
            }
            Command::Download(_)
            | Command::Ready
            | Command::Leave
            | Command::Regroup
            | Command::DeclineRegroup
            | Command::WorldIntent {
                member: _,
                intent: _,
            }
            | Command::HordeIntent {
                member: _,
                intent: _,
            }
            | Command::WorldState {
                member: _,
                epoch: _,
                frame: _,
            } => return Ok(()),
        };
        connection.play(event)
    }

    fn receive(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        control: Control,
    ) -> Result<bool, String> {
        if !matches!(
            control,
            Control::Play {
                event: PlayMessage::World { packet: _ } | PlayMessage::Horde { epoch: _, scene: _ }
            }
        ) {
            self.all_frames.accept()?;
        }
        match control {
            Control::Play { event } => self.receive_event(worker, connection, event)?,
            Control::Ping => connection.send(&Control::Pong)?,
            Control::Pong => {}
            Control::Leave => return Ok(false),
            Control::Hello {
                version: _,
                invitation: _,
                name: _,
                preferred_colour: _,
            }
            | Control::Offer {
                version: _,
                package: _,
            }
            | Control::InvitationExpired
            | Control::PackageUnavailable
            | Control::Download
            | Control::DownloadFinished
            | Control::Preparing
            | Control::Ready {
                digest: _,
                member: _,
            }
            | Control::Joined {
                name: _,
                host_colour: _,
                guest_colour: _,
            } => {
                return Err("Unexpected message in an active local multiplayer session".into());
            }
        }
        Ok(true)
    }

    fn receive_event(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        event: PlayMessage,
    ) -> Result<(), String> {
        match event {
            PlayMessage::Pose {
                pose,
                stamp,
                reset,
                wave,
            } => self.receive_pose(worker, pose, stamp, reset, wave)?,
            PlayMessage::Chat { message } => {
                self.chat_frames.accept()?;
                let text = ChatText::parse(&message).ok_or("Invalid multiplayer chat message")?;
                worker.emit(SessionEvent::Chat(text))?;
            }
            PlayMessage::Travel { member, regroup } => {
                self.travel_frames.accept()?;
                worker.level_scenes.clear();
                if regroup {
                    if self.role != Role::Host {
                        return Err("The guest cannot approve regrouping".into());
                    }
                    self.accept_regroup(&member)?;
                }
                worker.poses.replace_peer(None);
                self.peer.depart(self.package, member, regroup)?;
                self.reset_waves(worker, false);
                worker.poses.set_visit(PeerVisit::Travelling);
                worker.emit(SessionEvent::WorldDeparted)?;
            }
            PlayMessage::Arrived { member } => {
                self.travel_frames.accept()?;
                if self.peer.arrive(member.clone())? {
                    let title = self
                        .package
                        .revision
                        .related_title(&self.package.entry.path, &member);
                    self.peer_title = super::super::protocol::map_display_name(
                        title.as_deref().unwrap_or(&member),
                    );
                }
                self.reset_waves(worker, false);
                worker.poses.set_visit(PeerVisit::Settled {
                    member,
                    title: self.peer_title.clone(),
                });
                if self.role == Role::Host {
                    self.peer_world_entered(worker)?;
                }
            }
            PlayMessage::Regroup if self.role == Role::Host => {
                self.travel_frames.accept()?;
                if matches!(self.regroup, RegroupGrant::Approved(_)) {
                    // Higher-level input can repeat while the click's original
                    // grant is in flight. Keep that grant until its owner replies.
                    return Ok(());
                }
                let member = self.local.settled().map(str::to_owned);
                if let Some(target) = member
                    .as_ref()
                    .filter(|target| self.peer.settled() != Some(target.as_str()))
                {
                    self.regroup = RegroupGrant::Approved(target.clone());
                }
                connection.play(PlayMessage::RegroupTo { member })?;
            }
            PlayMessage::RegroupDeclined if self.role == Role::Host => {
                self.travel_frames.accept()?;
                let _released = self.regroup.decline();
            }
            PlayMessage::RegroupTo { member } if self.role == Role::Guest => {
                self.regroup
                    .receive_reply(member.as_deref(), self.peer.settled())?;
                worker.emit(SessionEvent::Regroup(member))?;
            }
            PlayMessage::World { packet } => self.receive_world(worker, packet)?,
            PlayMessage::Scene {
                epoch,
                host_epoch,
                scene,
            } => {
                self.receive_scene(worker, epoch, host_epoch, scene)?;
            }
            PlayMessage::Horde { epoch, scene } => self.receive_horde(worker, epoch, scene)?,
            PlayMessage::HordeIntent { epoch, intent } => {
                self.receive_horde_intent(worker, epoch, intent)?;
            }
            PlayMessage::Regroup
            | PlayMessage::RegroupTo { member: _ }
            | PlayMessage::RegroupDeclined => {
                return Err("Unexpected multiplayer regroup message".into());
            }
        }
        Ok(())
    }

    fn receive_pose(
        &mut self,
        worker: &Worker,
        pose: Pose,
        stamp: u64,
        reset: u64,
        wave: Option<Wave>,
    ) -> Result<(), String> {
        let member = self
            .peer
            .settled()
            .filter(|_| pose.valid())
            .ok_or("Invalid multiplayer pose")?;
        let now = Instant::now();
        let actor = Actor {
            visit: self.peer.epoch(),
            reset,
        };
        worker.poses.replace_peer(Some(PeerPose {
            member: member.into(),
            pose,
            received: now,
            actor,
        }));
        if let Some((_, visits)) = self.shared_visit() {
            self.wave_clock.observe_pose(stamp, now);
            if let Some(message) = wave
                && let Some(current) = self.wave_clock.received(visits, message, stamp, actor, now)
            {
                worker.waves.receive(current);
            }
        }
        Ok(())
    }

    fn receive_scene(
        &mut self,
        worker: &Worker,
        epoch: u32,
        host_epoch: u32,
        scene: Box<LevelScene>,
    ) -> Result<(), String> {
        if self.role != Role::Guest
            || epoch > self.local.epoch()
            || host_epoch > self.peer.epoch()
            || !scene.valid()
        {
            return Err("Invalid shared level scene".into());
        }
        self.scene_frames.accept()?;
        if epoch == self.local.epoch()
            && host_epoch == self.peer.epoch()
            && let Some(member) = self.local.settled()
            && self.peer.settled() == Some(member)
            && let Ok(mut slot) = worker.level_scenes.incoming.lock()
        {
            *slot = Some(SceneUpdate {
                member: member.into(),
                epoch,
                scene,
            });
        }
        Ok(())
    }

    fn receive_horde(
        &mut self,
        worker: &Worker,
        epoch: u32,
        scene: Box<Scene>,
    ) -> Result<(), String> {
        if self.role != Role::Guest || epoch > self.local.epoch() || !scene.valid() {
            return Err("Invalid shared Zombie Horde scene".into());
        }
        self.horde_frames.accept()?;
        if epoch == self.local.epoch()
            && let Some(member) = self.local.settled()
            && self.peer.settled() == Some(member)
        {
            let mut latest = worker
                .horde_scenes
                .incoming
                .lock()
                .map_err(|error| error.to_string())?;
            if latest.as_ref().is_none_or(|queued| {
                queued.epoch != epoch
                    || queued.member != member
                    || queued.scene.state.run() <= scene.state.run()
            }) {
                *latest = Some(SceneUpdate {
                    member: member.into(),
                    epoch,
                    scene,
                });
            }
        }
        Ok(())
    }

    fn receive_horde_intent(
        &mut self,
        worker: &Worker,
        epoch: u32,
        intent: HordeIntent,
    ) -> Result<(), String> {
        if self.role != Role::Host || epoch > self.peer.epoch() || !intent.aim.valid() {
            return Err("Invalid shared Zombie Horde action".into());
        }
        self.horde_intents.accept()?;
        if epoch == self.peer.epoch()
            && intent.sequence.get() > self.last_horde_intent
            && let Some(member) = self.peer.settled()
            && self.local.settled() == Some(member)
        {
            self.last_horde_intent = intent.sequence.get();
            worker.emit(SessionEvent::HordeIntent {
                member: member.into(),
                intent,
            })?;
        }
        Ok(())
    }

    fn receive_world(&mut self, worker: &Worker, packet: WorldPacket) -> Result<(), String> {
        match packet {
            WorldPacket::Intent { epoch, intent }
                if self.role == Role::Host && epoch == self.peer.epoch() && intent.valid() =>
            {
                if matches!(
                    intent,
                    Intent::Motion {
                        slot: _,
                        version: _,
                        body: _,
                        released: false
                    }
                ) {
                    self.world_bulk.accept()?;
                } else {
                    self.world_controls.accept()?;
                }
                let member = self
                    .peer
                    .settled()
                    .ok_or("Shared interaction during travel")?;
                worker.emit(SessionEvent::WorldIntent {
                    member: member.into(),
                    intent,
                })
            }
            WorldPacket::State { epoch, frame }
                if self.role == Role::Guest && epoch <= self.local.epoch() && frame.valid() =>
            {
                if frame.is_snapshot_or_delta() {
                    self.world_bulk.accept()?;
                } else {
                    self.world_controls.accept()?;
                }
                if epoch == self.local.epoch()
                    && let Some(member) = self.local.settled()
                {
                    worker.emit(SessionEvent::WorldState {
                        member: member.into(),
                        epoch,
                        frame,
                    })?;
                }
                Ok(())
            }
            WorldPacket::Intent {
                epoch: _,
                intent: _,
            }
            | WorldPacket::State { epoch: _, frame: _ } => {
                Err("Invalid shared multiplayer world packet".into())
            }
        }
    }

    fn peer_world_entered(&mut self, worker: &Worker) -> Result<(), String> {
        let member = self.peer.settled().ok_or("A shared map is not ready")?;
        let (layout, sight) =
            if let Some((_, sight)) = self.sight_cache.iter().find(|(name, _)| name == member) {
                (None, Arc::clone(sight))
            } else {
                let opened = self
                    .package
                    .revision
                    .open_related_level(&self.package.entry.path, member)?;
                if member != self.package.entry.id
                    && crate::engine::level::zombie_horde::enabled(&opened.level)
                {
                    return Err("Join the host directly on the Zombie Horde map".into());
                }
                let (lighting, targets) = SharedLighting::inspect_interactions(&opened.level);
                let sight = Arc::new(MemberSight::prepare(&opened.level, &lighting, targets)?);
                let layout = if self.member_layouts.insert(member.into()) {
                    Some(Box::new(MemberWorld::new(&opened.level, lighting)?))
                } else {
                    None
                };
                if self.sight_cache.len() >= 2 {
                    drop(self.sight_cache.pop_front());
                }
                self.sight_cache
                    .push_back((member.into(), Arc::clone(&sight)));
                (layout, sight)
            };
        worker.emit(SessionEvent::WorldEntered {
            member: member.into(),
            epoch: self.peer.epoch(),
            layout,
            sight,
        })
    }

    fn accept_regroup(&mut self, member: &str) -> Result<(), String> {
        if self.regroup.use_for(member) {
            Ok(())
        } else {
            Err("The host did not approve this regroup destination".into())
        }
    }
}

struct Rate {
    since: Instant,
    remaining: u8,
    limit: u8,
}

impl Rate {
    fn new(limit: u8) -> Self {
        Self {
            since: Instant::now(),
            remaining: limit,
            limit,
        }
    }

    fn accept(&mut self) -> Result<(), String> {
        if self.since.elapsed() >= Duration::from_secs(1) {
            self.since = Instant::now();
            self.remaining = self.limit;
        }
        let remaining = self
            .remaining
            .checked_sub(1)
            .ok_or("The other player sent too many multiplayer messages")?;
        self.remaining = remaining;
        Ok(())
    }
}
