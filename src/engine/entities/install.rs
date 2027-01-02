//! Resolve authored objects, bindings and component tables for a world installation.

use super::components::{
    Animation, AudioEmitter, Collider, Fade, Glow, Interactable as InteractableComponent, Lifetime,
    Light, LightResponse, Material, NavAgent, NavObstacle, ObjectState, Renderable,
    SpawnPoint as SpawnPointComponent, StateValue, Steam, Transform, TriggerVolume, WaterVolumeCtl,
};
use super::events::EventKind;
use super::id::{EntityHandle, EntityId};
use super::routes::{EntityRoute, EntityRoutes};
use super::sequences::Sequences;
use super::spawn::SpawnGroups;
use super::timers::Timers;
use super::{
    BindingIndexState, EntityWorld, ResolvedBinding, WeatherEndpoints, WorldCommand, components,
    encounter, guest_acoustics, lifecycle, npc_pistol, volumes, warn_once,
};
use crate::engine::ai::AiDef;
use crate::engine::audio::AudioBus;
use crate::engine::door::Doors;
use crate::engine::interact::{DEFAULT_INTERACTION_REACH_M, MAX_INTERACTION_REACH_M};
use crate::engine::level::{
    ComponentDef, EventBindingDef, Ladders, LevelDef, LevelSurfaces, PROP_FALLBACK_SIZE,
    WalkableCeiling, WalkableFloor, WaterVolumes,
};
use glam::Vec3;

/// Visit-specific live actors. Rig and motion inputs come from the same
/// dependency-synchronized cache as the renderer. Never retain poses or
/// audio epochs across installations.
#[derive(Default)]
pub struct PosedActors {
    doors: Vec<crate::engine::animated_door::AnimatedDoor>,
    guests: Vec<crate::engine::tall_guest::Guest>,
    feltlings: Vec<crate::engine::feltling::Feltling>,
}

impl PosedActors {
    pub(crate) fn prepare(
        level: &LevelDef,
        catalog: &crate::engine::loader::PropCatalog,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<Self, String> {
        if !level.props.iter().any(|prop| {
            prop.animated_door.is_some() || prop.tall_guest.is_some() || prop.feltling.is_some()
        }) {
            return Ok(Self::default());
        }
        let surfaces = crate::engine::level::LevelSurfaces::new(level);
        Ok(Self {
            doors: crate::engine::animated_door::load_with_assets(
                level, catalog, assets, &surfaces,
            )?,
            guests: crate::engine::tall_guest::load_with_assets(level, catalog, assets, &surfaces)?,
            feltlings: crate::engine::feltling::load_with_assets(
                level, catalog, assets, &surfaces,
            )?,
        })
    }
}

impl EntityWorld {
    /// Resolves a whole level into a fresh world.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let mut world = Self::new();
        world.resolve(level);
        world
    }

    fn resolve_posed_actors(&mut self, level: &LevelDef, prepared: Option<PosedActors>) {
        self.fixed_mechanisms.electrical_panels =
            crate::engine::electrical_panel::Panel::resolve(level);
        self.fixed_mechanisms.escalators = crate::engine::escalator::Escalator::resolve(
            level,
            &crate::engine::level::LevelSurfaces::new(level),
        );
        self.fixed_mechanisms.escalator_slots = self
            .fixed_mechanisms
            .escalators
            .iter()
            .enumerate()
            .map(|(slot, escalator)| (escalator.id.clone(), slot))
            .collect();
        if let Some(actors) = prepared {
            self.fixed_mechanisms.animated_doors = actors.doors;
            self.guests = actors.guests;
            self.feltlings = actors.feltlings;
            self.guest_error = None;
        } else {
            self.fixed_mechanisms.animated_doors = crate::engine::animated_door::load(level)
                .unwrap_or_else(|error| {
                    warn_once("animated-door-load", error);
                    Vec::new()
                });
            self.guest_error = None;
            self.guests = crate::engine::tall_guest::load(level).unwrap_or_else(|error| {
                warn_once("tall-guest-load", error.clone());
                self.guest_error = Some(error);
                Vec::new()
            });
            self.feltlings = crate::engine::feltling::load(level).unwrap_or_else(|error| {
                warn_once("feltling-load", error.clone());
                self.guest_error = Some(error);
                Vec::new()
            });
        }
        self.guest_acoustics = if self.guests.is_empty() {
            guest_acoustics::Layout::default()
        } else {
            guest_acoustics::Layout::build(level)
        };
    }

    /// Rebuilds this world from a level, invalidating every previous handle.
    pub fn resolve(&mut self, level: &LevelDef) {
        self.resolve_world(level, None, None);
    }

    pub(crate) fn from_compiled(
        level: &LevelDef,
        statics: &crate::engine::package::collision::CompiledCollision,
        actors: Option<PosedActors>,
    ) -> Self {
        let mut world = Self::new();
        world.resolve_world(level, Some(statics), actors);
        world
    }

