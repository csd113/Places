//! Sample animation channels, morph weights and locomotion crossfades for a rig.

use super::rig::{LocalTrs, Rig};
use super::{
    AIRBORNE, BLEND_TIME_CONSTANT_S, CROUCH_WALKING, CROUCHING, CharacterAnimator, IDLE,
    STATE_COUNT, SURFACE_SWIMMING, SWIMMING, WALKING,
};
use crate::engine::gltf::{AnimationInterpolation, PropAnimation};
use glam::{Quat, Vec3};
use std::sync::Arc;

/// One sampled animation channel, pre-indexed for playback.
#[derive(Clone, Debug)]
pub(super) struct Channel {
    pub(super) path: crate::engine::gltf::AnimationPath,
    interpolation: AnimationInterpolation,
    times: Vec<f32>,
    values: Vec<f32>,
    values_per_key: usize,
}

impl Channel {
    /// Builds a playback channel from one parsed channel.
    fn from_channel(channel: &crate::engine::gltf::PropAnimationChannel) -> Self {
        Self {
            path: channel.path,
            interpolation: channel.interpolation,
            times: channel.times.clone(),
            values: channel.values.clone(),
            values_per_key: channel.values_per_key,
        }
    }

    /// Value tuples stored per keyframe (three for CUBICSPLINE).
    const fn tuples_per_key(&self) -> usize {
        match self.interpolation {
            AnimationInterpolation::CubicSpline => 3,
            AnimationInterpolation::Linear | AnimationInterpolation::Step => 1,
        }
    }

    /// The tuple index that holds the key's value (CUBICSPLINE stores the
    /// in-tangent first).
    const fn value_tuple(&self) -> usize {
        match self.interpolation {
            AnimationInterpolation::CubicSpline => 1,
            AnimationInterpolation::Linear | AnimationInterpolation::Step => 0,
        }
    }

    /// Samples one component of the channel at `time`.
    ///
    /// STEP holds the previous key, LINEAR interpolates, and CUBICSPLINE
    /// evaluates the spec's Hermite form with the key's out-tangent and the
    /// next key's in-tangent scaled by the key interval. Before the first and
    /// after the last timestamp the channel holds that key's value.
    // bounded keyframe arithmetic
    fn sample_component(&self, time: f32, component: usize) -> Option<f32> {
        let (index, blend) = self.key_at(time)?;
        let stride = self.values_per_key;
        let tuples = self.tuples_per_key();
        let value_tuple = self.value_tuple();
        let tuple_base = |key: usize, tuple: usize| {
            key.saturating_mul(stride)
                .saturating_mul(tuples)
                .saturating_add(tuple.saturating_mul(stride))
                .saturating_add(component)
        };
        match self.interpolation {
            AnimationInterpolation::Step => {
                self.values.get(tuple_base(index, value_tuple)).copied()
            }
            AnimationInterpolation::Linear => {
                let a = self.values.get(tuple_base(index, value_tuple)).copied()?;
                if blend <= 0.0 {
                    return Some(a);
                }
                let next = index.saturating_add(1);
                let b = self.values.get(tuple_base(next, value_tuple)).copied()?;
                Some((b - a).mul_add(blend, a))
            }
            AnimationInterpolation::CubicSpline => {
                let v0 = self.values.get(tuple_base(index, 1)).copied()?;
                let m0 = self
                    .values
                    .get(tuple_base(index, 2))
                    .copied()
                    .unwrap_or(0.0);
                if blend <= 0.0 {
                    return Some(v0);
                }
                let next = index.saturating_add(1);
                let v1 = self.values.get(tuple_base(next, 1)).copied()?;
                let m1 = self.values.get(tuple_base(next, 0)).copied().unwrap_or(0.0);
                let delta = self
                    .times
                    .get(next)
                    .zip(self.times.get(index))
                    .map_or(0.0, |(end, start)| (end - start).max(0.0));
                let t = blend;
                let t2 = t * t;
                let t3 = t2 * t;
                let h00 = (2.0f32).mul_add(t3, (-3.0f32).mul_add(t2, 1.0));
                let h10 = t3 + (-2.0f32).mul_add(t2, t);
                let h01 = (-2.0f32).mul_add(t3, 3.0 * t2);
                let h11 = t3 - t2;
                Some(h11.mul_add(
                    delta * m1,
                    h01.mul_add(v1, h10.mul_add(delta * m0, h00 * v0)),
                ))
            }
        }
    }

