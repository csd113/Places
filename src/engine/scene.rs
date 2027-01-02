//! Renderer-independent inputs shared by scene simulation and presentation.

use glam::Vec3;

/// Stable handle to one object inside a [`DynamicScene`](crate::engine::render::DynamicScene).
///
/// Handles are never reused: despawning increments the scene's id counter, so a
/// stale handle resolves to `None` instead of silently addressing a new object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DynamicId(pub(in crate::engine) u32);

/// A finite local joint pose owned by authoritative gameplay.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JointPose {
    pub translation: Vec3,
    pub rotation: glam::Quat,
    pub scale: Vec3,
}
impl JointPose {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.translation.is_finite()
            && self.translation.abs().max_element() <= 100.0
            && self.rotation.is_finite()
            && (self.rotation.length_squared() - 1.0).abs() < 0.001
            && self.scale.is_finite()
            && self.scale.min_element() > 0.001
            && self.scale.max_element() <= 10.0
    }
}

/// One explicit pose request for an entity-driven character.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PoseCue {
    /// Loop the rig's idle clip (or the first clip / procedural idle).
    Idle,
    /// Loop the walk or run clip, time-scaled so one gait cycle matches the
    /// route speed and the authored stride.
    Walk { speed_mps: f32 },
    /// Named locomotion with phase driven by measured travel / authored stride.
    Gait { name: String, speed_mps: f32 },
    /// Encounter mannequin gait with independent render-only upper-body motion.
    #[serde(skip)]
    ZombieGait {
        speed_mps: f32,
        swing_progress: Option<f32>,
        flinch_progress: Option<f32>,
    },
    /// Gameplay-timed character action with a brief visual entry blend. Unlike
    /// Sample, this must never own a moving solid's collision transform.
    Action { name: String, progress: f32 },
    /// Play a named clip; `once` holds the last pose and reports completion,
    /// `paused` freezes the current time.
    Clip {
        name: String,
        once: bool,
        paused: bool,
    },
    /// Ease a named clip's time toward a normalized position in `0..=1`
    /// instead of playing it. A lever, switch or drawer is authored as a clip
    /// whose first key is one rest position and whose last key is the other:
    /// re-targeting mid-travel reverses from the current pose with no snap and
    /// no restart at an endpoint.
    Scrub { name: String, target: f32 },
    /// Exact gameplay-owned clip fraction. No renderer clock or crossfade is
    /// permitted: moving solid nodes and their picture share this sample.
    Sample { name: String, progress: f32 },
    /// Final gameplay-owned local pose. The renderer applies no second clock,
    /// IK solver or aim calculation to these exact samples.
    Articulated {
        name: String,
        progress: f32,
        joints: Vec<JointPose>,
    },
    /// Gameplay-owned blended sample shared by collision and rendering.
    SampleBlend {
        name: String,
        progress: f32,
        from: String,
        from_progress: f32,
        weight: f32,
    },
}

impl PoseCue {
    /// The clip name this cue plays or scrubs, when it names one.
    #[must_use]
    pub fn clip_name(&self) -> Option<&str> {
        match self {
            Self::Clip {
                name,
                once: _,
                paused: _,
            }
            | Self::Scrub { name, target: _ }
            | Self::Gait { name, speed_mps: _ }
            | Self::Action { name, progress: _ }
            | Self::Sample { name, progress: _ }
            | Self::Articulated {
                name,
                progress: _,
                joints: _,
            }
            | Self::SampleBlend {
                name,
                progress: _,
                from: _,
                from_progress: _,
                weight: _,
            } => Some(name),
            Self::ZombieGait {
                speed_mps,
                swing_progress: _,
                flinch_progress: _,
            } => Some(if *speed_mps > 0.01 {
                "run_arms_forward"
            } else {
                "pose_arms_forward"
            }),
            Self::Idle | Self::Walk { speed_mps: _ } => None,
        }
    }
}

/// One attached light the renderer places at an animated socket or offset.
#[derive(Clone, Debug, PartialEq)]
pub struct GlowCue {
    /// Animated joint/node name the light attaches to; `None` uses `offset`.
    pub socket: Option<String>,
    /// Entity-local offset in metres.
    pub offset: [f32; 3],
    /// Linear colour, each channel in `0..=1`.
    pub color: [f32; 3],
    /// Intensity before any fade scaling.
    pub intensity: f32,
    /// Reach in metres.
    pub range: f32,
    /// True multiplies the intensity by [`EntityFrame::opacity`].
    pub fade_with_opacity: bool,
}

