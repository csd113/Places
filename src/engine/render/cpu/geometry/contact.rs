//! Exact convex subtraction of contact surfaces from the visible mesh.
//! The original positions and UVs survive outside the intersecting solid.
use super::{Vertex, WALL_COINCIDENCE_EPS, WallCoverage, quad_normal};
use crate::engine::{
    level::{
        FloorRect, LevelDef, LevelSurfaces, SegmentSlice, WallAxis, WallDef, WallFrame, WallSlice,
        construction::WindowFace,
    },
    spatial::Aabb,
};
use glam::Vec3;
use std::collections::HashMap;

/// Horizontal room surfaces have different clipping rules from vertical trim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PatchKind {
    ChordCap(FloorRect),
    Floor,
    Ceiling,
    Wall,
    Section(usize, WallAxis),
    End(usize, WallAxis),
    /// The slice identifier is present on end faces, which can be covered
    /// by an adjacent slice of their own wall.
    Segment(usize, Option<u32>),
    Backing,
    Skirt,
}

#[derive(Clone, Copy)]
struct Plane {
    normal: Vec3,
    offset: f32,
    edge: Option<[(f32, f32); 2]>,
}
impl Plane {
    const fn new(normal: Vec3, offset: f32) -> Self {
        Self {
            normal,
            offset,
            edge: None,
        }
    }

    fn distance(self, point: [f32; 3]) -> f32 {
        self.normal.dot(Vec3::from_array(point)) - self.offset
    }

    // Solving the two sides of a joint independently can round them to
    // different coordinates. Use the actual prism corner when the cut
    // reaches it, and preserve constant coordinates on a straight run.
    fn intersection(self, from: Vertex, to: Vertex, fraction: f32) -> Vertex {
        let mut hit = interpolate(from, to, fraction);
        let Some([start, end]) = self.edge else {
            return hit;
        };
        let [x, y, z] = hit.pos;
        for (px, pz) in [start, end] {
            if Vec3::new(x - px, 0.0, z - pz).length_squared() <= CONTACT_POINT_SQUARED {
                hit.pos = [px, y, pz];
                return hit;
            }
        }
        if start.0.to_bits() == end.0.to_bits() {
            hit.pos[0] = start.0;
        }
        if start.1.to_bits() == end.1.to_bits() {
            hit.pos[2] = start.1;
        }
        hit
    }
}
#[derive(Clone, Copy)]
enum WallOwner {
    Axis(usize, WallAxis),
    Segment(usize, u32),
}
struct Solid {
    wall_owner: Option<WallOwner>,
    follows_ceiling: bool,
    trim_owner: Option<usize>,
    covers_trim: bool,
    window_face: Option<WindowFace>,
    bounds: Aabb,
    planes: Vec<Plane>,
}
enum Node {
    Leaf {
        bounds: Aabb,
        solids: Vec<Solid>,
    },
    Branch {
        bounds: Aabb,
        left: Box<Self>,
        right: Box<Self>,
    },
}
impl Node {
    fn build(mut solids: Vec<Solid>) -> Self {
        let bounds = solids.iter().fold(Aabb::EMPTY, |a, b| a.union(&b.bounds));
        if solids.len() <= 8 {
            return Self::Leaf { bounds, solids };
        }
        let axis = if bounds.max[0] - bounds.min[0] >= bounds.max[2] - bounds.min[2] {
            0
        } else {
            2
        };
        solids.sort_by(|a, b| {
            a.bounds
                .centre()
                .get(axis)
                .unwrap_or(&0.0)
                .total_cmp(b.bounds.centre().get(axis).unwrap_or(&0.0))
        });
        let right = solids.split_off(solids.len() / 2);
        Self::Branch {
            bounds,
            left: Box::new(Self::build(solids)),
            right: Box::new(Self::build(right)),
        }
    }
    const fn bounds(&self) -> Aabb {
        match self {
            Self::Leaf { bounds, solids: _ }
            | Self::Branch {
                bounds,
                left: _,
                right: _,
            } => *bounds,
        }
    }
    fn query<'a>(&'a self, bounds: Aabb, out: &mut Vec<&'a Solid>) {
        if !overlaps(self.bounds(), bounds, 0.00001) {
            return;
        }
        match self {
            Self::Leaf { solids, bounds: _ } => {
                out.extend(
                    solids
                        .iter()
                        .filter(|s| overlaps(s.bounds, bounds, 0.00001)),
                );
            }
            Self::Branch {
                left,
                right,
                bounds: _,
            } => {
                left.query(bounds, out);
                right.query(bounds, out);
            }
        }
    }
}
fn overlaps(a: Aabb, b: Aabb, tolerance: f32) -> bool {
    a.min.iter().zip(a.max).zip(b.min.iter().zip(b.max)).all(
        |((low, high), (other_low, other_high))| {
            *low <= other_high + tolerance && high >= *other_low - tolerance
        },
    )
}

