use super::{CharacterAnimator, Mat4, Quat, Vec3};
use crate::engine::gltf::{PropModel, PropNode, PropSkin};

#[test]
fn chained_edits_match_complete_recomposition_with_a_moving_mesh() -> Result<(), String> {
    // The parent of the first joint comes later in the file. The sibling
    // must follow that parent even though the solver never edits it.
    let node = |name: &str, parent| PropNode {
        name: name.into(),
        parent,
        children: Vec::new(),
        translation: [0., 1., 0.],
        rotation: Quat::IDENTITY.to_array(),
        scale: [1.; 3],
    };
    let model = PropModel {
        skin: Some(PropSkin {
            source_vertices: Vec::new(),
            joints: vec![0, 2, 3],
            nodes: vec![
                node("ankle", Some(2)),
                node("mesh", None),
                node("hip", None),
                node("sibling", Some(2)),
            ],
            inverse_bind: vec![Mat4::IDENTITY; 3],
            root: Some(2),
            mesh_node: Some(1),
        }),
        ..PropModel::default()
    };
    let mut solver = CharacterAnimator::new(&model).ok_or("solver")?;
    let mut reference = CharacterAnimator::new(&model).ok_or("reference")?;
    let edits = [
        ("hip", Mat4::from_rotation_y(0.7)),
        ("ankle", Mat4::from_translation(Vec3::X)),
        ("mesh", Mat4::from_scale(Vec3::new(1.2, 0.8, 1.0))),
        ("missing", Mat4::IDENTITY),
    ];
    for (name, target) in edits {
        if reference.set_node_global(name, target) {
            reference.compose_globals();
            reference.compute_deltas();
        }
    }
    assert!(solver.set_node_globals(edits));
    assert_eq!(solver.revision(), reference.revision());
    assert_eq!(solver.node_globals, reference.node_globals);
    assert_eq!(solver.deltas, reference.deltas);
    assert_eq!(solver.normal_deltas, reference.normal_deltas);
    assert!(!solver.set_node_globals([("missing", Mat4::IDENTITY)]));
    assert_eq!(solver.revision(), reference.revision());
    Ok(())
}