    /// Samples one rotation key at `time`.
    ///
    /// LINEAR rotations use spherical interpolation with the shortest arc (the
    /// glTF recommendation); STEP holds and CUBICSPLINE evaluates the Hermite
    /// form component-wise, then normalizes. A degenerate result keeps the
    /// caller's current rotation.
    pub(super) fn sample_rotation(&self, time: f32) -> Option<Quat> {
        let (index, blend) = self.key_at(time)?;
        let read = |key: usize, tuple: usize| -> Quat {
            let base = key
                .saturating_mul(self.values_per_key)
                .saturating_mul(self.tuples_per_key())
                .saturating_add(tuple.saturating_mul(self.values_per_key));
            Quat::from_xyzw(
                self.values.get(base).copied().unwrap_or(0.0),
                self.values
                    .get(base.saturating_add(1))
                    .copied()
                    .unwrap_or(0.0),
                self.values
                    .get(base.saturating_add(2))
                    .copied()
                    .unwrap_or(0.0),
                self.values
                    .get(base.saturating_add(3))
                    .copied()
                    .unwrap_or(1.0),
            )
        };
        let finished = match self.interpolation {
            AnimationInterpolation::Step => read(index, self.value_tuple()),
            AnimationInterpolation::Linear => {
                let a = read(index, self.value_tuple());
                if blend <= 0.0 {
                    a
                } else {
                    let b = read(index.saturating_add(1), self.value_tuple());
                    a.slerp(b, blend)
                }
            }
            AnimationInterpolation::CubicSpline => Quat::from_xyzw(
                self.sample_component(time, 0)?,
                self.sample_component(time, 1)?,
                self.sample_component(time, 2)?,
                self.sample_component(time, 3)?,
            ),
        };
        if finished.length_squared() > f32::EPSILON {
            Some(finished.normalize())
        } else {
            None
        }
    }

    /// Samples one key at `time` and writes it into the node's local pose, or
    /// into the morph weight slice for a `weights` channel.
    fn apply(
        &self,
        time: f32,
        pose: &mut LocalTrs,
        morphs: &mut [f32],
        morph_range: Option<(usize, usize)>,
    ) {
        let read = |component: usize| self.sample_component(time, component).unwrap_or(0.0);
        match self.path {
            crate::engine::gltf::AnimationPath::Translation => {
                pose.translation = Vec3::new(read(0), read(1), read(2));
            }
            crate::engine::gltf::AnimationPath::Scale => {
                pose.scale = Vec3::new(read(0), read(1), read(2));
            }
            crate::engine::gltf::AnimationPath::Rotation => {
                if let Some(quat) = self.sample_rotation(time) {
                    pose.rotation = quat;
                }
            }
            crate::engine::gltf::AnimationPath::Weights => {
                let Some((start, count)) = morph_range else {
                    return;
                };
                for index in 0..count {
                    if let Some(slot) = morphs.get_mut(start.saturating_add(index)) {
                        *slot = read(index);
                    }
                }
            }
        }
    }

    /// The bracketing key index at `time` and the interpolation factor towards
    /// the next key (always 0 for STEP or the last key).
    fn key_at(&self, time: f32) -> Option<(usize, f32)> {
        if self.times.is_empty() {
            return None;
        }
        if time <= *self.times.first()? {
            return Some((0, 0.0));
        }
        let last = self.times.len().saturating_sub(1);
        if time >= *self.times.get(last)? {
            return Some((last, 0.0));
        }
        // `partition_point` returns the first index whose time is greater than
        // `time`; the key before it brackets the sample.
        let after = self.times.partition_point(|key| *key <= time);
        let index = after.saturating_sub(1).min(last);
        let blend = match self.interpolation {
            AnimationInterpolation::Step => 0.0,
            AnimationInterpolation::Linear | AnimationInterpolation::CubicSpline => {
                let start = *self.times.get(index)?;
                let end = *self.times.get(index.saturating_add(1))?;
                if end > start {
                    ((time - start) / (end - start)).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            }
        };
        Some((index, blend))
    }
}

/// The per-model morph defaults and node ranges one clip sample needs.
pub(super) struct MorphRig<'a> {
    pub(super) defaults: &'a [f32],
    pub(super) ranges: &'a [(u16, u16, u16)],
}

/// The pose and morph buffers one clip sample writes into.
pub(super) struct SampleTargets<'a> {
    pub(super) pose: &'a mut [LocalTrs],
    pub(super) morphs: &'a mut [f32],
}

