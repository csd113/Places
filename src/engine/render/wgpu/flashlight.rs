//! The attached spotlight's bounded visibility target. Geometry, posing and
//! material coverage are submitted by the ordinary world pipeline.

use glam::Vec3;

use crate::engine::lighting::flashlight::Flashlight;
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{DepthRange, Frustum};

use super::world::{WorldFrame, WorldPipeline};

const BASE_SHADOW_EDGE: u32 = 1_024;
const LARGE_SHADOW_EDGE: u32 = 1_536;
const LARGEST_SHADOW_EDGE: u32 = 2_048;
// At the standard view and beam angles, a 1,600-pixel drawable projects
// roughly 1,024 pixels across the beam. Use more samples above that point.
const LARGE_SHADOW_DRAWABLE_HEIGHT: u32 = 1_601;
const LARGEST_SHADOW_DRAWABLE_HEIGHT: u32 = 1_801;

#[must_use]
pub const fn shadow_edge(quality: QualityLevel, drawable_height: u32) -> u32 {
    match (quality, drawable_height) {
        (QualityLevel::High | QualityLevel::Ultra, LARGEST_SHADOW_DRAWABLE_HEIGHT..) => {
            LARGEST_SHADOW_EDGE
        }
        (QualityLevel::High | QualityLevel::Ultra, LARGE_SHADOW_DRAWABLE_HEIGHT..) => {
            LARGE_SHADOW_EDGE
        }
        _ => BASE_SHADOW_EDGE,
    }
}

pub struct FlashlightShadow {
    pub view: wgpu::TextureView,
    pub edge: u32,
    pub pipeline: WorldPipeline,
    pub frame: WorldFrame,
    pub valid: bool,
    light: Flashlight,
}

impl FlashlightShadow {
    pub fn new(
        device: &wgpu::Device,
        pipeline: WorldPipeline,
        flashlight: Flashlight,
        edge: u32,
    ) -> Self {
        let texture = depth_texture(device, edge);
        Self {
            view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
            edge,
            pipeline,
            frame: flashlight_frame(flashlight),
            valid: false,
            light: flashlight,
        }
    }

    pub fn aim(&mut self, light: Flashlight) {
        if self.light.position != light.position
            || self.light.direction != light.direction
            || self.light.outer_cos.to_bits() != light.outer_cos.to_bits()
            || self.light.range.to_bits() != light.range.to_bits()
        {
            self.frame = flashlight_frame(light);
            self.light = light;
            self.valid = false;
        }
    }

    pub fn invalidate(&mut self, bounds: &crate::engine::spatial::Aabb) {
        if self.valid && self.frame.frustum.intersects_aabb(bounds) {
            self.valid = false;
        }
    }

    pub fn ensure_edge(&mut self, device: &wgpu::Device, edge: u32) {
        if self.edge != edge {
            self.view =
                depth_texture(device, edge).create_view(&wgpu::TextureViewDescriptor::default());
            self.edge = edge;
            self.valid = false;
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
        texture_binding_view_dimension: None,
        format: super::surface::DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}

pub fn flashlight_frame(light: Flashlight) -> WorldFrame {
    beam_frame(light.projection(), light.position)
}

pub(super) fn beam_frame(matrix: glam::Mat4, eye: Vec3) -> WorldFrame {
    WorldFrame {
        view_projection: super::world::clip_correction().mul_mat4(&matrix),
        frustum: Frustum::from_view_projection(&matrix, DepthRange::NegativeOneToOne),
        eye,
        occlusion: crate::engine::render::common::occlusion::OcclusionView::EMPTY,
        clip_plane: [0.0; 4],
    }
}
