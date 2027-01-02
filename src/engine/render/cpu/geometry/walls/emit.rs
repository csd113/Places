//! Emit rectangular wall faces, opening reveals and caps from resolved wall units.

use super::super::{
    EmitContext, HEIGHT_MERGE_EPS, SurfaceKey, Vertex, WALL_BOTTOM_GRADIENT, WALL_COINCIDENCE_EPS,
    WALL_FACE_EAST_MULT, WALL_FACE_NORTH_MULT, WALL_FACE_SOUTH_MULT, WALL_FACE_WEST_MULT,
    WALL_TOP_GRADIENT, add_quad,
    architecture::{ArchitectureFace, emit_face},
    contact::{self, PatchKind},
    count_to_f32,
    floors::room_is_tessellatable,
    quad_normal, scaled_wall_color, subtract_rectangles, tiled_uv,
};
use super::{WallUnit, wall_material_keys, wall_vertical_extent};
use crate::engine::level::{
    LevelSurfaces, WallAxis, WallDef, WallSlice, construction::WindowFace, wall_segments,
};
use crate::engine::spatial::SpatialBuckets;

/// Preserve material colour differences across trimmed wall runs.
const TINT_MERGE_EPS: f32 = 1.0 / 512.0;

/// One wall face parallel to the wall's length axis, ready to emit as a strip
/// of quads.
///
/// Sample the top edge so walls follow roof profiles.
///
/// UVs are world-space at the material's `tile_metres` period, and are
/// oriented so the image reads the way it was authored from the side the face
/// looks into: the image's top row is at the face's top, and its left edge is
/// on the viewer's left (`flip_u` is set for the faces whose outward normal
/// makes the world length axis run the other way). A creator can therefore put
/// a sign, a border or a directional pattern in a wall PNG and see it upright
/// and unmirrored in game.
struct WallFaceStrip<'a, Y: Fn(f32) -> f32, S: Fn(f32, f32) -> [f32; 3]> {
    /// The wall's length axis.
    axis: WallAxis,
    /// World position of the face across the wall's thickness.
    face: f32,
    /// World start of the face along the length axis.
    l0: f32,
    /// World end of the face along the length axis.
    l1: f32,
    /// World Y of the face's bottom edge.
    bottom: [f32; 2],
    /// The face's top edge at a length offset.
    top_at: Y,
    /// Parent wall's texture origin, independent of opening fragments.
    uv_v_ref: f32,
    /// Material shade at a world length/height, using the parent wall's span.
    shade_at: S,
    /// Whether the winding runs against the length axis.
    reversed: bool,
    /// Whether `u` is negated so the face reads unmirrored from its own side.
    flip_u: bool,
    contacts: &'a contact::Contacts,
    owner: usize,
    tile_metres: f32,
}

