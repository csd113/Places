//! Check destinations before restoring a group, an authored layout or a transferred item.

use super::{
    BodyEntry, ItemPose, ItemWorld, PhysicsStats, ResetReport, Runtime, SimulationState,
    validated_item_pose,
};
use crate::engine::physics::collision::{add, model_shape, pose, query_filter, scaled, subtract};
use crate::engine::physics::config::{BodyMotion, PhysicsDef, validate_reset_group};
use crate::engine::physics::impacts::ImpactMotion;
use crate::engine::physics::recovery::RecoveryState;
use glam::Vec3;
use rapier3d::parry::query::{ShapeCastOptions, contact as shape_contact};
use rapier3d::prelude::{QueryFilterFlags, Vector};

impl ItemWorld {
    /// Restores existing group members to their authored model-origin poses.
    /// All destinations are checked before any pose, held state or velocity is
    /// changed. Unrelated bodies and their solver history remain untouched.
    ///
    /// # Errors
    /// Rejects malformed/unknown groups or a destination blocked by the live
    /// player, a door or an unrelated body. Authored members retain their
    /// original static-world placement; explicit runtime spawns also check
    /// world geometry. Group scattering is ignored.
    pub fn reset_group(&mut self, group: &str) -> Result<ResetReport, String> {
        self.reset_group_with_keys(group).map(|(report, _)| report)
    }