/// Built once per mesh, with a bounded spatial tree instead of a scene scan per face.
pub(super) struct Contacts {
    root: Node,
    cap_groups: Vec<usize>,
    fit_architecture: bool,
}
impl Contacts {
    pub(super) fn new(
        level: &LevelDef,
        surfaces: &LevelSurfaces<'_>,
        walls: &[WallCoverage],
    ) -> Self {
        let mut solids = Vec::new();
        let fit_architecture = !level.baseboards.is_empty()
            || level.wall_segments.iter().any(|s| s.trim.is_some())
            || level.walls.iter().any(|p| p.trim.is_some())
            || level.columns.iter().any(|p| p.trim.is_some())
            || level.pillars.iter().any(|p| p.trim.is_some())
            || level.arc_walls.iter().any(|p| p.trim.is_some())
            || level.walls.iter().any(|w| {
                w.openings
                    .iter()
                    .any(|o| o.recess.is_some() || o.surround.is_some())
            })
            || level.rooms.iter().any(|r| !r.tunnels.is_empty());
        for piece in crate::engine::level::construction::mesh_pieces(level) {
            let mut volume = box_prism(piece.bounds.min, piece.bounds.max, piece.faceted_base);
            volume.covers_trim = true;
            volume.window_face = piece.window_face;
            solids.push(volume);
        }
        for (index, wall) in level.walls.iter().enumerate() {
            let owner = walls.get(index).map_or(index, |coverage| coverage.owner);
            for slice in surfaces.wall_mesh_slices(wall) {
                wall_prisms(&mut solids, surfaces, wall, owner, &slice);
            }
        }
        for (index, wall) in level.wall_segments.iter().enumerate() {
            let Some(frame) = wall.frame() else { continue };
            let owner = level.walls.len().saturating_add(index);
            for slice in surfaces.segment_slices(wall) {
                segment_prisms(&mut solids, frame, owner, slice);
            }
        }
        for column in &level.columns {
            let (x0, x1, z0, z1) = column.bounds();
            solids.push(prism(
                &[(x0, z0), (x1, z0), (x1, z1), (x0, z1)],
                column.base_y(surfaces),
                column.top_y(surfaces),
            ));
        }
        for pillar in &level.pillars {
            solids.push(prism(
                &pillar.polygon_points(),
                pillar.base_y(surfaces),
                pillar.top_y(surfaces),
            ));
        }
        for arc in &level.arc_walls {
            let base = arc.base_y(surfaces);
            for [start, end] in arc.chords(surfaces) {
                let corners = [start.inner, start.outer, end.outer, end.inner];
                if (start.top - end.top).abs() <= f32::EPSILON {
                    solids.push(prism(&corners, base, start.top));
                } else {
                    // A varying roof has two planes on the same diagonal
                    // as the cap triangles. Keep the rising part of both.
                    for (points, heights) in [
                        (
                            [start.inner, start.outer, end.outer],
                            [start.top, start.top, end.top],
                        ),
                        (
                            [start.inner, end.outer, end.inner],
                            [start.top, end.top, end.top],
                        ),
                    ] {
                        solids.push(arc_prism(points, heights, base));
                    }
                }
            }
        }
        for (index, board) in level.baseboards.iter().enumerate() {
            let (sx, ex) = board.span_at(board.thickness());
            let (dx, dz) = board.direction();
            let (ax, az) = board.across();
            let point = |along: f32, across: f32| {
                (
                    dx.mul_add(along, ax.mul_add(across, board.x)),
                    dz.mul_add(along, az.mul_add(across, board.z)),
                )
            };
            let points = [
                (board.x, board.z),
                board.point_at(1.0, 0.0),
                point(ex, board.thickness()),
                point(sx, board.thickness()),
            ];
            let mut volume = prism(
                &points,
                board.base_y(surfaces),
                board.base_y(surfaces) + board.height(),
            );
            volume.trim_owner = Some(index);
            solids.push(volume);
        }
        Self {
            root: Node::build(solids),
            cap_groups: walls.iter().map(|wall| wall.cap_group).collect(),
            fit_architecture,
        }
    }

    /// A box with a strict inset in plan is hidden only if the complete
    /// vertical extent lies inside one real prism, including its roof and arch.
    pub(super) fn wall_contains(&self, min: [f32; 3], max: [f32; 3]) -> bool {
        let mut candidates = Vec::new();
        self.root.query(Aabb { min, max }, &mut candidates);
        let inset = super::WALL_COINCIDENCE_EPS;
        candidates.iter().any(|solid| {
            solid.wall_owner.is_some()
                && min[0] > solid.bounds.min[0] + inset
                && max[0] < solid.bounds.max[0] - inset
                && min[2] > solid.bounds.min[2] + inset
                && max[2] < solid.bounds.max[2] - inset
                && solid.planes.iter().all(|plane| {
                    let low = Vec3::from_array(min);
                    let high = Vec3::from_array(max);
                    let corner = Vec3::select(plane.normal.cmplt(Vec3::ZERO), high, low);
                    plane.distance(corner.to_array()) >= -inset
                })
        })
    }

    /// The ordinary contact clip keeps both outward-facing coplanar faces.
    /// Give the matching window finish priority in the wall emitter's rectangle
    /// coordinates (X/Z for a sill, wall thickness/Y for a jamb).
    pub(super) fn window_coverage(
        &self,
        face: WindowFace,
        at: f32,
        (a0, a1, b0, b1): (f32, f32, f32, f32),
    ) -> impl Iterator<Item = (f32, f32, f32, f32)> {
        let point = |a, b| match face {
            WindowFace::SillTop => [a, at, b],
            WindowFace::Jamb {
                axis: WallAxis::X,
                positive: _,
            } => [at, b, a],
            WindowFace::Jamb {
                axis: WallAxis::Z,
                positive: _,
            } => [a, b, at],
        };
        let mut candidates = Vec::new();
        self.root.query(
            Aabb {
                min: point(a0, b0),
                max: point(a1, b1),
            },
            &mut candidates,
        );
        candidates.into_iter().filter_map(move |solid| {
            if solid.window_face != Some(face) {
                return None;
            }
            let [x0, y0, z0] = solid.bounds.min;
            let [x1, y1, z1] = solid.bounds.max;
            let (plane, rect) = match face {
                WindowFace::SillTop => (y1, (x0, x1, z0, z1)),
                WindowFace::Jamb {
                    axis: WallAxis::X,
                    positive,
                } => (if positive { x1 } else { x0 }, (z0, z1, y0, y1)),
                WindowFace::Jamb {
                    axis: WallAxis::Z,
                    positive,
                } => (if positive { z1 } else { z0 }, (x0, x1, y0, y1)),
            };
            // A jamb touching the outside of its own wall does not cover
            // that wall's reveal. Only the projecting part can take priority.
            ((plane - at).abs() < 1.0e-6
                && rect.0 < a1 && rect.1 > a0
                && rect.2 < b1 && rect.3 > b0
                // Match emit_box: an enclosed piece supplies no visible finish.
                && !self.wall_contains(solid.bounds.min, solid.bounds.max))
            .then_some(rect)
        })
    }

