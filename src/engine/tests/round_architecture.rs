//! Drawn segment endpoints, movement boxes and prepared records for curved solids.
use crate::engine::{
    level::{ARC_COLLISION_STEPS, LevelDef},
    loader::validate_level,
    package::collision::{CompiledCollision, read_collision, write_collision},
    render::{SurfaceKind, build_level_geometry, test_surface_scene},
};

fn geometric_normal([origin, first, last]: [[f32; 3]; 3]) -> glam::Vec3 {
    let edge = |p: [f32; 3]| glam::Vec3::new(p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]);
    edge(first).cross(edge(last))
}

fn curved_room() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"curve","name":"Curve",
        "spawn":{"x":-9,"z":9},
        "rooms":[{"x":-10,"z":-10,"width":20,"depth":20,"height":5}],
        "arc_walls":[{"x":0,"z":0,"radius":8,"height":3,"thickness":0.2,
                      "start_degrees":-30,"sweep_degrees":180,"segments":3}]
    }"#,
    )
    .map_err(|e| e.to_string())
}

#[test]
fn coarse_chord_matches_both_sides_of_the_mesh() -> Result<(), String> {
    check_chord(8.0, 0.2, 30.0, 3)
}

#[test]
fn thin_chord_matches_both_sides_of_the_mesh() -> Result<(), String> {
    check_chord(2.0, 0.01, 7.5, 6)
}

fn check_chord(radius: f32, thickness: f32, half: f32, segments: u16) -> Result<(), String> {
    let mut level = curved_room()?;
    let cosine = half.to_radians().cos();
    let inside = thickness.mul_add(-0.5, radius) * cosine;
    let outside = thickness.mul_add(0.5, radius) * cosine;
    for sign in [1.0_f32, -1.0] {
        let arc = level.arc_walls.first_mut().ok_or("arc")?;
        arc.segments = Some(u32::from(segments));
        arc.start_degrees = -half * sign;
        arc.sweep_degrees = sign * 2.0 * half * f32::from(segments);
        arc.radius = radius;
        arc.thickness = thickness;
        validate_level(&level)?;
        let mesh = build_level_geometry(&level);
        let triangles = mesh.triangles_for(SurfaceKind::Wall);
        let light = test_surface_scene(&level)?;
        for (distance, outward) in [(inside, 1.0_f32), (outside, -1.0)] {
            let faces: Vec<_> = triangles
                .as_chunks::<3>()
                .0
                .iter()
                .filter(|face| face.iter().all(|v| (v.pos[2] + distance).abs() < 2.0e-6))
                .collect();
            assert_eq!(
                faces.len(),
                2,
                "one face at {distance} with sweep sign {sign}"
            );
            for face in faces {
                assert!(
                    geometric_normal(face.map(|v| v.pos)).z * outward > 0.0,
                    "face winding at {distance}"
                );
            }
            assert!(
                light.occluded([0.0, 1.5, -distance - 0.002], [0.0, 1.5, -distance + 0.002]),
                "real chord at {distance}"
            );
        }
        let collision = read_collision(&write_collision(&CompiledCollision::from_level(&level))?)?;
        assert_eq!(
            collision.walls.len(),
            if segments == 3 { 96 } else { 48 },
            "each 60-degree chord has 32 strips and each 15-degree chord has eight"
        );
        let north: Vec<_> = collision
            .walls
            .iter()
            .filter(|b| b.min_x <= 0.0 && b.max_x >= 0.0 && b.min_z < 0.0)
            .collect();
        let nearest = north.iter().map(|b| -b.max_z).fold(f32::INFINITY, f32::min);
        let farthest = north.iter().map(|b| -b.min_z).fold(0.0_f32, f32::max);
        assert!(
            (nearest - inside).abs() < 0.00001 && (farthest - outside).abs() < 0.00001,
            "X=0 on the north chord: expected {inside}..{outside}, got {nearest}..{farthest}"
        );
    }
    Ok(())
}

