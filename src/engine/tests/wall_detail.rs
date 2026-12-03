//! Guard the selective wall upgrade from charging atlas space to fully lit or
//! fully occluded walls. A half-plane blocker and under 100 visibility rays
//! distinguish these cases without an editor export or a map bake.

use super::charts_with_shadow_edges;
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

    assert_eq!(
        charts_with_shadow_edges(&scene, &[source], &charts, config),
        [1]
    );
    Ok(())
}