/// One clip's channels grouped by target node.
#[derive(Clone, Debug)]
pub(super) struct Clip {
    pub(super) duration: f32,
    /// `channels[node]` drives that node; most nodes have no channel.
    pub(super) channels: Vec<Vec<Channel>>,
}

/// Clip playback state: which clip each state plays and the crossfade.
#[derive(Clone)]
pub(super) struct ClipPlayer {
    pub(super) clips: Arc<Vec<Clip>>,
    /// The clip each locomotion state plays; every entry is valid.
    state_clip: [usize; STATE_COUNT],
    pub(super) active: usize,
    pub(super) previous: Option<usize>,
    /// Seconds since the active clip was selected.
    elapsed: f32,
    /// Only rigs with the explicit jump and landing pair opt into one-shot playback.
    pub(super) jump_land: Option<(usize, usize)>,
    previous_elapsed: f32,
}

/// A neutral standing interface takes precedence over task-specific idles.
pub(super) fn neutral_idle_clip<'a>(
    names: impl Iterator<Item = (usize, &'a str)>,
) -> Option<usize> {
    let mut standing = None;
    let mut relaxed = None;
    for (index, name) in names {
        if name.eq_ignore_ascii_case("idle") {
            return Some(index);
        }
        if standing.is_none() && name.eq_ignore_ascii_case("pose_stand") {
            standing = Some(index);
        }
        if relaxed.is_none() && name.eq_ignore_ascii_case("idle_relaxed") {
            relaxed = Some(index);
        }
    }
    standing.or(relaxed)
}

impl ClipPlayer {
    /// Builds playback from the model's clips and the case-insensitive name
    /// heuristics.
    pub(super) fn new(animations: &[PropAnimation], node_count: usize) -> Option<Self> {
        if animations.is_empty() {
            return None;
        }
        let clips: Vec<Clip> = animations
            .iter()
            .map(|animation| Clip::new(animation, node_count))
            .collect();
        let mut state_clip: [Option<usize>; STATE_COUNT] = [None; STATE_COUNT];
        // A pose library may list carry_idle/carry_walk before its ordinary
        // standing and walking interfaces. Keep those tasks explicit while
        // preserving the existing heuristics for other partial clip sets.
        if animations.iter().any(|animation| {
            animation.name.eq_ignore_ascii_case("pose_stand")
                || animation.name.eq_ignore_ascii_case("idle_relaxed")
        }) {
            if let Some(entry) = state_clip.get_mut(IDLE) {
                *entry = neutral_idle_clip(
                    animations
                        .iter()
                        .enumerate()
                        .map(|(index, animation)| (index, animation.name.as_str())),
                );
            }
            if let Some(entry) = state_clip.get_mut(WALKING) {
                *entry = animations
                    .iter()
                    .position(|animation| animation.name.eq_ignore_ascii_case("walk"))
                    .or_else(|| {
                        animations
                            .iter()
                            .position(|animation| animation.name.eq_ignore_ascii_case("run"))
                    });
            }
        }
        for (index, animation) in animations.iter().enumerate() {
            let name = animation.name.to_ascii_lowercase();
            let slot = if name == "crouch_idle" {
                Some(CROUCHING)
            } else if name == "crouch_walk" {
                Some(CROUCH_WALKING)
            } else if name.contains("idle") {
                Some(IDLE)
            } else if name.contains("walk") || name.contains("run") {
                Some(WALKING)
            } else if name.contains("jump")
                || name.contains("fall")
                || (name.contains("air") && !name.contains("chair"))
            {
                Some(AIRBORNE)
            } else if name.contains("swim") {
                Some(SWIMMING)
            } else {
                None
            };
            if let Some(morph_slot) = slot {
                if state_clip.get(morph_slot).is_some_and(Option::is_none)
                    && let Some(entry) = state_clip.get_mut(morph_slot)
                {
                    *entry = Some(index);
                }
                if morph_slot == SWIMMING
                    && state_clip
                        .get(SURFACE_SWIMMING)
                        .is_some_and(Option::is_none)
                    && let Some(entry) = state_clip.get_mut(SURFACE_SWIMMING)
                {
                    *entry = Some(index);
                }
            }
        }
        // A state with no named clip falls back to the idle clip, then to the
        // first clip, so a partial clip set still plays something.
        let fallback = state_clip.get(IDLE).copied().flatten().unwrap_or(0);
        // Match the explicit pair before the loose "air" match in "stairs_up".
        let jump_land = animations
            .iter()
            .position(|clip| clip.name == "jump")
            .zip(animations.iter().position(|clip| clip.name == "land"));
        if let Some((jump, _)) = jump_land
            && let Some(entry) = state_clip.get_mut(AIRBORNE)
        {
            *entry = Some(jump);
        }
        let mut resolved = [0usize; STATE_COUNT];
        for (slot, entry) in resolved.iter_mut().enumerate() {
            *entry = state_clip.get(slot).copied().flatten().unwrap_or(fallback);
        }
        Some(Self {
            clips: Arc::new(clips),
            state_clip: resolved,
            jump_land,
            previous_elapsed: 0.0,
            active: resolved.get(IDLE).copied().unwrap_or(0),
            previous: None,
            elapsed: BLEND_TIME_CONSTANT_S,
        })
    }

