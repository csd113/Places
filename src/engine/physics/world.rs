//! Bounded rigid-body solver ownership.

pub mod prop_fracture;
mod shared;
pub use shared::{SharedBody, SharedFixedShape, SharedPickupShape};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::time::Instant;

use glam::{Quat, Vec3};
use rapier3d::parry::query::{ShapeCastOptions, contact as shape_contact};
use rapier3d::parry::utils::PoseOpt;
use rapier3d::prelude::{
    ColliderBuilder, ColliderHandle, ContactPair, Group, IntegrationParameters, InteractionGroups,
    InteractionTestMode, PhysicsWorld, QueryFilterFlags, RigidBodyBuilder, RigidBodyHandle,
    SharedShape, SpringCoefficients, Vector,
};
use serde::{Serialize, Serializer};

use crate::engine::collision::{DoorCollider, PLAYER_RADIUS, WallAabb};
use crate::engine::level::construction::RailGeometry;
use crate::engine::level::{LevelDef, LevelSurfaces, WalkableCeiling, WalkableFloor, WaterVolumes};
use crate::engine::materials::MaterialTable;

use super::activation::{WakeSweep, WakeTarget};
use super::collision::{
    add, door_pose, guardrail_geometry, install_guardrails, install_static, mass_properties,
    model_shape, point, pose, publish_query_collider, quaternion, query_filter, refresh_collider,
    scaled, subtract, vector,
};
use super::config::{BodyMotion, PhysicsDef, validate_reset_group};
use super::contact_solver::ContactSolver;
use super::contacts::{ContactHistory, ContactImpulse, ContactOnsets, FrameContacts};
use super::hold::HeldItem;
use super::impacts::{
    ImpactAudio, ImpactBudget, ImpactEvent, ImpactMotion, QueuedImpact, SurfaceMaterial,
};
use super::recovery::{RecoverySpace, RecoveryState, RecoveryTracker};
use super::surfaces::{FloorContactHooks, FloorSurfaces, SurfaceMaterials};
use super::trigger_path::{ItemPhysicalBody, ItemTriggerBody, TriggerBounds, TriggerPath};
use super::water::{WaterBody, WaterWork};
use super::{FIXED_STEP, GRAVITY, MAX_BODIES, MAX_FIXED_PROP_SHAPES};

#[path = "checkpoint.rs"]
pub mod checkpoint;
#[cfg(test)]
#[path = "../tests/collision_query_deadlines.rs"]
mod collision_query_deadlines;
mod mounted;
mod snapshot;

const MAX_SUBSTEPS: usize = 12;
const MAX_FRAME_SECONDS: f32 = 0.1;
const MAX_IMPACTS: usize = 32;
// Articulated ragdolls use bits 6 and above. Give the prescribed player
// proxy its own bit so walking contacts can be excluded without changing
// scenery, prop or ragdoll-to-ragdoll contacts.
pub(super) const PLAYER_LOCOMOTION_GROUP: Group = Group::GROUP_1;
pub(super) const PLAYER_LOCOMOTION_GROUPS: InteractionGroups = InteractionGroups::new(
    PLAYER_LOCOMOTION_GROUP,
    Group::ALL,
    InteractionTestMode::And,
);
const LOOSE_ITEM_GROUP: Group = Group::GROUP_5;
pub(super) const NPC_BODY_GROUP: Group = Group::GROUP_6;
#[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
const MIN_PARALLEL_SOLVER_BODIES: usize = 128;

#[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
#[derive(Default)]
struct SolverPoolPolicy {
    parallel: bool,
    quiet_seconds: f32,
}

#[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
impl SolverPoolPolicy {
    fn update(&mut self, active: usize, delta: f32) -> bool {
        if active >= MIN_PARALLEL_SOLVER_BODIES {
            self.quiet_seconds = 0.0;
            self.parallel = true;
        } else if active < 112 {
            self.quiet_seconds = (self.quiet_seconds + delta.min(MAX_FRAME_SECONDS)).min(0.25);
            if self.quiet_seconds >= 0.25 {
                self.parallel = false;
            }
        } else {
            self.quiet_seconds = 0.0;
        }
        self.parallel
    }
}

struct FixedPropShape {
    shape: SharedShape,
    position: rapier3d::prelude::Pose,
    friction: f32,
    restitution: f32,
}

impl FixedPropShape {
    fn install(&self, world: &mut PhysicsWorld) {
        let handle = world.insert_collider(
            ColliderBuilder::new(self.shape.clone())
                .position(self.position)
                .friction(self.friction)
                .restitution(self.restitution),
            None,
        );
        refresh_collider(world, handle);
    }
}

/// World transform of the original model origin, with unrestricted orientation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ItemPose {
    #[serde(serialize_with = "serialize_vector")]
    pub position: Vec3,
    #[serde(serialize_with = "serialize_quaternion")]
    pub rotation: Quat,
}

impl ItemPose {
    pub(super) fn interpolate(self, next: Self, alpha: f32, center: Vec3) -> Self {
        if self == next {
            return self;
        }
        let previous_center = add(self.position, self.rotation.mul_vec3(center));
        let next_center = add(next.position, next.rotation.mul_vec3(center));
        let rotation = self.rotation.slerp(next.rotation, alpha);
        Self {
            position: subtract(
                previous_center.lerp(next_center, alpha),
                rotation.mul_vec3(center),
            ),
            rotation,
        }
    }
}

/// Controller output mirrored to physics; the solver never changes the player.
#[derive(Debug, Clone, Copy)]
pub struct PlayerContext {
    pub eye: Vec3,
    pub feet: Vec3,
    pub height: f32,
    pub half: f32,
    pub view: Vec3,
    pub yaw: f32,
    /// False for a noclip player; rigid items continue simulating.
    pub active: bool,
}

/// A diagnostic snapshot suitable for developer traces and native acceptance.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BodyState {
    Fixed,
    Dormant,
    Held,
    Sleeping,
    Active,
    Kinematic,
    Suspended,
}

/// A diagnostic snapshot suitable for developer traces and native acceptance.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct BodySnapshot {
    pub key: u64,
    pub pose: ItemPose,
    /// Exact interpolated model transform published to the renderer this frame.
    pub render_pose: ItemPose,
    #[serde(serialize_with = "serialize_vector")]
    pub linear_velocity: Vec3,
    #[serde(serialize_with = "serialize_vector")]
    pub angular_velocity: Vec3,
    pub sleeping: bool,
    /// Authored pose retained immobile until an explicit or physical activation.
    pub dormant: bool,
    pub state: BodyState,
    pub held: bool,
    pub motion: BodyMotion,
    pub mass_kg: f32,
    pub solver_mass_kg: f32,
    #[serde(serialize_with = "serialize_vector")]
    pub effective_mass_kg: Vec3,
    #[serde(serialize_with = "serialize_vector")]
    pub local_center_of_mass: Vec3,
    #[serde(serialize_with = "serialize_vector")]
    pub world_center_of_mass: Vec3,
    #[serde(serialize_with = "serialize_vector")]
    pub principal_inertia: Vec3,
    pub friction: f32,
    pub restitution: f32,
    /// Full-submersion physical displacement, including a scaled profile override.
    pub displaced_volume_m3: f32,
    /// Most recently integrated fraction inside enabled swimming water.
    pub submerged_fraction: f32,
}

/// Most recent frame's bounded solver work.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct PhysicsStats {
    pub fixed_step_seconds: f32,
    pub max_substeps: usize,
    pub body_count: usize,
    pub active_bodies: usize,
    pub sleeping_bodies: usize,
    pub dormant_bodies: usize,
    pub substeps: usize,
    pub clamped_seconds: f32,
    pub step_millis: f64,
    pub static_colliders: usize,
    pub recovered_bodies: usize,
    pub suspended_bodies: usize,
    /// A safe obstructed-carry release this frame; never a removed body.
    pub auto_dropped_held: Option<u64>,
}

impl Default for PhysicsStats {
    fn default() -> Self {
        Self {
            fixed_step_seconds: FIXED_STEP,
            max_substeps: MAX_SUBSTEPS,
            body_count: 0,
            active_bodies: 0,
            sleeping_bodies: 0,
            dormant_bodies: 0,
            substeps: 0,
            clamped_seconds: 0.0,
            step_millis: 0.0,
            static_colliders: 0,
            recovered_bodies: 0,
            suspended_bodies: 0,
            auto_dropped_held: None,
        }
    }
}

/// Explicit world-clock controls. Player and carry controls use real frame time.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SimulationState {
    pub paused: bool,
    pub time_scale: f32,
    /// Completed solver intervals, including explicit single steps.
    pub fixed_steps: u64,
}

impl Default for SimulationState {
    fn default() -> Self {
        Self {
            paused: false,
            time_scale: 1.0,
            fixed_steps: 0,
        }
    }
}

