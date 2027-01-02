//! Places gameplay, player controls, menus and native application.

pub(crate) mod app;
pub(crate) mod audio;
pub mod bench;
mod campaign;
mod checkpoint;
pub mod companion_tool;
pub mod console;
pub mod display;
mod elevator_transport;
pub mod gameplay_actions;
pub mod gameplay_runtime;
mod health;
pub mod input;
mod menu_background;
mod multiplayer;
pub mod perf_overlay;
pub use crate::engine::pickup_catalog;
pub(crate) mod pistol;
pub mod player_colour;
pub mod player_model;
pub mod player_shape;
pub mod presentation;
mod prop_hunt;
pub mod representation;
mod representation_camera;
mod save;
pub mod settings;
pub mod tools;
pub mod ui;
pub mod world_labels;
pub mod zombie_horde;

pub(crate) use app::flashlight::update as update_flashlight;
pub use app::run;

use std::time::Instant;

use glam::{Vec2, Vec3};

use crate::engine::collision::{
    CONTACT_EPS, CROUCH_HEIGHT, DoorCollider, PLAYER_HEIGHT, PLAYER_RADIUS, PLAYER_STEP_HEIGHT,
    STEP_EPS, WallAabb,
};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::entities::{EntityWorld, WorldContext, WorldTick};
use crate::engine::entity::{EntityFrame, EntityRoutes, PoseCue, RouteState, RouteWorld};
use crate::engine::interact::{Interactables, nearest_target_hit_indexed};
use crate::engine::level::GroundSurfaces;
use crate::engine::level::{
    ActionDef, Ladder, Ladders, LevelDef, LevelSurfaces, WalkableCeiling, WalkableFloor,
    WaterSample, WaterVolumes,
};
use crate::engine::materials::GroundSurface;
use crate::engine::physics::ItemWorld;
use crate::engine::scene::{LocomotionSnapshot, LocomotionState};
use crate::game::input::{Control, InputState};
use crate::game::settings::Settings;

mod developer;
pub mod movement_probe;
pub(crate) mod play_spawn;
mod player_items;
mod portal_movement;
mod recovery;
mod trigger_trace;
mod water;
pub(crate) use player_items::CarriedItemTarget;
use player_items::PlayerContacts;
use recovery::{PlayableSpace, RecoveryDestination};

pub const TWO_PI: f32 = std::f32::consts::TAU;
pub use crate::engine::collision::{MAX_PITCH, PLAYER_EYE_HEIGHT as EYE_HEIGHT};

/// Portal proportions at 0.025 metres per Source unit.
pub const CROUCH_EYE_HEIGHT: f32 = 28.0 * portal_movement::UNIT;
pub const CROUCH_TRANSITION_SECONDS: f32 = portal_movement::DUCK_SECONDS;
/// Player gravity is independent of ordinary rigid-body and water physics.
pub const GRAVITY: f32 = portal_movement::GRAVITY;
pub const JUMP_VELOCITY: f32 = portal_movement::JUMP_SPEED;
pub const JUMP_APEX_M: f32 = JUMP_VELOCITY * JUMP_VELOCITY / (2.0 * GRAVITY);
/// Air duck lifts the feet by the hull-height difference while retaining the top.
pub const CROUCH_JUMP_APEX_M: f32 = JUMP_APEX_M + PLAYER_HEIGHT - CROUCH_HEIGHT;
/// Every movement command advances one fixed 15 ms interval.
pub const VERTICAL_SUBSTEP: f32 = portal_movement::TICK;

/// Water depth at the player's feet at or below which the player wades: the
/// historical walking controller, including jumping, applies unchanged.
pub const WADE_DEPTH: f32 = 0.55;

/// Eye-height band used only for the surface swimming animation.
const SURFACE_SWIM_EYE_MARGIN: f32 = 0.25;

/// How far below the water surface the eye may be and still stand up, in
/// metres.
const EXIT_EYE_MARGIN: f32 = 0.6;

/// How far above the water surface a floor may be and still be a bounded
/// water exit, in metres.
///
/// The swimming horizontal step may cross onto a real walkable floor whose
/// top is at most this far above the free surface, and the stand-up path
/// accepts it, so a pool deck slightly above the waterline is climbable.
/// Anything higher is a wall: this is not general climbing. Real walls and
/// solid props never carry this allowance (only floor rims do), so a solid
/// barrier at the water's edge still blocks.
pub const WATER_EXIT_STEP_M: f32 = 0.5;

/// Vertical climbing speed on a ladder, in m/s.
pub const LADDER_CLIMB_SPEED: f32 = 2.2;

/// How far past the player radius the pressed-exit probe reaches, in metres.
///
/// The body must actually touch a raised rim before the pull-up can begin;
/// the small overshoot makes the probe robust exactly at the boundary where
/// the disc grazes the rim face.
const EXIT_PRESS_PROBE_M: f32 = PLAYER_RADIUS + 0.05;

/// How far above a raised water-exit rim the rendered eye must clear before
/// the swim step may carry the body across it, in metres.
///
/// The projection's near plane is `SCENE_NEAR_M` (0.1 m, in
/// `src/engine/render/cpu/mod.rs`): with the eye any closer to the rim top, the
/// camera clips into the deck surface the player is climbing onto. The
/// upright pull-up clears the feet over the rim. The swimming disc also
/// keeps its distance from any box whose vertical span is within this
/// clearance of the animated eye.
pub const WATER_EXIT_EYE_CLEARANCE_M: f32 = 0.1;

/// Margin around the physical body in which the pressed-exit probe keeps
/// recognising a rim, in metres. The rim remains pressed until the full disc
/// crosses the support, including diagonal contacts after the eye clears it.
const EXIT_PRESS_MARGIN_M: f32 = PLAYER_RADIUS;

/// How much of the movement direction must point along a ladder's facing
/// before the input counts as climbing up (and, negated, as climbing down).
pub const LADDER_INTENT_THRESHOLD: f32 = 0.3;

/// Fraction of the walking speed available for sideways movement while
/// attached to a ladder.
pub const LADDER_SIDE_SPEED_FACTOR: f32 = 0.5;

/// Horizontal speed above which a grounded player counts as walking rather
/// than idle, in m/s.
///
/// A speed threshold (not a per-frame displacement) keeps the classification
/// frame-rate independent: a player walking the default 3 m/s must read as
/// walking at 30, 60 or 144 fps alike, while collision jitter around zero —
/// pressed into a wall, sliding to a stop — stays idle.
const WALKING_SPEED_EPSILON_M_PER_S: f32 = 0.05;

/// Upper bound applied to the delta time used for gameplay simulation.
///
/// Protects movement and collision from exploding into excessive subdivision
/// after a temporary stall (level load, pack import, OS hiccup). Real elapsed
/// time is still tracked separately for the FPS/performance overlay.
pub const MAX_SIM_DELTA: f32 = 0.1;

/// Clamps a frame delta for simulation use, tolerating non-finite input.
const fn clamp_sim_delta(delta: f32) -> f32 {
    if delta.is_nan() {
        0.0
    } else {
        delta.clamp(0.0, MAX_SIM_DELTA)
    }
}

fn player_support_top(
    index: &CollisionIndex,
    point: Vec2,
    half: f32,
    max_top: f32,
    rim_max: f32,
    walls: &[WallAabb],
) -> Option<f32> {
    let mut highest: Option<f32> = None;
    index.for_each_disc(
        point.x,
        point.y,
        half * std::f32::consts::SQRT_2,
        walls,
        |wall| {
            if wall.max_y <= max_top
                && (wall.step_up <= 0.0 || wall.max_y <= rim_max)
                && crate::engine::collision::square_overlaps_wall(point, half, wall)
            {
                highest = Some(highest.map_or(wall.max_y, |height| height.max(wall.max_y)));
            }
        },
    );
    highest
}

/// High-level application/menu lifecycle states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppState {
    MainMenu,
    LevelSelect,
    LocalGames,
    Settings,
    Playing,
    Paused,
    PauseSettings,
}

/// The player stance; hull and eye transitions have separate anchors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stance {
    #[default]
    Standing,
    Crouched,
}

impl Stance {
    /// Square hull height for this stance, in metres.
    #[must_use]
    pub const fn height(self) -> f32 {
        match self {
            Self::Standing => PLAYER_HEIGHT,
            Self::Crouched => CROUCH_HEIGHT,
        }
    }

    /// Eye offset above the feet for this stance, in metres.
    #[must_use]
    pub const fn eye_offset(self) -> f32 {
        match self {
            Self::Standing => EYE_HEIGHT,
            Self::Crouched => CROUCH_EYE_HEIGHT,
        }
    }

    /// The other stance.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Standing => Self::Crouched,
            Self::Crouched => Self::Standing,
        }
    }
}

/// The static, level-derived collision world the controller queries, plus the
/// level's whole entity runtime.
///
/// This is the reusable bundle [`Game::new`] and [`Game::reset_level`] take:
/// walls and solid props as axis-aligned boxes, the walkable floor and ceiling
/// samplers, the water volumes, the ladder volumes, and the [`EntityWorld`]
/// that owns every authored object, its components, events, timers, sequences
/// and spawn groups. Building it once per level load is what keeps the
/// per-frame query surface a fixed set of samplers rather than a mesh walk.
#[derive(Debug, Default)]
pub struct CollisionWorld {
    /// Physical material properties installed alongside collision geometry.
    pub ground_surfaces: GroundSurfaces,
    pub walls: Vec<WallAabb>,
    pub floor: WalkableFloor,
    pub water: WaterVolumes,
    pub ceiling: WalkableCeiling,
    pub ladders: Ladders,
    ladder_grips: Vec<crate::engine::scene::LadderGrip>,
    /// Every authored entity and the runtime that drives it.
    pub world: EntityWorld,
    /// The baked navigation mesh, when the source package carries one.
    ///
    /// `from_level` leaves this `None`: the player never derives navigation
    /// from geometry; the offline compiler bakes it and the loader installs
    /// the decoded record.
    pub navigation: Option<crate::engine::nav::NavMesh>,
    /// Local authored volumes used to recognise a genuine escape from a map.
    playable_space: PlayableSpace,
}

/// Move the exact wall vector and its private query stamps together.
/// No mutable view of the source walls exists between indexing and install.
pub(crate) struct PreparedCollision {
    source: CollisionWorld,
    index: CollisionIndex,
}

impl PreparedCollision {
    pub(crate) fn new(source: CollisionWorld) -> Self {
        let _work = crate::engine::perf::workload::span("game_walls", source.walls.len());
        let index = CollisionIndex::build(&source.walls);
        Self { source, index }
    }

    pub(crate) const fn floor(&self) -> &WalkableFloor {
        &self.source.floor
    }
}

impl Default for PreparedCollision {
    fn default() -> Self {
        Self {
            source: CollisionWorld::default(),
            index: CollisionIndex::empty(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MovementPolicy {
    Normal,
    Round,
}

impl CollisionWorld {
    /// Installs material traction without changing the compiled geometry.
    #[must_use]
    pub fn with_ground_materials(
        mut self,
        level: &LevelDef,
        materials: &crate::engine::materials::MaterialTable,
    ) -> Self {
        self.ground_surfaces = GroundSurfaces::from_level(level, materials);
        self
    }

    /// Resolves every collision sampler and the entity runtime against a level.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let ladders = Ladders::from_level(level);
        Self {
            ground_surfaces: GroundSurfaces::default(),
            walls: level.collision_aabbs(),
            floor: WalkableFloor::from_level(level),
            water: WaterVolumes::from_level(level),
            ceiling: WalkableCeiling::from_level(level),
            ladder_grips: player_model::ladder::grips(level, &ladders),
            ladders,
            world: EntityWorld::from_level(level),
            navigation: None,
            playable_space: PlayableSpace::from_level(level),
        }
    }

    /// [`Self::from_level`] plus a navigation mesh, for tools that
    /// bake directly from a level source.
    #[must_use]
    pub fn from_level_with_navigation(
        level: &LevelDef,
        navigation: crate::engine::nav::NavMesh,
    ) -> Self {
        let mut world = Self::from_level(level);
        world.navigation = Some(navigation);
        world
    }

    /// Builds the collision world from a compiled static record plus the
    /// level's entity runtime.
    #[must_use]
    pub fn from_compiled(
        level: &LevelDef,
        statics: crate::engine::package::collision::CompiledCollision,
        navigation: Option<crate::engine::nav::NavMesh>,
    ) -> Self {
        Self::install_compiled(level, statics, navigation, None)
    }

    fn install_compiled(
        level: &LevelDef,
        mut statics: crate::engine::package::collision::CompiledCollision,
        navigation: Option<crate::engine::nav::NavMesh>,
        actors: Option<crate::engine::entities::PosedActors>,
    ) -> Self {
        statics.floor.bind_supports(level);
        statics.water = statics.water.with_source_controls(level);
        let world = EntityWorld::from_compiled(level, &statics, actors);
        Self {
            ground_surfaces: GroundSurfaces::default(),
            walls: statics.walls,
            floor: statics.floor,
            water: statics.water,
            ceiling: statics.ceiling,
            ladder_grips: player_model::ladder::grips(level, &statics.ladders),
            ladders: statics.ladders,
            world,
            navigation,
            playable_space: PlayableSpace::from_level(level),
        }
    }

    pub(crate) fn from_compiled_playable(
        loaded: &crate::engine::loader::LoadedLevel,
        statics: crate::engine::package::collision::CompiledCollision,
        navigation: crate::engine::nav::NavMesh,
        actors: crate::engine::entities::PosedActors,
    ) -> Result<Self, String> {
        let level = &loaded.level;
        let approved =
            crate::engine::level::zombie_horde::resolve_routes(level, &statics, &navigation)?;
        let mut world = Self::install_compiled(level, statics, Some(navigation), Some(actors));
        world.world.configure_horde(level, approved)?;
        Ok(world)
    }
}

/// Eye position for a level's authored spawn.
///
/// The spawn is resolved against the *actual* walkable floor under it — a room
/// base elevation plus any floor region — so a player is never left beneath an
/// elevated floor, embedded in one, or floating above a recessed region. A
/// spawn outside every room falls back to the global ground plane at `0.0`.
#[must_use]
pub fn spawn_position(level: &LevelDef) -> Vec3 {
    spawn_above(
        level,
        LevelSurfaces::new(level).floor_y_at(level.spawn.x, level.spawn.z),
    )
}

pub(crate) fn installed_spawn(level: &LevelDef, floor: &WalkableFloor) -> Vec3 {
    spawn_above(
        level,
        floor.placement_height_at(level.spawn.x, level.spawn.z),
    )
}

fn spawn_above(level: &LevelDef, support: Option<f32>) -> Vec3 {
    let floor_y = support
        .or_else(|| {
            level.elevators.iter().find_map(|def| {
                let lift = crate::engine::elevator::Elevator::new(def);
                lift.contains(Vec3::new(level.spawn.x, lift.y, level.spawn.z), 0.0)
                    .then_some(lift.y)
            })
        })
        .unwrap_or(0.0);
    Vec3::new(level.spawn.x, floor_y + EYE_HEIGHT, level.spawn.z)
}

/// Eye Y for a world position: the walkable floor under it plus the standard
/// eye height, falling back to the global ground plane at `0.0` outside
/// every room.
#[must_use]
pub fn spawn_eye_y(floor: &WalkableFloor, x: f32, z: f32) -> f32 {
    floor.height_at(x, z).unwrap_or(0.0) + EYE_HEIGHT
}

/// What one dispatched action batch did.
///
/// The report is produced by the entity runtime ([`crate::engine::entities`]) and
/// re-exported here for the frame loop.
pub use crate::engine::entities::DispatchReport;

/// Manages game loop timing, player state, and menu lifecycle.
// The flags are independent, documented state machines (Rust's enum-per-flag
// would obscure the existing public fields), not interchangeable booleans.
#[expect(
    clippy::struct_excessive_bools,
    reason = "The flags are independent, documented state machines (Rust's enum-per-flag would obscure the existing public fields), not interchangeable booleans."
)]
pub struct Game {
    tools: tools::PlayerTools,
    gesture: Option<player_model::gesture::Playback>,
    player_health: crate::engine::health::HealthState,
    playable_space: PlayableSpace,
    /// Time continuously outside every authored movement volume.
    outside_map_seconds: f32,
    /// A validated spawn pose, kept separately from an invalid authored spawn.
    recovery_spawn: Option<RecoveryDestination>,
    noclip: Option<developer::ReturnPose>,
    ground_surfaces: GroundSurfaces,
    /// Momentum retained between fixed movement commands and clipped on collision.
    horizontal_velocity: Vec2,
    /// Feet velocity of the latest accepted fixed command, used for release.
    last_command_velocity: Vec3,
    movement_accumulator: f64,
    movement_input: InputState,
    duck_fraction: f32,
    surface_friction: f32,
    ice_airborne: bool,
    running: bool,
    app_state: AppState,
    last_frame_time: Instant,
    /// Real elapsed time since the previous frame (used for FPS measurement).
    delta_seconds: f32,
    /// Clamped delta used for gameplay simulation (see [`MAX_SIM_DELTA`]).
    sim_delta_seconds: f32,
    world_time_scale: f32,
    frame_count: u64,
    /// World Y of the physical eye: exactly `feet_y + eye_offset_current`.
    /// First-person rendering uses the clearance-constrained `view_position`.
    ///
    /// Kept as a public field for the camera. Every mutator in the
    /// controller preserves the invariant; the buoyant swim pose moves the eye
    /// and derives the feet, every other state moves the feet and derives the
    /// eye.
    pub player_position: Vec3,
    /// Authoritative world Y of the player's physical feet.
    ///
    /// The vertical simulation advances this value: falling, landing, walking
    /// and climbing all reason about the feet, and the rendered eye follows
    /// through [`Self::eye_offset_current`]. It is the single source of truth
    /// the old `player_position.y - eye_offset()` derivations read.
    feet_y: f32,
    /// The animated eye offset above the feet, in metres.
    ///
    /// Starts at [`EYE_HEIGHT`] and eases toward the current stance's offset at
    /// the fixed [`CROUCH_TRANSITION_SECONDS`] rate; the collision body uses
    /// the target stance immediately (`Game::body_height`).
    eye_offset_current: f32,
    /// Bounded presentation offset for grounded step transitions.
    step_eye_lag: f32,
    /// World Y of the walkable floor the player is standing on: the pitch line
    /// across a staircase, the exact rendered surface everywhere else (see
    /// [`crate::engine::level::WalkableFloor::walk_height_at`]). This is the value
    /// collision filters against, so the camera and the collision band always
    /// agree about the local floor.
    pub player_floor_y: f32,
    pub player_yaw: f32,
    configured_walk_speed: f32,
    pub player_pitch: f32,
    walls: std::sync::Arc<Vec<WallAabb>>,
    /// The spatial index over [`Game::walls`], rebuilt whenever the wall list
    /// is replaced. It only narrows the candidate set for movement, support,
    /// headroom, routes and aiming; the exact predicates still decide the
    /// answer, so its contents can never change gameplay.
    collision_index: CollisionIndex,
    /// The level's walkable floor surfaces (rooms + local floor regions).
    pub floor: WalkableFloor,
    /// The level's walkable ceilings, sampled to clamp a jumping head.
    pub ceiling: WalkableCeiling,
    /// The level's water volumes, sampled every Playing update.
    pub water: WaterVolumes,
    /// The level's climbable ladder volumes.
    pub ladders: Ladders,
    ladder_grips: Vec<crate::engine::scene::LadderGrip>,
    /// The level's whole entity runtime: authored ids, typed components,
    /// doors, routes, volumes, lights, events, timers, sequences and spawns.
    /// Private with [`Game::world`] so no caller can replace it without the
    /// player-side state being re-seeded.
    world: EntityWorld,
    pub(crate) barricades: zombie_horde::Barricades,
    local_horde_role: Option<multiplayer::Role>,
    replica_mechanisms: bool,
    guest_travel_lift: Option<String>,
    local_elevator_trip: Option<elevator_transport::LocalTrip>,
    /// The installed baked navigation mesh, queried by the AI runtime. This
    /// is uploaded from the package; the player never builds or repairs it.
    navigation: Option<crate::engine::nav::NavMesh>,
    /// Vertical speed in m/s, positive upward. Zero while grounded.
    pub vertical_velocity: f32,
    /// True while the player stands on the walkable floor or a solid prop top.
    pub grounded: bool,
    /// The locomotion pose and speed reported to animation, refreshed by every
    /// Playing update.
    locomotion: LocomotionSnapshot,
    /// True while the water under the player is deep enough to swim.
    swimming: bool,
    /// A checked, timed ledge jump in progress.
    water_exit: Option<WaterExit>,
    /// Walkable rim touched by the current horizontal sweep.
    pressed_exit_support: Option<f32>,
    /// Reused contact probes; ordinary swimming performs no per-step allocation.
    water_exit_probes: Vec<Vec2>,
    /// The current stance (standing or crouched).
    stance: Stance,
    player_shape: Option<player_shape::PlayerShape>,
    prop_hunt_disguised: bool,
    form_model: Option<String>,
    /// Index into [`Game::ladders`] while attached to a ladder.
    climbing: Option<usize>,
    /// Set on the first frame Jump is held and cleared on release: one press is
    /// one jump, and landing (or standing up in water) while holding the key
    /// never bounces.
    jump_latched: bool,
    /// Set on the first frame Crouch is held and cleared on release: one press
    /// is one stance toggle.
    /// Set on the first frame Interact is held and cleared on release: one
    /// press is one interaction, never a held-key repeat.
    interact_latched: bool,
    /// Set for the frame Interact was first pressed; consumed by
    /// [`Game::take_interact_press`] so dispatch happens exactly once.
    interact_pressed: bool,
    /// The authored spawn this run resets to: `reset_to_start`, and the point
    /// the trigger sweep is re-seeded from after a teleport.
    spawn_position: Vec3,
    /// The authored spawn yaw, in radians.
    spawn_yaw: f32,
    /// How many times this run has returned the player to the spawn.
    reset_count: u64,
    world_reset_count: u64,
    /// Player sweep awaiting the once-per-frame combined physical trigger update.
    trigger_sweep_ready: bool,
    trigger_trace: trigger_trace::TriggerTrace,
    /// Vertical simulation time not yet consumed by a fixed
    /// [`VERTICAL_SUBSTEP`].
    vertical_accumulator: f32,
    /// A real upward impact during the latest rendered movement frame.
    /// Falling may already have resumed by the frame's final substep.
    ceiling_contact_this_frame: bool,
    /// Explicit opt-in frame/contact diagnostics, silent during normal play.
    movement_debug: bool,
    /// Counters of the most recent entity-world tick.
    last_tick: WorldTick,
    /// Only input/movement accumulators are restored at camera ownership edges.
    cinematic_control: Option<crate::engine::entities::cinematics::CinematicToken>,
}

/// What one fixed vertical substep resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerticalStep {
    /// Still in the air; keep integrating.
    Airborne,
    /// Landed on the support; the rest of the frame's time is on the floor.
    Landed,
    /// The head hit the ceiling and the upward velocity is spent: surface the
    /// zeroed velocity to the frame boundary and let the fall resume next
    /// frame.
    Bumped,
}

