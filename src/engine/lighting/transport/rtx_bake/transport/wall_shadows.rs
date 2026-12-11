//! Submit exact chart/emitter prefixes against one resident hardware scene.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::engine::lighting::lightmap::{Chart, LightmapConfig, LightmapPatch, wall_detail};
use crate::engine::lighting::transport::TransportEmitter;
use wall_detail::{Prefix, Selection, VisibilityWindow, WINDOW_CANDIDATES, WINDOW_ORIGINS};

use super::{
    AtomicBool, Parameters, RtxBakeReport, SceneData, TransportScene, Usage, buffer_binding, bytes,
    device, download, index, materials::MaterialGeometry, upload, vector,
};

const SHADER: &str = concat!(
    include_str!("../full_transport.wgsl"),
    "\n",
    include_str!("wall_shadows.wgsl"),
);

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuCandidate {
    endpoint: [f32; 4],
    rows: [u32; 4],
}

pub(in super::super) struct Input<'a> {
    pub scene: Option<&'a TransportScene>,
    pub emitters: &'a [TransportEmitter],
    pub charts: &'a [(LightmapPatch, Chart)],
    pub config: LightmapConfig,
}

pub(in super::super) struct Output {
    pub selection: Selection,
    pub dispatches: usize,
    pub traversals: u64,
}

pub(in super::super) fn solve(
    input: &Input<'_>,
    report: &mut RtxBakeReport,
) -> Result<Output, String> {
    let mut resident = None;
    let mut dispatches = 0_usize;
    let mut traversals = 0_u64;
    let selection = wall_detail::select(input.emitters, input.charts, input.config, |window| {
        crate::engine::progress::check_cancelled()?;
        let gpu = match &mut resident {
            Some(gpu) => gpu,
            empty @ None => {
                let scene = input
                    .scene
                    .ok_or("active wall shadows have no admitted geometry")?;
                crate::engine::progress::stage("testing wall-shadow chart density on GPU");
                empty.insert(WallGpu::new(scene, report)?)
            }
        };
        let (prefix, queries) = gpu.run(window)?;
        dispatches = dispatches.saturating_add(1);
        traversals = traversals.saturating_add(u64::from(queries));
        Ok::<_, String>(prefix)
    })?;
    crate::engine::progress::check_cancelled()?;
    Ok(Output {
        selection,
        dispatches,
        traversals,
    })
}

struct WallGpu {
    gpu: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    candidates: wgpu::Buffer,
    origins: wgpu::Buffer,
    window: wgpu::Buffer,
    receipt: wgpu::Buffer,
    failed: Arc<AtomicBool>,
}

