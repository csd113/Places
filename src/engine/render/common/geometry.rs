//! The static level mesh emitter.
//!
//! Floors, ceilings, recess skirts, walls, fixtures and decals are written into
//! a scratch buffer per material run and split into spatial batches on the way
//! into the mesh, so the emitting code itself is free of grid awareness.

use super::architecture::{ArchitectureFace, emit_face};

use super::contact::PatchKind;
use super::{
    DECAL_EXTERNAL_BASE, LevelDef, LevelMesh, LevelSurfaces, MaterialIndex, MaterialLookup,
    MaterialSlot, MaterialTable, PropDef, SurfaceGrid, SurfaceKey, SurfaceKind, Vertex,
    WALL_COINCIDENCE_EPS, WALL_FACE_EAST_MULT, WALL_FACE_NORTH_MULT, WALL_FACE_SOUTH_MULT,
    WALL_FACE_WEST_MULT, WallAxis, WallCoverage, WallUnit, add_decal_quad, add_flush_mount_fixture,
    add_panel_fixture, add_prop_box, add_quad, add_round_fixture, add_wall_cross_quad,
    add_wall_fixture, add_wall_length_face, cross_section_covered, decal_sheet_index,
    decal_uv_rect, decal_uv_rect_full, emit_floor_skirts, emit_surface_grid, finish_indexed_mesh,
    floor_surfaces, flush_wall_run, horizontal_solid_covered, interval_symmetric_difference,
    quad_normal, room_is_tessellatable, spatial_cell_grid, subtract_rectangles, tiled_uv,
    wall_face_covered, wall_layout, wall_vertical_extent,
};
use crate::engine::level::{MaterialRef, RoomDef, WallDef, WallSlice, construction::WindowFace};
use crate::engine::lighting::FixturePlacement;
use crate::engine::spatial::SpatialBuckets;

#[cfg(test)]
#[path = "../../tests/ramp_mesh.rs"]
mod ramp_mesh_tests;

/// Directional shade multiplier applied to the top of a wall face.
pub const WALL_TOP_GRADIENT: f32 = 1.05;
/// Directional shade multiplier applied to the bottom of a wall face.
pub const WALL_BOTTOM_GRADIENT: f32 = 0.92;
/// Reveal faces are deliberately darker than the wall faces they interrupt, so
/// doorways and windows read clearly.
const WALL_JAMB_MULT: f32 = 0.78;
/// Header reveals sit slightly below the wall face brightness.
const WALL_HEAD_MULT: f32 = 0.92;

/// The immutable inputs every emitter stage of one level build shares.
#[derive(Clone, Copy)]
pub struct EmitContext<'a, 's> {
    pub level: &'a LevelDef,
    pub contacts: &'s super::contact::Contacts,
    pub trim_owner: Option<usize>,
    pub surfaces: &'s LevelSurfaces<'a>,
    pub placement: &'a FixturePlacement,
    pub materials: &'a MaterialLookup<'a>,
    /// Every authored wall's solid volume, so a wall face an abutting wall
    /// already covers is never emitted underneath it.
    pub coverages: &'s [WallCoverage],
}

pub fn build_level_geometry_mesh(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    fallback_props: &[&PropDef],
    placement: &FixturePlacement,
    materials: &MaterialTable,
) -> LevelMesh {
    build_level_geometry_mesh_with_fixture_models(
        level,
        catalog,
        fallback_props,
        placement,
        materials,
        &[],
    )
}

