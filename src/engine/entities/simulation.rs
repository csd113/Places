//! Advance AI, mechanisms, routes, timers and fades in the world tick order.

use super::components::StateValue;
use super::events::EventKind;
use super::id::EntityHandle;
use super::routes::RouteWorld;
use super::sequences::SequenceStepDef;
use super::{
    DispatchReport, EntityWorld, MAX_EVENTS_PER_TICK, WorldCommand, WorldContext, WorldTick,
    guest_acoustics, guest_sensing, horde, warn_once,
};
use crate::engine::ai::{AiOutcome, AiStimulus, AiTarget, AiTickContext};
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::scene::PoseCue;
use glam::Vec3;

pub(super) fn ai_player_target(ctx: &WorldContext<'_>) -> AiTarget {
    AiTarget {
        handle: crate::engine::ai::PLAYER_TARGET_HANDLE,
        instance_id: "player".to_string(),
        role: Some("player".to_string()),
        behavior: crate::engine::ai::AiBehavior::Idler,
        position: ctx.feet,
        radius: ctx.body_half,
        height: ctx.body_height,
        caught: false,
    }
}

impl EntityWorld {
    fn tick_timers(&mut self, delta: f32, _tick: &mut WorldTick) {
        if self.timers.is_empty() {
            return;
        }
        let mut fires: Vec<usize> = Vec::new();
        let _tick_report = self.timers.tick(delta, |index| fires.push(index));
        for index in fires {
            let Some(runtime) = self.timers.at(index) else {
                continue;
            };
            let id = runtime.def.id.clone();
            let repeat = runtime.repeat();
            let Some(handle) = self.handle_of(&id) else {
                continue;
            };
            if self.finish_delay(handle) {
                continue;
            }
            let _event_queued = if repeat {
                self.emit_depth(EventKind::Timer, handle, &id, None, 1)
            } else {
                self.emit_terminal(EventKind::Timer, handle, &id, None)
            };
        }
    }

    fn tick_lifetimes(&mut self, delta: f32, tick: &mut WorldTick) {
        if self.components.lifetimes.is_empty() {
            return;
        }
        let mut updates: Vec<(EntityHandle, f32)> = Vec::new();
        let mut expired: Vec<EntityHandle> = Vec::new();
        for (handle, lifetime) in self.components.lifetimes.iter() {
            let Some(remaining) = lifetime.remaining else {
                continue;
            };
            let next = remaining - delta;
            if next <= 0.0 {
                expired.push(handle);
            } else {
                updates.push((handle, next));
            }
        }
        for (handle, next) in updates {
            if let Some(entry) = self.components.lifetimes.get_mut(handle) {
                entry.remaining = Some(next);
            }
        }
        for handle in expired {
            if self.despawn_handle(handle) {
                tick.despawned = tick.despawned.saturating_add(1);
                tick.frames_dirty = true;
            }
        }
    }

    fn tick_bindings(&mut self, delta: f32) {
        if delta <= 0.0 {
            return;
        }
        self.cooling_bindings.retain(|index| {
            let Some(binding) = self.bindings.get_mut(*index) else {
                return false;
            };
            binding.cooldown_remaining = (binding.cooldown_remaining - delta).max(0.0);
            binding.cooldown_remaining > 0.0
        });
    }

    fn tick_moves(&mut self, ctx: &WorldContext<'_>, tick: &mut WorldTick) {
        let goals = std::mem::take(&mut self.moves);
        let mut keep = Vec::with_capacity(goals.len());
        for goal in goals {
            if self
                .id_of(goal.entity)
                .is_some_and(|id| self.physics_actors.contains_key(id))
            {
                continue;
            }
            let Some(transform) = self.components.transforms.get(goal.entity).copied() else {
                continue;
            };
            let next = match self.scripted_move_position(
                goal.entity,
                transform.position,
                goal.target,
                goal.speed,
                ctx,
            ) {
                Ok(Some(next)) => next,
                Ok(None) => continue,
                Err(reason) => {
                    warn_once(
                        "move-blocked",
                        format!(
                            "[entities] `{}` cannot reach its move target: {reason}",
                            self.id_of(goal.entity).unwrap_or("entity")
                        ),
                    );
                    continue;
                }
            };
            if let Some(entry) = self.components.transforms.get_mut(goal.entity) {
                entry.position = next;
            }
            let _agent_updated =
                self.ai
                    .apply_sequence_transform(goal.entity, next, transform.yaw_degrees, None);
            if let Some(key) = self.dynamic_key(goal.entity) {
                self.commands.push(WorldCommand::SetDynamicTransform {
                    entity: key,
                    position: next,
                    yaw_degrees: transform.yaw_degrees,
                });
            }
            tick.frames_dirty = true;
            keep.push(goal);
        }
        self.moves = keep;
    }

    // ---- events --------------------------------------------------------

