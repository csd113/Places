//! Architectural solids, columns, pillars, archways, guardrails and trim.

use crate::engine::collision::WallAabb;
use crate::engine::level::{
    DEFAULT_CEILING_HEIGHT_M, LevelDefaults, LevelSurfaces, MaterialRef, WallAxis,
    clamped_ceil_u64, round_point, round_segments_for,
};
use serde::{Deserialize, Serialize};

/// One solid axis-aligned architectural box, in world coordinates.
///
/// Half walls, columns, archway piers, headers and guardrails use these
/// bounds for collision. Their emitted geometry provides light visibility.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArchitectureBox {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl ArchitectureBox {
    /// A box from two corners, normalised so `min` is the low corner.
    #[must_use]
    pub fn from_corners(a: [f32; 3], b: [f32; 3]) -> Option<Self> {
        if !a.iter().chain(b.iter()).all(|value| value.is_finite()) {
            return None;
        }
        let min = [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2])];
        let max = [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2])];
        if max[0] <= min[0] || max[1] <= min[1] || max[2] <= min[2] {
            return None;
        }
        Some(Self { min, max })
    }

    /// The box as a collision box.
    #[must_use]
    pub const fn to_wall_aabb(&self) -> WallAabb {
        // Preserve the producer's outward-rounded ends. Subtracting
        // then adding a distant origin can round the far face inwards.
        WallAabb {
            min_x: self.min[0],
            max_x: self.max[0],
            min_y: self.min[1],
            max_y: self.max[1],
            min_z: self.min[2],
            max_z: self.max[2],
            step_up: 0.0,
            oriented: None,
        }
    }
}

/// Default height of a guardrail's top rail above its base line, in metres.
pub const GUARDRAIL_DEFAULT_HEIGHT_M: f32 = 1.0;
/// Default spacing between guardrail posts, in metres.
pub const GUARDRAIL_DEFAULT_POST_SPACING_M: f32 = 1.2;
/// Vertical size of a guardrail's top rail, in metres.
pub const GUARDRAIL_RAIL_THICKNESS_M: f32 = 0.045;
/// Across-the-run width of a guardrail's rails, in metres.
pub const GUARDRAIL_RAIL_WIDTH_M: f32 = 0.07;
/// Height of the guardrail's lower rail's top edge above its base line, in m.
pub const GUARDRAIL_MIDRAIL_TOP_M: f32 = 0.33;
/// Vertical size of a guardrail's lower rail, in metres.
pub const GUARDRAIL_MIDRAIL_THICKNESS_M: f32 = 0.03;
/// Square section of a guardrail post, in metres.
///
/// Deliberately slimmer than [`GUARDRAIL_RAIL_WIDTH_M`] so a post's sides never
/// lie in the same plane as the rail they carry.
pub const GUARDRAIL_POST_SIZE_M: f32 = 0.06;

/// Default height of a baseboard above its base line, in metres.
pub const BASEBOARD_DEFAULT_HEIGHT_M: f32 = 0.09;
/// Default thickness (how far a baseboard stands proud of the wall), in metres.
pub const BASEBOARD_DEFAULT_THICKNESS_M: f32 = 0.018;
/// Default height of a threshold strip above the floor, in metres.
pub const THRESHOLD_DEFAULT_HEIGHT_M: f32 = 0.012;
/// Default width of a threshold strip across the doorway, in metres.
pub const THRESHOLD_DEFAULT_THICKNESS_M: f32 = 0.06;

/// A reusable square or rectangular column: a solid post with a selectable
/// body material and an optional cap.
///
/// Place by minimum corner like a wall. With `height` omitted the post runs
/// from its base to the local clear ceiling, and its top cap is skipped when it
/// meets the ceiling exactly (so a full-height column never z-fights the
/// ceiling plane); author a smaller `height` for a post with a visible capital.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnDef {
    /// Saved trim attachment; omitted leaves the primitive undecorated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<TrimDef>,
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Height above the base; omitted means the local clear ceiling height.
    #[serde(default)]
    pub height: Option<f32>,
    /// Absolute world Y of the base. Omitted means the walkable floor under the
    /// footprint's centre.
    #[serde(default)]
    pub y: Option<f32>,
    /// Body material id; falls back to `defaults.wall`.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Top cap material id; falls back to [`Self::material`].
    #[serde(default)]
    pub cap_material: Option<String>,
    /// Per-surface shine override for [`Self::cap_material`].
    #[serde(default)]
    pub cap_shine: Option<f32>,
}

