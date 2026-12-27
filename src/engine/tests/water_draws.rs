//! Exercise emitted and decoded ranges through the actual upload and material routes.
use super::{WorldVertex, mark_water_surfaces, pack_world_ranges};
use crate::engine::{
    assets::AssetCatalog,
    level::{DEFAULT_WATER_MATERIAL, LevelDef},
    lighting::reflections::nearest_visible_plane,
    loader::validate_level,
    materials::MaterialTable,
    package::mesh::{read_mesh, write_mesh},
    render::{
        LevelMesh, MaterialRenderState, SurfaceKind, build_level_geometry_with_materials,
        common::{
            light_transport::build_surface_scene, reflections::routing_for_world,
            water::WaterSheets,
        },
        wgpu::material::material_identities,
    },
};

fn pools() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"pool","name":"Pool",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"width":8,"depth":8,"height":4}],
        "water":[{"x":1,"z":1,"width":2,"depth":2,"surface_y":0.5,"bottom_y":0},
                 {"x":4,"z":1,"width":2,"depth":2,"surface_y":0.5,"bottom_y":0}]
    }"#,
    )
    .map_err(|e| e.to_string())
}

#[test]
fn water_touching_a_room_does_not_cover_its_raised_bank() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"bank","name":"Bank",
        "spawn":{"x":2,"z":2},"rooms":[{"width":4,"depth":4,"height":4}],
        "floor_regions":[{"x":0,"z":0,"width":1,"depth":4,"offset_y":1}],
        "water":[{"x":-2,"z":1,"width":2,"depth":2,"surface_y":0.5,"bottom_y":0}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    validate_level(&level)?;
    level.water.first_mut().ok_or("water")?.width = Some(2.1);
    assert!(
        validate_level(&level).is_err_and(|e| e.contains("below the floor")),
        "overlapping the bank must still fail"
    );
    Ok(())
}

fn prepared(level: &LevelDef) -> Result<(LevelMesh, MaterialTable, u32), String> {
    validate_level(level)?;
    let catalog = AssetCatalog::from_json_str(
        r#"{"format_version":2,"assets":[
        {"id":"core:water_pool_01","display_name":"Pool","asset_class":"environment",
         "asset_type":"material","source":"definition","surface":"floor","texture":"pool_tex",
         "alpha_mode":"blend","reflection_mode":"probe","reflection_strength":0.3},
        {"id":"pool_tex","display_name":"Water","asset_class":"core","asset_type":"texture","source":"file","model":"unused.webp"}
    ]}"#,
    )?;
    let materials = MaterialTable::logical(level, &catalog, None);
    let pool = materials
        .index_of(DEFAULT_WATER_MATERIAL)
        .ok_or("water material")?;
    let mesh = read_mesh(&write_mesh(&build_level_geometry_with_materials(
        level, &materials,
    ))?)?;
    Ok((mesh, materials, pool))
}

#[test]
fn coplanar_pools_keep_one_capture_across_grouped_or_distinct_cells() -> Result<(), String> {
    let mut level = pools()?;
    for (width, second, count) in [(8.0_f32, 4.0_f32, 1_usize), (40.0, 32.0, 2)] {
        level.rooms.first_mut().ok_or("room")?.width = width;
        level.water.last_mut().ok_or("pool")?.x = second;
        let (mesh, materials, pool) = prepared(&level)?;
        let water = WaterSheets::new(&level, &mesh, &materials);
        let routing = routing_for_world(&mesh, &water, &materials);
        let (packed, draws) =
            pack_world_ranges(&mesh, &MaterialRenderState::from_table(&materials), &water);
        let (identities, slots) = material_identities(&draws, &routing);
        let mut assigned = Vec::new();
        for (draw, slot) in draws.iter().zip(slots) {
            if draw.kind == SurfaceKind::Floor && draw.material == pool {
                let identity = identities.get(slot).ok_or("identity")?;
                assigned.push((slot, identity.2));
            }
        }
        assert_eq!(assigned.len(), count);
        assert_eq!(
            routing.planes.len(),
            1,
            "a merged range must remain eligible"
        );
        let plane = routing.planes.first().ok_or("missing plane")?;
        assert!(
            plane.pool && plane.bounds.min[0] <= 1.0 && plane.bounds.max[0] >= second + 2.0,
            "include both surfaces"
        );
        assert!(
            assigned
                .iter()
                .all(|item| item.1 == Some(0) && Some(item) == assigned.first()),
            "one pool material"
        );
        let visible = |y| nearest_visible_plane(&routing, [2.0, y, 2.0], true, |_| true);
        assert_eq!(visible(1.0), Some(0));
        assert_eq!(visible(0.3), None);
        assert_eq!(
            routing
                .probe_for_material
                .get(usize::try_from(pool).map_err(|e| e.to_string())?),
            Some(&true)
        );
        let mut triangles = 0_usize;
        for (index, chunk) in packed.chunks.iter().enumerate() {
            let mut vertices: Vec<_> = chunk.vertices.iter().map(WorldVertex::from).collect();
            let mut surfaces = Vec::new();
            mark_water_surfaces(
                &mut vertices,
                chunk,
                &draws,
                index,
                &[1, 2],
                &water,
                &mut surfaces,
            );
            triangles = triangles.saturating_add(surfaces.len());
        }
        assert_eq!(
            triangles, 4,
            "both pool rectangles participate in refraction"
        );
    }
    Ok(())
}

