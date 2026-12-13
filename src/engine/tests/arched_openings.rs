//! One room and one wall protect the arched aperture across mesh, player and
//! light occlusion paths. This uses CPU geometry with no assets or atlas bake.
use glam::Vec2;

use crate::engine::collision::{PLAYER_HEIGHT, PLAYER_RADIUS, square_overlaps_wall};
use crate::engine::level::{
    CeilingProfileDef, LevelDef, OpeningShape, WalkableFloor, WallAxis, construction::TunnelDef,
    wall_solid_slices_profiled,
};
use crate::engine::lighting::{LevelLighting, Visibility};
use crate::engine::render::{SurfaceKind, Vertex, build_level_geometry};

#[test]
fn arched_opening_shares_its_aperture_across_mesh_collision_and_light() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"arch","name":"Arch",
        "spawn":{"x":1.5,"z":3.5},
        "rooms":[{"width":6,"depth":4,"height":3}],
        "walls":[{"x":0,"z":2,"width":6,"depth":0.2,"height":3,"openings":[
            {"shape":"arch","offset":0.7,"width":1.6,"height":2.2},
            {"offset":3.7,"width":1.6,"height":2.2}
        ]}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let walls = level.collision_aabbs();
    let light = Visibility::build(&level, &[]);
    let wall_faces = build_level_geometry(&level).triangles_for(SurfaceKind::Wall);
    assert!(
        has_angled_soffit(&wall_faces),
        "wall crown must use angled sheets"
    );
    assert!(
        wall_faces
            .iter()
            .any(|vertex| (vertex.pos[0] - 1.5).abs() < 1e-4 && (vertex.pos[1] - 2.2).abs() < 1e-4),
        "the visible mesh must reach the exact crown"
    );
    for (x, y, blocked) in [
        (1.51_f32, 2.12_f32, false),
        (1.51, 2.26, true),
        (0.76, 1.94, true),
        (2.25, 1.94, true),
        (2.25, 1.15, false),
        (2.45, 1.15, true),
        (5.25, 1.94, false),
    ] {
        assert_eq!(
            wall_faces
                .as_chunks::<3>()
                .0
                .iter()
                .any(|face| wall_face_covers(face, 2.0, Vec2::new(x, y))),
            blocked,
            "mesh aperture at ({x}, {y})",
        );
        assert_eq!(
            light.occludes_anywhere([x, y, 1.5], [x, y, 2.5]),
            blocked,
            "light aperture at ({x}, {y})",
        );
    }
    for (x, blocked) in [(1.5_f32, false), (1.82, true), (2.45, true), (4.82, false)] {
        assert_eq!(
            walls.iter().any(|wall| {
                wall.blocks_body(0.0, PLAYER_HEIGHT)
                    && square_overlaps_wall(Vec2::new(x, 2.1), PLAYER_RADIUS, wall)
            }),
            blocked,
            "standing player across the wall at x={x}",
        );
    }
    // Lower roof edges must not become a flat header at the central ridge.
    let mut gable_wall = level.walls.first().ok_or("Missing test wall")?.clone();
    let roof = |offset: f32| (offset - 1.5).abs().mul_add(-1.3, 2.4).max(1.2);
    assert_eq!(
        wall_solid_slices_profiled(&gable_wall, roof, &[0.7008]),
        wall_solid_slices_profiled(&gable_wall, roof, &[]),
        "a roof boundary cannot create a hairline face beside a rigid wall's arch jamb",
    );
    gable_wall.height = None;
    gable_wall.openings.truncate(1);
    let gable_slices = wall_solid_slices_profiled(&gable_wall, roof, &[1.5]);
    assert!(
        gable_slices.iter().any(|slice| {
            (slice.start..=slice.end).contains(&1.5) && (2.19..=2.2).contains(&slice.bottom)
        }),
        "collision at the ridge must stay close to the authored crown despite the lower jambs",
    );
    check_pitched_arch_soffit(&level)?;
    let mut overlay = level.walls.first().ok_or("Missing test wall")?.clone();
    overlay.x = 2.8;
    overlay.width = 0.45;
    overlay.openings.clear();
    let mut coalesced = level;
    coalesced.walls.push(overlay);
    let mesh = build_level_geometry(&coalesced).triangles_for(SurfaceKind::Wall);
    assert!(
        has_angled_soffit(&mesh),
        "a coincident overlay outside the opening must preserve the faceted soffit",
    );
    Ok(())
}

