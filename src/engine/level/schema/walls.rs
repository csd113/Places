//! Straight, half-height and curved walls, glazing and openings.

use crate::engine::level::{
    ArchitectureBox, DEFAULT_CEILING_HEIGHT_M, LevelDefaults, LevelSurfaces, MaterialRef,
    OpeningShape, RoomDef, TrimDef, WALL_SLICE_EPS, clamped_ceil_u64, construction, facet_at,
    wall_segment, zombie_horde,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Collision thickness of a glazed opening that authors `solid`: the visible
/// pane is a zero-thickness surface, so the physical slab needs a small,
/// invisible depth to be a stable collider.
pub const OPENING_GLASS_THICKNESS_M: f32 = 0.06;

/// The axis a wall's length runs along: the longer of width/depth.
///
/// The serialized spelling (`"x"`/`"z"`) is reused by the gable ceiling profile
/// for the axis its ridge runs along.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallAxis {
    X,
    Z,
}

impl WallAxis {
    pub(crate) const fn perpendicular(self) -> Self {
        match self {
            Self::X => Self::Z,
            Self::Z => Self::X,
        }
    }

    /// Picks the axis a wall of the given dimensions runs along.
    ///
    /// The wall's length is the larger of `width`/`depth`; ties resolve to `X`.
    #[must_use]
    pub fn of(width: f32, depth: f32) -> Self {
        if width >= depth { Self::X } else { Self::Z }
    }
}

/// Rectangular wall footprint definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WallDef {
    /// Saved trim attachment; omitted retains catalog-driven wall skirting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<TrimDef>,
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    #[serde(default)]
    pub height: Option<f32>,
    #[serde(default)]
    pub faces: HashMap<String, String>,
    /// Object-level material for this wall's length faces.
    /// `faces` overrides it per face; an omitted value keeps `defaults.wall`.
    /// Faces are named `north`/`south` on an X-axis wall and `west`/`east` on a
    /// Z-axis wall.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`] and for the faces that
    /// do not author their own in [`Self::face_shine`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Per-face shine overrides, keyed exactly like [`Self::faces`]. A face
    /// keeps [`Self::shine`], then the material's default, when it authors
    /// none.
    #[serde(default)]
    pub face_shine: HashMap<String, f32>,
    /// Cutouts (doors, windows, passages, vents) through this wall.
    #[serde(default)]
    pub openings: Vec<WallOpeningDef>,
}

impl WallDef {
    pub(in crate::engine::level) fn on_storey(&self, room: &RoomDef) -> bool {
        (room.floor_y - self.y).abs() <= WALL_SLICE_EPS
    }

    pub(in crate::engine::level) fn clearance_in(&self, room: &RoomDef, x: f32, z: f32) -> f32 {
        let base = if self.on_storey(room) {
            self.y
        } else if room.floor_y.is_finite() {
            room.floor_y
        } else {
            0.0
        };
        let clear = room.ceiling_y_at(x, z) - base;
        if clear.is_finite() && clear > 0.0 {
            clear
        } else {
            DEFAULT_CEILING_HEIGHT_M
        }
    }

