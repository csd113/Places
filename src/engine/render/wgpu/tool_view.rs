//! Retained camera-owned meshes with private depth, no collider/shadow/reflection.
use super::super as gpu;
use super::{DepthTarget, WgpuRenderer};
use crate::engine::{
    lighting::entity_receivers::{EntitySpatialLightingContext, entity_lighting},
    quality::QualityLevel,
    render::common::{
        dynamic::{DynamicId, DynamicScene},
        view::DrawableSize,
    },
    rules::pistol,
    tools::{CROWBAR_MODEL, TOOL_ARM_MODEL, ToolViewKind, ToolViewPose},
};
use gpu::{
    dynamic::{DynamicUploadContext, WgpuDynamic},
    world::{WorldDrawTotals, WorldEncodeInputs, WorldFrame},
};

pub(super) struct ToolView {
    scene: DynamicScene,
    arm: DynamicId,
    main: DynamicId,
    pistol_parts: Option<[DynamicId; 2]>,
    gpu: WgpuDynamic,
    quality: QualityLevel,
    tint: [u32; 3],
    visible: bool,
    depth: Option<(DrawableSize, DepthTarget)>,
}

impl WgpuRenderer {
    pub(super) fn clear_actor_scenes(&mut self) {
        self.characters = crate::engine::render::common::character::CharacterScene::new();
        self.dynamic = DynamicScene::new();
        self.tool_view = None;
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
        let mut view =
            match self.tool_view.take().filter(|view| {
                view.quality == self.quality && view.pistol_parts.is_some() == pistol
            }) {
                Some(view) => view,
                None => self.create_tool_view(pose.arm_tint, pistol)?,
            };
        set_piece_pose(&mut view.scene, view.arm, pose, glam::Vec3::ZERO);
        set_piece_pose(&mut view.scene, view.main, pose, glam::Vec3::ZERO);
        if let (
            Some([slide, magazine]),
            ToolViewKind::Pistol {
                slide_back,
                magazine_down,
            },
        ) = (view.pistol_parts, pose.kind)
        {
            set_piece_pose(
                &mut view.scene,
                slide,
                pose,
                glam::Vec3::new(0.0, 0.0, slide_back),
            );
            set_piece_pose(
                &mut view.scene,
                magazine,
                pose,
                glam::Vec3::new(0.0, -magazine_down, 0.0),
            );
        }
        if view.tint != pose.arm_tint.map(f32::to_bits) {
            let _tinted = view.scene.set_albedo_tint(view.arm, pose.arm_tint);
            view.gpu = self.upload_tool_view(&view.scene, Some(view.gpu));
            view.tint = pose.arm_tint.map(f32::to_bits);
        }
        if pistol {
            self.sync_pistol_view_lighting(&mut view, pose.eye.to_array());
        } else {
            let _arm_receiver =
                view.scene
                    .set_lighting_receiver(view.arm, Some(pose.eye.to_array()), None);
            let _main_receiver =
                view.scene
                    .set_lighting_receiver(view.main, Some(pose.eye.to_array()), None);
            let _lighting = view.scene.update_with_field(
                0.0,
                self.dynamic_lighting.as_ref(),
                self.dynamic_field.as_deref(),
            );
            let environment = self.level_environment();
            view.gpu
                .sync_with_blacklight(&self.queue, &view.scene, &environment, None, None, None);
        }
        view.visible = true;
        self.tool_view = Some(view);
        Ok(())
    }

    fn sync_pistol_view_lighting(&self, view: &mut ToolView, eye: [f32; 3]) {
        let level_lighting = self.dynamic_lighting.as_ref();
        let field = self.dynamic_field.as_deref();
        let spatial = level_lighting.and_then(|lighting| {
            EntitySpatialLightingContext::new(
                lighting,
                field,
                self.dynamic_transport.as_deref(),
                self.dynamic_visibility_error
                    .is_none()
                    .then_some(self.dynamic_visibility.as_entity_occluders()),
            )
            .sample_camera_receiver(eye)
        });
        let (centre, anchors) = spatial.as_ref().map_or_else(
            || {
                (
                    level_lighting.map(|lighting| entity_lighting(lighting, field, eye)),
                    None,
                )
            },
            |(centre, anchors)| (Some(*centre), Some(anchors)),
        );
        let environment = self
            .level_environment()
            .with_contact_shadows(&[])
            .with_entity_lighting(centre)
            .with_spatial_lighting(anchors);
        view.gpu
            .sync_camera_owned(&self.queue, &view.scene, &environment);
    }

