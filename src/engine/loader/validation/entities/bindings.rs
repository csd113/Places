//! Collect binding sources and check target capabilities, events and conditions.

use super::actions::{ImplicitTarget, validate_action_list};
use super::{EntityFacts, LevelIndex, validate_instance_ids};
use crate::engine::level::{
    ConditionDef, EventBindingDef, EventKindName, LevelDef, MAX_BINDINGS_PER_ENTITY,
};

/// One record's authored bindings and the label its diagnostics use.
pub(super) struct AuthoredBindings<'a> {
    /// Stable instance id the record's own actions act on (a spawn template id
    /// for template-born instances).
    pub(super) id: String,
    /// Authored record label, e.g. `Prop 3`.
    label: String,
    /// The bindings, in authored order.
    pub(super) bindings: &'a [EventBindingDef],
}

/// Every record that carries bindings, in authored order: props, doors,
/// fixtures, volumes, timers, spawn points and spawn templates. Effects are
/// validated separately because an effect id is optional and not part of the
/// instance namespace.
pub(super) fn authored_bindings(level: &LevelDef) -> Vec<AuthoredBindings<'_>> {
    let mut records = Vec::new();
    let prop_ids = level.prop_instance_ids();
    for (i, prop) in level.props.iter().enumerate() {
        if prop.bindings.is_empty() {
            continue;
        }
        if let Some(id) = prop_ids.get(i) {
            records.push(AuthoredBindings {
                id: id.clone(),
                label: format!("Prop {i}"),
                bindings: &prop.bindings,
            });
        }
    }
    let light_ids = level.light_instance_ids();
    for (i, fixture) in level.ceiling_lights.iter().enumerate() {
        if fixture.bindings.is_empty() {
            continue;
        }
        if let Some(id) = light_ids.get(i) {
            records.push(AuthoredBindings {
                id: id.clone(),
                label: format!("Ceiling light {i}"),
                bindings: &fixture.bindings,
            });
        }
    }
    let door_ids = level.door_instance_ids();
    for (i, door) in level.doors.iter().enumerate() {
        if door.bindings.is_empty() {
            continue;
        }
        if let Some(id) = door_ids.get(i) {
            records.push(AuthoredBindings {
                id: id.clone(),
                label: format!("Door {i}"),
                bindings: &door.bindings,
            });
        }
    }
    let volume_ids = level.volume_instance_ids();
    for (i, volume) in level.volumes.iter().enumerate() {
        if volume.bindings.is_empty() {
            continue;
        }
        if let Some(id) = volume_ids.get(i) {
            records.push(AuthoredBindings {
                id: id.clone(),
                label: format!("Trigger volume {i}"),
                bindings: &volume.bindings,
            });
        }
    }
    for node in &level.logic_nodes {
        records.push(AuthoredBindings {
            id: node.id.clone(),
            label: format!("Logic node `{}`", node.id),
            bindings: &node.bindings,
        });
    }
    for (i, timer) in level.timers.iter().enumerate() {
        if timer.bindings.is_empty() {
            continue;
        }
        records.push(AuthoredBindings {
            id: timer.id.trim().to_string(),
            label: format!("Timer {i}"),
            bindings: &timer.bindings,
        });
    }
    for (i, point) in level.spawn_points.iter().enumerate() {
        if point.bindings.is_empty() {
            continue;
        }
        records.push(AuthoredBindings {
            id: point.id.trim().to_string(),
            label: format!("Spawn point {i}"),
            bindings: &point.bindings,
        });
    }
    for (i, template) in level.spawn_templates.iter().enumerate() {
        if template.bindings.is_empty() {
            continue;
        }
        records.push(AuthoredBindings {
            id: template.id.trim().to_string(),
            label: format!("Spawn template {i}"),
            bindings: &template.bindings,
        });
    }
    for (i, emitter) in level.sound_emitters.iter().enumerate() {
        if !emitter.bindings.is_empty() {
            records.push(AuthoredBindings {
                id: emitter.id.trim().to_string(),
                label: format!("Sound emitter {i}"),
                bindings: &emitter.bindings,
            });
        }
    }
    records
}

