//! Texture infrastructure: Places image assets as wgpu GPU textures.
//!
//! The engine hands this module decoded [`RawImage`] data with a source/content
//! identity. The cache owns GPU textures, mip chains, views and shared samplers.
//!
//! Colour images upload as `Rgba8UnormSrgb`, decoded by hardware before filtering.
//! CPU fitting and mips average linear light with coverage-weighted RGB, then
//! store sRGB bytes. Normal maps and masks remain raw `Rgba8Unorm` numeric data.
//!
//! Texture Filtering selects shared Low/Medium/High world samplers requesting
//! 4x/8x/16x anisotropy with linear magnification, minification and mip filtering.
//! Unsupported anisotropy clamps to 1x. The white fallback stays clamped nearest
//! with one mip.
//!
//! Identity includes source/content revision, semantic, quality class and
//! quality level. Repeated uses share an upload. Pack entries are level-scoped;
//! prior catalog/model entries have bounded retention at the next upload.
//! Active worlds keep independent shared handles. Render targets have separate owners.

use std::collections::HashMap;
use std::sync::Arc;

use crate::engine::materials::{RawImage, ResolvedTexture, TextureOrigin, decode_image};
use crate::engine::quality::{TextureClass, TextureQuality};

/// Bytes per RGBA8 texel.
const RGBA_BYTES: u32 = 4;

/// The same four bytes as [`RGBA_BYTES`], for texel-chunk slice arithmetic.
const RGBA_CHANNELS: usize = 4;

/// The shared untextured fallback, as committed artwork.
///
/// The same `assets/shared/textures/white_01.png` the reference renderer loaded
/// at startup (and embedded for an assets-less install): an opaque white
/// sheet sampled clamped and nearest, with no mip chain. It is a real
/// repository asset, not a generated fill; the decode below is the only path
/// that turns it into pixels.
const FALLBACK_WHITE: &[u8] = include_bytes!("../../../../assets/shared/textures/white_01.webp");

/// The logical id of that sheet in the catalog.
const FALLBACK_TEXTURE_KEY: &str = "core:tex_white_01";

/// How one GPU texture's channels are meant to be interpreted.
///
/// [`Self::BaseColorDisplay`] covers authored colour; [`Self::DataLinear`]
/// covers numeric data (material normal maps, masks), whose cache key and
/// format the variant pins.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureSemantic {
    /// Authored sRGB bytes; sampling returns linear RGB and raw alpha.
    BaseColorDisplay,
    /// Linear numeric channels, including normal maps and masks.
    DataLinear,
}

impl TextureSemantic {
    /// The wgpu format this semantic uploads as.
    ///
    /// Colour decodes at sampling; numeric textures never undergo a transfer function.
    #[must_use]
    pub const fn format(self) -> wgpu::TextureFormat {
        match self {
            Self::BaseColorDisplay => wgpu::TextureFormat::Rgba8UnormSrgb,
            Self::DataLinear => wgpu::TextureFormat::Rgba8Unorm,
        }
    }
}

/// How one GPU texture's UVs are addressed.
///
/// Tiling surface sheets repeat; a fitted single-use sheet (a prop model's own
/// texture, a fixture face) clamps, because its UVs never leave the image and a
/// repeat wrap would bleed one edge of the artwork into the opposite edge. A
/// sky sheet repeats horizontally (the equirectangular seam) and clamps at the
/// poles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureWrap {
    /// `REPEAT` addressing.
    Repeat,
    /// `CLAMP_TO_EDGE` addressing.
    Clamp,
    /// `REPEAT` in U (the sky's horizontal seam), `CLAMP_TO_EDGE` in V (its
    /// poles).
    RepeatClampV,
}

impl TextureWrap {
    /// The sampler policy for one filtering level at this wrap.
    #[must_use]
    pub const fn policy(self, filtering: TextureFiltering) -> SamplerPolicy {
        match self {
            Self::Repeat => filtering.sampler_policy(),
            Self::Clamp => filtering.clamp_sampler_policy(),
            Self::RepeatClampV => filtering.sky_sampler_policy(),
        }
    }
}

pub(super) use crate::engine::materials::model_keys::model_image_key;

fn revision_source(key: &str) -> Option<&str> {
    key.rsplit_once("#image-v1-")
        .or_else(|| key.rsplit_once("#rgba-v1-"))
        .map(|(source, _)| source)
}

/// The identity of one cache entry: the same source image can legitimately need
/// different GPU realizations.
///
/// The logical id is the Places session key (`core:tex_wallpaper_yellow_01`, or
/// `pack:<namespace>:<path>`); the remaining fields capture every input the GPU
/// realization depends on, so a clamped fixture sheet can never collide with the
/// same PNG used as a repeating surface, nor a future linear reading of a file
/// the colour path already uploaded.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextureKey {
    /// Session-unique logical texture id.
    pub logical: String,
    /// Channel interpretation.
    pub semantic: TextureSemantic,
    /// The quality budget the fit applies to.
    pub class: TextureClass,
    /// The active quality level (the fit's edge budget).
    pub level: TextureQuality,
    /// How the UVs are addressed.
    pub wrap: TextureWrap,
}

impl TextureKey {
    /// A key for one resolved texture at one semantic and level, repeating.
    #[must_use]
    pub fn new(
        resolved: &ResolvedTexture,
        semantic: TextureSemantic,
        level: TextureQuality,
    ) -> Self {
        Self {
            logical: resolved.key.clone(),
            semantic,
            class: resolved.class,
            level,
            wrap: TextureWrap::Repeat,
        }
    }
}
/// The player's **Texture Filtering** setting for ordinary world textures.
///
/// All three levels are trilinear with anisotropic filtering; they differ only
/// in the requested anisotropy degree (Low 4x, Medium 8x, High 16x). The
/// setting is global, so the world shares one set of presets rather than one
/// sampler per texture, and switching is a bind-group handle swap at bind time
/// — no pixel data is re-uploaded.
///
/// Mipmaps are never disabled: every level filters linear/linear/linear, and
/// High keeps a source sheet at its native resolution (up to
/// [`crate::engine::assets::MAX_TEXTURE_DIMENSION`]); mip selection handles
/// minification. An adapter without anisotropic filtering keeps the same
/// linear levels with a 1x clamp
/// ([`SamplerPolicy::effective_descriptor`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextureFiltering {
    /// 4x requested anisotropy, linear mag/min/mip.
    Low,
    /// 8x requested anisotropy, linear mag/min/mip.
    Medium,
    /// The default: 16x requested anisotropy, linear mag/min/mip.
    #[default]
    High,
}

impl TextureFiltering {
    /// Every level, in player-facing order.
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    /// The default level.
    pub const DEFAULT: Self = Self::High;

    /// Parses the player-facing setting.
    ///
    /// Surrounding whitespace is trimmed and the comparison is ASCII
    /// case-insensitive: `"low"`, `"medium"` and `"high"` are the levels. An
    /// empty or unknown value keeps the default (High).
    #[must_use]
    pub fn parse(mode: &str) -> Self {
        let trimmed_mode = mode.trim();
        if trimmed_mode.eq_ignore_ascii_case("low") {
            Self::Low
        } else if trimmed_mode.eq_ignore_ascii_case("medium") {
            Self::Medium
        } else {
            Self::High
        }
    }

    /// Stable name for diagnostics and persistence.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// The anisotropy degree this level requests.
    #[must_use]
    pub const fn anisotropy(self) -> u16 {
        match self {
            Self::Low => 4,
            Self::Medium => 8,
            Self::High => 16,
        }
    }

    /// The sampler policy this level selects for repeating world textures.
    #[must_use]
    pub const fn sampler_policy(self) -> SamplerPolicy {
        match self {
            Self::Low => SamplerPolicy::RepeatLow,
            Self::Medium => SamplerPolicy::RepeatMedium,
            Self::High => SamplerPolicy::RepeatHigh,
        }
    }

    /// The sampler policy this level selects for a clamped single-use sheet
    /// (a prop model's own sheet, a fixture face, an emissive mask).
    #[must_use]
    pub const fn clamp_sampler_policy(self) -> SamplerPolicy {
        match self {
            Self::Low => SamplerPolicy::ClampLow,
            Self::Medium => SamplerPolicy::ClampMedium,
            Self::High => SamplerPolicy::ClampHigh,
        }
    }

    /// The sampler policy this level selects for a sky sheet: the same world
    /// presets with U repeating and V clamped at the equirectangular poles.
    #[must_use]
    pub const fn sky_sampler_policy(self) -> SamplerPolicy {
        match self {
            Self::Low => SamplerPolicy::SkyLow,
            Self::Medium => SamplerPolicy::SkyMedium,
            Self::High => SamplerPolicy::SkyHigh,
        }
    }
}