impl ColumnDef {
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

    /// World Y of the post's top: the authored height, else the local clear
    /// ceiling.
    #[must_use]
    pub fn top_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        let base = self.base_y(surfaces);
        if let Some(height) = self
            .height
            .filter(|value| value.is_finite() && *value > 0.0)
        {
            return base + height;
        }
        let (x0, x1, z0, z1) = self.bounds();
        let (x, z) = (f32::midpoint(x0, x1), f32::midpoint(z0, z1));
        let ceiling = surfaces.ceiling_y_at(x, z);
        if ceiling.is_finite() && ceiling > base {
            ceiling
        } else {
            base + DEFAULT_CEILING_HEIGHT_M
        }
    }

    /// Body finish, including a shine override on the inherited wall material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// Cap material reference: its own, else the body's.
    #[must_use]
    pub fn cap_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.cap_material.as_deref(), self.cap_shine)
    }

    /// The piece's solid box, if its dimensions are usable.
    #[must_use]
    pub fn solid_box(&self, surfaces: &LevelSurfaces<'_>) -> Option<ArchitectureBox> {
        let (x0, x1, z0, z1) = self.bounds();
        let base = self.base_y(surfaces);
        let top = self.top_y(surfaces);
        ArchitectureBox::from_corners([x0, base, z0], [x1, top, z1])
    }
}

// ---------------------------------------------------------------------------
// Round architecture: arc walls and circular pillars
// ---------------------------------------------------------------------------

/// How many concentric radial bands a circular pillar's collision ring is
/// split into.
///
/// One axis-aligned box per rendered segment sub-step per band, so the
/// collision and occluder silhouette follows the tessellated polygon instead
/// of spanning a full-width row. Together the bands cover the whole disc (the
/// innermost starts at the centre), which is what supports a player standing
/// anywhere on the cap, while every box stays within the polygon's own sagitta
/// of the circle at the rim.
pub const PILLAR_COLLISION_BANDS: usize = 2;
/// Largest angular span one pillar collision box may cover, in degrees.
///
/// A single axis-aligned box around a wedge over-covers at the box's diagonal
/// corners: the corner that combines one boundary's greatest X extent with the
/// other's greatest Z extent reaches about `radius * (1 + 0.0086 * span)` at
/// 45 degrees. Keeping every sub-step at no more than three degrees bounds
/// that slack to under three percent of the radius — tighter than the row
/// decomposition it replaced — and never emits more than a couple of hundred
/// boxes per pillar whatever the tessellation.
pub const PILLAR_COLLISION_MAX_SPAN_DEGREES: f32 = 3.0;

/// Hard ceiling on the number of circular pillars a level may define.
///
/// Raised to 8000 from 2000, matching the column budget: a pillar is a
/// tessellated round body with a bounded per-primitive segment count, so the
/// count is an authoring bound, not a per-frame cost.
pub const MAX_LEVEL_PILLARS: u64 = 8_000;

/// A solid circular pillar with a polygonal silhouette. The same segment
/// count governs the rendered wall, shadow silhouette and collision boxes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PillarDef {
    /// Saved trim attachment; omitted leaves the primitive undecorated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<TrimDef>,
    /// World X of the pillar's centre.
    pub x: f32,
    /// World Z of the pillar's centre.
    pub z: f32,
    /// Solid radius, in metres (`> 0`).
    pub radius: f32,
    /// Absolute world Y of the base. Omitted means the walkable floor under
    /// the centre.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    /// Height above the base; omitted means the local clear ceiling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    /// Tessellation of the full circle; defaults to
    /// [`ROUND_SEGMENTS_DEFAULT`](crate::engine::level::ROUND_SEGMENTS_DEFAULT). Between 3 and 128 when authored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segments: Option<u32>,
    /// Body material id; falls back to `defaults.wall`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shine: Option<f32>,
    /// Top cap material id; falls back to [`Self::material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_material: Option<String>,
    /// Per-surface shine override for [`Self::cap_material`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_shine: Option<f32>,
}

impl PillarDef {
    /// Segment count this pillar resolves to.
    #[must_use]
    pub fn resolved_segments(&self) -> u32 {
        round_segments_for(360.0, self.segments)
    }

    /// The rendered polygon's world `(x, z)` vertices, in sweep order.
    #[must_use]
    pub fn polygon_points(&self) -> Vec<(f32, f32)> {
        let segments = self.resolved_segments();
        let count = f32::from(u16::try_from(segments).unwrap_or(u16::MAX));
        (0..segments)
            .map(|index| {
                let index_f = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
                let angle = 360.0 * (index_f / count);
                round_point(self.x, self.z, self.radius, angle)
            })
            .collect()
    }

