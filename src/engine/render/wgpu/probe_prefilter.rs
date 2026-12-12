//! Prefilter the resident HDR cubes, then map one packed buffer per quality.

use super::super::PrefilteredProbes;
use super::readback::poll_offline_capture;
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
const COVERAGE_BYTES: u64 = 8;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, bytemuck::Pod, bytemuck::Zeroable)]
struct Coverage {
    written: u32,
    filtered: u32,
}

fn plan(probes: &[ProbeCube]) -> Result<(u32, Vec<Vec<Mip>>, Coverage), String> {
    let edge = probes
        .first()
        .ok_or("no reflection probes to prefilter")?
        .face_size;
    let levels = ProbeFaceReadback::packaged_mip_levels(edge);
    let mut expected = Coverage::default();
    let mut chains = Vec::with_capacity(probes.len());
    for probe in probes {
        if probe.face_size != edge {
            return Err("reflection probes have mixed dimensions".into());
        }
        let mut mips = Vec::new();
        for level in 0..levels {
            let mip_edge = edge.checked_shr(level).unwrap_or(0);
            mips.push(Mip {
                offset: expected.written,
                edge: mip_edge,
                level,
                levels,
            });
            let texels = mip_edge.saturating_mul(mip_edge).saturating_mul(6);
            expected.written = expected
                .written
                .checked_add(texels)
                .ok_or("reflection mip offset overflow")?;
            if level > 0 {
                expected.filtered = expected.filtered.saturating_add(texels);
            }
        }
        chains.push(mips);
    }
    Ok((edge, chains, expected))
}

pub(super) fn prefilter(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    probes: &[ProbeCube],
    cached: &std::sync::OnceLock<wgpu::ComputePipeline>,
) -> Result<PrefilteredProbes, String> {
    if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("prefilter") {
        return Err("injected RTX reflection prefilter failure".into());
    }
    let (face_edge, plan, expected) = plan(probes)?;
    let size = u64::from(expected.written).saturating_mul(8);
    let readback_size = size.saturating_add(COVERAGE_BYTES);
    if expected.filtered == 0 {
        return Err("reflection mip chain has no roughness levels to filter".into());
    }
    let limits = device.limits();
    if size > limits.max_storage_buffer_binding_size || readback_size > limits.max_buffer_size {
        return Err(format!(
            "reflection prefilter needs {size} B of storage and {readback_size} B of readback; device limits are {} B binding and {} B buffer",
            limits.max_storage_buffer_binding_size, limits.max_buffer_size
        ));
    }
    let mut timer = crate::engine::perf::loading::StageTimer::new("compiler-probe-prefilter");
    let pipeline = if let Some(existing) = cached.get() {
        timer.step("pipeline-reuse");
        existing
    } else {
        let created = pipeline(device)?;
        timer.step("pipeline-create");
        cached.get_or_init(|| created)
    };
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let execution = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let storage = |buffer_size, usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(LABEL),
            size: buffer_size,
            usage,
            mapped_at_creation: false,
        })
    };
    let output_usage = wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC;
    let output = storage(size, output_usage);
    let coverage = storage(COVERAGE_BYTES, output_usage);
    let staging = storage(
        readback_size,
        wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
    );
    let mut encoder =
        device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
    encode(
        device,
        &mut encoder,
        pipeline,
        &output,
        &coverage,
        probes,
        &plan,
    );
    timer.step("encode-prefilter");
    let trace_capture = std::env::var_os("PLACES_LOAD_TRACE").is_some();
    let submissions = (|| -> Result<(), String> {
        if trace_capture {
            let _submission = queue
                .submit([encoder.finish()])
                .ok_or("HDR probe filtering submission failed")?;
            wait_for_prefilter(device)
                .map_err(|error| format!("cannot wait for HDR probe filtering: {error}"))?;
            timer.step("gpu-prefilter");
            encoder = device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(LABEL) });
        }
        encoder.copy_buffer_to_buffer(&output, 0, &staging, 0, size);
        encoder.copy_buffer_to_buffer(&coverage, 0, &staging, size, COVERAGE_BYTES);
        let _submission = queue
            .submit([encoder.finish()])
            .ok_or("HDR probe readback submission failed")?;
        Ok(())
    })();
    let validation_error = pollster::block_on(validation.pop());
    let execution_error = pollster::block_on(execution.pop());
    let memory_error = pollster::block_on(memory.pop());
    if let Some(error) = validation_error.or(execution_error).or(memory_error) {
        return Err(error.to_string());
    }
    submissions?;
    let (chains, completed) = readback(device, &staging, size, &plan, expected)?;
    timer.step("batched-readback");
    Ok(PrefilteredProbes {
        face_edge,
        chains,
        written_texels: completed.written,
        filtered_texels: completed.filtered,
    })
}

fn wait_for_prefilter(device: &wgpu::Device) -> Result<(), String> {
    poll_offline_capture(
        device,
        wgpu::wgt::PollType::Wait {
            submission_index: None,
            timeout: Some(std::time::Duration::from_secs(30)),
        },
    )
}

fn readback(
    device: &wgpu::Device,
    staging: &wgpu::Buffer,
    size: u64,
    plan: &[Vec<Mip>],
    expected: Coverage,
) -> Result<(Vec<Vec<ProbeMip>>, Coverage), String> {
    let slice = staging.slice(..);
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _delivery = send.send(result);
    });
    wait_for_prefilter(device)
        .map_err(|error| format!("cannot wait for HDR probe prefilter: {error}"))?;
    receive
        .try_recv()
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?;
    let mapped = slice
        .get_mapped_range()
        .map_err(|error| error.to_string())?;
    let result = decode_readback(&mapped, size, plan, expected);
    drop(mapped);
    staging.unmap();
    result
}

fn decode_readback(
    bytes: &[u8],
    size: u64,
    plan: &[Vec<Mip>],
    expected: Coverage,
) -> Result<(Vec<Vec<ProbeMip>>, Coverage), String> {
    let split = usize::try_from(size).map_err(|error| error.to_string())?;
    let (pixels, counts) = bytes
        .split_at_checked(split)
        .ok_or("missing GPU probe pixels")?;
    let completed = bytemuck::try_pod_read_unaligned::<Coverage>(counts)
        .map_err(|error| format!("invalid GPU probe coverage: {error}"))?;
    if completed != expected {
        return Err(format!(
            "GPU probe coverage {completed:?}, expected {expected:?}"
        ));
    }
    Ok((decode(pixels, plan)?, completed))
}

fn pipeline(device: &wgpu::Device) -> Result<wgpu::ComputePipeline, String> {
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let driver = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::include_wgsl!("probe_prefilter.wgsl"));
    let result = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(LABEL),
        layout: None,
        module: &shader,
        entry_point: Some("main"),
        compilation_options: wgpu::PipelineCompilationOptions::default(),
        cache: None,
    });
    let validation_error = pollster::block_on(validation.pop());
    let driver_error = pollster::block_on(driver.pop());
    let memory_error = pollster::block_on(memory.pop());
    if let Some(error) = validation_error.or(driver_error).or(memory_error) {
        return Err(error.to_string());
    }
    Ok(result)
}

fn encode(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::ComputePipeline,
    output: &wgpu::Buffer,
    coverage: &wgpu::Buffer,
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
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: coverage.as_entire_binding(),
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