    /// None leaves an unrelated or self-owned face untouched. A true result
    /// gives this cutter ownership even when both outer faces share a plane.
    fn paint(
        &self,
        kind: PatchKind,
        solid: &Solid,
        bounds: Aabb,
        normal: Vec3,
        fit: bool,
    ) -> Option<bool> {
        let Some(wall) = solid.wall_owner else {
            return fit.then_some(false);
        };
        let (other, other_axis) = match wall {
            WallOwner::Axis(index, axis) => (index, Some(axis)),
            WallOwner::Segment(index, _) => (index, None),
        };
        let (current, axis) = match kind {
            PatchKind::End(index, axis) if index == other => {
                // The opposite end of a neighbouring slice can share this
                // plane. Never subtract an end against its own solid.
                let (direction, lo, hi, at) = match axis {
                    WallAxis::X => (
                        normal.x,
                        solid.bounds.min[0],
                        solid.bounds.max[0],
                        bounds.min[0],
                    ),
                    WallAxis::Z => (
                        normal.z,
                        solid.bounds.min[2],
                        solid.bounds.max[2],
                        bounds.min[2],
                    ),
                };
                return (overlaps(bounds, solid.bounds, 0.0)
                    && !(direction > 0.0 && hi <= at || direction < 0.0 && lo >= at))
                    .then_some(false);
            }
            PatchKind::Segment(index, edge) if index == other => {
                return matches!((edge,wall),(Some(own), WallOwner::Segment(_,nearby)) if own!=nearby)
                    .then_some(false);
            }
            PatchKind::Section(index, axis) | PatchKind::End(index, axis) => (index, Some(axis)),
            PatchKind::Segment(index, _) => (index, None),
            PatchKind::Backing => return Some(true),
            PatchKind::Floor
            | PatchKind::Ceiling
            | PatchKind::Wall
            | PatchKind::ChordCap(_)
            | PatchKind::Skirt => return fit.then_some(false),
        };
        if current == other || !overlaps(bounds, solid.bounds, 0.0) {
            return None;
        }
        if normal.y.abs() > 0.99 {
            // Earlier unions own crossing caps; the last paint wins within
            // one union. A hidden roof cannot replace an exposed rigid cap.
            let order = |index| {
                (
                    self.cap_groups.get(index).copied().unwrap_or(index),
                    std::cmp::Reverse(index),
                )
            };
            return Some(
                !(normal.y > 0.99 && solid.follows_ceiling) && order(other) < order(current),
            );
        }
        // A crossing axis wall's long face precedes the abutting end. The
        // authored sequence resolves all other coplanar vertical finishes.
        Some(match (axis, other_axis) {
            (Some(WallAxis::Z), Some(WallAxis::X)) => normal.z.abs() > 0.99,
            (Some(WallAxis::X), Some(WallAxis::Z)) => normal.x.abs() > 0.99,
            _ => other > current,
        })
    }

    fn clip(
        &self,
        polygon: Vec<Vertex>,
        normal: Vec3,
        owner: Option<usize>,
        kind: PatchKind,
    ) -> Vec<Vec<Vertex>> {
        let fit = self.fit_architecture || matches!(kind, PatchKind::Floor | PatchKind::Ceiling);
        if !fit
            && !matches!(
                kind,
                PatchKind::Section(..)
                    | PatchKind::End(..)
                    | PatchKind::Segment(..)
                    | PatchKind::Backing
            )
        {
            return vec![polygon];
        }
        let mut bounds = polygon.iter().fold(Aabb::EMPTY, |a, v| a.expanded(v.pos));
        let flat_ceiling =
            kind == PatchKind::Ceiling && bounds.min[1].to_bits() == bounds.max[1].to_bits();
        if flat_ceiling {
            // Use the same fit limit as a horizontal wall cap. Keep the
            // vertices (and every sloping roof plane) at their actual Y.
            bounds.min[1] -= WALL_COINCIDENCE_EPS;
        }
        let mut candidates = Vec::new();
        self.root.query(bounds, &mut candidates);
        let mut pieces = vec![polygon];
        for solid in candidates {
            if owner.is_some() && solid.trim_owner == owner {
                continue;
            }
            let Some(paint) = self.paint(kind, solid, bounds, normal, fit) else {
                continue;
            };
            let ceiling_fit =
                (flat_ceiling && solid.wall_owner.is_some() && solid.bounds.min[1] < bounds.min[1])
                    .then_some(bounds.min[1]);
            let mut next = Vec::new();
            for piece in pieces {
                next.extend(
                    subtract(piece, solid, normal, owner, paint, ceiling_fit)
                        .into_iter()
                        .map(clean_polygon)
                        .filter(|fragment| area(fragment) > 1.0e-9),
                );
            }
            pieces = next;
            if pieces.is_empty() {
                break;
            }
        }
        pieces
    }
}

