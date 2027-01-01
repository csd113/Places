//! PNG and WebP decoding, PNG encoding and the session texture cache.
//!
//! Everything here is about bytes: turning an image on disk into an 8-bit RGBA
//! buffer, loading the diagnostic sheet every resolution failure shares,
//! and sharing decoded content within a level and bounded session retention.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use crate::engine::assets::{MAX_TEXTURE_DIMENSION, read_asset_bytes};

/// Encoded inputs have their own budget: PNG ancillary chunks and compression
/// can otherwise consume memory before the decoded dimension policy runs.
pub const MAX_ENCODED_IMAGE_BYTES: usize = 32 * 1024 * 1024;

const MAX_LEVEL_PREFETCH_IMAGES: usize = 64;
const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_LEVEL_DECODE_WORKERS: usize = 4;

fn decoded_len(bytes: &[u8]) -> Option<usize> {
    if bytes.len() > MAX_ENCODED_IMAGE_BYTES {
        return None;
    }
    let (width, height) = if bytes.starts_with(b"RIFF") {
        image_webp::WebPDecoder::new(Cursor::new(bytes))
            .ok()?
            .dimensions()
    } else {
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        let info = decoder.read_header_info().ok()?;
        (info.width, info.height)
    };
    check_dimensions(width, height, false).ok()?;
    rgba_byte_len(width, height)
}

pub type DecodedBatch = HashMap<String, Result<Arc<RawImage>, String>>;

/// Admit a contiguous prefix of complete models. Splitting at a model
/// boundary lets the next group use the same scratch limit instead of
/// decoding overflow atlases serially. A single oversize model keeps the
/// normal streaming fallback for any remaining images.
pub fn decode_batch<'a>(
    inputs: impl IntoIterator<Item = impl IntoIterator<Item = (&'a str, &'a [u8])>>,
    workers: usize,
    mut model_keys: Option<&mut super::model_keys::ModelImageKeys>,
) -> (usize, DecodedBatch) {
    let _work = crate::engine::perf::workload::span("decode_batch", 1);
    let models = model_keys.is_some();
    let max_jobs = decode_queue_size(workers);
    let mut remaining = MAX_BATCH_BYTES;
    let mut seen = HashSet::new();
    let mut jobs = Vec::new();
    let mut admitted = 0_usize;
    'group: for sources in inputs {
        let start = jobs.len();
        let available = remaining;
        for (key, bytes) in sources {
            if !seen.insert(key) {
                continue;
            }
            let Some(length) = decoded_len(bytes) else {
                continue;
            };
            if jobs.len() >= max_jobs || length > remaining {
                if admitted != 0 {
                    jobs.truncate(start);
                    remaining = available;
                    break 'group;
                }
                continue;
            }
            remaining = remaining.saturating_sub(length);
            jobs.push((key, bytes, None, None));
        }
        admitted = admitted.saturating_add(1);
        if jobs.len() >= max_jobs {
            break;
        }
    }
    let budget = crate::engine::resources::current();
    let reads = crate::engine::assets::reads::current();
    crate::engine::runtime_work::for_each_mut(&mut jobs, 2, |(_, bytes, result, digest)| {
        let _asset_scope = crate::engine::assets::reads::enter(reads.clone());
        let _decode_scope = crate::engine::resources::enter(budget.clone());
        if crate::engine::resources::checkpoint().is_err() {
            return;
        }
        let decoded = decode_image(bytes).map(Arc::new);
        if models
            && let Ok(image) = &decoded
            && crate::engine::resources::checkpoint().is_ok()
        {
            *digest = Some(super::model_keys::model_image_key(image));
        }
        *result = Some(decoded);
    });
    let _jobs = crate::engine::perf::workload::span(
        "atlas_bytes",
        MAX_BATCH_BYTES.saturating_sub(remaining),
    );
    let decoded = jobs
        .into_iter()
        .filter_map(|(key, _, result, digest)| {
            let decoded = result?;
            if let (Some(keys), Ok(image), Some(identity)) =
                (model_keys.as_deref_mut(), &decoded, digest)
            {
                keys.remember(Arc::downgrade(image), identity);
            }
            Some((key.to_owned(), decoded))
        })
        .collect();
    (admitted, decoded)
}

