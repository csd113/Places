//! The base shoulder stays on the body. Solve a two-link reach only for
//! free player arms. Authored clips normally supply their own wrist tracks.
use super::{Clip, LocalTrs, Mat4, Quat, Request, Rig, Source, Vec3, Wrist, ease};

pub(super) struct ArmBones {
    pub side: f32,
    upper: usize,
    lower: usize,
    pub hand: usize,
    fingers: [[usize; 2]; 5],
}

impl ArmBones {
    pub(super) fn new(rig: &Rig, suffix: &str, side: f32) -> Option<Self> {
        let node = |name: &str| {
            rig.nodes
                .iter()
                .position(|n| n.name.strip_suffix(suffix) == Some(name))
        };
        Some(Self {
            side,
            upper: node("upper_arm")?,
            lower: node("forearm")?,
            hand: node("hand")?,
            fingers: [
                [node("index.01")?, node("index.02")?],
                [node("middle.01")?, node("middle.02")?],
                [node("ring.01")?, node("ring.02")?],
                [node("pinky.01")?, node("pinky.02")?],
                [node("thumb.01")?, node("thumb.02")?],
            ],
        })
    }

    /// Interpolate rotations and longitudinal reach, never the endpoints of
    /// a bent limb. A linear elbow blend can collapse an arm mid-transition.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "bounded model-space distances and normalized segment axes"
    )]
    fn reach(&self, globals: &mut [Mat4], target: Wrist, authored: bool) -> Option<Mat4> {
        let (_, upper_rotation, shoulder) =
            globals.get(self.upper)?.to_scale_rotation_translation();
        let (_, lower_rotation, elbow) = globals.get(self.lower)?.to_scale_rotation_translation();
        let (_, hand_rotation, wrist) = globals.get(self.hand)?.to_scale_rotation_translation();
        let upper = elbow - shoulder;
        let lower = wrist - elbow;
        let offset = target.point - shoulder;
        let aim = offset.try_normalize()?;
        let distance = offset.length().clamp(0.10, 1.18);
        // Follow the keyed elbow plane for authored contacts. A free player
        // arm bends outwards even when aiming straight at the camera axis.
        let pole = if authored {
            upper
        } else {
            Vec3::new(self.side * 0.64, -1.0, -0.2)
        };
        let bend = (pole - aim * pole.dot(aim)).normalize_or(Vec3::X * self.side);
        // The solver's small-item hold is 85 cm from the eye, past R2's
        // half-metre arm span. Never pull the real prop closer to fit the mesh.
        let scale = (distance / (0.97 * (upper.length() + lower.length()))).max(1.0);
        let a = upper.length() * scale;
        let b = lower.length() * scale;
        let along = distance.mul_add(distance, a.mul_add(a, -b * b)) / (2.0 * distance);
        let raised = a.mul_add(a, -along * along).max(0.0).sqrt();
        let first = aim * along + bend * raised;
        let second = aim * distance - first;
        let t = target.influence;
        let stretch = Vec3::new(1.0, (scale - 1.0).mul_add(t, 1.0), 1.0);
        let segment = |origin: Vec3, from: Vec3, to: Vec3, rotation: Quat| {
            let arc = Quat::from_rotation_arc(from.try_normalize()?, to.try_normalize()?);
            let turn = Quat::IDENTITY.slerp(arc, t);
            Some((
                Mat4::from_scale_rotation_translation(stretch, turn * rotation, origin),
                origin + turn * from * stretch.y,
            ))
        };
        let (upper_pose, new_elbow) = segment(shoulder, upper, first, upper_rotation)?;
        let (lower_pose, new_wrist) = segment(new_elbow, lower, second, lower_rotation)?;
        let hand =
            Mat4::from_rotation_translation(hand_rotation.slerp(target.rotation, t), new_wrist);
        *globals.get_mut(self.upper)? = upper_pose;
        *globals.get_mut(self.lower)? = lower_pose;
        *globals.get_mut(self.hand)? = hand;
        Some(hand)
    }
}

