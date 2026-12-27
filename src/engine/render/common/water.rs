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

use crate::engine::level::{
    LevelDef, MaterialRef, WATER_DISC_SEGMENTS, WaterShape, WaterVolume, WaterVolumes,
};
use crate::engine::spatial::SpatialBuckets;

use super::geometry::EmitContext;
use super::{ColoredCorner, MaterialSlot, SurfaceKey, Vertex, count_to_f32, tiled_uv};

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
    buckets: &mut SpatialBuckets<(SurfaceKey, u32)>,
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
        // Authored heights pass through PMW1 unchanged. Unify signed zero.
        let plane = coordinate(y);
        match volume.shape {
            WaterShape::Rect => {
                // Floor winding (`p0 -> p1 -> p2` gives `+Y`), so the surface's
                // front faces up and its underside is the same quad seen from
                // below.
                let corners = rectangle(volume);
                let colours = [tint; 4];
                // World-space UVs at the material's tiling, like every floor
                // sheet: a quad's UVs continue the pool deck's metre grid
                // instead of restarting at each volume.
                let uv = corners.map(|[x, _, z]| tiled_uv(x, z, tile));
                scratch.clear();
                add_water_quad(scratch, corners, colours, uv, volume.opacity);
                buckets.add_quads((key, plane), scratch);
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
                buckets.add_quads((key, plane), scratch);
            }
        }
    }
}

const fn rectangle(volume: &WaterVolume) -> [[f32; 3]; 4] {
    let y = volume.surface_y;
    [
        [volume.x0, y, volume.z1],
        [volume.x1, y, volume.z1],
        [volume.x1, y, volume.z0],
        [volume.x0, y, volume.z0],
    ]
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

/// Each indexed corner can belong to more than one triangle in old PMW1
/// ranges. Resolve ownership per occurrence, before upload splits the range.
#[derive(Default)]
pub(in crate::engine::render) struct WaterSheets {
    wet: Vec<WetTriangle>,
}

pub(in crate::engine::render) struct WetTriangle {
    range: usize,
    pub triangle: usize,
    pub volume: usize,
}

/// PMW1 preserves the ordered corners. Match every occurrence just once,
/// including coincident sheets, without searching all concentric fans.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SheetTriangle {
    anchor: [u32; 5],
    rim: [u32; 4],
}

impl SheetTriangle {
    fn new(material: u32, alpha: f32, [a, b, c]: [[f32; 3]; 3]) -> Self {
        Self {
            anchor: [
                material,
                coordinate(a[0]),
                coordinate(a[1]),
                coordinate(a[2]),
                coordinate(alpha),
            ],
            rim: [b[0], b[2], c[0], c[2]].map(coordinate),
        }
    }

    fn matches(self, claim: &Claim, volumes: &WaterVolumes) -> bool {
        if self == claim.key {
            return true;
        }
        if self.anchor != claim.key.anchor {
            return false;
        }
        let Some(volume) = volumes.volumes().get(claim.volume) else {
            return false;
        };
        if volume.shape != WaterShape::Circle {
            return false;
        }
        // PMW1 can originate on a platform with a different sin/cos
        // implementation. Accept rounding only on the two rim points.
        let (x, z) = volume.center();
        self.rim
            .into_iter()
            .zip(claim.key.rim)
            .zip([x, z, x, z])
            .all(|((at, expected), origin)| {
                let error = (origin.abs() + volume.radius) * (4.0 * f32::EPSILON);
                (f32::from_bits(at) - f32::from_bits(expected)).abs() <= error
            })
    }
}

struct Claim {
    key: SheetTriangle,
    volume: usize,
    taken: bool,
}

impl Claim {
    fn append(claims: &mut Vec<Self>, volume: usize, resolved: &WaterVolume, material: u32) {
        let mut add = |corners| {
            claims.push(Self {
                key: SheetTriangle::new(material, resolved.opacity, corners),
                volume,
                taken: false,
            });
        };
        match resolved.shape {
            WaterShape::Rect => {
                let [a, b, c, d] = rectangle(resolved);
                add([a, b, c]);
                add([a, c, d]);
            }
            WaterShape::Circle => {
                let (x, z) = resolved.center();
                let y = resolved.surface_y;
                let rim = disc_rim(x, z, resolved.radius, y, WATER_DISC_SEGMENTS);
                for pair in rim.windows(2) {
                    if let [current, next] = pair {
                        add([[x, y, z], *next, *current]);
                    }
                }
            }
        }
    }

