//! Per-agent state, memory and pose selection.

use super::{
    AiBehavior, AiDef, AiOutcome, Perceived, PredatorSearchMemory, controller, doors, movement,
    senses, tasks,
};
use crate::engine::entities::id::EntityHandle;
use crate::engine::entities::sequences::AfterMove;
use crate::engine::entity::PoseCue;
use crate::engine::nav::{NavAgentProfile, NavBounds, NavScratch, Path};
use glam::Vec3;

/// One agent's state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AiState {
    /// Nothing to do.
    Idle,
    /// Walking to a chosen destination, then idling.
    Wander {
        /// Current destination.
        destination: Vec3,
    },
    /// Following a target at a distance.
    Follow {
        /// The followed entity.
        target: EntityHandle,
    },
    /// Running from a threat.
    Flee {
        /// The threat, when one is perceived.
        threat: Option<EntityHandle>,
        /// Current escape destination.
        destination: Vec3,
    },
    /// Running along a verified route to an authored shelter.
    Hide {
        /// Reachable feet position at the shelter.
        destination: Vec3,
    },
    /// At the shelter, invisible for a bounded hold.
    Hidden,
    /// Walking back to the point where the shelter retreat began.
    Return {
        /// Reachable pre-retreat feet position.
        destination: Vec3,
    },
    /// Walking to the last heard or seen point.
    Investigate {
        /// Where to look.
        point: Vec3,
    },
    /// Closing on a target.
    Pursue {
        /// The pursued entity.
        target: EntityHandle,
    },
    /// The catch has fired; locomotion is frozen for the presentation.
    Catch {
        /// The caught entity.
        target: EntityHandle,
    },
    /// A running sequence owns this entity's motion.
    Scripted,
    /// Caught by a predator; immobilized.
    Caught,
}

impl AiState {
    /// The stable name, used by `ai_state` events and diagnostics.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Wander { destination: _ } => "wander",
            Self::Follow { target: _ } => "follow",
            Self::Flee {
                threat: _,
                destination: _,
            } => "flee",
            Self::Hide { destination: _ } => "hide",
            Self::Hidden => "hidden",
            Self::Return { destination: _ } => "return",
            Self::Investigate { point: _ } => "investigate",
            Self::Pursue { target: _ } => "pursue",
            Self::Catch { target: _ } => "catch",
            Self::Scripted => "scripted",
            Self::Caught => "caught",
        }
    }

    /// True when the state moves the agent.
    #[must_use]
    pub const fn is_moving(self) -> bool {
        matches!(
            self,
            Self::Wander { destination: _ }
                | Self::Follow { target: _ }
                | Self::Flee {
                    threat: _,
                    destination: _
                }
                | Self::Investigate { point: _ }
                | Self::Pursue { target: _ }
                | Self::Hide { destination: _ }
                | Self::Return { destination: _ }
        )
    }
}

/// One agent's runtime state.
#[derive(Debug)]
pub struct AiAgent {
    /// The entity this agent drives.
    pub handle: EntityHandle,
    /// Shared motion arbitration and task continuation state.
    pub controller: controller::Controller,
    /// State retained while a sequence owns motion.
    pub sequence_state: Option<AiState>,
    pub(super) after_script_move: Option<AfterMove>,
    /// Bounded last-known target memory; never updated from live target lookup.
    pub last_known: Option<Perceived>,
    pub last_seen_at: f32,
    /// Bounded observed search intent; contains no live target position/handle.
    pub search: Option<PredatorSearchMemory>,
    pub task_clip: Option<String>,
    pub(super) fetch_grip: tasks::FetchGrip,
    pub(crate) pose_dirty: controller::PoseInvalidation,
    pub next_task_sense: f32,
    pub sense_memory: Vec<senses::SenseMemory>,
    /// The authored id, for events and the renderer handoff.
    pub instance_id: String,
    /// Authored definition.
    pub def: AiDef,
    /// Physical navigation profile.
    pub profile: NavAgentProfile,
    /// Baked class index once a mesh is available.
    pub class: Option<usize>,
    /// Current state.
    pub state: AiState,
    /// Live position (feet).
    pub position: Vec3,
    /// Live yaw in degrees.
    pub yaw_degrees: f32,
    /// Authored position, restored by a reset.
    pub home: Vec3,
    /// Authored yaw, restored by a reset.
    pub home_yaw: f32,
    /// Ordinary idle post currently reached by passive floor motion. Reset
    /// and explicit `ReturnHome` still use the authored home above.
    pub(super) carried_idle_post: Option<Vec3>,
    /// The current route, reused across frames.
    pub path: Path,
    /// The goal the current path was built for.
    pub path_goal: Option<Vec3>,
    /// Seconds since the path was built or the last attempt started.
    pub path_age: f32,
    /// When the last path attempt failed, on the agent clock.
    pub path_failed_at: Option<f32>,
    /// Agent clock of the last actual search, independent of route invalidation.
    pub last_path_attempt_at: f32,
    /// Number of bounded searches performed for diagnostics.
    pub path_queries: u64,
    /// Explicit developer inspection destination, using the ordinary planner.
    pub navigation_goal: Option<Vec3>,
    /// Explicit script speed for the current collision-respecting navigation goal.
    pub navigation_speed: Option<f32>,
    /// Opt-in combat facing; also enables acceleration and turn-aware travel.
    pub combat_facing: Option<Vec3>,
    /// Authored index of a narrow Horde opening to yield at this tick.
    pub(super) queued_door: Option<usize>,
    /// The goal whose route was already walked to its end. An empty path for
    /// this goal is arrival, not a reason to plan again.
    pub path_done_goal: Option<Vec3>,
    /// The waypoint index the follower is walking toward.
    pub current_waypoint: usize,
    /// True when the entity was spawned at runtime and moves through the
    /// dynamic render key rather than the baked prop transform.
    pub spawned: bool,
    /// The role tag this agent advertises (owned copy of `def.role`).
    pub role: Option<String>,
    /// A one-time report flag for an agent that cannot navigate.
    pub reported_unplaced: bool,
    /// Current locomotion speed, for the animation bridge.
    pub speed_mps: f32,
    /// Seconds stuck against collision while trying to move.
    pub stuck_seconds: f32,
    pub(super) stuck_anchor: Vec3,
    /// Seconds until a wander/idle agent picks another destination.
    pub wait_remaining: f32,
    /// Seconds until this agent may catch again.
    pub catch_cooldown: f32,
    /// True once this agent has been caught.
    pub caught: bool,
    /// Agent-local clock, advanced by the simulation delta.
    pub clock: f32,
    /// When perception last ran, on the agent clock.
    pub last_perception_at: f32,
    /// When movement noise was last released, on the agent clock.
    pub last_noise_at: f32,
    /// Last perceived contact, refreshed by staggered checks.
    pub contact: Option<Perceived>,
    /// A remembered point of interest (a heard stimulus).
    pub interest: Option<Vec3>,
    /// The door version the current path was planned against.
    pub path_door_version: u64,
    pub(super) opening_door: Option<doors::Approach>,
    /// Agent-local pathfinding scratch, reused across queries.
    pub scratch: NavScratch,
    /// Deterministic phase for staggered perception.
    pub perception_phase: u32,
    /// Position the shelter retreat returns to without teleporting.
    pub shelter_return: Option<Vec3>,
    /// Seconds left in a bounded hidden hold.
    pub hidden_remaining: f32,
    /// Prevents immediate re-entry while emerging from a shelter.
    pub shelter_cooldown: f32,
    /// A budgeted shelter sweep, held at one origin until every anchor is compared.
    pub(super) shelter_search: Option<ShelterSearch>,
    /// Shared visible-light response temporarily holds locomotion and faces this point.
    /// The original behavior state, path and timers remain intact.
    pub light_look_target: Option<Vec3>,
}

