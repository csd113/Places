//! Build shared animator definitions, evaluate local poses and compose joint palettes.
//! CPU skinning and GPU palette uploads consume the same pose deltas.

use super::super::normal::inverse_transpose;
use super::clips::{ClipPlayer, neutral_idle_clip};
use super::rig::{BalloonRig, JointKind, LocalTrs, NodePose, Rig};
use super::{
    AIRBORNE, AnimatorDefinition, BLEND_TIME_CONSTANT_S, BREATH_HZ, CROUCH_WALKING, CROUCHING,
    CharacterAnimator, IDLE, IDLE_SWAY_HZ, PoseCue, STATE_COUNT, SURFACE_SWIMMING, SWIM_HZ,
    SWIMMING, SkinNormalTransform, WALK_CYCLES_PER_METRE, WALK_REFERENCE_SPEED_MPS, WALKING, hands,
    state_index,
};
use crate::engine::entities::balloon::BalloonPose;
use crate::engine::entities::encounter::zombie_motion;
use crate::engine::props::LoadedPropAsset;
use crate::engine::scene::{LocomotionSnapshot, LocomotionState};
use glam::{Mat4, Quat, Vec3};
use std::collections::HashMap;
use std::sync::Arc;

const TAU: f32 = std::f32::consts::TAU;

impl AnimatorDefinition {
    fn new(
        model: &crate::engine::gltf::PropModel,
        aliases: &'static [(&'static str, &'static str)],
    ) -> Option<Self> {
        let (rig, rigid) = match model.skin.as_ref() {
            Some(skin) => (Rig::new(skin)?, false),
            None => (Rig::new_rigid(&model.nodes)?, true),
        };
        let clips = ClipPlayer::new(&model.animations, rig.nodes.len());
        let neutral_idle = neutral_idle_clip(
            model
                .animations
                .iter()
                .enumerate()
                .map(|(index, clip)| (index, clip.name.as_str())),
        )
        .unwrap_or(0);
        let hands = hands::HandRig::new(&rig, &model.animations).map(Box::new);
        Some(Self {
            hands,
            rig: Arc::new(rig),
            rigid,
            clips,
            aliases,
            neutral_idle,
        })
    }
}

pub(super) struct ZombieDrawPose {
    joints: [usize; zombie_motion::JOINTS.len()],
    rotations: Option<[Quat; zombie_motion::JOINTS.len()]>,
    locals: Vec<LocalTrs>,
    pub(super) globals: Vec<Mat4>,
    deltas: Vec<Mat4>,
    normal_deltas: Vec<Option<Mat4>>,
}

impl ZombieDrawPose {
    fn new(rig: &Rig, locals: &[LocalTrs]) -> Option<Self> {
        let mut joints = [0; zombie_motion::JOINTS.len()];
        for (slot, name) in joints.iter_mut().zip(zombie_motion::JOINTS) {
            let mut matches = rig
                .nodes
                .iter()
                .enumerate()
                .filter(|(_, node)| node.name == name);
            let (index, _) = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            *slot = index;
        }
        Some(Self {
            joints,
            rotations: None,
            locals: locals.to_vec(),
            globals: rig.rest_global.clone(),
            deltas: vec![Mat4::IDENTITY; rig.joint_nodes.len()],
            normal_deltas: vec![None; rig.joint_nodes.len()],
        })
    }
}

impl CharacterAnimator {
    /// Builds an animator for a skinned or rigidly animated model, or `None`
    /// when the model has nothing the character path can pose.
    ///
    /// A model with clips but no skin is posed *rigidly*: every node is a
    /// one-joint chain (see [`Rig::new_rigid`]). A rigid animator is driven by
    /// explicit pose cues only — it never runs the locomotion or procedural
    /// driver, so an idle prop holds its bind pose instead of looping a
    /// non-locomotion clip.
    #[must_use]
    pub fn new(model: &crate::engine::gltf::PropModel) -> Option<Self> {
        Some(Self::from_definition(
            model,
            Arc::new(AnimatorDefinition::new(model, &[])?),
        ))
    }

    /// Keeps the parsed asset's identity across fitted appearances. Weak cache
    /// entries expire with the last actor, so replaced assets cannot reuse stale clips.
    pub(super) fn new_shared(asset: &Arc<LoadedPropAsset>) -> Option<Self> {
        Self::new_shared_appearance(asset, &asset.model)
    }

