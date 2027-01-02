//! First-use pipeline preparation. Only immutable device resources cross the
//! worker boundary; SDL windows, surface acquisition and presentation never do.

use super::super as gpu;
use super::device::Acquired;
#[cfg(feature = "visual-diagnostics")]
use super::diagnostics::GpuResourceTrace;
use super::install::PreparedInstall;
use super::scene_lighting::LevelEmissionAnimations;
use super::{GraphicsConfig, WgpuRenderer};
use crate::engine::lighting::flashlight::PosedVisibilityCache;
use crate::engine::logging;
use crate::engine::quality::{AntiAliasing, QualityLevel, TextureQuality};
use crate::engine::render::cpu::atmosphere::LevelFog;
use crate::engine::render::cpu::character::CharacterScene;
use crate::engine::render::cpu::dynamic::DynamicScene;
use crate::engine::render::cpu::dynamic_visibility::DynamicVisibility;
use crate::engine::render::cpu::effects::EffectScene;
use crate::engine::render::cpu::reflections::Reflections;
use crate::engine::render::cpu::stats::{LevelBuildStats, RenderStats};
use crate::engine::render::cpu::view::DrawableSize;
use gpu::character::WgpuCharacters;
use gpu::decals::DecalPipeline;
use gpu::effects::EffectsPipeline;
use gpu::environment::{fallback_planar, fallback_probe};
use gpu::gpu_timing::GpuTimer;
use gpu::lighting::receiver_history;
use gpu::material::material_bind_group_layout;
use gpu::postprocess::{PostProcess, SCENE_FORMAT};
use gpu::reflections::ReflectionTargets;
use gpu::sky::SkyPipeline;
use gpu::surface;
use gpu::texture::{TextureCache, TextureFiltering};
use gpu::world::{WorldPipeline, environment_bind_group_layout};
use gpu::{skinning, world};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};

pub(super) fn owner_wait<T>(
    future: impl std::future::Future<Output = T>,
    pump: &mut impl FnMut() -> Result<(), String>,
) -> Result<T, String> {
    let mut pending = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        pump()?;
        match pending.as_mut().poll(&mut context) {
            std::task::Poll::Ready(value) => return Ok(value),
            std::task::Poll::Pending => std::thread::sleep(std::time::Duration::from_millis(5)),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Backdrop {
    Clear,
    Menu,
}

struct InstallPipelines {
    skin: Option<skinning::SkinPipeline>,
    lighting: Option<gpu::lighting::Programs>,
    blend: Vec<world::PreparedCharacterBlend>,
}

pub(super) struct InstallPipelineWorker {
    receive: Receiver<Result<InstallPipelines, String>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl InstallPipelineWorker {
    fn start(
        device: wgpu::Device,
        skin: bool,
        lighting: bool,
        blend: Vec<world::CharacterBlendPreparation>,
        textures: wgpu::BindGroupLayout,
        materials: wgpu::BindGroupLayout,
    ) -> Result<Self, String> {
        let (send, receive) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("places-install-pipelines".into())
            .spawn(move || {
                let started = std::time::Instant::now();
                // Native scopes are thread-local. A failed compilation must
                // reject installation before the renderer adopts any handles.
                let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
                let prepared_light = lighting.then(|| gpu::lighting::Programs::new(&device));
                let light_ms = started.elapsed().as_secs_f64() * 1_000.0_f64;
                let character_started = std::time::Instant::now();
                let prepared_skin = skin.then(|| skinning::SkinPipeline::new(&device));
                let prepared_blend = blend
                    .into_iter()
                    .map(|preparation| preparation.build(&device, &textures, &materials))
                    .collect();
                crate::engine::logging::info(format!(
                    "[loading-shader-worker] character_pipelines_ms={:.3} lighting_pipelines_ms={light_ms:.3}",
                    character_started.elapsed().as_secs_f64() * 1_000.0_f64
                ));
                let invalid = pollster::block_on(validation.pop());
                let exhausted = pollster::block_on(memory.pop());
                let result = invalid.or(exhausted).map_or_else(
                    || Ok(InstallPipelines {
                        lighting: prepared_light,
                        skin: prepared_skin,
                        blend: prepared_blend,
                    }),
                    |error| Err(format!("Cannot prepare level pipelines: {error}")),
                );
                let _delivered = send.send(result);
            })
            .map_err(|error| format!("Cannot prepare level pipelines: {error}"))?;
        Ok(Self {
            receive,
            thread: Some(thread),
        })
    }

    fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
    }
}

impl Drop for InstallPipelineWorker {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            crate::engine::logging::warn("Install pipeline worker stopped unexpectedly");
        }
    }
}