    /// World Y of the base, resolved against the level's floors when the level
    /// does not author one.
    #[must_use]
    pub fn base_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        if let Some(y) = self.y.filter(|value| value.is_finite()) {
            return y;
        }
        surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0)
    }

    /// World Y of the pillar's top: the authored height, else the local clear
    /// ceiling.
    #[must_use]
    pub fn top_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        let base = self.base_y(surfaces);
        if let Some(height) = self
            .height
            .filter(|value| value.is_finite() && *value > 0.0)
        {
            return base + height;
        }
        let ceiling = surfaces.ceiling_y_at(self.x, self.z);
        if ceiling.is_finite() && ceiling > base {
            ceiling
        } else {
            base + DEFAULT_CEILING_HEIGHT_M
        }
    }

    /// Conservative collision boxes for the rendered pillar segments.
    #[must_use]
    pub fn collision_boxes(&self, surfaces: &LevelSurfaces<'_>) -> Vec<ArchitectureBox> {
        let points = self.polygon_points();
        let len = points.len();
        if len < 3 {
            return Vec::new();
        }
        let base = self.base_y(surfaces);
        let top = self.top_y(surfaces);
        let segments = self.resolved_segments();
        let count = f32::from(u16::try_from(segments).unwrap_or(u16::MAX));
        let band_count = f32::from(u16::try_from(PILLAR_COLLISION_BANDS).unwrap_or(u16::MAX));
        // A whole segment spans `360 / segments` degrees; each is split again
        // until every sub-step is at most `PILLAR_COLLISION_MAX_SPAN_DEGREES`.
        let segment_span = 360.0 / count;
        let steps = u32::try_from(clamped_ceil_u64(
            segment_span / PILLAR_COLLISION_MAX_SPAN_DEGREES,
            64.0,
        ))
        .unwrap_or(1)
        .max(1);
        let steps_f = f32::from(u16::try_from(steps).unwrap_or(u16::MAX));
        let mut boxes = Vec::with_capacity(
            len.saturating_mul(PILLAR_COLLISION_BANDS)
                .saturating_mul(usize::try_from(steps).unwrap_or(1)),
        );
        for (index, start) in points.iter().enumerate() {
            let next = if index.saturating_add(1) >= len {
                0
            } else {
                index.saturating_add(1)
            };
            let Some(end) = points.get(next) else {
                continue;
            };
            let index_f = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
            for step in 0..steps {
                let step_fraction = f32::from(u16::try_from(step).unwrap_or(u16::MAX));
                let fraction0 = (index_f + step_fraction / steps_f) / count;
                let fraction1 = (index_f + (step_fraction + 1.0) / steps_f) / count;
                let angle0 = 360.0 * fraction0;
                let angle1 = 360.0 * fraction1;
                let first_step = step == 0;
                let last_step = step.saturating_add(1) >= steps;
                for band in 0..PILLAR_COLLISION_BANDS {
                    let band_f = f32::from(u16::try_from(band).unwrap_or(u16::MAX));
                    let inner_radius = self.radius * (band_f / band_count);
                    let outer_radius = self.radius * ((band_f + 1.0) / band_count);
                    // The outermost band's first and last corners are exactly
                    // the polygon's own vertices, so the coverage test and the
                    // drawn edge agree to the last bit; interior sub-step
                    // boundaries reuse the same angles at both radii.
                    let outer = band.saturating_add(1) >= PILLAR_COLLISION_BANDS;
                    let corner_start = if outer && first_step {
                        *start
                    } else {
                        round_point(self.x, self.z, outer_radius, angle0)
                    };
                    let corner_end = if outer && last_step {
                        *end
                    } else {
                        round_point(self.x, self.z, outer_radius, angle1)
                    };
                    let inner_start = round_point(self.x, self.z, inner_radius, angle0);
                    let inner_end = round_point(self.x, self.z, inner_radius, angle1);
                    let corners = [inner_start, corner_start, corner_end, inner_end];
                    let min_x = corners
                        .iter()
                        .fold(f32::INFINITY, |low, corner| low.min(corner.0));
                    let max_x = corners
                        .iter()
                        .fold(f32::NEG_INFINITY, |high, corner| high.max(corner.0));
                    let min_z = corners
                        .iter()
                        .fold(f32::INFINITY, |low, corner| low.min(corner.1));
                    let max_z = corners
                        .iter()
                        .fold(f32::NEG_INFINITY, |high, corner| high.max(corner.1));
                    if let Some(boxed) =
                        ArchitectureBox::from_corners([min_x, base, min_z], [max_x, top, max_z])
                    {
                        boxes.push(boxed);
                    }
                }
            }
        }
        boxes
    }

    /// Body finish, including a shine override on the inherited wall material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// Cap material reference: its own, else the body's.
    #[must_use]
    pub fn cap_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.cap_material.as_deref(), self.cap_shine)
    }
}