/// Split the *oriented* prism only at the active roof's eaves and ridge.
/// Plane clipping retains the actual four sides at corners, tees and crossings.
fn segment_prisms(out: &mut Vec<Solid>, frame: WallFrame, owner: usize, slice: SegmentSlice) {
    let corners = slice.corners(frame).map(|point| (point.x, point.y));
    slice.roof_bands(frame, |axis, [low, high], slope| {
        let mut solid = prism(&corners, slice.bottom, slice.top);
        solid.wall_owner = Some(WallOwner::Segment(owner, slice.start.to_bits()));
        solid.follows_ceiling = slice.follows_ceiling();
        if let Some(roof) = solid.planes.get_mut(1) {
            let normal = Vec3::new(slope.x, -1.0, slope.z).normalize_or_zero();
            *roof = Plane::new(normal, normal.y * slope.y);
        }
        let (direction, lo, hi) = match axis {
            WallAxis::X => (Vec3::X, &mut solid.bounds.min[0], &mut solid.bounds.max[0]),
            WallAxis::Z => (Vec3::Z, &mut solid.bounds.min[2], &mut solid.bounds.max[2]),
        };
        if low > *lo {
            *lo = low;
            solid.planes.push(Plane::new(direction, low));
        }
        if high < *hi {
            *hi = high;
            solid.planes.push(Plane::new(negate(direction), -high));
        }
        // Clip the long sides first to avoid extending a short end cut all
        // the way across an otherwise unbroken floor or ceiling.
        solid.planes.sort_by_key(|plane| {
            let along = plane
                .normal
                .x
                .mul_add(frame.tangent.x, plane.normal.z * frame.tangent.y);
            (plane.normal.y != 0.0, along.abs() > 1.0e-5)
        });
        out.push(solid);
    });
}

/// Each strip is bounded by one roof plane and an optional arch underside.
/// Split at a ridge across the thickness just as the end faces do.
fn wall_prisms(
    out: &mut Vec<Solid>,
    surfaces: &LevelSurfaces<'_>,
    wall: &WallDef,
    owner: usize,
    slice: &WallSlice,
) {
    let (x, z) = wall.min_corner();
    let axis = wall.axis();
    let low = match axis {
        WallAxis::X => z,
        WallAxis::Z => x,
    };
    let high = low + wall.thickness();
    let mid = f32::midpoint(slice.start, slice.end);
    let follows = surfaces.wall_slice_follows_ceiling(wall, slice);
    let roof = |px, pz| surfaces.wall_span_ceiling(wall, mid, px, pz);
    let mut a = low;
    for b in surfaces
        .wall_cross_breaks(wall, mid)
        .into_iter()
        .flatten()
        .filter(|&t| t > low && t < high)
        .chain(std::iter::once(high))
    {
        let (x0, x1, z0, z1) = match axis {
            WallAxis::X => (x + slice.start, x + slice.end, a, b),
            WallAxis::Z => (a, b, z + slice.start, z + slice.end),
        };
        a = b;
        if x1 <= x0 || z1 <= z0 {
            continue;
        }
        let mut solid = box_prism(
            [x0, slice.bottom, z0],
            [x1, slice.top, z1],
            slice.sloped_bottom.map(|h| (axis, h)),
        );
        solid.wall_owner = Some(WallOwner::Axis(owner, axis));
        solid.follows_ceiling = follows;
        if wall.height.is_none() {
            let start = roof(x0, z0);
            let end = roof(x1, z1);
            let slope_x = roof(x1, z0) - start;
            let slope_z = roof(x0, z1) - start;
            let normal =
                Vec3::new(slope_x / (x1 - x0), -1.0, slope_z / (z1 - z0)).normalize_or_zero();
            let plane = Plane::new(normal, normal.dot(Vec3::new(x0, start, z0)));
            if follows && let Some(top) = solid.planes.get_mut(1) {
                *top = plane;
                solid.bounds.max[1] = start.max(end);
            } else if slice.top > start.min(end) {
                solid.planes.push(plane);
            }
        }
        // Clip against both sides of the wall before the ends of each
        // segment. Otherwise every facet of an arched lintel also splits
        // the two continuous strips of ceiling beside the wall.
        solid.planes.sort_by_key(|plane| {
            let along = match axis {
                WallAxis::X => plane.normal.x,
                WallAxis::Z => plane.normal.z,
            };
            (plane.normal.y != 0.0, along != 0.0)
        });
        out.push(solid);
    }
}

// Contacts clip render geometry, so an arch's underside must use its
// exact plane here. The conservative movement boxes extend below that plane.
fn box_prism(
    [x0, y0, z0]: [f32; 3],
    [x1, y1, z1]: [f32; 3],
    faceted_base: Option<(WallAxis, [f32; 2])>,
) -> Solid {
    let mut solid = prism(&[(x0, z0), (x1, z0), (x1, z1), (x0, z1)], y0, y1);
    if let Some((axis, [start_y, end_y])) = faceted_base
        && let Some(bottom) = solid.planes.first_mut()
    {
        let rise = end_y - start_y;
        let normal = match axis {
            WallAxis::X => Vec3::new(-rise, x1 - x0, 0.0),
            WallAxis::Z => Vec3::new(0.0, z1 - z0, -rise),
        }
        .normalize_or_zero();
        *bottom = Plane::new(normal, normal.dot(Vec3::new(x0, start_y, z0)));
    }
    solid
}

fn arc_prism(points: [(f32, f32); 3], heights: [f32; 3], base: f32) -> Solid {
    let mut solid = prism(&points, base, heights.into_iter().fold(base, f32::max));
    let point = |(x, z), y| Vec3::new(x, y, z);
    let [a, b, c] = [
        point(points[0], heights[0]),
        point(points[1], heights[1]),
        point(points[2], heights[2]),
    ];
    let mut normal = difference(b, a).cross(difference(c, a)).normalize_or_zero();
    if normal.y > 0.0 {
        normal = negate(normal);
    }
    if normal.y < 0.0
        && let Some(plane) = solid.planes.get_mut(1)
    {
        *plane = Plane::new(normal, normal.dot(a));
    }
    solid
}

