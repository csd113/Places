//! Directed carriers share one room profile across collision, sound, the
//! editor and mesh emission. Distances stay in the authored frame throughout.

use super::{FloorRect, LevelSurfaces};
use crate::engine::level::{
    CeilingProfileDef, DEFAULT_CEILING_HEIGHT_M, RoomDef, WALL_SLICE_EPS, WallAxis, WallFrame,
    WallSegmentDef, ceiling_y_for_volume,
};
use glam::{Vec2, Vec3};
use std::collections::BTreeSet;

mod budget;
mod lowered;

/// One full-thickness span in metres from the start of a directed wall.
///
/// The maximum is conservative for upright collision. Visual and acoustic
/// contacts evaluate the actual roof, including a ridge inside the thickness.
#[derive(Clone, Copy, Debug)]
pub struct SegmentSlice {
    pub start: f32,
    pub end: f32,
    pub bottom: f32,
    pub low_top: f32,
    pub top: f32,
    pub room: Option<usize>,
    roof: Option<Roof>,
    cap: bool,
    underside: bool,
    ends: [bool; 2],
}

#[derive(Clone, Copy, Debug)]
struct Roof {
    bounds: (f32, f32, f32, f32),
    floor: f32,
    height: f32,
    profile: CeilingProfileDef,
}

impl Roof {
    fn cuts(self) -> Option<(WallAxis, [f32; 3])> {
        let (x0, x1, z0, z1) = self.bounds;
        match self.profile.ridge_axis()? {
            WallAxis::X => Some((WallAxis::Z, [z0, f32::midpoint(z0, z1), z1])),
            WallAxis::Z => Some((WallAxis::X, [x0, f32::midpoint(x0, x1), x1])),
        }
    }
}