impl<Y: Fn(f32) -> f32, S: Fn(f32, f32) -> [f32; 3]> WallFaceStrip<'_, Y, S> {
    /// A world point on the face.
    const fn point(&self, at: f32, y: f32) -> [f32; 3] {
        match self.axis {
            WallAxis::X => [at, y, self.face],
            WallAxis::Z => [self.face, y, at],
        }
    }

    /// World-space tile UV of a point, at the face's own V reference.
    fn uv(&self, v_ref: f32, at: f32, y: f32) -> [f32; 2] {
        let u = if self.flip_u { -at } else { at };
        tiled_uv(u, v_ref - y, self.tile_metres)
    }

    /// Adjacent segments share the same height and colour at the boundary.
    fn boundaries(&self) -> Vec<WallBoundary> {
        let segments = usize::try_from(wall_segments((self.l1 - self.l0).abs())).unwrap_or(1);
        let boundary_count = segments.saturating_add(1);
        let mut boundaries: Vec<WallBoundary> = Vec::with_capacity(boundary_count);
        for boundary in 0..boundary_count {
            let at =
                self.l0 + (self.l1 - self.l0) * count_to_f32(boundary) / count_to_f32(segments);
            let top = (self.top_at)(at);
            let fraction = count_to_f32(boundary) / count_to_f32(segments);
            let bottom = (self.bottom[1] - self.bottom[0])
                .mul_add(fraction, self.bottom[0])
                .min(top);
            boundaries.push((
                at,
                top,
                bottom,
                (self.shade_at)(at, bottom),
                (self.shade_at)(at, top),
            ));
        }
        boundaries
    }

    /// Emits the face's merged lighting runs as quads.
    fn emit(&self, vertices: &mut Vec<Vertex>) {
        let uv_v_ref = self.uv_v_ref;
        let segments = usize::try_from(wall_segments((self.l1 - self.l0).abs())).unwrap_or(1);
        let boundaries = self.boundaries();
        for (start, end) in merge_wall_runs(&boundaries, segments) {
            let (first_index, second_index) = if self.reversed {
                (end, start)
            } else {
                (start, end)
            };
            let (
                Some(&(first_at, first_top, first_y, first_bottom_color, first_top_color)),
                Some(&(second_at, second_top, second_y, second_bottom_color, second_top_color)),
            ) = (boundaries.get(first_index), boundaries.get(second_index))
            else {
                continue;
            };
            if first_top <= first_y && second_top <= second_y {
                continue;
            }
            // Wound so the face's front side is the room the `normal` direction
            // points into (the outward side of the wall).
            let corners = [
                self.point(first_at, first_top),
                self.point(second_at, second_top),
                self.point(second_at, second_y),
                self.point(first_at, first_y),
            ];
            let first = vertices.len();
            add_quad(
                vertices,
                [
                    (
                        corners[0],
                        first_top_color,
                        self.uv(uv_v_ref, first_at, first_top),
                    ),
                    (
                        corners[1],
                        second_top_color,
                        self.uv(uv_v_ref, second_at, second_top),
                    ),
                    (
                        corners[2],
                        second_bottom_color,
                        self.uv(uv_v_ref, second_at, second_y),
                    ),
                    (
                        corners[3],
                        first_bottom_color,
                        self.uv(uv_v_ref, first_at, first_y),
                    ),
                ],
            );
            contact::clip_quad(
                self.contacts,
                vertices,
                first,
                PatchKind::Section(self.owner, self.axis),
                None,
            );
            // Intersections on sloping faces need the source wall's gradient,
            // which is not affine across the clipped polygon.
            if let Some(clipped) = vertices.get_mut(first..) {
                for vertex in clipped {
                    if corners.contains(&vertex.pos) {
                        continue;
                    }
                    let [x, y, z] = vertex.pos;
                    let at = match self.axis {
                        WallAxis::X => x,
                        WallAxis::Z => z,
                    };
                    let [red, green, blue] = (self.shade_at)(at, y);
                    vertex.color = [red, green, blue, 1.0];
                    vertex.uv = self.uv(uv_v_ref, at, y);
                }
            }
        }
    }
}

/// Emits one wall face parallel to the wall's length axis as a strip of quads.
#[expect(
    clippy::too_many_arguments,
    reason = "one emitter per face; see `WallFaceStrip`"
)] // one emitter per face; see `WallFaceStrip`
fn add_wall_length_face(
    vertices: &mut Vec<Vertex>,
    axis: WallAxis,
    l0: f32,
    l1: f32,
    face: f32,
    bottom: [f32; 2],
    top_at: impl Fn(f32) -> f32,
    uv_v_ref: f32,
    shade_at: impl Fn(f32, f32) -> [f32; 3],
    reversed: bool,
    flip_u: bool,
    contacts: &contact::Contacts,
    owner: usize,
    tile_metres: f32,
) {
    let strip = WallFaceStrip {
        axis,
        face,
        l0,
        l1,
        bottom,
        top_at,
        uv_v_ref,
        shade_at,
        reversed,
        flip_u,
        contacts,
        owner,
        tile_metres,
    };
    strip.emit(vertices);
}

/// One boundary sample of a wall length face: length offset, top edge and the
/// shaded colours of the bottom and top edge there.
type WallBoundary = (f32, f32, f32, [f32; 3], [f32; 3]);

