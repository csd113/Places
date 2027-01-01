//! Renderer facade shared by the player and editor. Backend resources
//! stay behind this interface, including staged geometry, live lighting,
//! transient targets, and presentation.

pub use super::wgpu::caustics::PreparedCaustics;

use sdl3::video::Window;

use super::common::character::{CharacterScene, EntityFrame};
use super::common::dynamic::{DynamicScene, DynamicUpdate};
use super::common::level_build::GraphicsTransition;
use super::common::stats::{GpuTiming, LevelBuildStats, RenderStats};
use super::common::view::DrawableSize;
use super::wgpu::WgpuRenderer;
use super::{RenderCamera, SurfaceKind, Vertex};
use crate::engine::level::LevelDef;
use crate::engine::loader::{LoadedLevel, RawImage};
use crate::engine::props::PropAssetStats;
use crate::engine::quality::{
    AntiAliasing, QualityLevel, ReflectionQuality, RenderScale, TextureQuality,
};
use crate::engine::scene::{LocomotionSnapshot, PlayerWave};

/// A keyed physical draw at its resolved model origin, after any restoration.
pub struct InitialItem {
    pub key: u64,
    pub model: String,
    pub pose: crate::engine::physics::ItemPose,
    pub scale: f32,
    pub occludes: bool,
}

/// CPU-only packed world plan. Construction creates no GPU resources; worker
/// ownership can be cancelled before any part is installed in the renderer.
pub struct PreparedGeometry {
    pub(super) upload: super::wgpu::world::WorldUpload,
    pub(super) decals: super::wgpu::decals::DecalUpload,
    // Transfers the complete model set through the preview and player
    // handoffs without inflating the renderer's stack footprint.
    pub(super) draws: Box<super::wgpu::renderer::PreparedDraws>,
    pub(crate) transport: std::sync::Arc<crate::engine::lighting::transport::TransportScene>,
    pub(super) rays: crate::engine::lighting::transport::tracing::Mesh,
}
/// A non-owning reference to the displayed world's fixed surfaces. The
/// game issues this only for unmodified visits of the checked build.
#[derive(Clone)]
pub struct VisibilitySource {
    build: std::sync::Weak<super::LevelBuild>,
    transport: std::sync::Weak<crate::engine::lighting::transport::TransportScene>,
    occluders: super::common::occlusion::OccluderSource,
}

impl VisibilitySource {
    pub(crate) fn matches(&self, build: &std::sync::Arc<super::LevelBuild>) -> bool {
        self.build
            .upgrade()
            .is_some_and(|owner| std::sync::Arc::ptr_eq(&owner, build))
    }
}

impl PreparedGeometry {
    pub(crate) fn set_initial_items(&mut self, items: Vec<InitialItem>) {
        self.draws.items = Some(items);
    }

    pub(crate) fn source(&self, build: &std::sync::Arc<super::LevelBuild>) -> VisibilitySource {
        VisibilitySource {
            build: std::sync::Arc::downgrade(build),
            transport: std::sync::Arc::downgrade(&self.transport),
            occluders: self.upload.occluder_source(),
        }
    }

    /// Packs immutable geometry and occlusion while the UI continues presenting.
    /// # Errors
    /// Refuses scratch allocation under pressure or a cancelled load.
    pub fn new(
        loaded: &LoadedLevel,
        build: &super::LevelBuild,
        editor_cutaway: bool,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<Self, String> {
        Self::prepare(loaded, build, editor_cutaway, None, None, assets)
    }

    /// The checked collision record carries the opacity resolved at build
    /// time, including the original inferred basin depth.
    pub(crate) fn from_compiled(
        loaded: &LoadedLevel,
        build: &super::LevelBuild,
        volumes: &crate::engine::level::WaterVolumes,
        previous: Option<(&VisibilitySource, &LoadedLevel)>,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<Self, String> {
        let source = previous.and_then(|(source, old)| {
            loaded
                .materials
                .same_surfaces(&old.materials)
                .then_some(source)
        });
        Self::prepare(loaded, build, false, Some(volumes), source, assets)
    }

    fn prepare(
        loaded: &LoadedLevel,
        build: &super::LevelBuild,
        editor_cutaway: bool,
        volumes: Option<&crate::engine::level::WaterVolumes>,
        source: Option<&VisibilitySource>,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<Self, String> {
        let _reservation = crate::engine::resources::allocation(
            build
                .mesh
                .vertex_count
                .saturating_mul(std::mem::size_of::<super::Vertex>())
                .saturating_mul(2)
                .saturating_add(super::common::water::WaterSheets::scratch_bytes(
                    &loaded.level,
                )),
        )?;
        let materials = super::MaterialRenderState::from_table(&loaded.materials);
        let transport_time =
            crate::engine::perf::workload::span("transport", build.mesh.vertex_count);
        let (transport, water) = if let (Some(scene), Some(resolved)) =
            (source.and_then(|prior| prior.transport.upgrade()), volumes)
        {
            let _hit = crate::engine::perf::workload::span("transport_hit", 1);
            let water = super::common::water::WaterSheets::from_volumes(
                &loaded.level,
                &build.mesh,
                &loaded.materials,
                resolved,
            );
            (scene, water)
        } else {
            super::prepare_runtime_transport(loaded, build, volumes)
                .ok_or("Could not admit complete world geometry for ray queries")?
        };
        drop(transport_time);
        let ray_time = crate::engine::perf::workload::span("trace_mesh", 1);
        let rays = transport.trace_mesh(crate::engine::resources::cpu_budget())?;
        drop(ray_time);
        let _packing = crate::engine::perf::workload::span("pack_world", build.mesh.vertex_count);
        assets.prepare_image_keys(build.batches.iter().flat_map(|batch| &batch.textures))?;
        let prepared = Self {
            draws: Box::new(super::wgpu::renderer::PreparedDraws::new(
                loaded, assets, &transport,
            )?),
            transport,
            rays,
            decals: super::wgpu::decals::DecalUpload::prepare(loaded, &build.mesh),
            upload: super::wgpu::world::WorldUpload::new(
                &build.mesh,
                &materials,
                editor_cutaway,
                water,
                source.and_then(|prior| prior.occluders.upgrade()),
            ),
        };
        crate::engine::resources::checkpoint()?;
        Ok(prepared)
    }
}

/// The Places renderer: the wgpu implementation behind a narrow seam.
pub struct Renderer {
    renderer: WgpuRenderer,
}

/// A single admitted installation. The exclusive renderer borrow keeps the
/// device and requested graphics fixed until this world is staged or dropped.
#[must_use]
pub struct AdmittedWorld<'a> {
    renderer: &'a mut WgpuRenderer,
    loaded: std::sync::Arc<LoadedLevel>,
    build: std::sync::Arc<super::LevelBuild>,
    assets: crate::engine::props::PropAssets,
    geometry: PreparedGeometry,
    plan: super::wgpu::renderer::MapGpuPlan,
    textures: super::wgpu::texture::TextureCache,
}

impl AdmittedWorld<'_> {
    /// Stage the admitted geometry before the first GPU step.
    pub fn install(self, characters: CharacterScene, preserve_playback: bool) {
        self.renderer.install_prepared(
            self.loaded,
            self.build,
            self.assets,
            characters,
            preserve_playback,
            self.textures,
        );
        self.renderer
            .set_prepared_geometry(self.plan, self.geometry);
    }
}

/// Decoded catalog-model metadata shared by visual representations and props.
///
/// Bounds are in the model's authored metre scale and include its bind pose.
/// Eligibility for a particular gameplay action belongs to that action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RuntimeModelInfo {
    pub bounds: ([f32; 3], [f32; 3]),
    pub animated: bool,
}