    fn resolve_surfaces(
        &mut self,
        level: &LevelDef,
        statics: Option<&crate::engine::package::collision::CompiledCollision>,
    ) {
        if let Some(collision) = statics {
            // Each visit owns mutable copies. Only agents gain the additional
            // cabin landings used by navigation.
            self.water = collision.water.clone();
            self.ladders = collision.ladders.clone();
            self.floor = collision.floor.clone().including_landings(level);
            self.ceiling = collision.ceiling.clone();
        } else {
            self.water = WaterVolumes::from_level(level);
            self.ladders = Ladders::from_level(level);
            self.floor = WalkableFloor::with_elevator_landings(level);
            self.ceiling = WalkableCeiling::from_level(level);
        }
    }

    fn resolve_world(
        &mut self,
        level: &LevelDef,
        statics: Option<&crate::engine::package::collision::CompiledCollision>,
        actors: Option<PosedActors>,
    ) {
        self.resolve_player_rules(level);
        self.transition_targets = level.transitions.iter().cloned().collect();
        self.scripts = crate::engine::scripting::ScriptRuntime::new(level);
        self.campaign_level.clone_from(&level.id);
        self.script_event = None;
        self.script_sight.clear();
        self.lifecycle = lifecycle::Lifecycle::default();
        self.store.clear();
        self.retired_guest_frames.clear();
        self.retired_feltling_frames.clear();
        self.names.clear();
        self.components.clear();
        self.generation = self.store.generation();
        self.clear_scripted_poses();
        self.entity_frames.clear();
        self.sequence_runs.clear();
        self.clear_event_dispatch();
        self.commands.clear();
        self.weather_strength = 0.0;
        self.weather_target = 0.0;
        self.weather_cycle_available = level.weather_cycle.is_some();
        self.weather_cycle_default = level.weather_cycle.is_some_and(|cycle| cycle.enabled);
        self.weather_cycle_enabled = self.weather_cycle_default;
        let continuous_weather = level
            .weather
            .as_ref()
            .zip(level.weather_alternate.as_ref())
            .is_some_and(|(base, alternate)| {
                crate::engine::weather::strength_compatible(base, alternate)
            });
        self.weather_endpoints = if continuous_weather {
            WeatherEndpoints::Continuous
        } else if level.weather.is_some() && level.weather_alternate.is_some() {
            WeatherEndpoints::Discrete
        } else {
            WeatherEndpoints::Absent
        };
        self.moves.clear();
        self.physics_reset_groups = level.physics_reset_groups().map(str::to_string).collect();
        self.authored_physics.clear();
        self.clear_ai_observations();
        self.item_obstacles.clear();
        self.live_spawns.clear();
        self.dynamic_keys.clear();
        self.next_dynamic_key = 1;
        self.spawn_failures = 0;
        self.reported_drops = 0;
        self.spawns_this_tick = 0;
        self.authored_lights.clear();
        self.authored_states.clear();
        self.authored_interactions.clear();
        self.authored_audio.clear();
        self.ai.clear();

        self.stimuli.clear();
        self.sim_time = 0.0;
        self.resolve_surfaces(level, statics);
        self.animated_emissions
            .clone_from(&level.animated_emissions);
        self.doors = Doors::from_level(level);
        self.resolve_elevators(level);
        self.resolve_posed_actors(level, actors);
        self.timers = Timers::from_level(level);
        self.sequences = Sequences::from_level(level);
        self.spawn_groups = SpawnGroups::from_level(level);
        self.templates.clone_from(&level.spawn_templates);
        self.spawn_points.clone_from(&level.spawn_points);
        self.clear_bindings();

        let surfaces = LevelSurfaces::new(level);
        self.resolve_props(level, &surfaces);
        self.sync_posed_actor_transforms();
        self.resolve_doors(level);
        self.resolve_fixtures(level);
        self.resolve_volumes(level);
        self.resolve_environment(level);
        self.resolve_timers(level);
        self.resolve_spawn_points(level);
        self.resolve_sound_emitters(level);
        self.resolve_ai();
        self.resolve_routes(level);
        self.resolve_ragdoll_ownership();
        self.trigger_index = volumes::TriggerIndex::build(&self.components.volumes, level);
        self.authored_states = self
            .components
            .states
            .iter()
            .map(|(handle, state)| (handle, state.clone()))
            .collect();
        self.authored_interactions = self
            .components
            .interactables
            .iter()
            .map(|(handle, component)| (handle, component.prompt.clone(), component.enabled))
            .collect();
        self.rebuild_interactables(level);
        self.resolve_lifecycle(level);
        self.rebuild_door_colliders();
        self.rebuild_entity_frames();
        self.queue_initial_audio();
        self.checkpoint_entity_count = self.store.len();
    }

