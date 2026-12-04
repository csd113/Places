//! Irradiance probes use the same GPU secondary lighting and chart cache as
//! the surface diffuse solve. Host placement and the saved probe format stay shared.
use super::super::super::{
    BakedProbe, LightmapTexel, PROBE_BAKE_RAYS, ProbeLattice, ProbeLighting, ProbeSample,
    probe_direction,
};
use super::super::ProbeCompressionReport;
use super::{
    AtomicBool, Compute, DiffuseReport, GpuLight, GpuReceiver, Instant, Ordering, Parameters, Pod,
    RECEIVERS_PER_DISPATCH, RtxBakeReport, SceneData, TransportScene, Usage, Zeroable,
    assign_counts, buffer_binding, bytes, device, elapsed_ms, index, map_copies,
    transport_pipeline, vector, xyz,
};

const COMPRESSION_WORKGROUP_SIZE: u32 = 64;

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
    let geometry = super::materials::MaterialGeometry::new(scene, report)?;
    let (packed, mut params) = pack(scene, lighting, &geometry)?;
    let first = lighting.receivers.len();
    let mut receivers = lighting
        .receivers
        .iter()
        .map(GpuReceiver::from)
        .collect::<Vec<_>>();
    let mut lights = vec![GpuLight::zeroed(); first.saturating_add(lattice.count())];
    if let Some(indirect) = lighting.indirect {
        for (slot, value) in lights.iter_mut().zip(indirect) {
            *slot = GpuLight::from(value);
        }
    }
    let active = append_probe_receivers(scene, lighting.base, lattice, cancel, &mut receivers)?;
    let compute = Compute::new(&receivers, &lights, "probe", &packed, &geometry, report)?;
    drop((lights, packed, geometry));
    let mut stats = DiffuseReport {
        setup_ms: elapsed_ms(started),
        receiver_rays: active.saturating_mul(PROBE_BAKE_RAYS),
        ..DiffuseReport::default()
    };
    let start_dispatch = Instant::now();
    let count = index(lattice.count())?;
    let [group, _] = &compute.groups;
    for start in (0..count).step_by(usize::try_from(RECEIVERS_PER_DISPATCH).unwrap_or(1024)) {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
            || std::env::var("PLACES_BAKE_RTX_TEST_FAILURE").as_deref() == Ok("dispatch")
        {
            return Err("RTX probe dispatch interrupted".into());
        }
        params.dispatch = [
            index(first)?.saturating_add(start),
            count.saturating_sub(start).min(RECEIVERS_PER_DISPATCH),
            index(PROBE_BAKE_RAYS)?,
            0,
        ];
        compute.dispatch(&params, group)?;
    }
    stats.dispatch_ms = elapsed_ms(start_dispatch);
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err("GPU probe compression cancelled".into());
    }
    // The compact readback includes on-device compression of both fields.
    let readback = Instant::now();
    let (baked, compression) = compress_fields(&compute, first, count)?;
    stats.probe_compression = Some(compression);
    assign_counts(&compute.download::<u32>(&compute.counters)?, &mut stats)?;
    stats.readback_ms = elapsed_ms(readback);
    if stats.gpu_rays != u64::try_from(stats.receiver_rays).unwrap_or(u64::MAX)
        || stats.gpu_rays != stats.hits.saturating_add(stats.misses)
    {
        return Err("RTX probe coverage failed validation".into());
    }
    let output = baked
        .into_iter()
        .zip(receivers.into_iter().skip(first))
        .map(|(pair, receiver)| {
            let texel = LightmapTexel::from(pair.ambient);
            let sample = ProbeSample {
                irradiance: texel.irradiance,
                direction: texel.direction,
                axis: texel.axis,
                room: -1,
            };
            (
                sample,
                super::xyz(receiver.attenuation),
                LightmapTexel::from(pair.local_direct),
                None,
            )
        })
        .collect::<Vec<_>>();
    if output.len() != lattice.count()
        || output
            .iter()
            .any(|(sample, _, local, _)| sample.validate().is_err() || !local.is_finite())
    {
        return Err("RTX probes failed finite-light validation".into());
    }
    Ok((output, stats))
}

fn compress_fields(
    compute: &Compute,
    first: usize,
    count: u32,
) -> Result<(Vec<CompressedProbePair>, ProbeCompressionReport), String> {
    let started = Instant::now();
    let count_usize = usize::try_from(count).map_err(|error| error.to_string())?;
    let end = first
        .checked_add(count_usize)
        .ok_or("GPU probe range overflow")?;
    let input_bytes = bytes::<GpuLight>(end);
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
    device::check_storage(
        gpu,
        "probe compression",
        &[
            ("compressed probe pairs", size),
            ("pair count", counter_size),
        ],
        size.saturating_add(counter_size),
    )?;
    let params = Parameters {
        dispatch: [index(first)?, count, 0, 0],
        ..Parameters::default()
    };
    let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
    let pipeline = transport_pipeline(gpu, "compress_probes");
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
    let _submitted = queue.submit([encoder.finish()]);
    let validation_error = pollster::block_on(validation.pop());
    let memory_error = pollster::block_on(memory.pop());
    if let Some(error) = validation_error.or(memory_error) {
        return Err(error.to_string());
    }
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
) -> Result<usize, String> {
    let mut active = 0_usize;
    for i in 0..lattice.count() {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err("RTX probe placement cancelled".into());
        }
        let point = lattice.position(i);
        let eligible = scene.probe_is_clear(point)
            && (scene.probe_target.is_empty()
                || scene
                    .probe_target
                    .get(i)
                    .is_some_and(|target| target.room >= 0_i32));
        active = active.saturating_add(usize::from(eligible));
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
            attenuation: vector(scene.attenuation_at(point), 0.0),
            rotation_01: vector(target, 0.0),
            rotation_2: [0.0, 0.0, 0.0, f32::from(u8::from(eligible))],
            ..GpuReceiver::zeroed()
        });
    }
    Ok(active)
}

fn pack(
    scene: &TransportScene,
    lighting: &ProbeLighting<'_>,
    geometry: &super::materials::MaterialGeometry<'_>,
) -> Result<(SceneData, Parameters), String> {
    let cache = lighting.cache;
    let mut packed = SceneData::default();
    let surfaces = packed.add_surfaces(scene, cache)?;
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
    let materials = geometry.pack(&mut packed)?;
    let directions =
        packed.append((0..PROBE_BAKE_RAYS).map(|i| vector(probe_direction(i), 0.0)))?;
    let [x, y, z] = cache.dims;
    let params = Parameters {
        surfaces,
        sources,
        selected,
        recovery,
        grid: [cells, representatives, 0, directions],
        materials,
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
    Ok((packed, params))
}
