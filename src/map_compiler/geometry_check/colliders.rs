//! Authored solids, triangle lookup, prop overlap and curved collider checks.

use super::surfaces::{
    clip_polygon_left, dominant_axis, polygon_area, project_triangle, quantize, wrap_next,
};
use super::{Checker, Severity, Tri};
use crate::engine::collision::WallAabb;
use crate::engine::level::{
    ArcWallDef, ArchitectureBox, LevelDef, LevelSurfaces, PillarDef, WallAxis, WallDef,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Distance within which a mesh triangle counts as lying on a collider face.
const FACE_SAMPLE_EPS_M: f32 = 0.003;

/// Curve sagitta above which a tessellation is reported as coarse, in metres.
const CURVE_COARSE_SAGITTA_M: f32 = 0.02;

/// Cell size of the triangle spatial hash, in metres.
const SPATIAL_CELL_M: f32 = 1.0;

/// A collider with the authored element it came from.
#[derive(Clone, Debug)]
pub(super) struct Collider {
    /// Element label (`wall 3`, `arc wall 0`, ...).
    source: String,
    pub(super) aabb: WallAabb,
    /// True for a solid whose AABB is *not* surface-tight by design — a
    /// curved primitive (over-covering at the tessellation corners) or a
    /// guardrail (its barrier box deliberately reaches below the rails). Its
    /// coverage is proven by its own checks instead of by ghost probing.
    ghost_checked: bool,
}

/// Every wall and architectural solid as a collider, with provenance.
///
/// Derive labelled boxes independently from the resolved spans. Compare
/// against the engine's collision set to check coordinate and source mapping.
pub(super) fn authored_colliders(level: &LevelDef, surfaces: &LevelSurfaces<'_>) -> Vec<Collider> {
    let mut out = Vec::new();
    for (index, wall) in level.walls.iter().enumerate() {
        for slice in surfaces.wall_solid_slices(wall) {
            out.push(Collider {
                source: format!("wall {index}"),
                aabb: wall_slice_aabb(wall, &slice),
                ghost_checked: true,
            });
        }
    }
    for (index, wall) in level.wall_segments.iter().enumerate() {
        let Some(frame) = wall.frame() else { continue };
        for slice in surfaces.segment_slices(wall) {
            out.push(Collider {
                source: format!("wall segment {index}"),
                aabb: WallAabb::segment(frame, &slice),
                ghost_checked: true,
            });
        }
    }
    for (index, piece) in level.half_walls.iter().enumerate() {
        if let Some(boxed) = piece.solid_box(surfaces) {
            out.push(Collider {
                source: format!("half wall {index}"),
                aabb: boxed.to_wall_aabb(),
                ghost_checked: true,
            });
        }
    }
    for (index, piece) in level.columns.iter().enumerate() {
        if let Some(boxed) = piece.solid_box(surfaces) {
            out.push(Collider {
                source: format!("column {index}"),
                aabb: boxed.to_wall_aabb(),
                ghost_checked: true,
            });
        }
    }
    for (index, piece) in level.arc_walls.iter().enumerate() {
        for boxed in piece.collision_boxes(surfaces) {
            out.push(Collider {
                source: format!("arc wall {index}"),
                aabb: boxed.to_wall_aabb(),
                ghost_checked: false,
            });
        }
    }
    for (index, piece) in level.pillars.iter().enumerate() {
        for boxed in piece.collision_boxes(surfaces) {
            out.push(Collider {
                source: format!("pillar {index}"),
                aabb: boxed.to_wall_aabb(),
                ghost_checked: false,
            });
        }
    }
    for (index, piece) in level.archways.iter().enumerate() {
        for boxed in piece.solid_boxes(surfaces) {
            out.push(Collider {
                source: format!("archway {index}"),
                aabb: boxed.to_wall_aabb(),
                ghost_checked: true,
            });
        }
    }
    for (index, piece) in level.guardrails.iter().enumerate() {
        for boxed in crate::engine::level::construction::rail_collision(piece, level) {
            out.push(Collider {
                source: format!("guardrail {index}"),
                aabb: boxed.to_wall_aabb(),
                ghost_checked: false,
            });
        }
    }
    for piece in crate::engine::level::construction::pieces(level) {
        out.push(Collider {
            source: "construction attachment".into(),
            aabb: piece.bounds.to_wall_aabb(),
            ghost_checked: true,
        });
    }
    out
}

/// One solid wall slice as an AABB, mirroring the engine's collision walk.
fn wall_slice_aabb(wall: &WallDef, slice: &crate::engine::level::WallSlice) -> WallAabb {
    let (min_x, max_x) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (min_z, max_z) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let (origin_x, origin_z) = wall.length_origin();
    let (x, z, width, depth) = match wall.axis() {
        WallAxis::X => (
            origin_x + slice.start,
            min_z,
            slice.end - slice.start,
            max_z - min_z,
        ),
        WallAxis::Z => (
            min_x,
            origin_z + slice.start,
            max_x - min_x,
            slice.end - slice.start,
        ),
    };
    WallAabb::with_y(x, slice.bottom, z, width, slice.top - slice.bottom, depth)
}

/// A uniform-grid index from world position to triangle indices.
pub(super) struct SpatialHash {
    cells: HashMap<(i32, i32, i32), Vec<u32>>,
}

impl SpatialHash {
    pub(super) fn build(triangles: &[Tri]) -> Self {
        let mut cells: HashMap<(i32, i32, i32), Vec<u32>> = HashMap::new();
        for (index, triangle) in triangles.iter().enumerate() {
            let Some(slot) = u32::try_from(index).ok() else {
                continue;
            };
            for cell in triangle_cells(triangle.points) {
                cells.entry(cell).or_default().push(slot);
            }
        }
        Self { cells }
    }

    fn near(&self, point: [f32; 3]) -> Option<&[u32]> {
        self.cells
            .get(&cell_of(point[0], point[1], point[2]))
            .map(Vec::as_slice)
    }
}

/// Spatial cells covered by the triangle's bounds. Filing by centroid alone
/// misses samples on long wall faces. Limits on each axis and on the total
/// cell count bound transient memory for unusually large geometry.
fn triangle_cells(points: [[f32; 3]; 3]) -> Vec<(i32, i32, i32)> {
    /// Total cells one triangle may be filed in.
    const MAX_CELLS_PER_TRIANGLE: usize = 16_384;
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for point in points {
        for (axis, value) in point.iter().enumerate() {
            if let (Some(lo), Some(hi)) = (min.get_mut(axis), max.get_mut(axis)) {
                *lo = lo.min(*value);
                *hi = hi.max(*value);
            }
        }
    }
    let mut out = Vec::new();
    for ix in cell_range(min[0], max[0]) {
        for iy in cell_range(min[1], max[1]) {
            for iz in cell_range(min[2], max[2]) {
                out.push((ix, iy, iz));
                if out.len() >= MAX_CELLS_PER_TRIANGLE {
                    return out;
                }
            }
        }
    }
    out
}

/// The inclusive cell indices one span touches, capped per axis.
fn cell_range(low: f32, high: f32) -> std::ops::RangeInclusive<i32> {
    let first = cell_index(low);
    let last = cell_index(high).max(first);
    first..=last.min(first.saturating_add(MAX_CELLS_PER_AXIS - 1))
}

/// Maximum cells indexed along each axis of a triangle's bounds.
const MAX_CELLS_PER_AXIS: i32 = 256;

/// Grid cell index of one world coordinate.
fn cell_index(value: f32) -> i32 {
    let scaled = (value / SPATIAL_CELL_M).floor();
    if !scaled.is_finite() {
        return 0;
    }
    // Bounded to a sane world extent before the cast so a wild coordinate can
    // never wrap.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "Bounded to a sane world extent before the cast so a wild coordinate can never wrap."
    )]
    let index = scaled.clamp(-1.0e6, 1.0e6) as i32;
    index
}

