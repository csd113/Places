//! Targets are in the character's unscaled, +Z-forward model space. No
//! correction in this module writes back to a physics body or a socket.
use super::{
    CharacterAnimator, GripVolume, HandLayer, HandRig, HandTravel, Mat4, PlayerHands, Quat,
    Request, Source, ToolViewPose, Vec3, Wrist, ease,
};
use crate::engine::{
    scene::{AuthoredGrip, GestureKind, HandGesture},
    tools::ToolViewKind,
};
use glam::Mat3;

/// Choose faces in prop space once. Re-selecting the nearest face while
/// turning would jump a palm to the next corner at the 45-degree boundary.
#[derive(Clone, Copy)]
pub(super) struct Faces {
    lateral: Vec3,
    forward: Vec3,
    half: Vec3,
}

impl Faces {
    pub(super) fn at_pickup(item: GripVolume, placement: Mat4) -> Option<Self> {
        let relative = placement
            .to_scale_rotation_translation()
            .1
            .inverse()
            .mul_quat(item.rotation);
        Self::select(item, relative)
    }

    /// In both R2 carry loops, wrist +Y points forward and +Z down.
    /// Use the seated socket orientation even during the lift. A guest
    /// joining halfway through a turn must choose the same pair of faces.
    pub(super) fn at_socket(item: GripVolume, degrees: [f32; 3]) -> Option<Self> {
        let [x, y, z] = degrees.map(f32::to_radians);
        let local = Quat::from_euler(glam::EulerRot::XYZ, x, y, z);
        Self::select(
            item,
            Quat::from_rotation_x(std::f32::consts::FRAC_PI_2).mul_quat(local),
        )
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "orthogonal unit axes and positive prop dimensions in metres"
    )]
    pub(super) fn select(item: GripVolume, relative: Quat) -> Option<Self> {
        // Spheres can roll under fixed palms. A cylindrical cross-section
        // alone does not imply a sphere: follow tilted handles and bottles.
        if item.round && item.half.min_element() > item.half.max_element() * 0.94 {
            return None;
        }
        let (lateral, forward) = if item.round {
            let axis = relative * Vec3::Y;
            let sign = if axis.x.abs() > axis.y.abs() {
                -axis.x.signum()
            } else {
                axis.y.signum()
            };
            let forward = (relative.inverse() * Vec3::Z)
                .with_y(0.0)
                .normalize_or(Vec3::Z);
            ((Vec3::Y * sign).cross(forward), forward)
        } else {
            let mut axes = [Vec3::Y, Vec3::X, Vec3::Z].map(|axis| (axis, relative * axis));
            if item.half.y >= 0.3 * item.half.x.min(item.half.z) {
                axes.sort_unstable_by(|a, b| b.1.y.abs().total_cmp(&a.1.y.abs()));
            }
            let [_, a, b] = axes;
            let (x, z) = if a.1.x.abs() >= b.1.x.abs() {
                (a, b)
            } else {
                (b, a)
            };
            (x.0 * x.1.x.signum(), z.0 * z.1.z.signum())
        };
        Some(Self {
            lateral,
            forward,
            half: Self::extents(item, lateral, forward),
        })
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "project a bounded mesh section along orthogonal unit axes"
    )]
    fn extents(item: GripVolume, lateral: Vec3, forward: Vec3) -> Vec3 {
        let extent = |axis: Vec3| {
            if item.round {
                (axis * item.half).length()
            } else {
                axis.abs().dot(item.half)
            }
        };
        Vec3::new(
            extent(lateral),
            extent(forward.cross(lateral)),
            extent(forward),
        )
    }

    /// While a turned load is sweeping back to its hold, approach from
    /// the final sides. Keep the palms outside the moving corners until
    /// they can follow the chosen faces without crossing the arms.
    fn approach(self, item: GripVolume, live: Quat, aligned: Quat) -> Self {
        let agreement = live.dot(aligned).abs();
        if agreement >= 0.996 {
            return self;
        }
        let correction = Quat::IDENTITY.slerp(
            live.inverse().mul_quat(aligned),
            ease((0.996 - agreement) / 0.18),
        );
        let lateral = correction.mul_vec3(self.lateral);
        let forward = correction.mul_vec3(self.forward);
        Self {
            lateral,
            forward,
            half: Self::extents(item, lateral, forward),
        }
    }
}

#[derive(Clone, Copy)]
struct Grip {
    center: Vec3,
    half: Vec3,
    clearance: Vec3,
    lateral: Vec3,
    forward: Vec3,
    both: bool,
    round: bool,
}

