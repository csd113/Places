//! Lightmaps: the prepared HDR bake's pages as wgpu resources.
//!
//! The lightmap bake is prepared once per level load (or reused from the
//! content-keyed cache) and uploaded as one `texture_2d_array` whose layer
//! count is exact: two `Rgba16Float` layers per page per layer group, with no
//! mip chain and a fixed clamped-linear sampler that does not follow the
//! player's filtering setting. A page's irradiance plane occupies even layers
//! and its directional-moment plane the odd layer after it. Logical records
//! remain base-first, then each switchable fixture's contribution; the immutable
//! pair table selects the physical pair for each logical record. The world fragment stage reconstructs
//! `max(0, I + (I / max(k, 1e-6)) * (2 * max(0, dot(g, n)) - length(g)))` with
//! `k = I.r + I.g + I.b`, sampling the irradiance `I` and signed direction
//! moment `g` from the pair; the direction plane holds the signed vector sum of
//! the per-channel moment vectors (world space), and the pair is selected from
//! the vertex's page byte plus the environment uniform's page and switchable
//! counts. The two planes' alpha channels are reserved (`0.5`) and ignored by
//! the reconstruction. This module owns that contract:
//!
//! * the prepared pages as raw, non-sRGB `Rgba16Float` array layers (linear HDR
//!   half floats: irradiance `(r, g, b, 0.5)` and direction moment
//!   `(r, g, b, 0.5)`, the package's exact plane layout);
//! * the clamped-linear sampler the pages are read with;
//! * the 1x1 white-irradiance fallback bound while no atlas is resident, so the
//!   world shader always has a complete texture even though its
//!   `lightmap_enabled` switch skips every sample;
//! * plain-data stats for the developer log and the tests.
//!
//! The array allocates two layers per unique immutable plane slice. A fixed
//! 800-byte uniform maps every logical page/group pair to its physical layers,
//! so a plan that fits the page budget always has a valid pair for every page
//! byte and group it stamps, and no memory is reserved for pages the bake did
//! not produce. A page set that cannot share one square edge, whose switchable
//! contributions disagree on the page count, or that carries more switchable
//! groups than the uniform's four-bit count is rejected before allocation.
//!
//! The atlas is a *level* resource: the array is created at level upload and
//! dropped with the renderer's `lightmaps` field, never per frame. Nothing here
//! samples, uploads or allocates in the frame loop.

use crate::engine::lighting::lightmap::{LevelLightmaps, LightmapPage};
use wgpu::util::DeviceExt as _;

/// Bounded logical pair table: forty pages in the base and four circuit groups.
pub const MAX_LOGICAL_PAIRS: usize = LIGHTMAP_ATLAS_MAX_PAGES * (MAX_SWITCHABLE_GROUPS + 1);
/// One immutable, shared uniform table; no per-draw or per-frame copies.
pub const PAIR_LOOKUP_BYTES: u64 = 800;

/// Physical pairs retain the first logical occurrence. Only identical borrowed
/// plane slices alias: pointer and length equality prove every half/alpha bit
/// without hashing, copying, materializing or comparing a full atlas at upload.
/// Editable pages remain independent; sharing is an optional exact optimization.
/// Callers first validate page/group bounds through [`upload_stats`].
#[derive(Clone, Debug)]
pub struct PairUploadPlan {
    pub layers: [u32; MAX_LOGICAL_PAIRS],
    pub sources: Vec<usize>,
}