    /// The wall's own length-face material reference, if it overrides
    /// `defaults.wall`.
    #[must_use]
    pub fn material_ref(&self) -> Option<MaterialRef<'_>> {
        self.material
            .as_deref()
            .map(|id| MaterialRef::with_shine(id, self.shine))
    }

    pub(crate) fn resolved_body<'a>(&'a self, fallback: MaterialRef<'a>) -> MaterialRef<'a> {
        fallback.layer(self.material.as_deref(), self.shine)
    }

    /// The material reference for one named length face.
    ///
    /// `faces` wins over the wall's own [`Self::material`], exactly as before.
    /// Shine resolves independently: the face's own `face_shine` wins; else the
    /// wall's `shine` applies to every face that draws the wall's own material
    /// (or falls back to the level default); a face with a different material
    /// keeps that material's default.
    #[must_use]
    pub fn face_ref<'a>(&'a self, name: &str, fallback: MaterialRef<'a>) -> MaterialRef<'a> {
        wall_segment::face_ref(
            name,
            self.resolved_body(fallback),
            &self.faces,
            &self.face_shine,
        )
    }

    #[must_use]
    pub fn resolved_height(&self, default_ceiling: f32) -> f32 {
        self.height.unwrap_or(default_ceiling)
    }

    /// The axis this wall's length runs along (the larger of width/depth).
    #[must_use]
    pub fn axis(&self) -> WallAxis {
        WallAxis::of(self.width.abs(), self.depth.abs())
    }

    /// Length of the wall's footprint along its length axis, in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        match self.axis() {
            WallAxis::X => self.width.abs(),
            WallAxis::Z => self.depth.abs(),
        }
    }

    /// Thickness of the wall across its length axis, in metres.
    #[must_use]
    pub fn thickness(&self) -> f32 {
        match self.axis() {
            WallAxis::X => self.depth.abs(),
            WallAxis::Z => self.width.abs(),
        }
    }

    /// Minimum (x, z) corner of the wall footprint.
    #[must_use]
    pub fn min_corner(&self) -> (f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.z.min(self.z + self.depth),
        )
    }

    /// World (x, z) point at local offset 0 along the wall's length axis.
    ///
    /// Offsets increase along +X or +Z from the min corner, and the thickness
    /// axis starts at its min coordinate too, so this is the min corner for
    /// both axes and matches the current face layout.
    #[must_use]
    pub fn length_origin(&self) -> (f32, f32) {
        self.min_corner()
    }
}

/// Installed material for the horizontally ribbed wall-window preset.
pub const RIBBED_WINDOW_GLASS: &str = "core:glass_window_ribbed_01";

/// The rib profile belongs to the pane, independent of wear on its surface.
pub fn is_ribbed_window_glass(id: &str) -> bool {
    matches!(
        id,
        RIBBED_WINDOW_GLASS | "core:glass_window_ribbed_01_damaged_1"
    )
}

/// Per-pane diffusion in whole percent, independent of the glazing material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8")]
pub struct GlassFrosting(u8);

impl GlassFrosting {
    pub const MAX: u8 = 100;

    #[must_use]
    pub const fn percent(self) -> u8 {
        self.0
    }

    #[must_use]
    pub fn unit(self) -> f32 {
        f32::from(self.0) / f32::from(Self::MAX)
    }
}

impl TryFrom<u8> for GlassFrosting {
    type Error = &'static str;

    fn try_from(percent: u8) -> Result<Self, Self::Error> {
        if percent <= Self::MAX {
            Ok(Self(percent))
        } else {
            Err("Glass frosting must be a whole percent from 0 to 100")
        }
    }
}

/// Agreement of a rectangular aperture with its authored extents.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum OpeningFit {
    Missing,
    Partial,
    Full,
}

/// A cutout through a wall's thickness: doorway, window, passage, vent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WallOpeningDef {
    /// Level-owned Zombie Horde designation on this specific opening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub horde_entry: Option<zombie_horde::WindowEntry>,
    #[serde(default, skip_serializing_if = "OpeningShape::is_rectangle")]
    pub shape: OpeningShape,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recess: Option<construction::RecessDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surround: Option<construction::SurroundDef>,
    /// Opening type: "door", "window", "passage" or "vent". An unknown kind loads
    /// as a generic opening, so a future kind never breaks an older fixture.
    #[serde(default = "default_opening_kind")]
    pub kind: String,
    /// Distance in metres along the wall's length axis from the wall's length origin to the opening's near edge.
    pub offset: f32,
    pub width: f32,
    pub height: f32,
    /// Height of the opening's bottom edge above the wall's base (wall.y). 0.0 = walk-through doorway.
    #[serde(default)]
    pub sill: f32,
    /// Optional surface material that fills the opening with a pane: the level's
    /// way to put **actual glass** in a window instead of leaving a hole.
    ///
    /// The value is an ordinary material id, so the pane's colour, dirt,
    /// roughness, sheen and translucency are the material's, not the opening's
    /// (`"glass": "core:glass_window_dirty_01"`). An opening without `glass` is
    /// a bare hole.
    #[serde(default)]
    pub glass: Option<String>,
    /// Per-surface shine override for [`Self::glass`]'s material.
    #[serde(default)]
    pub glass_shine: Option<f32>,
    /// An unset value keeps the preset appearance. Explicit zero removes diffusion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass_frosting: Option<GlassFrosting>,
    /// Whether the glazed opening physically blocks the player.
    ///
    /// Rendering and collision are independent: a `blend` glass draws
    /// transparently in the translucent pass, and this flag decides whether the
    /// pane is also a solid slab. `true` requires [`Self::glass`] — an
    /// invisible solid barrier is a wall, not an opening. The shipped maps mark
    /// windows and glass walls `solid: true`; a purely decorative pane authors
    /// `false` (the default).
    #[serde(default)]
    pub solid: bool,
}