/// Merges adjacent boundary samples whose colours and top edge are flat.
///
/// Returns the surviving `(start, end)` boundary index pairs, each covering one
/// emitted quad. Adjacent segments share a corner, so every boundary is sampled
/// once and a merged strip keeps a single value at each surviving edge.
fn merge_wall_runs(boundaries: &[WallBoundary], segments: usize) -> Vec<(usize, usize)> {
    let matches_run =
        |reference: &WallBoundary, candidate: &WallBoundary| {
            reference
                .3
                .iter()
                .zip(&candidate.3)
                .all(|(reference_channel, candidate_channel)| {
                    (candidate_channel - reference_channel).abs() <= TINT_MERGE_EPS
                })
                && reference.4.iter().zip(&candidate.4).all(
                    |(reference_channel, candidate_channel)| {
                        (candidate_channel - reference_channel).abs() <= TINT_MERGE_EPS
                    },
                )
                && (candidate.1 - reference.1).abs() <= HEIGHT_MERGE_EPS
                && (candidate.2 - reference.2).abs() <= HEIGHT_MERGE_EPS
        };
    let mut runs = Vec::new();
    let mut start = 0;
    while start < segments {
        let Some(reference) = boundaries.get(start) else {
            break;
        };
        // `end` is the run's far boundary. It starts one segment ahead (a run
        // always covers at least one segment) and grows while the boundary at
        // `end` still matches the reference, so the face's final boundary is
        // tested like every other one.
        let mut end = start.saturating_add(1);
        while end <= segments
            && boundaries
                .get(end)
                .is_some_and(|candidate| matches_run(reference, candidate))
        {
            end = end.saturating_add(1);
        }
        // `end` is the first boundary that does not belong to the run (or
        // `segments + 1` when the whole face does), so the run ends one short.
        let last_segment = end.saturating_sub(1).max(start.saturating_add(1));
        if boundaries.get(last_segment).is_none() {
            break;
        }
        runs.push((start, last_segment));
        start = last_segment;
    }
    runs
}

/// Wall end cap or opening reveal oriented along the length axis.
/// The four corners supply per-vertex material colour. UVs follow
/// horizontal world distance and height.
#[expect(
    clippy::too_many_arguments,
    reason = "Wall cross sections need orientation, thickness, corners and material."
)]
fn add_wall_cross_quad(
    vertices: &mut Vec<Vertex>,
    axis: WallAxis,
    at: f32,
    thickness: (f32, f32),
    bottom: f32,
    top: [f32; 2],
    facing_positive: bool,
    contacts: &contact::Contacts,
    owner: usize,
    corners: [[f32; 3]; 4],
    tile_metres: f32,
) {
    let (t0, t1) = thickness;
    let [top_low, top_high] = top;
    let uv_top = top_low.max(top_high);
    // Start at the low-thickness bottom edge and wind around the section.
    let (a, b, c, d) = match axis {
        // Length runs along X, so the cross section lies in the Z/Y plane.
        WallAxis::X => (
            ([at, bottom, t0], corners[0]),
            ([at, bottom, t1], corners[1]),
            ([at, top_high, t1], corners[2]),
            ([at, top_low, t0], corners[3]),
        ),
        // Length runs along Z, so the cross section lies in the X/Y plane.
        WallAxis::Z => (
            ([t0, bottom, at], corners[0]),
            ([t1, bottom, at], corners[1]),
            ([t1, top_high, at], corners[2]),
            ([t0, top_low, at], corners[3]),
        ),
    };
    // Forward order faces -X for a Z/Y section and +Z for an X/Y section.
    // Select the outward winding while carrying each corner's color and UV.
    let order = if facing_positive == (axis == WallAxis::Z) {
        [a, b, c, d]
    } else {
        [b, a, d, c]
    };
    let uv = |point: [f32; 3]| match axis {
        WallAxis::X => tiled_uv(point[2], uv_top - point[1], tile_metres),
        WallAxis::Z => tiled_uv(point[0], uv_top - point[1], tile_metres),
    };
    let first = vertices.len();
    add_quad(
        vertices,
        [
            (order[0].0, order[0].1, uv(order[0].0)),
            (order[1].0, order[1].1, uv(order[1].0)),
            (order[2].0, order[2].1, uv(order[2].0)),
            (order[3].0, order[3].1, uv(order[3].0)),
        ],
    );
    contact::clip_quad(contacts, vertices, first, PatchKind::End(owner, axis), None);
}

