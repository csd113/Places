//! Resolve the texture slots shared by world draws for the lifetime of a level.

use super::super as gpu;
use super::WorldDraw;
use crate::engine::materials::{MaterialTable, ResolvedTexture, TextureOrigin};
use crate::engine::quality::TextureQuality;
use crate::engine::render::cpu::materials::{MaterialRenderState, resolve_surface_material};
use crate::engine::render::cpu::mesh::SurfaceKind;
use gpu::texture::{
    CacheOutcome, GpuTexture, TextureCache, TextureKey, TextureSemantic, TextureUploadRequest,
};
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

/// The base texture one world draw samples, or `None` for the fallback.
///
/// A thin view of the neutral [`resolve_surface_material`] result: the resolved
/// base-colour texture index, looked up in the existing neutral
/// [`MaterialTable`]. Fixtures, prop placeholders and decals are not part of the
/// world draw set; an empty material key (`MATERIAL_NONE`, which is
/// `u16::MAX`) resolves to the fallback.
#[must_use]
fn resolve_base_texture<'a>(
    draw: &WorldDraw,
    materials: &MaterialRenderState,
    table: &'a MaterialTable,
) -> Option<&'a ResolvedTexture> {
    let key = draw.surface_key();
    resolve_surface_material(key, materials, table, true)
        .texture
        .and_then(|slot| {
            table
                .textures()
                .get(usize::try_from(slot).unwrap_or(usize::MAX))
        })
}

/// What one level's world texture resolution did, as plain counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldTextureStats {
    /// World draws the level holds.
    pub draws: usize,
    /// Draws that resolved a base texture.
    pub textured_draws: usize,
    /// Draws that sample the shared fallback sheet.
    pub fallback_draws: usize,
    /// Draws that sample a fixture family's luminous-face sheet.
    pub fixture_draws: usize,
    /// Distinct base textures the draw set uses.
    pub unique: usize,
    /// GPU uploads this level load performed.
    pub uploads: usize,
    /// Lookups the renderer's cache already held.
    pub cache_hits: usize,
    /// Base textures that are the diagnostic missing-texture pattern.
    pub missing: usize,
    /// Texel storage all sampled textures occupy, mip levels included.
    pub resident_bytes: usize,
    /// The longest level-0 edge among the sampled textures.
    pub max_edge: u32,
}

/// The per-draw GPU textures of one uploaded world.
///
/// Resolved once per level load, never per frame. Each draw maps to one entry;
/// every surface that shares a texture shares the entry (and therefore one GPU
/// upload and one bind group). The `Arc`s keep the GPU textures alive even when
/// the cache is cleared for a profile change, so a frame between the release
/// and the level rebuild can still draw.
pub struct WorldTextures {
    /// Distinct GPU textures the draw set uses, in first-use order.
    entries: Vec<Arc<GpuTexture>>,
    /// Entry index per [`WorldDraw`], in draw order.
    per_draw: Vec<usize>,
    stats: WorldTextureStats,
}