#[must_use]
pub fn pair_upload_plan(maps: &LevelLightmaps) -> PairUploadPlan {
    let mut plan = PairUploadPlan {
        layers: [0; MAX_LOGICAL_PAIRS],
        sources: Vec::new(),
    };
    let pages: Vec<_> = maps
        .pages
        .iter()
        .chain(maps.switchable.iter().flat_map(|group| &group.pages))
        .collect();
    for (logical, page) in pages.iter().take(MAX_LOGICAL_PAIRS).enumerate() {
        let prior = page.rgba16f_planes().and_then(|bytes| {
            plan.sources.iter().position(|source| {
                pages.get(*source).is_some_and(|other| {
                    page.width == other.width
                        && page.height == other.height
                        && other
                            .rgba16f_planes()
                            .is_some_and(|prior| std::ptr::eq(bytes, prior))
                })
            })
        });
        let physical = prior.unwrap_or_else(|| {
            let index = plan.sources.len();
            plan.sources.push(logical);
            index
        });
        if let Some(layer) = plan.layers.get_mut(logical) {
            *layer = u32::try_from(physical)
                .unwrap_or(u32::MAX)
                .saturating_mul(LAYERS_PER_PAGE);
        }
    }
    plan
}

/// Number of base atlas pages (layer pairs) one layer group can hold.
///
/// One page pair per page and switchable group, selected by the vertex page
/// byte plus the uniform's group index. A bake that needs more pages is rejected.
/// Mirrors
/// [`crate::engine::lighting::lightmap::LIGHTMAP_ATLAS_MAX_PAGES`] (forty Full pages:
/// a 640 MiB layer group at its 1024px edge). Medium retains eight 1024px pages
/// and Low eight 512px pages; only resident pages and prepared groups allocate.
pub const LIGHTMAP_ATLAS_MAX_PAGES: usize =
    crate::engine::lighting::lightmap::LIGHTMAP_ATLAS_MAX_PAGES;

/// The page edge, in texels, the fallback sheet uses.
const FALLBACK_EDGE: u32 = 1;
/// The fallback sheet's layer count: one irradiance plane and one direction
/// plane, so the shader's pair sample stays in bounds even though its gate
/// skips it.
const FALLBACK_LAYERS: u32 = 2;

/// Array layers one page occupies: the irradiance plane and the
/// directional-moment plane after it.
const LAYERS_PER_PAGE: u32 = 2;

/// Switchable groups the environment uniform's four-bit count and mask carry.
const MAX_SWITCHABLE_GROUPS: usize = 4;

/// What one atlas upload produced, as plain counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct LightmapUploadStats {
    /// Logical base atlas pages (each has a pair lookup in every group).
    pub pages: usize,
    /// Page capacity of one layer group ([`LIGHTMAP_ATLAS_MAX_PAGES`]).
    pub capacity: usize,
    /// Edge length of the pages, in texels (0 when no page).
    pub page_edge: u32,
    /// Texels across every resident base page.
    pub page_texels: usize,
    /// Charts the atlas carries.
    pub charts: usize,
    /// Chart data texels the fill pass wrote.
    pub chart_texels: usize,
    /// Physical texture payload bytes, excluding the lookup uniform and native
    /// allocator overhead (`physical_pairs * edge² * 16`).
    pub resident_bytes: usize,
    /// Logical pairs retain page/group order even when their physical data aliases.
    pub logical_pairs: usize,
    /// Physical pairs allocated and uploaded exactly once.
    pub physical_pairs: usize,
    /// Requested immutable lookup uniform bytes, separate from texture payload.
    pub lookup_bytes: usize,
    /// True when the atlas came from the on-disk cache rather than a fresh bake.
    pub cache_hit: bool,
}

