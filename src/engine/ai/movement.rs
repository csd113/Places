//! Collision-respecting locomotion for AI agents.
//!
//! Movement uses exact horizontal disc sweeps against static solids, live
//! door leaves and current physical item bounds. Each short substep retains
//! the nearest supported storey and checks the body's actual headroom and
//! shared step/slope rule. A path supplies direction; it never teleports a body.
//!
//! The bake and mover use [`crate::engine::nav::NAV_MOVE_SUBSTEP_M`] and the same
//! surface identity and collision rules. Reported speed measures distance
//! actually travelled, including partial progress before a blocked substep.

use glam::{Vec2, Vec3};

use crate::engine::collision::{
    DoorCollider, HorizontalWorld, WallAabb, disc_segment_blocked, door_segment_blocked,
    dynamic_disc_segment_blocked,
};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::door::Doors;
use crate::engine::entity::{ENTITY_TURN_RATE_DEGREES_PER_SECOND, turn_toward};
use crate::engine::level::{WalkableCeiling, WalkableFloor};
use crate::engine::nav::{CELL_SLOPED, NAV_MOVE_SUBSTEP_M, neighbour_rule};

use super::AiState;

/// How close an agent must come to a waypoint for it to count as reached.
pub const ARRIVE_RADIUS_M: f32 = 0.05;

/// Keep arrivals well inside a default 20 cm navigation cell so an actor
/// reaches a corridor corner before turning toward its next segment.
#[must_use]
pub const fn arrival_radius(radius: f32) -> f32 {
    radius.clamp(0.025, ARRIVE_RADIUS_M)
}

/// Largest simulation step one move call integrates, in seconds.
pub const MAX_MOVE_STEP_S: f32 = 0.10;

/// The pose cue for one locomotion state and speed.
#[must_use]
pub fn cue_for(state: AiState, speed_mps: f32) -> crate::engine::entity::PoseCue {
    if state.is_moving() && speed_mps > 0.01 {
        crate::engine::entity::PoseCue::Walk {
            speed_mps: speed_mps.max(0.01),
        }
    } else {
        crate::engine::entity::PoseCue::Idle
    }
}

/// What one move call did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MoveStep {
    /// The body advanced (or is still moving); carries the new pose.
    Moved {
        /// New feet position.
        position: Vec3,
        /// New yaw in degrees.
        yaw_degrees: f32,
        /// Distance covered this call, in metres per second.
        speed_mps: f32,
    },
    /// Something physical refuses the next substep.
    Blocked,
    /// The waypoint is within [`ARRIVE_RADIUS_M`].
    Arrived,
}

/// One agent's moving body.
#[derive(Debug, Clone, Copy)]
pub struct AgentMove {
    /// Current feet position.
    pub position: Vec3,
    /// Current yaw in degrees.
    pub yaw_degrees: f32,
    /// Body disc radius.
    pub radius: f32,
    /// Body height.
    pub height: f32,
    /// Largest surface rise the body walks up.
    pub step_height: f32,
    /// Largest rise per metre of run the body walks.
    pub max_slope: f32,
    /// Desired speed in m/s.
    pub speed_mps: f32,
}

impl AgentMove {
    /// Advances toward `waypoint`, resolving collision and floor support.
    ///
    /// `leaves` are the world's live door colliders, so a moving leaf blocks
    /// exactly as it does for the player.
    pub fn step(
        &mut self,
        waypoint: Vec3,
        delta: f32,
        walls: &[WallAabb],
        index: &CollisionIndex,
        floor: &WalkableFloor,
        doors: &Doors,
    ) -> MoveStep {
        let leaves = doors.colliders();
        self.step_with_leaves(waypoint, delta, walls, index, floor, &leaves)
    }

    /// [`Self::step`] against a caller-held leaf list.
    pub fn step_with_leaves(
        &mut self,
        waypoint: Vec3,
        delta: f32,
        walls: &[WallAabb],
        index: &CollisionIndex,
        floor: &WalkableFloor,
        leaves: &[DoorCollider],
    ) -> MoveStep {
        self.step_with_solids(
            waypoint,
            delta,
            walls,
            index,
            floor,
            &WalkableCeiling::default(),
            leaves,
            &[],
        )
    }