    pub(super) fn new_shared_appearance(
        asset: &Arc<LoadedPropAsset>,
        visible: &crate::engine::gltf::PropModel,
    ) -> Option<Self> {
        // Playback can outlast a decoded allocation. Hold a weak reference
        // to the key too, so a recycled address cannot inherit that rig.
        type Definitions = HashMap<
            usize,
            (
                std::sync::Weak<LoadedPropAsset>,
                std::sync::Weak<AnimatorDefinition>,
            ),
        >;
        static CACHE: std::sync::OnceLock<std::sync::Mutex<Definitions>> =
            std::sync::OnceLock::new();
        let mut cache = CACHE
            .get_or_init(|| std::sync::Mutex::new(Definitions::new()))
            .lock()
            .ok()?;
        cache.retain(|_, (source, entry)| source.strong_count() > 0 && entry.strong_count() > 0);
        let key = Arc::as_ptr(asset).addr();
        let definition =
            if let Some(definition) = cache.get(&key).and_then(|(_, entry)| entry.upgrade()) {
                definition
            } else {
                let definition = Arc::new(AnimatorDefinition::new(
                    &asset.model,
                    crate::engine::props::motion_aliases(&asset.model_path),
                )?);
                drop(cache.insert(key, (Arc::downgrade(asset), Arc::downgrade(&definition))));
                definition
            };
        drop(cache);
        Some(Self::from_definition(visible, definition))
    }

    fn from_definition(
        model: &crate::engine::gltf::PropModel,
        definition: Arc<AnimatorDefinition>,
    ) -> Self {
        let rig = Arc::clone(&definition.rig);
        let rigid = definition.rigid;
        let node_count = rig.nodes.len();
        let balloon_rig = BalloonRig::new(model, &rig);
        let clips = definition.clips.clone();
        let mut pose: Vec<LocalTrs> = Vec::with_capacity(node_count);
        for node in &rig.nodes {
            pose.push(LocalTrs::from_node(node));
        }
        let deltas = vec![Mat4::IDENTITY; rig.joint_nodes.len()];
        let (clip_a, clip_b) = if clips.is_some() {
            (
                vec![
                    LocalTrs {
                        translation: Vec3::ZERO,
                        rotation: Quat::IDENTITY,
                        scale: Vec3::ONE,
                    };
                    node_count
                ],
                vec![
                    LocalTrs {
                        translation: Vec3::ZERO,
                        rotation: Quat::IDENTITY,
                        scale: Vec3::ONE,
                    };
                    node_count
                ],
            )
        } else {
            (Vec::new(), Vec::new())
        };
        let mut weights = [0.0f32; STATE_COUNT];
        if let Some(slot) = weights.get_mut(IDLE) {
            *slot = 1.0;
        }
        let named: Vec<(String, usize)> = model
            .animations
            .iter()
            .enumerate()
            .map(|(index, animation)| (animation.name.to_ascii_lowercase(), index))
            .collect();
        let clip_reference_speeds: Vec<Option<f32>> = model
            .animations
            .iter()
            .map(|animation| animation.reference_speed_mps)
            .collect();
        let clip_kinds: Vec<Option<String>> = model
            .animations
            .iter()
            .map(|animation| {
                animation
                    .kind
                    .as_ref()
                    .map(|kind| kind.trim().to_ascii_lowercase())
                    .filter(|kind| !kind.is_empty())
            })
            .collect();
        let morph_count = model.morph_targets.len();
        let morph_defaults = model.morph_weights.clone();
        let morph_ranges = model.mesh_morph_ranges.clone();
        // The rest pose is what an animator that has not updated yet holds, so
        // the node globals start there rather than at the identity: an
        // attached light must find a named socket's bind-pose transform even
        // before the first pose pass.
        let node_globals = rig.rest_global.clone();
        Self {
            rig,
            definition,
            player_wave: None,
            bell_reach: None,
            rigid,
            balloon_rig,
            weights,
            phase: 0.0,
            clock: 0.0,
            clips,
            named,
            cue: None,
            authored_sample: None,
            articulated_sample: None,
            replica_ragdoll: None,
            cue_fade: None,
            cue_needs_sample: false,
            cue_finished: false,
            last_head_target: None,
            walk_reference_speed: WALK_REFERENCE_SPEED_MPS,
            clip_reference_speeds,
            clip_kinds,
            morphs: vec![0.0; morph_count],
            morph_defaults,
            morph_ranges,
            pose,
            node_globals,
            normal_deltas: vec![Some(Mat4::IDENTITY); deltas.len()],
            deltas,
            zombie_draw_pose: None,
            hands: None,
            clip_a,
            clip_b,
            morph_a: vec![0.0; morph_count],
            morph_b: vec![0.0; morph_count],
            revision: 0,
        }
    }

