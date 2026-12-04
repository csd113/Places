//! Reserve tighter wall receiver spacing for charts crossed by a local shadow.

use std::sync::Arc;

use super::{Chart, LightmapConfig, LightmapFailure, LightmapPatch, PatchKind};
use crate::engine::lighting::transport::{
    EmitterShape, TransportEmitter, TransportScene, patch_normal, receiver_position,
};

#[cfg(test)]
#[path = "../../tests/wall_detail.rs"]
mod tests;

pub(super) const DENSITY_FACTOR: f32 = 2.0;
const PROBE_AXIS: u16 = 6;
const MAX_EMITTER_CANDIDATES: usize = 32_768;
const MAX_VISIBILITY_RAYS: usize = 32_768;
const VISIBILITY_SPAN: f32 = 0.25;
pub(in crate::engine::lighting) const WINDOW_CANDIDATES: usize = 16;
pub(in crate::engine::lighting) const WINDOW_ORIGINS: usize = WINDOW_CANDIDATES * 36;

pub(in crate::engine::lighting) struct Candidate {
    pub endpoint: [f32; 3],
    pub first: usize,
    pub rows: usize,
}

pub(in crate::engine::lighting) struct VisibilityWindow {
    pub candidates: Vec<Candidate>,
    pub origins: Vec<[f32; 3]>,
    pub candidate_budget: usize,
    pub ray_budget: usize,
}

pub(in crate::engine::lighting) struct Prefix {
    pub candidates: usize,
    pub rays: usize,
    pub crosses: bool,
}

pub(in crate::engine::lighting) struct Selection {
    pub charts: Vec<usize>,
    pub considered_charts: usize,
    pub candidates: usize,
    pub rays: usize,
}

/// Return chart ordinals in emission order. This preflight only chooses chart
/// resolution. The transport solve still uses its ordinary rules for each texel.
///
/// # Errors
/// Returns a failure when required hardware cannot complete the preflight.
pub fn charts_with_shadow_edges(
    shadow_scene: impl FnOnce() -> Option<Arc<TransportScene>>,
    emitters: &[TransportEmitter],
    charts: &[(LightmapPatch, Chart)],
    base: LightmapConfig,
) -> Result<Vec<usize>, LightmapFailure> {
    let has_rectangles = emitters.iter().any(is_rectangle);
    let prepared_scene = has_rectangles.then(shadow_scene).flatten();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if let Some(result) = super::super::transport::rtx_bake::prepare_wall_shadows(
        prepared_scene.as_deref(),
        emitters,
        charts,
        base,
        has_rectangles,
    )? {
        return Ok(result);
    }
    let Some(scene) = prepared_scene else {
        return Ok(Vec::new());
    };
    let result = select(emitters, charts, base, |window| {
        Ok::<_, LightmapFailure>(trace_cpu(scene.as_ref(), window))
    })?;
    crate::engine::logging::info(format_args!(
        "[bake-wall-detail] execution=cpu charts={} candidates={} rays={} selected={}",
        result.considered_charts,
        result.candidates,
        result.rays,
        result.charts.len()
    ));
    Ok(result.charts)
}

