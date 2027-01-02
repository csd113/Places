//! Shared item resets, grip placement and animation contact timing.

use glam::{EulerRot, Mat4, Quat, Vec3};

use crate::engine::entities::carry::{
    GRIP_ALIGNMENT_SECONDS, floor_bell_grip_target, grip_alignment_weight,
};
use crate::engine::{
    physics::{ItemPose, ItemWorld},
    render::Renderer,
};

/// Contact retains the loose item's exact pose, then continuously seats it in
/// the authored grip during the lift. A contact offset must not become a
/// permanent gap between the fingers and the held item.
pub struct GripAlignment {
    start: Mat4,
    pub(crate) target: Mat4,
    elapsed: f32,
    first_sample: bool,
}

impl GripAlignment {
    pub(crate) const fn new(start: Mat4, target: Mat4) -> Self {
        Self {
            start,
            target,
            elapsed: 0.0,
            first_sample: true,
        }
    }

    pub(crate) fn for_bells(start: Mat4, target: Mat4) -> Self {
        // Match the strap direction selected by the reach. Preserve it during
        // the lift instead of turning the bells end over end into the grip.
        let aligned = if start.x_axis.dot(target.x_axis) < 0.0 {
            target.mul_mat4(&Mat4::from_rotation_y(std::f32::consts::PI))
        } else {
            target
        };
        Self::new(start, aligned)
    }

    pub(crate) fn advance(&mut self, delta: f32) -> Mat4 {
        if self.first_sample {
            self.first_sample = false;
            return self.start;
        }
        self.elapsed = delta
            .max(0.0)
            .mul_add(1.0, self.elapsed)
            .min(GRIP_ALIGNMENT_SECONDS);
        if self.elapsed >= GRIP_ALIGNMENT_SECONDS {
            return self.target;
        }
        let eased = grip_alignment_weight(self.elapsed);
        let (_, start_rotation, start_position) = self.start.to_scale_rotation_translation();
        let (_, target_rotation, target_position) = self.target.to_scale_rotation_translation();
        Mat4::from_rotation_translation(
            start_rotation.slerp(target_rotation, eased),
            start_position.lerp(target_position, eased),
        )
    }
}

/// Original authored body contract captured before physical ownership leaves.
pub struct OwnedItemReset {
    pub(crate) definition: crate::engine::physics::PhysicsDef,
    pub(crate) bounds: (Vec3, Vec3),
    pub(crate) pose: crate::engine::physics::ItemPose,
    pub(crate) scale: f32,
    pub(crate) fracture: Option<crate::engine::physics::prop_fracture::Breakable>,
}

impl OwnedItemReset {
    pub(crate) fn restore(
        &self,
        physics: &mut crate::engine::physics::ItemWorld,
        key: u64,
        live: Option<crate::engine::physics::ItemPose>,
    ) -> Result<(), String> {
        if let Some(live_pose) = live {
            physics.restore_transferred(
                key,
                &self.definition,
                self.bounds,
                self.pose,
                live_pose,
                self.scale,
            )?;
        } else {
            physics.spawn_authored_oriented(
                key,
                &self.definition,
                self.bounds,
                self.pose.position,
                self.pose.rotation,
                self.scale,
            )?;
        }
        if let Some(fracture) = self.fracture {
            physics.register_breakable(key, fracture, self.scale);
        }
        Ok(())
    }
}

pub struct CarryPlacement<'a> {
    pub(crate) actor: &'a str,
    pub(crate) socket: &'a str,
    pub(crate) grip: Mat4,
    pub(crate) authored_position: Vec3,
    pub(crate) original: &'a OwnedItemReset,
}

impl CarryPlacement<'_> {
    fn pose(&self, renderer: &Renderer) -> Option<ItemPose> {
        let socket = renderer.character_socket_transform(self.actor, self.socket)?;
        let (_, rotation, position) = socket.mul_mat4(&self.grip).to_scale_rotation_translation();
        Some(ItemPose { position, rotation })
    }
}

/// A request follows the actual posed grip, rather than a wall-clock delay.
pub struct ContactMotion {
    start: Vec3,
    pub(in crate::game) previous: Vec3,
    pub(in crate::game) expected: Option<Vec3>,
    tabletop: bool,
    bell_window: Option<(f32, f32)>,
}

impl ContactMotion {
    pub(crate) const fn new(position: Vec3) -> Self {
        Self {
            start: position,
            previous: position,
            expected: None,
            tabletop: false,
            bell_window: None,
        }
    }

    pub(crate) fn use_bell_window(&mut self, clip: &str) {
        self.bell_window = match clip {
            "pick_up_tabletop" | "set_down_tabletop" => Some((0.59, 0.85)),
            "pick_up_floor" | "set_down_floor" => Some((0.72, 1.02)),
            _ => None,
        };
    }