/// Allow work stealing across unequal atlas sizes when the entire bounded
/// pool is permitted. A stricter per-load cap still limits concurrent jobs.
/// `MAX_BATCH_BYTES` applies to all queued pixels together.
pub fn decode_queue_size(workers: usize) -> usize {
    if workers > 1 && workers == crate::engine::runtime_work::global().workers() {
        workers.saturating_mul(3)
    } else {
        workers.min(MAX_LEVEL_DECODE_WORKERS)
    }
}

/// Bytes per RGBA texel.
const RGBA_CHANNELS: usize = 4;

/// Expected byte length of an RGBA8 buffer of these dimensions.
///
/// `None` when the dimensions cannot describe a buffer this platform can
/// address (a 16-bit `usize` cannot hold the largest 8-bit PNG).
fn rgba_byte_len(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(RGBA_CHANNELS)
}

/// Decoded 8-bit RGBA image buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl RawImage {
    #[must_use]
    pub const fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
        }
    }

    /// The image's longest edge, in texels.
    #[must_use]
    pub const fn longest_edge(&self) -> u32 {
        if self.width > self.height {
            self.width
        } else {
            self.height
        }
    }

    /// Fitted dimensions without allocating or filtering the image.
    #[must_use]
    pub fn downscaled_dimensions(&self, max_edge: u32) -> Option<(u32, u32)> {
        if max_edge == 0 || self.width == 0 || self.height == 0 {
            return None;
        }
        if self.longest_edge() <= max_edge {
            return None;
        }
        let edge = u64::from(self.longest_edge());
        let fitted_edge = |source: u32| {
            u32::try_from(
                u64::from(source)
                    .saturating_mul(u64::from(max_edge))
                    .div_ceil(edge),
            )
            .unwrap_or(source)
        };
        let width = fitted_edge(self.width);
        let height = fitted_edge(self.height);
        Some((width, height))
    }

    /// Box-filters this image so both edges fit in `max_edge` texels.
    ///
    /// Deterministic: the longest edge reaches the budget and the other edge
    /// scales proportionally, rounded up. Each output texel averages its
    /// integer-bounded source region, and channel values are integer-rounded.
    /// Exact integer reductions keep their existing blocks (1024 to 256 is a
    /// 4x4 average); fractional reductions can retain 192 of a native 256 edge
    /// instead of unnecessarily dropping to 128.
    ///
    /// Returns `None` when the image already fits, so a caller can keep the
    /// decoded buffer it has instead of copying it. Callers downscale once, at
    /// load/upload time, and keep the result with the texture they uploaded;
    /// nothing here is meant to run per frame.
    #[must_use]
    pub fn downscaled_to(&self, max_edge: u32) -> Option<Self> {
        self.downscaled_rows(max_edge, None)
    }

    pub(in crate::engine) fn downscaled_rows(
        &self,
        max_edge: u32,
        cancelled: Option<&std::sync::atomic::AtomicBool>,
    ) -> Option<Self> {
        let (width, height) = self.downscaled_dimensions(max_edge)?;
        let buffer_len = rgba_byte_len(width, height)?;
        let mut rgba = vec![0u8; buffer_len];
        for out_y in 0..height {
            if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
                return None;
            }
            let y0 = source_boundary(out_y, self.height, height);
            let y1 = source_boundary(out_y.saturating_add(1), self.height, height);
            for out_x in 0..width {
                let x0 = source_boundary(out_x, self.width, width);
                let x1 = source_boundary(out_x.saturating_add(1), self.width, width);
                let mut sums = [0u64; 4];
                let mut count = 0u64;
                for y in y0..y1 {
                    for x in x0..x1 {
                        let Some(offset) = texel_offset(x, y, self.width) else {
                            continue;
                        };
                        let Some(texel) = self.rgba.get(offset..offset.saturating_add(4)) else {
                            continue;
                        };
                        for (sum, channel) in sums.iter_mut().zip(texel) {
                            *sum = sum.saturating_add(u64::from(*channel));
                        }
                        count = count.saturating_add(1);
                    }
                }
                if count == 0 {
                    continue;
                }
                let Some(offset) = texel_offset(out_x, out_y, width) else {
                    continue;
                };
                for (index, sum) in sums.iter().enumerate() {
                    let rounded = sum
                        .saturating_add(count / 2)
                        .checked_div(count)
                        .unwrap_or(0);
                    let value = u8::try_from(rounded.min(u64::from(u8::MAX))).unwrap_or(u8::MAX);
                    if let Some(slot) = rgba.get_mut(offset.saturating_add(index)) {
                        *slot = value;
                    }
                }
            }
        }
        Some(Self::new(width, height, rgba))
    }
}

