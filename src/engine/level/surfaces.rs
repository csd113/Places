//! Room ownership, surface profiles, contact and tessellation cuts shared by
//! visibility, simulation and preparation. Authored records live in the parent.

use super::{
    ArcStation, ArchitectureBox, ArchwayDef, DEFAULT_CEILING_HEIGHT_M, DecalDef, DecalSurface,
    FloorPatchDef, FloorRegionDef, LevelDef, OpeningFit, RampDef, RoomDef, STAIR_CONTACT_EPS_M,
    StairDef, StairSurface, WALL_SLICE_EPS, WallAxis, WallDef, WallOpeningDef, WallSlice,
    WallSliceDetail, clamp_wall_opening, decal_quad_points_rotated, surface_cells, wall_segments,
    wall_slice_base, wall_solid_slices_with_span_maximum, wall_top_at,
};
use crate::engine::collision::{PLAYER_STEP_HEIGHT, WallAabb};
use crate::engine::spatial::Aabb;

mod segment;
pub use segment::SegmentSlice;

/// One room's floor grid or a band of it, with tessellation axes and the
/// vertical offset of every cell relative to the room's floor.
///
/// The grid splits at regular cell boundaries and at every floor
/// patch/region edge, exactly like the mesh the renderer emits, so rendering,
/// collision and the walkable surface can all answer "how high is the floor
/// here" from the same cells rather than re-deriving the geometry.
#[derive(Debug, Clone, Default)]
pub struct RoomFloorGrid {
    pub xs: Vec<f32>,
    pub zs: Vec<f32>,
    /// One offset in metres per cell, row-major over `xs` × `zs`.
    pub offsets: Vec<f32>,
}

/// Floor transitions local to an X interval need not cut the whole room
/// along Z. Keep the same exact axes for estimation, rendering, picking
/// and rim testing, without reserving the Cartesian product in advance.
pub(super) struct FloorCuts {
    xs: Vec<f32>,
    z: f32,
    depth: f32,
    paint_z: Vec<f32>,
    support_z: Vec<f32>,
    flights: Vec<FloorRect>,
}

impl FloorCuts {
    fn z_lines(&self, left: f32, right: f32) -> Vec<f32> {
        let mut cuts = self.support_z.clone();
        for f in &self.flights {
            // Both sides of a band seam must see the contact endpoints.
            if f.x1 >= left && f.x0 <= right {
                cuts.extend([f.z0, f.z1]);
            }
        }
        floor_axis(
            self.z,
            self.depth,
            surface_cells(self.depth.abs()),
            &self.paint_z,
            cuts,
        )
    }

    pub(super) fn bands(self) -> impl Iterator<Item = (Vec<f32>, Vec<f32>)> {
        let cells = self.xs.len().saturating_sub(1);
        let width = if self.flights.len() > 1 {
            usize::from(super::tessellation::MAX_SURFACE_CELLS)
        } else {
            cells.max(1)
        };
        (0..cells).step_by(width).filter_map(move |start| {
            let xs = self
                .xs
                .get(start..=cells.min(start.saturating_add(width)))?;
            let zs = self.z_lines(*xs.first()?, *xs.last()?);
            Some((xs.to_vec(), zs))
        })
    }
}

impl RoomFloorGrid {
    /// Number of cells along X.
    #[must_use]
    pub const fn cells_x(&self) -> usize {
        self.xs.len().saturating_sub(1)
    }

    /// Number of cells along Z.
    #[must_use]
    pub const fn cells_z(&self) -> usize {
        self.zs.len().saturating_sub(1)
    }

    /// Vertical offset of cell `(ix, iz)` from the room's floor.
    #[must_use]
    pub fn offset_at(&self, ix: usize, iz: usize) -> f32 {
        self.offsets
            .get(iz.saturating_mul(self.cells_x()).saturating_add(ix))
            .copied()
            .unwrap_or(0.0)
    }

    /// World Y of cell `(ix, iz)`'s floor.
    #[must_use]
    pub fn y_at(&self, room: &RoomDef, ix: usize, iz: usize) -> f32 {
        room.floor_y + self.offset_at(ix, iz)
    }

    /// World Y of the cell containing `(x, z)`, sampled from its centre.
    ///
    /// The lookup is the inverse of the grid's own construction: a point is
    /// resolved to the cell whose span contains it, and a point outside every
    /// cell resolves to the nearest cell.
    #[must_use]
    pub fn height_at(&self, room: &RoomDef, x: f32, z: f32) -> f32 {
        let index_of = |positions: &[f32], value: f32, cells: usize| -> usize {
            positions
                .windows(2)
                .position(|span| {
                    let (&low, &high) = (
                        span.first().unwrap_or(&value),
                        span.get(1).unwrap_or(&value),
                    );
                    value >= low && value < high
                })
                .unwrap_or_else(|| cells.saturating_sub(1))
        };
        let ix = index_of(&self.xs, x, self.cells_x());
        let iz = index_of(&self.zs, z, self.cells_z());
        self.y_at(room, ix, iz)
    }

    /// Emits a solid box for every grid edge where the walking surface changes
    /// by more than a walkable step, spanning the edge and the height
    /// difference.
    ///
    /// Shallow steps are deliberately *not* solid: the player controller steps
    /// up and down them, which is what makes staircases built from floor regions
    /// work without any stair-specific code.
    ///
    /// `heights` supplies the walking-surface height at a point, and is what
    /// lets the rim rule see the *walking* surface rather than the bare region
    /// grid: a staircase or ramp crossing a grid edge raises one side of the
    /// edge, so a flight or slope that arrives at a raised platform is not
    /// walled off by that platform's rim. Callers that want the region grid
    /// alone pass the grid's own cell heights. Each edge is sampled
    /// up to [`RIM_PROBE_M`] either side of it, which reads the two sides of a cliff
    /// without blurring a gradual slope into the same answer.
    ///
    /// Each rim's blocking face sits exactly on the boundary, so a player
    /// standing on the lower side stops one player radius short of the visible
    /// transition face, exactly as they do at an authored wall. The box is
    /// up to [`RIM_BACKING`] deep *under the higher floor* to give the boundary a
    /// finite box; the controller's radius-bounded sweep prevents tunnelling. Because
    /// the box also carries [`crate::engine::collision::PLAYER_STEP_HEIGHT`] of
    /// `step_up`, it never blocks a player whose feet are already within a
    /// walkable step of the rim's top (a ramp or staircase arriving beside the
    /// platform), which is what a rim is not allowed to do.
    pub fn push_region_rims(&self, heights: impl Fn(f32, f32) -> f32, out: &mut Vec<WallAabb>) {
        self.push_region_rims_with_support(
            |_, x, z| heights(x, z),
            |_, _| None,
            None,
            |_| false,
            out,
        );
    }

    pub(super) fn push_region_rims_with_support(
        &self,
        heights: impl Fn(FloorRect, f32, f32) -> f32,
        support: impl Fn(f32, f32) -> Option<f32>,
        previous_x: Option<f32>,
        uniform: impl Fn(FloorRect) -> bool,
        out: &mut Vec<WallAabb>,
    ) {
        let actual_step = |first: (f32, f32), second: (f32, f32), cells: [FloorRect; 2]| {
            let before = heights(cells[0], first.0, first.1);
            let after = heights(cells[1], second.0, second.1);
            let is_rim = |a: f32, b: f32| (b - a).abs() > PLAYER_STEP_HEIGHT + 1e-3;
            // The cut grid can subdivide authored edges, but a moving lane
            // must never turn a previously flat grid line into a new wall.
            if !is_rim(before, after) {
                return None;
            }
            let near = support(first.0, first.1).unwrap_or(before);
            let far = support(second.0, second.1).unwrap_or(after);
            is_rim(near, far).then_some((near, far))
        };
        if self.cells_x() == 0 || self.cells_z() == 0 {
            return;
        }
        // Every interior grid line across X, one rim per cell row.
        // Only the band to the right owns its shared seam.
        let seam = previous_x
            .zip(self.xs.first_chunk::<2>())
            .map(|(x, &[a, b])| [x, a, b]);
        for [lower, at, upper] in seam.into_iter().chain(self.xs.array_windows().copied()) {
            let (left, right) = rim_probes(lower, at, upper);
            for z_span in self.zs.windows(2) {
                let &[z0, z1] = z_span else {
                    continue;
                };
                for (sz0, sz1) in
                    split_rim_span(z0, z1, || uniform(FloorRect::new((lower, upper, z0, z1))))
                {
                    let mid = f32::midpoint(sz0, sz1);
                    let Some((near, far)) = actual_step(
                        (left, mid),
                        (right, mid),
                        [
                            FloorRect::new((lower, at, sz0, sz1)),
                            FloorRect::new((at, upper, sz0, sz1)),
                        ],
                    ) else {
                        continue;
                    };
                    // Extend under the higher side so the blocking face is the
                    // boundary itself.
                    let (rx0, rx1) = if near > far {
                        ((at - RIM_BACKING).max(lower), at)
                    } else {
                        (at, (at + RIM_BACKING).min(upper))
                    };
                    out.push(
                        WallAabb::with_y(
                            rx0,
                            near.min(far),
                            sz0,
                            rx1 - rx0,
                            (near - far).abs(),
                            sz1 - sz0,
                        )
                        .allowing_step(),
                    );
                }
            }
        }
        // Every interior grid line across Z, the mirror case.
        for &[lower, at, upper] in self.zs.array_windows() {
            let (left, right) = rim_probes(lower, at, upper);
            for x_span in self.xs.windows(2) {
                let &[x0, x1] = x_span else {
                    continue;
                };
                for (sx0, sx1) in
                    split_rim_span(x0, x1, || uniform(FloorRect::new((x0, x1, lower, upper))))
                {
                    let mid = f32::midpoint(sx0, sx1);
                    let Some((near, far)) = actual_step(
                        (mid, left),
                        (mid, right),
                        [
                            FloorRect::new((sx0, sx1, lower, at)),
                            FloorRect::new((sx0, sx1, at, upper)),
                        ],
                    ) else {
                        continue;
                    };
                    let (rz0, rz1) = if near > far {
                        ((at - RIM_BACKING).max(lower), at)
                    } else {
                        (at, (at + RIM_BACKING).min(upper))
                    };
                    out.push(
                        WallAabb::with_y(
                            sx0,
                            near.min(far),
                            rz0,
                            sx1 - sx0,
                            (near - far).abs(),
                            rz1 - rz0,
                        )
                        .allowing_step(),
                    );
                }
            }
        }
    }
}

/// Distance either side of a floor-grid edge at which a rim samples the
/// walking surface, in metres.
///
/// Close enough that a rising slope is read at the edge itself rather than at
/// its cell's average, far enough that the sample lands clearly on one side.
pub const RIM_PROBE_M: f32 = 0.01;

