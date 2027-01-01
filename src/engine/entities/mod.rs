//! The component-oriented entity runtime.
//!
//! One authored object (a prop, a door, a light fixture, a trigger volume, a
//! timer, a spawn point, an effect emitter) becomes one entity with a stable
//! authored id, a generation-checked runtime handle and a small set of typed
//! components. The world owns the component tables, the event queue, the
//! timers, the sequences and the spawn groups; the frame loop feeds it a delta
//! and player samples and drains the render commands it produces.
//!
//! ```text
//! LevelDef (authored)             EntityWorld (runtime)
//!   props/doors/lights/...  --->    EntityStore + component tables
//!   components/bindings        |    Events -> conditions -> Actions -> Commands
//!   sequences/timers/spawns    |    Doors / Interactables / Routes / Lights
//!                              v
//!                     render commands + dirty state -> frame loop
//! ```
//!
//! Identity is the authored id; a runtime [`EntityHandle`] is only ever
//! resolved through the store that issued it, so a queued event from an
//! unloaded world cannot address a coincidentally equal slot in a new one.
//! Actions never mutate while collections are being iterated: they enqueue
//! typed commands that the frame loop drains, and a despawn leaves its binding
//! entries inert (their owner handle goes stale) until the end-of-tick
//! compaction, so a binding index can never be invalidated mid-wave.

mod ai_runtime;
mod audio;
pub mod balloon;
pub mod carry;
pub mod checkpoint;
pub mod cinematics;
pub mod components;
pub mod developer;
mod electrical_panels;
mod elevators;
pub mod encounter;
mod environment_flags;
mod escalators;
mod event_dispatch;
pub mod events;
pub mod feltling;
mod feltlings;
mod guest_acoustics;
mod guest_lifecycle;
mod guest_sensing;
mod health;
pub(crate) mod horde;
pub mod id;
mod lifecycle;
mod light_power;
pub mod logic;
mod shared_lights;
pub(crate) use shared_lights::{SharedLight, SharedLighting};
pub mod npc_pistol;
pub mod passengers;
mod posed_actor_reset;
mod ragdoll;
mod sequence_runtime;
pub mod sequences;
pub mod spawn;
pub mod tall_guest;
pub mod timers;
pub mod volumes;

pub(crate) use volumes::ResolvedTriggerBody;
pub use volumes::TriggerItem;

use glam::Vec3;

use crate::engine::ai::{AiDef, AiOutcome, AiStimulus, AiTarget, AiTickContext, AiWorld};
use crate::engine::audio::AudioBus;
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::door::{DoorPhase, Doors};
use crate::engine::entity::{
    ENTITY_MIN_RADIUS_M, EntityFrame, EntityRoute, EntityRoutes, GlowCue, PoseCue, RouteState,
    RouteWorld,
};
use crate::engine::interact::{
    DEFAULT_INTERACTION_REACH_M, Interactable, InteractableSync, Interactables,
    MAX_INTERACTION_REACH_M, referenced_targets,
};
use crate::engine::level::{
    ActionDef, AnimatedEmissionDef, ComponentDef, ConditionDef, EventBindingDef, Ladders, LevelDef,
    LevelSurfaces, PROP_FALLBACK_SIZE, WalkableCeiling, WalkableFloor, WaterVolumes,
};
use crate::engine::logging;
use crate::engine::nav::NavMesh;
use crate::engine::spatial::rotated_half_extents;

use components::{
    Animation, AudioEmitter, Collider, ComponentTables, Fade, Glow,
    Interactable as InteractableComponent, Lifetime, Light, LightResponse, Material, NavAgent,
    NavObstacle, ObjectState, Renderable, SpawnPoint as SpawnPointComponent, StateValue, Steam,
    Transform, TriggerVolume, WaterVolumeCtl,
};
use events::{ConditionView, EventKind, EventQueue, EventRecord};
use id::{EntityHandle, EntityId, EntityNames, EntityStore};
use sequences::{SequenceRuntime, SequenceStepDef, Sequences};
use spawn::{SpawnGroups, SpawnPointDef, SpawnTemplateDef};
use timers::Timers;

/// Largest event-chain depth accepted, preserved across deferred tick tails.
pub const MAX_CHAIN_DEPTH: u32 = 16;

/// Largest number of events one tick may process across every wave.
pub const MAX_EVENTS_PER_TICK: usize = 256;

/// Default movement radius of a runtime entity that carries no collider.
pub const ENTITY_MOVE_RADIUS_M: f32 = 0.2;

/// Default speed of a `move_object` action with no authored speed, in m/s.
pub const DEFAULT_MOVE_SPEED_MPS: f32 = 1.5;

/// The world's view of the player and collision world for one tick.
pub struct WorldContext<'a> {
    /// Simulation delta in seconds, already clamped.
    pub delta_seconds: f32,
    /// Configured ordinary walking speed, independent of current hidden motion.
    pub player_walk_speed: f32,
    /// The player's feet at the start of the frame.
    pub feet_from: Vec3,
    /// The player's feet now.
    pub feet: Vec3,
    /// The player's eye now (stance-aware).
    pub eye: Vec3,
    /// The player's collision body height.
    pub body_height: f32,
    pub body_half: f32,
    pub form_model: Option<&'a str>,
    /// The static collision boxes.
    pub walls: &'a [WallAabb],
    /// The spatial index over `walls`.
    pub index: &'a CollisionIndex,
    /// The walkable floor sampler.
    pub floor: &'a WalkableFloor,
    /// The baked navigation mesh, when the installed package carries one.
    pub nav: Option<&'a NavMesh>,
}

/// A renderer-backed gameplay light observation, exposed for native diagnostics.
#[derive(Clone, Copy, Debug)]
pub struct LightResponseObservation<'a> {
    /// Authored or runtime instance id.
    pub instance_id: &'a str,
    /// Current base position.
    pub position: Vec3,
    /// Strongest visible body sample in incident-intensity units.
    pub intensity: f32,
    /// True while the beam or bounded release grace holds locomotion.
    pub active: bool,
}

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

/// One binding resolved against its owner entity.
#[derive(Clone, Debug, PartialEq)]
struct ResolvedBinding {
    /// The entity whose events this binding listens for.
    owner: EntityHandle,
    /// Authored binding id, for diagnostics.
    id: Option<String>,
    /// Event kind.
    on: EventKind,
    /// Optional event-key filter.
    key: Option<String>,
    /// Every condition must hold.
    when: Vec<ConditionDef>,
    /// Fire at most once per run.
    once: bool,
    /// Seconds between fires.
    cooldown_seconds: f32,
    /// The actions one fire runs.
    actions: Vec<ActionDef>,
    /// True once a `once` binding fired.
    fired: bool,
    /// Seconds until this binding may fire again.
    cooldown_remaining: f32,
}

/// One collision-respecting move in flight.
#[derive(Clone, Copy, Debug, PartialEq)]
struct MoveGoal {
    /// The moving entity.
    entity: EntityHandle,
    /// Target world position.
    target: Vec3,
    /// Speed in m/s.
    speed: f32,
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
    const fn record_dispatch(&mut self, report: &DispatchReport) {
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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum WeatherEndpoints {
    #[default]
    Absent,
    Discrete,
    Continuous,
}

#[derive(Default)]
struct ItemObstacles {
    all: Vec<WallAabb>,
    keys: Vec<u64>,
    locomotion: Vec<WallAabb>,
}

impl ItemObstacles {
    fn clear(&mut self) {
        self.all.clear();
        self.keys.clear();
        self.locomotion.clear();
    }
}

/// The whole runtime for one loaded world.
pub struct EntityWorld {
    health_settings: crate::engine::health::HealthSettings,
    encounter: Option<encounter::Encounter>,
    horde: Option<horde::Horde>,
    horde_peer: horde::Peers,
    tool_settings: crate::engine::tools::ToolSettings,
    mode_walk_speed: Option<f32>,
    health_events: Vec<crate::engine::health::HealthEvent>,
    checkpoint_entity_count: usize,
    transition_targets: std::collections::BTreeSet<String>,
    scripts: crate::engine::scripting::ScriptRuntime,
    script_event: Option<EventRecord>,
    trigger_loops: std::collections::BTreeMap<EntityHandle, audio::OwnedTriggerLoop>,
    pending_checkpoint_loops: Vec<audio::PendingCheckpointLoop>,
    pub(crate) script_player: Vec3,
    pub(crate) script_form: Option<String>,
    pub(crate) script_held_item: Option<String>,
    pub(crate) campaign: crate::engine::scripting::SharedCampaign,
    pub(crate) campaign_level: String,
    pub(crate) script_physical: Vec<(EntityHandle, f32, bool, bool)>,
    script_sight: crate::engine::ai::perception::ActorSight,
    generation: u64,
    store: EntityStore,
    names: EntityNames,
    components: ComponentTables,
    interactables: Interactables,
    doors: Doors,
    elevators: Vec<crate::engine::elevator::Elevator>,
    local_elevator_departure: Option<crate::engine::elevator::LocalDeparture>,
    elevator_sounds: Vec<(Vec3, &'static str)>,
    switch_clicks: Vec<Vec3>,
    fixed_mechanisms: FixedMechanisms,
    pub(super) guests: Vec<crate::engine::tall_guest::Guest>,
    guest_error: Option<String>,
    pub(super) feltlings: Vec<crate::engine::feltling::Feltling>,
    retired_feltling_frames: Vec<EntityFrame>,
    guest_acoustics: guest_acoustics::Layout,
    retired_guest_frames: Vec<EntityFrame>,
    door_colliders: Vec<DoorCollider>,
    guest_collider_start: usize,
    physics_actors: std::collections::BTreeMap<String, ragdoll::ActorController>,
    authored_transforms: Vec<(EntityHandle, components::Transform)>,
    lifecycle: lifecycle::Lifecycle,
    routes: EntityRoutes,
    route_states: Vec<RouteState>,
    animation_overrides: Vec<(String, PoseCue)>,
    scripted_poses: std::collections::BTreeSet<String>,
    entity_frames: Vec<EntityFrame>,
    // None means the writable route-state accessor invalidated the handoff.
    entity_frame_time: Option<f32>,
    timers: Timers,
    logic: std::collections::BTreeMap<EntityHandle, logic::LogicKind>,
    sequences: Sequences,
    sequence_runs: Vec<SequenceRuntime>,
    /// Monotonic identity separates a replacement from its in-flight predecessor.
    next_sequence_revision: u64,
    spawn_groups: SpawnGroups,
    templates: Vec<SpawnTemplateDef>,
    spawn_points: Vec<SpawnPointDef>,
    bindings: Vec<ResolvedBinding>,
    bindings_by_owner: std::collections::HashMap<EntityHandle, Vec<usize>>,
    cooling_bindings: Vec<usize>,
    binding_index_state: BindingIndexState,
    events: EventQueue,
    terminal_dispatch: event_dispatch::TerminalDispatch,
    commands: Vec<WorldCommand>,
    /// Weather selection belongs to this loaded session, never saved settings.
    weather_strength: f32,
    weather_target: f32,
    weather_cycle_enabled: bool,
    weather_cycle_default: bool,
    weather_cycle_available: bool,
    weather_endpoints: WeatherEndpoints,
    /// Authored physical reset groups addressable by the generic action.
    physics_reset_groups: Vec<String>,
    /// Movable authored props whose render/body lifetime the native loop owns.
    authored_physics: Vec<EntityHandle>,
    ai_objects: Vec<crate::engine::ai::tasks::AiObject>,
    ai_physical: std::collections::HashMap<EntityHandle, ai_runtime::PhysicalObservation>,
    next_ai_objects: f32,
    ai_observation_version: u64,
    ai_object_cursor: usize,
    ai_use_acks: Vec<crate::engine::ai::tasks::UseAck>,
    /// Current bounded physical-item bounds, shared by AI queries and motion.
    item_obstacles: ItemObstacles,
    moves: Vec<MoveGoal>,
    /// Entities spawned at runtime and still alive, in spawn order.
    live_spawns: Vec<EntityHandle>,
    /// Runtime render keys issued to spawned entities, in spawn order.
    dynamic_keys: Vec<(EntityHandle, u64)>,
    /// Next runtime render key.
    next_dynamic_key: u64,
    /// Runtime spawns refused because the renderer could not take the model.
    spawn_failures: u64,
    /// Total event-queue refusals already reported to the frame loop.
    reported_drops: usize,
    /// Spawns admitted by the current tick (reset per tick).
    spawns_this_tick: usize,
    /// Authored light states, restored by a reset.
    authored_lights: Vec<(EntityHandle, bool)>,
    /// Fixtures on one authored circuit change state atomically.
    light_circuits: Vec<Vec<EntityHandle>>,
    circuit_power: Vec<light_power::CircuitPower>,
    /// Authored state bags, restored by a reset.
    authored_states: Vec<(EntityHandle, ObjectState)>,
    /// Authored interaction prompts and enablement, restored with map controls.
    authored_interactions: Vec<(EntityHandle, String, bool)>,
    /// Authored emitter state, restored on reset.
    authored_audio: Vec<(EntityHandle, AudioEmitter)>,
    authored_environment: environment_flags::EnvironmentFlags,
    /// Reused bounded trigger work buffers; stationary occupancy allocates no strings.
    trigger_sweeps: Vec<volumes::Sweep>,
    trigger_edges: Vec<volumes::Edge>,
    trigger_index: volumes::TriggerIndex,
    water: WaterVolumes,
    ladders: Ladders,
    floor: WalkableFloor,
    ceiling: WalkableCeiling,
    animated_emissions: Vec<AnimatedEmissionDef>,
    /// The shared AI runtime of this world.
    ai: AiWorld,
    /// Pre-move observation scratch, with the player after all agents.
    ai_targets: Vec<AiTarget>,
    /// Bounded gameplay stimuli the AI can hear.
    stimuli: std::collections::VecDeque<AiStimulus>,
    player_step_serial: u64,
    /// Simulation seconds since the world was resolved.
    sim_time: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BindingIndexState {
    Current,
    NeedsCompaction,
}

impl std::fmt::Debug for EntityWorld {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EntityWorld")
            .field("generation", &self.generation)
            .field("entities", &self.store.len())
            .field("component_entries", &self.components.len())
            .field("bindings", &self.bindings.len())
            .field("timers", &self.timers.len())
            .field("sequences", &self.sequences.len())
            .field("spawn_groups", &self.spawn_groups.len())
            .field("live_spawns", &self.live_spawns.len())
            .finish_non_exhaustive()
    }
}

impl Default for EntityWorld {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Default)]
struct FixedMechanisms {
    stepped_doors: Vec<bool>,
    interaction_doors: Vec<bool>,
    local_interaction: bool,
    animated_doors: Vec<crate::engine::animated_door::AnimatedDoor>,
    electrical_panels: Vec<crate::engine::electrical_panel::Panel>,
    escalators: Vec<crate::engine::escalator::Escalator>,
    escalator_slots: std::collections::BTreeMap<String, usize>,
    escalator_frame_start: usize,
    belt_seconds: f32,
}

fn ai_player_target(ctx: &WorldContext<'_>) -> AiTarget {
    AiTarget {
        handle: crate::engine::ai::PLAYER_TARGET_HANDLE,
        instance_id: "player".to_string(),
        role: Some("player".to_string()),
        behavior: crate::engine::ai::AiBehavior::Idler,
        position: ctx.feet,
        radius: ctx.body_half,
        height: ctx.body_height,
        caught: false,
    }
}

/// Visit-specific live actors. Rig and motion inputs come from the same
/// dependency-synchronized cache as the renderer. Never retain poses or
/// audio epochs across installations.
#[derive(Default)]
pub(crate) struct PosedActors {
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
    /// An empty world: nothing exists until a level is resolved into it.
    #[must_use]
    #[expect(
        clippy::too_many_lines,
        reason = "One field initializer per runtime owner; no control flow."
    )]
    pub fn new() -> Self {
        Self {
            health_settings: crate::engine::health::HealthSettings::default(),
            encounter: None,
            horde: None,
            horde_peer: horde::Peers::default(),
            tool_settings: crate::engine::tools::ToolSettings::default(),
            mode_walk_speed: None,
            health_events: Vec::new(),
            checkpoint_entity_count: 0,
            transition_targets: std::collections::BTreeSet::new(),
            scripts: crate::engine::scripting::ScriptRuntime::default(),
            script_event: None,
            trigger_loops: std::collections::BTreeMap::new(),
            pending_checkpoint_loops: Vec::new(),
            script_player: Vec3::ZERO,
            script_form: None,
            script_held_item: None,
            campaign: crate::engine::scripting::SharedCampaign::default(),
            campaign_level: String::new(),
            script_physical: Vec::new(),
            script_sight: crate::engine::ai::perception::ActorSight::default(),
            generation: 0,
            store: EntityStore::new(),
            names: EntityNames::new(),
            components: ComponentTables::new(),
            interactables: Interactables::new(),
            doors: Doors::default(),
            elevators: Vec::new(),
            local_elevator_departure: None,
            elevator_sounds: Vec::new(),
            switch_clicks: Vec::new(),
            door_colliders: Vec::new(),
            guest_collider_start: 0,
            fixed_mechanisms: FixedMechanisms::default(),
            guests: Vec::new(),
            guest_error: None,
            feltlings: Vec::new(),
            retired_feltling_frames: Vec::new(),
            guest_acoustics: guest_acoustics::Layout::default(),
            retired_guest_frames: Vec::new(),
            physics_actors: std::collections::BTreeMap::new(),
            authored_transforms: Vec::new(),
            lifecycle: lifecycle::Lifecycle::default(),
            routes: EntityRoutes::new(),
            route_states: Vec::new(),
            animation_overrides: Vec::new(),
            scripted_poses: std::collections::BTreeSet::new(),
            entity_frames: Vec::new(),
            entity_frame_time: None,
            timers: Timers::new(),
            logic: std::collections::BTreeMap::new(),
            sequences: Sequences::new(),
            sequence_runs: Vec::new(),
            next_sequence_revision: 1,
            spawn_groups: SpawnGroups::new(),
            templates: Vec::new(),
            spawn_points: Vec::new(),
            bindings: Vec::new(),
            bindings_by_owner: std::collections::HashMap::new(),
            cooling_bindings: Vec::new(),
            binding_index_state: BindingIndexState::Current,
            events: EventQueue::new(),
            terminal_dispatch: event_dispatch::TerminalDispatch::default(),
            commands: Vec::new(),
            weather_strength: 0.0,
            weather_target: 0.0,
            weather_cycle_enabled: false,
            weather_cycle_default: false,
            weather_cycle_available: false,
            weather_endpoints: WeatherEndpoints::Absent,
            physics_reset_groups: Vec::new(),
            authored_physics: Vec::new(),
            ai_objects: Vec::new(),
            ai_physical: std::collections::HashMap::new(),
            next_ai_objects: 0.0,
            ai_observation_version: 0,
            ai_object_cursor: 0,
            ai_use_acks: Vec::new(),
            item_obstacles: ItemObstacles::default(),
            moves: Vec::new(),
            live_spawns: Vec::new(),
            dynamic_keys: Vec::new(),
            next_dynamic_key: 1,
            spawn_failures: 0,
            reported_drops: 0,
            spawns_this_tick: 0,
            authored_lights: Vec::new(),
            light_circuits: Vec::new(),
            circuit_power: Vec::new(),
            authored_states: Vec::new(),
            authored_interactions: Vec::new(),
            authored_audio: Vec::new(),
            authored_environment: environment_flags::EnvironmentFlags::default(),
            trigger_sweeps: Vec::new(),
            trigger_edges: Vec::new(),
            trigger_index: volumes::TriggerIndex::default(),
            water: WaterVolumes::new(),
            ladders: Ladders::new(),
            floor: WalkableFloor::default(),
            ceiling: WalkableCeiling::default(),
            animated_emissions: Vec::new(),
            ai: AiWorld::new(),
            ai_targets: Vec::new(),
            stimuli: std::collections::VecDeque::new(),
            player_step_serial: 0,
            sim_time: 0.0,
        }
    }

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

