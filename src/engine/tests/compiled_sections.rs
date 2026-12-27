//! Small CPU geometry fixtures cover connections, openings and surface frames.

use super::{
    MaterialLookup, SkirtFace, SurfaceKey, SurfaceKind, WallAxis, emit_skirt_face,
    finish_indexed_mesh, geometry, wall_layout,
};
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::lighting::FixturePlacement;
use crate::engine::loader::PropCatalog;
use crate::engine::materials::MaterialTable;
use crate::engine::spatial::SpatialBuckets;

fn level() -> Result<LevelDef, String> {
    LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"sections","name":"Sections",
        "spawn":{"x":1,"z":1},"rooms":[{"width":6,"depth":4,"height":3}],
        "walls":[
          {"x":0,"z":0,"width":2,"depth":0.2,"height":3,"openings":[{"kind":"door","offset":0.4,"width":1.2,"height":2.1}]},
          {"x":2,"z":0,"width":2,"depth":0.2,"height":3,"openings":[{"kind":"window","offset":0.5,"width":1,"height":1,"sill":1}]},
          {"x":4,"z":0,"width":2,"depth":0.2,"height":3}
        ]
    }"#).map_err(|error| error.to_string())
}

#[test]
fn unshadowed_boxes_stay_visible_without_blocking_shared_light_rays() -> Result<(), String> {
    let level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"caster","name":"Caster",
        "spawn":{"x":1,"z":1},"rooms":[{"width":6,"depth":4,"height":3}],
        "void_walls":[
            {"min":[2,0,1],"max":[2.1,2,3],"faces":"outward","material":"core:plaster","occludes":false},
            {"min":[3,0,1],"max":[3.1,2,3],"faces":"outward","material":"core:plaster"}
        ]
    }"#).map_err(|error|error.to_string())?;
    let materials = MaterialTable::default();
    let mesh = geometry::build_level_geometry_mesh(
        &level,
        &PropCatalog::builtin(),
        &[],
        &FixturePlacement::new(&level),
        &materials,
    );
    assert!(
        mesh.ranges
            .iter()
            .any(|range| !range.key.occludes && !range.indices.is_empty()),
        "non-caster still rendered"
    );
    let (scene, _) = super::light_transport::build_surface_scene(&level, &mesh, &[], &materials)
        .ok_or("missing geometry")?;
    let (distance, _) = scene
        .intersect([1.0, 1.0, 1.75], [1.0, 0.0, 0.0])
        .ok_or("missing blocker")?;
    assert!(
        (distance - 2.0).abs() < 0.0001,
        "ray must first encounter second box"
    );
    Ok(())
}

#[test]
fn matching_sections_connect_but_keep_openings_and_authoring() -> Result<(), String> {
    let level = level()?;
    let before = serde_json::to_string(&level).map_err(|error| error.to_string())?;
    let materials = MaterialTable::default();
    let surfaces = LevelSurfaces::new(&level);
    let lookup = MaterialLookup::new(&materials);
    assert_eq!(wall_layout(&level, &surfaces, &lookup).units.len(), 1);
    let mesh = geometry::build_level_geometry_mesh(
        &level,
        &PropCatalog::builtin(),
        &[],
        &FixturePlacement::new(&level),
        &materials,
    );
    let triangles = mesh.triangles_for(SurfaceKind::Wall);
    for (x, y, solid) in [
        (1.0_f32, 1.0_f32, false),
        (3.0, 1.5, false),
        (1.0, 2.5, true),
        (3.0, 0.5, true),
        (5.0, 1.5, true),
    ] {
        let hits: Vec<_> = triangles
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|triangle| {
                triangle.iter().all(|v| (v.pos[2] - 0.2).abs() < 0.00001)
                    && covers_xy(*triangle, x, y)
            })
            .collect();
        assert_eq!(!hits.is_empty(), solid, "solid coverage at {x},{y}");
        assert!(
            hits.iter()
                .all(|triangle| triangle.iter().all(|v| v.normal[2] > 0.99)),
            "connected room-facing faces retain outward winding"
        );
    }
    let key = lookup.key(super::MaterialSlot::Wall, level.defaults.wall_ref());
    for vertex in triangles
        .iter()
        .filter(|v| v.normal[2] > 0.99 && (v.pos[2] - 0.2).abs() < 0.00001)
    {
        assert_eq!(
            vertex.uv,
            lookup.uv(key, vertex.pos[0], 3.0 - vertex.pos[1]),
            "opening fragments keep the parent world-space texture phase"
        );
        let gradient = (geometry::WALL_TOP_GRADIENT - geometry::WALL_BOTTOM_GRADIENT)
            .mul_add(vertex.pos[1] / 3.0, geometry::WALL_BOTTOM_GRADIENT);
        for (actual, tint) in vertex.color.iter().zip(lookup.tint(key)).take(3) {
            assert!(
                (*actual - (tint * super::WALL_FACE_SOUTH_MULT * gradient).min(1.0)).abs()
                    < 0.00001,
                "connected opening fragments retain the matching parent material gradient"
            );
        }
    }
    assert_eq!(
        serde_json::to_string(&level).map_err(|error| error.to_string())?,
        before,
        "geometry preparation must never rewrite editable authoring"
    );
    Ok(())
}

