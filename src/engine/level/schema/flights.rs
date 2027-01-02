//! Ladders, ramps and stairs with their shared pitch and tread calculations.

use crate::engine::collision::PLAYER_STEP_HEIGHT;
use crate::engine::level::{LevelDefaults, MaterialRef, WallAxis};
use serde::{Deserialize, Serialize};

/// A climbable ladder volume.
///
/// The ladder is authored as the space the player climbs through, not as the
/// prop's render mesh: a footprint, a bottom and a top world Y, and the yaw the
/// climber faces while climbing. The controller attaches when the player's
/// cylinder overlaps the footprint, the player is on the ladder's approach side
/// (behind the facing direction) and movement input points along `facing`; it
/// then climbs while that input is held. There is no climb key.
///
/// `facing_degrees` uses the same convention as camera yaw: `0` climbs towards
/// `-Z`, `90` towards `+X`, `180` towards `+Z`, `270` towards `-X`. The
/// default `0` means "climb towards -Z".
///
/// ```json
/// { "x": 19.35, "z": 11.7, "width": 0.55, "depth": 0.6,
///   "bottom_y": -3.0, "top_y": -1.5, "facing_degrees": 90.0 }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LadderDef {
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// World Y of the lowest climbable point (usually the floor at the base).
    pub bottom_y: f32,
    /// World Y the feet reach at the top (usually the exit surface's height).
    pub top_y: f32,
    /// Yaw the climber faces while climbing, in degrees.
    #[serde(default)]
    pub facing_degrees: f32,
}

impl LadderDef {
    /// Footprint as `(x0, x1, z0, z1)`, normalised.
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

/// Steepest walkable ramp slope, as rise per metre of run.
///
/// The player controller moves in sub-steps of at most half a player radius and
/// refuses any step taller than [`PLAYER_STEP_HEIGHT`]. A slope above this
/// limit would make the controller stall part-way up, so the loader rejects it
/// with a named error instead of shipping a ramp that cannot be climbed.
pub const MAX_RAMP_SLOPE: f32 = 2.0;

/// Hard ceiling on a ramp's or staircase's total rise, in metres.
pub const MAX_RAMP_RISE_M: f32 = 50.0;

/// Tallest riser a staircase may author, in metres.
///
/// A staircase is walked by the same step rule as a chain of floor regions: a
/// riser above [`PLAYER_STEP_HEIGHT`] would refuse the player instead of
/// letting them climb. The loader rejects anything above this plus a
/// millimetre of float tolerance, and the controller accepts anything within
/// this plus `STEP_EPS`: the accepted set is therefore always traversable,
/// including a riser of exactly `0.4 m` resolved at a non-zero floor height
/// (where the two floats can differ by a few ulps).
pub const MAX_STAIR_RISER_M: f32 = PLAYER_STEP_HEIGHT;

/// Historical clearance and common-storey tolerance for stair contacts.
/// Positive overlap below it can still be the flight's only support.
pub const STAIR_CONTACT_EPS_M: f32 = 1.0e-4;

/// Shallowest staircase tread the loader accepts, in metres.
///
/// A tread shorter than a foot is not a step; it is a malformed staircase, and
/// it would also make the walkable sampler staircase-shaped at a finer scale
/// than the controller's sub-step.
pub const MIN_STAIR_TREAD_M: f32 = 0.15;

/// A straight sloped floor surface: the level's ramp primitive.
///
/// A ramp is a rectangle in plan whose walking surface rises (or falls)
/// **linearly** along its length axis. It is a floor surface, not a prop: the
/// player walks up and down it at a continuous height, collision answers with
/// the slope, and the renderer draws it as a real surface with the level's own
/// materials.
///
/// * `offset_y` is the surface offset at the ramp's **low** end, relative to
///   the containing room's `floor_y` (exactly like a [`FloorRegionDef`](crate::engine::level::FloorRegionDef)).
/// * `rise` is the signed height change from the low end to the far end:
///   positive climbs toward the far end of the length axis, negative descends
///   toward it. Both are relative to the room floor.
///
/// A ramp is only ever a *walking* surface: the space underneath it is not
/// walkable (the walkable floor at a point is the ramp's own height), and its
/// ends are meant to meet the floors they connect: the low end usually meets
/// the room floor or a floor region, and the high end a raised platform of the
/// same height. A floor region may not overlap a ramp's footprint; the two
/// would draw two floors through the same space.
///
/// `material` overrides the ramp's top surface; `edge_material` overrides the
/// vertical side faces (both fall back to the room's floor/wall material).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RampDef {
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Surface offset at the low end, relative to the room's `floor_y`.
    #[serde(default)]
    pub offset_y: f32,
    /// Signed height change to the far end along the length axis, in metres.
    pub rise: f32,
    /// Top-surface material id. Rendering and traction fall back to the level floor.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Material for the ramp's side faces, falling back to the level wall.
    #[serde(default)]
    pub edge_material: Option<String>,
    /// Per-surface shine override for [`Self::edge_material`].
    #[serde(default)]
    pub edge_shine: Option<f32>,
}