/// Longest run of a varying floor-region rim along a boundary, in metres.
///
/// A rim's height is sampled at the segment's midpoint, and a sloped walking
/// surface changes height across the segment. At the loader's maximum slope
/// (2 m per metre) a 0.25 m segment is within 0.25 m of the local surface
/// anywhere inside it, which is inside the walkable-step tolerance a rim
/// carries ([`WallAabb::allowing_step`]); one rim per whole grid cell used a
/// ceiling sampled from the cell's middle and blocked a player climbing the
/// lower half of a steep ramp that ran beside a platform edge.
pub const RIM_SEGMENT_M: f32 = 0.25;

/// Never sample past the adjacent cell or let a thin region disappear.
fn rim_probes(low: f32, at: f32, high: f32) -> (f32, f32) {
    (
        (at - RIM_PROBE_M).max(f32::midpoint(low, at)),
        (at + RIM_PROBE_M).min(f32::midpoint(at, high)),
    )
}

/// Keep the normal short subdivisions and all variable-height probes.
/// Where the room's grid hit the subdivision limit, a longer perfectly
/// flat edge needs only one box for the same continuous contact.
fn split_rim_span(
    low: f32,
    high: f32,
    uniform: impl FnOnce() -> bool,
) -> impl Iterator<Item = (f32, f32)> {
    let span = high - low;
    let single =
        !span.is_finite() || span <= RIM_SEGMENT_M || (surface_cells(span) > 1 && uniform());
    let pieces = (span / RIM_SEGMENT_M).ceil().clamp(1.0, 4096.0);
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The integral rim subdivision count is clamped to 1..=4096 before conversion."
    )]
    // `pieces` is clamped to [1, 4096] before the cast.
    let count = if single { 1 } else { pieces as u32 };
    // Fits u16 by the clamp above, so the conversions below are exact.
    let count_f = f32::from(u16::try_from(count).unwrap_or(u16::MAX));
    let step = span / count_f;
    (0..count).map(move |index| {
        let index_f = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
        let start = step.mul_add(index_f, low);
        let end = if index.saturating_add(1) >= count {
            high
        } else {
            step.mul_add(index_f + 1.0, low)
        };
        (start, end)
    })
}

/// Minimum structural backing below authored walking surfaces, in metres.
/// Shared by rendered undersides, player head/edge contact and rigid terrain.
pub const MIN_STRUCTURE_M: f32 = 0.15;

/// Depth of a floor-region rim collider under the higher floor, in metres.
///
/// The rim is a zero-thickness face in the mesh; the collider is a real box so
/// the circle-vs-box test is well-conditioned. The player's radius-bounded
/// sweep already prevents tunnelling through a thin slab. Thick backing would
/// incorrectly fill narrow ramps from both sides and block their low end.
pub const RIM_BACKING: f32 = 0.01;

/// Two collinear spans on the same frame present only one cutter where
/// they overlap. Each span's own faces and ends have already been charged.
/// This union is for the estimate only. It must never change authored paint.
fn merge_wall_cutters(spans: &mut Vec<Aabb>) {
    // Rotate the three coordinates in turn so the first is always the
    // merge axis. Three rotations restore the original coordinate frame.
    for _ in 0_u8..3 {
        for span in &mut *spans {
            span.min.rotate_left(1);
            span.max.rotate_left(1);
        }
        let frame =
            |band: &Aabb| [band.min[1], band.max[1], band.min[2], band.max[2]].map(f32::to_bits);
        let start = |band: &Aabb| band.min[0];
        spans.sort_unstable_by(|a, b| {
            frame(a)
                .cmp(&frame(b))
                .then_with(|| start(a).total_cmp(&start(b)))
        });
        spans.dedup_by(|next, first| {
            if frame(next) != frame(first) {
                return false;
            }
            let (end, other) = (&mut first.max[0], next.max[0]);
            if start(next) >= *end {
                return false;
            }
            *end = other.max(*end);
            true
        });
    }
}

/// Store both children immediately after their parent. The next index
/// skips the entire subtree when its bounds miss. Splitting at the median
/// bounds the depth even when many spans share a centre or a storey.
struct WallCutRange {
    bounds: Aabb,
    spans: std::ops::Range<usize>,
    next: usize,
}

impl WallCutRange {
    fn partition(spans: &mut [Aabb], start: usize, ranges: &mut Vec<Self>) {
        let mut bounds = Aabb::EMPTY;
        let mut centres = Aabb::EMPTY;
        for span in &*spans {
            bounds = bounds.union(span);
            centres.expand(span.centre());
        }
        let index = ranges.len();
        ranges.push(Self {
            bounds,
            spans: start..start.saturating_add(spans.len()),
            next: index.saturating_add(1),
        });
        if spans.len() <= 16 {
            return;
        }
        let x = centres.max[0] - centres.min[0];
        let y = centres.max[1] - centres.min[1];
        let z = centres.max[2] - centres.min[2];
        let position = |span: &Aabb| {
            let [cx, cy, cz] = span.centre();
            if y > x.max(z) {
                cy
            } else if x >= z {
                cx
            } else {
                cz
            }
        };
        let middle = spans.len() / 2;
        let _ = spans.select_nth_unstable_by(middle, |a, b| position(a).total_cmp(&position(b)));
        let (left, right) = spans.split_at_mut(middle);
        Self::partition(left, start, ranges);
        Self::partition(right, start.saturating_add(middle), ranges);
        let next = ranges.len();
        if let Some(parent) = ranges.get_mut(index) {
            parent.next = next;
        }
    }
}

fn wall_contact_quads(spans: &mut Vec<Aabb>, mut quads: u64) -> u64 {
    // Repeated paint over a single footprint with different heights
    // also presents one vertical cutter to the horizontal receivers.
    merge_wall_cutters(spans);
    // On each of the floor and ceiling, a partition can add three
    // strips and four junctions on their shared edges. A junction adds
    // one fan triangle. Two or more splits can require a centre and two
    // more triangles, so allow two triangles (one quad) per junction.
    let cutters = u64::try_from(spans.len()).unwrap_or(u64::MAX);
    quads = quads.saturating_add(cutters.saturating_mul(2 * (3 + 4)));
    if spans.len() < 2 || quads > super::MAX_LEVEL_VERTICES / 6 {
        return quads;
    }
    let mut ranges = Vec::new();
    WallCutRange::partition(spans, 0, &mut ranges);
    for (index, a) in spans.iter().enumerate() {
        let overlaps = |b: &Aabb| {
            a.min
                .iter()
                .zip(a.max)
                .zip(b.min.into_iter().zip(b.max))
                .all(|((&lo, hi), (start, end))| lo < end && start < hi)
        };
        let first = index.saturating_add(1);
        let mut cursor = 0;
        while let Some(range) = ranges.get(cursor) {
            if range.spans.end <= first || !overlaps(&range.bounds) {
                cursor = range.next;
                continue;
            }
            cursor = cursor.saturating_add(1);
            if cursor != range.next {
                continue;
            }
            let candidates = first.max(range.spans.start)..range.spans.end;
            for b in spans.get(candidates).unwrap_or_default() {
                if overlaps(b) {
                    // Four long faces, two caps, two undersides and
                    // both horizontal receivers can be split.
                    quads = quads.saturating_add(10);
                    if quads > super::MAX_LEVEL_VERTICES / 6 {
                        return quads;
                    }
                }
            }
        }
    }
    quads
}

/// The vertical geometry of a level: rooms, their ceiling profiles and their
/// local floor regions, queried through one deterministic ownership rule.
///
/// Rendering, collision and lighting resolve room ownership through the same surface queries.
///
/// Ownership follows the clear-ceiling query: the first room in `rooms` order
/// whose footprint contains the point (with [`super::ROOM_EDGE_EPS_M`] tolerance)
/// wins. Wall profiles additionally resolve a touching closed roof when their
/// centre plane sits outside that room or inside an adjoining open volume.
#[derive(Debug, Clone)]
pub struct LevelSurfaces<'a> {
    rooms: &'a [RoomDef],
    walls: &'a [WallDef],
    regions: &'a [FloorRegionDef],
    patches: &'a [FloorPatchDef],
    ramps: &'a [RampDef],
    stairs: &'a [StairDef],
}

/// A strictly positive area in plan. Touching an edge never consumes a surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloorRect {
    pub x0: f32,
    pub x1: f32,
    pub z0: f32,
    pub z1: f32,
}

impl FloorRect {
    pub(crate) const fn new(bounds: (f32, f32, f32, f32)) -> Self {
        Self {
            x0: bounds.0,
            x1: bounds.1,
            z0: bounds.2,
            z1: bounds.3,
        }
    }

    pub(crate) fn intersection(self, other: Self) -> Option<Self> {
        let clipped = Self {
            x0: self.x0.max(other.x0),
            x1: self.x1.min(other.x1),
            z0: self.z0.max(other.z0),
            z1: self.z1.min(other.z1),
        };
        (clipped.x1 > clipped.x0 && clipped.z1 > clipped.z0).then_some(clipped)
    }

    pub(super) fn subtract(self, cut: Self, output: &mut Vec<Self>) {
        let Some(overlap) = self.intersection(cut) else {
            output.push(self);
            return;
        };
        for candidate in [
            Self {
                x1: overlap.x0,
                ..self
            },
            Self {
                x0: overlap.x1,
                ..self
            },
            Self {
                x0: overlap.x0,
                x1: overlap.x1,
                z1: overlap.z0,
                ..self
            },
            Self {
                x0: overlap.x0,
                x1: overlap.x1,
                z0: overlap.z1,
                ..self
            },
        ] {
            if candidate.x1 > candidate.x0 && candidate.z1 > candidate.z0 {
                output.push(candidate);
            }
        }
    }

    pub(crate) const fn spans(self, axis: WallAxis) -> ((f32, f32), (f32, f32)) {
        match axis {
            WallAxis::X => ((self.x0, self.x1), (self.z0, self.z1)),
            WallAxis::Z => ((self.z0, self.z1), (self.x0, self.x1)),
        }
    }

    /// At this X, each interval either belongs to a later footprint (with
    /// a known right-hand limit) or is clear across its entire Z span.
    fn column(
        self,
        x: f32,
        masks: impl Iterator<Item = Self> + Clone,
        mut visit: impl FnMut(f32, f32, Option<f32>),
    ) {
        let active = masks.filter(|m| m.x0 <= x && m.x1 > x);
        let mut z = self.z0;
        loop {
            if let Some(cover) = active
                .clone()
                .filter(|m| m.z0 <= z && m.z1 > z)
                .max_by(|a, b| a.z1.total_cmp(&b.z1).then_with(|| a.x1.total_cmp(&b.x1)))
            {
                visit(z, cover.z1, Some(cover.x1));
                z = cover.z1;
            } else {
                let end = active
                    .clone()
                    .map(|m| m.z0)
                    .filter(|&start| start > z)
                    .fold(self.z1, f32::min);
                visit(z, end, None);
                z = end;
            }
            if z >= self.z1 {
                break;
            }
        }
    }

