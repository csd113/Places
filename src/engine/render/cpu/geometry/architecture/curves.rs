//! Arc wall and pillar faces with normals evaluated along each curve.

use super::super::contact::PatchKind;
use super::super::{EmitContext, SurfaceKey, Vertex, tiled_uv};
use super::{ArchitectureFace, emit_face, emit_smooth_face, orient, wall_key};
use crate::engine::level::{ArcWallDef, PillarDef, round_point};
use crate::engine::spatial::SpatialBuckets;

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
pub(super) fn emit_arc_wall(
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
pub(super) fn emit_pillar(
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
