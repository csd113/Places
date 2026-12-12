//! The deterministic MAXRECTS atlas packer, HDR atlas pages and PNG debugging.
//!
//! Packing is deliberately simple and reproducible: charts are placed in the
//! order the mesh emitter produced them. Each chart is placed in the free
//! rectangle of some open page that leaves the smallest short-side remainder
//! (best-short-side fit); ties break to the smaller long-side remainder, then
//! to the lowest `y`, then the leftmost `x`, then the earliest page. A page is
//! opened only when no open page has a free rectangle that fits. Nothing
//! depends on hashing, sorting or floating-point order, so the same level
//! always produces identical pages and the same `Chart` rectangles.
//!
//! Why MAXRECTS rather than a bottom-left skyline: the chart set is a
//! heterogeneous mix of small floor cells, wide room floors and long thin wall
//! strips, and the skyline's one-dimensional top edge cannot use the vertical
//! slack a tall chart leaves beside itself in both directions. Measured on
//! `The Pit` at Full, the same 1,309-chart set needed five pages under the
//! skyline — one page over the four-page budget, which would cost the whole
//! level its atlas — and exactly four under best-short-side fit (its packed
//! outer demand is 88 % of four pages, so no three-page packing exists). Free
//! rectangles are split per placement and pruned of contained duplicates, so
//! the free set stays small and the result stays deterministic. See
//! `docs/MAP_AUTHORING_GUIDE.md` §18 for the density each profile now reaches.
//!
//! Every chart gets [`LightmapConfig::padding_for`] texels of gutter on all four
//! sides, outside its data rectangle. After a chart is filled, those gutter
//! texels are *dilated*: each copy the nearest texel of the chart's own border,
//! so the bilinear filter can reach half a texel past the data rectangle without
//! ever bleeding a neighbouring chart's texels into the sample.
//!
//! Bake pages store editable [`LightmapTexel`] values. Loaded pages keep the
//! package's two half-float planes and decode individual texels for scalar
//! diagnostics; complete float slices are materialized only on slice access.

use std::ops::{Deref, DerefMut, Range};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use super::{
    Chart, LightmapConfig, LightmapFailure, LightmapPatch, LightmapTexel, SwitchableLightmaps,
    check_fill_cancelled,
};
use crate::engine::lighting::transport::TransportSolution;

/// Cap uninterrupted page initialization and texel validation at 512 KiB.
const ATLAS_TEXELS_PER_CHECK: usize = 16_384;

/// One square atlas page of linear HDR texels, row-major from the top-left.
#[derive(Clone, Debug, PartialEq)]
pub struct LightmapPage {
    pub width: u32,
    pub height: u32,
    /// `width * height` texels, row-major.
    pub texels: LightmapPixels,
}

/// Editable bake pixels or immutable packaged half-float planes.
///
/// Slice access materializes float texels for existing diagnostic APIs. Runtime
/// sampling and upload use the packed storage directly and never materialize it.
#[derive(Clone)]
pub struct LightmapPixels {
    editable: Vec<LightmapTexel>,
    packed: Option<PackedPixels>,
}

#[derive(Clone)]
struct PackedPixels {
    bytes: Arc<Vec<u8>>,
    range: Range<usize>,
    decoded: Arc<OnceLock<Vec<LightmapTexel>>>,
}

impl PackedPixels {
    fn materialize(&self) -> Vec<LightmapTexel> {
        let Some(bytes) = self.bytes.get(self.range.clone()) else {
            return Vec::new();
        };
        let count = self.range.len().checked_div(16).unwrap_or(0);
        (0..count)
            .filter_map(|index| decode_packed_texel(bytes, index))
            .collect()
    }
}

impl std::fmt::Debug for LightmapPixels {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LightmapPixels")
            .field("len", &self.len())
            .field("packed", &self.packed_planes().is_some())
            .field("materialized", &self.is_materialized())
            .finish()
    }
}

impl PartialEq for LightmapPixels {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl From<Vec<LightmapTexel>> for LightmapPixels {
    fn from(texels: Vec<LightmapTexel>) -> Self {
        Self {
            editable: texels,
            packed: None,
        }
    }
}

impl LightmapPixels {
    /// Number of texels, without expanding packaged pixels.
    #[must_use]
    pub fn len(&self) -> usize {
        self.packed.as_ref().map_or(self.editable.len(), |packed| {
            packed.range.len().checked_div(16).unwrap_or(0)
        })
    }

    /// Whether the page contains any pixels.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether float texels are already resident.
    #[must_use]
    pub fn is_materialized(&self) -> bool {
        self.packed
            .as_ref()
            .is_none_or(|packed| packed.decoded.get().is_some())
    }

    fn texel(&self, index: usize) -> Option<LightmapTexel> {
        match &self.packed {
            None => self.editable.get(index).copied(),
            Some(_) => decode_packed_texel(self.packed_planes()?, index),
        }
    }

    fn packed_planes(&self) -> Option<&[u8]> {
        let packed = self.packed.as_ref()?;
        packed.bytes.get(packed.range.clone())
    }

