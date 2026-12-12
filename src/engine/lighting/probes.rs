//! The prepared irradiance field moving objects sample at runtime.
//!
//! A level's static surfaces carry their light in the lightmap atlas; a moving
//! object cannot sample a texture that is only correct for the point it was
//! baked at, so the compiler also solves a coarse 3D field of irradiance probes
//! over the mapped world. The player interpolates that prepared field at an
//! object's position. Candidate visibility uses spatially indexed compiled
//! solids; gameplay never rebakes light or rebuilds scene geometry.
//!
//! Each probe stores the same compact linear HDR values a lightmap texel
//! stores (an irradiance mean, the vector sum of the per-channel first moments
//! and the reserved axis pair), plus the room it belongs to. Runtime blends
//! valid probes within two cells, restricted by the consumer's air-volume and
//! compiled-geometry visibility checks. Missing samples request an explicit environment
//! fallback; valid dark samples are never brightened.
//!
//! Probes are baked from the same transport solve as the lightmap atlas: air
//! points receive every visible emitter's direct contribution plus one
//! ray-traced diffuse gather against the solved static surfaces, so a room's
//! brightness, colour and directional character reach a character exactly as
//! they reach the walls.

use crate::engine::lighting::lightmap::LightmapTexel;

/// Magic of the compiled probe-field record.
pub const PROBE_FIELD_MAGIC: [u8; 4] = *b"PPF1";

/// Current pre-release probe field record version; superseded layouts require recompilation.
pub const PROBE_FIELD_RECORD_VERSION: u16 = 1;

/// Maximum globally stable local sources evaluated live for prepared entities.
pub const MAX_RUNTIME_PROBE_LIGHTS: usize = 8;

/// Independent switchable atlas groups admitted by the prepared field.
pub const MAX_SWITCHABLE_PROBE_GROUPS: usize = 4;

/// Preferred probe spacing, in metres.
pub const PROBE_SPACING_M: f32 = 1.5;

/// Cap on probe cells per axis.
pub const MAX_PROBE_CELLS: usize = 64;

/// Cap on the total probe count.
pub const MAX_PROBES: usize = 1 << 18;

/// Largest accepted serialized probe field, in bytes.
pub const MAX_PROBE_FIELD_BYTES: u64 = 256 * 1024 * 1024;

/// Largest supported linear channel, matching the static RGBA16F atlas range.
///
/// This is a rejection bound, not a clamp or display brightness limit. PPF1
/// retains accepted f32 coefficients without quantizing them to half floats.
pub const MAX_PROBE_IRRADIANCE: f32 = 65_504.0;

/// One prepared irradiance probe.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProbeSample {
    /// Isotropic irradiance mean, linear HDR.
    pub irradiance: [f32; 3],
    /// Vector sum of the per-channel first moments, linear HDR, signed.
    pub direction: [f32; 3],
    /// Reserved: writers store `[0.5, 0.5]`, consumers ignore it.
    pub axis: [f32; 2],
    /// Owning room index, or `-1` for a probe in no room (never sampled).
    pub room: i32,
}

impl ProbeSample {
    /// True when this probe belongs to a room and can be sampled.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.room >= 0 && self.validate().is_ok()
    }

    /// The probe's stored values as a lightmap texel.
    #[must_use]
    pub const fn texel(self) -> LightmapTexel {
        LightmapTexel {
            irradiance: self.irradiance,
            direction: self.direction,
            axis: self.axis,
        }
    }
}

/// One contribution to an explicitly requested runtime lighting trace.
#[derive(Clone, Copy, Debug)]
pub struct ProbeContribution {
    pub id: usize,
    pub world_position: [f32; 3],
    pub distance_m: f64,
    pub weight: f64,
    pub probe: ProbeSample,
}

/// Direct energy already present in the combined field, from the selected
/// static lamps the runtime evaluates at the moving receiver instead.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeDirectField {
    /// Original indices in `LevelLighting::lights`, in increasing order.
    /// Empty when the spatial field has no always-on sources to replace.
    pub light_indices: Vec<u32>,
    /// Mean and signed moment for every combined probe, with identical order.
    pub probes: Vec<LightmapTexel>,
}

/// Reflected surface radiance from one switchable atlas group, without direct,
/// global, sky or baseline fill. Indices align with the base probe lattice.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeSwitchableField {
    /// Representative compiled light index for the shared switch group.
    pub light_index: u32,
    pub probes: Vec<LightmapTexel>,
}

/// Whether the representative source of a prepared probe group is active.
pub(crate) fn probe_light_enabled(lighting: &super::LevelLighting, index: u32) -> bool {
    usize::try_from(index)
        .ok()
        .and_then(|id| lighting.lights().get(id))
        .is_some_and(super::BakedLight::is_active)
}

/// One prepared probe field: a uniform grid over the mapped world.
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeField {
    /// World position of the grid's lower boundary. Probe centres are
    /// `min + (index + 0.5) * cell_m`, in metres.
    pub min: [f32; 3],
    /// Cell edge, in metres.
    pub cell_m: f32,
    /// Grid dimensions in probes.
    pub dims: [u32; 3],
    /// Probes, `x` fastest then `y` then `z`.
    pub probes: Vec<ProbeSample>,
    /// Absent in combined-only fields. Never includes switchable
    /// lights; a newly solved field with no selected sources stores zeroes.
    pub local_direct: Option<ProbeDirectField>,
    /// Prepared switched bounce. Empty when there are no switchable sources.
    pub switchable_indirect: Vec<ProbeSwitchableField>,
}

