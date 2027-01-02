//! Classify neighbouring wall slices and verify their emitted triangle planes.

use super::{Checker, Severity, Tri};
use crate::engine::level::{LevelDef, LevelSurfaces, WallAxis};
use crate::engine::materials::MaterialTable;
use crate::engine::render::SurfaceKind;
use serde::Serialize;

/// Two thickness faces at or below this offset are the same plane, in metres.
///
/// It matches the emitter's own `WALL_COINCIDENCE_EPS = 1e-3`; at or under it
/// the emitter resolves the faces as one.
pub const JOINT_PLANE_TOL_M: f32 = 1.0e-3;
/// Maximum length gap between two slices that still counts as a touching joint
/// for the automatic class, in metres.
pub const JOINT_ADJACENCY_M: f32 = 0.05;
/// Maximum length gap for a review-only joint candidate, in metres — a
/// doorway drawn as two walls.
pub const JOINT_NEAR_ADJACENCY_M: f32 = 0.35;
/// Largest automatic correction of one wall plane, in metres.
///
/// Half of the thickest wall (0.4 m) plus margin; typical architectural
/// reveals are at most 0.05 m. Above it a joint is review only.
pub const JOINT_MAX_AUTO_SHIFT_M: f32 = 0.25;
/// Minimum vertical overlap for a joint, in metres.
pub const JOINT_MIN_Y_M: f32 = 0.30;
/// Minimum solid slice length to consider, in metres.
pub const JOINT_MIN_LENGTH_M: f32 = 0.05;
/// Parallel-face angular tolerance for emitted triangles, in degrees.
pub const JOINT_ANGULAR_TOL_DEG: f32 = 0.5;

/// Quantises a repair value to `1.0e-4 m`, so repaired sources stay decimal.
#[must_use]
pub fn quantise(value: f32) -> f32 {
    (value * 1.0e4).round() / 1.0e4
}

/// One candidate (or confirmed) wall-plane joint between two authored walls.
///
/// Both the checker and the repair planner read this classification, so a
/// finding and its planned repair can never disagree about what is broken.
#[derive(Clone, Debug, Serialize)]
pub struct WallJoint {
    /// Authored wall index of the side that keeps its plane (the authority) on
    /// `step`/`near-step` joints; the lower index on classes without a mover.
    pub first: usize,
    /// Authored wall index of the side that follows `shift` (the mover) on
    /// `step`/`near-step` joints.
    pub second: usize,
    /// `"x"` or `"z"`: the axis the walls run along.
    pub axis: &'static str,
    /// `"step"`, `"thickness-step"` or `"near-step"`.
    pub kind: &'static str,
    /// First wall's two thickness planes (low, high).
    pub first_low: f32,
    pub first_high: f32,
    /// Second wall's two thickness planes (low, high).
    pub second_low: f32,
    pub second_high: f32,
    /// Signed delta to add to the *second* wall on the across axis.
    pub shift: f32,
    /// Positive length separation between the two slices (0 when they touch or
    /// overlap).
    pub gap_m: f32,
    /// Positive length overlap between the two slices (0 when they are apart).
    pub overlap_m: f32,
    /// Vertical overlap between the two solid slices, in metres.
    pub y_overlap_m: f32,
    /// `"chain"`, `"length"` or `"index"`: why this side is the authority.
    pub authority: &'static str,
    /// Count of other coplanar wall slices touching the first slice.
    pub first_support: usize,
    /// Count of other coplanar wall slices touching the second slice.
    pub second_support: usize,
    /// True only for an unambiguous `step` within the automatic shift limit.
    pub auto_repairable: bool,
    /// World anchor at the joint, in metres.
    pub position: [f32; 3],
}

/// One wall's solid decomposition in world coordinates along its length axis.
#[derive(Clone, Debug)]
struct WallSlices {
    index: usize,
    axis: WallAxis,
    /// Across-thickness planes `(low, high)`.
    planes: (f32, f32),
    /// World coordinate of local slice offset 0 (the footprint's min corner).
    origin: f32,
    slices: Vec<crate::engine::level::WallSlice>,
}

impl WallSlices {
    /// Total solid length of every slice of this wall, in metres.
    fn solid_span(&self) -> f32 {
        self.slices
            .iter()
            .map(|slice| slice.end - slice.start)
            .sum()
    }

    /// World length interval of one slice.
    fn span_of(&self, slice: &crate::engine::level::WallSlice) -> (f32, f32) {
        (self.origin + slice.start, self.origin + slice.end)
    }
}

