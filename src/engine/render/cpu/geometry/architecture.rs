//! Generic architectural geometry: ramps, staircases, half walls, columns,
//! archways, guardrails, thresholds and baseboards.
//!
//! Every piece here is theme-independent architecture. The geometry is
//! generated from the level's own rectangles and slopes, and each face draws
//! whatever material the level named for it, so a Home skirting, an office
//! partition and an industrial kick plate are the same mesh with different
//! catalog ids. Nothing in this module carries a texture of its own.
//!
//! The emitters follow the same rules as the wall, floor and skirt emitters:
//!
//! * every face is a whole quad, wound so its front points out of the solid,
//!   with the project's directional face shading and the wall vocabulary's
//!   darker-bottom/brighter-top gradient on vertical faces;
//! * UVs are world-space at the material's `tile_metres`, exactly like a floor,
//!   a ceiling or a wall face, so trim and architecture share the tiling of the
//!   surfaces they stand against;
//! * contact clipping removes surfaces hidden by adjoining solids.
//!
//! Collision boxes derive from the same level primitives. Shadows use
//! the emitted surface triangles, including cutouts.

mod curves;
mod flights;
mod passages;
mod trim;

use super::contact::PatchKind;
use super::{
    EmitContext, MaterialSlot, SMOOTH_NORMAL, SurfaceKey, Vertex, WALL_BOTTOM_GRADIENT,
    WALL_FACE_EAST_MULT, WALL_FACE_NORTH_MULT, WALL_FACE_SOUTH_MULT, WALL_FACE_WEST_MULT,
    WALL_TOP_GRADIENT, add_quad, tiled_uv,
};
use crate::engine::level::construction::{RailGeometry, rail_neighbors, rail_runs};
use crate::engine::level::{ColumnDef, HalfWallDef, MaterialRef, VoidWallDef, WallAxis};
use crate::engine::spatial::SpatialBuckets;
use curves::{emit_arc_wall, emit_pillar};
use flights::{emit_ramp, emit_stair};
use passages::{VaultProfile, emit_arched_passage, emit_archway};
use trim::{emit_baseboard, emit_guardrail, emit_threshold};

/// Shade multiplier of a horizontal face looking up (a cap or a tread).
const FACE_UP_MULT: f32 = 1.0;
/// Shade multiplier of a horizontal face looking down.
const FACE_DOWN_MULT: f32 = 0.85;
/// Tolerance within which a cap is treated as meeting the ceiling exactly and
/// is therefore not emitted, in metres.
const FLUSH_EPS_M: f32 = 0.02;

/// One planar architectural face, ready to emit.
#[derive(Clone, Copy)]
pub(super) struct ArchitectureFace {
    /// Corners in winding order; the quad's front points along `normal`.
    pub(super) points: [[f32; 3]; 4],
    /// Texture coordinates in the same corner order.
    pub(super) uv: [[f32; 2]; 4],
    /// Which corners lie on the face's upper edge: a vertical face takes the
    /// wall gradient from these.
    pub(super) top: [bool; 4],
    /// Outward normal of the face.
    pub(super) normal: [f32; 3],
    /// True for a vertical face (directional shade + vertical gradient), false
    /// for a horizontal one.
    pub(super) vertical: bool,
    /// Horizontal faces looking up take [`FACE_UP_MULT`], looking down
    /// [`FACE_DOWN_MULT`]. Ignored for vertical faces.
    pub(super) up: bool,
    pub(super) key: SurfaceKey,
    pub(super) kind: PatchKind,
}

/// Applies a per-corner mapping over a quad's four values without indexing, so
/// the emitters' corner loops stay lint-clean and provably in bounds.
fn map_corners<T: Copy, U>(values: [T; 4], map: impl Fn(T) -> U) -> [U; 4] {
    let [a, b, c, d] = values;
    [map(a), map(b), map(c), map(d)]
}