#[test]
fn distinct_water_heights_produce_separate_checked_draw_identities() -> Result<(), String> {
    let mut level = pools()?;
    for height in [0.8_f32, 0.500_5] {
        level.water.last_mut().ok_or("second")?.surface_y = height;
        let (mesh, materials, pool) = prepared(&level)?;
        let water = WaterSheets::new(&level, &mesh, &materials);
        let routing = routing_for_world(&mesh, &water, &materials);
        let (_, draws) =
            pack_world_ranges(&mesh, &MaterialRenderState::from_table(&materials), &water);
        let (identities, _) = material_identities(&draws, &routing);
        let mut planes: Vec<_> = identities
            .iter()
            .filter(|(key, kind, _)| *kind == SurfaceKind::Floor && key.material == pool)
            .filter_map(|(_, _, plane)| plane.and_then(|id| routing.planes.get(id)))
            .map(|plane| -plane.offset)
            .collect();
        planes.sort_by(f32::total_cmp);
        assert_eq!(planes, vec![0.5, height]);
    }
    Ok(())
}

#[test]
fn a_dry_same_material_corner_is_neither_a_pool_nor_a_transmitting_water_sheet()
-> Result<(), String> {
    let mut level = pools()?;
    level.water.truncate(1);
    let circle = level.water.first_mut().ok_or("pool")?;
    circle.shape = crate::engine::level::WaterShape::Circle;
    circle.radius = Some(1.0);
    level.floor_regions.push(
        serde_json::from_str(
            r#"{"x":1.02,"z":1.02,"width":0.12,"depth":0.12,
        "offset_y":0.5,"material":"core:water_pool_01"}"#,
        )
        .map_err(|e| e.to_string())?,
    );
    let (mesh, materials, pool) = prepared(&level)?;
    let (scene, water) = build_surface_scene(&level, &mesh, &[], &materials).ok_or("transport")?;
    let dry: Vec<_> = (0..scene.triangle_count())
        .filter_map(|i| scene.hit_triangle(i))
        .filter(|t| {
            [t.p0, t.p1, t.p2]
                .iter()
                .all(|p| p[0] < 1.16 && p[2] < 1.16 && (p[1] - 0.5).abs() < 1.0e-6)
        })
        .collect();
    assert_eq!(
        dry.len(),
        2,
        "actual dry floor triangles in the disc's bounding square"
    );
    let (packed, draws) =
        pack_world_ranges(&mesh, &MaterialRenderState::from_table(&materials), &water);
    for (index, chunk) in packed.chunks.iter().enumerate() {
        let mut vertices: Vec<_> = chunk.vertices.iter().map(WorldVertex::from).collect();
        let mut surfaces = Vec::new();
        mark_water_surfaces(
            &mut vertices,
            chunk,
            &draws,
            index,
            &[1],
            &water,
            &mut surfaces,
        );
        assert!(
            vertices
                .iter()
                .filter(|v| v.position[0] < 1.16 && v.position[2] < 1.16)
                .all(|v| v.water_surface < 0.5),
            "the dry corner refracts no light"
        );
    }
    assert!(
        dry.iter().all(|t| !t.transmissive),
        "a dry corner cannot transmit as pool water"
    );
    let routing = routing_for_world(&mesh, &water, &materials);
    let claimed: Vec<_> = mesh
        .ranges
        .iter()
        .enumerate()
        .filter(|(_, r)| r.key.kind == SurfaceKind::Floor && r.key.material == pool)
        .map(|(index, r)| (r.indices.len(), routing.plane_of_range(index)))
        .collect();
    assert!(
        claimed.contains(&(6, None)),
        "dry patch keeps its probe {claimed:?}"
    );
    assert!(
        claimed.iter().any(|(count, id)| *count > 6 && id.is_some()),
        "fan keeps its pool plane {claimed:?}"
    );
    Ok(())
}

