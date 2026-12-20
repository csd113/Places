//! Conservative recovery caps for verified open joins between real charts.
//!
//! Only the added recovery target uses this field. Physical transport, moment,
//! authored room identity, and probe recovery retain their original inputs.

use std::collections::BTreeMap;

use super::bake::{LevelLighting, RoomLighting};
use super::lightmap::{Chart, LightmapPatch, PatchKind};
use super::tuning::ROOM_EDGE_EPS_M;
use crate::engine::spatial::Aabb;

/// Physical width within which chart ownership cannot establish an isolated
/// recovery baseline. Away from a certified join use the usual room target.
const REACH_M: f32 = 0.75;
const AIR_HEIGHT_M: f32 = 1.6;
// Covers rounding at clipped quad corners. A visible gap or step cannot
// certify a join.
const CHART_CORNER_EPS_M: f32 = 0.000_02;

#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Axis {
    X,
    Z,
}

impl Axis {
    const ALL: [Self; 2] = [Self::X, Self::Z];

    const fn separate(self, [x, _, z]: [f32; 3]) -> (f32, f32) {
        match self {
            Self::X => (x, z),
            Self::Z => (z, x),
        }
    }

    const fn point(self, across: f32, y: f32, along: f32) -> [f32; 3] {
        match self {
            Self::X => [across, y, along],
            Self::Z => [along, y, across],
        }
    }

    const fn room_span(self, room: &RoomLighting) -> [f32; 2] {
        match self {
            Self::X => [room.x0, room.x1],
            Self::Z => [room.z0, room.z1],
        }
    }
}

#[derive(Clone, Copy)]
struct Edge {
    room: usize,
    span: [f32; 2],
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Line {
    axis: Axis,
    across: u32,
    floor: u32,
}

impl Line {
    const fn across(self) -> f32 {
        f32::from_bits(self.across)
    }

    const fn floor(self) -> f32 {
        f32::from_bits(self.floor)
    }

