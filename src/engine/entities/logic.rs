//! Finite, map-owned logic. Inputs arrive as ordinary actions and each output
//! is an object-state event on the same bounded FIFO as any other binding.

use serde::{Deserialize, Serialize};

use super::{EntityHandle, EntityId, EntityWorld, EventKind, ObjectState, StateValue};
use crate::engine::level::{ActionDef, EventBindingDef, LevelDef, SpawnDef};

pub(crate) const MAX_LOGIC_NODES: usize = 256;
pub(crate) const CAPABILITY: &str = "event-logic-v1";

/// Named exits can be nested in any event binding or a sequence step.
pub(crate) fn linked_exits(level: &LevelDef) -> impl Iterator<Item = &Destination> {
    level
        .all_bindings()
        .into_iter()
        .flatten()
        .flat_map(|binding| &binding.actions)
        .chain(
            level
                .sequences
                .iter()
                .flat_map(|sequence| &sequence.steps)
                .flat_map(super::sequences::SequenceStepDef::actions),
        )
        .filter_map(|action| {
            if let ActionDef::ChangeLevel {
                level:
                    destination @ Destination::Marker {
                        id: _,
                        marker: _,
                        flags: _,
                    },
            } = action
            {
                Some(destination)
            } else {
                None
            }
        })
}

/// Members without the new semantics keep their existing package contract.
pub(crate) fn required(level: &LevelDef) -> bool {
    use crate::engine::level::{EventKindName, TriggerFilterDef};
    !level.logic_nodes.is_empty()
        || !level.arrivals.is_empty()
        || level.volumes.iter().any(|volume| {
            matches!(
                volume.filter,
                TriggerFilterDef::Npc | TriggerFilterDef::Carryable
            ) || volume
                .bindings
                .iter()
                .any(|binding| binding.on == EventKindName::DwellVolume)
        })
        || level
            .props
            .iter()
            .any(|prop| prop.model == super::volumes::PRESSURE_PLATE)
        || (!level.transitions.is_empty() && linked_exits(level).next().is_some())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogicNodeDef {
    pub id: String,
    #[serde(flatten)]
    pub kind: LogicKind,
    #[serde(default)]
    pub bindings: Vec<EventBindingDef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LogicKind {
    All,
    Any,
    Delay { seconds: f32 },
    Counter { threshold: u16 },
    Latch,
    Reset,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Input {
    On,
    Off,
    BOn,
    BOff,
    Reset,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArrivalDef {
    pub id: String,
    #[serde(flatten)]
    pub spawn: SpawnDef,
}

/// Existing `change_level` actions retain their string destination verbatim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Destination {
    Spawn(String),
    Marker {
        id: String,
        marker: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        flags: Vec<String>,
    },
}

impl From<&str> for Destination {
    fn from(id: &str) -> Self {
        Self::Spawn(id.into())
    }
}

impl Destination {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::Spawn(id)
            | Self::Marker {
                id,
                marker: _,
                flags: _,
            } => id,
        }
    }
}

/// Only these named latch values travel. Neither an entity handle nor a
/// reference to the departing level survives the switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkedArrival {
    pub level: String,
    pub marker: String,
    pub flags: Vec<(String, bool)>,
}

fn high(state: &ObjectState, key: &str) -> bool {
    state
        .get(key)
        .and_then(StateValue::as_bool)
        .unwrap_or(false)
}

fn increment(state: &mut ObjectState, limit: i64) -> i64 {
    let value = state
        .get("count")
        .and_then(StateValue::as_int)
        .unwrap_or(0)
        .saturating_add(1)
        .min(limit);
    let _changed = state.set("count", StateValue::Int(value));
    value
}