fn prism(points: &[(f32, f32)], bottom: f32, top: f32) -> Solid {
    let mut bounds = Aabb::EMPTY;
    let divisor = f32::from(u16::try_from(points.len()).unwrap_or(1));
    let centre = points.iter().fold(Vec3::ZERO, |sum, (x, z)| {
        Vec3::new(sum.x + x / divisor, 0.0, sum.z + z / divisor)
    });
    let mut planes = vec![Plane::new(Vec3::Y, bottom), Plane::new(Vec3::NEG_Y, -top)];
    for (a, b) in points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .take(points.len())
    {
        bounds.expand([a.0, bottom, a.1]);
        bounds.expand([a.0, top, a.1]);
        let origin = Vec3::new(a.0, 0.0, a.1);
        let mut normal = Vec3::new(a.1 - b.1, 0.0, b.0 - a.0).normalize_or_zero();
        if normal.dot(difference(centre, origin)) < 0.0 {
            normal = negate(normal);
        }
        planes.push(Plane {
            normal,
            offset: normal.dot(origin),
            edge: Some([*a, *b]),
        });
    }
    Solid {
        bounds,
        planes,
        wall_owner: None,
        follows_ceiling: false,
        trim_owner: None,
        covers_trim: false,
        window_face: None,
    }
}

fn subtract(
    polygon: Vec<Vertex>,
    solid: &Solid,
    normal: Vec3,
    owner: Option<usize>,
    paint: bool,
    ceiling_fit: Option<f32>,
) -> Vec<Vec<Vertex>> {
    // Boundary surfaces facing out of this volume remain. A cap facing into
    // its neighbour is covered, even when it is exactly on the contact plane.
    if solid.planes.iter().any(|plane| {
        polygon.iter().all(|v| plane.distance(v.pos) <= 0.00001)
            && plane.normal.dot(normal) <= 0.0
            && !(paint && plane.normal.dot(normal)< -0.9999 && polygon.iter().all(|v|plane.distance(v.pos).abs()<1.0e-6))
            // Fitted frames own coincident trim ends; retaining both exterior
            // faces leaves the old baseboard visibly fighting the new jamb.
            && !(solid.covers_trim && owner.is_some())
            && owner
                .zip(solid.trim_owner)
                .is_none_or(|(current, other)| other >= current)
    }) {
        return vec![polygon];
    }
    let mut inside = polygon;
    let mut outside = Vec::new();
    for plane in &solid.planes {
        // The ownership check above decides coplanar faces. Keeping this same
        // face in both half-spaces would duplicate a complete horizontal cap.
        if ceiling_fit.is_some_and(|low| plane.normal == Vec3::NEG_Y && -plane.offset >= low)
            || inside
                .iter()
                .all(|vertex| plane.distance(vertex.pos).abs() < 1.0e-6)
        {
            continue;
        }
        let outer = clip_half(
            &inside,
            Plane {
                normal: negate(plane.normal),
                offset: -plane.offset,
                edge: plane.edge,
            },
        );
        if area(&outer) > 1.0e-9 {
            outside.push(outer);
        }
        inside = clip_half(&inside, *plane);
        if area(&inside) <= 1.0e-9 {
            break;
        }
    }
    outside
}
fn clip_half(polygon: &[Vertex], plane: Plane) -> Vec<Vertex> {
    let mut out = Vec::new();
    let Some(mut previous) = polygon.last().copied() else {
        return out;
    };
    let mut previous_distance = plane.distance(previous.pos);
    for vertex in polygon {
        let distance = plane.distance(vertex.pos);
        if (distance >= 0.0) != (previous_distance >= 0.0) {
            out.push(plane.intersection(
                previous,
                *vertex,
                previous_distance / (previous_distance - distance),
            ));
        }
        if distance >= 0.0 {
            out.push(*vertex);
        }
        previous = *vertex;
        previous_distance = distance;
    }
    out
}
fn interpolate(a: Vertex, b: Vertex, t: f32) -> Vertex {
    let mix = |x: f32, y: f32| (y - x).mul_add(t, x);
    Vertex {
        pos: std::array::from_fn(|i| {
            mix(
                a.pos.get(i).copied().unwrap_or(0.0),
                b.pos.get(i).copied().unwrap_or(0.0),
            )
        }),
        color: std::array::from_fn(|i| {
            mix(
                a.color.get(i).copied().unwrap_or(0.0),
                b.color.get(i).copied().unwrap_or(0.0),
            )
        }),
        uv: std::array::from_fn(|i| {
            mix(
                a.uv.get(i).copied().unwrap_or(0.0),
                b.uv.get(i).copied().unwrap_or(0.0),
            )
        }),
        ..a
    }
}
fn area(polygon: &[Vertex]) -> f32 {
    let Some(first) = polygon.first() else {
        return 0.0;
    };
    let origin = Vec3::from_array(first.pos);
    polygon
        .windows(2)
        .filter_map(|pair| {
            let &[a, b] = pair else { return None };
            Some(
                (difference(Vec3::from_array(a.pos), origin))
                    .cross(difference(Vec3::from_array(b.pos), origin))
                    .length()
                    * 0.5,
            )
        })
        .sum()
}

/// Replace the newly appended quad with its visible pieces.
pub(super) fn clip_quad(
    contacts: &Contacts,
    vertices: &mut Vec<Vertex>,
    first: usize,
    kind: PatchKind,
    owner: Option<usize>,
) {
    let Some(&[corner_a, corner_b, corner_c, _, _, corner_d]) =
        vertices.get(first..).and_then(|v| v.first_chunk::<6>())
    else {
        return;
    };
    let points = [corner_a.pos, corner_b.pos, corner_c.pos, corner_d.pos];
    let normal = Vec3::from_array(quad_normal(points));
    let mut polygon = vec![corner_a, corner_b, corner_c];
    if difference(
        Vec3::from_array(corner_d.pos),
        Vec3::from_array(corner_c.pos),
    )
    .length_squared()
        > 1.0e-18
    {
        polygon.push(corner_d);
    }
    if let PatchKind::ChordCap(rect) = kind {
        for (axis, offset) in [
            (Vec3::X, rect.x0),
            (Vec3::NEG_X, -rect.x1),
            (Vec3::Z, rect.z0),
            (Vec3::NEG_Z, -rect.z1),
        ] {
            polygon = clip_half(&polygon, Plane::new(axis, offset));
        }
        polygon = clean_polygon(polygon);
        if area(&polygon) <= 1.0e-9 {
            vertices.truncate(first);
            return;
        }
    }
    let pieces = contacts.clip(polygon, normal, owner, kind);
    if let [piece] = pieces.as_slice()
        && piece.as_slice() == [corner_a, corner_b, corner_c, corner_d]
    {
        return;
    }
    vertices.truncate(first);
    for mut piece in pieces {
        emit_clipped_piece(vertices, &mut piece, normal);
    }
}

