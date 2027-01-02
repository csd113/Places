//! Actions, event bindings, conditions and their text limits.

use crate::engine::entities::components::StateValue;
use crate::engine::level::RouteControl;
use serde::{Deserialize, Serialize};

/// One map-authored action the interaction dispatcher can perform.
///
/// Actions are a closed, typed set — never an unrestricted script. They are
/// authored inside an event binding (`on: interact`, `on: enter_volume`, ...)
/// or as a sequence step, and executed in order by the single dispatcher. An
/// unknown `action` tag is a JSON parse error, and an action the engine cannot
/// perform on its target is a named validation error, so a map can never load
/// with a silently ignored effect.
///
/// A `target` names the entity the action acts on. Every target except
/// `reset_to_start`, `toggle_weather`, `spawn_entity` and `start_sequence` is `Option<String>`:
/// omitted means the acting entity (the entity that emitted the event, or the
/// entity a sequence runs on).
///
/// ```json
/// { "action": "toggle" }
/// { "action": "set_light", "target": "sauna_light", "on": false }
/// { "action": "start_sequence", "sequence": "sauna_warmup" }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ActionDef {
    /// Shared player/entity health operation.
    Health {
        target: crate::engine::health::HealthTarget,
        #[serde(rename = "change")]
        action: crate::engine::health::HealthAction,
    },
    /// Show a dismissible, optional authored explanation without advancing play.
    ShowMessage { title: String, lines: Vec<String> },
    /// One non-modal speech page with a shared, non-destructive AI hold.
    ShowConversation {
        actors: [String; 2],
        title: String,
        line: String,
    },
    /// Give an AI body a goal through the shared bounded planner and mover.
    Navigate {
        target: String,
        position: [f32; 3],
        /// Optional bounded scripted locomotion speed; omission uses ordinary walking.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed_mps: Option<f32>,
    },
    /// Submit/replace one shared task, or cancel its key when request is absent.
    AiSenses {
        target: String,
        rules: Vec<crate::engine::ai::authoring::SenseRule>,
    },
    AiPause {
        target: String,
        key: String,
        paused: bool,
    },
    AiTask {
        target: String,
        key: String,
        #[serde(default)]
        request: Option<Box<crate::engine::ai::authoring::TaskRequest>>,
    },
    /// Atomically accept the carry component's exact held item.
    HandoffItem { target: String },
    /// Return this actor's original carried item to physical simulation at its live socket.
    ReleaseItem { target: String },
    /// Request conservative whole-assembly occlusion before retirement.
    RetireHidden { target: String },
    /// End a run with concise feedback; the native player offers a fresh restart.
    EndRun {
        won: bool,
        title: String,
        detail: String,
    },
    /// Load a declared project level at its spawn or a named marker with selected flags.
    ChangeLevel {
        level: crate::engine::entities::logic::Destination,
    },
    /// Send a typed input to a reusable logic node.
    Signal {
        target: String,
        input: crate::engine::entities::logic::Input,
    },
    /// Invoke an exported project-local Luau handler through the bounded host.
    RunScript {
        script: crate::engine::project::ProjectPath,
        handler: String,
    },
    /// Drive a door or movable entity to its open end.
    Open {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Drive a door or movable entity to its closed end.
    Close {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Flip a door, light or any entity with a toggleable capability.
    Toggle {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Enable an entity: aiming, emission, animation and audio all resume.
    Enable {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Disable an entity without removing it.
    Disable {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Set the requested switch state. The circuit controller propagates
    /// the effective state to the fixture face and environmental lighting.
    SetLight {
        /// Light fixture or prop light entity id; omitted means the actor.
        #[serde(default)]
        target: Option<String>,
        /// True turns the light on.
        on: bool,
    },
    /// Select the level's alternate weather, or restore its authored default.
    ToggleWeather,
    /// Blend the authored weather endpoints, cancelling the optional cycle.
    SetWeatherStrength {
        /// 0 restores `weather`, 1 selects `weather_alternate`.
        strength: f32,
        /// Playing seconds to ease from the current strength; omission is instant.
        #[serde(default)]
        transition_seconds: f32,
    },
    /// Resume or stop the level's authored weather cycle.
    SetWeatherCycle { enabled: bool },
    /// Change the next-use prompt on an entity with an interactable component.
    SetPrompt {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
        /// Non-blank text shown beside the bound interaction key.
        prompt: String,
    },
    /// Lock a door: it refuses to open until unlocked.
    Lock {
        /// Door entity id; omitted means the actor.
        #[serde(default)]
        target: Option<String>,
    },
    /// Unlock a door.
    Unlock {
        /// Door entity id; omitted means the actor.
        #[serde(default)]
        target: Option<String>,
    },
    /// Play a named animation clip on a placed entity instance.
    ///
    /// A pose/one-shot clip (the default) holds its last pose until another
    /// action or a reset replaces it; `loop` keeps it cycling.
    PlayAnimation {
        /// Instance id of the actor; omitted means the acting instance.
        #[serde(default)]
        target: Option<String>,
        /// Clip name the animation system plays.
        #[serde(default)]
        clip: Option<String>,
        /// Repeat the clip instead of holding its last pose.
        #[serde(default, rename = "loop")]
        looped: bool,
    },
    /// Move a named clip of a placed prop to the opposite end of its timeline.
    ///
    /// The clip is *scrubbed*, not played: the runtime eases its time toward
    /// one end at a constant rate, so pressing again mid-movement reverses
    /// from the current pose without snapping or restarting at an endpoint.
    ToggleAnimation {
        /// Instance id of the actor; omitted means the acting instance.
        #[serde(default)]
        target: Option<String>,
        /// Clip name the toggle scrubs.
        #[serde(default)]
        clip: Option<String>,
    },
    /// Start a sound on an audio emitter.
    PlaySound {
        /// Entity id of the emitter; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
        /// Sound asset id; omitted uses the emitter's authored sound.
        #[serde(default)]
        sound: Option<String>,
        /// Loop until stopped.
        #[serde(default, rename = "loop")]
        looped: bool,
    },
    /// Stop a sound on an audio emitter.
    StopSound {
        /// Entity id of the emitter; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Select a named material variant on a runtime-visual entity.
    ///
    /// The only per-object runtime material property this renderer supports is
    /// the dynamic object's emission profile, so a material variant selects an
    /// emitted-light response (a screen that turns off, a sign that lights up).
    /// Only runtime material slots can change after scene installation.
    ChangeMaterial {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
        /// Variant name declared by the entity's `material` component.
        variant: String,
    },
    /// Move a runtime entity to a world position, collision-respecting.
    MoveObject {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
        /// Target world X.
        x: f32,
        /// Target world Y; omitted keeps the entity's current base height.
        #[serde(default)]
        y: Option<f32>,
        /// Target world Z.
        z: f32,
        /// Movement speed in m/s; omitted uses the entity's configured speed.
        #[serde(default)]
        speed: Option<f32>,
    },
    /// Write a typed state value.
    SetState {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
        /// State name.
        name: String,
        /// New value.
        value: StateValue,
    },
    /// Show or hide a placed instance's floating display name.
    ToggleLabel {
        /// Instance id; omitted means the acting instance.
        #[serde(default)]
        target: Option<String>,
    },
    /// Start a named sequence on an entity.
    StartSequence {
        /// Sequence id from the level's `sequences`.
        sequence: String,
        /// Entity the sequence controls; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Stop the sequence running on an entity.
    StopSequence {
        /// Entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Start or reconfigure a timer.
    StartTimer {
        /// Timer entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
        /// Period override in seconds.
        #[serde(default)]
        seconds: Option<f32>,
        /// Repeat override.
        #[serde(default)]
        repeat: Option<bool>,
    },
    /// Stop a timer without changing its period.
    StopTimer {
        /// Timer entity id; omitted means the acting entity.
        #[serde(default)]
        target: Option<String>,
    },
    /// Spawn one typed template at a point, optionally under a group.
    SpawnEntity {
        /// Spawn template id; omitted uses the point's own template.
        #[serde(default)]
        template: Option<String>,
        /// Spawn point id.
        #[serde(default)]
        point: Option<String>,
        /// Spawn group id; omitted uses the point's authored group.
        #[serde(default)]
        group: Option<String>,
        /// Runtime name for the spawned instance, so later actions can address
        /// it. Omitted derives `<point>#<n>`; a name already live fails the
        /// spawn with a diagnostic.
        #[serde(default)]
        name: Option<String>,
    },
    /// Change live membership without removing any authored placement.
    SetActive { targets: Vec<String>, active: bool },
    /// Restore just these owners, leaving the script VM and other owners intact.
    ResetScope { targets: Vec<String> },
    /// Drive a named runtime instance using an authored path.
    ActorRoute {
        target: String,
        #[serde(flatten)]
        control: RouteControl,
    },
    /// Despawn a runtime entity, a spawn group's live member, or a named spawn.
    DespawnEntity {
        /// Entity id, spawn group id or runtime name.
        target: String,
    },
    /// Return the player to the level's authored spawn and re-arm triggers.
    ResetToStart,
    /// Request a stable end-of-frame checkpoint in this enabled level.
    SaveCheckpoint { name: String },
    /// Reload this level's last compatible checkpoint through the normal loader.
    ResumeCheckpoint,
    /// Select a measured prop form; null restores the human body after clearance.
    PlayerForm {
        model: Option<String>,
        #[serde(default = "default_form_scale")]
        scale: f32,
    },
    /// Restore authored movable bodies in one reusable physics reset group.
    ResetPhysicsGroup {
        /// Group id declared by one or more authored movable physics props.
        group: String,
    },
    /// Transform a bowling group's ten pins into miniature articulated characters.
    MannequinPins {
        group: String,
        #[serde(default)]
        enabled: Option<bool>,
        /// Entity declaring the Boolean `miniatures` state for quest integration.
        target: String,
    },
    /// Transfer a supported skeleton to physics, or reset its authored behavior.
    Ragdoll {
        #[serde(default)]
        target: Option<String>,
        enabled: bool,
        #[serde(default)]
        velocity: [f32; 3],
    },
    /// Presentation-only finite impact ray and bounded secondary droplets.
    Blood {
        emission: crate::engine::render::BloodEmission,
    },
    /// Activate dormant movable bodies in one authored physics group.
    ActivatePhysicsGroup {
        /// Group id declared by authored movable physics props.
        group: String,
    },
}

/// # Errors
/// Guidance contains at most six bounded printable lines; no markup is executed.
pub fn validate_message(title: &str, lines: &[String]) -> Result<(), String> {
    if title.trim().is_empty()
        || title.len() > 80
        || title.chars().any(char::is_control)
        || lines.is_empty()
        || lines.len() > 6
        || lines.iter().any(|line| {
            line.trim().is_empty() || line.len() > 72 || line.chars().any(char::is_control)
        })
    {
        return Err(
            "Guidance requires a printable title and 1..=6 printable lines within 80/72 bytes"
                .into(),
        );
    }
    Ok(())
}

/// # Errors
/// Feedback is a bounded pair of printable lines, with no executable content.
pub fn validate_run_feedback(title: &str, detail: &str) -> Result<(), String> {
    for (text, maximum) in [(title, 80usize), (detail, 160usize)] {
        if text.trim().is_empty() || text.len() > maximum || text.chars().any(char::is_control) {
            return Err("Run feedback requires printable title/detail within 80/160 bytes".into());
        }
    }
    Ok(())
}

const fn default_form_scale() -> f32 {
    1.0
}

impl ActionDef {
    #[must_use]
    pub const fn uses_shared_ai(&self) -> bool {
        matches!(
            self,
            Self::AiTask {
                target: _,
                key: _,
                request: _
            } | Self::AiPause {
                target: _,
                key: _,
                paused: _
            } | Self::AiSenses {
                target: _,
                rules: _
            } | Self::ShowConversation {
                actors: _,
                title: _,
                line: _
            }
        )
    }

    /// The serialized tag of this action, for diagnostics.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "Exhaustive diagnostic tag table; one branch per serialized action preserves compiler coverage."
    )]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Health {
                target: _,
                action: _,
            } => "health",
            Self::ShowMessage { title: _, lines: _ } => "show_message",
            Self::ShowConversation {
                actors: _,
                title: _,
                line: _,
            } => "show_conversation",
            Self::Navigate {
                target: _,
                position: _,
                speed_mps: _,
            } => "navigate",
            Self::AiSenses {
                target: _,
                rules: _,
            } => "ai_senses",
            Self::AiPause {
                target: _,
                key: _,
                paused: _,
            } => "ai_pause",
            Self::AiTask {
                target: _,
                key: _,
                request: _,
            } => "ai_task",
            Self::HandoffItem { target: _ } => "handoff_item",
            Self::ReleaseItem { target: _ } => "release_item",
            Self::RetireHidden { target: _ } => "retire_hidden",
            Self::EndRun {
                won: _,
                title: _,
                detail: _,
            } => "end_run",
            Self::SaveCheckpoint { name: _ } => "save_checkpoint",
            Self::ResumeCheckpoint => "resume_checkpoint",
            Self::ChangeLevel { level: _ } => "change_level",
            Self::Signal {
                target: _,
                input: _,
            } => "signal",
            Self::RunScript {
                script: _,
                handler: _,
            } => "run_script",
            Self::Open { target: _ } => "open",
            Self::Close { target: _ } => "close",
            Self::Toggle { target: _ } => "toggle",
            Self::Enable { target: _ } => "enable",
            Self::Disable { target: _ } => "disable",
            Self::SetLight { target: _, on: _ } => "set_light",
            Self::ToggleWeather => "toggle_weather",
            Self::Ragdoll {
                target: _,
                enabled: _,
                velocity: _,
            } => "ragdoll",
            Self::Blood { emission: _ } => "blood",
            Self::MannequinPins {
                group: _,
                enabled: _,
                target: _,
            } => "mannequin_pins",
            Self::ResetPhysicsGroup { group: _ } => "reset_physics_group",
            Self::ActivatePhysicsGroup { group: _ } => "activate_physics_group",
            Self::SetWeatherStrength {
                strength: _,
                transition_seconds: _,
            } => "set_weather_strength",
            Self::SetWeatherCycle { enabled: _ } => "set_weather_cycle",
            Self::SetPrompt {
                target: _,
                prompt: _,
            } => "set_prompt",
            Self::Lock { target: _ } => "lock",
            Self::Unlock { target: _ } => "unlock",
            Self::PlayAnimation {
                target: _,
                clip: _,
                looped: _,
            } => "play_animation",
            Self::ToggleAnimation { target: _, clip: _ } => "toggle_animation",
            Self::PlaySound {
                target: _,
                sound: _,
                looped: _,
            } => "play_sound",
            Self::StopSound { target: _ } => "stop_sound",
            Self::ChangeMaterial {
                target: _,
                variant: _,
            } => "change_material",
            Self::MoveObject {
                target: _,
                x: _,
                y: _,
                z: _,
                speed: _,
            } => "move_object",
            Self::SetState {
                target: _,
                name: _,
                value: _,
            } => "set_state",
            Self::ToggleLabel { target: _ } => "toggle_label",
            Self::StartSequence {
                sequence: _,
                target: _,
            } => "start_sequence",
            Self::StopSequence { target: _ } => "stop_sequence",
            Self::StartTimer {
                target: _,
                seconds: _,
                repeat: _,
            } => "start_timer",
            Self::StopTimer { target: _ } => "stop_timer",
            Self::SpawnEntity {
                template: _,
                point: _,
                group: _,
                name: _,
            } => "spawn_entity",
            Self::SetActive {
                targets: _,
                active: _,
            } => "set_active",
            Self::ResetScope { targets: _ } => "reset_scope",
            Self::ActorRoute {
                target: _,
                control: _,
            } => "actor_route",
            Self::DespawnEntity { target: _ } => "despawn_entity",
            Self::ResetToStart => "reset_to_start",
            Self::PlayerForm { model: _, scale: _ } => "player_form",
        }
    }

    /// The explicit target this action names, if any.
    ///
    /// `None` means the action acts on the acting entity; `Some` must resolve
    /// on its own, exactly as validation promised.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "Exhaustive target projection keeps typed authoring validation and dispatch consistent; splitting enum arms would duplicate the action contract"
    )]
    pub fn target(&self) -> Option<&str> {
        match self {
            Self::Health {
                target: crate::engine::health::HealthTarget::Entity { id },
                action: _,
            } => Some(id),
            Self::Open { target }
            | Self::Close { target }
            | Self::Toggle { target }
            | Self::Enable { target }
            | Self::Disable { target }
            | Self::SetLight { target, on: _ }
            | Self::SetPrompt { target, prompt: _ }
            | Self::Lock { target }
            | Self::Unlock { target }
            | Self::PlayAnimation {
                target,
                clip: _,
                looped: _,
            }
            | Self::Ragdoll {
                target,
                enabled: _,
                velocity: _,
            }
            | Self::ToggleAnimation { target, clip: _ }
            | Self::PlaySound {
                target,
                sound: _,
                looped: _,
            }
            | Self::StopSound { target }
            | Self::ChangeMaterial { target, variant: _ }
            | Self::MoveObject {
                target,
                x: _,
                y: _,
                z: _,
                speed: _,
            }
            | Self::SetState {
                target,
                name: _,
                value: _,
            }
            | Self::ToggleLabel { target }
            | Self::StopSequence { target }
            | Self::StartTimer {
                target,
                seconds: _,
                repeat: _,
            }
            | Self::StopTimer { target }
            | Self::StartSequence {
                target,
                sequence: _,
            } => target.as_deref(),
            Self::Navigate {
                target,
                position: _,
                speed_mps: _,
            }
            | Self::AiSenses { target, rules: _ }
            | Self::AiPause {
                target,
                key: _,
                paused: _,
            }
            | Self::AiTask {
                target,
                key: _,
                request: _,
            }
            | Self::ReleaseItem { target }
            | Self::HandoffItem { target }
            | Self::RetireHidden { target }
            | Self::ActorRoute { target, control: _ }
            | Self::Signal { target, input: _ }
            | Self::MannequinPins {
                target,
                group: _,
                enabled: _,
            } => Some(target),
            Self::Health {
                target: crate::engine::health::HealthTarget::Player,
                action: _,
            }
            | Self::ShowMessage { title: _, lines: _ }
            | Self::ShowConversation {
                actors: _,
                title: _,
                line: _,
            }
            | Self::EndRun {
                won: _,
                title: _,
                detail: _,
            }
            | Self::ChangeLevel { level: _ }
            | Self::RunScript {
                script: _,
                handler: _,
            }
            | Self::SpawnEntity {
                template: _,
                point: _,
                group: _,
                name: _,
            }
            | Self::SetActive {
                targets: _,
                active: _,
            }
            | Self::ResetScope { targets: _ }
            | Self::DespawnEntity { target: _ }
            | Self::Blood { emission: _ }
            | Self::PlayerForm { model: _, scale: _ }
            | Self::ResetToStart
            | Self::SaveCheckpoint { name: _ }
            | Self::ResumeCheckpoint
            | Self::ResetPhysicsGroup { group: _ }
            | Self::ActivatePhysicsGroup { group: _ }
            | Self::ToggleWeather
            | Self::SetWeatherStrength {
                strength: _,
                transition_seconds: _,
            }
            | Self::SetWeatherCycle { enabled: _ } => None,
        }
    }
}

/// One typed condition a binding checks before running its actions.
///
/// A condition whose target does not exist evaluates false; the compiler
/// rejects an unknown target first, so a shipped map never relies on it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "check", rename_all = "snake_case")]
pub enum ConditionDef {
    /// The named state equals `value` exactly (same variant and value).
    State {
        /// Entity id.
        target: String,
        /// State name.
        name: String,
        /// Required value.
        equals: StateValue,
    },
    /// The target exists and is enabled.
    Enabled {
        /// Entity id.
        target: String,
    },
    /// The target exists and is disabled.
    Disabled {
        /// Entity id.
        target: String,
    },
    /// The target door is locked.
    Locked {
        /// Door entity id.
        target: String,
    },
    /// The target door is unlocked.
    Unlocked {
        /// Door entity id.
        target: String,
    },
    /// The target door is at its open end.
    DoorOpen {
        /// Door entity id.
        target: String,
    },
    /// The target door is at its closed end.
    DoorClosed {
        /// Door entity id.
        target: String,
    },
    /// A sequence is running on the target.
    SequenceRunning {
        /// Entity id.
        target: String,
    },
    /// No sequence is running on the target.
    SequenceIdle {
        /// Entity id.
        target: String,
    },
}

impl ConditionDef {
    /// The entity id this condition reads.
    #[must_use]
    pub fn target(&self) -> &str {
        match self {
            Self::State {
                target,
                name: _,
                equals: _,
            }
            | Self::Enabled { target }
            | Self::Disabled { target }
            | Self::Locked { target }
            | Self::Unlocked { target }
            | Self::DoorOpen { target }
            | Self::DoorClosed { target }
            | Self::SequenceRunning { target }
            | Self::SequenceIdle { target } => target,
        }
    }

    /// Stable diagnostic name of the check.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::State {
                target: _,
                name: _,
                equals: _,
            } => "state",
            Self::Enabled { target: _ } => "enabled",
            Self::Disabled { target: _ } => "disabled",
            Self::Locked { target: _ } => "locked",
            Self::Unlocked { target: _ } => "unlocked",
            Self::DoorOpen { target: _ } => "door_open",
            Self::DoorClosed { target: _ } => "door_closed",
            Self::SequenceRunning { target: _ } => "sequence_running",
            Self::SequenceIdle { target: _ } => "sequence_idle",
        }
    }
}

