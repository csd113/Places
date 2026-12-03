//! Reserve tighter wall receiver spacing for charts crossed by a local shadow.

use super::{Chart, LightmapConfig, LightmapPatch, PatchKind};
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

/// Return chart ordinals in emission order. This preflight only chooses chart
/// resolution. The transport solve still uses the exact receiver and light
/// sampling rules for every texel.
pub fn charts_with_shadow_edges(
    scene: &TransportScene,
    emitters: &[TransportEmitter],
    charts: &[(LightmapPatch, Chart)],
    base: LightmapConfig,
) -> Vec<usize> {
    let detailed = LightmapConfig {
        texels_per_metre: base.texels_per_metre * DENSITY_FACTOR,
        ..base
    };
    // Spend at most an eighth of one atlas page in extra wall texels.
    let mut remaining_texels = base.page_edge.saturating_mul(base.page_edge) / 8;
    let mut remaining_rays = MAX_VISIBILITY_RAYS;
    let mut remaining_candidates = MAX_EMITTER_CANDIDATES;
    let mut selected = Vec::new();
    for (index, (patch, base_chart)) in charts.iter().enumerate() {
        if remaining_rays == 0 || remaining_texels == 0 {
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
        for emitter in emitters {
            if remaining_candidates == 0 || remaining_rays == 0 {
                return selected;
            }
            // Count distant emitters even when no visibility ray reaches them.
            remaining_candidates = remaining_candidates.saturating_sub(1);
            if crosses_shadow(scene, emitter, patch, normal, &mut remaining_rays) {
                remaining_texels = remaining_texels.saturating_sub(extra_texels);
                selected.push(index);
                break;
            }
        }
    }
    selected
}

fn crosses_shadow(
    scene: &TransportScene,
    emitter: &TransportEmitter,
    patch: &LightmapPatch,
    normal: [f32; 3],
    remaining_rays: &mut usize,
) -> bool {
    let [x, y, z] = patch.origin;
    let [sx, sy, sz] = emitter.position;
    let [nx, ny, nz] = normal;
    let source_side = nx.mul_add(sx - x, ny.mul_add(sy - y, nz * (sz - z)));
    if emitter.intensity <= 0.0
        || !matches!(emitter.shape, EmitterShape::Rect { u: _, v: _ })
        || source_side <= 0.0
    {
        return false;
    }
    let mut minimum = 1.0_f32;
    let mut maximum = 0.0_f32;
    for v in 0..PROBE_AXIS {
        for u in 0..PROBE_AXIS {
            let midpoint = |cell| (f32::from(cell) + 0.5) / f32::from(PROBE_AXIS);
            let position = patch.point_at(midpoint(u), midpoint(v));
            if (emitter.directional && position[1] >= emitter.position[1])
                || !emitter.reaches(position)
            {
                continue;
            }
            let throughput =
                scene.transmittance(receiver_position(position, normal), emitter.position);
            *remaining_rays = remaining_rays.saturating_sub(1);
            minimum = minimum.min(throughput);
            maximum = maximum.max(throughput);
            if maximum - minimum >= VISIBILITY_SPAN {
                return true;
            }
            if *remaining_rays == 0 {
                return false;
            }
        }
    }
    false
}
