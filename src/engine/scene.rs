//! Renderer-independent inputs shared by scene simulation and presentation.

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

/// Bone suffixes to draw when the ordinary local body is hidden.
#[derive(Clone, Copy)]
pub(crate) struct ArmView {
    pub left: bool,
    pub right: bool,
    pub tool: bool,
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