    /// Airborne motion follows stance, independent of the looping gait clock.
    /// A long fall holds the final pose until the grounded sample arrives.
    fn sample_clock(&self, index: usize, elapsed: f32, clock: f32) -> (f32, bool) {
        if self
            .jump_land
            .is_some_and(|(jump, land)| index == jump || index == land)
        {
            (elapsed, false)
        } else {
            (clock, true)
        }
    }

    /// Advances the crossfade and returns the blend factor from the previous
    /// clip's pose (0) to the active clip's pose (1).
    fn advance(&mut self, delta_seconds: f32, state: usize) -> f32 {
        let wanted = if let Some((jump, land)) = self.jump_land
            // Crouch can take over in midair. Only upright ground states
            // confirm a landing in the shared locomotion snapshot.
            && matches!(state, IDLE | WALKING)
            && (self.active == jump
                || (self.active == land
                    && self
                        .clips
                        .get(land)
                        .is_some_and(|clip| self.elapsed < clip.duration * 0.42)))
        {
            land
        } else {
            self.state_clip.get(state).copied().unwrap_or(self.active)
        };
        if wanted != self.active {
            self.previous = Some(self.active);
            self.previous_elapsed = self.elapsed;
            self.active = wanted;
            self.elapsed = 0.0;
        }
        self.elapsed += delta_seconds;
        self.previous_elapsed += delta_seconds;
        let fade = if let Some((jump, land)) = self.jump_land
            && (wanted == jump || wanted == land || self.previous == Some(land))
        {
            // Release the legs early enough to resume a moving ground stride.
            let duration = if wanted == jump || wanted == land {
                0.075
            } else {
                0.18
            };
            let t = (self.elapsed / duration).clamp(0.0, 1.0);
            t * t * 2.0_f32.mul_add(-t, 3.0)
        } else {
            1.0 - (-self.elapsed / BLEND_TIME_CONSTANT_S).exp()
        };
        if fade >= 0.999 {
            self.previous = None;
        }
        fade
    }
}

impl Clip {
    fn new(animation: &PropAnimation, node_count: usize) -> Self {
        let mut channels: Vec<Vec<Channel>> = (0..node_count).map(|_| Vec::new()).collect();
        for channel in &animation.channels {
            let Some(slot) = channels.get_mut(usize::from(channel.node)) else {
                continue;
            };
            slot.push(Channel::from_channel(channel));
        }
        Self {
            duration: animation.duration,
            channels,
        }
    }

    /// Samples the clip at `time` into per-node local poses that start from
    /// the rest pose, plus the clip's morph weights. `looping` wraps the time;
    /// a one-shot clamps it to the clip's end so the last pose is held.
    pub(super) fn sample(
        &self,
        rig: &Rig,
        morph: &MorphRig<'_>,
        time: f32,
        looping: bool,
        out: &mut SampleTargets<'_>,
    ) {
        for (node, pose) in rig.nodes.iter().enumerate() {
            let Some(slot) = out.pose.get_mut(node) else {
                continue;
            };
            *slot = LocalTrs::from_node(pose);
        }
        for (slot, default) in out.morphs.iter_mut().zip(morph.defaults.iter()) {
            *slot = *default;
        }
        let sample_time = if time.is_finite() { time } else { 0.0 };
        let local_time = if self.duration > 0.0 {
            if looping {
                sample_time.rem_euclid(self.duration)
            } else {
                sample_time.clamp(0.0, self.duration)
            }
        } else {
            0.0
        };
        for (node, node_channels) in self.channels.iter().enumerate() {
            let Some(slot) = out.pose.get_mut(node) else {
                continue;
            };
            let morph_range = u16::try_from(node).ok().and_then(|node_index| {
                morph
                    .ranges
                    .iter()
                    .find(|(candidate, _, count)| *candidate == node_index && *count > 0)
                    .map(|(_, start, count)| (usize::from(*start), usize::from(*count)))
            });
            for channel in node_channels {
                channel.apply(local_time, slot, out.morphs, morph_range);
            }
        }
    }
}

