//! Exact authored dormancy and bounded activation before rigid-body solving.

use glam::Vec3;
use rapier3d::parry::bounding_volume::{Aabb, BoundingVolume};
use rapier3d::parry::query::{NonlinearRigidMotion, cast_shapes_nonlinear, contact};
use rapier3d::prelude::{Collider, Pose, RigidBodyType};
use rapier3d::utils::AngularInertiaOps;
use serde::Serialize;

use super::collision::{add, point, query_filter, scaled, subtract, vector};
use super::config::{BodyMotion, validate_reset_group};
use super::world::{ItemWorld, Runtime};
use super::{FIXED_STEP, MAX_ITEM_BODIES};

/// Minimum predicted inward contact speed that counts as a physical activation.
pub const ACTIVATION_SPEED: f32 = 0.15;
const CONTACT_MARGIN: f32 = 0.006;
/// Harmless solver-scale contact is allowed; a player wrapped by an authored
/// or become body must leave its solid volume before that body can activate.
const MAX_PLAYER_PENETRATION: f32 = 0.002;

/// Number of previously dormant members activated by an explicit group action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ActivationReport {
    pub activated_count: usize,
}

#[derive(Clone, Copy)]
pub(super) struct WakeSweep {
    key: u64,
    linear: Vec3,
    angular: Vec3,
    remaining: f32,
}

struct WakePrediction {
    motion: NonlinearRigidMotion,
    bounds: Aabb,
    contact_margin: f32,
}

#[derive(Clone, Copy)]
pub(super) struct WakeTarget {
    key: u64,
    bounds: Aabb,
    pose: Pose,
}

#[derive(Clone, Copy)]
struct WakeImpact {
    target: u64,
    normal: Vec3,
    point: Vec3,
    speed: f32,
    source_mass: f32,
    remaining: f32,
}

impl ItemWorld {
    /// Explicitly enables a movable body's configured physics. Ordinary
    /// sleeping bodies are woken, while fixed definitions remain fixed.
    pub fn activate(&mut self, key: u64) -> bool {
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        let activated = runtime.activate_key(key);
        runtime.populate_counts(&mut self.stats);
        activated
    }

    /// Activates existing members of a reusable authored group without moving
    /// their poses or supplying synthetic motion. Already active sleepers wake.
    ///
    /// # Errors
    /// Returns an error for an invalid group name or a group without bodies.
    pub fn activate_group(&mut self, group: &str) -> Result<ActivationReport, String> {
        validate_reset_group(group)?;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or("physics activation group has no bodies")?;
        let keys: Vec<u64> = runtime
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                (entry.reset_group.as_deref() == Some(group)).then_some(key)
            })
            .collect();
        if keys.is_empty() {
            return Err(format!("physics activation group '{group}' has no bodies"));
        }
        let mut activated_count = 0_usize;
        for key in keys {
            let dormant = runtime.entries.get(&key).is_some_and(|entry| entry.dormant);
            if runtime.activate_key(key) && dormant {
                activated_count = activated_count.saturating_add(1);
            }
        }
        runtime.populate_counts(&mut self.stats);
        Ok(ActivationReport { activated_count })
    }
}

impl Runtime {
    /// A dormant or sleeping dynamic prop wakes only if an actual powered
    /// tread supports it. Rapier otherwise never solves its new traction.
    /// A close volume, platform edge, or side hit cannot supply activation.
    pub(super) fn activate_tread_contacts(&mut self) {
        if !self.floor_contacts.has_powered_tread() {
            return;
        }
        let mut touching = [0_u64; MAX_ITEM_BODIES];
        let mut count = 0_usize;
        for &handle in self.floor_contacts.tread_colliders() {
            let Some(floor) = self.world.colliders.get(handle).filter(|c| c.is_enabled()) else {
                continue;
            };
            let Some(lane) = self.floor_contacts.moving_tread(floor.user_data) else {
                continue;
            };
            // One local broad-phase query per powered contact surface (normally
            // one welded collider per belt), independent of the item registry size.
            let bounds = floor.compute_aabb().loosened(CONTACT_MARGIN);
            for (candidate, _) in self
                .world
                .intersect_aabb_conservative(bounds, query_filter())
            {
                let Some(key) = self.key_for_collider(candidate) else {
                    continue;
                };
                let Some(entry) = self.entries.get(&key) else {
                    continue;
                };
                if entry.collider != candidate
                    || entry.motion != BodyMotion::Dynamic
                    || entry.npc_only_movement()
                    || entry.recovery.suspended
                    || touching.get(..count).unwrap_or_default().contains(&key)
                {
                    continue;
                }
                let Some(body) = self.world.bodies.get(entry.body) else {
                    continue;
                };
                if !entry.dormant && !body.is_sleeping() {
                    continue;
                }
                let supported = contact(
                    floor.position(),
                    floor.shape(),
                    body.position(),
                    entry.shape.as_ref(),
                    CONTACT_MARGIN,
                )
                .is_ok_and(|contact| {
                    contact.is_some_and(|surface| {
                        lane.tangent(point(surface.point1), point(surface.normal1))
                            .is_some()
                    })
                });
                if supported && let Some(slot) = touching.get_mut(count) {
                    *slot = key;
                    count = count.saturating_add(1);
                }
            }
        }
        // A body can overlap two tread AABBs. Queue it once, preserve stable
        // key order, and only mutate Rapier after the queries release their borrows.
        let pending = touching.get_mut(..count).unwrap_or_default();
        pending.sort_unstable();
        for &key in pending.iter() {
            let _activated = self.activate_key(key);
        }
    }

