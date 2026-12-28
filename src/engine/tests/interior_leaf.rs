//! Check the moving leaf itself, without a frame or wall to hide a gap.
use super::{DoorDef, MeshBuilder, push_interior_leaf};
use crate::engine::lighting::transport::{TransportScene, TransportTriangle};

#[test]
fn closed_interior_leaf_blocks_light_across_panel_joints() -> Result<(), String> {
    let mut def: DoorDef =
        serde_json::from_str(r#"{"id":"leaf","x":0,"z":0,"width":0.9,"height":2.1}"#)
            .map_err(|error| error.to_string())?;
    // At the smaller height only one opening can fit a recessed panel.
    for height in [2.1_f32, 0.38] {
        def.height = height;
        let mut leaf = MeshBuilder::default();
        push_interior_leaf(&mut leaf, &def, 1.0, 1.0);
        let position = |i: u16| leaf.vertices.get(usize::from(i)).map(|v| v.pos);
        let triangles = leaf
            .indices
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|&[a, b, c]| {
                TransportTriangle::new(position(a)?, position(b)?, position(c)?, [1.0; 3])
            })
            .collect();
        let scene = TransportScene::new(triangles).ok_or("invalid leaf geometry")?;
        // A vertical sweep through the centre samples every rail joint
        // at intervals smaller than the original 5 mm gap.
        let x = def.width * 0.5;
        for step in 1_u16..1024 {
            let y = height * f32::from(step) / 1024.0;
            assert!(
                scene.transmittance([x, y, -0.2], [x, y, 0.2]) < f32::EPSILON,
                "light passed through a {height} m closed leaf at {y} m"
            );
        }
    }
    Ok(())
}
