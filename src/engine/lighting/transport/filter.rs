//! Denoise diffuse gather energy over physical surfaces, including chart joins.
//! Direct light keeps its independently integrated visibility footprint.

use std::collections::BTreeMap;

use super::{
    Accumulator, Chart, LightmapFailure, LightmapPatch, LightmapTexel, SURFACE_OFFSET_M,
    TransportReceiver, TransportScene, add, add_scaled, channel_luminance, coverage, dot, length,
    patch_normal, point_triangle_distance_precise, receiver_position, scale, sub,
    surface_energy_matches, texel_axis,
};

#[derive(Clone, Copy)]
pub(super) struct SurfaceTap {
    pub(super) indices: [usize; 4],
    pub(super) weights: [f32; 4],
    pub(super) position: [f32; 3],
    direct: bool,
}

impl SurfaceTap {
    fn read(self, values: &[Accumulator]) -> Option<Accumulator> {
        if self.direct {
            return values.get(*self.indices.first()?).copied();
        }
        let mut total = Accumulator::default();
        for (index, weight) in self.indices.into_iter().zip(self.weights) {
            add_scaled(&mut total, values.get(index)?, weight);
        }
        Some(total)
    }
}

pub(super) struct SurfaceFilter<'a> {
    scene: &'a TransportScene,
    charts: &'a [(LightmapPatch, Chart)],
    receivers: &'a [TransportReceiver],
    index: &'a SurfaceIndex,
}

/// Geometry only. A `ReceiverSet` fixes the exact chart and receiver ordering.
pub(super) struct SurfaceIndex {
    starts: Vec<usize>,
    surfaces: BTreeMap<u32, Vec<usize>>,
}

impl SurfaceIndex {
    pub(super) fn new(charts: &[(LightmapPatch, Chart)], receivers: &[TransportReceiver]) -> Self {
        let mut starts = Vec::with_capacity(charts.len());
        let mut surfaces = BTreeMap::<u32, Vec<usize>>::new();
        let mut first = 0_usize;
        for (index, (_, chart)) in charts.iter().enumerate() {
            starts.push(first);
            let end = first.saturating_add(
                usize::try_from(chart.width.saturating_mul(chart.height)).unwrap_or(0),
            );
            for receiver in receivers.get(first..end).unwrap_or_default() {
                if receiver.surface == u32::MAX {
                    continue;
                }
                let entry = surfaces.entry(receiver.surface).or_default();
                if entry.last() != Some(&index) {
                    entry.push(index);
                }
            }
            first = end;
        }
        Self { starts, surfaces }
    }
}

impl<'a> SurfaceFilter<'a> {
    pub(super) const fn new(
        scene: &'a TransportScene,
        charts: &'a [(LightmapPatch, Chart)],
        receivers: &'a [TransportReceiver],
        index: &'a SurfaceIndex,
    ) -> Self {
        Self {
            scene,
            charts,
            receivers,
            index,
        }
    }

    fn across_edge(
        &self,
        chart_index: usize,
        u: f32,
        v: f32,
        centre: &TransportReceiver,
    ) -> Option<SurfaceTap> {
        let (patch, _) = self.charts.get(chart_index)?;
        let normal = patch_normal(patch);
        let point = coverage::footprint_point(patch, u, v);
        self.at_point(chart_index, point, normal, centre)
    }

