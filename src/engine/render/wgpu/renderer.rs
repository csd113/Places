//! The wgpu renderer: device/surface lifecycle and the complete frame.
//!
//! The renderer owns the GPU side of one level: the device, queue and surface
//! lifecycle, the static world vertex/index buffers and render pipelines, the
//! texture and material caches, the lightmap atlas, the reflection targets,
//! the props and dynamic meshes, the decal set, the post-processing chain and
//! the HUD. It never bakes lighting or builds geometry; it uploads and draws
//! what the renderer-neutral `render::common` layer produced.
//!
//! The lifecycle handles four things together:
//!
//! 1. SDL hosts a wgpu surface on the intended native desktop backend;
//! 2. adapter/device creation and surface configuration are verified against
//!    that backend;
//! 3. the surface lifecycle (resize, minimize, restore, surface loss, device
//!    loss) recovers without leaking GPU objects;
//! 4. the engine sees only the `render::Renderer` facade and never learns any
//!    wgpu vocabulary.
//!
//! The world path uploads level geometry into persistent GPU buffers and draws
//! it from the shared Places camera with depth testing and indexed draws; the
//! material path resolves each draw's state, binds normal maps and runs the
//! opaque, cut-out and translucent passes with their alpha states and depth
//! ordering, with WGSL assembling linear HDR material colour and
//! preparing the material normal. The surface/device path is independent of
//! that content.
//!
//! Everything wgpu-specific lives under `render::wgpu`; the engine reaches it
//! only through `render::Renderer`. The backend draws the complete frame
//! (lightmaps, reflections, props, dynamics, fixtures, emission, decals, fog,
//! post-processing and the HUD).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[path = "startup.rs"]
mod startup;

#[path = "tool_view.rs"]
mod tool_view;

use sdl3::video::Window;