pub(super) fn build_level_geometry_mesh_with_fixture_models(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    fallback_props: &[&PropDef],
    placement: &FixturePlacement,
    materials: &MaterialTable,
    fixture_controls: &[u32],
) -> LevelMesh {
    let surfaces = LevelSurfaces::new(level);
    let lookup = MaterialLookup::new(materials);
    let walls = wall_layout(level, &surfaces, &lookup);
    let contacts = super::contact::Contacts::new(level, &surfaces);
    let context = EmitContext {
        level,
        contacts: &contacts,
        trim_owner: None,
        surfaces: &surfaces,
        placement,
        materials: &lookup,
        coverages: &walls.coverages,
    };
    // Emitters still write whole quads into one scratch buffer; the bucket
    // builder splits each run by spatial cell on the way into the mesh. That
    // keeps the emitting code free of any grid awareness.
    let mut scratch: Vec<Vertex> = Vec::new();
    let mut buckets = SpatialBuckets::<SurfaceKey>::with_grid(spatial_cell_grid(level));

    // 1. Floors (and the water surfaces that share their family), 2. ceilings,
    //    3. walls, 4. fixtures, 5. prop fallbacks and 6. decals, in the order
    //    they are drawn.
    emit_floors(&context, &mut buckets, &mut scratch, surfaces.rooms());
    super::structure::emit(&context, &mut buckets, &mut scratch);
    // One translucent surface quad per authored water volume, in the floor
    // family: the material's `blend` contract puts it in the sorted
    // translucent pass, and the volume's opacity rides in the vertex alpha.
    super::water::emit_water(&context, &mut buckets, &mut scratch);
    emit_ceilings(&context, &mut buckets, &mut scratch, surfaces.rooms());
    emit_walls(&context, &walls.units, &mut buckets, &mut scratch);
    super::architecture::emit_architecture(&context, &mut buckets, &mut scratch);
    emit_glass_panes(&context, &mut buckets, &mut scratch);
    emit_fixtures(&context, &mut buckets, &mut scratch, fixture_controls);
    emit_prop_fallbacks(
        &context,
        catalog,
        fallback_props,
        &mut buckets,
        &mut scratch,
    );
    emit_decals(&context, catalog, &mut buckets, &mut scratch);

    finish_indexed_mesh(buckets)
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
fn emit_floors(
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
        let base_material = room
            .floor_ref()
            .unwrap_or_else(|| context.level.defaults.floor_ref());
        let base_key = context.materials.key(MaterialSlot::Floor, base_material);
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
        let grid = context.surfaces.floor_grid_with_exact_cuts(
            room,
            belts.iter().map(|lane| lane.floor_cuts()),
            lower_belts.iter().map(|lane| lane.lower_fixture_cuts()),
        );
        let (floor_surfaces, labels) = floor_surfaces(
            &grid,
            context.surfaces,
            base_key,
            &room_patches,
            context.materials,
            &super::FloorPlates {
                upper: &belts,
                lower: &lower_belts,
                room_y: room.floor_y,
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
                    ceiling: false,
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

/// Clip hidden strips where solid wall sections reach the ceiling.
/// Sloped roofs additionally require a terminal ceiling-bounded wall slice
/// whose actual roof owner is this room, matching the wall-face emitter.
fn exposed_ceiling_rectangles(
    context: &EmitContext<'_, '_>,
    room: &RoomDef,
) -> Vec<(f32, f32, f32, f32)> {
    let bounds = room.bounds();
    let mut covered = Vec::new();
    for coverage in context.coverages {
        for &solid in &coverage.solids {
            if let Some(rectangle) =
                covered_ceiling_rectangle(context, room, bounds, coverage.index, coverage, solid)
            {
                covered.push(rectangle);
            }
        }
    }
    subtract_rectangles(bounds, &covered)
}

/// The part of one wall coverage rectangle whose ceiling is at or below the
/// wall's own flat top — the strip the wall really hides.
///
/// `None` when the wall covers none of this room's ceiling. A flat-ceiling
/// room keeps the historical whole-rectangle rule; a sloped one keeps only the
/// sub-strip the flat wall top reaches, so the ceiling meets the wall instead
/// of stopping short above it and leaving the gable eave slot open.
fn covered_ceiling_rectangle(
    context: &EmitContext<'_, '_>,
    room: &RoomDef,
    bounds: (f32, f32, f32, f32),
    wall_index: usize,
    coverage: &WallCoverage,
    solid: (f32, f32, f32, f32),
) -> Option<(f32, f32, f32, f32)> {
    let (start, end, bottom, top) = solid;
    let (x0, x1, z0, z1) = match coverage.axis {
        WallAxis::X => (start, end, coverage.thickness.0, coverage.thickness.1),
        WallAxis::Z => (coverage.thickness.0, coverage.thickness.1, start, end),
    };
    let (left_bound, right_bound, near_bound, far_bound) = (
        x0.max(bounds.0),
        x1.min(bounds.1),
        z0.max(bounds.2),
        z1.min(bounds.3),
    );
    if left_bound >= right_bound || near_bound >= far_bound {
        return None;
    }
    let heights = [
        room.ceiling_y_at(left_bound, near_bound),
        room.ceiling_y_at(right_bound, near_bound),
        room.ceiling_y_at(left_bound, far_bound),
        room.ceiling_y_at(right_bound, far_bound),
    ];
    let low = heights.into_iter().fold(f32::INFINITY, f32::min);
    let high = heights.into_iter().fold(f32::NEG_INFINITY, f32::max);
    if bottom >= low - WALL_COINCIDENCE_EPS {
        return None;
    }
    if high - low <= WALL_COINCIDENCE_EPS && top >= high - WALL_COINCIDENCE_EPS {
        // A flat ceiling the wall reaches: the historical whole rectangle.
        return Some((left_bound, right_bound, near_bound, far_bound));
    }
    let wall = context.level.walls.get(wall_index)?;
    if wall.height.is_some() {
        return None;
    }
    let across = f32::midpoint(coverage.thickness.0, coverage.thickness.1);
    let (along0, along1) = match coverage.axis {
        WallAxis::X => (left_bound, right_bound),
        WallAxis::Z => (near_bound, far_bound),
    };
    let centre = |along| match coverage.axis {
        WallAxis::X => (along, across),
        WallAxis::Z => (across, along),
    };
    let (cx, cz) = centre(f32::midpoint(along0, along1));
    let (origin_x, origin_z) = wall.length_origin();
    let offset_at = |along| match coverage.axis {
        WallAxis::X => along - origin_x,
        WallAxis::Z => along - origin_z,
    };
    if !context
        .surfaces
        .wall_ceiling_room(wall, offset_at(f32::midpoint(along0, along1)))
        .is_some_and(|owner| std::ptr::eq(owner, room))
    {
        return None;
    }
    if [along0, along1].into_iter().any(|along| {
        let ceiling_limit = wall.y
            + context
                .surfaces
                .clear_ceiling_height_along(wall, offset_at(along));
        top < ceiling_limit - WALL_COINCIDENCE_EPS
    }) {
        return None;
    }
    // The wall's flat top only reaches the ceiling on the side where the gable
    // has fallen to it: keep the ceiling strip across the rest of the wall's
    // thickness, or the sloped ceiling ends at the wall's inner face above its
    // top and leaves the classic gable eave slot open to the void.
    let (across0, across1) = coverage.thickness;
    let sample = |sample_across: f32| match coverage.axis {
        WallAxis::X => room.ceiling_y_at(cx, sample_across),
        WallAxis::Z => room.ceiling_y_at(sample_across, cz),
    };
    let limit = top + WALL_COINCIDENCE_EPS;
    let (c0, c1) = (sample(across0), sample(across1));
    let (kept0, kept1) = if c0 <= limit && c1 <= limit {
        (across0, across1)
    } else if c0 > limit && c1 > limit {
        return None;
    } else {
        // The ceiling is linear across the thickness: solve for the crossing
        // and keep the covered sub-interval.
        let t = (limit - c0) / (c1 - c0);
        let crossing = (across1 - across0).mul_add(t, across0);
        if c0 <= limit {
            (across0, crossing)
        } else {
            (crossing, across1)
        }
    };
    let (cx0, cx1, cz0, cz1) = match coverage.axis {
        WallAxis::X => (left_bound, right_bound, kept0, kept1),
        WallAxis::Z => (kept0, kept1, near_bound, far_bound),
    };
    let (ceiling_left, ceiling_right, ceiling_near, ceiling_far) = (
        cx0.max(bounds.0),
        cx1.min(bounds.1),
        cz0.max(bounds.2),
        cz1.min(bounds.3),
    );
    if ceiling_left >= ceiling_right || ceiling_near >= ceiling_far {
        return None;
    }
    Some((ceiling_left, ceiling_right, ceiling_near, ceiling_far))
}

/// One ceiling lattice with a shared exposed-region label. Wall cuts remain
/// exact, but adjoining clear cells can merge across artificial subtraction
/// cuts without fragmenting the roof mesh at each doorway.
fn ceiling_surface_grid(
    context: &EmitContext<'_, '_>,
    room: &RoomDef,
) -> (Vec<f32>, Vec<f32>, Vec<u32>) {
    let (mut columns, mut rows) = context.surfaces.ceiling_grid(room);
    let exposed = exposed_ceiling_rectangles(context, room);
    for &(x0, x1, z0, z1) in &exposed {
        columns.extend([x0, x1]);
        rows.extend([z0, z1]);
    }
    columns.sort_by(f32::total_cmp);
    columns.dedup();
    rows.sort_by(f32::total_cmp);
    rows.dedup();
    let mut labels = Vec::new();
    for row in rows.windows(2) {
        let &[z0, z1] = row else { continue };
        let z = f32::midpoint(z0, z1);
        for column in columns.windows(2) {
            let &[x0, x1] = column else { continue };
            let x = f32::midpoint(x0, x1);
            labels.push(u32::from(exposed.iter().any(
                |&(left, right, front, back)| x >= left && x <= right && z >= front && z <= back,
            )));
        }
    }
    (columns, rows, labels)
}

/// Ceilings carry no patches, only the room's ceiling material and its ceiling
/// profile; a gable is emitted as two real slopes meeting at the ridge, never
/// as a hidden flat plane above a decorative prop.
fn emit_ceilings(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    rooms: &[RoomDef],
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
            room.ceiling_ref()
                .unwrap_or_else(|| context.level.defaults.ceiling_ref()),
        );
        let (xs, zs, labels) = ceiling_surface_grid(context, room);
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
                ceiling: true,
                region: Some((1, &labels)),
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

/// Step 3: the walls batch, one resolved wall unit at a time.
///
/// Each length face draws with its own material: the `faces` override for its
/// direction, else the wall's own `material`, else the level default. Sills,
/// headers and reveal jambs follow the wall's material, each sampling its own
/// texture at the material's tiling.
///
/// Coincident collinear walls are first resolved into single emission units
/// (`wall_layout`), so a water-damaged wall segment authored as a duplicate
/// surface becomes a material run on the one physical wall instead of a second
/// coplanar mesh.
fn emit_walls(
    context: &EmitContext<'_, '_>,
    units: &[WallUnit<'_>],
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for unit in units {
        emit_wall_unit(context, buckets, scratch, unit);
    }
}

/// The resolved constants of one wall unit, shared by its sub-emitters.
struct WallState<'a> {
    /// The wall unit being emitted (its material runs follow the wall).
    unit: &'a WallUnit<'a>,
    /// The authored wall indices this unit emits, excluded from the
    /// cross-section coverage test (a wall never covers its own faces).
    members: Vec<usize>,
    /// The unit's earliest authored member: its ordering key for cross-wall
    /// cap ownership. A unit with a lower key keeps the coplanar overlap; a
    /// later one's cap subtracts the earlier footprint.
    first_member: usize,
    /// The wall's body geometry.
    wall: &'a WallDef,
    /// The body key: the fallback for slices with no material run.
    wall_key: SurfaceKey,
    /// The axis the wall's length runs along.
    axis: WallAxis,
    /// World start of the length axis.
    origin_x: f32,
    origin_z: f32,
    /// World span across the wall's thickness.
    t0: f32,
    t1: f32,
    /// World Y of the wall's base.
    wall_base: f32,
    /// Parent wall's top before openings split its material gradient.
    wall_top: f32,
    /// The wall's solid Y profile, in length order.
    slices: Vec<WallSlice>,
}

/// Emits one wall unit: its length faces, its top/bottom caps and the
/// cross-section reveals at every solid-profile boundary.
fn emit_wall_unit(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    unit: &WallUnit<'_>,
) {
    let wall = unit.wall();
    scratch.clear();
    let wall_material = wall
        .material_ref()
        .unwrap_or_else(|| context.level.defaults.wall_ref());
    let wall_key = context.materials.key(MaterialSlot::Wall, wall_material);
    let x0 = wall.x.min(wall.x + wall.width);
    let x1 = wall.x.max(wall.x + wall.width);
    let z0 = wall.z.min(wall.z + wall.depth);
    let z1 = wall.z.max(wall.z + wall.depth);
    // The unit's own solid profile: a plain wall cuts its own openings, a
    // coalesced group carries the union its members resolved to.
    let (wall_base, wall_top) = wall_vertical_extent(wall, context.surfaces);
    // The axis the wall's length runs along and the world span across its
    // thickness. Local slice offsets start at the wall's min corner.
    let axis = wall.axis();
    let (origin_x, origin_z) = wall.length_origin();
    let (t0, t1) = match axis {
        WallAxis::X => (z0, z1),
        WallAxis::Z => (x0, x1),
    };
    let slices = unit.slices(context.surfaces);
    let state = WallState {
        unit,
        members: unit.members(),
        first_member: unit.first_member(),
        wall,
        wall_key,
        axis,
        origin_x,
        origin_z,
        t0,
        t1,
        wall_base,
        wall_top,
        slices,
    };
    // Cursor into `scratch` for the current face's quads; see `flush_wall_run`.
    let mut cursor = 0usize;
    for slice in &state.slices {
        emit_wall_slice(context, buckets, scratch, &state, slice, &mut cursor);
    }
    emit_wall_cross_sections(context, buckets, scratch, &state, &mut cursor);
    flush_wall_run(buckets, scratch, &mut cursor, wall_key);
}

/// Selects the parent from the complete wall's contact area, before openings
/// and material runs split it. A small adjoining corridor must not steal a
/// tall lintel just because its doorway happens to cross the wall midpoint.
pub(super) fn wall_parent_room(
    level: &LevelDef,
    wall: &WallDef,
    bottom: f32,
    top: f32,
) -> Option<usize> {
    let (wx0, wx1) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (wz0, wz1) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let mut best = None;
    let mut best_area = 0.0;
    for (index, room) in level.room_iter().enumerate() {
        let (x0, x1, z0, z1) = room.bounds();
        if x0 > wx1 || x1 < wx0 || z0 > wz1 || z1 < wz0 {
            continue;
        }
        let along = match wall.axis() {
            WallAxis::X => wx1.min(x1) - wx0.max(x0),
            WallAxis::Z => wz1.min(z1) - wz0.max(z0),
        };
        let ceiling = room.ceiling_y_at(f32::midpoint(wx0, wx1), f32::midpoint(wz0, wz1));
        let height = (top.min(ceiling) - bottom.max(room.floor_y)).max(0.0);
        let area = along.max(0.0) * height;
        if area > best_area {
            best_area = area;
            best = Some(index);
        }
    }
    best
}

/// One of the two length faces of a wall: its position across the wall's
/// thickness, outward normal, shade multiplier and winding.
#[derive(Clone, Copy)]
struct WallFace {
    /// Face coordinate across the thickness.
    position: f32,
    /// Outward normal, `-1.0` or `1.0` along the thickness axis.
    normal: f32,
    /// Directional brightness multiplier for this face.
    mult: f32,
    /// Whether the winding runs against the length axis.
    reversed: bool,
    /// Whether `u` is negated so the face reads unmirrored from its own side.
    flip_u: bool,
    /// Direction name used by the wall's `faces` overrides.
    name: &'static str,
}

const fn wall_faces(axis: WallAxis, low: f32, high: f32) -> [WallFace; 2] {
    match axis {
        WallAxis::X => [
            WallFace {
                position: low,
                normal: -1.0,
                mult: WALL_FACE_NORTH_MULT,
                reversed: false,
                flip_u: true,
                name: "north",
            },
            WallFace {
                position: high,
                normal: 1.0,
                mult: WALL_FACE_SOUTH_MULT,
                reversed: true,
                flip_u: false,
                name: "south",
            },
        ],
        WallAxis::Z => [
            WallFace {
                position: low,
                normal: -1.0,
                mult: WALL_FACE_WEST_MULT,
                reversed: true,
                flip_u: true,
                name: "west",
            },
            WallFace {
                position: high,
                normal: 1.0,
                mult: WALL_FACE_EAST_MULT,
                reversed: false,
                flip_u: false,
                name: "east",
            },
        ],
    }
}

/// One length-face strip to emit: the face's span, material and direction shade.
#[derive(Clone, Copy)]
struct WallLengthFace {
    key: SurfaceKey,
    face: f32,
    normal: f32,
    l0: f32,
    l1: f32,
    bottom: [f32; 2],
    shade: f32,
    reversed: bool,
    flip_u: bool,
}

impl WallLengthFace {
    /// Resolves one length-face strip's material and orientation.
    const fn new(key: SurfaceKey, face: WallFace, l0: f32, l1: f32, bottom: [f32; 2]) -> Self {
        Self {
            key,
            face: face.position,
            normal: face.normal,
            l0,
            l1,
            bottom,
            shade: face.mult,
            reversed: face.reversed,
            flip_u: face.flip_u,
        }
    }

    fn bottom_at(self, at: f32) -> f32 {
        (self.bottom[1] - self.bottom[0]).mul_add(
            ((at - self.l0) / (self.l1 - self.l0)).clamp(0.0, 1.0),
            self.bottom[0],
        )
    }
}

/// Emits the length faces and the horizontal caps of one solid wall slice.
fn emit_wall_slice(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    slice: &WallSlice,
    cursor: &mut usize,
) {
    let (l0, l1) = match state.axis {
        WallAxis::X => (state.origin_x + slice.start, state.origin_x + slice.end),
        WallAxis::Z => (state.origin_z + slice.start, state.origin_z + slice.end),
    };
    let slice_bottom = slice.sloped_bottom.unwrap_or([slice.bottom; 2]);
    let slice_top = slice.top;
    // A wall without an authored height is bounded by the ceiling: its visible
    // top is the slice's top clipped to the ceiling directly above, so a wall
    // running up a gable slope reaches the real ceiling instead of poking
    // through it. An authored height is a rigid wall and is drawn exactly as
    // written, which is what lets a raised wall span two rooms with different
    // ceiling heights.
    let ceiling_bounded = state.wall.height.is_none();
    let owner_offset = f32::midpoint(slice.start, slice.end);
    let span_room = context.surfaces.wall_ceiling_room(state.wall, owner_offset);
    let profile_top =
        |offset| wall_span_profile_top(context.surfaces, state.wall, span_room, offset);
    let follows_ceiling = ceiling_bounded
        && slice_top >= profile_top(slice.start).max(profile_top(slice.end)) - WALL_COINCIDENCE_EPS;

    // Emit both long wall faces with correctly oriented texture coordinates.
    let faces = wall_faces(state.axis, state.t0, state.t1);
    for (face_index, face) in faces.into_iter().enumerate() {
        let uv_v_ref = wall_texture_v_reference(context, state, face.position, owner_offset);
        let visible_top = |at| {
            if !ceiling_bounded {
                return slice_top;
            }
            let ceiling = wall_face_ceiling(context, state, at, face.position, owner_offset);
            if follows_ceiling {
                ceiling
            } else {
                slice_top.min(ceiling)
            }
        };
        // A coalesced unit splits the face at its material runs; a plain wall
        // emits the whole slice under its authored key.
        let runs = state
            .unit
            .runs_between(slice.start, slice.end, slice.bottom, slice.top);
        if runs.is_empty() {
            let key = wall_face_key(context, state.wall, face.name);
            let strip = WallLengthFace::new(key, face, l0, l1, slice_bottom);
            emit_wall_length_face(
                context,
                buckets,
                scratch,
                state,
                cursor,
                strip,
                (visible_top, uv_v_ref),
            );
        } else {
            for run in runs {
                let (run_start, run_end) = match state.axis {
                    WallAxis::X => (state.origin_x + run.start, state.origin_x + run.end),
                    WallAxis::Z => (state.origin_z + run.start, state.origin_z + run.end),
                };
                let key = run.faces.get(face_index).copied().unwrap_or(state.wall_key);
                let strip = WallLengthFace::new(key, face, run_start, run_end, slice_bottom);
                emit_wall_length_face(
                    context,
                    buckets,
                    scratch,
                    state,
                    cursor,
                    strip,
                    (visible_top, uv_v_ref),
                );
            }
        }
    }

    emit_wall_caps(context, buckets, scratch, state, slice, cursor);
    if slice.sloped_bottom.is_some() {
        emit_wall_arch_soffit(
            context,
            buckets,
            scratch,
            state,
            slice,
            (cursor, follows_ceiling),
        );
    }
}

/// Openings and material fragments retain their parent wall's texture origin.
fn wall_texture_v_reference(
    context: &EmitContext<'_, '_>,
    state: &WallState<'_>,
    face: f32,
    owner_offset: f32,
) -> f32 {
    if state.wall.height.is_some() {
        return state.wall_top;
    }
    let origin = match state.axis {
        WallAxis::X => state.origin_x,
        WallAxis::Z => state.origin_z,
    };
    wall_face_ceiling(context, state, origin, face, owner_offset)
}

/// Appends one wall length face and flushes it under its own material key.
fn emit_wall_length_face(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    cursor: &mut usize,
    strip: WallLengthFace,
    (top_at, uv_v_ref): (impl Fn(f32) -> f32, f32),
) {
    let bottom_y = strip.bottom[0].min(strip.bottom[1]);
    let top = top_at(strip.l0);
    // Flat faces can be clipped exactly in both axes. Sloped or curved faces
    // keep the historical full-height-only subtraction: a partial-height cut
    // across a profile is not yet robust enough to remove.
    let flat = (top - top_at(strip.l1)).abs() <= WALL_COINCIDENCE_EPS
        && (strip.bottom[0] - strip.bottom[1]).abs() <= WALL_COINCIDENCE_EPS
        && [0.1_f32, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9]
            .into_iter()
            .all(|fraction| {
                let at = (strip.l1 - strip.l0).mul_add(fraction, strip.l0);
                (top_at(at) - top).abs() <= WALL_COINCIDENCE_EPS
            });
    if flat {
        let axis = match state.axis {
            WallAxis::X => WallAxis::Z,
            WallAxis::Z => WallAxis::X,
        };
        // Sample on the outward side. A solid behind the face does not hide
        // it; only one that reaches into the half-space seen by the viewer can.
        let probe = strip.normal.mul_add(WALL_COINCIDENCE_EPS * 2.0, strip.face);
        let mut covered = cross_section_covered(context.coverages, axis, probe, &state.members);
        covered.extend(wall_face_covered(
            context.coverages,
            axis,
            probe,
            &state.members,
        ));
        let mut clipped = Vec::with_capacity(covered.len());
        for (low, high, covered_bottom, covered_top) in covered {
            let clipped_low = low.max(strip.l0);
            let clipped_high = high.min(strip.l1);
            let clipped_bottom = covered_bottom.max(bottom_y);
            let clipped_top = covered_top.min(top);
            if clipped_high - clipped_low > WALL_COINCIDENCE_EPS
                && clipped_top - clipped_bottom > WALL_COINCIDENCE_EPS
            {
                clipped.push((clipped_low, clipped_high, clipped_bottom, clipped_top));
            }
        }
        for (left, right, rect_bottom, rect_top) in
            subtract_rectangles((strip.l0, strip.l1, bottom_y, top), &clipped)
        {
            if right - left <= WALL_COINCIDENCE_EPS
                || rect_top - rect_bottom <= WALL_COINCIDENCE_EPS
            {
                continue;
            }
            emit_wall_face_segment(
                context,
                scratch,
                state,
                strip,
                left,
                right,
                [rect_bottom, rect_bottom],
                |_| rect_top,
                uv_v_ref,
            );
        }
        flush_wall_run(buckets, scratch, cursor, strip.key);
        return;
    }

    // A perpendicular partition can cover an entire length-face strip. Such
    // a strip has no room-facing surface. Keep partial-height overlaps to
    // preserve their authored face gradients and sloped ceiling profiles.
    let intervals = if state.wall.height.is_some() {
        let axis = match state.axis {
            WallAxis::X => WallAxis::Z,
            WallAxis::Z => WallAxis::X,
        };
        let probe = strip.normal.mul_add(WALL_COINCIDENCE_EPS * 2.0, strip.face);
        let full_top = top_at(strip.l0).max(top_at(strip.l1));
        let covered: Vec<_> = cross_section_covered(context.coverages, axis, probe, &state.members)
            .into_iter()
            .filter(|(_, _, bottom, ceiling)| {
                *bottom <= bottom_y + WALL_COINCIDENCE_EPS
                    && *ceiling >= full_top - WALL_COINCIDENCE_EPS
            })
            .collect();
        subtract_rectangles((strip.l0, strip.l1, bottom_y, full_top), &covered)
            .into_iter()
            .map(|(lo, hi, _, _)| (lo, hi))
            .collect()
    } else {
        vec![(strip.l0, strip.l1)]
    };
    for (left, right) in intervals {
        let Some((start, end)) = clip_face_span(left, right, |at| top_at(at) - strip.bottom_at(at))
        else {
            continue;
        };
        emit_wall_face_segment(
            context,
            scratch,
            state,
            strip,
            start,
            end,
            [strip.bottom_at(start), strip.bottom_at(end)],
            &top_at,
            uv_v_ref,
        );
    }
    flush_wall_run(buckets, scratch, cursor, strip.key);
}

/// Emits one already-clipped wall-face rectangle with its own room hint.
#[expect(
    clippy::too_many_arguments,
    reason = "the caller has already resolved the face, span and vertical bounds"
)]
fn emit_wall_face_segment(
    context: &EmitContext<'_, '_>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    strip: WallLengthFace,
    left: f32,
    right: f32,
    bottom: [f32; 2],
    top_at: impl Fn(f32) -> f32,
    uv_v_ref: f32,
) {
    add_wall_length_face(
        scratch,
        state.axis,
        left,
        right,
        strip.face,
        bottom,
        top_at,
        uv_v_ref,
        |at, sample_y| wall_material_shade(context, state, strip, at, sample_y),
        strip.reversed,
        strip.flip_u,
        context.contacts,
        context.materials.tile_metres(strip.key),
    );
}

/// Keep the part of a linear span with positive height, inserting the exact
/// meeting point when a curved lintel facet intersects a ceiling profile.
fn clip_face_span(start: f32, end: f32, height: impl Fn(f32) -> f32) -> Option<(f32, f32)> {
    let first = height(start);
    let last = height(end);
    match (first > 0.0, last > 0.0) {
        (true, true) => Some((start, end)),
        (false, false) => None,
        (true, false) => Some((start, (end - start).mul_add(first / (first - last), start))),
        (false, true) => Some(((end - start).mul_add(first / (first - last), start), end)),
    }
}

/// A linear wall span selects its roof at the span's midpoint. Its boundary
/// vertices retain their exact positions and that roof's height, even when
/// the adjacent room owns the same endpoint under point-query precedence.
fn wall_face_ceiling(
    context: &EmitContext<'_, '_>,
    state: &WallState<'_>,
    at: f32,
    face: f32,
    owner_offset: f32,
) -> f32 {
    let (x, z) = match state.axis {
        WallAxis::X => (at, face),
        WallAxis::Z => (face, at),
    };
    context
        .surfaces
        .wall_ceiling_room(state.wall, owner_offset)
        .map_or_else(
            || context.surfaces.wall_ceiling_y_at(state.wall, x, z),
            |room| room.ceiling_y_at(x, z),
        )
}

/// Terminal-slice detection uses its midpoint owner's clear-height profile.
/// A neighbouring room can own the shared endpoint under point-query precedence
/// without changing this span's height relative to its authored wall base.
fn wall_span_profile_top(
    surfaces: &LevelSurfaces<'_>,
    wall: &WallDef,
    span_room: Option<&RoomDef>,
    offset: f32,
) -> f32 {
    let clear = span_room.map_or_else(
        || surfaces.clear_ceiling_height_along(wall, offset),
        |room| {
            let (x, z) = crate::engine::level::wall_point(wall, offset);
            let floor = if room.floor_y.is_finite() {
                room.floor_y
            } else {
                0.0
            };
            let height = room.ceiling_y_at(x, z) - floor;
            if height.is_finite() && height > 0.0 {
                height
            } else {
                crate::engine::level::DEFAULT_CEILING_HEIGHT_M
            }
        },
    );
    wall.y + clear
}

/// Evaluates the authored bottom/top shade in the parent wall's height frame.
/// Opening fragments must not restart that gradient at their own sill/header.
fn wall_material_shade(
    context: &EmitContext<'_, '_>,
    state: &WallState<'_>,
    strip: WallLengthFace,
    at: f32,
    y: f32,
) -> [f32; 3] {
    let top = if state.wall.height.is_some() {
        state.wall_top
    } else {
        let origin = match state.axis {
            WallAxis::X => state.origin_x,
            WallAxis::Z => state.origin_z,
        };
        wall_face_ceiling(
            context,
            state,
            at,
            strip.face,
            f32::midpoint(strip.l0, strip.l1) - origin,
        )
    };
    let fraction =
        ((y - state.wall_base) / (top - state.wall_base).max(f32::EPSILON)).clamp(0.0, 1.0);
    let gradient =
        (WALL_TOP_GRADIENT - WALL_BOTTOM_GRADIENT).mul_add(fraction, WALL_BOTTOM_GRADIENT);
    scaled_wall_color(context.materials, strip.key, strip.shade, gradient)
}

/// Footprints of other walls that span through a cap's horizontal plane, in
/// the cap's local `(along, across)` space.
fn buried_wall_covered(
    context: &EmitContext<'_, '_>,
    state: &WallState<'_>,
    plane: f32,
) -> Vec<(f32, f32, f32, f32)> {
    horizontal_solid_covered(context.coverages, plane, &state.members)
        .into_iter()
        .map(|(x0, x1, z0, z1)| match state.axis {
            WallAxis::X => (x0 - state.origin_x, x1 - state.origin_x, z0, z1),
            WallAxis::Z => (z0 - state.origin_z, z1 - state.origin_z, x0, x1),
        })
        .collect()
}

/// Emits the horizontal caps one solid slice exposes: the top of a half-height
/// wall or window sill, and the underside of a raised wall or door header.
///
/// A cap is only the part of the slice's horizontal face that is actually
/// exposed. Other surfaces can own the same plane instead:
///
/// * the unit's own solid volume: the step between two stacked cells of a
///   coalesced group is an interior face, not two caps back to back;
/// * a room floor: the adjoining rooms' floors meet at a doorway's shared
///   boundary and jointly cover the wall footprint, so a sill whose top lands
///   on that plane is buried under a real floor surface. Emitting it anyway
///   puts two coplanar faces at the same depth, which is the doorway threshold
///   flicker this function exists to prevent;
/// * a projecting window sill: at adjoining openings its authored finish owns
///   just the part of the neighbouring wall top under the sill;
/// * a closed flat roof: its actual footprint covers a coplanar rigid wall
///   cap. A contacting roof's height alone does not cover the wall thickness
///   outside that footprint, and an open room has no roof to cover it;
/// * an earlier-authored wall unit whose solid reaches the same plane: where
///   two perpendicular walls share a corner square at one top (or one bottom),
///   the earlier unit keeps the overlap and this one subtracts its footprint,
///   so the corner square carries exactly one cap instead of two coplanar ones
///   z-fighting. Ordering is by the unit's earliest authored member, so it is
///   deterministic and independent of emission or worker order.
///
/// These are subtracted as rectangles, so a cap covered over only part of
/// its span keeps exactly the exposed remainder instead of disappearing whole
/// or surviving underneath the covering surface.
#[expect(
    clippy::too_many_lines,
    reason = "one cap emitter applies the floor, roof, prior-wall and buried-wall coverage rules"
)]
fn emit_wall_caps(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    slice: &WallSlice,
    cursor: &mut usize,
) {
    let slice_mid = f32::midpoint(slice.start, slice.end);
    let ceiling_along = |offset: f32| context.surfaces.ceiling_y_along(state.wall, offset);
    let floor_along = |offset: f32| {
        let (x, z) = crate::engine::level::wall_point(state.wall, offset);
        context
            .surfaces
            .floor_y_at(x, z)
            .or_else(|| context.surfaces.room_floor_y_at(x, z))
            .unwrap_or(0.0)
    };
    // The cap's own rectangle in (along the wall, across its thickness) space.
    let cap = (slice.start, slice.end, state.t0, state.t1);
    // Floors and projecting sills supply world-space rectangles.
    let surface_covered = |plane: f32, up: bool| -> Vec<(f32, f32, f32, f32)> {
        let area = match state.axis {
            WallAxis::X => (
                state.origin_x + slice.start,
                state.origin_x + slice.end,
                state.t0,
                state.t1,
            ),
            WallAxis::Z => (
                state.t0,
                state.t1,
                state.origin_z + slice.start,
                state.origin_z + slice.end,
            ),
        };
        let mut covered = floor_coverage_at(context.surfaces, plane, area);
        if up {
            covered.extend(context.contacts.window_coverage(
                WindowFace::SillTop,
                plane,
                area,
                context.coverages,
            ));
        }
        // World rects become cap-local `(along, across)` rects: the cap's
        // along coordinate is measured from the wall's own length origin.
        covered
            .into_iter()
            .map(|(x0, x1, z0, z1)| match state.axis {
                WallAxis::X => (x0 - state.origin_x, x1 - state.origin_x, z0, z1),
                WallAxis::Z => (z0 - state.origin_z, z1 - state.origin_z, x0, x1),
            })
            .collect()
    };
    // Slices of the unit that sit directly on top of this one, or directly
    // under it: their span is solid volume, so the shared plane is interior
    // there.
    let self_covered = |plane: f32, above: bool| -> Vec<(f32, f32, f32, f32)> {
        state
            .slices
            .iter()
            .filter(|other| {
                let other_plane = if above { other.bottom } else { other.top };
                (other_plane - plane).abs() <= WALL_COINCIDENCE_EPS
            })
            .map(|other| (other.start, other.end, state.t0, state.t1))
            .collect()
    };
    // Footprints of every earlier-authored unit's solid slices that reach the
    // cap's plane, in the same (along, across) space as the cap. A coplanar
    // top (or bottom) is owned by whichever unit came first; this unit's cap
    // subtracts the earlier wall's length and thickness span so the shared
    // rectangle carries exactly one cap. Only the two planes' own reach
    // participates: a wall that merely rises past this plane does not cover
    // it.
    let earlier_wall_covered = |plane: f32, top: bool| -> Vec<(f32, f32, f32, f32)> {
        let mut covered = Vec::new();
        for coverage in context.coverages {
            // The unit's own solids are `self_covered`; a later unit's cap
            // subtracts this one instead.
            if coverage.owner >= state.first_member {
                continue;
            }
            for &(start, end, bottom, other_top) in &coverage.solids {
                let coplanar = if top {
                    (other_top - plane).abs() <= WALL_COINCIDENCE_EPS
                } else {
                    (bottom - plane).abs() <= WALL_COINCIDENCE_EPS
                };
                if !coplanar {
                    continue;
                }
                // World (x, z) footprint of the other slice: its length span
                // along its own axis, its full thickness across.
                let (x0, x1, z0, z1) = match coverage.axis {
                    WallAxis::X => (start, end, coverage.thickness.0, coverage.thickness.1),
                    WallAxis::Z => (coverage.thickness.0, coverage.thickness.1, start, end),
                };
                covered.push(match state.axis {
                    WallAxis::X => (x0 - state.origin_x, x1 - state.origin_x, z0, z1),
                    WallAxis::Z => (z0 - state.origin_z, z1 - state.origin_z, x0, x1),
                });
            }
        }
        covered
    };
    // A cap that another wall's volume spans through is interior. Its exposed
    // remainder keeps the visible sill or soffit; the covering wall owns the
    // union boundary where the cap disappears.

    // A ceiling-following slice has a conservative flat top, so its terminal
    // slice must not grow a false horizontal cap above a gable slope. A rigid
    // authored wall has a real horizontal top; only actual coplanar roof
    // coverage can hide it, including when its centre is outside the roof.
    let rigid_top = state.wall.height.is_some();
    if rigid_top || slice.top < ceiling_along(slice_mid) - 1e-3 {
        let mut covered = self_covered(slice.top, true);
        covered.extend(surface_covered(slice.top, true));
        covered.extend(earlier_wall_covered(slice.top, true));
        covered.extend(buried_wall_covered(context, state, slice.top));
        if rigid_top {
            covered.extend(coplanar_roof_coverage(context, state, slice.top));
        }
        for rect in subtract_rectangles(cap, &covered) {
            let section = (true, rect);
            emit_wall_slice_cap(context, buckets, scratch, state, slice, cursor, section);
        }
    }

    // The underside is visible wherever it is above the floor the player
    // actually stands on (raised walls, door and window headers).
    if slice.sloped_bottom.is_none() && slice.bottom > floor_along(slice_mid) + 1e-3 {
        let mut covered = self_covered(slice.bottom, false);
        covered.extend(surface_covered(slice.bottom, false));
        covered.extend(earlier_wall_covered(slice.bottom, false));
        covered.extend(buried_wall_covered(context, state, slice.bottom));
        for rect in subtract_rectangles(cap, &covered) {
            let section = (false, rect);
            emit_wall_slice_cap(context, buckets, scratch, state, slice, cursor, section);
        }
    }
}

