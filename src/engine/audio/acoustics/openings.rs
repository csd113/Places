//! Install only real, clear crossings. Live leaves modulate their usable area.

use super::{
    AcousticPath, AcousticScene, DoorCollider, LevelDef, LevelSurfaces, RoomResponse, Vec3,
    WallAxis, door_span,
};
use crate::engine::level::OpeningShape;

const MAX_LINKS: usize = 16;
const MAX_OPENINGS: usize = 512;

/// Coordinates along the wall, across its thickness and above the floor.
#[derive(Clone, Copy)]
struct Aperture {
    axis: WallAxis,
    along: f32,
    across: f32,
    bottom: f32,
    width: f32,
    height: f32,
    thickness: f32,
    rise: f32,
}

impl Aperture {
    fn point(self, along: f32, normal: f32) -> Vec3 {
        let y = self.bottom + (0.6 * self.height).min(1.25);
        let across = self.across + normal;
        match self.axis {
            WallAxis::X => Vec3::new(along, y, across),
            WallAxis::Z => Vec3::new(across, y, along),
        }
    }

    fn centre(self) -> Vec3 {
        self.point(self.along, 0.0)
    }

    fn sides(self) -> [Vec3; 2] {
        let step = self.thickness.mul_add(0.5, 0.08);
        [self.point(self.along, -step), self.point(self.along, step)]
    }

    fn area(self) -> f32 {
        // Replace the rectangular crown with a half ellipse.
        self.width * (std::f32::consts::FRAC_PI_4 - 1.0).mul_add(self.rise, self.height)
    }

    fn closest(self, p: Vec3) -> Vec3 {
        let coordinate = match self.axis {
            WallAxis::X => p.x,
            WallAxis::Z => p.z,
        };
        let half = self.width * 0.5;
        let along = coordinate.clamp(self.along - half, self.along + half);
        let mut nearest = self.point(along, 0.0);
        nearest.y = p.y.clamp(self.bottom, self.bottom + self.height);
        nearest
    }

    fn coverage(self, leaf: &DoorCollider) -> f32 {
        let (across, along, direction) = match self.axis {
            WallAxis::X => (leaf.hinge_z, leaf.hinge_x, leaf.dir_x),
            WallAxis::Z => (leaf.hinge_x, leaf.hinge_z, leaf.dir_z),
        };
        if direction.abs() < 0.98
            || (across - self.across).abs() > self.thickness.mul_add(0.5, leaf.thickness)
        {
            return 0.0;
        }
        let end = direction.mul_add(leaf.width, along);
        let a = along.min(end).max(self.width.mul_add(-0.5, self.along));
        let b = along.max(end).min(self.width.mul_add(0.5, self.along));
        let top = (leaf.hinge_y + leaf.height).min(self.bottom + self.height);
        let bottom = leaf.hinge_y.max(self.bottom);
        ((b - a).max(0.0) * (top - bottom).max(0.0) / self.area()).clamp(0.0, 1.0)
    }
}

pub(super) struct Opening {
    aperture: Aperture,
    owners: [Option<usize>; 2],
    leaves: Vec<(usize, f32)>,
}

impl Opening {
    fn other(&self, owner: usize) -> Option<usize> {
        let [a, b] = self.owners;
        if a == Some(owner) { b } else { a }
    }

    fn openness(&self, scene: &AcousticScene) -> f32 {
        let blocked = self
            .leaves
            .iter()
            .filter_map(|(index, weight)| {
                scene.door_closed.get(*index).map(|closed| closed * weight)
            })
            .sum::<f32>();
        (1.0 - blocked).clamp(0.0, 1.0)
    }

    pub(super) fn leakage(&self, scene: &AcousticScene) -> f32 {
        let [a, b] = self.owners;
        if a == b {
            return 0.0;
        }
        self.aperture.area() * self.openness(scene).mul_add(0.85, 0.15)
    }
}