/// Flushes the quads appended to `scratch` since `cursor` into `key`'s bucket.
///
/// Walls write their length faces, sills, headers and reveals into one scratch
/// buffer; flushing the run a face produced is what lets each face carry its own
/// material while the emitters stay unchanged. Whole quads only, as everywhere
/// else in the builder.
fn flush_wall_run(
    buckets: &mut crate::engine::spatial::SpatialBuckets<SurfaceKey>,
    scratch: &[Vertex],
    cursor: &mut usize,
    key: SurfaceKey,
) {
    if *cursor >= scratch.len() {
        return;
    }
    buckets.add_quads(key, scratch.get(*cursor..).unwrap_or_default());
    *cursor = scratch.len();
}

/// Reveal faces are deliberately darker than the wall faces they interrupt, so
/// doorways and windows read clearly.
const WALL_JAMB_MULT: f32 = 0.78;
/// Header reveals sit slightly below the wall face brightness.
const WALL_HEAD_MULT: f32 = 0.92;

/// The resolved constants of one wall unit, shared by its sub-emitters.
struct WallState<'a> {
    /// Finish on the two long faces of this solid slice.
    faces: [SurfaceKey; 2],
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
    slices: &'a [WallSlice],
}

/// Emits one wall unit: its length faces, its top/bottom caps and the
/// cross-section reveals at every solid-profile boundary.
pub(super) fn emit_wall_unit(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    unit: &WallUnit<'_>,
) {
    let wall = unit.wall();
    scratch.clear();
    let (faces, wall_key) =
        wall_material_keys(wall, context.level.defaults.wall_ref(), context.materials);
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
    let slice_state = |index| {
        let run = unit.material_run(index);
        WallState {
            faces: run.map_or(faces, |finish| finish.faces),
            first_member: unit.first_member(),
            wall,
            wall_key: run.map_or(wall_key, |finish| finish.body),
            axis,
            origin_x,
            origin_z,
            t0,
            t1,
            wall_base,
            wall_top,
            slices: &slices,
        }
    };
    // Cursor into `scratch` for the current face's quads; see `flush_wall_run`.
    let mut cursor = 0usize;
    for (index, slice) in slices.iter().enumerate() {
        emit_wall_slice(
            context,
            buckets,
            scratch,
            &slice_state(index),
            slice,
            &mut cursor,
        );
    }
    for (index, slice) in slices.iter().enumerate() {
        let state = slice_state(index);
        for edge in [(slice.start, false), (slice.end, true)] {
            emit_wall_end(context, buckets, scratch, &state, &mut cursor, slice, edge);
        }
    }
    flush_wall_run(buckets, scratch, &mut cursor, wall_key);
}

/// One of the two length faces of a wall: its position across the wall's
/// thickness, outward normal, shade multiplier and winding.
#[derive(Clone, Copy)]
struct WallFace {
    /// Face coordinate across the thickness.
    position: f32,
    /// Directional brightness multiplier for this face.
    mult: f32,
    /// Whether the winding runs against the length axis.
    reversed: bool,
    /// Whether `u` is negated so the face reads unmirrored from its own side.
    flip_u: bool,
}

const fn wall_faces(axis: WallAxis, low: f32, high: f32) -> [WallFace; 2] {
    match axis {
        WallAxis::X => [
            WallFace {
                position: low,
                mult: WALL_FACE_NORTH_MULT,
                reversed: false,
                flip_u: true,
            },
            WallFace {
                position: high,
                mult: WALL_FACE_SOUTH_MULT,
                reversed: true,
                flip_u: false,
            },
        ],
        WallAxis::Z => [
            WallFace {
                position: low,
                mult: WALL_FACE_WEST_MULT,
                reversed: true,
                flip_u: true,
            },
            WallFace {
                position: high,
                mult: WALL_FACE_EAST_MULT,
                reversed: false,
                flip_u: false,
            },
        ],
    }
}

/// One length-face strip to emit: the face's span, material and direction shade.
#[derive(Clone, Copy)]
struct WallLengthFace {
    key: SurfaceKey,
    face: f32,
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
    let follows_ceiling = context
        .surfaces
        .wall_slice_follows_ceiling(state.wall, slice);

