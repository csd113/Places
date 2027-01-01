//! The UI polls one process-wide mip preparation slot. Cancelled owners
//! keep it until they stop. The render thread can drain one batch while
//! preparing another. Each holds at most one 2048² RGBA8 chain by byte count.
use super::{
    CacheOutcome, GpuTexture, PreparedTexture, RawImage, TextureCache, TextureKey, TextureOrigin,
    TextureUpload,
};
use std::sync::Arc;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};

static PREPARING: AtomicBool = AtomicBool::new(false);
struct Slot;
impl Drop for Slot {
    fn drop(&mut self) {
        PREPARING.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub struct TextureSource {
    pub key: TextureKey,
    pub image: Arc<RawImage>,
    pub origin: TextureOrigin,
}
pub struct PreparedImage {
    key: TextureKey,
    origin: TextureOrigin,
    pixels: PreparedTexture,
    diagnostic: bool,
    upload: Option<(Arc<GpuTexture>, usize, u32)>,
    model_source: Option<std::sync::Weak<RawImage>>,
}
impl PreparedImage {
    pub(in crate::engine::render::wgpu) const fn origin(&self) -> TextureOrigin {
        self.origin
    }

    pub const fn key(&self) -> &TextureKey {
        &self.key
    }
    pub fn model_source_address(&self) -> Option<usize> {
        self.model_source
            .as_ref()
            .map(|source| source.as_ptr().addr())
    }
    pub(in crate::engine::render::wgpu) const fn resident_bytes(&self) -> u64 {
        self.pixels.resident_bytes
    }
    pub const fn is_diagnostic(&self) -> bool {
        self.diagnostic
    }
}
pub struct TextureJob {
    response: mpsc::Receiver<Vec<PreparedImage>>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for TextureJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}
impl TextureJob {
    /// Bound both fitted bytes and descriptor count. A full 2048² mip chain
    /// is the largest single request admitted at Ultra quality.
    pub(in crate::engine::render::wgpu) fn start_batch(
        sources: &mut std::collections::VecDeque<TextureSource>,
        cache: &TextureCache,
        device_max_edge: u32,
    ) -> Result<Option<Self>, String> {
        const BATCH_BYTES: u64 = (2048 * 2048 * 4 * 4 - 4) / 3;
        let mut remaining = BATCH_BYTES;
        let mut batch = Vec::new();
        for source in sources.iter().take(32) {
            // Return to the caller for cached ownership and budget accounting.
            if cache.upload_is_cached(&source.key, source.origin) {
                break;
            }
            let edge = source.key.level.edge().min(device_max_edge);
            let bytes = super::mip_chain_bytes(&source.image, edge);
            let Some(next) = remaining.checked_sub(bytes) else {
                break;
            };
            remaining = next;
            batch.push(source.clone());
        }
        let count = batch.len();
        if count == 0 {
            return Err("Cannot fit a prepared texture in the mip batch".into());
        }
        let job = Self::start(batch, device_max_edge)?;
        if job.is_some() {
            drop(sources.drain(..count));
        }
        Ok(job)
    }

    fn start(sources: Vec<TextureSource>, device_max_edge: u32) -> Result<Option<Self>, String> {
        Self::start_with(move |flag| {
            let mut prepared = Vec::with_capacity(sources.len());
            for source in sources {
                if flag.load(Ordering::Acquire) {
                    return prepared;
                }
                let model_source = if source.key.logical.starts_with("model-image-v1:") {
                    Some(Arc::downgrade(&source.image))
                } else {
                    None
                };
                let Some(pixels) = PreparedTexture::staged(
                    &source.image,
                    source.key.level,
                    source.key.semantic,
                    device_max_edge,
                    flag,
                ) else {
                    return Vec::new();
                };
                prepared.push(PreparedImage {
                    key: source.key,
                    origin: source.origin,
                    pixels,
                    diagnostic: false,
                    upload: None,
                    model_source,
                });
            }
            prepared
        })
    }

    /// Decodes and prepares one PNG under the same process-wide scratch bound.
    pub fn start_decal(
        catalog: Arc<crate::engine::loader::PropCatalog>,
        root: Option<std::path::PathBuf>,
        id: Option<String>,
        level: crate::engine::quality::TextureQuality,
        device_max_edge: u32,
    ) -> Result<Option<Self>, String> {
        Self::start_with(move |flag| {
            if flag.load(Ordering::Acquire) {
                return Vec::new();
            }
            let (image, diagnostic) = id.as_ref().map_or_else(
                || {
                    (
                        Arc::new(crate::engine::materials::BuiltinImage::DecalAtlas.decode()),
                        false,
                    )
                },
                |name| match crate::engine::materials::resolve_decal_sheet(
                    catalog.assets(),
                    root.as_deref(),
                    &mut crate::engine::materials::TextureCache::new(),
                    name,
                ) {
                    Ok(sheet) => (sheet.image, false),
                    Err(error) => {
                        crate::engine::logging::warn_once(
                            format!("decal-sheet:{name}"),
                            format!("[decals] {error}; drawing the diagnostic sheet instead"),
                        );
                        (Arc::new(crate::engine::materials::missing_texture()), true)
                    }
                },
            );
            if flag.load(Ordering::Acquire) {
                return Vec::new();
            }
            let key = TextureKey {
                logical: super::model_image_key(&image),
                semantic: super::TextureSemantic::BaseColorDisplay,
                class: crate::engine::quality::TextureClass::DecalSheet,
                level,
                wrap: super::TextureWrap::Repeat,
            };
            let Some(pixels) =
                PreparedTexture::staged(&image, level, key.semantic, device_max_edge, flag)
            else {
                return Vec::new();
            };
            vec![PreparedImage {
                key,
                origin: TextureOrigin::Catalog,
                pixels,
                diagnostic,
                upload: None,
                model_source: None,
            }]
        })
    }

    /// One bounded sky PNG shares the existing process-wide preparation slot.
    pub(in crate::engine::render::wgpu) fn start_sky(
        source: super::super::sky::SkySource,
        device_max_edge: u32,
    ) -> Result<Option<Self>, String> {
        Self::start_with(move |flag| {
            if flag.load(Ordering::Acquire) {
                return Vec::new();
            }
            let Some(image) = source.decode() else {
                return Vec::new();
            };
            if flag.load(Ordering::Acquire) {
                return Vec::new();
            }
            let Some(pixels) = PreparedTexture::staged(
                &Arc::new(image),
                source.key.level,
                source.key.semantic,
                device_max_edge,
                flag,
            ) else {
                return Vec::new();
            };
            vec![PreparedImage {
                key: source.key,
                origin: TextureOrigin::Catalog,
                pixels,
                diagnostic: false,
                upload: None,
                model_source: None,
            }]
        })
    }

    fn start_with(
        prepare: impl FnOnce(&AtomicBool) -> Vec<PreparedImage> + Send + 'static,
    ) -> Result<Option<Self>, String> {
        let _work = crate::engine::perf::workload::span("mip_start", 1);
        if PREPARING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(None);
        }
        let slot = Slot;
        let (send, response) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&cancelled);
        let asset_reads = crate::engine::assets::reads::current();
        let run = move || {
            let _slot = slot;
            let _asset_scope = crate::engine::assets::reads::enter(asset_reads);
            let job = crate::engine::perf::workload::span("mip_job", 1);
            let prepared = prepare(&flag);
            drop(job);
            crate::engine::perf::workload::report("mip", 0);
            if !flag.load(Ordering::Acquire) {
                let _delivered = send.send(prepared);
            }
        };
        // Keep a single admitted chain batch, even across supersession. The
        // serial CPU configuration still needs one off-frame job.
        if let Some(pool) = crate::engine::runtime_work::pool() {
            pool.spawn(move || {
                // A failed detached job must close the response channel,
                // not abort the process or leave the slot occupied.
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
                    crate::engine::logging::warn(format!(
                        "Mip worker failed: {}",
                        crate::engine::logging::panic_message(payload.as_ref())
                    ));
                }
            });
        } else {
            let _worker = std::thread::Builder::new()
                .name("places-upload-mips".into())
                .spawn(run)
                .map_err(|error| format!("Cannot prepare upload mip chains: {error}"))?;
        }
        Ok(Some(Self {
            response,
            cancelled,
        }))
    }
    pub fn poll(&self) -> Result<Option<Vec<PreparedImage>>, String> {
        match self.response.try_recv() {
            Ok(images) => Ok(Some(images)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("Upload mip preparation stopped before completion".into())
            }
        }
    }
}

