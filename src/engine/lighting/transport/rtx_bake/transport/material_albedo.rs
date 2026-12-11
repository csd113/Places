//! Evaluate compiler albedo with one resident pipeline and one encoded image at a time.

use crate::engine::lighting::transport::TransportTriangle;
use crate::engine::lighting::transport_surfaces::albedo::{AlbedoJobs, AlbedoSource};
use crate::engine::materials::RawImage;
use crate::engine::progress;

use super::super::MaterialAlbedoReport;
use super::{
    Arc, AtomicBool, Instant, Ordering, Pod, RtxBakeReport, Usage, Zeroable, buffer_binding, bytes,
    device, elapsed_ms, index, map_copies, vector,
};

const ALBEDO_TILE: usize = 4096;
const GPU_LANES: u32 = 64;
const COUNTER_SIZE: usize = 6;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Row {
    tint: [f32; 4],
    first: [f32; 4],
    second: [f32; 4],
    third: [f32; 4],
    uv_y: [f32; 4],
    destination: [u32; 4],
}

impl Row {
    fn new(source: &AlbedoSource, identity: u32) -> Self {
        match source {
            AlbedoSource::Architecture(tint) => Self {
                tint: vector(*tint, 0.0),
                destination: [0, identity, 0, 0],
                ..Self::zeroed()
            },
            AlbedoSource::Prop {
                colors: [a, b, c],
                uv: [[ua, va], [ub, vb], [uc, vc]],
            } => Self {
                tint: [1.0, 1.0, 1.0, 0.0],
                first: vector(*a, *ua),
                second: vector(*b, *ub),
                third: vector(*c, *uc),
                uv_y: [*va, *vb, *vc, 0.0],
                destination: [1, identity, 0, 0],
            },
        }
    }
}

pub(in super::super) fn solve(
    jobs: &AlbedoJobs,
    triangles: &mut [TransportTriangle],
    destinations: usize,
    report: &mut RtxBakeReport,
) -> Result<MaterialAlbedoReport, String> {
    let started = Instant::now();
    progress::check_cancelled()?;
    progress::stage("preparing surface albedo on GPU");
    let gpu = AlbedoGpu::new(report)?;
    let mut stage = MaterialAlbedoReport {
        destinations,
        ..MaterialAlbedoReport::default()
    };
    let mut identity = 0_u32;
    let mut input = Vec::with_capacity(ALBEDO_TILE);
    for group in &jobs.groups {
        progress::check_cancelled()?;
        let extent = gpu.upload_image(group.image.as_deref())?;
        stage.image_groups = stage.image_groups.saturating_add(1);
        for chunk in group.jobs.chunks(ALBEDO_TILE) {
            input.clear();
            for job in chunk {
                input.push(Row::new(&job.source, identity));
                identity = identity.saturating_add(1);
            }
            let (colors, counts) = gpu.run(&input, extent)?;
            for (job, color) in chunk.iter().zip(colors) {
                job.install(triangles, color)?;
            }
            stage.batches = stage.batches.saturating_add(1);
            stage.gpu_material_rows = stage
                .gpu_material_rows
                .saturating_add(u64::from(counts.materials));
            stage.gpu_prop_rows = stage.gpu_prop_rows.saturating_add(u64::from(counts.props));
            stage.gpu_mean_samples = stage
                .gpu_mean_samples
                .saturating_add(u64::from(counts.admitted));
            stage.gpu_prop_reads = stage
                .gpu_prop_reads
                .saturating_add(u64::from(counts.sampled));
        }
    }
    if identity == 0
        || stage.gpu_material_rows.saturating_add(stage.gpu_prop_rows) != u64::from(identity)
    {
        return Err("incomplete GPU material albedo stage".into());
    }
    stage.applied = true;
    stage.milliseconds = elapsed_ms(started);
    crate::engine::logging::info(format_args!(
        "[bake-material-albedo] material_rows={} prop_rows={} mean_samples={} prop_reads={} destinations={} image_groups={} batches={}",
        stage.gpu_material_rows,
        stage.gpu_prop_rows,
        stage.gpu_mean_samples,
        stage.gpu_prop_reads,
        stage.destinations,
        stage.image_groups,
        stage.batches,
    ));
    Ok(stage)
}