    fn at_point(
        &self,
        chart_index: usize,
        point: [f32; 3],
        normal: [f32; 3],
        centre: &TransportReceiver,
    ) -> Option<SurfaceTap> {
        let (patch, _) = self.charts.get(chart_index)?;
        let magnitude = point
            .iter()
            .fold(1.0_f32, |scale, coordinate| scale.max(coordinate.abs()));
        let (_, surface) = self.scene.near_surface_with_distance(
            point,
            8.0 * SURFACE_OFFSET_M * magnitude,
            false,
            Some(normal),
            point_triangle_distance_precise,
        )?;
        let surface_id = u32::try_from(surface).ok()?;
        for candidate in self.index.surfaces.get(&surface_id)? {
            let (other, chart) = self.charts.get(*candidate)?;
            if other.kind != patch.kind
                || dot(normal, patch_normal(other)) < super::SHARED_NORMAL_DOT
            {
                continue;
            }
            let (neighbor_u, neighbor_v) = other.local_of(point);
            if !(-1.0e-5..=1.0 + 1.0e-5).contains(&neighbor_u)
                || !(-1.0e-5..=1.0 + 1.0e-5).contains(&neighbor_v)
                || (other.is_triangular() && neighbor_u + neighbor_v > 1.0 + 1.0e-5)
            {
                continue;
            }
            let plane_distance = dot(
                sub(
                    other.point_at(neighbor_u.clamp(0.0, 1.0), neighbor_v.clamp(0.0, 1.0)),
                    point,
                ),
                normal,
            )
            .abs();
            if plane_distance > 8.0 * SURFACE_OFFSET_M * magnitude {
                continue;
            }
            let first = *self.index.starts.get(*candidate)?;
            let mut tap = Self::interpolate(chart, first, neighbor_u, neighbor_v)?;
            let receiver = self.receivers.get(*tap.indices.first()?)?;
            if !self.scene.same_surface_material(
                centre.surface,
                receiver.surface,
                centre.albedo,
                receiver.albedo,
            ) || dot(centre.normal, receiver.normal) < super::SHARED_NORMAL_DOT
            {
                continue;
            }
            tap.position = receiver_position(point, normal);
            return Some(tap);
        }
        None
    }