/// Result of an atomic reset of existing group members; no bodies are spawned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ResetReport {
    pub reset_count: usize,
    pub released_held: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemAdmission {
    Ordinary,
    Mounted,
    BreakFragment,
    PistolCasing,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemAccess {
    Ordinary,
    PlayerPickup,
    NpcOnly,
}

pub(super) struct BodyEntry {
    admission: ItemAdmission,
    pub body: RigidBodyHandle,
    pub collider: ColliderHandle,
    pub motion: BodyMotion,
    access: ItemAccess,
    pub authored: bool,
    pub dormant: bool,
    pub center: Vec3,
    pub interpolation_center: Vec3,
    pub radius: f32,
    pub shape: SharedShape,
    pub authored_pose: ItemPose,
    /// Current rest anchor can travel without changing an authored reset group.
    pub dormant_pose: ItemPose,
    pub reset_group: Option<Box<str>>,
    pub previous: ItemPose,
    pub current: ItemPose,
    /// Render-only smoothing for a remote owner's kinematic handoff.
    pub replica_render: Option<ItemPose>,
    pub replica_target: Option<ItemPose>,
    pub solver_pose: Option<rapier3d::prelude::Pose>,
    trigger_path: TriggerPath,
    impact_motion: ImpactMotion,
    impact_cooldown: f32,
    pub(super) release: super::ImpactRelease,
    pub(super) release_serial: u64,
    pub(super) originating_release: super::ImpactRelease,
    pub(super) release_source: u64,
    pub(super) release_incident: u64,
    pub recovery: RecoveryTracker,
    pub water: Option<WaterBody>,
}

impl BodyEntry {
    pub(super) fn is_mount(&self) -> bool {
        self.admission == ItemAdmission::Mounted
    }

    pub(super) fn allows_player_pickup(&self) -> bool {
        self.access == ItemAccess::PlayerPickup
    }

    pub(super) fn npc_only_movement(&self) -> bool {
        self.access == ItemAccess::NpcOnly
    }

    pub(super) fn can_activate(&self) -> bool {
        self.motion.is_movable() && !self.npc_only_movement()
    }

    pub(super) fn npc_placed_pose(&self) -> Option<ItemPose> {
        let moved = self.dormant_pose.position != self.authored_pose.position
            || self
                .dormant_pose
                .rotation
                .dot(self.authored_pose.rotation)
                .abs()
                < 0.999_999;
        (self.npc_only_movement() && moved).then_some(self.dormant_pose)
    }

    fn reset_trigger_path(&mut self, capture: bool) {
        self.trigger_path
            .reset(self.current, self.center, &self.shape, capture);
    }
}

pub(super) struct Runtime {
    pub world: PhysicsWorld,
    pub(super) floor_contacts: FloorContactHooks,
    // None publishes immediately. Some tracks the one synchronous fracture batch.
    pending_fracture_queries: Option<bool>,
    capture_trigger_paths: bool,
    pub entries: BTreeMap<u64, BodyEntry>,
    shared_releases: BTreeSet<u64>,
    break_fragment_count: usize,
    pub ragdolls: BTreeMap<String, super::ragdoll::Ragdoll>,
    pub contact_aliases: std::collections::HashMap<ColliderHandle, u64>,
    pub held: Option<HeldItem>,
    pub player: RigidBodyHandle,
    pub player_collider: ColliderHandle,
    player_height: f32,
    player_half: f32,
    doors: Vec<(RigidBodyHandle, bool)>,
    dirty_query_colliders: Vec<ColliderHandle>,
    pub player_velocity: Vec3,
    pub(super) carry_follow_velocity: Vec3,
    previous_player: Option<Vec3>,
    // Interaction queries may sync last_player several times before a step.
    // Keep the preceding control sample and unsolved real time independently.
    control_player: Option<PlayerContext>,
    control_remainder: f32,
    pub last_player: Option<PlayerContext>,
    static_count: usize,
    impacts: VecDeque<QueuedImpact>,
    breakables: BTreeMap<u64, prop_fracture::BreakableBody>,
    next_break_fragment: u64,
    pistol_casings: VecDeque<(u64, bool)>,
    retired_break_parts: Vec<u64>,
    impact_budget: ImpactBudget,
    contact_onsets: ContactOnsets,
    frame_contacts: FrameContacts,
    pub wake_sweeps: Vec<WakeSweep>,
    pub wake_targets: Vec<WakeTarget>,
    pub recovery: RecoveryState,
    pub water_work: Vec<WaterWork>,
    pub(super) contact_solver: ContactSolver,
    #[cfg(not(target_arch = "wasm32"))]
    pub worker_pool: Option<Arc<rayon::ThreadPool>>,
    #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
    serial_solver_pool: Arc<rayon::ThreadPool>,
    #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
    solver_pool_policy: SolverPoolPolicy,
}

/// A level's reusable item simulation. Rapier and static shapes are allocated
/// on the first spawn, so ordinary levels retain an empty runtime.
pub struct ItemWorld {
    walls: Vec<WallAabb>,
    rails: Vec<RailGeometry>,
    floor: WalkableFloor,
    surfaces: FloorSurfaces,
    belt_frame_seconds: Option<f32>,
    surface_materials: SurfaceMaterials,
    ceiling: WalkableCeiling,
    water: WaterVolumes,
    model_stock: Vec<FixedPropShape>,
    fixed_props: Vec<FixedPropShape>,
    pub(super) recovery_space: RecoverySpace,
    pub(super) runtime: Option<Box<Runtime>>,
    capture_trigger_paths: bool,
    contact_history: ContactHistory,
    pending_player: Option<PlayerContext>,
    pending_doors: Vec<DoorCollider>,
    pub(super) accumulator: f32,
    simulation: SimulationState,
    pub(super) stats: PhysicsStats,
    #[cfg(not(target_arch = "wasm32"))]
    worker_pool: Option<Arc<rayon::ThreadPool>>,
}

impl Default for ItemWorld {
    fn default() -> Self {
        Self {
            walls: Vec::new(),
            rails: Vec::new(),
            floor: WalkableFloor::default(),
            surfaces: FloorSurfaces::default(),
            belt_frame_seconds: None,
            surface_materials: SurfaceMaterials::default(),
            ceiling: WalkableCeiling::default(),
            water: WaterVolumes::default(),
            model_stock: Vec::new(),
            fixed_props: Vec::new(),
            recovery_space: RecoverySpace::default(),
            runtime: None,
            capture_trigger_paths: true,
            contact_history: ContactHistory::None,
            pending_player: None,
            pending_doors: Vec::new(),
            accumulator: 0.0,
            simulation: SimulationState::default(),
            stats: PhysicsStats::default(),
            #[cfg(not(target_arch = "wasm32"))]
            worker_pool: None,
        }
    }
}

fn serialize_vector<S: Serializer>(value: &Vec3, serializer: S) -> Result<S::Ok, S::Error> {
    value.to_array().serialize(serializer)
}

fn serialize_quaternion<S: Serializer>(value: &Quat, serializer: S) -> Result<S::Ok, S::Error> {
    value.to_array().serialize(serializer)
}

impl ItemWorld {
    #[must_use]
    pub const fn simulation_state(&self) -> SimulationState {
        self.simulation
    }

    /// Converts a real frame interval for systems sharing the world clock.
    #[must_use]
    pub fn scaled_delta(&self, delta: f32) -> f32 {
        if self.simulation.paused || !delta.is_finite() || delta <= 0.0 {
            0.0
        } else {
            delta * self.simulation.time_scale
        }
    }

    /// Stops world time immediately and publishes the latest solved poses.
    pub fn pause(&mut self) {
        self.simulation.paused = true;
        self.accumulator = 0.0;
        self.publish_current_poses();
    }

    /// Continues world time at the retained scale, without catching up a pause.
    pub const fn resume(&mut self) {
        self.simulation.paused = false;
    }

    /// Sets a finite world-time multiplier independently of explicit pause.
    ///
    /// # Errors
    /// Rejects nonfinite values and values outside `0..=4` without mutation.
    pub fn set_time_scale(&mut self, scale: f32) -> Result<(), String> {
        if !scale.is_finite() || !(0.0..=4.0).contains(&scale) {
            return Err("world time scale must be finite and between 0 and 4".into());
        }
        self.simulation.time_scale = scale;
        if scale <= 0.0 {
            self.accumulator = 0.0;
            self.publish_current_poses();
        }
        Ok(())
    }

    fn publish_current_poses(&mut self) {
        if let Some(runtime) = self.runtime.as_mut() {
            runtime.control_remainder = 0.0;
            runtime.accept_held_preview();
            for entry in runtime.entries.values_mut() {
                entry.previous = entry.current;
            }
            runtime.update_ragdolls(true);
        }
    }

    /// Retains the existing collision descriptors; no static mesh is baked.
    #[must_use]
    pub fn from_level(level: &LevelDef, walls: &[WallAabb]) -> Self {
        Self::with_surfaces(
            level,
            walls,
            WalkableFloor::from_level(level),
            WalkableCeiling::from_level(level),
            WaterVolumes::from_level(level),
        )
    }

    /// Item contacts use the same installed samplers as the player. Derive
    /// only material coefficients and the item-specific collider selection.
    pub(crate) fn from_installed(
        level: &LevelDef,
        walls: &[WallAabb],
        floor: &WalkableFloor,
        ceiling: &WalkableCeiling,
        water: &WaterVolumes,
        materials: &MaterialTable,
    ) -> Self {
        Self {
            surfaces: FloorSurfaces::from_level(level, materials),
            ..Self::with_surfaces(level, walls, floor.clone(), ceiling.clone(), water.clone())
        }
    }

    fn with_surfaces(
        level: &LevelDef,
        walls: &[WallAabb],
        floor: WalkableFloor,
        ceiling: WalkableCeiling,
        water: WaterVolumes,
    ) -> Self {
        let mut level_surfaces = None;
        let model_stock = level
            .props
            .iter()
            .filter_map(|prop| {
                let parts = crate::engine::props::model_collision::stock(prop)?;
                let surfaces = level_surfaces.get_or_insert_with(|| LevelSurfaces::new(level));
                let fixed = SharedFixedShape::from_stock(prop, parts, surfaces);
                Some(FixedPropShape {
                    shape: fixed.shape,
                    position: fixed.pose,
                    friction: 0.7,
                    restitution: 0.02,
                })
            })
            .collect();
        Self {
            walls: level.item_collision_aabbs_from(walls),
            rails: guardrail_geometry(level),
            floor,
            surfaces: FloorSurfaces::default(),
            belt_frame_seconds: None,
            surface_materials: SurfaceMaterials::from_level(level),
            ceiling,
            water,
            model_stock,
            fixed_props: Vec::new(),
            recovery_space: RecoverySpace::from_level(level, walls),
            runtime: None,
            capture_trigger_paths: true,
            contact_history: ContactHistory::None,
            pending_player: None,
            pending_doors: Vec::new(),
            accumulator: 0.0,
            simulation: SimulationState::default(),
            stats: PhysicsStats::default(),
            #[cfg(not(target_arch = "wasm32"))]
            worker_pool: None,
        }
    }

    /// Copies resolved physical material coefficients once. No images or
    /// material tables are consulted by the solver's per-frame work.
    #[must_use]
    pub fn from_level_with_materials(
        level: &LevelDef,
        walls: &[WallAabb],
        materials: &MaterialTable,
    ) -> Self {
        Self {
            surfaces: FloorSurfaces::from_level(level, materials),
            ..Self::from_level(level, walls)
        }
    }

    /// Selects an explicit bounded pool for developer comparisons. It can be
    /// configured before the first spawn and does not reset solver history.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_worker_pool(&mut self, pool: Arc<rayon::ThreadPool>) {
        self.worker_pool = Some(Arc::clone(&pool));
        if let Some(runtime) = self.runtime.as_mut() {
            #[cfg(feature = "parallel-physics")]
            runtime.world.set_thread_pool(Some(Arc::clone(&pool)));
            runtime.worker_pool = Some(pool);
        }
    }

    pub(super) fn initialize(
        &mut self,
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        serial_solver_pool: Arc<rayon::ThreadPool>,
    ) -> &mut Runtime {
        self.runtime.get_or_insert_with(|| {
            let mut world = PhysicsWorld {
                gravity: Vector::new(0.0, -GRAVITY, 0.0),
                integration_parameters: IntegrationParameters {
                    dt: FIXED_STEP,
                    // A fast small item can meet two surfaces in one interval.
                    max_ccd_substeps: 2,
                    // Five-centimetre contact reuse and five-millimetre CCD
                    // slop are too coarse for cups and thin door leaves.
                    contact_recycling: false,
                    normalized_allowed_linear_error: 0.001,
                    // Rigid terrain needs a stiffer constraint than Rapier's
                    // human-size default: the native 5 kg / 25 g collision
                    // otherwise compresses its floor contact by centimetres.
                    static_contact_softness: SpringCoefficients::new(240.0, 1.0),
                    ..IntegrationParameters::default()
                },
                ..PhysicsWorld::default()
            };
            // Clearing a configured Rapier pool selects Rayon's global pool.
            // Always bind a bounded pool, including the one-worker reference.
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            world.set_thread_pool(Some(
                self.worker_pool
                    .clone()
                    .unwrap_or_else(|| Arc::clone(&serial_solver_pool)),
            ));
            let floor_contacts = install_static(
                &mut world,
                &self.walls,
                &self.floor,
                &self.ceiling,
                &self.surfaces,
            );
            install_guardrails(&mut world, &self.rails);
            for fixed in self.model_stock.iter().chain(&self.fixed_props) {
                fixed.install(&mut world);
            }
            let static_count = world.colliders.len();
            let (player, player_collider) = world.insert(
                RigidBodyBuilder::kinematic_position_based()
                    .translation(Vector::new(0.0, -1000.0, 0.0)),
                ColliderBuilder::cuboid(PLAYER_RADIUS, 0.9, PLAYER_RADIUS)
                    .friction(0.7)
                    .collision_groups(PLAYER_LOCOMOTION_GROUPS),
            );
            let mut initialized = Runtime {
                world,
                floor_contacts,
                pending_fracture_queries: None,
                capture_trigger_paths: self.capture_trigger_paths,
                entries: BTreeMap::new(),
                shared_releases: BTreeSet::new(),
                break_fragment_count: 0,
                ragdolls: BTreeMap::new(),
                contact_aliases: std::collections::HashMap::new(),
                held: None,
                player,
                player_collider,
                player_height: 1.8,
                player_half: PLAYER_RADIUS,
                doors: Vec::new(),
                dirty_query_colliders: Vec::new(),
                player_velocity: Vec3::ZERO,
                carry_follow_velocity: Vec3::ZERO,
                previous_player: None,
                control_player: None,
                control_remainder: 0.0,
                last_player: None,
                static_count,
                impacts: VecDeque::with_capacity(MAX_IMPACTS),
                breakables: BTreeMap::new(),
                next_break_fragment: prop_fracture::first_fragment_key(),
                pistol_casings: VecDeque::new(),
                retired_break_parts: Vec::new(),
                impact_budget: ImpactBudget::default(),
                contact_onsets: ContactOnsets::default(),
                frame_contacts: FrameContacts::default(),
                wake_sweeps: Vec::new(),
                wake_targets: Vec::new(),
                recovery: RecoveryState::default(),
                water_work: Vec::new(),
                contact_solver: ContactSolver::default(),
                #[cfg(not(target_arch = "wasm32"))]
                worker_pool: self.worker_pool.clone(),
                #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
                serial_solver_pool,
                #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
                solver_pool_policy: SolverPoolPolicy::default(),
            };
            if let Some(context) = self.pending_player {
                initialized.previous_player = Some(context.feet);
                initialized.control_player = Some(context);
                initialized.last_player = Some(context);
                initialized.update_player(context);
                initialized.update_doors(&self.pending_doors, true);
            }
            initialized.refresh_queries();
            Box::new(initialized)
        })
    }

    /// Adds a body from unscaled model bounds and an original-model-origin pose.
    ///
    /// # Errors
    /// Returns an error for invalid dimensions/parameters, duplicate keys or
    /// the ordinary item limit. Rejection leaves the world unchanged.
    pub fn spawn(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_oriented(
            key,
            def,
            bounds,
            position,
            Quat::from_rotation_y(yaw),
            scale,
        )
    }

    /// Adds a body at a full authored orientation. Validation precedes mutation.
    ///
    /// # Errors
    /// Rejects nonfinite/zero rotations and the ordinary bounded spawn errors.
    pub fn spawn_oriented(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        input_rotation: Quat,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_with_admission(
            key,
            def,
            bounds,
            ItemPose {
                position,
                rotation: input_rotation,
            },
            scale,
            ItemAdmission::Ordinary,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one body admission transaction; splitting would duplicate solver bootstrap state"
    )]
    fn spawn_with_admission(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        input_pose: ItemPose,
        scale: f32,
        admission: ItemAdmission,
    ) -> Result<(), String> {
        def.validate()?;
        let initial = validated_item_pose(input_pose, 1.0e-6)
            .ok_or("physics position and orientation must be finite and within world bounds")?;
        let ItemPose { position, rotation } = initial;
        if let Some(runtime) = &self.runtime {
            runtime.validate_item_admission(key, admission)?;
        }
        let (shape, center, radius) = model_shape(def, bounds, scale)?;
        let physical_mass = mass_properties(&shape, def.mass_kg)?;
        let npc_only = def.npc_only_movement;
        let mounted = admission == ItemAdmission::Mounted;
        let water = (def.motion == BodyMotion::Dynamic && !npc_only && !self.water.is_empty())
            .then(|| WaterBody::new(&shape, def.water.unwrap_or_default(), scale, def.mass_kg))
            .transpose()?;
        let motion = if mounted {
            BodyMotion::Fixed
        } else {
            def.motion
        };
        let builder = match motion {
            BodyMotion::Fixed => RigidBodyBuilder::fixed(),
            BodyMotion::Dynamic if npc_only => RigidBodyBuilder::fixed(),
            BodyMotion::Dynamic => RigidBodyBuilder::dynamic(),
            BodyMotion::Kinematic => RigidBodyBuilder::kinematic_position_based(),
        }
        .pose(pose(add(position, rotation.mul_vec3(center)), rotation))
        .linear_damping(def.linear_damping)
        .angular_damping(def.angular_damping)
        .ccd_enabled(def.motion == BodyMotion::Dynamic)
        .can_sleep(true);
        let groups = if motion == BodyMotion::Dynamic {
            loose_item_groups()
        } else {
            InteractionGroups::all()
        };
        let collider = ColliderBuilder::new(shape.clone())
            .collision_groups(groups)
            .mass_properties(physical_mass)
            // A small, scale-aware solver skin leaves the core shape clear of
            // resting contacts, so CCD can detect the next floor impact after
            // a heavy body strikes a light sleeper. This is Rapier's contact
            // margin; render/model transforms are never lifted independently.
            .contact_skin((shape.compute_local_aabb().extents().min_element() * 0.1).min(0.002))
            .friction(def.friction)
            .restitution(def.restitution)
            .user_data(u128::from(key).saturating_add(1));
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        let serial_solver_pool = crate::engine::runtime_work::serial_pool()?;
        let runtime = self.initialize(
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            serial_solver_pool,
        );
        let (body, collider_handle) = runtime.world.insert(builder, collider);
        // Collider attachment computes mass properties immediately. The body
        // pose is a reference frame, so interpolate its actual mass center for
        // compounds whose balance point differs from the model bounds center.
        let interpolation_center = runtime.world.bodies.get(body).map_or(center, |rigid_body| {
            add(center, point(rigid_body.local_center_of_mass()))
        });
        let trigger_path = TriggerPath::new(initial, center, &shape, runtime.capture_trigger_paths);
        if admission == ItemAdmission::BreakFragment {
            runtime.break_fragment_count = runtime.break_fragment_count.saturating_add(1);
        }
        let _previous = runtime.entries.insert(
            key,
            BodyEntry {
                admission,
                body,
                collider: collider_handle,
                motion,
                access: if npc_only {
                    ItemAccess::NpcOnly
                } else if admission == ItemAdmission::Ordinary && def.allows_player_pickup() {
                    ItemAccess::PlayerPickup
                } else {
                    ItemAccess::Ordinary
                },
                authored: false,
                dormant: npc_only,
                center,
                interpolation_center,
                radius,
                shape,
                authored_pose: initial,
                dormant_pose: initial,
                reset_group: def.reset_group.as_deref().map(Into::into),
                previous: initial,
                current: initial,
                replica_render: None,
                replica_target: None,
                solver_pose: None,
                trigger_path,
                impact_motion: ImpactMotion::default(),
                impact_cooldown: 0.0,
                release: super::ImpactRelease::Natural,
                release_serial: 0,
                originating_release: super::ImpactRelease::Natural,
                release_source: key,
                release_incident: 0,
                recovery: RecoveryTracker::new(initial),
                water,
            },
        );
        if matches!(admission, ItemAdmission::Ordinary | ItemAdmission::Mounted) {
            runtime.refresh_queries();
        } else {
            runtime.request_fracture_query_refresh();
        }
        Ok(())
    }

    /// Caches a bounded explicit fixed collider independently of movable-body
    /// capacity. Scenery remains in its static render and lighting batches.
    ///
    /// # Errors
    /// Rejects non-fixed/implicit profiles, invalid shapes or transforms and
    /// more than [`MAX_FIXED_PROP_SHAPES`] explicit fixed placements. No
    /// partial insertion occurs.
    pub fn install_fixed_shape(
        &mut self,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.install_fixed_shape_oriented(def, bounds, position, Quat::from_rotation_y(yaw), scale)
    }

    /// Installs fixed scenery at its full original-model-origin orientation.
    ///
    /// # Errors
    /// Rejects invalid rotation or the ordinary fixed-shape limits.
    pub fn install_fixed_shape_oriented(
        &mut self,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        input_rotation: Quat,
        scale: f32,
    ) -> Result<(), String> {
        def.validate()?;
        if def.motion != BodyMotion::Fixed || def.shape.is_none() {
            return Err("fixed scenery requires an explicit fixed shape".into());
        }
        if self.fixed_props.len() >= MAX_FIXED_PROP_SHAPES {
            return Err(format!(
                "explicit fixed physics shape limit reached ({MAX_FIXED_PROP_SHAPES})"
            ));
        }
        let length = input_rotation.length_squared();
        if !position.is_finite()
            || position.abs().max_element() > 100_000.0
            || !input_rotation.is_finite()
            || !length.is_finite()
            || length < 0.000_001
        {
            return Err("fixed physics pose must be finite and within world bounds".into());
        }
        let (shape, center, _) = model_shape(def, bounds, scale)?;
        let rotation = input_rotation.normalize();
        let fixed = FixedPropShape {
            shape,
            position: pose(add(position, rotation.mul_vec3(center)), rotation),
            friction: def.friction,
            restitution: def.restitution,
        };
        if let Some(runtime) = self.runtime.as_mut() {
            fixed.install(&mut runtime.world);
            runtime.static_count = runtime.static_count.saturating_add(1);
        }
        self.fixed_props.push(fixed);
        Ok(())
    }

    /// Installs the level's authored fixed rigid profiles using the same model
    /// bounds and floor-origin transforms in load and compiler validation.
    pub(crate) fn install_level_fixed_props(
        &mut self,
        level: &LevelDef,
        surfaces: &crate::engine::level::LevelSurfaces<'_>,
        catalog: &crate::engine::assets::AssetCatalog,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<(), String> {
        for prop in level
            .props
            .iter()
            .filter(|prop| prop.has_fixed_physics_shape())
        {
            crate::engine::resources::checkpoint()?;
            let Some(definition) = &prop.physics else {
                continue;
            };
            let (min, max) =
                crate::engine::props::rigid_model_bounds(assets, catalog, &prop.model)?;
            let position = Vec3::new(
                prop.x,
                surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
                prop.z,
            );
            self.install_fixed_shape_oriented(
                definition,
                (Vec3::from_array(min), Vec3::from_array(max)),
                position,
                prop.orientation(),
                prop.scale,
            )?;
        }
        Ok(())
    }

    /// Retains an authored movable item exactly at its saved pose until pickup,
    /// a gameplay activation or an active dynamic body's meaningful impact.
    /// Fixed definitions remain permanently fixed; no map opt-in is required.
    ///
    /// # Errors
    /// Returns the same bounded validation, duplicate and capacity errors as spawn.
    pub fn spawn_authored(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_authored_oriented(
            key,
            def,
            bounds,
            position,
            Quat::from_rotation_y(yaw),
            scale,
        )
    }

    /// Preserves a saved full pose, dormant until the existing activation paths.
    ///
    /// # Errors
    /// Returns bounded pose, duplicate and capacity validation errors.
    pub fn spawn_authored_oriented(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        rotation: Quat,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_oriented(key, def, bounds, position, rotation, scale)?;
        if let Some(runtime) = self.runtime.as_mut() {
            if let Some(entry) = runtime.entries.get_mut(&key) {
                entry.authored = true;
            }
            runtime.restore_authored_body(key);
        }
        Ok(())
    }

    /// Adds an item only when its actual physical shape has clear space. This
    /// is the bounded `/give` path; authored placements use `spawn_authored`.
    ///
    /// # Errors
    /// Returns the regular spawn errors or a blocked-placement error. An
    /// overlapping candidate is removed before returning, preserving capacity.
    pub fn spawn_if_clear(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn(key, def, bounds, position, yaw, scale)?;
        let blocked = self.runtime.as_ref().is_some_and(|runtime| {
            let Some(entry) = runtime.entries.get(&key) else {
                return true;
            };
            let Some(body) = runtime.world.bodies.get(entry.body) else {
                return true;
            };
            let filter = query_filter().exclude_collider(entry.collider);
            runtime
                .world
                .intersect_shape(*body.position(), entry.shape.as_ref(), filter)
                .next()
                .is_some()
        });
        if blocked {
            let _removed = self.remove(key);
            return Err("physics spawn is blocked by another body or world geometry".into());
        }
        Ok(())
    }

    /// Places a dormant movable body at the player, checking its full shape
    /// against scenery, doors and other items. Only the player is excluded.
    ///
    /// # Errors
    /// Rejects fixed profiles, ordinary spawn failures and penetrating poses.
    /// A rejected candidate is removed without leaving occupied body capacity.
    pub fn spawn_dormant_if_clear(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        if !def.motion.is_movable() {
            return Err("dormant placement requires a movable physics profile".into());
        }
        self.spawn_authored(key, def, bounds, position, yaw, scale)?;
        let blocked = self.runtime.as_ref().is_none_or(|runtime| {
            let Some(entry) = runtime.entries.get(&key) else {
                return true;
            };
            let Some(body) = runtime.world.bodies.get(entry.body) else {
                return true;
            };
            let filter = query_filter()
                .exclude_collider(entry.collider)
                .exclude_rigid_body(runtime.player);
            runtime
                .world
                .intersect_shape(*body.position(), entry.shape.as_ref(), filter)
                .any(|(_, collider)| {
                    // Contact within the solver's millimetre-scale floor
                    // tolerance is allowed; actual overlap remains blocked.
                    !shape_contact(
                        body.position(),
                        entry.shape.as_ref(),
                        collider.position(),
                        collider.shape(),
                        0.0,
                    )
                    .is_ok_and(|contact| {
                        let tolerance = if collider.parent().is_none() {
                            0.002
                        } else {
                            1.0e-5
                        };
                        contact.is_none_or(|point| point.dist >= -tolerance)
                    })
                })
        });
        if blocked {
            let _removed = self.remove(key);
            return Err("dormant placement is blocked by another body or world geometry".into());
        }
        Ok(())
    }

    /// Whether this key owns a live item body, including dormant or held items.
    #[must_use]
    pub fn contains_body(&self, key: u64) -> bool {
        self.body_motion(key).is_some()
    }

    /// Configured motion, independent of temporary held or dormant solver type.
    #[must_use]
    pub fn body_motion(&self, key: u64) -> Option<BodyMotion> {
        let runtime = self.runtime.as_ref()?;
        let entry = runtime.entries.get(&key)?;
        let _body = runtime.world.bodies.get(entry.body)?;
        Some(entry.motion)
    }

    /// Existing movable-body keys in stable order; fixed scenery is excluded.
    #[must_use]
    pub fn removable_keys(&self) -> Vec<u64> {
        self.runtime.as_ref().map_or_else(Vec::new, |runtime| {
            runtime
                .entries
                .iter()
                .filter_map(|(&key, entry)| {
                    (entry.motion.is_movable() && !entry.is_mount()).then_some(key)
                })
                .collect()
        })
    }

    /// Console removal boundary: immutable fixed profiles cannot be removed.
    pub fn remove_movable(&mut self, key: u64) -> bool {
        self.body_motion(key).is_some_and(BodyMotion::is_movable) && self.remove(key)
    }

    /// Transfers only the currently held body. A wrong/stale key leaves both
    /// ownership and solver state unchanged; removal clears the player's hold.
    pub fn transfer_held(&mut self, key: u64) -> bool {
        self.held() == Some(key) && self.remove(key)
    }

    /// Removes one body, including a held body, without leaving solver handles.
    pub fn remove(&mut self, key: u64) -> bool {
        if self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.entries.get(&key))
            .is_some_and(BodyEntry::is_mount)
        {
            return false;
        }
        let fragments = self
            .runtime
            .as_mut()
            .and_then(|r| r.breakables.remove(&key))
            .map_or_else(Vec::new, |house| house.pieces);
        for part in fragments {
            if self.remove(part)
                && let Some(runtime) = self.runtime.as_mut()
            {
                runtime.retired_break_parts.push(part);
            }
        }
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        let Some(entry) = runtime.entries.remove(&key) else {
            return false;
        };
        if entry.admission == ItemAdmission::BreakFragment {
            runtime.break_fragment_count = runtime.break_fragment_count.saturating_sub(1);
        } else if entry.admission == ItemAdmission::PistolCasing {
            runtime.pistol_casings.retain(|(casing, _)| *casing != key);
        }
        let _removed = runtime.world.remove_body(entry.body);
        runtime.contact_onsets.remove_collider(entry.collider);
        runtime.frame_contacts.remove(key);
        runtime
            .impacts
            .retain(|impact| impact.event.key != key && impact.event.other_key != Some(key));
        if runtime.held.as_ref().is_some_and(|held| held.key == key) {
            runtime.restore_carry_contacts();
            runtime.held = None;
        }
        true
    }

    /// Restores existing group members to their authored model-origin poses.
    /// All destinations are checked before any pose, held state or velocity is
    /// changed. Unrelated bodies and their solver history remain untouched.
    ///
    /// # Errors
    /// Rejects malformed/unknown groups or a destination blocked by the live
    /// player, a door or an unrelated body. Authored members retain their
    /// original static-world placement; explicit runtime spawns also check
    /// world geometry. Group scattering is ignored.
    pub fn reset_group(&mut self, group: &str) -> Result<ResetReport, String> {
        self.reset_group_with_keys(group).map(|(report, _)| report)
    }

    /// Return the exact sorted body keys committed by this reset for replication.
    pub(crate) fn reset_group_with_keys(
        &mut self,
        group: &str,
    ) -> Result<(ResetReport, Vec<u64>), String> {
        validate_reset_group(group)?;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or("physics reset group has no bodies")?;
        let keys: Vec<u64> = runtime
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                (entry.reset_group.as_deref() == Some(group)).then_some(key)
            })
            .collect();
        if keys.is_empty() {
            return Err(format!("physics reset group '{group}' has no bodies"));
        }
        runtime.refresh_queries();
        let mut exclusions = keys.clone();
        for key in &keys {
            if let Some(house) = runtime.breakables.get(key) {
                exclusions.extend(house.pieces.iter().copied());
            }
        }
        exclusions.sort_unstable();
        runtime.validate_reset_destinations_with_exclusions(&keys, &exclusions)?;
        let released_held = runtime
            .held
            .as_ref()
            .map(|held| held.key)
            .filter(|key| keys.binary_search(key).is_ok());
        for &key in &keys {
            let _released = runtime.shared_releases.remove(&key);
            runtime.restore_authored_body(key);
        }
        if released_held.is_some() {
            runtime.restore_carry_contacts();
            runtime.held = None;
        }
        for &key in &keys {
            runtime.clear_item_contacts(key);
        }
        runtime.refresh_queries();
        let mut fragments = Vec::new();
        for key in &keys {
            if let Some(house) = runtime.breakables.get_mut(key) {
                house.pending = false;
                fragments.append(&mut house.pieces);
            }
        }
        for part in fragments {
            if self.remove(part)
                && let Some(active) = self.runtime.as_mut()
            {
                active.retired_break_parts.push(part);
            }
        }
        if let Some(active) = self.runtime.as_mut() {
            active.populate_counts(&mut self.stats);
        }
        let report = ResetReport {
            reset_count: keys.len(),
            released_held,
        };
        Ok((report, keys))
    }

    /// Restore the complete admitted item layout in one run reset. Current
    /// runtime placements and holds cannot veto a return to the authored poses.
    pub(crate) fn restore_authored_layout(&mut self) -> Result<Vec<u64>, String> {
        let Some(runtime) = self.runtime.as_mut() else {
            return Ok(Vec::new());
        };
        let mut authored = Vec::new();
        let mut removed = Vec::new();
        for (&key, entry) in &runtime.entries {
            if entry.authored || entry.is_mount() {
                if runtime.world.bodies.get(entry.body).is_none()
                    || runtime.world.colliders.get(entry.collider).is_none()
                {
                    return Err("A body from the authored physics layout is missing".into());
                }
                authored.push((key, entry.is_mount()));
            } else {
                removed.push(key);
            }
        }
        removed.append(&mut runtime.retired_break_parts);
        runtime.restore_carry_contacts();
        runtime.held = None;
        runtime.shared_releases.clear();
        for (key, mounted) in authored {
            if mounted {
                runtime.restore_mount(key);
            } else {
                runtime.restore_authored_body(key);
                if let Some(entry) = runtime.entries.get_mut(&key) {
                    entry.release = super::ImpactRelease::Natural;
                    entry.originating_release = super::ImpactRelease::Natural;
                    entry.release_serial = 0;
                    entry.release_source = key;
                    entry.release_incident = 0;
                }
                runtime.clear_item_contacts(key);
            }
            if let Some(record) = runtime.breakables.get_mut(&key) {
                record.pieces.clear();
                record.restore_contact(super::ImpactRelease::Natural, 0, false);
            }
        }
        runtime.previous_player = None;
        runtime.last_player = None;
        runtime.control_player = None;
        runtime.control_remainder = 0.0;
        runtime.player_velocity = Vec3::ZERO;
        runtime.carry_follow_velocity = Vec3::ZERO;
        runtime.recovery = RecoveryState::default();
        self.pending_player = None;
        self.accumulator = 0.0;
        self.simulation = SimulationState::default();
        self.stats = PhysicsStats::default();
        for &key in &removed {
            let _removed = self.remove(key);
        }
        if let Some(active) = self.runtime.as_mut() {
            active.refresh_queries();
            active.populate_counts(&mut self.stats);
        }
        Ok(removed)
    }

    /// Finds solid support within 7.5 cm of a posed item before transfer.
    pub(crate) fn transferred_support_pose(
        &self,
        definition: &PhysicsDef,
        bounds: (Vec3, Vec3),
        scale: f32,
        input: ItemPose,
    ) -> Option<ItemPose> {
        const REACH: f32 = 0.075;
        let item_pose = validated_item_pose(input, 1.0e-10)?;
        let runtime = self.runtime.as_ref()?;
        let (shape, center, _) = model_shape(definition, bounds, scale).ok()?;
        let raised = add(item_pose.position, scaled(Vec3::Y, REACH));
        let start = pose(
            add(raised, item_pose.rotation.mul_vec3(center)),
            item_pose.rotation,
        );
        let mut filter = query_filter();
        filter.flags |= QueryFilterFlags::ONLY_FIXED;
        let (_, hit) = runtime.world.cast_shape(
            &start,
            -Vector::Y,
            shape.as_ref(),
            ShapeCastOptions {
                max_time_of_impact: 2.0 * REACH,
                target_distance: 0.001,
                ..ShapeCastOptions::default()
            },
            filter,
        )?;
        (hit.normal1.y >= 0.65 && hit.time_of_impact > 0.0).then_some(ItemPose {
            position: subtract(raised, scaled(Vec3::Y, hit.time_of_impact)),
            rotation: item_pose.rotation,
        })
    }

    /// Reintroduces an NPC-owned original body at its visible pose, preserving
    /// the original authored reset destination and key. No prop is cloned.
    /// # Errors
    /// Returns admission/pose errors; a failed live placement removes the new body.
    pub fn restore_transferred(
        &mut self,
        key: u64,
        definition: &PhysicsDef,
        bounds: (Vec3, Vec3),
        authored: ItemPose,
        live: ItemPose,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_authored_oriented(
            key,
            definition,
            bounds,
            authored.position,
            authored.rotation,
            scale,
        )?;
        let restored = if definition.npc_only_movement {
            self.restore_npc_placed_pose(key, live)
        } else {
            self.set_dynamic_pose(key, live)
        };
        if !restored {
            let _removed = self.remove(key);
            return Err("Cannot restore transferred item at its live pose".into());
        }
        Ok(())
    }

    /// Restores a released NPC-only prop in a returning level.
    pub(crate) fn restore_npc_placed_pose(&mut self, key: u64, input: ItemPose) -> bool {
        let Some(target) = validated_item_pose(input, 1.0e-10) else {
            return false;
        };
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        if !runtime
            .entries
            .get(&key)
            .is_some_and(BodyEntry::npc_only_movement)
        {
            return false;
        }
        runtime.restore_resting_pose(key, target);
        runtime.refresh_queries();
        true
    }

    pub(crate) fn npc_placed_pose(&self, key: u64) -> Option<ItemPose> {
        self.runtime.as_ref()?.entries.get(&key)?.npc_placed_pose()
    }

    /// Prescribes a kinematic body's next model-origin pose. Dynamic and fixed
    /// bodies cannot be teleported through this external-motion seam.
    pub fn set_kinematic_pose(&mut self, key: u64, target: ItemPose) -> bool {
        let quaternion_length = target.rotation.length_squared();
        if !target.position.is_finite()
            || target.position.abs().max_element() > 100_000.0
            || !target.rotation.is_finite()
            || !quaternion_length.is_finite()
            || quaternion_length < 1.0e-10
        {
            return false;
        }
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        let Some(entry) = runtime.entries.get(&key) else {
            return false;
        };
        if entry.motion != BodyMotion::Kinematic {
            return false;
        }
        let handle = entry.body;
        let center = entry.center;
        if !runtime.activate_key(key) {
            return false;
        }
        let Some(body) = runtime.world.bodies.get_mut(handle) else {
            return false;
        };
        let rotation = target.rotation.normalize();
        body.set_next_kinematic_position(pose(
            add(target.position, rotation.mul_vec3(center)),
            rotation,
        ));
        true
    }

    /// Repositions a dynamic, unheld body for explicit developer acceptance
    /// tooling. Normal gameplay uses contacts, carrying and release instead.
    /// Invalid transforms and held/fixed/kinematic bodies are rejected.
    pub fn set_fixture_pose(&mut self, key: u64, target: ItemPose) -> bool {
        self.set_dynamic_pose(key, target)
    }

    fn set_dynamic_pose(&mut self, key: u64, input: ItemPose) -> bool {
        let Some(target) = validated_item_pose(input, 1.0e-10) else {
            return false;
        };
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        if runtime.held.as_ref().is_some_and(|held| held.key == key) {
            return false;
        }
        let Some(entry) = runtime.entries.get(&key) else {
            return false;
        };
        if entry.motion != BodyMotion::Dynamic {
            return false;
        }
        let handle = entry.body;
        let center = entry.center;
        if !runtime.activate_key(key) {
            return false;
        }
        let Some(body) = runtime.world.bodies.get_mut(handle) else {
            return false;
        };
        body.set_position(
            pose(
                add(target.position, target.rotation.mul_vec3(center)),
                target.rotation,
            ),
            true,
        );
        body.set_linvel(Vector::ZERO, true);
        body.set_angvel(Vector::ZERO, true);
        runtime.world.wake_up(handle, true);
        runtime.refresh_queries();
        runtime.update_poses();
        if let Some(updated_entry) = runtime.entries.get_mut(&key) {
            updated_entry.previous = updated_entry.current;
        }
        true
    }

    /// Sets a dynamic, unheld body's motion for explicit developer comparisons.
    /// Both finite velocity magnitudes are bounded at 20 in SI units.
    pub fn set_fixture_velocity(&mut self, key: u64, linear: Vec3, angular: Vec3) -> bool {
        if !linear.is_finite()
            || !angular.is_finite()
            || linear.length() > 20.0
            || angular.length() > 20.0
        {
            return false;
        }
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        if runtime.held.as_ref().is_some_and(|held| held.key == key) {
            return false;
        }
        let Some(entry) = runtime.entries.get(&key) else {
            return false;
        };
        if entry.motion != BodyMotion::Dynamic {
            return false;
        }
        let handle = entry.body;
        if !runtime.activate_key(key) {
            return false;
        }
        let Some(body) = runtime.world.bodies.get_mut(handle) else {
            return false;
        };
        body.set_linvel(vector(linear), true);
        body.set_angvel(vector(angular), true);
        runtime.world.wake_up(handle, true);
        true
    }

    /// Mirrors unscaled controller time and advances bounded scaled world time.
    /// Invalid or negative frame intervals perform no work. Carrying continues
    /// through an explicit pause or zero scale, using swept geometry alone.
    pub fn step(&mut self, delta: f32, player: PlayerContext, doors: &[DoorCollider]) {
        self.step_with_player_velocity(delta, player, doors, Vec3::ZERO);
    }

    fn step_budget(&mut self, delta: f32) -> f32 {
        self.belt_frame_seconds
            .take()
            .filter(|_| !self.simulation.paused)
            .unwrap_or_else(|| self.scaled_delta(delta))
    }

    /// Supplies resolved controller velocity for direct hand following.
    /// Drop velocity still comes from measured player displacement.
    pub(crate) fn step_with_player_velocity(
        &mut self,
        delta: f32,
        player: PlayerContext,
        doors: &[DoorCollider],
        player_velocity: Vec3,
    ) {
        self.stats = PhysicsStats::default();
        let world_delta = self.step_budget(delta);
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        let command_origin = runtime.restore_command_carry_pose();
        runtime.begin_frame(&mut self.stats);
        if !delta.is_finite() || delta <= 0.0 || !player.valid() {
            return;
        }
        let started = Instant::now();
        let interval = world_delta.min(MAX_FRAME_SECONDS);
        let control_interval = delta.min(MAX_FRAME_SECONDS);
        self.stats.clamped_seconds = world_delta - interval;
        runtime.player_velocity = runtime
            .previous_player
            .map_or(Vec3::ZERO, |previous| {
                scaled(subtract(player.feet, previous), 1.0 / delta)
            })
            .clamp_length_max(2.0);
        runtime.previous_player = Some(player.feet);
        let previous_control = runtime.control_player.unwrap_or(player);
        runtime.control_player = Some(player);
        runtime.last_player = Some(player);
        runtime.update_player(player);
        runtime.update_doors(doors, interval <= 0.0);
        runtime.refresh_dirty_queries();
        runtime.resume_shared_releases();
        if interval > 0.0 {
            runtime.activate_player_contacts();
            runtime.activate_tread_contacts();
        }
        if runtime.ragdolls.is_empty()
            && !runtime.entries.values().any(|entry| {
                entry.motion.is_movable() && !entry.dormant && !entry.recovery.suspended
            })
        {
            self.stats.step_millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
            return;
        }
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        runtime.configure_solver_pool(interval);
        let previous_accumulator = self.accumulator;
        self.accumulator += interval;
        let mut remaining = self.accumulator;
        let mut planned_steps = 0_u16;
        while remaining + 1.0e-7 >= FIXED_STEP && usize::from(planned_steps) < MAX_SUBSTEPS {
            remaining = (remaining - FIXED_STEP).max(0.0);
            planned_steps = planned_steps.saturating_add(1);
        }
        runtime.carry_follow_velocity = player_velocity;
        if interval <= 0.0 {
            runtime.control_remainder = 0.0;
            runtime.accept_held_preview();
            runtime.advance_held(player, control_interval, true);
        } else if planned_steps > 0 {
            // Sample this control segment where each fixed tick ends. Ordinary
            // fractional frames never overwrite kinematic motion history.
            // A swept command preview establishes that this carry motion
            // used bounded controller time even when wall time exceeded it.
            // Keep the existing discontinuity guard for other callers.
            let continuous = command_origin.is_some_and(|origin| {
                origin.feet == previous_control.feet && origin.eye == previous_control.eye
            });
            let sample_delta = if continuous { control_interval } else { delta };
            let mut tick_time = FIXED_STEP - previous_accumulator;
            let mut previous_alpha = 0.0;
            for _ in 0..planned_steps {
                let alpha = (tick_time / interval).clamp(0.0, 1.0);
                let sample = previous_control.sample(player, alpha, sample_delta);
                let carry_delta =
                    (alpha - previous_alpha).mul_add(control_interval, runtime.control_remainder);
                runtime.control_remainder = 0.0;
                runtime.update_player(sample);
                runtime.refresh_dirty_queries();
                runtime.activate_player_contacts();
                runtime.advance_held(sample, carry_delta.max(f32::EPSILON), false);
                runtime.advance_world(
                    &self.recovery_space,
                    &self.water,
                    &self.surface_materials,
                    &mut self.stats,
                    alpha,
                    self.contact_history,
                );
                self.simulation.fixed_steps = self.simulation.fixed_steps.saturating_add(1);
                previous_alpha = alpha;
                tick_time += FIXED_STEP;
            }
            runtime.control_remainder = (1.0 - previous_alpha) * control_interval;
            self.accumulator = remaining;
            // Rapier publishes solved body bounds. Only an out-of-step player
            // change needs publishing before previews and release checks.
            runtime.update_player(player);
            runtime.refresh_dirty_queries();
            if runtime.control_remainder > f32::EPSILON {
                runtime.preview_held(player, runtime.control_remainder);
            }
        } else {
            runtime.control_remainder += control_interval;
            runtime.preview_held(player, control_interval);
        }
        self.stats.auto_dropped_held = self.auto_drop_obstructed(player);
        if let Some(updated) = self.runtime.as_ref() {
            updated.populate_counts(&mut self.stats);
        }
        self.stats.step_millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
    }

    /// Immediately advances exactly one fixed world interval, then stays paused.
    /// Explicit steps ignore time scale and discard old fractional solver time.
    /// Player/carry control receives no synthetic movement from a world step.
    ///
    /// # Errors
    /// Rejects an invalid controller context without changing simulation state.
    pub fn step_once(
        &mut self,
        player: PlayerContext,
        doors: &[DoorCollider],
    ) -> Result<(), String> {
        if !player.valid() {
            return Err("single step requires a finite, valid player context".into());
        }
        self.pause();
        self.sync_context(player, doors);
        self.stats = PhysicsStats::default();
        if let Some(runtime) = self.runtime.as_mut() {
            let started = Instant::now();
            runtime.control_player = Some(player);
            runtime.begin_frame(&mut self.stats);
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            runtime.configure_solver_pool(FIXED_STEP);
            runtime.advance_world(
                &self.recovery_space,
                &self.water,
                &self.surface_materials,
                &mut self.stats,
                1.0,
                self.contact_history,
            );
            runtime.populate_counts(&mut self.stats);
            self.stats.step_millis = started.elapsed().as_secs_f64() * 1_000.0_f64;
        }
        self.simulation.fixed_steps = self.simulation.fixed_steps.saturating_add(1);
        self.publish_current_poses();
        Ok(())
    }

    /// Publishes live door/player poses for an interaction query without
    /// advancing solver time or deriving velocity from the synchronization.
    pub fn sync_context(&mut self, player: PlayerContext, doors: &[DoorCollider]) {
        if !player.valid() {
            return;
        }
        let Some(runtime) = self.runtime.as_mut() else {
            self.pending_player = Some(player);
            self.pending_doors.clear();
            self.pending_doors.extend_from_slice(doors);
            return;
        };
        runtime.last_player = Some(player);
        if runtime.control_player.is_none() {
            runtime.control_player = Some(player);
        }
        runtime.update_player(player);
        runtime.update_doors(doors, true);
        runtime.refresh_dirty_queries();
    }

    /// Mirrors gameplay enable/disable actions onto the resolved water used by
    /// rigid items. Unchanged flags allocate nothing and do not disturb sleep;
    /// authored dormant bodies remain dormant when a volume changes.
    pub fn sync_water(&mut self, water: &WaterVolumes) {
        let changed = self
            .water
            .volumes()
            .iter()
            .zip(water.volumes())
            .any(|(current, incoming)| current.enabled != incoming.enabled);
        if !changed {
            return;
        }
        for (index, incoming) in water.volumes().iter().enumerate() {
            let _changed = self.water.set_enabled(index, incoming.enabled);
        }
        if let Some(runtime) = self.runtime.as_mut() {
            runtime.wake_changed_water();
        }
    }

    /// Latch the shared frame power and budget. On solver steps, exact tread
    /// contacts govern wake-up and traction, including on power changes.
    pub(crate) fn sync_escalators(
        &mut self,
        escalators: &[crate::engine::escalator::Escalator],
        frame_seconds: f32,
    ) {
        self.belt_frame_seconds = (!escalators.is_empty()).then_some(frame_seconds);
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        let ticking = frame_seconds > 0.0 && !self.simulation.paused;
        runtime.floor_contacts.sync_escalators(escalators, ticking);
    }

    /// Exact live solver shape bounds, excluding temporal trigger envelopes.
    #[must_use]
    pub fn body_bounds(&self, key: u64) -> Option<(Vec3, Vec3)> {
        let runtime = self.runtime.as_ref()?;
        let entry = runtime.entries.get(&key)?;
        let body = runtime.world.bodies.get(entry.body)?;
        let bounds = entry.shape.compute_aabb(body.position());
        Some((point(bounds.mins), point(bounds.maxs)))
    }

    /// Exact upright NPC clearance against the prepared/live rigid world.
    /// The rider is checked separately; floor contact within solver slop is legal.
    #[must_use]
    pub fn passenger_space_clear(&self, feet: Vec3, height: f32, radius: f32) -> bool {
        if !feet.is_finite()
            || !height.is_finite()
            || !radius.is_finite()
            || height <= 0.0
            || radius <= 0.0
        {
            return false;
        }
        let Some(runtime) = self.runtime.as_ref() else {
            return true;
        };
        let shape = SharedShape::cylinder(height * 0.5, radius);
        let target = pose(
            Vec3::new(feet.x, height.mul_add(0.5, feet.y), feet.z),
            Quat::IDENTITY,
        );
        runtime
            .world
            .intersect_shape(
                target,
                shape.as_ref(),
                query_filter().exclude_rigid_body(runtime.player),
            )
            .all(|(_, other)| {
                shape_contact(
                    &target,
                    shape.as_ref(),
                    other.position(),
                    other.shape(),
                    0.0,
                )
                .is_ok_and(|contact| contact.is_none_or(|c| c.dist >= -0.004))
            })
    }

    /// Selects swept history before stepping. Changing consumers also seeds
    /// the new mode at the current pose, without replaying a discarded sweep.
    pub(crate) fn set_capture_trigger_paths(&mut self, capture: bool) {
        if self.capture_trigger_paths == capture {
            return;
        }
        self.capture_trigger_paths = capture;
        if let Some(runtime) = self.runtime.as_mut() {
            runtime.capture_trigger_paths = capture;
            runtime.reset_trigger_paths();
        }
    }

    #[must_use]
    pub(crate) const fn captures_trigger_paths(&self) -> bool {
        self.capture_trigger_paths
    }

    /// Visits live movable collision bounds in stable key order.
    /// Paths retain every fixed substep and the latest carried position, so
    /// trigger checks see turns and reversals between rendered frames.
    pub fn for_each_trigger_body(&mut self, mut visit: impl FnMut(ItemTriggerBody)) {
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        for (path, physical, bounds) in runtime.observed_items() {
            visit(path.snapshot(physical, bounds));
        }
    }

    /// Publishes current state without materializing or copying any path arrays.
    pub(crate) fn physical_bodies(&mut self) -> impl Iterator<Item = ItemPhysicalBody> + '_ {
        self.runtime
            .iter_mut()
            .flat_map(|runtime| runtime.observed_items().map(|(_, physical, _)| physical))
    }

    /// Exact authored floor identity at a supported position. Room/storey,
    /// ramp, stair, region and patch precedence matches the floor sampler.
    /// Water and prop-top support are owned by their separate world systems.
    #[must_use]
    pub fn floor_material_at(&self, position: Vec3) -> Option<&str> {
        self.surface_materials.at(position)
    }

    /// Exact shape penetration for authoring diagnostics. Resting contact at
    /// zero distance is not penetration. Does not wake or modify the body.
    #[must_use]
    pub fn body_penetration_depth(&self, key: u64) -> Option<f32> {
        let runtime = self.runtime.as_ref()?;
        let entry = runtime.entries.get(&key)?;
        let body = runtime.world.bodies.get(entry.body)?;
        let filter = query_filter()
            .exclude_collider(entry.collider)
            .exclude_rigid_body(runtime.player);
        Some(
            runtime
                .world
                .intersect_shape(*body.position(), entry.shape.as_ref(), filter)
                .filter_map(|(_, other)| {
                    shape_contact(
                        body.position(),
                        entry.shape.as_ref(),
                        other.position(),
                        other.shape(),
                        0.0,
                    )
                    .ok()
                    .flatten()
                    .map(|contact| (-contact.dist).max(0.0))
                })
                .fold(0.0, f32::max),
        )
    }
    #[must_use]
    pub fn body_is_dormant(&self, key: u64) -> bool {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.entries.get(&key))
            .is_some_and(|entry| entry.dormant)
    }

    /// Current physical shape center for targeting and developer inspection.
    #[must_use]
    pub fn body_center(&self, key: u64) -> Option<Vec3> {
        let runtime = self.runtime.as_ref()?;
        let entry = runtime.entries.get(&key)?;
        runtime
            .world
            .bodies
            .get(entry.body)
            .map(|body| point(body.translation()))
    }

    /// Conservative current solver bounds for live solid items.
    pub fn navigation_obstacles(&self) -> impl Iterator<Item = WallAabb> + '_ {
        self.item_obstacles().map(|(_, bounds, _)| bounds)
    }

    /// The solver key, current box, and whether each live item blocks NPC locomotion.
    /// A held body retains its authored motion type while driven kinematically.
    pub(crate) fn item_obstacles(&self) -> impl Iterator<Item = (u64, WallAabb, bool)> + '_ {
        self.runtime.iter().flat_map(|runtime| {
            let held = runtime.held.as_ref().map(|held| held.key);
            runtime.entries.iter().filter_map(move |(key, entry)| {
                let collider = runtime.world.colliders.get(entry.collider)?;
                if !collider.is_enabled() || collider.is_sensor() {
                    return None;
                }
                let bounds = collider.compute_aabb();
                let blocks_npc = entry.motion != BodyMotion::Dynamic || held == Some(*key);
                Some((
                    *key,
                    WallAabb::with_y(
                        bounds.mins.x,
                        bounds.mins.y,
                        bounds.mins.z,
                        bounds.maxs.x - bounds.mins.x,
                        bounds.maxs.y - bounds.mins.y,
                        bounds.maxs.z - bounds.mins.z,
                    ),
                    blocks_npc,
                ))
            })
        })
    }

    #[must_use]
    pub const fn stats(&self) -> PhysicsStats {
        self.stats
    }

    /// Drains the bounded contact-onset seam, preserving its allocated storage.
    pub fn drain_impacts(&mut self, mut visit: impl FnMut(ImpactEvent)) {
        self.drain_impact_audio(|event, _| visit(event));
    }

    pub(crate) fn drain_impact_audio(&mut self, mut visit: impl FnMut(ImpactEvent, ImpactAudio)) {
        if let Some(runtime) = self.runtime.as_mut() {
            for impact in runtime.impacts.drain(..) {
                visit(impact.event, impact.audio);
            }
        }
    }

    /// Allocating diagnostic convenience; runtime consumers drain in place.
    #[must_use]
    pub fn take_impacts(&mut self) -> Vec<ImpactEvent> {
        self.runtime.as_mut().map_or_else(Vec::new, |runtime| {
            runtime
                .impacts
                .drain(..)
                .map(|impact| impact.event)
                .collect()
        })
    }

    /// Selects history to collect during subsequent regular or explicit steps.
    /// Changing demand does not discard the previous step's history.
    pub const fn set_contact_history(&mut self, demand: ContactHistory) {
        self.contact_history = demand;
    }

    /// Item-only solver contacts accumulated across the latest frame's fixed
    /// steps if pair history was requested, in stable key order (at most 256).
    #[must_use]
    pub fn contact_pairs(&self) -> Vec<[u64; 2]> {
        self.runtime
            .as_ref()
            .map_or_else(Vec::new, |runtime| runtime.frame_contacts.pairs())
    }
    /// At most 256 finite positive item-pair maxima, in stable key order.
    /// Empty when the latest frame did not request impulse history.
    #[must_use]
    pub fn contact_impulses(&self) -> Vec<ContactImpulse> {
        self.runtime
            .as_ref()
            .map_or_else(Vec::new, |runtime| runtime.frame_contacts.impulses())
    }
}

