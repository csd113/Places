//! Bounded, versioned frames for one local TCP session.

use super::horde::{Intent, Scene};
use super::play::Pose;
use super::prop_hunt;
use super::protocol::{Invitation, map_display_name};
use super::scene::LevelScene;
use super::session::Role;
use super::shared_world::{Intent as WorldIntent, WorldPacket};
use super::wave::Wave;
use crate::engine::package::archive::MAX_PROJECT_TRANSPORT_BYTES;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read as _, Write as _};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// Both direct and lobby joins require the same control vocabulary.
pub(super) const VERSION: u16 = 12;
pub(super) const CHUNK_BYTES: usize = 64 * 1024;
const CONTROL_BYTES: usize = 4096;
// A full scene can contain both the maximum rendered actor count and every
// physical slot, including long actor identifiers and round-trip float text.
const BULK_BYTES: usize = 96 * 1024;
const LEVEL_SCENE_BYTES: usize = 256 * 1024;
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(150);
const GAMEPLAY_POLL: Duration = Duration::from_millis(16);
// One nonblocking step. A writable socket may accept many small frames, but a
// bulk frame cannot monopolize the worker long enough to delay reads or local
// controls.
const ACTIVE_STEP_BYTES: usize = 64 * 1024;
// Reliable world baselines are bounded by the authored item and light limits.
// These caps reject a genuinely stuck peer instead of growing without limit.
const OUTBOUND_FRAMES: usize = 256;
const OUTBOUND_BYTES: usize = 2 * 1024 * 1024;
const CONTROL: u8 = 1;
const DATA: u8 = 2;
const BULK: u8 = 3;
const LEVEL_SCENE: u8 = 4;

// Control frames keep their fixed deadline. Only positive package I/O can
// move the idle deadline, never past the cap shared by the entire stream.
#[derive(Clone, Copy)]
pub(super) struct FrameWait {
    pub(super) until: Instant,
    cap: Instant,
}

impl FrameWait {
    const fn fixed(until: Instant) -> Self {
        Self { until, cap: until }
    }

    pub(super) fn transfer(now: Instant, cap: Instant) -> Self {
        Self {
            until: now
                .checked_add(FRAME_TIMEOUT)
                .map_or(cap, |idle| idle.min(cap)),
            cap,
        }
    }

    pub(super) fn progress(&mut self, now: Instant) {
        if self.until < self.cap && now < self.until {
            *self = Self::transfer(now, self.cap);
        }
    }
}

#[derive(Clone, Debug, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct PackageOffer {
    pub(in crate::game) title: String,
    pub(super) member: String,
    pub(in crate::game) bytes: u64,
    pub(super) digest: [u8; 32],
}

impl PackageOffer {
    pub(super) fn validate(&mut self) -> Result<(), String> {
        if self.bytes == 0 || self.bytes > MAX_PROJECT_TRANSPORT_BYTES {
            return Err("The host offered a package outside Places' size limit".into());
        }
        if !valid_member(&self.member) {
            return Err("The host offered an invalid level identifier".into());
        }
        self.title = map_display_name(&self.title);
        Ok(())
    }
}