    /// A covered interval remains hidden until its covering rectangle
    /// ends. A clear one survives until another rectangle enters it. Skip
    /// all intermediate, hidden cuts without allocating a grid per query.
    pub(super) fn visible_prisms(
        self,
        later: impl Iterator<Item = (f32, f32, f32, f32)> + Clone,
        mut visit: impl FnMut(Self),
    ) {
        if !(self.x0 < self.x1 && self.z0 < self.z1) {
            return;
        }
        let masks = later.filter_map(|bounds| self.intersection(Self::new(bounds)));
        let Some(first) = masks.clone().next() else {
            visit(self);
            return;
        };
        if masks.clone().any(|cut| cut == self) {
            return;
        }
        let nested = masks
            .clone()
            .all(|cut| cut.intersection(first) == Some(cut));
        let cuts = masks.take(if nested { 1 } else { usize::MAX });
        let mut x0 = self.x0;
        loop {
            let mut x1 = self.x1;
            let mut visible = false;
            self.column(x0, cuts.clone(), |z0, z1, end| {
                if let Some(limit) = end {
                    x1 = x1.min(limit);
                } else {
                    visible = true;
                    for cut in cuts.clone().filter(|c| c.x0 > x0 && c.z0 < z1 && c.z1 > z0) {
                        x1 = x1.min(cut.x0);
                    }
                }
            });
            if visible {
                self.column(x0, cuts.clone(), |z0, z1, end| {
                    if end.is_none() {
                        visit(Self { x0, x1, z0, z1 });
                    }
                });
            }
            // x1 is an existing cut strictly to the right of x0.
            if x1 >= self.x1 {
                break;
            }
            x0 = x1;
        }
    }

    /// Cuts needed only by the sides must not raise the underside of a
    /// descending slab. Retain the unbroken prism for physical consumers.
    pub(crate) fn visible_parts(
        self,
        later: impl Iterator<Item = (f32, f32, f32, f32)> + Clone,
        mut visit: impl FnMut(FlightPart),
    ) {
        let masks = later.clone();
        self.visible_prisms(later, |prism| {
            let exterior = [prism.x0 <= self.x0, prism.x1 >= self.x1];
            let adjacent = masks.clone().flat_map(|bounds| {
                [(false, prism.x0), (true, prism.x1)]
                    .into_iter()
                    .filter_map(move |(positive, at)| {
                        let outer = if positive { exterior[1] } else { exterior[0] };
                        if outer {
                            return None;
                        }
                        let edge = FloorEdge {
                            along: WallAxis::Z,
                            at,
                            span: (prism.z0, prism.z1),
                        };
                        edge.contact(bounds, positive)
                            .map(|(start, end)| (start, end, positive))
                    })
            });
            let mut z0 = prism.z0;
            loop {
                let z1 = adjacent
                    .clone()
                    .flat_map(|(start, end, _)| [start, end])
                    .filter(|&v| v > z0)
                    .fold(prism.z1, f32::min);
                let mut x_edges = exterior;
                for (start, end, positive) in adjacent.clone() {
                    if start < z1 && end > z0 {
                        if positive {
                            x_edges[1] = true;
                        } else {
                            x_edges[0] = true;
                        }
                    }
                }
                visit(FlightPart {
                    area: Self { z0, z1, ..prism },
                    prism,
                    x_edges,
                    z_edges: [z0 <= prism.z0, z1 >= prism.z1],
                });
                if z1 >= prism.z1 {
                    break;
                }
                z0 = z1;
            }
        });
    }
}

/// A surviving part of the original surface, with actual exposed perimeters.
#[derive(Clone, Copy)]
pub struct FlightPart {
    pub area: FloorRect,
    pub(super) prism: FloorRect,
    x_edges: [bool; 2],
    z_edges: [bool; 2],
}

impl FlightPart {
    pub(crate) const fn edges(self, axis: WallAxis) -> [bool; 2] {
        match axis {
            WallAxis::X => self.x_edges,
            WallAxis::Z => self.z_edges,
        }
    }

    pub(super) fn in_room(self, room: FloorRect) -> Option<Self> {
        let clipped = self.area.intersection(room)?;
        Some(Self {
            area: clipped,
            prism: self.prism.intersection(room)?,
            x_edges: [
                self.x_edges[0] && room.x0 <= self.area.x0,
                self.x_edges[1] && room.x1 >= self.area.x1,
            ],
            z_edges: [
                self.z_edges[0] && room.z0 <= self.area.z0,
                self.z_edges[1] && room.z1 >= self.area.z1,
            ],
        })
    }
}

/// A span parallel to one plan axis. Neighbours must have positive area
/// on the specified side of the actual edge, even at a sub-millimetre gap.
#[derive(Clone, Copy)]
pub struct FloorEdge {
    pub along: WallAxis,
    pub at: f32,
    pub span: (f32, f32),
}

/// Stable owner on the opposite side of a flight. A parallel staircase
/// may have several steps within one span of constant ownership.
enum AdjoiningFloor {
    Surface(FloorProfile),
    Treads(StairSurface, f32),
}

pub struct FloorProfile {
    pub heights: (f32, f32),
    pub flight: bool,
}

impl FloorProfile {
    const fn flight(height: f32) -> Self {
        Self {
            heights: (height, height),
            flight: true,
        }
    }
}

impl FloorEdge {
    pub(crate) const fn point(self, along: f32) -> (f32, f32) {
        match self.along {
            WallAxis::X => (along, self.at),
            WallAxis::Z => (self.at, along),
        }
    }

    pub(crate) fn contact(
        self,
        (x0, x1, z0, z1): (f32, f32, f32, f32),
        positive: bool,
    ) -> Option<(f32, f32)> {
        let (along, across) = match self.along {
            WallAxis::X => ((x0, x1), (z0, z1)),
            WallAxis::Z => ((z0, z1), (x0, x1)),
        };
        let touches = if positive {
            across.0 <= self.at && across.1 > self.at
        } else {
            across.0 < self.at && across.1 >= self.at
        };
        let span = (along.0.max(self.span.0), along.1.min(self.span.1));
        (touches && span.0 < span.1).then_some(span)
    }
}

/// Exact wall/room contact as an interval along the wall. Contact across the
/// thickness may be a shared boundary, but a real gap never supplies support.
fn wall_room_contact(wall: &WallDef, room: &RoomDef) -> Option<(f32, f32)> {
    let (wx0, wz0) = wall.min_corner();
    let (wx1, wz1) = (wx0 + wall.width.abs(), wz0 + wall.depth.abs());
    let (x0, x1, z0, z1) = room.bounds();
    if wx1 < x0
        || wx0 > x1
        || wz1 < z0
        || wz0 > z1
        || wall.y >= room.ridge_y().unwrap_or_else(|| room.eave_y())
    {
        return None;
    }
    let (start, end) = match wall.axis() {
        WallAxis::X => (wx0.max(x0) - wx0, wx1.min(x1) - wx0),
        WallAxis::Z => (wz0.max(z0) - wz0, wz1.min(z1) - wz0),
    };
    (start < end).then_some((start, end))
}

impl<'a> LevelSurfaces<'a> {
    /// Borrows the authored surface arrays without copying or allocating.
    #[must_use]
    pub fn new(level: &'a LevelDef) -> Self {
        Self {
            rooms: &level.rooms,
            walls: &level.walls,
            regions: &level.floor_regions,
            patches: &level.floor_patches,
            ramps: &level.ramps,
            stairs: &level.stairs,
        }
    }