/// Source texel boundary for one proportional box-filter partition.
/// The product fits `u64` for every `u32` dimension; the result stays within source.
fn source_boundary(output: u32, source_edge: u32, output_edge: u32) -> u32 {
    let boundary = u64::from(output)
        .saturating_mul(u64::from(source_edge))
        .checked_div(u64::from(output_edge))
        .unwrap_or(0);
    u32::try_from(boundary)
        .unwrap_or(source_edge)
        .min(source_edge)
}

/// Byte offset of texel `(x, y)` in a row-major RGBA8 buffer.
fn texel_offset(x: u32, y: u32, width: u32) -> Option<usize> {
    let column = usize::try_from(x).ok()?.checked_mul(RGBA_CHANNELS)?;
    let row = usize::try_from(y)
        .ok()?
        .checked_mul(usize::try_from(width).ok()?)?;
    row.checked_mul(RGBA_CHANNELS)?.checked_add(column)
}

/// Encodes an 8-bit RGBA image as PNG bytes.
///
/// Mirror of [`decode_png`], used by the `PLACES_CAPTURE` developer path so a
/// rendered frame can be inspected on hardware without a screenshot tool.
/// # Errors
///
/// Returns a message when the image has a zero dimension or the PNG encoder
/// rejects the buffer.
pub fn encode_png(image: &RawImage) -> Result<Vec<u8>, String> {
    if image.width == 0 || image.height == 0 {
        return Err("cannot encode a zero-sized image".into());
    }
    if rgba_byte_len(image.width, image.height) != Some(image.rgba.len()) {
        return Err("image buffer length does not match its dimensions".into());
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| format!("PNG header error: {error}"))?;
        writer
            .write_image_data(&image.rgba)
            .map_err(|error| format!("PNG encode error: {error}"))?;
    }
    Ok(out)
}

/// Decodes PNG bytes into an 8-bit RGBA raw image, validating the dimensions.
///
/// Any colour type the PNG specification allows is accepted: RGB, RGBA,
/// grayscale, grayscale+alpha and palette images (with or without `tRNS`) are
/// normalised to RGBA8, and 16-bit samples are stripped to 8 bits. Missing or
/// malformed data is an error, never a panic.
/// # Errors
///
/// Returns a message when the bytes are not a PNG, the image is empty, larger
/// than [`MAX_TEXTURE_DIMENSION`] on either edge, or the decoded buffer does
/// not match its declared size.
pub fn decode_png(bytes: &[u8]) -> Result<RawImage, String> {
    decode_png_with_sky_policy(bytes, false)
}

/// Decodes a static PNG or WebP into straight RGBA8 without colour conversion.
/// # Errors
/// Rejects invalid, animated WebP or oversized input before publishing pixels.
pub fn decode_image(bytes: &[u8]) -> Result<RawImage, String> {
    decode_with_sky_policy(bytes, false)
}

fn decode_with_sky_policy(bytes: &[u8], sky: bool) -> Result<RawImage, String> {
    let _work = crate::engine::perf::workload::span("decode", bytes.len());
    if bytes.starts_with(b"RIFF") {
        decode_webp(bytes, sky)
    } else {
        decode_png_with_sky_policy(bytes, sky)
    }
}

fn check_dimensions(width: u32, height: u32, sky: bool) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("texture dimensions cannot be zero".into());
    }
    if sky {
        crate::engine::assets::ShippedTextureKind::Sky.check_dimensions(width, height)?;
    } else if width > MAX_TEXTURE_DIMENSION || height > MAX_TEXTURE_DIMENSION {
        return Err(format!(
            "texture dimensions {width}x{height} exceed the {MAX_TEXTURE_DIMENSION}x{MAX_TEXTURE_DIMENSION} limit"
        ));
    }
    Ok(())
}

