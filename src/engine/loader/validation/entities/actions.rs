//! Validate typed actions against explicit targets or all possible implicit owners.

use super::{EntityFacts, LevelIndex, validate_destination};
use crate::engine::entities::logic::{Input, LogicKind};
use crate::engine::level::{ActionDef, MAX_ACTIONS_PER_SOURCE};

/// The implicit target an action acts on when it omits `target`.
pub(super) enum ImplicitTarget<'a> {
    /// A binding's own record; a spawn template binding passes the template's
    /// component facts, which are the facts its instances are born with.
    Actor(&'a str, &'a EntityFacts<'a>),
    /// Every entity a sequence step can run on, discovered statically; empty
    /// when no `start_sequence` names the sequence on an authored entity.
    Owners(&'a [String]),
}

/// One action's diagnostic identity: where it was authored and which action it
/// is.
pub(super) struct ActionContext<'a> {
    /// Owning record context, e.g. ``Prop 3 (`switch`) binding 0``.
    pub(super) context: &'a str,
    /// Position of the action in its binding or step list.
    pub(super) index: usize,
    /// Serialized action tag, e.g. `open`.
    pub(super) kind: &'a str,
}

/// The `context` action `index` (`kind`) prefix every action error starts with.
fn action_context_label(action_context: &ActionContext<'_>) -> String {
    format!(
        "{} action {} (`{}`)",
        action_context.context, action_context.index, action_context.kind
    )
}

/// One source's action list: bounded, non-empty and composed only of
/// implemented actions with resolvable, capability-compatible targets.
pub(super) fn validate_action_list(
    context: &str,
    actions: &[ActionDef],
    implicit: &ImplicitTarget<'_>,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    if actions.is_empty() {
        return Err(format!("{context} must declare at least one action"));
    }
    if actions.len() > MAX_ACTIONS_PER_SOURCE {
        return Err(format!(
            "{context} declares {} actions; the limit is {MAX_ACTIONS_PER_SOURCE}",
            actions.len()
        ));
    }
    for (i, action) in actions.iter().enumerate() {
        let action_context = ActionContext {
            context,
            index: i,
            kind: action.kind(),
        };
        validate_action(&action_context, action, implicit, index)?;
    }
    Ok(())
}

