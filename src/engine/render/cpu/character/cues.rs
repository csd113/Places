//! Resolve gameplay pose cues, advance their playback and apply upper-body overlays.

use super::clips::{Clip, MorphRig, SampleTargets};
use super::rig::LocalTrs;
use super::{
    BLEND_TIME_CONSTANT_S, CharacterAnimator, PoseCue, RUN_GAIT_MULTIPLIER,
    RUN_REFERENCE_SPEED_MPS, SCRUB_TRAVERSE_SECONDS,
};
use glam::{Mat4, Quat, Vec3};

/// Seven time constants leave less than 0.1% of the source pose. Snap the
/// remaining tail once so held poses eventually stop requesting skinning.
const CUE_BLEND_SETTLE_SECONDS: f32 = 1.26;

const INSPECTION_CLIP: &str = "inspect_prop";
const INSPECTION_PROGRESS: f32 = 2.0 / 4.8;

fn upper_blend_node(name: &str) -> bool {
    name.starts_with("spine_")
        || name.starts_with("swallow_")
        || matches!(name, "mouth_capture_socket" | "neck" | "head")
}

const fn upper_blend_weight(weight: f32) -> bool {
    weight > 0.0 && weight <= 1.0
}

type ArmBase = [(usize, LocalTrs); 6];

pub(super) struct WavePlayback {
    pub(super) clip: usize,
    pub(super) time: Option<f32>,
    pub(super) background_step: f32,
    // Resolve just the three rotation channels once per request. A replay
    // eases from the displayed arm instead of snapping back to the first key.
    arm: [(usize, usize, Option<Quat>); 3],
}

impl WavePlayback {
    pub(super) fn start(animator: &CharacterAnimator) -> Option<Self> {
        let clip = animator.clip_index(crate::engine::props::TWO_ARM_WAVE)?;
        let source = animator.clips.as_ref()?.clips.get(clip)?;
        if !source.duration.is_finite() || source.duration <= 0.0 {
            return None;
        }
        let replay = animator
            .player_wave
            .as_ref()
            .is_some_and(|wave| wave.time.is_some());
        let joint = |name: &str| {
            let node = animator
                .rig
                .nodes
                .iter()
                .position(|bone| bone.name == name)?;
            let channel = source
                .channels
                .get(node)?
                .iter()
                .position(|track| track.path == crate::engine::gltf::AnimationPath::Rotation)?;
            let from = replay.then_some(animator.pose.get(node)?.rotation);
            Some((node, channel, from))
        };
        Some(Self {
            clip,
            time: Some(0.0),
            background_step: 0.0,
            arm: [joint("upper_arm.R")?, joint("forearm.R")?, joint("hand.R")?],
        })
    }

    pub(super) fn apply(&mut self, step: f32, source: &Clip, pose: &mut [LocalTrs]) -> bool {
        let Some(time) = &mut self.time else {
            return false;
        };
        *time += step.max(std::mem::take(&mut self.background_step));
        if *time >= source.duration {
            return false;
        }
        let edge = time.min(source.duration - *time);
        let t = (edge / BLEND_TIME_CONSTANT_S).min(1.0);
        let weight = t * t * 2.0_f32.mul_add(-t, 3.0);
        for (node, channel, replay) in self.arm {
            if let Some(local) = pose.get_mut(node)
                && let Some(rotation) = source
                    .channels
                    .get(node)
                    .and_then(|tracks| tracks.get(channel))
                    .and_then(|track| track.sample_rotation(*time))
            {
                let from = if *time < BLEND_TIME_CONSTANT_S {
                    replay.unwrap_or(local.rotation)
                } else {
                    local.rotation
                };
                local.rotation = from.slerp(rotation, weight);
            }
        }
        true
    }
}

pub(super) struct BellReach {
    // Unmodified displayed pose, restored before the next sample or crossfade.
    base: ArmBase,
    correction: Mat4,
    lift_time: Option<f32>,
}

/// What one explicit cue resolved to.
pub(super) struct CueState {
    pub(super) clip: usize,
    pub(super) time: f32,
    pub(super) once: bool,
    pub(super) paused: bool,
    pub(super) finished: bool,
    /// Clip-time target of a scrub cue, in the clip's own seconds. While set,
    /// the cue eases `time` toward it instead of advancing.
    scrub: Option<f32>,
}