// The pitched roof crosses the crown at the low side of the wall only.
fn check_pitched_arch_soffit(level: &LevelDef) -> Result<(), String> {
    let mut pitched = level.clone();
    pitched.walls.first_mut().ok_or("Missing test wall")?.height = None;
    let room = pitched.rooms.first_mut().ok_or("Missing test room")?;
    room.height = 1.0;
    room.ceiling = CeilingProfileDef::Gable {
        ridge: WallAxis::X,
        ridge_rise: 1.25,
    };
    let carrier = pitched.rooms.first().ok_or("Missing pitched room")?;
    let mesh = build_level_geometry(&pitched).triangles_for(SurfaceKind::Wall);
    let soffit: Vec<_> = mesh
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|face| triangle_has_slope(face))
        .collect();
    assert!(
        !soffit.is_empty(),
        "a partially clipped arch retains its angled underside"
    );
    assert!(
        soffit.into_iter().flatten().all(|vertex| {
            let [x, y, z] = vertex.pos;
            y <= carrier.ceiling_y_at(x, z) + 1e-4
        }),
        "the soffit cannot extend beyond either side of a pitched roof",
    );
    Ok(())
}

// The middle of the passage needs the same aperture as its mouth. CPU-only
// samples guard against an open decorative arch over a flat physical ceiling.
#[test]
fn arched_passage_extrudes_the_profile_and_retains_the_room_floor() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
          "schema":"places-level","format_version":1,"id":"passage","name":"Passage",
          "spawn":{"x":3,"z":3.5},"rooms":[{"width":6,"depth":4,"height":2.46}],
          "walls":[{"x":1.1,"z":0,"width":0.2,"depth":4}]
        }"#,
    )
    .map_err(|error| error.to_string())?;
    for shape in [OpeningShape::Arch, OpeningShape::FloorArch] {
        level.rooms.first_mut().ok_or("Missing test room")?.tunnels = vec![TunnelDef {
            start: [3.0, 1.0],
            end: [3.0, 3.0],
            width: 2.4,
            clearance: 2.35,
            thickness: 0.1,
            shape,
            material: None,
        }];
        crate::engine::loader::validate_level(&level)?;
        let walls = level.collision_aabbs();
        let light = Visibility::build(&level, &[]);
        let mesh = build_level_geometry(&level).triangles_for(SurfaceKind::Wall);
        assert!(
            has_angled_soffit(&mesh),
            "{shape:?} passage must use angled sheets"
        );
        check_lining_joints(&mesh, shape)?;
        check_lining_zone(&level)?;

        assert!(
            !mesh.as_chunks::<3>().0.iter().any(|[a, b, c]| {
                (1.71..4.29).contains(&a.pos[0])
                    && (a.pos[0] - b.pos[0]).abs() < 1e-4
                    && (a.pos[0] - c.pos[0]).abs() < 1e-4
                    && [a, b, c].iter().any(|vertex| vertex.pos[1] > 2.36)
            }),
            "{shape:?} should have no interior faces between solid bands above the crown",
        );
        assert!(
            mesh.as_chunks::<3>().0.iter().any(|face| {
                face.iter()
                    .all(|vertex| (vertex.pos[1] - 2.45).abs() < 1e-4)
            }),
            "{shape:?} must retain the shell cap when 1 cm below the ceiling",
        );
        let floor = WalkableFloor::from_level(&level);
        for (x, y, blocked) in [
            (3.0_f32, 2.2_f32, false),
            (3.0, 2.42, true),
            (4.08, 2.0, true),
            (4.19, 0.50, shape == OpeningShape::FloorArch),
        ] {
            assert_eq!(
                mesh.as_chunks::<3>().0.iter().any(|face| wall_face_covers(
                    face,
                    1.0,
                    Vec2::new(x, y)
                )),
                blocked,
                "{shape:?} mouth at ({x},{y})",
            );
            for z in [1.1_f32, 2.0, 2.9] {
                assert_eq!(
                    walls.iter().any(|wall| {
                        wall.supports_center(x, z) && (wall.min_y..wall.max_y).contains(&y)
                    }),
                    blocked,
                    "{shape:?} collision at ({x},{y},{z})",
                );
            }
            assert_eq!(
                light.occludes_anywhere([x, y, 0.8], [x, y, 3.2]),
                blocked,
                "{shape:?} light along the passage at ({x},{y})",
            );
        }
        for z in [0.9_f32, 1.0, 2.0, 3.0, 3.1] {
            assert!(
                floor
                    .height_at(3.0, z)
                    .is_some_and(|height| height.abs() < 1e-4),
                "{shape:?} continuous floor at z={z}",
            );
        }
    }
    Ok(())
}

