//! Lighting participates in the ordinary world admission, upload, fence and
//! publication sequence. A preset change replaces only its dependent targets.

use super::super as gpu;
use super::diagnostics::{cpu_trace_finish, cpu_trace_start};
use super::install::PreparedInstall;
use super::{GraphicsConfig, WgpuRenderer};
use crate::engine::lighting::flashlight::{
    Flashlight, PosedBlocker, PosedVisibilityCache, camera_attached_light,
};
use crate::engine::lighting::sources::Sources;
use crate::engine::lighting::transport::TransportScene;
use crate::engine::loader::LoadedLevel;
use crate::engine::quality::{QualityLevel, ReflectionQuality};
use crate::engine::render::cpu::SurfaceKind;
use crate::engine::render::cpu::animation::{AnimationEffect, EmissionAnimation};
use crate::engine::render::cpu::character::CharacterScene;
use crate::engine::render::cpu::dynamic::{DynamicId, DynamicScene};
use crate::engine::render::cpu::dynamic_visibility::DynamicVisibility;
use crate::engine::render::cpu::level_build::LevelBuild;
use crate::engine::render::cpu::reflections::{ReflectionRouting, routing_for_world};
use gpu::dynamic::WgpuDynamic;
use gpu::environment::EnvironmentBindings;
use gpu::lighting::{Lighting, Plan, Reuse, Staged, receiver_history};
use gpu::lighting_visibility::StaticVisibility;
use gpu::postprocess::PostProcess;
use gpu::reflections::{ProbeCube, ReflectionTargets, capture_bytes};
use gpu::world::{EnvironmentUniform, WorldPipeline};
use wgpu::util::DeviceExt;

// Partitions within MAP_GPU_WORLD_RESERVE, alongside the planar target,
// flashlight depth (two 2048² textures across a resize) and geometry.
// Grow beyond this partition only after checking the full world overlap.
const BODY_RESERVE: u64 = 32 * 1024 * 1024;
// Destination, two in-flight uploads and previous capacity during growth.
const BODY_COPIES: u64 = 4;

const fn body_excess(bytes: u64) -> u64 {
    bytes
        .saturating_mul(BODY_COPIES)
        .saturating_sub(BODY_RESERVE)
}

pub(super) struct Setup {
    pub(super) plan: Plan,
    pub(super) routing: ReflectionRouting,
    sources: Sources,
    capture_view: gpu::lighting::receivers::View,
    reflections: ReflectionQuality,
}

impl Setup {
    pub(super) fn measure(
        limits: &wgpu::Limits,
        capture_view: gpu::lighting::receivers::View,
        graphics: GraphicsConfig,
        loaded: &LoadedLevel,
        build: &LevelBuild,
        geometry: u64,
        water: &crate::engine::render::cpu::geometry::water::WaterSheets,
    ) -> Result<Self, String> {
        let level = &loaded.level;
        let sources = Sources::resolve(level, &build.placement);
        let plan = Plan::new(limits, graphics.lighting_quality, level, &sources, geometry)?;
        Ok(Self {
            plan,
            sources,
            capture_view,
            reflections: graphics.reflections,
            routing: routing_for_world(&build.mesh, water, &loaded.materials),
        })
    }

    pub(super) fn resident(&self) -> u64 {
        self.plan.resident().saturating_add(capture_bytes(
            self.reflections,
            self.routing.probe_points.len(),
            self.capture_view,
        ))
    }
}

pub(super) struct Ready {
    lighting: Lighting,
    visibility: StaticVisibility,
    targets: ReflectionTargets,
    routing: ReflectionRouting,
    reflections: ReflectionQuality,
}

impl WgpuRenderer {
    /// The editor worker has compared the complete non-light state with the
    /// admitted scene. Do the fallible part first, then publish face controls
    /// and the new semantic snapshot together, retaining all world resources.
    pub(crate) fn relight_editor(
        &mut self,
        level: crate::engine::level::LevelDef,
    ) -> Result<std::sync::Arc<crate::engine::render::LevelMesh>, String> {
        self.check_upload_device()?;
        let build = self
            .retained_build
            .as_ref()
            .ok_or("No resident preview geometry")?;
        let mesh = std::sync::Arc::clone(&build.mesh);
        let replacement = Sources::resolve(&level, &build.placement);
        // Applying the already visible draft can publish identical light data.
        if self
            .live
            .as_mut()
            .ok_or("No resident preview lighting")?
            .relight(replacement)?
        {
            self.prepare_switchable_lights(&level);
            self.reflection_targets.invalidate();
        }
        self.installed_level = Some(level);
        Ok(mesh)
    }

