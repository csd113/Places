//! Floor patches and oriented surface decals.

use crate::engine::level::MaterialRef;
use serde::{Deserialize, Serialize};

/// Rectangular floor material patch (e.g. damp carpet).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloorPatchDef {
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    pub material: String,
    /// Per-surface shine override, `0.0..=1.0`; omitted keeps the material's
    /// default.
    #[serde(default)]
    pub shine: Option<f32>,
}

impl FloorPatchDef {
    /// The patch's material reference, with its optional shine override.
    #[must_use]
    pub fn material_ref(&self) -> MaterialRef<'_> {
        MaterialRef::with_shine(&self.material, self.shine)
    }

    /// Patch footprint as `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }
}

/// Which surface a decal lies on, and therefore which way its outward normal
/// points.
///
/// The wall names match the wall face names of the level format: `north` faces
/// -Z, `south` +Z, `west` -X and `east` +X. Floors
/// face +Y and ceilings -Y. A decal is a small, intentionally decorative
/// surface marking (a sign, a floor line, a warning), so unlike a material
/// overlay it is a separate piece of geometry and never part of the wall it is
/// applied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecalSurface {
    /// Horizontal, normal +Y.
    Floor,
    /// Horizontal, normal -Y.
    Ceiling,
    /// Vertical, normal -Z.
    WallNorth,
    /// Vertical, normal +Z.
    WallSouth,
    /// Vertical, normal -X.
    WallWest,
    /// Vertical, normal +X.
    WallEast,
}

impl DecalSurface {
    /// Outward unit normal of the surface the decal lies on.
    #[must_use]
    pub const fn normal(self) -> [f32; 3] {
        match self {
            Self::Floor => [0.0, 1.0, 0.0],
            Self::Ceiling => [0.0, -1.0, 0.0],
            Self::WallNorth => [0.0, 0.0, -1.0],
            Self::WallSouth => [0.0, 0.0, 1.0],
            Self::WallWest => [-1.0, 0.0, 0.0],
            Self::WallEast => [1.0, 0.0, 0.0],
        }
    }

    /// True for floors and ceilings.
    #[must_use]
    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Floor | Self::Ceiling)
    }

    /// True for ceiling decals, whose surface carries the ceiling shade.
    #[must_use]
    pub const fn is_ceiling(self) -> bool {
        matches!(self, Self::Ceiling)
    }
}

/// How a ceiling decal resolves its horizontal position at level load.
///
/// Ceiling artwork is a world-space material tile, but the tile frame is not
/// necessarily the world origin: a room may author its own
/// `ceiling_tile_origin` and `ceiling_tile_rotation_degrees`, and this enum is
/// how a decal opts into that frame. The default `None` keeps the authored
/// coordinates and rotation exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum DecalAlign {
    /// Keep the authored `x`/`z` and rotation exactly (the default).
    #[default]
    None,
    /// Snap the centre onto the nearest ceiling tile centre of the ceiling
    /// material above the decal, in that room's ceiling tile frame, and
    /// compose the room's tile rotation into the decal's in-plane rotation.
    /// Only meaningful for `surface: "ceiling"`; every other surface keeps the
    /// authored coordinates.
    CeilingGrid,
}

impl DecalAlign {
    /// True for the default, so serde can skip the key.
    #[must_use]
    pub const fn is_none(self) -> bool {
        matches!(self, Self::None)
    }
}

/// `skip_serializing_if` helper: the default align is never written, so a
/// round-tripped level keeps its serialized content byte-identical.
///
/// Takes a reference because that is serde's `skip_serializing_if` contract;
/// the type is a one-byte enum, and the signature is not ours to choose.
#[must_use]
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde requires a reference for skip_serializing_if even though the enum is small and Copy."
)]
const fn decal_align_is_none(align: &DecalAlign) -> bool {
    align.is_none()
}

/// Largest decal edge the loader accepts, in metres.
///
/// Decals are surface decoration, not architecture; anything larger than a
/// normal sign or floor marking is almost certainly a malformed level rather
/// than an intentional overlay.
pub const MAX_DECAL_SIZE_M: f32 = 10.0;
/// Hard ceiling on the number of decals a level may place.
///
/// Raised to 20 000 from 5000: one decal is one quad in the decal pass, drawn
/// through the same per-sheet batching as every other range, and the extended
/// capacity fixture validates 20 000 decals across a handful of sheets.
pub const MAX_LEVEL_DECALS: u64 = 20_000;
/// Number of quads one decal generates.
pub const MAX_DECAL_QUADS: u64 = 1;