/// Emits every architectural piece of the level, in authored order.
pub(super) fn emit_architecture(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for (index, ramp) in context.level.ramps.iter().enumerate() {
        emit_ramp(context, buckets, scratch, index, ramp);
    }
    for (index, stair) in context.level.stairs.iter().enumerate() {
        emit_stair(context, buckets, scratch, index, stair);
    }
    for piece in &context.level.half_walls {
        emit_half_wall(context, buckets, scratch, piece);
    }
    for piece in &context.level.columns {
        emit_column(context, buckets, scratch, piece);
    }
    for piece in &context.level.void_walls {
        emit_void_wall(context, buckets, scratch, piece);
    }
    for piece in &context.level.arc_walls {
        emit_arc_wall(context, buckets, scratch, piece);
    }
    for piece in &context.level.pillars {
        emit_pillar(context, buckets, scratch, piece);
    }
    for piece in &context.level.archways {
        emit_archway(context, buckets, scratch, piece);
    }
    for source in &context.level.guardrails {
        let runs = rail_runs(source, context.level);
        for (index, rail) in runs.iter().enumerate() {
            if let Some(geometry) =
                RailGeometry::new(rail, rail_neighbors(&runs, index), context.surfaces)
            {
                emit_guardrail(context, buckets, scratch, rail, &geometry);
            }
        }
    }
    emit_construction(context, buckets, scratch);
    for strip in &context.level.thresholds {
        emit_threshold(context, buckets, scratch, strip);
    }
    for (index, board) in context.level.baseboards.iter().enumerate() {
        emit_baseboard(context, buckets, scratch, index, board);
    }
}

fn emit_construction(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    let walls = context.level.walls.iter().flat_map(|wall| {
        crate::engine::level::construction::resolved_wall_pieces(wall, &context.level.defaults)
    });
    let tunnels = context.level.rooms.iter().flat_map(|room| {
        room.tunnels
            .iter()
            .filter(|tunnel| !tunnel.shape.is_arch())
            .flat_map(|tunnel| tunnel.pieces(room))
    });
    for piece in walls.chain(tunnels) {
        let key = construction_key(context, piece.material);
        emit_box(
            context,
            buckets,
            scratch,
            (piece.bounds.min, piece.bounds.max),
            BoxKeys {
                faces: key,
                ends: key,
                cap: Some(key),
                bottom: Some(key),
            },
        );
    }
    for room in &context.level.rooms {
        for tunnel in room.tunnels.iter().filter(|tunnel| tunnel.shape.is_arch()) {
            emit_arched_passage(context, buckets, scratch, room, tunnel);
        }
    }
}

#[derive(Clone, Copy)]
enum FaceShading {
    Flat,
    Smooth,
    Lining(VaultProfile),
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// The cross product of two world vectors, as a plain `[f32; 3]`.
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1].mul_add(b[2], -(a[2] * b[1])),
        a[2].mul_add(b[0], -(a[0] * b[2])),
        a[0].mul_add(b[1], -(a[1] * b[0])),
    ]
}

/// The dot product of two world vectors.
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[2].mul_add(b[2], a[1].mul_add(b[1], a[0] * b[0]))
}

/// `a - b` as a plain `[f32; 3]`.
fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// The unit vector along `value`, or `[0, 1, 0]` for a degenerate one.
fn normalized3(value: [f32; 3]) -> [f32; 3] {
    let length_sq = dot(value, value);
    if !length_sq.is_finite() || length_sq <= 1.0e-12 {
        return [0.0, 1.0, 0.0];
    }
    let inverse = 1.0 / length_sq.sqrt();
    [value[0] * inverse, value[1] * inverse, value[2] * inverse]
}

/// The normal of the first non-degenerate triangle in the quad's winding.
fn quad_normal(points: [[f32; 3]; 4]) -> [f32; 3] {
    let edge_a = [
        points[1][0] - points[0][0],
        points[1][1] - points[0][1],
        points[1][2] - points[0][2],
    ];
    let edge_b = [
        points[2][0] - points[0][0],
        points[2][1] - points[0][1],
        points[2][2] - points[0][2],
    ];
    let normal = cross(edge_a, edge_b);
    // A falling ramp can repeat p1 == p2 where its upper edge meets the
    // bottom. Orient the surviving p0-p2-p3 triangle before folding the face;
    // a zero first triangle must not mask an inward winding.
    if normal.iter().all(|component| component.abs() <= 0.0) {
        cross(edge_b, sub3(points[3], points[0]))
    } else {
        normal
    }
}

