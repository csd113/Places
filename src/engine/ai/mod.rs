//! The shared AI framework: typed behavior definitions, perception, a state
//! machine, and navigation-assisted locomotion.
//!
//! One authored `ai` component turns any entity with a `nav_agent` into an
//! agent. The framework never branches on a model, a map or an instance id:
//! behavior comes from the authored definition, threat/target relationships
//! from role tags matched against `reacts_to`, and movement from the baked
//! navigation mesh plus the same collision rules the player uses.
//!
//! ```text
//! authored AiDef --> AiWorld (one AiAgent per entity)
//!                       | perception: sight (range/FOV/LOS) + hearing (stimuli)
//!                       | states: Idle Wander Follow Flee Investigate Pursue Catch
//!                       | queries: NavMesh path/nearest, doors through Doors
//!                       v
//!              AiOutcome: transform updates, typed events, stimuli, door requests
//! ```
//!
//! The world owns [`AiWorld`] and applies its outcome; the AI itself never
//! touches component tables or the renderer, which keeps a decision, a move
//! and an event reproducible from the same inputs.

// Preserve exact sentinel comparisons, floating-point operation order and
// cohesive geometry/query stages. Numeric conversions and integer arithmetic
// are audited at their local expressions instead of exempting the module.
mod agent;
pub mod authoring;
pub mod controller;
mod decisions;
mod definition;
mod doors;
pub mod movement;
pub mod perception;
mod search;
pub mod senses;
pub mod tasks;
pub mod travel;

pub use agent::{AiAgent, AiState};
use decisions::{
    at_home, decide, decide_idler, returning_to_post, skip_wander_projection,
    wander_route_in_bounds,
};
pub use definition::{AiBehavior, AiDef, AiHomeBounds};

use glam::Vec3;
use std::collections::HashMap;
use std::ops::RangeInclusive;

use crate::engine::collision::WallAabb;
use crate::engine::collision_index::CollisionIndex;
use crate::engine::door::Doors;
use crate::engine::entities::events::EventKind;
use crate::engine::entities::id::EntityHandle;
use crate::engine::entities::sequences::AfterMove;
use crate::engine::level::{WalkableCeiling, WalkableFloor};
use crate::engine::nav::{NavAgentProfile, NavDoorState, NavMesh, NavScratch, Path, PathQuery};

use movement::{AgentMove, MoveStep};
use perception::Stimulus;
pub use search::Memory as PredatorSearchMemory;

pub use perception::{Perceived, Stimulus as AiStimulus, sight_clear};

pub(crate) const NAVIGATION_OVERRIDE_SPEED_MPS: RangeInclusive<f32> = 0.05..=8.0;

/// One other agent, as the AI needs to see it.
#[derive(Debug, Clone)]
pub struct AiTarget {
    /// Entity handle.
    pub handle: EntityHandle,
    /// Authored/runtime id.
    pub instance_id: String,
    /// Advertised role tag.
    pub role: Option<String>,
    /// The target's behavior.
    pub behavior: AiBehavior,
    /// Live feet position.
    pub position: Vec3,
    /// Body radius.
    pub radius: f32,
    /// Body height.
    pub height: f32,
    /// True when the target has already been caught.
    pub caught: bool,
}

impl From<&AiAgent> for AiTarget {
    fn from(agent: &AiAgent) -> Self {
        Self {
            handle: agent.handle,
            instance_id: agent.instance_id.clone(),
            role: agent.role.clone(),
            behavior: agent.def.behavior,
            position: agent.position,
            radius: agent.profile.radius,
            height: agent.profile.height,
            caught: agent.caught || matches!(agent.state, AiState::Hidden),
        }
    }
}

/// Everything one AI tick reads.
pub struct AiTickContext<'a> {
    /// Simulation delta in seconds.
    pub delta: f32,
    /// Simulation time in seconds, for stimulus ages.
    pub sim_time: f32,
    /// The installed navigation mesh, when the package has one.
    pub nav: Option<&'a NavMesh>,
    /// Live door state.
    pub doors: &'a Doors,
    /// Bumped whenever a door phase or lock changes, for cheap invalidation.
    pub door_version: u64,
    /// Static collision boxes.
    pub walls: &'a [WallAabb],
    /// Live door leaf colliders, already rebuilt for this tick.
    pub leaves: &'a [crate::engine::collision::DoorCollider],
    /// Spatial index over `walls`.
    pub index: &'a CollisionIndex,
    /// The walkable floor model the mover follows.
    pub floor: &'a WalkableFloor,
    /// Cached authored ceilings for exact off-centre body clearance.
    pub ceiling: &'a WalkableCeiling,
    /// Every live agent, including this world's, as targets.
    pub targets: &'a [AiTarget],
    /// Live stimuli.
    pub stimuli: &'a [Stimulus],
    /// Entities whose motion a running sequence owns this tick.
    pub scripted: &'a [EntityHandle],
    /// Physical boxes that obstruct NPC planning and locomotion.
    pub obstacles: &'a [WallAabb],
    /// All live physics item boxes, including loose props, for sight and reach.
    pub sight_obstacles: &'a [WallAabb],
    /// Solver keys in the same order as sight obstacles, or empty for unkeyed bounds.
    pub sight_obstacle_keys: &'a [u64],
    /// Bounded observed physical/object identities, refreshed at perception cadence.
    pub objects: &'a [tasks::AiObject],
    /// Optional pre-script player-to-actor observation for scripted Patrol.
    pub player_sight: Option<&'a dyn Fn(EntityHandle) -> bool>,
    pub use_acks: &'a [tasks::UseAck],
}

impl AiTickContext<'_> {
    /// The target with `handle`, if any.
    #[must_use]
    pub fn target(&self, handle: EntityHandle) -> Option<&AiTarget> {
        self.targets.iter().find(|target| target.handle == handle)
    }
}

impl NavDoorState for AiTickContext<'_> {
    fn obstacle_segment_blocked(&self, from: Vec3, to: Vec3, radius: f32, height: f32) -> bool {
        crate::engine::collision::dynamic_disc_segment_blocked(
            glam::Vec2::new(from.x, from.z),
            glam::Vec2::new(to.x, to.z),
            radius,
            from.y.min(to.y),
            height + (to.y - from.y).abs(),
            self.obstacles,
        )
    }

    fn door_obstructed(&self, id: &str) -> bool {
        self.doors.door_obstructed(id)
    }

    fn door_open(&self, id: &str) -> bool {
        self.doors.door_open(id)
    }

    fn door_locked(&self, id: &str) -> Option<bool> {
        self.doors.door_locked(id)
    }

    fn door_leaf(&self, id: &str) -> Option<crate::engine::collision::DoorCollider> {
        self.doors.door_leaf(id)
    }

    fn obstacle_blocked(&self, position: Vec3, radius: f32, height: f32) -> bool {
        self.obstacles.iter().any(|solid| {
            solid.blocks_body(position.y, height)
                && solid.overlaps_disc(position.x, position.z, radius)
        })
    }
}

/// What one AI tick produced; the world applies it.
#[derive(Debug, Default)]
pub struct AiOutcome {
    /// A locomotion speed changed and the renderer must refresh its pose cue.
    pub cues_changed: bool,
    pub task_effects: Vec<tasks::TaskEffect>,
    pub task_requests: Vec<(EntityHandle, authoring::TaskRequest)>,
    /// Transform updates: `(handle, position, yaw degrees, spawned)`.
    pub moved: Vec<(EntityHandle, Vec3, f32, bool)>,
    /// Typed events: `(kind, subject, key, actor)`.
    pub events: Vec<(EventKind, EntityHandle, String, Option<EntityHandle>)>,
    /// Movement noise released this tick.
    pub stimuli: Vec<Stimulus>,
    /// Doors the AI asked to open: `(door id, agent handle)`.
    pub door_requests: Vec<(String, EntityHandle)>,
    /// `(predator, prey)` pairs that caught this tick.
    pub catches: Vec<(EntityHandle, EntityHandle)>,
    /// `ai_state` transitions this tick.
    pub transitions: usize,
    /// Path queries performed this tick.
    pub path_queries: usize,
    /// Agents that could not navigate this tick.
    pub unplaced: usize,
    /// Catches fired since the world was built.
    pub catches_total: u64,
}

/// How often perception runs for one agent, in seconds.
pub const PERCEPTION_INTERVAL_S: f32 = 0.20;

/// How far a target may move before pursuit repaths, in metres.
pub const REPLAN_TARGET_M: f32 = 0.60;

/// Hard bound on how often a moving agent repaths, in seconds.
pub const REPLAN_INTERVAL_S: f32 = 0.50;

/// Whole-world search budget per tick; agent processing rotates for fairness.
pub const MAX_PATH_QUERIES_PER_TICK: usize = 8;

/// Expansion budget of one runtime search; partial routes retain bounded retry.
pub const RUNTIME_PATH_EXPANSIONS: usize = 8192;