/// One atlas page's bytes as two `Rgba16Float` planes, irradiance first.
///
/// Each texel is four little-endian half floats: three RGB light values and a
/// reserved alpha of `0.5`. The irradiance plane holds the mean term, the
/// direction-moment plane the signed vector sum of the per-channel moment
/// vectors — half floats are signed, so negative components are stored as-is —
/// the same plane layout the package writer stores. `width * height` texels per
/// plane, row-major. A truncated page is padded with the neutral texel (white
/// irradiance, zero direction, reserved alpha), so an upload can never read
/// uninitialized bytes.
#[must_use]
pub fn page_rgba16f(page: &LightmapPage) -> std::borrow::Cow<'_, [u8]> {
    if let Some(bytes) = page.rgba16f_planes() {
        return std::borrow::Cow::Borrowed(bytes);
    }
    let texels = usize::try_from(page.width.saturating_mul(page.height)).unwrap_or(usize::MAX);
    let plane_bytes = texels.saturating_mul(8);
    let mut bytes = Vec::with_capacity(plane_bytes.saturating_mul(2));
    for texel in page.texels.iter().take(texels) {
        push_half_rgba(&mut bytes, texel.irradiance);
    }
    while bytes.len() < plane_bytes {
        push_half_rgba(&mut bytes, [1.0; 3]);
    }
    for texel in page.texels.iter().take(texels) {
        push_half_rgba(&mut bytes, texel.direction);
    }
    while bytes.len() < plane_bytes.saturating_mul(2) {
        push_half_rgba(&mut bytes, [0.0; 3]);
    }
    std::borrow::Cow::Owned(bytes)
}

/// The reserved alpha both planes store: consumers ignore it, writers pin it so
/// the byte layout is deterministic.
const RESERVED_ALPHA: f32 = 0.5;

/// Appends one RGB value and the reserved alpha as four little-endian halves.
fn push_half_rgba(out: &mut Vec<u8>, color: [f32; 3]) {
    for value in color {
        out.extend_from_slice(&crate::engine::package::ktx2::f32_to_f16_bits(value).to_le_bytes());
    }
    out.extend_from_slice(
        &crate::engine::package::ktx2::f32_to_f16_bits(RESERVED_ALPHA).to_le_bytes(),
    );
}

/// The fallback array's bytes: alternating white-irradiance and zero-direction
/// layers, every texel carrying the reserved alpha.
///
/// One `edge x edge` layer per array layer, row-major, two planes per page pair
/// like [`page_rgba16f`]; the shader's gate skips these samples, but a sample
/// that did read them would reconstruct `max(0, white + 0)`, the unit factor.
#[must_use]
fn white_array_bytes(edge: u32, layers: u32) -> Vec<u8> {
    let texels = usize::try_from(edge.saturating_mul(edge)).unwrap_or(0);
    let layer_count = usize::try_from(layers).unwrap_or(0);
    let mut bytes = Vec::with_capacity(texels.saturating_mul(layer_count).saturating_mul(8));
    let mut white = true;
    for _ in 0..layers {
        let color = if white { [1.0; 3] } else { [0.0; 3] };
        for _ in 0..texels {
            push_half_rgba(&mut bytes, color);
        }
        white = !white;
    }
    bytes
}

