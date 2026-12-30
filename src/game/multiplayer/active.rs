//! Reliable gameplay controls and replaceable poses on the active LAN link.

use super::super::horde::{Intent as HordeIntent, Scene};
use super::super::play::{
    ChatText, LinkWait, PeerPose, PeerVisit, Pose, RegroupGrant, Visit, VisitLinks,
};
use super::super::prop_hunt;
use super::super::protocol::Invitation;
use super::super::scene::{LevelScene, SceneUpdate};
use super::super::shared_world::{Aim, Intent, WorldPacket};
use super::super::transport::PlayMessage;
use super::super::wave::{Actor, Clock, Visits, Wave};
use super::{Command, Connection, Control, EndReason, Role, SessionEvent, SourceMap, Worker};
use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const HEARTBEAT: Duration = Duration::from_secs(2);
const IDLE_TIMEOUT: Duration = Duration::from_secs(12);
const POSE_INTERVAL: Duration = Duration::from_millis(33);
const WORLD_INTERVAL: Duration = Duration::from_millis(30);
const DEFERRED_PLAY_FRAMES: usize = 32;

const PEER_POSES: usize = 16;

#[derive(Default)]
pub(super) struct Poses {
    local: Mutex<Option<LocalPose>>,
    peer: Mutex<PeerHistory>,
    pub(super) visit: Mutex<Option<PeerVisit>>,
}

