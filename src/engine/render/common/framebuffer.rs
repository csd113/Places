//! Sizes of the 3D scene and the independent CRT presentation grid.

use super::view::{DrawableSize, UI_REFERENCE_WIDTH};
use crate::engine::quality::RenderScale;

#[must_use]
pub fn scene_target_size(scale: RenderScale, drawable: DrawableSize) -> DrawableSize {
    scaled_size(drawable, f64::from(scale.percent()) / 100.0)
}

/// Preserve the original 480-pixel CRT reference width at every scene scale.
pub fn crt_grid(drawable: DrawableSize) -> DrawableSize {
    let factor = f64::from(UI_REFERENCE_WIDTH) / f64::from(drawable.width.max(1));
    scaled_size(drawable, factor)
}

fn scaled_size(drawable: DrawableSize, factor: f64) -> DrawableSize {
    if drawable.is_empty() {
        return DrawableSize::new(0, 0);
    }
    if factor >= 1.0_f64 {
        return drawable;
    }
    let width = scale_dimension(drawable.width, factor);
    let height = scale_dimension(drawable.height, factor);
    DrawableSize::new(width.max(1), height.max(1))
}

/// Scales one drawable dimension, rounding to nearest and never to zero.
fn scale_dimension(value: u32, factor: f64) -> u32 {
    let scaled = (f64::from(value) * factor).round();
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The rounded nonnegative dimension is clamped within 1..=u32::MAX before conversion."
    )]
    // `value` is a `u32` and `factor` is in `(0, 1]`, so the product is in
    // `[0, u32::MAX]` and non-negative; the clamp only guards the fractional
    // rounding.
    let clamped = scaled.clamp(1.0, f64::from(u32::MAX)) as u32;
    clamped
}