/// How one frame's horizontal move treats floors and the collision band.
#[derive(Debug, Clone, Copy, PartialEq)]
enum HorizontalMode {
    /// Feet on the walkable floor: rises stay bounded by the step rule, drops
    /// of any size are walked off and become a fall.
    Walk,
    /// Off the floor: a floor above the live feet refuses the step, while the
    /// void and any lower floor are crossed (so a jump can leave a ledge).
    Airborne,
    /// Floating: wall collision uses the band one step below the surface and
    /// any floor at or below the surface is reachable.
    Swim { surface_y: f32 },
}

/// What one horizontal sub-step resolved to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum StepOutcome {
    /// The step is accepted onto `floor`; `dropped` marks a fall larger than a
    /// walkable step, which loses support at the end of the sweep.
    Accepted { floor: f32, dropped: bool },
    /// The step is refused.
    Refused,
    /// The step is accepted with no floor under it; walking loses support.
    Void,
}

/// A checked ballistic ledge exit, limited to a short forward arc.
/// Physical sweeps and the shared vertical solver own all motion and landing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WaterExit {
    /// World Y of the validated destination floor.
    support_y: f32,
    /// World Y of the water surface the exit is measured against.
    surface_y: f32,
    direction: Vec2,
    remaining: f32,
}

/// The walking support under one candidate position, relative to the surface
/// currently underfoot.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WalkSupport {
    /// World Y of the surface the foot lands on: the walking floor or a solid
    /// top, whichever is higher.
    surface_y: f32,
    escalator: Option<usize>,
    /// True when the surface is more than a walkable step below
    /// `current_surface`: the step is accepted and loses support at the end of
    /// the sweep (the existing ledge fall).
    dropped: bool,
}

impl Game {
    #[must_use]
    pub fn new(spawn_pos: Vec3, spawn_yaw: f32, world: CollisionWorld) -> Self {
        Self::from_prepared(spawn_pos, spawn_yaw, PreparedCollision::new(world))
    }

    pub(crate) fn from_prepared(
        spawn_pos: Vec3,
        spawn_yaw: f32,
        prepared: PreparedCollision,
    ) -> Self {
        let PreparedCollision {
            source: world,
            index,
        } = prepared;
        let grounded = false;
        let mut game = Self {
            player_health: health::initial_player_health(world.world.health_settings()),
            tools: tools::PlayerTools::default(),
            gesture: None,
            playable_space: world.playable_space,
            outside_map_seconds: 0.0,
            recovery_spawn: None,
            noclip: None,
            running: true,
            app_state: AppState::MainMenu,
            last_frame_time: Instant::now(),
            delta_seconds: 0.0,
            sim_delta_seconds: 0.0,
            world_time_scale: 1.0,
            frame_count: 0,
            configured_walk_speed: world
                .world
                .mode_walk_speed()
                .unwrap_or(portal_movement::WALK_SPEED),
            player_floor_y: spawn_pos.y - EYE_HEIGHT,
            player_position: spawn_pos,
            feet_y: spawn_pos.y - EYE_HEIGHT,
            eye_offset_current: EYE_HEIGHT,
            step_eye_lag: 0.0,
            player_yaw: spawn_yaw.rem_euclid(TWO_PI),
            player_pitch: 0.0,
            collision_index: index,
            walls: std::sync::Arc::new(world.walls),
            floor: world.floor,
            ceiling: world.ceiling,
            water: world.water,
            ladders: world.ladders,
            ladder_grips: world.ladder_grips,
            world: world.world,
            barricades: zombie_horde::Barricades::default(),
            local_horde_role: None,
            replica_mechanisms: false,
            guest_travel_lift: None,
            navigation: world.navigation,
            ground_surfaces: world.ground_surfaces,
            horizontal_velocity: Vec2::ZERO,
            last_command_velocity: Vec3::ZERO,
            movement_accumulator: 0.0,
            movement_input: InputState::default(),
            duck_fraction: 0.0,
            surface_friction: 1.0,
            ice_airborne: false,
            vertical_velocity: 0.0,
            grounded,
            local_elevator_trip: None,
            locomotion: LocomotionSnapshot::default(),
            swimming: false,
            water_exit: None,
            pressed_exit_support: None,
            water_exit_probes: Vec::with_capacity(8),
            stance: Stance::Standing,
            player_shape: None,
            prop_hunt_disguised: false,
            form_model: None,
            climbing: None,
            jump_latched: false,
            interact_latched: false,
            interact_pressed: false,
            spawn_position: spawn_pos,
            spawn_yaw: spawn_yaw.rem_euclid(TWO_PI),
            reset_count: 0,
            world_reset_count: 0,
            trigger_sweep_ready: false,
            trigger_trace: trigger_trace::TriggerTrace::default(),
            vertical_accumulator: 0.0,
            ceiling_contact_this_frame: false,
            movement_debug: std::env::var("PLACES_MOVEMENT_DEBUG").is_ok_and(|value| value == "1"),
            last_tick: WorldTick::default(),
            cinematic_control: None,
        };
        game.recover_spawn_overlap();
        game.refresh_ground_support();
        game.remember_recovery_spawn();
        game.world.seed_volumes(Vec3::new(
            game.player_position.x,
            game.feet_y(),
            game.player_position.z,
        ));
        let routes = RouteWorld {
            walls: &game.walls,
            floor: &game.floor,
            index: &game.collision_index,
        };
        game.world.update_entities(0.0, &routes, None);
        game
    }

    /// # Errors
    /// Rejects a missing destination or an obstructed cabin before moving the player.
    pub fn arrive_elevator(&mut self, id: &str) -> Result<(), String> {
        let (feet, yaw) = self.world.arrive_elevator(id)?;
        if !self.body_fits_for(feet, PLAYER_HEIGHT, PLAYER_RADIUS) {
            return Err("Arrival cabin is obstructed".into());
        }
        self.set_benchmark_player_position(
            Vec3::new(feet.x, feet.y + EYE_HEIGHT, feet.z),
            yaw,
            0.0,
        );
        self.refresh_ground_support();
        Ok(())
    }

    /// The level's entity runtime.
    #[must_use]
    pub const fn world(&self) -> &EntityWorld {
        &self.world
    }

    /// The installed baked navigation mesh, when the package carries one.
    #[must_use]
    pub const fn navigation(&self) -> Option<&crate::engine::nav::NavMesh> {
        self.navigation.as_ref()
    }

    /// The level's entity runtime, mutably.
    pub const fn world_mut(&mut self) -> &mut EntityWorld {
        &mut self.world
    }

    /// Replaces the authored spawn without rebuilding the collision world or
    /// the entity runtime.
    ///
    /// Used by the `PLACES_SPAWN` developer override before play begins: the
    /// player, the reset target and the volume baseline all move to the new
    /// point, and nothing else about the level changes.
    pub fn reset_spawn_point(&mut self, spawn_pos: Vec3, spawn_yaw: f32) {
        self.spawn_position = spawn_pos;
        self.spawn_yaw = spawn_yaw.rem_euclid(TWO_PI);
        self.clear_run_state(spawn_pos, self.spawn_yaw, false);
        self.remember_recovery_spawn();
        self.world
            .reseed_volumes(Vec3::new(spawn_pos.x, self.feet_y(), spawn_pos.z));
        self.seed_routes_at_rest();
    }

    /// Repositions the benchmark player while retaining entity routes and state.
    /// Collision support and trigger baselines follow the ordinary spawn path.
    pub fn set_benchmark_player_position(&mut self, eye: Vec3, yaw: f32, pitch: f32) {
        let frame_time = self.last_frame_time;
        let real_delta = self.delta_seconds;
        let simulation_delta = self.sim_delta_seconds;
        self.clear_run_state(eye, yaw, false);
        self.player_pitch = pitch;
        self.reseed_trigger_inside();
        self.last_frame_time = frame_time;
        self.delta_seconds = real_delta;
        self.sim_delta_seconds = simulation_delta;
    }

    #[must_use]
    pub const fn is_running(&self) -> bool {
        self.running
    }

    pub const fn stop(&mut self) {
        self.running = false;
    }

    #[must_use]
    pub const fn app_state(&self) -> AppState {
        self.app_state
    }

    pub fn set_app_state(&mut self, new_state: AppState) {
        // If resuming to Playing, reset timing to prevent a delta-time jump
        if new_state == AppState::Playing && self.app_state != AppState::Playing {
            self.last_frame_time = Instant::now();
            self.delta_seconds = 0.0;
            self.sim_delta_seconds = 0.0;
        }
        if new_state != AppState::Playing {
            self.last_command_velocity = Vec3::ZERO;
            self.gesture = None;
        }
        self.app_state = new_state;
    }

    /// Resets player position, orientation, collision walls, walkable floor,
    /// ceilings, water, ladders and the entity runtime when loading a level.
    ///
    /// The player spawns grounded when a walkable floor exists under the spawn
    /// point; outside every room a spawn settles on the global ground plane
    /// at its own height on the first update. Vertical velocity starts at zero,
    /// the jump and crouch latches are released, and the stance returns to
    /// standing. A fresh level also starts the run's reset counter at zero and
    /// re-seeds every trigger volume from the spawn position.
    pub fn reset_level(&mut self, spawn_pos: Vec3, spawn_yaw: f32, world: CollisionWorld) {
        self.install_collision(spawn_pos, spawn_yaw, PreparedCollision::new(world));
    }

    fn install_collision(&mut self, spawn_pos: Vec3, spawn_yaw: f32, prepared: PreparedCollision) {
        let PreparedCollision {
            source: world,
            index,
        } = prepared;
        self.ground_surfaces = world.ground_surfaces;
        self.walls = std::sync::Arc::new(world.walls);
        self.collision_index = index;
        self.floor = world.floor;
        self.water = world.water;
        self.ceiling = world.ceiling;
        self.ladders = world.ladders;
        self.ladder_grips = world.ladder_grips;
        self.world = world.world;
        self.barricades = zombie_horde::Barricades::default();
        self.local_horde_role = None;
        self.replica_mechanisms = false;
        self.guest_travel_lift = None;
        self.configured_walk_speed = self
            .world
            .mode_walk_speed()
            .unwrap_or(portal_movement::WALK_SPEED);
        self.player_health = health::initial_player_health(self.world.health_settings());
        self.navigation = world.navigation;
        self.playable_space = world.playable_space;
        self.spawn_position = spawn_pos;
        self.spawn_yaw = spawn_yaw.rem_euclid(TWO_PI);
        self.reset_count = 0;
        self.world_reset_count = 0;
        self.clear_run_state(spawn_pos, self.spawn_yaw, false);
        self.remember_recovery_spawn();
        self.world
            .seed_volumes(Vec3::new(spawn_pos.x, self.feet_y(), spawn_pos.z));
        self.seed_routes_at_rest();
    }