    /// Every room of the level, in resolution order.
    #[must_use]
    pub const fn rooms(&self) -> &'a [RoomDef] {
        self.rooms
    }

    /// Only a closed, coplanar roof can hide a cap. An open eave and the
    /// level fallback supply heights for placement but cover no area.
    fn exposed_cap(
        &self,
        footprint: FloorRect,
        ends: [f32; 2],
        tolerance: f32,
        visit: impl FnMut(FloorRect),
    ) {
        let roofs = self.rooms.iter().filter(|room| {
            room.ceiling.is_flat()
                && ends
                    .iter()
                    .all(|&top| (top - room.eave_y()).abs() <= tolerance)
        });
        footprint.visible_prisms(roofs.map(RoomDef::bounds), visit);
    }

    pub(crate) fn archway_cap(&self, piece: &ArchwayDef, top: f32, visit: impl FnMut(FloorRect)) {
        self.exposed_cap(FloorRect::new(piece.bounds()), [top; 2], 0.02, visit);
    }

    pub(crate) fn chord_cap(
        &self,
        [a, b]: [ArcStation; 2],
        mut visit: impl FnMut(Option<FloorRect>),
    ) {
        let points = [a.inner, a.outer, b.inner, b.outer];
        let footprint = FloorRect {
            x0: points.iter().map(|p| p.0).fold(f32::INFINITY, f32::min),
            x1: points.iter().map(|p| p.0).fold(f32::NEG_INFINITY, f32::max),
            z0: points.iter().map(|p| p.1).fold(f32::INFINITY, f32::min),
            z1: points.iter().map(|p| p.1).fold(f32::NEG_INFINITY, f32::max),
        };
        self.exposed_cap(footprint, [a.top, b.top], 1.0e-4, |area| {
            visit((area != footprint).then_some(area));
        });
    }

    /// Index of the room containing `(x, z)`, first match in level order.
    #[must_use]
    pub fn room_index_at(&self, x: f32, z: f32) -> Option<usize> {
        self.rooms.iter().position(|room| room.contains(x, z))
    }

    /// The room containing `(x, z)`.
    #[must_use]
    pub fn room_at(&self, x: f32, z: f32) -> Option<&'a RoomDef> {
        self.room_index_at(x, z)
            .and_then(|index| self.rooms.get(index))
    }

    /// The last (highest-precedence) floor region covering `(x, z)`.
    ///
    /// A region is not scoped to a room: it applies to every room it overlaps,
    /// resolved against that room's own floor. When two regions overlap the
    /// later one wins, matching the mesh builder's cell labelling exactly.
    #[must_use]
    pub fn region_at(&self, x: f32, z: f32) -> Option<&'a FloorRegionDef> {
        self.regions
            .iter()
            .rev()
            .find(|region| region.contains(x, z))
    }

    /// Vertical offset of the walkable floor from the containing room's floor
    /// plane at `(x, z)`: zero outside every region.
    ///
    /// This is the **floor region** lookup only; it is what the floor grid,
    /// its cells and its skirts are built from, so a sloped ramp or a
    /// staircase never distorts the room's own tessellation. Use
    /// [`Self::walkable_offset_at`] for "what height does the player stand
    /// at".
    #[must_use]
    pub fn floor_offset_at(&self, x: f32, z: f32) -> f32 {
        self.region_at(x, z).map_or(0.0, FloorRegionDef::offset)
    }

    /// The last (highest-precedence) ramp covering `(x, z)`.
    #[must_use]
    pub fn ramp_at(&self, x: f32, z: f32) -> Option<&'a RampDef> {
        self.ramps.iter().rev().find(|ramp| ramp.contains(x, z))
    }

    /// Render owner of a ramp. Prefer its centre; a loader-valid partial
    /// overlap whose centre is outside every room uses the first overlapping
    /// carrier. Validation ensures overlapping carriers share one floor plane.
    #[must_use]
    pub fn ramp_room(&self, ramp: &RampDef) -> Option<(usize, &'a RoomDef)> {
        self.flight_room(ramp.bounds(), 0.0)
    }

    /// A stair can be supported at just one end. Prefer the rooms checked
    /// for clearance, retaining even a positive sliver if it is the only
    /// support. Never choose a room merely inside point-selection slack.
    pub(crate) fn stair_room(&self, stair: &StairDef) -> Option<(usize, &'a RoomDef)> {
        self.flight_room(stair.bounds(), STAIR_CONTACT_EPS_M)
    }

    fn flight_room(
        &self,
        (x0, x1, z0, z1): (f32, f32, f32, f32),
        contact: f32,
    ) -> Option<(usize, &'a RoomDef)> {
        let (x, z) = (f32::midpoint(x0, x1), f32::midpoint(z0, z1));
        self.rooms
            .iter()
            .enumerate()
            .filter_map(|(index, room)| {
                let (rx0, rx1, rz0, rz1) = room.bounds();
                let width = rx1.min(x1) - rx0.max(x0);
                let depth = rz1.min(z1) - rz0.max(z0);
                let centre = rx0 <= x && x <= rx1 && rz0 <= z && z <= rz1;
                (width > 0.0 && depth > 0.0).then_some((
                    (width <= contact || depth <= contact, !centre),
                    (index, room),
                ))
            })
            .min_by_key(|(priority, _)| *priority)
            .map(|(_, entry)| entry)
    }

    pub(crate) fn ramp_parts(&self, index: usize, visit: impl FnMut(FlightPart)) {
        if let Some(ramp) = self.ramps.get(index) {
            FloorRect::new(ramp.bounds()).visible_parts(
                self.ramps
                    .iter()
                    .skip(index.saturating_add(1))
                    .map(RampDef::bounds),
                visit,
            );
        }
    }

    pub(crate) fn stair_parts(&self, index: usize, visit: impl FnMut(FlightPart)) {
        if let Some(stair) = self.stairs.get(index)
            && let Some((_, room)) = self.stair_room(stair)
        {
            let area = FloorRect::new(stair.bounds());
            // A sub-millimetre overhang from another storey does not
            // consume this floor's last visible tread.
            area.visible_parts(
                self.stairs
                    .iter()
                    .skip(index.saturating_add(1))
                    .filter(|other| {
                        area.intersection(FloorRect::new(other.bounds())).is_some()
                            && self.stair_room(other).is_some_and(|(_, owner)| {
                                (owner.floor_y - room.floor_y).abs() <= STAIR_CONTACT_EPS_M
                            })
                    })
                    .map(StairDef::bounds),
                visit,
            );
        }
    }

    /// The last (highest-precedence) staircase covering `(x, z)`.
    #[must_use]
    pub fn stair_at(&self, x: f32, z: f32) -> Option<&'a StairDef> {
        self.stairs.iter().rev().find(|stair| stair.contains(x, z))
    }

    /// Vertical offset of the **walkable** floor at `(x, z)` from the
    /// containing room's floor plane.
    ///
    /// A ramp wins over a staircase, and both win over a floor region: they are
    /// authored walking surfaces, and a level that overlaps them is asking for
    /// the sloped or stepped surface to be the one underfoot. With none of
    /// them, the region offset applies, and with no region the room's own floor
    /// is the walking surface (offset zero).
    #[must_use]
    pub fn walkable_offset_at(&self, x: f32, z: f32) -> f32 {
        if let Some(ramp) = self.ramp_at(x, z) {
            return ramp.offset_at(x, z);
        }
        self.stair_at(x, z)
            .map_or_else(|| self.floor_offset_at(x, z), |stair| stair.offset_at(x, z))
    }

    /// World Y of the room's own floor plane at `(x, z)`, ignoring floor
    /// regions. Walls and beams are measured against this plane.
    #[must_use]
    pub fn room_floor_y_at(&self, x: f32, z: f32) -> Option<f32> {
        self.room_at(x, z).map(|room| {
            if room.floor_y.is_finite() {
                room.floor_y
            } else {
                0.0
            }
        })
    }

    /// World Y of the walkable floor surface at `(x, z)`: the containing room's
    /// floor plus any ramp, staircase or floor region offset. `None` outside
    /// every room.
    #[must_use]
    pub fn floor_y_at(&self, x: f32, z: f32) -> Option<f32> {
        let room = self.room_at(x, z)?;
        let floor_y = if room.floor_y.is_finite() {
            room.floor_y
        } else {
            0.0
        };
        Some(floor_y + self.walkable_offset_in(room, x, z))
    }

    /// Resolve the nearest walkable storey to an explicit world height, while
    /// preserving the source convention for overlapping room footprints.
    pub(crate) fn floor_near(&self, x: f32, z: f32, world_y: f32) -> Option<f32> {
        self.rooms
            .iter()
            .filter(|room| room.contains(x, z))
            .map(|room| room.floor_y + self.walkable_offset_in(room, x, z))
            .filter(|floor| floor.is_finite())
            .min_by(|a, b| (a - world_y).abs().total_cmp(&(b - world_y).abs()))
    }

    /// Explicitly positioned trim can run along any storey. Use the nearest
    /// floor below its base for contact and the print origin of raised bands.
    pub(in crate::engine) fn floor_under(&self, x: f32, z: f32, base: f32) -> Option<f32> {
        self.rooms
            .iter()
            .filter(|room| room.contains(x, z))
            .map(|room| room.floor_y + self.walkable_offset_in(room, x, z))
            .filter(|y| *y <= base + WALL_SLICE_EPS)
            .max_by(f32::total_cmp)
    }

    /// Room selection can include a narrow seam. Match the owned floor by
    /// clamping to that room and using only its positive-area features. A
    /// flight ending at a higher deck cannot add its rise to the deck again.
    pub(crate) fn walkable_offset_in(&self, room: &RoomDef, x: f32, z: f32) -> f32 {
        self.walkable_surface_in(room, x, z).0
    }

    /// Mounting needs the same owner for both height and surface normal.
    pub(crate) fn walkable_surface_in(
        &self,
        room: &RoomDef,
        world_x: f32,
        world_z: f32,
    ) -> (f32, Option<&'a RampDef>) {
        let bounds = FloorRect::new(room.bounds());
        let x = world_x.max(bounds.x0).min(bounds.x1);
        let z = world_z.max(bounds.z0).min(bounds.z1);
        let supported = |area| bounds.intersection(FloorRect::new(area)).is_some();
        if let Some(ramp) = self
            .ramps
            .iter()
            .rev()
            .find(|r| r.contains(x, z) && supported(r.bounds()))
        {
            return (ramp.offset_at(x, z), Some(ramp));
        }
        if let Some(stair) = self
            .stairs
            .iter()
            .rev()
            .find(|s| s.contains(x, z) && self.stair_supported_in(s, room))
        {
            return (stair.offset_at(x, z), None);
        }
        let offset = self
            .regions
            .iter()
            .rev()
            .find(|r| r.contains(x, z) && supported(r.bounds()))
            .map_or(0.0, FloorRegionDef::offset);
        (offset, None)
    }

    /// World Y of the ceiling surface at `(x, z)`.
    ///
    /// Outside every room the first room's ceiling is used, and with no rooms
    /// at all the historical reference height stands in, so a wall or fixture
    /// that was authored off-room still resolves deterministically.
    #[must_use]
    pub fn ceiling_y_at(&self, x: f32, z: f32) -> f32 {
        if let Some(room) = self.room_at(x, z) {
            return room.ceiling_y_at(x, z);
        }
        self.rooms
            .first()
            .map_or(DEFAULT_CEILING_HEIGHT_M, RoomDef::eave_y)
    }

    /// Clear floor-to-ceiling height at `(x, z)` for point-based authoring
    /// queries. Wall profiles use [`Self::clear_ceiling_height_along`].
    #[must_use]
    pub fn clear_ceiling_height_at(&self, x: f32, z: f32) -> f32 {
        let ceiling = self.ceiling_y_at(x, z);
        let floor = self.room_floor_y_at(x, z).unwrap_or(0.0);
        let clear = ceiling - floor;
        if clear.is_finite() && clear > 0.0 {
            clear
        } else {
            DEFAULT_CEILING_HEIGHT_M
        }
    }

    /// A wall's base is measured from the room plane, independently of any
    /// local walking offset. Keep the historical footprint fallback for an
    /// intentionally suspended or embedded base.
    pub(crate) fn wall_room_at(&self, wall: &WallDef, x: f32, z: f32) -> Option<&'a RoomDef> {
        self.rooms
            .iter()
            .find(|room| wall.on_storey(room) && room.contains(x, z))
            .or_else(|| self.room_at(x, z))
    }

    pub(crate) fn wall_floor_y_at(&self, wall: &WallDef, x: f32, z: f32) -> Option<f32> {
        let room = self.wall_room_at(wall, x, z)?;
        Some(room.floor_y + self.walkable_offset_in(room, x, z))
    }

    /// The ceiling owner of a wall sample. A containing closed room keeps the
    /// normal first-room precedence. Otherwise the wall's exact footprint may
    /// contact a closed room even when its centre plane lies outside it. The
    /// sample must lie along that contact; only the outermost corner ends may
    /// extend by the wall's actual thickness. Interior gaps stay unsupported.
    /// An open air volume cannot displace a contacting real roof.
    #[must_use]
    pub(crate) fn wall_ceiling_room(&self, wall: &WallDef, offset: f32) -> Option<&'a RoomDef> {
        // A roof on the supporting storey takes priority even when the
        // centreline lands in a closed room on an unrelated floor.
        self.wall_roof_in(wall, offset, |room| wall.on_storey(room))
            .or_else(|| {
                self.rooms.iter().find(|room| {
                    // An open supporting room can touch only the outer edge of
                    // the wall. Its eave still outranks another storey's roof.
                    wall.on_storey(room)
                        && room.ceiling.is_open()
                        && wall_room_contact(wall, room)
                            .is_some_and(|(start, end)| (start..=end).contains(&offset))
                })
            })
            .or_else(|| self.wall_roof_in(wall, offset, |_| true))
    }

    fn wall_roof_in(
        &self,
        wall: &WallDef,
        offset: f32,
        eligible: impl Fn(&RoomDef) -> bool,
    ) -> Option<&'a RoomDef> {
        let (x, z) = wall_point(wall, offset);
        let mut containing = None;
        for room in self.rooms {
            if !eligible(room) || !room.contains(x, z) {
                continue;
            }
            if !room.ceiling.is_open() {
                return Some(room);
            }
            let _first = containing.get_or_insert(room);
        }
        let mut best = None;
        let mut best_contact = 0.0_f32;
        let mut first_contact = f32::INFINITY;
        let mut last_contact = f32::NEG_INFINITY;
        let mut first_room = None;
        let mut last_room = None;
        for room in self.rooms {
            if !eligible(room) || room.ceiling.is_open() {
                continue;
            }
            let Some((start, end)) = wall_room_contact(wall, room) else {
                continue;
            };
            if start < first_contact {
                first_contact = start;
                first_room = Some(room);
            }
            if end > last_contact {
                last_contact = end;
                last_room = Some(room);
            }
            let contact = end - start;
            if offset >= start && offset <= end && contact > best_contact {
                best_contact = contact;
                best = Some(room);
            }
        }
        if best.is_some() {
            return best;
        }
        let rounding = 8.0 * f32::EPSILON * offset.abs().max(wall.length()).max(1.0);
        let corner = wall.thickness() + rounding;
        if offset >= 0.0 && offset < first_contact && first_contact - offset <= corner {
            return first_room;
        }
        if offset <= wall.length() && offset > last_contact && offset - last_contact <= corner {
            return last_room;
        }
        containing
    }

    /// Ceiling of the wall's owning room on an actual wall face. Profiles,
    /// collision extents and mesh faces use the same room; only the sample's
    /// position across the thickness changes.
    #[must_use]
    pub(crate) fn wall_ceiling_y_at(&self, wall: &WallDef, x: f32, z: f32) -> f32 {
        let (origin_x, origin_z) = wall.length_origin();
        let offset = match wall.axis() {
            WallAxis::X => x - origin_x,
            WallAxis::Z => z - origin_z,
        };
        self.wall_ceiling_room(wall, offset)
            .map_or_else(|| self.ceiling_y_at(x, z), |room| room.ceiling_y_at(x, z))
    }

    /// Clear ceiling height at a distance along a wall's length axis, resolved
    /// against the same supported roof that draws its faces.
    #[must_use]
    pub fn clear_ceiling_height_along(&self, wall: &WallDef, offset: f32) -> f32 {
        let (x, z) = wall_point(wall, offset);
        self.wall_ceiling_room(wall, offset).map_or_else(
            || self.clear_ceiling_height_at(x, z),
            |room| wall.clearance_in(room, x, z),
        )
    }

    /// Authored openings clipped by the wall-slice geometry at their centres.
    pub(crate) fn wall_openings_at_centres<'w>(
        &self,
        wall: &'w WallDef,
    ) -> impl Iterator<Item = (&'w WallOpeningDef, WallSlice)> {
        self.wall_openings_at(wall, None)
    }

    /// Absolute clear intervals at a crossing along the wall, or at each
    /// cut's own centre if no crossing was supplied.
    pub(crate) fn wall_openings_at<'w>(
        &self,
        wall: &'w WallDef,
        crossing: Option<f32>,
    ) -> impl Iterator<Item = (&'w WallOpeningDef, WallSlice)> {
        let length = wall.length();
        let top_at = |offset| wall_top_at(wall, || self.clear_ceiling_height_along(wall, offset));
        let base = if !length.is_finite() || length <= WALL_SLICE_EPS {
            f32::NAN
        } else if wall.height.is_some() {
            wall.y.min(top_at(0.0))
        } else {
            wall_slice_base(wall.y, length, &self.wall_profile_breaks(wall), &top_at)
        };
        wall.openings.iter().filter_map(move |opening| {
            if !base.is_finite() {
                return None;
            }
            let mut slice = clamp_wall_opening(opening, length, base, &top_at)?;
            let offset = crossing.unwrap_or_else(|| f32::midpoint(slice.start, slice.end));
            if !(slice.start..=slice.end).contains(&offset) {
                return None;
            }
            let local_top = top_at(offset);
            if !local_top.is_finite() {
                return None;
            }
            slice.top = slice.top.min(local_top);
            if opening.shape.is_arch() {
                slice.top = slice.top.min(slice.bottom + opening.clearance_at(offset));
            }
            (slice.top > slice.bottom + WALL_SLICE_EPS).then_some((opening, slice))
        })
    }

    /// Solid wall spans with exact endpoint maxima from each span's own roof.
    ///
    /// The midpoint owner remains fixed at both endpoints, so a shared boundary
    /// cannot borrow its neighbour's roof. Evaluating the owned endpoints also
    /// avoids rounding an interior-sample extrapolation below a real ridge.
    #[must_use]
    pub(crate) fn wall_solid_slices(&self, wall: &WallDef) -> Vec<WallSlice> {
        self.wall_slices(wall, WallSliceDetail::Collision)
    }

    pub(crate) fn wall_mesh_slices(&self, wall: &WallDef) -> Vec<WallSlice> {
        self.wall_slices(wall, WallSliceDetail::Mesh)
    }

    /// A mount uses the ordinary solid spans, except at an arch. The
    /// movement bands there can include empty air below the sloping soffit.
    pub(crate) fn wall_mount_slices(&self, wall: &WallDef) -> Vec<WallSlice> {
        if wall.openings.iter().any(|opening| opening.shape.is_arch()) {
            self.wall_mesh_slices(wall)
        } else {
            self.wall_solid_slices(wall)
        }
    }

    /// Vertical clearance across the part of a footprint on this face.
    /// Solid boxes store the maximum across both sides, not the lowest
    /// point on the side actually supporting a sign or housing.
    pub(crate) fn wall_face_limits(
        &self,
        wall: &WallDef,
        slice: &WallSlice,
        positive: bool,
        [left, right]: [f32; 2],
    ) -> Option<[f32; 2]> {
        let start = left.max(slice.start);
        let end = right.min(slice.end);
        if end <= start {
            return None;
        }
        let bottom = slice.bottom_at(start).max(slice.bottom_at(end));
        let mut top = slice.top;
        if wall.height.is_none() {
            let (x, z) = wall.min_corner();
            let across = if positive { wall.thickness() } else { 0.0 };
            let owner = f32::midpoint(slice.start, slice.end);
            for offset in [start, end] {
                let (px, pz) = match wall.axis() {
                    WallAxis::X => (x + offset, z + across),
                    WallAxis::Z => (x + across, z + offset),
                };
                top = top.min(self.wall_span_ceiling(wall, owner, px, pz));
            }
        }
        Some([bottom, top])
    }

    /// The entire back must touch solid geometry. A profile break or a jamb
    /// may split a continuous lintel into several ordered support intervals.
    pub(crate) fn wall_supports_footprint(
        &self,
        wall: &WallDef,
        slices: &[WallSlice],
        positive: bool,
        span: [f32; 2],
        vertical: [f32; 2],
    ) -> bool {
        const EPSILON: f32 = 0.00001;
        let [left, right] = span;
        let [low, high] = vertical;
        if !(left < right && low < high && left >= -EPSILON && right <= wall.length() + EPSILON) {
            return false;
        }
        let mut edge = left;
        for slice in slices {
            if slice.start > edge + EPSILON {
                break;
            }
            if slice.end > edge
                && let Some([bottom, top]) = self.wall_face_limits(wall, slice, positive, span)
                && bottom <= low + EPSILON
                && top >= high - EPSILON
            {
                edge = slice.end;
                if edge >= right - EPSILON {
                    return true;
                }
            }
        }
        false
    }

    /// Whether a new rectangular cut fits the wall's supported height across its full width.
    pub(crate) fn wall_contains_rectangular_opening(
        &self,
        wall: &WallDef,
        opening: &WallOpeningDef,
    ) -> bool {
        opening.shape.is_rectangle()
            && self.rectangular_opening_fit(wall, opening) == OpeningFit::Full
    }

    /// Preserve the historical endpoint clamp first, even when the roof
    /// rises above both endpoints in the middle. Then test each owner's
    /// actual interval. A room on the other side cannot lend extra height.
    pub(crate) fn rectangular_opening_fit(
        &self,
        wall: &WallDef,
        opening: &WallOpeningDef,
    ) -> OpeningFit {
        self.rectangular_fit(wall, opening, Self::wall_height_range)
    }

    /// Barricades use the historical clear centre span, including both
    /// jambs. Their boards mount inside, unlike a full-depth pane.
    pub(super) fn wall_supports_board_span(
        &self,
        wall: &WallDef,
        opening: &WallOpeningDef,
    ) -> bool {
        opening.shape.is_rectangle()
            && self.rectangular_fit(wall, opening, Self::wall_span_tops) == OpeningFit::Full
    }

    fn rectangular_fit(
        &self,
        wall: &WallDef,
        opening: &WallOpeningDef,
        span: impl Fn(&Self, &WallDef, f32, f32) -> Option<[f32; 2]>,
    ) -> OpeningFit {
        let length = wall.length();
        let breaks = self.wall_profile_breaks(wall);
        let top_at = |offset| wall_top_at(wall, || self.clear_ceiling_height_along(wall, offset));
        let base = wall_slice_base(wall.y, length, &breaks, &top_at);
        let Some(cut) = clamp_wall_opening(opening, length, base, &top_at) else {
            return OpeningFit::Missing;
        };
        let required_top = opening.top(wall.y);
        let mut full = cut.end - cut.start + WALL_SLICE_EPS >= opening.width
            && cut.top + WALL_SLICE_EPS >= required_top;
        let mut any = false;
        let mut start = cut.start;
        for end in breaks
            .into_iter()
            .filter(|at| *at > cut.start && *at < cut.end)
            .chain(std::iter::once(cut.end))
        {
            let [left, right] =
                span(self, wall, start, end).unwrap_or_else(|| [top_at(start), top_at(end)]);
            any |= left.max(right) > cut.bottom + WALL_SLICE_EPS;
            full &= left.min(right) + WALL_SLICE_EPS >= required_top;
            start = end;
        }
        if !any {
            OpeningFit::Missing
        } else if full {
            OpeningFit::Full
        } else {
            OpeningFit::Partial
        }
    }

    fn wall_slices(&self, wall: &WallDef, detail: WallSliceDetail) -> Vec<WallSlice> {
        let breaks = self.wall_breaks(wall, matches!(detail, WallSliceDetail::Mesh));
        wall_solid_slices_with_span_maximum(
            wall,
            |offset| self.clear_ceiling_height_along(wall, offset),
            &breaks,
            |start, end| {
                self.wall_height_range(wall, start, end)
                    .map(|[_, maximum]| maximum)
            },
            detail,
        )
    }

    pub(crate) fn wall_span_tops(&self, wall: &WallDef, start: f32, end: f32) -> Option<[f32; 2]> {
        if let Some(height) = wall.height {
            return Some([wall.y + height; 2]);
        }
        let room = self.wall_ceiling_room(wall, f32::midpoint(start, end))?;
        Some([start, end].map(|offset| {
            let (x, z) = wall_point(wall, offset);
            wall.y + wall.clearance_in(room, x, z)
        }))
    }

    /// The centreline suffices along a pitch. A parallel ridge can fall
    /// inside the thickness instead. Keep its maximum for conservative
    /// boxes and the lower face for checking full aperture clearance.
    fn wall_height_range(&self, wall: &WallDef, start: f32, end: f32) -> Option<[f32; 2]> {
        if let Some(height) = wall.height {
            return Some([wall.y + height; 2]);
        }
        let mid = f32::midpoint(start, end);
        let room = self.wall_ceiling_room(wall, mid)?;
        let Some(ridge) = room
            .ridge_across()
            .filter(|_| room.ceiling.ridge_axis() == Some(wall.axis()))
        else {
            let [first, last] = [start, end].map(|offset| {
                let (x, z) = wall_point(wall, offset);
                wall.y + wall.clearance_in(room, x, z)
            });
            return Some([first.min(last), first.max(last)]);
        };
        let (x, z) = wall.min_corner();
        let lo = match wall.axis() {
            WallAxis::X => z,
            WallAxis::Z => x,
        };
        let hi = lo + wall.thickness();
        let y = |t| {
            wall.y
                + match wall.axis() {
                    WallAxis::X => wall.clearance_in(room, x + mid, t),
                    WallAxis::Z => wall.clearance_in(room, t, z + mid),
                }
        };
        Some([y(lo).min(y(hi)), y(ridge.max(lo).min(hi))])
    }

    /// A straight top band must fit the carrier as well as its adjacent
    /// room. A taller room across the wall cannot lift it past the roof.
    pub(super) fn wall_band_top(&self, wall: &WallDef, adjacent: f32) -> f32 {
        if let Some(height) = wall.height {
            return wall.y + height;
        }
        let mut top = adjacent;
        let mut start = 0.0;
        for end in self
            .wall_profile_breaks(wall)
            .into_iter()
            .chain(std::iter::once(wall.length()))
        {
            if let Some([low, _]) = self.wall_height_range(wall, start, end) {
                top = top.min(low);
            }
            start = end;
        }
        top
    }

    /// Resolve a roof once along a span, including both boundary vertices.
    /// The thickness coordinate can put a face outside the owning footprint.
    pub(crate) fn wall_span_ceiling(
        &self,
        wall: &WallDef,
        owner_offset: f32,
        x: f32,
        z: f32,
    ) -> f32 {
        self.wall_ceiling_room(wall, owner_offset).map_or_else(
            || self.wall_ceiling_y_at(wall, x, z),
            |room| room.ceiling_y_at(x, z),
        )
    }

    pub(crate) fn wall_slice_follows_ceiling(&self, wall: &WallDef, slice: &WallSlice) -> bool {
        if wall.height.is_some() {
            return false;
        }
        let ends = self
            .wall_height_range(wall, slice.start, slice.end)
            .unwrap_or_else(|| {
                [slice.start, slice.end]
                    .map(|at| wall.y + self.clear_ceiling_height_along(wall, at))
            });
        slice.top >= ends[0].max(ends[1]) - WALL_SLICE_EPS
    }

    /// Count the profile spans used for emission, then account for contacts
    /// between them. A solid movement box can cover several lintel facets.
    pub(super) fn wall_mesh_quads(&self, walls: &[WallDef]) -> u64 {
        let mut quads = 0_u64;
        let mut spans = Vec::new();
        for wall in walls {
            let (x, z) = wall.min_corner();
            for slice in self.wall_mesh_slices(wall) {
                quads = quads.saturating_add(self.wall_slice_quads(wall, &slice));
                if quads > super::MAX_LEVEL_VERTICES / 6 {
                    return quads;
                }
                let (left, right, near, far) = match wall.axis() {
                    WallAxis::X => (x + slice.start, x + slice.end, z, z + wall.thickness()),
                    WallAxis::Z => (x, x + wall.thickness(), z + slice.start, z + slice.end),
                };
                if let Some(bounds) = ArchitectureBox::from_corners(
                    [left, slice.bottom, near],
                    [right, slice.top, far],
                ) {
                    spans.push(Aabb {
                        min: bounds.min,
                        max: bounds.max,
                    });
                }
            }
        }
        wall_contact_quads(&mut spans, quads)
    }

    /// Allow for both ends and both possible horizontal faces of each
    /// interval. Partial cuts can switch between a sill and the ceiling.
    /// A sloping arch underside can also cross the roof within a facet.
    fn wall_slice_quads(&self, wall: &WallDef, slice: &WallSlice) -> u64 {
        let mid = f32::midpoint(slice.start, slice.end);
        let (x, z) = wall.min_corner();
        let low = match wall.axis() {
            WallAxis::X => z,
            WallAxis::Z => x,
        };
        let high = low + wall.thickness();
        let across = self
            .wall_cross_breaks(wall, mid)
            .into_iter()
            .flatten()
            .filter(|&at| at > low && at < high)
            .fold(1_u64, |count, _| count.saturating_add(1));
        let partial = wall.height.is_none() && !self.wall_slice_follows_ceiling(wall, slice);
        let pieces = if partial { 2_u64 } else { 1 };
        let long = u64::from(wall_segments(slice.end - slice.start))
            .saturating_mul(2)
            .saturating_mul(pieces);
        let ends = across.saturating_mul(2).saturating_mul(pieces);
        let caps = if wall.height.is_none() && slice.sloped_bottom.is_some() {
            across.saturating_mul(3).saturating_add(1)
        } else {
            2
        };
        long.saturating_add(ends).saturating_add(caps)
    }

    /// A cross section can run through a ridge or through a clamped eave.
    pub(crate) fn wall_cross_breaks(&self, wall: &WallDef, owner_offset: f32) -> Option<[f32; 3]> {
        if wall.height.is_some() {
            return None;
        }
        let room = self.wall_ceiling_room(wall, owner_offset)?;
        if room.ceiling.ridge_axis()? != wall.axis() {
            return None;
        }
        let (x0, x1, z0, z1) = room.bounds();
        let ridge = room.ridge_across()?;
        Some(match wall.axis() {
            WallAxis::X => [z0, ridge, z1],
            WallAxis::Z => [x0, ridge, x1],
        })
    }

    /// World Y of the ceiling above a point given as a distance along a wall.
    #[must_use]
    pub fn ceiling_y_along(&self, wall: &WallDef, offset: f32) -> f32 {
        let (x, z) = wall_point(wall, offset);
        self.wall_ceiling_y_at(wall, x, z)
    }

    /// Length offsets where the wall's supported ceiling changes room or
    /// crosses a gable ridge, so each solid slice stays within one linear span.
    #[must_use]
    pub fn wall_profile_breaks(&self, wall: &WallDef) -> Vec<f32> {
        self.wall_breaks(wall, false)
    }

    // Endpoints suffice for a conservative maximum over a clamped eave.
    // The mesh needs the kink as well, including the end of a corner return.
    fn wall_breaks(&self, wall: &WallDef, include_eaves: bool) -> Vec<f32> {
        let length = wall.length();
        if !length.is_finite() || length <= 0.0 {
            return Vec::new();
        }
        let axis = wall.axis();
        let mut candidates = vec![0.0, length];
        let mut first_contact = f32::INFINITY;
        let mut last_contact = f32::NEG_INFINITY;
        let mut first_supported = f32::INFINITY;
        let mut last_supported = f32::NEG_INFINITY;
        for room in self.rooms {
            let Some((start, end)) = wall_room_contact(wall, room) else {
                continue;
            };
            candidates.extend([start, end]);
            if !room.ceiling.is_open() {
                first_contact = first_contact.min(start);
                last_contact = last_contact.max(end);
                if wall.on_storey(room) {
                    first_supported = first_supported.min(start);
                    last_supported = last_supported.max(end);
                }
            }
            if room
                .ceiling
                .ridge_axis()
                .is_some_and(|ridge_axis| ridge_axis != axis)
                && let Some(ridge) = room.ridge_across()
            {
                let offset = match axis {
                    WallAxis::X => ridge - wall.length_origin().0,
                    WallAxis::Z => ridge - wall.length_origin().1,
                };
                if offset > start && offset < end {
                    candidates.push(offset);
                }
            }
        }
        candidates.extend([
            first_contact - wall.thickness(),
            last_contact + wall.thickness(),
            first_supported - wall.thickness(),
            last_supported + wall.thickness(),
        ]);
        candidates.retain(|offset| offset.is_finite() && *offset >= 0.0 && *offset <= length);
        candidates.sort_by(f32::total_cmp);
        candidates.dedup_by(|left, right| (*left - *right).abs() <= WALL_SLICE_EPS);
        let mut breaks = Vec::new();
        for span in candidates.windows(3) {
            let &[before, offset, after] = span else {
                continue;
            };
            let left = self.wall_ceiling_room(wall, f32::midpoint(before, offset));
            let right = self.wall_ceiling_room(wall, f32::midpoint(offset, after));
            let same_owner = match (left, right) {
                (Some(first), Some(second)) => std::ptr::eq(first, second),
                (None, None) => true,
                (Some(_), None) | (None, Some(_)) => false,
            };
            let slope_changes = left.is_some_and(|room| {
                if room.ceiling.ridge_axis().is_none_or(|ridge| ridge == axis) {
                    return false;
                }
                let (x0, x1, z0, z1) = room.bounds();
                let (world, low, high) = match axis {
                    WallAxis::X => (wall.length_origin().0 + offset, x0, x1),
                    WallAxis::Z => (wall.length_origin().1 + offset, z0, z1),
                };
                let here = |point: f32| (point - world).abs() <= WALL_SLICE_EPS;
                room.ridge_across().is_some_and(here)
                    || (include_eaves && (here(low) || here(high)))
            });
            if !same_owner || slope_changes {
                breaks.push(offset);
            }
        }
        breaks
    }

    /// True when the ceiling over `(x, z)` is a single horizontal plane.
    #[must_use]
    pub fn ceiling_is_flat_at(&self, x: f32, z: f32) -> bool {
        self.room_at(x, z).is_none_or(|room| room.ceiling.is_flat())
    }

    /// The snapped centre of one `align: "ceiling_grid"` ceiling decal, or `None`
    /// when the decal does not qualify for grid alignment.
    ///
    /// Qualification mirrors the fixture rule: a flat ceiling, inside a room whose
    /// resolved ceiling material declares a positive finite period, and a finite
    /// authored centre. The snap period is the material's visible panel module
    /// (`grid_metres`, falling back to `tile_metres` when the sheet paints one
    /// panel per repeat), and the snapped position is a panel **centre** in the
    /// room's ceiling tile frame.
    pub(crate) fn decal_grid_centre(
        &self,
        default_ceiling: &str,
        decal: &DecalDef,
        materials: &crate::engine::materials::MaterialTable,
    ) -> Option<(f32, f32)> {
        if !decal.follows_ceiling_grid() || !decal.x.is_finite() || !decal.z.is_finite() {
            return None;
        }
        if !self.ceiling_is_flat_at(decal.x, decal.z) {
            return None;
        }
        let room = self.room_at(decal.x, decal.z)?;
        let material_id = room
            .ceiling_material
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| default_ceiling.trim());
        let entry = materials.entry_of(material_id)?;
        // The visible panel module, which falls back to the sheet repeat for a
        // sheet that paints one panel per tile; a vent should sit inside one
        // panel, not straddle the T-bar between four.
        let period = if entry.grid_metres.is_finite() && entry.grid_metres > 0.0 {
            entry.grid_metres
        } else {
            entry.tile_metres
        };
        if !period.is_finite() || period <= 0.0 {
            return None;
        }
        let half = period * 0.5;
        let snap = |value: f32| period.mul_add(((value - half) / period).round(), half);
        let (local_x, local_z) = room.ceiling_tile_local(decal.x, decal.z);
        Some(room.ceiling_tile_world(snap(local_x), snap(local_z)))
    }

    pub(super) fn decal_rotation(&self, decal: &DecalDef) -> f32 {
        if !decal.follows_ceiling_grid() || !decal.rotation_degrees.is_finite() {
            return decal.rotation_degrees;
        }
        self.room_at(decal.x, decal.z)
            .map_or(decal.rotation_degrees, |room| {
                let (_, _, rotation) = room.ceiling_tile_frame();
                decal.rotation_degrees + rotation
            })
    }

    /// Corners on the actual receiver at this snapshot's centre, without
    /// the depth offset applied by presentation and editor picking.
    pub(crate) fn decal_receiver(&self, decal: &DecalDef) -> Option<[[f32; 3]; 4]> {
        let mut points = decal_quad_points_rotated(decal, self.decal_rotation(decal))?;
        for [x, y, z] in &mut points {
            if decal.surface == DecalSurface::Floor {
                *y = self.floor_y_at(*x, *z).unwrap_or(*y);
            } else if decal.surface.is_ceiling() {
                *y = self.ceiling_y_at(*x, *z);
            }
            if !y.is_finite() {
                return None;
            }
        }
        Some(points)
    }

    pub(crate) fn check_decal_receiver(
        &self,
        index: usize,
        decal: &DecalDef,
    ) -> Result<(), String> {
        if !decal.surface.is_horizontal() {
            return Ok(());
        }
        if decal.surface.is_ceiling() && !self.ceiling_is_flat_at(decal.x, decal.z) {
            return Err(format!(
                "Ceiling decal {index} targets a gable ceiling; sloped ceiling decals are not supported"
            ));
        }
        let points = self
            .decal_receiver(decal)
            .ok_or_else(|| format!("Decal {index} cannot be projected onto a finite receiver"))?;
        let (low, high) = points.iter().fold((f32::MAX, f32::MIN), |(low, high), p| {
            (low.min(p[1]), high.max(p[1]))
        });
        // Compare absolute heights so a representable upper limit such as
        // 4.05 m remains inclusive when subtraction rounds the spread up.
        if high - low > 0.05 && high > low + 0.05 {
            return Err(format!(
                "Decal {index} spans a floor or ceiling height change ({low:.2} m to {high:.2} m); \
                 place it entirely on one surface"
            ));
        }
        Ok(())
    }

    /// All ownership changes on either side of a floor or flight edge.
    pub(crate) fn edge_cuts(&self, edge: FloorEdge) -> Vec<f32> {
        let mut knots = vec![edge.span.0, edge.span.1];
        let meeting = |bounds| {
            edge.contact(bounds, false)
                .or_else(|| edge.contact(bounds, true))
        };
        for bounds in self
            .rooms
            .iter()
            .map(RoomDef::bounds)
            .chain(self.regions.iter().map(FloorRegionDef::bounds))
            .chain(self.ramps.iter().map(RampDef::bounds))
            .chain(self.stairs.iter().map(StairDef::bounds))
        {
            if let Some(span) = meeting(bounds) {
                knots.extend(<[f32; 2]>::from(span));
            }
        }
        knots.sort_by(f32::total_cmp);
        knots.dedup();
        knots
    }

    /// Resolve one side of an interval between consecutive edge cuts.
    /// Both limits belong to the same surface, even at a nosing, a shared
    /// inclusive endpoint or a crossing slope.
    fn edge_profile(&self, edge: FloorEdge, positive: bool, base: f32) -> Option<AdjoiningFloor> {
        let meets = |bounds| edge.contact(bounds, positive).is_some();
        // The plan alone cannot attach the end of a flight to a different
        // storey. An open edge stays open unless this carrier continues.
        let room = self.rooms.iter().find(|room| {
            (room.floor_y - base).abs() <= STAIR_CONTACT_EPS_M && meets(room.bounds())
        })?;
        let floor = room.floor_y;
        if let Some(ramp) = self.ramps.iter().rev().find(|r| meets(r.bounds())) {
            let y = |at| {
                let (x, z) = edge.point(at);
                floor + ramp.offset_at(x, z)
            };
            return Some(AdjoiningFloor::Surface(FloorProfile {
                heights: (y(edge.span.0), y(edge.span.1)),
                flight: true,
            }));
        }
        if let Some(stair) = self
            .stairs
            .iter()
            .rev()
            .find(|s| meets(s.bounds()) && self.stair_supported_in(s, room))
        {
            let surface = stair.surface();
            if surface.axis() == edge.along {
                return Some(AdjoiningFloor::Treads(surface, floor));
            }
            let step = surface.tread_beside(edge.at, positive);
            return Some(AdjoiningFloor::Surface(FloorProfile::flight(
                floor + surface.tread_offset(step),
            )));
        }
        let height = floor
            + self
                .regions
                .iter()
                .rev()
                .find(|r| meets(r.bounds()))
                .map_or(0.0, FloorRegionDef::offset);
        Some(AdjoiningFloor::Surface(FloorProfile {
            heights: (height, height),
            flight: false,
        }))
    }

    fn neighbours(
        &self,
        edge: FloorEdge,
        positive: bool,
        base: f32,
        mut visit: impl FnMut(FloorEdge, Option<AdjoiningFloor>),
    ) {
        for &pair in self.edge_cuts(edge).array_windows::<2>() {
            let span = FloorEdge {
                span: pair.into(),
                ..edge
            };
            visit(span, self.edge_profile(span, positive, base));
        }
    }

    /// Count the top, nosings and exposed spans without walking an
    /// untrusted number of steps. For two adjacent staircases each
    /// additional nosing on either side introduces at most one new face.
    pub(super) fn flight_quads(
        &self,
        part: FlightPart,
        floor: f32,
        stair: Option<StairSurface>,
    ) -> u64 {
        let treads = |surface: StairSurface, span| {
            let range = surface.treads_in(span);
            u64::from(range.end().saturating_sub(*range.start())).saturating_add(1)
        };
        let area = part.area;
        let mut quads = stair.map_or_else(
            || {
                u64::from(surface_cells(area.x1 - area.x0))
                    .saturating_mul(u64::from(surface_cells(area.z1 - area.z0)))
            },
            // Each tread has a top, a riser, an underside and up to four
            // backing edges. The surrounding carrier splits by footprint.
            |surface| treads(surface, area.spans(surface.axis()).0).saturating_mul(7),
        );
        // Four strips of carrier and, on a ramp, one sloping prism.
        // Each has a bottom and at most four exposed sides.
        quads = quads.saturating_add(if stair.is_some() { 20 } else { 25 });
        for along in [WallAxis::X, WallAxis::Z] {
            let (span, (low, high)) = area.spans(along);
            for ((positive, at), edge) in [(false, low), (true, high)]
                .into_iter()
                .zip(part.edges(along.perpendicular()))
            {
                if !edge {
                    continue;
                }
                if let Some(own) = stair.filter(|s| s.axis() == along) {
                    quads = quads.saturating_add(treads(own, span).saturating_sub(1));
                }
                self.neighbours(
                    FloorEdge { along, at, span },
                    positive,
                    floor,
                    |interval, neighbour| {
                        let count = match neighbour {
                            Some(AdjoiningFloor::Treads(surface, _)) => {
                                treads(surface, interval.span)
                            }
                            // A sloping edge can cross the carrier and expose
                            // a separate part on each side of the crossing.
                            Some(AdjoiningFloor::Surface(profile))
                                if !profile.flight && stair.is_none() =>
                            {
                                2
                            }
                            _ => 1,
                        };
                        quads = quads.saturating_add(count);
                    },
                );
            }
        }
        quads
    }

    /// Split only at real neighbours' treads. Hidden flights never expand
    /// a room boundary or allocate a list proportional to their step counts.
    pub(crate) fn flight_edge_profiles(
        &self,
        edge: FloorEdge,
        positive: bool,
        base: f32,
        mut visit: impl FnMut((f32, f32), Option<FloorProfile>),
    ) {
        self.neighbours(
            edge,
            positive,
            base,
            |interval, neighbour| match neighbour {
                None => visit(interval.span, None),
                Some(AdjoiningFloor::Surface(profile)) => visit(interval.span, Some(profile)),
                Some(AdjoiningFloor::Treads(surface, floor)) => {
                    for step in surface.treads_in(interval.span) {
                        let (start, end) = surface.tread_span(step);
                        let span = (start.max(interval.span.0), end.min(interval.span.1));
                        if span.0 < span.1 {
                            visit(
                                span,
                                Some(FloorProfile::flight(floor + surface.tread_offset(step))),
                            );
                        }
                    }
                }
            },
        );
    }

    pub(crate) fn edge_has_room(&self, edge: FloorEdge, floor: f32, positive: bool) -> bool {
        self.rooms.iter().any(|room| {
            (room.floor_y - floor).abs() <= f32::EPSILON
                && edge.contact(room.bounds(), positive).is_some()
        })
    }

    // With exact region boundaries a positive intersection owns the
    // whole cell. Even adjacent representable values need no rounded
    // midpoint on a shared, inclusive edge.
    pub(crate) fn region_in_cell(
        &self,
        (x0, x1, z0, z1): (f32, f32, f32, f32),
    ) -> Option<&'a FloorRegionDef> {
        self.indexed_region_in_cell((x0, x1, z0, z1))
            .map(|(_, region)| region)
    }

    pub(crate) fn indexed_region_in_cell(
        &self,
        (x0, x1, z0, z1): (f32, f32, f32, f32),
    ) -> Option<(usize, &'a FloorRegionDef)> {
        self.regions.iter().enumerate().rev().find(|(_, region)| {
            let (left, right, near, far) = region.bounds();
            left < x1 && right > x0 && near < z1 && far > z0
        })
    }

    pub(crate) fn ramp_in_cell(&self, cell: FloorRect) -> Option<(usize, &'a RampDef)> {
        self.ramps
            .iter()
            .enumerate()
            .rev()
            .find(|(_, ramp)| cell.intersection(FloorRect::new(ramp.bounds())).is_some())
    }

    pub(crate) fn stair_in_cell(&self, room: &RoomDef, cell: FloorRect) -> Option<&'a StairDef> {
        self.stairs.iter().rev().find(|stair| {
            cell.intersection(FloorRect::new(stair.bounds())).is_some()
                && self.stair_supported_in(stair, room)
        })
    }

    /// Floor patches overlapping `room`, in authored order.
    #[must_use]
    pub fn patches_for_room(&self, room: &RoomDef) -> Vec<&'a FloorPatchDef> {
        let (x0, x1, z0, z1) = room.bounds();
        self.patches
            .iter()
            .filter(|patch| {
                let (px0, px1, pz0, pz1) = (
                    patch.x.min(patch.x + patch.width),
                    patch.x.max(patch.x + patch.width),
                    patch.z.min(patch.z + patch.depth),
                    patch.z.max(patch.z + patch.depth),
                );
                px1 > x0 && px0 < x1 && pz1 > z0 && pz0 < z1
            })
            .collect()
    }

    /// The resolved floor grid of one room: cut positions and per-cell offsets.
    #[must_use]
    pub fn floor_grid(&self, room: &RoomDef) -> RoomFloorGrid {
        let cuts = self.floor_cuts(room, std::iter::empty());
        let zs = cuts.z_lines(room.x, room.x + room.width);
        self.grid_offsets(cuts.xs, zs)
    }

    /// Acoustic prisms already stop at flight and region boundaries. Only
    /// the finish grid is needed when splitting one for material sampling.
    pub(in crate::engine) fn finish_grid(&self, room: &RoomDef) -> RoomFloorGrid {
        let surfaces = Self {
            stairs: &[],
            ramps: &[],
            ..*self
        };
        surfaces.floor_grid(room)
    }

    pub(crate) fn floor_bands(
        &self,
        room: &RoomDef,
        extra: impl Iterator<Item = (f32, f32, f32, f32)>,
    ) -> impl Iterator<Item = RoomFloorGrid> {
        self.floor_cuts(room, extra)
            .bands()
            .map(|(xs, zs)| self.grid_offsets(xs, zs))
    }

    pub(super) fn floor_cuts(
        &self,
        room: &RoomDef,
        extra_cuts: impl Iterator<Item = (f32, f32, f32, f32)>,
    ) -> FloorCuts {
        let cells_x = surface_cells(room.width.abs());
        let mut edges_x: Vec<f32> = Vec::new();
        let mut edges_z: Vec<f32> = Vec::new();
        for patch in self.patches_for_room(room) {
            edges_x.push(patch.x);
            edges_x.push(patch.x + patch.width);
            edges_z.push(patch.z);
            edges_z.push(patch.z + patch.depth);
        }
        // Preserve every actual height or support transition, even when
        // the cosmetic lattice would weld it to a nearby line.
        let mut support_x = Vec::new();
        let mut support_z = Vec::new();
        let boundaries = self
            .regions_for_room(room)
            .into_iter()
            .map(FloorRegionDef::bounds)
            .chain(extra_cuts);
        for (x0, x1, z0, z1) in boundaries {
            support_x.extend([x0, x1]);
            support_z.extend([z0, z1]);
        }
        let flights: Vec<_> = self
            .ramps_for_room(room)
            .into_iter()
            .map(RampDef::bounds)
            .chain(self.stairs_for_room(room).into_iter().map(StairDef::bounds))
            .map(FloorRect::new)
            .collect();
        for f in &flights {
            support_x.extend([f.x0, f.x1]);
        }
        FloorCuts {
            xs: floor_axis(room.x, room.width, cells_x, &edges_x, support_x),
            z: room.z,
            depth: room.depth,
            paint_z: edges_z,
            support_z,
            flights,
        }
    }

    fn grid_offsets(&self, xs: Vec<f32>, zs: Vec<f32>) -> RoomFloorGrid {
        let mut offsets = Vec::with_capacity(
            xs.len()
                .saturating_sub(1)
                .saturating_mul(zs.len().saturating_sub(1)),
        );
        for z_span in zs.windows(2) {
            let &[z0, z1] = z_span else {
                continue;
            };
            for x_span in xs.windows(2) {
                let &[x0, x1] = x_span else {
                    continue;
                };
                offsets.push(
                    self.region_in_cell((x0, x1, z0, z1))
                        .map_or(0.0, FloorRegionDef::offset),
                );
            }
        }
        RoomFloorGrid { xs, zs, offsets }
    }

    /// Floor regions that overlap `room`, in authored order.
    #[must_use]
    pub fn regions_for_room(&self, room: &RoomDef) -> Vec<&'a FloorRegionDef> {
        let (x0, x1, z0, z1) = room.bounds();
        self.regions
            .iter()
            .filter(|region| {
                let (rx0, rx1, rz0, rz1) = region.bounds();
                rx1 > x0 && rx0 < x1 && rz1 > z0 && rz0 < z1
            })
            .collect()
    }

    /// Ramps whose footprint overlaps `room`, in authored order.
    #[must_use]
    pub fn ramps_for_room(&self, room: &RoomDef) -> Vec<&'a RampDef> {
        let (x0, x1, z0, z1) = room.bounds();
        self.ramps
            .iter()
            .filter(|ramp| {
                let (rx0, rx1, rz0, rz1) = ramp.bounds();
                rx1 > x0 && rx0 < x1 && rz1 > z0 && rz0 < z1
            })
            .collect()
    }

    /// Staircases whose footprint overlaps `room`, in authored order.
    #[must_use]
    pub fn stairs_for_room(&self, room: &RoomDef) -> Vec<&'a StairDef> {
        self.stairs
            .iter()
            .filter(|s| self.stair_supported_in(s, room))
            .collect()
    }

    fn stair_supported_in(&self, stair: &StairDef, room: &RoomDef) -> bool {
        let Some(overlap) =
            FloorRect::new(room.bounds()).intersection(FloorRect::new(stair.bounds()))
        else {
            return false;
        };
        (overlap.x1 - overlap.x0 > STAIR_CONTACT_EPS_M
            && overlap.z1 - overlap.z0 > STAIR_CONTACT_EPS_M)
            || self.stair_room(stair).is_some_and(|(_, owner)| {
                (owner.floor_y - room.floor_y).abs() <= STAIR_CONTACT_EPS_M
            })
    }

    /// Use the cell for footprint ownership. A point clamped between two
    /// adjacent floats could otherwise select either inclusive endpoint.
    pub(super) fn cell_height(&self, room: &RoomDef, cell: FloorRect, x: f32, z: f32) -> f32 {
        let offset = if let Some((_, ramp)) = self.ramp_in_cell(cell) {
            ramp.offset_at(x, z)
        } else if let Some(stair) = self.stair_in_cell(room, cell) {
            let surface = stair.surface();
            let (run, _) = cell.spans(surface.axis());
            let at = match surface.axis() {
                WallAxis::X => x,
                WallAxis::Z => z,
            };
            if at <= run.0 || at >= run.1 {
                surface.tread_offset(surface.tread_beside(at, at <= run.0))
            } else {
                stair.offset_at(x, z)
            }
        } else {
            self.region_in_cell((cell.x0, cell.x1, cell.z0, cell.z1))
                .map_or(0.0, FloorRegionDef::offset)
        };
        room.floor_y + offset
    }

    /// Ceiling grid positions with an extra cut at a gable ridge.
    #[must_use]
    pub fn ceiling_grid(&self, room: &RoomDef) -> (Vec<f32>, Vec<f32>) {
        let cells_x = surface_cells(room.width.abs());
        let cells_z = surface_cells(room.depth.abs());
        let mut xs = axis_positions(room.x, room.width, cells_x);
        let mut zs = axis_positions(room.z, room.depth, cells_z);
        if let Some(ridge) = room.ridge_across() {
            match room.ceiling.ridge_axis() {
                Some(WallAxis::X) => insert_cut(&mut zs, ridge, room.z, room.depth),
                Some(WallAxis::Z) => insert_cut(&mut xs, ridge, room.x, room.width),
                None => {}
            }
        }
        (xs, zs)
    }
}