pub const MIN_WALL_ARCH_WIDTH: f32 = 1.2;

fn default_opening_kind() -> String {
    "door".into()
}

impl WallOpeningDef {
    /// Rectangular leaves and elevator fronts require a flat opening.
    #[must_use]
    pub fn accepts_door_leaf(&self) -> bool {
        self.is_door() && self.shape == OpeningShape::Rectangle
    }

    /// Clear height above the sill at a wall offset. The arch uses narrow
    /// columns so the visible wall and its box-based collision and occlusion
    /// share the same contour.
    #[must_use]
    pub fn clearance_at(&self, offset: f32) -> f32 {
        facet_at(
            &self.shape.facets(self.offset, self.width, self.height),
            offset,
        )
        .map_or(self.height, |facet| facet.height_at(offset))
    }

    /// Absolute Y of the opening's bottom edge for a wall based at `base_y`.
    #[must_use]
    pub fn bottom(&self, base_y: f32) -> f32 {
        base_y + self.sill
    }

    /// Absolute Y of the opening's top edge for a wall based at `base_y`.
    #[must_use]
    pub fn top(&self, base_y: f32) -> f32 {
        base_y + self.sill + self.height
    }

    /// Offset of the opening's far edge along the wall's length axis.
    #[must_use]
    pub fn end(&self) -> f32 {
        self.offset + self.width
    }

    /// True when the opening reaches the wall base (walk-through doorway).
    #[must_use]
    pub fn reaches_floor(&self) -> bool {
        self.sill <= 1e-3
    }

    /// True for walk-through openings ("door" and "passage").
    #[must_use]
    pub fn is_door(&self) -> bool {
        self.recess.is_none() && (self.kind == "door" || self.kind == "passage")
    }

    /// The material id of the pane filling this opening, if it authors one.
    ///
    /// A blank or whitespace-only id is treated as "no glass" rather than as an
    /// unresolved material, so an empty string cannot paint the diagnostic
    /// pattern across a window.
    #[must_use]
    pub fn glass_material(&self) -> Option<&str> {
        self.glass
            .as_deref()
            .map(str::trim)
            .filter(|glass| !glass.is_empty())
    }

    /// The pane's material reference, with its optional shine override.
    #[must_use]
    pub fn glass_ref(&self) -> Option<MaterialRef<'_>> {
        self.glass_material()
            .map(|id| MaterialRef::with_shine(id, self.glass_shine))
    }
}

// ---------------------------------------------------------------------------
// Generic architectural pieces
// ---------------------------------------------------------------------------
//
// Half walls, columns, archways, guardrails, thresholds and baseboards are
// theme-independent architecture: each one is a small solid or trim piece whose
// surfaces are ordinary material ids, so a level draws it with whatever
// materials it already uses. They carry no built-in textures of their own.

/// A reusable half-height wall: a solid rectangular knee wall with its own
/// length-face, end and cap materials.
///
/// The footprint is placed by its **minimum corner** exactly like a wall, and
/// `height` is authored (a half wall without a height has no meaning). The
/// piece is a real solid. It blocks the player, casts shadows and draws
/// a capped top, which is what makes it usable as a partition, a kitchen
/// division, a stair-landing parapet or a planter edge. It is deliberately
/// theme-independent: give it a Home wallpaper, an office panel or an
/// industrial metal by naming the material.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HalfWallDef {
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Height above the piece's base, in metres.
    pub height: f32,
    /// Absolute world Y of the base. Omitted means the walkable floor under the
    /// footprint's centre.
    #[serde(default)]
    pub y: Option<f32>,
    /// Length-face material id; falls back to `defaults.wall`.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// The two short end faces' material id; falls back to [`Self::material`].
    #[serde(default)]
    pub end_material: Option<String>,
    /// Per-surface shine override for [`Self::end_material`].
    #[serde(default)]
    pub end_shine: Option<f32>,
    /// Top cap material id; falls back to [`Self::material`].
    #[serde(default)]
    pub cap_material: Option<String>,
    /// Per-surface shine override for [`Self::cap_material`].
    #[serde(default)]
    pub cap_shine: Option<f32>,
}