fn decode_webp(bytes: &[u8], sky: bool) -> Result<RawImage, String> {
    if bytes.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err("encoded WebP exceeds the 32 MiB size limit".into());
    }
    let size = bytes
        .get(4..8)
        .and_then(|field| field.try_into().ok())
        .map(u32::from_le_bytes)
        .and_then(|size| usize::try_from(size).ok());
    if size != bytes.len().checked_sub(8) {
        return Err("incorrect WebP container length".into());
    }
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes))
        .map_err(|error| format!("invalid WebP: {error}"))?;
    if decoder.is_animated() {
        return Err("animated WebP textures are not supported".into());
    }
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, sky)?;
    let length = rgba_byte_len(width, height).ok_or("WebP dimensions overflow")?;
    decoder.set_memory_limit(length);
    let _reservation = crate::engine::resources::allocation(length.saturating_mul(2))?;
    let mut pixels = vec![
        0;
        decoder
            .output_buffer_size()
            .ok_or("WebP output size overflow")?
    ];
    decoder
        .read_image(&mut pixels)
        .map_err(|error| format!("WebP decode error: {error}"))?;
    let rgba = if decoder.has_alpha() {
        pixels
    } else {
        rgb_to_rgba(&pixels, length)
    };
    if rgba.len() != length {
        return Err("decoded WebP size differs from its dimensions".into());
    }
    Ok(RawImage::new(width, height, rgba))
}

fn rgb_to_rgba(rgb: &[u8], length: usize) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(length);
    for &[r, g, b] in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    rgba
}

fn decode_png_with_sky_policy(bytes: &[u8], sky: bool) -> Result<RawImage, String> {
    if bytes.len() > MAX_ENCODED_IMAGE_BYTES {
        return Err("encoded PNG exceeds the 32 MiB size limit".into());
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("not a PNG file (missing signature)".into());
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("invalid PNG: {e}"))?;
    let info = reader.info();
    let width = info.width;
    let height = info.height;
    check_dimensions(width, height, sky)?;

    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| "failed to size the PNG output buffer".to_string())?;
    let _reservation = crate::engine::resources::allocation(
        rgba_byte_len(width, height)
            .unwrap_or(usize::MAX)
            .saturating_mul(2),
    )?;
    let mut buf = vec![0; buf_size];
    let output_info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG decode error: {e}"))?;
    buf.truncate(output_info.buffer_size());

    let expected_len = rgba_byte_len(width, height);
    let rgba = match output_info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => rgb_to_rgba(&buf, expected_len.unwrap_or_default()),
        png::ColorType::Grayscale => {
            let mut rgba = Vec::with_capacity(expected_len.unwrap_or_default());
            for &g in &buf {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
            rgba
        }
        png::ColorType::GrayscaleAlpha => {
            let mut rgba = Vec::with_capacity(expected_len.unwrap_or_default());
            for chunk in buf.as_chunks::<2>().0 {
                rgba.extend_from_slice(&[chunk[0], chunk[0], chunk[0], chunk[1]]);
            }
            rgba
        }
        png::ColorType::Indexed => {
            return Err("PNG palette was not expanded by the decoder".into());
        }
    };

    if Some(rgba.len()) != expected_len {
        return Err("decoded image buffer length does not match width * height * 4".into());
    }

    Ok(RawImage::new(width, height, rgba))
}

/// Reads and decodes an image below `root`, naming the file in every error.
/// # Errors
///
/// Returns a message when the file cannot be read or [`decode_image`] rejects it.
pub fn load_image_relative(root: &Path, relative: &str) -> Result<RawImage, String> {
    let path = root.join(relative);
    let bytes = read_asset_bytes(&path, MAX_ENCODED_IMAGE_BYTES)
        .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
    decode_image(&bytes).map_err(|error| format!("`{}`: {error}", path.display()))
}

/// Loads a fitted celestial disc with real transparent coverage.
///
/// # Errors
/// Returns a message if the file cannot be read or fails sky image validation.
pub fn load_celestial_relative(root: &Path, relative: &str) -> Result<RawImage, String> {
    let image = load_image_relative(root, relative)?;
    if image.width != image.height
        || !image
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p.get(3) == Some(&0))
    {
        return Err(format!(
            "Celestial texture `{relative}` needs a square image with transparent coverage"
        ));
    }
    Ok(image)
}

/// Loads the existing 2:1 panorama class.
/// # Errors
/// Returns a named path/image contract error.
pub fn load_sky_relative(root: &Path, relative: &str) -> Result<RawImage, String> {
    let path = root.join(relative);
    let bytes = read_asset_bytes(&path, MAX_ENCODED_IMAGE_BYTES)
        .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
    decode_with_sky_policy(&bytes, true).map_err(|error| format!("`{}`: {error}", path.display()))
}

