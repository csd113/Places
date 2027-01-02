//! R2's draw-only hand layer. Body cues, event crossings, attachments,
//! physical handoff and joint history always use the authored palette.
mod arm;
mod authored;
mod targets;

use super::clips::Clip;
use super::rig::{LocalTrs, Rig};
use super::{Character, CharacterAnimator, CharacterScene};
use crate::engine::gltf::PropAnimation;
use crate::engine::{
    props::FINGER_CLIPS,
    scene::{ArmView, AuthoredGrip, GestureKind, GripVolume, HandTravel, PlayerHands},
    tools::ToolViewPose,
};
use arm::{Arm, ArmBones};
use glam::{Mat4, Quat, Vec3};

#[derive(Default)]
struct Pending {
    step: f32,
    changed: bool,
    contact: Option<AuthoredGrip>,
    grip: Option<GripVolume>,
}

impl CharacterScene {
    pub(crate) fn set_authored_grip(
        &mut self,
        id: &str,
        contact: AuthoredGrip,
        volume: Option<GripVolume>,
    ) {
        let Some(actor) = self
            .characters
            .iter_mut()
            .chain(&mut self.runtime)
            .find(|actor| actor.instance_id.as_deref() == Some(id))
        else {
            return;
        };
        if actor.animator.definition.hands.is_none()
            || actor.ragdoll.is_physical()
            || actor.animator.replica_ragdoll.is_some()
        {
            return;
        }
        let hands = actor.hand_layer();
        if hands.input.is_none() {
            let frame = hands.pending.get_or_insert_default();
            frame.contact = Some(contact);
            frame.grip = volume;
            self.pending_hands = true;
        }
    }

    /// Gameplay has now resolved any handoff, alignment and release against
    /// the original sockets. Sample the draw layer once, before skin upload.
    pub(crate) fn finish_authored_hands(&mut self) {
        if !std::mem::take(&mut self.pending_hands) {
            return;
        }
        for actor in self.characters.iter_mut().chain(&mut self.runtime) {
            let Some(layer) = actor.animator.hands.as_deref_mut() else {
                continue;
            };
            let Some(frame) = layer.pending.take() else {
                continue;
            };
            if layer.contact != frame.contact || layer.grip.is_none() != frame.grip.is_none() {
                layer.faces = frame.grip.and_then(|item| {
                    if let Some(AuthoredGrip::Load(load)) = frame.contact
                        && let Some(degrees) = load.hand_rotation_degrees
                    {
                        targets::Faces::at_socket(item, degrees)
                    } else {
                        targets::Faces::at_pickup(item, actor.transform)
                    }
                });
            }
            layer.dirty |= layer.contact != frame.contact || layer.grip != frame.grip;
            layer.contact = frame.contact;
            layer.grip = frame.grip;
            let _updated = actor.update_hands(frame.step, frame.changed);
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "half extents of finite solver bounds"
    )]
    pub(crate) fn set_player_hands(
        &mut self,
        id: &str,
        input: &PlayerHands,
        volume: Option<GripVolume>,
    ) -> bool {
        // Joining players can share a spawn. While the camera is inside
        // another head, drawing its arms and tool creates a second view
        // model. Keep the actor and its gameplay visibility intact.
        let inside_view = !input.local
            && self.runtime.iter().any(|actor| {
                actor.instance_id.as_deref() != Some(id)
                    && actor
                        .animator
                        .hands
                        .as_deref()
                        .and_then(|layer| layer.input.as_ref())
                        .is_some_and(|other| {
                            other.local && other.eye.distance_squared(input.eye) < 0.14 * 0.14
                        })
            });
        let Some(character) = self.runtime_character_mut(id) else {
            return false;
        };
        if character.ragdoll.is_physical() || character.animator.definition.hands.is_none() {
            return false;
        }
        let origin = character.transform.w_axis.truncate();
        let placement = character.transform;
        let layer = character.hand_layer();
        layer.inside_view = inside_view;
        let grip = volume
            .or_else(|| {
                input.animated_bounds.map(|(min, max)| {
                    let center = min.midpoint(max);
                    GripVolume {
                        center,
                        half: max - center,
                        rotation: Quat::IDENTITY,
                        round: false,
                    }
                })
            })
            .filter(|item| item.center.distance_squared(origin) < 16.0);
        if layer.input.as_ref().and_then(|prior| prior.held) != input.held
            || layer.grip.is_none() != grip.is_none()
        {
            layer.faces = grip.and_then(|item| {
                if let Some(load) = input.held
                    && volume.is_some()
                {
                    targets::Faces::select(item, load.aligned)
                } else {
                    targets::Faces::at_pickup(item, placement)
                }
            });
        }
        layer.dirty |= layer.input.as_ref() != Some(input) || layer.grip != grip;
        layer.input = Some(*input);
        layer.grip = grip;
        true
    }