fn emit_wall_arch_soffit(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    slice: &WallSlice,
    (cursor, follows_ceiling): (&mut usize, bool),
) {
    if state.wall.height.is_some() {
        emit_wall_slice_cap(
            context,
            buckets,
            scratch,
            state,
            slice,
            cursor,
            (false, (slice.start, slice.end, state.t0, state.t1)),
        );
        return;
    }
    let owner = f32::midpoint(slice.start, slice.end);
    let ridge = context
        .surfaces
        .wall_ceiling_room(state.wall, owner)
        .filter(|room| room.ceiling.ridge_axis() == Some(state.axis))
        .and_then(RoomDef::ridge_across)
        .filter(|at| (state.t0..state.t1).contains(at));
    let mut across = vec![state.t0, state.t1];
    if let Some(across_ridge) = ridge {
        across.insert(1, across_ridge);
    }
    let origin = match state.axis {
        WallAxis::X => state.origin_x,
        WallAxis::Z => state.origin_z,
    };
    let along = [origin + slice.start, origin + slice.end];
    let heights = [slice.bottom_at(slice.start), slice.bottom_at(slice.end)];
    let clearance = |point: [f32; 3]| {
        let (at, side) = match state.axis {
            WallAxis::X => (point[0], point[2]),
            WallAxis::Z => (point[2], point[0]),
        };
        let ceiling = wall_face_ceiling(context, state, at, side, owner);
        let top = if follows_ceiling {
            ceiling
        } else {
            ceiling.min(slice.top)
        };
        top - point[1]
    };
    for pair in across.windows(2) {
        let &[lo, hi] = pair else {
            continue;
        };
        let points = wall_cap_points(state.axis, false, along, [lo, hi], heights);
        if points.iter().copied().all(|point| clearance(point) >= 0.0) {
            emit_wall_slice_cap(
                context,
                buckets,
                scratch,
                state,
                slice,
                cursor,
                (false, (slice.start, slice.end, lo, hi)),
            );
        } else {
            emit_clipped_soffit(context, buckets, state.wall_key, points, clearance);
        }
    }
}

