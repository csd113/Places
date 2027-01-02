//! Room footprints, ceiling profiles and floor regions.

use crate::engine::level::{LevelDefaults, MaterialRef, WallAxis, construction};
use serde::{Deserialize, Serialize};

/// Clear ceiling height of a room whose level JSON omits `height`, in metres.
///
/// Levels that author `"height": 3.5` keep it verbatim; only rooms that leave
/// the key out (or that are created without one) receive this default.
pub const DEFAULT_CEILING_HEIGHT_M: f32 = 4.0;

const fn default_ceiling_height() -> f32 {
    DEFAULT_CEILING_HEIGHT_M
}

/// Tolerance applied when testing whether a point lies inside a room footprint,
/// in metres.
///
/// Shared by every room ownership lookup so walls, floors, ceilings, fixtures
/// and collision agree on where a room ends.
pub const ROOM_EDGE_EPS_M: f32 = 0.01;

/// The profile of a room's ceiling.
///
/// `Flat` is the historical single horizontal plane. `Gable` is a symmetrical
/// pitched ceiling with one horizontal ridge; the representation is a tagged
/// enum so later profiles (shed, vaulted, stepped, custom) can be added without
/// changing the room model or the serialized shape of existing entries.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CeilingProfileDef {
    /// One horizontal ceiling plane at the room's eave height.
    #[default]
    Flat,
    /// A symmetrical pitched ceiling: eave height at two opposite walls,
    /// rising linearly to a single horizontal ridge between them.
    Gable {
        /// Horizontal axis the ridge runs along: `x` leaves the ridge constant
        /// in X and sloping along Z, `z` is the mirror case.
        ridge: WallAxis,
        /// Ridge height above the eave, in metres. Must be finite and positive.
        ridge_rise: f32,
    },
    /// Open-air room. Walls and fixtures use the eave height. No ceiling
    /// triangles block the sky or directional illumination.
    Open,
}

impl CeilingProfileDef {
    /// True for the historical flat ceiling.
    #[must_use]
    pub const fn is_flat(self) -> bool {
        matches!(self, Self::Flat)
    }

    /// True when the room declares no ceiling surface.
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    /// Ridge axis of a gable ceiling, `None` for a flat or open one.
    #[must_use]
    pub const fn ridge_axis(self) -> Option<WallAxis> {
        match self {
            Self::Flat | Self::Open => None,
            Self::Gable {
                ridge,
                ridge_rise: _,
            } => Some(ridge),
        }
    }

    /// Ridge rise in metres, sanitised to zero for anything malformed.
    #[must_use]
    pub fn ridge_rise_m(self) -> f32 {
        match self {
            Self::Flat | Self::Open => 0.0,
            Self::Gable {
                ridge_rise,
                ridge: _,
            } => {
                if ridge_rise.is_finite() && ridge_rise > 0.0 {
                    ridge_rise
                } else {
                    0.0
                }
            }
        }
    }
}

/// World Y of a room volume's ceiling surface at `(x, z)`.
///
/// This is the single implementation of ceiling-profile maths: floors, walls,
/// fixtures and decals all resolve their ceiling through it, so a profile can
/// never drift between the mesh, lighting and collision. Malformed input
/// degrades to the eave plane instead of producing NaN.
#[must_use]
pub fn ceiling_y_for_volume(
    bounds: (f32, f32, f32, f32),
    floor_y: f32,
    height: f32,
    profile: CeilingProfileDef,
    x: f32,
    z: f32,
) -> f32 {
    let finite_floor = if floor_y.is_finite() { floor_y } else { 0.0 };
    let finite_height = if height.is_finite() && height > 0.0 {
        height
    } else {
        DEFAULT_CEILING_HEIGHT_M
    };
    let eave = finite_floor + finite_height;
    let CeilingProfileDef::Gable { ridge, ridge_rise } = profile else {
        return eave;
    };
    let rise = if ridge_rise.is_finite() && ridge_rise > 0.0 {
        ridge_rise
    } else {
        return eave;
    };
    let (x0, x1, z0, z1) = bounds;
    if !x0.is_finite() || !x1.is_finite() || !z0.is_finite() || !z1.is_finite() {
        return eave;
    }
    if !x.is_finite() || !z.is_finite() {
        return eave;
    }
    // The ridge runs along `ridge`; the ceiling slopes across the other axis,
    // from the eave at both edges up to `rise` above the eave at the centre.
    let (centre, half_extent, across) = match ridge {
        WallAxis::X => (f32::midpoint(z0, z1), (z1 - z0).abs() * 0.5, z),
        WallAxis::Z => (f32::midpoint(x0, x1), (x1 - x0).abs() * 0.5, x),
    };
    if !centre.is_finite() || half_extent <= 1e-4 {
        return eave;
    }
    let tent = (1.0 - (across - centre).abs() / half_extent).clamp(0.0, 1.0);
    f32::mul_add(rise, tent, eave)
}