/// A finite value, or `0.0` when non-finite.
///
/// The surface value types collapse the height fields the way the authoring
/// types' getters always have, so a malformed level renders and walks the same
/// way on every path instead of one path sanitising and another not.
const fn sanitized(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

/// The walking surface of a ramp, detached from its authored definition.
///
/// [`RampDef`] and the player's [`WalkableFloor`](crate::engine::level::WalkableFloor) both resolve their heights
/// through this one value, so the sloped surface the geometry draws and the
/// surface the controller stands on cannot drift apart: they are the same
/// arithmetic over the same fields. The controller outlives the level's
/// `RampDef`, which is why this is a small owned value rather than a borrowed
/// view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RampSurface {
    pub(in crate::engine::level) x: f32,
    pub(in crate::engine::level) z: f32,
    pub(in crate::engine::level) width: f32,
    pub(in crate::engine::level) depth: f32,
    pub(in crate::engine::level) offset_y: f32,
    pub(in crate::engine::level) rise: f32,
}

impl RampSurface {
    /// The surface of one authored ramp.
    #[must_use]
    pub const fn new(ramp: &RampDef) -> Self {
        Self {
            x: ramp.x,
            z: ramp.z,
            width: ramp.width,
            depth: ramp.depth,
            offset_y: sanitized(ramp.offset_y),
            rise: sanitized(ramp.rise),
        }
    }

    /// Ramp footprint as `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }

    /// True when `(x, z)` lies inside the ramp footprint.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        let (x0, x1, z0, z1) = self.bounds();
        x >= x0 && x <= x1 && z >= z0 && z <= z1
    }

    /// The axis the run follows: the longer of width/depth.
    #[must_use]
    pub fn axis(&self) -> WallAxis {
        WallAxis::of(self.width.abs(), self.depth.abs())
    }

    /// Length of the run along [`Self::axis`], in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        match self.axis() {
            WallAxis::X => self.width.abs(),
            WallAxis::Z => self.depth.abs(),
        }
    }

    /// Signed rise, sanitised to `0.0` for non-finite values.
    #[must_use]
    pub const fn rise(&self) -> f32 {
        self.rise
    }

    /// Base offset at the run's low end, sanitised.
    #[must_use]
    pub const fn base_offset(&self) -> f32 {
        self.offset_y
    }

    /// Fraction of the way along the run at `(x, z)`, clamped to `0.0..=1.0`.
    #[must_use]
    pub fn fraction_at(&self, x: f32, z: f32) -> f32 {
        let length = self.length();
        if !length.is_finite() || length <= 0.0 {
            return 0.0;
        }
        let (x0, _x1, z0, _z1) = self.bounds();
        let along = match self.axis() {
            WallAxis::X => x - x0,
            WallAxis::Z => z - z0,
        };
        (along / length).clamp(0.0, 1.0)
    }

    /// Vertical offset of the walking surface at `(x, z)`, relative to the
    /// containing room's floor.
    #[must_use]
    pub fn offset_at(&self, x: f32, z: f32) -> f32 {
        self.rise.mul_add(self.fraction_at(x, z), self.offset_y)
    }

    /// Vertical offset at the run's low end (the lower of the two ends).
    #[must_use]
    pub fn low_offset(&self) -> f32 {
        self.offset_y + self.rise.min(0.0)
    }

    /// Vertical offset at the run's high end (the higher of the two ends).
    #[must_use]
    pub fn high_offset(&self) -> f32 {
        self.offset_y + self.rise.max(0.0)
    }

    /// World `(x, z)` of the end at the high (`true`) or low (`false`) side of
    /// the run.
    #[must_use]
    pub fn end_point(&self, high: bool) -> (f32, f32) {
        let (x0, x1, z0, z1) = self.bounds();
        // The far end of the run is the high end for a positive rise, and the
        // low end for a negative one.
        let far = high == (self.rise >= 0.0);
        match self.axis() {
            WallAxis::X => (if far { x1 } else { x0 }, f32::midpoint(z0, z1)),
            WallAxis::Z => (f32::midpoint(x0, x1), if far { z1 } else { z0 }),
        }
    }

    /// A world point just outside one side of the ramp, at run fraction
    /// `fraction`, used to sample the floor the ramp's side faces meet.
    ///
    /// `side` is `-1.0` for the low-coordinate side (north/west) and `1.0` for
    /// the high-coordinate side.
    #[must_use]
    pub fn side_probe(&self, side: f32, fraction: f32, probe: f32) -> (f32, f32) {
        let (x0, x1, z0, z1) = self.bounds();
        let clamped_fraction = fraction.clamp(0.0, 1.0);
        match self.axis() {
            WallAxis::X => (
                clamped_fraction.mul_add(x1 - x0, x0),
                if side < 0.0 { z0 - probe } else { z1 + probe },
            ),
            WallAxis::Z => (
                if side < 0.0 { x0 - probe } else { x1 + probe },
                clamped_fraction.mul_add(z1 - z0, z0),
            ),
        }
    }
}