struct WorldPipelines {
    shadow: WorldPipeline,
    surface: WorldPipeline,
    capture: WorldPipeline,
    scene: WorldPipeline,
    probe_receivers: WorldPipeline,
    capture_receivers: WorldPipeline,
    emissive: WorldPipeline,
}

impl WorldPipelines {
    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        textures: &wgpu::BindGroupLayout,
        materials: &wgpu::BindGroupLayout,
        environment: &wgpu::BindGroupLayout,
    ) -> Self {
        let mut timer = crate::engine::perf::loading::StageTimer::new("renderer-world-pipelines");
        let shader = WorldPipeline::shader(device);
        timer.step("world-shader");
        let surface = WorldPipeline::with_state(
            device,
            &shader,
            format,
            textures,
            materials,
            environment,
            wgpu::FrontFace::Ccw,
            false,
            false,
        );
        timer.step("world-surface");
        // Reflection projections reverse winding; both sides remain visible.
        let capture = WorldPipeline::with_state(
            device,
            &shader,
            gpu::reflections::REFLECTION_FORMAT,
            textures,
            materials,
            environment,
            wgpu::FrontFace::Cw,
            false,
            true,
        );
        timer.step("world-capture");
        let scene = WorldPipeline::with_state(
            device,
            &shader,
            SCENE_FORMAT,
            textures,
            materials,
            environment,
            wgpu::FrontFace::Ccw,
            false,
            true,
        );
        timer.step("world-scene");
        let probe_receivers = WorldPipeline::with_state(
            device,
            &shader,
            wgpu::TextureFormat::Rgba32Uint,
            textures,
            materials,
            environment,
            wgpu::FrontFace::Ccw,
            false,
            true,
        );
        let capture_receivers = WorldPipeline::with_state(
            device,
            &shader,
            wgpu::TextureFormat::Rgba32Uint,
            textures,
            materials,
            environment,
            wgpu::FrontFace::Cw,
            false,
            true,
        );
        let emissive = if SCENE_FORMAT == gpu::postprocess::EMISSIVE_FORMAT {
            scene.fork(device)
        } else {
            WorldPipeline::with_state(
                device,
                &shader,
                gpu::postprocess::EMISSIVE_FORMAT,
                textures,
                materials,
                environment,
                wgpu::FrontFace::Ccw,
                false,
                true,
            )
        };
        timer.step("world-emissive");
        let shadow = WorldPipeline::with_state(
            device,
            &shader,
            gpu::surface::DEPTH_FORMAT,
            textures,
            materials,
            environment,
            wgpu::FrontFace::Ccw,
            false,
            true,
        );
        timer.step("world-shadow");
        Self {
            shadow,
            surface,
            capture,
            scene,
            probe_receivers,
            capture_receivers,
            emissive,
        }
    }

    fn install(self, renderer: &mut WgpuRenderer) {
        renderer.flashlight_pipeline = Some(self.shadow);
        renderer.world_pipeline = Some(self.surface);
        renderer.capture_pipeline = Some(self.capture);
        renderer.scene_pipeline = Some(self.scene);
        renderer.receiver_pipeline = Some(self.probe_receivers);
        renderer.capture_receiver_pipeline = Some(self.capture_receivers);
        renderer.emissive_pipeline = Some(self.emissive);
    }
}

/// One worker prepares all driver programs. Only publication of bindings to the
/// current caustics/cache happens on the owner; it never shares mutable state.
struct AuxiliaryPipelines {
    decals: [gpu::decals::DecalPrograms; 3],
    sky: SkyPipeline,
    effects: EffectsPipeline,
    scene_effects: EffectsPipeline,
    post: gpu::postprocess::PostPrograms,
}

impl AuxiliaryPipelines {
    fn new(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        textures: &wgpu::BindGroupLayout,
        post_layouts: Option<gpu::postprocess::PostLayouts>,
    ) -> Self {
        let mut timer =
            crate::engine::perf::loading::StageTimer::new("renderer-auxiliary-pipelines");
        let decals = [
            (format, false),
            (gpu::reflections::REFLECTION_FORMAT, false),
            (SCENE_FORMAT, true),
        ]
        .map(|(target, receivers)| gpu::decals::DecalPrograms::new(device, target, receivers));
        timer.step("decals");
        let sky = SkyPipeline::new(device, format, SCENE_FORMAT, textures);
        timer.step("sky");
        let effects = EffectsPipeline::new(device, format, textures);
        let scene_effects = EffectsPipeline::new(device, SCENE_FORMAT, textures);
        timer.step("effects");
        let post = gpu::postprocess::PostPrograms::new(device, format, post_layouts);
        timer.step("post");
        Self {
            decals,
            sky,
            effects,
            scene_effects,
            post,
        }
    }

