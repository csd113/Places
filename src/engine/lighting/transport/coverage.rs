//! Visibility-footprint integration in a fixed physical surface frame.
//! A triangulation or chart cut cannot rotate or resize that footprint.

use super::{
    AtomicBool, Chart, DirectLightingSample, LightmapFailure, LightmapPatch, PatchKind,
    SURFACE_OFFSET_M, TransportReceiver, TransportScene, TransportTriangle, add, add_scaled,
    cross3, dot, length, parallel_map, patch_normal, receiver_position, same_lighting_plane, scale,
    sub, texel_axis,
};

#[cfg(target_os = "macos")]
mod metal;
#[cfg(target_os = "windows")]
mod rtx;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod rtx_full;

type DirectSample = DirectLightingSample;

pub(super) fn visibility_key(key: u64, index: usize, visible: u32) -> u64 {
    (key ^ u64::try_from(index).unwrap_or(u64::MAX) ^ u64::from(visible).rotate_left(32))
        .wrapping_mul(0x100_0000_01b3)
}

fn evaluate(
    scene: &TransportScene,
    receiver: &TransportReceiver,
    emitters: &[usize],
    global: bool,
    taps: u8,
) -> DirectSample {
    scene.direct_sample(receiver, emitters, global, taps)
}

/// Canonical orthonormal axes depend only on the oriented geometric plane.
/// UV winding, triangle diagonals and atlas placement never enter this frame.
pub(super) fn surface_axes(normal: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let reference = if normal[0].abs() <= normal[1].abs() && normal[0].abs() <= normal[2].abs() {
        [1.0, 0.0, 0.0]
    } else if normal[1].abs() <= normal[2].abs() {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let projected = cross3(reference, normal);
    let tangent = scale(projected, 1.0 / length(projected).max(f32::MIN_POSITIVE));
    (tangent, cross3(normal, tangent))
}

/// Production receives the plan's explicit physical density. Hand-built
/// analytical charts retain their actual endpoint spacing as a fallback.
pub(super) fn sample_pitch(
    scene: &TransportScene,
    chart_index: usize,
    patch: &LightmapPatch,
    chart: &Chart,
) -> f32 {
    scene.chart_sample_pitch(chart_index).unwrap_or_else(|| {
        let (width, height) = patch.extent_m();
        let du = width
            / f32::from(u16::try_from(chart.width.saturating_sub(1).max(1)).unwrap_or(u16::MAX));
        let dv = height
            / f32::from(u16::try_from(chart.height.saturating_sub(1).max(1)).unwrap_or(u16::MAX));
        du.min(dv).max(SURFACE_OFFSET_M)
    })
}

/// Intersect a planar centre-to-tap segment with the triangle's true three
/// half-planes. Expanding these planes can leave a diagonal tap outside the
/// surface even after a metric inset, allowing it to escape a touching wall.
fn triangle_interval(
    triangle: &TransportTriangle,
    from: [f32; 3],
    to: [f32; 3],
) -> Option<(f32, f32)> {
    let mut start = 0.0_f32;
    let mut end = 1.0_f32;
    for (a, b) in [
        (triangle.p0, triangle.p1),
        (triangle.p1, triangle.p2),
        (triangle.p2, triangle.p0),
    ] {
        let edge = sub(b, a);
        let first = dot(cross3(edge, sub(from, a)), triangle.normal);
        let last = dot(cross3(edge, sub(to, a)), triangle.normal);
        if first < 0.0 && last < 0.0 {
            return None;
        }
        if first < 0.0 {
            start = start.max(-first / (last - first));
        } else if last < 0.0 {
            end = end.min(-first / (last - first));
        }
        if start > end {
            return None;
        }
    }
    Some((start, end))
}

fn compatible_surface(
    scene: &TransportScene,
    reference: &TransportTriangle,
    candidate: &TransportTriangle,
    candidate_surface: u32,
    receiver: &TransportReceiver,
    point: [f32; 3],
) -> bool {
    same_lighting_plane(reference, candidate)
        && reference.transmissive == candidate.transmissive
        && scene.same_surface_material(
            receiver.surface,
            candidate_surface,
            receiver.albedo,
            candidate.albedo,
        )
        && dot(receiver.normal, candidate.shading_normal_at(point)) >= super::SHARED_NORMAL_DOT
}

/// Clip the footprint to contiguous compatible geometric support, including
/// coplanar triangles across an internal diagonal. A BVH-local interval union
/// prevents taps from jumping over a real opening to another piece of wall.
/// Every tap remains in the integral; unsupported extension clips to the first
/// physical boundary rather than discarding the sample or folding a chart UV.
pub(super) fn supported_point(
    scene: &TransportScene,
    receiver: &TransportReceiver,
    from: [f32; 3],
    to: [f32; 3],
    intervals: &mut Vec<(f32, f32)>,
) -> [f32; 3] {
    let Some(reference) = scene
        .triangles
        .get(usize::try_from(receiver.surface).unwrap_or(usize::MAX))
    else {
        return from;
    };
    let magnitude = from
        .iter()
        .chain(&to)
        .fold(1.0_f32, |current, coordinate| current.max(coordinate.abs()));
    let tolerance = 8.0 * SURFACE_OFFSET_M * magnitude;
    let minimum = [
        from[0].min(to[0]) - tolerance,
        from[1].min(to[1]) - tolerance,
        from[2].min(to[2]) - tolerance,
    ];
    let maximum = [
        from[0].max(to[0]) + tolerance,
        from[1].max(to[1]) + tolerance,
        from[2].max(to[2]) + tolerance,
    ];
    intervals.clear();
    let mut stack = [0_u32; 64];
    let mut depth = 1_usize;
    while depth > 0 {
        depth = depth.saturating_sub(1);
        let Some(node) = stack
            .get(depth)
            .and_then(|index| scene.nodes.get(usize::try_from(*index).ok()?))
        else {
            continue;
        };
        if node
            .max
            .into_iter()
            .zip(minimum)
            .zip(node.min.into_iter().zip(maximum))
            .any(|((box_high, query_low), (box_low, query_high))| {
                box_high < query_low || box_low > query_high
            })
        {
            continue;
        }
        if node.count == 0 {
            let Some(next) = stack.get_mut(depth..depth.saturating_add(2)) else {
                continue;
            };
            next.copy_from_slice(&[node.first, node.right]);
            depth = depth.saturating_add(2);
            continue;
        }
        let first = usize::try_from(node.first).unwrap_or(usize::MAX);
        let end = first.saturating_add(usize::try_from(node.count).unwrap_or(0));
        for index in scene.order.get(first..end).unwrap_or_default() {
            let Some(candidate) = scene
                .triangles
                .get(usize::try_from(*index).unwrap_or(usize::MAX))
            else {
                continue;
            };
            if !compatible_surface(scene, reference, candidate, *index, receiver, from) {
                continue;
            }
            if let Some(interval) = triangle_interval(candidate, from, to) {
                intervals.push(interval);
            }
        }
    }
    intervals.sort_by(|left, right| left.0.total_cmp(&right.0).then(left.1.total_cmp(&right.1)));
    let delta = sub(to, from);
    let distance = length(delta);
    let numerical_span = tolerance / distance.max(tolerance);
    let mut end = 0.0_f32;
    for &(start, finish) in intervals.iter() {
        if start > end + numerical_span {
            break;
        }
        end = end.max(finish);
    }
    if end >= 1.0 {
        return to;
    }
    // Land just inside a real boundary so normal separation cannot choose
    // the opposite side of its touching opaque face.
    add(from, scale(delta, (end - numerical_span).max(0.0)))
}

#[expect(
    clippy::too_many_arguments,
    reason = "one pass's immutable scene, chart domain and bounded solve budget"
)]
pub(super) fn direct_pass(
    scene: &TransportScene,
    charts: &[(LightmapPatch, Chart)],
    receivers: &[TransportReceiver],
    emitters: &[usize],
    global: bool,
    taps: u8,
    workers: usize,
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<super::Accumulator>, usize), LightmapFailure> {
    crate::engine::progress::stage(if global {
        "base direct visibility"
    } else {
        "switched direct visibility"
    });
    if emitters.is_empty() && (!global || scene.global_lights.is_empty()) {
        let work = crate::engine::progress::Work::current(receivers.len());
        if cancel.is_some_and(|flag| flag.load(super::Ordering::Relaxed)) {
            return Err(LightmapFailure::FillSize);
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        super::rtx_bake::record_empty_direct(receivers.len());
        work.advance(receivers.len());
        work.finish();
        return Ok((vec![super::Accumulator::default(); receivers.len()], 0));
    }
    if taps <= 1 {
        let centres = parallel_map(receivers.len(), workers, cancel, |index| {
            receivers
                .get(index)
                .map_or_else(DirectSample::default, |receiver| {
                    evaluate(scene, receiver, emitters, global, taps)
                })
        })?;
        let rays = centres
            .iter()
            .fold(0_usize, |sum, sample| sum.saturating_add(sample.rays));
        return Ok((
            centres.into_iter().map(|sample| sample.light).collect(),
            rays,
        ));
    }
    let mut offset = 0_usize;
    let domains = charts
        .iter()
        .enumerate()
        .map(|(index, (patch, chart))| {
            let first = offset;
            offset = offset.saturating_add(
                usize::try_from(chart.width.saturating_mul(chart.height)).unwrap_or(0),
            );
            Domain {
                first,
                patch,
                chart,
                axes: surface_axes(patch_normal(patch)),
                pitch: sample_pitch(scene, index, patch, chart),
            }
        })
        .collect::<Vec<_>>();
    let pass = FootprintPass {
        scene,
        domains,
        receivers,
        emitters,
        global,
        taps,
    };
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let assisted = match rtx_full::solve(&pass, workers, cancel)? {
        Some(field) => Some(field),
        #[cfg(target_os = "macos")]
        None => metal::solve(&pass, workers, cancel)?,
        #[cfg(target_os = "windows")]
        None => rtx::solve(&pass, workers, cancel)?,
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let assisted: Option<Vec<DirectSample>> = None;
    let refined = match assisted {
        Some(samples) => samples,
        None => super::parallel_map_init(
            receivers.len(),
            workers,
            cancel,
            || Vec::with_capacity(8),
            |intervals, index| pass.refine(index, intervals),
        )?,
    };
    let rays = refined
        .iter()
        .fold(0_usize, |sum, sample| sum.saturating_add(sample.rays));
    Ok((
        refined.into_iter().map(|sample| sample.light).collect(),
        rays,
    ))
}

struct Domain<'a> {
    first: usize,
    patch: &'a LightmapPatch,
    chart: &'a Chart,
    axes: ([f32; 3], [f32; 3]),
    pitch: f32,
}

struct FootprintPass<'a> {
    scene: &'a TransportScene,
    domains: Vec<Domain<'a>>,
    receivers: &'a [TransportReceiver],
    emitters: &'a [usize],
    global: bool,
    taps: u8,
}

