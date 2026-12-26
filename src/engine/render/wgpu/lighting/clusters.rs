//! Per-view cluster construction. Camera changes rebuild the bitsets. A
//! radiometric edit alone does not change cluster support.

use crate::engine::lighting::clusters::Grid;

use super::super::gpu_timing::GpuTimer;
use super::Bindings;

pub struct Clusters {
    camera: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    binding: wgpu::BindGroup,
    grid: Grid,
    previous: Option<glam::Mat4>,
}

impl Clusters {
    pub fn new(
        device: &wgpu::Device,
        grid: Grid,
        buffers: &Bindings,
        program: &wgpu::ComputePipeline,
    ) -> Self {
        let camera = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lighting-cluster-camera"),
            size: 64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::UNIFORM,
            mapped_at_creation: false,
        });
        let binding = super::super::compute::group(
            device,
            program,
            [
                camera.as_entire_binding(),
                buffers.lights.as_entire_binding(),
                buffers.clusters.as_entire_binding(),
            ],
        );
        Self {
            camera,
            pipeline: program.clone(),
            binding,
            grid,
            previous: None,
        }
    }

    pub const fn invalidate(&mut self) {
        self.previous = None;
    }

    /// Planar and probe views submit before the next camera write.
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        timer: &GpuTimer,
        matrix: glam::Mat4,
    ) {
        if self.previous == Some(matrix) {
            return;
        }
        self.previous = Some(matrix);
        queue.write_buffer(&self.camera, 0, bytemuck::bytes_of(&matrix.to_cols_array()));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("lighting-clusters"),
            timestamp_writes: timer.compute_writes("clusters"),
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.dispatch_workgroups(self.grid.cells.div_ceil(64), self.grid.words, 1);
    }
}
