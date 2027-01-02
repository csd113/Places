//! A playable world shared by the native player and editor Test Map.
//! The caller supplies input and timing, and owns the window, saves and network.

pub mod actions;
pub mod audio;
pub mod carry;
pub mod companion_tool;
mod developer;
pub mod flashlight;
mod health;
mod movement;
pub mod pistol;
mod player_items;
pub mod player_model;
pub mod player_shape;
pub(super) mod prop_hunt;
mod recovery;
pub mod representation;
mod representation_camera;
pub mod runtime;
pub mod spawn;
pub mod tools;
mod trigger_trace;
mod world;
pub mod zombie_horde;

use crate::game::{locomotion, settings::player_colour};
pub use movement::Stance;
use movement::{MovementPolicy, WaterExit};
pub use player_items::CarriedItemTarget;
use player_items::PlayerContacts;
use recovery::{PlayableSpace, RecoveryDestination};
pub use spawn::{spawn_eye_y, spawn_position};
pub use world::CollisionWorld;
pub(super) use world::LocalTrip;
pub use world::PreparedCollision;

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

pub const TWO_PI: f32 = std::f32::consts::TAU;
pub use crate::engine::collision::{MAX_PITCH, PLAYER_EYE_HEIGHT as EYE_HEIGHT};

/// Portal proportions at 0.025 metres per Source unit.
pub const CROUCH_EYE_HEIGHT: f32 = 28.0 * locomotion::UNIT;
pub const CROUCH_TRANSITION_SECONDS: f32 = locomotion::DUCK_SECONDS;
/// Player gravity is independent of ordinary rigid-body and water physics.
pub const GRAVITY: f32 = locomotion::GRAVITY;
pub const JUMP_VELOCITY: f32 = locomotion::JUMP_SPEED;
pub const JUMP_APEX_M: f32 = JUMP_VELOCITY * JUMP_VELOCITY / (2.0 * GRAVITY);
/// Air duck lifts the feet by the hull-height difference while retaining the top.
pub const CROUCH_JUMP_APEX_M: f32 = JUMP_APEX_M + PLAYER_HEIGHT - CROUCH_HEIGHT;
/// Every movement command advances one fixed 15 ms interval.
pub const VERTICAL_SUBSTEP: f32 = locomotion::TICK;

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::game) enum SessionRole {
    Host,
    Guest,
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
    pub(super) horizontal_velocity: Vec2,
    /// Feet velocity of the latest accepted fixed command, used for release.
    pub(super) last_command_velocity: Vec3,
    movement_accumulator: f64,
    movement_input: InputState,
    pub(super) duck_fraction: f32,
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
    pub(super) feet_y: f32,
    /// The animated eye offset above the feet, in metres.
    ///
    /// Starts at [`EYE_HEIGHT`] and eases toward the current stance's offset at
    /// the fixed [`CROUCH_TRANSITION_SECONDS`] rate; the collision body uses
    /// the target stance immediately (`Game::body_height`).
    pub(super) eye_offset_current: f32,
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
    local_horde_role: Option<SessionRole>,
    replica_mechanisms: bool,
    guest_travel_lift: Option<String>,
    local_elevator_trip: Option<LocalTrip>,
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
    pub(super) stance: Stance,
    pub(super) player_shape: Option<player_shape::PlayerShape>,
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

impl Game {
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

    /// The yaw in radians restored on a reset.
    #[must_use]
    pub(super) const fn spawn_yaw(&self) -> f32 {
        self.spawn_yaw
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
    pub(super) fn reseed_trigger_inside(&mut self) {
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
        let mut boards = if let Some(item_world) = items
            .filter(|_| self.world.has_horde() && self.local_horde_role != Some(SessionRole::Guest))
        {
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

    /// The tick report of the last `Game::update_world`, for diagnostics.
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

    pub(super) const fn set_local_horde_role(&mut self, role: Option<SessionRole>) {
        self.local_horde_role = role;
    }

    pub(super) const fn is_horde_guest(&self) -> bool {
        matches!(self.local_horde_role, Some(SessionRole::Guest))
    }

    pub(super) const fn set_local_horde_health(
        &mut self,
        health: crate::engine::health::HealthState,
    ) {
        self.player_health = health;
    }

    pub(super) fn tick_stationary_horde(&mut self, items: Option<&mut ItemWorld>) {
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

    pub(super) fn interaction_target_from(&self, eye: Vec3, view: Vec3) -> Option<(usize, f32)> {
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

    pub(super) fn start_interaction_doors(&mut self) {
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

    /// The collision world's boxes, for presentation-side occlusion tests.
    #[must_use]
    pub fn walls(&self) -> &[WallAabb] {
        &self.walls
    }
}
