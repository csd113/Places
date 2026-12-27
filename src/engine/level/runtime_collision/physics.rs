//! Physical floor and ceiling patches derived from the controller's owned data.

use glam::Vec3;
use std::collections::BTreeMap;

use super::super::FloorRect as Rect;
use super::{CeilingProfileDef, WalkableCeiling, WalkableFloor, WallAxis};

/// One convex, vertical prism. Its upper or lower surface may be sloped.
#[derive(Debug, Clone, Copy)]
pub struct PhysicalPatch {
    pub corners: [Vec3; 4],
    pub backing: f32,
    pub ceiling: bool,
    pub room_floor_y: f32,
    pub(crate) belt: Option<usize>,
}

#[derive(Clone, Copy)]
struct Edge {
    low: f32,
    high: f32,
    low_y: f32,
    high_y: f32,
    side: i8,
}

impl Edge {
    fn height(self, at: f32) -> f32 {
        (self.high_y - self.low_y).mul_add((at - self.low) / (self.high - self.low), self.low_y)
    }
}

const fn coordinate_key(coordinate: f32) -> u32 {
    if coordinate.abs() < f32::EPSILON {
        0
    } else {
        coordinate.to_bits()
    }
}

fn add_step_face(
    axis: WallAxis,
    line: f32,
    span: [f32; 2],
    first: [f32; 2],
    second: [f32; 2],
    output: &mut Vec<[Vec3; 4]>,
) {
    let [low, high] = span;
    let [a0, a1] = first;
    let [b0, b1] = second;
    if (a0 - b0).abs().max((a1 - b1).abs()) < 1.0e-4 {
        return;
    }
    let point = |along: f32, y: f32| match axis {
        WallAxis::X => Vec3::new(line, y, along),
        WallAxis::Z => Vec3::new(along, y, line),
    };
    output.push([
        point(low, a0.max(b0)),
        point(high, a1.max(b1)),
        point(high, a1.min(b1)),
        point(low, a0.min(b0)),
    ]);
}

/// Opposite edges may belong to different rooms on the same storey.
/// Keep overlays out of the set and never bridge floors at different Y.
type StepEdges = BTreeMap<(u32, u8, u32), Vec<Edge>>;

fn collect_steps(patches: &[PhysicalPatch], groups: &mut StepEdges) {
    for patch in patches {
        let [a, b, c, d] = patch.corners;
        for (axis, line, edge) in [
            (
                0_u8,
                a.x,
                Edge {
                    low: a.z,
                    high: d.z,
                    low_y: a.y,
                    high_y: d.y,
                    side: -1,
                },
            ),
            (
                0_u8,
                b.x,
                Edge {
                    low: b.z,
                    high: c.z,
                    low_y: b.y,
                    high_y: c.y,
                    side: 1,
                },
            ),
            (
                1_u8,
                a.z,
                Edge {
                    low: a.x,
                    high: b.x,
                    low_y: a.y,
                    high_y: b.y,
                    side: -1,
                },
            ),
            (
                1_u8,
                d.z,
                Edge {
                    low: d.x,
                    high: c.x,
                    low_y: d.y,
                    high_y: c.y,
                    side: 1,
                },
            ),
        ] {
            groups
                .entry((
                    coordinate_key(patch.room_floor_y),
                    axis,
                    coordinate_key(line),
                ))
                .or_default()
                .push(edge);
        }
    }
}

fn close_steps(groups: StepEdges, output: &mut Vec<[Vec3; 4]>) {
    for ((_, axis_tag, line_key), edges) in groups {
        let axis = if axis_tag == 0 {
            WallAxis::X
        } else {
            WallAxis::Z
        };
        let line = f32::from_bits(line_key);
        for first in edges.iter().filter(|edge| edge.side < 0) {
            for second in edges.iter().filter(|edge| edge.side > 0) {
                let low = first.low.max(second.low);
                let high = first.high.min(second.high);
                if high <= low {
                    continue;
                }
                let a = [first.height(low), first.height(high)];
                let b = [second.height(low), second.height(high)];
                let [a0, a1] = a;
                let [b0, b1] = b;
                let delta0 = a0 - b0;
                let delta1 = a1 - b1;
                if delta0 * delta1 < 0.0 {
                    let crossing = (delta0 / (delta0 - delta1)).mul_add(high - low, low);
                    let height = first.height(crossing);
                    add_step_face(
                        axis,
                        line,
                        [low, crossing],
                        [a0, height],
                        [b0, height],
                        output,
                    );
                    add_step_face(
                        axis,
                        line,
                        [crossing, high],
                        [height, a1],
                        [height, b1],
                        output,
                    );
                } else {
                    add_step_face(axis, line, [low, high], a, b, output);
                }
            }
        }
    }
}