/// World `(x, z)` of a point at a distance along a wall's length axis.
#[must_use]
pub fn wall_point(wall: &WallDef, offset: f32) -> (f32, f32) {
    let (origin_x, origin_z) = wall.length_origin();
    match wall.axis() {
        WallAxis::X => (
            origin_x + offset,
            f32::midpoint(wall.z, wall.z + wall.depth),
        ),
        WallAxis::Z => (
            f32::midpoint(wall.x, wall.x + wall.width),
            origin_z + offset,
        ),
    }
}

/// Evenly spaced surface positions, `cells + 1` values.
///
/// Every call site passes a bounded surface cell count, capped at
/// 12 subdivisions, so `index` and `cells` both stay
/// far below `f32`'s exact-integer limit of 2^24.
#[must_use]
pub fn axis_positions(origin: f32, extent: f32, cells: u32) -> Vec<f32> {
    if cells == 0 {
        return vec![origin];
    }
    #[expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "Surface axes are capped at 12 cells, so interpolation indices are exact in f32."
    )]
    let position = |index: u32| origin + extent * (index as f32) / (cells as f32);
    (0..=cells).map(position).collect()
}

/// Tolerance used when merging floor cut lines and matching patch edges.
pub const FLOOR_CUT_EPS: f32 = 1e-3;