impl AcousticScene {
    pub(super) fn connect_rooms(
        &mut self,
        level: &LevelDef,
        surfaces: &LevelSurfaces<'_>,
        closed: &[DoorCollider],
    ) {
        for wall in &level.walls {
            let (x, z) = wall.length_origin();
            let (origin, cross) = match wall.axis() {
                WallAxis::X => (x, z),
                WallAxis::Z => (z, x),
            };
            for (opening, cut) in surfaces.wall_openings_at_centres(wall) {
                if self.openings.len() >= MAX_OPENINGS {
                    return;
                }
                if opening.recess.is_some() || opening.glass_material().is_some() {
                    continue;
                }
                let width = cut.end - cut.start;
                let height = cut.top - cut.bottom;
                let rise = match opening.shape {
                    OpeningShape::Rectangle => 0.0,
                    OpeningShape::Arch => 0.5 * width.min(height),
                    OpeningShape::FloorArch => height,
                };
                self.connect(
                    Aperture {
                        axis: wall.axis(),
                        along: origin + f32::midpoint(cut.start, cut.end),
                        across: wall.thickness().mul_add(0.5, cross),
                        bottom: cut.bottom,
                        width,
                        height,
                        rise,
                        thickness: wall.thickness(),
                    },
                    closed,
                );
            }
        }
        for arch in &level.archways {
            if self.openings.len() >= MAX_OPENINGS {
                return;
            }
            let (x0, x1, z0, z1) = arch.bounds();
            let (x, z) = (f32::midpoint(x0, x1), f32::midpoint(z0, z1));
            let (along, across) = match arch.axis() {
                WallAxis::X => (x, z),
                WallAxis::Z => (z, x),
            };
            self.connect(
                Aperture {
                    axis: arch.axis(),
                    along,
                    across,
                    bottom: arch.base_y(surfaces),
                    width: arch.opening_width,
                    height: arch.opening_height,
                    thickness: arch.thickness(),
                    rise: arch.rise(),
                },
                closed,
            );
        }
        // Separate wall segments can leave a real, unframed gap. Probe the
        // positive edges only so each shared boundary is considered once.
        for index in 0..self.rooms.len() {
            if self.openings.len() >= MAX_OPENINGS {
                return;
            }
            let Some(bounds) = self.rooms.get(index).map(|r| r.bounds) else {
                continue;
            };
            for (axis, start, end, across) in [
                (WallAxis::X, bounds.min_x, bounds.max_x, bounds.max_z),
                (WallAxis::Z, bounds.min_z, bounds.max_z, bounds.max_x),
            ] {
                let edge = Aperture {
                    axis,
                    along: start,
                    across,
                    bottom: bounds.min_y,
                    width: end - start,
                    height: (bounds.max_y - bounds.min_y).min(2.5),
                    thickness: 0.5,
                    rise: 0.0,
                };
                self.connect_gaps(index, edge, closed);
            }
        }
    }

    fn connect_gaps(&mut self, owner: usize, edge: Aperture, closed: &[DoorCollider]) {
        let step = (edge.width / 32.0).max(0.55).min(edge.width);
        let end = edge.along + edge.width;
        let mut span = None;
        let mut start = edge.along;
        for i in 0..=32_u16 {
            let a = f32::from(i).mul_add(step, edge.along).min(end);
            let b = (a + step).min(end);
            let gap = Aperture {
                along: f32::midpoint(a, b),
                width: b - a,
                ..edge
            };
            let [near, far] = gap.sides();
            let next = if i < 32 && b > a {
                self.owner(far).filter(|other| {
                    *other != owner
                        && self.owner(near) == Some(owner)
                        && self.static_clear(near, far)
                })
            } else {
                None
            };
            if next != span {
                if span.is_some() && a - start > 0.3 {
                    self.connect(
                        Aperture {
                            along: f32::midpoint(start, a),
                            width: a - start,
                            ..edge
                        },
                        closed,
                    );
                }
                span = next;
                start = a;
            }
            if a >= end {
                break;
            }
        }
    }