/// Grid cell containing a point.
fn cell_of(x: f32, y: f32, z: f32) -> (i32, i32, i32) {
    (cell_index(x), cell_index(y), cell_index(z))
}

impl Checker<'_> {
    /// Collider duplicates, missing engine boxes and ghost colliders.
    ///
    /// Reversed faces are found by the coplanar overlap pass (an opposing
    /// facing pair on one plane), never by proximity to a collider face: an
    /// archway's soffit or a threshold top inside a bounding box is ordinary
    /// geometry, and a box AABB cannot tell ownership.
    // one collider pass, kept together for the shared index
    pub(super) fn check_colliders(
        &mut self,
        colliders: &[Collider],
        engine_boxes: &[WallAabb],
        triangles: &[Tri],
        index: &SpatialHash,
    ) {
        // Exact duplicates between two authored elements.
        let mut groups: BTreeMap<[i32; 10], Vec<usize>> = BTreeMap::new();
        for (slot, collider) in colliders.iter().enumerate() {
            groups
                .entry(aabb_key(&collider.aabb))
                .or_default()
                .push(slot);
        }
        for group in groups.values() {
            if group.len() < 2 {
                continue;
            }
            let names: Vec<String> = group
                .iter()
                .filter_map(|slot| colliders.get(*slot).map(|c| c.source.clone()))
                .collect();
            if let Some(first) = group.first().and_then(|slot| colliders.get(*slot)) {
                self.push(
                    "collision-duplicate",
                    Severity::Error,
                    names.join(" / "),
                    format!(
                        "{} authored solids share an identical collision box",
                        group.len()
                    ),
                    aabb_centre(&first.aabb),
                );
            }
        }

        // Every authored solid must exist in the engine's own collision set.
        for collider in colliders {
            if !engine_boxes
                .iter()
                .any(|engine| aabb_close(engine, &collider.aabb, 1.0e-3))
            {
                self.push(
                    "collision-mismatch",
                    Severity::Error,
                    collider.source.clone(),
                    "the engine's collision set has no box matching this authored solid",
                    aabb_centre(&collider.aabb),
                );
            }
        }

        // Ghost colliders: require real coplanar support at a face centre.
        for collider in colliders {
            if !collider.ghost_checked {
                continue;
            }
            let boxed = &collider.aabb;
            let mut covered_faces = 0usize;
            for (axis, sign) in [
                (0usize, -1.0_f32),
                (0, 1.0),
                (1, -1.0),
                (1, 1.0),
                (2, -1.0),
                (2, 1.0),
            ] {
                let centre = aabb_face_centre(boxed, axis, sign);
                let mut face_covered = false;
                if let Some(candidates) = index.near(centre) {
                    for slot in candidates {
                        let Some(triangle) = usize::try_from(*slot)
                            .ok()
                            .and_then(|triangle_slot| triangles.get(triangle_slot))
                        else {
                            continue;
                        };
                        if !triangle_on_face(triangle, boxed, axis, sign) {
                            continue;
                        }
                        if !point_in_triangle(centre, triangle) {
                            continue;
                        }
                        face_covered = true;
                        break;
                    }
                }
                if face_covered {
                    covered_faces = covered_faces.saturating_add(1);
                }
            }
            if covered_faces == 0 {
                self.push(
                    "ghost-collider",
                    Severity::Warning,
                    collider.source.clone(),
                    "no static mesh surface lies on any face of this collider",
                    aabb_centre(boxed),
                );
            }
        }
    }
}