/// The authored name of one event kind.
///
/// The runtime [`crate::engine::entities::events::EventKind`] is the same vocabulary
/// without the authored spelling; `EventKind::parse` maps one to the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKindName {
    /// The player interacted with the entity.
    Interact,
    /// An eligible occupant entered the entity's trigger volume.
    EnterVolume,
    /// An eligible occupant left the entity's trigger volume.
    ExitVolume,
    /// One continuous eligible visit reached the configured duration.
    DwellVolume,
    /// A timer on the entity elapsed.
    Timer,
    /// One of the entity's typed states changed.
    ObjectState,
    /// A sequence on the entity completed or stopped.
    SequenceComplete,
    /// The entity was spawned.
    Spawn,
    /// An animation on the entity completed.
    AnimationComplete,
    /// An AI agent changed state.
    AiState,
    /// An AI agent caught its prey.
    Caught,
}

impl EventKindName {
    /// Stable lowercase name, matching the serialized spelling.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Interact => "interact",
            Self::EnterVolume => "enter_volume",
            Self::ExitVolume => "exit_volume",
            Self::DwellVolume => "dwell_volume",
            Self::Timer => "timer",
            Self::ObjectState => "object_state",
            Self::SequenceComplete => "sequence_complete",
            Self::Spawn => "spawn",
            Self::AnimationComplete => "animation_complete",
            Self::AiState => "ai_state",
            Self::Caught => "caught",
        }
    }
}