/// Both backends spend only the consumed prefix, including ineligible sources.
/// This scheduler owns stable chart/rectangle order and the extra-texel budget.
pub(in crate::engine::lighting) fn select<E>(
    emitters: &[TransportEmitter],
    charts: &[(LightmapPatch, Chart)],
    base: LightmapConfig,
    mut trace: impl FnMut(&VisibilityWindow) -> Result<Prefix, E>,
) -> Result<Selection, E> {
    let detailed = LightmapConfig {
        texels_per_metre: base.texels_per_metre * DENSITY_FACTOR,
        ..base
    };
    let mut remaining_texels = base.page_edge.saturating_mul(base.page_edge) / 8;
    let mut window = VisibilityWindow {
        candidates: Vec::with_capacity(WINDOW_CANDIDATES),
        origins: Vec::with_capacity(WINDOW_ORIGINS),
        candidate_budget: MAX_EMITTER_CANDIDATES,
        ray_budget: MAX_VISIBILITY_RAYS,
    };
    let mut selected = Vec::new();
    let mut considered_charts = 0_usize;
    'charts: for (index, (patch, base_chart)) in charts.iter().enumerate() {
        if window.ray_budget == 0 || window.candidate_budget == 0 || remaining_texels == 0 {
            break;
        }
        if patch.kind != PatchKind::Wall {
            continue;
        }
        let normal = patch_normal(patch);
        if normal[1].abs() > 0.1 {
            continue;
        }
        let (width, height) = detailed.chart_texels(patch);
        let extra_texels = width
            .saturating_mul(height)
            .saturating_sub(base_chart.width.saturating_mul(base_chart.height));
        if extra_texels == 0 || extra_texels > remaining_texels {
            continue;
        }
        considered_charts = considered_charts.saturating_add(1);
        for batch in emitters.chunks(WINDOW_CANDIDATES) {
            if window.ray_budget == 0 || window.candidate_budget == 0 {
                break 'charts;
            }
            window.fill(batch, patch, normal);
            let prefix = if window.origins.is_empty() {
                Prefix {
                    candidates: window.candidates.len(),
                    rays: 0,
                    crosses: false,
                }
            } else {
                trace(&window)?
            };
            window.candidate_budget = window.candidate_budget.saturating_sub(prefix.candidates);
            window.ray_budget = window.ray_budget.saturating_sub(prefix.rays);
            if prefix.crosses {
                remaining_texels = remaining_texels.saturating_sub(extra_texels);
                selected.push(index);
                break;
            }
        }
    }
    Ok(Selection {
        charts: selected,
        considered_charts,
        candidates: MAX_EMITTER_CANDIDATES.saturating_sub(window.candidate_budget),
        rays: MAX_VISIBILITY_RAYS.saturating_sub(window.ray_budget),
    })
}

impl VisibilityWindow {
    fn fill(&mut self, emitters: &[TransportEmitter], patch: &LightmapPatch, normal: [f32; 3]) {
        self.candidates.clear();
        self.origins.clear();
        for emitter in emitters.iter().take(self.candidate_budget) {
            let first = self.origins.len();
            sample_footprint(&mut self.origins, emitter, patch, normal);
            self.candidates.push(Candidate {
                endpoint: emitter.position,
                first,
                rows: self.origins.len().saturating_sub(first),
            });
        }
    }
}

const fn is_rectangle(emitter: &TransportEmitter) -> bool {
    matches!(emitter.shape, EmitterShape::Rect { u: _, v: _ })
}

fn sample_footprint(
    origins: &mut Vec<[f32; 3]>,
    emitter: &TransportEmitter,
    patch: &LightmapPatch,
    normal: [f32; 3],
) {
    let [x, y, z] = patch.origin;
    let [sx, sy, sz] = emitter.position;
    let [nx, ny, nz] = normal;
    let source_side = nx.mul_add(sx - x, ny.mul_add(sy - y, nz * (sz - z)));
    if emitter.intensity <= 0.0 || !is_rectangle(emitter) || source_side <= 0.0 {
        return;
    }
    for v in 0..PROBE_AXIS {
        for u in 0..PROBE_AXIS {
            let midpoint = |cell| (f32::from(cell) + 0.5) / f32::from(PROBE_AXIS);
            let position = patch.point_at(midpoint(u), midpoint(v));
            if (emitter.directional && position[1] >= emitter.position[1])
                || !emitter.reaches(position)
            {
                continue;
            }
            origins.push(receiver_position(position, normal));
        }
    }
}

fn trace_cpu(scene: &TransportScene, window: &VisibilityWindow) -> Prefix {
    let mut prefix = Prefix {
        candidates: 0,
        rays: 0,
        crosses: false,
    };
    for candidate in &window.candidates {
        if prefix.rays == window.ray_budget {
            break;
        }
        prefix.candidates = prefix.candidates.saturating_add(1);
        let origins = window
            .origins
            .iter()
            .skip(candidate.first)
            .take(candidate.rows);
        let mut minimum = 1.0_f32;
        let mut maximum = 0.0_f32;
        for &origin in origins.take(window.ray_budget.saturating_sub(prefix.rays)) {
            let throughput = scene.transmittance(origin, candidate.endpoint);
            prefix.rays = prefix.rays.saturating_add(1);
            minimum = minimum.min(throughput);
            maximum = maximum.max(throughput);
            if maximum - minimum >= VISIBILITY_SPAN {
                prefix.crosses = true;
                return prefix;
            }
        }
    }
    prefix
}
