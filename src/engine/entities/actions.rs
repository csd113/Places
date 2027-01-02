//! Execute typed actions and apply their effects to live components and bindings.

use super::components::{Lifetime, Material, ObjectState, Renderable, StateValue, Transform};
use super::events::{ConditionView, EventKind};
use super::id::{EntityHandle, EntityId};
use super::{
    BindingIndexState, DEFAULT_MOVE_SPEED_MPS, DispatchReport, EntityWorld, MAX_CHAIN_DEPTH,
    MoveGoal, WeatherEndpoints, WorldCommand, audio, events, spawn, warn_once,
};
use crate::engine::door::DoorPhase;
use crate::engine::level::{ActionDef, ConditionDef};
use crate::engine::scene::PoseCue;
use glam::Vec3;

impl EntityWorld {
    /// Runs one ordered batch of actions programmatically.
    pub fn dispatch_actions(
        &mut self,
        actions: &[ActionDef],
        actor: Option<EntityHandle>,
    ) -> DispatchReport {
        let origin = actor
            .and_then(|handle| self.components.transforms.get(handle))
            .map(|pose| pose.position);
        self.dispatch_actions_from(actions, actor, origin)
    }

    /// Programmatic action surface for game modes and future script bindings.
    /// `actor` owns omitted targets; `origin` is the occupant that caused the
    /// action and lets bidirectional doors swing away from that occupant.
    pub fn dispatch_actions_from(
        &mut self,
        actions: &[ActionDef],
        actor: Option<EntityHandle>,
        origin: Option<Vec3>,
    ) -> DispatchReport {
        let mut report = DispatchReport::default();
        if actions.len() > crate::engine::level::MAX_ACTIONS_PER_SOURCE {
            let refused = actions
                .len()
                .saturating_sub(crate::engine::level::MAX_ACTIONS_PER_SOURCE);
            report.unsupported = report.unsupported.saturating_add(refused);
            warn_once(
                "action-batch-truncated",
                format!(
                    "[entities] an action batch held {} actions; the bound is {} and the tail \
                     was refused",
                    actions.len(),
                    crate::engine::level::MAX_ACTIONS_PER_SOURCE
                ),
            );
        }
        for action in actions
            .iter()
            .take(crate::engine::level::MAX_ACTIONS_PER_SOURCE)
        {
            self.run_action(action, actor, origin, &mut report, 0);
            if report.player_reset {
                break;
            }
        }
        if report.animations_started > 0 || report.spawned > 0 || report.despawned > 0 {
            self.rebuild_entity_frames();
        }
        report
    }

    /// Runs an action batch on the entity with the given authored id.
    pub fn dispatch_on(&mut self, id: &str, actions: &[ActionDef]) -> DispatchReport {
        let actor = self.handle_of(id);
        self.dispatch_actions(actions, actor)
    }

    /// Resolves an action target: an explicit id must resolve on its own, an
    /// omitted target is the acting entity.
    pub(super) fn resolve_target(
        &self,
        target: Option<&str>,
        actor: Option<EntityHandle>,
    ) -> Option<String> {
        match target {
            Some(id) => {
                let trimmed = id.trim();
                if trimmed.is_empty() {
                    return None;
                }
                self.handle_of(trimmed).map(|_| trimmed.to_string())
            }
            None => actor.and_then(|handle| self.id_of(handle).map(str::to_string)),
        }
    }

