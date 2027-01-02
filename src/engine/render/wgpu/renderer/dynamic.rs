//! Publish moving meshes, character poses, effect geometry and frame updates.

use super::super as gpu;
use super::WgpuRenderer;
use super::diagnostics::{cpu_trace_finish, cpu_trace_start};
use crate::engine::logging;
use crate::engine::render::RenderCamera;
use crate::engine::render::cpu::character::EntityFrame;
use crate::engine::render::cpu::dynamic::{
    DynamicId, DynamicObject, DynamicScene, DynamicUpdate, SpawnOrientation,
};
use crate::engine::scene::PlayerWave;
use gpu::character::{CharacterUploadContext, WgpuCharacters};
use gpu::dynamic::{DynamicUploadContext, GeometryUpload, WgpuDynamic};
use gpu::effects::WgpuEffects;
use gpu::reflections::ProbeCube;
use gpu::world::prepare_world_frame;
use std::sync::Arc;

/// Where one installed door stands: its hinge and closed-leaf yaw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct DoorPlacement {
    /// World position of the leaf's bottom hinge edge.
    hinge: [f32; 3],
    /// Yaw of the closed leaf, in degrees.
    yaw_degrees: f32,
}

/// The dynamic object handles one door draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct DoorDraw {
    /// The static frame's object, spawned once per install.
    frame: Option<DynamicId>,
    /// The moving leaf's object, transformed every frame.
    leaf: Option<DynamicId>,
    leaf_hidden: bool,
}

pub(super) type DoorSources = Vec<(DoorPlacement, crate::engine::render::cpu::doors::DoorModels)>;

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

impl WgpuRenderer {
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
    pub fn emit_blood(&mut self, request: crate::engine::render::cpu::blood::BloodEmission) {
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
            crate::engine::render::cpu::blood::SurfaceFrame {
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
        crate::engine::render::cpu::blood::StaticPistolTarget::at_impact(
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

    fn create_pistol_decal_gpu(&mut self) -> Result<gpu::effects::WgpuBlood, String> {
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
            gpu::texture::TextureSemantic::BaseColorDisplay,
            self.texture_quality,
        );
        Ok(gpu::effects::WgpuBlood::new(&self.device, loaded))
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
    pub(super) fn prepare_door_sources(
        level: &crate::engine::level::LevelDef,
        materials: &crate::engine::materials::MaterialTable,
    ) -> DoorSources {
        let mut sources = DoorSources::new();
        for def in &level.doors {
            let frame = level.door_frame(def);
            let Some(models) =
                crate::engine::render::cpu::doors::build_door_models(def, materials, frame)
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

    pub(super) fn spawn_level_doors(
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
    pub(super) fn upload_effects(&mut self) {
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
    pub(super) fn upload_dynamic(&mut self) {
        self.runtime_dynamic_dirty = true;
        self.advance_runtime_dynamic();
    }

    pub(super) fn cancel_runtime_dynamic(&mut self) {
        if let Some(upload) = self.runtime_dynamic.take() {
            self.retire_runtime_geometry(upload.allocated_bytes());
        }
    }

    pub(super) fn retire_runtime_geometry(&mut self, bytes: u64) {
        if bytes != 0 && self.upload_complete.is_some() {
            self.retiring_runtime_dynamic_copy = true;
        }
        self.retire_dynamic_bytes(bytes);
    }

    pub(super) fn retire_dynamic_bytes(&mut self, bytes: u64) {
        if bytes != 0 {
            self.retiring_dynamic_bytes = self.retiring_dynamic_bytes.saturating_add(bytes);
            self.fence_upload();
        }
    }

    pub(super) fn drop_dynamic_geometry(&mut self) {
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

    pub(super) fn publish_dynamic(&mut self, geometry: GeometryUpload, reuse_draws: bool) {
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

    /// Upload character geometry after the scene bindings are available.
    /// Captures use fallback reflection views to avoid feedback.
    pub(super) fn ensure_character_blend_pipelines(&mut self) {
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

    pub(super) fn upload_characters_gpu(&mut self) {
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

    pub(super) fn prepare_frame_geometry(
        &mut self,
        camera: RenderCamera,
    ) -> gpu::world::WorldFrame {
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
        frame
    }

    pub(super) fn sync_view_effects(&mut self, frame: &gpu::world::WorldFrame) {
        if let Some(sky) = self.sky.as_ref()
            && let Some(pipeline) = self.sky_pipeline.as_mut()
        {
            let storm = self.effects.snow().map_or(
                [0.0; 4],
                crate::engine::render::cpu::snow::SnowScene::sky_storm,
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
            self.blood_gpu = Some(gpu::effects::WgpuBlood::new(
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
    }
}
