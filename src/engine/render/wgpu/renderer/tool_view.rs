//! Retained camera-owned meshes with private depth, no collider/shadow/reflection.

use super::super as gpu;
use super::WgpuRenderer;
use crate::engine::logging;
use crate::engine::{
    quality::TextureQuality,
    render::cpu::dynamic::{DynamicId, DynamicScene},
    rules::pistol,
    tools::{CROWBAR_MODEL, TOOL_ARM_MODEL, ToolViewKind, ToolViewPose},
};
use gpu::{
    dynamic::{DynamicUploadContext, GeometryBuffers, GeometryUpload, WgpuDynamic},
    world::{WorldDrawTotals, WorldEncodeInputs, WorldFrame},
};

pub(super) struct ToolView {
    scene: DynamicScene,
    arm: Option<DynamicId>,
    main: DynamicId,
    pistol_parts: Option<[DynamicId; 2]>,
    gpu: WgpuDynamic,
    quality: TextureQuality,
    tint: [u32; 3],
    visible: bool,
}

impl WgpuRenderer {
    pub(super) fn clear_actor_scenes(&mut self) {
        self.characters = crate::engine::render::cpu::character::CharacterScene::new();
        self.dynamic = DynamicScene::new();
        let bytes = self.tool_geometry_bytes();
        self.tool_view = None;
        self.retire_dynamic_bytes(bytes);
    }
    /// # Errors
    /// Reports invalid/missing installed meshes before showing a partial pair.
    pub fn set_tool_view(&mut self, requested: Option<ToolViewPose>) -> Result<(), String> {
        let Some(pose) = requested else {
            if let Some(view) = self.tool_view.as_mut() {
                view.visible = false;
            }
            return Ok(());
        };
        if !pose.grip.is_finite()
            || !pose.rotation.is_finite()
            || !pose.eye.is_finite()
            || pose.rotation.length_squared() < 1.0e-8
            || !pose
                .arm_tint
                .into_iter()
                .all(|value| value.is_finite() && (0.0..=1.0).contains(&value))
        {
            return Err("Invalid first-person tool pose".into());
        }
        let pistol = matches!(
            pose.kind,
            ToolViewKind::Pistol {
                slide_back: _,
                magazine_down: _
            }
        );
        // Character synchronization runs first. A resident hand skin does
        // not need a second arm mesh or texture in the tool scene.
        let skinned = self
            .world_characters
            .as_ref()
            .is_some_and(|characters| characters.view_arm_character().is_some());
        let mut view = if let Some(current) = self.tool_view.take_if(|view| {
            view.quality == self.texture_quality
                && view.pistol_parts.is_some() == pistol
                && (skinned || view.arm.is_some())
        }) {
            current
        } else {
            let Some(new) = self.create_tool_view(pose.arm_tint, pistol, skinned)? else {
                if let Some(old) = &mut self.tool_view {
                    old.visible = false;
                }
                return Ok(());
            };
            let bytes = self.tool_geometry_bytes();
            self.tool_view = None;
            self.retire_dynamic_bytes(bytes);
            new
        };
        let rotation = pose.rotation.to_array();
        if let Some(arm) = view.arm {
            let _visibility = view.scene.set_visible(arm, !skinned);
            if !skinned {
                let _arm = view.scene.set_pose(arm, pose.grip.to_array(), rotation);
                if view.tint != pose.arm_tint.map(f32::to_bits) {
                    let _tinted = view.scene.set_albedo_tint(arm, pose.arm_tint);
                    view.gpu = self.upload_tool_view(
                        &view.scene,
                        Some(view.gpu),
                        std::collections::HashMap::new(),
                    );
                    view.tint = pose.arm_tint.map(f32::to_bits);
                }
            }
        }
        let _main = view
            .scene
            .set_pose(view.main, pose.grip.to_array(), rotation);
        if let (Some([slide, magazine]), Some([back, down])) =
            (view.pistol_parts, pose.pistol_parts())
        {
            let _slide = view.scene.set_pose(slide, back, rotation);
            let _magazine = view.scene.set_pose(magazine, down, rotation);
        }
        view.gpu
            .sync_geometry(&self.queue, &view.scene, &self.level_environment());
        view.visible = true;
        self.tool_view = Some(view);
        Ok(())
    }