/// Shared sampler configurations. The player's texture filtering
/// preference selects a world sampler independently of reflection filtering.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SamplerPolicy {
    /// A repeating world sheet at the Low preset (4x requested anisotropy).
    RepeatLow,
    /// A repeating world sheet at the Medium preset (8x requested anisotropy).
    RepeatMedium,
    /// A repeating world sheet at the High preset (16x requested anisotropy).
    RepeatHigh,
    /// A clamped world sheet at the Low preset (4x requested anisotropy).
    ClampLow,
    /// A clamped world sheet at the Medium preset (8x requested anisotropy).
    ClampMedium,
    /// A clamped world sheet at the High preset (16x requested anisotropy).
    ClampHigh,
    /// A sky sheet at the Low preset: U repeats (the horizontal seam), V
    /// clamps at the poles (4x requested anisotropy).
    SkyLow,
    /// A sky sheet at the Medium preset (8x requested anisotropy).
    SkyMedium,
    /// A sky sheet at the High preset (16x requested anisotropy).
    SkyHigh,
    /// The retained point-sampled repeating policy; no world preset selects it.
    RepeatNearest,
    /// The fallback sheet and the UI's clamped point-sampled policy.
    ClampNearest,
    /// Clamped linear sampling for reflections, independent of world filtering.
    ClampLinear,
}

impl SamplerPolicy {
    /// Stable label for the GPU object.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::RepeatLow => "places-wgpu-sampler-repeat-low",
            Self::RepeatMedium => "places-wgpu-sampler-repeat-medium",
            Self::RepeatHigh => "places-wgpu-sampler-repeat-high",
            Self::ClampLow => "places-wgpu-sampler-clamp-low",
            Self::ClampMedium => "places-wgpu-sampler-clamp-medium",
            Self::ClampHigh => "places-wgpu-sampler-clamp-high",
            Self::SkyLow => "places-wgpu-sampler-sky-low",
            Self::SkyMedium => "places-wgpu-sampler-sky-medium",
            Self::SkyHigh => "places-wgpu-sampler-sky-high",
            Self::RepeatNearest => "places-wgpu-sampler-repeat-nearest",
            Self::ClampNearest => "places-wgpu-sampler-clamp-nearest",
            Self::ClampLinear => "places-wgpu-sampler-clamp-linear",
        }
    }

    /// The anisotropy degree this policy requests: 4/8/16 for the world
    /// presets, 1 for every specialized policy.
    #[must_use]
    pub const fn requested_anisotropy(self) -> u16 {
        match self {
            Self::RepeatLow | Self::ClampLow | Self::SkyLow => 4,
            Self::RepeatMedium | Self::ClampMedium | Self::SkyMedium => 8,
            Self::RepeatHigh | Self::ClampHigh | Self::SkyHigh => 16,
            Self::RepeatNearest | Self::ClampNearest | Self::ClampLinear => 1,
        }
    }

    /// The full descriptor, every field explicit: no wgpu default is relied on.
    ///
    /// Anisotropy above 1 requires all three filters to be linear, which the
    /// world presets satisfy by construction; the point-sampled and clamped
    /// linear policies request 1.
    #[must_use]
    pub const fn descriptor(self) -> wgpu::SamplerDescriptor<'static> {
        let (address_u, address_v, filter, mip) = match self {
            Self::RepeatLow | Self::RepeatMedium | Self::RepeatHigh => (
                wgpu::AddressMode::Repeat,
                wgpu::AddressMode::Repeat,
                wgpu::FilterMode::Linear,
                wgpu::MipmapFilterMode::Linear,
            ),
            Self::SkyLow | Self::SkyMedium | Self::SkyHigh => (
                wgpu::AddressMode::Repeat,
                wgpu::AddressMode::ClampToEdge,
                wgpu::FilterMode::Linear,
                wgpu::MipmapFilterMode::Linear,
            ),
            Self::ClampLow | Self::ClampMedium | Self::ClampHigh | Self::ClampLinear => (
                wgpu::AddressMode::ClampToEdge,
                wgpu::AddressMode::ClampToEdge,
                wgpu::FilterMode::Linear,
                wgpu::MipmapFilterMode::Linear,
            ),
            Self::RepeatNearest => (
                wgpu::AddressMode::Repeat,
                wgpu::AddressMode::Repeat,
                wgpu::FilterMode::Nearest,
                wgpu::MipmapFilterMode::Nearest,
            ),
            Self::ClampNearest => (
                wgpu::AddressMode::ClampToEdge,
                wgpu::AddressMode::ClampToEdge,
                wgpu::FilterMode::Nearest,
                wgpu::MipmapFilterMode::Nearest,
            ),
        };
        wgpu::SamplerDescriptor {
            label: Some(self.label()),
            address_mode_u: address_u,
            address_mode_v: address_v,
            address_mode_w: address_v,
            mag_filter: filter,
            min_filter: filter,
            mipmap_filter: mip,
            lod_min_clamp: 0.0,
            lod_max_clamp: 32.0,
            compare: None,
            anisotropy_clamp: self.requested_anisotropy(),
            border_color: None,
        }
    }

    /// The descriptor actually handed to the device.
    ///
    /// A world preset on an adapter without
    /// `DownlevelFlags::ANISOTROPIC_FILTERING` keeps its
    /// linear/linear/linear levels and clamps the anisotropy request to 1 —
    /// exactly what wgpu-core would silently do — so the fallback is visible in
    /// the descriptor rather than hidden in the backend. Specialized policies
    /// already request 1 and are unchanged either way.
    #[must_use]
    pub const fn effective_descriptor(
        self,
        anisotropy_supported: bool,
    ) -> wgpu::SamplerDescriptor<'static> {
        let mut descriptor = self.descriptor();
        if !anisotropy_supported {
            descriptor.anisotropy_clamp = 1;
        }
        descriptor
    }
}

/// The policy one uploaded sheet binds with one filtering level.
///
/// The shared fallback is deliberately sampled clamped-nearest in every slot
/// (it is a flat fill, so no filtering mode can change a texel); every other
/// sheet follows its own wrap contract and the selected world preset.
#[must_use]
pub const fn sheet_policy(
    wrap: TextureWrap,
    filtering: TextureFiltering,
    fallback: bool,
) -> SamplerPolicy {
    if fallback {
        SamplerPolicy::ClampNearest
    } else {
        wrap.policy(filtering)
    }
}

/// Diagnostic data for one uploaded texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextureMeta {
    /// Level-0 width in texels.
    pub width: u32,
    /// Level-0 height in texels.
    pub height: u32,
    /// Mip levels allocated and initialized.
    pub mip_levels: u32,
    /// The wgpu format the image uploaded as.
    pub format: wgpu::TextureFormat,
    /// The channel interpretation.
    pub semantic: TextureSemantic,
    /// The quality class whose budget fitted the image.
    pub class: TextureClass,
    /// The level the image was fitted for.
    pub level: TextureQuality,
    /// Where the texture came from; `Pack` is the level-scoped lifetime.
    pub origin: TextureOrigin,
    /// True for the shared fallback sheet.
    pub fallback: bool,
    /// Texel storage the texture occupies, all mip levels included.
    pub resident_bytes: u64,
}

impl TextureMeta {
    /// The longest level-0 edge, in texels.
    #[must_use]
    pub const fn max_edge(&self) -> u32 {
        if self.width > self.height {
            self.width
        } else {
            self.height
        }
    }
}

/// One uploaded texture and the bind groups a draw binds.
///
/// The texture itself is kept alongside the view and the bind groups: dropping
/// the struct releases the GPU allocation once no draw references it.
pub struct GpuTexture {
    /// Kept for ownership; the bind groups reference it.
    texture: wgpu::Texture,
    /// Kept for ownership; the bind groups were built from it.
    view: wgpu::TextureView,
    /// Texture + the Low world sampler policy.
    low_bind_group: wgpu::BindGroup,
    /// Texture + the Medium world sampler policy.
    medium_bind_group: wgpu::BindGroup,
    /// Texture + the High world sampler policy.
    high_bind_group: wgpu::BindGroup,
    meta: TextureMeta,
}

impl GpuTexture {
    /// Uploads one prepared CPU mip chain as a GPU texture.
    ///
    /// `PreparedTexture::prepare` owns every CPU-side decision (the fit and the
    /// chain), so it may run on a worker thread; this function touches only the
    /// device and queue and stays on the caller's thread. Every allocated level
    /// is written before the function returns, so no level can be sampled
    /// uninitialized.
    fn upload_prepared(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        samplers: &Samplers,
        upload: &TextureUpload<'_>,
    ) -> Self {
        let texture = Self::allocate_prepared(device, layout, samplers, upload);
        for (level, image) in upload.prepared.levels.iter().enumerate() {
            write_mip(
                queue,
                &texture.texture,
                u32::try_from(level).unwrap_or(u32::MAX),
                image.as_ref(),
            );
        }
        texture
    }