pub(super) fn valid_member(member: &str) -> bool {
    !member.trim().is_empty() && member.len() <= 128 && !member.chars().any(char::is_control)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Control {
    Hello {
        version: u16,
        invitation: Invitation,
        name: String,
        preferred_colour: String,
    },
    Ballot {
        choices: Vec<super::lobby::Choice>,
    },
    Lobby {
        state: super::lobby::Snapshot,
    },
    Vote {
        index: usize,
    },
    LobbyDone,
    Offer {
        version: u16,
        package: PackageOffer,
    },
    InvitationExpired,
    PackageUnavailable,
    Download,
    DownloadFinished,
    Preparing,
    Ready {
        digest: [u8; 32],
        member: String,
    },
    Joined {
        name: String,
        host_colour: String,
        guest_colour: String,
    },
    Play {
        event: PlayMessage,
    },
    Ping,
    Pong,
    Leave,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PlayMessage {
    Pose {
        pose: Pose,
        stamp: u64,
        reset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wave: Option<Wave>,
    },
    Chat {
        message: String,
    },
    Travel {
        member: String,
        regroup: bool,
    },
    Arrived {
        member: String,
    },
    Regroup,
    RegroupTo {
        member: Option<String>,
    },
    RegroupDeclined,
    World {
        packet: WorldPacket,
    },
    Horde {
        epoch: u32,
        scene: Box<Scene>,
    },
    Scene {
        epoch: u32,
        host_epoch: u32,
        scene: Box<LevelScene>,
    },
    HordeIntent {
        epoch: u32,
        intent: Intent,
    },
    Hunt {
        epoch: u32,
        host_epoch: u32,
        scene: Box<prop_hunt::Snapshot>,
    },
    HuntUse {
        epoch: u32,
        intent: prop_hunt::Intent,
    },
}

pub(super) struct Connection<'a> {
    stream: TcpStream,
    cancelled: &'a AtomicBool,
    role: Role,
    phase: &'static str,
    poll: Duration,
    header: HeaderRead,
    incoming: Option<IncomingFrame>,
    outgoing: Option<OutboundFrame>,
    urgent: VecDeque<OutboundFrame>,
    reliable: VecDeque<OutboundFrame>,
    replaceable: BTreeMap<u8, OutboundFrame>,
    queued_bytes: usize,
}

#[derive(Default)]
struct HeaderRead {
    bytes: [u8; 5],
    done: usize,
    deadline: Option<Instant>,
}

struct IncomingFrame {
    kind: u8,
    body: Vec<u8>,
    done: usize,
    deadline: Instant,
}

struct OutboundFrame {
    class: QueueClass,
    kind: u8,
    bytes: Vec<u8>,
    offset: usize,
    deadline: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueClass {
    Urgent,
    Reliable,
    WorldState,
    Replaceable(u8),
}

#[derive(Clone, Copy)]
enum Interest {
    Read,
    Write,
    ReadOrWrite,
}

const POSE_SLOT: u8 = 0;
const SCENE_SLOT: u8 = 1;
const HORDE_SLOT: u8 = 2;
const HUNT_SLOT: u8 = 3;

#[derive(Clone, Copy)]
struct FrameInfo {
    kind: Option<u8>,
    done: usize,
    total: usize,
}

impl FrameInfo {
    const fn header(done: usize) -> Self {
        Self {
            kind: None,
            done,
            total: 5,
        }
    }

    const fn frame(kind: u8, done: usize, total: usize) -> Self {
        Self {
            kind: Some(kind),
            done,
            total,
        }
    }
}

impl<'a> Connection<'a> {
    pub(super) fn new(
        stream: TcpStream,
        cancelled: &'a AtomicBool,
        role: Role,
        phase: &'static str,
    ) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        stream.set_ttl(1)?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            cancelled,
            role,
            phase,
            poll: POLL,
            header: HeaderRead::default(),
            incoming: None,
            outgoing: None,
            urgent: VecDeque::new(),
            reliable: VecDeque::new(),
            replaceable: BTreeMap::new(),
            queued_bytes: 0,
        })
    }

    pub(super) const fn set_phase(&mut self, phase: &'static str) {
        self.phase = phase;
    }

    pub(super) fn send(&mut self, control: &Control) -> Result<(), String> {
        self.send_until(control, deadline_after(FRAME_TIMEOUT)?)
    }

    pub(super) fn send_until(&mut self, control: &Control, cap: Instant) -> Result<(), String> {
        let bytes = serde_json::to_vec(control).map_err(|error| error.to_string())?;
        let mut frame = Vec::new();
        encode_frame(&mut frame, CONTROL, &bytes)?;
        self.write_exact(
            &frame,
            FrameWait::fixed(cap.min(deadline_after(FRAME_TIMEOUT)?)),
            FrameInfo::frame(CONTROL, 0, frame.len()),
        )
    }

    pub(super) const fn use_gameplay_poll(&mut self) {
        self.poll = GAMEPLAY_POLL;
    }

    /// Queues one gameplay message without touching the socket. Poses and
    /// whole-scene snapshots are explicitly replaceable; every other message
    /// keeps its relative order in the reliable stream.
    pub(super) fn queue_play(&mut self, event: PlayMessage) -> Result<(), String> {
        if matches!(
            event,
            PlayMessage::Pose {
                pose: _,
                stamp: _,
                reset: _,
                wave: Some(_)
            }
        ) {
            self.discard_replaceable_slot(POSE_SLOT);
        }
        if matches!(
            event,
            PlayMessage::HordeIntent {
                epoch: _,
                intent: _
            } | PlayMessage::HuntUse {
                epoch: _,
                intent: _
            } | PlayMessage::World {
                packet: WorldPacket::Intent {
                    epoch: _,
                    intent: WorldIntent::PickUp {
                        slot: _,
                        version: _,
                        ticket: _,
                        aim: _
                    } | WorldIntent::Switch {
                        slot: _,
                        version: _,
                        aim: _
                    } | WorldIntent::Interact { target: _, aim: _ }
                }
            }
        ) && let Some(mut pose) = self.replaceable.remove(&POSE_SLOT)
        {
            pose.class = QueueClass::Reliable;
            self.reliable.push_back(pose);
        }
        let class = match event {
            PlayMessage::Pose {
                pose: _,
                stamp: _,
                reset: _,
                wave: None,
            } => QueueClass::Replaceable(POSE_SLOT),
            PlayMessage::Scene {
                epoch: _,
                host_epoch: _,
                scene: _,
            } => QueueClass::Replaceable(SCENE_SLOT),
            PlayMessage::Horde { epoch: _, scene: _ } => QueueClass::Replaceable(HORDE_SLOT),
            PlayMessage::Hunt {
                epoch: _,
                host_epoch: _,
                scene: _,
            } => QueueClass::Replaceable(HUNT_SLOT),
            PlayMessage::World {
                packet: WorldPacket::State { epoch: _, frame: _ },
            } => QueueClass::WorldState,
            PlayMessage::Pose {
                pose: _,
                stamp: _,
                reset: _,
                wave: Some(_),
            }
            | PlayMessage::Chat { message: _ }
            | PlayMessage::Travel {
                member: _,
                regroup: _,
            }
            | PlayMessage::Arrived { member: _ }
            | PlayMessage::Regroup
            | PlayMessage::RegroupTo { member: _ }
            | PlayMessage::RegroupDeclined
            | PlayMessage::World {
                packet:
                    WorldPacket::Intent {
                        epoch: _,
                        intent: _,
                    },
            }
            | PlayMessage::HuntUse {
                epoch: _,
                intent: _,
            }
            | PlayMessage::HordeIntent {
                epoch: _,
                intent: _,
            } => QueueClass::Reliable,
        };
        let (kind, bytes) = encode_play(event)?;
        self.queue_frame(class, kind, &bytes)
    }

    pub(super) fn queue_control(&mut self, control: &Control) -> Result<(), String> {
        let class = match control {
            Control::Ping | Control::Pong | Control::Leave => QueueClass::Urgent,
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
            | Control::Ballot { choices: _ }
            | Control::Lobby { state: _ }
            | Control::Vote { index: _ }
            | Control::LobbyDone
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
            }
            | Control::Play { event: _ } => QueueClass::Reliable,
        };
        let bytes = serde_json::to_vec(control).map_err(|error| error.to_string())?;
        self.queue_frame(class, CONTROL, &bytes)
    }

    /// Advances at most one bounded write step. A frame already on the wire
    /// keeps its cursor and original deadline until it is complete.
    pub(super) fn flush_active(&mut self) -> Result<(), String> {
        let mut budget = ACTIVE_STEP_BYTES;
        while budget > 0 {
            if self.outgoing.is_none() {
                self.outgoing = self.pop_outbound();
            }
            let Some(mut frame) = self.outgoing.take() else {
                return Ok(());
            };
            let deadline = match frame.deadline {
                Some(deadline) => deadline,
                None => deadline_after(FRAME_TIMEOUT)?,
            };
            frame.deadline = Some(deadline);
            let complete = self.write_active(&mut frame, &mut budget)?;
            if complete {
                continue;
            }
            self.outgoing = Some(frame);
            return Ok(());
        }
        Ok(())
    }

    /// Sends Leave after any partially written frame, dropping unsent traffic.
    pub(super) fn leave_active(&mut self) -> Result<(), String> {
        self.urgent.clear();
        self.reliable.clear();
        self.replaceable.clear();
        self.queued_bytes = 0;
        if self
            .outgoing
            .as_ref()
            .is_some_and(|frame| frame.offset == 0)
        {
            self.outgoing = None;
        }
        self.queue_control(&Control::Leave)?;
        let deadline = deadline_after(FRAME_TIMEOUT)?;
        loop {
            self.flush_active()?;
            if self.outgoing.is_none() && !self.has_queued() {
                return Ok(());
            }
            check_cancelled(self.cancelled)?;
            let now = Instant::now();
            if now >= deadline {
                return Err("The multiplayer leave could not be sent in time".into());
            }
            let wait = self.poll.min(deadline.saturating_duration_since(now));
            match readiness::wait(&self.stream, Interest::Write, wait) {
                Ok(_) => {}
                Err(error) if interrupted(&error) => {}
                Err(error) => {
                    self.report_io("wait writable", FrameInfo::header(0), &error);
                    return Err(error.to_string());
                }
            }
        }
    }

    pub(super) fn discard_replaceable_updates(&mut self) {
        while let Some((_, frame)) = self.replaceable.pop_first() {
            self.queued_bytes = self.queued_bytes.saturating_sub(frame.bytes.len());
        }
        if self.outgoing.as_ref().is_some_and(|frame| {
            frame.offset == 0 && matches!(frame.class, QueueClass::Replaceable(_))
        }) {
            self.outgoing = None;
        }
    }

    pub(super) fn discard_scene_updates(&mut self) {
        self.discard_replaceable_slot(SCENE_SLOT);
        self.discard_replaceable_slot(HORDE_SLOT);
        self.discard_replaceable_slot(HUNT_SLOT);
    }

    fn discard_replaceable_slot(&mut self, slot: u8) {
        if self
            .outgoing
            .as_ref()
            .is_some_and(|frame| frame.offset == 0 && frame.class == QueueClass::Replaceable(slot))
        {
            self.outgoing = None;
        }
        if let Some(frame) = self.replaceable.remove(&slot) {
            self.queued_bytes = self.queued_bytes.saturating_sub(frame.bytes.len());
        }
    }

    /// Advances one bounded read step. Returns a message only when its whole
    /// frame has arrived; otherwise local commands and writes keep running.
    pub(super) fn poll_active(&mut self, wait_until: Instant) -> Result<Option<Control>, String> {
        check_cancelled(self.cancelled)?;
        if self.incoming.is_none() && !self.read_header_active(wait_until)? {
            return Ok(None);
        }
        if !self.read_body_active(wait_until)? {
            return Ok(None);
        }
        let frame = self
            .incoming
            .take()
            .ok_or("The multiplayer frame disappeared")?;
        if !matches!(frame.kind, CONTROL | BULK | LEVEL_SCENE) {
            return Err("Unexpected data in the multiplayer conversation".into());
        }
        let message = serde_json::from_slice(&frame.body)
            .map_err(|error| format!("Invalid multiplayer message: {error}"))?;
        let is_horde = matches!(
            message,
            Control::Play {
                event: PlayMessage::Horde { epoch: _, scene: _ }
            }
        );
        let is_scene = matches!(
            message,
            Control::Play {
                event: PlayMessage::Scene {
                    epoch: _,
                    host_epoch: _,
                    scene: _
                }
            }
        );
        if (frame.kind == BULK) != is_horde || (frame.kind == LEVEL_SCENE) != is_scene {
            return Err("Invalid bulk scene frame type".into());
        }
        Ok(Some(message))
    }

    pub(super) fn send_data(
        &mut self,
        bytes: &[u8],
        frame: &mut Vec<u8>,
        cap: Instant,
    ) -> Result<(), String> {
        // TCP_NODELAY is important during play. Avoid two tiny writes and
        // readiness polls before every payload on the same socket.
        encode_frame(frame, DATA, bytes)?;
        self.write_exact(
            frame,
            FrameWait::transfer(Instant::now(), cap),
            FrameInfo::frame(DATA, 0, frame.len()),
        )
    }

    fn queue_frame(&mut self, class: QueueClass, kind: u8, bytes: &[u8]) -> Result<(), String> {
        let mut frame = Vec::new();
        encode_frame(&mut frame, kind, bytes)?;
        let queued_frame = OutboundFrame {
            class,
            kind,
            bytes: frame,
            offset: 0,
            deadline: None,
        };
        if let QueueClass::Replaceable(slot) = class
            && let Some(replaced) = self.replaceable.remove(&slot)
        {
            self.queued_bytes = self.queued_bytes.saturating_sub(replaced.bytes.len());
        }
        let queued = self.queued_frames();
        if queued >= OUTBOUND_FRAMES
            || self
                .queued_bytes
                .saturating_add(queued_frame.bytes.len())
                .saturating_add(
                    self.outgoing
                        .as_ref()
                        .map_or(0, |outgoing| outgoing.bytes.len()),
                )
                > OUTBOUND_BYTES
        {
            return Err("The multiplayer send queue is full".into());
        }
        self.queued_bytes = self.queued_bytes.saturating_add(queued_frame.bytes.len());
        match class {
            QueueClass::Urgent => self.urgent.push_back(queued_frame),
            QueueClass::Reliable | QueueClass::WorldState => self.reliable.push_back(queued_frame),
            QueueClass::Replaceable(slot) => {
                let _previous = self.replaceable.insert(slot, queued_frame);
            }
        }
        Ok(())
    }

    fn queued_frames(&self) -> usize {
        self.urgent
            .len()
            .saturating_add(self.reliable.len())
            .saturating_add(self.replaceable.len())
            .saturating_add(usize::from(self.outgoing.is_some()))
    }

    const fn has_queued(&self) -> bool {
        self.outgoing.is_some()
            || !self.urgent.is_empty()
            || !self.reliable.is_empty()
            || !self.replaceable.is_empty()
    }

    fn pop_outbound(&mut self) -> Option<OutboundFrame> {
        if let Some(frame) = self.urgent.pop_front() {
            self.queued_bytes = self.queued_bytes.saturating_sub(frame.bytes.len());
            return Some(frame);
        }
        // A pose can pass independent host state, never an arrival, wave,
        // aimed action or its pinned pose. World records stay FIFO.
        if self.replaceable.contains_key(&POSE_SLOT)
            && self
                .reliable
                .iter()
                .all(|frame| frame.class == QueueClass::WorldState)
            && let Some(frame) = self.replaceable.remove(&POSE_SLOT)
        {
            self.queued_bytes = self.queued_bytes.saturating_sub(frame.bytes.len());
            return Some(frame);
        }
        if let Some(frame) = self.reliable.pop_front() {
            self.queued_bytes = self.queued_bytes.saturating_sub(frame.bytes.len());
            return Some(frame);
        }
        let slot = *self.replaceable.keys().next()?;
        let frame = self.replaceable.remove(&slot)?;
        self.queued_bytes = self.queued_bytes.saturating_sub(frame.bytes.len());
        Some(frame)
    }

    fn write_active(
        &mut self,
        frame: &mut OutboundFrame,
        budget: &mut usize,
    ) -> Result<bool, String> {
        while frame.offset < frame.bytes.len() && *budget > 0 {
            check_cancelled(self.cancelled)?;
            let deadline = frame
                .deadline
                .ok_or("The multiplayer frame deadline is missing")?;
            if Instant::now() >= deadline {
                self.report_timeout(
                    "write",
                    FrameInfo::frame(frame.kind, frame.offset, frame.bytes.len()),
                );
                return Err("The multiplayer connection stopped responding".into());
            }
            let end = frame.offset.saturating_add(*budget).min(frame.bytes.len());
            let portion = frame
                .bytes
                .get(frame.offset..end)
                .ok_or("Multiplayer write exceeds the frame")?;
            match self.stream.write(portion) {
                Ok(0) => {
                    self.report_io(
                        "write",
                        FrameInfo::frame(frame.kind, frame.offset, frame.bytes.len()),
                        &io::Error::from(io::ErrorKind::UnexpectedEof),
                    );
                    return Err("The other player closed the connection".into());
                }
                Ok(written) => {
                    frame.offset = frame.offset.saturating_add(written);
                    *budget = budget.saturating_sub(written);
                }
                Err(error) if interrupted(&error) => {}
                Err(error) if retryable(&error) => return Ok(false),
                Err(error) => {
                    self.report_io(
                        "write",
                        FrameInfo::frame(frame.kind, frame.offset, frame.bytes.len()),
                        &error,
                    );
                    return Err(error.to_string());
                }
            }
        }
        Ok(frame.offset == frame.bytes.len())
    }

    fn read_header_active(&mut self, wait_until: Instant) -> Result<bool, String> {
        loop {
            if self.header.done == self.header.bytes.len() {
                let [kind, a, b, c, d] = self.header.bytes;
                let size = u32::from_be_bytes([a, b, c, d]);
                if !is_frame_length_valid(kind, size) {
                    return Err("Invalid multiplayer frame type or size".into());
                }
                let deadline = self
                    .header
                    .deadline
                    .ok_or("The multiplayer frame deadline is missing")?;
                self.incoming = Some(IncomingFrame {
                    kind,
                    body: vec![0; usize::try_from(size).map_err(|error| error.to_string())?],
                    done: 0,
                    deadline,
                });
                self.header = HeaderRead::default();
                return Ok(true);
            }
            let now = Instant::now();
            if let Some(deadline) = self.header.deadline
                && now >= deadline
            {
                self.report_timeout("read header", FrameInfo::header(self.header.done));
                return Err("The multiplayer connection stopped responding".into());
            }
            let until = self
                .header
                .deadline
                .map_or(wait_until, |deadline| wait_until.min(deadline))
                .min(now.checked_add(self.poll).unwrap_or(wait_until));
            if !self.ready(false, until, FrameInfo::header(self.header.done))? {
                if self
                    .header
                    .deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    self.report_timeout("read header", FrameInfo::header(self.header.done));
                    return Err("The multiplayer connection stopped responding".into());
                }
                return Ok(false);
            }
            let done = self.header.done;
            let end = done.saturating_add(5).min(self.header.bytes.len());
            let Some(portion) = self.header.bytes.get_mut(done..end) else {
                return Err("Multiplayer header read exceeds the buffer".into());
            };
            match self.stream.read(portion) {
                Ok(0) => {
                    self.report_io(
                        "read header",
                        FrameInfo::header(done),
                        &io::Error::from(io::ErrorKind::UnexpectedEof),
                    );
                    return Err("The other player closed the connection".into());
                }
                Ok(read) => {
                    if self.header.deadline.is_none() {
                        self.header.deadline = Some(deadline_after(FRAME_TIMEOUT)?);
                    }
                    self.header.done = self.header.done.saturating_add(read);
                }
                Err(error) if interrupted(&error) => {}
                Err(error) if retryable(&error) => return Ok(false),
                Err(error) => {
                    self.report_io("read header", FrameInfo::header(done), &error);
                    return Err(error.to_string());
                }
            }
        }
    }

    fn read_body_active(&mut self, wait_until: Instant) -> Result<bool, String> {
        loop {
            let Some((kind, done, len, deadline)) = self
                .incoming
                .as_ref()
                .map(|frame| (frame.kind, frame.done, frame.body.len(), frame.deadline))
            else {
                return Ok(true);
            };
            if done == len {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                self.report_timeout(
                    "read",
                    FrameInfo::frame(kind, done.saturating_add(5), len.saturating_add(5)),
                );
                return Err("The multiplayer connection stopped responding".into());
            }
            let until = wait_until
                .min(deadline)
                .min(now.checked_add(self.poll).unwrap_or(wait_until));
            if !self.ready(
                false,
                until,
                FrameInfo::frame(kind, done.saturating_add(5), len.saturating_add(5)),
            )? {
                if Instant::now() >= deadline {
                    self.report_timeout(
                        "read",
                        FrameInfo::frame(kind, done.saturating_add(5), len.saturating_add(5)),
                    );
                    return Err("The multiplayer connection stopped responding".into());
                }
                return Ok(false);
            }
            let end = done.saturating_add(ACTIVE_STEP_BYTES).min(len);
            let Some(frame) = self.incoming.as_mut() else {
                return Ok(true);
            };
            let Some(portion) = frame.body.get_mut(done..end) else {
                return Err("Multiplayer read exceeds the frame".into());
            };
            match self.stream.read(portion) {
                Ok(0) => {
                    self.report_io(
                        "read",
                        FrameInfo::frame(kind, done.saturating_add(5), len.saturating_add(5)),
                        &io::Error::from(io::ErrorKind::UnexpectedEof),
                    );
                    return Err("The other player closed the connection".into());
                }
                Ok(read) => {
                    frame.done = frame.done.saturating_add(read);
                    // One bounded step per poll so a bulk frame cannot starve
                    // local controls even while more bytes are already queued.
                    return Ok(frame.done == len);
                }
                Err(error) if interrupted(&error) => {}
                Err(error) if retryable(&error) => return Ok(false),
                Err(error) => {
                    self.report_io(
                        "read",
                        FrameInfo::frame(kind, done.saturating_add(5), len.saturating_add(5)),
                        &error,
                    );
                    return Err(error.to_string());
                }
            }
        }
    }

    /// During local consent, preparation and final publication the peer
    /// must wait. Any input, even a partial header, invalidates the join.
    /// Peek on the nonblocking stream without spending a socket poll interval
    /// or consuming a byte that belongs to another phase.
    pub(super) fn check_waiting_peer(&self) -> Result<(), String> {
        loop {
            check_cancelled(self.cancelled)?;
            match self.stream.peek(&mut [0]) {
                Ok(_) => {
                    return Err(
                        "The other player changed or closed the join before it was ready".into(),
                    );
                }
                Err(error) if retryable(&error) => return Ok(()),
                Err(error) if interrupted(&error) => {}
                Err(error) => return Err(format!("Could not check the waiting player: {error}")),
            }
        }
    }

    pub(super) fn command_wait(&self, until: Instant) -> Duration {
        self.poll
            .min(until.saturating_duration_since(Instant::now()))
    }

    pub(super) fn poll_control_until(
        &mut self,
        deadline: Instant,
    ) -> Result<Option<Control>, String> {
        self.poll_message(false, Some(deadline))
    }

    fn poll_message(
        &mut self,
        active: bool,
        deadline: Option<Instant>,
    ) -> Result<Option<Control>, String> {
        let Some((kind, len, frame_deadline)) = self.read_header(deadline, None)? else {
            return Ok(None);
        };
        if kind != CONTROL && !(active && matches!(kind, BULK | LEVEL_SCENE)) {
            return Err("Unexpected data in the multiplayer conversation".into());
        }
        let mut bytes = vec![0; len];
        let _complete = self.read_exact(
            &mut bytes,
            frame_deadline,
            FrameInfo::frame(kind, 5, len.saturating_add(5)),
        )?;
        let message = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid multiplayer message: {error}"))?;
        let is_horde = matches!(
            message,
            Control::Play {
                event: PlayMessage::Horde { epoch: _, scene: _ }
            }
        );
        let is_scene = matches!(
            message,
            Control::Play {
                event: PlayMessage::Scene {
                    epoch: _,
                    host_epoch: _,
                    scene: _
                }
            }
        );
        if (kind == BULK) != is_horde || (kind == LEVEL_SCENE) != is_scene {
            return Err("Invalid bulk scene frame type".into());
        }
        Ok(Some(message))
    }

    pub(super) fn wait_control(&mut self, time: Duration) -> Result<Control, String> {
        let deadline = deadline_after(time)?;
        while Instant::now() < deadline {
            if let Some(message) = self.poll_control_until(deadline)? {
                return Ok(message);
            }
        }
        Err("The other player did not respond in time".into())
    }

    pub(super) fn receive_data<'b>(
        &mut self,
        buffer: &'b mut [u8],
        remaining: u64,
        cap: Instant,
    ) -> Result<&'b [u8], String> {
        let deadline = deadline_after(FRAME_TIMEOUT)?.min(cap);
        while Instant::now() < deadline {
            let Some((kind, len, frame_deadline)) = self.read_header(Some(deadline), Some(cap))?
            else {
                continue;
            };
            if kind != DATA || u64::try_from(len).map_or(true, |size| size > remaining) {
                return Err("The host sent data outside the agreed package length".into());
            }
            let portion = buffer
                .get_mut(..len)
                .ok_or("Map data exceeds the receive buffer")?;
            let _complete = self.read_exact(
                portion,
                frame_deadline,
                FrameInfo::frame(kind, 5, len.saturating_add(5)),
            )?;
            return Ok(portion);
        }
        self.report_timeout("read", FrameInfo::header(0));
        Err("The map download stopped responding".into())
    }

    fn read_header(
        &mut self,
        phase: Option<Instant>,
        transfer_cap: Option<Instant>,
    ) -> Result<Option<(u8, usize, FrameWait)>, String> {
        check_cancelled(self.cancelled)?;
        let mut kind = [0];
        let poll = deadline_after(self.poll)?;
        let until = phase.map_or(poll, |deadline| deadline.min(poll));
        loop {
            if !self.ready(false, until, FrameInfo::header(0))? {
                return Ok(None);
            }
            match self.stream.read(&mut kind) {
                Ok(0) => {
                    self.report_io(
                        "read header",
                        FrameInfo::header(0),
                        &io::Error::from(io::ErrorKind::UnexpectedEof),
                    );
                    return Err("The other player closed the connection".into());
                }
                Ok(_) => break,
                Err(error) if interrupted(&error) => {}
                Err(error) if retryable(&error) => {}
                Err(error) => {
                    self.report_io("read header", FrameInfo::header(0), &error);
                    return Err(error.to_string());
                }
            }
        }
        let [frame_kind] = kind;
        let frame = deadline_after(FRAME_TIMEOUT)?;
        let header_wait = if let Some(cap) = transfer_cap
            && frame_kind == DATA
        {
            FrameWait::transfer(Instant::now(), cap)
        } else {
            FrameWait::fixed(phase.map_or(frame, |deadline| deadline.min(frame)))
        };
        let mut length = [0; 4];
        let frame_deadline =
            self.read_exact(&mut length, header_wait, FrameInfo::frame(frame_kind, 1, 5))?;
        let size = u32::from_be_bytes(length);
        if !is_frame_length_valid(frame_kind, size) {
            return Err("Invalid multiplayer frame type or size".into());
        }
        Ok(Some((
            frame_kind,
            usize::try_from(size).map_err(|error| error.to_string())?,
            frame_deadline,
        )))
    }

    fn read_exact(
        &mut self,
        mut buffer: &mut [u8],
        mut wait: FrameWait,
        frame: FrameInfo,
    ) -> Result<FrameWait, String> {
        let mut done = frame.done;
        while !buffer.is_empty() {
            check_cancelled(self.cancelled)?;
            if !self.ready(false, wait.until, FrameInfo { done, ..frame })? {
                self.report_timeout("read", FrameInfo { done, ..frame });
                return Err("The multiplayer connection stopped responding".into());
            }
            match self.stream.read(buffer) {
                Ok(0) => {
                    self.report_io(
                        "read",
                        FrameInfo { done, ..frame },
                        &io::Error::from(io::ErrorKind::UnexpectedEof),
                    );
                    return Err("The other player closed the connection".into());
                }
                Ok(read) => {
                    wait.progress(Instant::now());
                    done = done.saturating_add(read);
                    buffer = buffer
                        .get_mut(read..)
                        .ok_or("Multiplayer read exceeds the buffer")?;
                }
                Err(error) if interrupted(&error) => {}
                Err(error) if retryable(&error) => {}
                Err(error) => {
                    self.report_io("read", FrameInfo { done, ..frame }, &error);
                    return Err(error.to_string());
                }
            }
        }
        Ok(wait)
    }

    fn write_exact(
        &mut self,
        mut buffer: &[u8],
        mut wait: FrameWait,
        frame: FrameInfo,
    ) -> Result<(), String> {
        let mut done = frame.done;
        while !buffer.is_empty() {
            check_cancelled(self.cancelled)?;
            if !self.ready(true, wait.until, FrameInfo { done, ..frame })? {
                self.report_timeout("write", FrameInfo { done, ..frame });
                return Err("The multiplayer connection stopped responding".into());
            }
            match self.stream.write(buffer) {
                Ok(0) => {
                    self.report_io(
                        "write",
                        FrameInfo { done, ..frame },
                        &io::Error::from(io::ErrorKind::UnexpectedEof),
                    );
                    return Err("The other player closed the connection".into());
                }
                Ok(written) => {
                    wait.progress(Instant::now());
                    done = done.saturating_add(written);
                    buffer = buffer
                        .get(written..)
                        .ok_or("Multiplayer write exceeds the buffer")?;
                }
                Err(error) if interrupted(&error) => {}
                Err(error) if retryable(&error) => {}
                Err(error) => {
                    self.report_io("write", FrameInfo { done, ..frame }, &error);
                    return Err(error.to_string());
                }
            }
        }
        Ok(())
    }

    fn ready(&self, write: bool, until: Instant, frame: FrameInfo) -> Result<bool, String> {
        loop {
            check_cancelled(self.cancelled)?;
            let now = Instant::now();
            if now >= until {
                return Ok(false);
            }
            let wait = self.poll.min(until.saturating_duration_since(now));
            // After a bounded write, a writable socket should wake the next
            // step even when the peer has nothing to send. Reads are nonblocking.
            let interest = if write {
                Interest::Write
            } else if self.has_queued() {
                Interest::ReadOrWrite
            } else {
                Interest::Read
            };
            match readiness::wait(&self.stream, interest, wait) {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(error) if interrupted(&error) => {}
                Err(error) => {
                    self.report_io(
                        if write {
                            "wait writable"
                        } else {
                            "wait readable"
                        },
                        frame,
                        &error,
                    );
                    return Err(error.to_string());
                }
            }
        }
    }

    fn report_io(&self, operation: &str, frame: FrameInfo, error: &io::Error) {
        let class = frame.kind.map_or("header", frame_class);
        let raw = error
            .raw_os_error()
            .map_or_else(|| "none".to_owned(), |code| code.to_string());
        crate::engine::logging::warn(format!(
            "[multiplayer] role={:?} phase={} operation={} kind={:?} raw_os_error={} frame={} bytes={}/{}",
            self.role,
            self.phase,
            operation,
            error.kind(),
            raw,
            class,
            frame.done,
            frame.total
        ));
    }

    fn report_timeout(&self, operation: &str, frame: FrameInfo) {
        let class = frame.kind.map_or("header", frame_class);
        crate::engine::logging::warn(format!(
            "[multiplayer] role={:?} phase={} operation={} timeout frame={} bytes={}/{}",
            self.role, self.phase, operation, class, frame.done, frame.total
        ));
    }
}

