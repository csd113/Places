//! Hardware traversal returns a primitive ID or miss. The checked mode
//! certifies opaque candidates using the reference triangle and BVH predicates.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use crate::engine::materials::AlphaMode;
use crate::engine::runtime_work::RuntimeWork;
use rayon::prelude::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use wgpu::util::DeviceExt as _;

use super::super::{
    BvhNode, FiniteShadowRay, PreparedRay, RAY_EPS_M, TransportScene, ray_slab_entry, safe_inverse,
    slab_entry,
};
use super::{RayDecision, RtxBakeReport};

const TRIANGLE_LIMIT: usize = 131_072;
const MAX_LIGHTING_BUFFER: u64 = 512 << 20;
const TILE_RAYS: u32 = 65_536;
const MISS: u32 = u32::MAX;
const WAIT: Duration = Duration::from_secs(8);
const IDENTITY: [f32; 12] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PackedRay {
    origin: [f32; 4],
    direction_limit: [f32; 4],
}

impl From<FiniteShadowRay> for PackedRay {
    fn from(ray: FiniteShadowRay) -> Self {
        let [ox, oy, oz] = ray.origin;
        let [dx, dy, dz] = ray.direction;
        Self {
            origin: [ox, oy, oz, 0.0],
            direction_limit: [dx, dy, dz, ray.limit],
        }
    }
}

pub(super) struct ProofIndex {
    prim_slots: Vec<usize>,
    leaf_by_slot: Vec<usize>,
    parents: Vec<usize>,
    material_leaves: Vec<BvhNode>,
}

impl ProofIndex {
    pub(super) fn transport_geometry(
        scene: &TransportScene,
    ) -> Result<(Vec<[f32; 3]>, Vec<u32>), String> {
        let (proof, vertices) = Self::build(scene)?;
        if !proof.material_leaves.is_empty() {
            return Err("Full RTX transport requires opaque shadow casting geometry".into());
        }
        let surfaces = proof
            .prim_slots
            .iter()
            .map(|&slot| {
                scene
                    .ray_triangles
                    .get(slot)
                    .map(|triangle| triangle.surface)
                    .ok_or_else(|| "RTX primitive has no transport surface".to_owned())
            })
            .collect::<Result<_, _>>()?;
        Ok((vertices, surfaces))
    }

    fn build(scene: &TransportScene) -> Result<(Self, Vec<[f32; 3]>), String> {
        if scene.ray_triangles.len() > TRIANGLE_LIMIT {
            return Err("scene exceeds the experimental RTX triangle budget".into());
        }
        let mut verts = Vec::new();
        let mut prim_slots = Vec::new();
        let mut material_slots = Vec::new();
        for (slot, tri) in scene.ray_triangles.iter().enumerate() {
            let alpha = usize::try_from(tri.surface)
                .ok()
                .and_then(|index| scene.surface_alpha.get(index))
                .and_then(Option::as_ref);
            if !tri.transmissive && alpha.is_none_or(|s| s.alpha.mode == AlphaMode::Opaque) {
                prim_slots.push(slot);
                verts.extend_from_slice(&tri.corners);
            } else if !tri.transmissive {
                // CPU visibility ignores transmissive triangles. Alpha-tested
                // and blended triangles still affect direct shadow throughput.
                material_slots.push(slot);
            }
        }
        if prim_slots.is_empty() {
            return Err("scene contains no supported opaque blockers".into());
        }
        let mut leaf_by_slot = vec![usize::MAX; scene.ray_triangles.len()];
        let mut parents = vec![usize::MAX; scene.ray_nodes.len()];
        for (node_index, node) in scene.ray_nodes.iter().enumerate() {
            let first = usize::try_from(node.first).map_err(|error| error.to_string())?;
            if node.count == 0 {
                let right = usize::try_from(node.right).map_err(|error| error.to_string())?;
                for child in [first, right] {
                    *parents.get_mut(child).ok_or("invalid shadow BVH child")? = node_index;
                }
            } else {
                let end = first.saturating_add(usize::try_from(node.count).unwrap_or(usize::MAX));
                leaf_by_slot
                    .get_mut(first..end)
                    .ok_or("invalid shadow BVH primitive range")?
                    .fill(node_index);
            }
        }
        let mut material_nodes = material_slots
            .iter()
            .filter_map(|&slot| leaf_by_slot.get(slot).copied())
            .collect::<Vec<_>>();
        material_nodes.sort_unstable();
        material_nodes.dedup();
        let material_leaves = material_nodes
            .into_iter()
            .map(|node| {
                scene
                    .ray_nodes
                    .get(node)
                    .copied()
                    .ok_or("missing material leaf")
            })
            .collect::<Result<_, _>>()?;
        Ok((
            Self {
                prim_slots,
                leaf_by_slot,
                parents,
                material_leaves,
            },
            verts,
        ))
    }