    // Emit both long wall faces with correctly oriented texture coordinates.
    let faces = wall_faces(state.axis, state.t0, state.t1);
    for (face, key) in faces.into_iter().zip(state.faces) {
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
        let strip = WallLengthFace::new(key, face, l0, l1, slice_bottom);
        let limit = |at| {
            if ceiling_bounded && !follows_ceiling {
                wall_face_ceiling(context, state, at, face.position, owner_offset) - slice_top
            } else {
                0.0
            }
        };
        // A sill can meet the roof between lattice vertices. Preserve
        // both planes at that intersection instead of interpolating
        // through the solid corner.
        for (start, end) in linear_spans(l0, l1, limit) {
            let clipped = WallLengthFace {
                l0: start,
                l1: end,
                bottom: [strip.bottom_at(start), strip.bottom_at(end)],
                ..strip
            };
            emit_wall_length_face(
                context,
                buckets,
                scratch,
                state,
                cursor,
                clipped,
                (visible_top, uv_v_ref),
            );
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
    let Some((left, right)) =
        clip_face_span(strip.l0, strip.l1, |at| top_at(at) - strip.bottom_at(at))
    else {
        return;
    };
    let bottom = [strip.bottom_at(left), strip.bottom_at(right)];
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
        state.first_member,
        context.materials.tile_metres(strip.key),
    );
    flush_wall_run(buckets, scratch, cursor, strip.key);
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
        .wall_span_ceiling(state.wall, owner_offset, x, z)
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
/// Floors, sills and flat roofs clip rectangles here. Contact prisms resolve
/// the exact remaining intersections with other walls, including slopes.
fn emit_wall_caps(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    slice: &WallSlice,
    cursor: &mut usize,
) {
    let slice_mid = f32::midpoint(slice.start, slice.end);
    let floor_along = |offset: f32| {
        let (x, z) = crate::engine::level::wall_point(state.wall, offset);
        context
            .surfaces
            .wall_floor_y_at(state.wall, x, z)
            .unwrap_or(0.0)
    };
    // The cap's own rectangle in (along the wall, across its thickness) space.
    let cap = |y| wall_cap_extent(context, state, slice, y);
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
            covered.extend(
                context
                    .contacts
                    .window_coverage(WindowFace::SillTop, plane, area),
            );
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
    // A ceiling-following slice has a conservative flat top, so its terminal
    // slice must not grow a false horizontal cap above a gable slope. A rigid
    // authored wall has a real horizontal top; only actual coplanar roof
    // coverage can hide it, including when its centre is outside the roof.
    let rigid_top = state.wall.height.is_some();
    if (rigid_top
        || !context
            .surfaces
            .wall_slice_follows_ceiling(state.wall, slice))
        && let Some(extent) = cap(slice.top)
    {
        let mut covered = self_covered(slice.top, true);
        covered.extend(surface_covered(slice.top, true));
        if rigid_top {
            covered.extend(coplanar_roof_coverage(context, state, slice.top));
        }
        for rect in subtract_rectangles(extent, &covered) {
            let section = (true, rect);
            emit_wall_slice_cap(context, buckets, scratch, state, slice, cursor, section);
        }
    }

    // The underside is visible wherever it is above the floor the player
    // actually stands on (raised walls, door and window headers).
    if slice.sloped_bottom.is_none()
        && slice.bottom > floor_along(slice_mid) + 1e-3
        && let Some(extent) = cap(slice.bottom)
    {
        let mut covered = self_covered(slice.bottom, false);
        covered.extend(surface_covered(slice.bottom, false));
        for rect in subtract_rectangles(extent, &covered) {
            let section = (false, rect);
            emit_wall_slice_cap(context, buckets, scratch, state, slice, cursor, section);
        }
    }
}

/// A horizontal plane intersects a flat roof or gable in a rectangle.
/// Longitudinal roof changes are already slice boundaries. Across the
/// thickness a ridge and both eaves can still lie inside the slice.
fn wall_cap_extent(
    context: &EmitContext<'_, '_>,
    state: &WallState<'_>,
    slice: &WallSlice,
    plane: f32,
) -> Option<(f32, f32, f32, f32)> {
    if state.wall.height.is_some() {
        return Some((slice.start, slice.end, state.t0, state.t1));
    }
    let owner = f32::midpoint(slice.start, slice.end);
    let origin = match state.axis {
        WallAxis::X => state.origin_x,
        WallAxis::Z => state.origin_z,
    };
    let distance =
        |offset, across| wall_face_ceiling(context, state, origin + offset, across, owner) - plane;
    if let Some(breaks) = context.surfaces.wall_cross_breaks(state.wall, owner) {
        let mut left = state.t0;
        let (mut start, mut end) = (state.t1, state.t0);
        for right in breaks
            .into_iter()
            .filter(|&t| t > state.t0 && t < state.t1)
            .chain(std::iter::once(state.t1))
        {
            if let Some((low, high)) = clip_face_span(left, right, |side| distance(owner, side)) {
                start = start.min(low);
                end = end.max(high);
            }
            left = right;
        }
        (start < end).then_some((slice.start, slice.end, start, end))
    } else {
        let (start, end) =
            clip_face_span(slice.start, slice.end, |offset| distance(offset, state.t0))?;
        Some((start, end, state.t0, state.t1))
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
    let mut across = vec![state.t0];
    across.extend(
        context
            .surfaces
            .wall_cross_breaks(state.wall, owner)
            .into_iter()
            .flatten()
            .filter(|&at| at > state.t0 && at < state.t1),
    );
    across.push(state.t1);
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
            emit_clipped_soffit(context, buckets, state, points, clearance);
        }
    }
}

fn emit_clipped_soffit(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    state: &WallState<'_>,
    points: [[f32; 3]; 4],
    clearance: impl Fn([f32; 3]) -> f32,
) {
    let key = state.wall_key;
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
                kind: PatchKind::Section(state.first_member, state.axis),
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
    let key = state.wall_key;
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
    contact::clip_quad(
        context.contacts,
        scratch,
        first,
        PatchKind::Section(state.first_member, state.axis),
        None,
    );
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
        if surfaces.regions_for_room(room).is_empty()
            && surfaces.ramps_for_room(room).is_empty()
            && surfaces.stairs_for_room(room).is_empty()
        {
            if (room.floor_y - y).abs() <= FLOOR_CAP_EPS {
                rects.push((rx0.max(ax0), rx1.min(ax1), rz0.max(az0), rz1.min(az1)));
            }
            continue;
        }
        for grid in surfaces.floor_bands(room, std::iter::empty()) {
            for iz in 0..grid.cells_z() {
                for ix in 0..grid.cells_x() {
                    if (room.floor_y + grid.offset_at(ix, iz) - y).abs() > FLOOR_CAP_EPS {
                        continue;
                    }
                    let (Some(&x0), Some(&x1)) =
                        (grid.xs.get(ix), grid.xs.get(ix.saturating_add(1)))
                    else {
                        continue;
                    };
                    let (Some(&z0), Some(&z1)) =
                        (grid.zs.get(iz), grid.zs.get(iz.saturating_add(1)))
                    else {
                        continue;
                    };
                    let rect = (x0.max(ax0), x1.min(ax1), z0.max(az0), z1.min(az1));
                    let cell = crate::engine::level::FloorRect::new((x0, x1, z0, z1));
                    if surfaces.ramp_in_cell(cell).is_some()
                        || surfaces.stair_in_cell(room, cell).is_some()
                    {
                        continue;
                    }
                    if rect.0 < rect.1 && rect.2 < rect.3 {
                        rects.push(rect);
                    }
                }
            }
        }
    }
    rects
}