fn covers_xy(triangle: &[super::Vertex], x: f32, y: f32) -> bool {
    let mut positive = false;
    let mut negative = false;
    for (a, b) in triangle.iter().zip(triangle.iter().cycle().skip(1)).take(3) {
        let cross =
            (b.pos[0] - a.pos[0]).mul_add(y - a.pos[1], -(b.pos[1] - a.pos[1]) * (x - a.pos[0]));
        positive |= cross > 0.00001;
        negative |= cross < -0.00001;
    }
    !(positive && negative)
}

// Joining A(index 0)+B(index 2) must not replace C(index 1)'s exposed
// cap material at B/C. One three-wall CPU mesh protects actual visible material
// precedence, beyond the conservative optimizer's group-count guard.
#[test]
fn section_connections_preserve_interleaved_cap_material_ownership() -> Result<(), String> {
    let mut level = level()?;
    level.walls.truncate(2);
    level.rooms.first_mut().ok_or("room")?.height = 4.0;
    let mut crossing = level.walls.first().cloned().ok_or("wall")?;
    crossing.x = 3.0;
    crossing.z = -0.2;
    crossing.width = 0.2;
    crossing.depth = 1.0;
    crossing.openings.clear();
    crossing.material = Some("core:pool_tile_wall_01".into());
    level.walls.insert(1, crossing);
    let materials = MaterialTable::logical(&level, PropCatalog::builtin().assets(), None);
    let lookup = MaterialLookup::new(&materials);
    let owner_key = lookup.key(
        super::MaterialSlot::Wall,
        level
            .walls
            .get(1)
            .ok_or("crossing wall")?
            .material_ref()
            .ok_or("crossing material")?,
    );
    let mesh = geometry::build_level_geometry_mesh(
        &level,
        &PropCatalog::builtin(),
        &[],
        &FixturePlacement::new(&level),
        &materials,
    );
    let mut owners = Vec::new();
    for range in &mesh.ranges {
        for triangle in range.indices.as_chunks::<3>().0 {
            let points: Vec<_> = triangle
                .iter()
                .filter_map(|index| range.vertices.get(usize::from(*index)))
                .map(|vertex| super::Vertex {
                    pos: [vertex.pos[0], vertex.pos[2], vertex.pos[1]],
                    ..*vertex
                })
                .collect();
            if points.len() == 3
                && points.iter().all(|v| (v.pos[2] - 3.0).abs() < 0.00001)
                && covers_xy(&points, 3.1, 0.1)
            {
                owners.push(range.key);
            }
        }
    }
    assert!(
        !owners.is_empty() && owners.iter().all(|key| *key == owner_key),
        "the crossing wall must retain its earlier-authored exposed cap material"
    );
    Ok(())
}

// The old emitter restarted .92->1.05 at every vertical chart tile. One four
// metre face with a two-metre preview cap reproduces that discontinuity without
// an atlas fill. Endpoint UVs and all shared world-height shades must agree.
#[test]
fn skirt_face_retains_material_gradient_and_uv_frame() -> Result<(), String> {
    let materials = MaterialTable::default();
    let lookup = MaterialLookup::new(&materials);
    let level = level()?;
    let key = lookup.key(super::MaterialSlot::Wall, level.defaults.wall_ref());
    let mut buckets = SpatialBuckets::<SurfaceKey>::new(16.0);
    emit_skirt_face(
        &mut buckets,
        &mut Vec::new(),
        &lookup,
        SkirtFace {
            axis: WallAxis::X,
            positive: true,
            at: 0.0,
            span: (0.0, 1.0),
            low: 0.0,
            high: 4.0,
            key,
        },
    );
    let mesh = finish_indexed_mesh(buckets, SpatialBuckets::new(16.0));
    let vertices = mesh.all_vertices();
    for vertex in &vertices {
        assert_eq!(
            vertex.uv,
            lookup.uv(key, vertex.pos[2], 4.0 - vertex.pos[1])
        );
        assert!(vertex.normal[0] > 0.99, "normal must point outward");
    }
    let low = vertices
        .iter()
        .find(|v| v.pos[1].abs() < 0.00001)
        .ok_or("low vertex")?;
    let high = vertices
        .iter()
        .find(|v| (v.pos[1] - 4.0).abs() < 0.00001)
        .ok_or("high vertex")?;
    assert_ne!(
        low.color, high.color,
        "vertex tints retain the material gradient"
    );
    Ok(())
}