    fn meets_trim(self, faces: &[(f32, Aabb)], along: f32) -> bool {
        let first = faces.partition_point(|(plane, _)| *plane < along - CHART_CORNER_EPS_M);
        let last = faces.partition_point(|(plane, _)| *plane <= along + CHART_CORNER_EPS_M);
        faces.get(first..last).is_some_and(|candidates| {
            candidates.iter().any(|(_, bounds)| {
                let (lo, _) = self.axis.separate(bounds.min);
                let (hi, _) = self.axis.separate(bounds.max);
                lo <= self.across() - REACH_M
                    && hi >= self.across() + REACH_M
                    && (bounds.min[1] - self.floor()).abs() <= CHART_CORNER_EPS_M
            })
        })
    }
}

struct Join {
    line: Line,
    along: [f32; 2],
    shared_end: [bool; 2],
    other: usize,
}

/// The relevant open floor spans for each room, including contacts with trim.
pub(super) struct FloorRecovery {
    per_room: BTreeMap<usize, Vec<Join>>,
}

impl FloorRecovery {
    pub(super) fn new(lighting: &LevelLighting, charts: &[(LightmapPatch, Chart)]) -> Self {
        let mut edges: BTreeMap<Line, [Vec<Edge>; 2]> = BTreeMap::new();
        let mut trim = Vec::new();
        for (patch, _) in charts {
            if let Some(bounds) = trim_bounds(patch)
                && bounds.max[1] > bounds.min[1]
            {
                for axis in Axis::ALL {
                    let (_, start) = axis.separate(bounds.min);
                    let (_, end) = axis.separate(bounds.max);
                    if end - start <= CHART_CORNER_EPS_M {
                        trim.push((start, bounds));
                    }
                }
            }
            let Some(bounds) = floor_bounds(patch) else {
                continue;
            };
            let Some(room) = patch.room else {
                continue;
            };
            let Some(volume) = lighting.rooms().get(room) else {
                continue;
            };
            let floor = patch.origin[1] + 0.0;
            if floor.to_bits() != (volume.floor_y + 0.0).to_bits() {
                continue;
            }
            for axis in Axis::ALL {
                let (across_min, along_min) = axis.separate(bounds.min);
                let (across_max, along_max) = axis.separate(bounds.max);
                if across_max - across_min < REACH_M - CHART_CORNER_EPS_M {
                    continue;
                }
                let authored = axis.room_span(volume);
                for (end, (actual, room_edge)) in [across_min, across_max]
                    .into_iter()
                    .zip(authored)
                    .enumerate()
                {
                    let across = (room_edge + 0.0).to_bits();
                    if (actual - room_edge).abs() <= CHART_CORNER_EPS_M
                        && let Some(side) = edges
                            .entry(Line {
                                axis,
                                across,
                                floor: floor.to_bits(),
                            })
                            .or_default()
                            .get_mut(end)
                    {
                        side.push(Edge {
                            room,
                            span: [along_min, along_max],
                        });
                    }
                }
            }
        }

        trim.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut per_room = BTreeMap::<usize, Vec<Join>>::new();
        for (line, [lower_edges, upper_edges]) in edges {
            let (Some(negative), Some(positive)) = (coalesce(upper_edges), coalesce(lower_edges))
            else {
                continue;
            };
            let mut neg = negative.iter().peekable();
            let mut pos = positive.iter().peekable();
            while let (Some(&left), Some(&right)) = (neg.peek(), pos.peek()) {
                let along = [
                    left.span[0].max(right.span[0]),
                    left.span[1].min(right.span[1]),
                ];
                if left.room != right.room && along[0] < along[1] {
                    for span in uncovered(lighting, line, along, left.room, right.room) {
                        // Only continuous trim can carry the cap to the edge.
                        // Keep the taper at blockers, gaps and staggered ends.
                        let shared_end = [
                            (left.span[0].min(right.span[0]) - span[0]).abs() <= CHART_CORNER_EPS_M
                                && line.meets_trim(&trim, span[0]),
                            (left.span[1].max(right.span[1]) - span[1]).abs() <= CHART_CORNER_EPS_M
                                && line.meets_trim(&trim, span[1]),
                        ];
                        for (owner, other) in [(left.room, right.room), (right.room, left.room)] {
                            per_room.entry(owner).or_default().push(Join {
                                line,
                                along: span,
                                shared_end,
                                other,
                            });
                        }
                    }
                }
                if left.span[1] <= right.span[1] {
                    let _advanced = neg.next();
                } else {
                    let _advanced = pos.next();
                }
            }
        }
        Self { per_room }
    }

    /// Prepare only nearby spans once per chart, rather than scanning the level
    /// during every recovery query in the texel loop.
    pub(super) fn for_patch(&self, patch: &LightmapPatch) -> PatchRecovery<'_> {
        if let Some(bounds) = trim_bounds(patch) {
            return PatchRecovery {
                trim: Some((self, bounds)),
                ..PatchRecovery::default()
            };
        }
        let Some(bounds) = floor_bounds(patch) else {
            return PatchRecovery::default();
        };
        let Some(joins) = patch.room.and_then(|room| self.per_room.get(&room)) else {
            return PatchRecovery::default();
        };
        PatchRecovery {
            trim: None,
            floors: joins
                .iter()
                .filter(|join| {
                    if join.line.floor != (patch.origin[1] + 0.0).to_bits() {
                        return false;
                    }
                    let (lo, start) = join.line.axis.separate(bounds.min);
                    let (hi, end) = join.line.axis.separate(bounds.max);
                    let edge = join.line.across();
                    lo < edge + REACH_M
                        && hi > edge - REACH_M
                        && start < join.along[1]
                        && end > join.along[0]
                })
                .collect(),
        }
    }
}

#[derive(Default)]
pub(super) struct PatchRecovery<'a> {
    floors: Vec<&'a Join>,
    trim: Option<(&'a FloorRecovery, Aabb)>,
}

