//! Fixed substeps, prescribed player and door motion, contacts and queued impacts.

use super::{
    BodyEntry, FIXED_STEP, ItemPose, ItemWorld, LOOSE_ITEM_GROUP, MAX_FRAME_SECONDS, MAX_IMPACTS,
    MAX_SUBSTEPS, NPC_BODY_GROUP, PhysicsStats, PlayerContext, Runtime, prop_fracture,
};
use crate::engine::collision::DoorCollider;
use crate::engine::level::WaterVolumes;
use crate::engine::physics::collision::{
    door_pose, point, pose, quaternion, scaled, subtract, vector,
};
use crate::engine::physics::config::BodyMotion;
use crate::engine::physics::contacts::ContactHistory;
use crate::engine::physics::impacts::{
    ImpactAudio, ImpactBudget, ImpactEvent, ImpactMotion, QueuedImpact, SurfaceMaterial,
};
use crate::engine::physics::recovery::RecoverySpace;
use crate::engine::physics::surfaces::SurfaceMaterials;
use crate::engine::physics::trigger_path::{ItemPhysicalBody, TriggerBounds, TriggerPath};
use glam::{Quat, Vec3};
use rapier3d::parry::utils::PoseOpt;
use rapier3d::prelude::{
    ColliderBuilder, ColliderHandle, ContactPair, Group, InteractionGroups, InteractionTestMode,
    RigidBodyBuilder, SharedShape,
};
use std::collections::BTreeMap;
#[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
use std::sync::Arc;
use std::time::Instant;

impl PlayerContext {
    pub(super) fn sample(self, next: Self, alpha: f32, delta: f32) -> Self {
        let yaw_delta = next.yaw - self.yaw;
        // Resets, teleports and form changes are prescribed discontinuities,
        // not a swept player journey through the intervening world.
        if delta > MAX_FRAME_SECONDS
            || self.feet.distance_squared(next.feet) > 4.0
            || self.eye.distance_squared(next.eye) > 4.0
            || !yaw_delta.is_finite()
            || self.active != next.active
            || (self.height - next.height).abs() > 1.0e-4
            || (self.half - next.half).abs() > 1.0e-4
        {
            return next;
        }
        let yaw = yaw_delta
            .sin()
            .atan2(yaw_delta.cos())
            .mul_add(alpha, self.yaw);
        let view = self
            .view
            .try_normalize()
            .zip(next.view.try_normalize())
            .map_or(next.view, |(start, end)| start.slerp(end, alpha));
        let sampled = Self {
            eye: self.eye.lerp(next.eye, alpha),
            feet: self.feet.lerp(next.feet, alpha),
            view,
            yaw,
            ..next
        };
        if sampled.valid() { sampled } else { next }
    }

    pub(in crate::engine::physics) fn valid(self) -> bool {
        self.eye.is_finite()
            && self.feet.is_finite()
            && self.view.is_finite()
            && self.yaw.is_finite()
            && self.height.is_finite()
            && self.height >= 0.06
            && self.height <= 4.0
            && self.half.is_finite()
            && (0.03..=3.0).contains(&self.half)
    }
}

impl ItemWorld {
    /// Mirrors unscaled controller time and advances bounded scaled world time.
    /// Invalid or negative frame intervals perform no work. Carrying continues
    /// through an explicit pause or zero scale, using swept geometry alone.
    pub fn step(&mut self, delta: f32, player: PlayerContext, doors: &[DoorCollider]) {
        self.step_with_player_velocity(delta, player, doors, Vec3::ZERO);
    }

    fn step_budget(&mut self, delta: f32) -> f32 {
        self.belt_frame_seconds
            .take()
            .filter(|_| !self.simulation.paused)
            .unwrap_or_else(|| self.scaled_delta(delta))
    }

