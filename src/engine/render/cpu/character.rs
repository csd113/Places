//! Animated characters: the engine's skinned-entity path.
//!
//! A character is a placeable prop whose model carries a glTF skin
//! ([`crate::engine::gltf::PropSkin`]). It renders through the ordinary level
//! placement transform, but retains a live CPU joint pose instead of being
//! baked into a static batch. The renderer computes eligible vertex deformation
//! on the GPU and retains CPU skinning for fallback, sockets and geometry queries:
//!
//! ```text
//! static prop                          character (this module)
//! -----------                          -----------------------
//! baked into PropMeshBatch at load     deformed on each changed pose
//! bind pose only                       pose follows LocomotionSnapshot
//! one draw per model and cell          one draw per character per primitive
//! fixed caster                         follows current posed geometry
//! ```
//!
//! The bind pose remains in the neutral prop batch for resource budgets and
//! static fallback. A fully claimed model is excluded from immutable lighting
//! casters and its GPU batch is suppressed while the animated character draws.
//!
//! # Pose model
//!
//! [`CharacterAnimator`] keeps a blend weight per [`LocomotionState`]. The
//! weight of the current state approaches one and every other weight
//! approaches zero exponentially with [`BLEND_TIME_CONSTANT_S`], so a state
//! change eases in and the pose never resets on a frame boundary.
//!
//! * A rig **with** clips maps each state to a clip by a case-insensitive
//!   name match (`idle`, `walk`/`run`, `jump`/`air`/`fall`, `swim`) and
//!   samples LINEAR or STEP keys. A state change crossfades the previous
//!   clip's pose over the same time constant.
//! * A rig **without** clips (the shipped Spoonerman rig) uses the
//!   procedural locomotion driver: leg pairs, a tail chain and the body chain
//!   are classified by joint name and posed by the state weights. The driver
//!   is inert for a rig it cannot classify: unknown joints stay at rest.
//!
//! # Skinning math
//!
//! The parser bakes each skinned vertex to the bind pose with
//! `meshInverseGlobal * jointGlobal(rest) * inverseBind * p`. The animator
//! never re-derives that pose: it composes the current node hierarchy and
//! evaluates the equivalent delta
//!
//! ```text
//! D_j = meshCurrentInverse * jointCurrent * jointRestInverse * meshRest
//! p_posed = sum_j weight_j * D_j * p_bind
//! ```
//!
//! so a vertex is one weighted blend of four `mat4` transforms, with no
//! inverse-bind matrix and no raw position needed at runtime.

mod clips;
mod cues;
mod hands;
mod pose;
mod rig;
mod scene;

pub(super) use scene::claimed_character_models;
pub use scene::{CharacterScene, CharacterUpdate};

use super::Vertex;
use super::props::transform_bounds;
use crate::engine::entities::balloon::BalloonPose;
use crate::engine::entity::GlowCue;
use crate::engine::lighting::character_cavity::CharacterCavity;
use crate::engine::props::LoadedPropAsset;
use crate::engine::scene::{LocomotionSnapshot, LocomotionState};
use crate::engine::spatial::Aabb;
use clips::ClipPlayer;
use cues::{BellReach, CueState, WavePlayback};
use glam::{Mat4, Quat, Vec3};
use pose::ZombieDrawPose;
use rig::{BalloonRig, LocalTrs, Rig};
use std::sync::Arc;

/// Explicit per-entity pose requests live on the gameplay side
/// ([`crate::engine::entity::PoseCue`]); a character can be addressed by its placed
/// instance id so routes and interactions drive it.
pub use crate::engine::entity::{EntityFrame, PoseCue};