/// A retained material variant, already admitted from the installed scene.
/// Its cache key may contain variant suffixes and is never a source path.
#[derive(Clone, Copy)]
pub struct RuntimeInstance<'a> {
    pub(crate) asset: &'a std::sync::Arc<crate::engine::props::LoadedPropAsset>,
    pub(crate) model: &'a str,
    pub(crate) position: [f32; 3],
    pub(crate) rotation: [f32; 4],
    pub(crate) scale: f32,
    pub(crate) occludes: bool,
}

impl Renderer {
    /// Updates the dedicated first-person tool pair, independent of world props.
    /// # Errors
    /// Rejects missing assets or invalid poses without a partial presentation.
    pub fn set_tool_view(
        &mut self,
        pose: Option<crate::engine::tools::ToolViewPose>,
    ) -> Result<(), String> {
        self.renderer.set_tool_view(pose)
    }
    /// Builds the renderer for `window`.
    ///
    /// The window is a plain SDL3 window; the raw-window-handle path needs no
    /// platform window flag.
    ///
    /// # Errors
    ///
    /// Returns the backend's initialization message when no native adapter,
    /// device or surface can be created.
    pub fn new(window: &Window) -> Result<Self, String> {
        WgpuRenderer::new(window).map(|renderer| Self { renderer })
    }

    /// Pumps native controls between owner-thread bootstrap operations and
    /// pending adapter/device polls. Driver calls themselves are not preempted.
    /// # Errors
    /// Returns native setup or caller cancellation errors.
    pub fn new_pumped(
        window: &Window,
        pump: &mut impl FnMut() -> Result<(), String>,
    ) -> Result<Self, String> {
        WgpuRenderer::new_pumped(window, pump).map(|renderer| Self { renderer })
    }

    /// Releases the inactive map while preserving the rendering device and UI.
    pub fn unload_level(&mut self) {
        self.renderer.unload_level();
    }

    /// Sets the renderer-neutral handheld spotlight; invalid values are refused.
    pub fn set_flashlight(&mut self, light: Option<super::common::Flashlight>) -> bool {
        self.renderer.set_flashlight(light)
    }

    /// Sets the peer's visible beam; invalid values are refused.
    pub fn set_remote_flashlight(&mut self, light: Option<super::common::Flashlight>) -> bool {
        self.renderer.set_remote_flashlight(light)
    }

    /// Shared scene visibility for resolving a handheld origin against nearby geometry.
    #[must_use]
    pub fn light_transmittance(
        &mut self,
        from: [f32; 3],
        to: [f32; 3],
        excluded: Option<super::common::DynamicId>,
    ) -> f32 {
        self.renderer.light_transmittance(from, to, excluded)
    }

    pub(crate) fn update_flashlight(
        &mut self,
        attachment: Option<(glam::Vec3, glam::Vec3, glam::Vec3)>,
        observe: impl FnOnce(&mut dyn FnMut(&str, glam::Vec3) -> f32),
    ) {
        self.renderer.update_flashlight(attachment, observe);
    }

    /// Selects an opt-in development view independently of authored content.
    ///
    /// # Errors
    /// Returns a supported-name list or an explicit unavailable-data reason.
    #[cfg(feature = "visual-diagnostics")]
    pub fn set_visual_diagnostic(&mut self, selector: &str) -> Result<(), String> {
        let mode = super::wgpu::diagnostics::VisualDiagnosticMode::parse(selector)?;
        self.renderer.set_visual_diagnostic(mode);
        Ok(())
    }

    /// Cycles the stable development-view order without reloading resources.
    #[cfg(feature = "visual-diagnostics")]
    pub fn cycle_visual_diagnostic(&mut self) {
        let mode = self.renderer.visual_diagnostic().next();
        self.renderer.set_visual_diagnostic(mode);
    }

    /// Apply view settings in place. False means lighting is still being prepared
    /// or the caller needs to start a texture upload if the renderer is idle.
    /// # Errors
    /// Retains the current world if the requested resources cannot be admitted.
    pub fn apply_frame_graphics(&mut self) -> Result<bool, String> {
        self.renderer.apply_frame_graphics()
    }

    /// Identity and effective preparation quality of the resident world.
    pub fn installed_identity(&self) -> (Option<&str>, TextureQuality, QualityLevel) {
        self.renderer.installed_identity()
    }

    /// The graphics configuration the resident world was installed with.
    pub const fn graphics_applied(&self) -> crate::engine::quality::GraphicsSpec {
        self.renderer.graphics_applied()
    }

    /// The graphics configuration the latest settings action recorded.
    pub const fn graphics_requested(&self) -> crate::engine::quality::GraphicsSpec {
        self.renderer.graphics_requested()
    }

    /// The configuration an in-flight staged install will commit, if any.
    pub fn staged_graphics(&self) -> Option<crate::engine::quality::GraphicsSpec> {
        self.renderer.staged_graphics()
    }

    /// Abandons an outstanding graphics request; the renderer keeps rendering
    /// the resident configuration.
    pub fn abort_graphics_request(&mut self) {
        self.renderer.abort_resource_request();
    }