impl RampDef {
    /// The ramp's walking surface as a detached value; the single definition
    /// the renderer, the collision rims and the controller all resolve.
    #[must_use]
    pub const fn surface(&self) -> RampSurface {
        RampSurface::new(self)
    }

    /// Finish for drawing, traction, item contacts and impacts. Acoustics
    /// uses the containing room's material before the level default.
    pub(crate) fn top_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .floor_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// Side faces use the wall finish independently of the walking surface.
    #[must_use]
    pub fn edge_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.edge_material.as_deref(), self.edge_shine)
    }

    /// Ramp footprint as `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        self.surface().bounds()
    }

    /// True when `(x, z)` lies inside the ramp footprint.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        self.surface().contains(x, z)
    }

    /// The axis the ramp's run follows: the longer of width/depth.
    #[must_use]
    pub fn axis(&self) -> WallAxis {
        self.surface().axis()
    }

    /// Length of the run along [`Self::axis`], in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        self.surface().length()
    }

    /// Fraction of the way along the run at `(x, z)`, clamped to `0.0..=1.0`.
    #[must_use]
    pub fn fraction_at(&self, x: f32, z: f32) -> f32 {
        self.surface().fraction_at(x, z)
    }

    /// Signed rise, sanitised to `0.0` for non-finite values.
    #[must_use]
    pub const fn rise(&self) -> f32 {
        self.surface().rise()
    }

    /// Base offset at the ramp's low end, sanitised.
    #[must_use]
    pub const fn base_offset(&self) -> f32 {
        self.surface().base_offset()
    }

    /// Vertical offset of the walking surface at `(x, z)`, relative to the
    /// containing room's floor.
    #[must_use]
    pub fn offset_at(&self, x: f32, z: f32) -> f32 {
        self.surface().offset_at(x, z)
    }

    /// Vertical offset at the ramp's low end (the lower of the two ends).
    #[must_use]
    pub fn low_offset(&self) -> f32 {
        self.surface().low_offset()
    }

    /// Vertical offset at the ramp's high end (the higher of the two ends).
    #[must_use]
    pub fn high_offset(&self) -> f32 {
        self.surface().high_offset()
    }

    /// World `(x, z)` of the end at the high (`true`) or low (`false`) side of
    /// the run.
    #[must_use]
    pub fn end_point(&self, high: bool) -> (f32, f32) {
        self.surface().end_point(high)
    }

    /// A world point just outside one side of the ramp, at run fraction
    /// `fraction`, used to sample the floor the ramp's side faces meet.
    #[must_use]
    pub fn side_probe(&self, side: f32, fraction: f32, probe: f32) -> (f32, f32) {
        self.surface().side_probe(side, fraction, probe)
    }
}

