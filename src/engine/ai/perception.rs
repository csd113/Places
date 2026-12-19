//! Perception: sight with range, field of view and collision occlusion, and
//! hearing from gameplay stimuli.
//!
//! Perception is deliberately decoupled from rendering and audio. A stimulus
//! is a typed record â€” position, radius, loudness, category and source â€” that
//! gameplay systems publish (movement, doors, switches, spawns). Hearing reads
//! those records; sight raycasts the real static collision boxes and live door
//! leaves. Both are evaluated on a staggered interval per agent by
//! [`crate::engine::ai::AiWorld`], never as a global per-frame scan.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use glam::Vec3;

use crate::engine::collision::{DoorCollider, WallAabb, ray_aabb_entry};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::door::{DoorRuntime, Doors};
use crate::engine::entities::WorldContext;
use crate::engine::entities::id::EntityHandle;

use super::{AiAgent, AiTickContext};

/// One observation boundary for both Luau actor reads and scripted Patrol.
#[derive(Default)]
pub(crate) struct ActorSight {
    actors: Vec<ActorSightSample>,
    eye: Vec3,
    leaves: Vec<DoorCollider>,
    solids: Vec<WallAabb>,
    statics: Option<(Arc<Vec<WallAabb>>, CollisionIndex)>,
}

struct ActorSightSample {
    handle: EntityHandle,
    torso: Vec3,
    visible: Cell<Option<bool>>,
}

impl ActorSight {
    pub(crate) fn clear(&mut self) {
        self.actors.clear();
    }

    /// Snapshot only what the original player-to-torso ray read. This survives
    /// the sim tick for input, hints, and other handlers that run between ticks.
    pub(crate) fn capture(
        &mut self,
        ctx: &WorldContext<'_>,
        shared_walls: Option<&Arc<Vec<WallAabb>>>,
        agents: &[AiAgent],
        doors: &Doors,
        solids: &[WallAabb],
    ) {
        if !self.statics.as_ref().is_some_and(|(previous, _)| {
            shared_walls.is_some_and(|walls| Arc::ptr_eq(previous, walls))
        }) {
            let walls = shared_walls.map_or_else(|| Arc::new(ctx.walls.to_vec()), Arc::clone);
            self.statics = Some((walls, ctx.index.fork()));
        }
        self.eye = ctx.eye;
        self.leaves.clear();
        self.leaves
            .extend(doors.live_leaves().map(DoorRuntime::collider));
        self.solids.clear();
        self.solids.extend_from_slice(solids);
        self.actors
            .extend(agents.iter().map(|agent| ActorSightSample {
                handle: agent.handle,
                torso: Vec3::new(
                    agent.position.x,
                    agent.profile.height.mul_add(0.6, agent.position.y),
                    agent.position.z,
                ),
                visible: Cell::new(None),
            }));
        self.actors.sort_unstable_by_key(|actor| actor.handle);
    }

    pub(crate) fn visible(&self, handle: EntityHandle, deferred_ns: Option<&AtomicU64>) -> bool {
        let Some(actor) = self
            .actors
            .binary_search_by_key(&handle, |sample| sample.handle)
            .ok()
            .and_then(|slot| self.actors.get(slot))
        else {
            return false;
        };
        if let Some(visible) = actor.visible.get() {
            return visible;
        }
        let Some((walls, index)) = &self.statics else {
            return false;
        };
        let started = deferred_ns.map(|_| Instant::now());
        let visible = sight_clear_with_solids(
            index,
            walls,
            &self.leaves,
            &self.solids,
            self.eye,
            actor.torso,
            false,
        );
        if let Some((ray_start, deferred)) = started.zip(deferred_ns) {
            let elapsed = u64::try_from(ray_start.elapsed().as_nanos()).unwrap_or(u64::MAX);
            let _previous = deferred.fetch_add(elapsed, Ordering::Relaxed);
        }
        actor.visible.set(Some(visible));
        visible
    }
}

/// How long a stimulus stays audible, in seconds.
pub const STIMULUS_TTL_S: f32 = 3.0;

/// Largest number of stimuli one world retains.
pub const MAX_STIMULI: usize = 64;

