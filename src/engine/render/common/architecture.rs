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
//!
//! [`LevelDef::architecture_solids`]: crate::engine::level::LevelDef::architecture_solids

use super::contact::PatchKind;
use super::geometry::{EmitContext, WALL_BOTTOM_GRADIENT, WALL_TOP_GRADIENT};
use super::{
    MaterialSlot, SMOOTH_NORMAL, SurfaceGrid, SurfaceKey, Vertex, WALL_COINCIDENCE_EPS,
    WALL_FACE_EAST_MULT, WALL_FACE_NORTH_MULT, WALL_FACE_SOUTH_MULT, WALL_FACE_WEST_MULT, add_quad,
    emit_surface_grid, tiled_uv,
};
use crate::engine::level::construction::{RailBand, RailGeometry, rail_neighbors, rail_runs};
use crate::engine::level::surface_cells;
use crate::engine::level::{
    ArcWallDef, ArchwayDef, BaseboardDef, BaseboardUvProjection, ColumnDef, FloorEdge,
    GuardrailDef, HalfWallDef, LevelDef, LevelSurfaces, MaterialRef, PillarDef, RampDef, StairDef,
    ThresholdDef, VoidWallDef, WallAxis, axis_positions, round_point,
};
use crate::engine::spatial::SpatialBuckets;

/// Shade multiplier of a horizontal face looking up (a cap or a tread).
const FACE_UP_MULT: f32 = 1.0;
/// Shade multiplier of a horizontal face looking down.
const FACE_DOWN_MULT: f32 = 0.85;
/// Tolerance within which a cap is treated as meeting the ceiling exactly and
/// is therefore not emitted, in metres.
const FLUSH_EPS_M: f32 = 0.02;
/// Rise below which an archway soffit segment is treated as a horizontal flat
/// lintel rather than a sloped intrados, in metres. An `arch_rise` of `0.0`
/// produces exactly-flat segments; a real curve's segments climb by centimetres,
/// far above this.
const FLAT_SOFFIT_EPS_M: f32 = 1.0e-4;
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
pub fn emit_architecture(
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

/// The passage extends the same transverse facet from mouth to mouth.
#[derive(Clone, Copy)]
struct PassageFrame {
    axis: WallAxis,
    run: [f32; 2],
    across_origin: f32,
    floor: f32,
    top: f32,
    key: SurfaceKey,
    tile: f32,
    shading: FaceShading,
}

#[derive(Clone, Copy)]
enum FaceShading {
    Flat,
    Smooth,
    Lining(VaultProfile),
}

/// Cross section of the continuous inner surface, including the straight legs.
/// The mesh uses planar facets for winding and occlusion.
#[derive(Clone, Copy)]
struct VaultProfile {
    axis: WallAxis,
    centre: f32,
    half_width: f32,
    spring: f32,
    rise: f32,
}

impl VaultProfile {
    fn normal(self, point: [f32; 3]) -> [f32; 3] {
        // Inward ellipse gradient. Below the spring it is exactly horizontal.
        let across = (self.centre - world_across(self.axis, point)) / self.half_width.powi(2);
        let down = -(point[1] - self.spring).max(0.0) / self.rise.powi(2);
        normalized3(match self.axis {
            WallAxis::X => [0.0, down, across],
            WallAxis::Z => [across, down, 0.0],
        })
    }
}

impl PassageFrame {
    const fn point(self, run: f32, across: f32, y: f32) -> [f32; 3] {
        match self.axis {
            WallAxis::X => [run, y, across],
            WallAxis::Z => [across, y, run],
        }
    }

    fn roof(
        self,
        context: &EmitContext<'_, '_>,
        buckets: &mut SpatialBuckets<SurfaceKey>,
        scratch: &mut Vec<Vertex>,
        across: [f32; 2],
    ) {
        emit_horizontal(
            context,
            buckets,
            scratch,
            self.key,
            PatchKind::Wall,
            HorizontalRect {
                axis: self.axis,
                span: self.run.into(),
                across: across.into(),
                y: self.top,
            },
            self.tile,
        );
    }

    /// Mouth strips taper down to the shared underside facet.
    fn mouth(
        self,
        context: &EmitContext<'_, '_>,
        buckets: &mut SpatialBuckets<SurfaceKey>,
        scratch: &mut Vec<Vertex>,
        across: [f32; 2],
        heights: [f32; 2],
    ) {
        let [a, b] = across;
        let [y0, y1] = heights;
        for (at, direction) in [(self.run[0], -1.0), (self.run[1], 1.0)] {
            let normal = match self.axis {
                WallAxis::X => [direction, 0.0, 0.0],
                WallAxis::Z => [0.0, 0.0, direction],
            };
            let mut points = [
                self.point(at, a, y0),
                self.point(at, b, y1),
                self.point(at, b, self.top),
                self.point(at, a, self.top),
            ];
            let mut uv = points.map(|point| {
                tiled_uv(
                    world_across(self.axis, point),
                    self.top - point[1],
                    self.tile,
                )
            });
            let mut top = [false, false, true, true];
            orient(&mut points, &mut uv, &mut top, normal);
            emit_face(
                context,
                buckets,
                scratch,
                ArchitectureFace {
                    points,
                    uv,
                    top,
                    normal,
                    vertical: true,
                    up: false,
                    key: self.key,
                    kind: PatchKind::Wall,
                },
            );
        }
    }

    /// One longitudinal sheet.
    fn sheet(
        self,
        context: &EmitContext<'_, '_>,
        buckets: &mut SpatialBuckets<SurfaceKey>,
        scratch: &mut Vec<Vertex>,
        across: [f32; 2],
        heights: [f32; 2],
        across_uv: [f32; 2],
    ) {
        let [a, b] = across;
        let [y0, y1] = heights;
        let width = b - a;
        let rise = y1 - y0;
        let normal = normalized3(match self.axis {
            WallAxis::X => [0.0, -width, rise],
            WallAxis::Z => [rise, -width, 0.0],
        });
        let vertical = width.abs() <= f32::EPSILON;
        let [start, end] = self.run;
        let mut points = [
            self.point(start, a, y0),
            self.point(end, a, y0),
            self.point(end, b, y1),
            self.point(start, b, y1),
        ];
        let [u0, u1] = across_uv;
        let mut uv = [
            tiled_uv(start, u0, self.tile),
            tiled_uv(end, u0, self.tile),
            tiled_uv(end, u1, self.tile),
            tiled_uv(start, u1, self.tile),
        ];
        let mut top = [y0 > y1, y0 > y1, y1 > y0, y1 > y0];
        orient(&mut points, &mut uv, &mut top, normal);
        emit_face_inner(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top,
                normal,
                vertical,
                up: false,
                key: self.key,
                kind: PatchKind::Wall,
            },
            self.shading,
        );
    }
}

