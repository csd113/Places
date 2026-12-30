//! Shared visual observations for route admission and host-authoritative aim.
use super::{Form, Forms};
use crate::engine::collision::{CONTACT_EPS, HorizontalWorld, WallAabb, ray_aabb_entry};
use crate::engine::spatial::Aabb;
use glam::{Vec2, Vec3};

#[derive(Clone, Copy)]
pub struct Ray {
    pub(crate) eye: Vec3,
    pub(crate) direction: Vec3,
    pub(crate) reach: f32,
}

impl Forms {
    pub(crate) fn clear_sight(
        &self,
        ray: Ray,
        distance: f32,
        source: Option<u32>,
        own: &[WallAabb],
        world: &HorizontalWorld<'_>,
        barriers: &[WallAabb],
    ) -> bool {
        let limit = distance - CONTACT_EPS;
        if limit <= 0.0
            || world
                .doors
                .iter()
                .any(|door| door.ray_entry(ray.eye, ray.direction, limit).is_some())
            || barriers.iter().any(|wall| {
                wall.ray_entry(ray.eye, ray.direction)
                    .is_some_and(|entry| entry < limit)
            })
        {
            return false;
        }
        // Remove one occurrence for each actual collider of the target.
        // A coincident wall or a second placement is still opaque.
        let mut excluded = own.to_vec();
        let mut blocked = false;
        world
            .index
            .for_each_ray(ray.eye, ray.direction, limit, world.walls, |wall| {
                if let Some(i) = excluded.iter().position(|b| b == wall) {
                    let _own_box = excluded.swap_remove(i);
                } else if wall
                    .ray_entry(ray.eye, ray.direction)
                    .is_some_and(|entry| entry < limit)
                {
                    blocked = true;
                }
            });
        !blocked
            && !self.nearby(ray.eye).any(|(index, bounds)| {
                Some(index) != source && ray.entry(bounds).is_some_and(|entry| entry < limit)
            })
            && ray.clear_surfaces(world, limit)
    }
}

impl Ray {
    pub(crate) const fn point(self, t: f32) -> Vec3 {
        Vec3::new(
            self.direction.x.mul_add(t, self.eye.x),
            self.direction.y.mul_add(t, self.eye.y),
            self.direction.z.mul_add(t, self.eye.z),
        )
    }

    pub(crate) fn entry(self, bounds: Aabb) -> Option<f32> {
        ray_aabb_entry(self.eye, self.direction, bounds.min, bounds.max)
            .filter(|distance| *distance <= self.reach)
    }

    /// Transform one ray into model space. Model vertices and triangle
    /// buffers remain shared across placements and across requests.
    pub(crate) fn mesh(self, form: &Form, origin: Vec3) -> Option<f32> {
        let _entry = self.entry(form.bounds(origin))?;
        let inverse = form.orientation.conjugate();
        let relative = inverse.mul_vec3(delta(self.eye, origin));
        let eye = Vec3::new(
            relative.x / form.scale,
            relative.y / form.scale,
            relative.z / form.scale,
        );
        let direction = inverse.mul_vec3(self.direction);
        let model = &form.asset.model;
        let at = |i: u16| {
            model
                .vertices
                .get(usize::from(i))
                .map(|v| Vec3::from_array(v.pos))
        };
        model
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|&[a, b, c]| intersect(eye, direction, at(a)?, at(b)?, at(c)?))
            .map(|t| t * form.scale)
            .filter(|t| *t <= self.reach)
            .min_by(f32::total_cmp)
    }

    /// Cover the short segment with contiguous prisms to catch floors,
    /// lowered regions and pitched ceilings between storeys.
    fn clear_surfaces(self, world: &HorizontalWorld<'_>, distance: f32) -> bool {
        let mut start = 0.0;
        // A tag reaches at most four metres. Bound the work even for a
        // malformed distance and account for the final partial interval.
        for step in 1_u16..=80 {
            let end = (f32::from(step) * 0.05).min(distance);
            let a = self.point(start);
            let b = self.point(end);
            let center = self.point(f32::midpoint(start, end));
            let xz = Vec2::new(center.x, center.z);
            let radius = ((a.x - b.x).abs().max((a.z - b.z).abs()) * 0.5).max(CONTACT_EPS);
            let low = a.y.min(b.y) - CONTACT_EPS;
            let high = a.y.max(b.y) + CONTACT_EPS;
            if world
                .floor
                .hull_support(xz, radius, high)
                .is_some_and(|(y, _)| y >= low)
            {
                return false;
            }
            let mut hit = false;
            world
                .ceiling
                .for_each_hull_contact(xz, radius, low, high - low, |_| hit = true);
            if hit {
                return false;
            }
            if end >= distance {
                return true;
            }
            start = end;
        }
        false
    }
}

fn delta(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}

/// Two-sided ray and triangle intersection in model space.
fn intersect(origin: Vec3, direction: Vec3, first: Vec3, second: Vec3, third: Vec3) -> Option<f32> {
    let edge = delta(second, first);
    let side = delta(third, first);
    let normal = direction.cross(side);
    let determinant = edge.dot(normal);
    if determinant.abs() < 1.0e-10 {
        return None;
    }
    let offset = delta(origin, first);
    let u = offset.dot(normal) / determinant;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let cross = offset.cross(edge);
    let v = direction.dot(cross) / determinant;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = side.dot(cross) / determinant;
    (t >= 0.0).then_some(t)
}
