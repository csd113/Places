//! Circuit power gates live light requests, including scripted flicker.
use super::{ActionDef, EntityHandle, EntityWorld, EventKind, LevelDef};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Power {
    InitiallyOff,
    On,
    Off,
}

impl Power {
    pub(super) const fn change(self, requested: &mut bool, set: Option<bool>) -> Self {
        match (set, self) {
            (None | Some(true), Self::InitiallyOff) => {
                *requested = true;
                Self::On
            }
            (Some(true), Self::Off | Self::On) | (None, Self::Off) => Self::On,
            (Some(false), _) | (None, Self::On) => Self::Off,
        }
    }
}

pub(super) struct CircuitPower {
    pub members: Vec<EntityHandle>,
    pub switches: Vec<EntityHandle>,
    pub power: Power,
    pub requested: bool,
    pub authored: bool,
    panel_owned: bool,
}

impl EntityWorld {
    /// A physical wall switch retains its press feedback when wired to a
    /// script, physics reset or another action independent of room lighting.
    pub(crate) fn is_wall_switch(&self, index: usize) -> bool {
        self.interactables
            .get(index)
            .and_then(|item| self.handle_of(&item.id))
            .and_then(|handle| self.components.renderables.get(handle))
            .is_some_and(|prop| {
                matches!(
                    prop.model.as_str(),
                    "home:wall_switch"
                        | "collection:fountain_switch_blue"
                        | "collection:fountain_switch_white"
                        | "collection:fountain_switch_lime"
                )
            })
    }

    /// A native circuit control or an authored Interact binding that directly
    /// controls a switchable light. A cabinet door is separate from its lever.
    #[must_use]
    pub(crate) fn is_light_switch_interaction(&self, index: usize) -> bool {
        let Some(item) = self.interactables.get(index) else {
            return false;
        };
        if !item.enabled
            || item.door_index.is_some()
            || item.leaf_range.is_some()
            || item.id.starts_with("@elevator:")
        {
            return false;
        }
        let Some(owner) = self.handle_of(&item.id) else {
            return false;
        };
        self.circuit_power
            .iter()
            .any(|circuit| circuit.switches.contains(&owner))
            || self.bindings_by_owner.get(&owner).is_some_and(|bindings| {
                bindings
                    .iter()
                    .filter_map(|binding_index| self.bindings.get(*binding_index))
                    .filter(|binding| {
                        binding.on == EventKind::Interact
                            && binding.key.as_deref().is_none_or(str::is_empty)
                    })
                    .flat_map(|binding| &binding.actions)
                    .any(|action| self.action_controls_light(owner, action))
            })
    }

    fn action_controls_light(&self, owner: EntityHandle, action: &ActionDef) -> bool {
        let (ActionDef::Toggle { target } | ActionDef::SetLight { target, on: _ }) = action else {
            return false;
        };
        target
            .as_deref()
            .map_or(Some(owner), |id| self.handle_of(id.trim()))
            .is_some_and(|light_handle| {
                self.components
                    .lights
                    .get(light_handle)
                    .is_some_and(|light| light.switchable)
                    && !self.panel_owns_light(light_handle)
            })
    }

    pub(super) fn reset_circuit_power(&mut self) {
        for circuit in &mut self.circuit_power {
            circuit.power = if circuit.authored {
                Power::On
            } else {
                Power::InitiallyOff
            };
            circuit.requested = circuit.authored;
        }
    }

    pub(super) fn resolve_circuit_power(
        &mut self,
        level: &LevelDef,
        circuits: &std::collections::BTreeMap<&str, Vec<EntityHandle>>,
    ) {
        self.circuit_power.clear();
        let ids = level.prop_instance_ids();
        for (name, members) in circuits {
            let switches: Vec<_> = level
                .props
                .iter()
                .enumerate()
                .filter(|(_, prop)| prop.light_switch.as_deref() == Some(*name))
                .filter_map(|(index, _)| ids.get(index).and_then(|id| self.handle_of(id)))
                .collect();
            if switches.is_empty() {
                continue;
            }
            let authored = members
                .first()
                .and_then(|handle| self.components.lights.get(*handle))
                .is_some_and(|light| light.enabled);
            self.circuit_power.push(CircuitPower {
                members: members.clone(),
                switches,
                power: if authored {
                    Power::On
                } else {
                    Power::InitiallyOff
                },
                requested: authored,
                authored,
                panel_owned: crate::engine::electrical_panel::owns_circuit(level, Some(name)),
            });
        }
    }

    pub(super) fn panel_owns_light(&self, handle: EntityHandle) -> bool {
        self.circuit_power
            .iter()
            .any(|circuit| circuit.panel_owned && circuit.members.contains(&handle))
    }

    pub(super) fn request_circuit_light(&mut self, handle: EntityHandle, on: bool) -> bool {
        let Some(circuit) = self
            .circuit_power
            .iter_mut()
            .find(|circuit| circuit.members.contains(&handle))
        else {
            return on;
        };
        circuit.requested = on;
        matches!(circuit.power, Power::On) && on
    }

    pub(super) fn interact_circuit_power(
        &mut self,
        handle: EntityHandle,
        set: Option<bool>,
    ) -> bool {
        let Some(circuit) = self
            .circuit_power
            .iter_mut()
            .find(|circuit| circuit.switches.contains(&handle))
        else {
            return false;
        };
        circuit.power = circuit.power.change(&mut circuit.requested, set);
        let on = matches!(circuit.power, Power::On) && circuit.requested;
        let members = circuit.members.clone();
        for member in members {
            let _changed = self.set_single_light(member, on, 0);
        }
        true
    }
}