fn emit_arched_passage(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    room: &crate::engine::level::RoomDef,
    tunnel: &crate::engine::level::construction::TunnelDef,
) {
    let axis = tunnel.axis();
    let envelope = tunnel.bounds(room);
    let [x0, floor, z0] = envelope.min;
    let [x1, crown, z1] = envelope.max;
    let (run, across_origin) = match axis {
        WallAxis::X => ([x0, x1], z0),
        WallAxis::Z => ([z0, z1], x0),
    };
    let key = construction_key(context, tunnel.material_ref());
    let top = crown + tunnel.thickness;
    let frame = PassageFrame {
        axis,
        run,
        across_origin,
        floor,
        top,
        key,
        tile: context.materials.tile_metres(key),
        shading: FaceShading::Flat,
    };
    let outer = [
        across_origin - tunnel.thickness,
        across_origin + tunnel.width + tunnel.thickness,
    ];
    if (top - room.eave_y()).abs() > WALL_COINCIDENCE_EPS {
        frame.roof(context, buckets, scratch, outer);
    }
    let facets = tunnel.facets();
    let (Some(first), Some(last)) = (facets.first(), facets.last()) else {
        return;
    };
    let inner = [across_origin, across_origin + tunnel.width];
    frame.mouth(context, buckets, scratch, [outer[0], inner[0]], [floor; 2]);
    frame.mouth(context, buckets, scratch, [inner[1], outer[1]], [floor; 2]);
    frame.sheet(
        context,
        buckets,
        scratch,
        [outer[0]; 2],
        [top, floor],
        [top, floor],
    );
    frame.sheet(
        context,
        buckets,
        scratch,
        [outer[1]; 2],
        [floor, top],
        [floor, top],
    );
    let left_spring = first.height[0];
    let right_spring = last.height[1];
    // Only the lining is tangent across sheet boundaries. Mouths, outside
    // walls and the roof must retain their separate hard edges.
    let lining = PassageFrame {
        shading: FaceShading::Lining(VaultProfile {
            axis,
            centre: tunnel.width.mul_add(0.5, across_origin),
            half_width: tunnel.width * 0.5,
            spring: floor + left_spring,
            rise: tunnel.clearance - left_spring,
        }),
        ..frame
    };
    if left_spring > 0.0 {
        lining.sheet(
            context,
            buckets,
            scratch,
            [inner[0]; 2],
            [floor, floor + left_spring],
            [0.0, left_spring],
        );
    }
    let mut uv_start = left_spring;
    for facet in facets {
        let across = facet.span.map(|at| frame.across_origin + at);
        let heights = facet.height.map(|height| frame.floor + height);
        let length = (across[1] - across[0]).hypot(heights[1] - heights[0]);
        let uv_end = uv_start + length;
        frame.mouth(context, buckets, scratch, across, heights);
        lining.sheet(
            context,
            buckets,
            scratch,
            across,
            heights,
            [uv_start, uv_end],
        );
        uv_start = uv_end;
    }
    if right_spring > 0.0 {
        lining.sheet(
            context,
            buckets,
            scratch,
            [inner[1]; 2],
            [floor + right_spring, floor],
            [uv_start, uv_start + right_spring],
        );
    }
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

// ---------------------------------------------------------------------------
// Ramps
// ---------------------------------------------------------------------------

/// The cut changes extent only. Sample gradients and UVs in the original
/// frame, including a new end created in the middle of a longer ramp.
fn emit_ramp(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    index: usize,
    ramp: &RampDef,
) {
    if !ramp.width.is_finite()
        || !ramp.depth.is_finite()
        || ramp.width <= 0.0
        || ramp.depth <= 0.0
        || !ramp.base_offset().is_finite()
        || !ramp.rise().is_finite()
    {
        return;
    }
    let Some((_, room)) = context.surfaces.ramp_room(ramp) else {
        return;
    };
    let floor = if room.floor_y.is_finite() {
        room.floor_y
    } else {
        0.0
    };
    let key = floor_key(context, ramp.top_ref(&context.level.defaults));
    let tile = context.materials.tile_metres(key);
    let edge_key = wall_key(context, ramp.edge_ref(&context.level.defaults));
    let axis = ramp.axis();
    let y_at = |x, z| floor + ramp.offset_at(x, z);
    context.surfaces.ramp_parts(index, |part| {
        let area = part.area;
        let positions = |lo, hi| {
            let mut lines = axis_positions(lo, hi - lo, surface_cells(hi - lo));
            if let Some(last) = lines.last_mut() {
                *last = hi;
            }
            lines
        };
        let xs = positions(area.x0, area.x1);
        let zs = positions(area.z0, area.z1);
        scratch.clear();
        emit_surface_grid(
            scratch,
            &xs,
            &zs,
            SurfaceGrid {
                tint: context.materials.tint(key),
                y_at,
                ceiling: None,
                region: None,
            },
            |x, z| tiled_uv(x, z, tile),
            Some(context.contacts),
        );
        buckets.add_quads(key, scratch);

        for along in [axis, axis.perpendicular()] {
            let (span, (low, high)) = area.spans(along);
            let join = if along == axis {
                FlightJoin::Side {
                    backing: floor + ramp.low_offset(),
                    uv_top: floor + ramp.high_offset(),
                }
            } else {
                FlightJoin::Landing
            };
            for ((positive, at), edge) in [(false, low), (true, high)]
                .into_iter()
                .zip(part.edges(along.perpendicular()))
            {
                if edge {
                    let side = FlightEdge {
                        plane: FloorEdge { along, at, span },
                        positive,
                        floor,
                        key: edge_key,
                        join,
                    };
                    emit_flight_edge(context, buckets, scratch, side, |p| {
                        let (x, z) = side.plane.point(p);
                        y_at(x, z)
                    });
                }
            }
        }
    });
}

/// Long sides retain their authored stringer or wedge at a free edge.
/// A free landing is open. A foot retains its first riser.
#[derive(Clone, Copy)]
enum FlightJoin {
    Side { backing: f32, uv_top: f32 },
    Foot { base: f32 },
    Landing,
}

#[derive(Clone, Copy)]
struct FlightEdge {
    plane: FloorEdge,
    positive: bool,
    floor: f32,
    key: SurfaceKey,
    join: FlightJoin,
}

impl FlightEdge {
    const fn point(self, along: f32, y: f32) -> [f32; 3] {
        let (x, z) = self.plane.point(along);
        [x, y, z]
    }

    const fn normal(self) -> [f32; 3] {
        let sign = if self.positive { 1.0 } else { -1.0 };
        match self.plane.along {
            WallAxis::X => [0.0, 0.0, sign],
            WallAxis::Z => [sign, 0.0, 0.0],
        }
    }
}

/// Two linear edge heights over one interval with stable neighbour ownership.
#[derive(Clone, Copy)]
struct EdgeHeights {
    span: (f32, f32),
    top: (f32, f32),
    bottom: (f32, f32),
}

impl EdgeHeights {
    /// Clip at a crossing of the two slopes, retaining only the interval where
    /// this ramp stands above its neighbour. The adjoining ramp owns the face
    /// on the other interval, so the shared edge is never emitted twice.
    fn exposed(mut self) -> Option<Self> {
        let first = self.top.0 - self.bottom.0;
        let last = self.top.1 - self.bottom.1;
        if first <= 1e-4 && last <= 1e-4 {
            return None;
        }
        if first < 0.0 || last < 0.0 {
            let fraction = first / (first - last);
            let along = (self.span.1 - self.span.0).mul_add(fraction, self.span.0);
            let y = (self.top.1 - self.top.0).mul_add(fraction, self.top.0);
            if first < 0.0 {
                self.span.0 = along;
                self.top.0 = y;
                self.bottom.0 = y;
            } else {
                self.span.1 = along;
                self.top.1 = y;
                self.bottom.1 = y;
            }
        }
        Some(self)
    }
}

/// Resolve each interval from one neighbouring owner. Between two
/// flights only the higher side emits. A bare carrier delegates both
/// directions to the flight, including inward faces above a recess.
fn emit_flight_edge(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    side: FlightEdge,
    y_at: impl Fn(f32) -> f32,
) {
    context.surfaces.flight_edge_profiles(
        side.plane,
        side.positive,
        side.floor,
        |span, adjacent| {
            let top = (y_at(span.0), y_at(span.1));
            let (bottom, close_recess) = if let Some(neighbour) = adjacent {
                (neighbour.heights, !neighbour.flight)
            } else {
                let height = match side.join {
                    FlightJoin::Landing => return,
                    FlightJoin::Foot { base } => base,
                    FlightJoin::Side { backing, uv_top: _ } => backing,
                };
                ((height, height), false)
            };
            if matches!(side.join, FlightJoin::Landing)
                && (top.0 - bottom.0).abs() <= FLUSH_EPS_M
                && (top.1 - bottom.1).abs() <= FLUSH_EPS_M
            {
                return;
            }
            let profile = EdgeHeights { span, top, bottom };
            if let Some(exposed) = profile.exposed() {
                emit_flight_face(context, buckets, scratch, side, exposed);
            }
            if close_recess
                && let Some(exposed) = (EdgeHeights {
                    span,
                    top: bottom,
                    bottom: top,
                })
                .exposed()
            {
                emit_flight_face(
                    context,
                    buckets,
                    scratch,
                    FlightEdge {
                        positive: !side.positive,
                        ..side
                    },
                    exposed,
                );
            }
        },
    );
}

/// Emit one exposed segment, preserving the ramp's world texture frame and
/// vertical gradient. Collapsed upper/bottom pairs take the same bottom shade.
fn emit_flight_face(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    side: FlightEdge,
    profile: EdgeHeights,
) {
    let key = side.key;
    let tile = context.materials.tile_metres(key);
    let (uv_top, kind) = match side.join {
        FlightJoin::Side { uv_top, backing: _ } => (uv_top, PatchKind::Skirt),
        FlightJoin::Landing | FlightJoin::Foot { base: _ } => {
            (profile.top.0.max(profile.top.1), PatchKind::Wall)
        }
    };
    let mut points = [
        side.point(profile.span.0, profile.bottom.0),
        side.point(profile.span.1, profile.bottom.1),
        side.point(profile.span.1, profile.top.1),
        side.point(profile.span.0, profile.top.0),
    ];
    let mut top = [
        false,
        false,
        profile.top.1 - profile.bottom.1 > 1e-4,
        profile.top.0 - profile.bottom.0 > 1e-4,
    ];
    let mut uv = map_corners(points, |point| {
        let along = match side.plane.along {
            WallAxis::X => point[0],
            WallAxis::Z => point[2],
        };
        tiled_uv(along, uv_top - point[1], tile)
    });
    let normal = side.normal();
    orient(&mut points, &mut uv, &mut top, normal);
    emit_face(
        context,
        buckets,
        scratch,
        ArchitectureFace {
            points,
            uv,
            top,
            normal,
            vertical: true,
            up: false,
            key,
            kind,
        },
    );
}

/// A staircase retains the authored run, step heights and materials
/// even when only part of a tread survives a later placement.
fn emit_stair(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    index: usize,
    stair: &StairDef,
) {
    if !stair.width.is_finite()
        || !stair.depth.is_finite()
        || stair.width <= 0.0
        || stair.depth <= 0.0
        || stair.step_count() == 0
        || stair.rise() <= 0.0
    {
        return;
    }
    let Some((_, room)) = context.surfaces.stair_room(stair) else {
        return;
    };
    context.surfaces.stair_parts(index, |part| {
        emit_stair_part(context, buckets, scratch, stair, room.floor_y, part);
    });
}

fn emit_stair_part(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    stair: &StairDef,
    floor: f32,
    part: crate::engine::level::FlightPart,
) {
    let surface = stair.surface();
    let axis = surface.axis();
    let base = floor + stair.base_offset();
    let tread_key = floor_key(context, stair.top_ref(&context.level.defaults));
    let tile = context.materials.tile_metres(tread_key);
    let riser = wall_key(context, stair.riser_ref(&context.level.defaults));
    let side = wall_key(context, stair.side_ref(&context.level.defaults));
    let (run, across) = part.area.spans(axis);
    let [low, high] = part.edges(axis);
    for step in surface.treads_in(run) {
        let (start, end) = surface.tread_span(step);
        let span = (start.max(run.0), end.min(run.1));
        if span.0 >= span.1 {
            continue;
        }
        let y = floor + surface.tread_offset(step);
        for ((positive, at), edge) in [(false, across.0), (true, across.1)]
            .into_iter()
            .zip(part.edges(axis.perpendicular()))
        {
            if edge {
                let plane = FloorEdge {
                    along: axis,
                    at,
                    span,
                };
                let face = FlightEdge {
                    plane,
                    positive,
                    floor,
                    key: side,
                    join: FlightJoin::Side {
                        backing: base,
                        uv_top: y,
                    },
                };
                emit_flight_edge(context, buckets, scratch, face, |_| y);
            }
        }
        // A real cut can expose the front or back of a partial
        // tread. An internal subdivision still has just one nosing.
        for (positive, at, outer, nosing) in [
            (false, span.0, low && start <= run.0, start >= run.0),
            (true, span.1, high && end >= run.1, end <= run.1),
        ] {
            let front = positive == stair.reverse;
            let plane = FloorEdge {
                along: axis.perpendicular(),
                at,
                span: across,
            };
            let edge = FlightEdge {
                plane,
                positive,
                floor,
                key: if front { riser } else { side },
                join: if front {
                    FlightJoin::Foot { base }
                } else {
                    FlightJoin::Landing
                },
            };
            if outer {
                emit_flight_edge(context, buckets, scratch, edge, |_| y);
            } else if front && nosing && step > 0 {
                let previous = floor + surface.tread_offset(step.saturating_sub(1));
                emit_flight_face(
                    context,
                    buckets,
                    scratch,
                    edge,
                    EdgeHeights {
                        span: across,
                        top: (y, y),
                        bottom: (previous, previous),
                    },
                );
            }
        }
        emit_horizontal(
            context,
            buckets,
            scratch,
            tread_key,
            PatchKind::Floor,
            HorizontalRect {
                axis,
                span,
                across,
                y,
            },
            tile,
        );
    }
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
// Half walls, columns and archways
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

/// The resolved material keys of one arc wall or pillar.
#[derive(Clone, Copy)]
struct RoundKeys {
    /// The concave face of an arc wall (facing the circle's centre).
    inner: SurfaceKey,
    /// The convex face of an arc wall, or the body of a pillar.
    outer: SurfaceKey,
    /// The top cap.
    cap: SurfaceKey,
    /// The radial end faces of an arc wall (unused for a full ring).
    end: SurfaceKey,
}

/// Emit an arc wall with inner and outer faces, ring caps and end faces.
/// Share angular samples across seams and advance texture coordinates with
/// distance along the sweep.
#[expect(
    clippy::too_many_lines,
    reason = "one curved solid's full face set, kept in one place"
)] // one curved solid's full face set, kept in one place
fn emit_arc_wall(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &ArcWallDef,
) {
    if !piece.x.is_finite()
        || !piece.z.is_finite()
        || !piece.radius.is_finite()
        || !piece.thickness.is_finite()
        || !piece.start_degrees.is_finite()
        || !piece.sweep_degrees.is_finite()
    {
        return;
    }
    let inner_radius = piece.inner_radius();
    let outer_radius = piece.outer_radius();
    if piece.radius <= 0.0
        || piece.thickness <= 0.0
        || inner_radius <= 0.0
        || piece.sweep_degrees.abs() <= 1.0e-3
    {
        return;
    }
    let base = piece.base_y(context.surfaces);
    let keys = RoundKeys {
        inner: wall_key(context, piece.inner_ref(&context.level.defaults)),
        outer: wall_key(context, piece.outer_ref(&context.level.defaults)),
        cap: wall_key(context, piece.cap_ref(&context.level.defaults)),
        end: wall_key(context, piece.end_ref(&context.level.defaults)),
    };
    // Both sides keep one vertical datum along a graded wall.
    let mut datum = None;
    for [start, end] in piece.chords(context.surfaces) {
        let reference = *datum.get_or_insert(start.top);
        let a0 = piece
            .sweep_degrees
            .mul_add(start.fraction, piece.start_degrees);
        let a1 = piece
            .sweep_degrees
            .mul_add(end.fraction, piece.start_degrees);
        let arc0 = piece.sweep_degrees.to_radians() * start.fraction;
        let arc1 = piece.sweep_degrees.to_radians() * end.fraction;
        let (mx, mz) = (
            f32::midpoint(start.centre.0, end.centre.0),
            f32::midpoint(start.centre.1, end.centre.1),
        );
        let (top0, top1) = (start.top, end.top);
        let tile_outer = context.materials.tile_metres(keys.outer);
        let tile_inner = context.materials.tile_metres(keys.inner);

        // The convex outer face.
        let (p_out0, p_out1) = (start.outer, end.outer);
        let mut points = [
            [p_out0.0, base, p_out0.1],
            [p_out1.0, base, p_out1.1],
            [p_out1.0, top1, p_out1.1],
            [p_out0.0, top0, p_out0.1],
        ];
        let mut uv = [
            tiled_uv(-outer_radius * arc0, reference - base, tile_outer),
            tiled_uv(-outer_radius * arc1, reference - base, tile_outer),
            tiled_uv(-outer_radius * arc1, reference - top1, tile_outer),
            tiled_uv(-outer_radius * arc0, reference - top0, tile_outer),
        ];
        let mut top = [false, false, true, true];
        let normal = outer_normal(a0, a1);
        orient(&mut points, &mut uv, &mut top, normal);
        emit_smooth_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top,
                normal,
                vertical: true,
                up: false,
                key: keys.outer,
                kind: PatchKind::Wall,
            },
        );

        // The concave inner face.
        let (p_in0, p_in1) = (start.inner, end.inner);
        let mut inner_points = [
            [p_in0.0, base, p_in0.1],
            [p_in1.0, base, p_in1.1],
            [p_in1.0, top1, p_in1.1],
            [p_in0.0, top0, p_in0.1],
        ];
        let mut inner_uv = [
            tiled_uv(inner_radius * arc0, reference - base, tile_inner),
            tiled_uv(inner_radius * arc1, reference - base, tile_inner),
            tiled_uv(inner_radius * arc1, reference - top1, tile_inner),
            tiled_uv(inner_radius * arc0, reference - top0, tile_inner),
        ];
        let mut inner_top = [false, false, true, true];
        let inner_face_normal = inner_normal(a0, a1);
        orient(
            &mut inner_points,
            &mut inner_uv,
            &mut inner_top,
            inner_face_normal,
        );
        emit_smooth_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points: inner_points,
                uv: inner_uv,
                top: inner_top,
                normal: inner_face_normal,
                vertical: true,
                up: false,
                key: keys.inner,
                kind: PatchKind::Wall,
            },
        );

        let cap_tile = context.materials.tile_metres(keys.cap);
        context.surfaces.chord_cap([start, end], |clip| {
            let mut top_cap_points = [
                [p_in0.0, top0, p_in0.1],
                [p_in1.0, top1, p_in1.1],
                [p_out1.0, top1, p_out1.1],
                [p_out0.0, top0, p_out0.1],
            ];
            let mut top_cap_uv = top_cap_points.map(|point| tiled_uv(point[0], point[2], cap_tile));
            let mut top_cap_flags = [false; 4];
            orient(
                &mut top_cap_points,
                &mut top_cap_uv,
                &mut top_cap_flags,
                [0.0, 1.0, 0.0],
            );
            let cap = ArchitectureFace {
                points: top_cap_points,
                uv: top_cap_uv,
                top: top_cap_flags,
                normal: [0.0, 1.0, 0.0],
                vertical: false,
                up: true,
                key: keys.cap,
                kind: clip.map_or(PatchKind::Wall, PatchKind::ChordCap),
            };
            if top0.to_bits() == top1.to_bits() {
                emit_face(context, buckets, scratch, cap);
            } else {
                // A graded chord is tapered in plan. Clip the two planes
                // separately along the same diagonal as the physical roof.
                let [a, b, c, d] = cap.points;
                let [ua, ub, uc, ud] = cap.uv;
                for (vertices, texture) in [
                    ([a, b, c, c], [ua, ub, uc, uc]),
                    ([a, c, d, d], [ua, uc, ud, ud]),
                ] {
                    emit_face(
                        context,
                        buckets,
                        scratch,
                        ArchitectureFace {
                            points: vertices,
                            uv: texture,
                            ..cap
                        },
                    );
                }
            }
        });
        let floor = context.surfaces.floor_y_at(mx, mz).unwrap_or(base);
        if base > floor + 0.02 {
            let mut bottom_cap_points = [
                [p_in0.0, base, p_in0.1],
                [p_out0.0, base, p_out0.1],
                [p_out1.0, base, p_out1.1],
                [p_in1.0, base, p_in1.1],
            ];
            let mut bottom_cap_uv =
                bottom_cap_points.map(|point| tiled_uv(point[0], point[2], cap_tile));
            let mut bottom_cap_flags = [false; 4];
            orient(
                &mut bottom_cap_points,
                &mut bottom_cap_uv,
                &mut bottom_cap_flags,
                [0.0, -1.0, 0.0],
            );
            emit_face(
                context,
                buckets,
                scratch,
                ArchitectureFace {
                    points: bottom_cap_points,
                    uv: bottom_cap_uv,
                    top: bottom_cap_flags,
                    normal: [0.0, -1.0, 0.0],
                    vertical: false,
                    up: false,
                    key: keys.cap,
                    kind: PatchKind::Wall,
                },
            );
        }
    }

    // The two radial ends: real faces that close the slab, so the wall reads
    // as solid from either end. A full ring has none. The end plane's outward
    // normal is the run tangent with the sweep's own sign, so a negative
    // (counter-clockwise) sweep faces its ends out the same way a positive one
    // does.
    if !piece.is_full_ring() {
        let end_tile = context.materials.tile_metres(keys.end);
        let mut ends = piece.stations(context.surfaces);
        let (Some(start), Some(end)) = (ends.next(), ends.next_back()) else {
            return;
        };
        let sweep_sign = if piece.sweep_degrees < 0.0 { -1.0 } else { 1.0 };
        let tangent = |angle_degrees: f32| {
            let radians = angle_degrees.to_radians();
            [radians.cos(), 0.0, radians.sin()]
        };
        let start_tangent = tangent(piece.start_degrees);
        let end_tangent = tangent(piece.start_degrees + piece.sweep_degrees);
        let start_expected = [
            -sweep_sign * start_tangent[0],
            0.0,
            -sweep_sign * start_tangent[2],
        ];
        let end_expected = [
            sweep_sign * end_tangent[0],
            0.0,
            sweep_sign * end_tangent[2],
        ];
        for (station, expected, reversed) in
            [(start, start_expected, false), (end, end_expected, true)]
        {
            let inner = station.inner;
            let outer = station.outer;
            let top = station.top;
            let (low, high) = if reversed {
                (outer, inner)
            } else {
                (inner, outer)
            };
            let mut points = [
                [low.0, base, low.1],
                [high.0, base, high.1],
                [high.0, top, high.1],
                [low.0, top, low.1],
            ];
            let mut uv = [
                tiled_uv(0.0, top - base, end_tile),
                tiled_uv(outer_radius - inner_radius, top - base, end_tile),
                tiled_uv(outer_radius - inner_radius, 0.0, end_tile),
                tiled_uv(0.0, 0.0, end_tile),
            ];
            let mut top_flags = [false, false, true, true];
            orient(&mut points, &mut uv, &mut top_flags, expected);
            emit_face(
                context,
                buckets,
                scratch,
                ArchitectureFace {
                    points,
                    uv,
                    top: top_flags,
                    normal: expected,
                    vertical: true,
                    up: false,
                    key: keys.end,
                    kind: PatchKind::Wall,
                },
            );
        }
    }
}