/// A straight residential staircase: the level's stepped floor primitive.
///
/// A staircase is a rectangle in plan whose walking surface climbs in equal
/// steps along its length axis. It is drawn as real treads, risers and closed
/// sides, and collision resolves the same stepped heights, so the player walks
/// it one step at a time with the ordinary 0.4 m walkable step rule.
///
/// * `offset_y` is the walking-surface offset at the **foot** of the flight
///   (the first riser's base), relative to the containing room's `floor_y`.
/// * `rise` is the total height climbed over `steps` risers, so the riser
///   height is `rise / steps` and the tread depth is `length / steps`.
/// * `steps` counts risers *and* treads: a flight of 16 steps climbs 16 risers
///   and stands on 16 treads, the last of which is level with the far floor.
///
/// Tread material is `material`, risers use `riser_material` (falling back to
/// the tread material) and the closed stringer sides use `side_material`
/// (falling back to the riser material).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StairDef {
    /// Ascend toward minimum X/Z instead of maximum; omitted preserves old maps.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reverse: bool,
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Walking-surface offset at the foot, relative to the room's `floor_y`.
    #[serde(default)]
    pub offset_y: f32,
    /// Total rise from the foot to the top tread, in metres; must be positive.
    pub rise: f32,
    /// Number of risers and treads; at least 2.
    pub steps: u32,
    /// Tread material id. Rendering and traction fall back to the level floor.
    #[serde(default)]
    pub material: Option<String>,
    /// Per-surface shine override for [`Self::material`].
    #[serde(default)]
    pub shine: Option<f32>,
    /// Riser material id; falls back to [`Self::material`].
    #[serde(default)]
    pub riser_material: Option<String>,
    /// Per-surface shine override for [`Self::riser_material`].
    #[serde(default)]
    pub riser_shine: Option<f32>,
    /// Closed side material id; falls back to [`Self::riser_material`].
    #[serde(default)]
    pub side_material: Option<String>,
    /// Per-surface shine override for [`Self::side_material`].
    #[serde(default)]
    pub side_shine: Option<f32>,
}

/// The walking surface of a straight staircase, detached from its authored
/// definition.
///
/// [`StairDef`] and the player's [`WalkableFloor`](crate::engine::level::WalkableFloor) both resolve their stepped
/// heights through this one value, so the treads the geometry draws and the
/// treads the controller stands on cannot drift apart. The earlier walkable
/// model re-derived the run from `bounds()` (`z1 - z0`) while the renderer used
/// the authored `depth`; a one-ulp difference flipped the last step boundary
/// and left the player standing a whole riser above the drawn tread.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StairSurface {
    pub(in crate::engine::level) x: f32,
    pub(in crate::engine::level) z: f32,
    pub(in crate::engine::level) width: f32,
    pub(in crate::engine::level) depth: f32,
    pub(in crate::engine::level) offset_y: f32,
    pub(in crate::engine::level) rise: f32,
    pub(in crate::engine::level) steps: u32,
}

impl StairSurface {
    /// The surface of one authored staircase.
    #[must_use]
    pub const fn new(stair: &StairDef) -> Self {
        Self {
            // Signed internal extents encode direction in the existing collision
            // codec; public authored sizes remain positive. Bounds stay normalized.
            x: if stair.reverse && stair.width >= stair.depth {
                stair.x + stair.width
            } else {
                stair.x
            },
            z: if stair.reverse && stair.depth > stair.width {
                stair.z + stair.depth
            } else {
                stair.z
            },
            width: if stair.reverse && stair.width >= stair.depth {
                -stair.width
            } else {
                stair.width
            },
            depth: if stair.reverse && stair.depth > stair.width {
                -stair.depth
            } else {
                stair.depth
            },
            offset_y: sanitized(stair.offset_y),
            rise: sanitized(stair.rise),
            steps: stair.steps,
        }
    }

