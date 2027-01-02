//! Vault profiles, mouth faces, soffits and reveals for passages and archways.

use super::super::contact::PatchKind;
use super::super::{EmitContext, SurfaceKey, Vertex, WALL_COINCIDENCE_EPS, tiled_uv};
use super::{
    ArchitectureFace, FaceShading, HorizontalRect, construction_key, emit_face, emit_face_inner,
    emit_horizontal, map_corners, normalized3, orient, u32_to_f32, wall_key,
};
use crate::engine::level::{ArchwayDef, WallAxis};
use crate::engine::spatial::SpatialBuckets;

/// Rise below which an archway soffit segment is treated as a horizontal flat
/// lintel rather than a sloped intrados, in metres. An `arch_rise` of `0.0`
/// produces exactly-flat segments; a real curve's segments climb by centimetres,
/// far above this.
const FLAT_SOFFIT_EPS_M: f32 = 1.0e-4;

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

/// Cross section of the continuous inner surface, including the straight legs.
/// The mesh uses planar facets for winding and occlusion.
#[derive(Clone, Copy)]
pub(super) struct VaultProfile {
    axis: WallAxis,
    centre: f32,
    half_width: f32,
    spring: f32,
    rise: f32,
}

impl VaultProfile {
    pub(super) fn normal(self, point: [f32; 3]) -> [f32; 3] {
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

pub(super) fn emit_arched_passage(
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
pub(super) fn emit_archway(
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