/// How long an agent waits before retrying a goal whose route was
/// unreachable, in seconds. It bounds retries without letting a state's
/// completion timeout stall.
pub const PATH_RETRY_S: f32 = 0.75;

/// Seconds without progress before a mover is considered stuck.
pub const STUCK_SECONDS: f32 = 0.55;

/// How often a moving agent releases a noise stimulus, in seconds.
pub const NOISE_INTERVAL_S: f32 = 0.60;

/// Speed above which movement is noisy, in m/s.
pub const NOISE_SPEED_MPS: f32 = 0.55;

/// Distance from its authored post at which an idle agent walks back, in
/// metres.
pub const POST_RETURN_M: f32 = 1.5;

/// Largest number of candidate directions considered when fleeing.
pub const FLEE_CANDIDATES: usize = 16;

/// Largest number of directions sampled when picking a wander destination.
pub const WANDER_CANDIDATES: usize = 8;

/// Reserved contact identity for the human player; never an entity-store slot.
pub(crate) const PLAYER_TARGET_HANDLE: EntityHandle = EntityHandle::from_parts(u32::MAX, u32::MAX);

/// Largest number of real path queries one flee replan spends, trying the
/// best-scoring destinations in order.
pub const FLEE_PATH_ATTEMPTS: usize = 3;

/// The AI runtime of one world.
#[derive(Debug)]
pub struct AiWorld {
    agents: Vec<AiAgent>,
    conversation: Option<([EntityHandle; 2], Vec3)>,
    epoch: u64,
    next_operation: u64,
    reservations: std::collections::BTreeMap<EntityHandle, controller::OperationToken>,
    alerts: senses::Alerts,
    next_phase: u32,
    stimuli_released: u64,
    catches_total: u64,
    next_tick_agent: usize,
    // Queries execute serially: retain one full-grid workspace for the world.
    scratch: NavScratch,
    replan_path: Path,
    // Full generation-safe handles index only transforms already published this tick.
    actor_positions: HashMap<EntityHandle, Vec3>,
}

static NEXT_AI_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
impl Default for AiWorld {
    fn default() -> Self {
        Self {
            agents: Vec::new(),
            conversation: None,
            epoch: NEXT_AI_EPOCH
                .try_update(
                    std::sync::atomic::Ordering::Relaxed,
                    std::sync::atomic::Ordering::Relaxed,
                    |v| v.checked_add(1),
                )
                .unwrap_or(0),
            next_operation: 1,
            reservations: std::collections::BTreeMap::new(),
            alerts: senses::Alerts::default(),
            next_phase: 0,
            stimuli_released: 0,
            catches_total: 0,
            next_tick_agent: 0,
            scratch: NavScratch::new(),
            replan_path: Path::new(),
            actor_positions: HashMap::new(),
        }
    }
}
impl AiWorld {
    /// An empty world.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// True when nothing is registered.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }

    /// Registered agent count.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.agents.len()
    }

    #[must_use]
    pub fn target_snapshot(&self) -> Vec<AiTarget> {
        self.agents.iter().map(AiTarget::from).collect()
    }

    /// Refreshes a pre-tick snapshot in registration order without reallocating
    /// its unchanged identities. Slots are scratch, not agent identities.
    pub(crate) fn write_target_snapshot(&self, targets: &mut Vec<AiTarget>) {
        targets.truncate(self.agents.len());
        for (target, agent) in targets.iter_mut().zip(&self.agents) {
            target.handle = agent.handle;
            if target.instance_id != agent.instance_id {
                target.instance_id.clone_from(&agent.instance_id);
            }
            if target.role != agent.role {
                target.role.clone_from(&agent.role);
            }
            target.behavior = agent.def.behavior;
            target.position = agent.position;
            target.radius = agent.profile.radius;
            target.height = agent.profile.height;
            target.caught = agent.caught || matches!(agent.state, AiState::Hidden);
        }
        if let Some(added) = self.agents.get(targets.len()..) {
            targets.extend(added.iter().map(AiTarget::from));
        }
    }
    #[must_use]
    pub fn resource_snapshot(&self) -> serde_json::Value {
        serde_json::json!({"epoch":self.epoch,"agents":self.agents.len(),"reservations":self.reservations.len(),"tasks":self.agents.iter().map(|agent|agent.controller.runs.len()).sum::<usize>(),"alerts":self.alerts.record_count()})
    }
    #[must_use]
    pub const fn observation_version(&self) -> u64 {
        self.next_operation
    }
    #[must_use]
    pub fn requires_objects(&self) -> bool {
        self.agents.iter().any(|agent|agent.controller.runs.iter().any(|run|run.request.definition.requires_objects()) || agent.def.senses.iter().any(|rule|matches!(&rule.filter,authoring::SenseFilter::See{objects,object_types,player:_,entities:_,range:_,fov_degrees:_} if !objects.is_empty() || !object_types.is_empty())))
    }
    #[must_use]
    pub fn reserved_item(&self, token: controller::OperationToken) -> Option<EntityHandle> {
        self.reservations
            .iter()
            .find_map(|(item, owner)| (*owner == token).then_some(*item))
    }
    #[must_use]
    pub fn observation_pins(&self) -> (Vec<EntityHandle>, Vec<&str>) {
        (
            self.reservations.keys().copied().collect(),
            self.agents
                .iter()
                .flat_map(|agent| &agent.controller.runs)
                .flat_map(|run| run.references.iter().map(String::as_str))
                .collect(),
        )
    }
    /// Every agent.
    #[must_use]
    pub fn agents(&self) -> &[AiAgent] {
        &self.agents
    }

    /// One agent's runtime state by instance id.
    #[must_use]
    pub fn agent(&self, instance_id: &str) -> Option<&AiAgent> {
        self.agents
            .iter()
            .find(|agent| agent.instance_id == instance_id)
    }

    /// Removes every agent.
    pub fn clear(&mut self) {
        self.agents.clear();
        self.reservations.clear();
        self.alerts = senses::Alerts::default();
        self.scratch = NavScratch::new();
        self.next_phase = 0;
        self.stimuli_released = 0;
        self.catches_total = 0;
        self.next_tick_agent = 0;
    }

    /// Registers one agent, replacing any previous registration of `handle`.
    #[expect(
        clippy::too_many_arguments,
        reason = "Keep the existing registration API and its independent identity, authored definition, agent profile and spawn pose."
    )]
    pub fn register(
        &mut self,
        handle: EntityHandle,
        instance_id: &str,
        def: AiDef,
        profile: NavAgentProfile,
        position: Vec3,
        yaw_degrees: f32,
        spawned: bool,
    ) {
        let phase = self.next_phase;
        self.next_phase = self.next_phase.wrapping_add(1);
        let role = def
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
            .map(str::to_string);
        self.agents.retain(|agent| agent.handle != handle);
        let initial_tasks = def.tasks.clone();
        self.agents.push(AiAgent {
            handle,
            controller: controller::Controller::default(),
            sequence_state: None,
            after_script_move: None,
            last_known: None,
            last_seen_at: 0.0,
            search: None,
            task_clip: None,
            fetch_grip: tasks::FetchGrip::Standard,
            pose_dirty: controller::PoseInvalidation::default(),
            next_task_sense: PERCEPTION_INTERVAL_S + perception_baseline(phase),
            sense_memory: Vec::new(),
            instance_id: instance_id.to_string(),
            def,
            profile,
            class: None,
            state: AiState::Idle,
            position,
            yaw_degrees,
            home: position,
            home_yaw: yaw_degrees,
            carried_idle_post: None,
            path: Path::new(),
            path_goal: None,
            path_age: 0.0,
            path_failed_at: None,
            last_path_attempt_at: -PATH_RETRY_S,
            path_queries: 0,
            navigation_goal: None,
            navigation_speed: None,
            combat_facing: None,
            queued_door: None,
            path_done_goal: None,
            current_waypoint: 0,
            spawned,
            role,
            reported_unplaced: false,
            speed_mps: 0.0,
            stuck_seconds: 0.0,
            stuck_anchor: position,
            wait_remaining: 0.0,
            catch_cooldown: 0.0,
            caught: false,
            clock: 0.0,
            last_perception_at: perception_baseline(phase),
            last_noise_at: f32::NEG_INFINITY,
            contact: None,
            interest: None,
            path_door_version: 0,
            opening_door: None,
            scratch: NavScratch::new(),
            perception_phase: phase,
            shelter_return: None,
            hidden_remaining: 0.0,
            shelter_cooldown: 0.0,
            shelter_search: None,
            light_look_target: None,
        });
        for request in initial_tasks {
            let _accepted = self.request_task(instance_id, request);
        }
    }

    pub(crate) fn enable_fitted_bell_grip(&mut self, handle: EntityHandle) {
        if let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == handle) {
            agent.fetch_grip = tasks::FetchGrip::FittedBells;
        }
    }

    /// Gives exclusive control to articulated physics; no hidden AI controller remains.
    pub(crate) fn take_for_physics(&mut self, id: &str) -> Option<AiAgent> {
        let index = self
            .agents
            .iter()
            .position(|agent| agent.instance_id == id)?;
        let agent = self.agents.remove(index);
        self.reservations
            .retain(|_, token| token.owner != agent.handle);
        Some(agent)
    }

    /// Re-registers the original authored behavior with a fresh controller clock.
    pub(crate) fn restore_from_physics(&mut self, agent: AiAgent) {
        self.register(
            agent.handle,
            &agent.instance_id,
            agent.def,
            agent.profile,
            agent.home,
            agent.home_yaw,
            agent.spawned,
        );
    }

    /// Removes one agent; true when it existed.
    pub fn remove(&mut self, handle: EntityHandle) -> bool {
        self.reservations
            .retain(|item, token| *item != handle && token.owner != handle);
        let before = self.agents.len();
        self.agents.retain(|agent| agent.handle != handle);
        self.agents.len() != before
    }

    /// Marks an agent as caught and frozen.
    pub fn mark_caught(&mut self, handle: EntityHandle) -> bool {
        let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == handle) else {
            return false;
        };
        agent.controller.runs.clear();
        agent.controller.active = None;
        agent.task_clip = None;
        agent.pose_dirty.mark();
        self.reservations.retain(|_, token| token.owner != handle);
        agent.caught = true;
        agent.state = AiState::Caught;
        agent.speed_mps = 0.0;
        agent.path.clear();
        agent.path_goal = None;
        true
    }

    /// Restores every placed agent to its authored pose and clears runtime
    /// state; spawned agents keep their position (their entity is gone).
    pub fn reset(&mut self) {
        self.conversation = None;
        self.reservations.clear();
        self.alerts = senses::Alerts::default();
        for agent in &mut self.agents {
            if !agent.spawned {
                agent.position = agent.home;
                agent.yaw_degrees = agent.home_yaw;
            }
            agent.carried_idle_post = None;
            agent.controller = controller::Controller::default();
            agent.task_clip = None;
            agent.next_task_sense = 0.0;
            agent.sense_memory.clear();
            agent.sequence_state = None;
            agent.after_script_move = None;
            agent.opening_door = None;
            agent.last_known = None;
            agent.search = None;
            agent.state = AiState::Idle;
            agent.path.clear();
            agent.path_goal = None;
            agent.path_age = 0.0;
            agent.path_failed_at = None;
            agent.last_path_attempt_at = -PATH_RETRY_S;
            agent.path_queries = 0;
            agent.navigation_goal = None;
            agent.navigation_speed = None;
            agent.combat_facing = None;
            agent.path_done_goal = None;
            agent.current_waypoint = 0;
            agent.speed_mps = 0.0;
            agent.reset_stuck();
            agent.wait_remaining = 0.0;
            agent.catch_cooldown = 0.0;
            agent.caught = false;
            agent.contact = None;
            agent.interest = None;
            agent.clock = 0.0;
            agent.last_perception_at = perception_baseline(agent.perception_phase);
            agent.last_noise_at = f32::NEG_INFINITY;
            agent.path_door_version = 0;
            agent.shelter_return = None;
            agent.hidden_remaining = 0.0;
            agent.shelter_cooldown = 0.0;
            agent.shelter_search = None;
            agent.light_look_target = None;
        }
        let requests: Vec<_> = self
            .agents
            .iter()
            .flat_map(|agent| {
                agent
                    .def
                    .tasks
                    .iter()
                    .cloned()
                    .map(|request| (agent.instance_id.clone(), request))
            })
            .collect();
        for (id, request) in requests {
            let _accepted = self.request_task(&id, request);
        }
    }

    /// Shares a successful sequence pose with AI perception and renderer frames.
    /// Moving the feet invalidates a route from the old position; a pure turn
    /// preserves it. An active sequence keeps any pending return until it succeeds.
    pub(crate) fn apply_sequence_transform(
        &mut self,
        handle: EntityHandle,
        position: Vec3,
        yaw_degrees: f32,
        after_move: Option<AfterMove>,
    ) -> bool {
        if !position.is_finite() || !yaw_degrees.is_finite() {
            return false;
        }
        let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == handle) else {
            return false;
        };
        let moved = agent.position != position;
        #[expect(
            clippy::float_cmp,
            reason = "A changed authored yaw must invalidate the exact pose even for a sub-epsilon update."
        )]
        let changed = moved || agent.yaw_degrees != yaw_degrees;
        agent.position = position;
        agent.yaw_degrees = yaw_degrees;
        if moved {
            if after_move.is_none() && agent.after_script_move == Some(AfterMove::ReturnHome) {
                agent.after_script_move = None;
                if returning_to_post(agent) {
                    agent.state = AiState::Idle;
                }
                if matches!(agent.sequence_state, Some(AiState::Return { destination }) if destination == agent.home)
                    && agent.shelter_return.is_none()
                {
                    agent.sequence_state = Some(AiState::Idle);
                }
            }
            agent.path.clear();
            agent.opening_door = None;
            agent.path_goal = None;
            agent.path_age = 0.0;
            agent.path_failed_at = None;
            agent.path_done_goal = None;
            agent.current_waypoint = 0;
            agent.reset_stuck();
            agent.speed_mps = 0.0;
        }
        changed
    }

    pub(crate) fn complete_script_move(&mut self, handle: EntityHandle, after_move: AfterMove) {
        if let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == handle) {
            agent.after_script_move = Some(after_move);
        }
    }

    pub(crate) fn can_converse(&self, actors @ [speaker, companion]: [EntityHandle; 2]) -> bool {
        speaker != companion
            && actors.iter().all(|handle| {
                self.agents.iter().any(|agent| {
                    agent.handle == *handle
                        && !agent.caught
                        && !agent.frozen()
                        && !agent.controller.sequence_owns_motion
                        && !matches!(agent.state, AiState::Hidden)
                        && agent.light_look_target.is_none()
                })
            })
    }

    pub(crate) fn sync_conversation(&mut self, actors: Option<[EntityHandle; 2]>, eye: Vec3) {
        let next = actors
            .filter(|pair| eye.is_finite() && self.can_converse(*pair))
            .map(|pair| (pair, eye));
        if self.conversation != next {
            for agent in &mut self.agents {
                if self
                    .conversation
                    .is_some_and(|(pair, _)| pair.contains(&agent.handle))
                    || next.is_some_and(|(pair, _)| pair.contains(&agent.handle))
                {
                    agent.pose_dirty.mark();
                }
            }
        }
        self.conversation = next;
    }

    pub(crate) fn conversation_gaze(&self, handle: EntityHandle) -> Option<Vec3> {
        self.conversation
            .filter(|(pair, _)| pair.contains(&handle))
            .map(|(_, eye)| eye)
    }

    /// Applies an opt-in renderer-backed light hold without replacing AI state.
    pub fn set_light_response(&mut self, handle: EntityHandle, target: Option<Vec3>) -> bool {
        let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == handle) else {
            return false;
        };
        let finite_target = target.filter(|position| position.is_finite());
        let changed = agent.light_look_target != finite_target;
        agent.light_look_target = finite_target;
        changed
    }

    /// Releases every caught mark (a world reset or encounter restart).
    pub fn release_caught(&mut self) {
        for agent in &mut self.agents {
            if agent.caught {
                agent.caught = false;
                agent.state = AiState::Idle;
                agent.path.clear();
                agent.path_goal = None;
            }
        }
    }

    /// Forces an agent into a state for scripted encounters.
    pub fn force_state(&mut self, instance_id: &str, state: AiState) -> bool {
        let Some(agent) = self
            .agents
            .iter_mut()
            .find(|agent| agent.instance_id == instance_id)
        else {
            return false;
        };
        agent.state = state;
        agent.navigation_goal = None;
        agent.navigation_speed = None;
        agent.combat_facing = None;
        agent.path.clear();
        agent.path_goal = None;
        true
    }

    /// Installs a finite inspection goal without bypassing collision or routing.
    /// Reset, scripted ownership and caught state continue to take precedence.
    pub fn set_navigation_goal(&mut self, instance_id: &str, goal: Vec3) -> bool {
        self.set_navigation_goal_with_speed(instance_id, goal, None)
    }

    /// Scripted walking/running still uses the same baked body and collision sweep.
    pub fn set_navigation_goal_with_speed(
        &mut self,
        instance_id: &str,
        goal: Vec3,
        speed: Option<f32>,
    ) -> bool {
        if speed.is_some_and(|value| !NAVIGATION_OVERRIDE_SPEED_MPS.contains(&value)) {
            return false;
        }
        self.set_override_goal(instance_id, goal, speed)
    }

    pub(in crate::engine) fn set_combat_navigation_goal(
        &mut self,
        instance_id: &str,
        goal: Vec3,
        speed: f32,
    ) -> bool {
        if !(*NAVIGATION_OVERRIDE_SPEED_MPS.start()..=10.0).contains(&speed) {
            return false;
        }
        self.set_override_goal(instance_id, goal, Some(speed))
    }

    fn set_override_goal(&mut self, instance_id: &str, goal: Vec3, speed: Option<f32>) -> bool {
        if !goal.is_finite() {
            return false;
        }
        let Some(agent) = self
            .agents
            .iter_mut()
            .find(|agent| agent.instance_id == instance_id)
        else {
            return false;
        };
        if agent.bounds().is_some_and(|bounds| !bounds.contains(goal)) {
            return false;
        }
        agent.navigation_speed = speed;
        agent.after_script_move = None;
        let holding = agent.position.distance_squared(goal) < 0.0025;
        if agent
            .navigation_goal
            .is_some_and(|previous| previous.distance_squared(goal) < 0.0625)
            && !holding
        {
            return true;
        }
        let continuing = agent.navigation_goal.is_some() && !holding;
        agent.navigation_goal = Some(goal);
        agent.state = AiState::Investigate { point: goal };
        // Keep walking the collision-checked route while a moving target waits
        // for its next budgeted replan. An explicit hold still stops immediately.
        if !continuing {
            agent.path.clear();
            agent.path_goal = None;
            agent.reset_stuck();
        }
        agent.path_done_goal = None;
        agent.path_failed_at = None;
        true
    }

    /// Encounter-only facing and locomotion. Other authored navigation keeps
    /// its existing speed contract. A stationary combatant still faces its foe.
    pub fn set_combat_facing(&mut self, id: &str, target: Vec3) {
        if target.is_finite()
            && let Some(agent) = self.agents.iter_mut().find(|a| a.instance_id == id)
        {
            agent.combat_facing = Some(target);
        }
    }

    /// Submit or replace an authored task key. Eight bounded continuations per actor.
    #[expect(
        clippy::too_many_lines,
        reason = "Validate a task and replace its operation and reservations in one ordered update."
    )]
    pub fn request_task(&mut self, id: &str, request: authoring::TaskRequest) -> bool {
        if !request.is_valid() || self.epoch == 0 {
            return false;
        }
        let Some(owner) = self
            .agents
            .iter()
            .find(|agent| agent.instance_id == id)
            .map(|agent| agent.handle)
        else {
            return false;
        };
        if self
            .agents
            .iter()
            .find(|agent| agent.handle == owner)
            .is_some_and(|agent| {
                agent
                    .controller
                    .runs
                    .iter()
                    .any(|run| run.request == request)
            })
        {
            return true;
        }
        let mut references = Vec::new();
        request.definition.references_into(&mut references);
        references.sort();
        references.dedup();
        let reference_count = self
            .agents
            .iter()
            .flat_map(|agent| &agent.controller.runs)
            .filter(|run| run.token.owner != owner || run.request.key != request.key)
            .map(|run| run.references.len())
            .sum::<usize>();
        if reference_count.saturating_add(references.len()) > tasks::MAX_OBJECT_REFERENCES {
            return false;
        }
        let Some(agent) = self.agents.iter_mut().find(|agent| agent.instance_id == id) else {
            return false;
        };
        if agent.caught {
            return false;
        }
        if let Some(run) = agent
            .controller
            .runs
            .iter_mut()
            .find(|run| run.request.key == request.key)
        {
            if run.request == request {
                return true;
            }
            if matches!(
                (&run.request.definition, &request.definition),
                (
                    authoring::TaskDef::Patrol {
                        points: _,
                        speed: _,
                        memory_seconds: _,
                        track_player: _,
                        decision_seconds: _
                    },
                    authoring::TaskDef::Patrol {
                        points: _,
                        speed: _,
                        memory_seconds: _,
                        track_player: _,
                        decision_seconds: _
                    }
                )
            ) {
                run.request = request;
                return true;
            }
        }
        let existing = agent
            .controller
            .runs
            .iter()
            .position(|run| run.request.key == request.key);
        if existing.is_none() && agent.controller.runs.len() >= tasks::MAX_TASKS {
            return false;
        }
        let Some(next) = self.next_operation.checked_add(1) else {
            return false;
        };
        if let Some(index) = existing {
            let old = agent.controller.runs.remove(index);
            self.reservations.retain(|_, token| *token != old.token);
        }
        let token = controller::OperationToken {
            epoch: self.epoch,
            owner: agent.handle,
            serial: self.next_operation,
        };
        self.next_operation = next;
        agent
            .controller
            .runs
            .push(tasks::TaskRun::new(token, request));
        true
    }
    pub fn set_task_clip(&mut self, token: controller::OperationToken, clip: &str) {
        if let Some(agent) = self
            .agents
            .iter_mut()
            .find(|agent| agent.handle == token.owner && agent.controller.owns(token))
        {
            agent.task_clip = Some(clip.to_string());
        }
    }
    pub fn configure_senses(
        &mut self,
        handle: EntityHandle,
        rules: Vec<authoring::SenseRule>,
    ) -> bool {
        if rules.len() > 16 || !rules.iter().all(authoring::SenseRule::is_valid) {
            return false;
        }
        let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == handle) else {
            return false;
        };
        if agent.def.senses == rules {
            return true;
        }
        let Some(next) = self.next_operation.checked_add(1) else {
            return false;
        };
        self.next_operation = next;
        agent.def.senses = rules;
        agent.sense_memory.clear();
        agent.next_task_sense = 0.0;
        true
    }
    pub fn pause_task(&mut self, id: &str, key: &str, paused: bool) -> bool {
        let Some(agent) = self.agents.iter_mut().find(|agent| agent.instance_id == id) else {
            return false;
        };
        let Some(run) = agent
            .controller
            .runs
            .iter_mut()
            .find(|run| run.request.key == key)
        else {
            return false;
        };
        if run.paused != paused {
            agent.pose_dirty.mark();
            run.paused = paused;
            if paused {
                self.reservations.retain(|_, token| *token != run.token);
                tasks::recover(&run.request.definition, &mut run.progress);
            }
        }
        true
    }
    pub fn cancel_task(&mut self, id: &str, key: &str) -> bool {
        let Some(agent) = self.agents.iter_mut().find(|agent| agent.instance_id == id) else {
            return false;
        };
        let before = agent.controller.runs.len();
        let active = agent.controller.active.is_some_and(|token| {
            agent
                .controller
                .runs
                .iter()
                .any(|run| run.token == token && run.request.key == key)
        });
        agent.controller.runs.retain(|run| run.request.key != key);
        if before == agent.controller.runs.len() {
            return false;
        }
        if active {
            agent.task_clip = None;
            agent.pose_dirty.mark();
        }
        self.reservations.retain(|_, token| {
            token.owner != agent.handle
                || agent.controller.runs.iter().any(|run| run.token == *token)
        });
        if agent.controller.runs.is_empty() {
            let mut controller = std::mem::take(&mut agent.controller);
            controller.resume_baseline(agent);
            controller.active = None;
            agent.controller = controller;
        }
        before != agent.controller.runs.len()
    }
    #[must_use]
    pub fn operation_exists(&self, token: controller::OperationToken) -> bool {
        token.epoch == self.epoch
            && self.agents.iter().any(|agent| {
                agent.handle == token.owner
                    && agent.controller.runs.iter().any(|run| run.token == token)
            })
    }
    #[must_use]
    pub fn native_contact_valid(&self, token: controller::OperationToken) -> bool {
        self.operation_exists(token)
            && self
                .agents
                .iter()
                .find(|agent| agent.handle == token.owner)
                .is_some_and(|agent| {
                    agent
                        .controller
                        .runs
                        .iter()
                        .find(|run| run.token == token)
                        .is_some_and(|run| {
                            tasks::pending_contact_allowed(&run.request.definition, &run.progress)
                        })
                })
    }
    #[must_use]
    pub fn operation_valid(&self, token: controller::OperationToken) -> bool {
        token.epoch == self.epoch
            && self
                .agents
                .iter()
                .any(|agent| agent.handle == token.owner && agent.controller.owns(token))
    }
    #[must_use]
    pub fn operation_running(&self, token: controller::OperationToken) -> bool {
        self.operation_valid(token)
            && self.agents.iter().any(|agent| {
                agent.handle == token.owner
                    && agent.controller.owner == controller::MotionOwner::Task
            })
    }
    #[must_use]
    pub fn item_reserved(&self, item: EntityHandle, token: controller::OperationToken) -> bool {
        self.reservations.get(&item) == Some(&token) && self.operation_valid(token)
    }

    #[must_use]
    pub fn sequence_held(&self, handle: EntityHandle) -> bool {
        self.agents
            .iter()
            .find(|agent| agent.handle == handle)
            .is_some_and(|agent| agent.caught || agent.light_look_target.is_some())
    }
    /// The total stimuli released by movement since the world was built.
    #[must_use]
    pub const fn stimuli_released(&self) -> u64 {
        self.stimuli_released
    }

    /// Total catches since the world was built.
    #[must_use]
    pub const fn catches_total(&self) -> u64 {
        self.catches_total
    }

    /// One line per live agent: the same state, path, goals and contacts the
    /// runtime acts on, for the developer inspection path.
    #[must_use]
    pub fn debug_report(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for agent in &self.agents {
            let contact = agent.contact.as_ref().map_or_else(
                || "-".to_string(),
                |contact| {
                    format!(
                        "{}{}@({:.2},{:.2})",
                        if contact.heard_only { "heard:" } else { "saw:" },
                        contact.role,
                        contact.position.x,
                        contact.position.z
                    )
                },
            );
            let _formatted_text = writeln!(
                out,
                "{} owner={:?} task={:?} result={:?} state={} pos=({:.2},{:.2},{:.2}) speed={:.2} goal={:?} waypoints={} \
                 doors={:?} contact={} catch_radius={:.2} caught={} stuck={:.1}",
                agent.instance_id,
                agent.controller.owner,
                agent.controller.active,
                agent.controller.last_result,
                agent.state.name(),
                agent.position.x,
                agent.position.y,
                agent.position.z,
                agent.speed_mps,
                agent.path_goal,
                agent.path.waypoints.len(),
                agent.path.door_requests,
                contact,
                agent.def.catch_radius,
                agent.caught,
                agent.stuck_seconds,
            );
            for run in &agent.controller.runs {
                let _task = writeln!(
                    out,
                    "  key={} priority={} active={} paused={} phase={} step={} status={}",
                    run.request.key,
                    run.request.priority,
                    agent.controller.active == Some(run.token),
                    run.paused,
                    run.progress.phase,
                    run.progress.index,
                    run.progress.status
                );
            }
        }
        out
    }

    /// Advances every agent once.
    #[expect(
        clippy::too_many_lines,
        reason = "Keep the per-agent priority order and shared per-tick budgets together."
    )]
    #[expect(
        clippy::float_cmp,
        reason = "Cue and pose changes use exact state comparisons to keep small changes observable."
    )]
    #[expect(
        clippy::suboptimal_flops,
        reason = "Preserve the rounded squared-direction test at the facing threshold."
    )]
    pub fn tick(&mut self, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
        if !ctx.delta.is_finite() || ctx.delta <= 0.0 {
            out.catches_total = self.catches_total;
            return;
        }
        let mut noise = 0u64;
        let count = self.agents.len();
        let first = self.next_tick_agent.checked_rem(count).unwrap_or(0);
        self.next_tick_agent = first.saturating_add(1).checked_rem(count).unwrap_or(0);
        self.actor_positions.clear();
        let mut published = 0;
        let (before, after) = self.agents.split_at_mut(first);
        for agent in after.iter_mut().chain(before.iter_mut()) {
            // Consume each output once. Repeated updates retain the last pose,
            // including caller-supplied moves and early-return light responses.
            for &(handle, position, _, _) in out.moved.iter().skip(published) {
                let _previous = self.actor_positions.insert(handle, position);
            }
            published = out.moved.len();
            let previous_speed = agent.speed_mps;
            out.cues_changed |= agent.pose_dirty.take();
            if let Some((pair, eye)) = self.conversation
                && pair.contains(&agent.handle)
                && !ctx.scripted.contains(&agent.handle)
                && !agent.caught
            {
                agent.converse(eye, ctx.delta, out);
                continue;
            }
            let previous_owner = agent.controller.owner;
            let owner = agent.controller.arbitrate(
                agent.caught || matches!(agent.state, AiState::Catch { target: _ }),
                ctx.scripted.contains(&agent.handle),
                agent.light_look_target.is_some(),
            );
            if ctx.scripted.contains(&agent.handle) || owner == controller::MotionOwner::Caught {
                self.reservations
                    .retain(|_, token| token.owner != agent.handle);
                if previous_owner != owner {
                    for run in &mut agent.controller.runs {
                        tasks::recover(&run.request.definition, &mut run.progress);
                    }
                }
            }
            if let Some(target) = agent.light_look_target
                && !agent.caught
                && !ctx.scripted.contains(&agent.handle)
                && !matches!(agent.state, AiState::Catch { target: _ })
            {
                let previous_yaw = agent.yaw_degrees;
                let direction = Vec3::new(
                    target.x - agent.position.x,
                    target.y - agent.position.y,
                    target.z - agent.position.z,
                );
                if direction.x * direction.x + direction.z * direction.z > 0.0001 {
                    agent.yaw_degrees = direction.x.atan2(direction.z).to_degrees();
                }
                agent.speed_mps = 0.0;
                out.cues_changed |= agent.speed_mps != previous_speed;
                if agent.yaw_degrees != previous_yaw {
                    out.moved.push((
                        agent.handle,
                        agent.position,
                        agent.yaw_degrees,
                        agent.spawned,
                    ));
                }
                continue;
            }
            agent.clock += ctx.delta;
            agent.path_age += ctx.delta;
            agent.catch_cooldown = (agent.catch_cooldown - ctx.delta).max(0.0);
            agent.shelter_cooldown = (agent.shelter_cooldown - ctx.delta).max(0.0);
            if agent.class.is_none() {
                agent.class = ctx
                    .nav
                    .and_then(|nav| nav.compatible_class_index(&agent.profile.class()));
            }
            if agent.caught {
                agent.speed_mps = 0.0;
                out.cues_changed |= agent.speed_mps != previous_speed;
                continue;
            }
            let scripted = ctx.scripted.contains(&agent.handle);
            if scripted && !matches!(agent.state, AiState::Catch { target: _ }) {
                if !matches!(agent.state, AiState::Scripted) {
                    agent.sequence_state = Some(agent.state);
                    set_state(agent, AiState::Scripted, out);
                }
                agent.speed_mps = 0.0;
                out.cues_changed |= agent.speed_mps != previous_speed;
                agent.path.clear();
                agent.opening_door = None;
                agent.path_goal = None;
                continue;
            }
            if matches!(agent.state, AiState::Scripted) {
                let resume = agent.sequence_state.take().unwrap_or(AiState::Idle);
                set_state(agent, resume, out);
            }
            std::mem::swap(&mut agent.scratch, &mut self.scratch);
            if !matches!(agent.state, AiState::Hidden) {
                perceive(agent, ctx);
            }
            if agent.def.behavior == AiBehavior::Predator
                && agent.contact.as_ref().is_some_and(|contact| {
                    !contact.heard_only && agent.def.reacts_to_role(Some(&contact.role))
                })
            {
                agent
                    .controller
                    .runs
                    .retain(|run| run.request.key != "__lost_target");
            }
            senses::tick(agent, ctx, &mut self.alerts, out);
            let task_driven = tasks::tick(agent, ctx, &mut self.reservations, out);
            if task_driven {
            } else if let Some(goal) = agent.navigation_goal {
                set_state(agent, AiState::Investigate { point: goal }, out);
            } else {
                decide(agent, ctx, out);
            }
            advance(
                agent,
                ctx,
                out,
                &self.actor_positions,
                &mut self.replan_path,
            );
            if agent.speed_mps <= 0.01
                && let Some(target) = agent.combat_facing
            {
                let direction = Vec3::new(
                    target.x - agent.position.x,
                    target.y - agent.position.y,
                    target.z - agent.position.z,
                );
                if direction.x.hypot(direction.z) > 0.05 {
                    agent.yaw_degrees = crate::engine::entity::turn_toward(
                        agent.yaw_degrees.to_radians(),
                        direction.x.atan2(direction.z),
                        crate::engine::entity::ENTITY_TURN_RATE_DEGREES_PER_SECOND.to_radians()
                            * ctx.delta,
                    )
                    .to_degrees();
                    out.moved.push((
                        agent.handle,
                        agent.position,
                        agent.yaw_degrees,
                        agent.spawned,
                    ));
                }
            }
            out.cues_changed |= agent.pose_dirty.take();
            out.cues_changed |= agent.speed_mps != previous_speed;
            noise = noise.saturating_add(release_noise(agent, out));
            std::mem::swap(&mut agent.scratch, &mut self.scratch);
        }
        for (handle, request) in std::mem::take(&mut out.task_requests) {
            if let Some(id) = self
                .agents
                .iter()
                .find(|agent| agent.handle == handle)
                .map(|agent| agent.instance_id.clone())
            {
                let _accepted = self.request_task(&id, request);
            }
        }
        self.stimuli_released = self.stimuli_released.saturating_add(noise);
        // Apply catches after the iteration so the caught agent is frozen
        // without a second mutable borrow of the list.
        for (predator, prey) in &out.catches {
            let _mark_caught_status = self.mark_caught(*prey);
            if let Some(agent) = self
                .agents
                .iter_mut()
                .find(|agent| agent.handle == *predator)
                && matches!(agent.state, AiState::Catch { target: _ })
            {
                agent.catch_cooldown = agent.def.idle_seconds.max(1.0);
            }
        }
        self.catches_total = self
            .catches_total
            .saturating_add(u64::try_from(out.catches.len()).unwrap_or(u64::MAX));
        out.catches_total = self.catches_total;
    }
}