    fn install(self, renderer: &mut WgpuRenderer) {
        let started = std::time::Instant::now();
        let [surface, capture, scene] = self.decals.map(|programs| {
            DecalPipeline::from_programs(
                &renderer.device,
                programs,
                &renderer.caustics,
                &renderer.textures,
            )
        });
        renderer.decal_pipeline = Some(surface);
        renderer.decal_reflection_pipeline = Some(capture);
        renderer.decal_scene_pipeline = Some(scene);
        renderer.sky_pipeline = Some(self.sky);
        renderer.effects_pipeline = Some(self.effects);
        renderer.effects_scene_pipeline = Some(self.scene_effects);
        renderer.post = Some(self.post.install(&renderer.device, renderer.post.take()));
        crate::engine::logging::info(format!(
            "[loading-pipeline-main] publish-auxiliary {:.3} ms",
            started.elapsed().as_secs_f64() * 1_000.0_f64
        ));
    }
}

struct PreparedPipelines {
    world: WorldPipelines,
    auxiliary: AuxiliaryPipelines,
}

struct PipelineWorker {
    receive: Receiver<PreparedPipelines>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for PipelineWorker {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            crate::engine::logging::warn("World pipeline worker stopped unexpectedly");
        }
    }
}

pub(super) struct StartupPipelines {
    format: wgpu::TextureFormat,
    worker: Option<PipelineWorker>,
}

impl WgpuRenderer {
    /// Shared player/editor preparation; offline baking retains the synchronous
    /// constructor. At most one world/auxiliary pipeline worker exists.
    pub fn prepare_startup_pipelines(&mut self) -> Result<bool, String> {
        if self.check_device_lost() {
            return Err(self
                .fatal
                .clone()
                .unwrap_or_else(|| "GPU device unavailable during startup".into()));
        }
        if self.world_pipeline.as_ref().map(WorldPipeline::format) == Some(self.config.format)
            && self.startup_pipelines.is_none()
        {
            return Ok(true);
        }
        let mut pending = if let Some(pending) = self.startup_pipelines.take() {
            pending
        } else {
            // Loading UI is ready before the driver worker starts.
            self.ensure_ui_pipeline(self.config.format);
            StartupPipelines {
                format: self.config.format,
                worker: None,
            }
        };
        if let Some(worker) = pending.worker.as_ref() {
            match worker.receive.try_recv() {
                Ok(prepared) => {
                    if pending.format != self.config.format {
                        // Retire this completed job before another starts. No stale
                        // format or cache-dependent binding can be published.
                        drop(pending.worker.take());
                        pending.format = self.config.format;
                        self.startup_pipelines = Some(pending);
                        return Ok(false);
                    }
                    prepared.auxiliary.install(self);
                    prepared.world.install(self);
                    crate::engine::logging::info(format!(
                        "[wgpu] prepared world pipelines for {:?}",
                        self.config.format
                    ));
                    return Ok(true);
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    return Err("World pipeline preparation stopped; see the graphics log".into());
                }
            }
        } else {
            pending.format = self.config.format;
            let device = self.device.clone();
            let textures = self.textures.layout().clone();
            let materials = self.material_layout.clone();
            let environment = self.environment_layout.clone();
            let post = self.post.as_ref().map(PostProcess::preparation_layouts);
            let format = pending.format;
            let (send, receive) = std::sync::mpsc::channel();
            let worker = std::thread::Builder::new()
                .name("places-world-pipelines".into())
                .spawn(move || {
                    let started = std::time::Instant::now();
                    let auxiliary = AuxiliaryPipelines::new(&device, format, &textures, post);
                    let world =
                        WorldPipelines::new(&device, format, &textures, &materials, &environment);
                    crate::engine::logging::info(format!(
                        "[loading-shader-worker] world_auxiliary_pipelines_ms={:.3}",
                        started.elapsed().as_secs_f64() * 1_000.0_f64
                    ));
                    let _delivered = send.send(PreparedPipelines { world, auxiliary });
                })
                .map_err(|error| format!("Cannot prepare world pipelines: {error}"))?;
            pending.worker = Some(PipelineWorker {
                receive,
                thread: Some(worker),
            });
        }
        self.startup_pipelines = Some(pending);
        Ok(false)
    }

    /// Pump native events until non-cancellable driver work finishes, then join.
    pub(crate) fn retire_startup_pipelines(&mut self) -> bool {
        let finished = self.startup_pipelines.as_ref().is_none_or(|pending| {
            pending.worker.as_ref().is_none_or(|worker| {
                worker
                    .thread
                    .as_ref()
                    .is_none_or(std::thread::JoinHandle::is_finished)
            })
        });
        if finished {
            drop(self.startup_pipelines.take());
        }
        let character_finished = self
            .install_pipeline_job
            .as_ref()
            .is_none_or(InstallPipelineWorker::is_finished);
        if character_finished {
            drop(self.install_pipeline_job.take());
        }
        finished && character_finished
    }