fn encode_frame(frame: &mut Vec<u8>, kind: u8, bytes: &[u8]) -> Result<(), String> {
    let size = u32::try_from(bytes.len()).map_err(|error| error.to_string())?;
    if !is_frame_length_valid(kind, size) {
        return Err("Invalid outgoing multiplayer frame length".into());
    }
    frame.clear();
    frame.reserve(bytes.len().saturating_add(5));
    frame.push(kind);
    frame.extend_from_slice(&size.to_be_bytes());
    frame.extend_from_slice(bytes);
    Ok(())
}

fn encode_play(event: PlayMessage) -> Result<(u8, Vec<u8>), String> {
    if matches!(
        event,
        PlayMessage::Scene {
            scene: _,
            epoch: _,
            host_epoch: _
        }
    ) {
        let mut control = Control::Play { event };
        let mut bytes = serde_json::to_vec(&control).map_err(|error| error.to_string())?;
        if bytes.len() > BULK_BYTES
            && let Control::Play {
                event:
                    PlayMessage::Scene {
                        scene,
                        epoch: _,
                        host_epoch: _,
                    },
            } = &mut control
        {
            // A crowded level should keep its actor list and clip progress
            // rather than disconnect just because joint overrides don't fit.
            scene.omit_joint_overrides();
            bytes = serde_json::to_vec(&control).map_err(|error| error.to_string())?;
            let size = u32::try_from(bytes.len()).map_err(|error| error.to_string())?;
            if !is_frame_length_valid(LEVEL_SCENE, size) {
                return Err(
                    "The shared level scene is too large even after optional joint data was removed"
                        .into(),
                );
            }
        }
        Ok((LEVEL_SCENE, bytes))
    } else if matches!(event, PlayMessage::Horde { scene: _, epoch: _ }) {
        let mut control = Control::Play { event };
        let mut bytes = serde_json::to_vec(&control).map_err(|error| error.to_string())?;
        // Keep all identities and the downed transforms under frame pressure.
        for include_robots in [false, true] {
            if bytes.len() <= BULK_BYTES {
                break;
            }
            if let Control::Play {
                event: PlayMessage::Horde { scene, epoch: _ },
            } = &mut control
            {
                scene.simplify_bodies(include_robots);
                bytes = serde_json::to_vec(&control).map_err(|error| error.to_string())?;
            }
        }
        if bytes.len() > BULK_BYTES {
            return Err("The Horde scene exceeds the frame limit without joint data".into());
        }
        Ok((BULK, bytes))
    } else {
        let bytes =
            serde_json::to_vec(&Control::Play { event }).map_err(|error| error.to_string())?;
        Ok((CONTROL, bytes))
    }
}

