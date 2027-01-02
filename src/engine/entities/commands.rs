//! Queued world effects, event records and per-dispatch results.

use super::events::{EventKind, EventRecord};
use super::id::EntityHandle;
use super::{EntityWorld, logic};
use glam::Vec3;

/// A same-package destination together with how the player should arrive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LevelTransition {
    Script(String),
    Linked(logic::LinkedArrival),
    Elevator(crate::engine::elevator::LevelDeparture),
}

impl LevelTransition {
    #[must_use]
    pub fn level(&self) -> &str {
        match self {
            Self::Script(level) => level,
            Self::Linked(arrival) => &arrival.level,
            Self::Elevator(departure) => &departure.level,
        }
    }
}

/// One renderer/audio command produced by the world.
#[derive(Clone, Debug, PartialEq)]
pub enum WorldCommand {
    /// Recreate or withdraw a placed actor, including its native body.
    ActorMembership {
        id: String,
        active: bool,
    },
    /// Presentation for the one committed simulation shot.
    NpcPistolShot {
        source: String,
        target: String,
        origin: Vec3,
        aim: Vec3,
    },
    /// Apply to the application-owned player state.
    PlayerHealth {
        action: crate::engine::health::HealthAction,
    },
    SaveCheckpoint {
        name: String,
    },
    ResumeCheckpoint,
    PlayerForm {
        model: Option<String>,
        scale: f32,
    },
    /// Bounded explanation which the player can dismiss without resetting.
    ShowMessage {
        title: String,
        lines: Vec<String>,
    },
    /// Normal native subtitle and its exact pair of hold participants.
    ShowConversation {
        actors: [EntityHandle; 2],
        title: String,
        line: String,
    },
    /// Concise authored win/death feedback, consumed by the native player.
    EndRun {
        won: bool,
        title: String,
        detail: String,
    },
    /// Request a same-package destination; the player owns asynchronous loading.
    ChangeLevel(LevelTransition),
    /// Presentation-only impact; never changes collision, lights or gameplay.
    Blood {
        emission: crate::engine::render::BloodEmission,
    },
    /// Restore one authored physics group's starting poses and clear momentum.
    ResetPhysicsGroup {
        group: String,
    },
    MannequinPins {
        group: String,
        enabled: Option<bool>,
        target: String,
    },
    /// Activate dormant members of an authored physical group.
    ActivatePhysicsGroup {
        group: String,
    },
    RetireRagdoll {
        target: String,
    },
    Ragdoll {
        target: String,
        enabled: bool,
        velocity: [f32; 3],
    },
    AiPutdown {
        token: crate::engine::ai::controller::OperationToken,
        contact: [f32; 3],
    },
    AiUse {
        token: crate::engine::ai::controller::OperationToken,
        point: crate::engine::ai::authoring::UsePoint,
    },
    AiPickup {
        token: crate::engine::ai::controller::OperationToken,
        item: String,
    },
    /// Atomically claim the authored carry contract's exact held item.
    HandoffItem {
        target: String,
    },
    /// Return this actor's original carried item to physical simulation at its live socket.
    ReleaseItem {
        target: String,
    },
    /// Hide an accepted carry assembly only after whole-geometry occlusion.
    RetireHidden {
        target: String,
    },
    /// Select one of the two prepared, map-authored weather configurations.
    SetWeatherAlternate {
        /// True selects `weather_alternate`; false restores `weather`.
        alternate: bool,
    },
    /// Ease between the prepared weather endpoints; manual changes stop cycles.
    SetWeatherStrength {
        strength: f32,
        transition_seconds: f32,
    },
    /// Resume or stop the level's optional authored cycle.
    SetWeatherCycle {
        enabled: bool,
    },
    /// Spawn a runtime dynamic object for `entity` (its runtime key).
    SpawnDynamic {
        /// The entity's runtime render key.
        entity: u64,
        /// Catalogue model id.
        model: String,
        character_texture: Option<String>,
        /// World position of the base.
        position: Vec3,
        /// Yaw in degrees.
        yaw_degrees: f32,
        /// Uniform scale.
        scale: f32,
    },
    /// Remove a runtime dynamic object.
    DespawnDynamic {
        /// The entity's runtime render key.
        entity: u64,
        /// The runtime instance id, so the frame loop can also release a
        /// runtime character the key belonged to.
        instance_id: String,
    },
    /// Move an existing runtime dynamic object.
    SetDynamicTransform {
        /// The entity's runtime render key.
        entity: u64,
        /// New world position.
        position: Vec3,
        /// New yaw in degrees.
        yaw_degrees: f32,
    },
    /// Select a runtime dynamic object's emission scale.
    SetDynamicEmission {
        /// The entity's runtime render key.
        entity: u64,
        /// Emission scale; `0.0` turns the object's emission off.
        scale: f32,
    },
    /// Start or update a sound.
    PlaySound {
        /// The emitter entity's runtime key.
        entity: u64,
        /// Sound asset id.
        sound: String,
        /// Linear gain.
        gain: f32,
        /// Loop until stopped.
        looped: bool,
        /// Whether playback follows simulation time or real time.
        time_domain: crate::engine::audio::TimeDomain,
    },
    /// Stop a sound.
    StopSound {
        /// The emitter entity's runtime key.
        entity: u64,
    },
    /// Enable or disable one authored effect emitter.
    SetEffectEnabled {
        /// Authored index in the level's `effects` array.
        index: u32,
        /// New state.
        enabled: bool,
    },
    /// Enable or disable one authored water volume's sampling.
    SetWaterEnabled {
        /// Authored index in the level's `water` array.
        index: u32,
        /// New state.
        enabled: bool,
    },
}

