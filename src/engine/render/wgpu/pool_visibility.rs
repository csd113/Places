//! Open the pool capture's depth only where the eye can sample it this frame.
use super::gpu_timing::GpuTimer;
use super::reflections::PlanarTarget;
use super::world::WorldFrame;
use crate::engine::lighting::reflections::ReflectionPlane;
use crate::engine::render::DrawableSize;

// Match the depth footprint and dispatch in pool_visibility.wgsl.
const EDGE: u32 = 8;
const GROUP: u32 = 8;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Region {
    plane: [f32; 4],
    scene: [u32; 2],
    mirror: [u32; 2],
}

impl Region {
    pub(super) fn new(
        frame: &WorldFrame,
        plane: &ReflectionPlane,
        scene: DrawableSize,
        target: &PlanarTarget,
    ) -> Option<Self> {
        // Only exactly coplanar water has the same undistorted projection
        // in both views. Keep ordinary mirrors and waterline crossings live.
        let [_, low, _] = plane.bounds.min;
        let [_, high, _] = plane.bounds.max;
        if !plane.pool
            || glam::Vec3::from_array(plane.normal) != glam::Vec3::Y
            || low + plane.offset != 0.0
            || high + plane.offset != 0.0
            || frame.eye.y + plane.offset < 0.015
            || scene.is_empty()
            || target.size.is_empty()
        {
            return None;
        }
        // Move the test plane two millimetres towards the eye. Transform
        // once in double precision so the depth comparison needs no divide.
        let matrix = frame.view_projection.as_dmat4();
        if matrix.determinant().abs() < 1.0e-12_f64 {
            return None;
        }
        let world = glam::DVec4::new(0.0, 1.0, 0.0, f64::from(plane.offset) - 0.002);
        let clip = matrix
            .inverse()
            .transpose()
            .mul_vec4(world)
            .try_normalize()?;
        Some(Self {
            plane: clip.as_vec4().to_array(),
            scene: [scene.width, scene.height],
            mirror: [target.size.width, target.size.height],
        })
    }
}

pub(super) struct Programs {
    uniform: wgpu::Buffer,
    collect: wgpu::ComputePipeline,
    fill: wgpu::RenderPipeline,
}

/// Local to one frame. The mirror's receiver pass reclaims the queue
/// immediately after this group has been used to open the depth buffer.
pub(super) struct Mask(wgpu::BindGroup);

pub(super) struct Inputs<'a> {
    pub region: Region,
    pub depth: &'a wgpu::TextureView,
    pub scratch: &'a wgpu::Buffer,
}

impl Programs {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let label = Some("pool-visibility");
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label,
            size: super::buffer_element_bytes::<Region>(),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label,
            source: wgpu::ShaderSource::Wgsl(include_str!("pool_visibility.wgsl").into()),
        });
        let collect = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label,
            layout: None,
            module: &module,
            entry_point: None,
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let fill = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label,
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: None,
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: super::reflections::REFLECTION_DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: None,
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            uniform,
            collect,
            fill,
        }
    }

    pub(super) fn collect(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        inputs: &Inputs<'_>,
        timer: &GpuTimer,
    ) -> Option<Mask> {
        let Inputs {
            region,
            depth,
            scratch,
        } = *inputs;
        let [x, y] = region.scene.map(|n| n.div_ceil(EDGE));
        let bytes = u64::from(x.div_ceil(32))
            .checked_mul(u64::from(y))?
            .checked_mul(4)?;
        if bytes > scratch.size()
            || x.max(y).div_ceil(GROUP) > device.limits().max_compute_workgroups_per_dimension
        {
            return None;
        }
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&region));
        encoder.clear_buffer(scratch, 0, Some(bytes));
        let group = super::compute::group(
            device,
            &self.collect,
            [
                self.uniform.as_entire_binding(),
                scratch.as_entire_binding(),
                wgpu::BindingResource::TextureView(depth),
            ],
        );
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("pool-visibility"),
            timestamp_writes: timer.compute_writes("pool-visibility"),
        });
        pass.set_pipeline(&self.collect);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(x.div_ceil(GROUP), y.div_ceil(GROUP), 1);
        drop(pass);
        Some(Mask(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pool-depth-coverage"),
            layout: &self.fill.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: scratch.as_entire_binding(),
                },
            ],
        })))
    }

    pub(super) fn bind(&self, pass: &mut wgpu::RenderPass<'_>, mask: &Mask) {
        pass.set_pipeline(&self.fill);
        pass.set_bind_group(0, &mask.0, &[]);
    }
}