#[test]
fn signed_full_rings_close_on_the_same_station_without_end_faces() -> Result<(), String> {
    let mut level = curved_room()?;
    for sweep in [-360.0_f32, 359.999_5] {
        let arc = level.arc_walls.first_mut().ok_or("arc")?;
        arc.sweep_degrees = sweep;
        arc.segments = Some(8);
        arc.start_degrees = 17.0;
        let surfaces = crate::engine::level::LevelSurfaces::new(&level);
        let curve = level.arc_walls.first().ok_or("arc")?;
        let boxes = curve.collision_boxes(&surfaces);
        assert_eq!(
            boxes.len(),
            8 * 32,
            "45-degree chords are subdivided without adding mesh segments"
        );
        let mesh = build_level_geometry(&level);
        let faces = mesh.triangles_for(SurfaceKind::Wall);
        let ring = faces.as_chunks::<3>().0.iter().filter(|tri| {
            tri.iter().all(|v| (0.0..=3.0).contains(&v.pos[1]))
                && tri.iter().any(|v| v.pos[1] > 0.0)
        });
        assert_eq!(
            ring.count(),
            8 * 3 * 2,
            "only the two walls and top above the slab"
        );
        for radius in [7.9_f32, 8.1] {
            let angle = 17.0_f32.to_radians();
            let pt = [radius * angle.sin(), 0.0, -radius * angle.cos()];
            let uvs: Vec<_> = faces
                .iter()
                .filter(|v| v.pos.map(f32::to_bits) == pt.map(f32::to_bits))
                .map(|v| v.uv[0])
                .collect();
            assert!(
                uvs.contains(&0.0) && uvs.iter().any(|u| u.abs() > 1.0),
                "wrapped edge must use identical positions with continued phase {uvs:?}"
            );
        }
        let collision = read_collision(&write_collision(&CompiledCollision::from_level(&level))?)?;
        assert_eq!(collision.walls.len(), boxes.len());
    }
    Ok(())
}

#[test]
fn curved_header_boxes_cover_the_drawn_grade_without_the_ridge_at_every_end() -> Result<(), String>
{
    use crate::engine::level::{CeilingProfileDef, WallAxis};
    let mut level = curved_room()?;
    level.rooms.first_mut().ok_or("room")?.ceiling = CeilingProfileDef::Gable {
        ridge: WallAxis::Z,
        ridge_rise: 2.0,
    };
    let arc = level.arc_walls.first_mut().ok_or("arc")?;
    arc.start_degrees = 0.0;
    arc.height = None;
    validate_level(&level)?;
    let boxes = level.collision_aabbs();
    let mesh = build_level_geometry(&level);
    let angle = 60.0_f32.to_radians();
    let high = 7.0;
    let low = angle.sin().mul_add(-1.6, high);
    for radius in [7.9_f32, 8.1] {
        let x = radius * angle.sin();
        let z = -radius * angle.cos();
        assert!(
            mesh.triangles_for(SurfaceKind::Wall)
                .iter()
                .any(|v| (v.pos[0] - x).abs() < 1.0e-5
                    && (v.pos[2] - z).abs() < 1.0e-5
                    && (v.pos[1] - low).abs() < 1.0e-5),
            "the two radii share the centreline profile"
        );
        for n in 0..=16_u16 {
            let t = f32::from(n) / 16.0;
            let at = (z + radius).mul_add(t, -radius);
            let roof = (low - high).mul_add(t, high);
            let peak = boxes
                .iter()
                .filter(|b| {
                    b.min_x - 1.0e-5 <= x * t
                        && b.max_x + 1.0e-5 >= x * t
                        && b.min_z - 1.0e-5 <= at
                        && b.max_z + 1.0e-5 >= at
                })
                .map(|b| b.max_y)
                .fold(0.0_f32, f32::max);
            assert!(
                peak + 1.0e-5 >= roof,
                "{peak} must cover the drawn face to {roof}"
            );
            if n == 16 {
                assert!(peak < 6.1, "a low end should not carry the ridge ({peak})");
            }
        }
    }
    Ok(())
}

fn arch_room() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"archway","name":"Archway",
        "spawn":{"x":1,"z":1},
        "rooms":[{"x":-12,"z":-12,"width":24,"depth":24,"height":5}],
        "archways":[{"x":6,"z":2,"width":4,"depth":0.4,"height":3,"y":1,
                     "opening_width":2,"opening_height":2.4,"arch_rise":0.4}]
    }"#,
    )
    .map_err(|e| e.to_string())
}

