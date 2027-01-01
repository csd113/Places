//! Placed identities stay reserved. Only live owners have components, simulation
//! registrations and a renderer entry. Spawn paths share immutable steps only.
use super::{
    AudioBus, ComponentDef, DispatchReport, EntityHandle, EntityRoutes, EntityWorld, Interactable,
    LevelDef, Renderable, Transform, WorldCommand,
};
use crate::engine::level::{RouteControl, valid_scope};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Lifecycle {
    pub actors: BTreeMap<EntityHandle, Actor>,
    pub inactive: BTreeSet<EntityHandle>,
    pub paths: EntityRoutes,
    pub dispatching: Option<EntityHandle>,
}

pub(super) struct Actor {
    pub initial: bool,
    transform: Transform,
    model: Renderable,
    components: Vec<ComponentDef>,
    size: [f32; 3],
    pub aim: Option<Interactable>,
}

impl EntityWorld {
    pub(super) fn resolve_lifecycle(&mut self, level: &LevelDef) {
        for (prop, id) in level.props.iter().zip(level.prop_instance_ids()) {
            if !prop.supports_lifecycle() {
                continue;
            }
            let Some(handle) = self.names.get(&id) else {
                continue;
            };
            let (Some(transform), Some(model)) = (
                self.components.transforms.get(handle),
                self.components.renderables.get(handle),
            ) else {
                continue;
            };
            let aim = self
                .interactables
                .index_of(&id)
                .and_then(|i| self.interactables.get(i))
                .cloned();
            let _old = self.lifecycle.actors.insert(
                handle,
                Actor {
                    initial: prop.starts_active(),
                    transform: *transform,
                    model: model.clone(),
                    components: prop.components.clone(),
                    size: prop.resolved_size(super::PROP_FALLBACK_SIZE),
                    aim,
                },
            );
            if !prop.starts_active() {
                self.withdraw_actor(handle, &id);
            }
        }
        if !self.lifecycle.inactive.is_empty() {
            self.rebuild_interactables_from_tables();
        }
    }

    pub(crate) fn has_route_path(&self, id: &str) -> bool {
        self.lifecycle.paths.get(id).is_some()
    }

    pub(crate) fn actor_active(&self, id: &str) -> Option<bool> {
        let handle = self.names.get(id)?;
        self.lifecycle
            .actors
            .contains_key(&handle)
            .then(|| !self.lifecycle.inactive.contains(&handle))
    }

    pub(super) fn reset_membership(&mut self) {
        let owners: Vec<_> = self
            .lifecycle
            .actors
            .iter()
            .filter_map(|(&handle, actor)| {
                Some((
                    handle,
                    self.names.id_of(handle)?.as_str().to_owned(),
                    actor.initial,
                ))
            })
            .collect();
        for (handle, id, active) in owners {
            self.replace_actor(handle, &id, active);
        }
    }

    pub(super) fn dispatch_scope(
        &mut self,
        targets: &[String],
        active: Option<bool>,
        report: &mut DispatchReport,
    ) {
        if !valid_scope(targets)
            || targets.iter().any(|id| {
                if active.is_some() {
                    self.actor_active(id).is_none()
                } else {
                    !self.names.contains(id)
                }
            })
        {
            report.missing_targets = report.missing_targets.saturating_add(1);
            return;
        }
        for id in targets {
            let Some(handle) = self.names.get(id) else {
                continue;
            };
            if let Some(initial) = self
                .lifecycle
                .actors
                .get(&handle)
                .map(|actor| actor.initial)
            {
                if active.is_some() && active == self.actor_active(id) {
                    continue;
                }
                self.cancel_owner(handle, id);
                self.replace_actor(handle, id, active.unwrap_or(initial));
            } else if self.live_spawns.contains(&handle) {
                self.cancel_owner_events(handle);
                let _removed = self.despawn_handle(handle);
            } else {
                self.cancel_owner(handle, id);
                self.restore_owner(handle, id);
            }
        }
        self.sync_routed_interactables();
        self.rebuild_interactables_from_tables();
        self.rebuild_entity_frames();
        report.actions_run = report.actions_run.saturating_add(1);
    }