#[test]
fn near_coplanar_dry_floors_do_not_get_water_transport_or_refraction() -> Result<(), String> {
    let mut level = pools()?;
    level.water.truncate(1);
    level.floor_regions.push(
        serde_json::from_str(
            r#"{"x":1.1,"z":1.1,"width":0.2,"depth":0.2,
            "offset_y":0.5005,"material":"core:water_pool_01"}"#,
        )
        .map_err(|e| e.to_string())?,
    );
    let mut observations = Vec::new();
    for height in [0.500_5_f32, 0.500_05, 0.5] {
        level.floor_regions.first_mut().ok_or("dry floor")?.offset_y = height;
        let (mesh, materials, _) = prepared(&level)?;
        let (scene, water) =
            build_surface_scene(&level, &mesh, &[], &materials).ok_or("transport")?;
        let transmitted = (0..scene.triangle_count())
            .filter_map(|i| scene.hit_triangle(i))
            .filter(|t| t.transmissive)
            .count();
        let (packed, draws) =
            pack_world_ranges(&mesh, &MaterialRenderState::from_table(&materials), &water);
        let mut refracting = 0_usize;
        for (index, chunk) in packed.chunks.iter().enumerate() {
            let mut vertices: Vec<_> = chunk.vertices.iter().map(WorldVertex::from).collect();
            let mut surfaces = Vec::new();
            mark_water_surfaces(
                &mut vertices,
                chunk,
                &draws,
                index,
                &[1],
                &water,
                &mut surfaces,
            );
            refracting = refracting.saturating_add(surfaces.len());
        }
        observations.push((height, transmitted, refracting));
    }
    assert_eq!(
        observations,
        vec![(0.500_5, 2, 2), (0.500_05, 2, 2), (0.5, 2, 2)],
        "height, transmitting triangles, refracting triangles"
    );
    Ok(())
}

#[test]
fn ambiguous_merged_records_fall_back_to_probes() -> Result<(), String> {
    let mut level = pools()?;
    let (mut mesh, materials, pool) = prepared(&level)?;
    let combined = mesh
        .ranges
        .iter_mut()
        .find(|r| r.key.kind == SurfaceKind::Floor && r.key.material == pool)
        .ok_or("merged range")?;
    assert_eq!(combined.indices.len(), 12);
    let right = *combined.indices.get(6).ok_or("second pool")?;
    let original = std::mem::replace(combined.indices.first_mut().ok_or("first index")?, right);
    let legacy = read_mesh(&write_mesh(&mesh)?)?;
    assert!(
        routing_for_world(
            &legacy,
            &WaterSheets::new(&level, &legacy, &materials),
            &materials
        )
        .planes
        .is_empty(),
        "a triangle spanning the dry gap belongs to neither pool"
    );
    let mixed = mesh
        .ranges
        .iter_mut()
        .find(|r| r.key.kind == SurfaceKind::Floor && r.key.material == pool)
        .ok_or("merged range")?;
    *mixed.indices.first_mut().ok_or("first index")? = original;
    let high = 0.500_05_f32;
    for vertex in &mut mixed.vertices {
        if vertex.pos[0] > 3.0 {
            vertex.pos[1] = high;
        }
    }
    mixed.bounds.max[1] = high;
    level.water.last_mut().ok_or("second")?.surface_y = high;
    let split_height = read_mesh(&write_mesh(&mesh)?)?;
    let routes = routing_for_world(
        &split_height,
        &WaterSheets::new(&level, &split_height, &materials),
        &materials,
    );
    assert!(
        routes.planes.is_empty(),
        "distinct legacy heights cannot share a plane"
    );
    assert_eq!(
        routes
            .probe_for_material
            .get(usize::try_from(pool).map_err(|e| e.to_string())?),
        Some(&true)
    );
    Ok(())
}