fn path_attempt_due(agent: &AiAgent) -> bool {
    agent.clock - agent.last_path_attempt_at >= REPLAN_INTERVAL_S
}

const fn reserve_path_query(agent: &mut AiAgent, out: &mut AiOutcome) -> bool {
    if out.path_queries >= MAX_PATH_QUERIES_PER_TICK {
        return false;
    }
    out.path_queries = out.path_queries.saturating_add(1);
    agent.last_path_attempt_at = agent.clock;
    agent.path_queries = agent.path_queries.saturating_add(1);
    true
}

/// Keeps the first perception checks spread over eight stable time slots.
fn perception_baseline(phase: u32) -> f32 {
    let slot = u8::try_from(phase % 8).unwrap_or(0);
    PERCEPTION_INTERVAL_S * (f32::from(slot) / 8.0 - 1.0)
}

/// Updates one agent's perception on its staggered interval.
#[expect(
    clippy::suboptimal_flops,
    reason = "Preserve the rounding of elapsed perception intervals when advancing the clock."
)]
fn perceive(agent: &mut AiAgent, ctx: &AiTickContext<'_>) {
    let interval = PERCEPTION_INTERVAL_S.max(0.02);
    if agent.clock - agent.last_perception_at < interval {
        if let Some(contact) = agent.contact.as_mut() {
            contact.age = (contact.age + ctx.delta).min(600.0);
        }
        return;
    }
    // Advance on the original phase rather than drifting toward frame times.
    let elapsed = agent.clock - agent.last_perception_at;
    agent.last_perception_at += (elapsed / interval).floor() * interval;
    agent.contact = perception::perceive(agent, ctx);
    if let Some(contact) = agent.contact.as_ref().filter(|contact| !contact.heard_only) {
        agent.last_known = Some(contact.clone());
        agent.last_seen_at = agent.clock;
    }
    if let Some(contact) = agent.contact.as_ref()
        && contact.heard_only
    {
        // A predator investigates what it hears; prey investigates only what
        // it does not recognize as a threat (it flees or freezes instead of
        // walking toward its own predator).
        let interesting = match agent.def.behavior {
            AiBehavior::Prey | AiBehavior::Skittish => {
                !agent.def.reacts_to_role(Some(&contact.role))
            }
            AiBehavior::Idler
            | AiBehavior::Wanderer
            | AiBehavior::Predator
            | AiBehavior::Follower => true,
        };
        if interesting {
            agent.interest = Some(contact.position);
        }
    }
}

