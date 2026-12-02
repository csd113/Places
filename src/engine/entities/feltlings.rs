//! Feltling adapter. Generic actions, generation-safe audio and checkpoints keep
//! their existing owners; the creature never enters the predator sensing path.
use super::{EntityHandle, EntityWorld, StateValue, WorldCommand};
use crate::engine::collision::DoorCollider;
use crate::engine::feltling::{Feltling, Record};

impl EntityWorld {
    pub(super) fn release_orphaned_prey(
        &mut self,
        ctx: &super::WorldContext<'_>,
        leaves: &mut Vec<DoorCollider>,
    ) {
        let guests = &self.guests;
        let orphan_pose = |prey: &Feltling| {
            prey.release_pose.filter(|_| {
                prey.reserved_by.as_deref().is_some_and(|owner| {
                    !guests.iter().any(|guest| {
                        guest.state.id == owner
                            && guest.capture_target() == Some(prey.state.id.as_str())
                    })
                })
            })
        };
        let Some(first) = self
            .feltlings
            .iter()
            .position(|prey| orphan_pose(prey).is_some())
        else {
            return;
        };
        // Release checks all use the original poses, even when an earlier
        // orphan releases successfully. Normal motion takes a fresh snapshot.
        let bodies: Vec<_> = self.feltling_controller_bodies().collect();
        let base = leaves.len();
        for (index, prey) in self.feltlings.iter_mut().enumerate().skip(first) {
            if let Some((position, yaw)) = orphan_pose(prey) {
                extend_other_feltlings(leaves, &bodies, index);
                let _released =
                    prey.release_at(position, yaw, ctx, leaves, &self.item_obstacles.all);
                leaves.truncate(base);
            }
        }
    }

    pub(super) fn feltling_controller_bodies(&self) -> impl Iterator<Item = Option<DoorCollider>> {
        self.feltlings.iter().map(|actor| {
            if self.physics_actors.contains_key(&actor.state.id) {
                None
            } else {
                actor.collider()
            }
        })
    }

    pub(super) fn tick_feltlings(
        &mut self,
        ctx: &super::WorldContext<'_>,
        leaves: &mut Vec<DoorCollider>,
        bodies: &mut [Option<DoorCollider>],
    ) {
        let base = leaves.len();
        let locomotion = &self.item_obstacles.locomotion;
        let mut solids = Vec::with_capacity(locomotion.len().saturating_add(1));
        solids.extend_from_slice(locomotion);
        solids.push(player_bounds(ctx));
        let mut output = Vec::with_capacity(self.feltlings.len());
        for (index, feltling) in self.feltlings.iter_mut().enumerate() {
            if self.physics_actors.contains_key(&feltling.state.id) {
                continue;
            }
            extend_other_feltlings(leaves, bodies, index);
            feltling.tick(ctx, &self.doors, leaves, &solids);
            // The next Feltling sees this actor's accepted motion.
            if let Some(body) = bodies.get_mut(index) {
                *body = feltling.collider();
            }
            leaves.truncate(base);
            output.push((
                feltling.state.id.clone(),
                feltling.state.position,
                feltling.state.yaw,
                feltling.take_status(),
                feltling.take_voice(),
                feltling.take_animation_event(),
            ));
        }
        for (id, position, yaw, status_update, voice, animation) in output {
            let Some(handle) = self.handle_of(&id) else {
                continue;
            };
            if let Some(transform) = self.components.transforms.get_mut(handle) {
                transform.position = position;
                transform.yaw_degrees = yaw.to_degrees();
            }
            if let Some(index) = self.interactables.index_of(&id) {
                let _updated = self
                    .interactables
                    .set_live_pose(index, position, yaw.to_degrees());
            }
            if let Some(status) = status_update {
                let _changed = self.emit_state(
                    &id,
                    "feltling_status",
                    StateValue::Text(status.into()),
                    None,
                    0,
                );
            }
            if let Some(clip) = animation {
                let _queued =
                    self.emit_depth(super::EventKind::AnimationComplete, handle, &clip, None, 0);
            }
            if let Some(cue) = voice
                && let Some(entity) = self.stable_key(handle)
            {
                self.commands.push(WorldCommand::PlaySound {
                    entity,
                    sound: cue.into(),
                    gain: 1.0,
                    looped: false,
                    time_domain: crate::engine::audio::TimeDomain::World,
                });
            }
        }
        self.publish_guest_colliders(Some(bodies));
        self.sync_feltling_interactables();
    }