/// Outward radial normal of one arc segment, in world space.
fn outer_normal(a0: f32, a1: f32) -> [f32; 3] {
    let mid = f32::midpoint(a0, a1).to_radians();
    [mid.sin(), 0.0, -mid.cos()]
}

/// Inward radial normal of one arc segment, in world space.
fn inner_normal(a0: f32, a1: f32) -> [f32; 3] {
    let outward = outer_normal(a0, a1);
    [-outward[0], 0.0, -outward[2]]
}

/// Emits one data-authored circular pillar: its smooth segmented body, its top
/// cap and (when it stands clear of the floor) its bottom cap.
///
/// The body's ring positions are resolved once per segment vertex and reused by
/// the two segments that meet there, and its faces are emitted as smooth faces,
/// so the frame pass resolves one continuous radial normal around the
/// circumference instead of a flat normal per facet. The caps stay flat-shaded.
#[expect(
    clippy::too_many_lines,
    reason = "one solid's body and its two caps, kept in one place"
)] // one solid's body and its two caps, kept in one place
fn emit_pillar(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &PillarDef,
) {
    if !piece.x.is_finite() || !piece.z.is_finite() || !piece.radius.is_finite() {
        return;
    }
    if piece.radius <= 0.0 {
        return;
    }
    let segments = piece.resolved_segments();
    let base = piece.base_y(context.surfaces);
    let top = piece.top_y(context.surfaces);
    if top <= base + 1.0e-3 {
        return;
    }
    let body_key = wall_key(context, piece.material_ref(&context.level.defaults));
    let cap_key = wall_key(context, piece.cap_ref(&context.level.defaults));
    let tile = context.materials.tile_metres(body_key);
    let cap_tile = context.materials.tile_metres(cap_key);
    let count = f32::from(u16::try_from(segments).unwrap_or(u16::MAX));
    // Share positions across segment boundaries. Coincident vertices can
    // carry distinct texture coordinates and a continuous radial normal.
    let ring: Vec<(f32, f32)> = (0..segments)
        .map(|index| {
            let index_f = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
            round_point(piece.x, piece.z, piece.radius, 360.0 * (index_f / count))
        })
        .collect();
    let ring_len = ring.len().max(1);
    for index in 0..segments {
        let index_f = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
        let fraction0 = index_f / count;
        let fraction1 = if index.saturating_add(1) >= segments {
            1.0
        } else {
            (index_f + 1.0) / count
        };
        let a0 = 360.0 * fraction0;
        let a1 = 360.0 * fraction1;
        let arc0 = fraction0 * std::f32::consts::TAU;
        let arc1 = fraction1 * std::f32::consts::TAU;
        // The last segment closes on the ring's first position, so the seam
        // carries the exact same point on both sides while its tile UV still
        // ends at the full circumference.
        let next = {
            let candidate = usize::try_from(index).unwrap_or(0).saturating_add(1);
            if candidate >= ring_len {
                candidate.saturating_sub(ring_len)
            } else {
                candidate
            }
        };
        let p0 = ring
            .get(usize::try_from(index).unwrap_or(0))
            .copied()
            .unwrap_or((piece.x, piece.z));
        let p1 = ring.get(next).copied().unwrap_or(p0);
        let mut points = [
            [p0.0, base, p0.1],
            [p1.0, base, p1.1],
            [p1.0, top, p1.1],
            [p0.0, top, p0.1],
        ];
        let mut uv = [
            tiled_uv(-piece.radius * arc0, top - base, tile),
            tiled_uv(-piece.radius * arc1, top - base, tile),
            tiled_uv(-piece.radius * arc1, 0.0, tile),
            tiled_uv(-piece.radius * arc0, 0.0, tile),
        ];
        let mut top_flags = [false, false, true, true];
        let normal = pillar_normal(a0, a1);
        orient(&mut points, &mut uv, &mut top_flags, normal);
        emit_smooth_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top: top_flags,
                normal,
                vertical: true,
                up: false,
                key: body_key,
                kind: PatchKind::Wall,
            },
        );
    }

    // The caps: a fan of triangles from the centre to each rim edge. The top
    // cap is skipped only when an unheighted pillar meets its ceiling exactly.
    // A cap flush with the ceiling is skipped even when the height was
    // authored as the ceiling height: an exact plane match would fight the
    // ceiling surface (the square-column rule).
    let ceiling = context.surfaces.ceiling_y_at(piece.x, piece.z);
    if (top - ceiling).abs() > 1.0e-4 {
        for index in 0..segments {
            let index_f = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
            let fraction0 = index_f / count;
            let fraction1 = if index.saturating_add(1) >= segments {
                1.0
            } else {
                (index_f + 1.0) / count
            };
            let p0 = round_point(piece.x, piece.z, piece.radius, 360.0 * fraction0);
            let p1 = round_point(piece.x, piece.z, piece.radius, 360.0 * fraction1);
            let mut points = [
                [piece.x, top, piece.z],
                [piece.x, top, piece.z],
                [p1.0, top, p1.1],
                [p0.0, top, p0.1],
            ];
            let mut uv = points.map(|point| tiled_uv(point[0], point[2], cap_tile));
            let mut top_flags = [false; 4];
            orient(&mut points, &mut uv, &mut top_flags, [0.0, 1.0, 0.0]);
            emit_face(
                context,
                buckets,
                scratch,
                ArchitectureFace {
                    points,
                    uv,
                    top: top_flags,
                    normal: [0.0, 1.0, 0.0],
                    vertical: false,
                    up: true,
                    key: cap_key,
                    kind: PatchKind::Wall,
                },
            );
        }
    }
    let floor = context
        .surfaces
        .floor_y_at(piece.x, piece.z)
        .unwrap_or(base);
    if base > floor + 0.02 {
        for index in 0..segments {
            let index_f = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
            let fraction0 = index_f / count;
            let fraction1 = if index.saturating_add(1) >= segments {
                1.0
            } else {
                (index_f + 1.0) / count
            };
            let p0 = round_point(piece.x, piece.z, piece.radius, 360.0 * fraction0);
            let p1 = round_point(piece.x, piece.z, piece.radius, 360.0 * fraction1);
            let mut points = [
                [piece.x, base, piece.z],
                [p0.0, base, p0.1],
                [p1.0, base, p1.1],
                [piece.x, base, piece.z],
            ];
            let mut uv = points.map(|point| tiled_uv(point[0], point[2], cap_tile));
            let mut top_flags = [false; 4];
            orient(&mut points, &mut uv, &mut top_flags, [0.0, -1.0, 0.0]);
            emit_face(
                context,
                buckets,
                scratch,
                ArchitectureFace {
                    points,
                    uv,
                    top: top_flags,
                    normal: [0.0, -1.0, 0.0],
                    vertical: false,
                    up: false,
                    key: cap_key,
                    kind: PatchKind::Wall,
                },
            );
        }
    }
}

