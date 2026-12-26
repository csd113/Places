//! Light sources and sampling for the manufactured elevator assembly.

use crate::engine::elevator::{DOOR_LEAF_SEAL, ElevatorDef, door_leaf_x};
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

/// Both authored outer jambs leave this much of the opening clear on either side.
pub const JAMB_CLEAR_HALF_WIDTH: f32 = 0.688;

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