#[derive(Clone, Copy)]
enum Footprint<'a> {
    Point(&'a TransportReceiver),
    Area {
        domain: &'a Domain<'a>,
        receiver: &'a TransportReceiver,
        point: [f32; 3],
    },
}

pub(super) struct FootprintGeometry {
    pub(super) position: [f32; 3],
    pub(super) ray_origin: [f32; 3],
    pub(super) normal: [f32; 3],
}

impl From<&TransportReceiver> for FootprintGeometry {
    fn from(receiver: &TransportReceiver) -> Self {
        Self {
            position: receiver.position,
            ray_origin: receiver.ray_origin,
            normal: receiver.normal,
        }
    }
}

fn stencil_offset(index: u16, axis: u16, pitch: f32) -> f32 {
    ((f32::from(index) + 0.5) / f32::from(axis) - 0.5) * pitch
}

fn integrate_stencil(
    axis: u16,
    mut sample: impl FnMut(u16, u16) -> DirectSample,
) -> (DirectSample, bool) {
    let mut result = DirectSample::default();
    let mut first_visibility = None;
    let mut visibility_edge = false;
    let weight = 1.0 / f32::from(axis.pow(2));
    for sample_v in 0..axis {
        for sample_u in 0..axis {
            let current = sample(sample_u, sample_v);
            if let Some(first) = first_visibility {
                visibility_edge |= first != current.visibility;
            } else {
                first_visibility = Some(current.visibility);
            }
            result.rays = result.rays.saturating_add(current.rays);
            add_scaled(&mut result.light, &current.light, weight);
        }
    }
    (result, visibility_edge)
}