    fn queue_initial_audio(&mut self) {
        self.authored_audio = self
            .components
            .audio
            .iter()
            .map(|(handle, emitter)| (handle, emitter.clone()))
            .collect();

        let starts: Vec<EntityHandle> = self
            .components
            .audio
            .iter()
            .map(|(handle, _)| handle)
            .collect();
        for handle in starts {
            self.queue_audio_start(handle);
        }
    }

    /// Re-seeds every runtime to its authored start state without replacing the
    /// world: the `reset_to_start` contract.
    pub fn reset_runtime(&mut self) {
        self.reset_health();
        self.discard_scene_commands();
        self.clear_encounter();
        self.reset_horde();
        self.reset_posed_actors();
        self.queue_ragdoll_resets();
        self.scripts.reload();
        self.script_event = None;
        if self.weather_strength > 0.0
            || self.weather_target > 0.0
            || self.weather_cycle_enabled
            || self.weather_cycle_default
        {
            self.weather_strength = 0.0;
            self.weather_target = 0.0;
            self.weather_cycle_enabled = self.weather_cycle_default;
            self.commands
                .push(WorldCommand::SetWeatherAlternate { alternate: false });
            if self.weather_cycle_default {
                self.commands
                    .push(WorldCommand::SetWeatherCycle { enabled: true });
            }
        }
        self.reset_circuit_power();
        for (handle, authored) in &self.authored_lights {
            if let Some(light) = self.components.lights.get_mut(*handle)
                && light.enabled != *authored
            {
                light.enabled = *authored;
                light.dirty = true;
            }
        }
        for (handle, authored) in &self.authored_states {
            if let Some(state) = self.components.states.get_mut(*handle) {
                state.clone_from(authored);
            }
        }
        self.reset_interactions();
        self.reset_environment_flags();
        self.rebuild_interactables_from_tables();
        self.sequence_runs.clear();
        let controls: Vec<EntityHandle> = self
            .components
            .sequences
            .iter()
            .map(|(handle, _)| handle)
            .collect();
        for handle in controls {
            if let Some(control) = self.components.sequences.get_mut(handle) {
                control.running = false;
                control.sequence.clear();
            }
        }
        for index in 0..self.routes.routes().len() {
            let Some(route) = self.routes.routes().get(index) else {
                continue;
            };
            let state = route.new_state();
            if let Some(slot) = self.route_states.get_mut(index) {
                *slot = state;
            }
        }
        self.reset_audio();
        self.doors.reset();
        self.reset_elevators();
        for door in &mut self.fixed_mechanisms.animated_doors {
            door.reset();
        }
        for panel in &mut self.fixed_mechanisms.electrical_panels {
            panel.reset();
        }
        for escalator in &mut self.fixed_mechanisms.escalators {
            escalator.reset();
        }
        self.timers.reset();
        self.spawn_groups.reset();
        self.reset_bindings();
        self.clear_scripted_poses();
        self.cancel_pending_events();
        self.stimuli.clear();
        self.sim_time = 0.0;
        self.reset_membership();
        self.reset_ai_controllers();
        self.reset_npc_pistols();
        self.reset_carry_ownership();
        for (_, response) in self.components.light_responses.iter_mut() {
            response.active = false;
            response.release_remaining = 0.0;
            response.intensity = 0.0;
        }
        let live: Vec<EntityHandle> = self.live_spawns.clone();
        for handle in live {
            let _ = self.despawn_handle(handle);
        }
        self.rebuild_door_colliders();
        self.sync_transformed_interactables();
        self.sync_routed_interactables();
        self.rebuild_interactables_from_tables();
        self.sync_feltling_interactables();
        self.rebuild_entity_frames();
    }

    fn reset_ai_controllers(&mut self) {
        self.clear_ai_observations();
        for (handle, definition) in self.components.ais.iter() {
            let _restored = self.ai.configure_senses(handle, definition.senses.clone());
        }
        self.ai.reset();
        // AI and scripts/light anchors share transforms. Reset both views even
        // when the freshly idle actor will not produce a movement handoff.
        for agent in self.ai.agents() {
            if let Some(transform) = self.components.transforms.get_mut(agent.handle) {
                transform.position = agent.position;
                transform.yaw_degrees = agent.yaw_degrees;
            }
        }
    }

    fn reset_interactions(&mut self) {
        for (handle, prompt, enabled) in &self.authored_interactions {
            if let Some(component) = self.components.interactables.get_mut(*handle) {
                component.prompt.clone_from(prompt);
                component.enabled = *enabled;
            }
            Self::restore_enabled_mirror(
                &self.authored_states,
                &mut self.components.states,
                *handle,
                *enabled,
            );
        }
    }

    pub(super) fn restore_enabled_mirror(
        authored: &[(EntityHandle, ObjectState)],
        states: &mut components::ComponentTable<ObjectState>,
        handle: EntityHandle,
        enabled: bool,
    ) {
        // Enable/disable can create a synthetic state on a stateless control.
        // Leave explicit authored values alone and emit no reset events.
        if let Some(state) = states.get_mut(handle)
            && state.get("enabled").is_some()
            && !authored
                .iter()
                .any(|(candidate, bag)| *candidate == handle && bag.get("enabled").is_some())
        {
            let _changed = state.set("enabled", StateValue::Bool(enabled));
        }
    }