    pub(crate) const fn uses_bell_window(&self) -> bool {
        self.bell_window.is_some()
    }

    pub(crate) fn fit_pickup(
        &self,
        renderer: &mut crate::engine::render::Renderer,
        actor: &str,
        clip: &str,
        loose: crate::engine::physics::ItemPose,
        grip: Mat4,
    ) -> bool {
        if !self.uses_bell_window() {
            return true;
        }
        let Some(weight) = self.bell_reach_weight(renderer, actor, clip) else {
            return false;
        };
        let item = if clip == "pick_up_floor" {
            floor_bell_grip_target(loose)
        } else {
            Mat4::from_rotation_translation(loose.rotation, loose.position)
        };
        renderer
            .fit_feltling_bell_reach(actor, grip, item, weight)
            .is_some_and(|error| error <= 0.02)
    }

    fn bell_reach_weight(&self, renderer: &Renderer, actor: &str, clip: &str) -> Option<f32> {
        let (start, end) = self.bell_window?;
        let time = renderer.character_clip_time(actor, clip)?;
        let amount = ((time - start + 0.20) / 0.20).clamp(0.0, 1.0);
        (amount > 0.0 && time <= end).then_some(amount.powi(2) * amount.mul_add(-2.0, 3.0))
    }

    pub(crate) fn update_placement(
        &mut self,
        renderer: &mut Renderer,
        world: &ItemWorld,
        placement: &CarryPlacement<'_>,
        clip: &str,
        delta: f32,
    ) -> Option<(ItemPose, bool)> {
        let authored = placement.pose(renderer)?;
        let at_contact = self.at_frame_contact(
            renderer,
            placement.actor,
            clip,
            placement.authored_position,
            delta,
        );
        if !self.uses_bell_window() {
            return Some((authored, at_contact));
        }
        let Some(weight) = self.bell_reach_weight(renderer, placement.actor, clip) else {
            return Some((authored, false));
        };
        let original = placement.original;
        let Some(support) = world.transferred_support_pose(
            &original.definition,
            original.bounds,
            original.scale,
            authored,
        ) else {
            return Some((authored, false));
        };
        let target = Mat4::from_rotation_translation(support.rotation, support.position);
        let fitted =
            renderer.fit_feltling_bell_reach(placement.actor, placement.grip, target, weight);
        let displayed = placement.pose(renderer)?;
        let ready = at_contact
            && fitted.is_some_and(|error| error <= 0.02)
            && displayed.position.distance(support.position) <= 0.003;
        Some((displayed, ready))
    }

    pub(crate) fn at_frame_contact(
        &mut self,
        renderer: &crate::engine::render::Renderer,
        actor: &str,
        clip: &str,
        position: Vec3,
        delta: f32,
    ) -> bool {
        let contact = self.at_contact(position, delta);
        contact
            && self.bell_window.is_none_or(|(start, end)| {
                renderer
                    .character_clip_time(actor, clip)
                    .is_some_and(|time| (start..=end).contains(&time))
            })
    }

    pub(crate) const fn expect_placement(&mut self, contact: Vec3, tabletop: bool) {
        self.expected = Some(contact);
        self.tabletop = tabletop;
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "world and animated socket positions are finite; a non-finite result cannot enter the ordered contact window"
    )]
    pub(crate) fn at_contact(&mut self, position: Vec3, delta: f32) -> bool {
        let moved = position.distance(self.start) >= 0.08;
        let speed = if delta > 0.0 {
            position.distance(self.previous) / delta
        } else {
            f32::INFINITY
        };
        self.previous = position;
        moved
            && speed < 0.12
            && self.expected.is_none_or(|expected| {
                if self.tabletop {
                    // A loose approximation accepts the beginning of the reach,
                    // when the prop is still below a Feltling-height support.
                    let error = position - expected;
                    glam::Vec2::new(error.x, error.z).length() <= 0.085
                        && (-0.026..=0.06).contains(&error.y)
                } else {
                    position.distance(expected) <= 0.18
                }
            })
    }
}

pub fn contact_clip<'a>(
    game: &'a crate::game::Game,
    renderer: &crate::engine::render::Renderer,
    actor: &str,
    prefix: &str,
) -> Option<&'a str> {
    game.entity_frames()
        .iter()
        .find(|frame| frame.instance_id == actor)
        .and_then(|frame| frame.cue.as_ref())
        .and_then(crate::engine::entity::PoseCue::clip_name)
        .filter(|name| name.starts_with(prefix) && renderer.character_has_clip(actor, name))
}

pub fn authored_grip(def: &crate::engine::level::CarryDef) -> Mat4 {
    let [x, y, z] = def.rotation_degrees.map(f32::to_radians);
    Mat4::from_rotation_translation(
        Quat::from_euler(EulerRot::XYZ, x, y, z),
        Vec3::from_array(def.offset),
    )
}
