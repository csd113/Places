//! Surface frames preserve the source pigment independently of emission.

use super::model_triangle_vertices;
use crate::engine::gltf::PropVertex;
use crate::engine::materials::{MaterialAlpha, MaterialEmission, MaterialResponse};
use crate::engine::package::{mesh, props};
use crate::engine::render::{
    LevelMesh, LevelMeshBatches, LevelMeshRange, PropMeshBatch, PropSubmeshBatch, SurfaceKey,
    SurfaceKind, Vertex,
};
use crate::engine::spatial::Aabb;

fn model_vertices() -> Result<Vec<Vertex>, String> {
    let source = [
        PropVertex {
            pos: [-0.2, -0.5, 0.0],
            normal: Some([0.0, 1.0, 0.0]),
            color: [0.25, 0.5, 0.75, 1.0],
            uv: [0.0, 0.0],
        },
        PropVertex {
            pos: [0.2, -0.5, 0.0],
            normal: Some([0.0, 1.0, 0.0]),
            color: [0.75, 0.5, 0.25, 1.0],
            uv: [1.0, 0.0],
        },
        PropVertex {
            pos: [0.0, -0.5, 0.2],
            normal: Some([0.0, 1.0, 0.0]),
            color: [0.5, 0.75, 0.25, 1.0],
            uv: [0.0, 1.0],
        },
    ];
    let transform = glam::Mat4::IDENTITY;
    model_triangle_vertices(source.each_ref(), &transform, &transform)
        .map(|vertices| vertices.to_vec())
        .ok_or_else(|| "missing model triangle".into())
}

#[test]
fn neutral_model_color_roundtrips_through_both_geometry_codecs() -> Result<(), String> {
    let red = model_vertices()?;
    assert_eq!(
        red.first()
            .ok_or("missing model vertex")?
            .color
            .map(f32::to_bits),
        [0.25_f32, 0.5, 0.75, 1.0].map(f32::to_bits),
        "source-model vertex pigment survives frame generation"
    );

    let bounds = Aabb {
        min: [-0.2, -0.5, 0.0],
        max: [0.2, -0.5, 0.2],
    };
    let mesh = LevelMesh {
        ranges: vec![LevelMeshRange {
            key: SurfaceKey::bare(SurfaceKind::Floor),
            vertices: red.clone(),
            indices: vec![0, 1, 2],
            bounds,
        }],
        batches: LevelMeshBatches::default(),
        vertex_count: 3,
        index_count: 3,
    };
    let mesh_encoded = mesh::write_mesh(&mesh)?;
    assert_eq!(
        mesh::read_mesh(&mesh_encoded)?.ranges,
        mesh.ranges,
        "Mesh geometry preserves the original per-vertex pigment and coverage"
    );

    let batch = PropMeshBatch {
        model: "models/caustics-test.glb".to_string(),
        light_control: None,
        casts_static_lighting: true,

        textures: Vec::new(),
        source_primitives: Vec::new(),
        submeshes: vec![PropSubmeshBatch {
            response: MaterialResponse::default(),
            texture: None,
            emission: MaterialEmission::default(),
            alpha: MaterialAlpha::default(),
            first_index: 0,
            index_count: 3,
        }],
        vertices: (red).into(),
        indices: (vec![0, 1, 2]).into(),
        bounds,
    };
    let props_encoded = props::write_props(std::slice::from_ref(&batch))?;
    let props_decoded = props::read_props(&props_encoded)?;
    assert_eq!(
        props_decoded
            .first()
            .ok_or("missing decoded batch")?
            .vertices,
        batch.vertices,
        "PLMP palette storage preserves lit and neutral factors independently"
    );
    check_legacy_props(&props_encoded)?;
    Ok(())
}

// Reject the old signature even when its numeric version collides with revision 1.
fn check_legacy_props(encoded: &[u8]) -> Result<(), String> {
    let mut legacy = encoded.to_vec();
    legacy
        .get_mut(..4)
        .ok_or("missing props signature")?
        .copy_from_slice(b"PLMP");
    assert!(props::read_props(&legacy).is_err());
    let mut unsupported = encoded.to_vec();
    unsupported
        .get_mut(4..6)
        .ok_or("missing props version")?
        .copy_from_slice(&1_u16.to_le_bytes());
    assert!(props::read_props(&unsupported).is_err());
    Ok(())
}

#[test]
fn superseded_mesh_signature_is_rejected_and_neutral_rgb_rejects_nan() -> Result<(), String> {
    let vertex = Vertex {
        color: [0.1, 0.8, 0.2, 1.0],
        ..Vertex::UNLIT
    };
    let mesh = LevelMesh {
        ranges: vec![LevelMeshRange {
            key: SurfaceKey::bare(SurfaceKind::Floor),
            vertices: vec![vertex],
            indices: vec![0, 0, 0],
            bounds: Aabb::from_point([0.0; 3]),
        }],
        batches: LevelMeshBatches::default(),
        vertex_count: 1,
        index_count: 3,
    };
    let mesh_encoded = mesh::write_mesh(&mesh)?;
    let mut legacy = mesh_encoded.clone();
    legacy
        .get_mut(..4)
        .ok_or("missing mesh signature")?
        .copy_from_slice(b"PLMW");
    assert!(
        mesh::read_mesh(&legacy).is_err(),
        "superseded layouts require recompilation even at revision 1"
    );
    let mut unsupported = mesh_encoded.clone();
    unsupported
        .get_mut(4..6)
        .ok_or("missing mesh version")?
        .copy_from_slice(&2_u16.to_le_bytes());
    assert!(mesh::read_mesh(&unsupported).is_err());
    let mut invalid = mesh_encoded;
    let factor = invalid
        .windows(4)
        .position(|bytes| bytes == 0.1_f32.to_le_bytes())
        .ok_or("missing neutral marker")?;
    invalid
        .get_mut(factor..factor.saturating_add(4))
        .ok_or("missing neutral factor")?
        .copy_from_slice(&f32::NAN.to_le_bytes());
    assert!(
        mesh::read_mesh(&invalid).is_err(),
        "untrusted nonfinite neutral factors are rejected"
    );
    Ok(())
}