/// A reusable archway: a wall block with a centred opening capped by an arch.
///
/// The footprint is the whole block (placed by minimum corner like a wall).
/// `opening_height` is the clear height at the **crown**, `arch_rise` how much
/// higher the crown is than the springing line where the arch leaves the jambs
/// (`arch_rise: 0` gives a flat lintel), and `height` the block's own height;
/// the block must be at least as tall as the opening.
///
/// The arch is drawn as a small number of flat segments — low-poly, smooth
/// enough to read as a curve and cheap enough for the renderer. Collision only
/// covers the two piers and the spandrel above the opening, so the opening is
/// never blocked and the player never catches on the curve.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchwayDef {
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Height of the block above its base, in metres.
    pub height: f32,
    /// Clear width of the opening, in metres.
    pub opening_width: f32,
    /// Clear height of the opening at its crown, in metres.
    pub opening_height: f32,
    /// Crown rise above the springing line, in metres; `0.0` is a flat lintel.
    #[serde(default)]
    pub arch_rise: f32,
    /// Absolute world Y of the base. Omitted means the walkable floor under the
    /// footprint's centre.
    #[serde(default)]
    pub y: Option<f32>,
    /// Face material id; falls back to `defaults.wall`.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Material for the reveals and the arch soffit; falls back to
    /// [`Self::material`].
    #[serde(default)]
    pub reveal_material: Option<String>,
    /// Per-surface shine override for [`Self::reveal_material`].
    #[serde(default)]
    pub reveal_shine: Option<f32>,
}

/// Number of flat segments the arch curve is approximated with.
pub const ARCHWAY_SEGMENTS: u32 = 8;

/// Smallest pier an archway must keep beside its opening, in metres.
pub const ARCHWAY_MIN_PIER_M: f32 = 0.08;

impl ArchwayDef {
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

    /// The axis the block's length runs along: the longer of width/depth.
    #[must_use]
    pub fn axis(&self) -> WallAxis {
        WallAxis::of(self.width.abs(), self.depth.abs())
    }

    /// Length of the block along [`Self::axis`], in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        match self.axis() {
            WallAxis::X => self.width.abs(),
            WallAxis::Z => self.depth.abs(),
        }
    }

    /// Thickness of the block across [`Self::axis`], in metres.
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

    /// Arch rise, sanitised to `0.0` for a flat lintel.
    #[must_use]
    pub const fn rise(&self) -> f32 {
        if self.arch_rise.is_finite() && self.arch_rise > 0.0 {
            self.arch_rise
        } else {
            0.0
        }
    }

    /// Clear height of the opening at the jambs, in metres.
    #[must_use]
    pub fn spring_height(&self) -> f32 {
        self.opening_height - self.rise()
    }

    /// Start and end of the opening along the block's length axis, measured
    /// from the minimum corner.
    #[must_use]
    pub fn opening_span(&self) -> (f32, f32) {
        let length = self.length();
        let half = self.opening_width * 0.5;
        let centre = length * 0.5;
        (centre - half, centre + half)
    }

    /// World `(x, z)` of the arch curve's crown at height offset `y`, for the
    /// segment boundary at run offset `along`.
    #[must_use]
    pub fn arch_height_at(&self, along: f32) -> f32 {
        let (start, end) = self.opening_span();
        let half = self.opening_width * 0.5;
        let rise = self.rise();
        if half <= 0.0 || rise <= 0.0 {
            return self.opening_height;
        }
        // A circular segment through the two springing points and the crown:
        // solving for the circle's rise above the chord gives the curve.
        let x = (along - f32::midpoint(start, end)).clamp(-half, half) / half;
        let shape = x.mul_add(-x, 1.0).max(0.0).sqrt();
        rise.mul_add(shape, self.spring_height())
    }

    /// Face finish, including a shine override on the inherited wall material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// Reveal/soffit material reference: its own, else the faces'.
    #[must_use]
    pub fn reveal_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.reveal_material.as_deref(), self.reveal_shine)
    }

    /// The solid boxes the archway contributes: one per pier, plus the
    /// spandrel above the opening.
    #[must_use]
    pub fn solid_boxes(&self, surfaces: &LevelSurfaces<'_>) -> Vec<ArchitectureBox> {
        let (x0, x1, z0, z1) = self.bounds();
        let base = self.base_y(surfaces);
        let top = base + self.height;
        let (open_start, open_end) = self.opening_span();
        let spring = base + self.spring_height();
        let mut boxes = Vec::with_capacity(3);
        // In length/across space: the first pier, the second pier and the
        // spandrel the arch leaves above the opening.
        let piers = [
            (0.0, open_start, base, top),
            (open_end, self.length(), base, top),
            (open_start, open_end, spring, top),
        ];
        for (start, end, bottom, ceiling) in piers {
            let piece_box = match self.axis() {
                WallAxis::X => {
                    ArchitectureBox::from_corners([x0 + start, bottom, z0], [x0 + end, ceiling, z1])
                }
                WallAxis::Z => {
                    ArchitectureBox::from_corners([x0, bottom, z0 + start], [x1, ceiling, z0 + end])
                }
            };
            if let Some(solid_piece) = piece_box {
                boxes.push(solid_piece);
            }
        }
        boxes
    }
}