impl Grip {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "orthonormal model axes and positive placement scale"
    )]
    fn new(item: GripVolume, placement: Mat4, faces: Option<Faces>, aligned: Option<Quat>) -> Self {
        let (scale, orientation, _) = placement.to_scale_rotation_translation();
        let relative = orientation.inverse() * item.rotation;
        // Classify a grip in the held item's frame. World-axis height
        // would turn a tilted dish into a box halfway through a carry.
        let dimensions = faces.map_or(item.half, |axes| axes.half);
        let (lateral, forward, clearance) = faces.map_or((Vec3::X, Vec3::Z, item.half), |axes| {
            let contact = aligned.map_or(axes, |goal| axes.approach(item, relative, goal));
            (
                relative * contact.lateral,
                relative * contact.forward,
                contact.half,
            )
        });
        let half = dimensions / scale.x;
        Self {
            center: placement.inverse().transform_point3(item.center),
            half,
            clearance: clearance / scale.x,
            lateral,
            forward,
            both: half.x > 0.080
                || half.z > 0.095
                || half.y > 0.18
                || (half.y < 0.025 && half.x.min(half.z) > 0.065),
            round: item.round,
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "positive prop half-extents and fixed palm offsets in metres"
    )]
    fn request(self, side: f32, rig: &HandRig, key: u64, working: bool) -> Option<Request> {
        if !working && !self.both {
            return None;
        }
        let narrow = self.half.x.min(self.half.z);
        if self.both && self.half.y < 0.025 && narrow > 0.065 {
            let up = self.forward.cross(self.lateral);
            let mut pose = Request::fingers(rig.lift, 1.0).reach(Wrist {
                point: self.center + self.lateral * (side * (self.clearance.x + 0.025))
                    - up * (self.clearance.y + 0.019),
                rotation: basis(up * -side, self.lateral * -side),
                influence: 1.0,
            });
            pose.source = Source::Load(key);
            pose.transition = 0.20;
            return Some(pose);
        }
        let upright = self.both && self.half.x.max(self.half.z) < 0.063;
        let (clip, gap, inset) = if upright && self.half.x < 0.027 {
            (rig.handle, 0.013, 0.068)
        } else if upright {
            (rig.cup, 0.015, 0.054)
        } else if self.round && self.both {
            (rig.round, 0.0125, 0.063)
        } else if self.both || !self.round && narrow > 0.045 {
            (rig.lift, 0.017, self.clearance.z + 0.047)
        } else if narrow < 0.018 {
            (rig.pinch, 0.013, 0.081)
        } else {
            (rig.cup, 0.015, 0.054)
        };
        // Separate the hands vertically on shafts too thin for opposed grips.
        let stagger = if upright {
            self.forward.cross(self.lateral) * (-side * 0.075)
        } else {
            Vec3::ZERO
        };
        let point = self.center + stagger + self.lateral * (side * (self.clearance.x + gap))
            - self.forward * inset;
        let mut request = Request::fingers(clip, 1.0).reach(Wrist {
            point,
            rotation: basis(self.lateral, self.forward),
            influence: 1.0,
        });
        request.source = Source::Load(key);
        request.transition = 0.20;
        Some(request)
    }
}

fn basis(x: Vec3, y: Vec3) -> Quat {
    Quat::from_mat3(&Mat3::from_cols(x, y, x.cross(y))).normalize()
}

