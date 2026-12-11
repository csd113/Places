//! Two independent light layers share only their immutable geometric queries.
//! No transfer matrix survives a receiver: memory stays linear in texel count,
//! and each channel retains the reference sample/accumulation order.
use super::{
    Accumulator, AtomicBool, BOUNCE_GAIN, Chart, GatherAudit, GatherEvent, LightmapFailure,
    LightmapPatch, MAX_BOUNCE_RAYS, RadianceCache, ReceiverSet, SolveOptions, StageAudit,
    SurfaceCacheTarget, TransportReceiver, TransportScene, TransportSolution, TransportSolve,
    accumulate_surface_lobe, add, add_scaled, append_switchable_probe_field, attenuate, coverage,
    dot, hemisphere_axes, lattice_cell, parallel_map, record_gather, scale,
};

impl TransportScene {
    pub(super) fn solve_circuits(
        &self,
        charts: &[(LightmapPatch, Chart)],
        base_emitters: &[usize],
        circuits: &[(usize, Vec<usize>)],
        options: SolveOptions,
        cancel: Option<&AtomicBool>,
        bake_probes: bool,
    ) -> Result<TransportSolve, LightmapFailure> {
        let ((light_index, emitter), remaining) =
            circuits.split_first().ok_or(LightmapFailure::FillSize)?;
        let prepared = ReceiverSet::new(self, charts, cancel)?;
        let mut solved = self.solve_pair(
            charts,
            &prepared,
            true,
            base_emitters,
            *light_index,
            emitter,
            options,
            cancel,
            bake_probes,
        )?;
        // Two live energy layers at a time, independent of circuit count.
        for group in remaining.chunks(2) {
            let (first_light, first_emitters) = group.first().ok_or(LightmapFailure::FillSize)?;
            if let Some((second_light, second_emitters)) = group.get(1) {
                let next = self.solve_pair(
                    charts,
                    &prepared,
                    false,
                    first_emitters,
                    *second_light,
                    second_emitters,
                    options,
                    cancel,
                    bake_probes,
                )?;
                solved.append_circuit_pair(*first_light, next)?;
            } else {
                let mut probes = None;
                let layer = self.solve_prepared_pass(
                    charts,
                    &prepared,
                    first_emitters,
                    false,
                    options.taps_per_axis,
                    options.bounces,
                    options.gather_samples,
                    options.workers,
                    cancel,
                    &mut solved.solution.direct_rays,
                    &mut solved.solution.bounce_rays,
                    &mut solved.solution.cache_cells,
                    bake_probes.then_some(&mut probes),
                )?;
                append_switchable_probe_field(&mut solved.probes, *first_light, probes)?;
                solved.solution.switchable.push((*first_light, layer));
            }
        }
        Ok(solved)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "Paired solves share receivers and coordinates, with explicit independent emitter lists and probe policy."
    )]
    #[expect(
        clippy::indexing_slicing,
        reason = "The timing array has one slot for each of the two enumerated emitter lists."
    )]
    pub(super) fn solve_pair(
        &self,
        charts: &[(LightmapPatch, Chart)],
        prepared: &ReceiverSet,
        apply_fill: bool,
        base_emitters: &[usize],
        light_index: usize,
        emitter: &[usize],
        options: SolveOptions,
        cancel: Option<&AtomicBool>,
        bake_probes: bool,
    ) -> Result<TransportSolve, LightmapFailure> {
        let receivers = &prepared.receivers;
        let receiver_ms = if apply_fill {
            prepared.receiver_ms
        } else {
            0.0_f64
        };
        let mut direct_rays = 0usize;
        let mut direct_ms = [0.0_f64; 2];
        let mut layers = Vec::with_capacity(2);
        for (channel, emitters) in [base_emitters, emitter].into_iter().enumerate() {
            let direct_started = std::time::Instant::now();
            let (direct, rays) = coverage::direct_pass(
                self,
                charts,
                receivers,
                emitters,
                channel == 0 && apply_fill,
                options.taps_per_axis,
                options.workers,
                cancel,
            )?;
            direct_ms[channel] = direct_started.elapsed().as_secs_f64() * 1_000.0_f64;
            if direct.iter().any(|value| !value.is_finite()) {
                return Err(LightmapFailure::FillNonFinite);
            }
            StageAudit {
                charts,
                receivers,
                dump: channel == 0 && apply_fill,
            }
            .accumulators("direct", &direct);
            direct_rays = direct_rays.saturating_add(rays);
            layers.push(direct);
        }
        let [direct_base, direct_switch] = layers
            .try_into()
            .map_err(|_incomplete_layers: Vec<Vec<Accumulator>>| LightmapFailure::FillSize)?;
        let active = [
            self.paired_base_bounce_enabled(base_emitters, options.bounces, apply_fill),
            options.bounces > 0 && !emitter.is_empty(),
        ];
        let bounce_started = std::time::Instant::now();
        let (combined, bounce_rays, cache_cells) = self.bounce_pair_orders(
            charts,
            [base_emitters, emitter],
            prepared,
            [direct_base.clone(), direct_switch.clone()],
            options,
            active,
            apply_fill,
            cancel,
        )?;
        let bounce_ms = bounce_started.elapsed().as_secs_f64() * 1_000.0_f64;
        let [base_values, switch_values] = combined;
        if active[0] && apply_fill {
            StageAudit {
                charts,
                receivers,
                dump: true,
            }
            .accumulators("bounced", &base_values);
        }
        let mut probes = None;
        let base = self.finish_pass(
            charts,
            prepared,
            &direct_base,
            base_emitters,
            base_values,
            apply_fill,
            options,
            cancel,
            bake_probes.then_some(&mut probes),
            [receiver_ms, direct_ms[0], bounce_ms],
        )?;
        let mut switched_probes = None;
        let switchable = self.finish_pass(
            charts,
            prepared,
            &direct_switch,
            emitter,
            switch_values,
            false,
            options,
            cancel,
            bake_probes.then_some(&mut switched_probes),
            [0.0_f64, direct_ms[1], 0.0_f64],
        )?;
        append_switchable_probe_field(&mut probes, light_index, switched_probes)?;
        Ok(TransportSolve {
            solution: TransportSolution {
                charts: base,
                switchable: vec![(light_index, switchable)],
                direct_rays,
                bounce_rays,
                cache_cells,
            },
            probes,
        })
    }

    fn paired_base_bounce_enabled(&self, emitters: &[usize], bounces: u8, global: bool) -> bool {
        bounces > 0
            && (!emitters.is_empty()
                || (global
                    && (!self.global_lights.is_empty()
                        || self.sky_radiance.iter().any(|channel| *channel > 0.0))))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "The paired order loop owns both light layers and borrows their immutable shared geometry and cancellation."
    )]
    fn bounce_pair_orders(
        &self,
        charts: &[(LightmapPatch, Chart)],
        emitters: [&[usize]; 2],
        prepared: &ReceiverSet,
        mut combined: [Vec<Accumulator>; 2],
        options: SolveOptions,
        active: [bool; 2],
        apply_fill: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<([Vec<Accumulator>; 2], usize, usize), LightmapFailure> {
        if !active.iter().any(|channel| *channel) {
            return Ok((combined, 0, 0));
        }
        let receivers = &prepared.receivers;
        let cache = prepared.cache(self, charts);
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if super::rtx_bake::full_transport_requested() {
            return self.bounce_pair_rtx(
                (receivers, cache),
                emitters,
                combined,
                options,
                active,
                apply_fill,
                cancel,
            );
        }
        let mut previous = combined.each_ref().map(|layer| {
            layer
                .iter()
                .map(|value| value.surface_light)
                .collect::<Vec<_>>()
        });
        for order in 0..options.bounces {
            let order_started = std::time::Instant::now();
            crate::engine::logging::info(format_args!(
                "[transport-progress] shared_layers=2 diffuse_order={}/{} receivers={} samples={} workers={}",
                order.saturating_add(1),
                options.bounces,
                receivers.len(),
                options.gather_samples,
                options.workers
            ));
            let gained = self.bounce_pair_pass(
                receivers,
                [&previous[0], &previous[1]],
                emitters,
                cache,
                options,
                order,
                active,
                apply_fill,
                cancel,
            )?;
            let gather_ms = order_started.elapsed().as_secs_f64() * 1_000.0_f64;
            let accumulation_started = std::time::Instant::now();
            for (channel, ((combined_layer, prior_layer), enabled)) in combined
                .iter_mut()
                .zip(&mut previous)
                .zip(active)
                .enumerate()
            {
                if !enabled {
                    continue;
                }
                #[allow(
                    clippy::indexing_slicing,
                    reason = "The zip enumerates two layers and every per-receiver gain contains exactly those two lanes."
                )]
                let layer_gains = || gained.iter().map(|gain| &gain[channel]);
                for ((total, prior_gain), gain) in combined_layer
                    .iter_mut()
                    .zip(prior_layer)
                    .zip(layer_gains())
                {
                    add_scaled(total, gain, 1.0);
                    *prior_gain = gain.surface_light;
                }
                if combined_layer
                    .iter()
                    .chain(layer_gains())
                    .any(|value| !value.is_finite())
                {
                    return Err(LightmapFailure::FillNonFinite);
                }
            }
            crate::engine::logging::info(format_args!(
                "[transport-order] shared_layers=2 order={order} gather_ms={gather_ms:.3} accumulation_ms={:.3}",
                accumulation_started.elapsed().as_secs_f64() * 1_000.0_f64
            ));
        }
        let geometric_samples = receivers
            .len()
            .saturating_mul(options.gather_samples)
            .saturating_mul(usize::from(options.bounces));
        let logical_samples = geometric_samples.saturating_mul(
            active
                .into_iter()
                .filter(|channel_active| *channel_active)
                .count(),
        );
        crate::engine::logging::info(format_args!(
            "[transport-work] shared_layers=2 logical_gather_samples={logical_samples} geometric_gather_samples={geometric_samples}"
        ));
        Ok((combined, logical_samples, cache.occupied_cells()))
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[expect(
        clippy::too_many_arguments,
        reason = "Independent light layers share receiver geometry and explicit solve budget, cancellation and source ownership."
    )]
    fn bounce_pair_rtx(
        &self,
        (receivers, cache): (&[TransportReceiver], &RadianceCache),
        emitters: [&[usize]; 2],
        mut combined: [Vec<Accumulator>; 2],
        options: SolveOptions,
        active: [bool; 2],
        apply_fill: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<([Vec<Accumulator>; 2], usize, usize), LightmapFailure> {
        use super::rtx_bake;
        if active == [true, true]
            && rtx_bake::full_transport_required()
            && let Some(mut report) = rtx_bake::request()
        {
            let input = rtx_bake::transport::DiffuseInput {
                scene: self,
                receivers,
                emitters: emitters[0],
                cache,
                options,
                global: apply_fill,
                cancel,
            };
            match rtx_bake::transport::diffuse(
                &input,
                &mut report,
                &mut combined,
                Some(emitters[1]),
            ) {
                Ok(Some(stats)) => {
                    let rays = stats.receiver_rays;
                    report.diffuse.push(stats);
                    rtx_bake::record(report);
                    return Ok((combined, rays, cache.occupied_cells()));
                }
                Ok(None) => {} // Paired capacity refused before either destination was touched.
                Err(reason) => {
                    if cancel.is_some_and(|flag| flag.load(super::Ordering::Relaxed)) {
                        return Err(LightmapFailure::FillSize);
                    }
                    report
                        .diffuse_fallbacks
                        .push(format!("paired diffuse transport: {reason}"));
                    rtx_bake::record(report);
                    return Err(LightmapFailure::RtxRequired);
                }
            }
        }
        let mut rays = 0_usize;
        for (channel, ((layer, emitter), enabled)) in
            combined.iter_mut().zip(emitters).zip(active).enumerate()
        {
            if enabled {
                let (solved, count, _) = self.bounce_orders(
                    receivers,
                    emitter,
                    cache,
                    std::mem::take(layer),
                    options,
                    channel == 0 && apply_fill,
                    cancel,
                )?;
                *layer = solved;
                rays = rays.saturating_add(count);
            }
        }
        Ok((combined, rays, cache.occupied_cells()))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Two previous fields and their independent emitter lists share one geometry pass and cancellation boundary."
    )]
    #[expect(
        clippy::indexing_slicing,
        reason = "The worker index comes from the receiver count, hits carry valid triangle IDs, and the per-hit loop indexes two fixed lanes with 0..2."
    )]
    fn bounce_pair_pass(
        &self,
        receivers: &[TransportReceiver],
        values: [&[[f32; 3]]; 2],
        emitters: [&[usize]; 2],
        cache: &RadianceCache,
        options: SolveOptions,
        order: u8,
        active: [bool; 2],
        apply_fill: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<[Accumulator; 2]>, LightmapFailure> {
        let count = options.gather_samples.clamp(1, MAX_BOUNCE_RAYS);
        let inverse_count = 1.0 / f32::from(u16::try_from(count).unwrap_or(u16::MAX));
        let audit = super::diagnostics::enabled().then(GatherAudit::default);
        crate::engine::progress::stage(format!(
            "shared bounce {}/{}",
            order.saturating_add(1),
            options.bounces
        ));
        let directions = super::hemisphere_sequence(count, order);
        let sampled = parallel_map(receivers.len(), options.workers, cancel, |index| {
            let receiver = &receivers[index];
            let geometric_normal = self
                .triangles
                .get(usize::try_from(receiver.surface).unwrap_or(usize::MAX))
                .map_or(receiver.normal, |triangle| triangle.normal);
            let mut result = [Accumulator::default(); 2];
            let axes = hemisphere_axes(receiver.normal);
            let rotation = super::surface_gather_rotation(receiver.position, order);
            for local in &directions {
                let sample_weight = inverse_count / local[2];
                let direction = super::gather_direction(receiver.normal, axes, *local, rotation);
                if dot(direction, geometric_normal) <= 0.0 {
                    record_gather(audit.as_ref(), GatherEvent::Horizon);
                    continue;
                }
                record_gather(audit.as_ref(), GatherEvent::Traced);
                let (nearest_hit, throughput) =
                    self.intersect_transport(receiver.ray_origin, direction);
                let Some((distance, surface)) = nearest_hit else {
                    record_gather(audit.as_ref(), GatherEvent::Escaped);
                    if active[0]
                        && apply_fill
                        && order == 0
                        && self.sky_radiance.iter().any(|channel| *channel > 0.0)
                    {
                        let weight = self
                            .sky_radiance
                            .map(|radiance| radiance * sample_weight * BOUNCE_GAIN);
                        accumulate_surface_lobe(
                            &mut result[0],
                            attenuate(scale(weight, throughput), receiver.attenuation),
                            direction,
                            receiver.normal,
                        );
                    }
                    continue;
                };
                let triangle = &self.triangles[surface];
                record_gather(audit.as_ref(), GatherEvent::Hit);
                if dot(direction, triangle.normal) >= 0.0 {
                    record_gather(audit.as_ref(), GatherEvent::Backface);
                    continue;
                }
                let hit_position = add(receiver.ray_origin, scale(direction, distance));
                let stencil = (order > 0).then(|| {
                    self.reflected_stencil(hit_position, surface, receivers, cache, audit.as_ref())
                });
                let mut any_radiance = false;
                for channel in 0..2 {
                    if !active[channel] {
                        continue;
                    }
                    let radiance = stencil.as_ref().map_or_else(
                        || {
                            self.reflected_direct_at(
                                hit_position,
                                surface,
                                emitters[channel],
                                channel == 0 && apply_fill,
                                options.taps_per_axis,
                            )
                        },
                        |cached_stencil| cached_stencil.sample(values[channel]),
                    );
                    any_radiance |= radiance.iter().any(|value| *value > 0.0);
                    let weight = scale(
                        scale(attenuate(triangle.albedo, radiance), sample_weight),
                        BOUNCE_GAIN,
                    );
                    accumulate_surface_lobe(
                        &mut result[channel],
                        attenuate(scale(weight, throughput), receiver.attenuation),
                        direction,
                        receiver.normal,
                    );
                }
                if !any_radiance {
                    record_gather(audit.as_ref(), GatherEvent::ZeroRadiance);
                }
            }
            result
        })?;
        if let Some(counters) = audit {
            counters.report(
                order,
                active.into_iter().filter(|enabled| *enabled).count(),
                receivers.len().saturating_mul(count),
            );
        }
        Ok(sampled)
    }
}