    /// Advances the pose by `delta_seconds` and returns whether the pose
    /// changed this pass.
    ///
    /// The animator allocates nothing here: every buffer is sized at
    /// construction and the weights approach their targets exponentially, so
    /// the same total time produces the same pose at any frame rate.
    // f32 pose arithmetic: finite inputs
    pub fn update(&mut self, delta_seconds: f32, snapshot: LocomotionSnapshot) -> bool {
        // Locomotion owns the pose again. The next explicit cue must blend
        // from that displayed pose rather than resume an abandoned cue.
        self.cue = None;
        self.cue_fade = None;
        self.cue_finished = false;
        let step = if delta_seconds.is_finite() {
            delta_seconds.max(0.0)
        } else {
            0.0
        };
        let speed = if snapshot.speed.is_finite() {
            snapshot.speed.max(0.0)
        } else {
            0.0
        };
        let state = state_index(snapshot.state);
        let alpha = 1.0 - (-step / BLEND_TIME_CONSTANT_S).exp();
        let mut moved = false;
        for (slot, weight) in self.weights.iter_mut().enumerate() {
            let target = if slot == state { 1.0 } else { 0.0 };
            let next = (target - *weight).mul_add(alpha, *weight);
            if (next - *weight).abs() > 1.0e-5 {
                moved = true;
            }
            // Snap the tail of the approach so a settled state reads exactly
            // 1 and 0 and the pose stops drifting in the last ulps.
            *weight = if target > 0.5 {
                if next > 0.9995 { 1.0 } else { next }
            } else if next < 0.0005 {
                0.0
            } else {
                next
            };
        }
        if step > 0.0 {
            self.clock = (self.clock + step).rem_euclid(1.0e6);
            moved = true;
        }
        match snapshot.state {
            LocomotionState::Walking | LocomotionState::CrouchWalking => {
                if speed > 0.0 {
                    self.phase = (speed * step)
                        .mul_add(WALK_CYCLES_PER_METRE, self.phase)
                        .rem_euclid(1.0);
                    moved = true;
                }
            }
            LocomotionState::Swimming | LocomotionState::SurfaceSwimming => {
                self.phase = f32::mul_add(step, SWIM_HZ, self.phase).rem_euclid(1.0);
            }
            LocomotionState::Idle | LocomotionState::Crouching | LocomotionState::Airborne => {}
        }
        if let Some(wave) = &self.player_wave {
            moved = step > 0.0 || wave.time.is_none() || wave.background_step > 0.0;
        }
        if !moved {
            return false;
        }
        // A stationary base can still have a moving arm. Always sample the
        // unmodified base first so the overlay never feeds back into itself.
        let changed = self.sample_locomotion_clips(step, state);
        if let Some(wave) = &mut self.player_wave {
            if !self
                .clips
                .as_ref()
                .and_then(|player| player.clips.get(wave.clip))
                .is_some_and(|source| wave.apply(step, source, &mut self.pose))
            {
                self.player_wave = None;
            }
        } else if !changed {
            return false;
        }
        self.compose_globals();
        // Interpolating two planted leg rotations can push a sole through the
        // ground. Limit the correction to the visual pelvis during ground fades.
        if matches!(state, IDLE | WALKING | CROUCHING | CROUCH_WALKING)
            && self
                .clips
                .as_ref()
                .is_some_and(|player| player.jump_land.is_some() && player.previous.is_some())
        {
            self.align_blended_feet();
        }
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        true
    }

    fn align_blended_feet(&mut self) {
        let mut lift = 0.0_f32;
        let mut pelvis = None;
        for (index, node) in self.rig.nodes.iter().enumerate() {
            match node.name.as_str() {
                "pelvis" => pelvis = Some(index),
                "foot.L" | "foot.R" => {
                    if let Some((rest, posed)) = self
                        .rig
                        .rest_global
                        .get(index)
                        .zip(self.node_globals.get(index))
                    {
                        lift = lift.max(rest.w_axis.y - posed.w_axis.y);
                    }
                }
                _ => {}
            }
        }
        if lift > 0.000_01
            && let Some(local) = pelvis.and_then(|index| self.pose.get_mut(index))
        {
            local.translation.y += lift;
            self.compose_globals();
        }
    }

    /// Poses the latex node and twelve visible string segments from an analytic cue.
    /// Existing node/pose/delta buffers are overwritten; no per-frame allocation.
    pub(super) fn pose_balloon(&mut self, sampled: BalloonPose) -> bool {
        let Some(rig) = self.balloon_rig else {
            return false;
        };
        let mut changed = false;
        let body_pose = LocalTrs {
            translation: sampled.knot,
            rotation: sampled.rotation,
            scale: Vec3::splat(sampled.scale),
        };
        if let Some(slot) = self.pose.get_mut(rig.body) {
            changed |= *slot != body_pose;
            *slot = body_pose;
        }
        let mut start = sampled.anchor;
        for (segment, node) in (1_u8..=12).zip(rig.strings) {
            let end = sampled.string_point(f32::from(segment) / 12.0);
            let vector = Vec3::new(end.x - start.x, end.y - start.y, end.z - start.z);
            let length = vector.length();
            let string_pose = LocalTrs {
                translation: start,
                rotation: Quat::from_rotation_arc(Vec3::Y, vector.normalize_or_zero()),
                scale: Vec3::new(1.0, length.max(0.0001), 1.0),
            };
            if let Some(slot) = self.pose.get_mut(node) {
                changed |= *slot != string_pose;
                *slot = string_pose;
            }
            start = end;
        }
        if changed {
            self.compose_globals();
            self.compute_deltas();
            self.revision = self.revision.wrapping_add(1);
        }
        changed
    }

