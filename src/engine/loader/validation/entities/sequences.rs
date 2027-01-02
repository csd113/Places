//! Sequence owners, timers and bounded zero-delay cycle detection.

use super::LevelIndex;
use super::actions::{ActionContext, ImplicitTarget, validate_action};
use super::bindings::authored_bindings;
use crate::engine::entities::sequences::{
    MAX_LEVEL_SEQUENCES, MAX_SEQUENCE_ANIMATION_TIMEOUT_S, MAX_SEQUENCE_STEPS, MAX_SEQUENCE_WAIT_S,
    SequenceDef, SequenceStepDef,
};
use crate::engine::level::{ActionDef, EventKindName, LevelDef};
use std::collections::HashMap;

/// Adds `owner` to `sequence`'s owner list when both are known.
///
/// Returns true when the list changed, so the fixpoint can stop early.
fn record_sequence_owner(
    owners: &mut HashMap<String, Vec<String>>,
    sequence: &str,
    owner: &str,
) -> bool {
    let sequence_id = sequence.trim();
    let Some(list) = owners.get_mut(sequence_id) else {
        return false; // an unknown sequence is a named error elsewhere
    };
    if list.iter().any(|existing| existing == owner) {
        return false;
    }
    list.push(owner.to_string());
    true
}

/// Every entity each sequence can run on, gathered from the authored
/// `start_sequence` sites.
///
/// A binding starts a sequence on its own record when the action omits the
/// target; a sequence step starts one on the sequence's own owner. The sites
/// form a bounded fixpoint, so a sequence that starts another with an omitted
/// target propagates its own owners.
pub fn collect_sequence_owners(level: &LevelDef) -> HashMap<String, Vec<String>> {
    let mut owners: HashMap<String, Vec<String>> = HashMap::new();
    for sequence in &level.sequences {
        let _owner_slots = owners.entry(sequence.id.trim().to_string()).or_default();
    }
    let mut deferred: Vec<(String, String)> = Vec::new();
    for record in authored_bindings(level) {
        for binding in record.bindings {
            for action in &binding.actions {
                if let ActionDef::StartSequence { sequence, target } = action {
                    match target.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
                        Some(target_id) => {
                            let _record_sequence_owner_status =
                                record_sequence_owner(&mut owners, sequence, target_id);
                        }
                        None => {
                            let _record_sequence_owner_status_2 =
                                record_sequence_owner(&mut owners, sequence, &record.id);
                        }
                    }
                }
            }
        }
    }
    for sequence in &level.sequences {
        let from = sequence.id.trim().to_string();
        for step in &sequence.steps {
            if let SequenceStepDef::Action {
                action:
                    ActionDef::StartSequence {
                        sequence: to,
                        target,
                    },
            } = step
            {
                match target.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
                    Some(target_id) => {
                        let _record_sequence_owner_status_3 =
                            record_sequence_owner(&mut owners, to, target_id);
                    }
                    None => {
                        deferred.push((from.clone(), to.trim().to_string()));
                    }
                }
            }
        }
    }
    let mut passes = 0usize;
    while !deferred.is_empty() && passes <= owners.len() {
        let mut changed = false;
        for (from, to) in &deferred {
            let source = owners.get(from).cloned().unwrap_or_default();
            for owner in source {
                changed |= record_sequence_owner(&mut owners, to, &owner);
            }
        }
        if !changed {
            break;
        }
        passes = passes.saturating_add(1);
    }
    owners
}