/// True when a point lies inside a triangle, tested on the triangle's own
/// dominant projection plane.
fn point_in_triangle(point: [f32; 3], triangle: &Tri) -> bool {
    let (axis, _) = dominant_axis(triangle.normal);
    let project = |p: [f32; 3]| match axis {
        0 => [p[1], p[2]],
        1 => [p[0], p[2]],
        _ => [p[0], p[1]],
    };
    let p = project(point);
    let a = project(triangle.points[0]);
    let b = project(triangle.points[1]);
    let c = project(triangle.points[2]);
    // Work in the triangle's own frame: the edge cross products difference
    // products of world coordinates, so at a few hundred metres of world offset
    // the rounding of such terms (ulp of ~50 is ~4e-6) dwarfs an exact
    // on-edge zero. Subtracting one shared corner makes the test
    // translation-invariant and leaves only the triangle's own size in the
    // error term.
    let local = |value: [f32; 2]| [value[0] - a[0], value[1] - a[1]];
    let local_p = local(p);
    let local_origin = [0.0_f32, 0.0];
    let local_b = local(b);
    let local_c = local(c);
    // The tolerance scales with the triangle's own extent: a 20 m face's cross
    // product carries ~mlp(extent²) of rounding, and an absolute 1e-6 would
    // reject an exactly-on-edge face centre (the ghost-collider false positive
    // this fixes).
    let scale = [&local_p, &local_origin, &local_b, &local_c]
        .iter()
        .flat_map(|value| value.iter())
        .fold(1.0_f32, |largest, value| largest.max(value.abs()));
    let epsilon = (scale * scale).mul_add(1.0e-6, 1.0e-9);
    // The projected cross product is the formula, not unchecked arithmetic.

    let cross = |o: [f32; 2], u: [f32; 2], v: [f32; 2]| {
        (u[0] - o[0]).mul_add(v[1] - o[1], (u[1] - o[1]) * -(v[0] - o[0]))
    };
    let ab = cross(local_origin, local_b, local_p);
    let bc = cross(local_b, local_c, local_p);
    let ca = cross(local_c, local_origin, local_p);
    (ab >= -epsilon && bc >= -epsilon && ca >= -epsilon)
        || (ab <= epsilon && bc <= epsilon && ca <= epsilon)
}