/// Moves one agent along its route, replanning when needed.
#[expect(
    clippy::too_many_lines,
    reason = "Keep the ordered checks and shared route state for advancing one agent together."
)]
#[expect(
    clippy::suboptimal_flops,
    reason = "Preserve rounding at the movement arrival boundary."
)]
fn advance(
    agent: &mut AiAgent,
    ctx: &AiTickContext<'_>,
    out: &mut AiOutcome,
    actor_positions: &HashMap<EntityHandle, Vec3>,
    trial: &mut Path,
) {
    let Some(nav) = ctx.nav else {
        if !agent.reported_unplaced {
            agent.reported_unplaced = true;
            out.unplaced = out.unplaced.saturating_add(1);
        }
        agent.speed_mps = 0.0;
        return;
    };
    if agent.class.is_none() {
        agent.class = nav.compatible_class_index(&agent.profile.class());
        if agent.class.is_none() && !agent.reported_unplaced {
            agent.reported_unplaced = true;
            out.unplaced = out.unplaced.saturating_add(1);
        }
    }
    let Some(class) = agent.class else {
        agent.speed_mps = 0.0;
        return;
    };
    let goal = match agent.state {
        AiState::Wander { destination }
        | AiState::Hide { destination }
        | AiState::Return { destination }
        | AiState::Flee {
            destination,
            threat: _,
        } => Some(destination),
        AiState::Investigate { point } => Some(point),
        AiState::Follow { target } | AiState::Pursue { target } => agent
            .contact
            .as_ref()
            .filter(|contact| contact.handle == target && !contact.heard_only)
            .map(|contact| contact.position),
        AiState::Idle
        | AiState::Hidden
        | AiState::Catch { target: _ }
        | AiState::Scripted
        | AiState::Caught => None,
    };
    let Some(goal_position) = goal else {
        agent.opening_door = None;
        agent.speed_mps = 0.0;
        return;
    };
    if agent.ordinary_wandering()
        && (!agent.in_wander_radius(agent.position) || !agent.in_wander_radius(goal_position))
    {
        agent.opening_door = None;
        agent.path.clear();
        agent.speed_mps = 0.0;
        return;
    }
    let state_speed = match agent.state {
        AiState::Flee {
            threat: _,
            destination: _,
        }
        | AiState::Hide { destination: _ }
        | AiState::Pursue { target: _ } => agent.def.run_speed,
        AiState::Idle
        | AiState::Wander { destination: _ }
        | AiState::Return { destination: _ }
        | AiState::Hidden
        | AiState::Follow { target: _ }
        | AiState::Investigate { point: _ }
        | AiState::Catch { target: _ }
        | AiState::Scripted
        | AiState::Caught => agent.def.walk_speed,
    };
    let speed = if agent.navigation_goal.is_some() {
        agent.navigation_speed.unwrap_or(state_speed)
    } else {
        state_speed
    };
    let goal_changed = agent
        .path_goal
        .is_none_or(|planned| planned.distance(goal_position) > REPLAN_TARGET_M);
    let door_changed = agent.path_door_version != ctx.door_version;
    let close_range_replan =
        matches!(agent.state, AiState::Pursue { target: _ }) && agent.path_age >= REPLAN_INTERVAL_S;
    // A failed attempt is retried on a bounded cadence, not every tick: the
    // attempted goal is remembered so the same failure cannot become a
    // per-frame scan, and the age keeps growing so a state's own completion
    // rule (the investigate and wander timeouts) can still fire.
    let cooling_down = agent.path_failed_at.is_some_and(|failed| {
        agent.clock - failed < PATH_RETRY_S && !goal_changed && !door_changed
    });
    let already_done = agent
        .path_done_goal
        .is_some_and(|done| done.distance(goal_position) <= 0.25);
    let planner_interval = if matches!(agent.state, AiState::Pursue { target: _ }) {
        REPLAN_INTERVAL_S
    } else {
        PATH_RETRY_S
    };
    let needs_path = path_attempt_due(agent)
        && !cooling_down
        && if agent.path.waypoints.is_empty() {
            !already_done || goal_changed || door_changed
        } else if agent.path.complete {
            goal_changed || door_changed || close_range_replan || agent.path_age >= 8.0
        } else {
            // A partial route (the goal is not reachable right now): walk it,
            // then re-ask on the cadence in case the world changed.
            goal_changed || door_changed || agent.path_age >= planner_interval
        };
    let plan = if needs_path && reserve_path_query(agent, out) {
        request_obstructed_closing_door(agent, ctx, out);
        let query = PathQuery {
            class,
            start: agent.position,
            goal: goal_position,
            can_open_doors: agent.profile.can_open_doors,
            max_expansions: RUNTIME_PATH_EXPANSIONS,
            doors: ctx,
        };
        let bounds = agent.bounds();
        doors::plan(agent, nav, &query, trial, bounds, ctx, out)
    } else {
        doors::Plan::Deferred
    };
    if !matches!(plan, doors::Plan::Deferred) {
        agent.path_door_version = ctx.door_version;
        let wander = agent.ordinary_wandering();
        if let doors::Plan::Ready(waiting_start) = plan
            && (!wander || wander_route_in_bounds(agent, trial))
        {
            let equivalent = waiting_start
                .or_else(|| equivalent_route_start(agent, trial, nav.grid().cell_m * 0.75));
            std::mem::swap(&mut agent.path, trial);
            agent.current_waypoint = equivalent.unwrap_or_default();
            if wander {
                skip_wander_projection(agent);
            }
            if equivalent.is_none() {
                agent.reset_stuck();
            }
            if agent.path.complete {
                agent.path_age = 0.0;
                agent.path_failed_at = None;
                agent.path_done_goal = None;
            } else {
                // A partial route is a bounded retry, not a fresh plan: keep
                // the age so a state's completion timeout can still fire.
                agent.path_failed_at = Some(agent.clock);
            }
            agent.path_goal = Some(goal_position);
            // Replanning projects the start onto its cell centre. A combatant
            // already inside that cell must not turn back to that artificial
            // point on every target update. Skip it only when the next segment
            // is independently clear from the actor's actual position.
            if equivalent.is_none()
                && agent.combat_facing.is_some()
                && let Some(next) = agent.path.waypoints.get(1).copied()
                && agent
                    .path
                    .waypoints
                    .first()
                    .is_some_and(|first| first.distance(agent.position) <= nav.grid().cell_m * 0.75)
                && nav.segment_clear(class, agent.position, next, ctx, false)
            {
                agent.current_waypoint = 1;
            }
        } else {
            // Keep the age and the attempted goal: the caller's timeout
            // rules and the retry cadence both read them.
            agent.path_failed_at = Some(agent.clock);
            agent.path_goal = Some(goal_position);
            agent.path_done_goal = None;
            agent.path.clear();
            agent.opening_door = None;
            agent.current_waypoint = 0;
            agent.reset_stuck();
            agent.speed_mps = 0.0;
        }
    }
    if agent.path.waypoints.is_empty() {
        agent.opening_door = None;
        // A conservative dynamic cell may reject a physically clear final
        // approach or recovery. Only correct when no usable path exists;
        // never pull an actor off a valid detour to chase the raw goal.
        let near_dynamic = ctx.obstacles.iter().any(|solid| {
            solid.blocks_body(agent.position.y, agent.profile.height)
                && solid.overlaps_disc(
                    agent.position.x,
                    agent.position.z,
                    agent.profile.radius + nav.grid().cell_m * 1.5,
                )
        });
        if (near_dynamic
            || (agent.controller.active.is_some() && agent.position.distance(goal_position) < 0.8))
            && let Some((position, yaw, speed_mps)) =
                physical_approach(agent, ctx, actor_positions, goal_position, speed)
        {
            agent.position = position;
            agent.yaw_degrees = yaw;
            agent.speed_mps = speed_mps;
            agent.reset_stuck();
            agent.path_age = 0.0;
            // Keep attempted-goal/failure metadata, so retries retain the
            // normal cooldown and shared fair path-query budget.
            out.moved.push((agent.handle, position, yaw, agent.spawned));
            return;
        }
        agent.speed_mps = 0.0;
        return;
    }
    let waypoint = agent
        .path
        .waypoints
        .get(agent.current_waypoint)
        .copied()
        .or_else(|| agent.path.waypoints.last().copied());
    let Some(next_waypoint) = waypoint else {
        agent.speed_mps = 0.0;
        return;
    };
    if doors::advance(agent, ctx, actor_positions, nav, next_waypoint, speed, out) {
        return;
    }
    match local_move_step(
        agent,
        ctx,
        actor_positions,
        nav,
        class,
        next_waypoint,
        speed,
    ) {
        MoveStep::Moved {
            position,
            yaw_degrees,
            speed_mps,
        } => {
            let progress =
                next_waypoint.distance(agent.stuck_anchor) - next_waypoint.distance(position);
            agent.position = position;
            if progress > 0.0005 {
                agent.reset_stuck();
            } else {
                agent.stuck_seconds += ctx.delta;
            }
            agent.yaw_degrees = yaw_degrees;
            agent.speed_mps = speed_mps;
            if agent.stuck_seconds >= STUCK_SECONDS {
                agent.reset_stuck();
                agent.path.clear();
                agent.path_failed_at = Some(agent.clock - PATH_RETRY_S);
                agent.current_waypoint = 0;
            } else if next_waypoint.distance(agent.position)
                < movement::arrival_radius(agent.profile.radius)
            {
                agent.current_waypoint = agent.current_waypoint.saturating_add(1);
                agent.reset_stuck();
            }
            out.moved.push((
                agent.handle,
                agent.position,
                agent.yaw_degrees,
                agent.spawned,
            ));
        }
        MoveStep::Blocked => {
            agent.speed_mps = 0.0;
            agent.stuck_seconds += ctx.delta;
            if agent.stuck_seconds >= STUCK_SECONDS {
                agent.reset_stuck();
                agent.path.clear();
                agent.path_failed_at = Some(agent.clock - PATH_RETRY_S);
                agent.current_waypoint = 0;
            }
        }
        MoveStep::Arrived => {
            agent.speed_mps = 0.0;
            agent.reset_stuck();
            agent.current_waypoint = agent.current_waypoint.saturating_add(1);
        }
    }
    if !agent.path.waypoints.is_empty() && agent.current_waypoint >= agent.path.waypoints.len() {
        if returning_to_post(agent) && !at_home(agent) {
            // The goal cell may have been projected away from the actual home.
            // Retry on the normal failure cadence even if doors did not change.
            agent.path_done_goal = None;
            agent.path_failed_at = Some(agent.clock);
        } else {
            agent.path_done_goal = agent.path_goal.filter(|_| agent.path.complete);
        }
        agent.path.clear();
        agent.current_waypoint = 0;
        if matches!(agent.state, AiState::Wander { destination: _ }) {
            agent.wait_remaining = agent.def.idle_seconds;
        }
    }
    try_catch(agent, ctx, out);
}