/// One authored event binding: `on <event>` (matching `key`) `when <conditions>`
/// run `<actions>`, at most `once` per run and no more often than
/// `cooldown_seconds`.
///
/// Bindings live on the entity that emits the event, so a map's wiring is
/// local: the switch's press lists what the press does, the volume's entry
/// lists what entering does. There is exactly one binding mechanism.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventBindingDef {
    /// Optional binding id, for diagnostics and disarm-by-name.
    #[serde(default)]
    pub id: Option<String>,
    /// The event kind this binding listens for.
    pub on: EventKindName,
    /// Optional event key filter: a timer fires with its id, a sequence with
    /// its id, an animation with its clip name. `None` accepts every key.
    #[serde(default)]
    pub key: Option<String>,
    /// Every condition must hold for the binding to run.
    #[serde(default)]
    pub when: Vec<ConditionDef>,
    /// Run at most once per run; a reset re-arms it.
    #[serde(default)]
    pub once: bool,
    /// Seconds after a run before this binding may run again.
    #[serde(default)]
    pub cooldown_seconds: f32,
    /// The actions one fire performs, in order.
    #[serde(default)]
    pub actions: Vec<ActionDef>,
}

/// Largest number of actions one event binding or one sequence step may
/// declare.
///
/// A bound, not a tuning knob: composition is allowed, but one event can never
/// fan out into unbounded work, and validation names the limit.
pub const MAX_ACTIONS_PER_SOURCE: usize = 8;

/// Largest number of bindings one entity may declare.
pub const MAX_BINDINGS_PER_ENTITY: usize = 16;