    /// The controller stops just before dormant shapes, so waiting for a
    /// solver penetration can never wake them. Treat that same small contact
    /// gap as contact before the all-dormant fast path skips the solver.
    pub(super) fn activate_player_contacts(&mut self) {
        let Some(player) = self.world.colliders.get(self.player_collider) else {
            return;
        };
        if !player.is_enabled() {
            return;
        }
        let player_bounds = player
            .compute_aabb()
            .loosened(CONTACT_MARGIN + MAX_PLAYER_PENETRATION);
        // Both wake deadlines use the published query bounds. The BVH can
        // return fat or stale bounds, so retain the live shape rejection and
        // exact contact test below.
        let mut touching: Vec<u64> = self
            .world
            .intersect_aabb_conservative(
                player_bounds,
                query_filter().exclude_collider(self.player_collider),
            )
            .filter_map(|(handle, _)| {
                let key = self.key_for_collider(handle)?;
                let entry = self.entries.get(&key)?;
                if entry.collider != handle
                    || !entry.dormant
                    || !entry.can_activate()
                    || entry.recovery.suspended
                {
                    return None;
                }
                let body = self.world.bodies.get(entry.body)?;
                if !entry
                    .shape
                    .compute_aabb(body.position())
                    .intersects(&player_bounds)
                {
                    return None;
                }
                contact(
                    body.position(),
                    entry.shape.as_ref(),
                    player.position(),
                    player.shape(),
                    CONTACT_MARGIN + MAX_PLAYER_PENETRATION,
                )
                .is_ok_and(|geometry| {
                    geometry.is_some_and(|surface| surface.dist >= -MAX_PLAYER_PENETRATION)
                })
                .then_some(key)
            })
            .collect();
        // BVH traversal is not body-key order. Collect before changing Rapier.
        touching.sort_unstable();
        for key in touching {
            let _activated = self.activate_key(key);
        }
    }

    pub(super) fn activate_key(&mut self, key: u64) -> bool {
        let Some(entry) = self.entries.get_mut(&key) else {
            return false;
        };
        if !entry.can_activate() || entry.recovery.suspended {
            return false;
        }
        let Some(body) = self.world.bodies.get_mut(entry.body) else {
            return false;
        };
        if entry.dormant {
            if let Some(player) = self.world.colliders.get(self.player_collider)
                && player.is_enabled()
                && !contact(
                    body.position(),
                    entry.shape.as_ref(),
                    player.position(),
                    player.shape(),
                    0.0,
                )
                .is_ok_and(|geometry| {
                    geometry.is_none_or(|surface| surface.dist >= -MAX_PLAYER_PENETRATION)
                })
            {
                return false;
            }
            let motion = match entry.motion {
                BodyMotion::Dynamic => RigidBodyType::Dynamic,
                BodyMotion::Kinematic => RigidBodyType::KinematicPositionBased,
                BodyMotion::Fixed => return false,
            };
            body.set_body_type(motion, true);
            body.set_next_kinematic_position(*body.position());
            entry.dormant = false;
            entry.previous = entry.current;
        }
        self.world.wake_up(entry.body, true);
        true
    }

