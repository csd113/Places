//! Irradiance probes use the same GPU secondary lighting and chart cache as
//! the surface diffuse solve. Geometric activation runs on the same GPU.
use super::super::super::{
    BVH_MAX_DEPTH, BakedProbe, LightmapTexel, PROBE_BAKE_RAYS, PROBE_CLEARANCE_M, ProbeLattice,
    ProbeLighting, ProbeSample, probe_direction,
};
use super::super::{HardwareBackend, ProbeActivationReport, ProbeCompressionReport};
use super::{
    AtomicBool, Compute, DiffuseReport, GpuLight, GpuReceiver, Instant, Ordering, Parameters, Pod,
    RtxBakeReport, SceneData, TransportScene, Usage, Zeroable, assign_counts, buffer_binding,
    bytes, device, elapsed_ms, index, map_copies, transport_pipeline, vector, xyz,
};

pub(in super::super::super) mod phase;

const ACTIVATION_WORKGROUP_SIZE: u32 = 64;
const COMPRESSION_WORKGROUP_SIZE: u32 = 64;
const PROBE_LEAF: u32 = 0x4000_0000;

const fn receivers_per_dispatch(report: &RtxBakeReport) -> u32 {
    match report.hardware {
        HardwareBackend::Metal => 256,
        HardwareBackend::Vulkan => 1_024,
    }
}

// Each active position traces 512 directions, with both reflected emitters
// and cached light. Keep the cheaper activation pass at its existing size.
pub(super) const fn trace_kernel(hardware: HardwareBackend) -> (&'static str, u32) {
    match hardware {
        HardwareBackend::Metal => ("probe_metal", 32),
        HardwareBackend::Vulkan => ("probe", 1_024),
    }
}

#[derive(Clone, Copy)]
struct ProbeSchedule<'a> {
    lattice: ProbeLattice,
    rooms: Option<&'a [u32]>,
    first: u32,
    count: u32,
    batch_size: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CompressedProbe {
    irradiance: [f32; 4],
    moment: [f32; 4],
}