// Coplanar grid edges merge only while materials and surface frames agree.
#[test]
fn skirt_runs_merge_only_contiguous_compatible_receivers() -> Result<(), String> {
    let level = level()?;
    let materials = MaterialTable::default();
    let lookup = MaterialLookup::new(&materials);
    let key = lookup.key(super::MaterialSlot::Wall, level.defaults.wall_ref());
    let base = SkirtFace {
        axis: WallAxis::X,
        positive: true,
        at: 0.0,
        span: (0.0, 1.0),
        low: -1.0,
        high: 0.0,
        key,
    };
    let faces = vec![
        SkirtFace {
            span: (1.0, 2.0),
            ..base
        },
        base,
        SkirtFace {
            span: (2.001, 3.0),
            ..base
        },
        SkirtFace {
            span: (3.0, 4.0),
            at: 0.1,
            ..base
        },
        SkirtFace {
            span: (4.0, 5.0),
            positive: false,
            ..base
        },
        SkirtFace {
            span: (5.0, 6.0),
            high: 1.0,
            ..base
        },
        SkirtFace {
            span: (6.0, 7.0),
            key: SurfaceKey {
                kind: SurfaceKind::Ceiling,
                ..key
            },
            ..base
        },
    ];
    let merged = super::merge_skirt_faces(faces);
    assert_eq!(merged.len(), 6, "only one compatible pair coalesces");
    assert!(
        merged.iter().any(
            |face| face.span.0.abs() < f32::EPSILON && (face.span.1 - 2.0).abs() < f32::EPSILON
        )
    );
    assert!(
        !merged
            .iter()
            .any(|face| face.span.0 < 2.0 && face.span.1 > 2.0),
        "an actual gap cannot be filled"
    );
    Ok(())
}

fn stacked_wall(axis: WallAxis, base: f32, upper_first: bool) -> Result<LevelDef, String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"stacked","name":"Stacked",
        "spawn":{"x":1,"z":1},
        "rooms":[{"width":8,"depth":8,"height":3},{"width":8,"depth":8,"height":3.5,"floor_y":4}],
        "walls":[{"x":1,"z":2.875,"width":4,"depth":0.25}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    let wall = level.walls.first_mut().ok_or("wall")?;
    wall.y = base;
    if axis == WallAxis::Z {
        std::mem::swap(&mut wall.x, &mut wall.z);
        std::mem::swap(&mut wall.width, &mut wall.depth);
    }
    if upper_first {
        level.rooms.reverse();
    }
    crate::engine::loader::validate_level(&level)?;
    Ok(level)
}

#[test]
fn supported_wall_faces_and_solid_use_the_same_storey_in_both_orders() -> Result<(), String> {
    for axis in [WallAxis::X, WallAxis::Z] {
        for upper_first in [false, true] {
            for (base, top) in [(0.0_f32, 3.0_f32), (4.0, 7.5)] {
                let level = stacked_wall(axis, base, upper_first)?;
                let surfaces = LevelSurfaces::new(&level);
                let wall = level.walls.first().ok_or("wall")?;
                assert_eq!(
                    surfaces.room_floor_y_at(3.0, 3.0),
                    Some(if upper_first { 4.0 } else { 0.0 })
                );
                assert_eq!(surfaces.wall_span_tops(wall, 0.0, 4.0), Some([top; 2]));
                let boxes = level.collision_aabbs();
                let [body] = boxes.as_slice() else {
                    return Err("missing single solid".into());
                };
                assert_eq!((body.min_y, body.max_y), (base, top));
                let mesh = crate::engine::render::build_level_geometry(&level);
                let triangles = mesh.triangles_for(SurfaceKind::Wall);
                let (scene, _) = super::light_transport::build_surface_scene(
                    &level,
                    &mesh,
                    &[],
                    &MaterialTable::default(),
                )
                .ok_or("rays")?;
                for index in [0_usize, 2] {
                    for sign in [1.0_f32, -1.0] {
                        let heights = triangles
                            .iter()
                            .filter(|v| {
                                (0.5..5.5).contains(&v.pos[0]) && (0.5..5.5).contains(&v.pos[2])
                            })
                            .filter(|v| v.normal.get(index).is_some_and(|&n| n * sign > 0.99))
                            .map(|v| v.pos[1]);
                        assert_eq!(heights.clone().reduce(f32::min), Some(base));
                        assert_eq!(heights.reduce(f32::max), Some(top));
                    }
                }
                for (y, blocked) in [(top - 0.1, true), (top + 0.2, false), (base - 0.2, false)] {
                    let point = |t| {
                        if axis == WallAxis::X {
                            [2.7, y, t]
                        } else {
                            [t, y, 2.7]
                        }
                    };
                    assert_eq!(scene.occluded(point(2.4), point(3.6)), blocked);
                }
            }
        }
    }
    Ok(())
}

#[test]
fn stacked_gable_keeps_its_own_breaks_and_open_storey_uses_the_eave() -> Result<(), String> {
    use crate::engine::level::CeilingProfileDef;
    let mut level = stacked_wall(WallAxis::X, 4.0, false)?;
    for (roof, tops, breaks) in [
        (
            CeilingProfileDef::Gable {
                ridge: WallAxis::Z,
                ridge_rise: 2.0,
            },
            [8.0_f32, 9.5],
            vec![3.0_f32],
        ),
        (CeilingProfileDef::Open, [7.5, 7.5], vec![]),
    ] {
        level.rooms.last_mut().ok_or("upper")?.ceiling = roof;
        let surfaces = LevelSurfaces::new(&level);
        let wall = level.walls.first().ok_or("wall")?;
        assert_eq!(surfaces.wall_profile_breaks(wall), breaks);
        assert_eq!(surfaces.wall_span_tops(wall, 0.0, 3.0), Some(tops));
    }
    let explicit = level.walls.first_mut().ok_or("wall")?;
    explicit.height = Some(1.0);
    assert_eq!(
        LevelSurfaces::new(&level).wall_span_tops(level.walls.first().ok_or("wall")?, 0.0, 3.0),
        Some([5.0; 2])
    );
    Ok(())
}