/// Optional replacement for the automatic room bed. Fixture sounds are separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomAmbience {
    QuietAir,
}

/// Installed stereo programme. The absence of a selection means silence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusicId {
    #[serde(rename = "pool_spa_01")]
    PoolSpa01,
}

/// Rectangular room section defining floor and ceiling boundaries.
///
/// `floor_y` is the world Y of the room's normal floor plane: the room's floor,
/// walls and ceiling are all generated relative to it, so a room can sit at
/// `0.0`, `2.0` or `-1.0` without its geometry being pulled back to world zero.
/// `height` stays the room-local clear height from that floor to the eave; the
/// ceiling profile only ever adds height above the eave.
///
/// `material` and `ceiling_material` are the object-level material overrides
/// (individual surface override -> object-level material -> level default
/// material). Both are optional: an omitted value keeps the
/// level's `defaults.floor` / `defaults.ceiling`. The per-room keys let a
/// single room's floor or ceiling be damp or
/// stained without changing the whole level.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomDef {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<construction::TunnelDef>,
    #[serde(
        default,
        skip_serializing_if = "crate::engine::audio::acoustics::RoomAcoustics::is_default"
    )]
    pub acoustics: crate::engine::audio::acoustics::RoomAcoustics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambience: Option<RoomAmbience>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub music: Option<MusicId>,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    #[serde(default = "default_ceiling_height")]
    pub height: f32,
    /// World Y of this room's floor plane. Omitted means `0.0`, the level's
    /// global ground plane.
    #[serde(default)]
    pub floor_y: f32,
    /// Ceiling profile. Omitted means `Flat` at `floor_y + height`.
    #[serde(default)]
    pub ceiling: CeilingProfileDef,
    /// Floor material id for this room. Falls back to `defaults.floor`.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`], `0.0..=1.0`.
    /// Omitted keeps the material's default.
    #[serde(default)]
    pub shine: Option<f32>,
    /// Ceiling material id for this room. Falls back to `defaults.ceiling`.
    #[serde(default)]
    pub ceiling_material: Option<String>,
    /// Per-surface shine override for [`Self::ceiling_material`].
    #[serde(default)]
    pub ceiling_shine: Option<f32>,
    /// Local origin `[x, z]` of this room's ceiling tile pattern, in world
    /// X/Z. Omitted means the world origin, the unshifted tile frame.
    ///
    /// The ceiling material still tiles in world-scale metres; this only moves
    /// the phase of the pattern (and with `ceiling_tile_rotation_degrees`, its
    /// orientation), which is what lets a room with its own ceiling module
    /// place its tiles and decals without a global grid assumption.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_tile_origin: Option<[f32; 2]>,
    /// Rotation of this room's ceiling tile pattern about
    /// [`Self::ceiling_tile_origin`], in degrees, in the level's own yaw sense
    /// (0 keeps the pattern axis-aligned; +90 turns it a quarter turn).
    /// Omitted means `0.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ceiling_tile_rotation_degrees: Option<f32>,
}

impl RoomDef {
    /// The room's ceiling tile frame: `(origin_x, origin_z, rotation_degrees)`,
    /// sanitised to the world origin / zero rotation when unauthored or
    /// non-finite.
    #[must_use]
    pub const fn ceiling_tile_frame(&self) -> (f32, f32, f32) {
        let (origin_x, origin_z) = match self.ceiling_tile_origin {
            Some([x, z]) if x.is_finite() && z.is_finite() => (x, z),
            _ => (0.0, 0.0),
        };
        let rotation = match self.ceiling_tile_rotation_degrees {
            Some(rotation) if rotation.is_finite() => rotation,
            _ => 0.0,
        };
        (origin_x, origin_z, rotation)
    }

    /// World `(x, z)` expressed in this room's ceiling tile space, in metres:
    /// the ceiling emitter tiles `tiled_uv(local_x, local_z, tile)`, and
    /// ceiling decal snapping uses the same coordinates so the two agree.
    #[must_use]
    pub fn ceiling_tile_local(&self, x: f32, z: f32) -> (f32, f32) {
        let (origin_x, origin_z, rotation) = self.ceiling_tile_frame();
        if rotation == 0.0 {
            return (x - origin_x, z - origin_z);
        }
        let radians = (-rotation).to_radians();
        let (sin, cos) = radians.sin_cos();
        let (dx, dz) = (x - origin_x, z - origin_z);
        (dz.mul_add(sin, cos * dx), dz.mul_add(cos, -(sin * dx)))
    }

