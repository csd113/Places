//! Irradiance probes use the same GPU secondary lighting and chart cache as
//! the surface diffuse solve. Host placement and the saved probe format stay shared.
use super::super::super::{
    BakedProbe, PROBE_BAKE_RAYS, ProbeLattice, ProbeLighting, ProbeSample, compress,
    probe_direction,
};
use super::{
    Accumulator, AtomicBool, Compute, DiffuseReport, GpuLight, GpuReceiver, Instant, Ordering,
    Parameters, RECEIVERS_PER_DISPATCH, RtxBakeReport, SceneData, TransportScene, Zeroable,
    assign_counts, elapsed_ms, index, vector,
};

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
    let readback = Instant::now();
    let baked = compute.download::<GpuLight>(&compute.total)?;
    let selected_lights = compute.download::<GpuLight>(&compute.auxiliary)?;
    assign_counts(&compute.download::<u32>(&compute.counters)?, &mut stats)?;
    stats.readback_ms = elapsed_ms(readback);
    if stats.gpu_rays != u64::try_from(stats.receiver_rays).unwrap_or(u64::MAX)
        || stats.gpu_rays != stats.hits.saturating_add(stats.misses)
    {
        return Err("RTX probe coverage failed validation".into());
    }
    let output = baked
        .into_iter()
        .zip(selected_lights)
        .zip(receivers)
        .skip(first)
        .map(|((light, sidecar), receiver)| {
            let texel = compress(&Accumulator::from(light));
            let sample = ProbeSample {
                irradiance: texel.irradiance,
                direction: texel.direction,
                axis: texel.axis,
                room: -1,
            };
            (
                sample,
                super::xyz(receiver.attenuation),
                compress(&Accumulator::from(sidecar)),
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