// Camera/tool coordinates are +X right, +Y up, -Z forward. The offset
// is measured from the model origin to the R2 wrist, not to the palm centre.
const fn tool_offset(kind: ToolViewKind) -> Vec3 {
    match kind {
        ToolViewKind::Crowbar => Vec3::new(0.024, -0.002, 0.068),
        ToolViewKind::Pistol {
            slide_back: _,
            magazine_down: _,
        } => Vec3::new(0.032, -0.021, 0.067),
    }
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "invert the fitted rigid wrist offset and positive R2 scale"
)]
pub(super) fn attach_tool(
    mut tool: ToolViewPose,
    placement: Mat4,
    hand: Mat4,
) -> Option<ToolViewPose> {
    let (scale, rotation, point) = placement.mul_mat4(&hand).to_scale_rotation_translation();
    tool.rotation = (rotation * basis(Vec3::NEG_X, Vec3::NEG_Z).inverse()).normalize();
    tool.grip = point - tool.rotation * (tool_offset(tool.kind) * scale.x);
    (tool.grip.is_finite() && tool.rotation.is_finite()).then_some(tool)
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "rigid tool transforms, positive R2 scale and unit action progress"
)]
fn tool_request(
    rig: &HandRig,
    tool: ToolViewPose,
    input: &PlayerHands,
    side: f32,
    placement: Mat4,
) -> Option<Request> {
    let (scale, rotation, _) = placement.to_scale_rotation_translation();
    let tool_local = rotation.inverse() * tool.rotation;
    let grip = placement.inverse().transform_point3(tool.grip);
    let (clip, phase, offset, influence) = if side < 0.0 {
        match tool.kind {
            ToolViewKind::Crowbar => (rig.handle, 1.0, tool_offset(tool.kind), 1.0),
            ToolViewKind::Pistol {
                slide_back: _,
                magazine_down: _,
            } => (rig.trigger, input.trigger, tool_offset(tool.kind), 1.0),
        }
    } else {
        let ToolViewKind::Pistol {
            magazine_down,
            slide_back: _,
        } = tool.kind
        else {
            return None;
        };
        let t = input.reload?;
        let grasp = ease(t / 0.19) * ease((1.0 - t) / 0.20);
        // Slide up the magazine only once it has cleared the firing hand.
        let extracted = magazine_down / scale.x;
        let height = 0.045_f32.mul_add(ease(extracted / 0.082), -0.097);
        (
            rig.handle,
            grasp,
            Vec3::new(-0.032, height - extracted, 0.085),
            grasp,
        )
    };
    let mut request = Request::fingers(clip, phase).reach(Wrist {
        point: grip + tool_local * offset,
        rotation: tool_local * basis(Vec3::NEG_X, Vec3::NEG_Z),
        influence,
    });
    request.source = Source::Tool;
    request.transition = if side > 0.0 { 0.08 } else { 0.155 };
    Some(request)
}

impl HandLayer {
    pub(super) fn authored_requests(
        &self,
        rig: &HandRig,
        animator: &CharacterAnimator,
        placement: Mat4,
    ) -> Option<[Request; 2]> {
        let keyed = rig.authored(animator);
        let Some(contact) = self.contact else {
            return keyed;
        };
        let [left, right] = keyed.unwrap_or_else(|| {
            [
                rig.rest(animator.clock, -1.0),
                rig.rest(animator.clock, 1.0),
            ]
        });
        let (socket, kind, clip, phase) = match contact {
            AuthoredGrip::Load(load) => {
                let Some(volume) = self.grip else {
                    return keyed;
                };
                let grip = Grip::new(volume, placement, self.faces, None);
                let hand = |side, fallback, working| {
                    let Some(mut pose) = grip.request(side, rig, load.key, working) else {
                        return fallback;
                    };
                    pose.source = Source::Socket(load.key);
                    pose.transition = 0.095;
                    pose
                };
                return Some([
                    hand(-1.0, left, load.primary),
                    hand(1.0, right, !load.primary),
                ]);
            }
            AuthoredGrip::Crowbar(socket) => (socket, ToolViewKind::Crowbar, rig.handle, 1.0),
            AuthoredGrip::Pistol { socket, trigger } => (
                socket,
                ToolViewKind::Pistol {
                    slide_back: 0.0,
                    magazine_down: 0.0,
                },
                rig.trigger,
                trigger,
            ),
        };
        // These models are already fixed to hand.R. Invert the fit on
        // that side without changing the actual world attachment.
        let local = placement.inverse().mul_mat4(&socket);
        let offset = tool_offset(kind);
        let mut pose = Request::fingers(clip, phase).reach(Wrist {
            point: local.transform_point3(offset.with_x(-offset.x)),
            rotation: local
                .to_scale_rotation_translation()
                .1
                .mul_quat(basis(Vec3::NEG_X, Vec3::NEG_Z)),
            influence: 1.0,
        });
        pose.transition = 0.095;
        Some([left, pose])
    }

