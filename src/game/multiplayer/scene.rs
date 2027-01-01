//! Host-owned mechanism and animated-entity projection for a joined level.

use crate::engine::door::Checkpoint as DoorCheckpoint;
use crate::engine::elevator::MotionSnapshot;
use crate::engine::entities::balloon::BalloonPose;
use crate::engine::entities::{EntityWorld, encounter::MAX_COMPANIONS, npc_pistol::MAX_HOLDERS};
use crate::engine::entity::{EntityFrame, GlowCue, JointPose, PoseCue};
use crate::engine::render::{PhysicalCharacterPose, Renderer};
use crate::game::Game;
use glam::{Mat4, Quat, Vec3};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Mutex;

pub(super) struct SceneUpdate<T> {
    pub(super) member: String,
    pub(super) epoch: u32,
    pub(super) host_epoch: u32,
    pub(super) scene: Box<T>,
}

pub(super) struct Scenes<T> {
    pub(super) outgoing: Mutex<Option<SceneUpdate<T>>>,
    pub(super) incoming: Mutex<Option<SceneUpdate<T>>>,
}

impl<T> Default for Scenes<T> {
    fn default() -> Self {
        Self {
            outgoing: Mutex::default(),
            incoming: Mutex::default(),
        }
    }
}

impl<T> Scenes<T> {
    pub(super) fn clear(&self) {
        if let Ok(mut slot) = self.outgoing.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.incoming.lock() {
            *slot = None;
        }
    }
}