    /// Movement against the same live physical boxes the route overlay reads.
    #[expect(
        clippy::too_many_arguments,
        reason = "Keep the public movement entry point and its independently supplied collision inputs."
    )]
    pub fn step_with_solids(
        &mut self,
        waypoint: Vec3,
        delta: f32,
        walls: &[WallAabb],
        index: &CollisionIndex,
        floor: &WalkableFloor,
        ceiling: &WalkableCeiling,
        leaves: &[DoorCollider],
        solids: &[WallAabb],
    ) -> MoveStep {
        self.step_in_world(
            waypoint,
            delta,
            &HorizontalWorld {
                index,
                walls,
                doors: leaves,
                ceiling,
                floor,
                debug: false,
            },
            solids,
            arrival_radius(self.radius),
        )
    }

    /// Walks an already validated route leg all the way to its waypoint.
    pub(in crate::engine) fn step_exact(
        &mut self,
        waypoint: Vec3,
        delta: f32,
        world: &HorizontalWorld<'_>,
        solids: &[WallAabb],
    ) -> MoveStep {
        self.step_in_world(waypoint, delta, world, solids, 0.0)
    }

    fn step_in_world(
        &mut self,
        waypoint: Vec3,
        delta: f32,
        world: &HorizontalWorld<'_>,
        solids: &[WallAabb],
        arrival_m: f32,
    ) -> MoveStep {
        if !waypoint.is_finite() || !self.position.is_finite() {
            return MoveStep::Blocked;
        }
        if !delta.is_finite() || delta <= 0.0 {
            return MoveStep::Moved {
                position: self.position,
                yaw_degrees: self.yaw_degrees,
                speed_mps: 0.0,
            };
        }
        if !headroom_clear(
            self,
            self.position,
            world.floor,
            world.ceiling,
            world.index,
            world.walls,
        ) {
            return MoveStep::Blocked;
        }
        let step_delta = delta.clamp(0.0, MAX_MOVE_STEP_S);
        let flat = Vec3::new(
            waypoint.x - self.position.x,
            0.0,
            waypoint.z - self.position.z,
        );
        let distance = flat.length();
        let exact = arrival_m <= 0.0;
        if if exact {
            distance <= 0.0
                && (waypoint.y - self.position.y).abs() <= crate::engine::collision::STEP_EPS
        } else {
            waypoint.distance(self.position) <= arrival_m
        } {
            return MoveStep::Arrived;
        }
        let Some(direction) = flat.try_normalize() else {
            return MoveStep::Blocked;
        };
        let target_yaw = direction.x.atan2(direction.z).to_degrees();
        self.yaw_degrees = turn_toward(
            self.yaw_degrees.to_radians(),
            target_yaw.to_radians(),
            ENTITY_TURN_RATE_DEGREES_PER_SECOND.to_radians() * step_delta,
        )
        .to_degrees();
        let travel = (self.speed_mps * step_delta).min(distance);
        if travel <= 0.0 {
            return MoveStep::Arrived;
        }
        let substep_count = (travel / NAV_MOVE_SUBSTEP_M).ceil().clamp(1.0, 64.0);
        let substep = travel / substep_count;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::as_conversions,
            reason = "The substep count is clamped to 1..=64 before casting; a NaN count retains the existing zero-step saturation behavior."
        )]
        let count = substep_count as u32;
        let mut moved = 0.0_f32;
        for step in 1..=count {
            #[expect(
                clippy::arithmetic_side_effects,
                reason = "glam vector addition, subtraction and scaling intentionally use ordinary f32 arithmetic; no integer sizing or indexing is performed here."
            )]
            let candidate = if exact && step == count && travel >= distance {
                waypoint
            } else {
                self.position + direction * substep
            };
            let Some(next) = self.substep(candidate, world, solids) else {
                return self.progress(moved, step_delta, exact);
            };
            moved += self.position.distance(next);
            self.position = next;
        }
        self.progress(moved, step_delta, exact)
    }

    fn substep(
        &self,
        candidate: Vec3,
        world: &HorizontalWorld<'_>,
        solids: &[WallAabb],
    ) -> Option<Vec3> {
        let floor_y = support_step(
            self,
            self.position,
            candidate,
            world.floor,
            world.ceiling,
            world.index,
            world.walls,
        )?;
        let from = Vec2::new(self.position.x, self.position.z);
        let to = Vec2::new(candidate.x, candidate.z);
        let feet = self.position.y.min(floor_y);
        let sweep_height = self.height + (floor_y - self.position.y).abs();
        let head_blocked = [from, to].into_iter().any(|point| {
            world
                .ceiling
                .ceiling_above_disc(point.x, point.y, self.radius, feet)
                .is_some_and(|underside| {
                    feet + sweep_height > underside + crate::engine::collision::CONTACT_EPS
                })
        });
        if head_blocked
            || disc_segment_blocked(
                from,
                to,
                self.radius,
                feet,
                sweep_height,
                self.step_height,
                world.index,
                world.walls,
            )
            || dynamic_disc_segment_blocked(from, to, self.radius, feet, sweep_height, solids)
            || door_segment_blocked(from, to, self.radius, feet, sweep_height, world.doors)
        {
            return None;
        }
        Some(Vec3::new(candidate.x, floor_y, candidate.z))
    }

    fn progress(&self, moved: f32, delta: f32, exact: bool) -> MoveStep {
        // A collision-checked exact waypoint may have a sub-micrometre
        // residual. Keep that final motion so the next leg can begin.
        let threshold = if exact { 0.0 } else { 1.0e-6 };
        if moved <= threshold {
            MoveStep::Blocked
        } else {
            MoveStep::Moved {
                position: self.position,
                yaw_degrees: self.yaw_degrees,
                speed_mps: moved / delta.max(1.0e-4),
            }
        }
    }
}