impl Rect {
    fn corners(self, height: impl Fn(f32, f32) -> f32) -> [Vec3; 4] {
        [
            Vec3::new(self.x0, height(self.x0, self.z0), self.z0),
            Vec3::new(self.x1, height(self.x1, self.z0), self.z0),
            Vec3::new(self.x1, height(self.x1, self.z1), self.z1),
            Vec3::new(self.x0, height(self.x0, self.z1), self.z1),
        ]
    }
}

/// Remove a whole footprint from the carrier once. A nosing inside the
/// flight must not split the adjacent floor all the way to the room edge.
fn consume_patch(remaining: &mut Vec<Rect>, bounds: Rect, mut visit: impl FnMut(Rect)) {
    let mut next = Vec::with_capacity(remaining.len());
    for old in remaining.drain(..) {
        if let Some(visible) = old.intersection(bounds) {
            visit(visible);
        }
        old.subtract(bounds, &mut next);
    }
    *remaining = next;
}

impl PhysicalPatch {
    fn floor(area: Rect, floor: f32, height: f32) -> Self {
        Self {
            corners: area.corners(|_, _| height),
            backing: floor.min(height) - super::MIN_STRUCTURE_M,
            ceiling: false,
            room_floor_y: floor,
            belt: None,
        }
    }

    fn ramp(area: Rect, prism: Rect, ramp: &super::WalkableRamp) -> Self {
        Self {
            corners: area.corners(|x, z| ramp.height_at(x, z)),
            backing: ramp.backing(prism) - super::MIN_STRUCTURE_M,
            ceiling: false,
            room_floor_y: ramp.floor_y,
            belt: ramp.belt,
        }
    }
}

impl WalkableFloor {
    /// Exact visible floors, with last-authored overlay precedence and real treads.
    pub(crate) fn physical_geometry(&self) -> (Vec<PhysicalPatch>, Vec<[Vec3; 4]>) {
        self.physical_geometry_inner(true)
    }

    pub(crate) fn structural_patches(&self) -> Vec<PhysicalPatch> {
        self.physical_geometry_inner(false).0
    }

    fn physical_geometry_inner(
        &self,
        barriers_needed: bool,
    ) -> (Vec<PhysicalPatch>, Vec<[Vec3; 4]>) {
        let mut output = Vec::new();
        let mut barriers = Vec::new();
        let mut steps = StepEdges::new();
        let mut prior_rooms: Vec<(Rect, f32)> = Vec::new();
        for room in &self.rooms {
            let patch_start = output.len();
            let bounds = Rect::new((room.x0, room.x1, room.z0, room.z1));
            let mut remaining = vec![bounds];
            // First-room ownership removes coplanar overlaps. Different
            // storeys retain their own physical landing surfaces.
            for &(prior, floor_y) in &prior_rooms {
                if (floor_y - room.floor_y).abs() > 1.0e-4 {
                    continue;
                }
                let mut clipped = Vec::new();
                for fragment in remaining {
                    fragment.subtract(prior, &mut clipped);
                }
                remaining = clipped;
            }
            prior_rooms.push((bounds, room.floor_y));
            // This is the same precedence as room_height_at: ramps, stairs,
            // then regions, with the latest authored entry in each class winning.
            for (index, ramp) in room
                .ramps
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, ramp)| !ramp.overlay)
            {
                let footprint = Rect::new(ramp.surface.bounds());
                footprint.visible_prisms(room.later_ramps(index), |strip| {
                    if let Some(prism) = strip.intersection(bounds) {
                        consume_patch(&mut remaining, prism, |area| {
                            output.push(PhysicalPatch::ramp(area, prism, ramp));
                        });
                    }
                });
            }
            for stair in room.stairs.iter().rev() {
                let surface = stair.surface;
                let axis = surface.axis();
                consume_patch(&mut remaining, Rect::new(surface.bounds()), |visible| {
                    let (run, (lo, hi)) = visible.spans(axis);
                    for tread in surface.treads_in(run) {
                        let (start, end) = surface.tread_span(tread);
                        let patch = match axis {
                            WallAxis::X => (start, end, lo, hi),
                            WallAxis::Z => (lo, hi, start, end),
                        };
                        if let Some(area) = visible.intersection(Rect::new(patch)) {
                            output.push(PhysicalPatch::floor(
                                area,
                                room.floor_y,
                                stair.tread_height(tread),
                            ));
                        }
                    }
                });
            }
            for region in room.regions.iter().rev() {
                consume_patch(
                    &mut remaining,
                    Rect::new((region.x0, region.x1, region.z0, region.z1)),
                    |area| output.push(PhysicalPatch::floor(area, room.floor_y, region.y)),
                );
            }
            output.extend(
                remaining
                    .into_iter()
                    .map(|area| PhysicalPatch::floor(area, room.floor_y, room.floor_y)),
            );
            if barriers_needed && let Some(room_patches) = output.get(patch_start..) {
                collect_steps(room_patches, &mut steps);
            }
            // Freestanding belts sit above the architectural floor. Their
            // slabs don't consume it or produce a floor-region step face.
            for ramp in room.ramps.iter().filter(|ramp| ramp.overlay) {
                let overlay = Rect::new(ramp.surface.bounds());
                output.push(PhysicalPatch::ramp(overlay, overlay, ramp));
            }
        }
        close_steps(steps, &mut barriers);
        (output, barriers)
    }
}

