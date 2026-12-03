//! Protects the production candidate map and original leaf certification,
//! including mixed opaque/transmissive geometry. This runs without a GPU.
use super::{FiniteShadowRay, ProofIndex, TransportScene};
use crate::engine::lighting::transport::{
    TransportAlphaSurface, TransportTextureAddress, TransportTriangle,
};
use crate::engine::materials::{AlphaMode, MaterialAlpha};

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

// Protect the unchecked mode's material routing without a GPU or a map bake.
// A blended blocker must keep CPU throughput even when the opaque GPU AS misses.
#[test]
fn unchecked_routes_segments_reaching_mask_or_blend_to_cpu() -> Result<(), String> {
    let triangle = |z| {
        TransportTriangle::new([-1.0, -1.0, z], [1.0, -1.0, z], [0.0, 1.0, z], [0.5; 3])
            .ok_or_else(|| "test triangle was rejected".to_owned())
    };
    let origin = [0.0; 3];
    let segment = |end| FiniteShadowRay::between(origin, end).ok_or("missing segment");
    for (mode, throughput) in [(AlphaMode::Cutout, 0.0_f32), (AlphaMode::Blend, 0.5)] {
        let surface = TransportAlphaSurface {
            alpha: MaterialAlpha {
                mode,
                opacity: 0.5,
                cutoff: 0.25,
            },
            image: None,
            uv: [[0.0; 2]; 3],
            vertex_alpha: [1.0; 3],
            address: TransportTextureAddress::Clamp,
        };
        let opaque = triangle(3.0)?;
        let scene = TransportScene::new(vec![triangle(1.0)?, opaque], vec![])
            .and_then(|scene| scene.with_surface_alpha(vec![Some(surface), None]))
            .ok_or("mixed shadow scene was rejected")?;
        let (proof, vertices) = ProofIndex::build(&scene)?;
        assert_eq!(vertices, vec![opaque.p0, opaque.p1, opaque.p2]);
        let target = [0.0, 0.0, 2.0];
        assert!(
            proof.needs_material_fallback(segment(target)?),
            "covered ray must use CPU visibility"
        );
        assert!(
            !proof.needs_material_fallback(segment([0.0, 0.0, 0.5])?),
            "ray ending before the alpha surface should remain GPU eligible"
        );
        assert_eq!(
            scene.transmittance(origin, target).to_bits(),
            throughput.to_bits()
        );
    }
    Ok(())
}