fn roof_overlay(axis: WallAxis, ridge: WallAxis) -> Result<LevelDef, String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"gable","name":"Gable",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"width":8,"depth":8,"height":3}],
        "walls":[
          {"x":0,"z":2,"width":8,"depth":0.2,"material":"core:plaster"},
          {"x":1,"z":2,"width":1,"depth":0.2,"material":"core:pool_tile_wall_01"}
        ]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    level.rooms.first_mut().ok_or("room")?.ceiling =
        crate::engine::level::CeilingProfileDef::Gable {
            ridge,
            ridge_rise: 2.0,
        };
    if axis == WallAxis::Z {
        for wall in &mut level.walls {
            std::mem::swap(&mut wall.x, &mut wall.z);
            std::mem::swap(&mut wall.width, &mut wall.depth);
        }
    }
    crate::engine::loader::validate_level(&level)?;
    Ok(level)
}

fn section_hits(
    mesh: &super::LevelMesh,
    axis: WallAxis,
    across: f32,
    at: f32,
    y: f32,
) -> Vec<SurfaceKey> {
    let mut hits = Vec::new();
    for range in &mesh.ranges {
        for triangle in range.indices.as_chunks::<3>().0 {
            let points: Vec<_> = triangle
                .iter()
                .filter_map(|&i| range.vertices.get(usize::from(i)))
                .copied()
                .map(|mut v| {
                    if axis == WallAxis::Z {
                        v.pos.swap(0, 2);
                        v.normal.swap(0, 2);
                    }
                    v
                })
                .collect();
            if points.len() == 3
                && points
                    .iter()
                    .all(|v| (v.pos[2] - across).abs() < 0.00001 && v.normal[2].abs() > 0.99)
                && covers_xy(&points, at, y)
            {
                hits.push(range.key);
            }
        }
    }
    hits
}