impl super::AiWorld {
    /// Passive support carries ordinary agents through the same collision
    /// sweep as intentional movement, without changing facing or walk cues.
    pub(in crate::engine) fn carry_on_escalators(
        &mut self,
        ctx: &super::AiTickContext<'_>,
        escalators: &[crate::engine::escalator::Escalator],
        seconds: f32,
        out: &mut super::AiOutcome,
    ) {
        if seconds <= 0.0
            || !escalators
                .iter()
                .any(crate::engine::escalator::Escalator::powered_this_frame)
        {
            return;
        }
        let mut moved = std::collections::HashMap::new();
        for agent in &mut self.agents {
            if agent.caught
                || matches!(agent.state, AiState::Hidden | AiState::Catch { target: _ })
                || ctx.scripted.contains(&agent.handle)
            {
                continue;
            }
            let Some(escalator) = ctx
                .floor
                .escalator_under_point(agent.position)
                .and_then(|slot| escalators.get(slot))
                .filter(|item| item.powered_this_frame() && item.lane.contains(agent.position))
            else {
                continue;
            };
            let drive = escalator.lane.planar_velocity();
            let mut body = AgentMove {
                position: agent.position,
                yaw_degrees: agent.yaw_degrees,
                radius: agent.profile.radius,
                height: agent.profile.height,
                step_height: agent.profile.step_height,
                max_slope: agent.profile.max_slope,
                speed_mps: drive.length(),
            };
            // A longer directional target avoids the usual arrival dead zone;
            // speed and delta, not the lookahead, bound the actual motion.
            let target = Vec3::new(
                agent.position.x + drive.x,
                agent.position.y,
                agent.position.z + drive.y,
            );
            if let MoveStep::Moved {
                position,
                yaw_degrees: _,
                speed_mps: _,
            } = body.step_with_solids(
                target,
                seconds,
                ctx.walls,
                ctx.index,
                ctx.floor,
                ctx.ceiling,
                ctx.leaves,
                ctx.obstacles,
            ) && super::actor_segment_clear(agent, agent.position, position, ctx, &moved)
            {
                agent.position = position;
                if agent.def.behavior == super::AiBehavior::Idler
                    && agent.state == AiState::Idle
                    && agent.def.home_bounds.is_none()
                    && agent.navigation_goal.is_none()
                    && agent.after_script_move.is_none()
                {
                    // Passive carry is not a walk away from an authored task.
                    // Keep this ordinary idler with its new resting support.
                    agent.carried_idle_post = Some(position);
                }
                let _prior = moved.insert(agent.handle, position);
                out.moved
                    .push((agent.handle, position, agent.yaw_degrees, agent.spawned));
            }
        }
    }
}

/// Support reached by walking short samples from the current storey.
/// Choosing the closest emitted surface prevents a higher room from winning a
/// long steering probe merely because it lies within the slope search bound.
pub(super) fn surface_along(
    body: &AgentMove,
    target: Vec2,
    floor: &WalkableFloor,
    ceiling: &WalkableCeiling,
    index: &CollisionIndex,
    walls: &[WallAabb],
) -> Option<f32> {
    let _work = crate::engine::perf::workload::span("terrain_probe", 1);
    surface_along_checked(body, target, floor, ceiling, index, walls, |_, _| true)
}