/// One classified joint plus the slice spans the emitted verification samples.
#[derive(Clone, Debug)]
pub(super) struct WallJointCandidate {
    pub(super) joint: WallJoint,
    /// World length interval of the joint's first slice.
    first_span: (f32, f32),
    /// World length interval of the joint's second slice.
    second_span: (f32, f32),
    /// Absolute Y interval shared by the two slices.
    y: (f32, f32),
}

/// Use the solid extent of each owned roof span, including lintels and headers.
fn level_wall_slices(level: &LevelDef, surfaces: &LevelSurfaces<'_>) -> Vec<WallSlices> {
    let mut out = Vec::new();
    for (index, wall) in level.walls.iter().enumerate() {
        let slices = surfaces.wall_solid_slices(wall);
        let (min_x, max_x) = (
            wall.x.min(wall.x + wall.width),
            wall.x.max(wall.x + wall.width),
        );
        let (min_z, max_z) = (
            wall.z.min(wall.z + wall.depth),
            wall.z.max(wall.z + wall.depth),
        );
        let (planes, origin) = match wall.axis() {
            WallAxis::X => ((min_z, max_z), min_x),
            WallAxis::Z => ((min_x, max_x), min_z),
        };
        out.push(WallSlices {
            index,
            axis: wall.axis(),
            planes,
            origin,
            slices,
        });
    }
    out
}

/// Positive separation and overlap of two length intervals, in metres.
fn interval_relationship(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    let gap = (a.0.max(b.0) - a.1.min(b.1)).max(0.0);
    let overlap = (a.1.min(b.1) - a.0.max(b.0)).max(0.0);
    (gap, overlap)
}

/// Counts other walls' solid slices that are exactly coplanar with `wall` and
/// touch `span`, the evidence the authority rule compares.
fn slice_support(
    walls: &[WallSlices],
    wall: &WallSlices,
    span: (f32, f32),
    y: (f32, f32),
) -> usize {
    let mut count = 0usize;
    for other in walls {
        if other.index == wall.index || other.axis != wall.axis {
            continue;
        }
        if (other.planes.0 - wall.planes.0).abs() > JOINT_PLANE_TOL_M
            || (other.planes.1 - wall.planes.1).abs() > JOINT_PLANE_TOL_M
        {
            continue;
        }
        for slice in &other.slices {
            if slice.end - slice.start < JOINT_MIN_LENGTH_M {
                continue;
            }
            let other_span = other.span_of(slice);
            let (gap, overlap) = interval_relationship(span, other_span);
            if gap > JOINT_ADJACENCY_M {
                continue;
            }
            let half = 0.5 * (span.1 - span.0).min(other_span.1 - other_span.0);
            if overlap > half + 1.0e-4 {
                continue;
            }
            let y_overlap = y.1.min(slice.top) - y.0.max(slice.bottom);
            if y_overlap < JOINT_MIN_Y_M {
                continue;
            }
            count = count.saturating_add(1);
        }
    }
    count
}

/// True when a solid slice of either joint wall fills the length gap between
/// the two slices over their shared height.
///
/// A gap whose span is already solid at the same height is an internal slice
/// boundary (a lintel meeting the wall body behind it), not a doorway drawn as
/// two walls, so it must not be reported as a review candidate.
fn gap_is_covered(
    first: &WallSlices,
    second: &WallSlices,
    first_span: (f32, f32),
    second_span: (f32, f32),
    y: (f32, f32),
) -> bool {
    let (low, high) = if first_span.1 <= second_span.0 {
        (first_span.1, second_span.0)
    } else if second_span.1 <= first_span.0 {
        (second_span.1, first_span.0)
    } else {
        return true;
    };
    for wall in [first, second] {
        for slice in &wall.slices {
            let span = wall.span_of(slice);
            if span.0 > low + JOINT_PLANE_TOL_M || span.1 < high - JOINT_PLANE_TOL_M {
                continue;
            }
            let y_overlap = y.1.min(slice.top) - y.0.max(slice.bottom);
            if y_overlap > JOINT_PLANE_TOL_M {
                return true;
            }
        }
    }
    false
}

/// The kind one pair of wall planes implies, or `None` when the pair is not a
/// candidate of this class at all.
fn plane_kind(d_low: f32, d_high: f32) -> Option<&'static str> {
    let max_shift = d_low.abs().max(d_high.abs());
    if max_shift > JOINT_NEAR_ADJACENCY_M {
        return None;
    }
    let rigid = (d_low - d_high).abs() <= JOINT_PLANE_TOL_M;
    if rigid {
        if max_shift <= JOINT_PLANE_TOL_M {
            Some("coplanar")
        } else if max_shift <= JOINT_MAX_AUTO_SHIFT_M {
            Some("step")
        } else {
            Some("near-step")
        }
    } else if d_low.abs().min(d_high.abs()) <= JOINT_PLANE_TOL_M {
        // One face aligned, the other offset: a thickness transition or a
        // misplaced sliver. Both look identical to a rigid rule, so it is a
        // review-only class.
        Some("thickness-step")
    } else {
        None
    }
}