    pub(super) fn sync_feltling_interactables(&mut self) {
        for feltling in &self.feltlings {
            let requested = self
                .names
                .get(&feltling.state.id)
                .and_then(|handle| self.components.interactables.get(handle))
                .is_some_and(|entry| entry.enabled);
            self.interactables.set_controller_enabled(
                &feltling.state.id,
                requested && feltling.enabled() && feltling.attachment.is_none(),
            );
        }
    }

    pub(super) fn set_feltling_enabled(&mut self, id: &str, enabled: bool) -> bool {
        let key = self
            .handle_of(id)
            .and_then(|handle| self.stable_key(handle));
        let Some(feltling) = self.feltlings.iter_mut().find(|actor| actor.state.id == id) else {
            return false;
        };
        let changed = feltling.set_enabled(enabled);
        if changed {
            self.ragdoll_creature_toggled(id, enabled);
        }
        if !enabled && let Some(entity) = key {
            self.commands.push(WorldCommand::StopSound { entity });
        }
        self.refresh_guest_colliders();
        self.rebuild_entity_frames();
        changed
    }

    pub(super) fn retire_feltling(&mut self, handle: EntityHandle) -> bool {
        let Some(id) = self.id_of(handle).map(str::to_string) else {
            return false;
        };
        let Some(index) = self.feltlings.iter().position(|actor| actor.state.id == id) else {
            return false;
        };
        if self.retired_feltling_frames.len() >= 16 {
            return false;
        }
        if let Some(entity) = self.stable_key(handle) {
            self.commands.push(WorldCommand::StopSound { entity });
        }
        let mut frame = self.feltlings.remove(index).frame();
        frame.opacity = 0.0;
        self.retired_feltling_frames.push(frame);
        self.refresh_guest_colliders();
        true
    }

    pub(super) fn restore_checkpoint_feltlings(
        &mut self,
        records: &[Record],
    ) -> Result<(), String> {
        if records.len() != self.feltlings.len() {
            return Err("Checkpoint Feltling membership mismatch".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for record in records {
            if !seen.insert(&record.id) {
                return Err("Duplicate checkpoint Feltling".into());
            }
            let transform = self
                .names
                .get(&record.id)
                .and_then(|handle| self.components.transforms.get(handle))
                .ok_or("Missing Feltling checkpoint transform")?;
            if transform.position.distance(record.position) > 0.0001
                || crate::engine::entity::angle_difference(
                    transform.yaw_degrees.to_radians(),
                    record.yaw,
                )
                .abs()
                    > 0.0001
            {
                return Err("Feltling checkpoint transform disagrees with entity ownership".into());
            }
            self.feltlings
                .iter_mut()
                .find(|actor| actor.state.id == record.id)
                .ok_or("Unknown checkpoint Feltling")?
                .restore(record)?;
        }
        self.refresh_guest_colliders();
        Ok(())
    }

    pub(super) fn validate_restored_feltlings(
        &self,
        ctx: &super::WorldContext<'_>,
    ) -> Result<(), String> {
        for actor in &self.feltlings {
            if !actor.enabled() {
                continue;
            }
            let mut leaves = self
                .door_colliders
                .get(..self.guest_collider_start)
                .unwrap_or(&[])
                .to_vec();
            leaves.extend(
                self.guests
                    .iter()
                    .flat_map(crate::engine::tall_guest::Guest::body_colliders),
            );
            leaves.extend(
                self.feltlings
                    .iter()
                    .filter(|other| other.state.id != actor.state.id)
                    .filter_map(Feltling::collider),
            );
            let mut solids = self.item_obstacles.locomotion.clone();
            solids.push(player_bounds(ctx));
            if !actor.clear(ctx, &leaves, &solids) {
                return Err(format!(
                    "{}: restored Feltling body is obstructed or unsupported",
                    actor.state.id
                ));
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn feltling_diagnostics(&self) -> serde_json::Value {
        serde_json::Value::Array(self.feltlings.iter().map(Feltling::diagnostics).collect())
    }
}

fn extend_other_feltlings(
    leaves: &mut Vec<DoorCollider>,
    bodies: &[Option<DoorCollider>],
    index: usize,
) {
    leaves.extend(
        bodies
            .iter()
            .enumerate()
            .filter_map(|(other, body)| (other != index).then_some(*body).flatten()),
    );
}

fn player_bounds(ctx: &super::WorldContext<'_>) -> crate::engine::collision::WallAabb {
    crate::engine::collision::WallAabb::with_y(
        ctx.feet.x - ctx.body_half,
        ctx.feet.y,
        ctx.feet.z - ctx.body_half,
        ctx.body_half * 2.0,
        ctx.body_height,
        ctx.body_half * 2.0,
    )
}
