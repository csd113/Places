//! Prefilter the resident HDR cubes, then map one packed buffer per quality.

use super::super::PrefilteredProbes;
use super::reflections::{ProbeCube, ProbeFaceReadback};
use wgpu::util::{BufferInitDescriptor, DeviceExt};

type ProbeMip = [Vec<u8>; 6];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Mip {
    offset: u32,
    edge: u32,
    level: u32,
    levels: u32,
}

const LABEL: &str = "Places offline HDR probe prefilter";

fn plan(probes: &[ProbeCube]) -> Result<(u32, Vec<Vec<Mip>>, u64), String> {
    let edge = probes
        .first()
        .ok_or("no reflection probes to prefilter")?
        .face_size;
    let levels = ProbeFaceReadback::packaged_mip_levels(edge);
    let mut offset = 0_u32;
    let mut chains = Vec::with_capacity(probes.len());
    for probe in probes {
        if probe.face_size != edge {
            return Err("reflection probes have mixed dimensions".into());
        }
        let mut mips = Vec::new();
        for level in 0..levels {
            let mip_edge = edge.checked_shr(level).unwrap_or(0);
            mips.push(Mip {
                offset,
                edge: mip_edge,
                level,
                levels,
            });
            offset = offset
                .checked_add(mip_edge.saturating_mul(mip_edge).saturating_mul(6))
                .ok_or("reflection mip offset overflow")?;
        }
        chains.push(mips);
    }
    Ok((edge, chains, u64::from(offset).saturating_mul(8)))
}

pub(super) fn prefilter(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    probes: &[ProbeCube],
) -> Result<PrefilteredProbes, String> {
    if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("prefilter") {
        return Err("injected RTX reflection prefilter failure".into());
    }
    let (face_edge, plan, size) = plan(probes)?;
    if size == 0
        || size > device.limits().max_storage_buffer_binding_size
        || size > device.limits().max_buffer_size
    {
        return Err("reflection mip chain exceeds the GPU prefilter buffer limit".into());
    }
    let mut timer = crate::engine::perf::loading::StageTimer::new("compiler-probe-prefilter");
    let pipeline_memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let driver = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let pipeline_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::include_wgsl!("probe_prefilter.wgsl"));
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(LABEL),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    let pipeline_error = pollster::block_on(pipeline_scope.pop());
    let driver_error = pollster::block_on(driver.pop());
    let pipeline_memory_error = pollster::block_on(pipeline_memory.pop());
    if let Some(error) = pipeline_error.or(driver_error).or(pipeline_memory_error) {
        return Err(error.to_string());
    }
    timer.step("pipeline");
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let execution = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let storage = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size,
            usage,
            mapped_at_creation: false,
        })
    };
    let output = storage(wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
    let staging = storage(wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ);
    let mut encoder =
        device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
    encode(device, &mut encoder, &pipeline, &output, probes, &plan);
    timer.step("encode-prefilter");
    let trace_capture = std::env::var_os("PLACES_LOAD_TRACE").is_some();
    let compute_result = if trace_capture {
        let submission = queue.submit([encoder.finish()]);
        let result = device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(30)),
        });
        timer.step("gpu-prefilter");
        encoder =
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
        Some(result)
    } else {
        None
    };
    encoder.copy_buffer_to_buffer(&output, 0, &staging, 0, size);
    let submission = queue.submit([encoder.finish()]);
    let validation_error = pollster::block_on(validation.pop());
    let execution_error = pollster::block_on(execution.pop());
    let memory_error = pollster::block_on(memory.pop());
    if let Some(error) = validation_error.or(execution_error).or(memory_error) {
        return Err(error.to_string());
    }
    if let Some(Err(error)) = compute_result {
        return Err(format!("cannot wait for HDR probe filtering: {error}"));
    }
    let slice = staging.slice(..);
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _delivery = send.send(result);
    });
    let _status = device
        .poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(std::time::Duration::from_secs(30)),
        })
        .map_err(|error| format!("cannot wait for HDR probe prefilter: {error}"))?;
    receive
        .try_recv()
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    let mapped = slice
        .get_mapped_range()
        .map_err(|error| error.to_string())?;
    let chains = decode(&mapped, &plan)?;
    drop(mapped);
    staging.unmap();
    timer.step("batched-readback");
    Ok(PrefilteredProbes { face_edge, chains })
}

fn encode(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    output: &wgpu::Buffer,
    probes: &[ProbeCube],
    plan: &[Vec<Mip>],
) {
    let layout = pipeline.get_bind_group_layout(0);
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(pipeline);
        for (probe, mips) in probes.iter().zip(plan) {
            let view = probe.texture().create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                mip_level_count: Some(1),
                array_layer_count: Some(6),
                ..Default::default()
            });
            for mip in mips {
                let params = device.create_buffer_init(&BufferInitDescriptor {
                    label: Some(LABEL),
                    contents: bytemuck::bytes_of(mip),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(LABEL),
                    layout: &layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: output.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: params.as_entire_binding(),
                        },
                    ],
                });
                pass.set_bind_group(0, &group, &[]);
                pass.dispatch_workgroups(mip.edge.div_ceil(8), mip.edge.div_ceil(8), 6);
            }
        }
    }
}

fn decode(bytes: &[u8], plan: &[Vec<Mip>]) -> Result<Vec<Vec<ProbeMip>>, String> {
    plan.iter()
        .map(|mips| {
            mips.iter()
                .map(|mip| {
                    let from = usize::try_from(mip.offset)
                        .unwrap_or(usize::MAX)
                        .saturating_mul(8);
                    let stride = usize::try_from(mip.edge)
                        .unwrap_or(usize::MAX)
                        .pow(2)
                        .saturating_mul(8);
                    let mut faces = Vec::with_capacity(6);
                    for face in 0_usize..6 {
                        let start = from.saturating_add(face.saturating_mul(stride));
                        let image = bytes
                            .get(start..start.saturating_add(stride))
                            .ok_or("truncated GPU probe mip")?;
                        faces.push(image.to_vec());
                    }
                    faces
                        .try_into()
                        .map_err(|_faces| "incomplete GPU probe cube".into())
                })
                .collect()
        })
        .collect()
}