impl SegmentSlice {
    /// Visit outward-facing quads with the same roof breaks and winding for
    /// editor picking and emission. Adjacent solids clip these at contact time.
    pub fn visit_faces(self, frame: WallFrame, mut visit: impl FnMut(&'static str, [Vec3; 4])) {
        let [a, b, c, d] = self.corners(frame);
        let high = |p: Vec2| Vec3::new(p.x, self.top_at(p), p.y);
        let low = |p: Vec2| Vec3::new(p.x, self.bottom, p.y);
        for (name, from, to, exposed) in [
            ("left", a, b, true),
            ("end", b, c, self.ends[1]),
            ("right", c, d, true),
            ("start", d, a, self.ends[0]),
        ] {
            if !exposed {
                continue;
            }
            let mut previous = from;
            for point in self
                .edge_cuts(from, to)
                .map(|t| from.lerp(to, t))
                .chain(std::iter::once(to))
            {
                if previous != point {
                    visit(
                        name,
                        [high(previous), high(point), low(point), low(previous)],
                    );
                    previous = point;
                }
            }
        }
        if self.cap {
            visit("top", [d, c, b, a].map(high));
        }
        if self.underside {
            visit("bottom", [a, b, c, d].map(low));
        }
    }

    /// A slice meeting the ceiling omits its cap, so that hidden cap cannot
    /// win ownership of a neighbouring coplanar surface.
    pub(in crate::engine) const fn follows_ceiling(self) -> bool {
        !self.cap
    }

    /// Height on this interval's own side of a boundary, in world space.
    #[must_use]
    pub fn top_at(self, point: Vec2) -> f32 {
        self.roof.map_or(self.top, |roof| {
            ceiling_y_for_volume(
                roof.bounds,
                roof.floor,
                roof.height,
                roof.profile,
                point.x,
                point.y,
            )
        })
    }

    /// Start-left, end-left, end-right, start-right. Use the exact authored
    /// endpoints, including the final bit of a snapped endpoint.
    #[must_use]
    pub fn corners(self, frame: WallFrame) -> [Vec2; 4] {
        let [left, right, far, near] = frame.corners();
        let h = frame.half_thickness;
        let edge = |at, side, exact| {
            if at <= 0.0 || at >= frame.length {
                exact
            } else {
                frame.point(at, side)
            }
        };
        [
            edge(self.start, -h, left),
            edge(self.end, -h, right),
            edge(self.end, h, far),
            edge(self.start, h, near),
        ]
    }

    /// Fractions of any face edge where a roof pitch begins or ends.
    pub(in crate::engine) fn edge_cuts(self, from: Vec2, to: Vec2) -> impl Iterator<Item = f32> {
        let crossings = self.roof.and_then(Roof::cuts).map(|(axis, cuts)| {
            let a = coordinate(axis, from);
            let delta = coordinate(axis, to) - a;
            let mut result = cuts.map(|cut| {
                if delta.abs() > f32::EPSILON {
                    (cut - a) / delta
                } else {
                    0.0
                }
            });
            result.sort_by(f32::total_cmp);
            result
        });
        crossings
            .into_iter()
            .flatten()
            .filter(|t| *t > 0.0 && *t < 1.0)
    }

    /// Split a prism on the actual world-axis pitch changes. Each received
    /// slab has one plane, y = x*slope.x + z*slope.z + slope.y. The axis and
    /// limits clip the oriented footprint, never substitute for it.
    pub(in crate::engine) fn roof_bands(
        self,
        frame: WallFrame,
        mut visit: impl FnMut(WallAxis, [f32; 2], Vec3),
    ) {
        let changes = self.roof.and_then(Roof::cuts);
        let axis = changes.map_or(WallAxis::X, |(across, _)| across);
        let (lo, hi) = projected(self.corners(frame), axis);
        let point = |distance| match axis {
            WallAxis::X => Vec2::new(distance, 0.0),
            WallAxis::Z => Vec2::new(0.0, distance),
        };
        let mut low = lo;
        for high in changes
            .into_iter()
            .flat_map(|(_, cuts)| cuts)
            .filter(|value| *value > lo && *value < hi)
            .chain(std::iter::once(hi))
        {
            if high <= low {
                continue;
            }
            let start = self.top_at(point(low));
            let slope = (self.top_at(point(high)) - start) / (high - low);
            let offset = slope.mul_add(-low, start);
            let plane = match axis {
                WallAxis::X => Vec3::new(slope, offset, 0.0),
                WallAxis::Z => Vec3::new(0.0, offset, slope),
            };
            visit(axis, [low, high], plane);
            low = high;
        }
    }

    /// Split where either long face enters a roof band. A ridge within the
    /// thickness remains a true roof plane change, never a staircase.
    fn append(self, frame: WallFrame, out: &mut Vec<Self>) {
        if self.roof.and_then(Roof::cuts).is_none() {
            out.push(self);
            return;
        }
        let [a, b, c, d] = self.corners(frame);
        let mut cuts = Vec::new();
        let precision = WALL_SLICE_EPS.max(4.0 * f32::EPSILON * frame.length);
        for (from, to) in [(a, b), (d, c)] {
            cuts.extend(
                self.edge_cuts(from, to)
                    .map(|fraction| (self.end - self.start).mul_add(fraction, self.start))
                    .filter(|offset| {
                        *offset > self.start + precision && *offset < self.end - precision
                    }),
            );
        }
        cuts.sort_unstable_by(f32::total_cmp);
        cuts.dedup_by(|left, right| (*left - *right).abs() < precision);
        let mut start = self.start;
        for end in cuts.into_iter().chain(std::iter::once(self.end)) {
            let mut part = Self { start, end, ..self };
            part.profile(frame);
            out.push(part);
            start = end;
        }
    }

    fn profile(&mut self, frame: WallFrame) {
        let Some((axis, [_, ridge, _])) = self.roof.and_then(Roof::cuts) else {
            return;
        };
        let corners = self.corners(frame);
        let (lo, hi) = projected(corners, axis);
        let peak = match axis {
            WallAxis::X => Vec2::new(ridge.clamp(lo, hi), 0.0),
            WallAxis::Z => Vec2::new(0.0, ridge.clamp(lo, hi)),
        };
        self.low_top = corners
            .into_iter()
            .map(|point| self.top_at(point))
            .fold(f32::INFINITY, f32::min);
        self.top = self.top_at(peak);
    }

    /// A changing room height exposes only the taller end. Test both
    /// profiles' pitch breaks, including a ridge inside the joint. Any
    /// partially exposed end is then cut against the adjacent solid.
    fn join(&mut self, next: &mut Self, frame: WallFrame) {
        let [_, a, b, _] = self.corners(frame);
        let mut before = false;
        let mut after = false;
        for point in self
            .edge_cuts(a, b)
            .chain(next.edge_cuts(a, b))
            .map(|t| a.lerp(b, t))
            .chain([a, b])
        {
            let difference = self.top_at(point) - next.top_at(point);
            before |= difference > WALL_SLICE_EPS;
            after |= difference < -WALL_SLICE_EPS;
        }
        self.ends[1] = before;
        next.ends[0] = after;
    }
}

const fn coordinate(axis: WallAxis, point: Vec2) -> f32 {
    match axis {
        WallAxis::X => point.x,
        WallAxis::Z => point.y,
    }
}

fn projected(corners: [Vec2; 4], axis: WallAxis) -> (f32, f32) {
    let values = corners.map(|point| coordinate(axis, point));
    (
        values.into_iter().fold(f32::INFINITY, f32::min),
        values.into_iter().fold(f32::NEG_INFINITY, f32::max),
    )
}

/// Sweep a perpendicular cross-section through the room. X, Z and the
/// run tangent are the complete separating axes for rectangle vs segment.
/// Intersecting only the expanded X/Z slab would give false corner contacts.
fn interval(frame: WallFrame, area: FloorRect, radius: f32) -> Option<(f32, f32)> {
    let FloorRect { x0, x1, z0, z1 } = area;
    let mut lo = 0.0_f32;
    let mut hi = frame.length;
    for (low, high, origin, slope, extent) in [
        (
            x0,
            x1,
            frame.start.x,
            frame.tangent.x,
            radius * frame.normal.x.abs(),
        ),
        (
            z0,
            z1,
            frame.start.y,
            frame.tangent.y,
            radius * frame.normal.y.abs(),
        ),
    ] {
        if slope == 0.0 {
            if origin < low - extent || origin > high + extent {
                return None;
            }
        } else {
            let a = (low - extent - origin) / slope;
            let b = (high + extent - origin) / slope;
            lo = lo.max(a.min(b));
            hi = hi.min(a.max(b));
        }
        if lo >= hi {
            return None;
        }
    }
    if radius > 0.0 {
        let along = [
            Vec2::new(x0, z0),
            Vec2::new(x0, z1),
            Vec2::new(x1, z0),
            Vec2::new(x1, z1),
        ]
        .map(|p| frame.local(p).x);
        lo = lo.max(along.into_iter().fold(f32::INFINITY, f32::min));
        hi = hi.min(along.into_iter().fold(f32::NEG_INFINITY, f32::max));
    }
    (hi > lo).then_some((lo, hi))
}

#[derive(Clone, Copy)]
struct Boundary {
    at: f32,
    key: (u8, usize),
    entering: bool,
}

/// Prefer a closed roof on the supporting storey, then that storey's
/// open eave. A centred run beats one touching the edge. Source order
/// breaks ties, just as it does for an axis wall.
fn contacts(frame: WallFrame, base: f32, surfaces: &LevelSurfaces<'_>) -> Vec<Boundary> {
    let mut cuts = Vec::new();
    let mut lowest = None;
    for (index, room) in surfaces.rooms.iter().enumerate() {
        if base >= room.ridge_y().unwrap_or_else(|| room.eave_y()) {
            continue;
        }
        let bounds = FloorRect::new(room.bounds());
        let open = u8::from(room.ceiling.is_open());
        if room.floor_y > base + WALL_SLICE_EPS {
            let limit = base - room.floor_y + WALL_SLICE_EPS;
            let minimum = lowest.get_or_insert_with(|| {
                surfaces
                    .regions
                    .iter()
                    .map(crate::engine::level::FloorRegionDef::offset)
                    .chain(
                        surfaces
                            .stairs
                            .iter()
                            .map(crate::engine::level::StairDef::base_offset),
                    )
                    .chain(
                        surfaces
                            .ramps
                            .iter()
                            .map(crate::engine::level::RampDef::low_offset),
                    )
                    .fold(0.0_f32, f32::min)
            });
            if *minimum <= limit && interval(frame, bounds, 0.0).is_some() {
                let key = (4_u8 | (open << 1_u8), index);
                for (a, b) in lowered::spans(surfaces, room, frame, limit) {
                    cuts.extend([
                        Boundary {
                            at: a,
                            key,
                            entering: true,
                        },
                        Boundary {
                            at: b,
                            key,
                            entering: false,
                        },
                    ]);
                }
            }
            continue;
        }
        let storey = u8::from((room.floor_y - base).abs() > WALL_SLICE_EPS);
        for (offset, radius) in [(1_u8, frame.half_thickness), (0, 0.0)] {
            let Some((a, b)) = interval(frame, bounds, radius) else {
                continue;
            };
            let key = ((storey << 3_u8) | (open << 1_u8) | offset, index);
            cuts.extend([
                Boundary {
                    at: a,
                    key,
                    entering: true,
                },
                Boundary {
                    at: b,
                    key,
                    entering: false,
                },
            ]);
        }
    }
    cuts.sort_unstable_by(|a, b| a.at.total_cmp(&b.at));
    cuts
}

impl LevelSurfaces<'_> {
    /// Resolve all support changes in a single ordered pass. Keep unsupported
    /// spans explicit so admission can report a wall crossing a gap.
    #[must_use]
    pub fn segment_slices(&self, segment: &WallSegmentDef) -> Vec<SegmentSlice> {
        let Some(frame) = segment.frame() else {
            return Vec::new();
        };
        let mut result = Vec::new();
        let mut active = BTreeSet::<(u8, usize)>::new();
        let mut cursor = 0.0;
        let mut owner = None;
        let mut emit = |start: f32, end: f32, room: Option<usize>| {
            let support = room.and_then(|index| self.rooms.get(index));
            let roof = support.filter(|_| segment.height.is_none()).map(|r| Roof {
                bounds: r.bounds(),
                floor: r.floor_y,
                height: r.height,
                profile: r.ceiling,
            });
            let top = segment.height.map_or_else(
                || support.map_or(segment.y + DEFAULT_CEILING_HEIGHT_M, RoomDef::eave_y),
                |height| segment.y + height,
            );
            let middle = frame.point(f32::midpoint(start, end), 0.0);
            let slice = SegmentSlice {
                start,
                end,
                bottom: segment.y,
                top,
                low_top: top,
                room,
                roof,
                ends: [true, true],
                cap: support.is_none_or(|r| {
                    r.ceiling.is_open()
                        || (segment.height.is_some()
                            && (!r.ceiling.is_flat() || (top - r.eave_y()).abs() > WALL_SLICE_EPS))
                }),
                underside: support.is_none_or(|r| {
                    r.floor_y + self.walkable_offset_in(r, middle.x, middle.y)
                        < segment.y - WALL_SLICE_EPS
                }),
            };
            slice.append(frame, &mut result);
        };
        let cuts = contacts(frame, segment.y, self);
        for same in cuts.chunk_by(|a, b| a.at.to_bits() == b.at.to_bits()) {
            let Some(first) = same.first() else { continue };
            for cut in same {
                if cut.entering {
                    let _new = active.insert(cut.key);
                } else {
                    let _present = active.remove(&cut.key);
                }
            }
            let next = active.first().map(|&(_, index)| index);
            if owner != next {
                if first.at > cursor {
                    emit(cursor, first.at, owner);
                }
                cursor = first.at;
                owner = next;
            }
        }
        if cursor < frame.length {
            emit(cursor, frame.length, owner);
        }
        if let Some((first, rest)) = result.split_first_mut() {
            let mut previous = first;
            for next in rest {
                previous.join(next, frame);
                previous = next;
            }
        }
        result
    }
}