impl From<CompressedProbe> for LightmapTexel {
    fn from(probe: CompressedProbe) -> Self {
        let [_, _, _, axis_x] = probe.irradiance;
        let [_, _, _, axis_y] = probe.moment;
        Self {
            irradiance: xyz(probe.irradiance),
            direction: xyz(probe.moment),
            axis: [axis_x, axis_y],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct CompressedProbePair {
    ambient: CompressedProbe,
    local_direct: CompressedProbe,
}

pub(in super::super::super) fn solve(
    scene: &TransportScene,
    lighting: &ProbeLighting<'_>,
    lattice: ProbeLattice,
    cancel: Option<&AtomicBool>,
    report: &mut RtxBakeReport,
) -> Result<(Vec<BakedProbe>, DiffuseReport), String> {
    let started = Instant::now();
    let plan = super::materials::Plan::new(scene, report)?;
    let (packed, mut params) = pack(scene, lighting, plan.layout())?;
    let first = lighting.receivers.len();
    let first_index = index(first)?;
    let count = index(lattice.count())?;
    check_compression(&plan, lattice.count())?;
    // Chart lookups only need surface identity, position and visibility origin.
    // Probe eligibility and authored recovery belong to the appended rows.
    let rows = first.saturating_add(lattice.count());
    let (entry, batch_size) = trace_kernel(report.hardware);
    let (compute, candidates) = {
        let (mut receivers, lights) = probe_inputs(lighting, rows)?;
        let candidates =
            append_probe_receivers(scene, lighting.base, lattice, cancel, &mut receivers)?;
        (
            Compute::new(&receivers, &lights, lattice.count(), &packed, plan, entry)?,
            candidates,
        )
    };
    drop(packed);
    let activation_rows = receivers_per_dispatch(report);
    let layout = ProbeSchedule::new(scene, lattice, first_index, count, activation_rows);
    let activation = compute
        .probe_activation
        .as_ref()
        .ok_or("missing GPU probe activation buffer")?;
    let mut stats = DiffuseReport {
        setup_ms: elapsed_ms(started),
        ..DiffuseReport::default()
    };
    let layer = if lighting.base { "base" } else { "switched" };
    crate::engine::progress::stage(format!("Preparing {layer} probe activation"));
    let coverage = prepare_activation(&compute, activation, &params, scene, layout, cancel)?;
    let schedule = ProbeSchedule {
        batch_size,
        ..layout
    };
    let applied = activation_report(
        &coverage,
        count,
        candidates,
        scene.probe_phase_rooms().is_some(),
    )?;
    let start_dispatch = Instant::now();
    crate::engine::logging::info(format_args!(
        "[bake-probe-dispatch] layer={} rows={count} active={} expected_rays={} batch_size={batch_size}",
        if lighting.base { "base" } else { "switched" },
        applied.active_probes,
        u64::try_from(applied.active_probes)
            .unwrap_or(u64::MAX)
            .saturating_mul(u64::try_from(PROBE_BAKE_RAYS).unwrap_or(u64::MAX)),
    ));
    let counters = trace_probes(
        &compute,
        &mut params,
        schedule,
        applied.active_probes,
        cancel,
        layer,
    )
    .map_err(|(error, mismatch)| {
        if mismatch {
            match missing_probes(&compute, activation, scene, lattice, schedule, layer) {
                Ok(missing) => report.coverage_failure = Some(Box::new(missing)),
                Err(detail) => return format!("{error}; location data unavailable ({detail})"),
            }
        }
        format!("{layer} probes: {error}")
    })?;
    crate::engine::progress::stage(format!("Checking {layer} probe coverage"));
    stats.dispatch_ms = elapsed_ms(start_dispatch);
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("GPU probe compression cancelled".into());
    }
    let readback = Instant::now();
    let activations = compute.download::<[f32; 4]>(activation)?;
    stats.receiver_rays = applied.active_probes.saturating_mul(PROBE_BAKE_RAYS);
    stats.probe_activation = Some(applied);
    assign_counts(&counters, &mut stats)?;
    validate_coverage(&stats, &activations)?;
    if compute.failed.load(Ordering::Relaxed) {
        return Err("GPU device failed during probe readback".into());
    }
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("GPU probe compression cancelled".into());
    }
    crate::engine::progress::stage(format!("Compressing {layer} irradiance probes"));
    let (baked, compression) = compress_fields(compute, count)?;
    stats.probe_compression = Some(compression);
    stats.readback_ms = elapsed_ms(readback);
    let clearance = lighting.base.then(|| {
        activations
            .iter()
            .map(|state| state[3] > 0.0)
            .collect::<std::sync::Arc<[bool]>>()
    });
    let output = unpack_probes(baked, activations, lattice.count())?;
    if let Some(mask) = clearance {
        report.base_probe_clearance = Some(mask);
    }
    Ok((output, stats))
}

fn probe_inputs(
    lighting: &ProbeLighting<'_>,
    rows: usize,
) -> Result<(Vec<GpuReceiver>, Vec<GpuLight>), String> {
    let mut receivers = Vec::with_capacity(rows);
    receivers.extend(lighting.receivers.iter().map(|receiver| GpuReceiver {
        position_surface: vector(receiver.position, f32::from_bits(receiver.surface)),
        origin: vector(receiver.ray_origin, 0.0),
        ..GpuReceiver::zeroed()
    }));
    let mut lights = Vec::with_capacity(rows);
    if let Some(indirect) = lighting.indirect {
        if indirect.len() != lighting.receivers.len() {
            return Err("GPU probe chart lighting does not match receiver count".into());
        }
        lights.extend(indirect.iter().map(GpuLight::from));
    }
    lights.resize(rows, GpuLight::zeroed());
    Ok((receivers, lights))
}

// Probe output is normally compressed on device. Only a failed counter
// check needs uncompressed write markers, never the full receiver field.
fn missing_probes(
    compute: &Compute,
    activation: &wgpu::Buffer,
    scene: &TransportScene,
    lattice: ProbeLattice,
    schedule: ProbeSchedule,
    layer: &str,
) -> Result<super::super::CoverageFailure, String> {
    let flags = compute.download::<[f32; 4]>(activation)?;
    let lights = compute.download::<GpuLight>(&compute.total)?;
    let mut missing = super::super::CoverageFailure::default();
    let span = usize::try_from(schedule.batch_size).map_err(|e| e.to_string())?;
    for (index, (flag, light)) in flags.iter().zip(&lights).enumerate() {
        if flag[3] > 0.0 && light.surface[3].to_bits() == 0 {
            let batch = index.checked_div(span).unwrap_or_default();
            let first = batch.saturating_mul(span);
            let room = scene
                .probe_phase_rooms()
                .and_then(|rows| rows.get(index))
                .and_then(|r| r.checked_sub(1))
                .and_then(|i| usize::try_from(i).ok());
            missing.missing(super::super::MissingSample {
                pass: format!("{layer} probe"),
                index,
                batch,
                first,
                end: first.saturating_add(span).min(lattice.count()),
                position: lattice.position(index),
                room,
                surface: None,
                triangle: None,
            });
        }
    }
    Ok(missing)
}

impl<'a> ProbeSchedule<'a> {
    fn new(
        scene: &'a TransportScene,
        lattice: ProbeLattice,
        first: u32,
        count: u32,
        batch_size: u32,
    ) -> Self {
        Self {
            lattice,
            rooms: scene.probe_phase_rooms(),
            first,
            count,
            batch_size,
        }
    }
    fn submitted(
        self,
        start: u32,
        rows: u32,
        step: crate::engine::progress::BakeStep,
    ) -> Option<std::sync::Arc<crate::engine::progress::Batch>> {
        // These are lattice indices, without the surface prefix in dispatch.x.
        // A zero phase key is inactive. Without validated keys, activation is
        // known only on the GPU and must not be inferred from room proximity.
        let rooms = self.rooms?;
        crate::engine::progress::submitted(
            step,
            (start..start.saturating_add(rows)).filter_map(|row| {
                let i = usize::try_from(row).ok()?;
                let room = usize::try_from(rooms.get(i)?.checked_sub(1)?).ok()?;
                Some((self.lattice.position(i), Some(room)))
            }),
        )
    }
}

fn trace_probes(
    compute: &Compute,
    params: &mut Parameters,
    schedule: ProbeSchedule,
    active: usize,
    cancel: Option<&AtomicBool>,
    layer: &str,
) -> Result<[u32; 9], (String, bool)> {
    let mut mismatch = false;
    let work = crate::engine::progress::Work::start(
        &format!("Tracing {layer} irradiance probes"),
        usize::try_from(schedule.count.div_ceil(schedule.batch_size)).unwrap_or(usize::MAX),
        "batches",
    );
    let counters = dispatch_probes(
        compute,
        params,
        schedule,
        active,
        cancel,
        &work,
        &mut mismatch,
    )
    .map_err(|error| (error, mismatch))?;
    work.finish();
    Ok(counters)
}

fn dispatch_probes(
    compute: &Compute,
    params: &mut Parameters,
    schedule: ProbeSchedule,
    active_probes: usize,
    cancel: Option<&AtomicBool>,
    work: &crate::engine::progress::Work,
    mismatch: &mut bool,
) -> Result<[u32; 9], String> {
    let expected_rays = u64::try_from(active_probes)
        .unwrap_or(u64::MAX)
        .saturating_mul(u64::try_from(PROBE_BAKE_RAYS).unwrap_or(u64::MAX));
    let mut completed_rays = 0_u64;
    let mut counters = [0; 9];
    let mut last_batch = None;
    for (batch, start) in (0..schedule.count)
        .step_by(usize::try_from(schedule.batch_size).unwrap_or(1024))
        .enumerate()
    {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
            || std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("dispatch")
        {
            return Err("RTX probe dispatch interrupted".into());
        }
        let rows = schedule
            .count
            .saturating_sub(start)
            .min(schedule.batch_size);
        params.dispatch = [
            schedule.first.saturating_add(start),
            rows,
            index(PROBE_BAKE_RAYS)?,
            schedule.first,
        ];
        params.window = [schedule.first, 0, 0, 0];
        let started = Instant::now();
        let submission = compute.dispatch(params, &compute.groups[0])?;
        let ticket = schedule.submitted(start, rows, crate::engine::progress::BakeStep::ProbeTrace);
        // Each dispatch already copies all nine cumulative counters. Keep the
        // final receipt for validation instead of submitting a second copy.
        counters = super::read_mapped(
            &compute.device,
            submission,
            &compute.counter_readback,
            compute.counters.size(),
            |mapped| {
                drop(ticket);
                bytemuck::try_from_bytes::<[u32; 9]>(mapped)
                    .copied()
                    .map_err(|error| error.to_string())
            },
        )?;
        if compute.failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during probe transport".into());
        }
        let traced = traced_rays(&counters);
        let batch_ms = elapsed_ms(started);
        crate::engine::logging::info(format_args!(
            "[bake-probe-batch] batch={batch} first={start} rows={rows} traced={traced} delta={} expected={expected_rays} dispatch_and_readback_ms={batch_ms:.3}",
            traced.saturating_sub(completed_rays),
        ));
        if traced < completed_rays || traced > expected_rays {
            *mismatch = true;
            return Err(format!(
                "RTX probe batch coverage mismatch: batch={batch} first={start} rows={rows} traced={traced} completed={completed_rays} expected={expected_rays}"
            ));
        }
        completed_rays = traced;
        work.advance(1);
        last_batch = Some((batch, start, rows));
    }
    if completed_rays != expected_rays {
        *mismatch = true;
        let (batch, first, rows) = last_batch.unwrap_or((0, 0, 0));
        return Err(format!(
            "probe coverage incomplete: traced={completed_rays} expected={expected_rays}; last submitted batch={batch} first={first} rows={rows} (not necessarily missing)"
        ));
    }
    Ok(counters)
}