    pub(crate) fn retained_unique_bytes(
        &self,
        seen: &mut std::collections::HashSet<*const u8>,
    ) -> usize {
        let Some(packed) = &self.packed else {
            return if seen.insert(self.editable.as_ptr().cast()) {
                self.editable
                    .capacity()
                    .saturating_mul(std::mem::size_of::<LightmapTexel>())
            } else {
                0
            };
        };
        let bytes = if seen.insert(packed.bytes.as_ptr()) {
            packed.bytes.capacity()
        } else {
            0
        };
        bytes.saturating_add(packed.decoded.get().map_or(0, |texels| {
            if seen.insert(texels.as_ptr().cast()) {
                texels
                    .capacity()
                    .saturating_mul(std::mem::size_of::<LightmapTexel>())
            } else {
                0
            }
        }))
    }

    /// Pixel bytes charged to this page. Shared atlas backing is charged by
    /// range, so page views do not each charge the complete atlas allocation.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.packed.as_ref().map_or_else(
            || {
                self.editable
                    .capacity()
                    .saturating_mul(std::mem::size_of::<LightmapTexel>())
            },
            |packed| {
                packed
                    .range
                    .len()
                    .saturating_add(packed.decoded.get().map_or(0, |texels| {
                        texels
                            .capacity()
                            .saturating_mul(std::mem::size_of::<LightmapTexel>())
                    }))
            },
        )
    }
}

impl Deref for LightmapPixels {
    type Target = Vec<LightmapTexel>;

    fn deref(&self) -> &Self::Target {
        self.packed.as_ref().map_or(&self.editable, |packed| {
            packed.decoded.get_or_init(|| packed.materialize())
        })
    }
}

impl DerefMut for LightmapPixels {
    fn deref_mut(&mut self) -> &mut Self::Target {
        if let Some(packed) = self.packed.take() {
            // Editing a diagnostic page gives it independent float ownership;
            // no old packed upload bytes can survive a pixel edit.
            self.editable = packed
                .decoded
                .get()
                .cloned()
                .unwrap_or_else(|| packed.materialize());
        }
        &mut self.editable
    }
}