    pub(super) fn player_requests(
        &self,
        rig: &HandRig,
        animator: &CharacterAnimator,
        placement: Mat4,
        input: &PlayerHands,
    ) -> [Request; 2] {
        let grip = self.grip.zip(input.held).map(|(volume, load)| {
            let goal = input.animated_bounds.is_none().then_some(load.aligned);
            (Grip::new(volume, placement, self.faces, goal), load.key)
        });
        let inverse = placement.inverse();
        let eye = inverse.transform_point3(input.eye);
        let aim = inverse
            .transform_vector3(input.direction)
            .normalize_or(Vec3::Z);
        let wave = animator.player_wave.as_deref().and_then(|playing| {
            let source = animator.clips.as_ref()?.clips.get(playing.clip)?;
            Some(playing.time? / source.duration)
        });
        let hand = |side: f32, last: Option<Wrist>| {
            let load = grip.and_then(|(g, key)| g.request(side, rig, key, side < 0.0));
            let tool = input
                .tool
                .and_then(|tool| tool_request(rig, tool, input, side, placement));
            if let Some(gesture) = input.gesture {
                let free = if grip.is_some() || input.tool.is_some() {
                    side > 0.0
                } else {
                    side < 0.0
                };
                if gesture.kind.releases() {
                    if load.is_none()
                        && tool.is_none()
                        && let Some(contact) = last
                    {
                        return release(rig, gesture, contact, aim);
                    }
                } else if free
                    && load.is_none()
                    && tool.is_none()
                    && let Some(contact) = gesture.contact
                {
                    // Neither an extracted magazine nor an opposed load
                    // can lend its support hand to a simultaneous press.
                    let point = inverse.transform_point3(Vec3::from_array(contact));
                    return use_control(rig, gesture, eye, aim, side, point);
                }
            }
            if let Some(request) = load.or(tool) {
                return request;
            }
            if let Some(t) = wave.filter(|_| side > 0.0) {
                let mut request = Request::fingers(rig.wave, t);
                request.visible = true;
                return request;
            }
            travel(rig, input, animator.clock, inverse, eye, aim, side)
        };
        [
            hand(-1.0, self.primary.last_grip()),
            hand(1.0, self.support.last_grip()),
        ]
    }
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "finite contact offset scales and normalized gesture time"
)]
fn release(rig: &HandRig, gesture: HandGesture, mut contact: Wrist, aim: Vec3) -> Request {
    let t = f32::from(gesture.progress) / 255.0;
    let (clip, phase, offset) = match gesture.kind {
        GestureKind::Throw => (
            rig.toss,
            t.mul_add(0.61, 0.39),
            aim * (0.075 * ease(t / 0.28)) + Vec3::Y * (0.035 * t),
        ),
        GestureKind::Pass => (
            rig.offer,
            t.mul_add(0.52, 0.48),
            aim * (0.045 * ease(t / 0.3)),
        ),
        GestureKind::Trigger
        | GestureKind::Reach
        | GestureKind::Press
        | GestureKind::Push
        | GestureKind::Pull
        | GestureKind::Work
        | GestureKind::Drop => (
            rig.offer,
            t.mul_add(0.48, 0.52),
            Vec3::NEG_Y * (0.075 * ease(t / 0.48)),
        ),
    };
    contact.point += offset;
    contact.influence *= ease((1.0 - t) / 0.74);
    let mut request = Request::fingers(clip, phase).reach(contact);
    request.source = Source::Gesture(gesture.kind);
    request.progress = gesture.progress;
    request.transition = 0.055;
    request
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "finite reach fractions, bounded view offsets and contact travel"
)]
fn use_control(
    rig: &HandRig,
    gesture: HandGesture,
    eye: Vec3,
    aim: Vec3,
    side: f32,
    point: Vec3,
) -> Request {
    let t = f32::from(gesture.progress) / 255.0;
    let close = ease(t / 0.39) * ease((1.0 - t) / 0.38);
    // A glance during the press must not drag the fingertip across the
    // panel. Ease out when the original hit moves behind the player.
    let delta = point - eye;
    let toward = delta.normalize_or(aim);
    let across = Vec3::Y.cross(toward).normalize_or(Vec3::X);
    let rotation = basis(across, toward);
    // An authored interaction can reach four metres away. Indicate a distant
    // target instead of miming a grasp in mid-air or stretching to its surface.
    let distance = delta.length();
    let (clip, phase, offset, reach) = if distance > 1.03 {
        let extension = (-0.36_f32).mul_add(ease((distance - 1.03) / 0.42), 1.03);
        (
            rig.point,
            close * 0.38,
            Vec3::new(0.005, 0.027, 0.115),
            extension,
        )
    } else {
        let (contact, offset, advance) = match gesture.kind {
            GestureKind::Press => (rig.press, Vec3::new(0.013, 0.027, 0.115), 0.006 * close),
            GestureKind::Pull => (rig.handle, Vec3::new(0.025, 0.0, 0.068), 0.0),
            GestureKind::Work => (
                rig.handle,
                Vec3::new(0.032, 0.0, 0.081),
                -0.05 * (t * std::f32::consts::TAU).sin(),
            ),
            GestureKind::Push => (rig.brace, Vec3::new(0.025, 0.0, 0.115), 0.0),
            GestureKind::Trigger
            | GestureKind::Reach
            | GestureKind::Pass
            | GestureKind::Throw
            | GestureKind::Drop => (rig.cup, Vec3::new(0.031, 0.0, 0.09), 0.0),
        };
        (contact, close, offset, distance.max(0.15) + advance)
    };
    let facing = ease((toward.dot(aim) + 0.05) / 0.55);
    let mut request = Request::fingers(clip, phase).reach(Wrist {
        point: eye + toward * reach + rotation * Vec3::new(side * offset.x, -offset.z, offset.y),
        rotation,
        influence: facing * ease(t / 0.35) * ease((1.0 - t) / 0.39),
    });
    request.source = Source::Gesture(gesture.kind);
    request.progress = gesture.progress;
    request.transition = 0.075;
    request
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "bounded cyclic motion about the eye, independent of controller movement"
)]
fn travel(
    rig: &HandRig,
    input: &PlayerHands,
    clock: f32,
    inverse: Mat4,
    eye: Vec3,
    aim: Vec3,
    side: f32,
) -> Request {
    let axis = Vec3::X * side;
    let request = |clip, phase, point, rotation| {
        Request::fingers(clip, phase).reach(Wrist {
            point,
            rotation,
            influence: 1.0,
        })
    };
    let mut pose = match input.travel {
        HandTravel::Ladder(_) => {
            let Some(ladder) = input.ladder else {
                return rig.rest(clock, side);
            };
            // Anchor each plant to a real step, including when looking aside.
            // Above the last rung the palms rotate onto the upright rails.
            let cycle = 2.0 * ladder.pitch;
            let phase = (input.eye.y - ladder.step.y) / cycle;
            let step = (phase + if side > 0.0 { 0.5 } else { 0.0 }).rem_euclid(1.0);
            let y = cycle.mul_add(ease((step - 0.46) / 0.54) - step, input.eye.y);
            let rail = ease((y - ladder.last) / ladder.pitch);
            let cap = ladder.rails.y - 0.09;
            let release = ease((step - 0.45) / 0.15)
                * ease((1.0 - step) / 0.17)
                * ease((cap + 0.13 - y) / 0.15);
            let lateral = Vec3::Y.cross(ladder.forward) * side;
            let rung = ladder.step + lateral * (ladder.half_width * 0.7).min(0.19);
            let upright = ladder.rails + lateral * ladder.half_width;
            let goal = inverse.transform_point3(rung.lerp(upright, rail).with_y(y.min(cap)));
            let local = inverse
                .transform_vector3(ladder.forward)
                .normalize_or(Vec3::Z);
            let across = Vec3::Y.cross(local);
            let reach = ease((0.95 - goal.distance(eye)) / 0.26) * ease((local.z + 0.35) / 0.50);
            let offset = (Vec3::Y * 0.042 - local * 0.067)
                .lerp(across * (side * 0.034) - local * 0.049, rail);
            Request::fingers(rig.rail, 1.0 - release).reach(Wrist {
                point: goal + offset - local * (0.09 * release),
                rotation: basis(Vec3::Y * side, local).slerp(basis(across, local), rail),
                influence: reach,
            })
        }
        HandTravel::Swim => {
            let phase = side.mul_add(0.25, clock * 0.73) * std::f32::consts::TAU;
            let (s, c) = phase.sin_cos();
            request(
                rig.brace,
                c.mul_add(-0.19, 0.77),
                eye + axis * s.mul_add(0.15, 0.29)
                    + Vec3::new(0.0, c.mul_add(0.105, -0.27), c.mul_add(0.19, 0.31)),
                basis(Vec3::Y * side, Vec3::Z),
            )
        }
        HandTravel::Mantle => request(
            rig.brace,
            0.93,
            eye + axis * 0.23 + Vec3::new(0.0, -0.36, 0.43),
            basis(Vec3::Y * side, Vec3::Z),
        ),
        HandTravel::Airborne => request(
            rig.brace,
            0.65,
            eye + axis * 0.36 + Vec3::new(0.0, -0.58, 0.24),
            basis(Vec3::X, Vec3::new(0.0, -0.6, 0.8)),
        ),
        HandTravel::Free => {
            let mut rest = rig.rest(clock, side);
            rest.visible = aim.y < -0.52;
            rest
        }
    };
    pose.source = Source::Travel(input.travel);
    pose
}