fn traced_rays(counters: &[u32]) -> u64 {
    u64::from(counters.first().copied().unwrap_or(0))
        | (u64::from(counters.get(4).copied().unwrap_or(0)) << 32_u32)
}

fn validate_coverage(stats: &DiffuseReport, activations: &[[f32; 4]]) -> Result<(), String> {
    if stats.gpu_rays != u64::try_from(stats.receiver_rays).unwrap_or(u64::MAX)
        || stats.gpu_rays != stats.hits.saturating_add(stats.misses)
    {
        let active = activations.iter().filter(|row| row[3] > 0.0).count();
        return Err(format!(
            "RTX probe coverage failed validation: traced={} expected={} hits_plus_misses={} activation_active={active}",
            stats.gpu_rays,
            stats.receiver_rays,
            stats.hits.saturating_add(stats.misses)
        ));
    }
    Ok(())
}

fn unpack_probes(
    baked: Vec<CompressedProbePair>,
    activations: Vec<[f32; 4]>,
    count: usize,
) -> Result<Vec<BakedProbe>, String> {
    if activations.len() != count || baked.len() != count {
        return Err("GPU probes have an incorrect record count".into());
    }
    let output = baked
        .into_iter()
        .zip(activations)
        .map(|(pair, state)| {
            let texel = LightmapTexel::from(pair.ambient);
            let sample = ProbeSample {
                irradiance: texel.irradiance,
                direction: texel.direction,
                axis: texel.axis,
                room: -1,
            };
            (
                sample,
                xyz(state),
                LightmapTexel::from(pair.local_direct),
                None,
            )
        })
        .collect::<Vec<_>>();
    if output
        .iter()
        .any(|(sample, _, local, _)| sample.validate().is_err() || !local.is_finite())
    {
        return Err("RTX probes failed finite-light validation".into());
    }
    Ok(output)
}

