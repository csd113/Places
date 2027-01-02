//! Collect architectural faces and test coplanar candidates for duplicate surfaces.

use super::{Checker, Severity, Tri, cross3, distance_sq, dot3, length3, normalized3, sub3};
use crate::engine::render::{LevelMesh, SurfaceKind, Vertex};

/// Inclusive plane verification margin retained by the architecture checker.
const OVERLAP_PLANE_EPS_M: f32 = 1.5e-3;
/// Dominant-axis projection can amplify coordinate separation by sqrt(3).
const OVERLAP_BOUNDS_EPS_M: f32 = OVERLAP_PLANE_EPS_M * 1.732_050_8;
/// Minimum real overlap area before two coplanar surfaces are reported at all.
const OVERLAP_AREA_EPS_M2: f32 = 1.0e-4;
/// Coplanar overlaps up to this area are reported as `coplanar-sliver`
/// warnings rather than confirmed errors: a square centimetre of coincident
/// geometry at a joint is measurable but sub-pixel in normal play, while a
/// patch above this is worth a confirmed finding.
const SLIVER_AREA_EPS_M2: f32 = 1.0e-3;

/// Which surface families count as architecture for the duplicate check.
const fn is_architecture_kind(kind: SurfaceKind) -> bool {
    matches!(
        kind,
        SurfaceKind::Floor | SurfaceKind::Ceiling | SurfaceKind::Wall
    )
}

/// Collects every triangle of the architecture families.
pub(super) fn collect_triangles(mesh: &LevelMesh) -> Vec<Tri> {
    let mut out = Vec::new();
    for range in &mesh.ranges {
        if !is_architecture_kind(range.key.kind) {
            continue;
        }
        let mut chunk = [0u16; 3];
        let mut filled = 0usize;
        for index in &range.indices {
            if let Some(slot) = chunk.get_mut(filled) {
                *slot = *index;
            }
            filled = filled.saturating_add(1);
            if filled < 3 {
                continue;
            }
            filled = 0;
            let a = range
                .vertices
                .get(usize::from(chunk[0]))
                .copied()
                .unwrap_or(Vertex::UNLIT);
            let b = range
                .vertices
                .get(usize::from(chunk[1]))
                .copied()
                .unwrap_or(Vertex::UNLIT);
            let c = range
                .vertices
                .get(usize::from(chunk[2]))
                .copied()
                .unwrap_or(Vertex::UNLIT);
            let points = [a.pos, b.pos, c.pos];
            let cross = cross3(sub3(points[1], points[0]), sub3(points[2], points[0]));
            let area = 0.5 * length3(cross);
            let normal = normalized3(cross);
            let centroid = [
                (points[0][0] + points[1][0] + points[2][0]) / 3.0,
                (points[0][1] + points[1][1] + points[2][1]) / 3.0,
                (points[0][2] + points[1][2] + points[2][2]) / 3.0,
            ];
            out.push(Tri {
                key: range.key,
                points,
                normal,
                centroid,
                area,
            });
        }
    }
    out
}