impl Wrist {
    fn blend(start: Option<Self>, end: Option<Self>, t: f32) -> Option<Self> {
        match (start, end) {
            (_, goal) if t >= 1.0 => goal,
            (Some(a), Some(b)) => Some(Self {
                point: a.point.lerp(b.point, t),
                rotation: a.rotation.slerp(b.rotation, t),
                influence: (b.influence - a.influence).mul_add(t, a.influence),
            }),
            (Some(a), None) => Some(Self {
                influence: a.influence * (1.0 - t),
                ..a
            }),
            (None, Some(b)) => Some(Self {
                influence: b.influence * t,
                ..b
            }),
            (None, None) => None,
        }
    }
}

#[derive(Default)]
pub(super) struct Arm {
    key: Option<(usize, Source)>,
    progress: u8,
    elapsed: f32,
    from: Option<Wrist>,
    wrist: Option<Wrist>,
    grip: Option<Wrist>,
    rotations: [[Quat; 2]; 5],
    previous: Option<[[Quat; 2]; 5]>,
    pub visible: bool,
}

impl Arm {
    pub(super) const fn last_grip(&self) -> Option<Wrist> {
        self.grip
    }

    pub(super) fn apply(
        &mut self,
        bones: &ArmBones,
        request: Request,
        step: f32,
        clips: &[Clip],
        base: &[LocalTrs],
        globals: &mut [Mat4],
    ) {
        let Some(clip) = clips.get(request.clip) else {
            return;
        };
        // Retarget from the last *displayed* sample, including a partially
        // completed pickup, release or tool change.
        let key = (request.clip, request.source);
        if self.key != Some(key) || request.progress < self.progress {
            self.previous = self.key.map(|_| self.rotations);
            self.from = self.wrist;
            self.key = Some(key);
            // A paused authored pose (including a seek) has no future
            // simulation step in which to finish a transition.
            self.elapsed =
                if step == 0.0 && matches!(request.source, Source::Body | Source::Socket(_)) {
                    request.transition
                } else {
                    0.0
                };
        }
        self.progress = request.progress;
        self.elapsed = (self.elapsed + step).min(request.transition);
        let t = ease(self.elapsed / request.transition);
        self.wrist = Wrist::blend(self.from, request.target, t);
        self.visible = request.visible || self.wrist.is_some_and(|w| w.influence > 0.0);
        match request.source {
            Source::Load(_) => self.grip = self.wrist,
            Source::Gesture(kind) if kind.releases() => {}
            Source::Body
            | Source::Socket(_)
            | Source::Travel(_)
            | Source::Gesture(_)
            | Source::Tool => {
                self.grip = None;
            }
        }
        let Some(wrist) = self
            .wrist
            .and_then(|goal| {
                bones.reach(
                    globals,
                    goal,
                    matches!(request.source, Source::Body | Source::Socket(_)),
                )
            })
            .or_else(|| globals.get(bones.hand).copied())
        else {
            return;
        };
        let phase = if matches!(request.source, Source::Load(_)) {
            t
        } else {
            request.phase.clamp(0.0, 1.0)
        };
        let time = clip.duration * phase;
        for ((chain, rotations), prior) in bones
            .fingers
            .into_iter()
            .zip(&mut self.rotations)
            .zip(self.previous.unwrap_or_default())
        {
            let mut parent = wrist;
            for ((joint, rotation), previous) in chain.into_iter().zip(rotations).zip(prior) {
                if let Some(source) = base.get(joint)
                    && let Some(sample) = clip
                        .channels
                        .get(joint)
                        .and_then(|tracks| tracks.first())
                        .and_then(|track| track.sample_rotation(time))
                    && let Some(slot) = globals.get_mut(joint)
                {
                    let start = if self.previous.is_some() {
                        previous
                    } else {
                        source.rotation
                    };
                    let goal = source.rotation.slerp(sample, request.strength);
                    *rotation = start.slerp(goal, t);
                    *slot = parent.mul_mat4(
                        &LocalTrs {
                            rotation: *rotation,
                            ..*source
                        }
                        .matrix(),
                    );
                    parent = *slot;
                }
            }
        }
    }
}
