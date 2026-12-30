//! Bounded gameplay values and archive-scoped peer travel.

use super::{PlayerName, display_character, package::SourceMap};
use crate::engine::package::world::PackageRevision;
use crate::engine::scene::{LocomotionSnapshot, LocomotionState};
use crate::game::{Game, player_colour::PlayerColour, player_model::HandAction};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

pub(in crate::game) const CHAT_BYTES: usize = 120;

#[derive(Debug, PartialEq, Eq)]
pub(in crate::game) struct ChatText(String);

impl ChatText {
    pub(in crate::game) fn parse(text: &str) -> Option<Self> {
        let trimmed = text.trim_matches(' ');
        (!trimmed.is_empty()
            && trimmed.len() <= CHAT_BYTES
            && trimmed.chars().all(display_character))
        .then(|| Self(trimmed.to_owned()))
    }

    pub(in crate::game) fn append(draft: &mut String, text: &str) {
        draft.extend(
            text.chars()
                .filter(|ch| display_character(*ch))
                .take(CHAT_BYTES.saturating_sub(draft.len())),
        );
    }

    pub(in crate::game) fn as_str(&self) -> &str {
        &self.0
    }

    pub(super) fn into_string(self) -> String {
        self.0
    }
}

#[derive(Clone, Copy)]
pub(super) struct Colours {
    pub(super) host: PlayerColour,
    pub(super) guest: PlayerColour,
}

impl Colours {
    pub(super) fn choose(host: PlayerColour, preferred_guest: PlayerColour) -> Self {
        let distance = |colour: PlayerColour| {
            Vec3::from_array(host.linear_rgb())
                .distance_squared(Vec3::from_array(colour.linear_rgb()))
        };
        let guest = if distance(preferred_guest) >= 0.025 {
            preferred_guest
        } else {
            std::iter::successors(Some(host.step(1)), |colour| Some(colour.step(1)))
                .take(8)
                .max_by(|a, b| distance(*a).total_cmp(&distance(*b)))
                .unwrap_or(preferred_guest)
        };
        Self { host, guest }
    }
}

