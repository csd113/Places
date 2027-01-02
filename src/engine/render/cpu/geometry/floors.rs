//! Merge coplanar floor and ceiling cells and close exposed changes in height.

use super::{
    EmitContext, HEIGHT_MERGE_EPS, MaterialLookup, MaterialSlot, SurfaceKey, Vertex,
    WALL_FACE_EAST_MULT, WALL_FACE_NORTH_MULT, WALL_FACE_SOUTH_MULT, WALL_FACE_WEST_MULT, add_quad,
    contact::{self, WallTops},
    tiled_uv,
};
use crate::engine::level::{
    FloorEdge, FloorPatchDef, LevelSurfaces, MaterialRef, RoomDef, RoomFloorGrid, WallAxis,
};
use crate::engine::spatial::SpatialBuckets;

/// True when a cell is still uncovered, so a growing rectangle can never
/// re-emit an earlier one. Out-of-range cells count as covered.
fn cell_is_covered(covered: &[bool], cells_x: usize, ix: usize, iz: usize) -> bool {
    covered
        .get(iz.saturating_mul(cells_x).saturating_add(ix))
        .copied()
        .unwrap_or(true)
}

/// True when every cell of the inclusive `ix0..=ix1` x `iz0..=iz1` rectangle is
/// still uncovered.
fn region_free(
    covered: &[bool],
    cells_x: usize,
    ix0: usize,
    ix1: usize,
    iz0: usize,
    iz1: usize,
) -> bool {
    covered
        .chunks(cells_x)
        .skip(iz0)
        .take(iz1.saturating_sub(iz0).saturating_add(1))
        .all(|row| {
            row.iter()
                .skip(ix0)
                .take(ix1.saturating_sub(ix0).saturating_add(1))
                .all(|cell| !cell)
        })
}

/// True when a room can be tessellated without producing invalid geometry.
///
/// Malformed rooms (non-finite or non-positive dimensions) are skipped rather
/// than allowed to poison the vertex buffer with NaN positions; the loader
/// rejects them long before this point.
pub(super) fn room_is_tessellatable(room: &crate::engine::level::RoomDef) -> bool {
    room.x.is_finite()
        && room.z.is_finite()
        && room.height.is_finite()
        && room.width > 0.0
        && room.depth > 0.0
}

/// True when the surface heights over a grid rectangle are coplanar, so a
/// merged quad cannot fold across a slope or a ridge.
///
/// The check compares every corner of the rectangle with the bilinear
/// interpolation of three of them, which is exact for the piecewise-linear
/// surfaces the builder emits (flat planes and gable slopes).
fn grid_rect_is_planar(
    xs: &[f32],
    zs: &[f32],
    y_at: &impl Fn(f32, f32) -> f32,
    ix0: usize,
    ix1: usize,
    iz0: usize,
    iz1: usize,
) -> bool {
    let (Some(&x0), Some(&x1)) = (xs.get(ix0), xs.get(ix1.saturating_add(1))) else {
        return false;
    };
    let (Some(&z0), Some(&z1)) = (zs.get(iz0), zs.get(iz1.saturating_add(1))) else {
        return false;
    };
    let (span_x, span_z) = (x1 - x0, z1 - z0);
    if span_x <= 0.0 || span_z <= 0.0 {
        return false;
    }
    let (y00, y10, y01) = (y_at(x0, z0), y_at(x1, z0), y_at(x0, z1));
    let (Some(columns), Some(rows)) = (
        xs.get(ix0..=ix1.saturating_add(1)),
        zs.get(iz0..=iz1.saturating_add(1)),
    ) else {
        return false;
    };
    for z in rows {
        for x in columns {
            let expected = y00 + (y10 - y00) * (x - x0) / span_x + (y01 - y00) * (z - z0) / span_z;
            if (y_at(*x, *z) - expected).abs() > HEIGHT_MERGE_EPS {
                return false;
            }
        }
    }
    true
}