impl HalfWallDef {
    /// Footprint `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }

    /// The axis the piece's length runs along: the longer of width/depth.
    #[must_use]
    pub fn axis(&self) -> WallAxis {
        WallAxis::of(self.width.abs(), self.depth.abs())
    }

    /// Length along [`Self::axis`], in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        match self.axis() {
            WallAxis::X => self.width.abs(),
            WallAxis::Z => self.depth.abs(),
        }
    }

    /// Thickness across the length axis, in metres.
    #[must_use]
    pub fn thickness(&self) -> f32 {
        match self.axis() {
            WallAxis::X => self.depth.abs(),
            WallAxis::Z => self.width.abs(),
        }
    }

    /// World Y of the piece's base, resolved against the level's floors when
    /// the level does not author one.
    #[must_use]
    pub fn base_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        if let Some(y) = self.y.filter(|value| value.is_finite()) {
            return y;
        }
        let (x0, x1, z0, z1) = self.bounds();
        surfaces
            .floor_y_at(f32::midpoint(x0, x1), f32::midpoint(z0, z1))
            .unwrap_or(0.0)
    }

    /// Length-face finish, including a shine override on the inherited wall material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// End-face material reference: its own, else the length faces'.
    #[must_use]
    pub fn end_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.end_material.as_deref(), self.end_shine)
    }

    /// Cap material reference: its own, else the length faces'.
    #[must_use]
    pub fn cap_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.cap_material.as_deref(), self.cap_shine)
    }

    /// The piece's solid box, if its dimensions are usable.
    #[must_use]
    pub fn solid_box(&self, surfaces: &LevelSurfaces<'_>) -> Option<ArchitectureBox> {
        let (x0, x1, z0, z1) = self.bounds();
        if !self.height.is_finite() || self.height <= 0.0 {
            return None;
        }
        let base = self.base_y(surfaces);
        ArchitectureBox::from_corners([x0, base, z0], [x1, base + self.height, z1])
    }
}

/// Default segment count for a full circle.
pub const ROUND_SEGMENTS_DEFAULT: u32 = 24;
/// Fewest segments a round primitive may declare.
pub const ROUND_SEGMENTS_MIN: u32 = 3;
/// Most segments a round primitive may declare.
pub const ROUND_SEGMENTS_MAX: u32 = 128;
/// Default wall thickness of an arc wall, in metres.
pub const DEFAULT_ARC_WALL_THICKNESS_M: f32 = 0.3;
/// Default sweep of an arc wall, in degrees.
pub const DEFAULT_ARC_SWEEP_DEGREES: f32 = 90.0;
/// Minimum number of axis-aligned collision boxes per rendered chord.
///
/// Subdivide the straight chords to limit the overreach of diagonal
/// axis-aligned boxes. The authored segment count stays unchanged.
pub const ARC_COLLISION_STEPS: usize = 4;

/// Hard ceiling on the number of arc walls a level may define.
///
/// Raised to 4000 from 1000: an arc wall is tessellated into at most
/// [`ROUND_SEGMENTS_MAX`] quads per band and is
/// otherwise ordinary static geometry, so the count bound is the same kind of
/// authoring budget as the wall cap.
pub const MAX_LEVEL_ARC_WALLS: u64 = 4_000;

/// World `(x, z)` of a point at `angle_degrees` around `(origin_x, origin_z)`.
///
/// The angle uses the level's compass yaw convention: `0` points −Z (north)
/// from the origin, `+90` points +X (east), `+180` +Z (south). Increasing
/// angles therefore sweep north → east → south → west seen from above.
#[must_use]
pub fn round_point(origin_x: f32, origin_z: f32, radius: f32, angle_degrees: f32) -> (f32, f32) {
    let radians = angle_degrees.to_radians();
    (
        radius.mul_add(radians.sin(), origin_x),
        (-radius).mul_add(radians.cos(), origin_z),
    )
}