    /// Supplies resolved controller velocity for direct hand following.
    /// Drop velocity still comes from measured player displacement.
    pub(crate) fn step_with_player_velocity(
        &mut self,
        delta: f32,
        player: PlayerContext,
        doors: &[DoorCollider],
        player_velocity: Vec3,
    ) {
        self.stats = PhysicsStats::default();
        let world_delta = self.step_budget(delta);
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        let command_origin = runtime.restore_command_carry_pose();
        runtime.begin_frame(&mut self.stats);
        if !delta.is_finite() || delta <= 0.0 || !player.valid() {
            return;
        }
        let started = Instant::now();
        let interval = world_delta.min(MAX_FRAME_SECONDS);
        let control_interval = delta.min(MAX_FRAME_SECONDS);
        self.stats.clamped_seconds = world_delta - interval;
        runtime.player_velocity = runtime
            .previous_player
            .map_or(Vec3::ZERO, |previous| {
                scaled(subtract(player.feet, previous), 1.0 / delta)
            })
            .clamp_length_max(2.0);
        runtime.previous_player = Some(player.feet);
        let previous_control = runtime.control_player.unwrap_or(player);
        runtime.control_player = Some(player);
        runtime.last_player = Some(player);
        runtime.update_player(player);
        runtime.update_doors(doors, interval <= 0.0);
        runtime.refresh_dirty_queries();
        runtime.resume_shared_releases();
        if interval > 0.0 {
            runtime.activate_player_contacts();
            runtime.activate_tread_contacts();
        }
        if runtime.ragdolls.is_empty()
            && !runtime.entries.values().any(|entry| {
                entry.motion.is_movable() && !entry.dormant && !entry.recovery.suspended
            })
        {
            self.stats.step_millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
            return;
        }
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        runtime.configure_solver_pool(interval);
        let previous_accumulator = self.accumulator;
        self.accumulator += interval;
        let mut remaining = self.accumulator;
        let mut planned_steps = 0_u16;
        while remaining + 1.0e-7 >= FIXED_STEP && usize::from(planned_steps) < MAX_SUBSTEPS {
            remaining = (remaining - FIXED_STEP).max(0.0);
            planned_steps = planned_steps.saturating_add(1);
        }
        runtime.carry_follow_velocity = player_velocity;
        if interval <= 0.0 {
            runtime.control_remainder = 0.0;
            runtime.accept_held_preview();
            runtime.advance_held(player, control_interval, true);
        } else if planned_steps > 0 {
            // Sample this control segment where each fixed tick ends. Ordinary
            // fractional frames never overwrite kinematic motion history.
            // A swept command preview establishes that this carry motion
            // used bounded controller time even when wall time exceeded it.
            // Keep the existing discontinuity guard for other callers.
            let continuous = command_origin.is_some_and(|origin| {
                origin.feet == previous_control.feet && origin.eye == previous_control.eye
            });
            let sample_delta = if continuous { control_interval } else { delta };
            let mut tick_time = FIXED_STEP - previous_accumulator;
            let mut previous_alpha = 0.0;
            for _ in 0..planned_steps {
                let alpha = (tick_time / interval).clamp(0.0, 1.0);
                let sample = previous_control.sample(player, alpha, sample_delta);
                let carry_delta =
                    (alpha - previous_alpha).mul_add(control_interval, runtime.control_remainder);
                runtime.control_remainder = 0.0;
                runtime.update_player(sample);
                runtime.refresh_dirty_queries();
                runtime.activate_player_contacts();
                runtime.advance_held(sample, carry_delta.max(f32::EPSILON), false);
                runtime.advance_world(
                    &self.recovery_space,
                    &self.water,
                    &self.surface_materials,
                    &mut self.stats,
                    alpha,
                    self.contact_history,
                );
                self.simulation.fixed_steps = self.simulation.fixed_steps.saturating_add(1);
                previous_alpha = alpha;
                tick_time += FIXED_STEP;
            }
            runtime.control_remainder = (1.0 - previous_alpha) * control_interval;
            self.accumulator = remaining;
            // Rapier publishes solved body bounds. Only an out-of-step player
            // change needs publishing before previews and release checks.
            runtime.update_player(player);
            runtime.refresh_dirty_queries();
            if runtime.control_remainder > f32::EPSILON {
                runtime.preview_held(player, runtime.control_remainder);
            }
        } else {
            runtime.control_remainder += control_interval;
            runtime.preview_held(player, control_interval);
        }
        self.stats.auto_dropped_held = self.auto_drop_obstructed(player);
        if let Some(updated) = self.runtime.as_ref() {
            updated.populate_counts(&mut self.stats);
        }
        self.stats.step_millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
    }