/// Collision stance sampled when the player actually makes a footstep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum PlayerMovement {
    Walking,
    Crouched,
}

impl PlayerMovement {
    /// Hard outer emission radius, independent of output gain and event age.
    #[must_use]
    pub const fn radius(self) -> f32 {
        match self {
            Self::Walking => 15.0,
            Self::Crouched => 1.0,
        }
    }
}

/// One gameplay stimulus an agent can hear.
#[derive(Debug, Clone, PartialEq)]
pub struct Stimulus {
    /// World position where it happened.
    pub position: Vec3,
    /// Audible radius, in metres.
    pub radius: f32,
    /// Relative loudness multiplier, `1.0` ordinary.
    pub loudness: f32,
    /// Category tag (`movement`, `door`, `interact`, `spawn`, ...).
    pub category: String,
    /// The entity that caused it, when known.
    pub source: Option<EntityHandle>,
    /// Age in seconds when it was published.
    pub age: f32,
    /// Explicit player-footstep policy; other movement/noises retain their fade.
    pub player_movement: Option<PlayerMovement>,
    /// World-local identity for an explicitly published player footstep.
    pub movement_serial: Option<u64>,
}

impl Stimulus {
    /// One player-owned footstep at the actual hull center. The emitted stance
    /// and origin remain fixed for the existing TTL, including after rest/duck.
    #[must_use]
    pub fn player_footstep(position: Vec3, movement: PlayerMovement, serial: u64) -> Self {
        Self {
            position,
            radius: movement.radius(),
            loudness: 1.0,
            category: "movement".into(),
            source: Some(super::PLAYER_TARGET_HANDLE),
            age: 0.0,
            player_movement: Some(movement),
            movement_serial: Some(serial),
        }
    }

    /// Shared 3D eligibility for generic and typed listeners. Authored receiver
    /// caps still apply, including zero; neither collider nor sight adds padding.
    #[must_use]
    pub fn heard_at(&self, listener: Vec3, cap: f32) -> bool {
        let radius = self.audible_radius(0.0);
        cap > 0.0 && radius > 0.0 && self.position.distance(listener) <= cap.min(radius)
    }

    /// True when the stimulus is still worth hearing.
    #[must_use]
    pub fn is_fresh(&self, extra_age: f32) -> bool {
        self.age + extra_age <= STIMULUS_TTL_S
    }

    /// The audible radius after aging and loudness.
    #[must_use]
    pub fn audible_radius(&self, extra_age: f32) -> f32 {
        if let Some(movement) = self.player_movement {
            return if self.is_fresh(extra_age) {
                movement.radius()
            } else {
                0.0
            };
        }
        let fade = (1.0 - (self.age + extra_age) / STIMULUS_TTL_S).clamp(0.0, 1.0);
        self.radius * self.loudness.max(0.0) * fade
    }
}

/// One perceived contact.
#[derive(Debug, Clone, PartialEq)]
pub struct Perceived {
    /// The source entity.
    pub handle: EntityHandle,
    /// Where it was perceived.
    pub position: Vec3,
    /// Its body radius, when it is an agent.
    pub radius: f32,
    /// Its body height, when it is an agent.
    pub height: f32,
    /// Its advertised role tag (`""` for an anonymous stimulus).
    pub role: String,
    /// True when only hearing found it.
    pub heard_only: bool,
    /// Seconds since the contact was established.
    pub age: f32,
}

/// Perceives the best contact for one agent: the nearest reacting sighting, or
/// the newest audible stimulus.
#[must_use]
pub fn perceive(agent: &AiAgent, ctx: &AiTickContext<'_>) -> Option<Perceived> {
    if let Some(sighted) = sight_target(agent, ctx) {
        return Some(sighted);
    }
    heard(agent, ctx)
}