// A plane through the origin has a single key even when a cut produces −0.
fn coordinate(value: f32) -> u32 {
    if value == 0.0 { 0 } else { value.to_bits() }
}

/// Index the upper edges of vertical faces after openings, finish runs and
/// contacts have split them. Only a ceiling edge in that wall plane can join.
#[derive(Default)]
pub(super) struct WallTops {
    along_x: HashMap<u32, Vec<(Vec3, Vec3)>>,
    along_z: HashMap<u32, Vec<(Vec3, Vec3)>>,
    diagonal: Vec<(Vec3, Vec3)>,
}

impl WallTops {
    pub(super) fn add(&mut self, vertices: &[Vertex]) {
        for &[a, b, c, _, _, d] in vertices.as_chunks::<6>().0 {
            let normal = Vec3::from_array(quad_normal([a.pos, b.pos, c.pos, d.pos]));
            if normal.y.abs() > 1.0e-5 {
                continue;
            }
            for (start, end) in perimeter(&[a, b, c, d]) {
                let from = Vec3::from_array(start.pos);
                let to = Vec3::from_array(end.pos);
                // The inside of the face is below its upper boundary.
                if normal.cross(difference(to, from)).y >= 0.0 {
                    continue;
                }
                let ends = if coordinate(from.z) == coordinate(to.z) {
                    self.along_x.entry(coordinate(from.z)).or_default()
                } else if coordinate(from.x) == coordinate(to.x) {
                    self.along_z.entry(coordinate(from.x)).or_default()
                } else {
                    &mut self.diagonal
                };
                ends.extend([(from, to), (to, from)]);
            }
        }
    }

    pub(super) fn finish(&mut self) {
        self.diagonal
            .sort_unstable_by(|(a, _), (b, _)| a.x.total_cmp(&b.x));
    }

    fn candidates(&self, start: Vec3, end: Vec3) -> &[(Vec3, Vec3)] {
        let matches = if coordinate(start.z) == coordinate(end.z) {
            self.along_x.get(&coordinate(start.z))
        } else if coordinate(start.x) == coordinate(end.x) {
            self.along_z.get(&coordinate(start.x))
        } else {
            let margin = CONTACT_POINT_SQUARED.sqrt();
            let left = self
                .diagonal
                .partition_point(|(v, _)| v.x < start.x.min(end.x) - margin);
            let right = self
                .diagonal
                .partition_point(|(v, _)| v.x <= start.x.max(end.x) + margin);
            return self.diagonal.get(left..right).unwrap_or_default();
        };
        matches.map_or(&[], Vec::as_slice)
    }
}

/// Independent cuts of one boundary can round to different positions. The
/// opposite end might itself be split, so require overlapping edge directions,
/// not identical lengths. Only the position is shared between incident faces.
fn match_clipped_corners(pieces: &mut [(Vec<Vertex>, Vec3)], cuts: &mut [(Vec3, Vec3)]) {
    cuts.sort_unstable_by(|(a, _), (b, _)| {
        a.x.total_cmp(&b.x)
            .then_with(|| a.z.total_cmp(&b.z))
            .then_with(|| a.y.total_cmp(&b.y))
    });
    let key = |point: Vec3| point.to_array().map(coordinate);
    let mut matches = HashMap::new();
    let margin = CONTACT_POINT_SQUARED.sqrt();
    for (index, &(start, end)) in cuts.iter().enumerate() {
        let edge = difference(end, start);
        let representative = matches.get(&key(start)).copied().unwrap_or(start);
        // Long runs of grid cells share one X. Within that run the Z
        // order bounds the search, but the next X may also be in range.
        let later = cuts.get(index.saturating_add(1)..).unwrap_or_default();
        let (aligned, other_x) = later
            .split_at(later.partition_point(|(point, _)| point.x.to_bits() == start.x.to_bits()));
        let same = aligned.iter().take_while(|(p, _)| p.z - start.z <= margin);
        let near = other_x.iter().take_while(|(p, _)| p.x - start.x <= margin);
        for &(point, adjacent) in same.chain(near) {
            if point == start
                || difference(point, representative).length_squared() > CONTACT_POINT_SQUARED
            {
                continue;
            }
            let other = difference(adjacent, point);
            if edge.dot(other) > 0.0
                && edge.cross(other).length_squared()
                    <= CONTACT_POINT_SQUARED * edge.length_squared().max(other.length_squared())
            {
                // Sorted order selects a single endpoint independently of
                // which polygon the clipper visited first.
                let _entry = matches.entry(key(point)).or_insert(representative);
            }
        }
    }
    if matches.is_empty() {
        return;
    }
    let joined = |point| matches.get(&key(point)).copied().unwrap_or(point);
    for (piece, _) in pieces {
        for corner in piece {
            corner.pos = joined(Vec3::from_array(corner.pos)).to_array();
        }
    }
    for (point, adjacent) in cuts.iter_mut() {
        *point = joined(*point);
        *adjacent = joined(*adjacent);
    }
    cuts.sort_unstable_by(|a, b| a.0.x.total_cmp(&b.0.x));
}

