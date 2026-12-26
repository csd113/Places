//! Linear colour of an authored light.

use serde::{Deserialize, Serialize};

/// Highest legal value of one authored light-colour channel. Channels are
/// fractions of full output, so 1.0 is the natural ceiling.
pub const MAX_LIGHT_COLOR: f32 = 1.0;

/// Linear RGB, serialized as a three-element array.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f32; 3]", into = "[f32; 3]")]
pub struct LightColor {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl LightColor {
    /// Builds a colour from three channel values (no sanitising).
    #[must_use]
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b }
    }

    /// The three channels as an array, in RGB order.
    #[must_use]
    pub const fn to_array(self) -> [f32; 3] {
        [self.r, self.g, self.b]
    }

    /// Brightest channel, for diagnostics and bounded-accumulation reasoning.
    #[must_use]
    pub const fn max_channel(self) -> f32 {
        self.r.max(self.g).max(self.b)
    }

    /// True when every channel is finite.
    #[must_use]
    pub const fn is_finite(self) -> bool {
        self.r.is_finite() && self.g.is_finite() && self.b.is_finite()
    }

    /// True when every channel is finite and inside `[0, MAX_LIGHT_COLOR]`.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.is_finite()
            && (0.0..=MAX_LIGHT_COLOR).contains(&self.r)
            && (0.0..=MAX_LIGHT_COLOR).contains(&self.g)
            && (0.0..=MAX_LIGHT_COLOR).contains(&self.b)
    }

    /// Clamps every channel into `[0, MAX_LIGHT_COLOR]`.
    ///
    /// `NaN` becomes zero (an undefined colour must not become a bright one),
    /// `+inf` saturates at the legal maximum and `-inf` emits nothing; finite
    /// out-of-range channels clamp at the legal bound rather than wrapping,
    /// as for [`super::sanitize_intensity`].
    #[must_use]
    pub fn sanitized(self) -> Self {
        Self {
            r: sanitize_channel(self.r),
            g: sanitize_channel(self.g),
            b: sanitize_channel(self.b),
        }
    }
}

/// One sanitised light-colour channel: finite values clamp into
/// `[0, MAX_LIGHT_COLOR]`. NaN emits nothing.
fn sanitize_channel(value: f32) -> f32 {
    if value.is_nan() {
        return 0.0;
    }
    if value.is_infinite() {
        return if value > 0.0 { MAX_LIGHT_COLOR } else { 0.0 };
    }
    value.clamp(0.0, MAX_LIGHT_COLOR)
}

impl From<[f32; 3]> for LightColor {
    fn from(value: [f32; 3]) -> Self {
        Self {
            r: value[0],
            g: value[1],
            b: value[2],
        }
    }
}

impl From<LightColor> for [f32; 3] {
    fn from(value: LightColor) -> Self {
        value.to_array()
    }
}
