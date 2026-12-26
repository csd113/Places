//! Validated power and emitter geometry shared by authoring and rendering.

use super::tuning::{
    FixtureKind, MAX_LIGHT_INTENSITY, REFERENCE_CEILING_HEIGHT_M, fixture_profile_for_kind,
};

/// Sanitise authored power before applying height correction.
///
/// NaN falls back to the standard fixture, negatives clamp to
/// zero output and absurd values clamp to [`MAX_LIGHT_INTENSITY`]; the result is
/// always finite and non-negative.
#[must_use]
pub fn sanitize_intensity(intensity: f32) -> f32 {
    if intensity.is_nan() {
        return 1.0;
    }
    if intensity.is_infinite() {
        return if intensity > 0.0 {
            MAX_LIGHT_INTENSITY
        } else {
            0.0
        };
    }
    intensity.clamp(0.0, MAX_LIGHT_INTENSITY)
}

/// Gentle ceiling-height correction applied to one fixture's output.
///
/// A lower ceiling makes the same fixture more effective, a taller one less;
/// the correction is a bounded power law, never an inverse square.
#[must_use]
pub fn ceiling_height_factor(height_m: f32) -> f32 {
    if !height_m.is_finite() || height_m <= 0.0 {
        return 1.0;
    }
    let height = height_m.clamp(0.5, 100.0);
    (REFERENCE_CEILING_HEIGHT_M / height).sqrt()
}

/// Ceiling panels share a rotation convention with the fixture mesh.
/// Round to whole degrees so equivalent half turns have the same footprint.
#[must_use]
pub const fn fixture_is_turned(rotation_degrees: f32) -> bool {
    if !rotation_degrees.is_finite() {
        return false;
    }
    // `round` yields an integral `f32`, so no fractional part can be lost;
    // magnitudes past `i64::MAX` saturate exactly as this cast always did.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "`round` yields an integral `f32`, so no fractional part can be lost; magnitudes past `i64::MAX` saturate exactly as this cast always did."
    )]
    let whole_degrees = rotation_degrees.round() as i64;
    whole_degrees.rem_euclid(180) != 0
}

/// Horizontal axes for evaluating and shadowing finite emitters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum EmitterYaw {
    AlongX,
    AlongZ,
    Angled(glam::Mat2),
}

impl EmitterYaw {
    pub(super) const fn fixture(degrees: f32) -> Self {
        if fixture_is_turned(degrees) {
            Self::AlongZ
        } else {
            Self::AlongX
        }
    }

    pub(super) fn attached(degrees: f32) -> Self {
        // Both finite shapes are symmetric through 180 degrees. Keep the
        // original world-axis tap order at exact right angles.
        match degrees % 180.0 {
            0.0 => Self::AlongX,
            90.0 | -90.0 => Self::AlongZ,
            // Positive yaw about world Y rotates local +X towards world -Z.
            yaw => Self::Angled(glam::Mat2::from_angle(-yaw.to_radians())),
        }
    }

    pub(super) fn line_direction(self) -> [f32; 3] {
        match self {
            Self::AlongX => [1.0, 0.0, 0.0],
            Self::AlongZ => [0.0, 0.0, 1.0],
            Self::Angled(basis) => [basis.x_axis.x, 0.0, basis.x_axis.y],
        }
    }

    pub(super) const fn footprint(self, (half_width, half_depth): (f32, f32)) -> EmitterFootprint {
        let (half_extents, basis) = match self {
            Self::AlongX => (glam::Vec2::new(half_width, half_depth), None),
            Self::AlongZ => (glam::Vec2::new(half_depth, half_width), None),
            Self::Angled(basis) => (glam::Vec2::new(half_width, half_depth), Some(basis)),
        };
        EmitterFootprint {
            half_extents,
            basis,
        }
    }
}

/// A line has a narrow horizontal footprint. Its nearest point and shadow taps
/// lie in the actual emitter plane, while spatial indices use the enclosing AABB.
#[derive(Clone, Copy)]
pub(super) struct EmitterFootprint {
    half_extents: glam::Vec2,
    basis: Option<glam::Mat2>,
}

impl EmitterFootprint {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "The unit axes scale finite float extents."
    )]
    pub(super) fn half_axes(self) -> (glam::Vec2, glam::Vec2) {
        let basis = self.basis.unwrap_or(glam::Mat2::IDENTITY);
        (
            basis.x_axis * self.half_extents.x,
            basis.y_axis * self.half_extents.y,
        )
    }
}

/// Half-extents of a fixture's outer body in world X/Z after rotation.
#[must_use]
pub const fn fixture_half_extents_for(kind: FixtureKind, rotation_degrees: f32) -> (f32, f32) {
    fixture_profile_for_kind(kind)
        .shape()
        .half_extents_rotated(rotation_degrees)
}