/// Reverses a quad's winding when it points against `expected`, carrying every
/// per-corner attribute with it.
///
/// The archway, ramp and staircase quads are built from their own local axes, so
/// the winding a slope or a rotated run produces depends on the sign of the
/// slope; normalising it here keeps every emitter's geometry consistently wound
/// without a sign case in each one.
fn orient(
    points: &mut [[f32; 3]; 4],
    uv: &mut [[f32; 2]; 4],
    top: &mut [bool; 4],
    expected: [f32; 3],
) {
    if dot(quad_normal(*points), expected) >= 0.0 {
        return;
    }
    points.swap(1, 3);
    uv.swap(1, 3);
    top.swap(1, 3);
}

/// The squared distance between two world points, for the coincident-corner
/// test that decides whether a face is a triangle.
fn distance_squared(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    d[2].mul_add(d[2], d[1].mul_add(d[1], d[0] * d[0]))
}

/// Wall-style directional shade for a vertical face, from its outward normal.
fn face_mult(normal: [f32; 3]) -> f32 {
    if normal[0].abs() >= normal[2].abs() {
        if normal[0] >= 0.0 {
            WALL_FACE_EAST_MULT
        } else {
            WALL_FACE_WEST_MULT
        }
    } else if normal[2] >= 0.0 {
        WALL_FACE_SOUTH_MULT
    } else {
        WALL_FACE_NORTH_MULT
    }
}

/// Emits one architectural face, clearing and flushing its quad on its own so
/// multi-material pieces stay simple.
pub(super) fn emit_face(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    face: ArchitectureFace,
) {
    emit_face_inner(context, buckets, scratch, face, FaceShading::Flat);
}

/// Emits one face of a smooth round body.
///
/// Exactly [`emit_face`], but the quad's vertices carry [`SMOOTH_NORMAL`]: the
/// frame pass resolves their normal from every vertex coincident with the ring
/// position instead of from this segment's own flat face, so a segmented
/// cylinder shades as one curved surface. The emitter must reuse one ring
/// position for the two segments that meet there (see `emit_pillar` and
/// `emit_arc_wall`), which is what makes the coincidence exact.
fn emit_smooth_face(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    face: ArchitectureFace,
) {
    emit_face_inner(context, buckets, scratch, face, FaceShading::Smooth);
}

/// The shared body of [`emit_face`] and [`emit_smooth_face`].
fn emit_face_inner(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    face: ArchitectureFace,
    shading: FaceShading,
) {
    let mult = if face.vertical {
        face_mult(face.normal)
    } else if face.up {
        FACE_UP_MULT
    } else {
        FACE_DOWN_MULT
    };
    let tint = context.materials.tint(face.key);
    let normals = match shading {
        FaceShading::Lining(profile) => face.points.map(|point| profile.normal(point)),
        FaceShading::Flat | FaceShading::Smooth => [face.normal; 4],
    };
    let base = std::array::from_fn(|index| {
        let top = face.top.get(index).copied().unwrap_or(false);
        let gradient = if top {
            WALL_TOP_GRADIENT
        } else {
            WALL_BOTTOM_GRADIENT
        };
        if matches!(shading, FaceShading::Lining(_)) && !face.vertical {
            // Blend from the exact wall-top tint at either spring to the
            // underside tint at the crown. Never restart a gradient per facet.
            let normal = normals.get(index).copied().unwrap_or(face.normal);
            return tint.map(|channel| {
                let wall = channel * face_mult(normal) * WALL_TOP_GRADIENT;
                channel
                    .mul_add(FACE_DOWN_MULT, -wall)
                    .mul_add(normal[1].powi(2), wall)
                    .min(1.0)
            });
        }
        let factor = if face.vertical { gradient } else { 1.0 };
        tint.map(|channel| (channel * mult * factor).min(1.0))
    });
    scratch.clear();
    // Consecutive coincident corners reduce the quad to a triangle. Avoid
    // emitting a degenerate second primitive at the end of a ramp.
    let (points, quad_colors, uv) = fold_triangle_to_quad(face.points, base, face.uv);
    add_quad(
        scratch,
        [
            (points[0], quad_colors[0], uv[0]),
            (points[1], quad_colors[1], uv[1]),
            (points[2], quad_colors[2], uv[2]),
            (points[3], quad_colors[3], uv[3]),
        ],
    );
    if !matches!(shading, FaceShading::Flat) {
        // `scratch` was cleared above, so these are exactly this quad's six
        // vertices: mark the whole quad for ring-averaged normals.
        for vertex in scratch.iter_mut() {
            vertex.normal = SMOOTH_NORMAL;
        }
    }
    super::contact::clip_quad(context.contacts, scratch, 0, face.kind, context.trim_owner);
    buckets.add_quads(face.key, scratch);
}

