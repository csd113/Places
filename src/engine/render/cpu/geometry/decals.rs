//! Decal sheets and the quads that sample them.
//!
//! The built-in marking uses the fixed WebP atlas. File-backed decals bind
//! their own sheets in first-use order. The mesh and uploader must agree on
//! that order even when an image fails to decode.

use super::{
    CEILING_TINT, EmitContext, MaterialIndex, SurfaceKey, SurfaceKind, Vertex, WALL_FACE_EAST_MULT,
    WALL_FACE_NORTH_MULT, WALL_FACE_SOUTH_MULT, WALL_FACE_WEST_MULT, add_quad,
};
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::spatial::SpatialBuckets;

/// Physical distance a decal is displaced along its surface normal, in metres.
///
/// This is the *geometry* half of the decal depth solution: it turns the
/// exactly-coplanar tie between a decal and the surface it is printed on into a
/// real, rasteriser-independent depth ordering, so the base texture can never
/// win a pixel. 0.2 mm is chosen to be invisible from every practical distance
/// (sub-pixel parallax even at the near plane) while still exceeding the
/// depth-buffer resolution over the whole interior range: at 10 m a 24-bit
/// buffer resolves about 60 µm, so this is several steps of separation there.
///
/// The offset is always along the *surface* normal reported by
/// [`crate::engine::level::DecalSurface::normal`], so it lifts floor and ceiling decals
/// vertically and wall decals out of the wall, never into their surface. It is
/// applied in `add_decal_quad` so every decal inherits it without a level-side
/// epsilon.
pub const DECAL_SURFACE_OFFSET_M: f32 = 2.0e-4;

/// Depth bias the decal pass applies, as `(factor, units)`.
///
/// This is the *depth-buffer* half of the decal depth solution; the geometry
/// half is [`DECAL_SURFACE_OFFSET_M`]. The bias is negative on both terms so it
/// pulls a decal towards the camera:
///
/// * `units = -4` moves a decal four depth-buffer resolution steps towards the
///   viewer. A coplanar decal needs only a couple of steps in the ideal case,
///   but the depth a rasteriser interpolates for two different tessellations of
///   the *same* plane routinely disagrees by more than that: the plane
///   coefficients are fitted from different triangles, so the error grows with
///   the depth slope and the triangle size. Four units keeps the marking in
///   front of its parent surface in the near and mid field.
/// * `factor = -1.0` adds one depth-slope of bias, which is what keeps a decal
///   winning at grazing angles and at long range, where the constant term is
///   below the buffer's resolution. A slope-scaled term is exactly what a
///   coplanar decoration needs: the interpolation disagreement is proportional
///   to the depth slope too, so the bias tracks it instead of being outrun by
///   it as the camera changes distance and angle.
///
/// Both are window-depth offsets, not a physical separation, so they cannot
/// make a decal hang in the air. [`DECAL_SURFACE_OFFSET_M`] checks the rendered
/// result's near-field ordering; this bias carries the far field and grazing
/// angles, where no sub-millimetre physical offset is resolvable. The historical
/// OpenGL pass fed the pair to `glPolygonOffset`; the wgpu decal pass maps it to
/// its fixed-point depth-bias state.
pub const DECAL_POLYGON_OFFSET: (f32, f32) = (-1.0, -4.0);

/// Alpha below which the decal pass discards a decal texel.
pub const DECAL_ALPHA_CUTOFF: f32 = 0.5;

/// Material id of the validation marking in slot zero of the built-in atlas.
pub const DECAL_TEST_MATERIAL: &str = "core:decal_test_01";

/// Edge length of the validation decal sheet.
pub const DECAL_ATLAS_SIZE: i32 = 256;
/// One decal pattern's cell size inside the sheet.
pub const DECAL_SLOT_SIZE: i32 = 128;
/// Transparent gutter between cells, so mip-mapping never bleeds one pattern
/// into its neighbour.
const DECAL_SLOT_GUTTER: i32 = 8;
/// Built-in materials in slot order. The other three atlas cells are transparent.
pub const DECAL_MATERIALS: [&str; 1] = [DECAL_TEST_MATERIAL];

/// Resolves a decal material id to its slot in the fixed sheet.
///
/// Unknown ids are not an error: a level may reference a decal sheet a future
/// build knows about, and simply drawing nothing is the graceful degradation
/// the loader wants for unsupported content.
#[must_use]
pub fn decal_material_slot(material: &str) -> Option<u32> {
    DECAL_MATERIALS
        .iter()
        .position(|id| *id == material)
        .and_then(|slot| u32::try_from(slot).ok())
}

/// Sheet index of the first external decal sheet.
///
/// `DECAL_MATERIALS` is a fixed one-element table, so its length is 1 and the
/// `u32` conversion is exact; `as` is used because `TryFrom` is not const.
#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    reason = "The fixed array type contains one material; its length fits u32 and TryFrom is unavailable in a const initializer."
)]
pub const DECAL_EXTERNAL_BASE: u32 = DECAL_MATERIALS.len() as u32;