/// Elevation can only widen the swept vertical interval in
/// `AiTarget::clears_segment`. The horizontal sweep, including escape from
/// initial overlap, is independent of elevation. Recheck a changed height.
pub(super) fn steering_probe(
    from: Vec3,
    x: f32,
    z: f32,
    clear: impl Fn(Vec3) -> bool,
    terrain: impl FnOnce() -> Option<f32>,
    allowed: impl FnOnce(Vec3) -> bool,
) -> Option<Vec3> {
    if !clear(Vec3::new(x, from.y, z)) {
        let _skip = crate::engine::perf::workload::span("blocked_probe", 1);
        return None;
    }
    let point = Vec3::new(x, terrain()?, z);
    (allowed(point) && (point.y.to_bits() == from.y.to_bits() || clear(point))).then_some(point)
}

/// Uses ordinary walking support and lets the caller reject each walked segment.
pub(crate) fn surface_along_checked(
    body: &AgentMove,
    target: Vec2,
    floor: &WalkableFloor,
    ceiling: &WalkableCeiling,
    index: &CollisionIndex,
    walls: &[WallAabb],
    mut permits: impl FnMut(Vec3, Vec3) -> bool,
) -> Option<f32> {
    let distance = Vec2::new(body.position.x, body.position.z).distance(target);
    let mut point = body.position;
    let mut travelled = 0.0_f32;
    for _ in 0_u8..32 {
        if travelled >= distance {
            return Some(point.y);
        }
        travelled = (travelled + NAV_MOVE_SUBSTEP_M).min(distance);
        let t = travelled / distance.max(1.0e-6);
        let next = Vec3::new(
            (target.x - body.position.x).mul_add(t, body.position.x),
            point.y,
            (target.y - body.position.z).mul_add(t, body.position.z),
        );
        let y = support_step(body, point, next, floor, ceiling, index, walls)?;
        let supported = Vec3::new(next.x, y, next.z);
        if !permits(point, supported) {
            return None;
        }
        point = supported;
    }
    None
}

fn support_step(
    body: &AgentMove,
    from: Vec3,
    to: Vec3,
    floor: &WalkableFloor,
    ceiling: &WalkableCeiling,
    index: &CollisionIndex,
    walls: &[WallAabb],
) -> Option<f32> {
    let distance = (to.x - from.x).hypot(to.z - from.z);
    #[expect(
        clippy::suboptimal_flops,
        reason = "Preserve the separately rounded slope contribution at the step boundary."
    )]
    let reach = body.step_height + body.max_slope * distance + crate::engine::collision::STEP_EPS;
    let flags = |x, z, height| {
        if floor.walk_surface_sloped(x, z, height) {
            CELL_SLOPED
        } else {
            0
        }
    };
    let profile = crate::engine::package::navigation::NavClass {
        radius: body.radius,
        height: body.height,
        step_height: body.step_height,
        max_slope: body.max_slope,
    };
    let from_flags = flags(from.x, from.z, from.y);
    let mut selected: Option<f32> = None;
    floor.for_each_walk_surface(to.x, to.z, |y| {
        if (y - from.y).abs() <= reach
            && selected.is_none_or(|previous| (y - from.y).abs() < (previous - from.y).abs())
            && neighbour_rule(
                from.y,
                y,
                distance,
                from_flags,
                flags(to.x, to.z, y),
                &profile,
            )
            && headroom_clear(body, Vec3::new(to.x, y, to.z), floor, ceiling, index, walls)
        {
            selected = Some(y);
        }
    });
    selected
}

fn headroom_clear(
    body: &AgentMove,
    position: Vec3,
    floor: &WalkableFloor,
    ceiling: &WalkableCeiling,
    index: &CollisionIndex,
    walls: &[WallAabb],
) -> bool {
    let Vec3 { x, y, z } = position;
    let point = Vec2::new(x, z);
    let underside = ceiling
        .ceiling_above_disc(x, z, body.radius, y)
        .into_iter()
        // A leading disc may step onto an adjacent landing, while a slab
        // directly above the centre remains real overhead clearance.
        .chain(floor.lowest_room_underside(point, body.radius, y + body.step_height))
        .chain(floor.lowest_room_underside(point, 1.0e-4, y))
        .chain(crate::engine::collision::lowest_underside_indexed(
            index,
            x,
            z,
            body.radius,
            y,
            walls,
        ))
        .min_by(f32::total_cmp);
    underside.is_none_or(|height| y + body.height <= height + crate::engine::collision::CONTACT_EPS)
}
