//! Native device and surface lifecycle, transactional installation and frame encoding.
//!
//! The backend keeps the displayed scene alive while preparing a replacement.
//! Installation admits geometry and lighting together, then publishes the
//! complete candidate. Each frame synchronizes moving geometry, sources and
//! cached visibility before direct, diffuse, reflection and presentation work.
//! Device loss, resize and scene teardown share the same resource owners.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[path = "menu.rs"]
mod menu;

#[path = "scene_lighting.rs"]
mod scene_lighting;

#[path = "startup.rs"]
mod startup;

#[path = "tool_view.rs"]
mod tool_view;

use sdl3::video::Window;

use super::character::{CharacterUploadContext, WgpuCharacters};
use super::decals::{DecalPipeline, WgpuDecals};
use super::dynamic::{DynamicUploadContext, GeometryUpload, WgpuDynamic};
use super::effects::{EffectsPipeline, WgpuEffects};
use super::environment::{EnvironmentBindings, fallback_planar, fallback_probe};
use super::gpu_timing::{self, GpuTimer};
use super::lighting::receiver_history;
use super::material::{WorldMaterialInputs, WorldMaterials, material_bind_group_layout};
use super::pool_visibility;
use super::postprocess::{EMISSIVE_FORMAT, PRESENTED_FORMAT, PostProcess, SCENE_FORMAT};
use super::props::{PropUpload, WgpuProps};
use super::readback::{poll_upload, read_back_rgba};
use super::reflections::{
    CaptureFrame, ProbeCube, ReflectionTargets, planar_size_for, planar_view_projection,
    probe_face_view_projection,
};
use super::sky::{SkyPipeline, WgpuSky};
use super::surface::{
    self, CLEAR_COLOR, CLEAR_COLOR_SRGB, DEPTH_FORMAT, SurfaceRecovery, SurfaceStatus,
    present_mode_label,
};
use super::texture::{TextureCache, TextureFiltering};
use super::ui::UiRenderer;
use super::world::{
    BeamUniform, EnvironmentUniform, PreparedTransparency, WgpuWorldGeometry, WorldDrawTotals,
    WorldPipeline, WorldTextures, environment_bind_group_layout, prepare_world_frame,
};
use crate::engine::lighting::flashlight::{
    Flashlight, PosedBlocker, PosedVisibilityCache, camera_attached_light,
};
use crate::engine::lighting::reflections::refresh::PoolCapture;
use crate::engine::lighting::transport::TransportScene;
use crate::engine::loader::LoadedLevel;
use crate::engine::logging;
use crate::engine::quality::{
    AntiAliasing, GraphicsSpec, QualityLevel, ReflectionQuality, RenderScale, TextureClass,
    TextureQuality,
};
use crate::engine::render::RenderCamera;
use crate::engine::render::common::SurfaceKind;
use crate::engine::render::common::Vertex;
use crate::engine::render::common::animation::{AnimationEffect, EmissionAnimation};
use crate::engine::render::common::atmosphere::LevelFog;
use crate::engine::render::common::character::{CharacterScene, EntityFrame};
use crate::engine::render::common::dynamic::{
    DynamicId, DynamicObject, DynamicScene, DynamicUpdate, SpawnOrientation,
};
use crate::engine::render::common::dynamic_visibility::DynamicVisibility;
use crate::engine::render::common::effects::EffectScene;
use crate::engine::render::common::level_build::{GraphicsTransition, LevelBuild};
use crate::engine::render::common::materials::MaterialRenderState;
use crate::engine::render::common::postprocess::PostSettings;
use crate::engine::render::common::reflections::{Reflections, nearest_visible_reflection_plane};
use crate::engine::render::common::stats::{GpuTiming, LevelBuildStats, RenderStats};
use crate::engine::render::common::view::DrawableSize;
use crate::engine::scene::{LocomotionSnapshot, PlayerWave};

/// Static transport and synchronized movable geometry for one synchronous
/// group of rays. No readiness flag outlives the exclusive renderer borrow.
struct WorldVisibilityBatch<'a> {
    transport: Option<&'a TransportScene>,
    dynamic: &'a DynamicScene,
    visibility: &'a mut DynamicVisibility,
    error: &'a mut Option<String>,
    ready: Option<bool>,
}

impl<'a> WorldVisibilityBatch<'a> {
    fn split(
        renderer: &'a mut WgpuRenderer,
    ) -> (
        Self,
        &'a mut Option<Flashlight>,
        &'a CharacterScene,
        &'a mut PosedVisibilityCache,
    ) {
        (
            Self {
                transport: renderer.world_surfaces.as_deref(),
                dynamic: &renderer.dynamic,
                visibility: &mut renderer.gameplay_visibility,
                error: &mut renderer.dynamic_visibility_error,
                ready: None,
            },
            &mut renderer.flashlight,
            &renderer.characters,
            &mut renderer.flashlight_characters,
        )
    }

    fn new(renderer: &'a mut WgpuRenderer) -> Self {
        Self::split(renderer).0
    }

    fn prepare(&mut self) -> bool {
        // Only use geometry from the committed world. Missing visibility is closed.
        if self.transport.is_none() {
            return false;
        }
        *self.error = self.visibility.sync(self.dynamic).err();
        self.error.is_none()
    }

    fn transmittance(&mut self, from: [f32; 3], to: [f32; 3], excluded: Option<DynamicId>) -> f32 {
        if !from.iter().chain(&to).all(|value| value.is_finite()) {
            return 0.0;
        }
        let ready = self.ready.unwrap_or_else(|| {
            let ready = self.prepare();
            self.ready = Some(ready);
            ready
        });
        if !ready {
            return 0.0;
        }
        self.transport.map_or(0.0, |transport| {
            transport.transmittance(from, to) * self.visibility.transmittance(from, to, excluded)
        })
    }
}

/// Three warm steady frames only; the explicit diagnostic is excluded from timing.
fn cpu_trace_start(seconds: f32) -> Option<std::time::Instant> {
    static WINDOW: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    let window = WINDOW.get_or_init(|| {
        (std::env::var_os("PLACES_BENCH").is_some()
            && std::env::var_os("PLACES_BENCH_CPU_TRACE").is_some())
        .then(|| {
            std::env::var("PLACES_BENCH_CPU_TRACE_START_SECONDS")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && (0.0..=60.0).contains(value))
                .unwrap_or(3.0)
        })
    });
    window
        .filter(|start| (*start..*start + 0.05).contains(&seconds))
        .map(|_| std::time::Instant::now())
}

fn cpu_trace_finish(stage: &str, started: Option<std::time::Instant>) {
    if let Some(begin) = started {
        logging::info(format!(
            "[cpu-stage] {stage} {:.6} ms",
            begin.elapsed().as_secs_f64() * 1_000.0_f64
        ));
    }
}

fn render_trace_start(seconds: f32) -> Option<std::time::Instant> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_RENDER_TRACE").as_deref() == Ok("1")
    });
    (*enabled && seconds >= 3.0).then(std::time::Instant::now)
}

/// Bounded slow-frame evidence; opt-in runs are never authoritative timings.
fn render_trace_finish(
    stamps: [Option<std::time::Instant>; 6],
    acquire: Option<std::time::Duration>,
    local_atlas: bool,
    planar_extent: Option<DrawableSize>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static REPORTS: AtomicUsize = AtomicUsize::new(0);
    let [
        Some(start),
        Some(polled),
        Some(prepared),
        Some(encoding),
        Some(encoded),
        Some(submitted),
    ] = stamps
    else {
        return;
    };
    let total = start.elapsed().as_secs_f64() * 1_000.0_f64;
    if (total >= 4.0_f64 || REPORTS.load(Ordering::Relaxed) < 3)
        && REPORTS.fetch_add(1, Ordering::Relaxed) < 96
    {
        let ms = |end: std::time::Instant, begin| {
            end.saturating_duration_since(begin).as_secs_f64() * 1_000.0_f64
        };
        logging::info(format!(
            "[render-cpu] total_ms={total:.6} poll_setup_ms={:.6} prepare_ms={:.6} acquire_ms={:.6} encode_ms={:.6} submit_ms={:.6} local_atlas={local_atlas} planar_receivers={planar_extent:?}",
            ms(polled, start),
            ms(prepared, polled),
            acquire.unwrap_or_default().as_secs_f64() * 1_000.0_f64,
            ms(encoded, encoding),
            ms(submitted, encoded),
        ));
    }
}

fn presentation_only_benchmark() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_NORENDER").as_deref() == Ok("1")
    })
}

/// Explicit swap-stage diagnosis; bounded logs are never timing acceptance.
fn present_trace_finish(
    start_stamp: Option<std::time::Instant>,
    present_stamp: Option<std::time::Instant>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static REPORTS: AtomicUsize = AtomicUsize::new(0);
    let (Some(frame_started), Some(frame_presented)) = (start_stamp, present_stamp) else {
        return;
    };
    let completed = std::time::Instant::now();
    let ms = |end: std::time::Instant, begin| {
        end.saturating_duration_since(begin).as_secs_f64() * 1_000.0_f64
    };
    let total = ms(completed, frame_started);
    if (total >= 2.0_f64 || REPORTS.load(Ordering::Relaxed) < 3)
        && REPORTS.fetch_add(1, Ordering::Relaxed) < 96
    {
        logging::info(format!(
            "[present-cpu] total_ms={total:.6} present_ms={:.6} poll_ms={:.6}",
            ms(frame_presented, frame_started),
            ms(completed, frame_presented),
        ));
    }
}

/// Fixed scalar storage for explicit native resource-lifetime diagnostics.
/// Peaks describe sampled observations, including staged old/new worlds; they
/// do not claim to measure an unsampled driver allocation high-water mark.
#[cfg(feature = "visual-diagnostics")]
struct GpuResourceTrace {
    frame: u64,
    peak: [isize; 16],
}

#[cfg(feature = "visual-diagnostics")]
impl GpuResourceTrace {
    fn requested() -> Option<Self> {
        std::env::var("PLACES_GPU_RESOURCE_TRACE")
            .is_ok_and(|value| value.trim() == "1")
            .then_some(Self {
                frame: 0,
                peak: [0; 16],
            })
    }
}

/// Where one installed door stands: its hinge and closed-leaf yaw.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DoorPlacement {
    /// World position of the leaf's bottom hinge edge.
    hinge: [f32; 3],
    /// Yaw of the closed leaf, in degrees.
    yaw_degrees: f32,
}

/// One switchable fixture's runtime bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SwitchableLight {
    enabled: bool,
    /// The material slot of its luminous face, for the on/off emission write.
    material_slot: Option<usize>,
}

/// The dynamic object handles one door draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DoorDraw {
    /// The static frame's object, spawned once per install.
    frame: Option<DynamicId>,
    /// The moving leaf's object, transformed every frame.
    leaf: Option<DynamicId>,
    leaf_hidden: bool,
}

/// The size-dependent depth attachment for the current drawable.
///
/// The texture is kept alongside its view: the view borrows GPU state, and
/// keeping the pair together makes the "recreated with the surface" ownership
/// obvious.
struct DepthTarget {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// The colour format a `PLACES_CAPTURE` read-back renders into.
///
/// The capture target must be the format the world pipelines were built for,
/// which is the configured surface format. RGBA byte order is restored on the
/// CPU after mapping, so a `Bgra8UnormSrgb` surface still produces the
/// capture contract's RGBA byte order.
const fn capture_format(surface_format: wgpu::TextureFormat) -> wgpu::TextureFormat {
    surface_format
}

/// Query the selected device without guessing from its model, process RSS
/// or installed system memory.
#[cfg(target_os = "macos")]
fn working_set_recommendation(adapter: &wgpu::Adapter) -> Option<u64> {
    use objc2_metal::MTLDevice;
    // SAFETY: Read one immutable property through the borrowed adapter
    // guard. No handle escapes and no HAL resource is mutated or destroyed.
    let metal = unsafe { adapter.as_hal::<wgpu::hal::api::Metal>() }?;
    Some(metal.raw_device().recommendedMaxWorkingSetSize())
}

/// Other native backends have no portable working-set hint.
#[cfg(not(target_os = "macos"))]
const fn working_set_recommendation(_: &wgpu::Adapter) -> Option<u64> {
    None
}

/// Five bind groups cover the complete world. A sixth enables instancing.
/// Check the actual negotiated texture, buffer, sampler and dispatch limits
/// before requesting a device, including the lower group-count path.
pub(super) fn world_device_limits(
    available: &wgpu::Limits,
    budget: u64,
) -> Result<wgpu::Limits, String> {
    logging::info(format_args!("[wgpu] adapter limits {available:?}"));
    let requested = if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
        && std::env::var("PLACES_BENCH_MAX_BIND_GROUPS").as_deref() == Ok("5")
    {
        5
    } else {
        6
    };
    // A fixed world can exceed WebGPU's default 128 MiB binding. The
    // geometry and its upload share the configured overlap budget.
    let storage = available
        .max_storage_buffer_binding_size
        .min(available.max_buffer_size)
        .min((budget / 2).max(wgpu::Limits::default().max_storage_buffer_binding_size));
    let required = wgpu::Limits {
        max_bind_groups: available.max_bind_groups.clamp(5, requested),
        // Larger shadow pools are optional. Use the adapter's actual layer
        // limit when admitting lighting instead of the portable minimum.
        max_texture_array_layers: available.max_texture_array_layers,
        max_texture_dimension_2d: available.max_texture_dimension_2d,
        max_buffer_size: storage.max(wgpu::Limits::default().max_buffer_size),
        max_storage_buffer_binding_size: storage,
        max_storage_buffers_per_shader_stage: 10,
        max_storage_buffers_in_fragment_stage: 10,
        max_sampled_textures_per_shader_stage: 18,
        ..wgpu::Limits::default()
    };
    let mut error = None;
    required.check_limits_with_fail_fn(available, true, |name, need, supported| {
        error = Some(format!(
            "World rendering requires {name}={need}, adapter supports {supported}"
        ));
    });
    error.map_or(Ok(required), Err)
}

/// Physical pixels must fit every size-dependent GPU attachment. Empty windows
/// remain a normal minimized state; failure stops before any allocation.
fn validate_drawable(size: DrawableSize, maximum: u32) -> Result<(), String> {
    if size.is_empty() || (size.width <= maximum && size.height <= maximum) {
        return Ok(());
    }
    Err(format!(
        "The window drawable is {}x{} pixels; this GPU device supports at most {maximum} pixels per edge. Choose a smaller window resolution and restart Places.",
        size.width, size.height
    ))
}

// Retain the existing per-world allowance for reflection/raster resources,
// dynamic geometry, fallback resources and native allocation overhead. Sky
// and decal sheets are accounted separately when their data is available.
const MAP_GPU_WORLD_RESERVE: u64 = 128 * 1024 * 1024;
// A named partition of the existing dynamic allowance, not another reserve.
// Charge exact destination payload above it, including outstanding retirements.
const DYNAMIC_RESERVE: u64 = 8 * 1024 * 1024;
// One ordinary planar colour + depth target lives in the world reserve.
// Bigger targets get charged above the reserve, including while retiring.
const PLANAR_RESERVE: u64 = 16 * 1024 * 1024;

pub(in crate::engine::render) struct MapGpuPlan {
    setup: scene_lighting::Setup,
    geometry: u64,
    surfaces: u64,
    fixtures: u64,
    models: u64,
    early_transfer_peak: u64,
    transfer: u64,
    images: super::texture::PlannedImages,
    auxiliary: super::texture::AuxiliaryTextureBudget,
    idle: u64,
    model_keys: ModelImageKeys,
    sources: std::collections::VecDeque<super::texture::TextureSource>,
}

type ModelImageKeys = Vec<(std::sync::Weak<crate::engine::materials::RawImage>, String)>;

impl MapGpuPlan {
    fn resident(&self) -> u64 {
        [
            self.geometry,
            self.surfaces,
            self.fixtures,
            self.models,
            self.setup.resident(),
        ]
        .into_iter()
        .fold(MAP_GPU_WORLD_RESERVE, u64::saturating_add)
    }

    fn peak(&self, drawable: u64) -> u64 {
        self.resident()
            .saturating_sub(self.auxiliary.shared)
            .saturating_add(self.transfer)
            .max(self.early_transfer_peak)
            .saturating_add(self.idle)
            .saturating_add(drawable)
    }
}

fn charge_model_images(
    images: &[Arc<crate::engine::materials::RawImage>],
    parts: &[(Option<u16>, Option<u32>, Option<u32>)],
    add: &mut impl FnMut(
        &Arc<crate::engine::materials::RawImage>,
        super::texture::TextureSemantic,
        TextureClass,
    ),
) {
    use super::texture::TextureSemantic;
    for (index, image) in images.iter().enumerate() {
        if !super::material::ultraviolet_only_texture(index, parts.iter().copied()) {
            add(image, TextureSemantic::BaseColorDisplay, TextureClass::Prop);
        }
        if u32::try_from(index).is_ok_and(|slot| parts.iter().any(|part| part.2 == Some(slot))) {
            add(
                image,
                TextureSemantic::DataLinear,
                TextureClass::EmissionMask,
            );
        }
    }
}

fn surface_texture_uses(
    table: &crate::engine::materials::MaterialTable,
    build: &LevelBuild,
) -> Vec<(bool, bool)> {
    use crate::engine::render::common::mesh::SurfaceKind;
    let mut uses = vec![(false, false); table.textures().len()];
    // Door and other CPU-only material references are also in the table.
    for range in &build.mesh.ranges {
        if range.indices.is_empty()
            || !matches!(
                range.key.kind,
                SurfaceKind::Floor | SurfaceKind::Ceiling | SurfaceKind::Wall
            )
        {
            continue;
        }
        let Some(material) = table
            .entries()
            .get(usize::try_from(range.key.material).unwrap_or(usize::MAX))
        else {
            continue;
        };
        if let Some(flags) =
            uses.get_mut(usize::try_from(material.texture_index).unwrap_or(usize::MAX))
        {
            flags.0 = true;
        }
        for slot in [
            material.response.normal,
            material.emission.mask,
            material.response.fluorescence.mask,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(flags) = uses.get_mut(usize::try_from(slot).unwrap_or(usize::MAX)) {
                flags.1 = true;
            }
        }
    }
    uses
}

type DoorSources = Vec<(
    DoorPlacement,
    crate::engine::render::common::doors::DoorModels,
)>;

/// New-level models, placements and CPU emitters. Dynamic IDs stay on
/// the renderer so the old and incoming scenes can never share an ID.
pub(in crate::engine::render) struct PreparedDraws {
    pub(in crate::engine::render) items: Option<Vec<crate::engine::render::InitialItem>>,
    spawns: crate::engine::props::SpawnAssets,
    doors: DoorSources,
    elevators: crate::engine::render::common::elevators::Draws,
    panels: Vec<crate::engine::electrical_panel::Panel>,
    effects: EffectScene,
    targets: Vec<crate::engine::render::common::blood::StaticPistolTarget>,
}

impl PreparedDraws {
    pub(in crate::engine::render) fn new(
        loaded: &LoadedLevel,
        assets: &mut crate::engine::props::PropAssets,
        transport: &TransportScene,
    ) -> Result<Self, String> {
        let _work = crate::engine::perf::workload::span("draw_sources", 1);
        let level = &loaded.level;
        let doors = WgpuRenderer::prepare_door_sources(level, &loaded.materials);
        assets.prepare_image_keys(doors.iter().flat_map(|(_, models)| &models.textures))?;
        crate::engine::resources::checkpoint()?;
        let mut elevators = crate::engine::render::common::elevators::Draws::default();
        if !level.elevators.is_empty() {
            elevators.prepare(&loaded.catalog, assets, level, Some(transport));
        }
        let panels = crate::engine::electrical_panel::Panel::resolve(level);
        if !panels.is_empty() {
            // Populate the same per-visit cache, including a failed source.
            // Panel sync retains ownership of warnings and optional parts.
            for path in crate::engine::electrical_panel::MOVING_PARTS {
                let _resolved = assets.resolve(path);
                crate::engine::resources::checkpoint()?;
            }
        }
        let effects = EffectScene::build(level, &loaded.materials);
        let targets = crate::engine::render::common::blood::StaticPistolTarget::from_level(
            level,
            &loaded.catalog,
            assets,
        );
        crate::engine::resources::checkpoint()?;
        Ok(Self {
            items: None,
            spawns: assets.spawn_assets(level, loaded.catalog.assets()),
            doors,
            elevators,
            panels,
            effects,
            targets,
        })
    }
}

struct LevelDynamic {
    runtime_objects: HashMap<u64, RuntimeObject>,
    scene: DynamicScene,
    visibility: DynamicVisibility,
    door_sources: DoorSources,
    door_objects: Vec<DoorDraw>,
    elevators: crate::engine::render::common::elevators::Draws,
    panels: crate::engine::render::common::electrical_panels::Draws,
}

struct PreparedDynamic {
    level: Option<LevelDynamic>,
    geometry: GeometryUpload,
}

#[derive(Clone, Copy)]
enum PathLayer<'a> {
    Opaque,
    Cube(Option<&'a PreparedTransparency<'a>>),
    Plane(usize, Option<&'a PreparedTransparency<'a>>),
    Blend(&'a PreparedTransparency<'a>),
}

impl<'a> PathLayer<'a> {
    const fn blend(self) -> Option<&'a PreparedTransparency<'a>> {
        match self {
            Self::Plane(_, order) | Self::Cube(order) => order,
            Self::Blend(order) => Some(order),
            Self::Opaque => None,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Cube(None) => "cube-receivers",
            Self::Cube(Some(_)) => "cube-translucent-receivers",
            Self::Plane(_, None) => "plane-receivers",
            Self::Plane(_, Some(_)) => "plane-translucent-receivers",
            Self::Opaque => "receivers",
            Self::Blend(_) => "transparent-receivers",
        }
    }

    fn lighting(self, post: Option<&PostProcess>) -> super::lighting::receivers::Layer<'_> {
        use super::lighting::receivers::Layer;
        match self {
            PathLayer::Cube(_) | PathLayer::Plane(_, Some(_)) => {
                Layer::Capture(post.and_then(PostProcess::paths))
            }
            PathLayer::Plane(_, None) => Layer::Mirror(post.and_then(PostProcess::paths)),
            PathLayer::Opaque => Layer::Opaque,
            PathLayer::Blend(_) => Layer::Blend,
        }
    }
}

#[derive(Clone, Copy)]
enum ReflectionView {
    Plane(usize),
    Cube(crate::engine::lighting::reflections::refresh::Face),
}

impl ReflectionView {
    const fn plane(self) -> Option<usize> {
        match self {
            Self::Plane(index) => Some(index),
            Self::Cube(_) => None,
        }
    }
}

/// Resources for a new world stay separate until every upload is ready.
struct PreparedInstall {
    loaded: Arc<LoadedLevel>,
    build: Arc<LevelBuild>,
    assets: crate::engine::props::PropAssets,
    characters: CharacterScene,
    preserve_playback: bool,
    textures: TextureCache,
    graphics: GraphicsConfig,
    materials: MaterialRenderState,
    transport: Option<Arc<crate::engine::lighting::transport::TransportScene>>,
    setup: Option<scene_lighting::Setup>,
    rays: Option<crate::engine::lighting::transport::tracing::Mesh>,
    ready_lighting: Option<scene_lighting::Ready>,
    fixture_sheets: Vec<Arc<super::texture::GpuTexture>>,
    world: Option<WgpuWorldGeometry>,
    world_upload: Option<super::world::WorldUpload>,
    draws: Option<Box<PreparedDraws>>,
    texture_sources: std::collections::VecDeque<super::texture::TextureSource>,
    auxiliary_texture_budget: super::texture::AuxiliaryTextureBudget,
    incoming_peak: u64,
    transfer_limit: u64,
    dynamic: Option<PreparedDynamic>,
    incoming_resident: Option<u64>,
    texture_job: Option<super::texture::TextureJob>,
    texture_ready: std::collections::VecDeque<super::texture::PreparedImage>,
    upload_error: Option<String>,
    auxiliary_sources: Option<std::collections::VecDeque<super::texture::TextureSource>>,
    retained_character_generation: Option<u64>,
    commit_images: Vec<super::texture::TextureSource>,
    auxiliary_images: std::collections::HashSet<super::texture::TextureKey>,
    sky_plan: Option<super::sky::SkyPlan>,
    sky_cursor: usize,
    uploaded_sky: Option<WgpuSky>,
    texture_outcome: super::texture::CacheOutcome,
    world_textures: Option<WorldTextures>,
    world_materials: Option<WorldMaterials>,
    props: Option<PropUpload>,
    prop_cursor: usize,
    phase: UploadPhase,
    prepared_caustics: Option<super::caustics::PreparedCaustics>,
    prepared_float_count: usize,
    uploaded_caustics: Option<super::caustics::Caustics>,
    uploaded_decals: Option<WgpuDecals>,
    decal_upload: Option<super::decals::DecalUpload>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadPhase {
    Transport,
    World,
    Textures,
    Materials,
    Auxiliary,
    Props,
    Caustics,
    Decals,
    Dynamic,
    Lighting,
    Commit,
}

enum UploadStep {
    Waiting,
    Advanced,
    Committed,
}

struct UploadedLevel {
    draws: PreparedDraws,
    sky: Option<WgpuSky>,
    fixture_sheets: Vec<Arc<super::texture::GpuTexture>>,
    world: WgpuWorldGeometry,
    world_textures: WorldTextures,
    world_materials: WorldMaterials,
    props: WgpuProps,
    // The caustics phase also stages an empty binding for levels without water.
    caustics: super::caustics::Caustics,
    decals: Option<WgpuDecals>,
}

/// What one acquisition attempt produced.
enum Acquired {
    /// A surface texture is ready for the frame's render pass.
    Frame(wgpu::SurfaceTexture),
    /// No texture this frame; the surface is healthy and the frame is skipped.
    Skip,
}

/// The player-facing graphics configuration a settings action asks for.
///
/// Setters record the requested configuration. Frame-only changes apply
/// immediately; resource changes become applied when preparation commits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GraphicsConfig {
    /// Only this image budget is part of the staged world identity.
    textures: TextureQuality,
    scale: RenderScale,
    /// Lighting response, independent of texture budgets.
    lighting_quality: QualityLevel,
    /// Ordinary world texture filtering (a sampler-handle swap at bind time).
    filtering: TextureFiltering,
    /// Whether the emissive/bloom chain runs.
    bloom: bool,
    /// Scene edge smoothing before the visual style and UI.
    anti_aliasing: AntiAliasing,
    /// Whether probe cubemaps and the planar mirror exist.
    reflections: ReflectionQuality,
}

impl Default for GraphicsConfig {
    fn default() -> Self {
        Self {
            textures: TextureQuality::default(),
            scale: RenderScale::default(),
            lighting_quality: QualityLevel::default(),
            filtering: TextureFiltering::DEFAULT,
            bloom: true,
            anti_aliasing: AntiAliasing::Off,
            reflections: ReflectionQuality::default(),
        }
    }
}

impl GraphicsConfig {
    #[cfg(feature = "visual-diagnostics")]
    fn diagnostic_state(self) -> serde_json::Value {
        serde_json::json!({
            "textures": self.textures.name(), "scale": self.scale.percent(), "lighting": self.lighting_quality.name(),
            "filtering": self.filtering.name(), "bloom": self.bloom,
            "anti_aliasing": self.anti_aliasing,
            "reflections": self.reflections.name(),
        })
    }

    /// The engine-neutral projection the game loop compares.
    ///
    /// The filtering preset crosses the seam as its canonical name so the
    /// settings layer and the renderer never share an internal type; equality
    /// is still exact because both sides canonicalise through the same three
    /// names.
    const fn spec(self) -> GraphicsSpec {
        GraphicsSpec {
            textures: self.textures,
            scale: self.scale,
            lighting: self.lighting_quality,
            filtering: self.filtering.name(),
            bloom: self.bloom,
            anti_aliasing: self.anti_aliasing,
            reflections: self.reflections,
        }
    }
}

/// Resolved level emission curves. Fixture sheets and ordinary materials use
/// separate namespaces even when their numeric indices happen to coincide.
#[derive(Default)]
struct LevelEmissionAnimations {
    materials: Vec<Option<EmissionAnimation>>,
    fixtures: Vec<Option<EmissionAnimation>>,
}

/// Freeze emission time only in explicit visual comparison runs.
fn emission_time(seconds: f32) -> f32 {
    static FIXED_PHASE: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    FIXED_PHASE
        .get_or_init(|| {
            if std::env::var("PLACES_BENCH").as_deref() != Ok("1") {
                return None;
            }
            std::env::var("PLACES_BENCH_RECEIVER_PHASE_SECONDS")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|phase| (0.0_f32..=120.0_f32).contains(phase))
        })
        .unwrap_or(seconds)
}

/// Only a normal post-processed scene has a deferred display-space pass.
/// Its resolve belongs to this exact acquired surface, even on skipped swaps.
struct PendingFrame {
    surface: wgpu::SurfaceTexture,
    resolve: Option<super::postprocess::ResolvePath>,
    submitted: Option<wgpu::SubmissionIndex>,
}

/// The wgpu implementation of the renderer facade.
///
/// It owns the device/surface lifecycle and the world material passes.
/// Field order is drop order: the surface (and its swapchain resources) drops
/// before the device and the instance. A retained SDL window clone drops last,
/// keeping the raw handles valid through surface destruction and recovery.
///
/// The flags below are independent pieces of renderer state — whether the
/// surface needs reconfiguring, the player's `VSync` preference, whether the
/// surface was reported lost, and whether the CPU frustum test runs — not a
/// state machine with one active variant, so an enum per flag would be worse.
#[expect(
    clippy::struct_excessive_bools,
    reason = "These flags independently track graphics preferences and surface lifecycle conditions; several can be active together."
)]
pub struct WgpuRenderer {
    /// The frame acquired between `render_scene` and `present`.
    ///
    /// Declared before the surface on purpose: an unpresented frame is a
    /// `SurfaceTexture` that must be discarded *before* the surface it came
    /// from is destroyed (its drop reaches back into the surface's swapchain).
    /// Rust drops fields in declaration order, so this releases the frame first
    /// on an unclean shutdown (`PLACES_BENCH_NOSWAP`, a mid-frame fatal error).
    pending_frame: Option<PendingFrame>,
    previous_present: Option<wgpu::SubmissionIndex>,
    surface: Option<wgpu::Surface<'static>>,
    capabilities: Option<wgpu::SurfaceCapabilities>,
    config: wgpu::SurfaceConfiguration,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    capture_view: super::lighting::receivers::View,
    queue: wgpu::Queue,
    instance: wgpu::Instance,
    depth: Option<DepthTarget>,
    tool_depth: Option<(DrawableSize, DepthTarget)>,
    depth_size: DrawableSize,
    drawable_size: DrawableSize,
    /// The world pipelines and camera binding.
    ///
    /// Built for the configured surface format and kept; the world upload keeps
    /// the buffers. Both drop after the device, like the depth target: wgpu
    /// resources keep the device alive internally, and the surface (which must
    /// precede the device) already has the ordering constraint that matters.
    world_pipeline: Option<WorldPipeline>,
    startup_pipelines: Option<startup::StartupPipelines>,
    /// UI-only frames bypass the world's postprocess target. An image can
    /// remain resident without being visible in a covered view or its capture.
    backdrop: Option<startup::Backdrop>,
    menu: Option<menu::Frame>,
    flashlight: Option<crate::engine::render::common::Flashlight>,
    remote_flashlight: Option<crate::engine::render::common::Flashlight>,
    live: Option<super::lighting::Lighting>,
    lighting_programs: OnceLock<super::lighting::Programs>,
    reflection_program: OnceLock<wgpu::ComputePipeline>,
    shadow_pipeline: Option<WorldPipeline>,
    flashlight_shadow: Option<super::flashlight::FlashlightShadow>,
    flashlight_pipeline: Option<WorldPipeline>,
    flashlight_characters: PosedVisibilityCache,
    /// The static world mesh uploaded for the loaded level, if any.
    world: Option<WgpuWorldGeometry>,
    /// The loaded level's uploaded prop batches, if any.
    world_props: Option<WgpuProps>,
    visibility: super::world::ViewVisibility,
    receiver_history: receiver_history::History,
    /// The loaded level's per-draw GPU textures, resolved at upload.
    world_textures: Option<WorldTextures>,
    /// The loaded level's per-draw GPU materials, resolved at upload.
    world_materials: Option<WorldMaterials>,
    /// The group-2 bind group layout: material parameters, normal map and its
    /// sampler. Created once with the device; shared by every world pipeline
    /// rebuild and every cached material bind group.
    material_layout: wgpu::BindGroupLayout,
    /// Environment bind group layout shared by scene and capture pipelines.
    environment_layout: wgpu::BindGroupLayout,
    caustics: super::caustics::Caustics,
    water_interactions: super::water::Interactions,
    refraction_snapshot: Option<super::refraction::Snapshot>,
    water_active: bool,
    glass_surfaces: Vec<super::refraction::GlassSurface>,
    glass_active: bool,
    refraction_region: Option<super::refraction::CopyRegion>,
    /// The renderer-owned texture cache: layout, shared samplers, fallback and
    /// every uploaded texture. Renderer lifetime; pack entries are dropped per
    /// level.
    textures: TextureCache,
    /// World filtering preference applied at bind time.
    filtering: TextureFiltering,
    /// Prop model cache used only to build the neutral level geometry.
    prop_catalog: crate::engine::loader::PropCatalog,
    prop_assets: crate::engine::props::PropAssets,
    /// The graphics configuration the setters have recorded (requested).
    ///
    /// Resource preparation snapshots this configuration for its commit.
    graphics_requested: GraphicsConfig,
    /// The graphics configuration whose resources are resident.
    graphics_applied: GraphicsConfig,
    /// Texture fitting quality for the currently installed level.
    installed_quality: TextureQuality,
    /// Keeps the active CPU build available to the loader through its weak identity.
    retained_build: Option<Arc<LevelBuild>>,
    prepared_install: Option<PreparedInstall>,
    upload_complete: Option<Arc<std::sync::atomic::AtomicBool>>,
    post_retiring: bool,
    retiring_frozen_bytes: u64,
    retiring_planar_bytes: u64,
    retiring_history_bytes: u64,
    pending_strip_bytes: u64,
    publishing_world: bool,
    map_gpu_charge: u64,
    retiring_world_bytes: u64,
    /// The level's decal batches, or `None` before the first upload.
    decals: Option<WgpuDecals>,
    /// The decal pass pipeline for the surface format.
    decal_pipeline: Option<DecalPipeline>,
    /// The decal pass pipeline for the reflection capture format.
    decal_reflection_pipeline: Option<DecalPipeline>,
    /// The renderer-owned UI pass (the 480x272 HUD).
    ui: Option<UiRenderer>,
    editor_ui: bool,
    ui_images: Vec<crate::engine::render::UiImage>,
    /// The UI vertex list of the last `render_ui`, replayed by the one-shot
    /// capture so it includes the HUD the window showed. Capacity is reused
    /// across frames.
    last_ui: Vec<Vertex>,
    /// The offscreen scene target, emissive pass, bloom blur and resolve.
    post: Option<PostProcess>,
    frozen_transition: Option<super::postprocess::FrozenFrame>,
    /// The world pipeline set for the offscreen scene format (culling as the
    /// main pass).
    scene_pipeline: Option<WorldPipeline>,
    receiver_pipeline: Option<WorldPipeline>,
    capture_receiver_pipeline: Option<WorldPipeline>,

    /// The world pipeline set for the raw emissive format.
    emissive_pipeline: Option<WorldPipeline>,
    /// The decal pipeline for the offscreen scene format.
    decal_scene_pipeline: Option<DecalPipeline>,
    /// The level's uploaded sky, or `None` for a level that declares none.
    sky: Option<WgpuSky>,
    /// The sky pass's pipeline pair, one per colour target convention.
    sky_pipeline: Option<SkyPipeline>,
    /// The frame/level environment bindings for the loaded level.
    environment: Option<EnvironmentBindings>,
    /// The 1x1 black cube bound while no probe is resident (renderer lifetime).
    _probe_fallback: wgpu::Texture,
    probe_fallback_view: wgpu::TextureView,
    /// The 1x1 white planar image bound while no mirror is active.
    _planar_fallback: wgpu::Texture,
    planar_fallback_view: wgpu::TextureView,
    /// Fixture ordinals point into the shared sheet cache.
    fixture_sheets: Vec<std::sync::Arc<super::texture::GpuTexture>>,
    /// The loaded level's separate material and fixture-face animations.
    material_animations: LevelEmissionAnimations,
    /// Seconds of emission-animation time accumulated since the level load.
    animation_seconds: f32,
    /// Invalidates the binding on replacement of the level visibility buffers.
    static_visibility_revision: u64,
    /// The level's atmosphere (global fog plus any regional volumes), applied
    /// by every world draw from the shared group-3 uniform.
    fog: LevelFog,
    /// Whether the player asked for bloom. The emissive/bloom pass gates on it;
    /// recorded here so `set_bloom_enabled` can be applied without a rebuild.
    bloom_requested: bool,
    /// Whether the scene is anti-aliased before the visual style and HUD.
    anti_aliasing_requested: AntiAliasing,
    visual_style: f32,
    visual_time: f32,
    #[cfg(feature = "visual-diagnostics")]
    visual_diagnostic: super::diagnostics::VisualDiagnosticMode,
    /// Whether the player asked for reflections. The probe and planar
    /// resources live in `render::wgpu::reflections`; the flag is recorded
    /// here and gates the environment's reflection sampling.
    reflections_enabled: bool,
    /// The level's reflection routing and gates (neutral data).
    reflections: Reflections,
    /// The level's probe cubemaps and planar target.
    reflection_targets: ReflectionTargets,
    /// The world pipeline set both reflection captures run through: no
    /// culling, reversed front face (the probe projection's Y flip and the
    /// planar mirror both reverse winding), the reflection colour
    /// format.
    capture_pipeline: Option<WorldPipeline>,
    /// The mirror plane selected for the last rendered frame, if any.
    active_plane: Option<usize>,
    capture_weather_active: bool,
    /// The nearest probe cubemap selected for the last rendered frame, as an
    /// index into the level's probe list.
    active_probe: usize,
    /// Capture passes submitted since the level loaded, for the neutral stats.
    reflection_passes: usize,
    /// Whether the CPU frustum test is applied to the world draw ranges.
    culling: bool,
    /// Image profile for runtime uploads into the resident world.
    texture_quality: TextureQuality,
    /// Lighting path selected independently of texture and scene budgets.
    lighting_quality: QualityLevel,
    /// The last level upload's counters.
    level_stats: LevelBuildStats,
    /// Whether a consumer needs the post-submit visibility accounting.
    collect_render_stats: bool,
    /// The last submitted frame's counters when collection is enabled.
    render_stats: RenderStats,
    /// Persistent asynchronous render-pass timestamp queries/readback slots.
    gpu_timer: GpuTimer,
    acquire_wait: Option<std::time::Duration>,
    #[cfg(feature = "visual-diagnostics")]
    gpu_resource_trace: Option<GpuResourceTrace>,
    /// The surface must be (re)configured before the next acquisition.
    needs_configure: bool,
    /// The player's `VSync` preference, which selects the presentation mode.
    vsync: bool,
    /// A frame hop reported the surface lost; recreate it on the next present
    /// (which owns the SDL window reference).
    surface_lost: bool,
    /// Set once the renderer must stop issuing GPU work.
    fatal: Option<String>,
    /// Filled by wgpu's device-lost callback on whichever thread reports it.
    device_lost: Arc<OnceLock<String>>,
    /// The neutral dynamic scene. The engine spawns its objects through
    /// `set_dynamic_demo` and the level's doors through `spawn_doors`; the GPU
    /// side lives in `world_dynamic`.
    dynamic: DynamicScene,
    runtime_dynamic: Option<GeometryUpload>,
    runtime_dynamic_dirty: bool,
    retiring_runtime_dynamic_copy: bool,
    retiring_dynamic_bytes: u64,
    tool_geometry_transfer_bytes: u64,
    tool_view: Option<tool_view::ToolView>,
    /// The engine's runtime spawn keys and the live dynamic object each one
    /// holds, so a key can replace, move, re-material and despawn its object
    /// without the engine ever naming a [`DynamicId`]. Cleared wherever the
    /// neutral scene is wiped (a level change or a demo respawn), because the
    /// objects it maps are gone with it.
    runtime_objects: HashMap<u64, RuntimeObject>,
    /// The installed level's doors: their placement and code-built models.
    /// Built at level install, consumed by [`Self::spawn_doors`] whenever the
    /// neutral scene is cleared (a level change or a demo respawn).
    door_sources: DoorSources,
    /// The live dynamic objects one door draws: its static frame and its leaf.
    door_objects: Vec<DoorDraw>,
    elevator_draws: crate::engine::render::common::elevators::Draws,
    electrical_panel_draws: crate::engine::render::common::electrical_panels::Draws,
    /// Material controls use the same stable owner ordinals as live emitters.
    switchable_lights: std::collections::BTreeMap<usize, SwitchableLight>,
    /// The id of the level currently resident. Installing a different
    /// level clears the neutral dynamic scene; a quality rebuild of the same
    /// level keeps it, so its objects survive a quality change.
    level_id: Option<String>,
    /// The installed level definition, retained for the runtime spawn seams.
    /// A runtime character is spawned by instance id alone (see
    /// [`Self::spawn_runtime_character`]), so the renderer keeps the level the
    /// placement's walkable floor is resolved from; the caller never has to
    /// mirror the level into the call.
    installed_level: Option<crate::engine::level::LevelDef>,
    /// The GPU side of the dynamic scene: one mesh per model, one environment
    /// per object. Built when the demo spawns, dropped with the level.
    world_dynamic: Option<WgpuDynamic>,
    /// The installed level's ambient effect emitters. Built at level install
    /// from the level and its resolved material table; dropped when the level
    /// changes.
    effects: EffectScene,
    blood: crate::engine::render::common::blood::BloodScene,
    blood_gpu: Option<super::effects::WgpuBlood>,
    pistol_gpu: Option<super::effects::WgpuBlood>,
    pistol_static_targets: Vec<crate::engine::render::common::blood::StaticPistolTarget>,
    blood_delta: f32,
    /// The GPU side of the effect scene: buffers sized to the level budget and
    /// one uploaded sheet per distinct effect material. Dropped with the
    /// level.
    world_effects: Option<WgpuEffects>,
    /// The effect billboard pipeline for the configured surface format.
    effects_pipeline: Option<EffectsPipeline>,
    /// The effect billboard pipeline for the offscreen scene format.
    effects_scene_pipeline: Option<EffectsPipeline>,
    /// Placed and spawned skinned models, their animation state and geometry.
    /// Pose updates refresh self-visibility and caster bounds.
    characters: CharacterScene,
    real_character_self_shadows: bool,
    /// The GPU side of the character scene: shared index buffers, one mutable
    /// skinned vertex buffer per character and one environment per character.
    world_characters: Option<WgpuCharacters>,
    character_skin_pipeline: Option<super::skinning::SkinPipeline>,
    install_pipeline_job: Option<startup::InstallPipelineWorker>,
    /// Exact prepared triangles and alpha for moving-source visibility; no solve.
    world_surfaces: Option<std::sync::Arc<crate::engine::lighting::transport::TransportScene>>,
    static_visibility: super::lighting_visibility::StaticVisibility,
    dynamic_visibility: DynamicVisibility,
    gameplay_visibility: DynamicVisibility,
    dynamic_visibility_error: Option<String>,
    /// The frame state of the last submitted `render_scene`, so the one-shot
    /// capture can re-encode the same view. `None` until a frame has been
    /// rendered, and after a level or size change that invalidated the state.
    last_frame: Option<super::world::WorldFrame>,
    adapter_info: wgpu::AdapterInfo,
    gpu_budget: crate::engine::resources::GpuBudget,
    /// Keeps the raw SDL handles alive until after the surface and GPU fields.
    /// Headless compilers retain no window. SDL's clone owns the same context.
    window: Option<Window>,
}

struct RuntimeObject {
    id: DynamicId,
    slot: usize,
}

/// Stages neutral membership edits for one synchronous runtime update.
/// Intermediate debris can be retired before any frame sees it.
#[derive(Clone, Copy)]
enum RuntimePlacement<'a> {
    Yaw(f32),
    Pose { rotation: [f32; 4], occludes: bool },
    Display([f32; 4]),
    Installed(crate::engine::render::RuntimeInstance<'a>),
}

pub(in crate::engine::render) struct RuntimeModelBatch<'a> {
    renderer: &'a mut WgpuRenderer,
    membership_changed: bool,
}

impl RuntimeModelBatch<'_> {
    pub(in crate::engine::render) fn spawn(
        &mut self,
        key: u64,
        path: &str,
        position: [f32; 3],
        orientation: [f32; 4],
        scale: f32,
    ) -> bool {
        let accepted = self.renderer.spawn_runtime_model_inner(
            key,
            path,
            position,
            RuntimePlacement::Pose {
                rotation: orientation,
                occludes: true,
            },
            scale,
            false,
        );
        self.membership_changed |= accepted;
        accepted
    }

    pub(in crate::engine::render) fn spawn_display(
        &mut self,
        key: u64,
        path: &str,
        position: [f32; 3],
        rotation: [f32; 4],
    ) -> bool {
        let accepted = self.renderer.spawn_runtime_model_inner(
            key,
            path,
            position,
            RuntimePlacement::Display(rotation),
            1.0,
            false,
        );
        self.membership_changed |= accepted;
        accepted
    }

    pub(in crate::engine::render) fn despawn(&mut self, keys: &[u64]) -> usize {
        let removed = self.renderer.remove_runtime_models(keys);
        self.membership_changed |= removed > 0;
        removed
    }

    pub(in crate::engine::render) fn set_visible(&mut self, key: u64, visible: bool) -> bool {
        self.renderer.set_runtime_model_visible(key, visible)
    }
}

impl WgpuRenderer {
    /// Creates the wgpu backend for an existing SDL window.
    ///
    /// The window is a plain SDL3 window: the raw-window-handle implementation
    /// reports its content view and wgpu attaches its own Metal layer, so no
    /// backend-specific window flags are requested.
    ///
    /// # Errors
    ///
    /// Returns an actionable message when this build has no backend for the
    /// target, when the surface cannot be created for the window, when no
    /// compatible native adapter exists, when the device request fails, or when
    /// the adapter is not the intended native backend.
    // one cohesive device/surface bootstrap
    pub fn new(window: &Window) -> Result<Self, String> {
        Self::new_pumped(window, &mut || Ok(()))
    }

    /// Cooperative owner-thread bootstrap. A native driver call can still
    /// block inside a poll; no preemption or wall-time deadline is promised.
    pub fn new_pumped(
        window: &Window,
        pump: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        pump()?;
        let mut bootstrap = crate::engine::perf::loading::StageTimer::new("renderer-bootstrap");
        let backend = surface::NATIVE_BACKEND;
        let instance = surface::create_instance()?;

        bootstrap.step("instance");
        pump()?;
        let retained_window = window.clone();
        // SAFETY: the clone owns the same SDL handles. It is retained by the
        // renderer after its surface field, including during surface recovery.
        let wgpu_surface =
            unsafe { surface::create(&instance, &retained_window) }.map_err(|error| {
                format!(
                    "{} renderer: {error}.{}",
                    surface::native_backend_label(),
                    surface::DRIVER_HELP
                )
            })?;
        bootstrap.step("surface");
        let adapter = startup::owner_wait(
            surface::request_adapter(&instance, backend, Some(&wgpu_surface)),
            pump,
        )??;
        bootstrap.step("adapter-driver");
        let adapter_info = adapter.get_info();
        Self::check_native_backend(&adapter_info, backend)?;

        let capabilities = wgpu_surface.get_capabilities(&adapter);
        let format = surface::select_surface_format(&capabilities).ok_or_else(|| {
            format!(
                "the {} surface is not compatible with adapter '{}'",
                surface::native_backend_label(),
                adapter_info.name
            )
        })?;
        let present_mode = surface::select_present_mode(&capabilities, true);
        bootstrap.step("capabilities");
        let alpha_mode = surface::select_alpha_mode(&capabilities);

        let gpu_budget =
            crate::engine::resources::GpuBudget::new(working_set_recommendation(&adapter))?;
        logging::info(format_args!(
            "[wgpu] map GPU limit={} bytes, recommended working set={:?}",
            gpu_budget.limit, gpu_budget.working_set
        ));
        let required_limits = world_device_limits(&adapter.limits(), gpu_budget.limit)?;
        let (device, queue) = startup::owner_wait(
            async {
                adapter
                    .request_device(&wgpu::DeviceDescriptor {
                        label: Some("places-wgpu"),
                        required_limits,
                        required_features: gpu_timing::required_features(adapter.features()),
                        memory_hints: device_memory_hints(),
                        ..Default::default()
                    })
                    .await
            },
            pump,
        )?
        .map_err(|error| {
            format!(
                "wgpu could not create a device on '{}' ({}): {error}.{}",
                adapter_info.name,
                surface::native_backend_label(),
                surface::DRIVER_HELP
            )
        })?;
        bootstrap.step("device-driver");
        pump()?;
        logging::info(format!(
            "[wgpu] memory allocator policy: {:?}",
            device_memory_hints()
        ));
        #[cfg(feature = "visual-diagnostics")]
        Self::run_native_shader_probes(&device, &queue)?;
        let device_lost = Self::watch_device_loss(&device);
        let (width, height) = window.size_in_pixels();
        validate_drawable(
            DrawableSize::new(width, height),
            device.limits().max_texture_dimension_2d,
        )?;
        let mut renderer = Self::assemble(
            instance,
            Some(wgpu_surface),
            Some(capabilities),
            adapter,
            adapter_info,
            gpu_budget,
            device,
            queue,
            format,
            present_mode,
            alpha_mode,
            DrawableSize::new(width, height),
            device_lost,
        );
        bootstrap.step("project-resources");
        pump()?;
        renderer.window = Some(retained_window);
        Ok(renderer)
    }

    #[cfg(feature = "visual-diagnostics")]
    fn run_native_shader_probes(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<(), String> {
        // Explicit native shader acceptance probe. It uses this window's Metal
        // device and never allocates or waits in a normal game/benchmark run.
        if std::env::var("PLACES_BENCH").is_ok_and(|value| value == "1")
            && std::env::var("PLACES_BENCH_PRESENT_PROBE").is_ok_and(|value| value == "1")
        {
            super::postprocess::run_present_probe(device, queue)?;
        }
        if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_BLOOM_PROBE").as_deref() == Ok("1")
        {
            super::postprocess::run_bloom_probe(device, queue)?;
        }
        Ok(())
    }

    /// Completes renderer construction from an initialized device.
    #[expect(clippy::too_many_arguments, reason = "one cohesive construction seam")] // one cohesive construction seam
    #[expect(clippy::too_many_lines, reason = "one cohesive construction seam")] // one cohesive construction seam
    fn assemble(
        instance: wgpu::Instance,
        surface: Option<wgpu::Surface<'static>>,
        capabilities: Option<wgpu::SurfaceCapabilities>,
        adapter: wgpu::Adapter,
        adapter_info: wgpu::AdapterInfo,
        gpu_budget: crate::engine::resources::GpuBudget,
        device: wgpu::Device,
        queue: wgpu::Queue,
        format: wgpu::TextureFormat,
        present_mode: wgpu::PresentMode,
        alpha_mode: wgpu::CompositeAlphaMode,
        drawable_size: DrawableSize,
        device_lost: Arc<OnceLock<String>>,
    ) -> Self {
        // The texture layout, samplers and fallback sheet the world draws
        // bind. One fallback upload at construction; levels add their own.
        // Anisotropic filtering is a downlevel capability, not a device
        // feature: when it is absent the world presets clamp their request to
        // 1x instead of failing.
        let anisotropy_supported = adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::ANISOTROPIC_FILTERING);
        let textures = TextureCache::new(&device, &queue, anisotropy_supported);
        // The material bind group layout, created once and shared by every
        // pipeline rebuild and material binding.
        let material_layout = material_bind_group_layout(&device);
        // The environment layout (group 3), the reflection fallbacks and the
        // fixture-sheet slots.
        let environment_layout = environment_bind_group_layout(&device);
        let caustics = super::caustics::Caustics::empty(&device, &textures);
        let (probe_fallback, probe_fallback_view) = fallback_probe(&device);
        let (planar_fallback, planar_fallback_view) = fallback_planar(&device, &queue);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: drawable_size.width.max(1),
            height: drawable_size.height.max(1),
            present_mode,
            alpha_mode,
            view_formats: Vec::new(),
            desired_maximum_frame_latency: surface::desired_frame_latency(
                adapter_info.backend,
                present_mode,
            ),
        };

        logging::info(format!(
            "[wgpu] desired maximum frame latency {}",
            config.desired_maximum_frame_latency
        ));
        let gpu_timer = GpuTimer::new(&adapter, &device, &queue);
        let static_visibility = super::lighting_visibility::StaticVisibility::new(&device);
        let renderer = Self {
            gpu_budget,
            window: None,
            surface,
            capabilities,
            config,
            adapter,
            capture_view: super::lighting::receivers::View::capture(&device),
            device,
            queue,
            instance,
            depth: None,
            tool_depth: None,
            depth_size: DrawableSize::new(0, 0),
            drawable_size,
            world_pipeline: None,
            startup_pipelines: None,
            backdrop: None,
            menu: None,
            flashlight: None,
            remote_flashlight: None,
            live: None,
            lighting_programs: OnceLock::new(),
            reflection_program: OnceLock::new(),
            shadow_pipeline: None,
            flashlight_shadow: None,
            flashlight_pipeline: None,
            flashlight_characters: PosedVisibilityCache::default(),
            world: None,
            world_props: None,
            visibility: super::world::ViewVisibility::default(),
            receiver_history: receiver_history::History::default(),
            world_textures: None,
            world_materials: None,
            material_layout,
            environment_layout,
            caustics,
            water_interactions: super::water::Interactions::default(),
            refraction_snapshot: None,
            water_active: false,
            glass_surfaces: Vec::new(),
            glass_active: false,
            refraction_region: None,
            textures,
            filtering: TextureFiltering::DEFAULT,
            prop_catalog: crate::engine::loader::PropCatalog::load_default(),
            prop_assets: crate::engine::props::PropAssets::load_default(),
            graphics_requested: GraphicsConfig::default(),
            graphics_applied: GraphicsConfig::default(),
            installed_quality: TextureQuality::default(),
            retained_build: None,
            prepared_install: None,
            upload_complete: None,
            post_retiring: false,
            retiring_frozen_bytes: 0,
            retiring_planar_bytes: 0,
            retiring_history_bytes: 0,
            pending_strip_bytes: 0,
            publishing_world: false,
            map_gpu_charge: 0,
            retiring_world_bytes: 0,
            decals: None,
            decal_pipeline: None,
            decal_reflection_pipeline: None,
            sky: None,
            sky_pipeline: None,
            ui: None,
            editor_ui: false,
            ui_images: Vec::new(),
            last_ui: Vec::new(),
            post: None,
            frozen_transition: None,
            scene_pipeline: None,
            receiver_pipeline: None,
            capture_receiver_pipeline: None,

            emissive_pipeline: None,
            decal_scene_pipeline: None,
            environment: None,
            _probe_fallback: probe_fallback,
            probe_fallback_view,
            _planar_fallback: planar_fallback,
            planar_fallback_view,
            fixture_sheets: Vec::new(),
            material_animations: LevelEmissionAnimations::default(),
            animation_seconds: 0.0,
            static_visibility_revision: 0,
            fog: LevelFog::global_only(),
            bloom_requested: true,
            anti_aliasing_requested: AntiAliasing::Off,
            visual_style: 0.0,
            visual_time: 0.0,
            #[cfg(feature = "visual-diagnostics")]
            visual_diagnostic: super::diagnostics::VisualDiagnosticMode::Final,
            reflections_enabled: true,
            reflections: Reflections::default(),
            reflection_targets: ReflectionTargets::default(),
            capture_pipeline: None,
            active_plane: None,
            capture_weather_active: false,
            active_probe: 0,
            reflection_passes: 0,
            culling: true,
            texture_quality: TextureQuality::default(),
            lighting_quality: QualityLevel::default(),
            level_stats: LevelBuildStats::default(),
            // Visual diagnostic receipts report the last surface submission,
            // even for capture-only runs or before the first mode selection.
            collect_render_stats: cfg!(feature = "visual-diagnostics") && logging::verbose(),
            render_stats: RenderStats::default(),
            gpu_timer,
            acquire_wait: None,
            #[cfg(feature = "visual-diagnostics")]
            gpu_resource_trace: GpuResourceTrace::requested(),
            needs_configure: !drawable_size.is_empty(),
            vsync: true,
            pending_frame: None,
            previous_present: None,
            surface_lost: false,
            fatal: None,
            device_lost,
            dynamic: DynamicScene::new(),
            runtime_dynamic: None,
            runtime_dynamic_dirty: false,
            retiring_runtime_dynamic_copy: false,
            retiring_dynamic_bytes: 0,
            tool_geometry_transfer_bytes: 0,
            tool_view: None,
            runtime_objects: HashMap::new(),
            effects: EffectScene::new(),
            blood: crate::engine::render::common::blood::BloodScene::default(),
            blood_gpu: None,
            pistol_gpu: None,
            pistol_static_targets: Vec::new(),
            blood_delta: 0.0,
            world_effects: None,
            effects_pipeline: None,
            effects_scene_pipeline: None,
            door_sources: Vec::new(),
            door_objects: Vec::new(),
            elevator_draws: crate::engine::render::common::elevators::Draws::default(),
            electrical_panel_draws:
                crate::engine::render::common::electrical_panels::Draws::default(),
            switchable_lights: std::collections::BTreeMap::new(),
            level_id: None,
            installed_level: None,
            world_dynamic: None,
            characters: CharacterScene::new(),
            real_character_self_shadows: false,
            world_characters: None,
            character_skin_pipeline: None,
            install_pipeline_job: None,
            world_surfaces: None,
            static_visibility,
            dynamic_visibility: DynamicVisibility::world(),
            gameplay_visibility: DynamicVisibility::new(),
            dynamic_visibility_error: None,
            last_frame: None,
            adapter_info,
        };
        renderer.log_startup();
        renderer
    }

    /// Refuses an adapter from any backend but the one that was selected.
    fn check_native_backend(
        info: &wgpu::AdapterInfo,
        expected: wgpu::Backend,
    ) -> Result<(), String> {
        if info.backend == expected {
            return Ok(());
        }
        Err(format!(
            "wgpu selected the {:?} backend ('{}') but {expected:?} was selected; \
             the wgpu path does not fall back to another backend",
            info.backend, info.name
        ))
    }

    /// Installs the device-lost callback.
    ///
    /// The callback only records the reason; the main thread reports it once
    /// and stops issuing GPU work.
    pub(super) fn watch_device_loss(device: &wgpu::Device) -> Arc<OnceLock<String>> {
        let slot = Arc::new(OnceLock::new());
        let writer = Arc::clone(&slot);
        device.set_device_lost_callback(move |reason, message| {
            let _first_reason = writer.get_or_init(|| format!("{reason:?}: {message}"));
        });
        slot
    }

    /// Emits the one startup diagnostic for the wgpu path.
    ///
    /// Developer telemetry: printed only when `PLACES_VERBOSE` is set. The
    /// adapter line is what proves which native backend actually initialized.
    fn log_startup(&self) {
        logging::event(format!(
            "[renderer] wgpu | adapter: {} | backend: {:?} | PCI: {:04x}:{:04x} | device type: {:?} | surface format: {:?} | present mode: {:?} | alpha mode: {:?} | depth format: {:?} | drawable: {}x{}",
            self.adapter_info.name,
            self.adapter_info.backend,
            self.adapter_info.vendor,
            self.adapter_info.device,
            self.adapter_info.device_type,
            self.config.format,
            self.config.present_mode,
            self.config.alpha_mode,
            DEPTH_FORMAT,
            self.drawable_size.width,
            self.drawable_size.height
        ));
        logging::info(format!(
            "[wgpu] GPU timing: {} | pass timestamps supported={} requested={} | encoder timestamps supported={} | period={} ns/tick | scope=union of GPU pass stage spans (scene, planar, bloom, resolve, UI, surface copy); overlaps count once, disjoint gaps excluded; includes GPU scheduling stalls, not active utilization",
            self.gpu_timer.status().status(),
            self.adapter
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY),
            self.device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY),
            self.adapter
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
            self.gpu_timer.period_ns(),
        ));
        if surface::target_is_raw_display(self.config.format) {
            logging::info("[wgpu] copying encoded display values directly to the 8-bit surface");
        } else if !surface::surface_format_is_srgb(self.config.format) {
            logging::warn(format!(
                "[wgpu] unexpected surface format {:?} uses encoded display copying",
                self.config.format
            ));
        }
        // What the three Texture Filtering presets request, and whether this
        // adapter can honour it: every preset is trilinear plus anisotropy at
        // 4x/8x/16x, and an adapter without the downlevel capability clamps to
        // 1x while keeping the same linear levels. The active preset itself is
        // reported by `set_texture_filtering`, which the engine applies after
        // construction (and again on a live change).
        let world_presets = TextureFiltering::ALL
            .into_iter()
            .map(|level| format!("{} {}x", level.name(), level.anisotropy()))
            .collect::<Vec<_>>()
            .join(" / ");
        logging::info(format!(
            "[wgpu] texture filtering: world presets {world_presets} requested | anisotropy {}",
            if self.textures.anisotropy_supported() {
                "supported"
            } else {
                "unsupported (world presets clamp to 1x)"
            },
        ));
    }

    /// Selects the mode now and applies it with the next drawable size before acquisition.
    ///
    /// Returns the interval the presentation mode corresponds to (`1` for the
    /// synchronized FIFO path, `0` for immediate).
    pub fn set_swap_interval(&mut self, want_vsync: bool) -> i32 {
        if self.check_device_lost() {
            return i32::from(self.config.present_mode != wgpu::PresentMode::Immediate);
        }
        self.vsync = want_vsync;
        let Some(capabilities) = self.capabilities.as_ref() else {
            // A headless (compiler) renderer has no presentation mode.
            return 1;
        };
        let mode = surface::select_present_mode(capabilities, want_vsync);
        if mode != self.config.present_mode {
            self.pending_frame = None;
            self.config.present_mode = mode;
            self.needs_configure = true;
        }
        logging::info(format!(
            "[wgpu] present mode {} (VSync requested: {want_vsync})",
            present_mode_label(mode),
        ));
        // Report the interval the selected mode really corresponds to: a
        // surface that cannot present immediately keeps the synchronized path.
        i32::from(mode != wgpu::PresentMode::Immediate)
    }

    /// Actual selected mode; requested vertical synchronization alone is insufficient evidence.
    pub const fn presentation_mode(&self) -> &'static str {
        present_mode_label(self.config.present_mode)
    }

    /// Actual physical dimensions used by the scene projection.
    #[must_use]
    pub const fn drawable_size(&self) -> DrawableSize {
        self.drawable_size
    }

    /// A conservative ceiling for initial settling. A working-set recommendation
    /// is a pressure signal, never a count of unallocated bytes. Leave room for
    /// map data and simultaneous lighting generations even before the first load.
    pub(crate) fn auto_quality_limits(&self, aa: AntiAliasing) -> (QualityLevel, TextureQuality) {
        const MIB: u64 = 1024 * 1024;
        let size = self.drawable_size;
        let targets = self.post.as_ref().map_or_else(
            || {
                super::postprocess::planned_bytes(
                    RenderScale::Native,
                    size,
                    aa,
                    super::lighting::receivers::View::main(&self.device),
                    false,
                )
            },
            |post| post.planned_attachment_bytes(RenderScale::Native, size, aa),
        );
        let limits = self.device.limits();
        let available = self.gpu_budget.limit.saturating_sub(targets);
        let world = self
            .resident_world_charge()
            .saturating_sub(self.receiver_history.bytes());
        // Native attachments already account for pixel count, AA, and
        // receiver storage. Reserve the installed world before grading the
        // remaining budget for a lighting transition.
        let headroom = available.saturating_sub(world);
        let constrained = available < 768 * MIB || headroom < available / 8;
        let hardware = matches!(
            self.adapter_info.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        );
        let full = hardware
            && self.anisotropy_supported()
            && self
                .device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY)
            && limits.max_bind_groups >= 6
            && limits.max_texture_array_layers >= 512
            && limits.max_storage_buffer_binding_size >= 256 * MIB;
        let level = if constrained || size.is_empty() || !hardware {
            QualityLevel::Low
        } else if full && headroom >= 3072 * MIB {
            QualityLevel::Ultra
        } else if full && headroom >= 2048 * MIB {
            QualityLevel::High
        } else {
            QualityLevel::Medium
        };
        let textures = if constrained {
            TextureQuality::LowMemory
        } else if full && available >= 3072 * MIB {
            TextureQuality::Ultra
        } else {
            TextureQuality::Standard
        };
        logging::info(format_args!(
            "[auto-quality] drawable={}x{} targets={targets} world={world} budget={} working_set={:?} full_path={full} ceiling={level:?} textures_max={textures:?}",
            size.width, size.height, self.gpu_budget.limit, self.gpu_budget.working_set,
        ));
        (level, textures)
    }

    /// Check both installed and outstanding display generations before accepting a resize.
    pub fn check_drawable_admission(&self, size: DrawableSize) -> Result<(), String> {
        self.check_attachment_admission(size, self.anti_aliasing_requested)
    }

    fn check_attachment_admission(
        &self,
        size: DrawableSize,
        aa: AntiAliasing,
    ) -> Result<(), String> {
        validate_drawable(size, self.device.limits().max_texture_dimension_2d)?;
        if size.is_empty() {
            return Ok(());
        }
        let Some(post) = self.post.as_ref() else {
            return Ok(());
        };
        let charge_for = |level| {
            let planned = post.planned_attachment_bytes(level, size, aa);
            let depth = if self.tool_visible() {
                super::postprocess::target_bytes(
                    crate::engine::render::common::framebuffer::scene_target_size(level, size),
                    super::surface::DEPTH_FORMAT,
                )
            } else {
                0
            };
            planned.saturating_add(depth)
        };
        let pending_scale = self
            .prepared_install
            .as_ref()
            .map_or(self.graphics_requested.scale, |pending| {
                pending.graphics.scale
            });
        let post_charge = charge_for(self.graphics_applied.scale)
            .max(charge_for(pending_scale))
            .max(
                post.attachment_bytes()
                    .saturating_add(self.retained_tool_depth_bytes()),
            );
        let evictable = self
            .receiver_history
            .bytes()
            .saturating_add(self.retiring_history_bytes);
        let current_mirror = self
            .live_planar_bytes()
            .saturating_add(self.retiring_planar_bytes);
        let mirror_delta = self
            .reflections
            .planar_quality(self.lighting_quality)
            .map_or(0, |tier| {
                super::reflections::planar_bytes(planar_size_for(size, tier), self.capture_view)
                    .saturating_sub(PLANAR_RESERVE)
                    .saturating_sub(current_mirror.saturating_sub(PLANAR_RESERVE))
            });
        let total = self
            .resident_world_charge()
            .saturating_sub(evictable)
            .saturating_add(self.pending_world_charge())
            .saturating_add(post_charge)
            .saturating_add(self.retained_frozen_bytes())
            .saturating_add(mirror_delta);
        let limit = self.gpu_budget.limit;
        if total > limit {
            return Err(format!(
                "Display drawable {}x{} refused by the map GPU budget ({total} > {limit} charged bytes)",
                size.width, size.height
            ));
        }
        Ok(())
    }

    /// Record a new physical size. Zero-sized windows wait for restoration.
    pub fn set_drawable_size(&mut self, size: DrawableSize) -> bool {
        if self.drawable_size == size {
            return false;
        }
        self.release_receiver_history();
        self.drawable_size = size;
        self.needs_configure = true;
        self.invalidate_frame();
        if let Err(error) = validate_drawable(size, self.device.limits().max_texture_dimension_2d) {
            self.mark_fatal(error);
        }
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("drawable-changed");
        true
    }

    /// A frame and its HUD can only be replayed against the resources and size
    /// they were rendered with. Retiring them also releases a held swapchain
    /// image before a resize, install or fatal-device shutdown.
    fn invalidate_frame(&mut self) {
        self.pending_frame = None;
        self.last_frame = None;
        self.last_ui.clear();
    }

    /// Applies the player presentation preference and releases disabled resources.
    pub fn set_blood_enabled(&mut self, enabled: bool) {
        self.blood.set_enabled(enabled);
        if !enabled {
            self.blood_gpu = None;
        }
    }
    pub fn clear_blood(&mut self) {
        self.blood.clear();
        self.blood_gpu = None;
        self.pistol_gpu = None;
    }
    pub fn emit_blood(&mut self, request: crate::engine::render::common::blood::BloodEmission) {
        self.blood.emit(request);
    }
    pub fn pistol_impact(
        &mut self,
        origin: glam::Vec3,
        segment: glam::Vec3,
        ignored: &str,
        fallback_segment: impl FnOnce() -> glam::Vec3,
    ) -> Option<crate::engine::render::ShotImpact> {
        let world = self.world_surfaces.as_deref();
        let ray = world.map_or_else(fallback_segment, |_| segment);
        let mut impact = self.blood.pistol_impact(
            crate::engine::render::common::blood::SurfaceFrame {
                characters: &self.characters,
                dynamic: &self.dynamic,
                world,
            },
            origin,
            ray,
            ignored,
        )?;
        impact.item_key = impact.dynamic.and_then(|id| {
            self.runtime_objects
                .iter()
                .find_map(|(&key, object)| (object.id == id).then_some(key))
        });
        Some(impact)
    }

    pub fn pistol_static_entity(&self, impact: &crate::engine::render::ShotImpact) -> Option<&str> {
        crate::engine::render::common::blood::StaticPistolTarget::at_impact(
            &self.pistol_static_targets,
            impact.world_triangle?,
        )
    }
    #[must_use]
    pub const fn pistol_mark_count(&self) -> usize {
        self.blood.pistol_mark_count()
    }
    #[must_use]
    pub fn pistol_diagnostics(&self) -> serde_json::Value {
        self.blood
            .pistol_diagnostics(&self.characters, &self.dynamic)
    }

    fn create_pistol_decal_gpu(&mut self) -> Result<super::effects::WgpuBlood, String> {
        use crate::engine::materials::{ResolvedTexture, TextureOrigin, load_image_relative};
        let relative = crate::engine::rules::pistol::IMPACT_TEXTURE;
        let root = crate::engine::assets::resolve_asset_root().ok_or("Asset root unavailable")?;
        let image = load_image_relative(&root, relative)?;
        let texture = ResolvedTexture {
            key: relative.to_string(),
            origin: TextureOrigin::Catalog,
            class: crate::engine::quality::TextureClass::DecalSheet,
            image: Arc::new(image),
        };
        self.refresh_runtime_image_admission();
        let (_, loaded) = self.textures.get_or_upload(
            &self.device,
            &self.queue,
            &texture,
            super::texture::TextureSemantic::BaseColorDisplay,
            self.texture_quality,
        );
        Ok(super::effects::WgpuBlood::new(&self.device, loaded))
    }
    #[must_use]
    pub fn blood_diagnostics(&self) -> serde_json::Value {
        let mut result = self.blood.diagnostics();
        if let Some(fields) = result.as_object_mut() {
            drop(
                fields.insert(
                    "attachments".into(),
                    self.blood
                        .attachment_diagnostics(&self.characters, &self.dynamic),
                ),
            );
        }
        result
    }
    #[must_use]
    pub const fn dynamic_scene(&self) -> &DynamicScene {
        &self.dynamic
    }

    /// Player footprint shares the live controller's feet/eye, including crouch.
    pub fn update_water_player(&mut self, eye: glam::Vec3, feet: f32) {
        self.water_interactions
            .player(eye, feet, self.animation_seconds);
    }

    /// Advances the dynamic scene and the emission-animation clock.
    ///
    /// Publish each current transform to gameplay visibility and GPU scene data.
    pub fn update_dynamic(&mut self, delta_seconds: f32) -> DynamicUpdate {
        if self.check_device_lost() {
            return DynamicUpdate::default();
        }
        self.advance_runtime_dynamic();
        if delta_seconds.is_finite() && delta_seconds > 0.0 {
            self.animation_seconds += delta_seconds;
        }
        // Floats follow the same absolute clock as the water surface.
        let _update_stats = self.dynamic.update_floats(self.animation_seconds);
        self.water_interactions.advance(
            self.animation_seconds,
            delta_seconds,
            self.dynamic.drain_water_motion(),
        );
        // Ambient effects ride the same absolute clock: a particle's pose is a
        // pure function of it, so this only records the time and reports which
        // emitters advanced. Their billboards are synced in `render_scene`,
        // where the frame's camera exists.
        let _update_stats_2 = self.effects.update(self.animation_seconds);
        self.blood_delta = delta_seconds;
        let lighting_started = cpu_trace_start(self.animation_seconds);
        let update = self.sync_dynamic_visibility(delta_seconds);
        self.update_caustics();
        cpu_trace_finish("dynamic_lighting", lighting_started);
        let upload_started = cpu_trace_start(self.animation_seconds);
        let environment = self.level_environment();
        if let Some(dynamic) = self.world_dynamic.as_mut() {
            dynamic.sync_geometry(&self.queue, &self.dynamic, &environment);
        }
        cpu_trace_finish("dynamic_upload", upload_started);
        update
    }

    fn sync_dynamic_visibility(&mut self, delta_seconds: f32) -> DynamicUpdate {
        let update = self.dynamic.update(delta_seconds);
        match self.dynamic_visibility.sync(&self.dynamic) {
            Ok(_) => self.dynamic_visibility_error = None,
            Err(error) => {
                logging::warn_once(
                    "movable-visibility",
                    format!("[visibility] movable geometry unavailable: {error}"),
                );
                self.dynamic_visibility_error = Some(error);
            }
        }
        update
    }

    /// Invalid values are refused without replacing a valid current beam.
    pub fn set_flashlight(
        &mut self,
        light: Option<crate::engine::render::common::Flashlight>,
    ) -> bool {
        if light.is_some_and(|candidate| !candidate.is_well_formed()) {
            return false;
        }
        self.flashlight = light;
        true
    }

    /// Replaces the peer's visible beam; it never owns the local shadow target.
    pub fn set_remote_flashlight(
        &mut self,
        light: Option<crate::engine::render::common::Flashlight>,
    ) -> bool {
        if light.is_some_and(|candidate| !candidate.is_well_formed()) {
            return false;
        }
        self.remote_flashlight = light;
        true
    }

    /// Updates focused-water radiance independently of diffuse power.
    pub fn set_caustics_source(
        &mut self,
        id: &str,
        on: Option<bool>,
        intensity: Option<f32>,
        color: Option<[f32; 3]>,
    ) -> bool {
        self.live
            .as_mut()
            .is_some_and(|live| live.set_focus(id, on, intensity, color))
    }

    fn update_caustics(&mut self) {
        self.caustics
            .update(&self.queue, self.animation_seconds, || {
                self.flashlight.is_some()
                    || self.remote_flashlight.is_some()
                    || self
                        .live
                        .as_ref()
                        .is_some_and(super::lighting::Lighting::water_lit)
            });
    }

    /// Updates the installed water's independent colour and motion controls.
    pub fn set_caustics_water(
        &mut self,
        index: usize,
        tint: Option<[f32; 3]>,
        speed: Option<f32>,
        strength: Option<f32>,
    ) -> bool {
        self.caustics
            .set_water(index, tint, speed, strength, &self.queue)
    }

    /// Current source and receiver state for explicit developer captures.
    #[must_use]
    pub fn caustics_diagnostics(&self) -> serde_json::Value {
        self.caustics.diagnostics()
    }

    #[must_use]
    pub fn light_transmittance(
        &mut self,
        from: [f32; 3],
        to: [f32; 3],
        excluded: Option<DynamicId>,
    ) -> f32 {
        WorldVisibilityBatch::new(self).transmittance(from, to, excluded)
    }

    /// Shares current visibility across source placement and receiver anchors
    /// without allowing the callback to mutate the renderer scene mid-batch.
    pub(crate) fn update_flashlight(
        &mut self,
        attachment: Option<(glam::Vec3, glam::Vec3, glam::Vec3)>,
        observe: impl FnOnce(&mut dyn FnMut(&str, glam::Vec3) -> f32),
    ) {
        let (mut world, beam, characters, cache) = WorldVisibilityBatch::split(self);
        let candidate = attachment.map(|(eye, forward, right)| {
            camera_attached_light(eye, forward, right, |from, to| {
                world.transmittance(from.to_array(), to.to_array(), None)
            })
        });
        if candidate.is_none_or(Flashlight::is_well_formed) {
            *beam = candidate;
        }
        let mut posed = None;
        observe(&mut |id, anchor| {
            let Some(light) = *beam else {
                return 0.0;
            };
            let point = anchor.to_array();
            let incident = light.illumination(point);
            if incident <= 0.0 {
                return 0.0;
            }
            let from = light.position.to_array();
            let throughput = world.transmittance(from, point, None);
            if throughput <= 0.0 {
                return 0.0;
            }
            let blockers = posed.get_or_insert_with(|| {
                cache.batch(
                    characters
                        .characters()
                        .iter()
                        .chain(characters.runtime_characters())
                        .filter(|character| character.casts_flashlight_shadow())
                        .map(|character| (character.blood_identity(), character)),
                    |character| PosedBlocker {
                        asset: std::ptr::from_ref(character.asset().as_ref()).addr(),
                        instance: character.instance_id(),
                        opacity: character.opacity(),
                        revision: character.animator().revision(),
                        bounds: character.world_bounds(),
                        model: character.transform(),
                        appearance: character.albedo_revision(),
                    },
                )
            });
            incident
                * throughput
                * cache.transmittance(
                    blockers,
                    crate::engine::render::common::light_transport::character_visibility_scene,
                    from,
                    point,
                    Some(id),
                )
        });
    }

    fn prepare_shadows(&mut self, frame: &super::world::WorldFrame) -> bool {
        let Some(live) = self.live.as_mut() else {
            return false;
        };
        if !live.prepare(
            &self.queue,
            frame,
            &self.dynamic_visibility,
            &self.characters,
            self.world_characters.as_ref(),
            self.flashlight_shadow.as_mut(),
        ) {
            return false;
        }
        if super::world::WorldFrame::occlusion_enabled()
            && let Some(world) = &mut self.world
        {
            live.atlas.cull(&mut world.occluders);
        }
        if self.shadow_pipeline.is_none() {
            self.shadow_pipeline = Some(
                self.flashlight_pipeline
                    .as_ref()
                    .or_else(|| {
                        self.flashlight_shadow
                            .as_ref()
                            .map(|shadow| &shadow.pipeline)
                    })
                    .map_or_else(
                        || {
                            WorldPipeline::shadow(
                                &self.device,
                                self.textures.layout(),
                                &self.material_layout,
                                &self.environment_layout,
                            )
                        },
                        |pipeline| pipeline.fork(&self.device),
                    ),
            );
        }
        true
    }

    fn encode_shadows(&self, encoder: &mut wgpu::CommandEncoder, frame: &super::world::WorldFrame) {
        let (
            Some(live),
            Some(pipeline),
            Some(geometry),
            Some(textures),
            Some(materials),
            Some(environment),
        ) = (
            self.live.as_ref(),
            self.shadow_pipeline.as_ref(),
            self.world.as_ref(),
            self.world_textures.as_ref(),
            self.world_materials.as_ref(),
            self.environment.as_ref(),
        )
        else {
            return;
        };
        let inputs = super::world::WorldEncodeInputs {
            handheld: false,
            visibility: None,
            refraction: false,
            geometry,
            textures,
            materials,
            environment: environment.bind_group(),
            props: self.world_props.as_ref(),
            dynamic: self.world_dynamic.as_ref(),
            characters: self.world_characters.as_ref(),
            capture_plane: None,
            filtering: self.filtering,
            frame,
            cull: true,
        };
        let _draws = live
            .atlas
            .encode(&self.device, encoder, &self.gpu_timer, pipeline, inputs);
        if let Some(next) = live.next_atlas() {
            let _prefill_draws =
                next.encode(&self.device, encoder, &self.gpu_timer, pipeline, inputs);
        }
    }

    fn prepare_flashlight_shadow(&mut self) {
        let Some(light) = self.flashlight else {
            return;
        };
        let edge = super::flashlight::shadow_edge(self.lighting_quality, self.drawable_size.height);
        if self.flashlight_shadow.is_none() {
            let pipeline = self.flashlight_pipeline.take().unwrap_or_else(|| {
                WorldPipeline::shadow(
                    &self.device,
                    self.textures.layout(),
                    &self.material_layout,
                    &self.environment_layout,
                )
            });
            self.flashlight_shadow = Some(super::flashlight::FlashlightShadow::new(
                &self.device,
                pipeline,
                light,
                edge,
            ));
        }
        let Some(shadow) = self.flashlight_shadow.as_mut() else {
            return;
        };
        shadow.ensure_edge(&self.device, edge);
        shadow.aim(light);
        shadow.pipeline.upload_camera(
            &self.queue,
            super::world::CameraUniform::new(shadow.frame.view_projection, shadow.frame.eye),
        );
    }

    /// Receiver targets can outlive the world or a lighting preset. Release
    /// every pass's bindings as soon as its backing storage changes.
    fn visibility_replaced(&mut self) {
        self.release_receiver_history();
        self.static_visibility_revision = self.static_visibility_revision.wrapping_add(1);
    }

    fn release_receiver_bindings(&self) {
        for paths in [
            self.post.as_ref().and_then(PostProcess::paths),
            self.reflection_targets.paths.as_ref(),
            self.reflection_targets
                .planar()
                .and_then(|p| p.paths.as_ref()),
        ]
        .into_iter()
        .flatten()
        {
            paths.release_bindings();
        }
    }

    fn bind_lighting_visibility(&mut self) {
        let (view, shadow_edge) = self
            .flashlight_shadow
            .as_ref()
            .map_or((&self.static_visibility.fallback_depth, 0), |shadow| {
                (&shadow.view, shadow.edge)
            });
        let key = (
            self.static_visibility_revision,
            shadow_edge,
            self.static_visibility.posed.generation,
        );
        for pipeline in [
            &mut self.world_pipeline,
            &mut self.receiver_pipeline,
            &mut self.capture_receiver_pipeline,
            &mut self.scene_pipeline,
            &mut self.emissive_pipeline,
            &mut self.capture_pipeline,
        ]
        .into_iter()
        .flatten()
        {
            pipeline.bind_lighting_visibility(&self.device, view, &self.static_visibility, key);
        }
        for pipeline in [
            &mut self.decal_pipeline,
            &mut self.decal_scene_pipeline,
            &mut self.decal_reflection_pipeline,
        ]
        .into_iter()
        .flatten()
        {
            pipeline.bind_lighting_visibility(&self.device, view, &self.static_visibility, key);
        }
    }

    fn encode_flashlight_shadow(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let (Some(shadow), Some(world), Some(textures), Some(materials), Some(environment)) = (
            self.flashlight_shadow.as_mut(),
            self.world.as_mut(),
            self.world_textures.as_ref(),
            self.world_materials.as_ref(),
            self.environment.as_ref(),
        ) else {
            return;
        };
        if super::world::WorldFrame::occlusion_enabled() {
            shadow.frame.occlusion =
                world
                    .occluders
                    .shadow_view(shadow.frame.view_projection, shadow.edge, false);
        }
        let checkpoint = self.gpu_timer.pass_checkpoint();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("places-flashlight-visibility"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &shadow.view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: self.gpu_timer.pass_writes("flashlight_visibility"),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        let totals = shadow.pipeline.encode(
            &mut pass,
            super::world::WorldEncodeInputs {
                handheld: true,
                visibility: None,
                refraction: false,
                geometry: world,
                textures,
                materials,
                environment: environment.bind_group(),
                props: self.world_props.as_ref(),
                dynamic: self.world_dynamic.as_ref(),
                characters: self.world_characters.as_ref(),
                capture_plane: None,
                filtering: self.filtering,
                frame: &shadow.frame,
                cull: true,
            },
        );
        drop(pass);
        shadow.valid = true;
        self.gpu_timer
            .record_pass_draws(checkpoint, totals.draw_calls);
    }

    /// The installed catalog's reusable physics profile for a rigid prop.
    ///
    /// This cold metadata lookup clones the bounded profile without disk reads
    /// or model decoding; frame updates retain their existing item state.
    #[must_use]
    pub fn rigid_runtime_model_physics(
        &self,
        id: &str,
    ) -> Option<crate::engine::physics::config::PhysicsDef> {
        self.prop_catalog.assets().get(id)?.physics.clone()
    }

    /// Resolve a bounded rigid catalog prop through the existing asset cache.
    /// No file-path fallback, animated bind pose or morph model is accepted here.
    pub fn rigid_runtime_model_bounds(&mut self, id: &str) -> Result<([f32; 3], [f32; 3]), String> {
        crate::engine::props::rigid_model_bounds(
            &mut self.prop_assets,
            self.prop_catalog.assets(),
            id,
        )
    }

    /// Shared decoded bounds and pose capability for catalog-based visuals.
    pub fn runtime_model_info(
        &mut self,
        id: &str,
    ) -> Result<crate::engine::render::RuntimeModelInfo, String> {
        let entry = self
            .prop_catalog
            .assets()
            .get(id)
            .ok_or_else(|| format!("Unknown catalog ID `{id}`."))?;
        if !entry.is_placeable() {
            return Err(format!("`{id}` is not a placeable model."));
        }
        let path = entry
            .model
            .as_deref()
            .ok_or_else(|| format!("`{id}` has no runtime model."))?;
        let asset = self.prop_assets.resolve(path)?;
        let bounds = asset
            .model
            .bounds()
            .ok_or_else(|| "Model has no usable bounds.".to_string())?;
        let [x0, y0, z0] = bounds.0;
        let [x1, y1, z1] = bounds.1;
        let extent = glam::Vec3::new(x1 - x0, y1 - y0, z1 - z0);
        if !glam::Vec3::from(bounds.0).is_finite()
            || !glam::Vec3::from(bounds.1).is_finite()
            || !extent.is_finite()
            || extent.min_element() <= 0.0
            || extent.max_element() > 100.0
        {
            return Err(
                "Models need positive finite bounds no larger than 100 m per axis.".to_string(),
            );
        }
        let animated = asset.model.is_animatable();
        if animated && crate::engine::render::CharacterAnimator::new(&asset.model).is_none() {
            return Err(format!("`{id}` has no poseable rig."));
        }
        Ok(crate::engine::render::RuntimeModelInfo { bounds, animated })
    }

    /// Spawns one runtime entity's model as a dynamic object.
    ///
    /// `key` is the engine's stable runtime token: spawning with a live key
    /// despawns the object that key held first, so a respawn replaces rather
    /// than accumulates, and the key's new object can then be moved with
    /// [`Self::set_runtime_transform`] and re-materialed with
    /// [`Self::set_runtime_emission`]. `model` is a catalogue registry id
    /// (such as `core:crate`) or a direct model path; it resolves through the
    /// same catalogue and asset cache the placed-prop and floating paths use.
    ///
    /// Returns `false` when the model cannot be resolved or the scene's object
    /// or mesh budget is exhausted. An unresolvable model is reported once per
    /// model path, exactly like the static prop fallback; this never panics.
    pub fn spawn_runtime_model(
        &mut self,
        key: u64,
        model: &str,
        position: [f32; 3],
        yaw_degrees: f32,
        scale: f32,
    ) -> bool {
        self.spawn_runtime_model_inner(
            key,
            model,
            position,
            RuntimePlacement::Yaw(yaw_degrees),
            scale,
            true,
        )
    }

    pub(in crate::engine::render) fn spawn_runtime_instance(
        &mut self,
        key: u64,
        instance: crate::engine::render::RuntimeInstance<'_>,
    ) -> bool {
        self.spawn_runtime_model_inner(
            key,
            instance.model,
            instance.position,
            RuntimePlacement::Installed(instance),
            instance.scale,
            true,
        )
    }

    fn runtime_source(
        &mut self,
        model: &str,
    ) -> Option<Arc<crate::engine::props::LoadedPropAsset>> {
        let path = self
            .prop_catalog
            .get(model)
            .model
            .filter(|path| !path.is_empty());
        let resolved = path.as_deref().unwrap_or(model);
        match self.prop_assets.resolve(resolved) {
            Ok(asset) => Some(asset),
            Err(error) => {
                self.prop_assets.report_failure(resolved, &error);
                None
            }
        }
    }

    fn spawn_runtime_model_inner(
        &mut self,
        key: u64,
        model: &str,
        position: [f32; 3],
        rotation: RuntimePlacement<'_>,
        scale: f32,
        upload: bool,
    ) -> bool {
        let _work = crate::engine::perf::workload::span("spawn_model", 1);
        if self.check_device_lost() || self.prepared_install.is_some() {
            return false;
        }
        let asset = if let RuntimePlacement::Installed(instance) = rotation {
            Arc::clone(instance.asset)
        } else if let Some(asset) = self.runtime_source(model) {
            asset
        } else {
            return false;
        };
        let replacing = self.runtime_objects.get(&key).map(|current| current.id);
        let (yaw, pose, occludes) = match rotation {
            RuntimePlacement::Yaw(yaw) => (yaw, None, true),
            RuntimePlacement::Pose {
                rotation: pose,
                occludes,
            } => (0.0, Some(pose), occludes),
            RuntimePlacement::Display(pose) => (0.0, Some(pose), true),
            RuntimePlacement::Installed(instance) => {
                (0.0, Some(instance.rotation), instance.occludes)
            }
        };
        let Some(mut candidate) = self
            .dynamic
            .prepare_model_spawn(&asset, replacing, position, yaw, pose, scale)
        else {
            return false;
        };
        let meshes = self
            .dynamic
            .objects()
            .iter()
            .filter(|object| Some(object.id()) != replacing)
            .map(DynamicObject::mesh)
            .chain(std::iter::once(candidate.mesh()));
        let plan = match GeometryUpload::plan_meshes(
            meshes,
            self.world_dynamic.as_ref(),
            self.device.limits().max_buffer_size,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                logging::warn(error);
                return false;
            }
        };
        if upload {
            self.release_receiver_history();
        }
        let total = self.runtime_geometry_total(&plan);
        let limit = self.gpu_budget.limit;
        if total > limit && plan.destination_bytes() != 0 {
            let retained_draw = replacing.is_some_and(|id| {
                self.world_dynamic
                    .as_ref()
                    .is_some_and(|gpu| gpu.has_visible_draw(id))
            });
            logging::warn(format!(
                "[map-budget-dynamic] runtime spawn refused: key={key} replacing={} retained_draw={retained_draw} destination={} total={total} limit={limit}; live membership unchanged",
                replacing.is_some(),
                plan.destination_bytes(),
            ));
            return false;
        }
        let now = self
            .resident_world_charge()
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(self.pending_world_charge());
        let base = total
            .max(now)
            .saturating_sub(self.textures.runtime_extra_bytes());
        let sources =
            Self::model_texture_sources(&asset.model, self.texture_quality, &mut self.textures);
        if let Err(error) = self.prepare_runtime_sources_with_base(&sources, base) {
            self.refresh_runtime_image_admission();
            logging::warn(error);
            return false;
        }
        // No fallible membership operation remains. Keep this reservation
        // through batched calls and the upload fence so another request can't
        // spend the admitted destination bytes before the GPU sees them.
        self.reserve_runtime_geometry(plan);
        candidate.occludes = occludes;
        candidate.receives_impacts = !matches!(
            rotation,
            RuntimePlacement::Display(_) | RuntimePlacement::Installed(_)
        );
        let id = self.dynamic.commit_model_spawn(candidate, replacing);
        let slot = self.dynamic.len().saturating_sub(1);
        let _previous_value = self.runtime_objects.insert(key, RuntimeObject { id, slot });
        if let Some(orientation) = pose {
            self.effects.set_globe_pose(key, position, orientation);
        }
        if let Some(tint) = self.prop_catalog.tint(model) {
            let _tint_applied = self.dynamic.set_albedo_tint(id, tint);
        }
        if upload {
            self.upload_dynamic();
        }
        true
    }

    /// Publishes the final live set before the frame advances. The closure
    /// can validate and roll back each individual edit before this upload.
    pub(in crate::engine::render) fn with_runtime_model_batch<T>(
        &mut self,
        update: impl FnOnce(&mut RuntimeModelBatch<'_>) -> T,
    ) -> T {
        let mut batch = RuntimeModelBatch {
            renderer: self,
            membership_changed: false,
        };
        let result = update(&mut batch);
        if batch.membership_changed {
            batch.renderer.upload_dynamic();
        }
        result
    }

    /// Spawns an authored prop through the shared runtime model cache.
    ///
    /// `position` is the prop's world-space model origin, including its resolved
    /// floor height and authored vertical offset. The level's catalog resolves
    /// `prop.model`; authored yaw/pitch/roll and uniform scale are retained. Runtime keys
    /// and poses survive a graphics rebuild of the same installed level.
    pub fn spawn_runtime_prop(
        &mut self,
        key: u64,
        prop: &crate::engine::level::PropDef,
        position: [f32; 3],
    ) -> bool {
        self.spawn_runtime_model_inner(
            key,
            &prop.model,
            position,
            RuntimePlacement::Pose {
                rotation: prop.orientation().to_array(),
                occludes: prop.occludes,
            },
            prop.scale,
            true,
        )
    }

    /// Installs an authored group before publishing its dynamic GPU snapshot.
    /// A failed member still publishes earlier changes, matching individual spawns.
    pub fn spawn_runtime_props(
        &mut self,
        props: &[(u64, &crate::engine::level::PropDef, [f32; 3])],
    ) -> Result<(), usize> {
        let mut timer = crate::engine::perf::loading::StageTimer::new("runtime-props");
        let outcome = props
            .iter()
            .enumerate()
            .try_for_each(|(index, (key, prop, position))| {
                if self.spawn_runtime_model_inner(
                    *key,
                    &prop.model,
                    *position,
                    RuntimePlacement::Pose {
                        rotation: prop.orientation().to_array(),
                        occludes: prop.occludes,
                    },
                    prop.scale,
                    false,
                ) {
                    Ok(())
                } else {
                    Err(index)
                }
            });
        timer.step("neutral-spawns");
        if outcome
            .as_ref()
            .map_or_else(|index| *index > 0, |()| !props.is_empty())
        {
            self.upload_dynamic();
        }
        timer.step("gpu-upload");
        outcome
    }

    /// Despawns the runtime object a key spawned, if it is still live.
    ///
    /// Returns whether the key held a live object. The GPU side is re-uploaded
    /// without it, so the object stops drawing on the next frame. Doors and
    /// demonstration objects are not addressed by runtime keys and are never
    /// touched.
    pub fn despawn_runtime_model(&mut self, key: u64) -> bool {
        self.despawn_runtime_models(&[key]) != 0
    }

    /// Removes a group and publishes its GPU membership only once.
    pub fn despawn_runtime_models(&mut self, keys: &[u64]) -> usize {
        let removed = self.remove_runtime_models(keys);
        if removed > 0 {
            self.upload_dynamic();
        }
        removed
    }

    fn remove_runtime_models(&mut self, keys: &[u64]) -> usize {
        if self.check_device_lost() {
            return 0;
        }
        let mut removed = 0usize;
        for key in keys {
            self.effects.set_globe_visible(*key, false);
            if let Some(object) = self.runtime_objects.remove(key) {
                removed = removed.saturating_add(usize::from(self.dynamic.despawn(object.id)));
            }
        }
        removed
    }

    /// Moves a live runtime object to `position`, yawed by `yaw_degrees` about
    /// its own model axis.
    ///
    /// The object keeps the mesh, scale and material it spawned with, and the
    /// write costs no geometry work: it lands in the neutral transform and the
    /// frame's [`Self::update_dynamic`] sync publishes it through the object's
    /// environment uniform. Returns whether the key held a live object and the
    /// transform was accepted (a non-finite position or yaw is refused, like
    /// every other dynamic transform).
    pub fn set_runtime_transform(
        &mut self,
        key: u64,
        position: [f32; 3],
        yaw_degrees: f32,
    ) -> bool {
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        let Some(scale) = self.dynamic.get(id).map(DynamicObject::scale) else {
            return false;
        };
        self.dynamic.set_transform(id, position, yaw_degrees, scale)
    }

    /// Sets a live runtime model's rigid-body pose while preserving its scale.
    ///
    /// `orientation` uses quaternion `[x, y, z, w]` order and is normalized.
    /// Invalid poses or missing keys return `false` without changing the object.
    /// The next dynamic update publishes model, bounds and lighting uniforms;
    /// this call neither reloads assets nor uploads geometry.
    pub fn set_runtime_model_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        if !self.dynamic.set_pose(id, position, orientation) {
            return false;
        }
        self.effects.set_globe_pose(key, position, orientation);
        true
    }

    /// Replicated attachments use the existing mesh. Normal physics publication
    /// still updates the shot receiver beneath the displayed transform.
    pub(crate) fn pose_replica(
        &mut self,
        key: u64,
        pose: crate::engine::scene::ReplicaPose,
    ) -> bool {
        use crate::engine::scene::ReplicaPose;
        let Some(RuntimeObject { id, slot }) = self.runtime_objects.get_mut(&key) else {
            return false;
        };
        if !self.dynamic.pose_replica(*id, slot, pose) {
            return false;
        }
        match pose {
            ReplicaPose::Carried(matrix) => {
                let (_, rotation, position) = matrix.to_scale_rotation_translation();
                self.effects
                    .set_globe_pose(key, position.to_array(), rotation.to_array());
                self.effects.set_globe_visible(key, true);
            }
            ReplicaPose::Retired => self.effects.set_globe_visible(key, false),
            ReplicaPose::Physical => {
                if let Some(object) = self.dynamic.get(*id) {
                    self.effects.set_globe_pose(
                        key,
                        object.translation(),
                        object.base_rotation().to_array(),
                    );
                    self.effects.set_globe_visible(key, object.visible());
                }
            }
            ReplicaPose::Tool(_) => {}
        }
        true
    }

    /// Hides or restores a retained runtime model without reloading resources.
    ///
    /// Hidden models keep their key and scene budget, but do not draw, cast
    /// movable shadows or receive lighting updates. The next dynamic update
    /// refreshes the shared visibility resource and restored lighting.
    pub fn set_runtime_model_visible(&mut self, key: u64, visible: bool) -> bool {
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        if !self.dynamic.set_visible(id, visible) {
            return false;
        }
        self.effects.set_globe_visible(key, visible);
        if let Some(gpu) = self.world_dynamic.as_mut() {
            // During a batched edit neutral slots can be ahead of GPU slots.
            let _visibility_set = gpu.set_object_visible(id, visible);
        }
        true
    }

    /// Publishes an interpolated prop or player attachment through its cached
    /// slot. Recovery and scripted edits keep using the unconditional setters.
    pub(in crate::engine::render) fn publish_visible_model_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        let Some(RuntimeObject { id, slot }) = self.runtime_objects.get_mut(&key) else {
            return false;
        };
        let Some(pose_accepted) =
            self.dynamic
                .publish_visible_pose(*id, slot, position, orientation)
        else {
            return false;
        };
        // Globe shell movement and its local flake transform are separate.
        // Keep forwarding accepted poses and visibility even when the shell
        // has not changed, without touching the independently animated clock.
        self.effects.set_globe_visible(key, true);
        if let Some(gpu) = self.world_dynamic.as_mut() {
            gpu.restore_object_visibility_at(*id, *slot);
        }
        if pose_accepted {
            self.effects.set_globe_pose(key, position, orientation);
        }
        pose_accepted
    }

    /// Read-only pose, sampled HDR and published uniform data for one runtime key.
    /// Allocates only on an explicit diagnostic call and performs no GPU readback.
    #[must_use]
    pub fn runtime_model_lighting_snapshot(&self, key: u64) -> Option<serde_json::Value> {
        let id = self.runtime_objects.get(&key)?.id;
        let (slot, object) = self
            .dynamic
            .objects()
            .iter()
            .enumerate()
            .find(|(_, object)| object.id() == id)?;
        let assets = self.prop_assets.stats();
        let mut snapshot = object.diagnostic_lighting_snapshot();
        let fields = snapshot.as_object_mut()?;
        let _previous_key = fields.insert("key".to_string(), serde_json::json!(key));
        let _previous_published = fields.insert(
            "published".to_string(),
            self.world_dynamic
                .as_ref()
                .and_then(|gpu| gpu.diagnostic_lighting_snapshot(slot))
                .unwrap_or(serde_json::Value::Null),
        );
        let _previous_resources = fields.insert(
            "resources".to_string(),
            serde_json::json!({
                "geometry_revision": self.dynamic.revision(),
                "gpu": self.world_dynamic.as_ref().map(WgpuDynamic::stats),
                "visibility": self.dynamic_visibility.stats(),
                "visibility_revision": self.dynamic_visibility.revision(),
                "visibility_error": self.dynamic_visibility_error,
                "models_loaded": assets.models_loaded,
                "models_failed": assets.models_failed,
                "texture_bytes": assets.texture_bytes,
            }),
        );
        Some(snapshot)
    }

    /// Selects the emission scale of a live runtime object.
    ///
    /// This is the runtime material-variant effect: the scale multiplies
    /// whichever emission each of the object's primitives resolves (its own,
    /// or the object-wide override set through the neutral scene), so `0.0`
    /// switches the object's emission off and `1.0` restores it. The GPU
    /// materials receive only a changed emission-scale uniform. Returns
    /// whether the key held a live object and the scale was
    /// accepted; a non-finite or negative scale is refused.
    pub fn set_runtime_emission(&mut self, key: u64, scale: f32) -> bool {
        if self.check_device_lost() {
            return false;
        }
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        // Selecting the variant that is already live is not a material change:
        // report success without rebuilding every dynamic material. The
        // total-order comparison keeps a NaN from looking equal.
        let unchanged = self
            .dynamic
            .get(id)
            .is_some_and(|object| object.emission_scale().total_cmp(&scale).is_eq());
        if unchanged {
            return true;
        }
        if !self.dynamic.set_emission_scale(id, scale) {
            return false;
        }
        if let Some(dynamic) = self.world_dynamic.as_mut() {
            let _updated = dynamic.set_object_emission_scale(&self.queue, id, scale);
        }
        if let Some(live) = &mut self.live
            && let Some(object) = self.dynamic.get(id).filter(|object| object.visible())
        {
            live.probes
                .reflection_changes
                .invalidate(Some(object.world_bounds()));
        }
        true
    }

    /// Number of live runtime-spawned objects: the spawn budget's used slots.
    ///
    /// Doors and the washer-drum demonstration are not runtime-spawned and are
    /// not counted.
    #[must_use]
    pub fn runtime_spawn_count(&self) -> usize {
        self.runtime_objects.len()
    }

    /// Spawns the level's dynamic demonstration objects and uploads them.
    ///
    /// Releases map ownership while retaining the device, UI and drawable targets.
    pub fn unload_level(&mut self) {
        self.invalidate_frame();
        self.cancel_prepared_install();
        self.cancel_runtime_dynamic();
        self.drop_dynamic_geometry();
        self.runtime_dynamic_dirty = false;
        self.retiring_world_bytes = self
            .retiring_world_bytes
            .saturating_add(self.map_gpu_charge)
            .saturating_add(self.textures.runtime_extra_bytes())
            .saturating_add(self.light_bytes());
        self.map_gpu_charge = 0;
        self.world = None;
        self.world_props = None;
        self.world_textures = None;
        self.world_materials = None;
        self.decals = None;
        self.sky = None;
        self.environment = None;
        self.retained_build = None;
        self.pistol_static_targets.clear();
        self.water_interactions = super::water::Interactions::default();
        self.reset_refraction();
        self.installed_level = None;
        self.level_id = None;
        self.live = None;
        self.world_surfaces = None;
        self.clear_blood();
        self.static_visibility = super::lighting_visibility::StaticVisibility::new(&self.device);
        self.visibility_replaced();
        // Cached pipelines outlive the world. Detach their atlas, probe and
        // geometry views before fencing, even if no new scene is drawn.
        self.bind_lighting_visibility();
        self.world_dynamic = None;
        self.world_characters = None;
        self.world_effects = None;
        self.clear_actor_scenes();
        self.dynamic_visibility = DynamicVisibility::world();
        self.gameplay_visibility = DynamicVisibility::new();
        self.dynamic_visibility_error = None;
        self.effects = EffectScene::new();
        self.prop_assets = crate::engine::props::PropAssets::load_default();
        self.runtime_objects.clear();
        self.elevator_draws = crate::engine::render::common::elevators::Draws::default();
        self.electrical_panel_draws.clear();
        self.door_sources.clear();
        self.door_objects.clear();
        self.switchable_lights.clear();
        self.fixture_sheets.clear();
        self.material_animations = LevelEmissionAnimations::default();
        self.flashlight = None;
        self.remote_flashlight = None;
        self.flashlight_characters.clear();
        self.textures.finish_install_plan();
        self.textures.release_profile_textures();
        self.release_unloaded_frame_bindings();
        self.retire_planar();
        self.reflection_targets = ReflectionTargets::default();
        self.reflections.routing =
            crate::engine::render::common::reflections::ReflectionRouting::default();
        self.active_plane = None;
        self.active_probe = 0;
        self.reflection_passes = 0;
        self.animation_seconds = 0.0;
        self.level_stats = LevelBuildStats::default();
        self.render_stats = RenderStats::default();
        self.fog = LevelFog::global_only();
        self.fence_upload();
        #[cfg(feature = "visual-diagnostics")]
        {
            self.trace_gpu_resources("unload");
        }
    }

    fn release_unloaded_frame_bindings(&mut self) {
        self.caustics = super::caustics::Caustics::empty(&self.device, &self.textures);
        // Keep format-specific pipelines, but release every old-map caustics binding.
        // A same-format reload reuses these pipelines and their sheet layouts.
        for pipeline in [
            &mut self.decal_pipeline,
            &mut self.decal_reflection_pipeline,
            &mut self.decal_scene_pipeline,
        ]
        .into_iter()
        .flatten()
        {
            pipeline.bind_caustics(&self.device, &self.caustics, &self.textures);
        }
        for pipeline in [
            &mut self.world_pipeline,
            &mut self.capture_pipeline,
            &mut self.scene_pipeline,
            &mut self.emissive_pipeline,
        ]
        .into_iter()
        .flatten()
        {
            pipeline.release_frame_scratch();
        }
        if let Some(shadow) = self.flashlight_shadow.as_mut() {
            shadow.valid = false;
            shadow.pipeline.release_frame_scratch();
        }
    }

    /// Creates one spinning washer drum in front of
    /// every placed machine. Returns how many objects spawned.
    pub fn set_dynamic_demo(&mut self, level: &crate::engine::level::LevelDef) -> usize {
        if self.check_device_lost() {
            return 0;
        }
        self.dynamic.clear_all();
        self.elevator_draws.clear_instances();
        self.electrical_panel_draws.clear();
        // The wipe removed every runtime-spawned object with the scene; their
        // keys must not resolve to a new object later.
        self.runtime_objects.clear();
        self.door_objects.clear();
        // The wipe removed every door object too; respawn them from the
        // models the install already built, so a demonstration level keeps its
        // doors.
        self.spawn_doors();
        let spawned =
            self.dynamic
                .spawn_washer_drum_demo(level, &self.prop_catalog, &mut self.prop_assets);
        self.upload_dynamic();
        spawned
    }

    /// Builds and records the installed level's door models.
    ///
    /// Runs once per level install, where the resolved material table (and so
    /// every door texture) is available. Placement is resolved here too: the
    /// hinge's base height is the walkable floor under it, the same surface the
    /// physical collider uses.
    fn prepare_door_sources(
        level: &crate::engine::level::LevelDef,
        materials: &crate::engine::materials::MaterialTable,
    ) -> DoorSources {
        let mut sources = DoorSources::new();
        for def in &level.doors {
            let frame = level.door_frame(def);
            let Some(models) =
                crate::engine::render::common::doors::build_door_models(def, materials, frame)
            else {
                logging::warn(format!(
                    "[doors] `{}` has an unresolved door material; the leaf will not draw",
                    def.id
                ));
                continue;
            };
            let hinge = [def.x, def.base_y(level), def.z];
            if !hinge.iter().all(|value| value.is_finite()) {
                continue;
            }
            if models.leaf.bounds().is_none() || models.frame.bounds().is_none() {
                continue;
            }
            sources.push((
                DoorPlacement {
                    hinge,
                    yaw_degrees: def.rotation_degrees,
                },
                models,
            ));
        }
        sources
    }

    /// Spawns one frame object and one leaf object per installed door.
    ///
    /// Idempotent: any previous door objects are despawned first, so this can
    /// run after a scene wipe without duplicating anything.
    fn spawn_doors(&mut self) {
        Self::spawn_level_doors(
            &mut self.dynamic,
            &self.door_sources,
            &mut self.door_objects,
        );
    }

    fn spawn_level_doors(
        scene: &mut DynamicScene,
        door_sources: &DoorSources,
        door_objects: &mut Vec<DoorDraw>,
    ) {
        if door_sources.is_empty() {
            return;
        }
        if door_objects.len() == door_sources.len() {
            // Already spawned against the current scene.
            return;
        }
        for draw in door_objects.drain(..) {
            if let Some(id) = draw.frame {
                let _despawn_status = scene.despawn(id);
            }
            if let Some(id) = draw.leaf {
                let _despawn_status_2 = scene.despawn(id);
            }
        }
        for (index, (placement, models)) in door_sources.iter().enumerate() {
            let orientation = SpawnOrientation {
                base_rotation: glam::Quat::from_rotation_y(placement.yaw_degrees.to_radians()),
                spin_axis: [0.0, 1.0, 0.0],
            };
            let frame_key = format!("door:frame:{index}");
            let leaf_key = format!("door:leaf:{index}");
            let frame = scene
                .register_model(
                    &frame_key,
                    &models.frame,
                    models.textures.clone(),
                    &models.frame_alphas,
                )
                .and_then(|mesh| {
                    scene.spawn_registered(mesh, placement.hinge, orientation, 0.0, 1.0)
                });
            let leaf = scene
                .register_model(
                    &leaf_key,
                    &models.leaf,
                    models.textures.clone(),
                    &models.leaf_alphas,
                )
                .and_then(|mesh| {
                    scene.spawn_registered(mesh, placement.hinge, orientation, 0.0, 1.0)
                });
            door_objects.push(DoorDraw {
                frame,
                leaf,
                leaf_hidden: false,
            });
        }
    }

    /// Republishes every door leaf's angle from the gameplay state.
    ///
    /// Called once per frame after movement and actions; the drawn slab and the
    /// physical collider both read [`crate::engine::door::DoorRuntime::angle`], so the
    /// two can never disagree. A still door writes the same transform it
    /// already has, which the environment uniform comparison skips.
    pub fn sync_doors(&mut self, doors: &crate::engine::door::Doors) {
        if self.door_objects.is_empty() || doors.is_empty() {
            return;
        }
        for (slot, door) in doors.iter().enumerate() {
            let Some(draw) = self.door_objects.get_mut(slot) else {
                continue;
            };
            let Some(leaf) = draw.leaf else {
                continue;
            };
            let visible = door.has_leaf();
            if draw.leaf_hidden == visible {
                draw.leaf_hidden = !visible;
                let _changed = self.dynamic.set_visible(leaf, visible);
                if let Some(gpu) = self.world_dynamic.as_mut() {
                    let _updated = gpu.set_object_visible(leaf, visible);
                }
            }
            if !visible {
                continue;
            }
            let hinge = [door.def.x, door.base_y(), door.def.z];
            let _transform_changed = self.dynamic.set_transform(leaf, hinge, door.angle(), 1.0);
        }
    }

    /// Publishes cabin and sliding-leaf transforms from authoritative gameplay poses.
    pub fn sync_elevators(&mut self, elevators: &[crate::engine::elevator::Elevator]) {
        let spawned = self.elevator_draws.sync(&mut self.dynamic, elevators);
        if !elevators.is_empty() && (spawned || self.world_dynamic.is_none()) {
            // Publish cabin geometry and occlusion together on arrival.
            let _update = self.sync_dynamic_visibility(0.0);
            self.upload_dynamic();
        }
    }

    /// Keep both moving parts on the gameplay cabinet's independent hinge poses.
    pub fn sync_electrical_panels(&mut self, panels: &[crate::engine::electrical_panel::Panel]) {
        if self
            .electrical_panel_draws
            .sync(&mut self.dynamic, &mut self.prop_assets, panels)
        {
            let _update = self.sync_dynamic_visibility(0.0);
            self.upload_dynamic();
        }
    }

    /// How many doors the installed level draws, and how many spawned.
    #[must_use]
    pub const fn door_render_counts(&self) -> (usize, usize) {
        (self.door_sources.len(), self.door_objects.len())
    }

    /// Bind a face to its own light, whether it is a fitted sheet or a model.
    /// Texture reuse never implies shared radiance. A disabled, fixed fixture
    /// can still glow independently while a switch gates both outputs.
    fn prepare_switchable_lights(&mut self, level: &crate::engine::level::LevelDef) {
        self.switchable_lights.clear();
        let mut slots = vec![None; level.ceiling_lights.len()];
        if let (Some(world), Some(materials)) = (&self.world, &self.world_materials) {
            for (draw_index, draw) in world.draws().iter().enumerate() {
                if draw.kind == SurfaceKind::Light
                    && let Ok(index) = usize::try_from(draw.material)
                    && let Some(slot) = slots.get_mut(index)
                {
                    *slot = materials.slot_for_draw(draw_index);
                }
            }
        }
        for (index, (fixture, material_slot)) in level.ceiling_lights.iter().zip(slots).enumerate()
        {
            let kind = crate::engine::lighting::fixture_profile(&fixture.fixture).kind;
            let switched =
                fixture.switchable || kind == crate::engine::lighting::FixtureKind::BlacklightTube;
            let face_on = !switched || fixture.enabled;
            let color = fixture.face_radiance();
            if let Some(props) = self.world_props.as_mut() {
                let owner = crate::engine::level::fixture_face_material_index(index);
                let animation = self
                    .material_animations
                    .fixtures
                    .get(index)
                    .copied()
                    .flatten();
                props.set_face_radiance(&self.queue, owner, color);
                props.configure_light_control(&self.queue, owner, face_on, 1.0, animation);
            }
            if let Some(slot) = material_slot
                && let Some(materials) = self.world_materials.as_mut()
            {
                materials.set_face_radiance(&self.queue, slot, color);
                let _changed = materials.set_emission_scale(&self.queue, slot, f32::from(face_on));
            }
            if switched {
                let _previous = self.switchable_lights.insert(
                    index,
                    SwitchableLight {
                        enabled: fixture.enabled,
                        material_slot,
                    },
                );
            }
        }
        for (index, prop) in level.props.iter().enumerate() {
            let Some(control) = prop.light_control() else {
                continue;
            };
            let controller = level.ceiling_lights.len().saturating_add(index);
            if let Some(props) = self.world_props.as_mut() {
                props.configure_light_control(
                    &self.queue,
                    u32::try_from(controller).unwrap_or(u32::MAX),
                    control.enabled,
                    control.emission_scale,
                    None,
                );
            }
            if control.switchable {
                let _previous = self.switchable_lights.insert(
                    controller,
                    SwitchableLight {
                        enabled: control.enabled,
                        material_slot: None,
                    },
                );
            }
        }
    }

    /// Change only the controlled emitters and their visible faces.
    pub fn apply_light_toggles(&mut self, toggles: &[(usize, bool)]) {
        if toggles.is_empty() || self.check_device_lost() {
            return;
        }
        let mut changed = false;
        for &(controller, enabled) in toggles {
            let Some(binding) = self.switchable_lights.get_mut(&controller) else {
                continue;
            };
            if binding.enabled == enabled {
                continue;
            }
            binding.enabled = enabled;
            changed = true;
            if let Some(live) = &mut self.live {
                live.apply_toggle(controller, enabled);
            }
            if let Some(slot) = binding.material_slot
                && let Some(materials) = self.world_materials.as_mut()
            {
                let _updated = materials.set_emission_scale(&self.queue, slot, f32::from(enabled));
            }
            if let Some(props) = self.world_props.as_mut()
                && let Ok(owner) = u32::try_from(controller)
            {
                props.set_light_enabled(&self.queue, owner, enabled);
            }
        }
        if changed {
            if self.live.is_some() {
                self.reflection_targets.set_pool_capture(None);
            } else {
                self.reflection_targets.invalidate();
            }
        }
    }

    /// Spawns every placed prop that authors `float` on its water surface.
    ///
    /// Runs for every level (a float is a level-authored prop, not a
    /// demonstration), clears any previous float set first so it is idempotent
    /// across level reloads, and uploads when anything changed. Returns how
    /// many floats spawned.
    pub fn set_floating_props(&mut self, level: &crate::engine::level::LevelDef) -> usize {
        if self.check_device_lost() {
            return 0;
        }
        let before = self.dynamic.float_count();
        self.dynamic.clear_floats();
        let spawned =
            self.dynamic
                .spawn_floating_props(level, &self.prop_catalog, &mut self.prop_assets);
        if spawned > 0 || before > 0 {
            self.upload_dynamic();
        }
        spawned
    }

    /// Installs (or re-installs) the level's ambient effect emitters.
    ///
    /// The level install already builds the neutral scene from the resolved
    /// material table — the only place that table exists — and uploads it, so
    /// this engine-facing hand-off is **idempotent**: for the installed level
    /// it uploads the GPU side only when it is missing, and any other level is
    /// ignored because the install path owns it. Returns the number of live
    /// emitters.
    /// Enables or disables one authored effect emitter at runtime.
    ///
    /// The billboards are rebuilt every frame from the neutral scene, but the
    /// GPU-side draw groups are an upload-time snapshot of the scene's
    /// material grouping, so a toggle re-uploads the effect buffers. A toggle
    /// is a rare gameplay event, not a per-frame path.
    pub fn set_effect_enabled(&mut self, authored_index: usize, enabled: bool) -> bool {
        if !self.effects.set_enabled(authored_index, enabled) {
            return false;
        }
        if self.world_effects.is_some() {
            self.upload_effects();
        }
        true
    }

    pub fn set_level_effects(&mut self, level: &crate::engine::level::LevelDef) -> usize {
        if self.check_device_lost() {
            return 0;
        }
        if self.level_id.as_deref() != Some(level.id.as_str()) {
            return 0;
        }
        if self.world_effects.is_none() && !self.effects.is_empty() {
            self.upload_effects();
        }
        self.effects.len()
    }

    /// Changes particle motion, outdoor extinction and sky blend together.
    /// Both weather states already share the uploaded effect resources.
    pub fn set_weather_alternate(&mut self, alternate: bool) -> bool {
        self.effects.set_weather_alternate(alternate)
    }

    pub fn set_weather_strength(&mut self, strength: f32, transition_seconds: f32) -> bool {
        self.effects
            .set_weather_strength(strength, transition_seconds)
    }

    pub fn set_weather_cycle(&mut self, enabled: bool) -> bool {
        self.effects.set_weather_cycle(enabled)
    }

    pub fn update_weather(&mut self, delta_seconds: f32) {
        self.effects.update_weather(delta_seconds);
    }

    #[must_use]
    pub const fn weather_state(&self) -> (f32, f32, bool) {
        self.effects.weather_state()
    }

    /// Uploads the effect scene's GPU buffers and sheets.
    ///
    /// Called once per level install, and again on a quality rebuild of the
    /// same level because a quality change refits the texture cache. The
    /// neutral scene is level content and survives a quality rebuild; the GPU
    /// side is always rebuilt against the resources just installed.
    fn upload_effects(&mut self) {
        self.refresh_runtime_image_admission();
        if self.check_device_lost() {
            self.world_effects = None;
            return;
        }
        if self.effects.is_empty() {
            self.world_effects = None;
            return;
        }
        let effects = WgpuEffects::upload(
            &self.device,
            &self.queue,
            &mut self.textures,
            &self.effects,
            self.texture_quality,
        );
        let stats = effects.stats();
        logging::info(format!(
            "[wgpu] effects: {} emitter(s), {} particle(s), {} draw(s), {} sheet(s) \
             ({} uploaded, {} cached)",
            stats.emitters,
            stats.particles,
            stats.draws.max(1),
            self.effects.textures().len(),
            stats.texture_uploads,
            stats.texture_cache_hits,
        ));
        self.world_effects = Some(effects);
    }

    /// Uploads the dynamic scene's GPU meshes, materials and environments.
    ///
    /// Reconciles the final neutral membership with retained GPU resources.
    fn upload_dynamic(&mut self) {
        self.runtime_dynamic_dirty = true;
        self.advance_runtime_dynamic();
    }

    const fn charge_dynamic_bytes(&self, bytes: u64) -> u64 {
        bytes.saturating_sub(if self.map_gpu_charge == 0 {
            0
        } else {
            DYNAMIC_RESERVE
        })
    }

    fn dynamic_resident_bytes(&self) -> u64 {
        self.world_dynamic
            .as_ref()
            .map_or(0, WgpuDynamic::geometry_bytes)
            .saturating_add(self.tool_geometry_bytes())
            .saturating_add(self.retiring_dynamic_bytes)
    }

    fn dynamic_growth_charge(&self, destination: u64) -> u64 {
        let live = self.dynamic_resident_bytes();
        self.charge_dynamic_bytes(live.saturating_add(destination))
            .saturating_sub(self.charge_dynamic_bytes(live))
    }

    fn cancel_runtime_dynamic(&mut self) {
        if let Some(upload) = self.runtime_dynamic.take() {
            self.retire_runtime_geometry(upload.allocated_bytes());
        }
    }

    fn retire_runtime_geometry(&mut self, bytes: u64) {
        if bytes != 0 && self.upload_complete.is_some() {
            self.retiring_runtime_dynamic_copy = true;
        }
        self.retire_dynamic_bytes(bytes);
    }

    fn reserve_runtime_geometry(&mut self, mut plan: GeometryUpload) {
        if let Some(previous) = self.runtime_dynamic.take() {
            let abandoned = previous.abandoned_bytes(&plan);
            plan.reuse_staged(previous);
            self.retire_runtime_geometry(abandoned);
        }
        self.runtime_dynamic = Some(plan);
    }

    fn runtime_geometry_total(&mut self, plan: &GeometryUpload) -> u64 {
        let destination = plan.destination_bytes();
        let abandoned = self
            .runtime_dynamic
            .as_ref()
            .map_or(0, |old| old.abandoned_bytes(plan));
        let retiring_copy = self.retiring_runtime_dynamic_copy
            || (abandoned != 0 && self.upload_complete.is_some());
        let total = self
            .world_charge_with_dynamic(destination, abandoned, retiring_copy)
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(self.pending_world_charge());
        // New geometry waits for the upload window. Immediate texture
        // uploads still account for all live and retiring buffers below.
        let planned = total.saturating_sub(self.retiring_history_bytes);
        if planned > self.gpu_budget.limit {
            let required = planned.saturating_sub(self.receiver_history.bytes());
            self.release_receiver_history();
            return required;
        }
        planned
    }

    fn retire_dynamic_bytes(&mut self, bytes: u64) {
        if bytes != 0 {
            self.retiring_dynamic_bytes = self.retiring_dynamic_bytes.saturating_add(bytes);
            self.fence_upload();
        }
    }

    fn drop_dynamic_geometry(&mut self) {
        if let Some(old) = self.world_dynamic.take() {
            self.retire_dynamic_bytes(old.geometry_bytes());
        }
    }

    fn advance_runtime_dynamic(&mut self) {
        if !self.runtime_dynamic_dirty
            || self.prepared_install.is_some()
            || self.check_device_lost()
        {
            return;
        }
        match self.upload_window_available() {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                self.mark_fatal(error);
                return;
            }
        }
        if self
            .runtime_dynamic
            .as_ref()
            .is_none_or(|upload| !upload.matches(&self.dynamic))
        {
            let plan = GeometryUpload::plan(
                &self.dynamic, self.world_dynamic.as_ref(), self.device.limits().max_buffer_size,
            ).and_then(|plan| {
                let total = self.runtime_geometry_total(&plan);
                let limit = self.gpu_budget.limit;
                if plan.destination_bytes() != 0 && total > limit {
                    Err(format!(
                        "[map-budget-dynamic] runtime geometry refused: destination={} total={total} limit={limit}; retaining admitted geometry",
                        plan.destination_bytes(),
                    ))
                } else {
                    Ok(plan)
                }
            });
            match plan {
                Ok(candidate) => self.reserve_runtime_geometry(candidate),
                Err(error) => {
                    logging::warn_once("runtime-dynamic-reconcile", error);
                    if let Some(admitted) = self.runtime_dynamic.as_ref() {
                        // A non-runtime edit (e.g. a floating object) can add
                        // membership independently. Finish already admitted
                        // runtime models, but don't upload an unadmitted mesh.
                        let meshes = self
                            .dynamic
                            .objects()
                            .iter()
                            .map(DynamicObject::mesh)
                            .filter(|mesh| admitted.allows(mesh));
                        if let Ok(subset) = GeometryUpload::plan_meshes(
                            meshes,
                            self.world_dynamic.as_ref(),
                            self.device.limits().max_buffer_size,
                        ) {
                            self.reserve_runtime_geometry(subset);
                        }
                    }
                }
            }
        }
        if self.retiring_history_bytes != 0 {
            return;
        }
        let Some(mut upload) = self.runtime_dynamic.take() else {
            self.runtime_dynamic_dirty = false;
            return;
        };
        if upload.ready() {
            self.runtime_dynamic_dirty = false;
            if upload.has_ready_buffers(self.world_dynamic.as_ref()) {
                self.publish_dynamic(upload, true);
            } else {
                self.retire_runtime_geometry(upload.allocated_bytes());
                logging::warn(
                    "Dynamic geometry destinations are incomplete; retaining active geometry",
                );
            }
            return;
        }
        let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let copied = upload.advance(&self.device, &self.queue);
        if matches!(copied, Ok(true)) {
            self.fence_upload();
        }
        let invalid = pollster::block_on(validation.pop());
        let exhausted = pollster::block_on(oom.pop());
        if let Some(error) = invalid
            .or(exhausted)
            .map(|error| error.to_string())
            .or_else(|| copied.err().map(|error| error.to_string()))
        {
            self.runtime_dynamic_dirty = false;
            self.retire_runtime_geometry(upload.allocated_bytes());
            logging::warn(format!(
                "Cannot upload dynamic geometry: {error}; retaining active geometry"
            ));
            return;
        }
        self.runtime_dynamic = Some(upload);
    }

    fn publish_dynamic(&mut self, geometry: GeometryUpload, reuse_draws: bool) {
        let retiring = self
            .world_dynamic
            .as_ref()
            .map_or(0, |old| geometry.retiring_bytes(old));
        if self.dynamic.is_empty() {
            self.drop_dynamic_geometry();
            return;
        }
        // Include newly admitted destinations while resolving runtime images.
        if !self.publishing_world {
            let added = self.dynamic_growth_charge(geometry.destination_bytes());
            let base = self
                .resident_world_charge()
                .saturating_sub(self.textures.runtime_extra_bytes())
                .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
                .saturating_add(added);
            self.textures
                .set_runtime_extra_limit(self.gpu_budget.limit.saturating_sub(base), false);
        }
        let probe_views: Vec<&wgpu::TextureView> = self
            .reflection_targets
            .probes()
            .iter()
            .map(ProbeCube::view)
            .collect();
        // The dynamic path keeps the fallback planar image. A dynamic object is
        // drawn inside the planar capture as well as the ordinary frame, and an
        // environment bind group that sampled the live planar target would make
        // that capture pass sample the texture it is rendering into — a wgpu
        // validation error and a texture feedback loop. Every level load binds
        // the fallback because the planar
        // target is created after it; this keeps that behaviour stable across a
        // later re-upload instead of depending on the target's creation timing.
        let planar = &self.planar_fallback_view;
        let environment = self.level_environment();
        let mut ctx = DynamicUploadContext {
            world_scene: true,
            device: &self.device,
            queue: &self.queue,
            cache: &mut self.textures,
            material_layout: &self.material_layout,
            environment_layout: &self.environment_layout,
            caustics: &self.caustics,
            environment,
            probes: &probe_views,
            planar,
            probe_fallback: &self.probe_fallback_view,
            planar_fallback: &self.planar_fallback_view,
            level: self.texture_quality,
        };
        let partial = reuse_draws && !geometry.matches(&self.dynamic);
        let (admitted, buffers) = geometry.finish();
        // A new CPU caster can precede its GPU mesh by several frames.
        // Invalidate once more at the publication boundary, when it can draw.
        if reuse_draws && let Some(live) = &mut self.live {
            for object in self
                .dynamic
                .objects()
                .iter()
                .filter(|object| object.visible() && !object.probe_lit())
                .filter(|object| !partial || admitted.contains(&Arc::as_ptr(object.mesh()).addr()))
            {
                if self
                    .world_dynamic
                    .as_ref()
                    .is_none_or(|gpu| !gpu.has_visible_draw(object.id()))
                {
                    if !object.occludes {
                        live.probes
                            .reflection_changes
                            .invalidate(Some(object.world_bounds()));
                        continue;
                    }
                    live.caster_published(object.world_bounds());
                    if let Some(shadow) = &mut self.flashlight_shadow {
                        shadow.invalidate(&object.world_bounds());
                    }
                }
            }
        }
        self.world_dynamic = Some(WgpuDynamic::upload(
            &mut ctx,
            &self.dynamic,
            if reuse_draws {
                self.world_dynamic.take()
            } else {
                None
            },
            buffers,
            partial.then_some(&admitted),
        ));
        self.retire_dynamic_bytes(retiring);
        if let Some(dynamic) = &self.world_dynamic {
            let stats = dynamic.stats();
            logging::info(format!(
                "[wgpu] dynamic reconcile: {} live, {} mesh uploads, {} object uploads",
                stats.objects, stats.mesh_uploads, stats.object_uploads,
            ));
        }
    }

    /// Advances poses before callers resolve socket-attached props. Lighting
    /// and GPU publication follow through [`Self::sync_characters`] after the
    /// final movable visibility snapshot is available.
    pub fn advance_characters(
        &mut self,
        delta_seconds: f32,
        frames: &[EntityFrame],
    ) -> crate::engine::render::CharacterUpdate {
        if self.check_device_lost() {
            return crate::engine::render::CharacterUpdate::default();
        }
        let animation_started = cpu_trace_start(self.animation_seconds);
        let update = self.characters.update(delta_seconds, frames);
        cpu_trace_finish("character_animation", animation_started);
        update
    }

    /// Publishes character lighting and skinning from the same final visibility
    /// snapshot used by rigid receivers and water this frame. Unchanged actors
    /// write nothing; runtime admission/removal is visible immediately.
    pub fn sync_characters(&mut self) {
        if self.check_device_lost() {
            return;
        }

        let lighting_started = cpu_trace_start(self.animation_seconds);
        self.characters.finish_authored_hands();
        self.sync_pose_visibility();
        cpu_trace_finish("character_lighting", lighting_started);
        if WgpuCharacters::needs_upload(self.world_characters.as_ref(), &self.characters) {
            self.upload_characters_gpu();
        }
        let environment = self.level_environment();
        let upload_started = cpu_trace_start(self.animation_seconds);
        if let Some(characters) = self.world_characters.as_mut() {
            let _sync_status = characters.sync_geometry(
                &self.queue,
                &self.characters,
                &environment,
                &self.static_visibility.posed,
            );
        }
        cpu_trace_finish("character_skin_upload", upload_started);
    }

    /// Spawns an animatable runtime actor through the character path.
    ///
    /// The actor resolves its model exactly like [`Self::spawn_runtime_model`]
    /// (a catalogue registry id or a direct model path), is lit by the
    /// current scene at its new position, and animates
    /// through the ordinary character/clip path: an [`EntityFrame`] addressed
    /// to `instance_id` drives its transform and pose cue. Spawning a live
    /// instance id replaces that actor. The GPU side is rebuilt by the next
    /// [`Self::sync_characters`], which is where a frame loop already syncs
    /// characters.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the model cannot be animated (the caller falls back
    /// to the dynamic path) or the scene refused the placement for another
    /// reason: no installed level or lighting, a non-finite position or a
    /// non-positive scale, or a full character budget.
    pub fn spawn_runtime_character(
        &mut self,
        instance_id: &str,
        model: &str,
        position: [f32; 3],
        yaw_degrees: f32,
        scale: f32,
    ) -> Result<(), String> {
        let _work = crate::engine::perf::workload::span("spawn_character", 1);
        if self.check_device_lost() {
            return Err("the GPU device is lost; no runtime character was spawned".to_string());
        }
        let path = self
            .prop_catalog
            .get(model)
            .model
            .filter(|path| !path.is_empty());
        let asset = self.prop_assets.resolve(path.as_deref().unwrap_or(model))?;
        let sources =
            Self::model_texture_sources(&asset.model, self.texture_quality, &mut self.textures);
        self.prepare_runtime_sources(&sources)?;
        let Some(level) = self.installed_level.as_ref() else {
            return Err("no level is installed; a runtime character has no placement".to_string());
        };
        // CharacterScene resolves the catalog ID once. Retain that ID here so
        // runtime Black presets keep their tint as well as the shared model.
        self.characters.spawn_runtime_character(
            level,
            &self.prop_catalog,
            &mut self.prop_assets,
            instance_id,
            model,
            glam::Vec3::from(position),
            yaw_degrees,
            scale,
        )
    }

    /// Changes an actor's linear tint without changing shared geometry or images.
    pub fn set_runtime_character_tint(&mut self, id: &str, tint: [f32; 3]) -> bool {
        self.characters.set_runtime_character_tint(id, tint)
    }

    /// Resolves a fitted appearance separately from character geometry.
    /// # Errors
    /// Rejects missing actors, invalid assets or exhausted runtime budgets.
    pub fn set_runtime_character_texture(
        &mut self,
        id: &str,
        texture: Option<&str>,
    ) -> Result<(), String> {
        let _work =
            crate::engine::perf::workload::span("spawn_appearance", usize::from(texture.is_some()));
        let image = texture
            .map(|texture_id| {
                self.prop_assets
                    .character_texture(self.prop_catalog.assets(), texture_id)
            })
            .transpose()?;
        if let Some(source) = image.as_ref() {
            let fitted = Self::fitted_texture_source(
                source,
                super::texture::TextureSemantic::BaseColorDisplay,
                TextureClass::Prop,
                self.texture_quality,
                &mut self.textures,
            );
            self.prepare_runtime_sources(&[fitted])?;
        }
        if !self.characters.set_runtime_character_texture(id, image) {
            return Err(format!("Unknown runtime character `{id}`"));
        }
        Ok(())
    }

    #[must_use]
    pub fn has_runtime_character(&self, instance_id: &str) -> bool {
        self.characters.runtime_character(instance_id).is_some()
    }

    #[must_use]
    pub fn admits_runtime_character_asset(&self, model: &str) -> bool {
        self.prop_catalog.get(model).model.is_some()
    }

    /// Removes a runtime actor; true when one existed.
    ///
    /// The GPU side is rebuilt by the next [`Self::sync_characters`].
    pub fn despawn_runtime_character(&mut self, instance_id: &str) -> bool {
        if self.check_device_lost() {
            return false;
        }
        self.characters.despawn_runtime_character(instance_id)
    }

    /// Moves a live runtime actor; true when one existed.
    ///
    /// The actor keeps its model, scale and playback; the write lands in the
    /// neutral scene and reaches the GPU through the next
    /// [`Self::sync_characters`] sync.
    pub fn set_runtime_character_transform(
        &mut self,
        instance_id: &str,
        position: [f32; 3],
        yaw_degrees: f32,
    ) -> bool {
        self.characters.set_runtime_character_transform(
            instance_id,
            glam::Vec3::from(position),
            yaw_degrees,
        )
    }

    /// Applies a physics/world orientation independently of the animated rig.
    pub fn set_runtime_character_pose(
        &mut self,
        instance_id: &str,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        self.characters.set_runtime_character_pose(
            instance_id,
            glam::Vec3::from(position),
            glam::Quat::from_array(orientation),
        )
    }

    /// Retains the simulation snapshot used by one runtime character's rig.
    pub fn set_runtime_character_locomotion(
        &mut self,
        instance_id: &str,
        locomotion: LocomotionSnapshot,
    ) -> bool {
        self.characters
            .set_runtime_character_locomotion(instance_id, locomotion)
    }

    fn grip_volume(&self, key: u64) -> Option<crate::engine::scene::GripVolume> {
        let object = self.runtime_objects.get(&key)?;
        self.dynamic
            .objects()
            .get(object.slot)
            .filter(|item| item.id() == object.id)
            .or_else(|| self.dynamic.get(object.id))
            .filter(|item| item.visible())
            .map(DynamicObject::grip_volume)
    }

    pub(crate) fn set_player_hands(
        &mut self,
        id: &str,
        hands: &crate::engine::scene::PlayerHands,
    ) -> bool {
        let grip = hands.held.and_then(|load| self.grip_volume(load.key));
        self.characters.set_player_hands(id, hands, grip)
    }

    pub(crate) fn set_authored_grip(&mut self, id: &str, grip: crate::engine::scene::AuthoredGrip) {
        let volume = if let crate::engine::scene::AuthoredGrip::Load(load) = grip {
            self.grip_volume(load.key)
        } else {
            None
        };
        self.characters.set_authored_grip(id, grip, volume);
    }

    pub(crate) fn player_tool_pose(&self, id: &str) -> Option<crate::engine::tools::ToolViewPose> {
        self.characters.player_tool_pose(id)
    }

    pub(crate) fn set_player_wave(&mut self, instance_id: &str, request: PlayerWave) -> bool {
        self.characters.set_player_wave(instance_id, request)
    }

    /// Supplies one actor's next pose delta independently of scaled world time.
    pub fn set_runtime_character_frame_delta(
        &mut self,
        instance_id: &str,
        delta_seconds: f32,
    ) -> bool {
        self.characters
            .set_runtime_character_frame_delta(instance_id, delta_seconds)
    }

    /// Adds or removes a runtime actor's retained socket/offset illumination.
    pub fn set_runtime_character_glow(
        &mut self,
        instance_id: &str,
        glow: Option<crate::engine::entity::GlowCue>,
    ) -> bool {
        self.characters
            .set_runtime_character_glow(instance_id, glow)
    }

    /// Retains a suspended runtime actor while hiding its complete visual.
    pub fn set_runtime_character_visible(&mut self, instance_id: &str, visible: bool) -> bool {
        self.characters
            .set_runtime_character_visible(instance_id, visible)
    }

    /// The number of live characters in the current level.
    #[must_use]
    pub const fn character_count(&self) -> usize {
        self.characters.len()
    }

    pub(crate) fn placed_character_count(&self) -> usize {
        self.characters.characters().len()
    }

    /// Activates the current posed skeleton in the shared physics world.
    ///
    /// # Errors
    /// Unsupported character or invalid/budget-exhausted handoff.
    pub fn start_ragdoll(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
        velocity: glam::Vec3,
    ) -> Result<(), String> {
        self.characters.start_ragdoll(id, world, velocity)
    }
    /// # Errors
    /// Rejects missing actors, invalid assets or exhausted runtime budgets.
    pub fn start_ragdoll_from_body(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
        velocity: glam::Vec3,
    ) -> Result<(), String> {
        self.characters.start_ragdoll_from_body(id, world, velocity)
    }

    pub fn cancel_ragdoll(&mut self, id: &str, world: &mut crate::engine::physics::ItemWorld) {
        self.characters.cancel_ragdoll(id, world);
    }
    pub fn reset_ragdoll(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
    ) -> bool {
        self.characters.reset_ragdoll(id, world)
    }
    pub fn sync_ragdolls(&mut self, world: &crate::engine::physics::ItemWorld) {
        let started = cpu_trace_start(self.animation_seconds);
        self.characters.sync_ragdolls(world);
        cpu_trace_finish("ragdoll_pose", started);
    }
    /// Exact placement and local skeleton while native physics owns a character.
    #[must_use]
    pub(crate) fn character_physical_pose(
        &self,
        id: &str,
    ) -> Option<crate::engine::render::PhysicalCharacterPose<'_>> {
        self.characters.physical_pose(id)
    }

    /// Posed socket matrix for reusable physical item attachment.
    #[must_use]
    pub fn character_socket_transform(&self, id: &str, socket: &str) -> Option<glam::Mat4> {
        let character = self.characters.character(id)?;
        Some(
            character
                .transform()
                .mul_mat4(&character.animator().node_global(socket)?),
        )
    }

    /// Verifies authored attachment clips before changing physical ownership.
    #[must_use]
    pub fn character_has_clip(&self, id: &str, clip: &str) -> bool {
        self.characters
            .character(id)
            .is_some_and(|character| character.animator().clip_index(clip).is_some())
    }

    pub(crate) fn character_clip_progress(&self, id: &str, clip: &str) -> Option<f32> {
        self.characters
            .character(id)?
            .animator()
            .active_clip_progress(clip)
    }

    pub fn character_clip_time(&self, id: &str, clip: &str) -> Option<f32> {
        self.characters
            .character(id)?
            .animator()
            .active_clip_time(clip)
    }

    pub fn fit_feltling_bell_reach(
        &mut self,
        id: &str,
        grip: glam::Mat4,
        item: glam::Mat4,
        weight: f32,
    ) -> Option<f32> {
        self.characters
            .fit_feltling_bell_reach(id, grip, item, weight)
    }

    pub fn begin_feltling_bell_lift(&mut self, id: &str) {
        self.characters.begin_feltling_bell_lift(id);
    }

    /// Exact posed bounds for whole-model visibility guards.
    #[must_use]
    pub fn character_posed_bounds(&self, id: &str) -> Option<crate::engine::spatial::Aabb> {
        self.characters
            .character(id)
            .map(crate::engine::render::common::character::Character::posed_bounds)
    }

    #[must_use]
    pub fn character_strike_bounds(&self, id: &str) -> Option<crate::engine::spatial::Aabb> {
        self.characters
            .character(id)
            .filter(|character| character.is_visible())
            .map(crate::engine::render::common::character::Character::strike_bounds)
    }

    /// Current actual rigid prop bounds, including authored scale and orientation.
    #[must_use]
    pub fn runtime_model_world_bounds(&self, key: u64) -> Option<crate::engine::spatial::Aabb> {
        let id = self.runtime_objects.get(&key)?.id;
        self.dynamic
            .objects()
            .iter()
            .find(|object| object.id() == id)
            .map(crate::engine::render::common::dynamic::DynamicObject::world_bounds)
    }

    pub(crate) fn set_actor_membership(&mut self, id: &str, active: bool) -> bool {
        self.characters.set_actor_membership(id, active)
    }

    /// Hides every mesh/shadow pass for an authored or spawned character.
    pub fn set_character_visible(&mut self, id: &str, visible: bool) -> bool {
        if !self.characters.set_character_visible(id, visible) {
            return false;
        }
        if let Some((index, character)) = self
            .characters
            .characters()
            .iter()
            .chain(self.characters.runtime_characters())
            .enumerate()
            .find(|(_, character)| character.instance_id() == Some(id))
            && let Some(gpu) = self.world_characters.as_mut()
        {
            gpu.set_presence(
                index,
                character.is_visible(),
                character.casts_flashlight_shadow(),
            );
        }
        true
    }

    /// Actual character clocks and attached socket lights for native tracing.
    #[must_use]
    pub fn character_animation_diagnostics(&self, frames: &[EntityFrame]) -> serde_json::Value {
        self.characters.animation_diagnostics(frames)
    }

    /// Upload character geometry after the scene bindings are available.
    /// Captures use fallback reflection views to avoid feedback.
    fn ensure_character_blend_pipelines(&mut self) {
        if !self
            .world_characters
            .as_ref()
            .is_some_and(WgpuCharacters::uses_blend_batches)
        {
            return;
        }
        for pipeline in [
            &mut self.world_pipeline,
            &mut self.scene_pipeline,
            &mut self.emissive_pipeline,
            &mut self.receiver_pipeline,
            &mut self.capture_pipeline,
        ]
        .into_iter()
        .flatten()
        {
            pipeline.prepare_character_blend(
                &self.device,
                self.textures.layout(),
                &self.material_layout,
            );
        }
    }

    fn upload_characters_gpu(&mut self) {
        self.refresh_runtime_image_admission();
        if self.check_device_lost() {
            self.world_characters = None;
            return;
        }
        if self.characters.is_empty() {
            self.world_characters = None;
            return;
        }
        let probe_views: Vec<&wgpu::TextureView> = self
            .reflection_targets
            .probes()
            .iter()
            .map(ProbeCube::view)
            .collect();
        // The dynamic upload's fallback-planar rule applies unchanged: a
        // character is drawn inside the planar capture, and an environment
        // bound to the live planar target would sample the texture it renders
        // into.
        let planar = &self.planar_fallback_view;
        let environment = self.level_environment();
        let mut ctx = CharacterUploadContext {
            real_self_shadows: self.real_character_self_shadows,
            device: &self.device,
            queue: &self.queue,
            cache: &mut self.textures,
            material_layout: &self.material_layout,
            environment_layout: &self.environment_layout,
            caustics: &self.caustics,
            environment,
            probes: &probe_views,
            planar,
            probe_fallback: &self.probe_fallback_view,
            planar_fallback: &self.planar_fallback_view,
            level: self.texture_quality,
        };
        self.world_characters = Some(WgpuCharacters::upload(
            &mut ctx,
            &self.characters,
            self.world_characters.take(),
            self.character_skin_pipeline.clone(),
        ));
        self.character_skin_pipeline = self
            .world_characters
            .as_ref()
            .and_then(WgpuCharacters::prepared_pipeline);
        if let Some(characters) = self.world_characters.as_ref() {
            let stats = characters.stats();
            logging::info(format!(
                "[wgpu] characters: {} character(s), {} mesh(es), {} source range(s), {} vertices; {} mesh uploads, {} actor uploads",
                stats.characters,
                stats.meshes,
                stats.draws,
                stats.vertices,
                stats.mesh_uploads,
                stats.character_uploads
            ));
        }
        self.ensure_character_blend_pipelines();
    }

    /// Whether GPU preparation is in progress for the next world.
    #[must_use]
    pub fn graphics_transition_status(&self) -> GraphicsTransition {
        if self.prepared_install.is_some() {
            GraphicsTransition::Preparing("level resources")
        } else if self.post_retiring
            || self.post.as_ref().is_some_and(|post| {
                (self.world.is_some() && post.scene_size().is_none())
                    || post.needs_retirement(
                        self.graphics_applied.scale,
                        self.drawable_size,
                        self.anti_aliasing_requested,
                    )
            })
        {
            GraphicsTransition::Preparing("render targets")
        } else if let Some(live) = &self.live
            && live.preparing()
        {
            GraphicsTransition::Preparing("lighting")
        } else {
            GraphicsTransition::Idle
        }
    }

    /// The graphics configuration the resident world was installed with.
    ///
    /// This is the renderer's ground truth: the engine compares the player's
    /// request against this value to decide whether the last selection has
    /// really been applied.
    #[must_use]
    pub const fn graphics_applied(&self) -> GraphicsSpec {
        self.graphics_applied.spec()
    }

    /// The graphics configuration the latest settings action recorded.
    ///
    /// Setters record it before any work is scheduled; a staged install
    /// snapshots the same value when it starts, so a mismatch with
    /// [`Self::staged_graphics`] means a newer selection superseded the
    /// install.
    #[must_use]
    pub const fn graphics_requested(&self) -> GraphicsSpec {
        self.graphics_requested.spec()
    }

    /// The configuration an in-flight staged install will commit.
    ///
    /// `None` while no GPU upload is staged: the CPU preparation has not taken
    /// its snapshot yet, so it will install whatever is requested when staging
    /// starts.
    #[must_use]
    pub fn staged_graphics(&self) -> Option<GraphicsSpec> {
        self.prepared_install
            .as_ref()
            .map(|pending| pending.graphics.spec())
    }

    /// Abandons an outstanding graphics request and follows the resident
    /// configuration again.
    ///
    /// Used when a transition fails or is superseded by a newer selection: the
    /// renderer must keep rendering exactly what it holds, so the requested
    /// texture quality, lighting and reflections return to what is resident, and the
    /// live quality gate follows them. The engine's own request (the player's
    /// selection) is untouched and is re-scheduled from there.
    ///
    /// Keep the live sampler (including any map lock) and independent effects.
    pub fn abort_resource_request(&mut self) {
        self.cancel_prepared_install();
        self.cancel_lighting_change();
        self.graphics_requested = self.graphics_applied;
        self.graphics_requested.filtering = self.filtering;
        self.graphics_requested.bloom = self.bloom_requested;
        self.graphics_requested.anti_aliasing = self.anti_aliasing_requested;
        self.texture_quality = self.graphics_applied.textures;
        self.lighting_quality = self.graphics_applied.lighting_quality;
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-aborted");
    }

    /// Identifies the resident level and its resource configuration.
    pub fn installed_identity(&self) -> (Option<&str>, TextureQuality, QualityLevel) {
        (
            self.level_id.as_deref(),
            self.installed_quality,
            self.lighting_quality,
        )
    }

    /// Only texture changes require a staged upload. View resources can be
    /// replaced without touching content, player state or actor ownership.
    pub fn apply_frame_graphics(&mut self) -> Result<bool, String> {
        if self.prepared_install.is_some()
            || self.graphics_applied.textures != self.graphics_requested.textures
        {
            return Ok(false);
        }
        let resize = self.graphics_applied.scale != self.graphics_requested.scale;
        let relight = self.graphics_applied.lighting_quality
            != self.graphics_requested.lighting_quality
            || self.graphics_applied.reflections != self.graphics_requested.reflections;
        if resize {
            if self.drawable_size.is_empty() {
                return Ok(false);
            }
            self.check_attachment_admission(self.drawable_size, self.anti_aliasing_requested)?;
        }
        if resize || relight {
            self.release_receiver_history();
            if self.retiring_history_bytes != 0 && !self.upload_window_available()? {
                return Ok(false);
            }
            if relight && !self.replace_light_targets()? {
                return Ok(false);
            }
            self.lighting_quality = self.graphics_requested.lighting_quality;
        }
        self.apply_filtering(self.graphics_requested.filtering);
        self.graphics_applied = self.graphics_requested;
        Ok(true)
    }

    /// Admission covers both live worlds while uploads are staged. Drawable
    /// attachments and the serialized transfer window are shared, not per-world.
    pub(in crate::engine::render) fn admit_prepared(
        &mut self,
        loaded: &LoadedLevel,
        build: &Arc<LevelBuild>,
        assets: &crate::engine::props::PropAssets,
        geometry: &crate::engine::render::PreparedGeometry,
    ) -> Result<(MapGpuPlan, TextureCache), crate::engine::resources::InstallError> {
        use crate::engine::resources::InstallError;
        let _work = crate::engine::perf::workload::span("gpu_admission", 1);
        let _available = self
            .upload_window_available()
            .map_err(InstallError::Limit)?;
        let setup = scene_lighting::Setup::measure(
            &self.device.limits(),
            self.capture_view,
            self.graphics_requested,
            loaded,
            build,
            geometry.rays.bytes(),
            geometry.upload.water_sheets(),
        )
        .map_err(InstallError::Limit)?;
        let mut plan = Self::map_gpu_plan(
            loaded,
            build,
            assets,
            geometry,
            self.graphics_requested.textures,
            self.device.limits().max_texture_dimension_2d,
            setup,
        );
        plan.geometry = plan
            .geometry
            .saturating_add(geometry.decals.geometry_bytes());
        let limit = self.gpu_budget.limit;
        // Transport cannot start until the queue callback. Project only the
        // owners that survive it, then recheck actual charges in Transport.
        let attachments = self
            .transition_attachment_bytes(self.graphics_requested.scale)
            .saturating_sub(self.retiring_frozen_bytes);
        let mut cached = self.textures.idle_texel_bytes();
        let old = self.settled_world_charge();
        if old
            .saturating_add(plan.peak(attachments))
            .saturating_add(cached)
            > limit
            && cached != 0
        {
            self.textures.release_unreferenced();
            cached = self.textures.idle_texel_bytes();
        }
        let mut textures = self.textures.clone();
        textures.finish_install_plan();
        if self.graphics_requested.textures == self.installed_quality {
            textures.begin_level();
        } else {
            textures.release_profile_textures();
        }
        plan.auxiliary = super::texture::AuxiliaryTextureBudget::new(
            limit,
            &self.textures,
            &textures,
            &plan.images,
        );
        plan.idle = cached;
        let next = plan.peak(attachments);
        let total = old.saturating_add(next);
        logging::info(format!(
            "[map-budget-plan] geometry={} surfaces={} fixtures={} models={} world_reserve={} lighting={} drawable={} staged_copy={} early_transfer_peak={} source_model_rgba={} total={total}",
            plan.geometry,
            plan.surfaces,
            plan.fixtures,
            plan.models,
            MAP_GPU_WORLD_RESERVE,
            plan.setup.resident(),
            attachments,
            plan.transfer,
            plan.early_transfer_peak,
            assets.stats().texture_bytes,
        ));
        crate::engine::resources::admit_gpu(old, next, limit).map_err(InstallError::Budget)?;
        self.release_receiver_history();
        logging::info(format!(
            "[map-budget] gpu_displayed={old} gpu_incoming={next} gpu_cache={cached} shared={} gpu_limit={limit} cpu_process={:?} cpu_limit={}",
            plan.auxiliary.shared,
            crate::engine::resources::process_memory_bytes(),
            crate::engine::resources::cpu_budget()
        ));
        Ok((plan, textures))
    }

    fn map_gpu_geometry(build: &LevelBuild, world_bytes: usize) -> usize {
        let prop_bytes = |batches: &[crate::engine::render::PropMeshBatch]| {
            batches.iter().fold(0_usize, |bytes, batch| {
                bytes
                    .saturating_add(batch.vertices.len().saturating_mul(
                        usize::try_from(super::world::WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX),
                    ))
                    .saturating_add(batch.indices.len().saturating_mul(2))
            })
        };
        world_bytes.saturating_add(prop_bytes(&build.batches))
    }

    fn map_gpu_plan(
        loaded: &LoadedLevel,
        build: &LevelBuild,
        assets: &crate::engine::props::PropAssets,
        prepared: &crate::engine::render::PreparedGeometry,
        quality: TextureQuality,
        device_max_edge: u32,
        setup: scene_lighting::Setup,
    ) -> MapGpuPlan {
        use super::texture::{TextureKey, TextureSemantic, TextureWrap};
        use crate::engine::materials::{RawImage, TextureOrigin};
        let world_bytes = prepared.upload.geometry_bytes();
        let geometry = Self::map_gpu_geometry(build, world_bytes);
        let edge = quality.edge().min(device_max_edge);
        let table = &loaded.materials;
        let semantic_counts = surface_texture_uses(table, build);
        // Cache identity includes both the full GPU key and the pack lifetime.
        let mut images = super::texture::PlannedImages::new();
        let mut sources = std::collections::VecDeque::new();
        let mut add = |key: TextureKey, origin, image: &Arc<RawImage>, stage: bool| match images
            .entry((key, origin == TextureOrigin::Pack))
        {
            std::collections::hash_map::Entry::Occupied(_) => 0,
            std::collections::hash_map::Entry::Vacant(slot) => {
                let bytes = super::texture::mip_chain_bytes(image, edge);
                if stage {
                    sources.push_back(super::texture::TextureSource {
                        key: slot.key().0.clone(),
                        origin,
                        image: Arc::clone(image),
                    });
                }
                let _new = slot.insert(bytes);
                bytes
            }
        };
        let mut surfaces = 0_u64;
        for (texture, (color, data)) in table.textures().iter().zip(semantic_counts) {
            for (used, semantic) in [
                (color, TextureSemantic::BaseColorDisplay),
                (data, TextureSemantic::DataLinear),
            ] {
                if used {
                    surfaces = surfaces.saturating_add(add(
                        TextureKey::new(texture, semantic, quality),
                        texture.origin,
                        &texture.image,
                        true,
                    ));
                }
            }
        }
        let mut fixtures = 0_u64;
        for sheet in &loaded.light_sheets {
            fixtures = fixtures.saturating_add(add(
                TextureKey {
                    logical: sheet.key.clone(),
                    semantic: TextureSemantic::BaseColorDisplay,
                    class: TextureClass::FixtureFace,
                    level: quality,
                    wrap: TextureWrap::Clamp,
                },
                sheet.origin,
                &sheet.image,
                true,
            ));
        }

        let (models, model_keys) = Self::charge_plan_models(
            &prepared.draws.doors,
            build,
            assets,
            quality,
            &mut |key, origin, image| add(key, origin, image, false),
        );
        let early_world = u64::try_from(world_bytes).unwrap_or(u64::MAX);
        let early_transfer_peak =
            MAP_GPU_WORLD_RESERVE.saturating_add(early_world.saturating_mul(2));
        MapGpuPlan {
            geometry: u64::try_from(geometry).unwrap_or(u64::MAX),
            surfaces,
            fixtures,
            models,
            early_transfer_peak,
            transfer: super::texture::PREPARED_COPY_BYTES
                .saturating_mul(2)
                .max(setup.plan.geometry),
            setup,
            auxiliary: super::texture::AuxiliaryTextureBudget::default(),
            idle: 0,
            images,
            model_keys,
            sources,
        }
    }

    fn charge_plan_models(
        doors: &DoorSources,
        build: &LevelBuild,
        assets: &crate::engine::props::PropAssets,
        quality: TextureQuality,
        add: &mut impl FnMut(
            super::texture::TextureKey,
            crate::engine::materials::TextureOrigin,
            &Arc<crate::engine::materials::RawImage>,
        ) -> u64,
    ) -> (u64, ModelImageKeys) {
        use super::texture::{TextureKey, TextureSemantic, TextureWrap};
        use crate::engine::materials::{RawImage, TextureOrigin};
        let _work = crate::engine::perf::workload::span("charge_models", 1);
        let mut models = 0_u64;
        let mut source_keys = std::collections::HashMap::new();
        let mut add_model = |image: &Arc<RawImage>, semantic, class| {
            let logical = source_keys.entry(Arc::as_ptr(image)).or_insert_with(|| {
                (
                    Arc::downgrade(image),
                    assets
                        .cached_image_key(image)
                        .unwrap_or_else(|| super::texture::model_image_key(image)),
                )
            });
            models = models.saturating_add(add(
                TextureKey {
                    logical: logical.1.clone(),
                    semantic,
                    class,
                    level: quality,
                    wrap: TextureWrap::Clamp,
                },
                TextureOrigin::Catalog,
                image,
            ));
        };
        let mut add_parts = |sheets: &[Arc<RawImage>], parts: &[_]| {
            charge_model_images(sheets, parts, &mut add_model);
        };
        for model in assets.resident_models() {
            let parts: Vec<_> = model
                .submeshes
                .iter()
                .map(|part| {
                    (
                        part.texture,
                        part.emission.mask,
                        part.response.fluorescence.mask,
                    )
                })
                .collect();
            add_parts(&model.textures, &parts);
        }
        for batch in &build.batches {
            let parts: Vec<_> = batch
                .submeshes
                .iter()
                .map(|part| {
                    (
                        part.texture,
                        part.emission.mask,
                        part.response.fluorescence.mask,
                    )
                })
                .collect();
            add_parts(&batch.textures, &parts);
        }
        for image in assets.resident_character_images() {
            add_model(image, TextureSemantic::BaseColorDisplay, TextureClass::Prop);
        }
        for (_, door) in doors {
            for image in &door.textures {
                add_model(image, TextureSemantic::BaseColorDisplay, TextureClass::Prop);
            }
        }
        (models, source_keys.into_values().collect())
    }

    pub fn install_prepared(
        &mut self,
        loaded: Arc<LoadedLevel>,
        build: Arc<LevelBuild>,
        assets: crate::engine::props::PropAssets,
        characters: CharacterScene,
        preserve_playback: bool,
        textures: TextureCache,
    ) {
        let _work = crate::engine::perf::workload::span("stage_install", 1);
        if self.check_device_lost() {
            return;
        }
        self.cancel_prepared_install();
        self.cancel_runtime_dynamic();
        self.prepared_install = Some(PreparedInstall {
            texture_sources: std::collections::VecDeque::new(),
            build,
            assets,
            characters,
            preserve_playback,
            textures,
            graphics: self.graphics_requested,
            materials: MaterialRenderState::from_table(&loaded.materials),
            transport: None,
            setup: None,
            rays: None,
            ready_lighting: None,
            fixture_sheets: Vec::new(),
            world: None,
            world_upload: None,
            draws: None,
            auxiliary_texture_budget: super::texture::AuxiliaryTextureBudget::default(),
            incoming_peak: 0,
            transfer_limit: 0,
            dynamic: None,
            incoming_resident: None,
            texture_job: None,
            texture_ready: std::collections::VecDeque::new(),
            upload_error: None,
            auxiliary_sources: None,
            retained_character_generation: None,
            commit_images: Vec::new(),
            auxiliary_images: std::collections::HashSet::new(),
            sky_plan: super::sky::SkyPlan::new(
                loaded.catalog.assets(),
                crate::engine::assets::resolve_asset_root().as_deref(),
                &loaded.level,
                self.graphics_requested.textures,
            ),
            loaded,
            sky_cursor: 0,
            uploaded_sky: None,
            texture_outcome: super::texture::CacheOutcome::Reused,
            world_textures: None,
            world_materials: None,
            props: None,
            prop_cursor: 0,
            phase: UploadPhase::Transport,
            prepared_caustics: None,
            prepared_float_count: 0,
            uploaded_caustics: None,
            uploaded_decals: None,
            decal_upload: None,
        });
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-started");
    }

    pub(in crate::engine::render) fn set_prepared_geometry(
        &mut self,
        plan: MapGpuPlan,
        geometry: crate::engine::render::PreparedGeometry,
    ) {
        if let Some(pending) = &mut self.prepared_install {
            pending.incoming_peak = plan.peak(0);
            // Image staging and lighting geometry never overlap. Both use
            // the transfer window already charged against the incoming peak.
            pending.transfer_limit = plan.transfer;
            pending.incoming_resident = Some(
                plan.resident()
                    .saturating_sub(plan.setup.resident())
                    .saturating_sub(plan.auxiliary.shared),
            );
            pending.transport = Some(geometry.transport);
            pending.rays = Some(geometry.rays);
            pending.draws = Some(geometry.draws);
            pending.setup = Some(plan.setup);
            pending.textures.begin_install_plan(plan.images);
            pending.textures.remember_plan_keys(plan.model_keys);
            // Admission has already selected the exact colour/data uses and
            // deduplicated by semantic, quality, wrap, class and lifetime.
            pending.texture_sources = plan.sources;
            pending.texture_sources.retain(|source| {
                !pending
                    .textures
                    .upload_is_cached(&source.key, source.origin)
            });
            pending.auxiliary_texture_budget = plan.auxiliary;
            pending.decal_upload = Some(geometry.decals);
            pending.world_upload = Some(geometry.upload);
        }
    }

    pub fn set_prepared_caustics(&mut self, prepared: Option<super::caustics::PreparedCaustics>) {
        if let Some(pending) = &mut self.prepared_install {
            pending.prepared_caustics = prepared;
        }
    }

    pub const fn set_prepared_floating_props(&mut self, count: usize) {
        if let Some(pending) = &mut self.prepared_install {
            pending.prepared_float_count = count;
        }
    }

    pub fn cancel_prepared_install(&mut self) {
        self.cancel_lighting_change();
        if let Some(live) = &mut self.live {
            let bytes = live.release_idle();
            if self.upload_complete.is_some() {
                self.retiring_world_bytes = self.retiring_world_bytes.saturating_add(bytes);
            }
        }
        if let Some(pending) = self.prepared_install.take() {
            self.retire_prepared(&pending);
            #[cfg(feature = "visual-diagnostics")]
            self.trace_gpu_resources("install-cancelled");
        }
    }

    const fn retire_prepared(&mut self, pending: &PreparedInstall) {
        if self.upload_complete.is_some() && !matches!(pending.phase, UploadPhase::Transport) {
            // The cancelled owner drops now, but writes already submitted
            // can keep buffers, texture views and staging allocations alive.
            self.retiring_world_bytes = self.retiring_world_bytes.saturating_add(
                pending
                    .incoming_peak
                    .saturating_add(pending.auxiliary_texture_budget.resident),
            );
        }
    }

    /// Spend a short CPU slice on ready upload work before presenting again.
    /// Every unit uses the serialized GPU transfer window; pending mip workers
    /// and fences yield immediately, and commit waits for all queued writes.
    pub fn advance_prepared_install(
        &mut self,
        mut before_commit: impl FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        let started = std::time::Instant::now();
        for _ in 0..32_u8 {
            match self.advance_prepared_unit(&mut before_commit)? {
                UploadStep::Waiting => return Ok(false),
                UploadStep::Committed => return Ok(true),
                UploadStep::Advanced => {}
            }
            if started.elapsed() >= std::time::Duration::from_millis(4)
                || self.prepared_install.as_ref().is_some_and(|pending| {
                    (pending.texture_job.is_some() && pending.texture_ready.is_empty())
                        || (pending.phase == UploadPhase::Auxiliary
                            && self.install_pipeline_job.is_some()
                            && pending
                                .auxiliary_sources
                                .as_ref()
                                .is_some_and(std::collections::VecDeque::is_empty)
                            && pending.texture_ready.is_empty()
                            && pending.sky_plan.is_none())
                })
            {
                break;
            }
        }
        Ok(false)
    }

    // Keep the queue fence on the renderer, not on a cancelable request.
    // A new request (including unload-and-retry) must wait for old uploads
    // and draws to release their submitted resources before reusing the window.
    fn fence_upload(&mut self) {
        self.track_upload(0);
    }

    fn track_upload(&mut self, strip_bytes: u64) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let _work = crate::engine::perf::workload::span("track_upload", 1);
        let complete = Arc::new(AtomicBool::new(false));
        let completed = Arc::clone(&complete);
        if strip_bytes == 0 && self.queue.submit([]).is_none() {
            self.mark_fatal("Cannot submit the GPU retirement fence".into());
            return;
        }
        self.queue
            .on_submitted_work_done(move || completed.store(true, Ordering::Release));
        self.upload_complete = Some(complete);
        self.pending_strip_bytes = if strip_bytes != 0 {
            self.pending_strip_bytes.saturating_add(strip_bytes)
        } else {
            0
        };
    }

    fn upload_window_available(&mut self) -> Result<bool, String> {
        let _work = crate::engine::perf::workload::span("poll_upload", 1);
        if self.upload_complete.is_none() {
            return Ok(true);
        }
        poll_upload(&self.device, wgpu::wgt::PollType::Poll)
            .map_err(|error| format!("Cannot complete prepared uploads: {error}"))?;
        Ok(self.reap_submitted())
    }

    fn reap_submitted(&mut self) -> bool {
        if self
            .upload_complete
            .as_ref()
            .is_some_and(|complete| complete.load(std::sync::atomic::Ordering::Acquire))
        {
            self.upload_complete = None;
            self.retiring_frozen_bytes = 0;
            self.retiring_planar_bytes = 0;
            self.retiring_history_bytes = 0;
            self.retiring_dynamic_bytes = 0;
            self.retiring_world_bytes = 0;
            self.retiring_runtime_dynamic_copy = false;
            self.tool_geometry_transfer_bytes = 0;
            self.pending_strip_bytes = 0;
        }
        if self.upload_complete.is_none()
            && let Some(live) = &mut self.live
        {
            live.expire_idle();
        }
        self.upload_complete.is_none()
    }

    fn advance_prepared_unit(
        &mut self,
        before_commit: impl FnOnce() -> Result<(), String>,
    ) -> Result<UploadStep, String> {
        self.check_upload_device()?;
        let Some(mut pending) = self.prepared_install.take() else {
            return Ok(UploadStep::Waiting);
        };
        let available = match self.upload_window_available() {
            Ok(ready) => ready,
            Err(error) => {
                self.mark_fatal(error.clone());
                return Err(error);
            }
        };
        // Polling outstanding submissions can deliver the device-loss callback.
        self.check_upload_device()?;
        let next_is_strip = match pending.phase {
            UploadPhase::Textures | UploadPhase::Auxiliary => {
                !pending.texture_ready.is_empty() || pending.texture_job.is_some()
            }
            UploadPhase::Decals => pending
                .decal_upload
                .as_ref()
                .is_some_and(super::decals::DecalUpload::has_prepared_strip),
            UploadPhase::Transport
            | UploadPhase::Props
            | UploadPhase::World
            | UploadPhase::Materials
            | UploadPhase::Caustics
            | UploadPhase::Dynamic
            | UploadPhase::Lighting
            | UploadPhase::Commit => false,
        };
        // A newer callback covers every older submission on this queue. Do
        // not pass a retirement fence, mix non-strip writes, or reclaim any
        // bytes early on supersession. One more padded strip must always fit.
        let room = self.pending_strip_bytes != 0
            && next_is_strip
            && self
                .pending_strip_bytes
                .saturating_add(super::texture::PREPARED_COPY_BYTES)
                <= pending.transfer_limit;
        if !available && !room {
            let _wait = crate::engine::perf::workload::span("fence_wait", 1);
            self.prepared_install = Some(pending);
            return Ok(UploadStep::Waiting);
        }
        if matches!(pending.phase, UploadPhase::Commit) {
            if let Err(error) = self
                .verify_prepared_install(&pending)
                .and_then(|()| before_commit())
            {
                self.retire_prepared(&pending);
                return Err(error);
            }
            self.commit_prepared_install(pending)?;
            self.fence_upload();
            return Ok(UploadStep::Committed);
        }
        if let Err(error) = self.upload_ready_unit(&mut pending) {
            self.retire_prepared(&pending);
            return Err(error);
        }
        self.check_upload_device()?;
        self.prepared_install = Some(pending);
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-upload");
        Ok(UploadStep::Advanced)
    }

    fn check_upload_device(&mut self) -> Result<(), String> {
        let _lost = self.check_device_lost();
        self.fatal.clone().map_or(Ok(()), Err)
    }

    fn upload_ready_unit(&mut self, pending: &mut PreparedInstall) -> Result<(), String> {
        let mut uploaded = match pending.phase {
            UploadPhase::Transport => false,
            UploadPhase::Textures => {
                !pending.texture_ready.is_empty()
                    || (pending.texture_job.is_none() && pending.texture_sources.is_empty())
            }
            UploadPhase::Auxiliary => !pending.texture_ready.is_empty(),
            UploadPhase::World
            | UploadPhase::Materials
            | UploadPhase::Props
            | UploadPhase::Caustics
            | UploadPhase::Decals
            | UploadPhase::Dynamic
            | UploadPhase::Lighting
            | UploadPhase::Commit => true,
        };
        let upload_started =
            std::env::var_os("PLACES_LOAD_TRACE").map(|_| std::time::Instant::now());
        let phase = pending.phase;
        // The pinned native wgpu implementation pops thread-local scopes
        // immediately. Finish them before presenting or entering another
        // upload unit, including the queue submit for the transfers.
        let upload_errors = uploaded.then(|| {
            (
                self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
                self.device.push_error_scope(wgpu::ErrorFilter::Validation),
            )
        });
        pending.texture_outcome = super::texture::CacheOutcome::Reused;
        self.upload_prepared_step(pending);
        if matches!(phase, UploadPhase::World) {
            uploaded = pending.world.is_some()
                || pending
                    .world_upload
                    .as_ref()
                    .is_some_and(super::world::WorldUpload::wrote_upload);
        }
        if matches!(phase, UploadPhase::Props) {
            uploaded = pending
                .props
                .as_mut()
                .is_some_and(PropUpload::take_upload_work);
        }
        if matches!(phase, UploadPhase::Decals) {
            uploaded = pending
                .decal_upload
                .as_ref()
                .is_some_and(super::decals::DecalUpload::wrote_upload);
        }
        if matches!(phase, UploadPhase::Textures | UploadPhase::Auxiliary) {
            uploaded = matches!(
                pending.texture_outcome,
                super::texture::CacheOutcome::Uploaded
            );
        }
        // A final transaction fence covers builder completion and every queued
        // write, including the last slice whose builder has just been consumed.
        uploaded |= matches!(pending.phase, UploadPhase::Dynamic | UploadPhase::Commit);
        if let Some(started) = upload_started {
            logging::info(format!(
                "[loading-upload] phase={phase:?} ms={:.3} wrote={uploaded} staged_before={} limit={}",
                started.elapsed().as_secs_f64() * 1_000.0_f64,
                self.pending_strip_bytes,
                pending.transfer_limit
            ));
        }
        let stripe = pending.textures.take_strip_submission();
        if stripe != 0 || uploaded || pending.upload_error.is_some() {
            self.track_upload(stripe);
            if stripe != 0 {
                let _window = crate::engine::perf::workload::span(
                    "strip_window",
                    usize::try_from(self.pending_strip_bytes).unwrap_or(usize::MAX),
                );
            }
        }
        if let Some((out_of_memory, validation)) = upload_errors {
            let _scope = crate::engine::perf::workload::span("upload_scope", 1);
            let invalid = pollster::block_on(validation.pop());
            let exhausted = pollster::block_on(out_of_memory.pop());
            if let Some(error) = invalid.or(exhausted) {
                return Err(format!(
                    "Cannot upload the prepared map ({phase:?}): {error}"
                ));
            }
        }
        if let Some(error) = pending
            .upload_error
            .take()
            .or_else(|| pending.textures.take_install_error())
        {
            return Err(error);
        }
        Ok(())
    }

    fn upload_prepared_step(&mut self, pending: &mut PreparedInstall) {
        match pending.phase {
            UploadPhase::Transport => {
                if pending.transport.is_none() {
                    pending.upload_error =
                        Some("Could not admit complete world geometry for ray queries".into());
                    return;
                }
                // The immutable GPU program worker can run during world
                // conversion and image staging. Still join before publication.
                if let Err(error) = self.prepare_install_pipelines(pending) {
                    pending.upload_error = Some(error);
                    return;
                }
                match self.plan_prepared_dynamic(pending) {
                    Ok(geometry) => pending.dynamic = Some(geometry),
                    Err(error) => pending.upload_error = Some(error),
                }
                pending.phase = UploadPhase::World;
            }
            UploadPhase::World => self.upload_world_step(pending),
            UploadPhase::Textures => self.upload_texture_step(pending),
            UploadPhase::Materials => {
                let animations =
                    Self::resolve_animations(&pending.loaded.level, &pending.loaded.materials);
                let Some(setup) = pending.setup.as_ref() else {
                    pending.upload_error = Some("Missing prepared reflection routing".into());
                    return;
                };
                if let Some(world) = &pending.world {
                    pending.world_materials = Some(WorldMaterials::resolve(
                        &self.device,
                        &self.queue,
                        &mut pending.textures,
                        &self.material_layout,
                        WorldMaterialInputs {
                            editor_cutaway: self.editor_ui,
                            draws: world.draws(),
                            materials: &pending.materials,
                            table: &pending.loaded.materials,
                            level: pending.graphics.textures,
                            animations: &animations.materials,
                            fixture_animations: &animations.fixtures,
                            routing: &setup.routing,
                        },
                    ));
                }
                pending.props = Some(PropUpload::new(
                    pending.characters.claimed_models(),
                    pending.graphics.textures,
                    &pending.build.batches,
                ));
                pending.phase = UploadPhase::Auxiliary;
            }
            UploadPhase::Auxiliary => self.upload_auxiliary_step(pending),
            UploadPhase::Props => {
                self.upload_prop_step(pending);
            }
            UploadPhase::Caustics => {
                pending.uploaded_caustics = Some(super::caustics::Caustics::upload_prepared(
                    &self.device,
                    &self.queue,
                    &mut pending.textures,
                    &pending.loaded.level,
                    pending.graphics.textures,
                    pending.prepared_caustics.take(),
                ));
                pending.phase = UploadPhase::Decals;
            }
            UploadPhase::Decals => self.upload_decal_step(pending),
            UploadPhase::Dynamic => {
                if let Some(dynamic) = pending.dynamic.as_mut() {
                    match dynamic.geometry.advance(&self.device, &self.queue) {
                        Err(error) => pending.upload_error = Some(error.to_string()),
                        Ok(_) if dynamic.geometry.ready() => pending.phase = UploadPhase::Lighting,
                        Ok(_) => {}
                    }
                }
            }
            UploadPhase::Lighting => match self.upload_lighting(pending) {
                Ok(ready) => {
                    pending.ready_lighting = Some(ready);
                    pending.phase = UploadPhase::Commit;
                }
                Err(error) => pending.upload_error = Some(error),
            },
            UploadPhase::Commit => {}
        }
    }

    fn upload_world_step(&self, pending: &mut PreparedInstall) {
        if pending.world_upload.is_none() {
            pending.world_upload = Some(super::world::WorldUpload::new(
                &pending.build.mesh,
                &pending.materials,
                self.editor_ui,
                crate::engine::render::common::water::WaterSheets::new(
                    &pending.loaded.level,
                    &pending.build.mesh,
                    &pending.loaded.materials,
                ),
                None,
            ));
            return;
        }
        if pending.world_upload.as_mut().is_some_and(|upload| {
            upload.advance(
                &self.device,
                &self.queue,
                Some((&pending.loaded.level, &pending.loaded.materials)),
            )
        }) {
            pending.world = pending
                .world_upload
                .take()
                .map(super::world::WorldUpload::finish);
            pending.phase = UploadPhase::Textures;
        }
    }

    /// Returns false when the caller can request more CPU work. Give an
    /// uploading image priority over polling the next job, so its result
    /// cannot replace unconsumed strips or advance the install phase.
    fn advance_texture_job(&self, pending: &mut PreparedInstall) -> bool {
        if let Some(mut image) = pending.texture_ready.pop_front() {
            if pending.auxiliary_images.contains(image.key()) {
                if let Err(error) = pending
                    .auxiliary_texture_budget
                    .check(&pending.textures, &image)
                {
                    pending.upload_error = Some(error);
                    return true;
                }
                pending.textures.allow_auxiliary(
                    image.key(),
                    image.origin(),
                    image.resident_bytes(),
                );
            }
            match pending
                .textures
                .install_prepared_image(&self.device, &self.queue, &mut image)
            {
                Ok(Some(outcome)) => pending.texture_outcome = outcome,
                Ok(None) => {
                    pending.texture_outcome = super::texture::CacheOutcome::Uploaded;
                    pending.texture_ready.push_front(image);
                    return true;
                }
                Err(error) => {
                    pending.upload_error = Some(error);
                    return true;
                }
            }
            return true;
        }
        if let Some(job) = &pending.texture_job {
            match job.poll() {
                Ok(Some(images)) => {
                    // The next batch may fill the other half of the existing
                    // scratch allowance while the render thread drains this one.
                    pending.texture_ready = images.into();
                    pending.texture_job = None;
                    return false;
                }
                Ok(None) => {
                    let _wait = crate::engine::perf::workload::span("mip_pending", 1);
                }
                Err(error) => pending.upload_error = Some(error),
            }
            return true;
        }
        false
    }

    fn upload_texture_step(&self, pending: &mut PreparedInstall) {
        if self.advance_texture_job(pending) {
            return;
        }
        if !pending.texture_sources.is_empty() {
            match super::texture::TextureJob::start_batch(
                &mut pending.texture_sources,
                &pending.textures,
                self.device.limits().max_texture_dimension_2d,
            ) {
                Ok(job) => pending.texture_job = job,
                Err(error) => pending.upload_error = Some(error),
            }
            return;
        }
        if !pending.texture_ready.is_empty() {
            return;
        }
        // Resolve every original slot, including repeated fixture faces.
        let _work =
            crate::engine::perf::workload::span("fixture_slots", pending.loaded.light_sheets.len());
        pending.fixture_sheets = Self::fixture_sheets_with_cache(
            &self.device,
            &self.queue,
            &mut pending.textures,
            &pending.loaded,
            pending.graphics.textures,
        );
        if let Some(world) = &pending.world {
            pending.world_textures = Some(WorldTextures::resolve(
                &mut pending.textures,
                &self.device,
                &self.queue,
                world.draws(),
                &pending.materials,
                &pending.loaded.materials,
                &pending.fixture_sheets,
                pending.graphics.textures,
            ));
        }
        pending.phase = UploadPhase::Materials;
    }

    fn upload_prop_step(&self, pending: &mut PreparedInstall) {
        let began = std::time::Instant::now();
        if let Some(props) = pending.props.as_mut() {
            props.begin_step(began);
        }
        while let Some(batch) = pending.build.batches.get(pending.prop_cursor) {
            if let Some(props) = &mut pending.props {
                let result = props.advance_staged_batch(
                    &self.device,
                    &self.queue,
                    &mut pending.textures,
                    &self.material_layout,
                    batch,
                );
                match result {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(error) => {
                        pending.upload_error = Some(error);
                        return;
                    }
                }
            }
            pending.prop_cursor = pending.prop_cursor.saturating_add(1);
            if began.elapsed() >= std::time::Duration::from_millis(4) {
                break;
            }
        }
        if pending.prop_cursor >= pending.build.batches.len() {
            pending.phase = UploadPhase::Caustics;
        }
    }

    fn publish_prepared_graphics(&mut self, build: Arc<LevelBuild>, graphics: GraphicsConfig) {
        self.retained_build = Some(build);
        if !keep_idle_texture_cache() {
            self.textures.release_unreferenced();
        }
        self.graphics_applied = graphics;
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-committed");
    }

    fn prepare_level_dynamic(&self, pending: &mut PreparedInstall) -> Result<LevelDynamic, String> {
        let level = &pending.loaded.level;
        let mut scene = self.dynamic.replacement();
        scene.enable_water_interactions(!level.water.is_empty());
        let draws = pending
            .draws
            .as_mut()
            .ok_or("Missing prepared dynamic inputs")?;
        let door_sources = std::mem::take(&mut draws.doors);
        let mut door_objects = Vec::new();
        Self::spawn_level_doors(&mut scene, &door_sources, &mut door_objects);
        let mut elevators = std::mem::take(&mut draws.elevators);
        if !level.elevators.is_empty() {
            let state: Vec<_> = level
                .elevators
                .iter()
                .map(crate::engine::elevator::Elevator::new)
                .collect();
            let _spawned = elevators.sync(&mut scene, &state);
        }
        let mut panels = crate::engine::render::common::electrical_panels::Draws::default();
        let _spawned = panels.sync(&mut scene, &mut pending.assets, &draws.panels);
        let mut runtime_objects = HashMap::new();
        if let Some(items) = draws.items.take() {
            let catalog = &pending.loaded.catalog;
            if pending.loaded.prop_hunt.is_none() {
                if level
                    .props
                    .iter()
                    .any(|prop| prop.model == crate::engine::render::DEMO_MACHINE_ID)
                {
                    let _drums = scene.spawn_washer_drum_demo(level, catalog, &mut pending.assets);
                }
                pending.prepared_float_count = level
                    .props
                    .iter()
                    .filter(|prop| prop.float.is_some())
                    .count();
            }
            for item in items {
                let key = item.key;
                let path = catalog
                    .get(&item.model)
                    .model
                    .filter(|path| !path.is_empty());
                let asset = pending
                    .assets
                    .resolve(path.as_deref().unwrap_or(&item.model))?;
                let position = item.pose.position.to_array();
                let rotation = item.pose.rotation.to_array();
                let mut candidate = scene
                    .prepare_model_spawn(&asset, None, position, 0.0, Some(rotation), item.scale)
                    .ok_or_else(|| format!("Renderer refused initial {} ({key})", item.model))?;
                candidate.occludes = item.occludes;
                let slot = scene.len();
                let id = scene.commit_model_spawn(candidate, None);
                if runtime_objects
                    .insert(key, RuntimeObject { id, slot })
                    .is_some()
                {
                    return Err(format!("Duplicate initial item key {key}"));
                }
                if let Some(tint) = catalog.tint(&item.model) {
                    let _applied = scene.set_albedo_tint(id, tint);
                }
                draws.effects.set_globe_pose(key, position, rotation);
            }
        }
        if pending.prepared_float_count != 0 {
            let spawned =
                scene.spawn_floating_props(level, &pending.loaded.catalog, &mut pending.assets);
            if spawned != pending.prepared_float_count {
                return Err(format!(
                    "Could only place {spawned} of {} floating props in the prepared world",
                    pending.prepared_float_count
                ));
            }
        }
        // Prepare every caster before committing any part of the incoming world.
        let _update = scene.update(0.0);
        let mut visibility = DynamicVisibility::world();
        let _prepared = visibility.sync(&scene)?;
        Ok(LevelDynamic {
            runtime_objects,
            scene,
            visibility,
            door_sources,
            door_objects,
            elevators,
            panels,
        })
    }

    fn retains_playback(&self, pending: &PreparedInstall) -> bool {
        pending.preserve_playback
            && self.level_id.as_deref() == Some(pending.loaded.level.id.as_str())
    }

    fn plan_prepared_dynamic(
        &self,
        pending: &mut PreparedInstall,
    ) -> Result<PreparedDynamic, String> {
        let _work = crate::engine::perf::workload::span("plan_dynamic", 1);
        let preserve = self.retains_playback(pending);
        if pending.preserve_playback && !preserve {
            return Err("Graphics rebuild no longer matches the displayed world".into());
        }
        let new_level = (!preserve)
            .then(|| self.prepare_level_dynamic(pending))
            .transpose()?;
        let scene = new_level
            .as_ref()
            .map_or(&self.dynamic, |incoming| &incoming.scene);
        let reuse = if preserve {
            self.world_dynamic.as_ref()
        } else {
            None
        };
        let mut geometry =
            GeometryUpload::plan(scene, reuse, self.device.limits().max_buffer_size)?;
        if let Some(gpu) = reuse {
            // Rebind against new world resources without copying the same mesh.
            geometry.inherit_buffers(gpu);
        }
        if pending.incoming_resident.is_none() {
            return Err("Missing map allocation plan".into());
        }
        let destination = geometry.destination_bytes();
        let excess = destination.saturating_sub(DYNAMIC_RESERVE);
        // The staged geometry phase shares the existing transfer window. No
        // texture/prop copy can overlap it, and its own batches are <= 2 MiB.
        pending.incoming_peak = pending.incoming_peak.saturating_add(excess);
        let total = self
            .resident_world_charge()
            .saturating_add(pending.incoming_peak)
            .saturating_add(self.transition_attachment_bytes(pending.graphics.scale));
        let limit = self.gpu_budget.limit;
        logging::info(format!(
            "[map-budget-dynamic] live={} retiring={} destination={destination} allowance={DYNAMIC_RESERVE} additional={excess} transfer_window={} total={total} limit={limit}",
            self.world_dynamic
                .as_ref()
                .map_or(0, WgpuDynamic::geometry_bytes),
            self.retiring_dynamic_bytes,
            super::texture::PREPARED_COPY_BYTES,
        ));
        if total > limit {
            return Err(format!(
                "Prepared dynamic geometry exceeds the map GPU budget ({total} > {limit} charged bytes); active world preserved"
            ));
        }
        pending.auxiliary_texture_budget.base = total;
        Ok(PreparedDynamic {
            level: new_level,
            geometry,
        })
    }

    fn inherit_playback(
        &mut self,
        loaded: &LoadedLevel,
        preserve: bool,
        characters: &mut CharacterScene,
    ) -> bool {
        let inherit = preserve && self.level_id.as_deref() == Some(loaded.level.id.as_str());
        if inherit {
            characters.inherit_playback_from(&mut self.characters);
        }
        inherit
    }

    fn verify_prepared_install(&self, pending: &PreparedInstall) -> Result<(), String> {
        let Some(dynamic) = &pending.dynamic else {
            return Err("Missing prepared dynamic geometry; active world preserved".into());
        };
        let scene = dynamic
            .level
            .as_ref()
            .map_or(&self.dynamic, |level| &level.scene);
        let preserve = self.retains_playback(pending);
        if pending.retained_character_generation
            != preserve.then(|| self.characters.runtime_generation())
        {
            return Err(
                "Runtime characters changed during preparation; active world preserved".into(),
            );
        }
        if preserve == dynamic.level.is_some()
            || !dynamic.geometry.matches(scene)
            || !dynamic.geometry.has_ready_buffers(None)
        {
            return Err(
                "Dynamic membership changed during preparation; active world preserved".into(),
            );
        }
        if pending.world.is_none()
            || pending.draws.is_none()
            || pending.world_textures.is_none()
            || pending.world_materials.is_none()
            || pending.props.is_none()
            || pending.uploaded_caustics.is_none()
            || pending.incoming_resident.is_none()
        {
            return Err("Incomplete GPU level preparation; active world preserved".into());
        }
        for source in &pending.commit_images {
            if !pending
                .textures
                .upload_is_cached(&source.key, source.origin)
            {
                return Err(format!(
                    "Commit image {} is not resident; active world preserved",
                    source.key.logical
                ));
            }
        }
        Ok(())
    }

    fn commit_prepared_install(&mut self, mut pending: PreparedInstall) -> Result<(), String> {
        let (
            Some(prepared_dynamic),
            Some(prepared_world),
            Some(prepared_textures),
            Some(prepared_materials),
            Some(prepared_props),
            Some(prepared_caustics),
            Some(draws),
            Some(resident_bytes),
        ) = (
            pending.dynamic.take(),
            pending.world.take(),
            pending.world_textures.take(),
            pending.world_materials.take(),
            pending.props.take(),
            pending.uploaded_caustics.take(),
            pending.draws.take(),
            pending.incoming_resident,
        )
        else {
            return Err("Incomplete GPU level preparation; active world preserved".into());
        };
        let ready = pending
            .ready_lighting
            .take()
            .ok_or("Missing live scene lighting resources")?;
        let shared = pending.auxiliary_texture_budget.shared;
        self.publish_lighting(ready, self.retains_playback(&pending), shared);
        let inherit_playback = self.inherit_playback(
            &pending.loaded,
            pending.preserve_playback,
            &mut pending.characters,
        );
        let animation_seconds = self.animation_seconds;
        self.map_gpu_charge = resident_bytes
            .saturating_add(pending.auxiliary_texture_budget.resident)
            .saturating_add(shared);
        self.prop_catalog = pending.loaded.catalog.as_ref().clone();
        self.prop_assets = pending.assets;
        self.textures = pending.textures;
        self.textures.begin_runtime();
        let graphics = pending.graphics;
        self.apply_filtering(graphics.filtering);
        self.installed_quality = graphics.textures;
        self.texture_quality = graphics.textures;
        self.lighting_quality = graphics.lighting_quality;
        let uploaded = UploadedLevel {
            draws: *draws,
            sky: pending.uploaded_sky,
            fixture_sheets: pending.fixture_sheets,
            world: prepared_world,
            world_textures: prepared_textures,
            world_materials: prepared_materials,
            props: prepared_props.finish(),
            caustics: prepared_caustics,
            decals: pending.uploaded_decals,
        };
        self.world_surfaces = pending.transport;
        self.publishing_world = true;
        let installed_build = self.install_level_prepared(
            &pending.loaded,
            pending.build,
            inherit_playback,
            std::time::Instant::now(),
            pending.characters,
            uploaded,
            prepared_dynamic,
        );
        if inherit_playback {
            self.animation_seconds = animation_seconds;
        }
        self.publishing_world = false;
        self.publish_prepared_graphics(installed_build, graphics);
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive level upload: upload and install"
    )] // one cohesive level upload: upload and install
    #[expect(
        clippy::too_many_arguments,
        reason = "one install seam: world, quality and staged GPU state"
    )] // one install seam: world, quality and staged GPU state
    fn install_level_prepared(
        &mut self,
        loaded: &LoadedLevel,
        build: Arc<LevelBuild>,
        preserve_level_state: bool,
        started: std::time::Instant,
        characters: CharacterScene,
        uploaded: UploadedLevel,
        mut prepared_dynamic: PreparedDynamic,
    ) -> Arc<LevelBuild> {
        let trace_install = std::env::var_os("PLACES_LOAD_TRACE").is_some();
        let mut install_step = std::time::Instant::now();
        let mut mark = |name: &str| {
            if trace_install {
                logging::info(format!(
                    "[loading-commit] stage={name} ms={:.3}",
                    install_step.elapsed().as_secs_f64() * 1_000.0_f64
                ));
                install_step = std::time::Instant::now();
            }
        };
        self.invalidate_frame();
        let UploadedLevel {
            draws,
            sky,
            fixture_sheets,
            mut world,
            world_textures,
            world_materials,
            props: world_props,
            mut caustics,
            decals: uploaded_decals,
        } = uploaded;
        // Only a graphics transaction inherits mutable level state. Explicit
        // reloads can replace content while retaining the same authored id.
        let level_changed =
            !preserve_level_state || self.level_id.as_deref() != Some(loaded.level.id.as_str());
        mark("transport");
        let animations = Self::resolve_animations(&loaded.level, &loaded.materials);
        mark("world");
        self.log_level_resolution(&world, &world_textures, &world_materials);
        self.characters = characters;
        self.characters
            .set_real_self_shadows(self.real_character_self_shadows);
        let prop_stats = world_props.stats();
        let world_stats = world.stats();
        self.level_stats = LevelBuildStats {
            static_vertices: build.mesh.vertex_count,
            static_indices: build.mesh.index_count,
            prop_vertices: prop_stats.vertices,
            prop_indices: prop_stats.indices,
            prop_draws: prop_stats.draws,
            static_batches: world_stats.draws,
            static_chunks: world_stats.chunks,
            prop_chunks: prop_stats.chunks,
            vbo_bytes: world_stats
                .vertex_bytes
                .saturating_add(prop_stats.vertex_bytes),
            index_bytes: world_stats
                .index_bytes
                .saturating_add(prop_stats.index_bytes),
            build_millis: started.elapsed().as_secs_f64() * 1_000.0_f64,
            placement_millis: build.timings.placement_millis,
            props_millis: build.timings.props_millis,
            surfaces_millis: build.timings.surfaces_millis,
        };
        self.fixture_sheets = fixture_sheets;
        self.material_animations = animations;
        // Water and weather retain their shared world phase across live settings changes.
        if level_changed {
            self.animation_seconds = 0.0;
        }
        self.flashlight_characters.clear();
        self.visibility_replaced();
        self.bind_lighting_visibility();
        // The GPU side of the previous level's dynamic scene dies with it. The
        // neutral scene is level content too: a graphics rebuild keeps its
        // objects, while a reload starts from the newly installed definition,
        // including when its id matches the previous version.
        if let Some(level) = prepared_dynamic.level.take() {
            self.clear_blood();
            self.pistol_static_targets = draws.targets;
            self.dynamic = level.scene;
            self.door_sources = level.door_sources;
            self.door_objects = level.door_objects;
            self.elevator_draws = level.elevators;
            self.electrical_panel_draws = level.panels;
            self.dynamic_visibility = level.visibility;
            self.gameplay_visibility = DynamicVisibility::new();
            self.dynamic_visibility_error = None;
            self.runtime_objects = level.runtime_objects;
            self.effects.clear_all();
            self.world_effects = None;
            self.level_id = Some(loaded.level.id.clone());
            // The runtime spawn seams are keyed by instance id and name no
            // level, so the installed definition is retained for them: a
            // runtime placement resolves its walkable floor exactly like a
            // placed prop's.
            self.reset_refraction();
            self.water_interactions.install(&loaded.level);
            self.installed_level = Some(loaded.level.clone());
            // The effect emitters resolve through the same table: their images,
            // tiling and opacity are level-scoped, so they are built here and
            // dropped at the next level change.
            self.effects = draws.effects;
        }
        mark("dynamic-sources");
        if let Some(old) = self.world_dynamic.take() {
            let bytes = prepared_dynamic.geometry.retiring_bytes(&old);
            drop(old);
            self.retire_dynamic_bytes(bytes);
        }
        mark("dynamic-visibility");
        // Character GPU entries reference the environment of their owning level.
        self.world_characters = None;
        // The level's regional fog travels in its semantics: resolve it once
        // per install, before the group-3 bindings are created, so every draw's
        // environment carries the same set. A level with no regions resolves to
        // the global shipped atmosphere and an empty list.
        self.fog = LevelFog::from_level(&loaded.level);
        mark("fog");
        if !level_changed {
            caustics.inherit_runtime_state(&self.caustics, &self.queue);
        }
        self.caustics = caustics;
        self.update_caustics();
        mark("caustics");
        self.environment = Some(self.create_environment());
        self.water_interactions
            .install_surfaces(world.take_water_surfaces());
        self.glass_surfaces = world.take_glass_surfaces();
        self.world = Some(world);
        self.world_props = Some(world_props);
        self.world_textures = Some(world_textures);
        self.world_materials = Some(world_materials);
        // Face bindings are properties of the installed draw set.
        self.prepare_switchable_lights(&loaded.level);
        mark("bindings");
        self.ensure_world_pipeline();
        mark("pipelines");
        if let Some(decals) = uploaded_decals {
            self.bind_decal_caustics();
            self.decals = Some(decals);
        } else {
            self.upload_decals(&build.mesh, &loaded.level);
        }
        mark("decals");
        self.sky = sky;
        mark("sky");
        self.world_characters = None;
        self.upload_characters_gpu();
        // A quality rebuild keeps the neutral dynamic scene; re-upload it
        // against the new level resources so no draw references a stale
        // resource.
        mark("characters");
        self.runtime_dynamic_dirty = false;
        self.publish_dynamic(prepared_dynamic.geometry, false);
        // The effect scene rides the same lifecycle: its GPU buffers and
        // sheets are rebuilt against the resources just installed, while the
        // neutral emitters survive a quality rebuild of the same level.
        mark("dynamic");
        self.upload_effects();
        mark("effects");
        self.installed_quality = self.texture_quality;
        build
    }

    fn bind_decal_caustics(&mut self) {
        for pipeline in [
            &mut self.decal_pipeline,
            &mut self.decal_reflection_pipeline,
            &mut self.decal_scene_pipeline,
        ]
        .into_iter()
        .flatten()
        {
            pipeline.bind_caustics(&self.device, &self.caustics, &self.textures);
        }
    }

    /// Uploads the level's decal batches against the current pipelines.
    fn upload_decals(
        &mut self,
        mesh: &crate::engine::render::common::mesh::LevelMesh,
        level: &crate::engine::level::LevelDef,
    ) {
        self.bind_decal_caustics();
        let Some(pipeline) = self.decal_pipeline.as_ref() else {
            return;
        };
        let asset_root = crate::engine::assets::resolve_asset_root();
        let decals = WgpuDecals::upload(
            &self.device,
            &self.queue,
            pipeline.sheet_layout(),
            &self.textures,
            super::decals::DecalUploadInputs {
                mesh,
                level,
                catalog: self.prop_catalog.assets(),
                asset_root: asset_root.as_deref(),
            },
            self.texture_quality,
        );
        logging::info(format!(
            "[wgpu] decals: {} draw(s), {} chunk(s), {} sheet(s) ({} external, {} diagnostic)",
            decals.stats().draws,
            decals.stats().chunks,
            decals.stats().sheets,
            decals.stats().external_sheets,
            decals.stats().diagnostic_sheets,
        ));
        self.decals = Some(decals);
    }

    /// Shared atmosphere and spectral sources for world and moving receivers.
    fn level_environment(&self) -> EnvironmentUniform {
        let fog_regions = self.fog.uploaded_region_count(self.lighting_quality);
        let mut result = EnvironmentUniform::new(self.fog.global)
            .with_fog_regions(&self.fog.regions, fog_regions);
        result.storm = self
            .effects
            .snow()
            .map_or_else(Default::default, |snow| snow.storm);
        result
    }

    /// Binds the current atmosphere, runtime reflection probes and planar target.
    fn create_environment(&self) -> EnvironmentBindings {
        self.environment_for(&self.reflection_targets)
    }

    fn environment_for(&self, targets: &ReflectionTargets) -> EnvironmentBindings {
        let probe_views: Vec<&wgpu::TextureView> =
            targets.probes().iter().map(ProbeCube::view).collect();
        let planar = targets
            .planar()
            .map_or(&self.planar_fallback_view, |planar| planar.view());
        EnvironmentBindings::new(
            &self.device,
            &self.queue,
            &self.environment_layout,
            &self.textures,
            &probe_views,
            planar,
            &self.probe_fallback_view,
            &self.planar_fallback_view,
            &self.caustics,
            &self.level_environment(),
        )
    }

    /// Rebuilds the environment bindings after a sampler-affecting change.
    fn refresh_environment(&mut self) {
        if self.world.is_some() {
            self.environment = Some(self.create_environment());
        }
    }

    /// Sheet slots match fixture ordinals. The texture cache shares the image.
    fn fixture_sheets_with_cache(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &mut TextureCache,
        loaded: &LoadedLevel,
        quality: TextureQuality,
    ) -> Vec<Arc<super::texture::GpuTexture>> {
        let mut slots = vec![textures.fallback(); loaded.level.ceiling_lights.len()];
        for sheet in &loaded.light_sheets {
            let Some(slot) = slots.get_mut(usize::try_from(sheet.slot).unwrap_or(usize::MAX))
            else {
                continue;
            };
            let (_, texture) = textures.get_or_upload_fitted(
                device,
                queue,
                &sheet.key,
                sheet.image.as_ref(),
                TextureClass::FixtureFace,
                sheet.origin,
                quality,
            );
            *slot = texture;
        }
        slots
    }

    /// Resolves authored material IDs and fixture asset IDs into their own
    /// numeric namespaces. An animated fixture has a private face slot, even
    /// without a switch, so other assets in its family keep their own response.
    ///
    /// A level that declares none leaves every entry `None` (the identity
    /// multiplier).
    fn resolve_animations(
        level: &crate::engine::level::LevelDef,
        materials: &crate::engine::materials::MaterialTable,
    ) -> LevelEmissionAnimations {
        let mut animations = LevelEmissionAnimations {
            materials: vec![None; materials.entries().len()],
            fixtures: vec![None; level.ceiling_lights.len()],
        };
        for animation in &level.animated_emissions {
            let authored_id = animation.material.trim();
            let effect = animation
                .effect
                .as_deref()
                .and_then(AnimationEffect::parse)
                .unwrap_or(AnimationEffect::Pulse);
            let resolved = EmissionAnimation {
                effect,
                hz: animation.hz.unwrap_or_else(|| effect.default_hz()),
                depth: animation.depth.unwrap_or_else(|| effect.default_depth()),
                phase: animation.phase.unwrap_or(0.0),
            }
            .sanitized();
            let active = resolved.is_active().then_some(resolved);
            if let Some(index) = materials.index_of(authored_id)
                && let Some(slot) = animations
                    .materials
                    .get_mut(usize::try_from(index).unwrap_or(usize::MAX))
            {
                *slot = active;
            }
            for (index, fixture) in level.ceiling_lights.iter().enumerate() {
                if fixture.fixture.trim() != authored_id {
                    continue;
                }
                if let Some(slot) = animations.fixtures.get_mut(index) {
                    *slot = active;
                }
            }
        }
        animations
    }

    /// Emits the three once-per-level resolution diagnostics: world geometry,
    /// textures and materials. Never per frame.
    fn log_level_resolution(
        &self,
        world: &WgpuWorldGeometry,
        textures: &WorldTextures,
        materials: &WorldMaterials,
    ) {
        let world_stats = world.stats();
        logging::info(format!(
            "[wgpu] world upload: {} vertices, {} indices, {} draws in {} chunk(s) \
             (neutral mesh: {} vertices, {} indices, {} ranges)",
            world_stats.uploaded_vertices,
            world_stats.uploaded_indices,
            world_stats.draws,
            world_stats.chunks,
            world_stats.mesh_vertices,
            world_stats.mesh_indices,
            world_stats.mesh_ranges,
        ));
        let texture_stats = textures.stats();
        logging::info(format!(
            "[wgpu] textures: {} unique, {} uploaded, {} cache hits, {} fallbacks, \
             {} missing of {} draws ({} bytes resident, max edge {}px, {} filtering)",
            texture_stats.unique,
            texture_stats.uploads,
            texture_stats.cache_hits,
            texture_stats.fallback_draws,
            texture_stats.missing,
            texture_stats.draws,
            texture_stats.resident_bytes,
            texture_stats.max_edge,
            self.filtering.name(),
        ));
        let material_stats = materials.stats();
        logging::info(format!(
            "[wgpu] materials: {} resolved ({} response, {} reflection-eligible), \
             {} normal maps ({} uploaded, {} cache hits), \
             {} opaque / {} cutout / {} translucent of {} draws (enabled response, {} textures)",
            material_stats.materials,
            material_stats.response_materials,
            material_stats.reflection_eligible,
            material_stats.normal_maps,
            material_stats.normal_uploads,
            material_stats.normal_cache_hits,
            material_stats.opaque_draws,
            material_stats.cutout_draws,
            material_stats.translucent_draws,
            world_stats.draws,
            self.texture_quality.name(),
        ));
    }

    /// Enables or disables the CPU frustum test on the world draw ranges.
    ///
    /// The benchmark's no-cull switch; face culling in the pipeline is a
    /// deliberate convention and is never disabled by this.
    pub const fn set_culling(&mut self, enabled: bool) {
        self.culling = enabled;
    }

    /// Selects a development view without touching authored or prepared data.
    #[cfg(feature = "visual-diagnostics")]
    pub fn set_visual_diagnostic(&mut self, mode: super::diagnostics::VisualDiagnosticMode) {
        self.visual_diagnostic = mode;
        self.trace_visual_diagnostic("select", None);
    }

    /// The currently selected development view.
    #[cfg(feature = "visual-diagnostics")]
    #[must_use]
    pub const fn visual_diagnostic(&self) -> super::diagnostics::VisualDiagnosticMode {
        self.visual_diagnostic
    }

    #[cfg(feature = "visual-diagnostics")]
    const fn visual_diagnostic_active(&self) -> bool {
        !self.visual_diagnostic.is_final()
    }

    /// Size changes reuse the installed world when the image budget matches.
    pub const fn set_image_budgets(&mut self, textures: TextureQuality, scale: RenderScale) {
        self.graphics_requested.textures = textures;
        self.graphics_requested.scale = scale;
        if self.world.is_none() && self.post.is_none() {
            // Size the first generation correctly, including before map staging.
            self.graphics_applied.scale = scale;
        }
    }

    /// Selects lighting response without changing texture or scene budgets.
    pub fn set_lighting_quality(&mut self, quality: QualityLevel) {
        if self.graphics_requested.lighting_quality != quality
            || self.graphics_requested.textures != self.graphics_applied.textures
        {
            self.cancel_lighting_change();
        }
        self.graphics_requested.lighting_quality = quality;
    }

    /// Records the player's texture filtering setting.
    ///
    /// The three presets are shared samplers, so switching swaps which sampler
    /// a draw's bind group holds; no pixel data is re-uploaded, no bind group
    /// is rebuilt, and the environment binding does not follow it. An empty or
    /// unknown value keeps the default (High). A real change logs the active
    /// preset once and invalidates depth and captures that used the old
    /// sampler. The new value is applied at bind time.
    pub fn request_texture_filtering(&mut self, mode: &str) {
        self.graphics_requested.filtering = TextureFiltering::parse(mode);
    }

    pub const fn anisotropy_supported(&self) -> bool {
        self.textures.anisotropy_supported()
    }

    pub fn set_texture_filtering(&mut self, mode: &str) {
        self.request_texture_filtering(mode);
        self.apply_filtering(self.graphics_requested.filtering);
        self.graphics_applied.filtering = self.filtering;
    }

    fn apply_filtering(&mut self, filtering: TextureFiltering) {
        if filtering == self.filtering {
            return;
        }
        // Cutout and blended depth sample alpha with the selected sampler.
        if let Some(shadow) = &mut self.flashlight_shadow {
            shadow.valid = false;
        }
        if let Some(live) = &mut self.live {
            live.invalidate_depth();
        }
        self.reflection_targets.invalidate();
        self.filtering = filtering;
        logging::info(format!(
            "[wgpu] texture filtering: {} active (trilinear, {}x requested, {}x effective)",
            filtering.name(),
            filtering.anisotropy(),
            if self.anisotropy_supported() {
                filtering.anisotropy()
            } else {
                1
            }
        ));
    }

    /// Switches character self-occlusion and the reviewed mouth fallback together.
    /// A rare preference change rebuilds character materials and pose buffers;
    /// immutable textures and compiled pipelines remain shared. Gameplay poses,
    /// world lighting and floor grounding are untouched.
    pub fn set_real_character_self_shadows(&mut self, enabled: bool) {
        if self.real_character_self_shadows == enabled {
            return;
        }
        self.real_character_self_shadows = enabled;
        self.reflection_targets.invalidate();
        self.characters.set_real_self_shadows(enabled);
        self.sync_pose_visibility();
        self.world_characters = None;
        self.upload_characters_gpu();
        self.ensure_character_blend_pipelines();
    }

    /// Records whether bloom is enabled.
    ///
    /// The gate applies at the next frame's post settings; bloom targets stay
    /// allocated and no resource rebuild is needed.
    pub const fn set_bloom_enabled(&mut self, enabled: bool) {
        self.bloom_requested = enabled;
        self.graphics_requested.bloom = enabled;
    }

    /// Records whether scene anti-aliasing runs.
    ///
    /// The gate applies at the next frame's post settings; the AA target is
    /// allocated on demand and no world resource is rebuilt.
    pub const fn anti_aliasing(&self) -> AntiAliasing {
        self.anti_aliasing_requested
    }

    pub fn try_set_anti_aliasing(
        &mut self,
        mode: AntiAliasing,
        drawable: DrawableSize,
    ) -> Result<(), String> {
        if mode != self.anti_aliasing_requested {
            // A minimized drawable cannot prove a prospective mode will fit.
            let size = if drawable.is_empty() {
                self.drawable_size
            } else {
                drawable
            };
            if size.is_empty() {
                return Err("Restore the window before changing anti-aliasing".into());
            }
            self.check_attachment_admission(size, mode)
                .map_err(|error| format!("Could not change anti-aliasing to {mode:?}: {error}"))?;
            self.release_receiver_history();
            self.anti_aliasing_requested = mode;
            self.graphics_requested.anti_aliasing = mode;
        }
        Ok(())
    }

    /// Records the requested Reflections quality.
    ///
    /// Prepared installation creates or retires probe cubemaps and the planar
    /// target; `Off` disables captures.
    pub const fn set_reflection_quality(&mut self, quality: ReflectionQuality) {
        self.graphics_requested.reflections = quality;
    }

    /// Releases the renderer's quality-fitted texture cache.
    ///
    /// Resident textures stay alive through their `Arc`s until installation
    /// replaces them, so drawing remains valid after cache release.
    pub fn release_profile_textures(&mut self) {
        self.textures.release_profile_textures();
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("texture-cache-released");
    }

    /// The last level upload's counters.
    #[must_use]
    pub const fn level_stats(&self) -> LevelBuildStats {
        self.level_stats
    }

    /// Requests detailed stats for subsequent surface submissions.
    pub(crate) const fn enable_render_stats(&mut self) {
        self.collect_render_stats = true;
    }

    /// The most recently submitted frame's counters, if requested.
    #[must_use]
    pub const fn render_stats(&self) -> RenderStats {
        self.render_stats
    }

    pub(crate) const fn frame_id(&self) -> u64 {
        self.gpu_timer.frame_id()
    }

    pub(crate) const fn acquire_wait(&self) -> Option<std::time::Duration> {
        self.acquire_wait
    }

    pub(crate) const fn display_paced(&self) -> bool {
        !matches!(self.config.present_mode, wgpu::PresentMode::Immediate)
    }

    /// Latest completed GPU render-pass sample; asynchronous readback lag is
    /// described by its unique id and measured renderer frame id.
    #[must_use]
    pub const fn gpu_timing(&self) -> GpuTiming {
        self.gpu_timer.status()
    }

    pub(crate) const fn set_gpu_timing_requested(&mut self, requested: bool) {
        self.gpu_timer.set_requested(requested);
    }

    /// World draw ranges in the loaded level.
    #[must_use]
    pub fn static_batch_count(&self) -> usize {
        self.world.as_ref().map_or(0, |world| world.draws().len())
    }

    /// Prepared prop submesh groups in the loaded level.
    #[must_use]
    pub fn prop_draw_count(&self) -> usize {
        self.world_props
            .as_ref()
            .map_or(0, |props| props.stats().draws)
    }

    /// Decoded prop-model statistics.
    #[must_use]
    pub fn prop_asset_stats(&self) -> crate::engine::props::PropAssetStats {
        self.prop_assets.stats()
    }

    /// World draw ranges per surface family, in `SurfaceKind::ALL` order.
    #[must_use]
    pub fn static_batch_family_breakdown(&self) -> [usize; SurfaceKind::ALL.len()] {
        self.world.as_ref().map_or(
            [0; SurfaceKind::ALL.len()],
            WgpuWorldGeometry::family_breakdown,
        )
    }

    /// Draws one frame's scene.
    ///
    /// The world path: acquire the surface texture, clear colour and depth,
    /// then submit the uploaded world passes from the shared Places camera.
    /// The camera is prepared by the renderer-neutral
    /// [`prepare_world_frame`]; the only coordinate decision made here is its
    /// one clip-space correction.
    /// Retains exactly the last presented game view, independently of world uploads.
    pub fn freeze_transition(&mut self) {
        self.release_receiver_history();
        self.finish_pending_resolve();
        if self.frozen_transition.is_none()
            && self.retiring_frozen_bytes == 0
            && let Some(post) = self.post.as_ref()
            && let Some(size) = post.presented_size()
        {
            let extra = super::postprocess::target_bytes(size, PRESENTED_FORMAT);
            let incoming = self.prepared_install.as_ref().map_or(0, |pending| {
                pending
                    .incoming_peak
                    .saturating_add(pending.auxiliary_texture_budget.resident)
            });
            if self
                .resident_world_charge()
                .saturating_add(incoming)
                .saturating_add(post.attachment_bytes())
                .saturating_add(self.retained_tool_depth_bytes())
                .saturating_add(extra)
                <= self.gpu_budget.limit
            {
                self.frozen_transition = post.freeze(&self.device, &self.queue);
            } else {
                logging::info(
                    "[map-budget] retaining the normal transition without an extra frozen-frame allocation",
                );
            }
        }
    }
    pub fn end_transition(&mut self) {
        if let Some(frame) = self.frozen_transition.take() {
            self.retiring_frozen_bytes = frame.bytes;
            drop(frame);
            self.fence_upload();
        }
    }
    #[must_use]
    pub const fn transition_frozen(&self) -> bool {
        self.frozen_transition.is_some()
    }

    pub(crate) fn render_backdrop(&mut self) {
        self.render_background(startup::Backdrop::Clear);
    }

    pub(crate) fn render_menu_backdrop(&mut self) {
        self.render_background(startup::Backdrop::Menu);
    }

    fn render_background(&mut self, source: startup::Backdrop) {
        self.invalidate_frame();
        self.backdrop = Some(source);
        if self.check_device_lost() {
            return;
        }
        self.ensure_ready();
        if self.fatal.is_none() && !self.needs_configure && !self.drawable_size.is_empty() {
            self.render_startup_frame();
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive frame submission: prepare, encode and present"
    )] // one cohesive frame submission: prepare, encode and present
    pub fn render_scene(
        &mut self,
        camera: RenderCamera,
        workspace: Option<[f32; 4]>,
        inspection: bool,
    ) {
        self.backdrop = None;
        self.acquire_wait = None;
        if self.frozen_transition.is_some() {
            self.render_transition_frame();
            return;
        }
        let trace_started = render_trace_start(self.animation_seconds);
        // Per-frame submission counters: RenderStats and the bench CSV report
        // this frame's reflection captures, which is what the documented
        // "submissions the frame spent on reflections" field means.
        self.reflection_passes = 0;
        if self.check_device_lost() {
            return;
        }
        self.ensure_ready();
        if self.fatal.is_some() || self.needs_configure || self.drawable_size.is_empty() {
            return;
        }
        // A failed refit keeps the previous valid acceleration intact for
        // recovery. Never render a new mesh against that stale silhouette.
        if let Some(error) = &self.dynamic_visibility_error {
            self.mark_fatal(format!("Cannot render movable geometry: {error}"));
            return;
        }
        if self.startup_pipelines.is_some() {
            self.backdrop = Some(startup::Backdrop::Clear);
            self.render_startup_frame();
            return;
        }
        self.ensure_world_pipeline();
        self.ensure_character_blend_pipelines();
        if self.fatal.is_some() {
            return;
        }
        self.poll_device();
        let trace_polled = trace_started.map(|_| std::time::Instant::now());
        if self.fatal.is_some() {
            return;
        }
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resource_frame();
        self.gpu_timer.begin_frame(&self.queue);
        if let Some(characters) = self.world_characters.as_mut()
            && characters.deformation_pending()
        {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("places-character-deformation"),
                });
            if characters.deformation_pending() {
                let _encoded = characters
                    .encode_deformation(&mut encoder, self.gpu_timer.compute_writes("deformation"));
            }
            let _work = crate::engine::perf::workload::span("submit_deform", 1);
            let _submission = self.queue.submit([encoder.finish()]);
        }
        let frame = prepare_world_frame(camera, self.drawable_size)
            .with_occlusion(self.world.as_ref(), self.culling);
        // Animated emissions are level data; advancing them is a handful of
        // uniform writes, and a still material writes nothing.
        let emission_seconds = emission_time(self.animation_seconds);
        if let Some(materials) = self.world_materials.as_mut() {
            materials.update_animations(&self.queue, emission_seconds);
        }
        if let Some(props) = self.world_props.as_mut() {
            props.update_animations(&self.queue, emission_seconds);
        }
        // A merged plane's bounds can include gaps between separate pools.
        let planar_quality = self.reflections.planar_quality(self.lighting_quality);
        let pool_quality = self.reflections.pool_quality(self.lighting_quality);
        if planar_quality.is_none()
            && self.reflection_targets.planar().is_some()
            && self.prepared_install.is_none()
        {
            self.retire_planar();
        }
        let pools = pool_quality.and(Some(&self.reflections.routing));
        // A staged installation can keep the previous target through a
        // resize. Project both the scissor and the depth mask in its pixels.
        let capture_size = self
            .prepared_install
            .as_ref()
            .and_then(|_| self.reflection_targets.planar())
            .map_or_else(
                || planar_size_for(self.drawable_size, planar_quality.unwrap_or_default()),
                |target| target.size,
            );
        let (visible_water, visible_pool) =
            self.water_interactions
                .visible_water(&frame, pools, capture_size);
        let mut plane_index = if planar_quality.is_some() {
            nearest_visible_reflection_plane(
                &self.reflections.routing,
                frame.eye.into(),
                visible_pool,
                &frame.frustum,
                &frame.occlusion,
            )
        } else {
            None
        };
        if plane_index.is_some() && !self.prepare_planar_target(capture_size) {
            plane_index = None;
        }
        self.active_plane = plane_index;
        self.prepare_flashlight_shadow();
        if let Some(live) = self.live.as_mut()
            && let Err(error) = live
                .move_prop_lights(&self.characters, &self.dynamic)
                .and_then(|()| {
                    live.update_attachments(
                        &self.queue,
                        self.characters
                            .dynamic_lights()
                            .lights()
                            .iter()
                            .chain(self.elevator_draws.lights()),
                        self.flashlight,
                        self.remote_flashlight,
                    )
                })
        {
            self.mark_fatal(error);
            return;
        }
        let shadow_work = self.prepare_shadows(&frame);
        let available = self
            .body_capacity()
            .saturating_sub(self.static_visibility.posed.device_bytes());
        if let Some(live) = self.live.as_mut() {
            if let Err(error) = live.probes.update_geometry(
                &self.device,
                &self.queue,
                &self.dynamic_visibility,
                &self.static_visibility.posed,
                available,
            ) {
                self.mark_fatal(error);
                return;
            }
            live.probes.reflections = self.reflection_targets.anchors();
            #[cfg(feature = "visual-diagnostics")]
            live.probes.select(self.visual_diagnostic);
        }
        let beam_work = self.flashlight.is_some_and(|light| light.intensity > 0.0)
            && self
                .flashlight_shadow
                .as_ref()
                .is_some_and(|shadow| !shadow.valid);
        // Geometry and light changes are available now. Let routine probe
        // maintenance yield to the same capture decision used for drawing.
        let pool_view = plane_index
            .filter(|&i| Some(i) == visible_pool && workspace.is_none() && !inspection)
            .zip(pool_quality)
            .map(|(plane, quality)| PoolCapture {
                plane,
                quality,
                frame: self.gpu_timer.frame_id(),
                lamps: self
                    .live
                    .as_ref()
                    .map_or(0, |live| live.probes.lamp_epoch()),
                projection: frame.view_projection,
                eye: frame.eye,
            });
        let retained = pool_view
            .filter(|_| !shadow_work && !beam_work)
            .and_then(|next| self.reusable_pool(&frame, next));
        let refresh = plane_index.filter(|_| retained.is_none());
        let probe_work = if let Some(live) = self.live.as_mut() {
            match live.probes.prepare(
                &self.device,
                &self.queue,
                &live.bindings,
                &frame,
                &self.static_visibility.posed,
                refresh.is_some(),
            ) {
                Ok(work) => work,
                Err(error) => {
                    self.mark_fatal(error);
                    return;
                }
            }
        } else {
            false
        };
        if let Some(live) = &self.live
            && self.static_visibility.bind_geometry(&live.probes)
        {
            self.visibility_replaced();
        }
        self.bind_lighting_visibility();
        self.update_receiver_motion();
        self.prepare_receiver_history(&frame);
        let gather_started = cpu_trace_start(self.animation_seconds);
        let entity_work = self
            .live
            .as_mut()
            .zip(self.installed_level.as_ref())
            .is_some_and(|(live, level)| {
                let actors = self
                    .world_characters
                    .iter()
                    .flat_map(|gpu| gpu.probe_receivers(&self.characters));
                let props = self
                    .world_dynamic
                    .iter()
                    .flat_map(WgpuDynamic::probe_receivers);
                live.entities.prepare(
                    &self.queue,
                    level,
                    actors.chain(props),
                    self.world_dynamic
                        .iter()
                        .flat_map(WgpuDynamic::shadow_blockers),
                    &live.probes,
                    probe_work,
                )
            });
        cpu_trace_finish("entity_receivers", gather_started);
        if shadow_work || probe_work || beam_work || entity_work {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("places-flashlight-visibility-submit"),
                });
            if shadow_work {
                self.encode_shadows(&mut encoder, &frame);
            }
            if beam_work {
                self.encode_flashlight_shadow(&mut encoder);
            }
            if probe_work && let Some(live) = &self.live {
                live.probes
                    .encode(&mut encoder, &self.gpu_timer, &live.bindings.volume);
            }
            if entity_work && let Some(live) = &self.live {
                live.entities.encode(&mut encoder, &self.gpu_timer);
            }
            let _work = crate::engine::perf::workload::span("submit_light", 1);
            let _submission = self.queue.submit([encoder.finish()]);
        }
        let face = self.prepare_cube_face(
            &frame,
            refresh.is_some() || probe_work || shadow_work || beam_work,
        );
        // Pending receiver work survives skipped views. Only an actual
        // capture or visible actor needs the latest pose before drawing.
        let eye_only = refresh.is_none() && face.is_none();
        self.flush_posed_ambient(eye_only.then_some(&frame), true);
        let lights = BeamUniform::new(self.flashlight, self.flashlight_shadow.as_ref());
        if refresh.is_some() || face.is_some() {
            if let Some(pipeline) = self.capture_pipeline.as_mut() {
                pipeline.update_light_uniform(&self.queue, &lights);
            }
            if let Some(pipeline) = self.decal_reflection_pipeline.as_mut() {
                pipeline.update_light_uniform(&self.queue, &lights);
            }
        }
        if let Some(job) = face
            && !self.encode_reflection(&frame, ReflectionView::Cube(job), None)
        {
            self.mark_fatal("Could not render local reflection view".into());
            return;
        }
        let (coverage, eye_commands) = pool_view
            .filter(|_| refresh.is_some())
            .and_then(|view| self.prepare_pool_mask(&frame, view.plane))
            .unzip();
        let captured = refresh.filter(|&index| {
            self.encode_reflection(
                &frame,
                ReflectionView::Plane(index),
                coverage.as_ref().zip(eye_commands),
            )
        });
        let pool = coverage.filter(|_| captured.is_some());
        // Keep sampling in the camera space which actually wrote the image.
        // Reuse never advances its age. Mirrors, a failed capture or leaving
        // the water behind invalidate any previous pool image.
        let sampled = retained.map(|view| view.plane).or(captured);
        let projection = retained.map_or(frame.view_projection, |view| view.projection);
        self.reflection_targets
            .set_pool_capture(retained.or_else(|| captured.and(pool_view)));
        // The main pass samples the frame's real reflection sources (the
        // capture suppressed them for its own submission).
        let probes_resident = !self.reflection_targets.probes().is_empty();
        if let Some(materials) = self.world_materials.as_mut() {
            materials.update_reflection_modes(
                &self.queue,
                sampled,
                probes_resident,
                self.reflections_enabled,
            );
        }
        if self.capture_weather_active {
            self.update_actor_weather(&self.level_environment().storm);
            self.capture_weather_active = false;
        }
        if let Some(characters) = self.world_characters.as_mut() {
            characters.prepare_transparency(&self.queue, &self.characters, &frame, self.culling);
        }
        let environment_template = self.level_environment();
        if let Some(environment) = self.environment.as_mut() {
            let uniform = sampled.and_then(|index| {
                self.reflections.routing.planes.get(index).map(|plane| {
                    (
                        planar_view_projection(projection, plane),
                        [
                            plane.normal[0],
                            plane.normal[1],
                            plane.normal[2],
                            plane.offset,
                        ],
                    )
                })
            });
            let view_uniform = match uniform {
                Some((matrix, plane)) => environment_template.with_planar(matrix, plane),
                None => environment_template,
            };
            let _update_stats = environment.update(&self.queue, &view_uniform);
        }
        let offscreen = self.ensure_post_targets();
        if !offscreen && self.post.is_some() {
            return;
        }
        self.prepare_main_view(
            &frame,
            &lights,
            &environment_template,
            offscreen,
            inspection,
        );
        if let Some(sky) = self.sky.as_ref()
            && let Some(pipeline) = self.sky_pipeline.as_mut()
        {
            let storm = self.effects.snow().map_or(
                [0.0; 4],
                crate::engine::render::common::snow::SnowScene::sky_storm,
            );
            pipeline.upload_camera_with_storm(&self.queue, frame.view_projection, sky, storm);
        }
        // The effect billboards face this frame's camera, so they are synced
        // here, where the prepared frame and the neutral scene are both in
        // scope. The vertex buffers are pre-sized; this writes only the used
        // range.
        if let Some(effects) = self.world_effects.as_mut() {
            effects.sync(
                &self.queue,
                &self.effects,
                [frame.eye.x, frame.eye.y, frame.eye.z],
                frame.view_projection,
                &frame.frustum,
                self.lighting_quality,
            );
        }
        self.blood.update(
            std::mem::take(&mut self.blood_delta),
            &self.characters,
            &self.dynamic,
            self.world_surfaces.as_deref(),
        );
        if self.blood_gpu.is_none() && self.blood.has_geometry() {
            self.blood_gpu = Some(super::effects::WgpuBlood::new(
                &self.device,
                self.textures.fallback(),
            ));
        }
        if let Some(gpu) = self.blood_gpu.as_mut() {
            gpu.sync(
                &self.queue,
                &self.blood,
                &self.characters,
                &self.dynamic,
                frame.eye,
            );
        }
        if self.pistol_gpu.is_none() && self.blood.pistol_mark_count() > 0 {
            match self.create_pistol_decal_gpu() {
                Ok(gpu) => self.pistol_gpu = Some(gpu),
                Err(problem) => logging::warn_once("pistol-impact-sheet", problem),
            }
        }
        if let Some(gpu) = self.pistol_gpu.as_mut() {
            gpu.sync_pistol(
                &self.queue,
                &mut self.blood,
                &self.characters,
                &self.dynamic,
            );
        }
        self.prepare_refraction_frame(&frame, offscreen, visible_water);
        self.last_frame = Some(frame);
        // A frame whose present was skipped (`PLACES_BENCH_NOSWAP`) must not
        // hold the swapchain: discard it before acquiring the next one.
        self.pending_frame = None;
        // Offscreen shading does not need a drawable. Submit it before
        // waiting on the compositor so an unavailable image cannot leave
        // the GPU idle between a reflection refresh and the main view.
        let measure_acquire = trace_started.is_some() || self.gpu_timer.requested();
        let trace_prepared = trace_started.map(|_| std::time::Instant::now());
        let early = if offscreen {
            None
        } else {
            let Some(texture) = self.acquire_scene(measure_acquire) else {
                return;
            };
            Some(texture)
        };
        let trace_encoding = trace_started.map(|_| std::time::Instant::now());
        let mut encoder = self.view_encoder("places-wgpu-frame", &frame);
        let timer = Some(&self.gpu_timer);
        let (totals, resolve) = if let Some(post) = &self.post {
            self.encode_post_into(&mut encoder, post, &frame, timer, workspace, pool.as_ref())
        } else if let Some(texture) = &early {
            let view = texture
                .texture
                .create_view(&wgpu::TextureViewDescriptor::default());
            (self.encode_direct(&mut encoder, &view, &frame, timer), None)
        } else {
            return;
        };
        let commands = encoder.finish();
        let trace_encoded = trace_started.map(|_| std::time::Instant::now());
        let submitted = self.queue.submit([commands]);
        let trace_submitted = trace_started.map(|_| std::time::Instant::now());
        if submitted.is_some() {
            self.finish_receiver_motion();
        }
        let Some(surface) = early.or_else(|| self.acquire_scene(measure_acquire)) else {
            return;
        };
        render_trace_finish(
            [
                trace_started,
                trace_polled,
                trace_prepared,
                trace_encoding,
                trace_encoded,
                trace_submitted,
            ],
            self.acquire_wait,
            self.scene_pipeline
                .as_ref()
                .is_some_and(WorldPipeline::local_architecture),
            captured.and_then(|_| {
                Some(
                    self.reflection_targets
                        .planar()?
                        .paths
                        .as_ref()?
                        .extent
                        .get(),
                )
            }),
        );
        self.pending_frame = Some(PendingFrame {
            surface,
            resolve,
            submitted,
        });
        if self.collect_render_stats {
            self.record_render_stats(totals, &frame);
        }
    }

    fn acquire_scene(&mut self, timed: bool) -> Option<wgpu::SurfaceTexture> {
        let begin = timed.then(std::time::Instant::now);
        let _work = crate::engine::perf::workload::span("acquire", 1);
        let acquired = self.acquire_frame();
        self.acquire_wait = begin.map(|start| start.elapsed());
        match acquired {
            Acquired::Frame(texture) => Some(texture),
            Acquired::Skip => None,
        }
    }

    /// Prepare only the family the same frame encoder will consume. A later
    /// fallback/toggle refreshes its full state, including clearing stale lights.
    fn prepare_main_view(
        &mut self,
        frame: &super::world::WorldFrame,
        lights: &BeamUniform,
        environment: &EnvironmentUniform,
        offscreen: bool,
        inspection: bool,
    ) {
        let camera = super::world::CameraUniform::new(frame.view_projection, frame.eye)
            .with_inspection(inspection);
        if offscreen && let Some(pipeline) = self.receiver_pipeline.as_mut() {
            pipeline.upload_camera(&self.queue, camera);
            if let Some(world) = self.scene_pipeline.as_mut() {
                let paths = self.post.as_ref().and_then(PostProcess::paths);
                world.local_atlas = !inspection
                    && self
                        .live
                        .as_ref()
                        .is_some_and(super::lighting::Lighting::local_atlas_ready);
                self.receiver_history.set_spatial(
                    world.local_atlas
                        && self.live.as_ref().is_some_and(|live| {
                            live.probes.moving_view() && live.probes.shadow_epoch() != 0
                        }),
                );
                world.bind_receivers(&self.device, paths, self.receiver_history.eye());
            }
        }
        let emission = offscreen && self.bloom_requested && self.presentation_settings().blooms();
        let (world, decals, effects) = if offscreen {
            (
                &mut self.scene_pipeline,
                &mut self.decal_scene_pipeline,
                &mut self.effects_scene_pipeline,
            )
        } else {
            (
                &mut self.world_pipeline,
                &mut self.decal_pipeline,
                &mut self.effects_pipeline,
            )
        };
        if let Some(pipeline) = world.as_mut() {
            #[cfg(feature = "visual-diagnostics")]
            pipeline.set_visual_diagnostic(self.visual_diagnostic);
            pipeline.upload_camera(&self.queue, camera);
            pipeline.update_light_uniform(&self.queue, lights);
        }
        if let Some(pipeline) = decals.as_mut() {
            pipeline.upload_camera(&self.queue, camera, environment);
            pipeline.update_light_uniform(&self.queue, lights);
        }
        if let Some(pipeline) = effects.as_mut() {
            pipeline.upload_camera(&self.queue, frame.view_projection, frame.eye);
        }
        if emission && let Some(pipeline) = self.emissive_pipeline.as_mut() {
            pipeline.upload_camera(&self.queue, camera);
        }
    }

    fn reset_refraction(&mut self) {
        let was_active = self.water_active || self.glass_active;
        self.refraction_snapshot = None;
        self.refraction_region = None;
        self.water_active = false;
        self.glass_active = false;
        self.glass_surfaces.clear();
        if let Some(pipeline) = self.scene_pipeline.as_mut() {
            pipeline.bind_refraction(&self.device, None);
            if was_active {
                pipeline.clear_refraction_controls(&self.queue);
            }
        }
    }

    #[cfg(feature = "visual-diagnostics")]
    fn refraction_diagnostics(&self) -> serde_json::Value {
        serde_json::json!({
            "glass_active": self.glass_active,
            "glass_triangles": self.glass_surfaces.len(),
            "snapshot_texel_bytes": self.refraction_snapshot.as_ref().map_or(0, super::refraction::Snapshot::bytes),
            "snapshot_shares_emissive": self.refraction_snapshot.is_some(),
            "scene_copies": u8::from(self.refraction_region.is_some()),
            "scene_copy": self.refraction_region.map(|([x, y], size)| [x, y, size.width, size.height]),
        })
    }

    #[cfg(feature = "visual-diagnostics")]
    fn water_diagnostics(&self) -> serde_json::Value {
        serde_json::json!({
            "active": self.water_active,
            "interactions": self.water_interactions.diagnostics(),
        })
    }

    fn prepare_refraction_frame(
        &mut self,
        frame: &super::world::WorldFrame,
        offscreen: bool,
        visible_water: bool,
    ) {
        use super::refraction;
        let water_active = offscreen && visible_water;
        let glass_bounds = refraction::visible_glass(&self.glass_surfaces, frame);
        let targets = self
            .post
            .as_ref()
            .and_then(|post| offscreen.then_some((post.scene_size()?, post.scene_depth_view()?)));
        // Only refractive glass needs the opaque image. Keep its binding
        // through camera turns, but copy only while a pane is visible.
        let size = if glass_bounds.is_some() {
            targets.map(|(dimensions, _)| dimensions)
        } else if !self.glass_surfaces.is_empty() {
            self.refraction_snapshot
                .as_ref()
                .map(|snapshot| snapshot.size)
        } else {
            None
        };
        if self
            .refraction_snapshot
            .as_ref()
            .map(|snapshot| snapshot.size)
            != size
        {
            self.refraction_snapshot = size.zip(targets).and_then(|_| {
                self.post
                    .as_ref()
                    .and_then(PostProcess::refraction_snapshot)
            });
        }
        if let (Some(snapshot), Some((_, depth))) = (self.refraction_snapshot.as_mut(), targets) {
            snapshot.set_depth(depth);
        }
        let (region, glass_scale) = if let (Some(bounds), Some(snapshot)) =
            (glass_bounds, self.refraction_snapshot.as_ref())
        {
            let scale = refraction::glass_scene_scale(snapshot.size, self.drawable_size);
            let region =
                refraction::scene_copy_region(frame.view_projection, snapshot.size, bounds, scale);
            (Some(region), scale)
        } else {
            (None, glam::Vec2::ZERO)
        };
        if let Some(pipeline) = self.scene_pipeline.as_mut() {
            pipeline.bind_refraction(&self.device, self.refraction_snapshot.as_ref());
            if water_active || self.water_active || region.is_some() || self.glass_active {
                let uniform = self.water_interactions.uniform(
                    frame.view_projection,
                    self.animation_seconds,
                    water_active,
                    glass_scale,
                );
                pipeline.upload_refraction(&self.queue, &uniform);
            }
        }
        self.water_active = water_active;
        self.glass_active = region.is_some();
        self.refraction_region = region;
    }

    // Histories are optional and live outside the mandatory attachment
    // plan. Only acquire them for an already admitted, stationary view.
    fn prepare_receiver_history(&mut self, frame: &super::world::WorldFrame) {
        let (Some(live), Some(post)) = (self.live.as_ref(), self.post.as_ref()) else {
            return;
        };
        // A replacement can take several submissions to retire and
        // allocate. Don't spend the first stable frame on an absent target.
        if self.prepared_install.is_some()
            || self.post_retiring
            || self.publishing_world
            || self.retiring_history_bytes != 0
            || self.runtime_dynamic_dirty
            || self.graphics_requested.scale != self.graphics_applied.scale
            || self.graphics_requested.lighting_quality != self.graphics_applied.lighting_quality
            || self.graphics_requested.reflections != self.graphics_applied.reflections
            || !post.is_ready()
            || post.needs_retirement(
                self.graphics_applied.scale,
                self.drawable_size,
                self.anti_aliasing_requested,
            )
            || !self.receiver_history.begin(
                frame.view_projection,
                live.probes.shadow_epoch(),
                self.active_plane,
            )
        {
            return;
        }
        let mirror = self
            .active_plane
            .and_then(|_| self.reflection_targets.planar());
        let used = self
            .resident_world_charge()
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(self.textures.idle_texel_bytes());
        let spare = self.gpu_budget.limit.saturating_sub(used);
        let previous = self.receiver_history.bytes();
        self.receiver_history.reserve(
            &self.device,
            post.paths(),
            mirror.and_then(|target| target.paths.as_ref()),
            spare,
            self.lighting_quality == QualityLevel::Ultra && self.water_interactions.has_surfaces(),
        );
        if self.receiver_history.bytes() != previous {
            self.refresh_runtime_image_admission();
        }
    }

    fn release_receiver_history(&mut self) {
        self.release_receiver_bindings();
        let bytes = self.receiver_history.bytes();
        if bytes != 0 {
            // Both ordinary and refractive camera groups can own the buffer.
            for pipeline in [&mut self.scene_pipeline, &mut self.capture_pipeline]
                .into_iter()
                .flatten()
            {
                pipeline.bind_receivers(&self.device, None, None);
            }
        }
        self.receiver_history = receiver_history::History::default();
        if bytes != 0 {
            // Submitted draws may still own the old groups. As for a retired
            // planar target, only reclaim the charge at the queue fence.
            self.retiring_history_bytes = self.retiring_history_bytes.saturating_add(bytes);
            self.fence_upload();
        }
    }

    fn live_planar_bytes(&self) -> u64 {
        self.reflection_targets.planar().map_or(0, |target| {
            super::reflections::planar_bytes(target.size, self.capture_view)
        })
    }

    fn settled_world_charge(&self) -> u64 {
        // Runtime uploads are cancelled on staging. Dynamic and planar
        // reserves apply to the surviving allocations, not the retired sum.
        let dynamic = self
            .dynamic_resident_bytes()
            .saturating_sub(self.retiring_dynamic_bytes);
        self.map_gpu_charge
            .saturating_add(self.light_bytes())
            .saturating_add(self.textures.runtime_extra_bytes())
            .saturating_add(self.charge_dynamic_bytes(dynamic))
            .saturating_add(self.live_planar_bytes().saturating_sub(PLANAR_RESERVE))
    }

    fn resident_world_charge(&self) -> u64 {
        let destination = self
            .runtime_dynamic
            .as_ref()
            .map_or(0, GeometryUpload::destination_bytes);
        self.world_charge_with_dynamic(destination, 0, self.retiring_runtime_dynamic_copy)
    }

    fn world_charge_with_dynamic(
        &self,
        destination: u64,
        retiring: u64,
        retiring_copy: bool,
    ) -> u64 {
        let live_dynamic = self.dynamic_resident_bytes().saturating_add(retiring);
        let transfer = if destination != 0 || retiring_copy {
            super::texture::PREPARED_COPY_BYTES
        } else {
            0
        };
        self.map_gpu_charge
            .saturating_add(self.receiver_history.bytes())
            .saturating_add(self.retiring_history_bytes)
            .saturating_add(self.retiring_world_bytes)
            .saturating_add(self.light_bytes())
            .saturating_add(self.charge_dynamic_bytes(live_dynamic.saturating_add(destination)))
            .saturating_add(transfer)
            .saturating_add(self.tool_geometry_transfer_bytes)
            .saturating_add(self.textures.runtime_extra_bytes())
            .saturating_add(
                self.live_planar_bytes()
                    .saturating_add(self.retiring_planar_bytes)
                    .saturating_sub(PLANAR_RESERVE),
            )
    }

    fn pending_world_charge(&self) -> u64 {
        self.prepared_install.as_ref().map_or(0, |pending| {
            pending
                .incoming_peak
                .saturating_add(pending.auxiliary_texture_budget.resident)
        })
    }

    fn live_frame_bytes(&self) -> u64 {
        self.post
            .as_ref()
            .map_or(0, PostProcess::attachment_bytes)
            .saturating_add(self.retained_tool_depth_bytes())
            .saturating_add(self.retained_frozen_bytes())
    }

    fn release_capture_receivers(&mut self) {
        if let Some(pipeline) = self.capture_pipeline.as_mut() {
            pipeline.bind_receivers(&self.device, None, None);
        }
    }

    fn retire_planar(&mut self) {
        self.release_receiver_history();
        self.release_capture_receivers();
        if let Some(target) = self.reflection_targets.take_planar() {
            self.retiring_planar_bytes =
                self.retiring_planar_bytes
                    .saturating_add(super::reflections::planar_bytes(
                        target.size,
                        self.capture_view,
                    ));
            self.active_plane = None;
            self.refresh_environment(); // Detach the binding that owned the old colour view.
            drop(target);
            self.fence_upload();
        }
    }

    fn prepare_cube_face(
        &mut self,
        frame: &super::world::WorldFrame,
        busy: bool,
    ) -> Option<crate::engine::lighting::reflections::refresh::Face> {
        if let Some(live) = &mut self.live {
            self.reflection_targets
                .mark_changes(&live.probes.reflection_changes);
            live.probes.clear_reflection_changes();
        }
        let nearest = if self.reflections_enabled {
            self.world_materials
                .as_ref()
                .zip(self.world.as_ref())
                .and_then(|(materials, world)| {
                    materials.visible_cube_receiver(world.draws(), frame)
                })
                .and_then(|point| {
                    crate::engine::render::common::reflections::nearest_probe(
                        &self.reflections.routing.probe_points,
                        point,
                    )
                })
        } else {
            None
        };
        self.active_probe = nearest.unwrap_or(0);
        let animated = self.water_interactions.has_surfaces()
            || self
                .world_materials
                .as_ref()
                .is_some_and(WorldMaterials::has_animations)
            || self
                .world_props
                .as_ref()
                .is_some_and(WgpuProps::has_animations);
        self.reflection_targets
            .next_face(self.lighting_quality, nearest, animated, busy)
    }

    fn reusable_pool(
        &self,
        frame: &super::world::WorldFrame,
        next: PoolCapture,
    ) -> Option<PoolCapture> {
        let last = self.reflection_targets.planar()?.pool?;
        let plane = self.reflections.routing.planes.get(next.plane)?;
        let height = plane
            .distance(next.eye.to_array())
            .min(plane.distance(last.eye.to_array()));
        if height < 0.1 || !last.reusable_for(next, height) {
            return None;
        }
        let live = self.live.as_ref()?;
        let mirror = CaptureFrame::planar(frame, plane);
        let visible = |bounds: &crate::engine::spatial::Aabb| {
            frame.frustum.intersects_aabb(bounds) || mirror.frustum.intersects_aabb(bounds)
        };
        let changed = live.probes.motion().affects(visible)
            || live.probes.reflection_changes.affects(visible);
        (!changed).then_some(last)
    }

    fn prepare_planar_target(&mut self, size: DrawableSize) -> bool {
        if let Some(target) = self.reflection_targets.planar() {
            if target.size == size || self.prepared_install.is_some() {
                return true;
            }
            self.retire_planar();
            return false;
        }
        if self.retiring_planar_bytes != 0 || self.upload_complete.is_some() {
            match self.upload_window_available() {
                Ok(true) => {}
                Ok(false) => return false,
                Err(error) => {
                    self.mark_fatal(error);
                    return false;
                }
            }
        }
        // Do not spend the incoming world's reserve while a transaction is staged.
        if self.prepared_install.is_some() {
            return false;
        }
        let bytes = super::reflections::planar_bytes(size, self.capture_view);
        let total = self
            .resident_world_charge()
            .saturating_add(self.live_frame_bytes())
            .saturating_add(bytes.saturating_sub(PLANAR_RESERVE));
        if total > self.gpu_budget.limit {
            if total.saturating_sub(self.receiver_history.bytes()) <= self.gpu_budget.limit {
                self.release_receiver_history();
                return false;
            }
            logging::warn_once(
                format!("planar-gpu-budget:{}x{}", size.width, size.height),
                format!(
                    "[map-budget] mirror allocation refused at {}x{}: {total} charged bytes",
                    size.width, size.height
                ),
            );
            return false;
        }
        let _created = self.reflection_targets.ensure_planar(&self.device, size);
        self.refresh_environment();
        true
    }

    fn retained_frozen_bytes(&self) -> u64 {
        self.frozen_transition
            .as_ref()
            .map_or(0, |frame| frame.bytes)
            .saturating_add(self.retiring_frozen_bytes)
    }

    fn retained_tool_depth_bytes(&self) -> u64 {
        self.tool_depth.as_ref().map_or(0, |(size, _)| {
            super::postprocess::target_bytes(*size, super::surface::DEPTH_FORMAT)
        })
    }

    fn planned_tool_depth_bytes(&self, scale: RenderScale) -> u64 {
        if !self.tool_visible() {
            return 0;
        }
        let size = crate::engine::render::common::framebuffer::scene_target_size(
            scale,
            self.drawable_size,
        );
        super::postprocess::target_bytes(size, super::surface::DEPTH_FORMAT)
    }

    fn refresh_runtime_image_admission(&mut self) {
        let base = self
            .resident_world_charge()
            .saturating_sub(self.textures.runtime_extra_bytes())
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(self.pending_world_charge());
        let room = self.gpu_budget.limit.saturating_sub(base);
        self.textures.set_runtime_extra_limit(
            room,
            self.publishing_world || self.prepared_install.is_some(),
        );
    }

    fn prepare_runtime_sources(
        &mut self,
        sources: &[super::texture::TextureSource],
    ) -> Result<(), String> {
        self.release_receiver_history();
        self.refresh_runtime_image_admission();
        self.upload_runtime_sources(sources)
    }

    fn prepare_runtime_sources_with_base(
        &mut self,
        sources: &[super::texture::TextureSource],
        base: u64,
    ) -> Result<(), String> {
        self.textures.set_runtime_extra_limit(
            self.gpu_budget.limit.saturating_sub(base),
            self.publishing_world,
        );
        self.upload_runtime_sources(sources)
    }

    fn upload_runtime_sources(
        &mut self,
        sources: &[super::texture::TextureSource],
    ) -> Result<(), String> {
        let _work = crate::engine::perf::workload::span("runtime_images", sources.len());
        self.textures
            .preflight_runtime_sources(sources, self.device.limits().max_texture_dimension_2d)?;
        for source in sources {
            let _miss = (!self.textures.upload_is_cached(&source.key, source.origin)).then(|| {
                crate::engine::perf::workload::span("runtime_miss", source.image.rgba.len())
            });
            let _image = self.textures.get_or_upload_with_key(
                &self.device,
                &self.queue,
                source.key.clone(),
                &source.image,
                source.origin,
            );
        }
        Ok(())
    }

    fn transition_attachment_bytes(&self, incoming: RenderScale) -> u64 {
        self.post
            .as_ref()
            .map_or(0, |post| {
                let resident = post
                    .attachment_bytes()
                    .saturating_add(self.retained_tool_depth_bytes());
                let projected = |level| {
                    post.planned_attachment_bytes(
                        level,
                        self.drawable_size,
                        self.anti_aliasing_requested,
                    )
                    .saturating_add(self.planned_tool_depth_bytes(level))
                };
                resident
                    .max(projected(self.graphics_applied.scale))
                    .max(projected(incoming))
            })
            .saturating_add(self.retained_frozen_bytes())
    }

    fn retire_post_targets(&mut self) {
        self.release_receiver_history();
        self.invalidate_frame();
        self.tool_depth = None;
        self.refraction_snapshot = None;
        self.refraction_region = None;
        if let Some(pipeline) = self.scene_pipeline.as_mut() {
            pipeline.bind_refraction(&self.device, None);
            pipeline.bind_receivers(&self.device, None, None);
        }
        if let Some(post) = self.post.as_mut() {
            post.retire_targets();
        }
        self.post_retiring = true;
        self.fence_upload();
    }

    /// Ensures the offscreen post targets match the drawable and level.
    ///
    /// Returns true when the post chain is ready to draw. A no-op while the
    /// drawable is empty or the renderer is fatal.
    fn ensure_post_targets(&mut self) -> bool {
        if self.drawable_size.is_empty() {
            return false;
        }
        if self.post.is_some() && self.depth.take().is_some() {
            // Surface fallback depth and the post chain are mutually exclusive.
            self.depth_size = DrawableSize::new(0, 0);
            self.post_retiring = true;
            self.fence_upload();
            return false;
        }
        if self.post_retiring {
            match self.upload_window_available() {
                Ok(false) => return false,
                Ok(true) => self.post_retiring = false,
                Err(error) => {
                    self.mark_fatal(error);
                    return false;
                }
            }
        }
        let Some(post) = self.post.as_ref() else {
            return false;
        };
        let replacement = post
            .planned_attachment_bytes(
                self.graphics_applied.scale,
                self.drawable_size,
                self.anti_aliasing_requested,
            )
            .saturating_add(self.planned_tool_depth_bytes(self.graphics_applied.scale));
        let resident = self
            .resident_world_charge()
            .saturating_add(self.retained_frozen_bytes());
        let limit = self.gpu_budget.limit;
        let replacing = post.needs_retirement(
            self.graphics_applied.scale,
            self.drawable_size,
            self.anti_aliasing_requested,
        );
        if replacing || !post.is_ready() {
            if let Some(pending) = self.prepared_install.as_ref() {
                if post.is_ready() {
                    // Persist the admitted generation until the transaction
                    // commits. The final surface copy scales across a resize.
                    return true;
                }
                let overlap = resident
                    .saturating_add(pending.incoming_peak)
                    .saturating_add(pending.auxiliary_texture_budget.resident)
                    .saturating_add(replacement);
                if overlap > limit {
                    // Do not create a larger generation during a staged load.
                    // The window can still show the existing or frozen frame.
                    return post.is_ready();
                }
            }
            if resident.saturating_add(replacement) > limit {
                logging::warn_once(
                    format!(
                        "post-gpu-budget:{}x{}:{:?}",
                        self.drawable_size.width,
                        self.drawable_size.height,
                        self.anti_aliasing_requested
                    ),
                    format!(
                        "[map-budget] drawable replacement refused: {} charged bytes, limit {limit}; retaining current targets",
                        resident.saturating_add(replacement)
                    ),
                );
                return post.is_ready();
            }
            if replacing {
                self.retire_post_targets();
                return false;
            }
            if self.upload_complete.is_some() {
                match self.upload_window_available() {
                    Ok(true) => {}
                    Ok(false) => return false,
                    Err(error) => {
                        self.mark_fatal(error);
                        return false;
                    }
                }
            }
        }
        let ready = self.ensure_post_generation();
        self.ensure_budgeted_tool_depth(resident, replacement, limit);
        ready
    }

    fn ensure_budgeted_tool_depth(&mut self, resident: u64, replacement: u64, limit: u64) {
        if self.tool_visible() && self.tool_depth.is_none() {
            if let Some(pending) = self.prepared_install.as_ref() {
                let total = resident
                    .saturating_add(pending.incoming_peak)
                    .saturating_add(pending.auxiliary_texture_budget.resident)
                    .saturating_add(replacement);
                if total > limit {
                    return;
                }
            } else if resident.saturating_add(replacement) > limit {
                logging::warn_once(
                    "tool-depth-gpu-budget",
                    "The first-person depth allocation was refused by the map GPU budget",
                );
                return;
            }
            self.prepare_tool_depth();
        }
    }

    fn ensure_post_generation(&mut self) -> bool {
        let settings = self.presentation_settings();
        let Some(post) = self.post.as_mut() else {
            return false;
        };
        post.upload_settings(&self.queue, settings, self.drawable_size);
        let stats = post.ensure(
            &self.device,
            &self.queue,
            self.graphics_applied.scale,
            self.drawable_size,
            self.anti_aliasing_requested,
        );
        let ready = post.is_ready();
        if stats.created {
            if let Some(paths) = self
                .reflection_targets
                .planar()
                .and_then(|p| p.paths.as_ref())
            {
                paths.release_bindings();
            }
            logging::info(format!(
                "[wgpu] post targets: scene {}x{}, bloom {}x{}, presented {}x{}",
                stats.scene.width,
                stats.scene.height,
                stats.bloom.width,
                stats.bloom.height,
                stats.presented.width,
                stats.presented.height,
            ));
            #[cfg(feature = "visual-diagnostics")]
            self.trace_gpu_resources("post-targets-resized");
        }
        ready
    }

    /// Changes presentation without rebuilding or reducing world quality.
    pub const fn set_visual_style(&mut self, style: f32, time: f32) {
        self.visual_style = style;
        self.visual_time = time;
    }

    fn presentation_settings(&self) -> PostSettings {
        #[cfg(feature = "visual-diagnostics")]
        if self.visual_diagnostic_active() {
            return PostSettings::DIAGNOSTIC;
        }
        let mut settings = PostSettings::from_level(self.installed_level.as_ref())
            .with_bloom(self.bloom_requested);
        settings.visual_style = self.visual_style;
        settings.time = if self.visual_style > 0.0 {
            self.visual_time % 600.0
        } else {
            0.0
        };
        settings
    }

    const fn receiver_attachment(
        view: &wgpu::TextureView,
        blend_positions: bool,
    ) -> wgpu::RenderPassColorAttachment<'_> {
        wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                // Bit 23 lies outside both visibility bytes and the
                // six-bit footprint. Only a transparent position target
                // distinguishes helper fragments from overlapping panes.
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    a: if blend_positions { 8_388_608.0 } else { 0.0 },
                    ..wgpu::Color::TRANSPARENT
                }),
                store: wgpu::StoreOp::Store,
            },
        }
    }

    // A reflection can be the first reader of the main path index. Keep
    // all movement pending until an acquired frame also renews pixel history.
    fn update_receiver_motion(&self) {
        if let Some(paths) = self.post.as_ref().and_then(PostProcess::paths)
            && let Some(live) = &self.live
        {
            paths.update(&self.queue, live.probes.motion());
        }
    }

    fn finish_receiver_motion(&mut self) {
        if self
            .post
            .as_ref()
            .is_some_and(|p| p.is_ready() && p.paths().is_some())
            && self.receiver_pipeline.is_some()
            && self.environment.is_some()
            && let Some(live) = self.live.as_mut()
        {
            live.probes.clear_motion();
        }
    }

    // The prepass and colour pass must cover exactly the same mirror texels.
    fn capture_scissor(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        capture_plane: Option<usize>,
        frame: &super::world::WorldFrame,
    ) {
        if let Some(plane) = capture_plane.and_then(|i| self.reflections.routing.planes.get(i))
            && let Some(planar) = self.reflection_targets.planar()
        {
            let ([x, y], extent) =
                self.water_interactions
                    .capture_region(frame.view_projection, planar.size, plane);
            pass.set_scissor_rect(x, y, extent.width, extent.height);
        }
    }

    fn receiver_pass(
        &self,
        layer: PathLayer<'_>,
    ) -> Option<(&super::lighting::receivers::Receivers, &WorldPipeline)> {
        match layer {
            PathLayer::Cube(_) => Some((
                self.reflection_targets.paths.as_ref()?,
                self.capture_receiver_pipeline.as_ref()?,
            )),
            PathLayer::Plane(_, _) => Some((
                self.reflection_targets.planar()?.paths.as_ref()?,
                self.capture_receiver_pipeline.as_ref()?,
            )),
            PathLayer::Opaque | PathLayer::Blend(_) => Some((
                self.post.as_ref()?.paths()?,
                self.receiver_pipeline.as_ref()?,
            )),
        }
    }

    // Move only the eye's geometry pass ahead of a pool capture. Lighting
    // still runs after the reflection, with the main camera's clusters.
    fn prepare_pool_mask(
        &mut self,
        frame: &super::world::WorldFrame,
        index: usize,
    ) -> Option<(pool_visibility::Mask, wgpu::CommandBuffer)> {
        let post = self.post.as_ref()?;
        if self.lighting_programs.get()?.pool_visibility.is_none()
            || self.prepared_install.is_some()
            || self.post_retiring
            || !post.is_ready()
            || post.needs_retirement(
                self.graphics_applied.scale,
                self.drawable_size,
                self.anti_aliasing_requested,
            )
        {
            return None;
        }
        let scene = post.scene_size()?;
        let target = self.reflection_targets.planar()?;
        if post.paths()?.size != scene || target.paths.as_ref()?.size != target.size {
            return None;
        }
        let region = pool_visibility::Region::new(
            frame,
            self.reflections.routing.planes.get(index)?,
            scene,
            target,
        )?;
        self.receiver_pipeline.as_mut()?.upload_camera(
            &self.queue,
            super::world::CameraUniform::new(frame.view_projection, frame.eye),
        );
        // The opaque prepass needs no transparent character pose copies.
        self.prepare_visibility(frame);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("pool-eye-depth"),
            });
        let depth = self.post.as_ref()?.scene_depth_view()?;
        let _draws = self.draw_receivers(
            &mut encoder,
            depth,
            frame,
            Some(&self.gpu_timer),
            PathLayer::Opaque,
            None,
        )?;
        let scratch = self
            .reflection_targets
            .planar()?
            .paths
            .as_ref()?
            .capture_scratch()?;
        let mask = self
            .lighting_programs
            .get()?
            .pool_visibility
            .as_ref()?
            .collect(
                &self.device,
                &self.queue,
                &mut encoder,
                &pool_visibility::Inputs {
                    region,
                    depth,
                    scratch,
                },
                &self.gpu_timer,
            )?;
        Some((mask, encoder.finish()))
    }

    fn draw_receivers(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        frame: &super::world::WorldFrame,
        timer: Option<&GpuTimer>,
        layer: PathLayer<'_>,
        pool: Option<&pool_visibility::Mask>,
    ) -> Option<usize> {
        let inputs = match layer {
            PathLayer::Plane(index, _) => self.capture_inputs(frame, Some(index)),
            PathLayer::Cube(_) => self.capture_inputs(frame, None),
            PathLayer::Opaque | PathLayer::Blend(_) => self.scene_inputs(frame),
        }?;
        let (paths, pipeline) = self.receiver_pass(layer)?;
        let programs = self.lighting_programs.get()?;
        let blend = layer.blend().is_some();
        let depth_load = if let PathLayer::Plane(index, None) = layer
            && self
                .reflections
                .routing
                .planes
                .get(index)
                .is_some_and(|p| p.pool)
            && (pool.is_some() || self.water_interactions.pool.strips().is_some())
        {
            let mut mask = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("planar-water-coverage"),
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            if let Some((visibility, coverage)) = programs.pool_visibility.as_ref().zip(pool) {
                visibility.bind(&mut mask, coverage);
            } else {
                mask.set_pipeline(&programs.tile_clear);
            }
            if let Some(strips) = self.water_interactions.pool.strips() {
                for ([x, y], size) in strips {
                    mask.set_scissor_rect(x, y, size.width, size.height);
                    mask.draw(0..3, 0..1);
                }
            } else {
                self.capture_scissor(&mut mask, inputs.capture_plane, frame);
                mask.draw(0..3, 0..1);
            }
            wgpu::LoadOp::Load
        } else {
            wgpu::LoadOp::Clear(1.0)
        };
        let checkpoint = timer.map(GpuTimer::pass_checkpoint);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("lighting-receivers"),
            color_attachments: &[
                Some(Self::receiver_attachment(&paths.input, blend)),
                Some(Self::receiver_attachment(&paths.normals, false)),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: (!blend).then_some(wgpu::Operations {
                    load: depth_load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: timer.and_then(|t| t.pass_writes(layer.label())),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        self.capture_scissor(&mut pass, inputs.capture_plane, frame);
        let submitted = if let Some(prepared) = layer.blend() {
            pipeline.encode_prepared_transparency(&mut pass, prepared, false)
        } else {
            pipeline.encode_opaque(&mut pass, inputs)
        };
        drop(pass);
        if let (Some(clock), Some(start)) = (timer, checkpoint) {
            clock.record_pass_draws(start, submitted.draw_calls);
        }
        Some(submitted.draw_calls)
    }

    /// Opaque colour uses the same invariant geometry with `LessEqual`.
    /// Reuse the eye prepass only in the frame that produced this mask.
    fn encode_receiver_visibility(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        frame: &super::world::WorldFrame,
        timer: Option<&GpuTimer>,
        layer: PathLayer<'_>,
        pool: Option<&pool_visibility::Mask>,
    ) -> wgpu::LoadOp<f32> {
        let (Some((paths, _)), Some(programs)) =
            (self.receiver_pass(layer), self.lighting_programs.get())
        else {
            return wgpu::LoadOp::Clear(1.0);
        };
        let prepared = matches!(layer, PathLayer::Opaque) && pool.is_some();
        if !prepared {
            let Some(count) = self.draw_receivers(encoder, depth, frame, timer, layer, pool) else {
                return wgpu::LoadOp::Clear(1.0);
            };
            if count == 0 && layer.blend().is_some() {
                return wgpu::LoadOp::Load;
            }
        }
        paths.encode(
            &self.device,
            encoder,
            programs,
            &super::lighting::receivers::Inputs {
                scene: &self.static_visibility,
                history: &self.receiver_history,
                moving: self
                    .live
                    .as_ref()
                    .is_some_and(|live| live.probes.moving_view()),
                layer: layer.lighting(self.post.as_ref()),
            },
            timer,
        );
        wgpu::LoadOp::Load
    }

    fn encode_opaque_scene(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        post: &PostProcess,
        frame: &super::world::WorldFrame,
        timer: Option<&GpuTimer>,
        workspace: Option<[f32; 4]>,
        pool: Option<&pool_visibility::Mask>,
    ) -> Option<WorldDrawTotals> {
        let (scene_view, details) = post.opaque_views(self.environment.is_some())?;
        let depth_view = post.scene_depth_view()?;
        let depth_load = self.encode_receiver_visibility(
            encoder,
            depth_view,
            frame,
            timer,
            PathLayer::Opaque,
            pool,
        );
        // Before installation this pass only clears the target. Metal's
        // vertex/fragment stage boundaries do not exist for that pass.
        let scene_timer = timer.filter(|_| {
            self.scene_pipeline.is_some()
                && self.world.is_some()
                && self.world_textures.is_some()
                && self.world_materials.is_some()
                && self.environment.is_some()
        });
        let checkpoint = scene_timer.map(GpuTimer::pass_checkpoint);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("places-wgpu-scene"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: scene_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR_COLOR),
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: details,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations {
                    // An editor workspace may scissor only the colour pass.
                    load: if workspace.is_some() {
                        wgpu::LoadOp::Clear(1.0)
                    } else {
                        depth_load
                    },
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: scene_timer.and_then(|value| value.pass_writes("scene")),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        // Nonlocal filters and refraction need pixels beyond the docks.
        // Explicit captures and play sessions never supply a workspace.
        if let Some(bounds) = workspace
            && self.editor_ui
            && !self.bloom_requested
            && self.visual_style <= 0.0
            && self.refraction_region.is_none()
            && !post.aa_active()
            && post.scene_size() == Some(self.drawable_size)
            && let Some([x, y, width, height]) = self.drawable_size.ui_scissor(bounds)
        {
            pass.set_scissor_rect(x, y, width, height);
        }
        let (scene_totals, pass_draws) = self.encode_opaque_body(&mut pass, frame);

        drop(pass);
        if let (Some(active_timer), Some(beginning_query)) = (scene_timer, checkpoint) {
            active_timer.record_pass_draws(beginning_query, pass_draws);
        }
        Some(scene_totals)
    }

    /// Encode the scene, overlays and any bloom. Return the last display
    /// operation for the caller to combine with the HUD or run for capture.
    fn encode_post_into(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        post: &PostProcess,
        frame: &super::world::WorldFrame,
        timer: Option<&GpuTimer>,
        workspace: Option<[f32; 4]>,
        pool: Option<&pool_visibility::Mask>,
    ) -> (WorldDrawTotals, Option<super::postprocess::ResolvePath>) {
        let settings = self.presentation_settings();
        let Some(mut totals) =
            self.encode_opaque_scene(encoder, post, frame, timer, workspace, pool)
        else {
            return (WorldDrawTotals::default(), None);
        };
        if let Some(environment) = &self.environment
            && let Some(size) = post.scene_size()
        {
            let mode = self
                .live
                .as_ref()
                .map_or(0, |lighting| lighting.probes.mode);
            let budget = crate::engine::lighting::screen::Budget::new(
                self.graphics_applied.lighting_quality,
                self.graphics_applied.reflections,
            );
            post.compose_lighting(
                encoder,
                &super::screen::Frame {
                    contacts: self.live.as_ref().map(|live| live.entities.contacts()),
                    timer,
                    queue: &self.queue,
                    view: super::screen::View::new(
                        frame,
                        self.reflection_targets.anchors(),
                        size.height,
                        budget,
                        mode,
                    ),
                    environment: environment.bind_group(),
                },
            );
        }
        post.encode_antialias(encoder, timer);
        let diagnostic = self
            .live
            .as_ref()
            .is_some_and(|lighting| lighting.probes.mode >= 2);
        let (transparent, prepared) = if diagnostic {
            (WorldDrawTotals::default(), None)
        } else {
            self.encode_scene_overlays(encoder, frame, timer)
        };
        totals.translucent_draws = transparent.translucent_draws;
        totals.absorb(transparent);
        let blooms =
            !diagnostic && self.bloom_requested && settings.blooms() && totals.emissive_visible;
        if blooms
            && let (Some(pipeline), Some(order)) = (&self.emissive_pipeline, prepared.as_ref())
        {
            let checkpoint = timer.map(GpuTimer::pass_checkpoint);
            if let Some(mut pass) = post.emissive_begin(encoder, timer) {
                let emission_draws = pipeline.encode_emissive(&mut pass, order).draw_calls;
                drop(pass);
                if let (Some(active_timer), Some(beginning_query)) = (timer, checkpoint) {
                    active_timer.record_pass_draws(beginning_query, emission_draws);
                }
            }
            post.encode_blur(encoder, settings.bloom_strength, timer);
        }
        drop(prepared); // Release this eye's ordering scratch before the independent tool view.
        // The resolve (or present copy) lands on the presented target, the
        // backend's default-framebuffer equivalent; the UI blends into it in
        // display space and it is encoded to the sRGB surface afterwards.
        if !diagnostic {
            totals.absorb(self.encode_tool_view(encoder, post, frame));
        }
        (
            totals,
            Some(super::postprocess::resolve_path(settings, blooms)),
        )
    }

    fn encode_scene_overlays<'a>(
        &'a self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &'a super::world::WorldFrame,
        timer: Option<&GpuTimer>,
    ) -> (WorldDrawTotals, Option<PreparedTransparency<'a>>) {
        let Some(post) = self.post.as_ref() else {
            return (WorldDrawTotals::default(), None);
        };
        let refraction = self
            .refraction_snapshot
            .as_ref()
            .zip(self.refraction_region);
        if let Some((snapshot, region)) = refraction {
            post.copy_opaque_scene(encoder, snapshot, region);
        }
        if let (Some(scene), Some(depth)) = (post.resolved_scene_view(), post.scene_depth_view()) {
            // Both passes read the same opaque depth. Refraction changes the
            // colour binding, never the selected geometry or its order.
            let mut prepared = self
                .scene_pipeline
                .as_ref()
                .or(self.receiver_pipeline.as_ref())
                .zip(self.scene_inputs(frame))
                .map(|(pipeline, inputs)| pipeline.prepare_transparency(inputs));
            // A moving pool can also share geometric visibility with
            // the water shader. Wave normals and optics stay per fragment.
            let prepare_water = self.water_active
                && (self.receiver_history.eye().is_some()
                    || super::lighting::receivers::metal_tuning(&self.device));
            if let Some(order) = &mut prepared
                && (order.has_non_water() || (prepare_water && !order.is_empty()))
            {
                let sheet = prepare_water
                    && self
                        .scene_pipeline
                        .as_ref()
                        .is_some_and(WorldPipeline::local_architecture);
                order.resolve_layers(sheet, |layers| {
                    self.encode_receiver_visibility(
                        encoder,
                        depth,
                        frame,
                        timer,
                        PathLayer::Blend(layers),
                        None,
                    )
                });
            }
            let checkpoint = timer.map(GpuTimer::pass_checkpoint);
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("places-refraction-transparency"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: scene,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth,
                    depth_ops: None,
                    stencil_ops: None,
                }),
                timestamp_writes: timer
                    .and_then(|value| value.pass_writes("refraction-transparency")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut transparent = WorldDrawTotals::default();
            if let (Some(pipeline), Some(order)) = (&self.scene_pipeline, &prepared) {
                self.encode_globe_snow(
                    &mut pass,
                    self.effects_scene_pipeline.as_ref(),
                    &mut transparent,
                );
                transparent.absorb(pipeline.encode_prepared_transparency(
                    &mut pass,
                    order,
                    refraction.is_some(),
                ));
                transparent.translucent_draws = transparent.visible_batches;
                // Ambient effects blend over the finished world, outside its sorted ranges.
                self.encode_effects(
                    &mut pass,
                    self.effects_scene_pipeline.as_ref(),
                    &mut transparent,
                );
            }
            drop(pass);
            if let (Some(active_timer), Some(beginning_query)) = (timer, checkpoint) {
                active_timer.record_pass_draws(beginning_query, transparent.draw_calls);
            }
            return (transparent, prepared);
        }
        (WorldDrawTotals::default(), None)
    }

    fn scene_inputs<'a>(
        &'a self,
        frame: &'a super::world::WorldFrame,
    ) -> Option<super::world::WorldEncodeInputs<'a>> {
        Some(super::world::WorldEncodeInputs {
            handheld: false,
            visibility: Some(&self.visibility),
            refraction: false,
            geometry: self.world.as_ref()?,
            textures: self.world_textures.as_ref()?,
            materials: self.world_materials.as_ref()?,
            environment: self.environment.as_ref()?.bind_group(),
            props: self.world_props.as_ref(),
            dynamic: self.world_dynamic.as_ref(),
            characters: self.world_characters.as_ref(),
            capture_plane: None,
            filtering: self.filtering,
            frame,
            cull: self.culling,
        })
    }

    fn capture_inputs<'a>(
        &'a self,
        frame: &'a super::world::WorldFrame,
        capture_plane: Option<usize>,
    ) -> Option<super::world::WorldEncodeInputs<'a>> {
        Some(super::world::WorldEncodeInputs {
            capture_plane,
            environment: self.environment.as_ref()?.capture_bind_group(),
            ..self.scene_inputs(frame)?
        })
    }

    fn scene_sky(&self) -> Option<(&WgpuSky, &SkyPipeline)> {
        #[cfg(feature = "visual-diagnostics")]
        if self.visual_diagnostic_active() {
            return None;
        }
        self.sky.as_ref().zip(self.sky_pipeline.as_ref())
    }

    /// Encodes the opaque and cutout body, including decals, before refraction.
    fn encode_opaque_body<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        frame: &'a super::world::WorldFrame,
    ) -> (WorldDrawTotals, usize) {
        let mut additional_draws = 0_usize;
        let (Some(pipeline), Some(inputs)) = (&self.scene_pipeline, self.scene_inputs(frame))
        else {
            return (WorldDrawTotals::default(), 0);
        };
        #[cfg(feature = "visual-diagnostics")]
        let diagnostic_active = self.visual_diagnostic_active();
        #[cfg(not(feature = "visual-diagnostics"))]
        let diagnostic_active = false;
        // The night sky paints the cleared background first; the world body
        // draws over it with depth testing, so a solid ceiling always hides it.
        if let Some((sky, sky_pipeline)) = self.scene_sky() {
            sky_pipeline.encode_scene(pass, sky, self.filtering);
            additional_draws = additional_draws.saturating_add(1);
        }
        let mut totals = pipeline.encode_opaque(pass, inputs);
        if !diagnostic_active {
            self.encode_decals(pass, self.decal_scene_pipeline.as_ref(), frame, &mut totals);
        }
        (totals, totals.draw_calls.saturating_add(additional_draws))
    }

    /// Interior particles depth-test against the diorama and blend under glass.
    fn encode_globe_snow<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        pipeline: Option<&'a EffectsPipeline>,
        totals: &mut WorldDrawTotals,
    ) {
        #[cfg(feature = "visual-diagnostics")]
        if self.visual_diagnostic_active() {
            return;
        }
        if let (Some(effects), Some(effect_pipeline)) = (&self.world_effects, pipeline) {
            let drawn = effects.encode(pass, effect_pipeline, self.filtering, true);
            totals.draw_calls = totals.draw_calls.saturating_add(drawn.draws);
            totals.visible_batches = totals.visible_batches.saturating_add(drawn.draws);
            totals.visible_vertices = totals.visible_vertices.saturating_add(drawn.vertices);
            totals.visible_indices = totals.visible_indices.saturating_add(drawn.indices);
            totals.texture_binds = totals.texture_binds.saturating_add(drawn.texture_binds);
            totals
                .effect_geometry
                .record(drawn.vertices, drawn.draws, true);
        }
    }

    pub(crate) fn globe_sample(&self) -> (u32, Option<[f32; 3]>) {
        self.world_effects
            .as_ref()
            .map_or((0, None), WgpuEffects::globe_sample)
    }

    /// Encodes the effect pass and folds its counters into `totals`.
    ///
    /// `pipeline` must match the pass's colour format (the offscreen scene
    /// target or the main surface). The encode itself is one draw per distinct
    /// effect material over the pre-sized vertex/index buffers.
    fn encode_effects<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        pipeline: Option<&'a EffectsPipeline>,
        totals: &mut WorldDrawTotals,
    ) {
        #[cfg(feature = "visual-diagnostics")]
        if self.visual_diagnostic_active() {
            return;
        }
        if let Some(effect_pipeline) = pipeline {
            for marks in [self.blood_gpu.as_ref(), self.pistol_gpu.as_ref()]
                .into_iter()
                .flatten()
                .filter(|marks| marks.vertex_count() > 0)
            {
                marks.encode(pass, effect_pipeline, self.filtering);
                totals.draw_calls = totals.draw_calls.saturating_add(1);
                totals.effect_geometry.record(marks.vertex_count(), 1, true);
                totals.visible_vertices =
                    totals.visible_vertices.saturating_add(marks.vertex_count());
            }
        }
        let (Some(effects), Some(effects_pipeline)) = (self.world_effects.as_ref(), pipeline)
        else {
            return;
        };
        let effect_totals = effects.encode(pass, effects_pipeline, self.filtering, false);
        totals
            .effect_geometry
            .record(effect_totals.vertices, effect_totals.draws, true);
        totals.draw_calls = totals.draw_calls.saturating_add(effect_totals.draws);
        totals.visible_batches = totals.visible_batches.saturating_add(effect_totals.draws);
        totals.visible_vertices = totals
            .visible_vertices
            .saturating_add(effect_totals.vertices);
        totals.visible_indices = totals.visible_indices.saturating_add(effect_totals.indices);
        totals.texture_binds = totals
            .texture_binds
            .saturating_add(effect_totals.texture_binds);
    }

    /// Appends decals and their actual draws to either scene or capture totals.
    fn encode_decals<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        pipeline: Option<&'a DecalPipeline>,
        frame: &'a super::world::WorldFrame,
        totals: &mut WorldDrawTotals,
    ) {
        let (Some(decals), Some(decal_pipeline)) = (self.decals.as_ref(), pipeline) else {
            return;
        };
        let decal_totals = decals.encode(
            pass,
            decal_pipeline,
            super::decals::DecalEncodeInputs {
                filtering: self.filtering,
                frame,
                cull: self.culling,
            },
        );
        totals.draw_calls = totals.draw_calls.saturating_add(decal_totals.draw_calls);
        totals.visible_batches = totals
            .visible_batches
            .saturating_add(decal_totals.visible_batches);
        totals.visible_vertices = totals
            .visible_vertices
            .saturating_add(decal_totals.visible_vertices);
        totals.visible_indices = totals
            .visible_indices
            .saturating_add(decal_totals.visible_indices);
        totals.texture_binds = totals
            .texture_binds
            .saturating_add(decal_totals.texture_binds);
    }

    /// Encodes the world body directly into `target`, without tone, grade or
    /// bloom: the fallback when no post targets could be created.
    fn encode_direct(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        frame: &super::world::WorldFrame,
        timer: Option<&GpuTimer>,
    ) -> WorldDrawTotals {
        let mut totals = WorldDrawTotals::default();
        let mut additional_draws = 0_usize;
        let direct_timer = timer.filter(|_| {
            self.depth.is_some()
                && self.world_pipeline.is_some()
                && self.world.is_some()
                && self.world_textures.is_some()
                && self.world_materials.is_some()
                && self.environment.is_some()
        });
        let checkpoint = direct_timer.map(GpuTimer::pass_checkpoint);
        let depth_attachment =
            self.depth
                .as_ref()
                .map(|depth| wgpu::RenderPassDepthStencilAttachment {
                    view: &depth.view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("places-wgpu-world"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(self.direct_clear_color()),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: depth_attachment,
            timestamp_writes: direct_timer.and_then(|value| value.pass_writes("direct-scene")),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        if self.depth.is_some()
            && let (Some(pipeline), Some(world), Some(textures), Some(materials), Some(environment)) = (
                self.world_pipeline.as_ref(),
                self.world.as_ref(),
                self.world_textures.as_ref(),
                self.world_materials.as_ref(),
                self.environment.as_ref(),
            )
        {
            #[cfg(feature = "visual-diagnostics")]
            let diagnostic_active = self.visual_diagnostic_active();
            #[cfg(not(feature = "visual-diagnostics"))]
            let diagnostic_active = false;
            // The sky background, drawn before the world exactly like the
            // offscreen scene body.
            if let Some((sky, sky_pipeline)) = self.scene_sky() {
                sky_pipeline.encode_surface(&mut pass, sky, self.filtering);
                additional_draws = additional_draws.saturating_add(1);
            }
            let inputs = super::world::WorldEncodeInputs {
                handheld: false,
                visibility: Some(&self.visibility),
                refraction: false,
                geometry: world,
                textures,
                materials,
                environment: environment.bind_group(),
                props: self.world_props.as_ref(),
                dynamic: self.world_dynamic.as_ref(),
                characters: self.world_characters.as_ref(),
                capture_plane: None,
                filtering: self.filtering,
                frame,
                cull: self.culling,
            };
            totals = pipeline.encode_opaque(&mut pass, inputs);
            if !diagnostic_active {
                self.encode_decals(&mut pass, self.decal_pipeline.as_ref(), frame, &mut totals);
            }
            self.encode_globe_snow(&mut pass, self.effects_pipeline.as_ref(), &mut totals);
            let transparent = pipeline.encode_transparency(&mut pass, inputs);
            totals.translucent_draws = transparent.visible_batches;
            totals.absorb(transparent);
            self.encode_effects(&mut pass, self.effects_pipeline.as_ref(), &mut totals);
        }
        drop(pass);
        if let (Some(active_timer), Some(beginning_query)) = (direct_timer, checkpoint) {
            active_timer.record_pass_draws(
                beginning_query,
                totals.draw_calls.saturating_add(additional_draws),
            );
        }
        totals
    }

    const fn direct_clear_color(&self) -> wgpu::Color {
        if super::surface::target_is_raw_display(self.config.format) {
            wgpu::Color {
                r: 0.08,
                g: 0.08,
                b: 0.09,
                a: 1.0,
            }
        } else {
            CLEAR_COLOR_SRGB
        }
    }

    /// Builds the world pipeline for the configured surface format.
    ///
    /// Called before encoding a frame; rebuilds the pipeline only when the
    /// format changed (a recreated surface can legitimately report a different
    /// preferred format). The camera binding is format-independent and
    /// survives, and so are the per-texture bind groups: they are created
    /// against the texture cache's layout, which outlives every pipeline.
    fn ensure_world_pipeline(&mut self) {
        if self.world_pipeline.as_ref().map(WorldPipeline::format) == Some(self.config.format) {
            return;
        }
        let world = startup::WorldPipelines::new(
            &self.device,
            self.config.format,
            self.textures.layout(),
            &self.material_layout,
            &self.environment_layout,
        );
        self.prepare_all_auxiliary();
        world.install(self);
        logging::info(format!(
            "[wgpu] world pipeline for surface format {:?}",
            self.config.format
        ));
    }

    pub fn set_ui_images(&mut self, images: Vec<crate::engine::render::UiImage>) {
        self.ui_images = images.into_iter().take(24).collect();
    }

    /// Selects editor artwork; the format-specific pipeline is rebuilt lazily.
    pub fn set_editor_ui(&mut self) {
        if !self.editor_ui {
            self.editor_ui = true;
            self.ui = None;
        }
    }

    /// Builds the UI pipeline and uploads its committed atlas once per format.
    fn ensure_ui_pipeline(&mut self, format: wgpu::TextureFormat) {
        if self.ui.as_ref().map(UiRenderer::format) != Some(format) {
            let mut pipeline = crate::engine::perf::loading::StageTimer::new("renderer-pipelines");
            self.ui = Some(UiRenderer::new(
                &self.device,
                &self.queue,
                format,
                self.editor_ui,
            ));
            pipeline.step("ui-and-font-upload");
        }
        if let Some(ui) = self.ui.as_mut() {
            ui.set_images(&self.device, &self.queue, &self.ui_images);
        }
    }

    /// Draws the 2D UI vertex list into the frame acquired by `render_scene`.
    ///
    /// The 480x272 logical HUD, drawn after
    /// the scene resolve, with depth testing off and straight-alpha blending.
    /// The caller must run it between `render_scene` and `present`; with no
    /// acquired frame it is a no-op. Empty lists still finish the resolve.
    pub fn render_ui(&mut self, ui_vertices: &[Vertex]) {
        if self.check_device_lost() {
            return;
        }
        if self.fatal.is_some() || self.drawable_size.is_empty() {
            return;
        }
        // The capture replays the HUD when the direct fallback is active; the
        // post path's presented target already carries it.
        self.last_ui.clear();
        self.last_ui.extend_from_slice(ui_vertices);
        let presented_ready = self
            .post
            .as_ref()
            .and_then(PostProcess::presented_view)
            .is_some();
        if presented_ready && self.backdrop.is_none() {
            self.render_ui_into_presented(ui_vertices);
        } else if !ui_vertices.is_empty() {
            self.render_ui_into_surface(ui_vertices);
        }
    }

    /// The presented target's pixel size for the active level.
    ///
    /// The UI's viewport is computed against the presented target itself, so
    /// the HUD renders at drawable
    /// resolution even when the scene target is reduced under Low.
    fn presented_drawable(&self) -> DrawableSize {
        self.post
            .as_ref()
            .and_then(PostProcess::presented_size)
            .unwrap_or(self.drawable_size)
    }

    fn finish_pending_resolve(&mut self) {
        if self
            .pending_frame
            .as_ref()
            .is_some_and(|frame| frame.resolve.is_some())
        {
            self.render_ui_into_presented(&[]);
        }
    }

    /// A normal resolve and HUD share one pass. A restored frozen frame
    /// or an additional overlay must load its existing presented pixels.
    fn render_ui_into_presented(&mut self, ui_vertices: &[Vertex]) {
        if self.pending_frame.is_none() {
            return;
        }
        if !ui_vertices.is_empty() {
            self.ensure_ui_pipeline(PRESENTED_FORMAT);
            if self.fatal.is_some() {
                return;
            }
        }
        let drawable = self.presented_drawable();
        let (Some(post), Some(frame)) = (&self.post, &mut self.pending_frame) else {
            return;
        };
        let surface = frame
            .surface
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-wgpu-presented"),
            });
        let timer = Some(&self.gpu_timer);
        let overlay = self.ui.as_mut().filter(|_| !ui_vertices.is_empty());
        if let Some(path) = frame.resolve.take() {
            let Some(mut pass) = post.resolve_begin(&mut encoder, path, timer) else {
                return;
            };
            if let Some(ui) = overlay {
                let _stats = ui.draw(&self.device, &self.queue, &mut pass, drawable, ui_vertices);
            }
        } else if let Some(ui) = overlay
            && let Some(presented) = post.presented_view()
        {
            let _stats = ui.encode(
                &self.device,
                &self.queue,
                &mut encoder,
                (presented, drawable),
                ui_vertices,
                timer,
            );
        }
        post.encode_present_to(&mut encoder, &surface, Some(&self.gpu_timer));
        frame.submitted = self.queue.submit([encoder.finish()]);
        self.gpu_timer.finish_frame_submitted(&self.queue);
    }

    fn render_transition_frame(&mut self) {
        self.ensure_ready();
        let offscreen = self.ensure_post_targets();
        if !offscreen && self.post.is_some() {
            return;
        }
        if self.fatal.is_some() || self.needs_configure || self.drawable_size.is_empty() {
            return;
        }
        self.gpu_timer.begin_frame(&self.queue);
        let frame = match self.acquire_frame() {
            Acquired::Frame(frame) => frame,
            Acquired::Skip => return,
        };
        self.pending_frame = Some(PendingFrame {
            surface: frame,
            resolve: None,
            submitted: None,
        });
        if let (Some(post), Some(frozen)) = (&self.post, &self.frozen_transition) {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("places-frozen-transition"),
                });
            post.restore_frozen(&mut encoder, frozen);
            let _submission = self.queue.submit([encoder.finish()]);
        }
    }

    /// The direct fallback path's UI: no presented target exists, so the HUD
    /// blends straight into the sRGB surface.
    fn render_ui_into_surface(&mut self, ui_vertices: &[Vertex]) {
        self.ensure_ui_pipeline(self.config.format);
        if self.fatal.is_some() {
            return;
        }
        let Some(frame) = self.pending_frame.as_ref() else {
            return;
        };
        let Some(ui) = self.ui.as_mut() else {
            return;
        };
        let view = frame
            .surface
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let _draw_stats = ui.render(
            &self.device,
            &self.queue,
            &view,
            ui_vertices,
            self.drawable_size,
            Some(&mut self.gpu_timer),
        );
    }

    fn update_actor_weather(&mut self, storm: &crate::engine::render::common::storm::StormUniform) {
        if let Some(characters) = self.world_characters.as_mut() {
            characters.update_storm(&self.queue, storm);
        }
        if let Some(dynamic) = self.world_dynamic.as_mut() {
            dynamic.update_storm(&self.queue, storm);
        }
    }

    fn clear_capture_weather(&mut self) {
        let mut clear_atmosphere = self.level_environment();
        clear_atmosphere.storm = crate::engine::render::common::storm::StormUniform::default();
        self.update_actor_weather(&clear_atmosphere.storm);
        self.capture_weather_active = true;
        if let Some(binding) = self.environment.as_mut() {
            let _updated = binding.update(&self.queue, &clear_atmosphere);
        }
    }

    /// Give each reflected view its own light clusters, clipping and actor order.
    fn prepare_capture(
        &mut self,
        frame: &super::world::WorldFrame,
        view: ReflectionView,
    ) -> Option<super::world::WorldFrame> {
        self.clear_capture_weather();
        let capture = match view {
            ReflectionView::Plane(index) => {
                CaptureFrame::planar(frame, self.reflections.routing.planes.get(index)?)
            }
            ReflectionView::Cube(job) => {
                let centre = self.reflection_targets.probes().get(job.probe)?.position;
                CaptureFrame::new(
                    probe_face_view_projection(centre, job.side),
                    glam::Vec3::from_array(centre),
                )
            }
        };
        if let (Some(sky), Some(pipeline)) = (self.sky.as_ref(), self.sky_pipeline.as_mut()) {
            pipeline.upload_camera_with_storm(&self.queue, capture.view_projection, sky, [0.0; 4]);
        }
        let mut capture_frame = capture.world_frame().with_clipped_occlusion(
            self.world.as_ref(),
            self.culling,
            capture.clip_plane,
        );
        // Reuse the padded sampling footprint before preparing visibility
        // and transparency. Keep the actual camera and full mirror target.
        if let ReflectionView::Plane(index) = view
            && let Some(plane) = self.reflections.routing.planes.get(index)
            && let Some(planar) = self.reflection_targets.planar()
        {
            let region =
                self.water_interactions
                    .capture_region(capture.view_projection, planar.size, plane);
            if self.culling {
                capture_frame.restrict_culling(planar.size, region);
            }
            if let Some(paths) = &planar.paths {
                paths.set_capture_region(&self.queue, region);
            }
        }
        if let Some(characters) = self.world_characters.as_mut() {
            characters.prepare_transparency(
                &self.queue,
                &self.characters,
                &capture_frame,
                self.culling,
            );
        }
        let paths = match view {
            ReflectionView::Cube(_) => self.reflection_targets.paths.as_ref(),
            ReflectionView::Plane(_) => self.reflection_targets.planar()?.paths.as_ref(),
        }
        .filter(|_| self.lighting_programs.get().is_some());
        let pipeline = self.capture_pipeline.as_mut()?;
        pipeline.local_atlas = self
            .live
            .as_ref()
            .is_some_and(super::lighting::Lighting::local_atlas_ready);
        pipeline.bind_receivers(
            &self.device,
            paths,
            view.plane().and_then(|_| self.receiver_history.mirror()),
        );
        self.capture_receiver_pipeline.as_mut()?.upload_camera(
            &self.queue,
            super::world::CameraUniform::new(capture.view_projection, capture.eye)
                .with_clip_plane(capture.clip_plane),
        );
        pipeline.upload_camera(
            &self.queue,
            super::world::CameraUniform::new(capture.view_projection, capture.eye)
                .with_clip_plane(capture.clip_plane),
        );
        self.decal_reflection_pipeline.as_mut()?.upload_camera(
            &self.queue,
            super::world::CameraUniform::new(capture.view_projection, capture.eye)
                .with_clip_plane(capture.clip_plane),
            self.environment.as_ref()?.uploaded_uniform(),
        );
        Some(capture_frame)
    }

    fn prepare_visibility(&mut self, frame: &super::world::WorldFrame) {
        if self.culling {
            self.visibility.prepare(
                frame,
                self.world.as_ref(),
                self.world_props.as_ref(),
                self.world_dynamic.as_ref(),
                self.world_characters.as_ref(),
            );
        }
    }

    fn geometry_encoder(
        &mut self,
        label: &'static str,
        frame: &super::world::WorldFrame,
    ) -> wgpu::CommandEncoder {
        self.prepare_visibility(frame);
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        if let Some(characters) = self.world_characters.as_mut() {
            characters.encode_blend_poses(&mut encoder);
        }
        encoder
    }

    fn view_encoder(
        &mut self,
        label: &'static str,
        frame: &super::world::WorldFrame,
    ) -> wgpu::CommandEncoder {
        let mut encoder = self.geometry_encoder(label, frame);
        if let Some(live) = &mut self.live {
            live.clusters.encode(
                &mut encoder,
                &self.queue,
                &self.gpu_timer,
                frame.view_projection,
            );
        }
        encoder
    }

    fn reflection_pass<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        view: ReflectionView,
        depth_load: wgpu::LoadOp<f32>,
        resume: bool,
    ) -> Option<wgpu::RenderPass<'a>> {
        let (color, depth, label, clear) = match view {
            ReflectionView::Plane(index) => {
                let planar = self.reflection_targets.planar()?;
                (
                    planar.view(),
                    planar.depth_view(),
                    if resume { "plane-blend" } else { "planar" },
                    if self.reflections.routing.planes.get(index)?.pool {
                        wgpu::Color::TRANSPARENT
                    } else {
                        CLEAR_COLOR
                    },
                )
            }
            ReflectionView::Cube(face) => {
                let (color, depth) = self.reflection_targets.face_views(face)?;
                (
                    color,
                    depth,
                    if resume {
                        "cube-blend"
                    } else {
                        "reflection-face"
                    },
                    wgpu::Color::BLACK,
                )
            }
        };
        Some(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: if resume {
                        wgpu::LoadOp::Load
                    } else {
                        wgpu::LoadOp::Clear(clear)
                    },
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth,
                depth_ops: Some(wgpu::Operations {
                    load: depth_load,
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: self.gpu_timer.pass_writes(label),
            occlusion_query_set: None,
            multiview_mask: None,
        }))
    }

    fn reflection_receivers(
        &self,
        view: ReflectionView,
    ) -> Option<(&wgpu::TextureView, PathLayer<'static>)> {
        match view {
            ReflectionView::Cube(job) => self
                .reflection_targets
                .face_views(job)
                .map(|(_, depth)| (depth, PathLayer::Cube(None))),
            ReflectionView::Plane(index) => self
                .reflection_targets
                .planar()
                .map(|p| (p.depth_view(), PathLayer::Plane(index, None))),
        }
    }

    /// Submit before another view reuses the camera, clusters or character indices.
    fn encode_reflection(
        &mut self,
        frame: &super::world::WorldFrame,
        view: ReflectionView,
        prepared: Option<(&pool_visibility::Mask, wgpu::CommandBuffer)>,
    ) -> bool {
        let (pool, eye) = prepared.unzip();
        let Some(capture_frame) = self.prepare_capture(frame, view) else {
            return false;
        };
        let mut encoder = self.view_encoder("places-wgpu-reflection", &capture_frame);
        let (Some(capture_pipeline), Some(capture_decal_pipeline), Some(inputs)) = (
            self.capture_pipeline.as_ref(),
            self.decal_reflection_pipeline.as_ref(),
            self.capture_inputs(&capture_frame, view.plane()),
        ) else {
            return false;
        };
        let Some((depth, layer)) = self.reflection_receivers(view) else {
            return false;
        };
        let depth_load = self.encode_receiver_visibility(
            &mut encoder,
            depth,
            &capture_frame,
            Some(&self.gpu_timer),
            layer,
            pool,
        );
        let mut checkpoint = self.gpu_timer.pass_checkpoint();
        let pass_draws;
        {
            let Some(mut pass) = self.reflection_pass(&mut encoder, view, depth_load, false) else {
                return false;
            };
            self.capture_scissor(&mut pass, view.plane(), &capture_frame);
            if let (Some(sky), Some(sky_pipeline)) = (self.sky.as_ref(), self.sky_pipeline.as_ref())
            {
                sky_pipeline.encode_capture(&mut pass, sky, self.filtering);
            }
            let mut capture_draws = capture_pipeline.encode_opaque(&mut pass, inputs);
            self.encode_decals(
                &mut pass,
                Some(capture_decal_pipeline),
                &capture_frame,
                &mut capture_draws,
            );
            let order = capture_pipeline.prepare_transparency(inputs);
            let opaque = capture_draws
                .draw_calls
                .saturating_add(usize::from(self.sky.is_some()));
            // Once opaque colour has consumed its answers, use the same
            // attachments for reflected transparency. Unlike the main eye,
            // a cube sees water from many directions and shares the index.
            let prefix = if matches!(depth_load, wgpu::LoadOp::Load)
                && match view {
                    ReflectionView::Plane(_) => order.has_non_water(),
                    ReflectionView::Cube(_) => !order.is_empty(),
                } {
                drop(pass);
                self.gpu_timer.record_pass_draws(checkpoint, opaque);
                let _load = self.encode_receiver_visibility(
                    &mut encoder,
                    depth,
                    &capture_frame,
                    Some(&self.gpu_timer),
                    match view {
                        ReflectionView::Plane(index) => PathLayer::Plane(index, Some(&order)),
                        ReflectionView::Cube(_) => PathLayer::Cube(Some(&order)),
                    },
                    None,
                );
                checkpoint = self.gpu_timer.pass_checkpoint();
                let Some(next) = self.reflection_pass(&mut encoder, view, wgpu::LoadOp::Load, true)
                else {
                    return false;
                };
                pass = next;
                self.capture_scissor(&mut pass, view.plane(), &capture_frame);
                0_usize
            } else {
                opaque
            };
            pass_draws = prefix.saturating_add(
                capture_pipeline
                    .encode_prepared_transparency(&mut pass, &order, false)
                    .draw_calls,
            );
        }
        self.gpu_timer.record_pass_draws(checkpoint, pass_draws);
        if let ReflectionView::Cube(job) = view {
            self.reflection_targets
                .publish(job, &self.queue, &mut encoder, &self.gpu_timer);
        } else {
            self.reflection_passes = self.reflection_passes.saturating_add(1);
        }
        // The two cameras have distinct receiver uniforms. The mask must
        // precede its capture, but does not need its own queue submission.
        if self
            .queue
            .submit(eye.into_iter().chain([encoder.finish()]))
            .is_none()
        {
            self.mark_fatal("GPU reflection submission failed".into());
            return false;
        }
        true
    }

    /// Records one frame's world submission into the neutral counters.
    fn record_render_stats(&mut self, totals: WorldDrawTotals, frame: &super::world::WorldFrame) {
        let _work = crate::engine::perf::workload::span("extra_stats", totals.dynamic_draws);
        let world = self.world.as_ref().map_or_default(WgpuWorldGeometry::stats);
        let props = self.world_props.as_ref().map_or_default(WgpuProps::stats);
        let dynamic = self
            .world_dynamic
            .as_ref()
            .map_or_default(WgpuDynamic::stats);
        let geometry = crate::engine::render::common::stats::SceneVisibility {
            world: self.world.as_ref().map_or_else(Default::default, |scene| {
                scene.geometry_visibility(frame, self.culling)
            }),
            props: self
                .world_props
                .as_ref()
                .map_or_else(Default::default, |scene| {
                    scene.geometry_visibility(frame, self.culling)
                }),
            dynamic: self
                .world_dynamic
                .as_ref()
                .map_or_else(Default::default, |scene| {
                    scene.geometry_visibility(frame, self.culling)
                }),
            characters: self
                .world_characters
                .as_ref()
                .map_or_else(Default::default, |scene| {
                    scene.geometry_visibility(frame, self.culling)
                }),
            decals: self.decals.as_ref().map_or_else(Default::default, |scene| {
                scene.geometry_visibility(frame, self.culling)
            }),
            effects: totals.effect_geometry,
        };
        let visibility = geometry.total();
        let characters = self
            .world_characters
            .as_ref()
            .map_or_default(WgpuCharacters::stats);
        let decals = self
            .decals
            .as_ref()
            .map_or_default(super::decals::WgpuDecals::stats);
        self.render_stats = RenderStats {
            geometry,
            total_vertices: visibility.eligible_vertices,
            visible_vertices: visibility.visible_vertices,
            visible_indices: totals.visible_indices,
            culled_vertices: visibility
                .eligible_vertices
                .saturating_sub(visibility.visible_vertices),
            total_batches: visibility.eligible_batches,
            visible_batches: visibility.visible_batches,
            draw_calls: totals.draw_calls,
            dynamic_draws: totals.dynamic_draws,
            dynamic_vertices: dynamic.vertices,
            vbo_bytes: world
                .vertex_bytes
                .saturating_add(props.vertex_bytes)
                .saturating_add(dynamic.vertex_bytes)
                .saturating_add(characters.vertex_bytes)
                .saturating_add(decals.vertex_bytes),
            index_bytes: world
                .index_bytes
                .saturating_add(props.index_bytes)
                .saturating_add(dynamic.index_bytes)
                .saturating_add(characters.index_bytes)
                .saturating_add(decals.index_bytes),
            texture_binds: totals.texture_binds,
            material_changes: totals.material_binds,
            reflection_passes: u32::try_from(self.reflection_passes).unwrap_or(u32::MAX),
        };
    }

    /// Presents the frame acquired by [`Self::render_scene`].
    ///
    /// When nothing was rendered (`PLACES_BENCH_NORENDER=1`) the swapchain is
    /// still cycled so the presentation path and its timing remain real. A
    /// surface reported lost is recreated here, where the SDL window is
    /// available, and presentation resumes in the same call.
    pub fn present(&mut self, _window: &Window) -> bool {
        if self.check_device_lost() {
            return false;
        }
        if self.surface_lost {
            self.recreate_surface();
        }
        self.finish_pending_resolve();
        if let Some(frame) = self.pending_frame.take() {
            let trace_started = render_trace_start(self.animation_seconds);
            self.queue.present(frame.surface);
            let trace_presented = trace_started.map(|_| std::time::Instant::now());
            // With one frame of latency, retire the previous submission
            // after starting this one. Drawable availability alone can let
            // the CPU queue several frames, then stall on a later acquire.
            let previous = std::mem::replace(&mut self.previous_present, frame.submitted);
            self.poll_submitted(previous.filter(|_| {
                self.config.desired_maximum_frame_latency == 1
                    && self.config.present_mode == wgpu::PresentMode::Immediate
            }));
            present_trace_finish(trace_started, trace_presented);
            return true;
        }
        // Only the explicit presentation-only diagnostic may cycle an undrawn
        // surface. A failed render acquisition must remain a skipped frame.
        if !presentation_only_benchmark() {
            self.poll_device();
            return false;
        }
        self.ensure_ready();
        if self.fatal.is_some() || self.needs_configure || self.drawable_size.is_empty() {
            return false;
        }
        let presented = match self.acquire_frame() {
            Acquired::Frame(texture) => {
                self.queue.present(texture);
                true
            }
            Acquired::Skip => false,
        };
        self.poll_device();
        presented
    }

    /// Waits for submitted GPU work to finish (`PLACES_BENCH_FINISH`).
    pub fn finish(&self) {
        if let Err(error) = self.device.poll(wgpu::PollType::wait_indefinitely()) {
            logging::warn_once(
                "wgpu-finish",
                format!("[wgpu] could not finish GPU work: {error}"),
            );
        }
    }

    /// Receipts describe actual bindings at capture time, after live settings
    /// actions and resource commits, rather than treating startup as applied.
    #[cfg(feature = "visual-diagnostics")]
    fn trace_visual_diagnostic(&self, event: &str, capture_totals: Option<&WorldDrawTotals>) {
        let uniform = self
            .environment
            .as_ref()
            .map(EnvironmentBindings::uploaded_uniform);
        let world = self.world.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({
                "vertices": stats.uploaded_vertices, "indices": stats.uploaded_indices,
                "draws": stats.draws, "chunks": stats.chunks,
                "vertex_bytes": stats.vertex_bytes, "index_bytes": stats.index_bytes,
            })
        });
        let props = self.world_props.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({"vertices": stats.vertices, "indices": stats.indices,
                "draws": stats.draws, "chunks": stats.chunks, "texture_bytes": stats.resident_bytes})
        });
        let dynamic = self.world_dynamic.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({"objects": stats.objects, "meshes": stats.meshes,
                "draws": stats.draws, "vertices": stats.vertices})
        });
        let characters = self.world_characters.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({"characters": stats.characters, "meshes": stats.meshes,
                "draws": stats.draws, "vertices": stats.vertices})
        });
        let probes = self
            .reflection_targets
            .probes()
            .iter()
            .map(|probe| {
                serde_json::json!({"position": probe.position, "face_size": probe.face_size,
                "mip_levels": probe.mip_levels})
            })
            .collect::<Vec<_>>();
        let receipt = serde_json::json!({
            "event": event, "mode": self.visual_diagnostic.name(),
            "meaning": self.visual_diagnostic.meaning(), "level": self.level_id,
            "requested": self.graphics_requested.diagnostic_state(),
            "applied": self.graphics_applied.diagnostic_state(),
            "capture_submission": capture_totals.map(super::diagnostics::capture_submission),
            "surface_submission": {"source": "last surface RenderStats; may remain zero or stale when acquisition is skipped",
                "geometry": self.render_stats.geometry,
                "draw_calls": self.render_stats.draw_calls, "visible_batches": self.render_stats.visible_batches,
                "visible_vertices": self.render_stats.visible_vertices, "texture_binds": self.render_stats.texture_binds,
                "material_changes": self.render_stats.material_changes},
            "resident": {
                "quality": self.installed_quality.name(), "lighting": self.lighting_quality.name(),
                "filtering": self.filtering.name(), "reflection_enabled": self.reflections_enabled,
                "flashlight_shadow_edge": self.flashlight_shadow.as_ref().map(|shadow| shadow.edge),
                "reflection_anchors": self.reflection_targets.anchors(),
                "reflection_probes": probes, "active_probe": self.active_probe,
                "active_plane": self.active_plane, "planar_passes_this_frame": self.reflection_passes, "planar_resident": self.reflection_targets.planar().is_some(),
                "lighting_uniform": uniform.map(|value| serde_json::json!({
                    "fog_density": value.fog_density, "fog_region_count": value.fog_region_count})),
                "world": world, "props": props, "dynamic": dynamic, "characters": characters, "pistol_view_lighting": self.pistol_view_lighting_diagnostic(),
                "lighting": self.live.as_ref().map(super::lighting::Lighting::diagnostic),
                "runtime_visibility_scene": self.world_surfaces.is_some(),
                "real_character_self_shadows": self.real_character_self_shadows,
                "posed_self_visibility": {"nodes":self.static_visibility.posed.node_count,"triangles":self.static_visibility.posed.triangle_count,"generation":self.static_visibility.posed.generation,"ambient_vertices":self.static_visibility.posed.ambient.vertex_count(),"ambient_device_bytes":self.static_visibility.posed.ambient.device_bytes(),"error":self.static_visibility.posed.error},
                "movable_visibility": self.dynamic_visibility.stats(),
                "movable_visibility_error": self.dynamic_visibility_error,
                "entity_uniform_bytes": std::mem::size_of::<EnvironmentUniform>(),
            },
            "frame": {"drawable": [self.drawable_size.width, self.drawable_size.height],
                "scene_size": self.post.as_ref().and_then(PostProcess::diagnostic_scene_size)
                    .map(|size| [size.width, size.height]),
                "scene_format": "Rgba16Float linear HDR", "base_color_format": "Rgba8UnormSrgb decoded to linear",
                "world_uploaded_selector": self.world_pipeline.as_ref().and_then(WorldPipeline::uploaded_visual_selector),
                "scene_uploaded_selector": self.scene_pipeline.as_ref().and_then(WorldPipeline::uploaded_visual_selector),
                "culling": self.culling, "bloom_requested": self.bloom_requested,
                "bloom_allowed": self.bloom_requested && !self.visual_diagnostic_active(),
                "diagnostic_identity_post": self.visual_diagnostic_active(),
                "display_encoding": if self.visual_diagnostic_active() {
                    "numeric diagnostic RGB converted to linear with inverse sRGB, then one presentation encoding; no exposure, shoulder, grade or bloom"
                } else { "linear HDR + bloom, fixed exposure, hue-preserving shoulder, sRGB, display grade" },
                "sky_decals_effects_suppressed": self.visual_diagnostic_active()},
        });
        logging::info(format!("[visual-diagnostic] {receipt}"));
    }

    /// Reject capture work after a fatal device or drawable failure.
    fn validate_capture_device(&mut self) -> Result<(), String> {
        if self.check_device_lost() {
            return Err(self
                .fatal
                .clone()
                .unwrap_or_else(|| "GPU device unavailable for capture".to_string()));
        }
        validate_drawable(
            self.drawable_size,
            self.device.limits().max_texture_dimension_2d,
        )?;
        #[cfg(feature = "visual-diagnostics")]
        self.audit_character_deformation()?;
        Ok(())
    }

    #[cfg(feature = "visual-diagnostics")]
    fn audit_character_deformation(&self) -> Result<(), String> {
        if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_SKIN_AUDIT").as_deref() == Ok("1")
            && let Some(characters) = &self.world_characters
        {
            characters.audit_deformation(&self.device, &self.queue, &self.characters)?;
        }
        Ok(())
    }

    /// Reads back the last rendered frame as a top-down RGBA8 image.
    ///
    /// The post path's presented image already carries the resolved scene and
    /// the HUD in raw display space, so the capture re-encodes that chain — the same pipelines, bind
    /// groups, camera state and CPU frustum test the last [`Self::render_scene`]
    /// used — and copies the presented image into an offscreen `Rgba8Unorm`
    /// capture texture with no transfer function, so the measured pixels are
    /// exactly the displayed values (an sRGB capture target would add a
    /// hardware conversion to every one). The direct fallback renders through the surface-format
    /// pipeline into an sRGB capture texture instead, exactly as it presents.
    /// Rendering offscreen rather than reading the acquired surface makes both
    /// paths work with `PLACES_BENCH_NOSWAP`.
    ///
    /// This is the one-shot `PLACES_CAPTURE` developer diagnostic, not a frame
    /// path: an ordinary frame creates no capture resource, and one capture
    /// allocates only for its own duration.
    ///
    /// # Errors
    ///
    /// Returns a message when the drawable is empty, no frame has been
    /// rendered, or the world pipeline/depth target has not been built.
    fn flush_posed_ambient(&mut self, eye: Option<&super::world::WorldFrame>, timed: bool) {
        let ambient = &mut self.static_visibility.posed.ambient;
        let Some(work) = ambient.take_work(|first| {
            eye.is_none_or(|frame| {
                self.world_characters.as_ref().is_some_and(|actors| {
                    actors.posed_visibility_needed(
                        super::posed_visibility::exact_root(first),
                        frame,
                        self.culling,
                    )
                })
            })
        }) else {
            return;
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-posed-ambient"),
            });
        let writes = if timed {
            self.gpu_timer.compute_writes("posed-ambient")
        } else {
            None
        };
        ambient.encode(&mut encoder, &self.queue, &work, writes);
        let _work = crate::engine::perf::workload::span("submit_ambient", 1);
        let _submission = self.queue.submit([encoder.finish()]);
    }

    fn trace_posed_ambient(&self) {
        if std::env::var("PLACES_BENCH").as_deref() != Ok("1")
            || std::env::var_os("PLACES_POSED_AMBIENT_DUMP").is_none()
        {
            return;
        }
        match self
            .static_visibility
            .posed
            .ambient
            .diagnostic_values(&self.device, &self.queue)
        {
            Ok(values) => logging::info(format!(
                "[posed-ambient] {}",
                serde_json::json!({"values":values})
            )),
            Err(error) => logging::info(format!(
                "[posed-ambient] {}",
                serde_json::json!({"error":error})
            )),
        }
    }

    fn prepare_capture_ambient(&mut self) {
        self.flush_posed_ambient(None, false);
        self.trace_posed_ambient();
    }

    pub fn capture_default_framebuffer(
        &mut self,
    ) -> Result<crate::engine::loader::RawImage, String> {
        self.validate_capture_device()?;
        self.prepare_capture_ambient();
        if self.backdrop.is_some() || self.startup_pipelines.is_some() {
            return self.capture_startup_frame();
        }
        if self.frozen_transition.is_some() {
            return self.capture_transition_frame();
        }
        if self.drawable_size.is_empty() {
            return Err("drawable has zero size; nothing to capture".to_string());
        }
        let Some(frame) = self.last_frame else {
            return Err("no frame has been rendered yet; nothing to capture".to_string());
        };
        let Some(pipeline) = self.world_pipeline.as_ref() else {
            return Err("the world pipeline is not built; nothing to capture".to_string());
        };
        let width = self.drawable_size.width.max(1);
        let height = self.drawable_size.height.max(1);
        // The post path copies the raw presented image with no transfer
        // function, so its capture texture is raw too; only the direct
        // fallback renders through the surface-format pipeline and needs the
        // surface's format here.
        let post_presented = self
            .post
            .as_ref()
            .and_then(PostProcess::presented_view)
            .is_some();
        if !post_presented && self.depth.is_none() {
            return Err("the depth target does not exist; nothing to capture".into());
        }
        let format = if post_presented {
            PRESENTED_FORMAT
        } else {
            capture_format(pipeline.format())
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-capture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("capture-started");
        // The presented target already carries the frame *and* the HUD (the
        // post path blends the UI into it before encoding it to the surface),
        // so the post-path capture is its raw copy: display-space bytes
        // with no sRGB round trip. The
        // direct fallback re-renders the body and replays the last UI list.
        self.submit_capture_scene(&view, &frame);
        if post_presented {
            // The capture re-renders the resolved scene into the presented
            // target, replays the HUD there, then copies the presented image into
            // the capture target. Re-rendering rather than copying the live
            // presented image keeps `PLACES_BENCH_NOSWAP` captures working even
            // when no surface texture could be acquired.
            let presented = self
                .post
                .as_ref()
                .and_then(PostProcess::presented_view)
                .cloned();
            if let Some(presented_size) = presented {
                if !self.last_ui.is_empty() {
                    self.ensure_ui_pipeline(PRESENTED_FORMAT);
                    let presented_drawable = self.presented_drawable();
                    if let Some(ui) = self.ui.as_mut() {
                        let ui_vertices = std::mem::take(&mut self.last_ui);
                        let _draw_stats = ui.render(
                            &self.device,
                            &self.queue,
                            &presented_size,
                            &ui_vertices,
                            presented_drawable,
                            None,
                        );
                        self.last_ui = ui_vertices;
                    }
                }
                let mut copy =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("places-wgpu-capture-presented"),
                        });
                if let Some(post) = self.post.as_ref() {
                    post.encode_present_raw_to(&mut copy, &view);
                }
                let _submission_2 = self.queue.submit([copy.finish()]);
            }
        } else {
            self.replay_capture_ui(&view, self.config.format, self.drawable_size);
        }
        let captured = read_back_rgba(&self.device, &self.queue, &texture, width, height, format);
        drop(view);
        drop(texture);
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("capture-finished");
        captured
    }

    fn capture_transition_frame(&self) -> Result<crate::engine::loader::RawImage, String> {
        let post = self
            .post
            .as_ref()
            .filter(|post| post.presented_view().is_some())
            .ok_or("Frozen transition has no presented target")?;
        let width = self.drawable_size.width.max(1);
        let height = self.drawable_size.height.max(1);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-transition-capture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: PRESENTED_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-copy-frozen-display"),
            });
        post.encode_present_raw_to(&mut encoder, &view);
        let _submitted = self.queue.submit([encoder.finish()]);
        read_back_rgba(
            &self.device,
            &self.queue,
            &texture,
            width,
            height,
            PRESENTED_FORMAT,
        )
    }

    fn replay_capture_ui(
        &mut self,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        drawable: DrawableSize,
    ) {
        if self.last_ui.is_empty() {
            return;
        }
        self.ensure_ui_pipeline(format);
        if let Some(ui) = self.ui.as_mut() {
            let _stats = ui.render(
                &self.device,
                &self.queue,
                view,
                &self.last_ui,
                drawable,
                None,
            );
        }
    }

    /// Submits the capture's scene and then receipts the exact encoded totals.
    fn submit_capture_scene(&mut self, view: &wgpu::TextureView, frame: &super::world::WorldFrame) {
        self.prepare_visibility(frame);
        self.update_receiver_motion();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-wgpu-capture"),
            });
        if let Some(characters) = self.world_characters.as_mut() {
            characters.encode_blend_poses(&mut encoder);
        }
        let timing = std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_TIMED_CAPTURE").as_deref() == Ok("1");
        if timing {
            self.gpu_timer.begin_frame(&self.queue);
        }
        if let Some(live) = &mut self.live {
            live.clusters.encode(
                &mut encoder,
                &self.queue,
                &self.gpu_timer,
                frame.view_projection,
            );
        }
        let timer = timing.then_some(&self.gpu_timer);
        let (capture_totals, resolve) =
            if let Some(post) = self.post.as_ref().filter(|post| post.is_ready()) {
                self.encode_post_into(&mut encoder, post, frame, timer, None, None)
            } else {
                (self.encode_direct(&mut encoder, view, frame, timer), None)
            };
        if let (Some(path), Some(post)) = (resolve, &self.post) {
            drop(post.resolve_begin(&mut encoder, path, timer));
        }
        if self.queue.submit([encoder.finish()]).is_some() {
            self.finish_receiver_motion();
        }
        if timing {
            self.gpu_timer.finish_frame_submitted(&self.queue);
            let mut completed = true;
            // The first poll retires the original submission. Collecting then
            // submits the timestamp resolve; the second poll completes that
            // map. Match the existing production timer's Metal ordering.
            for _ in 0_u8..2_u8 {
                if self
                    .device
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: Some(std::time::Duration::from_secs(5)),
                    })
                    .is_err()
                {
                    completed = false;
                    break;
                }
                self.gpu_timer.collect_ready(&self.device, &self.queue);
            }
            crate::engine::logging::info(format_args!(
                "PILOT_CAPTURE_TIMING completed={completed} drawable={}x{} draws={} status={:?}",
                self.drawable_size.width,
                self.drawable_size.height,
                capture_totals.draw_calls,
                self.gpu_timer.status(),
            ));
        }
        #[cfg(feature = "visual-diagnostics")]
        self.trace_visual_diagnostic("capture", Some(&capture_totals));
    }

    /// The fatal error that stopped the renderer, if any.
    #[must_use]
    pub fn fatal_error(&self) -> Option<&str> {
        self.fatal.as_deref()
    }

    /// Brings the surface configuration and the depth target up to date.
    ///
    /// This is the one place size-dependent wgpu resources are rebuilt: the
    /// surface configuration follows the configured size, and the depth target
    /// is recreated only when its size actually changed. Both are skipped while
    /// the drawable is zero-sized or the renderer is fatal.
    fn ensure_ready(&mut self) {
        if self.drawable_size.is_empty() || self.fatal.is_some() {
            return;
        }
        if let Err(error) = validate_drawable(
            self.drawable_size,
            self.device.limits().max_texture_dimension_2d,
        ) {
            self.pending_frame = None;
            self.mark_fatal(error);
            return;
        }
        if self.post.is_none() && self.depth_size != self.drawable_size {
            self.depth = Some(Self::create_depth(&self.device, self.drawable_size));
            self.depth_size = self.drawable_size;
        }
        if self.needs_configure {
            // `Surface::configure` must not run while a texture from the
            // surface is alive, and the window may not be zero-sized.
            self.pending_frame = None;
            self.config.width = self.drawable_size.width;
            self.config.height = self.drawable_size.height;
            if let Some(surface) = self.surface.as_ref() {
                let latency = surface::desired_frame_latency(
                    self.adapter_info.backend,
                    self.config.present_mode,
                );
                self.config.desired_maximum_frame_latency = latency;
                surface.configure(&self.device, &self.config);
                logging::info(format!(
                    "[wgpu] configured {}x{} | present mode {} | desired maximum frame latency {latency}",
                    self.config.width,
                    self.config.height,
                    present_mode_label(self.config.present_mode),
                ));
            }
            self.needs_configure = false;
        }
    }

    /// Creates the main depth attachment at `size`.
    fn create_depth(device: &wgpu::Device, size: DrawableSize) -> DepthTarget {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-depth"),
            size: wgpu::Extent3d {
                width: size.width.max(1),
                height: size.height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        DepthTarget {
            _texture: texture,
            view,
        }
    }

    /// Acquires the next surface texture, applying the recovery policy.
    ///
    /// At most one recovery attempt is made per call: a status that survives
    /// its own recovery skips the frame rather than looping.
    fn acquire_frame(&mut self) -> Acquired {
        self.acquire_frame_attempt(false)
    }

    /// A second attempt preserves loss/fatal handling without another retry.
    fn acquire_frame_attempt(&mut self, reconfigured: bool) -> Acquired {
        let Some(surface) = self.surface.as_ref() else {
            // Headless (compiler) renderer: no frame is ever acquired.
            return Acquired::Skip;
        };
        match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(texture)
            | wgpu::CurrentSurfaceTexture::Suboptimal(texture) => Acquired::Frame(texture),
            wgpu::CurrentSurfaceTexture::Timeout => {
                self.recover(SurfaceStatus::Timeout, reconfigured)
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                if std::env::var("PLACES_BENCH").as_deref() == Ok("1") {
                    logging::warn_once(
                        "pilot-surface-occluded",
                        "[pilot-surface] raw acquire status is Occluded",
                    );
                }
                self.recover(SurfaceStatus::Occluded, reconfigured)
            }
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.recover(SurfaceStatus::Outdated, reconfigured)
            }
            wgpu::CurrentSurfaceTexture::Lost => self.recover(SurfaceStatus::Lost, reconfigured),
            wgpu::CurrentSurfaceTexture::Validation => {
                self.recover(SurfaceStatus::Validation, reconfigured)
            }
        }
    }

    /// Applies the surface recovery policy for one non-success status.
    fn recover(&mut self, status: SurfaceStatus, reconfigured: bool) -> Acquired {
        let recovery = if reconfigured {
            status.recovery_after_reconfigure()
        } else {
            status.recovery()
        };
        match recovery {
            SurfaceRecovery::Reconfigure => self.retry_after_reconfigure(),
            SurfaceRecovery::Recreate => {
                logging::warn_once(
                    "wgpu-surface-lost",
                    "[wgpu] surface lost; recreating it on the next presentation",
                );
                self.surface_lost = true;
                Acquired::Skip
            }
            SurfaceRecovery::Fatal => {
                self.mark_fatal(
                    "wgpu reported a validation error while acquiring a surface texture"
                        .to_string(),
                );
                Acquired::Skip
            }
            SurfaceRecovery::Skip => {
                if status == SurfaceStatus::Timeout {
                    logging::warn_once(
                        "wgpu-surface-timeout",
                        "[wgpu] surface acquisition timed out; skipping frames until it recovers",
                    );
                } else if status == SurfaceStatus::Outdated {
                    logging::warn_once(
                        "wgpu-surface-outdated-retry",
                        "[wgpu] the surface did not recover after reconfiguring; skipping the frame",
                    );
                }
                Acquired::Skip
            }
        }
    }

    /// Reconfigures once and retries the acquisition once.
    fn retry_after_reconfigure(&mut self) -> Acquired {
        logging::warn_once(
            "wgpu-surface-outdated",
            "[wgpu] surface configuration outdated; reconfiguring once",
        );
        self.needs_configure = true;
        self.ensure_ready();
        if self.fatal.is_some() || self.needs_configure || self.drawable_size.is_empty() {
            Acquired::Skip
        } else {
            self.acquire_frame_attempt(true)
        }
    }

    /// Recreates the surface from the SDL window and reconfigures it.
    fn recreate_surface(&mut self) {
        self.surface_lost = false;
        // The old surface must not be replaced while one of its textures is
        // alive; the frame is dropped first.
        self.pending_frame = None;
        let Some(window) = self.window.as_ref() else {
            self.mark_fatal(
                "Cannot recreate a surface without its retained SDL window".to_string(),
            );
            return;
        };
        // SAFETY: the renderer retains this exact window until after surface drop.
        match unsafe { surface::create(&self.instance, window) } {
            Ok(recreated) => {
                let capabilities = recreated.get_capabilities(&self.adapter);
                if let Err(error) =
                    surface::refresh_configuration(&mut self.config, &capabilities, self.vsync)
                {
                    self.mark_fatal(error);
                    return;
                }
                self.invalidate_frame();
                self.capabilities = Some(capabilities);
                self.surface = Some(recreated);
                self.needs_configure = true;
                self.ensure_ready();
                logging::info(format!(
                    "[wgpu] surface recreated for the SDL window ({}x{})",
                    self.drawable_size.width, self.drawable_size.height
                ));
                #[cfg(feature = "visual-diagnostics")]
                self.trace_gpu_resources("surface-recreated");
            }
            Err(error) => {
                self.mark_fatal(format!("wgpu could not recreate the lost surface: {error}"));
            }
        }
    }

    /// Drains callback work so device-loss and validation reports are seen.
    fn poll_device(&mut self) {
        self.poll_submitted(None);
    }

    fn poll_submitted(&mut self, previous: Option<wgpu::SubmissionIndex>) {
        let mode = previous.map_or(wgpu::PollType::Poll, |index| wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: Some(std::time::Duration::from_millis(100)),
        });
        // A slow first submission may still be compiling pipelines. Let
        // normal polling collect the callbacks if it exceeds the wait.
        let result = match self.device.poll(mode) {
            Err(wgpu::PollError::Timeout) => self.device.poll(wgpu::PollType::Poll),
            result => result,
        };
        if let Err(error) = result {
            logging::warn_once("wgpu-poll", format!("[wgpu] device poll failed: {error}"));
        }
        if !self.check_device_lost() {
            let _ready = self.reap_submitted();
            self.gpu_timer.collect_ready(&self.device, &self.queue);
        }
    }

    /// Explicit stress diagnostics sample once a second at 60 fps; normal
    /// builds compile out the field, branch and all counter work.
    #[cfg(feature = "visual-diagnostics")]
    fn trace_gpu_resource_frame(&mut self) {
        let Some(trace) = self.gpu_resource_trace.as_mut() else {
            return;
        };
        trace.frame = trace.frame.saturating_add(1);
        if trace.frame == 1 || trace.frame.is_multiple_of(60) {
            self.trace_gpu_resources("frame");
        }
    }

    /// HAL counters include resources kept alive by submitted work and bind
    /// groups. Logging is limited to opt-in lifecycle and periodic samples.
    #[cfg(feature = "visual-diagnostics")]
    fn trace_gpu_resources(&mut self, event: &str) {
        let Some(trace) = self.gpu_resource_trace.as_mut() else {
            return;
        };
        let counters = self.device.get_internal_counters().hal;
        let current = [
            counters.buffers.read(),
            counters.textures.read(),
            counters.texture_views.read(),
            counters.bind_groups.read(),
            counters.bind_group_layouts.read(),
            counters.render_pipelines.read(),
            counters.compute_pipelines.read(),
            counters.pipeline_layouts.read(),
            counters.samplers.read(),
            counters.command_encoders.read(),
            counters.shader_modules.read(),
            counters.query_sets.read(),
            counters.fences.read(),
            counters.memory_allocations.read(),
            counters.buffer_memory.read(),
            counters.texture_memory.read(),
        ];
        for (peak, live) in trace.peak.iter_mut().zip(current) {
            *peak = (*peak).max(live);
        }
        let (frame, peak) = (trace.frame, trace.peak);
        let supports_memory_counters = self.adapter_info.backend != wgpu::Backend::Metal;
        #[cfg(target_os = "macos")]
        let metal_layer = self.metal_layer_diagnostics();
        #[cfg(not(target_os = "macos"))]
        let metal_layer: Option<serde_json::Value> = None;
        let model_stats = self.prop_assets.stats();
        let receipt = serde_json::json!({
            "allocator": allocation_report_for_event(&self.device, event, frame),
            "unix_time_us":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().and_then(|duration|u64::try_from(duration.as_micros()).ok()),
            "event": event, "frame": frame, "level": self.level_id,
            "backend": surface::native_backend_label(),
            "live": Self::describe_gpu_counters(current, supports_memory_counters),
            "observed_peak": Self::describe_gpu_counters(peak, supports_memory_counters),
            "memory_scope": "HAL-reported bytes where supported; Metal HAL memory counters unavailable. Texel budgets below exclude driver overhead and are partial, not summed allocations; active/pending caches may share sheets.",
            "model_cpu": {"geometry_and_skin_vertex_bytes":model_stats.geometry_and_skin_bytes,"encoded_glb_bytes":model_stats.encoded_input_bytes,"decoded_texture_bytes":model_stats.texture_bytes,"scope":"One shared model cache; decoded images overlap prop textures and are not added twice. Excludes animation metadata."},
            "texture_cache": self.textures.diagnostic_retention(),
            "pending_texture_cache": self.prepared_install.as_ref().map(|pending| pending.textures.diagnostic_retention()),
            "receiver_history_bytes": self.receiver_history.bytes(),
            "retiring_history_bytes": self.retiring_history_bytes,
            "post_attachment_texel_bytes": self.post.as_ref().map_or(0, PostProcess::attachment_bytes),
            "tool_depth_texel_bytes": self.retained_tool_depth_bytes(),
            "frozen_frame_texel_bytes": self.retained_frozen_bytes(),
            "post_retiring": self.post_retiring,
            "admission": {
                "resident_including_retiring": self.resident_world_charge(),
                "retiring_world": self.retiring_world_bytes,
                "pending": self.pending_world_charge(),
                "frame": self.live_frame_bytes(),
                "budget": self.gpu_budget.limit,
                "lighting_including_staging": self.light_bytes(),
                "posed_bytes": self.static_visibility.posed.device_bytes(),
                "rigid_bytes": self.live.as_ref().map_or(0, |live| live.probes.body_bytes()),
                "reflection_capture_bytes": self.reflection_targets.device_bytes(self.capture_view),
                "flashlight_depth_bytes": self.flashlight_shadow.as_ref().map_or(0, |shadow| u64::from(shadow.edge).pow(2).saturating_mul(4)),
            },
            "planar_live_bytes": self.live_planar_bytes(),
            "planar_retiring_bytes": self.retiring_planar_bytes,
            "runtime_image_extra_bytes": self.textures.runtime_extra_bytes(),
            "refraction": self.refraction_diagnostics(),
            "water": self.water_diagnostics(),
            "lighting": self.live.as_ref().map(super::lighting::Lighting::diagnostic),
            "prop_geometry": self.world_props.as_ref().map(|props| serde_json::json!({"vertex_bytes":props.stats().vertex_bytes,"index_bytes":props.stats().index_bytes,"instance_bytes":props.stats().instance_bytes,"canonical_meshes":props.stats().canonical_meshes,"canonical_instances":props.stats().canonical_instances,"buffer_requested_bytes":props.geometry_buffer_bytes(),"layout":"shared geometry with placement transforms and tints, literal buffers for unmatched meshes"})),
            "transparency_sort_scratch_bytes": {"scene":self.scene_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes), "emission":self.emissive_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes), "capture":self.capture_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes)},
            "character_geometry": self.world_characters.as_ref().map(|characters|serde_json::json!({"vertex_bytes":characters.stats().vertex_bytes,"index_bytes":characters.stats().index_bytes,"characters":characters.stats().characters,"shared_models":characters.stats().meshes,"transparency_cpu_bytes":characters.transparency_cpu_bytes(),"blend_batch_cpu_bytes":characters.blend_batch_cpu_bytes(),"blend_batch_gpu_bytes":characters.blend_batch_gpu_bytes(),"receiver_preparation":characters.receiver_preparation_diagnostics()})),
            "drawable": [self.drawable_size.width, self.drawable_size.height],
            "surface_present_mode": surface::present_mode_label(self.config.present_mode),
            "surface_desired_frame_latency": self.config.desired_maximum_frame_latency,
            "surface_format": format!("{:?}", self.config.format),
            "metal_layer": metal_layer,
            "window_native_focus": self.window.as_ref().map(Window::has_input_focus),
            "window_native_flags": self.window.as_ref().map(|window| format!("{:?}", window.window_flags())),
            "mip_cpu_worker_running":super::texture::is_preparing(),
            "staging": self.prepared_install.is_some(), "fatal": self.fatal,
        });
        logging::info(format!("[gpu-resources] {receipt}"));
    }

    #[cfg(feature = "visual-diagnostics")]
    fn describe_gpu_counters(values: [isize; 16], supported_memory: bool) -> serde_json::Value {
        let names = [
            "buffers",
            "textures",
            "texture_views",
            "bind_groups",
            "bind_group_layouts",
            "render_pipelines",
            "compute_pipelines",
            "pipeline_layouts",
            "samplers",
            "command_encoders",
            "shader_modules",
            "query_sets",
            "fences",
            "memory_allocations",
            "buffer_bytes",
            "texture_bytes",
        ];
        serde_json::Value::Object(
            names
                .into_iter()
                .zip(values)
                .map(|(name, value)| {
                    let encoded_value = if !supported_memory
                        && matches!(
                            name,
                            "buffer_bytes" | "texture_bytes" | "memory_allocations"
                        ) {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!(value)
                    };
                    (name.to_string(), encoded_value)
                })
                .collect(),
        )
    }

    #[cfg(all(feature = "visual-diagnostics", target_os = "macos"))]
    fn metal_layer_diagnostics(&self) -> Option<serde_json::Value> {
        // SAFETY: Read-only properties under the HAL layer lock; neither the
        // guarded surface nor its native resources are mutated or destroyed.
        let surface = unsafe { self.surface.as_ref()?.as_hal::<wgpu::hal::api::Metal>() }?;
        let layer = surface.render_layer().lock();
        let drawable = layer.drawableSize();
        let state = serde_json::json!({
            "display_sync_enabled": layer.displaySyncEnabled(),
            "maximum_drawable_count": layer.maximumDrawableCount(),
            "presents_with_transaction": layer.presentsWithTransaction(),
            "allows_next_drawable_timeout": layer.allowsNextDrawableTimeout(),
            "drawable": [drawable.width, drawable.height],
        });
        drop(layer);
        Some(state)
    }

    /// Reports and records a device loss, once.
    ///
    /// Returns `true` while the renderer is fatal, so every facade call becomes
    /// a no-op instead of issuing GPU work on a lost device.
    fn check_device_lost(&mut self) -> bool {
        if self.fatal.is_some() {
            return true;
        }
        let reported = self.device_lost.get().cloned();
        if let Some(reported_size) = reported {
            self.mark_fatal(format!("wgpu device lost ({reported_size})"));
            return true;
        }
        false
    }

    /// Records the first fatal error and reports it exactly once.
    fn mark_fatal(&mut self, message: String) {
        if self.fatal.is_none() {
            self.invalidate_frame();
            self.prepared_install = None;
            logging::warn(format!("[wgpu] fatal device error: {message}"));
            self.fatal = Some(message);
            #[cfg(feature = "visual-diagnostics")]
            self.trace_gpu_resources("fatal");
        }
    }
}

pub(super) fn checked_allocations<T>(
    device: &wgpu::Device,
    device_lost: &OnceLock<String>,
    capture: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let driver = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let result = capture();
    let validation_error = pollster::block_on(validation.pop());
    let driver_error = pollster::block_on(driver.pop());
    let memory_error = pollster::block_on(memory.pop());
    check_native_device(device, device_lost)?;
    if let Some(error) = validation_error.or(driver_error).or(memory_error) {
        return Err(format!("GPU resource operation failed: {error}"));
    }
    result
}

pub(super) fn check_native_device(
    device: &wgpu::Device,
    device_lost: &OnceLock<String>,
) -> Result<(), String> {
    if let Some(reason) = device_lost.get() {
        return Err(format!("wgpu device lost ({reason})"));
    }
    device
        .as_core()
        .ok_or("This operation requires a native wgpu device")?
        .check_is_valid()
        .map_err(|error| error.to_string())
}

impl WgpuRenderer {
    fn upload_decal_step(&self, pending: &mut PreparedInstall) {
        if self.decal_pipeline.is_none() {
            pending.phase = UploadPhase::Dynamic;
            return;
        }
        if pending.decal_upload.is_none() {
            pending.decal_upload = Some(super::decals::DecalUpload::prepare(
                &pending.loaded,
                &pending.build.mesh,
            ));
        }
        if let Some(upload) = pending.decal_upload.as_mut() {
            match upload.advance(
                &self.device,
                &self.queue,
                &mut pending.textures,
                pending.graphics.textures,
                &mut pending.auxiliary_texture_budget,
            ) {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    pending.upload_error = Some(error);
                    return;
                }
            }
        }
        pending.uploaded_decals = pending
            .decal_upload
            .take()
            .map(super::decals::DecalUpload::finish);
        pending.phase = UploadPhase::Dynamic;
    }
}

impl WgpuRenderer {
    /// A device-global immutable shader survives level supersession. At most one
    /// compilation worker exists for this renderer and owns no map or SDL state.
    fn character_blend_preparations(
        &self,
        blend: bool,
    ) -> Vec<super::world::CharacterBlendPreparation> {
        if !blend {
            return Vec::new();
        }
        [
            &self.world_pipeline,
            &self.scene_pipeline,
            &self.emissive_pipeline,
            &self.receiver_pipeline,
            &self.capture_pipeline,
        ]
        .into_iter()
        .flatten()
        .filter_map(WorldPipeline::character_blend_preparation)
        .fold(Vec::new(), |mut unique, preparation| {
            if !unique.contains(&preparation) {
                unique.push(preparation);
            }
            unique
        })
    }

    fn poll_install_pipelines(&mut self, skin: bool, blend: bool) -> Result<bool, String> {
        if self.character_skin_pipeline.is_none() {
            self.character_skin_pipeline = self
                .world_characters
                .as_ref()
                .and_then(WgpuCharacters::prepared_pipeline);
        }
        if let Some(job) = &self.install_pipeline_job {
            match job.receive.try_recv() {
                Ok(result) => {
                    // Joining here only retires an already completed driver call.
                    drop(self.install_pipeline_job.take());
                    let prepared = result?;
                    if let Some(programs) = prepared.lighting {
                        let _installed = self.lighting_programs.get_or_init(|| programs);
                    }
                    if let Some(pipeline) = prepared.skin {
                        self.character_skin_pipeline = Some(pipeline);
                    }
                    for pipeline in [
                        &mut self.world_pipeline,
                        &mut self.scene_pipeline,
                        &mut self.emissive_pipeline,
                        &mut self.receiver_pipeline,
                        &mut self.capture_pipeline,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        for shaders in &prepared.blend {
                            pipeline.install_character_blend(shaders);
                        }
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(false),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    drop(self.install_pipeline_job.take());
                    return Err("Install pipeline preparation stopped".into());
                }
            }
        }
        let preparations = self.character_blend_preparations(blend);
        let needs_skin = skin && self.character_skin_pipeline.is_none();
        let needs_lighting = self.lighting_programs.get().is_none();
        if !needs_lighting && !needs_skin && preparations.is_empty() {
            return Ok(true);
        }
        self.install_pipeline_job = Some(startup::InstallPipelineWorker::start(
            self.device.clone(),
            needs_skin,
            needs_lighting,
            preparations,
            self.textures.layout().clone(),
            self.material_layout.clone(),
        )?);
        Ok(false)
    }

    fn fitted_texture_source(
        image: &Arc<crate::engine::materials::RawImage>,
        semantic: super::texture::TextureSemantic,
        class: TextureClass,
        quality: TextureQuality,
        cache: &mut TextureCache,
    ) -> super::texture::TextureSource {
        use super::texture::{TextureKey, TextureSource, TextureWrap};
        TextureSource {
            key: TextureKey {
                logical: cache.model_image_key(image),
                semantic,
                class,
                level: quality,
                wrap: TextureWrap::Clamp,
            },
            image: Arc::clone(image),
            origin: crate::engine::materials::TextureOrigin::Catalog,
        }
    }

    fn model_texture_sources(
        model: &crate::engine::gltf::PropModel,
        quality: TextureQuality,
        cache: &mut TextureCache,
    ) -> Vec<super::texture::TextureSource> {
        let parts: Vec<_> = model
            .submeshes
            .iter()
            .map(|part| {
                (
                    part.texture,
                    part.emission.mask,
                    part.response.fluorescence.mask,
                )
            })
            .collect();
        let mut sources = Vec::new();
        charge_model_images(&model.textures, &parts, &mut |image, semantic, class| {
            sources.push(Self::fitted_texture_source(
                image, semantic, class, quality, cache,
            ));
        });
        sources
    }

    fn append_runtime_item_sources(
        &self,
        pending: &mut PreparedInstall,
        sources: &mut Vec<super::texture::TextureSource>,
    ) {
        let quality = pending.graphics.textures;
        let catalog = &pending.loaded.catalog;
        // Test Map spawns its movable props after the editor preview is ready.
        // The player gets their exact sheets from the staged scene instead.
        let mut model_paths = Vec::new();
        if self.editor_ui {
            model_paths.extend(
                pending
                    .loaded
                    .level
                    .props
                    .iter()
                    .filter(|prop| prop.is_physics_movable())
                    .map(|prop| {
                        catalog
                            .get(&prop.model)
                            .model
                            .filter(|path| !path.is_empty())
                            .unwrap_or_else(|| prop.model.clone())
                    }),
            );
        }
        if !pending.loaded.level.elevators.is_empty() {
            model_paths.extend(
                crate::engine::elevator::MODEL_IDS
                    .into_iter()
                    .filter_map(|id| catalog.get(id).model),
            );
        }
        if pending
            .draws
            .as_ref()
            .is_some_and(|draws| !draws.panels.is_empty())
        {
            model_paths.extend(
                crate::engine::electrical_panel::MOVING_PARTS
                    .into_iter()
                    .map(str::to_string),
            );
        }
        for path in model_paths {
            if let Ok(asset) = pending.assets.resolve(&path) {
                let sheets =
                    Self::model_texture_sources(&asset.model, quality, &mut pending.textures);
                sources.extend(sheets);
            }
        }
    }

    fn append_character_sources(
        &self,
        pending: &mut PreparedInstall,
        sources: &mut Vec<super::texture::TextureSource>,
    ) {
        use super::texture::TextureSemantic;
        let quality = pending.graphics.textures;
        // A graphics rebuild inherits runtime actors when the world commits.
        // Plan their sheets now, before publication freezes texture growth.
        let runtime = if self.retains_playback(pending) {
            pending.retained_character_generation = Some(self.characters.runtime_generation());
            self.characters.runtime_characters()
        } else {
            pending.characters.runtime_characters()
        };
        for character in pending.characters.characters().iter().chain(runtime) {
            sources.extend(Self::model_texture_sources(
                &character.asset().model,
                quality,
                &mut pending.textures,
            ));
            if let Some(image) = character.texture() {
                sources.push(Self::fitted_texture_source(
                    image,
                    TextureSemantic::BaseColorDisplay,
                    TextureClass::Prop,
                    quality,
                    &mut pending.textures,
                ));
            }
        }
    }

    fn auxiliary_texture_sources(
        &self,
        pending: &mut PreparedInstall,
    ) -> std::collections::VecDeque<super::texture::TextureSource> {
        use super::texture::{TextureKey, TextureSemantic, TextureSource};
        let quality = pending.graphics.textures;
        let mut sources = Vec::new();
        self.append_character_sources(pending, &mut sources);
        // Fresh installs moved the prepared sources into the incoming scene.
        let doors = pending
            .dynamic
            .as_ref()
            .and_then(|dynamic| dynamic.level.as_ref())
            .map(|level| &level.door_sources)
            .or_else(|| pending.draws.as_ref().map(|draws| &draws.doors));
        for (_, models) in doors.into_iter().flatten() {
            sources.extend(models.textures.iter().map(|image| {
                Self::fitted_texture_source(
                    image,
                    TextureSemantic::BaseColorDisplay,
                    TextureClass::Prop,
                    quality,
                    &mut pending.textures,
                )
            }));
        }
        self.append_runtime_item_sources(pending, &mut sources);
        if let Some(draws) = &pending.draws {
            let start = sources.len();
            for asset in &draws.spawns.models {
                sources.extend(Self::model_texture_sources(
                    &asset.model,
                    quality,
                    &mut pending.textures,
                ));
            }
            for image in &draws.spawns.appearances {
                sources.push(Self::fitted_texture_source(
                    image,
                    TextureSemantic::BaseColorDisplay,
                    TextureClass::Prop,
                    quality,
                    &mut pending.textures,
                ));
            }
            // These catalog sheets have no draws to hold them until a later
            // spawn. Keep their admitted keys live even if another source
            // emits the same sheet earlier in the queue.
            pending
                .textures
                .retain_templates(sources.iter().skip(start));
        }
        if let Some(dynamic) = &pending.dynamic {
            let scene = dynamic
                .level
                .as_ref()
                .map_or(&self.dynamic, |level| &level.scene);
            for object in scene.objects() {
                let mesh = object.mesh();
                let parts: Vec<_> = mesh
                    .submeshes
                    .iter()
                    .map(|part| {
                        (
                            part.texture,
                            part.emission.mask,
                            part.response.fluorescence.mask,
                        )
                    })
                    .collect();
                charge_model_images(&mesh.textures, &parts, &mut |image, semantic, class| {
                    sources.push(Self::fitted_texture_source(
                        image,
                        semantic,
                        class,
                        quality,
                        &mut pending.textures,
                    ));
                });
            }
        }
        for material in pending
            .draws
            .iter()
            .flat_map(|draws| draws.effects.textures())
        {
            let texture = &material.texture;
            sources.push(TextureSource {
                key: TextureKey::new(texture, TextureSemantic::BaseColorDisplay, quality),
                image: Arc::clone(&texture.image),
                origin: texture.origin,
            });
        }
        let mut seen = std::collections::HashSet::new();
        sources.retain(|source| {
            seen.insert((
                source.key.clone(),
                source.origin == crate::engine::materials::TextureOrigin::Pack,
            ))
        });
        for source in &sources {
            if !pending.textures.planned_source(source) {
                let _new = pending.auxiliary_images.insert(source.key.clone());
            }
        }
        pending.commit_images.clone_from(&sources);
        Self::append_batch_sources(pending, &mut sources, &mut seen);
        sources.into()
    }

    fn append_batch_sources(
        pending: &mut PreparedInstall,
        sources: &mut Vec<super::texture::TextureSource>,
        seen: &mut std::collections::HashSet<(super::texture::TextureKey, bool)>,
    ) {
        let quality = pending.graphics.textures;
        // The prop builder consumes the exact same ordered batch list. Queue
        // only missing, distinct sheets and count their first use as an upload.
        if let Some(props) = &mut pending.props {
            for batch in &pending.build.batches {
                if !props.uses_batch(batch) {
                    continue;
                }
                let parts: Vec<_> = batch
                    .submeshes
                    .iter()
                    .map(|part| {
                        (
                            part.texture,
                            part.emission.mask,
                            part.response.fluorescence.mask,
                        )
                    })
                    .collect();
                charge_model_images(&batch.textures, &parts, &mut |image, semantic, class| {
                    let source = Self::fitted_texture_source(
                        image,
                        semantic,
                        class,
                        quality,
                        &mut pending.textures,
                    );
                    if seen.insert((source.key.clone(), false))
                        && !pending
                            .textures
                            .upload_is_cached(&source.key, source.origin)
                    {
                        props.stage_sheet(&source.key);
                        sources.push(source);
                    }
                });
            }
        }
    }

    /// False means every sky request has settled (including optional failures).
    fn upload_sky_step(&self, pending: &mut PreparedInstall) -> bool {
        if let Some(plan) = pending.sky_plan.as_ref() {
            while let Some(source) = plan.sources.get(pending.sky_cursor) {
                if let Some(texture) = pending.textures.prepared_texture(&source.key) {
                    if let Err(error) = pending.auxiliary_texture_budget.charge(
                        &pending.textures,
                        &source.key,
                        crate::engine::materials::TextureOrigin::Catalog,
                        texture.meta().resident_bytes,
                    ) {
                        pending.upload_error = Some(error);
                        return true;
                    }
                    pending.textures.allow_auxiliary(
                        &source.key,
                        crate::engine::materials::TextureOrigin::Catalog,
                        texture.meta().resident_bytes,
                    );
                    pending.sky_cursor = pending.sky_cursor.saturating_add(1);
                    continue;
                }
                match super::texture::TextureJob::start_sky(
                    source.clone(),
                    self.device.limits().max_texture_dimension_2d,
                ) {
                    Ok(Some(job)) => {
                        // The panorama and its sun/moon discs share this budget.
                        // Disc samplers use a different texture class.
                        let _new = pending.auxiliary_images.insert(source.key.clone());
                        pending.texture_job = Some(job);
                        pending.sky_cursor = pending.sky_cursor.saturating_add(1);
                    }
                    Ok(None) => {}
                    Err(error) => pending.upload_error = Some(error),
                }
                return true;
            }
        }
        if let Some(plan) = pending.sky_plan.take() {
            pending.uploaded_sky = plan.finish(&pending.textures);
        }
        false
    }

    fn prepare_install_pipelines(&mut self, pending: &PreparedInstall) -> Result<bool, String> {
        let retained =
            self.retains_playback(pending) && !self.characters.runtime_characters().is_empty();
        let animated = pending.draws.as_ref().is_some_and(|draws| {
            draws
                .spawns
                .models
                .iter()
                .any(|asset| asset.model.skin.is_some())
        });
        let skin = !pending.characters.is_empty() || retained || animated;
        let blend = skin
            && (super::character::blend::preparation_needed(&pending.characters)
                || (retained && super::character::blend::preparation_needed(&self.characters)));
        self.poll_install_pipelines(skin, blend)
    }

    fn upload_auxiliary_step(&mut self, pending: &mut PreparedInstall) {
        if pending.auxiliary_sources.is_none() {
            let _sources = crate::engine::perf::workload::span("auxiliary", 1);
            pending.auxiliary_sources = Some(self.auxiliary_texture_sources(pending));
            return;
        }
        if self.advance_texture_job(pending) {
            return;
        }
        let Some(sources) = pending.auxiliary_sources.as_mut() else {
            return;
        };
        // Auxiliary sources are already unique. Leave cached charges, sky
        // work and the phase transition in order behind the current upload.
        let overlap = !pending.texture_ready.is_empty();
        if overlap && sources.is_empty() {
            return;
        }
        while sources.front().is_some_and(|source| {
            pending
                .textures
                .upload_is_cached(&source.key, source.origin)
        }) {
            if overlap {
                return;
            }
            let Some(source) = sources.pop_front() else {
                break;
            };
            if pending.auxiliary_images.contains(&source.key) {
                let edge = source
                    .key
                    .level
                    .edge()
                    .min(self.device.limits().max_texture_dimension_2d);
                let bytes = super::texture::mip_chain_bytes(&source.image, edge);
                if let Err(error) = pending.auxiliary_texture_budget.charge(
                    &pending.textures,
                    &source.key,
                    source.origin,
                    bytes,
                ) {
                    pending.upload_error = Some(error);
                    return;
                }
                pending
                    .textures
                    .allow_auxiliary(&source.key, source.origin, bytes);
            }
        }
        if sources.is_empty() {
            if self.upload_sky_step(pending) {
                return;
            }
            match self.prepare_install_pipelines(pending) {
                Ok(true) => pending.phase = UploadPhase::Props,
                Ok(false) => {
                    let _wait = crate::engine::perf::workload::span("install_pipeline_wait", 1);
                }
                Err(error) => pending.upload_error = Some(error),
            }
            return;
        }
        match super::texture::TextureJob::start_batch(
            sources,
            &pending.textures,
            self.device.limits().max_texture_dimension_2d,
        ) {
            Ok(job) => pending.texture_job = job,
            Err(error) => pending.upload_error = Some(error),
        }
    }
}

/// Smaller host/device blocks reduce retained idle capacity without reducing
/// texture, lighting, geometry or animation data. Only developer cohorts may
/// select the former performance-oriented policy as a comparison control.
#[cfg(feature = "visual-diagnostics")]
fn device_memory_hints() -> wgpu::MemoryHints {
    if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
        && std::env::var("PLACES_BENCH_MEMORY_POLICY").as_deref() == Ok("performance")
    {
        return wgpu::MemoryHints::Performance;
    }
    wgpu::MemoryHints::MemoryUsage
}

#[cfg(not(feature = "visual-diagnostics"))]
const fn device_memory_hints() -> wgpu::MemoryHints {
    wgpu::MemoryHints::MemoryUsage
}

#[cfg(feature = "visual-diagnostics")]
fn allocation_report(device: &wgpu::Device) -> Option<serde_json::Value> {
    let report = device.generate_allocator_report()?;
    let mut labels = std::collections::BTreeMap::<&str, (usize, u64)>::new();
    for allocation in &report.allocations {
        let value = labels.entry(&allocation.name).or_default();
        value.0 = value.0.saturating_add(1);
        value.1 = value.1.saturating_add(allocation.size);
    }
    let label_rows: Vec<_> = labels.into_iter().map(|(name, (count, bytes))| serde_json::json!({"name":name,"allocations":count,"bytes":bytes})).collect();
    let blocks: Vec<_> = report.blocks.iter().map(|block| {
        let allocations = report.allocations.get(block.allocations.clone()).unwrap_or(&[]);
        let allocated = allocations.iter().fold(0_u64,|bytes, allocation|bytes.saturating_add(allocation.size));
        serde_json::json!({"reserved_bytes":block.size,"allocated_bytes":allocated,"allocations":allocations.len()})
    }).collect();
    Some(
        serde_json::json!({"allocated_bytes":report.total_allocated_bytes,"reserved_bytes":report.total_reserved_bytes,"unused_block_capacity_bytes":report.total_reserved_bytes.saturating_sub(report.total_allocated_bytes),"blocks":blocks,"labels":label_rows,"scope":"Backend allocator host/device blocks together. Reserved capacity is not process RSS; do not add these overlapping counters to WDDM/process totals. Explicit attribution run, not FPS evidence."}),
    )
}

#[cfg(feature = "visual-diagnostics")]
fn allocation_report_for_event(
    device: &wgpu::Device,
    event: &str,
    frame: u64,
) -> Option<serde_json::Value> {
    if std::env::var("PLACES_GPU_ALLOCATION_TRACE").as_deref() != Ok("1")
        || !(matches!(
            event,
            "install-committed" | "level-unloaded" | "unloaded" | "unload"
        ) || (event == "frame" && frame.is_multiple_of(300)))
    {
        return None;
    }
    allocation_report(device)
}

fn keep_idle_texture_cache() -> bool {
    cfg!(feature = "visual-diagnostics")
        && std::env::var("PLACES_BENCH").as_deref() == Ok("1")
        && std::env::var("PLACES_BENCH_KEEP_IDLE_TEXTURES").as_deref() == Ok("1")
}