    /// The pose revision; it changes exactly when [`Self::update`] changed the
    /// pose, which is what the backend uses to skip vertex uploads.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The blend weight of one locomotion state, in `0..=1`.
    #[must_use]
    pub fn state_weight(&self, state: LocomotionState) -> f32 {
        self.weights.get(state_index(state)).copied().unwrap_or(0.0)
    }

    /// The current gait phase, in cycles (`0..1`).
    #[must_use]
    pub const fn phase(&self) -> f32 {
        self.phase
    }

    /// Number of joints the model's skin declares.
    #[must_use]
    pub fn joint_count(&self) -> usize {
        self.rig.joint_nodes.len()
    }

    /// One joint slot's current draw delta, including any visual overlay.
    #[must_use]
    pub fn joint_delta(&self, slot: usize) -> Option<Mat4> {
        self.draw_deltas().get(slot).copied()
    }

    pub(super) fn active_zombie_draw_pose(&self) -> Option<&ZombieDrawPose> {
        self.zombie_draw_pose
            .as_deref()
            .filter(|pose| pose.rotations.is_some())
    }

    pub(super) fn draw_deltas(&self) -> &[Mat4] {
        if let Some(hands) = self.hands.as_deref().filter(|hands| hands.active) {
            return &hands.deltas;
        }
        self.body_deltas()
    }

    pub(super) fn body_deltas(&self) -> &[Mat4] {
        self.active_zombie_draw_pose()
            .map_or(self.deltas.as_slice(), |pose| pose.deltas.as_slice())
    }

    pub(super) fn clear_zombie_motion(&mut self) -> bool {
        let cleared = self
            .zombie_draw_pose
            .as_mut()
            .is_some_and(|pose| pose.rotations.take().is_some());
        if cleared {
            self.revision = self.revision.wrapping_add(1);
        }
        cleared
    }

