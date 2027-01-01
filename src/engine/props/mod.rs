//! Placeable asset loading, caching and budget validation.
//!
//! Levels reference assets by logical id (`core:chair`, `spooner-man`); the
//! asset catalog maps that id to a canonical resource path below the asset root
//! (`assets/`). This module resolves those paths and parses each GLB once
//! while its request dependency is retained, and keeps the decoded model
//! (vertices, indices, textures) behind an `Arc` so
//! twenty placed chairs share one CPU copy and one GPU texture upload per
//! texture the model uses.
//!
//! Failure is always graceful: a missing or malformed model is remembered as an
//! error (never retried in a loop) and the renderer falls back to the prop's
//! catalogue-sized placeholder box, with a developer-facing message on stderr.
//! A model that loads but exceeds the Places art budget is *not* a failure: it
//! draws normally and gets one developer warning naming the budget it breaks.

pub(crate) mod catalog;
pub(crate) mod extractor_hood;
pub(crate) mod feltling_carry;
pub(crate) mod feltling_costume;
mod humanoid_motion;
pub(crate) mod model_collision;
pub(crate) use humanoid_motion::aliases as motion_aliases;
pub(crate) use humanoid_motion::paths as motion_dependencies;
pub(crate) use humanoid_motion::{FINGER_CLIPS, TWO_ARM_WAVE};

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

use crate::engine::gltf::{AtlasCache, PendingModel, PropModel};
use crate::engine::level::{
    ENTITY_TRIANGLE_BUDGET, PROP_TEXTURE_NATIVE_SIZE, PROP_TEXTURE_PACK_BUDGET_BYTES,
    PROP_TRIANGLE_BUDGET,
};
use crate::engine::materials::{DecodedBatch, decode_batch, level_decode_workers};

/// One model's decoded asset plus the path it came from.
#[derive(Debug)]
pub struct LoadedPropAsset {
    pub model_path: String,
    pub model: PropModel,
}

/// Exact reviewed export identity, enforced on every source model load.
/// A changed accepted export must not inherit an older geometry certificate.
#[must_use]
pub(crate) fn reviewed_source_matches(path: &str, sha256: &str) -> bool {
    completed_model_review(path).is_some_and(|review| review.sha256 == sha256)
}

/// Stable prepared-batch identity. The suffix distinguishes material variants
/// in transport, package texture restoration and GPU caches; it is never used
/// as a filesystem path. Source resources retain their normal catalog paths.
pub(crate) fn model_variant_identity(
    model_path: &str,
    overrides: &std::collections::BTreeMap<u16, String>,
) -> String {
    if overrides.is_empty() {
        return model_path.to_string();
    }
    let mut bytes = Vec::new();
    for (slot, id) in overrides {
        bytes.extend_from_slice(&slot.to_le_bytes());
        bytes.extend_from_slice(&u64::try_from(id.len()).unwrap_or(u64::MAX).to_le_bytes());
        bytes.extend_from_slice(id.as_bytes());
    }
    format!(
        "{model_path}#materials-{}",
        crate::engine::package::hash::sha256_hex(&bytes)
    )
}

/// Decoded texture memory held by the cache, in bytes (RGBA, uncompressed).
#[must_use]
pub fn texture_bytes(model: &PropModel) -> usize {
    model
        .textures
        .iter()
        .map(|texture| texture.rgba.len())
        .sum()
}

/// True when a pack's decoded prop textures exceed the desktop pack budget.
///
/// The budget is [`PROP_TEXTURE_PACK_BUDGET_BYTES`]: generous enough that a
/// catalogue of native 256x256 sheets is unremarkable, firm enough to reject a
/// pathological or accidentally duplicated multi-gigabyte set.
#[must_use]
pub const fn pack_texture_budget_exceeded(decoded_bytes: usize) -> bool {
    decoded_bytes > PROP_TEXTURE_PACK_BUDGET_BYTES
}

/// Reviewed native texture edge for a model, shared by runtime diagnostics
/// and shipped-asset validation. These cloth prints and gift wraps need their
/// documented detail at metre scale; new or similarly named models still use
/// the ordinary budget until reviewed.
fn prop_texture_art_budget(model_path: &str) -> u32 {
    completed_model_review(model_path).map_or(PROP_TEXTURE_NATIVE_SIZE, |review| {
        review.texture_edge.max(PROP_TEXTURE_NATIVE_SIZE)
    })
}

