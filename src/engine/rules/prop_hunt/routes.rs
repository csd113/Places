//! Before play, find one real place for each Prop to copy an allowed
//! instance. Follow the prepared human navigation links with doors in their
//! initial state. Facing away from the object at the start is fine.

use super::{Form, Forms, Hull, Ray};
use crate::engine::collision::{
    CONTACT_EPS, HorizontalWorld, MAX_PITCH, PLAYER_EYE_HEIGHT, PLAYER_STEP_HEIGHT, STEP_EPS,
    WallAabb, square_overlaps_door, square_overlaps_wall, sweep_player_hull_path,
};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::entities::EntityWorld;
use crate::engine::level::{FloorRect, LevelDef, LevelSurfaces, WaterVolumes};
use crate::engine::nav::{NavMesh, NavPoint, query::MAX_PATH_EXPANSIONS, reference_class};
use crate::engine::package::{collision::CompiledCollision, navigation::NAV_DIRECTIONS};
use crate::engine::physics::PICKUP_REACH;
use glam::{Vec2, Vec3};
use std::collections::VecDeque;

struct Route<'a> {
    forms: &'a Forms,
    scene: HorizontalWorld<'a>,
    barriers: &'a [WallAabb],
    water: &'a WaterVolumes,
    doors: &'a crate::engine::door::Doors,
    mesh: &'a NavMesh,
    class: usize,
}

impl Forms {
    /// Reuses the verified collision and navigation records, including on a
    /// cache hit. No new model or material resolution is required here.
    pub(crate) fn validate_routes(
        &self,
        level: &LevelDef,
        geometry: &CompiledCollision,
        mesh: &NavMesh,
    ) -> Result<(), String> {
        let Some((_, teams)) = super::game_mode::prop_hunt(level) else {
            return Ok(());
        };
        let class = mesh
            .class_index(&reference_class())
            .ok_or("Prop Hunt needs the standing player navigation class")?;
        let index = CollisionIndex::build(&geometry.walls);
        let actors = EntityWorld::from_level(level);
        let surfaces = LevelSurfaces::new(level);
        let mut barriers = actors.player_barriers().to_vec();
        barriers.extend(
            level
                .props
                .iter()
                .filter(|prop| prop.is_physics_movable())
                .filter_map(|prop| prop.placement_collider(&surfaces)),
        );
        let route = Route {
            forms: self,
            scene: HorizontalWorld {
                index: &index,
                walls: &geometry.walls,
                doors: actors.door_colliders(),
                ceiling: &geometry.ceiling,
                floor: &geometry.floor,
                debug: false,
            },
            barriers: &barriers,
            water: &geometry.water,
            doors: actors.doors(),
            mesh,
            class,
        };
        for (i, start) in teams.props.iter().enumerate() {
            crate::engine::resources::checkpoint()?;
            let number = i.saturating_add(1);
            let y = geometry
                .floor
                .placement_height_at(start.x, start.z)
                .ok_or_else(|| format!("Prop Hunt start {number} needs a walkable floor"))?;
            if !route.reachable(Vec3::new(start.x, y, start.z))? {
                return Err(format!(
                    "Prop Hunt start {number} cannot reach a usable disguise. Leave an open walking route to a dry, level spot within {PICKUP_REACH} m of an allowed prop, with a clear view and room for its full size."
                ));
            }
        }
        Ok(())
    }
}