#[derive(Debug)]
pub(super) struct ShelterSearch {
    pub(super) origin: Vec3,
    pub(super) door_version: u64,
    pub(super) cursor: usize,
    pub(super) best: Option<(f32, Vec3, Path)>,
}

impl AiAgent {
    pub(crate) fn has_held_seat(&self) -> bool {
        self.controller.active.is_some_and(|token| {
            self.controller
                .runs
                .iter()
                .any(|run| run.token == token && run.progress.status == "seated")
        })
    }

    pub(super) fn converse(&mut self, eye: Vec3, delta: f32, out: &mut AiOutcome) {
        if self.speed_mps > 0.0 {
            self.speed_mps = 0.0;
            out.cues_changed = true;
        }
        // Seated actors keep the chair socket and yaw. Only their head
        // layer looks at the listener. Standing actors turn in place.
        if !self.has_held_seat() {
            let direction = Vec3::new(
                eye.x - self.position.x,
                eye.y - self.position.y,
                eye.z - self.position.z,
            );
            if direction.x.hypot(direction.z) > 0.05 {
                let heading = direction.x.atan2(direction.z);
                let from = self.yaw_degrees.to_radians();
                let yaw = crate::engine::entity::turn_toward(
                    from,
                    heading,
                    (240.0_f32 * delta).to_radians(),
                )
                .to_degrees();
                if yaw.to_bits() != self.yaw_degrees.to_bits() {
                    self.yaw_degrees = yaw;
                    out.moved
                        .push((self.handle, self.position, yaw, self.spawned));
                }
            }
        }
    }

    /// The cue this agent's locomotion state maps to.
    #[must_use]
    pub fn cue(&self) -> PoseCue {
        let clip = if self.speed_mps > 0.01 {
            self.def.move_clip.as_ref()
        } else {
            self.def.idle_clip.as_ref()
        };
        clip.map_or_else(
            || movement::cue_for(self.state, self.speed_mps),
            |name| PoseCue::Clip {
                name: name.clone(),
                once: false,
                paused: false,
            },
        )
    }

    /// Opacity contributed by a completed shelter retreat.
    #[must_use]
    pub const fn opacity(&self) -> f32 {
        if matches!(self.state, AiState::Hidden) {
            0.0
        } else {
            1.0
        }
    }

    pub(super) const fn reset_stuck(&mut self) {
        self.stuck_seconds = 0.0;
        self.stuck_anchor = self.position;
    }

    pub(super) fn bounds(&self) -> Option<NavBounds> {
        self.def
            .home_bounds
            .map(|area| area.nav_bounds(self.profile.radius))
    }

    pub(super) fn in_wander_radius(&self, point: Vec3) -> bool {
        (point.x - self.home.x).hypot(point.z - self.home.z) <= self.def.wander_radius
    }

    pub(super) const fn ordinary_wandering(&self) -> bool {
        matches!(self.state, AiState::Wander { destination: _ })
            && !(matches!(self.def.behavior, AiBehavior::Predator) && self.search.is_some())
    }

    pub(super) fn allows_position(&self, point: Vec3) -> bool {
        self.bounds().is_none_or(|bounds| bounds.contains(point))
            && (!self.ordinary_wandering() || self.in_wander_radius(point))
    }

    #[must_use]
    pub const fn authored_pose(&self) -> bool {
        self.frozen() || self.task_clip.is_some()
    }
    /// True when this agent should be immobilized.
    #[must_use]
    pub const fn frozen(&self) -> bool {
        matches!(
            self.state,
            AiState::Catch { target: _ } | AiState::Caught | AiState::Scripted
        )
    }
}
