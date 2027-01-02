//! Bounded rigid-body solver ownership.

mod admission;
pub mod checkpoint;
mod mounted;
pub mod prop_fracture;
mod reset;
mod shared;
mod snapshot;
mod step;

pub use shared::{SharedBody, SharedFixedShape, SharedPickupShape};

use std::collections::{BTreeMap, BTreeSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use glam::{Quat, Vec3};
use rapier3d::parry::query::contact as shape_contact;
use rapier3d::prelude::{
    ColliderBuilder, ColliderHandle, Group, InteractionGroups, InteractionTestMode, PhysicsWorld,
    RigidBodyHandle, SharedShape, Vector,
};
use serde::{Serialize, Serializer};

use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::level::construction::RailGeometry;
use crate::engine::level::{WalkableCeiling, WalkableFloor, WaterVolumes};

use super::activation::{WakeSweep, WakeTarget};
use super::collision::{
    add, door_pose, model_shape, point, pose, publish_query_collider, query_filter,
    refresh_collider, scaled, subtract, vector,
};
use super::config::{BodyMotion, PhysicsDef};
use super::contact_solver::ContactSolver;
use super::contacts::{ContactHistory, ContactImpulse, ContactOnsets, FrameContacts};
use super::hold::HeldItem;
use super::impacts::{
    ImpactAudio, ImpactBudget, ImpactEvent, ImpactMotion, QueuedImpact, SurfaceMaterial,
};
use super::recovery::{RecoverySpace, RecoveryState, RecoveryTracker};
use super::surfaces::{FloorContactHooks, FloorSurfaces, SurfaceMaterials};
use super::trigger_path::{ItemPhysicalBody, ItemTriggerBody, TriggerPath};
use super::water::{WaterBody, WaterWork};
use super::{FIXED_STEP, GRAVITY, MAX_BODIES, MAX_FIXED_PROP_SHAPES};

use step::{collider_key, impact_contact, incoming_velocity};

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

impl Runtime {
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
}

const fn loose_item_groups() -> InteractionGroups {
    InteractionGroups::new(LOOSE_ITEM_GROUP, Group::ALL, InteractionTestMode::And)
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