    fn cancel_owner(&mut self, handle: EntityHandle, id: &str) {
        self.cancel_owner_events(handle);
        if self.lifecycle.dispatching == Some(handle) {
            self.lifecycle.dispatching = None;
        }
        self.trigger_index.forget(handle, id);
        for (_, volume) in self.components.volumes.iter_mut() {
            volume.forget_actor(handle);
        }
        self.sequence_runs.retain(|run| run.owner != handle);
        drop(self.components.sequences.remove(handle));
        self.moves.retain(|goal| goal.entity != handle);
        let _released = self.scripted_poses.remove(id);
        self.animation_overrides.retain(|(target, _)| target != id);
        if let Some(indices) = self.bindings_by_owner.get(&handle) {
            self.cooling_bindings
                .retain(|index| !indices.contains(index));
            for index in indices {
                if let Some(binding) = self.bindings.get_mut(*index) {
                    binding.fired = false;
                    binding.cooldown_remaining = 0.0;
                }
            }
        }
    }

    fn restore_owner(&mut self, handle: EntityHandle, id: &str) {
        self.timers.reset_one(id);
        if let Some((_, state)) = self
            .authored_states
            .iter()
            .find(|(owner, _)| *owner == handle)
        {
            drop(self.components.states.insert(handle, state.clone()));
        } else {
            drop(self.components.states.remove(handle));
        }
        if let Some((_, prompt, enabled)) = self
            .authored_interactions
            .iter()
            .find(|(owner, _, _)| *owner == handle)
            && let Some(item) = self.components.interactables.get_mut(handle)
        {
            item.prompt.clone_from(prompt);
            item.enabled = *enabled;
            item.label_visible = false;
        }
        if let Some(volume) = self.components.volumes.get_mut(handle) {
            volume.reset_occupancy();
        }
        if let Some(door) = self
            .doors
            .index_of(id)
            .and_then(|index| self.doors.get_mut(index))
        {
            door.reset();
            self.doors.notify_clearance_changed();
            self.rebuild_door_colliders();
            self.sync_door_interactables();
        }
        if let Some((_, on)) = self
            .authored_lights
            .iter()
            .find(|(owner, _)| *owner == handle)
            && let Some(light) = self.components.lights.get_mut(handle)
            && light.enabled != *on
        {
            light.enabled = *on;
            light.dirty = true;
        }
        if let Some((_, audio)) = self
            .authored_audio
            .iter()
            .find(|(owner, _)| *owner == handle)
        {
            drop(self.components.audio.insert(handle, audio.clone()));
            self.queue_audio_stop(handle);
            self.queue_audio_start(handle);
        }
    }

    fn withdraw_actor(&mut self, handle: EntityHandle, id: &str) {
        if self.components.audio.contains(handle) {
            self.queue_audio_stop(handle);
        }
        let _removed = self.ai.remove(handle);
        self.next_ai_objects = 0.0;
        self.ai_objects.retain(|item| item.handle != handle);
        drop(self.physics_actors.remove(id));
        self.stimuli
            .retain(|stimulus| stimulus.source != Some(handle));
        self.release_route(id);
        self.components.remove_all(handle);
        let _changed = self.lifecycle.inactive.insert(handle);
    }