    fn allocate_prepared(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        samplers: &Samplers,
        upload: &TextureUpload<'_>,
    ) -> Self {
        let prepared = upload.prepared;
        if upload.key.level == TextureQuality::Ultra {
            crate::engine::logging::event(format_args!(
                "[textures] quality=ultra class={:?} logical={} source={}x{} uploaded={}x{} mips={} resident_bytes={} reason={}",
                upload.key.class,
                upload.key.logical,
                prepared.source_width,
                prepared.source_height,
                prepared.width,
                prepared.height,
                prepared.mip_levels,
                prepared.resident_bytes,
                prepared.fit_reason,
            ));
        }
        let format = upload.key.semantic.format();
        let mip_levels = prepared.mip_levels.max(1);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-texture"),
            size: wgpu::Extent3d {
                width: prepared.width.max(1),
                height: prepared.height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: mip_levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        // The fallback sheet binds the reference's clamped nearest sampler in
        // every slot: it is a solid fill, so no filtering level can disagree
        // about a texel. Every other texture follows its own wrap contract and
        // the three world presets, so switching levels is a bind-group handle
        // swap with no re-upload.
        let bind_group_for = |filtering: TextureFiltering| {
            create_bind_group(
                device,
                layout,
                &view,
                samplers.get(sheet_policy(upload.key.wrap, filtering, upload.fallback)),
            )
        };
        let low_bind_group = bind_group_for(TextureFiltering::Low);
        let medium_bind_group = bind_group_for(TextureFiltering::Medium);
        let high_bind_group = bind_group_for(TextureFiltering::High);

        Self {
            texture,
            view,
            low_bind_group,
            medium_bind_group,
            high_bind_group,
            meta: TextureMeta {
                width: prepared.width,
                height: prepared.height,
                mip_levels,
                format,
                semantic: upload.key.semantic,
                class: upload.key.class,
                level: upload.key.level,
                origin: upload.origin,
                fallback: upload.fallback,
                resident_bytes: prepared.resident_bytes,
            },
        }
    }

    /// The bind group for one filtering level.
    ///
    /// The fallback sheet answers the same clamped nearest policy for all
    /// three.
    #[must_use]
    pub const fn bind_group(&self, filtering: TextureFiltering) -> &wgpu::BindGroup {
        match filtering {
            TextureFiltering::Low => &self.low_bind_group,
            TextureFiltering::Medium => &self.medium_bind_group,
            TextureFiltering::High => &self.high_bind_group,
        }
    }

    /// The texture view, for a caller that builds its own bind group against a
    /// different layout (a material's normal-map binding).
    ///
    /// Kept narrow on purpose: the texture and view stay private so the cache
    /// remains the only creator of GPU textures.
    #[must_use]
    pub const fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    /// Plain-data facts about the upload.
    #[must_use]
    pub const fn meta(&self) -> &TextureMeta {
        &self.meta
    }

    /// True for the shared fallback sheet.
    #[must_use]
    pub const fn is_fallback(&self) -> bool {
        self.meta.fallback
    }
}

/// The explicit inputs of one [`GpuTexture`] upload.
struct TextureUpload<'a> {
    key: &'a TextureKey,
    prepared: &'a PreparedTexture,
    origin: TextureOrigin,
    fallback: bool,
}

/// Only fitted and downsampled levels require new pixel ownership.
enum MipImage {
    Source(Arc<RawImage>),
    Owned(RawImage),
}

impl AsRef<RawImage> for MipImage {
    fn as_ref(&self) -> &RawImage {
        match self {
            Self::Source(image) => image,
            Self::Owned(image) => image,
        }
    }
}

/// One texture's CPU-side upload data.
///
/// [`Self::prepare`] owns everything the upload needs before the device is
/// touched — the quality fit and the full box-filtered mip chain — and the
/// result contains only immutable pixels, with no device handles.
struct PreparedTexture {
    /// Level-0 width in texels, after the fit.
    width: u32,
    /// Level-0 height in texels, after the fit.
    height: u32,
    /// Original decoded width before any quality or device fit.
    source_width: u32,
    /// Original decoded height before any quality or device fit.
    source_height: u32,
    /// Why the uploaded edge differs from the source edge, if it does.
    fit_reason: &'static str,
    /// Mip levels in [`Self::levels`].
    mip_levels: u32,
    /// Level zero can share the immutable source.
    levels: Vec<MipImage>,
    /// Texel storage every level occupies, matching [`TextureMeta`].
    resident_bytes: u64,
}

/// Estimated RGBA8 mip-chain bytes after fitting one image to `edge`.
#[must_use]
pub(super) fn mip_chain_bytes(image: &RawImage, edge: u32) -> u64 {
    let (source_width, source_height) = image
        .downscaled_dimensions(edge)
        .unwrap_or((image.width, image.height));
    let mut width = source_width.max(1);
    let mut height = source_height.max(1);
    let mut bytes = 0_u64;
    loop {
        bytes = bytes.saturating_add(
            u64::from(width)
                .saturating_mul(u64::from(height))
                .saturating_mul(4),
        );
        if width == 1 && height == 1 {
            break;
        }
        width = (width / 2).max(1);
        height = (height / 2).max(1);
    }
    bytes
}

impl PreparedTexture {
    /// Fits `image` for the key's texture budget and generates the full CPU
    /// mip chain.
    ///
    /// Pure CPU work with no shared state, so it is safe to run on a worker
    /// thread; the result is byte-identical whether it runs there or serially.
    fn prepare(
        image: &RawImage,
        level: TextureQuality,
        semantic: TextureSemantic,
        device_max_edge: u32,
    ) -> Self {
        let max_edge = level.edge().min(device_max_edge);
        let base = image.downscaled_dimensions(max_edge).map_or_else(
            || image.clone(),
            |(width, height)| {
                if semantic == TextureSemantic::BaseColorDisplay {
                    crate::engine::materials::color::resize_color(image, width, height)
                } else {
                    image
                        .downscaled_to(max_edge)
                        .unwrap_or_else(|| image.clone())
                }
            },
        );
        let mut output = Self::base(image, MipImage::Owned(base), level, max_edge);
        output.generate(semantic, None);
        output
    }

    fn staged(
        image: &Arc<RawImage>,
        level: TextureQuality,
        semantic: TextureSemantic,
        device_max_edge: u32,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Option<Self> {
        let max_edge = level.edge().min(device_max_edge);
        let base = if let Some((width, height)) = image.downscaled_dimensions(max_edge) {
            MipImage::Owned(if semantic == TextureSemantic::BaseColorDisplay {
                crate::engine::materials::color::resize_color_checked(
                    image, width, height, cancelled,
                )?
            } else {
                image.downscaled_rows(max_edge, Some(cancelled))?
            })
        } else {
            let _work = crate::engine::perf::workload::span("mip_shared", image.rgba.len());
            MipImage::Source(Arc::clone(image))
        };
        let mut output = Self::base(image, base, level, max_edge);
        output.generate(semantic, Some(cancelled));
        (!cancelled.load(std::sync::atomic::Ordering::Acquire)).then_some(output)
    }

    fn base(image: &RawImage, fitted: MipImage, level: TextureQuality, max_edge: u32) -> Self {
        let width = fitted.as_ref().width;
        let height = fitted.as_ref().height;
        let fit_reason = if width == image.width && height == image.height {
            "source"
        } else if max_edge < level.edge() {
            "device-limit"
        } else {
            "quality-budget"
        };
        let mip_levels = mip_level_count(width, height);
        let mut levels = Vec::with_capacity(usize::try_from(mip_levels).unwrap_or(0));
        levels.push(fitted);
        Self {
            width,
            height,
            source_width: image.width,
            source_height: image.height,
            fit_reason,
            mip_levels,
            levels,
            resident_bytes: level_bytes(width, height),
        }
    }

    fn generate(
        &mut self,
        semantic: TextureSemantic,
        cancelled: Option<&std::sync::atomic::AtomicBool>,
    ) {
        for _ in 1..self.mip_levels {
            if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire)) {
                return;
            }
            let Some(parent) = self.levels.last().map(AsRef::as_ref) else {
                return;
            };
            let half = if semantic == TextureSemantic::BaseColorDisplay {
                let width = (parent.width / 2).max(1);
                let height = (parent.height / 2).max(1);
                if let Some(flag) = cancelled {
                    let Some(output) = crate::engine::materials::color::resize_color_checked(
                        parent, width, height, flag,
                    ) else {
                        return;
                    };
                    output
                } else {
                    crate::engine::materials::color::resize_color(parent, width, height)
                }
            } else {
                halve_image(parent, cancelled)
            };
            self.resident_bytes = self
                .resident_bytes
                .saturating_add(level_bytes(half.width, half.height));
            self.levels.push(MipImage::Owned(half));
        }
    }

    /// One level exactly as given: the shared fallback sheet's contract (the
    /// reference never mip-chains it).
    fn single(image: RawImage) -> Self {
        let resident_bytes = level_bytes(image.width, image.height);
        Self {
            width: image.width,
            height: image.height,
            source_width: image.width,
            source_height: image.height,
            fit_reason: "source",
            mip_levels: 1,
            levels: vec![MipImage::Owned(image)],
            resident_bytes,
        }
    }
}

/// The twelve shared samplers the world and every later pass use.
///
/// The six world presets are created with
/// [`SamplerPolicy::effective_descriptor`], so an adapter without anisotropic
/// filtering gets the same linear levels at a 1x clamp.
#[derive(Clone)]
struct Samplers {
    repeat_low: wgpu::Sampler,
    repeat_medium: wgpu::Sampler,
    repeat_high: wgpu::Sampler,
    clamp_low: wgpu::Sampler,
    clamp_medium: wgpu::Sampler,
    clamp_high: wgpu::Sampler,
    sky_low: wgpu::Sampler,
    sky_medium: wgpu::Sampler,
    sky_high: wgpu::Sampler,
    repeat_nearest: wgpu::Sampler,
    clamp_nearest: wgpu::Sampler,
    clamp_linear: wgpu::Sampler,
}