#[test]
fn charge_the_water_fans_to_the_floor_geometry_budget() -> Result<(), String> {
    let mut level = pools()?;
    let mut dry = level.clone();
    dry.water.clear();
    let circle = level.water.last_mut().ok_or("pool")?;
    circle.shape = crate::engine::level::WaterShape::Circle;
    circle.radius = Some(1.0);
    let (mesh, _, pool) = prepared(&level)?;
    let indices = mesh
        .ranges
        .iter()
        .filter(|r| r.key.material == pool)
        .map(|r| r.indices.len())
        .sum::<usize>();
    assert_eq!(
        indices, 150,
        "the folded half of each fan quad is discarded by indexing"
    );
    assert_eq!(
        level
            .estimate_geometry()
            .floor_quads
            .saturating_sub(dry.estimate_geometry().floor_quads),
        49
    );
    Ok(())
}

fn opaque_pool_and_floor(x: f32) -> Result<LevelDef, String> {
    let mut level = pools()?;
    level.water.truncate(1);
    level.water.first_mut().ok_or("pool")?.opacity = Some(1.0);
    level.floor_regions.push(
        serde_json::from_str(
            r#"{"x":1,"z":1,"width":2,"depth":2,
          "offset_y":0.5,"material":"core:water_pool_01"}"#,
        )
        .map_err(|e| e.to_string())?,
    );
    level.floor_regions.first_mut().ok_or("floor")?.x = x;
    Ok(level)
}

fn installed_water(
    level: &LevelDef,
    mesh: &LevelMesh,
    materials: &MaterialTable,
) -> Result<(usize, usize), String> {
    let (scene, water) = build_surface_scene(level, mesh, &[], materials).ok_or("transport")?;
    let rays = (0..scene.triangle_count())
        .filter_map(|i| scene.hit_triangle(i))
        .filter(|t| t.transmissive)
        .count();
    let (packed, draws) =
        pack_world_ranges(mesh, &MaterialRenderState::from_table(materials), &water);
    let mut installed = 0_usize;
    for (index, chunk) in packed.chunks.iter().enumerate() {
        let mut vertices: Vec<_> = chunk.vertices.iter().map(WorldVertex::from).collect();
        let mut surfaces = Vec::new();
        mark_water_surfaces(
            &mut vertices,
            chunk,
            &draws,
            index,
            &[1],
            &water,
            &mut surfaces,
        );
        installed = installed.saturating_add(surfaces.len());
        for triangle in chunk.indices.as_chunks::<3>().0 {
            let [Some(a), Some(b), Some(c)] = triangle.map(|i| vertices.get(usize::from(i))) else {
                return Err("bad corner".into());
            };
            let mask = [a, b, c].map(|v| v.water_surface > 0.5);
            assert!(
                mask == [true; 3] || mask == [false; 3],
                "wet flags would interpolate onto dry geometry: {mask:?}"
            );
        }
    }
    Ok((rays, installed))
}

#[test]
fn a_coincident_dry_quad_cannot_claim_the_same_water_twice() -> Result<(), String> {
    let mut level = opaque_pool_and_floor(1.0)?;
    for shine in [None, Some(0.75_f32)] {
        level.floor_regions.first_mut().ok_or("floor")?.shine = shine;
        let (mesh, materials, pool) = prepared(&level)?;
        let routes = routing_for_world(
            &mesh,
            &WaterSheets::new(&level, &mesh, &materials),
            &materials,
        );
        let mut assigned: Vec<_> = mesh
            .ranges
            .iter()
            .enumerate()
            .filter(|(_, r)| r.key.kind == SurfaceKind::Floor && r.key.material == pool)
            .map(|(i, r)| (r.key.shine.is_some(), routes.plane_of_range(i).is_some()))
            .collect();
        let (rays, installed) = installed_water(&level, &mesh, &materials)?;
        assert_eq!(
            (rays, installed),
            (2, 2),
            "only the authored pool transmits and refracts, routes={assigned:?}"
        );
        if shine.is_some() {
            assigned.sort_unstable_by_key(|item| !item.0);
        }
        assert_eq!(assigned, vec![(shine.is_some(), false), (false, true)]);
    }
    Ok(())
}