impl PlayerContext {
    fn sample(self, next: Self, alpha: f32, delta: f32) -> Self {
        let yaw_delta = next.yaw - self.yaw;
        // Resets, teleports and form changes are prescribed discontinuities,
        // not a swept player journey through the intervening world.
        if delta > MAX_FRAME_SECONDS
            || self.feet.distance_squared(next.feet) > 4.0
            || self.eye.distance_squared(next.eye) > 4.0
            || !yaw_delta.is_finite()
            || self.active != next.active
            || (self.height - next.height).abs() > 1.0e-4
            || (self.half - next.half).abs() > 1.0e-4
        {
            return next;
        }
        let yaw = yaw_delta
            .sin()
            .atan2(yaw_delta.cos())
            .mul_add(alpha, self.yaw);
        let view = self
            .view
            .try_normalize()
            .zip(next.view.try_normalize())
            .map_or(next.view, |(start, end)| start.slerp(end, alpha));
        let sampled = Self {
            eye: self.eye.lerp(next.eye, alpha),
            feet: self.feet.lerp(next.feet, alpha),
            view,
            yaw,
            ..next
        };
        if sampled.valid() { sampled } else { next }
    }

    pub(super) fn valid(self) -> bool {
        self.eye.is_finite()
            && self.feet.is_finite()
            && self.view.is_finite()
            && self.yaw.is_finite()
            && self.height.is_finite()
            && self.height >= 0.06
            && self.height <= 4.0
            && self.half.is_finite()
            && (0.03..=3.0).contains(&self.half)
    }
}