pub(super) fn is_frame_length_valid(kind: u8, size: u32) -> bool {
    let limit = match kind {
        CONTROL => CONTROL_BYTES,
        DATA => CHUNK_BYTES,
        BULK => BULK_BYTES,
        LEVEL_SCENE => LEVEL_SCENE_BYTES,
        _ => return false,
    };
    size > 0 && usize::try_from(size).is_ok_and(|length| length <= limit)
}

fn deadline_after(time: Duration) -> Result<Instant, String> {
    Instant::now()
        .checked_add(time)
        .ok_or_else(|| "The multiplayer deadline overflowed".into())
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("Local multiplayer cancelled".into());
    }
    Ok(())
}

fn interrupted(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::Interrupted
}

fn retryable(error: &io::Error) -> bool {
    // WSA_IO_PENDING (997) is not a nonblocking would-block result. A stream in
    // that state must not be retried as if it had made no progress.
    error.kind() == io::ErrorKind::WouldBlock && error.raw_os_error() != Some(997)
}

const fn frame_class(kind: u8) -> &'static str {
    match kind {
        CONTROL => "control",
        DATA => "data",
        BULK => "bulk",
        LEVEL_SCENE => "level_scene",
        _ => "unknown",
    }
}

#[cfg(unix)]
mod readiness {
    use std::io;
    use std::net::TcpStream;
    use std::os::unix::io::AsRawFd as _;
    use std::time::Duration;