    pub(super) fn tick_simulation(
        &mut self,
        ctx: &WorldContext<'_>,
        publish: bool,
        shared_walls: Option<&std::sync::Arc<Vec<WallAabb>>>,
        entry_boards: Option<&mut dyn horde::EntryBoards>,
    ) -> WorldTick {
        self.tick_health(ctx.delta_seconds);
        let mut tick = WorldTick::default();
        self.script_player = ctx.feet;
        if self.script_form.as_deref() != ctx.form_model {
            self.script_form = ctx.form_model.map(str::to_string);
        }
        // Capture before any script, movement or event can mutate this world.
        self.script_sight.clear();
        if self.scripts.has_enabled_modules() && !self.ai.is_empty() {
            self.script_sight.capture(
                ctx,
                shared_walls,
                self.ai.agents(),
                &self.doors,
                &self.item_obstacles.all,
            );
        }
        self.spawns_this_tick = 0;
        self.scripts.begin_tick();
        let mut sync_creatures = false;
        if ctx.delta_seconds.is_finite() && ctx.delta_seconds > 0.0 {
            self.sim_time += ctx.delta_seconds;
            self.tick_bindings(ctx.delta_seconds);
            self.schedule_pending_terminal_event(&mut tick);
            if tick.player_reset {
                return tick;
            }
            self.tick_script_callbacks(ctx.delta_seconds, &mut tick);
            if tick.player_reset {
                return tick;
            }
            self.tick_timers(ctx.delta_seconds, &mut tick);
            self.tick_sequences(ctx, &mut tick);
            if tick.player_reset {
                return tick;
            }
            tick.frames_dirty |= self.tick_encounter(ctx);
            if let Some(boards) = entry_boards {
                tick.frames_dirty |= self.tick_horde(ctx, boards);
            }
            self.tick_npc_pistols(ctx);
            self.tick_ai(ctx, &mut tick);
            self.tick_creatures(ctx);
            let transforms: Vec<_> = self
                .guests
                .iter()
                .map(|guest| {
                    (
                        guest.state.id.clone(),
                        guest.state.position,
                        guest.state.yaw,
                    )
                })
                .collect();
            for (id, position, yaw) in transforms {
                if let Some(handle) = self.handle_of(&id)
                    && let Some(transform) = self.components.transforms.get_mut(handle)
                {
                    transform.position = position;
                    transform.yaw_degrees = yaw.to_degrees();
                }
            }
            sync_creatures = !self.guests.is_empty() || !self.feltlings.is_empty();
            self.tick_moves(ctx, &mut tick);
            self.tick_lifetimes(ctx.delta_seconds, &mut tick);
        }
        // Player interactions may still enqueue actions while world time is
        // stopped. Dispatch those without advancing any simulation controller.
        self.pump_events(&mut tick);
        self.report_queue_refusals(&mut tick);
        // Keep the original gameplay synchronization boundary, independent
        // of whether the resulting render frames need replacing.
        if tick.frames_dirty || sync_creatures {
            self.sync_transformed_interactables();
            self.sync_routed_interactables();
        }
        if publish {
            // Standalone ticks historically sampled cycle fades when creatures
            // also triggered publication; keep that handoff without the rebuild.
            tick.frames_dirty |= sync_creatures && !tick.frames_dirty && self.cycle_fade_changed();
            self.publish_tick_frames(&mut tick);
        }
        tick
    }

    /// Publishes current physical solids and the subset used for NPC locomotion.
    pub(crate) fn sync_item_obstacles(&mut self, items: &crate::engine::physics::ItemWorld) {
        self.item_obstacles.clear();
        for (key, bounds, blocks_npc) in items
            .item_obstacles()
            .take(crate::engine::physics::MAX_ITEM_BODIES)
        {
            self.item_obstacles.all.push(bounds);
            self.item_obstacles.keys.push(key);
            if blocks_npc {
                self.item_obstacles.locomotion.push(bounds);
            }
        }
    }

    /// Assigns a developer inspection goal to a live agent using normal motion.
    pub fn set_ai_navigation_goal(&mut self, id: &str, goal: Vec3) -> bool {
        self.ai.set_navigation_goal(id, goal)
    }

    fn refresh_ai_targets(&mut self, ctx: &WorldContext<'_>) {
        let mut player = if self
            .ai_targets
            .last()
            .is_some_and(|target| target.handle == crate::engine::ai::PLAYER_TARGET_HANDLE)
        {
            self.ai_targets.pop()
        } else {
            None
        }
        .unwrap_or_else(|| ai_player_target(ctx));
        self.ai.write_target_snapshot(&mut self.ai_targets);
        player.position = ctx.feet;
        player.radius = ctx.body_half;
        player.height = ctx.body_height;
        self.ai_targets.push(player);
    }