/// Builds a joint candidate's world anchor from the two slice spans.
const fn joint_position(axis: WallAxis, along: f32, across: f32, y: f32) -> [f32; 3] {
    match axis {
        WallAxis::X => [along, y, across],
        WallAxis::Z => [across, y, along],
    }
}

/// One length-adjacent pair of solid slices between two walls.
#[derive(Clone, Copy, Debug)]
struct SlicePair {
    first: crate::engine::level::WallSlice,
    second: crate::engine::level::WallSlice,
    first_span: (f32, f32),
    second_span: (f32, f32),
    gap: f32,
    overlap: f32,
    y_overlap: f32,
}

/// Collects every slice pair of two walls that passes the joint filters.
///
/// `coplanar` additionally admits length-separated pairs (a doorway drawn as
/// two walls); a shifted pair must actually touch.
fn slice_pairs(first: &WallSlices, second: &WallSlices, coplanar: bool) -> Vec<SlicePair> {
    let mut out = Vec::new();
    for slice_first in &first.slices {
        if slice_first.end - slice_first.start < JOINT_MIN_LENGTH_M {
            continue;
        }
        let first_span = first.span_of(slice_first);
        for slice_second in &second.slices {
            if slice_second.end - slice_second.start < JOINT_MIN_LENGTH_M {
                continue;
            }
            let second_span = second.span_of(slice_second);
            let (gap, overlap) = interval_relationship(first_span, second_span);
            if gap > JOINT_NEAR_ADJACENCY_M {
                continue;
            }
            // End-to-end only: an overlay (a board sitting on a face) fails.
            let half = 0.5 * (first_span.1 - first_span.0).min(second_span.1 - second_span.0);
            if overlap > half + 1.0e-4 {
                continue;
            }
            if !coplanar && gap > JOINT_ADJACENCY_M {
                continue;
            }
            let y_overlap =
                slice_first.top.min(slice_second.top) - slice_first.bottom.max(slice_second.bottom);
            if y_overlap < JOINT_MIN_Y_M {
                continue;
            }
            out.push(SlicePair {
                first: *slice_first,
                second: *slice_second,
                first_span,
                second_span,
                gap,
                overlap,
                y_overlap,
            });
        }
    }
    out
}