fn prepare_activation(
    compute: &Compute,
    activation: &wgpu::Buffer,
    params: &Parameters,
    scene: &TransportScene,
    schedule: ProbeSchedule,
    cancel: Option<&AtomicBool>,
) -> Result<ActivationCoverage, String> {
    let started = Instant::now();
    let gpu = &compute.device;
    let queue = &compute.queue;
    let batch_size = schedule.count.min(schedule.batch_size);
    let groups = batch_size.div_ceil(ACTIVATION_WORKGROUP_SIZE);
    let end = schedule
        .first
        .checked_add(schedule.count)
        .ok_or("GPU probe range overflow")?;
    let end_bytes = u64::from(end).saturating_mul(bytes::<GpuReceiver>(1));
    if schedule.count == 0
        || end_bytes > compute.receivers.size()
        || u64::from(schedule.count).saturating_mul(bytes::<[f32; 4]>(1)) > activation.size()
        || groups > gpu.limits().max_compute_workgroups_per_dimension
    {
        return Err("GPU probe activation range is unavailable".into());
    }
    let mut batch = Parameters {
        selected: probe_clearance_parameters(scene, scene.probe_phase_rooms().is_some())?,
        ..*params
    };
    let pipeline = transport_pipeline(gpu, "prepare_probe_activation")?;
    let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
    let written = device::storage(
        gpu,
        bytes::<u32>(8),
        "Probe activation count",
        Usage::STORAGE | Usage::COPY_SRC,
    );
    let group = gpu.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Probe activation"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: compute.geometry.acceleration.as_binding(),
            },
            buffer_binding(1, &compute.receivers),
            buffer_binding(2, &compute.scene),
            buffer_binding(18, &compute.geometry.data),
            buffer_binding(5, &compute.params),
            buffer_binding(6, &written),
            buffer_binding(11, activation),
        ],
    });
    for offset in (0..schedule.count).step_by(usize::try_from(schedule.batch_size).unwrap_or(1024))
    {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            break;
        }
        let batch_count = schedule.count.saturating_sub(offset).min(batch_size);
        batch.dispatch[0] = schedule.first.saturating_add(offset);
        batch.dispatch[1] = batch_count;
        batch.recovery[3] = offset;
        queue.write_buffer(&compute.params, 0, bytemuck::bytes_of(&batch));
        let mut encoder = gpu.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(batch_count.div_ceil(ACTIVATION_WORKGROUP_SIZE), 1, 1);
        }
        let submission = queue
            .submit([encoder.finish()])
            .ok_or("GPU probe validation submission failed")?;
        let ticket = schedule.submitted(
            offset,
            batch_count,
            crate::engine::progress::BakeStep::ProbeActivation,
        );
        device::wait(gpu, submission)?;
        drop(ticket);
    }
    let validation_error = pollster::block_on(validation.pop());
    let memory_error = pollster::block_on(memory.pop());
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("GPU probe activation cancelled".into());
    }
    if let Some(error) = validation_error.or(memory_error) {
        return Err(error.to_string());
    }
    let counters = compute.download::<u32>(&written)?;
    if compute.failed.load(Ordering::Relaxed) {
        return Err("GPU device failed during probe activation".into());
    }
    Ok(ActivationCoverage {
        counters: counters
            .try_into()
            .map_err(|_counts| "GPU probe activation counts are missing")?,
        milliseconds: elapsed_ms(started),
    })
}