/// Most characters one level may spawn.
///
/// The draw path is one draw per character per primitive and the pose is
/// evaluated on the CPU, so the cap bounds pose evaluation and fallback skinning.
/// Each character owns a vertex buffer and optional GPU palette, and its mesh,
/// textures and materials are shared. The historical cap of 8 could not place
/// the required Model Zoo demonstrations (three mannequin poses, three skeleton
/// poses, two rat routes, two Spooner-Man routes, and several wall switches).
///
/// Raised to 128 from 64 in the 2026 capacity pass. Every character path
/// structure is `Vec`-backed and keyed by model path, so doubling the budget
/// adds no new allocation class: one vertex buffer and one environment bind
/// group per character, sized by the model's own bounded vertex count. The
/// per-frame skinning cost stays bounded because a character model is clamped
/// by the model budgets ([`crate::engine::level::MAX_PROP_VERTICES`] at the engine
/// ceiling, the 3 000-triangle [`ENTITY_TRIANGLE_BUDGET`](crate::engine::level::ENTITY_TRIANGLE_BUDGET)
/// for shipped art) and by [`crate::engine::level::MAX_ANIMATION_CHANNELS`]; 128
/// characters with the shipped skeleton's 94 joints is still only tens of
/// thousands of joint evaluations per frame. A level that places more keeps
/// the extras in the static prop batch in their bind pose and reports the
/// budget, exactly as before.
pub const MAX_CHARACTERS: usize = 128;

/// Reuses an adjacent vertex's exact blended normal transform. This scratch
/// belongs to one skinning pass, so it can never outlive the animator revision.
pub struct SkinNormalCache<'a> {
    animator: &'a CharacterAnimator,
    previous: Option<([u16; 4], [u32; 4], SkinNormalTransform)>,
}

#[derive(Clone, Copy)]
enum SkinNormalTransform {
    Unweighted,
    Weighted(Option<Mat4>),
}

impl SkinNormalTransform {
    fn apply(self, normal: [f32; 3]) -> [f32; 3] {
        match self {
            Self::Unweighted => normal,
            Self::Weighted(inverse) => inverse.map_or([0.0; 3], |matrix| {
                matrix
                    .transform_vector3(Vec3::from_array(normal))
                    .normalize_or_zero()
                    .to_array()
            }),
        }
    }
}

impl<'a> SkinNormalCache<'a> {
    #[must_use]
    pub const fn new(animator: &'a CharacterAnimator) -> Self {
        Self {
            animator,
            previous: None,
        }
    }

    /// Joint slots and weight bits must agree; the vertex normal may differ.
    /// Rigid weights already use the animator's per-joint inverse directly.
    pub fn skin_normal(
        &mut self,
        joints: [u16; 4],
        weights: [f32; 4],
        normal: [f32; 3],
    ) -> [f32; 3] {
        let bits = weights.map(f32::to_bits);
        if bits == [1.0_f32.to_bits(), 0, 0, 0] {
            return self.animator.skin_normal(joints, weights, normal);
        }
        if let Some((previous_joints, previous_weights, transform)) = self.previous
            && previous_joints == joints
            && previous_weights == bits
        {
            return transform.apply(normal);
        }
        let transform = self.animator.skin_normal_transform(joints, weights);
        self.previous = Some((joints, bits, transform));
        transform.apply(normal)
    }
}

/// Time constant of the exponential state-weight approach, in seconds.
///
/// A weight covers ~63% of the distance to its target in this time and is
/// within 1% after ~4.6 time constants. The same constant crossfades clips.
pub const BLEND_TIME_CONSTANT_S: f32 = 0.18;

/// Wall-clock seconds a scrub cue takes to travel the full length of its clip.
///
/// A scrub cue eases the clip time toward its authored target at a constant
/// clip-time rate, so a reversal mid-travel retargets from the current pose
/// with no snap and no restart, and the authored easing in the clip's own keys
/// is preserved. The rate is normalised per clip, so a rigid prop's toggle
/// takes this long whatever the clip's authored duration.
pub const SCRUB_TRAVERSE_SECONDS: f32 = 0.35;

/// Walking cycle length: one full gait cycle per this many metres travelled.
pub const WALK_CYCLES_PER_METRE: f32 = 0.9;

/// Swimming gait frequency, in cycles per second, independent of speed.
pub const SWIM_HZ: f32 = 1.1;

/// Idle tail-sway frequency, in cycles per second.
pub const IDLE_SWAY_HZ: f32 = 0.35;

/// Idle breathing frequency, in cycles per second.
pub const BREATH_HZ: f32 = 0.22;

