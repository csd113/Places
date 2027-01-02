//! Directed wall faces use the same finish, clipping and spatial batching as
//! rectangular walls. The resulting triangles also feed real-time shadows
//! and the light transport acceleration structures.
use super::contact::{PatchKind, WallTops};
use super::{
    EmitContext, MaterialSlot, SpatialBuckets, SurfaceKey, Vertex, WALL_BOTTOM_GRADIENT,
    WALL_FACE_EAST_MULT, WALL_FACE_NORTH_MULT, WALL_FACE_SOUTH_MULT, WALL_FACE_WEST_MULT,
    WALL_TOP_GRADIENT, add_quad, quad_normal, scaled_wall_color, tiled_uv,
};
use glam::Vec2;

pub(super) fn emit(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    tops: &mut WallTops,
) {
    let default = context.level.defaults.wall_ref();
    for (index, wall) in context.level.wall_segments.iter().enumerate() {
        let Some(frame) = wall.frame() else {
            continue;
        };
        let owner = context.level.walls.len().saturating_add(index);
        let slices = context.surfaces.segment_slices(wall);
        // One vertical UV origin survives every roof and contact split, as
        // well as a reversal of the endpoints.
        let reference = slices.iter().map(|slice| slice.top).fold(wall.y, f32::max);
        for slice in slices {
            slice.visit_faces(frame, |face, points| {
                // Interior height transitions reveal the body. Endpoint
                // overrides belong only on the authored start and end.
                let material = if face == "bottom"
                    || (face == "start" && slice.start > 0.0)
                    || (face == "end" && slice.end < frame.length)
                {
                    wall.resolved_body(default)
                } else {
                    wall.face_ref(face, default)
                };
                let key = context.materials.key(MaterialSlot::Wall, material);
                let tile = context.materials.tile_metres(key);
                let [nx, ny, nz] = quad_normal(points.map(|p| p.to_array()));
                let shade = directional(nx, ny, nz);
                // Project onto the actual horizontal tangent. World anchoring
                // gives touching collinear faces the same metres per tile.
                let corners = points.map(|p| {
                    let uv = if ny.abs() > 0.99 {
                        tiled_uv(p.x, p.z, tile)
                    } else {
                        tiled_uv(nz.mul_add(p.x, -nx * p.z), reference - p.y, tile)
                    };
                    let height =
                        (slice.top_at(Vec2::new(p.x, p.z)) - slice.bottom).max(f32::EPSILON);
                    let fraction = ((p.y - slice.bottom) / height).clamp(0.0, 1.0);
                    let gradient = (WALL_TOP_GRADIENT - WALL_BOTTOM_GRADIENT)
                        .mul_add(fraction, WALL_BOTTOM_GRADIENT);
                    let color = scaled_wall_color(context.materials, key, shade, gradient);
                    (p.to_array(), color, uv)
                });
                scratch.clear();
                add_quad(scratch, corners);
                let end = matches!(face, "start" | "end").then_some(slice.start.to_bits());
                super::contact::clip_quad(
                    context.contacts,
                    scratch,
                    0,
                    PatchKind::Segment(owner, end),
                    None,
                );
                tops.add(scratch);
                buckets.add_quads(key, scratch);
            });
        }
    }
}

fn directional(x: f32, y: f32, z: f32) -> f32 {
    if y.abs() > 0.99 {
        return if y > 0.0 { 1.0 } else { 0.85 };
    }
    let east_west = if x < 0.0 {
        WALL_FACE_WEST_MULT
    } else {
        WALL_FACE_EAST_MULT
    };
    let north_south = if z < 0.0 {
        WALL_FACE_NORTH_MULT
    } else {
        WALL_FACE_SOUTH_MULT
    };
    (x * x).mul_add(east_west, z * z * north_south)
}