struct ActivationCoverage {
    counters: [u32; 8],
    milliseconds: f64,
}

fn activation_report(
    coverage: &ActivationCoverage,
    count: u32,
    candidates: u32,
    reused: bool,
) -> Result<ProbeActivationReport, String> {
    let [
        gpu_water_probes,
        gpu_outward_checks,
        gpu_closed_probes,
        gpu_near_probes,
        gpu_near_blocked_probes,
        errors,
        active,
        attenuated,
    ] = coverage.counters;
    let near_clear = gpu_near_probes
        .checked_sub(gpu_near_blocked_probes)
        .ok_or("GPU probe activation rejected more probes than it checked")?;
    let expected_near = if reused { 0 } else { candidates };
    let expected_active = if reused { candidates } else { near_clear };
    if errors != 0
        || gpu_water_probes != count
        || gpu_near_probes != expected_near
        || gpu_outward_checks != near_clear.saturating_mul(6)
        || active.saturating_add(gpu_closed_probes) != expected_active
        || (reused && gpu_closed_probes != 0)
        || attenuated > count
    {
        return Err(format!(
            "GPU probe activation coverage failed: {gpu_water_probes}/{count} rows, \
             {gpu_near_probes}/{candidates} near checks, {gpu_near_blocked_probes} near hits, \
             {gpu_outward_checks} axes, {gpu_closed_probes} closed, {active} active, \
             {attenuated} attenuated and {errors} errors"
        ));
    }
    Ok(ProbeActivationReport {
        gpu_water_probes,
        gpu_near_probes,
        gpu_near_blocked_probes,
        gpu_phase_reused_probes: if reused { count } else { 0 },
        gpu_outward_checks,
        gpu_closed_probes,
        active_probes: usize::try_from(active).map_err(|error| error.to_string())?,
        attenuated_probes: usize::try_from(attenuated).map_err(|error| error.to_string())?,
        milliseconds: coverage.milliseconds,
    })
}