/// The pure upload plan for depth, dimensions and device accounting.
///
/// The bake's base pages and every switchable contribution become layer pairs
/// of one array, so every page of every group must match a single square edge
/// and the base set must fit the page capacity. A set that carries too many
/// pages or groups, disagrees on an edge or a group's page count, or carries no
/// usable page yields empty stats. [`validate_limits`] rejects that shape when
/// an atlas record is present.
#[must_use]
pub fn upload_stats(lightmaps: Option<&LevelLightmaps>) -> LightmapUploadStats {
    let mut stats = LightmapUploadStats {
        capacity: LIGHTMAP_ATLAS_MAX_PAGES,
        lookup_bytes: usize::try_from(PAIR_LOOKUP_BYTES).unwrap_or(usize::MAX),
        ..LightmapUploadStats::default()
    };
    let Some(level_lightmaps) = lightmaps else {
        return stats;
    };
    if level_lightmaps.pages.len() > LIGHTMAP_ATLAS_MAX_PAGES
        || level_lightmaps.switchable.len() > MAX_SWITCHABLE_GROUPS
    {
        return stats;
    }
    let mut pages = 0usize;
    let mut edge = 0u32;
    for page in &level_lightmaps.pages {
        if page.width == 0 || page.height == 0 || page.width != page.height {
            return stats;
        }
        if pages == 0 {
            edge = page.width;
        } else if page.width != edge {
            return stats;
        }
        pages = pages.saturating_add(1);
    }
    if pages == 0 {
        return stats;
    }
    // The uniform carries one page count and the shader addresses every group
    // with it, so each switchable contribution must mirror the base pages
    // exactly.
    for contribution in &level_lightmaps.switchable {
        if contribution.pages.len() != pages {
            return stats;
        }
        for page in &contribution.pages {
            if page.width != edge || page.height != edge {
                return stats;
            }
        }
    }
    let edge_pixels = usize::try_from(edge).unwrap_or(usize::MAX);
    stats.pages = pages;
    stats.page_edge = u32::try_from(edge_pixels).unwrap_or(u32::MAX);
    stats.page_texels = edge_pixels
        .checked_mul(edge_pixels)
        .and_then(|texels| texels.checked_mul(pages))
        .unwrap_or(usize::MAX);
    stats.logical_pairs = level_lightmaps.layer_count() / 2;
    stats.physical_pairs = pair_upload_plan(level_lightmaps).sources.len();
    stats.lookup_bytes = usize::try_from(PAIR_LOOKUP_BYTES).unwrap_or(usize::MAX);
    stats.resident_bytes = stats
        .physical_pairs
        .saturating_mul(2)
        .saturating_mul(edge_pixels)
        .saturating_mul(edge_pixels)
        .saturating_mul(8);
    stats.charts = level_lightmaps.stats.charts;
    stats.chart_texels = level_lightmaps.stats.texels;
    stats.cache_hit = level_lightmaps.stats.cache_hit;
    stats
}

/// Reject an unsupported physical allocation before touching the device.
/// Logical pairs may alias, so only the immutable deduplicated plan is charged.
///
/// # Errors
/// Returns a descriptive load error for malformed shapes or unsupported dimensions.
pub fn validate_limits(
    lightmaps: Option<&LevelLightmaps>,
    maximum_edge: u32,
    maximum_layers: u32,
) -> Result<(), String> {
    let stats = upload_stats(lightmaps);
    if lightmaps.is_some() && stats.pages == 0 {
        return Err("The prepared lightmap pages cannot form a valid square array".into());
    }
    let layers = stats.physical_pairs.saturating_mul(2);
    if stats.page_edge > maximum_edge || layers > usize::try_from(maximum_layers).unwrap_or(0) {
        return Err(format!(
            "The prepared lightmap atlas needs {}-pixel pages and {layers} physical array layers; this device supports {maximum_edge} pixels and {maximum_layers} layers. Recompile this map with a supported atlas configuration.",
            stats.page_edge
        ));
    }
    Ok(())
}

/// One admitted pair per install. Only the upload cursor owns the staging
/// buffer, so it cannot survive publication or be shared with a later load.
#[derive(Default)]
pub(super) struct AtlasUpload {
    next: usize,
    staging: Option<wgpu::Buffer>,
}

/// The GPU lightmaps of one level: its page array, or the white fallback.
///
/// The struct keeps the page array alive alongside its view; the environment
/// bind group borrows the view, so the renderer holds this value for as long as
/// the bind group can be used. The array has exactly the resident layer count;
/// [`Self::view`] returns the fallback's pair view when no atlas is resident.
#[derive(Clone)]
pub struct LightmapAtlas {
    /// The resident page array, kept alive for its view; `None` on the
    /// vertex-lit path.
    pages: Option<wgpu::Texture>,
    /// The page array's view, `None` when no atlas is resident.
    view: Option<wgpu::TextureView>,
    /// The 1x1 fallback pair, kept alive for its view.
    _fallback: wgpu::Texture,
    /// The fallback's view; its texture survives through this struct.
    fallback_view: wgpu::TextureView,
    stats: LightmapUploadStats,
    pair_plan: PairUploadPlan,
    lookup: wgpu::Buffer,
}