/// The segment count a round primitive resolves to.
///
/// The authored count when it is inside the supported range, otherwise a
/// default that follows the sweep so a small arc stays cheap and a full ring
/// stays smooth.
#[must_use]
pub fn round_segments_for(sweep_degrees: f32, authored: Option<u32>) -> u32 {
    if let Some(segments) = authored
        && (ROUND_SEGMENTS_MIN..=ROUND_SEGMENTS_MAX).contains(&segments)
    {
        return segments;
    }
    let sweep = if sweep_degrees.is_finite() {
        sweep_degrees.abs()
    } else {
        360.0
    };
    let fraction = sweep / 360.0;
    let desired = fraction.mul_add(
        f32::from(u16::try_from(ROUND_SEGMENTS_DEFAULT).unwrap_or(u16::MAX)),
        0.0,
    );
    let max = f32::from(u16::try_from(ROUND_SEGMENTS_MAX).unwrap_or(u16::MAX));
    let count = clamped_ceil_u64(desired, max);
    u32::try_from(count.clamp(u64::from(ROUND_SEGMENTS_MIN), u64::from(ROUND_SEGMENTS_MAX)))
        .unwrap_or(ROUND_SEGMENTS_DEFAULT)
}

/// A data-authored arc wall: a curved wall slab on a circular plan.
///
/// The piece is placed by the **centre of its circle** (`x`, `z`), like a
/// pillar, and spans `start_degrees` .. `start_degrees + sweep_degrees` around
/// that centre at the **centreline radius**. Its solid is the ring between
/// `radius - thickness/2` and `radius + thickness/2`, `height` metres above its
/// base. Any catalog material id may be named; the inner face (concave, facing
/// the circle's centre), the outer face (convex), the top/bottom caps and the
/// two radial ends each take their own optional override, all falling back to
/// `material`.
///
/// The resolved segments form the visible and shadow geometry. Collision
/// uses the matching segment boxes from [`ArcWallDef::collision_boxes`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArcWallDef {
    /// Saved trim attachment; omitted leaves the primitive undecorated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<TrimDef>,
    /// World X of the arc circle's centre.
    pub x: f32,
    /// World Z of the arc circle's centre.
    pub z: f32,
    /// Centreline radius, in metres (`> 0`).
    pub radius: f32,
    /// Absolute world Y of the wall base. Omitted means the walkable floor
    /// under the arc's mid-span centreline point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    /// Wall thickness across the ring, in metres (`> 0`, `< 2 × radius`).
    #[serde(default = "default_arc_wall_thickness")]
    pub thickness: f32,
    /// Height above the base; omitted follows the local ceiling at every
    /// segment, exactly like a wall without an authored height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    /// Compass angle of the wall's first end, in degrees (0 = north, +90 =
    /// east).
    #[serde(default)]
    pub start_degrees: f32,
    /// Signed sweep around the circle in degrees; positive sweeps
    /// north → east → south → west. Non-zero, at most 360.
    #[serde(default = "default_arc_sweep_degrees")]
    pub sweep_degrees: f32,
    /// Tessellation across the whole sweep; defaults to a 24-segment full
    /// circle scaled to the sweep. Between 3 and 128 when authored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segments: Option<u32>,
    /// Face material for both length faces, the caps and the ends; falls back
    /// to `defaults.wall`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shine: Option<f32>,
    /// Material of the concave inner face; falls back to [`Self::material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_material: Option<String>,
    /// Per-surface shine override for [`Self::inner_material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_shine: Option<f32>,
    /// Material of the convex outer face; falls back to [`Self::material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_material: Option<String>,
    /// Per-surface shine override for [`Self::outer_material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outer_shine: Option<f32>,
    /// Material of the top cap; falls back to [`Self::material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_material: Option<String>,
    /// Per-surface shine override for [`Self::cap_material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_shine: Option<f32>,
    /// Material of the two radial ends; falls back to [`Self::material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_material: Option<String>,
    /// Per-surface shine override for [`Self::end_material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_shine: Option<f32>,
}