/// One material region of a floor, ramp or ceiling.
pub(super) struct SurfaceGrid<'a, Y: Fn(f32, f32) -> f32> {
    pub(super) tint: [f32; 3],
    /// World Y of the surface at a grid corner. A flat floor returns a
    /// constant; a ceiling built on a gable profile returns the profile height,
    /// so the mesh conforms to the same function lighting and collision use.
    pub(super) y_at: Y,
    /// Downward-facing grids join the tops of the walls below them.
    pub(super) ceiling: Option<&'a contact::WallTops>,
    /// `Some((label, cell_labels))` emits only the cells carrying that label and
    /// never merges across a label boundary, which is what gives a floor patch
    /// or floor region its exact rectangular edge. `None` emits every cell.
    pub(super) region: Option<(u32, &'a [u32])>,
}

/// The merge state of one floor/ceiling grid pass.
///
/// Holds the grid, its corner colours and the covered-cell lattice so the
/// greedy rectangle builder reads as one small method instead of a wall of
/// loop conditions inside the emitter.
struct GridMerger<'a, Y: Fn(f32, f32) -> f32> {
    xs: &'a [f32],
    zs: &'a [f32],
    /// Cells already emitted, or outside the selected region.
    covered: Vec<bool>,
    cells_x: usize,
    cells_z: usize,
    y_at: &'a Y,
}

impl<'a, Y: Fn(f32, f32) -> f32> GridMerger<'a, Y> {
    /// Creates the merge state, marking every cell outside `region` covered so
    /// a growing rectangle stops at the label boundary.
    fn new(xs: &'a [f32], zs: &'a [f32], region: Option<(u32, &[u32])>, y_at: &'a Y) -> Self {
        let cells_x = xs.len().saturating_sub(1);
        let cells_z = zs.len().saturating_sub(1);
        let mut covered = vec![false; cells_x.saturating_mul(cells_z)];
        if let Some((label, labels)) = region {
            for (index, cell) in covered.iter_mut().enumerate() {
                *cell = labels.get(index).copied() != Some(label);
            }
        }
        Self {
            xs,
            zs,
            covered,
            cells_x,
            cells_z,
            y_at,
        }
    }

    /// Grows the largest rectangle starting at `(ix, iz)`, marks its cells
    /// covered and returns its inclusive `(ix, ix1, iz, iz1)` bounds.
    /// Stop at region boundaries or changes in slope.
    fn grow(&mut self, ix: usize, iz: usize) -> Option<(usize, usize, usize, usize)> {
        if cell_is_covered(&self.covered, self.cells_x, ix, iz) {
            return None;
        }
        let mut ix1 = ix;
        while ix1.saturating_add(1) < self.cells_x
            && region_free(
                &self.covered,
                self.cells_x,
                ix,
                ix1.saturating_add(1),
                iz,
                iz,
            )
            && grid_rect_is_planar(
                self.xs,
                self.zs,
                self.y_at,
                ix,
                ix1.saturating_add(1),
                iz,
                iz,
            )
        {
            ix1 = ix1.saturating_add(1);
        }
        let mut iz1 = iz;
        while iz1.saturating_add(1) < self.cells_z
            && region_free(
                &self.covered,
                self.cells_x,
                ix,
                ix1,
                iz,
                iz1.saturating_add(1),
            )
            && grid_rect_is_planar(
                self.xs,
                self.zs,
                self.y_at,
                ix,
                ix1,
                iz,
                iz1.saturating_add(1),
            )
        {
            iz1 = iz1.saturating_add(1);
        }
        for z in iz..=iz1 {
            for x in ix..=ix1 {
                if let Some(cell) = self
                    .covered
                    .get_mut(z.saturating_mul(self.cells_x).saturating_add(x))
                {
                    *cell = true;
                }
            }
        }
        Some((ix, ix1, iz, iz1))
    }
}