    fn create_tool_view(&mut self, tint: [f32; 3], pistol: bool) -> Result<ToolView, String> {
        let mut scene = DynamicScene::new();
        let mut load = |path| {
            let asset = self.prop_assets.resolve(path)?;
            scene
                .spawn(&asset, [0.0; 3], 0.0, 1.0, 0.0)
                .ok_or_else(|| format!("First-person part {path} has no drawable mesh"))
        };
        let arm = load(if pistol {
            pistol::ARM_MODEL
        } else {
            TOOL_ARM_MODEL
        })?;
        let main = load(if pistol { pistol::MODEL } else { CROWBAR_MODEL })?;
        let pistol_parts = if pistol {
            Some([load(pistol::SLIDE_MODEL)?, load(pistol::INSERT_MODEL)?])
        } else {
            None
        };
        let _tinted = scene.set_albedo_tint(arm, tint);
        let gpu = self.upload_tool_view(&scene, None);
        Ok(ToolView {
            scene,
            arm,
            main,
            pistol_parts,
            gpu,
            quality: self.quality,
            tint: tint.map(f32::to_bits),
            visible: false,
            depth: None,
        })
    }

    fn upload_tool_view(
        &mut self,
        scene: &DynamicScene,
        previous: Option<WgpuDynamic>,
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
                device: &self.device,
                queue: &self.queue,
                cache: &mut self.textures,
                material_layout: &self.material_layout,
                environment_layout: &self.environment_layout,
                caustics: &self.caustics,
                lightmaps: &self.lightmaps,
                environment,
                probes: &probes,
                planar: &self.planar_fallback_view,
                probe_fallback: &self.probe_fallback_view,
                planar_fallback: &self.planar_fallback_view,
                level: self.quality,
                lighting_level: self.lighting_quality,
            },
            scene,
            previous,
        )
    }

    pub(super) fn prepare_tool_depth(&mut self) {
        let requested = self
            .post
            .as_ref()
            .and_then(gpu::postprocess::PostProcess::scene_size);
        if let (Some(view), Some(size)) = (self.tool_view.as_mut(), requested)
            && view.visible
            && view.depth.as_ref().is_none_or(|(old, _)| *old != size)
        {
            view.depth = Some((size, Self::create_depth(&self.device, size)));
        }
    }

    #[cfg(feature = "visual-diagnostics")]
    pub(super) fn pistol_view_lighting_diagnostic(&self) -> Option<serde_json::Value> {
        let view = self.tool_view.as_ref().filter(|view| view.visible)?;
        let _moving_parts = view.pistol_parts?;
        let arm = view.gpu.diagnostic_uniform(0)?;
        let frame = view.gpu.diagnostic_uniform(1)?;
        let slide = view.gpu.diagnostic_uniform(2)?;
        let magazine = view.gpu.diagnostic_uniform(3)?;
        let shared = [frame, slide, magazine].into_iter().all(|part| {
            part.entity_irradiance.map(f32::to_bits) == arm.entity_irradiance.map(f32::to_bits)
                && part.entity_anchors == arm.entity_anchors
                && part.entity_direct == arm.entity_direct
        });
        Some(serde_json::json!({
            "shared": shared,
            "spatial": arm.entity_bounds_min[3] > 0.5,
            "indirect": arm.entity_anchors[0].irradiance,
            "centre_irradiance": arm.entity_irradiance,
            "direct_strengths": arm.entity_direct.map(|source| source.color_strength[3]),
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
        let Some((_, depth)) = view.depth.as_ref() else {
            return WorldDrawTotals::default();
        };
        let tool_frame = (*frame).with_occlusion(None, false);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("places-first-person-tool"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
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
                refraction: false,
                geometry: world,
                textures,
                materials,
                environment: environment.bind_group_for_probe(self.active_probe),
                props: None,
                dynamic: Some(&view.gpu),
                characters: None,
                capture_plane: None,
                filtering: self.filtering,
                frame: &tool_frame,
                cull: false,
            },
            &view.gpu,
        )
    }
}

fn set_piece_pose(scene: &mut DynamicScene, id: DynamicId, pose: ToolViewPose, offset: glam::Vec3) {
    let offset_world = pose.rotation.mul_vec3(offset);
    let position = glam::Vec3::new(
        pose.grip.x + offset_world.x,
        pose.grip.y + offset_world.y,
        pose.grip.z + offset_world.z,
    );
    let _posed = scene.set_pose(id, position.to_array(), pose.rotation.to_array());
}