    /// Immediately advances exactly one fixed world interval, then stays paused.
    /// Explicit steps ignore time scale and discard old fractional solver time.
    /// Player/carry control receives no synthetic movement from a world step.
    ///
    /// # Errors
    /// Rejects an invalid controller context without changing simulation state.
    pub fn step_once(
        &mut self,
        player: PlayerContext,
        doors: &[DoorCollider],
    ) -> Result<(), String> {
        if !player.valid() {
            return Err("single step requires a finite, valid player context".into());
        }
        self.pause();
        self.sync_context(player, doors);
        self.stats = PhysicsStats::default();
        if let Some(runtime) = self.runtime.as_mut() {
            let started = Instant::now();
            runtime.control_player = Some(player);
            runtime.begin_frame(&mut self.stats);
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            runtime.configure_solver_pool(FIXED_STEP);
            runtime.advance_world(
                &self.recovery_space,
                &self.water,
                &self.surface_materials,
                &mut self.stats,
                1.0,
                self.contact_history,
            );
            runtime.populate_counts(&mut self.stats);
            self.stats.step_millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
        }
        self.simulation.fixed_steps = self.simulation.fixed_steps.saturating_add(1);
        self.publish_current_poses();
        Ok(())
    }

    /// Publishes live door/player poses for an interaction query without
    /// advancing solver time or deriving velocity from the synchronization.
    pub fn sync_context(&mut self, player: PlayerContext, doors: &[DoorCollider]) {
        if !player.valid() {
            return;
        }
        let Some(runtime) = self.runtime.as_mut() else {
            self.pending_player = Some(player);
            self.pending_doors.clear();
            self.pending_doors.extend_from_slice(doors);
            return;
        };
        runtime.last_player = Some(player);
        if runtime.control_player.is_none() {
            runtime.control_player = Some(player);
        }
        runtime.update_player(player);
        runtime.update_doors(doors, true);
        runtime.refresh_dirty_queries();
    }

    /// Mirrors gameplay enable/disable actions onto the resolved water used by
    /// rigid items. Unchanged flags allocate nothing and do not disturb sleep;
    /// authored dormant bodies remain dormant when a volume changes.
    pub fn sync_water(&mut self, water: &WaterVolumes) {
        let changed = self
            .water
            .volumes()
            .iter()
            .zip(water.volumes())
            .any(|(current, incoming)| current.enabled != incoming.enabled);
        if !changed {
            return;
        }
        for (index, incoming) in water.volumes().iter().enumerate() {
            let _changed = self.water.set_enabled(index, incoming.enabled);
        }
        if let Some(runtime) = self.runtime.as_mut() {
            runtime.wake_changed_water();
        }
    }

    /// Latch the shared frame power and budget. On solver steps, exact tread
    /// contacts govern wake-up and traction, including on power changes.
    pub(crate) fn sync_escalators(
        &mut self,
        escalators: &[crate::engine::escalator::Escalator],
        frame_seconds: f32,
    ) {
        self.belt_frame_seconds = (!escalators.is_empty()).then_some(frame_seconds);
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        let ticking = frame_seconds > 0.0 && !self.simulation.paused;
        runtime.floor_contacts.sync_escalators(escalators, ticking);
    }
}

impl Runtime {
    fn begin_frame(&mut self, stats: &mut PhysicsStats) {
        self.frame_contacts.clear();
        self.reset_trigger_paths();
        stats.body_count = self.owned_body_count();
        stats.static_colliders = self.static_count;
        self.populate_counts(stats);
    }