/// True when a triangle lies on and overlaps the actual collider face.
///
/// Collider decomposition and mesh triangulation need not share partitions: a
/// supporting triangle may contain the entire face with its centroid outside
/// the box. Clip the triangle to the face instead. Positive area alone is not
/// coverage: the caller also checks the real face centre against each triangle,
/// retaining holes between disconnected fragments. Roof-following conservative
/// AABBs need only one supported face, never an invented horizontal roof cap.
fn triangle_on_face(triangle: &Tri, boxed: &WallAabb, axis: usize, sign: f32) -> bool {
    let (min, max) = boxed.local_bounds();
    let bound = if sign < 0.0 { min } else { max };
    let coordinates = bound.to_array();
    let Some(&plane) = coordinates.get(axis) else {
        return false;
    };
    let points = triangle
        .points
        .map(|p| boxed.local_point(glam::Vec3::from_array(p)).to_array());
    if points.iter().any(|point| {
        point
            .get(axis)
            .is_none_or(|coordinate| (*coordinate - plane).abs() > FACE_SAMPLE_EPS_M)
    }) {
        return false;
    }
    let (low, high) = match axis {
        0 => ([min.y, min.z], [max.y, max.z]),
        1 => ([min.x, min.z], [max.x, max.z]),
        _ => ([min.x, min.y], [max.x, max.y]),
    };
    let extent = [high[0] - low[0], high[1] - low[1]];
    let face_area = extent[0] * extent[1];
    if face_area <= 0.0 {
        return false;
    }
    let mut overlap = project_triangle(points, axis);
    for point in &mut overlap {
        point[0] -= low[0];
        point[1] -= low[1];
    }
    let rectangle = [[0.0_f32, 0.0], [extent[0], 0.0], extent, [0.0, extent[1]]];
    for (slot, from) in rectangle.iter().enumerate() {
        let Some(to) = rectangle.get(wrap_next(slot, rectangle.len())) else {
            return false;
        };
        overlap = clip_polygon_left(&overlap, *from, *to);
        if overlap.len() < 3 {
            return false;
        }
    }
    polygon_area(&overlap).abs() > (face_area * 1.0e-6).max(1.0e-9)
}

/// Exact-box key for duplicate detection, in millimetres.
fn aabb_key(aabb: &WallAabb) -> [i32; 10] {
    // Opposite diagonals share their broad-phase bounds. Sort the actual
    // corners so a reversal still identifies the same physical footprint.
    let mut corners = aabb
        .footprint()
        .corners()
        .map(|p| [quantize(p.x), quantize(p.y)]);
    corners.sort_unstable();
    let [a, b, c, d] = corners;
    [
        a[0],
        a[1],
        b[0],
        b[1],
        c[0],
        c[1],
        d[0],
        d[1],
        quantize(aabb.min_y),
        quantize(aabb.max_y),
    ]
}

/// True when two boxes agree within `tolerance`.
fn aabb_close(a: &WallAabb, b: &WallAabb, tolerance: f32) -> bool {
    (a.min_x - b.min_x).abs() <= tolerance
        && (a.min_y - b.min_y).abs() <= tolerance
        && (a.min_z - b.min_z).abs() <= tolerance
        && (a.max_x - b.max_x).abs() <= tolerance
        && (a.max_y - b.max_y).abs() <= tolerance
        && (a.max_z - b.max_z).abs() <= tolerance
        && match (a.oriented, b.oriented) {
            (None, None) => true,
            (Some(first), Some(second)) => first
                .corners()
                .iter()
                .zip(second.corners())
                .all(|(p, q)| p.abs_diff_eq(q, tolerance)),
            _ => false,
        }
}