impl Route<'_> {
    /// Explore each reachable standing cell at most once per start. Never
    /// snap through a thin wall or select the same column on another floor.
    fn reachable(&self, start: Vec3) -> Result<bool, String> {
        if self.can_copy(start) {
            return Ok(true);
        }
        let grid = self.mesh.grid();
        let mut visited = vec![false; grid.cell_count()];
        let mut queue = VecDeque::new();
        let Some((cx, cz)) = grid.cell_at(start.x, start.z) else {
            return Ok(false);
        };
        for x in cx.saturating_sub(1)..=cx.saturating_add(1) {
            for z in cz.saturating_sub(1)..=cz.saturating_add(1) {
                for cell in grid.column_range(x, z) {
                    if let Some(point) = self.next(start, cell)
                        && (point.position.y - start.y).abs() <= PLAYER_STEP_HEIGHT + STEP_EPS
                        && let Some(seen) = visited.get_mut(cell)
                    {
                        *seen = true;
                        queue.push_back(point);
                    }
                }
            }
        }
        let mut expanded = 0_usize;
        while let Some(point) = queue.pop_front() {
            if expanded.is_multiple_of(128) {
                crate::engine::resources::checkpoint()?;
            }
            if expanded >= MAX_PATH_EXPANSIONS {
                return Err("Prop Hunt route check reached the navigation budget. Put an allowed object closer to each Prop start".into());
            }
            expanded = expanded.saturating_add(1);
            if self.can_copy(point.position) {
                return Ok(true);
            }
            for direction in 0..NAV_DIRECTIONS.len() {
                let Some(next) = grid.link(self.class, point.cell, direction) else {
                    continue;
                };
                let Some(seen) = visited.get_mut(next) else {
                    continue;
                };
                if !*seen && let Some(neighbour) = self.next(point.position, next) {
                    *seen = true;
                    queue.push_back(neighbour);
                }
            }
        }
        Ok(false)
    }

    fn next(&self, from: Vec3, cell: usize) -> Option<NavPoint> {
        if !self.mesh.cell_passable(self.class, cell, self.doors, false) {
            return None;
        }
        let grid = self.mesh.grid();
        let (cx, cz) = grid.coordinates(cell)?;
        let (x, z) = grid.cell_center(cx, cz);
        let position = Vec3::new(x, grid.surface(cell)?, z);
        let hull = Hull::HUMAN;
        if !self.dry(position) || !self.forms.scenery_clear(hull, from, position) {
            return None;
        }
        let target = Vec2::new(x, z);
        let sweep = sweep_player_hull_path(
            &self.scene,
            (Vec2::new(from.x, from.z), target),
            (from.y.max(position.y), hull.height, hull.half),
            true,
            self.barriers,
        );
        (sweep.end().distance_squared(target) <= 1.0e-10).then_some(NavPoint { cell, position })
    }

    fn dry(&self, feet: Vec3) -> bool {
        !self
            .water
            .sample(feet.x, feet.z, feet.y)
            .is_some_and(|water| water.swimming && water.surface_y > feet.y + CONTACT_EPS)
            && self.scene.floor.escalator_under_point(feet).is_none()
    }

    fn fits(&self, feet: Vec3, hull: Hull) -> bool {
        let at = Vec2::new(feet.x, feet.z);
        let half = hull.half - CONTACT_EPS;
        let top = feet.y + hull.height - CONTACT_EPS;
        if !self.forms.scenery_clear(hull, feet, feet)
            || !self
                .scene
                .floor
                .fully_supports(FloorRect::around(at, half), feet.y)
            || self
                .scene
                .floor
                .hull_support(at, half, top)
                .is_some_and(|(y, _)| y > feet.y + CONTACT_EPS)
            || self
                .scene
                .ceiling
                .ceiling_above_hull(feet.x, feet.z, half, feet.y)
                .is_some_and(|y| y < top)
            || self.scene.doors.iter().any(|door| {
                door.overlaps_body_y(feet.y, hull.height) && square_overlaps_door(at, half, door)
            })
        {
            return false;
        }
        let blocks = |wall: &WallAabb| {
            wall.max_y > feet.y + CONTACT_EPS
                && wall.min_y < top
                && square_overlaps_wall(at, half, wall)
        };
        let mut hit = self.barriers.iter().any(blocks);
        self.scene
            .ceiling
            .for_each_hull_contact(at, half, feet.y, hull.height, |_| hit = true);
        self.scene.index.for_each_disc(
            feet.x,
            feet.z,
            half * std::f32::consts::SQRT_2,
            self.scene.walls,
            |wall| hit |= blocks(wall),
        );
        !hit
    }

    fn can_copy(&self, feet: Vec3) -> bool {
        let eye = Vec3::new(feet.x, feet.y + PLAYER_EYE_HEIGHT, feet.z);
        let mut standing = None;
        self.forms.nearby(eye).any(|(id, bounds)| {
            let Some(form) = self.forms.get(id) else {
                return false;
            };
            let nearest = eye.clamp(Vec3::from_array(bounds.min), Vec3::from_array(bounds.max));
            if eye.distance_squared(nearest) > PICKUP_REACH * PICKUP_REACH
                || !*standing.get_or_insert_with(|| self.dry(feet) && self.fits(feet, Hull::HUMAN))
            {
                return false;
            }
            let hull = Hull {
                half: form.shape.half(),
                height: form.shape.dimensions.y,
            };
            self.fits(feet, hull) && self.can_aim(eye, id, form)
        })
    }

    // Centre and closest face first. Sparse furniture can have empty space
    // at both points, so also probe actual triangles across the whole asset.
    fn can_aim(&self, eye: Vec3, id: u32, form: &Form) -> bool {
        let bounds = form.bounds(form.origin);
        let center = Vec3::from_array(bounds.centre());
        let nearest = eye.clamp(Vec3::from_array(bounds.min), Vec3::from_array(bounds.max));
        let mesh = &form.asset.model;
        let triangles = mesh.indices.as_chunks::<3>().0;
        let samples = triangles
            .iter()
            .step_by(triangles.len().div_ceil(16).max(1))
            .filter_map(|&[a, b, c]| {
                let vertex = |index: u16| {
                    mesh.vertices
                        .get(usize::from(index))
                        .map(|v| Vec3::from_array(v.pos))
                };
                let mid = vertex(a)?.midpoint(vertex(b)?).lerp(vertex(c)?, 1.0 / 3.0);
                let position = form.orientation.mul_vec3(mid);
                Some(Vec3::new(
                    position.x.mul_add(form.scale, form.origin.x),
                    position.y.mul_add(form.scale, form.origin.y),
                    position.z.mul_add(form.scale, form.origin.z),
                ))
            });
        [center, nearest].into_iter().chain(samples).any(|point| {
            let Some(direction) =
                Vec3::new(point.x - eye.x, point.y - eye.y, point.z - eye.z).try_normalize()
            else {
                return false;
            };
            if direction.y.abs() > MAX_PITCH.sin() {
                return false;
            }
            let ray = Ray {
                eye,
                direction,
                reach: PICKUP_REACH,
            };
            let visible = |distance| {
                self.forms.clear_sight(
                    ray,
                    distance,
                    Some(id),
                    &form.own_boxes,
                    &self.scene,
                    self.barriers,
                )
            };
            // Refuse blocked candidates before intersecting a detailed mesh.
            // The nearest box face may be just in front of a wall hiding it.
            ray.entry(bounds).is_some_and(visible)
                && ray.mesh(form, form.origin).is_some_and(visible)
        })
    }
}