/// At most eight trilinear representatives, or one nearest visible fallback.
/// Only indices/weights are shared; radiance stays in independent layer buffers.
#[derive(Default)]
pub(super) struct SurfaceStencil {
    entries: [(usize, f32); 8],
    len: usize,
    inverse: f32,
    fallback: bool,
}

impl SurfaceStencil {
    pub(super) fn push(&mut self, receiver: usize, weight: f32) {
        if let Some(entry) = self.entries.get_mut(self.len) {
            *entry = (receiver, weight);
            self.len = self.len.saturating_add(1);
            self.inverse = 1.0;
        }
    }

    pub(super) fn retain(&mut self, mut accept: impl FnMut(usize) -> bool) {
        let mut kept = 0_usize;
        let mut weight_sum = 0.0;
        #[allow(
            clippy::indexing_slicing,
            reason = "The populated stencil prefix fits the backing array, and in-place stable compaction never writes ahead of the read index."
        )]
        for index in 0..self.len {
            let (receiver, weight) = self.entries[index];
            if accept(receiver) {
                self.entries[kept] = (receiver, weight);
                kept = kept.saturating_add(1);
                weight_sum += weight;
            }
        }
        self.len = kept;
        self.inverse = if weight_sum > 0.0 {
            1.0 / weight_sum
        } else {
            0.0
        };
    }
    pub(super) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(super) const fn is_fallback(&self) -> bool {
        self.fallback
    }

    pub(super) fn sample(&self, values: &[[f32; 3]]) -> [f32; 3] {
        if self.fallback {
            return values.get(self.entries[0].0).copied().unwrap_or([0.0; 3]);
        }
        let mut light = [0.0; 3];
        for (index, weight) in self.entries.iter().take(self.len) {
            let Some(value) = values.get(*index) else {
                continue;
            };
            for (slot, channel) in light.iter_mut().zip(value) {
                *slot += channel * weight;
            }
        }
        for channel in &mut light {
            *channel *= self.inverse;
        }
        light
    }

    pub(super) fn sample_accumulators(&self, values: &[Accumulator]) -> Accumulator {
        let mut total = Accumulator::default();
        for &(index, weight) in self.entries.iter().take(self.len) {
            if let Some(value) = values.get(index) {
                add_scaled(&mut total, value, weight * self.inverse);
            }
        }
        total
    }
}

