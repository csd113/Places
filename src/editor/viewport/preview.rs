//! A single coalesced CPU preparation worker; GPU upload stays on the UI thread.

pub(in crate::editor) mod audit;
mod lighting;
pub(super) use lighting::Stamp;
mod progress;
mod reuse;
mod timing;
pub(in crate::editor) use progress::Progress;

use std::sync::{Arc, mpsc};
use std::thread::{self, JoinHandle};

use super::picking::{PickObject, objects};
use crate::engine::level::LevelDef;
use crate::engine::loader::{LevelEntry, LevelSourceType, LoadedLevel, PropCatalog};
use crate::engine::materials::{TextureCache, resolve_materials};
use crate::engine::props::PropAssets;
use crate::engine::render::{CharacterScene, LevelBuild};
use crate::engine::resources::DecodeBudget;

pub(super) struct PreparedPreview {
    pub test: Option<crate::editor::playtest::prepare::PreparedTest>,
    pub geometry: crate::engine::render::PreparedGeometry,
    pub loaded: LoadedLevel,
    pub metrics: serde_json::Value,
    pub caustics: Option<crate::engine::render::PreparedCaustics>,
    pub build: Arc<LevelBuild>,
    pub assets: PropAssets,
    pub float_count: usize,
    pub objects: Vec<PickObject>,
    pub characters: CharacterScene,
}

#[derive(Clone, Copy)]
pub(super) enum Preview {
    Edit {
        environment: bool,
        kind: super::EditorPreview,
    },
    Test,
}

pub(super) enum Update {
    Scene {
        preview: Box<PreparedPreview>,
        stamp: Option<Stamp>,
    },
    Lighting {
        level: Box<LevelDef>,
        stamp: Stamp,
        metrics: serde_json::Value,
    },
}

impl Update {
    fn metrics(&mut self) -> &mut serde_json::Value {
        match self {
            Self::Scene { preview, stamp: _ } => &mut preview.metrics,
            Self::Lighting {
                level: _,
                stamp: _,
                metrics,
            } => metrics,
        }
    }
}

struct Request {
    generation: u64,
    level: LevelDef,
    preview: Preview,
    installed: Option<Stamp>,
    progress: Arc<Progress>,
    budget: Arc<DecodeBudget>,
    queued: std::time::Instant,
}

struct Response {
    generation: u64,
    result: Result<Update, String>,
    finished: std::time::Instant,
}

pub(super) struct PreviewWorker {
    request: mpsc::Sender<Option<Request>>,
    response: mpsc::Receiver<Response>,
    thread: Option<JoinHandle<()>>,
    generation: u64,
    accepted_responses: usize,
    stale_responses: usize,
    pending: Option<Request>,
    pub progress: Arc<Progress>,
    budget: Option<Arc<DecodeBudget>>,
    active: Option<u64>,
    error: Option<String>,
}