impl Runtime {
    fn begin_frame(&mut self, stats: &mut PhysicsStats) {
        self.frame_contacts.clear();
        self.reset_trigger_paths();
        stats.body_count = self.owned_body_count();
        stats.static_colliders = self.static_count;
        self.populate_counts(stats);
    }

    fn observed_items(
        &mut self,
    ) -> impl Iterator<Item = (&TriggerPath, ItemPhysicalBody, TriggerBounds)> {
        let held = self.held.as_ref().map(|item| item.key);
        let bodies = &self.world.bodies;
        self.entries.iter_mut().filter_map(move |(&key, entry)| {
            if !entry.motion.is_movable() || entry.recovery.suspended {
                return None;
            }
            let bounds = entry.trigger_path.current_bounds(
                entry.current,
                entry.center,
                &entry.shape,
                entry.radius,
            );
            let mut physical = bounds.physical(key, entry.current);
            physical.release = Some(super::ReleaseIdentity {
                key,
                generation: entry.release_serial,
                kind: entry.originating_release,
            });
            physical.held = held == Some(key);
            physical.sleeping = entry.npc_placed_pose().is_some()
                || (entry.motion == BodyMotion::Dynamic
                    && !entry.dormant
                    && bodies
                        .get(entry.body)
                        .is_some_and(rapier3d::prelude::RigidBody::is_sleeping));
            Some((&entry.trigger_path, physical, bounds))
        })
    }