    // UVs are clamped and chart axes are validated/bounded before filtering.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "UVs are clamped and chart axes are checked to fit u16 before flooring; saturating native casts and checked slice access keep invalid coordinates within safe fallback paths."
    )]
    fn interpolate(chart: &Chart, first: usize, u: f32, v: f32) -> Option<SurfaceTap> {
        let width = usize::try_from(chart.width).ok()?;
        let height = usize::try_from(chart.height).ok()?;
        let x = u.clamp(0.0, 1.0) * f32::from(u16::try_from(width.saturating_sub(1)).ok()?);
        let y = v.clamp(0.0, 1.0) * f32::from(u16::try_from(height.saturating_sub(1)).ok()?);
        let ix = x.floor() as usize;
        let iy = y.floor() as usize;
        let indices = [(0_usize, 0_usize), (1, 0), (0, 1), (1, 1)].map(|(dx, dy)| {
            first
                .saturating_add(
                    iy.saturating_add(dy)
                        .min(height.saturating_sub(1))
                        .saturating_mul(width),
                )
                .saturating_add(ix.saturating_add(dx).min(width.saturating_sub(1)))
        });
        let (fx, fy) = (x.fract(), y.fract());
        Some(SurfaceTap {
            indices,
            weights: [
                (1.0 - fx) * (1.0 - fy),
                fx * (1.0 - fy),
                (1.0 - fx) * fy,
                fx * fy,
            ],
            position: [0.0; 3],
            direct: false,
        })
    }

    fn neighbour(
        &self,
        chart_index: usize,
        column: usize,
        row: usize,
        di: i32,
        dj: i32,
    ) -> Option<SurfaceTap> {
        let (_, chart) = self.charts.get(chart_index)?;
        let width = usize::try_from(chart.width).ok()?;
        let height = usize::try_from(chart.height).ok()?;
        let first = *self.index.starts.get(chart_index)?;
        if let (Some(x), Some(y)) = (
            column.checked_add_signed(isize::try_from(di).ok()?),
            row.checked_add_signed(isize::try_from(dj).ok()?),
        ) && x < width
            && y < height
        {
            let index = first
                .saturating_add(y.saturating_mul(width))
                .saturating_add(x);
            return Some(SurfaceTap {
                indices: [index; 4],
                weights: [1.0, 0.0, 0.0, 0.0],
                position: self.receivers.get(index)?.position,
                direct: true,
            });
        }
        let index = first
            .saturating_add(row.saturating_mul(width))
            .saturating_add(column);
        let u = (f32::from(u16::try_from(column).ok()?) + f32::from(i16::try_from(di).ok()?))
            / f32::from(u16::try_from(width.saturating_sub(1).max(1)).ok()?);
        let v = (f32::from(u16::try_from(row).ok()?) + f32::from(i16::try_from(dj).ok()?))
            / f32::from(u16::try_from(height.saturating_sub(1).max(1)).ok()?);
        self.across_edge(chart_index, u, v, self.receivers.get(index)?)
    }

    fn pair(
        &self,
        chart_index: usize,
        column: usize,
        row: usize,
        along_tangent: bool,
        intervals: &mut Vec<(f32, f32)>,
    ) -> Option<[SurfaceTap; 2]> {
        let Some(pitch) = self.scene.chart_sample_pitch(chart_index) else {
            let [(di, dj), (opposite_i, opposite_j)] = if along_tangent {
                [(1_i32, 0_i32), (-1_i32, 0_i32)]
            } else {
                [(0_i32, 1_i32), (0_i32, -1_i32)]
            };
            return Some([
                self.neighbour(chart_index, column, row, di, dj)?,
                self.neighbour(chart_index, column, row, opposite_i, opposite_j)?,
            ]);
        };
        let (surface, chart) = self.charts.get(chart_index)?;
        let width = usize::try_from(chart.width).ok()?;
        let height = usize::try_from(chart.height).ok()?;
        let index = self
            .index
            .starts
            .get(chart_index)?
            .saturating_add(row.saturating_mul(width).saturating_add(column));
        let centre = self.receivers.get(index)?;
        let point = surface.point_at(texel_axis(column, width), texel_axis(row, height));
        let normal = patch_normal(surface);
        let (tangent, bitangent) = coverage::surface_axes(normal);
        let axis = if along_tangent { tangent } else { bitangent };
        let endpoints = |radius| {
            [
                add(point, scale(axis, radius)),
                sub(point, scale(axis, radius)),
            ]
        };
        let mut targets = endpoints(pitch);
        let support = targets
            .map(|target| coverage::supported_point(self.scene, centre, point, target, intervals));
        if targets.into_iter().zip(support).any(|(target, supported)| {
            let magnitude = target
                .iter()
                .fold(1.0_f32, |current, coordinate| current.max(coordinate.abs()));
            length(sub(supported, target)) > 8.0 * SURFACE_OFFSET_M * magnitude
        }) {
            // Retain the largest balanced pair on this sheet. Shortening both
            // offsets preserves the centre of an affine field beside a fold.
            // Less than half a pitch would chiefly re-read the centre sample
            // and must not turn a physical edge into an active stencil.
            let [positive, negative] = support.map(|end| length(sub(end, point)));
            let radius = pitch.min(positive).min(negative);
            if radius < 0.5 * pitch {
                return None;
            }
            targets = endpoints(radius);
        }
        let [positive, negative] = targets;
        Some([
            self.at_point(chart_index, positive, normal, centre)?,
            self.at_point(chart_index, negative, normal, centre)?,
        ])
    }

    fn location(&self, index: usize) -> Result<(usize, usize, usize), LightmapFailure> {
        let chart_index = self
            .index
            .starts
            .partition_point(|first| *first <= index)
            .saturating_sub(1);
        let (_, chart) = self
            .charts
            .get(chart_index)
            .ok_or(LightmapFailure::FillSize)?;
        let first = self
            .index
            .starts
            .get(chart_index)
            .ok_or(LightmapFailure::FillSize)?;
        let width = usize::try_from(chart.width).unwrap_or(0).max(1);
        let local = index.saturating_sub(*first);
        let column = local.checked_rem(width).ok_or(LightmapFailure::FillSize)?;
        let row = local.checked_div(width).ok_or(LightmapFailure::FillSize)?;
        Ok((chart_index, column, row))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl SurfaceFilter<'_> {
    pub(super) fn plan_taps<T: Send>(
        &self,
        first: usize,
        count: usize,
        workers: usize,
        cancel: Option<&super::AtomicBool>,
        pack: fn(Option<SurfaceTap>) -> T,
    ) -> Result<Vec<[T; 4]>, LightmapFailure> {
        super::parallel_map_init(
            count,
            workers,
            cancel,
            || Vec::with_capacity(8),
            |intervals, offset| {
                let (chart, col, row) = self.location(first.saturating_add(offset))?;
                let [a, b] = self
                    .pair(chart, col, row, true, intervals)
                    .map_or([None; 2], |pair| pair.map(Some));
                let [c, d] = self
                    .pair(chart, col, row, false, intervals)
                    .map_or([None; 2], |pair| pair.map(Some));
                Ok([a, b, c, d].map(pack))
            },
        )?
        .into_iter()
        .collect()
    }
}