/// One action: every target resolves and the action fits the target's
/// capabilities.
#[expect(clippy::too_many_lines, reason = "one match arm per action kind")] // one match arm per action kind
pub(super) fn validate_action(
    action_context: &ActionContext<'_>,
    action: &ActionDef,
    implicit: &ImplicitTarget<'_>,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    match action {
        ActionDef::Health {
            target,
            action: change,
        } => {
            change.validate().map_err(|error| error.to_string())?;
            if let crate::engine::health::HealthTarget::Entity { id } = target {
                for_each_action_target(action_context, Some(id), implicit, index, |_, _| Ok(()))?;
            }
        }
        ActionDef::RunScript { script, handler } => {
            script.require_role("scripts", "luau")?;
            crate::engine::scripting::validate_handler(handler)?;
        }
        ActionDef::ChangeLevel { level } => {
            validate_destination(index, level)?;
        }
        ActionDef::Signal { target, input } => {
            let kind = index
                .entities
                .get(target)
                .and_then(|facts| facts.logic)
                .ok_or_else(|| format!("Unknown logic node '{target}'"))?;
            if matches!(input, Input::BOn | Input::BOff)
                && !matches!(kind, LogicKind::All | LogicKind::Any)
            {
                return Err(format!("Only All and Any have a B input ('{target}')"));
            }
        }
        ActionDef::ShowMessage { title, lines } => {
            crate::engine::level::validate_message(title, lines)?;
        }
        ActionDef::ShowConversation {
            actors: [speaker, companion],
            title,
            line,
        } => {
            crate::engine::level::validate_message(title, std::slice::from_ref(line))?;
            if speaker == companion {
                return Err("Conversation needs two distinct AI bodies".into());
            }
            for id in [speaker, companion] {
                check_action_target(
                    action_context,
                    Some(id),
                    implicit,
                    index,
                    "an AI body",
                    |facts| facts.has_ai,
                )?;
            }
        }
        ActionDef::HandoffItem { target }
        | ActionDef::ReleaseItem { target }
        | ActionDef::RetireHidden { target } => {
            check_action_target(
                action_context,
                Some(target),
                implicit,
                index,
                "an authored carry contract",
                |facts| facts.has_carry,
            )?;
        }
        ActionDef::AiSenses { target, rules } => {
            if rules.len() > 16
                || !rules
                    .iter()
                    .all(crate::engine::ai::authoring::SenseRule::is_valid)
            {
                return Err("Invalid bounded AI sense rules".into());
            }
            check_action_target(
                action_context,
                Some(target),
                implicit,
                index,
                "an AI body",
                |facts| facts.has_ai,
            )?;
        }
        ActionDef::AiPause {
            target,
            key,
            paused: _,
        } => {
            if !crate::engine::ai::authoring::name_valid(key) {
                return Err("Invalid bounded AI task key".into());
            }
            check_action_target(
                action_context,
                Some(target),
                implicit,
                index,
                "an AI body",
                |facts| facts.has_ai,
            )?;
        }
        ActionDef::AiTask {
            target,
            key,
            request,
        } => {
            if !crate::engine::ai::authoring::name_valid(key)
                || request
                    .as_deref()
                    .is_some_and(|r| r.key != *key || !r.is_valid())
            {
                return Err("Invalid bounded AI task".into());
            }
            check_action_target(
                action_context,
                Some(target),
                implicit,
                index,
                "an AI body",
                |facts| facts.has_ai,
            )?;
        }
        ActionDef::Navigate {
            target,
            position,
            speed_mps,
        } => {
            if speed_mps.is_some_and(|speed| !speed.is_finite() || !(0.05..=8.0).contains(&speed)) {
                return Err("Navigation speed must be finite within 0.05..=8 m/s".into());
            }
            if position
                .iter()
                .any(|value| !value.is_finite() || value.abs() > 100_000.0)
            {
                return Err("Navigation goal must be finite within 100000 metres".into());
            }
            check_action_target(
                action_context,
                Some(target),
                implicit,
                index,
                "an AI navigation body",
                |facts| facts.has_ai,
            )?;
        }
        ActionDef::EndRun {
            won: _,
            title,
            detail,
        } => {
            crate::engine::level::validate_run_feedback(title, detail)?;
        }
        ActionDef::Blood { emission } => emission.validate()?,
        ActionDef::Ragdoll {
            target: _,
            enabled: _,
            velocity,
        } => {
            let speed = glam::Vec3::from_array(*velocity);
            if !speed.is_finite() || speed.length() > 15.0 {
                return Err("ragdoll velocity must be finite and at most 15 m/s".into());
            }
        }
        ActionDef::MannequinPins {
            group,
            enabled: _,
            target,
        } => {
            crate::engine::physics::config::validate_reset_group(group)?;
            check_action_target(
                action_context,
                Some(target),
                implicit,
                index,
                "a declared miniatures state",
                |facts| facts.state_names.contains("miniatures"),
            )?;
            if !index.physics_reset_groups.contains(group.as_str()) {
                return Err(format!("Unknown mannequin pin group `{group}`"));
            }
        }
        ActionDef::PlayerForm { model, scale } => {
            if !scale.is_finite()
                || !(0.1..=4.0).contains(scale)
                || model
                    .as_ref()
                    .is_some_and(|id| !crate::engine::representation::is_eligible(id))
            {
                return Err(
                    "player_form requires an eligible model and finite scale 0.1..=4".into(),
                );
            }
        }
        ActionDef::ResetToStart | ActionDef::ResumeCheckpoint => {}
        ActionDef::SaveCheckpoint { name } => {
            if name.is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
                return Err("Checkpoint name requires 1..=80 printable bytes".into());
            }
        }
        ActionDef::ResetPhysicsGroup { group } | ActionDef::ActivatePhysicsGroup { group } => {
            crate::engine::physics::config::validate_reset_group(group)?;
            if !index.physics_reset_groups.contains(group.as_str()) {
                return Err(format!(
                    "{} references unknown movable physics group `{group}`",
                    action_context_label(action_context)
                ));
            }
        }
        ActionDef::ToggleWeather => {
            if !index.weather_toggleable {
                return Err(format!(
                    "{} requires weather and weather_alternate",
                    action_context_label(action_context)
                ));
            }
        }
        ActionDef::SetWeatherStrength {
            strength,
            transition_seconds,
        } => {
            crate::engine::weather::validate_strength(*strength, *transition_seconds)?;
            if !index.weather_blendable {
                return Err(format!(
                    "{} requires weather and weather_alternate with equal count and material",
                    action_context_label(action_context)
                ));
            }
        }
        ActionDef::SetWeatherCycle { enabled: _ } => {
            if !index.weather_cycle {
                return Err(format!(
                    "{} requires weather_cycle",
                    action_context_label(action_context)
                ));
            }
        }
        ActionDef::SetPrompt { target, prompt } => {
            if prompt.trim().is_empty() {
                return Err(format!(
                    "{} prompt must not be blank",
                    action_context_label(action_context)
                ));
            }
            check_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                "a target with an `interactable` component",
                |facts| facts.has_interactable,
            )?;
        }
        ActionDef::Open { target }
        | ActionDef::Close { target }
        | ActionDef::Lock { target }
        | ActionDef::Unlock { target } => check_action_target(
            action_context,
            target.as_deref(),
            implicit,
            index,
            "a door target",
            |facts| facts.is_door,
        )?,
        ActionDef::Toggle { target } => check_action_target(
            action_context,
            target.as_deref(),
            implicit,
            index,
            "a door or a switchable fixed light",
            |facts| facts.is_door || (facts.light_capable() && facts.light_switchable),
        )?,
        ActionDef::Enable { target } | ActionDef::Disable { target } => {
            validate_explicit_target(action_context, target.as_deref(), index)?;
        }
        ActionDef::SetLight { target, on: _ } => check_action_target(
            action_context,
            target.as_deref(),
            implicit,
            index,
            "a light with `switchable: true`",
            |facts| facts.light_capable() && facts.light_switchable,
        )?,
        ActionDef::PlayAnimation {
            target,
            clip,
            looped: _,
        }
        | ActionDef::ToggleAnimation { target, clip } => {
            check_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                "an animation owner; Feltling supports explicit Pointing, Waving_Both_Arms or Excited_Jumping play actions",
                |facts| {
                    facts.has_animation
                        && (!facts.is_feltling
                            || (matches!(
                                action,
                                ActionDef::PlayAnimation {
                                    target: _,
                                    clip: _,
                                    looped: _
                                }
                            ) && clip.as_deref().is_some_and(|name| {
                                matches!(
                                    name,
                                    "Pointing"
                                        | "Waving_Both_Arms"
                                        | "Excited_Jumping"
                                        | "Walk"
                                        | "Run"
                                )
                            })))
                },
            )?;
            if clip
                .as_deref()
                .is_some_and(|clip_name| clip_name.trim().is_empty())
            {
                return Err(format!(
                    "{} clip must not be blank when specified",
                    action_context_label(action_context)
                ));
            }
        }
        ActionDef::PlaySound {
            target,
            sound,
            looped: _,
        } => {
            check_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                "a target with an `audio` component",
                |facts| facts.has_audio,
            )?;
            if sound
                .as_ref()
                .is_some_and(|sound_name| sound_name.trim().is_empty())
            {
                return Err(format!(
                    "{} `sound` must not be blank when specified",
                    action_context_label(action_context)
                ));
            }
        }
        ActionDef::StopSound { target } => check_action_target(
            action_context,
            target.as_deref(),
            implicit,
            index,
            "a target with an `audio` component",
            |facts| facts.has_audio,
        )?,
        ActionDef::ChangeMaterial { target, variant } => {
            let variant_name = variant.trim();
            if variant_name.is_empty() {
                return Err(format!(
                    "{} needs a non-empty material variant name",
                    action_context_label(action_context)
                ));
            }
            check_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                "a runtime instance of a spawn template with a `material` component (a \
                 fixed prop's material is prepared geometry and cannot change)",
                |facts| facts.is_spawn_template && facts.has_material,
            )?;
            check_action_variant(
                action_context,
                target.as_deref(),
                implicit,
                index,
                variant_name,
            )?;
        }
        ActionDef::MoveObject {
            target,
            x,
            y,
            z,
            speed,
        } => {
            if !x.is_finite() || !z.is_finite() || y.is_some_and(|height| !height.is_finite()) {
                return Err(format!(
                    "{} coordinates must be finite numbers",
                    action_context_label(action_context)
                ));
            }
            if let Some(speed_mps) = speed
                && (!speed_mps.is_finite() || *speed_mps <= 0.0)
            {
                return Err(format!(
                    "{} speed must be a finite positive number of metres per second",
                    action_context_label(action_context)
                ));
            }
            check_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                "a runtime instance of a spawn template (a fixed prop and a door \
                 cannot move; drive a door with `open`/`close`/`toggle`)",
                |facts| facts.is_spawn_template,
            )?;
        }
        ActionDef::SetState {
            target,
            name,
            value: _,
        } => {
            let state_name = name.trim();
            if state_name.is_empty() {
                return Err(format!(
                    "{} needs a non-empty state name",
                    action_context_label(action_context)
                ));
            }
            let requirement = format!(
                "an authored state named `{state_name}` (or a timer/trigger-volume target: the \
                 runtime owns those states); a `set_state` may only change a state the \
                 target already authors"
            );
            check_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                &requirement,
                |facts| {
                    facts.logic.is_none()
                        && (facts.state_names.contains(state_name)
                            || facts.is_timer
                            || facts.is_volume)
                },
            )?;
        }
        ActionDef::ToggleLabel { target } => check_action_target(
            action_context,
            target.as_deref(),
            implicit,
            index,
            "a placed prop target with an `interactable` label capability",
            |facts| facts.is_prop && facts.has_interactable,
        )?,
        ActionDef::StartSequence { sequence, target } => {
            let sequence_id = sequence.trim();
            if sequence_id.is_empty() {
                return Err(format!(
                    "{} needs a non-empty sequence id",
                    action_context_label(action_context)
                ));
            }
            if !index.sequences.contains(sequence_id) {
                return Err(format!(
                    "{} references unknown sequence `{sequence_id}`",
                    action_context_label(action_context)
                ));
            }
            for_each_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                |_subject, _facts| Ok(()),
            )?;
        }
        ActionDef::StopSequence { target } => {
            for_each_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                |_subject, _facts| Ok(()),
            )?;
        }
        ActionDef::StartTimer {
            target,
            seconds,
            repeat: _,
        } => {
            check_action_target(
                action_context,
                target.as_deref(),
                implicit,
                index,
                "a timer target",
                |facts| facts.is_timer,
            )?;
            if let Some(duration) = seconds
                && (!duration.is_finite() || *duration <= 0.0)
            {
                return Err(format!(
                    "{} seconds override must be a finite positive number of seconds",
                    action_context_label(action_context)
                ));
            }
        }
        ActionDef::StopTimer { target } => check_action_target(
            action_context,
            target.as_deref(),
            implicit,
            index,
            "a timer target",
            |facts| facts.is_timer,
        )?,
        ActionDef::SpawnEntity {
            template,
            point,
            group,
            name,
        } => {
            let spawn = SpawnAction {
                template: template.as_deref(),
                point: point.as_deref(),
                group: group.as_deref(),
                name: name.as_deref(),
            };
            validate_spawn_action(action_context, &spawn, implicit, index)?;
        }
        ActionDef::SetActive { targets, active: _ } | ActionDef::ResetScope { targets } => {
            let lifecycle = matches!(
                action,
                ActionDef::SetActive {
                    targets: _,
                    active: _
                }
            );
            if !crate::engine::level::valid_scope(targets)
                || targets.iter().any(|id| {
                    if lifecycle {
                        !index.lifecycle.contains(id)
                    } else {
                        !index.entities.contains_key(id)
                            && !index.named_spawns.contains(id.as_str())
                    }
                })
            {
                return Err(format!(
                    "{} needs 1..64 distinct {} IDs",
                    action_context_label(action_context),
                    if lifecycle {
                        "lifecycle actor"
                    } else {
                        "owner"
                    }
                ));
            }
        }
        ActionDef::ActorRoute { target, control } => {
            if !index.named_spawns.contains(target.as_str()) && !index.spawn_groups.contains(target)
            {
                return Err(format!(
                    "{} requires a named spawn or spawn group",
                    action_context_label(action_context)
                ));
            }
            if let crate::engine::level::RouteControl::Assign { route } = control
                && !index.routes.contains(route.as_str())
            {
                return Err(format!("Unknown actor route {route}"));
            }
        }
        ActionDef::DespawnEntity { target } => {
            let target_id = target.trim();
            if target_id.is_empty() {
                return Err(format!(
                    "{} target must not be blank",
                    action_context_label(action_context)
                ));
            }
            if !index.named_spawns.contains(target_id)
                && !index.entities.contains_key(target_id)
                && !index.spawn_groups.contains(target_id)
            {
                return Err(format!(
                    "{} targets `{target_id}`; `despawn_entity` needs an authored entity id \
                     or spawn group id",
                    action_context_label(action_context)
                ));
            }
        }
    }
    Ok(())
}