    /// The world `(x, z)` of a point given in this room's ceiling tile space.
    #[must_use]
    pub fn ceiling_tile_world(&self, local_x: f32, local_z: f32) -> (f32, f32) {
        let (origin_x, origin_z, rotation) = self.ceiling_tile_frame();
        if rotation == 0.0 {
            return (origin_x + local_x, origin_z + local_z);
        }
        let radians = rotation.to_radians();
        let (sin, cos) = radians.sin_cos();
        (
            local_z.mul_add(sin, cos * local_x) + origin_x,
            local_z.mul_add(cos, -(sin * local_x)) + origin_z,
        )
    }

    /// Floor finish including independently authored shine.
    pub(crate) fn floor_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .floor_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// Ceiling finish including independently authored shine.
    pub(crate) fn ceiling_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .ceiling_ref()
            .layer(self.ceiling_material.as_deref(), self.ceiling_shine)
    }

    /// Room footprint as `(x0, x1, z0, z1)`, normalised and finite-safe.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }

    /// World Y of the room's eave: the `height` plane, before any gable rise.
    #[must_use]
    pub fn eave_y(&self) -> f32 {
        let floor = if self.floor_y.is_finite() {
            self.floor_y
        } else {
            0.0
        };
        let height = if self.height.is_finite() && self.height > 0.0 {
            self.height
        } else {
            DEFAULT_CEILING_HEIGHT_M
        };
        floor + height
    }

    /// World Y of this room's ceiling surface at `(x, z)`.
    #[must_use]
    pub fn ceiling_y_at(&self, x: f32, z: f32) -> f32 {
        ceiling_y_for_volume(self.bounds(), self.floor_y, self.height, self.ceiling, x, z)
    }

    /// World Y of the ridge of a gable ceiling, `None` for a flat one.
    #[must_use]
    pub fn ridge_y(&self) -> Option<f32> {
        (self.ceiling.ridge_axis().is_some()).then(|| self.eave_y() + self.ceiling.ridge_rise_m())
    }

    /// Coordinate of the ridge along the axis the ceiling slopes over.
    #[must_use]
    pub fn ridge_across(&self) -> Option<f32> {
        let (x0, x1, z0, z1) = self.bounds();
        match self.ceiling.ridge_axis()? {
            WallAxis::X => Some(f32::midpoint(z0, z1)),
            WallAxis::Z => Some(f32::midpoint(x0, x1)),
        }
    }

    /// True when `(x, z)` lies inside the room footprint.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        let (x0, x1, z0, z1) = self.bounds();
        x >= x0 - ROOM_EDGE_EPS_M
            && x <= x1 + ROOM_EDGE_EPS_M
            && z >= z0 - ROOM_EDGE_EPS_M
            && z <= z1 + ROOM_EDGE_EPS_M
    }
}

/// A rectangular local floor area with its own vertical offset.
///
/// The offset is relative to the containing room's `floor_y`: negative values
/// recess the floor (an empty pool basin, a service trench, a sunken seating
/// area), positive values raise a platform. Regions cut the room's floor grid
/// at their edges and generate real vertical transition faces where the height
/// changes, and collision resolves the same heights through
/// [`LevelSurfaces::floor_y_at`](crate::engine::level::LevelSurfaces::floor_y_at), so the walked surface always matches the
/// rendered one.
///
/// `material` overrides the region's floor material; `edge_material` overrides
/// the vertical transition faces (both fall back to the room's floor/wall
/// material). When regions overlap, the later entry wins, exactly like
/// overlapping [`FloorPatchDef`](crate::engine::level::FloorPatchDef) entries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FloorRegionDef {
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Vertical offset from the containing room's floor, in metres. Negative
    /// recesses, positive raises.
    #[serde(default)]
    pub offset_y: f32,
    /// Floor material id for the region; falls back to the room's floor.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Material for the vertical transition faces around the region; falls back
    /// to the room's wall material.
    #[serde(default)]
    pub edge_material: Option<String>,
    /// Per-surface shine override for [`Self::edge_material`].
    #[serde(default)]
    pub edge_shine: Option<f32>,
}

impl FloorRegionDef {
    pub(crate) fn floor_ref<'a>(&'a self, base: MaterialRef<'a>) -> MaterialRef<'a> {
        base.layer(self.material.as_deref(), self.shine)
    }

    pub(crate) fn edge_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.edge_material.as_deref(), self.edge_shine)
    }

    /// Region footprint as `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }

    /// True when `(x, z)` lies inside the region footprint.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        let (x0, x1, z0, z1) = self.bounds();
        x >= x0 && x <= x1 && z >= z0 && z <= z1
    }

    /// Vertical offset, sanitised to `0.0` for non-finite values.
    #[must_use]
    pub const fn offset(&self) -> f32 {
        if self.offset_y.is_finite() {
            self.offset_y
        } else {
            0.0
        }
    }
}