fn check_compression(plan: &super::materials::Plan, count: usize) -> Result<(), String> {
    let field = bytes::<GpuLight>(count);
    let output = bytes::<CompressedProbePair>(count);
    let counter = bytes::<u32>(1);
    let readback = output.saturating_add(counter);
    super::check_readback(plan.device(), readback)?;
    plan.check(
        device::check_storage,
        "probe compression",
        &[
            ("accumulated light", field),
            ("next order", field),
            ("compressed probe pairs", output),
            ("pair count", counter),
        ],
        readback.saturating_add(bytes::<Parameters>(1)),
    )
}

fn compress_fields(
    compute: Compute,
    count: u32,
) -> Result<(Vec<CompressedProbePair>, ProbeCompressionReport), String> {
    // The final batch and activation copy have retired. The bind groups own
    // the previous-order buffer as well as references to the solve inputs.
    drop((
        compute.groups,
        compute.receivers,
        compute.scene,
        compute.geometry,
        compute.probe_activation,
        compute.counters,
        compute.counter_readback,
    ));
    let started = Instant::now();
    let count_usize = usize::try_from(count).map_err(|error| error.to_string())?;
    let first = 0_usize;
    let input_bytes = bytes::<GpuLight>(count_usize);
    let groups = count.div_ceil(COMPRESSION_WORKGROUP_SIZE);
    if count == 0
        || input_bytes > compute.total.size()
        || input_bytes > compute.auxiliary.size()
        || groups > compute.device.limits().max_compute_workgroups_per_dimension
    {
        return Err("GPU probe compression range is unavailable".into());
    }

    let size = bytes::<CompressedProbePair>(count_usize);
    let counter_size = bytes::<u32>(1);
    let gpu = &compute.device;
    let queue = &compute.queue;
    let params = Parameters {
        dispatch: [index(first)?, count, 0, 0],
        ..Parameters::default()
    };
    let pipeline = transport_pipeline(gpu, "compress_probes")?;
    let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
    let compressed = device::storage(
        gpu,
        size,
        "Compressed probe pairs",
        Usage::STORAGE | Usage::COPY_SRC,
    );
    let pairs = device::storage(
        gpu,
        counter_size,
        "Compressed probe count",
        Usage::STORAGE | Usage::COPY_SRC,
    );
    let layout = pipeline.get_bind_group_layout(0);
    let group = gpu.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Probe compression"),
        layout: &layout,
        entries: &[
            buffer_binding(3, &compute.total),
            buffer_binding(5, &compute.params),
            buffer_binding(6, &pairs),
            buffer_binding(9, &compressed),
            buffer_binding(10, &compute.auxiliary),
        ],
    });
    queue.write_buffer(&compute.params, 0, bytemuck::bytes_of(&params));
    let mut encoder = gpu.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(groups, 1, 1);
    }
    let submission = queue.submit([encoder.finish()]);
    let validation_error = pollster::block_on(validation.pop());
    let memory_error = pollster::block_on(memory.pop());
    if let Some(error) = validation_error.or(memory_error) {
        return Err(error.to_string());
    }
    let _submission = submission.ok_or("GPU probe compression submission failed")?;
    let (output, gpu_pairs) = map_copies(
        gpu,
        queue,
        &[(&compressed, size), (&pairs, counter_size)],
        |mapped| read_compressed(mapped, size, count),
    )?;
    if compute.failed.load(Ordering::Relaxed) {
        return Err("GPU device failed during probe compression".into());
    }
    Ok((
        output,
        ProbeCompressionReport {
            gpu_pairs,
            milliseconds: elapsed_ms(started),
        },
    ))
}