    fn reset_carry_ownership(&mut self) {
        self.script_sight.clear();
        self.script_held_item = None;
        for (_, carry) in self.components.carries.iter_mut() {
            carry.item = None;
            carry.retired = false;
        }
        self.ai.release_caught();
    }

    fn reset_audio(&mut self) {
        let audio: Vec<EntityHandle> = self
            .components
            .audio
            .iter()
            .map(|(handle, _)| handle)
            .collect();
        for handle in audio {
            self.queue_audio_stop(handle);
        }
        for (handle, authored) in &self.authored_audio {
            if let Some(emitter) = self.components.audio.get_mut(*handle) {
                emitter.clone_from(authored);
            }
        }
        let starts: Vec<EntityHandle> = self
            .authored_audio
            .iter()
            .map(|(handle, _)| *handle)
            .collect();
        for handle in starts {
            self.queue_audio_start(handle);
        }
    }

    /// Scalar renderer feedback keeps legacy toggles consistent with the
    /// strength actually displayed after transitions and automatic cycles.
    pub const fn set_weather_state(&mut self, state: (f32, f32, bool)) {
        (
            self.weather_strength,
            self.weather_target,
            self.weather_cycle_enabled,
        ) = state;
    }

    fn clear_bindings(&mut self) {
        self.bindings.clear();
        self.bindings_by_owner.clear();
        self.cooling_bindings.clear();
        self.binding_index_state = BindingIndexState::Current;
    }

    /// Re-arms every binding: `once` bindings may fire again and cooldowns are
    /// cleared. A reset is a fresh run for map wiring, exactly as it is for
    /// doors, timers and spawn groups.
    fn reset_bindings(&mut self) {
        self.cooling_bindings.clear();
        for binding in &mut self.bindings {
            binding.fired = false;
            binding.cooldown_remaining = 0.0;
        }
    }

    // ---- level resolution ---------------------------------------------