    /// Advances the shared AI runtime: perception, decisions, locomotion,
    /// catch detection and the stimuli and commands the tick produced.
    fn tick_ai(&mut self, ctx: &WorldContext<'_>, tick: &mut WorldTick) {
        self.age_stimuli(ctx.delta_seconds);
        if self.ai.is_empty() {
            return;
        }
        self.ai_use_acks
            .retain(|ack| self.ai.operation_exists(ack.token));
        self.refresh_ai_objects();
        self.refresh_ai_targets(ctx);
        let scripted: Vec<EntityHandle> = self
            .sequence_runs
            .iter()
            .map(|run| run.owner)
            .chain(self.moves.iter().map(|goal| goal.entity))
            .chain(
                self.scripted_poses
                    .iter()
                    .filter_map(|id| self.handle_of(id)),
            )
            .chain(self.horde_scripted_handles())
            .collect();
        let player_sight = |handle| self.script_sight.visible(handle, None);
        let ai_ctx = AiTickContext {
            delta: ctx.delta_seconds,
            sim_time: self.sim_time,
            nav: ctx.nav,
            doors: &self.doors,
            door_version: self.doors.version(),
            walls: ctx.walls,
            index: ctx.index,
            floor: &self.floor,
            ceiling: &self.ceiling,
            leaves: &self.door_colliders,
            targets: &self.ai_targets,
            stimuli: self.stimuli.make_contiguous(),
            scripted: &scripted,
            obstacles: &self.item_obstacles.locomotion,
            sight_obstacles: &self.item_obstacles.all,
            sight_obstacle_keys: &self.item_obstacles.keys,
            objects: &self.ai_objects,
            player_sight: Some(&player_sight),
            use_acks: &self.ai_use_acks,
        };
        let mut outcome = AiOutcome::default();
        self.ai.carry_on_escalators(
            &ai_ctx,
            &self.fixed_mechanisms.escalators,
            self.fixed_mechanisms.belt_seconds,
            &mut outcome,
        );
        self.ai.tick(&ai_ctx, &mut outcome);
        self.apply_ai_effects(std::mem::take(&mut outcome.task_effects), tick);
        tick.frames_dirty |= outcome.transitions > 0 || outcome.cues_changed;
        for (handle, position, yaw_degrees, spawned) in outcome.moved {
            if let Some(transform) = self.components.transforms.get_mut(handle) {
                transform.position = position;
                transform.yaw_degrees = yaw_degrees;
            }
            if spawned && let Some(key) = self.dynamic_key(handle) {
                self.commands.push(WorldCommand::SetDynamicTransform {
                    entity: key,
                    position,
                    yaw_degrees,
                });
            }
            tick.frames_dirty = true;
        }
        for (kind, subject, key, actor) in outcome.events {
            let _event_queued = self.emit_depth(kind, subject, &key, actor, 0);
        }
        for (door_id, agent) in outcome.door_requests {
            if let Some(index) = self.doors.index_of(&door_id)
                && let Some(door) = self.doors.get(index)
            {
                self.note_stimulus(
                    Vec3::new(door.def.x, door.base_y(), door.def.z),
                    5.0,
                    "door",
                    self.handle_of(&door_id),
                );
            }
            let origin = self
                .components
                .transforms
                .get(agent)
                .map(|pose| pose.position);
            let _ = self.doors.request_open_from(&door_id, origin);
        }
        for stimulus in outcome.stimuli {
            self.push_stimulus(stimulus);
        }
        tick.events_processed = tick
            .events_processed
            .saturating_add(outcome.transitions)
            .min(MAX_EVENTS_PER_TICK);
    }

    fn guest_ambient(&self) -> Vec<guest_acoustics::Ambient> {
        let creature_handles: Vec<_> = self
            .guests
            .iter()
            .filter_map(|guest| self.handle_of(&guest.state.id))
            .collect();
        let ambient: Vec<_> = self
            .components
            .audio
            .iter()
            .filter(|(handle, emitter)| {
                !creature_handles.contains(handle)
                    && emitter.enabled
                    && emitter.playing
                    && emitter.looped
            })
            .take(128)
            .filter_map(|(handle, emitter)| {
                let profile = self
                    .guest_acoustics
                    .catalog
                    .as_ref()?
                    .hearing_profile(&emitter.sound)?;
                Some(guest_acoustics::Ambient {
                    position: self.components.transforms.get(handle)?.position,
                    amplitude: profile.0 * emitter.gain,
                    attenuation: emitter.attenuation.unwrap_or(profile.1),
                    spatial: emitter.spatial.unwrap_or(profile.2),
                })
            })
            .collect();
        ambient
    }

    fn finish_prey_events(
        &mut self,
        prey_events: Vec<(
            String,
            String,
            u64,
            EntityHandle,
            crate::engine::tall_guest::CaptureTick,
        )>,
    ) {
        for (guest, id, key, handle, events) in prey_events {
            if events.latched {
                self.commands.push(WorldCommand::StopSound { entity: key });
                if let Some(owner) = self.handle_of(&guest) {
                    let _queued = self.emit_depth(EventKind::Caught, owner, &id, Some(handle), 0);
                }
            }
            if events.consumed && self.store.contains(handle) && self.despawn_handle(handle) {
                let _recorded = self.emit_state(
                    &guest,
                    "prey_consumed",
                    StateValue::Text(format!("{id}:{key}")),
                    None,
                    0,
                );
            }
        }
        let transforms: Vec<_> = self
            .feltlings
            .iter()
            .map(|prey| (prey.state.id.clone(), prey.state.position, prey.state.yaw))
            .collect();
        for (id, position, yaw) in transforms {
            if let Some(handle) = self.handle_of(&id)
                && let Some(transform) = self.components.transforms.get_mut(handle)
            {
                transform.position = position;
                transform.yaw_degrees = yaw.to_degrees();
            }
        }
        self.sync_feltling_interactables();
    }

    fn tick_creatures(&mut self, ctx: &WorldContext<'_>) {
        if self.feltlings.is_empty() && self.guests.is_empty() {
            // Load, reset and retirement publish their own collider changes.
            return;
        }
        let mut leaves = Vec::with_capacity(self.door_colliders.len());
        leaves.extend_from_slice(
            self.door_colliders
                .get(..self.guest_collider_start)
                .unwrap_or(&[]),
        );
        let door_count = leaves.len();
        let mut prey_bodies = Vec::new();
        if !self.feltlings.is_empty() {
            for guest in &self.guests {
                if !self.physics_actors.contains_key(&guest.state.id) {
                    leaves.extend_from_slice(guest.posed_colliders());
                }
            }
            self.release_orphaned_prey(ctx, &mut leaves);
            prey_bodies.extend(self.feltling_controller_bodies());
            self.tick_feltlings(ctx, &mut leaves, &mut prey_bodies);
            leaves.truncate(door_count);
        }
        // Feltling-only ticks have already published poses and interactables.
        if !self.guests.is_empty() {
            self.tick_guests(ctx, &mut leaves, &mut prey_bodies);
        }
    }