fn read_compressed(
    mapped: &[u8],
    output_bytes: u64,
    expected: u32,
) -> Result<(Vec<CompressedProbePair>, u32), String> {
    let split = usize::try_from(output_bytes).map_err(|error| error.to_string())?;
    let (packed, counter) = mapped
        .split_at_checked(split)
        .ok_or("GPU probe compression readback was incomplete")?;
    let gpu_pairs = *bytemuck::try_from_bytes::<u32>(counter).map_err(|error| error.to_string())?;
    if gpu_pairs != expected {
        return Err(format!(
            "GPU probe compression wrote {gpu_pairs} of {expected} pairs"
        ));
    }
    let values = bytemuck::try_cast_slice::<u8, CompressedProbePair>(packed)
        .map_err(|error| error.to_string())?;
    Ok((values.to_vec(), gpu_pairs))
}

fn append_probe_receivers(
    scene: &TransportScene,
    base: bool,
    lattice: ProbeLattice,
    cancel: Option<&AtomicBool>,
    receivers: &mut Vec<GpuReceiver>,
) -> Result<u32, String> {
    let mut candidates = 0_u32;
    for i in 0..lattice.count() {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err("RTX probe placement cancelled".into());
        }
        let point = lattice.position(i);
        let eligible = scene.probe_phase_rooms().map_or_else(
            || {
                scene.probe_target.is_empty()
                    || scene
                        .probe_target
                        .get(i)
                        .is_some_and(|target| target.room >= 0_i32)
            },
            |rooms| rooms.get(i).is_some_and(|room| *room != 0),
        );
        candidates = candidates.saturating_add(u32::from(eligible));
        let target = if base {
            scene
                .probe_target
                .get(i)
                .map_or([0.0; 3], |target| target.target)
        } else {
            [0.0; 3]
        };
        receivers.push(GpuReceiver {
            origin: vector(point, 0.0),
            rotation_01: vector(target, 0.0),
            rotation_2: [0.0, 0.0, 0.0, f32::from(u8::from(eligible))],
            ..GpuReceiver::zeroed()
        });
    }
    Ok(candidates)
}

fn probe_clearance_parameters(
    scene: &TransportScene,
    reuse_phase: bool,
) -> Result<[u32; 4], String> {
    Ok([
        index(scene.nodes.len())?,
        index(scene.triangles.len())?,
        PROBE_CLEARANCE_M.to_bits(),
        u32::from(reuse_phase),
    ])
}

fn pack_probe_clearance(
    packed: &mut SceneData,
    scene: &TransportScene,
    layout: &super::materials::Layout,
    params: &mut Parameters,
) -> Result<(), String> {
    params.materials = layout.materials;
    let [bounds, order] = pack_probe_bvh(packed, scene)?;
    params.dispatch[2] = bounds;
    params.dispatch[3] = order;
    params.grid[2] = pack_probe_leaf_entries(packed, scene, &layout.tags)?;
    Ok(())
}