/// The nearest sighted agent within range, field of view and line of sight.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam vector addition, subtraction and scaling intentionally use ordinary f32 arithmetic; no integer sizing or indexing is performed here."
)]
fn sight_target(agent: &AiAgent, ctx: &AiTickContext<'_>) -> Option<Perceived> {
    if agent.def.sight_range <= 0.0 {
        return None;
    }
    let eye = agent.position + Vec3::new(0.0, (agent.profile.height * 0.5).max(0.05), 0.0);
    let facing = yaw_direction(agent.yaw_degrees);
    let half_fov = (agent.def.sight_fov_degrees * 0.5)
        .to_radians()
        .min(std::f32::consts::PI);
    let mut best: Option<(f32, &super::AiTarget)> = None;
    for target in ctx.targets {
        if target.handle == agent.handle || target.caught {
            continue;
        }
        if !agent.def.reacts_to.is_empty() && !agent.def.reacts_to_role(target.role.as_deref()) {
            continue;
        }
        let to_target = target.position - agent.position;
        let distance = to_target.length();
        if distance > agent.def.sight_range + target.radius {
            continue;
        }
        if !best
            .as_ref()
            .is_none_or(|(best_distance, _)| distance < *best_distance)
        {
            continue;
        }
        // Across floors: a body more than its own height away vertically is
        // never a sighting, even when the ray misses a thin slab.
        if (target.position.y - agent.position.y).abs() > agent.def.catch_height + target.height {
            continue;
        }
        // A body inside the personal bubble is visible regardless of facing.
        let bubble = agent.profile.radius + target.radius + 0.35;
        if distance > bubble && agent.def.sight_fov_degrees < 360.0 {
            let flat = Vec3::new(to_target.x, 0.0, to_target.z);
            let Some(unit_direction) = flat.try_normalize() else {
                continue;
            };
            let angle = unit_direction.dot(facing).clamp(-1.0, 1.0).acos();
            if angle > half_fov {
                continue;
            }
        }
        let gaze = target.position + Vec3::new(0.0, (target.height * 0.5).max(0.05), 0.0);
        if !sight_clear_with_solids(
            ctx.index,
            ctx.walls,
            ctx.leaves,
            ctx.sight_obstacles,
            eye,
            gaze,
            false,
        ) {
            continue;
        }
        best = Some((distance, target));
    }
    best.map(|(_, target)| Perceived {
        handle: target.handle,
        position: target.position,
        radius: target.radius,
        height: target.height,
        role: target.role.clone().unwrap_or_default(),
        heard_only: false,
        age: 0.0,
    })
}

/// The newest audible stimulus, resolved to its source's role when it has one.
fn heard(agent: &AiAgent, ctx: &AiTickContext<'_>) -> Option<Perceived> {
    if agent.def.hearing_range <= 0.0 {
        return None;
    }
    let mut best: Option<(f32, &Stimulus)> = None;
    for stimulus in ctx.stimuli {
        if stimulus.source == Some(agent.handle) {
            continue;
        }
        let radius = stimulus.audible_radius(0.0);
        if !stimulus.heard_at(agent.position, agent.def.hearing_range) {
            continue;
        }
        // Prefer the freshest stimulus, then the loudest proximity.
        let score = stimulus.age - radius / 100.0;
        if best
            .as_ref()
            .is_none_or(|(best_score, _)| score < *best_score)
        {
            best = Some((score, stimulus));
        }
    }
    best.map(|(_, stimulus)| {
        let source_target = stimulus
            .source
            .and_then(|handle| ctx.targets.iter().find(|target| target.handle == handle));
        Perceived {
            handle: stimulus.source.unwrap_or(agent.handle),
            position: stimulus.position,
            radius: source_target.map_or(0.0, |target| target.radius),
            height: source_target.map_or(0.0, |target| target.height),
            role: source_target
                .and_then(|target| target.role.clone())
                .unwrap_or_default(),
            heard_only: true,
            age: stimulus.age,
        }
    })
}

/// True when nothing blocks the straight segment between two eye points.
///
/// Static collision boxes are tested through the spatial index and live door
/// leaves linearly; the first blocker short-circuits the segment.
#[must_use]
pub fn sight_clear(
    index: &CollisionIndex,
    walls: &[WallAabb],
    doors: &Doors,
    from: Vec3,
    to: Vec3,
) -> bool {
    let colliders = doors.colliders();
    sight_clear_with_leaves(index, walls, &colliders, from, to)
}