impl RadianceCache {
    pub(super) fn surface_stencil(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        surface: usize,
        receivers: &[TransportReceiver],
        audit: Option<&GatherAudit>,
    ) -> SurfaceStencil {
        if let Some(stencil) = self
            .surface
            .as_ref()
            .and_then(|cache| cache.stencil(scene, point, surface, receivers))
        {
            return stencil;
        }
        // Select once per hit. Normal compilation must not test optional
        // diagnostic state for every cell, candidate and connectivity ray.
        if audit.is_some() {
            self.surface_stencil_inner::<true>(scene, point, surface, receivers, audit)
        } else {
            self.surface_stencil_inner::<false>(scene, point, surface, receivers, None)
        }
    }

    fn surface_stencil_inner<const AUDIT: bool>(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        surface: usize,
        receivers: &[TransportReceiver],
        audit: Option<&GatherAudit>,
    ) -> SurfaceStencil {
        let mut stencil = SurfaceStencil::default();
        if self.cells.is_empty() || !point.iter().all(|value| value.is_finite()) {
            return stencil;
        }
        let Some(target) = SurfaceCacheTarget::new(scene, surface, point) else {
            return stencil;
        };
        let coordinate = |point_axis, min_axis| (point_axis - min_axis) / self.cell - 0.5;
        let coords = [
            coordinate(point[0], self.min[0]),
            coordinate(point[1], self.min[1]),
            coordinate(point[2], self.min[2]),
        ];
        let base = coords.map(f32::floor);
        let frac = [
            (coords[0] - base[0]).clamp(0.0, 1.0),
            (coords[1] - base[1]).clamp(0.0, 1.0),
            (coords[2] - base[2]).clamp(0.0, 1.0),
        ];
        let mut weight_sum = 0.0;
        for dz in 0_i16..2_i16 {
            for dy in 0_i16..2_i16 {
                for dx in 0_i16..2_i16 {
                    let weight = (if dx == 0_i16 { 1.0 - frac[0] } else { frac[0] })
                        * (if dy == 0_i16 { 1.0 - frac[1] } else { frac[1] })
                        * (if dz == 0_i16 { 1.0 - frac[2] } else { frac[2] });
                    if weight <= 0.0 {
                        continue;
                    }
                    let Some(cell) = lattice_cell(
                        [
                            base[0] + f32::from(dx),
                            base[1] + f32::from(dy),
                            base[2] + f32::from(dz),
                        ],
                        self.dims,
                    ) else {
                        continue;
                    };
                    let Some(receiver) = self
                        .representative_at_audited::<AUDIT>(scene, cell, target, receivers, audit)
                    else {
                        continue;
                    };
                    weight_sum += weight;
                    stencil.push(receiver, weight);
                }
            }
        }
        if weight_sum > 0.0 {
            stencil.inverse = 1.0 / weight_sum;
        } else if let Some(receiver) =
            self.nearest_stencil_receiver::<AUDIT>(scene, target, base, receivers, audit)
        {
            stencil.entries[0] = (receiver, 1.0);
            stencil.len = 1;
            stencil.inverse = 1.0;
            stencil.fallback = true;
        }
        stencil
    }