    pub(super) fn set_zombie_motion(&mut self, cue: &PoseCue, base_changed: bool) -> bool {
        let PoseCue::ZombieGait {
            speed_mps: _,
            swing_progress,
            flinch_progress,
        } = cue
        else {
            return self.clear_zombie_motion();
        };
        let Some(rotations) = zombie_motion::joint_rotations(*swing_progress, *flinch_progress)
        else {
            return self.clear_zombie_motion();
        };
        if self.zombie_draw_pose.is_none() {
            self.zombie_draw_pose = ZombieDrawPose::new(&self.rig, &self.pose).map(Box::new);
        }
        let Some(draw) = self.zombie_draw_pose.as_mut() else {
            return false;
        };
        if !base_changed && draw.rotations == Some(rotations) {
            return false;
        }
        draw.locals.copy_from_slice(&self.pose);
        for (joint, rotation) in draw.joints.into_iter().zip(rotations) {
            if let Some(local) = draw.locals.get_mut(joint) {
                local.rotation = rotation.mul_quat(local.rotation);
            }
        }
        Self::compose_pose(&self.rig, &draw.locals, &mut draw.globals);
        Self::compute_skin_deltas(
            &self.rig,
            &draw.globals,
            &mut draw.deltas,
            &mut draw.normal_deltas,
        );
        draw.rotations = Some(rotations);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// A named node's current model-space global transform, or `None`.
    ///
    /// The lookup is case-insensitive over the rig's node names. These globals
    /// describe the base pose used by gameplay sockets and physical handoff.
    /// Before the first pose pass they hold the model's rest (bind) hierarchy.
    #[must_use]
    pub fn node_global(&self, name: &str) -> Option<Mat4> {
        let index = self
            .rig
            .nodes
            .iter()
            .position(|node| node.name.eq_ignore_ascii_case(name))?;
        self.node_globals.get(index).copied()
    }

    /// Restore authoritative local transforms on this same rig. Invalid counts,
    /// nonfinite values or singular scales leave the pose unchanged.
    pub fn restore_physical_pose(
        &mut self,
        name: &str,
        progress: f32,
        joints: &[crate::engine::entity::JointPose],
    ) -> bool {
        self.apply_joint_pose(name, progress, joints)
    }

    pub(super) fn apply_joint_pose(
        &mut self,
        name: &str,
        progress: f32,
        joints: &[crate::engine::entity::JointPose],
    ) -> bool {
        if joints.len() != self.pose.len()
            || !joints
                .iter()
                .all(crate::engine::entity::JointPose::is_valid)
        {
            return false;
        }
        let _base = self.sample_fraction(name, progress);
        for (target, source) in self.pose.iter_mut().zip(joints) {
            *target = LocalTrs {
                translation: source.translation,
                rotation: source.rotation,
                scale: source.scale,
            };
        }
        self.compose_globals();
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        self.authored_sample = None;
        true
    }

    /// Native diagnostic sample; no pose is advanced by inspection.
    #[must_use]
    pub fn named_globals(&self) -> Vec<(String, Mat4)> {
        self.rig
            .nodes
            .iter()
            .zip(&self.node_globals)
            .map(|(node, matrix)| (node.name.clone(), *matrix))
            .collect()
    }

    /// Copies the exact local pose for a gameplay-owned presentation frame.
    #[must_use]
    pub fn joint_pose(&self) -> Vec<crate::engine::entity::JointPose> {
        self.pose
            .iter()
            .map(|p| crate::engine::entity::JointPose {
                translation: p.translation,
                rotation: p.rotation,
                scale: p.scale,
            })
            .collect()
    }

    /// Rebuilds the local pose represented by physics-written global bones.
    pub(super) fn physical_joint_pose(&self) -> Option<Vec<crate::engine::entity::JointPose>> {
        if self.rig.nodes.len() > crate::engine::level::MAX_PROP_JOINTS {
            return None;
        }
        let mut pose = Vec::with_capacity(self.rig.nodes.len());
        for index in 0..self.rig.nodes.len() {
            let global = *self.node_globals.get(index)?;
            let local = if let Some(parent_index) = *self.rig.parent.get(index)? {
                let parent_global = self.node_globals.get(usize::from(parent_index))?;
                if !parent_global.is_finite() || parent_global.determinant() <= 0.0 {
                    return None;
                }
                parent_global.inverse().mul_mat4(&global)
            } else {
                global
            };
            if !local.is_finite() || local.determinant() <= 0.0 {
                return None;
            }
            let (scale, rotation, translation) = local.to_scale_rotation_translation();
            let joint = crate::engine::entity::JointPose {
                translation,
                rotation: rotation.normalize(),
                scale,
            };
            if !joint.is_valid()
                || !local.abs_diff_eq(
                    Mat4::from_scale_rotation_translation(scale, joint.rotation, translation),
                    0.001,
                )
            {
                return None;
            }
            pose.push(joint);
        }
        (!pose.is_empty()).then_some(pose)
    }

    pub(super) fn restore_bind_pose(&mut self) {
        for (local, node) in self.pose.iter_mut().zip(&self.rig.nodes) {
            *local = LocalTrs::from_node(node);
        }
        self.morphs.clone_from(&self.morph_defaults);
        self.cue = None;
        self.authored_sample = None;
        self.cue_fade = None;
        self.compose_globals();
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
    }

    /// Tests the exact gameplay-owned pose without copying the local joints.
    pub(crate) fn matches_articulated_cue(
        &self,
        cue: Option<&crate::engine::entity::PoseCue>,
        clip: &str,
        clip_progress: f32,
    ) -> bool {
        use crate::engine::entity::PoseCue;
        matches!(cue, Some(PoseCue::Articulated { name, progress, joints })
        if name == clip
            && progress.to_bits() == clip_progress.to_bits()
            && joints.len() == self.pose.len()
            && joints.iter().zip(&self.pose).all(|(joint, local)| {
                joint.translation == local.translation
                    && joint.rotation == local.rotation
                    && joint.scale == local.scale
            }))
    }

    /// Changes one model-space joint transform, preserving parent ownership.
    /// Invalid or singular transforms leave the current pose intact.
    pub fn set_node_global(&mut self, name: &str, global: Mat4) -> bool {
        self.set_node_globals([(name, global)])
    }

    /// Apply a solver chain in order. Children see the updated parent after
    /// each edit. Only this method can observe the intermediate skin palette.
    pub(crate) fn set_node_globals<'a>(
        &mut self,
        edits: impl IntoIterator<Item = (&'a str, Mat4)>,
    ) -> bool {
        let mut changed = false;
        for (name, global) in edits {
            changed |= self.edit_node_global(name, global);
        }
        if changed {
            self.compute_deltas();
            self.cue = None;
        }
        changed
    }

    pub(super) fn edit_node_global(&mut self, name: &str, global: Mat4) -> bool {
        let Some(index) = self.rig.nodes.iter().position(|node| node.name == name) else {
            return false;
        };
        if !global.is_finite() {
            return false;
        }
        let parent = self
            .rig
            .parent
            .get(index)
            .copied()
            .flatten()
            .and_then(|i| self.node_globals.get(usize::from(i)))
            .copied()
            .unwrap_or(Mat4::IDENTITY);
        let local = parent.inverse().mul_mat4(&global);
        let (scale, rotation, translation) = local.to_scale_rotation_translation();
        let value = crate::engine::entity::JointPose {
            translation,
            rotation,
            scale,
        };
        if !value.is_valid() {
            return false;
        }
        let Some(nodes) = self
            .rig
            .subtrees
            .get(index)
            .and_then(|span| self.rig.order.get(span.clone()))
        else {
            return false;
        };
        let Some(pose) = self.pose.get_mut(index) else {
            return false;
        };
        *pose = LocalTrs {
            translation,
            rotation,
            scale,
        };
        let _work = crate::engine::perf::workload::span("subtree", nodes.len());
        Self::compose_nodes(&self.rig, &self.pose, &mut self.node_globals, nodes);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Skins one bind-pose vertex with the current joint deltas.
    ///
    /// The weights are renormalised defensively; a vertex with no weight (a
    /// rigid primitive inside a rigged document) keeps its bind position.
    #[must_use]
    pub fn skin_position(
        &self,
        joints: [u16; 4],
        weights: [f32; 4],
        position: [f32; 3],
    ) -> [f32; 3] {
        Self::skin_position_with_deltas(self.draw_deltas(), joints, weights, position)
    }

    #[expect(clippy::arithmetic_side_effects, reason = "f32 blend: finite inputs")]
    pub(super) fn skin_position_with_deltas(
        deltas: &[Mat4],
        joints: [u16; 4],
        weights: [f32; 4],
        position: [f32; 3],
    ) -> [f32; 3] {
        let point = Vec3::from(position);
        let mut blended = Vec3::ZERO;
        let mut total = 0.0f32;
        for (slot, weight) in joints.iter().zip(weights.iter()) {
            if *weight <= 0.0 {
                continue;
            }
            let Some(delta) = deltas.get(usize::from(*slot)) else {
                continue;
            };
            blended += delta.transform_point3(point) * *weight;
            total += *weight;
        }
        if total > 0.0 {
            let result = blended / total;
            [result.x, result.y, result.z]
        } else {
            position
        }
    }

    /// Transform an authored normal with the same weighted pose as positions.
    /// The inverse transpose of the blended linear transform preserves its
    /// orthogonality under joint rotation and non-uniform scale.
    #[must_use]
    pub fn skin_normal(&self, joints: [u16; 4], weights: [f32; 4], normal: [f32; 3]) -> [f32; 3] {
        let normal_deltas = self
            .hands
            .as_deref()
            .filter(|hands| hands.active)
            .map_or_else(
                || {
                    self.active_zombie_draw_pose()
                        .map_or(self.normal_deltas.as_slice(), |pose| {
                            pose.normal_deltas.as_slice()
                        })
                },
                |hands| hands.normal_deltas.as_slice(),
            );
        if weights.map(f32::to_bits) == [1.0_f32.to_bits(), 0, 0, 0]
            && let Some(inverse) =
                normal_deltas.get(usize::from(joints.first().copied().unwrap_or(0)))
        {
            return SkinNormalTransform::Weighted(*inverse).apply(normal);
        }
        self.skin_normal_transform(joints, weights).apply(normal)
    }

    pub(super) fn skin_normal_transform(
        &self,
        joints: [u16; 4],
        weights: [f32; 4],
    ) -> SkinNormalTransform {
        let deltas = self.draw_deltas();
        let mut blended = Mat4::ZERO;
        let mut total = 0.0_f32;
        for (slot, weight) in joints.iter().zip(weights.iter()) {
            if *weight > 0.0
                && let Some(delta) = deltas.get(usize::from(*slot))
            {
                // Matrix products are finite floating-point pose arithmetic.
                #[expect(
                    clippy::arithmetic_side_effects,
                    reason = "glam matrix arithmetic has no integer overflow or panic path"
                )]
                {
                    blended += *delta * *weight;
                }
                total += *weight;
            }
        }
        if total <= 0.0 {
            return SkinNormalTransform::Unweighted;
        }
        SkinNormalTransform::Weighted(inverse_transpose(blended))
    }