impl<'a> IntoIterator for &'a LightmapPixels {
    type Item = &'a LightmapTexel;
    type IntoIter = std::slice::Iter<'a, LightmapTexel>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a> IntoIterator for &'a mut LightmapPixels {
    type Item = &'a mut LightmapTexel;
    type IntoIter = std::slice::IterMut<'a, LightmapTexel>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

fn decode_packed_texel(bytes: &[u8], index: usize) -> Option<LightmapTexel> {
    let texels = bytes.len().checked_div(16)?;
    if index >= texels {
        return None;
    }
    let irradiance = index.checked_mul(8)?;
    let direction = texels.checked_mul(8)?.checked_add(irradiance)?;
    let read = |offset: usize| {
        let pair = <[u8; 2]>::try_from(bytes.get(offset..offset.checked_add(2)?)?).ok()?;
        Some(crate::engine::package::ktx2::f16_bits_to_f32(
            u16::from_le_bytes(pair),
        ))
    };
    Some(LightmapTexel {
        irradiance: [
            read(irradiance)?,
            read(irradiance.checked_add(2)?)?,
            read(irradiance.checked_add(4)?)?,
        ],
        direction: [
            read(direction)?,
            read(direction.checked_add(2)?)?,
            read(direction.checked_add(4)?)?,
        ],
        axis: [0.5, 0.5],
    })
}

impl LightmapPage {
    /// An all-black page of `edge` texels.
    ///
    /// # Errors
    ///
    /// Returns [`LightmapFailure::InvalidConfig`] when the edge is zero or the
    /// texel count cannot be addressed.
    pub fn empty(edge: u32) -> Result<Self, LightmapFailure> {
        Self::empty_cancellable(edge, None)
    }

    fn empty_cancellable(edge: u32, cancel: Option<&AtomicBool>) -> Result<Self, LightmapFailure> {
        let texels = texel_count_for_edge(edge)?;
        check_fill_cancelled(cancel)?;
        let mut pixels = Vec::with_capacity(texels);
        for start in (0..texels).step_by(ATLAS_TEXELS_PER_CHECK) {
            check_fill_cancelled(cancel)?;
            pixels.resize(
                start.saturating_add(ATLAS_TEXELS_PER_CHECK).min(texels),
                LightmapTexel::ZERO,
            );
        }
        Ok(Self {
            width: edge,
            height: edge,
            texels: pixels.into(),
        })
    }

    /// Reads one texel, or `None` when it lies outside the page.
    #[must_use]
    pub fn texel(&self, x: u32, y: u32) -> Option<LightmapTexel> {
        self.texels.texel(texel_offset(self, x, y)?)
    }

    /// A page view over canonical irradiance/direction planes in a shared
    /// package allocation. Every RGB half is finite, irradiance is nonnegative,
    /// and both reserved alpha channels are exactly 0.5.
    ///
    /// # Errors
    /// Returns an error for invalid dimensions, ranges or noncanonical pixels.
    pub fn from_packed_planes(
        width: u32,
        height: u32,
        bytes: Arc<Vec<u8>>,
        range: Range<usize>,
    ) -> Result<Self, String> {
        let texels = texel_count_for_edge(width).map_err(|failure| {
            format!("packed lightmap dimensions are invalid: {}", failure.name())
        })?;
        let expected = texels
            .checked_mul(16)
            .ok_or_else(|| "packed lightmap pixel size overflows".to_string())?;
        if width != height || range.len() != expected {
            return Err("packed lightmap pixel size does not match its edge".to_string());
        }
        let planes = bytes
            .get(range.clone())
            .ok_or_else(|| "packed lightmap pixels run past their allocation".to_string())?;
        for (index, texel) in planes.as_chunks::<8>().0.iter().enumerate() {
            let [
                red_low,
                red_high,
                green_low,
                green_high,
                blue_low,
                blue_high,
                alpha_low,
                alpha_high,
            ] = *texel;
            for pair in [
                [red_low, red_high],
                [green_low, green_high],
                [blue_low, blue_high],
            ] {
                let bits = u16::from_le_bytes(pair);
                if bits & 0x7C00 == 0x7C00
                    || (index < texels && bits & 0x8000 != 0 && bits & 0x7FFF != 0)
                {
                    return Err("packed lightmap RGB channel is not canonical".to_string());
                }
            }
            if u16::from_le_bytes([alpha_low, alpha_high]) != 0x3800 {
                return Err("packed lightmap reserved alpha is not 0.5".to_string());
            }
        }
        Ok(Self {
            width,
            height,
            texels: LightmapPixels {
                editable: Vec::new(),
                packed: Some(PackedPixels {
                    bytes,
                    range,
                    decoded: Arc::new(OnceLock::new()),
                }),
            },
        })
    }

    /// Canonical packaged upload bytes, without a float expansion or copy.
    #[must_use]
    pub fn rgba16f_planes(&self) -> Option<&[u8]> {
        self.texels.packed_planes()
    }

    /// Retained pixels charged to this page's range, without materialization.
    #[must_use]
    pub fn retained_pixel_bytes(&self) -> usize {
        self.texels.retained_bytes()
    }

    /// Writes one texel if it lies inside the page.
    pub fn set_texel(&mut self, x: u32, y: u32, value: LightmapTexel) {
        let Some(offset) = texel_offset(self, x, y) else {
            return;
        };
        if let Some(slot) = self.texels.get_mut(offset) {
            *slot = value.normalized();
        }
    }

    /// True when the buffer holds exactly `width * height` texels.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        texel_count_for_edge(self.width)
            .is_ok_and(|expected| self.width == self.height && self.texels.len() == expected)
    }
}

/// Reads one page texel by coordinate.
///
/// A free function so a caller holding a `&LightmapPage` can use it without
/// naming the method; exported for the package round-trip tests.
#[must_use]
pub fn read_page_texel(page: &LightmapPage, x: u32, y: u32) -> Option<LightmapTexel> {
    page.texel(x, y)
}

/// One free rectangle of a page, in outer-placement coordinates.
///
/// Every free rectangle lies inside its page and none overlaps an already
/// placed chart. Rectangles may overlap each other; every placement splits
/// every rectangle it intersects, so no placed texel is ever offered twice.
/// Containment pruning keeps the set small, and its order is a deterministic
/// function of the placements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FreeRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// Places chart rectangles on square pages with deterministic best-short-side fit.
///
/// Architecture uses MAXRECTS, then disjoint guillotine holes are shared with
/// the many small model charts.
///
/// The allocator is designed to run *inline*, while the mesh is being emitted:
/// each chart is placed the moment its patch is built, using only the patches
/// that came before it. That is what lets the emitter write final lightmap UVs
/// into its vertices in one pass instead of patching the mesh afterwards.
#[derive(Clone, Debug)]
pub struct ChartAllocator {
    config: LightmapConfig,
    pages: Vec<Vec<FreeRect>>,
    guillotine_pages: Vec<bool>,
    failed: bool,
}

impl ChartAllocator {
    /// A packer for one level build, with no pages opened yet.
    #[must_use]
    pub const fn new(config: LightmapConfig) -> Self {
        Self {
            config,
            pages: Vec::new(),
            guillotine_pages: Vec::new(),
            failed: false,
        }
    }

    /// Number of pages opened so far.
    #[must_use]
    pub const fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// True when a chart could not be placed; the plan must not be baked.
    #[must_use]
    pub const fn failed(&self) -> bool {
        self.failed
    }

    /// Places one patch's chart, or returns `None` when the page budget is spent.
    ///
    /// A chart is sized by [`LightmapConfig::chart_texels`], which clamps to the
    /// page's usable edge, so every chart fits an empty page; `None` therefore
    /// always means "more pages needed than [`LightmapConfig::max_pages`]
    /// allows", never "this patch is too large". Once the allocator has failed
    /// it keeps returning `None` so the caller cannot silently continue with an
    /// incomplete atlas.
    pub fn allocate(&mut self, patch: &LightmapPatch) -> Option<Chart> {
        self.allocate_at_density(patch, self.config.texels_per_metre)
    }