    /// Wake predictions are bounded by one fixed step and the item body limit.
    /// Queue motion predicts possible impulse propagation; only Rapier
    /// applies the actual collision impulse, after every target is dynamic.
    pub(super) fn activate_impacts(&mut self) {
        if !self.entries.values().any(|entry| {
            entry.dormant && entry.motion == BodyMotion::Dynamic && !entry.npc_only_movement()
        }) {
            return;
        }
        let mut sweeps = std::mem::take(&mut self.wake_sweeps);
        let mut targets = std::mem::take(&mut self.wake_targets);
        sweeps.clear();
        targets.clear();
        self.activation_sweeps(&mut sweeps);
        if !sweeps.is_empty() {
            self.dormant_wake_targets(&mut targets);
        }
        let mut cursor = 0_usize;
        while let Some(sweep) = sweeps.get(cursor).copied() {
            cursor = cursor.saturating_add(1);
            // Waking targets does not step or reposition this sweep's source.
            let Some(prediction) = self.wake_prediction(sweep) else {
                continue;
            };
            for target in &targets {
                if !prediction.bounds.intersects(&target.bounds)
                    || !self
                        .entries
                        .get(&target.key)
                        .is_some_and(|entry| entry.dormant)
                {
                    continue;
                }
                if let Some(impact) = self.predicted_impact(sweep, *target, &prediction)
                    && self.activate_key(target.key)
                    && sweeps.len() < MAX_ITEM_BODIES
                {
                    sweeps.push(self.propagated_sweep(impact));
                }
            }
        }
        self.wake_sweeps = sweeps;
        self.wake_targets = targets;
    }

    fn activation_sweeps(&self, sweeps: &mut Vec<WakeSweep>) {
        for (&key, entry) in &self.entries {
            if entry.motion != BodyMotion::Dynamic || entry.dormant || entry.recovery.suspended {
                continue;
            }
            let Some(body) = self.world.bodies.get(entry.body) else {
                continue;
            };
            if body.is_dynamic() && !body.is_sleeping() {
                let acceleration = add(
                    scaled(point(self.world.gravity), body.gravity_scale()),
                    scaled(point(body.user_force()), 1.0 / body.mass()),
                );
                let linear = add(point(body.linvel()), scaled(acceleration, FIXED_STEP));
                let angular_acceleration = point(
                    body.mass_properties()
                        .effective_world_inv_inertia
                        .transform_vector(body.user_torque()),
                );
                let angular = add(
                    point(body.angvel()),
                    scaled(angular_acceleration, FIXED_STEP),
                );
                if linear.is_finite()
                    && angular.is_finite()
                    && angular.length().mul_add(entry.radius, linear.length()) >= ACTIVATION_SPEED
                {
                    sweeps.push(WakeSweep {
                        key,
                        linear,
                        angular,
                        remaining: FIXED_STEP,
                    });
                }
            }
        }
    }

    fn dormant_wake_targets(&self, targets: &mut Vec<WakeTarget>) {
        for (&key, entry) in &self.entries {
            if entry.motion == BodyMotion::Dynamic
                && entry.dormant
                && !entry.npc_only_movement()
                && let Some(body) = self.world.bodies.get(entry.body)
                && let Some(collider) = self.world.colliders.get(entry.collider)
            {
                targets.push(WakeTarget {
                    key,
                    bounds: collider.compute_aabb(),
                    pose: *body.position(),
                });
            }
        }
    }

    fn wake_prediction(&self, sweep: WakeSweep) -> Option<WakePrediction> {
        let source = self.entries.get(&sweep.key)?;
        let body = self.world.bodies.get(source.body)?;
        // The solver can apply a speculative impulse before shapes overlap.
        // Activate inside the same prediction distance so a dormant fixed
        // receiver cannot rebound a slow incoming body before it wakes.
        let contact_margin = self
            .world
            .integration_parameters
            .prediction_distance()
            .max(CONTACT_MARGIN);
        let motion = NonlinearRigidMotion::new(
            *body.position(),
            body.local_center_of_mass(),
            vector(sweep.linear),
            vector(sweep.angular),
        );
        let end_pose = motion.position_at_time(sweep.remaining);
        let angular_margin = sweep.angular.length()
            * (source.radius + body.local_center_of_mass().length())
            * sweep.remaining;
        let bounds = source
            .shape
            .compute_aabb(body.position())
            .merged(&source.shape.compute_aabb(&end_pose))
            .loosened(contact_margin + angular_margin);
        Some(WakePrediction {
            motion,
            bounds,
            contact_margin,
        })
    }