impl Join {
    fn tangent_weight(&self, along: f32) -> f32 {
        let [start, end] = self.along;
        let [low, high] = self.shared_end;
        if along < start - CHART_CORNER_EPS_M || along > end + CHART_CORNER_EPS_M {
            return 0.0;
        }
        let left = if low { REACH_M } else { along - start };
        let right = if high { REACH_M } else { end - along };
        smooth_unit(left.min(right) / REACH_M)
    }

    // Trim has no single owner. The same chart must cross the room line
    // and touch a shared end of the open floor on this storey.
    fn touches_trim(&self, bounds: Aabb) -> bool {
        let (lo, start) = self.line.axis.separate(bounds.min);
        let (hi, end) = self.line.axis.separate(bounds.max);
        let edge = self.line.across();
        let floor = self.line.floor();
        lo <= edge - REACH_M
            && hi >= edge + REACH_M
            && bounds.min[1] >= floor - CHART_CORNER_EPS_M
            && bounds.max[1] <= floor + AIR_HEIGHT_M
            && ((self.shared_end[0] && (self.along[0] - end).abs() <= CHART_CORNER_EPS_M)
                || (self.shared_end[1] && (self.along[1] - start).abs() <= CHART_CORNER_EPS_M))
    }
}

impl PatchRecovery<'_> {
    pub(super) fn cap(
        &self,
        lighting: &LevelLighting,
        room: Option<usize>,
        point: [f32; 3],
        air: [f32; 3],
        query_target: impl Fn(usize, f32, f32) -> [f32; 3],
        own: [f32; 3],
    ) -> [f32; 3] {
        let mut result = own;
        let trim_joins = self
            .trim
            .and_then(|(recovery, _)| recovery.per_room.get(&room?));
        for join in self
            .floors
            .iter()
            .copied()
            .chain(trim_joins.into_iter().flatten())
        {
            let (across, along) = join.line.axis.separate(point);
            let edge = join.line.across();
            let inset = across - edge;
            let normal = smooth_unit(1.0 - inset.abs() / REACH_M);
            if normal <= 0.0 {
                continue;
            }
            let weight = if let Some((_, bounds)) = self.trim {
                if !join.touches_trim(bounds) {
                    continue;
                }
                let (_, plane) = join.line.axis.separate(air);
                let offset = inset.abs().max(2.0 * ROOM_EDGE_EPS_M);
                let low = join.line.axis.point(edge - offset, air[1], plane);
                let high = join.line.axis.point(edge + offset, air[1], plane);
                if lighting.recovery_occluders().blocks(low, high) {
                    continue;
                }
                normal
            } else {
                normal * join.tangent_weight(along)
            };
            if weight <= 0.0 {
                continue;
            }
            let [x, _, z] = join.line.axis.point(edge - inset, point[1], along);
            let other = query_target(join.other, x, z);
            cap_target(&mut result, own, other, weight);
        }
        result
    }
}

fn cap_target(result: &mut [f32; 3], own: [f32; 3], other: [f32; 3], weight: f32) {
    for ((output, original), opposite) in result.iter_mut().zip(own).zip(other) {
        let reduction = (original - opposite).max(0.0);
        *output = output.min((-reduction).mul_add(weight, original));
    }
}