    /// Allocates a physical receiver chart at a bounded surface density.
    /// Large model surfaces use a coarser lighting LOD without changing the
    /// geometry, transport visibility or directional reconstruction. Wall
    /// detail and model requests are bounded to twice the base density; invalid
    /// densities fail closed rather than creating one-texel receiver aliases.
    pub fn allocate_at_density(&mut self, patch: &LightmapPatch, density: f32) -> Option<Chart> {
        if self.failed {
            return None;
        }
        let Some(surface_density) = self.config.bounded_surface_density(patch.kind, density) else {
            self.failed = true;
            return None;
        };
        let config = LightmapConfig {
            texels_per_metre: surface_density,
            ..self.config
        };
        let (width, height) = config.chart_texels(patch);
        let padding = self.config.padding_for(patch.kind);
        let outer_w = width.saturating_add(padding.saturating_mul(2));
        let outer_h = height.saturating_add(padding.saturating_mul(2));
        if outer_w > self.config.page_edge || outer_h > self.config.page_edge {
            // Unreachable while `chart_texels` clamps to the usable edge; kept
            // as an explicit failure so a bad config can never place a chart
            // that spills outside its page.
            self.failed = true;
            return None;
        }
        let prop = patch.kind == super::PatchKind::Prop;
        if prop {
            // Architecture is emitted first. Preserve its placements, then
            // partition its overlapping MAXRECTS holes exactly once, so small
            // model receivers can use all available area without quadratic
            // containment pruning on every triangle. Late architecture can
            // also use these holes under their disjoint ownership policy.
            for (page, guillotine) in self.pages.iter_mut().zip(&mut self.guillotine_pages) {
                if !*guillotine {
                    partition_disjoint(page);
                    *guillotine = true;
                }
            }
        }
        let mut placement = self.best_placement(outer_w, outer_h);
        if placement.is_none() {
            // Adjacent disjoint holes may jointly fit this chart. Recover them
            // before page growth, retaining previous chart coordinates and
            // never merging the overlapping MAXRECTS representation.
            for (page, guillotine) in self.pages.iter_mut().zip(&self.guillotine_pages) {
                if *guillotine {
                    coalesce_disjoint(page);
                }
            }
            placement = self.best_placement(outer_w, outer_h);
        }
        if placement.is_none() && self.pages.len() < self.config.max_pages {
            let edge = self.config.page_edge;
            self.pages.push(vec![FreeRect {
                x: 0,
                y: 0,
                width: edge,
                height: edge,
            }]);
            self.guillotine_pages.push(prop);
            placement = self.best_placement(outer_w, outer_h);
        }
        let Some((page_index, x, y)) = placement else {
            self.failed = true;
            return None;
        };
        let placed = if self.guillotine_pages.get(page_index).copied() == Some(true) {
            self.place_prop(page_index, x, y, outer_w, outer_h)
        } else {
            self.place(page_index, x, y, outer_w, outer_h)
        };
        if !placed {
            // `best_placement` only returns open pages, so this is
            // unreachable; failing closed is safer than returning a chart that
            // was never placed.
            self.failed = true;
            return None;
        }
        Some(chart_at(page_index, x, y, width, height, padding))
    }

    /// The best free rectangle across every open page: the placement that
    /// leaves the smallest shorter remainder, then the smallest longer
    /// remainder, then the lowest `y`, the leftmost `x` and finally the
    /// earliest page. Returns `(page, x, y)`, where `(x, y)` is the outer
    /// rectangle's top-left corner.
    fn best_placement(&self, outer_w: u32, outer_h: u32) -> Option<(usize, u32, u32)> {
        let mut best: Option<(u32, u32, u32, u32, usize)> = None;
        for (page_index, page) in self.pages.iter().enumerate() {
            for free in page {
                if outer_w > free.width || outer_h > free.height {
                    continue;
                }
                let remainder_w = free.width.saturating_sub(outer_w);
                let remainder_h = free.height.saturating_sub(outer_h);
                let short = remainder_w.min(remainder_h);
                let long = remainder_w.max(remainder_h);
                let key = (short, long, free.y, free.x, page_index);
                if best.is_none_or(|best_key| key < best_key) {
                    best = Some(key);
                }
            }
        }
        best.map(|(_, _, y, x, page)| (page, x, y))
    }

    /// Model triangles have many small independent charts. Shared pages use
    /// disjoint guillotine remainders, avoiding quadratic containment pruning on
    /// every face. Architecture keeps its established MAXRECTS layout. Both page
    /// kinds share the same configured budget and identical chart/gutter format;
    /// architecture holes are converted before model placements begin.
    fn place_prop(&mut self, page_index: usize, x: u32, y: u32, width: u32, height: u32) -> bool {
        let Some(page) = self.pages.get_mut(page_index) else {
            return false;
        };
        let Some(index) = page.iter().position(|free| {
            free.x == x && free.y == y && width <= free.width && height <= free.height
        }) else {
            return false;
        };
        let free = page.remove(index);
        let remaining_width = free.width.saturating_sub(width);
        let remaining_height = free.height.saturating_sub(height);
        // Split across the larger leftover axis. Every remainder is disjoint;
        // no later placement can overlap an existing chart or its gutter.
        let horizontal = remaining_width <= remaining_height;
        if remaining_width > 0 {
            page.push(FreeRect {
                x: x.saturating_add(width),
                y,
                width: remaining_width,
                height: if horizontal { height } else { free.height },
            });
        }
        if remaining_height > 0 {
            page.push(FreeRect {
                x,
                y: y.saturating_add(height),
                width: if horizontal { free.width } else { width },
                height: remaining_height,
            });
        }
        true
    }