impl Samplers {
    /// Creates the shared samplers once per device.
    fn new(device: &wgpu::Device, anisotropy_supported: bool) -> Self {
        let create = |policy: SamplerPolicy| {
            device.create_sampler(&policy.effective_descriptor(anisotropy_supported))
        };
        Self {
            repeat_low: create(SamplerPolicy::RepeatLow),
            repeat_medium: create(SamplerPolicy::RepeatMedium),
            repeat_high: create(SamplerPolicy::RepeatHigh),
            clamp_low: create(SamplerPolicy::ClampLow),
            clamp_medium: create(SamplerPolicy::ClampMedium),
            clamp_high: create(SamplerPolicy::ClampHigh),
            sky_low: create(SamplerPolicy::SkyLow),
            sky_medium: create(SamplerPolicy::SkyMedium),
            sky_high: create(SamplerPolicy::SkyHigh),
            repeat_nearest: create(SamplerPolicy::RepeatNearest),
            clamp_nearest: create(SamplerPolicy::ClampNearest),
            clamp_linear: create(SamplerPolicy::ClampLinear),
        }
    }

    /// The sampler for a policy.
    const fn get(&self, policy: SamplerPolicy) -> &wgpu::Sampler {
        match policy {
            SamplerPolicy::RepeatLow => &self.repeat_low,
            SamplerPolicy::RepeatMedium => &self.repeat_medium,
            SamplerPolicy::RepeatHigh => &self.repeat_high,
            SamplerPolicy::ClampLow => &self.clamp_low,
            SamplerPolicy::ClampMedium => &self.clamp_medium,
            SamplerPolicy::ClampHigh => &self.clamp_high,
            SamplerPolicy::SkyLow => &self.sky_low,
            SamplerPolicy::SkyMedium => &self.sky_medium,
            SamplerPolicy::SkyHigh => &self.sky_high,
            SamplerPolicy::RepeatNearest => &self.repeat_nearest,
            SamplerPolicy::ClampNearest => &self.clamp_nearest,
            SamplerPolicy::ClampLinear => &self.clamp_linear,
        }
    }
}

/// What one cache lookup did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheOutcome {
    /// The texture was decoded, fitted, mip-generated and uploaded.
    Uploaded,
    /// The renderer already held this exact semantic texture.
    Reused,
}

/// One texture a [`TextureCache::get_or_upload_batch`] call must make resident.
///
/// The batch counterpart of a single upload call: the caller builds the full
/// semantic key ([`TextureKey::new`] for a resolved material texture, or the
/// literal fields for a clamped fixture/prop sheet — logical id, semantic,
/// class, level and [`TextureWrap::Clamp`], exactly like
/// [`TextureCache::get_or_upload_fitted`]), names the decoded source image and
/// the origin that selects the cache lifetime.
pub struct TextureUploadRequest<'a> {
    /// The full semantic identity; the batch reuses it verbatim.
    pub key: TextureKey,
    /// The decoded source image the fit and the mip chain run on.
    pub image: &'a RawImage,
    /// Where the image came from; also its cache lifetime.
    pub origin: TextureOrigin,
}

/// Prepares every request's CPU data in parallel, one slot per request.
///
/// Use the shared CPU executor and disjoint slots. The caller retains the
/// batch memory cap and uploads in original order, including inline retries.
fn prepare_textures(
    requests: &[&TextureUploadRequest<'_>],
    device_max_edge: u32,
) -> Vec<Option<PreparedTexture>> {
    let mut slots: Vec<_> = requests.iter().map(|request| (*request, None)).collect();
    crate::engine::runtime_work::for_each_mut(&mut slots, 2, |(request, slot)| {
        let prepared = std::panic::catch_unwind(|| {
            PreparedTexture::prepare(
                request.image,
                request.key.level,
                request.key.semantic,
                device_max_edge,
            )
        });
        match prepared {
            Ok(texture) => *slot = Some(texture),
            Err(payload) => crate::engine::logging::warn(format!(
                "[textures] preparation worker panicked: {}; using serial fallback",
                crate::engine::logging::panic_message(payload.as_ref())
            )),
        }
    });
    slots.into_iter().map(|(_, slot)| slot).collect()
}

pub(super) type PlannedImages = HashMap<(TextureKey, bool), u64>;

/// Sub-allocation of the existing world reserve, including the full wgpu
/// staging chain for synchronous late users. The limit applies to their sum.
pub(super) const LATE_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone)]
struct InstallTexturePolicy {
    planned: PlannedImages,
    templates: std::collections::HashSet<TextureKey>,
    late_bytes: u64,
    runtime: bool,
    extra_limit: u64,
    error: Option<String>,
}

/// The renderer-owned cache from semantic texture identity to GPU textures.
///
/// Two retention policies:
///
/// * catalog and diagnostic textures retain bounded prior-upload data, so
///   switching back can reuse them;
/// * pack textures (`TextureOrigin::Pack`) are dropped at the next level
///   upload, because a pack is owned by one level.
///
/// The fallback sheet, the bind group layout and the samplers are created once
/// and never dropped until the renderer is.
#[derive(Clone)]
pub struct TextureCache {
    layout: wgpu::BindGroupLayout,
    samplers: Samplers,
    /// Whether the adapter filters anisotropically; the world presets clamp
    /// their request to 1x when it does not.
    anisotropy_supported: bool,
    model_keys: model_keys::ModelImageKeys,
    persistent: HashMap<TextureKey, Arc<GpuTexture>>,
    level: HashMap<TextureKey, Arc<GpuTexture>>,
    fallback: Arc<GpuTexture>,
    strip_submitted: u64,
    install_policy: Option<InstallTexturePolicy>,
}

impl TextureCache {
    pub(super) fn remember_plan_keys(&mut self, keys: Vec<(std::sync::Weak<RawImage>, String)>) {
        for (source, key) in keys {
            self.model_keys.remember(source, key);
        }
    }

    pub(super) fn begin_install_plan(&mut self, planned: PlannedImages) {
        self.install_policy = Some(InstallTexturePolicy {
            planned,
            templates: std::collections::HashSet::new(),
            late_bytes: 0,
            runtime: false,
            extra_limit: 0,
            error: None,
        });
    }