/// Exact reviewed exports retain their authored detail without increasing the
/// ordinary asset limits. The shipped gate also verifies each accepted hash.
#[derive(serde::Deserialize)]
struct CompletedModelReview {
    sha256: String,
    triangles: usize,
    texture_edge: u32,
    #[serde(default)]
    clamped_uv_overscan: bool,
    #[serde(default)]
    engine_triangle_limit: Option<usize>,
    #[serde(default)]
    bounds_min: Option<[f32; 3]>,
    #[serde(default)]
    bounds_max: Option<[f32; 3]>,
}

fn completed_model_review(model_path: &str) -> Option<&'static CompletedModelReview> {
    static REVIEWS: OnceLock<std::collections::BTreeMap<String, CompletedModelReview>> =
        OnceLock::new();
    REVIEWS
        .get_or_init(|| {
            serde_json::from_str(include_str!("../../../assets/completed-models.json"))
                .unwrap_or_default()
        })
        .get(model_path)
}

fn prop_triangle_art_budget(model_path: &str, skinned: bool) -> usize {
    completed_model_review(model_path).map_or(
        if skinned {
            ENTITY_TRIANGLE_BUDGET
        } else {
            PROP_TRIANGLE_BUDGET
        },
        |review| {
            review.triangles.max(if skinned {
                ENTITY_TRIANGLE_BUDGET
            } else {
                PROP_TRIANGLE_BUDGET
            })
        },
    )
}

/// The Places art budget a loaded model breaks, if any.
///
/// The art budget is deliberately softer than the parser's engine ceilings: a
/// model above it is a note for the artist, not a load failure. The message
/// names the broken budget so the fix is obvious.
fn art_budget_warning(model_path: &str, model: &PropModel) -> Option<String> {
    let mut reasons: Vec<String> = Vec::new();
    // A skinned model is a character; it gets the documented entity art
    // budget rather than the static-prop one.
    let triangle_budget = prop_triangle_art_budget(model_path, model.skin.is_some());
    if model.triangles > triangle_budget {
        reasons.push(format!(
            "{} triangles (art budget {triangle_budget})",
            model.triangles
        ));
    }
    let texture_budget = prop_texture_art_budget(model_path);
    let oversized: Vec<String> = model
        .textures
        .iter()
        .filter(|texture| texture.width > texture_budget || texture.height > texture_budget)
        .map(|texture| format!("{}x{}", texture.width, texture.height))
        .collect();
    if !oversized.is_empty() {
        reasons.push(format!(
            "texture {} (native prop size {texture_budget}px; \
             larger artwork requires an authoring review)",
            oversized.join(", ")
        ));
    }
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PropAssetStats {
    pub models_loaded: usize,
    /// Source model geometry plus per-vertex skin buffers, once per model.
    pub geometry_and_skin_bytes: usize,
    /// Retained verified GLB source bytes, shared by clones of this cache.
    pub encoded_input_bytes: usize,
    pub models_failed: usize,
    pub triangles: usize,
    pub texture_bytes: usize,
}

/// Cache of parsed prop models keyed by their catalogue model path.
#[derive(Debug, Default, Clone)]
pub struct PropAssets {
    inputs: HashMap<String, ModelInput>,
    atlases: AtlasCache,
    character_textures: HashMap<String, Arc<crate::engine::materials::RawImage>>,
    model_identities: HashMap<String, String>,
    root: Option<PathBuf>,
    models: HashMap<String, Result<Arc<LoadedPropAsset>, String>>,
    escalator_fits: HashMap<(String, u32), Weak<LoadedPropAsset>>,
    elf_feltling: Option<Weak<LoadedPropAsset>>,
    /// Weak ownership permits inactive request images to disappear while
    /// equal family atlases share one decoded allocation across model paths.
    textures: HashMap<String, Weak<crate::engine::materials::RawImage>>,
    image_keys: crate::engine::materials::model_keys::ModelImageKeys,
    /// Model paths that already produced a fallback, so the renderer logs each
    /// broken asset exactly once instead of once per placement.
    reported_failures: Vec<String>,
    /// Model paths that already produced an art-budget warning, so a model
    /// with many placements still warns exactly once.
    reported_budget_warnings: Vec<String>,
}

const MAX_APPEARANCES: usize = 128;

pub(crate) type ModelInput = Result<Arc<[u8]>, String>;

/// Catalog-backed sources only. No path resolution is needed during upload.
#[derive(Default)]
pub(crate) struct SpawnAssets {
    pub(crate) models: Vec<Arc<LoadedPropAsset>>,
    pub(crate) appearances: Vec<Arc<crate::engine::materials::RawImage>>,
}

/// Decode a fitted albedo identically for the runtime and the editor picker.
pub(crate) fn load_character_texture(
    root: &Path,
    path: &str,
    id: &str,
) -> Result<crate::engine::materials::RawImage, String> {
    let decoded = crate::engine::materials::load_image_relative(root, path)?;
    validate_appearance(decoded, id)
}

fn validate_appearance(
    decoded: crate::engine::materials::RawImage,
    id: &str,
) -> Result<crate::engine::materials::RawImage, String> {
    if decoded.width != 1024
        || decoded.height != 1024
        || decoded
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel.get(3) != Some(&255))
    {
        return Err(format!(
            "Character texture `{id}` must be an opaque fitted 1024x1024 image"
        ));
    }
    Ok(decoded)
}