    fn programs(&self) -> &gpu::lighting::Programs {
        self.lighting_programs
            .get_or_init(|| gpu::lighting::Programs::new(&self.device))
    }

    pub(super) fn upload_lighting(&self, pending: &mut PreparedInstall) -> Result<Ready, String> {
        let _work = crate::engine::perf::workload::span("lighting_upload", 1);
        let setup = pending.setup.take().ok_or("Missing lighting plan")?;
        let rays = pending
            .rays
            .take()
            .ok_or("Missing packed visibility geometry")?;
        let ray_copy = crate::engine::perf::workload::span(
            "ray_copy",
            std::mem::size_of_val(rays.rows.as_slice()),
        );
        let geometry = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("lighting-ray-geometry"),
                contents: bytemuck::cast_slice(&rays.rows),
                usage: wgpu::BufferUsages::STORAGE,
            });
        drop(ray_copy);
        let program_time = crate::engine::perf::workload::span("lighting_programs", 1);
        let programs = self.programs();
        drop(program_time);
        let light_time = crate::engine::perf::workload::span("lighting_resources", 1);
        let staged = Staged::new(
            &self.device,
            &self.queue,
            programs,
            setup.plan,
            &pending.loaded.level,
            geometry,
            Reuse::default(),
        );
        let mut lighting = staged.publish(setup.sources);
        drop(light_time);
        let body_time = crate::engine::perf::workload::span("initial_visibility", 1);
        let visibility = self.stage_bodies(pending, &mut lighting)?;
        drop(body_time);
        let targets = ReflectionTargets::for_quality(
            &self.device,
            setup.reflections,
            &setup.routing.probe_points,
            &self.reflection_program,
        );
        Ok(Ready {
            lighting,
            visibility,
            targets,
            routing: setup.routing,
            reflections: setup.reflections,
        })
    }

    fn stage_bodies(
        &self,
        pending: &mut PreparedInstall,
        lighting: &mut Lighting,
    ) -> Result<StaticVisibility, String> {
        let total = self
            .resident_world_charge()
            .saturating_add(self.transition_attachment_bytes(pending.graphics.scale))
            .saturating_add(pending.incoming_peak)
            .saturating_add(pending.auxiliary_texture_budget.resident);
        let limit = self.gpu_budget.limit;
        if total > limit {
            return Err(format!(
                "Live lighting transition requires {total} bytes, budget {limit}"
            ));
        }
        let available = limit.saturating_sub(total).saturating_add(BODY_RESERVE) / BODY_COPIES;
        let mut visibility = StaticVisibility::for_world(&self.device, lighting.bindings.clone());
        pending
            .characters
            .set_real_self_shadows(self.real_character_self_shadows);
        let dynamic = pending
            .dynamic
            .as_ref()
            .ok_or("No prepared scene for lighting")?;
        let (actors, bodies) = dynamic
            .level
            .as_ref()
            .map_or((&self.characters, &self.dynamic_visibility), |level| {
                (&pending.characters, &level.visibility)
            });
        visibility
            .posed
            .update(&self.device, &self.queue, actors, available);
        let posed = visibility.posed.device_bytes();
        lighting.probes.update_geometry(
            &self.device,
            &self.queue,
            bodies,
            &visibility.posed,
            available.saturating_sub(posed),
        )?;
        let rigid = lighting.probes.body_bytes();
        let extra = body_excess(posed.saturating_add(rigid));
        pending.incoming_peak = pending.incoming_peak.saturating_add(extra);
        let _changed = visibility.bind_geometry(&lighting.probes);
        crate::engine::logging::info(format_args!(
            "[lighting-bodies] rigid={rigid} posed={posed} copies={BODY_COPIES} extra={extra} peak={} limit={limit}",
            total.saturating_add(extra)
        ));
        Ok(visibility)
    }

    fn body_bytes(&self) -> u64 {
        self.static_visibility.posed.device_bytes().saturating_add(
            self.live
                .as_ref()
                .map_or(0, |live| live.probes.body_bytes()),
        )
    }

    fn body_capacity(&self) -> u64 {
        let current = self.body_bytes();
        let base = self
            .resident_world_charge()
            .saturating_sub(body_excess(current))
            .saturating_add(self.pending_world_charge())
            .saturating_add(self.live_frame_bytes());
        let budget = self.gpu_budget.limit;
        budget
            .saturating_sub(base)
            .saturating_add(BODY_RESERVE)
            .saturating_div(BODY_COPIES)
            .max(current)
    }

    pub(super) fn sync_pose_visibility(&mut self) {
        let rigid = self
            .live
            .as_ref()
            .map_or(0, |live| live.probes.body_bytes());
        let available = self.body_capacity().saturating_sub(rigid);
        let generation = self.static_visibility.posed.generation;
        self.static_visibility
            .posed
            .update(&self.device, &self.queue, &self.characters, available);
        if self.static_visibility.posed.generation != generation {
            self.visibility_replaced();
        }
    }

    pub(super) fn publish_lighting(&mut self, mut ready: Ready, preserve: bool, shared: u64) {
        if preserve && let Some(previous) = &self.live {
            ready.lighting.inherit_controls(previous);
        }
        self.retiring_world_bytes = self
            .retiring_world_bytes
            .saturating_add(
                self.map_gpu_charge
                    .saturating_add(self.textures.runtime_extra_bytes())
                    .saturating_sub(shared),
            )
            .saturating_add(self.light_bytes());
        self.retire_planar();
        if let Some(shadow) = &mut self.flashlight_shadow {
            shadow.valid = false;
        }
        self.static_visibility = ready.visibility;
        self.live = Some(ready.lighting);
        self.reflection_targets = ready.targets;
        self.reflections.routing = ready.routing;
        self.reflections.set_quality(ready.reflections);
        self.reflections_enabled = ready.reflections.draws_probes();
        self.active_plane = None;
        self.active_probe = 0;
    }

    pub(super) fn cancel_lighting_change(&mut self) {
        if let Some(current) = &mut self.live {
            let bytes = current.cancel_prefill();
            if bytes != 0 {
                self.retiring_world_bytes = self.retiring_world_bytes.saturating_add(bytes);
                self.fence_upload();
            }
        }
    }

    fn new_reflections(
        &self,
        quality: ReflectionQuality,
    ) -> (ReflectionTargets, EnvironmentBindings) {
        let targets = ReflectionTargets::for_quality(
            &self.device,
            quality,
            &self.reflections.routing.probe_points,
            &self.reflection_program,
        );
        let environment = self.environment_for(&targets);
        (targets, environment)
    }

    /// Return true only after the new targets are visible to the draw path.
    pub(super) fn replace_light_targets(&mut self) -> Result<bool, String> {
        self.check_upload_device()?;
        let _ready = self.upload_window_available()?;
        let (Some(live), Some(level)) = (self.live.as_ref(), self.installed_level.as_ref()) else {
            return Ok(true);
        };
        if live.prefill_running() {
            return Ok(false);
        }
        let started = std::time::Instant::now();
        let request = self.graphics_requested;
        let old = self.graphics_applied;
        let primed = live.preparing();
        let plan = (!primed && old.lighting_quality != request.lighting_quality)
            .then(|| live.plan_for(&self.device.limits(), request.lighting_quality, level))
            .transpose()?;
        let prefill = plan.is_some() && live.needs_prefill();
        let reflections = old.reflections != request.reflections;
        let points = &self.reflections.routing.probe_points;
        let cost = |profile: Plan| profile.targets.saturating_add(profile.staging);
        let (reuse, shared) = plan.map_or_default(|profile| live.reusable_targets(profile));
        let incoming = plan
            .map_or(0, cost)
            .saturating_sub(shared)
            .saturating_add(if reflections {
                capture_bytes(request.reflections, points.len(), self.capture_view)
            } else {
                0
            });
        let displayed = self
            .resident_world_charge()
            .saturating_add(self.transition_attachment_bytes(request.scale));
        let budget = self.gpu_budget.limit;
        crate::engine::resources::admit_gpu(displayed, incoming, budget)
            .map_err(|error| format!("Cannot change lighting. {error}"))?;
        let mut retiring = if plan.is_some() || primed {
            cost(live.plan)
        } else {
            0_u64
        }
        .saturating_add(if reflections {
            capture_bytes(old.reflections, points.len(), self.capture_view)
        } else {
            0
        });
        let (replacement, captures) =
            super::device::checked_allocations(&self.device, &self.device_lost, || {
                let staged = plan.map(|profile| {
                    Staged::new(
                        &self.device,
                        &self.queue,
                        self.programs(),
                        profile,
                        level,
                        live.probes.scene.clone(),
                        reuse,
                    )
                });
                let targets =
                    (reflections && !prefill).then(|| self.new_reflections(request.reflections));
                Ok((staged, targets))
            })?;
        if let Some(current) = &mut self.live
            && let Some(staged) = replacement.or_else(|| current.take_ready())
        {
            if prefill {
                current.prefill(staged);
                self.invalidate_frame();
                crate::engine::logging::info(format_args!(
                    "[lighting-prefill] lighting={} incoming={incoming} reused={shared} setup_ms={:.3}",
                    request.lighting_quality.name(),
                    started.elapsed().as_secs_f64() * 1_000.0_f64
                ));
                return Ok(false);
            }
            let keep_spares = displayed.saturating_add(incoming) <= budget / 2;
            retiring = retiring.saturating_sub(current.replace(staged, keep_spares));
            self.static_visibility.live = current.bindings.clone();
            self.visibility_replaced();
            self.bind_lighting_visibility();
        }
        if let Some((targets, environment)) = captures {
            self.publish_reflections(targets, environment, request.reflections);
        }
        self.invalidate_frame();
        self.retiring_world_bytes = self.retiring_world_bytes.saturating_add(retiring);
        self.fence_upload();
        crate::engine::logging::info(format_args!(
            "[lighting-budget] lighting={} reflections={} displayed={displayed} incoming={incoming} retiring={retiring} setup_ms={:.3}",
            request.lighting_quality.name(),
            request.reflections.name(),
            started.elapsed().as_secs_f64() * 1_000.0_f64
        ));
        Ok(true)
    }

    fn publish_reflections(
        &mut self,
        targets: ReflectionTargets,
        environment: EnvironmentBindings,
        quality: ReflectionQuality,
    ) {
        self.release_capture_receivers();
        if let Some(target) = self.reflection_targets.take_planar() {
            self.retiring_planar_bytes =
                self.retiring_planar_bytes
                    .saturating_add(gpu::reflections::planar_bytes(
                        target.size,
                        self.capture_view,
                    ));
        }
        self.reflection_targets = targets;
        self.environment = Some(environment);
        self.reflections.set_quality(quality);
        self.reflections_enabled = quality.draws_probes();
        self.active_plane = None;
        self.active_probe = 0;
    }

    pub(super) fn light_bytes(&self) -> u64 {
        self.live.as_ref().map_or(0, |live| {
            live.plan
                .resident()
                .saturating_add(live.pending_bytes())
                .saturating_add(live.idle_bytes())
                .saturating_add(body_excess(self.body_bytes()))
                .saturating_add(self.reflection_targets.device_bytes(self.capture_view))
        })
    }
}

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