/// Reorders one face's per-corner attributes so a coincident adjacent pair
/// lands on the last two corners.
///
/// A genuine quad is returned unchanged. For a triangle-shaped face the three
/// distinct corners keep their winding order and the third is repeated;
/// [`crate::engine::spatial`]'s index pass recognises `corner[2] == corner[3]` and
/// emits a single triangle.
fn fold_triangle_to_quad<T: Copy + Default>(
    points: [[f32; 3]; 4],
    colors: [T; 4],
    uv: [[f32; 2]; 4],
) -> ([[f32; 3]; 4], [T; 4], [[f32; 2]; 4]) {
    for first in 0..4usize {
        let second = if first == 3 {
            0
        } else {
            first.saturating_add(1)
        };
        let a = points.get(first).copied().unwrap_or_default();
        let b = points.get(second).copied().unwrap_or_default();
        if distance_squared(a, b) > 1.0e-12 {
            continue;
        }
        // Drop the first corner of the coincident pair; the three survivors are
        // the triangle's corners in winding order, and the last repeats. The
        // order is built with `from_fn` so no index ever needs checking.
        let source = |slot: usize| {
            let triangle_slot = if slot >= 3 { 2 } else { slot };
            let sum = second.saturating_add(triangle_slot);
            if sum >= 4 { sum.saturating_sub(4) } else { sum }
        };
        return (
            std::array::from_fn(|slot| points.get(source(slot)).copied().unwrap_or_default()),
            std::array::from_fn(|slot| colors.get(source(slot)).copied().unwrap_or_default()),
            std::array::from_fn(|slot| uv.get(source(slot)).copied().unwrap_or_default()),
        );
    }
    (points, colors, uv)
}

#[derive(Clone, Copy)]
struct HorizontalRect {
    axis: WallAxis,
    span: (f32, f32),
    across: (f32, f32),
    y: f32,
}

/// The four corners of a horizontal rectangle at world Y `y`, wound so the quad
/// faces up, with its UVs in the same order.
fn horizontal_quad(
    axis: WallAxis,
    span: (f32, f32),
    across: (f32, f32),
    y: f32,
    uv: impl Fn([f32; 3]) -> [f32; 2],
) -> ([[f32; 3]; 4], [[f32; 2]; 4]) {
    let (a0, a1) = span;
    let (b0, b1) = across;
    let points: [[f32; 3]; 4] = match axis {
        WallAxis::X => [[a0, y, b1], [a1, y, b1], [a1, y, b0], [a0, y, b0]],
        WallAxis::Z => [[b1, y, a0], [b0, y, a0], [b0, y, a1], [b1, y, a1]],
    };
    let uvs = points.map(uv);
    (points, uvs)
}

/// Emits one horizontal quad (a cap or a tread) facing up.
fn emit_horizontal(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    key: SurfaceKey,
    kind: PatchKind,
    rect: HorizontalRect,
    tile: f32,
) {
    let HorizontalRect {
        axis,
        span,
        across,
        y,
    } = rect;
    let (points, uv) = horizontal_quad(axis, span, across, y, |point| match axis {
        WallAxis::X => tiled_uv(point[0], point[2], tile),
        WallAxis::Z => tiled_uv(point[2], point[0], tile),
    });
    emit_face(
        context,
        buckets,
        scratch,
        ArchitectureFace {
            points,
            uv,
            top: [false; 4],
            normal: [0.0, 1.0, 0.0],
            vertical: false,
            up: true,
            key,
            kind,
        },
    );
}

/// The level definition resolves the finish. The mesh chooses the batching slot.
fn wall_key(context: &EmitContext<'_, '_>, material: MaterialRef<'_>) -> SurfaceKey {
    context.materials.key(MaterialSlot::Wall, material)
}

fn construction_key(
    context: &EmitContext<'_, '_>,
    material: Option<MaterialRef<'_>>,
) -> SurfaceKey {
    wall_key(
        context,
        material.unwrap_or_else(|| context.level.defaults.wall_ref()),
    )
}

fn floor_key(context: &EmitContext<'_, '_>, material: MaterialRef<'_>) -> SurfaceKey {
    context.materials.key(MaterialSlot::Floor, material)
}

