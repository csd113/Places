//! Exact authored light controls shared without running another map's events.

use super::{ActionDef, EntityHandle, EntityWorld, EventKind, LevelDef, light_power::Power};
use crate::engine::level::LevelSurfaces;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SharedLight {
    pub(crate) group: u64,
    power: Option<Power>,
    requested: bool,
}

struct Group {
    fixtures: Vec<u32>,
    first_fixture: u32,
    state: SharedLight,
}

struct Switch {
    target: crate::engine::interact::Interactable,
    actions: Vec<(u64, Operation)>,
}

enum Operation {
    Power,
    Request(Option<bool>),
}

#[derive(Default)]
pub struct SharedLighting {
    groups: BTreeMap<u64, Group>,
    fixture_groups: BTreeMap<u32, u64>,
    switches: BTreeMap<u64, Switch>,
}

impl SharedLighting {
    pub(crate) fn inspect(level: &LevelDef) -> Self {
        Self::from_world(&authored_world(level), level)
    }

    pub(crate) fn inspect_interactions(
        level: &LevelDef,
    ) -> (Self, Vec<crate::engine::interact::Interactable>) {
        let authored = authored_world(level);
        (
            Self::from_world(&authored, level),
            authored.interactables.items().to_vec(),
        )
    }

    pub(crate) fn from_world(world: &EntityWorld, level: &LevelDef) -> Self {
        let mut result = Self::default();
        let mut groups_by_handle = BTreeMap::new();
        for handles in &world.light_circuits {
            result.add_group(world, handles, &mut groups_by_handle);
        }
        for (handle, _) in world.components.lights.iter() {
            if !groups_by_handle.contains_key(&handle) {
                result.add_group(world, &[handle], &mut groups_by_handle);
            }
        }
        for id in level.prop_instance_ids() {
            if let Some(owner) = world.handle_of(&id)
                && let Some(target) = world
                    .interactables
                    .index_of(&id)
                    .and_then(|index| world.interactables.get(index))
                && let Some(actions) = switch_actions(world, owner, &groups_by_handle)
            {
                let slot = crate::engine::package::hash::authored_slot(&id);
                let _previous = result.switches.insert(
                    slot,
                    Switch {
                        target: target.clone(),
                        actions,
                    },
                );
            }
        }
        result
    }
}

fn authored_world(level: &LevelDef) -> EntityWorld {
    let mut authored = EntityWorld::new();
    authored.doors = crate::engine::door::Doors::from_level(level);
    authored.resolve_props(level, &LevelSurfaces::new(level));
    authored.resolve_doors(level);
    authored.resolve_fixtures(level);
    authored.rebuild_interactables(level);
    authored
}

impl SharedLighting {
    fn add_group(
        &mut self,
        world: &EntityWorld,
        handles: &[EntityHandle],
        mapping: &mut BTreeMap<EntityHandle, u64>,
    ) {
        let admitted: Vec<_> = handles
            .iter()
            .filter_map(|handle| {
                let light = world.components.lights.get(*handle)?;
                if !light.switchable || world.panel_owns_light(*handle) {
                    return None;
                }
                Some((*handle, light.fixture?, light.enabled))
            })
            .collect();
        let Some((first, first_fixture, enabled)) = admitted.first().copied() else {
            return;
        };
        let Some(id) = world.id_of(first) else {
            return;
        };
        let group = crate::engine::package::hash::authored_slot(id);
        let configured_power = world
            .circuit_power
            .iter()
            .find(|circuit| circuit.members.contains(&first));
        let state = SharedLight {
            group,
            power: configured_power.map(|circuit| circuit.power),
            requested: configured_power.map_or(enabled, |circuit| circuit.requested),
        };
        let mut fixtures: Vec<_> = admitted
            .into_iter()
            .map(|(handle, fixture, _)| {
                let _previous = mapping.insert(handle, group);
                fixture
            })
            .collect();
        fixtures.sort_unstable();
        self.fixture_groups
            .extend(fixtures.iter().map(|fixture| (*fixture, group)));
        let _previous = self.groups.insert(
            group,
            Group {
                fixtures,
                first_fixture,
                state,
            },
        );
    }