    fn needs_material_fallback(&self, ray: FiniteShadowRay) -> bool {
        if self.material_leaves.is_empty() {
            return false;
        }
        let inverse = ray.direction.map(safe_inverse);
        let parallel = ray.direction.map(|value| value == 0.0);
        self.material_leaves
            .iter()
            .any(|node| ray_slab_entry(node, ray.origin, inverse, ray.limit, parallel).is_some())
    }

    fn certifies(&self, scene: &TransportScene, ray: FiniteShadowRay, primitive: u32) -> bool {
        let Some(slot) = usize::try_from(primitive)
            .ok()
            .and_then(|id| self.prim_slots.get(id))
            .copied()
        else {
            return false;
        };
        let (Some(tri), Some(prepared)) = (
            scene.ray_triangles.get(slot),
            PreparedRay::new(ray.origin, ray.direction),
        ) else {
            return false;
        };
        let inverse = ray.direction.map(safe_inverse);
        if prepared
            .corners(tri.corners)
            .is_none_or(|t| t <= RAY_EPS_M || t >= ray.limit)
            || scene
                .nodes
                .get(usize::try_from(tri.canonical_leaf).unwrap_or(usize::MAX))
                .is_none_or(|leaf| slab_entry(leaf, ray.origin, inverse, ray.limit).is_none())
        {
            return false;
        }
        let mut node = self.leaf_by_slot.get(slot).copied().unwrap_or(usize::MAX);
        for _ in 0_u8..64 {
            if scene.ray_nodes.get(node).is_none_or(|n| {
                ray_slab_entry(n, ray.origin, inverse, ray.limit, prepared.parallel).is_none()
            }) {
                return false;
            }
            if node == 0 {
                return true;
            }
            node = self.parents.get(node).copied().unwrap_or(usize::MAX);
        }
        false
    }
}

pub(in super::super) struct HardwareQueries {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    rays: wgpu::Buffer,
    output: wgpu::Buffer,
    copy: wgpu::Buffer,
    count: wgpu::Buffer,
    failed: Arc<AtomicBool>,
    proof: ProofIndex,
}

fn ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1_000.0
}

pub(super) fn wait(device: &wgpu::Device, submission: wgpu::SubmissionIndex) -> Result<(), String> {
    let _status = device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(WAIT),
        })
        .map_err(|error| error.to_string())?;
    Ok(())
}

pub(super) fn storage(
    device: &wgpu::Device,
    size: u64,
    label: &'static str,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: false,
    })
}

type DeviceParts = (
    wgpu::Device,
    wgpu::Queue,
    wgpu::ComputePipeline,
    Arc<AtomicBool>,
);