impl TextureCache {
    pub fn prepared_texture(&self, key: &TextureKey) -> Option<Arc<GpuTexture>> {
        self.get(key, TextureOrigin::Catalog).cloned()
    }
    pub fn upload_is_cached(&self, key: &TextureKey, origin: TextureOrigin) -> bool {
        self.get(key, origin).is_some()
    }
    pub fn install_prepared_image(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image: &mut PreparedImage,
    ) -> Result<Option<CacheOutcome>, String> {
        self.check_prepared_key(&image.key, image.origin, image.resident_bytes())?;
        if let Some(source) = image
            .model_source
            .as_ref()
            .filter(|source| source.strong_count() != 0)
        {
            self.model_keys
                .remember(source.clone(), image.key.logical.clone());
        }
        self.retire_prior_revision(&image.key, image.origin);
        if self.get(&image.key, image.origin).is_some() {
            return Ok(Some(CacheOutcome::Reused));
        }
        let (texture, mip, y) = image.upload.get_or_insert_with(|| {
            (
                Arc::new(GpuTexture::allocate_prepared(
                    device,
                    &self.layout,
                    &self.samplers,
                    &TextureUpload {
                        key: &image.key,
                        prepared: &image.pixels,
                        origin: image.origin,
                        fallback: false,
                    },
                )),
                0,
                0,
            )
        });
        let (finished, submitted) = super::upload_prepared_strip_group(
            device,
            queue,
            &texture.texture,
            &image.pixels.levels,
            mip,
            y,
        )?;
        self.strip_submitted = self.strip_submitted.saturating_add(submitted);
        if !finished {
            return Ok(None);
        }
        let (finished_texture, _, _) = image
            .upload
            .take()
            .ok_or("Completed texture missing its upload")?;
        drop(
            self.map_mut(image.origin)
                .insert(image.key.clone(), finished_texture),
        );
        Ok(Some(CacheOutcome::Uploaded))
    }
}

#[cfg(feature = "visual-diagnostics")]
pub fn is_preparing() -> bool {
    PREPARING.load(Ordering::Acquire)
}