    fn take(claims: &mut [Self], key: SheetTriangle, volumes: &WaterVolumes) -> Option<usize> {
        // Consume equal keys from the end in reverse source order. A
        // binary search locates the next free occurrence even when every
        // volume has exactly the same footprint.
        let position = claims.partition_point(|claim| claim.key < key);
        let matched = claims
            .get(position)
            .filter(|c| key.matches(c, volumes))
            .or_else(|| {
                claims
                    .get(position.checked_sub(1)?)
                    .filter(|c| key.matches(c, volumes))
            })?
            .key;
        let end = claims
            .partition_point(|claim| claim.key < matched || (claim.key == matched && !claim.taken));
        let claim = claims.get_mut(end.checked_sub(1)?)?;
        if claim.key != matched {
            return None;
        }
        claim.taken = true;
        Some(claim.volume)
    }
}

impl WaterSheets {
    fn triangle_budget(level: &LevelDef) -> usize {
        level.water.iter().fold(0_usize, |count, def| {
            count.saturating_add(match def.shape {
                WaterShape::Rect => 2,
                WaterShape::Circle => WATER_DISC_SEGMENTS,
            })
        })
    }

    /// Bound both the temporary sorted claims and retained wet occurrences.
    pub(in crate::engine::render) fn scratch_bytes(level: &LevelDef) -> usize {
        if level.water.is_empty() {
            return 0;
        }
        let resolved = level.water.iter().fold(0_usize, |bytes, def| {
            bytes
                .saturating_add(size_of::<crate::engine::level::WaterVolume>())
                .saturating_add(def.material.as_ref().map_or(0, String::len))
        });
        Self::triangle_budget(level)
            .saturating_mul(size_of::<WetTriangle>().saturating_add(size_of::<Claim>()))
            .saturating_add(resolved)
            .saturating_add(
                WATER_DISC_SEGMENTS
                    .saturating_add(1)
                    .saturating_mul(size_of::<[f32; 3]>()),
            )
    }

    pub(in crate::engine::render) fn new(
        level: &LevelDef,
        mesh: &super::LevelMesh,
        materials: &crate::engine::materials::MaterialTable,
    ) -> Self {
        Self::from_volumes(level, mesh, materials, &WaterVolumes::from_level(level))
    }

    pub(in crate::engine::render) fn from_volumes(
        level: &LevelDef,
        mesh: &super::LevelMesh,
        materials: &crate::engine::materials::MaterialTable,
        volumes: &WaterVolumes,
    ) -> Self {
        let count = Self::triangle_budget(level);
        let mut claims = Vec::with_capacity(count);
        for (volume, (def, resolved)) in level.water.iter().zip(volumes.volumes()).enumerate() {
            // Keep authored identity. Use the opacity resolved at the same
            // time as the mesh, including inferred depth and absorption.
            if def.shape == resolved.shape
                && let Some(material) = materials.index_of(def.material_id())
            {
                Claim::append(&mut claims, volume, resolved, material);
            }
        }
        claims.sort_unstable_by_key(|claim| (claim.key, claim.volume));
        let mut wet = Vec::with_capacity(claims.len());
        // Identical quads have the same spatial cell. Current output
        // orders plain floors before water in each cell. Legacy ranges
        // appended water after the room floors in the same index run.
        for (range, run) in mesh.ranges.iter().enumerate().rev() {
            if wet.len() == claims.len() {
                break;
            }
            let material = run.key.material;
            if run.key != SurfaceKey::new(super::SurfaceKind::Floor, material) {
                continue;
            }
            for (triangle, indices) in run.indices.as_chunks::<3>().0.iter().enumerate().rev() {
                let [Some(a), Some(b), Some(c)] = indices.map(|i| run.vertices.get(usize::from(i)))
                else {
                    continue;
                };
                let height = a.pos[1];
                let alpha = a.color[3];
                if [a, b, c].iter().any(|v| {
                    v.normal[1] <= 0.99
                        || coordinate(v.pos[1]) != coordinate(height)
                        || coordinate(v.color[3]) != coordinate(alpha)
                }) {
                    continue;
                }
                let key = SheetTriangle::new(material, alpha, [a.pos, b.pos, c.pos]);
                if let Some(volume) = Claim::take(&mut claims, key, volumes) {
                    wet.push(WetTriangle {
                        range,
                        triangle,
                        volume,
                    });
                }
            }
        }
        wet.reverse();
        Self { wet }
    }

    pub(in crate::engine::render) fn range(&self, index: usize) -> &[WetTriangle] {
        let start = self.wet.partition_point(|item| item.range < index);
        let end = self.wet.partition_point(|item| item.range <= index);
        self.wet.get(start..end).unwrap_or_default()
    }
}

fn coordinate(value: f32) -> u32 {
    if value == 0.0 { 0 } else { value.to_bits() }
}