    pub(crate) fn switch_slot(&self, id: &str) -> Option<u64> {
        let slot = crate::engine::package::hash::authored_slot(id);
        self.switches
            .get(&slot)
            .filter(|control| control.target.id == id)
            .map(|_| slot)
    }

    pub(crate) fn switch_target(
        &self,
        slot: u64,
    ) -> Option<&crate::engine::interact::Interactable> {
        self.switches.get(&slot).map(|control| &control.target)
    }

    pub(crate) fn switch_controls(&self, slot: u64, group: u64) -> bool {
        self.switches
            .get(&slot)
            .is_some_and(|control| control.actions.iter().any(|(id, _)| *id == group))
    }

    pub(crate) fn switch_targets(
        &self,
    ) -> impl Iterator<Item = (u64, &crate::engine::interact::Interactable)> {
        self.switches
            .iter()
            .map(|(slot, switch)| (*slot, &switch.target))
    }

    pub(crate) fn states(&self) -> impl Iterator<Item = SharedLight> + '_ {
        self.groups.values().map(|group| group.state)
    }

    /// Read native light state, including changes to requested power while a
    /// circuit is off. Only the exact authored groups enter the shared ledger.
    pub(crate) fn observe(&mut self, world: &EntityWorld) -> Vec<SharedLight> {
        let groups_by_fixture: BTreeMap<_, _> = self
            .groups
            .values()
            .map(|group| (group.first_fixture, group.state.group))
            .collect();
        let mut states = BTreeMap::new();
        for (_, light) in world.components.lights.iter() {
            if light.switchable
                && let Some(id) = light
                    .fixture
                    .and_then(|fixture| groups_by_fixture.get(&fixture))
            {
                let _previous = states.insert(
                    *id,
                    SharedLight {
                        group: *id,
                        power: None,
                        requested: light.enabled,
                    },
                );
            }
        }
        for circuit in &world.circuit_power {
            if let Some(id) = circuit
                .members
                .first()
                .and_then(|handle| world.components.lights.get(*handle))
                .and_then(|light| light.fixture)
                .and_then(|fixture| groups_by_fixture.get(&fixture))
            {
                let _previous = states.insert(
                    *id,
                    SharedLight {
                        group: *id,
                        power: Some(circuit.power),
                        requested: circuit.requested,
                    },
                );
            }
        }
        states
            .into_values()
            .filter_map(|state| {
                let group = self.groups.get_mut(&state.group)?;
                if group.state == state || group.state.power.is_some() != state.power.is_some() {
                    return None;
                }
                group.state = state;
                Some(state)
            })
            .collect()
    }

    pub(crate) fn admits(&self, state: SharedLight) -> bool {
        self.groups
            .get(&state.group)
            .is_some_and(|group| group.state.power.is_some() == state.power.is_some())
    }

    /// Publish acknowledged fixture output and circuit state without dispatch.
    /// Guest-authored NPC and script side effects remain local.
    pub(crate) fn reconcile_replica(&self, world: &mut EntityWorld) {
        for circuit in &mut world.circuit_power {
            if let Some(group) = circuit
                .members
                .first()
                .and_then(|handle| world.components.lights.get(*handle))
                .and_then(|light| light.fixture)
                .and_then(|fixture| self.fixture_groups.get(&fixture))
                .and_then(|slot| self.groups.get(slot))
                && let Some(power) = group.state.power
            {
                circuit.power = power;
                circuit.requested = group.state.requested;
            }
        }
        for (_, light) in world.components.lights.iter_mut() {
            if light.switchable
                && let Some(group) = light
                    .fixture
                    .and_then(|fixture| self.fixture_groups.get(&fixture))
                    .and_then(|slot| self.groups.get(slot))
            {
                let enabled = group.state.power.is_none_or(|power| power == Power::On)
                    && group.state.requested;
                if light.enabled != enabled {
                    light.enabled = enabled;
                    light.dirty = true;
                }
            }
        }
    }

    pub(crate) fn toggle(&mut self, slot: u64) -> Vec<SharedLight> {
        let Some(control) = self.switches.get(&slot) else {
            return Vec::new();
        };
        let mut changed = BTreeMap::new();
        for (id, operation) in &control.actions {
            if let Some(group) = self.groups.get_mut(id) {
                match operation {
                    Operation::Power => {
                        if let Some(power) = group.state.power.as_mut() {
                            *power = power.change(&mut group.state.requested, None);
                        }
                    }
                    Operation::Request(on) => {
                        group.state.requested = on.unwrap_or(!group.state.requested);
                    }
                }
                let _previous = changed.insert(*id, group.state);
            }
        }
        changed.into_values().collect()
    }

    pub(crate) fn apply(&mut self, world: &mut EntityWorld, state: SharedLight) -> bool {
        let Some(group) = self.groups.get_mut(&state.group) else {
            return false;
        };
        if !apply_group(world, group, state) {
            return false;
        }
        group.state = state;
        true
    }
}