#[test]
fn a_welded_legacy_edge_cannot_tag_the_dry_triangles() -> Result<(), String> {
    use crate::engine::{
        render::{SurfaceKey, common::finish_indexed_mesh},
        spatial::SpatialBuckets,
    };
    let level = opaque_pool_and_floor(3.0)?;
    let (mesh, materials, pool) = prepared(&level)?;
    let key = SurfaceKey::new(SurfaceKind::Floor, pool);
    let mut buckets = SpatialBuckets::new(12.0);
    buckets.add_quads(key, &mesh.triangles_for_key(key));
    let mut legacy = read_mesh(&write_mesh(&finish_indexed_mesh(
        buckets,
        SpatialBuckets::new(12.0),
    ))?)?;
    assert_eq!(legacy.ranges.len(), 1);
    assert_eq!(
        (legacy.vertex_count, legacy.index_count),
        (6, 12),
        "one shared edge"
    );
    assert!(
        routing_for_world(
            &legacy,
            &WaterSheets::new(&level, &legacy, &materials),
            &materials
        )
        .planes
        .is_empty(),
        "a legacy mixed draw keeps probes"
    );
    assert_eq!(
        installed_water(&level, &legacy, &materials)?,
        (2, 2),
        "two real water triangles"
    );
    // Leave four slots for the dry floor and three for the first wet
    // triangle. The last triangle must keep its tag in a new chunk.
    let count = 65_529_u16;
    legacy.ranges.insert(
        0,
        crate::engine::render::LevelMeshRange {
            key: key.with_occlusion(false),
            vertices: vec![crate::engine::render::Vertex::UNLIT; usize::from(count)],
            indices: (0..count).collect(),
            bounds: crate::engine::spatial::Aabb::from_point([0.0; 3]),
        },
    );
    legacy.vertex_count = legacy.vertex_count.saturating_add(usize::from(count));
    legacy.index_count = legacy.index_count.saturating_add(usize::from(count));
    legacy.batches.floor_batch.count = 65_541_i32;
    let split = read_mesh(&write_mesh(&legacy)?)?;
    assert_eq!(installed_water(&level, &split, &materials)?, (2, 2));
    Ok(())
}

#[test]
fn attenuation_preserves_the_emitted_pool_through_decode_and_upload() -> Result<(), String> {
    let mut level = pools()?;
    level.water.truncate(1);
    for bottom in [Some(0.0), None] {
        let def = level.water.first_mut().ok_or("pool")?;
        def.opacity = Some(0.5);
        def.attenuation_per_metre = 1.0;
        def.bottom_y = bottom;
        let (mesh, materials, pool) = prepared(&level)?;
        let surface = mesh
            .ranges
            .iter()
            .find(|r| r.key.material == pool)
            .ok_or("pool sheet")?;
        assert!(
            surface
                .vertices
                .iter()
                .all(|v| (v.color[3] - 0.696_734_67).abs() < 1.0e-6)
        );
        let sheets = WaterSheets::new(&level, &mesh, &materials);
        assert_eq!(
            installed_water(&level, &mesh, &materials)?,
            (2, 2),
            "bottom {bottom:?}"
        );
        assert_eq!(
            routing_for_world(&mesh, &sheets, &materials).planes.len(),
            1
        );
    }
    Ok(())
}

#[test]
fn every_emitted_disc_wedge_has_a_receiver_even_at_the_origin() -> Result<(), String> {
    let mut level = pools()?;
    level.water.truncate(1);
    for x in [-1.0, 0.0, 3.0] {
        let def = level.water.first_mut().ok_or("pool")?;
        def.shape = crate::engine::level::WaterShape::Circle;
        def.radius = Some(1.0);
        def.x = x;
        def.z = x;
        let (mesh, materials, pool) = prepared(&level)?;
        let sheets = WaterSheets::new(&level, &mesh, &materials);
        let count = mesh
            .ranges
            .iter()
            .filter(|r| r.key.material == pool)
            .map(|r| r.indices.len())
            .sum::<usize>();
        assert_eq!(count, 48 * 3);
        assert_eq!(
            installed_water(&level, &mesh, &materials)?,
            (48, 48),
            "disc at {x}"
        );
        assert_eq!(
            routing_for_world(&mesh, &sheets, &materials).planes.len(),
            1
        );
    }
    Ok(())
}