#[test]
fn overlap_keeps_the_roof_and_one_painted_face_per_side() -> Result<(), String> {
    for axis in [WallAxis::X, WallAxis::Z] {
        for ridge in [WallAxis::X, WallAxis::Z] {
            let mut level = roof_overlay(axis, ridge)?;
            let catalog = PropCatalog::builtin();
            let materials = MaterialTable::logical(&level, catalog.assets(), None);
            let lookup = MaterialLookup::new(&materials);
            let key = |i| -> Result<_, String> {
                let wall: &crate::engine::level::WallDef = level.walls.get(i).ok_or("member")?;
                Ok(lookup.key(
                    super::MaterialSlot::Wall,
                    wall.material_ref().ok_or("finish")?,
                ))
            };
            let (host, paint) = (key(0_usize)?, key(1_usize)?);
            assert_ne!(host, paint);
            for reverse in [false, true] {
                if reverse {
                    level.walls.reverse();
                }
                let mesh = geometry::build_level_geometry_mesh(
                    &level,
                    &catalog,
                    &[],
                    &FixturePlacement::new(&level),
                    &materials,
                );
                let (scene, _) =
                    super::light_transport::build_surface_scene(&level, &mesh, &[], &materials)
                        .ok_or("transport")?;
                for side in [2.0_f32, 2.2] {
                    let top = if axis == ridge {
                        side.mul_add(0.5, 3.0)
                    } else {
                        4.5
                    };
                    for (height, visible) in [(top - 0.035, true), (top + 0.035, false)] {
                        let hits = section_hits(&mesh, axis, side, 3.0, height);
                        assert_eq!(
                            hits,
                            if visible { vec![host] } else { vec![] },
                            "side {side} height {height} {axis:?} ridge {ridge:?}"
                        );
                        let at = |t| {
                            if axis == WallAxis::X {
                                [3.0, height, t]
                            } else {
                                [t, height, 3.0]
                            }
                        };
                        assert_eq!(scene.occluded(at(side - 0.015), at(side + 0.015)), visible);
                    }
                    assert_eq!(
                        section_hits(&mesh, axis, side, 1.47, 1.35),
                        [if reverse { host } else { paint }]
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn a_crossing_partition_only_covers_the_intersecting_height() -> Result<(), String> {
    let mut level = roof_overlay(WallAxis::X, WallAxis::Z)?;
    let cross = level.walls.last_mut().ok_or("partition")?;
    cross.width = 0.25;
    cross.depth = 2.0;
    cross.z = 1.0;
    cross.height = Some(1.0);
    let mesh = crate::engine::render::build_level_geometry(&level);
    for side in [2.0_f32, 2.2] {
        for (y, count) in [(0.85_f32, 0_usize), (1.85, 1)] {
            assert_eq!(
                section_hits(&mesh, WallAxis::X, side, 1.12, y).len(),
                count,
                "{side} at {y}"
            );
        }
    }
    Ok(())
}

#[test]
fn three_intersecting_profiles_keep_the_first_groups_painted_cap() -> Result<(), String> {
    let level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"caps","name":"Caps",
        "spawn":{"x":1,"z":1},"rooms":[{"width":8,"depth":8,"height":3}],
        "walls":[{"x":1,"z":3,"width":6,"depth":0.25,"height":2},
          {"x":4,"z":1,"width":0.25,"depth":6,"height":2},
          {"x":3,"z":3,"width":2,"depth":0.25,"y":0.5,"height":1.5,"material":"core:pool_tile_wall_01"}]
    }"#).map_err(|e|e.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let catalog = PropCatalog::builtin();
    let materials = MaterialTable::logical(&level, catalog.assets(), None);
    let overlay = MaterialLookup::new(&materials).key(
        super::MaterialSlot::Wall,
        level
            .walls
            .last()
            .and_then(crate::engine::level::WallDef::material_ref)
            .ok_or("overlay")?,
    );
    let mesh = geometry::build_level_geometry_mesh(
        &level,
        &catalog,
        &[],
        &FixturePlacement::new(&level),
        &materials,
    );
    for (x, z) in [(4.09_f32, 3.13_f32), (3.53, 3.03)] {
        let mut hits = Vec::new();
        for range in &mesh.ranges {
            for triangle in range.indices.as_chunks::<3>().0 {
                let points: Vec<_> = triangle
                    .iter()
                    .filter_map(|i| range.vertices.get(usize::from(*i)))
                    .copied()
                    .map(|mut v| {
                        v.pos.swap(1, 2);
                        v
                    })
                    .collect();
                if points.len() == 3
                    && points
                        .iter()
                        .all(|p| (p.pos[2] - 2.0).abs() < 1e-5 && p.normal[1] > 0.99)
                    && covers_xy(&points, x, z)
                {
                    hits.push(range.key);
                }
            }
        }
        assert_eq!(hits, [overlay], "cap at {x} {z}");
    }
    Ok(())
}

#[test]
fn open_storey_wall_contact_outweighs_an_unrelated_closed_room() -> Result<(), String> {
    let mut level = stacked_wall(WallAxis::X, 4.0, false)?;
    let upper = level.rooms.last_mut().ok_or("room")?;
    upper.z = 1.0;
    upper.depth = 7.0;
    upper.ceiling = crate::engine::level::CeilingProfileDef::Open;
    level.walls.first_mut().ok_or("wall")?.z = 0.8;
    crate::engine::loader::validate_level(&level)?;
    let mesh = crate::engine::render::build_level_geometry(&level);
    for side in [0.8_f32, 1.05] {
        assert_eq!(
            section_hits(&mesh, WallAxis::X, side, 2.1, 7.21).len(),
            1,
            "upper eave at {side}"
        );
    }
    assert_eq!(level.collision_aabbs().first().map(|b| b.max_y), Some(7.5));
    Ok(())
}

#[test]
fn crossing_roofs_expose_both_directions_across_the_wall_thickness() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"junction","name":"Junction",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"width":4,"depth":8,"height":3},{"x":4,"width":4,"depth":8,"height":4.25}],
        "walls":[{"x":1,"z":2,"width":6,"depth":1}]
    }"#).map_err(|e|e.to_string())?;
    level.rooms.first_mut().ok_or("room")?.ceiling =
        crate::engine::level::CeilingProfileDef::Gable {
            ridge: WallAxis::X,
            ridge_rise: 2.0,
        };
    crate::engine::loader::validate_level(&level)?;
    let mesh = crate::engine::render::build_level_geometry(&level);
    for (across, y, count) in [
        (2.25_f32, 4.2_f32, 1_usize),
        (2.75, 4.3, 1),
        (2.25, 4.05, 0),
        (2.75, 4.4, 0),
    ] {
        assert_eq!(
            section_hits(&mesh, WallAxis::Z, 4.0, across, y).len(),
            count,
            "at {across}, {y}"
        );
    }
    assert!(
        level
            .collision_aabbs()
            .iter()
            .any(|b| b.min_x < 2.0 && b.max_x > 2.0 && b.max_y >= 4.5),
        "conservative across the entire roof"
    );
    Ok(())
}

#[test]
fn a_tapered_lintel_keeps_one_finish_on_both_faces() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"cap","name":"Cap",
        "spawn":{"x":1,"z":1},"rooms":[{"width":8,"depth":8,"height":3}],
        "walls":[{"x":0,"z":2,"width":8,"depth":0.25,"openings":[{"kind":"window","offset":2,"width":1,"sill":1,"height":3}]},
          {"x":1,"z":2,"width":3,"depth":0.25,"height":4.75,"material":"core:pool_tile_wall_01"}]
    }"#).map_err(|e|e.to_string())?;
    level.rooms.first_mut().ok_or("room")?.ceiling =
        crate::engine::level::CeilingProfileDef::Gable {
            ridge: WallAxis::Z,
            ridge_rise: 2.0,
        };
    crate::engine::loader::validate_level(&level)?;
    let mesh = crate::engine::render::build_level_geometry(&level);
    for side in [2.0_f32, 2.25] {
        assert_eq!(
            section_hits(&mesh, WallAxis::X, side, 2.63, 4.13).len(),
            1,
            "face at {side}"
        );
    }
    Ok(())
}

