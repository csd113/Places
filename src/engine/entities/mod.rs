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

mod actions;
mod ai_runtime;
mod audio;
pub mod balloon;
pub mod carry;
pub mod checkpoint;
pub mod cinematics;
mod commands;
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
mod frames;
mod guest_acoustics;
mod guest_lifecycle;
mod guest_sensing;
mod health;
pub(crate) mod horde;
pub mod id;
mod install;
mod interaction;
mod lifecycle;
mod light_power;
pub mod logic;
pub mod npc_pistol;
pub mod passengers;
mod posed_actor_reset;
mod ragdoll;
pub(super) mod routes;
mod sequence_runtime;
pub mod sequences;
mod shared_lights;
mod simulation;
pub mod spawn;
pub mod tall_guest;
pub mod timers;
pub mod volumes;

pub use commands::{DispatchReport, LevelTransition, WorldCommand, WorldTick};
pub(crate) use install::PosedActors;
pub(crate) use simulation::door_pose_hits_box;
use simulation::{ai_player_target, door_pose_hits_player};

pub(crate) use shared_lights::{SharedLight, SharedLighting};

pub(crate) use volumes::ResolvedTriggerBody;
pub use volumes::TriggerItem;

use glam::Vec3;

use crate::engine::ai::{AiStimulus, AiTarget, AiWorld};
use crate::engine::audio::AudioBus;
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::door::{DoorPhase, Doors};
use crate::engine::interact::{Interactable, Interactables};
use crate::engine::level::{
    ActionDef, AnimatedEmissionDef, ComponentDef, ConditionDef, Ladders, LevelDef,
    PROP_FALLBACK_SIZE, WalkableCeiling, WalkableFloor, WaterVolumes,
};
use crate::engine::logging;
use crate::engine::nav::NavMesh;
use crate::engine::scene::{EntityFrame, PoseCue};
use crate::engine::spatial::rotated_half_extents;
use routes::{ENTITY_MIN_RADIUS_M, EntityRoutes, RouteState, RouteWorld};

use components::{
    AudioEmitter, ComponentTables, Interactable as InteractableComponent, NavAgent, NavObstacle,
    ObjectState, Renderable, StateValue, Transform,
};
use events::{EventKind, EventQueue, EventRecord};
use id::{EntityHandle, EntityId, EntityNames, EntityStore};
use sequences::{SequenceRuntime, Sequences};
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

    /// The label visibility of one aiming-table entry.
    #[must_use]
    pub fn is_label_visible(&self, index: usize) -> bool {
        self.interactables
            .get(index)
            .and_then(|item| self.handle_of(&item.id))
            .and_then(|handle| self.components.interactables.get(handle))
            .is_some_and(|component| component.label_visible)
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

/// Logs once per process, keyed like the engine's other diagnostics.
fn warn_once(key: &str, message: String) {
    logging::warn_once(format!("entities:{key}"), message);
}