/// Absolute margin added to a character's culling bounds, in metres.
pub const CHARACTER_BOUNDS_MARGIN_M: f32 = 0.05;

/// The speed the shipped `walk` clip is authored for, in metres per second.
///
/// One gait cycle covers a fixed stride at this speed, so an entity route that
/// walks at this speed plays the clip at rate 1.0 with no foot sliding. A clip that declares its own reference speed in
/// `asset.extras.places_entity_clips` overrides this fallback.
pub const WALK_REFERENCE_SPEED_MPS: f32 = 0.26;

/// Fallback reference speed of a `run` clip that declares none, in m/s.
pub const RUN_REFERENCE_SPEED_MPS: f32 = 1.2;

/// Requested speed at which `Walk` prefers the `run` clip, as a multiple of
/// the walk clip's reference speed.
pub const RUN_GAIT_MULTIPLIER: f32 = 1.5;

/// Relative margin added to a character's culling bounds.
///
/// A pose can extend past the bind-pose box (a raised tail, a tucked leg), so
/// the culling box is the bind-pose box grown by this fraction and then by
/// [`CHARACTER_BOUNDS_MARGIN_M`]. The margin is conservative, never exact.
pub const CHARACTER_BOUNDS_EXPANSION: f32 = 0.15;

/// Number of locomotion states the blend vector carries.
const STATE_COUNT: usize = 7;

const IDLE: usize = 0;
const WALKING: usize = 1;
const AIRBORNE: usize = 2;
const SWIMMING: usize = 3;
const SURFACE_SWIMMING: usize = 4;
const CROUCHING: usize = 5;
const CROUCH_WALKING: usize = 6;

/// The blend-weight slot a locomotion state addresses.
const fn state_index(state: LocomotionState) -> usize {
    match state {
        LocomotionState::Idle => IDLE,
        LocomotionState::Walking => WALKING,
        LocomotionState::Crouching => CROUCHING,
        LocomotionState::CrouchWalking => CROUCH_WALKING,
        LocomotionState::Airborne => AIRBORNE,
        LocomotionState::Swimming => SWIMMING,
        LocomotionState::SurfaceSwimming => SURFACE_SWIMMING,
    }
}

/// Preserve texture/alpha/response while applying an installed albedo preset.
fn tinted_albedo(
    asset: &LoadedPropAsset,
    tint: [f32; 3],
    real_self_shadows: bool,
) -> Vec<[f32; 4]> {
    let cavity = CharacterCavity::new(asset, real_self_shadows);
    asset
        .model
        .vertices
        .iter()
        .enumerate()
        .map(|(index, vertex)| {
            let [red, green, blue, alpha] = vertex.color;
            let [tr, tg, tb] = tint;
            cavity.attenuate(index, [red * tr, green * tg, blue * tb, alpha])
        })
        .collect()
}

enum RagdollState {
    Unsupported,
    Animated,
    Physical(InfluenceBounds),
}

impl RagdollState {
    fn for_asset(asset: &LoadedPropAsset) -> Self {
        if crate::engine::physics::ragdoll::has_character_profile(&asset.model_path) {
            Self::Animated
        } else {
            Self::Unsupported
        }
    }

    const fn is_physical(&self) -> bool {
        matches!(self, Self::Physical(_))
    }
}

/// One character: a placement, shared model, animator and per-vertex albedo.
/// A weighted vertex lies inside the union of its transformed joint endpoints.
/// Retain bind-space influence boxes once, so physics never adds a second full
/// vertex-skinning pass merely to update visibility/lighting bounds.
pub(in crate::engine::render) struct InfluenceBounds {
    joints: Vec<Aabb>,
    unweighted: Aabb,
}