    /// Return the exact sorted body keys committed by this reset for replication.
    pub(crate) fn reset_group_with_keys(
        &mut self,
        group: &str,
    ) -> Result<(ResetReport, Vec<u64>), String> {
        validate_reset_group(group)?;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or("physics reset group has no bodies")?;
        let keys: Vec<u64> = runtime
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                (entry.reset_group.as_deref() == Some(group)).then_some(key)
            })
            .collect();
        if keys.is_empty() {
            return Err(format!("physics reset group '{group}' has no bodies"));
        }
        runtime.refresh_queries();
        let mut exclusions = keys.clone();
        for key in &keys {
            if let Some(house) = runtime.breakables.get(key) {
                exclusions.extend(house.pieces.iter().copied());
            }
        }
        exclusions.sort_unstable();
        runtime.validate_reset_destinations_with_exclusions(&keys, &exclusions)?;
        let released_held = runtime
            .held
            .as_ref()
            .map(|held| held.key)
            .filter(|key| keys.binary_search(key).is_ok());
        for &key in &keys {
            let _released = runtime.shared_releases.remove(&key);
            runtime.restore_authored_body(key);
        }
        if released_held.is_some() {
            runtime.restore_carry_contacts();
            runtime.held = None;
        }
        for &key in &keys {
            runtime.clear_item_contacts(key);
        }
        runtime.refresh_queries();
        let mut fragments = Vec::new();
        for key in &keys {
            if let Some(house) = runtime.breakables.get_mut(key) {
                house.pending = false;
                fragments.append(&mut house.pieces);
            }
        }
        for part in fragments {
            if self.remove(part)
                && let Some(active) = self.runtime.as_mut()
            {
                active.retired_break_parts.push(part);
            }
        }
        if let Some(active) = self.runtime.as_mut() {
            active.populate_counts(&mut self.stats);
        }
        let report = ResetReport {
            reset_count: keys.len(),
            released_held,
        };
        Ok((report, keys))
    }

    /// Restore the complete admitted item layout in one run reset. Current
    /// runtime placements and holds cannot veto a return to the authored poses.
    pub(crate) fn restore_authored_layout(&mut self) -> Result<Vec<u64>, String> {
        let Some(runtime) = self.runtime.as_mut() else {
            return Ok(Vec::new());
        };
        let mut authored = Vec::new();
        let mut removed = Vec::new();
        for (&key, entry) in &runtime.entries {
            if entry.authored || entry.is_mount() {
                if runtime.world.bodies.get(entry.body).is_none()
                    || runtime.world.colliders.get(entry.collider).is_none()
                {
                    return Err("A body from the authored physics layout is missing".into());
                }
                authored.push((key, entry.is_mount()));
            } else {
                removed.push(key);
            }
        }
        removed.append(&mut runtime.retired_break_parts);
        runtime.restore_carry_contacts();
        runtime.held = None;
        runtime.shared_releases.clear();
        for (key, mounted) in authored {
            if mounted {
                runtime.restore_mount(key);
            } else {
                runtime.restore_authored_body(key);
                if let Some(entry) = runtime.entries.get_mut(&key) {
                    entry.release = crate::engine::physics::ImpactRelease::Natural;
                    entry.originating_release = crate::engine::physics::ImpactRelease::Natural;
                    entry.release_serial = 0;
                    entry.release_source = key;
                    entry.release_incident = 0;
                }
                runtime.clear_item_contacts(key);
            }
            if let Some(record) = runtime.breakables.get_mut(&key) {
                record.pieces.clear();
                record.restore_contact(crate::engine::physics::ImpactRelease::Natural, 0, false);
            }
        }
        runtime.previous_player = None;
        runtime.last_player = None;
        runtime.control_player = None;
        runtime.control_remainder = 0.0;
        runtime.player_velocity = Vec3::ZERO;
        runtime.carry_follow_velocity = Vec3::ZERO;
        runtime.recovery = RecoveryState::default();
        self.pending_player = None;
        self.accumulator = 0.0;
        self.simulation = SimulationState::default();
        self.stats = PhysicsStats::default();
        for &key in &removed {
            let _removed = self.remove(key);
        }
        if let Some(active) = self.runtime.as_mut() {
            active.refresh_queries();
            active.populate_counts(&mut self.stats);
        }
        Ok(removed)
    }

    /// Finds solid support within 7.5 cm of a posed item before transfer.
    pub(crate) fn transferred_support_pose(
        &self,
        definition: &PhysicsDef,
        bounds: (Vec3, Vec3),
        scale: f32,
        input: ItemPose,
    ) -> Option<ItemPose> {
        const REACH: f32 = 0.075;
        let item_pose = validated_item_pose(input, 1.0e-10)?;
        let runtime = self.runtime.as_ref()?;
        let (shape, center, _) = model_shape(definition, bounds, scale).ok()?;
        let raised = add(item_pose.position, scaled(Vec3::Y, REACH));
        let start = pose(
            add(raised, item_pose.rotation.mul_vec3(center)),
            item_pose.rotation,
        );
        let mut filter = query_filter();
        filter.flags |= QueryFilterFlags::ONLY_FIXED;
        let (_, hit) = runtime.world.cast_shape(
            &start,
            -Vector::Y,
            shape.as_ref(),
            ShapeCastOptions {
                max_time_of_impact: 2.0 * REACH,
                target_distance: 0.001,
                ..ShapeCastOptions::default()
            },
            filter,
        )?;
        (hit.normal1.y >= 0.65 && hit.time_of_impact > 0.0).then_some(ItemPose {
            position: subtract(raised, scaled(Vec3::Y, hit.time_of_impact)),
            rotation: item_pose.rotation,
        })
    }

    /// Reintroduces an NPC-owned original body at its visible pose, preserving
    /// the original authored reset destination and key. No prop is cloned.
    /// # Errors
    /// Returns admission/pose errors; a failed live placement removes the new body.
    pub fn restore_transferred(
        &mut self,
        key: u64,
        definition: &PhysicsDef,
        bounds: (Vec3, Vec3),
        authored: ItemPose,
        live: ItemPose,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_authored_oriented(
            key,
            definition,
            bounds,
            authored.position,
            authored.rotation,
            scale,
        )?;
        let restored = if definition.npc_only_movement {
            self.restore_npc_placed_pose(key, live)
        } else {
            self.set_dynamic_pose(key, live)
        };
        if !restored {
            let _removed = self.remove(key);
            return Err("Cannot restore transferred item at its live pose".into());
        }
        Ok(())
    }

    /// Restores a released NPC-only prop in a returning level.
    pub(crate) fn restore_npc_placed_pose(&mut self, key: u64, input: ItemPose) -> bool {
        let Some(target) = validated_item_pose(input, 1.0e-10) else {
            return false;
        };
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        if !runtime
            .entries
            .get(&key)
            .is_some_and(BodyEntry::npc_only_movement)
        {
            return false;
        }
        runtime.restore_resting_pose(key, target);
        runtime.refresh_queries();
        true
    }

    pub(crate) fn npc_placed_pose(&self, key: u64) -> Option<ItemPose> {
        self.runtime.as_ref()?.entries.get(&key)?.npc_placed_pose()
    }
}

