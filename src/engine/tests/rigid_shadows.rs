use super::{Arc, DynamicMesh, Mat4, Rigid, Vec3};
use crate::engine::{
    gltf::{PropModel, PropSubmesh, PropVertex},
    materials::{MaterialAlpha, MaterialEmission, MaterialResponse},
    props::LoadedPropAsset,
    render::common::dynamic::DynamicMesh,
};

// Two upright rails and a transparent pane touching both. The second triangle
// of each rail has its own vertices, as it would across an atlas seam.
fn frame() -> Arc<LoadedPropAsset> {
    let rail = |x, end| {
        [
            [x, 0., 0.],
            [end, 0., 0.],
            [x, 1., 0.],
            [x, 1., 0.],
            [end, 0., 0.],
            [end, 1., 0.],
        ]
    };
    let opaque = PropSubmesh {
        double_sided: true,
        response: MaterialResponse::default(),
        material: 0,
        texture: None,
        emission: MaterialEmission::NONE,
        alpha: MaterialAlpha::OPAQUE,
        first_index: 0,
        index_count: 12,
    };
    let glass = PropSubmesh {
        alpha: MaterialAlpha::blend(0.2),
        first_index: 12,
        index_count: 6,
        ..opaque
    };
    Arc::new(LoadedPropAsset {
        model_path: "frame.glb".into(),
        model: PropModel {
            vertices: [rail(-1., -0.9), rail(0.9, 1.), rail(-0.9, 0.9)]
                .into_iter()
                .flatten()
                .map(|pos| PropVertex {
                    pos,
                    normal: None,
                    color: [1.; 4],
                    uv: [0.; 2],
                })
                .collect(),
            indices: (0..18).collect(),
            submeshes: vec![opaque, glass],
            ..PropModel::default()
        },
    })
}

#[test]
fn rotated_prop_preserves_the_opening_between_solid_parts() -> Result<(), String> {
    let mesh = DynamicMesh::from_asset(&frame()).ok_or("missing prop mesh")?;
    let proxy = Rigid::new(&mesh);
    let origin = Vec3::new(3., 2., 1.);
    let rotation = Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2);
    let model = Mat4::from_translation(origin).mul_mat4(&rotation);
    let mut parts = Vec::new();
    proxy.place(model, 0, &mut parts);
    assert_eq!(parts.len(), 2);
    for z in [0.05, 1.95] {
        let expected = Vec3::new(3., 2.5, z);
        assert!(
            parts
                .iter()
                .any(|part| Vec3::from(part.a).distance(expected) < 0.001)
        );
    }
    for part in &parts {
        let extent = part.hull.iter().map(|axis| axis[2].abs()).sum::<f32>();
        assert!((0.049..0.051).contains(&extent));
    }
    Ok(())
}