struct AlbedoGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    images: wgpu::Buffer,
    rows: wgpu::Buffer,
    output: wgpu::Buffer,
    params: wgpu::Buffer,
    coverage: wgpu::Buffer,
    failed: Arc<AtomicBool>,
}

/// Established compiler albedo sheet edge. Display quality and Ultra source
/// dimensions do not change the bake's sampling resolution.
const BAKE_ALBEDO_EDGE: u32 = 1_024;

impl AlbedoGpu {
    fn new(report: &mut RtxBakeReport) -> Result<Self, String> {
        let (gpu, queue, failed) = device::open_device(report)?;
        let row_size = bytes::<Row>(ALBEDO_TILE);
        let image_bytes = u64::from(BAKE_ALBEDO_EDGE).pow(2).saturating_mul(4);
        let output_size = bytes::<[f32; 4]>(ALBEDO_TILE);
        let counter_bytes = bytes::<u32>(COUNTER_SIZE);
        device::check_storage(
            &gpu,
            "material albedo",
            &[
                ("encoded image", image_bytes),
                ("albedo rows", row_size),
                ("albedo output", output_size),
                ("albedo coverage", counter_bytes),
            ],
            output_size.saturating_add(counter_bytes),
        )?;
        let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let execution = gpu.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let source = gpu.create_shader_module(wgpu::include_wgsl!("material_albedo.wgsl"));
        let pipeline = gpu.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("Places compiler material albedo"),
            layout: None,
            module: &source,
            entry_point: Some("material_albedo"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });
        let upload = Usage::STORAGE | Usage::COPY_DST;
        let download = Usage::STORAGE | Usage::COPY_SRC;
        let images = device::storage(&gpu, image_bytes, "Encoded albedo image", upload);
        let rows = device::storage(&gpu, row_size, "Material albedo rows", upload);
        let output = device::storage(&gpu, output_size, "Computed material albedo", download);
        let params = device::storage(
            &gpu,
            bytes::<[u32; 4]>(1),
            "Material albedo range",
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let coverage = device::storage(
            &gpu,
            counter_bytes,
            "Material albedo coverage",
            download | Usage::COPY_DST,
        );
        let group = gpu.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Material albedo bindings"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                buffer_binding(0, &images),
                buffer_binding(1, &rows),
                buffer_binding(2, &output),
                buffer_binding(3, &params),
                buffer_binding(4, &coverage),
            ],
        });
        let validation_error = pollster::block_on(validation.pop());
        let execution_error = pollster::block_on(execution.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(execution_error).or(memory_error) {
            return Err(error.to_string());
        }
        Ok(Self {
            device: gpu,
            queue,
            pipeline,
            group,
            images,
            rows,
            output,
            params,
            coverage,
            failed,
        })
    }

    fn upload_image(&self, image: Option<&RawImage>) -> Result<[u32; 2], String> {
        let Some(source_image) = image.filter(|entry| entry.width > 0 && entry.height > 0) else {
            return Ok([0, 0]);
        };
        // The bake samples at its established 1024px material sheet contract.
        // Ultra display sources may be larger; downscale only this GPU albedo
        // input so bake quality and buffer sizes stay unchanged.
        let fitted = source_image.downscaled_to(BAKE_ALBEDO_EDGE);
        let fitted_image = fitted.as_ref().unwrap_or(source_image);
        let [width, height] = [fitted_image.width, fitted_image.height];
        let size = u64::from(width)
            .saturating_mul(u64::from(height))
            .saturating_mul(4);
        if width > BAKE_ALBEDO_EDGE
            || height > BAKE_ALBEDO_EDGE
            || u64::try_from(fitted_image.rgba.len()) != Ok(size)
            || size > self.images.size()
        {
            return Err("material albedo source exceeds the RGBA8 sheet contract".into());
        }
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.queue.write_buffer(&self.images, 0, &fitted_image.rgba);
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok([width, height])
    }

    fn run(&self, rows: &[Row], extent: [u32; 2]) -> Result<(Vec<[f32; 3]>, Counters), String> {
        progress::check_cancelled()?;
        let count = index(rows.len())?;
        let group_count = count.div_ceil(GPU_LANES);
        if count == 0
            || bytes::<Row>(rows.len()) > self.rows.size()
            || group_count > self.device.limits().max_compute_workgroups_per_dimension
        {
            return Err("material albedo range exceeds device capacity".into());
        }
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.queue
            .write_buffer(&self.rows, 0, bytemuck::cast_slice(rows));
        let [width, height] = extent;
        self.queue.write_buffer(
            &self.params,
            0,
            bytemuck::bytes_of(&[width, height, 0, count]),
        );
        self.queue.write_buffer(
            &self.coverage,
            0,
            bytemuck::bytes_of(&[0_u32; COUNTER_SIZE]),
        );
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.group, &[]);
            pass.dispatch_workgroups(group_count, 1, 1);
        }
        let submission = self.queue.submit([encoder.finish()]);
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        let _submission = submission.ok_or("GPU material albedo sampling submission failed")?;
        let data_bytes = bytes::<[f32; 4]>(rows.len());
        let output = map_copies(
            &self.device,
            &self.queue,
            &[
                (&self.output, data_bytes),
                (&self.coverage, self.coverage.size()),
            ],
            |mapped| decode(mapped, data_bytes, rows, width.saturating_mul(height)),
        )?;
        if self.failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during material albedo preparation".into());
        }
        Ok(output)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct Counters {
    written: u32,
    materials: u32,
    props: u32,
    admitted: u32,
    sampled: u32,
    errors: u32,
}