/// An unchanged remaining route keeps its active leg and progress origin.
fn equivalent_route_start(agent: &AiAgent, trial: &Path, start_tolerance: f32) -> Option<usize> {
    if agent.path.complete != trial.complete || agent.path.door_requests != trial.door_requests {
        return None;
    }
    let active = agent.path.waypoints.get(agent.current_waypoint..)?;
    if active.is_empty() {
        return None;
    }
    [0, 1].into_iter().find(|&index| {
        (index == 0
            || trial
                .waypoints
                .first()
                .is_some_and(|point| point.distance(agent.position) <= start_tolerance))
            && trial.waypoints.get(index..).is_some_and(|remaining| {
                remaining.len() == active.len()
                    && active
                        .iter()
                        .zip(remaining)
                        .all(|(old, new)| old.abs_diff_eq(*new, movement::ARRIVE_RADIUS_M))
            })
    })
}

/// Sub-cell contact/overlap correction reuses the ordinary physical mover.
/// This never projects or teleports an actor and cannot bypass solid geometry.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "finite bounded world-space movement probes"
)]
fn physical_approach(
    agent: &AiAgent,
    ctx: &AiTickContext<'_>,
    actor_positions: &HashMap<EntityHandle, Vec3>,
    goal: Vec3,
    speed: f32,
) -> Option<(Vec3, f32, f32)> {
    let flat = glam::Vec2::new(goal.x - agent.position.x, goal.z - agent.position.z);
    let direction = flat.try_normalize()?;
    let horizon = flat.length().min(0.35);
    for angle in [0.0_f32, 35.0, -35.0, 65.0, -65.0, 90.0, -90.0] {
        let (sin, cos) = angle.to_radians().sin_cos();
        let steering = glam::Vec2::new(
            direction.x.mul_add(cos, direction.y * sin),
            direction.y.mul_add(cos, -direction.x * sin),
        );
        let target = agent.position + Vec3::new(steering.x * horizon, 0.0, steering.y * horizon);
        let mut mover = AgentMove {
            position: agent.position,
            yaw_degrees: agent.yaw_degrees,
            radius: agent.profile.radius,
            height: agent.profile.height,
            step_height: agent.profile.step_height,
            max_slope: agent.profile.max_slope,
            speed_mps: speed,
        };
        if let MoveStep::Moved {
            position,
            yaw_degrees,
            speed_mps,
        } = mover.step_with_solids(
            target,
            ctx.delta,
            ctx.walls,
            ctx.index,
            ctx.floor,
            ctx.ceiling,
            ctx.leaves,
            ctx.obstacles,
        ) && agent.allows_position(position)
            && actor_segment_clear(agent, agent.position, position, ctx, actor_positions)
        {
            return Some((position, yaw_degrees, speed_mps));
        }
    }
    None
}

