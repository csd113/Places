//! Guard the selective wall upgrade from charging atlas space to fully lit or
//! fully occluded walls. A half-plane blocker and under 100 visibility rays
//! distinguish these cases without an editor export or a map bake.

use super::{VisibilityWindow, charts_with_shadow_edges, patch_normal, trace_cpu};
use crate::engine::lighting::light::LightFalloff;
use crate::engine::lighting::lightmap::{ChartAllocator, LightmapConfig, LightmapPatch, PatchKind};
use crate::engine::lighting::transport::{
    EmitterShape, TransportEmitter, TransportScene, TransportTriangle,
};
use crate::engine::quality::QualityProfile;

#[test]
fn only_wall_crossed_by_shadow_gets_finer_receivers() -> Result<(), String> {
    let source = TransportEmitter {
        position: [0.0, 2.0, 2.0],
        shape: EmitterShape::Rect {
            u: [0.1, 0.0, 0.0],
            v: [0.0, 0.0, 0.1],
        },
        color: [1.0; 3],
        intensity: 1.0,
        range: 10.0,
        falloff: LightFalloff::Constant,
        height_factor: 1.0,
        directional: true,
        switchable: None,
    };
    let bottom_left = [-4.0, 0.0, 1.0];
    let bottom_right = [0.0, 0.0, 1.0];
    let top_right = [0.0, 3.0, 1.0];
    let blocker = vec![
        TransportTriangle::new(bottom_left, bottom_right, top_right, [0.0; 3])
            .ok_or("first blocker face")?,
        TransportTriangle::new(bottom_left, top_right, [-4.0, 3.0, 1.0], [0.0; 3])
            .ok_or("second blocker face")?,
    ];
    let scene = TransportScene::new(blocker, vec![source]).ok_or("scene")?;
    let config = LightmapConfig::for_profile(QualityProfile::Full);
    let mut allocator = ChartAllocator::new(config);
    let mut charts = Vec::new();
    for (left, right) in [(1.0, 2.0), (-0.5, 0.5), (-2.0, -1.0)] {
        let patch = LightmapPatch::from_quad(
            PatchKind::Wall,
            [
                [left, 0.0, 0.0],
                [right, 0.0, 0.0],
                [right, 1.5, 0.0],
                [left, 1.5, 0.0],
            ],
            None,
        )
        .ok_or("wall patch")?;
        let chart = allocator.allocate(&patch).ok_or("chart allocation")?;
        charts.push((patch, chart));
    }

    let (split_patch, _) = charts.get(1).ok_or("split wall patch missing")?;
    let point = TransportEmitter {
        shape: EmitterShape::Point,
        ..source
    };
    let mut window = VisibilityWindow {
        candidates: Vec::new(),
        origins: Vec::new(),
        candidate_budget: 3,
        ray_budget: 3,
    };
    window.fill(
        &[point, source, source],
        split_patch,
        patch_normal(split_patch),
    );
    let before_edge = trace_cpu(&scene, &window);
    assert_eq!(
        (
            before_edge.candidates,
            before_edge.rays,
            before_edge.crosses
        ),
        (2, 3, false)
    );

    window.ray_budget = 4;
    let at_edge = trace_cpu(&scene, &window);
    assert_eq!(
        (at_edge.candidates, at_edge.rays, at_edge.crosses),
        (2, 4, true)
    );

    assert_eq!(
        charts_with_shadow_edges(
            || Some(std::sync::Arc::new(scene)),
            &[source],
            &charts,
            config
        )
        .map_err(|error| error.name().to_owned())?,
        [1]
    );
    Ok(())
}