/// What one action batch or one tick did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchReport {
    /// A local press could not be admitted even for deferred dispatch.
    pub interaction_refused: bool,
    /// Actions executed.
    pub actions_run: usize,
    /// Labels toggled on, summed over the batch.
    pub labels_shown: usize,
    /// Labels toggled off, summed over the batch.
    pub labels_hidden: usize,
    /// True when an action returned the player to the authored spawn.
    pub player_reset: bool,
    /// Actions skipped because their explicit `target` names no entity.
    pub missing_targets: usize,
    /// Actions skipped because the engine cannot perform them on that target.
    pub unsupported: usize,
    /// Animation cues started on placed entities, summed over the batch.
    pub animations_started: usize,
    /// Door leaves the batch requested to open, close or flip.
    pub doors_acted: usize,
    /// Light fixtures the batch switched on or off.
    pub lights_toggled: usize,
    /// Entities spawned by the batch.
    pub spawned: usize,
    /// Entities despawned by the batch.
    pub despawned: usize,
    /// Sequences started by the batch.
    pub sequences_started: usize,
    /// Timers started or stopped by the batch.
    pub timers_changed: usize,
    /// Object moves started by the batch.
    pub objects_moved: usize,
    /// Material variants selected by the batch.
    pub materials_changed: usize,
    /// Sound requests issued by the batch.
    pub sounds: usize,
}

impl DispatchReport {
    /// Number of label toggles, whichever direction.
    #[must_use]
    pub const fn labels_toggled(&self) -> usize {
        self.labels_shown.saturating_add(self.labels_hidden)
    }
}

/// Counters a tick reports to the frame loop.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldTick {
    /// Events processed this tick.
    pub events_processed: usize,
    /// Events dropped because a budget was exhausted.
    pub events_dropped: usize,
    /// Actions executed this tick.
    pub actions_run: usize,
    /// Door state requests changed by bindings this tick.
    pub doors_acted: usize,
    /// Light controllers changed by bindings this tick, for action feedback.
    pub lights_toggled: usize,
    /// Authored playback requests, including those from child bindings.
    pub sounds: usize,
    /// Sequences that completed this tick.
    pub sequences_completed: usize,
    /// Entities spawned this tick.
    pub spawned: usize,
    /// Entities despawned this tick.
    pub despawned: usize,
    /// Actions skipped because their explicit target named no live entity.
    pub missing_targets: usize,
    /// Actions the engine could not perform on their target.
    pub unsupported: usize,
    /// Labels shown by bindings this tick.
    pub labels_shown: usize,
    /// Labels hidden by bindings this tick.
    pub labels_hidden: usize,
    /// True when an action asked to return the player to the authored spawn.
    pub player_reset: bool,
    /// True when an entity frame changed and the renderer must be fed again.
    pub frames_dirty: bool,
}

impl WorldTick {
    /// Keep automatic callbacks and event bindings on the same action accounting.
    pub(super) const fn record_dispatch(&mut self, report: &DispatchReport) {
        self.actions_run = self.actions_run.saturating_add(report.actions_run);
        self.doors_acted = self.doors_acted.saturating_add(report.doors_acted);
        self.lights_toggled = self.lights_toggled.saturating_add(report.lights_toggled);
        self.sounds = self.sounds.saturating_add(report.sounds);
        self.spawned = self.spawned.saturating_add(report.spawned);
        self.despawned = self.despawned.saturating_add(report.despawned);
        self.missing_targets = self.missing_targets.saturating_add(report.missing_targets);
        self.unsupported = self.unsupported.saturating_add(report.unsupported);
        self.labels_shown = self.labels_shown.saturating_add(report.labels_shown);
        self.labels_hidden = self.labels_hidden.saturating_add(report.labels_hidden);
        self.frames_dirty |=
            report.animations_started > 0 || report.spawned > 0 || report.despawned > 0;
        self.player_reset |= report.player_reset;
    }
}

