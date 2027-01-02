//! Ramps, stair treads and the exposed portions of their side faces.

use super::super::contact::PatchKind;
use super::super::floors::{SurfaceGrid, emit_surface_grid};
use super::super::{EmitContext, SurfaceKey, Vertex, tiled_uv};
use super::{
    ArchitectureFace, FLUSH_EPS_M, HorizontalRect, emit_face, emit_horizontal, floor_key,
    map_corners, orient, wall_key,
};
use crate::engine::level::{FloorEdge, RampDef, StairDef, WallAxis, axis_positions, surface_cells};
use crate::engine::spatial::SpatialBuckets;

/// The cut changes extent only. Sample gradients and UVs in the original
/// frame, including a new end created in the middle of a longer ramp.
pub(super) fn emit_ramp(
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
pub(super) fn emit_stair(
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