/// The one conspicuous pattern a missing or corrupt texture resolves to.
///
/// A magenta/black checker is the classic "texture is broken" signal: it can
/// never be confused with authored content, so an authoring mistake is visible
/// in a capture instead of hidden behind a plausible-looking substitute.
#[must_use]
pub fn missing_texture() -> RawImage {
    super::BuiltinImage::MissingTexture.decode()
}

/// Session cache of decoded images, keyed by encoded content and source identity.
///
/// The cache shares a decode across a level and retains bounded prior images: a level
/// that uses a texture in twenty rooms decodes unchanged bytes once. Resolution
/// rereads files to detect content changes without relying on timestamps. GPU textures are owned separately by the
/// renderer, which uploads each distinct entry once per level.
#[derive(Default, Debug)]
pub struct TextureCache {
    images: HashMap<String, Arc<RawImage>>,
    decodes: usize,
    revisions: HashMap<String, String>,
    // Installed only within a single PlayInputs::read callback. Prefetch
    // and serial resolution use the same hashed bytes and the same FNV key.
    verified: HashMap<String, VerifiedImage>,
}

#[derive(Debug)]
struct VerifiedImage {
    encoded: Arc<[u8]>,
    hash: std::sync::OnceLock<u64>,
}

impl VerifiedImage {
    fn key(&self, logical: &str) -> String {
        let hash = self.hash.get_or_init(|| texture_hash(&self.encoded));
        format!("{logical}#image-v1-{hash:016x}")
    }
}

