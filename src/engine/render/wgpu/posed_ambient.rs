//! Pose-owned scalar accessibility. Direct and residual-direction rays retain
//! fragment precision; front/back samples never share a sharp vertex seam.
use crate::engine::lighting::posed_visibility::ambient_needs_reset;
use wgpu::util::DeviceExt;

pub(super) const SOURCE: &str = concat!(
    include_str!("../../lighting/posed_directions.wgsl"),
    include_str!("posed_visibility_layout.wgsl"),
    include_str!("../../lighting/tracing.wgsl"),
    include_str!("../../lighting/posed_traversal.wgsl"),
    include_str!("posed_ambient.wgsl"),
);

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Vertex {
    pub position_root: [f32; 4],
    pub normal_scale: [f32; 4],
    pub rotation: [f32; 4],
    pub reach: [f32; 4],
}

pub(super) struct Ambient {
    pub output: wgpu::Buffer,
    input: wgpu::Buffer,
    count_buffer: wgpu::Buffer,
    reset: bool,
    count: u32,
    groups: [u32; 2],
    pipeline: Option<wgpu::ComputePipeline>,
    binding: Option<wgpu::BindGroup>,
    dirty: bool,
}

impl Ambient {
    pub fn new(device: &wgpu::Device) -> Self {
        let buffer = |label, size| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_DST
                    | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            })
        };
        Self {
            output: buffer("posed-ambient-output", 16),
            input: buffer("posed-ambient-input", 64),
            count_buffer: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("posed-ambient-count"),
                contents: &[0_u8; 16],
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            }),
            reset: true,
            count: 0,
            groups: [0, 0],
            pipeline: None,
            binding: None,
            dirty: false,
        }
    }

    fn pipeline(device: &wgpu::Device) -> wgpu::ComputePipeline {
        super::compute::pipeline(device, "places-posed-ambient", SOURCE)
    }

    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        [nodes, triangles, materials]: [&wgpu::Buffer; 3],
        count: u32,
        upload: impl FnOnce(&wgpu::Buffer, bool) -> Result<(), String>,
    ) -> Result<bool, String> {
        self.dirty = false;
        let layout_changed = self.count != count;
        self.reset = ambient_needs_reset(self.reset, true, self.count, count);
        self.count = count;
        if self.count == 0 {
            self.dirty = false;
            return Ok(false);
        }
        // A large crowd can exceed one dispatch dimension while remaining
        // well within the admitted storage. Keep one group per vertex.
        let limit_per_axis = device.limits().max_compute_workgroups_per_dimension;
        let rows = self.count.div_ceil(limit_per_axis.max(1));
        let columns = self.count.div_ceil(rows.max(1));
        if rows > limit_per_axis || columns.checked_mul(rows).is_none() {
            return Err(
                "Posed ambient dispatch exceeds the current device workgroup budget".into(),
            );
        }
        self.groups = [columns, rows];
        let input_size = u64::from(self.count).saturating_mul(64);
        let output_size = u64::from(self.count).saturating_mul(16);
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if input_size > limit || output_size > limit {
            return Err("Posed ambient exceeds the existing storage budget".into());
        }
        let resize = |buffer: &mut wgpu::Buffer, size: u64| {
            let changed = buffer.size() < size;
            if changed {
                *buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("posed-ambient-capacity"),
                    size: size.checked_next_power_of_two().unwrap_or(size).min(limit),
                    usage: wgpu::BufferUsages::STORAGE
                        | wgpu::BufferUsages::COPY_DST
                        | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                });
            }
            changed
        };
        let input_changed = resize(&mut self.input, input_size);
        let changed = resize(&mut self.output, output_size);
        upload(&self.input, layout_changed || input_changed)?;
        let pipeline = self.pipeline.get_or_insert_with(|| Self::pipeline(device));
        self.binding = Some(super::compute::group(
            device,
            pipeline,
            [
                nodes.as_entire_binding(),
                triangles.as_entire_binding(),
                self.input.as_entire_binding(),
                self.output.as_entire_binding(),
                self.count_buffer.as_entire_binding(),
                materials.as_entire_binding(),
            ],
        ));
        self.dirty = self.reset;
        Ok(changed)
    }

    pub const fn clear(&mut self) {
        self.count = 0;
        self.dirty = false;
        self.reset = true;
    }

    /// Explicit BENCH capture readback; normal rendering never synchronizes here.
    pub fn diagnostic_values(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<Vec<[f32; 4]>, String> {
        if self.count == 0 {
            return Ok(Vec::new());
        }
        let size = u64::from(self.count).saturating_mul(16);
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("posed-ambient-readback"),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.copy_buffer_to_buffer(&self.output, 0, &staging, 0, size);
        let submission = queue
            .submit([encoder.finish()])
            .ok_or("posed ambient readback submission failed")?;
        let (sender, receiver) = std::sync::mpsc::channel();
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                let _sent = sender.send(result);
            });
        let _status = device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(5)),
            })
            .map_err(|error| error.to_string())?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(1))
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        let view = staging
            .slice(..)
            .get_mapped_range()
            .map_err(|error| error.to_string())?;
        let values = bytemuck::cast_slice::<u8, [f32; 4]>(&view).to_vec();
        drop(view);
        staging.unmap();
        Ok(values)
    }

    #[cfg(feature = "visual-diagnostics")]
    pub const fn vertex_count(&self) -> u32 {
        self.count
    }

    pub fn projected_bytes(&self, vertices: usize, limit: u64) -> Result<u64, String> {
        use super::lighting_visibility::capacity;
        let count = u64::try_from(vertices).map_err(|e| e.to_string())?;
        let input = capacity(self.input.size(), count.saturating_mul(64), limit)?;
        let output = capacity(self.output.size(), count.saturating_mul(16), limit)?;
        Ok(input
            .saturating_add(output)
            .saturating_add(self.count_buffer.size()))
    }

    pub fn device_bytes(&self) -> u64 {
        self.input
            .size()
            .saturating_add(self.output.size())
            .saturating_add(self.count_buffer.size())
    }

    pub const fn pending(&self) -> bool {
        self.dirty && self.count > 0
    }

    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &wgpu::Queue,
        timestamp_writes: Option<wgpu::ComputePassTimestampWrites<'_>>,
    ) {
        if !self.dirty || self.count == 0 {
            return;
        }
        queue.write_buffer(
            &self.count_buffer,
            0,
            bytemuck::cast_slice(&[self.count, u32::from(self.reset), self.groups[0], 0]),
        );
        if let (Some(binding), Some(pipeline)) = (&self.binding, &self.pipeline) {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("posed-ambient"),
                timestamp_writes,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, binding, &[]);
            pass.dispatch_workgroups(self.groups[0], self.groups[1], 1);
        }
        self.dirty = false;
        self.reset = false;
    }
}