/// The centre of a box, for reporting.
const fn aabb_centre(aabb: &WallAabb) -> [f32; 3] {
    [
        f32::midpoint(aabb.min_x, aabb.max_x),
        f32::midpoint(aabb.min_y, aabb.max_y),
        f32::midpoint(aabb.min_z, aabb.max_z),
    ]
}

/// The centre of one box face.
fn aabb_face_centre(aabb: &WallAabb, axis: usize, sign: f32) -> [f32; 3] {
    let mut centre = aabb_centre(aabb);
    if let Some(run) = aabb.oriented {
        let point = match axis {
            0 => run.point(if sign < 0.0 { 0.0 } else { run.length }, 0.0),
            1 => {
                centre[1] = if sign < 0.0 { aabb.min_y } else { aabb.max_y };
                run.center()
            }
            _ => run.point(run.length * 0.5, sign * run.half_thickness),
        };
        return [point.x, centre[1], point.y];
    }
    let value = match axis {
        0 => {
            if sign < 0.0 {
                aabb.min_x
            } else {
                aabb.max_x
            }
        }
        1 => {
            if sign < 0.0 {
                aabb.min_y
            } else {
                aabb.max_y
            }
        }
        _ => {
            if sign < 0.0 {
                aabb.min_z
            } else {
                aabb.max_z
            }
        }
    };
    if let Some(slot) = centre.get_mut(axis) {
        *slot = value;
    }
    centre
}

// ---------------------------------------------------------------------------
// Prop placements
// ---------------------------------------------------------------------------

/// Eligibility for a static-placement identity heuristic.
///
/// Runtime-owned poses cannot be compared through their saved anchors. Balloon
/// components supply offsets/scales/strings; AI, animation, routes, physics and
/// floats own independent live poses. Other components, bindings, light owners
/// and explicitly targeted instances can also have distinct runtime behavior.
/// Without evaluating that behavior, exclude them instead of asserting that a
/// placement is redundant. Catalogued entities have intrinsic posed resources.
/// Ordinary component-free immutable props and fallback boxes remain checked.
fn static_duplicate_candidate(
    prop: &crate::engine::level::PropDef,
    id: &str,
    controlled: &BTreeSet<String>,
    catalog: &crate::engine::loader::PropCatalog,
) -> bool {
    prop.float.is_none()
        && !prop.is_physics_movable()
        && !prop.shadow_only
        && prop.components.is_empty()
        && prop.bindings.is_empty()
        && prop.lights.is_empty()
        && prop.switch_group.is_none()
        && !controlled.contains(id)
        && !catalog
            .assets()
            .placeable(&prop.model)
            .is_some_and(|entry| {
                entry.asset_type.as_str() == crate::engine::assets::AssetType::ENTITY
            })
}