    fn acoustic_prey(
        &self,
        prey_handles: &[Option<(u64, EntityHandle)>],
        prey_bodies: &[Option<DoorCollider>],
    ) -> Vec<crate::engine::tall_guest::prey::AcousticTarget> {
        self.feltlings
            .iter()
            .zip(prey_handles.iter().zip(prey_bodies))
            .filter_map(|(prey, (identity, body))| Some((prey, identity, (*body)?)))
            .enumerate()
            .filter(|(_, (prey, _, _))| prey.attachment.is_none() && prey.enabled())
            .filter_map(|(leaf_offset, (prey, identity, collider))| {
                let (key, _) = (*identity)?;
                Some(crate::engine::tall_guest::prey::AcousticTarget {
                    id: prey.state.id.clone(),
                    key,
                    position: prey.state.position,
                    crown: prey.acoustic_position(),
                    heading: prey.state.yaw,
                    collider,
                    leaf_offset,
                })
            })
            .collect()
    }

    fn tick_guests(
        &mut self,
        ctx: &WorldContext<'_>,
        leaves: &mut Vec<DoorCollider>,
        prey_bodies: &mut [Option<DoorCollider>],
    ) {
        let prey_handles: Vec<_> = self
            .feltlings
            .iter()
            .map(|prey| {
                if self.physics_actors.contains_key(&prey.state.id) {
                    return None;
                }
                let handle = self.handle_of(&prey.state.id)?;
                Some((self.stable_key(handle)?, handle))
            })
            .collect();
        let prey_identity = |key| {
            prey_handles.iter().enumerate().find_map(|(index, entry)| {
                let (identity, handle) = (*entry)?;
                (identity == key).then_some((index, handle))
            })
        };
        // Acoustic evidence keeps the original pose and offsets. Collision
        // leaves below instead follow any accepted capture motion.
        let prey_targets = self.acoustic_prey(&prey_handles, prey_bodies);
        let mut prey_events = Vec::new();
        let door_count = leaves.len();
        leaves.extend(prey_bodies.iter().flatten().copied());
        let mut prey_end = leaves.len();
        let ambient = self.guest_ambient();
        let stimuli = self.stimuli.make_contiguous();
        let mut catches = Vec::new();
        for guest_index in 0..self.guests.len() {
            let (earlier, tail) = self.guests.split_at_mut(guest_index);
            let Some((guest, later)) = tail.split_first_mut() else {
                break;
            };
            if self.physics_actors.contains_key(&guest.state.id) {
                continue;
            }
            leaves.truncate(prey_end);
            // Keep original actor order, but borrow earlier actors' accepted
            // poses instead of copying every actor into a separate snapshot.
            for other in earlier.iter().chain(later.iter()) {
                if !self.physics_actors.contains_key(&other.state.id) {
                    leaves.extend_from_slice(other.posed_colliders());
                }
            }
            if guest.capture.is_none() {
                let scene = guest_sensing::PropScene {
                    prey_leaf_start: door_count,
                    prey: &prey_targets,
                    items: &self.ai_physical,
                    layout: &self.guest_acoustics,
                    ambient: &ambient,
                    doors: &self.doors,
                    leaves,
                    solids: &self.item_obstacles.all,
                };
                guest.tick(ctx, leaves, &self.item_obstacles, stimuli, &scene);
                if let Some(key) = guest.prey_key()
                    && let Some((target, _)) = prey_identity(key)
                    && let Some(prey) = self.feltlings.get_mut(target)
                {
                    let _started = guest.begin_capture(prey, key);
                }
            } else if let Some(key) = guest.prey_key() {
                let identity = prey_identity(key);
                let mut rebuild_prey_leaves = guest.capture_owns_prey()
                    && identity.is_some_and(|(index, _)| {
                        Self::exclude_capture_prey(leaves, door_count, prey_bodies, index)
                    });
                let target = identity.and_then(|(index, _)| self.feltlings.get_mut(index));
                let events = guest.tick_capture(ctx, leaves, &self.item_obstacles.all, target);
                if let Some((index, handle)) = identity
                    && let Some(prey) = self.feltlings.get(index)
                    && let Some(body) = prey_bodies.get_mut(index)
                {
                    let current = prey.collider();
                    rebuild_prey_leaves |= *body != current;
                    *body = current;
                    prey_events.push((
                        guest.state.id.clone(),
                        prey.state.id.clone(),
                        key,
                        handle,
                        events,
                    ));
                }
                if rebuild_prey_leaves {
                    leaves.truncate(door_count);
                    leaves.extend(prey_bodies.iter().flatten().copied());
                    prey_end = leaves.len();
                }
            }
            if guest.take_attack_request() {
                catches.push(guest.state.id.clone());
            }
        }
        // Consuming prey can retire a controller and change indices.
        let membership_may_change = prey_events
            .iter()
            .any(|(_, _, _, _, events)| events.consumed);
        self.finish_prey_events(prey_events);
        self.publish_guest_colliders((!membership_may_change).then_some(prey_bodies));
        for id in catches {
            if let Some(handle) = self.handle_of(&id) {
                let _queued = self.emit_depth(EventKind::Caught, handle, "player", Some(handle), 0);
            }
        }
    }

    fn exclude_capture_prey(
        leaves: &mut Vec<DoorCollider>,
        door_count: usize,
        bodies: &[Option<DoorCollider>],
        index: usize,
    ) -> bool {
        let Some((before, tail)) = bodies.split_at_checked(index) else {
            return false;
        };
        let Some(Some(body)) = tail.first() else {
            return false;
        };
        let Some(slot) = door_count.checked_add(before.iter().flatten().count()) else {
            return false;
        };
        if leaves.get(slot) != Some(body) {
            return false;
        }
        let _removed = leaves.remove(slot);
        true
    }