/// Outward radial normal of one pillar segment, in world space.
fn pillar_normal(a0: f32, a1: f32) -> [f32; 3] {
    let mid = f32::midpoint(a0, a1).to_radians();
    [mid.sin(), 0.0, -mid.cos()]
}

/// The resolved frame of one archway, shared by its sub-emitters.
struct ArchwayFrame {
    axis: WallAxis,
    /// World coordinate of the block's run origin (its minimum corner along the
    /// length axis).
    origin: f32,
    /// The block's two across planes.
    t0: f32,
    t1: f32,
    base: f32,
    top: f32,
    /// World Y of the springing line: where the arch leaves the piers.
    spring: f32,
    length: f32,
    open_start: f32,
    open_end: f32,
    key: SurfaceKey,
    reveal_key: SurfaceKey,
    tile: f32,
    reveal_tile: f32,
}

impl ArchwayFrame {
    /// World point at (run offset, height, across offset).
    fn world(&self, along: f32, y: f32, across: f32) -> [f32; 3] {
        match self.axis {
            WallAxis::X => [self.origin + along, y, across],
            WallAxis::Z => [across, y, self.origin + along],
        }
    }

    /// World Y of the arch curve at run offset `along`.
    fn arch_y(&self, piece: &ArchwayDef, along: f32) -> f32 {
        self.base + piece.arch_height_at(along)
    }
}

/// Emits one archway: its two faces, the arched soffit, the jamb reveals and
/// the block's own ends and top cap.
fn emit_archway(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &ArchwayDef,
) {
    let (x0, x1, z0, z1) = piece.bounds();
    if !piece.width.is_finite()
        || !piece.depth.is_finite()
        || !piece.height.is_finite()
        || piece.width <= 0.0
        || piece.depth <= 0.0
        || piece.height <= 0.0
    {
        return;
    }
    let base = piece.base_y(context.surfaces);
    let axis = piece.axis();
    let length = piece.length();
    if !length.is_finite() || length <= 0.0 {
        return;
    }
    let (open_start, open_end) = piece.opening_span();
    let key = wall_key(context, piece.material_ref(&context.level.defaults));
    let reveal_key = wall_key(context, piece.reveal_ref(&context.level.defaults));
    let frame = ArchwayFrame {
        axis,
        origin: if axis == WallAxis::X { x0 } else { z0 },
        t0: if axis == WallAxis::X { z0 } else { x0 },
        t1: if axis == WallAxis::X { z1 } else { x1 },
        base,
        top: base + piece.height,
        spring: base + piece.spring_height(),
        length,
        open_start,
        open_end,
        key,
        reveal_key,
        tile: context.materials.tile_metres(key),
        reveal_tile: context.materials.tile_metres(reveal_key),
    };
    emit_archway_faces(context, buckets, scratch, piece, &frame);
    emit_archway_soffit(context, buckets, scratch, piece, &frame);
    emit_archway_reveals(context, buckets, scratch, &frame);
    context.surfaces.archway_cap(piece, frame.top, |area| {
        let (span, across) = area.spans(frame.axis);
        emit_horizontal(
            context,
            buckets,
            scratch,
            frame.key,
            PatchKind::Wall,
            HorizontalRect {
                axis: frame.axis,
                span,
                across,
                y: frame.top,
            },
            frame.tile,
        );
    });
}