fn apply_group(world: &mut EntityWorld, group: &Group, state: SharedLight) -> bool {
    if state.power.is_some() != group.state.power.is_some() {
        return false;
    }
    let enabled = state.power.is_none_or(|power| power == Power::On) && state.requested;
    let names = &world.components.lights;
    if let Some(power) = state.power {
        let Some(circuit) = world.circuit_power.iter_mut().find(|candidate| {
            candidate.members.iter().any(|handle| {
                names
                    .get(*handle)
                    .is_some_and(|light| light.fixture == Some(group.first_fixture))
            })
        }) else {
            return false;
        };
        circuit.power = power;
        circuit.requested = state.requested;
    }
    let handles: Vec<_> = world
        .components
        .lights
        .iter()
        .filter_map(|(handle, light)| {
            (light.switchable
                && light
                    .fixture
                    .is_some_and(|fixture| group.fixtures.binary_search(&fixture).is_ok()))
            .then_some(handle)
        })
        .collect();
    for handle in handles {
        if let Some(light) = world.components.lights.get_mut(handle)
            && light.enabled != enabled
        {
            light.enabled = enabled;
            light.dirty = true;
        }
    }
    true
}

fn switch_actions(
    world: &EntityWorld,
    owner: EntityHandle,
    groups: &BTreeMap<EntityHandle, u64>,
) -> Option<Vec<(u64, Operation)>> {
    let mut actions = Vec::new();
    if let Some(circuit) = world
        .circuit_power
        .iter()
        .find(|circuit| circuit.switches.contains(&owner))
    {
        actions.push((
            *circuit
                .members
                .iter()
                .find_map(|member| groups.get(member))?,
            Operation::Power,
        ));
    }
    for binding in world
        .bindings_by_owner
        .get(&owner)
        .into_iter()
        .flatten()
        .filter_map(|index| world.bindings.get(*index))
    {
        if binding.on != EventKind::Interact {
            continue;
        }
        if binding.once
            || binding.cooldown_seconds > 0.0
            || !binding.when.is_empty()
            || binding.key.as_deref().is_some_and(|key| !key.is_empty())
        {
            return None;
        }
        for action in &binding.actions {
            let (target, enabled) = if let ActionDef::Toggle { target } = action {
                (target, None)
            } else if let ActionDef::SetLight { target, on } = action {
                (target, Some(*on))
            } else {
                return None;
            };
            let handle = target
                .as_deref()
                .map_or(Some(owner), |id| world.handle_of(id.trim()))?;
            actions.push((*groups.get(&handle)?, Operation::Request(enabled)));
        }
    }
    (!actions.is_empty()).then_some(actions)
}