const fn default_arc_wall_thickness() -> f32 {
    DEFAULT_ARC_WALL_THICKNESS_M
}

const fn default_arc_sweep_degrees() -> f32 {
    DEFAULT_ARC_SWEEP_DEGREES
}

/// The shared radial edge of two consecutive straight wall segments.
/// On a closed ring the final station repeats the first position but
/// reaches the end of the full sweep for continuous texture coordinates.
#[derive(Clone, Copy)]
pub struct ArcStation {
    pub fraction: f32,
    pub inner: (f32, f32),
    pub outer: (f32, f32),
    pub centre: (f32, f32),
    pub top: f32,
}

/// Round a chord strip outwards only where storing its exact extremum
/// would shrink it. A one-ulp gap can exceed contact slack far from zero.
fn arc_bound(value: glam::DVec3, upper: bool) -> [f32; 3] {
    let mut result = value.as_vec3().to_array();
    for (coordinate, exact) in result.iter_mut().zip(value.to_array()) {
        if upper && f64::from(*coordinate) < exact {
            *coordinate = coordinate.next_up();
        } else if !upper && f64::from(*coordinate) > exact {
            *coordinate = coordinate.next_down();
        }
    }
    result
}

impl ArcWallDef {
    /// Radius of the concave face.
    #[must_use]
    pub const fn inner_radius(&self) -> f32 {
        self.thickness.mul_add(-0.5, self.radius)
    }

    /// Radius of the convex face.
    #[must_use]
    pub const fn outer_radius(&self) -> f32 {
        self.thickness.mul_add(0.5, self.radius)
    }

    /// Segment count this arc resolves to.
    #[must_use]
    pub fn resolved_segments(&self) -> u32 {
        round_segments_for(self.sweep_degrees, self.segments)
    }

    /// True when the arc closes on itself: a full ring with no radial ends.
    #[must_use]
    pub fn is_full_ring(&self) -> bool {
        self.sweep_degrees.is_finite() && self.sweep_degrees.abs() >= 360.0 - 1.0e-3
    }

    /// World `(x, z)` of the centreline at `fraction` of the sweep.
    #[must_use]
    pub fn centreline_point(&self, fraction: f32) -> (f32, f32) {
        let angle = self
            .sweep_degrees
            .mul_add(fraction.clamp(0.0, 1.0), self.start_degrees);
        round_point(self.x, self.z, self.radius, angle)
    }