/// A reusable guardrail or stair handrail with optional solid glass infill.
///
/// The rail runs along its own local `+X` axis from `(x, z)`, rotated by
/// `rotation_degrees` about Y (0 runs east, 90 north, 180 west, 270 south), and
/// `rise` slopes it for a staircase or ramp (`rise: 0` is a level landing
/// rail). It stands `height` tall with a top rail, a lower rail and square
/// posts at `post_spacing`, and it is solid: a guardrail is a barrier, so it
/// blocks the player rather than merely being drawn.
///
/// `material` is the rail timber and `post_material` the posts' (falling back
/// to the rail's). Nothing about the piece is residential: name a metal or
/// painted material and it is an industrial or office rail.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardrailDef {
    /// Additional world X/Z endpoints. Empty retains one numeric run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<[f32; 2]>,
    /// World X of the rail's start point.
    pub x: f32,
    /// World Z of the rail's start point.
    pub z: f32,
    /// Length of the run, in metres.
    pub length: f32,
    /// Yaw about Y in degrees; 0 runs east (+X).
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Height of the top rail's top edge above the base line, in metres.
    #[serde(default = "default_guardrail_height")]
    pub height: f32,
    /// Height change along the run, in metres (a stair or ramp rail). Omitted
    /// means the rail follows the walkable floor from its start point to its
    /// end point — a handrail beside a flight or ramp keeps a constant height
    /// above the sloped surface without the author having to compute the
    /// difference; author `rise` to override that line (a level rail on a
    /// slope, or a known rise).
    #[serde(default)]
    pub rise: Option<f32>,
    /// Distance between posts, in metres.
    #[serde(default = "default_post_spacing")]
    pub post_spacing: f32,
    /// Absolute world Y of the base line at the start point. Omitted means the
    /// walkable floor under the start point.
    #[serde(default)]
    pub y: Option<f32>,
    /// Rail material id; falls back to `defaults.wall`.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Post material id; falls back to [`Self::material`].
    #[serde(default)]
    pub post_material: Option<String>,
    /// Per-surface shine override for [`Self::post_material`].
    #[serde(default)]
    pub post_shine: Option<f32>,
    /// Optional translucent infill material. Omission retains the open rail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glass: Option<String>,
}

const fn default_guardrail_height() -> f32 {
    GUARDRAIL_DEFAULT_HEIGHT_M
}

const fn default_post_spacing() -> f32 {
    GUARDRAIL_DEFAULT_POST_SPACING_M
}