impl CueState {
    /// Advances playback or a scrub target, reporting a newly reached end.
    fn advance(&mut self, step: f32, rate: f32, duration: f32) -> bool {
        if let Some(target) = self.scrub {
            // Retargeting a scrub reverses from the current clip time without
            // restarting. The pose's own keys retain their authored easing.
            let speed = if duration > 0.0 {
                duration / SCRUB_TRAVERSE_SECONDS
            } else {
                0.0
            };
            let travel = step * speed;
            self.time = if self.time < target {
                (self.time + travel).min(target)
            } else if self.time > target {
                (self.time - travel).max(target)
            } else {
                target
            };
            let arrived = (self.time - target).abs() <= f32::EPSILON;
            let newly_finished = arrived && !self.finished;
            // A retargeted scrub reports its next arrival independently.
            self.finished = arrived;
            return newly_finished;
        }
        if !self.paused && step > 0.0 {
            self.time = if duration > 0.0 {
                f32::mul_add(step, rate, self.time)
            } else {
                0.0
            };
            if self.once && self.time >= duration {
                self.time = duration;
                if !self.finished {
                    self.finished = true;
                    return true;
                }
            } else if !self.once && duration > 0.0 {
                // A looping cue's clock stays bounded over long sessions.
                self.time = self.time.rem_euclid(duration);
            }
        }
        false
    }
}

/// The clip-time a scrub cue eases toward, or `None` for a playing cue.
// Short combat entry blends preserve contact timing without snapping the stance.
fn cue_blend_step(cue: &PoseCue, step: f32) -> f32 {
    let rate = if matches!(
        cue,
        PoseCue::Gait {
            name: _,
            speed_mps: _
        } | PoseCue::ZombieGait {
            speed_mps: _,
            swing_progress: _,
            flinch_progress: _
        } | PoseCue::Action {
            name: _,
            progress: _
        }
    ) {
        3.0
    } else {
        1.0
    };
    step * rate
}

fn scrub_target_for(cue: &PoseCue, duration: f32) -> Option<f32> {
    match cue {
        PoseCue::Scrub { target, name: _ } => {
            let fraction = if target.is_finite() {
                target.clamp(0.0, 1.0)
            } else {
                0.0
            };
            Some(duration * fraction)
        }
        PoseCue::Idle
        | PoseCue::Walk { speed_mps: _ }
        | PoseCue::Gait {
            name: _,
            speed_mps: _,
        }
        | PoseCue::ZombieGait {
            speed_mps: _,
            swing_progress: _,
            flinch_progress: _,
        }
        | PoseCue::Action {
            name: _,
            progress: _,
        }
        | PoseCue::Sample {
            name: _,
            progress: _,
        }
        | PoseCue::Articulated {
            name: _,
            progress: _,
            joints: _,
        }
        | PoseCue::SampleBlend {
            name: _,
            progress: _,
            from: _,
            from_progress: _,
            weight: _,
        }
        | PoseCue::Clip {
            name: _,
            once: _,
            paused: _,
        } => None,
    }
}

impl CharacterAnimator {
    /// Distributed authored upper-body blend for an isolated native aim gate.
    /// It does not apply a direct head yaw/pitch overlay or move the root/legs.
    pub fn blend_upper_inspection(&mut self, weight: f32) -> bool {
        self.blend_upper_clip(INSPECTION_CLIP, INSPECTION_PROGRESS, weight)
    }