/// One switchable fixture's runtime bindings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SwitchableLight {
    enabled: bool,
    /// The material slot of its luminous face, for the on/off emission write.
    material_slot: Option<usize>,
}

/// Resolved level emission curves. Fixture sheets and ordinary materials use
/// separate namespaces even when their numeric indices happen to coincide.
#[derive(Default)]
pub(super) struct LevelEmissionAnimations {
    pub(super) materials: Vec<Option<EmissionAnimation>>,
    pub(super) fixtures: Vec<Option<EmissionAnimation>>,
}

impl WgpuRenderer {
    /// Invalid values are refused without replacing a valid current beam.
    pub fn set_flashlight(
        &mut self,
        light: Option<crate::engine::render::cpu::Flashlight>,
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
        light: Option<crate::engine::render::cpu::Flashlight>,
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

    pub(super) fn update_caustics(&mut self) {
        self.caustics
            .update(&self.queue, self.animation_seconds, || {
                self.flashlight.is_some()
                    || self.remote_flashlight.is_some()
                    || self
                        .live
                        .as_ref()
                        .is_some_and(gpu::lighting::Lighting::water_lit)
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
                    crate::engine::render::cpu::light_transport::character_visibility_scene,
                    from,
                    point,
                    Some(id),
                )
        });
    }