/// One entity's per-frame handoff to the renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityFrame {
    /// Placed-instance id the renderer's character is keyed by.
    pub instance_id: String,
    /// Live base position and yaw in radians, when the runtime moved the
    /// entity (a route step or an AI agent).
    ///
    /// The yaw is radians with `0` facing world `+Z`, exactly like
    /// [`RouteState::yaw`](crate::engine::entity::RouteState::yaw) and the renderer's `Character::set_pose`. The AI
    /// layer stores degrees and converts once at its frame handoff.
    pub transform: Option<(Vec3, f32)>,
    /// Authoritative rigid root pose, overriding yaw without changing scale.
    pub rigid_transform: Option<(Vec3, glam::Quat)>,
    /// An explicit pose override (interaction wins over the route). Absent
    /// follows the actor's own supplied locomotion or frame displacement.
    pub cue: Option<PoseCue>,
    /// An opt-in gaze overlay. Never moves the character root or seat socket.
    pub head_target: Option<Vec3>,
    /// Opacity of the entity this frame, `1.0` when it has no `fade`
    /// component.
    pub opacity: f32,
    /// Suppress colour geometry while keeping flashlight shadow coverage.
    pub shadow_only: bool,
    /// The attached light this frame, `None` when the entity has no `glow`
    /// component.
    pub glow: Option<GlowCue>,
    /// Analytic fixed-anchor balloon pose; absent for other entity types.
    pub balloon: Option<crate::engine::entities::balloon::BalloonPose>,
}

/// A character's locomotion pose, supplied by the simulation each frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LocomotionState {
    /// Grounded and standing still.
    #[default]
    Idle,
    /// Grounded and moving horizontally.
    Walking,
    /// Grounded with the crouched collision stance.
    Crouching,
    /// Moving in the crouched stance.
    CrouchWalking,
    /// Off the floor: rising in a jump, falling, or leaving the water.
    Airborne,
    /// In deep water with the eye below the surface line.
    Swimming,
    /// In deep water with the eye at or above the surface line.
    SurfaceSwimming,
}

/// The locomotion inputs shared by simulation and character animation.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LocomotionSnapshot {
    pub state: LocomotionState,
    /// Actual horizontal speed for the frame, in m/s.
    pub speed: f32,
}

/// The peer's wave can keep playing when the local game clock stops.
#[derive(Clone, Copy)]
pub(crate) enum PlayerWave {
    Start,
    Cancel,
    Background(std::time::Duration),
}

/// Arm ranges used only by the first-person weapon pass.
#[derive(Clone, Copy)]
pub(crate) struct ArmView {
    pub left: bool,
    pub right: bool,
}

/// Oriented bounds of a solved prop, sampled at its displayed position.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct GripVolume {
    pub center: glam::Vec3,
    pub rotation: glam::Quat,
    pub half: glam::Vec3,
    pub round: bool,
}

/// A host mannequin's projection on a guest. A replicated tool has no local
/// shot receiver. A carried prop retains its own separate physical placement.
#[derive(Clone, Copy)]
pub(crate) enum ReplicaPose {
    Physical,
    Retired,
    Carried(glam::Mat4),
    Tool(glam::Mat4),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct AuthoredLoad {
    pub key: u64,
    pub primary: bool,
    pub hand_rotation_degrees: Option<[f32; 3]>,
}

/// Final world-space attachments published after sampling the body cue.
/// Only the draw pose is fitted to these contacts.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum AuthoredGrip {
    Load(AuthoredLoad),
    Crowbar(glam::Mat4),
    Pistol { socket: glam::Mat4, trigger: f32 },
}

impl AuthoredGrip {
    pub(crate) fn load(key: u64, socket: &str, rotation_degrees: [f32; 3]) -> Self {
        Self::Load(AuthoredLoad {
            key,
            primary: matches!(socket.rsplit_once('.'), Some((_, "L"))),
            hand_rotation_degrees: matches!(socket, "hand.L" | "hand.R")
                .then_some(rotation_degrees),
        })
    }
}

/// Short, interruptible gestures. A replica cannot request gameplay by
/// publishing one of these values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GestureKind {
    Trigger,
    Reach,
    Press,
    Push,
    Pull,
    Work,
    Pass,
    Throw,
    Drop,
}

impl GestureKind {
    pub(crate) const fn releases(self) -> bool {
        matches!(self, Self::Drop | Self::Pass | Self::Throw)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HandGesture {
    pub kind: GestureKind,
    pub progress: u8,
    /// Original ray contact, following the moving leaf where applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact: Option<[f32; 3]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandTravel {
    #[default]
    Free,
    Ladder(u16),
    Swim,
    Mantle,
    Airborne,
}

/// World-space grab surfaces, resolved once from the level. A step starts
/// at its front edge and the rail origin sits midway between the uprights.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LadderGrip {
    pub forward: glam::Vec3,
    pub step: glam::Vec3,
    pub pitch: f32,
    pub last: f32,
    pub rails: glam::Vec3,
    pub half_width: f32,
}

/// Stable player contact frame for the duration of one hold. The visible
/// object supplies the current pose independently on every client.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlayerGrip {
    pub key: u64,
    pub aligned: glam::Quat,
}

/// Visual targets never feed movement, interaction rays or gameplay sockets.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct PlayerHands {
    pub held: Option<PlayerGrip>,
    /// Only session-created animated items lack a dynamic mesh section.
    pub animated_bounds: Option<(glam::Vec3, glam::Vec3)>,
    pub local: bool,
    pub eye: glam::Vec3,
    pub direction: glam::Vec3,
    pub gesture: Option<HandGesture>,
    pub travel: HandTravel,
    pub ladder: Option<LadderGrip>,
    pub tool: Option<crate::engine::tools::ToolViewPose>,
    pub trigger: f32,
    pub reload: Option<f32>,
    pub background_step: f32,
}