/// Props are not part of the emitted architecture mesh, so coincident
/// placements and large dressing layers stacked a few millimetres off a
/// walkable surface are invisible to the mesh checks. These heuristics cover
/// the two recurring classes: an exact duplicate placement, and a slab whose
/// visible top lands within 2 cm of the walkable floor at its own footprint.
impl Checker<'_> {
    fn check_duplicate_props(&mut self, catalog: &crate::engine::loader::PropCatalog) {
        let props = &self.level.props;
        let identities = self.level.prop_instance_ids();
        let mut controlled: BTreeSet<String> =
            crate::engine::interact::referenced_targets(self.level)
                .into_iter()
                .collect();
        controlled.extend(
            self.level
                .routes
                .iter()
                .map(|route| route.id.trim().to_string()),
        );
        let mut by_model: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (index, prop) in props.iter().enumerate() {
            if identities
                .get(index)
                .is_some_and(|id| static_duplicate_candidate(prop, id, &controlled, catalog))
            {
                by_model.entry(prop.model.as_str()).or_default().push(index);
            }
        }
        for indices in by_model.values() {
            for (slot, first) in indices.iter().enumerate() {
                let Some(a) = props.get(*first) else {
                    continue;
                };
                for second in indices.iter().skip(slot.saturating_add(1)) {
                    let Some(b) = props.get(*second) else {
                        continue;
                    };
                    // The tolerances are the identity test itself.

                    let same = (a.x - b.x).abs() <= 1.0e-3
                        && (a.z - b.z).abs() <= 1.0e-3
                        && (a.y - b.y).abs() <= 1.0e-3
                        && (a.rotation_degrees - b.rotation_degrees).abs() <= 0.5
                        && (a.pitch_degrees - b.pitch_degrees).abs() <= 0.5
                        && (a.roll_degrees - b.roll_degrees).abs() <= 0.5
                        && (a.scale - b.scale).abs() <= 1.0e-3
                        && a.span == b.span
                        && a.size == b.size
                        && a.character_texture == b.character_texture
                        && a.material_overrides == b.material_overrides
                        && a.emission_overrides == b.emission_overrides;
                    if same {
                        let a_name = a.id.as_deref().unwrap_or(&a.model);
                        let b_name = b.id.as_deref().unwrap_or(&b.model);
                        self.push(
                            "prop-duplicate",
                            Severity::Warning,
                            a_name,
                            format!(
                                "'{b_name}' repeats static '{a_name}' ({}) with the same authored transform and appearance; \
                                 the overlapping geometry can z-fight",
                                a.model
                            ),
                            [a.x, a.y, a.z],
                        );
                    }
                }
            }
        }
    }

    pub(super) fn check_props(
        &mut self,
        catalog: &crate::engine::loader::PropCatalog,
        surfaces: &LevelSurfaces<'_>,
    ) {
        self.check_duplicate_props(catalog);
        let props = &self.level.props;
        for prop in props {
            let entry = catalog.get(&prop.model);
            if entry.model.is_none() {
                continue;
            }
            let Some(floor) = surfaces.floor_y_at(prop.x, prop.z) else {
                continue;
            };
            // An authored collision size is the author's declared extent; with
            // none, the catalog's own model size stands in.
            let [width, height, depth] = prop.size.unwrap_or(entry.size);
            let scale = prop.scale;
            let base = floor + prop.y;
            let top = height.mul_add(scale, base);
            // Only visible dressing slabs matter: a tiny fixture laid on the
            // floor cannot hide a floor's worth of flicker.
            if width * scale * depth * scale < 0.25 {
                continue;
            }

            let layered = (top - floor).abs() < 0.02 && (base - floor).abs() > 0.02;
            if layered {
                self.push(
                    "prop-layer-coplanar",
                    Severity::Warning,
                    prop.id.as_deref().unwrap_or(&prop.model),
                    format!(
                        "'{}' top sits {:.1} mm from the walkable floor at ({:.1}, {:.1}); \
                         a dressing layer this close z-fights with the real surface",
                        prop.model,
                        (top - floor).abs() * 1000.0,
                        prop.x,
                        prop.z
                    ),
                    [prop.x, top, prop.z],
                );
            }
        }
    }
}