impl TextureCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Cached source pixels; live material tables overlap the total.
    #[cfg(feature = "visual-diagnostics")]
    #[must_use]
    pub fn diagnostic_retention(&self) -> serde_json::Value {
        let bytes = self.images.values().fold(0_usize, |total, image| {
            total.saturating_add(image.rgba.capacity())
        });
        let idle_bytes = self
            .images
            .values()
            .filter(|image| Arc::strong_count(image) == 1)
            .fold(0_usize, |total, image| {
                total.saturating_add(image.rgba.capacity())
            });
        serde_json::json!({"entries":self.images.len(),"source_pixel_bytes":bytes,"cache_only_pixel_bytes":idle_bytes,"scope":"Worker source-image cache; active material owners overlap total bytes. Cache-only bytes have no material-table owner at this observation."})
    }

    pub(in crate::engine) fn use_verified_images<'a>(
        &mut self,
        images: impl Iterator<Item = (&'a str, Arc<[u8]>)>,
    ) {
        self.verified.clear();
        self.verified.extend(images.map(|(name, encoded)| {
            (
                name.to_owned(),
                VerifiedImage {
                    encoded,
                    hash: std::sync::OnceLock::new(),
                },
            )
        }));
    }

    pub(in crate::engine) fn clear_verified_images(&mut self) {
        self.verified.clear();
    }

    /// Bounds optional retention between level resolutions. Live worlds keep
    /// their own shared handles regardless of which cache entries are retired.
    pub fn begin_level(&mut self) {
        self.trim_retained(256, 256 * 1024 * 1024);
    }

    /// A failed material may have decoded an albedo before a later mask fails.
    /// Drop speculative images with no world/table owner so repeated failures
    /// cannot retain every partially resolved asset until the next level.
    pub(super) fn discard_unused(&mut self) {
        self.images.retain(|_, image| Arc::strong_count(image) > 1);
        self.revisions
            .retain(|_, key| self.images.contains_key(key));
    }

    fn trim_retained(&mut self, max_entries: usize, max_bytes: usize) {
        let mut bytes = self
            .images
            .values()
            .filter(|image| Arc::strong_count(image) == 1)
            .fold(0_usize, |total, image| {
                total.saturating_add(image.rgba.capacity())
            });
        if self.images.len() <= max_entries && bytes <= max_bytes {
            return;
        }
        // Retire the largest optional allocations first, with stable ties.
        let mut candidates: Vec<_> = self
            .images
            .iter()
            .filter(|(_, image)| Arc::strong_count(image) == 1)
            .map(|(key, image)| (key.clone(), image.rgba.capacity()))
            .collect();
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (key, size) in candidates {
            if self.images.len() <= max_entries && bytes <= max_bytes {
                break;
            }
            drop(self.images.remove(&key));
            bytes = bytes.saturating_sub(size);
        }
        self.revisions
            .retain(|_, key| self.images.contains_key(key));
    }

    /// Inserts a freshly decoded image, returning the shared handle.
    pub fn insert(&mut self, key: impl Into<String>, image: RawImage) -> Arc<RawImage> {
        let shared_image = Arc::new(image);
        drop(self.images.insert(key.into(), Arc::clone(&shared_image)));
        self.decodes = self.decodes.saturating_add(1);
        self.begin_level();
        shared_image
    }

    /// The cached image for a key, if it was decoded before.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Arc<RawImage>> {
        self.images
            .get(key)
            .or_else(|| {
                self.revisions
                    .get(key)
                    .and_then(|current| self.images.get(current))
            })
            .map(Arc::clone)
    }

    /// Reads the current encoded bytes before consulting the decoded cache.
    /// Resolution calls this per referenced image, never per rendered instance.
    /// # Errors
    /// Returns a read or image decode error, without substituting an older image.
    pub fn load_relative(
        &mut self,
        root: &Path,
        relative: &str,
        logical: &str,
    ) -> Result<(Arc<RawImage>, String), String> {
        let path = root.join(relative);
        if let Some(image) = self.verified.get(relative) {
            let key = image.key(logical);
            let bytes = Arc::clone(&image.encoded);
            return self
                .decode_keyed(logical, &bytes, key)
                .map_err(|error| format!("`{}`: {error}", path.display()));
        }
        let bytes = read_asset_bytes(&path, MAX_ENCODED_IMAGE_BYTES)
            .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
        self.decode_encoded(logical, &bytes)
            .map_err(|error| format!("`{}`: {error}", path.display()))
    }

    /// Reuses only identical encoded content and retires older cached revisions.
    /// Live tables keep their own Arc, so refreshing cannot mutate an old world.
    /// # Errors
    /// Returns the image decoder error for the current bytes.
    pub fn decode_encoded(
        &mut self,
        logical: &str,
        bytes: &[u8],
    ) -> Result<(Arc<RawImage>, String), String> {
        self.decode_keyed(logical, bytes, texture_content_key(logical, bytes))
    }

    fn decode_keyed(
        &mut self,
        logical: &str,
        bytes: &[u8],
        key: String,
    ) -> Result<(Arc<RawImage>, String), String> {
        if self
            .revisions
            .get(logical)
            .is_some_and(|previous| previous != &key)
            && let Some(previous) = self.revisions.remove(logical)
        {
            drop(self.images.remove(&previous));
        }
        if let Some(image) = self.images.get(&key) {
            return Ok((Arc::clone(image), key));
        }
        let decoded = decode_image(bytes)?;
        let image = self.insert(key.clone(), decoded);
        drop(self.revisions.insert(logical.to_string(), key.clone()));
        Ok((image, key))
    }

    /// Decodes a level's catalog images concurrently and inserts them in order.
    ///
    /// Every reference is read and content-keyed exactly like
    /// [`Self::load_relative`], so the later serial resolution pass re-reads
    /// the same bytes and finds the decoded image in the cache; an image whose
    /// file changed in between is decoded again by that pass, so a prefetch can
    /// never serve stale pixels. A reference that fails to read or decode
    /// inserts nothing: the serial resolver still reports the error with its
    /// own material context.
    ///
    /// `references` are `(logical key, path relative to `root`)` pairs in
    /// first-use order; duplicate logical keys decode once. Results are
    /// inserted in that order, so the cache state is deterministic regardless
    /// of which worker finishes first. At most 64 distinct keys are staged;
    /// further images resolve serially under the material residency budget.
    pub fn prefetch_catalog(&mut self, root: &Path, references: &[(String, String)]) {
        self.prefetch_references(
            root,
            references
                .iter()
                .map(|(logical, path)| (logical.as_str(), path.as_str())),
        );
    }

    /// Deduplicate borrowed references before staging, even for repeated placements.
    pub(super) fn prefetch_references<'a>(
        &mut self,
        root: &Path,
        references: impl Iterator<Item = (&'a str, &'a str)>,
    ) {
        let mut seen = HashSet::new();
        let jobs: Vec<_> = references
            .filter(|&(logical, _)| seen.insert(logical))
            .take(MAX_LEVEL_PREFETCH_IMAGES)
            .collect();
        if jobs.is_empty() {
            return;
        }
        let workers = level_decode_workers();
        self.decode_references(root, &jobs, workers);
    }

    fn decode_references(&mut self, root: &Path, jobs: &[(&str, &str)], workers: usize) {
        for group in jobs.chunks(workers.max(1)) {
            if crate::engine::resources::checkpoint().is_err() {
                return;
            }
            let inputs: Vec<_> = group
                .iter()
                .filter_map(|&(logical, relative)| {
                    if let Some(input) = self.verified.get(relative) {
                        let key = input.key(logical);
                        return (!self.images.contains_key(&key)).then(|| {
                            (
                                logical,
                                key,
                                std::borrow::Cow::Borrowed(input.encoded.as_ref()),
                            )
                        });
                    }
                    let (key, bytes) =
                        read_relative_image(root, logical, relative, &self.images).ok()??;
                    Some((logical, key, std::borrow::Cow::Owned(bytes)))
                })
                .collect();
            let (_, mut decoded) = decode_batch(
                [inputs
                    .iter()
                    .map(|(_, key, bytes)| (key.as_str(), bytes.as_ref()))],
                workers,
                None,
            );
            let keys: Vec<_> = inputs
                .into_iter()
                .map(|(logical, key, _)| (logical, key))
                .collect();
            for (logical, key) in keys {
                if let Some(Ok(image)) = decoded.remove(&key) {
                    self.insert_prefetched(logical, key, Arc::unwrap_or_clone(image));
                }
            }
        }
    }

    /// Inserts an already-decoded image under the same revision rules as
    /// [`Self::decode_encoded`].
    fn insert_prefetched(&mut self, logical: &str, key: String, image: RawImage) {
        if self
            .revisions
            .get(logical)
            .is_some_and(|previous| previous != &key)
            && let Some(previous) = self.revisions.remove(logical)
        {
            drop(self.images.remove(&previous));
        }
        if self.images.contains_key(&key) {
            return;
        }
        drop(self.insert(key.clone(), image));
        drop(self.revisions.insert(logical.to_string(), key));
    }

    /// Number of successful decodes this session.
    #[must_use]
    pub const fn decoded_count(&self) -> usize {
        self.decodes
    }

    /// Number of cached images.
    #[must_use]
    pub fn len(&self) -> usize {
        self.images.len()
    }

    /// True when nothing has been decoded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Drops every cached image for developer tooling.
    pub fn clear(&mut self) {
        self.images.clear();
        self.revisions.clear();
        self.decodes = 0;
    }
}