impl CharacterAnimator {
    /// Samples the locomotion state's clip pair into the pose buffers.
    ///
    /// Returns whether the sampled pose or morph weights changed. A rig with
    /// no clips retains the time-varying procedural driver.
    pub(super) fn sample_locomotion_clips(&mut self, step: f32, state: usize) -> bool {
        let Some(clips) = self.clips.as_mut() else {
            self.apply_procedural_pose();
            return true;
        };

        let fade = clips.advance(step, state);
        let active_index = clips.active;
        let previous_index = clips.previous;
        let Some(active) = clips.clips.get(active_index) else {
            return false;
        };
        if self.rig.nodes.is_empty() {
            return false;
        }
        let (active_time, active_loop) =
            clips.sample_clock(active_index, clips.elapsed, self.clock);
        active.sample(
            &self.rig,
            &MorphRig {
                defaults: &self.morph_defaults,
                ranges: &self.morph_ranges,
            },
            active_time,
            active_loop,
            &mut SampleTargets {
                pose: &mut self.clip_a,
                morphs: &mut self.morph_a,
            },
        );
        let blend_weight = match previous_index
            .and_then(|index| clips.clips.get(index).map(|clip| (index, clip)))
        {
            Some((index, previous)) => {
                let (previous_time, previous_loop) =
                    clips.sample_clock(index, clips.previous_elapsed, self.clock);
                previous.sample(
                    &self.rig,
                    &MorphRig {
                        defaults: &self.morph_defaults,
                        ranges: &self.morph_ranges,
                    },
                    previous_time,
                    previous_loop,
                    &mut SampleTargets {
                        pose: &mut self.clip_b,
                        morphs: &mut self.morph_b,
                    },
                );
                fade
            }
            None => 1.0,
        };
        let mut changed = false;
        if blend_weight < 0.999 {
            for (node, (previous, active_pose)) in self
                .pose
                .iter_mut()
                .zip(self.clip_b.iter().zip(self.clip_a.iter()))
            {
                let sampled = previous.blend(*active_pose, blend_weight);
                changed |= *node != sampled;
                *node = sampled;
            }
            for (slot, (previous, active_morph)) in self
                .morphs
                .iter_mut()
                .zip(self.morph_b.iter().zip(self.morph_a.iter()))
            {
                let sampled = (*active_morph - *previous).mul_add(blend_weight, *previous);
                changed |= slot.to_bits() != sampled.to_bits();
                *slot = sampled;
            }
        } else {
            for (node, active_pose) in self.pose.iter_mut().zip(self.clip_a.iter()) {
                changed |= *node != *active_pose;
                *node = *active_pose;
            }
            changed |= self.morphs != self.morph_a;
            self.morphs.copy_from_slice(&self.morph_a);
        }
        changed
    }

    /// Duration of an explicitly named clip, without a fallback selection.
    #[must_use]
    pub fn clip_duration(&self, name: &str) -> Option<f32> {
        let index = self.clip_index(name)?;
        self.clips
            .as_ref()?
            .clips
            .get(index)
            .map(|clip| clip.duration)
    }

    /// The clip index whose lower-cased name matches `name`, if any.
    #[must_use]
    pub fn clip_index(&self, name: &str) -> Option<usize> {
        // Finger masks are layer inputs, never stand-alone route cues.
        if self.definition.hands.is_some()
            && name
                .get(..3)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("hc_"))
        {
            return None;
        }
        let direct = |requested: &str| {
            self.named
                .iter()
                .find(|(candidate, _)| candidate.eq_ignore_ascii_case(requested))
                .map(|(_, index)| *index)
        };
        direct(name).or_else(|| {
            let (_, source) = self
                .definition
                .aliases
                .iter()
                .find(|(alias, _)| alias.eq_ignore_ascii_case(name))?;
            direct(source)
        })
    }
}