/// [`sight_clear`] against a caller-provided leaf list, for hot loops that
/// already hold the world's live colliders.
#[must_use]
pub fn sight_clear_with_leaves(
    index: &CollisionIndex,
    walls: &[WallAabb],
    leaves: &[DoorCollider],
    from: Vec3,
    to: Vec3,
) -> bool {
    if !from.is_finite() || !to.is_finite() {
        return false;
    }
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "glam vector addition, subtraction and scaling intentionally use ordinary f32 arithmetic; no integer sizing or indexing is performed here."
    )]
    let delta = to - from;
    let distance = delta.length();
    if distance <= 1.0e-4 {
        return true;
    }
    let Some(direction) = delta.try_normalize() else {
        return true;
    };
    let mut nearest = distance;
    index.for_each_ray(from, direction, distance, walls, |wall| {
        if let Some(entry) = ray_aabb_entry(
            from,
            direction,
            [wall.min_x, wall.min_y, wall.min_z],
            [wall.max_x, wall.max_y, wall.max_z],
        ) && entry < nearest
        {
            nearest = entry;
        }
    });
    for collider in leaves {
        if let Some(entry) = collider.ray_entry(from, direction, distance)
            && entry < nearest
        {
            nearest = entry;
        }
    }
    nearest >= distance - 1.0e-4
}

/// The common collision LOS for baseline, tasks and scoped Luau observations.
///
/// Object queries may exclude the body containing their endpoint; actor queries
/// never do, so a held or moved solid cannot reveal a player through itself.
#[must_use]
pub fn sight_clear_with_solids(
    index: &CollisionIndex,
    walls: &[WallAabb],
    leaves: &[DoorCollider],
    solids: &[WallAabb],
    from: Vec3,
    to: Vec3,
    object_endpoint: bool,
) -> bool {
    sight_clear_with_ignored_body(
        index,
        walls,
        leaves,
        solids,
        from,
        to,
        object_endpoint.then_some(to),
    )
}

/// Contact queries exclude only the intended physical body's observed anchor.
/// This also permits a released parcel to occlude its own destination contact.
#[must_use]
pub fn sight_clear_with_ignored_body(
    index: &CollisionIndex,
    walls: &[WallAabb],
    leaves: &[DoorCollider],
    solids: &[WallAabb],
    from: Vec3,
    to: Vec3,
    body_anchor: Option<Vec3>,
) -> bool {
    sight_clear_except(index, walls, leaves, solids, from, to, |_, solid| {
        body_anchor.is_some_and(|anchor| {
            anchor.x >= solid.min_x
                && anchor.x <= solid.max_x
                && anchor.y >= solid.min_y
                && anchor.y <= solid.max_y
                && anchor.z >= solid.min_z
                && anchor.z <= solid.max_z
        })
    })
}

/// Exact collider exclusion for a known held or recently released item.
pub(super) fn sight_clear_with_ignored_item(
    ctx: &super::AiTickContext<'_>,
    from: Vec3,
    to: Vec3,
    body_key: u64,
) -> bool {
    let ignored = ctx
        .sight_obstacle_keys
        .iter()
        .position(|key| *key == body_key);
    sight_clear_except(
        ctx.index,
        ctx.walls,
        ctx.leaves,
        ctx.sight_obstacles,
        from,
        to,
        |index, _| ignored == Some(index),
    )
}

fn sight_clear_except(
    index: &CollisionIndex,
    walls: &[WallAabb],
    leaves: &[DoorCollider],
    solids: &[WallAabb],
    from: Vec3,
    to: Vec3,
    ignored: impl Fn(usize, &WallAabb) -> bool,
) -> bool {
    sight_clear_with_leaves(index, walls, leaves, from, to)
        && !solids.iter().enumerate().any(|(slot, solid)| {
            !ignored(slot, solid)
                && crate::engine::collision::segment_overlaps_aabb(
                    from,
                    to,
                    [solid.min_x, solid.min_y, solid.min_z],
                    [solid.max_x, solid.max_y, solid.max_z],
                )
        })
}

/// The unit facing direction of a yaw in degrees.
#[must_use]
pub fn yaw_direction(yaw_degrees: f32) -> Vec3 {
    let yaw = yaw_degrees.to_radians();
    Vec3::new(yaw.sin(), 0.0, yaw.cos())
}
