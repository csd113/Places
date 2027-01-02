//! Host policy for a single loaded member. Connection zero belongs to the
//! host. All other actors bind to an admitted connection and visit.

use super::{Appearance, Feedback, Phase, Snapshot, Team, View, token};
use crate::engine::game_mode::{PropHuntDef, PropHuntRules};
use crate::game::session::prop_hunt::{Body, World};
use glam::Vec3;
use std::hash::{BuildHasher, RandomState};
use std::time::{Duration, Instant};

const JOIN_WINDOW: Duration = Duration::from_secs(3);
const RESULT: Duration = Duration::from_secs(5);
const RESET: Duration = Duration::from_secs(1);
const NOTICE: Duration = Duration::from_secs(2);
const MAX_POSE_AGE: Duration = Duration::from_millis(750);
const PARTICIPATION_GRACE: Duration = Duration::from_secs(3);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Visitor {
    pub connection: u64,
    pub epoch: u32,
}

pub struct Arena<'a> {
    pub game: &'a crate::game::Game,
    pub items: &'a crate::engine::physics::ItemWorld,
    pub forms: &'a crate::engine::prop_hunt::Forms,
    pub starts: &'a PropHuntDef,
    pub rules: &'a PropHuntRules,
    pub walk_speed: f32,
}

impl Arena<'_> {
    const fn world<'a>(&'a self, players: &'a [Body]) -> World<'a> {
        World {
            game: self.game,
            items: self.items,
            forms: self.forms,
            players,
        }
    }
}

struct Player {
    visitor: Visitor,
    team: Team,
    body: Body,
    alive: bool,
    correction: u64,
    notice: Option<(Feedback, Instant)>,
    accepted: Instant,
    sampled: Instant,
    credit: f32,
}

impl Player {
    fn mobile(&self, phase: Phase) -> bool {
        self.alive && (phase == Phase::Hunt || (phase == Phase::Setup && self.team == Team::Props))
    }

    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.accepted) < MAX_POSE_AGE
    }

    /// The host owns its own body. A guest must return an accepted pose,
    /// including a stationary one, after the initial spawn assignment.
    fn present(&self, now: Instant) -> bool {
        self.visitor.connection == 0
            || now.saturating_duration_since(self.accepted) < PARTICIPATION_GRACE
    }

    const fn notice(&mut self, feedback: Feedback, now: Instant) {
        self.notice = Some((feedback, now));
    }

    /// The travel allowance refills with elapsed host time. Limiting the
    /// accumulated credit prevents a long pause becoming a teleport.
    fn move_to(
        &mut self,
        arena: &Arena<'_>,
        bodies: &[Body],
        claim: Body,
        when: Instant,
        phase: Phase,
    ) -> bool {
        // The socket exposes its latest pose until another arrives. Charge
        // it once, and never reconsider a rejected or pre-release sample.
        if when <= self.sampled {
            return when == self.sampled && when == self.accepted && self.body == claim;
        }
        let delta = when.saturating_duration_since(self.sampled).as_secs_f32();
        self.sampled = when;
        let pace = arena.walk_speed;
        self.credit = pace
            .mul_add(delta, self.credit)
            .min(pace.mul_add(0.35, 0.05));
        let origin = Vec3::from_array(self.body.feet);
        let target = Vec3::from_array(claim.feet);
        let travel = (origin.x - target.x).hypot(origin.z - target.z);
        // Locked Hunters can acknowledge the assigned spawn, never a
        // changed pose. A stationary accepted body already has clearance.
        if self.body != claim
            && (!self.mobile(phase)
                || travel > self.credit
                || !arena.world(bodies).can_move(self.body, claim))
        {
            self.correction = self.correction.saturating_add(1);
            self.notice(Feedback::MovementBlocked, when);
            return false;
        }
        self.accepted = when;
        self.credit -= travel;
        self.body = claim;
        true
    }
}

#[derive(Default)]
pub struct Host {
    seats: RandomState,
    display: RandomState,
    phase: Phase,
    deadline: Option<Instant>,
    round: u64,
    serial: u64,
    players: Vec<Player>,
    bodies: Vec<Body>,
}

impl Host {
    pub const fn token(&self) -> u64 {
        token(self.round, self.phase)
    }

    fn update_bodies(&mut self) {
        self.bodies.clear();
        self.bodies
            .extend(self.players.iter().filter(|p| p.alive).map(|p| p.body));
    }

    fn team_alive(&self, team: Team) -> bool {
        self.players.iter().any(|p| p.alive && p.team == team)
    }

    fn transition(&mut self, phase: Phase, now: Instant, duration: Duration) {
        self.phase = phase;
        self.deadline = now.checked_add(duration);
    }

    fn clear_round(&mut self) {
        self.players.clear();
        self.bodies.clear();
        self.phase = Phase::Waiting;
        self.deadline = None;
    }