/// Returns the catalog image path for a file-backed decal.
fn catalog_decal_sheet<'a>(
    catalog: &'a crate::engine::assets::AssetCatalog,
    material: &str,
) -> Option<&'a str> {
    let entry = catalog.get(material)?;
    if entry.asset_type.as_str() != crate::engine::assets::AssetType::DECAL {
        return None;
    }
    if !matches!(entry.source, crate::engine::assets::AssetSource::File) {
        return None;
    }
    entry
        .model
        .as_deref()
        .filter(|model| crate::engine::assets::has_texture_extension(Some(model)))
}

/// External decal sheets a level places, in first-use order.
///
/// Indices start at [`DECAL_EXTERNAL_BASE`]. Unknown ids are skipped, while
/// catalogued sheets that fail to decode keep their slot for the diagnostic image.
#[must_use]
pub fn decal_external_sheet_ids(
    level: &LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for decal in &level.decals {
        if decal_material_slot(&decal.material).is_some() {
            continue;
        }
        if catalog_decal_sheet(catalog, &decal.material).is_none() {
            continue;
        }
        if !ids.contains(&decal.material) {
            ids.push(decal.material.clone());
        }
    }
    ids
}

/// Sheet index a decal material draws from, or `None` when a level references
/// an unknown decal (no geometry is emitted for it, as before).
#[must_use]
pub fn decal_sheet_index(
    level: &LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
    material: &str,
) -> Option<u32> {
    if let Some(slot) = decal_material_slot(material) {
        return Some(slot);
    }
    decal_external_sheet_ids(level, catalog)
        .iter()
        .position(|id| id == material)
        .and_then(|position| u32::try_from(position).ok())
        .and_then(|position| DECAL_EXTERNAL_BASE.checked_add(position))
}

/// UV rectangle of a whole external decal sheet.
///
/// An external sheet is uploaded as one image, so its decal quad samples the
/// full texture. The decal quad's corners arrive as
/// `[bottom-left, bottom-right, top-right, top-left]` of the decal's own
/// in-plane frame, and the uploaded image's row order runs opposite to that
/// frame's V axis, so both in-plane axes are swapped here. The same rect serves
/// floors, ceilings and walls: each family's frame is built from its own
/// out-of-plane axis, but the correction is the same. A marking then reads
/// upright and unmirrored in the world exactly as it does in an image viewer,
/// with the authored `rotation_degrees` applied as a real in-plane rotation.
#[must_use]
pub const fn decal_uv_rect_full() -> [[f32; 2]; 4] {
    [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]
}

