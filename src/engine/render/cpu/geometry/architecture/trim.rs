//! Guardrail runs and posts, thresholds and clipped baseboard joints.

use super::super::contact::PatchKind;
use super::super::{EmitContext, SurfaceKey, Vertex, tiled_uv};
use super::{ArchitectureFace, cross, emit_face, normalized3, orient, sub3, wall_key};
use crate::engine::level::construction::{RailBand, RailGeometry};
use crate::engine::level::{
    BaseboardDef, BaseboardUvProjection, GuardrailDef, LevelDef, LevelSurfaces, MaterialRef,
    ThresholdDef, WallAxis,
};
use crate::engine::spatial::SpatialBuckets;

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
pub(super) fn emit_guardrail(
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
pub(super) fn emit_threshold(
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
pub(super) fn emit_baseboard(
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