pub(super) fn filter_accumulators(
    scene: &TransportScene,
    charts: &[(LightmapPatch, Chart)],
    receivers: &[TransportReceiver],
    values: &[Accumulator],
    direct: &[Accumulator],
    workers: usize,
    cancel: Option<&super::AtomicBool>,
) -> Result<Vec<LightmapTexel>, LightmapFailure> {
    let surface_index = SurfaceIndex::new(charts, receivers);
    let field = SurfaceFilter::new(scene, charts, receivers, &surface_index);
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let fit_floor = if super::rtx_bake::used_full_surface_transport() {
        1.0 / 1024.0
    } else {
        0.0
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let fit_floor = 0.0;
    let out = super::parallel_map_init(
        values.len(),
        workers,
        cancel,
        || Vec::with_capacity(8),
        |intervals, index| {
            let (chart_index, column, row) = field.location(index)?;
            let centre = values.get(index).ok_or(LightmapFailure::FillSize)?;
            let receiver = receivers.get(index).ok_or(LightmapFailure::FillSize)?;
            let mut weight_sum = 1.0;
            let mut total = *centre;
            for along_tangent in [true, false] {
                let Some([positive_tap, negative_tap]) =
                    field.pair(chart_index, column, row, along_tangent, intervals)
                else {
                    continue;
                };
                // The stencil connects physical sample positions. A chart
                // boundary inset can put identical edge samples on opposite
                // sides of an adjoining hard surface and change visibility.
                if scene.occluded(receiver.position, positive_tap.position)
                    || scene.occluded(receiver.position, negative_tap.position)
                {
                    continue;
                }
                // Opposite taps share one weight and must both have support.
                // Otherwise a clipped stencil shifts the sample toward the
                // brighter interior, lifting contacts even for a linear field.
                // Keep the more conservative bilateral weight for the pair.
                let positive = positive_tap.read(values).ok_or(LightmapFailure::FillSize)?;
                let negative = negative_tap.read(values).ok_or(LightmapFailure::FillSize)?;
                let centre_luminance = channel_luminance(centre.irradiance);
                let diff = (channel_luminance(positive.irradiance) - centre_luminance)
                    .abs()
                    .max((channel_luminance(negative.irradiance) - centre_luminance).abs());
                #[allow(
                    clippy::suboptimal_flops,
                    reason = "Bilateral tap weights retain the rounded product in their denominator."
                )]
                let weight = 1.0 / (1.0 + 8.0 * diff);
                #[allow(
                    clippy::suboptimal_flops,
                    reason = "The doubled tap weight keeps its existing rounding before adding it to the sum."
                )]
                {
                    weight_sum += 2.0 * weight;
                }
                add_scaled(&mut total, &positive, weight);
                add_scaled(&mut total, &negative, weight);
            }
            let mut averaged = Accumulator::default();
            add_scaled(&mut averaged, &total, 1.0 / weight_sum);
            add_scaled(
                &mut averaged,
                direct.get(index).ok_or(LightmapFailure::FillSize)?,
                1.0,
            );
            let texel = super::compress_surface_with_floor(&averaged, receiver.normal, fit_floor);
            if !surface_energy_matches(texel, receiver.normal, averaged.surface_light) {
                crate::engine::logging::warn(format_args!(
                    "[transport-energy] chart={chart_index} receiver={index} position={:?} normal={:?} expected={:?} reconstructed={:?}",
                    receiver.position,
                    receiver.normal,
                    averaged.surface_light,
                    texel.light_at(receiver.normal)
                ));
                return Err(LightmapFailure::TransportEnergy);
            }
            Ok(texel)
        },
    )?;
    out.into_iter().collect()
}

#[cfg(test)]
#[path = "../../tests/transport_filter.rs"]
mod tests;