    /// True for a clips-only rigid model (no skin). A rigid animator is posed
    /// only by explicit cues and otherwise holds its current pose.
    #[must_use]
    pub const fn is_rigid(&self) -> bool {
        self.rigid
    }

    /// Writes the procedural locomotion pose from the state weights.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "f32 pose arithmetic: finite inputs"
    )] // f32 pose arithmetic: finite inputs
    pub(super) fn apply_procedural_pose(&mut self) {
        let weights = self.weights;
        let phase = self.phase;
        let clock = self.clock;
        for (node, node_pose) in self.rig.pose.iter().enumerate() {
            let Some(rest) = self.rig.nodes.get(node) else {
                continue;
            };
            let (lateral, up) = procedural_angles(node_pose, &weights, phase, clock);
            let rotation = Quat::from_axis_angle(node_pose.axis_up, up.to_radians())
                .mul_quat(Quat::from_axis_angle(
                    node_pose.axis_lateral,
                    lateral.to_radians(),
                ))
                .mul_quat(LocalTrs::from_node(rest).rotation);
            let mut translation = Vec3::from(rest.translation);
            if node_pose.body {
                let walk_bob = -((TAU * 2.0 * phase).sin().abs()) * 0.01;
                let idle_bob = (TAU * clock * BREATH_HZ).sin() * 0.0015;
                translation += node_pose.up_in_parent
                    * idle_bob.mul_add(
                        weights.get(IDLE).copied().unwrap_or(0.0),
                        walk_bob * weights.get(WALKING).copied().unwrap_or(0.0),
                    );
            }
            if let Some(slot) = self.pose.get_mut(node) {
                *slot = LocalTrs {
                    translation,
                    rotation,
                    scale: Vec3::from(rest.scale),
                };
            }
        }
    }

    /// Composes every node's local pose into a global transform, parents
    /// first.
    pub(super) fn compose_globals(&mut self) {
        let _work = crate::engine::perf::workload::span("globals", self.rig.order.len());
        Self::compose_pose(&self.rig, &self.pose, &mut self.node_globals);
    }

    fn compose_pose(rig: &Rig, pose: &[LocalTrs], node_globals: &mut [Mat4]) {
        Self::compose_nodes(rig, pose, node_globals, &rig.order);
    }

    fn compose_nodes(rig: &Rig, pose: &[LocalTrs], node_globals: &mut [Mat4], nodes: &[u16]) {
        for node in nodes {
            let index = usize::from(*node);
            let local = pose
                .get(index)
                .copied()
                .map_or(Mat4::IDENTITY, LocalTrs::matrix);
            let global = rig
                .parent
                .get(index)
                .copied()
                .flatten()
                .map_or(local, |parent| {
                    node_globals
                        .get(usize::from(parent))
                        .copied()
                        .unwrap_or(Mat4::IDENTITY)
                        .mul_mat4(&local)
                });
            if let Some(slot) = node_globals.get_mut(index) {
                *slot = global;
            }
        }
    }

    /// Computes each joint slot's model-space delta from the composed pose.
    pub(super) fn compute_deltas(&mut self) {
        let _work = crate::engine::perf::workload::span("deltas", self.rig.joint_nodes.len());
        Self::compute_skin_deltas(
            &self.rig,
            &self.node_globals,
            &mut self.deltas,
            &mut self.normal_deltas,
        );
    }

    pub(super) fn compute_skin_deltas(
        rig: &Rig,
        node_globals: &[Mat4],
        deltas: &mut [Mat4],
        normal_deltas: &mut [Option<Mat4>],
    ) {
        let (mesh_rest, mesh_current, invertible) =
            rig.mesh_node
                .map_or((Mat4::IDENTITY, Mat4::IDENTITY, true), |node| {
                    let index = usize::from(node);
                    let rest = rig
                        .rest_global
                        .get(index)
                        .copied()
                        .unwrap_or(Mat4::IDENTITY);
                    let current = node_globals.get(index).copied().unwrap_or(Mat4::IDENTITY);
                    let determinant = current.determinant();
                    (
                        rest,
                        current,
                        determinant.is_finite() && determinant.abs() > 1.0e-12,
                    )
                });
        let mesh_current_inverse = mesh_current.inverse();
        for (slot, &node) in rig.joint_nodes.iter().enumerate() {
            let current = node_globals
                .get(usize::from(node))
                .copied()
                .unwrap_or(Mat4::IDENTITY);
            let rest_inverse = rig
                .joint_rest_inverse
                .get(slot)
                .copied()
                .unwrap_or(Mat4::IDENTITY);
            let delta = if invertible {
                mesh_current_inverse
                    .mul_mat4(&current)
                    .mul_mat4(&rest_inverse)
                    .mul_mat4(&mesh_rest)
            } else {
                Mat4::IDENTITY
            };
            if let Some(delta_slot) = deltas.get_mut(slot) {
                *delta_slot = delta;
            }
            if let Some(normal_slot) = normal_deltas.get_mut(slot) {
                *normal_slot = inverse_transpose(delta);
            }
        }
    }
}