/// A coplanar floor already owns the shared structural plane. Keeping the
/// ceiling's upward backing there fills the first 12 cm of the upper storey.
/// Clip only actual flat floor coverage; uncovered roofs retain their slab.
fn unshared_ceiling(bounds: Rect, height: f32, floors: &[PhysicalPatch]) -> Vec<Rect> {
    let mut remaining = vec![bounds];
    for floor in floors {
        if floor.corners.iter().any(|corner| {
            (corner.y - height).abs() > 1.0e-4
                && ((floor.backing - height).abs() > 1.0e-4 || corner.y < height)
        }) {
            continue;
        }
        let [a, _, c, _] = floor.corners;
        let cut = Rect::new((a.x, c.x, a.z, c.z));
        let mut next = Vec::new();
        for fragment in remaining {
            fragment.subtract(cut, &mut next);
        }
        remaining = next;
        if remaining.is_empty() {
            break;
        }
    }
    remaining
}

impl WalkableCeiling {
    /// Flat or pitched roof slabs, split once at a gable's ridge.
    pub(crate) fn physical_patches(&self, floors: &[PhysicalPatch]) -> Vec<PhysicalPatch> {
        let mut output = Vec::new();
        for room in &self.rooms {
            let bounds = Rect::new(room.bounds);
            let patches = match room.profile {
                CeilingProfileDef::Gable {
                    ridge: WallAxis::X,
                    ridge_rise: _,
                } => {
                    let ridge = f32::midpoint(bounds.z0, bounds.z1);
                    [
                        Rect {
                            z1: ridge,
                            ..bounds
                        },
                        Rect {
                            z0: ridge,
                            ..bounds
                        },
                    ]
                    .to_vec()
                }
                CeilingProfileDef::Gable {
                    ridge: WallAxis::Z,
                    ridge_rise: _,
                } => {
                    let ridge = f32::midpoint(bounds.x0, bounds.x1);
                    [
                        Rect {
                            x1: ridge,
                            ..bounds
                        },
                        Rect {
                            x0: ridge,
                            ..bounds
                        },
                    ]
                    .to_vec()
                }
                CeilingProfileDef::Flat => {
                    unshared_ceiling(bounds, room.ceiling_y_at(bounds.x0, bounds.z0), floors)
                }
                CeilingProfileDef::Open => Vec::new(),
            };
            for patch in patches {
                let corners = patch.corners(|x, z| room.ceiling_y_at(x, z));
                let backing = corners
                    .iter()
                    .fold(f32::NEG_INFINITY, |high, point| high.max(point.y))
                    + super::MIN_STRUCTURE_M;
                output.push(PhysicalPatch {
                    corners,
                    backing,
                    ceiling: true,
                    room_floor_y: room.floor_y,
                    belt: None,
                });
            }
        }
        output
    }
}