/// The archway's two faces: its piers and the spandrel above the arch.
fn emit_archway_faces(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &ArchwayDef,
    frame: &ArchwayFrame,
) {
    let segments = crate::engine::level::ARCHWAY_SEGMENTS;
    for (across, expected) in [(frame.t0, -1.0f32), (frame.t1, 1.0f32)] {
        let normal = match frame.axis {
            WallAxis::X => [0.0, 0.0, expected],
            WallAxis::Z => [expected, 0.0, 0.0],
        };
        // Piers: rectangles either side of the opening, full height.
        for (start, end) in [(0.0, frame.open_start), (frame.open_end, frame.length)] {
            if end - start <= 1e-4 {
                continue;
            }
            let mut points = [
                frame.world(start, frame.base, across),
                frame.world(end, frame.base, across),
                frame.world(end, frame.top, across),
                frame.world(start, frame.top, across),
            ];
            let mut top_flags = [false, false, true, true];
            let mut uv: [[f32; 2]; 4] = map_corners(points, |point| {
                let along = world_along(frame.axis, point, frame.origin);
                tiled_uv(along, frame.top - point[1], frame.tile)
            });
            orient(&mut points, &mut uv, &mut top_flags, normal);
            emit_face(
                context,
                buckets,
                scratch,
                ArchitectureFace {
                    points,
                    uv,
                    top: top_flags,
                    normal,
                    vertical: true,
                    up: false,
                    key: frame.key,
                    kind: PatchKind::Wall,
                },
            );
        }
        // The spandrel above the arch, one quad per flat segment.
        for segment in 0..segments {
            let a0 = flat_segment_offset(frame.open_start, frame.open_end, segments, segment);
            let a1 = flat_segment_offset(
                frame.open_start,
                frame.open_end,
                segments,
                segment.saturating_add(1),
            );
            let y0 = frame.arch_y(piece, a0);
            let y1 = frame.arch_y(piece, a1);
            let mut points = [
                frame.world(a0, frame.top, across),
                frame.world(a1, frame.top, across),
                frame.world(a1, y1, across),
                frame.world(a0, y0, across),
            ];
            let mut top_flags = [true, true, false, false];
            let mut uv: [[f32; 2]; 4] = map_corners(points, |point| {
                let along = world_along(frame.axis, point, frame.origin);
                tiled_uv(along, frame.top - point[1], frame.tile)
            });
            orient(&mut points, &mut uv, &mut top_flags, normal);
            emit_face(
                context,
                buckets,
                scratch,
                ArchitectureFace {
                    points,
                    uv,
                    top: top_flags,
                    normal,
                    vertical: true,
                    up: false,
                    key: frame.key,
                    kind: PatchKind::Wall,
                },
            );
        }
    }
}

/// The arch's soffit: one quad per flat segment, spanning the wall thickness.
fn emit_archway_soffit(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    piece: &ArchwayDef,
    frame: &ArchwayFrame,
) {
    let segments = crate::engine::level::ARCHWAY_SEGMENTS;
    for segment in 0..segments {
        let a0 = flat_segment_offset(frame.open_start, frame.open_end, segments, segment);
        let a1 = flat_segment_offset(
            frame.open_start,
            frame.open_end,
            segments,
            segment.saturating_add(1),
        );
        let y0 = frame.arch_y(piece, a0);
        let y1 = frame.arch_y(piece, a1);
        let mut points = [
            frame.world(a0, y0, frame.t0),
            frame.world(a1, y1, frame.t0),
            frame.world(a1, y1, frame.t1),
            frame.world(a0, y0, frame.t1),
        ];
        let normal = [0.0, -1.0, 0.0];
        // A segment with no rise is the flat lintel's underside: a horizontal
        // face looking down, which takes the same flat `FACE_DOWN_MULT` shade as
        // a box's bottom cap. Only a segment that actually climbs keeps the
        // vertical wall-style gradient of the curved intrados.
        let horizontal = (y1 - y0).abs() <= FLAT_SOFFIT_EPS_M;
        let mut top_flags = [false, false, true, true];
        let mut uv: [[f32; 2]; 4] = map_corners(points, |point| {
            let along = world_along(frame.axis, point, frame.origin);
            let across = world_across(frame.axis, point);
            tiled_uv(along, across, frame.reveal_tile)
        });
        orient(&mut points, &mut uv, &mut top_flags, normal);
        emit_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top: if horizontal { [false; 4] } else { top_flags },
                normal,
                vertical: !horizontal,
                up: false,
                key: frame.reveal_key,
                kind: PatchKind::Wall,
            },
        );
    }
}

/// The archway's jamb reveals and its two block ends.
fn emit_archway_reveals(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    frame: &ArchwayFrame,
) {
    // Jamb reveals: the vertical faces inside the opening, up to the springing
    // line where the arch leaves the piers.
    let jamb_top = frame.spring.min(frame.top);
    for (along, expected) in [(frame.open_start, 1.0f32), (frame.open_end, -1.0f32)] {
        let normal = match frame.axis {
            WallAxis::X => [expected, 0.0, 0.0],
            WallAxis::Z => [0.0, 0.0, expected],
        };
        let mut points = [
            frame.world(along, frame.base, frame.t0),
            frame.world(along, frame.base, frame.t1),
            frame.world(along, jamb_top, frame.t1),
            frame.world(along, jamb_top, frame.t0),
        ];
        let mut top_flags = [false, false, true, true];
        let mut uv: [[f32; 2]; 4] = map_corners(points, |point| {
            let across = world_across(frame.axis, point);
            tiled_uv(across, jamb_top - point[1], frame.reveal_tile)
        });
        orient(&mut points, &mut uv, &mut top_flags, normal);
        emit_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top: top_flags,
                normal,
                vertical: true,
                up: false,
                key: frame.reveal_key,
                kind: PatchKind::Wall,
            },
        );
    }

    // The block's own ends.
    for (along, expected) in [(0.0f32, -1.0f32), (frame.length, 1.0f32)] {
        let normal = match frame.axis {
            WallAxis::X => [expected, 0.0, 0.0],
            WallAxis::Z => [0.0, 0.0, expected],
        };
        let mut points = [
            frame.world(along, frame.base, frame.t0),
            frame.world(along, frame.base, frame.t1),
            frame.world(along, frame.top, frame.t1),
            frame.world(along, frame.top, frame.t0),
        ];
        let mut top_flags = [false, false, true, true];
        let mut uv: [[f32; 2]; 4] = map_corners(points, |point| {
            let across = world_across(frame.axis, point);
            tiled_uv(across, frame.top - point[1], frame.tile)
        });
        orient(&mut points, &mut uv, &mut top_flags, normal);
        emit_face(
            context,
            buckets,
            scratch,
            ArchitectureFace {
                points,
                uv,
                top: top_flags,
                normal,
                vertical: true,
                up: false,
                key: frame.key,
                kind: PatchKind::Wall,
            },
        );
    }
}

/// The world run coordinate of a point on an axis-aligned piece.
fn world_along(axis: WallAxis, point: [f32; 3], origin: f32) -> f32 {
    match axis {
        WallAxis::X => point[0] - origin,
        WallAxis::Z => point[2] - origin,
    }
}

/// The world across coordinate of a point on an axis-aligned piece.
const fn world_across(axis: WallAxis, point: [f32; 3]) -> f32 {
    match axis {
        WallAxis::X => point[2],
        WallAxis::Z => point[0],
    }
}

/// Run offset of flat arch segment `index`'s start, `index` in
/// `0..=segments`.
fn flat_segment_offset(open_start: f32, open_end: f32, segments: u32, index: u32) -> f32 {
    if segments == 0 {
        return open_start;
    }
    let fraction = u32_to_f32(index.min(segments)) / u32_to_f32(segments);
    (open_end - open_start).mul_add(fraction, open_start)
}

// ---------------------------------------------------------------------------
// Guardrails, thresholds and baseboards
// ---------------------------------------------------------------------------

/// A local frame for a rotated trim run: `along` runs from the piece's anchor
/// point and `across` perpendicular to it, both in the world's XZ plane.
///
/// The yaw convention matches decals and floor rotation: `rotation_degrees: 0`
/// runs east (+X), 90 north (-Z), 180 west and 270 south. Expressing every face
/// in this frame keeps the rotated pieces' corner order and UVs readable while
/// the world points are computed in one place.
struct RunFrame {
    origin: (f32, f32),
    along: (f32, f32),
    across: (f32, f32),
}

impl RunFrame {
    fn new(origin: (f32, f32), rotation_degrees: f32) -> Self {
        let radians = rotation_degrees.to_radians();
        Self {
            origin,
            along: (radians.cos(), -radians.sin()),
            across: (radians.sin(), radians.cos()),
        }
    }

    /// World point at run distance `along`, across offset `across` and height
    /// `y`.
    const fn point(&self, along: f32, across: f32, y: f32) -> [f32; 3] {
        [
            self.along
                .0
                .mul_add(along, self.across.0.mul_add(across, self.origin.0)),
            y,
            self.along
                .1
                .mul_add(along, self.across.1.mul_add(across, self.origin.1)),
        ]
    }

    /// World direction of a face normal expressed in the run's own frame.
    fn normal(&self, along: f32, across: f32) -> [f32; 3] {
        [
            self.along.0.mul_add(along, self.across.0 * across),
            0.0,
            self.along.1.mul_add(along, self.across.1 * across),
        ]
    }
}

/// Emits one face of a rotated trim piece from local `(along, across, y)`
/// corners, with UVs supplied in the same corner order.
#[expect(clippy::too_many_arguments, reason = "one face's frame and material")] // one face's frame and material
fn emit_local_face(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    key: SurfaceKey,
    kind: PatchKind,
    frame: &RunFrame,
    locals: [[f32; 3]; 4],
    mut uv: [[f32; 2]; 4],
    expected_normal: [f32; 3],
    vertical: bool,
    up: bool,
) {
    let mut points: [[f32; 3]; 4] = locals.map(|[along, across, y]| frame.point(along, across, y));
    let mut top_flags = [false, false, true, true];
    orient(&mut points, &mut uv, &mut top_flags, expected_normal);
    emit_face(
        context,
        buckets,
        scratch,
        ArchitectureFace {
            points,
            uv,
            top: top_flags,
            normal: expected_normal,
            vertical,
            up,
            key,
            kind,
        },
    );
}