/// Capability filters for explicit targets. The same validated instance
/// namespace drives the chooser and admission, including implicit IDs.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BindingRole {
    Any,
    Door,
    Switch,
    Light,
    Sound,
    Timer,
    Node,
    Volume,
    Interaction,
    Label,
    State,
    Animation,
    Agent,
    Carry,
    Template,
    Material,
    Pins,
}

pub struct BindingTarget {
    roles: Vec<BindingRole>,
    pub(crate) states: Vec<String>,
}

impl BindingTarget {
    pub(crate) fn allows(&self, role: BindingRole) -> bool {
        self.roles.contains(&role)
    }
}

pub fn binding_targets(
    level: &LevelDef,
) -> Result<std::collections::BTreeMap<String, BindingTarget>, String> {
    let index = validate_instance_ids(level)?;
    // Match facts_of when a template and a live object share an identifier.
    // BTreeMap collection keeps the last value for a duplicate key.
    Ok(index
        .spawn_templates
        .into_iter()
        .chain(index.entities)
        .map(|(id, facts)| {
            use BindingRole as Role;
            let light = facts.light_capable() && facts.light_switchable;
            let roles = [
                (Role::Any, true),
                (Role::Door, facts.is_door),
                (Role::Light, light),
                (Role::Switch, light || facts.is_door),
                (Role::Sound, facts.has_audio),
                (Role::Timer, facts.is_timer),
                (Role::Node, facts.logic.is_some()),
                (Role::Volume, facts.is_volume),
                (
                    Role::Interaction,
                    facts.has_interactable && facts.interactable_enabled,
                ),
                (Role::Label, facts.is_prop && facts.has_interactable),
                (
                    Role::State,
                    facts.logic.is_none()
                        && (!facts.state_names.is_empty() || facts.is_timer || facts.is_volume),
                ),
                (Role::Animation, facts.has_animation),
                (Role::Agent, facts.has_ai),
                (Role::Carry, facts.has_carry),
                (Role::Template, facts.is_spawn_template),
                (
                    Role::Material,
                    facts.is_spawn_template && facts.has_material,
                ),
                (Role::Pins, facts.state_names.contains("miniatures")),
            ]
            .into_iter()
            .filter_map(|(role, enabled)| enabled.then_some(role))
            .collect();
            let mut states: Vec<_> = facts.state_names.into_iter().map(str::to_owned).collect();
            states.sort_unstable();
            (id, BindingTarget { roles, states })
        })
        .collect())
}

/// Every authored binding, on every record that carries one.
pub(in crate::engine::loader::validation) fn validate_bindings(
    level: &LevelDef,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    for record in authored_bindings(level) {
        let Some(facts) = index.facts_of(&record.id) else {
            continue;
        };
        let context = format!("{} (`{}`)", record.label, record.id);
        validate_entity_bindings(&context, &record.id, record.bindings, facts, index)?;
    }
    for (i, effect) in level.effects.iter().enumerate() {
        if effect.bindings.is_empty() {
            continue;
        }
        let facts = EntityFacts::of("effect");
        let label = effect
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map_or_else(
                || format!("Effect {i}"),
                |id| format!("Effect {i} (`{id}`)"),
            );
        validate_entity_bindings(&label, "the effect", &effect.bindings, &facts, index)?;
    }
    Ok(())
}