    pub(crate) fn player_tool_pose(&self, id: &str) -> Option<ToolViewPose> {
        let layer = self.runtime_character(id)?.animator.hands.as_deref()?;
        layer.tool.filter(|_| !layer.inside_view)
    }
}

impl Character {
    pub(in crate::engine::render) fn draw_body(&self) -> bool {
        self.is_visible()
            && !self
                .animator
                .hands
                .as_deref()
                .is_some_and(|layer| layer.inside_view)
    }

    fn hand_layer(&mut self) -> &mut HandLayer {
        let animator = &mut self.animator;
        animator
            .hands
            .get_or_insert_with(|| Box::new(HandLayer::new(&animator.rig)))
    }

    pub(in crate::engine::render) fn first_person_arms(&self) -> Option<ArmView> {
        let layer = self.animator.hands.as_deref()?;
        let input = layer.input.as_ref()?;
        // Only a camera tool may draw parts of the hidden local mannequin.
        // A pickup or release can still have an active wrist transition.
        (input.local
            && !self.runtime_visible
            && input.held.is_none()
            && input.tool.is_some()
            && layer.tool.is_some()
            && layer.active)
            .then_some(ArmView {
                left: layer.primary.visible,
                right: layer.support.visible && input.reload.is_some(),
            })
            .filter(|view| view.left || view.right)
    }

    pub(super) fn prepare_hands(&mut self, delta: f32, changed: bool, pending: &mut bool) -> bool {
        if self.animator.definition.hands.is_none() {
            return false;
        }
        if self.ragdoll.is_physical() || self.animator.replica_ragdoll.is_some() {
            return self.animator.hands.take().is_some_and(|hands| hands.active);
        }
        if self.animator.hands.is_none() && self.animator.cue.is_none() {
            return false;
        }
        let hands = self.hand_layer();
        if hands.input.is_none() {
            *pending = true;
            hands.pending = Some(Pending {
                step: delta,
                changed,
                ..Pending::default()
            });
            return false;
        }
        self.update_hands(delta, changed)
    }

    fn update_hands(&mut self, delta: f32, changed: bool) -> bool {
        let Some(mut layer) = self.animator.hands.take() else {
            return false;
        };
        let updated = layer.sample(
            &self.animator,
            self.transform,
            delta,
            changed,
            self.runtime_visible,
        );
        self.animator.hands = Some(layer);
        if updated && !changed {
            self.animator.revision = self.animator.revision.wrapping_add(1);
        }
        updated
    }
}

/// Resolve once per shared, validated model. No joint or clip name walks
/// during playback. Suffix .L is the *viewer's right* on the +Z-facing R2.
pub(super) struct HandRig {
    primary: ArmBones,
    support: ArmBones,
    cup: usize,
    lift: usize,
    rest: usize,
    handle: usize,
    trigger: usize,
    press: usize,
    brace: usize,
    round: usize,
    rail: usize,
    offer: usize,
    toss: usize,
    wave: usize,
    point: usize,
    beckon: usize,
    pinch: usize,
}

impl HandRig {
    pub(super) fn new(rig: &Rig, animations: &[PropAnimation]) -> Option<Self> {
        if animations.len() < FINGER_CLIPS.len() {
            return None;
        }
        let [
            cup,
            lift,
            rest,
            handle,
            trigger,
            press,
            brace,
            round,
            rail,
            offer,
            toss,
            wave,
            point,
            beckon,
            pinch,
        ] = FINGER_CLIPS.map(|name| animations.iter().position(|a| a.name == name));
        Some(Self {
            cup: cup?,
            lift: lift?,
            rest: rest?,
            handle: handle?,
            trigger: trigger?,
            press: press?,
            brace: brace?,
            round: round?,
            rail: rail?,
            offer: offer?,
            toss: toss?,
            wave: wave?,
            point: point?,
            beckon: beckon?,
            pinch: pinch?,
            primary: ArmBones::new(rig, ".L", -1.0)?,
            support: ArmBones::new(rig, ".R", 1.0)?,
        })
    }

    fn rest(&self, clock: f32, side: f32) -> Request {
        Request::fingers(self.rest, side.mul_add(0.075, clock / 3.7).rem_euclid(1.0)).strength(0.57)
    }
}