pub(super) fn open_device(
    report: &mut RtxBakeReport,
) -> Result<(wgpu::Device, wgpu::Queue, Arc<AtomicBool>), String> {
    if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("setup") {
        return Err("injected RTX setup failure".into());
    }
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
        .into_iter()
        .find(|adapter| {
            let info = adapter.get_info();
            info.vendor == 0x10de
                && info.device_type == wgpu::DeviceType::DiscreteGpu
                && adapter
                    .features()
                    .contains(wgpu::Features::EXPERIMENTAL_RAY_QUERY)
        })
        .ok_or("no NVIDIA discrete Vulkan adapter with hardware ray queries")?;
    let info = adapter.get_info();
    report.adapter = Some(format!(
        "{} / {:?} / {:#06x}:{:#06x} / {} {} / EXPERIMENTAL_RAY_QUERY",
        info.name, info.backend, info.vendor, info.device, info.driver, info.driver_info
    ));
    let supported = adapter.limits();
    let mut limits =
        wgpu::Limits::default().using_minimum_supported_acceleration_structure_values();
    // A dense Full map can exceed the WebGPU defaults for its filter taps or
    // packed atlas. Still bound each allocation even on larger adapters.
    limits.max_buffer_size = supported.max_buffer_size.min(MAX_LIGHTING_BUFFER);
    limits.max_storage_buffer_binding_size = supported
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("Places offline RTX lightmap visibility"),
        required_features: wgpu::Features::EXPERIMENTAL_RAY_QUERY,
        required_limits: limits,
        // SAFETY: this opt-in path exclusively uses wgpu's validated ray query
        // and safe acceleration-structure APIs. No raw driver handles,
        // unchecked modules or user-provided shader code cross this boundary.
        experimental_features: unsafe { wgpu::ExperimentalFeatures::enabled() },
        ..Default::default()
    }))
    .map_err(|error| error.to_string())?;
    let failed = Arc::new(AtomicBool::new(false));
    let errors = failed.clone();
    let lost = failed.clone();
    device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
        errors.store(true, Ordering::Relaxed);
        crate::engine::logging::warn(format_args!("[bake-rtx] device error: {error}"));
    }));
    device.set_device_lost_callback(move |_reason, _message| {
        lost.store(true, Ordering::Relaxed);
    });
    Ok((device, queue, failed))
}

fn open(report: &mut RtxBakeReport) -> Result<DeviceParts, String> {
    let start = Instant::now();
    let (device, queue, failed) = open_device(report)?;
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::include_wgsl!("ray_query.wgsl"));
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("Places offline opaque hardware query"),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    if let Some(error) = pollster::block_on(validation.pop()) {
        return Err(error.to_string());
    }
    report.device_and_pipeline_ms = ms(start);
    if failed.load(Ordering::Relaxed) {
        return Err("Vulkan device failed during ray pipeline creation".into());
    }
    Ok((device, queue, pipeline, failed))
}

pub(super) fn build_as(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    vertices: &[[f32; 3]],
) -> Result<wgpu::Tlas, String> {
    let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("Places opaque triangle vertices"),
        contents: bytemuck::cast_slice(vertices),
        usage: wgpu::BufferUsages::BLAS_INPUT,
    });
    let size = wgpu::BlasTriangleGeometrySizeDescriptor {
        vertex_format: wgpu::VertexFormat::Float32x3,
        vertex_count: u32::try_from(vertices.len()).map_err(|error| error.to_string())?,
        index_format: None,
        index_count: None,
        flags: wgpu::AccelerationStructureGeometryFlags::OPAQUE,
    };
    let flags = wgpu::AccelerationStructureFlags::PREFER_FAST_TRACE;
    let update_mode = wgpu::AccelerationStructureUpdateMode::Build;
    let blas = device.create_blas(
        &wgpu::CreateBlasDescriptor {
            label: Some("Places opaque geometry BLAS"),
            flags,
            update_mode,
        },
        wgpu::BlasGeometrySizeDescriptors::Triangles {
            descriptors: vec![size.clone()],
        },
    );
    let mut tlas = device.create_tlas(&wgpu::CreateTlasDescriptor {
        label: Some("Places opaque geometry TLAS"),
        max_instances: 1,
        flags,
        update_mode,
    });
    let instance = tlas
        .get_mut_single(0)
        .ok_or("failed to allocate the single opaque TLAS instance")?;
    *instance = Some(wgpu::TlasInstance::new(&blas, IDENTITY, 0, 0xff));
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let build = wgpu::BlasBuildEntry {
        blas: &blas,
        geometry: wgpu::BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
            size: &size,
            vertex_buffer: &input,
            first_vertex: 0,
            vertex_stride: 12,
            index_buffer: None,
            first_index: None,
            transform_buffer: None,
            transform_buffer_offset: None,
        }]),
    };
    encoder.build_acceleration_structures(Some(&build), Some(&tlas));
    wait(device, queue.submit(Some(encoder.finish())))?;
    Ok(tlas)
}