impl GuardrailDef {
    /// Direction of the run as a `(x, z)` unit vector.
    #[must_use]
    pub fn direction(&self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.cos(), -radians.sin())
    }

    /// Across-the-run direction as a `(x, z)` unit vector.
    #[must_use]
    pub fn across(&self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.sin(), radians.cos())
    }

    /// Signed rise as authored, sanitised to `0.0` for non-finite values.
    ///
    /// This is the authored override only; [`Self::resolved_rise`] is the value
    /// the geometry and collision use, which follows the floor when no rise is
    /// authored.
    #[must_use]
    pub const fn rise(&self) -> f32 {
        match self.rise {
            Some(rise) if rise.is_finite() => rise,
            _ => 0.0,
        }
    }

    /// The rise the rail actually runs with: the authored value, or the
    /// walkable floor's change from the start point to the end point.
    ///
    /// Following the floors is what makes the primitive usable as a handrail
    /// beside a staircase or a ramp: the rail's base line stays the walkable
    /// surface's own slope, so the top rail keeps a constant height above the
    /// nosings. A level rail on sloping ground authors `rise: 0.0` explicitly.
    #[must_use]
    pub fn resolved_rise(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        if self.rise.is_some() {
            return self.rise();
        }
        let (end_x, end_z) = self.point_at(1.0, 0.0);
        let start = surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0);
        let end = surfaces.floor_y_at(end_x, end_z).unwrap_or(start);
        let rise = end - start;
        if rise.is_finite() { rise } else { 0.0 }
    }

    /// Top-rail height, sanitised to the default.
    #[must_use]
    pub fn height(&self) -> f32 {
        if self.height.is_finite() && self.height > 0.0 {
            self.height
        } else {
            GUARDRAIL_DEFAULT_HEIGHT_M
        }
    }

    /// Post spacing, sanitised to the default.
    #[must_use]
    pub fn post_spacing(&self) -> f32 {
        if self.post_spacing.is_finite() && self.post_spacing > 0.0 {
            self.post_spacing
        } else {
            GUARDRAIL_DEFAULT_POST_SPACING_M
        }
    }

    /// World `(x, z)` of a point at run fraction `fraction`, offset across the
    /// run by `across` metres.
    #[must_use]
    pub fn point_at(&self, fraction: f32, across: f32) -> (f32, f32) {
        let (dx, dz) = self.direction();
        let (ax, az) = self.across();
        let along = self.length * fraction.clamp(0.0, 1.0);
        (
            dx.mul_add(along, ax.mul_add(across, self.x)),
            dz.mul_add(along, az.mul_add(across, self.z)),
        )
    }

    /// World Y of the base line at run fraction `fraction`.
    ///
    /// An authored `y` pins the start; an omitted one resolves the walkable
    /// floor under the start point, and an omitted `rise` follows the floor's
    /// change to the end point.
    #[must_use]
    pub fn base_y_at(&self, surfaces: &LevelSurfaces<'_>, fraction: f32) -> f32 {
        let base = self.base_y(surfaces);
        self.resolved_rise(surfaces)
            .mul_add(fraction.clamp(0.0, 1.0), base)
    }

    /// World Y of the base line at the run's start point, resolved against the
    /// level's floors when the level does not author one.
    #[must_use]
    pub fn base_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        if let Some(y) = self.y.filter(|value| value.is_finite()) {
            return y;
        }
        surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0)
    }

    /// Rail finish, including a shine override on the inherited wall material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// Post material reference: its own, else the rail's.
    #[must_use]
    pub fn post_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.material_ref(defaults)
            .layer(self.post_material.as_deref(), self.post_shine)
    }

    /// The barrier's solid box: the run's whole swept volume, from just below
    /// the base line to the top of the rail.
    #[must_use]
    pub fn solid_box(&self, surfaces: &LevelSurfaces<'_>) -> Option<ArchitectureBox> {
        let corners = [
            self.point_at(0.0, -GUARDRAIL_RAIL_WIDTH_M * 0.5),
            self.point_at(0.0, GUARDRAIL_RAIL_WIDTH_M * 0.5),
            self.point_at(1.0, -GUARDRAIL_RAIL_WIDTH_M * 0.5),
            self.point_at(1.0, GUARDRAIL_RAIL_WIDTH_M * 0.5),
        ];
        let (mut x0, mut x1, mut z0, mut z1) = (
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
        );
        for (x, z) in corners {
            x0 = x0.min(x);
            x1 = x1.max(x);
            z0 = z0.min(z);
            z1 = z1.max(z);
        }
        let base_low = self
            .base_y_at(surfaces, 0.0)
            .min(self.base_y_at(surfaces, 1.0));
        let base_high = self
            .base_y_at(surfaces, 0.0)
            .max(self.base_y_at(surfaces, 1.0));
        // Back the barrier a little below the base line so a player standing on
        // a lower floor still meets it.
        ArchitectureBox::from_corners(
            [x0, base_low - 0.2, z0],
            [x1, base_high + self.height(), z1],
        )
    }
}