impl PropAssets {
    fn read_input(&self, model_path: &str) -> ModelInput {
        let _work = crate::engine::perf::workload::span("model_read", 1);
        let root = self
            .root
            .as_ref()
            .ok_or_else(|| "no asset directory found (expected assets/)".to_string())?;
        let full_path = root.join(model_path);
        crate::engine::assets::read_asset_bytes(
            &full_path,
            crate::engine::gltf::MAX_ENCODED_GLB_BYTES,
        )
        .map(Arc::from)
        .map_err(|error| format!("cannot read prop model {}: {error}", full_path.display()))
    }

    /// Creates a cache using the standard asset search order.
    #[must_use]
    pub fn load_default() -> Self {
        Self {
            root: resolve_prop_root(),
            models: HashMap::new(),
            escalator_fits: HashMap::new(),
            elf_feltling: None,
            textures: HashMap::new(),
            image_keys: crate::engine::materials::model_keys::ModelImageKeys::default(),
            inputs: HashMap::new(),
            atlases: AtlasCache::new(),
            character_textures: HashMap::new(),
            model_identities: HashMap::new(),
            reported_failures: Vec::new(),
            reported_budget_warnings: Vec::new(),
        }
    }

    /// Creates a cache rooted at an explicit directory.
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            models: HashMap::new(),
            escalator_fits: HashMap::new(),
            elf_feltling: None,
            textures: HashMap::new(),
            image_keys: crate::engine::materials::model_keys::ModelImageKeys::default(),
            inputs: HashMap::new(),
            atlases: AtlasCache::new(),
            character_textures: HashMap::new(),
            model_identities: HashMap::new(),
            reported_failures: Vec::new(),
            reported_budget_warnings: Vec::new(),
        }
    }

    /// Resolves one fitted character albedo without copying the model or rig.
    ///
    /// # Errors
    /// Rejects missing, oversized or non-opaque fitted textures.
    pub fn character_texture(
        &mut self,
        catalog: &crate::engine::assets::AssetCatalog,
        id: &str,
    ) -> Result<Arc<crate::engine::materials::RawImage>, String> {
        self.resolve_appearance(catalog, id, None)
    }

    fn resolve_appearance(
        &mut self,
        catalog: &crate::engine::assets::AssetCatalog,
        id: &str,
        verified: Option<&[u8]>,
    ) -> Result<Arc<crate::engine::materials::RawImage>, String> {
        if let Some(image) = self.character_textures.get(id) {
            return Ok(Arc::clone(image));
        }
        let path = catalog
            .texture_path(id)
            .ok_or_else(|| format!("Unknown character texture `{id}`"))?;
        let root = self
            .root
            .as_deref()
            .ok_or("Character texture requires the installed assets")?;
        let decoded = if let Some(bytes) = verified {
            validate_appearance(crate::engine::materials::decode_image(bytes)?, id)?
        } else {
            load_character_texture(root, path, id)?
        };
        if self.character_textures.len() >= MAX_APPEARANCES {
            return Err("Character texture budget exceeded (128 distinct appearances)".into());
        }
        let mut image = Arc::new(decoded);
        self.intern_texture(&mut image);
        drop(
            self.character_textures
                .insert(id.to_string(), Arc::clone(&image)),
        );
        Ok(image)
    }

    /// Any action can override a point's default template. Preload distinct
    /// installed models and fitted appearances, but never interpret an
    /// unrecognized template ID as a path during level preparation.
    pub(crate) fn prepare_spawn_templates(
        &mut self,
        level: &crate::engine::level::LevelDef,
        catalog: &crate::engine::assets::AssetCatalog,
        mut verified: impl FnMut(&str) -> Option<Arc<[u8]>>,
    ) -> Result<(), String> {
        if level.spawn_points.is_empty() || level.spawn_templates.is_empty() {
            return Ok(());
        }
        let _work = crate::engine::perf::workload::span("templates", level.spawn_templates.len());
        self.prepare_textures(
            level
                .spawn_templates
                .iter()
                .filter_map(|template| catalog.placeable(&template.model)?.model.as_deref()),
        )?;
        // The appearance cache is a gameplay limit. Do not let optional
        // templates displace a placed actor or select the order in which a
        // level with more alternatives can use its slots.
        if !self.appearances_fit(level) {
            return Ok(());
        }
        let mut seen = std::collections::HashSet::new();
        for id in level
            .spawn_templates
            .iter()
            .filter_map(|template| template.character_texture.as_deref())
        {
            if !seen.insert(id) || self.character_textures.contains_key(id) {
                continue;
            }
            crate::engine::resources::checkpoint()?;
            let encoded = catalog.texture_path(id).and_then(&mut verified);
            // Missing optional appearances still report their ordinary
            // per-spawn error; cancellation and budget refusals propagate.
            let _fit = self.resolve_appearance(catalog, id, encoded.as_deref());
            crate::engine::resources::checkpoint()?;
        }
        Ok(())
    }

    fn appearances_fit(&self, level: &crate::engine::level::LevelDef) -> bool {
        let appearances = level
            .spawn_templates
            .iter()
            .filter_map(|template| template.character_texture.as_deref());
        let required = level
            .props
            .iter()
            .filter_map(|prop| prop.character_texture.as_deref());
        let existing = self.character_textures.keys().map(String::as_str);
        appearances
            .chain(required)
            .chain(existing)
            .collect::<std::collections::HashSet<_>>()
            .len()
            <= MAX_APPEARANCES
    }

    /// Only successful assets from this visit may be staged on the GPU.
    pub(crate) fn spawn_assets(
        &self,
        level: &crate::engine::level::LevelDef,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> SpawnAssets {
        let mut prepared = SpawnAssets::default();
        if level.spawn_points.is_empty() {
            return prepared;
        }
        let mut models = std::collections::HashSet::new();
        let mut appearances = std::collections::HashSet::new();
        for template in &level.spawn_templates {
            if let Some(path) = catalog
                .placeable(&template.model)
                .and_then(|entry| entry.model.as_deref())
                && models.insert(path)
                && let Some(Ok(model)) = self.models.get(path)
            {
                prepared.models.push(Arc::clone(model));
            }
            if let Some(id) = template.character_texture.as_deref()
                && appearances.insert(id)
                && let Some(image) = self.character_textures.get(id)
            {
                prepared.appearances.push(Arc::clone(image));
            }
        }
        prepared
    }

    /// Resolved asset root, if one exists on disk.
    #[must_use]
    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    /// Retains only successfully decoded models with unchanged declared bytes.
    /// Active worlds keep their own model/image Arcs when a request changes its
    /// dependency set; failed entries are retried once on the next request.
    pub(crate) fn synchronize_dependencies(
        &mut self,
        dependencies: &[crate::engine::package::PackageDependency],
    ) {
        let identities: HashMap<_, _> = dependencies
            .iter()
            .filter(|dependency| dependency.kind == crate::engine::package::DependencyKind::Model)
            .map(|dependency| (dependency.path.clone(), dependency.sha256.clone()))
            .collect();
        let changed = |path: &str| self.model_identities.get(path) != identities.get(path);
        self.character_textures.clear();
        self.elf_feltling = None;
        self.models.retain(|path, cached| {
            cached.is_ok()
                && identities.contains_key(path)
                && !changed(path)
                && !motion_dependencies(path).any(changed)
        });
        // A displayed character can keep a previously fitted asset alive
        // after its source has changed at the same path and rise.
        self.escalator_fits
            .retain(|(path, _), fit| self.models.contains_key(path) && fit.strong_count() > 0);
        self.inputs.retain(|path, _| {
            self.model_identities.get(path).is_some_and(|previous| {
                identities
                    .get(path)
                    .is_some_and(|current| current == previous)
            })
        });
        self.reported_failures
            .retain(|path| self.models.contains_key(path));
        self.reported_budget_warnings
            .retain(|path| self.models.contains_key(path));
        self.textures.retain(|_, image| image.strong_count() > 0);
        self.image_keys.retain_live();
        self.atlases.retain(|_, image| image.strong_count() > 0);
        self.model_identities = identities;
    }

    /// Editor previews retain only the current scene's model dependencies.
    /// The previous GPU scene owns its own Arcs until replacement completes.
    pub(crate) fn retain_preview_models(
        &mut self,
        paths: &std::collections::BTreeSet<String>,
        appearances: &std::collections::BTreeSet<&str>,
    ) {
        // A cloned renderer cache is not evidence that an appearance belongs
        // to the new preview. Old scenes keep their own handles until commit.
        self.character_textures
            .retain(|id, _| appearances.contains(id.as_str()));
        self.models
            .retain(|path, asset| paths.contains(path) && asset.is_ok());
        self.inputs
            .retain(|path, input| paths.contains(path) && input.is_ok());
        self.model_identities.retain(|path, _| paths.contains(path));
        self.reported_failures.retain(|path| paths.contains(path));
        self.reported_budget_warnings
            .retain(|path| paths.contains(path));
        self.textures.retain(|_, image| image.strong_count() > 0);
        self.image_keys.retain_live();
        self.atlases.retain(|_, image| image.strong_count() > 0);
    }

    /// Resolves a rig before the compiler has collected level dependencies.
    ///
    /// # Errors
    /// Returns an error when capture or model loading fails.
    pub(crate) fn resolve_for_rig_validation(
        &mut self,
        model_path: &str,
    ) -> Result<Arc<LoadedPropAsset>, String> {
        if let Some(reads) = crate::engine::assets::reads::current() {
            reads.capture_validation_model(model_path)?;
        }
        self.resolve(model_path)
    }

    /// Loads (or returns the cached) model for a catalogue `model` path.
    ///
    /// A model above the Places art budget still loads; it is logged once as a
    /// developer warning. Only a missing file, invalid GLB, or a model above
    /// the engine ceilings fails.
    /// # Errors
    ///
    /// Returns a message when the model file is missing, is not a valid GLB, or
    /// exceeds the prop engine ceilings.
    pub fn resolve(&mut self, model_path: &str) -> Result<Arc<LoadedPropAsset>, String> {
        crate::engine::resources::checkpoint()?;
        if let Some(cached) = self.models.get(model_path) {
            return cached.clone();
        }
        let result = self.model_input(model_path).and_then(|input| {
            let pending = Self::prepare(model_path, &input)?;
            self.finish(model_path, pending, &DecodedBatch::new())
        });
        self.remember(model_path, &result);
        result
    }

    pub(crate) fn prepare_textures<'a>(
        &mut self,
        models_to_load: impl Iterator<Item = &'a str>,
    ) -> Result<(), String> {
        let mut seen = std::collections::HashSet::new();
        let paths: Vec<_> = models_to_load
            .filter(|path| !self.models.contains_key(*path) && seen.insert(*path))
            .collect();
        if paths.is_empty() {
            return Ok(());
        }
        let workers = level_decode_workers();
        // Widen only the queue of already captured sources. Keep the
        // original simultaneous-file bound for live and compiler reads.
        let group_size = if paths.iter().all(|path| self.inputs.contains_key(*path)) {
            crate::engine::materials::decode_queue_size(workers)
        } else {
            workers
        };
        for group in paths.chunks(group_size) {
            crate::engine::resources::checkpoint()?;
            let inputs: Vec<_> = group.iter().map(|path| self.model_input(path)).collect();
            let mut models: std::collections::VecDeque<_> = group
                .iter()
                .zip(&inputs)
                .map(|(&path, input)| {
                    (
                        path,
                        input
                            .as_deref()
                            .map_err(Clone::clone)
                            .and_then(|bytes| Self::prepare(path, bytes)),
                    )
                })
                .collect();
            while !models.is_empty() {
                crate::engine::resources::checkpoint()?;
                let atlases = &self.atlases;
                let sources = models.iter().map(|(_, model)| {
                    model
                        .iter()
                        .flat_map(PendingModel::sources)
                        .filter(|(hash, _)| {
                            atlases
                                .get(*hash)
                                .is_none_or(|image| image.strong_count() == 0)
                        })
                });
                let (count, batch) = {
                    let _work = crate::engine::perf::workload::span("model_batch", 1);
                    decode_batch(sources, workers, Some(&mut self.image_keys))
                };
                for (path, model) in models.drain(..count) {
                    crate::engine::resources::checkpoint()?;
                    let result = model.and_then(|pending| self.finish(path, pending, &batch));
                    self.remember(path, &result);
                }
            }
        }
        crate::engine::resources::checkpoint()
    }

    fn remember(&mut self, model_path: &str, result: &Result<Arc<LoadedPropAsset>, String>) {
        if let Ok(asset) = result
            && let Some(warning) = art_budget_warning(model_path, &asset.model)
        {
            self.report_budget_warning(model_path, &warning);
        }
        // A parse interrupted after the initial checkpoint is retryable too.
        // Derived lighting owns a clone of this cache across editor requests.
        if crate::engine::progress::check_cancelled().is_ok() {
            drop(self.models.insert(model_path.to_string(), result.clone()));
        }
    }

    pub(crate) fn resolve_placement(
        &mut self,
        path: &str,
        prop: &crate::engine::level::PropDef,
    ) -> Result<Arc<LoadedPropAsset>, String> {
        use crate::engine::escalator::{Dimensions, fit_model, with_lower_well};
        let source = self.resolve(path)?;
        let Some(definition) = prop.escalator.as_ref() else {
            return Ok(source);
        };
        let key = (path.to_string(), definition.rise.to_bits());
        self.escalator_fits
            .retain(|_, entry| entry.strong_count() > 0);
        if let Some(asset) = self.escalator_fits.get(&key).and_then(Weak::upgrade) {
            return Ok(asset);
        }
        let model = if definition.custom_rise() {
            fit_model(&source.model, Dimensions::new(definition.rise)?)?
        } else {
            source.model.clone()
        };
        let asset = Arc::new(LoadedPropAsset {
            model_path: path.to_string(),
            model: with_lower_well(model)?,
        });
        drop(self.escalator_fits.insert(key, Arc::downgrade(&asset)));
        Ok(asset)
    }

    pub(in crate::engine) fn use_verified_models<'a>(
        &mut self,
        models: impl Iterator<Item = (&'a str, Arc<[u8]>)>,
    ) {
        self.inputs.clear();
        self.inputs
            .extend(models.map(|(path, bytes)| (path.to_owned(), Ok(bytes))));
    }

    pub(in crate::engine) fn clear_verified_models(&mut self) {
        self.inputs.clear();
    }

    fn model_input(&self, model_path: &str) -> ModelInput {
        self.inputs
            .get(model_path)
            .cloned()
            .unwrap_or_else(|| self.read_input(model_path))
    }

    fn prepare<'a>(model_path: &str, bytes: &'a [u8]) -> Result<PendingModel<'a>, String> {
        let _work = crate::engine::perf::workload::span("model_parse", bytes.len());
        let review = completed_model_review(model_path);
        if let Some(accepted) = review
            && crate::engine::package::hash::sha256_hex(bytes) != accepted.sha256
        {
            return Err(format!(
                "completed model {model_path} differs from its accepted export"
            ));
        }
        let parsed = review
            .and_then(|entry| entry.engine_triangle_limit)
            .map_or_else(
                || {
                    if review.is_some_and(|entry| entry.clamped_uv_overscan) {
                        crate::engine::gltf::parse_glb_with_clamped_overscan(bytes)
                    } else {
                        crate::engine::gltf::prepare_glb(bytes)
                    }
                },
                |limit| crate::engine::gltf::parse_glb_with_reviewed_triangle_budget(bytes, limit),
            );
        parsed.map_err(|error| format!("prop model {model_path} is invalid: {error}"))
    }

    fn finish(
        &mut self,
        model_path: &str,
        pending: PendingModel<'_>,
        batch: &DecodedBatch,
    ) -> Result<Arc<LoadedPropAsset>, String> {
        let _work = crate::engine::perf::workload::span("model_finish", 1);
        let mut model = pending
            .finish(&mut self.atlases, batch)
            .map_err(|error| format!("prop model {model_path} is invalid: {error}"))?;
        let review = completed_model_review(model_path);
        if let Some(accepted) = review
            && let (Some(expected_min), Some(expected_max)) =
                (accepted.bounds_min, accepted.bounds_max)
            && !model.bounds().is_some_and(|(low, high)| {
                low.iter()
                    .chain(high.iter())
                    .zip(expected_min.iter().chain(expected_max.iter()))
                    .all(|(actual, expected)| (actual - expected).abs() <= 0.000_02)
            })
        {
            return Err(format!(
                "completed model {model_path} differs from its reviewed bounds"
            ));
        }
        if model_path == feltling_carry::BASE_MODEL {
            // Preserve the reviewed capture/costume rig and append only validated clips.
            if let Some(carry_bytes) = self.motion_input(feltling_carry::CLIP_MODEL)? {
                feltling_carry::append(&mut model, &carry_bytes)?;
            }
        }
        for supplement in humanoid_motion::supplements(model_path) {
            if let Some(supplement_bytes) = self.motion_input(supplement.path)? {
                supplement.append(&mut model, &supplement_bytes)?;
            }
        }
        for supplement in humanoid_motion::optional_supplements(model_path) {
            if (self.model_identities.contains_key(supplement.path)
                || self
                    .root
                    .as_ref()
                    .is_some_and(|root| root.join(supplement.path).is_file()))
                && let Some(supplement_bytes) = self.motion_input(supplement.path)?
            {
                supplement.append(&mut model, &supplement_bytes)?;
            }
        }
        if model_path == feltling_carry::BASE_MODEL {
            feltling_carry::ensure_neutral_stand(&mut model);
        }
        for image in &mut model.textures {
            self.intern_texture(image);
        }
        Ok(Arc::new(LoadedPropAsset {
            model_path: model_path.to_string(),
            model,
        }))
    }

    fn motion_input(&self, path: &str) -> Result<Option<Arc<[u8]>>, String> {
        if let Some(reads) = crate::engine::assets::reads::current() {
            reads.capture_validation_model(path)?;
        }
        let input = self
            .inputs
            .get(path)
            .cloned()
            .unwrap_or_else(|| self.read_input(path));
        match input {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if self.model_identities.get(path).is_none_or(String::is_empty) => {
                crate::engine::logging::warn_once(format!("motion-supplement:{path}"), error);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    fn intern_texture(&mut self, image: &mut Arc<crate::engine::materials::RawImage>) {
        // Immutable Arcs returned by the atlas cache have already paid the
        // full RGBA hash. A new allocation must still prove content equality.
        let key = self.image_keys.key(image);
        if let Some(shared) = self.textures.get(&key).and_then(Weak::upgrade) {
            *image = shared;
        } else {
            drop(self.textures.insert(key, Arc::downgrade(image)));
        }
    }

    /// Material-backed door and generated batch sheets also enter the
    /// model cache. Record immutable keys before handing them to the GPU.
    pub(crate) fn prepare_image_keys<'a>(
        &mut self,
        images: impl Iterator<Item = &'a Arc<crate::engine::materials::RawImage>>,
    ) -> Result<(), String> {
        for image in images {
            crate::engine::resources::checkpoint()?;
            let _key = self.image_keys.key(image);
        }
        Ok(())
    }

    pub(crate) fn cached_image_key(
        &self,
        image: &Arc<crate::engine::materials::RawImage>,
    ) -> Option<String> {
        self.image_keys.get(image)
    }

    /// Prints a one-time developer warning for a model that fell back.
    ///
    /// Missing assets are reported through [`crate::engine::logging`], deduplicated per
    /// model path, and the message is aimed at a developer watching the
    /// terminal.
    pub fn report_failure(&mut self, model_path: &str, message: &str) {
        if self.reported_failures.iter().any(|path| path == model_path) {
            return;
        }
        self.reported_failures.push(model_path.to_string());
        crate::engine::logging::warn_once(
            format!("prop-fallback:{model_path}"),
            format!("[props] {message} - using the catalogue placeholder box"),
        );
    }

    /// Prints a one-time art-budget warning for a model that loaded anyway.
    ///
    /// This is deliberately not a failure: the renderer draws the model, and
    /// the note exists so the artist knows the shipped pack wants a lighter
    /// mesh or a smaller texture. Deduped per model like [`Self::report_failure`].
    fn report_budget_warning(&mut self, model_path: &str, message: &str) {
        if self
            .reported_budget_warnings
            .iter()
            .any(|path| path == model_path)
        {
            return;
        }
        self.reported_budget_warnings.push(model_path.to_string());
        crate::engine::logging::warn_once(
            format!("prop-budget:{model_path}"),
            format!("[props] art budget warning: {model_path} {message}; the asset still loads"),
        );
    }

    /// Decoded source models already retained by this request, including
    /// movable props and characters that are not in the static draw batches.
    pub(crate) fn resident_models(&self) -> impl Iterator<Item = &PropModel> {
        self.models
            .values()
            .filter_map(|entry| entry.as_ref().ok().map(|asset| &asset.model))
    }

    /// Observe the same installed source models used to prepare the scene.
    /// An inspector index must not extend the lifetime of an old preview.
    pub(crate) fn resident_handles(&self) -> impl Iterator<Item = (String, Weak<LoadedPropAsset>)> {
        self.models.values().filter_map(|result| {
            let asset = result.as_ref().ok()?;
            Some((asset.model_path.clone(), Arc::downgrade(asset)))
        })
    }

    pub(crate) fn resident_character_images(
        &self,
    ) -> impl Iterator<Item = &Arc<crate::engine::materials::RawImage>> {
        self.character_textures.values()
    }

    /// Cache statistics, used by the performance overlay.
    #[must_use]
    #[expect(
        clippy::iter_over_hash_type,
        reason = "only commutative saturating integer totals are computed; cache order cannot affect statistics"
    )]
    pub fn stats(&self) -> PropAssetStats {
        let mut stats = PropAssetStats::default();
        for entry in self.models.values() {
            match entry {
                Ok(asset) => {
                    stats.models_loaded = stats.models_loaded.saturating_add(1);
                    let model = &asset.model;
                    let geometry = model
                        .vertices
                        .capacity()
                        .saturating_mul(std::mem::size_of::<crate::engine::gltf::PropVertex>())
                        .saturating_add(model.indices.capacity().saturating_mul(2))
                        .saturating_add(
                            model
                                .joints
                                .capacity()
                                .saturating_mul(std::mem::size_of::<[u16; 4]>()),
                        )
                        .saturating_add(
                            model
                                .weights
                                .capacity()
                                .saturating_mul(std::mem::size_of::<[f32; 4]>()),
                        );
                    stats.geometry_and_skin_bytes =
                        stats.geometry_and_skin_bytes.saturating_add(geometry);
                    stats.triangles = stats.triangles.saturating_add(asset.model.triangles);
                }
                Err(_) => stats.models_failed = stats.models_failed.saturating_add(1),
            }
        }
        stats.encoded_input_bytes = self
            .inputs
            .values()
            .filter_map(|input| input.as_ref().ok())
            .map(|bytes| bytes.len())
            .fold(0_usize, usize::saturating_add);
        stats.texture_bytes = self
            .textures
            .values()
            .filter_map(Weak::upgrade)
            .map(|image| image.rgba.len())
            .sum();
        stats
    }
}