impl EntityWorld {
    pub(super) fn discard_scene_commands(&mut self) {
        self.commands.retain(|command| {
            !matches!(
                command,
                WorldCommand::PlayerForm { model: _, scale: _ }
                    | WorldCommand::PlayerHealth { action: _ }
                    | WorldCommand::Blood { emission: _ }
                    | WorldCommand::ShowMessage { title: _, lines: _ }
                    | WorldCommand::ShowConversation {
                        actors: _,
                        title: _,
                        line: _
                    }
                    | WorldCommand::Ragdoll {
                        target: _,
                        enabled: _,
                        velocity: _
                    }
                    | WorldCommand::ReleaseItem { target: _ }
                    | WorldCommand::AiPutdown {
                        token: _,
                        contact: _
                    }
                    | WorldCommand::AiUse { token: _, point: _ }
                    | WorldCommand::AiPickup { token: _, item: _ }
                    | WorldCommand::HandoffItem { target: _ }
                    | WorldCommand::RetireHidden { target: _ }
                    | WorldCommand::RetireRagdoll { target: _ }
                    | WorldCommand::SaveCheckpoint { name: _ }
                    | WorldCommand::ResumeCheckpoint
                    | WorldCommand::SetEffectEnabled {
                        index: _,
                        enabled: _
                    }
                    | WorldCommand::SetWaterEnabled {
                        index: _,
                        enabled: _
                    }
                    | WorldCommand::ChangeLevel(_)
                    | WorldCommand::EndRun {
                        won: _,
                        title: _,
                        detail: _
                    }
            )
        });
    }

    #[must_use]
    pub fn permits_transition(&self, level: &str) -> bool {
        self.transition_targets.contains(level)
    }

    // The first queued transition owns this command batch, in dispatch order.
    pub(super) fn queue_level_transition(
        commands: &mut Vec<WorldCommand>,
        transition: LevelTransition,
    ) -> bool {
        if commands
            .iter()
            .any(|command| matches!(command, WorldCommand::ChangeLevel(_)))
        {
            return false;
        }
        commands.push(WorldCommand::ChangeLevel(transition));
        true
    }

    /// Drains the render/audio commands produced since the last call.
    pub fn take_commands(&mut self) -> Vec<WorldCommand> {
        std::mem::take(&mut self.commands)
    }

    /// Every switch state that changed and has not been applied yet, as
    /// `(controller index, enabled)` pairs: fixtures first, then placed props.
    pub fn take_light_toggles(&mut self) -> Vec<(usize, bool)> {
        let mut toggles = Vec::new();
        let mut dirty: Vec<(EntityHandle, usize, bool)> = Vec::new();
        for (handle, light) in self.components.lights.iter() {
            if !light.dirty {
                continue;
            }
            let Some(fixture) = light.fixture else {
                continue;
            };
            dirty.push((
                handle,
                usize::try_from(fixture).unwrap_or(usize::MAX),
                light.enabled,
            ));
        }
        for (handle, fixture, enabled) in dirty {
            if let Some(entry) = self.components.lights.get_mut(handle) {
                entry.dirty = false;
            }
            toggles.push((fixture, enabled));
        }
        toggles
    }

    /// Emits one event from `subject` at chain depth 0.
    pub fn emit(
        &mut self,
        kind: EventKind,
        subject: EntityHandle,
        key: &str,
        actor: Option<EntityHandle>,
    ) -> bool {
        self.emit_depth(kind, subject, key, actor, 0)
    }

    /// Emits an event with an explicit chain depth.
    pub(super) fn emit_depth(
        &mut self,
        kind: EventKind,
        subject: EntityHandle,
        key: &str,
        actor: Option<EntityHandle>,
        depth: u8,
    ) -> bool {
        let record = self.event_record(kind, subject, key, actor, depth);
        self.events.push(record)
    }

    pub(super) fn emit_terminal(
        &mut self,
        kind: EventKind,
        subject: EntityHandle,
        key: &str,
        actor: Option<EntityHandle>,
    ) -> bool {
        let record = self.event_record(kind, subject, key, actor, 1);
        self.events.push_terminal(record)
    }

    fn event_record(
        &self,
        kind: EventKind,
        subject: EntityHandle,
        key: &str,
        actor: Option<EntityHandle>,
        depth: u8,
    ) -> EventRecord {
        EventRecord {
            origin: actor
                .and_then(|handle| self.components.transforms.get(handle))
                .map(|pose| pose.position),
            generation: self.generation,
            kind,
            subject,
            key: key.to_string(),
            actor,
            depth,
            trigger_visit: None,
        }
    }
}
