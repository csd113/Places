//! Lighting participates in the ordinary world admission, upload, fence and
//! publication sequence. A preset change replaces only its dependent targets.

use wgpu::util::DeviceExt;

use super::super::lighting::{Lighting, Plan, Reuse, Staged};
use super::super::lighting_visibility::StaticVisibility;
use super::super::reflections::{ReflectionTargets, capture_bytes};
use super::{GraphicsConfig, LevelBuild, LoadedLevel, PreparedInstall, WgpuRenderer};
use crate::engine::lighting::sources::Sources;
use crate::engine::quality::ReflectionQuality;
use crate::engine::render::common::reflections::{ReflectionRouting, routing_for_world};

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
    capture_view: super::super::lighting::receivers::View,
    reflections: ReflectionQuality,
}

impl Setup {
    pub(super) fn measure(
        limits: &wgpu::Limits,
        capture_view: super::super::lighting::receivers::View,
        graphics: GraphicsConfig,
        loaded: &LoadedLevel,
        build: &LevelBuild,
        geometry: u64,
        water: &crate::engine::render::common::water::WaterSheets,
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

    fn programs(&self) -> &super::super::lighting::Programs {
        self.lighting_programs
            .get_or_init(|| super::super::lighting::Programs::new(&self.device))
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

    pub(super) fn body_capacity(&self) -> u64 {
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
    ) -> (ReflectionTargets, super::EnvironmentBindings) {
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
            super::checked_allocations(&self.device, &self.device_lost, || {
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
        environment: super::EnvironmentBindings,
        quality: ReflectionQuality,
    ) {
        self.release_capture_receivers();
        if let Some(target) = self.reflection_targets.take_planar() {
            self.retiring_planar_bytes =
                self.retiring_planar_bytes
                    .saturating_add(super::super::reflections::planar_bytes(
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