/// Merge coplanar cells without spanning holes or material boundaries.
pub(super) fn emit_surface_grid(
    vertices: &mut Vec<Vertex>,
    xs: &[f32],
    zs: &[f32],
    surface: SurfaceGrid<'_, impl Fn(f32, f32) -> f32>,
    uv: impl Fn(f32, f32) -> [f32; 2],
    contacts: Option<&contact::Contacts>,
) {
    let SurfaceGrid {
        tint,
        y_at,
        ceiling,
        region,
    } = surface;
    let cells_x = xs.len().saturating_sub(1);
    let cells_z = zs.len().saturating_sub(1);
    if cells_x == 0 || cells_z == 0 {
        return;
    }
    let mut merger = GridMerger::new(xs, zs, region, &y_at);
    let first = vertices.len();

    for iz in 0..cells_z {
        for ix in 0..cells_x {
            let Some((ix1, iz1)) = merger.grow(ix, iz).map(|(_, ix1, _, iz1)| (ix1, iz1)) else {
                continue;
            };
            let (Some(&ax), Some(&bx)) = (xs.get(ix), xs.get(ix1.saturating_add(1))) else {
                continue;
            };
            let (Some(&az), Some(&bz)) = (zs.get(iz), zs.get(iz1.saturating_add(1))) else {
                continue;
            };
            let xz = if ceiling.is_some() {
                [[ax, az], [bx, az], [bx, bz], [ax, bz]]
            } else {
                [[ax, bz], [bx, bz], [bx, az], [ax, az]]
            };
            add_quad(
                vertices,
                xz.map(|[x, z]| ([x, y_at(x, z), z], tint, uv(x, z))),
            );
        }
    }
    if let Some(index) = contacts {
        contact::clip_surface_grid(index, vertices, first, ceiling);
    }
}

/// True when `(x, z)` lies inside a floor patch's rectangle.
fn patch_contains(patch: &FloorPatchDef, x: f32, z: f32) -> bool {
    let x0 = patch.x.min(patch.x + patch.width);
    let x1 = patch.x.max(patch.x + patch.width);
    let z0 = patch.z.min(patch.z + patch.depth);
    let z1 = patch.z.max(patch.z + patch.depth);
    x >= x0 && x <= x1 && z >= z0 && z <= z1
}

/// One resolved floor surface of a room: the vertical offset of its cells from
/// the room floor and the material key they draw with.
#[derive(Clone, Copy, PartialEq)]
struct FloorSurface {
    offset: f32,
    key: SurfaceKey,
}

struct FloorPlates<'a> {
    upper: &'a [crate::engine::escalator::Lane],
    lower: &'a [crate::engine::escalator::Lane],
    room: &'a RoomDef,
}