impl EntityWorld {
    /// Current values and connection eligibility for the editor and native
    /// diagnostics. Reading this view never consumes events or advances time.
    pub(crate) fn logic_readout(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for (&handle, kind) in &self.logic {
            let Some(id) = self.id_of(handle) else {
                continue;
            };
            let Some(state) = self.components.states.get(handle) else {
                continue;
            };
            let active = if high(state, "active") { "ON" } else { "off" };
            let a = u8::from(high(state, "a"));
            let b = u8::from(high(state, "b"));
            let count = state
                .get("count")
                .and_then(StateValue::as_int)
                .unwrap_or_default();
            let detail = match kind {
                LogicKind::All | LogicKind::Any => format!("{kind:?}  A {a}  B {b}"),
                LogicKind::Delay { seconds } => {
                    let remaining = self
                        .timers
                        .get(id)
                        .filter(|timer| timer.running)
                        .map_or(0.0, |timer| timer.remaining);
                    format!("Delay  {remaining:.2} / {seconds}s")
                }
                LogicKind::Latch => format!("Latch  A {a}"),
                LogicKind::Counter { threshold } => format!("Counter  {count}/{threshold}"),
                LogicKind::Reset => format!("Reset  {count} pulses"),
            };
            lines.push(format!("{id}  {active}  {detail}"));
        }
        lines.sort_unstable();
        for binding in &self.bindings {
            let Some(owner) = self.id_of(binding.owner) else {
                continue;
            };
            let volume = self.components.volumes.get(binding.owner);
            let logic = self.logic.contains_key(&binding.owner);
            let event = if logic {
                binding.key.as_deref().unwrap_or("state")
            } else {
                binding
                    .on
                    .name()
                    .strip_suffix("_volume")
                    .unwrap_or_else(|| binding.on.name())
            };
            let status = if binding.once && binding.fired {
                "spent"
            } else if binding.cooldown_remaining > 0.0 {
                "cooldown"
            } else if !binding.when.iter().all(|check| self.condition_holds(check)) {
                "blocked"
            } else if !binding.fired {
                "waiting"
            } else if let Some(sensor) = volume {
                if sensor.inside { "inside" } else { "outside" }
            } else if logic && let Some(state) = self.components.states.get(binding.owner) {
                if high(state, "active") == (event == "on") {
                    "live"
                } else {
                    "idle"
                }
            } else {
                "fired"
            };
            for action in &binding.actions {
                if !logic
                    && volume.is_none()
                    && !matches!(
                        action,
                        ActionDef::Signal {
                            target: _,
                            input: _
                        } | ActionDef::ChangeLevel {
                            level: Destination::Marker {
                                id: _,
                                marker: _,
                                flags: _
                            }
                        }
                    )
                {
                    continue;
                }
                let target = action.target().unwrap_or(owner);
                let label = if let ActionDef::Signal { input, target: _ } = action {
                    format!("{target}.{input:?}")
                } else if let ActionDef::SetLight { on, target: _ } = action {
                    format!("{target}.{}", if *on { "on" } else { "off" })
                } else if let ActionDef::ChangeLevel { level } = action {
                    format!("exit {}", level.id())
                } else {
                    format!("{target}.{}", action.kind())
                };
                lines.push(format!("[{status}] {owner}.{event} > {label}"));
            }
        }
        lines
    }

    pub(super) fn resolve_logic(&mut self, level: &LevelDef) {
        self.logic.clear();
        for node in &level.logic_nodes {
            let handle = self.store.insert();
            let _previous = self.names.insert(EntityId::new(node.id.as_str()), handle);
            let _kind = self.logic.insert(handle, node.kind);
            let mut state = ObjectState::default();
            for key in ["a", "b", "active"] {
                let _added = state.set(key, StateValue::Bool(false));
            }
            let _count = state.set("count", StateValue::Int(0));
            drop(self.components.states.insert(handle, state));
            self.resolve_bindings_for(handle, &node.bindings);
        }
    }