    fn prepare_all_auxiliary(&mut self) {
        AuxiliaryPipelines::new(
            &self.device,
            self.config.format,
            self.textures.layout(),
            self.post.as_ref().map(PostProcess::preparation_layouts),
        )
        .install(self);
    }

    pub(super) fn render_startup_frame(&mut self) {
        let Acquired::Frame(frame) = self.acquire_frame() else {
            return;
        };
        self.gpu_timer.begin_frame(&self.queue);
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.draw_startup_target(&view, &frame.texture);
        self.pending_frame = Some(super::PendingFrame {
            surface: frame,
            resolve: None,
            submitted: None,
        });
    }

    fn draw_startup_target(&mut self, view: &wgpu::TextureView, target: &wgpu::Texture) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-ui-backdrop"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("places-ui-backdrop"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(self.direct_clear_color()),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if self.backdrop == Some(Backdrop::Menu)
                && let Some(frame) = &mut self.menu
            {
                frame.draw(
                    &self.device,
                    &self.queue,
                    &mut pass,
                    target.format(),
                    DrawableSize::new(target.width(), target.height()),
                );
            }
        }
        let _submission = self.queue.submit([encoder.finish()]);
    }

    pub(super) fn capture_startup_frame(
        &mut self,
    ) -> Result<crate::engine::loader::RawImage, String> {
        let width = self.drawable_size.width.max(1);
        let height = self.drawable_size.height.max(1);
        let format = super::diagnostics::capture_format(self.config.format);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-loading-capture"),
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
        self.draw_startup_target(&view, &texture);
        self.replay_capture_ui(&view, format, self.drawable_size);
        gpu::readback::read_back_rgba(&self.device, &self.queue, &texture, width, height, format)
    }
}

impl WgpuRenderer {
    /// Completes renderer construction from an initialized device.
    #[expect(clippy::too_many_arguments, reason = "one cohesive construction seam")] // one cohesive construction seam
    #[expect(clippy::too_many_lines, reason = "one cohesive construction seam")] // one cohesive construction seam
    pub(super) fn assemble(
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
        let caustics = gpu::caustics::Caustics::empty(&device, &textures);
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
        let static_visibility = gpu::lighting_visibility::StaticVisibility::new(&device);
        let renderer = Self {
            gpu_budget,
            window: None,
            surface,
            capabilities,
            config,
            adapter,
            capture_view: gpu::lighting::receivers::View::capture(&device),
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
            visibility: gpu::world::ViewVisibility::default(),
            receiver_history: receiver_history::History::default(),
            world_textures: None,
            world_materials: None,
            material_layout,
            environment_layout,
            caustics,
            water_interactions: gpu::water::Interactions::default(),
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
            visual_diagnostic: gpu::diagnostics::VisualDiagnosticMode::Final,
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
            blood: crate::engine::render::cpu::blood::BloodScene::default(),
            blood_gpu: None,
            pistol_gpu: None,
            pistol_static_targets: Vec::new(),
            blood_delta: 0.0,
            world_effects: None,
            effects_pipeline: None,
            effects_scene_pipeline: None,
            door_sources: Vec::new(),
            door_objects: Vec::new(),
            elevator_draws: crate::engine::render::cpu::elevators::Draws::default(),
            electrical_panel_draws: crate::engine::render::cpu::electrical_panels::Draws::default(),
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

    /// Builds the world pipeline for the configured surface format.
    ///
    /// Called before encoding a frame; rebuilds the pipeline only when the
    /// format changed (a recreated surface can legitimately report a different
    /// preferred format). The camera binding is format-independent and
    /// survives, and so are the per-texture bind groups: they are created
    /// against the texture cache's layout, which outlives every pipeline.
    pub(super) fn ensure_world_pipeline(&mut self) {
        if self.world_pipeline.as_ref().map(WorldPipeline::format) == Some(self.config.format) {
            return;
        }
        let world = WorldPipelines::new(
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

    /// A device-global immutable shader survives level supersession. At most one
    /// compilation worker exists for this renderer and owns no map or SDL state.
    fn character_blend_preparations(
        &self,
        blend: bool,
    ) -> Vec<gpu::world::CharacterBlendPreparation> {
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
        self.install_pipeline_job = Some(InstallPipelineWorker::start(
            self.device.clone(),
            needs_skin,
            needs_lighting,
            preparations,
            self.textures.layout().clone(),
            self.material_layout.clone(),
        )?);
        Ok(false)
    }

    pub(super) fn prepare_install_pipelines(
        &mut self,
        pending: &PreparedInstall,
    ) -> Result<bool, String> {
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
            && (gpu::character::blend::preparation_needed(&pending.characters)
                || (retained && gpu::character::blend::preparation_needed(&self.characters)));
        self.poll_install_pipelines(skin, blend)
    }
}