impl Runtime {
    fn validate_reset_destinations_with_exclusions(
        &self,
        keys: &[u64],
        exclusions: &[u64],
    ) -> Result<(), String> {
        let outside_group = |handle, collider: &rapier3d::prelude::Collider| {
            collider.is_enabled()
                && self
                    .key_for_collider(handle)
                    .is_none_or(|key| exclusions.binary_search(&key).is_err())
        };
        let filter = query_filter().predicate(&outside_group);
        for key in keys {
            let entry = self
                .entries
                .get(key)
                .ok_or("physics reset body is missing")?;
            if self.world.bodies.get(entry.body).is_none() {
                return Err("physics reset solver body is missing".into());
            }
            let target = pose(
                add(
                    entry.authored_pose.position,
                    entry.authored_pose.rotation.mul_vec3(entry.center),
                ),
                entry.authored_pose.rotation,
            );
            for (_, collider) in self
                .world
                .intersect_shape(target, entry.shape.as_ref(), filter)
            {
                // Authored dormancy deliberately retains imperfect placement
                // against immutable scenery, including its original floor.
                // Live actors and unrelated runtime items must still be clear.
                if entry.authored && collider.parent().is_none() {
                    continue;
                }
                let tolerable_contact = shape_contact(
                    &target,
                    entry.shape.as_ref(),
                    collider.position(),
                    collider.shape(),
                    0.0,
                )
                .is_ok_and(|contact| {
                    let tolerance = if collider.parent().is_none() {
                        0.002
                    } else {
                        1.0e-5
                    };
                    contact.is_none_or(|point| point.dist >= -tolerance)
                });
                if !tolerable_contact {
                    return Err(format!(
                        "physics reset destination for body {key} is blocked"
                    ));
                }
            }
        }
        Ok(())
    }

    pub(in crate::engine::physics) fn restore_authored_body(&mut self, key: u64) {
        if let Some(entry) = self.entries.get(&key) {
            self.restore_resting_pose(key, entry.authored_pose);
        }
    }

    pub(super) fn restore_resting_pose(&mut self, key: u64, rest: ItemPose) {
        let Some(entry) = self.entries.get_mut(&key) else {
            return;
        };
        let target = pose(
            add(rest.position, rest.rotation.mul_vec3(entry.center)),
            rest.rotation,
        );
        entry.dormant = entry.npc_only_movement() || (entry.authored && entry.motion.is_movable());
        entry.recovery.reset(rest);
        entry.replica_render = None;
        entry.replica_target = None;
        if let Some(water) = entry.water.as_mut() {
            water.submerged_fraction = 0.0;
        }
        if let Some(collider) = self.world.colliders.get_mut(entry.collider) {
            collider.set_enabled(true);
        }
        if let Some(body) = self.world.bodies.get_mut(entry.body) {
            body.set_enabled(true);
            let motion = if entry.dormant {
                rapier3d::prelude::RigidBodyType::Fixed
            } else {
                match entry.motion {
                    BodyMotion::Fixed => rapier3d::prelude::RigidBodyType::Fixed,
                    BodyMotion::Dynamic => rapier3d::prelude::RigidBodyType::Dynamic,
                    BodyMotion::Kinematic => {
                        rapier3d::prelude::RigidBodyType::KinematicPositionBased
                    }
                }
            };
            body.set_body_type(motion, true);
            body.set_position(target, true);
            body.set_next_kinematic_position(target);
            body.set_linvel(Vector::ZERO, true);
            body.set_angvel(Vector::ZERO, true);
            body.reset_forces(true);
            body.reset_torques(true);
            // Position-based kinematics ignore velocity setters. Sleeping
            // clears their stored velocity as well, before any wake below.
            body.sleep();
        }
        if !entry.dormant {
            self.world.wake_up(entry.body, true);
        }
        entry.previous = rest;
        entry.current = rest;
        entry.dormant_pose = rest;
        entry.solver_pose = None;
        entry.reset_trigger_path(self.capture_trigger_paths);
        entry.impact_motion = ImpactMotion::default();
        entry.impact_cooldown = 0.0;
    }
}
