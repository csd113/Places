//! Authored RGB is sRGB; material factors and lighting are linear.
//! PNG metadata does not override a resource's semantic. Alpha is coverage.

use super::RawImage;

/// IEC 61966-2-1 decode of one normalized authored colour channel.
#[must_use]
pub fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// IEC 61966-2-1 encode, used only for storage/presentation of colour.
#[must_use]
pub fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        value.powf(1.0 / 2.4).mul_add(1.055, -0.055)
    }
}

/// Decode a source PNG RGB byte; numeric textures must not call this.
#[must_use]
pub fn decode_byte(value: u8) -> f32 {
    srgb_to_linear(f32::from(value) / 255.0)
}

#[expect(
    clippy::as_conversions,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "finite clamped normalized channels round into the exact u8 range"
)]
const fn byte(value: f32) -> u8 {
    value.clamp(0.0, 1.0).mul_add(255.0, 0.5) as u8
}

/// Box-filter colour in linear light, weighting RGB by straight alpha.
///
/// The output remains sRGB RGBA8; the GPU decodes it once at sampling.
/// A zero-alpha block has zero RGB, preventing hidden colours bleeding out.
#[must_use]
pub fn resize_color(source: &RawImage, requested_width: u32, requested_height: u32) -> RawImage {
    resize_rows(source, requested_width, requested_height, None)
}

/// Parallel row workers observe the same one-way cancellation flag. The
/// caller receives pixels only after every strip has finished successfully.
pub(in crate::engine) fn resize_color_checked(
    source: &RawImage,
    width: u32,
    height: u32,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Option<RawImage> {
    let output = resize_rows(source, width, height, Some(cancelled));
    (!cancelled.load(std::sync::atomic::Ordering::Acquire)).then_some(output)
}

fn resize_rows(
    source: &RawImage,
    requested_width: u32,
    requested_height: u32,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> RawImage {
    let width = requested_width.max(1);
    let height = requested_height.max(1);
    let columns = usize::try_from(width).unwrap_or(1);
    let rows = usize::try_from(height).unwrap_or(1);
    let mut rgba = vec![0; rows.saturating_mul(columns).saturating_mul(4)];
    let pixels = rgba.as_chunks_mut::<4>().0;

    // Split large levels within a single chain. The next level needs the
    // completed pixels, and preparing more chains would grow staging memory.
    if pixels.len() >= 128 * 128 && rows > 1 {
        let strip_rows = rows.div_ceil(super::level_decode_workers());
        let mut strips = pixels
            .chunks_mut(strip_rows.saturating_mul(columns))
            .enumerate()
            .collect::<Vec<_>>();
        crate::engine::runtime_work::for_each_mut(&mut strips, 2, |(index, strip)| {
            let first_y = u32::try_from(index.saturating_mul(strip_rows)).unwrap_or(height);
            filter_rows(source, width, height, first_y, strip, cancelled);
        });
    } else {
        filter_rows(source, width, height, 0, pixels, cancelled);
    }
    RawImage::new(width, height, rgba)
}

fn filter_rows(
    source: &RawImage,
    width: u32,
    height: u32,
    first_y: u32,
    pixels: &mut [[u8; 4]],
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) {
    static DECODE: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| {
        std::array::from_fn(|index| decode_byte(u8::try_from(index).unwrap_or(0)))
    });
    let lut = &*DECODE;
    let columns = usize::try_from(width).unwrap_or(1);
    for (y, row) in (first_y..height).zip(pixels.chunks_exact_mut(columns)) {
        if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            break;
        }
        let y0 = y
            .saturating_mul(source.height)
            .checked_div(height)
            .unwrap_or(0);
        let y1 = y
            .saturating_add(1)
            .saturating_mul(source.height)
            .checked_div(height)
            .unwrap_or(0);
        for (x, target) in (0..width).zip(row) {
            let x0 = x
                .saturating_mul(source.width)
                .checked_div(width)
                .unwrap_or(0);
            let x1 = x
                .saturating_add(1)
                .saturating_mul(source.width)
                .checked_div(width)
                .unwrap_or(0);
            let mut sum = [0.0_f32; 3];
            let mut coverage = 0.0_f32;
            let mut count = 0.0_f32;
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let offset =
                        usize::try_from(sy.saturating_mul(source.width).saturating_add(sx))
                            .unwrap_or(usize::MAX)
                            .saturating_mul(4);
                    let Some(pixel) = source.rgba.get(offset..offset.saturating_add(4)) else {
                        continue;
                    };
                    let Some(alpha) = pixel.get(3).copied() else {
                        continue;
                    };
                    let weight = f32::from(alpha) / 255.0;
                    for (channel, value) in sum.iter_mut().zip(pixel.iter().take(3)) {
                        let linear = lut.get(usize::from(*value)).copied().unwrap_or(0.0);
                        // Full coverage makes the product exact, including on
                        // targets that emulate fused multiply-add in software.
                        if alpha == u8::MAX {
                            *channel += linear;
                        } else {
                            *channel = linear.mul_add(weight, *channel);
                        }
                    }
                    coverage += weight;
                    count += 1.0;
                }
            }
            let divisor = count.max(1.0);
            let [r, g, b] =
                sum.map(|channel| byte(linear_to_srgb(channel / coverage.max(1.0e-12))));
            *target = [r, g, b, byte(coverage / divisor)];
        }
    }
}