fn smooth_unit(value: f32) -> f32 {
    let t = value.clamp(0.0, 1.0);
    t * t * 2.0_f32.mul_add(-t, 3.0)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct WallLine {
    along: Axis,
    across: u32,
    plane: u32,
    facing_positive: bool,
}

/// A single continuous wall face can be cut into charts by room ownership.
/// Match only opposing edges of coplanar, same-facing rectangular charts on
/// the actual shared room boundary. The supporting wall is behind the ray.
pub(super) struct WallRecovery(BTreeMap<WallLine, [Vec<Edge>; 2]>);

impl WallRecovery {
    pub(super) fn new(lighting: &LevelLighting, charts: &[(LightmapPatch, Chart)]) -> Self {
        let mut edges = BTreeMap::<WallLine, [Vec<Edge>; 2]>::new();
        for (patch, _) in charts {
            for (line, side, edge) in wall_edges(lighting, patch).into_iter().flatten() {
                if let Some(list) = edges.entry(line).or_default().get_mut(side) {
                    list.push(edge);
                }
            }
        }
        edges.retain(|_, [lower, upper]| {
            if lower.is_empty() || upper.is_empty() {
                return false;
            }
            let Some(low) = coalesce(std::mem::take(lower)) else {
                return false;
            };
            let Some(high) = coalesce(std::mem::take(upper)) else {
                return false;
            };
            *lower = low;
            *upper = high;
            true
        });
        Self(edges)
    }

    pub(super) fn for_patch(
        &self,
        lighting: &LevelLighting,
        patch: &LightmapPatch,
    ) -> WallPatchRecovery<'_> {
        WallPatchRecovery(wall_edges(lighting, patch).map(|entry| {
            let (line, side, own) = entry?;
            let [positive, negative] = self.0.get(&line)?;
            let opposite = if side == 0 { negative } else { positive };
            let first = opposite.partition_point(|edge| edge.span[1] <= own.span[0]);
            let after = opposite.partition_point(|edge| edge.span[0] < own.span[1]);
            let overlapping = opposite.get(first..after)?;
            // A window or another subdivision can leave a short rectangle.
            // Return to the local target before the far edge of this chart.
            let (u, _) = line.along.separate(patch.u_axis);
            let (v, _) = line.along.separate(patch.v_axis);
            (!overlapping.is_empty()).then_some(WallJoin {
                line,
                owner: own.room,
                on_positive_side: side == 0,
                overlapping,
                reach: REACH_M.min(u.abs().max(v.abs())),
            })
        }))
    }
}

struct WallJoin<'a> {
    line: WallLine,
    owner: usize,
    on_positive_side: bool,
    overlapping: &'a [Edge],
    reach: f32,
}

pub(super) struct WallPatchRecovery<'a>([Option<WallJoin<'a>>; 2]);

impl WallPatchRecovery<'_> {
    pub(super) fn cap(
        &self,
        lighting: &LevelLighting,
        room: Option<usize>,
        point: [f32; 3],
        air: [f32; 3],
        query_target: impl Fn(usize, f32, f32) -> [f32; 3],
        own: [f32; 3],
    ) -> [f32; 3] {
        let mut result = own;
        for &WallJoin {
            line,
            owner,
            on_positive_side,
            overlapping,
            reach,
        } in self.0.iter().flatten()
        {
            if room != Some(owner) {
                continue;
            }
            let at = f32::from_bits(line.across);
            let (across, _) = line.along.separate(point);
            let distance = (across - at).abs();
            let weight = smooth_unit(1.0 - distance / reach);
            if weight <= 0.0 {
                continue;
            }
            let y = air[1];
            let Some(other) = overlapping
                .get(overlapping.partition_point(|edge| edge.span[1] <= y))
                .filter(|edge| edge.span[0] < y && edge.room != owner)
            else {
                continue;
            };
            let (_, air_plane) = line.along.separate(air);
            // The ray clears the wall by only a few rounding steps. Probe
            // ownership inside the rooms on both axes, but keep visibility
            // and the recovery target at the actual face.
            let inset = 2.0 * ROOM_EDGE_EPS_M;
            let probe_plane = air_plane + if line.facing_positive { inset } else { -inset };
            let room_at = |position| {
                let (along, _) = line.along.separate(position);
                let [x, _, z] = line.along.point(along, y, probe_plane);
                lighting.room_index_strict_at_height(x, y, z)
            };
            let offset = distance.max(inset);
            let low = line.along.point(at - offset, y, air_plane);
            let high = line.along.point(at + offset, y, air_plane);
            let (here, there) = if on_positive_side {
                (high, low)
            } else {
                (low, high)
            };
            let opposite = query_target(other.room, there[0], there[2]);
            if !own.iter().zip(opposite).any(|(a, b)| *a > b)
                || room_at(here) != Some(owner)
                || room_at(there) != Some(other.room)
                || lighting.recovery_occluders().blocks(low, high)
            {
                continue;
            }
            cap_target(&mut result, own, opposite, weight);
        }
        result
    }
}