    pub(super) fn tool_geometry_bytes(&self) -> u64 {
        self.tool_view
            .as_ref()
            .map_or(0, |view| view.gpu.geometry_bytes())
    }

    fn create_tool_view(
        &mut self,
        tint: [f32; 3],
        pistol: bool,
        skinned: bool,
    ) -> Result<Option<ToolView>, String> {
        // Do not interleave a synchronous tool publication with a pending
        // world or borrow a transfer window another uploader still owns.
        if self.prepared_install.is_some() || !self.upload_window_available()? {
            return Ok(None);
        }
        let mut scene = DynamicScene::new();
        let mut load = |path| {
            let asset = self.prop_assets.resolve(path)?;
            scene
                .spawn(&asset, [0.0; 3], 0.0, 1.0, 0.0)
                .ok_or_else(|| format!("First-person part {path} has no drawable mesh"))
        };
        let main = load(if pistol { pistol::MODEL } else { CROWBAR_MODEL })?;
        let pistol_parts = if pistol {
            Some([load(pistol::SLIDE_MODEL)?, load(pistol::INSERT_MODEL)?])
        } else {
            None
        };
        // Keep the tool part slots stable with or without a fallback arm.
        let arm = if skinned {
            None
        } else {
            let id = load(if pistol {
                pistol::ARM_MODEL
            } else {
                TOOL_ARM_MODEL
            })?;
            let _tinted = scene.set_albedo_tint(id, tint);
            Some(id)
        };
        let mut geometry =
            GeometryUpload::plan(&scene, None, self.device.limits().max_buffer_size)?;
        let destination = geometry.destination_bytes();
        let transfer = gpu::texture::PREPARED_COPY_BYTES;
        let added = self.dynamic_growth_charge(destination);
        let base = self
            .resident_world_charge()
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(added)
            .saturating_add(transfer);
        let limit = self.gpu_budget.limit;
        if base > limit || destination > transfer {
            return Err(format!(
                "First-person tool geometry cannot fit the GPU copy window ({destination} bytes, projected total {base}, limit {limit})"
            ));
        }
        let oom = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation_scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let copied = geometry.advance(&self.device, &self.queue);
        if matches!(copied, Ok(true)) {
            self.tool_geometry_transfer_bytes = destination;
            self.fence_upload();
        }
        let invalid = pollster::block_on(validation_scope.pop());
        let exhausted = pollster::block_on(oom.pop());
        if let Some(error) = invalid
            .or(exhausted)
            .map(|error| error.to_string())
            .or_else(|| copied.err().map(|error| error.to_string()))
        {
            self.retire_dynamic_bytes(geometry.allocated_bytes());
            return Err(format!("Cannot upload first-person tool geometry: {error}"));
        }
        // Same-queue consumers can use the copy immediately. Retire the
        // transfer window before admitting any further geometry copies.
        if !geometry.has_ready_buffers(None) {
            self.retire_dynamic_bytes(geometry.allocated_bytes());
            return Err("First-person tool geometry has incomplete destinations".into());
        }
        self.refresh_runtime_image_admission();
        self.textures.set_runtime_extra_limit(
            limit.saturating_sub(base.saturating_sub(self.textures.runtime_extra_bytes())),
            false,
        );
        let (_, buffers) = geometry.finish();
        let gpu = self.upload_tool_view(&scene, None, buffers);
        Ok(Some(ToolView {
            scene,
            arm,
            main,
            pistol_parts,
            gpu,
            quality: self.texture_quality,
            tint: tint.map(f32::to_bits),
            visible: false,
        }))
    }