impl InfluenceBounds {
    pub(in crate::engine::render) fn new(
        model: &crate::engine::gltf::PropModel,
        joint_count: usize,
    ) -> Self {
        let mut joints = vec![Aabb::EMPTY; joint_count];
        let mut unweighted = Aabb::EMPTY;
        for (index, vertex) in model.vertices.iter().enumerate() {
            let slots = model.joints.get(index).copied().unwrap_or([0; 4]);
            let weights = model.weights.get(index).copied().unwrap_or([0.0; 4]);
            let mut weighted = false;
            for (slot, weight) in slots.into_iter().zip(weights) {
                if weight > 0.0
                    && let Some(bounds) = joints.get_mut(usize::from(slot))
                {
                    bounds.expand(vertex.pos);
                    weighted = true;
                }
            }
            if !weighted {
                unweighted.expand(vertex.pos);
            }
        }
        Self { joints, unweighted }
    }

    pub(in crate::engine::render) fn posed(
        &self,
        animator: &CharacterAnimator,
        placement: Mat4,
    ) -> Aabb {
        let mut bounds = self.unweighted;
        for (slot, influence) in self
            .joints
            .iter()
            .enumerate()
            .filter(|(_, influence)| !influence.is_empty())
        {
            if let Some(delta) = animator.joint_delta(slot) {
                bounds = bounds.union(&transform_bounds(influence, &delta));
            }
        }
        transform_bounds(&bounds, &placement)
    }
}

pub struct Character {
    blood_identity: u64,
    /// Stable source placement for lamps that follow this actor's root.
    pub(in crate::engine::render) prop_index: Option<usize>,
    asset: Arc<LoadedPropAsset>,
    texture: Option<Arc<crate::engine::loader::RawImage>>,
    transform: Mat4,
    animator: CharacterAnimator,
    /// Model-space material albedo, parallel
    /// to the model's `vertices`.
    albedo: Vec<[f32; 4]>,
    albedo_revision: u64,
    albedo_tint: [f32; 3],
    /// Immutable model envelope for broad-phase scene queries.
    bind_bounds: Aabb,
    /// Applied latex tint; avoids repeating immutable albedo work each frame.
    balloon_color: Option<[f32; 3]>,
    world_bounds: Aabb,
    /// Placed-instance id, so a route or an interaction can address this
    /// character. `None` for a placement outside the prop id namespace.
    instance_id: Option<String>,
    /// Uniform placement scale, retained so a live pose change composes the
    /// same transform the static prop path did.
    scale: f32,
    /// Authored pitch/roll follows an actor as its runtime yaw changes.
    pose_tilt: Quat,
    /// Per-instance opacity multiplier applied by the environment uniform,
    /// clamped to `0..=1`; `1.0` for a character with no fade component.
    opacity: f32,
    /// Optional simulation-driven playback for runtime visual representations.
    /// Other skinned actors derive movement from their own entity frames.
    runtime_locomotion: Option<LocomotionSnapshot>,
    /// A self-ending animation override for a live runtime actor.
    runtime_one_shot: Option<PoseCue>,
    /// A player visual can advance with unscaled time for the next pose pass.
    runtime_frame_delta: Option<f32>,
    /// Attached illumination owned by a runtime visual, independent of frames.
    runtime_glow: Option<GlowCue>,
    /// Suspended runtime props retain resources without drawing or lighting.
    runtime_visible: bool,
    shadow_only: bool,
    occludes: bool,
    ragdoll: RagdollState,
    authored_transform: Mat4,
    pose_history: Vec<Mat4>,
    pose_delta: f32,
    previous_transform: Mat4,
}

#[derive(Clone, Copy, PartialEq)]
enum ReplicaRagdollPose {
    Joints,
    Bind,
    Sample,
}

impl ReplicaRagdollPose {
    fn from_frame(frame: &EntityFrame) -> Option<Self> {
        let _rigid = frame.rigid_transform?;
        let cue = frame.cue.as_ref()?;
        if matches!(cue, PoseCue::Idle) {
            Some(Self::Bind)
        } else if matches!(cue, PoseCue::Articulated { name, progress, joints: _ }
            if name == "ragdoll" && *progress == 0.0)
        {
            Some(Self::Joints)
        } else if matches!(cue, PoseCue::Sample { name, progress }
            if matches!(name.as_str(), "pose_stand" | "idle") && *progress == 0.0)
        {
            Some(Self::Sample)
        } else {
            None
        }
    }
}

