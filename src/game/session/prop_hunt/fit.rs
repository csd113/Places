//! Fixed-hull movement for any player in a Prop Hunt round, including a
//! guest. All queries operate on the host's scene, with no local pose swap.

use super::{Body, PlayerShape, World, shape};
use crate::engine::collision::{CONTACT_EPS, STEP_EPS, sweep_player_hull_path};
use crate::engine::level::{FloorRect, SpawnDef};
use crate::engine::prop_hunt::Hull;
use crate::engine::spatial::Aabb;
use glam::{Vec2, Vec3};

impl World<'_> {
    pub(in crate::game) fn spawn(&self, start: &SpawnDef, slot: u8) -> Result<Body, String> {
        let y = self
            .game
            .floor
            .placement_height_at(start.x, start.z)
            .ok_or("This Prop Hunt start has no floor")?;
        let body = Body {
            slot,
            feet: [start.x, y, start.z],
            yaw: start
                .yaw_degrees
                .to_radians()
                .rem_euclid(std::f32::consts::TAU),
            pitch: 0.0,
            disguise: None,
        };
        if !self.fits(body) {
            return Err("This Prop Hunt start is occupied or no longer supported".into());
        }
        Ok(body)
    }

    /// A spawn or replacement must have room for its entire footprint,
    /// including the newly exposed corners on a change to a larger prop.
    pub(in crate::game) fn fits(&self, body: Body) -> bool {
        let Some(hull) = shape(self.forms, body.disguise) else {
            return false;
        };
        let feet = Vec3::from_array(body.feet);
        body.valid()
            && self.clear_at(feet, hull)
            && self.game.floor.fully_supports(
                FloorRect::around(Vec2::new(feet.x, feet.z), hull.half - CONTACT_EPS),
                feet.y,
            )
            && self.clear_path(body.slot, hull, feet, feet)
    }

    fn clear_at(&self, feet: Vec3, hull: PlayerShape) -> bool {
        !self
            .game
            .water
            .sample(feet.x, feet.z, feet.y)
            .is_some_and(|water| water.swimming && water.surface_y > feet.y + CONTACT_EPS)
            && self.game.body_fits_for(feet, hull.height, hull.half)
    }

    fn clear_path(&self, slot: u8, hull: PlayerShape, from: Vec3, to: Vec3) -> bool {
        let sweep = Hull {
            half: hull.half,
            height: hull.height,
        };
        self.players
            .iter()
            .filter(|peer| peer.slot != slot)
            .all(|peer| {
                let Some(other) = shape(self.forms, peer.disguise) else {
                    return false;
                };
                let [x, y, z] = peer.feet;
                peer.valid()
                    && !sweep.touches(
                        from,
                        to,
                        Aabb {
                            min: [x - other.half, y, z - other.half],
                            max: [x + other.half, y + other.height, z + other.half],
                        },
                    )
            })
            && self.forms.scenery_clear(sweep, from, to)
            && self
                .items
                .actor_path_clear(from, to, hull.height, hull.half)
    }

    /// Horizontal time credit is owned by the host. Reconstruct vertical
    /// motion from the same stair, ramp and solid supports as local walking,
    /// never from the sender's claimed Y. Sweep each segment, even for a thin
    /// obstacle entirely between two valid endpoints.
    pub(in crate::game) fn can_move(&self, from: Body, to: Body) -> bool {
        if !from.valid() || !to.valid() || from.slot != to.slot || from.disguise != to.disguise {
            return false;
        }
        let Some(hull) = shape(self.forms, from.disguise) else {
            return false;
        };
        let [x0, y0, z0] = from.feet;
        let [x1, y1, z1] = to.feet;
        let distance = (x1 - x0).hypot(z1 - z0);
        // The highest allowed speed and the host's maximum credit admit
        // less than four metres. Bound subdivision before any loops.
        if distance > 4.0 {
            return false;
        }
        let (steps, divisor) =
            super::super::movement::horizontal_step_counts(distance, (hull.half * 0.5).min(0.2));
        let mut feet = Vec3::new(x0, y0, z0);
        let mut progress = 0.0_f32;
        for _ in 0..steps {
            progress += 1.0;
            let t = progress / divisor;
            let x = (x1 - x0).mul_add(t, x0);
            let z = (z1 - z0).mul_add(t, z0);
            let Some(support) = self.game.walking_support_for(x, z, feet.y, hull.half) else {
                return false;
            };
            if support.dropped || support.escalator.is_some() {
                return false;
            }
            let next = Vec3::new(x, support.surface_y, z);
            if !self.clear_at(next, hull)
                || !self.clear_path(from.slot, hull, feet, next)
                || !self.clear_step(hull, feet, next)
            {
                return false;
            }
            feet = next;
        }
        (feet.y - y1).abs() <= STEP_EPS
    }

    fn clear_step(&self, hull: PlayerShape, from: Vec3, to: Vec3) -> bool {
        let start = Vec2::new(from.x, from.z);
        let end = Vec2::new(to.x, to.z);
        let high = from.y.max(to.y);
        let low = from.y.min(to.y);
        if high - low > CONTACT_EPS
            && [start, end].into_iter().any(|point| {
                self.game
                    .head_limit_for(point.x, point.y, low, hull.half)
                    .is_some_and(|roof| roof < high + hull.height - CONTACT_EPS)
            })
        {
            return false;
        }
        let path = sweep_player_hull_path(
            &self.game.horizontal_world(),
            (start, end),
            (high, hull.height, hull.half),
            true,
            self.game.world.player_barriers(),
        );
        path.end().distance_squared(end) <= 1.0e-10
    }
}