    /// Query candidate inspection blends of a named socket against the
    /// current base pose. Sample the reference once and compose only the
    /// socket's ancestors, leaving the visible pose and skinning untouched.
    pub(crate) fn visit_upper_inspection_node_globals(
        &mut self,
        name: &str,
        weights: impl IntoIterator<Item = f32>,
        mut visit: impl FnMut(f32, Option<Mat4>),
    ) {
        let Some(index) = self
            .rig
            .nodes
            .iter()
            .position(|node| node.name.eq_ignore_ascii_case(name))
        else {
            for weight in weights {
                visit(weight, None);
            }
            return;
        };
        let base_global = self.node_globals.get(index).copied();
        let reference_clip = self
            .clip_index(INSPECTION_CLIP)
            .and_then(|clip| self.clips.as_ref()?.clips.get(clip));
        let Some(reference) = reference_clip else {
            for weight in weights {
                visit(weight, base_global);
            }
            return;
        };
        reference.sample(
            &self.rig,
            &MorphRig {
                defaults: &self.morph_defaults,
                ranges: &self.morph_ranges,
            },
            reference.duration * INSPECTION_PROGRESS,
            false,
            &mut SampleTargets {
                pose: &mut self.clip_a,
                morphs: &mut self.morph_a,
            },
        );

        let mut chain = Vec::new();
        let mut next = Some(index);
        while let Some(node) = next {
            let base = self.pose.get(node).copied();
            let upper = self
                .rig
                .nodes
                .get(node)
                .is_some_and(|rig_node| upper_blend_node(&rig_node.name))
                .then(|| self.clip_a.get(node).copied())
                .flatten();
            chain.push((base, upper));
            next = self
                .rig
                .parent
                .get(node)
                .copied()
                .flatten()
                .map(usize::from);
        }
        for weight in weights {
            let global = if upper_blend_weight(weight) {
                chain
                    .iter()
                    .rev()
                    .map(|(base, upper)| {
                        base.map_or(Mat4::IDENTITY, |base_trs| {
                            upper
                                .map_or(base_trs, |upper_trs| base_trs.blend(upper_trs, weight))
                                .matrix()
                        })
                    })
                    .reduce(|parent, local| parent.mul_mat4(&local))
            } else {
                base_global
            };
            visit(weight, global);
        }
    }

    /// Layer a named authored upper body over the current lower-body gait.
    pub fn blend_upper_clip(&mut self, name: &str, progress: f32, weight: f32) -> bool {
        if !upper_blend_weight(weight) {
            return false;
        }
        let base = self.pose.clone();
        let _reference = self.sample_fraction(name, progress);
        for ((pose, original), node) in self.pose.iter_mut().zip(base).zip(&self.rig.nodes) {
            *pose = if upper_blend_node(&node.name) {
                original.blend(*pose, weight)
            } else {
                original
            };
        }
        self.compose_globals();
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        self.cue = None;
        true
    }

    pub(super) fn fit_feltling_bell_reach(
        &mut self,
        grip: Mat4,
        target: Mat4,
        weight: f32,
    ) -> Option<f32> {
        let right = self.node_global("hand.R")?;
        let authored = right.mul_mat4(&grip);
        // The two ends of the leather strap can be approached from either
        // side. Keep the posed right hand on its side of the actor.
        let facing = if authored.x_axis.dot(target.x_axis) < 0.0 {
            target.mul_mat4(&Mat4::from_rotation_y(std::f32::consts::PI))
        } else {
            target
        };
        let correction = facing.mul_mat4(&authored.inverse());
        let (base, error) = self.apply_bell_reach(correction, weight)?;
        self.bell_reach = Some(Box::new(BellReach {
            base,
            correction,
            lift_time: None,
        }));
        Some(error)
    }

    pub(super) fn begin_bell_lift(&mut self) {
        if let Some(reach) = self.bell_reach.as_mut() {
            reach.lift_time = Some(0.0);
        }
    }