/// Emits one guardrail: its two metal or wood members, posts, and optional glass.
fn emit_guardrail(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    rail: &GuardrailDef,
    geometry: &RailGeometry,
) {
    let frame = RunFrame::new((rail.x, rail.z), rail.rotation_degrees);
    let key = wall_key(context, rail.material_ref(&context.level.defaults));
    let post_key = wall_key(context, rail.post_ref(&context.level.defaults));
    let tile = context.materials.tile_metres(key);
    let post_tile = context.materials.tile_metres(post_key);
    for band in geometry.bands() {
        emit_rail_run(context, buckets, scratch, key, tile, &frame, &band);
    }
    if let Some((id, pane)) = rail.glass.as_deref().zip(geometry.glazing()) {
        let pane_key = wall_key(context, MaterialRef::id(id));
        let length = pane.length();
        let pane_tile = context.materials.tile_metres(pane_key);
        let locals = [
            pane.corner(0.0, 0.0, false),
            pane.corner(length, 0.0, false),
            pane.corner(length, 0.0, true),
            pane.corner(0.0, 0.0, true),
        ];
        let uv = locals.map(|[along, _, y]| tiled_uv(along, y, pane_tile));
        // One double-sided sheet, just like a window pane. Do not emit a
        // second reverse-winding face: it would double the alpha coverage.
        emit_local_face(
            context,
            buckets,
            scratch,
            pane_key,
            PatchKind::Wall,
            &frame,
            locals,
            uv,
            frame.normal(0.0, 1.0),
            true,
            false,
        );
    }
    let post_half = crate::engine::level::GUARDRAIL_POST_SIZE_M * 0.5;
    for (at, bottom, top) in geometry.posts() {
        emit_post(
            context, buckets, scratch, post_key, post_tile, &frame, at, bottom, top, post_half,
        );
    }
}

/// Emits one rail of a guardrail run: its top, its two sides and its two ends.
fn emit_rail_run(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    key: SurfaceKey,
    tile: f32,
    frame: &RunFrame,
    band: &RailBand<'_>,
) {
    let run = band.length();
    let half_width = crate::engine::level::GUARDRAIL_RAIL_WIDTH_M * 0.5;
    let top_at = |along: f32| band.top_at(along);
    let bottom_at = |along: f32| top_at(along) - band.thickness;
    if top_at(0.0) - bottom_at(0.0) <= 1e-4 && top_at(run) - bottom_at(run) <= 1e-4 {
        return;
    }
    // The rail's faces follow the run's true 3D length, not its plan length:
    // on a stair handrail the sloped face is ~20% longer than its footprint,
    // and stretching one wood texture along it is exactly the UV sheen the
    // handrail repair removes.
    let slope = if run > 1.0e-6 {
        (top_at(run) - top_at(0.0)) / run
    } else {
        0.0
    };
    let run_scale = slope.mul_add(slope, 1.0).sqrt();
    let local = |at, across, upper| band.corner(at, across, upper);
    // The top face's own normal, tilted by the run's slope; a level rail gets
    // exactly `[0, 1, 0]` back.
    let top_normal = {
        let origin = frame.point(0.0, 0.0, top_at(0.0));
        let along_vec = sub3(frame.point(run, 0.0, top_at(run)), origin);
        let across_vec = sub3(frame.point(0.0, 1.0, top_at(0.0)), origin);
        normalized3(cross(across_vec, along_vec))
    };
    // The top face: along the run, across the rail's width.
    let top_locals = [
        local(0.0, -half_width, true),
        local(run, -half_width, true),
        local(run, half_width, true),
        local(0.0, half_width, true),
    ];
    let top_uv = top_locals.map(|[along, across, _]| tiled_uv(along * run_scale, across, tile));
    emit_local_face(
        context,
        buckets,
        scratch,
        key,
        PatchKind::Wall,
        frame,
        top_locals,
        top_uv,
        top_normal,
        false,
        true,
    );

    // The two sides and the two ends.
    for side in [-1.0f32, 1.0] {
        let locals = [
            local(0.0, side * half_width, false),
            local(run, side * half_width, false),
            local(run, side * half_width, true),
            local(0.0, side * half_width, true),
        ];
        let uv = locals.map(|[along, _, y]| tiled_uv(along * run_scale, top_at(along) - y, tile));
        emit_local_face(
            context,
            buckets,
            scratch,
            key,
            PatchKind::Wall,
            frame,
            locals,
            uv,
            frame.normal(0.0, side),
            true,
            false,
        );
    }
    for (at, sign) in [(0.0f32, -1.0f32), (run, 1.0f32)] {
        let (capped, coefficient) = band.end(at);
        if !capped {
            continue;
        }
        let top = top_at(at);
        let locals = [
            local(at, -half_width, false),
            local(at, half_width, false),
            local(at, half_width, true),
            local(at, -half_width, true),
        ];
        let uv = locals.map(|[_, across, y]| tiled_uv(across, top - y, tile));
        emit_local_face(
            context,
            buckets,
            scratch,
            key,
            PatchKind::Wall,
            frame,
            locals,
            uv,
            normalized3(frame.normal(sign, -sign * coefficient)),
            true,
            false,
        );
    }
}

/// Emits one square guardrail post between two heights.
#[expect(clippy::too_many_arguments, reason = "one post's frame and material")] // one post's frame and material
fn emit_post(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    key: SurfaceKey,
    tile: f32,
    frame: &RunFrame,
    at: f32,
    bottom: f32,
    top: f32,
    half: f32,
) {
    if top - bottom <= 1e-3 {
        return;
    }
    // The face's own local sense decides the UV axis, never the world normal:
    // a rail rotated 90 degrees has a world normal whose X component is zero,
    // and choosing the UV axis from that collapsed the face onto a single texel
    // column. `along_facing` is true for the two faces whose normal runs along
    // the rail, whose horizontal spread is the `across` axis.
    let faces: [([[f32; 3]; 4], [f32; 3], bool); 4] = [
        (
            [
                [at + half, -half, bottom],
                [at + half, half, bottom],
                [at + half, half, top],
                [at + half, -half, top],
            ],
            frame.normal(1.0, 0.0),
            true,
        ),
        (
            [
                [at - half, half, bottom],
                [at - half, -half, bottom],
                [at - half, -half, top],
                [at - half, half, top],
            ],
            frame.normal(-1.0, 0.0),
            true,
        ),
        (
            [
                [at - half, half, bottom],
                [at + half, half, bottom],
                [at + half, half, top],
                [at - half, half, top],
            ],
            frame.normal(0.0, 1.0),
            false,
        ),
        (
            [
                [at + half, -half, bottom],
                [at - half, -half, bottom],
                [at - half, -half, top],
                [at + half, -half, top],
            ],
            frame.normal(0.0, -1.0),
            false,
        ),
    ];
    for (locals, normal, along_facing) in faces {
        let uv = locals.map(|[along, across, y]| {
            let horizontal = if along_facing { across } else { along };
            tiled_uv(horizontal, top - y, tile)
        });
        emit_local_face(
            context,
            buckets,
            scratch,
            key,
            PatchKind::Wall,
            frame,
            locals,
            uv,
            normal,
            true,
            false,
        );
    }
}

/// Emits one threshold strip: a raised, collision-free floor transition.
fn emit_threshold(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    strip: &ThresholdDef,
) {
    if !strip.length.is_finite()
        || strip.length <= 0.0
        || !strip.x.is_finite()
        || !strip.z.is_finite()
        || !strip.rotation_degrees.is_finite()
    {
        return;
    }
    // An authored `y` is absolute; otherwise the strip sits on the walkable
    // floor under its centre.
    let base = if strip.y.is_some() {
        strip.base_y(context.surfaces)
    } else {
        context
            .surfaces
            .floor_y_at(strip.x, strip.z)
            .unwrap_or_else(|| strip.base_y(context.surfaces))
    };
    // A strip is trim, not a floor: it batches as a wall-kind surface so its
    // vertical faces never join the floor batch, while its material (and the
    // level's floor default when it authors none) still decides its look.
    let key = wall_key(context, strip.material_ref(&context.level.defaults));
    let tile = context.materials.tile_metres(key);
    let frame = RunFrame::new((strip.x, strip.z), strip.rotation_degrees);
    let top = base + strip.height();
    let half_length = strip.length * 0.5;
    let half_thickness = strip.thickness() * 0.5;

    // The top face carries the transition profile across the doorway.
    let top_locals = [
        [-half_length, -half_thickness, top],
        [half_length, -half_thickness, top],
        [half_length, half_thickness, top],
        [-half_length, half_thickness, top],
    ];
    let top_uv = top_locals.map(|[along, across, _]| tiled_uv(along, across, tile));
    emit_local_face(
        context,
        buckets,
        scratch,
        key,
        PatchKind::Wall,
        &frame,
        top_locals,
        top_uv,
        [0.0, 1.0, 0.0],
        false,
        true,
    );

    // The two long sides and the two ends; the underside is buried in the
    // floor the strip sits on.
    for side in [-1.0f32, 1.0] {
        let locals = [
            [-half_length, side * half_thickness, base],
            [half_length, side * half_thickness, base],
            [half_length, side * half_thickness, top],
            [-half_length, side * half_thickness, top],
        ];
        let uv = locals.map(|[along, _, y]| tiled_uv(along, top - y, tile));
        emit_local_face(
            context,
            buckets,
            scratch,
            key,
            PatchKind::Wall,
            &frame,
            locals,
            uv,
            frame.normal(0.0, side),
            true,
            false,
        );
    }
    for (at, sign) in [(-half_length, -1.0f32), (half_length, 1.0f32)] {
        let locals = [
            [at, -half_thickness, base],
            [at, half_thickness, base],
            [at, half_thickness, top],
            [at, -half_thickness, top],
        ];
        let uv = locals.map(|[_, across, y]| tiled_uv(across, top - y, tile));
        emit_local_face(
            context,
            buckets,
            scratch,
            key,
            PatchKind::Wall,
            &frame,
            locals,
            uv,
            frame.normal(sign, 0.0),
            true,
            false,
        );
    }
}