use super::character::{CharacterUploadContext, WgpuCharacters};
use super::decals::{DecalPipeline, WgpuDecals};
use super::dynamic::{DynamicUploadContext, GeometryUpload, WgpuDynamic};
use super::effects::{EffectsPipeline, WgpuEffects};
use super::environment::{
    EnvironmentBindings, fallback_planar, fallback_probe, static_environment,
};
use super::gpu_timing::{self, GpuTimer};
use super::lightmap::LightmapAtlas;
use super::material::{WorldMaterialInputs, WorldMaterials, material_bind_group_layout};
use super::postprocess::{EMISSIVE_FORMAT, PRESENTED_FORMAT, PostProcess, SCENE_FORMAT};
use super::props::{PropUpload, WgpuProps};
use super::readback::{poll_offline_capture, read_back_cube_faces, read_back_rgba};
use super::reflections::{
    CaptureFrame, ProbeCube, ReflectionTargets, planar_size_for, planar_view_projection,
    probe_bake_position, probe_face_size, probe_face_view_projection, probe_mip_edge,
};
use super::sky::{SkyPipeline, WgpuSky};
use super::surface::{
    self, CLEAR_COLOR, CLEAR_COLOR_SRGB, DEPTH_FORMAT, SurfaceRecovery, SurfaceStatus,
    present_mode_label,
};
use super::texture::{TextureCache, TextureFiltering};
use super::ui::UiRenderer;
use super::world::{
    DynamicLightsUniform, EnvironmentUniform, WgpuWorldGeometry, WorldDrawTotals, WorldPipeline,
    WorldTextures, environment_bind_group_layout, prepare_world_frame,
};
use crate::engine::lighting::flashlight::{
    Flashlight, PosedBlocker, PosedVisibilityCache, camera_attached_light,
};
use crate::engine::lighting::transport::TransportScene;
use crate::engine::loader::LoadedLevel;
use crate::engine::logging;
use crate::engine::quality::{
    AntiAliasing, GraphicsSpec, LightmapQuality, QualityLevel, ReflectionQuality, TextureClass,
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
use crate::engine::render::common::reflections::{
    Reflections, nearest_visible_reflection_plane, routing_from_mesh,
};
use crate::engine::render::common::stats::{GpuTiming, LevelBuildStats, RenderStats};
use crate::engine::render::common::view::DrawableSize;
use crate::engine::scene::{LocomotionSnapshot, PlayerWave};

/// Static transport and synchronized movable geometry for one synchronous
/// group of rays. No readiness flag outlives the exclusive renderer borrow.
struct WorldVisibilityBatch<'a> {
    transport: &'a mut Option<Arc<TransportScene>>,
    level: Option<&'a crate::engine::level::LevelDef>,
    build: Option<&'a LevelBuild>,
    materials: Option<&'a crate::engine::materials::MaterialTable>,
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
                transport: &mut renderer.dynamic_transport,
                level: renderer.installed_level.as_ref(),
                build: renderer.retained_build.as_deref(),
                materials: renderer.visibility_materials.as_ref(),
                dynamic: &renderer.dynamic,
                visibility: &mut renderer.dynamic_visibility,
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
        // Build the existing transport resource only on demand, regardless of
        // static light or texture settings. This does not run a light solve.
        if self.transport.is_none()
            && let (Some(level), Some(build), Some(materials)) =
                (self.level, self.build, self.materials)
        {
            *self.transport =
                crate::engine::render::common::light_transport::build_transport_scene(
                    level,
                    &build.mesh,
                    &build.batches,
                    materials,
                    &build.lighting,
                    &[],
                )
                .map(|(scene, _)| Arc::new(scene));
        }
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
        self.transport.as_deref().map_or(0.0, |transport| {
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
fn render_trace_finish(stamps: [Option<std::time::Instant>; 6]) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static REPORTS: AtomicUsize = AtomicUsize::new(0);
    let [
        Some(start),
        Some(polled),
        Some(prepared),
        Some(acquired),
        Some(encoded),
        Some(submitted),
    ] = stamps
    else {
        return;
    };
    let total = submitted.saturating_duration_since(start).as_secs_f64() * 1_000.0_f64;
    if (total >= 4.0_f64 || REPORTS.load(Ordering::Relaxed) < 3)
        && REPORTS.fetch_add(1, Ordering::Relaxed) < 96
    {
        let ms = |end: std::time::Instant, begin| {
            end.saturating_duration_since(begin).as_secs_f64() * 1_000.0_f64
        };
        logging::info(format!(
            "[render-cpu] total_ms={total:.6} poll_setup_ms={:.6} prepare_ms={:.6} acquire_ms={:.6} encode_ms={:.6} submit_ms={:.6}",
            ms(polled, start),
            ms(prepared, polled),
            ms(acquired, prepared),
            ms(encoded, acquired),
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
    /// Model-space receiver box covering the slab between its two faces.
    leaf_bounds: crate::engine::spatial::Aabb,
    /// Model-space anchor box reaching into the air on each side of the wall.
    leaf_anchor_bounds: crate::engine::spatial::Aabb,
    /// Model-space anchor box for the fixed frame's two room-side planes.
    frame_anchor_bounds: crate::engine::spatial::Aabb,
}

/// One switchable fixture's runtime bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SwitchableLight {
    /// The fixture's position in the level's `ceiling_lights` array.
    fixture_index: usize,
    /// The light it baked into.
    light_index: usize,
    /// The material slot of its luminous face, for the on/off emission write.
    material_slot: Option<usize>,
    /// Static cannot select prepared illumination; opt-in fixtures retain
    /// the state their vertex-lit surfaces were baked with.
    hold_in_static: bool,
    baked_enabled: bool,
}

impl SwitchableLight {
    const fn enabled_for_mode(self, requested: bool, prepared_illumination: bool) -> bool {
        if self.hold_in_static && !prepared_illumination {
            self.baked_enabled
        } else {
            requested
        }
    }
}

/// One fixed prop's sources share a prepared layer and luminous material state.
#[derive(Clone, Debug)]
struct PropLightBinding {
    controller: usize,
    sources: Vec<usize>,
    baked_enabled: bool,
}

/// The dynamic object handles one door draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DoorDraw {
    /// The static frame's object, spawned once per install.
    frame: Option<DynamicId>,
    /// The moving leaf's object, transformed every frame.
    leaf: Option<DynamicId>,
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

/// The device limits the world pipelines need.
///
/// The world pipeline layout binds groups 0..=4 — group 4 is the frame's
/// attached-light uniform — which is one more than WebGPU's default
/// `maxBindGroups` of 4; the renderer asks for exactly what it binds. Every
/// device the world pipeline is created on goes through this request.
pub(super) fn world_device_limits(available: &wgpu::Limits) -> wgpu::Limits {
    let requested = if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
        && std::env::var("PLACES_BENCH_MAX_BIND_GROUPS").as_deref() == Ok("5")
    {
        5
    } else {
        6
    };
    wgpu::Limits {
        max_bind_groups: available.max_bind_groups.clamp(5, requested),
        // A device outlives individual maps. Negotiate only the format's
        // maximum, then admit each upload by its deduplicated physical count.
        max_texture_array_layers: available.max_texture_array_layers.min(
            u32::try_from(super::lightmap::MAX_LOGICAL_PAIRS.saturating_mul(2)).unwrap_or(u32::MAX),
        ),
        ..wgpu::Limits::default()
    }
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

#[derive(Default)]
struct MapGpuPlan {
    geometry: u64,
    atlas: u64,
    surfaces: u64,
    fixtures: u64,
    models: u64,
    early_transfer_peak: u64,
    transfer: u64,
    images: super::texture::PlannedImages,
    model_keys: ModelImageKeys,
}

type ModelImageKeys = Vec<(std::sync::Weak<crate::engine::materials::RawImage>, String)>;

impl MapGpuPlan {
    fn resident(&self) -> u64 {
        [
            self.geometry,
            self.atlas,
            self.surfaces,
            self.fixtures,
            self.models,
        ]
        .into_iter()
        .fold(MAP_GPU_WORLD_RESERVE, u64::saturating_add)
    }

    fn peak(&self, drawable: u64) -> u64 {
        self.resident()
            .saturating_add(self.transfer)
            .max(self.early_transfer_peak)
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
    let meshes = std::iter::once(build.mesh.as_ref())
        .chain(build.static_light_off.iter().map(|state| &state.mesh));
    // Door and other CPU-only material references are also in the table.
    // Only authored/alternate world draws resolve repeating GPU images.
    for range in meshes.flat_map(|mesh| &mesh.ranges) {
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

struct LevelDynamic {
    scene: DynamicScene,
    door_sources: DoorSources,
    door_objects: Vec<DoorDraw>,
    elevators: crate::engine::render::common::elevators::Draws,
    panels: crate::engine::render::common::electrical_panels::Draws,
}

struct PreparedDynamic {
    level: Option<LevelDynamic>,
    geometry: GeometryUpload,
}

/// Resources for a new world stay separate until every upload is ready.
struct PreparedInstall {
    loaded: LoadedLevel,
    build: Arc<LevelBuild>,
    assets: crate::engine::props::PropAssets,
    characters: CharacterScene,
    preserve_playback: bool,
    textures: TextureCache,
    graphics: GraphicsConfig,
    materials: MaterialRenderState,
    blacklights: crate::engine::lighting::ultraviolet::BlacklightSet,
    uv_transport: Option<Arc<crate::engine::lighting::transport::TransportScene>>,
    transport_prepared: bool,
    atlas: Option<LightmapAtlas>,
    atlas_cursor: Option<usize>,
    fixture_sheets: Vec<Arc<super::texture::GpuTexture>>,
    world: Option<WgpuWorldGeometry>,
    world_upload: Option<super::world::WorldUpload>,
    texture_cursor: usize,
    surface_texture_uses: Vec<(bool, bool)>,
    auxiliary_texture_budget: super::texture::AuxiliaryTextureBudget,
    incoming_peak: u64,
    dynamic: Option<PreparedDynamic>,
    incoming_resident: Option<u64>,
    texture_job: Option<super::texture::TextureJob>,
    texture_ready: std::collections::VecDeque<super::texture::PreparedImage>,
    texture_batch_end: usize,
    upload_error: Option<String>,
    auxiliary_sources: Option<std::collections::VecDeque<super::texture::TextureSource>>,
    retained_character_generation: Option<u64>,
    commit_images: Vec<super::texture::TextureSource>,
    auxiliary_images: std::collections::HashSet<super::texture::TextureKey>,
    sky_plan: Option<super::sky::SkyPlan>,
    sky_cursor: usize,
    uploaded_sky: Option<WgpuSky>,
    item_sheets: Option<Vec<Arc<super::texture::GpuTexture>>>,
    item_image_ids: std::collections::HashSet<usize>,
    texture_outcome: super::texture::CacheOutcome,
    world_textures: Option<WorldTextures>,
    world_materials: Option<WorldMaterials>,
    props: Option<PropUpload>,
    prop_cursor: usize,
    phase: UploadPhase,
    /// Packaged reflection captures, when the world was prepared offline.
    probes: crate::engine::package::world::ProbeCaptures,
    /// True when `probes` must be uploaded instead of baking captures.
    precompiled_probes: bool,
    prepared_caustics: Option<super::caustics::PreparedCaustics>,
    uploaded_caustics: Option<super::caustics::Caustics>,
    uploaded_decals: Option<WgpuDecals>,
    decal_upload: Option<super::decals::DecalUpload>,
    static_decal_upload: Option<super::decals::DecalUpload>,
    static_upload: Option<StaticBankUpload>,
    static_geometry: Option<super::world::WorldUpload>,
    uploaded_static_bank: Option<StaticLightBank>,
}

impl PreparedInstall {
    fn verify_atlas(&self) -> Result<(), String> {
        if self.atlas.as_ref().is_some_and(LightmapAtlas::is_resident)
            != self.build.lightmaps.is_some()
        {
            return Err("The prepared lightmap atlas did not become resident".into());
        }
        Ok(())
    }

    fn prepare_transport(&mut self) {
        if !self.transport_prepared {
            self.uv_transport =
                crate::engine::render::prepare_runtime_transport(&self.loaded, &self.build);
            self.transport_prepared = true;
        }
    }
}

/// Texture/filtering/reflection changes cannot alter immutable atlas data.
/// New or absent CPU resources, including reload replacements, require upload.
fn resident_atlas_matches(
    resident: bool,
    current: Option<&Arc<crate::engine::lighting::lightmap::LevelLightmaps>>,
    next: Option<&Arc<crate::engine::lighting::lightmap::LevelLightmaps>>,
) -> bool {
    resident
        && current
            .zip(next)
            .is_some_and(|(installed, prepared)| Arc::ptr_eq(installed, prepared))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UploadPhase {
    Transport,
    Atlas,
    World,
    Textures,
    Materials,
    Auxiliary,
    Props,
    StaticWorld,
    StaticTextures,
    StaticMaterials,
    StaticProps,
    StaticDecals,
    Caustics,
    Decals,
    Dynamic,
    Commit,
}

enum UploadStep {
    Waiting,
    Advanced,
    Committed,
}

impl UploadPhase {
    fn completes_bank(self, next: Self) -> bool {
        self != next && matches!(self, Self::StaticProps | Self::StaticDecals)
    }
}

struct UploadedLevel {
    sky: Option<WgpuSky>,
    fixture_sheets: Vec<Arc<super::texture::GpuTexture>>,
    world: WgpuWorldGeometry,
    world_textures: WorldTextures,
    world_materials: WorldMaterials,
    props: WgpuProps,
    caustics: Option<super::caustics::Caustics>,
    decals: Option<WgpuDecals>,
    static_bank: Option<StaticLightBank>,
}

/// The inactive exact Static state; toggling swaps these already-uploaded banks.
struct StaticLightBank {
    fixtures: Vec<usize>,
    off_active: bool,
    world: Option<WgpuWorldGeometry>,
    props: Option<WgpuProps>,
    textures: Option<WorldTextures>,
    materials: Option<WorldMaterials>,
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
    /// Overall quality: texture budgets and scene target.
    quality: QualityLevel,
    /// Lighting response, independent of texture budgets.
    lighting_quality: QualityLevel,
    /// Ordinary world texture filtering (a sampler-handle swap at bind time).
    filtering: TextureFiltering,
    /// Whether the emissive/bloom chain runs.
    bloom: bool,
    /// Scene edge smoothing before the visual style and UI.
    anti_aliasing: AntiAliasing,
    /// Whether a baked lightmap atlas exists and how dense it is.
    lightmaps: LightmapQuality,
    /// Whether probe cubemaps and the planar mirror exist.
    reflections: ReflectionQuality,
}

impl Default for GraphicsConfig {
    fn default() -> Self {
        Self {
            quality: QualityLevel::default(),
            lighting_quality: QualityLevel::default(),
            filtering: TextureFiltering::DEFAULT,
            bloom: true,
            anti_aliasing: AntiAliasing::Off,
            lightmaps: LightmapQuality::default(),
            reflections: ReflectionQuality::default(),
        }
    }
}

impl GraphicsConfig {
    #[cfg(feature = "visual-diagnostics")]
    fn diagnostic_state(self) -> serde_json::Value {
        serde_json::json!({
            "quality": self.quality.name(), "lighting": self.lighting_quality.name(),
            "filtering": self.filtering.name(), "bloom": self.bloom,
            "anti_aliasing": self.anti_aliasing,
            "lightmaps": self.lightmaps.name(), "reflections": self.reflections.name(),
        })
    }

    /// What changed between the applied configuration and `next`.
    fn delta_from(self, next: Self) -> GraphicsDelta {
        GraphicsDelta {
            quality: self.quality != next.quality,
            lighting: self.lighting_quality != next.lighting_quality,
            filtering: self.filtering != next.filtering,
            bloom: self.bloom != next.bloom,
            anti_aliasing: self.anti_aliasing != next.anti_aliasing,
            lightmaps: self.lightmaps != next.lightmaps,
            reflections: self.reflections != next.reflections,
        }
    }

    /// The engine-neutral projection the game loop compares.
    ///
    /// The filtering preset crosses the seam as its canonical name so the
    /// settings layer and the renderer never share an internal type; equality
    /// is still exact because both sides canonicalise through the same three
    /// names.
    const fn spec(self) -> GraphicsSpec {
        GraphicsSpec {
            quality: self.quality,
            lighting: self.lighting_quality,
            filtering: self.filtering.name(),
            bloom: self.bloom,
            anti_aliasing: self.anti_aliasing,
            lightmaps: self.lightmaps,
            reflections: self.reflections,
        }
    }
}

/// Which graphics settings changed between the applied state and a request.
///
/// The flags mirror the work each setting owes, which is not the same for all
/// of them: filtering and bloom are frame gates and owe no resource work at
/// all, a quality change re-fits the retained CPU build's textures, and only a
/// lightmap change needs the expensive CPU build. The whole file reads the
/// delta instead of comparing settings again, so a change is classified once.
///
/// One bool per player setting is deliberate: they are independent flags, not
/// a state machine with one active variant (the same reasoning as
/// [`WgpuRenderer`]'s own boolean group).
#[expect(
    clippy::struct_excessive_bools,
    reason = "These flags independently track graphics preferences and surface lifecycle conditions; several can be active together."
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GraphicsDelta {
    /// Texture budgets and scene target.
    quality: bool,
    /// Optional material response.
    lighting: bool,
    /// The world sampler preset (recorded only).
    filtering: bool,
    /// The bloom gate (recorded only).
    bloom: bool,
    anti_aliasing: bool,
    /// The atlas exists/density: the one flag that needs a CPU build.
    lightmaps: bool,
    /// Probe cubemaps and the planar gate.
    reflections: bool,
}

impl GraphicsDelta {
    /// True when any GPU resource work is owed.
    ///
    /// Filtering is a sampler handle the bind groups swap at bind time;
    /// bloom and anti-aliasing are post gates and do not rebuild world resources.
    const fn needs_gpu_work(self) -> bool {
        self.quality || self.lighting || self.lightmaps || self.reflections
    }
}

/// Resolved level emission curves. Fixture sheets and ordinary materials use
/// separate namespaces even when their numeric indices happen to coincide.
#[derive(Default)]
struct LevelEmissionAnimations {
    materials: Vec<Option<EmissionAnimation>>,
    fixtures: Vec<Option<EmissionAnimation>>,
    receiver_pilot: Option<(usize, EmissionAnimation)>,
}

impl LevelEmissionAnimations {
    fn bind_receiver_pilot(
        &mut self,
        level: &crate::engine::level::LevelDef,
        field: Option<&crate::engine::lighting::probes::ProbeField>,
        lighting: &crate::engine::lighting::LevelLighting,
    ) {
        if std::env::var("PLACES_BENCH").as_deref() != Ok("1") {
            return;
        }
        let Some(fixture_index) = std::env::var("PLACES_BENCH_RECEIVER_FIXTURE")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
        else {
            return;
        };
        let bound = level.ceiling_lights.get(fixture_index).and_then(|fixture| {
            let face = crate::engine::level::fixture_face_material_index(
                fixture_index,
                true,
                crate::engine::lighting::fixture_profile(&fixture.fixture).kind,
            );
            let curve = self.fixtures.get(usize::try_from(face).ok()?)?.as_ref()?;
            let source = crate::engine::lighting::prepared_source::PreparedSource::bind(
                field?,
                lighting,
                fixture_index,
            )?;
            Some((source, *curve))
        });
        if let Some((source, curve)) = bound {
            self.receiver_pilot = Some((source.slot, curve));
            logging::info(format!(
                "[receiver-emission-pilot] fixture={fixture_index} source={} slot={} curve={curve:?}",
                source.source_id, source.slot,
            ));
        } else {
            logging::warn(format!(
                "[receiver-emission-pilot] fixture={fixture_index} has no animated prepared direct slot"
            ));
        }
    }
}

/// A visual A/B may freeze the fixture and receiver at an identical phase.
/// The ordinary timing run leaves this override unset.
fn receiver_pilot_animation_time(seconds: f32) -> f32 {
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
    pending_frame: Option<wgpu::SurfaceTexture>,
    surface: Option<wgpu::Surface<'static>>,
    capabilities: Option<wgpu::SurfaceCapabilities>,
    config: wgpu::SurfaceConfiguration,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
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
    flashlight: Option<crate::engine::render::common::Flashlight>,
    remote_flashlight: Option<crate::engine::render::common::Flashlight>,
    flashlight_shadow: Option<super::flashlight::FlashlightShadow>,
    flashlight_pipeline: Option<WorldPipeline>,
    flashlight_characters: PosedVisibilityCache,
    /// The static world mesh uploaded for the loaded level, if any.
    world: Option<WgpuWorldGeometry>,
    /// The loaded level's uploaded prop batches, if any.
    world_props: Option<WgpuProps>,
    static_light_bank: Option<StaticLightBank>,
    /// The loaded level's per-draw GPU textures, resolved at upload.
    world_textures: Option<WorldTextures>,
    /// The loaded level's per-draw GPU materials, resolved at upload.
    world_materials: Option<WorldMaterials>,
    /// The group-2 bind group layout: material parameters, normal map and its
    /// sampler. Created once with the device; shared by every world pipeline
    /// rebuild and every cached material bind group.
    material_layout: wgpu::BindGroupLayout,
    /// The group-3 environment bind group layout: the baked-light switch and
    /// scale, fog, the lightmap pages, the probe cubemap and the planar mirror.
    /// Created once with the device.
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
    /// The player's filtering setting, selecting the world's shared sampler at
    /// bind time (the lightmap sampler never follows it).
    filtering: TextureFiltering,
    /// Prop model cache used only to build the neutral level geometry.
    prop_catalog: crate::engine::loader::PropCatalog,
    prop_assets: crate::engine::props::PropAssets,
    runtime_item_sheets: Vec<Arc<super::texture::GpuTexture>>,
    /// The graphics configuration the setters have recorded (requested).
    ///
    /// Resource preparation snapshots this configuration for its commit.
    graphics_requested: GraphicsConfig,
    /// The graphics configuration whose resources are resident.
    graphics_applied: GraphicsConfig,
    /// The quality level the resident GPU textures were fitted at.
    ///
    /// Compared against the requested level at install time to decide whether
    /// the texture caches must be released; a lightmap-only rebuild at the same
    /// quality reuses every cached texture.
    installed_quality: QualityLevel,
    /// Keeps the active CPU build available to the loader through its weak identity.
    retained_build: Option<Arc<LevelBuild>>,
    prepared_install: Option<PreparedInstall>,
    upload_complete: Option<Arc<std::sync::atomic::AtomicBool>>,
    post_retiring: bool,
    retiring_frozen_bytes: u64,
    retiring_planar_bytes: u64,
    striped_submissions: u8,
    publishing_world: bool,
    map_gpu_charge: u64,
    /// The Lightmaps setting of the resident world.
    installed_lightmaps: LightmapQuality,
    /// Whether the loaded level's atlas uploaded and the shader should sample
    /// it.
    lightmaps_resident: bool,
    /// The loaded level's lightmap atlas pages; an empty atlas (with its white
    /// fallback) before the first level upload and whenever the vertex-lit
    /// fallback is active.
    lightmaps: LightmapAtlas,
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
    /// One GPU sheet per fixture family for the loaded level, indexed by
    /// [`crate::engine::lighting::FixtureKind::index`]; the white fallback for a family
    /// the level does not use.
    fixture_sheets: Vec<std::sync::Arc<super::texture::GpuTexture>>,
    /// The loaded level's separate material and fixture-face animations.
    material_animations: LevelEmissionAnimations,
    /// Seconds of emission-animation time accumulated since the level load.
    animation_seconds: f32,
    /// Invalidates centre samples when immutable lighting resources or switches change.
    entity_lighting_revision: u64,
    /// Only replacement of the level visibility buffers invalidates this
    /// binding. Source switches still advance the receiver lighting revision.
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
    /// Packaged reflection captures for the installed world, when it came from
    /// a compiled package.
    packaged_probes: Option<crate::engine::package::world::ProbeCaptures>,
    /// The level's probe cubemaps and planar target.
    reflection_targets: ReflectionTargets,
    /// The world pipeline set both reflection captures run through: no
    /// culling, reversed front face (the probe projection's Y flip and the
    /// planar mirror both reverse winding), the reflection colour
    /// format.
    capture_pipeline: Option<WorldPipeline>,
    /// Fixed HDR format and shader. Bindings and uniforms stay capture-local.
    probe_prefilter_pipeline: OnceLock<wgpu::ComputePipeline>,
    compiler_probe_only: bool,
    /// The mirror plane selected for the last rendered frame, if any.
    active_plane: Option<usize>,
    capture_weather_active: bool,
    /// The nearest probe cubemap selected for the last rendered frame, as an
    /// index into the level's probe list.
    active_probe: usize,
    /// The top mip level of the resident probe chain, from the packaged
    /// payload (0 while live captures carry level 0 only). Packed into the
    /// environment uniform so the shader's roughness selection never samples a
    /// level that does not exist.
    probe_max_mip: u32,
    /// Capture passes submitted since the level loaded, for the neutral stats.
    reflection_passes: usize,
    /// Whether the CPU frustum test is applied to the world draw ranges.
    culling: bool,
    /// The active texture and scene-target quality. Lighting response has its
    /// own selection so Low lighting retains the chosen texture budgets.
    quality: QualityLevel,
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
    release_runtime_item_sheets: bool,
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
    /// Every switchable fixture's runtime bindings: the baked light it drives
    /// and the material slot of its luminous face.
    switchable_lights: Vec<SwitchableLight>,
    prop_light_bindings: Vec<PropLightBinding>,
    /// Share immutable prepared pages with the retained build; light switches
    /// read only the page count and source identities, never mutate texels.
    lightmap_cpu: Option<Arc<crate::engine::lighting::lightmap::LevelLightmaps>>,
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
    blood_surfaces: Option<Arc<crate::engine::lighting::transport::TransportScene>>,
    /// The GPU side of the effect scene: buffers sized to the level budget and
    /// one uploaded sheet per distinct effect material. Dropped with the
    /// level.
    world_effects: Option<WgpuEffects>,
    /// The effect billboard pipeline for the configured surface format.
    effects_pipeline: Option<EffectsPipeline>,
    /// The effect billboard pipeline for the offscreen scene format.
    effects_scene_pipeline: Option<EffectsPipeline>,
    /// The neutral character scene: every placed skinned prop, its animator
    /// and its baked per-vertex albedo, plus the gameplay's runtime-spawned
    /// actors. Rebuilt on level install and graphics changes; advanced by
    /// `sync_characters`.
    characters: CharacterScene,
    real_character_self_shadows: bool,
    /// The GPU side of the character scene: shared index buffers, one mutable
    /// skinned vertex buffer per character and one environment per character.
    world_characters: Option<WgpuCharacters>,
    character_skin_pipeline: Option<super::skinning::SkinPipeline>,
    character_pipeline_job: Option<startup::CharacterPipelineWorker>,
    /// The `CharacterScene::runtime_generation` the GPU side was last built
    /// from. A runtime spawn or despawn bumps the scene's generation;
    /// `sync_characters` rebuilds `world_characters` when this differs, so
    /// the change is visible on the frame it happens.
    character_runtime_generation: u64,
    /// The level's CPU bake, kept for the dynamic objects' light probes. The
    /// static path needs it only while building; a moving object samples it as
    /// it moves.
    dynamic_lighting: Option<crate::engine::lighting::LevelLighting>,
    /// The prepared irradiance field moving objects and characters sample.
    dynamic_field: Option<std::sync::Arc<crate::engine::lighting::probes::ProbeField>>,
    /// Exact prepared triangles and alpha for moving-source visibility; no solve.
    dynamic_transport: Option<std::sync::Arc<crate::engine::lighting::transport::TransportScene>>,
    visibility_materials: Option<crate::engine::materials::MaterialTable>,
    static_visibility: super::lighting_visibility::StaticVisibility,
    contact_shadows: [crate::engine::render::common::dynamic_lights::ContactShadowUniform; 8],
    contact_shadow_count: usize,
    contact_floors: crate::engine::lighting::contact_shadows::ContactFloorCache,
    blacklights: crate::engine::lighting::ultraviolet::BlacklightSet,
    dynamic_visibility: crate::engine::render::common::dynamic_visibility::DynamicVisibility,
    dynamic_visibility_error: Option<String>,
    #[cfg(feature = "visual-diagnostics")]
    probe_visualization: Option<WgpuWorldGeometry>,
    /// The frame state of the last submitted `render_scene`, so the one-shot
    /// capture can re-encode the same view. `None` until a frame has been
    /// rendered, and after a level or size change that invalidated the state.
    last_frame: Option<super::world::WorldFrame>,
    adapter_info: wgpu::AdapterInfo,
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
enum RuntimeSpawnRotation {
    Yaw(f32),
    Pose([f32; 4]),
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
            RuntimeSpawnRotation::Pose(orientation),
            scale,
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

        let (device, queue) = startup::owner_wait(
            async {
                adapter
                    .request_device(&wgpu::DeviceDescriptor {
                        label: Some("places-wgpu"),
                        required_limits: world_device_limits(&adapter.limits()),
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

    /// Builds a window-free renderer for the offline probe capture.
    ///
    /// The engine never calls this: the player always owns a surface. The
    /// compiler uses it to install a prepared world and render its reflection
    /// probes with the exact pipelines the player will use, so the packaged
    /// cubemaps are the proven capture result rather than a second
    /// implementation. There is no swapchain, so `present`, `render_scene` and
    /// recovery are never called; installation, probe capture and read-back
    /// only touch the device and queue.
    ///
    /// # Errors
    ///
    /// Returns an error when no native adapter or device is available.
    pub fn new_headless(drawable_size: DrawableSize) -> Result<Self, String> {
        let mut timer = crate::engine::perf::loading::StageTimer::new("renderer-offline-bootstrap");
        let backend = surface::NATIVE_BACKEND;
        let instance = surface::create_instance()?;
        let adapter = pollster::block_on(surface::request_adapter(&instance, backend, None))?;
        timer.step("instance-adapter-driver");
        let adapter_info = adapter.get_info();
        Self::check_native_backend(&adapter_info, backend)?;
        logging::info(format_args!(
            "[compiler-capture-device] adapter={:?} backend={:?} vendor={:#06x} device={:#06x}",
            adapter_info.name, adapter_info.backend, adapter_info.vendor, adapter_info.device
        ));
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("places-wgpu-compiler"),
            required_limits: world_device_limits(&adapter.limits()),
            required_features: gpu_timing::required_features(adapter.features()),
            memory_hints: device_memory_hints(),
            ..Default::default()
        }))
        .map_err(|error| {
            format!(
                "wgpu could not create a device on '{}' ({}): {error}.{}",
                adapter_info.name,
                surface::native_backend_label(),
                surface::DRIVER_HELP
            )
        })?;
        timer.step("device-driver");
        let device_lost = Self::watch_device_loss(&device);
        validate_drawable(drawable_size, device.limits().max_texture_dimension_2d)?;
        // A synthetic presentation configuration: pipelines that name the
        // surface format must exist, but no surface is ever configured or
        // presented. Probe captures render to the fixed reflection format.
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        Ok(Self::assemble(
            instance,
            None,
            None,
            adapter,
            adapter_info,
            device,
            queue,
            format,
            wgpu::PresentMode::Fifo,
            wgpu::CompositeAlphaMode::Opaque,
            drawable_size,
            device_lost,
        ))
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
        let lightmaps = LightmapAtlas::empty(&device, &queue);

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
        let static_visibility = super::lighting_visibility::StaticVisibility::new(&device, None);
        let renderer = Self {
            window: None,
            surface,
            capabilities,
            config,
            adapter,
            device,
            queue,
            instance,
            depth: None,
            tool_depth: None,
            depth_size: DrawableSize::new(0, 0),
            drawable_size,
            world_pipeline: None,
            startup_pipelines: None,
            flashlight: None,
            remote_flashlight: None,
            flashlight_shadow: None,
            flashlight_pipeline: None,
            flashlight_characters: PosedVisibilityCache::default(),
            world: None,
            world_props: None,
            static_light_bank: None,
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
            runtime_item_sheets: Vec::new(),
            graphics_requested: GraphicsConfig::default(),
            graphics_applied: GraphicsConfig::default(),
            installed_quality: QualityLevel::default(),
            retained_build: None,
            prepared_install: None,
            upload_complete: None,
            post_retiring: false,
            retiring_frozen_bytes: 0,
            retiring_planar_bytes: 0,
            striped_submissions: 0,
            publishing_world: false,
            map_gpu_charge: 0,
            installed_lightmaps: LightmapQuality::default(),
            lightmaps_resident: false,
            lightmaps,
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
            entity_lighting_revision: 0,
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
            packaged_probes: None,
            capture_pipeline: None,
            probe_prefilter_pipeline: OnceLock::new(),
            compiler_probe_only: false,
            active_plane: None,
            capture_weather_active: false,
            active_probe: 0,
            probe_max_mip: 0,
            reflection_passes: 0,
            culling: true,
            quality: QualityLevel::default(),
            lighting_quality: QualityLevel::default(),
            level_stats: LevelBuildStats::default(),
            // Visual diagnostic receipts report the last surface submission,
            // even for capture-only runs or before the first mode selection.
            collect_render_stats: cfg!(feature = "visual-diagnostics") && logging::verbose(),
            render_stats: RenderStats::default(),
            gpu_timer,
            #[cfg(feature = "visual-diagnostics")]
            gpu_resource_trace: GpuResourceTrace::requested(),
            needs_configure: !drawable_size.is_empty(),
            vsync: true,
            pending_frame: None,
            surface_lost: false,
            fatal: None,
            device_lost,
            dynamic: DynamicScene::new(),
            runtime_dynamic: None,
            runtime_dynamic_dirty: false,
            retiring_runtime_dynamic_copy: false,
            release_runtime_item_sheets: false,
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
            blood_surfaces: None,
            world_effects: None,
            effects_pipeline: None,
            effects_scene_pipeline: None,
            door_sources: Vec::new(),
            door_objects: Vec::new(),
            elevator_draws: crate::engine::render::common::elevators::Draws::default(),
            electrical_panel_draws:
                crate::engine::render::common::electrical_panels::Draws::default(),
            switchable_lights: Vec::new(),
            prop_light_bindings: Vec::new(),
            lightmap_cpu: None,
            level_id: None,
            installed_level: None,
            world_dynamic: None,
            characters: CharacterScene::new(),
            real_character_self_shadows: false,
            world_characters: None,
            character_skin_pipeline: None,
            character_pipeline_job: None,
            character_runtime_generation: 0,
            dynamic_lighting: None,
            dynamic_field: None,
            dynamic_transport: None,
            visibility_materials: None,
            static_visibility,
            contact_shadows:
                [crate::engine::render::common::dynamic_lights::ContactShadowUniform::ZERO; 8],
            contact_shadow_count: 0,
            contact_floors: crate::engine::lighting::contact_shadows::ContactFloorCache::default(),
            blacklights: crate::engine::lighting::ultraviolet::BlacklightSet::default(),
            dynamic_visibility:
                crate::engine::render::common::dynamic_visibility::DynamicVisibility::new(),
            dynamic_visibility_error: None,
            #[cfg(feature = "visual-diagnostics")]
            probe_visualization: None,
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
    fn watch_device_loss(device: &wgpu::Device) -> Arc<OnceLock<String>> {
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

    /// Records the drawable size and schedules a surface/depth rebuild.
    ///
    /// A zero width or height (a minimized or hidden window) is not an error:
    /// the surface is left configured but no frame is acquired until the
    /// drawable is valid again. Returns `true` when the size changed.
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
        let pending_quality = self
            .prepared_install
            .as_ref()
            .map_or(self.quality, |pending| pending.graphics.quality);
        let post_charge = charge_for(self.quality).max(charge_for(pending_quality));
        let current_mirror = self
            .live_planar_bytes()
            .saturating_add(self.retiring_planar_bytes);
        let mirror_delta = if self.reflections.planar_wanted() {
            super::reflections::planar_bytes(planar_size_for(size))
                .saturating_sub(PLANAR_RESERVE)
                .saturating_sub(current_mirror.saturating_sub(PLANAR_RESERVE))
        } else {
            0
        };
        let total = self
            .resident_world_charge()
            .saturating_add(self.pending_world_charge())
            .saturating_add(post_charge)
            .saturating_add(self.retained_frozen_bytes())
            .saturating_add(mirror_delta);
        let limit = crate::engine::resources::gpu_budget();
        if total > limit {
            return Err(format!(
                "Display drawable {}x{} refused by the map GPU budget ({total} > {limit} charged bytes)",
                size.width, size.height
            ));
        }
        Ok(())
    }

    pub fn set_drawable_size(&mut self, size: DrawableSize) -> bool {
        if self.drawable_size == size {
            return false;
        }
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
            self.blood_surfaces = None;
        }
    }
    pub fn clear_blood(&mut self) {
        self.blood.clear();
        self.blood_gpu = None;
        self.pistol_gpu = None;
        self.blood_surfaces = None;
    }
    pub fn emit_blood(&mut self, request: crate::engine::render::common::blood::BloodEmission) {
        self.blood.emit(request);
        if self.blood.has_pending() {
            self.ensure_impact_surfaces();
        }
    }
    fn ensure_impact_surfaces(&mut self) {
        if self.blood_surfaces.is_none() {
            if let (Some(level), Some(build), Some(materials)) = (
                &self.installed_level,
                &self.retained_build,
                &self.visibility_materials,
            ) {
                self.blood_surfaces =
                    crate::engine::render::common::light_transport::build_surface_scene(
                        level,
                        &build.mesh,
                        &build.batches,
                        materials,
                    );
            }
            if self.blood_surfaces.is_none() {
                logging::warn_once(
                    "impact-surfaces",
                    "Static impact surface index unavailable within the triangle budget",
                );
            }
        }
    }
    pub fn pistol_impact(
        &mut self,
        origin: glam::Vec3,
        segment: glam::Vec3,
        ignored: &str,
        fallback_segment: impl FnOnce() -> glam::Vec3,
    ) -> Option<crate::engine::render::ShotImpact> {
        let world = self.dynamic_transport.as_deref();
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
    pub fn pistol_mark_count(&self) -> usize {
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
            self.quality,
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
    /// The neutral scene updates transforms and refreshes environmental
    /// lighting each frame; the GPU side then writes each object's new model
    /// matrix and light scale into its environment uniform. A still scene
    /// writes nothing.
    pub fn update_dynamic(&mut self, delta_seconds: f32) -> DynamicUpdate {
        if self.check_device_lost() {
            return DynamicUpdate::default();
        }
        self.advance_runtime_dynamic();
        if delta_seconds.is_finite() && delta_seconds > 0.0 {
            self.animation_seconds += delta_seconds;
        }
        // Floats ride an absolute clock before the spin/probe pass, so a
        // moved float's probe is sampled at this frame's surface pose.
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
        let update = self.refresh_dynamic_lighting(delta_seconds);
        cpu_trace_finish("dynamic_receivers", lighting_started);
        let caustics_started = cpu_trace_start(self.animation_seconds);
        if self.dynamic_transport.is_none() && self.caustics.has_active_sources() {
            match self.dynamic_visibility.sync(&self.dynamic) {
                Ok(_) => self.dynamic_visibility_error = None,
                Err(error) => self.dynamic_visibility_error = Some(error),
            }
        }
        if self.dynamic_visibility_error.is_none() {
            self.caustics
                .refresh_dynamic_visibility(&self.queue, &self.dynamic_visibility);
        }
        cpu_trace_finish("caustics_visibility", caustics_started);
        self.caustics.update(
            &self.queue,
            self.animation_seconds,
            self.flashlight.is_some(),
        );
        cpu_trace_finish("dynamic_lighting", lighting_started);
        let upload_started = cpu_trace_start(self.animation_seconds);
        let environment = self.entity_environment();
        if let Some(dynamic) = self.world_dynamic.as_mut() {
            let receiver_gain = self
                .material_animations
                .receiver_pilot
                .map(|(slot, curve)| {
                    (
                        slot,
                        curve.factor(receiver_pilot_animation_time(self.animation_seconds)),
                    )
                });
            dynamic.sync_with_blacklight(
                &self.queue,
                &self.dynamic,
                &environment,
                receiver_gain,
                self.dynamic_transport.as_deref().map(|scene| {
                    crate::engine::lighting::ultraviolet::BlacklightVisibility {
                        sources: &self.blacklights,
                        scene,
                        dynamic: self
                            .dynamic_visibility_error
                            .is_none()
                            .then_some(&self.dynamic_visibility),
                    }
                }),
                self.dynamic_visibility_error
                    .is_none()
                    .then_some((&self.caustics, &self.dynamic_visibility)),
            );
        }
        #[cfg(feature = "visual-diagnostics")]
        if self.visual_diagnostic == super::diagnostics::VisualDiagnosticMode::ProbeNeighborhood {
            self.refresh_probe_visualization();
        }
        cpu_trace_finish("dynamic_upload", upload_started);
        update
    }

    fn refresh_dynamic_lighting(&mut self, delta_seconds: f32) -> DynamicUpdate {
        let visibility = self
            .dynamic_transport
            .as_ref()
            .map(|_| &mut self.dynamic_visibility);
        match self.dynamic.update_with_visibility_and_lighting_revision(
            delta_seconds,
            self.dynamic_lighting.as_ref(),
            self.dynamic_field.as_deref(),
            self.dynamic_transport.as_deref(),
            visibility,
            self.entity_lighting_revision,
        ) {
            Ok(update) => {
                self.dynamic_visibility_error = None;
                update
            }
            Err(error) => {
                logging::warn_once(
                    "movable-visibility",
                    format!("[entity-lighting] movable visibility unavailable: {error}"),
                );
                self.dynamic_visibility_error = Some(error);
                self.dynamic.update_with_field_and_scene(
                    0.0,
                    self.dynamic_lighting.as_ref(),
                    self.dynamic_field.as_deref(),
                    self.dynamic_transport.as_deref(),
                )
            }
        }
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

    /// Updates focused-water radiance without rebuilding static lighting.
    pub fn set_caustics_source(
        &mut self,
        id: &str,
        on: Option<bool>,
        intensity: Option<f32>,
        color: Option<[f32; 3]>,
    ) -> bool {
        self.caustics
            .set_source(id, on, intensity, color, &self.queue)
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
        let mut result = self.caustics.diagnostics();
        let receivers: Vec<_> = self
            .dynamic
            .objects()
            .iter()
            .enumerate()
            .filter_map(|(slot, object)| {
                let receiver = &self
                    .world_dynamic
                    .as_ref()?
                    .diagnostic_uniform(slot)?
                    .caustics_receiver;
                Some(serde_json::json!({
                    "id": format!("{:?}", object.id()),
                    "model": object.mesh().model_path,
                    "bounds_min": receiver.bounds_min,
                    "bounds_extent": receiver.bounds_extent,
                    "radiance": receiver.radiance,
                }))
            })
            .collect();
        if let Some(object) = result.as_object_mut() {
            drop(object.insert("dynamic_receivers".into(), serde_json::json!(receivers)));
        }
        result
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
                        .map(|character| (character.blood_identity(), character)),
                    |character| PosedBlocker {
                        asset: std::ptr::from_ref(character.asset().as_ref()).addr(),
                        instance: character.instance_id(),
                        opacity: character.opacity(),
                        revision: character.animator().revision(),
                        bounds: character.world_bounds(),
                        model: character.transform(),
                        textures: &character.asset().model.textures,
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

    fn prepare_flashlight_shadow(&mut self) {
        let Some(light) = self.flashlight else {
            return;
        };
        let edge = super::flashlight::shadow_edge(self.quality, self.drawable_size.height);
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
        shadow.frame = super::flashlight::flashlight_frame(light);
        shadow
            .pipeline
            .upload_camera(&self.queue, shadow.frame.view_projection, shadow.frame.eye);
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

    fn encode_flashlight_shadow(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.flashlight.is_none() {
            return;
        }
        let (Some(shadow), Some(world), Some(textures), Some(materials), Some(environment)) = (
            self.flashlight_shadow.as_ref(),
            self.world.as_ref(),
            self.world_textures.as_ref(),
            self.world_materials.as_ref(),
            self.environment.as_ref(),
        ) else {
            return;
        };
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
                refraction: false,
                geometry: world,
                textures,
                materials,
                environment: environment.bind_group_for_probe(self.active_probe),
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
            RuntimeSpawnRotation::Yaw(yaw_degrees),
            scale,
            true,
        )
    }

    fn spawn_runtime_model_inner(
        &mut self,
        key: u64,
        model: &str,
        position: [f32; 3],
        rotation: RuntimeSpawnRotation,
        scale: f32,
        upload: bool,
    ) -> bool {
        if self.check_device_lost() || self.prepared_install.is_some() {
            return false;
        }
        // The catalogue maps a registry id to its model path; a string the
        // catalogue does not know is tried as a model path directly, so the
        // call serves both the engine's registry ids and raw paths.
        let path = self
            .prop_catalog
            .get(model)
            .model
            .filter(|path| !path.is_empty());
        let resolved_path = path.as_deref().unwrap_or(model);
        let asset = match self.prop_assets.resolve(resolved_path) {
            Ok(asset) => asset,
            Err(error) => {
                self.prop_assets.report_failure(resolved_path, &error);
                return false;
            }
        };
        let replacing = self.runtime_objects.get(&key).map(|current| current.id);
        let (yaw, pose) = match rotation {
            RuntimeSpawnRotation::Yaw(yaw) => (yaw, None),
            RuntimeSpawnRotation::Pose(pose) => (0.0, Some(pose)),
        };
        let Some(candidate) = self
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
        let total = self.runtime_geometry_total(&plan);
        let limit = crate::engine::resources::gpu_budget();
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
        let base = total.saturating_sub(self.textures.runtime_extra_bytes());
        let sources = Self::model_texture_sources(&asset.model, self.quality, &mut self.textures);
        if let Err(error) = self.prepare_runtime_sources_with_base(&sources, base) {
            self.refresh_runtime_image_admission();
            logging::warn(error);
            return false;
        }
        // No fallible membership operation remains. Keep this reservation
        // through batched calls and the upload fence so another request can't
        // spend the admitted destination bytes before the GPU sees them.
        self.reserve_runtime_geometry(plan);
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
            RuntimeSpawnRotation::Pose(prop.orientation().to_array()),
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
                    RuntimeSpawnRotation::Pose(prop.orientation().to_array()),
                    prop.scale,
                    false,
                ) {
                    Ok(())
                } else {
                    Err(index)
                }
            });
        timer.step("neutral-spawns");
        self.release_runtime_item_sheets = true;
        if outcome
            .as_ref()
            .map_or_else(|index| *index > 0, |()| !props.is_empty())
        {
            self.upload_dynamic();
        }
        self.release_item_sheets_after_dynamic_upload();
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

    /// Publishes the current interpolated physics pose of a retained model.
    /// A reported physics model is visible. Other callers keep using the
    /// unconditional setters, including recovery and scripted model edits.
    pub fn publish_physics_prop_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) {
        let Some(RuntimeObject { id, slot }) = self.runtime_objects.get_mut(&key) else {
            return;
        };
        let Some(pose_accepted) =
            self.dynamic
                .publish_visible_pose(*id, slot, position, orientation)
        else {
            return;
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
            "switchable_indirect_sources": self.dynamic_field.as_ref().map(|field| {
                field.switchable_indirect.iter().map(|plane| plane.light_index).collect::<Vec<_>>()
            }),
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
        self.runtime_item_sheets.clear();
        self.invalidate_frame();
        self.cancel_prepared_install();
        self.cancel_runtime_dynamic();
        self.drop_dynamic_geometry();
        self.runtime_dynamic_dirty = false;
        self.release_runtime_item_sheets = false;
        self.map_gpu_charge = 0;
        self.world = None;
        self.world_props = None;
        self.world_textures = None;
        self.world_materials = None;
        self.static_light_bank = None;
        self.decals = None;
        self.sky = None;
        self.environment = None;
        self.retained_build = None;
        self.pistol_static_targets.clear();
        self.lightmap_cpu = None;
        self.packaged_probes = None;
        self.water_interactions = super::water::Interactions::default();
        self.reset_refraction();
        self.installed_level = None;
        self.level_id = None;
        self.dynamic_lighting = None;
        self.dynamic_field = None;
        self.dynamic_transport = None;
        self.clear_blood();
        self.visibility_materials = None;
        self.contact_shadow_count = 0;
        self.contact_floors =
            crate::engine::lighting::contact_shadows::ContactFloorCache::default();
        self.static_visibility =
            super::lighting_visibility::StaticVisibility::new(&self.device, None);
        self.static_visibility_revision = self.static_visibility_revision.wrapping_add(1);
        self.entity_lighting_revision = self.entity_lighting_revision.wrapping_add(1);
        self.world_dynamic = None;
        self.world_characters = None;
        self.world_effects = None;
        self.clear_actor_scenes();
        self.dynamic_visibility =
            crate::engine::render::common::dynamic_visibility::DynamicVisibility::new();
        self.dynamic_visibility_error = None;
        self.effects = EffectScene::new();
        self.prop_assets = crate::engine::props::PropAssets::load_default();
        self.runtime_objects.clear();
        self.elevator_draws = crate::engine::render::common::elevators::Draws::default();
        self.electrical_panel_draws.clear();
        self.door_sources.clear();
        self.door_objects.clear();
        self.switchable_lights.clear();
        self.prop_light_bindings.clear();
        self.fixture_sheets.clear();
        self.material_animations = LevelEmissionAnimations::default();
        self.flashlight = None;
        self.remote_flashlight = None;
        self.flashlight_characters.clear();
        self.blacklights = crate::engine::lighting::ultraviolet::BlacklightSet::default();
        self.textures.release_profile_textures();
        self.textures.finish_install_plan();
        self.release_unloaded_frame_bindings();
        self.lightmaps = LightmapAtlas::empty(&self.device, &self.queue);
        self.lightmaps_resident = false;
        self.retire_planar();
        self.reflection_targets = ReflectionTargets::default();
        self.reflections.routing =
            crate::engine::render::common::reflections::ReflectionRouting::default();
        self.active_plane = None;
        self.active_probe = 0;
        self.probe_max_mip = 0;
        self.reflection_passes = 0;
        self.animation_seconds = 0.0;
        self.entity_lighting_revision = self.entity_lighting_revision.wrapping_add(1);
        self.level_stats = LevelBuildStats::default();
        self.render_stats = RenderStats::default();
        self.fog = LevelFog::global_only();
        self.fence_upload();
        #[cfg(feature = "visual-diagnostics")]
        {
            self.probe_visualization = None;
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
            let Some((leaf_low, leaf_high)) = models.leaf.bounds() else {
                continue;
            };
            let Some((frame_low, frame_high)) = models.frame.bounds() else {
                continue;
            };
            let half = (def.thickness * 0.5).max(0.0);
            let leaf_bounds = crate::engine::spatial::Aabb {
                min: [leaf_low[0], leaf_low[1], (-half - 0.001).max(leaf_low[2])],
                max: [leaf_high[0], leaf_high[1], (half + 0.001).min(leaf_high[2])],
            };
            let (near, far) = frame.span();
            let air_low = near.min(far) - 0.03;
            let air_high = near.max(far) + 0.03;
            let leaf_anchor_bounds = crate::engine::spatial::Aabb {
                min: [leaf_low[0], leaf_low[1], air_low],
                max: [leaf_high[0], leaf_high[1], air_high],
            };
            let frame_anchor_bounds = crate::engine::spatial::Aabb {
                min: [frame_low[0], frame_low[1], air_low],
                max: [frame_high[0], frame_high[1], air_high],
            };
            sources.push((
                DoorPlacement {
                    hinge,
                    yaw_degrees: def.rotation_degrees,
                    leaf_bounds,
                    leaf_anchor_bounds,
                    frame_anchor_bounds,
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
            if let Some(frame_id) = frame {
                let _anchors =
                    scene.set_lighting_anchor_bounds(frame_id, Some(placement.frame_anchor_bounds));
            }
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
            if let Some(leaf_id) = leaf {
                let _bounds =
                    scene.set_lighting_receiver(leaf_id, None, Some(placement.leaf_bounds));
                let _anchors =
                    scene.set_lighting_anchor_bounds(leaf_id, Some(placement.leaf_anchor_bounds));
            }
            door_objects.push(DoorDraw { frame, leaf });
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
            let Some(draw) = self.door_objects.get(slot) else {
                continue;
            };
            let Some(leaf) = draw.leaf else {
                continue;
            };
            let hinge = [door.def.x, door.base_y(), door.def.z];
            let _transform_changed = self.dynamic.set_transform(leaf, hinge, door.angle(), 1.0);
        }
    }

    /// Publishes cabin and sliding-leaf transforms from authoritative gameplay poses.
    pub fn sync_elevators(&mut self, elevators: &[crate::engine::elevator::Elevator]) {
        let spawned = self.elevator_draws.sync(&mut self.dynamic, elevators);
        if !elevators.is_empty() && (spawned || self.world_dynamic.is_none()) {
            // Publish actual receiver samples before the first upload, avoiding
            // a one-frame ambient flash on new/arriving closed doors.
            let _update = self.refresh_dynamic_lighting(0.0);
            self.upload_dynamic();
        }
    }

    /// Keep both moving parts on the gameplay cabinet's independent hinge poses.
    pub fn sync_electrical_panels(&mut self, panels: &[crate::engine::electrical_panel::Panel]) {
        if self
            .electrical_panel_draws
            .sync(&mut self.dynamic, &mut self.prop_assets, panels)
        {
            let _update = self.refresh_dynamic_lighting(0.0);
            self.upload_dynamic();
        }
    }

    /// How many doors the installed level draws, and how many spawned.
    #[must_use]
    pub const fn door_render_counts(&self) -> (usize, usize) {
        (self.door_sources.len(), self.door_objects.len())
    }

    /// Records every switchable fixture's runtime bindings for this install.
    ///
    /// The face slot comes from the uploaded draw set and materials: a
    /// switchable fixture owns its own `Light` draw (its private material
    /// index), so the material entry that draw uses is exactly the uniform the
    /// on/off write targets.
    fn prepare_switchable_lights(&mut self, level: &crate::engine::level::LevelDef) {
        self.switchable_lights.clear();
        self.prop_light_bindings.clear();
        let Some(lighting) = self.dynamic_lighting.as_ref() else {
            return;
        };
        let animations =
            Self::resolve_animations(level, &crate::engine::materials::MaterialTable::default());
        for (fixture_index, fixture) in level.ceiling_lights.iter().enumerate() {
            let kind = crate::engine::lighting::fixture_profile(&fixture.fixture).kind;
            let face_material =
                crate::engine::level::fixture_face_material_index(fixture_index, true, kind);
            let animation = usize::try_from(face_material)
                .ok()
                .and_then(|slot| animations.fixtures.get(slot))
                .copied()
                .flatten();
            if let Some(props) = self.world_props.as_mut() {
                props.configure_light_control(
                    &self.queue,
                    u32::try_from(fixture_index).unwrap_or(u32::MAX),
                    if fixture.switchable
                        || kind == crate::engine::lighting::FixtureKind::BlacklightTube
                    {
                        fixture.enabled
                    } else {
                        true
                    },
                    1.0,
                    animation,
                );
            }
            if !fixture.switchable && kind != crate::engine::lighting::FixtureKind::BlacklightTube {
                continue;
            }
            let Some(light_index) = lighting.fixture_light_index(fixture_index) else {
                continue;
            };
            let material_slot = self
                .world
                .as_ref()
                .zip(self.world_materials.as_ref())
                .and_then(|(world, materials)| {
                    world
                        .draws()
                        .iter()
                        .position(|draw| {
                            draw.kind == SurfaceKind::Light && draw.material == face_material
                        })
                        .and_then(|draw| materials.slot_for_draw(draw))
                });
            if let Some(slot) = material_slot
                && let Some(materials) = self.world_materials.as_mut()
            {
                let _changed = materials.set_emission_scale(
                    &self.queue,
                    slot,
                    if fixture.enabled { 1.0 } else { 0.0 },
                );
            }
            self.switchable_lights.push(SwitchableLight {
                fixture_index,
                light_index,
                material_slot,
                hold_in_static: fixture.hold_in_static,
                baked_enabled: fixture.enabled,
            });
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
                self.prop_light_bindings.push(PropLightBinding {
                    controller,
                    sources: crate::engine::lighting::switchable::prop_source_members(
                        lighting, index, prop,
                    )
                    .collect(),
                    baked_enabled: control.enabled,
                });
            }
        }
    }

    /// Applies the frame's fixture switches: illumination and face emission.
    ///
    /// A switchable fixture's illumination is a prepared layer group, so
    /// toggling it only rewrites the environment uniform's enabled mask: the
    /// shader adds exactly the pairs of the groups that are on. Its luminous
    /// face is scaled by the same state, so a light that is off does not keep
    /// glowing. Both writes are bounded by one material uniform and one
    /// environment uniform, and an empty list costs nothing.
    pub fn apply_light_toggles(&mut self, toggles: &[(usize, bool)]) {
        if toggles.is_empty() || self.check_device_lost() {
            return;
        }
        self.select_static_light_state(toggles);
        let mut changed = false;
        for (controller, requested) in toggles {
            if let Some(binding) = self
                .switchable_lights
                .iter()
                .find(|binding| binding.fixture_index == *controller)
                .copied()
            {
                let enabled = binding.enabled_for_mode(*requested, self.lightmaps.is_resident());
                if let Some(slot) = binding.material_slot
                    && let Some(materials) = self.world_materials.as_mut()
                {
                    let _changed = materials.set_emission_scale(
                        &self.queue,
                        slot,
                        if enabled { 1.0 } else { 0.0 },
                    );
                }
                if let Some(props) = self.world_props.as_mut() {
                    props.set_light_enabled(
                        &self.queue,
                        u32::try_from(*controller).unwrap_or(u32::MAX),
                        enabled,
                    );
                }
                if let Some(lighting) = self.dynamic_lighting.as_mut() {
                    for source in lighting.fixture_light_indices(binding.fixture_index) {
                        changed |= lighting.set_light_enabled(source, enabled);
                    }
                }
            } else if let Some(binding) = self
                .prop_light_bindings
                .iter()
                .find(|binding| binding.controller == *controller)
            {
                // Static stores one immutable vertex-lit state. Hold both the
                // face and live source to that same state; Full selects layers.
                let enabled = if self.lightmaps.is_resident() {
                    *requested
                } else {
                    binding.baked_enabled
                };
                if let Some(props) = self.world_props.as_mut() {
                    props.set_light_enabled(
                        &self.queue,
                        u32::try_from(*controller).unwrap_or(u32::MAX),
                        enabled,
                    );
                }
                if let Some(lighting) = self.dynamic_lighting.as_mut() {
                    for source in &binding.sources {
                        changed |= lighting.set_light_enabled(*source, enabled);
                    }
                }
            }
        }
        if changed {
            if let Some(lighting) = self.dynamic_lighting.as_ref() {
                self.caustics.refresh_sources(&self.queue, lighting);
            }
            let previous_revision = self.entity_lighting_revision;
            self.entity_lighting_revision = self.entity_lighting_revision.wrapping_add(1);
            self.dynamic.retain_static_visibility_on_source_change(
                previous_revision,
                self.entity_lighting_revision,
            );
            self.characters.retain_static_visibility_on_source_change(
                previous_revision,
                self.entity_lighting_revision,
            );
            // Water samples the static probe radiance while its normals animate.
            // A switched source invalidates that radiance just as it invalidates
            // the incident atlas mask. Reuse the existing bounded two-probe
            // capture, once per actual source change, only in wet scenes.
            let refresh_water_probes =
                self.water_interactions.has_water() && !self.reflection_targets.probes().is_empty();
            if refresh_water_probes {
                // Live captures have only a base level; never sample the stale
                // prefiltered package mips after replacing their radiance.
                self.probe_max_mip = 0;
            }
            let uniform = self.level_environment();
            if let Some(environment) = self.environment.as_mut() {
                let _update_stats = environment.update(&self.queue, &uniform);
            }
            if refresh_water_probes {
                // Probes represent the static scene. Live subjects bind these
                // same targets for sampling and cannot be bound during a bake.
                let dynamic = self.world_dynamic.take();
                let characters = self.world_characters.take();
                self.bake_reflection_probes();
                self.world_dynamic = dynamic;
                self.world_characters = characters;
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
            self.quality,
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

    fn runtime_geometry_total(&self, plan: &GeometryUpload) -> u64 {
        let destination = plan.destination_bytes();
        let abandoned = self
            .runtime_dynamic
            .as_ref()
            .map_or(0, |old| old.abandoned_bytes(plan));
        let retiring_copy = self.retiring_runtime_dynamic_copy
            || (abandoned != 0 && self.upload_complete.is_some());
        self.world_charge_with_dynamic(destination, abandoned, retiring_copy)
            .saturating_add(self.transition_attachment_bytes(self.quality))
            .saturating_add(self.pending_world_charge())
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
                let limit = crate::engine::resources::gpu_budget();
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
        let Some(mut upload) = self.runtime_dynamic.take() else {
            self.runtime_dynamic_dirty = false;
            self.release_item_sheets_after_dynamic_upload();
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
            self.release_item_sheets_after_dynamic_upload();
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
            self.release_item_sheets_after_dynamic_upload();
            self.retire_runtime_geometry(upload.allocated_bytes());
            logging::warn(format!(
                "Cannot upload dynamic geometry: {error}; retaining active geometry"
            ));
            return;
        }
        self.runtime_dynamic = Some(upload);
    }

    fn release_item_sheets_after_dynamic_upload(&mut self) {
        if self.release_runtime_item_sheets && !self.runtime_dynamic_dirty {
            self.release_runtime_item_sheets = false;
            self.runtime_item_sheets.clear();
            if !keep_idle_texture_cache() {
                self.textures.release_unreferenced();
            }
        }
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
                .saturating_add(self.transition_attachment_bytes(self.quality))
                .saturating_add(added);
            self.textures.set_runtime_extra_limit(
                crate::engine::resources::gpu_budget().saturating_sub(base),
                false,
            );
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
        let environment = self.entity_environment();
        let mut ctx = DynamicUploadContext {
            device: &self.device,
            queue: &self.queue,
            cache: &mut self.textures,
            material_layout: &self.material_layout,
            environment_layout: &self.environment_layout,
            caustics: &self.caustics,
            lightmaps: &self.lightmaps,
            environment,
            probes: &probe_views,
            planar,
            probe_fallback: &self.probe_fallback_view,
            planar_fallback: &self.planar_fallback_view,
            level: self.quality,
            lighting_level: self.lighting_quality,
        };
        let partial = reuse_draws && !geometry.matches(&self.dynamic);
        let (admitted, buffers) = geometry.finish();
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
        if let Some(lighting) = self.dynamic_lighting.as_ref() {
            self.characters
                .refresh_lighting_with_visibility_and_revision(
                    lighting,
                    self.dynamic_field.as_deref(),
                    self.dynamic_transport.as_deref(),
                    self.dynamic_transport
                        .as_ref()
                        .filter(|_| self.dynamic_visibility_error.is_none())
                        .map(|_| &self.dynamic_visibility),
                    self.entity_lighting_revision,
                );
        }
        self.static_visibility
            .posed
            .update(&self.device, &self.queue, &self.characters);
        let generation = self.characters.runtime_generation();
        cpu_trace_finish("character_lighting", lighting_started);
        if generation != self.character_runtime_generation {
            self.character_runtime_generation = generation;
            self.upload_characters_gpu();
        }
        let environment = self.entity_environment();
        let upload_started = cpu_trace_start(self.animation_seconds);
        if let Some(characters) = self.world_characters.as_mut() {
            let _sync_status = characters.sync_with_blacklight(
                &self.queue,
                &self.characters,
                &environment,
                self.dynamic_transport.as_deref().map(|scene| {
                    crate::engine::lighting::ultraviolet::BlacklightVisibility {
                        sources: &self.blacklights,
                        scene,
                        dynamic: self
                            .dynamic_visibility_error
                            .is_none()
                            .then_some(&self.dynamic_visibility),
                    }
                }),
                &self.static_visibility.posed,
            );
        }
        cpu_trace_finish("character_skin_upload", upload_started);
    }

    /// Spawns an animatable runtime actor through the character path.
    ///
    /// The actor resolves its model exactly like [`Self::spawn_runtime_model`]
    /// (a catalogue registry id or a direct model path), is lit by the
    /// installed level's baked lighting and irradiance field, and animates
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
        if self.check_device_lost() {
            return Err("the GPU device is lost; no runtime character was spawned".to_string());
        }
        let path = self
            .prop_catalog
            .get(model)
            .model
            .filter(|path| !path.is_empty());
        let asset = self.prop_assets.resolve(path.as_deref().unwrap_or(model))?;
        let sources = Self::model_texture_sources(&asset.model, self.quality, &mut self.textures);
        self.prepare_runtime_sources(&sources)?;
        let Some(level) = self.installed_level.as_ref() else {
            return Err("no level is installed; a runtime character has no placement".to_string());
        };
        let Some(lighting) = self.dynamic_lighting.as_ref() else {
            return Err(
                "the installed level has no baked lighting; the runtime character cannot be lit"
                    .to_string(),
            );
        };
        // CharacterScene resolves the catalog ID once. Retain that ID here so
        // runtime Black presets keep their tint as well as the shared model.
        self.characters.spawn_runtime_character(
            level,
            &self.prop_catalog,
            &mut self.prop_assets,
            lighting,
            self.dynamic_field.as_deref(),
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
                self.quality,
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

    /// Uploads the current neutral character scene's GPU resources.
    ///
    /// Called from `install_level` after the probe bake (and after the neutral
    /// scene was rebuilt), and again after a reflection-only change: a
    /// character's group-3 environment samples the probe cubemaps, so it must
    /// not be bound while those are being captured.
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
        let environment = self.entity_environment();
        let mut ctx = CharacterUploadContext {
            real_self_shadows: self.real_character_self_shadows,
            device: &self.device,
            queue: &self.queue,
            cache: &mut self.textures,
            material_layout: &self.material_layout,
            environment_layout: &self.environment_layout,
            caustics: &self.caustics,
            lightmaps: &self.lightmaps,
            environment,
            probes: &probe_views,
            planar,
            probe_fallback: &self.probe_fallback_view,
            planar_fallback: &self.planar_fallback_view,
            level: self.quality,
            lighting_level: self.lighting_quality,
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
    pub const fn graphics_transition_status(&self) -> GraphicsTransition {
        if self.prepared_install.is_some() {
            GraphicsTransition::Preparing("level resources")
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
    /// quality, lightmaps and reflections return to what is resident, and the
    /// live quality gate follows them. The engine's own request (the player's
    /// selection) is untouched and is re-scheduled from there.
    ///
    /// Filtering and bloom are zero-resource frame gates the game loop applies
    /// directly from the settings, so they keep their live values rather than
    /// being reverted here.
    pub fn abort_resource_request(&mut self) {
        self.prepared_install = None;
        self.graphics_requested = self.graphics_applied;
        self.graphics_requested.filtering = self.filtering;
        self.graphics_requested.bloom = self.bloom_requested;
        self.graphics_requested.anti_aliasing = self.anti_aliasing_requested;
        self.quality = self.graphics_applied.quality;
        self.lighting_quality = self.graphics_applied.lighting_quality;
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-aborted");
    }

    /// Applies a Reflections setting to the GPU targets and the frame gates.
    ///
    /// Probe cubemaps are created at the setting's face size (or retired for
    /// Off), the planar target is dropped when the setting stops allowing it,
    /// and the frame gates follow. Creating a cubemap does not bake it; the
    /// caller's install or resource preparation bakes.
    fn apply_reflection_targets(&mut self, quality: ReflectionQuality) {
        self.reflections.set_quality(quality);
        self.reflections_enabled = quality.draws_probes();
        if !quality.draws_probes() {
            self.active_plane = None;
            self.active_probe = 0;
        }
        if !self.reflection_targets_match(quality) {
            self.retire_planar();
            self.reflection_targets = ReflectionTargets::for_quality(
                &self.device,
                quality,
                &self.reflections.routing.probe_points,
            );
        }
        if !quality.draws_planar() {
            self.retire_planar();
        }
    }

    /// True when the resident probe cubemaps already match `quality` and the
    /// routing's probe points, so a re-apply does not recreate them.
    ///
    /// The float comparison is exact on purpose: both sides are derived from
    /// the same `probe_bake_position` input by the same code, so a mismatch is
    /// a real change (another level's routing), never rounding noise.
    #[expect(
        clippy::float_cmp,
        reason = "identical inputs re-derive identical bits"
    )] // identical inputs re-derive identical bits
    fn reflection_targets_match(&self, quality: ReflectionQuality) -> bool {
        let face_size = probe_face_size(quality);
        let wanted = if face_size.is_some() {
            self.reflections
                .routing
                .probe_points
                .len()
                .min(crate::engine::render::common::view::MAX_REFLECTION_PROBES)
        } else {
            0
        };
        self.reflection_targets.probes().len() == wanted
            && self
                .reflection_targets
                .probes()
                .iter()
                .zip(self.reflections.routing.probe_points.iter())
                .all(|(probe, point)| {
                    Some(probe.face_size) == face_size
                        && probe.position == probe_bake_position(*point)
                })
    }

    /// Identifies the resident level and its resource configuration.
    pub fn installed_identity(&self) -> (Option<&str>, QualityLevel, LightmapQuality) {
        (
            self.level_id.as_deref(),
            self.installed_quality,
            self.installed_lightmaps,
        )
    }

    /// Applies frame gates immediately when no resident resource changes are owed.
    pub fn apply_frame_graphics(&mut self) -> bool {
        if self.prepared_install.is_some()
            || self
                .graphics_applied
                .delta_from(self.graphics_requested)
                .needs_gpu_work()
        {
            return false;
        }
        self.graphics_applied = self.graphics_requested;
        true
    }

    pub(crate) fn check_prepared_atlas(&self, build: &LevelBuild) -> Result<(), String> {
        LightmapAtlas::validate_device_limits(&self.device, build.lightmaps.as_deref())
    }

    /// Admission covers both live worlds while uploads are staged. Drawable
    /// attachments and the serialized transfer window are shared, not per-world.
    pub fn admit_prepared(
        &mut self,
        loaded: &LoadedLevel,
        build: &Arc<LevelBuild>,
        assets: &crate::engine::props::PropAssets,
        world_bytes: usize,
        decal_bytes: u64,
    ) -> Result<(), crate::engine::resources::MapAdmissionError> {
        let mut plan = Self::map_gpu_plan(
            loaded,
            build,
            assets,
            world_bytes,
            self.graphics_requested.quality,
            self.device.limits().max_texture_dimension_2d,
        );
        plan.geometry = plan.geometry.saturating_add(decal_bytes);
        let attachments = self.transition_attachment_bytes(self.graphics_requested.quality);
        let next = plan.peak(attachments);
        let old = self.resident_world_charge();
        let limit = crate::engine::resources::gpu_budget();
        let total = old.saturating_add(next);
        let cached = self.textures.retained_texel_bytes();
        if total.saturating_add(cached) > limit {
            // Release cache ownership only. Draws still hold their textures,
            // and submitted work retains its native dependencies.
            self.textures.release_profile_textures();
        }
        logging::info(format!(
            "[map-budget-plan] geometry={} atlas={} surfaces={} fixtures={} models={} world_reserve={} drawable={} staged_copy={} early_transfer_peak={} source_model_rgba={} total={total}",
            plan.geometry,
            plan.atlas,
            plan.surfaces,
            plan.fixtures,
            plan.models,
            MAP_GPU_WORLD_RESERVE,
            attachments,
            plan.transfer,
            plan.early_transfer_peak,
            assets.stats().texture_bytes,
        ));
        if total > limit {
            return Err(crate::engine::resources::MapAdmissionError {
                displayed: old,
                incoming: next,
                budget: limit,
            });
        }
        logging::info(format!(
            "[map-budget] gpu_displayed={old} gpu_incoming={next} gpu_cache={} gpu_limit={limit} cpu_process={:?} cpu_limit={}",
            self.textures.retained_texel_bytes(),
            crate::engine::resources::process_memory_bytes(),
            crate::engine::resources::cpu_budget()
        ));
        Ok(())
    }

    fn map_gpu_geometry(build: &LevelBuild, world_bytes: usize) -> (usize, u64) {
        let mesh_bytes = |mesh: &crate::engine::render::LevelMesh| {
            // Reactive architecture can expand its visibility grid; reserve
            // four source vertex payloads while props use exact prepared counts.
            mesh.vertex_count
                .saturating_mul(
                    usize::try_from(super::world::WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX),
                )
                .saturating_mul(4)
                .saturating_add(mesh.index_count.saturating_mul(8))
        };
        let prop_bytes = |batches: &[crate::engine::render::PropMeshBatch]| {
            batches.iter().fold(0_usize, |bytes, batch| {
                bytes
                    .saturating_add(batch.vertices.len().saturating_mul(
                        usize::try_from(super::world::WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX),
                    ))
                    .saturating_add(batch.indices.len().saturating_mul(2))
            })
        };
        let mut geometry = world_bytes.saturating_add(prop_bytes(&build.batches));
        if let Some(state) = &build.static_light_off {
            geometry = geometry
                .saturating_add(mesh_bytes(&state.mesh))
                .saturating_add(prop_bytes(&state.batches));
        }
        // An alternate light-state bank can still stage geometry after the
        // primary textures. Reserve one packed world chunk for that phase.
        let alternate_copy = build.static_light_off.as_ref().map_or(0, |state| {
            u64::try_from(mesh_bytes(&state.mesh))
                .unwrap_or(u64::MAX)
                .min(65_536 * super::world::WORLD_VERTEX_STRIDE)
        });
        (geometry, alternate_copy)
    }

    fn map_gpu_plan(
        loaded: &LoadedLevel,
        build: &LevelBuild,
        assets: &crate::engine::props::PropAssets,
        world_bytes: usize,
        quality: QualityLevel,
        device_max_edge: u32,
    ) -> MapGpuPlan {
        use super::texture::{TextureKey, TextureSemantic, TextureWrap};
        use crate::engine::materials::{RawImage, TextureOrigin};
        let (geometry, alternate_copy) = Self::map_gpu_geometry(build, world_bytes);
        let atlas_stats = super::lightmap::upload_stats(build.lightmaps.as_deref());
        let atlas_payload = atlas_stats.resident_bytes.saturating_add(
            usize::try_from(super::lightmap::PAIR_LOOKUP_BYTES).unwrap_or(usize::MAX),
        );
        let charge = |image: &RawImage, class| {
            let edge = super::texture::texture_edge(image, quality, class, device_max_edge);
            super::texture::ultra_chain_bytes(image, edge)
        };
        let table = &loaded.materials;
        let semantic_counts = surface_texture_uses(table, build);
        // Cache identity includes both the full GPU key and the pack lifetime.
        let mut images = super::texture::PlannedImages::new();
        let mut add = |key: TextureKey, origin, image: &RawImage| {
            let class = key.class;
            match images.entry((key, origin == TextureOrigin::Pack)) {
                std::collections::hash_map::Entry::Occupied(_) => 0,
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let bytes = charge(image, class);
                    let _new = slot.insert(bytes);
                    bytes
                }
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
            ));
        }

        let (models, model_keys) =
            Self::charge_plan_models(loaded, build, assets, quality, &mut add);
        let pair_copy = u64::from(atlas_stats.page_edge).pow(2).saturating_mul(16);
        let atlas = u64::try_from(atlas_payload).unwrap_or(u64::MAX);
        let early_world = u64::try_from(world_bytes).unwrap_or(u64::MAX);
        // Atlas and primary geometry are staged before the first incoming
        // texture. Only one write unit owns staging at a time.
        let early_transfer_peak = MAP_GPU_WORLD_RESERVE
            .saturating_add(atlas)
            .saturating_add(pair_copy.max(early_world.saturating_mul(2)));
        MapGpuPlan {
            geometry: u64::try_from(geometry).unwrap_or(u64::MAX),
            atlas,
            surfaces,
            fixtures,
            models,
            early_transfer_peak,
            transfer: super::texture::PREPARED_COPY_BYTES
                .saturating_mul(2)
                .max(alternate_copy),
            images,
            model_keys,
        }
    }

    fn charge_plan_models(
        loaded: &LoadedLevel,
        build: &LevelBuild,
        assets: &crate::engine::props::PropAssets,
        quality: QualityLevel,
        add: &mut impl FnMut(
            super::texture::TextureKey,
            crate::engine::materials::TextureOrigin,
            &crate::engine::materials::RawImage,
        ) -> u64,
    ) -> (u64, ModelImageKeys) {
        use super::texture::{TextureKey, TextureSemantic, TextureWrap};
        use crate::engine::materials::{RawImage, TextureOrigin};
        let mut models = 0_u64;
        let mut source_keys = std::collections::HashMap::new();
        let mut add_model = |image: &Arc<RawImage>, semantic, class| {
            let logical = source_keys.entry(Arc::as_ptr(image)).or_insert_with(|| {
                (
                    Arc::downgrade(image),
                    super::texture::model_image_key(image),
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
        for batch in build.batches.iter().chain(
            build
                .static_light_off
                .iter()
                .flat_map(|state| state.batches.iter()),
        ) {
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
        for definition in &loaded.level.doors {
            if let Some(door) = crate::engine::render::common::doors::build_door_models(
                definition,
                &loaded.materials,
                loaded.level.door_frame(definition),
            ) {
                for image in &door.textures {
                    add_model(image, TextureSemantic::BaseColorDisplay, TextureClass::Prop);
                }
            }
        }
        (models, source_keys.into_values().collect())
    }

    pub fn install_prepared(
        &mut self,
        loaded: &LoadedLevel,
        build: Arc<LevelBuild>,
        assets: crate::engine::props::PropAssets,
        characters: CharacterScene,
        preserve_playback: bool,
    ) {
        if self.check_device_lost() {
            return;
        }
        self.cancel_prepared_install();
        self.cancel_runtime_dynamic();
        let mut textures = self.textures.clone();
        textures.finish_install_plan();
        if self.graphics_requested.quality == self.installed_quality {
            textures.begin_level();
        } else {
            textures.release_profile_textures();
        }
        let blacklights = crate::engine::lighting::ultraviolet::BlacklightSet::from_level(
            &loaded.level,
            &build.lighting,
        );
        self.prepared_install = Some(PreparedInstall {
            loaded: loaded.clone(),
            surface_texture_uses: surface_texture_uses(&loaded.materials, &build),
            build,
            assets,
            characters,
            preserve_playback,
            textures,
            graphics: self.graphics_requested,
            materials: MaterialRenderState::from_table(&loaded.materials),
            blacklights,
            uv_transport: None,
            transport_prepared: false,
            atlas: None,
            atlas_cursor: None,
            fixture_sheets: Vec::new(),
            world: None,
            world_upload: None,
            texture_cursor: 0,
            auxiliary_texture_budget: super::texture::AuxiliaryTextureBudget::new(
                self.resident_world_charge()
                    .saturating_add(super::texture::PREPARED_COPY_BYTES),
            ),
            incoming_peak: 0,
            dynamic: None,
            incoming_resident: None,
            texture_job: None,
            texture_ready: std::collections::VecDeque::new(),
            texture_batch_end: 0,
            upload_error: None,
            auxiliary_sources: None,
            retained_character_generation: None,
            commit_images: Vec::new(),
            auxiliary_images: std::collections::HashSet::new(),
            sky_plan: super::sky::SkyPlan::new(
                loaded.catalog.assets(),
                crate::engine::assets::resolve_asset_root().as_deref(),
                &loaded.level,
                self.graphics_requested.quality,
            ),
            sky_cursor: 0,
            uploaded_sky: None,
            item_sheets: None,
            item_image_ids: std::collections::HashSet::new(),
            texture_outcome: super::texture::CacheOutcome::Reused,
            world_textures: None,
            world_materials: None,
            props: None,
            prop_cursor: 0,
            phase: UploadPhase::Transport,
            probes: crate::engine::package::world::ProbeCaptures::default(),
            precompiled_probes: false,
            prepared_caustics: None,
            uploaded_caustics: None,
            uploaded_decals: None,
            decal_upload: None,
            static_decal_upload: None,
            static_upload: None,
            static_geometry: None,
            uploaded_static_bank: None,
        });
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-started");
    }

    pub(in crate::engine::render) fn set_prepared_geometry(
        &mut self,
        geometry: super::world::WorldUpload,
        alternate: Option<super::world::WorldUpload>,
        decals: super::decals::DecalUpload,
        alternate_decals: Option<super::decals::DecalUpload>,
    ) {
        let quality = self.graphics_requested.quality;
        let attachments = self.transition_attachment_bytes(quality);
        let resident = self.resident_world_charge();
        if let Some(pending) = &mut self.prepared_install {
            let mut plan = Self::map_gpu_plan(
                &pending.loaded,
                &pending.build,
                &pending.assets,
                geometry.geometry_bytes(),
                pending.graphics.quality,
                self.device.limits().max_texture_dimension_2d,
            );
            plan.geometry = plan
                .geometry
                .saturating_add(decals.geometry_bytes())
                .saturating_add(
                    alternate_decals
                        .as_ref()
                        .map_or(0, super::decals::DecalUpload::geometry_bytes),
                );
            pending.incoming_peak = plan.peak(0);
            pending.incoming_resident = Some(plan.resident());
            pending.textures.begin_install_plan(plan.images);
            pending.textures.remember_plan_keys(plan.model_keys);
            pending.auxiliary_texture_budget.base = resident
                .saturating_add(pending.incoming_peak)
                .saturating_add(attachments);
            pending.decal_upload = Some(decals);
            pending.static_decal_upload = alternate_decals;
            pending.world_upload = Some(geometry);
            pending.static_geometry = alternate;
        }
    }

    pub fn set_prepared_transport(
        &mut self,
        transport: Option<Arc<crate::engine::lighting::transport::TransportScene>>,
    ) {
        if let Some(pending) = &mut self.prepared_install {
            pending.uv_transport = transport;
            pending.transport_prepared = true;
        }
    }

    pub fn stage_item_sheets(&mut self) {
        if let Some(pending) = self.prepared_install.as_mut() {
            pending.item_sheets = Some(Vec::new());
        }
    }

    pub fn set_prepared_caustics(&mut self, prepared: Option<super::caustics::PreparedCaustics>) {
        if let Some(pending) = &mut self.prepared_install {
            pending.prepared_caustics = prepared;
        }
    }

    pub fn cancel_prepared_install(&mut self) {
        if let Some(pending) = self.prepared_install.take() {
            self.retire_prepared_dynamic(&pending);
            #[cfg(feature = "visual-diagnostics")]
            self.trace_gpu_resources("install-cancelled");
        }
    }

    fn retire_prepared_dynamic(&mut self, pending: &PreparedInstall) {
        if let Some(dynamic) = &pending.dynamic {
            self.retire_dynamic_bytes(dynamic.geometry.allocated_bytes());
        }
    }

    /// Installs a world whose reflection probes were captured by the compiler.
    ///
    /// The player path: probes are uploaded from the package and never baked.
    /// The install otherwise behaves exactly like [`Self::install_prepared`],
    /// so a level change keeps the same staging, supersession and cache rules.
    pub fn install_prepared_precompiled(
        &mut self,
        loaded: &LoadedLevel,
        build: Arc<LevelBuild>,
        assets: crate::engine::props::PropAssets,
        characters: CharacterScene,
        preserve_playback: bool,
        probes: crate::engine::package::world::ProbeCaptures,
    ) {
        self.install_prepared(loaded, build, assets, characters, preserve_playback);
        if let Some(pending) = self.prepared_install.as_mut() {
            pending.probes = probes;
            pending.precompiled_probes = true;
        }
    }

    /// Spend a short CPU slice on ready upload work before presenting again.
    /// Every unit uses the serialized GPU transfer window; pending mip workers
    /// and fences yield immediately, and commit waits for all queued writes.
    pub fn advance_prepared_install(&mut self) -> Result<bool, String> {
        let started = std::time::Instant::now();
        for _ in 0..32_u8 {
            match self.advance_prepared_unit()? {
                UploadStep::Waiting => return Ok(false),
                UploadStep::Committed => return Ok(true),
                UploadStep::Advanced => {}
            }
            if started.elapsed() >= std::time::Duration::from_millis(4)
                || self.prepared_install.as_ref().is_some_and(|pending| {
                    pending.texture_job.is_some() && pending.texture_ready.is_empty()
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
        self.track_upload(false);
    }

    fn track_upload(&mut self, stripe: bool) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let complete = Arc::new(AtomicBool::new(false));
        let completed = Arc::clone(&complete);
        if !stripe && self.queue.submit([]).is_none() {
            self.mark_fatal("Cannot submit the GPU retirement fence".into());
            return;
        }
        self.queue
            .on_submitted_work_done(move || completed.store(true, Ordering::Release));
        self.upload_complete = Some(complete);
        self.striped_submissions = if stripe {
            self.striped_submissions.saturating_add(1)
        } else {
            0
        };
    }

    fn upload_window_available(&mut self) -> Result<bool, String> {
        let Some(complete) = self.upload_complete.as_ref() else {
            return Ok(true);
        };
        poll_offline_capture(&self.device, wgpu::wgt::PollType::Poll)
            .map_err(|error| format!("Cannot complete prepared uploads: {error}"))?;
        if complete.load(std::sync::atomic::Ordering::Acquire) {
            self.upload_complete = None;
            self.retiring_frozen_bytes = 0;
            self.retiring_planar_bytes = 0;
            self.retiring_dynamic_bytes = 0;
            self.retiring_runtime_dynamic_copy = false;
            self.tool_geometry_transfer_bytes = 0;
            self.striped_submissions = 0;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn advance_prepared_unit(&mut self) -> Result<UploadStep, String> {
        self.check_upload_device()?;
        let Some(mut pending) = self.prepared_install.take() else {
            return Ok(UploadStep::Waiting);
        };
        let offline = self.surface.is_none();
        let available = match self.upload_window_available() {
            Ok(ready) => ready,
            Err(error) => {
                if offline {
                    self.check_upload_device()?;
                }
                self.mark_fatal(error.clone());
                return Err(error);
            }
        };
        // Polling outstanding submissions can deliver the device-loss callback.
        self.check_upload_device()?;
        let next_is_strip = match pending.phase {
            UploadPhase::Textures | UploadPhase::Auxiliary => !pending.texture_ready.is_empty(),
            UploadPhase::Props => pending
                .props
                .as_ref()
                .is_some_and(PropUpload::has_prepared_strip),
            UploadPhase::StaticProps => pending
                .static_upload
                .as_ref()
                .and_then(|bank| bank.props.as_ref())
                .is_some_and(PropUpload::has_prepared_strip),
            UploadPhase::Decals => pending
                .decal_upload
                .as_ref()
                .is_some_and(super::decals::DecalUpload::has_prepared_strip),
            UploadPhase::StaticDecals => pending
                .static_decal_upload
                .as_ref()
                .is_some_and(super::decals::DecalUpload::has_prepared_strip),
            UploadPhase::Transport
            | UploadPhase::Atlas
            | UploadPhase::World
            | UploadPhase::Materials
            | UploadPhase::StaticWorld
            | UploadPhase::StaticTextures
            | UploadPhase::StaticMaterials
            | UploadPhase::Caustics
            | UploadPhase::Dynamic
            | UploadPhase::Commit => false,
        };
        if !(available || self.striped_submissions == 1 && next_is_strip) {
            self.prepared_install = Some(pending);
            return Ok(UploadStep::Waiting);
        }
        if matches!(pending.phase, UploadPhase::Commit) {
            if let Err(error) = self.verify_prepared_install(&pending) {
                self.retire_prepared_dynamic(&pending);
                return Err(error);
            }
            if offline {
                let device = self.device.clone();
                let device_lost = Arc::clone(&self.device_lost);
                with_probe_capture_errors(&device, &device_lost, || {
                    self.commit_prepared_install(pending)
                })?;
                self.check_upload_device()?;
            } else {
                self.commit_prepared_install(pending)?;
            }
            self.fence_upload();
            return Ok(UploadStep::Committed);
        }
        if let Err(error) = self.upload_ready_unit(&mut pending) {
            self.retire_prepared_dynamic(&pending);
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
                    || (pending.texture_job.is_none()
                        && pending.texture_cursor >= pending.loaded.materials.textures().len())
            }
            UploadPhase::Auxiliary => !pending.texture_ready.is_empty(),
            UploadPhase::Atlas
            | UploadPhase::World
            | UploadPhase::Materials
            | UploadPhase::Props
            | UploadPhase::StaticWorld
            | UploadPhase::StaticTextures
            | UploadPhase::StaticMaterials
            | UploadPhase::StaticProps
            | UploadPhase::StaticDecals
            | UploadPhase::Caustics
            | UploadPhase::Decals
            | UploadPhase::Dynamic
            | UploadPhase::Commit => true,
        };
        let upload_started =
            std::env::var_os("PLACES_LOAD_TRACE").map(|_| std::time::Instant::now());
        let phase = pending.phase;
        // The pinned native wgpu implementation pops thread-local scopes
        // immediately. Finish them before presenting or entering another
        // upload unit, including the queue submit for the atlas writes.
        let upload_errors = uploaded.then(|| {
            (
                self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
                self.device.push_error_scope(wgpu::ErrorFilter::Validation),
            )
        });
        pending.texture_outcome = super::texture::CacheOutcome::Reused;
        self.upload_prepared_step(pending);
        if matches!(phase, UploadPhase::Props) {
            uploaded = pending
                .props
                .as_mut()
                .is_some_and(PropUpload::take_upload_work);
        } else if matches!(phase, UploadPhase::StaticProps) {
            uploaded = pending
                .static_upload
                .as_mut()
                .and_then(|bank| bank.props.as_mut())
                .is_some_and(PropUpload::take_upload_work);
        }
        if matches!(phase, UploadPhase::Decals) {
            uploaded = pending
                .decal_upload
                .as_ref()
                .is_some_and(super::decals::DecalUpload::wrote_upload);
        } else if matches!(phase, UploadPhase::StaticDecals) {
            uploaded = pending
                .static_decal_upload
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
        uploaded |= matches!(pending.phase, UploadPhase::Dynamic | UploadPhase::Commit)
            || phase.completes_bank(pending.phase);
        if let Some(started) = upload_started {
            logging::info(format!(
                "[loading-upload] phase={phase:?} ms={:.3}",
                started.elapsed().as_secs_f64() * 1_000.0_f64
            ));
        }
        let stripe = pending.textures.take_strip_submission();
        if stripe || uploaded || pending.upload_error.is_some() {
            self.track_upload(stripe);
        }
        if let Some((out_of_memory, validation)) = upload_errors {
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
                pending.prepare_transport();
                match self.plan_prepared_dynamic(pending) {
                    Ok(geometry) => pending.dynamic = Some(geometry),
                    Err(error) => pending.upload_error = Some(error),
                }
                pending.phase = UploadPhase::Atlas;
            }
            UploadPhase::Atlas => {
                self.upload_atlas_step(pending);
            }
            UploadPhase::World => self.upload_world_step(pending),
            UploadPhase::Textures => self.upload_texture_step(pending),
            UploadPhase::Materials => {
                let animations =
                    Self::resolve_animations(&pending.loaded.level, &pending.loaded.materials);
                let reflections: Vec<_> = pending
                    .loaded
                    .materials
                    .entries()
                    .iter()
                    .map(|entry| entry.reflection)
                    .collect();
                let routing =
                    routing_from_mesh(&pending.build.mesh, &reflections, reflections.len());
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
                            level: pending.graphics.quality,
                            lighting: pending.graphics.lighting_quality,
                            animations: &animations.materials,
                            fixture_animations: &animations.fixtures,
                            routing: &routing,
                        },
                    ));
                }
                pending.props = Some(PropUpload::new(
                    pending.characters.claimed_models(),
                    pending.graphics.quality,
                    pending.graphics.lighting_quality,
                    &pending.build.batches,
                ));
                pending.phase = UploadPhase::Auxiliary;
            }
            UploadPhase::Auxiliary => self.upload_auxiliary_step(pending),
            UploadPhase::Props => {
                self.upload_prop_step(pending);
            }
            UploadPhase::StaticWorld => self.upload_static_world_step(pending),
            UploadPhase::StaticTextures => self.upload_static_textures_step(pending),
            UploadPhase::StaticMaterials => self.upload_static_materials_step(pending),
            UploadPhase::StaticProps => self.upload_static_props_step(pending),
            UploadPhase::StaticDecals => self.upload_static_decals_step(pending),
            UploadPhase::Caustics => {
                pending.uploaded_caustics = Some(super::caustics::Caustics::upload_prepared(
                    &self.device,
                    &self.queue,
                    &mut pending.textures,
                    &pending.loaded.level,
                    &pending.build.lighting,
                    pending.graphics.quality,
                    pending.prepared_caustics.take(),
                ));
                pending.phase = UploadPhase::Decals;
            }
            UploadPhase::Decals => self.upload_decal_step(pending),
            UploadPhase::Dynamic => {
                if let Some(dynamic) = pending.dynamic.as_mut() {
                    match dynamic.geometry.advance(&self.device, &self.queue) {
                        Err(error) => pending.upload_error = Some(error.to_string()),
                        Ok(_) if dynamic.geometry.ready() => pending.phase = UploadPhase::Commit,
                        Ok(_) => {}
                    }
                }
            }
            UploadPhase::Commit => {}
        }
    }

    fn upload_world_step(&self, pending: &mut PreparedInstall) {
        if pending.world_upload.is_none() {
            pending.world_upload = Some(super::world::WorldUpload::new(
                &pending.build.mesh,
                &pending.materials,
                self.editor_ui,
            ));
            return;
        }
        let visibility = pending.uv_transport.as_deref().map(|scene| {
            crate::engine::lighting::ultraviolet::BlacklightVisibility {
                sources: &pending.blacklights,
                scene,
                dynamic: None,
            }
        });
        if pending.world_upload.as_mut().is_some_and(|upload| {
            upload.advance(
                &self.device,
                &self.queue,
                visibility,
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

    fn advance_texture_job(&self, pending: &mut PreparedInstall) -> bool {
        if let Some(mut image) = pending.texture_ready.pop_front() {
            if (image.key().class == TextureClass::Sky
                || pending.auxiliary_images.contains(image.key()))
                && let Err(error) = pending.auxiliary_texture_budget.check(&image)
            {
                pending.upload_error = Some(error);
                return true;
            }
            if image.key().class == TextureClass::Sky
                || pending.auxiliary_images.contains(image.key())
            {
                pending.textures.allow_auxiliary(
                    image.key(),
                    image.origin(),
                    image.resident_bytes(),
                );
            }
            let hold_key = (matches!(pending.phase, UploadPhase::Auxiliary)
                && pending.item_sheets.is_some()
                && image
                    .model_source_address()
                    .is_some_and(|address| pending.item_image_ids.contains(&address)))
            .then(|| image.key().clone());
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
            if let Some(holds) = pending.item_sheets.as_mut()
                && let Some(texture) = hold_key
                    .as_ref()
                    .and_then(|key| pending.textures.prepared_texture(key))
            {
                holds.push(texture);
            }
            if pending.texture_ready.is_empty() && matches!(pending.phase, UploadPhase::Textures) {
                pending.texture_cursor = pending.texture_batch_end;
            }
            return true;
        }
        if let Some(job) = &pending.texture_job {
            match job.poll() {
                Ok(Some(images)) => {
                    pending.texture_ready = images.into();
                    pending.texture_job = None;
                }
                Ok(None) => {}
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
        let table = &pending.loaded.materials;
        let batch: usize = if pending.graphics.quality == QualityLevel::Ultra {
            1
        } else {
            4
        };
        let end = pending
            .texture_cursor
            .saturating_add(batch)
            .min(table.textures().len());
        if let Some(sources) = table
            .textures()
            .get(pending.texture_cursor..end)
            .filter(|sources| !sources.is_empty())
        {
            let mut requests = Vec::with_capacity(batch.saturating_mul(2));
            for (offset, texture) in sources.iter().enumerate() {
                let slot = pending.texture_cursor.saturating_add(offset);
                let (color, data) = pending
                    .surface_texture_uses
                    .get(slot)
                    .copied()
                    .unwrap_or_default();
                for (used, semantic) in [
                    (color, super::texture::TextureSemantic::BaseColorDisplay),
                    (data, super::texture::TextureSemantic::DataLinear),
                ] {
                    if used {
                        requests.push(super::texture::TextureSource {
                            key: super::texture::TextureKey::new(
                                texture,
                                semantic,
                                pending.graphics.quality,
                            ),
                            image: Arc::clone(&texture.image),
                            origin: texture.origin,
                        });
                    }
                }
            }
            requests.retain(|request| {
                !pending
                    .textures
                    .upload_is_cached(&request.key, request.origin)
            });
            if requests.is_empty() {
                pending.texture_cursor = end;
                return;
            }
            match super::texture::TextureJob::start(
                requests,
                self.device.limits().max_texture_dimension_2d,
            ) {
                Ok(Some(job)) => {
                    pending.texture_job = Some(job);
                    pending.texture_batch_end = end;
                }
                Ok(None) => {}
                Err(error) => pending.upload_error = Some(error),
            }
            return;
        }
        self.upload_fixture_texture_step(pending);
    }

    fn upload_fixture_texture_step(&self, pending: &mut PreparedInstall) {
        let sheet_cursor = pending
            .texture_cursor
            .saturating_sub(pending.loaded.materials.textures().len());
        if let Some(sheet) = pending.loaded.light_sheets.get(sheet_cursor) {
            let key = super::texture::TextureKey {
                logical: sheet.key.clone(),
                semantic: super::texture::TextureSemantic::BaseColorDisplay,
                class: TextureClass::FixtureFace,
                level: pending.graphics.quality,
                wrap: super::texture::TextureWrap::Clamp,
            };
            if pending.textures.upload_is_cached(&key, sheet.origin) {
                pending.texture_cursor = pending.texture_cursor.saturating_add(1);
            } else {
                let request = super::texture::TextureSource {
                    key,
                    image: Arc::clone(&sheet.image),
                    origin: sheet.origin,
                };
                match super::texture::TextureJob::start(
                    vec![request],
                    self.device.limits().max_texture_dimension_2d,
                ) {
                    Ok(Some(job)) => {
                        pending.texture_job = Some(job);
                        pending.texture_batch_end = pending.texture_cursor.saturating_add(1);
                    }
                    Ok(None) => {}
                    Err(error) => pending.upload_error = Some(error),
                }
            }
            return;
        }
        pending.fixture_sheets = Self::fixture_sheets_with_cache(
            &self.device,
            &self.queue,
            &mut pending.textures,
            &pending.loaded,
            pending.graphics.quality,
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
                pending.graphics.quality,
            ));
        }
        pending.phase = UploadPhase::Materials;
    }

    /// Share resident handles only for the exact immutable prepared atlas.
    fn upload_atlas_step(&self, pending: &mut PreparedInstall) {
        if pending.atlas.is_none() {
            let (atlas, upload) = match self.prepare_atlas(&pending.build) {
                Ok(prepared) => prepared,
                Err(error) => {
                    pending.upload_error = Some(error);
                    return;
                }
            };
            pending.atlas = Some(atlas);
            pending.atlas_cursor = upload.then_some(0);
        }
        let copied = match (&pending.atlas, &mut pending.atlas_cursor) {
            (Some(atlas), Some(cursor)) => {
                match atlas.upload_next_page(
                    &self.queue,
                    pending.build.lightmaps.as_deref(),
                    cursor,
                ) {
                    Ok(copied) => copied,
                    Err(error) => {
                        pending.upload_error = Some(error);
                        return;
                    }
                }
            }
            _ => false,
        };
        if !copied {
            pending.phase = UploadPhase::World;
        }
    }

    fn prepare_atlas(&self, build: &LevelBuild) -> Result<(LightmapAtlas, bool), String> {
        if resident_atlas_matches(
            self.lightmaps.is_resident(),
            self.lightmap_cpu.as_ref(),
            build.lightmaps.as_ref(),
        ) {
            logging::info(format!(
                "[lightmaps] reuse resident immutable atlas: {} bytes; no upload",
                self.lightmaps.stats().resident_bytes
            ));
            Ok((self.lightmaps.clone(), false))
        } else {
            LightmapAtlas::begin_upload(&self.device, &self.queue, build.lightmaps.as_deref())
                .map(|atlas| (atlas, true))
        }
    }

    fn upload_prop_step(&self, pending: &mut PreparedInstall) {
        let began = std::time::Instant::now();
        if let Some(props) = pending.props.as_mut() {
            props.begin_step(began);
        }
        while let Some(batch) = pending.build.batches.get(pending.prop_cursor) {
            if let Some(props) = &mut pending.props {
                let result = props.advance_batch_with_blacklight(
                    &self.device,
                    &self.queue,
                    &mut pending.textures,
                    &self.material_layout,
                    batch,
                    pending.uv_transport.as_deref().map(|scene| {
                        crate::engine::lighting::ultraviolet::BlacklightVisibility {
                            sources: &pending.blacklights,
                            scene,
                            dynamic: None,
                        }
                    }),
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
            pending.phase = UploadPhase::StaticWorld;
        }
    }

    fn publish_prepared_graphics(&mut self, build: Arc<LevelBuild>, graphics: GraphicsConfig) {
        self.retained_build = Some(build);
        if !keep_idle_texture_cache() {
            self.textures.release_unreferenced();
        }
        self.installed_lightmaps = graphics.lightmaps;
        self.graphics_applied = graphics;
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("install-committed");
    }

    fn prepare_level_dynamic(&self, pending: &mut PreparedInstall) -> LevelDynamic {
        let level = &pending.loaded.level;
        let mut scene = self.dynamic.replacement();
        scene.enable_water_interactions(!level.water.is_empty());
        let door_sources = Self::prepare_door_sources(level, &pending.loaded.materials);
        let mut door_objects = Vec::new();
        Self::spawn_level_doors(&mut scene, &door_sources, &mut door_objects);
        let mut elevators = crate::engine::render::common::elevators::Draws::default();
        if !level.elevators.is_empty() {
            let fallback = if pending.uv_transport.is_none() {
                crate::engine::render::common::light_transport::build_surface_scene(
                    level,
                    &pending.build.mesh,
                    &pending.build.batches,
                    &pending.loaded.materials,
                )
            } else {
                None
            };
            elevators.prepare(
                &pending.loaded.catalog,
                &mut pending.assets,
                level,
                pending.uv_transport.as_deref().or(fallback.as_deref()),
            );
            let state: Vec<_> = level
                .elevators
                .iter()
                .map(crate::engine::elevator::Elevator::new)
                .collect();
            let _spawned = elevators.sync(&mut scene, &state);
        }
        let mut panels = crate::engine::render::common::electrical_panels::Draws::default();
        let _spawned = panels.sync(
            &mut scene,
            &mut pending.assets,
            &crate::engine::electrical_panel::Panel::resolve(level),
        );
        LevelDynamic {
            scene,
            door_sources,
            door_objects,
            elevators,
            panels,
        }
    }

    fn retains_playback(&self, pending: &PreparedInstall) -> bool {
        pending.preserve_playback
            && self.level_id.as_deref() == Some(pending.loaded.level.id.as_str())
    }

    fn plan_prepared_dynamic(
        &self,
        pending: &mut PreparedInstall,
    ) -> Result<PreparedDynamic, String> {
        let preserve = self.retains_playback(pending);
        let new_level = (!preserve).then(|| self.prepare_level_dynamic(pending));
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
            // The headless compiler can enter without supplying prepared geometry.
            let world = pending.world_upload.get_or_insert_with(|| {
                super::world::WorldUpload::new(
                    &pending.build.mesh,
                    &pending.materials,
                    self.editor_ui,
                )
            });
            let plan = Self::map_gpu_plan(
                &pending.loaded,
                &pending.build,
                &pending.assets,
                world.geometry_bytes(),
                pending.graphics.quality,
                self.device.limits().max_texture_dimension_2d,
            );
            pending.incoming_peak = plan.peak(0);
            pending.incoming_resident = Some(plan.resident());
            pending.auxiliary_texture_budget.base = self
                .resident_world_charge()
                .saturating_add(pending.incoming_peak)
                .saturating_add(self.transition_attachment_bytes(pending.graphics.quality));
        }
        let destination = geometry.destination_bytes();
        let excess = destination.saturating_sub(DYNAMIC_RESERVE);
        // The staged geometry phase shares the existing transfer window. No
        // texture/prop copy can overlap it, and its own batches are <= 2 MiB.
        pending.incoming_peak = pending.incoming_peak.saturating_add(excess);
        pending.auxiliary_texture_budget.base =
            pending.auxiliary_texture_budget.base.saturating_add(excess);
        let total = self
            .resident_world_charge()
            .saturating_add(pending.incoming_peak)
            .saturating_add(self.transition_attachment_bytes(pending.graphics.quality));
        let limit = crate::engine::resources::gpu_budget();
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
        pending.verify_atlas()?;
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
            || pending.world_textures.is_none()
            || pending.world_materials.is_none()
            || pending.props.is_none()
            || pending.atlas.is_none()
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
            Some(prepared_atlas),
            Some(prepared_world),
            Some(prepared_textures),
            Some(prepared_materials),
            Some(prepared_props),
            Some(resident_bytes),
        ) = (
            pending.dynamic.take(),
            pending.atlas.take(),
            pending.world.take(),
            pending.world_textures.take(),
            pending.world_materials.take(),
            pending.props.take(),
            pending.incoming_resident,
        )
        else {
            return Err("Incomplete GPU level preparation; active world preserved".into());
        };
        let inherit_playback = self.inherit_playback(
            &pending.loaded,
            pending.preserve_playback,
            &mut pending.characters,
        );
        let animation_seconds = self.animation_seconds;
        self.map_gpu_charge =
            resident_bytes.saturating_add(pending.auxiliary_texture_budget.resident);
        self.prop_catalog = pending.loaded.catalog.as_ref().clone();
        self.prop_assets = pending.assets;
        self.textures = pending.textures;
        self.textures.begin_runtime();
        let graphics = pending.graphics;
        self.installed_quality = graphics.quality;
        self.quality = graphics.quality;
        self.lighting_quality = graphics.lighting_quality;
        let uploaded = UploadedLevel {
            sky: pending.uploaded_sky,
            fixture_sheets: pending.fixture_sheets,
            world: prepared_world,
            world_textures: prepared_textures,
            world_materials: prepared_materials,
            props: prepared_props.finish(),
            caustics: pending.uploaded_caustics,
            decals: pending.uploaded_decals,
            static_bank: pending.uploaded_static_bank,
        };
        self.blacklights = pending.blacklights;
        self.dynamic_transport = pending.uv_transport;
        self.publishing_world = true;
        let installed_build = self.install_level_prepared(
            &pending.loaded,
            pending.build,
            graphics.reflections,
            inherit_playback,
            prepared_atlas,
            std::time::Instant::now(),
            Some((pending.characters, uploaded)),
            pending.precompiled_probes.then_some(pending.probes),
            pending.prepared_caustics,
            prepared_dynamic,
        );
        if inherit_playback {
            self.animation_seconds = animation_seconds;
        }
        self.publishing_world = false;
        self.release_runtime_item_sheets = false;
        self.runtime_item_sheets = pending.item_sheets.unwrap_or_default();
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
        reflections_quality: ReflectionQuality,
        preserve_level_state: bool,
        atlas: LightmapAtlas,
        started: std::time::Instant,
        prepared: Option<(CharacterScene, UploadedLevel)>,
        precompiled_probes: Option<crate::engine::package::world::ProbeCaptures>,
        prepared_caustics: Option<super::caustics::PreparedCaustics>,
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
        let (characters, uploaded) = prepared.map_or((None, None), |(characters, uploaded)| {
            (Some(characters), Some(uploaded))
        });

        let preuploaded = uploaded.is_some();
        let mut uploaded_caustics = None;
        let mut uploaded_sky = None;
        let mut uploaded_decals = None;
        let mut uploaded_static_bank = None;
        let (
            uploaded_sheets,
            uploaded_world,
            uploaded_textures,
            uploaded_materials,
            uploaded_props,
        ) = uploaded.map_or((None, None, None, None, None), |uploaded_level| {
            uploaded_caustics = uploaded_level.caustics;
            uploaded_sky = uploaded_level.sky;
            uploaded_decals = uploaded_level.decals;
            uploaded_static_bank = uploaded_level.static_bank;
            (
                Some(uploaded_level.fixture_sheets),
                Some(uploaded_level.world),
                Some(uploaded_level.world_textures),
                Some(uploaded_level.world_materials),
                Some(uploaded_level.props),
            )
        });
        // Only a graphics transaction inherits mutable level state. Explicit
        // reloads can replace content while retaining the same authored id.
        let level_changed =
            !preserve_level_state || self.level_id.as_deref() != Some(loaded.level.id.as_str());
        let quality_changed = self.quality != self.installed_quality;
        if quality_changed && !preuploaded {
            self.textures.release_profile_textures();
        } else if level_changed && !preuploaded {
            self.textures.begin_level();
        }
        self.lightmaps = atlas;
        self.lightmaps_resident = self.lightmaps.is_resident();
        let lightmap_stats = build.lightmaps.as_deref().map(|lightmaps| lightmaps.stats);
        let blacklights = crate::engine::lighting::ultraviolet::BlacklightSet::from_level(
            &loaded.level,
            &build.lighting,
        );
        let uv_transport = if preuploaded {
            self.dynamic_transport.clone()
        } else if blacklights.is_empty() {
            None
        } else {
            crate::engine::render::common::light_transport::build_transport_scene(
                &loaded.level,
                &build.mesh,
                &build.batches,
                &loaded.materials,
                &build.lighting,
                &[],
            )
            .map(|(scene, _)| Arc::new(scene))
        };
        let uv_visibility = uv_transport.as_deref().map(|scene| {
            crate::engine::lighting::ultraviolet::BlacklightVisibility {
                sources: &blacklights,
                scene,
                dynamic: None,
            }
        });
        mark("transport");
        let materials = MaterialRenderState::from_table(&loaded.materials);
        let fixture_sheets = uploaded_sheets.unwrap_or_else(|| self.upload_fixture_sheets(loaded));
        let mut world = uploaded_world.unwrap_or_else(|| {
            WgpuWorldGeometry::upload_with_blacklight(
                &self.device,
                &self.queue,
                &build.mesh,
                &materials,
                uv_visibility,
                Some((&loaded.level, &loaded.materials)),
                self.editor_ui,
            )
        });
        let world_textures = uploaded_textures.unwrap_or_else(|| {
            WorldTextures::resolve(
                &mut self.textures,
                &self.device,
                &self.queue,
                world.draws(),
                &materials,
                &loaded.materials,
                &fixture_sheets,
                self.quality,
            )
        });
        let animations = Self::resolve_animations(&loaded.level, &loaded.materials);
        // The level's reflection routing comes from the emitted geometry and
        // the material table.
        let reflections_vec: Vec<crate::engine::materials::MaterialReflection> = loaded
            .materials
            .entries()
            .iter()
            .map(|entry| entry.reflection)
            .collect();
        let routing = routing_from_mesh(&build.mesh, &reflections_vec, reflections_vec.len());
        self.reflections.routing = routing;
        // The reflection sources follow the Reflections setting, never the
        // overall quality level: a lightmap-only rebuild keeps the probe
        // cubemaps it already baked, and Off retires them. This is idempotent,
        // so an install may call it even when the setting itself did not change.
        self.apply_reflection_targets(reflections_quality);
        self.active_plane = None;
        let world_materials = uploaded_materials.unwrap_or_else(|| {
            WorldMaterials::resolve(
                &self.device,
                &self.queue,
                &mut self.textures,
                &self.material_layout,
                WorldMaterialInputs {
                    editor_cutaway: self.editor_ui,
                    draws: world.draws(),
                    materials: &materials,
                    table: &loaded.materials,
                    level: self.quality,
                    lighting: self.lighting_quality,
                    animations: &animations.materials,
                    fixture_animations: &animations.fixtures,
                    routing: &self.reflections.routing,
                },
            )
        });
        mark("world");
        self.log_level_resolution(&world, &world_textures, &world_materials);
        // Claim every placed skinned prop for the character path before the
        // static prop upload: the GPU prop batches of a claimed model are
        // suppressed so the bind pose and the animated pose never draw on top
        // of each other. The neutral batches stay in `build`, so the lightmap
        // bake and its occlusion are untouched.
        self.characters = characters.unwrap_or_else(|| {
            CharacterScene::spawn_characters_with_field(
                &loaded.level,
                &self.prop_catalog,
                &mut self.prop_assets,
                &build.lighting,
                build.probes.as_deref(),
            )
        });
        self.characters
            .set_real_self_shadows(self.real_character_self_shadows);
        let claimed_characters = self.characters.claimed_models().to_vec();
        let world_props = uploaded_props.unwrap_or_else(|| {
            WgpuProps::upload_with_blacklight(
                &self.device,
                &self.queue,
                &mut self.textures,
                &self.material_layout,
                &build.batches,
                &claimed_characters,
                self.quality,
                self.lighting_quality,
                uv_visibility,
            )
        });
        let prop_stats = world_props.stats();
        let world_stats = world.stats();
        let lightmap_upload = self.lightmaps.stats();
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
            lighting_millis: build.timings.lighting_millis,
            props_millis: build.timings.props_millis,
            surfaces_millis: build.timings.surfaces_millis,
            lighting: build.lighting.summary(),
            lightmap_pages: lightmap_stats.map_or(0, |stats| stats.pages),
            lightmap_texels: lightmap_stats.map_or(0, |stats| stats.page_texels),
            lightmap_charts: lightmap_stats.map_or(0, |stats| stats.charts),
            lightmap_chart_texels: lightmap_stats.map_or(0, |stats| stats.texels),
            lightmap_millis: if lightmap_upload.cache_hit {
                0.0
            } else {
                build.lightmap_millis
            },
        };
        self.fixture_sheets = fixture_sheets;
        self.material_animations = animations;
        self.material_animations.bind_receiver_pilot(
            &loaded.level,
            build.probes.as_deref(),
            &build.lighting,
        );
        // Water and weather retain their shared world phase across live settings changes.
        if level_changed {
            self.animation_seconds = 0.0;
        }
        self.blacklights = blacklights;
        self.flashlight_characters.clear();
        self.visibility_materials = Some(loaded.materials.clone());
        self.dynamic_lighting = Some(build.lighting.clone());
        self.entity_lighting_revision = self.entity_lighting_revision.wrapping_add(1);
        self.dynamic_field.clone_from(&build.probes);
        self.dynamic_transport = uv_transport.or_else(|| {
            if preuploaded {
                return None;
            }
            build.probes.as_ref().and_then(|field| {
                let _selected_direct = field.local_direct.as_ref()?;
                crate::engine::render::common::light_transport::build_transport_scene(
                    &loaded.level,
                    &build.mesh,
                    &build.batches,
                    &loaded.materials,
                    &build.lighting,
                    &[],
                )
                .map(|(scene, _)| std::sync::Arc::new(scene))
            })
        });
        if self.dynamic_transport.is_none() {
            self.dynamic_transport =
                crate::engine::render::common::light_transport::build_surface_scene(
                    &loaded.level,
                    &build.mesh,
                    &build.batches,
                    &loaded.materials,
                );
        }
        self.static_visibility_revision = self.static_visibility_revision.wrapping_add(1);
        self.static_visibility = super::lighting_visibility::StaticVisibility::new(
            &self.device,
            self.dynamic_transport.as_deref(),
        );
        self.contact_shadow_count = 0;
        // The GPU side of the previous level's dynamic scene dies with it. The
        // neutral scene is level content too: a graphics rebuild keeps its
        // objects, while a reload starts from the newly installed definition,
        // including when its id matches the previous version.
        if let Some(level) = prepared_dynamic.level.take() {
            self.clear_blood();
            self.contact_floors.clear();
            self.pistol_static_targets =
                crate::engine::render::common::blood::StaticPistolTarget::from_level(
                    &loaded.level,
                    &self.prop_catalog,
                    &mut self.prop_assets,
                );
            self.dynamic = level.scene;
            self.door_sources = level.door_sources;
            self.door_objects = level.door_objects;
            self.elevator_draws = level.elevators;
            self.electrical_panel_draws = level.panels;
            self.dynamic_visibility =
                crate::engine::render::common::dynamic_visibility::DynamicVisibility::new();
            self.dynamic_visibility_error = None;
            // A key spawned against the previous level must never resolve to
            // an object of the new one.
            self.runtime_objects.clear();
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
            self.effects = EffectScene::build(&loaded.level, &loaded.materials);
        }
        mark("dynamic-sources");
        if let Some(old) = self.world_dynamic.take() {
            let bytes = prepared_dynamic.geometry.retiring_bytes(&old);
            drop(old);
            self.retire_dynamic_bytes(bytes);
        }
        let _update_stats = self.refresh_dynamic_lighting(0.0);
        if let Some(lighting) = self.dynamic_lighting.as_ref() {
            self.characters.refresh_lighting_with_visibility(
                lighting,
                self.dynamic_field.as_deref(),
                self.dynamic_transport.as_deref(),
                self.dynamic_transport
                    .as_ref()
                    .filter(|_| self.dynamic_visibility_error.is_none())
                    .map(|_| &self.dynamic_visibility),
            );
        }
        mark("dynamic-lighting");
        // The previous level's (or previous quality's) character GPU state is
        // dropped before the probe bake so the bake cannot draw stale
        // characters; `upload_characters_gpu` rebuilds it after the probes.
        self.world_characters = None;
        // The level's regional fog travels in its semantics: resolve it once
        // per install, before the group-3 bindings are created, so every draw's
        // environment carries the same set. A level with no regions resolves to
        // the global shipped atmosphere and an empty list.
        self.fog = LevelFog::from_level(&loaded.level);
        // The prepared CPU pages and the live lighting field the environment's
        // lightmap selection is derived from, installed before the group-3
        // bindings are created so they carry the level's real page and
        // switchable state.
        self.lightmap_cpu.clone_from(&build.lightmaps);
        // The packaged chain's top level is the shader's roughness bound; a
        // developer install bakes level 0 only and leaves it at zero. Set
        // before the environment bindings are created so the first uniform
        // already carries it.
        self.probe_max_mip = packaged_probe_max_mip(
            precompiled_probes.as_ref(),
            self.reflection_targets
                .probes()
                .first()
                .map(|probe| probe.face_size),
        );
        mark("fog");
        let mut caustics = uploaded_caustics.unwrap_or_else(|| {
            if let Some(cpu) = prepared_caustics {
                super::caustics::Caustics::upload_prepared(
                    &self.device,
                    &self.queue,
                    &mut self.textures,
                    &loaded.level,
                    &build.lighting,
                    self.quality,
                    Some(cpu),
                )
            } else {
                super::caustics::Caustics::upload(
                    &self.device,
                    &self.queue,
                    &mut self.textures,
                    &loaded.level,
                    &build.lighting,
                    self.quality,
                )
            }
        });
        if !level_changed {
            caustics.inherit_runtime_state(&self.caustics, &self.queue);
        }
        self.caustics = caustics;
        self.caustics.update(
            &self.queue,
            self.animation_seconds,
            self.flashlight.is_some(),
        );
        mark("caustics");
        self.environment = Some(self.create_environment());
        self.water_interactions
            .install_surfaces(world.take_water_surfaces());
        self.glass_surfaces = world.take_glass_surfaces();
        self.world = Some(world);
        self.world_props = Some(world_props);
        self.world_textures = Some(world_textures);
        self.world_materials = Some(world_materials);
        // Each switchable fixture's runtime bindings, refreshed with every
        // install. This runs after the world and its materials exist, because
        // the face slot is a property of the uploaded draw set; the light
        // enable state itself lives in `dynamic_lighting`.
        self.prepare_switchable_lights(&loaded.level);
        // The decal pass runs inside the scene body, so its pipeline (and the
        // reflection-format one) must exist before any probe bake.
        mark("bindings");
        self.ensure_probe_scene_pipelines();
        mark("pipelines");
        if let Some(decals) = uploaded_decals {
            self.bind_decal_caustics();
            self.decals = Some(decals);
        } else {
            self.upload_decals(&build.mesh, &loaded.level);
        }
        mark("decals");
        if preuploaded {
            self.static_light_bank = uploaded_static_bank;
        } else {
            self.prepare_static_light_bank(&build, loaded);
        }
        mark("static-bank");
        if preuploaded {
            self.sky = uploaded_sky;
        } else {
            self.upload_sky(&loaded.level);
        }
        // Reflection probes are already captured for a compiled world; a
        // developer-tool install (the offline compiler itself) bakes them here,
        // when the world, its textures, its materials and its decals are all
        // resident.
        mark("sky");
        if let Some(probes) = precompiled_probes {
            self.upload_packaged_probes(&probes);
            self.packaged_probes = Some(probes);
        } else {
            self.packaged_probes = None;
            self.bake_reflection_probes();
        }
        // Characters and dynamic objects upload after the probe bake for the
        // same reason: their group-3 environments sample the probe cubemaps,
        // and binding those while they are being captured is a validation
        // error. A quality rebuild keeps the neutral character scene; the GPU
        // side is re-uploaded against the new level resources.
        mark("probes");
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
        self.installed_quality = self.quality;
        #[cfg(feature = "visual-diagnostics")]
        self.refresh_probe_visualization();
        build
    }

    /// Static uses its compiler-prepared alternate, with shared image caches.
    fn prepare_static_light_bank(&mut self, build: &LevelBuild, loaded: &LoadedLevel) {
        self.static_light_bank = None;
        let Some(state) = &build.static_light_off else {
            return;
        };
        let materials = MaterialRenderState::from_table(&loaded.materials);
        let visibility = self.dynamic_transport.as_deref().map(|scene| {
            crate::engine::lighting::ultraviolet::BlacklightVisibility {
                sources: &self.blacklights,
                scene,
                dynamic: None,
            }
        });
        let world = WgpuWorldGeometry::upload_with_blacklight(
            &self.device,
            &self.queue,
            &state.mesh,
            &materials,
            visibility,
            Some((&loaded.level, &loaded.materials)),
            self.editor_ui,
        );
        let textures = WorldTextures::resolve(
            &mut self.textures,
            &self.device,
            &self.queue,
            world.draws(),
            &materials,
            &loaded.materials,
            &self.fixture_sheets,
            self.quality,
        );
        let animations = Self::resolve_animations(&loaded.level, &loaded.materials);
        let world_materials = WorldMaterials::resolve(
            &self.device,
            &self.queue,
            &mut self.textures,
            &self.material_layout,
            WorldMaterialInputs {
                editor_cutaway: self.editor_ui,
                draws: world.draws(),
                materials: &materials,
                table: &loaded.materials,
                level: self.quality,
                lighting: self.lighting_quality,
                animations: &animations.materials,
                fixture_animations: &animations.fixtures,
                routing: &self.reflections.routing,
            },
        );
        let props = WgpuProps::upload_with_blacklight(
            &self.device,
            &self.queue,
            &mut self.textures,
            &self.material_layout,
            &state.batches,
            self.characters.claimed_models(),
            self.quality,
            self.lighting_quality,
            visibility,
        );
        let vertex_bytes =
            world
                .stats()
                .vertex_bytes
                .saturating_add(props.stats().vertices.saturating_mul(
                    usize::try_from(super::world::WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX),
                ));
        let index_bytes = world.stats().index_bytes.saturating_add(
            props
                .stats()
                .indices
                .saturating_mul(std::mem::size_of::<u16>()),
        );
        let main_decals = self.decals.take();
        self.upload_decals(&state.mesh, &loaded.level);
        let off_decals = self.decals.take();
        self.decals = main_decals;
        logging::info(format!(
            "[static-light-state] prepared {} fixtures; alternate geometry {vertex_bytes} vertex bytes, {index_bytes} index bytes; images shared",
            state.fixtures.len()
        ));
        self.static_light_bank = Some(StaticLightBank {
            fixtures: state.fixtures.clone(),
            off_active: false,
            world: Some(world),
            props: Some(props),
            textures: Some(textures),
            materials: Some(world_materials),
            decals: off_decals,
        });
    }

    fn select_static_light_state(&mut self, toggles: &[(usize, bool)]) {
        let Some(bank) = self.static_light_bank.as_mut() else {
            return;
        };
        let Some((_, enabled)) = toggles
            .iter()
            .find(|(fixture, _)| bank.fixtures.contains(fixture))
        else {
            return;
        };
        if bank.off_active != *enabled {
            return;
        }
        std::mem::swap(&mut self.world, &mut bank.world);
        std::mem::swap(&mut self.world_props, &mut bank.props);
        std::mem::swap(&mut self.world_textures, &mut bank.textures);
        std::mem::swap(&mut self.world_materials, &mut bank.materials);
        std::mem::swap(&mut self.decals, &mut bank.decals);
        bank.off_active = !enabled;
        logging::info(format!(
            "[static-light-state] circuit {}",
            if *enabled { "on" } else { "off" }
        ));
        // Draw topology can merge differently in each prepared state. Resolve
        // fixture face slots against the selected bank, then replay all states.
        if let Some(level) = self.installed_level.take() {
            self.prepare_switchable_lights(&level);
            self.installed_level = Some(level);
        }
        if let (Some(lighting), Some(materials)) =
            (&self.dynamic_lighting, &mut self.world_materials)
        {
            for binding in &self.switchable_lights {
                let face_enabled = lighting
                    .lights()
                    .get(binding.light_index)
                    .is_some_and(crate::engine::lighting::BakedLight::is_active);
                if let Some(slot) = binding.material_slot {
                    let _updated = materials.set_emission_scale(
                        &self.queue,
                        slot,
                        if face_enabled { 1.0 } else { 0.0 },
                    );
                }
                if let Some(props) = self.world_props.as_mut() {
                    props.set_light_enabled(
                        &self.queue,
                        u32::try_from(binding.fixture_index).unwrap_or(u32::MAX),
                        face_enabled,
                    );
                }
            }
        }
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
            self.quality,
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

    /// Resolves and uploads the level's optional sky sheet.
    ///
    /// A level without a `sky` clears the pass (`self.sky = None`), which is
    /// the historical clear-colour background.
    fn upload_sky(&mut self, level: &crate::engine::level::LevelDef) {
        let asset_root = crate::engine::assets::resolve_asset_root();
        let sky = WgpuSky::upload(
            &self.device,
            &self.queue,
            &mut self.textures,
            self.prop_catalog.assets(),
            asset_root.as_deref(),
            level,
            self.quality,
        );
        self.sky = sky;
    }

    /// The environment uniform's lightmap selection: pages per layer group,
    /// the switchable group count and the live on/off mask, from the resident
    /// CPU pages and the current baked lighting.
    ///
    /// Bit `g` is set when switchable group `g`'s light is active. The mask is
    /// four bits because the shader's packed word is; the atlas upload rejects
    /// a set with more groups, so a group beyond the mask cannot exist on the
    /// resident path.
    fn lightmap_selection(&self) -> (u32, u32, u32) {
        let Some(cpu) = self.lightmap_cpu.as_ref() else {
            return (0, 0, 0);
        };
        let page_count = u32::try_from(cpu.pages.len()).unwrap_or(u32::MAX);
        let switchable_count = u32::try_from(cpu.switchable.len()).unwrap_or(u32::MAX);
        let mut mask = 0u32;
        for (group, contribution) in cpu.switchable.iter().enumerate() {
            if group >= 4 {
                break;
            }
            let active = self
                .dynamic_lighting
                .as_ref()
                .and_then(|lighting| lighting.lights().get(contribution.light_index))
                .is_some_and(crate::engine::lighting::BakedLight::is_active);
            if active {
                mask |= 1u32 << group;
            }
        }
        (page_count, switchable_count, mask)
    }

    /// The level environment every shared uniform is derived from: unit light
    /// scale, the resident lightmap selection, the resident probe chain's top
    /// mip, the level's fog (global plus the preset's prefix of its regions)
    /// and no active mirror.
    ///
    /// The static world, the props and every per-object dynamic/character
    /// uniform build from this, so a light switch, a probe chain change and a
    /// quality preset change reach all of them at once. The region count is a
    /// uniform word recomputed here from the already-resolved level fog, so a
    /// preset switch recovers the fuller set without a rebuild.
    fn entity_environment(&self) -> EnvironmentUniform {
        let (page_count, switchable_count, mask) = self.lightmap_selection();
        let fog_regions = self.fog.uploaded_region_count(self.quality);
        let mut result = static_environment(self.lightmaps_resident, self.fog.global)
            .with_fog_regions(&self.fog.regions, fog_regions)
            .with_lightmaps(page_count, switchable_count, mask)
            .with_probe_mips(self.probe_max_mip);
        result.storm = self
            .effects
            .snow()
            .map_or_else(Default::default, |snow| snow.storm);
        result.with_blacklights(&self.blacklights, self.dynamic_lighting.as_ref())
    }

    /// Only the world shader receives grounding footprints. Entity and instance
    /// uniforms keep the zero table and count from `EnvironmentUniform::new`.
    fn level_environment(&self) -> EnvironmentUniform {
        self.entity_environment().with_contact_shadows(
            self.contact_shadows
                .get(..self.contact_shadow_count)
                .unwrap_or(&[]),
        )
    }

    fn contact_shadow_subjects(
        &mut self,
        frame: &super::world::WorldFrame,
    ) -> (
        [crate::engine::render::common::dynamic_lights::ContactShadowUniform; 8],
        usize,
    ) {
        use crate::engine::lighting::contact_shadows::{
            ContactProjection, eligible_caster, rank_contact_shadows,
        };
        use crate::engine::render::common::dynamic_lights::ContactShadowUniform;

        let Some(level) = self.installed_level.as_ref() else {
            return ([ContactShadowUniform::ZERO; 8], 0);
        };
        let trace = cpu_trace_start(self.animation_seconds);
        let surfaces = crate::engine::level::LevelSurfaces::new(level);
        let surfaces_time = trace.map(|started| started.elapsed());
        let dynamic = self
            .dynamic
            .objects()
            .iter()
            .filter(|object| {
                eligible_caster(
                    object.visible(),
                    object
                        .mesh()
                        .submeshes
                        .iter()
                        .map(|submesh| submesh.alpha.mode),
                )
            })
            .map(|object| {
                let projection =
                    if object.model_path() == crate::engine::rules::pistol::CASING_MODEL {
                        ContactProjection::Compact
                    } else {
                        ContactProjection::Midpoint
                    };
                (
                    object.world_bounds(),
                    object.entity_lighting().and_then(|sample| sample.prepared),
                    projection,
                )
            });
        let characters = self
            .world_characters
            .iter()
            .flat_map(|gpu| gpu.posed_characters(&self.characters))
            .filter(|(character, _)| {
                eligible_caster(
                    character.is_visible(),
                    character
                        .asset()
                        .model
                        .submeshes
                        .iter()
                        .map(|submesh| submesh.alpha.mode),
                )
            })
            .flat_map(|(character, posed_bounds)| {
                let sample = character.entity_lighting().prepared;
                let projection = if character.uses_posed_contact() {
                    ContactProjection::Base
                } else {
                    ContactProjection::Midpoint
                };
                character
                    .contact_subject_bounds(posed_bounds)
                    .map(move |bounds| (bounds, sample, projection))
            });
        let (ranked, count) = rank_contact_shadows(
            dynamic.chain(characters),
            &surfaces,
            &mut self.contact_floors,
            frame.eye,
            &frame.frustum,
            self.dynamic_transport.as_ref(),
            trace.is_some(),
        );
        if let (Some(started), Some(setup)) = (trace, surfaces_time) {
            logging::info(format!(
                "[contact-cpu] setup_ms={:.6} total_including_trace_ms={:.6}",
                setup.as_secs_f64() * 1_000.0_f64,
                started.elapsed().as_secs_f64() * 1_000.0_f64,
            ));
        }
        (
            ranked.map(|shadow| {
                shadow.map_or(ContactShadowUniform::ZERO, ContactShadowUniform::from)
            }),
            count,
        )
    }

    /// Creates the group-3 environment bindings from the current atlas, probe
    /// cubemaps and planar target.
    fn create_environment(&self) -> EnvironmentBindings {
        let probe_views: Vec<&wgpu::TextureView> = self
            .reflection_targets
            .probes()
            .iter()
            .map(ProbeCube::view)
            .collect();
        let planar = self
            .reflection_targets
            .planar()
            .map_or(&self.planar_fallback_view, |planar| planar.view());
        EnvironmentBindings::new(
            &self.device,
            &self.queue,
            &self.environment_layout,
            &self.textures,
            &self.lightmaps,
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

    /// Uploads one clamped GPU sheet per fixture family the level uses.
    ///
    /// Catalog sheets use the texture cache's bounded cross-level retention;
    /// pack sheets are scoped to the level. A family the level does not use keeps the
    /// shared white fallback.
    fn upload_fixture_sheets(
        &mut self,
        loaded: &LoadedLevel,
    ) -> Vec<std::sync::Arc<super::texture::GpuTexture>> {
        Self::fixture_sheets_with_cache(
            &self.device,
            &self.queue,
            &mut self.textures,
            loaded,
            self.quality,
        )
    }

    fn fixture_sheets_with_cache(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &mut TextureCache,
        loaded: &LoadedLevel,
        quality: QualityLevel,
    ) -> Vec<Arc<super::texture::GpuTexture>> {
        // Family sheets occupy the first slots; switched and animated faces
        // have private slots so their response cannot change another asset.
        let families = crate::engine::lighting::FixtureKind::ALL.len();
        let highest = loaded
            .light_sheets
            .iter()
            .map(|sheet| usize::try_from(sheet.slot).unwrap_or(usize::MAX))
            .max()
            .map_or(families, |slot| slot.saturating_add(1));
        let mut slots: Vec<std::sync::Arc<super::texture::GpuTexture>> =
            Vec::with_capacity(highest);
        for _ in 0..highest {
            slots.push(textures.fallback());
        }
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
            receiver_pilot: None,
            fixtures: vec![
                None;
                usize::try_from(crate::engine::level::FIXTURE_SWITCHABLE_MATERIAL_BASE)
                    .unwrap_or(usize::MAX)
                    .saturating_add(level.ceiling_lights.len())
            ],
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
                let face_slot = crate::engine::level::fixture_face_material_index(
                    index,
                    true,
                    crate::engine::lighting::fixture_profile(&fixture.fixture).kind,
                );
                if let Some(slot) = animations
                    .fixtures
                    .get_mut(usize::try_from(face_slot).unwrap_or(usize::MAX))
                {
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
             {} opaque / {} cutout / {} translucent of {} draws ({} response, {} level)",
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
            if self.lighting_quality.draws_surface_response() {
                "enabled"
            } else {
                "disabled"
            },
            self.quality.name(),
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
        self.refresh_probe_visualization();
        self.trace_visual_diagnostic("select", None);
    }

    #[cfg(feature = "visual-diagnostics")]
    fn refresh_probe_visualization(&mut self) {
        use super::diagnostics::VisualDiagnosticMode;
        self.probe_visualization = None;
        if !matches!(
            self.visual_diagnostic,
            VisualDiagnosticMode::ProbeField | VisualDiagnosticMode::ProbeNeighborhood
        ) {
            return;
        }
        let (Some(field), Some(lighting)) = (
            self.dynamic_field.as_deref(),
            self.dynamic_lighting.as_ref(),
        ) else {
            return;
        };
        let anchor = (self.visual_diagnostic == VisualDiagnosticMode::ProbeNeighborhood)
            .then(|| {
                self.dynamic
                    .objects()
                    .first()
                    .map(|object| object.centre().to_array())
            })
            .flatten();
        let mesh = super::probe_visualization::mesh(
            field,
            lighting,
            anchor,
            self.dynamic_transport
                .as_ref()
                .filter(|_| self.dynamic_visibility_error.is_none())
                .map(|_| &self.dynamic_visibility),
            self.dynamic
                .objects()
                .first()
                .map(crate::engine::render::DynamicObject::id),
        );
        self.probe_visualization = Some(WgpuWorldGeometry::upload(
            &self.device,
            &self.queue,
            &mesh,
            &MaterialRenderState::default(),
        ));
    }

    #[cfg(feature = "visual-diagnostics")]
    fn encode_probe_visualization<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        pipeline: &'a WorldPipeline,
        textures: &'a WorldTextures,
        materials: &'a WorldMaterials,
        environment: &'a EnvironmentBindings,
        frame: &'a super::world::WorldFrame,
    ) -> usize {
        self.probe_visualization.as_ref().map_or(0, |geometry| {
            pipeline
                .encode(
                    pass,
                    super::world::WorldEncodeInputs {
                        refraction: false,
                        geometry,
                        textures,
                        materials,
                        environment: environment.bind_group_for_probe(self.active_probe),
                        props: None,
                        dynamic: None,
                        characters: None,
                        capture_plane: None,
                        filtering: self.filtering,
                        frame,
                        cull: self.culling,
                    },
                )
                .draw_calls
        })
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

    /// Records the requested quality level.
    ///
    /// Recording changes no GPU state; the work (re-fitting the retained
    /// build's textures, or rebuilding it when the lightmaps changed too) runs
    /// in the prepared installation. The level is also recorded in the live
    /// `quality` field only when those resources commit together.
    /// It also selects matching lighting until the independent setter overrides
    /// that baseline.
    pub const fn set_quality(&mut self, quality: QualityLevel) {
        self.graphics_requested.quality = quality;
        // Preserve normal Low/Medium/High callers; settings may then apply
        // the independent Low lighting override through the explicit setter.
        self.set_lighting_quality(quality);
    }

    /// Selects lighting response without changing texture or scene budgets.
    pub const fn set_lighting_quality(&mut self, quality: QualityLevel) {
        self.graphics_requested.lighting_quality = quality;
    }

    /// Records the player's texture filtering setting.
    ///
    /// The three presets are shared samplers, so switching swaps which sampler
    /// a draw's bind group holds; no pixel data is re-uploaded, no bind group
    /// is rebuilt, and the environment binding does not follow it. An empty or
    /// unknown value keeps the default (High). A real change logs the active
    /// preset once and is otherwise zero-work — the recorded value is applied
    /// at bind time.
    pub fn set_texture_filtering(&mut self, mode: &str) {
        let filtering = TextureFiltering::parse(mode);
        if filtering == self.filtering {
            return;
        }
        self.filtering = filtering;
        self.graphics_requested.filtering = filtering;
        logging::info(format!(
            "[wgpu] texture filtering: {} active (trilinear + {}x anisotropy requested)",
            filtering.name(),
            filtering.anisotropy()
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
        self.characters.set_real_self_shadows(enabled);
        self.static_visibility
            .posed
            .update(&self.device, &self.queue, &self.characters);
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
            self.anti_aliasing_requested = mode;
            self.graphics_requested.anti_aliasing = mode;
        }
        Ok(())
    }

    /// Records the requested Lightmaps quality.
    ///
    /// The atlas configuration follows this value, never the overall quality
    /// level. The loader prepares the CPU build and atlas before GPU installation.
    pub const fn set_lightmap_quality(&mut self, quality: LightmapQuality) {
        self.graphics_requested.lightmaps = quality;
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
                <= crate::engine::resources::gpu_budget()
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

    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive frame submission: prepare, encode and present"
    )] // one cohesive frame submission: prepare, encode and present
    pub fn render_scene(&mut self, camera: RenderCamera, workspace: Option<[f32; 4]>) {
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
        // The background lightmap fill, if any, is polled here: a finished fill
        // uploads its atlas and swaps the world in on this thread, while the
        // previous world keeps rendering until then. Two `Option` checks when
        // idle.
        self.ensure_ready();
        if self.fatal.is_some() || self.needs_configure || self.drawable_size.is_empty() {
            return;
        }
        if self.startup_pipelines.is_some() {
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
            let _submission = self.queue.submit([encoder.finish()]);
        }
        let frame = prepare_world_frame(camera, self.drawable_size)
            .with_occlusion(self.world.as_ref(), self.culling);
        // Animated emissions are level data; advancing them is a handful of
        // uniform writes, and a still material writes nothing.
        let emission_seconds = receiver_pilot_animation_time(self.animation_seconds);
        if let Some(materials) = self.world_materials.as_mut() {
            materials.update_animations(&self.queue, emission_seconds);
        }
        if let Some(props) = self.world_props.as_mut() {
            props.update_animations(&self.queue, emission_seconds);
        }
        // A mirror needs a target only when its plane is visible.
        let mut plane_index = if self.reflections.planar_wanted() {
            nearest_visible_reflection_plane(
                &self.reflections.routing,
                frame.eye.into(),
                &frame.frustum,
                &frame.occlusion,
            )
        } else {
            None
        };
        if plane_index.is_some() && !self.prepare_planar_target() {
            plane_index = None;
        }
        self.active_plane = plane_index;
        // Pending receiver work survives skipped views. A later visible frame
        // consumes the latest uploaded pose before its first draw. Any active
        // planar capture conservatively requests all receivers; a flashlight
        // depth pass needs geometry, not these receiving-light queries.
        if plane_index.is_some()
            || self
                .world_characters
                .as_ref()
                .is_some_and(|characters| characters.posed_visibility_needed(&frame, self.culling))
        {
            self.flush_posed_ambient(true);
        }
        // Select the probe nearest the camera every frame.
        self.active_probe = if self.reflections_enabled {
            crate::engine::render::common::reflections::nearest_probe(
                &self.reflections.routing.probe_points,
                frame.eye.into(),
            )
            .unwrap_or(0)
        } else {
            0
        };
        (self.contact_shadows, self.contact_shadow_count) = self.contact_shadow_subjects(&frame);
        self.prepare_flashlight_shadow();
        self.bind_lighting_visibility();
        if self.flashlight.is_some() {
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("places-flashlight-visibility-submit"),
                });
            self.encode_flashlight_shadow(&mut encoder);
            let _submission = self.queue.submit([encoder.finish()]);
        }
        // Character and elevator keys have separate namespaces. Keep their
        // existing packing order and cap without cloning either light set.
        let attached_lights = self
            .characters
            .dynamic_lights()
            .lights()
            .iter()
            .chain(self.elevator_draws.lights());
        let lights = DynamicLightsUniform::with_flashlights(
            attached_lights,
            self.flashlight,
            self.remote_flashlight,
        );
        if plane_index.is_some() {
            if let Some(pipeline) = self.capture_pipeline.as_mut() {
                pipeline.update_light_uniform(&self.queue, &lights);
            }
            if let Some(pipeline) = self.decal_reflection_pipeline.as_mut() {
                pipeline.update_light_uniform(&self.queue, &lights);
            }
        }
        let captured = plane_index.is_some_and(|index| self.encode_planar_capture(&frame, index));
        // The main pass samples the frame's real reflection sources (the
        // capture suppressed them for its own submission).
        let probes_resident = !self.reflection_targets.probes().is_empty();
        if let Some(materials) = self.world_materials.as_mut() {
            materials.update_reflection_modes(
                &self.queue,
                captured.then_some(plane_index).flatten(),
                probes_resident,
                self.reflections_enabled,
                false,
            );
        }
        if self.capture_weather_active {
            self.update_actor_weather(&self.entity_environment().storm);
            self.capture_weather_active = false;
        }
        if let Some(characters) = self.world_characters.as_mut() {
            characters.prepare_transparency(&self.queue, &self.characters, &frame, self.culling);
        }
        let environment_template = self.level_environment();
        if let Some(environment) = self.environment.as_mut() {
            let uniform = captured.then_some(plane_index).flatten().and_then(|index| {
                self.reflections.routing.planes.get(index).map(|plane| {
                    (
                        planar_view_projection(frame.view_projection, plane),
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
        self.prepare_main_view(&frame, &lights, &environment_template, offscreen);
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
                self.quality,
            );
        }
        self.blood.update(
            std::mem::take(&mut self.blood_delta),
            &self.characters,
            &self.dynamic,
            self.blood_surfaces.as_deref(),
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
        self.prepare_refraction_frame(&frame, offscreen);
        self.last_frame = Some(frame);
        // A frame whose present was skipped (`PLACES_BENCH_NOSWAP`) must not
        // hold the swapchain: discard it before acquiring the next one.
        self.pending_frame = None;
        let trace_prepared = trace_started.map(|_| std::time::Instant::now());
        let acquired = self.acquire_frame();
        let trace_acquired = trace_started.map(|_| std::time::Instant::now());
        match acquired {
            Acquired::Frame(texture) => {
                let mut encoder =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("places-wgpu-frame"),
                        });
                if let Some(characters) = self.world_characters.as_mut() {
                    characters.encode_blend_poses(&mut encoder);
                }
                let totals = self.encode_frame_into(
                    &mut encoder,
                    || {
                        texture
                            .texture
                            .create_view(&wgpu::TextureViewDescriptor::default())
                    },
                    &frame,
                    Some(&self.gpu_timer),
                    workspace,
                );
                let commands = encoder.finish();
                let trace_encoded = trace_started.map(|_| std::time::Instant::now());
                let _submission = self.queue.submit([commands]);
                let trace_submitted = trace_started.map(|_| std::time::Instant::now());
                render_trace_finish([
                    trace_started,
                    trace_polled,
                    trace_prepared,
                    trace_acquired,
                    trace_encoded,
                    trace_submitted,
                ]);
                self.pending_frame = Some(texture);
                if self.collect_render_stats {
                    self.record_render_stats(totals, &frame);
                }
            }
            Acquired::Skip => {}
        }
    }

    /// Prepare only the family the same frame encoder will consume. A later
    /// fallback/toggle refreshes its full state, including clearing stale lights.
    fn prepare_main_view(
        &mut self,
        frame: &super::world::WorldFrame,
        lights: &DynamicLightsUniform,
        environment: &EnvironmentUniform,
        offscreen: bool,
    ) {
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
            pipeline.upload_camera(&self.queue, frame.view_projection, frame.eye);
            pipeline.update_light_uniform(&self.queue, lights);
        }
        if let Some(pipeline) = decals.as_mut() {
            pipeline.upload_camera(
                &self.queue,
                super::world::CameraUniform::new(frame.view_projection, frame.eye),
                environment,
            );
            pipeline.update_light_uniform(&self.queue, lights);
        }
        if let Some(pipeline) = effects.as_mut() {
            pipeline.upload_camera(&self.queue, frame.view_projection, frame.eye);
        }
        if emission && let Some(pipeline) = self.emissive_pipeline.as_mut() {
            pipeline.upload_camera(&self.queue, frame.view_projection, frame.eye);
            pipeline.update_light_uniform(&self.queue, lights);
        }
    }

    fn reset_refraction(&mut self) {
        self.refraction_snapshot = None;
        self.water_active = false;
        self.glass_active = false;
        self.glass_surfaces.clear();
        let was_active = self.refraction_region.take().is_some();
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
            "scene_copies": u8::from(self.refraction_region.is_some()),
            "scene_copy": self.refraction_region.map(|([x, y], size)| [x, y, size.width, size.height]),
        })
    }

    #[cfg(feature = "visual-diagnostics")]
    fn water_diagnostics(&self) -> serde_json::Value {
        serde_json::json!({
            "active": self.water_active,
            "snapshot_texel_bytes": self.refraction_snapshot.as_ref().map_or(0, super::refraction::Snapshot::bytes),
            "snapshot_extra_texel_bytes": 0,
            "snapshot_shares_emissive": self.refraction_snapshot.is_some(),
            "interactions": self.water_interactions.diagnostics(),
        })
    }

    fn prepare_refraction_frame(&mut self, frame: &super::world::WorldFrame, offscreen: bool) {
        use super::refraction;
        static WATER_OPTICS: OnceLock<bool> = OnceLock::new();
        let optics = *WATER_OPTICS.get_or_init(|| {
            !(std::env::var("PLACES_BENCH").as_deref() == Ok("1")
                && std::env::var("PLACES_BENCH_WATER_OPTICS").as_deref() == Ok("off"))
        });
        let water_allowed = self.quality != QualityLevel::Low && optics;
        let water_bounds = self
            .water_interactions
            .visible_bounds(frame)
            .filter(|_| water_allowed);
        let glass_bounds = refraction::visible_glass(&self.glass_surfaces, frame);
        let visible = water_bounds.is_some() || glass_bounds.is_some();
        let targets = self
            .post
            .as_ref()
            .and_then(|post| offscreen.then_some((post.scene_size()?, post.scene_depth_view()?)));
        // Retain the allocation through camera turns. Drop water-only storage
        // when the setting is disabled, and defer first allocation until use.
        let size = if visible {
            targets.map(|(dimensions, _)| dimensions)
        } else if water_allowed || !self.glass_surfaces.is_empty() {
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
        let scene_size = targets.and(size);
        let glass = glass_bounds.zip(scene_size).map(|(bounds, dimensions)| {
            (
                bounds,
                refraction::glass_scene_scale(dimensions, self.drawable_size),
            )
        });
        let region = scene_size.and_then(|dimensions| {
            refraction::scene_copy_region(frame.view_projection, dimensions, water_bounds, glass)
        });
        let water_active = region.is_some() && water_bounds.is_some();
        let glass_active = region.is_some() && glass.is_some();
        if let Some(pipeline) = self.scene_pipeline.as_mut() {
            pipeline.bind_refraction(&self.device, self.refraction_snapshot.as_ref());
            if region.is_some() || self.refraction_region.is_some() {
                let uniform = self.water_interactions.uniform(
                    frame.view_projection,
                    self.animation_seconds,
                    water_active,
                    glass.map_or(glam::Vec2::ZERO, |(_, scale)| scale),
                );
                pipeline.upload_refraction(&self.queue, &uniform);
            }
        }
        self.water_active = water_active;
        self.glass_active = glass_active;
        self.refraction_region = region;
    }

    fn live_planar_bytes(&self) -> u64 {
        self.reflection_targets
            .planar()
            .map_or(0, |target| super::reflections::planar_bytes(target.size))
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

    fn retire_planar(&mut self) {
        if let Some(target) = self.reflection_targets.take_planar() {
            self.retiring_planar_bytes = self
                .retiring_planar_bytes
                .saturating_add(super::reflections::planar_bytes(target.size));
            self.active_plane = None;
            self.refresh_environment(); // Detach the binding that owned the old colour view.
            drop(target);
            self.fence_upload();
        }
    }

    fn prepare_planar_target(&mut self) -> bool {
        let size = planar_size_for(self.drawable_size);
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
        let bytes = super::reflections::planar_bytes(size);
        let total = self
            .resident_world_charge()
            .saturating_add(self.live_frame_bytes())
            .saturating_add(bytes.saturating_sub(PLANAR_RESERVE));
        if total > crate::engine::resources::gpu_budget() {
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

    fn planned_tool_depth_bytes(&self, level: QualityLevel) -> u64 {
        if !self.tool_visible() {
            return 0;
        }
        let size = crate::engine::render::common::framebuffer::scene_target_size(
            level,
            self.drawable_size,
        );
        super::postprocess::target_bytes(size, super::surface::DEPTH_FORMAT)
    }

    fn refresh_runtime_image_admission(&mut self) {
        let base = self
            .resident_world_charge()
            .saturating_sub(self.textures.runtime_extra_bytes())
            .saturating_add(self.transition_attachment_bytes(self.quality))
            .saturating_add(self.pending_world_charge());
        let room = crate::engine::resources::gpu_budget().saturating_sub(base);
        self.textures.set_runtime_extra_limit(
            room,
            self.publishing_world || self.prepared_install.is_some(),
        );
    }

    fn prepare_runtime_sources(
        &mut self,
        sources: &[super::texture::TextureSource],
    ) -> Result<(), String> {
        self.refresh_runtime_image_admission();
        self.upload_runtime_sources(sources)
    }

    fn prepare_runtime_sources_with_base(
        &mut self,
        sources: &[super::texture::TextureSource],
        base: u64,
    ) -> Result<(), String> {
        self.textures.set_runtime_extra_limit(
            crate::engine::resources::gpu_budget().saturating_sub(base),
            self.publishing_world,
        );
        self.upload_runtime_sources(sources)
    }

    fn upload_runtime_sources(
        &mut self,
        sources: &[super::texture::TextureSource],
    ) -> Result<(), String> {
        self.textures
            .preflight_runtime_sources(sources, self.device.limits().max_texture_dimension_2d)?;
        for source in sources {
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

    fn transition_attachment_bytes(&self, incoming: QualityLevel) -> u64 {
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
                    .max(projected(self.quality))
                    .max(projected(incoming))
            })
            .saturating_add(self.retained_frozen_bytes())
    }

    fn retire_post_targets(&mut self) {
        self.invalidate_frame();
        self.tool_depth = None;
        self.refraction_snapshot = None;
        self.refraction_region = None;
        if let Some(pipeline) = self.scene_pipeline.as_mut() {
            pipeline.bind_refraction(&self.device, None);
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
                self.quality,
                self.drawable_size,
                self.anti_aliasing_requested,
            )
            .saturating_add(self.planned_tool_depth_bytes(self.quality));
        let resident = self
            .resident_world_charge()
            .saturating_add(self.retained_frozen_bytes());
        let limit = crate::engine::resources::gpu_budget();
        let replacing = post.needs_retirement(
            self.quality,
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
            self.quality,
            self.drawable_size,
            self.anti_aliasing_requested,
        );
        let ready = post.is_ready();
        if stats.created {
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

    /// Encodes one complete frame into `target`: the offscreen scene pass with
    /// the full body, the emissive pass and blur when a bloom frame needs them,
    /// then the resolve (or the plain copy) into the target.
    ///
    /// Falls back to a direct-to-target scene pass when the post chain is not
    /// ready (an empty drawable or a first frame before `ensure`), which is the
    /// same image without tone, grade or bloom.
    fn encode_frame_into(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        direct_target: impl FnOnce() -> wgpu::TextureView,
        frame: &super::world::WorldFrame,
        timer: Option<&GpuTimer>,
        workspace: Option<[f32; 4]>,
    ) -> WorldDrawTotals {
        let Some(post) = self.post.as_ref().filter(|post| post.is_ready()) else {
            return self.encode_direct(encoder, &direct_target(), frame, timer);
        };
        let settings = self.presentation_settings();
        let mut totals = WorldDrawTotals::default();
        {
            let Some(scene_view) = post.scene_view() else {
                return totals;
            };
            let Some(depth_view) = post.scene_depth_view() else {
                return totals;
            };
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
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: scene_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR_COLOR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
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
            let (scene_totals, pass_draws) = self.encode_scene_body(
                &mut pass,
                frame,
                u8::from(self.refraction_region.is_some() || post.aa_active()),
            );
            totals = scene_totals;
            drop(pass);
            if let (Some(active_timer), Some(beginning_query)) = (scene_timer, checkpoint) {
                active_timer.record_pass_draws(beginning_query, pass_draws);
            }
        }
        post.encode_antialias(encoder, timer);
        let transparent = self.encode_scene_overlays(encoder, frame, timer);
        if self.refraction_region.is_some() || self.anti_aliasing_requested.enabled() {
            totals.translucent_draws = transparent.translucent_draws;
        }
        totals.absorb(transparent);
        let blooms = self.bloom_requested && settings.blooms() && totals.emissive_visible;
        if blooms && self.emissive_pipeline.is_some() {
            let checkpoint = timer.map(GpuTimer::pass_checkpoint);
            if let Some(mut pass) = post.emissive_begin(encoder, timer) {
                let emission_draws = self.encode_emissive_body(&mut pass, frame).draw_calls;
                drop(pass);
                if let (Some(active_timer), Some(beginning_query)) = (timer, checkpoint) {
                    active_timer.record_pass_draws(beginning_query, emission_draws);
                }
            }
            post.encode_blur(encoder, settings.bloom_strength, timer);
        }
        // The resolve (or present copy) lands on the presented target, the
        // backend's default-framebuffer equivalent; the UI blends into it in
        // display space and it is encoded to the sRGB surface afterwards.
        totals.absorb(self.encode_tool_view(encoder, post, frame));
        if let Some(presented) = post.presented_view() {
            post.encode_resolve(encoder, presented, settings, blooms, timer);
        }
        totals
    }

    fn encode_scene_overlays(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &super::world::WorldFrame,
        timer: Option<&GpuTimer>,
    ) -> WorldDrawTotals {
        let Some(post) = self.post.as_ref() else {
            return WorldDrawTotals::default();
        };
        let refraction = self
            .refraction_snapshot
            .as_ref()
            .zip(self.refraction_region);
        if let Some((snapshot, region)) = refraction {
            post.copy_opaque_scene(encoder, snapshot, region);
        }
        if (refraction.is_some() || post.aa_active())
            && let (Some(scene), Some(depth)) =
                (post.resolved_scene_view(), post.scene_depth_view())
        {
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
            let phase = if refraction.is_some() { 2 } else { 3 };
            let (transparent, draws) = self.encode_scene_body(&mut pass, frame, phase);
            drop(pass);
            if let (Some(active_timer), Some(beginning_query)) = (timer, checkpoint) {
                active_timer.record_pass_draws(beginning_query, draws);
            }
            return transparent;
        }
        WorldDrawTotals::default()
    }

    /// Encodes the emissive pass body (static classes, props and dynamics with
    /// emission only; no decals) with the raw-format pipeline.
    fn encode_emissive_body<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        frame: &'a super::world::WorldFrame,
    ) -> WorldDrawTotals {
        let (
            Some(pipeline),
            Some(scene),
            Some(world),
            Some(textures),
            Some(materials),
            Some(environment),
        ) = (
            self.emissive_pipeline.as_ref(),
            self.scene_pipeline.as_ref(),
            self.world.as_ref(),
            self.world_textures.as_ref(),
            self.world_materials.as_ref(),
            self.environment.as_ref(),
        )
        else {
            return WorldDrawTotals::default();
        };
        pipeline.encode_emissive(
            pass,
            super::world::WorldEncodeInputs {
                refraction: false,
                geometry: world,
                textures,
                materials,
                environment: environment.bind_group_for_probe(self.active_probe),
                props: self.world_props.as_ref(),
                dynamic: self.world_dynamic.as_ref(),
                characters: self.world_characters.as_ref(),
                capture_plane: None,
                filtering: self.filtering,
                frame,
                cull: self.culling,
            },
            scene,
        )
    }

    fn scene_sky(&self) -> Option<(&WgpuSky, &SkyPipeline)> {
        #[cfg(feature = "visual-diagnostics")]
        if self.visual_diagnostic_active() {
            return None;
        }
        self.sky.as_ref().zip(self.sky_pipeline.as_ref())
    }

    /// Encodes the world body (static classes, props, dynamics, decals) with
    /// the scene-format pipeline into an open pass.
    fn encode_scene_body<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        frame: &'a super::world::WorldFrame,
        phase: u8,
    ) -> (WorldDrawTotals, usize) {
        let mut totals = WorldDrawTotals::default();
        let mut additional_draws = 0_usize;
        let (Some(pipeline), Some(world), Some(textures), Some(materials), Some(environment)) = (
            self.scene_pipeline.as_ref(),
            self.world.as_ref(),
            self.world_textures.as_ref(),
            self.world_materials.as_ref(),
            self.environment.as_ref(),
        ) else {
            return (totals, 0);
        };
        #[cfg(feature = "visual-diagnostics")]
        let diagnostic_active = self.visual_diagnostic_active();
        #[cfg(not(feature = "visual-diagnostics"))]
        let diagnostic_active = false;
        // The night sky paints the cleared background first; the world body
        // draws over it with depth testing, so a solid ceiling always hides it.
        if phase < 2
            && let Some((sky, sky_pipeline)) = self.scene_sky()
        {
            sky_pipeline.encode_scene(pass, sky, self.filtering);
            additional_draws = additional_draws.saturating_add(1);
        }
        let inputs = super::world::WorldEncodeInputs {
            refraction: phase == 2,
            geometry: world,
            textures,
            materials,
            environment: environment.bind_group_for_probe(self.active_probe),
            props: self.world_props.as_ref(),
            dynamic: self.world_dynamic.as_ref(),
            characters: self.world_characters.as_ref(),
            capture_plane: None,
            filtering: self.filtering,
            frame,
            cull: self.culling,
        };
        totals = match phase {
            2 | 3 => {
                let mut under_glass = WorldDrawTotals::default();
                self.encode_globe_snow(
                    pass,
                    self.effects_scene_pipeline.as_ref(),
                    &mut under_glass,
                );
                under_glass.absorb(pipeline.encode_transparency(pass, inputs, false));
                under_glass
            }
            _ => pipeline.encode_opaque(pass, inputs),
        };
        if phase >= 2 {
            totals.translucent_draws = totals.visible_batches;
        }
        #[cfg(feature = "visual-diagnostics")]
        {
            if phase < 2 {
                additional_draws =
                    additional_draws.saturating_add(self.encode_probe_visualization(
                        pass,
                        pipeline,
                        textures,
                        materials,
                        environment,
                        frame,
                    ));
            }
        }
        if phase == 1 {
            if !diagnostic_active {
                self.encode_decals(pass, self.decal_scene_pipeline.as_ref(), frame, &mut totals);
            }
            return (totals, totals.draw_calls.saturating_add(additional_draws));
        }
        if phase == 0 {
            if !diagnostic_active {
                self.encode_decals(pass, self.decal_scene_pipeline.as_ref(), frame, &mut totals);
            }
            self.encode_globe_snow(pass, self.effects_scene_pipeline.as_ref(), &mut totals);
            let transparent = pipeline.encode_transparency(pass, inputs, false);
            totals.translucent_draws = transparent.visible_batches;
            totals.absorb(transparent);
        }
        // Ambient effects blend over the finished world body, depth-testing
        // against it with depth writes off. Drawn after the decals: a decal
        // writes depth, so a plume behind one is correctly occluded, and a
        // plume in front of one blends over it. Effects are not captured into
        // the reflection probes or the planar mirror, and they are not ordered
        // against the world's own translucent draws (see the effects module's
        // draw-order note).
        self.encode_effects(pass, self.effects_scene_pipeline.as_ref(), &mut totals);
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
                refraction: false,
                geometry: world,
                textures,
                materials,
                environment: environment.bind_group_for_probe(self.active_probe),
                props: self.world_props.as_ref(),
                dynamic: self.world_dynamic.as_ref(),
                characters: self.world_characters.as_ref(),
                capture_plane: None,
                filtering: self.filtering,
                frame,
                cull: self.culling,
            };
            totals = pipeline.encode_opaque(&mut pass, inputs);
            #[cfg(feature = "visual-diagnostics")]
            {
                additional_draws =
                    additional_draws.saturating_add(self.encode_probe_visualization(
                        &mut pass,
                        pipeline,
                        textures,
                        materials,
                        environment,
                        frame,
                    ));
            }
            if !diagnostic_active {
                self.encode_decals(&mut pass, self.decal_pipeline.as_ref(), frame, &mut totals);
            }
            self.encode_globe_snow(&mut pass, self.effects_pipeline.as_ref(), &mut totals);
            let transparent = pipeline.encode_transparency(&mut pass, inputs, false);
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

    pub(crate) const fn set_compiler_probe_only(&mut self, enabled: bool) {
        self.compiler_probe_only = enabled;
    }

    fn ensure_probe_scene_pipelines(&mut self) {
        if !self.compiler_probe_only {
            self.ensure_world_pipeline();
            return;
        }
        if self.capture_pipeline.is_some() {
            return;
        }
        let mut timer = crate::engine::perf::loading::StageTimer::new("compiler-probe-pipelines");
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let driver = self.device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let shader = WorldPipeline::shader(&self.device);
        let capture = WorldPipeline::with_state(
            &self.device,
            &shader,
            super::reflections::REFLECTION_FORMAT,
            self.textures.layout(),
            &self.material_layout,
            &self.environment_layout,
            wgpu::FrontFace::Cw,
            false,
            true,
        );
        timer.step("world-capture");
        let decals = DecalPipeline::from_programs(
            &self.device,
            super::decals::DecalPrograms::new(&self.device, super::reflections::REFLECTION_FORMAT),
            &self.caustics,
            &self.textures,
        );
        let sky = SkyPipeline::new(
            &self.device,
            super::reflections::REFLECTION_FORMAT,
            super::reflections::REFLECTION_FORMAT,
            self.textures.layout(),
        );
        let validation_error = pollster::block_on(validation.pop());
        let driver_error = pollster::block_on(driver.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(driver_error).or(memory_error) {
            logging::warn(format_args!(
                "[rtx-bake-capture] using standard capture pipelines: {error}"
            ));
            self.compiler_probe_only = false;
            self.ensure_world_pipeline();
            return;
        }
        self.capture_pipeline = Some(capture);
        self.decal_reflection_pipeline = Some(decals);
        self.sky_pipeline = Some(sky);
        timer.step("sky-and-decals");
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
    /// acquired frame or no vertices it is a no-op.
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
        if presented_ready {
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

    /// The post path's UI: the HUD blends into the raw presented target, then
    /// the whole presented image is encoded to the sRGB surface.
    fn render_ui_into_presented(&mut self, ui_vertices: &[Vertex]) {
        let Some(presented) = self
            .post
            .as_ref()
            .and_then(PostProcess::presented_view)
            .cloned()
        else {
            return;
        };
        let Some(frame) = self.pending_frame.as_ref() else {
            return;
        };
        let surface = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-wgpu-presented"),
            });
        if !ui_vertices.is_empty() {
            self.ensure_ui_pipeline(PRESENTED_FORMAT);
            if self.fatal.is_some() {
                return;
            }
            let presented_drawable = self.presented_drawable();
            if let Some(ui) = self.ui.as_mut() {
                let _draw_stats = ui.encode(
                    &self.device,
                    &self.queue,
                    &mut encoder,
                    (&presented, presented_drawable),
                    ui_vertices,
                    Some(&self.gpu_timer),
                );
            }
        }
        let Some(post) = self.post.as_ref() else {
            return;
        };
        // The HUD and copy target different attachments, but the GPU can
        // execute both passes in order within one submission.
        post.encode_present_to(&mut encoder, &surface, Some(&self.gpu_timer));
        let _submission = self.queue.submit([encoder.finish()]);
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
        self.pending_frame = Some(frame);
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

    /// Uploads a compiled world's packaged probe chains into the resident
    /// cubemaps.
    ///
    /// The points and shapes were validated against the emitted geometry when
    /// the package loaded; a mismatch here is a programming error and is
    /// reported rather than silently left black. Every packaged level is
    /// written, so the shader's roughness selection reads the compiler's
    /// offline prefilter instead of the live-capture fallback.
    fn upload_packaged_probes(&self, probes: &crate::engine::package::world::ProbeCaptures) {
        let resident = self.reflection_targets.probes();
        if resident.is_empty() {
            return;
        }
        let face_size = resident.first().map_or(0, |probe| probe.face_size);
        let Some(capture) = probes.for_face_size(face_size) else {
            logging::warn(format!(
                "[wgpu] package has no {face_size}-texel reflection captures for the resident targets"
            ));
            return;
        };
        if capture.chains.len() != resident.len() {
            logging::warn(format!(
                "[wgpu] package has {} probe capture(s) for {} resident probe(s)",
                capture.chains.len(),
                resident.len()
            ));
            return;
        }
        let mut levels = 0_u32;
        for (probe, chain) in resident.iter().zip(&capture.chains) {
            match upload_probe_chain(probe, &self.queue, chain) {
                Ok(written) => levels = levels.max(written),
                Err(error) => {
                    logging::warn(format!(
                        "[wgpu] a packaged reflection probe was not uploaded: {error}"
                    ));
                    return;
                }
            }
        }
        logging::info(format!(
            "[wgpu] uploaded {} packaged reflection probe(s) at {face_size} texels, \
             {levels} mip level(s)",
            capture.chains.len()
        ));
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

    /// Bakes every wanted probe cubemap: six full scene submissions per probe.
    ///
    /// Runs once per level load, after the world, its textures and its materials
    /// are resident. All
    /// reflection sampling is suppressed while it runs (every material mode is
    /// zero), so a probe never samples an incomplete cube.
    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive bake: six face submissions per probe in one loop"
    )] // one cohesive bake: six face submissions per probe in one loop
    fn bake_reflection_probes(&mut self) {
        self.ensure_character_blend_pipelines();
        if self.reflection_targets.probes().is_empty() || self.check_device_lost() {
            return;
        }
        self.ensure_probe_scene_pipelines();
        self.ensure_character_blend_pipelines();
        if self.fatal.is_some() {
            return;
        }
        let trace_capture = self.surface.is_none()
            && self.compiler_probe_only
            && std::env::var_os("PLACES_LOAD_TRACE").is_some();
        let mut timer = crate::engine::perf::loading::StageTimer::new("compiler-probe-render");
        if trace_capture {
            if !self.profile_probe_queue() {
                return;
            }
            timer.step("drain-scene-upload");
        }
        // Transient weather belongs to the presented sightline, never a bake.
        self.clear_capture_weather();
        let Some(pipeline) = self.capture_pipeline.as_mut() else {
            return;
        };
        pipeline.update_lights(
            &self.queue,
            &crate::engine::render::common::DynamicLightSet::new(),
        );
        if let Some(decals) = self.decal_reflection_pipeline.as_mut() {
            decals.update_light_uniform(
                &self.queue,
                &DynamicLightsUniform::new(&crate::engine::render::common::DynamicLightSet::new()),
            );
        }

        let Some(environment) = self.environment.as_ref() else {
            return;
        };
        let Some(materials) = self.world_materials.as_mut() else {
            return;
        };
        let Some(world) = self.world.as_ref() else {
            return;
        };
        let Some(textures) = self.world_textures.as_ref() else {
            return;
        };
        materials.update_reflection_modes(&self.queue, None, false, false, true);
        let mut baked = 0usize;
        for probe in self.reflection_targets.probes() {
            for face in 0..6 {
                let Some(color_view) = probe.face_view(face) else {
                    continue;
                };
                let Some(depth_view) = probe.depth_face_view(face) else {
                    continue;
                };
                let frame = CaptureFrame::new(
                    probe_face_view_projection(probe.position, face),
                    glam::Vec3::from_array(probe.position),
                );
                pipeline.upload_camera(&self.queue, frame.view_projection, frame.eye);
                let world_frame = frame.world_frame();
                if let Some(characters) = self.world_characters.as_mut() {
                    characters.prepare_transparency(
                        &self.queue,
                        &self.characters,
                        &world_frame,
                        false,
                    );
                }
                if let (Some(sky), Some(sky_pipeline)) =
                    (self.sky.as_ref(), self.sky_pipeline.as_mut())
                {
                    sky_pipeline.upload_camera_with_storm(
                        &self.queue,
                        frame.view_projection,
                        sky,
                        [0.0; 4],
                    );
                }
                if let Some(decal_pipeline) = self.decal_reflection_pipeline.as_mut() {
                    decal_pipeline.upload_camera(
                        &self.queue,
                        super::world::CameraUniform::new(frame.view_projection, frame.eye),
                        environment.uploaded_uniform(),
                    );
                }
                let mut encoder =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("places-wgpu-probe-bake"),
                        });
                if let Some(characters) = self.world_characters.as_mut() {
                    characters.encode_blend_poses(&mut encoder);
                }
                self.static_visibility
                    .posed
                    .ambient
                    .encode(&mut encoder, &self.queue, None);
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("places-wgpu-probe-face"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: color_view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: depth_view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    // Only authored sky radiance fills unoccluded directions.
                    // The display clear colour is never reflected illumination.
                    if let (Some(sky), Some(sky_pipeline)) =
                        (self.sky.as_ref(), self.sky_pipeline.as_ref())
                    {
                        sky_pipeline.encode_scene(&mut pass, sky, self.filtering);
                    }
                    let inputs = super::world::WorldEncodeInputs {
                        refraction: false,
                        geometry: world,
                        textures,
                        materials,
                        environment: environment.capture_bind_group(),
                        props: self.world_props.as_ref(),
                        dynamic: self.world_dynamic.as_ref(),
                        characters: self.world_characters.as_ref(),
                        capture_plane: None,
                        filtering: self.filtering,
                        frame: &world_frame,
                        cull: self.culling,
                    };
                    let _opaque_stats = pipeline.encode_opaque(&mut pass, inputs);
                    // Probe captures include the scene's decals.
                    if let (Some(decals), Some(decal_pipeline)) = (
                        self.decals.as_ref(),
                        self.decal_reflection_pipeline.as_ref(),
                    ) {
                        let _decal_draw_stats = decals.encode(
                            &mut pass,
                            decal_pipeline,
                            super::decals::DecalEncodeInputs {
                                filtering: self.filtering,
                                frame: &world_frame,
                                cull: self.culling,
                            },
                        );
                    }
                    let _transparent_stats = pipeline.encode_transparency(&mut pass, inputs, false);
                }
                let submitted = self.queue.submit([encoder.finish()]).is_some();
                if !submitted || self.device_lost.get().is_some() {
                    if !self.check_device_lost() {
                        self.mark_fatal("GPU reflection probe face submission failed".into());
                    }
                    return;
                }
                baked = baked.saturating_add(1);
            }
        }
        // Restore the frame's own modes; the next `render_scene` recomputes
        // them from the active plane anyway.
        materials.update_reflection_modes(
            &self.queue,
            None,
            !self.reflection_targets.probes().is_empty(),
            self.reflections_enabled,
            false,
        );
        if trace_capture {
            timer.step("encode-and-submit-faces");
            if !self.profile_probe_queue() {
                return;
            }
            timer.step("drain-rendered-faces");
        }
        logging::info(format!(
            "[wgpu] reflection probes: {} probe(s), {baked} face(s), face edge {}px",
            self.reflection_targets.probes().len(),
            self.reflection_targets
                .probes()
                .first()
                .map_or(0, |probe| probe.face_size),
        ));
    }

    /// Prepare the mirrored camera and its BLEND order before submission.
    fn prepare_planar_capture(
        &mut self,
        frame: &super::world::WorldFrame,
        plane_index: usize,
    ) -> Option<super::world::WorldFrame> {
        // The main surface applies weather once after sampling its reflection.
        self.clear_capture_weather();
        let plane = self.reflections.routing.planes.get(plane_index)?;
        let capture = CaptureFrame::planar(frame, plane);
        if let (Some(sky), Some(pipeline)) = (self.sky.as_ref(), self.sky_pipeline.as_mut()) {
            pipeline.upload_camera_with_storm(&self.queue, capture.view_projection, sky, [0.0; 4]);
        }
        let capture_frame = capture.world_frame().with_clipped_occlusion(
            self.world.as_ref(),
            self.culling,
            capture.clip_plane,
        );
        if let Some(characters) = self.world_characters.as_mut() {
            characters.prepare_transparency(
                &self.queue,
                &self.characters,
                &capture_frame,
                self.culling,
            );
        }
        // The mirror must not sample the image it is writing.
        self.world_materials.as_mut()?.update_reflection_modes(
            &self.queue,
            None,
            false,
            false,
            true,
        );
        self.capture_pipeline.as_mut()?.upload_clipped_camera(
            &self.queue,
            capture.view_projection,
            capture.eye,
            capture.clip_plane,
        );
        self.decal_reflection_pipeline.as_mut()?.upload_camera(
            &self.queue,
            super::world::CameraUniform::new(capture.view_projection, capture.eye)
                .with_clip_plane(capture.clip_plane),
            self.environment.as_ref()?.uploaded_uniform(),
        );
        Some(capture_frame)
    }

    /// Render one planar view using its own order, then submit before the main
    /// view reuses the character index buffers.
    fn encode_planar_capture(
        &mut self,
        frame: &super::world::WorldFrame,
        plane_index: usize,
    ) -> bool {
        let Some(capture_frame) = self.prepare_planar_capture(frame, plane_index) else {
            return false;
        };
        let (
            Some(capture_pipeline),
            Some(capture_decal_pipeline),
            Some(planar),
            Some(environment),
            Some(capture_materials),
            Some(world),
            Some(textures),
        ) = (
            self.capture_pipeline.as_ref(),
            self.decal_reflection_pipeline.as_ref(),
            self.reflection_targets.planar(),
            self.environment.as_ref(),
            self.world_materials.as_ref(),
            self.world.as_ref(),
            self.world_textures.as_ref(),
        )
        else {
            return false;
        };
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-wgpu-planar-capture"),
            });
        if let Some(characters) = self.world_characters.as_mut() {
            characters.encode_blend_poses(&mut encoder);
        }
        let checkpoint = self.gpu_timer.pass_checkpoint();
        let pass_draws;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("places-wgpu-planar"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: planar.view(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR_COLOR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: planar.depth_view(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: self.gpu_timer.pass_writes("planar"),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let (Some(sky), Some(sky_pipeline)) = (self.sky.as_ref(), self.sky_pipeline.as_ref())
            {
                sky_pipeline.encode_scene(&mut pass, sky, self.filtering);
            }
            let inputs = super::world::WorldEncodeInputs {
                refraction: false,
                geometry: world,
                textures,
                materials: capture_materials,
                environment: environment.capture_bind_group(),
                props: self.world_props.as_ref(),
                dynamic: self.world_dynamic.as_ref(),
                characters: self.world_characters.as_ref(),
                capture_plane: Some(plane_index),
                filtering: self.filtering,
                frame: &capture_frame,
                cull: self.culling,
            };
            let mut capture_draws = capture_pipeline.encode_opaque(&mut pass, inputs);
            // Planar captures include the scene's decals.
            self.encode_decals(
                &mut pass,
                Some(capture_decal_pipeline),
                &capture_frame,
                &mut capture_draws,
            );
            capture_draws.absorb(capture_pipeline.encode_transparency(&mut pass, inputs, false));
            pass_draws = capture_draws
                .draw_calls
                .saturating_add(usize::from(self.sky.is_some()));
        }
        self.gpu_timer.record_pass_draws(checkpoint, pass_draws);
        let _submission = self.queue.submit([encoder.finish()]);
        self.reflection_passes = self.reflection_passes.saturating_add(1);
        true
    }

    /// Records one frame's world submission into the neutral counters.
    fn record_render_stats(&mut self, totals: WorldDrawTotals, frame: &super::world::WorldFrame) {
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
        if let Some(texture) = self.pending_frame.take() {
            let trace_started = render_trace_start(self.animation_seconds);
            self.queue.present(texture);
            let trace_presented = trace_started.map(|_| std::time::Instant::now());
            self.poll_device();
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
        let atlas = self.lightmaps.stats();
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
                "quality": self.installed_quality.name(), "lightmaps": self.installed_lightmaps.name(),
                "filtering": self.filtering.name(), "reflection_enabled": self.reflections_enabled,
                "lightmaps_resident": self.lightmaps_resident,
                "flashlight_shadow_edge": self.flashlight_shadow.as_ref().map(|shadow| shadow.edge),
                "atlas": {"pages": atlas.pages, "page_edge": atlas.page_edge,
                    "charts": atlas.charts, "chart_texels": atlas.chart_texels,
                    "bytes": atlas.resident_bytes, "format": "Rgba16Float irradiance+signed moment"},
                "reflection_probes": probes, "active_probe": self.active_probe,
                "active_plane": self.active_plane, "planar_passes_this_frame": self.reflection_passes, "planar_resident": self.reflection_targets.planar().is_some(),
                "lighting_uniform": uniform.map(|value| serde_json::json!({
                    "light_scale": value.light_scale, "lightmap_enabled": value.lightmap_enabled,
                    "page_count": value.lightmap_page_count, "switchable_word": value.lightmap_switchable,
                    "fog_density": value.fog_density, "fog_region_count": value.fog_region_count})),
                "world": world, "props": props, "dynamic": dynamic, "characters": characters, "pistol_view_lighting": self.pistol_view_lighting_diagnostic(),
                "irradiance_field": self.dynamic_field.as_ref().map(|field| serde_json::json!({
                    "slots": field.probes.len(), "valid": field.probes.iter().filter(|p| p.is_valid()).count(),
                    "cell_m": field.cell_m, "dims": field.dims,
                    "selected_source_indices": field.runtime_direct_lights(),
                    "selected_direct_sidecar": field.local_direct.is_some(),
                    "serialized_bytes": field.write().ok().map(|bytes| bytes.len()),
                    "native_marker_stride": field.probes.len().div_ceil(2048).max(1),
                })),
                "runtime_visibility_scene": self.dynamic_transport.is_some(),
                "real_character_self_shadows": self.real_character_self_shadows,
                "posed_self_visibility": {"nodes":self.static_visibility.posed.node_count,"triangles":self.static_visibility.posed.triangle_count,"generation":self.static_visibility.posed.generation,"ambient_vertices":self.static_visibility.posed.ambient.vertex_count(),"ambient_device_bytes":self.static_visibility.posed.ambient.device_bytes(),"error":self.static_visibility.posed.error},
                "movable_visibility": self.dynamic_visibility.stats(),
                "movable_visibility_error": self.dynamic_visibility_error,
                "contact_subjects": self.contact_shadow_count,
                "contact_uniforms": self.contact_shadows.get(..self.contact_shadow_count).unwrap_or(&[]).iter().map(|shadow| serde_json::json!({"position_floor":shadow.position_floor,"radius_height":shadow.radius_height,"incoming":shadow.incoming,"receiver_plane":shadow.receiver_plane})).collect::<Vec<_>>(),
                "contact_shadows": self.contact_shadows.get(..self.contact_shadow_count).unwrap_or(&[]).iter().map(|shadow| shadow.position_floor).collect::<Vec<_>>(),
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
            "unavailable": {"decomposition": "direct/indirect/filter/fill remain offline solver exports",
                "shadow_ao": "no standalone payload", "metallic": "no material shader input",
                "charts": "atlas grid has no true chart ID/boundary/seam metadata",
                "probe_field": "native prepared-position provider; bounded markers and actual accepted contributor links"},
        });
        logging::info(format!("[visual-diagnostic] {receipt}"));
    }

    /// Reports a selected entity only on the explicit capture path:
    /// `PLACES_ENTITY_LIGHT_TRACE=all`, an instance id, or a model path.
    fn trace_entity_lighting(&self, selector: &str) {
        for (slot, object) in self.dynamic.objects().iter().enumerate() {
            let name = format!("{:?}", object.id());
            if selector != "all" && selector != name && selector != object.mesh().model_path {
                continue;
            }
            let uniform = self
                .world_dynamic
                .as_ref()
                .and_then(|gpu| gpu.diagnostic_uniform(slot));
            #[cfg(feature = "visual-diagnostics")]
            if let Some(lighting) = self.dynamic_lighting.as_ref().filter(|_| object.visible()) {
                let full = object.diagnostic_spatial_lighting(
                    lighting,
                    self.dynamic_field.as_deref(),
                    self.dynamic_transport.as_deref(),
                    self.dynamic_transport
                        .as_ref()
                        .filter(|_| self.dynamic_visibility_error.is_none())
                        .map(|_| &self.dynamic_visibility),
                );
                logging::info(format!(
                    "[entity-light-verify] {name} matches={}",
                    object.spatial_lighting() == full.as_deref()
                ));
            }
            self.trace_lighting_sample(
                &name,
                &format!("dynamic:{}", object.mesh().model_path),
                object.transform(),
                object.lighting_probe_position().to_array(),
                uniform,
            );
        }
        let entries = self
            .characters
            .characters()
            .iter()
            .enumerate()
            .map(|(slot, c)| (Some(slot), c))
            .chain(
                self.characters
                    .runtime_characters()
                    .iter()
                    .map(|c| (None, c)),
            );
        for (slot, character) in entries {
            let name = character.instance_id().unwrap_or("unnamed");
            if selector != "all" && selector != name && selector != character.asset().model_path {
                continue;
            }
            let uniform = self
                .world_characters
                .as_ref()
                .and_then(|gpu| gpu.diagnostic_uniform(name, slot));
            #[cfg(feature = "visual-diagnostics")]
            if character.casts_flashlight_shadow() {
                self.trace_spatial_verification(
                    name,
                    character.lighting_bounds(),
                    character.transform(),
                    None,
                    character.spatial_lighting(),
                );
            }
            self.trace_lighting_sample(
                name,
                &format!("character:{}", character.asset().model_path),
                character.transform(),
                character.lighting_sample_position(),
                uniform,
            );
        }
    }

    /// Capture-only verification; ordinary timing and rendering never invoke it.
    #[cfg(feature = "visual-diagnostics")]
    fn trace_spatial_verification(
        &self,
        name: &str,
        bounds: crate::engine::spatial::Aabb,
        model: glam::Mat4,
        receiver: Option<crate::engine::render::common::dynamic::DynamicId>,
        cached: Option<&crate::engine::render::common::light_transport::EntitySpatialLighting>,
    ) {
        let Some(lighting) = self.dynamic_lighting.as_ref() else {
            return;
        };
        let full = crate::engine::render::common::light_transport::entity_spatial_lighting_cached(
            lighting,
            self.dynamic_field.as_deref(),
            bounds,
            model,
            self.dynamic_transport.as_deref(),
            crate::engine::render::common::light_transport::EntityVisibility {
                dynamic: self
                    .dynamic_transport
                    .as_ref()
                    .filter(|_| self.dynamic_visibility_error.is_none())
                    .map(|_| self.dynamic_visibility.as_entity_occluders()),
                receiver,
            },
            None,
        );
        logging::info(format!(
            "[entity-light-verify] {name} matches={}",
            cached == full.as_deref()
        ));
    }

    fn trace_lighting_sample(
        &self,
        name: &str,
        path: &str,
        transform: glam::Mat4,
        position: [f32; 3],
        uniform: Option<&EnvironmentUniform>,
    ) {
        let Some(lighting) = self.dynamic_lighting.as_ref() else {
            return;
        };
        let room = lighting
            .room_index_at_height(position[0], position[1], position[2])
            .filter(|r| lighting.probe_region_at(*r, position).is_some());
        let sample = crate::engine::render::common::light_transport::entity_lighting(
            lighting,
            self.dynamic_field.as_deref(),
            position,
        );
        let candidates = room.and_then(|_| {
            self.dynamic_field.as_ref().map(|field| {
                field.sample_diagnostics_with_rooms(position, None, |p, label| {
                    lighting.labelled_probe_visible_from(position, p, label)
                })
            })
        });
        let cell = self.dynamic_field.as_ref().map(|field| {
            std::array::from_fn::<_, 3, _>(|axis| {
                ((position.get(axis).copied().unwrap_or(0.0)
                    - field.min.get(axis).copied().unwrap_or(0.0))
                    / field.cell_m
                    - 0.5)
                    .floor()
            })
        });
        let region = room.and_then(|r| lighting.probe_region_at(r, position));
        let uploaded = uniform.map(|u| (u.entity_irradiance, u.entity_moment, u.light_scale));
        let spatial = uniform.map(|u| serde_json::json!({
            "enabled": u.entity_bounds_min[3] > 0.5,
            "bounds_min": u.entity_bounds_min, "bounds_extent": u.entity_bounds_extent,
            "anchors": u.entity_anchors.iter().map(|anchor| serde_json::json!({
                "residual_irradiance_validity": anchor.irradiance, "residual_moment": anchor.moment,
                "tap_visibility": anchor.visibility, "attenuation": anchor.attenuation,
            })).collect::<Vec<_>>(),
            "sources": u.entity_direct.iter().map(|source| serde_json::json!({
                "position_range": source.position_range, "color_strength": source.color_strength,
                "extent_falloff": source.extent_falloff, "taps": source.taps,
            })).collect::<Vec<_>>(),
        }));
        let normals = [
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
        ];
        let directional = sample.prepared.map(|t| normals.map(|n| (n, t.light_at(n))));
        logging::info(format!(
            "[entity-light] name={name} path={path} map={:?} graphics={:?} transform={transform:?} sample_position={position:?} cell={cell:?} room={room:?} region={region:?} sample={sample:?} candidates={candidates:?} uploaded_energy_moment_scale={uploaded:?} pre_tonemap_normal_samples={directional:?}",
            self.level_id,
            self.graphics_applied.spec()
        ));
        logging::info(format!(
            "[entity-spatial] {}",
            serde_json::json!({
                "name": name, "path": path, "position": position,
                "centre_trace_meaning": "combined legacy probe at bounds centre; not final spatial shader response",
                "always_on_source_indices": self.dynamic_field.as_ref().map(|f| f.runtime_direct_lights()),
                "source_order_meaning": "always-on selected IDs, then unique prepared switchable IDs; disabled slots retain identity with zero descriptor",
                "uniform_bytes": std::mem::size_of::<EnvironmentUniform>(),
                "spatial": spatial,
            })
        ));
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
    fn flush_posed_ambient(&mut self, timed: bool) {
        if !self.static_visibility.posed.ambient.pending()
            && !self.static_visibility.posed.depth.pending()
        {
            return;
        }
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-posed-ambient"),
            });
        let writes = if timed && self.static_visibility.posed.ambient.pending() {
            self.gpu_timer.compute_writes("posed-ambient")
        } else {
            None
        };
        self.static_visibility
            .posed
            .ambient
            .encode(&mut encoder, &self.queue, writes);
        let depth_writes = if timed && self.static_visibility.posed.depth.pending() {
            self.gpu_timer.pass_writes("posed-practical-depth")
        } else {
            None
        };
        self.static_visibility
            .posed
            .depth
            .encode(&mut encoder, depth_writes.as_ref());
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
        self.flush_posed_ambient(false);
        self.trace_posed_ambient();
    }

    pub fn capture_default_framebuffer(
        &mut self,
    ) -> Result<crate::engine::loader::RawImage, String> {
        self.validate_capture_device()?;
        self.prepare_capture_ambient();
        if self.startup_pipelines.is_some() {
            return self.capture_startup_frame();
        }
        if self.frozen_transition.is_some() {
            return self.capture_transition_frame();
        }
        if let Ok(selector) = std::env::var("PLACES_ENTITY_LIGHT_TRACE") {
            self.trace_entity_lighting(&selector);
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
        let timer = timing.then_some(&self.gpu_timer);
        let capture_totals =
            self.encode_frame_into(&mut encoder, || view.clone(), frame, timer, None);
        let _submission = self.queue.submit([encoder.finish()]);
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

    /// Recreates the probe targets for `quality` and re-captures them.
    ///
    /// The offline compiler calls this after installing a world at Full to
    /// produce the Medium captures from the same prepared scene.
    ///
    /// # Errors
    ///
    /// Returns a GPU error if allocating or rendering the probe faces fails.
    pub fn reprepare_reflection_probes(
        &mut self,
        quality: ReflectionQuality,
    ) -> Result<(), String> {
        self.check_probe_capture_device()?;
        let device = self.device.clone();
        let device_lost = Arc::clone(&self.device_lost);
        with_probe_capture_errors(&device, &device_lost, || {
            self.apply_reflection_targets(quality);
            self.bake_reflection_probes();
            self.check_upload_device()
        })
    }

    pub(crate) fn check_probe_capture_device(&self) -> Result<(), String> {
        if let Some(error) = &self.fatal {
            return Err(error.clone());
        }
        check_offline_probe_device(&self.device, &self.device_lost)
    }

    fn profile_probe_queue(&mut self) -> bool {
        let result = poll_offline_capture(
            &self.device,
            wgpu::wgt::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(30)),
            },
        );
        if let Err(error) = result
            && !self.check_device_lost()
        {
            self.mark_fatal(format!(
                "could not drain the reflection capture queue: {error}"
            ));
        }
        !self.check_device_lost()
    }

    pub(crate) fn read_back_prefiltered_probes(
        &self,
    ) -> Result<(wgpu::Backend, super::super::PrefilteredProbes), String> {
        self.check_probe_capture_device()?;
        let filtered = with_probe_capture_errors(&self.device, &self.device_lost, || {
            super::probe_prefilter::prefilter(
                &self.device,
                &self.queue,
                self.reflection_targets.probes(),
                &self.probe_prefilter_pipeline,
            )
        })?;
        Ok((self.adapter_info.backend, filtered))
    }

    /// Reads every resident probe cubemap back as RGBA16F faces.
    ///
    /// # Errors
    ///
    /// Returns an error when a face buffer cannot be mapped or read.
    pub fn read_back_probe_faces(
        &self,
    ) -> Result<Vec<super::reflections::ProbeFaceReadback>, String> {
        self.check_probe_capture_device()?;
        with_probe_capture_errors(&self.device, &self.device_lost, || {
            self.reflection_targets
                .probes()
                .iter()
                .map(|probe| {
                    let face_size = probe.face_size;
                    let faces = read_back_cube_faces(
                        &self.device,
                        &self.queue,
                        probe.texture(),
                        face_size,
                        0,
                    )?;
                    Ok(super::reflections::ProbeFaceReadback {
                        position: probe.position,
                        face_size,
                        faces,
                    })
                })
                .collect()
        })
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
        if let Err(error) = self.device.poll(wgpu::PollType::Poll) {
            logging::warn_once("wgpu-poll", format!("[wgpu] device poll failed: {error}"));
        }
        if !self.check_device_lost() {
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
            "runtime_item_sheet_holds": self.runtime_item_sheets.len(),
            "pending_item_sheet_holds": self.prepared_install.as_ref().and_then(|pending|pending.item_sheets.as_ref()).map_or(0,Vec::len),
            "pending_texture_cache": self.prepared_install.as_ref().map(|pending| pending.textures.diagnostic_retention()),
            "post_attachment_texel_bytes": self.post.as_ref().map_or(0, PostProcess::attachment_bytes),
            "tool_depth_texel_bytes": self.retained_tool_depth_bytes(),
            "frozen_frame_texel_bytes": self.retained_frozen_bytes(),
            "post_retiring": self.post_retiring,
            "planar_live_bytes": self.live_planar_bytes(),
            "planar_retiring_bytes": self.retiring_planar_bytes,
            "runtime_image_extra_bytes": self.textures.runtime_extra_bytes(),
            "refraction": self.refraction_diagnostics(),
            "water": self.water_diagnostics(),
            "atlas_texel_bytes": self.lightmaps.stats().resident_bytes,
            "atlas_upload": self.lightmaps.stats(),
            "prop_geometry": self.world_props.as_ref().map(|props| serde_json::json!({"vertex_bytes":props.stats().vertex_bytes,"index_bytes":props.stats().index_bytes,"independent_lighting_instance_bytes":props.stats().lighting_instance_bytes,"canonical_meshes":props.stats().canonical_meshes,"canonical_instances":props.stats().canonical_instances,"buffer_requested_bytes":props.geometry_buffer_bytes(),"layout":"canonical shape plus independent placement lighting; compatible automatic instances; individual fallback buffers"})),
            "transparency_sort_scratch_bytes": {"scene":self.scene_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes), "emission":self.emissive_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes), "capture":self.capture_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes)},
            "dynamic_uv_receiver_samples": self.world_dynamic.as_ref().map(super::dynamic::WgpuDynamic::uv_receiver_samples), "character_geometry": self.world_characters.as_ref().map(|characters|serde_json::json!({"vertex_bytes":characters.stats().vertex_bytes,"index_bytes":characters.stats().index_bytes,"characters":characters.stats().characters,"shared_models":characters.stats().meshes,"transparency_cpu_bytes":characters.transparency_cpu_bytes(),"blend_batch_cpu_bytes":characters.blend_batch_cpu_bytes(),"blend_batch_gpu_bytes":characters.blend_batch_gpu_bytes(),"receiver_preparation":characters.receiver_preparation_diagnostics()})),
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

fn with_probe_capture_errors<T>(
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
    check_offline_probe_device(device, device_lost)?;
    if let Some(error) = validation_error.or(driver_error).or(memory_error) {
        return Err(format!("GPU reflection probe capture failed: {error}"));
    }
    result
}

fn check_offline_probe_device(
    device: &wgpu::Device,
    device_lost: &OnceLock<String>,
) -> Result<(), String> {
    if let Some(reason) = device_lost.get() {
        return Err(format!("wgpu device lost ({reason})"));
    }
    device
        .as_core()
        .ok_or("offline capture requires a native wgpu device")?
        .check_is_valid()
        .map_err(|error| error.to_string())
}

/// The top mip level the shader may select for the installed probes.
///
/// The packaged chain's highest level when the resident face size has a
/// capture; zero when the probes are live-baked or no chain matches, which
/// keeps the shader's two-tap rough fallback.
fn packaged_probe_max_mip(
    captures: Option<&crate::engine::package::world::ProbeCaptures>,
    resident_face_size: Option<u32>,
) -> u32 {
    let (Some(probe_captures), Some(face_size)) = (captures, resident_face_size) else {
        return 0;
    };
    probe_captures
        .for_face_size(face_size)
        .map_or(0, |capture| capture.levels.saturating_sub(1))
}

/// Writes one packaged probe's mip chain into its resident cubemap.
///
/// Returns the number of levels written. Every level must carry six faces of
/// its halved edge; a malformed chain is an error rather than a partial silent
/// upload.
fn upload_probe_chain(
    probe: &ProbeCube,
    queue: &wgpu::Queue,
    chain: &[[Vec<u8>; 6]],
) -> Result<u32, String> {
    if chain.is_empty() {
        return Err("packaged probe chain has no levels".to_string());
    }
    for (level, faces) in chain.iter().enumerate() {
        let level_u32 = u32::try_from(level)
            .map_err(|error| format!("probe mip level is too large: {error}"))?;
        let Some(edge) = probe_mip_edge(probe.face_size, level_u32) else {
            return Err(format!(
                "probe chain has level {level}, past the {}-texel base",
                probe.face_size
            ));
        };
        if level_u32 >= probe.mip_levels {
            return Err(format!(
                "the resident probe has no mip level {level} for the payload"
            ));
        }
        let expected = usize::try_from(edge)
            .unwrap_or(usize::MAX)
            .saturating_mul(usize::try_from(edge).unwrap_or(usize::MAX))
            .saturating_mul(8);
        for (face, data) in faces.iter().enumerate() {
            if data.len() != expected {
                return Err(format!(
                    "probe level {level} face {face} holds {} bytes, expected {expected}",
                    data.len()
                ));
            }
            probe.write_face(queue, level_u32, face, data);
        }
    }
    u32::try_from(chain.len()).map_err(|error| format!("probe chain is too long: {error}"))
}

/// The immutable alternate bank shares images and yields between upload families.
struct StaticBankUpload {
    state: Arc<crate::engine::render::common::level_build::StaticLightState>,
    geometry: Option<super::world::WorldUpload>,
    world: Option<WgpuWorldGeometry>,
    textures: Option<WorldTextures>,
    materials: Option<WorldMaterials>,
    props: Option<PropUpload>,
    prop_cursor: usize,
}

impl WgpuRenderer {
    fn upload_static_world_step(&self, pending: &mut PreparedInstall) {
        if pending.static_upload.is_none() {
            let Some(state) = pending.build.static_light_off.as_ref() else {
                pending.phase = UploadPhase::Caustics;
                return;
            };
            pending.static_upload = Some(StaticBankUpload {
                state: Arc::clone(state),
                geometry: pending.static_geometry.take(),
                world: None,
                textures: None,
                materials: None,
                props: None,
                prop_cursor: 0,
            });
        }
        let Some(bank) = pending.static_upload.as_mut() else {
            return;
        };
        if bank.geometry.is_none() {
            bank.geometry = Some(super::world::WorldUpload::new(
                &bank.state.mesh,
                &pending.materials,
                self.editor_ui,
            ));
            return;
        }
        let visibility = pending.uv_transport.as_deref().map(|scene| {
            crate::engine::lighting::ultraviolet::BlacklightVisibility {
                sources: &pending.blacklights,
                scene,
                dynamic: None,
            }
        });
        if bank.geometry.as_mut().is_some_and(|geometry| {
            geometry.advance(
                &self.device,
                &self.queue,
                visibility,
                Some((&pending.loaded.level, &pending.loaded.materials)),
            )
        }) {
            bank.world = bank.geometry.take().map(super::world::WorldUpload::finish);
            pending.phase = UploadPhase::StaticTextures;
        }
    }

    fn upload_static_textures_step(&self, pending: &mut PreparedInstall) {
        if let Some(bank) = &mut pending.static_upload
            && let Some(world) = &bank.world
        {
            bank.textures = Some(WorldTextures::resolve(
                &mut pending.textures,
                &self.device,
                &self.queue,
                world.draws(),
                &pending.materials,
                &pending.loaded.materials,
                &pending.fixture_sheets,
                pending.graphics.quality,
            ));
        }
        pending.phase = UploadPhase::StaticMaterials;
    }

    fn upload_static_materials_step(&self, pending: &mut PreparedInstall) {
        let animations = Self::resolve_animations(&pending.loaded.level, &pending.loaded.materials);
        let reflections: Vec<_> = pending
            .loaded
            .materials
            .entries()
            .iter()
            .map(|entry| entry.reflection)
            .collect();
        let routing = routing_from_mesh(&pending.build.mesh, &reflections, reflections.len());
        if let Some(bank) = &mut pending.static_upload
            && let Some(world) = &bank.world
        {
            bank.materials = Some(WorldMaterials::resolve(
                &self.device,
                &self.queue,
                &mut pending.textures,
                &self.material_layout,
                WorldMaterialInputs {
                    editor_cutaway: self.editor_ui,
                    draws: world.draws(),
                    materials: &pending.materials,
                    table: &pending.loaded.materials,
                    level: pending.graphics.quality,
                    lighting: pending.graphics.lighting_quality,
                    animations: &animations.materials,
                    fixture_animations: &animations.fixtures,
                    routing: &routing,
                },
            ));
            bank.props = Some(PropUpload::new(
                pending.characters.claimed_models(),
                pending.graphics.quality,
                pending.graphics.lighting_quality,
                &bank.state.batches,
            ));
        }
        pending.phase = UploadPhase::StaticProps;
    }

    fn upload_static_props_step(&self, pending: &mut PreparedInstall) {
        let Some(bank) = &mut pending.static_upload else {
            return;
        };
        let began = std::time::Instant::now();
        if let Some(props) = bank.props.as_mut() {
            props.begin_step(began);
        }
        while let Some(batch) = bank.state.batches.get(bank.prop_cursor) {
            if let Some(props) = &mut bank.props {
                let visibility = pending.uv_transport.as_deref().map(|scene| {
                    crate::engine::lighting::ultraviolet::BlacklightVisibility {
                        sources: &pending.blacklights,
                        scene,
                        dynamic: None,
                    }
                });
                let result = props.advance_batch_with_blacklight(
                    &self.device,
                    &self.queue,
                    &mut pending.textures,
                    &self.material_layout,
                    batch,
                    visibility,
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
            bank.prop_cursor = bank.prop_cursor.saturating_add(1);
            if began.elapsed() >= std::time::Duration::from_millis(4) {
                break;
            }
        }
        if bank.prop_cursor >= bank.state.batches.len() {
            pending.phase = UploadPhase::StaticDecals;
        }
    }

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
            if let Some(other) = pending
                .uploaded_static_bank
                .as_ref()
                .and_then(|bank| bank.decals.as_ref())
            {
                upload.reuse_sheets(other);
            }
            match upload.advance(
                &self.device,
                &self.queue,
                &mut pending.textures,
                pending.graphics.quality,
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

    fn upload_static_decals_step(&self, pending: &mut PreparedInstall) {
        if let Some(bank) = pending.static_upload.as_ref() {
            if self.decal_pipeline.is_some() {
                if pending.static_decal_upload.is_none() {
                    pending.static_decal_upload = Some(super::decals::DecalUpload::prepare(
                        &pending.loaded,
                        &bank.state.mesh,
                    ));
                }
                if let Some(upload) = pending.static_decal_upload.as_mut() {
                    match upload.advance(
                        &self.device,
                        &self.queue,
                        &mut pending.textures,
                        pending.graphics.quality,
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
            }
        } else {
            return;
        }
        let decals = pending
            .static_decal_upload
            .take()
            .map(super::decals::DecalUpload::finish);
        let Some(bank) = pending.static_upload.take() else {
            return;
        };
        let (Some(world), Some(textures), Some(materials), Some(props)) =
            (bank.world, bank.textures, bank.materials, bank.props)
        else {
            pending.upload_error = Some("Incomplete alternate Static GPU preparation".into());
            return;
        };
        pending.uploaded_static_bank = Some(StaticLightBank {
            fixtures: bank.state.fixtures.clone(),
            off_active: false,
            world: Some(world),
            props: Some(props.finish()),
            textures: Some(textures),
            materials: Some(materials),
            decals,
        });
        pending.phase = UploadPhase::Caustics;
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

    fn poll_character_pipeline(&mut self, blend: bool) -> Result<bool, String> {
        if self.character_skin_pipeline.is_none() {
            self.character_skin_pipeline = self
                .world_characters
                .as_ref()
                .and_then(WgpuCharacters::prepared_pipeline);
        }
        if let Some(job) = &self.character_pipeline_job {
            match job.receive.try_recv() {
                Ok(prepared) => {
                    self.character_skin_pipeline = Some(prepared.skin);
                    for pipeline in [
                        &mut self.world_pipeline,
                        &mut self.scene_pipeline,
                        &mut self.emissive_pipeline,
                        &mut self.capture_pipeline,
                    ]
                    .into_iter()
                    .flatten()
                    {
                        for shaders in &prepared.blend {
                            pipeline.install_character_blend(shaders);
                        }
                    }
                    // Dropping joins this owner; no detached compilation outlives the device.
                    drop(self.character_pipeline_job.take());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(false),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err("Character pipeline preparation stopped".into());
                }
            }
        }
        let preparations = self.character_blend_preparations(blend);
        if self.character_skin_pipeline.is_some() && preparations.is_empty() {
            return Ok(true);
        }
        self.character_pipeline_job = Some(startup::CharacterPipelineWorker::start(
            self.device.clone(),
            self.character_skin_pipeline.clone(),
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
        quality: QualityLevel,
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
        quality: QualityLevel,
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
        pending: &mut PreparedInstall,
        sources: &mut Vec<super::texture::TextureSource>,
    ) {
        let quality = pending.graphics.quality;
        let catalog = &pending.loaded.catalog;
        let mut model_paths: Vec<String> = pending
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
            })
            .collect();
        if !pending.loaded.level.elevators.is_empty() {
            model_paths.extend(
                crate::engine::elevator::MODEL_IDS
                    .into_iter()
                    .filter_map(|id| catalog.get(id).model),
            );
        }
        if !crate::engine::electrical_panel::Panel::resolve(&pending.loaded.level).is_empty() {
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
                pending.item_image_ids.extend(
                    sheets
                        .iter()
                        .filter(|source| source.key.class == TextureClass::Prop)
                        .map(|source| Arc::as_ptr(&source.image).addr()),
                );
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
        let quality = pending.graphics.quality;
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
        let quality = pending.graphics.quality;
        let mut sources = Vec::new();
        self.append_character_sources(pending, &mut sources);
        for def in &pending.loaded.level.doors {
            if let Some(models) = crate::engine::render::common::doors::build_door_models(
                def,
                &pending.loaded.materials,
                pending.loaded.level.door_frame(def),
            ) {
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
        }
        Self::append_runtime_item_sources(pending, &mut sources);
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
        let effects = EffectScene::build(&pending.loaded.level, &pending.loaded.materials);
        for material in effects.textures() {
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
        sources.into()
    }

    /// False means every sky request has settled (including optional failures).
    fn upload_sky_step(&self, pending: &mut PreparedInstall) -> bool {
        if let Some(plan) = pending.sky_plan.as_ref() {
            while let Some(source) = plan.sources.get(pending.sky_cursor) {
                if let Some(texture) = pending.textures.prepared_texture(&source.key) {
                    if let Err(error) = pending
                        .auxiliary_texture_budget
                        .charge(&source.key, texture.meta().resident_bytes)
                    {
                        pending.upload_error = Some(error);
                        return true;
                    }
                    pending.sky_cursor = pending.sky_cursor.saturating_add(1);
                    continue;
                }
                match super::texture::TextureJob::start_sky(
                    source.clone(),
                    self.device.limits().max_texture_dimension_2d,
                ) {
                    Ok(Some(job)) => {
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

    fn prepare_character_pipelines(&mut self, pending: &PreparedInstall) -> Result<bool, String> {
        let retained =
            self.retains_playback(pending) && !self.characters.runtime_characters().is_empty();
        if pending.characters.is_empty() && !retained {
            return Ok(true);
        }
        let blend = super::character::blend::preparation_needed(&pending.characters)
            || (retained && super::character::blend::preparation_needed(&self.characters));
        self.poll_character_pipeline(blend)
    }

    fn upload_auxiliary_step(&mut self, pending: &mut PreparedInstall) {
        if pending.auxiliary_sources.is_none() {
            // Reuse the existing immutable shader worker while fitted sheets
            // are prepared/uploaded. It owns no map and never uploads a world.
            if let Err(error) = self.prepare_character_pipelines(pending) {
                pending.upload_error = Some(error);
                return;
            }
            pending.auxiliary_sources = Some(self.auxiliary_texture_sources(pending));
            return;
        }
        if self.advance_texture_job(pending) {
            return;
        }
        let Some(sources) = pending.auxiliary_sources.as_mut() else {
            return;
        };
        while sources.front().is_some_and(|source| {
            pending
                .textures
                .upload_is_cached(&source.key, source.origin)
        }) {
            let Some(source) = sources.pop_front() else {
                break;
            };
            if pending.auxiliary_images.contains(&source.key) {
                let edge = super::texture::texture_edge(
                    &source.image,
                    source.key.level,
                    source.key.class,
                    self.device.limits().max_texture_dimension_2d,
                );
                let bytes = super::texture::ultra_chain_bytes(&source.image, edge);
                if let Err(error) = pending.auxiliary_texture_budget.charge(&source.key, bytes) {
                    pending.upload_error = Some(error);
                    return;
                }
                pending
                    .textures
                    .allow_auxiliary(&source.key, source.origin, bytes);
            }
            if pending
                .item_image_ids
                .contains(&Arc::as_ptr(&source.image).addr())
                && let Some(holds) = pending.item_sheets.as_mut()
                && let Some(texture) = pending.textures.prepared_texture(&source.key)
            {
                holds.push(texture);
            }
        }
        if sources.is_empty() {
            if self.upload_sky_step(pending) {
                return;
            }
            match self.prepare_character_pipelines(pending) {
                Ok(true) => pending.phase = UploadPhase::Props,
                Ok(false) => {}
                Err(error) => pending.upload_error = Some(error),
            }
            return;
        }
        let max_batch = if pending.graphics.quality == QualityLevel::Ultra {
            1
        } else {
            2
        };
        let count = sources.len().min(max_batch);
        let batch = sources.iter().take(count).cloned().collect();
        match super::texture::TextureJob::start(
            batch,
            self.device.limits().max_texture_dimension_2d,
        ) {
            Ok(Some(job)) => {
                pending.texture_job = Some(job);
                for _ in 0..count {
                    drop(sources.pop_front());
                }
            }
            Ok(None) => {}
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