    fn connect(&mut self, aperture: Aperture, closed: &[DoorCollider]) {
        if aperture.width <= 0.01 || aperture.height <= 0.01 || self.openings.len() >= MAX_OPENINGS
        {
            return;
        }
        let [near, far] = aperture.sides();
        let owners = [self.owner(near), self.owner(far)];
        if owners == [None, None] || !self.static_clear(near, far) {
            return;
        }
        for owner in owners.into_iter().flatten() {
            let Some(room) = self.rooms.get(owner) else {
                return;
            };
            if room.openings.len() >= MAX_LINKS
                || room
                    .openings
                    .iter()
                    .filter_map(|i| self.openings.get(*i))
                    .any(|link| {
                        let other = link.aperture;
                        aperture.axis == other.axis
                            && (aperture.across - other.across).abs() < 0.35
                            && (aperture.along - other.along).abs()
                                < f32::midpoint(aperture.width, other.width)
                            && aperture.bottom < other.bottom + other.height
                            && other.bottom < aperture.bottom + aperture.height
                    })
            {
                return;
            }
        }
        let leaves = closed
            .iter()
            .enumerate()
            .map(|(index, leaf)| (index, aperture.coverage(leaf)))
            .filter(|(_, weight)| *weight > 0.0)
            .take(4)
            .collect();
        let index = self.openings.len();
        self.openings.push(Opening {
            aperture,
            owners,
            leaves,
        });
        for owner in owners.into_iter().flatten() {
            if let Some(room) = self.rooms.get_mut(owner) {
                room.openings.push(index);
            }
            if owners[0] == owners[1] {
                break;
            }
        }
    }

    fn links(&self, owner: usize) -> impl Iterator<Item = &Opening> {
        self.rooms
            .get(owner)
            .into_iter()
            .flat_map(|room| &room.openings)
            .filter_map(|index| self.openings.get(*index))
    }

    fn clear(&self, from: Vec3, to: Vec3) -> bool {
        self.static_clear(from, to)
            && self
                .doors
                .iter()
                .flatten()
                .take(256)
                .chain(self.elevators.iter().take(192))
                .all(|door| door_span(from, to, door).is_none())
    }

    pub(super) fn blend_at_opening(
        &self,
        owner: usize,
        position: Vec3,
        response: RoomResponse,
    ) -> RoomResponse {
        let mut best = 0.0_f32;
        let mut neighbour = None;
        for link in self.links(owner) {
            let Some(other) = link.other(owner).filter(|index| *index != owner) else {
                continue;
            };
            let point = link.aperture.closest(position);
            let weight = 0.5 * link.openness(self) * (1.0 - position.distance(point) / 1.4);
            if weight > best {
                best = weight;
                // Require a clear path all the way through the opening at
                // this height. A clear centre alone cannot admit a low sill,
                // a blocked arch corner or the far side of a swinging leaf.
                let [negative, positive] = link.aperture.sides();
                let side = if link.owners[0] == Some(owner) {
                    positive
                } else {
                    negative
                };
                let destination = match link.aperture.axis {
                    WallAxis::X => Vec3::new(point.x, point.y, side.z),
                    WallAxis::Z => Vec3::new(side.x, point.y, point.z),
                };
                neighbour = Some((other, destination));
            }
        }
        if let Some((other, point)) = neighbour
            && let Some(room) = self.rooms.get(other)
            && self.owner(point) == Some(other)
            && self.clear(position, point)
        {
            return response.blend(room.response_at(point, self), best);
        }
        response
    }

    /// Price one- and two-bend routes using only bounded cached adjacency.
    /// Verify every segment of the strongest candidate against actual solids
    /// and moving leaves before admitting any additional energy.
    pub(super) fn indirect_path(&self, from: Vec3, to: Vec3, path: &mut AcousticPath) {
        let (Some(source), Some(listener)) = (self.owner(from), self.owner(to)) else {
            return;
        };
        let direct = from.distance(to) + 1.0;
        let mut best = path.transmission;
        let mut route = None;
        for first in self.links(source) {
            let Some(other) = first.other(source) else {
                continue;
            };
            let a = first.aperture.centre();
            let weight = first.openness(self) * direct;
            if other == listener {
                let gain = 0.46 * weight / (from.distance(a) + a.distance(to) + 1.0);
                if gain > best {
                    best = gain;
                    route = Some((a, None));
                }
                continue;
            }
            for last in self
                .links(other)
                .filter(|link| !std::ptr::eq(first, *link) && link.other(other) == Some(listener))
            {
                let b = last.aperture.centre();
                let gain = 0.34 * weight * last.openness(self)
                    / (from.distance(a) + a.distance(b) + b.distance(to) + 1.0);
                if gain > best {
                    best = gain;
                    route = Some((a, Some(b)));
                }
            }
        }
        if let Some((a, b)) = route
            && self.clear(from, a)
            && b.is_none_or(|point| self.clear(a, point))
            && self.clear(b.unwrap_or(a), to)
        {
            path.transmission = best;
            path.cutoff_hz = if b.is_some() { 2_900.0 } else { 4_500.0 };
        }
    }
}