/// Resolves every floor grid cell of a room to its surface (height offset and
/// material), returning the distinct surfaces and one label per cell.
///
/// Later floor patches win over earlier ones, and both sit on top of the room's
/// own floor material. The height comes from the shared grid the collision rims
/// and the walkable surface are built from, so a cell's label can never disagree
/// with the height the player stands at.
fn floor_surfaces(
    grid: &RoomFloorGrid,
    surfaces_at: &LevelSurfaces<'_>,
    base_material: MaterialRef<'_>,
    patches: &[&FloorPatchDef],
    materials: &MaterialLookup<'_>,
    plates: &FloorPlates<'_>,
) -> (Vec<FloorSurface>, Vec<u32>) {
    let (cells_x, cells_z) = (grid.cells_x(), grid.cells_z());
    let mut surfaces: Vec<FloorSurface> = Vec::new();
    let mut labels = vec![u32::MAX; cells_x.saturating_mul(cells_z)];
    for iz in 0..cells_z {
        let (Some(&z0), Some(&z1)) = (grid.zs.get(iz), grid.zs.get(iz.saturating_add(1))) else {
            continue;
        };
        let z = f32::midpoint(z0, z1);
        for ix in 0..cells_x {
            let (Some(&x0), Some(&x1)) = (grid.xs.get(ix), grid.xs.get(ix.saturating_add(1)))
            else {
                continue;
            };
            let x = f32::midpoint(x0, x1);
            // The flight supplies the exposed top. Its independent
            // structural patch still supplies the underside and backing.
            let offset = grid.offset_at(ix, iz);
            let cell = crate::engine::level::FloorRect::new((x0, x1, z0, z1));
            if surfaces_at.ramp_in_cell(cell).is_some()
                || surfaces_at.stair_in_cell(plates.room, cell).is_some()
                || plates
                    .upper
                    .iter()
                    .any(|lane| lane.covers_upper_plate(x, z))
                || plates.lower.iter().any(|lane| {
                    lane.covers_lower_fixture((x0, x1, z0, z1), plates.room.floor_y + offset)
                })
            {
                continue;
            }
            // Material precedence: the region's own material, then the latest
            // floor patch, then the room's floor material. Each carrier's own
            // shine override travels with it.
            let region = surfaces_at.region_in_cell((x0, x1, z0, z1));
            let inherited = if region.is_some_and(|r| r.material.is_some()) {
                base_material
            } else {
                patches
                    .iter()
                    .rev()
                    .find(|patch| patch_contains(patch, x, z))
                    .map_or(base_material, |patch| patch.material_ref())
            };
            let material = region.map_or(inherited, |r| r.floor_ref(inherited));
            let key = materials.key(MaterialSlot::Floor, material);
            let resolved = FloorSurface { offset, key };
            let label = surfaces
                .iter()
                .position(|existing| *existing == resolved)
                .map_or_else(
                    || {
                        let index = surfaces.len();
                        surfaces.push(resolved);
                        u32::try_from(index).unwrap_or(u32::MAX)
                    },
                    |index| u32::try_from(index).unwrap_or(u32::MAX),
                );
            if let Some(value) = labels.get_mut(iz.saturating_mul(cells_x).saturating_add(ix)) {
                *value = label;
            }
        }
    }
    (surfaces, labels)
}

/// Corners of a vertical transition face, wound so the quad's normal points
/// toward the lower floor (out of the higher floor's volume).
const fn skirt_points(
    axis: WallAxis,
    positive: bool,
    at: f32,
    span: (f32, f32),
    low: f32,
    high: f32,
) -> [[f32; 3]; 4] {
    let (s0, s1) = span;
    match (axis, positive) {
        (WallAxis::X, false) => [[at, low, s0], [at, low, s1], [at, high, s1], [at, high, s0]],
        (WallAxis::X, true) => [[at, low, s1], [at, low, s0], [at, high, s0], [at, high, s1]],
        (WallAxis::Z, false) => [[s1, low, at], [s0, low, at], [s0, high, at], [s1, high, at]],
        (WallAxis::Z, true) => [[s0, low, at], [s1, low, at], [s1, high, at], [s0, high, at]],
    }
}

/// One vertical transition face to emit: its side, position, length span,
/// vertical extent and material.
#[derive(Clone, Copy)]
struct SkirtFace {
    axis: WallAxis,
    positive: bool,
    at: f32,
    span: (f32, f32),
    low: f32,
    high: f32,
    key: SurfaceKey,
}

/// Corner shades of a transition face: the low corners take the darker shade
/// and the high corners the brighter one, in the same order the wall emitter
/// shades sills and headers.
fn skirt_corner_shades(tint: [f32; 3], mult: f32) -> [[f32; 3]; 4] {
    let shade_of = |grad: f32| {
        [
            (tint[0] * mult * grad).min(1.0),
            (tint[1] * mult * grad).min(1.0),
            (tint[2] * mult * grad).min(1.0),
        ]
    };
    let bottom_shade = shade_of(0.92);
    let top_shade = shade_of(1.05);
    [bottom_shade, bottom_shade, top_shade, top_shade]
}