/// `u32` to `f32` for the small counts (steps, segments) the level bounds.
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "bounded by level validation, far below 2^24"
)] // bounded by level validation, far below 2^24
const fn u32_to_f32(value: u32) -> f32 {
    value as f32
}

// ---------------------------------------------------------------------------
// Half walls, columns and void walls
// ---------------------------------------------------------------------------

/// Emits a solid box's visible faces: four sides, a top cap and (when the box
/// stands clear of the floor) a bottom cap.
///
/// `cap` is skipped when the box's top meets the local ceiling exactly, which
/// is what keeps a full-height column from z-fighting the ceiling plane; the
/// caller decides that by passing `None`.
fn emit_box(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    bounds: ([f32; 3], [f32; 3]),
    keys: BoxKeys,
) {
    let (min, max) = bounds;
    let (x0, y0, z0) = <(f32, f32, f32)>::from(min);
    let (x1, y1, z1) = <(f32, f32, f32)>::from(max);
    if !(x1 > x0 && y1 > y0 && z1 > z0) {
        return;
    }
    // A box wholly inside one wall solid has no visible surface. Collision is
    // built from the authored box separately, and the enclosing wall still
    // owns the boundary and its occluder geometry.
    if context.contacts.wall_contains(min, max) {
        return;
    }
    let tile = context.materials.tile_metres(keys.faces);
    // The four vertical faces. `faces` covers the two across-thickness sides,
    // `ends` the two short ends.
    let verticals: [([[f32; 3]; 4], [f32; 3], SurfaceKey); 4] = [
        (
            [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
            [1.0, 0.0, 0.0],
            keys.ends,
        ),
        (
            [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
            [-1.0, 0.0, 0.0],
            keys.ends,
        ),
        (
            [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
            [0.0, 0.0, 1.0],
            keys.faces,
        ),
        (
            [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
            [0.0, 0.0, -1.0],
            keys.faces,
        ),
    ];
    for (points, normal, key) in verticals {
        let face_tile = context.materials.tile_metres(key);
        let uv: [[f32; 2]; 4] = points.map(|point| match normal {
            [1.0 | -1.0, 0.0, 0.0] => tiled_uv(point[2], y1 - point[1], face_tile),
            _ => tiled_uv(point[0], y1 - point[1], face_tile),
        });
        emit_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top: [false, false, true, true],
                normal,
                vertical: true,
                up: false,
                key,
                kind: PatchKind::Wall,
            },
        );
    }
    emit_box_caps(context, buckets, scratch, (min, max), keys, tile);
}

/// Emits a solid box's top and (when it stands clear of the floor) bottom caps.
fn emit_box_caps(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    bounds: ([f32; 3], [f32; 3]),
    keys: BoxKeys,
    tile: f32,
) {
    let (min, max) = bounds;
    let (x0, z0) = (min[0], min[2]);
    let (x1, z1) = (max[0], max[2]);
    let (y0, y1) = (min[1], max[1]);
    if let Some(cap) = keys.cap {
        emit_horizontal(
            context,
            buckets,
            scratch,
            cap,
            PatchKind::Wall,
            HorizontalRect {
                axis: WallAxis::X,
                span: (x0, x1),
                across: (z0, z1),
                y: y1,
            },
            context.materials.tile_metres(cap),
        );
    }
    if let Some(bottom) = keys.bottom {
        let (mut points, mut uv) = horizontal_quad(WallAxis::X, (x0, x1), (z0, z1), y0, |point| {
            tiled_uv(point[0], point[2], tile)
        });
        // The helper faces upward; reverse the underside and its attached UVs.
        points.swap(1, 3);
        uv.swap(1, 3);
        emit_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top: [false; 4],
                normal: [0.0, -1.0, 0.0],
                vertical: false,
                up: false,
                key: bottom,
                kind: PatchKind::Wall,
            },
        );
    }
}

/// The resolved material keys of one solid box.
#[derive(Clone, Copy)]
struct BoxKeys {
    /// The two faces along the length axis.
    faces: SurfaceKey,
    /// The two short ends.
    ends: SurfaceKey,
    /// The top cap, or `None` when the top meets the ceiling exactly.
    cap: Option<SurfaceKey>,
    /// The bottom cap, or `None` when the box stands on the floor.
    bottom: Option<SurfaceKey>,
}