#[derive(Clone, Copy)]
struct Wrist {
    point: Vec3,
    rotation: Quat,
    influence: f32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Body,
    Travel(HandTravel),
    Gesture(GestureKind),
    Load(u64),
    Socket(u64),
    Tool,
}

#[derive(Clone, Copy)]
struct Request {
    clip: usize,
    phase: f32,
    strength: f32,
    target: Option<Wrist>,
    source: Source,
    progress: u8,
    visible: bool,
    transition: f32,
}

impl Request {
    const fn fingers(clip: usize, phase: f32) -> Self {
        Self {
            clip,
            phase,
            strength: 1.0,
            target: None,
            source: Source::Body,
            progress: 0,
            visible: false,
            transition: 0.115,
        }
    }
    const fn strength(mut self, strength: f32) -> Self {
        self.strength = strength;
        self
    }
    const fn reach(mut self, target: Wrist) -> Self {
        self.target = Some(target);
        self.visible = true;
        self
    }
}

fn ease(value: f32) -> f32 {
    let t = value.clamp(0.0, 1.0);
    t * t * (-2.0_f32).mul_add(t, 3.0)
}

pub(super) struct HandLayer {
    input: Option<PlayerHands>,
    inside_view: bool,
    pending: Option<Pending>,
    contact: Option<AuthoredGrip>,
    grip: Option<GripVolume>,
    faces: Option<targets::Faces>,
    dirty: bool,
    primary: Arm,
    support: Arm,
    tool: Option<ToolViewPose>,
    pub(super) active: bool,
    globals: Vec<Mat4>,
    pub(super) deltas: Vec<Mat4>,
    pub(super) normal_deltas: Vec<Option<Mat4>>,
}

impl HandLayer {
    fn new(rig: &Rig) -> Self {
        Self {
            input: None,
            inside_view: false,
            pending: None,
            contact: None,
            grip: None,
            faces: None,
            dirty: true,
            tool: None,
            primary: Arm::default(),
            support: Arm::default(),
            active: false,
            globals: rig.rest_global.clone(),
            deltas: vec![Mat4::IDENTITY; rig.joint_nodes.len()],
            normal_deltas: vec![None; rig.joint_nodes.len()],
        }
    }

    fn sample(
        &mut self,
        animator: &CharacterAnimator,
        placement: Mat4,
        delta: f32,
        changed: bool,
        visible: bool,
    ) -> bool {
        let (Some(rig), Some(clips)) = (&animator.definition.hands, &animator.clips) else {
            return false;
        };
        let step = self
            .input
            .as_ref()
            .map_or(delta, |input| delta.max(input.background_step));
        if !changed
            && !self.dirty
            && (step <= 0.0
                || (self.input.is_none()
                    && animator
                        .cue
                        .as_ref()
                        .is_some_and(|cue| cue.paused || cue.finished)))
        {
            return false;
        }
        self.dirty = false;
        let previous = self.active;
        self.tool = None;
        let requests = if let Some(input) = self.input.as_ref() {
            // A hidden body at rest has nothing to upload. Let a departing
            // interaction finish before skipping the layer.
            if input.local
                && !visible
                && self.grip.is_none()
                && input.gesture.is_none()
                && input.tool.is_none()
                && input.travel == HandTravel::Free
                && animator.player_wave.is_none()
                && input.direction.y > -0.52
                && !self.primary.visible
                && !self.support.visible
            {
                self.active = false;
                return previous;
            }
            self.player_requests(rig, animator, placement, input)
        } else {
            let Some(pair) = self.authored_requests(rig, animator, placement) else {
                self.active = false;
                return previous;
            };
            pair
        };
        let base = animator
            .active_zombie_draw_pose()
            .map_or(&animator.node_globals, |motion| &motion.globals);
        self.globals.copy_from_slice(base);
        let [primary, support] = requests;
        self.primary.apply(
            &rig.primary,
            primary,
            step,
            &clips.clips,
            &animator.pose,
            &mut self.globals,
        );
        self.support.apply(
            &rig.support,
            support,
            step,
            &clips.clips,
            &animator.pose,
            &mut self.globals,
        );
        self.active = true;
        self.tool = self
            .input
            .as_ref()
            .and_then(|input| input.tool)
            .and_then(|tool| {
                let hand = *self.globals.get(rig.primary.hand)?;
                targets::attach_tool(tool, placement, hand)
            });
        CharacterAnimator::compute_skin_deltas(
            &animator.rig,
            &self.globals,
            &mut self.deltas,
            &mut self.normal_deltas,
        );
        true
    }
}