impl Checker<'_> {
    /// Non-finite vertices and degenerate triangles in the emitted mesh.
    pub(super) fn check_mesh(&mut self, mesh: &LevelMesh) {
        for vertex in mesh.all_vertices() {
            let finite = vertex.pos.iter().all(|value| value.is_finite())
                && vertex.uv.iter().all(|value| value.is_finite())
                && vertex.color.iter().all(|value| value.is_finite())
                && vertex.normal.iter().all(|value| value.is_finite())
                && vertex.tangent.iter().all(|value| value.is_finite());
            if !finite {
                self.push(
                    "non-finite-vertex",
                    Severity::Error,
                    "mesh",
                    "a generated vertex carries a non-finite position, uv, colour or frame",
                    vertex.pos,
                );
                break;
            }
        }
        for range in &mesh.ranges {
            if !is_architecture_kind(range.key.kind) {
                continue;
            }
            let mut chunk: [[f32; 3]; 3] = [[0.0; 3]; 3];
            let mut filled = 0usize;
            for index in &range.indices {
                let Some(vertex) = range.vertices.get(usize::from(*index)) else {
                    continue;
                };
                if let Some(slot) = chunk.get_mut(filled) {
                    *slot = vertex.pos;
                }
                filled = filled.saturating_add(1);
                if filled < 3 {
                    continue;
                }
                filled = 0;
                let area =
                    0.5 * length3(cross3(sub3(chunk[1], chunk[0]), sub3(chunk[2], chunk[0])));
                let coincident = distance_sq(chunk[0], chunk[1]) <= 1.0e-12
                    || distance_sq(chunk[1], chunk[2]) <= 1.0e-12
                    || distance_sq(chunk[0], chunk[2]) <= 1.0e-12;
                if area <= 1.0e-9 || coincident {
                    self.push(
                        "degenerate-face",
                        Severity::Error,
                        format!("{:?} m{}", range.key.kind, range.key.material),
                        format!(
                            "zero-area or repeated-corner triangle (area {area:.3e} m², points {chunk:?})"
                        ),
                        chunk[0],
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Duplicate and coplanar surfaces
// ---------------------------------------------------------------------------

type CoplanarBounds = [(f32, f32); 3];

#[derive(Clone, Copy)]
struct CoplanarItem {
    index: usize,
    bounds: CoplanarBounds,
}

struct CoplanarNode {
    bounds: CoplanarBounds,
    span: std::ops::Range<usize>,
    children: Option<[usize; 2]>,
}

fn overlap_bounds(first: &CoplanarBounds, second: &CoplanarBounds) -> bool {
    first
        .iter()
        .zip(second)
        .all(|(a, b)| a.0 <= b.1 + OVERLAP_BOUNDS_EPS_M && b.0 <= a.1 + OVERLAP_BOUNDS_EPS_M)
}

fn build_coplanar_tree(
    order: &mut [CoplanarItem],
    offset: usize,
    nodes: &mut Vec<CoplanarNode>,
) -> Option<usize> {
    let mut union = [(f32::INFINITY, f32::NEG_INFINITY); 3];
    for item in order.iter() {
        for (target, span) in union.iter_mut().zip(item.bounds) {
            target.0 = target.0.min(span.0);
            target.1 = target.1.max(span.1);
        }
    }
    let id = nodes.len();
    nodes.push(CoplanarNode {
        bounds: union,
        span: offset..offset.checked_add(order.len())?,
        children: None,
    });
    if order.len() > 4 {
        let width = |span: &(f32, f32)| f64::from(span.1) - f64::from(span.0);
        let axis = union
            .iter()
            .enumerate()
            .max_by(|first, second| width(first.1).total_cmp(&width(second.1)))
            .map_or(0, |(axis, _)| axis);
        let middle = order.len() / 2;
        let _partition = order.select_nth_unstable_by(middle, |first, second| {
            match (first.bounds.get(axis), second.bounds.get(axis)) {
                (Some(a), Some(b)) => {
                    let centre_a = f64::from(a.0) + f64::from(a.1);
                    let centre_b = f64::from(b.0) + f64::from(b.1);
                    centre_a
                        .total_cmp(&centre_b)
                        .then(first.index.cmp(&second.index))
                }
                _ => first.index.cmp(&second.index),
            }
        });
        let (left, right) = order.split_at_mut_checked(middle)?;
        let left_id = build_coplanar_tree(left, offset, nodes)?;
        let right_id = build_coplanar_tree(right, offset.checked_add(middle)?, nodes)?;
        nodes.get_mut(id)?.children = Some([left_id, right_id]);
    }
    Some(id)
}

/// Conservative three-dimensional pairs, independent of plane bins and origin.
///
/// A balanced AABB tree rejects distant Z/Y spans before testing leaf pairs.
/// The former X-only sweep spent its entire pair budget on separated floors in
/// the Backrooms. Pair tests retain the caller's bound, including rejected leaf
/// pairs. Tree storage is at most twice the bounded input count; traversal has
/// its own finite work allowance. Exceeding either bound reports incomplete.
fn coplanar_candidates(triangles: &[Tri], limit: usize) -> (Vec<(usize, usize)>, bool) {
    const MAX_INPUT_TRIANGLES: usize = 2_000_000;
    if triangles.len() > MAX_INPUT_TRIANGLES {
        return (Vec::new(), false);
    }
    let mut order: Vec<CoplanarItem> = triangles
        .iter()
        .enumerate()
        .filter(|(_, triangle)| triangle.area > 1.0e-9)
        .map(|(index, triangle)| CoplanarItem {
            index,
            bounds: std::array::from_fn(|axis| {
                triangle
                    .points
                    .iter()
                    .filter_map(|point| point.get(axis).copied())
                    .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), value| {
                        (low.min(value), high.max(value))
                    })
            }),
        })
        .collect();
    if order.is_empty() {
        return (Vec::new(), true);
    }
    let mut nodes = Vec::with_capacity(order.len().saturating_mul(2));
    let Some(root) = build_coplanar_tree(&mut order, 0, &mut nodes) else {
        return (Vec::new(), false);
    };
    let node_limit = order
        .len()
        .saturating_mul(64)
        .saturating_add(limit.saturating_mul(32));
    let mut node_work = 0usize;
    let mut pair_work = 0usize;
    let mut pairs = Vec::new();
    let mut stack = Vec::with_capacity(64);
    for first in &order {
        stack.push(root);
        while let Some(id) = stack.pop() {
            if node_work >= node_limit {
                pairs.sort_unstable();
                return (pairs, false);
            }
            node_work = node_work.saturating_add(1);
            let Some(node) = nodes.get(id) else {
                return (pairs, false);
            };
            if !overlap_bounds(&first.bounds, &node.bounds) {
                continue;
            }
            if let Some(children) = node.children {
                stack.extend(children);
                continue;
            }
            let Some(leaf) = order.get(node.span.clone()) else {
                return (pairs, false);
            };
            for second in leaf {
                if second.index <= first.index {
                    continue;
                }
                if pair_work >= limit {
                    pairs.sort_unstable();
                    return (pairs, false);
                }
                pair_work = pair_work.saturating_add(1);
                if overlap_bounds(&first.bounds, &second.bounds) {
                    pairs.push((first.index, second.index));
                }
            }
        }
    }
    pairs.sort_unstable();
    (pairs, true)
}

impl Checker<'_> {
    fn incomplete_overlap_audit(&mut self) {
        self.push(
            "geometry-check-incomplete",
            Severity::Error,
            "coplanar candidate budget",
            "coplanar candidate budget exhausted; this audit is incomplete",
            [0.0; 3],
        );
    }

    /// Confirmed duplicated coplanar surfaces: two triangles on one plane
    /// whose projected areas overlap by more than a threshold.
    pub(super) fn check_duplicate_surfaces(&mut self, triangles: &[Tri]) {
        let (pairs, complete) = coplanar_candidates(triangles, 2_000_000);
        if !complete {
            self.incomplete_overlap_audit();
        }
        for (first, second) in pairs {
            if self.cancelled() {
                return;
            }
            let (Some(a), Some(b)) = (triangles.get(first), triangles.get(second)) else {
                continue;
            };
            // The conservative spatial pass admits tilted and nearby faces;
            // require actual parallel planes before measuring overlap.
            if dot3(a.normal, b.normal).abs() < 0.999_999 {
                continue;
            }
            let separation = b
                .points
                .iter()
                .map(|point| dot3(a.normal, sub3(*point, a.points[0])).abs())
                .fold(0.0_f32, f32::max);
            if separation > OVERLAP_PLANE_EPS_M {
                continue;
            }
            let area = triangle_overlap_area(a, b);
            if area <= OVERLAP_AREA_EPS_M2 {
                continue;
            }
            if area <= SLIVER_AREA_EPS_M2 {
                self.push_surfaces(
                    "coplanar-sliver",
                    Severity::Warning,
                    format!("{:?} m{}", a.key.kind, a.key.material),
                    format!(
                        "a {area:.5} m² coplanar overlap sliver at a joint \
                                 (a at {:.2},{:.2},{:.2}; b at {:.2},{:.2},{:.2})",
                        a.centroid[0],
                        a.centroid[1],
                        a.centroid[2],
                        b.centroid[0],
                        b.centroid[1],
                        b.centroid[2]
                    ),
                    [a, b],
                );
                continue;
            }
            let same_family_horizontal = a.key.kind == b.key.kind
                && matches!(a.key.kind, SurfaceKind::Floor | SurfaceKind::Ceiling);
            if same_family_horizontal {
                // Overlapping rooms emit both floors/ceilings by design
                // (documented), so this is a heuristic: unless an
                // author annotates the area, it is reported so a
                // genuinely doubled slab is still visible in the
                // report.
                self.push_surfaces(
                    "overlap-emission",
                    Severity::Warning,
                    format!("{:?} m{}", a.key.kind, a.key.material),
                    format!(
                        "two {:?} surfaces share a plane and overlap by {area:.4} m² \
                                 (a at {:.2},{:.2},{:.2}; b at {:.2},{:.2},{:.2}); \
                                 overlapping rooms emit both, a doubled slab is a defect",
                        a.key.kind,
                        a.centroid[0],
                        a.centroid[1],
                        a.centroid[2],
                        b.centroid[0],
                        b.centroid[1],
                        b.centroid[2]
                    ),
                    [a, b],
                );
                continue;
            }
            if dot3(a.normal, b.normal) < -0.5 {
                // The same plane covered twice with opposite facings is
                // a reversed face *or* a legitimate back-to-back pair
                // (two stacked walls' caps at one junction); without
                // solid semantics the checker cannot tell them apart,
                // so this stays a heuristic warning.
                self.push_surfaces(
                    opposite_plane_check(a, b),
                    Severity::Warning,
                    format!("{:?} m{}", a.key.kind, a.key.material),
                    format!(
                        "two coplanar faces overlap by {area:.4} m² with opposite normals \
                                 (a m{} at {:.2},{:.2},{:.2}; b m{} at {:.2},{:.2},{:.2})",
                        a.key.material,
                        a.centroid[0],
                        a.centroid[1],
                        a.centroid[2],
                        b.key.material,
                        b.centroid[0],
                        b.centroid[1],
                        b.centroid[2]
                    ),
                    [a, b],
                );
            } else {
                self.push_surfaces(
                            "duplicate-surface",
                            Severity::Error,
                            format!("{:?} m{}", a.key.kind, a.key.material),
                            format!(
                                "coplanar surfaces overlap by {area:.4} m²: a m{} {:?} n{:?} b m{} {:?} n{:?}",
                                a.key.material, a.points, a.normal, b.key.material, b.points, b.normal
                            ),
                            [a, b],
                        );
            }
        }
    }
}

/// Quantises a float to whole millimetres as an integer key.
pub(super) fn quantize(value: f32) -> i32 {
    let scaled = (value * 1000.0).round();
    if !scaled.is_finite() {
        return 0;
    }
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "Rounded coordinates are checked finite and clamped within i32 range before the integral conversion."
    )]
    let key = scaled.clamp(-2.0e9, 2.0e9) as i32;
    key
}

