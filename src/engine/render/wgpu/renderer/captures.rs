//! Planar and cube reflection scheduling, coverage and capture passes.

use super::super as gpu;
use super::WgpuRenderer;
use super::budget::PLANAR_RESERVE;
use super::passes::PathLayer;
use crate::engine::lighting::reflections::refresh::PoolCapture;
use crate::engine::logging;
use crate::engine::quality::QualityLevel;
use crate::engine::render::cpu::reflections::nearest_visible_reflection_plane;
use crate::engine::render::cpu::view::DrawableSize;
use gpu::material::WorldMaterials;
use gpu::pool_visibility;
use gpu::props::WgpuProps;
use gpu::reflections::{
    CaptureFrame, planar_size_for, planar_view_projection, probe_face_view_projection,
};
use gpu::surface::CLEAR_COLOR;
use gpu::world::{BeamUniform, EnvironmentUniform};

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

impl WgpuRenderer {
    pub(super) fn release_capture_receivers(&mut self) {
        if let Some(pipeline) = self.capture_pipeline.as_mut() {
            pipeline.bind_receivers(&self.device, None, None);
        }
    }

    pub(super) fn retire_planar(&mut self) {
        self.release_receiver_history();
        self.release_capture_receivers();
        if let Some(target) = self.reflection_targets.take_planar() {
            self.retiring_planar_bytes =
                self.retiring_planar_bytes
                    .saturating_add(gpu::reflections::planar_bytes(
                        target.size,
                        self.capture_view,
                    ));
            self.active_plane = None;
            self.refresh_environment(); // Detach the binding that owned the old colour view.
            drop(target);
            self.fence_upload();
        }
    }

    pub(super) fn prepare_cube_face(
        &mut self,
        frame: &gpu::world::WorldFrame,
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
                    crate::engine::render::cpu::reflections::nearest_probe(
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

    pub(super) fn reusable_pool(
        &self,
        frame: &gpu::world::WorldFrame,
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
        let bytes = gpu::reflections::planar_bytes(size, self.capture_view);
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

    // The prepass and colour pass must cover exactly the same mirror texels.
    pub(super) fn capture_scissor(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        capture_plane: Option<usize>,
        frame: &gpu::world::WorldFrame,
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

    // Move only the eye's geometry pass ahead of a pool capture. Lighting
    // still runs after the reflection, with the main camera's clusters.
    fn prepare_pool_mask(
        &mut self,
        frame: &gpu::world::WorldFrame,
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
            gpu::world::CameraUniform::new(frame.view_projection, frame.eye),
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

    fn update_actor_weather(&mut self, storm: &crate::engine::render::cpu::storm::StormUniform) {
        if let Some(characters) = self.world_characters.as_mut() {
            characters.update_storm(&self.queue, storm);
        }
        if let Some(dynamic) = self.world_dynamic.as_mut() {
            dynamic.update_storm(&self.queue, storm);
        }
    }

    fn clear_capture_weather(&mut self) {
        let mut clear_atmosphere = self.level_environment();
        clear_atmosphere.storm = crate::engine::render::cpu::storm::StormUniform::default();
        self.update_actor_weather(&clear_atmosphere.storm);
        self.capture_weather_active = true;
        if let Some(binding) = self.environment.as_mut() {
            let _updated = binding.update(&self.queue, &clear_atmosphere);
        }
    }

    /// Give each reflected view its own light clusters, clipping and actor order.
    fn prepare_capture(
        &mut self,
        frame: &gpu::world::WorldFrame,
        view: ReflectionView,
    ) -> Option<gpu::world::WorldFrame> {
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
            .is_some_and(gpu::lighting::Lighting::local_atlas_ready);
        pipeline.bind_receivers(
            &self.device,
            paths,
            view.plane().and_then(|_| self.receiver_history.mirror()),
        );
        self.capture_receiver_pipeline.as_mut()?.upload_camera(
            &self.queue,
            gpu::world::CameraUniform::new(capture.view_projection, capture.eye)
                .with_clip_plane(capture.clip_plane),
        );
        pipeline.upload_camera(
            &self.queue,
            gpu::world::CameraUniform::new(capture.view_projection, capture.eye)
                .with_clip_plane(capture.clip_plane),
        );
        self.decal_reflection_pipeline.as_mut()?.upload_camera(
            &self.queue,
            gpu::world::CameraUniform::new(capture.view_projection, capture.eye)
                .with_clip_plane(capture.clip_plane),
            self.environment.as_ref()?.uploaded_uniform(),
        );
        Some(capture_frame)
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
        frame: &gpu::world::WorldFrame,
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

    /// Choose a plane and use the actual target size for the pool mask.
    pub(super) fn prepare_planar_view(
        &mut self,
        frame: &gpu::world::WorldFrame,
    ) -> (bool, Option<usize>, Option<QualityLevel>) {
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
                .visible_water(frame, pools, capture_size);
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
        (visible_water, visible_pool, pool_quality)
    }

    /// Submit the cube face first. Only a successful plane capture can supply
    /// its depth mask to the eye pass.
    pub(super) fn encode_captures(
        &mut self,
        frame: &gpu::world::WorldFrame,
        lights: &BeamUniform,
        face: Option<crate::engine::lighting::reflections::refresh::Face>,
        refresh: Option<usize>,
        pool_view: Option<PoolCapture>,
    ) -> Result<(Option<usize>, Option<pool_visibility::Mask>), String> {
        if refresh.is_some() || face.is_some() {
            if let Some(pipeline) = self.capture_pipeline.as_mut() {
                pipeline.update_light_uniform(&self.queue, lights);
            }
            if let Some(pipeline) = self.decal_reflection_pipeline.as_mut() {
                pipeline.update_light_uniform(&self.queue, lights);
            }
        }
        if let Some(job) = face
            && !self.encode_reflection(frame, ReflectionView::Cube(job), None)
        {
            return Err("Could not render local reflection view".into());
        }
        let (coverage, eye_commands) = pool_view
            .filter(|_| refresh.is_some())
            .and_then(|view| self.prepare_pool_mask(frame, view.plane))
            .unzip();
        let captured = refresh.filter(|&index| {
            self.encode_reflection(
                frame,
                ReflectionView::Plane(index),
                coverage.as_ref().zip(eye_commands),
            )
        });
        let pool = coverage.filter(|_| captured.is_some());
        Ok((captured, pool))
    }

    pub(super) fn restore_main_environment(
        &mut self,
        frame: &gpu::world::WorldFrame,
        retained: Option<PoolCapture>,
        captured: Option<usize>,
        pool_view: Option<PoolCapture>,
    ) -> EnvironmentUniform {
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
            characters.prepare_transparency(&self.queue, &self.characters, frame, self.culling);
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
        environment_template
    }
}
