//! Static water surfaces for authored `water` volumes.
//!
//! A level's water bodies are described by [`crate::engine::level::WaterVolumeDef`]
//! entries and resolved once by [`crate::engine::level::WaterVolumes`]. The renderer
//! draws the *surface* only: one flat quad per rectangular volume and one
//! closed fan per circular volume at its `surface_y`, covering the shape's own
//! footprint, into the static mesh's floor bucket. The basin's own tile
//! geometry already owns the walls and the bottom, so no side or bottom face is
//! emitted here.
//!
//! All quality levels evaluate incident light on the surface in the fragment
//! shader. Vertex colour carries material tint and authored opacity.
//! The usual two-sided Blend pass sorts the surface with other transparent
//! families and keeps depth writes off, preserving gameplay visibility.

use crate::engine::level::{MaterialRef, WaterShape, WaterVolumes};
use crate::engine::spatial::SpatialBuckets;

use super::geometry::EmitContext;
use super::{ColoredCorner, MaterialSlot, SurfaceKey, Vertex, count_to_f32, tiled_uv};

/// Fan segments one circular water surface draws with.
///
/// With 48 segments, a circular surface looks round without using much of the
/// level's geometry budget. A fixed count also gives an authored circle the
/// same vertices every time.
pub const WATER_DISC_SEGMENTS: usize = 48;

/// Emits one translucent surface per water volume: a quad for a rectangle and
/// a closed fan for a circle.
///
/// Volumes are resolved through [`WaterVolumes::from_level`] — the same
/// resolution the player controller samples — so the drawn shape, surface
/// height, material and opacity can never drift from the water the player
/// swims in. Malformed or non-finite volumes are skipped by that resolution and
/// therefore draw nothing; a level with no `water` array resolves nothing at
/// all and keeps the historical mesh byte for byte.
pub fn emit_water(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    // A dry level is the historical level: its mesh must stay byte-identical,
    // so do not even resolve (or allocate) an empty volume set.
    if context.level.water.is_empty() {
        return;
    }
    let volumes = WaterVolumes::from_level(context.level);
    for volume in volumes.volumes() {
        let key = context
            .materials
            .key(MaterialSlot::Floor, MaterialRef::id(volume.material_id()));
        let tile = context.materials.tile_metres(key);
        let tint = context.materials.tint(key);
        let y = volume.surface_y;
        match volume.shape {
            WaterShape::Rect => {
                // Floor winding (`p0 -> p1 -> p2` gives `+Y`), so the surface's
                // front faces up and its underside is the same quad seen from
                // below.
                let corners = [
                    [volume.x0, y, volume.z1],
                    [volume.x1, y, volume.z1],
                    [volume.x1, y, volume.z0],
                    [volume.x0, y, volume.z0],
                ];
                let colours = [tint; 4];
                // World-space UVs at the material's tiling, like every floor
                // sheet: a quad's UVs continue the pool deck's metre grid
                // instead of restarting at each volume.
                let uv = corners.map(|[x, _, z]| tiled_uv(x, z, tile));
                scratch.clear();
                add_water_quad(scratch, corners, colours, uv, volume.opacity);
                buckets.add_quads(key, scratch);
            }
            WaterShape::Circle => {
                let (centre_x, centre_z) = volume.center();
                let radius = volume.radius;
                let centre = [centre_x, y, centre_z];
                let centre_uv = tiled_uv(centre_x, centre_z, tile);
                let rim = disc_rim(centre_x, centre_z, radius, y, WATER_DISC_SEGMENTS);
                scratch.clear();
                for pair in rim.windows(2) {
                    let [current, next] = pair else {
                        continue;
                    };
                    let current_uv = tiled_uv(current[0], current[2], tile);
                    let next_uv = tiled_uv(next[0], next[2], tile);
                    // The fan triangle is `(centre, next, current)`: with the
                    // rim running counter-clockwise seen from above, its
                    // derived normal is `+Y`, the same front every floor
                    // emitter has.
                    add_water_triangle(
                        scratch,
                        [
                            (centre, tint, centre_uv),
                            (*next, tint, next_uv),
                            (*current, tint, current_uv),
                        ],
                        volume.opacity,
                    );
                }
                buckets.add_quads(key, scratch);
            }
        }
    }
}

/// The closed rim ring of a circular surface: `segments + 1` points at `y`, in
/// the XZ plane, counter-clockwise seen from above.
///
/// The closing point repeats the first, so `windows(2)` walks every fan
/// segment including the one that closes the circle.
fn disc_rim(centre_x: f32, centre_z: f32, radius: f32, y: f32, segments: usize) -> Vec<[f32; 3]> {
    let count = segments.max(3);
    (0..=count)
        .map(|index| {
            // The closing point reuses angle zero exactly, so the fan's last
            // vertex is bit-identical to its first and the seam has no
            // duplicate near-twin.
            let step = if index == count { 0 } else { index };
            let angle = std::f32::consts::TAU * count_to_f32(step) / count_to_f32(count);
            [
                radius.mul_add(angle.cos(), centre_x),
                y,
                radius.mul_add(angle.sin(), centre_z),
            ]
        })
        .collect()
}

/// Writes one quad whose vertex alpha is preserved.
///
/// The shared `add_quad` / `add_quad_flat` helpers force alpha to `1.0`, which
/// is right for every opaque emitter and wrong for the water surface: the
/// volume's opacity is exactly what the translucent pass blends with. The
/// geometry is the same six-vertex quad shape (`p0, p1, p2` then `p0, p2, p3`),
/// so indexing and the surface-frame derivation stay identical to every other
/// emitter.
fn add_water_quad(
    vertices: &mut Vec<Vertex>,
    [p0, p1, p2, p3]: [[f32; 3]; 4],
    [c0, c1, c2, c3]: [[f32; 3]; 4],
    [uv0, uv1, uv2, uv3]: [[f32; 2]; 4],
    alpha: f32,
) {
    let vertex = |pos: [f32; 3], colour: [f32; 3], uv: [f32; 2]| Vertex {
        pos,
        color: [colour[0], colour[1], colour[2], alpha],
        uv,
        ..Vertex::UNLIT
    };
    vertices.push(vertex(p0, c0, uv0));
    vertices.push(vertex(p1, c1, uv1));
    vertices.push(vertex(p2, c2, uv2));
    vertices.push(vertex(p0, c0, uv0));
    vertices.push(vertex(p2, c2, uv2));
    vertices.push(vertex(p3, c3, uv3));
}

/// Writes one alpha-carrying triangle in the shared six-vertex run shape.
///
/// The folded second triangle keeps the common quad convention.
fn add_water_triangle(vertices: &mut Vec<Vertex>, [c0, c1, c2]: [ColoredCorner; 3], alpha: f32) {
    let vertex = |(pos, [r, g, b], uv): ColoredCorner| Vertex {
        pos,
        color: [r, g, b, alpha],
        uv,
        ..Vertex::UNLIT
    };
    vertices.push(vertex(c0));
    vertices.push(vertex(c1));
    vertices.push(vertex(c2));
    vertices.push(vertex(c0));
    vertices.push(vertex(c2));
    vertices.push(vertex(c2));
}