    pub(super) fn observed_items(
        &mut self,
    ) -> impl Iterator<Item = (&TriggerPath, ItemPhysicalBody, TriggerBounds)> {
        let held = self.held.as_ref().map(|item| item.key);
        let bodies = &self.world.bodies;
        self.entries.iter_mut().filter_map(move |(&key, entry)| {
            if !entry.motion.is_movable() || entry.recovery.suspended {
                return None;
            }
            let bounds = entry.trigger_path.current_bounds(
                entry.current,
                entry.center,
                &entry.shape,
                entry.radius,
            );
            let mut physical = bounds.physical(key, entry.current);
            physical.release = Some(crate::engine::physics::ReleaseIdentity {
                key,
                generation: entry.release_serial,
                kind: entry.originating_release,
            });
            physical.held = held == Some(key);
            physical.sleeping = entry.npc_placed_pose().is_some()
                || (entry.motion == BodyMotion::Dynamic
                    && !entry.dormant
                    && bodies
                        .get(entry.body)
                        .is_some_and(rapier3d::prelude::RigidBody::is_sleeping));
            Some((&entry.trigger_path, physical, bounds))
        })
    }

    pub(super) fn reset_trigger_paths(&mut self) {
        for entry in self.entries.values_mut() {
            entry.reset_trigger_path(self.capture_trigger_paths);
        }
    }

    fn advance_world(
        &mut self,
        recovery_space: &RecoverySpace,
        water: &WaterVolumes,
        surface_materials: &SurfaceMaterials,
        stats: &mut PhysicsStats,
        frame_fraction: f32,
        contact_history: ContactHistory,
    ) {
        stats.recovered_bodies = stats
            .recovered_bodies
            .saturating_add(self.recover_escaped(recovery_space, 0.0));
        for entry in self.entries.values_mut() {
            entry.previous = entry.current;
        }
        self.update_ragdolls(true);
        self.apply_water(water);
        self.activate_impacts();
        self.contact_solver.configure(
            &mut self.world,
            &self.entries,
            self.held.as_ref().map(|held| held.key),
        );
        self.prepare_impact_step();
        let held = self.held.as_ref().map(|held| held.key);
        for (&key, record) in &mut self.breakables {
            if record.is_bottle()
                && record.pieces.is_empty()
                && let Some(entry) = self.entries.get(&key)
            {
                if held == Some(key) || entry.dormant || entry.recovery.suspended {
                    record.reset_fall();
                } else {
                    record.sample_fall(entry.impact_motion.center.y);
                }
            }
        }
        let bottle_listener = prop_fracture::bottle_contacts::Step::new(
            &self.entries,
            &self.breakables,
            held,
            (self.player_collider, self.player_velocity),
        );
        self.world
            .step_with_events(&self.floor_contacts, &bottle_listener);
        let mut bottle_contacts = bottle_listener.finish();
        self.update_poses();
        self.update_ragdolls(false);
        stats.recovered_bodies = stats
            .recovered_bodies
            .saturating_add(self.recover_escaped(recovery_space, FIXED_STEP));
        prop_fracture::bottle_contacts::commit_witnesses(
            &mut bottle_contacts,
            &mut self.breakables,
            &self.entries,
        );
        self.collect_impacts(surface_materials, &bottle_contacts, contact_history);
        self.collect_missed_bottle_impacts(surface_materials, &mut bottle_contacts);
        if self.capture_trigger_paths {
            for entry in self.entries.values_mut() {
                entry.trigger_path.record(
                    entry.current,
                    entry.center,
                    &entry.shape,
                    frame_fraction,
                );
            }
        } else {
            // Non-trigger observers still use the conservative envelope of
            // a turn, even when it returns to its starting orientation.
            for entry in self.entries.values_mut() {
                entry.trigger_path.record_rotation(entry.current.rotation);
            }
        }
        stats.substeps = stats.substeps.saturating_add(1);
    }