    /// A lobby heartbeat can join only the waiting room. During a round,
    /// invalid packets never extend membership. Process the latest genuine
    /// heartbeat before expiring a seat at the scoring boundary.
    pub fn participates(
        &mut self,
        arena: &Arena<'_>,
        visitor: Visitor,
        sample: Option<&super::super::PeerPose>,
        now: Instant,
    ) -> bool {
        match self.phase {
            Phase::Waiting => sample.is_some_and(|pose| {
                pose.actor.visit == visitor.epoch
                    && pose.actor.reset == 0
                    && pose.pose.valid()
                    && now.saturating_duration_since(pose.received) < MAX_POSE_AGE
            }),
            Phase::Setup | Phase::Hunt => {
                if let Some(current) = sample {
                    let _accepted = self.motion(arena, visitor, current);
                }
                let cutoff = self.deadline.map_or(now, |end| now.min(end));
                self.players.iter().any(|player| {
                    player.visitor == visitor && (!player.alive || player.present(cutoff))
                })
            }
            Phase::Result(_) | Phase::Reset => false,
        }
    }

    /// Only a waiting lobby admits players into a round. A late connection
    /// sees a covered waiting view until the next assignment.
    pub fn tick(
        &mut self,
        arena: &Arena<'_>,
        visitors: &[Visitor],
        now: Instant,
    ) -> Result<(), String> {
        self.serial = self
            .serial
            .checked_add(1)
            .ok_or("Prop Hunt snapshot sequence exhausted")?;
        if matches!(self.phase, Phase::Setup | Phase::Hunt) {
            self.players
                .retain(|player| visitors.contains(&player.visitor));
            if !self.team_alive(Team::Hunters) || !self.team_alive(Team::Props) {
                self.clear_round();
                return Ok(());
            }
        }
        if self.phase == Phase::Waiting {
            if visitors.len() < 2 {
                self.deadline = None;
            } else if self.deadline.is_none() {
                self.transition(Phase::Waiting, now, JOIN_WINDOW);
            } else if self.deadline.is_some_and(|end| now >= end) {
                self.start(arena, visitors, now)?;
            }
            return Ok(());
        }
        if self.deadline.is_some_and(|end| now >= end) {
            match self.phase {
                Phase::Setup => {
                    self.transition(
                        Phase::Hunt,
                        now,
                        Duration::from_secs(u64::from(arena.rules.hunt_seconds)),
                    );
                    for player in &mut self.players {
                        player.sampled = now;
                        player.credit = 0.05;
                    }
                }
                Phase::Hunt => self.finish(Team::Props, now),
                Phase::Result(_) => {
                    self.players.clear();
                    self.bodies.clear();
                    self.transition(Phase::Reset, now, RESET);
                }
                Phase::Reset => self.clear_round(),
                Phase::Waiting => {}
            }
        }
        Ok(())
    }

    fn start(
        &mut self,
        arena: &Arena<'_>,
        visitors: &[Visitor],
        now: Instant,
    ) -> Result<(), String> {
        let round = self
            .round
            .checked_add(1)
            .filter(|n| *n <= u64::MAX / 2)
            .ok_or("Prop Hunt round limit reached")?;
        let mut hunters = arena.starts.hunters.iter();
        let mut props = arena.starts.props.iter();
        let mut next = Vec::new();
        self.bodies.clear();
        let mut order = visitors.to_vec();
        order.sort_by_key(|visitor| self.seats.hash_one(visitor));
        for (index, visitor) in order.into_iter().take(arena.starts.capacity()).enumerate() {
            let slot = u8::try_from(index).map_err(|error| error.to_string())?;
            let (team, start) = if index.is_multiple_of(2) == round.is_multiple_of(2) {
                (Team::Props, props.next())
            } else {
                (Team::Hunters, hunters.next())
            };
            let body = arena
                .world(&self.bodies)
                .spawn(start.ok_or("Missing Prop Hunt team start")?, slot)?;
            self.bodies.push(body);
            next.push(Player {
                visitor,
                team,
                body,
                alive: true,
                correction: 0,
                notice: None,
                accepted: now,
                sampled: now,
                credit: 0.05,
            });
        }
        self.players = next;
        // Presentation order must not encode team assignment or connection order.
        self.players
            .sort_by_key(|player| self.display.hash_one((round, player.visitor)));
        self.round = round;
        self.transition(
            Phase::Setup,
            now,
            Duration::from_secs(u64::from(arena.rules.setup_seconds)),
        );
        Ok(())
    }

    /// The host samples the clock before each use. At the exact deadline
    /// survivors win, even when a tag was queued in the same render frame.
    fn open(&self, key: u64, now: Instant) -> bool {
        key != 0 && self.token() == key && self.deadline.is_some_and(|end| now < end)
    }