    /// Places one outer rectangle and splits every free rectangle it overlaps
    /// into the non-overlapping remainders around it. Returns false only when
    /// the page index does not name an open page.
    fn place(&mut self, page_index: usize, x: u32, y: u32, outer_w: u32, outer_h: u32) -> bool {
        let right = x.saturating_add(outer_w);
        let bottom = y.saturating_add(outer_h);
        let Some(page) = self.pages.get_mut(page_index) else {
            return false;
        };
        let mut next: Vec<FreeRect> = Vec::with_capacity(page.len().saturating_add(4));
        for free in page.iter().copied() {
            let free_right = free.x.saturating_add(free.width);
            let free_bottom = free.y.saturating_add(free.height);
            if free_right <= x || free.x >= right || free_bottom <= y || free.y >= bottom {
                next.push(free);
                continue;
            }
            if free.x < x {
                next.push(FreeRect {
                    x: free.x,
                    y: free.y,
                    width: x.saturating_sub(free.x),
                    height: free.height,
                });
            }
            if free_right > right {
                next.push(FreeRect {
                    x: right,
                    y: free.y,
                    width: free_right.saturating_sub(right),
                    height: free.height,
                });
            }
            if free.y < y {
                next.push(FreeRect {
                    x: free.x,
                    y: free.y,
                    width: free.width,
                    height: y.saturating_sub(free.y),
                });
            }
            if free_bottom > bottom {
                next.push(FreeRect {
                    x: free.x,
                    y: bottom,
                    width: free.width,
                    height: free_bottom.saturating_sub(bottom),
                });
            }
        }
        prune_contained(&mut next);
        *page = next;
        true
    }
}

/// Partition the union of overlapping MAXRECTS holes into exact disjoint
/// vertical bands. Every boundary is integral; neither free nor occupied area
/// is expanded or discarded. The one-time sweep is deterministic and leaves
/// all existing chart rectangles intact. Coalescing removes incidental cuts.
fn partition_disjoint(rects: &mut Vec<FreeRect>) {
    let mut edges: Vec<u32> = rects
        .iter()
        .flat_map(|rect| [rect.x, rect.x.saturating_add(rect.width)])
        .collect();
    edges.sort_unstable();
    edges.dedup();
    let mut disjoint = Vec::new();
    for interval in edges.windows(2) {
        let [left, right] = interval else {
            continue;
        };
        let mut bands: Vec<(u32, u32)> = rects
            .iter()
            .filter(|rect| rect.x <= *left && rect.x.saturating_add(rect.width) >= *right)
            .map(|rect| (rect.y, rect.y.saturating_add(rect.height)))
            .collect();
        bands.sort_unstable();
        let mut joined: Vec<(u32, u32)> = Vec::new();
        for (bottom, top) in bands {
            if let Some(previous) = joined.last_mut()
                && bottom <= previous.1
            {
                previous.1 = previous.1.max(top);
            } else {
                joined.push((bottom, top));
            }
        }
        disjoint.extend(joined.into_iter().map(|(bottom, top)| FreeRect {
            x: *left,
            y: bottom,
            width: right.saturating_sub(*left),
            height: top.saturating_sub(bottom),
        }));
    }
    coalesce_disjoint(&mut disjoint);
    *rects = disjoint;
}

/// Merge exact shared edges on disjoint prop-page holes. Sorting each axis
/// makes a pass O(n log n); every successful merge reduces the hole count.
/// Repeat both axes because a merge can expose an edge on the other axis.
fn coalesce_disjoint(rects: &mut Vec<FreeRect>) {
    loop {
        let before = rects.len();
        for horizontal in [true, false] {
            rects.sort_unstable_by_key(|rect| {
                if horizontal {
                    (rect.y, rect.height, rect.x)
                } else {
                    (rect.x, rect.width, rect.y)
                }
            });
            let mut joined: Vec<FreeRect> = Vec::with_capacity(rects.len());
            for rect in rects.drain(..) {
                if let Some(previous) = joined.last_mut() {
                    if horizontal
                        && previous.y == rect.y
                        && previous.height == rect.height
                        && previous.x.saturating_add(previous.width) == rect.x
                    {
                        previous.width = previous.width.saturating_add(rect.width);
                        continue;
                    }
                    if !horizontal
                        && previous.x == rect.x
                        && previous.width == rect.width
                        && previous.y.saturating_add(previous.height) == rect.y
                    {
                        previous.height = previous.height.saturating_add(rect.height);
                        continue;
                    }
                }
                joined.push(rect);
            }
            *rects = joined;
        }
        if rects.len() == before {
            return;
        }
    }
}

/// True when `outer` fully contains `inner` (edges included).
const fn contains(outer: FreeRect, inner: FreeRect) -> bool {
    let outer_right = outer.x.saturating_add(outer.width);
    let outer_bottom = outer.y.saturating_add(outer.height);
    let inner_right = inner.x.saturating_add(inner.width);
    let inner_bottom = inner.y.saturating_add(inner.height);
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer_right >= inner_right
        && outer_bottom >= inner_bottom
}

/// Removes every free rectangle that another rectangle fully contains.
///
/// Splitting can leave a rectangle covered by a later, more useful one; the
/// best-fit search would otherwise consider both. Identical rectangles keep
/// the earliest one, so the result is a deterministic function of the input
/// order.
fn prune_contained(rects: &mut Vec<FreeRect>) {
    let mut kept: Vec<FreeRect> = Vec::with_capacity(rects.len());
    for (index, candidate) in rects.iter().enumerate() {
        let contained = rects.iter().enumerate().any(|(other_index, other)| {
            other_index != index
                && contains(*other, *candidate)
                && (*other != *candidate || other_index < index)
        });
        if !contained {
            kept.push(*candidate);
        }
    }
    *rects = kept;
}

/// The chart a placement at outer-rectangle `(x, y)` produces.
fn chart_at(page_index: usize, x: u32, y: u32, width: u32, height: u32, padding: u32) -> Chart {
    Chart {
        page: u16::try_from(page_index).unwrap_or(u16::MAX),
        x: x.saturating_add(padding),
        y: y.saturating_add(padding),
        width,
        height,
    }
}

/// A prepared set of HDR atlas pages, gutter-dilated.
///
/// Assembled once per variant, after the transport solver produced every
/// chart's texels. The renderer uploads each page's irradiance and directional
/// planes; nothing rewrites a page at runtime — a switchable fixture's
/// illumination lives in its own prepared layer set instead.
#[derive(Clone, Debug, PartialEq)]
pub struct LightmapAtlas {
    pages: Vec<LightmapPage>,
}

impl LightmapAtlas {
    /// Checks layout before any parallel producer can allocate chart texels.
    /// This uses the serial writer's arithmetic and rectangle checks without
    /// allocating page pixels or invoking a fill callback.
    /// # Errors
    /// Returns `PageOverflow`, `InvalidConfig` or `Layout` for invalid inputs.
    pub fn validate_layout(
        config: &LightmapConfig,
        page_count: usize,
        charts: &[(LightmapPatch, Chart)],
    ) -> Result<(), LightmapFailure> {
        Self::validate_layout_cancellable(config, page_count, charts, None)
    }