/// Resolves the keys of a box-like piece whose length faces, ends and cap have
/// their own material references.
fn box_keys(
    context: &EmitContext<'_, '_>,
    faces: MaterialRef<'_>,
    ends: MaterialRef<'_>,
    cap: MaterialRef<'_>,
    cap_flush: bool,
    bottom_visible: bool,
) -> BoxKeys {
    let face_key = wall_key(context, faces);
    BoxKeys {
        faces: face_key,
        ends: wall_key(context, ends),
        cap: if cap_flush {
            None
        } else {
            Some(wall_key(context, cap))
        },
        bottom: bottom_visible.then_some(face_key),
    }
}

/// Emits one half wall.
fn emit_half_wall(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &HalfWallDef,
) {
    let Some(boxed) = piece.solid_box(context.surfaces) else {
        return;
    };
    let (x0, x1, z0, z1) = piece.bounds();
    let (cx, cz) = (f32::midpoint(x0, x1), f32::midpoint(z0, z1));
    let floor = context.surfaces.floor_y_at(cx, cz).unwrap_or(boxed.min[1]);
    let ceiling = context.surfaces.ceiling_y_at(cx, cz);
    let keys = box_keys(
        context,
        piece.material_ref(&context.level.defaults),
        piece.end_ref(&context.level.defaults),
        piece.cap_ref(&context.level.defaults),
        (boxed.max[1] - ceiling).abs() <= FLUSH_EPS_M,
        boxed.min[1] - floor > 0.02,
    );
    emit_box(context, buckets, scratch, (boxed.min, boxed.max), keys);
}

/// Emits one column / post.
fn emit_column(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &ColumnDef,
) {
    let Some(boxed) = piece.solid_box(context.surfaces) else {
        return;
    };
    let (x0, x1, z0, z1) = piece.bounds();
    let (cx, cz) = (f32::midpoint(x0, x1), f32::midpoint(z0, z1));
    let floor = context.surfaces.floor_y_at(cx, cz).unwrap_or(boxed.min[1]);
    let ceiling = context.surfaces.ceiling_y_at(cx, cz);
    let keys = box_keys(
        context,
        piece.material_ref(&context.level.defaults),
        piece.material_ref(&context.level.defaults),
        piece.cap_ref(&context.level.defaults),
        (boxed.max[1] - ceiling).abs() <= 1.0e-4,
        boxed.min[1] - floor > 1.0e-4,
    );
    emit_box(context, buckets, scratch, (boxed.min, boxed.max), keys);
}

/// Emit each authored void-wall face with ordinary material and occlusion
/// semantics. The enclosing slab remains solid.
fn emit_void_wall(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &VoidWallDef,
) {
    let (min, max) = piece.bounds();
    if !(max[0] > min[0] && max[1] > min[1] && max[2] > min[2]) {
        return;
    }
    let wall = wall_key(context, MaterialRef::id(&piece.material));
    for face in piece.faces() {
        let normal = face.normal;
        let vertical = normal[1].abs() < 0.5;
        let up = normal[1] > 0.0;
        let deck = piece.deck_material.as_deref().filter(|_| up);
        let (key, kind) = deck.map_or((wall, PatchKind::Wall), |material| {
            (
                floor_key(context, MaterialRef::id(material)),
                PatchKind::Floor,
            )
        });
        let tile = context.materials.tile_metres(key);
        // A vertical face keeps the wall vocabulary's UV convention: `u` runs
        // along the face's horizontal extent, `v` is measured down from the
        // box top. A horizontal face tiles in world X/Z like a floor or cap.
        let uv: [[f32; 2]; 4] = face.points.map(|point| {
            if vertical {
                let horizontal = if normal[0].abs() >= normal[2].abs() {
                    point[2]
                } else {
                    point[0]
                };
                tiled_uv(horizontal, max[1] - point[1], tile)
            } else {
                tiled_uv(point[0], point[2], tile)
            }
        });
        // The top edge follows each corner's own height, so the reversed
        // (inward) winding keeps the gradient on the same edge as its outward
        // twin.
        let top = std::array::from_fn(|index| {
            let point = face.points.get(index).copied().unwrap_or_default();
            (point[1] - max[1]).abs() <= 1.0e-6
        });
        emit_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points: face.points,
                uv,
                top,
                normal,
                vertical,
                up,
                key: key.with_occlusion(piece.occludes),
                kind,
            },
        );
    }
}
