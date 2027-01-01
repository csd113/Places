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

/// Compare the atmosphere once per scene sync. Hidden objects deliberately
/// keep the revision last sent to their own buffer until they are restored.
#[derive(Default)]
pub(super) struct SharedEnvironment {
    // Keep the large fog and storm tables out of renderer stack frames.
    previous: Option<Box<EnvironmentUniform>>,
    revision: u64,
}

#[derive(Clone, Copy)]
pub(super) struct FrameEnvironment<'a> {
    pub base: &'a EnvironmentUniform,
    revision: u64,
}

impl SharedEnvironment {
    pub(super) fn frame<'a>(&mut self, base: &'a EnvironmentUniform) -> FrameEnvironment<'a> {
        if self
            .previous
            .as_deref()
            .is_none_or(|old| bytemuck::bytes_of(old) != bytemuck::bytes_of(base))
        {
            self.revision = self.revision.wrapping_add(1).max(1);
            if let Some(previous) = self.previous.as_deref_mut() {
                *previous = *base;
            } else {
                self.previous = Some(Box::new(*base));
            }
        }
        FrameEnvironment {
            base,
            revision: self.revision,
        }
    }

    /// Reflection weather writes reach every binding, including hidden ones.
    pub(super) const fn set_storm(
        &mut self,
        storm: &crate::engine::render::common::storm::StormUniform,
    ) {
        if let Some(value) = self.previous.as_mut() {
            value.storm = *storm;
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Receiver {
    pub model: glam::Mat4,
    pub root: f32,
    pub ambient: f32,
    pub opacity: f32,
    pub local_probes: u32,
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
    shared_revision: u64,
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
            shared_revision: 0,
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
        if bytemuck::bytes_of(&self.uploaded.storm) != bytemuck::bytes_of(storm) {
            let _work =
                crate::engine::perf::workload::span("storm_write", std::mem::size_of_val(storm));
            queue.write_buffer(
                &self.buffer,
                u64::try_from(std::mem::offset_of!(EnvironmentUniform, storm)).unwrap_or(0),
                bytemuck::bytes_of(storm),
            );
            self.uploaded.storm = *storm;
        }
    }

    pub(super) const fn current(&self, frame: FrameEnvironment<'_>) -> bool {
        self.shared_revision == frame.revision
    }

    pub(super) fn moved(&self, transform: glam::Mat4) -> bool {
        bytemuck::bytes_of(&self.uploaded.model)
            != bytemuck::bytes_of(&transform.to_cols_array_2d())
    }

    /// GPU table order can change on admission or removal, independently of motion.
    pub(super) fn set_entity_slot(&mut self, queue: &wgpu::Queue, slot: u32) {
        if self.uploaded.entity_slot != slot {
            self.uploaded.entity_slot = slot;
            queue.write_buffer(
                &self.buffer,
                u64::try_from(std::mem::offset_of!(EnvironmentUniform, entity_slot))
                    .unwrap_or_default(),
                bytemuck::bytes_of(&slot),
            );
        }
    }

    /// Publish only the aligned receiver prefix when the atmosphere is
    /// current. The CPU mirror is also used by blended and instanced draws.
    pub(super) fn update_receiver(
        &mut self,
        queue: &wgpu::Queue,
        frame: FrameEnvironment<'_>,
        receiver: Receiver,
    ) -> bool {
        const PARAMETERS: usize = std::mem::offset_of!(EnvironmentUniform, posed_root);
        const SHARED: usize = std::mem::offset_of!(EnvironmentUniform, fog_color);
        if !self.current(frame) {
            self.shared_revision = frame.revision;
            let mut full = frame
                .base
                .with_model(receiver.model)
                .with_posed_visibility_root(receiver.root)
                .with_posed_ambient_base(receiver.ambient)
                .with_opacity(receiver.opacity);
            full.local_probes = receiver.local_probes;
            full.entity_slot = self.uploaded.entity_slot;
            return self.update(queue, &full);
        }
        let moved = self.moved(receiver.model);
        let opacity = EnvironmentUniform::clamp_opacity(receiver.opacity);
        let current = &mut self.uploaded;
        let fields = current.opacity.to_bits() != opacity.to_bits()
            || current.posed_root.to_bits() != receiver.root.to_bits()
            || current.posed_ambient_base.to_bits() != receiver.ambient.to_bits()
            || current.local_probes != receiver.local_probes;
        if !moved && !fields {
            return false;
        }
        if moved {
            current.set_model(receiver.model);
        }
        current.opacity = opacity;
        current.posed_root = receiver.root;
        current.posed_ambient_base = receiver.ambient;
        current.local_probes = receiver.local_probes;
        let start = if moved { 0 } else { PARAMETERS };
        let end = if fields { SHARED } else { PARAMETERS };
        // These offsets delimit fields of this same Pod value.
        let all = bytemuck::bytes_of(current);
        let (offset, bytes) = all.get(start..end).map_or((0, all), |range| (start, range));
        let _work = crate::engine::perf::workload::span("env_write", bytes.len());
        queue.write_buffer(
            &self.buffer,
            u64::try_from(offset).unwrap_or_default(),
            bytes,
        );
        true
    }

    /// Writes a changed uniform value.
    ///
    /// Returns true when the buffer was written. The predicate compares every
    /// field the shader reads; a frame whose environment did not change writes
    /// nothing.
    pub fn update(&mut self, queue: &wgpu::Queue, uniform: &EnvironmentUniform) -> bool {
        if bytemuck::bytes_of(&self.uploaded) == bytemuck::bytes_of(uniform) {
            return false;
        }
        let _work =
            crate::engine::perf::workload::span("env_write", std::mem::size_of_val(uniform));
        queue.write_buffer(&self.buffer, 0, bytemuck::bytes_of(uniform));
        self.uploaded = *uniform;
        true
    }
}