struct ReplicaRagdollState {
    original_transform: Mat4,
    original_opacity: f32,
    original_shadow_only: bool,
    pose: ReplicaRagdollPose,
    revision: Option<u64>,
}

pub struct PhysicalCharacterPose<'a> {
    pub placement: Mat4,
    pub joints: Option<Vec<crate::engine::entity::JointPose>>,
    pub downed: (Vec3, Quat),
    pub downed_clip: Option<&'a str>,
    pub opacity: f32,
    pub visible: bool,
    pub shadow_only: bool,
}

impl Character {
    /// Stable birth identity; a despawn/reused script id cannot inherit marks.
    #[must_use]
    pub const fn blood_identity(&self) -> u64 {
        self.blood_identity
    }

    /// Exactly the position uploaded by the skinning path.
    #[must_use]
    pub fn posed_vertex(&self, index: u16) -> Option<Vec3> {
        self.vertex_with_deltas(index, self.animator.draw_deltas())
    }

    /// Match `strike_bounds` even when the local presentation moves an arm.
    pub(super) fn strike_vertex(&self, index: u16) -> Option<Vec3> {
        self.vertex_with_deltas(index, self.animator.body_deltas())
    }

    fn vertex_with_deltas(&self, index: u16, deltas: &[Mat4]) -> Option<Vec3> {
        let slot = usize::from(index);
        let model = &self.asset.model;
        let vertex = model.vertices.get(slot)?;
        let local = CharacterAnimator::skin_position_with_deltas(
            deltas,
            model.joints.get(slot).copied().unwrap_or([0; 4]),
            model.weights.get(slot).copied().unwrap_or([0.0; 4]),
            vertex.pos,
        );
        Some(self.transform.transform_point3(Vec3::from_array(local)))
    }

    /// The shared decoded model.
    #[must_use]
    pub const fn asset(&self) -> &Arc<LoadedPropAsset> {
        &self.asset
    }

    /// Optional fitted albedo binding, independent of the shared model.
    #[must_use]
    pub const fn texture(&self) -> Option<&Arc<crate::engine::loader::RawImage>> {
        self.texture.as_ref()
    }

    /// The character's current opacity, in `0..=1`.
    ///
    /// The environment uniform multiplies the fragment alpha and the emissive
    /// term by this value, so a faded ghost neither covers what is behind it
    /// nor blooms.
    #[must_use]
    pub const fn opacity(&self) -> f32 {
        if self.runtime_visible {
            self.opacity
        } else {
            0.0
        }
    }