impl Checker<'_> {
    /// Invalid, coarse or collision-uncovered arc walls and circular pillars.
    pub(super) fn check_curves(&mut self, surfaces: &LevelSurfaces<'_>) {
        for (index, piece) in self.level.arc_walls.iter().enumerate() {
            self.check_arc_wall(index, piece, surfaces);
        }
        for (index, piece) in self.level.pillars.iter().enumerate() {
            self.check_pillar(index, piece, surfaces);
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one curved primitive's checks, kept together"
    )] // one curved primitive's checks, kept together
    fn check_arc_wall(&mut self, index: usize, piece: &ArcWallDef, surfaces: &LevelSurfaces<'_>) {
        let label = format!("arc wall {index}");
        let centre = [piece.x, piece.base_y(surfaces), piece.z];
        if !piece.x.is_finite()
            || !piece.z.is_finite()
            || !piece.radius.is_finite()
            || !piece.thickness.is_finite()
        {
            self.push(
                "curved-invalid",
                Severity::Error,
                label,
                "centre, radius and thickness must be finite numbers",
                centre,
            );
            return;
        }
        if piece.radius <= 0.0 || piece.thickness <= 0.0 || piece.inner_radius() <= 0.0 {
            self.push(
                "curved-invalid",
                Severity::Error,
                label,
                format!(
                    "thickness {} must be positive and thinner than twice the radius {}",
                    piece.thickness, piece.radius
                ),
                centre,
            );
            return;
        }
        if !piece.sweep_degrees.is_finite()
            || piece.sweep_degrees.abs() <= 1.0e-3
            || piece.sweep_degrees.abs() > 360.0 + 1.0e-3
        {
            self.push(
                "curved-invalid",
                Severity::Error,
                label,
                format!(
                    "sweep must be a non-zero angle up to 360 degrees, found {}",
                    piece.sweep_degrees
                ),
                centre,
            );
            return;
        }
        let segments = piece.resolved_segments();
        let segment_angle = piece.sweep_degrees.abs().to_radians()
            / f32::from(u16::try_from(segments).unwrap_or(u16::MAX));
        let sagitta = piece.outer_radius() * (1.0 - (segment_angle * 0.5).cos());
        let coarse = sagitta > CURVE_COARSE_SAGITTA_M;
        if coarse {
            self.push(
                "curve-coarse",
                Severity::Warning,
                label.clone(),
                format!(
                    "{segments} segments leave a {:.3} m sagitta on a {:.2} m outer radius; raise `segments`",
                    sagitta,
                    piece.outer_radius()
                ),
                centre,
            );
        }
        let boxes: Vec<ArchitectureBox> = piece.collision_boxes(surfaces);
        if boxes.is_empty() {
            self.push(
                "curved-invalid",
                Severity::Error,
                label,
                "the primitive resolved to no collision geometry",
                centre,
            );
            return;
        }
        let base = piece.base_y(surfaces);
        for (segment, [start, end]) in piece.chords(surfaces).enumerate() {
            let mut spans = Vec::new();
            for (face, a, b) in [
                ("inner", start.inner, end.inner),
                ("outer", start.outer, end.outer),
                ("centre", start.centre, end.centre),
            ] {
                let first = [a.0, start.top, a.1];
                let last = [b.0, end.top, b.1];
                if let Some(at) = chord_gap(&boxes, base, first, last, &mut spans) {
                    self.push("curved-collision-gap",Severity::Error,label.clone(),
                        format!("collision does not cover the {face} chord of segment {segment} at its full height"),at);
                    break;
                }
            }
        }
        // A coarse tessellation already gets the `curve-coarse` warning, and
        // its row-AABB slack is the direct consequence of that tessellation;
        // only a fine curve is checked for grossly oversized collision.
        for boxed in &boxes {
            if coarse {
                break;
            }
            let tolerance = (0.05_f32).max(piece.outer_radius() * 0.05);
            let limit = piece.outer_radius() + tolerance;
            for corner in footprint_corners(boxed) {
                let distance = (corner[0] - piece.x).hypot(corner[1] - piece.z);
                if distance > limit {
                    self.push(
                        "curved-collision-overshoot",
                        Severity::Error,
                        label.clone(),
                        format!(
                            "a collision box corner reaches {distance:.3} m from the axis, past the {:.2} m outer radius",
                            piece.outer_radius()
                        ),
                        [corner[0], f32::midpoint(boxed.min[1],boxed.max[1]), corner[1]],
                    );
                    break;
                }
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one curved primitive's checks, kept together"
    )] // one curved primitive's checks, kept together
    fn check_pillar(&mut self, index: usize, piece: &PillarDef, surfaces: &LevelSurfaces<'_>) {
        let label = format!("pillar {index}");
        let centre = [piece.x, piece.base_y(surfaces), piece.z];
        if !piece.x.is_finite() || !piece.z.is_finite() || !piece.radius.is_finite() {
            self.push(
                "curved-invalid",
                Severity::Error,
                label,
                "centre and radius must be finite numbers",
                centre,
            );
            return;
        }
        if piece.radius <= 0.0 {
            self.push(
                "curved-invalid",
                Severity::Error,
                label,
                format!("radius must be positive, found {}", piece.radius),
                centre,
            );
            return;
        }
        let segments = piece.resolved_segments();
        let half = std::f32::consts::PI / f32::from(u16::try_from(segments).unwrap_or(u16::MAX));
        let sagitta = piece.radius * (1.0 - half.cos());
        let coarse = sagitta > CURVE_COARSE_SAGITTA_M;
        if coarse {
            self.push(
                "curve-coarse",
                Severity::Warning,
                label.clone(),
                format!(
                    "{segments} segments leave a {:.3} m sagitta on a {:.2} m radius; raise `segments`",
                    sagitta, piece.radius
                ),
                centre,
            );
        }
        let boxes = piece.collision_boxes(surfaces);
        if boxes.is_empty() {
            self.push(
                "curved-invalid",
                Severity::Error,
                label,
                "the primitive resolved to no collision geometry",
                centre,
            );
            return;
        }
        let base = piece.base_y(surfaces);
        let top = piece.top_y(surfaces);
        let probe_y = if top > base {
            f32::midpoint(base, top)
        } else {
            base + 0.5
        };
        let points = piece.polygon_points();
        if !covered_by_boxes(&boxes, piece.x, probe_y, piece.z) {
            self.push(
                "curved-collision-gap",
                Severity::Error,
                label.clone(),
                "collision does not cover the pillar's centre",
                centre,
            );
        }
        let len = points.len();
        for slot in 0..len {
            let (Some(a), Some(b)) = (points.get(slot), points.get(wrap_next(slot, len))) else {
                continue;
            };
            let mid = (f32::midpoint(a.0, b.0), f32::midpoint(a.1, b.1));
            for probe in [*a, *b, mid] {
                if !covered_by_boxes(&boxes, probe.0, probe_y, probe.1) {
                    self.push(
                        "curved-collision-gap",
                        Severity::Error,
                        label,
                        format!(
                            "collision does not cover the drawn polygon near ({:.2}, {:.2})",
                            probe.0, probe.1
                        ),
                        [probe.0, probe_y, probe.1],
                    );
                    return;
                }
            }
        }
        // See the arc-wall note: a coarse tessellation explains its own slack.
        let limit = piece.radius + (0.05_f32).max(piece.radius * 0.12);
        for boxed in &boxes {
            if coarse {
                break;
            }
            for corner in footprint_corners(boxed) {
                let distance = (corner[0] - piece.x).hypot(corner[1] - piece.z);
                if distance > limit {
                    self.push(
                        "curved-collision-overshoot",
                        Severity::Error,
                        label,
                        format!(
                            "a collision box corner reaches {distance:.3} m from the centre, past the {:.2} m radius",
                            piece.radius
                        ),
                        [corner[0], probe_y, corner[1]],
                    );
                    return;
                }
            }
        }
    }
}