    #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
    fn configure_solver_pool(&mut self, delta: f32) {
        if self.worker_pool.is_some() {
            return;
        }
        let active = self
            .entries
            .values()
            .filter(|entry| !entry.dormant && !entry.recovery.suspended)
            .filter_map(|entry| self.world.bodies.get(entry.body))
            .filter(|body| body.is_enabled() && body.is_dynamic() && !body.is_sleeping())
            .count();
        let parallel = self.solver_pool_policy.update(active, delta);
        let selected = if parallel {
            crate::engine::runtime_work::pool().filter(|pool| pool.current_num_threads() > 1)
        } else {
            None
        }
        .unwrap_or_else(|| Arc::clone(&self.serial_solver_pool));
        if self
            .world
            .thread_pool()
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, &selected))
        {
            self.world.set_thread_pool(Some(selected));
        }
    }

    fn prepare_impact_step(&mut self) {
        self.impact_budget.advance();
        for entry in self.entries.values_mut() {
            entry.impact_cooldown = (entry.impact_cooldown - FIXED_STEP).max(0.0);
            entry.impact_motion =
                self.world
                    .bodies
                    .get(entry.body)
                    .map_or_else(ImpactMotion::default, |body| ImpactMotion {
                        linear: point(body.linvel()),
                        angular: point(body.angvel()),
                        center: point(body.center_of_mass()),
                    });
        }
    }

    pub(super) fn incoming_velocity(&self, collider: ColliderHandle, position: Vec3) -> Vec3 {
        incoming_velocity(
            &self.entries,
            (&self.world.colliders, &self.world.bodies),
            (self.player_collider, self.player_velocity),
            collider,
            position,
        )
    }

    pub(super) fn update_player(&mut self, player: PlayerContext) {
        let resize = (player.height - self.player_height).abs() > 1.0e-4
            || (player.half - self.player_half).abs() > 1.0e-4;
        let enablement_changed = self
            .world
            .colliders
            .get(self.player_collider)
            .is_some_and(|collider| collider.is_enabled() != player.active);
        if (resize || enablement_changed)
            && let Some(collider) = self.world.colliders.get_mut(self.player_collider)
        {
            collider.set_enabled(player.active);
            if resize {
                collider.set_shape(SharedShape::cuboid(
                    player.half,
                    player.height * 0.5,
                    player.half,
                ));
                self.player_height = player.height;
                self.player_half = player.half;
            }
        }

        let center = Vec3::new(
            player.feet.x,
            player.height.mul_add(0.5, player.feet.y),
            player.feet.z,
        );
        let target = pose(center, Quat::IDENTITY);
        let mut moved = false;
        if let Some(body) = self.world.bodies.get(self.player) {
            moved = *body.position() != target;
            if (moved || *body.next_position() != target)
                && let Some(changed) = self.world.bodies.get_mut(self.player)
            {
                // This sets both current and next pose. Player motion is
                // prescribed externally, not a Rapier kinematic sweep.
                changed.set_position(target, false);
            }
        }

        if resize || enablement_changed || moved {
            self.dirty_query_colliders.push(self.player_collider);
        }
    }

    pub(super) fn update_doors(&mut self, doors: &[DoorCollider], immediate: bool) {
        if self.doors.len() != doors.len()
            || self
                .doors
                .iter()
                .zip(doors)
                .any(|((_, npc), door)| *npc != door.npc_body)
        {
            for (handle, _) in self.doors.drain(..) {
                let _removed = self.world.remove_body(handle);
            }
            for door in doors {
                // Filter before narrow-phase contact so the proxy cannot wake
                // loose props. Explicit held-item sweeps still query this geometry.
                let groups = if door.npc_body {
                    InteractionGroups::new(
                        NPC_BODY_GROUP,
                        Group::ALL & !LOOSE_ITEM_GROUP,
                        InteractionTestMode::And,
                    )
                } else {
                    InteractionGroups::all()
                };
                let (handle, collider) = self.world.insert(
                    RigidBodyBuilder::kinematic_position_based().pose(door_pose(door)),
                    ColliderBuilder::cuboid(
                        door.width * 0.5,
                        door.height * 0.5,
                        door.thickness * 0.5,
                    )
                    .collision_groups(groups)
                    .friction(0.7),
                );
                self.doors.push((handle, door.npc_body));
                self.dirty_query_colliders.push(collider);
            }
            return;
        }
        for (&(handle, _), door) in self.doors.iter().zip(doors) {
            let Some(body) = self.world.bodies.get(handle) else {
                continue;
            };
            let target = door_pose(door);
            let moved = *body.position() != target;
            if !moved && *body.next_position() == target {
                continue;
            }
            if immediate
                && moved
                && let Some(&collider) = body.colliders().first()
            {
                self.dirty_query_colliders.push(collider);
            }
            if let Some(changed) = self.world.bodies.get_mut(handle) {
                if immediate {
                    changed.set_position(target, false);
                } else {
                    // Rapier advances this target and publishes its bounds.
                    changed.set_next_kinematic_position(target);
                }
            }
        }
    }

    pub(in crate::engine::physics) fn update_poses(&mut self) {
        for entry in self.entries.values_mut() {
            if entry.dormant {
                entry.previous = entry.dormant_pose;
                entry.current = entry.dormant_pose;
                entry.solver_pose = None;
                continue;
            }
            if let Some(body) = self.world.bodies.get(entry.body) {
                if entry.solver_pose.as_ref() == Some(body.position()) {
                    continue;
                }
                entry.solver_pose = Some(*body.position());
                let rotation = quaternion(*body.rotation());
                entry.current = ItemPose {
                    position: subtract(point(body.translation()), rotation.mul_vec3(entry.center)),
                    rotation,
                };
            }
        }
    }

    fn collect_impacts(
        &mut self,
        surface_materials: &SurfaceMaterials,
        bottle_contacts: &[prop_fracture::bottle_contacts::Witness],
        contact_history: ContactHistory,
    ) {
        self.contact_onsets.begin_step();
        // Split borrows retain zero-allocation traversal of the solver graph.
        for contact in self.world.contact_pairs() {
            if !contact.has_any_active_contact() {
                continue;
            }
            let first = self.key_for_collider(contact.collider1);
            let second = self.key_for_collider(contact.collider2);
            let impulse = contact.total_impulse_magnitude();
            let keys = [first, second];
            if contact_history != ContactHistory::None {
                self.frame_contacts.record(contact_history, impulse, || {
                    (
                        first.or_else(|| self.contact_aliases.get(&contact.collider1).copied()),
                        second.or_else(|| self.contact_aliases.get(&contact.collider2).copied()),
                    )
                });
            }
            if prop_fracture::queue_casing_contact(
                &mut self.pistol_casings,
                &mut self.impacts,
                keys,
                contact,
                &self.world.colliders,
            ) {
                continue;
            }
            if !self
                .contact_onsets
                .observe(contact.collider1, contact.collider2, impulse)
            {
                continue;
            }
            let Some((position, speed, _normal)) =
                impact_contact(&self.world.colliders, contact, |handle, at| {
                    self.incoming_velocity(handle, at)
                })
            else {
                continue;
            };
            prop_fracture::witness_festive_sides(
                &mut self.breakables,
                &self.entries,
                self.held.as_ref().map(|held| held.key),
                keys,
                speed,
                impulse,
            );
            let Some(key) = self.active_impact_key(keys, position) else {
                continue;
            };
            let cooldown = keys
                .into_iter()
                .flatten()
                .filter_map(|item_key| self.entries.get(&item_key))
                .map(|entry| entry.impact_cooldown)
                .fold(0.0_f32, f32::max);
            let Some(strength) = self.impact_budget.take(speed, impulse, cooldown) else {
                continue;
            };
            inherit_release(&mut self.entries, key, keys);
            if self.impacts.len() == MAX_IMPACTS {
                let _oldest = self.impacts.pop_front();
            }
            let event = ImpactEvent {
                key,
                release: self
                    .entries
                    .get(&key)
                    .map_or(crate::engine::physics::ImpactRelease::Natural, |entry| {
                        entry.release
                    }),
                causal_source: self
                    .entries
                    .get(&key)
                    .map_or(key, |entry| entry.release_source),
                incident: self
                    .entries
                    .get(&key)
                    .map_or(0, |entry| entry.release_incident),
                other_key: if first == Some(key) { second } else { first },
                position,
                impulse,
                speed,
                strength,
                surface: surface_materials
                    .at(position)
                    .map_or(SurfaceMaterial::Hard, SurfaceMaterial::from_material_id),
            };
            let queued = self.queued_contact_impact(event, keys, contact, bottle_contacts);
            self.impacts.push_back(queued);
        }
        self.contact_onsets.finish_step();
    }

    fn active_impact_key(&self, keys: [Option<u64>; 2], position: Vec3) -> Option<u64> {
        keys.into_iter()
            .flatten()
            .filter_map(|key| {
                let entry = self.entries.get(&key)?;
                (entry.motion == BodyMotion::Dynamic
                    && !entry.dormant
                    && !entry.recovery.suspended
                    && self.held.as_ref().is_none_or(|held| held.key != key))
                .then_some((key, entry.impact_motion.at(position).length_squared()))
            })
            .max_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(key, _)| key)
    }

    fn queued_contact_impact(
        &self,
        event: ImpactEvent,
        keys: [Option<u64>; 2],
        contact: &ContactPair,
        bottle_contacts: &[prop_fracture::bottle_contacts::Witness],
    ) -> QueuedImpact {
        let key = event.key;
        let audio = if self
            .breakables
            .get(&key)
            .is_some_and(prop_fracture::BreakableBody::is_bottle)
        {
            ImpactAudio::BottleGlass
        } else {
            ImpactAudio::Surface
        };
        let collider_pair = [contact.collider1, contact.collider2];
        let bottle_breaks = keys.map(|side| {
            side.filter(|bottle_key| {
                bottle_contacts.iter().any(|contact_witness| {
                    contact_witness.fracture
                        && contact_witness.key == *bottle_key
                        && contact_witness.pair == collider_pair
                })
            })
        });
        QueuedImpact {
            event,
            audio,
            bottle_breaks,
        }
    }

    /// An early CCD hit can disappear from the final graph. Its two witnesses
    /// describe one impact, with one cooldown and any fracture on either side.
    fn collect_missed_bottle_impacts(
        &mut self,
        surface_materials: &SurfaceMaterials,
        contacts: &mut [prop_fracture::bottle_contacts::Witness],
    ) {
        contacts.sort_unstable_by_key(prop_fracture::bottle_contacts::Witness::pair_key);
        for pair in contacts.chunk_by(|first, second| first.pair_key() == second.pair_key()) {
            self.queue_missed_bottle_impact(surface_materials, pair);
        }
    }

    fn queue_missed_bottle_impact(
        &mut self,
        surface_materials: &SurfaceMaterials,
        witnesses: &[prop_fracture::bottle_contacts::Witness],
    ) {
        let Some(primary) = witnesses
            .iter()
            .filter(|witness| {
                ImpactBudget::meaningful(witness.speed, witness.impulse)
                    && self
                        .entries
                        .get(&witness.key)
                        .is_some_and(|entry| !entry.dormant && !entry.recovery.suspended)
            })
            .max_by(|left, right| {
                left.speed
                    .total_cmp(&right.speed)
                    .then_with(|| right.key.cmp(&left.key))
            })
        else {
            return;
        };
        let keys = primary.pair.map(|handle| self.key_for_collider(handle));
        // The ordinary path runs first. Its occupied endpoints block fallback
        // playback, just as a fallback event occupies both endpoints once.
        let cooldown = keys
            .into_iter()
            .flatten()
            .filter_map(|key| self.entries.get(&key))
            .map(|entry| entry.impact_cooldown)
            .fold(0.0_f32, f32::max);
        let Some(strength) = self
            .impact_budget
            .take(primary.speed, primary.impulse, cooldown)
        else {
            return;
        };
        let other_key = keys.into_iter().flatten().find(|key| *key != primary.key);
        inherit_release(&mut self.entries, primary.key, [Some(primary.key), None]);
        // Apply the pair cooldown without lending the other body a release.
        if let Some(other) = other_key.and_then(|key| self.entries.get_mut(&key)) {
            other.impact_cooldown = ImpactBudget::item_cooldown();
        }
        let Some(entry) = self.entries.get(&primary.key) else {
            return;
        };
        let event = ImpactEvent {
            key: primary.key,
            release: entry.release,
            causal_source: entry.release_source,
            incident: entry.release_incident,
            other_key,
            position: primary.position,
            impulse: primary.impulse,
            speed: primary.speed,
            strength,
            surface: surface_materials
                .at(primary.position)
                .map_or(SurfaceMaterial::Hard, SurfaceMaterial::from_material_id),
        };
        let bottle_breaks = keys.map(|side| {
            side.filter(|key| {
                witnesses
                    .iter()
                    .any(|witness| witness.key == *key && witness.fracture)
            })
        });
        if self.impacts.len() == MAX_IMPACTS {
            let _oldest = self.impacts.pop_front();
        }
        self.impacts.push_back(QueuedImpact {
            event,
            audio: ImpactAudio::BottleGlass,
            bottle_breaks,
        });
    }
}