/// A reusable floor threshold strip: the narrow transition piece between two
/// floor materials at a doorway.
///
/// It is a decorative strip, not architecture: it sits on the floor, is raised
/// by `height` (a centimetre or so) and takes a material of its own, so a
/// hardwood-to-carpet doorway has a real painted or wooden transition instead
/// of two floors meeting in a line. It deliberately carries **no collision**:
/// the player walks over it, and a trip-hazard collider under a doorway is
/// exactly the kind of decoration the movement code should ignore.
///
/// It is placed by its centre and runs along its own local `+X` axis, rotated
/// by `rotation_degrees` (0 runs east). Author `length` a few centimetres wider
/// than the opening so the strip's ends tuck into the jambs rather than
/// touching them face to face, and keep it over a level floor: the loader
/// rejects a threshold whose ends stand at different heights.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThresholdDef {
    pub x: f32,
    pub z: f32,
    /// Length along the strip's own axis, in metres.
    pub length: f32,
    /// Width across the strip (the doorway's depth direction), in metres.
    #[serde(default = "default_threshold_thickness")]
    pub thickness: f32,
    /// How far the strip stands above the floor, in metres.
    #[serde(default = "default_threshold_height")]
    pub height: f32,
    /// Yaw about Y in degrees; 0 runs east (+X).
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Absolute world Y of the strip's base. Omitted means the walkable floor
    /// under the strip's centre.
    #[serde(default)]
    pub y: Option<f32>,
    /// Strip material id; falls back to `defaults.floor`.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
}

const fn default_threshold_thickness() -> f32 {
    THRESHOLD_DEFAULT_THICKNESS_M
}

const fn default_threshold_height() -> f32 {
    THRESHOLD_DEFAULT_HEIGHT_M
}

impl ThresholdDef {
    /// Strip thickness, sanitised to the default.
    #[must_use]
    pub fn thickness(&self) -> f32 {
        if self.thickness.is_finite() && self.thickness > 0.0 {
            self.thickness
        } else {
            THRESHOLD_DEFAULT_THICKNESS_M
        }
    }

    /// Strip height above the floor, sanitised to the default.
    #[must_use]
    pub fn height(&self) -> f32 {
        if self.height.is_finite() && self.height > 0.0 {
            self.height
        } else {
            THRESHOLD_DEFAULT_HEIGHT_M
        }
    }

    /// Direction of the strip as a `(x, z)` unit vector.
    #[must_use]
    pub fn direction(&self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.cos(), -radians.sin())
    }

    /// Across-the-strip direction as a `(x, z)` unit vector.
    #[must_use]
    pub fn across(&self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.sin(), radians.cos())
    }

    /// World `(x, z)` at run offset `along` metres from the strip's centre and
    /// `across` metres across it.
    #[must_use]
    pub fn point_at_offset(&self, along: f32, across: f32) -> (f32, f32) {
        let (dx, dz) = self.direction();
        let (ax, az) = self.across();
        (
            dx.mul_add(along, ax.mul_add(across, self.x)),
            dz.mul_add(along, az.mul_add(across, self.z)),
        )
    }

    /// World `(x, z)` of a point at run fraction `fraction` (0 at the strip's
    /// centre, 1 at one end) and across offset `across`, in metres.
    #[must_use]
    pub fn point_at(&self, fraction: f32, across: f32) -> (f32, f32) {
        self.point_at_offset(self.length * fraction.clamp(0.0, 1.0), across)
    }

    /// World Y of the strip's base, resolved against the level's floors when
    /// the level does not author one.
    #[must_use]
    pub fn base_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        if let Some(y) = self.y.filter(|value| value.is_finite()) {
            return y;
        }
        surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0)
    }

    /// Strip finish, including a shine override on the inherited floor material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .floor_ref()
            .layer(self.material.as_deref(), self.shine)
    }
}

/// How a baseboard projects its ordinary tiling material.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaseboardUvProjection {
    /// Historical local wall/trim coordinates; default for every existing run.
    #[default]
    Wall,
    /// World floor X/Z coordinates, unfolded into the room by the height
    /// above the adjacent walkable floor. All profile bands and face edges share this mapping.
    FloorFold,
}