/// True when a baseboard run's end face butts flush against a perpendicular
/// wall's face, so the wall itself closes the end and the end face must not be
/// drawn.
///
/// The end plane is perpendicular to the run. A wall whose *length face* lies
/// on that plane (its thickness plane for the perpendicular axis), whose
/// length span covers the board's thickness at the end, and whose solid covers
/// the board's height there, has its own face exactly where the end face would
/// go; skipping the end face is what keeps the two off the same plane.
fn baseboard_end_flush_with_wall(
    context: &EmitContext<'_, '_>,
    board: &BaseboardDef,
    base: f32,
    start: bool,
) -> bool {
    let (px, pz) = if start {
        (board.x, board.z)
    } else {
        board.point_at(1.0, 0.0)
    };
    if !px.is_finite() || !pz.is_finite() {
        return false;
    }
    let top = base + board.height();
    if top <= base {
        return false;
    }
    let (dx, dz) = board.direction();
    if dx.abs() > 1.0e-5 && dz.abs() > 1.0e-5 {
        // An oblique run never has an axis-aligned end plane. The ordinary
        // contact clipper removes just the part inside an adjacent wall.
        return false;
    }
    let (ax, az) = board.across();
    let thickness = board.thickness();
    let run_along_x = dx.abs() >= 0.5;
    // The end face's cross-section spans the board's thickness across the run.
    let cross = if run_along_x { az } else { ax };
    for wall in &context.level.walls {
        let (min_x, max_x) = (
            wall.x.min(wall.x + wall.width),
            wall.x.max(wall.x + wall.width),
        );
        let (min_z, max_z) = (
            wall.z.min(wall.z + wall.depth),
            wall.z.max(wall.z + wall.depth),
        );
        let (t0, t1) = match wall.axis() {
            WallAxis::X => (min_z, max_z),
            WallAxis::Z => (min_x, max_x),
        };
        // The end plane is x = px for an X-run, z = pz for a Z-run; only a
        // perpendicular wall owns a length face on it.
        let (span_low, span_high, end_point) = if run_along_x {
            if wall.axis() != WallAxis::Z {
                continue;
            }
            if (px - t0).abs() > 0.01 && (px - t1).abs() > 0.01 {
                continue;
            }
            let (_, origin_z) = wall.length_origin();
            (origin_z, origin_z + wall.length(), pz)
        } else {
            if wall.axis() != WallAxis::X {
                continue;
            }
            if (pz - t0).abs() > 0.01 && (pz - t1).abs() > 0.01 {
                continue;
            }
            let (origin_x, _) = wall.length_origin();
            (origin_x, origin_x + wall.length(), px)
        };
        let cross_low = end_point.min(cross.mul_add(thickness, end_point));
        let cross_high = end_point.max(cross.mul_add(thickness, end_point));
        if cross_low < span_low - 0.01 || cross_high > span_high + 0.01 {
            continue;
        }
        let covered = context
            .surfaces
            .wall_solid_slices(wall)
            .iter()
            .any(|slice| {
                slice.start <= end_point - span_low + 0.01
                    && slice.end >= end_point - span_low - 0.01
                    && slice.bottom <= base + 0.01
                    && slice.top >= top - 0.01
            });
        if covered {
            return true;
        }
    }
    false
}

/// One half-plane in a baseboard run's local `(along, across)` frame.
///
/// The run keeps the side where `along * n_along + across * n_across >= offset`.
/// A joint with an earlier run subtracts that run's cap rectangle, which is the
/// intersection of four of these planes.
#[derive(Clone, Copy, Debug)]
struct BaseboardPlane {
    n_along: f32,
    n_across: f32,
    offset: f32,
}

impl BaseboardPlane {
    /// The signed side value of a local point; non-negative is inside.
    fn value(&self, along: f32, across: f32) -> f32 {
        along.mul_add(self.n_along, across * self.n_across) - self.offset
    }
}

/// One earlier run's cap rectangle expressed in `board`'s local frame.
///
/// The four planes bound the rectangle (`along` along the other run, `across`
/// across it, each `>= 0` inward).
fn other_cap_planes(other: &BaseboardDef, board: &BaseboardDef) -> [BaseboardPlane; 4] {
    let (dx, dz) = board.direction();
    let (ax, az) = board.across();
    let (odx, odz) = other.direction();
    let (oax, oaz) = other.across();
    let run = other.length;
    let thickness = other.thickness();
    // A world plane through `corner` with inward normal `n` becomes
    // `a*along + b*across >= c` with `a = dir.n`, `b = across.n` and
    // `c = (corner - board.origin).n`.
    let plane = |n: (f32, f32), corner: (f32, f32)| BaseboardPlane {
        n_along: n.0.mul_add(dx, n.1 * dz),
        n_across: n.0.mul_add(ax, n.1 * az),
        offset: n.0.mul_add(corner.0 - board.x, n.1 * (corner.1 - board.z)),
    };
    let [start_miter, end_miter] = other.miters.unwrap_or([0.0; 2]);
    [
        plane(
            (
                (-start_miter).mul_add(oax, odx),
                (-start_miter).mul_add(oaz, odz),
            ),
            (other.x, other.z),
        ),
        plane(
            (end_miter.mul_add(oax, -odx), end_miter.mul_add(oaz, -odz)),
            (odx.mul_add(run, other.x), odz.mul_add(run, other.z)),
        ),
        plane((oax, oaz), (other.x, other.z)),
        plane(
            (-oax, -oaz),
            (
                oax.mul_add(thickness, other.x),
                oaz.mul_add(thickness, other.z),
            ),
        ),
    ]
}

/// The joint information for one end of a baseboard run.
struct BaseboardJoint {
    /// True when another run's cap contains this end's back corner, so this
    /// run's end face sits inside the other run and is not drawn.
    joined: bool,
    /// Earlier runs whose cap rectangles this run's cap must subtract; the
    /// later-authored run gives up the overlap so the two caps never share a
    /// coplanar surface.
    trims: Vec<[BaseboardPlane; 4]>,
}

/// Every other baseboard run whose cap contains this run's end corner.
///
/// Only runs of the same cap height and base count: caps at different heights
/// never share a plane, so they cannot flicker. Parallel runs are skipped — a
/// collinear overlap is duplicate authoring, not a corner, and trimming by the
/// other's planes would cut the whole run.
fn baseboard_joint(
    level: &LevelDef,
    index: usize,
    board: &BaseboardDef,
    surfaces: &LevelSurfaces<'_>,
    start: bool,
) -> BaseboardJoint {
    let mut joint = BaseboardJoint {
        joined: false,
        trims: Vec::new(),
    };
    let (px, pz) = if start {
        (board.x, board.z)
    } else {
        board.point_at(1.0, 0.0)
    };
    if !px.is_finite() || !pz.is_finite() {
        return joint;
    }
    let (dx, dz) = board.direction();
    let base = board.base_y(surfaces);
    for (other_index, other) in level.baseboards.iter().enumerate() {
        if other_index == index {
            continue;
        }
        if (other.height() - board.height()).abs() > 1.0e-4
            || (other.base_y(surfaces) - base).abs() > 1.0e-4
        {
            continue;
        }
        let (odx, odz) = other.direction();
        if dx.mul_add(odx, dz * odz).abs() > 0.99 {
            continue;
        }
        let rel_x = px - other.x;
        let rel_z = pz - other.z;
        let along = odx.mul_add(rel_x, odz * rel_z);
        let (oax, oaz) = other.across();
        let across = oax.mul_add(rel_x, oaz * rel_z);
        let tol = 1.0e-3;
        if along < -tol
            || along > other.length + tol
            || across < -tol
            || across > other.thickness() + tol
        {
            continue;
        }
        joint.joined = true;
        if other_index < index {
            joint.trims.push(other_cap_planes(other, board));
        }
    }
    joint
}

/// Clips a convex polygon, keeping the side where `plane.value >= 0`.
fn clip_polygon_keep(polygon: &[[f32; 2]], plane: BaseboardPlane) -> Vec<[f32; 2]> {
    let mut out: Vec<[f32; 2]> = Vec::new();
    let mut previous = polygon.last().copied();
    let mut previous_value = previous.map(|[x, y]| plane.value(x, y));
    for [x, y] in polygon.iter().copied() {
        let value = plane.value(x, y);
        if value >= 0.0 {
            if let (Some([px, py]), Some(previous_distance)) = (previous, previous_value)
                && previous_distance < 0.0
            {
                let t = previous_distance / (previous_distance - value);
                out.push([(x - px).mul_add(t, px), (y - py).mul_add(t, py)]);
            }
            out.push([x, y]);
        } else if let (Some([px, py]), Some(previous_distance)) = (previous, previous_value)
            && previous_distance >= 0.0
        {
            let t = previous_distance / (previous_distance - value);
            out.push([(x - px).mul_add(t, px), (y - py).mul_add(t, py)]);
        }
        previous = Some([x, y]);
        previous_value = Some(value);
    }
    out
}

/// Subtracts a cap rectangle (four planes) from convex pieces.
///
/// Each piece is split by the plane; the outside part is kept as its own convex
/// piece and the inside part continues to the next plane. The final inside
/// remainder is the intersection and is dropped, so the union of the returned
/// pieces is exactly the input minus the rectangle.
fn subtract_cap_rectangle(
    mut pieces: Vec<Vec<[f32; 2]>>,
    planes: [BaseboardPlane; 4],
) -> Vec<Vec<[f32; 2]>> {
    let mut outside: Vec<Vec<[f32; 2]>> = Vec::new();
    for plane in planes {
        let mut next: Vec<Vec<[f32; 2]>> = Vec::new();
        for piece in pieces {
            let outer = clip_polygon_keep(
                &piece,
                BaseboardPlane {
                    n_along: -plane.n_along,
                    n_across: -plane.n_across,
                    offset: -plane.offset,
                },
            );
            if outer.len() >= 3 {
                outside.push(outer);
            }
            let inner = clip_polygon_keep(&piece, plane);
            if inner.len() >= 3 {
                next.push(inner);
            }
        }
        pieces = next;
        if pieces.is_empty() {
            break;
        }
    }
    outside
}

/// The `along` interval at `across = thickness` that a cap rectangle covers.
///
/// The front face is a line in plan; the rectangle's four planes each cut it to
/// one half-line, and their intersection is the interval the front face loses.
fn cap_front_gap(planes: &[BaseboardPlane; 4], thickness: f32) -> Option<(f32, f32)> {
    let mut low = f32::NEG_INFINITY;
    let mut high = f32::INFINITY;
    for plane in planes {
        let base = plane.n_across.mul_add(thickness, -plane.offset);
        if plane.n_along.abs() < 1.0e-6 {
            if base < 0.0 {
                return None;
            }
            continue;
        }
        let bound = -base / plane.n_along;
        if plane.n_along > 0.0 {
            low = low.max(bound);
        } else {
            high = high.min(bound);
        }
    }
    if low.is_finite() && high.is_finite() && high - low > 1.0e-4 {
        Some((low, high))
    } else {
        None
    }
}