pub(super) fn collider_key(
    colliders: &rapier3d::prelude::ColliderSet,
    collider: ColliderHandle,
) -> Option<u64> {
    let encoded = colliders.get(collider)?.user_data.checked_sub(1)?;
    u64::try_from(encoded).ok()
}

pub(super) fn incoming_velocity(
    entries: &BTreeMap<u64, BodyEntry>,
    (colliders, bodies): (
        &rapier3d::prelude::ColliderSet,
        &rapier3d::prelude::RigidBodySet,
    ),
    (player_collider, player_velocity): (ColliderHandle, Vec3),
    collider: ColliderHandle,
    position: Vec3,
) -> Vec3 {
    if let Some(entry) = collider_key(colliders, collider).and_then(|key| entries.get(&key)) {
        return entry.impact_motion.at(position);
    }
    if collider == player_collider {
        return player_velocity;
    }
    colliders
        .get(collider)
        .and_then(rapier3d::prelude::Collider::parent)
        .and_then(|body| bodies.get(body))
        .map_or(Vec3::ZERO, |body| {
            point(body.velocity_at_point(vector(position)))
        })
}

pub(super) fn impact_contact(
    colliders: &rapier3d::prelude::ColliderSet,
    contact: &ContactPair,
    incoming: impl Fn(ColliderHandle, Vec3) -> Vec3,
) -> Option<(Vec3, f32, Vec3)> {
    let first = colliders.get(contact.collider1)?;
    let second = colliders.get(contact.collider2)?;
    let sample_velocity = &incoming;
    contact
        .manifolds()
        .iter()
        .flat_map(|manifold| {
            let first_pose = manifold.subshape_pos1().prepend_to(first.position());
            let second_pose = manifold.subshape_pos2().prepend_to(second.position());
            manifold.points.iter().map(move |contact_point| {
                let first_point = first_pose.transform_point(contact_point.local_p1);
                let second_point = second_pose.transform_point(contact_point.local_p2);
                let position = point(first_point.midpoint(second_point));
                let relative = subtract(
                    sample_velocity(contact.collider1, position),
                    sample_velocity(contact.collider2, position),
                );
                let normal = point(manifold.data.normal);
                (
                    contact_point.data.impulse,
                    position,
                    relative.dot(normal).max(0.0),
                    normal,
                )
            })
        })
        .filter(|(impulse, position, speed, _)| {
            impulse.is_finite() && *impulse > 0.0 && position.is_finite() && speed.is_finite()
        })
        .max_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, position, speed, normal)| (position, speed, normal))
}

fn inherit_release(entries: &mut BTreeMap<u64, BodyEntry>, key: u64, keys: [Option<u64>; 2]) {
    if let Some(entry) = entries.get_mut(&key)
        && entry.release == crate::engine::physics::ImpactRelease::Natural
    {
        entry.release_serial = entry.release_serial.saturating_add(1);
        entry.release_source = key;
        entry.release_incident = entry.release_serial;
    }
    let cause = entries
        .get(&key)
        .map(|entry| (entry.release, entry.release_source, entry.release_incident));
    for item_key in keys.into_iter().flatten() {
        if let Some(entry) = entries.get_mut(&item_key) {
            entry.impact_cooldown = ImpactBudget::item_cooldown();
            if let Some((release, source, incident)) = cause.filter(|(release, _, _)| {
                *release != crate::engine::physics::ImpactRelease::Natural
            }) {
                entry.release = release;
                entry.release_source = source;
                entry.release_incident = incident;
            }
        }
    }
}