    /// Returns the player to the level's authored spawn without rebuilding the
    /// collision world.
    ///
    /// This is the `reset_to_start` action: ground, water, ladder, stance and
    /// velocity state are reconciled to a clean standing spawn, the entity
    /// runtime re-seeds every door, route, timer, spawn group and volume from
    /// the authored start, and keys held across the reset cannot fire again
    /// until released. Label visibility is preserved: it is a view toggle, not
    /// movement state.
    pub fn reset_to_spawn(&mut self) {
        self.player_health = health::initial_player_health(self.world.health_settings());
        self.trigger_sweep_ready = false;
        self.clear_run_state(self.spawn_position, self.spawn_yaw, true);
        self.world.reset_runtime();
        self.world.seed_volumes(Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        ));
        self.reset_count = self.reset_count.saturating_add(1);
        self.world_reset_count = self.world_reset_count.saturating_add(1);
    }

    /// How many times this run has returned the player to the spawn.
    #[must_use]
    pub const fn reset_count(&self) -> u64 {
        self.reset_count
    }

    /// Full authored runtime resets, distinct from player-only respawn/recovery.
    #[must_use]
    pub const fn world_reset_count(&self) -> u64 {
        self.world_reset_count
    }

    /// The authored spawn this run resets to.
    #[must_use]
    pub const fn spawn_position(&self) -> Vec3 {
        self.spawn_position
    }

    /// Clears every piece of per-run player state and places the player at
    /// `spawn_pos` facing `spawn_yaw` with a level pitch.
    ///
    /// `suppress_held` latches Jump, Crouch and Interact so a key held across a
    /// teleport cannot fire on the first post-reset frame; each latch clears on
    /// release, so a fresh press works immediately. A level load passes
    /// `false` because the frame loop has already released gameplay inputs.
    fn clear_run_state(&mut self, spawn_pos: Vec3, spawn_yaw: f32, suppress_held: bool) {
        self.world.cancel_cinematic();
        self.gesture = None;
        self.cinematic_control = None;
        self.local_elevator_trip = None;
        self.trigger_sweep_ready = false;
        self.noclip = None;
        self.player_shape = None;
        self.prop_hunt_disguised = false;
        self.form_model = None;
        self.player_floor_y = spawn_pos.y - EYE_HEIGHT;
        self.player_position = spawn_pos;
        self.feet_y = spawn_pos.y - EYE_HEIGHT;
        self.eye_offset_current = EYE_HEIGHT;
        self.step_eye_lag = 0.0;
        self.player_yaw = spawn_yaw.rem_euclid(TWO_PI);
        self.player_pitch = 0.0;
        self.horizontal_velocity = Vec2::ZERO;
        self.last_command_velocity = Vec3::ZERO;
        self.movement_accumulator = 0.0_f64;
        self.movement_input = InputState::default();
        self.duck_fraction = 0.0;
        self.surface_friction = 1.0;
        self.ice_airborne = false;
        self.vertical_velocity = 0.0;
        self.vertical_accumulator = 0.0;
        self.grounded = false;
        self.swimming = false;
        self.water_exit = None;
        self.pressed_exit_support = None;
        self.ceiling_contact_this_frame = false;
        self.outside_map_seconds = 0.0;
        self.stance = Stance::Standing;
        self.climbing = None;
        self.recover_spawn_overlap();
        self.refresh_ground_support();
        self.jump_latched = suppress_held;
        self.interact_latched = suppress_held;
        self.interact_pressed = false;
        self.locomotion = LocomotionSnapshot::default();
        self.last_frame_time = Instant::now();
        self.delta_seconds = 0.0;
        self.sim_delta_seconds = 0.0;
    }

    /// Re-baselines every volume's `inside` flag at the player's feet without
    /// firing an edge.
    ///
    /// Used when the body's reference feet move without locomotion (the swim
    /// stance animation) and after a level load: the volume the player is now
    /// in becomes the new baseline, so the change itself is never reported as
    /// a swept entry.
    fn reseed_trigger_inside(&mut self) {
        self.trigger_sweep_ready = false;
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        self.world.reseed_volumes(feet);
    }

    /// Re-seeds every route's state without advancing time.
    fn seed_routes_at_rest(&mut self) {
        let routes = RouteWorld {
            walls: &self.walls,
            floor: &self.floor,
            index: &self.collision_index,
        };
        self.world.update_entities(0.0, &routes, None);
    }

    /// # Errors
    /// Validate a private resumed articulated world after restoring physical items.
    pub fn validate_restored_guests(&mut self) -> Result<(), String> {
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        let ctx = WorldContext {
            delta_seconds: 0.0,
            player_walk_speed: self.configured_walk_speed,
            feet_from: feet,
            feet,
            eye: self.player_position,
            body_height: self.body_height(),
            body_half: self.body_half(),
            form_model: self.form_model.as_deref(),
            walls: &self.walls,
            index: &self.collision_index,
            floor: &self.floor,
            nav: self.navigation.as_ref(),
        };
        self.world.validate_restored_guests(&ctx)
    }

    /// Advances the entity runtime by one frame and applies its outcome.
    fn update_world(&mut self, feet_from: Vec3) {
        self.trigger_trace.begin_frame(feet_from);
        self.update_world_from_motion(feet_from, None);
    }

    fn update_world_from_motion(
        &mut self,
        feet_from: Vec3,
        items: Option<&mut crate::engine::physics::ItemWorld>,
    ) {
        let delta = self.world_delta_seconds();
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        self.trigger_trace.finish_frame(feet);
        if self.replica_mechanisms {
            self.trigger_sweep_ready = true;
            self.last_tick = WorldTick::default();
            return;
        }
        let ctx = WorldContext {
            player_walk_speed: self.configured_walk_speed,
            delta_seconds: delta,
            feet_from,
            feet,
            eye: self.player_position,
            body_height: self.body_height(),
            body_half: self.body_half(),
            form_model: self.form_model.as_deref(),
            walls: &self.walls,
            index: &self.collision_index,
            floor: &self.floor,
            nav: self.navigation.as_ref(),
        };
        self.trigger_sweep_ready = true;
        let routes = RouteWorld {
            walls: &self.walls,
            floor: &self.floor,
            index: &self.collision_index,
        };
        let mut boards = if let Some(item_world) = items.filter(|_| {
            self.world.has_horde() && self.local_horde_role != Some(multiplayer::Role::Guest)
        }) {
            item_world.sync_context(self.physical_player_context(), self.world.door_colliders());
            self.world.sync_item_obstacles(item_world);
            Some(zombie_horde::LiveEntryBoards {
                barricades: &self.barricades,
                items: item_world,
            })
        } else {
            None
        };
        let board_access = boards
            .as_mut()
            .map(|access| -> &mut dyn crate::engine::entities::horde::EntryBoards { access });
        let tick = self
            .world
            .tick_with_routes(&ctx, &routes, Some(&self.walls), board_access);
        self.last_tick = tick;
        if tick.player_reset {
            // `reset_to_start` ends the frame: the player is at the spawn and
            // nothing else this frame may act on the teleported state.
            self.reset_to_spawn();
        }
    }

    /// Advances the world while one local player's input and movement are
    /// suspended. Used by a LAN pause menu: the other peer, authored mechanics
    /// and network-driven entities continue to run.
    pub(crate) fn update_paused_world(&mut self, items: &ItemWorld) {
        let _belt_time = self.latch_escalator_time(self.sim_delta_seconds(), Some(items));
        self.update_doors(self.sim_delta_seconds());
        self.finish_pending_local_elevator_departure(true);
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        self.update_world(feet);
    }

    /// Samples triggers once after the native item step, then dispatches their actions.
    /// The frame loop must call this after each Playing movement update. A skipped
    /// update consumes no sweep, so paused frames never replay an earlier crossing.
    pub fn update_volume_occupants(&mut self, items: &[crate::engine::entities::TriggerItem<'_>]) {
        self.update_volume_occupants_iter(items.iter().copied());
    }

    /// Iterator variant for the native loop's persistent physics snapshot buffer.
    pub fn update_volume_occupants_iter<'a>(
        &mut self,
        items: impl Iterator<Item = crate::engine::entities::TriggerItem<'a>> + Clone,
    ) {
        if !std::mem::take(&mut self.trigger_sweep_ready) {
            return;
        }
        if self.replica_mechanisms {
            self.world.update_volume_paths_iter(
                &self.trigger_trace.points,
                Some(&self.trigger_trace.times),
                std::iter::empty(),
            );
            self.world.dispatch_replica_travel();
            return;
        }
        self.world.update_volume_paths_iter(
            &self.trigger_trace.points,
            Some(&self.trigger_trace.times),
            items,
        );
        let report = self.world.dispatch_queued_events();
        if report.player_reset {
            self.reset_to_spawn();
        }
    }

    /// Baselines physical trigger occupancy after loading/resetting item bodies.
    pub fn seed_volume_occupants(&mut self, items: &[crate::engine::entities::TriggerItem<'_>]) {
        self.seed_volume_occupants_iter(items.iter().copied());
    }

    /// Iterator variant for initial physical item occupancy.
    pub fn seed_volume_occupants_iter<'a>(
        &mut self,
        items: impl Iterator<Item = crate::engine::entities::TriggerItem<'a>> + Clone,
    ) {
        self.trigger_sweep_ready = false;
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        self.world.seed_volume_occupants_iter(feet, items);
    }

    /// World simulation time is independent of the player's movement clock.
    /// # Errors
    /// Rejects nonfinite and out-of-range values without changing the clock.
    pub fn set_world_time_scale(&mut self, value: f32) -> Result<(), String> {
        if !value.is_finite() || !(0.0..=4.0).contains(&value) {
            return Err("World time scale must be finite and from 0 through 4.".into());
        }
        self.world_time_scale = value;
        Ok(())
    }

    #[must_use]
    pub fn scale_world_delta(&self, delta: f32) -> f32 {
        if delta.is_finite() && delta > 0.0 {
            (delta * self.world_time_scale).min(MAX_SIM_DELTA)
        } else {
            0.0
        }
    }

    #[must_use]
    pub fn world_delta_seconds(&self) -> f32 {
        self.scale_world_delta(self.sim_delta_seconds)
    }

    /// The tick report of the last [`Game::update_world`], for diagnostics.
    #[must_use]
    pub const fn last_world_tick(&self) -> WorldTick {
        self.last_tick
    }

    /// The per-frame entity handoff for the character renderer.
    #[must_use]
    pub fn entity_frames(&self) -> &[EntityFrame] {
        self.world.entity_frames()
    }

    /// The authored entity routes resident for this level.
    #[must_use]
    pub const fn routes(&self) -> &EntityRoutes {
        self.world.routes()
    }

    /// One route's runtime state for diagnostics.
    #[must_use]
    pub fn route_state(&self, instance_id: &str) -> Option<&RouteState> {
        self.world.route_state(instance_id)
    }

    /// The live animation override on `instance_id`, if one is set.
    #[must_use]
    pub fn animation_override(&self, instance_id: &str) -> Option<&PoseCue> {
        self.world.animation_override(instance_id)
    }

    /// Handles Escape key in gameplay / pause states.
    pub fn handle_escape(&mut self) {
        match self.app_state {
            AppState::Playing | AppState::PauseSettings => {
                self.set_app_state(AppState::Paused);
            }
            AppState::Paused => {
                self.set_app_state(AppState::Playing);
            }
            AppState::LocalGames => self.set_app_state(AppState::LevelSelect),
            AppState::LevelSelect | AppState::Settings => {
                self.set_app_state(AppState::MainMenu);
            }
            AppState::MainMenu => {}
        }
    }

    /// Updates loop timing and calculates delta time between frames.
    ///
    /// `delta_seconds` keeps the real elapsed time for FPS measurement, while
    /// `sim_delta_seconds` is clamped for gameplay simulation.
    pub fn update_timing(&mut self) {
        let now = Instant::now();
        self.delta_seconds = now.duration_since(self.last_frame_time).as_secs_f32();
        self.sim_delta_seconds = clamp_sim_delta(self.delta_seconds);
        self.last_frame_time = now;
        self.frame_count = self.frame_count.saturating_add(1);
    }

    /// The real elapsed frame time, in seconds, for FPS measurement.
    #[must_use]
    pub const fn delta_seconds(&self) -> f32 {
        self.delta_seconds
    }

    /// The clamped delta the gameplay simulation consumed this frame, in
    /// seconds.
    ///
    /// The same value [`Self::update_player_movement`] integrates; the
    /// developer move script sums these so its scheduling matches the
    /// simulated world at any frame rate.
    #[must_use]
    pub const fn sim_delta_seconds(&self) -> f32 {
        self.sim_delta_seconds
    }

    /// Sets a controlled simulation step for an explicitly enabled benchmark.
    /// Real frame timing remains available for telemetry and presentation costs.
    pub const fn set_benchmark_simulation_delta(&mut self, delta: f32) {
        self.sim_delta_seconds = clamp_sim_delta(delta);
    }

    /// Discards the accumulated frame time without advancing the simulation.
    /// Used when frames are skipped (e.g. a minimized window) so that resuming
    /// does not apply a huge delta-time step to movement or looking.
    pub fn reset_timing(&mut self) {
        self.last_command_velocity = Vec3::ZERO;
        self.movement_accumulator = 0.0_f64;
        self.movement_input = InputState::default();
        self.last_frame_time = Instant::now();
        self.delta_seconds = 0.0;
        self.sim_delta_seconds = 0.0;
    }

    #[must_use]
    pub const fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// The current stance.
    #[must_use]
    pub const fn stance(&self) -> Stance {
        self.stance
    }

    /// True while the crouched stance is active.
    #[must_use]
    pub const fn is_crouched(&self) -> bool {
        matches!(self.stance, Stance::Crouched)
    }

    /// True while the player is attached to a ladder.
    #[must_use]
    pub const fn is_climbing(&self) -> bool {
        self.climbing.is_some()
    }

    /// Square hull height for the current stance, in metres.
    ///
    /// Ground duck completes after its timed eye transition. Air duck changes
    /// the hull immediately while retaining its top and rendered eye.
    #[must_use]
    pub const fn body_height(&self) -> f32 {
        match self.player_shape {
            Some(shape) => shape.height,
            None => self.stance.height(),
        }
    }

    /// The animated eye offset above the feet, in metres.
    ///
    /// Eases toward the current stance's offset at the
    /// [`CROUCH_TRANSITION_SECONDS`] rate; equal to the stance's offset at the
    /// ends of the transition.
    #[must_use]
    pub const fn eye_offset(&self) -> f32 {
        self.eye_offset_current
    }

    /// World Y of the player's physical feet: the authoritative vertical
    /// coordinate, with the physical eye always `feet_y() + eye_offset()`.
    /// Grounded step presentation is exposed separately by `view_position`.
    #[must_use]
    pub const fn feet_y(&self) -> f32 {
        self.feet_y
    }

    /// Writes the rendered eye back onto the invariant line.
    fn sync_eye(&mut self) {
        self.player_position.y = self.feet_y + self.eye_offset_current;
    }

    /// Move physical feet and derive the eye from the live stance.
    fn set_feet_y(&mut self, feet_y: f32) {
        self.feet_y = feet_y;
        self.sync_eye();
    }

    /// Feet anchor the stance in water as well as on land: a crouch eases the
    /// camera without moving the supporting body or fabricating a volume entry.
    fn advance_eye_offset(&mut self, _delta: f32) {
        if let Some(shape) = self.player_shape {
            self.eye_offset_current = shape.eye;
            self.sync_eye();
            return;
        }
        let blend =
            self.duck_fraction * self.duck_fraction * 2.0_f32.mul_add(-self.duck_fraction, 3.0);
        self.eye_offset_current = (CROUCH_EYE_HEIGHT - EYE_HEIGHT).mul_add(blend, EYE_HEIGHT);
        self.sync_eye();
    }

    /// Updates first-person movement, look, jumping, crouching, interaction
    /// latching, ladder climbing, swimming and area triggers for one frame.
    ///
    /// Keyboard look stays delta-time scaled; relative mouse motion is applied
    /// in pixels (no delta-time factor) at [`Settings::mouse_sensitivity`].
    /// Vertical motion integrates in fixed [`VERTICAL_SUBSTEP`] steps;
    /// horizontal collision switches between the walking step rule (drops
    /// become falls), an airborne rule (no floor above the live feet, the void
    /// is crossable) and the swimming band. Ladder attachment runs before all
    /// of them and owns the frame while attached. Area triggers sample the
    /// accepted movement path after the solver and item constraints finish.
    fn walk_speed(&self, settings: &Settings) -> f32 {
        self.world.mode_walk_speed().unwrap_or(settings.walk_speed)
    }

    pub fn update_player_movement(&mut self, input: &mut InputState, settings: &Settings) {
        self.update_player_movement_constrained(input, settings, |game| game.player_position);
    }

    /// Applies an optional collision constraint to the resolved planar motion
    /// before triggers and recovery see it. Vertical movement, stance and the
    /// existing controller retain ownership of height and gravity.
    pub fn update_player_movement_constrained(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        constrain: impl Fn(&Self) -> Vec3,
    ) {
        self.update_player_movement_with_constraints(input, settings, constrain, |_| true);
    }

    /// Extends movement collision with a live-body stance clearance check.
    /// A blocked standing expansion retains crouch before physical sweeping.
    pub fn update_player_movement_with_constraints(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        constrain: impl Fn(&Self) -> Vec3,
        stance_clear: impl Fn(&Self) -> bool,
    ) {
        self.update_player_movement_checked(
            input,
            settings,
            PlayerContacts::External {
                constrain: &constrain,
                stance_clear: &stance_clear,
            },
        );
    }

    fn update_player_movement_checked(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        mut contacts: PlayerContacts<'_>,
    ) {
        self.ceiling_contact_this_frame = false;
        let changed = self.reconcile_cinematic_control();
        let cinematic = self.cinematic_owns_controls();
        if changed || cinematic {
            input.release_all();
        }
        // A press is consumed exactly once and never survives a non-Playing
        // frame: the interaction latch is re-derived below, and the frame loop
        // owns dispatch through [`Game::take_interact_press`].
        self.interact_pressed = false;

        // The frame's relative motion is always consumed, even while paused or
        // in a menu, so motion collected around a pause is never applied later.
        let motion = input.take_mouse_motion();
        let frame_input = if cinematic {
            InputState::cinematic_body(self.stance == Stance::Crouched)
        } else {
            *input
        };
        input.clear_presses();
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] frame_start feet={:?} body_height={} radius={} input={frame_input:?} velocity_y={} grounded={} delta={}",
                Vec3::new(self.player_position.x, self.feet_y, self.player_position.z),
                self.body_height(),
                self.body_half(),
                self.vertical_velocity,
                self.grounded,
                self.sim_delta_seconds
            ));
        }

        // While paused or in menus, do not update player movement or looking
        if self.app_state != AppState::Playing {
            self.last_command_velocity = Vec3::ZERO;
            if self.local_horde_role == Some(multiplayer::Role::Host) {
                self.tick_player_health();
                self.tick_stationary_horde(contacts.items_mut());
            }
            return;
        }

        if !self.is_horde_guest() {
            self.tick_player_health();
        }
        if self.world.health_settings().enabled && self.player_health.is_dead() {
            let _belt_time = self.latch_escalator_time(self.sim_delta_seconds, contacts.items());
            self.last_command_velocity = Vec3::ZERO;
            input.release_all();
            if self.local_horde_role == Some(multiplayer::Role::Host) {
                self.tick_stationary_horde(contacts.items_mut());
            } else {
                let feet = Vec3::new(
                    self.player_position.x,
                    self.feet_y(),
                    self.player_position.z,
                );
                self.update_world(feet);
            }
            return;
        }

        if self.noclip_enabled() {
            let _belt_time = self.latch_escalator_time(self.sim_delta_seconds, contacts.items());
            self.last_command_velocity = Vec3::ZERO;
            self.update_interact(&frame_input);
            self.update_noclip(&frame_input, settings, motion);
            self.finish_pending_local_elevator_departure(false);
            return;
        }

        // Non-finite positions must be restored before collision queries can
        // clamp or integrate them. Finite escapes receive the grace interval
        // after this frame's ordinary locomotion has had a chance to return.
        if !self.player_motion_is_finite() {
            self.last_command_velocity = Vec3::ZERO;
            let _recovered = self.recover_out_of_map();
            return;
        }

        self.configured_walk_speed = self.walk_speed(settings);
        let trigger_origin = self.update_playing_frame_checked(
            &frame_input,
            settings,
            motion,
            &mut contacts,
            MovementPolicy::Normal,
        );
        if self.recover_out_of_map() {
            self.last_command_velocity = Vec3::ZERO;
            self.finish_pending_local_elevator_departure(false);
            return;
        }
        self.update_world_from_motion(trigger_origin, contacts.items_mut());
        // Finish the local handoff after the source movement sweep. The cargo
        // transaction checks destination clearance before committing passengers.
        self.finish_pending_local_elevator_departure(true);
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] frame_end feet={:?} velocity_y={} grounded={} ceiling_contact={}",
                Vec3::new(self.player_position.x, self.feet_y, self.player_position.z),
                self.vertical_velocity,
                self.grounded,
                self.ceiling_contact_this_frame
            ));
        }
    }

    const fn set_local_horde_role(&mut self, role: Option<multiplayer::Role>) {
        self.local_horde_role = role;
    }

    const fn is_horde_guest(&self) -> bool {
        matches!(self.local_horde_role, Some(multiplayer::Role::Guest))
    }

    const fn set_local_horde_health(&mut self, health: crate::engine::health::HealthState) {
        self.player_health = health;
    }

    fn tick_stationary_horde(&mut self, items: Option<&mut ItemWorld>) {
        // A guest can purchase a door while the host is in a menu or down.
        self.update_doors(self.sim_delta_seconds());
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        self.trigger_trace.begin_frame(feet);
        self.update_world_from_motion(feet, items);
    }

    /// Camera ownership suppresses control, not physics, world clocks or scripts.
    #[must_use]
    pub fn cinematic_owns_controls(&self) -> bool {
        self.world.cinematic_token().is_some()
    }

    /// Discard old fixed-step input without teleporting or rewinding live bodies.
    pub(crate) fn reconcile_cinematic_control(&mut self) -> bool {
        let token = self.world.cinematic_token();
        if self.cinematic_control == token {
            return false;
        }
        self.cinematic_control = token;
        self.gesture = None;
        self.movement_accumulator = 0.0_f64;
        self.movement_input = InputState::default();
        self.interact_pressed = false;
        self.interact_latched = false;
        self.jump_latched = false;
        true
    }

    fn apply_movement_constraint(&mut self, constrained: Vec3) {
        let correction = Vec3::new(
            constrained.x - self.player_position.x,
            constrained.y - self.player_position.y,
            constrained.z - self.player_position.z,
        );
        if constrained.is_finite()
            && correction.length_squared() > 0.0
            && self.body_fits_with_height(
                Vec3::new(constrained.x, self.feet_y + correction.y, constrained.z),
                self.body_height(),
            )
        {
            let normal = Vec2::new(correction.x, correction.z).normalize_or_zero();
            let incoming = self.horizontal_velocity.dot(normal).min(0.0);
            self.horizontal_velocity = Vec2::new(
                normal.x.mul_add(-incoming, self.horizontal_velocity.x),
                normal.y.mul_add(-incoming, self.horizontal_velocity.y),
            );
            self.player_position = constrained;
            self.feet_y += correction.y;
            if correction.y.abs() > 1.0e-5 {
                self.vertical_velocity = 0.0;
                self.vertical_accumulator = 0.0;
                self.grounded = correction.y > 0.0;
                if self.grounded {
                    self.player_floor_y = self.feet_y;
                }
            }
        }
    }

    /// One Playing frame: look, stance, interact latch, movement,
    /// water/ladder resolution and vertical integration.
    ///
    /// Returns the feet position the frame's *movement* starts from: the swept
    /// origin for area triggers, captured after the stance edge. A stance
    /// change anchors the feet in every locomotion mode.
    fn update_playing_frame(
        &mut self,
        input: &InputState,
        settings: &Settings,
        motion: (f32, f32),
    ) -> Vec3 {
        self.update_playing_frame_checked(
            input,
            settings,
            motion,
            &mut PlayerContacts::External {
                constrain: &|game| game.player_position,
                stance_clear: &|_| true,
            },
            MovementPolicy::Normal,
        )
    }

    fn update_playing_frame_checked(
        &mut self,
        input: &InputState,
        settings: &Settings,
        motion: (f32, f32),
        contacts: &mut PlayerContacts<'_>,
        policy: MovementPolicy,
    ) -> Vec3 {
        let delta = self.sim_delta_seconds;
        self.update_look(input, settings, motion, delta);

        // The Interact latch is an edge exactly like Jump and Crouch: one press
        // is one interaction, and a held key never repeats.
        self.update_interact(input);
        // Doors advance before the player moves, so this frame's movement reads
        // the leaf colliders at this frame's angles (the slab the player sees).
        if policy == MovementPolicy::Normal {
            self.update_doors(delta);
        }
        let trigger_origin = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );

        self.trigger_trace.begin_frame(trigger_origin);
        self.movement_input.merge_frame(input);
        let frame_seconds = f64::from(clamp_sim_delta(delta));
        self.movement_accumulator += frame_seconds;
        let tick = f64::from(VERTICAL_SUBSTEP);
        let belt_per_command = match policy {
            MovementPolicy::Normal => self.prepare_escalator_motion(delta, tick, contacts),
            MovementPolicy::Round => 0.0,
        };
        self.sim_delta_seconds = VERTICAL_SUBSTEP;
        let mut rig_sample = None;
        for _ in 0_u8..8 {
            if self.movement_accumulator + 1.0e-8_f64 < tick {
                break;
            }
            self.movement_accumulator = (self.movement_accumulator - tick).max(0.0);
            let command = self.movement_input;
            let command_end = if frame_seconds > 0.0_f64 {
                (1.0 - self.movement_accumulator / frame_seconds).clamp(0.0, 1.0)
            } else {
                1.0_f64
            };
            self.trigger_trace.begin_command(command_end);
            let contact_origin = contacts.command_origin(self);
            let previous_stance = self.stance;
            let previous_feet = self.feet_y;
            let previously_grounded = self.grounded;
            self.update_crouch(&command);
            if previous_stance == Stance::Crouched
                && self.stance == Stance::Standing
                && !contacts.stance_clear(self)
            {
                self.stance = Stance::Crouched;
                self.duck_fraction = 1.0;
                self.set_feet_y(previous_feet);
            }
            self.advance_eye_offset(VERTICAL_SUBSTEP);
            let start = Vec3::new(self.player_position.x, self.feet_y, self.player_position.z);
            let water_resolved = self.update_locomotion_step(
                &command,
                settings,
                VERTICAL_SUBSTEP,
                contacts.items(),
                belt_per_command,
                policy,
            );
            let proposed = self.movement_debug.then(|| {
                Vec2::new(
                    self.player_position.x - start.x,
                    self.player_position.z - start.z,
                )
            });
            rig_sample = Some((start, proposed));
            if !water_resolved {
                contacts.resolve_command(self, contact_origin);
            }
            self.trigger_trace.finish_command(self.trigger_feet());
            self.advance_step_eye(previous_feet, previously_grounded);
            if self.movement_accumulator + 1.0e-8_f64 >= tick {
                contacts.prepare_next_command(self, contact_origin);
            }
            self.movement_input.clear_presses();
        }
        self.sim_delta_seconds = delta;
        contacts.finish(self);
        self.trigger_trace.finish_frame(self.trigger_feet());
        if let Some((start, proposed)) = rig_sample {
            let travel = Vec3::new(
                self.player_position.x - start.x,
                self.feet_y - start.y,
                self.player_position.z - start.z,
            );
            self.last_command_velocity = Vec3::new(
                travel.x / VERTICAL_SUBSTEP,
                travel.y / VERTICAL_SUBSTEP,
                travel.z / VERTICAL_SUBSTEP,
            );
            let accepted = Vec2::new(travel.x, travel.z);
            self.refresh_locomotion(accepted.length(), VERTICAL_SUBSTEP);
            if let Some(proposed_xz) = proposed {
                crate::engine::logging::warn(format_args!(
                    "[movement] rig_tick proposed_xz={proposed_xz:?} accepted_xz={accepted:?} grounded={} locomotion={:?}",
                    self.grounded, self.locomotion
                ));
            }
        }
        trigger_origin
    }

    /// The belt and every passenger share this cap, even at accelerated
    /// world speed. Split it over the ordinary controller commands. A
    /// render frame with no command gets only a collision-swept support move.
    fn prepare_escalator_motion(
        &mut self,
        delta: f32,
        tick: f64,
        contacts: &PlayerContacts<'_>,
    ) -> f32 {
        if self.world.escalators().is_empty() {
            return 0.0;
        }
        let seconds = self.latch_escalator_time(delta, contacts.items());
        let commands = (1_u8..=8)
            .rev()
            .find(|count| self.movement_accumulator + 1.0e-8_f64 >= tick * f64::from(*count));
        if let Some(count) = commands {
            return seconds / f32::from(count);
        }
        if seconds > 0.0 {
            self.trigger_trace.begin_command(1.0);
            let origin = contacts.command_origin(self);
            self.move_with_escalator(seconds);
            contacts.resolve_command(self, origin);
            self.trigger_trace.finish_command(self.trigger_feet());
        }
        0.0
    }

    fn latch_escalator_time(&mut self, delta: f32, items: Option<&ItemWorld>) -> f32 {
        let seconds = items.map_or_else(
            || self.scale_world_delta(delta),
            |physics| clamp_sim_delta(physics.scaled_delta(delta)),
        );
        self.world.begin_escalator_frame(seconds);
        seconds
    }

    const fn trigger_feet(&self) -> Vec3 {
        Vec3::new(self.player_position.x, self.feet_y, self.player_position.z)
    }

    /// A later constraint supersedes the provisional motion for this command.
    fn replace_trigger_command(&mut self, contact: Option<(Vec3, f64)>, arrival: f64) {
        self.trigger_trace
            .replace_command(contact, self.trigger_feet(), arrival, false);
    }

    /// Applies material traction to planar velocity, then uses the established
    /// walk/air/swim collision sweep at one fixed command interval.
    fn move_on_surface(
        &mut self,
        move_dir: Vec3,
        settings: &Settings,
        delta: f32,
        before_sample: Option<WaterSample>,
        on_ice: bool,
        policy: MovementPolicy,
    ) -> f32 {
        let previous = Vec2::new(self.player_position.x, self.player_position.z);
        let in_water = self.swimming || self.water_exit.is_some();
        let feet = self.feet_y;
        let direction = Vec2::new(move_dir.x, move_dir.z).normalize_or_zero();
        if !in_water {
            if self.grounded {
                self.surface_friction = if on_ice { 0.2 } else { 1.0 };
                self.horizontal_velocity =
                    portal_movement::friction(self.horizontal_velocity, self.surface_friction);
            }
            let speed = self.walk_speed(settings)
                * if self.duck_fraction > 0.0 {
                    1.0 / 3.0
                } else {
                    1.0
                };
            self.horizontal_velocity = portal_movement::accelerate(
                self.horizontal_velocity,
                direction,
                speed,
                !self.grounded,
                self.surface_friction,
            );
            if policy == MovementPolicy::Round {
                // Acceleration only caps the forward projection. Match the host's
                // total travel limit while turning, including on slick floors.
                self.horizontal_velocity = self.horizontal_velocity.clamp_length_max(speed);
            }
        }
        let drift = if policy == MovementPolicy::Normal && !in_water && before_sample.is_some() {
            {
                let flow = self.player_fluid_velocity();
                let immersion = self.player_immersion();
                Vec2::new(flow.x * immersion, flow.y * immersion)
            }
        } else {
            Vec2::ZERO
        };
        let velocity = Vec2::new(
            self.horizontal_velocity.x + drift.x,
            self.horizontal_velocity.y + drift.y,
        );
        if velocity.length_squared() > 0.0 {
            let mode = if let Some(exit) = self.water_exit {
                HorizontalMode::Swim {
                    surface_y: exit.surface_y,
                }
            } else if self.swimming && !self.grounded {
                HorizontalMode::Swim {
                    surface_y: before_sample.map_or(feet, |s| s.surface_y),
                }
            } else if self.grounded {
                HorizontalMode::Walk
            } else {
                HorizontalMode::Airborne
            };
            self.move_horizontal(
                Vec3::new(velocity.x, 0.0, velocity.y),
                velocity.length(),
                delta,
                mode,
            );
        }
        let current = Vec2::new(self.player_position.x, self.player_position.z);
        let horizontal_distance = previous.distance(current);
        if delta > 0.0 {
            let actual = Vec2::new(
                (current.x - previous.x) / delta,
                (current.y - previous.y) / delta,
            );
            let removed = Vec2::new(velocity.x - actual.x, velocity.y - actual.y);
            if removed.length_squared() > 1.0e-6 {
                let normal = removed.normalize_or_zero();
                let into = self.horizontal_velocity.dot(normal).max(0.0);
                self.horizontal_velocity = Vec2::new(
                    normal.x.mul_add(-into, self.horizontal_velocity.x),
                    normal.y.mul_add(-into, self.horizontal_velocity.y),
                );
            }
        }

        horizontal_distance
    }

    /// One short locomotion interval, with current contacts and velocity.
    /// Input edges, stance, looking and doors remain frame-owned.
    fn update_locomotion_step(
        &mut self,
        input: &InputState,
        settings: &Settings,
        delta: f32,
        items: Option<&ItemWorld>,
        belt_seconds: f32,
        policy: MovementPolicy,
    ) -> bool {
        // Rim contact is recomputed for this locomotion interval.
        self.pressed_exit_support = None;

        // Planar horizontal movement (independent of pitch). The
        // directions keep the accumulation order the movement keys have always
        // had (forward, back, left, right).
        let sin_yaw = self.player_yaw.sin();
        let cos_yaw = self.player_yaw.cos();
        let directions = [
            (Control::MoveForward, Vec3::new(sin_yaw, 0.0, -cos_yaw)),
            (Control::MoveBackward, Vec3::new(-sin_yaw, 0.0, cos_yaw)),
            (Control::StrafeLeft, Vec3::new(-cos_yaw, 0.0, -sin_yaw)),
            (Control::StrafeRight, Vec3::new(cos_yaw, 0.0, sin_yaw)),
        ];
        let move_dir: Vec3 = directions
            .iter()
            .filter(|(control, _)| input.is_held(*control) || input.was_pressed(*control))
            .map(|(_, direction)| *direction)
            .sum();

        // One press is one jump: the latch is set on the first frame Jump is
        // held and cleared only on release, so a held key never double-jumps
        // and a landing (or a stand-up out of water) while holding never
        // bounces.
        let jump_held = input.is_held(Control::Jump);
        let jump_pressed = input.was_pressed(Control::Jump) || (jump_held && !self.jump_latched);
        if !jump_held {
            self.jump_latched = false;
        } else if jump_pressed {
            self.jump_latched = true;
        }

        // A ladder owns the frame while attached (or on the frame it attaches):
        // it resolves climb motion and the top landing itself.
        if policy == MovementPolicy::Normal
            && self.update_ladder(move_dir, jump_pressed, delta, settings)
        {
            self.horizontal_velocity = Vec2::ZERO;
            self.ice_airborne = false;
            return false;
        }

        if self.water_exit.is_some() {
            return self.advance_water_exit(delta, items);
        }
        let before_sample = self.water.sample(
            self.player_position.x,
            self.player_position.z,
            self.feet_y(),
        );
        self.swimming = policy == MovementPolicy::Normal && self.deep_water_under(before_sample);
        if self.swimming {
            self.climbing = None;
            self.water_velocity(input, settings, delta);
        } else {
            self.refresh_command_support(items);
        }
        let on_ice = !self.swimming
            && self.grounded
            && self.ground_surfaces.under_hull(
                &self.floor,
                Vec2::new(self.player_position.x, self.player_position.z),
                self.body_half() - CONTACT_EPS,
                self.feet_y,
                self.feet_y + PLAYER_STEP_HEIGHT + STEP_EPS,
            ) == GroundSurface::Ice;
        if self.grounded || self.swimming {
            self.ice_airborne = on_ice;
        }
        if self.grounded && !self.swimming {
            self.surface_friction = if on_ice { 0.2 } else { 1.0 };
        }
        if !self.swimming && jump_pressed && self.grounded {
            let forward = f32::from(u8::from(input.is_held(Control::MoveForward)))
                - f32::from(u8::from(input.is_held(Control::MoveBackward)));
            self.horizontal_velocity = portal_movement::jump_boost(
                self.horizontal_velocity,
                Vec2::new(sin_yaw, -cos_yaw),
                forward,
                self.walk_speed(settings),
                self.is_crouched(),
            );
            self.vertical_velocity = JUMP_VELOCITY;
            self.grounded = false;
            self.vertical_accumulator = 0.0;
        }
        self.move_with_escalator(belt_seconds);
        let swim_origin = self.physical_player_context();
        let _distance =
            self.move_on_surface(move_dir, settings, delta, before_sample, on_ice, policy);
        if policy == MovementPolicy::Normal
            && let Some(water_resolved) =
                self.finish_swim_command(input, settings, delta, items, swim_origin, move_dir)
        {
            water_resolved
        } else {
            self.swimming = false;
            self.land_vertical(false, items);
            false
        }
    }

    fn move_with_escalator(&mut self, delta: f32) {
        if delta <= 0.0 || !self.grounded || self.swimming {
            return;
        }
        let feet = self.trigger_feet();
        if let Some(escalator) = self
            .walking_support_at(feet.x, feet.z, feet.y)
            .filter(|support| {
                (support.surface_y - feet.y).abs() <= crate::engine::escalator::SUPPORT_EPS
            })
            .and_then(|support| support.escalator)
            .and_then(|slot| self.world.escalators().get(slot))
            .filter(|item| item.powered_this_frame() && item.lane.contains(feet))
        {
            let drive = escalator.lane.planar_velocity();
            self.move_horizontal(
                Vec3::new(drive.x, 0.0, drive.y),
                drive.length(),
                delta,
                HorizontalMode::Walk,
            );
        }
    }

    /// Resolved controller velocity used to follow ordinary land jumps.
    #[must_use]
    pub(crate) const fn airborne_velocity(&self) -> Vec3 {
        if self.grounded || self.swimming || self.climbing.is_some() || self.water_exit.is_some() {
            Vec3::ZERO
        } else {
            Vec3::new(
                self.horizontal_velocity.x,
                self.vertical_velocity,
                self.horizontal_velocity.y,
            )
        }
    }

    /// The locomotion pose and horizontal speed the last Playing update
    /// resolved.
    #[must_use]
    pub const fn locomotion_snapshot(&self) -> LocomotionSnapshot {
        self.locomotion
    }

    /// True while the player is in deep water, at or below the surface.
    #[must_use]
    pub const fn is_swimming(&self) -> bool {
        matches!(
            self.locomotion.state,
            LocomotionState::Swimming | LocomotionState::SurfaceSwimming
        )
    }

    /// True while the eye is below the water surface under it.
    #[must_use]
    pub fn is_underwater(&self) -> bool {
        let eye = self.player_position.y;
        self.water
            .sample(self.player_position.x, self.player_position.z, eye)
            .is_some_and(|sample| eye < sample.surface_y)
    }

    /// Applies keyboard and mouse camera rotation for one frame.
    fn update_look(
        &mut self,
        input: &InputState,
        settings: &Settings,
        motion: (f32, f32),
        delta: f32,
    ) {
        let (horizontal, vertical) = motion;
        let look_speed_h = settings.look_speed_h.to_radians();
        let look_speed_v = settings.look_speed_v.to_radians();

        // Horizontal camera turn (yaw)
        if input.is_held(Control::LookLeft) || input.was_pressed(Control::LookLeft) {
            self.player_yaw = look_speed_h.mul_add(-delta, self.player_yaw);
        }
        if input.is_held(Control::LookRight) || input.was_pressed(Control::LookRight) {
            self.player_yaw = look_speed_h.mul_add(delta, self.player_yaw);
        }
        // Mouse yaw: `mouse_sensitivity` degrees per pixel. Pixel motion is
        // already frame-rate independent, so it is applied without `delta`.
        let mouse_yaw = (horizontal * settings.mouse_sensitivity).to_radians();
        self.player_yaw = (self.player_yaw + mouse_yaw).rem_euclid(TWO_PI);

        // Vertical camera look (pitch) with clamping to prevent camera
        // flipping. `invert_look` flips only the vertical direction; the
        // horizontal turn and every movement key are unaffected. Mouse motion
        // moves the pitch down for a downward motion, like LookDown, and
        // follows the inversion preference.
        let pitch_sign = if settings.invert_look { -1.0 } else { 1.0 };
        if input.is_held(Control::LookUp) || input.was_pressed(Control::LookUp) {
            self.player_pitch = (look_speed_v * pitch_sign).mul_add(delta, self.player_pitch);
        }
        if input.is_held(Control::LookDown) || input.was_pressed(Control::LookDown) {
            self.player_pitch = (look_speed_v * -pitch_sign).mul_add(delta, self.player_pitch);
        }
        let mouse_pitch = -(vertical * settings.mouse_sensitivity * pitch_sign).to_radians();
        self.player_pitch = (self.player_pitch + mouse_pitch).clamp(-MAX_PITCH, MAX_PITCH);
    }

    /// Hold to duck. Air duck/unduck preserve the hull top and world eye;
    /// ground transitions anchor feet. Expansion requires full-body clearance.
    fn update_crouch(&mut self, input: &InputState) {
        if self.player_shape.is_some() {
            return;
        }
        let requested = input.is_held(Control::Crouch) || input.was_pressed(Control::Crouch);
        if requested {
            if !self.grounded && !self.swimming {
                if self.stance == Stance::Standing {
                    self.set_feet_y(self.feet_y + PLAYER_HEIGHT - CROUCH_HEIGHT);
                    self.stance = Stance::Crouched;
                }
                self.duck_fraction = 1.0;
            } else {
                self.duck_fraction =
                    (self.duck_fraction + VERTICAL_SUBSTEP / CROUCH_TRANSITION_SECONDS).min(1.0);
                if self.duck_fraction >= 1.0 {
                    self.stance = Stance::Crouched;
                }
            }
        } else {
            if self.stance == Stance::Crouched {
                let feet = self.feet_y
                    - if !self.grounded && !self.swimming {
                        PLAYER_HEIGHT - CROUCH_HEIGHT
                    } else {
                        0.0
                    };
                if !self.body_fits_with_height(
                    Vec3::new(self.player_position.x, feet, self.player_position.z),
                    PLAYER_HEIGHT,
                ) {
                    return;
                }
                self.set_feet_y(feet);
                self.stance = Stance::Standing;
                if !self.grounded && !self.swimming {
                    self.duck_fraction = 0.0;
                }
            }
            self.duck_fraction =
                (self.duck_fraction - VERTICAL_SUBSTEP / portal_movement::UNDUCK_SECONDS).max(0.0);
        }
    }

    /// Latches one interaction press on the rising edge of the bound key.
    ///
    /// Unlike Jump and Crouch this performs no action itself: it records that a
    /// press happened this frame, and the frame loop consumes it with
    /// [`Game::take_interact_press`] once movement and the scene transforms for
    /// the frame are final.
    const fn update_interact(&mut self, input: &InputState) {
        let held = input.is_held(Control::Interact);
        let pressed = input.was_pressed(Control::Interact) || (held && !self.interact_latched);
        if !held {
            self.interact_latched = false;
        } else if pressed {
            self.interact_latched = true;
        }
        self.interact_pressed = pressed;
    }

    /// Consumes the frame's interaction press, if there was one.
    ///
    /// Exactly one caller per frame: the press is cleared so a target resolved
    /// on a later frame can never act on an old key edge.
    pub const fn take_interact_press(&mut self) -> bool {
        let pressed = self.interact_pressed;
        self.interact_pressed = false;
        pressed
    }

    /// The interactable instance the player is currently looking at, if any.
    ///
    /// Uses the actual eye position (stance-aware, so a crouched player aims
    /// from the crouched eye), each instance's authored reach, and the
    /// collision world as occluders: no target through a wall or behind a
    /// nearer obstruction. Noclip only permits a reachable light control.
    #[must_use]
    pub fn interaction_target(&self) -> Option<usize> {
        self.interaction_target_hit().map(|(index, _)| index)
    }

    pub(crate) fn interaction_target_hit(&self) -> Option<(usize, f32)> {
        self.interaction_target_from(self.player_position, self.view_direction())
            .filter(|(index, _)| {
                !self.noclip_enabled() || self.world.is_light_switch_interaction(*index)
            })
    }

    fn interaction_target_from(&self, eye: Vec3, view: Vec3) -> Option<(usize, f32)> {
        nearest_target_hit_indexed(
            eye,
            view,
            self.world.interactables().items(),
            &self.collision_index,
            &self.walls,
            self.world.door_colliders(),
        )
    }

    /// While carrying, E uses a reachable aimed door or carry-capable NPC.
    /// Other physical bodies and the ordinary wall/leaf checks still obstruct
    /// interaction; looking away deliberately selects safe set-down.
    pub(crate) fn carried_door_target(&self, body_distance: Option<f32>) -> Option<(usize, f32)> {
        let (index, distance) = self.interaction_target_hit()?;
        let item = self.interactables().get(index)?;
        if let Some(status) = self.world.door_status(&item.id) {
            if status.locked {
                return None;
            }
        } else if !item.id.starts_with("@elevator:")
            && !self
                .world
                .handle_of(&item.id)
                .is_some_and(|handle| self.world.components().carries.contains(handle))
        {
            return None;
        }
        body_distance
            .is_none_or(|body| body >= distance)
            .then_some((index, distance))
    }

    /// The spatial index over the collision walls, for the label-occlusion
    /// pass and other callers that already hold a `Game`.
    #[must_use]
    pub const fn collision_index(&self) -> &CollisionIndex {
        &self.collision_index
    }

    /// Replaces the wall set and rebuilds the index in one step.
    ///
    /// Use this when editing the collision world after construction to keep
    /// the index current.
    pub fn set_walls(&mut self, walls: Vec<WallAabb>) {
        let _work = crate::engine::perf::workload::span("game_walls", walls.len());
        self.walls = std::sync::Arc::new(walls);
        self.collision_index = CollisionIndex::build(&self.walls);
    }

    /// The current eye direction, matching the render camera.
    #[must_use]
    pub fn view_direction(&self) -> Vec3 {
        crate::engine::interact::view_direction(self.player_yaw, self.player_pitch)
    }

    /// Runs the interaction on the currently aimed-at instance, if any.
    ///
    /// The press becomes an `interact` event on the aimed entity; the entity's
    /// own bindings decide what it does. Returns `None` when nothing is in
    /// reach.
    pub fn dispatch_interaction(&mut self) -> Option<DispatchReport> {
        let target = self.interaction_target();
        self.dispatch_interaction_at(target)
    }

    pub(crate) fn interaction_prompt(&self, index: usize) -> Option<&str> {
        let item = self.interactables().get(index)?;
        (item.id.starts_with("@elevator:") || self.world.horde_reward_at(index).is_some())
            .then_some(item.prompt.as_str())
    }

    /// Runs optional authored guidance, applying reset through the same lifecycle
    /// as interactions and automatic callbacks.
    pub fn request_hint(&mut self) {
        if self.world.request_hint() {
            self.reset_to_spawn();
        }
    }

    /// Dispatches the native loop's already selected, occlusion-checked target.
    /// This keeps the action and hand affordance on the same world instance.
    pub fn dispatch_interaction_at(&mut self, target: Option<usize>) -> Option<DispatchReport> {
        let reachable = target.filter(|index| {
            !self.noclip_enabled() || self.world.is_light_switch_interaction(*index)
        });
        // A successful dispatch can move or replace the control under the ray.
        let contact = reachable.and_then(|index| self.interaction_gesture(index));
        let report = self
            .world
            .dispatch_interaction_from(reachable, Some(self.player_position))?;
        if report.player_reset {
            self.reset_to_spawn();
        } else if let Some(gesture) = contact.filter(|gesture| gesture.accepted(&report)) {
            self.gesture = Some(gesture);
        }
        Some(report)
    }

    /// Runs one ordered batch of map-authored actions through the dispatcher.
    ///
    /// `actor` is the aiming-table index of the acting instance, exactly as
    /// before the entity runtime landed: the world resolves it to the entity
    /// that owns that target. Authored map wiring goes through events and
    /// bindings. Developer tools can dispatch actions directly.
    pub fn dispatch_actions(
        &mut self,
        actions: &[ActionDef],
        actor: Option<usize>,
    ) -> DispatchReport {
        let handle = actor
            .and_then(|index| self.world.interactables().get(index))
            .and_then(|item| self.world.handle_of(&item.id));
        let report = self.world.dispatch_actions(actions, handle);
        if report.player_reset {
            self.reset_to_spawn();
        }
        report
    }

    /// Every switchable fixture's current state, in fixture order, for a
    /// renderer rebuild after a graphics change.
    #[must_use]
    pub fn light_states(&self) -> Vec<(usize, bool)> {
        self.world.light_states()
    }

    /// Drains the fixture switches whose state changed since the last call.
    pub fn take_light_toggles(&mut self) -> Vec<(usize, bool)> {
        self.world.take_light_toggles()
    }

    /// True when `index`'s floating label is currently shown.
    #[must_use]
    pub fn is_label_visible(&self, index: usize) -> bool {
        self.world.is_label_visible(index)
    }

    /// The interactable instances resident for this level.
    #[must_use]
    pub const fn interactables(&self) -> &Interactables {
        self.world.interactables()
    }

    /// Every door resident for this level, in authored order.
    #[must_use]
    pub const fn doors(&self) -> &crate::engine::door::Doors {
        self.world.doors()
    }

    /// The level's entity runtime.
    #[must_use]
    pub const fn entities(&self) -> &EntityWorld {
        &self.world
    }

    /// The level's entity runtime, mutably.
    pub const fn entities_mut(&mut self) -> &mut EntityWorld {
        &mut self.world
    }

    /// Enables or disables one authored water volume's sampling.
    ///
    /// The baked surface keeps drawing; a disabled volume simply stops
    /// answering the controller's water queries.
    pub fn set_water_enabled(&mut self, index: usize, enabled: bool) {
        let _ = self.water.set_enabled(index, enabled);
    }

    /// The door leaf colliders at the current angles.
    #[must_use]
    pub fn door_colliders(&self) -> &[DoorCollider] {
        self.world.door_colliders()
    }

    /// The number of authored trigger volumes.
    #[must_use]
    pub fn volume_count(&self) -> usize {
        self.world.components().volumes.len()
    }

    /// Advances every moving door by one frame and republishes its collider.
    fn update_doors(&mut self, unscaled_delta: f32) {
        self.step_mechanisms(unscaled_delta, false);
    }

    fn start_interaction_doors(&mut self) {
        if !self.replica_mechanisms && self.world.interaction_started_door() {
            self.step_mechanisms(self.sim_delta_seconds(), true);
        }
    }

    fn step_mechanisms(&mut self, unscaled_delta: f32, after_input: bool) {
        let delta = self.scale_world_delta(unscaled_delta);
        let feet = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );
        let ctx = WorldContext {
            player_walk_speed: self.configured_walk_speed,
            delta_seconds: delta,
            feet_from: feet,
            feet,
            eye: self.player_position,
            body_height: self.body_height(),
            body_half: self.body_half(),
            form_model: self.form_model.as_deref(),
            nav: self.navigation.as_ref(),
            walls: &self.walls,
            index: &self.collision_index,
            floor: &self.floor,
        };
        if after_input {
            self.world.start_interaction_doors(&ctx);
            return;
        }
        if !self.replica_mechanisms {
            let _ = self.world.update_doors(&ctx);
        }
        if !self.replica_mechanisms || self.guest_travel_lift.is_some() {
            self.world
                .update_elevators(&ctx, self.guest_travel_lift.as_deref());
        }
        if self.guest_travel_lift.as_deref().is_some_and(|id| {
            self.world
                .elevators()
                .iter()
                .any(|lift| lift.def.id == id && lift.settled())
        }) {
            self.guest_travel_lift = None;
        }
    }

    /// A linked-level guest receives host lift poses; its local lift state
    /// machine must not originate a second ride.
    pub(crate) const fn set_replica_mechanisms(&mut self, replica: bool) {
        self.replica_mechanisms = replica;
    }

    pub(crate) fn begin_guest_lift_travel(&mut self, lift: String) {
        self.guest_travel_lift = Some(lift);
    }

    pub(crate) fn guest_travel_lift(&self) -> Option<&str> {
        self.guest_travel_lift.as_deref()
    }

    pub(crate) fn release_replica_lifts(&mut self) {
        self.world
            .release_replica_lifts(self.guest_travel_lift.as_deref());
    }

    fn transfer_local_elevator(
        &mut self,
        departure: &crate::engine::elevator::LocalDeparture,
        rider_can_transfer: bool,
    ) {
        let Some(source) = self
            .world
            .elevators()
            .iter()
            .find(|elevator| elevator.matches_local_departure(departure))
        else {
            return;
        };
        let rider_feet = Vec3::new(self.player_position.x, self.feet_y, self.player_position.z);
        let margin = if departure.landing.is_some() {
            0.0
        } else {
            0.25
        };
        if !rider_can_transfer || !source.contains(rider_feet, margin) {
            self.world
                .finish_local_elevator_departure(&departure.source, None);
            return;
        }
        let pose = self
            .world
            .elevators()
            .iter()
            .find(|e| e.def.id == departure.arrival)
            .filter(|target| {
                target.settled() || (departure.landing.is_some() && source.def.id == target.def.id)
            })
            .and_then(|target| {
                let target_y = match departure.landing {
                    Some(index) => {
                        target
                            .def
                            .stops
                            .get(index)
                            .filter(|stop| stop.is_landing())?
                            .y
                    }
                    None => target.y,
                };
                let local = source.def.local(rider_feet);
                Some((
                    target
                        .def
                        .point(local.x, target_y + local.y - source.y, local.z),
                    self.player_yaw
                        - (target.def.rotation_degrees - source.def.rotation_degrees).to_radians(),
                    elevator_transport::LocalTrip {
                        target_id: departure.arrival.clone(),
                        source: departure.source.clone(),
                        target: if departure.landing.is_some() {
                            Some(target.recovery_checkpoint())
                        } else {
                            target.checkpoint().ok()
                        },
                        from: crate::engine::elevator::CabinFrame::from_elevator(source),
                        to: crate::engine::elevator::CabinFrame {
                            origin: target.def.point(0.0, target_y, 0.0),
                            rotation_degrees: target.def.rotation_degrees,
                        },
                        eye: self.player_position,
                        feet_y: self.feet_y,
                        yaw: self.player_yaw,
                        floor_y: self.player_floor_y,
                    },
                ))
            });
        if let Some((feet, yaw, trip)) = pose
            && self.body_fits_for(feet, self.body_height(), self.body_half())
        {
            self.local_elevator_trip = Some(trip);
            self.world.finish_local_elevator_departure_at(
                &departure.source,
                Some(&departure.arrival),
                departure.landing,
            );
            self.player_position.x = feet.x;
            self.player_position.z = feet.z;
            self.player_yaw = yaw;
            self.set_feet_y(feet.y);
            self.player_floor_y = feet.y;
            self.vertical_velocity = 0.0;
            self.grounded = true;
            self.refresh_ground_support();
            self.reseed_trigger_inside();
        } else {
            self.world
                .finish_local_elevator_departure(&departure.source, None);
            crate::engine::logging::warn(
                "Elevator destination is busy or obstructed; departure reopened",
            );
        }
    }

    /// The collision world's boxes, for presentation-side occlusion tests.
    #[must_use]
    pub fn walls(&self) -> &[WallAabb] {
        &self.walls
    }

    /// Toggles the requested stance.
    ///
    /// The target stance owns the collision body immediately: crouching
    /// shrinks the body on the press frame (always safe), and standing is
    /// refused (and the player remains crouched) when the standing head would
    /// meet a ceiling, a frame or a prop underside at the current feet. The
    /// animated eye offset eases toward the new target afterwards (see
    /// `Game::advance_eye_offset`); nothing moves here.
    /// The lowest overhead limit above `feet`: the room ceiling or a box
    /// underside (a door header, a window frame, a prop), whichever is lower.
    fn head_limit(&self, feet: f32) -> Option<f32> {
        self.head_limit_at(self.player_position.x, self.player_position.z, feet)
    }

    /// Samples overhead clearance at a candidate before committing a step.
    fn head_limit_at(&self, x: f32, z: f32, feet: f32) -> Option<f32> {
        self.head_limit_for(x, z, feet, self.body_half())
    }

    fn head_limit_for(&self, x: f32, z: f32, feet: f32, half: f32) -> Option<f32> {
        let ceiling = self
            .ceiling
            .ceiling_above_hull(x, z, half - CONTACT_EPS, feet);
        // A tangent side wall is contact, not an overhead obstruction.
        let point = Vec2::new(x, z);
        let mut underside: Option<f32> = None;
        self.collision_index.for_each_disc(
            x,
            z,
            half * std::f32::consts::SQRT_2,
            &self.walls,
            |wall| {
                if wall.min_y > feet + CONTACT_EPS
                    && crate::engine::collision::square_overlaps_wall(
                        point,
                        half - CONTACT_EPS,
                        wall,
                    )
                {
                    underside = Some(underside.map_or(wall.min_y, |height| height.min(wall.min_y)));
                }
            },
        );
        let door_underside = self
            .world
            .door_colliders()
            .iter()
            .filter(|door| {
                door.hinge_y > feet + CONTACT_EPS
                    && crate::engine::collision::square_overlaps_door(
                        point,
                        half - CONTACT_EPS,
                        door,
                    )
            })
            .map(|door| door.hinge_y)
            .min_by(f32::total_cmp);
        // Keep the established ladder clearance reference during attachment.
        // Swimming uses the same physical feet/head clearance as walking.
        let floor_reference = if self.climbing.is_some() {
            feet.max(self.player_position.y)
        } else {
            feet
        };
        let floor_underside = self.floor.lowest_room_underside_hull(
            Vec2::new(x, z),
            half - CONTACT_EPS,
            floor_reference,
        );
        [ceiling, underside, door_underside, floor_underside]
            .into_iter()
            .flatten()
            .min_by(f32::total_cmp)
    }

    /// True when a body of `height` whose feet stand at `feet` fits under the
    /// local ceiling and overhead boxes.
    fn head_clear_for(&self, feet: f32, height: f32) -> bool {
        self.head_limit(feet)
            .is_none_or(|limit| limit >= feet + height - CONTACT_EPS)
    }

    /// The highest support at `(x, z)` at or below `max_top`: the rendered
    /// floor or a solid prop/architecture top. Worlds with no floor data retain
    /// the legacy Y=0 plane; authored worlds have no off-room support.
    ///
    /// Landing resolves against the *rendered* floor (`height_at`), not the
    /// staircase pitch line: a falling player lands on the tread underfoot.
    /// The pitch line is a grounded walking surface, applied only while the
    /// player is actually walking, so an airborne player is never pulled up
    /// onto a staircase.
    ///
    /// Landing never uses the walking step allowance: a top above the start
    /// feet would pull the player up through a solid rather than catch a fall.
    fn support_at(&self, x: f32, z: f32, max_top: f32) -> Option<f32> {
        // A floor above the reference is not a support: the feet would be
        // snapping *up* through it.
        let floor = self
            .floor
            .hull_support(
                Vec2::new(x, z),
                self.body_half() - CONTACT_EPS,
                max_top + CONTACT_EPS,
            )
            .map(|support| support.0);
        let ceiling_top = self.ceiling.surface_below_hull(
            Vec2::new(x, z),
            self.body_half() - CONTACT_EPS,
            max_top + CONTACT_EPS,
        );
        let support_floor = match (floor, ceiling_top) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        // The shared top query includes the walking allowance. Landing must
        // only select a surface actually crossed by the descending feet.
        let mut top = player_support_top(
            &self.collision_index,
            Vec2::new(x, z),
            self.body_half() - CONTACT_EPS,
            max_top + CONTACT_EPS,
            max_top + CONTACT_EPS,
            &self.walls,
        );
        for door in self.world.door_colliders() {
            let height = door.hinge_y + door.height;
            if height <= max_top + CONTACT_EPS
                && door.overlaps_disc(x, z, self.body_half() - CONTACT_EPS)
            {
                top = Some(top.map_or(height, |current| current.max(height)));
            }
        }
        match (support_floor, top) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => {
                if self.floor.is_empty() && max_top >= -STEP_EPS {
                    Some(0.0)
                } else {
                    None
                }
            }
        }
    }

    /// The walking support at `(x, z)` relative to the surface currently
    /// underfoot: the rendered walkable floor or a solid prop/architecture
    /// top, whichever is higher, within the walking step allowance.
    ///
    /// A support above `current_surface + PLAYER_STEP_HEIGHT + STEP_EPS` is out
    /// of reach and returns `None` (the caller refuses the step: a cliff, a
    /// wall or a table side). Anything at or below is returned; one more than
    /// a step below `current_surface` is marked `dropped`, which switches the
    /// remaining sweep to airborne collision. Outside every room with no solid
    /// top underfoot the query returns `None` (no
    /// invisible world floor appears under a walking player).
    ///
    /// The returned surface is the *walking* surface: on a staircase it is the
    /// pitch line through the nosings, everywhere else the rendered surface.
    /// A solid top always wins when it is higher, so a player on a table walks
    /// on the table, never on the room floor beneath it.
    fn walking_support_at(&self, x: f32, z: f32, current_surface: f32) -> Option<WalkSupport> {
        self.walking_support_for(x, z, current_surface, self.body_half())
    }

    fn walking_support_for(
        &self,
        x: f32,
        z: f32,
        current_surface: f32,
        half: f32,
    ) -> Option<WalkSupport> {
        let floor_ceiling = current_surface + PLAYER_STEP_HEIGHT + STEP_EPS;
        let floor = self.floor.walking_hull_support_with_belt(
            Vec2::new(x, z),
            half - CONTACT_EPS,
            floor_ceiling,
        );
        let ceiling_top =
            self.ceiling
                .surface_below_hull(Vec2::new(x, z), half - CONTACT_EPS, floor_ceiling);
        let top = player_support_top(
            &self.collision_index,
            Vec2::new(x, z),
            half - CONTACT_EPS,
            floor_ceiling,
            current_surface + CONTACT_EPS,
            &self.walls,
        );
        let cabin = crate::engine::elevator::cabin_support(
            self.world.elevators(),
            Vec2::new(x, z),
            floor_ceiling,
        );
        let solid_support = [ceiling_top, top, cabin]
            .into_iter()
            .flatten()
            .max_by(f32::total_cmp);
        let (surface_y, escalator) = match (floor, solid_support) {
            (Some((floor_y, _)), Some(solid_y)) if solid_y > floor_y => (solid_y, None),
            (Some(floor_support), _) => floor_support,
            (None, Some(solid_y)) => (solid_y, None),
            (None, None) => return None,
        };
        Some(WalkSupport {
            surface_y,
            escalator,
            dropped: surface_y < current_surface - PLAYER_STEP_HEIGHT - STEP_EPS,
        })
    }

    /// Moves the player horizontally with the sub-stepped collision rule of the
    /// given mode, updating `player_floor_y` and (while walking) the feet line.
    ///
    /// Walking keeps the historical step rule for *rises*: a rise larger than
    /// [`PLAYER_STEP_HEIGHT`] is refused, so a cliff, a wall and a tall
    /// obstacle stay impassable. A *drop* of any size is walked off instead of
    /// refused: the player crosses the boundary, loses support and falls from
    /// the ledge. Rises and drops reason about the highest support under the
    /// candidate — the rendered floor or a solid prop top — so walking on a
    /// table stays on the table and stepping off its edge is a real fall. The
    /// height applied while still supported is the walking surface: identical
    /// to the rendered floor on ramps, regions and room floors, but the line
    /// through a staircase's nosings rather than the individual treads.
    ///
    /// The step rule runs *per sub-step* (each at most half a player radius,
    /// 0.2 m): at the loader's maximum ramp slope a sub-step rises at most
    /// 0.4 m, and the loader bounds a staircase's riser by `PLAYER_STEP_HEIGHT`
    /// and its tread by `MIN_STAIR_TREAD_M`, so every legal slope and flight is
    /// climbable at any frame rate.
    fn move_horizontal(&mut self, move_dir: Vec3, speed: f32, delta: f32, mode: HorizontalMode) {
        // Bound spatial segments independently of render timing; every segment
        // still performs a continuous hull cast before accepting a contact.
        let total_delta = Vec3::from_array(
            move_dir
                .normalize()
                .to_array()
                .map(|component| component * speed * delta),
        );
        let total_dist = total_delta.length();
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] requested displacement={total_delta:?} mode={mode:?} feet={} velocity_y={}",
                self.feet_y, self.vertical_velocity
            ));
        }
        let max_step = self.body_half() * 0.5;
        let (steps, step_count) = horizontal_step_counts(total_dist, max_step);
        let step_delta = Vec3::from_array(
            total_delta
                .to_array()
                .map(|component| component / step_count),
        );
        let previous = Vec2::new(self.player_position.x, self.player_position.z);
        let mut current_pos = previous;
        let mut current_floor = self.player_floor_y;
        let mut lost_support = false;
        // The airborne wall band follows the live foot height, which does not
        // change during a horizontal sweep: vertical motion runs after it.
        let mut live_feet = self.feet_y;
        let mut sweep_mode = mode;
        // The swimmer's leading edge is what touches a raised rim before the
        // body can cross it; the pressed-exit probe follows this direction.
        let step_dir = Vec2::new(step_delta.x, step_delta.z);

        for step in 0..steps {
            let foot_y = match sweep_mode {
                HorizontalMode::Walk => current_floor,
                HorizontalMode::Airborne | HorizontalMode::Swim { surface_y: _ } => live_feet,
            };
            if let Some(surface_y) = self.waterline_for_exit(sweep_mode, current_pos, live_feet) {
                self.note_pressed_water_exit(current_pos, step_dir, surface_y);
            }
            let raw = Vec2::new(current_pos.x + step_delta.x, current_pos.y + step_delta.z);
            let (trace, candidate, step_up) =
                self.horizontal_step_candidate(current_pos, raw, foot_y, sweep_mode);
            if let Some(step_y) = step_up {
                current_floor = step_y;
                live_feet = step_y;
            }
            // A depenetration deeper than the body radius is a teleport (the
            // centre was inside a box, or several boxes pushed at once): refuse
            // the step instead of snapping the player across the opening.
            if candidate.distance(raw) > self.body_half() + CONTACT_EPS {
                break;
            }
            let outcome = match sweep_mode {
                HorizontalMode::Walk => self.walk_step(current_floor, current_pos, candidate),
                HorizontalMode::Airborne => self.airborne_step(candidate, live_feet),
                HorizontalMode::Swim { surface_y } => self.swim_step(candidate, surface_y),
            };
            let prior_xz = current_pos;
            let prior_feet = live_feet;
            match outcome {
                StepOutcome::Accepted { floor, dropped } => {
                    current_pos = candidate;
                    if sweep_mode == HorizontalMode::Walk {
                        if dropped {
                            lost_support = true;
                            live_feet = current_floor;
                            sweep_mode = HorizontalMode::Airborne;
                        } else {
                            live_feet = floor;
                        }
                    }
                    current_floor = floor;
                }
                StepOutcome::Refused => break,
                StepOutcome::Void => {
                    current_pos = candidate;
                    if sweep_mode == HorizontalMode::Walk {
                        lost_support = true;
                        live_feet = current_floor;
                        sweep_mode = HorizontalMode::Airborne;
                    }
                }
            }
            self.record_horizontal_trigger_step(
                &trace,
                step_up,
                Vec3::new(prior_xz.x, prior_feet, prior_xz.y),
                Vec3::new(current_pos.x, live_feet, current_pos.y),
                (step, step_count),
            );
        }
        self.player_floor_y = current_floor;
        self.player_position.x = current_pos.x;
        self.player_position.z = current_pos.y;
        if matches!(mode, HorizontalMode::Walk) {
            if lost_support {
                // The feet left the floor this frame: fall from the ledge at
                // the eye line they had, never snap down to the floor below.
                self.grounded = false;
                self.vertical_velocity = 0.0;
                self.vertical_accumulator = 0.0;
                self.set_feet_y(live_feet);
            } else {
                // Maintain the grounded line regardless of pitch: the feet
                // stand on the walking surface and the eye follows.
                self.set_feet_y(self.player_floor_y);
            }
        }
    }

    fn record_horizontal_trigger_step(
        &mut self,
        trace: &crate::engine::collision::PlayerHullSweep,
        step_up: Option<f32>,
        from: Vec3,
        to: Vec3,
        (step, count): (usize, f32),
    ) {
        let offset = f64::from(u32::try_from(step).unwrap_or_default());
        let at = |fraction| (offset + f64::from(fraction)) / f64::from(count);
        if let Some(step_y) = step_up {
            self.trigger_trace
                .point(Vec3::new(from.x, step_y, from.z), at(0.0));
        } else if Vec2::new(to.x, to.z) == trace.end() {
            for &(position, fraction) in trace.contact_positions() {
                self.trigger_trace
                    .point(Vec3::new(position.x, from.y, position.y), at(fraction));
            }
            self.trigger_trace.point(to, at(trace.end_fraction()));
        }
        self.trigger_trace.point(to, at(1.0));
    }

    /// Swimming and deep wading can discover a real rim contact.
    fn waterline_for_exit(&self, mode: HorizontalMode, position: Vec2, feet: f32) -> Option<f32> {
        match mode {
            HorizontalMode::Swim { surface_y } => Some(surface_y),
            HorizontalMode::Walk => self
                .water
                .sample(position.x, position.y, feet)
                .filter(|water| water.swimming && water.surface_y - feet > WADE_DEPTH)
                .map(|water| water.surface_y),
            HorizontalMode::Airborne => None,
        }
    }

    fn horizontal_step_candidate(
        &self,
        from: Vec2,
        to: Vec2,
        feet: f32,
        mode: HorizontalMode,
    ) -> (crate::engine::collision::PlayerHullSweep, Vec2, Option<f32>) {
        let trace = self.resolve_horizontal_contact(from, to, feet, mode);
        let end = trace.end();
        let step_up = (mode == HorizontalMode::Walk
            && end.distance_squared(to) > 1.0e-10
            && to.distance_squared(from) > end.distance_squared(from) + 1.0e-10)
            .then(|| self.solid_step_height(from, to, feet))
            .flatten();
        let candidate = if step_up.is_some() {
            to
        } else if matches!(mode, HorizontalMode::Swim { surface_y: _ }) {
            // Keep near-plane clearance while changing stance at a rim.
            self.clear_swim_camera(end)
        } else {
            end
        };
        (trace, candidate, step_up)
    }

    /// Every mode sweeps the upright body at its physical feet.
    fn resolve_horizontal_contact(
        &self,
        from: Vec2,
        to: Vec2,
        foot_y: f32,
        mode: HorizontalMode,
    ) -> crate::engine::collision::PlayerHullSweep {
        let mut height = if matches!(mode, HorizontalMode::Swim { surface_y: _ }) {
            // A crouch switches the body immediately while the eye eases;
            // retain camera clearance until that animation completes.
            self.body_height()
                .max(self.eye_offset() + WATER_EXIT_EYE_CLEARANCE_M)
        } else {
            self.body_height()
        };
        if let HorizontalMode::Swim { surface_y } = mode
            && let Some(support) = self.pressed_exit_support
            && self.water_support_reachable(support, surface_y)
            && (self.player_position.y >= surface_y - EXIT_EYE_MARGIN
                || support <= surface_y + STEP_EPS)
        {
            // Keep the whole disc outside the exit edge while pulling up.
            // Otherwise a head below a raised floor can slip underneath its
            // lip, where the underside correctly prevents further ascent.
            height = height.max(2.0_f32.mul_add(CONTACT_EPS, support - foot_y));
        }
        crate::engine::collision::sweep_player_hull_path(
            &self.horizontal_world(),
            (from, to),
            (foot_y, height, self.body_half()),
            mode == HorizontalMode::Walk,
            self.world.player_barriers(),
        )
    }

    fn horizontal_world(&self) -> crate::engine::collision::HorizontalWorld<'_> {
        crate::engine::collision::HorizontalWorld {
            index: &self.collision_index,
            walls: &self.walls,
            doors: self.world.door_colliders(),
            ceiling: &self.ceiling,
            floor: &self.floor,
            debug: self.movement_debug,
        }
    }

    /// Separate placement recovery, used only at spawn/reset. Ordinary
    /// movement never searches for a distant escape position. Candidates are
    /// actual solid faces and the closest fully clear one wins deterministically.
    /// Recovery is capped at two standing heights (3.6 m), even for corrupt
    /// placements; a deeply enclosed spawn cannot become an unbounded teleport.
    fn recover_spawn_overlap(&mut self) {
        let origin = Vec3::new(self.player_position.x, self.feet_y, self.player_position.z);
        if self.body_fits_at(origin) {
            return;
        }
        let mut candidates = Vec::new();
        let horizontal = crate::engine::collision::resolve_airborne_player_collision_with_doors(
            &self.collision_index,
            (Vec2::new(origin.x, origin.z), Vec2::new(origin.x, origin.z)),
            self.body_half(),
            origin.y,
            self.body_height(),
            &self.walls,
            self.world.door_colliders(),
        );
        candidates.push(Vec3::new(horizontal.x, origin.y, horizontal.y));
        for door in self.world.door_colliders() {
            if door.overlaps_body_y(origin.y, self.body_height())
                && let Some((x, z)) =
                    door.depenetrate(origin.x, origin.z, self.body_half() + CONTACT_EPS)
            {
                candidates.push(Vec3::new(x, origin.y, z));
            }
        }
        let plan = Vec2::new(origin.x, origin.z);
        for wall in self.walls.iter() {
            if wall.max_y <= origin.y + CONTACT_EPS
                || wall.min_y >= origin.y + self.body_height() - CONTACT_EPS
                || !crate::engine::collision::square_overlaps_wall(
                    plan,
                    self.body_half() - CONTACT_EPS,
                    wall,
                )
            {
                continue;
            }
            wall.square_exits(plan, self.body_half() + CONTACT_EPS, |point| {
                candidates.push(Vec3::new(point.x, origin.y, point.y));
            });
            candidates.push(Vec3::new(origin.x, wall.max_y + CONTACT_EPS, origin.z));
            candidates.push(Vec3::new(
                origin.x,
                wall.min_y - self.body_height() - CONTACT_EPS,
                origin.z,
            ));
        }
        self.spawn_surface_candidates(origin, &mut candidates);
        let limit = PLAYER_HEIGHT * 2.0;
        let recovered = candidates
            .into_iter()
            .filter(|candidate| {
                candidate.distance_squared(origin) <= limit * limit && self.body_fits_at(*candidate)
            })
            .min_by(|a, b| {
                a.distance_squared(origin)
                    .total_cmp(&b.distance_squared(origin))
            });
        if let Some(position) = recovered {
            if self.movement_debug {
                crate::engine::logging::warn(format_args!(
                    "[movement] spawn_recovery initial={origin:?} final={position:?} maximum={limit}"
                ));
            }
            self.player_position.x = position.x;
            self.player_position.z = position.z;
            self.set_feet_y(position.y);
        } else {
            crate::engine::logging::warn_once(
                "movement_invalid_spawn",
                "[movement] no clear spawn recovery within 3.6 m; correct the level spawn",
            );
        }
    }

    /// Vertical escape candidates belong only to explicit spawn recovery.
    fn spawn_surface_candidates(&self, origin: Vec3, candidates: &mut Vec<Vec3>) {
        if let Some(floor) = self
            .floor
            .hull_support(
                Vec2::new(origin.x, origin.z),
                self.body_half() - CONTACT_EPS,
                origin.y + self.body_height(),
            )
            .map(|support| support.0)
        {
            candidates.push(Vec3::new(origin.x, floor, origin.z));
        }
        if let Some(ceiling) = self.head_limit(origin.y) {
            candidates.push(Vec3::new(
                origin.x,
                ceiling - self.body_height() - CONTACT_EPS,
                origin.z,
            ));
        }
        self.ceiling.for_each_hull_contact(
            Vec2::new(origin.x, origin.z),
            self.body_half() - CONTACT_EPS,
            origin.y,
            self.body_height(),
            |[low, high]| {
                candidates.push(Vec3::new(origin.x, high + CONTACT_EPS, origin.z));
                candidates.push(Vec3::new(
                    origin.x,
                    low - self.body_height() - CONTACT_EPS,
                    origin.z,
                ));
            },
        );
    }

    fn body_fits_at(&self, feet: Vec3) -> bool {
        self.body_fits_with_height(feet, self.body_height())
    }

    fn body_fits_with_height(&self, feet: Vec3, height: f32) -> bool {
        self.body_fits_for(feet, height, self.body_half())
    }

    fn body_fits_for(&self, feet: Vec3, height: f32, half: f32) -> bool {
        let mut clear = !self.world.player_barriers().iter().any(|wall| {
            wall.max_y > feet.y + CONTACT_EPS
                && wall.min_y < feet.y + height - CONTACT_EPS
                && crate::engine::collision::square_overlaps_wall(
                    Vec2::new(feet.x, feet.z),
                    half - CONTACT_EPS,
                    wall,
                )
        });
        self.ceiling.for_each_hull_contact(
            Vec2::new(feet.x, feet.z),
            half - CONTACT_EPS,
            feet.y,
            height,
            |_| clear = false,
        );
        self.collision_index.for_each_disc(
            feet.x,
            feet.z,
            half * std::f32::consts::SQRT_2,
            &self.walls,
            |wall| {
                if wall.max_y > feet.y + CONTACT_EPS
                    && wall.min_y < feet.y + height - CONTACT_EPS
                    && crate::engine::collision::square_overlaps_wall(
                        Vec2::new(feet.x, feet.z),
                        half - CONTACT_EPS,
                        wall,
                    )
                {
                    clear = false;
                }
            },
        );
        clear
            && !self.world.door_colliders().iter().any(|door| {
                door.overlaps_body_y(feet.y, height)
                    && crate::engine::collision::square_overlaps_door(
                        Vec2::new(feet.x, feet.z),
                        half - CONTACT_EPS,
                        door,
                    )
            })
            && self
                .head_limit_for(feet.x, feet.z, feet.y, half)
                .is_none_or(|ceiling| ceiling >= feet.y + height - CONTACT_EPS)
            && self
                .floor
                .hull_support(
                    Vec2::new(feet.x, feet.z),
                    half - CONTACT_EPS,
                    feet.y + height - CONTACT_EPS,
                )
                .is_none_or(|floor| floor.0 <= feet.y + CONTACT_EPS)
    }

    /// A grounded step is an up/forward clearance test, never airborne
    /// depenetration. The upward path and destination must both fit, and all
    /// intersected solids must remain within the documented maximum height.
    fn solid_step_height(&self, from: Vec2, to: Vec2, feet: f32) -> Option<f32> {
        let mut top: Option<f32> = None;
        let mut too_tall = false;
        self.collision_index.for_each_disc(
            to.x,
            to.y,
            self.body_half() * std::f32::consts::SQRT_2,
            &self.walls,
            |wall| {
                if !crate::engine::collision::square_overlaps_wall(to, self.body_half(), wall)
                    || wall.max_y <= feet + CONTACT_EPS
                    || wall.min_y >= feet + self.body_height() - CONTACT_EPS
                {
                    return;
                }
                too_tall |= wall.max_y > feet + PLAYER_STEP_HEIGHT + STEP_EPS;
                top = Some(top.map_or(wall.max_y, |height| height.max(wall.max_y)));
            },
        );
        let accepted_top = top.filter(|_| !too_tall);
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] step_attempt from={from:?} to={to:?} feet={feet} maximum={PLAYER_STEP_HEIGHT} top={accepted_top:?} rejected_tall={too_tall}"
            ));
        }
        let step_top = accepted_top?;
        if [from, to].into_iter().any(|point| {
            self.head_limit_at(point.x, point.y, feet)
                .is_some_and(|limit| limit < step_top + self.body_height() - CONTACT_EPS)
        }) {
            if self.movement_debug {
                crate::engine::logging::warn("[movement] step_rejected reason=head_clearance");
            }
            return None;
        }
        let resolved = crate::engine::collision::sweep_player_hull_path(
            &self.horizontal_world(),
            (from, to),
            (step_top, self.body_height(), self.body_half()),
            false,
            self.world.player_barriers(),
        )
        .end();
        let accepted = resolved.distance_squared(to) <= 1e-10;
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] step_result accepted={accepted} top={step_top} resolved={resolved:?}"
            ));
        }
        accepted.then_some(step_top)
    }

    /// Resolves one walking sub-step through [`Self::walking_support_at`]:
    /// rises stay bounded by the step rule (a floor, a prop top or a wall
    /// within one walkable step is stepped onto), a drop of any size is
    /// accepted and reported as lost support. Unsupported space is crossable
    /// and starts a fall from the last supported height.
    fn walk_step(&self, current_surface: f32, previous: Vec2, candidate: Vec2) -> StepOutcome {
        match self.walking_support_at(candidate.x, candidate.y, current_surface) {
            Some(support)
                if !support.dropped
                    && self
                        .head_limit_at(candidate.x, candidate.y, support.surface_y)
                        .is_some_and(|limit| {
                            limit < support.surface_y + self.body_height() - CONTACT_EPS
                        }) =>
            {
                StepOutcome::Refused
            }
            Some(support) => {
                // A stair's pitch line can sit above its real tread. At the
                // foot, compare the drop against that tread, otherwise a legal
                // maximum-height riser plus one pitch sample starts a fall.
                // Only use it when the feet follow the walking surface: a prop
                // above the floor must still lose support at its own edge.
                let point = Vec2::new(previous.x, previous.y);
                let half = self.body_half() - CONTACT_EPS;
                let dropped = support.dropped
                    && !self
                        .floor
                        .walking_hull_support(point, half, current_surface + STEP_EPS)
                        .filter(|(height, _)| (*height - current_surface).abs() <= STEP_EPS)
                        .and_then(|_| {
                            self.floor
                                .hull_support(point, half, current_surface + STEP_EPS)
                        })
                        .is_some_and(|(height, _)| {
                            support.surface_y >= height - PLAYER_STEP_HEIGHT - STEP_EPS
                        });
                StepOutcome::Accepted {
                    floor: support.surface_y,
                    dropped,
                }
            }
            None if self.floor.height_at(candidate.x, candidate.y).is_some() => {
                StepOutcome::Refused
            }
            None => StepOutcome::Void,
        }
    }

    /// Resolves one airborne sub-step: a floor above the live feet refuses the
    /// step, the void and any lower floor are crossed.
    fn airborne_step(&self, candidate: Vec2, live_feet: f32) -> StepOutcome {
        if self
            .floor
            .height_below(
                candidate.x,
                candidate.y,
                live_feet + self.body_height() - CONTACT_EPS,
            )
            .is_some_and(|top| top > live_feet + CONTACT_EPS)
        {
            return StepOutcome::Refused;
        }
        match self
            .floor
            .height_below(candidate.x, candidate.y, live_feet + CONTACT_EPS)
        {
            Some(y) if y <= live_feet + STEP_EPS => StepOutcome::Accepted {
                floor: self
                    .floor
                    .walk_height_below(candidate.x, candidate.y, live_feet + CONTACT_EPS)
                    .unwrap_or(y),
                dropped: false,
            },
            Some(_) => StepOutcome::Refused,
            None => StepOutcome::Void,
        }
    }

    /// Resolves one swimming sub-step: any real walkable floor at or below the
    /// surface is reachable, and while the eye is near the surface a floor up
    /// to [`WATER_EXIT_STEP_M`] above it is too — that is the bounded step-up
    /// onto a pool deck. A higher floor is a ledge the swimmer cannot cross,
    /// the allowance never applies deep underwater, and the void is open water.
    ///
    /// Only the walkable floor is considered: a solid prop or wall is never a
    /// water exit, and the wall pass (which real solids always block) is what
    /// keeps a barrier at the water's edge solid.
    fn swim_step(&self, candidate: Vec2, surface_y: f32) -> StepOutcome {
        let ceiling = if self.player_position.y >= surface_y - EXIT_EYE_MARGIN {
            surface_y + WATER_EXIT_STEP_M
        } else {
            surface_y
        };
        match self.floor.walk_height_at(candidate.x, candidate.y) {
            Some(y) if y <= ceiling + STEP_EPS && y <= self.feet_y + CONTACT_EPS => {
                StepOutcome::Accepted {
                    floor: y,
                    dropped: false,
                }
            }
            Some(_) => StepOutcome::Refused,
            None => StepOutcome::Void,
        }
    }

    /// Records a raised water exit the swimmer is pressing into this step.
    ///
    /// The body is what touches a rim before the centre can cross it: the
    /// probe follows the leading edge and also each rim the disc is actually
    /// against (a diagonal approach into a corner touches two rims without the
    /// leading edge reaching either). A candidate floor is only an exit when
    /// the point itself is free space — a wall standing on a floor is a
    /// barrier, never a climbable pool edge. The record is only set while the
    /// movement points into that edge. Parallel travel and side-current
    /// pressure cannot claim a ledge in the player's forward direction.
    /// The physical band retains diagonal corner contacts.
    fn note_pressed_water_exit(&mut self, position: Vec2, step_dir: Vec2, surface_y: f32) {
        // The indexed disc query collects the rim contact points; the exit
        // floor validation runs afterwards, because validating a floor asks
        // the index for the stance's head clearance and an index query is not
        // re-entrant (its scratch borrow is held across the visitor). The
        // candidate list is one leading probe plus the rims the disc touches,
        // so the buffer stays tiny.
        let mut probes = std::mem::take(&mut self.water_exit_probes);
        probes.clear();
        if step_dir.length_squared() > 0.0 {
            let probe_dir = step_dir.normalize();
            probes.push(Vec2::new(
                probe_dir.x.mul_add(EXIT_PRESS_PROBE_M, position.x),
                probe_dir.y.mul_add(EXIT_PRESS_PROBE_M, position.y),
            ));
        }
        let feet = self.feet_y;
        let head = feet + self.body_height();
        self.collision_index.for_each_disc(
            position.x,
            position.y,
            EXIT_PRESS_PROBE_M,
            &self.walls,
            |wall| {
                if wall.min_y >= head + EXIT_PRESS_MARGIN_M - CONTACT_EPS
                    || wall.max_y <= feet - EXIT_PRESS_MARGIN_M + CONTACT_EPS
                {
                    return;
                }
                if !wall.overlaps_disc(position.x, position.y, EXIT_PRESS_PROBE_M) {
                    return;
                }
                let closest = wall.closest_point(position);
                let dx = closest.x - position.x;
                let dz = closest.y - position.y;
                let length = dx.hypot(dz);
                // A near-tangent corner of a segmented bank is side contact.
                // The approach cone still admits ordinary diagonal exits.
                if length <= CONTACT_EPS
                    || dx.mul_add(step_dir.x, dz * step_dir.y) <= 0.6 * length * step_dir.length()
                {
                    return;
                }
                probes.push(Vec2::new(
                    (dx / length).mul_add(EXIT_PRESS_PROBE_M, position.x),
                    (dz / length).mul_add(EXIT_PRESS_PROBE_M, position.y),
                ));
            },
        );
        let mut best: Option<f32> = None;
        for probe in &probes {
            if let Some(floor) = self.exit_probe_floor(*probe, surface_y) {
                best = Some(best.map_or(floor, |current| current.max(floor)));
            }
        }
        if let Some(floor) = best {
            self.pressed_exit_support = Some(floor);
        }
        self.water_exit_probes = probes;
    }

    /// The standable exit floor at `probe`, if the point is free space.
    ///
    /// The walkable floor under a wall is not an exit: the point must not be
    /// inside a wall or solid prop that would block a body standing on the
    /// candidate floor. This is what keeps a pool wall from ever being pulled
    /// up as if it were a deck edge.
    fn exit_probe_floor(&self, probe: Vec2, surface_y: f32) -> Option<f32> {
        let floor = self.floor.walk_height_at(probe.x, probe.y)?;
        if !floor.is_finite() || !self.water_support_reachable(floor, surface_y) {
            return None;
        }
        let body_height = self.body_height();
        let solid = self.walls.iter().any(|wall| {
            wall.overlaps_disc(probe.x, probe.y, CONTACT_EPS)
                && (wall.blocks_body(floor, body_height)
                    || (wall.step_up <= 0.0
                        && wall.max_y >= floor - CONTACT_EPS
                        && wall.min_y < floor + body_height))
        });
        if solid {
            return None;
        }
        let door = self.world.door_colliders().iter().any(|door| {
            door.overlaps_disc(probe.x, probe.y, CONTACT_EPS)
                && door.hinge_y + CONTACT_EPS < floor + body_height
                && door.hinge_y + door.height > floor + STEP_EPS
        });
        if door {
            return None;
        }
        Some(floor)
    }

    /// Pushes the swimmer's disc out of any solid whose vertical span is
    /// within the projection near plane of the rendered eye.
    ///
    /// A raised rim is a step the swimmer may cross, but only once the camera
    /// has cleared its top by [`WATER_EXIT_EYE_CLEARANCE_M`]: while the eye is
    /// within that clearance of the rim top (below it, or less than one near
    /// plane above it) the disc keeps a body radius from the rim, so the climb
    /// can lift the eye at the rim instead of carrying the rendered camera
    /// inside the floor's own collision volume. The push is the ordinary disc
    /// depenetration; the caller still refuses a correction deeper than the
    /// body radius, like every other step.
    fn clear_swim_camera(&self, mut position: Vec2) -> Vec2 {
        let eye = self.player_position.y;
        // The comparison carries the contact tolerance: the pull-up's hold
        // line and the clearance are computed through an eye-offset round trip,
        // so an exact equality must count as cleared, not as a hair inside.
        let vertical_clear = |min_y: f32, max_y: f32| {
            min_y >= eye + WATER_EXIT_EYE_CLEARANCE_M - CONTACT_EPS
                || max_y <= eye - WATER_EXIT_EYE_CLEARANCE_M + CONTACT_EPS
        };
        for _ in 0_i32..4_i32 {
            let mut collided = false;
            self.collision_index.for_each_disc(
                position.x,
                position.y,
                self.body_half(),
                &self.walls,
                |wall| {
                    if vertical_clear(wall.min_y, wall.max_y) {
                        return;
                    }
                    if let Some(next) =
                        crate::engine::collision::depenetrate(position, self.body_half(), wall)
                    {
                        position = next;
                        collided = true;
                    }
                },
            );
            for door in self.world.door_colliders() {
                if vertical_clear(door.hinge_y, door.hinge_y + door.height) {
                    continue;
                }
                if let Some((x, z)) = door.depenetrate(position.x, position.y, self.body_half()) {
                    position = Vec2::new(x, z);
                    collided = true;
                }
            }
            if !collided {
                break;
            }
        }
        position
    }

    /// Vertical step for a grounded or airborne player: the grounded snap, a
    /// launch on a fresh Jump press, and bounded-interval gravity integration
    /// while airborne.
    fn land_vertical(&mut self, jump_pressed: bool, items: Option<&ItemWorld>) {
        if self.grounded {
            self.refresh_command_support(items);
        }
        if self.grounded {
            self.set_feet_y(self.player_floor_y);
            self.vertical_velocity = 0.0;
            self.vertical_accumulator = 0.0;
            if !jump_pressed {
                return;
            }
            self.vertical_velocity = JUMP_VELOCITY;
            self.grounded = false;
        }

        self.vertical_accumulator = 0.0;
        let _vertical_step =
            self.integrate_vertical_motion(self.sim_delta_seconds, GRAVITY, items, false);
    }

    /// Advances the airborne player through one bounded simulation interval.
    ///
    /// The feet are the integrated coordinate; the rendered eye is always
    /// `feet + eye_offset_current`. The position uses the average of the
    /// substep's start and end velocities (the trapezoidal form), which
    /// reproduces the exact ballistic parabola at every substep boundary: the
    /// apex is therefore frame-rate independent rather than depending on where
    /// a frame boundary lands.
    ///
    /// Ceiling impact time is solved against room planes and overhead solids,
    /// consuming the incoming upward velocity and applying gravity for the
    /// remaining interval. Landing checks the highest support beneath the
    /// body footprint, including a prop edge touched by the disc.
    ///
    /// Returns what the substep resolved to: still airborne, landed, or a
    /// ceiling bump.
    fn integrate_vertical_with_gravity(
        &mut self,
        delta: f32,
        gravity: f32,
        items: Option<&ItemWorld>,
    ) -> VerticalStep {
        self.integrate_vertical_motion(delta, gravity, items, true)
    }

    fn integrate_vertical_motion(
        &mut self,
        delta: f32,
        gravity: f32,
        items: Option<&ItemWorld>,
        resolve_item_ceiling: bool,
    ) -> VerticalStep {
        let height = self.body_height();
        let start_feet = self.feet_y;
        let initial_velocity = self.vertical_velocity;
        let next_velocity = gravity.mul_add(-delta, initial_velocity);
        let rise = f32::midpoint(initial_velocity, next_velocity) * delta;
        let (peak_rise, mut peak) = if initial_velocity > 0.0 && next_velocity < 0.0 {
            let height_gain = initial_velocity * initial_velocity / (2.0 * gravity);
            (
                height_gain,
                Some((initial_velocity / gravity, start_feet + height_gain)),
            )
        } else {
            (rise.max(0.0), None)
        };
        let vertical_origin = self.trigger_feet();
        let item_ceiling = (resolve_item_ceiling && initial_velocity > 0.0)
            .then(|| self.rising_item_head_limit(items, peak_rise))
            .flatten();
        self.vertical_velocity = next_velocity;
        let mut feet = self.feet_y + rise;
        let mut bumped = false;

        // Ceiling and overhead boxes: the top of the head (`feet + height`) is
        // what bumps, and the upward velocity is consumed by the impact instead
        // of being applied again. Clamping a hair under the limit keeps the
        // horizontal pass from re-reading the same box as a wall at the
        // contact plane.
        if initial_velocity > 0.0
            && let Some(limit) = self
                .head_limit(start_feet)
                .into_iter()
                .chain(item_ceiling)
                .min_by(f32::total_cmp)
            && start_feet + height <= limit + CONTACT_EPS
            && start_feet + peak_rise + height > limit - CONTACT_EPS
        {
            let contact_feet = limit - height - CONTACT_EPS;
            let impact_time =
                vertical_contact_time(initial_velocity, gravity, contact_feet - start_feet, delta);
            let remaining = delta - impact_time;
            peak = Some((impact_time, contact_feet.max(start_feet)));
            self.vertical_velocity = -gravity * remaining;
            feet = (-0.5 * gravity * remaining).mul_add(remaining, contact_feet);
            bumped = true;
            self.ceiling_contact_this_frame = true;
            if self.movement_debug {
                crate::engine::logging::warn(format_args!(
                    "[movement] ceiling_hit limit={limit} initial_feet={start_feet} impact_time={impact_time} final_feet={feet} normal=(0,-1,0) velocity_y={}",
                    self.vertical_velocity
                ));
            }
        }
        // Land movement still resolves prop contacts after the whole
        // command. Bound only an intermediate height the later chord cannot see.
        if !resolve_item_ceiling && let Some((_, peak_y)) = peak {
            let trace_ceiling = self.rising_item_head_limit(items, (peak_y - start_feet).max(0.0));
            peak = cap_trace_peak(
                peak,
                trace_ceiling,
                start_feet,
                height,
                initial_velocity,
                gravity,
                delta,
            );
        }
        self.set_feet_y(feet);

        // Landing: only while descending, on the highest support under the
        // body that is at or below the feet at the substep's start. Only an
        // empty-floor world has a fallback Y=0 plane; an authored room's open
        // edge never acquires invisible support.
        if self.vertical_velocity <= 0.0
            && let Some(support) =
                self.support_at(self.player_position.x, self.player_position.z, start_feet)
            && feet <= support + CONTACT_EPS
        {
            self.trigger_trace
                .vertical(vertical_origin, peak, support, delta);
            return self.land_on_support(start_feet, feet, support);
        }
        self.trigger_trace
            .vertical(vertical_origin, peak, feet, delta);
        if bumped {
            VerticalStep::Bumped
        } else {
            VerticalStep::Airborne
        }
    }

    fn land_on_support(&mut self, start_feet: f32, feet: f32, support: f32) -> VerticalStep {
        self.set_feet_y(support);
        self.player_floor_y = support;
        let normal = self
            .floor
            .hull_support(
                Vec2::new(self.player_position.x, self.player_position.z),
                self.body_half() - CONTACT_EPS,
                support + CONTACT_EPS,
            )
            .filter(|surface| (surface.0 - support).abs() <= CONTACT_EPS)
            .map_or(Vec3::Y, |surface| surface.1);
        if normal.y < 0.7 {
            let velocity = Vec3::new(
                self.horizontal_velocity.x,
                self.vertical_velocity,
                self.horizontal_velocity.y,
            );
            let into = velocity.dot(normal).min(0.0);
            self.horizontal_velocity = Vec2::new(
                normal.x.mul_add(-into, velocity.x),
                normal.z.mul_add(-into, velocity.z),
            );
            self.vertical_velocity = normal.y.mul_add(-into, velocity.y);
            self.grounded = false;
            return VerticalStep::Airborne;
        }
        self.vertical_velocity = 0.0;
        self.grounded = true;
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] support_hit height={support} initial_feet={start_feet} final_feet={feet} normal=(0,1,0) classification=floor"
            ));
        }
        VerticalStep::Landed
    }

    /// Ground is a current supporting surface, never a cached collision flag.
    /// Only numerical contact tolerance may be corrected here; steps and spawn
    /// recovery have separate, explicitly bounded paths.
    fn refresh_ground_support(&mut self) {
        let was_grounded = self.grounded;
        let x = self.player_position.x;
        let z = self.player_position.z;
        let support = self
            .walking_support_at(x, z, self.feet_y)
            .map(|support| support.surface_y)
            .filter(|height| (height - self.feet_y).abs() <= CONTACT_EPS)
            .or_else(|| {
                self.floor
                    .walk_height_below(x, z, self.feet_y + CONTACT_EPS)
                    .filter(|height| (height - self.feet_y).abs() <= CONTACT_EPS)
            })
            .or_else(|| self.support_at(x, z, self.feet_y));
        let walkable = self
            .floor
            .hull_support(
                Vec2::new(x, z),
                self.body_half() - CONTACT_EPS,
                self.feet_y + CONTACT_EPS,
            )
            .filter(|surface| (surface.0 - self.feet_y).abs() <= 0.05)
            .is_none_or(|surface| surface.1.y >= 0.7);
        self.grounded = self.vertical_velocity <= 0.0
            && walkable
            && support.is_some_and(|height| {
                self.feet_y - height >= -CONTACT_EPS && self.feet_y - height <= 0.05
            })
            && self.head_clear_for(self.feet_y, self.body_height());
        if self.movement_debug && was_grounded != self.grounded {
            crate::engine::logging::warn(format_args!(
                "[movement] grounded_transition {was_grounded}->{} support={support:?} feet={} velocity_y={}",
                self.grounded, self.feet_y, self.vertical_velocity
            ));
        }
        if self.grounded {
            if let Some(height) = support {
                self.player_floor_y = height;
                self.set_feet_y(height);
            }
            self.vertical_velocity = 0.0;
        }
    }

    /// Attaches to and climbs a ladder, or reports that the frame was not a
    /// climbing frame.
    ///
    /// Attachment needs all of: the player's disc over the ladder footprint,
    /// the body vertically over its authored reach, the player on the approach
    /// side (behind the facing direction) and movement input pointing along
    /// the climb direction. There is no climb key: walking into the face with
    /// movement intent is the input. While attached, holding the toward input
    /// climbs up, releasing holds position, backing away detaches, Jump
    /// detaches with a launch, and an overhead stops the rise. Horizontal
    /// movement stays collision-checked, so the deck is reached by rising to
    /// the ladder top and stepping onto the real floor.
    fn update_ladder(
        &mut self,
        move_dir: Vec3,
        jump_pressed: bool,
        delta: f32,
        settings: &Settings,
    ) -> bool {
        let (x, z) = (self.player_position.x, self.player_position.z);
        let height = self.body_height();
        if let Some(index) = self.climbing {
            let Some(ladder) = self.ladders.get(index).copied() else {
                self.climbing = None;
                return false;
            };
            if jump_pressed {
                // Detaching from a ladder also clears any stale water-climb state.
                self.climbing = None;
                self.grounded = false;
                self.swimming = false;
                self.water_exit = None;
                self.vertical_velocity = portal_movement::LADDER_DETACH_SPEED;
                self.vertical_accumulator = 0.0;
                return false;
            }
            if !ladder.overlaps_disc(x, z, self.body_half())
                || !ladder.overlaps_body_y(self.player_position.y, height)
            {
                self.climbing = None;
                return false;
            }
            let along = normalized_climb_intent(move_dir, &ladder);
            if along < -LADDER_INTENT_THRESHOLD {
                // Backing away releases the ladder instead of climbing down.
                self.climbing = None;
                return false;
            }
            self.climb_step(ladder, move_dir, along, delta, settings);
            return true;
        }

        if move_dir.length_squared() <= 0.0 {
            return false;
        }
        let Some(index) = self.ladders.overlapping(x, z, self.body_half()) else {
            return false;
        };
        let Some(ladder) = self.ladders.get(index).copied() else {
            return false;
        };
        if !ladder.approach_side(x, z) || !ladder.overlaps_body_y(self.player_position.y, height) {
            return false;
        }
        let along = normalized_climb_intent(move_dir, &ladder);
        if along <= LADDER_INTENT_THRESHOLD {
            return false;
        }
        self.climbing = Some(index);
        self.grounded = false;
        self.swimming = false;
        self.water_exit = None;
        self.vertical_velocity = 0.0;
        self.vertical_accumulator = 0.0;
        self.climb_step(ladder, move_dir, along, delta, settings);
        true
    }

    /// One attached climbing step: collision-checked horizontal movement plus
    /// the vertical climb, head clamp and safe top landing.
    fn climb_step(
        &mut self,
        ladder: Ladder,
        move_dir: Vec3,
        along: f32,
        delta: f32,
        settings: &Settings,
    ) {
        if move_dir.length_squared() > 0.0 {
            self.move_horizontal(
                move_dir,
                self.walk_speed(settings) * LADDER_SIDE_SPEED_FACTOR,
                delta,
                HorizontalMode::Airborne,
            );
        }
        let height = self.body_height();
        let feet = self.feet_y;
        let mut target = if along > LADDER_INTENT_THRESHOLD {
            LADDER_CLIMB_SPEED.mul_add(delta, feet).min(ladder.top_y)
        } else {
            feet
        };
        if let Some(limit) = self.head_limit(feet) {
            // An obstruction stops the rise: the player stays attached at the
            // height they reached instead of clipping through the frame.
            target = target.min(limit - height - CONTACT_EPS);
        }
        // An obstruction or a clamp never pushes the climber down: holding the
        // current height is the worst case.
        let clamped_target = target.min(ladder.top_y).max(feet);
        self.set_feet_y(clamped_target);
        self.vertical_velocity = 0.0;
        self.vertical_accumulator = 0.0;

        // Safe top landing: once the feet reach the authored top, a real
        // walkable surface within a step of them takes over. This is a normal
        // grounded transition (the deck under the player), never a snap
        // through the rim: the feet are already at the top.
        if clamped_target >= ladder.top_y - STEP_EPS
            && let Some(support) = self
                .floor
                .walk_height_at(self.player_position.x, self.player_position.z)
            && (support - clamped_target).abs() <= PLAYER_STEP_HEIGHT + STEP_EPS
            && self.head_clear_for(support, height)
        {
            self.player_floor_y = support;
            self.set_feet_y(support);
            self.grounded = true;
            self.swimming = false;
            self.water_exit = None;
            self.climbing = None;
        }
    }

    /// Publishes the rig speed and pose from accepted movement and final support.
    fn refresh_locomotion(&mut self, horizontal_distance: f32, delta: f32) {
        let speed = if delta > 0.0 {
            horizontal_distance / delta
        } else {
            0.0
        };
        let state = if self.swimming {
            let eye = self.player_position.y;
            let surface = self
                .water
                .sample(
                    self.player_position.x,
                    self.player_position.z,
                    self.feet_y(),
                )
                .map_or(eye, |sample| sample.surface_y);
            if eye >= surface - SURFACE_SWIM_EYE_MARGIN {
                LocomotionState::SurfaceSwimming
            } else {
                LocomotionState::Swimming
            }
        } else if self.is_crouched() {
            if speed > WALKING_SPEED_EPSILON_M_PER_S {
                LocomotionState::CrouchWalking
            } else {
                LocomotionState::Crouching
            }
        } else if self.grounded {
            if speed > WALKING_SPEED_EPSILON_M_PER_S {
                LocomotionState::Walking
            } else {
                LocomotionState::Idle
            }
        } else {
            LocomotionState::Airborne
        };
        self.locomotion = LocomotionSnapshot { state, speed };
    }
}