/// Authored sequences: bounded steps, finite and ranged delays, and every step
/// action resolvable against the sequence's owners.
///
/// A `wait_animation` step's clip is only checked to be a non-empty name: a
/// model's clip set is not known to the loader, so the step's `timeout` is the
/// runtime bound that keeps a missing clip from stranding the sequence.
#[expect(clippy::too_many_lines, reason = "one match arm per step kind")] // one match arm per step kind
pub(in crate::engine::loader::validation) fn validate_sequences(
    level: &LevelDef,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    if level.sequences.len() > MAX_LEVEL_SEQUENCES {
        return Err(format!(
            "Level contains too many sequences: {} (limit: {MAX_LEVEL_SEQUENCES})",
            level.sequences.len()
        ));
    }
    for (i, sequence) in level.sequences.iter().enumerate() {
        let id = sequence.id.trim();
        let context = format!("Sequence {i} (`{id}`)");
        if sequence.steps.is_empty() {
            return Err(format!("{context} declares no steps"));
        }
        if sequence.steps.len() > MAX_SEQUENCE_STEPS {
            return Err(format!(
                "{context} declares {} steps; the limit is {MAX_SEQUENCE_STEPS}",
                sequence.steps.len()
            ));
        }
        crate::engine::entities::cinematics::validate_cinematic(sequence)
            .map_err(|error| format!("{context}: {error}"))?;
        let owners: &[String] = index.sequence_owners.get(id).map_or(&[], Vec::as_slice);
        for (j, step) in sequence.steps.iter().enumerate() {
            let step_context = format!("{context} step {j} (`{}`)", step.kind());
            match step {
                SequenceStepDef::Camera {
                    motion,
                    aim,
                    seconds: _,
                } => {
                    for target in crate::engine::entities::cinematics::camera_targets(motion, aim) {
                        if let crate::engine::entities::cinematics::CameraTargetDef::Entity {
                            id: target_id,
                            offset: _,
                        } = target
                            && !index.entities.contains_key(target_id)
                        {
                            return Err(format!(
                                "{step_context}: unknown camera target `{target_id}`"
                            ));
                        }
                    }
                }
                SequenceStepDef::Action { action } => {
                    let action_context = ActionContext {
                        context: &step_context,
                        index: 0,
                        kind: action.kind(),
                    };
                    validate_action(
                        &action_context,
                        action,
                        &ImplicitTarget::Owners(owners),
                        index,
                    )?;
                }
                SequenceStepDef::Wait { seconds } => {
                    if !seconds.is_finite() || *seconds < 0.0 || *seconds > MAX_SEQUENCE_WAIT_S {
                        return Err(format!(
                            "{step_context} seconds ({seconds:?}) must be a finite number \
                             between 0 and {MAX_SEQUENCE_WAIT_S}"
                        ));
                    }
                }
                SequenceStepDef::Move { x, y, z, speed } => {
                    if !x.is_finite()
                        || !z.is_finite()
                        || y.is_some_and(|height| !height.is_finite())
                        || !speed.is_finite()
                        || *speed <= 0.0
                    {
                        return Err(format!(
                            "{step_context} position and speed must be finite, and speed \
                             positive"
                        ));
                    }
                }
                SequenceStepDef::Face { yaw_degrees } => {
                    if !yaw_degrees.is_finite() {
                        return Err(format!("{step_context} yaw must be a finite number"));
                    }
                }
                SequenceStepDef::WaitAnimation { clip, timeout } => {
                    if clip
                        .as_deref()
                        .is_some_and(|clip_name| clip_name.trim().is_empty())
                    {
                        return Err(format!(
                            "{step_context} clip must not be blank when specified"
                        ));
                    }
                    if !timeout.is_finite()
                        || *timeout < 0.0
                        || *timeout > MAX_SEQUENCE_ANIMATION_TIMEOUT_S
                    {
                        return Err(format!(
                            "{step_context} timeout ({timeout:?}) must be a finite number \
                             between 0 and {MAX_SEQUENCE_ANIMATION_TIMEOUT_S}"
                        ));
                    }
                }
                SequenceStepDef::Emit { key, on: _ } => {
                    if key
                        .as_deref()
                        .is_some_and(|key_name| key_name.trim().is_empty())
                    {
                        return Err(format!(
                            "{step_context} key must not be blank when specified"
                        ));
                    }
                }
                SequenceStepDef::SetState { name, value: _ } => {
                    let state_name = name.trim();
                    if state_name.is_empty() {
                        return Err(format!("{step_context} must name a non-empty state"));
                    }
                    for owner in owners {
                        if let Some(facts) = index.facts_of(owner)
                            && !facts.state_names.contains(state_name)
                            && !facts.is_timer
                            && !facts.is_volume
                        {
                            return Err(format!(
                                "{step_context} writes state `{state_name}` on `{owner}`, a {}, \
                                 which does not author it; a sequence state write may only \
                                 change a state its owner already authors",
                                facts.kind
                            ));
                        }
                    }
                }
                SequenceStepDef::Stop => {}
            }
        }
    }
    Ok(())
}