/// Finds the shipped asset root (`assets/`).
///
/// The single definition lives in [`crate::engine::assets`], so the catalog and the
/// model cache can never disagree about where files are stored.
#[must_use]
pub fn resolve_prop_root() -> Option<PathBuf> {
    crate::engine::assets::resolve_asset_root()
}

/// Shared catalog/model validation for rigid CPU physics and GPU presentation.
pub(crate) fn rigid_model_bounds(
    assets: &mut PropAssets,
    catalog: &crate::engine::assets::AssetCatalog,
    id: &str,
) -> Result<([f32; 3], [f32; 3]), String> {
    let entry = catalog
        .get(id)
        .ok_or_else(|| format!("Unknown catalog ID `{id}`."))?;
    if !entry.is_placeable() {
        return Err(format!("`{id}` is not a placeable prop."));
    }
    let path = entry
        .model
        .as_deref()
        .ok_or_else(|| format!("`{id}` has no runtime model."))?;
    let asset = assets.resolve(path)?;
    rigid_asset_bounds(&asset)
}

pub(crate) fn rigid_asset_bounds(asset: &LoadedPropAsset) -> Result<([f32; 3], [f32; 3]), String> {
    if asset.model.is_animatable() || !asset.model.morph_targets.is_empty() {
        return Err("Rigid items and /give previews need a model without skin, animation clips or morph targets; animated models require an entity template.".to_string());
    }
    let bounds = asset
        .model
        .bounds()
        .ok_or_else(|| "Model has no usable bounds.".to_string())?;
    let [x0, y0, z0] = bounds.0;
    let [x1, y1, z1] = bounds.1;
    let extent = glam::Vec3::new(x1 - x0, y1 - y0, z1 - z0);
    if !extent.is_finite() || extent.min_element() <= 0.0 || extent.max_element() > 100.0 {
        return Err(
            "Rigid props must have positive finite bounds no larger than 100 m per axis."
                .to_string(),
        );
    }
    Ok(bounds)
}
