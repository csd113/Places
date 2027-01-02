//! Stage a replacement beside the displayed scene and commit only a complete world.

use super::super as gpu;
use super::budget::{DYNAMIC_RESERVE, MapGpuPlan};
use super::dynamic::{DoorDraw, DoorSources};
use super::runtime_models::RuntimeObject;
use super::scene_lighting::LevelEmissionAnimations;
use super::upload::UploadPhase;
use super::{GraphicsConfig, WgpuRenderer, scene_lighting};
use crate::engine::lighting::transport::TransportScene;
use crate::engine::loader::LoadedLevel;
use crate::engine::logging;
use crate::engine::render::cpu::atmosphere::LevelFog;
use crate::engine::render::cpu::character::CharacterScene;
use crate::engine::render::cpu::dynamic::DynamicScene;
use crate::engine::render::cpu::dynamic_visibility::DynamicVisibility;
use crate::engine::render::cpu::effects::EffectScene;
use crate::engine::render::cpu::level_build::LevelBuild;
use crate::engine::render::cpu::materials::MaterialRenderState;
use crate::engine::render::cpu::stats::{LevelBuildStats, RenderStats};
use gpu::decals::WgpuDecals;
use gpu::dynamic::{GeometryUpload, WgpuDynamic};
use gpu::material::WorldMaterials;
use gpu::props::{PropUpload, WgpuProps};
use gpu::reflections::ReflectionTargets;
use gpu::sky::WgpuSky;
use gpu::texture::TextureCache;
use gpu::world::{WgpuWorldGeometry, WorldTextures};
use std::collections::HashMap;
use std::sync::Arc;

