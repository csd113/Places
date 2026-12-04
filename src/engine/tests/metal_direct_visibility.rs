//! A speculative primitive ID cannot darken a texel unless the exact CPU
//! triangle, ray interval and tree accept it. No device or map bake is required.

use super::{Proof, ShadowSegment};
use crate::engine::lighting::transport::{TransportScene, TransportTriangle};

#[test]
fn metal_candidate_needs_an_exact_cpu_blocker() -> Result<(), String> {
    let triangle = TransportTriangle::new(
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.8; 3],
    )
    .ok_or("invalid test triangle")?;
    let scene = TransportScene::new(vec![triangle], Vec::new()).ok_or("invalid test scene")?;
    let (proof, vertices) = Proof::build(&scene, None)?;
    assert_eq!(vertices.len(), 3);
    for (origin, endpoint, blocked) in [
        ([0.0, 0.0, 2.0], [0.0, 0.0, -2.0], true),
        ([0.8, 0.5, 2.0], [0.8, 0.5, -2.0], false),
        ([0.0, 0.0, 2.0], [0.0, 0.0, 0.0], false),
    ] {
        let ray = ShadowSegment::between(origin, endpoint).ok_or("invalid test ray")?;
        assert_eq!(scene.occluded(origin, endpoint), blocked);
        assert_eq!(proof.certifies(&scene, ray, 0), blocked);
        assert!(!proof.certifies(&scene, ray, 1));
    }
    Ok(())
}