/// Authored timers: a positive, finite period.
pub(in crate::engine::loader::validation) fn validate_timers(
    level: &LevelDef,
) -> Result<(), String> {
    for (i, timer) in level.timers.iter().enumerate() {
        let id = timer.id.trim();
        let context = format!("Timer {i} (`{id}`)");
        if !timer.seconds.is_finite() || timer.seconds <= 0.0 {
            return Err(format!(
                "{context} seconds must be a finite positive number of seconds"
            ));
        }
    }
    Ok(())
}

/// Upper bound on the depth of the zero-delay cycle search.
///
/// A deeper chain is left to the runtime's chain budget rather than rejecting
/// a map the compiler cannot see whole.
const MAX_CYCLE_DEPTH: usize = 26;
/// Upper bound on the nodes one zero-delay cycle search may visit.
const MAX_CYCLE_VISITS: usize = 100_000;

/// One node of the zero-delay causality graph.
#[derive(Clone, PartialEq, Eq, Hash)]
enum CycleNode {
    /// One binding on one owner: its position in the record's list and the
    /// owner's instance id.
    Binding { owner: String, index: usize },
    /// An authored sequence.
    Sequence { id: String },
}

impl CycleNode {
    /// Diagnostic label naming the node.
    pub(super) fn label(&self) -> String {
        match self {
            Self::Binding { owner, index } => format!("binding {index} on `{owner}`"),
            Self::Sequence { id } => format!("sequence `{id}`"),
        }
    }
}

/// One binding node's cycle-relevant fields.
struct CycleBinding<'a> {
    /// Instance id the binding lives on.
    owner: String,
    /// Position of the binding in its record's list.
    index: usize,
    /// Event kind the binding listens for.
    on: EventKindName,
    /// True when the binding itself may re-enter; a `once`, a cooldown or a
    /// condition can stop a repetition, so the search does not traverse it.
    traversable: bool,
    /// The binding's actions, in order.
    actions: &'a [ActionDef],
}

/// True when a sequence can complete without a delayed step and therefore
/// emits `sequence_complete` in the same immediate chain.
fn sequence_completes_immediately(sequence: &SequenceDef) -> bool {
    for step in &sequence.steps {
        if step.is_delayed() {
            return false;
        }
        if matches!(step, SequenceStepDef::Stop) {
            return true;
        }
    }
    !sequence.looped
}