    pub(super) fn retain_templates<'a>(
        &mut self,
        sources: impl Iterator<Item = &'a TextureSource>,
    ) {
        if let Some(policy) = &mut self.install_policy {
            policy
                .templates
                .extend(sources.map(|source| source.key.clone()));
        }
    }

    pub(super) fn allow_auxiliary(&mut self, key: &TextureKey, origin: TextureOrigin, bytes: u64) {
        if let Some(policy) = self.install_policy.as_mut() {
            let _prior = policy
                .planned
                .insert((key.clone(), origin == TextureOrigin::Pack), bytes);
        }
    }

    pub(super) fn planned_source(&self, source: &TextureSource) -> bool {
        self.install_policy.as_ref().is_none_or(|policy| {
            policy
                .planned
                .contains_key(&(source.key.clone(), source.origin == TextureOrigin::Pack))
        })
    }

    /// Publish with no implicit misses. Installed runtime callers may later
    /// buy an explicit allocation from the same world admission budget.
    pub(super) const fn begin_runtime(&mut self) {
        if let Some(policy) = self.install_policy.as_mut() {
            policy.runtime = true;
            policy.extra_limit = 0;
        }
    }

    pub(super) fn finish_install_plan(&mut self) {
        self.install_policy = None;
    }

    pub(super) fn runtime_extra_bytes(&self) -> u64 {
        self.install_policy
            .as_ref()
            .filter(|p| p.runtime)
            .map_or(0, |p| p.late_bytes.saturating_sub(LATE_IMAGE_BYTES))
    }

    pub(super) fn set_runtime_extra_limit(&mut self, headroom: u64, installing: bool) {
        if let Some(p) = self.install_policy.as_mut().filter(|p| p.runtime) {
            // Freeze both the reserve and extra capacity during a staged world.
            p.extra_limit = if installing {
                p.late_bytes
            } else {
                LATE_IMAGE_BYTES.saturating_add(headroom)
            };
        }
    }

    fn image_charge(source: &TextureSource, device_edge: u32, cached: bool) -> (u64, u64) {
        let edge = source.key.level.edge().min(device_edge);
        let bytes = mip_chain_bytes(&source.image, edge);
        let charge = if cached {
            bytes
        } else {
            // Queue staging may pad each row. Retain the full charge until
            // this world retires rather than guessing the driver's lifetime.
            bytes.saturating_add(aligned_chain_bytes(&source.image, edge))
        };
        (bytes, charge)
    }

    pub(super) fn preflight_runtime_sources(
        &self,
        sources: &[TextureSource],
        device_edge: u32,
    ) -> Result<(), String> {
        let Some(policy) = self.install_policy.as_ref().filter(|p| p.runtime) else {
            return Ok(());
        };
        let mut used = policy.late_bytes;
        let mut seen = std::collections::HashSet::new();
        for source in sources {
            let identity = (source.key.clone(), source.origin == TextureOrigin::Pack);
            let cached = self.get(&source.key, source.origin).is_some();
            if (cached && policy.planned.contains_key(&identity)) || !seen.insert(identity) {
                continue;
            }
            used = used.saturating_add(Self::image_charge(source, device_edge, cached).1);
            if used > policy.extra_limit {
                return Err(format!(
                    "[map-budget] runtime texture {} refused before changing the active object",
                    source.key.logical
                ));
            }
        }
        Ok(())
    }

    pub(super) fn take_strip_submission(&mut self) -> u64 {
        std::mem::take(&mut self.strip_submitted)
    }

    pub(super) fn take_install_error(&mut self) -> Option<String> {
        self.install_policy
            .as_mut()
            .and_then(|policy| policy.error.take())
    }

    fn check_prepared_key(
        &self,
        key: &TextureKey,
        origin: TextureOrigin,
        bytes: u64,
    ) -> Result<(), String> {
        if let Some(policy) = self.install_policy.as_ref()
            && policy
                .planned
                .get(&(key.clone(), origin == TextureOrigin::Pack))
                .is_none_or(|planned| *planned < bytes)
        {
            return Err(format!(
                "Unplanned prepared texture {} ({} bytes)",
                key.logical, bytes
            ));
        }
        Ok(())
    }

    fn check_implicit_use(
        &mut self,
        key: &TextureKey,
        origin: TextureOrigin,
        bytes: u64,
        cached: bool,
        synchronous: bool,
        padded_staging: u64,
    ) -> bool {
        let Some(policy) = self.install_policy.as_mut() else {
            return true;
        };
        let identity = (key.clone(), origin == TextureOrigin::Pack);
        if cached
            && policy
                .planned
                .get(&identity)
                .is_some_and(|planned| *planned >= bytes)
        {
            return true;
        }
        if synchronous && (policy.runtime || key.logical == "engine:caustics_01") {
            let charge = if cached {
                bytes
            } else {
                bytes.saturating_add(padded_staging)
            };
            let limit = if policy.runtime {
                policy.extra_limit
            } else {
                LATE_IMAGE_BYTES
            };
            if policy.late_bytes.saturating_add(charge) <= limit {
                policy.late_bytes = policy.late_bytes.saturating_add(charge);
                let _prior = policy.planned.insert(identity, bytes);
                crate::engine::logging::info(format!(
                    "[map-budget-late-image] {} bytes={} cached={} allowance_used={}",
                    key.logical, bytes, cached, policy.late_bytes
                ));
                return true;
            }
        }
        if policy.runtime {
            crate::engine::logging::warn_once(
                format!("runtime-image-budget:{}", key.logical),
                format!(
                    "[map-budget] runtime texture {} refused ({} bytes); no allocation",
                    key.logical, bytes
                ),
            );
            return false;
        }
        if policy.error.is_none() {
            policy.error = Some(format!(
                "Unstaged texture {} ({} bytes) cannot be allocated in this GPU transaction",
                key.logical, bytes
            ));
        }
        false
    }

    pub fn model_image_key(&mut self, image: &Arc<RawImage>) -> String {
        self.model_keys.key(image)
    }
    pub fn cached_model_image_key(&self, image: &Arc<RawImage>) -> Option<String> {
        self.model_keys.get(image)
    }

    /// Creates the layout, the shared samplers and the fallback sheet.
    ///
    /// `anisotropy_supported` is the adapter's
    /// `DownlevelFlags::ANISOTROPIC_FILTERING` capability: when it is false the
    /// world presets are created with their anisotropy request clamped to 1
    /// (their linear/linear/linear filtering is unchanged). GPU work at
    /// construction is exactly one 2x2 upload; every level-scoped texture is
    /// created later, at that level's upload.
    #[must_use]
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, anisotropy_supported: bool) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("places-wgpu-texture-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let samplers = Samplers::new(device, anisotropy_supported);
        let fallback = Arc::new(GpuTexture::upload_prepared(
            device,
            queue,
            &layout,
            &samplers,
            &TextureUpload {
                key: &TextureKey {
                    logical: FALLBACK_TEXTURE_KEY.to_string(),
                    semantic: TextureSemantic::BaseColorDisplay,
                    class: TextureClass::Surface,
                    // The fallback sheet is never downscaled, so it is
                    // level-independent; the key only records which level's
                    // metadata describes it.
                    level: TextureQuality::Standard,
                    wrap: TextureWrap::Repeat,
                },
                prepared: &PreparedTexture::single(fallback_white_image()),
                origin: TextureOrigin::Catalog,
                fallback: true,
            },
        ));
        Self {
            layout,
            samplers,
            anisotropy_supported,
            model_keys: model_keys::ModelImageKeys::default(),
            persistent: HashMap::new(),
            level: HashMap::new(),
            fallback,
            strip_submitted: 0,
            install_policy: None,
        }
    }

    /// Whether the adapter filters anisotropically.
    ///
    /// False means the three world presets were created with their anisotropy
    /// request clamped to 1x; the startup diagnostic reports it once.
    #[must_use]
    pub const fn anisotropy_supported(&self) -> bool {
        self.anisotropy_supported
    }

    /// The texture + sampler bind group layout (pipeline group 1).
    ///
    /// Created once and shared by every world pipeline rebuild, so a changed
    /// surface format never invalidates a cached bind group.
    #[must_use]
    pub const fn layout(&self) -> &wgpu::BindGroupLayout {
        &self.layout
    }

    /// The shared fallback sheet, for a draw with no base texture.
    #[must_use]
    pub fn fallback(&self) -> Arc<GpuTexture> {
        Arc::clone(&self.fallback)
    }

    /// One shared sampler by policy, for a caller that builds a bind group
    /// against a different layout (a material's normal-map binding).
    #[must_use]
    pub const fn sampler(&self, policy: SamplerPolicy) -> &wgpu::Sampler {
        self.samplers.get(policy)
    }

    /// Drops the previous level's pack textures.
    ///
    /// Called once per level upload, before the new level resolves its
    /// textures; prior catalog entries are retained within a bounded budget.
    pub fn begin_level(&mut self) {
        self.model_keys.retain_live();
        self.level.clear();
        self.trim_retained(256, 256 * 1024 * 1024);
    }

    /// Bounds old cache references before upload, never between draws or
    /// sheets of the same upload. Active worlds retain independent Arcs.
    fn trim_retained(&mut self, max_entries: usize, max_bytes: u64) {
        let mut bytes = self.persistent.values().fold(0_u64, |total, image| {
            total.saturating_add(image.meta().resident_bytes)
        });
        if self.persistent.len() <= max_entries && bytes <= max_bytes {
            return;
        }
        let mut candidates: Vec<_> = self
            .persistent
            .iter()
            .map(|(key, image)| (key.clone(), image.meta().resident_bytes))
            .collect();
        // Debug identity is only an eviction tie-break, never a texture key.
        candidates.sort_by_cached_key(|(key, size)| (std::cmp::Reverse(*size), format!("{key:?}")));
        for (key, size) in candidates {
            if self.persistent.len() <= max_entries && bytes <= max_bytes {
                break;
            }
            drop(self.persistent.remove(&key));
            bytes = bytes.saturating_sub(size);
        }
    }

    /// Release fitted cache entries. An active spawn template owns a
    /// resident sheet until its install plan retires.
    ///
    /// The quality profile is part of a texture's identity, so a profile change
    /// releases the old fits; the fallback sheet and the layout survive. The
    /// loaded level's draws keep their `Arc`s alive until the rebuild replaces
    /// them, so no frame can bind a freed texture.
    pub fn release_profile_textures(&mut self) {
        self.persistent.retain(|key, _| {
            self.install_policy
                .as_ref()
                .is_some_and(|plan| plan.templates.contains(key))
        });
        self.level.clear();
    }

    /// Drop cache-only sheets after a replacement world commits. Every active
    /// draw/bank owns its own Arc, and queue work retains native views/fences.
    /// Count aliases across both indices before deciding whether a sheet is idle.
    pub fn release_unreferenced(&mut self) {
        self.model_keys.retain_live();
        let references = self.cache_references();
        let active = |image: &Arc<GpuTexture>| {
            Arc::strong_count(image) > references.get(&Arc::as_ptr(image)).copied().unwrap_or(0)
        };
        self.persistent.retain(|key, image| {
            active(image)
                || self
                    .install_policy
                    .as_ref()
                    .is_some_and(|plan| plan.templates.contains(key))
        });
        self.level.retain(|_, image| active(image));
    }

    fn cache_references(&self) -> HashMap<*const GpuTexture, usize> {
        self.persistent.values().chain(self.level.values()).fold(
            HashMap::new(),
            |mut entries, image| {
                let count = entries.entry(Arc::as_ptr(image)).or_insert(0_usize);
                *count = count.saturating_add(1);
                entries
            },
        )
    }

    /// The world plan already pays for draw and spawn-template sheets.
    /// Include aliases in the cache reference count before testing ownership.
    pub(super) fn idle_texel_bytes(&self) -> u64 {
        let mut references = self.cache_references();
        let templates: std::collections::HashSet<_> = self
            .install_policy
            .iter()
            .flat_map(|policy| &policy.templates)
            .filter_map(|key| self.persistent.get(key).map(Arc::as_ptr))
            .collect();
        self.persistent
            .values()
            .chain(self.level.values())
            .fold(0, |bytes, image| {
                if !templates.contains(&Arc::as_ptr(image))
                    && references.remove(&Arc::as_ptr(image)) == Some(Arc::strong_count(image))
                {
                    bytes.saturating_add(image.meta().resident_bytes)
                } else {
                    bytes
                }
            })
    }

    /// Cache-owned references only: active/pending draws can retain additional
    /// sheets, and a cloned cache can share the same underlying allocations.
    #[cfg(feature = "visual-diagnostics")]
    pub fn diagnostic_retention(&self) -> serde_json::Value {
        let references = self.cache_references();
        let index_bytes = |entries: &HashMap<TextureKey, Arc<GpuTexture>>| {
            let mut index_seen = std::collections::HashSet::new();
            entries.values().fold(0_u64, |bytes, image| {
                if index_seen.insert(Arc::as_ptr(image)) {
                    bytes.saturating_add(image.meta().resident_bytes)
                } else {
                    bytes
                }
            })
        };
        let mut seen = std::collections::HashSet::new();
        let mut retained = 0_u64;
        let mut idle = 0_u64;
        let mut idle_entries = 0_usize;
        for (key, image) in self.persistent.iter().chain(&self.level) {
            if seen.insert(Arc::as_ptr(image)) {
                retained = retained.saturating_add(image.meta().resident_bytes);
                if Arc::strong_count(image)
                    <= references.get(&Arc::as_ptr(image)).copied().unwrap_or(0)
                    && !self
                        .install_policy
                        .as_ref()
                        .is_some_and(|plan| plan.templates.contains(key))
                {
                    idle = idle.saturating_add(image.meta().resident_bytes);
                    idle_entries = idle_entries.saturating_add(1);
                }
            }
        }
        serde_json::json!({"template_sheets":self.install_policy.as_ref().map_or(0,|plan|plan.templates.len()),"persistent_entries":self.persistent.len(),"persistent_texel_bytes":index_bytes(&self.persistent),"level_entries":self.level.len(),"level_texel_bytes":index_bytes(&self.level),"unique_texel_bytes":retained,"idle_unique_texel_bytes":idle,"idle_unique_entries":idle_entries,"scope":"Unique cache sheet handles across both indices. Active draw owners overlap these bytes and are not added again."})
    }

    /// Returns the cached GPU texture for one resolved texture, uploading it
    /// (fit, mip chain, view, bind groups) when it is not cached yet.
    ///
    /// The key is the semantic identity, so fifty surfaces referencing one
    /// texture upload once; the caller only has to ask for the same
    /// [`ResolvedTexture`] under the same semantic and level.
    #[must_use]
    pub fn get_or_upload(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        resolved: &ResolvedTexture,
        semantic: TextureSemantic,
        level: TextureQuality,
    ) -> (CacheOutcome, Arc<GpuTexture>) {
        let key = TextureKey::new(resolved, semantic, level);
        self.get_or_upload_key(device, queue, key, resolved.image.as_ref(), resolved.origin)
    }

    /// Uploads one fitted, clamped single-use sheet under a logical key.
    ///
    /// The prop and fixture sheets are not part of the level's material table:
    /// a model's own PNG and a fixture family's face arrive as decoded
    /// [`RawImage`]s with their own session key. Their GPU identity is the same
    /// kind of cache entry, clamped because fitted UVs never repeat.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "one upload entry point: device/queue plus the fitted sheet's identity"
    )] // one upload entry point: device/queue plus the fitted sheet's identity
    pub fn get_or_upload_fitted(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        logical: &str,
        image: &RawImage,
        class: TextureClass,
        origin: TextureOrigin,
        level: TextureQuality,
    ) -> (CacheOutcome, Arc<GpuTexture>) {
        let key = TextureKey {
            logical: logical.to_string(),
            semantic: TextureSemantic::BaseColorDisplay,
            class,
            level,
            wrap: TextureWrap::Clamp,
        };
        self.get_or_upload_key(device, queue, key, image, origin)
    }

    /// Uploads one level sheet under an explicit cache identity.
    ///
    /// Used by the sky, whose equirectangular sheet repeats in U (the seam) and
    /// clamps in V (the poles): the caller builds the full [`TextureKey`] and
    /// this is the one upload path, so a bespoke identity cannot bypass the
    /// cache's retirement rules.
    pub fn get_or_upload_with_key(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: TextureKey,
        image: &RawImage,
        origin: TextureOrigin,
    ) -> (CacheOutcome, Arc<GpuTexture>) {
        self.get_or_upload_key(device, queue, key, image, origin)
    }

    /// Resolves many textures at once: cache hits immediately, the CPU
    /// preparation of the misses in parallel, then one serial upload pass.
    ///
    /// The returned entries are aligned with `requests`, in request order. The
    /// heavy CPU work (the quality fit and the box-filtered mip chain) is the
    /// part that parallelizes; device object creation and
    /// `Queue::write_texture` run here on the caller's thread, so no GPU handle
    /// or queue is ever shared. Results are byte-identical to calling
    /// [`Self::get_or_upload`]/[`Self::get_or_upload_fitted`] once per distinct
    /// request in order, and a duplicate key inside one batch resolves like the
    /// serial path: the first occurrence may upload, later occurrences reuse it.
    #[must_use]
    pub fn get_or_upload_batch(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        requests: &[TextureUploadRequest<'_>],
    ) -> Vec<(CacheOutcome, Arc<GpuTexture>)> {
        enum Plan {
            /// Already resident: the cache handed out its `Arc`.
            Resident(Arc<GpuTexture>),
            /// A miss; the index of its entry in `misses`.
            Miss(usize),
            /// A later occurrence of a miss in this batch; the same index.
            Duplicate(usize),
        }

        let mut plans: Vec<Plan> = Vec::with_capacity(requests.len());
        let mut misses: Vec<&TextureUploadRequest<'_>> = Vec::new();
        // Identity includes the lifetime: the same key can be a catalog entry
        // and a pack entry, and those are two cache entries.
        let mut first_pending: HashMap<(&TextureKey, bool), usize> = HashMap::new();
        for request in requests {
            self.retire_prior_revision(&request.key, request.origin);
            let entry = self.get(&request.key, request.origin).cloned();
            if !self.check_batch_request(
                request,
                entry.is_some(),
                device.limits().max_texture_dimension_2d,
            ) {
                plans.push(Plan::Resident(self.fallback()));
                continue;
            }
            if let Some(texture) = entry {
                plans.push(Plan::Resident(texture));
                continue;
            }
            let identity = (&request.key, request.origin == TextureOrigin::Pack);
            if let Some(&slot) = first_pending.get(&identity) {
                plans.push(Plan::Duplicate(slot));
                continue;
            }
            let slot = misses.len();
            let _previous_value = first_pending.insert(identity, slot);
            misses.push(request);
            plans.push(Plan::Miss(slot));
        }

        let mut uploaded: Vec<(CacheOutcome, Arc<GpuTexture>)> = Vec::with_capacity(misses.len());
        let batch_size = if misses
            .iter()
            .any(|request| request.key.level == TextureQuality::Ultra)
        {
            1
        } else {
            8
        };
        let device_max_edge = device.limits().max_texture_dimension_2d;
        for group in misses.chunks(batch_size) {
            let prepared = prepare_textures(group, device_max_edge);
            for (request, slot) in group.iter().zip(prepared) {
                // Retry unfinished slots inline using the same preparation.
                let prepared_texture = slot.unwrap_or_else(|| {
                    PreparedTexture::prepare(
                        request.image,
                        request.key.level,
                        request.key.semantic,
                        device_max_edge,
                    )
                });
                let texture = Arc::new(GpuTexture::upload_prepared(
                    device,
                    queue,
                    &self.layout,
                    &self.samplers,
                    &TextureUpload {
                        key: &request.key,
                        prepared: &prepared_texture,
                        origin: request.origin,
                        fallback: false,
                    },
                ));
                drop(
                    self.map_mut(request.origin)
                        .insert(request.key.clone(), Arc::clone(&texture)),
                );
                uploaded.push((CacheOutcome::Uploaded, texture));
            }
        }
        crate::engine::perf::startup_mark("textures: CPU prepare/GPU upload");

        plans
            .into_iter()
            .map(|plan| match plan {
                Plan::Resident(texture) => (CacheOutcome::Reused, texture),
                // A miss uploaded in this batch reports its upload; a later
                // occurrence of the same identity is a reuse, exactly like the
                // serial path.
                Plan::Miss(slot) => uploaded.get(slot).map_or_else(
                    || (CacheOutcome::Reused, self.fallback()),
                    |entry| (entry.0, Arc::clone(&entry.1)),
                ),
                Plan::Duplicate(slot) => uploaded.get(slot).map_or_else(
                    || (CacheOutcome::Reused, self.fallback()),
                    |entry| (CacheOutcome::Reused, Arc::clone(&entry.1)),
                ),
            })
            .collect()
    }

    fn check_batch_request(
        &mut self,
        request: &TextureUploadRequest<'_>,
        cached: bool,
        device_max_edge: u32,
    ) -> bool {
        if self.install_policy.is_none() {
            return true;
        }
        let edge = request.key.level.edge().min(device_max_edge);
        let bytes = mip_chain_bytes(request.image, edge);
        self.check_implicit_use(&request.key, request.origin, bytes, cached, false, 0)
    }

    /// The shared body of both single-texture upload entry points.
    ///
    /// The key carries the class and level the fit needs, so no caller can
    /// pass values that disagree with the cache identity.
    fn get_or_upload_key(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: TextureKey,
        image: &RawImage,
        origin: TextureOrigin,
    ) -> (CacheOutcome, Arc<GpuTexture>) {
        self.retire_prior_revision(&key, origin);
        let entry = self.get(&key, origin).cloned();
        if self.install_policy.is_some() {
            let edge = key
                .level
                .edge()
                .min(device.limits().max_texture_dimension_2d);
            let bytes = mip_chain_bytes(image, edge);
            if !self.check_implicit_use(
                &key,
                origin,
                bytes,
                entry.is_some(),
                true,
                aligned_chain_bytes(image, edge),
            ) {
                return (CacheOutcome::Reused, self.fallback());
            }
        }
        if let Some(texture) = entry {
            return (CacheOutcome::Reused, texture);
        }
        let prepared = PreparedTexture::prepare(
            image,
            key.level,
            key.semantic,
            device.limits().max_texture_dimension_2d,
        );
        let texture = Arc::new(GpuTexture::upload_prepared(
            device,
            queue,
            &self.layout,
            &self.samplers,
            &TextureUpload {
                key: &key,
                prepared: &prepared,
                origin,
                fallback: false,
            },
        ));
        drop(self.map_mut(origin).insert(key, Arc::clone(&texture)));
        (CacheOutcome::Uploaded, texture)
    }

    /// Cache eviction never invalidates the Arcs held by a resident world.
    fn retire_prior_revision(&mut self, key: &TextureKey, origin: TextureOrigin) {
        let Some(source) = revision_source(&key.logical) else {
            return;
        };
        self.map_mut(origin).retain(|stored, _| {
            stored.logical == key.logical
                || revision_source(&stored.logical).is_none_or(|previous| previous != source)
        });
    }

    /// The cached entry for a key under the lifetime its origin implies.
    fn get(&self, key: &TextureKey, origin: TextureOrigin) -> Option<&Arc<GpuTexture>> {
        if origin == TextureOrigin::Pack {
            self.level.get(key)
        } else {
            self.persistent.get(key)
        }
    }

    /// The map a key of this origin belongs to.
    fn map_mut(&mut self, origin: TextureOrigin) -> &mut HashMap<TextureKey, Arc<GpuTexture>> {
        if origin == TextureOrigin::Pack {
            &mut self.level
        } else {
            &mut self.persistent
        }
    }
}