#[test]
fn raised_archway_piers_header_and_soffit_share_the_resolved_base() -> Result<(), String> {
    let mut level = arch_room()?;
    for along_x in [true, false] {
        let piece = level.archways.first_mut().ok_or("arch")?;
        if !along_x {
            std::mem::swap(&mut piece.x, &mut piece.z);
            std::mem::swap(&mut piece.width, &mut piece.depth);
        }
        validate_level(&level)?;
        let collision = read_collision(&write_collision(&CompiledCollision::from_level(&level))?)?;
        assert_eq!(collision.walls.len(), 3);
        assert_eq!(
            collision
                .walls
                .iter()
                .filter(|b| (b.min_y - 1.0).abs() < 1.0e-5 && (b.max_y - 4.0).abs() < 1.0e-5)
                .count(),
            2
        );
        assert!(
            collision
                .walls
                .iter()
                .any(|b| (b.min_y - 3.0).abs() < 1.0e-5 && (b.max_y - 4.0).abs() < 1.0e-5),
            "conservative header at the spring"
        );
        let scene = test_surface_scene(&level)?;
        let point = |along, across, y| {
            if along_x {
                [along, y, across]
            } else {
                [across, y, along]
            }
        };
        for (along, y, blocked) in [
            (6.5_f32, 0.6_f32, false),
            (6.5, 3.7, true),
            (8.0, 3.22, false),
            (8.0, 3.6, true),
        ] {
            assert_eq!(
                scene.occluded(point(along, 1.8, y), point(along, 2.6, y)),
                blocked,
                "archway along X={along_x}, along {along}, y={y}"
            );
        }
        assert!(
            scene.occluded(point(8.0, 2.17, 3.3), point(8.0, 2.17, 3.5)),
            "soffit reaches the crown"
        );
    }
    Ok(())
}

#[test]
fn archway_without_centre_support_uses_the_collision_base() -> Result<(), String> {
    let mut level = arch_room()?;
    level.rooms.first_mut().ok_or("room")?.width = 16.0;
    for base in [None, Some(1.0_f32)] {
        level.archways.first_mut().ok_or("arch")?.y = base;
        validate_level(&level)?;
        let foot = base.unwrap_or(0.0);
        let walls = level.collision_aabbs();
        assert_eq!(walls.len(), 3);
        assert!(
            walls.iter().any(|b| (b.min_y - foot).abs() < 1.0e-5),
            "absolute base or level default"
        );
        let scene = test_surface_scene(&level)?;
        assert!(
            scene.occluded([6.5, foot + 0.1, 1.7], [6.5, foot + 0.1, 2.6]),
            "visible pier at {foot}"
        );
    }
    Ok(())
}