pub(in crate::game) const MAX_SCENE_DOORS: usize = 128;
pub(in crate::game) const MAX_SCENE_ELEVATORS: usize = 16;
// Authored doors, escalators and scripted actors can exceed the renderer's
// simultaneous spawned-character budget; only newly spawned replicas consume
// that budget, so the wire projection itself keeps a larger bound.
const MAX_SCENE_ACTORS: usize = 128;
const MAX_ID_BYTES: usize = 128;
const MAX_MODEL_BYTES: usize = 160;
const MAX_CLIP_BYTES: usize = 64;
/// Joint overrides one actor may send. This matches the engine's local rig
/// ceiling; a larger rig falls back to a simple pose instead of a truncated
/// skeleton. The ordinary 96 KiB scene frame and 256 KiB level-scene cap still
/// decide whether any articulated overrides fit at all.
const MAX_JOINTS: usize = crate::engine::level::MAX_PROP_JOINTS;

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Joint {
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Cue {
    Idle,
    Walk {
        speed_mps: f32,
    },
    Gait {
        name: String,
        speed_mps: f32,
    },
    ZombieGait {
        speed_mps: f32,
        swing: Option<f32>,
        flinch: Option<f32>,
    },
    Action {
        name: String,
        progress: f32,
    },
    Clip {
        name: String,
        once: bool,
        paused: bool,
    },
    Scrub {
        name: String,
        target: f32,
    },
    Sample {
        name: String,
        progress: f32,
    },
    Articulated {
        name: String,
        progress: f32,
        joints: Vec<Joint>,
    },
    SampleBlend {
        name: String,
        progress: f32,
        from: String,
        from_progress: f32,
        weight: f32,
    },
}

impl Cue {
    fn from_pose(cue: &PoseCue) -> Self {
        match cue {
            PoseCue::Idle => Self::Idle,
            PoseCue::Walk { speed_mps } => Self::Walk {
                speed_mps: *speed_mps,
            },
            PoseCue::Gait { name, speed_mps } => Self::Gait {
                name: name.clone(),
                speed_mps: *speed_mps,
            },
            PoseCue::ZombieGait {
                speed_mps,
                swing_progress,
                flinch_progress,
            } => Self::ZombieGait {
                speed_mps: *speed_mps,
                swing: *swing_progress,
                flinch: *flinch_progress,
            },
            PoseCue::Action { name, progress } => Self::Action {
                name: name.clone(),
                progress: *progress,
            },
            PoseCue::Clip { name, once, paused } => Self::Clip {
                name: name.clone(),
                once: *once,
                paused: *paused,
            },
            PoseCue::Scrub { name, target } => Self::Scrub {
                name: name.clone(),
                target: *target,
            },
            PoseCue::Articulated {
                name,
                progress,
                joints,
            } if joints.len() <= MAX_JOINTS => Self::Articulated {
                name: name.clone(),
                progress: *progress,
                joints: joints
                    .iter()
                    .map(|joint| Joint {
                        translation: joint.translation.to_array(),
                        rotation: joint.rotation.to_array(),
                        scale: joint.scale.to_array(),
                    })
                    .collect(),
            },
            // A rig above the wire budget is sent as its clip only. A clipped
            // skeleton looks like a pose the host never authored.
            PoseCue::Sample { name, progress }
            | PoseCue::Articulated {
                name,
                progress,
                joints: _,
            } => Self::Sample {
                name: name.clone(),
                progress: *progress,
            },
            PoseCue::SampleBlend {
                name,
                progress,
                from,
                from_progress,
                weight,
            } => Self::SampleBlend {
                name: name.clone(),
                progress: *progress,
                from: from.clone(),
                from_progress: *from_progress,
                weight: *weight,
            },
        }
    }

    fn to_pose(&self) -> PoseCue {
        match self {
            Self::Idle => PoseCue::Idle,
            Self::Walk { speed_mps } => PoseCue::Walk {
                speed_mps: *speed_mps,
            },
            Self::Gait { name, speed_mps } => PoseCue::Gait {
                name: name.clone(),
                speed_mps: *speed_mps,
            },
            Self::ZombieGait {
                speed_mps,
                swing,
                flinch,
            } => PoseCue::ZombieGait {
                speed_mps: *speed_mps,
                swing_progress: *swing,
                flinch_progress: *flinch,
            },
            Self::Action { name, progress } => PoseCue::Action {
                name: name.clone(),
                progress: *progress,
            },
            Self::Clip { name, once, paused } => PoseCue::Clip {
                name: name.clone(),
                once: *once,
                paused: *paused,
            },
            Self::Scrub { name, target } => PoseCue::Scrub {
                name: name.clone(),
                target: *target,
            },
            Self::Sample { name, progress } => PoseCue::Sample {
                name: name.clone(),
                progress: *progress,
            },
            Self::Articulated {
                name,
                progress,
                joints,
            } => PoseCue::Articulated {
                name: name.clone(),
                progress: *progress,
                joints: joints
                    .iter()
                    .map(|joint| JointPose {
                        translation: Vec3::from_array(joint.translation),
                        rotation: Quat::from_array(joint.rotation),
                        scale: Vec3::from_array(joint.scale),
                    })
                    .collect(),
            },
            Self::SampleBlend {
                name,
                progress,
                from,
                from_progress,
                weight,
            } => PoseCue::SampleBlend {
                name: name.clone(),
                progress: *progress,
                from: from.clone(),
                from_progress: *from_progress,
                weight: *weight,
            },
        }
    }

    fn valid(&self) -> bool {
        let speed = |value: f32| value.is_finite() && (0.0..=100.0).contains(&value);
        let fraction = |value: f32| value.is_finite() && (0.0..=1.0).contains(&value);
        let named = |value: &str| text(value, MAX_CLIP_BYTES);
        match self {
            Self::Idle => true,
            Self::Walk { speed_mps } => speed(*speed_mps),
            Self::Gait { name, speed_mps } => named(name) && speed(*speed_mps),
            Self::ZombieGait {
                speed_mps,
                swing,
                flinch,
            } => speed(*speed_mps) && swing.is_none_or(fraction) && flinch.is_none_or(fraction),
            Self::Action { name, progress } | Self::Sample { name, progress } => {
                named(name) && fraction(*progress)
            }
            Self::Clip {
                name,
                once: _,
                paused: _,
            } => named(name),
            Self::Scrub { name, target } => named(name) && fraction(*target),
            Self::Articulated {
                name,
                progress,
                joints,
            } => {
                named(name)
                    && fraction(*progress)
                    && joints.len() <= MAX_JOINTS
                    && joints.iter().all(|joint| {
                        finite3(joint.translation)
                            && Quat::from_array(joint.rotation).is_normalized()
                            && finite3(joint.scale)
                            && joint.scale.iter().all(|axis| (0.001..=10.0).contains(axis))
                    })
            }
            Self::SampleBlend {
                name,
                progress,
                from,
                from_progress,
                weight,
            } => {
                named(name)
                    && named(from)
                    && fraction(*progress)
                    && fraction(*from_progress)
                    && fraction(*weight)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Glow {
    socket: Option<String>,
    offset: [f32; 3],
    color: [f32; 3],
    intensity: f32,
    range: f32,
    fade_with_opacity: bool,
}

impl Glow {
    fn from_cue(cue: &GlowCue) -> Self {
        Self {
            socket: cue.socket.clone(),
            offset: cue.offset,
            color: cue.color,
            intensity: cue.intensity,
            range: cue.range,
            fade_with_opacity: cue.fade_with_opacity,
        }
    }

    fn to_cue(&self) -> GlowCue {
        GlowCue {
            socket: self.socket.clone(),
            offset: self.offset,
            color: self.color,
            intensity: self.intensity,
            range: self.range,
            fade_with_opacity: self.fade_with_opacity,
        }
    }

    fn valid(&self) -> bool {
        self.socket
            .as_deref()
            .is_none_or(|socket| text(socket, MAX_CLIP_BYTES))
            && finite3(self.offset)
            && self
                .color
                .iter()
                .all(|channel| channel.is_finite() && (0.0..=1.0).contains(channel))
            && self.intensity.is_finite()
            && (0.0..=32.0).contains(&self.intensity)
            && self.range.is_finite()
            && (0.1..=256.0).contains(&self.range)
    }
}

/// A character retains custody after a hidden retirement. Only a release
/// removes the entry and returns the model to its normal physics pose.
pub(in crate::game) struct CarryDisplay<'a> {
    pub(in crate::game) actor: &'a str,
    pub(in crate::game) key: u64,
    pub(in crate::game) grip: Option<SocketGrip<'a>>,
}

#[derive(Clone, Copy)]
pub(in crate::game) struct SocketGrip<'a> {
    pub(in crate::game) socket: &'a str,
    pub(in crate::game) local: Mat4,
    /// Stable face selection while the live transform moves into place.
    pub(in crate::game) seated_degrees: [f32; 3],
}

/// A visible attachment on a host actor. The guest samples its own model
/// and socket. No inventory or fire command crosses here.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::game) enum ActorTool {
    Crowbar(u8),
    Retired(u64),
    Pistol {
        slot: u32,
        elapsed_ms: u8,
    },
    Load {
        key: u64,
        socket: String,
        offset: [f32; 3],
        rotation: [f32; 4],
        seated_degrees: [f32; 3],
    },
}

fn authored_key(key: u64) -> bool {
    let start = crate::engine::physics::prop_fracture::authored_item_key(0);
    (start..start.saturating_add(crate::engine::level::MAX_LEVEL_PROPS)).contains(&key)
}

// A seated grip is within two metres on each axis. Allow room for the
// loose object's centre to approach it during a pickup.
fn valid_grip(
    key: u64,
    socket: &str,
    offset: [f32; 3],
    rotation: [f32; 4],
    seated_degrees: [f32; 3],
) -> bool {
    authored_key(key)
        && text(socket, 96)
        && Vec3::from_array(offset).length_squared() <= 64.0
        && Quat::from_array(rotation).is_normalized()
        && seated_degrees
            .iter()
            .all(|angle| angle.is_finite() && angle.abs() <= 360.0)
}

fn equip_actors<'a>(
    actors: &mut [SceneActor],
    world: &EntityWorld,
    grips: impl Iterator<Item = CarryDisplay<'a>>,
) {
    let mut equip = |id: &str, tool| {
        if let Ok(slot) = actors.binary_search_by(|actor| actor.id.as_str().cmp(id))
            && let Some(actor) = actors.get_mut(slot)
            && actor.downed_fallback.is_none()
        {
            actor.tool = Some(tool);
        }
    };
    for slot in 0..MAX_COMPANIONS {
        if let Some(id) = world.companion_tool_id(slot) {
            equip(id, ActorTool::Crowbar(slot));
        }
    }
    for (handle, id, age) in world.npc_pistol_poses().take(MAX_HOLDERS) {
        let elapsed_ms = std::time::Duration::try_from_secs_f32(age)
            .ok()
            .and_then(|duration| u8::try_from(duration.as_millis()).ok())
            .unwrap_or(u8::MAX);
        equip(
            id,
            ActorTool::Pistol {
                slot: handle.index(),
                elapsed_ms,
            },
        );
    }
    for CarryDisplay {
        actor: id,
        key,
        grip,
    } in grips
    {
        let Some(SocketGrip {
            socket,
            local,
            seated_degrees,
        }) = grip
        else {
            equip(id, ActorTool::Retired(key));
            continue;
        };
        let (_, orientation, position) = local.to_scale_rotation_translation();
        let offset = position.to_array();
        let rotation = orientation.to_array();
        if valid_grip(key, socket, offset, rotation, seated_degrees) {
            equip(
                id,
                ActorTool::Load {
                    key,
                    socket: socket.to_owned(),
                    offset,
                    rotation,
                    seated_degrees,
                },
            );
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SceneActor {
    id: String,
    dynamic: bool,
    model: String,
    texture: Option<String>,
    scale: f32,
    transform: Option<([f32; 3], f32)>,
    rigid_transform: Option<([f32; 3], [f32; 4])>,
    cue: Option<Cue>,
    head_target: Option<[f32; 3]>,
    opacity: f32,
    shadow_only: bool,
    glow: Option<Glow>,
    balloon: Option<BalloonPose>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool: Option<ActorTool>,
    #[serde(skip)]
    downed_fallback: Option<DownedFallback>,
}

#[derive(Clone, Debug, PartialEq)]
struct DownedFallback {
    position: Vec3,
    rotation: Quat,
    clip: Option<String>,
}

impl SceneActor {
    pub(super) fn body(world: &EntityWorld, id: &str, pose: PhysicalCharacterPose<'_>) -> Self {
        let mut actor = Self::new(world, id);
        actor.set_physical_pose(pose, false);
        actor
    }

    pub(super) fn valid_body(&self, id: &str) -> bool {
        self.id == id
            && self.valid()
            && self.rigid_transform.is_some()
            && self.tool.is_none()
            && self.glow.is_none()
            && self.balloon.is_none()
            && match &self.cue {
                Some(Cue::Idle) => true,
                Some(Cue::Sample { name, progress }) => {
                    matches!(name.as_str(), "pose_stand" | "idle") && *progress == 0.0
                }
                Some(Cue::Articulated {
                    name,
                    progress,
                    joints: _,
                }) => name == "ragdoll" && *progress == 0.0,
                _ => false,
            }
    }
    fn new(world: &EntityWorld, id: &str) -> Self {
        let identity = world.render_identity(id);
        let (model, texture, scale, dynamic) = identity.map_or_else(
            || (String::new(), None, 1.0, false),
            |(model, texture, scale, dynamic)| {
                (
                    model.to_owned(),
                    texture.map(str::to_owned),
                    scale,
                    dynamic && !model.is_empty(),
                )
            },
        );
        Self {
            id: id.to_owned(),
            dynamic,
            model,
            texture,
            scale,
            transform: None,
            rigid_transform: None,
            cue: None,
            head_target: None,
            opacity: 0.0,
            shadow_only: false,
            glow: None,
            balloon: None,
            tool: None,
            downed_fallback: None,
        }
    }

    fn from_frame(world: &EntityWorld, renderer: &Renderer, frame: &EntityFrame) -> Self {
        Self {
            transform: frame
                .transform
                .map(|(position, yaw)| (position.to_array(), yaw)),
            rigid_transform: frame
                .rigid_transform
                .map(|(position, rotation)| (position.to_array(), rotation.to_array())),
            cue: frame.cue.as_ref().map(|cue| {
                if let PoseCue::Clip {
                    name,
                    once: _,
                    paused: _,
                } = cue
                {
                    Cue::Sample {
                        name: name.clone(),
                        progress: renderer
                            .character_clip_progress(&frame.instance_id, name)
                            .unwrap_or_default(),
                    }
                } else {
                    Cue::from_pose(cue)
                }
            }),
            head_target: frame.head_target.map(|point| point.to_array()),
            opacity: frame.opacity,
            shadow_only: frame.shadow_only,
            glow: frame.glow.as_ref().map(Glow::from_cue),
            balloon: frame.balloon,
            ..Self::new(world, &frame.instance_id)
        }
    }

    fn set_physical_pose(&mut self, physical: PhysicalCharacterPose<'_>, has_frame: bool) {
        if !has_frame {
            self.opacity = physical.opacity;
            self.shadow_only = physical.shadow_only;
        }
        if !physical.visible {
            self.opacity = 0.0;
            self.glow = None;
        }
        self.head_target = None;
        self.balloon = None;
        self.downed_fallback = Some(DownedFallback {
            position: physical.downed.0,
            rotation: physical.downed.1,
            clip: physical.downed_clip.map(str::to_owned),
        });
        if let Some(joints) = physical.joints.filter(|joints| joints.len() <= MAX_JOINTS) {
            let (_, rotation, position) = physical.placement.to_scale_rotation_translation();
            self.set_rigid_pose(position, rotation.normalize());
            self.cue = Some(Cue::from_pose(&PoseCue::Articulated {
                name: "ragdoll".to_owned(),
                progress: 0.0,
                joints,
            }));
        } else {
            let _replaced = self.use_downed_fallback();
        }
    }

    fn set_rigid_pose(&mut self, position: Vec3, rotation: Quat) {
        self.transform = Some((
            position.to_array(),
            rotation.to_euler(glam::EulerRot::YXZ).0,
        ));
        self.rigid_transform = Some((position.to_array(), rotation.to_array()));
    }

    pub(super) fn use_downed_fallback(&mut self) -> bool {
        let Some(fallback) = self.downed_fallback.take() else {
            return false;
        };
        self.set_rigid_pose(fallback.position, fallback.rotation);
        self.cue = Some(fallback.clip.map_or(Cue::Idle, |name| Cue::Sample {
            name,
            progress: 0.0,
        }));
        true
    }

    fn valid(&self) -> bool {
        text(&self.id, MAX_ID_BYTES)
            && (self.model.is_empty() || resource(&self.model, MAX_MODEL_BYTES))
            && self
                .texture
                .as_deref()
                .is_none_or(|texture| resource(texture, MAX_MODEL_BYTES))
            && self.scale.is_finite()
            && (0.01..=100.0).contains(&self.scale)
            && self.transform.is_none_or(|(position, yaw)| {
                finite3(position) && yaw.is_finite() && yaw.abs() <= 10_000.0
            })
            && self.rigid_transform.is_none_or(|(position, rotation)| {
                finite3(position) && Quat::from_array(rotation).is_normalized()
            })
            && self.cue.as_ref().is_none_or(Cue::valid)
            && self.head_target.is_none_or(finite3)
            && self.opacity.is_finite()
            && (0.0..=1.0).contains(&self.opacity)
            && self.glow.as_ref().is_none_or(Glow::valid)
            && self.balloon.is_none_or(|pose| {
                [
                    pose.anchor,
                    pose.knot,
                    pose.control,
                    pose.rest_knot,
                    pose.motion_extent,
                ]
                .iter()
                .all(|point| finite3(point.to_array()))
                    && pose.motion_extent.min_element() >= 0.0
                    && pose.rotation.is_normalized()
                    && (0.001..=100.0).contains(&pose.scale)
                    && pose.color.iter().all(|value| (0.0..=1.0).contains(value))
            })
            && (!self.dynamic || !self.model.is_empty())
    }

    pub(super) fn to_frame(&self) -> EntityFrame {
        EntityFrame {
            instance_id: self.id.clone(),
            transform: self
                .transform
                .map(|(position, yaw)| (Vec3::from_array(position), yaw)),
            rigid_transform: self.rigid_transform.map(|(position, rotation)| {
                (Vec3::from_array(position), Quat::from_array(rotation))
            }),
            cue: self.cue.as_ref().map(Cue::to_pose),
            head_target: self.head_target.map(Vec3::from_array),
            opacity: if matches!(self.tool, Some(ActorTool::Retired(_))) {
                0.0
            } else {
                self.opacity
            },
            shadow_only: self.shadow_only,
            glow: self.glow.as_ref().map(Glow::to_cue),
            balloon: self.balloon,
        }
    }
}

/// One host's live projection of a level that a guest is currently resident in.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct LevelScene {
    pub(in crate::game) companions: Option<super::presence::Companions>,
    doors: Vec<DoorCheckpoint>,
    animated_doors: Vec<crate::engine::animated_door::MotionSnapshot>,
    elevators: Vec<MotionSnapshot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    latches: Vec<bool>,
    actors: Vec<SceneActor>,
}

impl LevelScene {
    /// Projects every render-relevant character plus shared mechanism state.
    /// # Errors
    /// Refuses a map whose live character set exceeds the renderer's shared
    /// admission budget instead of producing an unusable replica.
    pub(in crate::game) fn sample<'a>(
        game: &Game,
        renderer: &Renderer,
        grips: impl Iterator<Item = CarryDisplay<'a>>,
    ) -> Result<Self, String> {
        let doors = game.doors().checkpoint();
        let animated_doors = game.entities().animated_door_motion();
        if doors.len().saturating_add(animated_doors.len()) > MAX_SCENE_DOORS {
            return Err("This map has too many doors for LAN replication".into());
        }
        let elevators: Vec<_> = game
            .entities()
            .elevators()
            .iter()
            .map(crate::engine::elevator::Elevator::motion_snapshot)
            .collect();
        if elevators.len() > MAX_SCENE_ELEVATORS {
            return Err("This map has too many elevators for LAN replication".into());
        }
        let frames = game.entity_frames();
        let mut actors: Vec<_> = frames
            .iter()
            .map(|frame| SceneActor::from_frame(game.entities(), renderer, frame))
            .collect();
        actors.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        actors.dedup_by(|a, b| a.id == b.id);
        for id in game.entities().ragdoll_ids() {
            let Some(physical) = renderer.character_physical_pose(id) else {
                continue;
            };
            match actors.binary_search_by(|actor| actor.id.as_str().cmp(id)) {
                Ok(index) => {
                    if let Some(actor) = actors.get_mut(index) {
                        actor.set_physical_pose(physical, true);
                    }
                }
                Err(index) => {
                    let mut actor = SceneActor::new(game.entities(), id);
                    actor.set_physical_pose(physical, false);
                    actors.insert(index, actor);
                }
            }
        }
        if actors.len() > MAX_SCENE_ACTORS {
            return Err("This map has too many live characters for LAN replication".into());
        }
        equip_actors(&mut actors, game.entities(), grips);
        let scene = Self {
            companions: None,
            doors,
            animated_doors,
            elevators,
            latches: game.entities().latch_values(),
            actors,
        };
        if !scene.valid() {
            return Err("The local scene produced an invalid LAN projection".into());
        }
        Ok(scene)
    }

    pub(in crate::game) fn valid(&self) -> bool {
        self.companions
            .as_ref()
            .is_none_or(super::presence::Companions::valid)
            && self.doors.len().saturating_add(self.animated_doors.len()) <= MAX_SCENE_DOORS
            && self.elevators.len() <= MAX_SCENE_ELEVATORS
            && self.latches.len() <= crate::engine::entities::logic::MAX_LOGIC_NODES
            && self.actors.len() <= MAX_SCENE_ACTORS
            && self.actors.iter().all(SceneActor::valid)
            && self.valid_tools()
            && self
                .actors
                .iter()
                .zip(self.actors.iter().skip(1))
                .all(|(a, b)| a.id < b.id)
    }

    fn valid_tools(&self) -> bool {
        let mut bars = BTreeSet::new();
        let mut pistols = BTreeSet::new();
        let mut loads = BTreeSet::new();
        self.actors
            .iter()
            .filter_map(|actor| actor.tool.as_ref())
            .all(|tool| match tool {
                ActorTool::Crowbar(slot) => *slot < MAX_COMPANIONS && bars.insert(slot),
                ActorTool::Retired(key) => authored_key(*key) && loads.insert(key),
                ActorTool::Load {
                    key,
                    offset,
                    rotation,
                    socket,
                    seated_degrees,
                } => {
                    valid_grip(*key, socket, *offset, *rotation, *seated_degrees)
                        && loads.insert(key)
                }
                // All u32 pistol slots live in the dedicated held-model key range.
                ActorTool::Pistol {
                    slot,
                    elapsed_ms: _,
                } => pistols.len() < MAX_HOLDERS && pistols.insert(slot),
            })
    }

    // The actor frames retain their order when the guest appends hidden locals.
    pub(in crate::game) fn tools(&self) -> Vec<(usize, ActorTool)> {
        self.actors
            .iter()
            .enumerate()
            .filter_map(|(i, actor)| Some((i, actor.tool.clone()?)))
            .collect()
    }

    pub(in crate::game) fn latches(&self) -> &[bool] {
        &self.latches
    }

    pub(in crate::game) fn doors(&self) -> &[DoorCheckpoint] {
        &self.doors
    }

    pub(in crate::game) fn animated_doors(
        &self,
    ) -> &[crate::engine::animated_door::MotionSnapshot] {
        &self.animated_doors
    }

    pub(in crate::game) fn elevators(&self) -> &[MotionSnapshot] {
        &self.elevators
    }

    pub(in crate::game) fn frames(&self) -> Vec<EntityFrame> {
        self.actors.iter().map(SceneActor::to_frame).collect()
    }

    pub(super) fn omit_joint_overrides(&mut self) {
        for actor in &mut self.actors {
            if actor.use_downed_fallback() {
                continue;
            }
            if let Some(Cue::Articulated {
                name,
                progress,
                joints: _,
            }) = &mut actor.cue
            {
                actor.cue = Some(Cue::Sample {
                    name: std::mem::take(name),
                    progress: *progress,
                });
            }
        }
    }

    pub(in crate::game) fn dynamic_actors(
        &self,
    ) -> impl Iterator<Item = (&str, &str, Option<&str>, f32)> + '_ {
        self.actors.iter().filter_map(|actor| {
            actor.dynamic.then_some((
                actor.id.as_str(),
                actor.model.as_str(),
                actor.texture.as_deref(),
                actor.scale,
            ))
        })
    }

    pub(in crate::game) fn actor_pose(&self, id: &str) -> Option<(Vec3, f32)> {
        self.actors
            .iter()
            .find(|actor| actor.id == id)
            .and_then(|actor| actor.transform)
            .map(|(position, yaw)| (Vec3::from_array(position), yaw))
    }
}

/// A validated host scene plus the runtime-character IDs this client spawned
/// for it. The set keeps local authored characters from being mistaken for
/// remote duplicates when the scene is replaced or cleared.
pub(in crate::game) struct RemoteScene {
    pub(in crate::game) companions: Option<super::presence::Companions>,
    pub(in crate::game) received: std::time::Instant,
    pub(in crate::game) member: String,
    pub(in crate::game) epoch: u32,
    pub(in crate::game) host_epoch: u32,
    pub(in crate::game) frames: Vec<EntityFrame>,
    pub(in crate::game) tools: Vec<(usize, ActorTool)>,
    pub(in crate::game) spawned: BTreeSet<String>,
    pub(in crate::game) descriptors: std::collections::BTreeMap<String, RemoteActor>,
}

impl RemoteScene {
    pub(in crate::game) fn crowbar(&self, slot: u8) -> Option<&str> {
        let (index, _) = self
            .tools
            .iter()
            .find(|(_, tool)| *tool == ActorTool::Crowbar(slot))?;
        Some(self.frames.get(*index)?.instance_id.as_str())
    }

    pub(in crate::game) fn carried(&self) -> impl Iterator<Item = CarryDisplay<'_>> {
        self.tools.iter().filter_map(|(index, tool)| {
            let actor = self.frames.get(*index)?.instance_id.as_str();
            match tool {
                ActorTool::Load {
                    key,
                    socket,
                    offset,
                    rotation,
                    seated_degrees,
                } => {
                    let local = Mat4::from_rotation_translation(
                        Quat::from_array(*rotation),
                        Vec3::from_array(*offset),
                    );
                    Some(CarryDisplay {
                        actor,
                        key: *key,
                        grip: Some(SocketGrip {
                            socket,
                            local,
                            seated_degrees: *seated_degrees,
                        }),
                    })
                }
                ActorTool::Retired(key) => Some(CarryDisplay {
                    actor,
                    key: *key,
                    grip: None,
                }),
                ActorTool::Pistol {
                    slot: _,
                    elapsed_ms: _,
                }
                | ActorTool::Crowbar(_) => None,
            }
        })
    }

    pub(in crate::game) fn pistols(&self) -> impl Iterator<Item = (u32, &str, f32)> {
        self.tools.iter().filter_map(|(index, tool)| {
            let ActorTool::Pistol { slot, elapsed_ms } = tool else {
                return None;
            };
            Some((
                *slot,
                self.frames.get(*index)?.instance_id.as_str(),
                f32::from(*elapsed_ms) * 0.001,
            ))
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::game) struct RemoteActor {
    pub(in crate::game) model: String,
    pub(in crate::game) texture: Option<String>,
    pub(in crate::game) scale: f32,
}

fn text(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn resource(value: &str, max: usize) -> bool {
    text(value, max)
        && !value.starts_with('/')
        && !value.starts_with('\\')
        && !value.contains("..")
        && !value.contains('\\')
}

fn finite3(value: [f32; 3]) -> bool {
    value
        .into_iter()
        .all(|axis| axis.is_finite() && axis.abs() <= 100_000.0)
}
