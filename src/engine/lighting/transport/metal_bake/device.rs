//! Bounded dispatch and readback for one compiler-owned Metal device.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use wgpu::util::DeviceExt as _;

use super::super::ShadowSegment;
use super::{MISS, millis};

pub(in crate::engine::lighting::transport) const TILE_RAYS: usize = 65_536;
const WAIT: Duration = Duration::from_secs(8);
const TILE_IDS_BYTES: u64 = 262_144;
const TILE_INPUT_BYTES: u64 = 2_097_152;

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct PackedRay {
    origin: [f32; 4],
    direction_limit: [f32; 4],
}

impl From<ShadowSegment> for PackedRay {
    fn from(ray: ShadowSegment) -> Self {
        let [x, y, z] = ray.origin;
        let [dx, dy, dz] = ray.direction;
        Self {
            origin: [x, y, z, 0.0],
            direction_limit: [dx, dy, dz, ray.limit],
        }
    }
}

pub(in crate::engine::lighting::transport) struct HardwareQueries {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    rays: wgpu::Buffer,
    ids: wgpu::Buffer,
    readback: wgpu::Buffer,
    count: wgpu::Buffer,
    failed: Arc<AtomicBool>,
}

impl HardwareQueries {
    pub(in crate::engine::lighting::transport) fn new(
        vertices: &[[f32; 3]],
    ) -> Result<Self, String> {
        let start = Instant::now();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::METAL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::METAL))
            .into_iter()
            .find(|adapter| {
                let info = adapter.get_info();
                info.backend == wgpu::Backend::Metal
                    && matches!(
                        info.device_type,
                        wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
                    )
                    && adapter
                        .features()
                        .contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
            })
            .ok_or("no native Metal GPU with EXPERIMENTAL_RAY_QUERY")?;
        let adapter_info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("Places compiler Full base Metal visibility"),
            required_features: wgpu::Features::EXPERIMENTAL_RAY_QUERY,
            required_limits:
                wgpu::Limits::default().using_minimum_supported_acceleration_structure_values(),
            // SAFETY: The validated shader and bounded geometry use the checked
            // wgpu acceleration-structure and compute APIs.
            experimental_features: unsafe { wgpu::ExperimentalFeatures::enabled() },
            ..Default::default()
        }))
        .map_err(|error| format!("open Metal bake device: {error}"))?;
        crate::engine::logging::info(format_args!(
            "[bake-metal] adapter={} backend={:?} device_ms={:.3} max_buffer_bytes={} max_storage_binding_bytes={}",
            adapter_info.name,
            adapter_info.backend,
            millis(start),
            device.limits().max_buffer_size,
            device.limits().max_storage_buffer_binding_size,
        ));

        let failed = Arc::new(AtomicBool::new(false));
        let errors = Arc::clone(&failed);
        device.on_uncaptured_error(Arc::new(move |error| {
            errors.store(true, Ordering::Relaxed);
            crate::engine::logging::warn(format_args!("[bake-metal] device error: {error}"));
        }));
        let lost = Arc::clone(&failed);
        device.set_device_lost_callback(move |reason, message| {
            if reason != wgpu::DeviceLostReason::Destroyed {
                lost.store(true, Ordering::Relaxed);
                crate::engine::logging::warn(format_args!(
                    "[bake-metal] device lost: {reason:?}: {message}"
                ));
            }
        });

        let setup = Instant::now();
        let buffers = setup_buffers(&device, &queue, vertices)?;
        if failed.load(Ordering::Relaxed) {
            return Err("Metal device failed during geometry or pipeline setup".into());
        }
        crate::engine::logging::info(format_args!(
            "[bake-metal] triangles={} geometry_pipeline_ms={:.3}",
            vertices.len() / 3,
            millis(setup),
        ));
        Ok(Self {
            device,
            queue,
            failed,
            pipeline: buffers.pipeline,
            group: buffers.group,
            rays: buffers.rays,
            ids: buffers.ids,
            readback: buffers.readback,
            count: buffers.count,
        })
    }

    pub(in crate::engine::lighting::transport) fn query(
        &self,
        rays: &[Option<ShadowSegment>],
    ) -> Result<Vec<u32>, String> {
        if rays.is_empty() {
            return Ok(Vec::new());
        }
        if rays.len() > TILE_RAYS || self.failed.load(Ordering::Relaxed) {
            return Err("Metal visibility tile or device is unavailable".into());
        }
        let count = u32::try_from(rays.len()).map_err(|error| error.to_string())?;
        let size = u64::from(count).saturating_mul(4);
        let packed: Vec<_> = rays
            .iter()
            .map(|ray| ray.map_or_else(PackedRay::default, PackedRay::from))
            .collect();
        self.queue
            .write_buffer(&self.rays, 0, bytemuck::cast_slice(&packed));
        self.queue
            .write_buffer(&self.count, 0, bytemuck::cast_slice(&[count, 0, 0, 0]));
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(count.div_ceil(64), 1, 1);
        }
        encoder.copy_buffer_to_buffer(&self.ids, 0, &self.readback, 0, size);
        let submitted = self
            .queue
            .submit([encoder.finish()])
            .ok_or("Metal visibility submission failed")?;
        let slice = self.readback.slice(..size);
        let (sender, receiver) = mpsc::sync_channel(1);
        slice.map_async(wgpu::MapMode::Read, move |status| {
            drop(sender.send(status));
        });
        wait(&self.device, submitted)?;
        receiver
            .try_recv()
            .map_err(|error| format!("Metal map callback: {error}"))?
            .map_err(|error| format!("Metal visibility readback: {error}"))?;
        if self.failed.load(Ordering::Relaxed) {
            self.readback.unmap();
            return Err("Metal device failed during visibility dispatch".into());
        }
        let result = slice
            .get_mapped_range()
            .map_err(|error| error.to_string())
            .and_then(|view| {
                let ids = bytemuck::try_cast_slice::<u8, u32>(&view)
                    .map_err(|error| error.to_string())?;
                if ids.len() != rays.len()
                    || ids
                        .iter()
                        .zip(rays)
                        .any(|(&id, ray)| ray.is_none() && id != MISS)
                {
                    return Err("Metal visibility readback does not match its inputs".into());
                }
                Ok(ids.to_vec())
            });
        self.readback.unmap();
        result
    }
}