    fn reset_trigger_paths(&mut self) {
        for entry in self.entries.values_mut() {
            entry.reset_trigger_path(self.capture_trigger_paths);
        }
    }

    fn advance_world(
        &mut self,
        recovery_space: &RecoverySpace,
        water: &WaterVolumes,
        surface_materials: &SurfaceMaterials,
        stats: &mut PhysicsStats,
        frame_fraction: f32,
        contact_history: ContactHistory,
    ) {
        stats.recovered_bodies = stats
            .recovered_bodies
            .saturating_add(self.recover_escaped(recovery_space, 0.0));
        for entry in self.entries.values_mut() {
            entry.previous = entry.current;
        }
        self.update_ragdolls(true);
        self.apply_water(water);
        self.activate_impacts();
        self.contact_solver.configure(
            &mut self.world,
            &self.entries,
            self.held.as_ref().map(|held| held.key),
        );
        self.prepare_impact_step();
        let held = self.held.as_ref().map(|held| held.key);
        for (&key, record) in &mut self.breakables {
            if record.is_bottle()
                && record.pieces.is_empty()
                && let Some(entry) = self.entries.get(&key)
            {
                if held == Some(key) || entry.dormant || entry.recovery.suspended {
                    record.reset_fall();
                } else {
                    record.sample_fall(entry.impact_motion.center.y);
                }
            }
        }
        let bottle_listener = prop_fracture::bottle_contacts::Step::new(
            &self.entries,
            &self.breakables,
            held,
            (self.player_collider, self.player_velocity),
        );
        self.world
            .step_with_events(&self.floor_contacts, &bottle_listener);
        let mut bottle_contacts = bottle_listener.finish();
        self.update_poses();
        self.update_ragdolls(false);
        stats.recovered_bodies = stats
            .recovered_bodies
            .saturating_add(self.recover_escaped(recovery_space, FIXED_STEP));
        prop_fracture::bottle_contacts::commit_witnesses(
            &mut bottle_contacts,
            &mut self.breakables,
            &self.entries,
        );
        self.collect_impacts(surface_materials, &bottle_contacts, contact_history);
        self.collect_missed_bottle_impacts(surface_materials, &mut bottle_contacts);
        if self.capture_trigger_paths {
            for entry in self.entries.values_mut() {
                entry.trigger_path.record(
                    entry.current,
                    entry.center,
                    &entry.shape,
                    frame_fraction,
                );
            }
        } else {
            // Non-trigger observers still use the conservative envelope of
            // a turn, even when it returns to its starting orientation.
            for entry in self.entries.values_mut() {
                entry.trigger_path.record_rotation(entry.current.rotation);
            }
        }
        stats.substeps = stats.substeps.saturating_add(1);
    }