/// The deterministic joint candidates of one level, with their slice spans.
///
/// This is the single classification the checker and the repair planner share:
/// [`wall_joints`] strips the internal slice detail, the checker keeps it for
/// the emitted-mesh verification and the planner for its coupled edits.
#[expect(clippy::too_many_lines, reason = "one joint pass over every wall pair")]
pub(super) fn compute_wall_joints(
    level: &LevelDef,
    surfaces: &LevelSurfaces<'_>,
) -> Vec<WallJointCandidate> {
    let walls = level_wall_slices(level, surfaces);
    let mut out: Vec<WallJointCandidate> = Vec::new();
    for (first_index, first) in walls.iter().enumerate() {
        for second in walls.iter().skip(first_index.saturating_add(1)) {
            if first.axis != second.axis {
                continue;
            }
            let d_low = second.planes.0 - first.planes.0;
            let d_high = second.planes.1 - first.planes.1;
            let Some(kind) = plane_kind(d_low, d_high) else {
                continue;
            };
            let coplanar = kind == "coplanar";
            let pairs = slice_pairs(first, second, coplanar);
            if coplanar && pairs.iter().any(|pair| pair.gap <= JOINT_ADJACENCY_M) {
                // The walls share a plane and touch somewhere: a correct shared
                // edge. A gapped lintel pair between the same walls is an
                // internal slice boundary, not a doorway.
                continue;
            }
            let Some(best) = pairs
                .into_iter()
                .filter(|pair| {
                    if coplanar {
                        pair.gap > JOINT_ADJACENCY_M
                            && !gap_is_covered(
                                first,
                                second,
                                pair.first_span,
                                pair.second_span,
                                (
                                    pair.first.bottom.max(pair.second.bottom),
                                    pair.first.top.min(pair.second.top),
                                ),
                            )
                    } else {
                        true
                    }
                })
                .max_by(|a, b| {
                    a.y_overlap
                        .total_cmp(&b.y_overlap)
                        .then_with(|| a.first_span.0.total_cmp(&b.first_span.0))
                        .then_with(|| a.second_span.0.total_cmp(&b.second_span.0))
                })
            else {
                continue;
            };
            let (span_first, span_second) = (best.first_span, best.second_span);
            let (y_low, y_high) = (
                best.first.bottom.max(best.second.bottom),
                best.first.top.min(best.second.top),
            );
            let (gap, overlap) = (best.gap, best.overlap);
            let y_overlap = y_high - y_low;
            let (
                first_wall,
                second_wall,
                authority,
                first_support,
                second_support,
                shift,
                ambiguous,
            ) = if coplanar || kind == "thickness-step" {
                // No mover: report in authored index order, no rigid delta.
                (
                    first.index,
                    second.index,
                    "index",
                    0usize,
                    0usize,
                    0.0,
                    false,
                )
            } else {
                let y = (y_low, y_high);
                let first_support = slice_support(&walls, first, span_first, y);
                let second_support = slice_support(&walls, second, span_second, y);
                let (winner, authority, repairable) = if first_support != second_support {
                    let winner = if first_support > second_support {
                        first.index
                    } else {
                        second.index
                    };
                    (winner, "chain", true)
                } else if relative_difference(first.solid_span(), second.solid_span()) > 0.01 {
                    let winner = if first.solid_span() > second.solid_span() {
                        first.index
                    } else {
                        second.index
                    };
                    (winner, "length", true)
                } else {
                    // Equal support and equal solid span: the authority is
                    // ambiguous, so the joint is review only.
                    (first.index.min(second.index), "index", false)
                };
                // The mover is always `second`; `shift` is the delta that
                // lands its low plane on the winner's low plane.
                if winner == second.index {
                    let shift = second.planes.0 - first.planes.0;
                    (
                        second.index,
                        first.index,
                        authority,
                        first_support,
                        second_support,
                        shift,
                        !repairable,
                    )
                } else {
                    let shift = first.planes.0 - second.planes.0;
                    (
                        first.index,
                        second.index,
                        authority,
                        first_support,
                        second_support,
                        shift,
                        !repairable,
                    )
                }
            };
            // A coplanar gap is a review-only near-step candidate; an
            // ambiguous authority is never an automatic step either.
            let reported_kind = if coplanar || (ambiguous && kind == "step") {
                "near-step"
            } else {
                kind
            };
            let auto = reported_kind == "step";
            let along = anchor_along(span_first, span_second);
            let across = f32::midpoint(
                first.planes.0.min(second.planes.0),
                first.planes.1.max(second.planes.1),
            );
            let y_mid = f32::midpoint(y_low, y_high);
            let (first_low, first_high, second_low, second_high) = if first_wall == first.index {
                (
                    first.planes.0,
                    first.planes.1,
                    second.planes.0,
                    second.planes.1,
                )
            } else {
                (
                    second.planes.0,
                    second.planes.1,
                    first.planes.0,
                    first.planes.1,
                )
            };
            out.push(WallJointCandidate {
                joint: WallJoint {
                    first: first_wall,
                    second: second_wall,
                    axis: match first.axis {
                        WallAxis::X => "x",
                        WallAxis::Z => "z",
                    },
                    kind: reported_kind,
                    first_low: quantise(first_low),
                    first_high: quantise(first_high),
                    second_low: quantise(second_low),
                    second_high: quantise(second_high),
                    shift: quantise(shift),
                    gap_m: gap,
                    overlap_m: overlap,
                    y_overlap_m: y_overlap,
                    authority,
                    first_support,
                    second_support,
                    auto_repairable: auto,
                    position: joint_position(first.axis, along, across, y_mid),
                },
                first_span: span_first,
                second_span: span_second,
                y: (y_low, y_high),
            });
        }
    }
    // Deterministic order: by the unordered wall pair.
    out.sort_by_key(|candidate| {
        (
            candidate.joint.first.min(candidate.joint.second),
            candidate.joint.first.max(candidate.joint.second),
        )
    });
    out
}

/// Relative difference of two positive spans, 0 when both are 0.
fn relative_difference(a: f32, b: f32) -> f32 {
    let largest = a.abs().max(b.abs());
    if largest <= f32::EPSILON {
        return 0.0;
    }
    (a - b).abs() / largest
}

