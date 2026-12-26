//! Environment bindings: group 3's uniform and textures.
//!
//! Model transforms, atmosphere, reflection probes, planar and water views.
//! Upload only changed constants and retain the texture bindings across frames.

use super::texture::{SamplerPolicy, TextureCache};
use super::world::{ENVIRONMENT_UNIFORM_SIZE, EnvironmentUniform, environment_bind_group};

/// The 1x1 black cubemap the shader samples while no probe is resident.
///
/// The reference binds a one-texel black cube whenever no probe exists (or
/// during a capture), so a probe material always samples a complete cube. A
/// material's `reflection_mode` is zero until a complete capture is resident, so the value is
/// never visible; the resource exists so the binding is always valid.
#[must_use]
pub fn fallback_probe(device: &wgpu::Device) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("places-wgpu-probe-fallback"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 6,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("places-wgpu-probe-fallback-view"),
        dimension: Some(wgpu::TextureViewDimension::Cube),
        ..wgpu::TextureViewDescriptor::default()
    });
    (texture, view)
}

/// The 1x1 white planar mirror the shader samples while no plane is active.
#[must_use]
pub fn fallback_planar(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("places-wgpu-planar-fallback"),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        texture_binding_view_dimension: None,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &[255, 255, 255, 255],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

/// One environment uniform buffer and its group-3 bind groups.
///
/// Both local cubes are bound together for distance weighting at each
/// receiver. During captures, fallback textures preclude recursion.
pub struct EnvironmentBindings {
    buffer: wgpu::Buffer,
    live: wgpu::BindGroup,
    capture_bind_group: wgpu::BindGroup,
    uploaded: EnvironmentUniform,
}

impl EnvironmentBindings {
    /// Exact CPU mirror of the most recent GPU upload, for capture diagnostics.
    #[must_use]
    pub const fn uploaded_uniform(&self) -> &EnvironmentUniform {
        &self.uploaded
    }

    /// The linear sampler keeps reflections independent of surface filtering.
    #[must_use]
    #[expect(
        clippy::too_many_arguments,
        reason = "The GPU environment binds the existing device, texture resources and sampler policy together in one bootstrap operation."
    )]
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        cache: &TextureCache,
        probes: &[&wgpu::TextureView],
        planar: &wgpu::TextureView,
        fallback_probe: &wgpu::TextureView,
        fallback_planar: &wgpu::TextureView,
        caustics: &super::caustics::Caustics,
        uniform: &EnvironmentUniform,
    ) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-environment"),
            size: ENVIRONMENT_UNIFORM_SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&buffer, 0, bytemuck::bytes_of(uniform));
        let reflection_sampler = cache.sampler(SamplerPolicy::ClampLinear);
        let live = environment_bind_group(
            device,
            layout,
            &buffer,
            [
                probes.first().copied().unwrap_or(fallback_probe),
                probes.get(1).copied().unwrap_or(fallback_probe),
            ],
            planar,
            reflection_sampler,
            caustics,
            cache.sampler(SamplerPolicy::RepeatLow),
        );
        let capture_bind_group = environment_bind_group(
            device,
            layout,
            &buffer,
            [fallback_probe; 2],
            fallback_planar,
            reflection_sampler,
            caustics,
            cache.sampler(SamplerPolicy::RepeatLow),
        );
        Self {
            buffer,
            live,
            capture_bind_group,
            uploaded: *uniform,
        }
    }

    #[must_use]
    pub const fn bind_group(&self) -> &wgpu::BindGroup {
        &self.live
    }

    /// The group-3 bind group of a capture pass (fallback probe and planar).
    #[must_use]
    pub const fn capture_bind_group(&self) -> &wgpu::BindGroup {
        &self.capture_bind_group
    }

    /// Changes only transient sightline weather between already serialized views.
    pub fn update_storm(
        &mut self,
        queue: &wgpu::Queue,
        storm: &crate::engine::render::common::storm::StormUniform,
    ) {
        if self.uploaded.storm != *storm {
            queue.write_buffer(
                &self.buffer,
                u64::try_from(std::mem::offset_of!(EnvironmentUniform, storm)).unwrap_or(0),
                bytemuck::bytes_of(storm),
            );
            self.uploaded.storm = *storm;
        }
    }

    /// Writes a changed uniform value.
    ///
    /// Returns true when the buffer was written. The predicate compares every
    /// field the shader reads; a frame whose environment did not change writes
    /// nothing.
    pub fn update(&mut self, queue: &wgpu::Queue, uniform: &EnvironmentUniform) -> bool {
        if self.uploaded == *uniform {
            return false;
        }
        queue.write_buffer(&self.buffer, 0, bytemuck::bytes_of(uniform));
        self.uploaded = *uniform;
        true
    }
}
