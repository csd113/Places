//! Scatter the validated, disjoint chart and gutter rectangles to HDR pages.

use std::sync::{Arc, atomic::Ordering};

use crate::engine::lighting::lightmap::{LightmapConfig, LightmapPage};

use super::super::super::AtlasReport;
use super::{
    AtomicBool, Chart, Instant, LightmapFailure, LightmapPatch, Pod, Resident, SolvedChart, Usage,
    Zeroable, full_transport_required,
};
use super::{
    RESIDENT, buffer_binding, bytes, check_cancel, device, download, elapsed_ms, index, key,
    record, request, upload,
};

const LABEL: &str = "Places RTX lightmap atlas";
const ROW_GROUPS: u32 = 1024;
const LANES: u32 = 64;
const ATLAS_BATCH_BYTES: u64 = 256 << 20;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Rectangle {
    chart: [u32; 4],
    gutter: [u32; 4],
    source: [u32; 4],
}

impl Rectangle {
    fn job_offsets(&self) -> impl ExactSizeIterator<Item = u32> {
        let [_, _, width, height] = self.gutter;
        (0..width.saturating_mul(height)).step_by(64)
    }
}

pub(in crate::engine::lighting) fn assemble_resident_atlas(
    config: &LightmapConfig,
    page_count: usize,
    charts: &[(LightmapPatch, Chart)],
    solved: &[SolvedChart],
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<LightmapPage>>, LightmapFailure> {
    let Some(mut report) = request().filter(|report| report.full_transport) else {
        return Ok(None);
    };
    let cached =
        key(solved).and_then(|key| RESIDENT.with(|buffers| buffers.borrow_mut().remove(&key)));
    let Some(resident) = cached else {
        report
            .atlas_fallbacks
            .push("missing resident RTX post layer".into());
        record(report);
        if full_transport_required() {
            crate::engine::logging::warn("[bake-rtx-atlas] missing required resident post layer");
            return Err(LightmapFailure::RtxRequired);
        }
        return Ok(None);
    };
    let output = match assemble(&resident, config, page_count, charts, solved, cancel) {
        Ok((pages, stats)) => {
            crate::engine::logging::info(format_args!(
                "[bake-rtx-atlas] gpu_pages={} readback_batches={} ms={:.3}",
                stats.pages, stats.batches, stats.milliseconds
            ));
            report.atlases.push(stats);
            Some(pages)
        }
        Err(reason) => {
            crate::engine::logging::warn(format_args!("[bake-rtx-atlas] GPU failure: {reason}"));
            report
                .atlas_fallbacks
                .push(format!("lightmap atlas assembly: {reason}"));
            None
        }
    };
    record(report);
    if output.is_none() && full_transport_required() {
        return Err(LightmapFailure::RtxRequired);
    }
    Ok(output)
}

fn assemble(
    resident: &Resident,
    config: &LightmapConfig,
    page_count: usize,
    charts: &[(LightmapPatch, Chart)],
    solved: &[SolvedChart],
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<LightmapPage>, AtlasReport), String> {
    let started = Instant::now();
    check_cancel(cancel)?;
    if std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("atlas") {
        return Err("injected RTX atlas dispatch failure".into());
    }
    let edge = config.page_edge;
    let page_pixels = edge
        .checked_mul(edge)
        .ok_or("RTX atlas page edge overflow")?;
    let page_size = u64::from(page_pixels).saturating_mul(16);
    let device = &resident.device;
    let limits = device.limits();
    let batch_capacity = limits
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size)
        .min(ATLAS_BATCH_BYTES.max(page_size))
        .checked_div(page_size)
        .and_then(|count| usize::try_from(count).ok())
        .filter(|count| *count > 0)
        .ok_or("RTX atlas exceeds the buffer limit")?;
    let rectangles = plan(config, page_count, charts, solved, resident.count, cancel)?;
    for pages in rectangles.chunks(batch_capacity) {
        check_cancel(cancel)?;
        admit_batch(resident, page_size, pages)?;
    }
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let shader = device.create_shader_module(wgpu::include_wgsl!("atlas.wgsl"));
    let pipeline = |entry| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(LABEL),
            layout: None,
            module: &shader,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        })
    };
    let clear = pipeline("clear");
    let scatter = pipeline("assemble");
    if let Some(error) = pollster::block_on(validation.pop()) {
        return Err(error.to_string());
    }
    let parameters = upload(device, LABEL, &[[edge, page_pixels, 0, 0]], Usage::UNIFORM);
    let mut pages = Vec::with_capacity(page_count);
    let mut batches = 0_usize;
    for batch_rects in rectangles.chunks(batch_capacity) {
        check_cancel(cancel)?;
        let count = batch_rects.len();
        let size = page_size.saturating_mul(u64::try_from(count).unwrap_or(u64::MAX));
        let rgba = batch(resident, size, &clear, &scatter, &parameters, batch_rects)?;
        let bytes = Arc::new(rgba);
        let stride = usize::try_from(page_size).map_err(|error| error.to_string())?;
        for page in 0..count {
            let offset = page.saturating_mul(stride);
            pages.push(LightmapPage::from_packed_planes(
                edge,
                edge,
                bytes.clone(),
                offset..offset.saturating_add(stride),
            )?);
        }
        batches = batches.saturating_add(1);
    }
    Ok((
        pages,
        AtlasReport {
            pages: page_count,
            batches,
            milliseconds: elapsed_ms(started),
        },
    ))
}