/// Emits one vertical transition between floor regions.
fn emit_skirt_face(
    buckets: &mut crate::engine::spatial::SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    materials: &MaterialLookup<'_>,
    face: SkirtFace,
) {
    let SkirtFace {
        axis,
        positive,
        at,
        span,
        low,
        high,
        key,
    } = face;
    if high - low <= HEIGHT_MERGE_EPS {
        return;
    }
    let mult = match (axis, positive) {
        (WallAxis::Z, false) => WALL_FACE_NORTH_MULT,
        (WallAxis::Z, true) => WALL_FACE_SOUTH_MULT,
        (WallAxis::X, false) => WALL_FACE_WEST_MULT,
        (WallAxis::X, true) => WALL_FACE_EAST_MULT,
    };
    let colors = skirt_corner_shades(materials.tint(key), mult);
    let points = skirt_points(axis, positive, at, span, low, high);
    let uv = |point: [f32; 3]| match axis {
        WallAxis::X => materials.uv(key, point[2], high - point[1]),
        WallAxis::Z => materials.uv(key, point[0], high - point[1]),
    };
    scratch.clear();
    add_quad(
        scratch,
        [
            (points[0], colors[0], uv(points[0])),
            (points[1], colors[1], uv(points[1])),
            (points[2], colors[2], uv(points[2])),
            (points[3], colors[3], uv(points[3])),
        ],
    );
    buckets.add_quads(key, scratch);
}

/// Emits the vertical transition faces around a room's floor regions.
///
/// Every grid edge whose two sides stand at different heights gets a real quad
/// spanning the difference, and a region cell at the room's boundary is closed
/// against the room's own floor plane, so a depression is never an open hole
/// into the void. The face carries the region's `edge_material` when authored,
/// otherwise the room's wall material, so transition surfaces always have a
/// deterministic texture.
fn emit_floor_skirts(
    buckets: &mut crate::engine::spatial::SpatialBuckets<SurfaceKey>,
    room: &RoomDef,
    grid: &RoomFloorGrid,
    context: &EmitContext<'_, '_>,
    belts: &[crate::engine::escalator::Lane],
) {
    let mut faces = floor_skirt_faces(room, grid, context);
    // The actual tread and landing plate close this break. Retain the deck
    // skirt on both flanks, but not across the moving lane itself.
    faces.retain(|face| {
        let (x, z) = match face.axis {
            WallAxis::X => (face.at, f32::midpoint(face.span.0, face.span.1)),
            WallAxis::Z => (f32::midpoint(face.span.0, face.span.1), face.at),
        };
        !belts.iter().any(|lane| lane.covers_crest_face(x, z))
    });
    let mut scratch = Vec::new();
    for face in merge_skirt_faces(faces) {
        emit_skirt_face(buckets, &mut scratch, context.materials, face);
    }
}

