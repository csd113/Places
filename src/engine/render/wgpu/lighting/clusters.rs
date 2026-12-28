//! Per-view cluster construction. Camera changes rebuild the bitsets. A
//! radiometric edit alone does not change cluster support.

use crate::engine::lighting::clusters::Grid;

use super::super::gpu_timing::GpuTimer;
use super::Bindings;

pub struct Clusters {
    camera: wgpu::Buffer,
    pipeline: wgpu::ComputePipeline,
    binding: wgpu::BindGroup,
    cells: u32,
    words: u32,
    dirty: bool,
    previous: Option<glam::Mat4>,
}

impl Clusters {
    pub fn new(
        device: &wgpu::Device,
        grid: Grid,
        words: u32,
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
            cells: grid.cells,
            words,
            dirty: true,
            previous: None,
        }
    }

    pub const fn invalidate(&mut self, words: u32) {
        self.words = words;
        self.dirty = true;
    }

    /// Planar and probe views submit before the next camera write.
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        timer: &GpuTimer,
        matrix: glam::Mat4,
    ) {
        if self.words == 0 {
            return;
        }
        if self.previous != Some(matrix) {
            self.previous = Some(matrix);
            queue.write_buffer(&self.camera, 0, bytemuck::bytes_of(&matrix.to_cols_array()));
        } else if !self.dirty {
            return;
        }
        self.dirty = false;
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("lighting-clusters"),
            timestamp_writes: timer.compute_writes("clusters"),
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.binding, &[]);
        pass.dispatch_workgroups(self.cells.div_ceil(64), self.words, 1);
    }
}