fn emit_clipped_soffit(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    key: SurfaceKey,
    points: [[f32; 3]; 4],
    clearance: impl Fn([f32; 3]) -> f32,
) {
    let [first, second, third, last] = points;
    let mut polygon = Vec::new();
    for (start, end) in [
        (last, first),
        (first, second),
        (second, third),
        (third, last),
    ] {
        let start_clearance = clearance(start);
        let end_clearance = clearance(end);
        if (start_clearance >= 0.0) != (end_clearance >= 0.0) {
            let fraction = start_clearance / (start_clearance - end_clearance);
            let [x, y, z] = start;
            let [end_x, end_y, end_z] = end;
            polygon.push([
                (end_x - x).mul_add(fraction, x),
                (end_y - y).mul_add(fraction, y),
                (end_z - z).mul_add(fraction, z),
            ]);
        }
        if end_clearance >= 0.0 {
            polygon.push(end);
        }
    }
    let Some((&corner, others)) = polygon.split_first() else {
        return;
    };
    let normal = quad_normal(points);
    let tile = context.materials.tile_metres(key);
    let mut scratch = Vec::new();
    for pair in others.windows(2) {
        let &[b, c] = pair else {
            continue;
        };
        let corners = [corner, b, c, c];
        let uv = corners.map(|point| tiled_uv(point[0], point[2], tile));
        emit_face(
            context,
            buckets,
            &mut scratch,
            ArchitectureFace {
                points: corners,
                uv,
                top: [false; 4],
                normal,
                vertical: false,
                up: false,
                key,
                kind: PatchKind::Wall,
            },
        );
    }
}