/// The committed white sheet, with an embedded 2x2 PNG of the original
/// emergency white pixels if the primary repository image cannot decode.
#[must_use]
pub fn fallback_white_image() -> RawImage {
    decode_image(FALLBACK_WHITE)
        .unwrap_or_else(|_| crate::engine::materials::BuiltinImage::EmergencyWhite.decode())
}

/// Mip levels a full chain of this image holds.
///
/// `floor(log2(longest edge)) + 1`: 1024x1024 -> 11, 2x2 -> 2, 1x1 -> 1,
/// 96x64 -> 7, 3x3 -> 2. The chain stops at 1x1.
#[must_use]
pub const fn mip_level_count(width: u32, height: u32) -> u32 {
    let longest = if width > height { width } else { height };
    if longest == 0 {
        return 1;
    }
    u32::BITS.saturating_sub(longest.leading_zeros())
}

/// Bytes in one tightly packed RGBA8 row.
///
/// The upload path is `Queue::write_texture`, which accepts unpadded rows (it
/// stages the copy internally); this is the row pitch the uploads declare, and
/// no 256-byte padding is required or applied. A 96×64 sheet uses 384-byte rows.
#[must_use]
pub const fn row_bytes(width: u32) -> u32 {
    width.saturating_mul(RGBA_BYTES)
}