/// The anchor along the length axis: the middle of the gap for separated
/// slices, the meeting point for touching ones and the overlap centre for
/// overlapping ones.
fn anchor_along(a: (f32, f32), b: (f32, f32)) -> f32 {
    if a.1 <= b.0 + JOINT_ADJACENCY_M {
        f32::midpoint(a.1, b.0)
    } else if b.1 <= a.0 + JOINT_ADJACENCY_M {
        f32::midpoint(b.1, a.0)
    } else {
        f32::midpoint(a.1.min(b.1), a.0.max(b.0))
    }
}

/// The deterministic wall-plane joint candidates of one level.
///
/// The checker and the repair planner both call this function, so a finding
/// and its planned repair can never disagree. It replays the engine's own
/// solid slicing, so openings, lintels and sloped ceiling profiles participate.
#[must_use]
pub fn wall_joints(level: &LevelDef) -> Vec<WallJoint> {
    let surfaces = LevelSurfaces::new(level);
    compute_wall_joints(level, &surfaces)
        .into_iter()
        .map(|candidate| candidate.joint)
        .collect()
}

/// Wall length-face triangles bucketed by their across-plane coordinate, so
/// the emitted verification never scans every face for a joint.
struct WallTriangleIndex {
    /// `(across plane, triangle index)` for X-axis wall faces (normal ±Z).
    planes_x: Vec<(f32, usize)>,
    /// `(across plane, triangle index)` for Z-axis wall faces (normal ±X).
    planes_z: Vec<(f32, usize)>,
}

impl WallTriangleIndex {
    fn build(triangles: &[Tri]) -> Self {
        let parallel = JOINT_ANGULAR_TOL_DEG.to_radians().cos();
        let mut planes_x = Vec::new();
        let mut planes_z = Vec::new();
        for (index, triangle) in triangles.iter().enumerate() {
            if triangle.key.kind != SurfaceKind::Wall {
                continue;
            }
            if triangle.normal[2].abs() >= parallel {
                planes_x.push((triangle.points[0][2], index));
            } else if triangle.normal[0].abs() >= parallel {
                planes_z.push((triangle.points[0][0], index));
            }
        }
        planes_x.sort_by(|a, b| a.0.total_cmp(&b.0));
        planes_z.sort_by(|a, b| a.0.total_cmp(&b.0));
        Self { planes_x, planes_z }
    }

    fn planes(&self, axis: WallAxis) -> &[(f32, usize)] {
        match axis {
            WallAxis::X => &self.planes_x,
            WallAxis::Z => &self.planes_z,
        }
    }

    /// The entries whose plane falls in `[low, high]`.
    fn within(&self, axis: WallAxis, low: f32, high: f32) -> &[(f32, usize)] {
        let planes = self.planes(axis);
        let start = planes.partition_point(|(plane, _)| *plane < low);
        let end = planes.partition_point(|(plane, _)| *plane <= high);
        planes.get(start..end).unwrap_or_default()
    }
}

/// The source field a wall's across coordinate is authored as.
const fn across_field(axis: WallAxis) -> &'static str {
    match axis {
        WallAxis::X => "z",
        WallAxis::Z => "x",
    }
}

/// The axis of a serialized joint.
pub(super) fn wall_axis_of(name: &str) -> WallAxis {
    if name == "z" {
        WallAxis::Z
    } else {
        WallAxis::X
    }
}

/// The two length-face names of a wall on this axis.
const fn wall_face_names(axis: WallAxis) -> [&'static str; 2] {
    match axis {
        WallAxis::X => ["north", "south"],
        WallAxis::Z => ["west", "east"],
    }
}

/// A sample 1 cm inside a wall's junction end, on the side facing `other`.
fn inside_end(span: (f32, f32), other: (f32, f32)) -> f32 {
    let own_centre = f32::midpoint(span.0, span.1);
    let other_centre = f32::midpoint(other.0, other.1);
    if other_centre >= own_centre {
        (span.1 - 0.01).max(span.0)
    } else {
        (span.0 + 0.01).min(span.1)
    }
}