/// Each slice supplies two possible end faces. Remove the guaranteed
/// common band first, so jamb gradients and UVs keep their exposed range.
/// The contact tree then clips against the actual opposite prism. That
/// second cut handles two roofs crossing *inside* the wall thickness.
fn emit_wall_end(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    state: &WallState<'_>,
    cursor: &mut usize,
    slice: &WallSlice,
    (position, positive): (f32, bool),
) {
    let axis = state.axis;
    let at = position
        + match axis {
            WallAxis::X => state.origin_x,
            WallAxis::Z => state.origin_z,
        };
    let at_start = position <= WALL_COINCIDENCE_EPS;
    let at_end = (position - state.wall.length()).abs() <= WALL_COINCIDENCE_EPS;
    let owner_offset = f32::midpoint(slice.start, slice.end);
    let bottom = slice.bottom_at(position);
    let rect = (state.t0, state.t1, bottom, slice.top);
    let mut covered = Vec::new();
    if !at_start && !at_end {
        covered.extend(context.contacts.window_coverage(
            WindowFace::Jamb { axis, positive },
            at,
            rect,
        ));
    }
    let jamb = (!covered.is_empty()).then_some((axis, at));
    for other in state.slices {
        let edge = if positive { other.start } else { other.end };
        if (edge - position).abs() > WALL_COINCIDENCE_EPS {
            continue;
        }
        let mut common = other.top;
        if state.wall.height.is_none() {
            let owner = f32::midpoint(other.start, other.end);
            for side in [state.t0, state.t1] {
                common = common.min(wall_face_ceiling(context, state, at, side, owner));
            }
        }
        covered.push((state.t0, state.t1, other.bottom_at(position), common));
    }
    let key = state.wall_key;
    let tile = context.materials.tile_metres(key);
    for face in subtract_rectangles(rect, &covered) {
        for (lo, hi, face_bottom, face_top) in cross_section_tiles(
            context,
            face,
            jamb,
            context.surfaces.wall_cross_breaks(state.wall, owner_offset),
        ) {
            let roof = |side| {
                if state.wall.height.is_some() {
                    face_top
                } else {
                    wall_face_ceiling(context, state, at, side, owner_offset)
                }
            };
            let Some((left, right)) = clip_face_span(lo, hi, |side| roof(side) - face_bottom)
            else {
                continue;
            };
            let top = |side| face_top.min(roof(side)).max(face_bottom);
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
            for (across0, across1) in linear_spans(left, right, |s| roof(s) - face_top) {
                *cursor = scratch.len();
                add_wall_cross_quad(
                    scratch,
                    axis,
                    at,
                    (across0, across1),
                    face_bottom,
                    [top(across0), top(across1)],
                    positive,
                    context.contacts,
                    state.first_member,
                    corners,
                    tile,
                );
                flush_wall_run(buckets, scratch, cursor, key);
            }
        }
    }
}