    /// Physical evidence remains independent of audio-device admission.
    pub fn note_guest_impact(&mut self, impact: crate::engine::physics::ImpactEvent) {
        for guest in &mut self.guests {
            if !self.physics_actors.contains_key(&guest.state.id) {
                guest.hear_impact(impact);
            }
        }
    }

    pub fn guest_diagnostics(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.guests
                .iter()
                .map(crate::engine::tall_guest::Guest::diagnostics)
                .collect(),
        )
    }

    pub fn take_guest_sounds(&mut self) -> Vec<(u64, crate::engine::tall_guest::Sound)> {
        let sounds: Vec<_> = self
            .guests
            .iter_mut()
            .flat_map(crate::engine::tall_guest::Guest::take_sounds)
            .collect();
        sounds
            .into_iter()
            .filter_map(|sound| {
                let key = self
                    .handle_of(&sound.owner)
                    .and_then(|handle| self.stable_key(handle))?;
                Some((key, sound))
            })
            .collect()
    }

    /// Ages every queued stimulus and drops the stale ones.
    fn age_stimuli(&mut self, delta: f32) {
        for stimulus in &mut self.stimuli {
            stimulus.age += delta;
        }
        while self
            .stimuli
            .front()
            .is_some_and(|stimulus| !stimulus.is_fresh(0.0))
        {
            let _ = self.stimuli.pop_front();
        }
        while self.stimuli.len() > crate::engine::ai::perception::MAX_STIMULI {
            let _ = self.stimuli.pop_front();
        }
    }

    /// Publishes one gameplay stimulus for AI hearing.
    pub fn push_stimulus(&mut self, stimulus: AiStimulus) {
        if !stimulus.position.is_finite()
            || !stimulus.radius.is_finite()
            || stimulus.radius <= 0.0
            || !stimulus.loudness.is_finite()
            || stimulus.loudness <= 0.0
        {
            return;
        }
        while self.stimuli.len() >= crate::engine::ai::perception::MAX_STIMULI {
            let _ = self.stimuli.pop_front();
        }
        self.stimuli.push_back(stimulus);
    }

    /// Publishes a player footstep once, with one world-local identity shared by
    /// typed hearing memory and playback provenance. Queue reset never replays it.
    pub fn note_player_footstep(
        &mut self,
        position: Vec3,
        movement: crate::engine::ai::perception::PlayerMovement,
    ) -> u64 {
        self.player_step_serial = self.player_step_serial.saturating_add(1);
        self.push_stimulus(AiStimulus::player_footstep(
            position,
            movement,
            self.player_step_serial,
        ));
        self.player_step_serial
    }

    /// Convenience publisher for a stimulus at a position.
    pub fn note_stimulus(
        &mut self,
        position: Vec3,
        radius: f32,
        category: &str,
        source: Option<EntityHandle>,
    ) {
        self.push_stimulus(AiStimulus {
            position,
            radius,
            loudness: 1.0,
            category: category.to_string(),
            source,
            age: 0.0,
            player_movement: None,
            movement_serial: None,
        });
    }

    /// Folds every event-queue refusal since the last report into the tick,
    /// so a producer that ran before the pump (a volume edge, a timer, a
    /// sequence step, an interaction) is never silently dropped.
    pub(super) fn report_queue_refusals(&mut self, tick: &mut WorldTick) {
        let dropped = self.events.dropped();
        let refused = dropped.saturating_sub(self.reported_drops);
        if refused == 0 {
            return;
        }
        self.reported_drops = dropped;
        tick.events_dropped = tick.events_dropped.saturating_add(refused);
        warn_once(
            "event-queue-full",
            format!(
                "[entities] the event queue refused {refused} record(s) this tick; the \
                 producers' work was dropped and reported"
            ),
        );
    }

    /// Advances every moving door and republishes its collider and aim bound.
    pub fn update_doors(&mut self, ctx: &WorldContext<'_>) -> usize {
        self.fixed_mechanisms.interaction_doors.clear();
        self.fixed_mechanisms.stepped_doors.clear();
        let panels_moved = self.advance_panels(ctx);
        if !self.doors.any_moving()
            && !self
                .fixed_mechanisms
                .animated_doors
                .iter()
                .any(crate::engine::animated_door::AnimatedDoor::is_moving)
            && panels_moved == 0
        {
            return 0;
        }
        self.fixed_mechanisms.stepped_doors.extend(
            self.doors
                .iter()
                .map(crate::engine::door::DoorRuntime::is_moving)
                .chain(
                    self.fixed_mechanisms
                        .animated_doors
                        .iter()
                        .map(crate::engine::animated_door::AnimatedDoor::is_moving),
                ),
        );
        self.advance_door_leaves(ctx, panels_moved, false)
    }

    pub(super) fn record_door_action(&mut self, report: &mut DispatchReport, slot: usize) {
        report.doors_acted = report.doors_acted.saturating_add(1);
        let mechanisms = &mut self.fixed_mechanisms;
        // A blocked, reversed or just-settled leaf already spent this frame's delta.
        if mechanisms.local_interaction && mechanisms.stepped_doors.get(slot) != Some(&true) {
            let requested = &mut mechanisms.interaction_doors;
            if slot >= requested.len() {
                requested.resize(slot.saturating_add(1), false);
            }
            if let Some(start) = requested.get_mut(slot) {
                *start = true;
            }
        }
    }

    pub(crate) const fn interaction_started_door(&self) -> bool {
        !self.fixed_mechanisms.interaction_doors.is_empty()
    }

    pub(crate) fn start_interaction_doors(&mut self, ctx: &WorldContext<'_>) {
        if self.interaction_started_door() {
            let _moved = self.advance_door_leaves(ctx, 0, true);
            self.fixed_mechanisms.interaction_doors.clear();
        }
    }

    fn advance_door_leaves(
        &mut self,
        ctx: &WorldContext<'_>,
        panels_moved: usize,
        after_input: bool,
    ) -> usize {
        let eligible = |index: usize| {
            !after_input || self.fixed_mechanisms.interaction_doors.get(index) == Some(&true)
        };
        let player = ctx.feet;
        let body = ctx.body_height;
        let index = ctx.index;
        let walls = ctx.walls;
        let agents = self.ai.agents();
        let obstacles = &self.item_obstacles.all;
        let guests = &self.guests;
        let feltlings = &self.feltlings;
        let physics_actors = &self.physics_actors;
        let hits_creature = |candidate: &DoorCollider| {
            guests.iter().any(|guest| {
                !physics_actors.contains_key(&guest.state.id) && guest.door_intersects(candidate)
            }) || feltlings
                .iter()
                .filter(|actor| !physics_actors.contains_key(&actor.state.id))
                .filter_map(crate::engine::feltling::Feltling::collider)
                .any(|occupancy| candidate.overlaps_leaf(&occupancy))
        };
        let mut moved = self
            .doors
            .advance_selected(ctx.delta_seconds, eligible, |_, candidate| {
                door_pose_hits_player(candidate, player, body, ctx.body_half)
                    || hits_creature(candidate)
                    || door_pose_hits_static(index, walls, candidate)
                    || agents.iter().any(|agent| {
                        !matches!(agent.state, crate::engine::ai::AiState::Hidden)
                            && candidate.overlaps_body_y(agent.position.y, agent.profile.height)
                            && candidate.overlaps_disc(
                                agent.position.x,
                                agent.position.z,
                                agent.profile.radius,
                            )
                    })
                    || obstacles
                        .iter()
                        .any(|solid| door_pose_hits_box(candidate, solid))
            });
        for slot in 0..self.fixed_mechanisms.animated_doors.len() {
            if !eligible(self.doors.len().saturating_add(slot))
                || self
                    .fixed_mechanisms
                    .animated_doors
                    .get(slot)
                    .is_none_or(|door| !door.is_moving())
            {
                continue;
            }
            let other: Vec<DoorCollider> = self
                .doors
                .colliders()
                .into_iter()
                .chain(
                    self.fixed_mechanisms
                        .animated_doors
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != slot)
                        .flat_map(|(_, door)| door.colliders().iter().copied()),
                )
                .collect();
            let Some(door) = self.fixed_mechanisms.animated_doors.get_mut(slot) else {
                continue;
            };
            if door.advance(ctx.delta_seconds, |candidate| {
                door_pose_hits_player(candidate, player, body, ctx.body_half)
                    || hits_creature(candidate)
                    || walls.iter().any(|wall| door_pose_hits_box(candidate, wall))
                    || obstacles
                        .iter()
                        .any(|solid| door_pose_hits_box(candidate, solid))
                    || agents.iter().any(|agent| {
                        !matches!(agent.state, crate::engine::ai::AiState::Hidden)
                            && candidate.overlaps_body_y(agent.position.y, agent.profile.height)
                            && candidate.overlaps_disc(
                                agent.position.x,
                                agent.position.z,
                                agent.profile.radius,
                            )
                    })
                    || other.iter().any(|leaf| candidate.overlaps_leaf(leaf))
            }) {
                moved = moved.saturating_add(1);
                self.doors.notify_clearance_changed();
            }
        }
        moved = moved.saturating_add(panels_moved);
        if moved > 0 {
            self.rebuild_door_colliders();
            self.sync_door_interactables();
            self.rebuild_entity_frames();
        }
        moved
    }

    /// Notifies the world that one character finished a one-shot animation.
    ///
    /// `clip` is the clip that completed; an empty name falls back to the
    /// entity's `animation` component, so an `animation_complete` binding
    /// filtered by clip matches the live event.
    pub fn notify_animation_complete(&mut self, instance_id: &str, clip: &str) {
        if self.animation_override(instance_id).is_some_and(|cue| {
            matches!(
                cue,
                PoseCue::Clip {
                    once: true,
                    name: _,
                    paused: _
                }
            )
        }) {
            let _released = self.scripted_poses.remove(instance_id);
        }
        let Some(handle) = self.handle_of(instance_id) else {
            return;
        };
        let completed_clip = if clip.trim().is_empty() {
            // The renderer reports completion by instance id, not clip name.
            // The authoritative name is the entity's `animation` component
            // when it has one, otherwise the cue the entity runtime cued last
            // (`play_animation`), so a sequence can wait for a named clip.
            self.components
                .animations
                .get(handle)
                .map(|animation| animation.clip.clone())
                .or_else(|| {
                    self.animation_override(instance_id)
                        .and_then(PoseCue::clip_name)
                        .map(str::to_string)
                })
                .unwrap_or_default()
        } else {
            clip.to_string()
        };
        if let Some(animation) = self.components.animations.get_mut(handle) {
            animation.playing = false;
            animation.progress = 1.0;
        }
        for run in &mut self.sequence_runs {
            if run.owner != handle {
                continue;
            }
            let waiting = self
                .sequences
                .get(&run.sequence)
                .and_then(|def| run.current(def))
                .is_some_and(|step| match step {
                    SequenceStepDef::WaitAnimation {
                        clip: Some(wait_clip),
                        timeout: _,
                    } => *wait_clip == completed_clip,
                    SequenceStepDef::WaitAnimation {
                        clip: None,
                        timeout: _,
                    } => true,
                    SequenceStepDef::Camera {
                        seconds: _,
                        motion: _,
                        aim: _,
                    }
                    | SequenceStepDef::Action { action: _ }
                    | SequenceStepDef::Wait { seconds: _ }
                    | SequenceStepDef::Move {
                        x: _,
                        y: _,
                        z: _,
                        speed: _,
                    }
                    | SequenceStepDef::Face { yaw_degrees: _ }
                    | SequenceStepDef::Emit { on: _, key: _ }
                    | SequenceStepDef::SetState { name: _, value: _ }
                    | SequenceStepDef::Stop => false,
                });
            if waiting {
                run.animation_complete = true;
            }
        }
        let _event_queued = self.emit(
            EventKind::AnimationComplete,
            handle,
            &completed_clip,
            Some(handle),
        );
    }

    /// Advances every authored route and proximity fade, then republishes the
    /// entity frames.
    ///
    /// `player` is the player's current world position: the horizontal
    /// distance from it drives every proximity fade. `None` (load seeding and
    /// resets) holds the controllers, so no entity fades until the first frame
    /// the player is known.
    pub fn update_entities(&mut self, delta: f32, world: &RouteWorld<'_>, player: Option<Vec3>) {
        if self.advance_routes_and_fades(delta, world, player, false) {
            self.rebuild_entity_frames();
        }
    }

    #[expect(clippy::arithmetic_side_effects, reason = "bounded pose comparisons")]
    pub(super) fn advance_routes_and_fades(
        &mut self,
        delta: f32,
        world: &RouteWorld<'_>,
        player: Option<Vec3>,
        mut frames_dirty: bool,
    ) -> bool {
        frames_dirty |= self.entity_frame_time.is_none();
        if !self
            .route_states
            .iter()
            .any(|state| !state.finished && !state.paused)
            && !self.any_enabled_fade()
        {
            return frames_dirty;
        }
        if !self.routes.is_empty() {
            let mut moved = false;
            for index in 0..self.routes.routes().len() {
                let Some(route) = self.routes.routes().get(index) else {
                    continue;
                };
                if self.physics_actors.contains_key(&route.instance_id) {
                    continue;
                }
                let Some(state) = self.route_states.get_mut(index) else {
                    continue;
                };
                if state.paused || state.finished {
                    continue;
                }
                let before = state.position;
                let before_yaw = state.yaw;
                let before_step = (state.step, state.blocked, state.finished);
                let trace = self.trigger_index.route_path(&route.instance_id, before);
                if let Some((path, times)) = trace {
                    route.advance_with_trace(state, delta, world, |position, fraction| {
                        path.push(position);
                        times.push(fraction);
                    });
                } else {
                    route.advance(state, delta, world);
                }
                if (state.position - before).length_squared() > f32::EPSILON
                    || (state.yaw - before_yaw).abs() > f32::EPSILON
                    || state.blocked
                {
                    moved = true;
                }
                let pose_changed =
                    state.position != before || state.yaw.to_bits() != before_yaw.to_bits();
                // A route's own cue only changes on a step, blocked or finish
                // transition. Compare the effective cue (including overrides)
                // without cloning it during steady waits or play steps.
                if !frames_dirty
                    && (pose_changed || before_step != (state.step, state.blocked, state.finished))
                {
                    let override_cue = self
                        .animation_overrides
                        .iter()
                        .rev()
                        .find(|(id, _)| id == &route.instance_id)
                        .map(|(_, cue)| cue);
                    frames_dirty |= self
                        .entity_frames
                        .iter()
                        .find(|frame| frame.instance_id == route.instance_id)
                        .is_none_or(|frame| {
                            frame.transform != Some((state.position, state.yaw))
                                || frame.cue.as_ref() != Some(override_cue.unwrap_or(&state.cue))
                        });
                }
            }
            if moved {
                self.sync_routed_interactables();
            }
        }
        let proximity_changed = self.advance_proximity_fades(delta, player);
        frames_dirty || proximity_changed || self.cycle_fade_changed()
    }

    /// Fixed substep the proximity fade controller integrates in, in seconds.
    ///
    /// Matches the frame loop's own fixed vertical substep
    /// (`VERTICAL_SUBSTEP`, 1/120 s), so a fade is frame-rate independent
    /// exactly like the jump and swim integration.
    const FADE_SUBSTEP_SECONDS: f32 = 1.0 / 120.0;

    /// Upper bound on one call's fade time, in seconds.
    ///
    /// A guard against a corrupt caller, not a tuning knob: the frame loop's
    /// own simulation delta is clamped to 0.1 s, so a real call is far below
    /// this and a pathological one cannot spin the substep loop.
    const MAX_FADE_STEP_SECONDS: f32 = 60.0;

    /// Upper bound on the substeps one [`Self::advance_proximity_fades`] call
    /// integrates: [`Self::MAX_FADE_STEP_SECONDS`] (60 s) divided by
    /// [`Self::FADE_SUBSTEP_SECONDS`] (1/120 s).
    const MAX_FADE_SUBSTEPS: usize = 7_200;

    /// Advances every proximity fade by `delta`, in fixed substeps.
    ///
    /// The direction each controller holds is decided once per call from the
    /// player's horizontal distance to the entity's **live** position (routes
    /// and AI advanced above, so a moving ghost fades against where it is);
    /// the live opacity then advances from its current value in
    /// [`Self::FADE_SUBSTEP_SECONDS`] substeps, so 30, 60 and 144 fps produce
    /// the same opacity for the same elapsed time and an interrupted fade
    /// never jumps.
    fn advance_proximity_fades(&mut self, delta: f32, player: Option<Vec3>) -> bool {
        let Some(player_position) = player.filter(|position| position.is_finite()) else {
            return false;
        };
        let handles: Vec<(EntityHandle, f32)> = self
            .components
            .fades
            .iter()
            .filter(|(_, fade)| fade.is_proximity())
            .map(|(handle, _)| {
                let distance = self
                    .live_position(handle)
                    .map_or(f32::INFINITY, |position| {
                        let dx = position.x - player_position.x;
                        let dz = position.z - player_position.z;
                        dx.hypot(dz)
                    });
                (handle, distance)
            })
            .collect();
        if handles.is_empty() {
            return false;
        }
        for (handle, distance) in &handles {
            if let Some(fade) = self.components.fades.get_mut(*handle) {
                fade.hold_direction(*distance);
            }
        }
        let step_delta = if delta.is_finite() {
            delta.clamp(0.0, Self::MAX_FADE_STEP_SECONDS)
        } else {
            0.0
        };
        let mut remaining = step_delta;
        let mut changed = false;
        // A bounded float countdown: at most the 60 s guard divided by the
        // substep, so a corrupt caller can never spin this loop.
        for _ in 0..Self::MAX_FADE_SUBSTEPS {
            if remaining <= 0.0 {
                break;
            }
            let step = remaining.min(Self::FADE_SUBSTEP_SECONDS);
            remaining -= step;
            for (handle, _) in &handles {
                if let Some(fade) = self.components.fades.get_mut(*handle) {
                    let before = fade.live_opacity;
                    fade.advance(step);
                    changed |= fade.enabled && fade.live_opacity.to_bits() != before.to_bits();
                }
            }
        }
        changed
    }

    fn cycle_fade_changed(&self) -> bool {
        let published_time = self.entity_frame_time.unwrap_or(self.sim_time);
        published_time.to_bits() != self.sim_time.to_bits()
            && self.components.fades.iter().any(|(_, fade)| {
                fade.enabled
                    && !fade.is_proximity()
                    && fade.opacity_at(published_time).to_bits()
                        != fade.opacity_at(self.sim_time).to_bits()
            })
    }
}

