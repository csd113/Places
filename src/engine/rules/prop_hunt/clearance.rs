//! The standing controller and a rigid disguise use the same fixed square
//! footprint. Test non-solid visual props with that footprint as well as
//! authored solids so a transformation cannot swallow a neighbouring prop.

use super::Forms;
use crate::engine::collision::{CONTACT_EPS, PLAYER_HEIGHT, PLAYER_RADIUS, segment_overlaps_aabb};
use crate::engine::spatial::Aabb;
use glam::Vec3;

#[derive(Clone, Copy)]
pub struct Hull {
    pub(crate) half: f32,
    pub(crate) height: f32,
}

impl Hull {
    pub(super) const HUMAN: Self = Self {
        half: PLAYER_RADIUS,
        height: PLAYER_HEIGHT,
    };

    pub(crate) fn touches(self, from: Vec3, to: Vec3, bounds: Aabb) -> bool {
        let [x0, y0, z0] = bounds.min;
        let [x1, y1, z1] = bounds.max;
        let pad = self.half - CONTACT_EPS;
        segment_overlaps_aabb(
            from,
            to,
            [x0 - pad, y0 - self.height + CONTACT_EPS, z0 - pad],
            [x1 + pad, y1 - CONTACT_EPS, z1 + pad],
        )
    }
}

impl Forms {
    pub(crate) fn scenery_clear(&self, hull: Hull, from: Vec3, to: Vec3) -> bool {
        !self
            .nearby(from)
            .any(|(_, bounds)| hull.touches(from, to, bounds))
    }
}