    fn predicted_impact(
        &self,
        sweep: WakeSweep,
        target: WakeTarget,
        prediction: &WakePrediction,
    ) -> Option<WakeImpact> {
        let source = self.entries.get(&sweep.key)?;
        let destination = self.entries.get(&target.key)?;
        let body = self.world.bodies.get(source.body)?;
        let motion = &prediction.motion;
        let contact_margin = prediction.contact_margin;
        let existing = contact(
            body.position(),
            source.shape.as_ref(),
            &target.pose,
            destination.shape.as_ref(),
            contact_margin,
        )
        .ok()
        .flatten();
        let (time, candidate) = if let Some(existing_contact) = existing {
            (0.0, existing_contact)
        } else {
            // The swept AABB already selected this exact existing target.
            // Query the pair directly, including before the first world step,
            // instead of traversing the world's composite broad-phase again.
            let cast = cast_shapes_nonlinear(
                motion,
                source.shape.as_ref(),
                &NonlinearRigidMotion::constant_position(target.pose),
                destination.shape.as_ref(),
                0.0,
                sweep.remaining,
                false,
            );
            let hit = cast.ok().flatten()?;
            let at_impact = motion.position_at_time(hit.time_of_impact);
            let geometry = contact(
                &at_impact,
                source.shape.as_ref(),
                &target.pose,
                destination.shape.as_ref(),
                contact_margin,
            )
            .ok()
            .flatten()?;
            (hit.time_of_impact, geometry)
        };
        let impact_pose = motion.position_at_time(time);
        let center = point(impact_pose.transform_point(body.local_center_of_mass()));
        let contact_point = point(candidate.point1);
        let velocity = add(
            sweep.linear,
            sweep.angular.cross(subtract(contact_point, center)),
        );
        let normal = point(candidate.normal1);
        let speed = velocity.dot(normal);
        if speed < ACTIVATION_SPEED
            || !speed.is_finite()
            || !self.impact_path_clear(sweep, motion, source.collider, destination.collider)
        {
            return None;
        }
        Some(WakeImpact {
            target: target.key,
            normal,
            point: point(candidate.point2),
            speed,
            source_mass: body.mass(),
            remaining: (sweep.remaining - time).max(0.0),
        })
    }

    fn impact_path_clear(
        &self,
        sweep: WakeSweep,
        motion: &NonlinearRigidMotion,
        source: rapier3d::prelude::ColliderHandle,
        target: rapier3d::prelude::ColliderHandle,
    ) -> bool {
        let Some(incoming) = self.world.colliders.get(source) else {
            return false;
        };
        let Some(receiver) = self.world.colliders.get(target) else {
            return false;
        };
        let incoming_groups = incoming.collision_groups();
        // Match the solver when admitting the receiver and checking obstructions.
        if !incoming_groups.test(receiver.collision_groups()) {
            return false;
        }
        let receiver_time = cast_shapes_nonlinear(
            motion,
            incoming.shape(),
            &NonlinearRigidMotion::constant_position(*receiver.position()),
            receiver.shape(),
            0.0,
            sweep.remaining,
            false,
        )
        .ok()
        .flatten()
        .map_or(sweep.remaining, |hit| hit.time_of_impact);
        let outside_pair = |handle, collider: &Collider| {
            collider.is_enabled()
                && handle != source
                && handle != target
                && !self.is_quiet_support(sweep, motion, incoming, collider)
        };
        let filter = query_filter()
            .groups(incoming_groups)
            .predicate(&outside_pair);
        self.world
            .cast_shape_nonlinear(motion, incoming.shape(), 0.0, receiver_time, false, filter)
            .is_none_or(|(_, hit)| hit.time_of_impact + 1.0e-5 >= receiver_time)
    }

    fn is_quiet_support(
        &self,
        sweep: WakeSweep,
        motion: &NonlinearRigidMotion,
        incoming: &Collider,
        support: &Collider,
    ) -> bool {
        let margin = self.world.integration_parameters.prediction_distance();
        contact(
            &motion.start,
            incoming.shape(),
            support.position(),
            support.shape(),
            margin,
        )
        .is_ok_and(|geometry| {
            geometry.is_some_and(|surface| {
                let center = point(motion.start.transform_point(motion.local_center));
                let velocity = add(
                    sweep.linear,
                    sweep.angular.cross(subtract(point(surface.point1), center)),
                );
                velocity.dot(point(surface.normal1)) < ACTIVATION_SPEED
            })
        })
    }

    fn propagated_sweep(&self, impact: WakeImpact) -> WakeSweep {
        let mut result = WakeSweep {
            key: impact.target,
            linear: Vec3::ZERO,
            angular: Vec3::ZERO,
            remaining: impact.remaining,
        };
        if let Some(entry) = self.entries.get(&impact.target)
            && let Some(body) = self.world.bodies.get(entry.body)
        {
            // Elastic reduced-mass impulse is a conservative wake prediction.
            // It never supplies velocity or energy to the actual rigid body.
            let impulse = 2.0 * impact.source_mass * body.mass()
                / (impact.source_mass + body.mass())
                * impact.speed;
            let momentum = scaled(impact.normal, impulse);
            result.linear = scaled(momentum, 1.0 / body.mass());
            let torque = subtract(impact.point, point(body.center_of_mass())).cross(momentum);
            result.angular = point(
                body.mass_properties()
                    .effective_world_inv_inertia
                    .transform_vector(vector(torque)),
            );
        }
        result
    }
}