/// Short, collision-checked probes give opposing actors a consistent right
/// shoulder. Actors stay out of the global topology; a narrow passage waits
/// instead of inventing a route through another body.
#[expect(
    clippy::suboptimal_flops,
    reason = "Preserve the rounded steering lookahead and acceleration limits."
)]
fn local_move_step(
    agent: &AiAgent,
    ctx: &AiTickContext<'_>,
    actor_positions: &HashMap<EntityHandle, Vec3>,
    nav: &NavMesh,
    class: usize,
    waypoint: Vec3,
    speed: f32,
) -> MoveStep {
    let base = AgentMove {
        position: agent.position,
        yaw_degrees: agent.yaw_degrees,
        radius: agent.profile.radius,
        height: agent.profile.height,
        step_height: agent.profile.step_height,
        max_slope: agent.profile.max_slope,
        speed_mps: speed,
    };
    if waypoint.distance(agent.position) <= movement::arrival_radius(agent.profile.radius) {
        return MoveStep::Arrived;
    }
    let flat = glam::Vec2::new(waypoint.x - agent.position.x, waypoint.z - agent.position.z);
    let Some(direction) = flat.try_normalize() else {
        return MoveStep::Blocked;
    };
    let lookahead = (agent.profile.radius * 2.0 + speed * 0.35)
        .clamp(0.35, 1.2)
        .min(flat.length());
    let approach_door = agent.profile.can_open_doors && !agent.path.door_requests.is_empty();
    let leaving_portal = doors::leaving_portal(agent, ctx, nav, waypoint);
    let nav_state: &dyn NavDoorState = match &leaving_portal {
        Some(state) => state,
        None => ctx,
    };
    let segment_clear = |endpoint| {
        leaving_portal
            .as_ref()
            .is_none_or(|exit| exit.allows_exit_segment(agent, endpoint))
            && nav.segment_clear(class, agent.position, endpoint, nav_state, approach_door)
    };
    // A long avoidance probe may leave a tight doorway's valid corridor even
    // though a short shoulder adjustment is safe. Try the ordinary horizon
    // first, then bounded within-cell corrections before abandoning the route.
    for horizon in [lookahead, lookahead.min(0.25), lookahead.min(0.10)] {
        for degrees in [0.0_f32, 35.0, -35.0, 65.0, -65.0, 90.0, -90.0] {
            let (sin, cos) = degrees.to_radians().sin_cos();
            let steering = glam::Vec2::new(
                direction.x.mul_add(cos, direction.y * sin),
                direction.y.mul_add(cos, -direction.x * sin),
            );
            let x = steering.x.mul_add(horizon, agent.position.x);
            let z = steering.y.mul_add(horizon, agent.position.z);
            let Some(probe) = movement::steering_probe(
                agent.position,
                x,
                z,
                |point| actor_segment_clear(agent, agent.position, point, ctx, actor_positions),
                || {
                    movement::surface_along(
                        &base,
                        glam::Vec2::new(x, z),
                        ctx.floor,
                        ctx.ceiling,
                        ctx.index,
                        ctx.walls,
                    )
                },
                |point| agent.allows_position(point) && segment_clear(point),
            ) else {
                continue;
            };
            let mut mover = base;
            if agent.combat_facing.is_some() {
                let heading = agent.yaw_degrees.to_radians();
                let alignment = steering.dot(glam::Vec2::new(heading.sin(), heading.cos()));
                // Accelerate the body, not just the animation. Tight turns
                // plant the feet before moving forward into the new heading.
                mover.speed_mps =
                    speed.min(agent.speed_mps + 9.0 * ctx.delta) * alignment.max(0.08);
            }
            let result = mover.step_with_solids(
                probe,
                ctx.delta,
                ctx.walls,
                ctx.index,
                ctx.floor,
                ctx.ceiling,
                ctx.leaves,
                ctx.obstacles,
            );
            if let MoveStep::Moved {
                position,
                yaw_degrees: _,
                speed_mps: _,
            } = result
                && segment_clear(position)
                && actor_segment_clear(agent, agent.position, position, ctx, actor_positions)
                && agent.allows_position(position)
            {
                return result;
            }
        }
    }
    MoveStep::Blocked
}

