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
// Covers the rounding of the clipped quad's fourth corner. A visible floor
// gap or step cannot certify a join.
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
}

struct Join {
    line: Line,
    along: [f32; 2],
    other: usize,
}

/// The relevant open spans for each room, constructed only for floor recovery.
pub(super) struct FloorRecovery {
    per_room: BTreeMap<usize, Vec<Join>>,
}

impl FloorRecovery {
    pub(super) fn new(lighting: &LevelLighting, charts: &[(LightmapPatch, Chart)]) -> Self {
        let mut edges: BTreeMap<Line, [Vec<Edge>; 2]> = BTreeMap::new();
        for (patch, _) in charts {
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
                        for (owner, other) in [(left.room, right.room), (right.room, left.room)] {
                            per_room.entry(owner).or_default().push(Join {
                                line,
                                along: span,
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
        let Some(bounds) = floor_bounds(patch) else {
            return PatchRecovery(Vec::new());
        };
        let Some(joins) = patch.room.and_then(|room| self.per_room.get(&room)) else {
            return PatchRecovery(Vec::new());
        };
        PatchRecovery(
            joins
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
        )
    }
}

pub(super) struct PatchRecovery<'a>(Vec<&'a Join>);

impl PatchRecovery<'_> {
    pub(super) fn cap(
        &self,
        point: [f32; 3],
        query_target: impl Fn(usize, f32, f32) -> [f32; 3],
        own: [f32; 3],
    ) -> [f32; 3] {
        let mut result = own;
        for join in &self.0 {
            let (across, along) = join.line.axis.separate(point);
            let edge = join.line.across();
            let inset = across - edge;
            let normal = smooth_unit(1.0 - inset.abs() / REACH_M);
            let tangent = smooth_unit((along - join.along[0]).min(join.along[1] - along) / REACH_M);
            let weight = normal * tangent;
            if weight > 0.0 {
                let [x, _, z] = join.line.axis.point(edge - inset, point[1], along);
                let other = query_target(join.other, x, z);
                cap_target(&mut result, own, other, weight);
            }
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
            (!overlapping.is_empty()).then_some(WallJoin {
                line,
                owner: own.room,
                on_positive_side: side == 0,
                overlapping,
            })
        }))
    }
}

struct WallJoin<'a> {
    line: WallLine,
    owner: usize,
    on_positive_side: bool,
    overlapping: &'a [Edge],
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
        } in self.0.iter().flatten()
        {
            if room != Some(owner) {
                continue;
            }
            let at = f32::from_bits(line.across);
            let (across, _) = line.along.separate(point);
            let distance = (across - at).abs();
            let weight = smooth_unit(1.0 - distance / REACH_M);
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
            let reach = distance.max(2.0 * ROOM_EDGE_EPS_M);
            let low = line.along.point(at - reach, y, air_plane);
            let high = line.along.point(at + reach, y, air_plane);
            let (here, there) = if on_positive_side {
                (high, low)
            } else {
                (low, high)
            };
            let opposite = query_target(other.room, there[0], there[2]);
            if !own.iter().zip(opposite).any(|(a, b)| *a > b)
                || lighting.room_index_strict_at_height(here[0], y, here[2]) != Some(owner)
                || lighting.room_index_strict_at_height(there[0], y, there[2]) != Some(other.room)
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
    if patch.kind != PatchKind::Wall
        || patch.is_triangular()
        || !patch.diagonal_correction.into_iter().all(|d| d == 0.0)
    {
        return none;
    }
    let Some(room) = patch.room else {
        return none;
    };
    let Some(volume) = lighting.rooms().get(room) else {
        return none;
    };
    let [horizontal, vertical] = if patch.u_axis[1] == 0.0 {
        [patch.u_axis, patch.v_axis]
    } else {
        [patch.v_axis, patch.u_axis]
    };
    let along = match horizontal {
        [x, 0.0, 0.0] if x != 0.0 => Axis::X,
        [0.0, 0.0, z] if z != 0.0 => Axis::Z,
        _ => return none,
    };
    let [0.0, dy, 0.0] = vertical else {
        return none;
    };
    let (delta, _) = along.separate(horizontal);
    // Do not end the fade at an unrelated chart subdivision.
    if delta.abs() < REACH_M {
        return none;
    }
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
