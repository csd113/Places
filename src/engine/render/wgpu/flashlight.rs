//! The attached spotlight's bounded visibility target. Geometry, posing and
//! material coverage are submitted by the ordinary world pipeline.

use glam::Vec3;

use crate::engine::lighting::flashlight::Flashlight;
use crate::engine::spatial::{DepthRange, Frustum};

use super::world::{WorldFrame, WorldPipeline};

pub const SHADOW_EDGE: u32 = 1024;

pub struct FlashlightShadow {
    pub view: wgpu::TextureView,
    pub pipeline: WorldPipeline,
    pub frame: WorldFrame,
}

impl FlashlightShadow {
    pub fn new(device: &wgpu::Device, pipeline: WorldPipeline, flashlight: Flashlight) -> Self {
        let texture = depth_texture(device, SHADOW_EDGE);
        Self {
            view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
            pipeline,
            frame: flashlight_frame(flashlight),
        }
    }
}

pub fn depth_texture(device: &wgpu::Device, edge: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("places-flashlight-visibility"),
        size: wgpu::Extent3d {
            width: edge,
            height: edge,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: super::surface::DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Validated finite spotlight inputs use glam floating-point vector/matrix arithmetic."
)]
pub fn flashlight_frame(light: Flashlight) -> WorldFrame {
    let up = if light.direction.dot(Vec3::Y).abs() > 0.99 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let projection = glam::camera::rh::proj::opengl::perspective(
        2.0 * light.outer_cos.acos(),
        1.0,
        0.015,
        light.range,
    );
    let view =
        glam::camera::rh::view::look_at_mat4(light.position, light.position + light.direction, up);
    let matrix = projection * view;
    WorldFrame {
        view_projection: super::world::clip_correction() * matrix,
        frustum: Frustum::from_view_projection(&matrix, DepthRange::NegativeOneToOne),
        eye: light.position,
        occlusion: crate::engine::render::common::occlusion::OcclusionView::EMPTY,
        clip_plane: [0.0; 4],
    }
}