    /// Runs one action.
    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive typed action dispatcher"
    )] // one cohesive typed action dispatcher
    pub(super) fn run_action(
        &mut self,
        action: &ActionDef,
        actor: Option<EntityHandle>,
        origin: Option<Vec3>,
        report: &mut DispatchReport,
        depth: u8,
    ) {
        // Child events keep the original interaction even across a deferred
        // dispatch. A separate local event in the same pump stays local.
        let peer = self
            .events
            .active_interaction
            .as_ref()
            .and_then(|source| source.peer.as_ref());
        if peer.is_some()
            && matches!(
                action,
                ActionDef::Health {
                    target: crate::engine::health::HealthTarget::Player,
                    action: _
                } | ActionDef::PlayerForm { model: _, scale: _ }
                    | ActionDef::SaveCheckpoint { name: _ }
                    | ActionDef::ResumeCheckpoint
                    | ActionDef::ChangeLevel { level: _ }
                    | ActionDef::EndRun {
                        won: _,
                        title: _,
                        detail: _
                    }
                    | ActionDef::ShowConversation {
                        actors: _,
                        title: _,
                        line: _
                    }
                    | ActionDef::ResetToStart
            )
        {
            report.unsupported = report.unsupported.saturating_add(1);
            return;
        }
        if self.ragdoll_blocks_action(action, actor) {
            report.unsupported = report.unsupported.saturating_add(1);
            return;
        }
        match action {
            ActionDef::Health {
                target,
                action: change,
            } => {
                if self.dispatch_health(target, *change).is_ok() {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::ShowMessage { title, lines } => {
                if crate::engine::level::validate_message(title, lines).is_ok() {
                    if let Some(sender) = peer {
                        if sender
                            .try_send(events::PeerGuidance {
                                title: title.clone(),
                                lines: lines.clone(),
                            })
                            .is_err()
                        {
                            report.unsupported = report.unsupported.saturating_add(1);
                            return;
                        }
                    } else {
                        self.commands.push(WorldCommand::ShowMessage {
                            title: title.clone(),
                            lines: lines.clone(),
                        });
                    }
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::ShowConversation {
                actors,
                title,
                line,
            } => {
                if let Some(pair) = self.conversation_actors(actors)
                    && crate::engine::level::validate_message(title, std::slice::from_ref(line))
                        .is_ok()
                {
                    self.commands.push(WorldCommand::ShowConversation {
                        actors: pair,
                        title: title.clone(),
                        line: line.clone(),
                    });
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::ReleaseItem { target } => {
                if self
                    .handle_of(target)
                    .is_some_and(|handle| self.components.carries.contains(handle))
                {
                    self.commands.push(WorldCommand::ReleaseItem {
                        target: target.clone(),
                    });
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::HandoffItem { target } | ActionDef::RetireHidden { target } => {
                if self
                    .handle_of(target)
                    .is_some_and(|h| self.components.carries.contains(h))
                {
                    self.commands
                        .push(if matches!(action, ActionDef::HandoffItem { target: _ }) {
                            WorldCommand::HandoffItem {
                                target: target.clone(),
                            }
                        } else {
                            WorldCommand::RetireHidden {
                                target: target.clone(),
                            }
                        });
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::AiSenses { target, rules } => {
                if let Some(handle) = self.handle_of(target)
                    && self.ai.configure_senses(handle, rules.clone())
                {
                    report.actions_run = report.actions_run.saturating_add(1);
                }
            }
            ActionDef::AiPause {
                target,
                key,
                paused,
            } => {
                if self.ai.pause_task(target, key, *paused) {
                    report.actions_run = report.actions_run.saturating_add(1);
                }
            }
            ActionDef::AiTask {
                target,
                key,
                request,
            } => {
                let accepted = if let Some(submitted) = request {
                    submitted.key == *key && self.ai.request_task(target, *submitted.clone())
                } else {
                    self.ai.cancel_task(target, key)
                };
                if accepted {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::Navigate {
                target,
                position,
                speed_mps,
            } => {
                let _released = self.scripted_poses.remove(target);
                if self.ai.set_navigation_goal_with_speed(
                    target,
                    Vec3::from_array(*position),
                    *speed_mps,
                ) {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::EndRun { won, title, detail } => {
                if crate::engine::level::validate_run_feedback(title, detail).is_ok() {
                    self.commands.push(WorldCommand::EndRun {
                        won: *won,
                        title: title.clone(),
                        detail: detail.clone(),
                    });
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::RunScript { script, handler } => {
                if u32::from(depth) >= MAX_CHAIN_DEPTH {
                    return;
                }
                let mut runtime = std::mem::take(&mut self.scripts);
                let actions = runtime.call(
                    script,
                    handler,
                    self,
                    actor.and_then(|h| self.id_of(h)),
                    origin,
                    0.0,
                );
                self.scripts = runtime;
                for next in actions {
                    self.run_action(&next, actor, origin, report, depth.saturating_add(1));
                    if report.player_reset {
                        break;
                    }
                }
            }
            ActionDef::SaveCheckpoint { name } => {
                self.commands
                    .push(WorldCommand::SaveCheckpoint { name: name.clone() });
            }
            ActionDef::ResumeCheckpoint => self.commands.push(WorldCommand::ResumeCheckpoint),
            ActionDef::ChangeLevel { level } => {
                if let Some(request) = self.destination(level)
                    && Self::queue_level_transition(&mut self.commands, request)
                {
                    report.actions_run = report.actions_run.saturating_add(1);
                }
            }
            ActionDef::Signal { target, input } => {
                if self.signal(target, *input, actor, depth.saturating_add(1)) {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                }
            }
            ActionDef::Blood { emission } => {
                if emission.validate().is_ok() {
                    if self
                        .commands
                        .iter()
                        .filter(|c| matches!(c, WorldCommand::Blood { emission: _ }))
                        .count()
                        < crate::engine::render::MAX_BLOOD_REQUESTS
                    {
                        self.commands.push(WorldCommand::Blood {
                            emission: *emission,
                        });
                        report.actions_run = report.actions_run.saturating_add(1);
                    }
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::Ragdoll {
                target,
                enabled,
                velocity,
            } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.request_ragdoll(&id, *enabled, *velocity).is_ok() {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::MannequinPins {
                group,
                enabled,
                target,
            } => {
                self.commands.push(WorldCommand::MannequinPins {
                    group: group.clone(),
                    enabled: *enabled,
                    target: target.clone(),
                });
                report.actions_run = report.actions_run.saturating_add(1);
            }
            ActionDef::PlayerForm { model, scale } => {
                self.commands.push(WorldCommand::PlayerForm {
                    model: model.clone(),
                    scale: *scale,
                });
                report.actions_run = report.actions_run.saturating_add(1);
            }
            ActionDef::ResetToStart => {
                report.actions_run = report.actions_run.saturating_add(1);
                report.player_reset = true;
            }
            ActionDef::ResetPhysicsGroup { group } | ActionDef::ActivatePhysicsGroup { group } => {
                if crate::engine::physics::config::validate_reset_group(group).is_err()
                    || !self.physics_reset_groups.contains(group)
                {
                    report.unsupported = report.unsupported.saturating_add(1);
                    return;
                }
                self.commands.push(
                    if matches!(action, ActionDef::ActivatePhysicsGroup { group: _ }) {
                        WorldCommand::ActivatePhysicsGroup {
                            group: group.clone(),
                        }
                    } else {
                        WorldCommand::ResetPhysicsGroup {
                            group: group.clone(),
                        }
                    },
                );
                report.actions_run = report.actions_run.saturating_add(1);
            }
            ActionDef::ToggleWeather => {
                if self.weather_endpoints == WeatherEndpoints::Absent {
                    report.unsupported = report.unsupported.saturating_add(1);
                    return;
                }
                let alternate = self.weather_strength <= 0.0;
                self.weather_strength = if alternate { 1.0 } else { 0.0 };
                self.weather_target = self.weather_strength;
                self.weather_cycle_enabled = false;
                self.commands
                    .push(WorldCommand::SetWeatherAlternate { alternate });
                report.actions_run = report.actions_run.saturating_add(1);
            }
            ActionDef::SetWeatherStrength {
                strength,
                transition_seconds,
            } => {
                if self.weather_endpoints != WeatherEndpoints::Continuous
                    || crate::engine::weather::validate_strength(*strength, *transition_seconds)
                        .is_err()
                {
                    report.unsupported = report.unsupported.saturating_add(1);
                    return;
                }
                self.weather_target = *strength;
                if *transition_seconds <= 0.0 {
                    self.weather_strength = *strength;
                }
                self.weather_cycle_enabled = false;
                self.commands.push(WorldCommand::SetWeatherStrength {
                    strength: *strength,
                    transition_seconds: *transition_seconds,
                });
                report.actions_run = report.actions_run.saturating_add(1);
            }
            ActionDef::SetWeatherCycle { enabled } => {
                if !self.weather_cycle_available
                    || self.weather_endpoints != WeatherEndpoints::Continuous
                {
                    report.unsupported = report.unsupported.saturating_add(1);
                    return;
                }
                self.weather_cycle_enabled = *enabled;
                self.commands
                    .push(WorldCommand::SetWeatherCycle { enabled: *enabled });
                report.actions_run = report.actions_run.saturating_add(1);
            }
            ActionDef::SetPrompt { target, prompt } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let target_handle = self.handle_of(&id);
                let prompt_component = target_handle.and_then(|resolved_handle| {
                    self.components.interactables.get_mut(resolved_handle)
                });
                let prompt_text = prompt.trim();
                let Some(component) = prompt_component.filter(|_| !prompt_text.is_empty()) else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    return;
                };
                prompt_text.clone_into(&mut component.prompt);
                let _prompt_published = self.interactables.set_prompt(&id, prompt_text);
                report.actions_run = report.actions_run.saturating_add(1);
            }
            ActionDef::Open { target } | ActionDef::Close { target } => {
                let request_open = matches!(action, ActionDef::Open { target: _ });
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if let Some((slot, door)) = self
                    .fixed_mechanisms
                    .animated_doors
                    .iter_mut()
                    .enumerate()
                    .find(|(_, door)| door.id == id)
                {
                    if door.request_end(request_open) {
                        self.record_door_action(report, self.doors.len().saturating_add(slot));
                    }
                    report.actions_run = report.actions_run.saturating_add(1);
                    return;
                }
                let Some(slot) = self.doors.index_of(&id) else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "door-action-unsupported",
                        format!(
                            "[entities] action `{}` names `{id}`, which is not a door",
                            action.kind()
                        ),
                    );
                    return;
                };
                let changed = if request_open {
                    self.doors.request_open_from(&id, origin)
                } else {
                    self.doors.request_close(&id)
                };
                report.actions_run = report.actions_run.saturating_add(1);
                if changed {
                    self.record_door_action(report, slot);
                }
            }
            ActionDef::Toggle { target } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if let Some(slot) = self.doors.index_of(&id) {
                    if self.doors.toggle_from(&id, origin) {
                        report.actions_run = report.actions_run.saturating_add(1);
                        self.record_door_action(report, slot);
                    }
                    return;
                }
                if let Some((slot, door)) = self
                    .fixed_mechanisms
                    .animated_doors
                    .iter_mut()
                    .enumerate()
                    .find(|(_, door)| door.id == id)
                {
                    if door.toggle() {
                        self.record_door_action(report, self.doors.len().saturating_add(slot));
                    }
                    report.actions_run = report.actions_run.saturating_add(1);
                    return;
                }
                if self.toggle_light_by_id(&id, depth.saturating_add(1)) {
                    report.actions_run = report.actions_run.saturating_add(1);
                    report.lights_toggled = report.lights_toggled.saturating_add(1);
                    return;
                }
                report.unsupported = report.unsupported.saturating_add(1);
                warn_once(
                    "toggle-unsupported",
                    format!("[entities] `toggle` cannot act on `{id}`"),
                );
            }
            ActionDef::SetLight { target, on } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                match self.set_light_by_id(&id, *on, depth.saturating_add(1)) {
                    LightOutcome::Changed => {
                        report.actions_run = report.actions_run.saturating_add(1);
                        report.lights_toggled = report.lights_toggled.saturating_add(1);
                    }
                    LightOutcome::Unchanged => {
                        report.actions_run = report.actions_run.saturating_add(1);
                    }
                    LightOutcome::NotALight | LightOutcome::NotSwitchable => {
                        report.unsupported = report.unsupported.saturating_add(1);
                        warn_once(
                            "set-light-unsupported",
                            format!(
                                "[entities] `set_light` names `{id}`, which has no switchable \
                                 light"
                            ),
                        );
                    }
                }
            }
            ActionDef::Enable { target } | ActionDef::Disable { target } => {
                let enable = matches!(action, ActionDef::Enable { target: _ });
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.set_enabled_by_id(&id, enable, depth.saturating_add(1)) {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "enable-unsupported",
                        format!(
                            "[entities] `{}` cannot change `{id}`'s enabled state",
                            action.kind()
                        ),
                    );
                }
            }
            ActionDef::Lock { target } | ActionDef::Unlock { target } => {
                let locked = matches!(action, ActionDef::Lock { target: _ });
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let changed = if let Some(door) = self
                    .fixed_mechanisms
                    .animated_doors
                    .iter_mut()
                    .find(|door| door.id == id)
                {
                    door.set_locked(locked)
                } else {
                    self.doors.set_locked(&id, locked)
                };
                if changed {
                    report.actions_run = report.actions_run.saturating_add(1);
                    let _event_queued = self.emit_depth(
                        EventKind::ObjectState,
                        self.handle_of(&id)
                            .unwrap_or(EntityHandle::from_parts(0, 0)),
                        "locked",
                        actor,
                        depth.saturating_add(1),
                    );
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "lock-unsupported",
                        format!(
                            "[entities] `{}` names `{id}`, which is not a door",
                            action.kind()
                        ),
                    );
                }
            }
            ActionDef::PlayAnimation {
                target,
                clip,
                looped,
            } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(name) = clip
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "play-animation-no-clip",
                        "[entities] `play_animation` has no clip".to_string(),
                    );
                    return;
                };
                self.set_animation_cue(&id, name, *looped, false);
                report.actions_run = report.actions_run.saturating_add(1);
                report.animations_started = report.animations_started.saturating_add(1);
            }
            ActionDef::ToggleAnimation { target, clip } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(name) = clip
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "toggle-animation-no-clip",
                        "[entities] `toggle_animation` has no clip".to_string(),
                    );
                    return;
                };
                self.set_animation_cue(&id, name, false, true);
                report.actions_run = report.actions_run.saturating_add(1);
                report.animations_started = report.animations_started.saturating_add(1);
            }
            ActionDef::SetState {
                target,
                name,
                value,
            } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.emit_state(&id, name, value.clone(), actor, depth.saturating_add(1)) {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                }
            }
            ActionDef::ToggleLabel { target } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(handle) = self.handle_of(&id) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(component) = self.components.interactables.get_mut(handle) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                component.label_visible = !component.label_visible;
                let visible = component.label_visible;
                report.actions_run = report.actions_run.saturating_add(1);
                if visible {
                    report.labels_shown = report.labels_shown.saturating_add(1);
                } else {
                    report.labels_hidden = report.labels_hidden.saturating_add(1);
                }
            }
            ActionDef::StartSequence { sequence, target } => {
                let id = self
                    .resolve_target(target.as_deref(), actor)
                    .or_else(|| self.id_of(actor?).map(str::to_string));
                let Some(target_id) = id else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.start_sequence(&target_id, sequence.trim()) {
                    report.actions_run = report.actions_run.saturating_add(1);
                    report.sequences_started = report.sequences_started.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "start-sequence-unknown",
                        format!("[entities] sequence `{sequence}` cannot start on `{target_id}`"),
                    );
                }
            }
            ActionDef::StopSequence { target } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.stop_sequence(&id) {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else if self
                    .handle_of(&id)
                    .is_some_and(|handle| self.components.sequences.get(handle).is_none())
                {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "stop-sequence-unsupported",
                        format!("[entities] `stop_sequence` names `{id}`, which runs no sequence"),
                    );
                }
            }
            ActionDef::StartTimer {
                target,
                seconds,
                repeat,
            } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.timers.start(&id, *seconds, *repeat) {
                    report.actions_run = report.actions_run.saturating_add(1);
                    report.timers_changed = report.timers_changed.saturating_add(1);
                } else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                }
            }
            ActionDef::StopTimer { target } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.timers.stop(&id) {
                    report.actions_run = report.actions_run.saturating_add(1);
                    report.timers_changed = report.timers_changed.saturating_add(1);
                } else if self.timers.index_of(&id).is_some() {
                    // A known timer that is already stopped.
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "stop-timer-unsupported",
                        format!("[entities] `stop_timer` names `{id}`, which is not a timer"),
                    );
                }
            }
            ActionDef::SpawnEntity {
                template,
                point,
                group,
                name,
            } => match self.spawn_entity(
                point.as_deref(),
                template.as_deref(),
                group.as_deref(),
                name.as_deref(),
                depth,
            ) {
                Ok(handle) => {
                    report.actions_run = report.actions_run.saturating_add(1);
                    report.spawned = report.spawned.saturating_add(1);
                    if self.components.interactables.contains(handle) {
                        self.rebuild_interactables_from_tables();
                    }
                }
                Err(SpawnError::MissingTarget) => {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                }
                Err(SpawnError::Refused(reason)) => {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "spawn-refused",
                        format!("[entities] spawn refused: {reason}"),
                    );
                }
            },
            ActionDef::SetActive { targets, active } => {
                self.dispatch_scope(targets, Some(*active), report);
            }
            ActionDef::ResetScope { targets } => self.dispatch_scope(targets, None, report),
            ActionDef::ActorRoute { target, control } => {
                if self.control_route(target, control) {
                    report.actions_run = report.actions_run.saturating_add(1);
                } else {
                    report.unsupported = report.unsupported.saturating_add(1);
                }
            }
            ActionDef::DespawnEntity { target } => {
                if self.despawn_target(target.trim()) {
                    report.actions_run = report.actions_run.saturating_add(1);
                    report.despawned = report.despawned.saturating_add(1);
                } else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                }
            }
            ActionDef::MoveObject {
                target,
                x,
                y,
                z,
                speed,
            } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(handle) = self.handle_of(&id) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let dynamic = self
                    .components
                    .renderables
                    .get(handle)
                    .is_some_and(|renderable| renderable.dynamic)
                    && self.doors.index_of(&id).is_none();
                if !dynamic || self.routes.get(&id).is_some() || !x.is_finite() || !z.is_finite() {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "move-unsupported",
                        format!(
                            "[entities] `move_object` cannot move `{id}`: only a runtime-spawned \
                             instance moves (a door uses open/close/toggle)"
                        ),
                    );
                    return;
                }
                let target_y = y
                    .filter(|value| value.is_finite())
                    .or_else(|| {
                        self.components
                            .transforms
                            .get(handle)
                            .map(|transform| transform.position.y)
                    })
                    .unwrap_or(0.0);
                let speed_mps = speed
                    .filter(|value| value.is_finite() && *value > 0.0)
                    .unwrap_or(DEFAULT_MOVE_SPEED_MPS);
                self.moves.retain(|goal| goal.entity != handle);
                self.moves.push(MoveGoal {
                    entity: handle,
                    target: Vec3::new(*x, target_y, *z),
                    speed: speed_mps,
                });
                report.actions_run = report.actions_run.saturating_add(1);
                report.objects_moved = report.objects_moved.saturating_add(1);
            }
            ActionDef::ChangeMaterial { target, variant } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(handle) = self.handle_of(&id) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let selected = self
                    .components
                    .materials
                    .get_mut(handle)
                    .is_some_and(|material| material.select(variant));
                if !selected {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "material-unsupported",
                        format!("[entities] `change_material` cannot select `{variant}` on `{id}`"),
                    );
                    return;
                }
                // Only a runtime-spawned object has a material the renderer can
                // re-bind; a baked static prop's material is prepared geometry.
                let Some(key) = self.dynamic_key(handle) else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "material-static",
                        format!(
                            "[entities] `change_material` on `{id}` has no effect: only a \
                             runtime-spawned instance re-binds its material"
                        ),
                    );
                    return;
                };
                let scale = self
                    .components
                    .materials
                    .get(handle)
                    .map_or(1.0, Material::emission_scale);
                self.commands
                    .push(WorldCommand::SetDynamicEmission { entity: key, scale });
                report.actions_run = report.actions_run.saturating_add(1);
                report.materials_changed = report.materials_changed.saturating_add(1);
            }
            ActionDef::PlaySound {
                target,
                sound,
                looped,
            } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(handle) = self.handle_of(&id) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(emitter) = self.components.audio.get(handle).cloned() else {
                    report.unsupported = report.unsupported.saturating_add(1);
                    warn_once(
                        "sound-unsupported",
                        format!("[entities] `play_sound` names `{id}`, which has no audio emitter"),
                    );
                    return;
                };
                let sound_name = sound
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map_or_else(|| emitter.sound.clone(), str::to_string);
                if sound_name.is_empty() {
                    report.unsupported = report.unsupported.saturating_add(1);
                    return;
                }
                let owned_visit = looped.then(|| self.volume_loop_visit(handle)).flatten();
                report.actions_run = report.actions_run.saturating_add(1);
                if owned_visit
                    .as_ref()
                    .is_some_and(audio::OwnedTriggerLoop::exit_dropped)
                {
                    return;
                }
                if let Some(entry) = self.components.audio.get_mut(handle) {
                    entry.playing = true;
                    entry.looped = *looped;
                    entry.sound = sound_name;
                }
                if let Some(visit) = owned_visit {
                    drop(self.trigger_loops.insert(handle, visit));
                } else {
                    drop(self.trigger_loops.remove(&handle));
                }
                self.queue_audio_start(handle);
                report.sounds = report.sounds.saturating_add(1);
            }
            ActionDef::StopSound { target } => {
                let Some(id) = self.resolve_target(target.as_deref(), actor) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                let Some(handle) = self.handle_of(&id) else {
                    report.missing_targets = report.missing_targets.saturating_add(1);
                    return;
                };
                if self.components.audio.get(handle).is_none() {
                    report.unsupported = report.unsupported.saturating_add(1);
                    return;
                }
                if let Some(entry) = self.components.audio.get_mut(handle) {
                    entry.playing = false;
                }
                drop(self.trigger_loops.remove(&handle));
                self.queue_audio_stop(handle);
                report.actions_run = report.actions_run.saturating_add(1);
            }
        }
    }

    /// Writes a typed state, emitting `object_state` only on a real change.
    ///
    /// A name the entity does not carry yet is created: a headless entity (a
    /// timer, a volume) has no authored component list, so a `set_state` on it
    /// starts its state bag. Validation still requires a `set_state` on a
    /// component-carrying entity to name a state that exists.
    pub(super) fn emit_state(
        &mut self,
        entity_id: &str,
        name: &str,
        value: StateValue,
        actor: Option<EntityHandle>,
        depth: u8,
    ) -> bool {
        let Some(handle) = self.handle_of(entity_id) else {
            return false;
        };
        if matches!(name, "feltling_mode" | "feltling_route")
            && let Some(feltling) = self
                .feltlings
                .iter_mut()
                .find(|feltling| feltling.state.id == entity_id)
            && !value
                .as_text()
                .is_some_and(|text| feltling.command(name, text))
        {
            return false;
        }
        if let Some(state) = self.components.states.get_mut(handle) {
            if !state.set(name, value) {
                return true;
            }
        } else {
            let mut state = ObjectState::default();
            let _set_status = state.set(name, value);
            drop(self.components.states.insert(handle, state));
        }
        let _event_queued = self.emit_depth(EventKind::ObjectState, handle, name, actor, depth);
        true
    }

    fn toggle_light_by_id(&mut self, id: &str, depth: u8) -> bool {
        let Some(handle) = self.handle_of(id) else {
            return false;
        };
        let Some(light) = self.components.lights.get(handle).copied() else {
            return false;
        };
        if !light.switchable {
            return false;
        }
        let requested = self
            .circuit_power
            .iter()
            .find(|circuit| circuit.members.contains(&handle))
            .map_or(light.enabled, |circuit| circuit.requested);
        self.set_light(handle, !requested, depth)
    }

    fn set_light_by_id(&mut self, id: &str, on: bool, depth: u8) -> LightOutcome {
        let Some(handle) = self.handle_of(id) else {
            return LightOutcome::NotALight;
        };
        if self.panel_owns_light(handle) {
            return LightOutcome::NotSwitchable;
        }
        match self.components.lights.get(handle) {
            Some(light) if light.switchable => {}
            Some(_) => return LightOutcome::NotSwitchable,
            None => return LightOutcome::NotALight,
        }
        if self.set_light(handle, on, depth) {
            LightOutcome::Changed
        } else {
            LightOutcome::Unchanged
        }
    }

    /// Sets one light component, marking it dirty on a real change.
    fn set_light(&mut self, handle: EntityHandle, on: bool, depth: u8) -> bool {
        if self.panel_owns_light(handle) {
            return false;
        }
        let effective = self.request_circuit_light(handle, on);
        let members = self
            .light_circuits
            .iter()
            .find(|members| members.contains(&handle))
            .cloned()
            .unwrap_or_else(|| vec![handle]);
        let mut changed = false;
        for member in members {
            changed |= self.set_single_light(member, effective, depth);
        }
        changed
    }

    pub(super) fn set_single_light(&mut self, handle: EntityHandle, on: bool, depth: u8) -> bool {
        let Some(light) = self.components.lights.get(handle).copied() else {
            return false;
        };
        if !light.switchable {
            warn_once(
                "light-not-switchable",
                "[entities] `set_light` needs a switchable light target".to_string(),
            );
            return false;
        }
        if light.enabled == on {
            return false;
        }
        let id = self.id_of(handle).map_or_default(str::to_string);
        if let Some(entry) = self.components.lights.get_mut(handle) {
            entry.enabled = on;
            entry.dirty = true;
        }
        let _event_queued = self.emit_state(&id, "light", StateValue::Bool(on), None, depth);
        true
    }

    fn set_enabled_by_id(&mut self, id: &str, enable: bool, depth: u8) -> bool {
        let Some(handle) = self.handle_of(id) else {
            return false;
        };
        let mut changed = self.set_guest_enabled(id, enable);
        changed |= self.set_feltling_enabled(id, enable);
        changed |= self
            .components
            .interactables
            .get_mut(handle)
            .is_some_and(|entry| {
                let before = entry.enabled;
                entry.enabled = enable;
                before != enable
            });
        let audio_changed = self.components.audio.get_mut(handle).is_some_and(|entry| {
            let before = entry.enabled;
            entry.enabled = enable;
            before != enable
        });
        if audio_changed {
            if enable {
                self.queue_audio_start(handle);
            } else {
                self.queue_audio_stop(handle);
            }
        }
        changed |= audio_changed;
        changed |= self
            .components
            .balloons
            .get_mut(handle)
            .is_some_and(|entry| {
                let before = entry.enabled;
                entry.enabled = enable;
                before != enable
            });
        changed |= self.components.glows.get_mut(handle).is_some_and(|entry| {
            let before = entry.enabled;
            entry.enabled = enable;
            before != enable
        });
        changed |= self.components.steam.get_mut(handle).is_some_and(|entry| {
            let before = entry.enabled;
            entry.enabled = enable;
            before != enable
        });
        if let Some(effect) = self
            .components
            .steam
            .get(handle)
            .and_then(|steam| steam.effect)
        {
            self.commands.push(WorldCommand::SetEffectEnabled {
                index: effect,
                enabled: enable,
            });
        }
        let water_changed = self
            .components
            .water
            .get(handle)
            .is_some_and(|entry| entry.enabled != enable);
        changed |= self.components.water.get_mut(handle).is_some_and(|entry| {
            let before = entry.enabled;
            entry.enabled = enable;
            before != enable
        });
        if water_changed && let Some(index) = self.water_volume_index(handle) {
            self.commands.push(WorldCommand::SetWaterEnabled {
                index,
                enabled: enable,
            });
        }
        changed |= self
            .components
            .animations
            .get_mut(handle)
            .is_some_and(|entry| {
                let before = entry.playing;
                entry.playing = enable;
                before != enable
            });
        if self
            .components
            .lights
            .get(handle)
            .is_some_and(|light| light.switchable && light.enabled != enable)
            && self.set_light(handle, enable, depth)
        {
            changed = true;
        }
        if changed {
            self.rebuild_interactables_from_tables();
            self.sync_feltling_interactables();
            self.rebuild_entity_frames();
            let _event_queued =
                self.emit_state(id, "enabled", StateValue::Bool(enable), None, depth);
        }
        changed
    }

    pub(super) fn clear_scripted_poses(&mut self) {
        self.animation_overrides.clear();
        self.scripted_poses.clear();
    }

    fn set_animation_cue(&mut self, instance_id: &str, clip: &str, looped: bool, toggle: bool) {
        if let Some(&slot) = self.fixed_mechanisms.escalator_slots.get(instance_id)
            && let Some(escalator) = self.fixed_mechanisms.escalators.get_mut(slot)
        {
            if clip == crate::engine::escalator::CLIP {
                escalator.power(toggle);
            }
            return;
        }
        if let Some(feltling) = self
            .feltlings
            .iter_mut()
            .find(|actor| actor.state.id == instance_id)
        {
            let _accepted = feltling.request_animation(clip, looped, toggle);
            return;
        }
        if self
            .ai
            .agents()
            .iter()
            .any(|agent| agent.instance_id == instance_id)
        {
            let _owned = self.scripted_poses.insert(instance_id.to_string());
        }
        if let Some(door) = self
            .fixed_mechanisms
            .animated_doors
            .iter_mut()
            .find(|door| door.id == instance_id)
        {
            let _accepted = door.request(clip, toggle);
            return;
        }
        let next = if toggle {
            let current = self
                .animation_overrides
                .iter()
                .rev()
                .find(|(id, _)| id == instance_id)
                .and_then(|(_, cue)| {
                    if let PoseCue::Scrub { target, name: _ } = cue {
                        Some(*target)
                    } else {
                        None
                    }
                });
            let target = match current {
                Some(target) if target >= 0.5 => 0.0,
                Some(_) | None => 1.0,
            };
            PoseCue::Scrub {
                name: clip.to_string(),
                target,
            }
        } else {
            PoseCue::Clip {
                name: clip.to_string(),
                once: !looped,
                paused: false,
            }
        };
        if let Some(entry) = self
            .animation_overrides
            .iter_mut()
            .rev()
            .find(|(id, _)| id == instance_id)
        {
            entry.1 = next;
        } else {
            self.animation_overrides
                .push((instance_id.to_string(), next));
        }
        if let Some(handle) = self.handle_of(instance_id)
            && let Some(animation) = self.components.animations.get_mut(handle)
        {
            clip.clone_into(&mut animation.clip);
            animation.looped = looped;
            animation.playing = true;
        }
    }

    /// The authored water-volume index of a water entity, when it has one.
    pub(super) fn water_volume_index(&self, handle: EntityHandle) -> Option<u32> {
        let _configured_get = self.components.water.get(handle)?;
        let id = self.id_of(handle)?;
        let index = id.strip_prefix("water_")?.parse::<u32>().ok()?;
        index.checked_sub(1)
    }

    /// Evaluates one condition against the current world.
    #[must_use]
    pub fn condition_holds(&self, condition: &ConditionDef) -> bool {
        events::evaluate(condition, &WorldConditionView { world: self })
    }

    pub(super) fn compact_bindings(&mut self) {
        if self.binding_index_state == BindingIndexState::Current {
            return;
        }
        self.binding_index_state = BindingIndexState::Current;
        self.bindings
            .retain(|binding| self.store.contains(binding.owner));
        self.bindings_by_owner.clear();
        self.cooling_bindings.clear();
        for (index, binding) in self.bindings.iter().enumerate() {
            self.bindings_by_owner
                .entry(binding.owner)
                .or_default()
                .push(index);
            if binding.cooldown_remaining > 0.0 {
                self.cooling_bindings.push(index);
            }
        }
    }

    // ---- spawns --------------------------------------------------------

    fn spawn_entity(
        &mut self,
        point: Option<&str>,
        template: Option<&str>,
        group: Option<&str>,
        name: Option<&str>,
        depth: u8,
    ) -> Result<EntityHandle, SpawnError> {
        let point_id = point
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or(SpawnError::MissingTarget)?;
        let Some(authored_point) = self
            .spawn_points
            .iter()
            .find(|candidate| candidate.id == point_id)
            .cloned()
        else {
            return Err(SpawnError::MissingTarget);
        };
        self.spawn_at_point(&authored_point, template, group, name, depth)
    }

    pub(super) fn spawn_at_point(
        &mut self,
        authored_point: &spawn::SpawnPointDef,
        template: Option<&str>,
        group: Option<&str>,
        name: Option<&str>,
        depth: u8,
    ) -> Result<EntityHandle, SpawnError> {
        let template_id = template
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or(authored_point.template.as_str());
        let Some(authored_template) = self
            .templates
            .iter()
            .find(|candidate| candidate.id == template_id)
        else {
            return Err(SpawnError::MissingTarget);
        };
        let spawn_template = authored_template.clone();
        self.spawn_from_template(authored_point, &spawn_template, group, name, depth)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "keep spawn admission and publication together"
    )]
    pub(super) fn spawn_from_template(
        &mut self,
        authored_point: &spawn::SpawnPointDef,
        spawn_template: &spawn::SpawnTemplateDef,
        group: Option<&str>,
        name: Option<&str>,
        depth: u8,
    ) -> Result<EntityHandle, SpawnError> {
        let group_id = group
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .or_else(|| authored_point.group.clone());
        let group_index = match group_id.as_deref() {
            Some(id) => Some(
                self.spawn_groups
                    .index_of(id)
                    .ok_or(SpawnError::MissingTarget)?,
            ),
            None => None,
        };
        if let Some(index) = group_index
            && !self.spawn_groups.admits(index)
        {
            let group_name = self
                .spawn_groups
                .at(index)
                .map_or("?", |spawn_group| spawn_group.def.id.as_str());
            return Err(SpawnError::Refused(format!(
                "spawn group `{group_name}` already has a live member"
            )));
        }
        if self.live_spawns.len() >= spawn::MAX_LIVE_SPAWNS {
            return Err(SpawnError::Refused(format!(
                "the live-spawn budget ({}) is exhausted",
                spawn::MAX_LIVE_SPAWNS
            )));
        }
        if self.spawns_this_tick >= spawn::MAX_SPAWNS_PER_TICK {
            return Err(SpawnError::Refused(format!(
                "the per-tick spawn budget ({}) is exhausted",
                spawn::MAX_SPAWNS_PER_TICK
            )));
        }
        if spawn_template.model.trim().is_empty()
            || !spawn_template.scale.is_finite()
            || spawn_template.scale <= 0.0
        {
            return Err(SpawnError::Refused(
                "the template has no usable model or scale".to_string(),
            ));
        }
        let base_y = authored_point
            .y
            .filter(|y| y.is_finite())
            .unwrap_or_else(|| {
                self.floor
                    .walk_height_at(authored_point.x, authored_point.z)
                    .unwrap_or(0.0)
            });
        let runtime_name = name
            .map(str::trim)
            .filter(|candidate_name| !candidate_name.is_empty())
            .map_or_else(
                || format!("{}#{}", authored_point.id, self.next_dynamic_key),
                str::to_string,
            );
        if self.names.contains(&runtime_name) {
            return Err(SpawnError::Refused(format!(
                "runtime name `{runtime_name}` is already live"
            )));
        }
        let handle = self.store.insert();
        let _ = self
            .names
            .insert(EntityId::new(runtime_name.clone()), handle);
        let _previous_value = self.components.transforms.insert(
            handle,
            Transform {
                position: Vec3::new(authored_point.x, base_y, authored_point.z),
                yaw_degrees: authored_point.yaw_degrees,
                scale: spawn_template.scale,
            },
        );
        drop(self.components.renderables.insert(
            handle,
            Renderable {
                model: spawn_template.model.clone(),
                character_texture: spawn_template.character_texture.clone(),
                material: None,
                visible: true,
                shadow_only: spawn_template.shadow_only,
                dynamic: true,
            },
        ));
        if let Some(seconds) = spawn_template
            .lifetime_seconds
            .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        {
            let _previous_value_2 = self.components.lifetimes.insert(
                handle,
                Lifetime {
                    remaining: Some(seconds),
                    despawn: true,
                },
            );
        }
        self.apply_component_defs(handle, &runtime_name, &spawn_template.components, None);
        self.resolve_bindings_for(handle, &spawn_template.bindings);
        self.resolve_bindings_for(handle, &authored_point.bindings);
        self.spawns_this_tick = self.spawns_this_tick.saturating_add(1);
        let key = self.next_dynamic_key;
        self.next_dynamic_key = self.next_dynamic_key.saturating_add(1);
        self.dynamic_keys.push((handle, key));
        self.live_spawns.push(handle);
        self.queue_audio_start(handle);
        if let Some(index) = group_index {
            let _ = self.spawn_groups.occupy(index, handle);
        }
        self.commands.push(WorldCommand::SpawnDynamic {
            entity: key,
            model: spawn_template.model.clone(),
            character_texture: spawn_template.character_texture.clone(),
            position: Vec3::new(authored_point.x, base_y, authored_point.z),
            yaw_degrees: authored_point.yaw_degrees,
            scale: spawn_template.scale,
        });
        let _event_queued = self.emit_depth(
            EventKind::Spawn,
            handle,
            &runtime_name,
            Some(handle),
            depth.saturating_add(1),
        );
        self.register_spawned_ai(handle, &runtime_name);
        if let Some(transform) = self.components.transforms.get(handle) {
            self.authored_transforms.push((handle, *transform));
        }
        if self.lifecycle.paths.get(&authored_point.id).is_some() {
            let _started = self.assign_route(handle, &runtime_name, &authored_point.id);
        }
        self.note_stimulus(
            Vec3::new(authored_point.x, base_y, authored_point.z),
            7.0,
            "spawn",
            Some(handle),
        );
        Ok(handle)
    }

    fn despawn_target(&mut self, target: &str) -> bool {
        if target.is_empty() {
            return false;
        }
        if let Some(handle) = self.handle_of(target) {
            return self.despawn_handle(handle);
        }
        if let Some(index) = self.spawn_groups.index_of(target)
            && let Some(handle) = self.spawn_groups.at(index).and_then(|group| group.live)
        {
            return self.despawn_handle(handle);
        }
        false
    }

    /// Removes one runtime entity and every trace of it.
    pub(super) fn despawn_handle(&mut self, handle: EntityHandle) -> bool {
        if !self.store.contains(handle) {
            return false;
        }
        let id = self.id_of(handle).map(str::to_string);
        if self.lifecycle.actors.contains_key(&handle) {
            if let Some(target) = id {
                self.dispatch_scope(&[target], Some(false), &mut DispatchReport::default());
                return true;
            }
            return false;
        }
        if self.retire_guest(handle) || self.retire_feltling(handle) {
            if let Some(target) = id.filter(|candidate| self.physics_actors.contains_key(candidate))
            {
                self.commands.push(WorldCommand::RetireRagdoll { target });
            }
            let removed = self.remove_entity_handle(handle);
            self.rebuild_entity_frames();
            return removed;
        }
        let dynamic = self
            .components
            .renderables
            .get(handle)
            .is_some_and(|renderable| renderable.dynamic);
        if !dynamic {
            warn_once(
                "despawn-static",
                format!(
                    "[entities] `{}` is fixed geometry and cannot be despawned",
                    id.as_deref().unwrap_or("entity")
                ),
            );
            return false;
        }
        if let Some(key) = self.dynamic_key(handle) {
            self.commands.push(WorldCommand::DespawnDynamic {
                entity: key,
                instance_id: id.unwrap_or_default(),
            });
        }
        self.remove_entity_handle(handle)
    }

    /// Releases component ownership after the caller handles render lifetime.
    /// Binding slots stay stable until the current event wave has finished.
    pub(super) fn remove_entity_handle(&mut self, handle: EntityHandle) -> bool {
        drop(self.trigger_loops.remove(&handle));
        let _retired_guest = self.retire_guest(handle);
        let _retired_feltling = self.retire_feltling(handle);
        let id = self.id_of(handle).map(str::to_string);
        if self.components.audio.contains(handle)
            && let Some(key) = self.dynamic_key(handle).or_else(|| self.stable_key(handle))
        {
            self.commands.push(WorldCommand::StopSound { entity: key });
        }
        self.sequence_runs.retain(|run| run.owner != handle);
        self.moves.retain(|goal| goal.entity != handle);
        self.dynamic_keys
            .retain(|(candidate, _)| *candidate != handle);
        self.live_spawns.retain(|candidate| *candidate != handle);
        self.authored_physics
            .retain(|candidate| *candidate != handle);
        self.authored_transforms
            .retain(|(candidate, _)| *candidate != handle);
        self.authored_lights
            .retain(|(candidate, _)| *candidate != handle);
        self.authored_states
            .retain(|(candidate, _)| *candidate != handle);
        self.authored_interactions
            .retain(|(candidate, _, _)| *candidate != handle);
        self.authored_audio
            .retain(|(candidate, _)| *candidate != handle);
        for circuit in &mut self.light_circuits {
            circuit.retain(|candidate| *candidate != handle);
        }
        self.light_circuits.retain(|circuit| !circuit.is_empty());
        for circuit in &mut self.circuit_power {
            circuit.members.retain(|candidate| *candidate != handle);
            circuit.switches.retain(|candidate| *candidate != handle);
        }
        self.circuit_power
            .retain(|circuit| !circuit.members.is_empty());
        self.stimuli
            .retain(|stimulus| stimulus.source != Some(handle));
        let _release_status = self.spawn_groups.release(handle);
        let _removed_value = self.ai.remove(handle);
        if let Some(removed_id) = id {
            self.release_route(&removed_id);
            self.trigger_index.forget(handle, &removed_id);
            drop(self.physics_actors.remove(&removed_id));
            let _released_pose = self.scripted_poses.remove(&removed_id);
            self.animation_overrides
                .retain(|(candidate, _)| candidate != &removed_id);
            let _removed_value_2 = self.names.remove(&removed_id);
        }
        if self.bindings_by_owner.contains_key(&handle) {
            self.binding_index_state = BindingIndexState::NeedsCompaction;
        }
        self.components.remove_all(handle);
        self.rebuild_interactables_from_tables();
        self.store.remove(handle)
    }
}