    pub fn motion(
        &mut self,
        arena: &Arena<'_>,
        visitor: Visitor,
        sample: &super::super::PeerPose,
    ) -> bool {
        let now = Instant::now();
        if !self.open(sample.actor.reset, now)
            || sample.actor.visit != visitor.epoch
            || now.saturating_duration_since(sample.received) >= MAX_POSE_AGE
        {
            return false;
        }
        self.move_player(arena, visitor, sample.pose, sample.received)
    }

    pub fn move_player(
        &mut self,
        arena: &Arena<'_>,
        visitor: Visitor,
        pose: super::super::Pose,
        when: Instant,
    ) -> bool {
        if !pose.valid() || !self.open(self.token(), when) {
            return false;
        }
        self.update_bodies();
        let Some(player) = self
            .players
            .iter_mut()
            .find(|p| p.visitor == visitor && p.alive && p.present(when))
        else {
            return false;
        };

        let claim = Body {
            slot: player.body.slot,
            feet: pose.feet().to_array(),
            yaw: pose.yaw(),
            pitch: pose.pitch(),
            disguise: player.body.disguise,
        };
        player.move_to(arena, &self.bodies, claim, when, self.phase)
    }

    pub fn act(&mut self, arena: &Arena<'_>, visitor: Visitor, key: u64, now: Instant) {
        if !self.open(key, now) {
            return;
        }
        self.update_bodies();
        let Some(actor) = self
            .players
            .iter()
            .find(|p| p.visitor == visitor && p.mobile(self.phase))
        else {
            return;
        };
        if !actor.fresh(now) {
            return;
        }
        let world = arena.world(&self.bodies);
        let body = actor.body;
        let feedback = match actor.team {
            Team::Props => match world.pick(body) {
                Ok(index) => {
                    if let Some(player) = self.players.iter_mut().find(|p| p.visitor == visitor) {
                        player.body.disguise = Some(index);
                    }
                    Feedback::Copied
                }
                Err(_) => Feedback::Blocked,
            },
            Team::Hunters => {
                if let Ok(target) = world.tag(body)
                    && let Some(victim) = self.players.iter_mut().find(|player| {
                        player.body.slot == target && player.team == Team::Props && player.alive
                    })
                {
                    victim.alive = false;
                    victim.body.disguise = None;
                    if !self.team_alive(Team::Props) {
                        self.finish(Team::Hunters, now);
                    }
                    Feedback::Found
                } else {
                    Feedback::Miss
                }
            }
        };
        if let Some(player) = self.players.iter_mut().find(|p| p.visitor == visitor) {
            player.notice(feedback, now);
        }
    }

    fn finish(&mut self, winners: Team, now: Instant) {
        if self.phase != Phase::Hunt {
            return;
        }
        for player in &mut self.players {
            player.body.disguise = None;
            player.notice = None;
        }
        self.transition(Phase::Result(winners), now, RESULT);
    }

    pub fn snapshot(&self, visitor: Visitor, now: Instant) -> Snapshot {
        let mut projection = Snapshot {
            serial: self.serial,
            round: self.round,
            phase: self.phase,
            remaining_ms: self.deadline.map_or(0, |end| {
                u32::try_from(end.saturating_duration_since(now).as_millis()).unwrap_or(u32::MAX)
            }),
            surviving: u8::try_from(
                self.players
                    .iter()
                    .filter(|p| p.team == Team::Props && p.alive)
                    .count(),
            )
            .unwrap_or(0),
            ..Snapshot::default()
        };
        let Some(player) = self.players.iter().find(|p| p.visitor == visitor) else {
            return projection;
        };
        if matches!(self.phase, Phase::Result(_)) {
            projection.view = View::Finished { team: player.team };
            return projection;
        }
        let owner = if player.alive {
            projection.view = View::Player {
                team: player.team,
                body: Appearance::from(player.body),
                pitch: player.body.pitch,
                correction: player.correction,
            };
            if !player.mobile(self.phase) {
                return projection;
            }
            if let Some((feedback, at)) = player.notice
                && now.saturating_duration_since(at) < NOTICE
            {
                projection.feedback = feedback;
            }
            player
        } else {
            let Some(follow) = self
                .players
                .iter()
                .find(|p| p.team == Team::Hunters && p.alive && p.fresh(now))
            else {
                return projection;
            };
            let feet = Vec3::from_array(follow.body.feet);
            projection.view = View::Following {
                eye: [feet.x, feet.y + crate::game::EYE_HEIGHT, feet.z],
                yaw: follow.body.yaw,
                pitch: follow.body.pitch,
            };
            follow
        };
        for (slot, other) in projection.visible.iter_mut().zip(
            self.players
                .iter()
                .filter(|p| p.alive && p.visitor != owner.visitor),
        ) {
            // A copied model uses its authored pose. Do not disclose where
            // a concealed player is looking through the visual projection.
            let mut visible = Appearance::from(other.body);
            if visible.placement.is_some() {
                visible.yaw = 0.0;
            }
            *slot = Some(visible);
        }
        projection
    }
}
