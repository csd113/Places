//! Main-view targets, receiver and colour passes, overlays, refraction and resolve.

use super::super as gpu;
use super::WgpuRenderer;
use crate::engine::logging;
use crate::engine::render::cpu::postprocess::PostSettings;
use crate::engine::render::cpu::view::DrawableSize;
use gpu::decals::DecalPipeline;
use gpu::effects::EffectsPipeline;
use gpu::gpu_timing::GpuTimer;
use gpu::pool_visibility;
use gpu::postprocess::PostProcess;
use gpu::sky::{SkyPipeline, WgpuSky};
use gpu::surface::{CLEAR_COLOR, CLEAR_COLOR_SRGB};
use gpu::world::{
    BeamUniform, EnvironmentUniform, PreparedTransparency, WorldDrawTotals, WorldPipeline,
};

#[derive(Clone, Copy)]
pub(super) enum PathLayer<'a> {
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

    fn lighting(self, post: Option<&PostProcess>) -> gpu::lighting::receivers::Layer<'_> {
        use gpu::lighting::receivers::Layer;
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

impl WgpuRenderer {
    /// Prepare only the family the same frame encoder will consume. A later
    /// fallback/toggle refreshes its full state, including clearing stale lights.
    pub(super) fn prepare_main_view(
        &mut self,
        frame: &gpu::world::WorldFrame,
        lights: &BeamUniform,
        environment: &EnvironmentUniform,
        offscreen: bool,
        inspection: bool,
    ) {
        let camera = gpu::world::CameraUniform::new(frame.view_projection, frame.eye)
            .with_inspection(inspection);
        if offscreen && let Some(pipeline) = self.receiver_pipeline.as_mut() {
            pipeline.upload_camera(&self.queue, camera);
            if let Some(world) = self.scene_pipeline.as_mut() {
                let paths = self.post.as_ref().and_then(PostProcess::paths);
                world.local_atlas = !inspection
                    && self
                        .live
                        .as_ref()
                        .is_some_and(gpu::lighting::Lighting::local_atlas_ready);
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

    pub(super) fn reset_refraction(&mut self) {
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

    pub(super) fn prepare_refraction_frame(
        &mut self,
        frame: &gpu::world::WorldFrame,
        offscreen: bool,
        visible_water: bool,
    ) {
        use gpu::refraction;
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
    pub(super) fn ensure_post_targets(&mut self) -> bool {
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
    pub(super) fn update_receiver_motion(&self) {
        if let Some(paths) = self.post.as_ref().and_then(PostProcess::paths)
            && let Some(live) = &self.live
        {
            paths.update(&self.queue, live.probes.motion());
        }
    }

    pub(super) fn finish_receiver_motion(&mut self) {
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

    fn receiver_pass(
        &self,
        layer: PathLayer<'_>,
    ) -> Option<(&gpu::lighting::receivers::Receivers, &WorldPipeline)> {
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

    pub(super) fn draw_receivers(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        frame: &gpu::world::WorldFrame,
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
    pub(super) fn encode_receiver_visibility(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        depth: &wgpu::TextureView,
        frame: &gpu::world::WorldFrame,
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
            &gpu::lighting::receivers::Inputs {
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
        frame: &gpu::world::WorldFrame,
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
    pub(super) fn encode_post_into(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        post: &PostProcess,
        frame: &gpu::world::WorldFrame,
        timer: Option<&GpuTimer>,
        workspace: Option<[f32; 4]>,
        pool: Option<&pool_visibility::Mask>,
    ) -> (WorldDrawTotals, Option<gpu::postprocess::ResolvePath>) {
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
                &gpu::screen::Frame {
                    contacts: self.live.as_ref().map(|live| live.entities.contacts()),
                    timer,
                    queue: &self.queue,
                    view: gpu::screen::View::new(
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
            Some(gpu::postprocess::resolve_path(settings, blooms)),
        )
    }

    fn encode_scene_overlays<'a>(
        &'a self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &'a gpu::world::WorldFrame,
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
                    || gpu::lighting::receivers::metal_tuning(&self.device));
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
        frame: &'a gpu::world::WorldFrame,
    ) -> Option<gpu::world::WorldEncodeInputs<'a>> {
        Some(gpu::world::WorldEncodeInputs {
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

    pub(super) fn capture_inputs<'a>(
        &'a self,
        frame: &'a gpu::world::WorldFrame,
        capture_plane: Option<usize>,
    ) -> Option<gpu::world::WorldEncodeInputs<'a>> {
        Some(gpu::world::WorldEncodeInputs {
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
        frame: &'a gpu::world::WorldFrame,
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
    pub(super) fn encode_decals<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        pipeline: Option<&'a DecalPipeline>,
        frame: &'a gpu::world::WorldFrame,
        totals: &mut WorldDrawTotals,
    ) {
        let (Some(decals), Some(decal_pipeline)) = (self.decals.as_ref(), pipeline) else {
            return;
        };
        let decal_totals = decals.encode(
            pass,
            decal_pipeline,
            gpu::decals::DecalEncodeInputs {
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
    pub(super) fn encode_direct(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        frame: &gpu::world::WorldFrame,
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
            let inputs = gpu::world::WorldEncodeInputs {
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

    pub(super) const fn direct_clear_color(&self) -> wgpu::Color {
        if gpu::surface::target_is_raw_display(self.config.format) {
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

    pub(super) fn prepare_visibility(&mut self, frame: &gpu::world::WorldFrame) {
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
        frame: &gpu::world::WorldFrame,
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

    pub(super) fn view_encoder(
        &mut self,
        label: &'static str,
        frame: &gpu::world::WorldFrame,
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
}