/// Per-external-sheet blend flags, in [`decal_external_sheet_ids`] order.
///
/// A catalog decal entry that authors `alpha_mode: "blend"` draws through the
/// soft-edge pipeline; the fixed atlas and every other external sheet stay
/// on the reference's hard cut-out.
#[must_use]
pub fn decal_blend_sheets(
    level: &LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Vec<bool> {
    decal_external_sheet_ids(level, catalog)
        .into_iter()
        .map(|id| {
            catalog
                .get(&id)
                .and_then(|entry| entry.alpha_mode.as_deref())
                .is_some_and(|mode| mode.eq_ignore_ascii_case("blend"))
        })
        .collect()
}

/// Whether one decal range's sheet index is a soft-edged (blended) sheet.
///
/// The fixed atlas (indices below [`DECAL_EXTERNAL_BASE`]) is never
/// blended; an
/// external sheet follows the flag order of [`decal_blend_sheets`].
#[must_use]
pub fn decal_sheet_is_blend(
    material: crate::engine::render::cpu::mesh::MaterialIndex,
    blend_sheets: &[bool],
) -> bool {
    let index = material;
    if index < DECAL_EXTERNAL_BASE {
        return false;
    }
    usize::try_from(index.saturating_sub(DECAL_EXTERNAL_BASE))
        .ok()
        .and_then(|offset| blend_sheets.get(offset))
        .copied()
        .unwrap_or(false)
}

/// Texture-coordinate rectangle of one decal slot, as
/// `[bottom-left, bottom-right, top-right, top-left]` matching the decal quad
/// winding (`add_decal_quad`).
#[must_use]
pub fn decal_uv_rect(slot: u32) -> [[f32; 2]; 4] {
    let cell = i32::try_from(slot).unwrap_or(0_i32).clamp(0_i32, 3_i32);
    let (col, row) = (cell % 2_i32, cell / 2_i32);
    let inset = DECAL_SLOT_GUTTER;
    let x0 = atlas_pixels_f32(col.saturating_mul(DECAL_SLOT_SIZE).saturating_add(inset));
    let x1 = atlas_pixels_f32(
        col.saturating_mul(DECAL_SLOT_SIZE)
            .saturating_add(DECAL_SLOT_SIZE)
            .saturating_sub(inset),
    );
    let y0 = atlas_pixels_f32(row.saturating_mul(DECAL_SLOT_SIZE).saturating_add(inset));
    let y1 = atlas_pixels_f32(
        row.saturating_mul(DECAL_SLOT_SIZE)
            .saturating_add(DECAL_SLOT_SIZE)
            .saturating_sub(inset),
    );
    let size = atlas_pixels_f32(DECAL_ATLAS_SIZE);
    // The sheet is stored bottom-up, so the visual top row maps to the higher
    // texture coordinate.
    let u0 = x0 / size;
    let u1 = x1 / size;
    let v_top = (size - y0) / size;
    let v_bottom = (size - y1) / size;
    [[u0, v_bottom], [u1, v_bottom], [u1, v_top], [u0, v_top]]
}

/// Exact `f32` value of a non-negative atlas pixel coordinate.
///
/// The sheet is 256 px, so every coordinate here fits `u16` and converts to
/// `f32` without loss.
fn atlas_pixels_f32(pixels: i32) -> f32 {
    f32::from(u16::try_from(pixels).unwrap_or(0))
}

/// Per-decal shading tint: the surface family's face shade, so a decal sits in
/// the same light as the surface it is printed on.
#[must_use]
const fn decal_surface_tint(surface: crate::engine::level::DecalSurface) -> [f32; 3] {
    use crate::engine::level::DecalSurface;
    let mult = match surface {
        DecalSurface::Floor => 1.0,
        DecalSurface::Ceiling => return CEILING_TINT,
        DecalSurface::WallNorth => WALL_FACE_NORTH_MULT,
        DecalSurface::WallSouth => WALL_FACE_SOUTH_MULT,
        DecalSurface::WallWest => WALL_FACE_WEST_MULT,
        DecalSurface::WallEast => WALL_FACE_EAST_MULT,
    };
    [mult, mult, mult]
}

/// Emits one decal as a lit quad carrying the shared decal sheet.
///
/// The prepared receiver supplies the corners before presentation bias.
///
/// 1. Its vertical placement follows the *actual* floor or ceiling under it, so
///    a decal in an elevated room or a recessed region stays on the surface
///    instead of being left behind at the authored world Y. Wall decals keep
///    their authored height, since a wall is not a horizontal surface.
/// 2. It is displaced [`DECAL_SURFACE_OFFSET_M`] along the surface normal — the
///    geometry half of the decal depth solution documented on
///    [`DECAL_POLYGON_OFFSET`] — so it can never occupy exactly the same depth
///    plane as its parent surface. The displacement is tiny and perpendicular
///    to the surface, so the marking still reads as printed/painted on it.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam vector math is float-only and cannot cause integer overflow or panic"
)] // glam vector math is float-only and cannot overflow or panic
fn add_decal_quad(
    vertices: &mut Vec<Vertex>,
    decal: &crate::engine::level::DecalDef,
    surfaces: &LevelSurfaces<'_>,
    uv: [[f32; 2]; 4],
) {
    let Some(mut points) = surfaces.decal_receiver(decal) else {
        return;
    };
    let normal = glam::Vec3::from(decal.surface.normal());
    // The single place a decal acquires its depth separation: offset along the
    // surface normal, after the horizontal snap above so the lift is measured
    // from the surface the decal actually lies on.
    for point in &mut points {
        let lifted = glam::Vec3::from(*point) + normal * DECAL_SURFACE_OFFSET_M;
        *point = lifted.to_array();
    }
    let tint = decal_surface_tint(decal.surface);
    let colors = [tint; 4];
    let first = vertices.len();
    add_quad(
        vertices,
        [
            (points[0], colors[0], uv[0]),
            (points[1], colors[1], uv[1]),
            (points[2], colors[2], uv[2]),
            (points[3], colors[3], uv[3]),
        ],
    );
    for vertex in vertices.get_mut(first..).into_iter().flatten() {
        vertex.color[3] *= decal.opacity;
    }
}

/// Local surface markings (signs, floor arrows, warning marks).
///
/// They are static geometry like everything else, bucketed per cell, but drawn
/// in their own pass so the depth bias is explicit. An unknown material is
/// skipped, which is how a level referencing a decal sheet from a newer build
/// still loads. The key's material index is the decal's sheet: a generated
/// atlas slot or an external PNG sheet.
pub(super) fn emit_decals(
    context: &EmitContext<'_, '_>,
    catalog: &crate::engine::loader::PropCatalog,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for decal in &context.level.decals {
        let Some(sheet) = decal_sheet_index(context.level, catalog.assets(), &decal.material)
        else {
            continue;
        };
        let uv = if sheet < DECAL_EXTERNAL_BASE {
            decal_uv_rect(sheet)
        } else {
            decal_uv_rect_full()
        };
        scratch.clear();
        add_decal_quad(scratch, decal, context.surfaces, uv);
        if !scratch.is_empty() {
            let Some(material) = MaterialIndex::try_from(sheet).ok() else {
                continue;
            };
            buckets.add_run(SurfaceKey::new(SurfaceKind::Decal, material), scratch);
        }
    }
}