/// Interior pairs and adjoining room pairs use the same negative-to-positive
/// order. A shared boundary is visited from its negative side only. A true
/// outer edge returns to this room's own plane in either orientation.
fn floor_skirt_faces(
    room: &RoomDef,
    grid: &RoomFloorGrid,
    context: &EmitContext<'_, '_>,
) -> Vec<SkirtFace> {
    let mut faces = Vec::new();
    if context.level.floor_regions.is_empty() {
        return faces;
    }
    for (axis, planes, lines) in [
        (WallAxis::X, &grid.xs, &grid.zs),
        (WallAxis::Z, &grid.zs, &grid.xs),
    ] {
        let (Some(&start), Some(&end)) = (lines.first(), lines.last()) else {
            continue;
        };
        let along = match axis {
            WallAxis::X => WallAxis::Z,
            WallAxis::Z => WallAxis::X,
        };
        for (index, &at) in planes.iter().enumerate() {
            let first = index == 0;
            let last = index.saturating_add(1) == planes.len();
            let plane = FloorEdge {
                along,
                at,
                span: (start, end),
            };
            // A region in the *other* room need not cross this room's
            // interior, so its endpoints can be absent from this grid.
            let mut boundary;
            let cuts = if first || last {
                boundary = context.surfaces.edge_cuts(plane);
                boundary.extend_from_slice(lines);
                boundary.sort_by(f32::total_cmp);
                boundary.dedup();
                &boundary
            } else {
                lines
            };
            for &span in cuts.array_windows::<2>() {
                let edge = FloorEdge {
                    span: span.into(),
                    ..plane
                };
                if first && context.surfaces.edge_has_room(edge, room.floor_y, false) {
                    continue;
                }
                let has_right = !last || context.surfaces.edge_has_room(edge, room.floor_y, true);
                let owns = |bounds, positive| edge.contact(bounds, positive).is_some();
                let flight = |side| {
                    context.level.ramps.iter().any(|r| owns(r.bounds(), side))
                        || context.level.stairs.iter().any(|s| {
                            owns(s.bounds(), side)
                                && context.surfaces.stair_room(s).is_some_and(|(_, owner)| {
                                    (owner.floor_y - room.floor_y).abs()
                                        <= crate::engine::level::STAIR_CONTACT_EPS_M
                                })
                        })
                };
                if (!first && flight(false)) || (has_right && flight(true)) {
                    continue;
                }
                let region = |side| {
                    context
                        .level
                        .floor_regions
                        .iter()
                        .rev()
                        .find(|r| owns(r.bounds(), side))
                };
                let left = if first { None } else { region(false) };
                let right = if has_right { region(true) } else { None };
                let low_side =
                    room.floor_y + left.map_or(0.0, crate::engine::level::FloorRegionDef::offset);
                let high_side =
                    room.floor_y + right.map_or(0.0, crate::engine::level::FloorRegionDef::offset);
                if (low_side - high_side).abs() <= HEIGHT_MERGE_EPS {
                    continue;
                }
                let material = right.or(left).map_or_else(
                    || context.level.defaults.wall_ref(),
                    |owner| owner.edge_ref(&context.level.defaults),
                );
                faces.push(SkirtFace {
                    axis,
                    at,
                    span: edge.span,
                    positive: low_side > high_side,
                    low: low_side.min(high_side),
                    high: low_side.max(high_side),
                    key: context.materials.key(MaterialSlot::Wall, material),
                });
            }
        }
    }
    faces
}

/// Coalesce only coplanar faces with identical heights, orientation,
/// room and material. Gaps, steps, corners and holes stay split.
fn merge_skirt_faces(mut faces: Vec<SkirtFace>) -> Vec<SkirtFace> {
    faces.sort_by(|a, b| {
        u8::from(a.axis == WallAxis::Z)
            .cmp(&u8::from(b.axis == WallAxis::Z))
            .then_with(|| a.positive.cmp(&b.positive))
            .then_with(|| a.at.total_cmp(&b.at))
            .then_with(|| a.low.total_cmp(&b.low))
            .then_with(|| a.high.total_cmp(&b.high))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.span.0.total_cmp(&b.span.0))
    });
    let mut merged: Vec<SkirtFace> = Vec::with_capacity(faces.len());
    for face in faces {
        if let Some(last) = merged.last_mut()
            && last.axis == face.axis
            && last.positive == face.positive
            && last.at.to_bits() == face.at.to_bits()
            && last.low.to_bits() == face.low.to_bits()
            && last.high.to_bits() == face.high.to_bits()
            && last.key == face.key
            && last.span.1.total_cmp(&face.span.0).is_eq()
        {
            last.span.1 = face.span.1;
        } else {
            merged.push(face);
        }
    }
    merged
}