impl WorldTextures {
    /// Resolves every world draw to its base texture, uploading what the cache
    /// does not hold yet.
    ///
    /// Called from the level upload with the resolved material table the engine
    /// already owns. A draw without a resolvable base texture (an empty
    /// material key, a stale table, a placeholder box) samples the fallback
    /// sheet; a fixture draw samples its family's sheet from the already
    /// uploaded `fixture_sheets` list. Both are normal, deterministic outcomes,
    /// not errors.
    ///
    /// The distinct base textures are collected first, in first-use order, and
    /// their CPU preparation (fit + mip chain) runs in one parallel batch; the
    /// GPU uploads stay serial and on the caller's thread. The draw mapping,
    /// the entry order and every counter are identical to resolving one draw at
    /// a time.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "one resolution pass over the level's draws and materials"
    )] // one resolution pass over the level's draws and materials
    pub fn resolve(
        cache: &mut TextureCache,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draws: &[WorldDraw],
        materials: &MaterialRenderState,
        table: &MaterialTable,
        fixture_sheets: &[Arc<GpuTexture>],
        level: TextureQuality,
    ) -> Self {
        /// Which texture one draw samples during the mapping pass.
        enum DrawTexture {
            /// The fixture family's sheet slot, indexed by material.
            Fixture(usize),
            /// One entry of the batched base-texture request list.
            Base(usize),
            /// The shared fallback sheet.
            Fallback,
        }

        let mut stats = WorldTextureStats {
            draws: draws.len(),
            ..WorldTextureStats::default()
        };
        let mut requests: Vec<TextureUploadRequest<'_>> = Vec::new();
        let mut sources: Vec<DrawTexture> = Vec::with_capacity(draws.len());
        // The identity includes the lifetime, exactly like the cache's two maps:
        // the same key can legitimately be a catalog entry and a pack entry.
        let mut request_by_key: HashMap<(TextureKey, bool), usize> = HashMap::new();
        // Pass 1: classify every draw and collect the distinct base textures
        // (one request per semantic identity, in first-use order).
        for draw in draws {
            if draw.kind == SurfaceKind::Light
                && draw.material != crate::engine::render::cpu::mesh::MATERIAL_NONE
            {
                stats.fixture_draws = stats.fixture_draws.saturating_add(1);
                sources.push(DrawTexture::Fixture(
                    usize::try_from(draw.material).unwrap_or(usize::MAX),
                ));
                continue;
            }
            let Some(resolved) = resolve_base_texture(draw, materials, table) else {
                stats.fallback_draws = stats.fallback_draws.saturating_add(1);
                sources.push(DrawTexture::Fallback);
                continue;
            };
            stats.textured_draws = stats.textured_draws.saturating_add(1);
            if resolved.origin == TextureOrigin::Missing {
                stats.missing = stats.missing.saturating_add(1);
            }
            let key = TextureKey::new(resolved, TextureSemantic::BaseColorDisplay, level);
            let identity = (key.clone(), resolved.origin == TextureOrigin::Pack);
            let index = match request_by_key.entry(identity) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let index = requests.len();
                    let _configured_insert = entry.insert(index);
                    requests.push(TextureUploadRequest {
                        key,
                        image: resolved.image.as_ref(),
                        origin: resolved.origin,
                    });
                    index
                }
            };
            sources.push(DrawTexture::Base(index));
        }
        crate::engine::perf::startup_mark("world textures: plan");

        // One batch: cache hits are served from the maps, the misses are
        // prepared in parallel and uploaded serially in first-use order.
        let resolved_textures = cache.get_or_upload_batch(device, queue, &requests);
        crate::engine::perf::startup_mark("world textures: batch");

        // Pass 2: map each draw to its entry. The counters come from the batch
        // results: every miss uploads exactly once (its first draw), so the
        // remaining textured draws are cache hits, exactly like the serial
        // loop's outcome accounting.
        stats.uploads = resolved_textures
            .iter()
            .filter(|entry| entry.0 == CacheOutcome::Uploaded)
            .count();
        stats.cache_hits = stats.textured_draws.saturating_sub(stats.uploads);
        // Entries own these allocations through the whole plan, so pointer
        // identity is stable and slot order still follows first occurrence.
        let mut entries: Vec<Arc<GpuTexture>> = Vec::new();
        let mut slots = HashMap::new();
        let mut per_draw: Vec<usize> = Vec::with_capacity(draws.len());
        for source in &sources {
            let texture = match source {
                DrawTexture::Fixture(index) => fixture_sheets
                    .get(*index)
                    .map_or_else(|| cache.fallback(), Arc::clone),
                DrawTexture::Base(index) => resolved_textures
                    .get(*index)
                    .map_or_else(|| cache.fallback(), |entry| Arc::clone(&entry.1)),
                DrawTexture::Fallback => cache.fallback(),
            };
            let slot = *slots.entry(Arc::as_ptr(&texture)).or_insert_with(|| {
                entries.push(texture);
                entries.len().saturating_sub(1)
            });
            per_draw.push(slot);
        }
        stats.unique = entries.iter().filter(|entry| !entry.is_fallback()).count();
        stats.resident_bytes = entries
            .iter()
            .map(|entry| usize::try_from(entry.meta().resident_bytes).unwrap_or(usize::MAX))
            .sum();
        stats.max_edge = entries
            .iter()
            .map(|entry| entry.meta().max_edge())
            .max()
            .unwrap_or(0);
        Self {
            entries,
            per_draw,
            stats,
        }
    }

    /// The entry index one [`WorldDraw`] samples.
    #[must_use]
    pub fn slot_for_draw(&self, draw_index: usize) -> Option<usize> {
        self.per_draw.get(draw_index).copied()
    }

    /// The GPU texture of one entry index.
    #[must_use]
    pub fn entry(&self, slot: usize) -> Option<&GpuTexture> {
        self.entries.get(slot).map(Arc::as_ref)
    }

    /// The resolution counters.
    #[must_use]
    pub const fn stats(&self) -> WorldTextureStats {
        self.stats
    }
}