/// The procedural swing angles one node contributes, in degrees.
///
/// Each state contributes an independent angle set and the state weights
/// blend them, so a transition is a smooth interpolation of the two gaits
/// rather than a switch. `lateral` swings about the character's lateral axis
/// (leg forward/back, tail up/down); `up` swings about its up axis (tail
/// sway).
// f32 pose arithmetic: finite inputs
fn procedural_angles(
    pose: &NodePose,
    weights: &[f32; STATE_COUNT],
    phase: f32,
    clock: f32,
) -> (f32, f32) {
    let mut lateral = 0.0f32;
    let mut up = 0.0f32;
    for (state, weight) in weights.iter().enumerate() {
        if *weight <= 0.0 {
            continue;
        }
        let (state_lateral, state_up) = match state {
            IDLE => idle_angles(pose, clock),
            WALKING => walk_angles(pose, phase),
            AIRBORNE => air_angles(pose),
            SWIMMING => swim_angles(pose, phase, 1.0),
            SURFACE_SWIMMING => swim_angles(pose, phase, 0.8),
            _ => (0.0, 0.0),
        };
        lateral += state_lateral * weight;
        up += state_up * weight;
    }
    (lateral, up)
}

/// Idle: a slow tail sway and a breathing body chain.
fn idle_angles(pose: &NodePose, clock: f32) -> (f32, f32) {
    match pose.kind {
        JointKind::Tail => {
            let index = f32::from(pose.index);
            let sway = (TAU * index.mul_add(0.08, clock * IDLE_SWAY_HZ)).sin();
            let curl = (TAU * index.mul_add(0.05, clock * IDLE_SWAY_HZ * 0.5)).sin();
            (curl * 2.5, sway * 7.0)
        }
        JointKind::Spine | JointKind::Chest | JointKind::Neck | JointKind::Head => {
            let offset = if pose.kind == JointKind::Spine {
                0.0
            } else if pose.kind == JointKind::Chest {
                0.12
            } else if pose.kind == JointKind::Neck {
                0.24
            } else {
                0.36
            };
            ((TAU * clock.mul_add(BREATH_HZ, offset)).sin() * 1.4, 0.0)
        }
        JointKind::LegUpper
        | JointKind::LegLower
        | JointKind::LegPaw
        | JointKind::Body
        | JointKind::Other => (0.0, 0.0),
    }
}