fn vertical_contact_time(velocity: f32, gravity: f32, height: f32, delta: f32) -> f32 {
    let clearance = height.max(0.0);
    let impact_velocity = velocity
        .mul_add(velocity, -2.0 * gravity * clearance)
        .max(0.0)
        .sqrt();
    (2.0 * clearance / (velocity + impact_velocity)).clamp(0.0, delta)
}

fn cap_trace_peak(
    peak: Option<(f32, f32)>,
    ceiling: Option<f32>,
    start: f32,
    height: f32,
    velocity: f32,
    gravity: f32,
    delta: f32,
) -> Option<(f32, f32)> {
    let Some(limit) = ceiling else {
        return peak;
    };
    peak.map(|(time, y)| {
        if y + height > limit - CONTACT_EPS {
            let cap = (limit - height - CONTACT_EPS).max(start);
            (
                vertical_contact_time(velocity, gravity, cap - start, delta),
                cap,
            )
        } else {
            (time, y)
        }
    })
}

/// The component of `move_dir` along a ladder's facing, with zero for no
/// Collision subdivision count and its exact floating point divisor.
///
/// The million-step ceiling preserves the existing cap, stays exactly
/// representable in f32 and fits every supported usize target. Non-finite
/// NaN displacements retain the float cast's zero-step fallback.
fn horizontal_step_counts(distance: f32, max_step: f32) -> (usize, f32) {
    let divisor = (distance / max_step).ceil().clamp(1.0, 1_048_576.0);
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Non-NaN counts are integral and clamped to 1..=1048576; Rust's float cast maps NaN to zero steps."
    )]
    let count = divisor as usize;
    (count, divisor)
}

/// input so a released key never counts as intent.
fn normalized_climb_intent(move_dir: Vec3, ladder: &Ladder) -> f32 {
    if move_dir.length_squared() <= 0.0 {
        return 0.0;
    }
    let normalized = move_dir.normalize();
    ladder.climb_intent(normalized.x, normalized.z)
}
