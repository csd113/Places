//! Shared geometry bindings. Raster fallback and off-screen probes reference
//! the same immutable world and the same current rigid and skinned buffers.

/// Grow geometrically up to the actual storage binding limit. A renderer
/// never binds a prefix of an oversized tree.
pub(super) fn capacity(current: u64, required: u64, limit: u64) -> Result<u64, String> {
    if required > limit {
        return Err(format!(
            "Ray data needs {required} bytes, device limit {limit}"
        ));
    }
    if required <= current {
        return Ok(current);
    }
    Ok(required
        .checked_next_power_of_two()
        .unwrap_or(required)
        .min(limit))
}

pub(super) fn bytes<T>(rows: &[T]) -> u64 {
    u64::try_from(size_of_val(rows)).unwrap_or(u64::MAX)
}

pub struct StaticVisibility {
    pub live: super::lighting::Bindings,
    pub scene: wgpu::Buffer,
    pub rigid: wgpu::Buffer,
    pub instances: wgpu::Buffer,
    pub fallback_depth: wgpu::TextureView,
    pub posed: super::posed_visibility::PosedVisibility,
}

impl StaticVisibility {
    pub fn new(device: &wgpu::Device) -> Self {
        Self::for_world(device, super::lighting::Bindings::empty(device))
    }

    pub fn for_world(device: &wgpu::Device, live: super::lighting::Bindings) -> Self {
        let empty = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lighting-empty-geometry"),
            size: 96,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        Self {
            live,
            posed: super::posed_visibility::PosedVisibility::new(device),
            scene: empty.clone(),
            rigid: empty.clone(),
            instances: empty,
            fallback_depth: super::flashlight::depth_texture(device, 1)
                .create_view(&wgpu::TextureViewDescriptor::default()),
        }
    }

    pub fn bind_geometry(&mut self, data: &super::lighting::probes::Probes) -> bool {
        if self.scene == data.scene && self.rigid == data.rigid && self.instances == data.instances
        {
            return false;
        }
        self.scene.clone_from(&data.scene);
        self.rigid.clone_from(&data.rigid);
        self.instances.clone_from(&data.instances);
        true
    }
}