/// Surface positions at the lighting resolution plus every supplied edge that
/// falls strictly inside the surface.
#[must_use]
pub fn cut_positions(origin: f32, extent: f32, cells: u32, edges: &[f32]) -> Vec<f32> {
    let mut positions = axis_positions(origin, extent, cells);
    let (low, high) = (origin + FLOOR_CUT_EPS, origin + extent - FLOOR_CUT_EPS);
    for edge in edges {
        if !edge.is_finite() || *edge <= low || *edge >= high {
            continue;
        }
        positions.push(*edge);
    }
    positions.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    positions.dedup_by(|a, b| (*a - *b).abs() <= FLOOR_CUT_EPS);
    positions
}

fn floor_axis(
    origin: f32,
    extent: f32,
    cells: u32,
    paint: &[f32],
    mut exact: Vec<f32>,
) -> Vec<f32> {
    let mut axis = cut_positions(origin, extent, cells, paint);
    let end = origin + extent;
    exact.retain(|p| *p > origin && *p < end);
    exact.extend([origin, end]);
    exact.sort_by(f32::total_cmp);
    axis.retain(|point| {
        let first = exact.partition_point(|edge| *edge < *point && *point - *edge > FLOOR_CUT_EPS);
        exact
            .get(first)
            .is_none_or(|edge| (*point - *edge).abs() > FLOOR_CUT_EPS)
    });
    axis.extend(exact);
    axis.sort_by(f32::total_cmp);
    axis.dedup();
    axis
}

/// Inserts one extra cut position into a surface axis when it is strictly
/// inside the span.
fn insert_cut(positions: &mut Vec<f32>, at: f32, origin: f32, extent: f32) {
    let (low, high) = (origin + FLOOR_CUT_EPS, origin + extent - FLOOR_CUT_EPS);
    if !at.is_finite() || at <= low || at >= high {
        return;
    }
    positions.push(at);
    positions.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    positions.dedup_by(|a, b| (*a - *b).abs() <= FLOOR_CUT_EPS);
}