fn wall_edges(
    lighting: &LevelLighting,
    patch: &LightmapPatch,
) -> [Option<(WallLine, usize, Edge)>; 2] {
    let none = [None; 2];
    if patch.kind != PatchKind::Wall || patch.is_triangular() {
        return none;
    }
    let Some(room) = patch.room else {
        return none;
    };
    let Some(volume) = lighting.rooms().get(room) else {
        return none;
    };
    let (([0.0, dy, 0.0], horizontal) | (horizontal, [0.0, dy, 0.0])) =
        (patch.u_axis, patch.v_axis)
    else {
        return none;
    };
    // Clipping along trim can leave rounding in the two horizontal edges'
    // heights. Keep the wall plane and both room endpoints exact in XZ.
    let [0.0, correction, 0.0] = patch.diagonal_correction else {
        return none;
    };
    let [dx, rise, dz] = horizontal;
    if !(rise.abs() <= CHART_CORNER_EPS_M && (rise + correction).abs() <= CHART_CORNER_EPS_M) {
        return none;
    }
    let (along, delta) = match (dx, dz) {
        (x, 0.0) if x != 0.0 => (Axis::X, x),
        (0.0, z) if z != 0.0 => (Axis::Z, z),
        _ => return none,
    };
    let (first, plane) = along.separate(patch.origin);
    let other = first + delta;
    let bottom = patch.origin[1];
    let top = bottom + dy;
    let across = [first.min(other), first.max(other)];
    let span = [bottom.min(top), bottom.max(top)];
    let (_, normal) = along.separate(super::transport::patch_normal(patch));
    let [low, high] = span;
    if !first.is_finite()
        || !other.is_finite()
        || !plane.is_finite()
        || !low.is_finite()
        || !high.is_finite()
        || low >= high
    {
        return none;
    }
    let make = |side, actual: f32, boundary: f32| {
        let boundary_bits = (boundary + 0.0).to_bits();
        ((actual + 0.0).to_bits() == boundary_bits).then_some((
            WallLine {
                along,
                across: boundary_bits,
                plane: (plane + 0.0).to_bits(),
                facing_positive: normal > 0.0,
            },
            side,
            Edge { room, span },
        ))
    };
    let [left, right] = across;
    let [start, end] = along.room_span(volume);
    [make(0, left, start), make(1, right, end)]
}

fn floor_bounds(patch: &LightmapPatch) -> Option<Aabb> {
    let [ux, uy, uz] = patch.u_axis;
    let [vx, vy, vz] = patch.v_axis;
    // Only regular horizontal rectangles with their normal in +Y can
    // certify two sides of an open floor. Skip folds, ramps and uncertainty.
    let minor = |v: f32| v.abs() <= CHART_CORNER_EPS_M;
    let orthogonal =
        (ux.abs() > CHART_CORNER_EPS_M && vz.abs() > CHART_CORNER_EPS_M && minor(uz) && minor(vx))
            || (uz.abs() > CHART_CORNER_EPS_M
                && vx.abs() > CHART_CORNER_EPS_M
                && minor(ux)
                && minor(vz));
    if patch.kind != PatchKind::Floor
        || patch.is_triangular()
        || uy.abs() > 0.0
        || vy.abs() > 0.0
        || !orthogonal
        || uz.mul_add(vx, -ux * vz) <= 0.0
        || patch.diagonal_correction[1].abs() > 0.0
        || !patch.diagonal_correction.into_iter().all(minor)
    {
        return None;
    }
    patch_bounds(patch)
}

