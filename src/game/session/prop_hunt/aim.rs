//! Aim from the host's accepted eye. A coarse bounding box only rejects
//! misses. Empty space between chair legs must not tag a hidden player.

use super::{Body, World, shape};
use crate::engine::collision::{CONTACT_EPS, WallAabb};
use crate::engine::physics::PICKUP_REACH;
use crate::engine::prop_hunt::{Form, Ray};
use crate::engine::spatial::Aabb;
use glam::Vec3;

const TAG_REACH: f32 = 4.0;
impl World<'_> {
    fn aim(&self, actor: Body, reach: f32) -> Result<Ray, String> {
        if !actor.valid() || !self.players.contains(&actor) {
            return Err("This player is no longer in the active round".into());
        }
        let hull = shape(self.forms, actor.disguise).ok_or("Unknown player body")?;
        let (eye, yaw, pitch) = self.shoulder_view(actor, 90.0).map_or_else(
            || (actor.eye(hull), actor.yaw, actor.pitch),
            |(camera, pivot)| (pivot, camera.yaw, camera.pitch),
        );
        Ok(Ray {
            eye,
            direction: crate::engine::interact::view_direction(yaw, pitch),
            reach,
        })
    }

    fn clear_to_source(
        &self,
        actor: Body,
        ray: Ray,
        distance: f32,
        index: u32,
        form: &Form,
    ) -> bool {
        let clear = |sight: Ray, limit| {
            !self
                .first_player(actor, sight)
                .is_some_and(|(_, d)| d <= limit)
                && self.visible(sight, limit, Some(index), &form.own_boxes)
        };
        if !clear(ray, distance) {
            return false;
        }
        // A shoulder view can see beyond a corner. Validate the same point
        // again directly from the physical eye before granting the copy.
        let Some(hull) = shape(self.forms, actor.disguise) else {
            return false;
        };
        let eye = actor.eye(hull);
        if eye == ray.eye {
            return true;
        }
        let direct = delta(ray.point(distance), eye);
        let reach = direct.length();
        let Some(direction) = direct.try_normalize() else {
            return false;
        };
        reach <= PICKUP_REACH
            && clear(
                Ray {
                    eye,
                    direction,
                    reach,
                },
                reach,
            )
    }
    pub(in crate::game) fn pick(&self, actor: Body) -> Result<u32, String> {
        let ray = self.aim(actor, PICKUP_REACH)?;
        let (index, form, distance) = self
            .forms
            .nearby(ray.eye)
            .filter_map(|(index, _)| {
                let form = self.forms.get(index)?;
                let hit = ray.mesh(form, form.origin)?;
                Some((index, form, hit))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .ok_or("Aim at a nearby allowed object")?;
        if !self.clear_to_source(actor, ray, distance, index, form) {
            return Err("Another object or player blocks this disguise".into());
        }
        let proposed = Body {
            disguise: Some(index),
            ..actor
        };
        if !self.fits(proposed) {
            return Err("Find a clear, level spot with room for the whole disguise".into());
        }
        Ok(index)
    }

    /// Return only the first visible player. The host checks their live
    /// team and role after this query; teammates also obstruct the ray.
    pub(in crate::game) fn tag(&self, actor: Body) -> Result<u8, String> {
        let ray = self.aim(actor, TAG_REACH)?;
        let (slot, distance) = self.first_player(actor, ray).ok_or("No tag in reach")?;
        if !self.visible(ray, distance, None, &[]) {
            return Err("The tag is blocked".into());
        }
        Ok(slot)
    }

    fn first_player(&self, actor: Body, ray: Ray) -> Option<(u8, f32)> {
        self.players
            .iter()
            .filter(|body| body.slot != actor.slot)
            .filter_map(|body| {
                let [x, y, z] = body.feet;
                let hit = if let Some(index) = body.disguise {
                    let form = self.forms.get(index)?;
                    ray.mesh(form, form.at_feet(Vec3::from_array(body.feet)))?
                } else {
                    let human = super::PlayerShape::human();
                    ray.entry(Aabb {
                        min: [x - human.half, y, z - human.half],
                        max: [x + human.half, y + human.height, z + human.half],
                    })?
                };
                Some((body.slot, hit))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
    }

    fn visible(&self, ray: Ray, distance: f32, source: Option<u32>, own: &[WallAabb]) -> bool {
        self.forms.clear_sight(
            ray,
            distance,
            source,
            own,
            &self.game.horizontal_world(),
            self.game.world.player_barriers(),
        ) && self
            .items
            .first_body_hit(ray.eye, ray.direction, distance - CONTACT_EPS)
            .is_none()
    }
}

fn delta(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}
