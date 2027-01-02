//! Native device and surface lifecycle, transactional installation and frame encoding.
//!
//! The backend keeps the displayed scene alive while preparing a replacement.
//! Installation admits geometry and lighting together, then publishes the
//! complete candidate. Each frame synchronizes moving geometry, sources and
//! cached visibility before direct, diffuse, reflection and presentation work.
//! Device loss, resize and scene teardown share the same resource owners.

mod budget;
mod captures;
mod device;
mod diagnostics;
mod dynamic;
mod install;
mod menu;
mod passes;
mod runtime_models;
mod scene_lighting;
mod startup;
mod tool_view;
mod upload;

use super::character::WgpuCharacters;
use super::decals::{DecalPipeline, WgpuDecals};
use super::dynamic::{GeometryUpload, WgpuDynamic};
use super::effects::{EffectsPipeline, WgpuEffects};
use super::environment::EnvironmentBindings;
use super::gpu_timing::GpuTimer;
use super::lighting::receiver_history;
use super::material::WorldMaterials;
use super::postprocess::PostProcess;
use super::props::WgpuProps;
use super::reflections::ReflectionTargets;
use super::sky::{SkyPipeline, WgpuSky};
use super::texture::{TextureCache, TextureFiltering};
use super::ui::UiRenderer;
use super::world::{BeamUniform, WgpuWorldGeometry, WorldPipeline, WorldTextures};
use crate::engine::lighting::flashlight::PosedVisibilityCache;
use crate::engine::lighting::reflections::refresh::PoolCapture;
use crate::engine::logging;
use crate::engine::quality::{
    AntiAliasing, GraphicsSpec, QualityLevel, ReflectionQuality, RenderScale, TextureQuality,
};
use crate::engine::render::RenderCamera;
use crate::engine::render::cpu::Vertex;
use crate::engine::render::cpu::atmosphere::LevelFog;
use crate::engine::render::cpu::character::CharacterScene;
use crate::engine::render::cpu::dynamic::DynamicScene;
use crate::engine::render::cpu::dynamic_visibility::DynamicVisibility;
use crate::engine::render::cpu::effects::EffectScene;
use crate::engine::render::cpu::level_build::{GraphicsTransition, LevelBuild};
use crate::engine::render::cpu::reflections::Reflections;
use crate::engine::render::cpu::stats::{LevelBuildStats, RenderStats};
use crate::engine::render::cpu::view::DrawableSize;
use device::{Acquired, DepthTarget};
#[cfg(feature = "visual-diagnostics")]
use diagnostics::GpuResourceTrace;
use diagnostics::{present_trace_finish, presentation_only_benchmark, render_trace_start};
use dynamic::{DoorDraw, DoorSources};
use install::PreparedInstall;
use runtime_models::RuntimeObject;
use scene_lighting::{LevelEmissionAnimations, SwitchableLight};
use sdl3::video::Window;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

pub(in crate::engine::render) use budget::MapGpuPlan;
pub(in crate::engine::render) use install::PreparedDraws;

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
    flashlight: Option<crate::engine::render::cpu::Flashlight>,
    remote_flashlight: Option<crate::engine::render::cpu::Flashlight>,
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
    /// without the engine ever naming a [`DynamicId`](crate::engine::render::DynamicId).
    /// A level change or demo respawn clears these keys together with the
    /// objects they identify.
    runtime_objects: HashMap<u64, RuntimeObject>,
    /// The installed level's doors: their placement and code-built models.
    /// Built at level install, consumed by [`Self::spawn_doors`] whenever the
    /// neutral scene is cleared (a level change or a demo respawn).
    door_sources: DoorSources,
    /// The live dynamic objects one door draws: its static frame and its leaf.
    door_objects: Vec<DoorDraw>,
    elevator_draws: crate::engine::render::cpu::elevators::Draws,
    electrical_panel_draws: crate::engine::render::cpu::electrical_panels::Draws,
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
    blood: crate::engine::render::cpu::blood::BloodScene,
    blood_gpu: Option<super::effects::WgpuBlood>,
    pistol_gpu: Option<super::effects::WgpuBlood>,
    pistol_static_targets: Vec<crate::engine::render::cpu::blood::StaticPistolTarget>,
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

impl WgpuRenderer {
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

    /// Enables or disables the CPU frustum test on the world draw ranges.
    ///
    /// The benchmark's no-cull switch; face culling in the pipeline is a
    /// deliberate convention and is never disabled by this.
    pub const fn set_culling(&mut self, enabled: bool) {
        self.culling = enabled;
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

    /// Changes presentation without rebuilding or reducing world quality.
    pub const fn set_visual_style(&mut self, style: f32, time: f32) {
        self.visual_style = style;
        self.visual_time = time;
    }

    /// Draws one frame's scene.
    ///
    /// Prepare the camera once, submit lighting and reflection work, then draw
    /// the main view. Offscreen shading can precede surface acquisition.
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
        let frame = self.prepare_frame_geometry(camera);
        let (visible_water, visible_pool, pool_quality) = self.prepare_planar_view(&frame);
        let plane_index = self.active_plane;
        let (shadow_work, beam_work) = match self.prepare_frame_lighting(&frame) {
            Ok(work) => work,
            Err(error) => {
                self.mark_fatal(error);
                return;
            }
        };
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
        let probe_work =
            match self.submit_frame_lighting(&frame, shadow_work, beam_work, refresh.is_some()) {
                Ok(work) => work,
                Err(error) => {
                    self.mark_fatal(error);
                    return;
                }
            };
        let face = self.prepare_cube_face(
            &frame,
            refresh.is_some() || probe_work || shadow_work || beam_work,
        );
        // Pending receiver work survives skipped views. Only an actual
        // capture or visible actor needs the latest pose before drawing.
        let eye_only = refresh.is_none() && face.is_none();
        self.flush_posed_ambient(eye_only.then_some(&frame), true);
        let lights = BeamUniform::new(self.flashlight, self.flashlight_shadow.as_ref());
        let (captured, pool) = match self.encode_captures(&frame, &lights, face, refresh, pool_view)
        {
            Ok(result) => result,
            Err(error) => {
                self.mark_fatal(error);
                return;
            }
        };
        let environment_template =
            self.restore_main_environment(&frame, retained, captured, pool_view);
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
        self.sync_view_effects(&frame);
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
        self.render_trace_finish(
            [
                trace_started,
                trace_polled,
                trace_prepared,
                trace_encoding,
                trace_encoded,
                trace_submitted,
            ],
            captured,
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
}
