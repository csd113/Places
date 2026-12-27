//! The important limit is cumulative occupancy of a destination chunk. The
//! source quad and even the total number of uploaded indices can look correct
//! when neither half of the draw contains a complete source triangle.
use super::{DecalUpload, pack_decal_ranges};
use crate::engine::{
    level::LevelDef,
    loader::{LevelEntry, LevelSourceType, LoadedLevel, PropCatalog},
    materials::MaterialTable,
    package::mesh::{read_mesh, write_mesh},
    render::{
        BatchRange, LevelMesh, LevelMeshBatches, LevelMeshRange, MaterialRenderState, SurfaceKey,
        SurfaceKind, Vertex,
        common::{
            MeshChunk, MeshPacker, light_transport::build_surface_scene, materials::BatchPass,
            occlusion::Occluders,
        },
        wgpu::world::{WorldUpload, pack_world_ranges},
    },
    spatial::{Aabb, MAX_INDEX_VERTICES},
};
use std::sync::Arc;

const QUAD: [u16; 6] = [0, 1, 2, 0, 2, 3];

fn corners() -> [Vertex; 4] {
    [[-2.0, -2.0], [2.0, -2.0], [2.0, 2.0], [-2.0, 2.0]]
        .map(|[x, y]| Vertex::new([x, y, 2.0], [0.3, 0.6, 0.9, 1.0], [x, y]))
}

fn expand(
    packer: &MeshPacker,
    ordinal: usize,
    start: u32,
    count: u32,
) -> Result<Vec<Vertex>, String> {
    let chunk = packer.chunks.get(ordinal).ok_or("invalid chunk")?;
    assert!(chunk.vertices.len() <= MAX_INDEX_VERTICES);
    assert_eq!(count % 3, 0, "incomplete draw");
    assert_eq!(start % 3, 0, "draw begins inside a triangle");
    let from = usize::try_from(start).map_err(|e| e.to_string())?;
    let end = usize::try_from(start.checked_add(count).ok_or("draw overflow")?)
        .map_err(|e| e.to_string())?;
    chunk
        .indices
        .get(from..end)
        .ok_or("invalid draw span")?
        .iter()
        .map(|&i| {
            chunk
                .vertices
                .get(usize::from(i))
                .copied()
                .ok_or_else(|| "bad rebase".into())
        })
        .collect()
}

fn check_placement(
    free: usize,
    vertices: &[Vertex],
    indices: &[u16],
    counts: &[i32],
) -> Result<MeshPacker, String> {
    let mut packer = MeshPacker {
        chunks: vec![MeshChunk {
            vertices: vec![Vertex::UNLIT; MAX_INDEX_VERTICES.saturating_sub(free)],
            indices: vec![0, 1, 2],
        }],
    };
    let draws = packer.push(vertices, indices);
    assert_eq!(
        draws.iter().map(|p| p.index_count).collect::<Vec<_>>(),
        counts,
        "free slots {free}"
    );
    let mut actual = Vec::new();
    for draw in draws {
        let chunk = packer.chunks.get(draw.chunk).ok_or("missing chunk")?;
        assert_eq!(
            i32::try_from(chunk.vertices.len()).ok(),
            draw.vertex_start.checked_add(draw.vertex_count)
        );
        actual.extend(expand(
            &packer,
            draw.chunk,
            u32::try_from(draw.index_start).map_err(|e| e.to_string())?,
            u32::try_from(draw.index_count).map_err(|e| e.to_string())?,
        )?);
    }
    let expected = indices
        .iter()
        .map(|&i| vertices.get(usize::from(i)).copied())
        .collect::<Option<Vec<_>>>()
        .ok_or("invalid source")?;
    assert_eq!(actual, expected);
    Ok(packer)
}