/// New-level models, placements and CPU emitters. Dynamic IDs stay on
/// the renderer so the old and incoming scenes can never share an ID.
pub(in crate::engine::render) struct PreparedDraws {
    pub(in crate::engine::render) items: Option<Vec<crate::engine::render::InitialItem>>,
    pub(super) spawns: crate::engine::props::SpawnAssets,
    pub(super) doors: DoorSources,
    elevators: crate::engine::render::cpu::elevators::Draws,
    pub(super) panels: Vec<crate::engine::electrical_panel::Panel>,
    pub(super) effects: EffectScene,
    targets: Vec<crate::engine::render::cpu::blood::StaticPistolTarget>,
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
        let mut elevators = crate::engine::render::cpu::elevators::Draws::default();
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
        let targets = crate::engine::render::cpu::blood::StaticPistolTarget::from_level(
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

pub(super) struct LevelDynamic {
    runtime_objects: HashMap<u64, RuntimeObject>,
    pub(super) scene: DynamicScene,
    pub(super) visibility: DynamicVisibility,
    pub(super) door_sources: DoorSources,
    door_objects: Vec<DoorDraw>,
    elevators: crate::engine::render::cpu::elevators::Draws,
    panels: crate::engine::render::cpu::electrical_panels::Draws,
}

pub(super) struct PreparedDynamic {
    pub(super) level: Option<LevelDynamic>,
    pub(super) geometry: GeometryUpload,
}

/// Resources for a new world stay separate until every upload is ready.
pub(super) struct PreparedInstall {
    pub(super) loaded: Arc<LoadedLevel>,
    pub(super) build: Arc<LevelBuild>,
    pub(super) assets: crate::engine::props::PropAssets,
    pub(super) characters: CharacterScene,
    preserve_playback: bool,
    pub(super) textures: TextureCache,
    pub(super) graphics: GraphicsConfig,
    pub(super) materials: MaterialRenderState,
    pub(super) transport: Option<Arc<crate::engine::lighting::transport::TransportScene>>,
    pub(super) setup: Option<scene_lighting::Setup>,
    pub(super) rays: Option<crate::engine::lighting::transport::tracing::Mesh>,
    pub(super) ready_lighting: Option<scene_lighting::Ready>,
    pub(super) fixture_sheets: Vec<Arc<gpu::texture::GpuTexture>>,
    pub(super) world: Option<WgpuWorldGeometry>,
    pub(super) world_upload: Option<gpu::world::WorldUpload>,
    pub(super) draws: Option<Box<PreparedDraws>>,
    pub(super) texture_sources: std::collections::VecDeque<gpu::texture::TextureSource>,
    pub(super) auxiliary_texture_budget: gpu::texture::AuxiliaryTextureBudget,
    pub(super) incoming_peak: u64,
    pub(super) transfer_limit: u64,
    pub(super) dynamic: Option<PreparedDynamic>,
    incoming_resident: Option<u64>,
    pub(super) texture_job: Option<gpu::texture::TextureJob>,
    pub(super) texture_ready: std::collections::VecDeque<gpu::texture::PreparedImage>,
    pub(super) upload_error: Option<String>,
    pub(super) auxiliary_sources: Option<std::collections::VecDeque<gpu::texture::TextureSource>>,
    pub(super) retained_character_generation: Option<u64>,
    pub(super) commit_images: Vec<gpu::texture::TextureSource>,
    pub(super) auxiliary_images: std::collections::HashSet<gpu::texture::TextureKey>,
    pub(super) sky_plan: Option<gpu::sky::SkyPlan>,
    pub(super) sky_cursor: usize,
    pub(super) uploaded_sky: Option<WgpuSky>,
    pub(super) texture_outcome: gpu::texture::CacheOutcome,
    pub(super) world_textures: Option<WorldTextures>,
    pub(super) world_materials: Option<WorldMaterials>,
    pub(super) props: Option<PropUpload>,
    pub(super) prop_cursor: usize,
    pub(super) phase: UploadPhase,
    pub(super) prepared_caustics: Option<gpu::caustics::PreparedCaustics>,
    prepared_float_count: usize,
    pub(super) uploaded_caustics: Option<gpu::caustics::Caustics>,
    pub(super) uploaded_decals: Option<WgpuDecals>,
    pub(super) decal_upload: Option<gpu::decals::DecalUpload>,
}

struct UploadedLevel {
    draws: PreparedDraws,
    sky: Option<WgpuSky>,
    fixture_sheets: Vec<Arc<gpu::texture::GpuTexture>>,
    world: WgpuWorldGeometry,
    world_textures: WorldTextures,
    world_materials: WorldMaterials,
    props: WgpuProps,
    // The caustics phase also stages an empty binding for levels without water.
    caustics: gpu::caustics::Caustics,
    decals: Option<WgpuDecals>,
}

fn keep_idle_texture_cache() -> bool {
    cfg!(feature = "visual-diagnostics")
        && std::env::var("PLACES_BENCH").as_deref() == Ok("1")
        && std::env::var("PLACES_BENCH_KEEP_IDLE_TEXTURES").as_deref() == Ok("1")
}

impl WgpuRenderer {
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
        self.water_interactions = gpu::water::Interactions::default();
        self.reset_refraction();
        self.installed_level = None;
        self.level_id = None;
        self.live = None;
        self.world_surfaces = None;
        self.clear_blood();
        self.static_visibility = gpu::lighting_visibility::StaticVisibility::new(&self.device);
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
        self.elevator_draws = crate::engine::render::cpu::elevators::Draws::default();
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
            crate::engine::render::cpu::reflections::ReflectionRouting::default();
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
        self.caustics = gpu::caustics::Caustics::empty(&self.device, &self.textures);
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
            auxiliary_texture_budget: gpu::texture::AuxiliaryTextureBudget::default(),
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
            sky_plan: gpu::sky::SkyPlan::new(
                loaded.catalog.assets(),
                crate::engine::assets::resolve_asset_root().as_deref(),
                &loaded.level,
                self.graphics_requested.textures,
            ),
            loaded,
            sky_cursor: 0,
            uploaded_sky: None,
            texture_outcome: gpu::texture::CacheOutcome::Reused,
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

    pub fn set_prepared_caustics(&mut self, prepared: Option<gpu::caustics::PreparedCaustics>) {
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

    pub(super) const fn retire_prepared(&mut self, pending: &PreparedInstall) {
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
        let mut panels = crate::engine::render::cpu::electrical_panels::Draws::default();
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

    pub(super) fn retains_playback(&self, pending: &PreparedInstall) -> bool {
        pending.preserve_playback
            && self.level_id.as_deref() == Some(pending.loaded.level.id.as_str())
    }

    pub(super) fn plan_prepared_dynamic(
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
            gpu::texture::PREPARED_COPY_BYTES,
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

    pub(super) fn verify_prepared_install(&self, pending: &PreparedInstall) -> Result<(), String> {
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

    pub(super) fn commit_prepared_install(
        &mut self,
        mut pending: PreparedInstall,
    ) -> Result<(), String> {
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
}