    /// Stair footprint as `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }

    /// True when `(x, z)` lies inside the stair footprint.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        let (x0, x1, z0, z1) = self.bounds();
        x >= x0 && x <= x1 && z >= z0 && z <= z1
    }

    /// The axis the flight climbs along: the longer of width/depth.
    #[must_use]
    pub fn axis(&self) -> WallAxis {
        WallAxis::of(self.width.abs(), self.depth.abs())
    }

    /// True when the foot is at the maximum-coordinate end.
    #[must_use]
    pub fn reversed(&self) -> bool {
        match self.axis() {
            WallAxis::X => self.width < 0.0,
            WallAxis::Z => self.depth < 0.0,
        }
    }

    /// Run of the flight along [`Self::axis`], in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        match self.axis() {
            WallAxis::X => self.width.abs(),
            WallAxis::Z => self.depth.abs(),
        }
    }

    /// Number of steps.
    #[must_use]
    pub const fn step_count(&self) -> u32 {
        self.steps
    }

    /// Total rise, sanitised to `0.0` for non-finite values.
    #[must_use]
    pub const fn rise(&self) -> f32 {
        self.rise
    }

    /// Walking-surface offset at the foot, sanitised.
    #[must_use]
    pub const fn base_offset(&self) -> f32 {
        self.offset_y
    }

    /// Run fraction at `(x, z)`, clamped to `0.0..=1.0`.
    #[must_use]
    pub fn fraction_at(&self, x: f32, z: f32) -> f32 {
        let length = self.length();
        if !length.is_finite() || length <= 0.0 {
            return 0.0;
        }
        let (x0, _x1, z0, _z1) = self.bounds();
        let along = match self.axis() {
            WallAxis::X => x - x0,
            WallAxis::Z => z - z0,
        };
        let fraction = (along / length).clamp(0.0, 1.0);
        if self.reversed() {
            1.0 - fraction
        } else {
            fraction
        }
    }

    /// Index of the tread carrying run fraction `fraction`, `0..steps`.
    #[must_use]
    pub fn step_index(&self, fraction: f32) -> u32 {
        if self.steps == 0 {
            return 0;
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "A validated staircase has bounded steps; its clamped fraction produces an integral index within u32 range."
        )]
        // The clamped value is far inside u32's range and the count is bounded.
        let index = (fraction.clamp(0.0, 1.0) * self.steps as f32).floor() as u32;
        index.min(self.steps.saturating_sub(1))
    }

    /// Height of one riser, in metres (zero when malformed).
    #[must_use]
    pub fn riser_height(&self) -> f32 {
        if self.steps == 0 {
            return 0.0;
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "Validated stair counts fit f32 exactly; an unvalidated larger u32 count retains the existing rounded geometry view without changing the stored count"
        )] // step counts are bounded by validation
        let count = self.steps as f32;
        self.rise / count
    }

    /// Depth of one tread, in metres (zero when malformed).
    #[must_use]
    pub fn tread_depth(&self) -> f32 {
        if self.steps == 0 {
            return 0.0;
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "Validated stair counts fit f32 exactly; an unvalidated larger u32 count retains the existing rounded geometry view without changing the stored count"
        )] // step counts are bounded by validation
        let count = self.steps as f32;
        self.length() / count
    }

    /// Vertical offset of the walking surface at `(x, z)`, relative to the
    /// containing room's floor.
    ///
    /// The first tread stands one riser above the foot, so walking onto the
    /// flight from the room floor is one ordinary step.
    #[must_use]
    pub fn offset_at(&self, x: f32, z: f32) -> f32 {
        self.tread_offset(self.step_index(self.fraction_at(x, z)))
    }

    pub(crate) fn tread_offset(&self, step: u32) -> f32 {
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "Validated stair counts fit f32 exactly; an unvalidated larger u32 count retains the existing rounded geometry view without changing the stored count"
        )] // step counts are bounded by validation
        let risers = (step.saturating_add(1)) as f32;
        self.riser_height().mul_add(risers, self.offset_y)
    }

    /// Vertical offset of the **walking** surface at `(x, z)`: the line
    /// through the flight's nosings, relative to the containing room's floor.
    ///
    /// The line meets every nosing at the height of the tread it fronts --
    /// at run fraction `f` it is `offset_y + rise * min(f + 1/steps, 1)` --
    /// and is level across the top tread, so it ends exactly on the far floor.
    /// A player following it always stands between the tread underfoot and the
    /// one ahead: never below the rendered tread, never above the next one.
    /// Walking onto the flight from the room floor is still the one real riser
    /// of the first step; every tread boundary inside the flight is continuous.
    #[must_use]
    pub fn pitch_offset_at(&self, x: f32, z: f32) -> f32 {
        if self.steps == 0 {
            return self.offset_y;
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "Validated stair counts fit f32 exactly; an unvalidated larger u32 count retains the existing rounded geometry view without changing the stored count"
        )] // step counts are bounded by validation
        let count = self.steps as f32;
        let climbed = (self.fraction_at(x, z) + 1.0 / count).min(1.0);
        self.rise.mul_add(climbed, self.offset_y)
    }

    /// Vertical offset of the top tread (level with the far floor).
    #[must_use]
    pub fn top_offset(&self) -> f32 {
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "Validated stair counts fit f32 exactly; an unvalidated larger u32 count retains the existing rounded geometry view without changing the stored count"
        )] // step counts are bounded by validation
        let count = self.steps as f32;
        self.riser_height().mul_add(count, self.offset_y)
    }

    /// Run span `[start, end]` of tread `index` as world coordinates along the
    /// length axis.
    #[must_use]
    pub fn tread_span(&self, index: u32) -> (f32, f32) {
        let (x0, x1, z0, z1) = self.bounds();
        let (origin, end) = match self.axis() {
            WallAxis::X => (x0, x1),
            WallAxis::Z => (z0, z1),
        };
        // Every shared tread/riser boundary must use the same operation. Adding
        // one depth to the previous start rounds differently from the next
        // tread's fused multiply-add, leaving tiny cracks in the shadow mesh.
        let boundary = |step: u32| {
            if step >= self.steps {
                end
            } else {
                #[expect(
                    clippy::as_conversions,
                    clippy::cast_precision_loss,
                    reason = "Validated stair counts fit f32 exactly; an unvalidated larger u32 count retains the existing rounded geometry view without changing the stored count"
                )] // step counts are bounded by validation
                let step_number = step as f32;
                self.tread_depth().mul_add(step_number, origin)
            }
        };
        let physical_index = if self.reversed() {
            self.steps.saturating_sub(index.saturating_add(1))
        } else {
            index
        };
        (
            boundary(physical_index),
            boundary(physical_index.saturating_add(1)),
        )
    }

    /// Select the tread immediately on the requested side of a run
    /// coordinate. Search the actual, shared nosing positions, so this
    /// also works when no representable midpoint fits beside the edge.
    pub(crate) fn tread_beside(&self, at: f32, positive: bool) -> u32 {
        let index = |pos: u32| {
            if self.reversed() {
                self.steps.saturating_sub(pos.saturating_add(1))
            } else {
                pos
            }
        };
        let mut low = 0_u32;
        let mut high = self.steps.saturating_sub(1);
        while low < high {
            let mid = u32::midpoint(low, high);
            let (_, end) = self.tread_span(index(mid));
            if end < at || (positive && end <= at) {
                low = mid.saturating_add(1);
            } else {
                high = mid;
            }
        }
        index(low)
    }

    pub(crate) fn treads_in(&self, (start, end): (f32, f32)) -> std::ops::RangeInclusive<u32> {
        let a = self.tread_beside(start, true);
        let b = self.tread_beside(end, false);
        a.min(b)..=a.max(b)
    }

    /// A world point just outside one side of the flight, at run fraction
    /// `fraction`, used to sample the floor the closed sides meet.
    #[must_use]
    pub fn side_probe(&self, side: f32, fraction: f32, probe: f32) -> (f32, f32) {
        let (x0, x1, z0, z1) = self.bounds();
        let clamped_fraction = fraction.clamp(0.0, 1.0);
        match self.axis() {
            WallAxis::X => (
                clamped_fraction.mul_add(x1 - x0, x0),
                if side < 0.0 { z0 - probe } else { z1 + probe },
            ),
            WallAxis::Z => (
                if side < 0.0 { x0 - probe } else { x1 + probe },
                clamped_fraction.mul_add(z1 - z0, z0),
            ),
        }
    }
}