/// Projects a trim point, retaining legacy coordinates unless the level
/// explicitly opts into continuing its world-space floor print up the board.
fn baseboard_uv(
    projection: BaseboardUvProjection,
    frame: &RunFrame,
    local: [f32; 3],
    base: f32,
    tile: f32,
    wall_uv: [f32; 2],
) -> [f32; 2] {
    match projection {
        BaseboardUvProjection::Wall => wall_uv,
        BaseboardUvProjection::FloorFold => {
            let [along, across, y] = local;
            let [x, _, z] = frame.point(along, across + (y - base), y);
            tiled_uv(x, z, tile)
        }
    }
}

/// Emits one baseboard run: its front face, its top edge and its two ends,
/// trimmed at each end that butts into an earlier run.
///
/// Two runs that both reach a corner overlap in the corner square, and their
/// caps would be two coplanar, overlapping surfaces — a flicker at every
/// 90-degree corner. The later-authored run gives up the overlap: its cap is
/// the set difference against the earlier run's cap rectangle, its front face
/// loses the covered length, and the end face hidden inside the earlier run is
/// skipped. The earlier run keeps its own boards whole, so the corner stays
/// closed with no gap and no coincident surface pair.
#[expect(
    clippy::too_many_lines,
    reason = "one trim-aware emitter with its three faces"
)] // one trim-aware emitter with its three faces
fn emit_baseboard(
    parent_context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    index: usize,
    board: &BaseboardDef,
) {
    let context = &EmitContext {
        trim_owner: Some(index),
        ..*parent_context
    };
    if !board.length.is_finite()
        || board.length <= 0.0
        || !board.x.is_finite()
        || !board.z.is_finite()
        || !board.rotation_degrees.is_finite()
    {
        return;
    }
    let base = if board.y.is_some() {
        board.base_y(context.surfaces)
    } else {
        context
            .surfaces
            .floor_y_at(board.x, board.z)
            .unwrap_or_else(|| board.base_y(context.surfaces))
    };
    let key = wall_key(context, board.material_ref(&context.level.defaults));
    let tile = context.materials.tile_metres(key);
    let frame = RunFrame::new((board.x, board.z), board.rotation_degrees);
    let top = base + board.height();
    let thickness = board.thickness();
    let run = board.length;
    // Raised profile bands share the adjacent floor's print origin. Sampling
    // just beyond the front avoids a back plane buried in wall/outside room.
    let (floor_x, floor_z) = board.point_at(0.5, thickness + 0.001);
    let uv_base = if board.y.is_some() {
        context.surfaces.floor_under(floor_x, floor_z, base)
    } else {
        context.surfaces.floor_y_at(floor_x, floor_z)
    }
    .unwrap_or(base);

    // Joints: other runs this board's ends butt into. An earlier run is kept
    // whole; this board subtracts its cap rectangle and skips the end face
    // hidden inside it.
    let start_joint = baseboard_joint(context.level, index, board, context.surfaces, true);
    let end_joint = baseboard_joint(context.level, index, board, context.surfaces, false);
    let (front_start, front_end) = board.span_at(thickness);
    let mut cap_pieces: Vec<Vec<[f32; 2]>> = vec![vec![
        [0.0, 0.0],
        [run, 0.0],
        [front_end, thickness],
        [front_start, thickness],
    ]];
    let mut front_gaps: Vec<(f32, f32)> = Vec::new();
    let mut trim_start = start_joint.joined;
    let mut trim_end = end_joint.joined;
    for (is_start, joint) in [(true, &start_joint), (false, &end_joint)] {
        for planes in &joint.trims {
            let before: f32 = cap_pieces.iter().map(|piece| polygon_area(piece)).sum();
            cap_pieces = subtract_cap_rectangle(cap_pieces, *planes);
            let after: f32 = cap_pieces.iter().map(|piece| polygon_area(piece)).sum();
            if before - after > 1.0e-6 {
                if is_start {
                    trim_start = true;
                } else {
                    trim_end = true;
                }
            }
            if let Some(gap) = cap_front_gap(planes, thickness) {
                front_gaps.push(gap);
            }
        }
    }
    // Slivers below a few square millimetres are float residue of the
    // subtraction, not trim: dropping them keeps the mesh free of
    // near-degenerate triangles (the corner of an 18 mm board's cap is still
    // tens of square millimetres, so no real trim piece is lost).
    cap_pieces.retain(|piece| polygon_area(piece) > 1.0e-5);

    // The front face: the run's full length minus every covered interval.
    let mut spans: Vec<(f32, f32)> = vec![(front_start, front_end)];
    for (gap_low, gap_high) in front_gaps {
        let mut next: Vec<(f32, f32)> = Vec::new();
        for (low, high) in spans {
            if gap_high <= low || gap_low >= high {
                next.push((low, high));
                continue;
            }
            if gap_low > low {
                next.push((low, gap_low.min(high)));
            }
            if gap_high < high {
                next.push((gap_high.max(low), high));
            }
        }
        spans = next;
    }
    for (low, high) in spans {
        if high - low <= 1.0e-4 {
            continue;
        }
        let front = [
            [low, thickness, base],
            [high, thickness, base],
            [high, thickness, top],
            [low, thickness, top],
        ];
        let front_uv = front.map(|[along, across, y]| {
            baseboard_uv(
                board.uv_projection,
                &frame,
                [along, across, y],
                uv_base,
                tile,
                tiled_uv(along + board.uv_offset, top - y, tile),
            )
        });
        emit_local_face(
            context,
            buckets,
            scratch,
            key,
            PatchKind::Wall,
            &frame,
            front,
            front_uv,
            frame.normal(0.0, 1.0),
            true,
            false,
        );
    }

    let (mid_x, mid_z) = board.point_at(0.5, thickness * 0.5);
    let at_ceiling = context.surfaces.rooms().iter().any(|room| {
        room.contains(mid_x, mid_z)
            && room.ceiling.is_flat()
            && (top - room.ceiling_y_at(mid_x, mid_z)).abs() < 1.0e-4
    });
    let floor = context.surfaces.floor_under(mid_x, mid_z, base);
    for (cap_y, up) in [(top, true), (base, false)] {
        if (up && at_ceiling) || (!up && floor.is_some_and(|y| (base - y).abs() < 1.0e-4)) {
            continue;
        }
        let cap_normal = [0.0, if up { 1.0 } else { -1.0 }, 0.0];
        // Keep a parallelogram cap as one continuous quad. Irregular clipped
        // pieces still need the triangle fan below.
        for piece in &cap_pieces {
            if let [p0, p1, p2, p3] = piece.as_slice() {
                let parallelogram = p0
                    .iter()
                    .zip(p1)
                    .zip(p2)
                    .zip(p3)
                    .all(|(((&a, &b), &c), &d)| ((b - a) + (d - c)).abs() <= 1.0e-6);
                if parallelogram {
                    let locals = [*p0, *p1, *p2, *p3].map(|[along, across]| [along, across, cap_y]);
                    let uv = locals.map(|[along, across, y]| {
                        baseboard_uv(
                            board.uv_projection,
                            &frame,
                            [along, across, y],
                            uv_base,
                            tile,
                            tiled_uv(along + board.uv_offset, across, tile),
                        )
                    });
                    emit_local_face(
                        context,
                        buckets,
                        scratch,
                        key,
                        PatchKind::Wall,
                        &frame,
                        locals,
                        uv,
                        cap_normal,
                        false,
                        up,
                    );
                    continue;
                }
            }
            let mut iter = piece.iter();
            let Some(first) = iter.next().copied() else {
                continue;
            };
            let mut previous = first;
            for point in iter {
                if triangle_area_2d(first, previous, *point) > 1.0e-5 {
                    let [fx, fz] = first;
                    let [px, pz] = previous;
                    let [qx, qz] = *point;
                    let locals = [
                        [fx, fz, cap_y],
                        [px, pz, cap_y],
                        [qx, qz, cap_y],
                        [qx, qz, cap_y],
                    ];
                    let uv = locals.map(|[along, across, y]| {
                        baseboard_uv(
                            board.uv_projection,
                            &frame,
                            [along, across, y],
                            uv_base,
                            tile,
                            tiled_uv(along + board.uv_offset, across, tile),
                        )
                    });
                    emit_local_face(
                        context,
                        buckets,
                        scratch,
                        key,
                        PatchKind::Wall,
                        &frame,
                        locals,
                        uv,
                        cap_normal,
                        false,
                        up,
                    );
                }
                previous = *point;
            }
        }
    }
    // The ends, unless the joint's other run already closes them or the end
    // butts flush against a perpendicular wall's face — drawing the end face
    // there would put a second surface on the wall's own plane, which is
    // exactly the coplanar fight the checker flags.
    for (at, sign, trimmed) in [(0.0f32, -1.0f32, trim_start), (run, 1.0f32, trim_end)] {
        if trimmed || baseboard_end_flush_with_wall(context, board, base, at == 0.0) {
            continue;
        }
        let locals = [
            [at, 0.0, base],
            [
                if at == 0.0 { front_start } else { front_end },
                thickness,
                base,
            ],
            [
                if at == 0.0 { front_start } else { front_end },
                thickness,
                top,
            ],
            [at, 0.0, top],
        ];
        let uv = locals.map(|[along, across, y]| {
            baseboard_uv(
                board.uv_projection,
                &frame,
                [along, across, y],
                uv_base,
                tile,
                tiled_uv(across, top - y, tile),
            )
        });
        emit_local_face(
            context,
            buckets,
            scratch,
            key,
            PatchKind::Wall,
            &frame,
            locals,
            uv,
            frame.normal(sign, 0.0),
            true,
            false,
        );
    }
}

/// The area of a convex local-space polygon.
fn polygon_area(polygon: &[[f32; 2]]) -> f32 {
    let mut area = 0.0f32;
    let mut previous = polygon.last().copied();
    for [x, y] in polygon.iter().copied() {
        if let Some([px, py]) = previous {
            area += px.mul_add(y, -(x * py));
        }
        previous = Some([x, y]);
    }
    (area * 0.5).abs()
}

/// The signed area of a local-space triangle.
fn triangle_area_2d(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    let [ax, ay] = a;
    let [bx, by] = b;
    let [cx, cy] = c;
    ((cx - ax).mul_add(-(by - ay), (bx - ax) * (cy - ay))).abs() * 0.5
}
