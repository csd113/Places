use super::{CharacterAnimator, PropModel, positions, skin_sources};
use crate::engine::gltf::{PropNode, PropVertex};
use glam::{Mat4, Vec3};

#[test]
fn coincident_vertices_keep_their_exact_joint_weights_and_order() -> Result<(), String> {
    let node = |name: &str| PropNode {
        name: name.into(),
        parent: None,
        children: Vec::new(),
        translation: [0.; 3],
        rotation: [0., 0., 0., 1.],
        scale: [1.; 3],
    };
    let vertex = PropVertex {
        pos: [0., 1., 0.],
        normal: None,
        color: [1.; 4],
        uv: [0.; 2],
    };
    let model = PropModel {
        nodes: vec![node("a"), node("b")],
        vertices: vec![
            vertex,
            vertex,
            vertex,
            PropVertex {
                uv: [1.; 2],
                ..vertex
            },
            PropVertex {
                pos: [-0., 1., 0.],
                ..vertex
            },
            vertex,
        ],
        joints: vec![
            [0, 1, 0, 0],
            [1, 0, 0, 0],
            [0, 1, 0, 0],
            [0, 1, 0, 0],
            [0; 4],
            [0; 4],
        ],
        weights: vec![
            [1., 0., 0., 0.],
            [1., 0., 0., 0.],
            [0.5, 0.5, 0., 0.],
            [1., 0., 0., 0.],
            [0.; 4],
            [0.; 4],
        ],
        ..PropModel::default()
    };
    let mut animator = CharacterAnimator::new(&model).ok_or("rig")?;
    let sources = skin_sources(&model)?;
    let mut points = Vec::new();
    for offset in [Vec3::X, Vec3::Y] {
        assert!(animator.set_node_global("a", Mat4::from_translation(offset)));
        positions(&model, &animator, &sources, &mut points)?;
        let expected = model
            .vertices
            .iter()
            .zip(&model.joints)
            .zip(&model.weights)
            .map(|((v, j), w)| animator.skin_position(*j, *w, v.pos).map(f32::to_bits))
            .collect::<Vec<_>>();
        assert_eq!(
            points
                .iter()
                .map(|p| p.to_array().map(f32::to_bits))
                .collect::<Vec<_>>(),
            expected
        );
    }
    Ok(())
}