/// Merge boundaries and contact cuts can both split just one side of a
/// shared edge. After projection a long edge and a row of shorter ones
/// can round to different pixels. Match the cuts within one material grid
/// before triangulation so the two sides submit identical edge endpoints.
pub(super) fn clip_surface_grid(
    contacts: &Contacts,
    vertices: &mut Vec<Vertex>,
    first: usize,
    ceiling: Option<&WallTops>,
) {
    let kind = if ceiling.is_some() {
        PatchKind::Ceiling
    } else {
        PatchKind::Floor
    };
    let Some(grid) = vertices.get(first..) else {
        return;
    };
    let mut pieces = Vec::new();
    for &[a, b, c, _, _, d] in grid.as_chunks::<6>().0 {
        let normal = Vec3::from_array(quad_normal([a.pos, b.pos, c.pos, d.pos]));
        for piece in contacts.clip(vec![a, b, c, d], normal, None, kind) {
            pieces.push((piece, normal));
        }
    }
    vertices.truncate(first);
    let mut cuts = Vec::new();
    if pieces.len() > 1 {
        for (piece, _) in &pieces {
            for (a, b) in perimeter(piece) {
                let start = Vec3::from_array(a.pos);
                let end = Vec3::from_array(b.pos);
                cuts.extend([(start, end), (end, start)]);
            }
        }
        match_clipped_corners(&mut pieces, &mut cuts);
    }
    for (mut piece, normal) in pieces {
        if (!cuts.is_empty() || ceiling.is_some())
            && emit_joined_piece(vertices, &piece, &cuts, ceiling, normal)
        {
            continue;
        }
        emit_clipped_piece(vertices, &mut piece, normal);
    }
}

fn perimeter(piece: &[Vertex]) -> impl Iterator<Item = (Vertex, Vertex)> {
    piece
        .iter()
        .copied()
        .zip(piece.iter().copied().cycle().skip(1))
}

// Use the same coincidence tolerance as clean_polygon. A point must
// belong to an edge on the same line, not just lie near this boundary.
const CONTACT_POINT_SQUARED: f32 = 4.0e-10;

fn emit_joined_piece(
    vertices: &mut Vec<Vertex>,
    piece: &[Vertex],
    cuts: &[(Vec3, Vec3)],
    ceiling: Option<&WallTops>,
    normal: Vec3,
) -> bool {
    let mut ring = Vec::with_capacity(piece.len());
    let mut splits = Vec::new();
    let margin = CONTACT_POINT_SQUARED.sqrt();
    let mut first_clear = false;
    let mut previous_clear = false;
    let mut anchor = None;
    for (start_vertex, end_vertex) in perimeter(piece) {
        let origin = Vec3::from_array(start_vertex.pos);
        let end = Vec3::from_array(end_vertex.pos);
        let edge = difference(end, origin);
        let length_squared = edge.length_squared();
        let on_line = |delta: Vec3| {
            delta.cross(edge).length_squared() <= CONTACT_POINT_SQUARED * length_squared
        };
        let left = cuts.partition_point(|(v, _)| v.x < origin.x.min(end.x) - margin);
        let right = cuts.partition_point(|(v, _)| v.x <= origin.x.max(end.x) + margin);
        splits.clear();
        let local = cuts.get(left..right).unwrap_or_default();
        let walls = ceiling.map_or(&[][..], |tops| tops.candidates(origin, end));
        for &(point, adjacent) in local.iter().chain(walls) {
            let delta = difference(point, origin);
            let t = delta.dot(edge);
            if t > 0.0
                && t < length_squared
                && delta.length_squared() > CONTACT_POINT_SQUARED
                && difference(point, end).length_squared() > CONTACT_POINT_SQUARED
                && on_line(delta)
                && on_line(difference(adjacent, origin))
                && !piece.iter().any(|v| Vec3::from_array(v.pos) == point)
            {
                // Share only the endpoint. A wall has a different tile frame
                // and vertex tint from the ceiling that meets it.
                let mut vertex = interpolate(start_vertex, end_vertex, t / length_squared);
                vertex.pos = point.to_array();
                splits.push((t, vertex));
            }
        }
        if ring.is_empty() {
            first_clear = splits.is_empty();
        } else if anchor.is_none() && previous_clear && splits.is_empty() {
            anchor = Some(ring.len());
        }
        previous_clear = splits.is_empty();
        ring.push(start_vertex);
        splits.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        splits.dedup_by(|a, b| {
            difference(Vec3::from_array(a.1.pos), Vec3::from_array(b.1.pos)).length_squared()
                <= CONTACT_POINT_SQUARED
        });
        ring.extend(splits.iter().map(|&(_, v)| v));
    }
    if ring.len() == piece.len() {
        return false;
    }
    // A fan from a corner must not skip a cut on either incident edge.
    if first_clear && previous_clear {
        anchor = Some(0);
    }
    if let Some(index) = anchor {
        ring.rotate_left(index);
        emit_clipped_piece(vertices, &mut ring, normal);
    } else {
        let Some((&first, rest)) = piece.split_first() else {
            return false;
        };
        let mut centre = first;
        let mut count = 1.0_f32;
        for &corner in rest {
            count += 1.0;
            centre = interpolate(centre, corner, count.recip());
        }
        for (a, b) in perimeter(&ring) {
            vertices.extend([centre, a, b, centre, b, b]);
        }
    }
    true
}

// Clipping preserves convexity in exact arithmetic. A rounded intersection
// can sit just inside an otherwise straight edge. In that case keep the
// perimeter and its UVs, and use a different diagonal for the fan.
fn orient_contact_fan(piece: &mut [Vertex], normal: Vec3) {
    if piece.len() < 4 {
        return;
    }
    let facing = normal.as_dvec3();
    for _ in 0..piece.len() {
        let Some((anchor, edges)) = piece.split_first() else {
            return;
        };
        let origin = Vec3::from_array(anchor.pos).as_dvec3();
        let edge = |vertex: &Vertex| {
            let point = Vec3::from_array(vertex.pos).as_dvec3();
            glam::DVec3::new(point.x - origin.x, point.y - origin.y, point.z - origin.z)
        };
        if edges
            .array_windows()
            .all(|[a, b]| edge(a).cross(edge(b)).dot(facing) > 0.0_f64)
        {
            return;
        }
        piece.rotate_left(1);
    }
}