#[test]
fn a_partial_sill_follows_the_roof_to_the_actual_cut() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"cap","name":"Cap",
        "spawn":{"x":1,"z":1},"rooms":[{"width":8,"depth":8,"height":3}],
        "walls":[{"x":0,"z":2,"width":8,"depth":0.25,"openings":[{"kind":"window","offset":1,"width":2,"sill":3.8,"height":0.5}]}]
    }"#).map_err(|e|e.to_string())?;
    level.rooms.first_mut().ok_or("room")?.ceiling =
        crate::engine::level::CeilingProfileDef::Gable {
            ridge: WallAxis::Z,
            ridge_rise: 2.0,
        };
    crate::engine::loader::validate_level(&level)?;
    let mesh = crate::engine::render::build_level_geometry(&level);
    for side in [2.0_f32, 2.25] {
        assert_eq!(
            section_hits(&mesh, WallAxis::X, side, 2.03, 3.74).len(),
            1,
            "solid to sill at {side}"
        );
        assert!(
            section_hits(&mesh, WallAxis::X, side, 2.03, 3.93).is_empty(),
            "actual opening"
        );
    }
    let scene = crate::engine::render::test_surface_scene(&level)?;
    for (x, plane, expected) in [
        (1.17_f32, 3.8_f32, false),
        (1.95, 3.8, true),
        (1.95, 4.3, false),
        (2.86, 4.3, true),
    ] {
        assert_eq!(
            scene.occluded([x, plane - 0.04, 2.1], [x, plane + 0.04, 2.1]),
            expected,
            "end of cap on roof at {x},{plane}"
        );
    }
    Ok(())
}

#[test]
fn crossing_wall_cuts_are_charged_to_the_mesh_budget() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"crossings","name":"Crossings",
        "spawn":{"x":0.45,"z":0.45},"rooms":[{"width":10,"depth":10,"height":3}],
        "walls":[{"x":0,"z":1,"width":10,"depth":0.125}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    let mut source = level.walls.pop().ok_or("fixture wall")?;
    for _ in 0_u8..2 {
        for i in 1_u8..10 {
            let mut wall = source.clone();
            match wall.axis() {
                WallAxis::X => wall.z = f32::from(i),
                WallAxis::Z => wall.x = f32::from(i),
            }
            level.walls.push(wall);
        }
        std::mem::swap(&mut source.x, &mut source.z);
        std::mem::swap(&mut source.width, &mut source.depth);
    }
    assert_partition_budget(&level)?;

    // These partitions make holes in both horizontal receivers without
    // crossing one another or even meeting the room boundary.
    let room = level.rooms.first_mut().ok_or("partition room")?;
    room.width = 4.0;
    room.depth = 4.0;
    level.walls.truncate(9);
    for wall in &mut level.walls {
        wall.x = 1.0;
        wall.z *= 0.375;
        wall.width = 2.0;
    }
    assert_partition_budget(&level)?;

    // Each independent finish strip can be cut by every partition even
    // when the partitions do not touch each other.
    for wall in &mut level.walls {
        wall.x = 0.0;
        wall.width = 4.0;
    }
    for index in 0..16_u8 {
        level
            .floor_patches
            .push(crate::engine::level::FloorPatchDef {
                x: f32::from(index).mul_add(0.25, 0.125),
                z: 0.0,
                width: 0.125,
                depth: 4.0,
                material: "core:pool_tile_floor_01".into(),
                shine: Some(0.75),
            });
    }
    assert_partition_budget(&level)
}

fn assert_partition_budget(level: &LevelDef) -> Result<(), String> {
    crate::engine::loader::validate_level(level)?;
    let mesh = crate::engine::render::build_level_geometry(level);
    let estimate = level.estimate_geometry();
    let indices = u64::try_from(mesh.index_count).map_err(|error| error.to_string())?;
    assert!(
        indices <= estimate.total_vertices,
        "partitions and their receivers generated {indices} indices, estimated {estimate:?}"
    );
    Ok(())
}