/// Actual flat-roof footprints in a wall cap's local coordinate frame.
fn coplanar_roof_coverage(
    context: &EmitContext<'_, '_>,
    state: &WallState<'_>,
    plane: f32,
) -> Vec<(f32, f32, f32, f32)> {
    context
        .surfaces
        .rooms()
        .iter()
        .filter(|room| {
            room_is_tessellatable(room)
                && room.ceiling.is_flat()
                && (room.eave_y() - plane).abs() <= WALL_COINCIDENCE_EPS
        })
        .map(|room| {
            let (x0, x1, z0, z1) = room.bounds();
            match state.axis {
                WallAxis::X => (x0 - state.origin_x, x1 - state.origin_x, z0, z1),
                WallAxis::Z => (z0 - state.origin_z, z1 - state.origin_z, x0, x1),
            }
        })
        .collect()
}

/// Emits one exposed rectangle of a solid slice's top (`up = true`) or bottom
/// cap and flushes it.
///
/// `rect` is the rectangle in the cap's own `(along the wall, across its
/// thickness)` space, already reduced to the part no other surface owns. The
/// cap looks up or down, so the two directions use opposite winding; the
/// Z-axis world mapping is the transpose of the X-axis one, so its corners
/// run the other way round to keep the same facing.
fn emit_wall_slice_cap(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    slice: &WallSlice,
    cursor: &mut usize,
    (up, rect): (bool, (f32, f32, f32, f32)),
) {
    let y = if up {
        slice.top
    } else {
        slice.bottom_at(f32::midpoint(slice.start, slice.end))
    };
    let key = state
        .unit
        .run_at(f32::midpoint(slice.start, slice.end), y)
        .map_or(state.wall_key, |run| run.body);
    let (mult, grad) = if up {
        (1.00, WALL_TOP_GRADIENT)
    } else {
        (0.85, WALL_BOTTOM_GRADIENT)
    };
    let tile = context.materials.tile_metres(key);
    let (a0, a1, b0, b1) = rect;
    // `rect` is in the cap's own `(along the wall, across its thickness)`
    // space, so the along axis is a local offset from the wall's length
    // origin exactly as [`WallSlice`] is for the length faces. Translate it
    // before anything reads a world coordinate: an untranslated cap is
    // shifted by the wall's origin, which leaves a gap at one jamb and a
    // buried overhang at the other on every wall whose min corner is not
    // zero.
    let along = match state.axis {
        WallAxis::X => [state.origin_x + a0, state.origin_x + a1],
        WallAxis::Z => [state.origin_z + a0, state.origin_z + a1],
    };
    let [y0, y1] = if up {
        [slice.top; 2]
    } else {
        [slice.bottom_at(a0), slice.bottom_at(a1)]
    };
    let points = wall_cap_points(state.axis, up, along, [b0, b1], [y0, y1]);
    let base_color = scaled_wall_color(context.materials, key, mult, grad);
    let colors = [base_color; 4];
    let uv = |point: [f32; 3]| match state.axis {
        WallAxis::X => tiled_uv(point[0], point[2], tile),
        WallAxis::Z => tiled_uv(point[2], point[0], tile),
    };
    let first = scratch.len();
    add_quad(
        scratch,
        [
            (points[0], colors[0], uv(points[0])),
            (points[1], colors[1], uv(points[1])),
            (points[2], colors[2], uv(points[2])),
            (points[3], colors[3], uv(points[3])),
        ],
    );
    super::contact::clip_quad(context.contacts, scratch, first, PatchKind::Wall, None);
    flush_wall_run(buckets, scratch, cursor, key);
}