/// Bytes one RGBA8 level of these dimensions occupies.
fn level_bytes(width: u32, height: u32) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(u64::from(RGBA_BYTES))
}

/// Numeric-data filter to the floor-sized mip required by the GPU. Odd
/// dimensions integrate the entire source footprint with exact integer area
/// weights; even dimensions retain the faster, bit-identical 2x2 path.
#[must_use]
fn halve_image(source: &RawImage, cancelled: Option<&std::sync::atomic::AtomicBool>) -> RawImage {
    if (source.width > 1 && !source.width.is_multiple_of(2))
        || (source.height > 1 && !source.height.is_multiple_of(2))
    {
        return halve_odd_image(source, cancelled);
    }
    let width = (source.width / 2).max(1);
    let height = (source.height / 2).max(1);
    let Some(length) = buffer_len(width, height) else {
        return RawImage::new(1, 1, vec![255, 255, 255, 255]);
    };
    let mut rgba = vec![0u8; length];

    // Row pitches as `usize`, saturating at the (impossible for a real image)
    // conversion limit. The checked `buffer_len` above already proved the
    // output buffer fits; the source pitch is only used to slice.
    let source_width = usize::try_from(source.width).unwrap_or(usize::MAX);
    let source_height = usize::try_from(source.height).unwrap_or(usize::MAX);
    let source_stride = source_width.saturating_mul(RGBA_CHANNELS);
    // A zero-width source still contributed one texel per row at offset zero
    // in the reference arithmetic, so the row window never shrinks below one
    // texel; a real image's stride is already at least that.
    let source_window = source_stride.max(RGBA_CHANNELS);
    let out_width = usize::try_from(width).unwrap_or(usize::MAX);
    let out_height = usize::try_from(height).unwrap_or(usize::MAX);
    let out_stride = out_width.saturating_mul(RGBA_CHANNELS);

    for out_y in 0..out_height {
        if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            break;
        }
        let out_start = out_y.saturating_mul(out_stride);
        let Some(out_row) = rgba.get_mut(out_start..out_start.saturating_add(out_stride)) else {
            continue;
        };
        let out_texels = out_row.as_chunks_mut::<RGBA_CHANNELS>().0;
        let y0 = out_y.saturating_mul(2);
        let y1 = y0.saturating_add(2).min(source_height.max(1));
        for out_x in 0..out_width {
            let x0 = out_x.saturating_mul(2);
            let x1 = x0.saturating_add(2).min(source_width.max(1));
            let mut sums = [0u32; 4];
            let mut count = 0u32;
            for y in y0..y1 {
                let row_start = y.saturating_mul(source_stride);
                let row = source.rgba.get(row_start..).map_or(&[][..], |tail| {
                    let end = tail.len().min(source_window);
                    tail.get(..end).unwrap_or_default()
                });
                let texels = row.as_chunks::<RGBA_CHANNELS>().0;
                let Some(block) = texels.get(x0..x1.min(texels.len())) else {
                    continue;
                };
                for texel in block {
                    let [red, green, blue, alpha] = *texel;
                    sums[0] = sums[0].saturating_add(u32::from(red));
                    sums[1] = sums[1].saturating_add(u32::from(green));
                    sums[2] = sums[2].saturating_add(u32::from(blue));
                    sums[3] = sums[3].saturating_add(u32::from(alpha));
                    count = count.saturating_add(1);
                }
            }
            if count == 0 {
                continue;
            }
            let Some(slot) = out_texels.get_mut(out_x) else {
                continue;
            };
            // `sum + count / 2` with `count <= 4` and a channel sum <= 4 * 255
            // can never saturate or divide by zero; the checked forms are the
            // same arithmetic the exact reference implementation used.
            let round = |sum: u32| -> u8 {
                let rounded = sum
                    .saturating_add(count / 2)
                    .checked_div(count)
                    .unwrap_or(0)
                    .min(u32::from(u8::MAX));
                u8::try_from(rounded).unwrap_or(u8::MAX)
            };
            let [red, green, blue, alpha] = sums;
            *slot = [round(red), round(green), round(blue), round(alpha)];
        }
    }
    RawImage::new(width, height, rgba)
}

/// Coordinates use output-edge units, so fractional source coverage has
/// exact integer weights. At most 3x3 source texels feed a half-sized mip.
fn halve_odd_image(
    source: &RawImage,
    cancelled: Option<&std::sync::atomic::AtomicBool>,
) -> RawImage {
    let width = (source.width / 2).max(1);
    let height = (source.height / 2).max(1);
    let Some(length) = buffer_len(width, height) else {
        return RawImage::new(1, 1, vec![255; 4]);
    };
    let mut rgba = vec![0; length];
    for y in 0..height {
        if cancelled.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed)) {
            break;
        }
        let (y0, y1) = mip_footprint(y, source.height, height);
        for x in 0..width {
            let (x0, x1) = mip_footprint(x, source.width, width);
            let mut sums = [0_u64; 4];
            let mut area = 0_u64;
            for sy in y0..y1 {
                let wy = mip_weight(y, sy, source.height, height);
                for sx in x0..x1 {
                    let byte_offset = u64::from(sy)
                        .saturating_mul(u64::from(source.width))
                        .saturating_add(u64::from(sx))
                        .saturating_mul(4);
                    let offset = usize::try_from(byte_offset).unwrap_or(usize::MAX);
                    let Some(pixel) = source.rgba.get(offset..offset.saturating_add(4)) else {
                        continue;
                    };
                    let weight = wy.saturating_mul(mip_weight(x, sx, source.width, width));
                    for (sum, channel) in sums.iter_mut().zip(pixel) {
                        *sum = sum.saturating_add(u64::from(*channel).saturating_mul(weight));
                    }
                    area = area.saturating_add(weight);
                }
            }
            let byte_offset = u64::from(y)
                .saturating_mul(u64::from(width))
                .saturating_add(u64::from(x))
                .saturating_mul(4);
            let offset = usize::try_from(byte_offset).unwrap_or(usize::MAX);
            if let Some(pixel) = rgba.get_mut(offset..offset.saturating_add(4)) {
                for (channel, sum) in pixel.iter_mut().zip(sums) {
                    *channel =
                        u8::try_from(sum.saturating_add(area / 2).checked_div(area).unwrap_or(0))
                            .unwrap_or(u8::MAX);
                }
            }
        }
    }
    RawImage::new(width, height, rgba)
}

