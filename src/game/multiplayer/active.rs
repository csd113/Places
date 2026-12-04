//! Reliable gameplay controls and replaceable poses on the active LAN link.

use super::super::play::{ChatText, PeerPose, Pose, RegroupGrant, Visit};
use super::super::transport::PlayMessage;
use super::{Command, Connection, Control, Role, SessionEvent, SourceMap, Worker};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const HEARTBEAT: Duration = Duration::from_secs(2);
const IDLE_TIMEOUT: Duration = Duration::from_secs(12);
const POSE_INTERVAL: Duration = Duration::from_millis(33);

#[derive(Default)]
pub(super) struct Poses {
    local: Mutex<Option<(String, Pose)>>,
    peer: Mutex<Option<PeerPose>>,
}

impl Poses {
    pub(super) fn share(&self, member: &str, pose: Pose) {
        if let Ok(mut slot) = self.local.lock() {
            if let Some((last_member, last_pose)) = slot.as_mut() {
                if last_member != member {
                    member.clone_into(last_member);
                }
                *last_pose = pose;
            } else {
                *slot = Some((member.into(), pose));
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
    ) -> Result<(), String> {
        let mut game = ActiveGame::new(role, package);
        connection.use_gameplay_poll()?;
        let mut contact = Instant::now();
        let mut ping = contact;
        while contact.elapsed() < IDLE_TIMEOUT {
            if !game.send(self, connection)? {
                return Ok(());
            }
            if ping.elapsed() >= HEARTBEAT {
                connection.send(&Control::Ping)?;
                ping = Instant::now();
            }
            if let Some(control) = connection.poll_control()? {
                contact = Instant::now();
                if !game.receive(self, connection, control)? {
                    return Ok(());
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
    last_pose: Instant,
    regroup: RegroupGrant,
    all_frames: Rate,
    chat_frames: Rate,
    travel_frames: Rate,
}

impl ActiveGame<'_> {
    fn new(role: Role, package: &SourceMap) -> ActiveGame<'_> {
        let member = &package.entry.id;
        ActiveGame {
            role,
            package,
            local: Visit::new(member.clone()),
            peer: Visit::new(member.clone()),
            last_pose: Instant::now(),
            regroup: RegroupGrant::Idle,
            all_frames: Rate::new(96),
            chat_frames: Rate::new(5),
            travel_frames: Rate::new(8),
        }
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
            if let Some((member, pose)) = latest
                && self.local.settled() == Some(member.as_str())
                && pose.valid()
            {
                connection.play(PlayMessage::Pose { pose })?;
                self.last_pose = Instant::now();
            }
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
                if regroup {
                    self.accept_regroup(&member)?;
                }
                self.local.depart(self.package, member.clone(), regroup)?;
                worker.poses.clear_local();
                PlayMessage::Travel { member, regroup }
            }
            Command::Arrived(member) => {
                self.local.arrive(member.clone())?;
                worker.poses.clear_local();
                PlayMessage::Arrived { member }
            }
            Command::Regroup if self.role == Role::Guest && self.regroup.request() => {
                PlayMessage::Regroup
            }
            Command::DeclineRegroup if self.role == Role::Guest && self.regroup.decline() => {
                PlayMessage::RegroupDeclined
            }
            Command::Download(_)
            | Command::Ready
            | Command::Leave
            | Command::Regroup
            | Command::DeclineRegroup => return Ok(()),
        };
        connection.play(event)
    }

    fn receive(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        control: Control,
    ) -> Result<bool, String> {
        self.all_frames.accept()?;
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
            PlayMessage::Pose { pose } => {
                let member = self
                    .peer
                    .settled()
                    .filter(|_| pose.valid())
                    .ok_or("Invalid multiplayer pose")?;
                worker.poses.replace_peer(Some(PeerPose {
                    member: member.into(),
                    pose,
                    received: Instant::now(),
                }));
            }
            PlayMessage::Chat { message } => {
                self.chat_frames.accept()?;
                let text = ChatText::parse(&message).ok_or("Invalid multiplayer chat message")?;
                worker.emit(SessionEvent::Chat(text))?;
            }
            PlayMessage::Travel { member, regroup } => {
                self.travel_frames.accept()?;
                if regroup {
                    if self.role != Role::Host {
                        return Err("The guest cannot approve regrouping".into());
                    }
                    self.accept_regroup(&member)?;
                }
                worker.poses.replace_peer(None);
                self.peer.depart(self.package, member, regroup)?;
            }
            PlayMessage::Arrived { member } => {
                self.travel_frames.accept()?;
                self.peer.arrive(member)?;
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
            PlayMessage::Regroup
            | PlayMessage::RegroupTo { member: _ }
            | PlayMessage::RegroupDeclined => {
                return Err("Unexpected multiplayer regroup message".into());
            }
        }
        Ok(())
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