fn check_lining_zone(level: &LevelDef) -> Result<(), String> {
    let lighting = LevelLighting::bake(level);
    let zone = |x| lighting.probe_region_at(0, [x, 0.5, 2.5]);
    let passage = zone(3.0).ok_or("missing passage region")?;
    assert_ne!(
        zone(0.6),
        Some(passage),
        "partition must isolate the side area"
    );
    assert!(
        lighting.wall_contains_point(2.1, 2.31, 2.5)
            && !lighting.wall_contains_point(2.1, 0.5, 2.5),
        "the grid probe should be buried above a clear receiver"
    );
    assert_eq!(
        zone(2.1),
        Some(passage),
        "air under the vault must use the passage fill"
    );
    Ok(())
}

fn check_lining_joints(mesh: &[Vertex], shape: OpeningShape) -> Result<(), String> {
    // Each longitudinal sheet has its own vertices. At the mouth those
    // copies must agree with each other, but not with the end face.
    let facets = shape.facets(0.0, 2.4, 2.35);
    let joints = facets
        .iter()
        .map(|f| (f.span[0], f.height[0]))
        .chain(facets.last().map(|f| (f.span[1], f.height[1])));
    for (offset, y) in joints {
        let x = 1.8 + offset;
        if y <= 0.0 {
            continue; // A floor arch starts without a straight leg.
        }
        let joint = mesh.iter().filter(|v| {
            (v.pos[0] - x).abs() < 1e-4
                && (v.pos[1] - y).abs() < 1e-4
                && (v.pos[2] - 1.0).abs() < 1e-4
        });
        assert!(
            joint.clone().any(|v| v.normal[2] < -0.999),
            "hard mouth at {x},{y}"
        );
        let mut lining = joint.filter(|v| v.normal[2].abs() < 1e-4);
        let first = lining.next().ok_or("missing passage lining")?;
        assert!(lining.clone().next().is_some(), "shared joint at {x},{y}");
        for other in lining {
            assert_eq!(
                first.normal.map(f32::to_bits),
                other.normal.map(f32::to_bits),
                "lining normal at {x},{y}"
            );
            assert_eq!(
                first.caustics_albedo.map(f32::to_bits),
                other.caustics_albedo.map(f32::to_bits),
                "tint at {x},{y}"
            );
            assert_eq!(
                first.color.map(f32::to_bits),
                other.color.map(f32::to_bits),
                "Static shading at {x},{y}"
            );
        }
    }
    Ok(())
}

fn has_angled_soffit(mesh: &[Vertex]) -> bool {
    mesh.as_chunks::<3>().0.iter().any(triangle_has_slope)
}

fn triangle_has_slope(triangle: &[Vertex; 3]) -> bool {
    (0_u8..3).all(|axis| {
        let (min, max) = triangle
            .iter()
            .map(|vertex| match axis {
                0 => vertex.pos[0],
                1 => vertex.pos[1],
                _ => vertex.pos[2],
            })
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(min, max), at| {
                (min.min(at), max.max(at))
            });
        max - min > 0.001
    })
}

fn wall_face_covers(face: &[Vertex; 3], z: f32, point: Vec2) -> bool {
    if !face.iter().all(|vertex| (vertex.pos[2] - z).abs() < 1e-4) {
        return false;
    }
    let [a, b, c] = face.map(|vertex| Vec2::new(vertex.pos[0], vertex.pos[1]));
    let sides = [(a, b), (b, c), (c, a)].map(|(lo, hi)| {
        Vec2::new(hi.x - lo.x, hi.y - lo.y).perp_dot(Vec2::new(point.x - lo.x, point.y - lo.y))
    });
    sides.iter().all(|&side| side >= 0.0) || sides.iter().all(|&side| side <= 0.0)
}
