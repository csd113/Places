//! Shared source meshes with one transform and material tint per placement.

use crate::engine::render::common::prop_vertices::SharedVertices;
use crate::engine::spatial::Aabb;
use bytemuck::{Pod, Zeroable};
use std::sync::Arc;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Instance {
    model: [[f32; 4]; 4],
    normal: [[f32; 4]; 4],
    tint: [f32; 3],
    rigid: u32,
}

#[cfg(test)]
impl Instance {
    pub(super) const FIELD_OFFSETS: [usize; 4] = [
        std::mem::offset_of!(Self, model),
        std::mem::offset_of!(Self, normal),
        std::mem::offset_of!(Self, tint),
        std::mem::offset_of!(Self, rigid),
    ];
}

pub struct SharedChunk {
    pub binding: wgpu::BindGroup,
    instances: wgpu::Buffer,
    pub bounds: Vec<Aabb>,
}

#[derive(Default)]
pub struct Plan {
    pub instances: u64,
    pub chunk: Option<usize>,
}

pub fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("places-prop-instance-layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: wgpu::BufferSize::new(super::buffer_element_bytes::<Instance>()),
            },
            count: None,
        }],
    })
}

impl Plan {
    pub fn admitted(&self, device: &wgpu::Device) -> bool {
        if device.limits().max_bind_groups < 6 {
            return false;
        }
        let limit = device.limits().max_storage_buffer_binding_size;
        self.instances
            .checked_mul(super::buffer_element_bytes::<Instance>())
            .is_some_and(|bytes| bytes > 0 && bytes <= limit)
    }

    pub fn upload(
        &self,
        device: &wgpu::Device,
        shared: &SharedVertices,
    ) -> super::props::PropChunk {
        let vertex_count = shared.asset.model.vertices.len();
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-canonical-prop-vertices"),
            size: u64::try_from(vertex_count)
                .unwrap_or(u64::MAX)
                .saturating_mul(super::world::WORLD_VERTEX_STRIDE)
                .max(4),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let index_buffer = super::world::staged_index_buffer(
            device,
            shared.asset.model.indices.len(),
            "places-canonical-prop-indices",
        );
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-prop-instance-transforms"),
            size: self
                .instances
                .saturating_mul(super::buffer_element_bytes::<Instance>()),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("places-prop-instance-binding"),
            layout: &layout(device),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: instances.as_entire_binding(),
            }],
        });
        super::props::PropChunk {
            vertex_buffer,
            index_buffer,
            vertex_count: u32::try_from(vertex_count).unwrap_or(u32::MAX),
            shared: Some(SharedChunk {
                binding,
                instances,
                bounds: Vec::new(),
            }),
        }
    }
}

impl SharedChunk {
    pub fn append_slice(
        &mut self,
        queue: &wgpu::Queue,
        placements: &[crate::engine::render::common::canonical_props::CanonicalPlacement],
    ) -> std::ops::Range<u32> {
        let first = u32::try_from(self.bounds.len()).unwrap_or(u32::MAX);
        let records: Vec<Instance> = placements
            .iter()
            .map(|placement| {
                self.bounds.push(placement.bounds);
                Instance {
                    model: placement.model.to_cols_array_2d(),
                    normal: placement.normal.to_cols_array_2d(),
                    tint: placement.tint,
                    rigid: 0,
                }
            })
            .collect();
        queue.write_buffer(
            &self.instances,
            u64::from(first).saturating_mul(super::buffer_element_bytes::<Instance>()),
            bytemuck::cast_slice(&records),
        );
        first..u32::try_from(self.bounds.len()).unwrap_or(u32::MAX)
    }

    pub fn bytes(&self) -> u64 {
        self.instances.size()
    }
}

pub fn identity(shared: &SharedVertices) -> *const crate::engine::props::LoadedPropAsset {
    Arc::as_ptr(&shared.asset)
}

/// Rigid actors with compatible material bindings share a draw. Their pose
/// and placement stay independent as the scene changes.
pub struct DynamicInstances {
    pub binding: wgpu::BindGroup,
    buffer: wgpu::Buffer,
    uploaded: Vec<Instance>,
    pending: Vec<Instance>,
}

impl DynamicInstances {
    pub fn new(device: &wgpu::Device, count: usize) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-rigid-instance-transforms"),
            size: u64::try_from(count)
                .unwrap_or(u64::MAX)
                .saturating_mul(super::buffer_element_bytes::<Instance>())
                .max(super::buffer_element_bytes::<Instance>()),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("places-rigid-instance-binding"),
            layout: &layout(device),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        Self {
            binding,
            buffer,
            uploaded: Vec::new(),
            pending: Vec::with_capacity(count),
        }
    }

    pub fn update(
        &mut self,
        queue: &wgpu::Queue,
        uniforms: impl Iterator<Item = super::world::EnvironmentUniform>,
    ) {
        self.pending.clear();
        self.pending.extend(uniforms.map(|uniform| {
            let [x, y, z] = uniform.normal_model;
            Instance {
                model: uniform.model,
                normal: [x, y, z, [0.0, 0.0, 0.0, 1.0]],
                tint: [1.0; 3],
                rigid: 1,
            }
        }));
        if bytemuck::cast_slice::<Instance, u8>(&self.pending)
            != bytemuck::cast_slice::<Instance, u8>(&self.uploaded)
        {
            queue.write_buffer(&self.buffer, 0, bytemuck::cast_slice(&self.pending));
            std::mem::swap(&mut self.uploaded, &mut self.pending);
        }
    }
}
