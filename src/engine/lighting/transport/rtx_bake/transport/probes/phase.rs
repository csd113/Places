//! Stream candidate lattices through one resident geometry classifier.

use std::sync::{Arc, atomic::AtomicBool};

use crate::engine::collision::WallAabb;
use crate::engine::level::LevelSurfaces;
use crate::engine::lighting::LevelLighting;
use crate::engine::lighting::probe_placement::placement_with_clearance;
use crate::engine::lighting::probes::MAX_PROBES;
use crate::engine::lighting::transport::{
    ProbePhaseBalance, probe_phase_candidates, rtx_bake::ProbePhaseReport,
};
use crate::engine::progress;

use super::super::{materials::MaterialGeometry, pipeline_and_acceleration, upload};
use super::{
    ACTIVATION_WORKGROUP_SIZE, ActivationCoverage, Instant, Ordering, Parameters, ProbeLattice,
    RtxBakeReport, SceneData, TransportScene, Usage, activation_report, buffer_binding, bytes,
    device, elapsed_ms, index, map_copies, pack_probe_clearance, probe_clearance_parameters,
    receivers_per_dispatch, vector,
};

struct PhaseGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    pipeline: wgpu::ComputePipeline,
    group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    candidates: wgpu::Buffer,
    rooms: wgpu::Buffer,
    counters: wgpu::Buffer,
    params: Parameters,
    count: u32,
    batch_size: u32,
    failed: Arc<AtomicBool>,
}

struct PhaseResult {
    rooms: Vec<u32>,
    counts: Vec<usize>,
}

pub(in crate::engine::lighting::transport) fn select(
    scene: &TransportScene,
    original: ProbeLattice,
    surfaces: &LevelSurfaces<'_>,
    lighting: &LevelLighting,
    walls: &[WallAabb],
    report: &mut RtxBakeReport,
) -> Result<(ProbeLattice, Vec<u32>), String> {
    let started = Instant::now();
    progress::check_cancelled()?;
    progress::stage("choosing irradiance probe phase on GPU");
    let gpu = PhaseGpu::new(scene, original.count(), report)?;
    let room_count = lighting.rooms().len();
    let authored_room =
        |position| placement_with_clearance(position, surfaces, lighting, walls, || true).0;
    let mut stage = ProbePhaseReport::default();
    let centered = gpu.evaluate(original, room_count, &authored_room, &mut stage)?;
    let baseline = centered
        .counts
        .iter()
        .map(|count| *count > 0)
        .collect::<Vec<_>>();
    let mut balance = ProbePhaseBalance::new(&baseline);
    stage.centered_rooms = balance.baseline_count;
    stage.selected_rooms = stage.centered_rooms;
    let mut chosen = (original, centered.rooms);
    if stage.centered_rooms != room_count {
        for (ordinal, candidate) in probe_phase_candidates(original).enumerate() {
            let PhaseResult { rooms, counts } =
                gpu.evaluate(candidate, room_count, &authored_room, &mut stage)?;
            if balance.improves(counts) {
                chosen = (candidate, rooms);
                stage.selected_phase = ordinal.saturating_add(1);
                stage.selected_rooms = balance.best_count;
            }
        }
    }
    stage.milliseconds = elapsed_ms(started);
    stage.applied = true;
    crate::engine::logging::info(format_args!(
        "[bake-probe-phase] evaluated={} selected={} centered_rooms={} selected_rooms={} gpu_rows={} gpu_near_checks={} gpu_outward_checks={}",
        stage.evaluated_phases,
        stage.selected_phase,
        stage.centered_rooms,
        stage.selected_rooms,
        stage.gpu_rows,
        stage.gpu_near_checks,
        stage.gpu_outward_checks,
    ));
    report.probe_phase = Some(stage);
    Ok(chosen)
}