/// True when a point in the `(length, y)` projection lies inside a triangle,
/// with `tolerance` metres of slack at the edges.
fn projected_point_in_triangle(
    triangle: &Tri,
    length_axis: usize,
    point: [f32; 2],
    tolerance: f32,
) -> bool {
    let project = |value: [f32; 3]| match length_axis {
        0 => [value[0], value[1]],
        _ => [value[2], value[1]],
    };
    let a = project(triangle.points[0]);
    let b = project(triangle.points[1]);
    let c = project(triangle.points[2]);
    let local = |value: [f32; 2]| [value[0] - a[0], value[1] - a[1]];
    let p = local(point);
    let local_b = local(b);
    let local_c = local(c);
    let cross = |o: [f32; 2], u: [f32; 2], v: [f32; 2]| {
        (u[0] - o[0]).mul_add(v[1] - o[1], -((u[1] - o[1]) * (v[0] - o[0])))
    };
    let ab = cross([0.0, 0.0], local_b, p);
    let bc = cross(local_b, local_c, p);
    let ca = cross(local_c, [0.0, 0.0], p);
    let edge_scale = [local_b, local_c].iter().fold(1.0_f32, |largest, value| {
        largest.max(value[0].abs().max(value[1].abs()))
    });
    let epsilon = tolerance.mul_add(edge_scale, 1.0e-6);
    (ab >= -epsilon && bc >= -epsilon && ca >= -epsilon)
        || (ab <= epsilon && bc <= epsilon && ca <= epsilon)
}

/// The human explanation of one wall joint: both indices, both plane spans,
/// the signed shift, the contact measurements and the repair safety reason.
fn wall_joint_message(joint: &WallJoint) -> String {
    let axis_label = joint.axis;
    let axis = wall_axis_of(axis_label);
    let field = across_field(axis);
    let first_span = format!(
        "walls[{}].{field} {:.3}..{:.3}",
        joint.first, joint.first_low, joint.first_high
    );
    let second_span = format!(
        "walls[{}].{field} {:.3}..{:.3}",
        joint.second, joint.second_low, joint.second_high
    );
    let evidence = match joint.authority {
        "chain" => format!(
            "coplanar chain support {} vs {}",
            joint.first_support, joint.second_support
        ),
        "length" => format!(
            "equal support ({} vs {}), longer solid span",
            joint.first_support, joint.second_support
        ),
        _ => format!(
            "ambiguous authority: equal support ({} vs {}) and equal solid span",
            joint.first_support, joint.second_support
        ),
    };
    match joint.kind {
        "step" => format!(
            "walls {} and {} meet end-to-end along {axis_label} (length gap {:.3} m, overlap {:.3} m, \
             y overlap {:.3} m): {first_span} vs {second_span} is a rigid {:+.3} m thickness-plane \
             shift; authority {evidence}; safe repair: add {:+.4} to walls[{}].{field}",
            joint.first,
            joint.second,
            joint.gap_m,
            joint.overlap_m,
            joint.y_overlap_m,
            joint.shift,
            joint.shift,
            joint.second,
        ),
        "thickness-step" => format!(
            "walls {} and {} meet end-to-end along {axis_label} (length gap {:.3} m, y overlap {:.3} m): \
             {first_span} (thickness {:.3}) vs {second_span} (thickness {:.3}) share one plane but \
             not the other; a valid thickness transition or a misplaced sliver; manual review, \
             never moved automatically",
            joint.first,
            joint.second,
            joint.gap_m,
            joint.y_overlap_m,
            joint.first_high - joint.first_low,
            joint.second_high - joint.second_low,
        ),
        _ if joint.shift.abs() <= JOINT_PLANE_TOL_M => format!(
            "walls {} and {} run coplanar along {axis_label} ({first_span}) but are separated by a \
             {:.3} m length gap no solid of either wall covers; a doorway drawn as two walls or \
             an unintended gap; manual review, never automatic",
            joint.first, joint.second, joint.gap_m,
        ),
        _ if joint.shift.abs() > JOINT_MAX_AUTO_SHIFT_M => format!(
            "walls {} and {} meet end-to-end along {axis_label} (length gap {:.3} m, y overlap {:.3} m): \
             {first_span} vs {second_span} is a rigid {:+.3} m shift, beyond the automatic limit \
             {:.3} m; would move walls[{}].{field}; manual review, never automatic",
            joint.first,
            joint.second,
            joint.gap_m,
            joint.y_overlap_m,
            joint.shift,
            JOINT_MAX_AUTO_SHIFT_M,
            joint.second,
        ),
        _ => format!(
            "walls {} and {} meet end-to-end along {axis_label} (length gap {:.3} m, y overlap {:.3} m): \
             {first_span} vs {second_span} is a rigid {:+.3} m shift with {evidence}; would move \
             walls[{}].{field}; manual review, never automatic",
            joint.first, joint.second, joint.gap_m, joint.y_overlap_m, joint.shift, joint.second,
        ),
    }
}