/// Centre of one lattice axis with the same rounding for baking and sampling.
#[expect(
    clippy::suboptimal_flops,
    reason = "Separate multiply and add preserve the baked centres used for room labels and exact sample hits."
)]
pub(super) const fn lattice_axis_centre(min: f32, index: f32, cell: f32) -> f32 {
    min + (index + 0.5) * cell
}

/// The serialized field stores x fastest, followed by y and z.
fn probe_index([x, y, z]: [usize; 3], [nx, ny, nz]: [usize; 3]) -> Option<usize> {
    if x >= nx || y >= ny || z >= nz {
        return None;
    }
    z.checked_mul(ny)?
        .checked_add(y)?
        .checked_mul(nx)?
        .checked_add(x)
}

#[expect(
    clippy::suboptimal_flops,
    reason = "Round the weighted coefficient before adding it in candidate order."
)]
const fn accumulate_coefficient(total: &mut f64, weight: f64, coefficient: f64) {
    *total += weight * coefficient;
}

impl ProbeField {
    /// The stable source IDs whose baked direct energy is replaced at runtime.
    #[must_use]
    pub fn runtime_direct_lights(&self) -> &[u32] {
        self.local_direct
            .as_ref()
            .map_or(&[], |direct| direct.light_indices.as_slice())
    }

    /// The actual world-space centre of one serialized lattice slot.
    #[must_use]
    pub fn probe_position(&self, id: usize) -> Option<[f32; 3]> {
        if !self.is_consistent() || id >= self.probes.len() {
            return None;
        }
        let [nx, ny, _] = self.dims_usize();
        let coordinates = [
            id.checked_rem(nx)?,
            id.checked_div(nx)?.checked_rem(ny)?,
            id.checked_div(nx)?.checked_div(ny)?,
        ];
        let mut indices = [0.0_f32; 3];
        for (index, coordinate) in indices.iter_mut().zip(coordinates) {
            *index = f32::from(u16::try_from(coordinate).ok()?);
        }
        let position = std::array::from_fn(|axis| {
            lattice_axis_centre(
                self.min.get(axis).copied().unwrap_or(0.0),
                indices.get(axis).copied().unwrap_or(0.0),
                self.cell_m,
            )
        });
        position
            .iter()
            .all(|value| value.is_finite())
            .then_some(position)
    }

    /// Probes per axis as `usize`.
    #[must_use]
    pub fn dims_usize(&self) -> [usize; 3] {
        [
            usize::try_from(self.dims[0]).unwrap_or(0),
            usize::try_from(self.dims[1]).unwrap_or(0),
            usize::try_from(self.dims[2]).unwrap_or(0),
        ]
    }