pub fn level_decode_workers() -> usize {
    crate::engine::perf::prepare_workers()
        .unwrap_or(MAX_LEVEL_DECODE_WORKERS)
        .clamp(1, MAX_LEVEL_DECODE_WORKERS)
        .min(crate::engine::runtime_work::global().workers())
}

/// Reads one catalog image without mutating the cache.
///
/// Returns the content key [`TextureCache::decode_encoded`] computes for the
/// same bytes, so the prefetched image is found by whichever resolution call
/// next reads those bytes. A warm content key returns `None` before decoding:
/// retaining the pixels is useful only if subsequent levels reuse the decode.
fn read_relative_image(
    root: &Path,
    logical: &str,
    relative: &str,
    images: &HashMap<String, Arc<RawImage>>,
) -> Result<Option<(String, Vec<u8>)>, String> {
    let _work = crate::engine::perf::workload::span("image_read", 1);
    let path = root.join(relative);
    let bytes = read_asset_bytes(&path, MAX_ENCODED_IMAGE_BYTES)
        .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
    let key = texture_content_key(logical, &bytes);
    if images.contains_key(&key) {
        return Ok(None);
    }
    Ok(Some((key, bytes)))
}

/// Encoded-content identity shared by CPU decoding and GPU texture lookup.
pub(super) fn texture_content_key(logical: &str, bytes: &[u8]) -> String {
    let hash = texture_hash(bytes);
    format!("{logical}#image-v1-{hash:016x}")
}

fn texture_hash(bytes: &[u8]) -> u64 {
    let _work = crate::engine::perf::workload::span("texture_hash", bytes.len());
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}