impl WallGpu {
    fn new(scene: &TransportScene, report: &mut RtxBakeReport) -> Result<Self, String> {
        let geometry = MaterialGeometry::new(scene, report)?;
        let mut packed = SceneData::default();
        let materials = geometry.pack(&mut packed)?;
        let (gpu, queue, failed) = device::open_device(report)?;
        let candidate_bytes = bytes::<GpuCandidate>(WINDOW_CANDIDATES);
        let origin_bytes = bytes::<[f32; 4]>(WINDOW_ORIGINS);
        let receipt_bytes = bytes::<[u32; 8]>(1);
        device::check_storage(
            &gpu,
            "wall detail",
            &[
                ("wall geometry", bytes::<[f32; 4]>(packed.0.len())),
                ("wall candidate window", candidate_bytes),
                ("wall receiver positions", origin_bytes),
            ],
            receipt_bytes.saturating_mul(2),
        )?;
        let acceleration = super::resident_scene_acceleration(&gpu, geometry.resident_key, || {
            device::build_as_geometry(&gpu, &queue, &geometry.vertices, geometry.opaque_vertices)
        })?;
        let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = wall_pipeline(&gpu);
        let scene_data = upload(
            &gpu,
            "Wall-shadow material scene",
            &packed.0,
            Usage::STORAGE,
        );
        let params = upload(
            &gpu,
            "Wall-shadow material ranges",
            &[Parameters {
                materials,
                ..Parameters::default()
            }],
            Usage::UNIFORM,
        );
        let candidates = device::storage(
            &gpu,
            candidate_bytes,
            "Wall-shadow candidates",
            Usage::STORAGE | Usage::COPY_DST,
        );
        let origins = device::storage(
            &gpu,
            origin_bytes,
            "Wall-shadow origins",
            Usage::STORAGE | Usage::COPY_DST,
        );
        let window = device::storage(
            &gpu,
            bytes::<[u32; 4]>(1),
            "Wall-shadow window",
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let receipt = device::storage(
            &gpu,
            receipt_bytes,
            "Wall-shadow receipt",
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let group = gpu.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Wall-shadow bindings"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: acceleration.as_binding(),
                },
                buffer_binding(2, &scene_data),
                buffer_binding(5, &params),
                buffer_binding(14, &candidates),
                buffer_binding(15, &origins),
                buffer_binding(16, &receipt),
                buffer_binding(17, &window),
            ],
        });
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok(Self {
            gpu,
            queue,
            pipeline,
            group,
            candidates,
            origins,
            window,
            receipt,
            failed,
        })
    }

    fn run(&self, work: &VisibilityWindow) -> Result<(Prefix, u32), String> {
        let candidates = work
            .candidates
            .iter()
            .map(|candidate| {
                Ok(GpuCandidate {
                    endpoint: vector(candidate.endpoint, 0.0),
                    rows: [index(candidate.first)?, index(candidate.rows)?, 0, 0],
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let origins = work
            .origins
            .iter()
            .map(|&position| vector(position, 0.0))
            .collect::<Vec<_>>();
        let settings = [
            0,
            index(candidates.len())?,
            index(work.candidate_budget)?,
            index(work.ray_budget)?,
        ];
        let memory = self.gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        self.queue
            .write_buffer(&self.candidates, 0, bytemuck::cast_slice(&candidates));
        self.queue
            .write_buffer(&self.origins, 0, bytemuck::cast_slice(&origins));
        self.queue
            .write_buffer(&self.window, 0, bytemuck::bytes_of(&settings));
        self.queue
            .write_buffer(&self.receipt, 0, bytemuck::bytes_of(&[u32::MAX; 8]));
        let mut encoder = self
            .gpu
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        let submission = self.queue.submit([encoder.finish()]);
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        let _submission = submission.ok_or("GPU wall shadow visibility submission failed")?;
        let raw = download::<[u32; 8]>(&self.gpu, &self.queue, &self.receipt, self.receipt.size())?;
        if self.failed.load(Ordering::Relaxed) {
            return Err("device failed during chart wall-shadow selection".into());
        }
        let [row] = raw.as_slice() else {
            return Err("incomplete GPU wall-shadow receipt".into());
        };
        decode(*row, work)
    }
}

fn wall_pipeline(gpu: &wgpu::Device) -> wgpu::ComputePipeline {
    let shader = gpu.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("Places wall-shadow visibility"),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(SHADER)),
    });
    gpu.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("Places wall-shadow visibility"),
        layout: None,
        module: &shader,
        entry_point: Some("wall_shadow_prefix"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    })
}

/// Validate prefix coverage and protocol fields. The visibility span and
/// winning lighting decision come from the GPU.
fn decode(row: [u32; 8], work: &VisibilityWindow) -> Result<(Prefix, u32), String> {
    let [
        candidate_count,
        ray_count,
        winner,
        fault,
        low,
        high,
        traversals,
        reserved,
    ] = row;
    if fault != 0 || reserved != 0 {
        return Err(format!("GPU wall-shadow window reported fault {fault}"));
    }
    let candidates = usize::try_from(candidate_count).map_err(|error| error.to_string())?;
    let rays = usize::try_from(ray_count).map_err(|error| error.to_string())?;
    let cap = work.candidates.len().min(work.candidate_budget);
    let Some(last) = work.candidates.get(candidates.saturating_sub(1)) else {
        return Err("GPU wall-shadow candidate prefix exceeds the window".into());
    };
    let previous = last.first;
    let complete = previous.saturating_add(last.rows);
    let crosses = winner != u32::MAX;
    let matches_prefix = if crosses {
        winner == index(candidates.saturating_sub(1))? && rays >= previous.saturating_add(2)
    } else {
        rays == complete.min(work.ray_budget) && (candidates == cap || rays == work.ray_budget)
    };
    let minimum = f32::from_bits(low);
    let maximum = f32::from_bits(high);
    if candidates == 0
        || candidates > cap
        || rays == 0
        || rays > work.ray_budget
        || rays > complete
        || previous >= work.ray_budget
        || !matches_prefix
        || !(0.0..=1.0).contains(&minimum)
        || !(minimum..=1.0).contains(&maximum)
    {
        return Err("invalid GPU wall-shadow prefix receipt".into());
    }
    Ok((
        Prefix {
            candidates,
            rays,
            crosses,
        },
        traversals,
    ))
}