struct Resources {
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    rays: wgpu::Buffer,
    ids: wgpu::Buffer,
    readback: wgpu::Buffer,
    count: wgpu::Buffer,
}

fn setup_buffers(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    vertices: &[[f32; 3]],
) -> Result<Resources, String> {
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let setup = create_resources(device, queue, vertices);
    for scope in [internal, memory, validation] {
        if let Some(error) = pollster::block_on(scope.pop()) {
            return Err(format!("Metal visibility setup: {error}"));
        }
    }
    setup
}

fn create_resources(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    vertices: &[[f32; 3]],
) -> Result<Resources, String> {
    let shader = device.create_shader_module(wgpu::include_wgsl!("ray_query.wgsl"));
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("Places Metal opaque candidate query"),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });

    let tlas = build_acceleration_structure(device, queue, vertices)?;
    let rays = buffer(
        device,
        "Metal input rays",
        TILE_INPUT_BYTES,
        wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
    );
    let ids = buffer(
        device,
        "Metal primitive IDs",
        TILE_IDS_BYTES,
        wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
    );
    let readback = buffer(
        device,
        "Metal ray readback",
        TILE_IDS_BYTES,
        wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
    );
    let count = buffer(
        device,
        "Metal active ray count",
        16,
        wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    );
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Places Metal opaque candidate bindings"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: tlas.as_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: rays.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: ids.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: count.as_entire_binding(),
            },
        ],
    });
    Ok(Resources {
        pipeline,
        group,
        rays,
        ids,
        readback,
        count,
    })
}

fn build_acceleration_structure(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    vertices: &[[f32; 3]],
) -> Result<wgpu::Tlas, String> {
    let vertex_count = u32::try_from(vertices.len()).map_err(|error| error.to_string())?;
    let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Places Metal opaque vertices"),
        contents: bytemuck::cast_slice(vertices),
        usage: wgpu::BufferUsages::BLAS_INPUT,
    });
    let shape = wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count,
        index_format: None,
        index_count: None,
        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
    };
    let flags = wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE;
    let update_mode = wgpu::AccelerationStructureUpdateMode::Build;
    let blas = device.create_blas(
        &wgpu::CreateBlasDescriptor {
            label: Some("Places Metal opaque BLAS"),
            flags,
            update_mode,
        },
        wgpu::BlasGeometrySizeDescriptors::Triangles {
            descriptors: vec![shape.clone()],
        },
    );
    let mut tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("Places Metal opaque TLAS"),
        max_instances: 1,
        flags,
        update_mode,
    });
    *tlas
        .get_mut_single(0)
        .ok_or("could not place the Metal TLAS instance")? =
        Some(wgpu::TlasInstance::from_blas_untransformed(&blas));
    let build = wgpu::BlasBuildEntry {
        blas: &blas,
        geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
            size: &shape,
            vertex_buffer: &input,
            first_vertex: 0,
            vertex_stride: 12,
            index_buffer: None,
            first_index: None,
            transform_buffer: None,
            transform_buffer_offset: None,
        }]),
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.build_acceleration_structures(Some(&build), Some(&tlas));
    let submission = queue
        .submit([encoder.finish()])
        .ok_or("Metal acceleration structure submission failed")?;
    wait(device, submission)?;
    Ok(tlas)
}

fn wait(device: &wgpu::Device, submission: wgpu::SubmissionIndex) -> Result<(), String> {
    device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(WAIT),
        })
        .map(|_| ())
        .map_err(|error| format!("Metal GPU submission: {error}"))
}

fn buffer(
    device: &wgpu::Device,
    label: &str,
    size: u64,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: false,
    })
}