#[test]
fn translated_archway_cap_uses_the_same_world_frame_as_the_block() -> Result<(), String> {
    use crate::engine::package::mesh::{read_mesh, write_mesh};
    for (along_x, origin, base, clearance, exposed) in [
        (true, 6.0_f32, 0.0_f32, 2.0_f32, true),
        (false, -10.0, 0.0, 2.0, true),
        (false, 6.0, 1.0, 0.021, true),
        (true, -10.0, 1.0, -0.021, true),
        (true, 6.0, 1.0, 0.019, false),
        (false, -10.0, 1.0, -0.019, false),
        (false, 6.0, 0.0, 0.0, false),
    ] {
        let mut level = arch_room()?;
        let top = base + 3.0;
        level.rooms.first_mut().ok_or("room")?.height = top + clearance;
        let arch = level.archways.first_mut().ok_or("arch")?;
        arch.y = Some(base);
        arch.x = origin;
        if !along_x {
            std::mem::swap(&mut arch.x, &mut arch.z);
            std::mem::swap(&mut arch.width, &mut arch.depth);
        }
        validate_level(&level)?;
        let mesh = read_mesh(&write_mesh(&build_level_geometry(&level))?)?;
        let mut caps = 0_usize;
        for range in mesh
            .ranges
            .iter()
            .filter(|r| r.key.kind == SurfaceKind::Wall)
        {
            for indices in range.indices.as_chunks::<3>().0 {
                let corners = indices.map(|i| range.vertices.get(usize::from(i)));
                let [Some(origin_vertex), Some(first), Some(last)] = corners else {
                    return Err("bad range".into());
                };
                let triangle = [origin_vertex, first, last];
                if triangle.iter().any(|v| (v.pos[1] - top).abs() > 1.0e-5) {
                    continue;
                }
                caps = caps.saturating_add(1);
                assert!(
                    range.key.casts_shadow(),
                    "the exposed cap is an ordinary caster"
                );
                assert!(
                    geometric_normal(triangle.map(|v| v.pos)).y > 0.0,
                    "upward cap winding"
                );
                for v in triangle {
                    let [x, _, z] = v.pos;
                    let (along, across) = if along_x { (x, z) } else { (z, x) };
                    assert!(
                        (origin..=origin + 4.0).contains(&along) && (2.0..=2.4).contains(&across),
                        "detached cap at {:?} for {origin} X={along_x}",
                        v.pos
                    );
                    let tile = crate::engine::assets::DEFAULT_TILE_METRES;
                    assert_eq!(v.uv, [along / tile, across / tile]);
                    assert!(
                        v.pos
                            .iter()
                            .zip(range.bounds.min)
                            .zip(range.bounds.max)
                            .all(|((&p, min), max)| min <= p && p <= max),
                        "stored bounds include the cap"
                    );
                }
            }
        }
        assert_eq!(caps, if exposed { 2 } else { 0 }, "clearance {clearance}");
        if exposed {
            let rays = test_surface_scene(&level)?;
            let at = |along, y| {
                if along_x {
                    [along, y, 2.19]
                } else {
                    [2.19, y, along]
                }
            };
            for (x, hit) in [(origin + 1.73, true), (1.73, false)] {
                assert_eq!(
                    rays.occluded(at(x, top - 0.01), at(x, top + 0.01)),
                    hit,
                    "cap at {x}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn default_archway_follows_the_centre_region_with_a_conservative_header() -> Result<(), String> {
    let mut level = arch_room()?;
    level.archways.first_mut().ok_or("arch")?.y = None;
    level.floor_regions.push(
        serde_json::from_str(r#"{"x":5,"z":1,"width":6,"depth":3,"offset_y":0.5}"#)
            .map_err(|e| e.to_string())?,
    );
    validate_level(&level)?;
    let mesh = build_level_geometry(&level);
    let estimate = level.estimate_geometry();
    let indices = u64::try_from(mesh.index_count).map_err(|e| e.to_string())?;
    assert!(
        indices <= estimate.total_vertices,
        "check the estimated mesh budget"
    );
    let scene = test_surface_scene(&level)?;
    assert!(
        scene.occluded([6.3, 3.32, 1.6], [6.3, 3.32, 2.7]),
        "pier follows the raised centre"
    );
    assert!(
        !scene.occluded([8.0, 2.77, 1.6], [8.0, 2.77, 2.7]),
        "the visual crown is above the spring"
    );
    assert!(
        level.collision_aabbs().iter().any(|b| b.min_x <= 8.0
            && b.max_x >= 8.0
            && (b.min_y - 2.5).abs() < 1.0e-5
            && (b.max_y - 3.5).abs() < 1.0e-5),
        "conservative header"
    );
    Ok(())
}

#[test]
fn chord_cap_and_vertical_phase_follow_both_radii_under_a_gable() -> Result<(), String> {
    use crate::engine::{
        assets::DEFAULT_TILE_METRES,
        level::{CeilingProfileDef, WallAxis},
    };
    let mut level = curved_room()?;
    level.rooms.first_mut().ok_or("room")?.ceiling = CeilingProfileDef::Gable {
        ridge: WallAxis::Z,
        ridge_rise: 2.0,
    };
    let arc = level.arc_walls.first_mut().ok_or("arc")?;
    arc.start_degrees = 0.0;
    arc.height = None;
    validate_level(&level)?;
    let mesh = build_level_geometry(&level);
    let walls = mesh.triangles_for(SurfaceKind::Wall);
    let angle = 60.0_f32.to_radians();
    for radius in [7.9_f32, 8.1] {
        let at_seam = |v: &&crate::engine::render::Vertex| {
            radius.mul_add(-angle.sin(), v.pos[0]).abs() < 1.0e-5
                && radius.mul_add(angle.cos(), v.pos[2]).abs() < 1.0e-5
                && v.pos[1].abs() < 1.0e-5
        };
        let phases: Vec<_> = walls.iter().filter(at_seam).map(|v| v.uv[1]).collect();
        assert!(
            phases.len() >= 2
                && phases
                    .iter()
                    .all(|v| (v - 7.0 / DEFAULT_TILE_METRES).abs() < 1.0e-5),
            "one vertical phase at shared station {radius}, got {phases:?}"
        );
    }
    // Only the centreline of this tapered chord coincides with the roof.
    let caps = walls.as_chunks::<3>().0.iter().filter(|triangle| {
        triangle.iter().all(|v| v.pos[1] > 5.5 && v.pos[2] < -3.9)
            && triangle.iter().any(|v| v.pos[0] < 0.01)
            && triangle.iter().any(|v| v.pos[0] > 6.0)
            && geometric_normal(triangle.map(|v| v.pos)).y > 0.1
    });
    assert_eq!(caps.count(), 2, "do not drop the exposed chord top");
    Ok(())
}

#[test]
fn archway_caps_require_a_real_ceiling_to_be_flush() -> Result<(), String> {
    use crate::engine::level::CeilingProfileDef;
    for open in [true, false] {
        let mut level = arch_room()?;
        let room = level.rooms.first_mut().ok_or("room")?;
        room.height = 4.0;
        if open {
            room.ceiling = CeilingProfileDef::Open;
        } else {
            room.width = 16.0;
        }
        validate_level(&level)?;
        let scene = test_surface_scene(&level)?;
        assert!(
            scene.occluded([7.73, 3.99, 2.19], [7.73, 4.01, 2.19]),
            "exposed cap, open={open}"
        );
    }
    Ok(())
}

#[test]
fn curved_wall_has_a_cap_at_the_open_eave_height() -> Result<(), String> {
    let mut level = curved_room()?;
    level.rooms.first_mut().ok_or("room")?.ceiling = crate::engine::level::CeilingProfileDef::Open;
    level.arc_walls.first_mut().ok_or("arc")?.height = None;
    validate_level(&level)?;
    let scene = test_surface_scene(&level)?;
    assert!(
        scene.occluded([0.0, 4.99, -6.93], [0.0, 5.01, -6.93]),
        "cap at the eave with open sky"
    );
    Ok(())
}

#[test]
fn flush_caps_stop_at_the_closed_room_boundary() -> Result<(), String> {
    let mut arch = arch_room()?;
    let room = arch.rooms.first_mut().ok_or("room")?;
    room.height = 4.0;
    room.width = 20.0;
    let mut curve = curved_room()?;
    curve.rooms.first_mut().ok_or("room")?.width = 10.0;
    curve.arc_walls.first_mut().ok_or("arc")?.height = Some(5.0);
    for (level, seam, height, north) in [(&arch, 8.0_f32, 4.0_f32, false), (&curve, 0.0, 5.0, true)]
    {
        validate_level(level)?;
        let mesh = build_level_geometry(level);
        let faces = mesh.triangles_for(SurfaceKind::Wall);
        let caps = faces.as_chunks::<3>().0.iter().filter(|triangle| {
            triangle
                .iter()
                .all(|v| (v.pos[1] - height).abs() < 1.0e-5 && (!north || v.pos[2] < -6.8))
        });
        let mut covered = 0.0_f32;
        for triangle in caps {
            let up = geometric_normal(triangle.map(|v| v.pos)).y;
            assert!(
                up > 0.0 && triangle.iter().all(|v| v.pos[0] >= seam - 1.0e-5),
                "only the uncovered side survives"
            );
            covered = 0.5_f32.mul_add(up, covered);
        }
        let expected = if north {
            0.8 * 30.0_f32.to_radians().cos()
        } else {
            0.8
        };
        assert!(
            (covered - expected).abs() < 1.0e-5,
            "cap area above {seam}, got {covered}, expected {expected}"
        );
    }
    Ok(())
}

#[test]
fn clipping_a_graded_cap_keeps_the_original_chord_diagonal() -> Result<(), String> {
    use crate::engine::level::{CeilingProfileDef, WallAxis};
    let mut level = curved_room()?;
    let room = level.rooms.first_mut().ok_or("room")?;
    room.width = 40.0;
    room.height = 3.0;
    room.ceiling = CeilingProfileDef::Gable {
        ridge: WallAxis::Z,
        ridge_rise: 10.0,
    };
    let arc = level.arc_walls.first_mut().ok_or("arc")?;
    arc.height = None;
    arc.thickness = 4.0;
    // The line between inner start and outer end passes through
    // x=0 at this z. The inner edge rises four metres over six.
    let sample = glam::vec2(0.1, -7.5 * 30_f32.to_radians().cos());
    let expected = 7.5 + 4.0 * 0.1 / 6.0;
    for clipped in [false, true] {
        if clipped {
            level.walls.push(
                serde_json::from_str(r#"{"x":-6,"z":-9,"width":6,"depth":4,"height":20,"trim":{"placement":"none"}}"#)
                    .map_err(|e| e.to_string())?,
            );
        }
        validate_level(&level)?;
        let mesh = build_level_geometry(&level);
        let hits: Vec<_> = mesh
            .triangles_for(SurfaceKind::Wall)
            .as_chunks::<3>()
            .0
            .iter()
            .filter_map(|tri| {
                let [a, b, c] = tri.map(|v| glam::Vec3::from_array(v.pos));
                let plan = |p: glam::Vec3| glam::vec2(p.x, p.z);
                let ab = plan(b - a);
                let ac = plan(c - a);
                let area = ab.perp_dot(ac);
                if area >= -1e-7 {
                    return None;
                }
                let delta = sample - plan(a);
                let along = delta.perp_dot(ac) / area;
                let across = ab.perp_dot(delta) / area;
                (along >= 0.0 && across >= 0.0 && along + across <= 1.0)
                    .then_some((c.y - a.y).mul_add(across, (b.y - a.y).mul_add(along, a.y)))
            })
            .collect();
        assert!(
            matches!(hits.as_slice(),[y] if (*y-expected).abs()<1e-4),
            "clipped={clipped}, {hits:?} expected {expected}"
        );
    }
    Ok(())
}

#[test]
fn the_collision_record_never_rounds_an_extreme_chord_inwards() -> Result<(), String> {
    let mut level = curved_room()?;
    let arc = level.arc_walls.first_mut().ok_or("arc")?;
    arc.x = -8188.0;
    arc.radius = 8192.0;
    arc.thickness = 0.25;
    arc.start_degrees = 90.0;
    arc.sweep_degrees = 270.0;
    validate_level(&level)?;
    let bounds = read_collision(&write_collision(&CompiledCollision::from_level(&level))?)?;
    let max = bounds
        .walls
        .iter()
        .map(|b| b.max_x)
        .fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max >= 4.125,
        "east endpoint falls outside the contact box at {max}"
    );
    Ok(())
}

#[test]
fn a_door_beside_an_oblique_chord_keeps_its_real_clearance() -> Result<(), String> {
    let mut level = curved_room()?;
    let arc = level.arc_walls.first_mut().ok_or("arc")?;
    arc.z = 10.0;
    arc.start_degrees = 15.0;
    level.doors.push(
        serde_json::from_str(r#"{"id":"door","x":3.6,"z":5,"width":0.8,"height":2}"#)
            .map_err(|e| e.to_string())?,
    );
    validate_level(&level)?;
    let collision = read_collision(&write_collision(&CompiledCollision::from_level(&level))?)?;
    assert!(
        collision
            .walls
            .iter()
            .all(|b| b.min_x >= 4.4 || b.max_x <= 3.6 || b.max_z <= 4.95 || b.min_z >= 5.05)
    );
    // A real intersection at x=4, in the middle of the thick chord.
    level.doors.first_mut().ok_or("door")?.z = 4.2;
    assert!(validate_level(&level).is_err_and(|e| e.contains("leaf starts inside")));
    Ok(())
}

#[test]
fn arc_collision_refinement_stays_within_the_existing_per_arc_limit() -> Result<(), String> {
    use crate::engine::level::{LevelSurfaces, ROUND_SEGMENTS_MAX, ROUND_SEGMENTS_MIN};
    let mut level = curved_room()?;
    for n in ROUND_SEGMENTS_MIN..=ROUND_SEGMENTS_MAX {
        let arc = level.arc_walls.first_mut().ok_or("arc")?;
        arc.segments = Some(n);
        arc.sweep_degrees = 360.0;
        let walls = level
            .arc_walls
            .first()
            .ok_or("arc")?
            .collision_boxes(&LevelSurfaces::new(&level));
        let lower = usize::try_from(n)
            .map_err(|e| e.to_string())?
            .saturating_mul(ARC_COLLISION_STEPS);
        let upper = usize::try_from(ROUND_SEGMENTS_MAX)
            .map_err(|e| e.to_string())?
            .saturating_mul(ARC_COLLISION_STEPS);
        assert!(
            (lower..=upper).contains(&walls.len()),
            "{} boxes for {n} segments",
            walls.len()
        );
        if n >= 90 {
            assert_eq!(walls.len(), lower);
        }
    }
    Ok(())
}