/// Walking: diagonal leg pairs swing, the tail counter-sways.
fn walk_angles(pose: &NodePose, phase: f32) -> (f32, f32) {
    let pair_phase = f32::from(pose.pair).mul_add(0.5, phase);
    let swing = (TAU * pair_phase).sin();
    match pose.kind {
        JointKind::LegUpper => (swing * if pose.front { 24.0 } else { 20.0 }, 0.0),
        JointKind::LegLower => {
            // The knee folds while the leg is behind, which is the stance
            // recovery half of the cycle.
            let fold = (1.0 - swing) * 0.5;
            (-fold * if pose.front { 12.0 } else { 15.0 }, 0.0)
        }
        JointKind::LegPaw => (swing * 6.0, 0.0),
        JointKind::Tail => {
            let index = f32::from(pose.index);
            (0.0, (TAU * index.mul_add(0.1, phase)).sin() * 5.0)
        }
        JointKind::Head | JointKind::Neck => ((TAU * (phase + 0.25)).sin() * 2.0, 0.0),
        JointKind::Spine | JointKind::Chest => (0.0, (TAU * phase).sin() * 2.0),
        JointKind::Body | JointKind::Other => (0.0, 0.0),
    }
}

/// Airborne: a fixed gathered pose, blended in over the state transition.
const fn air_angles(pose: &NodePose) -> (f32, f32) {
    match pose.kind {
        JointKind::LegUpper => (if pose.front { 24.0 } else { -26.0 }, 0.0),
        JointKind::LegLower => (if pose.front { -16.0 } else { 20.0 }, 0.0),
        JointKind::LegPaw => (if pose.front { 8.0 } else { -6.0 }, 0.0),
        JointKind::Tail => (14.0, 0.0),
        JointKind::Spine => (-4.0, 0.0),
        JointKind::Chest => (-3.0, 0.0),
        JointKind::Neck => (3.0, 0.0),
        JointKind::Head => (6.0, 0.0),
        JointKind::Body | JointKind::Other => (0.0, 0.0),
    }
}

/// Swimming and surface swimming: small, fast paddle strokes and a lifted
/// tail.
fn swim_angles(pose: &NodePose, phase: f32, scale: f32) -> (f32, f32) {
    let pair_phase = f32::from(pose.pair).mul_add(0.5, phase);
    let swing = (TAU * pair_phase).sin();
    let recovery = (TAU * (pair_phase + 0.25)).sin();
    match pose.kind {
        JointKind::LegUpper => (swing * 14.0 * scale, 0.0),
        JointKind::LegLower => (recovery * 12.0 * scale, 0.0),
        JointKind::LegPaw => (swing * 5.0 * scale, 0.0),
        JointKind::Tail => {
            let index = f32::from(pose.index);
            (
                swing.mul_add(3.0, 10.0) * scale,
                (TAU * index.mul_add(0.1, phase)).sin() * 8.0 * scale,
            )
        }
        JointKind::Spine | JointKind::Chest => ((3.0 - scale) * 1.5, 0.0),
        JointKind::Neck => (-3.0 * scale, 0.0),
        JointKind::Head => (-4.0 * scale, 0.0),
        JointKind::Body | JointKind::Other => (0.0, 0.0),
    }
}

#[cfg(test)]
#[path = "../../../tests/pose_chain.rs"]
mod pose_chain;