const fn wall_cap_points(
    axis: WallAxis,
    up: bool,
    [along0, along1]: [f32; 2],
    [b0, b1]: [f32; 2],
    [y0, y1]: [f32; 2],
) -> [[f32; 3]; 4] {
    match (axis, up) {
        (WallAxis::X, true) => [
            [along0, y0, b1],
            [along1, y1, b1],
            [along1, y1, b0],
            [along0, y0, b0],
        ],
        (WallAxis::X, false) => [
            [along0, y0, b0],
            [along1, y1, b0],
            [along1, y1, b1],
            [along0, y0, b1],
        ],
        (WallAxis::Z, true) => [
            [b0, y0, along0],
            [b0, y1, along1],
            [b1, y1, along1],
            [b1, y0, along0],
        ],
        (WallAxis::Z, false) => [
            [b1, y0, along0],
            [b1, y1, along1],
            [b0, y1, along1],
            [b0, y0, along0],
        ],
    }
}

/// Tolerance within which a floor surface is treated as lying on a wall cap's
/// plane, in metres.
///
/// It is the same 1 mm the wall-coincidence resolution uses, so "the same
/// plane" means the same thing wherever two surfaces are deduplicated.
const FLOOR_CAP_EPS: f32 = 1e-3;

/// The rectangles of walkable floor at world Y `y`, clipped to the world
/// `(x0, x1, z0, z1)` area they are needed in.
///
/// The rectangles are the room floor grid cells the floor emitter draws:
/// heights resolve through [`LevelSurfaces::floor_grid`], which samples the
/// same per-cell offsets the mesh, the collision rims and the walkable surface
/// use, so a cap can never be emitted on top of a floor the renderer draws.
fn floor_coverage_at(
    surfaces: &LevelSurfaces<'_>,
    y: f32,
    area: (f32, f32, f32, f32),
) -> Vec<(f32, f32, f32, f32)> {
    let (ax0, ax1, az0, az1) = area;
    let mut rects: Vec<(f32, f32, f32, f32)> = Vec::new();
    for room in surfaces.rooms() {
        if !room_is_tessellatable(room) {
            continue;
        }
        let (rx0, rx1, rz0, rz1) = room.bounds();
        if rx1 <= ax0 || rx0 >= ax1 || rz1 <= az0 || rz0 >= az1 {
            continue;
        }
        // Without regions the room floor is its whole footprint; with them the
        // grid is cut at their edges and each cell resolves its own height.
        if surfaces.regions_for_room(room).is_empty() && surfaces.ramps_for_room(room).is_empty() {
            if (room.floor_y - y).abs() <= FLOOR_CAP_EPS {
                rects.push((rx0.max(ax0), rx1.min(ax1), rz0.max(az0), rz1.min(az1)));
            }
            continue;
        }
        let grid = surfaces.floor_grid(room);
        for iz in 0..grid.cells_z() {
            for ix in 0..grid.cells_x() {
                if (room.floor_y + grid.offset_at(ix, iz) - y).abs() > FLOOR_CAP_EPS {
                    continue;
                }
                let (Some(&x0), Some(&x1)) = (grid.xs.get(ix), grid.xs.get(ix.saturating_add(1)))
                else {
                    continue;
                };
                let (Some(&z0), Some(&z1)) = (grid.zs.get(iz), grid.zs.get(iz.saturating_add(1)))
                else {
                    continue;
                };
                let rect = (x0.max(ax0), x1.min(ax1), z0.max(az0), z1.min(az1));
                if surfaces
                    .ramp_at(f32::midpoint(x0, x1), f32::midpoint(z0, z1))
                    .is_some()
                {
                    continue;
                }
                if rect.0 < rect.1 && rect.2 < rect.3 {
                    rects.push(rect);
                }
            }
        }
    }
    rects
}

/// The two sides of one solid-profile boundary, as absolute Y intervals.
#[derive(Clone, Copy)]
struct WallBoundary<'a> {
    /// Local offset along the wall and the corresponding world X or Z plane.
    position: f32,
    world_at: f32,
    left: &'a [(f32, f32)],
    right: &'a [(f32, f32)],
}

impl WallBoundary<'_> {
    /// A reveal faces the open side of the boundary. The solid side supplies
    /// the roof profile and determines which jamb face can cover the reveal.
    fn solid_sides(&self, (bottom, top): (f32, f32)) -> (bool, bool) {
        let covers = |intervals: &[(f32, f32)]| {
            intervals
                .iter()
                .any(|(low, high)| *low <= bottom + 1e-3 && *high >= top - 1e-3)
        };
        (covers(self.left), covers(self.right))
    }
}

/// Emits the wall's two ends and the reveals where its solid Y profile changes.
///
/// The exposed range at a boundary is the symmetric difference between the
/// solid intervals on the left and right of it.
fn emit_wall_cross_sections(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    cursor: &mut usize,
) {
    let mut boundaries: Vec<f32> =
        Vec::with_capacity(state.slices.len().saturating_mul(2).saturating_add(2));
    boundaries.push(0.0);
    boundaries.push(state.wall.length());
    for slice in &state.slices {
        boundaries.push(slice.start);
        boundaries.push(slice.end);
    }
    boundaries.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    boundaries.dedup_by(|a, b| (*a - *b).abs() <= 1e-3);
    for position in boundaries {
        let world_at = match state.axis {
            WallAxis::X => state.origin_x + position,
            WallAxis::Z => state.origin_z + position,
        };
        let top_at_boundary = |slice: &WallSlice| {
            if state.wall.height.is_some() {
                return slice.top;
            }
            slice.top.min(wall_face_ceiling(
                context,
                state,
                world_at,
                f32::midpoint(state.t0, state.t1),
                f32::midpoint(slice.start, slice.end),
            ))
        };
        let left: Vec<(f32, f32)> = state
            .slices
            .iter()
            .filter(|s| (s.end - position).abs() <= 1e-3)
            .map(|s| (s.bottom_at(position), top_at_boundary(s)))
            .collect();
        let right: Vec<(f32, f32)> = state
            .slices
            .iter()
            .filter(|s| (s.start - position).abs() <= 1e-3)
            .map(|s| (s.bottom_at(position), top_at_boundary(s)))
            .collect();
        let boundary = WallBoundary {
            position,
            world_at,
            left: &left,
            right: &right,
        };
        for (bottom, top) in interval_symmetric_difference(&left, &right) {
            emit_wall_cross_quad(
                context,
                buckets,
                scratch,
                state,
                cursor,
                boundary,
                (bottom, top),
            );
        }
    }
}