#[test]
fn wall_contact_budget_distinguishes_an_open_door_and_an_upper_storey() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"door","name":"Door",
        "spawn":{"x":1.5,"z":1.5},"rooms":[{"width":6,"depth":6,"height":3},
          {"width":6,"depth":6,"floor_y":4,"height":3}],
        "walls":[{"x":0,"z":2,"width":6,"depth":0.25,"height":3,
           "openings":[{"offset":2,"width":1,"height":2}]},
           {"x":2.5,"z":1,"width":0.25,"depth":4,"height":2}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let through_door = level.estimate_geometry().wall_quads;
    level.walls.last_mut().ok_or("partition")?.x = 3.25;
    assert!(
        level.estimate_geometry().wall_quads > through_door,
        "an uninterrupted partition cuts the jamb"
    );
    level.walls.last_mut().ok_or("partition")?.y = 4.0;
    assert_eq!(
        level.estimate_geometry().wall_quads,
        through_door,
        "the upper partition clears this wall"
    );
    Ok(())
}

#[test]
fn wall_budget_separates_collinear_paint_from_dense_crossings() -> Result<(), String> {
    use crate::engine::level::MAX_LEVEL_VERTICES;

    let mut level = level()?;
    let mut wall = level.walls.pop().ok_or("fixture wall")?;
    wall.x = 0.0;
    wall.width = 4.0;
    wall.depth = 0.002;
    level.walls.clear();
    for i in 1_u16..=1000 {
        wall.x = f32::from(i) * 0.001;
        level.walls.push(wall.clone());
    }
    assert!(
        level.estimate_geometry().total_vertices < MAX_LEVEL_VERTICES,
        "paint over one rigid frame needs only a linear number of ends"
    );
    for (i, layer) in (0_u16..).zip(&mut level.walls) {
        layer.x = 0.0;
        layer.height = Some(f32::from(i).mul_add(0.001, 1.0));
    }
    assert!(
        level.estimate_geometry().total_vertices < MAX_LEVEL_VERTICES,
        "stacked paint on the same footprint has no crossing cutters"
    );
    level.walls.clear();
    wall.x = 0.0;
    for i in 1_u16..=650 {
        wall.z = f32::from(i) * 0.005;
        level.walls.push(wall.clone());
        let mut other = wall.clone();
        std::mem::swap(&mut other.x, &mut other.z);
        std::mem::swap(&mut other.width, &mut other.depth);
        level.walls.push(other);
    }
    // The same two sets of partitions clear each other on different storeys.
    for other in level.walls.iter_mut().skip(1).step_by(2) {
        other.y = 4.0;
    }
    assert!(
        level.estimate_geometry().total_vertices < MAX_LEVEL_VERTICES,
        "parallel sets on separate storeys do not cut one another"
    );
    for other in &mut level.walls {
        other.y = 0.0;
    }
    let Err(error) = crate::engine::loader::validate_level(&level) else {
        return Err("unbudgeted grid was accepted".into());
    };
    assert!(error.contains("geometry is too complex"), "{error}");
    Ok(())
}