    pub(super) fn wait(
        stream: &TcpStream,
        interest: super::Interest,
        time: Duration,
    ) -> io::Result<bool> {
        let timeout = i32::try_from(time.as_millis().max(1)).unwrap_or(i32::MAX);
        let mut descriptor = libc::pollfd {
            fd: stream.as_raw_fd(),
            events: match interest {
                super::Interest::Read => libc::POLLIN,
                super::Interest::Write => libc::POLLOUT,
                super::Interest::ReadOrWrite => libc::POLLIN | libc::POLLOUT,
            },
            revents: 0,
        };
        // SAFETY: `descriptor` is one initialized pollfd, owned by this call.
        let result = unsafe { libc::poll(&raw mut descriptor, 1, timeout) };
        match result {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(result > 0 && descriptor.revents != 0),
        }
    }
}

#[cfg(windows)]
mod readiness {
    use std::io;
    use std::net::TcpStream;
    use std::os::windows::io::AsRawSocket as _;
    use std::time::Duration;

    const POLLRDNORM: i16 = 0x0100;
    const POLLWRNORM: i16 = 0x0010;

    #[repr(C)]
    struct PollFd {
        socket: usize,
        events: i16,
        revents: i16,
    }

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAPoll(descriptors: *mut PollFd, count: u32, timeout: i32) -> i32;
        fn WSAGetLastError() -> i32;
    }

    pub(super) fn wait(
        stream: &TcpStream,
        interest: super::Interest,
        time: Duration,
    ) -> io::Result<bool> {
        let socket = usize::try_from(stream.as_raw_socket()).map_err(|error| {
            io::Error::other(format!(
                "The LAN socket handle did not fit a usize: {error}"
            ))
        })?;
        let timeout = i32::try_from(time.as_millis().max(1)).unwrap_or(i32::MAX);
        let mut descriptor = PollFd {
            socket,
            events: match interest {
                super::Interest::Read => POLLRDNORM,
                super::Interest::Write => POLLWRNORM,
                super::Interest::ReadOrWrite => POLLRDNORM | POLLWRNORM,
            },
            revents: 0,
        };
        // SAFETY: `descriptor` is initialized; the borrowed stream keeps the socket open.
        let result = unsafe { WSAPoll(&raw mut descriptor, 1, timeout) };
        match result {
            -1 => {
                // SAFETY: Reads the current thread's Winsock error after WSAPoll.
                Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
            }
            _ => Ok(result > 0 && descriptor.revents != 0),
        }
    }
}