/// How a light request resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LightOutcome {
    /// The light changed state.
    Changed,
    /// The request was valid but the state already matched.
    Unchanged,
    /// The target has a light that cannot be switched.
    NotSwitchable,
    /// The target is not a light.
    NotALight,
}

/// Why a spawn did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SpawnError {
    /// A named point, template or group does not exist.
    MissingTarget,
    /// The spawn is well-formed but the world refused it.
    Refused(String),
}

/// The condition view the world answers through.
struct WorldConditionView<'a> {
    world: &'a EntityWorld,
}

impl ConditionView for WorldConditionView<'_> {
    fn state(&self, target: &str, name: &str) -> Option<StateValue> {
        let handle = self.world.handle_of(target)?;
        self.world
            .components
            .states
            .get(handle)
            .and_then(|state| state.get(name).cloned())
    }

    fn enabled(&self, target: &str) -> Option<bool> {
        let handle = self.world.handle_of(target)?;
        if let Some(interactable) = self.world.components.interactables.get(handle) {
            return Some(interactable.enabled);
        }
        if let Some(light) = self.world.components.lights.get(handle) {
            return Some(light.enabled);
        }
        if let Some(steam) = self.world.components.steam.get(handle) {
            return Some(steam.enabled);
        }
        if let Some(water) = self.world.components.water.get(handle) {
            return Some(water.enabled);
        }
        if let Some(animation) = self.world.components.animations.get(handle) {
            return Some(animation.playing);
        }
        if let Some(audio) = self.world.components.audio.get(handle) {
            return Some(audio.enabled);
        }
        None
    }

    fn locked(&self, target: &str) -> Option<bool> {
        self.world.door_status(target).map(|status| status.locked)
    }

    fn door_open(&self, target: &str) -> Option<bool> {
        self.world
            .door_status(target)
            .map(|status| status.phase == DoorPhase::Open)
    }

    fn sequence_running(&self, target: &str) -> Option<bool> {
        let handle = self.world.handle_of(target)?;
        Some(
            self.world
                .components
                .sequences
                .get(handle)
                .is_some_and(|control| control.running),
        )
    }
}