    fn prepare_shadows(&mut self, frame: &gpu::world::WorldFrame) -> bool {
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
        if gpu::world::WorldFrame::occlusion_enabled()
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

    fn encode_shadows(&self, encoder: &mut wgpu::CommandEncoder, frame: &gpu::world::WorldFrame) {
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
        let inputs = gpu::world::WorldEncodeInputs {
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
        let edge = gpu::flashlight::shadow_edge(self.lighting_quality, self.drawable_size.height);
        if self.flashlight_shadow.is_none() {
            let pipeline = self.flashlight_pipeline.take().unwrap_or_else(|| {
                WorldPipeline::shadow(
                    &self.device,
                    self.textures.layout(),
                    &self.material_layout,
                    &self.environment_layout,
                )
            });
            self.flashlight_shadow = Some(gpu::flashlight::FlashlightShadow::new(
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
            gpu::world::CameraUniform::new(shadow.frame.view_projection, shadow.frame.eye),
        );
    }

    /// Receiver targets can outlive the world or a lighting preset. Release
    /// every pass's bindings as soon as its backing storage changes.
    pub(super) fn visibility_replaced(&mut self) {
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

    pub(super) fn bind_lighting_visibility(&mut self) {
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
        if gpu::world::WorldFrame::occlusion_enabled() {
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
            gpu::world::WorldEncodeInputs {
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

    /// Bind a face to its own light, whether it is a fitted sheet or a model.
    /// Texture reuse never implies shared radiance. A disabled, fixed fixture
    /// can still glow independently while a switch gates both outputs.
    pub(super) fn prepare_switchable_lights(&mut self, level: &crate::engine::level::LevelDef) {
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

    /// Shared atmosphere and spectral sources for world and moving receivers.
    pub(super) fn level_environment(&self) -> EnvironmentUniform {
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
    pub(super) fn create_environment(&self) -> EnvironmentBindings {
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
    pub(super) fn refresh_environment(&mut self) {
        if self.world.is_some() {
            self.environment = Some(self.create_environment());
        }
    }

    /// Resolves authored material IDs and fixture asset IDs into their own
    /// numeric namespaces. An animated fixture has a private face slot, even
    /// without a switch, so other assets in its family keep their own response.
    ///
    /// A level that declares none leaves every entry `None` (the identity
    /// multiplier).
    pub(super) fn resolve_animations(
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

    // Histories are optional and live outside the mandatory attachment
    // plan. Only acquire them for an already admitted, stationary view.
    fn prepare_receiver_history(&mut self, frame: &gpu::world::WorldFrame) {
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

    pub(super) fn release_receiver_history(&mut self) {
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

    pub(super) fn flush_posed_ambient(
        &mut self,
        eye: Option<&gpu::world::WorldFrame>,
        timed: bool,
    ) {
        let ambient = &mut self.static_visibility.posed.ambient;
        let Some(work) = ambient.take_work(|first| {
            eye.is_none_or(|frame| {
                self.world_characters.as_ref().is_some_and(|actors| {
                    actors.posed_visibility_needed(
                        gpu::posed_visibility::exact_root(first),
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

    pub(super) fn prepare_capture_ambient(&mut self) {
        self.flush_posed_ambient(None, false);
        self.trace_posed_ambient();
    }

    /// Refresh casters and sources before deciding whether to retain a capture.
    pub(super) fn prepare_frame_lighting(
        &mut self,
        frame: &gpu::world::WorldFrame,
    ) -> Result<(bool, bool), String> {
        self.prepare_flashlight_shadow();
        if let Some(live) = self.live.as_mut() {
            live.move_prop_lights(&self.characters, &self.dynamic)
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
                })?;
        }
        let shadow_work = self.prepare_shadows(frame);
        let available = self
            .body_capacity()
            .saturating_sub(self.static_visibility.posed.device_bytes());
        if let Some(live) = self.live.as_mut() {
            live.probes.update_geometry(
                &self.device,
                &self.queue,
                &self.dynamic_visibility,
                &self.static_visibility.posed,
                available,
            )?;
            live.probes.reflections = self.reflection_targets.anchors();
            #[cfg(feature = "visual-diagnostics")]
            live.probes.select(self.visual_diagnostic);
        }
        let beam_work = self.flashlight.is_some_and(|light| light.intensity > 0.0)
            && self
                .flashlight_shadow
                .as_ref()
                .is_some_and(|shadow| !shadow.valid);
        Ok((shadow_work, beam_work))
    }

    /// Keep shadow, probe and entity submissions ahead of every capture.
    pub(super) fn submit_frame_lighting(
        &mut self,
        frame: &gpu::world::WorldFrame,
        shadow_work: bool,
        beam_work: bool,
        refresh: bool,
    ) -> Result<bool, String> {
        let probe_work = if let Some(live) = self.live.as_mut() {
            live.probes.prepare(
                &self.device,
                &self.queue,
                &live.bindings,
                frame,
                &self.static_visibility.posed,
                refresh,
            )?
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
        self.prepare_receiver_history(frame);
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
                self.encode_shadows(&mut encoder, frame);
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
        Ok(probe_work)
    }
}