    pub(super) fn signal(
        &mut self,
        id: &str,
        input: Input,
        actor: Option<EntityHandle>,
        depth: u8,
    ) -> bool {
        let Some(handle) = self.handle_of(id) else {
            return false;
        };
        let Some(&kind) = self.logic.get(&handle) else {
            return false;
        };
        let Some(state) = self.components.states.get_mut(handle) else {
            return false;
        };
        let on = matches!(input, Input::On | Input::BOn);
        match input {
            Input::On | Input::Off => {
                let _changed = state.set("a", StateValue::Bool(on));
            }
            Input::BOn | Input::BOff => {
                let _changed = state.set("b", StateValue::Bool(on));
            }
            Input::Reset => {
                let _a = state.set("a", StateValue::Bool(false));
                let _b = state.set("b", StateValue::Bool(false));
                let _n = state.set("count", StateValue::Int(0));
            }
        }
        let active = match kind {
            LogicKind::All => high(state, "a") && high(state, "b"),
            LogicKind::Any => high(state, "a") || high(state, "b"),
            LogicKind::Latch => input != Input::Reset && (on || high(state, "active")),
            LogicKind::Counter { threshold } => {
                let limit = i64::from(threshold);
                if on {
                    increment(state, limit) >= limit
                } else {
                    input != Input::Reset && high(state, "active")
                }
            }
            LogicKind::Delay { seconds: _ } => {
                if on {
                    return high(state, "active") || self.timers.start(id, None, None);
                }
                let _stopped = self.timers.stop(id);
                false
            }
            LogicKind::Reset => {
                if on {
                    let _pulses = increment(state, i64::MAX);
                }
                on
            }
        };
        let changed = state.set("active", StateValue::Bool(active));
        if changed || (kind == LogicKind::Reset && on) {
            let key = if active { "on" } else { "off" };
            let _queued = self.emit_depth(EventKind::ObjectState, handle, key, actor, depth);
        }
        true
    }

    pub(super) fn finish_delay(&mut self, handle: EntityHandle) -> bool {
        if !matches!(
            self.logic.get(&handle),
            Some(LogicKind::Delay { seconds: _ })
        ) {
            return false;
        }
        if let Some(state) = self.components.states.get_mut(handle)
            && high(state, "a")
            && state.set("active", StateValue::Bool(true))
        {
            let _queued = self.emit_terminal(EventKind::ObjectState, handle, "on", None);
        }
        true
    }

    /// The stable authored handle order is the same on both ends of a
    /// validated member. Only these bits are needed for a guest's local exit.
    pub(crate) fn latch_values(&self) -> Vec<bool> {
        self.logic
            .iter()
            .filter(|(_, kind)| **kind == LogicKind::Latch)
            .map(|(handle, _)| {
                self.components
                    .states
                    .get(*handle)
                    .is_some_and(|state| high(state, "active"))
            })
            .collect()
    }

    pub(crate) fn accepts_latches(&self, values: &[bool]) -> bool {
        self.logic
            .values()
            .filter(|kind| **kind == LogicKind::Latch)
            .count()
            == values.len()
    }

    /// Copy the host's already evaluated outputs without re-firing their bindings.
    pub(crate) fn restore_replica_latches(&mut self, values: &[bool]) {
        let latches = self
            .logic
            .iter()
            .filter(|(_, kind)| **kind == LogicKind::Latch);
        for ((&handle, _), &value) in latches.zip(values) {
            if let Some(state) = self.components.states.get_mut(handle) {
                let _changed = state.set("active", StateValue::Bool(value));
            }
        }
    }

    pub(super) fn destination(&self, destination: &Destination) -> Option<super::LevelTransition> {
        if !self.permits_transition(destination.id()) {
            return None;
        }
        match destination {
            Destination::Spawn(id) => Some(super::LevelTransition::Script(id.clone())),
            Destination::Marker { id, marker, flags } => {
                let mut selected = Vec::with_capacity(flags.len());
                for flag in flags {
                    let handle = self.handle_of(flag)?;
                    if self.logic.get(&handle) != Some(&LogicKind::Latch) {
                        return None;
                    }
                    selected.push((
                        flag.clone(),
                        high(self.components.states.get(handle)?, "active"),
                    ));
                }
                Some(super::LevelTransition::Linked(LinkedArrival {
                    level: id.clone(),
                    marker: marker.clone(),
                    flags: selected,
                }))
            }
        }
    }

    /// Only called on an uncommitted, newly constructed destination.
    pub(crate) fn apply_arrival_flags(&mut self, arrival: &LinkedArrival) -> Result<(), String> {
        for (id, _) in &arrival.flags {
            if self
                .handle_of(id)
                .and_then(|handle| self.logic.get(&handle))
                != Some(&LogicKind::Latch)
            {
                return Err(format!("Missing latch '{id}' in '{}'", arrival.level));
            }
        }
        for (id, value) in &arrival.flags {
            let input = if *value { Input::On } else { Input::Reset };
            if !self.signal(id, input, None, 0) {
                return Err(format!("Could not transfer flag '{id}'"));
            }
        }
        Ok(())
    }
}