    /// Bind the incoming world to its GPU budget and texture plan before staging.
    /// # Errors
    /// Refuses an overlap that exceeds the operating GPU budget.
    pub fn admit_prepared(
        &mut self,
        loaded: &LoadedLevel,
        build: std::sync::Arc<super::LevelBuild>,
        assets: crate::engine::props::PropAssets,
        geometry: PreparedGeometry,
    ) -> Result<AdmittedWorld<'_>, crate::engine::resources::InstallError> {
        self.admit_shared(std::sync::Arc::new(loaded.clone()), build, assets, geometry)
    }

    pub(crate) fn admit_shared(
        &mut self,
        loaded: std::sync::Arc<LoadedLevel>,
        build: std::sync::Arc<super::LevelBuild>,
        assets: crate::engine::props::PropAssets,
        geometry: PreparedGeometry,
    ) -> Result<AdmittedWorld<'_>, crate::engine::resources::InstallError> {
        let (plan, textures) = self
            .renderer
            .admit_prepared(&loaded, &build, &assets, &geometry)?;
        Ok(AdmittedWorld {
            renderer: &mut self.renderer,
            loaded,
            build,
            assets,
            geometry,
            plan,
            textures,
        })
    }

    /// Advances bounded GPU preparation. Run the caller's final admission check
    /// once, after upload verification and before retiring the displayed world.
    ///
    /// # Errors
    /// Returns a rejected upload or a fatal device failure before commit.
    pub fn advance_prepared_install(
        &mut self,
        before_commit: impl FnMut() -> Result<(), String>,
    ) -> Result<bool, String> {
        self.renderer.advance_prepared_install(before_commit)
    }

    /// Attaches CPU-only water receiver preparation to the just-queued scene.
    /// Supersession drops it with that scene; ordinary player installs retain
    /// their existing preparation path.
    pub fn set_prepared_caustics(&mut self, prepared: Option<PreparedCaustics>) {
        self.renderer.set_prepared_caustics(prepared);
    }

    /// Stage preloaded floats alongside other incoming dynamic objects. This
    /// lets preview callers admit geometry, shadows and textures together.
    pub(crate) const fn set_prepared_floating_props(&mut self, count: usize) {
        self.renderer.set_prepared_floating_props(count);
    }

    /// Indices refer to the installed level, including any visibility filtering.
    pub(crate) fn floating_prop_poses(
        &self,
    ) -> impl Iterator<Item = (usize, glam::Mat4, crate::engine::spatial::Aabb)> {
        self.dynamic_scene().objects().iter().filter_map(|object| {
            Some((
                object.float()?.prop_index,
                object.transform(),
                object.world_bounds(),
            ))
        })
    }

    /// Discards an upload superseded by a newer request.
    pub fn cancel_prepared_install(&mut self) {
        self.renderer.cancel_prepared_install();
    }

    /// Selects a supported presentation mode and returns its interval for the
    /// benchmark. The surface is configured with the next drawable size.
    pub fn set_swap_interval(&mut self, want_vsync: bool) -> i32 {
        self.renderer.set_swap_interval(want_vsync)
    }

    /// Presents the frame submitted since the last call.
    pub fn present(&mut self, window: &Window) -> bool {
        self.renderer.present(window)
    }

    /// A fatal GPU error that stopped the renderer, if any.
    ///
    /// The backend reports device loss here so the engine can stop through its
    /// normal shutdown path and exit with an error instead of issuing work on a
    /// lost device.
    #[must_use]
    pub fn fatal_error(&self) -> Option<&str> {
        self.renderer.fatal_error()
    }

    /// Checks whether the requested physical drawable fits the renderer.
    ///
    /// # Errors
    /// Rejects unsupported dimensions or a drawable that exceeds the GPU budget.
    pub fn check_drawable_admission(&self, size: DrawableSize) -> Result<(), String> {
        self.renderer.check_drawable_admission(size)
    }

    pub fn set_drawable_size(&mut self, size: DrawableSize) -> bool {
        self.renderer.set_drawable_size(size)
    }

    #[must_use]
    pub const fn drawable_size(&self) -> DrawableSize {
        self.renderer.drawable_size()
    }

    /// Live presentation styles leave graphics resource preferences untouched.
    pub const fn set_visual_style(&mut self, style: f32, time: f32) {
        self.renderer.set_visual_style(style, time);
    }

    /// Use the image and scale defaults for a preset (including editor previews).
    pub const fn set_quality(&mut self, quality: QualityLevel) {
        let preset = quality.preset();
        self.set_image_budgets(preset.textures, preset.scale);
    }

    pub const fn set_image_budgets(&mut self, textures: TextureQuality, scale: RenderScale) {
        self.renderer.set_image_budgets(textures, scale);
    }

    /// Whether the shared trilinear samplers can honour their anisotropic request.
    #[must_use]
    pub const fn anisotropy_supported(&self) -> bool {
        self.renderer.anisotropy_supported()
    }

    /// Selects the lighting path independently of texture quality. The
    /// prepared graphics transaction installs the matching material response.
    pub fn set_lighting_quality(&mut self, quality: QualityLevel) {
        self.renderer.set_lighting_quality(quality);
    }

    /// Select the reflection capture, planar and screen-space budget.
    pub const fn set_reflection_quality(&mut self, quality: ReflectionQuality) {
        self.renderer.set_reflection_quality(quality);
    }

    /// Selects realtime character self-occlusion; floor grounding is independent.
    pub fn set_real_character_self_shadows(&mut self, enabled: bool) {
        self.renderer.set_real_character_self_shadows(enabled);
    }

    /// Switches bloom on or off.
    ///
    /// The gate applies at the next frame's post settings: with bloom off no
    /// emissive or blur pass is submitted, and the bloom targets stay allocated
    /// but unused. No resources are rebuilt.
    pub const fn set_bloom_enabled(&mut self, enabled: bool) {
        self.renderer.set_bloom_enabled(enabled);
    }

    /// Switches scene anti-aliasing on or off.
    ///
    /// The gate applies at the next frame's post settings, before the visual
    /// style and UI composition. No world resources are rebuilt.
    pub const fn anti_aliasing(&self) -> AntiAliasing {
        self.renderer.anti_aliasing()
    }

    /// # Errors
    /// Rejects modes whose attachments cannot fit the current drawable budget.
    pub fn try_set_anti_aliasing(
        &mut self,
        mode: AntiAliasing,
        drawable: DrawableSize,
    ) -> Result<(), String> {
        self.renderer.try_set_anti_aliasing(mode, drawable)
    }

    /// A cheap status: whether a graphics transition is in flight.
    ///
    /// GPU resources are prepared while the previous world keeps rendering.
    #[must_use]
    pub fn graphics_transition_status(&self) -> GraphicsTransition {
        self.renderer.graphics_transition_status()
    }

    /// Releases texture caches that depend on the quality level.
    ///
    /// A level change drops both the persistent and the per-level caches so the
    /// next level upload re-fits every texture at the new budget.
    pub fn release_profile_textures(&mut self) {
        self.renderer.release_profile_textures();
    }

    /// Switch the live sampler immediately for map locks and editor previews.
    pub fn set_texture_filtering(&mut self, mode: &str) {
        self.renderer.set_texture_filtering(mode);
    }

    /// A player preset commits the sampler together with its other budgets.
    pub(crate) fn request_texture_filtering(&mut self, mode: &str) {
        self.renderer.request_texture_filtering(mode);
    }

    pub(crate) fn globe_sample(&self) -> (u32, Option<[f32; 3]>) {
        self.renderer.globe_sample()
    }

    /// Shared game/Quick Test boundary for committing solved prop fractures.
    pub(crate) fn sync_prop_fractures(
        &mut self,
        items: &mut crate::engine::physics::ItemWorld,
        mut bottle_shattered: impl FnMut(glam::Vec3),
    ) {
        self.renderer.with_runtime_model_batch(|batch| {
            items.with_fracture_queries_deferred(|world| {
                let retired = world.drain_fragment_retirements();
                if !retired.is_empty() {
                    let _retired = batch.despawn(&retired);
                }
                for plan in world.drain_break_plans() {
                    let panels = plan.kind.panels();
                    if panels.is_empty() {
                        continue;
                    }
                    match world.reserve_break_fragments(panels.len()) {
                        Ok(expired_fragments) if !expired_fragments.is_empty() => {
                            let _despawned = batch.despawn(&expired_fragments);
                        }
                        Ok(_) => {}
                        Err(error) => {
                            crate::engine::logging::warn_once("prop-fragment-reserve", error);
                            continue;
                        }
                    }
                    let mut staged = Vec::with_capacity(panels.len());
                    let result: Result<(), String> = panels.iter().copied().try_for_each(|panel| {
                        let key = world
                            .next_fragment_key()
                            .ok_or("Fracture piece key unavailable")?;
                        let pose = world.spawn_break_fragment(key, plan, panel)?;
                        staged.push(key);
                        if batch.spawn(
                            key,
                            panel.path,
                            pose.position.to_array(),
                            pose.rotation.to_array(),
                            plan.scale,
                        ) {
                            Ok(())
                        } else {
                            Err("Fracture piece renderer admission failed".into())
                        }
                    });
                    if result.is_ok()
                        && batch.set_visible(plan.key, false)
                        && world.commit_break(plan.key, staged.clone())
                    {
                        if plan.kind.is_bottle() {
                            bottle_shattered(plan.pose.position);
                        }
                        continue;
                    }
                    let _restored = batch.set_visible(plan.key, true);
                    for key in &staged {
                        let _removed = world.remove(*key);
                    }
                    let _discarded = batch.despawn(&staged);
                    if let Err(error) = result {
                        crate::engine::logging::warn_once("festive-prop-fracture", error);
                    }
                }
            });
        });
    }

    pub(crate) fn spawn_pistol_casing(
        &mut self,
        items: &mut crate::engine::physics::ItemWorld,
        position: glam::Vec3,
        velocity: glam::Vec3,
    ) -> Option<u64> {
        self.renderer.with_runtime_model_batch(|batch| {
            items.with_fracture_queries_deferred(|world| {
                let result = (|| {
                    let retired = world.reserve_pistol_casing()?;
                    let _removed = batch.despawn(&retired);
                    let key = world
                        .next_fragment_key()
                        .ok_or("Casing reserve has no key")?;
                    if !batch.spawn(
                        key,
                        crate::engine::rules::pistol::CASING_MODEL,
                        position.to_array(),
                        glam::Quat::IDENTITY.to_array(),
                        1.0,
                    ) {
                        return Err("Casing renderer admission failed".into());
                    }
                    if let Err(problem) = world.spawn_pistol_fragment(key, position, velocity) {
                        let _discarded = batch.despawn(&[key]);
                        return Err(problem);
                    }
                    Ok(key)
                })();
                result.map_or_else(
                    |problem: String| {
                        crate::engine::logging::warn_once("pistol-casing", problem);
                        None
                    },
                    Some,
                )
            })
        })
    }

    pub(crate) fn clear_pistol_casings(&mut self, items: &mut crate::engine::physics::ItemWorld) {
        let keys = items.with_fracture_queries_deferred(
            crate::engine::physics::ItemWorld::retire_pistol_casings,
        );
        let _removed = self.despawn_runtime_models(&keys);
    }

    /// Spawns the level's dynamic demonstration objects.
    pub fn set_dynamic_demo(&mut self, level: &LevelDef) -> usize {
        self.renderer.set_dynamic_demo(level)
    }

    /// Publishes the live player footprint for local water presentation.
    pub fn update_water_player(&mut self, eye: glam::Vec3, feet: f32) {
        self.renderer.update_water_player(eye, feet);
    }

    /// Advances the dynamic objects by `delta_seconds`.
    pub fn update_dynamic(&mut self, delta_seconds: f32) -> DynamicUpdate {
        self.renderer.update_dynamic(delta_seconds)
    }

    /// Reusable physics metadata from the installed catalog, without asset reads.
    #[must_use]
    pub fn rigid_runtime_model_physics(
        &self,
        id: &str,
    ) -> Option<crate::engine::physics::config::PhysicsDef> {
        self.renderer.rigid_runtime_model_physics(id)
    }

    /// Actual bounds of a rigid catalog prop, using the shared cache.
    /// # Errors
    /// Rejects unknown/non-placeable IDs, missing or animated models, skins,
    /// morphs and non-positive/non-finite bounds or extents above 100 metres.
    pub fn rigid_runtime_model_bounds(&mut self, id: &str) -> Result<([f32; 3], [f32; 3]), String> {
        self.renderer.rigid_runtime_model_bounds(id)
    }

    /// Decodes a placeable catalog model without excluding rigged characters.
    ///
    /// # Errors
    /// Rejects unknown/non-placeable IDs, missing models, unposeable rigs and
    /// non-positive/non-finite bounds or extents above 100 metres.
    pub fn runtime_model_info(&mut self, id: &str) -> Result<RuntimeModelInfo, String> {
        self.renderer.runtime_model_info(id)
    }

    /// Spawns one runtime entity's model as a dynamic object.
    ///
    /// `key` is the engine's stable runtime token; spawning a live key replaces
    /// the previous object. `model` is a catalogue registry id (such as
    /// `core:crate`) or a direct model path. Returns `false` when the model
    /// cannot be resolved or the scene is full; an unresolvable model is
    /// reported once per model path.
    pub fn spawn_runtime_model(
        &mut self,
        key: u64,
        model: &str,
        position: [f32; 3],
        yaw_degrees: f32,
        scale: f32,
    ) -> bool {
        self.renderer
            .spawn_runtime_model(key, model, position, yaw_degrees, scale)
    }

    pub(crate) fn spawn_runtime_instance(
        &mut self,
        key: u64,
        instance: RuntimeInstance<'_>,
    ) -> bool {
        self.renderer.spawn_runtime_instance(key, instance)
    }

    /// Spawns an authored prop at its resolved world-space model origin.
    ///
    /// The installed catalog, authored yaw and uniform scale are retained.
    /// Runtime keys and poses survive same-level graphics changes.
    pub fn spawn_runtime_prop(
        &mut self,
        key: u64,
        prop: &crate::engine::level::PropDef,
        position: [f32; 3],
    ) -> bool {
        self.renderer.spawn_runtime_prop(key, prop, position)
    }

    /// Publishes one GPU snapshot for an authored group instead of per prop.
    ///
    /// # Errors
    /// Returns the index of the first refused member, preserving earlier spawns.
    pub fn spawn_runtime_props(
        &mut self,
        props: &[(u64, &crate::engine::level::PropDef, [f32; 3])],
    ) -> Result<(), usize> {
        self.renderer.spawn_runtime_props(props)
    }

    /// Installs instances of one rigid model with one GPU publication.
    /// Rolls back the whole group if any instance is refused.
    pub(crate) fn spawn_runtime_model_instances(
        &mut self,
        model: &str,
        instances: impl Iterator<Item = (u64, [f32; 3], [f32; 4], f32)>,
    ) -> Result<(), u64> {
        self.renderer.with_runtime_model_batch(|batch| {
            let mut keys = Vec::new();
            for (key, position, rotation, scale) in instances {
                if !batch.spawn(key, model, position, rotation, scale) {
                    let _removed = batch.despawn(&keys);
                    return Err(key);
                }
                keys.push(key);
            }
            Ok(())
        })
    }

    /// Replace the visible tool as a unit. A rejected part leaves no partial
    /// assembly, and a change of tool requires just one geometry publication.
    pub(crate) fn replace_player_tool<const N: usize>(
        &mut self,
        retired: &[u64],
        parts: [(u64, &str, [f32; 3]); N],
        rotation: [f32; 4],
    ) -> bool {
        self.renderer.with_runtime_model_batch(|batch| {
            let _retired = batch.despawn(retired);
            for (key, model, position) in parts {
                if !batch.spawn_display(key, model, position, rotation) {
                    let _removed = batch.despawn(&parts.map(|(id, _, _)| id));
                    return false;
                }
            }
            true
        })
    }

    /// Despawns the runtime object a key spawned; returns whether it was live.
    ///
    /// The key map is cleared with the neutral dynamic scene by a level
    /// change or a demonstration respawn, so a stale key never resolves to an
    /// object of another install.
    pub fn despawn_runtime_model(&mut self, key: u64) -> bool {
        self.renderer.despawn_runtime_model(key)
    }

    /// Removes runtime models in one GPU membership publication.
    pub fn despawn_runtime_models(&mut self, keys: &[u64]) -> usize {
        self.renderer.despawn_runtime_models(keys)
    }

    /// Moves a live runtime object; returns whether it was live.
    ///
    /// The object keeps its mesh, scale and material. The write reaches the
    /// GPU through [`Self::update_dynamic`]'s sync, so it forces no geometry
    /// re-upload.
    pub fn set_runtime_transform(
        &mut self,
        key: u64,
        position: [f32; 3],
        yaw_degrees: f32,
    ) -> bool {
        self.renderer
            .set_runtime_transform(key, position, yaw_degrees)
    }

    /// Sets a live runtime model's rigid pose, preserving mesh, scale and material.
    ///
    /// `orientation` is a normalized quaternion in `[x, y, z, w]` order.
    /// Invalid positions or zero/non-finite rotations are refused. The next
    /// dynamic update refreshes bounds and lighting without a geometry upload.
    pub fn set_runtime_model_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        self.renderer
            .set_runtime_model_pose(key, position, orientation)
    }

    /// Projects a remote character's prop without moving the local shot receiver.
    pub(crate) fn pose_replica(
        &mut self,
        key: u64,
        pose: crate::engine::scene::ReplicaPose,
    ) -> bool {
        self.renderer.pose_replica(key, pose)
    }

    /// Hides or restores a retained runtime model without reloading geometry.
    /// Hidden objects retain their key and budget; ordinary dynamic updates
    /// refresh movable visibility and restored lighting. Returns whether the
    /// key addresses a live model.
    pub fn set_runtime_model_visible(&mut self, key: u64, visible: bool) -> bool {
        self.renderer.set_runtime_model_visible(key, visible)
    }

    /// Publishes a visible model's interpolated physics pose without
    /// reapplying an identical placement.
    pub(crate) fn publish_physics_prop_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) {
        let _published = self.publish_visible_model_pose(key, position, orientation);
    }

    /// The cached slot is repaired after removals. An absent or invalid part
    /// returns false so the owner can retire the rest of an assembly.
    pub(crate) fn publish_visible_model_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        self.renderer
            .publish_visible_model_pose(key, position, orientation)
    }

    /// Explicit trace snapshot of live pose, sampled HDR and published uniforms.
    /// Missing runtime keys return `None`; this performs no GPU readback.
    #[must_use]
    pub fn runtime_model_lighting_snapshot(&self, key: u64) -> Option<serde_json::Value> {
        self.renderer.runtime_model_lighting_snapshot(key)
    }

    /// Selects the object's emission scale (the runtime material-variant
    /// effect).
    ///
    /// The scale multiplies every primitive emission the object draws, so
    /// `0.0` switches its emission off. Returns whether the key held a live
    /// object and the scale was accepted.
    pub fn set_runtime_emission(&mut self, key: u64, scale: f32) -> bool {
        self.renderer.set_runtime_emission(key, scale)
    }

    /// Live runtime-spawned object count for budget diagnostics.
    #[must_use]
    pub fn runtime_spawn_count(&self) -> usize {
        self.renderer.runtime_spawn_count()
    }

    /// Republishes every door leaf's angle from the gameplay state.
    ///
    /// The drawn slab and the physical collider read the same door angle, so
    /// this is the one hand-off that keeps them in agreement.
    pub fn sync_elevators(&mut self, elevators: &[crate::engine::elevator::Elevator]) {
        self.renderer.sync_elevators(elevators);
    }
    pub fn sync_electrical_panels(&mut self, panels: &[crate::engine::electrical_panel::Panel]) {
        self.renderer.sync_electrical_panels(panels);
    }
    pub fn freeze_transition(&mut self) {
        self.renderer.freeze_transition();
    }
    pub fn end_transition(&mut self) {
        self.renderer.end_transition();
    }
    #[must_use]
    pub const fn transition_frozen(&self) -> bool {
        self.renderer.transition_frozen()
    }

    pub fn sync_doors(&mut self, doors: &crate::engine::door::Doors) {
        self.renderer.sync_doors(doors);
    }

    /// Publish gameplay's current fixture states to light sources, shadow
    /// residency, diffuse history, reflection captures and visible faces.
    pub fn apply_light_toggles(&mut self, toggles: &[(usize, bool)]) {
        self.renderer.apply_light_toggles(toggles);
    }

    /// Change a source's focused-water contribution.
    pub fn set_caustics_source(
        &mut self,
        id: &str,
        on: Option<bool>,
        intensity: Option<f32>,
        color: Option<[f32; 3]>,
    ) -> bool {
        self.renderer.set_caustics_source(id, on, intensity, color)
    }

    /// Changes the focused-water tint and animation for one installed volume.
    pub fn set_caustics_water(
        &mut self,
        index: usize,
        tint: Option<[f32; 3]>,
        speed: Option<f32>,
        strength: Option<f32>,
    ) -> bool {
        self.renderer
            .set_caustics_water(index, tint, speed, strength)
    }

    /// Bounded installed source/volume state for explicit native diagnostics.
    #[must_use]
    pub fn caustics_diagnostics(&self) -> serde_json::Value {
        self.renderer.caustics_diagnostics()
    }

    /// The installed level's door count and the number that spawned to draw.
    #[must_use]
    pub const fn door_render_counts(&self) -> (usize, usize) {
        self.renderer.door_render_counts()
    }

    /// Spawns every placed prop that authors `float` on its water surface.
    pub fn set_floating_props(&mut self, level: &LevelDef) -> usize {
        self.renderer.set_floating_props(level)
    }

    /// Installs (or re-installs) the level's ambient effect emitters.
    ///
    /// Idempotent: the level install already built and uploaded the steam
    /// plumes from the resolved material table; this call re-uploads only if
    /// the GPU side is missing and ignores a level other than the installed
    /// one. Returns the number of live emitters.
    pub fn set_level_effects(&mut self, level: &LevelDef) -> usize {
        self.renderer.set_level_effects(level)
    }

    /// Enables or disables one authored effect emitter at runtime.
    pub fn set_effect_enabled(&mut self, authored_index: usize, enabled: bool) -> bool {
        self.renderer.set_effect_enabled(authored_index, enabled)
    }

    /// Selects the already prepared alternate weather, retaining the world.
    pub fn set_weather_alternate(&mut self, alternate: bool) -> bool {
        self.renderer.set_weather_alternate(alternate)
    }

    pub fn set_weather_strength(&mut self, strength: f32, transition_seconds: f32) -> bool {
        self.renderer
            .set_weather_strength(strength, transition_seconds)
    }

    pub fn set_weather_cycle(&mut self, enabled: bool) -> bool {
        self.renderer.set_weather_cycle(enabled)
    }

    pub fn update_weather(&mut self, delta_seconds: f32) {
        self.renderer.update_weather(delta_seconds);
    }

    #[must_use]
    pub const fn weather_state(&self) -> (f32, f32, bool) {
        self.renderer.weather_state()
    }

    /// Advances each actor's pose before socket-attached props resolve.
    /// Publish lighting and GPU data with [`Self::sync_characters`] after the
    /// frame's final dynamic update. Returns motion and completed cues.
    pub fn advance_characters(
        &mut self,
        delta_seconds: f32,
        frames: &[EntityFrame],
    ) -> crate::engine::render::CharacterUpdate {
        self.renderer.advance_characters(delta_seconds, frames)
    }

    /// Publishes characters against the final shared movable visibility.
    pub fn sync_characters(&mut self) {
        self.renderer.sync_characters();
    }

    /// Spawns an animatable runtime actor through the character path.
    ///
    /// `model` is a catalogue registry id (such as `rat`) or a direct model
    /// path, resolved exactly like [`Self::spawn_runtime_model`]. The actor is
    /// lit by the installed scene at its current position and
    /// animates through the ordinary clip path, driven by an [`EntityFrame`]
    /// addressed to `instance_id`. Spawning a live instance id replaces that
    /// actor. The actor becomes visible on the next [`Self::sync_characters`]
    /// sync.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the model cannot be animated (the caller falls back
    /// to the dynamic path) or the scene refused the placement: no installed
    /// level or lighting, a non-finite position or a non-positive scale, or a
    /// full character budget.
    pub fn spawn_runtime_character(
        &mut self,
        instance_id: &str,
        model: &str,
        position: [f32; 3],
        yaw_degrees: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.renderer
            .spawn_runtime_character(instance_id, model, position, yaw_degrees, scale)
    }

    /// Whether a runtime actor with this id is already resident.
    #[must_use]
    pub fn has_runtime_character(&self, instance_id: &str) -> bool {
        self.renderer.has_runtime_character(instance_id)
    }

    /// Whether a replicated actor may resolve this model from the catalog.
    #[must_use]
    pub fn admits_runtime_character_asset(&self, model: &str) -> bool {
        self.renderer.admits_runtime_character_asset(model)
    }

    /// Removes a runtime actor; true when one existed.
    ///
    /// The GPU side is rebuilt by the next [`Self::sync_characters`].
    pub fn despawn_runtime_character(&mut self, instance_id: &str) -> bool {
        self.renderer.despawn_runtime_character(instance_id)
    }

    /// Moves a live runtime actor; true when one existed.
    ///
    /// The actor keeps its model, scale and playback; the write reaches the
    /// GPU through the next [`Self::sync_characters`] sync.
    pub fn set_runtime_character_transform(
        &mut self,
        instance_id: &str,
        position: [f32; 3],
        yaw_degrees: f32,
    ) -> bool {
        self.renderer
            .set_runtime_character_transform(instance_id, position, yaw_degrees)
    }

    /// Sets a runtime character's full rigid pose while keeping its own rig.
    /// Invalid positions and zero/non-finite rotations are refused.
    /// # Errors
    /// Rejects missing actors, invalid assets or exhausted runtime budgets.
    pub fn set_runtime_character_texture(
        &mut self,
        id: &str,
        texture: Option<&str>,
    ) -> Result<(), String> {
        self.renderer.set_runtime_character_texture(id, texture)
    }

    /// Changes one actor's linear albedo without replacing its shared asset.
    pub fn set_runtime_character_tint(&mut self, id: &str, tint: [f32; 3]) -> bool {
        self.renderer.set_runtime_character_tint(id, tint)
    }

    pub fn set_runtime_character_pose(
        &mut self,
        instance_id: &str,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        self.renderer
            .set_runtime_character_pose(instance_id, position, orientation)
    }

    /// Drives a runtime character through the shared locomotion animator.
    /// Explicit entity frames still take priority over this retained snapshot.
    pub fn set_runtime_character_locomotion(
        &mut self,
        instance_id: &str,
        locomotion: LocomotionSnapshot,
    ) -> bool {
        self.renderer
            .set_runtime_character_locomotion(instance_id, locomotion)
    }

    pub(crate) fn set_authored_grip(&mut self, id: &str, grip: crate::engine::scene::AuthoredGrip) {
        self.renderer.set_authored_grip(id, grip);
    }

    pub(crate) fn set_player_hands(
        &mut self,
        id: &str,
        hands: &crate::engine::scene::PlayerHands,
    ) -> bool {
        self.renderer.set_player_hands(id, hands)
    }

    pub(crate) fn player_tool_pose(&self, id: &str) -> Option<crate::engine::tools::ToolViewPose> {
        self.renderer.player_tool_pose(id)
    }

    /// Controls the player's right-arm wave independently of locomotion.
    pub(crate) fn set_player_wave(&mut self, instance_id: &str, request: PlayerWave) -> bool {
        self.renderer.set_player_wave(instance_id, request)
    }

    /// Uses unscaled time for one runtime actor's next animation pass.
    /// Non-finite or negative deltas are refused; the override is consumed once.
    pub fn set_runtime_character_frame_delta(
        &mut self,
        instance_id: &str,
        delta_seconds: f32,
    ) -> bool {
        self.renderer
            .set_runtime_character_frame_delta(instance_id, delta_seconds)
    }

    /// Retains an attached glow for a runtime visual, following its full pose.
    /// Invalid cues or a full light budget leave the previous glow untouched.
    /// `None` immediately removes the retained light.
    pub fn set_runtime_character_glow(
        &mut self,
        instance_id: &str,
        glow: Option<crate::engine::entity::GlowCue>,
    ) -> bool {
        self.renderer.set_runtime_character_glow(instance_id, glow)
    }

    /// Hides/restores a retained character, its occlusion and attached glow.
    pub fn set_runtime_character_visible(&mut self, instance_id: &str, visible: bool) -> bool {
        self.renderer
            .set_runtime_character_visible(instance_id, visible)
    }

    /// The number of live animated characters in the current level.
    #[must_use]
    pub const fn character_count(&self) -> usize {
        self.renderer.character_count()
    }

    pub(crate) fn placed_character_count(&self) -> usize {
        self.renderer.placed_character_count()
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
        self.renderer.start_ragdoll(id, world, velocity)
    }
    /// # Errors
    /// Rejects missing actors, invalid assets or exhausted runtime budgets.
    pub fn start_ragdoll_from_body(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
        velocity: glam::Vec3,
    ) -> Result<(), String> {
        self.renderer.start_ragdoll_from_body(id, world, velocity)
    }

    pub fn cancel_ragdoll(&mut self, id: &str, world: &mut crate::engine::physics::ItemWorld) {
        self.renderer.cancel_ragdoll(id, world);
    }
    pub fn reset_ragdoll(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
    ) -> bool {
        self.renderer.reset_ragdoll(id, world)
    }
    pub fn sync_ragdolls(&mut self, world: &crate::engine::physics::ItemWorld) {
        self.renderer.sync_ragdolls(world);
    }
    /// Exact placement and local skeleton while native physics owns a character.
    #[must_use]
    pub(crate) fn character_physical_pose(
        &self,
        id: &str,
    ) -> Option<super::PhysicalCharacterPose<'_>> {
        self.renderer.character_physical_pose(id)
    }

    /// Current posed node matrix, for actual physical prop attachment.
    #[must_use]
    pub fn character_socket_transform(&self, id: &str, socket: &str) -> Option<glam::Mat4> {
        self.renderer.character_socket_transform(id, socket)
    }

    /// True only when the currently loaded actor has the authored clip.
    #[must_use]
    pub fn character_has_clip(&self, id: &str, clip: &str) -> bool {
        self.renderer.character_has_clip(id, clip)
    }

    pub(crate) fn character_clip_progress(&self, id: &str, clip: &str) -> Option<f32> {
        self.renderer.character_clip_progress(id, clip)
    }

    pub(crate) fn character_clip_time(&self, id: &str, clip: &str) -> Option<f32> {
        self.renderer.character_clip_time(id, clip)
    }

    pub(crate) fn fit_feltling_bell_reach(
        &mut self,
        id: &str,
        grip: glam::Mat4,
        item: glam::Mat4,
        weight: f32,
    ) -> Option<f32> {
        self.renderer
            .fit_feltling_bell_reach(id, grip, item, weight)
    }

    pub(crate) fn begin_feltling_bell_lift(&mut self, id: &str) {
        self.renderer.begin_feltling_bell_lift(id);
    }

    /// Actual current posed geometry bounds, independent of culling padding.
    #[must_use]
    pub fn character_posed_bounds(&self, id: &str) -> Option<crate::engine::spatial::Aabb> {
        self.renderer.character_posed_bounds(id)
    }

    #[must_use]
    pub fn character_strike_bounds(&self, id: &str) -> Option<crate::engine::spatial::Aabb> {
        self.renderer.character_strike_bounds(id)
    }

    /// World bounds of the actual carried prop resource.
    #[must_use]
    pub fn runtime_model_world_bounds(&self, key: u64) -> Option<crate::engine::spatial::Aabb> {
        self.renderer.runtime_model_world_bounds(key)
    }

    pub(crate) fn set_actor_membership(&mut self, id: &str, active: bool) -> bool {
        self.renderer.set_actor_membership(id, active)
    }

    /// Explicit presence of either a placed or spawned character.
    pub fn set_character_visible(&mut self, id: &str, visible: bool) -> bool {
        self.renderer.set_character_visible(id, visible)
    }

    /// Read-only character clocks/socket evidence for explicit native tracing.
    #[must_use]
    pub fn character_animation_diagnostics(&self, frames: &[EntityFrame]) -> serde_json::Value {
        self.renderer.character_animation_diagnostics(frames)
    }

    /// Applies the player presentation preference without rebuilding lighting.
    pub fn set_blood_enabled(&mut self, enabled: bool) {
        self.renderer.set_blood_enabled(enabled);
    }
    pub fn clear_blood(&mut self) {
        self.renderer.clear_blood();
    }
    pub fn pistol_impact(
        &mut self,
        origin: glam::Vec3,
        segment: glam::Vec3,
        ignored: &str,
        fallback_segment: impl FnOnce() -> glam::Vec3,
    ) -> Option<super::ShotImpact> {
        self.renderer
            .pistol_impact(origin, segment, ignored, fallback_segment)
    }
    #[must_use]
    pub fn pistol_static_entity(&self, impact: &super::ShotImpact) -> Option<&str> {
        self.renderer.pistol_static_entity(impact)
    }
    #[must_use]
    pub const fn pistol_mark_count(&self) -> usize {
        self.renderer.pistol_mark_count()
    }
    #[must_use]
    pub fn pistol_diagnostics(&self) -> serde_json::Value {
        self.renderer.pistol_diagnostics()
    }
    pub fn emit_blood(&mut self, request: super::BloodEmission) {
        self.renderer.emit_blood(request);
    }
    #[must_use]
    pub fn blood_diagnostics(&self) -> serde_json::Value {
        self.renderer.blood_diagnostics()
    }
    #[must_use]
    pub const fn dynamic_scene(&self) -> &DynamicScene {
        self.renderer.dynamic_scene()
    }

    /// Enables or disables frustum culling (benchmark switch).
    pub const fn set_culling(&mut self, enabled: bool) {
        self.renderer.set_culling(enabled);
    }

    /// Prepares first-use graphics without blocking the player's event loop.
    /// Surface and frame operations stay on the calling thread.
    ///
    /// # Errors
    /// Returns a device or pipeline-worker failure.
    pub fn prepare_startup_pipelines(&mut self) -> Result<bool, String> {
        self.renderer.prepare_startup_pipelines()
    }

    pub(crate) fn retire_startup_pipelines(&mut self) -> bool {
        self.renderer.retire_startup_pipelines()
    }

    /// Acquire a clear frame for UI only. No live world or previous scene
    /// may be visible through this frame, including in a readback.
    pub(crate) fn render_backdrop(&mut self) {
        self.renderer.render_backdrop();
    }

    /// Upload a tightly packed 16:9 sRGB poster or video frame. The menu is
    /// opaque. Invalid dimensions or byte counts leave the previous image intact.
    pub(crate) fn set_menu_frame(
        &mut self,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<(), String> {
        self.renderer.set_menu_frame(width, height, rgba)
    }

    pub(crate) fn clear_menu_frame(&mut self) {
        self.renderer.clear_menu_frame();
    }

    /// Draw the current menu image, or the ordinary UI clear while it loads.
    pub(crate) fn render_menu_backdrop(&mut self) {
        self.renderer.render_menu_backdrop();
    }

    /// Renders one frame's scene from `camera`.
    pub fn render_scene(&mut self, camera: RenderCamera) {
        self.renderer.render_scene(camera, None, false);
    }

    pub(crate) fn relight_editor(
        &mut self,
        level: crate::engine::level::LevelDef,
    ) -> Result<std::sync::Arc<super::LevelMesh>, String> {
        self.renderer.relight_editor(level)
    }

    /// A workspace clip restricts scene rasterization beneath opaque docks.
    /// Projection, picking and the UI still use the complete drawable.
    pub(crate) fn render_workspace(
        &mut self,
        camera: RenderCamera,
        workspace: Option<[f32; 4]>,
        inspection: bool,
    ) {
        self.renderer.render_scene(camera, workspace, inspection);
    }

    /// Updates the small visible PNG list; the backend reuses unchanged uploads.
    pub fn set_ui_images(&mut self, images: Vec<super::UiImage>) {
        self.renderer.set_ui_images(images);
    }

    /// Selects the committed antialiased editor font independently of world quality.
    pub fn set_editor_ui(&mut self) {
        self.renderer.set_editor_ui();
    }

    /// Renders the 2D UI vertex list.
    ///
    /// The HUD draws into the frame `render_scene` acquired, with depth testing
    /// off and straight-alpha blending.
    pub fn render_ui(&mut self, ui_vertices: &[Vertex]) {
        self.renderer.render_ui(ui_vertices);
    }

    /// Waits for submitted GPU work to finish (benchmark diagnostic).
    pub fn finish(&self) {
        self.renderer.finish();
    }

    /// Reads back the last rendered scene as an image.
    ///
    /// The post path re-encodes the finished frame after the resolve and the
    /// HUD and copies it to a raw capture texture.
    ///
    /// # Errors
    ///
    /// Reports why a frame cannot be read back (an empty drawable, no rendered
    /// frame, no built world pipeline or depth target, or a GPU read-back
    /// failure).
    pub fn capture_default_framebuffer(&mut self) -> Result<RawImage, String> {
        self.renderer.capture_default_framebuffer()
    }

    /// Requests detailed stats for subsequent surface submissions.
    pub(crate) const fn enable_render_stats(&mut self) {
        self.renderer.enable_render_stats();
    }

    /// Counters for the most recently submitted frame if requested, otherwise defaults.
    #[must_use]
    pub const fn render_stats(&self) -> RenderStats {
        self.renderer.render_stats()
    }

    /// Latest completed hardware render-pass timing or the reason it is not
    /// available. Ordinary frame readback never waits.
    #[must_use]
    pub const fn gpu_timing(&self) -> GpuTiming {
        self.renderer.gpu_timing()
    }

    pub(crate) fn auto_quality_limits(&self, aa: AntiAliasing) -> (QualityLevel, TextureQuality) {
        self.renderer.auto_quality_limits(aa)
    }

    pub(crate) const fn frame_id(&self) -> u64 {
        self.renderer.frame_id()
    }

    pub(crate) const fn acquire_wait(&self) -> Option<std::time::Duration> {
        self.renderer.acquire_wait()
    }

    pub(crate) const fn display_paced(&self) -> bool {
        self.renderer.display_paced()
    }

    pub(crate) const fn set_gpu_timing_requested(&mut self, requested: bool) {
        self.renderer.set_gpu_timing_requested(requested);
    }

    /// Actual configured presentation mode, for native performance receipts.
    #[must_use]
    pub const fn presentation_mode(&self) -> &'static str {
        self.renderer.presentation_mode()
    }

    /// Cost and shape of the most recently built level.
    #[must_use]
    pub const fn level_stats(&self) -> LevelBuildStats {
        self.renderer.level_stats()
    }

    /// Decoded prop-model statistics.
    #[must_use]
    pub fn prop_asset_stats(&self) -> PropAssetStats {
        self.renderer.prop_asset_stats()
    }

    /// Real prop draw calls in the current level.
    #[must_use]
    pub fn prop_draw_count(&self) -> usize {
        self.renderer.prop_draw_count()
    }

    /// Cullable static batches in the current level.
    #[must_use]
    pub fn static_batch_count(&self) -> usize {
        self.renderer.static_batch_count()
    }

    /// Static batches per surface family, for the developer log.
    #[must_use]
    pub fn static_batch_family_breakdown(&self) -> [usize; SurfaceKind::ALL.len()] {
        self.renderer.static_batch_family_breakdown()
    }
}