/// Overlap area of two triangles projected onto their shared plane.
fn triangle_overlap_area(a: &Tri, b: &Tri) -> f32 {
    let (axis, _) = dominant_axis(a.normal);
    let mut subject: Vec<[f32; 2]> = project_triangle(a.points, axis);
    let mut clip: Vec<[f32; 2]> = project_triangle(b.points, axis);
    // Both the clip intersections and the shoelace area difference products of
    // world coordinates; at a world position of a few hundred metres those
    // products' rounding dwarfs a real zero-area contact and the checker would
    // report a clean joint as an overlap. Subtracting one shared local origin
    // makes the computation translation-invariant: the same joint reports the
    // same area at the origin and at 2 km.
    let origin = subject.first().copied().unwrap_or([0.0, 0.0]);
    for point in subject.iter_mut().chain(clip.iter_mut()) {
        point[0] -= origin[0];
        point[1] -= origin[1];
    }
    if polygon_area(&subject) < 0.0 {
        subject.reverse();
    }
    if polygon_area(&clip) < 0.0 {
        clip.reverse();
    }
    let len = clip.len();
    for index in 0..len {
        let (Some(from), Some(to)) = (clip.get(index), clip.get(wrap_next(index, len))) else {
            continue;
        };
        subject = clip_polygon_left(&subject, *from, *to);
        if subject.len() < 3 {
            return 0.0;
        }
    }
    polygon_area(&subject).abs()
}

