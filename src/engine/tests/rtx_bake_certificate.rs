//! Protects the production candidate map and original leaf certification,
//! including mixed opaque/transmissive geometry. This runs without a GPU.
use super::{FiniteShadowRay, ProofIndex, TransportScene};
use crate::engine::lighting::transport::TransportTriangle;

#[test]
fn actual_opaque_certificate_excludes_transmission_and_exact_endpoint() -> Result<(), String> {
    let triangle = |z| {
        TransportTriangle::new([-1.0, -1.0, z], [1.0, -1.0, z], [0.0, 1.0, z], [0.5; 3])
            .ok_or_else(|| "test triangle was rejected".to_owned())
    };
    let glass = triangle(0.5)?.with_transmissive(true);
    let blocker = triangle(1.0)?;
    let scene = TransportScene::new(vec![glass, blocker], vec![])
        .ok_or("mixed shadow scene was rejected")?;
    let (proof, vertices) = ProofIndex::build(&scene)?;
    assert_eq!(vertices, vec![blocker.p0, blocker.p1, blocker.p2]);

    for (end, blocked) in [(0.75_f32, false), (1.0, false), (1.25, true)] {
        let origin = [0.0; 3];
        let endpoint = [0.0, 0.0, end];
        let ray = FiniteShadowRay::between(origin, endpoint).ok_or("missing test segment")?;
        assert_eq!(scene.occluded(origin, endpoint), blocked);
        assert_eq!(proof.certifies(&scene, ray, 0), blocked);
        assert!(!proof.certifies(&scene, ray, u32::MAX));
    }
    Ok(())
}