pub(in crate::game) struct Peer {
    pub(in crate::game) name: PlayerName,
    pub(in crate::game) local_colour: PlayerColour,
    pub(in crate::game) remote_colour: PlayerColour,
    pub(super) source: SourceMap,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Stance {
    Idle,
    Walking,
    Crouching,
    CrouchWalking,
    Airborne,
    Swimming,
    SurfaceSwimming,
}

impl From<LocomotionState> for Stance {
    fn from(value: LocomotionState) -> Self {
        match value {
            LocomotionState::Idle => Self::Idle,
            LocomotionState::Walking => Self::Walking,
            LocomotionState::Crouching => Self::Crouching,
            LocomotionState::CrouchWalking => Self::CrouchWalking,
            LocomotionState::Airborne => Self::Airborne,
            LocomotionState::Swimming => Self::Swimming,
            LocomotionState::SurfaceSwimming => Self::SurfaceSwimming,
        }
    }
}

impl From<Stance> for LocomotionState {
    fn from(value: Stance) -> Self {
        match value {
            Stance::Idle => Self::Idle,
            Stance::Walking => Self::Walking,
            Stance::Crouching => Self::Crouching,
            Stance::CrouchWalking => Self::CrouchWalking,
            Stance::Airborne => Self::Airborne,
            Stance::Swimming => Self::Swimming,
            Stance::SurfaceSwimming => Self::SurfaceSwimming,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct Pose {
    feet: [f32; 3],
    yaw: f32,
    speed: f32,
    stance: Stance,
    #[serde(default)]
    pitch: f32,
    #[serde(default)]
    tool: crate::game::tools::EquippedTool,
    #[serde(default)]
    flashlight: bool,
    // A replaceable visual sample, never an item lease, hit or interaction request.
    #[serde(default, skip_serializing_if = "resting_hands")]
    pub(super) hands: HandAction,
}

fn resting_hands(hands: &HandAction) -> bool {
    *hands == HandAction::default()
}

impl Pose {
    pub(in crate::game) fn from_game(
        game: &Game,
        tool: crate::game::tools::EquippedTool,
        flashlight: bool,
        hands: HandAction,
    ) -> Self {
        let steps = game.locomotion_snapshot();
        Self {
            feet: [
                game.player_position.x,
                game.feet_y(),
                game.player_position.z,
            ],
            yaw: game.player_yaw.rem_euclid(std::f32::consts::TAU),
            speed: steps.speed.clamp(0.0, 100.0),
            stance: steps.state.into(),
            pitch: game
                .player_pitch
                .clamp(-crate::game::MAX_PITCH, crate::game::MAX_PITCH),
            tool,
            flashlight,
            hands,
        }
    }

    pub(super) fn valid(self) -> bool {
        self.feet.iter().all(|axis| axis.abs() <= 100_000.0)
            && (0.0..=std::f32::consts::TAU).contains(&self.yaw)
            && (0.0..=100.0).contains(&self.speed)
            && self.pitch.is_finite()
            && self.pitch.abs() <= crate::game::MAX_PITCH
            && self.hands.valid(self.tool, self.eye())
    }

    pub(in crate::game) const fn feet(self) -> Vec3 {
        Vec3::from_array(self.feet)
    }

    pub(in crate::game) const fn yaw(self) -> f32 {
        self.yaw
    }

    pub(super) const fn pitch(self) -> f32 {
        self.pitch
    }

    pub(in crate::game) const fn tool(self) -> crate::game::tools::EquippedTool {
        self.tool
    }

    pub(in crate::game) const fn flashlight(self) -> bool {
        self.flashlight
    }

    pub(in crate::game) fn locomotion(self) -> LocomotionSnapshot {
        LocomotionSnapshot {
            // A standing jump has no horizontal speed. Keep its transmitted stance.
            state: self.stance.into(),
            speed: self.speed,
        }
    }

    /// The eye offset used by the remote beam and observer-facing pose.
    pub(in crate::game) fn eye(self) -> Vec3 {
        let feet = self.feet();
        let height = match self.stance {
            Stance::Crouching | Stance::CrouchWalking => crate::game::CROUCH_EYE_HEIGHT,
            Stance::Idle
            | Stance::Walking
            | Stance::Airborne
            | Stance::Swimming
            | Stance::SurfaceSwimming => crate::game::EYE_HEIGHT,
        };
        Vec3::new(feet.x, feet.y + height, feet.z)
    }

    pub(in crate::game) fn view_direction(self) -> Vec3 {
        let (sin_pitch, cos_pitch) = self.pitch.sin_cos();
        let (sin_yaw, cos_yaw) = self.yaw.sin_cos();
        Vec3::new(sin_yaw * cos_pitch, sin_pitch, -cos_yaw * cos_pitch)
    }
}

#[derive(Clone)]
pub(in crate::game) struct PeerPose {
    pub(in crate::game) member: String,
    pub(in crate::game) pose: Pose,
    pub(in crate::game) received: Instant,
    pub(super) actor: super::wave::Actor,
}

#[derive(Default)]
pub(super) enum RegroupGrant {
    #[default]
    Idle,
    Waiting,
    Approved(String),
}

impl RegroupGrant {
    pub(super) fn request(&mut self) -> bool {
        if matches!(self, Self::Idle) {
            *self = Self::Waiting;
            true
        } else {
            false
        }
    }

    pub(super) fn receive_reply(
        &mut self,
        member: Option<&str>,
        host_member: Option<&str>,
    ) -> Result<(), String> {
        if !matches!(self, Self::Waiting) {
            return Err("Unexpected multiplayer regroup message".into());
        }
        if member != host_member {
            return Err("The regroup destination is not the host's current map".into());
        }
        // The host can still own this grant if we reached the map on our own
        // while its reply was in transit. The app must consume or decline it.
        *self = member.map_or(Self::Idle, |target| Self::Approved(target.into()));
        Ok(())
    }

    pub(super) fn use_for(&mut self, member: &str) -> bool {
        matches!(self, Self::Approved(target) if target == member) && self.decline()
    }

    pub(super) fn decline(&mut self) -> bool {
        if matches!(self, Self::Approved(_)) {
            *self = Self::Idle;
            true
        } else {
            false
        }
    }
}

#[derive(Clone)]
pub(in crate::game) enum PeerVisit {
    Settled {
        member: String,
        title: String,
        epoch: u32,
    },
    Travelling,
}

impl PeerVisit {
    pub(in crate::game) fn is_here(&self, id: &str) -> bool {
        matches!(self, Self::Settled { member, title: _, epoch: _ } if member == id)
    }

    pub(in crate::game) fn matches(&self, id: &str, epoch: u32) -> bool {
        matches!(self, Self::Settled { member, title: _, epoch: here } if member == id && *here == epoch)
    }

    pub(in crate::game) fn title(&self) -> &str {
        match self {
            Self::Settled {
                member: _,
                title,
                epoch: _,
            } => title,
            Self::Travelling => "Changing maps",
        }
    }
}

/// Only completed archive operations renew this wait. A stalled read gets
/// one fresh attempt within the original travel budget.
pub(super) struct LinkWait {
    started: Instant,
    advanced: Instant,
    completed: usize,
    retried: bool,
}

impl LinkWait {
    pub(super) const fn new(now: Instant) -> Self {
        Self {
            started: now,
            advanced: now,
            completed: 0,
            retried: false,
        }
    }

    pub(super) fn retry_due(&mut self, now: Instant, completed: usize) -> Result<bool, String> {
        if now.saturating_duration_since(self.started) >= Duration::from_secs(60) {
            return Err("Shared map link preparation exceeded the travel deadline".into());
        }
        if completed > self.completed {
            self.completed = completed;
            self.advanced = now;
        }
        if now.saturating_duration_since(self.advanced) < Duration::from_secs(15) {
            return Ok(false);
        }
        if self.retried {
            return Err("Shared map link preparation stopped making progress".into());
        }
        self.retried = true;
        self.completed = 0;
        self.advanced = now;
        Ok(true)
    }
}

/// Exact-revision link metadata for one settled visit. It is prepared on a
/// worker thread, then applied only while the member and epoch still match.
#[derive(Clone)]
pub(super) struct VisitLinks {
    member: String,
    epoch: u32,
    revision: PackageRevision,
    links: Vec<String>,
    verified: BTreeSet<String>,
    members: BTreeSet<String>,
    title: String,
}

impl VisitLinks {
    pub(super) const fn new(
        member: String,
        epoch: u32,
        revision: PackageRevision,
        links: Vec<String>,
        verified: BTreeSet<String>,
        members: BTreeSet<String>,
        title: String,
    ) -> Self {
        Self {
            member,
            epoch,
            revision,
            links,
            verified,
            members,
            title,
        }
    }

    pub(super) fn title(&self) -> &str {
        &self.title
    }

    pub(super) fn matches(&self, member: &str, epoch: u32, revision: &PackageRevision) -> bool {
        self.member == member && self.epoch == epoch && self.revision.same_archive(revision)
    }

    fn allows(&self, member: &str, regroup: bool) -> Result<(), String> {
        // A regroup destination comes from the other player's settled visit
        // and is separately checked against the granted target. It need not be
        // a direct link from this origin, but it must still be declared by the
        // exact archive revision.
        if regroup {
            return if self.members.contains(member) {
                Ok(())
            } else {
                Err("The regroup destination is unavailable in the shared package".into())
            };
        }
        if !self.links.iter().any(|link| link == member) {
            return Err("Multiplayer travel must follow a link in the shared package".into());
        }
        if !self.verified.contains(member) {
            return Err("The linked multiplayer map is unavailable in the shared package".into());
        }
        Ok(())
    }
}

/// A peer can arrive only at its approved destination or return to the still
/// resident origin after canceling or failing a load.
pub(super) struct Visit {
    member: String,
    moving: Option<String>,
    epoch: u32,
}

impl Visit {
    pub(super) const fn new(member: String) -> Self {
        Self {
            member,
            moving: None,
            epoch: 0,
        }
    }

    pub(super) fn settled(&self) -> Option<&str> {
        self.moving.is_none().then_some(self.member.as_str())
    }

    pub(super) const fn epoch(&self) -> u32 {
        self.epoch
    }

    pub(super) fn depart(
        &mut self,
        member: String,
        regroup: bool,
        links: Option<&VisitLinks>,
        revision: &PackageRevision,
    ) -> Result<(), String> {
        let origin = self
            .settled()
            .ok_or("A multiplayer map change is already in progress")?;
        if !super::transport::valid_member(&member) || member == origin {
            return Err("Invalid multiplayer travel destination".into());
        }
        links
            .filter(|metadata| metadata.matches(origin, self.epoch, revision))
            .ok_or("The shared map links are still being prepared")?
            .allows(&member, regroup)?;
        self.moving = Some(member);
        Ok(())
    }

    pub(super) fn arrive(&mut self, member: String) -> Result<bool, String> {
        let target = self.moving.take().ok_or("Unexpected multiplayer arrival")?;
        if member != self.member && member != target {
            return Err("The player arrived at an unapproved multiplayer map".into());
        }
        let changed = member != self.member;
        self.member = member;
        self.epoch = self.epoch.saturating_add(1);
        Ok(changed)
    }
}