fn pack_probe_bvh(packed: &mut SceneData, scene: &TransportScene) -> Result<[u32; 2], String> {
    let bounds = packed.append(scene.nodes.iter().flat_map(|node| {
        [
            vector(node.min, f32::from_bits(node.first)),
            vector(
                node.max,
                f32::from_bits(if node.count == 0 {
                    node.right
                } else {
                    PROBE_LEAF | node.count
                }),
            ),
        ]
    }))?;
    // Two path words cover the canonical BVH's maximum of forty child edges.
    let mut ranks = vec![[0_u32; 4]; scene.triangles.len()];
    let mut pending = vec![(0_u32, 0_u32, [0_u32; 2])];
    while let Some((node_index, depth, path)) = pending.pop() {
        let node = scene
            .nodes
            .get(usize::try_from(node_index).map_err(|error| error.to_string())?)
            .ok_or("missing probe BVH node")?;
        if node.count > 0 {
            let first = usize::try_from(node.first).map_err(|error| error.to_string())?;
            let end = usize::try_from(node.first.saturating_add(node.count))
                .map_err(|error| error.to_string())?;
            let entries = scene
                .order
                .get(first..end)
                .ok_or("missing probe BVH triangles")?;
            for (slot, &surface) in entries.iter().enumerate() {
                let rank = ranks
                    .get_mut(usize::try_from(surface).map_err(|error| error.to_string())?)
                    .ok_or("missing probe BVH surface")?;
                *rank = [path[0], path[1], node_index, index(slot)?];
            }
            continue;
        }
        if depth >= BVH_MAX_DEPTH {
            return Err("probe BVH ordering exceeded its depth budget".into());
        }
        let [high, low] = path;
        let bit = 1_u32 << 31_u32.saturating_sub(depth % 32);
        let right = if depth < 32 {
            [high | bit, low]
        } else {
            [high, low | bit]
        };
        let child_depth = depth.saturating_add(1);
        pending.push((node.right, child_depth, right));
        pending.push((node.first, child_depth, path));
    }
    let order = packed.append(ranks.into_iter().map(|rank| rank.map(f32::from_bits)))?;
    Ok([bounds, order])
}

fn pack_probe_leaf_entries(
    packed: &mut SceneData,
    scene: &TransportScene,
    material_tags: &[u32],
) -> Result<u32, String> {
    let base = index(packed.0.len())?;
    if scene.order.len() != scene.triangles.len() {
        return Err("probe BVH order does not cover the scene".into());
    }
    for &surface in &scene.order {
        let slot = usize::try_from(surface).map_err(|error| error.to_string())?;
        let triangle = scene
            .triangles
            .get(slot)
            .ok_or("missing probe leaf triangle")?;
        let &material = material_tags
            .get(slot)
            .ok_or("missing probe leaf material")?;
        let _offset = packed.append([
            vector(triangle.p1, f32::from_bits(surface)),
            vector(triangle.p2, f32::from_bits(material)),
        ])?;
    }
    Ok(base)
}

fn pack(
    scene: &TransportScene,
    lighting: &ProbeLighting<'_>,
    layout: &super::materials::Layout,
) -> Result<(SceneData, Parameters), String> {
    let cache = lighting.cache;
    let mut packed = SceneData::default();
    let surfaces = packed.add_surfaces(cache)?;
    let (cells, representatives) = packed.add_cells(cache)?;
    let sources = packed.add_sources(scene, lighting.emitters, lighting.base, lighting.taps)?;
    let selected_emitters = if lighting.base {
        scene
            .runtime_direct_lights
            .iter()
            .map(|(emitter, _)| *emitter)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let selected = packed.add_sources(scene, &selected_emitters, false, lighting.taps)?;
    let recovery = if lighting.base {
        let [first, count, ..] =
            packed.add_sources(scene, &super::post::baseline_emitters(scene), false, 3)?;
        [first, count, u32::from(scene.emitters.is_empty()), 0]
    } else {
        [0; 4]
    };
    let [water, water_count, sky, _] = packed.add_water(scene, lighting.base)?;
    let directions =
        packed.append((0..PROBE_BAKE_RAYS).map(|i| vector(probe_direction(i), 0.0)))?;
    let [x, y, z] = cache.dims;
    let mut params = Parameters {
        surfaces,
        sources,
        selected,
        recovery,
        grid: [cells, representatives, 0, directions],
        dimensions: [
            index(x)?,
            index(y)?,
            index(z)?,
            u32::from(lighting.indirect.is_some()),
        ],
        volume: [
            water,
            water_count,
            sky,
            u32::from(lighting.base || scene.prepares_switchable_direct()),
        ],
        min_cell: vector(cache.min, cache.cell),
        sky: vector(scene.sky_radiance, 0.0),
        ..Parameters::default()
    };
    if scene.probe_phase_rooms().is_some() {
        params.materials = layout.materials;
    } else {
        pack_probe_clearance(&mut packed, scene, layout, &mut params)?;
    }
    Ok((packed, params))
}