    pub(crate) fn validate_layout_cancellable(
        config: &LightmapConfig,
        page_count: usize,
        charts: &[(LightmapPatch, Chart)],
        cancel: Option<&AtomicBool>,
    ) -> Result<(), LightmapFailure> {
        check_fill_cancelled(cancel)?;
        let _validated_page_buffer_len_status = validated_page_buffer_len(config, page_count)?;
        let page = LightmapPage {
            width: config.page_edge,
            height: config.page_edge,
            texels: Vec::new().into(),
        };
        for (_, chart) in charts {
            check_fill_cancelled(cancel)?;
            if usize::from(chart.page) >= page_count
                || chart_texel_count(chart).is_none()
                || !chart_fits_page(chart, &page)
            {
                return Err(LightmapFailure::Layout);
            }
        }
        Ok(())
    }

    /// Writes every chart's solved texels into its page and dilates the gutters.
    ///
    /// `charts` and `texels` are parallel: `texels[chart_index]` holds exactly
    /// `chart.width * chart.height` texels, row-major along `v` with `u` the
    /// fast axis, which is the same order [`crate::engine::lighting::transport`]
    /// produced and the same order the shader reconstructs.
    ///
    /// # Errors
    ///
    /// Returns the named [`LightmapFailure`] — `PageOverflow`, `Layout`,
    /// `InvalidConfig`, `FillSize` or `FillNonFinite` — when the page set or a
    /// chart's texels are not exactly what the plan described. A caller must
    /// treat every one of them as "draw the vertex-lit level".
    pub fn assemble(
        config: &LightmapConfig,
        page_count: usize,
        charts: &[(LightmapPatch, Chart)],
        texels: &[Vec<LightmapTexel>],
    ) -> Result<Self, LightmapFailure> {
        Self::assemble_pages(
            config,
            page_count,
            charts,
            texels.iter().map(Vec::as_slice),
            None,
        )
    }

    pub(crate) fn assemble_solution(
        config: &LightmapConfig,
        page_count: usize,
        charts: &[(LightmapPatch, Chart)],
        solution: TransportSolution,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Self, Vec<SwitchableLightmaps>), LightmapFailure> {
        let base =
            Self::assemble_solved_layer(config, page_count, charts, &solution.charts, cancel)?;
        // The validated resident layer (or CPU texels) has now been consumed.
        // Release its host charts before allocating the next layer's pages.
        drop(solution.charts);
        if !solution.switchable.is_empty() {
            crate::engine::progress::stage("assembling switchable lightmap atlases");
        }
        check_fill_cancelled(cancel)?;
        let mut switchable = Vec::with_capacity(solution.switchable.len());
        for (light_index, solved_charts) in solution.switchable {
            let pages =
                Self::assemble_solved_layer(config, page_count, charts, &solved_charts, cancel)?
                    .into_pages();
            switchable.push(SwitchableLightmaps { light_index, pages });
        }
        check_fill_cancelled(cancel)?;
        Ok((base, switchable))
    }