impl PhaseGpu {
    fn new(
        scene: &TransportScene,
        count: usize,
        report: &mut RtxBakeReport,
    ) -> Result<Self, String> {
        if count == 0 || count > MAX_PROBES {
            return Err("GPU probe phase exceeds the lattice budget".into());
        }
        let batch_size = receivers_per_dispatch(report);
        let geometry = MaterialGeometry::new(scene, report)?;
        let mut packed = SceneData::default();
        let surfaces = packed.add_surface_triangles(scene)?;
        let mut params = Parameters {
            surfaces: [surfaces, 0, 0, 0],
            selected: probe_clearance_parameters(scene, false)?,
            ..Parameters::default()
        };
        pack_probe_clearance(&mut packed, scene, &geometry, &mut params)?;
        let (gpu, queue, failed) = device::open_device(report)?;
        let input_size = bytes::<[f32; 4]>(count);
        let room_bytes = bytes::<u32>(count);
        let counter_bytes = bytes::<u32>(8);
        device::check_storage(
            &gpu,
            "probe phase",
            &[
                ("scene", bytes::<[f32; 4]>(packed.0.len())),
                ("phase candidates", input_size),
                ("phase rooms", room_bytes),
                ("phase counters", counter_bytes),
            ],
            room_bytes.saturating_add(counter_bytes),
        )?;
        let (pipeline, acceleration) =
            pipeline_and_acceleration(&gpu, &queue, &geometry, "classify_probe_phase")?;
        let memory = gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let scene_buffer = upload(&gpu, "Probe phase scene", &packed.0, Usage::STORAGE);
        let candidates = device::storage(
            &gpu,
            input_size,
            "Probe phase candidates",
            Usage::STORAGE | Usage::COPY_DST,
        );
        let rooms = device::storage(
            &gpu,
            room_bytes,
            "Probe phase rooms",
            Usage::STORAGE | Usage::COPY_SRC,
        );
        let counters = device::storage(
            &gpu,
            counter_bytes,
            "Probe phase coverage",
            Usage::STORAGE | Usage::COPY_SRC | Usage::COPY_DST,
        );
        let uniforms = device::storage(
            &gpu,
            bytes::<Parameters>(1),
            "Probe phase parameters",
            Usage::UNIFORM | Usage::COPY_DST,
        );
        let group = gpu.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Probe phase classification"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: acceleration.as_binding(),
                },
                buffer_binding(2, &scene_buffer),
                buffer_binding(5, &uniforms),
                buffer_binding(6, &counters),
                buffer_binding(12, &candidates),
                buffer_binding(13, &rooms),
            ],
        });
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        Ok(Self {
            device: gpu,
            queue,
            pipeline,
            group,
            uniforms,
            candidates,
            rooms,
            counters,
            params,
            count: index(count)?,
            batch_size,
            failed,
        })
    }

    fn evaluate(
        &self,
        lattice: ProbeLattice,
        room_count: usize,
        authored_room: &impl Fn([f32; 3]) -> Option<usize>,
        stage: &mut ProbePhaseReport,
    ) -> Result<PhaseResult, String> {
        let mut inputs = Vec::with_capacity(lattice.count());
        let mut eligible = 0_u32;
        for row in 0..lattice.count() {
            if row.is_multiple_of(1024) {
                progress::check_cancelled()?;
            }
            let position = lattice.position(row);
            let room = if let Some(room) = authored_room(position) {
                eligible = eligible.saturating_add(1);
                index(room)?
                    .checked_add(1)
                    .ok_or("probe phase room index overflow")?
            } else {
                0
            };
            inputs.push(vector(position, f32::from_bits(room)));
        }
        self.dispatch(&inputs)?;
        let row_bytes = self.rooms.size();
        let (rooms, coverage) = map_copies(
            &self.device,
            &self.queue,
            &[
                (&self.rooms, row_bytes),
                (&self.counters, self.counters.size()),
            ],
            |mapped| phase_readback(mapped, row_bytes),
        )?;
        if self.failed.load(Ordering::Relaxed) {
            return Err("GPU device failed during probe phase selection".into());
        }
        let complete = activation_report(&coverage, self.count, eligible, false)?;
        let counts = count_rooms(&rooms, &inputs, room_count, complete.active_probes)?;
        stage.evaluated_phases = stage.evaluated_phases.saturating_add(1);
        stage.gpu_rows = stage.gpu_rows.saturating_add(u64::from(self.count));
        stage.gpu_near_checks = stage
            .gpu_near_checks
            .saturating_add(u64::from(complete.gpu_near_probes));
        stage.gpu_outward_checks = stage
            .gpu_outward_checks
            .saturating_add(u64::from(complete.gpu_outward_checks));
        Ok(PhaseResult { rooms, counts })
    }

    fn dispatch(&self, inputs: &[[f32; 4]]) -> Result<(), String> {
        if index(inputs.len())? != self.count {
            return Err("GPU probe phase input does not match the lattice".into());
        }
        progress::check_cancelled()?;
        let validation = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        self.queue
            .write_buffer(&self.candidates, 0, bytemuck::cast_slice(inputs));
        self.queue
            .write_buffer(&self.counters, 0, bytemuck::bytes_of(&[0_u32; 8]));
        let mut params = self.params;
        let cancel = progress::cancellation_flag();
        let mut submission_failed = false;
        for first in (0..self.count).step_by(usize::try_from(self.batch_size).unwrap_or(1024)) {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let batch = self.count.saturating_sub(first).min(self.batch_size);
            params.dispatch[0] = first;
            params.dispatch[1] = batch;
            params.recovery[3] = first;
            self.queue
                .write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&params));
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.group, &[]);
                pass.dispatch_workgroups(batch.div_ceil(ACTIVATION_WORKGROUP_SIZE), 1, 1);
            }
            if self.queue.submit([encoder.finish()]).is_none() {
                submission_failed = true;
                break;
            }
        }
        let validation_error = pollster::block_on(validation.pop());
        progress::check_cancelled()?;
        if let Some(error) = validation_error {
            return Err(error.to_string());
        }
        if submission_failed {
            return Err("GPU probe activation submission failed".into());
        }
        Ok(())
    }
}