    #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
    fn configure_solver_pool(&mut self, delta: f32) {
        if self.worker_pool.is_some() {
            return;
        }
        let active = self
            .entries
            .values()
            .filter(|entry| !entry.dormant && !entry.recovery.suspended)
            .filter_map(|entry| self.world.bodies.get(entry.body))
            .filter(|body| body.is_enabled() && body.is_dynamic() && !body.is_sleeping())
            .count();
        let parallel = self.solver_pool_policy.update(active, delta);
        let selected = if parallel {
            crate::engine::runtime_work::pool().filter(|pool| pool.current_num_threads() > 1)
        } else {
            None
        }
        .unwrap_or_else(|| Arc::clone(&self.serial_solver_pool));
        if self
            .world
            .thread_pool()
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, &selected))
        {
            self.world.set_thread_pool(Some(selected));
        }
    }

    pub(super) fn clear_item_contacts(&mut self, key: u64) {
        if let Some(record) = self.breakables.get_mut(&key) {
            record.reset_fall();
        }
        if let Some(entry) = self.entries.get_mut(&key) {
            self.contact_onsets.remove_collider(entry.collider);
            entry.reset_trigger_path(self.capture_trigger_paths);
            entry.impact_cooldown = 0.0;
        }
        self.frame_contacts.remove(key);
        self.impacts
            .retain(|impact| impact.event.key != key && impact.event.other_key != Some(key));
    }
    fn validate_reset_destinations_with_exclusions(
        &self,
        keys: &[u64],
        exclusions: &[u64],
    ) -> Result<(), String> {
        let outside_group = |handle, collider: &rapier3d::prelude::Collider| {
            collider.is_enabled()
                && self
                    .key_for_collider(handle)
                    .is_none_or(|key| exclusions.binary_search(&key).is_err())
        };
        let filter = query_filter().predicate(&outside_group);
        for key in keys {
            let entry = self
                .entries
                .get(key)
                .ok_or("physics reset body is missing")?;
            if self.world.bodies.get(entry.body).is_none() {
                return Err("physics reset solver body is missing".into());
            }
            let target = pose(
                add(
                    entry.authored_pose.position,
                    entry.authored_pose.rotation.mul_vec3(entry.center),
                ),
                entry.authored_pose.rotation,
            );
            for (_, collider) in self
                .world
                .intersect_shape(target, entry.shape.as_ref(), filter)
            {
                // Authored dormancy deliberately retains imperfect placement
                // against immutable scenery, including its original floor.
                // Live actors and unrelated runtime items must still be clear.
                if entry.authored && collider.parent().is_none() {
                    continue;
                }
                let tolerable_contact = shape_contact(
                    &target,
                    entry.shape.as_ref(),
                    collider.position(),
                    collider.shape(),
                    0.0,
                )
                .is_ok_and(|contact| {
                    let tolerance = if collider.parent().is_none() {
                        0.002
                    } else {
                        1.0e-5
                    };
                    contact.is_none_or(|point| point.dist >= -tolerance)
                });
                if !tolerable_contact {
                    return Err(format!(
                        "physics reset destination for body {key} is blocked"
                    ));
                }
            }
        }
        Ok(())
    }

    pub(super) fn restore_authored_body(&mut self, key: u64) {
        if let Some(entry) = self.entries.get(&key) {
            self.restore_resting_pose(key, entry.authored_pose);
        }
    }

    fn restore_resting_pose(&mut self, key: u64, rest: ItemPose) {
        let Some(entry) = self.entries.get_mut(&key) else {
            return;
        };
        let target = pose(
            add(rest.position, rest.rotation.mul_vec3(entry.center)),
            rest.rotation,
        );
        entry.dormant = entry.npc_only_movement() || (entry.authored && entry.motion.is_movable());
        entry.recovery.reset(rest);
        entry.replica_render = None;
        entry.replica_target = None;
        if let Some(water) = entry.water.as_mut() {
            water.submerged_fraction = 0.0;
        }
        if let Some(collider) = self.world.colliders.get_mut(entry.collider) {
            collider.set_enabled(true);
        }
        if let Some(body) = self.world.bodies.get_mut(entry.body) {
            body.set_enabled(true);
            let motion = if entry.dormant {
                rapier3d::prelude::RigidBodyType::Fixed
            } else {
                match entry.motion {
                    BodyMotion::Fixed => rapier3d::prelude::RigidBodyType::Fixed,
                    BodyMotion::Dynamic => rapier3d::prelude::RigidBodyType::Dynamic,
                    BodyMotion::Kinematic => {
                        rapier3d::prelude::RigidBodyType::KinematicPositionBased
                    }
                }
            };
            body.set_body_type(motion, true);
            body.set_position(target, true);
            body.set_next_kinematic_position(target);
            body.set_linvel(Vector::ZERO, true);
            body.set_angvel(Vector::ZERO, true);
            body.reset_forces(true);
            body.reset_torques(true);
            // Position-based kinematics ignore velocity setters. Sleeping
            // clears their stored velocity as well, before any wake below.
            body.sleep();
        }
        if !entry.dormant {
            self.world.wake_up(entry.body, true);
        }
        entry.previous = rest;
        entry.current = rest;
        entry.dormant_pose = rest;
        entry.solver_pose = None;
        entry.reset_trigger_path(self.capture_trigger_paths);
        entry.impact_motion = ImpactMotion::default();
        entry.impact_cooldown = 0.0;
    }

    fn prepare_impact_step(&mut self) {
        self.impact_budget.advance();
        for entry in self.entries.values_mut() {
            entry.impact_cooldown = (entry.impact_cooldown - FIXED_STEP).max(0.0);
            entry.impact_motion =
                self.world
                    .bodies
                    .get(entry.body)
                    .map_or_else(ImpactMotion::default, |body| ImpactMotion {
                        linear: point(body.linvel()),
                        angular: point(body.angvel()),
                        center: point(body.center_of_mass()),
                    });
        }
    }

    fn incoming_velocity(&self, collider: ColliderHandle, position: Vec3) -> Vec3 {
        incoming_velocity(
            &self.entries,
            (&self.world.colliders, &self.world.bodies),
            (self.player_collider, self.player_velocity),
            collider,
            position,
        )
    }

    fn request_fracture_query_refresh(&mut self) {
        if let Some(pending) = &mut self.pending_fracture_queries {
            *pending = true;
        } else {
            self.refresh_queries();
        }
    }

    fn refresh_dirty_queries(&mut self) {
        for handle in self.dirty_query_colliders.drain(..) {
            publish_query_collider(&mut self.world, handle);
        }
    }

    /// Bulk refresh for explicit edits such as resets, recovery and fracture.
    /// Ordinary steps only publish out-of-step actor or carry changes.
    pub(super) fn refresh_queries(&mut self) {
        self.dirty_query_colliders.clear();
        self.world
            .bodies
            .propagate_modified_body_positions_to_colliders(&mut self.world.colliders);
        refresh_collider(&mut self.world, self.player_collider);
        for entry in self.entries.values() {
            refresh_collider(&mut self.world, entry.collider);
        }
        for &(handle, _) in &self.doors {
            let collider = self
                .world
                .bodies
                .get(handle)
                .and_then(|body| body.colliders().first())
                .copied();
            if let Some(collider_handle) = collider {
                refresh_collider(&mut self.world, collider_handle);
            }
        }
    }

    pub(super) fn populate_counts(&self, stats: &mut PhysicsStats) {
        stats.active_bodies = 0;
        stats.sleeping_bodies = 0;
        stats.dormant_bodies = 0;
        stats.suspended_bodies = 0;
        for entry in self.entries.values() {
            if entry.recovery.suspended {
                stats.suspended_bodies = stats.suspended_bodies.saturating_add(1);
                continue;
            }
            if entry.dormant {
                stats.dormant_bodies = stats.dormant_bodies.saturating_add(1);
                continue;
            }
            if entry.motion != BodyMotion::Dynamic {
                continue;
            }
            if self
                .world
                .bodies
                .get(entry.body)
                .is_some_and(rapier3d::prelude::RigidBody::is_sleeping)
            {
                stats.sleeping_bodies = stats.sleeping_bodies.saturating_add(1);
            } else {
                stats.active_bodies = stats.active_bodies.saturating_add(1);
            }
        }
        for body in self
            .ragdolls
            .values()
            .flat_map(|ragdoll| &ragdoll.bodies)
            .filter_map(|bone| self.world.bodies.get(bone.body))
        {
            if body.is_sleeping() {
                stats.sleeping_bodies = stats.sleeping_bodies.saturating_add(1);
            } else {
                stats.active_bodies = stats.active_bodies.saturating_add(1);
            }
        }
    }

    pub(super) fn key_for_collider(&self, handle: ColliderHandle) -> Option<u64> {
        collider_key(&self.world.colliders, handle)
    }

    fn update_player(&mut self, player: PlayerContext) {
        let resize = (player.height - self.player_height).abs() > 1.0e-4
            || (player.half - self.player_half).abs() > 1.0e-4;
        let enablement_changed = self
            .world
            .colliders
            .get(self.player_collider)
            .is_some_and(|collider| collider.is_enabled() != player.active);
        if (resize || enablement_changed)
            && let Some(collider) = self.world.colliders.get_mut(self.player_collider)
        {
            collider.set_enabled(player.active);
            if resize {
                collider.set_shape(SharedShape::cuboid(
                    player.half,
                    player.height * 0.5,
                    player.half,
                ));
                self.player_height = player.height;
                self.player_half = player.half;
            }
        }

        let center = Vec3::new(
            player.feet.x,
            player.height.mul_add(0.5, player.feet.y),
            player.feet.z,
        );
        let target = pose(center, Quat::IDENTITY);
        let mut moved = false;
        if let Some(body) = self.world.bodies.get(self.player) {
            moved = *body.position() != target;
            if (moved || *body.next_position() != target)
                && let Some(changed) = self.world.bodies.get_mut(self.player)
            {
                // This sets both current and next pose. Player motion is
                // prescribed externally, not a Rapier kinematic sweep.
                changed.set_position(target, false);
            }
        }

        if resize || enablement_changed || moved {
            self.dirty_query_colliders.push(self.player_collider);
        }
    }

    fn update_doors(&mut self, doors: &[DoorCollider], immediate: bool) {
        if self.doors.len() != doors.len()
            || self
                .doors
                .iter()
                .zip(doors)
                .any(|((_, npc), door)| *npc != door.npc_body)
        {
            for (handle, _) in self.doors.drain(..) {
                let _removed = self.world.remove_body(handle);
            }
            for door in doors {
                // Filter before narrow-phase contact so the proxy cannot wake
                // loose props. Explicit held-item sweeps still query this geometry.
                let groups = if door.npc_body {
                    InteractionGroups::new(
                        NPC_BODY_GROUP,
                        Group::ALL & !LOOSE_ITEM_GROUP,
                        InteractionTestMode::And,
                    )
                } else {
                    InteractionGroups::all()
                };
                let (handle, collider) = self.world.insert(
                    RigidBodyBuilder::kinematic_position_based().pose(door_pose(door)),
                    ColliderBuilder::cuboid(
                        door.width * 0.5,
                        door.height * 0.5,
                        door.thickness * 0.5,
                    )
                    .collision_groups(groups)
                    .friction(0.7),
                );
                self.doors.push((handle, door.npc_body));
                self.dirty_query_colliders.push(collider);
            }
            return;
        }
        for (&(handle, _), door) in self.doors.iter().zip(doors) {
            let Some(body) = self.world.bodies.get(handle) else {
                continue;
            };
            let target = door_pose(door);
            let moved = *body.position() != target;
            if !moved && *body.next_position() == target {
                continue;
            }
            if immediate
                && moved
                && let Some(&collider) = body.colliders().first()
            {
                self.dirty_query_colliders.push(collider);
            }
            if let Some(changed) = self.world.bodies.get_mut(handle) {
                if immediate {
                    changed.set_position(target, false);
                } else {
                    // Rapier advances this target and publishes its bounds.
                    changed.set_next_kinematic_position(target);
                }
            }
        }
    }

    pub(super) fn update_poses(&mut self) {
        for entry in self.entries.values_mut() {
            if entry.dormant {
                entry.previous = entry.dormant_pose;
                entry.current = entry.dormant_pose;
                entry.solver_pose = None;
                continue;
            }
            if let Some(body) = self.world.bodies.get(entry.body) {
                if entry.solver_pose.as_ref() == Some(body.position()) {
                    continue;
                }
                entry.solver_pose = Some(*body.position());
                let rotation = quaternion(*body.rotation());
                entry.current = ItemPose {
                    position: subtract(point(body.translation()), rotation.mul_vec3(entry.center)),
                    rotation,
                };
            }
        }
    }

    fn collect_impacts(
        &mut self,
        surface_materials: &SurfaceMaterials,
        bottle_contacts: &[prop_fracture::bottle_contacts::Witness],
        contact_history: ContactHistory,
    ) {
        self.contact_onsets.begin_step();
        // Split borrows retain zero-allocation traversal of the solver graph.
        for contact in self.world.contact_pairs() {
            if !contact.has_any_active_contact() {
                continue;
            }
            let first = self.key_for_collider(contact.collider1);
            let second = self.key_for_collider(contact.collider2);
            let impulse = contact.total_impulse_magnitude();
            let keys = [first, second];
            if contact_history != ContactHistory::None {
                self.frame_contacts.record(contact_history, impulse, || {
                    (
                        first.or_else(|| self.contact_aliases.get(&contact.collider1).copied()),
                        second.or_else(|| self.contact_aliases.get(&contact.collider2).copied()),
                    )
                });
            }
            if prop_fracture::queue_casing_contact(
                &mut self.pistol_casings,
                &mut self.impacts,
                keys,
                contact,
                &self.world.colliders,
            ) {
                continue;
            }
            if !self
                .contact_onsets
                .observe(contact.collider1, contact.collider2, impulse)
            {
                continue;
            }
            let Some((position, speed, _normal)) =
                impact_contact(&self.world.colliders, contact, |handle, at| {
                    self.incoming_velocity(handle, at)
                })
            else {
                continue;
            };
            prop_fracture::witness_festive_sides(
                &mut self.breakables,
                &self.entries,
                self.held.as_ref().map(|held| held.key),
                keys,
                speed,
                impulse,
            );
            let Some(key) = self.active_impact_key(keys, position) else {
                continue;
            };
            let cooldown = keys
                .into_iter()
                .flatten()
                .filter_map(|item_key| self.entries.get(&item_key))
                .map(|entry| entry.impact_cooldown)
                .fold(0.0_f32, f32::max);
            let Some(strength) = self.impact_budget.take(speed, impulse, cooldown) else {
                continue;
            };
            inherit_release(&mut self.entries, key, keys);
            if self.impacts.len() == MAX_IMPACTS {
                let _oldest = self.impacts.pop_front();
            }
            let event = ImpactEvent {
                key,
                release: self
                    .entries
                    .get(&key)
                    .map_or(super::ImpactRelease::Natural, |entry| entry.release),
                causal_source: self
                    .entries
                    .get(&key)
                    .map_or(key, |entry| entry.release_source),
                incident: self
                    .entries
                    .get(&key)
                    .map_or(0, |entry| entry.release_incident),
                other_key: if first == Some(key) { second } else { first },
                position,
                impulse,
                speed,
                strength,
                surface: surface_materials
                    .at(position)
                    .map_or(SurfaceMaterial::Hard, SurfaceMaterial::from_material_id),
            };
            let queued = self.queued_contact_impact(event, keys, contact, bottle_contacts);
            self.impacts.push_back(queued);
        }
        self.contact_onsets.finish_step();
    }

    fn active_impact_key(&self, keys: [Option<u64>; 2], position: Vec3) -> Option<u64> {
        keys.into_iter()
            .flatten()
            .filter_map(|key| {
                let entry = self.entries.get(&key)?;
                (entry.motion == BodyMotion::Dynamic
                    && !entry.dormant
                    && !entry.recovery.suspended
                    && self.held.as_ref().is_none_or(|held| held.key != key))
                .then_some((key, entry.impact_motion.at(position).length_squared()))
            })
            .max_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(key, _)| key)
    }

    fn queued_contact_impact(
        &self,
        event: ImpactEvent,
        keys: [Option<u64>; 2],
        contact: &ContactPair,
        bottle_contacts: &[prop_fracture::bottle_contacts::Witness],
    ) -> QueuedImpact {
        let key = event.key;
        let audio = if self
            .breakables
            .get(&key)
            .is_some_and(prop_fracture::BreakableBody::is_bottle)
        {
            ImpactAudio::BottleGlass
        } else {
            ImpactAudio::Surface
        };
        let collider_pair = [contact.collider1, contact.collider2];
        let bottle_breaks = keys.map(|side| {
            side.filter(|bottle_key| {
                bottle_contacts.iter().any(|contact_witness| {
                    contact_witness.fracture
                        && contact_witness.key == *bottle_key
                        && contact_witness.pair == collider_pair
                })
            })
        });
        QueuedImpact {
            event,
            audio,
            bottle_breaks,
        }
    }

    /// An early CCD hit can disappear from the final graph. Its two witnesses
    /// describe one impact, with one cooldown and any fracture on either side.
    fn collect_missed_bottle_impacts(
        &mut self,
        surface_materials: &SurfaceMaterials,
        contacts: &mut [prop_fracture::bottle_contacts::Witness],
    ) {
        contacts.sort_unstable_by_key(prop_fracture::bottle_contacts::Witness::pair_key);
        for pair in contacts.chunk_by(|first, second| first.pair_key() == second.pair_key()) {
            self.queue_missed_bottle_impact(surface_materials, pair);
        }
    }

    fn queue_missed_bottle_impact(
        &mut self,
        surface_materials: &SurfaceMaterials,
        witnesses: &[prop_fracture::bottle_contacts::Witness],
    ) {
        let Some(primary) = witnesses
            .iter()
            .filter(|witness| {
                ImpactBudget::meaningful(witness.speed, witness.impulse)
                    && self
                        .entries
                        .get(&witness.key)
                        .is_some_and(|entry| !entry.dormant && !entry.recovery.suspended)
            })
            .max_by(|left, right| {
                left.speed
                    .total_cmp(&right.speed)
                    .then_with(|| right.key.cmp(&left.key))
            })
        else {
            return;
        };
        let keys = primary.pair.map(|handle| self.key_for_collider(handle));
        // The ordinary path runs first. Its occupied endpoints block fallback
        // playback, just as a fallback event occupies both endpoints once.
        let cooldown = keys
            .into_iter()
            .flatten()
            .filter_map(|key| self.entries.get(&key))
            .map(|entry| entry.impact_cooldown)
            .fold(0.0_f32, f32::max);
        let Some(strength) = self
            .impact_budget
            .take(primary.speed, primary.impulse, cooldown)
        else {
            return;
        };
        let other_key = keys.into_iter().flatten().find(|key| *key != primary.key);
        inherit_release(&mut self.entries, primary.key, [Some(primary.key), None]);
        // Apply the pair cooldown without lending the other body a release.
        if let Some(other) = other_key.and_then(|key| self.entries.get_mut(&key)) {
            other.impact_cooldown = ImpactBudget::item_cooldown();
        }
        let Some(entry) = self.entries.get(&primary.key) else {
            return;
        };
        let event = ImpactEvent {
            key: primary.key,
            release: entry.release,
            causal_source: entry.release_source,
            incident: entry.release_incident,
            other_key,
            position: primary.position,
            impulse: primary.impulse,
            speed: primary.speed,
            strength,
            surface: surface_materials
                .at(primary.position)
                .map_or(SurfaceMaterial::Hard, SurfaceMaterial::from_material_id),
        };
        let bottle_breaks = keys.map(|side| {
            side.filter(|key| {
                witnesses
                    .iter()
                    .any(|witness| witness.key == *key && witness.fracture)
            })
        });
        if self.impacts.len() == MAX_IMPACTS {
            let _oldest = self.impacts.pop_front();
        }
        self.impacts.push_back(QueuedImpact {
            event,
            audio: ImpactAudio::BottleGlass,
            bottle_breaks,
        });
    }
}