/// Resolves one action's optional target and runs `check` on every entity it
/// can act on.
///
/// An explicit target must resolve to an authored record or spawn template; an
/// omitted target is the acting record for a binding, or every owner a
/// sequence can run on for a sequence step. A sequence step whose sequence is
/// never started on any authored entity has nothing to act on and is rejected.
fn for_each_action_target(
    action_context: &ActionContext<'_>,
    target: Option<&str>,
    implicit: &ImplicitTarget<'_>,
    index: &LevelIndex<'_>,
    mut check: impl FnMut(&str, &EntityFacts<'_>) -> Result<(), String>,
) -> Result<(), String> {
    if let Some(raw) = target {
        let resolved = raw.trim();
        if resolved.is_empty() {
            return Err(format!(
                "{} target must not be blank",
                action_context_label(action_context)
            ));
        }
        let Some(facts) = index.facts_of(resolved) else {
            return Err(format!(
                "{} targets unknown entity `{resolved}`",
                action_context_label(action_context)
            ));
        };
        return check(resolved, facts);
    }
    match implicit {
        ImplicitTarget::Actor(actor, facts) => check(actor, facts),
        ImplicitTarget::Owners(owners) => {
            if owners.is_empty() {
                return Err(format!(
                    "{} needs a `target`: the sequence is not started on any authored entity",
                    action_context_label(action_context)
                ));
            }
            for owner in *owners {
                let Some(facts) = index.facts_of(owner) else {
                    return Err(format!(
                        "{} runs on unknown entity `{owner}`",
                        action_context_label(action_context)
                    ));
                };
                check(owner, facts)?;
            }
            Ok(())
        }
    }
}

/// One action's target capability: every resolved target must satisfy
/// `satisfies`, and the failure names the record and what the action needs.
fn check_action_target(
    action_context: &ActionContext<'_>,
    target: Option<&str>,
    implicit: &ImplicitTarget<'_>,
    index: &LevelIndex<'_>,
    requirement: &str,
    satisfies: impl Fn(&EntityFacts<'_>) -> bool,
) -> Result<(), String> {
    for_each_action_target(action_context, target, implicit, index, |subject, facts| {
        if satisfies(facts) {
            return Ok(());
        }
        Err(format!(
            "{} targets `{subject}`, a {}; `{}` requires {requirement}",
            action_context_label(action_context),
            facts.kind,
            action_context.kind
        ))
    })
}

/// One `change_material` target's variant: the named variant must be one the
/// target's `material` component declares, or the runtime selection no-ops.
fn check_action_variant(
    action_context: &ActionContext<'_>,
    target: Option<&str>,
    implicit: &ImplicitTarget<'_>,
    index: &LevelIndex<'_>,
    variant: &str,
) -> Result<(), String> {
    for_each_action_target(action_context, target, implicit, index, |subject, facts| {
        if facts.material_variants.contains(&variant) {
            return Ok(());
        }
        Err(format!(
            "{} targets `{subject}`, a {}; its `material` component declares no variant \
             `{variant}`",
            action_context_label(action_context),
            facts.kind
        ))
    })
}

/// An action whose omitted target is always legal: an explicit target, when
/// present, must still resolve.
fn validate_explicit_target(
    action_context: &ActionContext<'_>,
    target: Option<&str>,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    let Some(raw) = target else {
        return Ok(());
    };
    let resolved = raw.trim();
    if resolved.is_empty() {
        return Err(format!(
            "{} target must not be blank",
            action_context_label(action_context)
        ));
    }
    if !index.entities.contains_key(resolved) && !index.spawn_templates.contains_key(resolved) {
        return Err(format!(
            "{} targets unknown entity `{resolved}`",
            action_context_label(action_context)
        ));
    }
    Ok(())
}

/// The authored fields of one `spawn_entity` action.
struct SpawnAction<'a> {
    /// Spawn template id override.
    template: Option<&'a str>,
    /// Spawn point to instantiate at.
    point: Option<&'a str>,
    /// Spawn group override.
    group: Option<&'a str>,
    /// Runtime name for the spawned instance.
    name: Option<&'a str>,
}

/// A `spawn_entity` action: the point resolves, the template exists and any
/// named group exists.
///
/// A template without a point can never resolve, because a template alone has
/// no world position; only the spawn point carries one. With neither field the
/// acting record must itself be a spawn point, whose authored template is
/// used.
fn validate_spawn_action(
    action_context: &ActionContext<'_>,
    spawn: &SpawnAction<'_>,
    implicit: &ImplicitTarget<'_>,
    index: &LevelIndex<'_>,
) -> Result<(), String> {
    let label = action_context_label(action_context);
    let template = spawn.template.map(str::trim).filter(|id| !id.is_empty());
    if spawn.template.is_some() && template.is_none() {
        return Err(format!(
            "{label} `template` must not be blank when specified"
        ));
    }
    if let Some(template_id) = template
        && !index.spawn_templates.contains_key(template_id)
    {
        return Err(format!(
            "{label} references unknown spawn template `{template_id}`"
        ));
    }
    if let Some(group) = spawn.group {
        let group_id = group.trim();
        if group_id.is_empty() {
            return Err(format!("{label} `group` must not be blank when specified"));
        }
        if !index.spawn_groups.contains(group_id) {
            return Err(format!(
                "{label} references unknown spawn group `{group_id}`"
            ));
        }
    }
    if let Some(name) = spawn.name
        && name.trim().is_empty()
    {
        return Err(format!(
            "{label} runtime `name` must not be blank when specified"
        ));
    }
    let point = spawn.point.map(str::trim).filter(|id| !id.is_empty());
    if spawn.point.is_some() && point.is_none() {
        return Err(format!("{label} `point` must not be blank when specified"));
    }
    if let Some(point_id) = point {
        if !index.spawn_points.contains(point_id) {
            return Err(format!("{label} targets unknown spawn point `{point_id}`"));
        }
        return Ok(());
    }
    if template.is_some() {
        return Err(format!(
            "{label} names a `template` without a `point`; a template alone has no world \
             position, so name the authored spawn point to spawn at"
        ));
    }
    for_each_action_target(action_context, None, implicit, index, |subject, facts| {
        if facts.is_spawn_point {
            return Ok(());
        }
        Err(format!(
            "{label} targets `{subject}`, a {}; a spawn without a `point` may only come \
             from a spawn point",
            facts.kind
        ))
    })
}