fn trim_bounds(patch: &LightmapPatch) -> Option<Aabb> {
    if patch.kind != PatchKind::Wall || patch.room.is_some() || patch.is_triangular() {
        return None;
    }
    let bounds = patch_bounds(patch)?;
    let x = bounds.max[0] - bounds.min[0];
    let y = bounds.max[1] - bounds.min[1];
    let z = bounds.max[2] - bounds.min[2];
    (x.max(z) >= 2.0 * REACH_M && y <= AIR_HEIGHT_M && x.min(z).min(y) <= CHART_CORNER_EPS_M)
        .then_some(bounds)
}

fn patch_bounds(patch: &LightmapPatch) -> Option<Aabb> {
    let mut bounds = Aabb {
        min: patch.origin,
        max: patch.origin,
    };
    for (u, v) in [(1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
        for ((low, high), coordinate) in bounds
            .min
            .iter_mut()
            .zip(&mut bounds.max)
            .zip(patch.point_at(u, v))
        {
            *low = low.min(coordinate);
            *high = high.max(coordinate);
        }
    }
    bounds
        .min
        .iter()
        .chain(&bounds.max)
        .all(|v| v.is_finite())
        .then_some(bounds)
}

/// Coalesce regular chart subdivision. A line with overlapping owners on one
/// side is ambiguous and cannot provide a physical join.
fn coalesce(mut edges: Vec<Edge>) -> Option<Vec<Edge>> {
    edges.sort_unstable_by(|a, b| a.span[0].total_cmp(&b.span[0]));
    let mut merged = Vec::<Edge>::new();
    for edge in edges {
        if let Some(last) = merged.last_mut() {
            if last.room == edge.room && last.span[1] + CHART_CORNER_EPS_M >= edge.span[0] {
                last.span[1] = last.span[1].max(edge.span[1]);
                continue;
            }
            if last.span[1] > edge.span[0] {
                return None;
            }
        }
        merged.push(edge);
    }
    Some(merged)
}

/// Cut the projected join where architecture or an air-height prop can
/// separate its influence strip. Even a partially closed wall retains
/// ordinary recovery there. No transitive room merge is used.
fn uncovered(
    lighting: &LevelLighting,
    line: Line,
    span: [f32; 2],
    left: usize,
    right: usize,
) -> Vec<[f32; 2]> {
    let edge = line.across();
    let floor = line.floor();
    let height = match (lighting.rooms().get(left), lighting.rooms().get(right)) {
        (Some(l), Some(r)) => l.height_m.min(r.height_m).min(AIR_HEIGHT_M),
        _ => return Vec::new(),
    };
    let bounds = Aabb {
        min: line.axis.point(edge - REACH_M, floor, span[0]),
        max: line.axis.point(edge + REACH_M, floor + height, span[1]),
    };
    let mut blocked = Vec::new();
    let mut block = |start: f32, end: f32| {
        let lo = start.max(span[0]);
        let hi = end.min(span[1]);
        if lo < hi {
            blocked.push([lo, hi]);
        }
    };
    // A third coplanar owner can cover this strip without having an edge
    // along the join. Use its authored footprint as a conservative bound.
    for (index, room) in lighting.rooms().iter().enumerate() {
        if index != left && index != right && (room.floor_y + 0.0).to_bits() == line.floor {
            let (lo, start) = line.axis.separate([room.x0, floor, room.z0]);
            let (hi, end) = line.axis.separate([room.x1, floor, room.z1]);
            if lo < edge + REACH_M && hi > edge - REACH_M {
                block(start, end);
            }
        }
    }
    lighting
        .recovery_occluders()
        .for_each_recovery_blocker(bounds, |solid| {
            let (_, start) = line.axis.separate(solid.min);
            let (_, end) = line.axis.separate(solid.max);
            block(start, end);
        });
    blocked.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
    let mut open = Vec::new();
    let mut start = span[0];
    for [lo, hi] in blocked {
        if lo > start {
            open.push([start, lo]);
        }
        start = start.max(hi);
    }
    if span[1] > start {
        open.push([start, span[1]]);
    }
    open
}