/// Emit floors with the material's world-space tiling period.
/// A room that carries floor patches or floor regions is cut at their edges and
/// emitted one material/height surface at a time, so a damp patch has an exact
/// edge and a recess sits at its real elevation without a second overlapping
/// slab.
///
/// # Threshold ownership
///
/// There is no threshold surface: a doorway is a hole through the wall, and the
/// floor under it is the two rooms' own floors meeting at their shared
/// boundary. Each room emits its own floor up to its own footprint edge, so two
/// rooms whose boundary falls on a wall's centre plane jointly cover the whole
/// wall footprint — the west half from one room, the east half from the other —
/// with no overlap and no gap, which is the arrangement the shipped demo and
/// the fixture levels use. Two rooms that leave a gap *inside* the wall are
/// authored that way: the floor stops at each room's edge and the unwalkable
/// gap stays visible, exactly as drawn.
pub(super) fn emit_floors(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    rooms: &[RoomDef],
) {
    let lanes = crate::engine::escalator::support_lanes(context.level, context.surfaces);
    for (room_index, room) in rooms.iter().enumerate() {
        if !room_is_tessellatable(room) {
            continue;
        }
        let base_material = room.floor_ref(&context.level.defaults);
        let room_patches = context.surfaces.patches_for_room(room);
        let belts: Vec<_> = lanes
            .iter()
            .filter(|&&(owner, lane)| lane.cuts_deck_in(room_index, owner))
            .map(|&(_, lane)| lane)
            .collect();
        let lower_belts: Vec<_> = lanes
            .iter()
            .filter(|&&(owner, _)| owner == room_index)
            .map(|&(_, lane)| lane)
            .collect();
        for grid in context.surfaces.floor_bands(
            room,
            belts
                .iter()
                .map(|lane| lane.floor_cuts())
                .chain(lower_belts.iter().map(|lane| lane.lower_fixture_cuts())),
        ) {
            let (floor_surfaces, labels) = floor_surfaces(
                &grid,
                context.surfaces,
                base_material,
                &room_patches,
                context.materials,
                &FloorPlates {
                    upper: &belts,
                    lower: &lower_belts,
                    room,
                },
            );

            for (label, surface) in floor_surfaces.iter().enumerate() {
                let y = room.floor_y + surface.offset;
                let tint = context.materials.tint(surface.key);
                let tile = context.materials.tile_metres(surface.key);
                scratch.clear();
                emit_surface_grid(
                    scratch,
                    &grid.xs,
                    &grid.zs,
                    SurfaceGrid {
                        tint,
                        y_at: |_, _| y,
                        ceiling: None,
                        region: Some((u32::try_from(label).unwrap_or(u32::MAX), &labels)),
                    },
                    |x, z| tiled_uv(x, z, tile),
                    Some(context.contacts),
                );
                buckets.add_quads(surface.key, scratch);
            }

            // The vertical faces of a recessed or raised region are real geometry,
            // not a hole into the void.
            emit_floor_skirts(buckets, room, &grid, context, &belts);
        }
    }
}

/// Ceilings carry no patches, only the room's ceiling material and its ceiling
/// profile; a gable is emitted as two real slopes meeting at the ridge, never
/// as a hidden flat plane above a decorative prop.
pub(super) fn emit_ceilings(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    rooms: &[RoomDef],
    tops: &WallTops,
) {
    for room in rooms {
        if !room_is_tessellatable(room) {
            continue;
        }
        // An open-ceiling room emits no ceiling batch at all: the sky (when the
        // level declares one) is what shows above it, and the level's other
        // geometry is unaffected.
        if room.ceiling.is_open() {
            continue;
        }
        let ceiling_key = context.materials.key(
            MaterialSlot::Ceiling,
            room.ceiling_ref(&context.level.defaults),
        );
        // Cut the merged planes against the actual wall prisms below.
        // Crossing every wall X with every wall Z builds a dense lattice
        // even for disjoint partitions on opposite sides of the room.
        let (xs, zs) = context.surfaces.ceiling_grid(room);
        scratch.clear();
        let ceiling_at = |x: f32, z: f32| room.ceiling_y_at(x, z);
        let tile = context.materials.tile_metres(ceiling_key);
        emit_surface_grid(
            scratch,
            &xs,
            &zs,
            SurfaceGrid {
                tint: context.materials.tint(ceiling_key),
                y_at: ceiling_at,
                ceiling: Some(tops),
                region: None,
            },
            // The ceiling tiles in the room's own tile frame (world origin at
            // zero rotation unless the room authors one), so a room with its
            // own ceiling module keeps its phase and a decal snapping to the
            // same grid lands exactly on the tiles that are drawn.
            |x, z| {
                let (local_x, local_z) = room.ceiling_tile_local(x, z);
                tiled_uv(local_x, local_z, tile)
            },
            Some(context.contacts),
        );
        buckets.add_quads(ceiling_key, scratch);
    }
}