    fn assemble_solved_layer(
        config: &LightmapConfig,
        page_count: usize,
        charts: &[(LightmapPatch, Chart)],
        solved: &[crate::engine::lighting::transport::SolvedChart],
        cancel: Option<&AtomicBool>,
    ) -> Result<Self, LightmapFailure> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some(pages) = crate::engine::lighting::transport::rtx_bake::assemble_resident_atlas(
            config, page_count, charts, solved, cancel,
        )? {
            return Ok(Self { pages });
        }
        Self::assemble_pages(
            config,
            page_count,
            charts,
            solved.iter().map(|chart| chart.texels.as_slice()),
            cancel,
        )
    }

    fn assemble_pages<'a>(
        config: &LightmapConfig,
        page_count: usize,
        charts: &[(LightmapPatch, Chart)],
        texels: impl ExactSizeIterator<Item = &'a [LightmapTexel]>,
        cancel: Option<&AtomicBool>,
    ) -> Result<Self, LightmapFailure> {
        check_fill_cancelled(cancel)?;
        if charts.len() != texels.len() {
            return Err(LightmapFailure::FillSize);
        }
        let _validated_page_buffer_len_status = validated_page_buffer_len(config, page_count)?;
        let mut pages: Vec<LightmapPage> = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            pages.push(LightmapPage::empty_cancellable(config.page_edge, cancel)?);
        }
        for ((patch, chart), chart_texels) in charts.iter().zip(texels) {
            check_fill_cancelled(cancel)?;
            let Some(page) = pages.get_mut(usize::from(chart.page)) else {
                return Err(LightmapFailure::Layout);
            };
            let Some(expected) = chart_texel_count(chart) else {
                return Err(LightmapFailure::Layout);
            };
            if !chart_fits_page(chart, page) {
                return Err(LightmapFailure::Layout);
            }
            if chart_texels.len() != expected {
                return Err(LightmapFailure::FillSize);
            }
            for chunk in chart_texels.chunks(ATLAS_TEXELS_PER_CHECK) {
                check_fill_cancelled(cancel)?;
                if !chunk.iter().all(|texel| texel.is_finite()) {
                    return Err(LightmapFailure::FillNonFinite);
                }
            }
            write_chart(page, chart, chart_texels, cancel)?;
            dilate(page, chart, config.padding_for(patch.kind), cancel)?;
        }
        Ok(Self { pages })
    }

    /// The assembled pages, in page order.
    #[must_use]
    pub fn pages(&self) -> &[LightmapPage] {
        &self.pages
    }

    /// Consumes the atlas, returning its pages.
    #[must_use]
    pub fn into_pages(self) -> Vec<LightmapPage> {
        self.pages
    }

    /// Number of resident pages.
    #[must_use]
    pub const fn page_count(&self) -> usize {
        self.pages.len()
    }
}

/// Largest page edge an atlas build may use, in texels.
///
/// Mirrors the package reader's bound: a config above it could never be
/// packaged, so it is rejected before any page is allocated.
const MAX_LIGHTMAP_PAGE_EDGE_SANITY: u32 = 4096;

/// Shared configuration validation for preflight and serial atlas writing.
fn validated_page_buffer_len(
    config: &LightmapConfig,
    page_count: usize,
) -> Result<usize, LightmapFailure> {
    if page_count > config.max_pages {
        return Err(LightmapFailure::PageOverflow);
    }
    if config.page_edge == 0
        || config.page_edge > MAX_LIGHTMAP_PAGE_EDGE_SANITY
        || config.usable_edge() == 0
    {
        return Err(LightmapFailure::InvalidConfig);
    }
    // Both the texel count and its resident byte size must be addressable
    // before any page is allocated; a malicious or mistaken config can never
    // ask for an unrepresentable allocation.
    let texels = texel_count_for_edge(config.page_edge)?;
    let _checked_mul_status = texels
        .checked_mul(usize::try_from(config.bytes_per_texel.max(1)).unwrap_or(usize::MAX))
        .ok_or(LightmapFailure::InvalidConfig)?;
    Ok(page_count)
}

/// Texels one square page of `edge` texels holds, when addressable.
fn texel_count_for_edge(edge: u32) -> Result<usize, LightmapFailure> {
    let edge_texels =
        usize::try_from(edge).map_err(|_unrepresentable_edge| LightmapFailure::InvalidConfig)?;
    edge_texels
        .checked_mul(edge_texels)
        .ok_or(LightmapFailure::InvalidConfig)
}

/// Texels one chart holds, or `None` for a zero-sized chart.
fn chart_texel_count(chart: &Chart) -> Option<usize> {
    if chart.width == 0 || chart.height == 0 {
        return None;
    }
    let width = usize::try_from(chart.width).ok()?;
    let height = usize::try_from(chart.height).ok()?;
    width.checked_mul(height)
}

/// True when a chart's data rectangle lies inside its page.
fn chart_fits_page(chart: &Chart, page: &LightmapPage) -> bool {
    chart
        .x
        .checked_add(chart.width)
        .is_some_and(|right| right <= page.width)
        && chart
            .y
            .checked_add(chart.height)
            .is_some_and(|bottom| bottom <= page.height)
}

