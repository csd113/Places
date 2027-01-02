//! Per-recipient Prop Hunt state. A visitor may only act on their own link.
//! Roles, connections and hit targets never accompany the visible body list.

mod display;
mod host;
pub(in crate::game) use host::{Arena, Host, Visitor};

use crate::game::session::prop_hunt::Body;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU64;
use std::time::Instant;

#[derive(Default)]
pub struct State {
    pub host: Host,
    pub frame: Snapshot,
    pub received: Option<Instant>,
    pub sent: Option<Instant>,
    pub awaiting_initial_scene: bool,
    pub sequence: u64,
    pub local: Option<Body>,
    pub avatars: crate::game::session::prop_hunt::Avatars,
    pub humans: display::Humans,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Team {
    Hunters,
    Props,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Waiting,
    Setup,
    Hunt,
    Result(Team),
    Reset,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Feedback {
    #[default]
    None,
    Copied,
    Blocked,
    MovementBlocked,
    Miss,
    Found,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Appearance {
    pub feet: [f32; 3],
    pub yaw: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<u32>,
}

impl From<Body> for Appearance {
    fn from(body: Body) -> Self {
        Self {
            feet: body.feet,
            yaw: body.yaw.rem_euclid(std::f32::consts::TAU),
            placement: body.disguise,
        }
    }
}

impl Appearance {
    pub const fn body(self, slot: u8, pitch: f32) -> Body {
        Body {
            slot,
            feet: self.feet,
            yaw: self.yaw,
            pitch,
            disguise: self.placement,
        }
    }

    fn valid(self) -> bool {
        self.feet.into_iter().all(|v| v.abs() <= 100_000.0)
            && (0.0..=std::f32::consts::TAU).contains(&self.yaw)
    }
}

/// Spectating carries a single derived camera without identifying its owner.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case", deny_unknown_fields)]
pub enum View {
    #[default]
    Waiting,
    Player {
        team: Team,
        body: Appearance,
        pitch: f32,
        correction: u64,
    },
    Following {
        eye: [f32; 3],
        yaw: f32,
        pitch: f32,
    },
    Finished {
        team: Team,
    },
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub serial: u64,
    pub round: u64,
    pub phase: Phase,
    pub remaining_ms: u32,
    pub surviving: u8,
    pub view: View,
    pub feedback: Feedback,
    pub visible: [Option<Appearance>; 3],
}

impl Snapshot {
    pub const fn can_move(self) -> bool {
        matches!(
            (self.phase, self.view),
            (
                Phase::Hunt,
                View::Player {
                    team: _,
                    body: _,
                    pitch: _,
                    correction: _
                }
            ) | (
                Phase::Setup,
                View::Player {
                    team: Team::Props,
                    body: _,
                    pitch: _,
                    correction: _
                }
            )
        )
    }

    pub const fn concealed(self) -> bool {
        !self.can_move()
            && !matches!(
                self.view,
                View::Following {
                    eye: _,
                    yaw: _,
                    pitch: _
                }
            )
    }

    pub const fn token(self) -> u64 {
        token(self.round, self.phase)
    }

    pub(super) fn valid(self) -> bool {
        if self.serial == 0
            || self.surviving > 2
            || self.remaining_ms > u32::from(u16::MAX).saturating_mul(1000)
            || self.visible.into_iter().flatten().any(|body| !body.valid())
            || (self.concealed() && self.visible.iter().any(Option::is_some))
        {
            return false;
        }
        match self.view {
            View::Waiting => true,
            View::Finished { team: _ } => matches!(self.phase, Phase::Result(_)),
            View::Following { eye, yaw, pitch } => {
                self.phase == Phase::Hunt
                    && eye.into_iter().all(|v| v.abs() <= 100_010.0)
                    && (0.0..=std::f32::consts::TAU).contains(&yaw)
                    && pitch.abs() <= crate::game::MAX_PITCH
            }
            View::Player {
                team,
                body,
                pitch,
                correction: _,
            } => {
                self.round != 0
                    && matches!(self.phase, Phase::Hunt | Phase::Setup)
                    && body.valid()
                    && pitch.abs() <= crate::game::MAX_PITCH
                    && (team == Team::Props || body.placement.is_none())
            }
        }
    }
}

/// A pose sent while locked cannot be used after release, even in the same round.
const fn token(round: u64, phase: Phase) -> u64 {
    match phase {
        Phase::Setup => round.saturating_mul(2),
        Phase::Hunt => round.saturating_mul(2).saturating_add(1),
        Phase::Waiting | Phase::Result(_) | Phase::Reset => 0,
    }
}

/// The client cannot nominate a player, a disguise or a successful hit.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub sequence: NonZeroU64,
    pub token: NonZeroU64,
}