/// A reusable baseboard / skirting run: a thin trim board along the bottom of a
/// wall.
///
/// It runs along its own local `+X` axis from `(x, z)`, rotated by
/// `rotation_degrees` (0 runs east, 90 north, 180 west, 270 south), stands
/// `height` tall and `thickness` proud of the wall plane it is placed against.
/// It carries **no collision**: a nine-centimetre board is decoration, and the
/// player's own radius already keeps them clear of it.
///
/// Corners are made the way trim is fitted: run two boards so they overlap at
/// the corner by about their own thickness, leaving the ends buried inside each
/// other, or stop one against the other's face. The material is whatever the
/// level names, so the same geometry is a painted Home skirting or an
/// industrial kick plate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaseboardDef {
    /// Preparation output is replaced before every regeneration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub generated: bool,
    /// Along displacement per metre across at the two mitered ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub miters: Option<[f32; 2]>,
    /// Texture origin for this run; fitted fronts unroll continuously through miters.
    #[serde(default)]
    pub uv_offset: f32,
    /// World X of the run's start point.
    pub x: f32,
    /// World Z of the run's start point.
    pub z: f32,
    /// Length of the run, in metres.
    pub length: f32,
    /// Yaw about Y in degrees; 0 runs east (+X).
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Height of the board above its base line, in metres.
    #[serde(default = "default_baseboard_height")]
    pub height: f32,
    /// How far the board stands proud of the wall, in metres.
    #[serde(default = "default_baseboard_thickness")]
    pub thickness: f32,
    /// Absolute world Y of the board's base. Omitted means the walkable floor
    /// under the run's start point.
    #[serde(default)]
    pub y: Option<f32>,
    /// Board material id; falls back to `defaults.wall`.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Optional texture projection. `floor_fold` continues the adjacent floor
    /// print from the front bottom edge upward into the room at unit density.
    /// Omitted or `wall` preserves the historical trim UVs.
    #[serde(default)]
    pub uv_projection: BaseboardUvProjection,
}

const fn default_baseboard_height() -> f32 {
    BASEBOARD_DEFAULT_HEIGHT_M
}

const fn default_baseboard_thickness() -> f32 {
    BASEBOARD_DEFAULT_THICKNESS_M
}

/// A trim attachment regenerates through the existing baseboard preparation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrimDef {
    pub placement: TrimPlacement,
    #[serde(default = "default_baseboard_height")]
    pub height: f32,
    #[serde(default = "default_baseboard_thickness")]
    pub thickness: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
}

/// Explicit none also disables a wall material's automatic skirting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrimPlacement {
    None,
    Bottom,
    Top,
    Both,
}

impl BaseboardDef {
    /// Along range at an across offset, including fitted corner joins.
    #[must_use]
    pub fn span_at(&self, across: f32) -> (f32, f32) {
        let [start, end] = self.miters.unwrap_or([0.0; 2]);
        (start * across, end.mul_add(across, self.length))
    }

    /// Board height, sanitised to the default.
    #[must_use]
    pub fn height(&self) -> f32 {
        if self.height.is_finite() && self.height > 0.0 {
            self.height
        } else {
            BASEBOARD_DEFAULT_HEIGHT_M
        }
    }

    /// Board thickness, sanitised to the default.
    #[must_use]
    pub fn thickness(&self) -> f32 {
        if self.thickness.is_finite() && self.thickness > 0.0 {
            self.thickness
        } else {
            BASEBOARD_DEFAULT_THICKNESS_M
        }
    }

    /// Direction of the run as a `(x, z)` unit vector.
    #[must_use]
    pub fn direction(&self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.cos(), -radians.sin())
    }

    /// Across-the-board direction as a `(x, z)` unit vector, pointing out of
    /// the wall's face.
    #[must_use]
    pub fn across(&self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.sin(), radians.cos())
    }

    /// World `(x, z)` of a point at run fraction `fraction` and across offset
    /// `across` metres from the wall plane.
    #[must_use]
    pub fn point_at(&self, fraction: f32, across: f32) -> (f32, f32) {
        let (dx, dz) = self.direction();
        let (ax, az) = self.across();
        let along = self.length * fraction.clamp(0.0, 1.0);
        (
            dx.mul_add(along, ax.mul_add(across, self.x)),
            dz.mul_add(along, az.mul_add(across, self.z)),
        )
    }

    /// World Y of the board's base, resolved against the level's floors when
    /// the level does not author one.
    #[must_use]
    pub fn base_y(&self, surfaces: &LevelSurfaces<'_>) -> f32 {
        if let Some(y) = self.y.filter(|value| value.is_finite()) {
            return y;
        }
        surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0)
    }

    /// Board finish, including a shine override on the inherited wall material.
    #[must_use]
    pub fn material_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
    }
}