impl PreviewWorker {
    pub fn new() -> Result<Self, String> {
        let (request_tx, request_rx) = mpsc::channel::<Option<Request>>();
        let (response_tx, response_rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("places-editor-preview".to_string())
            .spawn(move || {
                let catalog = PropCatalog::load_default();
                let mut assets = PropAssets::load_default();
                let mut textures = TextureCache::default();
                let mut reuse = reuse::Reuse::default();
                while let Ok(Some(request)) = request_rx.recv() {
                    let subscription = if matches!(request.preview, Preview::Test) {
                        let reporter: Arc<dyn crate::engine::progress::Reporter> =
                            request.progress.clone();
                        crate::engine::progress::subscribe(reporter).map(Some)
                    } else {
                        Ok(None)
                    };
                    let _decode_scope =
                        crate::engine::resources::enter(Some(Arc::clone(&request.budget)));
                    let queue_wait_ms = request.queued.elapsed().as_secs_f64() * 1_000.0_f64;
                    let generation = request.generation;
                    let mut result = match subscription.as_ref() {
                        Ok(_) => prepare_update(
                            request,
                            &catalog,
                            &mut assets,
                            &mut textures,
                            &mut reuse,
                        ),
                        Err(error) => Err(format!("Cannot start Test Map feedback: {error}")),
                    };
                    if let Ok(preview) = &mut result
                        && let Some(metrics) = preview.metrics().as_object_mut()
                    {
                        drop(metrics.insert(
                            "worker_queue_wait_ms".into(),
                            serde_json::json!(queue_wait_ms),
                        ));
                    }
                    if response_tx
                        .send(Response {
                            generation,
                            result,
                            finished: std::time::Instant::now(),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|error| format!("Cannot start scene preview worker: {error}"))?;
        Ok(Self {
            request: request_tx,
            response: response_rx,
            thread: Some(handle),
            generation: 0,
            accepted_responses: 0,
            stale_responses: 0,
            pending: None,
            progress: Arc::new(Progress::default()),
            budget: None,
            active: None,
            error: None,
        })
    }

    pub fn request(&mut self, level: LevelDef, preview: Preview, installed: Option<Stamp>) {
        if let Some(budget) = self.budget.take() {
            budget
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let budget = DecodeBudget::new(Arc::default());
        self.generation = self.generation.wrapping_add(1);
        self.progress = Arc::new(Progress::new(Arc::clone(&budget.cancelled)));
        self.budget = Some(Arc::clone(&budget));
        self.pending = Some(Request {
            generation: self.generation,
            level,
            preview,
            installed,
            progress: Arc::clone(&self.progress),
            budget,
            queued: std::time::Instant::now(),
        });
        self.error = None;
    }

    pub fn poll(&mut self, accept: bool) -> Option<Update> {
        let mut ready = None;
        // Dispatch CPU preparation while immutable GPU pipelines compile. Keep
        // the sole response in this existing channel until installation is safe.
        if accept {
            match self.response.try_recv() {
                Ok(response) => {
                    self.active = None;
                    if response.generation == self.generation {
                        self.budget = None;
                        match response.result {
                            Ok(mut preview) => {
                                self.accepted_responses = self.accepted_responses.saturating_add(1);
                                if let Some(metrics) = preview.metrics().as_object_mut() {
                                    drop(metrics.insert(
                                        "generation".into(),
                                        serde_json::json!(response.generation),
                                    ));
                                    drop(metrics.insert(
                                        "ui_response_wait_ms".into(),
                                        serde_json::json!(
                                            response.finished.elapsed().as_secs_f64() * 1_000.0_f64
                                        ),
                                    ));
                                }
                                ready = Some(preview);
                            }
                            Err(error) => self.error = Some(error),
                        }
                    } else {
                        self.stale_responses = self.stale_responses.saturating_add(1);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.active = None;
                    self.pending = None;
                    self.error = Some("Scene preview worker stopped".to_string());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        self.dispatch_pending();
        ready
    }

    /// Start the existing bounded CPU request before entering driver work.
    pub fn dispatch_pending(&mut self) {
        if self.active.is_none()
            && let Some(pending) = self.pending.take()
        {
            if self.request.send(Some(pending)).is_ok() {
                self.active = Some(self.generation);
            } else {
                self.error = Some("Scene preview worker stopped".to_string());
            }
        }
    }

    pub(super) fn resource_snapshot(&self) -> serde_json::Value {
        serde_json::json!({"generation":self.generation,"active":self.active.is_some(),"active_generation":self.active,"pending":self.pending.is_some(),"accepted_responses":self.accepted_responses,"stale_responses":self.stale_responses,"policy":"one active worker plus one supersedable pending request; obsolete generations rejected"})
    }

    pub fn cancel(&mut self) {
        self.pending = None;
        self.error = None;
        if let Some(budget) = self.budget.take() {
            self.generation = self.generation.wrapping_add(1);
            budget
                .cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    pub const fn is_preparing(&self) -> bool {
        self.active.is_some() || self.pending.is_some()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

impl Drop for PreviewWorker {
    fn drop(&mut self) {
        self.cancel();
        // At most one CPU request is active. No GPU work or child process is
        // owned by this worker; joining releases its decoded asset cache.
        // A disconnected receiver can still have a worker unwinding its
        // decoder scopes. Always join before releasing the owning viewport.
        let _stopped = self.request.send(None);
        if let Some(handle) = self.thread.take()
            && handle.join().is_err()
        {
            crate::engine::logging::warn_once(
                "editor-preview-worker",
                "Scene preview worker stopped unexpectedly",
            );
        }
    }
}

fn prepare_update(
    request: Request,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    textures: &mut TextureCache,
    reuse: &mut reuse::Reuse,
) -> Result<Update, String> {
    let started = std::time::Instant::now();
    crate::engine::resources::checkpoint()?;
    let mut level = request.level;
    reuse.test.retain_for(&level.id);
    let stamp = if let Preview::Edit { environment, kind } = request.preview {
        let stamp = Stamp::new(&level, environment, kind)?;
        crate::engine::resources::checkpoint()?;
        if request.installed.is_some_and(|old| stamp.can_relight(old)) {
            configure_editor(&mut level);
            prepare_source(&mut level, environment, catalog);
            crate::engine::resources::checkpoint()?;
            return Ok(Update::Lighting {
                level: Box::new(level),
                stamp,
                metrics: serde_json::json!({
                    "lighting_only":true, "reused_build":true, "reused_props":true,
                    "geometry_ms":0.0_f64,"upload_handler_samples":0_u32,
                    "cpu_prepare_ms":started.elapsed().as_secs_f64()*1000.0_f64
                }),
            });
        }
        Some(stamp)
    } else {
        None
    };
    let preview = prepare(level, request.preview, catalog, assets, textures, reuse)?;
    crate::engine::resources::checkpoint()?;
    Ok(Update::Scene {
        preview: Box::new(preview),
        stamp,
    })
}

fn prepare_test(
    level: LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    textures: &mut TextureCache,
    reuse: &mut reuse::Reuse,
) -> Result<PreparedPreview, String> {
    let started = std::time::Instant::now();
    crate::engine::progress::stage("Checking gameplay and scripts");
    crate::editor::playtest::prepare::validate(&level, catalog.assets())?;
    crate::engine::progress::stage("Preparing scene geometry");
    let mut preview = prepare_scene(level, Preview::Test, catalog, assets, textures, reuse)?;
    crate::engine::game_mode::validate_hunt_seats(
        &preview.loaded.level,
        preview.characters.characters().len(),
    )?;
    crate::game::zombie_horde::validate_character_capacity(
        &preview.loaded.level,
        preview.characters.characters().len(),
    )?;
    preview.test = Some(crate::editor::playtest::prepare::PreparedTest::prepare(
        &preview.loaded,
        &mut preview.assets,
        &mut reuse.test,
    )?);
    if let Some(metrics) = preview.metrics.as_object_mut() {
        drop(metrics.insert("quick_test".into(), serde_json::json!(true)));
        drop(metrics.insert(
            "quick_prepare_ms".into(),
            serde_json::json!(started.elapsed().as_secs_f64() * 1_000.0_f64),
        ));
    }
    Ok(preview)
}

fn prepare(
    mut level: LevelDef,
    preview: Preview,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    textures: &mut TextureCache,
    reuse: &mut reuse::Reuse,
) -> Result<PreparedPreview, String> {
    if matches!(preview, Preview::Test) {
        return prepare_test(level, catalog, assets, textures, reuse);
    }
    configure_editor(&mut level);
    prepare_scene(level, preview, catalog, assets, textures, reuse)
}

fn configure_editor(level: &mut LevelDef) {
    // The edit viewport has no item simulation. Draw movable props at their
    // authored pose in this private snapshot, including their shadow geometry.
    level.tools.pistol = false;
    // An edit snapshot contains only visible points. The simulation can
    // override their templates, so Test Map keeps the complete source list.
    let visible: std::collections::BTreeSet<_> = level
        .spawn_points
        .iter()
        .map(|point| point.template.as_str())
        .collect();
    level
        .spawn_templates
        .retain(|template| visible.contains(template.id.as_str()));
    for prop in &mut level.props {
        if prop.is_physics_movable() {
            prop.physics = None;
            prop.solid = false;
        }
    }
}

fn prepare_source(level: &mut LevelDef, environment: bool, catalog: &PropCatalog) {
    // Preview the same derived trim and aligned fixtures as compilation while
    // keeping the authoritative document untouched.
    crate::map_compiler::prepare_level(level, catalog.assets(), None);
    // Atmosphere is presentation policy rather than editable geometry. Keep the
    // inspection view clear without writing any of these changes to the file.
    if !environment {
        // Inspection keeps hidden actors authorable. Only this private preview
        // copy changes; Environment preview and Play retain runtime visibility.
        for prop in &mut level.props {
            prop.shadow_only = false;
        }
        level.environment = None;
        level.sky = None;
        level.weather = None;
        level.weather_alternate = None;
        level.weather_cycle = None;
        level.fog_regions.clear();
        level.ground_fog.clear();
    }
}

// Template-only models have no static placement to load their clips and
// nodes. Reuse the same deduplicating, budgeted GLB batches as the world.
fn prepare_template_models(
    level: &LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
) -> Result<(), String> {
    assets.prepare_textures(level.spawn_templates.iter().filter_map(|template| {
        catalog
            .assets()
            .placeable(&template.model)?
            .model
            .as_deref()
    }))
}

// Static geometry skips these models. Warm the same cache as the player's
// dynamic scene on this cancellable worker, including for tests without picks.
fn prepare_floating_models(
    level: &LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
) -> Result<usize, String> {
    let mut count = 0_usize;
    for prop in level.props.iter().filter(|prop| prop.float.is_some()) {
        let path = catalog
            .get(&prop.model)
            .model
            .filter(|path| !path.is_empty())
            .ok_or_else(|| format!("No installed model for floating prop {}", prop.model))?;
        let _asset = assets.resolve(&path)?;
        count = count.saturating_add(1);
    }
    Ok(count)
}

fn preview_entry(level: &LevelDef) -> LevelEntry {
    LevelEntry {
        id: level.id.clone(),
        name: level.name.clone(),
        retained_file: None,
        author: level.author.clone(),
        source_type: LevelSourceType::Installed,
        path: std::path::PathBuf::new(),
    }
}

fn prepare_scene(
    mut level: LevelDef,
    preview: Preview,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    textures: &mut TextureCache,
    reuse: &mut reuse::Reuse,
) -> Result<PreparedPreview, String> {
    let started = std::time::Instant::now();
    let cpu_started = timing::cpu_ms();
    let root = crate::engine::assets::resolve_asset_root()
        .ok_or_else(|| "Cannot locate built-in assets for the scene preview".to_string())?;
    match preview {
        Preview::Edit {
            environment,
            kind: _,
        } => prepare_source(&mut level, environment, catalog),
        Preview::Test => {
            prepare_source(&mut level, true, catalog);
            level.check_prepared_decals()?;
        }
    }
    let source_ms = started.elapsed().as_secs_f64() * 1_000.0_f64;
    let materials_started = std::time::Instant::now();
    textures.begin_level();
    let input_key = prepare_assets(&level, catalog, &root, assets, reuse)?;
    let float_count = prepare_floating_models(&level, catalog, assets)?;
    let materials = resolve_materials(&level, catalog.assets(), None, Some(&root), textures)?;
    let light_sheets = crate::engine::loader::resolve_fixture_sheets(
        &level,
        catalog.assets(),
        None,
        textures,
        &materials,
    )?;
    crate::engine::resources::checkpoint()?;
    let materials_ms = materials_started.elapsed().as_secs_f64() * 1_000.0_f64;
    let (build, reused_build, reused_props) =
        reuse.build(&level, catalog, assets, &materials, &input_key)?;
    crate::engine::resources::checkpoint()?;
    let caustics_started = std::time::Instant::now();
    let caustics = crate::engine::render::PreparedCaustics::prepare(&level);
    let caustics_ms = caustics_started.elapsed().as_secs_f64() * 1_000.0_f64;
    let template_started = std::time::Instant::now();
    match preview {
        Preview::Edit {
            environment: _,
            kind: _,
        } => prepare_template_models(&level, catalog, assets)?,
        Preview::Test => assets.prepare_spawn_templates(&level, catalog.assets(), |_| None)?,
    }
    let template_ms = template_started.elapsed().as_secs_f64() * 1_000.0_f64;
    let picking_started = std::time::Instant::now();
    let object_bounds = match preview {
        Preview::Edit {
            environment: _,
            kind: _,
        } => objects(&level, catalog, assets, &build.placement),
        Preview::Test => Vec::new(),
    };
    let picking_ms = picking_started.elapsed().as_secs_f64() * 1_000.0_f64;
    crate::engine::resources::checkpoint()?;
    let characters_started = std::time::Instant::now();
    let characters = CharacterScene::spawn_characters(&level, catalog, assets);
    let characters_ms = characters_started.elapsed().as_secs_f64() * 1_000.0_f64;
    let entry = preview_entry(&level);
    let prop_hunt = if matches!(preview, Preview::Test) {
        crate::engine::game_mode::validate_playable(&level)?;
        crate::engine::prop_hunt::Forms::load(&level, catalog, assets, &materials)?
    } else {
        None
    };
    let loaded = LoadedLevel {
        prop_hunt,
        project_id: None,
        project_map_name: None,
        package_identity: None,
        catalog: Arc::new(catalog.clone()),
        level,
        materials,
        light_sheets,
        entry,
    };
    textures.begin_level();
    crate::engine::resources::checkpoint()?;
    let geometry_started = std::time::Instant::now();
    let geometry = crate::engine::render::PreparedGeometry::new(&loaded, &build, true, assets)?;
    let geometry_ms = geometry_started.elapsed().as_secs_f64() * 1_000.0_f64;
    let stats = assets.stats();
    #[cfg(feature = "visual-diagnostics")]
    let cache_metrics = textures.diagnostic_retention();
    #[cfg(not(feature = "visual-diagnostics"))]
    let cache_metrics = serde_json::Value::Null;
    let metrics = serde_json::json!({"worker_thread_cpu_ms":cpu_started.zip(timing::cpu_ms()).map(|(begin,end)|end-begin),"cpu_prepare_ms":started.elapsed().as_secs_f64()*1_000.0_f64,"retained_build_bytes":build.retained_bytes(),"reused_build":reused_build,"reused_props":reused_props,"incremental":reuse.metrics,"source_ms":source_ms,"materials_ms":materials_ms,"props_ms":if reused_build {0.0_f64} else {build.timings.props_millis},"surfaces_ms":if reused_build {0.0_f64} else {build.timings.surfaces_millis},"template_models_ms":template_ms,"picking_ms":picking_ms,"characters_ms":characters_ms,"geometry_ms":geometry_ms,"caustics_prepare_ms":caustics_ms,"cached_models":stats.models_loaded,"model_geometry_and_skin_bytes":stats.geometry_and_skin_bytes,"model_encoded_input_bytes":stats.encoded_input_bytes,"source_image_cache":cache_metrics,"model_texture_bytes":stats.texture_bytes,"cached_images":textures.len(),"image_decodes":textures.decoded_count()});
    Ok(PreparedPreview {
        test: None,
        geometry,
        metrics,
        caustics,
        loaded,
        build,
        assets: assets.clone(),
        float_count,
        objects: object_bounds,
        characters,
    })
}

fn prepare_assets(
    level: &LevelDef,
    catalog: &PropCatalog,
    root: &std::path::Path,
    assets: &mut PropAssets,
    reuse: &mut reuse::Reuse,
) -> Result<String, String> {
    use crate::engine::package::{DependencyKind, PackageDependency, dependencies};
    let crate::map_compiler::SceneAssets {
        models: paths,
        appearances,
    } = crate::map_compiler::scene_assets(level, catalog);
    let models = paths
        .iter()
        .map(|path| (path.as_str(), DependencyKind::Model));
    let textures = appearances.iter().filter_map(|id| {
        catalog
            .assets()
            .texture_path(id)
            .map(|path| (path, DependencyKind::Texture))
    });
    let mut dependencies = Vec::with_capacity(paths.len().saturating_add(appearances.len()));
    for (path, kind) in models.chain(textures) {
        crate::engine::resources::checkpoint()?;
        // Preview supports missing models and images. Use the same bounded
        // logical bytes as Play, including a packed asset's referenced parts.
        let (bytes, sha256) = dependencies::identity(root, path, kind).unwrap_or_default();
        crate::engine::resources::checkpoint()?;
        dependencies.push(PackageDependency {
            path: path.to_owned(),
            kind,
            bytes,
            sha256,
        });
    }
    let inputs = crate::engine::package::hash::sha256_hex(
        &crate::engine::canonical_json::canonical_json_bytes(&dependencies)?,
    );
    if reuse.inputs != inputs {
        assets.synchronize_dependencies(&dependencies);
        // The next request may arrive before materials or geometry finish.
        // This identity tracks the model cache independently of publication.
        reuse.inputs.clone_from(&inputs);
    }
    assets.retain_preview_models(&paths, &appearances);
    Ok(inputs)
}

/// Explicit CPU probe; never runs in the editor loop or automatic tests.
pub(in crate::editor) fn profile(level: &LevelDef) -> Result<Vec<serde_json::Value>, String> {
    use serde_json::json;
    use sha2::{Digest as _, Sha256};
    use std::time::Instant;
    let catalog_props = PropCatalog::load_default();
    let mut assets = PropAssets::load_default();
    let mut textures = TextureCache::default();
    let mut previews = Vec::new();
    let mut reuse = reuse::Reuse::default();
    for environment in [false, false, true] {
        let started = Instant::now();
        let preview = prepare(
            level.clone(),
            Preview::Edit {
                environment,
                kind: super::EditorPreview::Document,
            },
            &catalog_props,
            &mut assets,
            &mut textures,
            &mut reuse,
        )?;
        let ms = started.elapsed().as_secs_f64() * 1_000.0_f64;
        let mut mesh = Sha256::new();
        for range in &preview.build.mesh.ranges {
            mesh.update(format!("{:?}", range.vertices).as_bytes());
            mesh.update(bytemuck::cast_slice(&range.indices));
        }
        previews.push(json!({"environment":environment,"ms":ms,"metrics":preview.metrics,"mesh_sha256":crate::engine::package::hash::digest_hex(&mesh.finalize()),"objects":preview.objects.len()}));
    }
    Ok(previews)
}