    fn restore_enabled_mirror(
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

    fn discard_scene_commands(&mut self) {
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

    fn resolve_props(&mut self, level: &LevelDef, surfaces: &LevelSurfaces<'_>) {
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

    fn resolve_doors(&mut self, level: &LevelDef) {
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

    fn resolve_fixtures(&mut self, level: &LevelDef) {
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

    fn resolve_effects(&mut self, level: &LevelDef) {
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
    fn resolve_water(&mut self, level: &LevelDef) {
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
    fn register_spawned_ai(&mut self, handle: EntityHandle, instance_id: &str) {
        let Some(def) = self.components.ais.get(handle).cloned() else {
            return;
        };
        self.register_agent(handle, instance_id, def, true);
    }

    /// Registers one agent from its resolved components.
    fn register_agent(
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
    fn apply_component_defs(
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
    fn resolve_bindings_for(&mut self, handle: EntityHandle, defs: &[EventBindingDef]) {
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

    /// Builds the aiming table from the loaded level.
    fn rebuild_interactables(&mut self, level: &LevelDef) {
        let referenced = referenced_targets(level);
        let ids = level.prop_instance_ids();
        let surfaces = LevelSurfaces::new(level);
        let mut items: Vec<Interactable> = Vec::new();
        for (index, prop) in level.props.iter().enumerate() {
            if prop.electrical_panel.is_some() {
                continue;
            }
            let Some(id) = ids.get(index).map(String::as_str) else {
                continue;
            };
            let Some(handle) = self.handle_of(id) else {
                continue;
            };
            let component = self.components.interactables.get(handle);
            let is_target = referenced.iter().any(|target| target == id);
            if component.is_none() && !is_target {
                continue;
            }
            let size = prop.resolved_size(PROP_FALLBACK_SIZE);
            if !size.iter().all(|value| value.is_finite() && *value > 0.0)
                || !prop.x.is_finite()
                || !prop.y.is_finite()
                || !prop.z.is_finite()
                || !prop.rotation_degrees.is_finite()
                || !prop.pitch_degrees.is_finite()
                || !prop.roll_degrees.is_finite()
            {
                continue;
            }
            let display_name = prop
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(prop.model.as_str())
                .to_string();
            let base_y = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
            let (bounds, aim_size) = escalators::interaction_geometry(prop, base_y, size);
            let own_box = prop.solid.then(|| {
                WallAabb::with_y(
                    bounds.min[0],
                    bounds.min[1],
                    bounds.min[2],
                    bounds.max[0] - bounds.min[0],
                    bounds.max[1] - bounds.min[1],
                    bounds.max[2] - bounds.min[2],
                )
            });
            let anchor = Vec3::new(bounds.centre()[0], bounds.max[1] + 0.28, bounds.centre()[2]);
            let (prompt, reach, enabled) = component.map_or_else(
                || (String::new(), DEFAULT_INTERACTION_REACH_M, false),
                |item| (item.prompt.clone(), item.reach, item.enabled),
            );
            items.push(Interactable {
                id: id.to_string(),
                display_name,
                prompt,
                reach,
                anchor,
                bounds,
                yaw_degrees: prop.rotation_degrees,
                size: aim_size,
                own_box,
                door_index: None,
                leaf_range: None,
                body_range: None,
                enabled,
            });
        }
        for (door_index, door) in self.doors.iter().enumerate() {
            let Some(handle) = self.handle_of(&door.def.id) else {
                continue;
            };
            let Some(component) = self.components.interactables.get(handle) else {
                continue;
            };
            let sync = InteractableSync::from_door_collider(&door.collider());
            items.push(Interactable {
                id: door.def.id.clone(),
                display_name: door.def.id.clone(),
                prompt: component.prompt.clone(),
                reach: component.reach,
                anchor: sync.anchor,
                bounds: sync.bounds,
                yaw_degrees: 0.0,
                size: [door.def.width, door.def.height, door.def.thickness],
                own_box: None,
                door_index: Some(door_index),
                leaf_range: None,
                body_range: None,
                enabled: component.enabled,
            });
        }
        self.interactables = Interactables::with_items(items);
        self.sync_elevator_controls();
        self.sync_leaf_ranges();
    }

    /// Adds, drops and refreshes aiming entries after runtime spawns,
    /// despawns and enable/disable changes.
    fn rebuild_interactables_from_tables(&mut self) {
        if self.interactables.is_empty() && self.components.interactables.is_empty() {
            return;
        }
        // Refresh enable flags and drop entries whose entity is gone.
        let mut items: Vec<Interactable> = self
            .interactables
            .items()
            .iter()
            .filter(|item| self.handle_of(&item.id).is_some())
            .cloned()
            .collect();
        for item in &mut items {
            if let Some(handle) = self.handle_of(&item.id)
                && let Some(component) = self.components.interactables.get(handle)
            {
                item.enabled = component.enabled
                    && !self
                        .components
                        .carries
                        .get(handle)
                        .is_some_and(|carry| carry.retired);
                item.prompt.clone_from(&component.prompt);
                item.reach = component.reach;
            }
        }
        // Append new entities (runtime spawns) that carry an interactable and
        // are not represented yet.
        let mut additions: Vec<(EntityHandle, InteractableComponent)> = Vec::new();
        for (handle, component) in self.components.interactables.iter() {
            let Some(id) = self.id_of(handle) else {
                continue;
            };
            if items.iter().any(|item| item.id == id) {
                continue;
            }
            additions.push((handle, component.clone()));
        }
        for (handle, component) in additions {
            let Some(id) = self.id_of(handle).map(str::to_string) else {
                continue;
            };
            if let Some(item) = self
                .lifecycle
                .actors
                .get(&handle)
                .and_then(|actor| actor.aim.as_ref())
            {
                items.push(item.clone());
                continue;
            }
            let position = self
                .components
                .transforms
                .get(handle)
                .map_or(Vec3::ZERO, |transform| transform.position);
            let size = self
                .components
                .colliders
                .get(handle)
                .map_or(PROP_FALLBACK_SIZE, |collider| collider.size);
            let yaw = self
                .components
                .transforms
                .get(handle)
                .map_or(0.0, |transform| transform.yaw_degrees);
            let (extent_x, extent_z) = rotated_half_extents(size[0] * 0.5, size[2] * 0.5, yaw);
            items.push(Interactable {
                id: id.clone(),
                display_name: id,
                prompt: component.prompt,
                reach: component.reach,
                anchor: Vec3::new(position.x, position.y + size[1] + 0.28, position.z),
                bounds: crate::engine::spatial::Aabb {
                    min: [position.x - extent_x, position.y, position.z - extent_z],
                    max: [
                        position.x + extent_x,
                        position.y + size[1],
                        position.z + extent_z,
                    ],
                },
                size,
                yaw_degrees: yaw,
                own_box: None,
                door_index: None,
                leaf_range: None,
                body_range: None,
                enabled: component.enabled,
            });
        }
        self.interactables = Interactables::with_items(items);
        self.sync_elevator_controls();
        self.sync_leaf_ranges();
        self.refresh_guest_colliders();
        self.sync_panel_controls();
    }

    fn rebuild_door_colliders(&mut self) {
        self.door_colliders = self.doors.colliders();
        self.door_colliders.extend(
            self.fixed_mechanisms
                .animated_doors
                .iter()
                .flat_map(|door| door.colliders().iter().copied()),
        );
        for elevator in &self.elevators {
            elevator.visit_colliders(|collider| self.door_colliders.push(collider));
        }
        self.door_colliders.extend(
            self.fixed_mechanisms
                .electrical_panels
                .iter()
                .map(crate::engine::electrical_panel::Panel::leaf),
        );
        self.guest_collider_start = self.door_colliders.len();
        self.refresh_guest_colliders();
        self.sync_leaf_ranges();
        self.sync_panel_controls();
    }

    fn refresh_guest_colliders(&mut self) {
        self.publish_guest_colliders(None);
    }

    fn publish_guest_colliders(&mut self, prey_bodies: Option<&[Option<DoorCollider>]>) {
        self.door_colliders.truncate(self.guest_collider_start);
        for guest in &self.guests {
            let start = self.door_colliders.len();
            if self.physics_actors.contains_key(&guest.state.id) {
                self.interactables
                    .sync_body_range(&guest.state.id, start, start);
                continue;
            }
            self.door_colliders
                .extend_from_slice(guest.posed_colliders());
            self.interactables
                .sync_body_range(&guest.state.id, start, self.door_colliders.len());
            if let Some(index) = self.interactables.index_of(&guest.state.id) {
                let _updated = self.interactables.set_live_pose(
                    index,
                    guest.state.position,
                    guest.state.yaw.to_degrees(),
                );
            }
        }
        for (index, feltling) in self.feltlings.iter().enumerate() {
            let start = self.door_colliders.len();
            let body = if self.physics_actors.contains_key(&feltling.state.id) {
                None
            } else {
                prey_bodies
                    .and_then(|bodies| bodies.get(index))
                    .map_or_else(|| feltling.collider(), |body| *body)
            };
            self.door_colliders.extend(body);
            self.interactables.sync_body_range(
                &feltling.state.id,
                start,
                self.door_colliders.len(),
            );
        }
    }

    fn sync_leaf_ranges(&mut self) {
        // Authored indices remain stable for purchases and checkpoints.
        // Aim against the compact live list, with an empty range for a
        // purchased leaf. Rebind subsequent doors on reset as well.
        let mut start = 0_usize;
        let mut priced = false;
        for door in &self.doors {
            priced |= door.def.horde_price.is_some();
            let end = start.saturating_add(usize::from(door.has_leaf()));
            if priced {
                self.interactables
                    .sync_leaves(&door.def.id, start, end, &self.door_colliders);
            }
            start = end;
        }
        for door in &self.fixed_mechanisms.animated_doors {
            let end = start.saturating_add(door.colliders().len());
            self.interactables
                .sync_leaves(&door.id, start, end, &self.door_colliders);
            start = end;
        }
    }

    fn sync_door_interactables(&mut self) {
        if self.doors.is_empty() {
            return;
        }
        let mut leaves = self.door_colliders.iter();
        for (index, door) in self.doors.iter().enumerate() {
            if !door.has_leaf() {
                continue;
            }
            let Some(collider) = leaves.next() else {
                continue;
            };
            let phase = door.phase();
            let id = door.def.id.clone();
            let prompt = self
                .components
                .interactables
                .get(
                    self.handle_of(&id)
                        .unwrap_or(EntityHandle::from_parts(0, 0)),
                )
                .map_or_default(|component| component.prompt.clone());
            let _sync_door_status =
                self.interactables
                    .sync_door(index, collider, phase, Some(&prompt));
        }
    }

    // ---- accessors -----------------------------------------------------

    /// The world generation every queued reference records.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// The entity store.
    #[must_use]
    pub const fn entities(&self) -> &EntityStore {
        &self.store
    }

    /// The authored id table.
    #[must_use]
    pub const fn names(&self) -> &EntityNames {
        &self.names
    }

    /// The component tables.
    #[must_use]
    pub const fn components(&self) -> &ComponentTables {
        &self.components
    }

    /// The component tables, mutably.
    ///
    /// The ordinary mutators (actions, sequences, spawns) own every change a
    /// map can express. Engine code can seed other components directly.
    pub const fn components_mut(&mut self) -> &mut ComponentTables {
        &mut self.components
    }

    /// Number of sequences running right now.
    #[must_use]
    pub const fn sequence_count(&self) -> usize {
        self.sequence_runs.len()
    }

    /// Number of resolved event bindings.
    #[must_use]
    pub const fn binding_count(&self) -> usize {
        self.bindings.len()
    }

    /// The queued (unprocessed) event count.
    #[must_use]
    pub const fn events(&self) -> &EventQueue {
        &self.events
    }

    /// Number of runtime render keys currently bound to live spawns.
    #[must_use]
    pub const fn dynamic_key_entries(&self) -> usize {
        self.dynamic_keys.len()
    }

    /// Every door runtime of the level.
    #[must_use]
    pub const fn doors(&self) -> &Doors {
        &self.doors
    }

    pub(crate) fn animated_doors(&self) -> &[crate::engine::animated_door::AnimatedDoor] {
        &self.fixed_mechanisms.animated_doors
    }

    /// Common state for native slabs and explicitly authored compound doors.
    #[must_use]
    pub fn door_status(&self, id: &str) -> Option<crate::engine::door::DoorStatus> {
        if let Some(door) = self
            .doors
            .index_of(id)
            .and_then(|index| self.doors.get(index))
        {
            return Some(crate::engine::door::DoorStatus {
                phase: door.phase(),
                locked: door.is_locked(),
                obstructed: door.obstructed,
                angle: Some(door.angle()),
                progress: None,
            });
        }
        self.fixed_mechanisms
            .animated_doors
            .iter()
            .find(|door| door.id == id)
            .map(crate::engine::animated_door::AnimatedDoor::status)
    }

    /// The door runtimes, mutably.
    pub const fn doors_mut(&mut self) -> &mut Doors {
        &mut self.doors
    }

    /// The door leaf colliders at the current angles.
    #[must_use]
    pub fn door_colliders(&self) -> &[DoorCollider] {
        &self.door_colliders
    }

    /// Explicit trace of accepted compound mechanism poses and obstruction.
    #[must_use]
    pub fn animated_door_diagnostics(&self) -> serde_json::Value {
        self.fixed_mechanisms
            .animated_doors
            .iter()
            .map(|door| {
                let mut value = door.diagnostics();
                if let Some(fields) = value.as_object_mut() {
                    drop(
                        fields.insert(
                            "obstacles".into(),
                            self.item_obstacles
                                .all
                                .iter()
                                .map(|bounds| {
                                    serde_json::json!([
                                        [bounds.min_x, bounds.min_y, bounds.min_z],
                                        [bounds.max_x, bounds.max_y, bounds.max_z]
                                    ])
                                })
                                .collect::<Vec<_>>()
                                .into(),
                        ),
                    );
                }
                value
            })
            .collect::<Vec<_>>()
            .into()
    }

    /// The aiming table.
    #[must_use]
    pub const fn interactables(&self) -> &Interactables {
        &self.interactables
    }

    /// Every authored route.
    #[must_use]
    pub const fn routes(&self) -> &EntityRoutes {
        &self.routes
    }

    /// The per-route runtime states.
    #[must_use]
    pub fn route_states(&self) -> &[RouteState] {
        &self.route_states
    }

    /// Per-route state, mutably.
    pub fn route_states_mut(&mut self) -> &mut [RouteState] {
        self.entity_frame_time = None;
        &mut self.route_states
    }

    /// The timers.
    #[must_use]
    pub const fn timers(&self) -> &Timers {
        &self.timers
    }

    /// The authored sequences.
    #[must_use]
    pub const fn sequences(&self) -> &Sequences {
        &self.sequences
    }

    /// The spawn groups.
    #[must_use]
    pub const fn spawn_groups(&self) -> &SpawnGroups {
        &self.spawn_groups
    }

    /// The entities spawned at runtime and still alive, in spawn order.
    #[must_use]
    pub fn live_spawns(&self) -> &[EntityHandle] {
        &self.live_spawns
    }

    /// Water volumes sampled from the loaded level.
    #[must_use]
    pub const fn water(&self) -> &WaterVolumes {
        &self.water
    }

    /// Ladder volumes sampled from the loaded level.
    #[must_use]
    pub const fn ladders(&self) -> &Ladders {
        &self.ladders
    }

    /// The level's animated emission records.
    #[must_use]
    pub fn animated_emissions(&self) -> &[AnimatedEmissionDef] {
        &self.animated_emissions
    }

    /// The handle bound to an authored id, if the entity is alive.
    #[must_use]
    pub fn handle_of(&self, id: &str) -> Option<EntityHandle> {
        self.names.get(id).filter(|handle| {
            self.store.contains(*handle) && !self.lifecycle.inactive.contains(handle)
        })
    }

    /// The authored id of a live handle.
    #[must_use]
    pub fn id_of(&self, handle: EntityHandle) -> Option<&str> {
        if !self.store.contains(handle) || self.lifecycle.inactive.contains(&handle) {
            return None;
        }
        self.names.id_of(handle).map(EntityId::as_str)
    }

    /// Runtime spawns the renderer could not take.
    #[must_use]
    pub const fn spawn_failures(&self) -> u64 {
        self.spawn_failures
    }

    /// Records that the frame loop could not spawn one runtime object.
    pub const fn note_spawn_failure(&mut self) {
        self.spawn_failures = self.spawn_failures.saturating_add(1);
    }

    #[must_use]
    pub fn permits_transition(&self, level: &str) -> bool {
        self.transition_targets.contains(level)
    }

    // The first queued transition owns this command batch, in dispatch order.
    fn queue_level_transition(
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

    /// The label visibility of one aiming-table entry.
    #[must_use]
    pub fn is_label_visible(&self, index: usize) -> bool {
        self.interactables
            .get(index)
            .and_then(|item| self.handle_of(&item.id))
            .and_then(|handle| self.components.interactables.get(handle))
            .is_some_and(|component| component.label_visible)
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

    /// Every switchable fixture's state, for a renderer rebuild.
    #[must_use]
    pub fn light_states(&self) -> Vec<(usize, bool)> {
        let mut states: Vec<(usize, bool)> = self
            .components
            .lights
            .iter()
            .filter_map(|(_, light)| {
                light.fixture.map(|fixture| {
                    (
                        usize::try_from(fixture).unwrap_or(usize::MAX),
                        light.enabled,
                    )
                })
            })
            .collect();
        states.sort_by_key(|(fixture, _)| *fixture);
        states
    }

    /// The per-frame character handoff to the renderer.
    #[must_use]
    pub fn entity_frames(&self) -> &[EntityFrame] {
        &self.entity_frames
    }

    #[must_use]
    pub const fn mode_walk_speed(&self) -> Option<f32> {
        self.mode_walk_speed
    }

    #[must_use]
    pub const fn tool_settings(&self) -> crate::engine::tools::ToolSettings {
        self.tool_settings
    }

    /// Passive placed characters also take tool hits; animation-frame membership
    /// is presentation state, not the identity/liveness authority.
    pub fn tool_target_ids(&self) -> impl Iterator<Item = &str> {
        self.components
            .renderables
            .iter()
            .filter(|(handle, renderable)| {
                !renderable.shadow_only && self.frame_opacity(*handle) > 0.0
            })
            .filter_map(|(handle, _)| self.id_of(handle))
    }

    fn resolve_player_rules(&mut self, level: &LevelDef) {
        self.health_settings = level.health;
        self.tool_settings = level.tools;
        self.mode_walk_speed = level.game_mode.as_ref().map(|mode| mode.walk_speed);
        self.encounter = encounter::Encounter::from_level(level);
        self.health_events.clear();
    }

    /// The live animation override for an instance id, if any.
    #[must_use]
    pub fn animation_override(&self, instance_id: &str) -> Option<&PoseCue> {
        self.animation_overrides
            .iter()
            .rev()
            .find(|(id, _)| id == instance_id)
            .map(|(_, cue)| cue)
    }

    /// One route's runtime state by instance id.
    #[must_use]
    pub fn route_state(&self, instance_id: &str) -> Option<&RouteState> {
        let index = self.routes.index_of(instance_id)?;
        self.route_states.get(index)
    }

    // ---- events --------------------------------------------------------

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
    fn emit_depth(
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

    fn emit_terminal(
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

    /// Runs the interaction on the aimed-at instance, if any.
    pub fn dispatch_interaction(&mut self, target: Option<usize>) -> Option<DispatchReport> {
        self.dispatch_interaction_from(target, None)
    }

    /// Shared interaction dispatch with the interacting occupant's world
    /// position. The action owner remains the aimed entity.
    pub fn dispatch_interaction_from(
        &mut self,
        target: Option<usize>,
        origin: Option<Vec3>,
    ) -> Option<DispatchReport> {
        self.dispatch_interaction_inner(target, origin, None)
    }

    fn dispatch_interaction_inner(
        &mut self,
        target: Option<usize>,
        origin: Option<Vec3>,
        peer: Option<std::sync::mpsc::SyncSender<events::PeerGuidance>>,
    ) -> Option<DispatchReport> {
        let local = peer.is_none();
        let index = target?;
        let item = self.interactables.get(index)?;
        let id = item.id.clone();
        let centre = Vec3::from_array(item.bounds.centre());
        if let Some(report) = self.dispatch_elevator(&id, origin) {
            return Some(report);
        }
        if local && self.events.interaction_backlog_full() {
            crate::engine::logging::warn("[interact] too many pending interactions");
            return Some(DispatchReport {
                interaction_refused: true,
                ..DispatchReport::default()
            });
        }
        let panel_power = match self.begin_panel_use(&id) {
            electrical_panels::PanelUse::Other => None,
            electrical_panels::PanelUse::Unavailable => return None,
            electrical_panels::PanelUse::Door => {
                return Some(DispatchReport {
                    actions_run: 1,
                    ..DispatchReport::default()
                });
            }
            electrical_panels::PanelUse::Lever(power) => Some(power),
        };
        let handle = self.handle_of(&id)?;
        let position = self
            .components
            .transforms
            .get(handle)
            .map_or(Vec3::ZERO, |transform| transform.position);
        self.note_stimulus(position, 8.0, "interact", Some(handle));
        let powered = self.interact_circuit_power(handle, panel_power);
        let event = EventRecord {
            generation: self.generation,
            kind: EventKind::Interact,
            subject: handle,
            key: panel_power
                .map_or("", |on| if on { "on" } else { "off" })
                .into(),
            actor: Some(crate::engine::ai::PLAYER_TARGET_HANDLE),
            origin: origin.filter(|point| point.is_finite()),
            depth: 0,
            trigger_visit: None,
        };
        let source = std::sync::Arc::new(events::Interaction::new(centre, peer));
        if powered {
            source.click(&mut self.switch_clicks);
        }
        self.events.push_interaction(event, source.clone(), local);
        let mut report = self.dispatch_interaction_events(source);
        if powered {
            report.actions_run = report.actions_run.saturating_add(1);
            report.lights_toggled = report.lights_toggled.saturating_add(1);
        }
        Some(report)
    }

    pub(crate) fn dispatch_peer_interaction(
        &mut self,
        target: usize,
        origin: Vec3,
        peer: std::sync::mpsc::SyncSender<events::PeerGuidance>,
    ) -> Option<DispatchReport> {
        self.dispatch_interaction_inner(Some(target), Some(origin), Some(peer))
    }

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
    fn resolve_target(&self, target: Option<&str>, actor: Option<EntityHandle>) -> Option<String> {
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
    fn run_action(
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
    fn emit_state(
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

    fn set_single_light(&mut self, handle: EntityHandle, on: bool, depth: u8) -> bool {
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

    fn clear_scripted_poses(&mut self) {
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
    fn water_volume_index(&self, handle: EntityHandle) -> Option<u32> {
        let _configured_get = self.components.water.get(handle)?;
        let id = self.id_of(handle)?;
        let index = id.strip_prefix("water_")?.parse::<u32>().ok()?;
        index.checked_sub(1)
    }

    /// The movement radius and body height of an entity.
    fn body_of(&self, handle: EntityHandle) -> (f32, f32) {
        self.components
            .colliders
            .get(handle)
            .map_or((ENTITY_MOVE_RADIUS_M, 1.0), |collider| {
                (
                    (collider.size[0].min(collider.size[2]) * 0.5).clamp(ENTITY_MIN_RADIUS_M, 0.5),
                    collider.size[1].clamp(0.1, 2.0),
                )
            })
    }

    // ---- timers and lifetimes -----------------------------------------

    fn tick_timers(&mut self, delta: f32, _tick: &mut WorldTick) {
        if self.timers.is_empty() {
            return;
        }
        let mut fires: Vec<usize> = Vec::new();
        let _tick_report = self.timers.tick(delta, |index| fires.push(index));
        for index in fires {
            let Some(runtime) = self.timers.at(index) else {
                continue;
            };
            let id = runtime.def.id.clone();
            let repeat = runtime.repeat();
            let Some(handle) = self.handle_of(&id) else {
                continue;
            };
            if self.finish_delay(handle) {
                continue;
            }
            let _event_queued = if repeat {
                self.emit_depth(EventKind::Timer, handle, &id, None, 1)
            } else {
                self.emit_terminal(EventKind::Timer, handle, &id, None)
            };
        }
    }

    fn tick_lifetimes(&mut self, delta: f32, tick: &mut WorldTick) {
        if self.components.lifetimes.is_empty() {
            return;
        }
        let mut updates: Vec<(EntityHandle, f32)> = Vec::new();
        let mut expired: Vec<EntityHandle> = Vec::new();
        for (handle, lifetime) in self.components.lifetimes.iter() {
            let Some(remaining) = lifetime.remaining else {
                continue;
            };
            let next = remaining - delta;
            if next <= 0.0 {
                expired.push(handle);
            } else {
                updates.push((handle, next));
            }
        }
        for (handle, next) in updates {
            if let Some(entry) = self.components.lifetimes.get_mut(handle) {
                entry.remaining = Some(next);
            }
        }
        for handle in expired {
            if self.despawn_handle(handle) {
                tick.despawned = tick.despawned.saturating_add(1);
                tick.frames_dirty = true;
            }
        }
    }

    fn tick_bindings(&mut self, delta: f32) {
        if delta <= 0.0 {
            return;
        }
        self.cooling_bindings.retain(|index| {
            let Some(binding) = self.bindings.get_mut(*index) else {
                return false;
            };
            binding.cooldown_remaining = (binding.cooldown_remaining - delta).max(0.0);
            binding.cooldown_remaining > 0.0
        });
    }

    fn tick_moves(&mut self, ctx: &WorldContext<'_>, tick: &mut WorldTick) {
        let goals = std::mem::take(&mut self.moves);
        let mut keep = Vec::with_capacity(goals.len());
        for goal in goals {
            if self
                .id_of(goal.entity)
                .is_some_and(|id| self.physics_actors.contains_key(id))
            {
                continue;
            }
            let Some(transform) = self.components.transforms.get(goal.entity).copied() else {
                continue;
            };
            let next = match self.scripted_move_position(
                goal.entity,
                transform.position,
                goal.target,
                goal.speed,
                ctx,
            ) {
                Ok(Some(next)) => next,
                Ok(None) => continue,
                Err(reason) => {
                    warn_once(
                        "move-blocked",
                        format!(
                            "[entities] `{}` cannot reach its move target: {reason}",
                            self.id_of(goal.entity).unwrap_or("entity")
                        ),
                    );
                    continue;
                }
            };
            if let Some(entry) = self.components.transforms.get_mut(goal.entity) {
                entry.position = next;
            }
            let _agent_updated =
                self.ai
                    .apply_sequence_transform(goal.entity, next, transform.yaw_degrees, None);
            if let Some(key) = self.dynamic_key(goal.entity) {
                self.commands.push(WorldCommand::SetDynamicTransform {
                    entity: key,
                    position: next,
                    yaw_degrees: transform.yaw_degrees,
                });
            }
            tick.frames_dirty = true;
            keep.push(goal);
        }
        self.moves = keep;
    }

    // ---- events --------------------------------------------------------

    /// Evaluates one condition against the current world.
    #[must_use]
    pub fn condition_holds(&self, condition: &ConditionDef) -> bool {
        events::evaluate(condition, &WorldConditionView { world: self })
    }

    fn compact_bindings(&mut self) {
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

    fn spawn_at_point(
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
    fn spawn_from_template(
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
    fn despawn_handle(&mut self, handle: EntityHandle) -> bool {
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
    fn remove_entity_handle(&mut self, handle: EntityHandle) -> bool {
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

    /// The render key of a runtime-spawned entity, if it has one.
    #[must_use]
    pub fn dynamic_key(&self, handle: EntityHandle) -> Option<u64> {
        self.dynamic_keys
            .iter()
            .find(|(candidate, _)| *candidate == handle)
            .map(|(_, key)| *key)
    }

    /// The entity a runtime render key belongs to, if it is still alive.
    #[must_use]
    pub fn handle_for_dynamic_key(&self, key: u64) -> Option<EntityHandle> {
        let handle = self
            .dynamic_keys
            .iter()
            .find(|(_, candidate)| *candidate == key)
            .map(|(handle, _)| *handle)?;
        self.store.contains(handle).then_some(handle)
    }

    /// The authored or runtime id of an entity, when it is alive.
    #[must_use]
    pub fn instance_id_of(&self, handle: EntityHandle) -> Option<&str> {
        self.id_of(handle)
    }

    /// Model, optional character texture, scale and dynamic membership for an
    /// entity id. A replica needs this only when it must spawn a runtime actor
    /// that does not exist in its own level world.
    #[must_use]
    pub fn render_identity(&self, instance_id: &str) -> Option<(&str, Option<&str>, f32, bool)> {
        let handle = self.handle_of(instance_id)?;
        let renderable = self.components.renderables.get(handle)?;
        let scale = self
            .components
            .transforms
            .get(handle)
            .map_or(1.0, |transform| transform.scale);
        Some((
            renderable.model.as_str(),
            renderable.character_texture.as_deref(),
            scale,
            self.live_spawns.contains(&handle),
        ))
    }

    // ---- tick ----------------------------------------------------------

    /// Samples prepared handheld lighting for the following AI tick.
    ///
    /// `sample` returns incident intensity using the renderer's same cone,
    /// distance falloff and static/live geometry visibility. Its instance id
    /// lets the shared visibility query exclude the receiving mesh itself;
    /// walls, floors, doors and other objects must remain occluders. Five
    /// torso/head anchors make a genuinely visible partial body responsive.
    /// No geometry or visibility rule is duplicated in the entity runtime.
    pub fn update_light_observations(
        &mut self,
        delta_seconds: f32,
        player_eye: Vec3,
        mut sample: impl FnMut(&str, Vec3) -> f32,
    ) {
        let mut visibility_changed = false;
        for (handle, response) in self.components.light_responses.iter_mut() {
            let Some(instance_id) = self.names.id_of(handle).map(EntityId::as_str) else {
                continue;
            };
            let Some(transform) = self.components.transforms.get(handle) else {
                continue;
            };
            let size = response.sample_size.unwrap_or_else(|| {
                self.components
                    .nav_agents
                    .get(handle)
                    .map_or(PROP_FALLBACK_SIZE, |body| {
                        [body.radius * 2.0, body.height, body.radius * 2.0]
                    })
            });
            let intensity = crate::engine::lighting::flashlight::observe_receiver(
                transform.position,
                transform.yaw_degrees,
                size,
                |point| sample(instance_id, point),
            );
            let hidden = response.hidden();
            response.observe(intensity, delta_seconds);
            visibility_changed |= hidden != response.hidden();
            let target = (response.active && player_eye.is_finite()).then_some(player_eye);
            let _response_changed = self.ai.set_light_response(handle, target);
        }
        if visibility_changed {
            self.rebuild_entity_frames();
        }
    }

    /// Current direct-light observations for trace and acceptance tooling.
    pub fn light_response_observations(
        &self,
    ) -> impl Iterator<Item = LightResponseObservation<'_>> {
        self.components
            .light_responses
            .iter()
            .filter_map(|(handle, response)| {
                let instance_id = self.id_of(handle)?;
                let transform = self.components.transforms.get(handle)?;
                Some(LightResponseObservation {
                    instance_id,
                    position: transform.position,
                    intensity: response.intensity,
                    active: response.active,
                })
            })
    }

    pub(crate) fn script_player_visible(
        &self,
        handle: EntityHandle,
        deferred_ns: &std::sync::atomic::AtomicU64,
    ) -> bool {
        self.script_sight.visible(handle, Some(deferred_ns))
    }

    pub(crate) fn script_event_context(&self) -> Option<(&str, &str, Option<&str>)> {
        self.script_event.as_ref().map(|event| {
            (
                event.kind.name(),
                event.key.as_str(),
                event.actor.and_then(|handle| self.id_of(handle)),
            )
        })
    }

    /// Runtime-only removal capability; authored entities cannot be deleted by Lua.
    pub(crate) fn is_runtime_spawn(&self, id: &str) -> bool {
        self.handle_of(id)
            .is_some_and(|handle| self.live_spawns.contains(&handle))
    }

    /// Query transforms follow solved physics even in a level with no item
    /// triggers. Use the actual shape centre independently of the transform.
    pub(crate) fn observe_physical_bodies<'a>(
        &mut self,
        bodies: impl Iterator<Item = (crate::engine::physics::ItemPhysicalBody, &'a str)>,
    ) {
        self.script_physical.clear();
        self.ai_physical.clear();
        let observing = self.scripts.has_enabled_modules() || !self.ai.is_empty();
        let observe_releases = !self.guests.is_empty();
        for (body, instance) in bodies {
            self.observe_physical_snapshot(
                instance,
                body.current,
                ai_runtime::PhysicalObservation {
                    key: body.key,
                    center: body.centre,
                    half: body.half_extents,
                    held: body.held,
                    release: if observe_releases { body.release } else { None },
                    bounds: observe_releases.then_some(body.current_bounds),
                    sleeping: body.sleeping,
                    pose: Some((body.model_origin, body.rotation)),
                },
                observing.then_some(body.up_y),
            );
        }
    }

    fn observe_physical_snapshot(
        &mut self,
        instance: &str,
        position: Vec3,
        body: ai_runtime::PhysicalObservation,
        up_y: Option<f32>,
    ) {
        if let Some(handle) = self.handle_of(instance)
            && let Some(transform) = self.components.transforms.get_mut(handle)
        {
            transform.position = position;
            if let Some(axis_y) = up_y {
                self.script_physical
                    .push((handle, axis_y, body.held, body.sleeping));
            }
            // Tall Guest release and bounds use that same generation-checked handle.
            let _old = self.ai_physical.insert(handle, body);
        }
    }

    /// Attaches the application's package-scoped save before the first script tick.
    pub fn attach_campaign(&mut self, campaign: crate::engine::scripting::SharedCampaign) {
        self.campaign = campaign;
    }

    /// Publishes a bounded owned identity snapshot before script invocation.
    pub fn observe_held_item(&mut self, item: Option<String>) {
        self.script_held_item = item;
    }

    /// Completes ownership only after the physics item was removed successfully.
    pub fn confirm_handoff(&mut self, target: &str, item: &str) {
        if let Some(handle) = self.handle_of(target)
            && let Some(carry) = self.components.carries.get_mut(handle)
        {
            carry.item = Some(item.to_string());
            self.next_ai_objects = 0.0;
            self.script_held_item = None;
            self.rebuild_entity_frames();
        }
    }

    /// Clears actor ownership only after the original physical body was restored.
    pub fn confirm_item_release(&mut self, target: &str) {
        if let Some(handle) = self.handle_of(target)
            && let Some(carry) = self.components.carries.get_mut(handle)
        {
            carry.item = None;
            // Refresh bounded ownership observations after physical restoration.
            self.next_ai_objects = 0.0;
            self.rebuild_entity_frames();
        }
    }

    /// Retires locomotion/interaction after the presentation guard hid both meshes.
    pub fn confirm_carry_retired(&mut self, target: &str) {
        if let Some(handle) = self.handle_of(target) {
            if let Some(carry) = self.components.carries.get_mut(handle) {
                carry.retired = true;
            }
            let _frozen = self.ai.mark_caught(handle);
            self.rebuild_interactables_from_tables();
            self.rebuild_entity_frames();
        }
    }

    /// Explicit lifetime evidence; ordinary ticks do not allocate this snapshot.
    #[must_use]
    pub fn script_resources(&self) -> serde_json::Value {
        self.scripts.resource_snapshot()
    }

    /// Typed script failure status; successful host notices are informational.
    #[must_use]
    pub fn script_failed(&self) -> bool {
        self.scripts.has_failures()
    }
    /// Bounded diagnostics for the current script run.
    #[must_use]
    pub fn script_diagnostics(&self) -> &[String] {
        self.scripts.diagnostics()
    }

    /// Begins the shared script budget before native frame input is dispatched.
    pub(crate) const fn begin_script_frame(&mut self) {
        self.scripts.begin_frame();
    }

    /// Optional player-requested guidance uses the same scoped VM/action budgets.
    /// True requests the caller's shared player/world reset lifecycle.
    pub fn request_hint(&mut self) -> bool {
        let mut runtime = std::mem::take(&mut self.scripts);
        let mut player_reset = false;
        for path in runtime.hints() {
            if !runtime.has_callback_budget() {
                break;
            }
            let actions = runtime.call(&path, "hint", self, None, None, 0.0);
            if self.dispatch_actions(&actions, None).player_reset {
                player_reset = true;
                break;
            }
        }
        self.scripts = runtime;
        player_reset
    }

    fn tick_script_callbacks(&mut self, delta: f32, tick: &mut WorldTick) {
        let reserve_sequence_call = self.has_waiting_sequence_script();
        let mut runtime = std::mem::take(&mut self.scripts);
        for (index, handler) in runtime.automatic().into_iter().flatten() {
            let Some(actions) =
                runtime.call_automatic(index, handler, self, delta, reserve_sequence_call)
            else {
                break;
            };
            let report = self.dispatch_actions(&actions, None);
            tick.record_dispatch(&report);
            if tick.player_reset {
                break;
            }
        }
        self.scripts = runtime;
    }

    /// Advances the whole runtime by one frame.
    pub fn tick(&mut self, ctx: &WorldContext<'_>) -> WorldTick {
        self.tick_simulation(ctx, true, None, None)
    }

    /// The game advances routes and fades immediately after the entity tick.
    /// They read live controllers and transforms, not the render handoff.
    /// Publish once across that boundary; resets skip both end-of-tick phases.
    pub(crate) fn tick_with_routes(
        &mut self,
        ctx: &WorldContext<'_>,
        routes: &RouteWorld<'_>,
        shared_walls: Option<&std::sync::Arc<Vec<WallAabb>>>,
        entry_boards: Option<&mut dyn horde::EntryBoards>,
    ) -> WorldTick {
        let mut tick = self.tick_simulation(ctx, false, shared_walls, entry_boards);
        if !tick.player_reset {
            tick.frames_dirty = self.advance_routes_and_fades(
                ctx.delta_seconds,
                routes,
                Some(ctx.eye),
                tick.frames_dirty,
            );
            self.publish_tick_frames(&mut tick);
        }
        tick
    }

    fn publish_tick_frames(&mut self, tick: &mut WorldTick) {
        tick.frames_dirty |= !tick.frames_dirty && self.creature_frames_changed();
        if tick.frames_dirty {
            self.rebuild_entity_frames();
        } else {
            self.refresh_balloon_frames();
        }
    }

    fn tick_simulation(
        &mut self,
        ctx: &WorldContext<'_>,
        publish: bool,
        shared_walls: Option<&std::sync::Arc<Vec<WallAabb>>>,
        entry_boards: Option<&mut dyn horde::EntryBoards>,
    ) -> WorldTick {
        self.tick_health(ctx.delta_seconds);
        let mut tick = WorldTick::default();
        self.script_player = ctx.feet;
        if self.script_form.as_deref() != ctx.form_model {
            self.script_form = ctx.form_model.map(str::to_string);
        }
        // Capture before any script, movement or event can mutate this world.
        self.script_sight.clear();
        if self.scripts.has_enabled_modules() && !self.ai.is_empty() {
            self.script_sight.capture(
                ctx,
                shared_walls,
                self.ai.agents(),
                &self.doors,
                &self.item_obstacles.all,
            );
        }
        self.spawns_this_tick = 0;
        self.scripts.begin_tick();
        let mut sync_creatures = false;
        if ctx.delta_seconds.is_finite() && ctx.delta_seconds > 0.0 {
            self.sim_time += ctx.delta_seconds;
            self.tick_bindings(ctx.delta_seconds);
            self.schedule_pending_terminal_event(&mut tick);
            if tick.player_reset {
                return tick;
            }
            self.tick_script_callbacks(ctx.delta_seconds, &mut tick);
            if tick.player_reset {
                return tick;
            }
            self.tick_timers(ctx.delta_seconds, &mut tick);
            self.tick_sequences(ctx, &mut tick);
            if tick.player_reset {
                return tick;
            }
            tick.frames_dirty |= self.tick_encounter(ctx);
            if let Some(boards) = entry_boards {
                tick.frames_dirty |= self.tick_horde(ctx, boards);
            }
            self.tick_npc_pistols(ctx);
            self.tick_ai(ctx, &mut tick);
            self.tick_creatures(ctx);
            let transforms: Vec<_> = self
                .guests
                .iter()
                .map(|guest| {
                    (
                        guest.state.id.clone(),
                        guest.state.position,
                        guest.state.yaw,
                    )
                })
                .collect();
            for (id, position, yaw) in transforms {
                if let Some(handle) = self.handle_of(&id)
                    && let Some(transform) = self.components.transforms.get_mut(handle)
                {
                    transform.position = position;
                    transform.yaw_degrees = yaw.to_degrees();
                }
            }
            sync_creatures = !self.guests.is_empty() || !self.feltlings.is_empty();
            self.tick_moves(ctx, &mut tick);
            self.tick_lifetimes(ctx.delta_seconds, &mut tick);
        }
        // Player interactions may still enqueue actions while world time is
        // stopped. Dispatch those without advancing any simulation controller.
        self.pump_events(&mut tick);
        self.report_queue_refusals(&mut tick);
        // Keep the original gameplay synchronization boundary, independent
        // of whether the resulting render frames need replacing.
        if tick.frames_dirty || sync_creatures {
            self.sync_transformed_interactables();
            self.sync_routed_interactables();
        }
        if publish {
            // Standalone ticks historically sampled cycle fades when creatures
            // also triggered publication; keep that handoff without the rebuild.
            tick.frames_dirty |= sync_creatures && !tick.frames_dirty && self.cycle_fade_changed();
            self.publish_tick_frames(&mut tick);
        }
        tick
    }

    /// Publishes current physical solids and the subset used for NPC locomotion.
    pub(crate) fn sync_item_obstacles(&mut self, items: &crate::engine::physics::ItemWorld) {
        self.item_obstacles.clear();
        for (key, bounds, blocks_npc) in items
            .item_obstacles()
            .take(crate::engine::physics::MAX_ITEM_BODIES)
        {
            self.item_obstacles.all.push(bounds);
            self.item_obstacles.keys.push(key);
            if blocks_npc {
                self.item_obstacles.locomotion.push(bounds);
            }
        }
    }

    /// Assigns a developer inspection goal to a live agent using normal motion.
    pub fn set_ai_navigation_goal(&mut self, id: &str, goal: Vec3) -> bool {
        self.ai.set_navigation_goal(id, goal)
    }

    fn refresh_ai_targets(&mut self, ctx: &WorldContext<'_>) {
        let mut player = if self
            .ai_targets
            .last()
            .is_some_and(|target| target.handle == crate::engine::ai::PLAYER_TARGET_HANDLE)
        {
            self.ai_targets.pop()
        } else {
            None
        }
        .unwrap_or_else(|| ai_player_target(ctx));
        self.ai.write_target_snapshot(&mut self.ai_targets);
        player.position = ctx.feet;
        player.radius = ctx.body_half;
        player.height = ctx.body_height;
        self.ai_targets.push(player);
    }

    /// Advances the shared AI runtime: perception, decisions, locomotion,
    /// catch detection and the stimuli and commands the tick produced.
    fn tick_ai(&mut self, ctx: &WorldContext<'_>, tick: &mut WorldTick) {
        self.age_stimuli(ctx.delta_seconds);
        if self.ai.is_empty() {
            return;
        }
        self.ai_use_acks
            .retain(|ack| self.ai.operation_exists(ack.token));
        self.refresh_ai_objects();
        self.refresh_ai_targets(ctx);
        let scripted: Vec<EntityHandle> = self
            .sequence_runs
            .iter()
            .map(|run| run.owner)
            .chain(self.moves.iter().map(|goal| goal.entity))
            .chain(
                self.scripted_poses
                    .iter()
                    .filter_map(|id| self.handle_of(id)),
            )
            .chain(self.horde_scripted_handles())
            .collect();
        let player_sight = |handle| self.script_sight.visible(handle, None);
        let ai_ctx = AiTickContext {
            delta: ctx.delta_seconds,
            sim_time: self.sim_time,
            nav: ctx.nav,
            doors: &self.doors,
            door_version: self.doors.version(),
            walls: ctx.walls,
            index: ctx.index,
            floor: &self.floor,
            ceiling: &self.ceiling,
            leaves: &self.door_colliders,
            targets: &self.ai_targets,
            stimuli: self.stimuli.make_contiguous(),
            scripted: &scripted,
            obstacles: &self.item_obstacles.locomotion,
            sight_obstacles: &self.item_obstacles.all,
            sight_obstacle_keys: &self.item_obstacles.keys,
            objects: &self.ai_objects,
            player_sight: Some(&player_sight),
            use_acks: &self.ai_use_acks,
        };
        let mut outcome = AiOutcome::default();
        self.ai.carry_on_escalators(
            &ai_ctx,
            &self.fixed_mechanisms.escalators,
            self.fixed_mechanisms.belt_seconds,
            &mut outcome,
        );
        self.ai.tick(&ai_ctx, &mut outcome);
        self.apply_ai_effects(std::mem::take(&mut outcome.task_effects), tick);
        tick.frames_dirty |= outcome.transitions > 0 || outcome.cues_changed;
        for (handle, position, yaw_degrees, spawned) in outcome.moved {
            if let Some(transform) = self.components.transforms.get_mut(handle) {
                transform.position = position;
                transform.yaw_degrees = yaw_degrees;
            }
            if spawned && let Some(key) = self.dynamic_key(handle) {
                self.commands.push(WorldCommand::SetDynamicTransform {
                    entity: key,
                    position,
                    yaw_degrees,
                });
            }
            tick.frames_dirty = true;
        }
        for (kind, subject, key, actor) in outcome.events {
            let _event_queued = self.emit_depth(kind, subject, &key, actor, 0);
        }
        for (door_id, agent) in outcome.door_requests {
            if let Some(index) = self.doors.index_of(&door_id)
                && let Some(door) = self.doors.get(index)
            {
                self.note_stimulus(
                    Vec3::new(door.def.x, door.base_y(), door.def.z),
                    5.0,
                    "door",
                    self.handle_of(&door_id),
                );
            }
            let origin = self
                .components
                .transforms
                .get(agent)
                .map(|pose| pose.position);
            let _ = self.doors.request_open_from(&door_id, origin);
        }
        for stimulus in outcome.stimuli {
            self.push_stimulus(stimulus);
        }
        tick.events_processed = tick
            .events_processed
            .saturating_add(outcome.transitions)
            .min(MAX_EVENTS_PER_TICK);
    }

    fn guest_ambient(&self) -> Vec<guest_acoustics::Ambient> {
        let creature_handles: Vec<_> = self
            .guests
            .iter()
            .filter_map(|guest| self.handle_of(&guest.state.id))
            .collect();
        let ambient: Vec<_> = self
            .components
            .audio
            .iter()
            .filter(|(handle, emitter)| {
                !creature_handles.contains(handle)
                    && emitter.enabled
                    && emitter.playing
                    && emitter.looped
            })
            .take(128)
            .filter_map(|(handle, emitter)| {
                let profile = self
                    .guest_acoustics
                    .catalog
                    .as_ref()?
                    .hearing_profile(&emitter.sound)?;
                Some(guest_acoustics::Ambient {
                    position: self.components.transforms.get(handle)?.position,
                    amplitude: profile.0 * emitter.gain,
                    attenuation: emitter.attenuation.unwrap_or(profile.1),
                    spatial: emitter.spatial.unwrap_or(profile.2),
                })
            })
            .collect();
        ambient
    }

    fn finish_prey_events(
        &mut self,
        prey_events: Vec<(
            String,
            String,
            u64,
            EntityHandle,
            crate::engine::tall_guest::CaptureTick,
        )>,
    ) {
        for (guest, id, key, handle, events) in prey_events {
            if events.latched {
                self.commands.push(WorldCommand::StopSound { entity: key });
                if let Some(owner) = self.handle_of(&guest) {
                    let _queued = self.emit_depth(EventKind::Caught, owner, &id, Some(handle), 0);
                }
            }
            if events.consumed && self.store.contains(handle) && self.despawn_handle(handle) {
                let _recorded = self.emit_state(
                    &guest,
                    "prey_consumed",
                    StateValue::Text(format!("{id}:{key}")),
                    None,
                    0,
                );
            }
        }
        let transforms: Vec<_> = self
            .feltlings
            .iter()
            .map(|prey| (prey.state.id.clone(), prey.state.position, prey.state.yaw))
            .collect();
        for (id, position, yaw) in transforms {
            if let Some(handle) = self.handle_of(&id)
                && let Some(transform) = self.components.transforms.get_mut(handle)
            {
                transform.position = position;
                transform.yaw_degrees = yaw.to_degrees();
            }
        }
        self.sync_feltling_interactables();
    }

    fn tick_creatures(&mut self, ctx: &WorldContext<'_>) {
        if self.feltlings.is_empty() && self.guests.is_empty() {
            // Load, reset and retirement publish their own collider changes.
            return;
        }
        let mut leaves = Vec::with_capacity(self.door_colliders.len());
        leaves.extend_from_slice(
            self.door_colliders
                .get(..self.guest_collider_start)
                .unwrap_or(&[]),
        );
        let door_count = leaves.len();
        let mut prey_bodies = Vec::new();
        if !self.feltlings.is_empty() {
            for guest in &self.guests {
                if !self.physics_actors.contains_key(&guest.state.id) {
                    leaves.extend_from_slice(guest.posed_colliders());
                }
            }
            self.release_orphaned_prey(ctx, &mut leaves);
            prey_bodies.extend(self.feltling_controller_bodies());
            self.tick_feltlings(ctx, &mut leaves, &mut prey_bodies);
            leaves.truncate(door_count);
        }
        // Feltling-only ticks have already published poses and interactables.
        if !self.guests.is_empty() {
            self.tick_guests(ctx, &mut leaves, &mut prey_bodies);
        }
    }

    fn acoustic_prey(
        &self,
        prey_handles: &[Option<(u64, EntityHandle)>],
        prey_bodies: &[Option<DoorCollider>],
    ) -> Vec<crate::engine::tall_guest::prey::AcousticTarget> {
        self.feltlings
            .iter()
            .zip(prey_handles.iter().zip(prey_bodies))
            .filter_map(|(prey, (identity, body))| Some((prey, identity, (*body)?)))
            .enumerate()
            .filter(|(_, (prey, _, _))| prey.attachment.is_none() && prey.enabled())
            .filter_map(|(leaf_offset, (prey, identity, collider))| {
                let (key, _) = (*identity)?;
                Some(crate::engine::tall_guest::prey::AcousticTarget {
                    id: prey.state.id.clone(),
                    key,
                    position: prey.state.position,
                    crown: prey.acoustic_position(),
                    heading: prey.state.yaw,
                    collider,
                    leaf_offset,
                })
            })
            .collect()
    }

    fn tick_guests(
        &mut self,
        ctx: &WorldContext<'_>,
        leaves: &mut Vec<DoorCollider>,
        prey_bodies: &mut [Option<DoorCollider>],
    ) {
        let prey_handles: Vec<_> = self
            .feltlings
            .iter()
            .map(|prey| {
                if self.physics_actors.contains_key(&prey.state.id) {
                    return None;
                }
                let handle = self.handle_of(&prey.state.id)?;
                Some((self.stable_key(handle)?, handle))
            })
            .collect();
        let prey_identity = |key| {
            prey_handles.iter().enumerate().find_map(|(index, entry)| {
                let (identity, handle) = (*entry)?;
                (identity == key).then_some((index, handle))
            })
        };
        // Acoustic evidence keeps the original pose and offsets. Collision
        // leaves below instead follow any accepted capture motion.
        let prey_targets = self.acoustic_prey(&prey_handles, prey_bodies);
        let mut prey_events = Vec::new();
        let door_count = leaves.len();
        leaves.extend(prey_bodies.iter().flatten().copied());
        let mut prey_end = leaves.len();
        let ambient = self.guest_ambient();
        let stimuli = self.stimuli.make_contiguous();
        let mut catches = Vec::new();
        for guest_index in 0..self.guests.len() {
            let (earlier, tail) = self.guests.split_at_mut(guest_index);
            let Some((guest, later)) = tail.split_first_mut() else {
                break;
            };
            if self.physics_actors.contains_key(&guest.state.id) {
                continue;
            }
            leaves.truncate(prey_end);
            // Keep original actor order, but borrow earlier actors' accepted
            // poses instead of copying every actor into a separate snapshot.
            for other in earlier.iter().chain(later.iter()) {
                if !self.physics_actors.contains_key(&other.state.id) {
                    leaves.extend_from_slice(other.posed_colliders());
                }
            }
            if guest.capture.is_none() {
                let scene = guest_sensing::PropScene {
                    prey_leaf_start: door_count,
                    prey: &prey_targets,
                    items: &self.ai_physical,
                    layout: &self.guest_acoustics,
                    ambient: &ambient,
                    doors: &self.doors,
                    leaves,
                    solids: &self.item_obstacles.all,
                };
                guest.tick(ctx, leaves, &self.item_obstacles, stimuli, &scene);
                if let Some(key) = guest.prey_key()
                    && let Some((target, _)) = prey_identity(key)
                    && let Some(prey) = self.feltlings.get_mut(target)
                {
                    let _started = guest.begin_capture(prey, key);
                }
            } else if let Some(key) = guest.prey_key() {
                let identity = prey_identity(key);
                let mut rebuild_prey_leaves = guest.capture_owns_prey()
                    && identity.is_some_and(|(index, _)| {
                        Self::exclude_capture_prey(leaves, door_count, prey_bodies, index)
                    });
                let target = identity.and_then(|(index, _)| self.feltlings.get_mut(index));
                let events = guest.tick_capture(ctx, leaves, &self.item_obstacles.all, target);
                if let Some((index, handle)) = identity
                    && let Some(prey) = self.feltlings.get(index)
                    && let Some(body) = prey_bodies.get_mut(index)
                {
                    let current = prey.collider();
                    rebuild_prey_leaves |= *body != current;
                    *body = current;
                    prey_events.push((
                        guest.state.id.clone(),
                        prey.state.id.clone(),
                        key,
                        handle,
                        events,
                    ));
                }
                if rebuild_prey_leaves {
                    leaves.truncate(door_count);
                    leaves.extend(prey_bodies.iter().flatten().copied());
                    prey_end = leaves.len();
                }
            }
            if guest.take_attack_request() {
                catches.push(guest.state.id.clone());
            }
        }
        // Consuming prey can retire a controller and change indices.
        let membership_may_change = prey_events
            .iter()
            .any(|(_, _, _, _, events)| events.consumed);
        self.finish_prey_events(prey_events);
        self.publish_guest_colliders((!membership_may_change).then_some(prey_bodies));
        for id in catches {
            if let Some(handle) = self.handle_of(&id) {
                let _queued = self.emit_depth(EventKind::Caught, handle, "player", Some(handle), 0);
            }
        }
    }

    fn exclude_capture_prey(
        leaves: &mut Vec<DoorCollider>,
        door_count: usize,
        bodies: &[Option<DoorCollider>],
        index: usize,
    ) -> bool {
        let Some((before, tail)) = bodies.split_at_checked(index) else {
            return false;
        };
        let Some(Some(body)) = tail.first() else {
            return false;
        };
        let Some(slot) = door_count.checked_add(before.iter().flatten().count()) else {
            return false;
        };
        if leaves.get(slot) != Some(body) {
            return false;
        }
        let _removed = leaves.remove(slot);
        true
    }

    /// Physical evidence remains independent of audio-device admission.
    pub fn note_guest_impact(&mut self, impact: crate::engine::physics::ImpactEvent) {
        for guest in &mut self.guests {
            if !self.physics_actors.contains_key(&guest.state.id) {
                guest.hear_impact(impact);
            }
        }
    }

    pub fn guest_diagnostics(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.guests
                .iter()
                .map(crate::engine::tall_guest::Guest::diagnostics)
                .collect(),
        )
    }

    pub fn take_guest_sounds(&mut self) -> Vec<(u64, crate::engine::tall_guest::Sound)> {
        let sounds: Vec<_> = self
            .guests
            .iter_mut()
            .flat_map(crate::engine::tall_guest::Guest::take_sounds)
            .collect();
        sounds
            .into_iter()
            .filter_map(|sound| {
                let key = self
                    .handle_of(&sound.owner)
                    .and_then(|handle| self.stable_key(handle))?;
                Some((key, sound))
            })
            .collect()
    }

    /// Ages every queued stimulus and drops the stale ones.
    fn age_stimuli(&mut self, delta: f32) {
        for stimulus in &mut self.stimuli {
            stimulus.age += delta;
        }
        while self
            .stimuli
            .front()
            .is_some_and(|stimulus| !stimulus.is_fresh(0.0))
        {
            let _ = self.stimuli.pop_front();
        }
        while self.stimuli.len() > crate::engine::ai::perception::MAX_STIMULI {
            let _ = self.stimuli.pop_front();
        }
    }

    /// Publishes one gameplay stimulus for AI hearing.
    pub fn push_stimulus(&mut self, stimulus: AiStimulus) {
        if !stimulus.position.is_finite()
            || !stimulus.radius.is_finite()
            || stimulus.radius <= 0.0
            || !stimulus.loudness.is_finite()
            || stimulus.loudness <= 0.0
        {
            return;
        }
        while self.stimuli.len() >= crate::engine::ai::perception::MAX_STIMULI {
            let _ = self.stimuli.pop_front();
        }
        self.stimuli.push_back(stimulus);
    }

    /// Publishes a player footstep once, with one world-local identity shared by
    /// typed hearing memory and playback provenance. Queue reset never replays it.
    pub fn note_player_footstep(
        &mut self,
        position: Vec3,
        movement: crate::engine::ai::perception::PlayerMovement,
    ) -> u64 {
        self.player_step_serial = self.player_step_serial.saturating_add(1);
        self.push_stimulus(AiStimulus::player_footstep(
            position,
            movement,
            self.player_step_serial,
        ));
        self.player_step_serial
    }

    /// Convenience publisher for a stimulus at a position.
    pub fn note_stimulus(
        &mut self,
        position: Vec3,
        radius: f32,
        category: &str,
        source: Option<EntityHandle>,
    ) {
        self.push_stimulus(AiStimulus {
            position,
            radius,
            loudness: 1.0,
            category: category.to_string(),
            source,
            age: 0.0,
            player_movement: None,
            movement_serial: None,
        });
    }

    /// Resolve both actors together so a wrong or retired participant cannot
    /// leave just one character suspended.
    pub(crate) fn conversation_actors(
        &self,
        [speaker, companion]: &[String; 2],
    ) -> Option<[EntityHandle; 2]> {
        let pair = [self.handle_of(speaker)?, self.handle_of(companion)?];
        self.ai.can_converse(pair).then_some(pair)
    }

    pub(crate) fn player_interacting_with(&self, actors: [EntityHandle; 2]) -> bool {
        self.script_event.as_ref().is_some_and(|event| {
            event.kind == EventKind::Interact
                && event.actor == Some(crate::engine::ai::PLAYER_TARGET_HANDLE)
                && actors.contains(&event.subject)
        })
    }

    /// The shared AI runtime.
    #[must_use]
    pub const fn ai(&self) -> &AiWorld {
        &self.ai
    }

    /// The shared AI runtime, mutable for scripted encounters.
    pub const fn ai_mut(&mut self) -> &mut AiWorld {
        &mut self.ai
    }

    /// Every live stimulus.
    #[must_use]
    pub fn stimuli(&self) -> Vec<AiStimulus> {
        self.stimuli.iter().cloned().collect()
    }

    /// Simulation seconds since the world was resolved.
    #[must_use]
    pub const fn sim_time(&self) -> f32 {
        self.sim_time
    }

    /// How many authored sequences are running right now.
    #[must_use]
    pub const fn active_sequences(&self) -> usize {
        self.sequence_runs.len()
    }

    /// Folds every event-queue refusal since the last report into the tick,
    /// so a producer that ran before the pump (a volume edge, a timer, a
    /// sequence step, an interaction) is never silently dropped.
    fn report_queue_refusals(&mut self, tick: &mut WorldTick) {
        let dropped = self.events.dropped();
        let refused = dropped.saturating_sub(self.reported_drops);
        if refused == 0 {
            return;
        }
        self.reported_drops = dropped;
        tick.events_dropped = tick.events_dropped.saturating_add(refused);
        warn_once(
            "event-queue-full",
            format!(
                "[entities] the event queue refused {refused} record(s) this tick; the \
                 producers' work was dropped and reported"
            ),
        );
    }

    /// Advances every moving door and republishes its collider and aim bound.
    pub fn update_doors(&mut self, ctx: &WorldContext<'_>) -> usize {
        self.fixed_mechanisms.interaction_doors.clear();
        self.fixed_mechanisms.stepped_doors.clear();
        let panels_moved = self.advance_panels(ctx);
        if !self.doors.any_moving()
            && !self
                .fixed_mechanisms
                .animated_doors
                .iter()
                .any(crate::engine::animated_door::AnimatedDoor::is_moving)
            && panels_moved == 0
        {
            return 0;
        }
        self.fixed_mechanisms.stepped_doors.extend(
            self.doors
                .iter()
                .map(crate::engine::door::DoorRuntime::is_moving)
                .chain(
                    self.fixed_mechanisms
                        .animated_doors
                        .iter()
                        .map(crate::engine::animated_door::AnimatedDoor::is_moving),
                ),
        );
        self.advance_door_leaves(ctx, panels_moved, false)
    }

    fn record_door_action(&mut self, report: &mut DispatchReport, slot: usize) {
        report.doors_acted = report.doors_acted.saturating_add(1);
        let mechanisms = &mut self.fixed_mechanisms;
        // A blocked, reversed or just-settled leaf already spent this frame's delta.
        if mechanisms.local_interaction && mechanisms.stepped_doors.get(slot) != Some(&true) {
            let requested = &mut mechanisms.interaction_doors;
            if slot >= requested.len() {
                requested.resize(slot.saturating_add(1), false);
            }
            if let Some(start) = requested.get_mut(slot) {
                *start = true;
            }
        }
    }

    pub(crate) const fn interaction_started_door(&self) -> bool {
        !self.fixed_mechanisms.interaction_doors.is_empty()
    }

    pub(crate) fn start_interaction_doors(&mut self, ctx: &WorldContext<'_>) {
        if self.interaction_started_door() {
            let _moved = self.advance_door_leaves(ctx, 0, true);
            self.fixed_mechanisms.interaction_doors.clear();
        }
    }

    fn advance_door_leaves(
        &mut self,
        ctx: &WorldContext<'_>,
        panels_moved: usize,
        after_input: bool,
    ) -> usize {
        let eligible = |index: usize| {
            !after_input || self.fixed_mechanisms.interaction_doors.get(index) == Some(&true)
        };
        let player = ctx.feet;
        let body = ctx.body_height;
        let index = ctx.index;
        let walls = ctx.walls;
        let agents = self.ai.agents();
        let obstacles = &self.item_obstacles.all;
        let guests = &self.guests;
        let feltlings = &self.feltlings;
        let physics_actors = &self.physics_actors;
        let hits_creature = |candidate: &DoorCollider| {
            guests.iter().any(|guest| {
                !physics_actors.contains_key(&guest.state.id) && guest.door_intersects(candidate)
            }) || feltlings
                .iter()
                .filter(|actor| !physics_actors.contains_key(&actor.state.id))
                .filter_map(crate::engine::feltling::Feltling::collider)
                .any(|occupancy| candidate.overlaps_leaf(&occupancy))
        };
        let mut moved = self
            .doors
            .advance_selected(ctx.delta_seconds, eligible, |_, candidate| {
                door_pose_hits_player(candidate, player, body, ctx.body_half)
                    || hits_creature(candidate)
                    || door_pose_hits_static(index, walls, candidate)
                    || agents.iter().any(|agent| {
                        !matches!(agent.state, crate::engine::ai::AiState::Hidden)
                            && candidate.overlaps_body_y(agent.position.y, agent.profile.height)
                            && candidate.overlaps_disc(
                                agent.position.x,
                                agent.position.z,
                                agent.profile.radius,
                            )
                    })
                    || obstacles
                        .iter()
                        .any(|solid| door_pose_hits_box(candidate, solid))
            });
        for slot in 0..self.fixed_mechanisms.animated_doors.len() {
            if !eligible(self.doors.len().saturating_add(slot))
                || self
                    .fixed_mechanisms
                    .animated_doors
                    .get(slot)
                    .is_none_or(|door| !door.is_moving())
            {
                continue;
            }
            let other: Vec<DoorCollider> = self
                .doors
                .colliders()
                .into_iter()
                .chain(
                    self.fixed_mechanisms
                        .animated_doors
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| *i != slot)
                        .flat_map(|(_, door)| door.colliders().iter().copied()),
                )
                .collect();
            let Some(door) = self.fixed_mechanisms.animated_doors.get_mut(slot) else {
                continue;
            };
            if door.advance(ctx.delta_seconds, |candidate| {
                door_pose_hits_player(candidate, player, body, ctx.body_half)
                    || hits_creature(candidate)
                    || walls.iter().any(|wall| door_pose_hits_box(candidate, wall))
                    || obstacles
                        .iter()
                        .any(|solid| door_pose_hits_box(candidate, solid))
                    || agents.iter().any(|agent| {
                        !matches!(agent.state, crate::engine::ai::AiState::Hidden)
                            && candidate.overlaps_body_y(agent.position.y, agent.profile.height)
                            && candidate.overlaps_disc(
                                agent.position.x,
                                agent.position.z,
                                agent.profile.radius,
                            )
                    })
                    || other.iter().any(|leaf| candidate.overlaps_leaf(leaf))
            }) {
                moved = moved.saturating_add(1);
                self.doors.notify_clearance_changed();
            }
        }
        moved = moved.saturating_add(panels_moved);
        if moved > 0 {
            self.rebuild_door_colliders();
            self.sync_door_interactables();
            self.rebuild_entity_frames();
        }
        moved
    }

    /// Notifies the world that one character finished a one-shot animation.
    ///
    /// `clip` is the clip that completed; an empty name falls back to the
    /// entity's `animation` component, so an `animation_complete` binding
    /// filtered by clip matches the live event.
    pub fn notify_animation_complete(&mut self, instance_id: &str, clip: &str) {
        if self.animation_override(instance_id).is_some_and(|cue| {
            matches!(
                cue,
                PoseCue::Clip {
                    once: true,
                    name: _,
                    paused: _
                }
            )
        }) {
            let _released = self.scripted_poses.remove(instance_id);
        }
        let Some(handle) = self.handle_of(instance_id) else {
            return;
        };
        let completed_clip = if clip.trim().is_empty() {
            // The renderer reports completion by instance id, not clip name.
            // The authoritative name is the entity's `animation` component
            // when it has one, otherwise the cue the entity runtime cued last
            // (`play_animation`), so a sequence can wait for a named clip.
            self.components
                .animations
                .get(handle)
                .map(|animation| animation.clip.clone())
                .or_else(|| {
                    self.animation_override(instance_id)
                        .and_then(PoseCue::clip_name)
                        .map(str::to_string)
                })
                .unwrap_or_default()
        } else {
            clip.to_string()
        };
        if let Some(animation) = self.components.animations.get_mut(handle) {
            animation.playing = false;
            animation.progress = 1.0;
        }
        for run in &mut self.sequence_runs {
            if run.owner != handle {
                continue;
            }
            let waiting = self
                .sequences
                .get(&run.sequence)
                .and_then(|def| run.current(def))
                .is_some_and(|step| match step {
                    SequenceStepDef::WaitAnimation {
                        clip: Some(wait_clip),
                        timeout: _,
                    } => *wait_clip == completed_clip,
                    SequenceStepDef::WaitAnimation {
                        clip: None,
                        timeout: _,
                    } => true,
                    SequenceStepDef::Camera {
                        seconds: _,
                        motion: _,
                        aim: _,
                    }
                    | SequenceStepDef::Action { action: _ }
                    | SequenceStepDef::Wait { seconds: _ }
                    | SequenceStepDef::Move {
                        x: _,
                        y: _,
                        z: _,
                        speed: _,
                    }
                    | SequenceStepDef::Face { yaw_degrees: _ }
                    | SequenceStepDef::Emit { on: _, key: _ }
                    | SequenceStepDef::SetState { name: _, value: _ }
                    | SequenceStepDef::Stop => false,
                });
            if waiting {
                run.animation_complete = true;
            }
        }
        let _event_queued = self.emit(
            EventKind::AnimationComplete,
            handle,
            &completed_clip,
            Some(handle),
        );
    }

    /// Advances every authored route and proximity fade, then republishes the
    /// entity frames.
    ///
    /// `player` is the player's current world position: the horizontal
    /// distance from it drives every proximity fade. `None` (load seeding and
    /// resets) holds the controllers, so no entity fades until the first frame
    /// the player is known.
    pub fn update_entities(&mut self, delta: f32, world: &RouteWorld<'_>, player: Option<Vec3>) {
        if self.advance_routes_and_fades(delta, world, player, false) {
            self.rebuild_entity_frames();
        }
    }

    #[expect(clippy::arithmetic_side_effects, reason = "bounded pose comparisons")]
    fn advance_routes_and_fades(
        &mut self,
        delta: f32,
        world: &RouteWorld<'_>,
        player: Option<Vec3>,
        mut frames_dirty: bool,
    ) -> bool {
        frames_dirty |= self.entity_frame_time.is_none();
        if !self
            .route_states
            .iter()
            .any(|state| !state.finished && !state.paused)
            && !self.any_enabled_fade()
        {
            return frames_dirty;
        }
        if !self.routes.is_empty() {
            let mut moved = false;
            for index in 0..self.routes.routes().len() {
                let Some(route) = self.routes.routes().get(index) else {
                    continue;
                };
                if self.physics_actors.contains_key(&route.instance_id) {
                    continue;
                }
                let Some(state) = self.route_states.get_mut(index) else {
                    continue;
                };
                if state.paused || state.finished {
                    continue;
                }
                let before = state.position;
                let before_yaw = state.yaw;
                let before_step = (state.step, state.blocked, state.finished);
                let trace = self.trigger_index.route_path(&route.instance_id, before);
                if let Some((path, times)) = trace {
                    route.advance_with_trace(state, delta, world, |position, fraction| {
                        path.push(position);
                        times.push(fraction);
                    });
                } else {
                    route.advance(state, delta, world);
                }
                if (state.position - before).length_squared() > f32::EPSILON
                    || (state.yaw - before_yaw).abs() > f32::EPSILON
                    || state.blocked
                {
                    moved = true;
                }
                let pose_changed =
                    state.position != before || state.yaw.to_bits() != before_yaw.to_bits();
                // A route's own cue only changes on a step, blocked or finish
                // transition. Compare the effective cue (including overrides)
                // without cloning it during steady waits or play steps.
                if !frames_dirty
                    && (pose_changed || before_step != (state.step, state.blocked, state.finished))
                {
                    let override_cue = self
                        .animation_overrides
                        .iter()
                        .rev()
                        .find(|(id, _)| id == &route.instance_id)
                        .map(|(_, cue)| cue);
                    frames_dirty |= self
                        .entity_frames
                        .iter()
                        .find(|frame| frame.instance_id == route.instance_id)
                        .is_none_or(|frame| {
                            frame.transform != Some((state.position, state.yaw))
                                || frame.cue.as_ref() != Some(override_cue.unwrap_or(&state.cue))
                        });
                }
            }
            if moved {
                self.sync_routed_interactables();
            }
        }
        let proximity_changed = self.advance_proximity_fades(delta, player);
        frames_dirty || proximity_changed || self.cycle_fade_changed()
    }

    /// Fixed substep the proximity fade controller integrates in, in seconds.
    ///
    /// Matches the frame loop's own fixed vertical substep
    /// (`VERTICAL_SUBSTEP`, 1/120 s), so a fade is frame-rate independent
    /// exactly like the jump and swim integration.
    const FADE_SUBSTEP_SECONDS: f32 = 1.0 / 120.0;

    /// Upper bound on one call's fade time, in seconds.
    ///
    /// A guard against a corrupt caller, not a tuning knob: the frame loop's
    /// own simulation delta is clamped to 0.1 s, so a real call is far below
    /// this and a pathological one cannot spin the substep loop.
    const MAX_FADE_STEP_SECONDS: f32 = 60.0;

    /// Upper bound on the substeps one [`Self::advance_proximity_fades`] call
    /// integrates: [`Self::MAX_FADE_STEP_SECONDS`] (60 s) divided by
    /// [`Self::FADE_SUBSTEP_SECONDS`] (1/120 s).
    const MAX_FADE_SUBSTEPS: usize = 7_200;

    /// Advances every proximity fade by `delta`, in fixed substeps.
    ///
    /// The direction each controller holds is decided once per call from the
    /// player's horizontal distance to the entity's **live** position (routes
    /// and AI advanced above, so a moving ghost fades against where it is);
    /// the live opacity then advances from its current value in
    /// [`Self::FADE_SUBSTEP_SECONDS`] substeps, so 30, 60 and 144 fps produce
    /// the same opacity for the same elapsed time and an interrupted fade
    /// never jumps.
    fn advance_proximity_fades(&mut self, delta: f32, player: Option<Vec3>) -> bool {
        let Some(player_position) = player.filter(|position| position.is_finite()) else {
            return false;
        };
        let handles: Vec<(EntityHandle, f32)> = self
            .components
            .fades
            .iter()
            .filter(|(_, fade)| fade.is_proximity())
            .map(|(handle, _)| {
                let distance = self
                    .live_position(handle)
                    .map_or(f32::INFINITY, |position| {
                        let dx = position.x - player_position.x;
                        let dz = position.z - player_position.z;
                        dx.hypot(dz)
                    });
                (handle, distance)
            })
            .collect();
        if handles.is_empty() {
            return false;
        }
        for (handle, distance) in &handles {
            if let Some(fade) = self.components.fades.get_mut(*handle) {
                fade.hold_direction(*distance);
            }
        }
        let step_delta = if delta.is_finite() {
            delta.clamp(0.0, Self::MAX_FADE_STEP_SECONDS)
        } else {
            0.0
        };
        let mut remaining = step_delta;
        let mut changed = false;
        // A bounded float countdown: at most the 60 s guard divided by the
        // substep, so a corrupt caller can never spin this loop.
        for _ in 0..Self::MAX_FADE_SUBSTEPS {
            if remaining <= 0.0 {
                break;
            }
            let step = remaining.min(Self::FADE_SUBSTEP_SECONDS);
            remaining -= step;
            for (handle, _) in &handles {
                if let Some(fade) = self.components.fades.get_mut(*handle) {
                    let before = fade.live_opacity;
                    fade.advance(step);
                    changed |= fade.enabled && fade.live_opacity.to_bits() != before.to_bits();
                }
            }
        }
        changed
    }

    fn cycle_fade_changed(&self) -> bool {
        let published_time = self.entity_frame_time.unwrap_or(self.sim_time);
        published_time.to_bits() != self.sim_time.to_bits()
            && self.components.fades.iter().any(|(_, fade)| {
                fade.enabled
                    && !fade.is_proximity()
                    && fade.opacity_at(published_time).to_bits()
                        != fade.opacity_at(self.sim_time).to_bits()
            })
    }

    /// The live world position of one entity, when it has one.
    ///
    /// An AI agent or routed entity reports its live state; everything else
    /// reports its transform. A proximity fade measures against this point, so
    /// it tracks the entity wherever its route, AI or spawn took it.
    fn live_position(&self, handle: EntityHandle) -> Option<Vec3> {
        let instance_id = self.id_of(handle)?;
        if let Some(agent) = self
            .ai
            .agents()
            .iter()
            .find(|agent| agent.instance_id == instance_id)
        {
            return Some(agent.position);
        }
        if self.physics_actors.contains_key(instance_id) {
            return self
                .components
                .transforms
                .get(handle)
                .map(|item| item.position);
        }
        for (index, route) in self.routes.routes().iter().enumerate() {
            if route.instance_id == instance_id {
                return self.route_states.get(index).map(|state| state.position);
            }
        }
        self.components
            .transforms
            .get(handle)
            .map(|item| item.position)
    }

    /// The fade opacity of one entity at the current simulation time; `1.0`
    /// when it has no `fade` component.
    fn frame_opacity(&self, handle: EntityHandle) -> f32 {
        if self
            .components
            .light_responses
            .get(handle)
            .is_some_and(components::LightResponse::hidden)
        {
            return 0.0;
        }
        self.components
            .fades
            .get(handle)
            .map_or(1.0, |fade| fade.opacity_at(self.sim_time))
    }

    /// The attached-light cue of one entity, when it carries a `glow`.
    fn frame_glow(&self, handle: EntityHandle) -> Option<GlowCue> {
        self.components
            .glows
            .get(handle)
            .filter(|glow| glow.enabled)
            .map(|glow| GlowCue {
                socket: glow.socket.clone(),
                offset: glow.offset,
                color: glow.color,
                intensity: glow.intensity,
                range: glow.range,
                fade_with_opacity: glow.fade_with_opacity,
            })
    }

    fn frame_shadow_only(&self, instance_id: &str) -> bool {
        self.handle_of(instance_id)
            .and_then(|handle| self.components.renderables.get(handle))
            .is_some_and(|renderable| renderable.shadow_only)
    }

    fn frame_balloon(&self, handle: EntityHandle) -> Option<balloon::BalloonPose> {
        self.components
            .balloons
            .get(handle)
            .map(|def| balloon::sample(def, self.sim_time))
    }

    /// Refreshes retained balloon cues without rebuilding frame ids or vectors.
    fn refresh_balloon_frames(&mut self) {
        for (handle, def) in self.components.balloons.iter() {
            let Some(id) = self.names.id_of(handle).map(EntityId::as_str) else {
                continue;
            };
            if let Some(frame) = self
                .entity_frames
                .iter_mut()
                .find(|frame| frame.instance_id == id)
            {
                frame.balloon = Some(balloon::sample(def, self.sim_time));
            }
        }
    }

    /// The fade opacity and attached-light cue of one placed instance, at the
    /// current simulation time.
    fn frame_visuals(&self, instance_id: &str) -> (f32, Option<GlowCue>) {
        self.handle_of(instance_id).map_or((1.0, None), |handle| {
            (self.frame_opacity(handle), self.frame_glow(handle))
        })
    }

    /// Whether fade control is active even when no authored route is running.
    fn any_enabled_fade(&self) -> bool {
        self.components.fades.iter().any(|(_, fade)| fade.enabled)
    }

    /// Compare the controller-owned frame in place before allocating a new
    /// articulated cue. Explicit lifecycle and action rebuilds remain eager.
    fn creature_frames_changed(&self) -> bool {
        let retained = |id: &str| {
            self.entity_frames
                .iter()
                .rev()
                .find(|frame| frame.instance_id == id)
        };
        self.guests.iter().any(|guest| {
            !self.physics_actors.contains_key(&guest.state.id)
                && retained(&guest.state.id).is_none_or(|frame| {
                    !guest.matches_frame_pose(frame)
                        || self.creature_visuals_changed(frame, guest.enabled(), true)
                })
        }) || self.feltlings.iter().any(|feltling| {
            !self.physics_actors.contains_key(&feltling.state.id)
                && retained(&feltling.state.id).is_none_or(|frame| {
                    !feltling.matches_frame_pose(frame)
                        || self.creature_visuals_changed(frame, feltling.enabled(), false)
                })
        })
    }

    fn creature_visuals_changed(&self, frame: &EntityFrame, enabled: bool, guest: bool) -> bool {
        let owner = self.handle_of(&frame.instance_id);
        let opacity = if enabled {
            owner.map_or(1.0, |handle| self.frame_opacity(handle))
        } else {
            0.0
        };
        let has_glow = enabled
            && owner
                .and_then(|handle| self.components.glows.get(handle))
                .is_some_and(|glow| glow.enabled);
        let shadow_only = enabled && guest && self.frame_shadow_only(&frame.instance_id);
        frame.opacity.to_bits() != opacity.to_bits()
            || frame.glow.is_some() != has_glow
            || frame.shadow_only != shadow_only
    }

    fn append_creature_frames(&mut self) {
        for guest in &self.guests {
            self.entity_frames
                .retain(|frame| frame.instance_id != guest.state.id);
            let (opacity, glow) = self.frame_visuals(&guest.state.id);
            let mut frame = if self.physics_actors.contains_key(&guest.state.id) {
                Self::ragdoll_visual_frame(&guest.state.id, guest.enabled())
            } else {
                guest.frame()
            };
            frame.opacity *= opacity;
            frame.glow = if guest.enabled() { glow } else { None };
            frame.shadow_only = guest.enabled() && self.frame_shadow_only(&guest.state.id);
            self.entity_frames.push(frame);
        }
        for feltling in &self.feltlings {
            self.entity_frames
                .retain(|frame| frame.instance_id != feltling.state.id);
            let (opacity, glow) = self.frame_visuals(&feltling.state.id);
            let mut frame = if self.physics_actors.contains_key(&feltling.state.id) {
                Self::ragdoll_visual_frame(&feltling.state.id, feltling.enabled())
            } else {
                feltling.frame()
            };
            frame.opacity *= opacity;
            frame.glow = if feltling.enabled() { glow } else { None };
            self.entity_frames.push(frame);
        }
        self.retired_feltling_frames
            .retain(|frame| self.names.get(&frame.instance_id).is_none());
        self.entity_frames
            .extend(self.retired_feltling_frames.iter().cloned());
        self.retired_guest_frames
            .retain(|frame| self.names.get(&frame.instance_id).is_none());
        self.entity_frames
            .extend(self.retired_guest_frames.iter().cloned());
    }

    /// Rebuilds the character handoff in playback order. Route and AI frames
    /// carry live transforms; a non-routed animation override is cue-only.
    /// Fade, glow and other visuals can also own a frame without locomotion.
    pub fn rebuild_entity_frames(&mut self) {
        self.entity_frame_time = Some(self.sim_time);
        self.entity_frames.clear();
        // AI agents own their locomotion: their frame carries the live
        // transform and the state-driven pose, and wins over a route with the
        // same id (validation rejects authoring both).
        for agent in self.ai.agents() {
            // A scripted performance (a sequence's `play_animation`) owns the
            // pose while the agent is frozen in a catch or scripted state;
            // once ordinary locomotion resumes, the state-driven gait wins so
            // a finished one-shot cannot pin the agent in a held pose.
            let carrying_cue = self.ai_frame_cue(agent);
            let head_target = self
                .ai
                .conversation_gaze(agent.handle)
                .filter(|_| agent.has_held_seat());
            let (opacity, glow) = self.frame_visuals(&agent.instance_id);
            self.entity_frames.push(EntityFrame {
                head_target,
                rigid_transform: None,
                instance_id: agent.instance_id.clone(),
                // The frame contract is radians with 0 facing world +Z, the
                // same unit as `RouteState::yaw` and `Character::set_pose`.
                // The AI stores degrees, so this handoff is the one place
                // that converts; nothing downstream may re-interpret the
                // value as degrees.
                transform: Some((
                    self.horde_render_position(agent.handle, agent.position),
                    agent.yaw_degrees.to_radians(),
                )),
                cue: Some(carrying_cue),
                opacity: opacity * agent.opacity(),
                glow,
                shadow_only: self.frame_shadow_only(&agent.instance_id),
                balloon: self
                    .handle_of(&agent.instance_id)
                    .and_then(|handle| self.frame_balloon(handle)),
            });
        }
        for (index, route) in self.routes.routes().iter().enumerate() {
            if self.ai.agent(&route.instance_id).is_some()
                || self.physics_actors.contains_key(&route.instance_id)
            {
                continue;
            }
            let Some(state) = self.route_states.get(index) else {
                continue;
            };
            let cue = self
                .animation_override(&route.instance_id)
                .cloned()
                .unwrap_or_else(|| {
                    if state.paused {
                        PoseCue::Idle
                    } else {
                        state.cue.clone()
                    }
                });
            let (opacity, glow) = self.frame_visuals(&route.instance_id);
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                instance_id: route.instance_id.clone(),
                transform: Some((state.position, state.yaw)),
                cue: Some(cue),
                opacity,
                glow,
                shadow_only: self.frame_shadow_only(&route.instance_id),
                balloon: None,
            });
        }
        for (instance_id, cue) in &self.animation_overrides {
            if self
                .routes
                .routes()
                .iter()
                .any(|route| route.instance_id == *instance_id)
                || self.ai.agent(instance_id).is_some()
            {
                continue;
            }
            let (opacity, glow) = self.frame_visuals(instance_id);
            // The renderer matches frames to the characters it claimed; a
            // frame for an instance it does not draw is ignored there.
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                instance_id: instance_id.clone(),
                transform: None,
                cue: Some(cue.clone()),
                opacity,
                glow,
                shadow_only: self.frame_shadow_only(instance_id),
                balloon: self
                    .handle_of(instance_id)
                    .and_then(|handle| self.frame_balloon(handle)),
            });
        }
        self.append_visual_frames();
        self.append_animated_door_frames();
        self.append_creature_frames();
        self.append_escalator_frames();
    }

    fn append_animated_door_frames(&mut self) {
        for door in &self.fixed_mechanisms.animated_doors {
            self.entity_frames
                .retain(|frame| frame.instance_id != door.id);
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                instance_id: door.id.clone(),
                transform: None,
                cue: Some(door.cue()),
                opacity: 1.0,
                shadow_only: false,
                glow: None,
                balloon: None,
            });
        }
    }

    fn append_visual_frames(&mut self) {
        // A placed entity that carries a fade or a glow but no route, AI or
        // animation override still needs a frame: its opacity and its attached
        // light change every tick even though nothing moves. Without this a
        // fade-only character would never fade.
        let mut visual_handles: Vec<EntityHandle> = self
            .components
            .fades
            .iter()
            .map(|(handle, _)| handle)
            .collect();
        for (handle, _) in self.components.glows.iter() {
            if !visual_handles.contains(&handle) {
                visual_handles.push(handle);
            }
        }
        for (handle, _) in self.components.balloons.iter() {
            if !visual_handles.contains(&handle) {
                visual_handles.push(handle);
            }
        }
        for (handle, renderable) in self.components.renderables.iter() {
            if renderable.shadow_only && !visual_handles.contains(&handle) {
                visual_handles.push(handle);
            }
        }
        for handle in visual_handles {
            let Some(instance_id) = self.id_of(handle).map(str::to_string) else {
                continue;
            };
            if self
                .entity_frames
                .iter()
                .any(|frame| frame.instance_id == instance_id)
            {
                continue;
            }
            let opacity = self.frame_opacity(handle);
            let glow = self.frame_glow(handle);
            self.entity_frames.push(EntityFrame {
                head_target: None,
                rigid_transform: None,
                shadow_only: self.frame_shadow_only(&instance_id),
                instance_id,
                transform: None,
                // Visibility alone must not seize animation ownership. Keep
                // the historical idle cue for existing visual components.
                cue: (self.components.fades.contains(handle)
                    || self.components.glows.contains(handle)
                    || self.components.balloons.contains(handle))
                .then_some(PoseCue::Idle),
                opacity,
                glow,
                balloon: self.frame_balloon(handle),
            });
        }
    }

    /// Republishes AI, spawned and sequence-controlled aim poses from transforms.
    fn sync_transformed_interactables(&mut self) {
        for index in 0..self.interactables.len() {
            let Some(item) = self.interactables.get(index) else {
                continue;
            };
            if item.door_index.is_some()
                || self.physics_actors.contains_key(&item.id)
                || self.fixed_mechanisms.escalator_slots.contains_key(&item.id)
                || self
                    .electrical_panels()
                    .iter()
                    .any(|panel| panel.id == item.id)
            {
                continue;
            }
            let Some(transform) = self
                .handle_of(&item.id)
                .and_then(|handle| self.components.transforms.get(handle))
                .copied()
            else {
                continue;
            };
            let _live_pose_changed =
                self.interactables
                    .set_live_pose(index, transform.position, transform.yaw_degrees);
        }
    }

    /// Republishes every routed interactable's live pose.
    pub fn sync_routed_interactables(&mut self) {
        for (route_index, route) in self.routes.routes().iter().enumerate() {
            if self.physics_actors.contains_key(&route.instance_id) {
                continue;
            }
            let Some(state) = self.route_states.get(route_index) else {
                continue;
            };
            if let Some(handle) = self.names.get(&route.instance_id)
                && let Some(transform) = self.components.transforms.get_mut(handle)
            {
                transform.position = state.position;
                transform.yaw_degrees = state.yaw.to_degrees();
                if let Some(entity) = self.dynamic_key(handle) {
                    self.commands.push(WorldCommand::SetDynamicTransform {
                        entity,
                        position: state.position,
                        yaw_degrees: state.yaw.to_degrees(),
                    });
                }
            }
            let Some(item_index) = self.interactables.index_of(&route.instance_id) else {
                continue;
            };
            let _live_pose_changed = self.interactables.set_live_pose(
                item_index,
                state.position,
                state.yaw.to_degrees(),
            );
        }
    }

    /// Every navigation agent, for the navigation bake.
    #[must_use]
    pub fn nav_agents(&self) -> Vec<(EntityHandle, NavAgent)> {
        self.components
            .nav_agents
            .iter()
            .map(|(handle, agent)| (handle, *agent))
            .collect()
    }

    /// Every navigation obstacle, for the navigation bake.
    #[must_use]
    pub fn nav_obstacles(&self) -> Vec<(EntityHandle, NavObstacle)> {
        self.components
            .nav_obstacles
            .iter()
            .map(|(handle, obstacle)| (handle, *obstacle))
            .collect()
    }

    /// The navigation shape of every door leaf, for the navigation bake.
    #[must_use]
    pub fn door_blockers(&self) -> Vec<(String, bool, DoorCollider)> {
        self.doors
            .live_leaves()
            .enumerate()
            .map(|(index, door)| {
                let collider = self
                    .door_colliders
                    .get(index)
                    .copied()
                    .unwrap_or_else(|| door.collider());
                let passable = door.phase() == DoorPhase::Open && !door.is_locked();
                (door.def.id.clone(), !passable, collider)
            })
            .collect()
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
enum SpawnError {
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

/// Logs once per process, keyed like the engine's other diagnostics.
fn warn_once(key: &str, message: String) {
    logging::warn_once(format!("entities:{key}"), message);
}

/// True when a candidate door pose would overlap the player's body.
fn door_pose_hits_player(
    candidate: &DoorCollider,
    player_feet: Vec3,
    body_height: f32,
    half: f32,
) -> bool {
    candidate.overlaps_body_y(player_feet.y, body_height)
        && crate::engine::collision::square_overlaps_door(
            glam::Vec2::new(player_feet.x, player_feet.z),
            half,
            candidate,
        )
}

/// Separating-axis overlap of a live rectangular leaf and a physics item bound.
/// The four footprint axes retain leaf thickness, including small item contacts.
pub(crate) fn door_pose_hits_box(leaf: &DoorCollider, solid: &WallAabb) -> bool {
    solid.overlaps_leaf(leaf)
}

/// True when a candidate door pose enters static collision.
///
/// The leaf is sampled on its **centre plane** along the run (five points at
/// three heights). The leaf's two faces are deliberately not sampled: the
/// documented authoring fixes the hinge on the opening's edge, so as the leaf
/// turns, its own thickness near the hinge sweeps through the frame's rebate
/// and, at the end of the swing, lies against the jamb wall the hinge is
/// fixed to. Face samples report that as a collision at every real swing
/// angle, which froze the shipped demo doors; a blocker thick enough to stop
/// a leaf (walls, props and jambs here are all several centimetres thick)
/// still crosses the centre plane, and the worst case is a leaf whose face
/// grazes a parallel wall by half its own thickness â€” the same place a real
/// door comes to rest.
fn door_pose_hits_static(
    index: &CollisionIndex,
    walls: &[WallAabb],
    candidate: &DoorCollider,
) -> bool {
    // Directed walls cannot host a hinge. Use the full leaf against them
    // so that a diagonal crossing between centre-plane samples still blocks.
    let (tip_x, tip_z) = candidate.point_at(1.0, 0.0);
    let mut hits_segment = false;
    index.for_each_swept_disc(
        glam::Vec2::new(candidate.hinge_x, candidate.hinge_z),
        glam::Vec2::new(tip_x, tip_z),
        candidate.thickness * 0.5,
        walls,
        |wall| {
            hits_segment |= wall.oriented.is_some() && wall.overlaps_leaf(candidate);
        },
    );
    if hits_segment {
        return true;
    }
    let low = 0.05_f32
        .min(candidate.height * 0.25)
        .mul_add(1.0, candidate.hinge_y);
    let high = (candidate.height - 0.05)
        .max(0.0)
        .mul_add(1.0, candidate.hinge_y);
    let middle = candidate.height.mul_add(0.5, candidate.hinge_y);
    for t in [0.125_f32, 0.25, 0.5, 0.75, 1.0] {
        let (px, pz) = candidate.point_at(t, 0.0);
        for y in [low, middle, high] {
            let mut blocked = false;
            index.for_each_point(px, pz, walls, |wall| {
                if blocked || wall.oriented.is_some() {
                    return;
                }
                if y > wall.min_y + crate::engine::collision::STEP_EPS
                    && y < wall.max_y - crate::engine::collision::STEP_EPS
                    && wall.contains_strict(px, pz, crate::engine::collision::STEP_EPS)
                {
                    blocked = true;
                }
            });
            if blocked {
                return true;
            }
        }
    }
    false
}