/// True when a candidate door pose would overlap the player's body.
pub(super) fn door_pose_hits_player(
    candidate: &DoorCollider,
    player_feet: Vec3,
    body_height: f32,
    half: f32,
) -> bool {
    candidate.overlaps_body_y(player_feet.y, body_height)
        && crate::engine::collision::square_overlaps_door(
            glam::Vec2::new(player_feet.x, player_feet.z),
            half,
            candidate,
        )
}

/// Separating-axis overlap of a live rectangular leaf and a physics item bound.
/// The four footprint axes retain leaf thickness, including small item contacts.
pub fn door_pose_hits_box(leaf: &DoorCollider, solid: &WallAabb) -> bool {
    solid.overlaps_leaf(leaf)
}

/// True when a candidate door pose enters static collision.
///
/// The leaf is sampled on its **centre plane** along the run (five points at
/// three heights). The leaf's two faces are deliberately not sampled: the
/// documented authoring fixes the hinge on the opening's edge, so as the leaf
/// turns, its own thickness near the hinge sweeps through the frame's rebate
/// and, at the end of the swing, lies against the jamb wall the hinge is
/// fixed to. Face samples report that as a collision at every real swing
/// angle, which froze the shipped demo doors; a blocker thick enough to stop
/// a leaf (walls, props and jambs here are all several centimetres thick)
/// still crosses the centre plane, and the worst case is a leaf whose face
/// grazes a parallel wall by half its own thickness â€” the same place a real
/// door comes to rest.
fn door_pose_hits_static(
    index: &CollisionIndex,
    walls: &[WallAabb],
    candidate: &DoorCollider,
) -> bool {
    // Directed walls cannot host a hinge. Use the full leaf against them
    // so that a diagonal crossing between centre-plane samples still blocks.
    let (tip_x, tip_z) = candidate.point_at(1.0, 0.0);
    let mut hits_segment = false;
    index.for_each_swept_disc(
        glam::Vec2::new(candidate.hinge_x, candidate.hinge_z),
        glam::Vec2::new(tip_x, tip_z),
        candidate.thickness * 0.5,
        walls,
        |wall| {
            hits_segment |= wall.oriented.is_some() && wall.overlaps_leaf(candidate);
        },
    );
    if hits_segment {
        return true;
    }
    let low = 0.05_f32
        .min(candidate.height * 0.25)
        .mul_add(1.0, candidate.hinge_y);
    let high = (candidate.height - 0.05)
        .max(0.0)
        .mul_add(1.0, candidate.hinge_y);
    let middle = candidate.height.mul_add(0.5, candidate.hinge_y);
    for t in [0.125_f32, 0.25, 0.5, 0.75, 1.0] {
        let (px, pz) = candidate.point_at(t, 0.0);
        for y in [low, middle, high] {
            let mut blocked = false;
            index.for_each_point(px, pz, walls, |wall| {
                if blocked || wall.oriented.is_some() {
                    return;
                }
                if y > wall.min_y + crate::engine::collision::STEP_EPS
                    && y < wall.max_y - crate::engine::collision::STEP_EPS
                    && wall.contains_strict(px, pz, crate::engine::collision::STEP_EPS)
                {
                    blocked = true;
                }
            });
            if blocked {
                return true;
            }
        }
    }
    false
}