#[test]
fn complete_triangles_and_only_necessary_rebases_at_chunk_boundaries() -> Result<(), String> {
    for free in 0_usize..=4 {
        let counts: &[i32] = if free == 3 { &[3, 3] } else { &[6] };
        let packer = check_placement(free, &corners(), &QUAD, counts)?;
        let first = packer.chunks.first().ok_or("first buffer")?;
        assert_eq!(
            first.vertices.len(),
            if free < 3 {
                MAX_INDEX_VERTICES.saturating_sub(free)
            } else {
                MAX_INDEX_VERTICES
            }
        );
        assert_eq!(packer.chunks.len(), if free == 4 { 1 } else { 2 });
    }
    Ok(())
}

#[test]
fn highest_slot_can_be_used_repeatedly_even_when_completely_full() -> Result<(), String> {
    let mut vs = corners().to_vec();
    vs.extend([4_u16, 5, 6, 7].map(|n| Vertex {
        pos: [f32::from(n), 2.0, 2.0],
        ..Vertex::UNLIT
    }));
    let indices = [0, 1, 2, 0, 2, 3, 0, 4, 5, 0, 5, 3, 0, 6, 7, 0, 7, 3];
    let packer = check_placement(8, &vs, &indices, &[18_i32])?;
    let [only] = packer.chunks.as_slice() else {
        return Err("unnecessary split".into());
    };
    assert_eq!(only.vertices.len(), MAX_INDEX_VERTICES);
    assert_eq!(only.indices.iter().filter(|&&i| i == u16::MAX).count(), 2);
    let repeated = check_placement(1, &vs, &[1, 1, 1, 1, 1, 1], &[6_i32])?;
    assert_eq!(repeated.chunks.len(), 1);
    Ok(())
}

fn decoded_mesh(kind: SurfaceKind, prefix: u16) -> Result<LevelMesh, String> {
    let first = LevelMeshRange {
        key: SurfaceKey::new(kind, 0).with_occlusion(false),
        vertices: vec![Vertex::UNLIT; usize::from(prefix)],
        indices: (0..prefix)
            .chain(std::iter::repeat(0))
            .take(65_535)
            .collect(),
        bounds: Aabb::from_point([0.0; 3]),
    };
    let second = LevelMeshRange {
        key: SurfaceKey::new(kind, 1),
        vertices: corners().to_vec(),
        indices: QUAD.to_vec(),
        bounds: Aabb {
            min: [-2.0, -2.0, 2.0],
            max: [2.0, 2.0, 2.0],
        },
    };
    let mut batches = LevelMeshBatches::default();
    let batch = BatchRange {
        start: 0,
        count: 65_541,
    };
    if kind == SurfaceKind::Decal {
        batches.decal_batch = batch;
    } else {
        batches.wall_batch = batch;
    }
    let vertex_count = usize::from(prefix).saturating_add(4);
    let bytes = write_mesh(&LevelMesh {
        ranges: vec![first, second],
        batches,
        vertex_count,
        index_count: 65_541,
    })?;
    // PMW1/4 header, two range headers, 64-byte wire vertices and u16 indices.
    assert_eq!(
        bytes.len(),
        (66_usize + 2 * 40 + 65_541 * 2).saturating_add(vertex_count.saturating_mul(64))
    );
    read_mesh(&bytes)
}

#[test]
fn ordered_world_and_both_decal_uploads_keep_the_checked_range() -> Result<(), String> {
    // With three slots left, the first triangle fits and we need two
    // complete draws of the same original range. With two, both go next.
    check_uploads(65_533, 2)?;
    check_uploads(65_534, 1)
}