/// The four plan corners of an architecture box.
const fn footprint_corners(boxed: &ArchitectureBox) -> [[f32; 2]; 4] {
    [
        [boxed.min[0], boxed.min[2]],
        [boxed.max[0], boxed.min[2]],
        [boxed.max[0], boxed.max[2]],
        [boxed.min[0], boxed.max[2]],
    ]
}

/// Project each candidate box onto the actual top edge, then measure the
/// union. The boxes must reach the base too. This does not depend on the
/// collision subdivision count, ordering or a shared midpoint probe.
fn chord_gap(
    boxes: &[ArchitectureBox],
    base: f32,
    first: [f32; 3],
    last: [f32; 3],
    spans: &mut Vec<(f32, f32)>,
) -> Option<[f32; 3]> {
    const SLACK: f32 = 1.0e-4;
    spans.clear();
    for b in boxes {
        if b.min[1] > base + SLACK {
            continue;
        }
        let (mut start, mut end) = (0.0_f32, 1.0_f32);
        for ((a, z), (low, high)) in first
            .into_iter()
            .zip(last)
            .zip(b.min.into_iter().zip(b.max))
        {
            let delta = z - a;
            if delta.abs() < f32::MIN_POSITIVE {
                if a < low - SLACK || a > high + SLACK {
                    end = -1.0;
                    break;
                }
            } else {
                let from = (low - SLACK - a) / delta;
                let to = (high + SLACK - a) / delta;
                start = start.max(from.min(to));
                end = end.min(from.max(to));
            }
        }
        if start <= end {
            spans.push((start, end));
        }
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let point = |t: f32| {
        let mix = |a: f32, b: f32| (b - a).mul_add(t, a);
        [
            mix(first[0], last[0]),
            mix(first[1], last[1]),
            mix(first[2], last[2]),
        ]
    };
    let mut covered = 0.0_f32;
    for &(start, end) in spans.iter() {
        if start > covered {
            return Some(point(f32::midpoint(covered, start)));
        }
        covered = covered.max(end);
    }
    (covered < 1.0).then(|| point(f32::midpoint(covered, 1.0)))
}

/// True when a point lies inside any architecture box.
fn covered_by_boxes(boxes: &[ArchitectureBox], x: f32, y: f32, z: f32) -> bool {
    boxes.iter().any(|boxed| {
        x >= boxed.min[0] - 1.0e-4
            && x <= boxed.max[0] + 1.0e-4
            && z >= boxed.min[2] - 1.0e-4
            && z <= boxed.max[2] + 1.0e-4
            && y >= boxed.min[1] - 1.0e-4
            && y <= boxed.max[1] + 1.0e-4
    })
}