impl Checker<'_> {
    /// Confirmed wall-plane steps, review-only joint candidates and the
    /// emitted-mesh cross-check for every one of them.
    pub(super) fn check_wall_joints(
        &mut self,
        surfaces: &LevelSurfaces<'_>,
        triangles: &[Tri],
        materials: &MaterialTable,
    ) {
        let candidates = compute_wall_joints(self.level, surfaces);
        if candidates.is_empty() {
            return;
        }
        let walls = level_wall_slices(self.level, surfaces);
        let index = WallTriangleIndex::build(triangles);
        for candidate in &candidates {
            let joint = &candidate.joint;
            let (check, severity) = match joint.kind {
                "step" => ("wall-joint-step", Severity::Error),
                "thickness-step" => ("wall-joint-thickness-step", Severity::Warning),
                _ => ("wall-joint-step-review", Severity::Warning),
            };
            self.push(
                check,
                severity,
                format!("wall {} / wall {}", joint.first, joint.second),
                wall_joint_message(joint),
                joint.position,
            );
            self.check_joint_emitted(candidate, &walls, &index, triangles, materials);
        }
    }

    /// The resolved material indices a wall's two length faces can emit.
    fn resolved_wall_materials(&self, materials: &MaterialTable, index: usize) -> Vec<u32> {
        let mut out: Vec<u32> = Vec::new();
        let Some(wall) = self.level.walls.get(index) else {
            return out;
        };
        for name in wall_face_names(wall.axis()) {
            let reference = wall.face_ref(name, self.level.defaults.wall_ref());
            if let Some(material) = materials.index_of(reference.id)
                && !out.contains(&material)
            {
                out.push(material);
            }
        }
        if let Some(material) = materials.index_of(&self.level.defaults.wall)
            && !out.contains(&material)
        {
            out.push(material);
        }
        out
    }

    /// For every joint candidate the emitted mesh must show a triangle on each
    /// declared thickness plane at 1 cm inside each junction end, and no wall
    /// face may sit on an undeclared plane near the junction.
    #[expect(
        clippy::too_many_lines,
        reason = "one joint's sampling pass, kept together"
    )] // one joint's sampling pass, kept together
    fn check_joint_emitted(
        &mut self,
        candidate: &WallJointCandidate,
        walls: &[WallSlices],
        index: &WallTriangleIndex,
        triangles: &[Tri],
        materials: &MaterialTable,
    ) {
        let joint = &candidate.joint;
        let axis = wall_axis_of(joint.axis);
        let length_axis = match axis {
            WallAxis::X => 0usize,
            WallAxis::Z => 2,
        };
        let declared = [
            joint.first_low,
            joint.first_high,
            joint.second_low,
            joint.second_high,
        ];
        let first_materials = self.resolved_wall_materials(materials, joint.first);
        let second_materials = self.resolved_wall_materials(materials, joint.second);
        let first_sample = inside_end(candidate.first_span, candidate.second_span);
        let second_sample = inside_end(candidate.second_span, candidate.first_span);
        let sampled = [
            (
                joint.first,
                first_sample,
                (joint.first_low, joint.first_high),
                &first_materials,
            ),
            (
                joint.second,
                second_sample,
                (joint.second_low, joint.second_high),
                &second_materials,
            ),
        ];
        for (wall, sample, planes, allowed) in sampled {
            for plane in <[_; 2]>::from(planes) {
                let mut missing: Option<f32> = None;
                for fraction in [0.25_f32, 0.5, 0.75] {
                    let y = candidate
                        .y
                        .0
                        .mul_add(1.0 - fraction, candidate.y.1 * fraction);
                    let point = match axis {
                        WallAxis::X => [sample, y, plane],
                        WallAxis::Z => [plane, y, sample],
                    };
                    if point_in_wall_solids(walls, point, wall) {
                        // Another authored solid legitimately covers the
                        // missing face at this sample.
                        continue;
                    }
                    let found = index
                        .within(axis, plane - JOINT_PLANE_TOL_M, plane + JOINT_PLANE_TOL_M)
                        .iter()
                        .any(|(_, slot)| {
                            let Some(triangle) = triangles.get(*slot) else {
                                return false;
                            };
                            allowed.contains(&triangle.key.material)
                                && projected_point_in_triangle(
                                    triangle,
                                    length_axis,
                                    [sample, y],
                                    0.01,
                                )
                        });
                    if !found {
                        missing = Some(y);
                        break;
                    }
                }
                if let Some(y) = missing {
                    self.push(
                        "wall-joint-emitted-mismatch",
                        Severity::Error,
                        format!("wall {wall}"),
                        format!(
                            "the emitted mesh has no wall face on the declared plane {plane:.3} at \
                             the wall {wall} junction end (sample {sample:.3}, y {y:.3}); the \
                             source decomposition and the built mesh disagree",
                        ),
                        match axis {
                            WallAxis::X => [sample, y, plane],
                            WallAxis::Z => [plane, y, sample],
                        },
                    );
                }
            }
        }

        // No emitted wall face may sit on an undeclared plane near the joint.
        let anchor = anchor_along(candidate.first_span, candidate.second_span);
        let low = declared
            .iter()
            .fold(f32::INFINITY, |value, plane| value.min(*plane))
            - JOINT_MAX_AUTO_SHIFT_M
            - JOINT_PLANE_TOL_M;
        let high = declared
            .iter()
            .fold(f32::NEG_INFINITY, |value, plane| value.max(*plane))
            + JOINT_MAX_AUTO_SHIFT_M
            + JOINT_PLANE_TOL_M;
        let mut reported: Vec<f32> = Vec::new();
        let mut allowed: Vec<u32> = first_materials.clone();
        allowed.extend(second_materials.iter().copied());
        for (plane, slot) in index.within(axis, low, high) {
            let Some(triangle) = triangles.get(*slot) else {
                continue;
            };
            if !allowed.contains(&triangle.key.material) {
                continue;
            }
            let (along_low, along_high) = triangle_projection_span(triangle, length_axis);
            let (y_low, y_high) = triangle_y_span(triangle);
            if along_high < anchor - 0.05
                || along_low > anchor + 0.05
                || y_high < candidate.y.0
                || y_low > candidate.y.1
            {
                continue;
            }
            let nearest = declared
                .iter()
                .fold(f32::INFINITY, |value, declared_plane| {
                    value.min((*plane - *declared_plane).abs())
                });
            if nearest <= JOINT_PLANE_TOL_M || nearest > JOINT_MAX_AUTO_SHIFT_M {
                continue;
            }
            let quantised = quantise(*plane);
            if reported.contains(&quantised) {
                continue;
            }
            reported.push(quantised);
            self.push(
                "wall-joint-emitted-mismatch",
                Severity::Error,
                format!("wall {} / wall {}", joint.first, joint.second),
                format!(
                    "an emitted wall face at {:.3} lies {nearest:.3} m from every declared \
                     thickness plane at the wall {} / wall {} junction; the mesh carries a step \
                     the source does not declare",
                    plane, joint.first, joint.second,
                ),
                match axis {
                    WallAxis::X => [anchor, candidate.y.0, *plane],
                    WallAxis::Z => [*plane, candidate.y.0, anchor],
                },
            );
        }
    }
}