/// Rejects the obvious zero-delay cycles: a binding that starts a sequence
/// whose first steps (before any wait, move, face, animation wait or timer)
/// start a sequence again, or complete and re-enter the same binding.
///
/// The search is deliberately conservative: a binding with a `when` condition,
/// `once` or a cooldown is not traversed (each of those can stop the
/// repetition), `emit`, `start_timer` and automatic sequence completion are
/// treated as consuming time, and the walk is bounded by [`MAX_CYCLE_DEPTH`]
/// and [`MAX_CYCLE_VISITS`], so a chain the compiler cannot see whole is left
/// to the runtime's own chain budget instead of rejecting a legitimate map.
#[expect(clippy::too_many_lines, reason = "one linear graph construction pass")] // one linear graph construction pass
pub(in crate::engine::loader::validation) fn validate_zero_delay_cycles(
    level: &LevelDef,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    let sequence_by_id: HashMap<&str, &SequenceDef> = level
        .sequences
        .iter()
        .map(|sequence| (sequence.id.trim(), sequence))
        .collect();
    let records = authored_bindings(level);
    let mut infos: Vec<CycleBinding<'_>> = Vec::new();
    for record in &records {
        for (i, binding) in record.bindings.iter().enumerate() {
            infos.push(CycleBinding {
                owner: record.id.clone(),
                index: i,
                on: binding.on,
                traversable: !binding.once
                    && binding.cooldown_seconds <= 0.0
                    && binding.when.is_empty(),
                actions: &binding.actions,
            });
        }
    }
    let mut completion_bindings: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, info) in infos.iter().enumerate() {
        if info.on == EventKindName::SequenceComplete {
            completion_bindings
                .entry(info.owner.as_str())
                .or_default()
                .push(i);
        }
    }
    let mut edges: HashMap<CycleNode, Vec<CycleNode>> = HashMap::new();
    let mut order: Vec<CycleNode> = Vec::new();
    for info in &infos {
        let node = CycleNode::Binding {
            owner: info.owner.clone(),
            index: info.index,
        };
        order.push(node.clone());
        let mut out = Vec::new();
        if info.traversable {
            for action in info.actions {
                if let ActionDef::StartSequence {
                    sequence,
                    target: _,
                } = action
                {
                    let sequence_id = sequence.trim();
                    if sequence_by_id.contains_key(sequence_id) {
                        out.push(CycleNode::Sequence {
                            id: sequence_id.to_string(),
                        });
                    }
                }
            }
        }
        drop(edges.insert(node, out));
    }
    for sequence in &level.sequences {
        let id = sequence.id.trim();
        let node = CycleNode::Sequence { id: id.to_string() };
        order.push(node.clone());
        let mut out = Vec::new();
        for step in &sequence.steps {
            if step.is_delayed() || matches!(step, SequenceStepDef::Stop) {
                break;
            }
            if let SequenceStepDef::Action {
                action:
                    ActionDef::StartSequence {
                        sequence: to,
                        target: _,
                    },
            } = step
            {
                let destination_id = to.trim();
                if sequence_by_id.contains_key(destination_id) {
                    out.push(CycleNode::Sequence {
                        id: destination_id.to_string(),
                    });
                }
            }
        }
        if sequence_completes_immediately(sequence)
            && let Some(owners) = index.sequence_owners.get(id)
        {
            for owner in owners {
                if let Some(list) = completion_bindings.get(owner.as_str()) {
                    for binding_index in list {
                        if let Some(info) = infos.get(*binding_index)
                            && info.traversable
                        {
                            out.push(CycleNode::Binding {
                                owner: info.owner.clone(),
                                index: info.index,
                            });
                        }
                    }
                }
            }
        }
        drop(edges.insert(node, out));
    }
    let mut state: HashMap<CycleNode, u8> = HashMap::new();
    let mut visits = MAX_CYCLE_VISITS;
    for node in &order {
        if state.get(node).copied().unwrap_or(0) != 0 {
            continue;
        }
        let mut stack: Vec<CycleNode> = Vec::new();
        if let Some(cycle) = cycle_dfs(node, 0, &edges, &mut state, &mut stack, &mut visits) {
            let path = cycle
                .iter()
                .map(CycleNode::label)
                .collect::<Vec<String>>()
                .join(" -> ");
            return Err(format!(
                "Zero-delay cycle: {path}. Each edge runs without consuming a wait, timer \
                 or animation, so the chain would recurse without end; add a delayed step, \
                 a timer, a `once`, a cooldown or a `when` condition."
            ));
        }
    }
    Ok(())
}

/// Depth-first cycle search over the zero-delay graph.
///
/// White nodes are unvisited, grey nodes are on the current path and black
/// nodes are finished. A grey neighbour is a cycle; the path from its first
/// occurrence to the current node is returned. The search stops without a
/// verdict once the depth or visit budget runs out, so it never rejects a map
/// it could not see whole.
fn cycle_dfs(
    node: &CycleNode,
    depth: usize,
    edges: &HashMap<CycleNode, Vec<CycleNode>>,
    state: &mut HashMap<CycleNode, u8>,
    stack: &mut Vec<CycleNode>,
    visits: &mut usize,
) -> Option<Vec<CycleNode>> {
    if *visits == 0 || depth > MAX_CYCLE_DEPTH {
        return None;
    }
    *visits = visits.saturating_sub(1);
    let _previous_value = state.insert(node.clone(), 1);
    stack.push(node.clone());
    if let Some(neighbours) = edges.get(node) {
        for next in neighbours {
            match state.get(next).copied().unwrap_or(0) {
                1 => {
                    let position = stack.iter().position(|item| item == next).unwrap_or(0);
                    let mut cycle = stack.get(position..).unwrap_or_default().to_vec();
                    if let Some(first) = cycle.first().cloned() {
                        cycle.push(first);
                    }
                    return Some(cycle);
                }
                0 => {
                    if let Some(cycle) =
                        cycle_dfs(next, depth.saturating_add(1), edges, state, stack, visits)
                    {
                        return Some(cycle);
                    }
                }
                _ => {}
            }
        }
    }
    drop(stack.pop());
    let _previous_value_2 = state.insert(node.clone(), 2);
    None
}