fn emit_clipped_piece(vertices: &mut Vec<Vertex>, piece: &mut [Vertex], normal: Vec3) {
    if area(piece) <= 1.0e-9 {
        return;
    }
    orient_contact_fan(piece, normal);
    if let [anchor, edge_a, edge_b, edge_c] = piece {
        vertices.extend([*anchor, *edge_a, *edge_b, *anchor, *edge_b, *edge_c]);
    } else {
        let Some((&anchor, edges)) = piece.split_first() else {
            return;
        };
        for &[edge_a, edge_b] in edges.array_windows() {
            if (difference(Vec3::from_array(edge_a.pos), Vec3::from_array(anchor.pos)))
                .cross(difference(
                    Vec3::from_array(edge_b.pos),
                    Vec3::from_array(anchor.pos),
                ))
                .length_squared()
                <= 1.0e-18
            {
                continue;
            }
            vertices.extend([anchor, edge_a, edge_b, anchor, edge_b, edge_b]);
        }
    }
}

fn difference(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(a.x - b.x, a.y - b.y, a.z - b.z)
}
fn negate(vector: Vec3) -> Vec3 {
    Vec3::new(-vector.x, -vector.y, -vector.z)
}

// Intersection arithmetic can leave adjacent copies of one contact corner a
// few micrometres apart. Collapse only those copies and collinear
// residue before triangulation, retaining the real boundary.
fn clean_polygon(mut polygon: Vec<Vertex>) -> Vec<Vertex> {
    let same = |a: Vertex, b: Vertex| {
        difference(Vec3::from_array(a.pos), Vec3::from_array(b.pos)).length_squared()
            <= CONTACT_POINT_SQUARED
    };
    polygon.dedup_by(|a, b| same(*a, *b));
    if polygon
        .first()
        .zip(polygon.last())
        .is_some_and(|(a, b)| same(*a, *b))
    {
        let _last = polygon.pop();
    }
    loop {
        if polygon.len() < 3 {
            break;
        }
        let redundant = (0..polygon.len()).find(|index| {
            let previous = if *index == 0 {
                polygon.last()
            } else {
                polygon.get(index.saturating_sub(1))
            };
            let next = polygon
                .get(index.saturating_add(1))
                .or_else(|| polygon.first());
            previous
                .zip(polygon.get(*index))
                .zip(next)
                .is_some_and(|((a, b), c)| {
                    difference(Vec3::from_array(b.pos), Vec3::from_array(a.pos))
                        .cross(difference(Vec3::from_array(c.pos), Vec3::from_array(b.pos)))
                        .length_squared()
                        <= 4.0e-18
                })
        });
        let Some(index) = redundant else { break };
        let _removed = polygon.remove(index);
    }
    polygon
}

/// Subtracts covered rectangles from an exposed `(across low, across high,
/// bottom, top)` rectangle, returning the disjoint remaining rectangles.
///
/// Both axes are cut at every covered edge, so the result is an exact
/// partition: a wall end half-covered by a thinner abutting wall keeps exactly
/// the half that is still exposed.
pub fn subtract_rectangles(
    exposed: (f32, f32, f32, f32),
    covered: &[(f32, f32, f32, f32)],
) -> Vec<(f32, f32, f32, f32)> {
    subtract_rectangles_with_tolerance(exposed, covered, WALL_COINCIDENCE_EPS)
}

pub(super) fn subtract_rectangles_with_tolerance(
    exposed: (f32, f32, f32, f32),
    covered: &[(f32, f32, f32, f32)],
    tolerance: f32,
) -> Vec<(f32, f32, f32, f32)> {
    let (a0, a1, b0, b1) = exposed;
    if a1 - a0 <= tolerance || b1 - b0 <= tolerance {
        return Vec::new();
    }
    let mut a_cuts = vec![a0, a1];
    let mut b_cuts = vec![b0, b1];
    let mut clipped: Vec<(f32, f32, f32, f32)> = Vec::new();
    for &(ca0, ca1, cb0, cb1) in covered {
        let low_a = ca0.max(a0);
        let high_a = ca1.min(a1);
        let low_b = cb0.max(b0);
        let high_b = cb1.min(b1);
        if high_a - low_a <= tolerance || high_b - low_b <= tolerance {
            continue;
        }
        a_cuts.push(low_a);
        a_cuts.push(high_a);
        b_cuts.push(low_b);
        b_cuts.push(high_b);
        clipped.push((low_a, high_a, low_b, high_b));
    }
    if clipped.is_empty() {
        return vec![exposed];
    }
    a_cuts.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    a_cuts.dedup_by(|x, y| (*x - *y).abs() <= tolerance);
    b_cuts.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    b_cuts.dedup_by(|x, y| (*x - *y).abs() <= tolerance);

    let mut remaining = Vec::new();
    for a_pair in a_cuts.windows(2) {
        let &[a_low, a_high] = a_pair else { continue };
        for b_pair in b_cuts.windows(2) {
            let &[b_low, b_high] = b_pair else { continue };
            if a_high - a_low <= tolerance || b_high - b_low <= tolerance {
                continue;
            }
            let a_mid = f32::midpoint(a_low, a_high);
            let b_mid = f32::midpoint(b_low, b_high);
            let is_covered = clipped.iter().any(|(ca0, ca1, cb0, cb1)| {
                a_mid >= *ca0 - tolerance
                    && a_mid <= *ca1 + tolerance
                    && b_mid >= *cb0 - tolerance
                    && b_mid <= *cb1 + tolerance
            });
            if !is_covered {
                remaining.push((a_low, a_high, b_low, b_high));
            }
        }
    }
    remaining
}
