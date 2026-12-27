//! Powered materials need independent owners while hardware stays shared.
use super::*;

#[test]
fn power_identity_separates_luminous_owners_and_keeps_hardware_shared() {
    use crate::engine::materials::{MaterialAlpha, MaterialEmission, MaterialResponse};
    let mut part = crate::engine::render::PropSubmeshBatch {
        response: MaterialResponse::NONE,
        texture: Some(0),
        emission: MaterialEmission::NONE,
        alpha: MaterialAlpha::OPAQUE,
        first_index: 0,
        index_count: 3,
    };
    let identity = |primitive: &crate::engine::render::PropSubmeshBatch, owner| {
        PropMaterialIdentity::new(primitive, &[2], 1, owner, false)
    };
    assert_eq!(identity(&part, Some(1)), identity(&part, Some(2)));
    assert_ne!(
        identity(&part, None),
        PropMaterialIdentity::new(&part, &[2], 1, None, true)
    );
    part.emission = MaterialEmission::new([1.0; 3], 0.65);
    assert_ne!(identity(&part, Some(1)), identity(&part, Some(2)));
    assert_ne!(identity(&part, Some(1)), identity(&part, None));
    assert_eq!(identity(&part, Some(1)).texture, 2);
}