/// Projects a triangle to 2D by dropping `axis`.
pub(super) fn project_triangle(points: [[f32; 3]; 3], axis: usize) -> Vec<[f32; 2]> {
    points
        .iter()
        .map(|point| match axis {
            0 => [point[1], point[2]],
            1 => [point[0], point[2]],
            _ => [point[0], point[1]],
        })
        .collect()
}

/// The next index in a cyclic polygon.
pub(super) const fn wrap_next(index: usize, len: usize) -> usize {
    let next = index.saturating_add(1);
    if next >= len { 0 } else { next }
}

/// Keeps the part of `polygon` left of `from -> to`.
pub(super) fn clip_polygon_left(
    polygon: &[[f32; 2]],
    from: [f32; 2],
    to: [f32; 2],
) -> Vec<[f32; 2]> {
    let mut out = Vec::with_capacity(polygon.len().saturating_add(2));
    let edge = [to[0] - from[0], to[1] - from[1]];
    let inside = |point: [f32; 2]| {
        let relative = [point[0] - from[0], point[1] - from[1]];
        edge[0].mul_add(relative[1], -(edge[1] * relative[0])) >= -1.0e-6
    };
    let len = polygon.len();
    for index in 0..len {
        let (Some(current), Some(next)) = (polygon.get(index), polygon.get(wrap_next(index, len)))
        else {
            continue;
        };
        let current_inside = inside(*current);
        let next_inside = inside(*next);
        if current_inside {
            out.push(*current);
        }
        if current_inside != next_inside {
            let relative = [next[0] - current[0], next[1] - current[1]];
            let denominator = edge[0].mul_add(relative[1], -(edge[1] * relative[0]));
            if denominator.abs() > 1.0e-9 {
                let numerator =
                    edge[0].mul_add(from[1] - current[1], -(edge[1] * (from[0] - current[0])));
                let t = numerator / denominator;
                out.push([
                    t.mul_add(relative[0], current[0]),
                    t.mul_add(relative[1], current[1]),
                ]);
            }
        }
    }
    out
}

/// Signed area of a 2D polygon (positive counter-clockwise).
pub(super) fn polygon_area(polygon: &[[f32; 2]]) -> f32 {
    let mut sum = 0.0_f32;
    let len = polygon.len();
    for index in 0..len {
        let (Some(a), Some(b)) = (polygon.get(index), polygon.get(wrap_next(index, len))) else {
            continue;
        };
        sum += a[0].mul_add(b[1], -(b[0] * a[1]));
    }
    sum * 0.5
}

/// The axis a plane's normal is most aligned with.
pub(super) fn dominant_axis(normal: [f32; 3]) -> (usize, f32) {
    let mut axis = 0usize;
    let mut best = normal[0].abs();
    for (candidate, value) in normal.iter().enumerate().skip(1) {
        if value.abs() > best {
            best = value.abs();
            axis = candidate;
        }
    }
    (axis, best)
}

const fn opposite_plane_check(a: &Tri, b: &Tri) -> &'static str {
    if matches!(
        (a.key.kind, b.key.kind),
        (SurfaceKind::Floor, SurfaceKind::Ceiling) | (SurfaceKind::Ceiling, SurfaceKind::Floor)
    ) {
        "shared-storey-plane"
    } else {
        "reversed-face"
    }
}