    /// World Y of the base, resolved against the level's floors when the level
    /// does not author one.
    #[must_use]
    pub fn base_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        if let Some(y) = self.y.filter(|value| value.is_finite()) {
            return y;
        }
        let (x, z) = self.centreline_point(0.5);
        surfaces.floor_y_at(x, z).unwrap_or(0.0)
    }

    /// World Y of the wall's top at `(x, z)`: the authored height, else the
    /// local ceiling, with the historical fallback height when the ceiling is
    /// unusable.
    #[must_use]
    pub fn top_y_at(&self, surfaces: &LevelSurfaces<'_>, x: f32, z: f32) -> f32 {
        self.top_from(self.base_y(surfaces), surfaces, x, z)
    }

    fn top_from(&self, base: f32, surfaces: &LevelSurfaces<'_>, x: f32, z: f32) -> f32 {
        if let Some(height) = self
            .height
            .filter(|value| value.is_finite() && *value > 0.0)
        {
            return base + height;
        }
        let ceiling = surfaces.ceiling_y_at(x, z);
        if ceiling.is_finite() && ceiling > base {
            ceiling
        } else {
            base + DEFAULT_CEILING_HEIGHT_M
        }
    }

    pub(crate) fn stations<'a>(
        &'a self,
        surfaces: &'a LevelSurfaces<'_>,
    ) -> impl DoubleEndedIterator<Item = ArcStation> + 'a {
        let count = self.resolved_segments();
        let divisor = f32::from(u16::try_from(count).unwrap_or(u16::MAX));
        let base = self.base_y(surfaces);
        (0..=count).map(move |index| {
            let fraction = f32::from(u16::try_from(index).unwrap_or(u16::MAX)) / divisor;
            let angle = if index == count && self.is_full_ring() {
                self.start_degrees
            } else {
                self.sweep_degrees.mul_add(fraction, self.start_degrees)
            };
            let point = |radius| round_point(self.x, self.z, radius, angle);
            let centre = point(self.radius);
            ArcStation {
                fraction,
                inner: point(self.inner_radius()),
                outer: point(self.outer_radius()),
                centre,
                top: self.top_from(base, surfaces, centre.0, centre.1),
            }
        })
    }

    pub(crate) fn chords<'a>(
        &'a self,
        surfaces: &'a LevelSurfaces<'_>,
    ) -> impl Iterator<Item = [ArcStation; 2]> + 'a {
        let mut ends = self.stations(surfaces);
        let first = ends.next();
        ends.scan(first, |previous, end| {
            previous.replace(end).map(|start| [start, end])
        })
    }

    /// A coarse, oblique chord can put the corner of a box well inside a
    /// neighbouring doorway. Retain the four original strips, bisecting
    /// them until each accounts for at most two degrees of sweep. This
    /// only interpolates straight lines and never exceeds the existing
    /// 128 segments × 4 boxes per arc limit.
    fn chord_strips(&self) -> usize {
        let count = usize::try_from(self.resolved_segments()).unwrap_or(usize::MAX);
        let limit = usize::try_from(ROUND_SEGMENTS_MAX)
            .unwrap_or(0)
            .saturating_mul(ARC_COLLISION_STEPS);
        let mut strips = ARC_COLLISION_STEPS;
        while count.saturating_mul(strips).saturating_mul(2) <= limit {
            let total = count.saturating_mul(strips);
            if self.sweep_degrees.abs() <= 2.0 * f32::from(u16::try_from(total).unwrap_or(u16::MAX))
            {
                break;
            }
            strips = strips.saturating_mul(2);
        }
        strips
    }

    /// Each box bounds a strip between the actual chord endpoints. Include
    /// the top cap's inner-start to outer-end diagonal: a varying roof on a
    /// tapered strip can make the two triangles non-coplanar.
    #[must_use]
    pub fn collision_boxes(&self, surfaces: &LevelSurfaces<'_>) -> Vec<ArchitectureBox> {
        let base = self.base_y(surfaces);
        let strips = self.chord_strips();
        let mut boxes = Vec::with_capacity(
            usize::try_from(self.resolved_segments())
                .unwrap_or(0)
                .saturating_mul(strips),
        );
        let steps = f64::from(u16::try_from(strips).unwrap_or(u16::MAX));
        for [start, end] in self.chords(surfaces) {
            let point = |(x, z), y| glam::Vec3::new(x, y, z).as_dvec3();
            let inside = point(start.inner, start.top);
            let outside = point(start.outer, start.top);
            let far_inside = point(end.inner, end.top);
            let far_outside = point(end.outer, end.top);
            let mut previous = [inside, outside, inside];
            for step in 1..=strips {
                let t = f64::from(u16::try_from(step).unwrap_or(u16::MAX)) / steps;
                let next = [
                    inside.lerp(far_inside, t),
                    outside.lerp(far_outside, t),
                    inside.lerp(far_outside, t),
                ];
                let vertices = previous.into_iter().chain(next);
                let mut low = vertices.clone().fold(previous[0], glam::DVec3::min);
                low.y = f64::from(base);
                let high = vertices.fold(low, glam::DVec3::max);
                if let Some(bounds) =
                    ArchitectureBox::from_corners(arc_bound(low, false), arc_bound(high, true))
                {
                    boxes.push(bounds);
                }
                previous = next;
            }
        }
        boxes
    }

    /// Material reference of the inner (concave) face.
    #[must_use]
    pub fn inner_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.inner_material.as_deref(), self.inner_shine)
    }

    /// Material reference of the outer (convex) face.
    #[must_use]
    pub fn outer_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.outer_material.as_deref(), self.outer_shine)
    }

    /// Material reference of the top cap.
    #[must_use]
    pub fn cap_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.cap_material.as_deref(), self.cap_shine)
    }

    /// Material reference of the radial ends.
    #[must_use]
    pub fn end_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.end_material.as_deref(), self.end_shine)
    }

    /// Body finish, including a shine override on the inherited wall material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
    }
}