/// One local surface decal: a rectangular marking placed flat on an existing
/// wall, floor or ceiling.
///
/// `x`, `y` and `z` are the world-space centre of the decal and must lie on
/// the surface it targets (`surface` then fixes the normal and the default
/// in-plane axes). `width`/`height` are the decal's size in metres along its
/// own horizontal and vertical axes before `rotation_degrees` spins it in the
/// surface plane. `material` is a decal sheet id resolved by the renderer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecalDef {
    pub x: f32,
    /// Vertical centre of the decal. Floors and ceilings use their plane's
    /// height, walls the height on the wall.
    #[serde(default)]
    pub y: f32,
    pub z: f32,
    pub width: f32,
    pub height: f32,
    /// In-plane rotation about the surface normal, in degrees.
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Straight-alpha coverage multiplier, 0..1; omitted preserves full opacity.
    #[serde(
        default = "default_decal_opacity",
        skip_serializing_if = "decal_opacity_is_full"
    )]
    pub opacity: f32,
    /// Decal sheet id, e.g. `core:decal_test_01`.
    pub material: String,
    pub surface: DecalSurface,
    /// How the decal resolves its horizontal position. See [`DecalAlign`];
    /// omitted keeps the historical authored coordinates.
    #[serde(default, skip_serializing_if = "decal_align_is_none")]
    pub align: DecalAlign,
}

const fn default_decal_opacity() -> f32 {
    1.0
}
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde skip predicates require a reference."
)]
const fn decal_opacity_is_full(value: &f32) -> bool {
    value.to_bits() == 1.0_f32.to_bits()
}

impl DecalDef {
    pub(crate) fn follows_ceiling_grid(&self) -> bool {
        self.align == DecalAlign::CeilingGrid && self.surface == DecalSurface::Ceiling
    }

    /// Half-size along the decal's own horizontal and vertical axes, in metres.
    #[must_use]
    pub const fn half_extents(&self) -> [f32; 2] {
        [self.width * 0.5, self.height * 0.5]
    }
}

/// The four world-space corners of a decal quad, in winding order.
///
/// The corners are `bottom-left, bottom-right, top-right, top-left` as seen
/// from the decal's normal side, so the triangle winding faces the normal and
/// the shared V axis points up the decal. Returns `None` for a decal whose
/// placement or size is not finite; the loader rejects those, but the builder
/// must never emit a NaN vertex.
#[must_use]
pub fn decal_quad_points(decal: &DecalDef) -> Option<[[f32; 3]; 4]> {
    decal_quad_points_rotated(decal, decal.rotation_degrees)
}

/// [`decal_quad_points`] with an explicit in-plane rotation.
///
/// Use the composed angle when projecting an aligned decal. The authored
/// rotation remains unchanged.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam vector math is float-only and cannot cause integer overflow or panic"
)] // glam vector math is float-only and cannot overflow or panic
pub fn decal_quad_points_rotated(decal: &DecalDef, rotation_degrees: f32) -> Option<[[f32; 3]; 4]> {
    if !decal.x.is_finite()
        || !decal.y.is_finite()
        || !decal.z.is_finite()
        || !decal.width.is_finite()
        || !decal.height.is_finite()
        || !rotation_degrees.is_finite()
        || decal.width <= 0.0
        || decal.height <= 0.0
    {
        return None;
    }

    let normal = glam::Vec3::from(decal.surface.normal());
    // `cross(up, normal)` gives the in-plane axis that reads left-to-right for
    // a viewer standing in front of a wall decal; horizontal surfaces have no
    // single such axis, so they start from world +X.
    let tangent = if decal.surface.is_horizontal() {
        glam::Vec3::X
    } else {
        glam::Vec3::Y.cross(normal).normalize_or_zero()
    };
    let bitangent = normal.cross(tangent);
    if tangent.length_squared() < 0.5 || bitangent.length_squared() < 0.5 {
        return None;
    }

    let (sin, cos) = rotation_degrees.to_radians().sin_cos();
    let u_axis = tangent * cos + bitangent * sin;
    let v_axis = -tangent * sin + bitangent * cos;

    let center = glam::Vec3::new(decal.x, decal.y, decal.z);
    let [half_u, half_v] = decal.half_extents();
    let u = u_axis * half_u;
    let v = v_axis * half_v;
    let points = [
        center - u - v,
        center + u - v,
        center + u + v,
        center - u + v,
    ];
    points
        .iter()
        .all(|point| point.is_finite())
        .then(|| points.map(|point| point.to_array()))
}
