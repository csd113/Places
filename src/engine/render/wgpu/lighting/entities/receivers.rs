//! A convex neighbourhood around each caster. A separating plane through
//! each closest blocker keeps every accepted point on the caster's side.
//! A cut through a corner clips coverage but cannot receive a silhouette.

use crate::engine::collision::{WallAabb, index::CollisionIndex};
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::spatial::Aabb;
use glam::Vec2;

const WALLS: usize = 4;
pub(super) const REACH: f32 = 3.6;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Face {
    // Inward normal (XZ), plane offset, clearance from the actor.
    plane: [f32; 4],
    // Tangent and height interval. Empty for a clip-only plane.
    rect: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Cell {
    pub(super) reach: f32,
    pub(super) count: u32,
    pub(super) height: f32,
    pub(super) detailed: u32,
    faces: [Face; WALLS],
}

impl Cell {
    fn limit(&mut self, wall: &WallAabb, at: Vec2, floor: f32, top: f32) {
        if wall.min_y >= top || wall.max_y <= floor + 0.005 {
            return;
        }
        let nearest = wall.closest_point(at);
        let delta = Vec2::new(at.x - nearest.x, at.y - nearest.y);
        let distance = delta.length();
        if distance >= self.reach {
            return;
        }
        if distance < 0.001 {
            self.reach = 0.0;
            return;
        }
        let normal = delta.normalize();
        let offset = nearest.dot(normal);
        let rect = wall.footprint();
        let tangent = normal.perp();
        let alignment = tangent.dot(rect.tangent).abs();
        let half = if alignment > 0.99999 {
            rect.length * 0.5
        } else if alignment < 0.00001 {
            rect.half_thickness
        } else {
            0.0
        };
        let centre = rect.center().dot(tangent);
        let mut face = Face {
            plane: [normal.x, normal.y, offset, distance],
            rect: [centre - half, wall.min_y, centre + half, wall.max_y],
        };
        for old in &mut self.faces {
            if old.plane[3] > REACH {
                break;
            }
            if Vec2::new(old.plane[0], old.plane[1]).distance_squared(normal) < 1e-10
                && (old.plane[2] - offset).abs() < 0.0001
                && old.rect[0] <= face.rect[2] + 0.001
                && old.rect[2] >= face.rect[0] - 0.001
                && (old.rect[1] - face.rect[1]).abs() < 0.001
                && (old.rect[3] - face.rect[3]).abs() < 0.001
            {
                old.rect[0] = old.rect[0].min(face.rect[0]);
                old.rect[2] = old.rect[2].max(face.rect[2]);
                return;
            }
        }
        for old in &mut self.faces {
            if face.plane[3] < old.plane[3] {
                std::mem::swap(&mut face, old);
            }
        }
        // An omitted fifth plane can never be closer than this radius.
        self.reach = self.reach.min(face.plane[3]);
    }
}

pub(super) struct Blockers {
    walls: Vec<WallAabb>,
    index: CollisionIndex,
    moving: Vec<WallAabb>,
    motion: CollisionIndex,
}

impl Blockers {
    pub(super) fn new(level: &LevelDef) -> Self {
        let walls = level.placement_collision_aabbs(&LevelSurfaces::new(level));
        Self {
            index: CollisionIndex::build(&walls),
            walls,
            moving: Vec::new(),
            motion: CollisionIndex::empty(),
        }
    }

    pub(super) fn sync(&mut self, solids: impl Iterator<Item = Aabb>) -> bool {
        let mut changed = false;
        let mut count = 0;
        for bounds in solids.filter(|b| !b.is_empty()) {
            let [x, y, z] = bounds.min;
            let [right, top, back] = bounds.max;
            let wall = WallAabb::with_y(x, y, z, right - x, top - y, back - z);
            if let Some(old) = self.moving.get_mut(count) {
                changed |= *old != wall;
                *old = wall;
            } else {
                self.moving.push(wall);
                changed = true;
            }
            count = count.saturating_add(1);
        }
        changed |= count != self.moving.len();
        if changed {
            self.moving.truncate(count);
            self.motion = CollisionIndex::build(&self.moving);
        }
        changed
    }

    pub(super) fn cell(&self, at: Vec2, floor: f32, top: f32) -> Cell {
        let mut cell = Cell {
            reach: REACH,
            count: 0,
            height: top - floor,
            detailed: 0,
            faces: [Face {
                plane: [0.0, 0.0, 0.0, f32::MAX],
                rect: [0.0; 4],
            }; WALLS],
        };
        let mut clip = |wall: &WallAabb| cell.limit(wall, at, floor, top);
        self.index
            .for_each_disc(at.x, at.y, REACH, &self.walls, &mut clip);
        self.motion
            .for_each_disc(at.x, at.y, REACH, &self.moving, clip);
        cell.count = u32::try_from(
            cell.faces
                .iter()
                .take_while(|face| face.plane[3] < REACH)
                .count(),
        )
        .unwrap_or_default();
        cell
    }
}