fn actor_segment_clear(
    agent: &AiAgent,
    from: Vec3,
    to: Vec3,
    ctx: &AiTickContext<'_>,
    actor_positions: &HashMap<EntityHandle, Vec3>,
) -> bool {
    let _work = crate::engine::perf::workload::span("body_tests", ctx.targets.len());
    ctx.targets.iter().all(|target| {
        let target_position = actor_positions
            .get(&target.handle)
            .copied()
            .unwrap_or(target.position);
        target.clears_segment(Some(agent.handle), agent.profile, from, to, target_position)
    })
}

impl AiTarget {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite body positions use vector subtraction and scaling on the walked segment."
    )]
    pub(in crate::engine) fn clears_segment(
        &self,
        actor: Option<EntityHandle>,
        profile: NavAgentProfile,
        from: Vec3,
        to: Vec3,
        target_position: Vec3,
    ) -> bool {
        if Some(self.handle) == actor || self.caught {
            return true;
        }
        if target_position.y + self.height <= from.y.min(to.y) + 0.01
            || target_position.y >= from.y.max(to.y) + profile.height - 0.01
        {
            return true;
        }
        let origin = glam::Vec2::new(from.x, from.z);
        let motion = glam::Vec2::new(to.x - from.x, to.z - from.z);
        let center = glam::Vec2::new(target_position.x, target_position.z);
        let t =
            ((center - origin).dot(motion) / motion.length_squared().max(1.0e-8)).clamp(0.0, 1.0);
        let closest = origin + motion * t;
        let radius = profile.radius + self.radius + 0.015;
        let distance = closest.distance_squared(center);
        // An externally placed overlapping body may escape, but cannot deepen
        // the overlap. Normal movement always requires a clear swept disc.
        distance >= radius * radius
            || ((origin - center).length_squared() < radius * radius
                && motion.dot(origin - center) > 0.0
                && (origin + motion - center).length_squared() > (origin - center).length_squared())
    }
}

/// Fires a catch when the predator is genuinely on top of a visible target.
fn try_catch(agent: &mut AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    if !matches!(agent.state, AiState::Pursue { target: _ }) || agent.catch_cooldown > 0.0 {
        return;
    }
    let AiState::Pursue {
        target: target_handle,
    } = agent.state
    else {
        return;
    };
    let Some(target) = ctx.target(target_handle) else {
        return;
    };
    if target.caught || !agent.def.reacts_to_role(target.role.as_deref()) {
        return;
    }
    if !can_catch(agent, target, ctx) {
        return;
    }
    set_state(
        agent,
        AiState::Catch {
            target: target_handle,
        },
        out,
    );
    agent.speed_mps = 0.0;
    agent.path.clear();
    agent.path_goal = None;
    out.events.push((
        EventKind::Caught,
        agent.handle,
        target.instance_id.clone(),
        Some(agent.handle),
    ));
    out.catches.push((agent.handle, target_handle));
}

/// True when the predator may catch this target right now.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam vector addition, subtraction and scaling intentionally use ordinary f32 arithmetic; no integer sizing or indexing is performed here."
)]
fn can_catch(agent: &AiAgent, target: &AiTarget, ctx: &AiTickContext<'_>) -> bool {
    if target.handle == PLAYER_TARGET_HANDLE {
        return false;
    }
    let dx = target.position.x - agent.position.x;
    let dz = target.position.z - agent.position.z;
    #[expect(
        clippy::imprecise_flops,
        reason = "Preserve the existing rounded horizontal distance at the catch threshold."
    )]
    let horizontal = dx.mul_add(dx, dz * dz).sqrt();
    let reach = agent.def.catch_radius + target.radius;
    if horizontal > reach {
        return false;
    }
    if (target.position.y - agent.position.y).abs() > agent.def.catch_height {
        return false;
    }
    // No catch through a wall or a floor: the predator must see its target.
    let from = agent.position + Vec3::new(0.0, (agent.profile.height * 0.5).max(0.1), 0.0);
    let to = target.position + Vec3::new(0.0, (target.height * 0.5).max(0.1), 0.0);
    perception::sight_clear_with_solids(
        ctx.index,
        ctx.walls,
        ctx.leaves,
        ctx.sight_obstacles,
        from,
        to,
        false,
    )
}

/// A stopped closing leaf can cover the actor's starting portal. Planning
/// correctly refuses it, but a capable nearby actor must still be able to
/// request the open end after unlock. This runs only with a budgeted search,
/// and asks for at most one physically nearby, obstructed closing leaf.
fn request_obstructed_closing_door(agent: &AiAgent, ctx: &AiTickContext<'_>, out: &mut AiOutcome) {
    if !agent.profile.can_open_doors {
        return;
    }
    let Some(door) = ctx.doors.iter().find(|door| {
        door.phase() == crate::engine::door::DoorPhase::Closing
            && door.obstructed
            && !door.is_locked()
            && door
                .collider()
                .overlaps_body_y(agent.position.y, agent.profile.height)
            && door.collider().overlaps_disc(
                agent.position.x,
                agent.position.z,
                agent.profile.radius + 0.5,
            )
    }) else {
        return;
    };
    if !out.door_requests.iter().any(|(id, _)| id == &door.def.id) {
        out.door_requests.push((door.def.id.clone(), agent.handle));
    }
}

/// Releases movement noise for one agent; returns the stimuli count.
fn release_noise(agent: &mut AiAgent, out: &mut AiOutcome) -> u64 {
    if agent.speed_mps < NOISE_SPEED_MPS {
        return 0;
    }
    if agent.clock - agent.last_noise_at < NOISE_INTERVAL_S {
        return 0;
    }
    agent.last_noise_at = agent.clock;
    let radius = 3.0 + agent.speed_mps;
    out.stimuli.push(Stimulus {
        position: agent.position,
        radius,
        loudness: 1.0,
        category: "movement".to_string(),
        source: Some(agent.handle),
        age: 0.0,
        player_movement: None,
        movement_serial: None,
    });
    1
}

/// Writes one state transition and reports it once.
fn set_state(agent: &mut AiAgent, state: AiState, out: &mut AiOutcome) {
    if agent.state == state {
        return;
    }
    agent.state = state;
    out.transitions = out.transitions.saturating_add(1);
    out.events.push((
        EventKind::AiState,
        agent.handle,
        state.name().to_string(),
        Some(agent.handle),
    ));
}

#[cfg(test)]
#[path = "../tests/steering_sweep.rs"]
mod steering_sweep;