impl LightmapAtlas {
    /// Allocates a prepared atlas, or binds a neutral pair for intentional
    /// Static and successful chartless scenes.
    ///
    /// Malformed or unsupported imported atlases fail before device allocation.
    ///
    /// # Errors
    /// Returns a load error when physical layers or dimensions exceed the device.
    pub fn begin_upload(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        lightmaps: Option<&LevelLightmaps>,
    ) -> Result<Self, String> {
        Self::validate_device_limits(device, lightmaps)?;
        Ok(Self::begin_validated(device, queue, lightmaps))
    }

    pub(super) fn validate_device_limits(
        device: &wgpu::Device,
        lightmaps: Option<&LevelLightmaps>,
    ) -> Result<(), String> {
        let limits = device.limits();
        validate_limits(
            lightmaps,
            limits.max_texture_dimension_2d,
            limits.max_texture_array_layers,
        )
    }

    /// The fixed one-pixel/two-layer fallback fits every supported device.
    #[must_use]
    pub fn empty(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self::begin_validated(device, queue, None)
    }

    fn begin_validated(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        lightmaps: Option<&LevelLightmaps>,
    ) -> Self {
        let (fallback, fallback_view) =
            Self::upload_white_array(device, queue, FALLBACK_EDGE, FALLBACK_LAYERS);
        let stats = upload_stats(lightmaps);
        let pair_plan = lightmaps.filter(|_| stats.pages > 0).map_or_else(
            || PairUploadPlan {
                layers: [0; MAX_LOGICAL_PAIRS],
                sources: Vec::new(),
            },
            pair_upload_plan,
        );
        let lookup = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("places-wgpu-lightmap-pair-lookup"),
            contents: bytemuck::cast_slice(&pair_plan.layers),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let mut page_array = None;
        let mut view = None;
        if stats.pages > 0 {
            let (texture, array_view) = Self::create_page_array(device, &stats);
            page_array = Some(texture);
            view = Some(array_view);
            crate::engine::logging::info(format!(
                "[lightmaps] atlas array: {} page(s) in {} physical layer(s), {}-texel edge, \
                 {} bytes resident; {} logical pairs, {} physical pairs, {} lookup bytes",
                stats.pages,
                stats.physical_pairs.saturating_mul(2),
                stats.page_edge,
                stats.resident_bytes,
                stats.logical_pairs,
                stats.physical_pairs,
                stats.lookup_bytes
            ));
        }
        Self {
            pages: page_array,
            view,
            _fallback: fallback,
            fallback_view,
            stats,
            pair_plan,
            lookup,
        }
    }