    fn replace_actor(&mut self, handle: EntityHandle, id: &str, active: bool) {
        self.withdraw_actor(handle, id);
        if active && let Some(actor) = self.lifecycle.actors.remove(&handle) {
            let _changed = self.lifecycle.inactive.remove(&handle);
            let _previous = self.components.transforms.insert(handle, actor.transform);
            drop(
                self.components
                    .renderables
                    .insert(handle, actor.model.clone()),
            );
            self.apply_component_defs(handle, id, &actor.components, Some(AudioBus::Prop));
            if let Some(response) = self.components.light_responses.get_mut(handle) {
                response.sample_size = Some(actor.size);
            }
            if let Some(fade) = self.components.fades.get_mut(handle) {
                fade.phase -= self.sim_time / fade.period_seconds.max(f32::EPSILON);
            }
            if let Some(def) = self.components.ais.get(handle).cloned() {
                self.register_agent(handle, id, def, false);
            }
            if let Some(path) = self.lifecycle.paths.get(id) {
                // Restore order even when a scope names actors out of order.
                let prior = self
                    .lifecycle
                    .paths
                    .routes()
                    .iter()
                    .take_while(|route| route.instance_id != id)
                    .filter(|route| self.routes.get(&route.instance_id).is_some())
                    .count();
                self.route_states.insert(prior, path.new_state());
                self.routes.routes.insert(prior, path.clone());
            }
            let _old = self.lifecycle.actors.insert(handle, actor);
            self.queue_audio_start(handle);
        }
        self.commands.push(WorldCommand::ActorMembership {
            id: id.to_owned(),
            active,
        });
    }

    pub(super) fn release_route(&mut self, id: &str) {
        if let Some(index) = self.routes.index_of(id) {
            drop(self.routes.routes.remove(index));
            drop(self.route_states.remove(index));
        }
    }

    pub(super) fn assign_route(&mut self, handle: EntityHandle, id: &str, name: &str) -> bool {
        let Some(mut path) = self.lifecycle.paths.get(name).cloned() else {
            return false;
        };
        let Some((_, pose)) = self
            .authored_transforms
            .iter()
            .find(|(owner, _)| *owner == handle)
        else {
            return false;
        };
        if self.components.ais.contains(handle) || self.physics_actors.contains_key(id) {
            return false;
        }
        path.spawn_position = pose.position;
        path.spawn_yaw_degrees = pose.yaw_degrees;
        id.clone_into(&mut path.instance_id);
        if let Some(body) = self.components.nav_agents.get(handle) {
            path.radius = body.radius;
            path.body_height = body.height;
            path.step_height = body.step_height;
        } else if let Some(model) = self.components.renderables.get(handle) {
            let [x, y, z] = crate::engine::entity::spawn_size(&model.model, pose.scale);
            path.radius = (x.min(z) * 0.5).clamp(super::ENTITY_MIN_RADIUS_M, 0.5);
            path.body_height = y.clamp(0.1, 2.0);
            path.step_height = crate::engine::entity::ENTITY_STEP_HEIGHT_M;
        }
        self.release_route(id);
        self.trigger_index.forget(handle, id);
        self.moves.retain(|goal| goal.entity != handle);
        self.route_states.push(path.new_state());
        self.routes.routes.push(path);
        true
    }

    pub(super) fn control_route(&mut self, target: &str, control: &RouteControl) -> bool {
        let resolved = self.handle_of(target).or_else(|| {
            self.spawn_groups
                .index_of(target)
                .and_then(|i| self.spawn_groups.at(i))
                .and_then(|group| group.live)
        });
        let Some(handle) = resolved.filter(|owner| self.live_spawns.contains(owner)) else {
            return false;
        };
        let Some(id) = self.id_of(handle).map(str::to_owned) else {
            return false;
        };
        if self.physics_actors.contains_key(&id) {
            return false;
        }
        if let RouteControl::Assign { route } = control {
            if !self.assign_route(handle, &id, route) {
                return false;
            }
        } else {
            let Some(index) = self.routes.index_of(&id) else {
                return false;
            };
            let Some(state) = self.route_states.get_mut(index) else {
                return false;
            };
            if matches!(control, RouteControl::Restart) {
                let Some(path) = self.routes.routes().get(index) else {
                    return false;
                };
                *state = path.new_state();
                self.trigger_index.forget(handle, &id);
            } else {
                state.paused = matches!(control, RouteControl::Stop);
            }
        }
        self.sync_routed_interactables();
        self.rebuild_entity_frames();
        true
    }
}