impl StairDef {
    /// Finish for drawing, traction, item contacts and impacts. Acoustics
    /// uses the containing room's material before the level default.
    pub(crate) fn top_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .floor_ref()
            .layer(self.material.as_deref(), self.shine)
    }

    /// Risers inherit an authored tread finish. With no stair material the
    /// vertical faces use the level wall, while the treads use the floor.
    #[must_use]
    pub fn riser_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        defaults
            .wall_ref()
            .layer(self.material.as_deref(), self.shine)
            .layer(self.riser_material.as_deref(), self.riser_shine)
    }

    /// The closed-side material reference: its own, else the riser's, else the
    /// tread's.
    #[must_use]
    pub fn side_ref<'a>(&'a self, defaults: &'a LevelDefaults) -> MaterialRef<'a> {
        self.riser_ref(defaults)
            .layer(self.side_material.as_deref(), self.side_shine)
    }

    /// The staircase's walking surface as a detached value; the single
    /// definition the renderer, the collision rims and the controller resolve.
    #[must_use]
    pub const fn surface(&self) -> StairSurface {
        StairSurface::new(self)
    }

    /// Stair footprint as `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        self.surface().bounds()
    }

    /// True when `(x, z)` lies inside the stair footprint.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        self.surface().contains(x, z)
    }

    /// The axis the flight climbs along: the longer of width/depth.
    #[must_use]
    pub fn axis(&self) -> WallAxis {
        self.surface().axis()
    }

    /// Run of the flight along [`Self::axis`], in metres.
    #[must_use]
    pub fn length(&self) -> f32 {
        self.surface().length()
    }

    /// Number of steps, sanitised to zero when malformed.
    #[must_use]
    pub const fn step_count(&self) -> u32 {
        self.surface().step_count()
    }

    /// Total rise, sanitised to `0.0` for non-finite values.
    #[must_use]
    pub const fn rise(&self) -> f32 {
        self.surface().rise()
    }

    /// Walking-surface offset at the foot, sanitised.
    #[must_use]
    pub const fn base_offset(&self) -> f32 {
        self.surface().base_offset()
    }

    /// Height of one riser, in metres (zero when malformed).
    #[must_use]
    pub fn riser_height(&self) -> f32 {
        self.surface().riser_height()
    }

    /// Depth of one tread, in metres (zero when malformed).
    #[must_use]
    pub fn tread_depth(&self) -> f32 {
        self.surface().tread_depth()
    }

    /// Run fraction at `(x, z)`, clamped to `0.0..=1.0`.
    #[must_use]
    pub fn fraction_at(&self, x: f32, z: f32) -> f32 {
        self.surface().fraction_at(x, z)
    }

    /// Index of the tread carrying run fraction `fraction`, `0..steps`.
    #[must_use]
    pub fn step_index(&self, fraction: f32) -> u32 {
        self.surface().step_index(fraction)
    }

    /// Vertical offset of the walking surface at `(x, z)`, relative to the
    /// containing room's floor.
    ///
    /// The first tread stands one riser above the foot, so walking onto the
    /// flight from the room floor is one ordinary step.
    #[must_use]
    pub fn offset_at(&self, x: f32, z: f32) -> f32 {
        self.surface().offset_at(x, z)
    }

    /// Vertical offset of the top tread (level with the far floor).
    #[must_use]
    pub fn top_offset(&self) -> f32 {
        self.surface().top_offset()
    }

    /// Run span `[start, end]` of tread `index` as world coordinates along the
    /// length axis.
    #[must_use]
    pub fn tread_span(&self, index: u32) -> (f32, f32) {
        self.surface().tread_span(index)
    }

    /// A world point just outside one side of the flight, at run fraction
    /// `fraction`, used to sample the floor the closed sides meet.
    #[must_use]
    pub fn side_probe(&self, side: f32, fraction: f32, probe: f32) -> (f32, f32) {
        self.surface().side_probe(side, fraction, probe)
    }
}