/// One record's bindings: bounded, and every one can actually fire on it.
fn validate_entity_bindings(
    context: &str,
    actor: &str,
    bindings: &[EventBindingDef],
    facts: &EntityFacts<'_>,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    if bindings.len() > MAX_BINDINGS_PER_ENTITY {
        return Err(format!(
            "{context} declares {} bindings; the limit is {MAX_BINDINGS_PER_ENTITY}",
            bindings.len()
        ));
    }
    for (i, binding) in bindings.iter().enumerate() {
        if let Some(id) = binding.id.as_deref()
            && id.trim().is_empty()
        {
            return Err(format!(
                "{context} binding {i} id must not be blank when specified"
            ));
        }
        let binding_context = binding
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map_or_else(
                || format!("{context} binding {i}"),
                |id| format!("{context} binding {i} (`{id}`)"),
            );
        if !binding.cooldown_seconds.is_finite() || binding.cooldown_seconds < 0.0 {
            return Err(format!(
                "{binding_context} cooldown_seconds must be a finite number that is not \
                 negative (found {:?})",
                binding.cooldown_seconds
            ));
        }
        match binding.on {
            EventKindName::EnterVolume | EventKindName::ExitVolume | EventKindName::DwellVolume => {
                if !facts.is_volume {
                    return Err(format!(
                        "{binding_context} listens for `{}`, but {context} is not an \
                         authored trigger volume",
                        binding.on.name()
                    ));
                }
            }
            EventKindName::AnimationComplete => {
                if !facts.has_animation {
                    return Err(format!(
                        "{binding_context} listens for `animation_complete`, but {context} \
                         has no `animation` component"
                    ));
                }
            }
            EventKindName::Interact => {
                if !facts.has_interactable || !facts.interactable_enabled {
                    return Err(format!(
                        "{binding_context} listens for `interact`, but {context} has no \
                         enabled `interactable` component; a disabled interactable can \
                         never emit the event"
                    ));
                }
            }
            // A `timer` event may come from an authored timer *or* from a
            // sequence's `emit` step, which uses the same vocabulary as one
            // generic cue channel; any record may listen for it. The same
            // holds for the remaining kinds, which an `emit` step can publish.
            EventKindName::Timer
            | EventKindName::ObjectState
            | EventKindName::SequenceComplete
            | EventKindName::Spawn
            | EventKindName::AiState
            | EventKindName::Caught => {}
        }
        validate_conditions(&binding_context, &binding.when, index)?;
        validate_action_list(
            &binding_context,
            &binding.actions,
            &ImplicitTarget::Actor(actor, facts),
            index,
        )?;
    }
    Ok(())
}

/// Every condition in one binding: resolvable, and of the right kind.
fn validate_conditions(
    context: &str,
    conditions: &[ConditionDef],
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    for (i, condition) in conditions.iter().enumerate() {
        let condition_context = format!("{context} condition {i} (`{}`)", condition.kind());
        let target = condition.target().trim();
        if target.is_empty() {
            return Err(format!("{condition_context} target must not be blank"));
        }
        let Some(facts) = index.entities.get(target) else {
            return Err(format!(
                "{condition_context} targets unknown entity `{target}`"
            ));
        };
        match condition {
            ConditionDef::State {
                name,
                target: _,
                equals: _,
            } => {
                let state_name = name.trim();
                if state_name.is_empty() {
                    return Err(format!("{condition_context} names no state"));
                }
                if !facts.state_names.contains(state_name) {
                    return Err(format!(
                        "{condition_context} reads state `{state_name}` on `{target}`, which does \
                         not author that state"
                    ));
                }
            }
            ConditionDef::Locked { target: _ }
            | ConditionDef::Unlocked { target: _ }
            | ConditionDef::DoorOpen { target: _ }
            | ConditionDef::DoorClosed { target: _ } => {
                if !facts.is_door {
                    return Err(format!(
                        "{condition_context} targets `{target}`, a {}; locked/unlocked and \
                         door state conditions need a door",
                        facts.kind
                    ));
                }
            }
            ConditionDef::SequenceRunning { target: _ }
            | ConditionDef::SequenceIdle { target: _ }
            | ConditionDef::Enabled { target: _ }
            | ConditionDef::Disabled { target: _ } => {}
        }
    }
    Ok(())
}