/// One cross-section top corner, following the same roof as the length face.
fn wall_cross_top(
    context: &EmitContext<'_, '_>,
    state: &WallState<'_>,
    at: f32,
    across: f32,
    top: f32,
    owner_offset: f32,
) -> f32 {
    if state.wall.height.is_some() {
        return top;
    }
    let center_ceiling = wall_face_ceiling(
        context,
        state,
        at,
        f32::midpoint(state.t0, state.t1),
        owner_offset,
    );
    let ceiling = wall_face_ceiling(context, state, at, across, owner_offset);
    if top >= center_ceiling - WALL_COINCIDENCE_EPS {
        ceiling
    } else {
        top.min(ceiling)
    }
}

/// The solid side selects the roof for an exposed boundary interval.
fn cross_span_owner_offset(
    state: &WallState<'_>,
    boundary: &WallBoundary<'_>,
    span: (f32, f32),
    right_covers: bool,
) -> f32 {
    let (bottom, top) = span;
    state
        .slices
        .iter()
        .find(|slice| {
            let edge = if right_covers { slice.start } else { slice.end };
            (edge - boundary.position).abs() <= WALL_COINCIDENCE_EPS
                && slice.bottom <= bottom + WALL_COINCIDENCE_EPS
                && slice.top >= top - WALL_COINCIDENCE_EPS
        })
        .map_or(boundary.position, |slice| {
            f32::midpoint(slice.start, slice.end)
        })
}

/// Emits one exposed interval of a solid-profile boundary cross-section.
///
/// A cross-section always sits where the wall's solid profile changes, so its
/// own position is frequently a room boundary or inside a perpendicular wall.
/// Light is therefore sampled just *inside* the solid side of the boundary,
/// where the face is unambiguous, and taken from the room it opens into.
///
/// The exposed interval is then reduced to the part no *other* wall's solid
/// volume covers. A wall end that abuts another wall's plane would otherwise
/// emit a second coplanar face at the same depth as that wall's own surface,
/// which is exactly the flicker the coincidence resolution removes inside a
/// group; the coverage test removes it between walls too.
fn emit_wall_cross_quad(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    cursor: &mut usize,
    boundary: WallBoundary<'_>,
    span: (f32, f32),
) {
    let (bottom, top) = span;
    if top <= bottom + 1e-3 {
        return;
    }
    let axis = state.axis;
    let at = boundary.world_at;
    let at_start = boundary.position <= 1e-3;
    let at_end = (boundary.position - state.wall.length()).abs() <= 1e-3;
    let (positive, right_covers) = boundary.solid_sides(span);
    let rect = (state.t0, state.t1, bottom, top);
    let walls = context.coverages;
    let mut covered = cross_section_covered(walls, axis, at, &state.members);
    let wall_count = covered.len();
    if !at_start && !at_end {
        let face = WindowFace::Jamb { axis, positive };
        covered.extend(context.contacts.window_coverage(face, at, rect, walls));
    }
    let jamb = (covered.len() > wall_count).then_some((axis, at));
    let exposed = subtract_rectangles(rect, &covered);
    if exposed.is_empty() {
        return;
    }
    let owner_offset = cross_span_owner_offset(state, &boundary, span, right_covers);
    let key = state
        .unit
        .run_at(boundary.position, f32::midpoint(bottom, top))
        .map_or(state.wall_key, |run| run.body);
    let tile = context.materials.tile_metres(key);
    for face in exposed {
        for (across0, across1, face_bottom, face_top) in cross_section_tiles(context, face, jamb) {
            let top_low_y = wall_cross_top(context, state, at, across0, face_top, owner_offset);
            let top_high_y = wall_cross_top(context, state, at, across1, face_top, owner_offset);
            // Wall ends keep the directional face shading; internal reveals use
            // the darker jamb/head colours.
            let mult = if at_start {
                match state.axis {
                    WallAxis::X => WALL_FACE_WEST_MULT,
                    WallAxis::Z => WALL_FACE_NORTH_MULT,
                }
            } else if at_end {
                match state.axis {
                    WallAxis::X => WALL_FACE_EAST_MULT,
                    WallAxis::Z => WALL_FACE_SOUTH_MULT,
                }
            } else if face_bottom <= state.wall_base + 1e-3 {
                WALL_JAMB_MULT
            } else {
                WALL_HEAD_MULT
            };
            // Corner order: low thickness, high thickness, then the same at the
            // top (see add_wall_cross_quad).
            let bottom_shade =
                scaled_wall_color(context.materials, key, mult, WALL_BOTTOM_GRADIENT);
            let top_shade = scaled_wall_color(context.materials, key, mult, WALL_TOP_GRADIENT);
            let corners = [bottom_shade, bottom_shade, top_shade, top_shade];
            *cursor = scratch.len();
            add_wall_cross_quad(
                scratch,
                axis,
                at,
                (across0, across1),
                face_bottom,
                [top_low_y, top_high_y],
                positive,
                context.contacts,
                corners,
                tile,
            );
            flush_wall_run(buckets, scratch, cursor, key);
        }
    }
}

/// A sill can project farther than its jamb. Give the shortened reveal a
/// vertex at the sill edge too, so the two surfaces rasterize the same edge
/// segments instead of leaving a T-junction at the foot of the jamb.
fn cross_section_tiles(
    context: &EmitContext<'_, '_>,
    rect: (f32, f32, f32, f32),
    jamb: Option<(WallAxis, f32)>,
) -> Vec<(f32, f32, f32, f32)> {
    let Some((axis, at)) = jamb else {
        return vec![rect];
    };
    let (lo, hi, bottom, top) = rect;
    let edge = match axis {
        WallAxis::X => (at, at, lo, hi),
        WallAxis::Z => (lo, hi, at, at),
    };
    let mut cuts = vec![lo, hi];
    for (x0, x1, z0, z1) in
        context
            .contacts
            .window_coverage(WindowFace::SillTop, bottom, edge, context.coverages)
    {
        let ends = match axis {
            WallAxis::X => [z0, z1],
            WallAxis::Z => [x0, x1],
        };
        cuts.extend(
            ends.into_iter()
                .filter(|&t| t > lo + WALL_COINCIDENCE_EPS && t < hi - WALL_COINCIDENCE_EPS),
        );
    }
    cuts.sort_by(f32::total_cmp);
    cuts.dedup_by(|a, b| (*a - *b).abs() <= WALL_COINCIDENCE_EPS);
    cuts.array_windows()
        .map(|&[a, b]| (a, b, bottom, top))
        .collect()
}

/// Step 4: the light fixture batch.
///
/// A fixture's family comes from its catalog id (see
/// `lighting::fixture_profile`): the office panel hangs just below its room's
/// ceiling, a round downlight sits in the same plane, and a wall luminaire
/// mounts at its authored world height. Faces carry only a neutral mask.
/// The renderer supplies the authored colour and independent emission through
/// the fixture's material slot. The housing keeps its ordinary surface.
fn emit_fixtures(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    fixture_controls: &[u32],
) {
    let mut housing: Vec<Vertex> = Vec::new();
    for (fixture_index, light) in context.level.ceiling_lights.iter().enumerate() {
        if !light.x.is_finite() || !light.z.is_finite() {
            continue;
        }
        if crate::engine::lighting::fixture_model_id(&light.fixture).is_some()
            && u32::try_from(fixture_index).is_ok_and(|index| fixture_controls.contains(&index))
        {
            continue;
        }
        scratch.clear();
        housing.clear();
        let profile = crate::engine::lighting::fixture_profile(&light.fixture);
        let (half_w, half_d) =
            crate::engine::lighting::fixture_half_extents_for(profile.kind, light.rotation_degrees);

        // Placement and the analytic source share the same mount resolver.
        let face_emission = [1.0; 3];
        let y = context.placement.fixture_y_for(light);

        match profile.kind {
            crate::engine::lighting::FixtureKind::FluorescentPanel => {
                let x0 = light.x - half_w;
                let x1 = light.x + half_w;
                let z0 = light.z - half_d;
                let z1 = light.z + half_d;
                add_panel_fixture(scratch, &mut housing, x0, x1, z0, z1, y, face_emission);
            }
            crate::engine::lighting::FixtureKind::BlacklightTube => {
                super::fixtures::add_blacklight_fixture(
                    scratch,
                    &mut housing,
                    [light.x, y, light.z],
                    light.rotation_degrees,
                    face_emission,
                );
            }
            crate::engine::lighting::FixtureKind::RoundRecessed => {
                add_round_fixture(
                    scratch,
                    &mut housing,
                    light.x,
                    light.z,
                    y,
                    profile.half_width,
                    face_emission,
                );
            }
            crate::engine::lighting::FixtureKind::WallSconce => {
                add_wall_fixture(
                    scratch,
                    &mut housing,
                    [light.x, y, light.z],
                    light.rotation_degrees,
                    face_emission,
                    profile.wall_fallback_size(),
                );
            }
            crate::engine::lighting::FixtureKind::FlushMount => {
                add_flush_mount_fixture(
                    scratch,
                    &mut housing,
                    light.x,
                    light.z,
                    y,
                    profile.half_width,
                    face_emission,
                );
            }
        }
        let sheet = crate::engine::level::fixture_face_material_index(fixture_index);
        buckets.add_quads(SurfaceKey::new(SurfaceKind::Light, sheet), scratch);
        if profile.kind == crate::engine::lighting::FixtureKind::FluorescentPanel {
            emit_panel_housing(context, buckets, &mut housing);
        } else {
            buckets.add_quads(SurfaceKey::bare(SurfaceKind::Light), &housing);
        }
    }
}