/// Copies one chart's solved texels into its page.
fn write_chart(
    page: &mut LightmapPage,
    chart: &Chart,
    texels: &[LightmapTexel],
    cancel: Option<&AtomicBool>,
) -> Result<(), LightmapFailure> {
    for row in 0..chart.height {
        check_fill_cancelled(cancel)?;
        let y = chart.y.checked_add(row).ok_or(LightmapFailure::Layout)?;
        for column in 0..chart.width {
            let x = chart.x.checked_add(column).ok_or(LightmapFailure::Layout)?;
            let index = usize::try_from(
                u64::from(row)
                    .checked_mul(u64::from(chart.width))
                    .and_then(|v| v.checked_add(u64::from(column)))
                    .ok_or(LightmapFailure::Layout)?,
            )
            .map_err(|_unrepresentable_index| LightmapFailure::Layout)?;
            let value = texels
                .get(index)
                .copied()
                .ok_or(LightmapFailure::FillSize)?;
            page.set_texel(x, y, value);
        }
    }
    Ok(())
}

/// Dilates a chart's border outwards into its own gutter.
///
/// Every gutter texel receives the nearest data texel of the chart (clamped to
/// the opposite edge at a corner), so a bilinear sample just outside the data
/// rectangle still resolves the chart's edge colour. Gutter rectangles never
/// overlap another chart's data or gutter, which is what the `padding`-wide
/// outer rectangle reserved at allocation time guarantees.
fn dilate(
    page: &mut LightmapPage,
    chart: &Chart,
    padding: u32,
    cancel: Option<&AtomicBool>,
) -> Result<(), LightmapFailure> {
    if padding == 0 || chart.width == 0 || chart.height == 0 {
        return Ok(());
    }
    let right = chart.x.saturating_add(chart.width).saturating_sub(1);
    let bottom = chart.y.saturating_add(chart.height).saturating_sub(1);
    let x_start = chart.x.saturating_sub(padding);
    let y_start = chart.y.saturating_sub(padding);
    let x_end = chart.x.saturating_add(chart.width).saturating_add(padding);
    let y_end = chart.y.saturating_add(chart.height).saturating_add(padding);
    for y in y_start..y_end {
        check_fill_cancelled(cancel)?;
        for x in x_start..x_end {
            let inside = x >= chart.x && x <= right && y >= chart.y && y <= bottom;
            if inside {
                continue;
            }
            let source_x = x.clamp(chart.x, right);
            let source_y = y.clamp(chart.y, bottom);
            if let Some(value) = page.texel(source_x, source_y) {
                page.set_texel(x, y, value);
            }
        }
    }
    Ok(())
}

/// Byte offset of texel `(x, y)` in a page's row-major buffer.
fn texel_offset(page: &LightmapPage, x: u32, y: u32) -> Option<usize> {
    if x >= page.width || y >= page.height {
        return None;
    }
    let stride = usize::try_from(page.width).ok()?;
    let row = usize::try_from(y).ok()?.checked_mul(stride)?;
    row.checked_add(usize::try_from(x).ok()?)
}

/// Encodes one page as PNG bytes, for the developer atlas dump and for tests.
///
/// The HDR values are tone mapped for the dump with the same soft knee the
/// shader uses, evaluated on the isotropic term: this is a developer preview of
/// the atlas, not the shipped light.
///
/// # Errors
///
/// Returns a message when the page's buffer does not match its dimensions or
/// the PNG encoder rejects the image.
pub fn page_png_bytes(page: &LightmapPage) -> Result<Vec<u8>, String> {
    let texels = usize::try_from(page.width)
        .ok()
        .and_then(|width| {
            usize::try_from(page.height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .ok_or_else(|| "atlas page is too large to address".to_string())?;
    if texels != page.texels.len() {
        return Err("atlas page buffer does not match its dimensions".to_string());
    }
    let mut rgba = vec![0u8; texels.saturating_mul(4)];
    for (target, texel) in rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(page.texels.iter())
    {
        let normal = [0.0_f32, 1.0, 0.0];
        let light = texel.light_at(normal);
        let display = crate::engine::lighting::transport::soft_clip(light);
        target.copy_from_slice(&[
            encode_display(display[0]),
            encode_display(display[1]),
            encode_display(display[2]),
            255,
        ]);
    }
    crate::engine::materials::encode_png(&crate::engine::materials::RawImage::new(
        page.width,
        page.height,
        rgba,
    ))
}

/// Encodes one display-space channel as a byte, rounding to nearest.
const fn encode_display(value: f32) -> u8 {
    if value.is_nan() {
        return 0;
    }
    let clamped = value.clamp(0.0, 1.0);
    // `clamped * 255 + 0.5` is in [0.5, 255.5], so the cast cannot leave u8.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "`clamped * 255 + 0.5` is in [0.5, 255.5], so the cast cannot leave u8."
    )]
    let byte = clamped.mul_add(255.0, 0.5) as u8;
    byte
}

/// Writes one page as a PNG under `path`, creating parent directories.
///
/// Used by the developer atlas dump (`PLACES_DUMP_LIGHTMAPS=1`), which puts its
/// files under `target/diagnostics/atlases/`.
/// # Errors
///
/// Returns a message when the page cannot be encoded or the file cannot be
/// written.
pub fn write_page_png(page: &LightmapPage, path: &Path) -> Result<(), String> {
    let bytes = page_png_bytes(page)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    std::fs::write(path, bytes).map_err(|error| error.to_string())
}