/// Divide a linear profile exactly at a change of which plane limits it.
fn linear_spans(
    start: f32,
    end: f32,
    difference: impl Fn(f32) -> f32,
) -> impl Iterator<Item = (f32, f32)> {
    let a = difference(start);
    let b = difference(end);
    let change = if (a < 0.0 && b > 0.0) || (a > 0.0 && b < 0.0) {
        (end - start).mul_add(a / (a - b), start)
    } else {
        end
    };
    [(start, change), (change, end)]
        .into_iter()
        .filter(|(lo, hi)| lo < hi)
}

/// A sill can project farther than its jamb. Give the shortened reveal a
/// vertex at the sill edge too, so the two surfaces rasterize the same edge
/// segments instead of leaving a T-junction at the foot of the jamb.
fn cross_section_tiles(
    context: &EmitContext<'_, '_>,
    rect: (f32, f32, f32, f32),
    jamb: Option<(WallAxis, f32)>,
    breaks: Option<[f32; 3]>,
) -> Vec<(f32, f32, f32, f32)> {
    if jamb.is_none() && breaks.is_none() {
        return vec![rect];
    }
    let (lo, hi, bottom, top) = rect;
    let mut cuts = vec![lo, hi];
    cuts.extend(
        breaks
            .into_iter()
            .flatten()
            .filter(|&point| point > lo && point < hi),
    );
    if let Some((axis, at)) = jamb {
        let edge = match axis {
            WallAxis::X => (at, at, lo, hi),
            WallAxis::Z => (lo, hi, at, at),
        };
        for (x0, x1, z0, z1) in context
            .contacts
            .window_coverage(WindowFace::SillTop, bottom, edge)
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
    }
    cuts.sort_by(f32::total_cmp);
    cuts.dedup_by(|a, b| (*a - *b).abs() <= WALL_COINCIDENCE_EPS);
    cuts.array_windows()
        .map(|&[a, b]| (a, b, bottom, top))
        .collect()
}