fn mip_footprint(output: u32, source: u32, target: u32) -> (u32, u32) {
    let first = u64::from(output).saturating_mul(u64::from(source));
    let last = u64::from(output.saturating_add(1)).saturating_mul(u64::from(source));
    (
        u32::try_from(first.checked_div(u64::from(target)).unwrap_or(0)).unwrap_or(source),
        u32::try_from(
            last.saturating_add(u64::from(target).saturating_sub(1))
                .checked_div(u64::from(target))
                .unwrap_or(0),
        )
        .unwrap_or(source)
        .min(source),
    )
}

fn mip_weight(output: u32, pixel: u32, source: u32, target: u32) -> u64 {
    let left = u64::from(output)
        .saturating_mul(u64::from(source))
        .max(u64::from(pixel).saturating_mul(u64::from(target)));
    let right = u64::from(output.saturating_add(1))
        .saturating_mul(u64::from(source))
        .min(u64::from(pixel.saturating_add(1)).saturating_mul(u64::from(target)));
    right.saturating_sub(left)
}

/// Byte length of an RGBA8 buffer, or `None` on overflow.
fn buffer_len(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(usize::try_from(RGBA_BYTES).ok()?)
}

fn aligned_chain_bytes(image: &RawImage, edge: u32) -> u64 {
    let (fitted_width, fitted_height) = image
        .downscaled_dimensions(edge)
        .unwrap_or((image.width, image.height));
    let (mut width, mut height) = (fitted_width.max(1), fitted_height.max(1));
    let mut bytes = 0_u64;
    loop {
        let pitch = u64::from(row_bytes(width))
            .div_ceil(256)
            .saturating_mul(256);
        bytes = bytes.saturating_add(pitch.saturating_mul(u64::from(height)));
        if width == 1 && height == 1 {
            return bytes;
        }
        width = (width / 2).max(1);
        height = (height / 2).max(1);
    }
}

/// One transfer group, including row padding. The renderer permits only
/// one outstanding group and polls its completion between slices.
pub(super) const PREPARED_COPY_BYTES: u64 = 2 * 1024 * 1024;

fn upload_prepared_strip_group(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    levels: &[MipImage],
    level: &mut usize,
    y: &mut u32,
) -> Result<(bool, u64), String> {
    let mut bytes = 0;
    let mut strips = Vec::new();
    while let Some(image) = levels.get(*level).map(AsRef::as_ref) {
        let row = row_bytes(image.width);
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let pitch = row.div_ceil(alignment).saturating_mul(alignment);
        let capacity = PREPARED_COPY_BYTES
            .saturating_sub(bytes)
            .checked_div(u64::from(pitch))
            .unwrap_or(0);
        let rows = u32::try_from(capacity)
            .unwrap_or(u32::MAX)
            .min(image.height.saturating_sub(*y));
        if rows == 0 {
            break;
        }
        strips.push((image, *level, *y, rows, pitch, bytes));
        bytes = bytes.saturating_add(u64::from(pitch).saturating_mul(u64::from(rows)));
        *y = y.saturating_add(rows);
        if *y == image.height {
            *level = level.saturating_add(1);
            *y = 0;
        }
    }
    if strips.is_empty() {
        return Err("Cannot fit a prepared image row into the copy buffer".into());
    }
    let _work = crate::engine::perf::workload::span(
        "image_copy",
        usize::try_from(bytes).unwrap_or(usize::MAX),
    );
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("places-prepared-image-copy"),
        size: bytes,
        usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: true,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("places-prepared-image-copy"),
    });
    {
        let mut dst = staging
            .slice(..)
            .get_mapped_range_mut()
            .map_err(|err| format!("Cannot map the prepared image copy buffer: {err}"))?;
        for (image, mip, first, rows, pitch, offset) in strips {
            let row = u64::from(row_bytes(image.width));
            for i in 0..u64::from(rows) {
                let source_offset = u64::from(first).saturating_add(i).saturating_mul(row);
                let copy_offset = offset.saturating_add(i.saturating_mul(u64::from(pitch)));
                let destination = usize::try_from(copy_offset).unwrap_or(usize::MAX);
                let source = usize::try_from(source_offset).unwrap_or(usize::MAX);
                let len = usize::try_from(row).unwrap_or(usize::MAX);
                let Some(pixels) = image.rgba.get(source..source.saturating_add(len)) else {
                    return Err("Incomplete prepared mip row".into());
                };
                let end = destination.saturating_add(len);
                if end > dst.len() {
                    return Err("Prepared mip row exceeds its copy buffer".into());
                }
                dst.slice(destination..end).copy_from_slice(pixels);
            }
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer: &staging,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset,
                        bytes_per_row: Some(pitch),
                        rows_per_image: Some(rows),
                    },
                },
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: u32::try_from(mip).unwrap_or(u32::MAX),
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: first,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: image.width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
        }
        drop(dst);
    }
    staging.unmap();
    let _submission = queue
        .submit([encoder.finish()])
        .ok_or("Cannot submit the prepared image transfer")?;
    Ok((*level == levels.len(), bytes))
}

/// Writes one mip level through the queue.
///
/// `Queue::write_texture` stages the data internally and accepts a tightly
/// packed `bytes_per_row`; the 256-byte row alignment that
/// `copy_buffer_to_texture` requires does not apply here.
fn write_mip(queue: &wgpu::Queue, texture: &wgpu::Texture, level: u32, image: &RawImage) {
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: level,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &image.rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row_bytes(image.width)),
            rows_per_image: Some(image.height),
        },
        wgpu::Extent3d {
            width: image.width,
            height: image.height,
            depth_or_array_layers: 1,
        },
    );
}

/// Creates one texture + sampler bind group.
fn create_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("places-wgpu-texture"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

#[derive(Default)]
pub(super) struct AuxiliaryTextureBudget {
    limit: u64,
    pub(super) base: u64,
    pub(super) resident: u64,
    pub(super) shared: u64,
    seen: std::collections::HashSet<(TextureKey, bool)>,
    reusable: std::collections::HashSet<usize>,
}

impl AuxiliaryTextureBudget {
    pub(super) fn new(
        limit: u64,
        active: &TextureCache,
        staged: &TextureCache,
        images: &PlannedImages,
    ) -> Self {
        // The staged cache has already discarded pack sheets and trimmed its
        // catalog. Only handles also owned by the active plan can overlap.
        let reusable = active
            .install_policy
            .iter()
            .flat_map(|policy| policy.planned.keys())
            .filter(|(_, pack)| !pack)
            .filter_map(|(key, _)| staged.persistent.get(key))
            .map(|image| Arc::as_ptr(image).addr())
            .collect();
        let budget = Self {
            limit,
            reusable,
            ..Self::default()
        };
        images.iter().fold(budget, |mut plan, (identity, &bytes)| {
            let _base = plan.claim(staged, identity, bytes);
            plan
        })
    }

    fn claim(&mut self, cache: &TextureCache, identity: &(TextureKey, bool), bytes: u64) -> u64 {
        if !self.seen.insert(identity.clone()) {
            return 0;
        }
        if !identity.1
            && let Some(image) = cache.persistent.get(&identity.0)
            && self.reusable.remove(&Arc::as_ptr(image).addr())
        {
            let shared = bytes.min(image.meta().resident_bytes);
            self.shared = self.shared.saturating_add(shared);
            return bytes.saturating_sub(shared);
        }
        bytes
    }

    pub(super) fn check(
        &mut self,
        cache: &TextureCache,
        image: &PreparedImage,
    ) -> Result<(), String> {
        self.charge(cache, image.key(), image.origin(), image.resident_bytes())
    }

    pub(super) fn charge(
        &mut self,
        cache: &TextureCache,
        key: &TextureKey,
        origin: TextureOrigin,
        bytes: u64,
    ) -> Result<(), String> {
        let additional = self.claim(cache, &(key.clone(), origin == TextureOrigin::Pack), bytes);
        let resident = self.resident.saturating_add(additional);
        // The serialized copy window was reserved with the base plan.
        let total = self.base.saturating_add(resident);
        let limit = self.limit;
        if total > limit {
            return Err(format!(
                "[textures] Cannot fit {} in the map GPU budget: {total} bytes required, {limit} available.",
                key.logical
            ));
        }
        self.resident = resident;
        Ok(())
    }
}

mod worker;
pub use worker::{PreparedImage, TextureJob, TextureSource};

#[cfg(feature = "visual-diagnostics")]
pub use worker::is_preparing;

use crate::engine::materials::model_keys;