fn collider_key(
    colliders: &rapier3d::prelude::ColliderSet,
    collider: ColliderHandle,
) -> Option<u64> {
    let encoded = colliders.get(collider)?.user_data.checked_sub(1)?;
    u64::try_from(encoded).ok()
}

impl Runtime {
    fn validate_item_admission(&self, key: u64, admission: ItemAdmission) -> Result<(), String> {
        if self.entries.contains_key(&key) {
            return Err("physics key already exists".into());
        }
        match admission {
            ItemAdmission::Ordinary | ItemAdmission::Mounted
                if self
                    .entries
                    .len()
                    .saturating_sub(self.transient_item_count())
                    >= MAX_BODIES
                    || self.ordinary_solver_body_count() >= super::MAX_SOLVER_BODIES =>
            {
                Err(format!("physics body limit reached ({MAX_BODIES})"))
            }
            ItemAdmission::BreakFragment
                if self.break_fragment_count >= super::MAX_BREAK_FRAGMENTS =>
            {
                Err("break fragment reserve exhausted".into())
            }
            ItemAdmission::PistolCasing
                if self.pistol_casings.len() >= super::MAX_PISTOL_CASINGS =>
            {
                Err("pistol casing reserve exhausted".into())
            }
            ItemAdmission::Ordinary
            | ItemAdmission::Mounted
            | ItemAdmission::BreakFragment
            | ItemAdmission::PistolCasing => Ok(()),
        }
    }

