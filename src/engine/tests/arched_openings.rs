//! One room and one wall protect the arched aperture across mesh, player and
//! light occlusion paths. This uses CPU geometry with no assets or atlas bake.
use glam::Vec2;

use crate::engine::collision::{PLAYER_HEIGHT, PLAYER_RADIUS, square_overlaps_wall};
use crate::engine::level::{
    LevelDef, OpeningShape, WalkableFloor, construction::TunnelDef, wall_solid_slices_profiled,
};
use crate::engine::lighting::Visibility;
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
            (slice.start..=slice.end).contains(&1.5) && (slice.bottom - 2.2).abs() < 1e-4
        }),
        "the opening must keep its crown at the ridge despite lower ceiling at both jambs",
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
          "spawn":{"x":3,"z":3.5},"rooms":[{"width":6,"depth":4,"height":2.46}]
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