    /// True when the buffer matches the declared dimensions.
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        let dims = self.dims_usize();
        dims.iter().all(|value| *value > 0)
            && dims
                .iter()
                .try_fold(1usize, |total, value| total.checked_mul(*value))
                .is_some_and(|expected| self.probes.len() == expected)
    }

    /// Counts and world extent, for the developer report.
    #[must_use]
    pub fn summary(&self) -> (usize, usize) {
        let valid = self.probes.iter().filter(|probe| probe.is_valid()).count();
        (self.probes.len(), valid)
    }

    /// Labels every probe with the room it occupies.
    ///
    /// `room_of` returns the room containing a world position, or `None` for a
    /// position in no room or inside solid geometry. An unlabelled probe is
    /// never sampled, so a probe baked in a wall or outside the level cannot
    /// leak its values to a moving object.
    pub fn assign_rooms<F>(&mut self, room_of: F)
    where
        F: Fn([f32; 3]) -> Option<usize>,
    {
        self.assign_rooms_by_index(|_, position| room_of(position));
    }

    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "Indices come from u32 dimensions. Serialized axes are capped at 64 and convert exactly; a larger programmatically constructed field retains its finite rounded f32 world coordinates."
    )]
    pub(crate) fn assign_rooms_by_index<F>(&mut self, room_of: F)
    where
        F: Fn(usize, [f32; 3]) -> Option<usize>,
    {
        if !self.is_consistent() {
            return;
        }
        let dims = self.dims_usize();
        for z in 0..dims[2] {
            for y in 0..dims[1] {
                for x in 0..dims[0] {
                    let Some(index) = probe_index([x, y, z], dims) else {
                        continue;
                    };
                    let position = [
                        lattice_axis_centre(self.min[0], x as f32, self.cell_m),
                        lattice_axis_centre(self.min[1], y as f32, self.cell_m),
                        lattice_axis_centre(self.min[2], z as f32, self.cell_m),
                    ];
                    if let Some(probe) = self.probes.get_mut(index) {
                        probe.room = room_of(index, position)
                            .map_or(-1_i32, |room| i32::try_from(room).unwrap_or(i32::MAX));
                    }
                }
            }
        }
    }

    /// The probe at a lattice position, if inside the grid.
    #[must_use]
    pub fn probe(&self, x: usize, y: usize, z: usize) -> Option<ProbeSample> {
        let index = probe_index([x, y, z], self.dims_usize())?;
        self.probes.get(index).copied()
    }

    /// The interpolated field at a world position, restricted to `room`.
    ///
    /// Compact Shepard weights `(1 - distance / 2)^2 / distance^2`, in
    /// lattice units, blend valid probes within two cells. Weights vanish at
    /// the support boundary, including across sparse grid cells. An exact
    /// centre reads that probe alone. No probe of another room is used.
    /// `None` requests the caller's environment fallback.
    #[must_use]
    pub fn sample(&self, position: [f32; 3], room: Option<usize>) -> Option<LightmapTexel> {
        self.sample_filtered(position, room, |_| true)
    }

    /// Samples with the caller's existing region metadata, without changing
    /// the serialized field or relabelling compiler-owned room indices.
    #[must_use]
    pub fn sample_filtered<F>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        accept: F,
    ) -> Option<LightmapTexel>
    where
        F: Fn([f32; 3]) -> bool,
    {
        self.sample_filtered_with_rooms(position, room, |p, _| accept(p))
    }

    /// Samples with both the compiler-owned room label and probe position.
    /// Cross-room callers can verify ownership before accepting a neighbour.
    #[must_use]
    pub fn sample_filtered_with_rooms<F>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        accept: F,
    ) -> Option<LightmapTexel>
    where
        F: Fn([f32; 3], i32) -> bool,
    {
        let mut energy = [0.0_f64; 3];
        let mut moment = [0.0_f64; 3];
        let sum = self.visit_candidates(position, room, accept, |_, _, probe, weight| {
            for ((energy_slot, moment_slot), (irradiance, direction)) in energy
                .iter_mut()
                .zip(&mut moment)
                .zip(probe.irradiance.into_iter().zip(probe.direction))
            {
                accumulate_coefficient(energy_slot, weight, f64::from(irradiance));
                accumulate_coefficient(moment_slot, weight, f64::from(direction));
            }
        })?;
        if sum <= 0.0_f64 {
            return None;
        }
        // A normalized convex combination of validated f32 values fits f32.
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "A normalized convex combination of validated f32 values fits f32."
        )]
        let texel = LightmapTexel {
            irradiance: energy.map(|v| (v / sum) as f32),
            direction: moment.map(|v| (v / sum) as f32),
            axis: [0.5; 2],
        };
        Some(texel)
    }

    /// Same visibility and weights as the combined field, with selected local
    /// direct coefficients removed before the nonlinear normal reconstruction.
    /// Global light, indirect transport, supported fill and unselected sources
    /// remain prepared. Legacy fields retain their complete combined lighting.
    #[must_use]
    pub fn sample_nonlocal_filtered_with_rooms<F>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        accept: F,
    ) -> Option<LightmapTexel>
    where
        F: Fn([f32; 3], i32) -> bool,
    {
        let Some(direct) = &self.local_direct else {
            return self.sample_filtered_with_rooms(position, room, accept);
        };
        if direct.probes.len() != self.probes.len() {
            return None;
        }
        let mut energy = [0.0_f64; 3];
        let mut moment = [0.0_f64; 3];
        let sum = self.visit_candidates(position, room, accept, |id, _, probe, weight| {
            if let Some(local) = direct.probes.get(id) {
                for (
                    ((energy_slot, moment_slot), (irradiance, direction)),
                    (direct_energy, direct_moment),
                ) in energy
                    .iter_mut()
                    .zip(&mut moment)
                    .zip(probe.irradiance.into_iter().zip(probe.direction))
                    .zip(local.irradiance.into_iter().zip(local.direction))
                {
                    accumulate_coefficient(
                        energy_slot,
                        weight,
                        f64::from(irradiance) - f64::from(direct_energy),
                    );
                    accumulate_coefficient(
                        moment_slot,
                        weight,
                        f64::from(direction) - f64::from(direct_moment),
                    );
                }
            }
        })?;
        if sum <= 0.0_f64 {
            return None;
        }
        // Both stored fields are validated; f64 subtraction preserves their
        // residual and only f32 rounding at an exactly zero tail can be negative.
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "Validated HDR coefficients form a bounded convex residual; convert once after f64 accumulation."
        )]
        let texel = LightmapTexel {
            irradiance: energy.map(|value| (value / sum).max(0.0) as f32),
            direction: moment.map(|value| (value / sum) as f32),
            axis: [0.5; 2],
        };
        Some(texel)
    }

    /// Combined centre coefficients plus currently enabled switched bounce.
    #[must_use]
    pub fn sample_with_switchable_indirect<F, G>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        enabled: F,
        accept: G,
    ) -> Option<LightmapTexel>
    where
        F: Fn(u32) -> bool,
        G: Fn([f32; 3], i32) -> bool,
    {
        if self.switchable_indirect.is_empty() {
            return self.sample_filtered_with_rooms(position, room, accept);
        }
        self.sample_live_coefficients(position, room, false, enabled, accept)
    }

    /// Residual coefficients plus enabled switched bounce; selected direct
    /// sources remain evaluated once at the actual moving surface.
    #[must_use]
    pub fn sample_nonlocal_with_switchable_indirect<F, G>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        enabled: F,
        accept: G,
    ) -> Option<LightmapTexel>
    where
        F: Fn(u32) -> bool,
        G: Fn([f32; 3], i32) -> bool,
    {
        if self.switchable_indirect.is_empty() {
            return self.sample_nonlocal_filtered_with_rooms(position, room, accept);
        }
        self.sample_live_coefficients(position, room, true, enabled, accept)
    }

    fn sample_live_coefficients<F, G>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        replace_local_direct: bool,
        enabled: F,
        accept: G,
    ) -> Option<LightmapTexel>
    where
        F: Fn(u32) -> bool,
        G: Fn([f32; 3], i32) -> bool,
    {
        let mut energy = [0.0_f64; 3];
        let mut moment = [0.0_f64; 3];
        let sum = self.visit_candidates(position, room, accept, |id, _, probe, weight| {
            let local = self
                .local_direct
                .as_ref()
                .filter(|_| replace_local_direct)
                .and_then(|direct| direct.probes.get(id));
            let local_energy = local.map_or([0.0; 3], |value| value.irradiance);
            let local_moment = local.map_or([0.0; 3], |value| value.direction);
            for (
                ((energy_slot, moment_slot), (irradiance, direction)),
                (direct_energy, direct_moment),
            ) in energy
                .iter_mut()
                .zip(&mut moment)
                .zip(probe.irradiance.into_iter().zip(probe.direction))
                .zip(local_energy.into_iter().zip(local_moment))
            {
                accumulate_coefficient(
                    energy_slot,
                    weight,
                    f64::from(irradiance) - f64::from(direct_energy),
                );
                accumulate_coefficient(
                    moment_slot,
                    weight,
                    f64::from(direction) - f64::from(direct_moment),
                );
            }
            for plane in &self.switchable_indirect {
                if enabled(plane.light_index)
                    && let Some(value) = plane.probes.get(id)
                {
                    for ((energy_slot, moment_slot), (irradiance, direction)) in energy
                        .iter_mut()
                        .zip(&mut moment)
                        .zip(value.irradiance.into_iter().zip(value.direction))
                    {
                        accumulate_coefficient(energy_slot, weight, f64::from(irradiance));
                        accumulate_coefficient(moment_slot, weight, f64::from(direction));
                    }
                }
            }
        })?;
        if sum <= 0.0_f64 {
            return None;
        }
        // At most four validated HDR planes join a validated base; their f64
        // convex sum fits f32. Only a subtraction-rounding tail may be negative.
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "A bounded convex sum of at most five validated f32 fields fits f32; convert after f64 accumulation"
        )]
        let texel = LightmapTexel {
            irradiance: energy.map(|value| (value / sum).max(0.0) as f32),
            direction: moment.map(|value| (value / sum) as f32),
            axis: [0.5; 2],
        };
        Some(texel)
    }

    /// Selected probe IDs, world positions, metre distances, normalized
    /// weights and original values. Allocates only when explicitly requested.
    #[must_use]
    pub fn sample_diagnostics(
        &self,
        position: [f32; 3],
        room: Option<usize>,
    ) -> Vec<ProbeContribution> {
        self.sample_diagnostics_filtered(position, room, |_| true)
    }

    /// The same filtered selection as [`Self::sample_filtered`], for reports.
    #[must_use]
    pub fn sample_diagnostics_filtered<F>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        accept: F,
    ) -> Vec<ProbeContribution>
    where
        F: Fn([f32; 3]) -> bool,
    {
        self.sample_diagnostics_with_rooms(position, room, |p, _| accept(p))
    }

    /// Diagnostic selection using the same labelled predicate as runtime sampling.
    #[must_use]
    pub fn sample_diagnostics_with_rooms<F>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        accept: F,
    ) -> Vec<ProbeContribution>
    where
        F: Fn([f32; 3], i32) -> bool,
    {
        let mut candidates = Vec::new();
        let sum = self
            .visit_candidates(
                position,
                room,
                accept,
                |id, world_position, probe, weight| {
                    let distance_m = world_position
                        .iter()
                        .zip(position)
                        .map(|(a, b)| (f64::from(*a) - f64::from(b)).powi(2))
                        .sum::<f64>()
                        .sqrt();
                    candidates.push(ProbeContribution {
                        id,
                        world_position,
                        distance_m,
                        weight,
                        probe,
                    });
                },
            )
            .unwrap_or(0.0_f64);
        for candidate in &mut candidates {
            candidate.weight /= sum;
        }
        candidates
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Keep exact-centre precedence, ordered candidate visits and fallback checks in one traversal."
    )]
    fn visit_candidates<F, A>(
        &self,
        position: [f32; 3],
        room: Option<usize>,
        accept: A,
        mut visit: F,
    ) -> Option<f64>
    where
        A: Fn([f32; 3], i32) -> bool,
        F: FnMut(usize, [f32; 3], ProbeSample, f64),
    {
        if !self.is_consistent()
            || !self.cell_m.is_finite()
            || self.cell_m <= 0.0
            || !self
                .min
                .iter()
                .chain(position.iter())
                .all(|v| v.is_finite())
        {
            return None;
        }
        let room_label = room.map(i32::try_from).transpose().ok()?;
        let [pos_x, pos_y, pos_z] = position;
        let [min_x, min_y, min_z] = self.min;
        let coordinate =
            |value, min| (f64::from(value) - f64::from(min)) / f64::from(self.cell_m) - 0.5_f64;
        let coords = [
            coordinate(pos_x, min_x),
            coordinate(pos_y, min_y),
            coordinate(pos_z, min_z),
        ];
        let dims = self.dims_usize();
        if coords
            .iter()
            .zip(self.dims)
            .any(|(v, dim)| *v < -2.0_f64 || *v > f64::from(dim) + 1.0_f64)
        {
            return None;
        }
        let mut ranges = [(0usize, 0usize); 3];
        for ((range, coord), dim) in ranges.iter_mut().zip(coords).zip(dims) {
            // Coordinates are finite and bounded to the grid's small support.
            #[expect(
                clippy::as_conversions,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "Coordinates are finite and bounded to the grid's small support."
            )]
            let low = (coord - 2.0).ceil().max(0.0) as usize;
            #[expect(
                clippy::as_conversions,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "Coordinates are finite and checked within the grid support; the resulting integer index is capped to its axis dimension."
            )]
            let high = (coord + 2.0).floor().max(0.0) as usize;
            *range = (low, high.min(dim.saturating_sub(1)));
        }
        #[expect(
            clippy::cast_precision_loss,
            clippy::as_conversions,
            reason = "Use the same rounded lattice centres as assign_rooms, including large in-memory grids."
        )]
        let centre = |index: usize, min: f32| lattice_axis_centre(min, index as f32, self.cell_m);
        // An exact match needs either a tiny squared distance or bit-identical
        // rounded centres on all axes. Reject only impossible exact passes,
        // leaving ties, visibility tests and interpolation order unchanged.
        let may_be_exact = ranges.iter().zip(coords).zip(self.min).zip(position).all(
            |(((&(low, high), coord), min), value)| {
                (low..=high).any(|index| {
                    #[expect(
                        clippy::cast_precision_loss,
                        clippy::as_conversions,
                        reason = "The index is bounded by the u32 grid dimensions."
                    )]
                    let delta = index as f64 - coord;
                    delta.powi(2) <= 1.0e-20_f64 || centre(index, min).to_bits() == value.to_bits()
                })
            },
        );
        let mut exact = None;
        let mut sum = 0.0_f64;
        for pass in i32::from(!may_be_exact)..2_i32 {
            for z in ranges[2].0..=ranges[2].1 {
                for y in ranges[1].0..=ranges[1].1 {
                    for x in ranges[0].0..=ranges[0].1 {
                        let id = probe_index([x, y, z], dims)?;
                        let probe = *self.probes.get(id)?;
                        if !probe.is_valid() || room_label.is_some_and(|r| r != probe.room) {
                            continue;
                        }
                        #[expect(
                            clippy::cast_precision_loss,
                            clippy::as_conversions,
                            reason = "Lattice indices are below their u32 axis dimensions, so every integer converts exactly to f64."
                        )]
                        let d2 = [x, y, z]
                            .iter()
                            .zip(coords)
                            .map(|(a, b)| (*a as f64 - b).powi(2))
                            .sum::<f64>();
                        let world_position = [centre(x, min_x), centre(y, min_y), centre(z, min_z)];
                        if d2 >= 4.0_f64
                            || (pass == 0_i32
                                && d2 > 1.0e-20_f64
                                && world_position.map(f32::to_bits) != position.map(f32::to_bits))
                        {
                            continue;
                        }
                        if !accept(world_position, probe.room) {
                            continue;
                        }
                        if pass == 0_i32 {
                            if d2 <= 1.0e-20_f64
                                || world_position.map(f32::to_bits) == position.map(f32::to_bits)
                            {
                                exact = Some((id, world_position, probe));
                            }
                            continue;
                        }
                        if d2 >= 4.0_f64 {
                            continue;
                        }
                        let weight = (1.0 - d2.sqrt() / 2.0).powi(2) / d2;
                        sum += weight;
                        visit(id, world_position, probe, weight);
                    }
                }
            }
            if let Some((id, world_position, probe)) = exact {
                visit(id, world_position, probe, 1.0_f64);
                return Some(1.0);
            }
        }
        Some(sum)
    }

    /// The display-space light a moving object reads at a world position.
    ///
    /// This diagnostic convenience method reads the stored
    /// isotropic term — the orientation-free component the static shader
    /// reconstructs around. The value goes through the same tone map the
    /// static shader applies; runtime entities instead carry the raw
    /// coefficients and reconstruct against their posed surface normals. (The full reconstruction's sphere mean is
    /// `I * (1 - |g| / (2k))`; this diagnostic deliberately uses the
    /// isotropic term.)
    #[must_use]
    pub fn sample_display(&self, position: [f32; 3], room: Option<usize>) -> Option<[f32; 3]> {
        let texel = self.sample(position, room)?;
        let display = crate::engine::lighting::transport::soft_clip(texel.irradiance);
        if display.iter().all(|value| value.is_finite()) {
            Some(display)
        } else {
            None
        }
    }

    /// The unit direction of the field's accumulated first moment at a
    /// position.
    ///
    /// The stored `direction` is the vector sum of the per-channel first
    /// moments; its normalised direction is the single axis that best explains
    /// the field, the quantity the historical octahedral axis carried. A
    /// field with no net moment returns `None`.
    #[must_use]
    pub fn sample_direction(&self, position: [f32; 3], room: Option<usize>) -> Option<[f32; 3]> {
        let texel = self.sample(position, room)?;
        let length = texel.direction[2]
            .mul_add(
                texel.direction[2],
                texel.direction[1]
                    .mul_add(texel.direction[1], texel.direction[0] * texel.direction[0]),
            )
            .sqrt();
        if !length.is_finite() || length <= 1.0e-9 {
            return None;
        }
        Some([
            texel.direction[0] / length,
            texel.direction[1] / length,
            texel.direction[2] / length,
        ])
    }

    /// Encodes the field as the binary record the package carries.
    ///
    /// # Errors
    ///
    /// Returns an error for an inconsistent grid, invalid numeric data,
    /// an out-of-range dimension or a field beyond [`MAX_PROBE_FIELD_BYTES`].
    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "All axis counts are checked to be 1..=64 before the f32 extent calculation, so the integer conversions are exact."
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "Keep admission, payload sizing and ordered record encoding together."
    )]
    pub fn write(&self) -> Result<Vec<u8>, String> {
        if !self.is_consistent() {
            return Err("probe field dimensions do not match its probe count".to_string());
        }
        for (axis, value) in self.dims.iter().enumerate() {
            if *value == 0 || usize::try_from(*value).unwrap_or(usize::MAX) > MAX_PROBE_CELLS {
                return Err(format!("probe field dimension {axis} is out of range"));
            }
        }
        if !self.min.iter().all(|value| value.is_finite()) {
            return Err("probe field origin is not finite".to_string());
        }
        if !self.cell_m.is_finite() || self.cell_m <= 0.0 {
            return Err("probe field cell size is out of range".to_string());
        }
        for (origin, count) in self.min.iter().zip(self.dims) {
            if !(origin + self.cell_m * count as f32).is_finite() {
                return Err("probe field world extent is not finite".to_string());
            }
        }
        for (index, probe) in self.probes.iter().enumerate() {
            probe
                .validate()
                .map_err(|error| format!("probe {index}: {error}"))?;
        }
        self.validate_local_direct()?;
        self.validate_switchable_indirect()?;
        let count = self.probes.len();
        if count > MAX_PROBES {
            return Err(format!(
                "probe field holds {count} probes (limit {MAX_PROBES})"
            ));
        }
        let bytes = 4_usize
            .saturating_add(2)
            .saturating_add(12)
            .saturating_add(4)
            .saturating_add(12)
            .saturating_add(4)
            .saturating_add(count.saturating_mul(36))
            .saturating_add(self.local_direct.as_ref().map_or(0, |direct| {
                direct
                    .light_indices
                    .len()
                    .saturating_mul(4)
                    .saturating_add(count.saturating_mul(24))
                    .saturating_add(4)
            }))
            .saturating_add(1)
            .saturating_add(4)
            .saturating_add(
                self.switchable_indirect
                    .len()
                    .saturating_mul(4_usize.saturating_add(count.saturating_mul(24))),
            );
        if u64::try_from(bytes).unwrap_or(u64::MAX) > MAX_PROBE_FIELD_BYTES {
            return Err(format!(
                "probe field is {bytes} bytes (limit {MAX_PROBE_FIELD_BYTES})"
            ));
        }
        let mut out = Vec::with_capacity(bytes);
        out.extend_from_slice(&PROBE_FIELD_MAGIC);
        out.extend_from_slice(&PROBE_FIELD_RECORD_VERSION.to_le_bytes());
        for value in self.min {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&self.cell_m.to_le_bytes());
        for value in self.dims {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(
            &u32::try_from(count)
                .map_err(|error| format!("probe count is too large: {error}"))?
                .to_le_bytes(),
        );
        for probe in &self.probes {
            for value in probe.irradiance {
                out.extend_from_slice(&value.to_le_bytes());
            }
            for value in probe.direction {
                out.extend_from_slice(&value.to_le_bytes());
            }
            for value in probe.axis {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&probe.room.to_le_bytes());
        }
        out.push(u8::from(self.local_direct.is_some()));
        if let Some(direct) = &self.local_direct {
            let light_count = u32::try_from(direct.light_indices.len())
                .map_err(|error| format!("runtime direct light count is too large: {error}"))?;
            out.extend_from_slice(&light_count.to_le_bytes());
            for index in &direct.light_indices {
                out.extend_from_slice(&index.to_le_bytes());
            }
            for probe in &direct.probes {
                for value in probe.irradiance.into_iter().chain(probe.direction) {
                    out.extend_from_slice(&value.to_le_bytes());
                }
            }
        }
        {
            let groups = u32::try_from(self.switchable_indirect.len())
                .map_err(|error| format!("switchable probe group count is too large: {error}"))?;
            out.extend_from_slice(&groups.to_le_bytes());
            for plane in &self.switchable_indirect {
                out.extend_from_slice(&plane.light_index.to_le_bytes());
                for probe in &plane.probes {
                    for value in probe.irradiance.into_iter().chain(probe.direction) {
                        out.extend_from_slice(&value.to_le_bytes());
                    }
                }
            }
        }
        Ok(out)
    }

    /// Decodes a binary field record.
    ///
    /// # Errors
    ///
    /// Returns an error for a wrong magic or version, a malformed or
    /// out-of-range header, a wrong declared length, non-finite values, an
    /// out-of-range room, or trailing bytes.
    #[expect(
        clippy::cast_precision_loss,
        clippy::as_conversions,
        reason = "Decoded axis counts are validated to be 1..=64 before the f32 extent calculation, so the integer conversions are exact."
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "Keep bounded header, payload and trailing-byte admission in record order."
    )]
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_PROBE_FIELD_BYTES {
            return Err("probe field exceeds the serialized byte limit".to_string());
        }
        let mut cursor = Cursor::new(bytes);
        if cursor.take(4)? != &PROBE_FIELD_MAGIC[..] {
            return Err("probe field has an unsupported signature; recompile this map".to_string());
        }
        let version = cursor.u16()?;
        if version != PROBE_FIELD_RECORD_VERSION {
            return Err(format!(
                "probe field version {version} is not supported (this build reads {PROBE_FIELD_RECORD_VERSION})"
            ));
        }
        let min = [cursor.f32()?, cursor.f32()?, cursor.f32()?];
        let cell_m = cursor.f32()?;
        let dims = [cursor.u32()?, cursor.u32()?, cursor.u32()?];
        let count = usize::try_from(cursor.u32()?)
            .map_err(|error| format!("probe count is too large: {error}"))?;
        if !min.iter().all(|value| value.is_finite()) {
            return Err("probe field origin is not finite".to_string());
        }
        if !cell_m.is_finite() || cell_m <= 0.0 {
            return Err("probe field cell size is out of range".to_string());
        }
        if dims.iter().any(|value| {
            *value == 0 || usize::try_from(*value).unwrap_or(usize::MAX) > MAX_PROBE_CELLS
        }) {
            return Err("probe field dimension is out of range".to_string());
        }
        let expected = dims
            .iter()
            .try_fold(1usize, |total, value| {
                total.checked_mul(usize::try_from(*value).unwrap_or(usize::MAX))
            })
            .ok_or_else(|| "probe field dimensions overflow".to_string())?;
        if count != expected || count > MAX_PROBES {
            return Err("probe field probe count does not match its dimensions".to_string());
        }
        let payload_bytes = count
            .checked_mul(36)
            .ok_or_else(|| "probe field size overflows".to_string())?;
        if cursor.remaining() < payload_bytes {
            return Err("probe field length does not match its probe count".to_string());
        }
        let mut probes = Vec::with_capacity(count);
        for _ in 0..count {
            let irradiance = [cursor.f32()?, cursor.f32()?, cursor.f32()?];
            let direction = [cursor.f32()?, cursor.f32()?, cursor.f32()?];
            let axis = [cursor.f32()?, cursor.f32()?];
            let room = cursor.i32()?;
            let probe = ProbeSample {
                irradiance,
                direction,
                axis,
                room,
            };
            probe.validate()?;
            probes.push(probe);
        }
        let &[has_local_direct] = cursor.take(1)? else {
            return Err("probe field is truncated".to_string());
        };
        if has_local_direct > 1 {
            return Err("probe field direct presence is invalid".to_string());
        }
        let local_direct = if has_local_direct == 1 {
            let light_count = usize::try_from(cursor.u32()?)
                .map_err(|error| format!("runtime direct light count is too large: {error}"))?;
            if light_count > MAX_RUNTIME_PROBE_LIGHTS {
                return Err("probe field runtime direct light count is out of range".to_string());
            }
            let mut light_indices = Vec::with_capacity(light_count);
            for _ in 0..light_count {
                light_indices.push(cursor.u32()?);
            }
            let mut direct_probes = Vec::with_capacity(count);
            for _ in 0..count {
                direct_probes.push(LightmapTexel {
                    irradiance: [cursor.f32()?, cursor.f32()?, cursor.f32()?],
                    direction: [cursor.f32()?, cursor.f32()?, cursor.f32()?],
                    axis: [0.5; 2],
                });
            }
            Some(ProbeDirectField {
                light_indices,
                probes: direct_probes,
            })
        } else {
            None
        };
        let mut switchable_indirect = Vec::new();
        {
            let groups = usize::try_from(cursor.u32()?)
                .map_err(|error| format!("switchable probe group count is too large: {error}"))?;
            if groups > MAX_SWITCHABLE_PROBE_GROUPS {
                return Err("probe field switchable group count is out of range".to_string());
            }
            let plane_bytes = count
                .checked_mul(24)
                .and_then(|value| value.checked_add(4))
                .and_then(|value| value.checked_mul(groups))
                .ok_or("probe switchable payload length overflows")?;
            if cursor.remaining() != plane_bytes {
                return Err("probe switchable payload length does not match its groups".to_string());
            }
            for _ in 0..groups {
                let light_index = cursor.u32()?;
                let mut coefficients = Vec::with_capacity(count);
                for _ in 0..count {
                    coefficients.push(LightmapTexel {
                        irradiance: [cursor.f32()?, cursor.f32()?, cursor.f32()?],
                        direction: [cursor.f32()?, cursor.f32()?, cursor.f32()?],
                        axis: [0.5; 2],
                    });
                }
                switchable_indirect.push(ProbeSwitchableField {
                    light_index,
                    probes: coefficients,
                });
            }
        }
        if !cursor.is_at_end() {
            return Err(format!(
                "probe field has {} trailing byte(s)",
                cursor.remaining()
            ));
        }
        for (origin, axis_count) in min.iter().zip(dims) {
            if !(origin + cell_m * axis_count as f32).is_finite() {
                return Err("probe field world extent is not finite".to_string());
            }
        }
        let field = Self {
            min,
            cell_m,
            dims,
            probes,
            local_direct,
            switchable_indirect,
        };
        field.validate_local_direct()?;
        field.validate_switchable_indirect()?;
        Ok(field)
    }

    pub(crate) fn validate_switchable_indirect(&self) -> Result<(), String> {
        if self.switchable_indirect.len() > MAX_SWITCHABLE_PROBE_GROUPS
            || (!self.switchable_indirect.is_empty() && self.local_direct.is_none())
        {
            return Err(
                "probe field has invalid switched indirect group count or base sidecar".to_string(),
            );
        }
        for (group, plane) in self.switchable_indirect.iter().enumerate() {
            if plane.probes.len() != self.probes.len()
                || self
                    .switchable_indirect
                    .iter()
                    .take(group)
                    .any(|other| other.light_index == plane.light_index)
            {
                return Err(
                    "probe switched indirect has duplicate source or misaligned coefficients"
                        .to_string(),
                );
            }
            for (index, texel) in plane.probes.iter().enumerate() {
                ProbeSample {
                    irradiance: texel.irradiance,
                    direction: texel.direction,
                    axis: texel.axis,
                    room: -1,
                }
                .validate()
                .map_err(|error| format!("switched probe group {group} sample {index}: {error}"))?;
                if texel.axis.map(f32::to_bits) != [0.5_f32.to_bits(); 2] {
                    return Err("probe switched indirect reserved axis must be 0.5".to_string());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate_local_direct(&self) -> Result<(), String> {
        let Some(direct) = &self.local_direct else {
            return Ok(());
        };
        if direct.light_indices.len() > MAX_RUNTIME_PROBE_LIGHTS
            || direct
                .light_indices
                .array_windows::<2>()
                .any(|[left, right]| left >= right)
            || direct.probes.len() != self.probes.len()
        {
            return Err(
                "probe field has invalid runtime direct source indices or count".to_string(),
            );
        }
        for (index, (combined, local)) in self.probes.iter().zip(&direct.probes).enumerate() {
            if direct.light_indices.is_empty()
                && local
                    .irradiance
                    .iter()
                    .chain(&local.direction)
                    .any(|value| value.abs().to_bits() != 0)
            {
                return Err(format!(
                    "probe {index} local direct has energy without a selected source"
                ));
            }
            if local.axis.map(f32::to_bits) != [0.5_f32.to_bits(); 2] {
                return Err(format!(
                    "probe {index} local direct reserved axis must be 0.5"
                ));
            }
            ProbeSample {
                irradiance: local.irradiance,
                direction: local.direction,
                axis: local.axis,
                room: combined.room,
            }
            .validate()
            .map_err(|error| format!("probe {index} local direct: {error}"))?;
            let combined_mean: f64 = combined.irradiance.iter().map(|v| f64::from(*v)).sum();
            let tolerance = combined_mean * 32.0_f64 * f64::from(f32::EPSILON);
            let mut residual_mean = 0.0_f64;
            for (total, selected) in combined.irradiance.iter().zip(local.irradiance) {
                let residual = f64::from(*total) - f64::from(selected);
                if residual < -tolerance {
                    return Err(format!(
                        "probe {index} local direct exceeds combined energy"
                    ));
                }
                residual_mean += residual.max(0.0);
            }
            let residual_moment = combined
                .direction
                .iter()
                .zip(local.direction)
                .map(|(total, selected)| (f64::from(*total) - f64::from(selected)).powi(2))
                .sum::<f64>()
                .sqrt();
            if residual_moment > residual_mean + tolerance {
                return Err(format!(
                    "probe {index} nonlocal moment exceeds residual energy"
                ));
            }
        }
        Ok(())
    }
}

impl ProbeSample {
    /// Validates a record without silently repairing or normalizing its energy.
    ///
    /// # Errors
    /// Returns an error for non-finite or negative energy, an unbounded moment,
    /// an invalid reserved axis or an out-of-range room label.
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !self
            .irradiance
            .iter()
            .chain(&self.direction)
            .chain(&self.axis)
            .all(|value| value.is_finite())
        {
            return Err("probe field holds a non-finite value".to_string());
        }
        if self.irradiance.iter().any(|value| *value < 0.0) {
            return Err("probe field holds negative irradiance".to_string());
        }
        if self
            .irradiance
            .iter()
            .any(|value| *value > MAX_PROBE_IRRADIANCE)
        {
            return Err("probe field irradiance exceeds the supported HDR range".to_string());
        }
        // Use f64 for the invariant: squaring valid HDR f32 components must
        // not overflow before checking |moment| <= sum RGB means.
        let mean: f64 = self.irradiance.iter().map(|value| f64::from(*value)).sum();
        let moment = self
            .direction
            .iter()
            .map(|value| f64::from(*value).powi(2))
            .sum::<f64>()
            .sqrt();
        let rounding_margin = 32.0_f64 * f64::from(f32::EPSILON);
        if moment > mean * (1.0_f64 + rounding_margin) {
            return Err("probe field moment exceeds its irradiance energy".to_string());
        }
        if self.axis.iter().any(|value| !(0.0..=1.0).contains(value)) {
            return Err("probe field reserved axis is out of range".to_string());
        }
        if self.room < -1_i32 || self.room > i32::from(i16::MAX) {
            return Err(format!("probe field room {} is out of range", self.room));
        }
        Ok(())
    }

    /// The probe with non-finite values zeroed, the irradiance clamped
    /// non-negative, the signed moment kept with its sign, and the reserved
    /// axis folded into `0..=1`.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        for (irradiance, direction) in self.irradiance.iter_mut().zip(&mut self.direction) {
            *irradiance = if irradiance.is_finite() {
                irradiance.max(0.0)
            } else {
                0.0
            };
            if !direction.is_finite() {
                *direction = 0.0;
            }
        }
        self.axis = self.axis.map(|value| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.5
            }
        });
        self
    }
}

/// A bounds-checked little-endian cursor over a byte slice.
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(length)
            .ok_or_else(|| "probe field range overflows".to_string())?;
        let slice = self
            .bytes
            .get(self.at..end)
            .ok_or_else(|| "probe field is truncated".to_string())?;
        self.at = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|error| format!("probe field is truncated: {error}"))?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn u32(&mut self) -> Result<u32, String> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|error| format!("probe field is truncated: {error}"))?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn i32(&mut self) -> Result<i32, String> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|error| format!("probe field is truncated: {error}"))?;
        Ok(i32::from_le_bytes(bytes))
    }

    fn f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.u32()?))
    }

    const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.at)
    }

    const fn is_at_end(&self) -> bool {
        self.remaining() == 0
    }
}