    /// Explicit visibility, independent of a model's material alpha behavior.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.runtime_visible && self.opacity > 0.0 && !self.shadow_only
    }

    pub(in crate::engine::render) const fn occludes(&self) -> bool {
        self.occludes
    }

    /// Shadow-only actors are revealed exclusively by a handheld beam.
    #[must_use]
    pub const fn casts_world_shadow(&self) -> bool {
        self.is_visible() && self.occludes
    }

    /// Live presence for the real flashlight depth/visibility pass.
    #[must_use]
    pub const fn casts_flashlight_shadow(&self) -> bool {
        self.runtime_visible && self.opacity > 0.0 && (self.occludes || self.shadow_only)
    }

    /// Authored colour suppression, independent of suspension and fade.
    #[must_use]
    pub const fn shadow_only(&self) -> bool {
        self.shadow_only
    }

    /// Sets the character's opacity, clamped to `0..=1`.
    ///
    /// A non-finite value is treated as fully opaque: a malformed fade must not
    /// make the mesh disappear or poison the uniform.
    pub const fn set_opacity(&mut self, opacity: f32) {
        self.opacity = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            1.0
        };
    }

    /// The placement transform (translate x yaw x uniform scale), the same
    /// transform the static prop path uses.
    #[must_use]
    pub const fn transform(&self) -> Mat4 {
        self.transform
    }

    /// The placed-instance id this character is keyed by, if any.
    #[must_use]
    pub fn instance_id(&self) -> Option<&str> {
        self.instance_id.as_deref()
    }

    /// Preserve authored bounds for carry handoff, even if a presentation
    /// layer reaches beyond the actor. Keep the existing zombie overlay.
    #[must_use]
    pub fn posed_bounds(&self) -> Aabb {
        self.bounds_for_skin(self.animator.body_deltas())
    }

    /// Crowbar targeting uses the same locomotion pose during a smack or flinch.
    pub(in crate::engine::render) fn strike_bounds(&self) -> Aabb {
        self.bounds_for_skin(&self.animator.deltas)
    }

    fn bounds_for_skin(&self, deltas: &[Mat4]) -> Aabb {
        let mut bounds = Aabb::EMPTY;
        for (index, vertex) in self.asset.model.vertices.iter().enumerate() {
            let joints = self
                .asset
                .model
                .joints
                .get(index)
                .copied()
                .unwrap_or([0; 4]);
            let weights = self
                .asset
                .model
                .weights
                .get(index)
                .copied()
                .unwrap_or([0.0; 4]);
            let local =
                CharacterAnimator::skin_position_with_deltas(deltas, joints, weights, vertex.pos);
            bounds.expand(
                self.transform
                    .transform_point3(Vec3::from_array(local))
                    .to_array(),
            );
        }
        bounds
    }

    /// The pose evaluator.
    #[must_use]
    pub const fn animator(&self) -> &CharacterAnimator {
        &self.animator
    }

    fn physical_pose(&self) -> Option<PhysicalCharacterPose<'_>> {
        if !self.ragdoll.is_physical() {
            return None;
        }
        let (scale, orientation, origin) = self.transform.to_scale_rotation_translation();
        let yaw = orientation.to_euler(glam::EulerRot::YXZ).0;
        let downed_rotation =
            Quat::from_rotation_y(yaw).mul_quat(Quat::from_rotation_x(std::f32::consts::FRAC_PI_2));
        let downed_bounds = transform_bounds(
            &self.bind_bounds,
            &Mat4::from_scale_rotation_translation(scale, downed_rotation, Vec3::ZERO),
        );
        let resting_anchor = |bounds: Aabb| {
            let [x, _, z] = bounds.centre();
            let [_, floor, _] = bounds.min;
            Vec3::new(x, floor, z)
        };
        let downed_position = if self.world_bounds.is_empty() || downed_bounds.is_empty() {
            origin
        } else {
            resting_anchor(downed_bounds).mul_add(Vec3::NEG_ONE, resting_anchor(self.world_bounds))
        };
        let clips = &self.animator.named;
        let downed_clip = clips
            .iter()
            .find(|(name, _)| name == "pose_stand")
            .or_else(|| clips.iter().find(|(name, _)| name == "idle"))
            .map(|(name, _)| name.as_str());
        Some(PhysicalCharacterPose {
            placement: self.transform,
            joints: self.animator.physical_joint_pose(),
            downed: (downed_position, downed_rotation.normalize()),
            downed_clip,
            opacity: self.opacity(),
            visible: self.runtime_visible,
            shadow_only: self.shadow_only(),
        })
    }

    /// Moves the character to a live base position and yaw (radians).
    ///
    /// The yaw is radians with `0` facing world `+Z`, the same unit
    /// [`EntityFrame::transform`] carries; a caller that holds degrees
    /// (`spawn_runtime_character`, `SetDynamicTransform`) converts at its own
    /// boundary before calling this.
    ///
    /// Rebuilds the same placement matrix `prop_instance_matrix` produced and
    /// recomputes the conservative world bounds, so culling follows the
    /// character. The mesh vertices are model-space and are unaffected.
    pub fn set_pose(&mut self, position: Vec3, yaw: f32) {
        self.set_oriented_pose(
            position,
            Quat::from_rotation_y(yaw).mul_quat(self.pose_tilt),
        );
    }

    /// Composes the world pose independently of the local animated skeleton.
    fn set_oriented_pose(&mut self, position: Vec3, rotation: Quat) {
        if self.ragdoll.is_physical() {
            return;
        }
        self.transform =
            Mat4::from_scale_rotation_translation(Vec3::splat(self.scale), rotation, position);
        self.world_bounds = character_bounds(self.bind_bounds, &self.transform);
    }

    /// Applies one bounded balloon pose; reusable rig/albedo buffers allocate nothing.
    fn set_balloon_pose(&mut self, pose: BalloonPose) -> bool {
        let Some(rig) = self.animator.balloon_rig else {
            return false;
        };
        let bounds = pose.body_bounds(rig.body_bounds);
        let envelope = bounds
            .expanded([
                pose.anchor.x - 0.04,
                pose.anchor.y - 0.04,
                pose.anchor.z - 0.04,
            ])
            .expanded([
                pose.anchor.x + 0.04,
                pose.anchor.y + 0.04,
                pose.anchor.z + 0.04,
            ]);
        self.world_bounds = transform_bounds(&envelope, &self.transform);
        let tint_changed = self.balloon_color != Some(pose.color);
        if tint_changed {
            for (index, (albedo, vertex)) in self
                .albedo
                .iter_mut()
                .zip(&self.asset.model.vertices)
                .enumerate()
            {
                if self
                    .asset
                    .model
                    .joints
                    .get(index)
                    .and_then(|joints| joints.first())
                    .is_some_and(|joint| {
                        self.animator
                            .rig
                            .joint_nodes
                            .get(usize::from(*joint))
                            .copied()
                            .map(usize::from)
                            == Some(rig.body)
                    })
                {
                    for ((channel, base), tint) in albedo
                        .iter_mut()
                        .take(3)
                        .zip(vertex.color.iter())
                        .zip(pose.color)
                    {
                        *channel = *base * tint;
                    }
                }
            }
            self.balloon_color = Some(pose.color);
            self.albedo_revision = self.albedo_revision.wrapping_add(1);
        }
        let moved = self.animator.pose_balloon(pose);
        if tint_changed && !moved {
            self.animator.revision = self.animator.revision.wrapping_add(1);
        }
        moved || tint_changed
    }

    /// Model-space material albedo per vertex, independent of lighting.
    #[must_use]
    pub fn albedo(&self) -> &[[f32; 4]] {
        &self.albedo
    }

    /// Names changes to mutable vertex colour independently of the joint palette.
    #[must_use]
    pub const fn albedo_revision(&self) -> u64 {
        self.albedo_revision
    }

    /// Padded bind-pose envelope for scene queries and grounding.
    /// The GPU renderer measures the uploaded pose separately for frustum culling.
    #[must_use]
    pub const fn world_bounds(&self) -> Aabb {
        self.world_bounds
    }
}