fn plan(
    config: &LightmapConfig,
    page_count: usize,
    charts: &[(LightmapPatch, Chart)],
    solved: &[SolvedChart],
    count: usize,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Vec<Rectangle>>, String> {
    if charts.len() != solved.len() {
        return Err("RTX atlas chart and solution counts differ".into());
    }
    let edge = config.page_edge;
    let mut pages = vec![Vec::new(); page_count];
    let mut first = 0_u32;
    for ((patch, chart), values) in charts.iter().zip(solved) {
        check_cancel(cancel)?;
        let Chart {
            x,
            y,
            width,
            height,
            page,
            ..
        } = *chart;
        let right = x.checked_add(width).ok_or("RTX atlas chart overflow")?;
        let bottom = y.checked_add(height).ok_or("RTX atlas chart overflow")?;
        let area = width
            .checked_mul(height)
            .ok_or("RTX atlas chart area overflow")?;
        if right > edge || bottom > edge || area == 0 || index(values.texels.len())? != area {
            return Err("RTX atlas chart rectangle is invalid".into());
        }
        let padding = config.padding_for(patch.kind);
        let left = x.saturating_sub(padding);
        let top = y.saturating_sub(padding);
        let gutter_width = right.saturating_add(padding).min(edge).saturating_sub(left);
        let gutter_height = bottom.saturating_add(padding).min(edge).saturating_sub(top);
        pages
            .get_mut(usize::from(page))
            .ok_or("RTX atlas chart has no page")?
            .push(Rectangle {
                chart: [x, y, width, height],
                gutter: [left, top, gutter_width, gutter_height],
                source: [first, 0, 0, 0],
            });
        first = first
            .checked_add(area)
            .ok_or("RTX atlas chart offset overflow")?;
    }
    if first != index(count)? {
        return Err("RTX atlas does not cover the resident solution".into());
    }
    for rects in &mut pages {
        rects.sort_unstable_by_key(|rect| rect.gutter[0]);
        let mut active: Vec<Rectangle> = Vec::new();
        for &rect in rects.iter() {
            let [x, y, _, height] = rect.gutter;
            active.retain(|candidate| {
                let [left, _, width, _] = candidate.gutter;
                left.saturating_add(width) > x
            });
            if active.iter().any(|candidate| {
                let [_, top, _, candidate_height] = candidate.gutter;
                top < y.saturating_add(height) && y < top.saturating_add(candidate_height)
            }) {
                return Err(
                    "RTX atlas gutters overlap; the serial writer preserves chart order".into(),
                );
            }
            active.push(rect);
        }
    }
    Ok(pages)
}

fn admit_batch(
    resident: &Resident,
    page_size: u64,
    pages: &[Vec<Rectangle>],
) -> Result<(), String> {
    let mut rects = 0_usize;
    let mut jobs = 0_usize;
    for rect in pages.iter().flatten() {
        rects = rects.saturating_add(1);
        jobs = jobs.saturating_add(rect.job_offsets().len());
    }
    let _count = index(jobs)?;
    let size = page_size.saturating_mul(u64::try_from(pages.len()).unwrap_or(u64::MAX));
    // The input has left RESIDENT. Its sibling layers are still charged by
    // the device check. Submitted metadata can overlap the staging copy.
    device::check_storage(
        &resident.device,
        "atlas",
        &[
            ("processed texels", resident.texels.size()),
            ("chart rectangles", bytes::<Rectangle>(rects)),
            ("scatter jobs", bytes::<[u32; 2]>(jobs)),
            ("packed pages", size),
        ],
        size.saturating_add(bytes::<[u32; 4]>(1)),
    )
}

fn batch(
    resident: &Resident,
    size: u64,
    clear: &wgpu::ComputePipeline,
    scatter: &wgpu::ComputePipeline,
    parameters: &wgpu::Buffer,
    pages: &[Vec<Rectangle>],
) -> Result<Vec<u8>, String> {
    let device = &resident.device;
    let mut rects = Vec::new();
    let mut jobs = Vec::new();
    for (slot, page) in pages.iter().enumerate() {
        for &source in page {
            let mut rect = source;
            rect.source[1] = index(slot)?;
            let rect_index = index(rects.len())?;
            rects.push(rect);
            jobs.extend(rect.job_offsets().map(|offset| [rect_index, offset]));
        }
    }
    let job_count = index(jobs.len())?;
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let output = device::storage(device, size, LABEL, Usage::STORAGE | Usage::COPY_SRC);
    let clear_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(LABEL),
        layout: &clear.get_bind_group_layout(0),
        entries: &[buffer_binding(3, &output)],
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    let pixel_pairs = u32::try_from(size / 8).unwrap_or(u32::MAX);
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(clear);
        pass.set_bind_group(0, &clear_group, &[]);
        let groups = pixel_pairs.div_ceil(LANES);
        pass.dispatch_workgroups(groups.min(ROW_GROUPS), groups.div_ceil(ROW_GROUPS), 1);
    }
    if job_count > 0 {
        let rectangle_buffer = upload(device, LABEL, &rects, Usage::STORAGE);
        let job_buffer = upload(device, LABEL, &jobs, Usage::STORAGE);
        let scatter_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(LABEL),
            layout: &scatter.get_bind_group_layout(0),
            entries: &[
                buffer_binding(0, &resident.texels),
                buffer_binding(1, &rectangle_buffer),
                buffer_binding(2, &job_buffer),
                buffer_binding(3, &output),
                buffer_binding(4, parameters),
            ],
        });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(scatter);
        pass.set_bind_group(0, &scatter_group, &[]);
        pass.dispatch_workgroups(job_count.min(ROW_GROUPS), job_count.div_ceil(ROW_GROUPS), 1);
    }
    let submission = resident.queue.submit([encoder.finish()]);
    let memory_error = pollster::block_on(memory.pop());
    let validation_error = pollster::block_on(scope.pop());
    if let Some(error) = memory_error.or(validation_error) {
        return Err(error.to_string());
    }
    let _submission = submission.ok_or("GPU lightmap atlas scatter submission failed")?;
    let bytes = download::<u8>(device, &resident.queue, &output, size)?;
    if resident.failed.load(Ordering::Relaxed) {
        return Err("GPU device failed during RTX atlas assembly".into());
    }
    Ok(bytes)
}