    fn nearest_stencil_receiver<const AUDIT: bool>(
        &self,
        scene: &TransportScene,
        target: SurfaceCacheTarget<'_>,
        base: [f32; 3],
        receivers: &[TransportReceiver],
        audit: Option<&GatherAudit>,
    ) -> Option<usize> {
        let mut best: Option<(i16, usize)> = None;
        for dz in -2_i16..=2 {
            for dy in -2_i16..=2 {
                for dx in -2_i16..=2 {
                    let distance = dx.abs().saturating_add(dy.abs()).saturating_add(dz.abs());
                    if best.is_some_and(|(current, _)| distance >= current) {
                        continue;
                    }
                    let Some(cell) = lattice_cell(
                        [
                            base[0] + f32::from(dx),
                            base[1] + f32::from(dy),
                            base[2] + f32::from(dz),
                        ],
                        self.dims,
                    ) else {
                        continue;
                    };
                    if let Some(receiver) = self
                        .representative_at_audited::<AUDIT>(scene, cell, target, receivers, audit)
                    {
                        best = Some((distance, receiver));
                    }
                }
            }
        }
        best.map(|(_, receiver)| receiver)
    }
}

impl TransportSolve {
    fn append_circuit_pair(
        &mut self,
        first_light: usize,
        mut next: Self,
    ) -> Result<(), LightmapFailure> {
        // A temporary pair's first field is its first circuit. Move its two
        // independent probe planes and chart layers into authored circuit order.
        let second_planes = next
            .probes
            .as_mut()
            .map_or_default(|field| std::mem::take(&mut field.switchable_indirect));
        append_switchable_probe_field(&mut self.probes, first_light, next.probes)?;
        if let Some(field) = self.probes.as_mut() {
            field.switchable_indirect.extend(second_planes);
            field
                .validate_switchable_indirect()
                .map_err(|_invalid| LightmapFailure::FillNonFinite)?;
        }
        self.solution
            .switchable
            .push((first_light, next.solution.charts));
        self.solution.switchable.extend(next.solution.switchable);
        self.solution.direct_rays = self
            .solution
            .direct_rays
            .saturating_add(next.solution.direct_rays);
        self.solution.bounce_rays = self
            .solution
            .bounce_rays
            .saturating_add(next.solution.bounce_rays);
        Ok(())
    }
}