    pub(super) fn resolve_props(&mut self, level: &LevelDef, surfaces: &LevelSurfaces<'_>) {
        let ids = level.prop_instance_ids();
        for (index, prop) in level.props.iter().enumerate() {
            let Some(id) = ids
                .get(index)
                .map(String::as_str)
                .filter(|id| !id.trim().is_empty())
            else {
                continue;
            };
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            if prop.is_physics_movable() {
                self.authored_physics.push(handle);
            }
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y;
            let size = prop.resolved_size(PROP_FALLBACK_SIZE);
            let _previous_value = self.components.transforms.insert(
                handle,
                Transform {
                    position: Vec3::new(prop.x, base_y, prop.z),
                    yaw_degrees: prop.rotation_degrees,
                    scale: prop.scale,
                },
            );
            drop(self.components.renderables.insert(
                handle,
                Renderable {
                    model: prop.model.clone(),
                    character_texture: None,
                    material: None,
                    visible: true,
                    shadow_only: prop.shadow_only,
                    // A floating prop is drawn through the dynamic path; every
                    // other prop is baked into the static world.
                    dynamic: prop.float.is_some(),
                },
            ));
            if prop.solid {
                let _previous_value_2 = self
                    .components
                    .colliders
                    .insert(handle, Collider { size, solid: true });
            }
            self.apply_component_defs(handle, id, &prop.components, Some(AudioBus::Prop));
            if let Some(plate) = volumes::pressure_plate(prop, base_y) {
                drop(self.components.volumes.insert(handle, plate));
            }
            if crate::engine::level::zombie_horde::enabled(level)
                && let Some(reward) = prop.horde_reward
            {
                self.install_horde_reward_interaction(handle, reward);
            }
            if let Some(light) = self.components.lights.get_mut(handle) {
                light.fixture =
                    u32::try_from(level.ceiling_lights.len().saturating_add(index)).ok();
                self.authored_lights.push((handle, light.enabled));
            }
            if let Some(response) = self.components.light_responses.get_mut(handle) {
                response.sample_size = Some(size);
            }
            if let Some(interactable) = self.components.interactables.get_mut(handle)
                && interactable.label.is_none()
            {
                interactable.label = prop
                    .display_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_string);
            }
            self.resolve_bindings_for(handle, &prop.bindings);
        }
    }

    pub(super) fn resolve_doors(&mut self, level: &LevelDef) {
        for def in &level.doors {
            let id = def.id.trim();
            if id.is_empty() {
                continue;
            }
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            let base_y = def.base_y(level);
            let _previous_value = self.components.transforms.insert(
                handle,
                Transform {
                    position: Vec3::new(def.x, base_y, def.z),
                    yaw_degrees: def.rotation_degrees,
                    scale: 1.0,
                },
            );
            drop(self.components.renderables.insert(
                handle,
                Renderable {
                    model: String::new(),
                    character_texture: None,
                    material: def.material.clone(),
                    visible: true,
                    shadow_only: false,
                    dynamic: true,
                },
            ));
            self.apply_component_defs(handle, id, &def.components, None);
            if let Some(price) = def.horde_price
                && let Some(interaction) = self.components.interactables.get_mut(handle)
            {
                let label = interaction.label.as_deref().unwrap_or("Door");
                interaction.prompt = format!("{label} | {price} points");
            }
            // A door carries its locked state on the door runtime, not on the
            // component, so a condition can read it through `Doors`.
            self.resolve_bindings_for(handle, &def.bindings);
        }
    }

    pub(super) fn resolve_fixtures(&mut self, level: &LevelDef) {
        self.light_circuits.clear();
        let mut circuits = std::collections::BTreeMap::<&str, Vec<EntityHandle>>::new();
        let ids = level.light_instance_ids();
        for (index, fixture) in level.ceiling_lights.iter().enumerate() {
            let Some(id) = ids
                .get(index)
                .map(String::as_str)
                .filter(|id| !id.trim().is_empty())
            else {
                continue;
            };
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            let y = fixture.y.filter(|y| y.is_finite()).unwrap_or(0.0);
            let _previous_value = self.components.transforms.insert(
                handle,
                Transform {
                    position: Vec3::new(fixture.x, y, fixture.z),
                    yaw_degrees: fixture.rotation_degrees,
                    scale: 1.0,
                },
            );
            let _previous_value_2 = self.components.lights.insert(
                handle,
                Light {
                    enabled: fixture.enabled,
                    switchable: fixture.switchable,
                    emission_scale: 1.0,
                    fixture: Some(u32::try_from(index).unwrap_or(u32::MAX)),
                    dirty: false,
                },
            );
            self.authored_lights.push((handle, fixture.enabled));
            if let Some(group) = fixture.switch_group.as_deref() {
                circuits.entry(group).or_default().push(handle);
            }
            self.resolve_bindings_for(handle, &fixture.bindings);
        }
        let prop_ids = level.prop_instance_ids();
        for (index, prop) in level.props.iter().enumerate() {
            if let Some(group) = prop.switch_group.as_deref()
                && let Some(handle) = prop_ids.get(index).and_then(|id| self.handle_of(id))
                && self
                    .components
                    .lights
                    .get(handle)
                    .is_some_and(|light| light.switchable)
            {
                circuits.entry(group).or_default().push(handle);
            }
        }
        self.resolve_circuit_power(level, &circuits);
        self.light_circuits = circuits.into_values().collect();
    }

    fn resolve_volumes(&mut self, level: &LevelDef) {
        let ids = level.volume_instance_ids();
        for (index, def) in level.volumes.iter().enumerate() {
            let Some(id) = ids
                .get(index)
                .map(String::as_str)
                .filter(|id| !id.trim().is_empty())
            else {
                continue;
            };
            let (x0, x1, z0, z1) = def.bounds();
            let (bottom_y, top_y) = def.resolved_y_bounds(level);
            if !x0.is_finite()
                || !x1.is_finite()
                || !z0.is_finite()
                || !z1.is_finite()
                || !bottom_y.is_finite()
                || !top_y.is_finite()
                || top_y <= bottom_y
            {
                continue;
            }
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            let _previous_value = self.components.volumes.insert(
                handle,
                TriggerVolume {
                    bounds: [x0, x1, z0, z1],
                    bottom_y,
                    top_y,
                    inside: false,
                    filter: def.filter.clone(),
                    occupancy: def.occupancy,
                    item_receipt: def.item_receipt,
                    occupants: Vec::new(),
                    visits: volumes::VisitSet::new(&def.bindings),
                    dwell: volumes::Dwell::new(def),
                    shared_players: volumes::shared_players(def),
                },
            );
            self.resolve_bindings_for(handle, &def.bindings);
        }
    }

    pub(super) fn resolve_effects(&mut self, level: &LevelDef) {
        for (index, def) in level.effects.iter().enumerate() {
            let id = def
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map_or_else(
                    || format!("effect_{}", index.saturating_add(1)),
                    str::to_string,
                );
            if self.names.contains(&id) {
                continue;
            }
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            let _previous_value = self.components.transforms.insert(
                handle,
                Transform {
                    position: Vec3::new(def.x, def.y, def.z),
                    yaw_degrees: 0.0,
                    scale: 1.0,
                },
            );
            let _previous_value_2 = self.components.steam.insert(
                handle,
                Steam {
                    enabled: def.enabled,
                    effect: Some(u32::try_from(index).unwrap_or(u32::MAX)),
                },
            );
            self.resolve_bindings_for(handle, &def.bindings);
        }
    }

    /// Creates one entity per authored water volume, so a `disable` action has
    /// a stable target and reaches the controller's sampling.
    pub(super) fn resolve_water(&mut self, level: &LevelDef) {
        let ids = level.water_instance_ids();
        let volumes = crate::engine::level::WaterVolumes::from_level(level);
        for (index, id) in ids.iter().enumerate() {
            if id.trim().is_empty() || self.names.contains(id) {
                continue;
            }
            let Some(volume) = volumes.volumes().get(index) else {
                continue;
            };
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            let _previous_value = self.components.transforms.insert(
                handle,
                Transform {
                    position: Vec3::new(
                        f32::midpoint(volume.x0, volume.x1),
                        volume.surface_y,
                        f32::midpoint(volume.z0, volume.z1),
                    ),
                    yaw_degrees: 0.0,
                    scale: 1.0,
                },
            );
            let _previous_value_2 = self.components.water.insert(
                handle,
                WaterVolumeCtl {
                    enabled: volume.enabled,
                },
            );
        }
    }

    fn resolve_timers(&mut self, level: &LevelDef) {
        self.resolve_logic(level);
        for def in &level.timers {
            let id = def.id.trim();
            if id.is_empty() || self.names.contains(id) {
                continue;
            }
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            self.resolve_bindings_for(handle, &def.bindings);
        }
    }

    fn resolve_spawn_points(&mut self, level: &LevelDef) {
        for def in &level.spawn_points {
            let id = def.id.trim();
            if id.is_empty() || self.names.contains(id) {
                continue;
            }
            let handle = self.store.insert();
            let _ = self.names.insert(EntityId::new(id), handle);
            let y = def
                .y
                .filter(|y| y.is_finite())
                .unwrap_or_else(|| self.floor.placement_height_at(def.x, def.z).unwrap_or(0.0));
            let _previous_value = self.components.transforms.insert(
                handle,
                Transform {
                    position: Vec3::new(def.x, y, def.z),
                    yaw_degrees: def.yaw_degrees,
                    scale: 1.0,
                },
            );
            drop(self.components.spawn_points.insert(
                handle,
                SpawnPointComponent {
                    template: def.template.clone(),
                    group: def.group.clone(),
                },
            ));
            self.resolve_bindings_for(handle, &def.bindings);
        }
    }

    /// Registers every authored AI agent from the resolved component tables.
    fn resolve_ai(&mut self) {
        let agents = self.ai_candidates();
        for handle in agents {
            let Some(def) = self.components.ais.get(handle).cloned() else {
                continue;
            };
            let Some(id) = self.id_of(handle).map(str::to_string) else {
                continue;
            };
            self.register_agent(handle, &id, def, false);
        }
    }

    /// Registers one runtime-spawned entity's AI agent, when its template
    /// carries both an `ai` definition and a navigation body.
    pub(super) fn register_spawned_ai(&mut self, handle: EntityHandle, instance_id: &str) {
        let Some(def) = self.components.ais.get(handle).cloned() else {
            return;
        };
        self.register_agent(handle, instance_id, def, true);
    }

    /// Registers one agent from its resolved components.
    pub(super) fn register_agent(
        &mut self,
        handle: EntityHandle,
        instance_id: &str,
        def: AiDef,
        spawned: bool,
    ) {
        let Some(transform) = self.components.transforms.get(handle).copied() else {
            return;
        };
        let profile = self.components.nav_agents.get(handle).map_or_else(
            || {
                warn_once(
                    "ai-without-nav-agent",
                    format!(
                        "[entities] `{instance_id}` authors an `ai` component without a \
                         `nav_agent`; the reference humanoid body is used"
                    ),
                );
                crate::engine::nav::NavAgentProfile::reference()
            },
            |agent| agent.profile(def.can_open_doors),
        );
        self.ai.register(
            handle,
            instance_id,
            def,
            profile,
            transform.position,
            transform.yaw_degrees,
            spawned,
        );
        if self.has_stocking_grip(handle) {
            self.ai.enable_fitted_bell_grip(handle);
        }
    }

    /// Every entity carrying an authored AI definition, in table order.
    fn ai_candidates(&self) -> Vec<EntityHandle> {
        self.components
            .ais
            .iter()
            .map(|(handle, _)| handle)
            .collect()
    }

    fn resolve_routes(&mut self, level: &LevelDef) {
        self.lifecycle.paths = EntityRoutes::from_level(level);
        self.routes = self.lifecycle.paths.clone();
        self.routes.routes.retain(|route| {
            !self
                .spawn_points
                .iter()
                .any(|point| point.id == route.instance_id)
        });
        self.route_states = self
            .routes
            .routes()
            .iter()
            .map(EntityRoute::new_state)
            .collect();
        self.rebuild_entity_frames();
    }

    /// Applies a list of authored components to one entity.
    ///
    /// `instance_id` is the entity's stable instance id; it resolves the
    /// deterministic default phase of a `fade` component whose `phase` is
    /// omitted.
    #[expect(clippy::too_many_lines, reason = "one cohesive component dispatcher")] // one cohesive component dispatcher
    pub(super) fn apply_component_defs(
        &mut self,
        handle: EntityHandle,
        instance_id: &str,
        defs: &[ComponentDef],
        audio_bus: Option<AudioBus>,
    ) {
        for def in defs {
            match def {
                ComponentDef::Health {
                    max_hp,
                    starting_hp,
                    immortal,
                } => self.install_authored_health(handle, *max_hp, *starting_hp, *immortal),
                ComponentDef::Interactable {
                    prompt,
                    reach,
                    enabled,
                    label,
                } => {
                    let prompt_text = prompt.as_deref().map_or_default(str::trim).to_string();
                    let reach_m = reach
                        .filter(|candidate_reach| {
                            candidate_reach.is_finite() && *candidate_reach > 0.0
                        })
                        .map_or(DEFAULT_INTERACTION_REACH_M, |valid_reach| {
                            valid_reach.min(MAX_INTERACTION_REACH_M)
                        });
                    drop(
                        self.components.interactables.insert(
                            handle,
                            InteractableComponent {
                                prompt: prompt_text,
                                reach: reach_m,
                                enabled: *enabled,
                                label: label
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|name| !name.is_empty())
                                    .map(str::to_string),
                                label_visible: false,
                            },
                        ),
                    );
                }
                ComponentDef::Animation {
                    clip,
                    speed,
                    looped,
                    playing,
                } => {
                    drop(self.components.animations.insert(
                        handle,
                        Animation {
                            clip: clip.clone(),
                            speed: if speed.is_finite() && *speed > 0.0 {
                                *speed
                            } else {
                                1.0
                            },
                            looped: *looped,
                            playing: *playing,
                            progress: 0.0,
                        },
                    ));
                }
                ComponentDef::Audio {
                    sound,
                    gain,
                    looped,
                    enabled,
                    playing,
                    time_domain,
                } => {
                    drop(self.components.audio.insert(
                        handle,
                        AudioEmitter {
                            bus_override: audio_bus,
                            attenuation: None,
                            sound: sound.clone(),
                            gain: if gain.is_finite() && *gain >= 0.0 {
                                *gain
                            } else {
                                1.0
                            },
                            looped: *looped,
                            enabled: *enabled,
                            playing: *playing,
                            time_domain: *time_domain,
                            spatial: None,
                        },
                    ));
                }
                ComponentDef::Light {
                    enabled,
                    switchable,
                    emission_scale,
                } => {
                    let _previous_value = self.components.lights.insert(
                        handle,
                        Light {
                            enabled: *enabled,
                            switchable: *switchable,
                            emission_scale: *emission_scale,
                            fixture: None,
                            dirty: false,
                        },
                    );
                }
                ComponentDef::Material { variants, current } => {
                    let variant = current
                        .as_deref()
                        .map(str::trim)
                        .filter(|name| !name.is_empty())
                        .map_or_else(
                            || variants.first().map_or_default(|v| v.name.clone()),
                            str::to_string,
                        );
                    drop(
                        self.components.materials.insert(
                            handle,
                            Material {
                                variant,
                                variants: variants
                                    .iter()
                                    .map(|v| (v.name.clone(), v.emission_scale))
                                    .collect(),
                            },
                        ),
                    );
                }
                ComponentDef::State { name, value } => {
                    if let Some(state) = self.components.states.get_mut(handle) {
                        let _set_status = state.set(name, value.clone());
                    } else {
                        let mut state = ObjectState::default();
                        let _set_status_2 = state.set(name, value.clone());
                        drop(self.components.states.insert(handle, state));
                    }
                }
                ComponentDef::Lifetime { seconds } => {
                    let _previous_value_2 = self.components.lifetimes.insert(
                        handle,
                        Lifetime {
                            remaining: seconds
                                .is_finite()
                                .then_some(*seconds)
                                .filter(|lifetime| *lifetime > 0.0),
                            despawn: true,
                        },
                    );
                }
                ComponentDef::Steam { enabled } => {
                    let _previous_value_3 = self.components.steam.insert(
                        handle,
                        Steam {
                            enabled: *enabled,
                            effect: None,
                        },
                    );
                }
                ComponentDef::Water { enabled } => {
                    let _previous_value_4 = self
                        .components
                        .water
                        .insert(handle, WaterVolumeCtl { enabled: *enabled });
                }
                ComponentDef::NavAgent {
                    radius,
                    speed_mps,
                    height,
                    step_height,
                    max_slope,
                } => {
                    let _previous_value_5 = self.components.nav_agents.insert(
                        handle,
                        NavAgent {
                            radius: *radius,
                            speed_mps: *speed_mps,
                            height: *height,
                            step_height: *step_height,
                            max_slope: *max_slope,
                        },
                    );
                }
                ComponentDef::Ai(ai_def) => {
                    drop(self.components.ais.insert(handle, ai_def.as_ref().clone()));
                }
                ComponentDef::Carry(carry_def) => {
                    drop(self.components.carries.insert(
                        handle,
                        components::Carry {
                            def: carry_def.clone(),
                            item: None,
                            retired: false,
                        },
                    ));
                }
                ComponentDef::NpcPistol(pistol_def) => {
                    drop(
                        self.components
                            .pistols
                            .insert(handle, npc_pistol::State::new(pistol_def.clone())),
                    );
                }
                ComponentDef::LightResponse(response_def) => {
                    let _previous_response = self.components.light_responses.insert(
                        handle,
                        LightResponse {
                            def: *response_def,
                            active: false,
                            release_remaining: 0.0,
                            intensity: 0.0,
                            sample_size: None,
                        },
                    );
                }
                ComponentDef::NavObstacle { size, affects_nav } => {
                    let obstacle_size = size.unwrap_or_else(|| {
                        self.components
                            .colliders
                            .get(handle)
                            .map_or([0.5, 0.5, 0.5], |collider| collider.size)
                    });
                    let _previous_value_6 = self.components.nav_obstacles.insert(
                        handle,
                        NavObstacle {
                            size: obstacle_size,
                            affects_nav: *affects_nav,
                        },
                    );
                }
                ComponentDef::Fade(fade_def) => {
                    // A validated level has already rejected a bad phase; a
                    // non-finite one is defensive here and falls back to the
                    // deterministic per-instance default, exactly like an
                    // omitted phase.
                    let phase = fade_def
                        .phase
                        .filter(|phase| phase.is_finite())
                        .unwrap_or_else(|| crate::engine::level::default_fade_phase(instance_id));
                    let proximity = fade_def.proximity().filter(|proximity| {
                        proximity.near_radius.is_finite()
                            && proximity.near_radius > 0.0
                            && proximity.far_radius.is_finite()
                            && proximity.far_radius > proximity.near_radius
                            && proximity.fade_out_seconds.is_finite()
                            && proximity.fade_out_seconds > 0.0
                            && proximity.fade_in_seconds.is_finite()
                            && proximity.fade_in_seconds > 0.0
                    });
                    let max_opacity = fade_def.max_opacity.clamp(0.0, 1.0);
                    let _previous_value_7 = self.components.fades.insert(
                        handle,
                        Fade {
                            period_seconds: fade_def.period_seconds,
                            phase: phase.clamp(0.0, 1.0),
                            min_opacity: fade_def.min_opacity.clamp(0.0, 1.0),
                            max_opacity,
                            enabled: fade_def.enabled,
                            proximity,
                            // A proximity fade starts visible and fades out
                            // once the first update sees the player inside
                            // its near radius.
                            live_opacity: max_opacity,
                            fading_out: false,
                        },
                    );
                }
                ComponentDef::Glow(glow_def) => {
                    drop(
                        self.components.glows.insert(
                            handle,
                            Glow {
                                enabled: glow_def.enabled,
                                authored_enabled: glow_def.enabled,
                                color: glow_def.color,
                                intensity: glow_def.intensity,
                                range: glow_def.range,
                                socket: glow_def
                                    .socket
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|socket| !socket.is_empty())
                                    .map(str::to_string),
                                offset: glow_def.offset,
                                fade_with_opacity: glow_def.fade,
                            },
                        ),
                    );
                }
                ComponentDef::Balloon(balloon_def) => {
                    let mut resolved = *balloon_def;
                    resolved.phase = Some(balloon_def.phase.unwrap_or_else(|| {
                        crate::engine::level::default_fade_phase(
                            self.names.id_of(handle).map_or("", EntityId::as_str),
                        )
                    }));
                    let _previous_balloon = self.components.balloons.insert(handle, resolved);
                }
            }
        }
    }

    /// Turns authored bindings into resolved runtime bindings for one entity.
    pub(super) fn resolve_bindings_for(&mut self, handle: EntityHandle, defs: &[EventBindingDef]) {
        for def in defs {
            if def.actions.is_empty() {
                continue;
            }
            self.bindings_by_owner
                .entry(handle)
                .or_default()
                .push(self.bindings.len());
            self.bindings.push(ResolvedBinding {
                owner: handle,
                id: def.id.clone(),
                on: EventKind::parse(def.on),
                key: def
                    .key
                    .as_deref()
                    .map(str::trim)
                    .filter(|key| !key.is_empty())
                    .map(str::to_string),
                when: def.when.clone(),
                once: def.once,
                cooldown_seconds: if def.cooldown_seconds.is_finite() {
                    def.cooldown_seconds.max(0.0)
                } else {
                    0.0
                },
                actions: def.actions.clone(),
                fired: false,
                cooldown_remaining: 0.0,
            });
        }
    }

    fn resolve_player_rules(&mut self, level: &LevelDef) {
        self.health_settings = level.health;
        self.tool_settings = level.tools;
        self.mode_walk_speed = level.game_mode.as_ref().map(|mode| mode.walk_speed);
        self.encounter = encounter::Encounter::from_level(level);
        self.health_events.clear();
    }
}