/// Routes existing troffer body geometry through the ordinary metal material,
/// receiver illumination and physical UV frame, separately from source emission.
fn emit_panel_housing(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    housing: &mut [Vertex],
) {
    let key = context.materials.key(
        MaterialSlot::Wall,
        MaterialRef::id(crate::engine::level::FLUORESCENT_PANEL_HOUSING_MATERIAL),
    );
    for quad in housing.as_chunks_mut::<6>().0 {
        // The quad uses a,b,c,a,c,d winding and physical texture repeat.
        let [corner_a, corner_b, corner_c, _, _, corner_d] = *quad;
        let points = [corner_a.pos, corner_b.pos, corner_c.pos, corner_d.pos];
        let normal = quad_normal(points);
        let tint = context.materials.tint(key);
        for vertex in quad {
            vertex.color = [tint[0], tint[1], tint[2], 1.0];
            let [x, y, z] = vertex.pos;
            vertex.uv = if normal[1].abs() > 0.5 {
                context.materials.uv(key, x, z)
            } else if normal[0].abs() > 0.5 {
                context.materials.uv(key, z, y)
            } else {
                context.materials.uv(key, x, y)
            };
        }
    }
    buckets.add_quads(key, housing);
}

/// Step 3b: the glass panes that fill openings.
///
/// An opening with a `glass` material keeps its wall cut and receives a pane
/// quad at the wall's mid-plane. Collision follows the opening's separate
/// authored solidity; transport follows the pane material's actual opaque,
/// cutout or blend coverage, including its texture and vertex alpha.
///
/// The pane is deliberately the opening's own rectangle at the wall's centre
/// plane, with no frame and no thickness: it is a *surface*, so every material
/// feature applies to it — tint, dirt texture, roughness, sheen, alpha mode and
/// emission. A `blend` glass draws in the translucent pass like any other
/// translucent surface, which is what lets a level put real glass in a window
/// without the renderer knowing what a window is.
///
/// A pane is emitted once per authored opening. Two coincident walls that the
/// wall emitter coalesces into one would each emit their own pane; author a
/// wall once, as everywhere else in the format.
fn emit_glass_panes(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for wall in &context.level.walls {
        if !wall.x.is_finite()
            || !wall.z.is_finite()
            || !wall.width.is_finite()
            || !wall.depth.is_finite()
            || !wall.y.is_finite()
            || !wall.height.unwrap_or(0.0).is_finite()
        {
            continue;
        }
        for opening in &wall.openings {
            let Some(material) = opening.glass_ref() else {
                continue;
            };
            if !opening.offset.is_finite()
                || !opening.width.is_finite()
                || !opening.height.is_finite()
                || !opening.sill.is_finite()
                || opening.width <= 0.0
                || opening.height <= 0.0
            {
                continue;
            }
            let key = context.materials.key(MaterialSlot::Wall, material);
            let tile = context.materials.tile_metres(key);
            let tint = context.materials.tint(key);
            let base = wall.y;
            let bottom = opening.bottom(base);
            let top = opening.top(base);
            let near = opening.offset;
            let far = opening.end();
            let (origin_x, origin_z) = wall.length_origin();
            let (t0, t1) = {
                let z0 = wall.z.min(wall.z + wall.depth);
                let z1 = wall.z.max(wall.z + wall.depth);
                let x0 = wall.x.min(wall.x + wall.width);
                let x1 = wall.x.max(wall.x + wall.width);
                match wall.axis() {
                    WallAxis::X => (z0, z1),
                    WallAxis::Z => (x0, x1),
                }
            };
            // The pane sits in the middle of the wall's thickness: one surface,
            // drawn from both sides (nothing in the world is back-face culled,
            // and the shader flips the normal towards the viewer).
            let across = f32::midpoint(t0, t1);
            // Corners in the wall's own winding: p0 -> p1 runs along the opening
            // (u), p0 -> p3 runs up it (v).
            let (p0, p1, p2, p3) = match wall.axis() {
                WallAxis::X => (
                    [origin_x + near, bottom, across],
                    [origin_x + far, bottom, across],
                    [origin_x + far, top, across],
                    [origin_x + near, top, across],
                ),
                WallAxis::Z => (
                    [across, bottom, origin_z + near],
                    [across, bottom, origin_z + far],
                    [across, top, origin_z + far],
                    [across, top, origin_z + near],
                ),
            };
            let (u_near, u_far) = (near, far);
            let uv0 = tiled_uv(u_near, opening.sill, tile);
            let uv1 = tiled_uv(u_far, opening.sill, tile);
            let uv2 = tiled_uv(u_far, opening.sill + opening.height, tile);
            let uv3 = tiled_uv(u_near, opening.sill + opening.height, tile);
            let colours = [tint; 4];
            scratch.clear();
            add_quad(
                scratch,
                [
                    (p0, colours[0], uv0),
                    (p1, colours[1], uv1),
                    (p2, colours[2], uv2),
                    (p3, colours[3], uv3),
                ],
            );
            buckets.add_quads(key.with_frosting(opening.glass_frosting), scratch);
        }
    }
}

/// Step 5: placeholder boxes for every prop whose real model is unavailable
/// (unknown catalogue entry, missing file, malformed GLB).
///
/// Real prop geometry is added by `build_level_geometry_with_assets`, which
/// batches instances per model and draws them with their own texture.
fn emit_prop_fallbacks(
    context: &EmitContext<'_, '_>,
    catalog: &crate::engine::loader::PropCatalog,
    fallback_props: &[&PropDef],
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for prop in fallback_props {
        if prop.shadow_only {
            continue;
        }
        let entry = catalog.get(&prop.model);
        let size = prop.resolved_size(entry.size);
        if !prop.x.is_finite()
            || !prop.y.is_finite()
            || !prop.z.is_finite()
            || !prop.rotation_degrees.is_finite()
            || !prop.pitch_degrees.is_finite()
            || !prop.roll_degrees.is_finite()
            || !prop.scale.is_finite()
            || !size.iter().all(|v| v.is_finite() && *v > 0.0)
            || !entry.color.iter().all(|c| c.is_finite())
        {
            continue;
        }
        scratch.clear();
        let base_y = context.surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
        add_prop_box(scratch, prop, size, entry.color, base_y);
        // Whole run, not per quad: a placeholder box straddling a cell boundary
        // must stay one draw range, like the real prop geometry it stands in for.
        buckets.add_run(
            SurfaceKey::bare(SurfaceKind::PropFallback).with_occlusion(prop.occludes),
            scratch,
        );
    }
}

/// Step 6: local surface markings (signs, floor arrows, warning marks).
///
/// They are static geometry like everything else, bucketed per cell, but drawn
/// in their own pass so the depth bias is explicit. An unknown material is
/// skipped, which is how a level referencing a decal sheet from a newer build
/// still loads. The key's material index is the decal's sheet: a generated
/// atlas slot or an external PNG sheet.
fn emit_decals(
    context: &EmitContext<'_, '_>,
    catalog: &crate::engine::loader::PropCatalog,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for decal in &context.level.decals {
        let Some(sheet) = decal_sheet_index(context.level, catalog.assets(), &decal.material)
        else {
            continue;
        };
        let uv = if sheet < DECAL_EXTERNAL_BASE {
            decal_uv_rect(sheet)
        } else {
            decal_uv_rect_full()
        };
        scratch.clear();
        add_decal_quad(
            scratch,
            decal,
            context.surfaces,
            uv,
            context.level.ceiling_decal_rotation(decal),
        );
        if !scratch.is_empty() {
            let Some(material) = MaterialIndex::try_from(sheet).ok() else {
                continue;
            };
            buckets.add_run(SurfaceKey::new(SurfaceKind::Decal, material), scratch);
        }
    }
}

/// The material key for one named wall face: the `faces` override for its
/// direction, else the wall's own material, else the level default.
fn wall_face_key(context: &EmitContext<'_, '_>, wall: &WallDef, name: &str) -> SurfaceKey {
    let material = wall
        .face_ref(name)
        .unwrap_or_else(|| context.level.defaults.wall_ref());
    context.materials.key(MaterialSlot::Wall, material)
}

/// A wall face's albedo: its material's tint, scaled by the directional face
/// multiplier and the bottom/top gradient. Nothing here knows a material id:
/// the tint comes from the resolved table.
fn scaled_wall_color(
    materials: &MaterialLookup<'_>,
    key: SurfaceKey,
    mult: f32,
    grad: f32,
) -> [f32; 3] {
    let tint = materials.tint(key);
    [
        (tint[0] * mult * grad).min(1.0),
        (tint[1] * mult * grad).min(1.0),
        (tint[2] * mult * grad).min(1.0),
    ]
}