fn check_uploads(vertices: u16, expected_draws: usize) -> Result<(), String> {
    let level=LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"pack","name":"Pack","rooms":[{"width":4,"depth":4,"height":3}],"spawn":{"x":1,"z":1}}"#).map_err(|e|e.to_string())?;
    let mesh = decoded_mesh(SurfaceKind::Wall, vertices)?;
    let water = crate::engine::render::common::water::WaterSheets::default();
    let (packed, draws) = pack_world_ranges(&mesh, &MaterialRenderState::default(), &water);
    // 65,541 indices total. In either split, exactly one index buffer
    // ends in an odd triangle and therefore needs two bytes of padding.
    let vertex_count = if expected_draws == 2 {
        65_539_usize
    } else {
        65_538
    };
    let resident = vertex_count.saturating_mul(68).saturating_add(131_084);
    let upload = WorldUpload::new(&mesh, &MaterialRenderState::default(), false, water);
    assert_eq!(upload.geometry_bytes(), resident, "aligned world storage");
    let (prefix, placed) = draws.split_first().ok_or("missing prefix")?;
    assert_eq!(prefix.range, 0);
    assert!(!prefix.surface_key().casts_shadow());
    assert_eq!(placed.len(), expected_draws);
    let original = mesh.ranges.get(1).ok_or("missing range")?;
    let expected = mesh.triangles_for_key(original.key);
    let mut uploaded = Vec::new();
    for draw in placed {
        assert_eq!(draw.range, 1);
        assert_eq!(draw.bounds, original.bounds);
        assert_eq!(draw.surface_key(), original.key);
        assert!(draw.surface_key().casts_shadow());
        assert_eq!(draw.pass, BatchPass::Opaque);
        uploaded.extend(expand(
            &packed,
            draw.chunk,
            draw.index_start,
            draw.index_count,
        )?);
    }
    assert_eq!(uploaded, expected);

    let materials = MaterialTable::default();
    let (rays, _) =
        build_surface_scene(&level, &mesh, &[], &materials).ok_or("missing transport")?;
    assert_eq!(rays.triangle_count(), 2);
    let coverage = Occluders::new(
        uploaded
            .as_chunks::<3>()
            .0
            .iter()
            .map(|tri| tri.map(|v| v.pos)),
    );
    let view = coverage.view(glam::Vec3::ZERO, glam::Mat4::IDENTITY);
    for (x, y, hit) in [
        (-1.0_f32, 1.0_f32, true),
        (1.0, -1.0, true),
        (5.0, 0.0, false),
    ] {
        let target = [x, y, 4.0];
        assert_eq!(rays.occluded([0.0; 3], target), hit);
        assert_eq!(view.hides(&Aabb::from_point(target)), hit);
    }
    let loaded = LoadedLevel {
        entry: LevelEntry {
            id: level.id.clone(),
            name: level.name.clone(),
            author: level.author.clone(),
            source_type: LevelSourceType::Installed,
            path: std::path::PathBuf::new(),
            retained_file: None,
        },
        project_id: None,
        project_map_name: None,
        package_identity: None,
        level,
        catalog: Arc::new(PropCatalog::builtin()),
        materials,
        light_sheets: vec![],
    };
    let decals = decoded_mesh(SurfaceKind::Decal, vertices)?;
    let (immediate, flat) = pack_decal_ranges(&decals);
    let staged = DecalUpload::prepare(&loaded, &decals);
    assert_eq!(
        usize::try_from(staged.geometry_bytes()).ok(),
        Some(resident),
        "aligned decal storage"
    );
    let reference = decals.ranges.last().ok_or("decal")?;
    assert!(!reference.key.casts_shadow());
    for (buffers, list) in [(&immediate, &flat), (&staged.packer, &staged.value.draws)] {
        let (_, sheets) = list.split_first().ok_or("empty decals")?;
        assert_eq!(sheets.len(), expected_draws);
        let mut decal_vertices = Vec::new();
        for sheet in sheets {
            assert_eq!((sheet.sheet, sheet.bounds), (1, reference.bounds));
            decal_vertices.extend(expand(
                buffers,
                sheet.chunk,
                sheet.index_start,
                sheet.index_count,
            )?);
        }
        assert_eq!(decal_vertices, expected);
    }
    Ok(())
}