    fn apply_bell_reach(&mut self, correction: Mat4, weight: f32) -> Option<(ArmBase, f32)> {
        let (_, rotation, translation) = correction.to_scale_rotation_translation();
        let eased = Mat4::from_rotation_translation(
            Quat::IDENTITY.slerp(rotation, weight),
            Vec3::ZERO.lerp(translation, weight),
        );
        let (right_plan, right_error) =
            self.arm_reach(["upper_arm.R", "forearm.R", "hand.R"], eased)?;
        let (left_plan, left_error) =
            self.arm_reach(["upper_arm.L", "forearm.L", "hand.L"], eased)?;
        let mut base = [(
            0,
            LocalTrs {
                translation: Vec3::ZERO,
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            },
        ); 6];
        let mut plan = right_plan.into_iter().chain(left_plan);
        for (slot, (node, _)) in base.iter_mut().zip(plan.clone()) {
            let index = self.rig.nodes.iter().position(|joint| joint.name == node)?;
            *slot = (index, *self.pose.get(index)?);
        }
        // This visual overlay preserves the active clip. Even a rejected
        // edit must leave earlier successful edits with a coherent palette.
        let complete = plan.all(|(node, pose)| self.edit_node_global(node, pose));
        self.compute_deltas();
        complete.then_some((base, right_error.max(left_error)))
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "finite posed segments and checked nonzero reach define a bounded two-bone solve"
    )]
    fn arm_reach(
        &self,
        [upper_name, lower_name, hand_name]: [&'static str; 3],
        correction: Mat4,
    ) -> Option<([(&'static str, Mat4); 3], f32)> {
        let (upper_scale, upper_rotation, shoulder) = self
            .node_global(upper_name)?
            .to_scale_rotation_translation();
        let (lower_scale, lower_rotation, elbow) = self
            .node_global(lower_name)?
            .to_scale_rotation_translation();
        let hand = self.node_global(hand_name)?;
        let (hand_scale, _, wrist) = hand.to_scale_rotation_translation();
        let (_, target_rotation, desired) =
            correction.mul_mat4(&hand).to_scale_rotation_translation();
        let first = shoulder.distance(elbow);
        let second = elbow.distance(wrist);
        if first < 0.01 || second < 0.01 || !desired.is_finite() {
            return None;
        }
        let direction = (desired - shoulder).try_normalize()?;
        let distance = shoulder
            .distance(desired)
            .clamp((first - second).abs() + 0.0001, first + second - 0.0001);
        let solved_wrist = shoulder + direction * distance;
        let along =
            distance.mul_add(distance, second.mul_add(-second, first * first)) / (2.0 * distance);
        let height = first.mul_add(first, -along * along).max(0.0).sqrt();
        let elbow_offset = elbow - shoulder;
        let bend = (elbow_offset - direction * elbow_offset.dot(direction))
            .try_normalize()
            .or_else(|| (Vec3::Y - direction * direction.y).try_normalize())?;
        let solved_elbow = shoulder + direction * along + bend * height;
        let upper_delta = Quat::from_rotation_arc(
            elbow_offset.normalize(),
            (solved_elbow - shoulder).normalize(),
        );
        let lower_delta = Quat::from_rotation_arc(
            (wrist - elbow).normalize(),
            (solved_wrist - solved_elbow).normalize(),
        );
        Some((
            [
                (
                    upper_name,
                    Mat4::from_scale_rotation_translation(
                        upper_scale,
                        upper_delta * upper_rotation,
                        shoulder,
                    ),
                ),
                (
                    lower_name,
                    Mat4::from_scale_rotation_translation(
                        lower_scale,
                        lower_delta * lower_rotation,
                        solved_elbow,
                    ),
                ),
                (
                    hand_name,
                    Mat4::from_scale_rotation_translation(
                        hand_scale,
                        target_rotation,
                        solved_wrist,
                    ),
                ),
            ],
            solved_wrist.distance(desired),
        ))
    }

    /// Time of the requested explicit cue, excluding any fallback pose.
    pub(crate) fn active_clip_time(&self, name: &str) -> Option<f32> {
        let index = self.clip_index(name)?;
        self.cue
            .as_ref()
            .filter(|cue| cue.clip == index && cue.once)
            .map(|cue| cue.time)
    }

    pub(crate) fn active_clip_progress(&self, name: &str) -> Option<f32> {
        let index = self.clip_index(name)?;
        let duration = self.clip_duration(name)?;
        let state = self.cue.as_ref().filter(|cue| cue.clip == index)?;
        (duration > 0.0).then(|| (state.time / duration).clamp(0.0, 1.0))
    }

    /// Samples the exact clip fraction owned by a gameplay mechanism. This
    /// uses the same channel interpolation and hierarchy as ordinary animation.
    pub fn sample_fraction(&mut self, name: &str, progress: f32) -> bool {
        let Some(clip) = self.clip_index(name) else {
            return false;
        };
        let Some(duration) = self.clip_duration(name) else {
            return false;
        };
        if !progress.is_finite() {
            return false;
        }
        let time = duration * progress.clamp(0.0, 1.0);
        if self.authored_sample == Some((clip, time.to_bits()))
            && self.cue.as_ref().is_some_and(|state| {
                state.clip == clip && state.time.to_bits() == time.to_bits() && state.paused
            })
            && self.cue_fade.is_none()
        {
            return false;
        }
        self.cue = Some(CueState {
            clip,
            time,
            once: true,
            paused: true,
            finished: false,
            scrub: None,
        });
        self.cue_fade = None;
        if !self.sample_active_cue() {
            return false;
        }
        self.compose_globals();
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        self.authored_sample = Some((clip, time.to_bits()));
        true
    }

    /// Exact authoritative blend. Both gameplay sweeps and the visible actor
    /// use these same samples; no second renderer clock advances this pose.
    pub fn sample_blended_fraction(
        &mut self,
        name: &str,
        progress: f32,
        from: &str,
        from_progress: f32,
        weight: f32,
    ) -> bool {
        if !weight.is_finite() || !progress.is_finite() || !from_progress.is_finite() {
            return false;
        }
        if weight >= 1.0 {
            return self.sample_fraction(name, progress);
        }
        if self.clip_index(name).is_none() || self.clip_index(from).is_none() {
            return false;
        }
        let _previous = self.sample_fraction(from, from_progress);
        let previous = self.pose.clone();
        let previous_morphs = self.morphs.clone();
        let _next = self.sample_fraction(name, progress);
        let blend_weight = weight.clamp(0.0, 1.0);
        for (pose, old) in self.pose.iter_mut().zip(previous) {
            *pose = old.blend(*pose, blend_weight);
        }
        for (value, old) in self.morphs.iter_mut().zip(previous_morphs) {
            *value = (*value - old).mul_add(blend_weight, old);
        }
        self.compose_globals();
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        self.authored_sample = None;
        true
    }

    /// True while an explicit pose cue overrides the locomotion states.
    #[must_use]
    pub const fn has_pose_cue(&self) -> bool {
        self.cue.is_some()
    }

    /// Consumes the one-shot completion of the active cue.
    pub const fn take_cue_finished(&mut self) -> bool {
        let finished = self.cue_finished;
        self.cue_finished = false;
        finished
    }

    /// Advances an explicit pose cue and returns whether the pose changed.
    ///
    /// A cue change crossfades from the displayed pose over the same time
    /// constant the locomotion states use, including interrupted transitions.
    /// One-shot clips hold their last key and report
    /// completion through [`Self::take_cue_finished`].
    // bounded pose arithmetic
    pub fn update_cued(&mut self, delta_seconds: f32, cue: &PoseCue) -> bool {
        let Some(mut reach) = self.bell_reach.take() else {
            return self.update_clip_cue(delta_seconds, cue);
        };
        for (index, pose) in reach.base {
            if let Some(slot) = self.pose.get_mut(index) {
                *slot = pose;
            }
        }
        self.compose_globals();
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        let _changed = self.update_clip_cue(delta_seconds, cue);
        if let Some(previous) = reach.lift_time {
            let time = delta_seconds.max(0.0).mul_add(1.0, previous);
            let weight =
                crate::engine::entities::carry::grip_alignment_weight(time).mul_add(-1.0, 1.0);
            if weight > 0.0
                && let Some((base, _)) = self.apply_bell_reach(reach.correction, weight)
            {
                reach.base = base;
                reach.lift_time = Some(time);
                self.bell_reach = Some(reach);
            }
        }
        true
    }

    fn update_clip_cue(&mut self, delta_seconds: f32, cue: &PoseCue) -> bool {
        if let PoseCue::Articulated {
            name,
            progress,
            joints,
        } = cue
        {
            let clip = self.clip_index(name);
            let key = |revision| clip.map(|index| (index, progress.to_bits(), revision));
            if progress.is_finite()
                && self.cue.as_ref().is_some_and(|state| {
                    Some(state.clip) == clip && state.paused && state.scrub.is_none()
                })
                && self.articulated_sample == key(self.revision)
                && self.matches_articulated_cue(Some(cue), name, *progress)
            {
                return false;
            }
            let changed = self.apply_joint_pose(name, *progress, joints);
            if changed {
                self.articulated_sample = key(self.revision);
            }
            return changed;
        }
        if let PoseCue::Sample { name, progress } = cue {
            return self.sample_fraction(name, *progress);
        }
        if let PoseCue::SampleBlend {
            name,
            progress,
            from,
            from_progress,
            weight,
        } = cue
        {
            return self.sample_blended_fraction(name, *progress, from, *from_progress, *weight);
        }
        self.advance_playback_cue(delta_seconds, cue)
    }

    fn advance_playback_cue(&mut self, delta_seconds: f32, cue: &PoseCue) -> bool {
        let Some(clips) = self.clips.as_ref() else {
            return false;
        };
        if self.rig.nodes.is_empty() {
            return false;
        }
        // A typo'd clip name falls back to the first clip; say so once rather
        // than silently playing the wrong pose.
        if let Some(name) = cue.clip_name()
            && self.clip_index(name).is_none()
        {
            crate::engine::logging::warn_once(
                format!("entity-clip-missing:{name}"),
                format!("[characters] no clip named `{name}`; playing the first clip instead"),
            );
        }
        let step = if delta_seconds.is_finite() {
            delta_seconds.max(0.0)
        } else {
            0.0
        };
        let (clip, once, paused, rate) = self.resolve_cue(cue);
        let Some(active_clip) = clips.clips.get(clip) else {
            return false;
        };
        let duration = active_clip.duration;
        let scrub_target = scrub_target_for(cue, duration);
        let changed = self
            .cue
            .as_ref()
            .is_none_or(|state| state.clip != clip || state.once != once);
        if changed {
            // A crossfade always starts from what is currently on screen: the
            // displayed blend, or the pre-cue pose for the first cue. Retain
            // it once: replacing it every frame would change the fade curve.
            self.clip_b.copy_from_slice(&self.pose);
            self.morph_b.copy_from_slice(&self.morphs);
            self.cue = Some(CueState {
                clip,
                time: 0.0,
                once,
                paused,
                finished: false,
                scrub: scrub_target,
            });
            self.cue_fade = Some(0.0);
            self.cue_finished = false;
        } else if let Some(state) = self.cue.as_mut() {
            state.paused = paused;
            state.scrub = scrub_target;
        }
        let Some(state) = self.cue.as_mut() else {
            return false;
        };
        let previous_time = state.time;
        self.cue_finished |= state.advance(step, rate, duration);
        if let PoseCue::Action { name: _, progress } = cue {
            state.time = duration * progress.clamp(0.0, 1.0);
        }
        let previous_fade = self.cue_fade.map(f32::to_bits);
        if let Some(elapsed) = self.cue_fade.as_mut() {
            *elapsed = (cue_blend_step(cue, step) + *elapsed).min(CUE_BLEND_SETTLE_SECONDS);
        }
        if !changed
            && !self.cue_needs_sample
            && state.time.to_bits() == previous_time.to_bits()
            && self.cue_fade.map(f32::to_bits) == previous_fade
        {
            // Paused cues, completed one-shots and settled scrubs keep their
            // existing pose and revision, avoiding redundant skinning work.
            return false;
        }
        self.cue_needs_sample = false;
        if !self.sample_active_cue() {
            return false;
        }
        self.compose_globals();
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Restarts the active cue at time zero (a one-shot replay hook).
    pub const fn restart_cue(&mut self) {
        self.articulated_sample = None;
        if let Some(state) = self.cue.as_mut() {
            state.time = 0.0;
            state.finished = false;
            self.cue_finished = false;
            self.cue_needs_sample = true;
        }
    }

    /// The best locomotion-kind clip for a model with no literal `walk`/`run`.
    ///
    /// A model may declare its ground/air locomotion through the asset's
    /// `places_entity_clips` metadata instead of a conventional clip name: the
    /// carved pumpkin's `hop_forward` (kind `walk`, 0.5 m/s) and the sheet
    /// ghost's `float_forward` (kind `float`, 0.3 m/s). Kinds are ranked so a
    /// model that declares several picks the most walk-like one, and equal
    /// ranks resolve in model order, so the choice is deterministic.
    fn declared_locomotion_clip(&self) -> Option<usize> {
        const KIND_RANK: [&str; 7] = ["walk", "run", "hop", "float", "fly", "swim", "crawl"];
        let mut best: Option<(usize, usize)> = None;
        for (index, kind) in self.clip_kinds.iter().enumerate() {
            let Some(declared_kind) = kind.as_deref() else {
                continue;
            };
            let Some((rank, _)) = KIND_RANK
                .iter()
                .enumerate()
                .find(|(_, name)| **name == declared_kind)
            else {
                continue;
            };
            if best.is_none_or(|(best_rank, _)| rank < best_rank) {
                best = Some((rank, index));
            }
        }
        best.map(|(_, index)| index)
    }

    /// Resolves a pose cue to `(clip, once, paused, time rate)`.
    ///
    /// * `Idle` uses the `idle` clip.
    /// * `Walk { speed }` picks `run` when the rig has one and the requested
    ///   speed is at least [`RUN_GAIT_MULTIPLIER`] times the walk clip's
    ///   reference speed; otherwise `walk`. When the model has no clip
    ///   literally named `walk`, the first clip whose declared kind is a
    ///   locomotion kind (`walk`, `run`, `hop`, `float`, `fly`, `swim`,
    ///   `crawl`, in that rank order) drives the gait — that is how the
    ///   pumpkin hops and the ghost floats on ordinary `move_to` route steps.
    ///   Either clip plays at `speed / its_own_reference_speed`, and a clip
    ///   with no declared reference falls back to the engine constants, so the
    ///   shipped Spoonerman keeps its 0.26 m/s walk.
    /// * `Clip { name, .. }` looks the name up case-insensitively.
    fn resolve_cue(&self, cue: &PoseCue) -> (usize, bool, bool, f32) {
        match cue {
            PoseCue::Idle => (self.definition.neutral_idle, false, false, 1.0),
            PoseCue::Walk { speed_mps } => {
                let speed = if speed_mps.is_finite() {
                    speed_mps.max(0.0)
                } else {
                    0.0
                };
                let reference_of = |index: usize| {
                    self.clip_reference_speeds
                        .get(index)
                        .copied()
                        .flatten()
                        .unwrap_or(self.walk_reference_speed)
                };
                let literal_walk = self.clip_index("walk");
                let literal_run = self.clip_index("run");
                if let Some(walk_index) = literal_walk {
                    let walk_reference = reference_of(walk_index);
                    if let Some(run_index) = literal_run
                        && speed >= walk_reference * RUN_GAIT_MULTIPLIER
                    {
                        let run_reference = self
                            .clip_reference_speeds
                            .get(run_index)
                            .copied()
                            .flatten()
                            .unwrap_or(RUN_REFERENCE_SPEED_MPS);
                        return (
                            run_index,
                            false,
                            false,
                            (speed / run_reference).clamp(0.05, 4.0),
                        );
                    }
                    return (
                        walk_index,
                        false,
                        false,
                        (speed / walk_reference).clamp(0.05, 4.0),
                    );
                }
                // No conventional name: the model's own declared locomotion
                // kind wins, so `hop_forward`/`float_forward` play at their
                // authored speed on an ordinary walk cue.
                if let Some(index) = self.declared_locomotion_clip() {
                    return (
                        index,
                        false,
                        false,
                        (speed / reference_of(index)).clamp(0.05, 4.0),
                    );
                }
                let fallback = literal_run.unwrap_or(0);
                let reference = self
                    .clip_reference_speeds
                    .get(fallback)
                    .copied()
                    .flatten()
                    .unwrap_or(self.walk_reference_speed);
                (fallback, false, false, (speed / reference).clamp(0.05, 4.0))
            }
            PoseCue::Clip { name, once, paused } => {
                (self.clip_index(name).unwrap_or(0), *once, *paused, 1.0)
            }
            PoseCue::Gait { name, speed_mps } => self.resolve_gait(name, *speed_mps),
            PoseCue::ZombieGait {
                speed_mps,
                swing_progress: _,
                flinch_progress: _,
            } => self.resolve_gait(cue.clip_name().unwrap_or_default(), *speed_mps),
            // A scrub cue never advances on its own: `update_cued` eases its
            // time toward the authored fraction instead.
            PoseCue::Scrub { name, target: _ } => {
                (self.clip_index(name).unwrap_or(0), true, false, 1.0)
            }
            PoseCue::Sample { name, progress: _ }
            | PoseCue::Action { name, progress: _ }
            | PoseCue::Articulated {
                name,
                progress: _,
                joints: _,
            }
            | PoseCue::SampleBlend {
                name,
                progress: _,
                from: _,
                from_progress: _,
                weight: _,
            } => (self.clip_index(name).unwrap_or(0), true, true, 1.0),
        }
    }

    fn resolve_gait(&self, name: &str, speed_mps: f32) -> (usize, bool, bool, f32) {
        let clip = self.clip_index(name).unwrap_or(0);
        let reference = self
            .clip_reference_speeds
            .get(clip)
            .copied()
            .flatten()
            .unwrap_or(self.walk_reference_speed);
        let rate = if speed_mps.is_finite() {
            (speed_mps / reference).clamp(0.0, 4.0)
        } else {
            0.0
        };
        (clip, false, false, rate)
    }

    /// Samples the active cue (and its crossfade source) into the pose buffers.
    fn sample_active_cue(&mut self) -> bool {
        let Some(clips) = self.clips.as_ref() else {
            return false;
        };
        let Some(state) = self.cue.as_ref() else {
            return false;
        };
        let clip = state.clip;
        let time = state.time;
        let once = state.once;
        let fade = self
            .cue_fade
            .filter(|elapsed| *elapsed < CUE_BLEND_SETTLE_SECONDS)
            .map_or(1.0, |elapsed| {
                1.0 - (-elapsed / BLEND_TIME_CONSTANT_S).exp()
            });
        let Some(active) = clips.clips.get(clip) else {
            return false;
        };
        self.authored_sample = None;
        active.sample(
            &self.rig,
            &MorphRig {
                defaults: &self.morph_defaults,
                ranges: &self.morph_ranges,
            },
            time,
            !once,
            &mut SampleTargets {
                pose: &mut self.clip_a,
                morphs: &mut self.morph_a,
            },
        );
        if fade < 1.0 {
            for (node, (previous_pose, active_pose)) in self
                .pose
                .iter_mut()
                .zip(self.clip_b.iter().zip(self.clip_a.iter()))
            {
                *node = previous_pose.blend(*active_pose, fade);
            }
            for (slot, (previous_morph, active_morph)) in self
                .morphs
                .iter_mut()
                .zip(self.morph_b.iter().zip(self.morph_a.iter()))
            {
                *slot = (*active_morph - *previous_morph).mul_add(fade, *previous_morph);
            }
        } else {
            for (node, active_pose) in self.pose.iter_mut().zip(self.clip_a.iter()) {
                *node = *active_pose;
            }
            self.morphs.copy_from_slice(&self.morph_a);
        }
        if fade >= 1.0 {
            self.cue_fade = None;
        }
        true
    }

    /// A transient local head rotation, calibrated against the rig's rest
    /// heading. The authored pose buffer is unchanged after publishing.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Bounded f32 vector and quaternion pose composition has no panic or integer overflow path."
    )]
    pub(super) fn apply_head_gaze(&mut self, target: Vec3) -> bool {
        if self.rigid || !target.is_finite() {
            return false;
        }
        let Some(head) = self
            .rig
            .nodes
            .iter()
            .position(|node| node.name.eq_ignore_ascii_case("head"))
        else {
            return false;
        };
        self.compose_globals();
        let Some((global, rest)) = self
            .node_globals
            .get(head)
            .zip(self.rig.rest_global.get(head))
        else {
            return false;
        };
        let direction = (target - global.w_axis.truncate()).normalize_or_zero();
        let forward = global
            .transform_vector3(rest.inverse().transform_vector3(Vec3::Z))
            .normalize_or_zero();
        if direction == Vec3::ZERO || forward == Vec3::ZERO {
            return false;
        }
        let yaw = crate::engine::entity::angle_difference(
            forward.x.atan2(forward.z),
            direction.x.atan2(direction.z),
        )
        .clamp(-1.25, 1.25);
        let pitch = (direction.y.atan2(direction.x.hypot(direction.z))
            - forward.y.atan2(forward.x.hypot(forward.z)))
        .clamp(-0.4, 0.4);
        let yaw_rotation = Quat::from_rotation_y(yaw);
        let right = Vec3::Y.cross(yaw_rotation * forward).normalize_or_zero();
        let gaze = if right == Vec3::ZERO {
            yaw_rotation
        } else {
            Quat::from_axis_angle(right, -pitch) * yaw_rotation
        };
        let parent = self
            .rig
            .parent
            .get(head)
            .copied()
            .flatten()
            .and_then(|node| self.node_globals.get(usize::from(node)))
            .map_or(Quat::IDENTITY, |matrix| {
                matrix.to_scale_rotation_translation().1
            });
        let Some(pose) = self.pose.get_mut(head) else {
            return false;
        };
        let original = pose.rotation;
        pose.rotation = parent.inverse() * gaze * parent * original;
        self.compose_globals();
        if let Some(base_pose) = self.pose.get_mut(head) {
            base_pose.rotation = original;
        }
        self.compute_deltas();
        self.revision = self.revision.wrapping_add(1);
        true
    }
}