    /// Copies one complete page pair. A pending renderer install publishes the
    /// atlas only after this cursor reaches the end and its queue work completes.
    ///
    /// # Errors
    /// Returns an error if the frozen upload plan cannot resolve its next page.
    pub(super) fn upload_next_page(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        lightmaps: Option<&LevelLightmaps>,
        cursor: &mut AtlasUpload,
    ) -> Result<bool, String> {
        let Some(source) = self.pair_plan.sources.get(cursor.next) else {
            return Ok(false);
        };
        let texture = self
            .pages
            .as_ref()
            .ok_or("The prepared atlas has no page texture")?;
        let page = lightmaps
            .and_then(|maps| {
                maps.pages
                    .iter()
                    .chain(maps.switchable.iter().flat_map(|group| &group.pages))
                    .nth(*source)
            })
            .ok_or("The prepared atlas is missing a planned page")?;
        let bytes = page_rgba16f(page);
        let edge = self.stats.page_edge;
        let layer = u32::try_from(cursor.next)
            .unwrap_or(u32::MAX)
            .saturating_mul(LAYERS_PER_PAGE);
        let destination = wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: 0,
                y: 0,
                z: layer,
            },
            aspect: wgpu::TextureAspect::All,
        };
        let stride = edge.saturating_mul(8);
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(stride),
            rows_per_image: Some(edge),
        };
        let extent = wgpu::Extent3d {
            width: edge,
            height: edge,
            depth_or_array_layers: LAYERS_PER_PAGE,
        };
        let size = u64::try_from(bytes.len()).map_err(|error| error.to_string())?;
        let expected = u64::from(stride)
            .saturating_mul(u64::from(edge))
            .saturating_mul(u64::from(LAYERS_PER_PAGE));
        if size != expected {
            return Err("Lightmap pair size differs from the prepared atlas".into());
        }
        if self.pair_plan.sources.len() > 1
            && stride.is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            && size <= device.limits().max_buffer_size
        {
            let buffer = cursor.staging.get_or_insert_with(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("places-lightmap-pair"),
                    size,
                    usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: true,
                })
            });
            buffer
                .get_mapped_range_mut(..)
                .map_err(|error| format!("Cannot map lightmap staging buffer: {error}"))?
                .copy_from_slice(&bytes);
            buffer.unmap();
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-lightmap-pair"),
            });
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo { buffer, layout },
                destination,
                extent,
            );
            if cursor.next.saturating_add(1) < self.pair_plan.sources.len() {
                // The renderer waits for on_submitted_work_done between pairs.
                // That fence includes map callbacks. The next mapped range
                // request reports a failed remap without allocating a replacement.
                encoder.map_buffer_on_submit(buffer, wgpu::MapMode::Write, .., |_| {});
            }
            let _submission = queue
                .submit([encoder.finish()])
                .ok_or("Cannot submit the lightmap transfer")?;
        } else {
            queue.write_texture(destination, &bytes, layout, extent);
        }
        cursor.next = cursor.next.saturating_add(1);
        Ok(true)
    }

    /// Creates a `layers`-deep array of `edge`-texel fallback layers: white
    /// irradiance in the even layers and zero direction in the odd ones, with
    /// the reserved `0.5` alpha in both, so a sample the shader's gate would
    /// skip still reconstructs the unit factor.
    fn upload_white_array(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        edge: u32,
        layers: u32,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-lightmap-fallback"),
            size: wgpu::Extent3d {
                width: edge,
                height: edge,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bytes = white_array_bytes(edge, layers);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(edge.saturating_mul(8)),
                rows_per_image: Some(edge),
            },
            wgpu::Extent3d {
                width: edge,
                height: edge,
                depth_or_array_layers: layers,
            },
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    /// Creates the layer array and writes every page pair into it.
    ///
    /// The pair table preserves base/group/page order while only unique
    /// immutable pairs consume physical layers. Editable pages stay independent.
    fn create_page_array(
        device: &wgpu::Device,
        stats: &LightmapUploadStats,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let edge = stats.page_edge.max(1);
        let layers =
            u32::try_from(stats.physical_pairs.saturating_mul(2).max(1)).unwrap_or(u32::MAX);
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-lightmap-pages"),
            size: wgpu::Extent3d {
                width: edge,
                height: edge,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        (texture, view)
    }

    /// The layer-array view: the resident pages, or the fallback pair.
    #[must_use]
    pub fn view(&self) -> &wgpu::TextureView {
        self.view.as_ref().unwrap_or(&self.fallback_view)
    }

    /// Immutable logical-pair to physical-irradiance-layer uniform.
    #[must_use]
    pub const fn lookup(&self) -> &wgpu::Buffer {
        &self.lookup
    }

    /// True when at least one real page is resident.
    #[must_use]
    pub const fn is_resident(&self) -> bool {
        self.stats.pages > 0
    }

    /// The upload counters (including the page capacity).
    #[must_use]
    pub const fn stats(&self) -> LightmapUploadStats {
        self.stats
    }
}

#[cfg(test)]
#[path = "../../tests/lightmap_limits.rs"]
mod limit_tests;