    fn upload_tool_view(
        &mut self,
        scene: &DynamicScene,
        previous: Option<WgpuDynamic>,
        buffers: std::collections::HashMap<usize, GeometryBuffers>,
    ) -> WgpuDynamic {
        let probes: Vec<_> = self
            .reflection_targets
            .probes()
            .iter()
            .map(gpu::reflections::ProbeCube::view)
            .collect();
        let environment = self.level_environment();
        WgpuDynamic::upload(
            &mut DynamicUploadContext {
                world_scene: false,
                device: &self.device,
                queue: &self.queue,
                cache: &mut self.textures,
                material_layout: &self.material_layout,
                environment_layout: &self.environment_layout,
                caustics: &self.caustics,
                environment,
                probes: &probes,
                planar: &self.planar_fallback_view,
                probe_fallback: &self.probe_fallback_view,
                planar_fallback: &self.planar_fallback_view,
                level: self.texture_quality,
            },
            scene,
            previous,
            buffers,
            None,
        )
    }

    pub(super) fn tool_visible(&self) -> bool {
        self.tool_view.as_ref().is_some_and(|view| view.visible)
    }

    fn prepare_tool_depth(&mut self) {
        if self.tool_visible()
            && self.tool_depth.is_none()
            && let Some(size) = self
                .post
                .as_ref()
                .and_then(gpu::postprocess::PostProcess::scene_size)
        {
            self.tool_depth = Some((size, Self::create_depth(&self.device, size)));
        }
    }

    #[cfg(feature = "visual-diagnostics")]
    pub(super) fn pistol_view_lighting_diagnostic(&self) -> Option<serde_json::Value> {
        let view = self.tool_view.as_ref().filter(|view| view.visible)?;
        let _moving_parts = view.pistol_parts?;
        let arm = self
            .world_characters
            .as_ref()
            .and_then(gpu::character::WgpuCharacters::tool_arm_uniform)
            .or_else(|| view.gpu.diagnostic_uniform(3))?;
        let frame = view.gpu.diagnostic_uniform(0)?;
        let slide = view.gpu.diagnostic_uniform(1)?;
        let magazine = view.gpu.diagnostic_uniform(2)?;
        Some(serde_json::json!({
            "models": [arm.model, frame.model, slide.model, magazine.model],
            "runtime_sources": self.live.is_some(),
        }))
    }

    pub(super) fn encode_tool_view(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        post: &gpu::postprocess::PostProcess,
        frame: &WorldFrame,
    ) -> WorldDrawTotals {
        let (
            Some(view),
            Some(target),
            Some(pipeline),
            Some(world),
            Some(textures),
            Some(materials),
            Some(environment),
        ) = (
            self.tool_view.as_ref().filter(|view| view.visible),
            post.resolved_scene_view(),
            self.scene_pipeline.as_ref(),
            self.world.as_ref(),
            self.world_textures.as_ref(),
            self.world_materials.as_ref(),
            self.environment.as_ref(),
        )
        else {
            return WorldDrawTotals::default();
        };
        let Some((_, depth)) = self.tool_depth.as_ref() else {
            return WorldDrawTotals::default();
        };
        let tool_frame = (*frame).with_occlusion(None, false);
        let Some((_, details)) = post.opaque_views(true) else {
            return WorldDrawTotals::default();
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("places-first-person-tool"),
            color_attachments: &[
                Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                }),
                Some(wgpu::RenderPassColorAttachment {
                    view: details,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Discard,
                    },
                }),
            ],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth.view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pipeline.encode_view_tool(
            &mut pass,
            WorldEncodeInputs {
                handheld: false,
                visibility: None,
                refraction: false,
                geometry: world,
                textures,
                materials,
                environment: environment.bind_group(),
                props: None,
                dynamic: Some(&view.gpu),
                characters: self.world_characters.as_ref(),
                capture_plane: None,
                filtering: self.filtering,
                frame: &tool_frame,
                cull: false,
            },
            &view.gpu,
        )
    }
}

impl WgpuRenderer {
    pub(super) fn ensure_budgeted_tool_depth(
        &mut self,
        resident: u64,
        replacement: u64,
        limit: u64,
    ) {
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
}
