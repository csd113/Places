//! Light sources and sampling for the manufactured elevator assembly.

use crate::engine::elevator::{DOOR_HEIGHT, DOOR_LEAF_SEAL, ElevatorDef, door_leaf_x};
use glam::Vec3;

/// Analytic visibility of the manufactured opaque shell and paired door tracks.
/// It follows gameplay, including the eased leaf overlap, rather than the camera
/// or a lighting-quality setting. No static light is baked into a landing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightEnclosure {
    pub origin: Vec3,
    pub rotation_degrees: f32,
    pub half_gap: f32,
    pub landing_doors: bool,
}

impl LightEnclosure {
    #[must_use]
    pub fn is_well_formed(self) -> bool {
        self.origin.is_finite()
            && self.rotation_degrees.is_finite()
            && self.half_gap.is_finite()
            && (-crate::engine::elevator::DOOR_LEAF_SEAL
                ..=crate::engine::elevator::DOOR_LEAF_TRAVEL)
                .contains(&self.half_gap)
    }
}

/// Elevator stock lies in a wall/shaft, where a geometric-centre probe has no
/// room and falls back to invented ambient. Receive the real landing's light
/// from clear hall air instead. Each fixed cabin samples its own landing even
/// while passengers are using another cabin in the same authored group.
#[must_use]
pub fn landing_light_probe(def: &ElevatorDef, height: f32) -> Vec3 {
    def.point(0.0, DOOR_HEIGHT.mul_add(0.5, height), -0.35)
}

/// Both authored outer jambs leave this much of the opening clear on either side.
pub const JAMB_CLEAR_HALF_WIDTH: f32 = 0.688;

pub fn leaf_receiver_bounds(
    leaf_front: f32,
    leaf_back: f32,
    local_x: f32,
) -> crate::engine::spatial::Aabb {
    use crate::engine::elevator::DOOR_LEAF_WIDTH;

    // Anchor visibility is interpolated across the leaf. If an anchor slides
    // into the pocket, its complete loss of direct light shades the exposed
    // steel all at once. Keep the sample on the visible stock between the
    // jambs. The entire posed model still draws and casts shadows.
    let left = (-JAMB_CLEAR_HALF_WIDTH - local_x).clamp(0.0, DOOR_LEAF_WIDTH);
    let right = (JAMB_CLEAR_HALF_WIDTH - local_x).clamp(0.0, DOOR_LEAF_WIDTH);
    let inset = ((right - left) * 0.25).min(0.02);
    crate::engine::spatial::Aabb {
        min: [left + inset, 0.03, leaf_front + 0.001],
        max: [right - inset, DOOR_HEIGHT - 0.03, leaf_back - 0.001],
    }
}

/// A fixed frame's receiver lies on the landing side of its wall. Its model
/// bounds reach through the shaft and below the floor, where anchors have no
/// room; sample the hall-air face instead. The visible frame and leaf stock
/// keep their authored geometry.
#[must_use]
pub fn frame_receiver_bounds(bounds: crate::engine::spatial::Aabb) -> crate::engine::spatial::Aabb {
    let hall = bounds.min[2];
    let far = (hall + 0.01).min(bounds.max[2]);
    crate::engine::spatial::Aabb {
        min: [bounds.min[0], 0.03, hall],
        max: [bounds.max[0], (bounds.max[1] - 0.01).max(0.03), far],
    }
}

/// Every authored landing owns a fixed cabin practical as well as fixed geometry.
#[must_use]
pub fn cabin_light(
    def: &ElevatorDef,
    index: usize,
    height: f32,
    opening: f32,
) -> super::attached_lights::DynamicLight {
    super::attached_lights::DynamicLight {
        key: format!("elevator:{}:{index}", def.id),
        position: def.point(0.0, height + 2.30, 1.20),
        color: [1.0, 0.69, 0.38],
        intensity: 2.0,
        radius: 3.2,
        enclosure: Some(LightEnclosure {
            origin: def.point(0.0, height, 0.0),
            rotation_degrees: def.rotation_degrees,
            half_gap: door_leaf_x(1.0, opening) - DOOR_LEAF_SEAL,
            landing_doors: true,
        }),
    }
}