/// Padded bind-pose envelope for a placed character's scene queries.
fn character_bounds(mut local: Aabb, transform: &Mat4) -> Aabb {
    if local.is_empty() {
        return Aabb::EMPTY;
    }
    for axis in 0..3 {
        let min = local.min.get(axis).copied().unwrap_or(0.0);
        let max = local.max.get(axis).copied().unwrap_or(0.0);
        let half = (max - min) * 0.5 * (1.0 + CHARACTER_BOUNDS_EXPANSION);
        let centre = f32::midpoint(min, max);
        if let Some(slot) = local.min.get_mut(axis) {
            *slot = centre - half - CHARACTER_BOUNDS_MARGIN_M;
        }
        if let Some(slot) = local.max.get_mut(axis) {
            *slot = centre + half + CHARACTER_BOUNDS_MARGIN_M;
        }
    }
    transform_bounds(&local, transform)
}

/// Immutable per-model rig and compiled channel arrays. Playback state is
/// copied independently; the large skeleton and clip payloads are shared.
struct AnimatorDefinition {
    rig: Arc<Rig>,
    rigid: bool,
    clips: Option<ClipPlayer>,
    aliases: &'static [(&'static str, &'static str)],
    neutral_idle: usize,
    hands: Option<Box<hands::HandRig>>,
}