/// The along-length span of a triangle in the joint's length axis.
fn triangle_projection_span(triangle: &Tri, length_axis: usize) -> (f32, f32) {
    let mut low = f32::INFINITY;
    let mut high = f32::NEG_INFINITY;
    for point in triangle.points {
        let value = match length_axis {
            0 => point[0],
            _ => point[2],
        };
        low = low.min(value);
        high = high.max(value);
    }
    (low, high)
}

/// The Y span of a triangle.
fn triangle_y_span(triangle: &Tri) -> (f32, f32) {
    let mut low = f32::INFINITY;
    let mut high = f32::NEG_INFINITY;
    for point in triangle.points {
        low = low.min(point[1]);
        high = high.max(point[1]);
    }
    (low, high)
}

/// True when a world point lies inside any authored wall's solid slice,
/// ignoring one wall index (the wall whose face is expected there).
///
/// This is the documented exception for a legitimately covered face: a
/// perpendicular return wall or a second slab sharing the footprint hides the
/// face by construction, and the emitter then omits it.
fn point_in_wall_solids(walls: &[WallSlices], point: [f32; 3], exclude: usize) -> bool {
    for wall in walls {
        if wall.index == exclude {
            continue;
        }
        let across = match wall.axis {
            WallAxis::X => point[2],
            WallAxis::Z => point[0],
        };
        if across < wall.planes.0 - JOINT_PLANE_TOL_M || across > wall.planes.1 + JOINT_PLANE_TOL_M
        {
            continue;
        }
        let along = match wall.axis {
            WallAxis::X => point[0],
            WallAxis::Z => point[2],
        };
        let covered = wall.slices.iter().any(|slice| {
            along >= wall.origin + slice.start - JOINT_PLANE_TOL_M
                && along <= wall.origin + slice.end + JOINT_PLANE_TOL_M
                && point[1] >= slice.bottom - JOINT_PLANE_TOL_M
                && point[1] <= slice.top + JOINT_PLANE_TOL_M
        });
        if covered {
            return true;
        }
    }
    false
}