fn phase_readback(
    mapped: &[u8],
    room_bytes: u64,
) -> Result<(Vec<u32>, ActivationCoverage), String> {
    let split = usize::try_from(room_bytes).map_err(|error| error.to_string())?;
    let (room_data, counter_data) = mapped
        .split_at_checked(split)
        .ok_or("GPU phase readback is incomplete")?;
    let rooms =
        bytemuck::try_cast_slice::<u8, u32>(room_data).map_err(|error| error.to_string())?;
    let counters = bytemuck::try_pod_read_unaligned::<[u32; 8]>(counter_data)
        .map_err(|error| error.to_string())?;
    Ok((
        rooms.to_vec(),
        ActivationCoverage {
            counters,
            milliseconds: 0.0,
        },
    ))
}

fn count_rooms(
    rooms: &[u32],
    candidates: &[[f32; 4]],
    room_count: usize,
    expected: usize,
) -> Result<Vec<usize>, String> {
    if rooms.len() != candidates.len() {
        return Err("GPU phase room readback does not match the lattice length".into());
    }
    let mut counts = vec![0_usize; room_count];
    let mut placed = 0_usize;
    for (&encoded, &[_, _, _, room_key]) in rooms.iter().zip(candidates) {
        if let Some(room) = encoded.checked_sub(1) {
            if encoded != room_key.to_bits() {
                return Err("GPU phase changed an authored room index".into());
            }
            let count = counts
                .get_mut(usize::try_from(room).map_err(|error| error.to_string())?)
                .ok_or("GPU phase returned an unknown room index")?;
            *count = count.saturating_add(1);
            placed = placed.saturating_add(1);
        }
    }
    if placed != expected {
        return Err("GPU phase room readback does not match coverage".into());
    }
    Ok(counts)
}