/// Frame-rate-independent playback and skinning for one skinned model.
pub struct CharacterAnimator {
    rig: Arc<Rig>,
    definition: Arc<AnimatorDefinition>,
    player_wave: Option<Box<WavePlayback>>,
    bell_reach: Option<Box<BellReach>>,
    /// True for a clips-only model posed through the node hierarchy (a rigid
    /// prop). A rigid animator ignores the locomotion snapshot: with no pose
    /// cue it holds its current pose.
    rigid: bool,
    /// Named fixed-size node mapping, resolved once for the shared balloon rig.
    balloon_rig: Option<BalloonRig>,
    /// Blend weight per locomotion state; the current state approaches one and
    /// the others approach zero.
    weights: [f32; STATE_COUNT],
    /// Gait phase in cycles: walking advances per metre travelled, swimming
    /// per second.
    phase: f32,
    /// Free-running seconds, for idle sway and breathing.
    clock: f32,
    clips: Option<ClipPlayer>,
    /// Clip name to index, lower-cased; empty when the rig has no clips.
    named: Vec<(String, usize)>,
    /// Explicit clip playback (entity routes) overriding the locomotion
    /// states while a cue is set.
    cue: Option<CueState>,
    /// Playback metadata can survive a blend or restored physical pose. Only
    /// an untouched authored sample may satisfy the exact clip/time cache.
    authored_sample: Option<(usize, u32)>,
    /// A gameplay pose includes clip-driven morphs and final local joints.
    /// Overlays applied after the handoff invalidate its revision.
    articulated_sample: Option<(usize, u32, u64)>,
    replica_ragdoll: Option<ReplicaRagdollState>,
    /// Seconds into a cue's crossfade from the displayed pose retained in
    /// `clip_b` and `morph_b`; `None` once the pose has settled.
    cue_fade: Option<f32>,
    /// An explicit restart still needs sampling when no frame time elapsed.
    cue_needs_sample: bool,
    /// True once a one-shot cue reached its last key; consumed by the caller.
    cue_finished: bool,
    last_head_target: Option<Vec3>,
    /// The speed the walk clip is authored for, in metres per second.
    ///
    /// Kept as the fallback for an asset whose clips carry no declared
    /// reference speed; a declared per-clip value (from
    /// `asset.extras.places_entity_clips`) always wins.
    walk_reference_speed: f32,
    /// Per declared clip, the stride's authored ground speed, parallel to the
    /// model's `animations`.
    clip_reference_speeds: Vec<Option<f32>>,
    /// Per declared clip, the authored kind (`asset.extras.places_entity_clips`
    /// `kind`, lower-cased), parallel to the model's `animations`.
    ///
    /// The locomotion resolver uses it when a model declares no clip literally
    /// named `walk`/`run`: the pumpkin's `hop_forward` is its walk kind and the
    /// ghost's `float_forward` its float kind.
    clip_kinds: Vec<Option<String>>,
    /// Current morph weights, parallel to the model's morph targets.
    morphs: Vec<f32>,
    /// Default morph weights, restored before each sample.
    morph_defaults: Vec<f32>,
    /// Per node morph ranges, for `weights` channels.
    morph_ranges: Vec<(u16, u16, u16)>,
    /// Current local pose per node.
    pose: Vec<LocalTrs>,
    /// Current global transform per node.
    node_globals: Vec<Mat4>,
    /// Current model-space skinning delta per joint slot.
    deltas: Vec<Mat4>,
    // Rigidly weighted vertices share this exact inverse transpose per posed joint.
    normal_deltas: Vec<Option<Mat4>>,
    /// A draw-only palette. The gait still supplies strike bounds and physics.
    zombie_draw_pose: Option<Box<ZombieDrawPose>>,
    hands: Option<Box<hands::HandLayer>>,
    /// Crossfade scratch per node, only allocated for a rig with clips.
    clip_a: Vec<LocalTrs>,
    clip_b: Vec<LocalTrs>,
    /// Morph weight scratch for the crossfade.
    morph_a: Vec<f32>,
    morph_b: Vec<f32>,
    revision: u64,
}

/// Upload a posed vertex with its original tint and coverage.
/// The material shader evaluates the lighting at the current pose.
#[must_use]
pub const fn character_vertex(albedo: [f32; 4], uv: [f32; 2], position: [f32; 3]) -> Vertex {
    Vertex::new(position, albedo, uv)
}