#[test]
fn coincident_and_concentric_fans_keep_every_wedge_across_cells() -> Result<(), String> {
    let mut level = pools()?;
    let room = level.rooms.first_mut().ok_or("room")?;
    room.x = -12.0;
    room.z = -12.0;
    room.width = 24.0;
    room.depth = 24.0;
    let mut disc = level.water.pop().ok_or("pool")?;
    disc.shape = crate::engine::level::WaterShape::Circle;
    disc.width = None;
    disc.depth = None;
    level.water.clear();
    for i in (0_u16..32).chain([3, 3, 4, 5]) {
        let r = 1.0 + f32::from(i) / 1024.0;
        disc.x = -r;
        disc.z = -r;
        disc.radius = Some(r);
        level.water.push(disc.clone());
    }
    let (mesh, materials, pool) = prepared(&level)?;
    let water = WaterSheets::new(&level, &mesh, &materials);
    let mut counts = vec![0_usize; level.water.len()];
    let mut cells = 0_usize;
    for (i, range) in mesh
        .ranges
        .iter()
        .enumerate()
        .filter(|(_, r)| r.key.material == pool)
    {
        cells = cells.saturating_add(1);
        assert_eq!(range.indices.len(), water.range(i).len().saturating_mul(3));
        for wet in water.range(i) {
            let n = counts.get_mut(wet.volume).ok_or("unknown sheet")?;
            *n = n.saturating_add(1);
        }
    }
    assert!(cells >= 4);
    assert_eq!(counts, vec![48; 36]);
    let count = level.water.len().saturating_mul(48);
    assert_eq!(installed_water(&level, &mesh, &materials)?, (count, count));
    Ok(())
}

#[test]
fn a_dry_gap_cannot_take_the_capture_from_a_visible_pool() -> Result<(), String> {
    use crate::engine::render::{
        DrawableSize, RenderCamera, common::reflections::nearest_visible_reflection_plane,
        wgpu::water::Interactions,
    };
    let mut level = pools()?;
    let room = level.rooms.first_mut().ok_or("room")?;
    room.width = 12.0;
    room.depth = 18.0;
    level.water = serde_json::from_str(
        r#"[
        {"x":1,"z":2,"width":1,"depth":1,"surface_y":0.5,"bottom_y":0},
        {"x":10,"z":2,"width":1,"depth":1,"surface_y":0.5,"bottom_y":0},
        {"x":5,"z":14,"width":2,"depth":2,"surface_y":0.4,"bottom_y":0}
    ]"#,
    )
    .map_err(|e| e.to_string())?;
    let (mesh, materials, _) = prepared(&level)?;
    let water = WaterSheets::new(&level, &mesh, &materials);
    let routing = routing_for_world(&mesh, &water, &materials);
    assert_eq!(routing.planes.len(), 2);
    let (packed, draws) =
        pack_world_ranges(&mesh, &MaterialRenderState::from_table(&materials), &water);
    let mut surfaces = Vec::new();
    for (index, chunk) in packed.chunks.iter().enumerate() {
        let mut vertices: Vec<_> = chunk.vertices.iter().map(WorldVertex::from).collect();
        mark_water_surfaces(
            &mut vertices,
            chunk,
            &draws,
            index,
            &[1, 2, 3],
            &water,
            &mut surfaces,
        );
    }
    assert_eq!(surfaces.len(), 6);
    let mut state = Interactions::default();
    state.install_surfaces(surfaces);
    for (x, y, expected) in [
        (6.0, 1.0, Some(0.4)),
        (1.5, 1.0, Some(0.5)),
        (6.0, 0.2, None),
    ] {
        let camera = RenderCamera::new(glam::Vec3::new(x, y, 1.0), std::f32::consts::PI, 0.0, 60.0);
        let frame = super::prepare_world_frame(camera, DrawableSize::new(1280, 720));
        let (visible, pool) = state.visible_water(&frame, Some(&routing));
        let bounds = visible.ok_or("visible refraction")?;
        if x > 5.0 {
            assert!(bounds.min[2] >= 13.99, "only the far pool is visible");
        }
        let plane = nearest_visible_reflection_plane(
            &routing,
            frame.eye.to_array(),
            pool,
            &frame.frustum,
            &frame.occlusion,
        );
        assert_eq!(
            plane
                .and_then(|id| routing.planes.get(id))
                .map(|p| -p.offset),
            expected,
            "eye {x},{y}"
        );
    }
    Ok(())
}