fn decode(
    mapped: &[u8],
    data_bytes: u64,
    rows: &[Row],
    texels: u32,
) -> Result<(Vec<[f32; 3]>, Counters), String> {
    let split = usize::try_from(data_bytes).map_err(|error| error.to_string())?;
    let (packed, coverage) = mapped
        .split_at_checked(split)
        .ok_or("truncated GPU material albedo readback")?;
    let counters = bytemuck::try_pod_read_unaligned::<Counters>(coverage)
        .map_err(|error| error.to_string())?;
    let values =
        bytemuck::try_cast_slice::<u8, [f32; 4]>(packed).map_err(|error| error.to_string())?;
    let count = index(rows.len())?;
    let materials = index(
        rows.iter()
            .filter(|row| row.destination[0] == 0_u32)
            .count(),
    )?;
    let props = count.saturating_sub(materials);
    let max_admitted = texels
        .div_ceil((texels / 1024).max(1))
        .saturating_mul(materials);
    let expected_reads = if texels > 0 { props } else { 0 };
    if values.len() != rows.len()
        || counters.written != count
        || counters.errors != 0
        || counters.materials != materials
        || counters.props != props
        || counters.admitted > max_admitted
        || counters.sampled != expected_reads
    {
        return Err(format!(
            "GPU material albedo coverage did not match the input: {counters:?}"
        ));
    }
    let mut colors = Vec::with_capacity(rows.len());
    for (&[r, g, b, identity], row) in values.iter().zip(rows) {
        let color = [r, g, b];
        if identity.to_bits() != row.destination[1]
            || !color
                .into_iter()
                .all(|channel| (0.0..=1.0).contains(&channel))
        {
            return Err("GPU material albedo returned an invalid destination or color".into());
        }
        colors.push(color);
    }
    Ok((colors, counters))
}