#[test]
fn flat_ceiling_keeps_the_wall_fit_limit_and_the_other_storey() -> Result<(), String> {
    for axis in [WallAxis::X, WallAxis::Z] {
        let mut level = stacked_wall(axis, 4.0, false)?;
        for (height, expected) in [(3.5, 63.0_f64), (3.4995, 63.0_f64), (3.4985, 64.0_f64)] {
            level.walls.first_mut().ok_or("wall")?.height = Some(height);
            crate::engine::loader::validate_level(&level)?;
            let mesh = crate::engine::render::build_level_geometry(&level);
            let ceiling = mesh.triangles_for(SurfaceKind::Ceiling);
            for (y, area) in [(3.0_f32, 64.0_f64), (7.5, expected)] {
                let actual: f64 = ceiling
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .filter(|tri| tri.iter().all(|v| (v.pos[1] - y).abs() < 0.00001))
                    .map(|[a, b, c]| {
                        let x = |v: &super::Vertex| f64::from(v.pos[0]);
                        let z = |v: &super::Vertex| f64::from(v.pos[2]);
                        (x(b) - x(a)).mul_add(z(c) - z(a), -(z(b) - z(a)) * (x(c) - x(a))) * 0.5_f64
                    })
                    .sum();
                assert!(
                    (actual - area).abs() < 0.000_1_f64,
                    "{axis:?}, wall height {height}, ceiling {y}: {actual} m² instead of {area}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn the_solid_side_owns_a_reveal_at_a_paint_boundary() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"jamb","name":"Jamb",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"width":6,"depth":6,"height":4}],
        "walls":[
         {"x":0,"z":2,"width":4,"depth":0.25,"height":3,"material":"core:plaster",
          "openings":[{"kind":"window","offset":1,"width":1,"sill":0.3,"height":0.7}]},
         {"x":2,"z":2,"width":1,"depth":0.25,"height":3,"material":"core:pool_tile_wall_01"}
        ]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    for axis in [WallAxis::Z, WallAxis::X] {
        if axis == WallAxis::X {
            for wall in &mut level.walls {
                std::mem::swap(&mut wall.x, &mut wall.z);
                std::mem::swap(&mut wall.width, &mut wall.depth);
            }
        }
        crate::engine::loader::validate_level(&level)?;
        let catalog = PropCatalog::builtin();
        let materials = MaterialTable::logical(&level, catalog.assets(), None);
        let lookup = MaterialLookup::new(&materials);
        let mesh = geometry::build_level_geometry_mesh(
            &level,
            &catalog,
            &[],
            &FixturePlacement::new(&level),
            &materials,
        );
        for (wall, across) in level.walls.iter().zip([1.0_f32, 2.0]) {
            let expected = lookup.key(
                super::MaterialSlot::Wall,
                wall.material_ref().ok_or("paint")?,
            );
            assert_eq!(
                section_hits(&mesh, axis, across, 2.18, 0.49),
                [expected],
                "jamb at {across} {axis:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn an_implicit_open_eave_cannot_hide_a_real_flat_cap() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"open","name":"Open",
        "spawn":{"x":1,"z":1},"rooms":[{"width":8,"depth":8,"height":3,"ceiling":{"kind":"open"}}],
        "walls":[{"x":1,"z":2,"width":5,"depth":0.25,"height":3},
          {"x":2,"z":2,"width":2,"depth":0.25}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    for _ in 0_u8..2 {
        crate::engine::loader::validate_level(&level)?;
        let mesh = crate::engine::render::build_level_geometry(&level);
        for x in [1.13_f32, 3.1] {
            let mut hits = 0_usize;
            for range in &mesh.ranges {
                for triangle in range.indices.as_chunks::<3>().0 {
                    let points: Vec<_> = triangle
                        .iter()
                        .filter_map(|i| range.vertices.get(usize::from(*i)))
                        .copied()
                        .map(|mut v| {
                            v.pos.swap(1, 2);
                            v
                        })
                        .collect();
                    if points.len() == 3
                        && points
                            .iter()
                            .all(|v| (v.pos[2] - 3.0).abs() < 1.0e-5 && v.normal[1] > 0.99)
                        && covers_xy(&points, x, 2.1)
                    {
                        hits = hits.saturating_add(1);
                    }
                }
            }
            assert_eq!(hits, 1, "cap at {x}");
        }
        level.walls.reverse();
    }
    Ok(())
}

#[test]
fn an_opening_above_a_lower_roof_cannot_raise_the_sill_into_the_next_storey() -> Result<(), String>
{
    let level=LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"sill","name":"Sill",
        "spawn":{"x":1,"z":1},
        "rooms":[{"width":4,"depth":4,"height":3},{"x":4,"width":4,"depth":4,"height":8},{"width":4,"depth":4,"floor_y":4,"height":3}],
        "walls":[{"x":1,"z":2,"width":6,"depth":0.25,"openings":[
          {"kind":"window","offset":1,"width":4,"sill":5,"height":1}]}]
    }"#).map_err(|e|e.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let mesh = crate::engine::render::build_level_geometry(&level);
    let record = crate::engine::package::collision::CompiledCollision::from_level(&level);
    let rays = crate::engine::render::test_surface_scene(&level)?;
    for (x, y, expected) in [
        (3.1_f32, 4.52_f32, false),
        (3.1, 2.52, true),
        (5.1, 4.52, true),
        (5.1, 5.42, false),
        (5.1, 6.43, true),
    ] {
        let blocked = record.walls.iter().any(|b| {
            b.min_x < x
                && b.max_x > x
                && b.min_y < y
                && b.max_y > y
                && b.min_z <= 2.0
                && b.max_z >= 2.25
        });
        assert_eq!(blocked, expected, "collision {x},{y}");
        assert_eq!(
            section_hits(&mesh, WallAxis::X, 2.0, x, y).len(),
            usize::from(expected),
            "wall {x},{y}"
        );
        assert_eq!(
            rays.occluded([x, y, 1.5], [x, y, 2.6]),
            expected,
            "trace {x},{y}"
        );
    }
    Ok(())
}

#[test]
fn upper_trim_hides_only_the_caps_that_meet_its_own_storey() -> Result<(), String> {
    let mut level=LevelDef::from_json(r#"{
      "schema":"places-level","format_version":1,"id":"caps","name":"Caps","spawn":{"x":0.5,"z":0.5},
      "rooms":[{"width":6,"depth":6,"height":3},{"width":6,"depth":6,"floor_y":4,"height":3}],
      "baseboards":[{"x":1,"z":2,"y":4,"length":3,"height":0.125,"thickness":0.1},
                    {"x":1,"z":3,"y":6.875,"length":3,"height":0.125,"thickness":0.1}]}
    "#).map_err(|e|e.to_string())?;
    for _ in 0_u8..2 {
        crate::engine::loader::validate_level(&level)?;
        let mesh = crate::engine::render::build_level_geometry(&level);
        for (y, count) in [(4.0_f32, 0), (4.125, 2), (6.875, 2), (7.0, 0)] {
            let faces = mesh
                .triangles_for(SurfaceKind::Wall)
                .as_chunks::<3>()
                .0
                .iter()
                .filter(|tri| {
                    tri.iter().all(|v| {
                        (v.pos[1] - y).abs() < 1e-5 && v.pos[2] >= 1.99 && v.pos[2] <= 3.11
                    })
                })
                .count();
            assert_eq!(faces, count, "trim cap at {y}");
        }
        level.rooms.reverse();
    }
    Ok(())
}
