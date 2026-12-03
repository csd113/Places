//! Cross-sections for openings and passages built from the same solid bands
//! for mesh emission, collision and light occlusion.

use serde::{Deserialize, Serialize};

/// Profile of a passage or wall opening. The floor arch is an ellipse whose
/// spring line is exactly at the floor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpeningShape {
    #[default]
    Rectangle,
    Arch,
    FloorArch,
}

// Equal angular steps concentrate samples around the tight shoulder curves.
// Merge sub-millimetre columns before emission so both the wall face and
// collision retain the same solid edges at the renderer's tolerance.
const HALF_ARCH_STEPS: u16 = 64;
const MIN_BAND_WIDTH: f32 = 0.0011;

#[derive(Clone, Copy)]
pub(super) struct OpeningBand {
    pub start: f32,
    pub end: f32,
    pub clearance: f32,
}

impl OpeningShape {
    #[must_use]
    pub(crate) const fn is_arch(self) -> bool {
        matches!(self, Self::Arch | Self::FloorArch)
    }

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "Serde requires a borrowed field for skip_serializing_if"
    )]
    pub(super) const fn is_rectangle(&self) -> bool {
        !self.is_arch()
    }

    pub(super) fn bands(self, start: f32, width: f32, height: f32) -> Vec<OpeningBand> {
        if !self.is_arch() || !width.is_finite() || width <= 0.0 {
            return Vec::new();
        }
        let end = start + width;
        let half_width = width * 0.5;
        let centre = f32::midpoint(start, end);
        let step = std::f32::consts::FRAC_PI_2 / f32::from(HALF_ARCH_STEPS);
        let mut left = vec![start];
        let mut previous = start;
        for index in 1..HALF_ARCH_STEPS {
            let distance = (f32::from(index) * step).cos() * half_width;
            let cut = centre - distance;
            if cut - previous >= MIN_BAND_WIDTH {
                left.push(cut);
                previous = cut;
            }
        }

        let rise = if self == Self::FloorArch {
            height
        } else {
            half_width.min(height * 0.5)
        };
        let spring = height - rise;
        let mut cuts = Vec::with_capacity(left.len().saturating_mul(2));
        cuts.extend(left.iter().copied());
        cuts.extend(left.iter().rev().map(|cut| end - (*cut - start)));
        cuts.windows(2)
            .filter_map(|pair| {
                let &[low, high] = pair else {
                    return None;
                };
                let clearance = if low < centre && high > centre {
                    height
                } else if low <= start || high >= end {
                    spring
                } else {
                    let x = (f32::midpoint(low, high) - centre).abs() / half_width;
                    rise.mul_add(x.mul_add(-x, 1.0).max(0.0).sqrt(), spring)
                };
                Some(OpeningBand {
                    start: low,
                    end: high,
                    clearance,
                })
            })
            .collect()
    }
}

/// Height of the aperture above its sill at an offset through an arch.
pub(super) fn band_clearance(bands: &[OpeningBand], at: f32) -> Option<f32> {
    let first_right = bands.partition_point(|band| band.end < at);
    bands
        .get(first_right)
        .or_else(|| bands.last())
        .map(|band| band.clearance)
}