    const fn transient_item_count(&self) -> usize {
        self.break_fragment_count
            .saturating_add(self.pistol_casings.len())
    }

    pub(super) fn ordinary_solver_body_count(&self) -> usize {
        self.owned_body_count()
            .saturating_sub(self.transient_item_count())
    }
}

const fn loose_item_groups() -> InteractionGroups {
    InteractionGroups::new(LOOSE_ITEM_GROUP, Group::ALL, InteractionTestMode::And)
}

fn incoming_velocity(
    entries: &BTreeMap<u64, BodyEntry>,
    (colliders, bodies): (
        &rapier3d::prelude::ColliderSet,
        &rapier3d::prelude::RigidBodySet,
    ),
    (player_collider, player_velocity): (ColliderHandle, Vec3),
    collider: ColliderHandle,
    position: Vec3,
) -> Vec3 {
    if let Some(entry) = collider_key(colliders, collider).and_then(|key| entries.get(&key)) {
        return entry.impact_motion.at(position);
    }
    if collider == player_collider {
        return player_velocity;
    }
    colliders
        .get(collider)
        .and_then(rapier3d::prelude::Collider::parent)
        .and_then(|body| bodies.get(body))
        .map_or(Vec3::ZERO, |body| {
            point(body.velocity_at_point(vector(position)))
        })
}

fn impact_contact(
    colliders: &rapier3d::prelude::ColliderSet,
    contact: &ContactPair,
    incoming: impl Fn(ColliderHandle, Vec3) -> Vec3,
) -> Option<(Vec3, f32, Vec3)> {
    let first = colliders.get(contact.collider1)?;
    let second = colliders.get(contact.collider2)?;
    let sample_velocity = &incoming;
    contact
        .manifolds()
        .iter()
        .flat_map(|manifold| {
            let first_pose = manifold.subshape_pos1().prepend_to(first.position());
            let second_pose = manifold.subshape_pos2().prepend_to(second.position());
            manifold.points.iter().map(move |contact_point| {
                let first_point = first_pose.transform_point(contact_point.local_p1);
                let second_point = second_pose.transform_point(contact_point.local_p2);
                let position = point(first_point.midpoint(second_point));
                let relative = subtract(
                    sample_velocity(contact.collider1, position),
                    sample_velocity(contact.collider2, position),
                );
                let normal = point(manifold.data.normal);
                (
                    contact_point.data.impulse,
                    position,
                    relative.dot(normal).max(0.0),
                    normal,
                )
            })
        })
        .filter(|(impulse, position, speed, _)| {
            impulse.is_finite() && *impulse > 0.0 && position.is_finite() && speed.is_finite()
        })
        .max_by(|left, right| left.0.total_cmp(&right.0))
        .map(|(_, position, speed, normal)| (position, speed, normal))
}

fn validated_item_pose(input: ItemPose, minimum_squared_length: f32) -> Option<ItemPose> {
    let length = input.rotation.length_squared();
    (input.position.is_finite()
        && input.position.abs().max_element() <= 100_000.0
        && input.rotation.is_finite()
        && length.is_finite()
        && length >= minimum_squared_length)
        .then(|| ItemPose {
            position: input.position,
            rotation: input.rotation.normalize(),
        })
}

fn inherit_release(entries: &mut BTreeMap<u64, BodyEntry>, key: u64, keys: [Option<u64>; 2]) {
    if let Some(entry) = entries.get_mut(&key)
        && entry.release == super::ImpactRelease::Natural
    {
        entry.release_serial = entry.release_serial.saturating_add(1);
        entry.release_source = key;
        entry.release_incident = entry.release_serial;
    }
    let cause = entries
        .get(&key)
        .map(|entry| (entry.release, entry.release_source, entry.release_incident));
    for item_key in keys.into_iter().flatten() {
        if let Some(entry) = entries.get_mut(&item_key) {
            entry.impact_cooldown = ImpactBudget::item_cooldown();
            if let Some((release, source, incident)) =
                cause.filter(|(release, _, _)| *release != super::ImpactRelease::Natural)
            {
                entry.release = release;
                entry.release_source = source;
                entry.release_incident = incident;
            }
        }
    }
}