impl FootprintPass<'_> {
    fn footprint_receiver(
        &self,
        domain: &Domain<'_>,
        receiver: &TransportReceiver,
        point: [f32; 3],
        du: f32,
        dv: f32,
        intervals: &mut Vec<(f32, f32)>,
    ) -> TransportReceiver {
        let FootprintGeometry {
            position,
            ray_origin,
            normal,
        } = self.footprint_geometry(domain, receiver, point, du, dv, intervals);
        TransportReceiver {
            position,
            ray_origin,
            normal,
            attenuation: self.scene.attenuation_at(position),
            ..*receiver
        }
    }

    fn footprint_geometry(
        &self,
        domain: &Domain<'_>,
        receiver: &TransportReceiver,
        point: [f32; 3],
        du: f32,
        dv: f32,
        intervals: &mut Vec<(f32, f32)>,
    ) -> FootprintGeometry {
        let target = add(
            point,
            add(scale(domain.axes.0, du), scale(domain.axes.1, dv)),
        );
        let supported = supported_point(self.scene, receiver, point, target, intervals);
        let geometric_normal = patch_normal(domain.patch);
        let position = receiver_position(supported, geometric_normal);
        let same_point = supported
            .iter()
            .zip(point)
            .all(|(left, right)| left.to_bits() == right.to_bits());
        let ray_origin = if same_point {
            receiver.ray_origin
        } else {
            position
        };
        let tolerance = 8.0
            * SURFACE_OFFSET_M
            * supported
                .iter()
                .fold(1.0_f32, |current, coordinate| current.max(coordinate.abs()));
        let normal = if domain.patch.kind == PatchKind::Prop {
            self.scene
                .near_surface(supported, tolerance, false, Some(geometric_normal))
                .and_then(|(_, index)| self.scene.triangles.get(index))
                .map_or(receiver.normal, |triangle| {
                    triangle.shading_normal_at(supported)
                })
        } else {
            geometric_normal
        };
        FootprintGeometry {
            position,
            ray_origin,
            normal,
        }
    }

    fn stencil(
        &self,
        domain: &Domain<'_>,
        receiver: &TransportReceiver,
        point: [f32; 3],
        axis: u16,
        intervals: &mut Vec<(f32, f32)>,
    ) -> (DirectSample, bool) {
        integrate_stencil(axis, |u, v| {
            let sample = self.footprint_receiver(
                domain,
                receiver,
                point,
                stencil_offset(u, axis, domain.pitch),
                stencil_offset(v, axis, domain.pitch),
                intervals,
            );
            evaluate(self.scene, &sample, self.emitters, self.global, self.taps)
        })
    }

    fn footprint(&self, index: usize) -> Option<Footprint<'_>> {
        let receiver = self.receivers.get(index)?;
        let domain_index = self
            .domains
            .partition_point(|domain| domain.first <= index)
            .saturating_sub(1);
        let Some(domain) = self.domains.get(domain_index) else {
            return Some(Footprint::Point(receiver));
        };
        let width = usize::try_from(domain.chart.width).unwrap_or(1).max(1);
        let height = usize::try_from(domain.chart.height).unwrap_or(1).max(1);
        let local = index.saturating_sub(domain.first);
        #[expect(
            clippy::arithmetic_side_effects,
            reason = "width is normalized with max(1), so row and column decomposition cannot divide by zero"
        )]
        let (column, row) = (local % width, local / width);
        let point = domain
            .patch
            .point_at(texel_axis(column, width), texel_axis(row, height));
        // The supported footprint lies on centre-to-tap segments. Conservatively
        // bound the entire stencil plus reconstruction offsets before doing its
        // repeated geometric support queries. Only an exactly zero local-light
        // integral is skipped; global sources always retain the complete rule.
        #[allow(
            clippy::suboptimal_flops,
            reason = "Keep the separately rounded coordinate and footprint guard used by the zero-light admission test."
        )]
        let margin = point.iter().fold(1.0_f32, |v, x| v.max(x.abs())) * (64.0 * f32::EPSILON)
            + domain.pitch * 2.0;
        if (!self.global || self.scene.global_lights.is_empty())
            && self.emitters.iter().all(|emitter_index| {
                self.scene
                    .emitters
                    .get(*emitter_index)
                    .is_none_or(|emitter| {
                        emitter.intensity <= 0.0
                            || if emitter.directional {
                                emitter.horizontal_distance(point)
                                    > emitter.range + emitter.shape.bounding_radius() + margin
                            } else {
                                length(sub(point, emitter.position))
                                    > emitter.range + emitter.shape.bounding_radius() + margin
                            }
                    })
            })
        {
            return None;
        }
        Some(Footprint::Area {
            domain,
            receiver,
            point,
        })
    }

    const fn base_axis(&self) -> u16 {
        if self.taps >= 3 { 4 } else { 2 }
    }

    fn refine(&self, index: usize, intervals: &mut Vec<(f32, f32)>) -> DirectSample {
        match self.footprint(index) {
            None => DirectSample::default(),
            Some(Footprint::Point(receiver)) => {
                evaluate(self.scene, receiver, self.emitters, self.global, self.taps)
            }
            Some(Footprint::Area {
                domain,
                receiver,
                point,
            }) => {
                let (base, edge) =
                    self.stencil(domain, receiver, point, self.base_axis(), intervals);
                self.refine_area(domain, receiver, point, intervals, base, edge)
            }
        }
    }

    /// Refine only a real visibility difference within the complete bounded
    /// base stencil. Even identical corners may hide lit interior samples.
    fn refine_area(
        &self,
        domain: &Domain<'_>,
        receiver: &TransportReceiver,
        point: [f32; 3],
        intervals: &mut Vec<(f32, f32)>,
        base: DirectSample,
        visibility_edge: bool,
    ) -> DirectSample {
        if self.taps >= 3 && visibility_edge {
            let (fine, _) = self.stencil(domain, receiver, point, 8, intervals);
            // Centred 4x4 and 8x8 quadrature positions are not nested. The
            // combined 80-position rule retains every already-detected thin
            // opening/caster, weighting each position equally. Replacing the
            // base estimate could lose geometry between the fine positions.
            let mut refined = DirectSample {
                rays: base.rays.saturating_add(fine.rays),
                ..DirectSample::default()
            };
            add_scaled(&mut refined.light, &base.light, 0.2);
            add_scaled(&mut refined.light, &fine.light, 0.8);
            return refined;
        }
        base
    }
}

/// Legacy chart-local extension retained for analytical callers. Production
/// footprints use the physical surface frame instead.
pub(super) fn footprint_point(patch: &LightmapPatch, u: f32, v: f32) -> [f32; 3] {
    if patch.triangle {
        return patch.point_at(u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    }
    add(
        patch.origin,
        add(
            scale(patch.u_axis, u),
            add(
                scale(patch.v_axis, v),
                scale(patch.diagonal_correction, u.min(v)),
            ),
        ),
    )
}