impl HardwareQueries {
    pub(in super::super) fn needs_material_fallback(&self, ray: FiniteShadowRay) -> bool {
        self.proof.needs_material_fallback(ray)
    }

    pub(in super::super) fn new(
        scene: &TransportScene,
        report: &mut RtxBakeReport,
    ) -> Result<Self, String> {
        let plan = Instant::now();
        let (proof, vertices) = ProofIndex::build(scene)?;
        let pack_ms = ms(plan);
        report.triangles = proof.prim_slots.len();
        report.excluded_triangles = scene.ray_triangles.len().saturating_sub(report.triangles);
        let (device, queue, pipeline, failed) = open(report)?;
        let setup = Instant::now();
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let accel = build_as(&device, &queue, &vertices)?;
        let rays = storage(
            &device,
            u64::from(TILE_RAYS) * 32,
            "Places RTX visibility ray tile",
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        );
        let output = storage(
            &device,
            u64::from(TILE_RAYS) * 4,
            "Places RTX primitive-id tile",
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let copy = storage(
            &device,
            u64::from(TILE_RAYS) * 4,
            "Places RTX readback tile",
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let count = storage(
            &device,
            16,
            "Places RTX tile size uniform",
            wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        );
        let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Places RTX visibility resources"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: accel.as_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: rays.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: output.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: count.as_entire_binding(),
                },
            ],
        });
        if let Some(error) = pollster::block_on(validation.pop()) {
            return Err(error.to_string());
        }
        if failed.load(Ordering::Relaxed) {
            return Err("Vulkan device failed while building the opaque AS".into());
        }
        report.geometry_and_as_ms = pack_ms + ms(setup);
        Ok(Self {
            device,
            queue,
            pipeline,
            group,
            rays,
            output,
            copy,
            count,
            failed,
            proof,
        })
    }

    pub(in super::super) fn trace(
        &self,
        scene: &TransportScene,
        inputs: &[Option<FiniteShadowRay>],
        executor: &RuntimeWork,
        report: &mut RtxBakeReport,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<RayDecision>, String> {
        let mut result = Vec::with_capacity(inputs.len());
        for tile in inputs.chunks(usize::try_from(TILE_RAYS).unwrap_or(65_536)) {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err("RTX direct pass interrupted".into());
            }
            if self.failed.load(Ordering::Relaxed) {
                return Err("Vulkan ray query device is unavailable".into());
            }
            if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("dispatch") {
                return Err("injected RTX dispatch failure".into());
            }
            let candidates = self.dispatch(tile, report)?;
            let started = Instant::now();
            if candidates.len() != tile.len() {
                return Err("incomplete hardware primitive readback".into());
            }
            let mut hits = 0_usize;
            let mut misses = 0_usize;
            for (ray, &candidate) in tile.iter().zip(&candidates) {
                if candidate == MISS {
                    if ray.is_some() {
                        misses = misses.saturating_add(1);
                    }
                } else if ray.is_none()
                    || usize::try_from(candidate)
                        .map_or(true, |id| id >= self.proof.prim_slots.len())
                {
                    return Err("invalid primitive ID from hardware ray query".into());
                } else {
                    hits = hits.saturating_add(1);
                }
            }
            report.gpu_hits = report.gpu_hits.saturating_add(hits);
            report.gpu_misses = report.gpu_misses.saturating_add(misses);
            report.gpu_traced_rays = report
                .gpu_traced_rays
                .saturating_add(hits.saturating_add(misses));
            report.query_rays = report.query_rays.saturating_add(tile.len());
            report.batches = report.batches.saturating_add(1);
            if report.unchecked {
                result.extend(tile.iter().zip(candidates).map(|(ray, candidate)| {
                    if ray.is_none() {
                        RayDecision::Cpu
                    } else if candidate == MISS {
                        RayDecision::Visible
                    } else {
                        RayDecision::Blocked
                    }
                }));
                report.accepted_gpu_hits = report.accepted_gpu_hits.saturating_add(hits);
                report.accepted_gpu_misses = report.accepted_gpu_misses.saturating_add(misses);
                continue;
            }
            let certify = |(ray, candidate): (&Option<FiniteShadowRay>, u32)| match ray {
                Some(_) if candidate == MISS => RayDecision::CheckMissOnCpu,
                Some(segment) if self.proof.certifies(scene, *segment, candidate) => {
                    RayDecision::Blocked
                }
                Some(_) | None => RayDecision::Cpu,
            };
            // Ordered indexed collection preserves the original GPU slot order.
            // Reuse the pass's bounded CPU pool rather than starting new workers.
            let certified: Vec<_> = if tile.len() >= 256
                && let Some(pool) = executor.pool()
            {
                pool.install(|| {
                    tile.par_iter()
                        .zip(candidates.par_iter().copied())
                        .map(certify)
                        .collect()
                })
            } else {
                tile.iter().zip(candidates).map(certify).collect()
            };
            let admitted = certified
                .iter()
                .filter(|decision| matches!(decision, RayDecision::Blocked))
                .count();
            report.certified_blockers = report.certified_blockers.saturating_add(admitted);
            report.accepted_gpu_hits = report.accepted_gpu_hits.saturating_add(admitted);
            report.cpu_certificate_rays = report.cpu_certificate_rays.saturating_add(hits);
            report.duplicate_cpu_rays = report.duplicate_cpu_rays.saturating_add(hits);
            result.extend(certified);
            report.exact_resolve_ms += ms(started);
        }
        Ok(result)
    }

    fn dispatch(
        &self,
        rays: &[Option<FiniteShadowRay>],
        report: &mut RtxBakeReport,
    ) -> Result<Vec<u32>, String> {
        let upload = Instant::now();
        let length = u32::try_from(rays.len()).map_err(|error| error.to_string())?;
        let packed = rays
            .iter()
            .map(|ray| {
                ray.map_or(
                    PackedRay {
                        origin: [0.0; 4],
                        direction_limit: [0.0; 4],
                    },
                    PackedRay::from,
                )
            })
            .collect::<Vec<_>>();
        self.queue
            .write_buffer(&self.rays, 0, bytemuck::cast_slice(&packed));
        self.queue
            .write_buffer(&self.count, 0, bytemuck::cast_slice(&[length, 0, 0, 0]));
        report.ray_upload_ms += ms(upload);
        let dispatch_started = Instant::now();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(length.div_ceil(64), 1, 1);
        }
        let size = u64::from(length) * 4;
        encoder.copy_buffer_to_buffer(&self.output, 0, &self.copy, 0, size);
        let submission = self.queue.submit(Some(encoder.finish()));
        let slice = self.copy.slice(..size);
        let (sent, received) = mpsc::sync_channel(1);
        slice.map_async(wgpu::MapMode::Read, move |mapped| {
            let _ignored = sent.send(mapped);
        });
        wait(&self.device, submission)?;
        received
            .try_recv()
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())?;
        report.submit_and_wait_ms += ms(dispatch_started);
        if self.failed.load(Ordering::Relaxed) {
            self.copy.unmap();
            return Err("Vulkan ray query dispatch failed".into());
        }
        let readback_started = Instant::now();
        let view = slice
            .get_mapped_range()
            .map_err(|error| error.to_string())?;
        let ids = bytemuck::try_cast_slice::<u8, u32>(&view)
            .map(<[u32]>::to_vec)
            .map_err(|error| error.to_string());
        drop(view);
        self.copy.unmap();
        report.readback_ms += ms(readback_started);
        ids
    }
}

#[cfg(test)]
#[path = "../../../tests/rtx_bake_certificate.rs"]
mod tests;