#[derive(Default)]
struct PeerHistory {
    latest: Option<PeerPose>,
    recent: VecDeque<PeerPose>,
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
            .latest
            .as_ref()
            .filter(|pose| pose.member == member)
            .cloned()
    }

    /// Binds an aimed action to a recent accepted pose from the same visit.
    /// The action message carries no pose stamp, so this is the narrowest
    /// match the current protocol permits; a miss is rejected rather than
    /// falling back to a different visit or a later unrelated sample.
    pub(super) fn peer_for_action(&self, member: &str, epoch: u32, aim: Aim) -> Option<PeerPose> {
        let mut history = self.peer.lock().ok()?;
        history.recent.retain(|pose| {
            pose.received.elapsed() < Duration::from_secs(1)
                && pose.member == member
                && pose.actor.visit == epoch
        });
        history
            .recent
            .iter()
            .rev()
            .find(|pose| aim.matches(pose))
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
            if let Some(next) = pose {
                slot.latest = Some(next.clone());
                if slot.recent.len() == PEER_POSES {
                    let _oldest = slot.recent.pop_front();
                }
                slot.recent.push_back(next);
            } else {
                slot.latest = None;
                slot.recent.clear();
            }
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
        game.start_initial_links()?;
        self.poses.set_visit(PeerVisit::Settled {
            member: package.entry.id.clone(),
            title: game.peer_title.clone(),
            epoch: game.peer.epoch(),
        });
        connection.use_gameplay_poll();
        if role == Role::Host {
            game.peer_world_entered(self)?;
        }
        let mut contact = Instant::now();
        let mut ping = contact;
        loop {
            if self.leave_requested.load(Ordering::Acquire) {
                connection.leave_active()?;
                return Ok(EndReason::LocalLeave);
            }
            if contact.elapsed() >= IDLE_TIMEOUT {
                return Err("The other player stopped responding".into());
            }
            let outgoing = self
                .flush_events()
                .and_then(|()| game.send(self, connection));
            if self.leave_requested.load(Ordering::Acquire) {
                continue;
            }
            outgoing?;
            if ping.elapsed() >= HEARTBEAT {
                connection.queue_control(&Control::Ping)?;
                ping = Instant::now();
            }
            connection.flush_active()?;
            let mut deadline = contact
                .checked_add(IDLE_TIMEOUT)
                .ok_or("The multiplayer idle deadline overflowed")?;
            // A 16 ms socket poll can otherwise turn the 33 ms pose interval
            // into three whole polls. Once due, an empty slot waits normally.
            let now = Instant::now();
            for due in [
                game.last_pose.checked_add(POSE_INTERVAL),
                game.last_world.checked_add(WORLD_INTERVAL),
            ]
            .into_iter()
            .flatten()
            {
                if due > now {
                    deadline = deadline.min(due);
                }
            }
            if let Some(control) = connection.poll_active(deadline)? {
                contact = Instant::now();
                if !game.receive(self, connection, control)? {
                    return Ok(EndReason::PeerLeft);
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LinkTarget {
    Local,
    Peer,
}

struct LinkJob {
    target: LinkTarget,
    member: String,
    epoch: u32,
    cancelled: Arc<AtomicBool>,
    completed: Arc<AtomicUsize>,
    result: mpsc::Receiver<Result<VisitLinks, String>>,
}

struct DeferredPeerTravel {
    member: String,
    regroup: bool,
    wait: LinkWait,
    events: VecDeque<PlayMessage>,
}

const fn deferred_is_travel(event: &PlayMessage) -> bool {
    matches!(
        event,
        PlayMessage::Travel {
            member: _,
            regroup: _
        }
    )
}

const fn deferred_is_arrival(event: &PlayMessage) -> bool {
    matches!(event, PlayMessage::Arrived { member: _ })
}

const fn deferred_pose_is_replaceable(event: &PlayMessage) -> bool {
    matches!(
        event,
        PlayMessage::Pose {
            pose: _,
            stamp: _,
            reset: _,
            wave: None
        }
    )
}

const fn deferred_is_scene(event: &PlayMessage) -> bool {
    matches!(
        event,
        PlayMessage::Scene {
            epoch: _,
            host_epoch: _,
            scene: _
        }
    )
}

const fn deferred_is_horde(event: &PlayMessage) -> bool {
    matches!(event, PlayMessage::Horde { epoch: _, scene: _ })
}

const fn deferred_is_replaceable(event: &PlayMessage) -> bool {
    deferred_pose_is_replaceable(event)
        || deferred_is_scene(event)
        || deferred_is_horde(event)
        || deferred_is_hunt(event)
}

const fn deferred_is_hunt(event: &PlayMessage) -> bool {
    matches!(
        event,
        PlayMessage::Hunt {
            epoch: _,
            host_epoch: _,
            scene: _
        }
    )
}

const fn deferred_is_visit_update(event: &PlayMessage) -> bool {
    matches!(
        event,
        PlayMessage::Pose {
            pose: _,
            stamp: _,
            reset: _,
            wave: _
        }
    ) || deferred_is_scene(event)
        || deferred_is_horde(event)
        || deferred_is_hunt(event)
}

const fn deferred_is_epoch_update(event: &PlayMessage) -> bool {
    matches!(
        event,
        PlayMessage::World {
            packet: WorldPacket::Intent {
                epoch: _,
                intent: _
            }
        } | PlayMessage::HordeIntent {
            epoch: _,
            intent: _
        } | PlayMessage::HuntUse {
            epoch: _,
            intent: _
        }
    )
}

const fn deferred_coalesces(queued: &PlayMessage, new: &PlayMessage) -> bool {
    (deferred_pose_is_replaceable(queued) && deferred_pose_is_replaceable(new))
        || (deferred_is_scene(queued) && deferred_is_scene(new))
        || (deferred_is_horde(queued) && deferred_is_horde(new))
        || (deferred_is_hunt(queued) && deferred_is_hunt(new))
}

fn push_deferred(deferred: &mut DeferredPeerTravel, event: PlayMessage) -> Result<(), String> {
    if deferred.events.len() >= DEFERRED_PLAY_FRAMES {
        return Err(
            "The other player's map change is waiting for links and the pending event queue is full"
                .into(),
        );
    }
    deferred.events.push_back(event);
    Ok(())
}

impl Drop for LinkJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl LinkJob {
    fn start(
        package: &SourceMap,
        target: LinkTarget,
        member: String,
        epoch: u32,
    ) -> Result<Self, String> {
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = Arc::clone(&cancelled);
        let completed = Arc::new(AtomicUsize::new(0));
        let progress = Arc::clone(&completed);
        let (send, result) = mpsc::sync_channel(1);
        let revision = package.revision.clone();
        let path = package.entry.path.clone();
        let worker_member = member.clone();
        let _worker = std::thread::Builder::new()
            .name("places-lan-links".into())
            .spawn(move || {
                let budget =
                    crate::engine::resources::DecodeBudget::new(Arc::clone(&worker_cancelled));
                let _budget = crate::engine::resources::enter(Some(budget));
                let prepared = (|| {
                    crate::engine::resources::checkpoint()?;
                    let mut links = revision.linked_members(&path, &worker_member)?;
                    progress.store(1, Ordering::Relaxed);
                    links.sort_unstable();
                    links.dedup();
                    let mut verified = BTreeSet::new();
                    for link in &links {
                        crate::engine::resources::checkpoint()?;
                        if revision.inspect_related(&path, link).is_ok() {
                            let _inserted = verified.insert(link.clone());
                        }
                        let _prior_links = progress.fetch_add(1, Ordering::Relaxed);
                    }
                    crate::engine::resources::checkpoint()?;
                    let members = revision.member_ids(&path)?.into_iter().collect();
                    let _prior_steps = progress.fetch_add(1, Ordering::Relaxed);
                    crate::engine::resources::checkpoint()?;
                    let title = revision
                        .related_title(&path, &worker_member)
                        .unwrap_or_else(|_| worker_member.clone());
                    Ok(VisitLinks::new(
                        worker_member,
                        epoch,
                        revision,
                        links,
                        verified,
                        members,
                        title,
                    ))
                })();
                drop(send.send(prepared));
            })
            .map_err(|error| format!("Could not prepare shared map links: {error}"))?;
        Ok(Self {
            target,
            member,
            epoch,
            cancelled,
            completed,
            result,
        })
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
    hunt_frames: Rate,
    hunt_uses: Rate,
    last_hunt_use: u64,
    last_hunt_scene: u64,
    local_links: Option<VisitLinks>,
    peer_links: Option<VisitLinks>,
    local_link_error: Option<(String, u32, String)>,
    peer_link_error: Option<(String, u32, String)>,
    link_jobs: Vec<LinkJob>,
    pending_travel: Option<(Command, LinkWait)>,
    deferred_peer_travel: Option<DeferredPeerTravel>,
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
            hunt_frames: Rate::new(40),
            hunt_uses: Rate::new(16),
            last_hunt_use: 0,
            last_hunt_scene: 0,
            local_links: None,
            peer_links: None,
            local_link_error: None,
            peer_link_error: None,
            link_jobs: Vec::new(),
            pending_travel: None,
            deferred_peer_travel: None,
        }
    }

    fn start_links(&mut self, target: LinkTarget) -> Result<(), String> {
        self.cancel_link_jobs(target);
        let (member, epoch) = match target {
            LinkTarget::Local => (
                self.local
                    .settled()
                    .ok_or("The host map is not settled for link preparation")?
                    .to_owned(),
                self.local.epoch(),
            ),
            LinkTarget::Peer => (
                self.peer
                    .settled()
                    .ok_or("The guest map is not settled for link preparation")?
                    .to_owned(),
                self.peer.epoch(),
            ),
        };
        match target {
            LinkTarget::Local => {
                self.local_links = None;
                self.local_link_error = None;
            }
            LinkTarget::Peer => {
                self.peer_links = None;
                self.peer_link_error = None;
            }
        }
        self.link_jobs
            .push(LinkJob::start(self.package, target, member, epoch)?);
        Ok(())
    }

    fn start_initial_links(&mut self) -> Result<(), String> {
        self.start_links(LinkTarget::Local)?;
        self.start_links(LinkTarget::Peer)
    }

    fn cancel_link_jobs(&mut self, target: LinkTarget) {
        let mut index = 0;
        while index < self.link_jobs.len() {
            if self
                .link_jobs
                .get(index)
                .is_some_and(|job| job.target == target)
            {
                let job = self.link_jobs.remove(index);
                job.cancelled.store(true, Ordering::Release);
            } else {
                index = index.saturating_add(1);
            }
        }
    }

    fn link_error(&self, target: LinkTarget, member: &str, epoch: u32) -> Option<&str> {
        match target {
            LinkTarget::Local => self.local_link_error.as_ref(),
            LinkTarget::Peer => self.peer_link_error.as_ref(),
        }
        .filter(|(known_member, known_epoch, _)| known_member == member && *known_epoch == epoch)
        .map(|(_, _, error)| error.as_str())
    }

    fn poll_preparations(&mut self, worker: &Worker) {
        let mut index = 0;
        while index < self.link_jobs.len() {
            let (target, member, epoch) = match self.link_jobs.get(index) {
                Some(job) => (job.target, job.member.clone(), job.epoch),
                None => return,
            };
            let current = match target {
                LinkTarget::Local => {
                    self.local.settled() == Some(member.as_str()) && self.local.epoch() == epoch
                }
                LinkTarget::Peer => {
                    self.peer.settled() == Some(member.as_str()) && self.peer.epoch() == epoch
                }
            };
            if !current {
                let job = self.link_jobs.remove(index);
                job.cancelled.store(true, Ordering::Release);
                continue;
            }
            let result = match self.link_jobs.get(index).map(|job| job.result.try_recv()) {
                Some(Ok(result)) => result,
                Some(Err(mpsc::TryRecvError::Empty)) | None => {
                    index = index.saturating_add(1);
                    continue;
                }
                Some(Err(mpsc::TryRecvError::Disconnected)) => {
                    Err("Shared map link preparation stopped".into())
                }
            };
            let _job = self.link_jobs.remove(index);
            match result {
                Ok(links) => match target {
                    LinkTarget::Local => self.local_links = Some(links),
                    LinkTarget::Peer => {
                        self.peer_title = super::super::protocol::map_display_name(links.title());
                        if let Some(current_member) = self.peer.settled() {
                            worker.poses.set_visit(PeerVisit::Settled {
                                member: current_member.into(),
                                title: self.peer_title.clone(),
                                epoch: self.peer.epoch(),
                            });
                        }
                        self.peer_links = Some(links);
                    }
                },
                Err(error) => match target {
                    LinkTarget::Local => {
                        self.local_link_error = Some((member, epoch, error));
                    }
                    LinkTarget::Peer => {
                        self.peer_link_error = Some((member, epoch, error));
                    }
                },
            }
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

    fn send(&mut self, worker: &Worker, connection: &mut Connection<'_>) -> Result<(), String> {
        self.poll_preparations(worker);
        self.advance_deferred_peer_travel(worker, connection)?;
        let pending_travel = self.advance_pending_travel(worker, connection)?;
        if !pending_travel && let Ok(command) = worker.requests.try_recv() {
            if let Command::Travel { member, regroup } = command {
                if let Some(links) = self.current_links(LinkTarget::Local) {
                    self.send_travel(worker, connection, member, regroup, Some(&links))?;
                } else {
                    self.pending_travel = Some((
                        Command::Travel { member, regroup },
                        LinkWait::new(Instant::now()),
                    ));
                }
            } else {
                self.send_command(worker, connection, command)?;
            }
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
                connection.queue_play(PlayMessage::Pose {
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
        self.send_scene_updates(worker, connection)
    }

    fn send_scene_updates(
        &self,
        worker: &Worker,
        connection: &mut Connection<'_>,
    ) -> Result<(), String> {
        if self.deferred_peer_travel.is_some() {
            return Ok(());
        }
        if let Some(SceneUpdate {
            member,
            epoch,
            host_epoch: _,
            scene,
        }) = worker
            .hunt_scenes
            .outgoing
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            && self.role == Role::Host
            && self.peer.epoch() == epoch
            && self.peer.settled() == Some(&member)
            && self.local.settled() == Some(&member)
        {
            connection.queue_play(PlayMessage::Hunt {
                epoch,
                host_epoch: self.local.epoch(),
                scene,
            })?;
        }
        if let Some(SceneUpdate {
            member,
            epoch,
            host_epoch: _,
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
            connection.queue_play(PlayMessage::Horde { epoch, scene })?;
        }

        // The game already paces sampling. Forward its latest complete scene
        // without starting a second interval on the socket thread.
        if let Some(SceneUpdate {
            member,
            epoch,
            host_epoch: _,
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
            connection.queue_play(PlayMessage::Scene {
                epoch,
                host_epoch: self.local.epoch(),
                scene,
            })?;
        }
        Ok(())
    }

    fn current_links(&self, target: LinkTarget) -> Option<VisitLinks> {
        let (member, epoch) = match target {
            LinkTarget::Local => (self.local.settled()?, self.local.epoch()),
            LinkTarget::Peer => (self.peer.settled()?, self.peer.epoch()),
        };
        match target {
            LinkTarget::Local => self.local_links.as_ref(),
            LinkTarget::Peer => self.peer_links.as_ref(),
        }
        .filter(|links| links.matches(member, epoch, &self.package.revision))
        .cloned()
    }

    fn link_progress(&self, target: LinkTarget) -> Result<usize, String> {
        self.link_jobs
            .iter()
            .find(|job| job.target == target)
            .map(|job| job.completed.load(Ordering::Relaxed))
            .ok_or_else(|| "Shared map link preparation is unavailable".into())
    }

    fn advance_pending_travel(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
    ) -> Result<bool, String> {
        let Some((command, mut wait)) = self.pending_travel.take() else {
            return Ok(false);
        };
        let Command::Travel { member, regroup } = command else {
            return Err("A deferred multiplayer command was not a map change".into());
        };
        if let Some(links) = self.current_links(LinkTarget::Local) {
            self.send_travel(worker, connection, member, regroup, Some(&links))?;
            return Ok(false);
        }
        if let Some(origin) = self.local.settled()
            && let Some(error) = self.link_error(LinkTarget::Local, origin, self.local.epoch())
        {
            return Err(error.to_owned());
        }
        if wait.retry_due(Instant::now(), self.link_progress(LinkTarget::Local)?)? {
            self.start_links(LinkTarget::Local)?;
        }
        self.pending_travel = Some((Command::Travel { member, regroup }, wait));
        Ok(true)
    }

    fn send_travel(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        member: String,
        regroup: bool,
        links: Option<&VisitLinks>,
    ) -> Result<(), String> {
        self.package
            .revision
            .check_named_file(&self.package.entry.path)?;
        worker.level_scenes.clear();
        worker.horde_scenes.clear();
        worker.hunt_scenes.clear();
        if regroup {
            self.accept_regroup(&member)?;
        }
        self.local
            .depart(member.clone(), regroup, links, &self.package.revision)?;
        worker.poses.clear_local();
        self.reset_waves(worker, false);
        self.local_links = None;
        self.local_link_error = None;
        connection.discard_replaceable_updates();
        connection.queue_play(PlayMessage::Travel { member, regroup })
    }

    // Queue the exact use-edge pose immediately before the reliable intent.
    // The transport promotes this sample out of its replaceable slot.
    fn send_hunt_pose(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        pose: Pose,
        reset: u64,
    ) -> Result<(), String> {
        worker.poses.clear_local();
        self.last_pose = Instant::now();
        let stamp = self.wave_clock.issue_pose(reset, self.last_pose);
        connection.queue_play(PlayMessage::Pose {
            pose,
            stamp,
            reset,
            wave: None,
        })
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
                let links = self.current_links(LinkTarget::Local);
                self.send_travel(worker, connection, member, regroup, links.as_ref())?;
                return Ok(());
            }
            Command::Arrived(member) => {
                let _changed = self.local.arrive(member.clone())?;
                worker.poses.clear_local();
                self.reset_waves(worker, true);
                self.start_links(LinkTarget::Local)?;
                connection.discard_replaceable_updates();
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
            Command::HuntUse {
                member,
                intent,
                pose,
            } if self.role == Role::Guest
                && self.local.settled() == Some(&member)
                && self.peer.settled() == Some(&member)
                && pose.valid() =>
            {
                self.send_hunt_pose(worker, connection, pose, intent.token.get())?;
                PlayMessage::HuntUse {
                    epoch: self.local.epoch(),
                    intent,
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
            | Command::Regroup
            | Command::DeclineRegroup
            | Command::HuntUse {
                member: _,
                intent: _,
                pose: _,
            }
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
        connection.queue_play(event)
    }

    fn receive(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        control: Control,
    ) -> Result<bool, String> {
        if !matches!(
            control,
            Control::Leave
                | Control::Play {
                    event: PlayMessage::World { packet: _ }
                        | PlayMessage::Horde { epoch: _, scene: _ }
                }
        ) {
            self.all_frames.accept()?;
        }
        match control {
            Control::Play { event } => self.receive_event(worker, connection, event)?,
            Control::Ping => connection.queue_control(&Control::Pong)?,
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
        if self.deferred_peer_travel.is_some()
            && !matches!(
                event,
                PlayMessage::World {
                    packet: WorldPacket::State { epoch: _, frame: _ }
                }
            )
        {
            return self.defer_peer_event(event);
        }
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
                self.receive_travel(worker, connection, member, regroup)?;
            }
            PlayMessage::Arrived { member } => self.receive_arrival(worker, member)?,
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
                connection.queue_play(PlayMessage::RegroupTo { member })?;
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
            PlayMessage::Hunt {
                epoch,
                host_epoch,
                scene,
            } => self.receive_hunt(worker, epoch, host_epoch, scene)?,
            PlayMessage::HuntUse { epoch, intent } => {
                self.receive_hunt_use(worker, epoch, intent)?;
            }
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

    fn receive_travel(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        member: String,
        regroup: bool,
    ) -> Result<(), String> {
        self.travel_frames.accept()?;
        let origin = self
            .peer
            .settled()
            .map(str::to_owned)
            .ok_or("The other player was not in a shared map")?;
        if !super::super::transport::valid_member(&member) || member == origin {
            return Err("Invalid multiplayer travel destination".into());
        }
        if regroup && self.role != Role::Host {
            return Err("The guest cannot approve regrouping".into());
        }
        if let Some(links) = self.current_links(LinkTarget::Peer) {
            return self.complete_peer_travel(worker, connection, member, regroup, &links);
        }
        if let Some(error) = self.link_error(LinkTarget::Peer, &origin, self.peer.epoch()) {
            return Err(format!(
                "The other player's map change could not be verified: {error}"
            ));
        }
        self.deferred_peer_travel = Some(DeferredPeerTravel {
            member,
            regroup,
            wait: LinkWait::new(Instant::now()),
            events: VecDeque::new(),
        });
        Ok(())
    }

    fn complete_peer_travel(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
        member: String,
        regroup: bool,
        links: &VisitLinks,
    ) -> Result<(), String> {
        worker.level_scenes.clear();
        worker.horde_scenes.clear();
        worker.hunt_scenes.clear();
        if regroup {
            if self.role != Role::Host {
                return Err("The guest cannot approve regrouping".into());
            }
            self.accept_regroup(&member)?;
        }
        let departed = self
            .peer
            .settled()
            .map(str::to_owned)
            .ok_or("The other player was not in a shared map")?;
        let departed_epoch = self.peer.epoch();
        worker.poses.replace_peer(None);
        self.package
            .revision
            .check_named_file(&self.package.entry.path)?;
        self.peer
            .depart(member, regroup, Some(links), &self.package.revision)?;
        self.peer_links = None;
        self.peer_link_error = None;
        self.reset_waves(worker, false);
        worker.poses.set_visit(PeerVisit::Travelling);
        connection.discard_scene_updates();
        worker.emit(SessionEvent::WorldDeparted {
            member: departed,
            epoch: departed_epoch,
        })
    }

    fn advance_deferred_peer_travel(
        &mut self,
        worker: &Worker,
        connection: &mut Connection<'_>,
    ) -> Result<(), String> {
        let Some(deferred_state) = self.deferred_peer_travel.as_ref() else {
            return Ok(());
        };
        let member = deferred_state.member.clone();
        let regroup = deferred_state.regroup;
        if let Some(links) = self.current_links(LinkTarget::Peer) {
            let deferred = self
                .deferred_peer_travel
                .take()
                .ok_or("The deferred multiplayer travel disappeared")?;
            self.complete_peer_travel(worker, connection, member, regroup, &links)?;
            for event in deferred.events {
                self.receive_event(worker, connection, event)?;
            }
            return Ok(());
        }
        if let Some(origin) = self.peer.settled() {
            let preparation_error = self
                .link_error(LinkTarget::Peer, origin, self.peer.epoch())
                .map(str::to_owned);
            if let Some(reason) = preparation_error {
                self.deferred_peer_travel = None;
                return Err(format!(
                    "The other player's map change could not be verified: {reason}"
                ));
            }
        }
        let completed = self.link_progress(LinkTarget::Peer)?;
        if let Some(deferred) = &mut self.deferred_peer_travel
            && deferred.wait.retry_due(Instant::now(), completed)?
        {
            self.start_links(LinkTarget::Peer)?;
        }
        Ok(())
    }

    fn defer_peer_event(&mut self, event: PlayMessage) -> Result<(), String> {
        let Some(deferred) = self.deferred_peer_travel.as_mut() else {
            return Err("A deferred multiplayer update lost its travel state".into());
        };
        let arrived = deferred
            .events
            .iter()
            .rfind(|queued| deferred_is_arrival(queued) || deferred_is_travel(queued))
            .is_some_and(deferred_is_arrival);
        if deferred_is_travel(&event) && !arrived {
            return Err(
                "The other player changed maps again before the previous visit was ready".into(),
            );
        }
        if deferred_is_arrival(&event) && arrived {
            return Err("The other player arrived twice for one map change".into());
        }
        if !arrived && (deferred_is_visit_update(&event) || deferred_is_epoch_update(&event)) {
            return Ok(());
        }
        if deferred_is_replaceable(&event)
            && let Some(from_back) = deferred
                .events
                .iter()
                .rev()
                .take_while(|queued| deferred_is_replaceable(queued))
                .position(|queued| deferred_coalesces(queued, &event))
        {
            let index = deferred
                .events
                .len()
                .saturating_sub(from_back.saturating_add(1));
            let _previous = deferred.events.remove(index);
        }
        push_deferred(deferred, event)
    }

    fn receive_arrival(&mut self, worker: &Worker, member: String) -> Result<(), String> {
        self.travel_frames.accept()?;
        if self.peer.arrive(member.clone())? {
            self.peer_title = super::super::protocol::map_display_name(&member);
        }
        self.reset_waves(worker, false);
        self.start_links(LinkTarget::Peer)?;
        worker.poses.set_visit(PeerVisit::Settled {
            member,
            title: self.peer_title.clone(),
            epoch: self.peer.epoch(),
        });
        if self.role == Role::Host {
            self.peer_world_entered(worker)?;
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
                host_epoch,
                scene,
            });
        }
        Ok(())
    }

    fn receive_hunt(
        &mut self,
        worker: &Worker,
        epoch: u32,
        host_epoch: u32,
        scene: Box<prop_hunt::Snapshot>,
    ) -> Result<(), String> {
        if self.role != Role::Guest
            || epoch > self.local.epoch()
            || host_epoch > self.peer.epoch()
            || !scene.valid()
        {
            return Err("Invalid Prop Hunt state".into());
        }
        self.hunt_frames.accept()?;
        if epoch == self.local.epoch()
            && host_epoch == self.peer.epoch()
            && let Some(member) = self.local.settled()
            && self.peer.settled() == Some(member)
            && scene.serial > self.last_hunt_scene
        {
            self.last_hunt_scene = scene.serial;
            let mut slot = worker
                .hunt_scenes
                .incoming
                .lock()
                .map_err(|e| e.to_string())?;
            *slot = Some(SceneUpdate {
                member: member.into(),
                epoch,
                host_epoch,
                scene,
            });
        }
        Ok(())
    }

    fn receive_hunt_use(
        &mut self,
        worker: &Worker,
        epoch: u32,
        intent: prop_hunt::Intent,
    ) -> Result<(), String> {
        if self.role != Role::Host || epoch > self.peer.epoch() {
            return Err("Invalid Prop Hunt action".into());
        }
        self.hunt_uses.accept()?;
        if epoch == self.peer.epoch()
            && intent.sequence.get() > self.last_hunt_use
            && let Some(member) = self.peer.settled()
            && self.local.settled() == Some(member)
        {
            self.last_hunt_use = intent.sequence.get();
            if let Some(pose) = worker.poses.peer(member)
                && pose.actor.visit == epoch
                && pose.actor.reset == intent.token.get()
                && pose.received.elapsed() < Duration::from_millis(750)
            {
                worker.emit(SessionEvent::HuntUse {
                    member: member.into(),
                    epoch,
                    intent,
                    pose,
                })?;
            }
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
                    host_epoch: 0,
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
                epoch,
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
                    epoch,
                    intent,
                })
            }
            WorldPacket::State { epoch, frame }
                if self.role == Role::Guest && epoch <= self.local.epoch() && frame.valid() =>
            {
                if frame.is_bulk() {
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

    fn peer_world_entered(&self, worker: &Worker) -> Result<(), String> {
        let member = self.peer.settled().ok_or("A shared map is not ready")?;
        worker.emit(SessionEvent::WorldEntered {
            member: member.into(),
            epoch: self.peer.epoch(),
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
