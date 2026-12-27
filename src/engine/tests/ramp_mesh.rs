//! Two essential mesh regressions cover the descending-ramp deck lid and the
//! false pool-landing skirt, while checking the positive-ramp case remains
//! continuous and loader-valid partial support. Tiny source scenes build only CPU triangles with default
//! materials/lighting; no files, assets, solve, full map bake or GPU are used.

use glam::Vec3;

use super::build_level_geometry_mesh;
use crate::engine::level::{FloorRect, LevelDef, WalkableFloor};
use crate::engine::lighting::FixturePlacement;
use crate::engine::loader::PropCatalog;
use crate::engine::materials::MaterialTable;

#[test]
fn ramp_replaces_carrier_and_meets_region_without_a_landing_lip() -> Result<(), String> {
    for rise in [-1.0_f32, 1.0_f32] {
        let level: LevelDef = serde_json::from_value(serde_json::json!({
            "schema":"places-level", "format_version":1_u32, "id":"ramp_mesh", "name":"Ramp mesh",
            "spawn":{"x":0.5_f32,"z":0.5_f32},
            "rooms":[{"width":4.0_f32,"depth":4.0_f32,"height":4.0_f32,"floor_y":3.0_f32,"ceiling":{"kind":"open"}}],
            "ramps":[{"x":1.0_f32,"z":1.0_f32,"width":1.0_f32,"depth":2.0_f32,"rise":rise}],
            "floor_regions":[{"x":1.0_f32,"z":3.0_f32,"width":1.0_f32,"depth":1.0_f32,"offset_y":rise}]
        })).map_err(|error| error.to_string())?;
        crate::engine::loader::validate_level(&level)?;
        let triangles = triangles_for(&level);
        let floor = WalkableFloor::from_level(&level);
        for z in [1.5_f32, 2.5_f32, 3.5_f32] {
            let heights: Vec<_> = triangles
                .iter()
                .filter(|triangle| upward(**triangle))
                .filter_map(|triangle| height_at(*triangle, 1.5_f32, z))
                .collect();
            let expected = floor
                .height_below(1.5_f32, z, 10.0_f32)
                .ok_or("Missing walking surface")?;
            assert!(
                !heights.is_empty()
                    && heights
                        .iter()
                        .all(|height| (*height - expected).abs() < 0.0001_f32),
                "each visible horizontal/slope hit must match the walking surface; no carrier deck may remain above or below the ramp"
            );
        }
        assert!(
            !triangles.iter().any(|triangle| {
                triangle
                    .iter()
                    .all(|point| (point.z - 3.0_f32).abs() < 0.0001_f32)
                    && triangle
                        .iter()
                        .any(|point| point.y < 3.0_f32 + rise.abs() - 0.01_f32)
                    && triangle
                        .iter()
                        .any(|point| point.y > 3.0_f32 + rise.min(0.0_f32) + 0.01_f32)
            }),
            "a flush ramp/region landing cannot retain a vertical carrier skirt"
        );
        assert!(
            !level.collision_aabbs().iter().any(|wall| {
                wall.min_x < 1.5_f32
                    && wall.max_x > 1.5_f32
                    && wall.min_z <= 3.0_f32
                    && wall.max_z >= 3.0_f32
                    && wall.max_y > 3.0_f32 + rise + 0.01_f32
            }),
            "ramp grid cuts must not add a blocking rim across its flush landing"
        );
        for (x, expected_normal) in [(1.0_f32, -rise.signum()), (2.0_f32, rise.signum())] {
            assert!(
                triangles.iter().any(|triangle| {
                    triangle
                        .iter()
                        .all(|point| (point.x - x).abs() < 0.0001_f32)
                        && triangle
                            .iter()
                            .all(|point| (1.0_f32..=3.0_f32).contains(&point.z))
                        && triangle
                            .iter()
                            .any(|point| (point.y - 3.0_f32).abs() > 0.01_f32)
                        && normal_x(*triangle) * expected_normal > 0.0001_f32
                }),
                "ramp side closure must face the lower walking surface for raised and recessed slopes"
            );
        }
        let visibility = crate::engine::render::test_surface_scene(&level)?;
        // At z=2 the walking surface is y=3+rise/2. The floor was removed at
        // y=3, while the raised ramp still has a real structural underside.
        let above = [1.5_f32, 3.1_f32, 2.0_f32];
        let below = [1.5_f32, 2.9_f32, 2.0_f32];
        assert!(
            !visibility.occluded(above, below) && !visibility.occluded(below, above),
            "no carrier can remain at the room floor datum"
        );
        let slope_y = rise.mul_add(0.5_f32, 3.0_f32);
        let start = [1.5, 4.0, 2.0];
        assert!(
            !visibility.occluded(start, [1.5, slope_y + 0.1, 2.0])
                && visibility.occluded(start, [1.5, slope_y - 0.1, 2.0]),
            "source visibility must stop at the walking surface"
        );
    }
    Ok(())
}

// A loader-valid partial overlap must retain its rendered slope after carrier
// subtraction. One room, one ramp and one ray add negligible CPU-only cost.
#[test]
fn partial_ramp_keeps_its_surface_when_its_centre_is_outside_the_room() -> Result<(), String> {
    let level: LevelDef = serde_json::from_value(serde_json::json!({
        "schema":"places-level", "format_version":1_u32,"id":"partial","name":"Partial",
        "spawn":{"x":0.5_f32,"z":0.5_f32},"rooms":[{"width":2.0_f32,"depth":2.0_f32,"height":3.0_f32,"ceiling":{"kind":"open"}}],
        "ramps":[{"x":1.5_f32,"z":0.5_f32,"width":2.0_f32,"depth":1.0_f32,"rise":-1.0_f32}]
    })).map_err(|error|error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let hits: Vec<_> = triangles_for(&level)
        .iter()
        .filter(|triangle| upward(**triangle))
        .filter_map(|triangle| height_at(*triangle, 1.75_f32, 1.0_f32))
        .collect();
    assert!(
        !hits.is_empty()
            && hits
                .iter()
                .all(|height| (*height + 0.125_f32).abs() < 0.0001_f32),
        "a supported part of a valid partial ramp must render at the physical slope, without losing its carrier and slope together"
    );
    Ok(())
}

// One four-metre raised deck protects the visible underside and
// collision backing contract that caused Annex's paper-thin exposed edges.
// CPU mesh construction only; no asset decoding, GPU or lighting solve.
#[test]
fn raised_deck_has_closed_backing_matching_collision() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level", "format_version":1, "id":"backing", "name":"Backing",
        "spawn":{"x":1,"z":1},
        "rooms":[{"width":4,"depth":4,"height":3,"floor_y":3,"ceiling":{"kind":"open"}}]
    }"#,
    )
    .map_err(|error| error.to_string())?;
    let mesh = triangles_for(&level);
    let underside = 3.0_f32 - crate::engine::level::MIN_STRUCTURE_M;
    assert!(
        mesh.iter().any(|triangle| {
            !upward(*triangle)
                && triangle
                    .iter()
                    .all(|p| (p.y - underside).abs() < 0.0001_f32)
                && height_at(*triangle, 1.0_f32, 1.0_f32).is_some()
        }),
        "a raised deck must have a real downward-facing underside"
    );
    assert!(
        mesh.iter().any(|triangle| {
            triangle.iter().all(|p| p.x.abs() < 0.0001_f32)
                && triangle
                    .iter()
                    .any(|p| (p.y - underside).abs() < 0.0001_f32)
                && triangle.iter().any(|p| (p.y - 3.0_f32).abs() < 0.0001_f32)
        }),
        "the exposed structural edge must connect top to underside"
    );
    let patches = WalkableFloor::from_level(&level).structural_patches();
    assert!(
        !patches.is_empty()
            && patches
                .iter()
                .all(|p| (p.backing - underside).abs() < 0.0001_f32),
        "visible structure and the rigid collision prism must share the same bottom"
    );
    Ok(())
}

// One CPU-only mesh covers an exact T-join, a lower storey, and slabs that
// overlap only over part of their thickness. No assets, GPU or bake.
#[test]
fn flat_slab_caps_only_exposed_bands_at_mixed_height_t_junction() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"slab_join","name":"Slab join",
        "spawn":{"x":3,"z":1.5},
        "rooms":[
            {"width":2,"depth":4,"floor_y":3,"ceiling":{"kind":"open"}},
            {"x":2,"width":2,"depth":1,"floor_y":3,"ceiling":{"kind":"open"}},
            {"x":2,"z":1,"width":2,"depth":1,"ceiling":{"kind":"open"}},
            {"x":2,"z":2,"width":2,"depth":1,"floor_y":2.925,"ceiling":{"kind":"open"}}
        ]
        }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;

    let thickness = crate::engine::level::MIN_STRUCTURE_M;
    let bands = [
        (1.0_f32, 2.0_f32, 3.0_f32 - thickness, 3.0_f32, 1.0_f32),
        (1.0, 2.0, -thickness, 0.0, -1.0),
        (2.0, 3.0, 2.925, 3.0, 1.0),
        (2.0, 3.0, 2.925 - thickness, 3.0 - thickness, -1.0),
        (3.0, 4.0, 3.0 - thickness, 3.0, 1.0),
    ];
    check_slab_caps(&level, &bands)
}

#[test]
fn flat_slab_caps_do_not_repeat_same_side_overlap() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"slab_overlap","name":"Slab overlap",
        "spawn":{"x":3,"z":1.5},
        "rooms":[
            {"width":2,"depth":3,"floor_y":3,"ceiling":{"kind":"open"}},
            {"z":1,"width":2,"depth":1,"floor_y":2.925,"ceiling":{"kind":"open"}},
            {"x":2,"width":2,"depth":3,"ceiling":{"kind":"open"}}
        ]
        }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let thickness = crate::engine::level::MIN_STRUCTURE_M;
    check_slab_caps(
        &level,
        &[
            (0.0, 3.0, 3.0 - thickness, 3.0, 1.0),
            (1.0, 2.0, 2.925 - thickness, 3.0 - thickness, 1.0),
            (0.0, 3.0, -thickness, 0.0, -1.0),
        ],
    )
}

#[test]
fn flat_slab_caps_keep_millimetre_reveals() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"slab_reveal","name":"Slab reveal",
        "spawn":{"x":3,"z":0.5},
        "rooms":[
            {"width":2,"depth":1,"floor_y":3,"ceiling":{"kind":"open"}},
            {"x":2,"width":2,"depth":1,"floor_y":2.9985,"ceiling":{"kind":"open"}}
        ]
        }"#,
    )
    .map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let thickness = crate::engine::level::MIN_STRUCTURE_M;
    check_slab_caps(
        &level,
        &[
            (0.0, 1.0, 2.9985, 3.0, 1.0),
            (0.0, 1.0, 2.9985 - thickness, 3.0 - thickness, -1.0),
        ],
    )
}

fn check_slab_caps(level: &LevelDef, bands: &[(f32, f32, f32, f32, f32)]) -> Result<(), String> {
    let eps = 0.000_005_f32;
    let mut areas = vec![0.0_f32; bands.len()];
    for triangle in triangles_for(level)
        .into_iter()
        .filter(|triangle| triangle.iter().all(|point| (point.x - 2.0).abs() < eps))
    {
        let signed_twice_area = normal_x(triangle);
        let index = bands
            .iter()
            .position(|&(near, far, low, high, sign)| {
                signed_twice_area * sign > 0.0
                    && triangle.iter().all(|p| {
                        (near - eps..=far + eps).contains(&p.z)
                            && (low - eps..=high + eps).contains(&p.y)
                    })
            })
            .ok_or_else(|| format!("Unexpected, inward or internal cap: {triangle:?}"))?;
        if let Some(area) = areas.get_mut(index) {
            *area = signed_twice_area.abs().mul_add(0.5, *area);
        }
    }
    for (i, (area, &(near, far, low, high, _))) in areas.into_iter().zip(bands).enumerate() {
        assert!(
            (far - near).mul_add(-(high - low), area).abs() < eps,
            "Cap band {i} must be covered exactly once, found area {area}"
        );
    }
    Ok(())
}

fn triangles_for(level: &LevelDef) -> Vec<[Vec3; 3]> {
    let mesh = build_level_geometry_mesh(
        level,
        &PropCatalog::builtin(),
        &[],
        &FixturePlacement::new(level),
        &MaterialTable::default(),
    );
    mesh.ranges
        .iter()
        .flat_map(|range| {
            range
                .indices
                .as_chunks::<3>()
                .0
                .iter()
                .filter_map(|[first, second, third]| {
                    Some([
                        Vec3::from_array(range.vertices.get(usize::from(*first))?.pos),
                        Vec3::from_array(range.vertices.get(usize::from(*second))?.pos),
                        Vec3::from_array(range.vertices.get(usize::from(*third))?.pos),
                    ])
                })
        })
        .collect()
}

fn normal_x([first, second, third]: [Vec3; 3]) -> f32 {
    (second.y - first.y).mul_add(
        third.z - first.z,
        -((second.z - first.z) * (third.y - first.y)),
    )
}

fn height_at([first, second, third]: [Vec3; 3], x: f32, z: f32) -> Option<f32> {
    let area = (third.x - second.x).mul_add(
        first.z - third.z,
        (second.z - third.z) * (first.x - third.x),
    );
    if area.abs() < 0.0001_f32 {
        return None;
    }
    let first_weight =
        (third.x - second.x).mul_add(z - third.z, (second.z - third.z) * (x - third.x)) / area;
    let second_weight =
        (first.x - third.x).mul_add(z - third.z, (third.z - first.z) * (x - third.x)) / area;
    let third_weight = 1.0_f32 - first_weight - second_weight;
    [first_weight, second_weight, third_weight]
        .iter()
        .all(|weight| *weight >= -0.0001_f32)
        .then_some(third_weight.mul_add(
            third.y,
            second_weight.mul_add(second.y, first_weight * first.y),
        ))
}

fn upward(triangle: [Vec3; 3]) -> bool {
    let [a, b, c] = triangle;
    Vec3::new(b.x - a.x, b.y - a.y, b.z - a.z)
        .cross(Vec3::new(c.x - a.x, c.y - a.y, c.z - a.z))
        .y
        > 0.0
}

fn level_with_step() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"steps","name":"Steps",
        "spawn":{"x":0.5,"z":0.5},
        "rooms":[{"width":4,"depth":4,"height":4}],
        "floor_regions":[{"x":1,"z":1,"width":0.0005,"depth":2,"offset_y":1}]
    }"#,
    )
    .map_err(|e| e.to_string())
}

#[test]
fn real_height_edges_outlive_nearby_grid_lines_and_short_rim_probes() -> Result<(), String> {
    for (origin, start, width) in [
        (0.0_f32, 1.0_f32, 0.0005_f32),
        (0.0, 1.0, 0.001),
        (0.0, 1.0, 0.0011),
        (0.0, 1.0, 0.005),
        (0.0, 1.0, 0.01),
        (0.0, 1.0, 0.0101),
        (0.0, 2.0005, 1.0),
        (-4.0, 2.0005, 1.0),
        (1024.0, 1.0, 0.0005),
    ] {
        let mut level = level_with_step()?;
        level.rooms.first_mut().ok_or("room")?.x = origin;
        level.spawn.x = origin + 0.5;
        let step = level.floor_regions.first_mut().ok_or("region")?;
        let x = origin + start;
        step.x = x;
        step.width = width;
        crate::engine::loader::validate_level(&level)?;
        let interior = f32::midpoint(x, x + width);
        let floor = WalkableFloor::from_level(&level);
        let triangles = triangles_for(&level);
        for (sample, expected) in [(interior, 1.0_f32), (x - 0.00025, 0.0)] {
            assert_eq!(floor.height_below(sample, 1.37, 2.0), Some(expected));
            let hits: Vec<_> = triangles
                .iter()
                .filter(|tri| upward(**tri))
                // The general barycentric helper allows a small weight
                // tolerance. Do not extend a 3 m triangle into a 0.5 mm strip.
                .filter(|tri| {
                    tri.iter().any(|p| p.x <= sample) && tri.iter().any(|p| p.x >= sample)
                })
                .filter_map(|tri| height_at(*tri, sample, 1.37))
                .collect();
            assert!(
                !hits.is_empty() && hits.iter().all(|y| (*y - expected).abs() < 0.00001),
                "{x} + {width} at {sample} expected {expected}, got {hits:?}"
            );
        }
        let boxes = level.collision_aabbs();
        for edge in [x, x + width] {
            assert!(
                boxes.iter().any(|b| b.min_z <= 1.37
                    && b.max_z >= 1.37
                    && b.min_x <= edge
                    && b.max_x >= edge
                    && b.min_x >= x
                    && b.max_x <= x + width
                    && b.min_y == 0.0
                    && (b.max_y - 1.0).abs() < 1e-6),
                "rim must stay under high side at {edge} for width {width}"
            );
        }
    }
    Ok(())
}

#[test]
fn adjacent_rooms_share_one_recess_return_in_each_direction() -> Result<(), String> {
    for along_x in [true, false] {
        for (start, width, faces) in [(2.0_f32, 4.0_f32, 0_usize), (4.0, 2.0, 1), (2.0, 2.0, 1)] {
            let mut level = level_with_step()?;
            let mut second = level.rooms.first().cloned().ok_or("room")?;
            if along_x {
                second.x = 4.0;
            } else {
                second.z = 4.0;
            }
            level.rooms.push(second);
            let step = level.floor_regions.first_mut().ok_or("region")?;
            step.x = start;
            step.width = width;
            step.offset_y = -1.0;
            if !along_x {
                std::mem::swap(&mut step.x, &mut step.z);
                std::mem::swap(&mut step.width, &mut step.depth);
            }
            for reverse in [false, true] {
                if reverse {
                    level.rooms.reverse();
                }
                crate::engine::loader::validate_level(&level)?;
                let mesh = triangles_for(&level);
                let hits = mesh
                    .iter()
                    .filter(|tri| {
                        let rotated = tri.map(|p| {
                            if along_x {
                                Vec3::new(p.z, p.x, p.y)
                            } else {
                                Vec3::new(p.x, p.z, p.y)
                            }
                        });
                        rotated.iter().all(|v| (v.y - 4.0).abs() < 0.00001)
                            && height_at(rotated, 1.34, -0.46).is_some()
                    })
                    .count();
                assert_eq!(
                    hits, faces,
                    "seam for interval {start}, {width} X={along_x}"
                );
                let scene = crate::engine::render::test_surface_scene(&level)?;
                let p = |t| {
                    if along_x {
                        [t, -0.46, 1.34]
                    } else {
                        [1.34, -0.46, t]
                    }
                };
                assert_eq!(scene.occluded(p(3.8), p(4.2)), faces != 0);
                let (_, barriers) = WalkableFloor::from_level(&level).physical_geometry();
                let contacts = barriers
                    .iter()
                    .filter(|quad| {
                        let [a, b, _, d] =
                            quad.map(|v| if along_x { v } else { Vec3::new(v.z, v.y, v.x) });
                        (a.x - 4.0).abs() < 1.0e-5
                            && a.x.to_bits() == b.x.to_bits()
                            && a.z < 1.34
                            && b.z > 1.34
                            && a.y > -0.46
                            && d.y < -0.46
                    })
                    .count();
                assert_eq!(
                    contacts, faces,
                    "item contact at {start} width {width} X={along_x}"
                );
            }
        }
    }
    Ok(())
}

#[test]
fn stacked_region_rims_follow_each_storey_through_collision_decode() -> Result<(), String> {
    use crate::engine::package::collision::{CompiledCollision, read_collision, write_collision};
    let mut level = level_with_step()?;
    let lower = level.rooms.first_mut().ok_or("room")?;
    lower.width = 8.0;
    lower.depth = 8.0;
    lower.height = 3.0;
    let mut upper = lower.clone();
    upper.floor_y = 4.0;
    level.rooms.push(upper);
    let region = level.floor_regions.first_mut().ok_or("step")?;
    region.x = 2.0;
    region.z = 2.0;
    region.width = 2.0;
    for offset in [1.0_f32, -1.0] {
        level.floor_regions.first_mut().ok_or("step")?.offset_y = offset;
        for reverse in [false, true] {
            if reverse {
                level.rooms.reverse();
            }
            crate::engine::loader::validate_level(&level)?;
            let collision =
                read_collision(&write_collision(&CompiledCollision::from_level(&level))?)?;
            assert_eq!(collision.walls.len(), 64);
            for floor in [0.0_f32, 4.0] {
                let top = floor + offset;
                assert_eq!(
                    collision.floor.height_below(3.0, 3.0, floor + 1.5),
                    Some(top)
                );
                assert_eq!(
                    collision
                        .walls
                        .iter()
                        .filter(|b| (b.min_y - floor.min(top)).abs() < 1e-6
                            && (b.max_y - floor.max(top)).abs() < 1e-6)
                        .count(),
                    32,
                    "rims at {floor}"
                );
            }
        }
    }
    Ok(())
}

fn partial_stair() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
        "schema":"places-level", "format_version":1, "id":"flight","name":"Flight",
        "spawn":{"x":0.5,"z":0.5},
        "rooms":[{"width":4,"depth":4,"height":4,"ceiling":{"kind":"open"}}],
        "stairs":[{"x":3,"z":1,"width":4,"depth":1,"steps":4,"rise":0.8}]
    }"#,
    )
    .map_err(|e| e.to_string())
}

#[test]
fn partial_stair_uses_positive_support_with_an_off_room_centre() -> Result<(), String> {
    for (across_z, reverse, base) in [
        (false, false, 0.0_f32),
        (false, true, 2.0),
        (true, false, 2.0),
        (true, true, 0.0),
    ] {
        let mut level = partial_stair()?;
        level.rooms.first_mut().ok_or("carrier")?.floor_y = base;
        let stair = level.stairs.first_mut().ok_or("stairs")?;
        stair.reverse = reverse;
        let point = |along| {
            if across_z {
                (1.32_f32, along)
            } else {
                (along, 1.32_f32)
            }
        };
        if across_z {
            std::mem::swap(&mut stair.x, &mut stair.z);
            std::mem::swap(&mut stair.width, &mut stair.depth);
        }
        crate::engine::loader::validate_level(&level)?;
        let floor = WalkableFloor::from_level(&level);
        let (x, z) = point(3.5);
        let tread = base + if reverse { 0.8 } else { 0.2 };
        let pitch = base + if reverse { 0.8 } else { 0.3 };
        assert!(
            (floor.height_at(x, z).ok_or("missing tread")? - tread).abs() < 1e-5
                && (floor.walk_height_at(x, z).ok_or("missing pitch")? - pitch).abs() < 1e-5,
            "the supported metre retains the original run and direction"
        );
        let (air_x, air_z) = point(5.0);
        assert_eq!(
            floor.height_at(air_x, air_z),
            None,
            "a flight cannot create a room"
        );
        assert!(
            triangles_for(&level)
                .into_iter()
                .any(|t| upward(t) && height_at(t, x, z).is_some_and(|y| (y - tread).abs() < 1e-5)),
            "expected a visible tread at ({x}, {tread}, {z})"
        );
    }
    Ok(())
}

#[test]
fn stair_support_distinguishes_slivers_from_touching_rooms() -> Result<(), String> {
    let mut level = partial_stair()?;
    for x in [3.999_95_f32, 3.999_8] {
        level.stairs.first_mut().ok_or("flight")?.x = x;
        crate::engine::loader::validate_level(&level)?;
        let floor = WalkableFloor::from_level(&level);
        let at = f32::midpoint(x, 4.0);
        assert_eq!(
            floor.height_at(at, 1.5),
            Some(0.2),
            "a positive supported sliver keeps its tread at {at}"
        );
    }
    level.stairs.first_mut().ok_or("flight")?.x = 4.0;
    assert!(
        crate::engine::loader::validate_level(&level).is_err(),
        "touching alone cannot support a flight"
    );
    let mut next = level.rooms.first().ok_or("carrier")?.clone();
    next.x = 4.0;
    next.width = 1.0;
    level.rooms.push(next);
    crate::engine::loader::validate_level(&level)?;
    let floor = WalkableFloor::from_level(&level);
    assert_eq!(
        floor.height_at(4.5, 1.5),
        Some(0.2),
        "the second room supports only the first metre"
    );
    assert_eq!(
        floor.walk_height_at(5.5, 1.5),
        None,
        "the far treads have no support"
    );
    Ok(())
}

fn paired_flights(steps: bool) -> Result<LevelDef, String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level", "format_version":1, "id":"overlap","name":"Overlap",
        "spawn":{"x":0.5,"z":0.5},
        "rooms":[{"width":8,"depth":6,"height":4,"ceiling":{"kind":"open"}}],
        "ramps":[{"x":1,"z":1,"width":4,"depth":2,"rise":1},
                 {"x":1,"z":1,"width":4,"depth":2,"rise":0.5}],
        "stairs":[{"x":1,"z":1,"width":4,"depth":2,"steps":5,"rise":1},
                  {"x":1,"z":1,"width":4,"depth":2,"steps":5,"rise":0.5}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    if steps {
        level.ramps.clear();
    } else {
        level.stairs.clear();
    }
    Ok(level)
}

fn assert_top(level: &LevelDef, x: f32, z: f32, expected: f32) {
    let heights: Vec<_> = triangles_for(level)
        .iter()
        .filter(|t| upward(**t))
        .filter_map(|t| height_at(*t, x, z))
        .filter(|y| *y > 1e-5)
        .collect();
    assert!(
        !heights.is_empty() && heights.iter().all(|y| (*y - expected).abs() < 1e-5),
        "wanted {expected} at {x}, {z}, found {heights:?}"
    );
}

#[test]
fn coincident_flights_offer_only_the_last_owner_to_the_whole_hull() -> Result<(), String> {
    use crate::engine::package::collision::{CompiledCollision, read_collision, write_collision};
    for steps in [false, true] {
        let level = paired_flights(steps)?;
        crate::engine::loader::validate_level(&level)?;
        let fresh = CompiledCollision::from_level(&level);
        let read = read_collision(&write_collision(&fresh)?)?;
        let (tread, pitch, highest, walking) = if steps {
            (0.3_f32, 0.35_f32, 0.3_f32, 0.3625_f32)
        } else {
            (0.25, 0.25, 0.2625, 0.2625)
        };
        for floor in [&fresh.floor, &read.floor] {
            let centre = glam::vec2(3.0, 1.63);
            assert!(
                (floor.height_at(3.0, 1.63).ok_or("point")? - tread).abs() < 1e-5,
                "later point surface"
            );
            let mut nav = Vec::new();
            floor.for_each_walk_surface(3.0, 1.63, |height| nav.push(height));
            assert!(
                matches!(nav.as_slice(),[y] if (*y-pitch).abs()<1e-5),
                "one walkable pitch {nav:?}"
            );
            let (patches, _) = floor.physical_geometry();
            let hits: Vec<_> = patches
                .iter()
                .filter_map(|p| {
                    let [a, b, c, d] = p.corners;
                    height_at([a, b, c], 3.0, 1.63).or_else(|| height_at([a, c, d], 3.0, 1.63))
                })
                .collect();
            assert!(
                matches!(hits.as_slice(), [y] if (*y-tread).abs()<1e-5),
                "single rigid surface {hits:?}"
            );
            let y = floor.hull_support(centre, 0.1, 2.0).ok_or("hull")?.0;
            assert!(
                (y - highest).abs() < 1e-5,
                "airborne hull should meet {highest}, got {y}"
            );
            let y_walk = floor
                .walking_hull_support(centre, 0.1, 2.0)
                .ok_or("walk")?
                .0;
            assert!(
                (y_walk - walking).abs() < 1e-5,
                "grounded hull should meet {walking}, got {y_walk}"
            );
            let disc = floor.height_below_disc(centre, 0.1, 2.0).ok_or("disc")?;
            assert!(
                (disc - tread).abs() < 1e-5,
                "disc should meet {tread}, got {disc}"
            );
            let mut hidden = false;
            floor.for_each_terrain_barrier(
                FloorRect::new((0.0, 8.0, 0.0, 8.0)),
                0.6,
                1.0,
                0.0,
                |_, _| hidden = true,
            );
            assert!(!hidden, "no hidden high perimeter or airborne contour");
        }
    }
    Ok(())
}

#[test]
fn only_winning_flight_tops_and_edges_remain_in_partial_overlaps() -> Result<(), String> {
    for steps in [false, true] {
        let mut level = paired_flights(steps)?;
        crate::engine::loader::validate_level(&level)?;
        assert_top(&level, 3.0, 1.63, if steps { 0.3 } else { 0.25 });
        if steps {
            let high = level.stairs.first_mut().ok_or("high")?;
            high.reverse = true;
            level.stairs.last_mut().ok_or("partial")?.x = 2.0;
        } else {
            let high = level.ramps.first_mut().ok_or("high")?;
            high.rise = -1.0;
            high.offset_y = 1.0;
            level.ramps.last_mut().ok_or("partial")?.x = 2.0;
        }
        for tall_last in [false, true] {
            if tall_last {
                level.ramps.reverse();
                level.stairs.reverse();
            }
            crate::engine::loader::validate_level(&level)?;
            assert_top(&level, 1.5, 1.63, if steps { 1.0 } else { 0.875 });
            let expected = match (steps, tall_last) {
                (true, false) => 0.2_f32,
                (false, false) => 0.125,
                (true, true) => 0.6,
                (false, true) => 0.5,
            };
            assert_top(&level, 3.0, 1.63, expected);
            let floor = WalkableFloor::from_level(&level);
            assert!(
                (floor.height_at(3.0, 1.63).ok_or("point")? - expected).abs() < 1e-5,
                "point owner"
            );
            let mut cut = false;
            floor.for_each_terrain_barrier(
                FloorRect::new((0.0, 8.0, 0.0, 8.0)),
                0.55,
                1.0,
                0.0,
                |b, n| {
                    cut |= n == glam::Vec2::X
                        && (b.min_x - 2.0).abs() < 1e-6
                        && (b.max_x - 2.0).abs() < 1e-6
                        && b.min_z < 1.63
                        && b.max_z > 1.63;
                },
            );
            assert_eq!(
                cut, !tall_last,
                "a new exposed cut through the earlier flight blocks from its low side"
            );
        }
    }
    Ok(())
}

#[test]
fn recessed_and_flush_treads_replace_only_their_carrier() -> Result<(), String> {
    for reverse in [false, true] {
        let mut level = partial_stair()?;
        let stair = level.stairs.first_mut().ok_or("flight")?;
        stair.x = 1.0;
        stair.width = 2.0;
        stair.rise = 0.4;
        stair.steps = 2;
        stair.offset_y = -0.4;
        stair.reverse = reverse;
        crate::engine::loader::validate_level(&level)?;
        let mesh = triangles_for(&level);
        let scene = crate::engine::render::test_surface_scene(&level)?;
        let floor = WalkableFloor::from_level(&level);
        for (along, y) in [(1.5_f32, -0.2_f32), (2.5, 0.0), (0.96, 0.0)] {
            let x = if reverse { 4.0 - along } else { along };
            let z = 1.34;
            let hits: Vec<_> = mesh
                .iter()
                .filter(|t| upward(**t))
                .filter_map(|t| height_at(*t, x, z))
                .collect();
            assert!(
                matches!(hits.as_slice(),[top] if (*top-y).abs()<1e-5),
                "one exposed top at {x}, expected {y}, got {hits:?}"
            );
            assert!(
                mesh.iter().any(|t| !upward(*t)
                    && height_at(*t, x, z)
                        .is_some_and(|low| (low - y + crate::engine::level::MIN_STRUCTURE_M)
                            .abs()
                            < 1e-5)),
                "the supporting slab keeps its underside"
            );
            assert!(
                (floor.height_at(x, z).ok_or("missing step")? - y).abs() < 1e-5,
                "step {x}"
            );
            assert_eq!(
                scene.occluded([x, 0.1, z], [x, -0.1, z]),
                y == 0.0,
                "ray to tread {x}"
            );
        }
        let foot = if reverse { 3.0 } else { 1.0 };
        assert!(
            scene.occluded([foot - 0.05, -0.06, 1.34], [foot + 0.05, -0.06, 1.34]),
            "the first recessed tread has an inward return"
        );
    }
    Ok(())
}

#[test]
fn flight_ends_only_close_the_non_flush_part_of_a_landing() -> Result<(), String> {
    for steps in [true, false] {
        for reverse in [false, true] {
            for along_z in [false, true] {
                let mut level = paired_flights(steps)?;
                let mut landing = level_with_step()?.floor_regions.pop().ok_or("landing")?;
                landing.x = if reverse { 0.0 } else { 5.0 };
                landing.width = 1.0;
                landing.depth = 1.5;
                let turn = |x: &mut f32, z: &mut f32, w: &mut f32, d: &mut f32| {
                    if along_z {
                        std::mem::swap(x, z);
                        std::mem::swap(w, d);
                    }
                };
                turn(
                    &mut landing.x,
                    &mut landing.z,
                    &mut landing.width,
                    &mut landing.depth,
                );
                level.floor_regions.push(landing);
                level.ramps.truncate(1);
                level.stairs.truncate(1);
                for r in &mut level.ramps {
                    if reverse {
                        r.offset_y = 1.0;
                        r.rise = -1.0;
                    }
                    turn(&mut r.x, &mut r.z, &mut r.width, &mut r.depth);
                }
                for s in &mut level.stairs {
                    s.reverse = reverse;
                    turn(&mut s.x, &mut s.z, &mut s.width, &mut s.depth);
                }
                level.spawn.x = 0.5;
                level.spawn.z = 0.5;
                crate::engine::loader::validate_level(&level)?;
                let scene = crate::engine::render::test_surface_scene(&level)?;
                let edge = if reverse { 1.0_f32 } else { 5.0 };
                for (across, closed) in [
                    (1.46_f32, false),
                    (2.498, false),
                    (2.502, true),
                    (2.75, true),
                ] {
                    let p = |at| {
                        if along_z {
                            [across, 0.63, at]
                        } else {
                            [at, 0.63, across]
                        }
                    };
                    assert_eq!(
                        scene.occluded(p(edge - 0.03), p(edge + 0.03)),
                        closed,
                        "steps {steps}, reversed {reverse}, Z {along_z}, across {across}"
                    );
                }
            }
        }
    }
    Ok(())
}

#[test]
fn stair_sides_follow_changing_neighbours_inside_the_flight() -> Result<(), String> {
    let mut level = paired_flights(true)?;
    level.stairs.truncate(1);
    for start in [1.0_f32, 4.0] {
        let mut strip = level_with_step()?.floor_regions.pop().ok_or("strip")?;
        strip.x = start;
        strip.z = 3.0;
        strip.width = 1.0;
        level.floor_regions.push(strip);
    }
    crate::engine::loader::validate_level(&level)?;
    let scene = crate::engine::render::test_surface_scene(&level)?;
    for (along, y, blocked) in [
        (3.0_f32, 0.37_f32, true),
        (3.0, 0.75, false),
        (4.5, 0.4, false),
        (1.4, 0.8, true),
        (1.4, 0.1, false),
    ] {
        assert_eq!(
            scene.occluded([along, y, 2.94], [along, y, 3.06]),
            blocked,
            "at {along} height {y}"
        );
    }
    Ok(())
}

#[test]
fn partial_stair_hull_excludes_the_unsupported_next_tread() -> Result<(), String> {
    let mut level = partial_stair()?;
    for want in [0.2_f32, 0.4] {
        let floor = WalkableFloor::from_level(&level);
        let height = floor
            .hull_support(glam::vec2(3.875, 1.5), 0.25, 1.0)
            .ok_or("hull")?
            .0;
        assert!(
            (height - want).abs() < 1e-5,
            "expected {want} from the supported tread, found {height}"
        );
        level.rooms.first_mut().ok_or("room")?.width = 5.0;
    }
    Ok(())
}

#[test]
fn a_stair_sliver_cannot_remove_a_different_storeys_deck() -> Result<(), String> {
    let mut level = partial_stair()?;
    let stair = level.stairs.first_mut().ok_or("stair")?;
    stair.x = 1.0;
    stair.width = 3.00005;
    let mut upper = level.rooms.first().ok_or("lower")?.clone();
    upper.x = 4.0;
    upper.floor_y = 4.0;
    level.rooms.push(upper);
    crate::engine::loader::validate_level(&level)?;
    assert_top(&level, 4.8, 1.3, 4.0);
    assert_eq!(
        WalkableFloor::from_level(&level).height_at(4.8, 1.3),
        Some(4.0)
    );
    Ok(())
}

#[test]
fn exposed_ramp_uses_its_surviving_low_end_for_head_clearance() -> Result<(), String> {
    let mut level = paired_flights(false)?;
    level.rooms.first_mut().ok_or("room")?.floor_y = 4.0;
    level.ramps.first_mut().ok_or("slope")?.rise = -1.0;
    level.ramps.last_mut().ok_or("second")?.x = 3.0;
    for partial in [false, true] {
        if partial {
            level.ramps.truncate(1);
            level.rooms.first_mut().ok_or("room")?.width = 3.0;
        }
        crate::engine::loader::validate_level(&level)?;
        let floor = WalkableFloor::from_level(&level);
        let pos = glam::vec2(2.0, 2.0);
        let y = floor
            .lowest_room_underside_hull(pos, 0.1, 1.1)
            .ok_or("missing underside")?;
        assert!((y - 3.35).abs() < 1e-5, "backing ends at 3.35, found {y}");
        let mut blocked = false;
        floor.for_each_terrain_barrier(
            FloorRect::new((0.0, 8.0, 0.0, 8.0)),
            1.1,
            2.0,
            0.0,
            |b, _| {
                blocked |= b.min_x < 2.1 && b.max_x > 1.9;
            },
        );
        assert!(
            !blocked,
            "a clipped ramp cannot project its original low end below the backing"
        );
    }
    Ok(())
}

#[test]
fn a_rim_between_adjacent_float_coordinates_uses_each_side() -> Result<(), String> {
    let mut level = level_with_step()?;
    let origin = 1024.0_f32;
    let first = 1025.0_f32.next_up();
    let second = first.next_up();
    level.rooms.first_mut().ok_or("room")?.x = origin;
    level.spawn.x = origin + 0.5;
    let step = level.floor_regions.first_mut().ok_or("step")?;
    step.x = first;
    step.width = second - first;
    let mut higher = step.clone();
    higher.x = second;
    higher.width = 1026.0 - second;
    higher.offset_y = 2.0;
    level.floor_regions.push(higher);
    crate::engine::loader::validate_level(&level)?;
    let rims = level.collision_aabbs();
    assert!(
        rims.iter().any(|b| b.min_x.to_bits() == second.to_bits()
            && (b.min_y - 1.0).abs() < 1e-5
            && (b.max_y - 2.0).abs() < 1e-5),
        "shared edge must retain a one to two metre transition"
    );
    Ok(())
}

#[test]
fn nested_flights_only_subdivide_the_exposed_ring() -> Result<(), String> {
    let mut level = paired_flights(false)?;
    let template = level.ramps.pop().ok_or("ramp")?;
    level.ramps = (0..64_u16)
        .map(|index| {
            let inset = f32::from(index) / 128.0;
            let mut ramp = template.clone();
            ramp.x += inset;
            ramp.z += inset;
            ramp.width = 2.0_f32.mul_add(-inset, ramp.width);
            ramp.depth = 2.0_f32.mul_add(-inset, ramp.depth);
            ramp
        })
        .collect();
    crate::engine::loader::validate_level(&level)?;
    let surfaces = crate::engine::level::LevelSurfaces::new(&level);
    let mut pieces = 0_usize;
    let mut area = 0.0;
    for index in 0..level.ramps.len() {
        surfaces.ramp_parts(index, |part| {
            pieces = pieces.saturating_add(1);
            area = (part.area.x1 - part.area.x0).mul_add(part.area.z1 - part.area.z0, area);
        });
    }
    assert_eq!(
        area, 8.0,
        "each part of the footprint has exactly one owner"
    );
    assert!(
        pieces <= level.ramps.len().saturating_mul(8),
        "{pieces} pieces from 63 rings and a centre"
    );
    Ok(())
}

#[test]
fn flight_budget_includes_cut_treads_and_refuses_oversized_inputs() -> Result<(), String> {
    use crate::engine::level::MAX_LEVEL_VERTICES;
    let mut level = paired_flights(true)?;
    let mask = level.stairs.last_mut().ok_or("mask")?;
    mask.z = 1.5;
    mask.depth = 1.0;
    mask.steps = 10;
    mask.reverse = true;
    crate::engine::loader::validate_level(&level)?;
    let estimate = level.estimate_geometry();
    let indices = u64::try_from(triangles_for(&level).len())
        .map_err(|e| e.to_string())?
        .saturating_mul(3);
    assert!(
        indices <= estimate.total_vertices,
        "generated {indices}, estimated {estimate:?}"
    );

    let flight = level.stairs.first_mut().ok_or("flight")?;
    flight.width = 1_000_000.0;
    flight.steps = 2_000_000;
    assert!(
        level.estimate_geometry().total_vertices > MAX_LEVEL_VERTICES,
        "never allocate one item per step for admission"
    );
    let Err(error) = crate::engine::loader::validate_level(&level) else {
        return Err("oversized stair was accepted".into());
    };
    assert!(error.contains("geometry is too complex"), "{error}");
    level.stairs.first_mut().ok_or("flight")?.steps = u32::MAX;
    assert!(
        level.estimate_geometry().total_vertices > MAX_LEVEL_VERTICES,
        "an unchecked draft count cannot wrap"
    );
    Ok(())
}

#[test]
fn room_lists_keep_positive_footprints_in_source_order() -> Result<(), String> {
    use crate::engine::level::LevelSurfaces;

    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level", "format_version":1, "id":"edges", "name":"Edges",
        "spawn":{"x":1.5,"z":3.5},
        "rooms":[{"width":4,"depth":4},{"x":4,"width":4,"depth":4}],
        "floor_regions":[{"x":2,"z":0,"width":2,"depth":1,"offset_y":0.2},
                         {"x":0,"z":0,"width":1,"depth":1,"offset_y":0.3}],
        "ramps":[{"x":2,"z":1,"width":2,"depth":1,"rise":0.2},
                 {"x":0,"z":1,"width":1,"depth":1,"rise":0.3}],
        "stairs":[{"x":2,"z":2,"width":2,"depth":1,"steps":2,"rise":0.2},
                  {"x":0,"z":2,"width":1,"depth":1,"steps":2,"rise":0.3}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    for _ in 0_u8..2 {
        for x in [2.0_f32, 4.0_f32.next_down(), 4.0, 4.0_f32.next_up()] {
            level.floor_regions.first_mut().ok_or("region")?.x = x;
            level.ramps.first_mut().ok_or("ramp")?.x = x;
            level.stairs.first_mut().ok_or("stair")?.x = x;
            let surfaces = LevelSurfaces::new(&level);
            for room in &level.rooms {
                let expected = if room.x > 0.0 {
                    if x > 2.0 { vec![x] } else { vec![] }
                } else if x < 4.0 {
                    vec![x, 0.0]
                } else {
                    vec![0.0]
                };
                for regions in [
                    level.floor_regions_for_room(room),
                    surfaces.regions_for_room(room),
                ] {
                    assert!(
                        regions.iter().map(|r| r.x).eq(expected.iter().copied()),
                        "region order at {x} in {}",
                        room.x
                    );
                }
                for ramps in [level.ramps_for_room(room), surfaces.ramps_for_room(room)] {
                    assert!(
                        ramps.iter().map(|r| r.x).eq(expected.iter().copied()),
                        "ramp order at {x} in {}",
                        room.x
                    );
                }
                for stairs in [level.stairs_for_room(room), surfaces.stairs_for_room(room)] {
                    assert!(
                        stairs.iter().map(|s| s.x).eq(expected.iter().copied()),
                        "stair order at {x} in {}",
                        room.x
                    );
                }
            }
        }
        level.rooms.reverse();
    }
    Ok(())
}

#[test]
fn a_short_sweep_visits_the_touching_flight_and_skips_distant_flights() -> Result<(), String> {
    for steps in [false, true] {
        let mut level = paired_flights(steps)?;
        level.rooms.first_mut().ok_or("room")?.width = 16.0;
        if steps {
            level.stairs.last_mut().ok_or("stair")?.x = 11.0;
        } else {
            level.ramps.last_mut().ok_or("ramp")?.x = 11.0;
        }
        crate::engine::loader::validate_level(&level)?;
        let floor = WalkableFloor::from_level(&level);
        // Reach the top end with the leading edge of a 0.5 m hull.
        let mut end = false;
        let mut distant = 0_u32;
        let path = FloorRect::swept(glam::vec2(6.0, 2.0), glam::vec2(5.25, 2.0), 0.25);
        floor.for_each_terrain_barrier(path, 0.0, 1.8, 0.0, |barrier, normal| {
            end |= normal == glam::Vec2::X && (barrier.min_x - 5.0).abs() < 1.0e-6;
            if barrier.min_x > 10.0 {
                distant = distant.saturating_add(1);
            }
        });
        assert!(end, "contact at the end of a sweep counts");
        assert_eq!(distant, 0, "unreachable terrain still entered the sweep");
    }
    Ok(())
}

#[test]
fn side_breaks_do_not_change_the_backing_of_a_partly_covered_slope() -> Result<(), String> {
    let mut level = paired_flights(false)?;
    level.rooms.first_mut().ok_or("room")?.floor_y = 4.0;
    let [first, second] = level.ramps.as_mut_slice() else {
        return Err("two slopes".into());
    };
    first.width = 3.0;
    first.depth = 4.0;
    first.rise = -1.0;
    second.x = 3.0;
    second.z = 3.0;
    second.width = 1.0;
    crate::engine::loader::validate_level(&level)?;
    let floor = WalkableFloor::from_level(&level);
    let centre = glam::vec2(2.0, 2.0);
    let slab = floor
        .structural_patches()
        .into_iter()
        .find(|p| {
            let [a, _, c, _] = p.corners;
            (a.x..=c.x).contains(&centre.x) && (a.z..=c.z).contains(&centre.y)
        })
        .ok_or("backing")?;
    assert!(
        (slab.backing - 2.85).abs() < 1.0e-5,
        "physical base {}",
        slab.backing
    );
    assert_eq!(
        floor.lowest_room_underside_hull(centre, 0.1, 1.1),
        Some(slab.backing)
    );
    assert_eq!(
        floor.lowest_room_underside(centre, 0.1, 1.1),
        Some(slab.backing)
    );
    Ok(())
}

#[test]
fn an_unrelated_upper_deck_cannot_close_an_open_stair_end() -> Result<(), String> {
    let mut level = partial_stair()?;
    let stair = level.stairs.first_mut().ok_or("stair")?;
    stair.x = 1.0;
    stair.width = 3.0;
    let mut upper = level.rooms.first().ok_or("room")?.clone();
    upper.floor_y = 4.0;
    upper.x = 4.0;
    level.rooms.push(upper);
    crate::engine::loader::validate_level(&level)?;
    let scene = crate::engine::render::test_surface_scene(&level)?;
    assert!(
        !scene.occluded([3.95, 1.7, 1.34], [4.05, 1.7, 1.34]),
        "a second storey does not supply a landing"
    );
    Ok(())
}

#[test]
fn long_stairs_reserve_their_underfaces_and_exposed_sides() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"flight","name":"Flight",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"width":22,"depth":4,"height":12}],
        "stairs":[{"x":1,"z":1,"width":20,"depth":2,"rise":10,"steps":100}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    let actual = crate::engine::render::build_level_geometry(&level).index_count;
    let estimate = level.estimate_geometry();
    assert!(
        u64::try_from(actual).map_err(|e| e.to_string())? <= estimate.total_vertices,
        "generated {actual} index entries for {estimate:?}"
    );
    Ok(())
}

#[test]
fn only_positive_visible_floor_area_can_support_a_whole_hull() -> Result<(), String> {
    let mut level = level_with_step()?;
    let step = level.floor_regions.first_mut().ok_or("step")?;
    step.offset_y = 0.3;
    let mut cover = step.clone();
    let centre = glam::vec2(0.8, 1.5);
    let height = |input: &LevelDef| -> Result<_, String> {
        crate::engine::loader::validate_level(input)?;
        let floor = WalkableFloor::from_level(input);
        Ok(floor
            .walking_hull_support(centre, 0.3999, 0.451)
            .map(|(h, _)| h))
    };
    assert_eq!(
        height(&level)?,
        Some(0.3),
        "a low strip between all nine probes"
    );
    cover.offset_y = 0.1;
    level.floor_regions.push(cover);
    assert_eq!(height(&level)?, Some(0.1), "the covered strip must not win");
    level.floor_regions.last_mut().ok_or("cover")?.z = 1.5;
    assert_eq!(
        height(&level)?,
        Some(0.3),
        "only part of the strip is covered"
    );
    Ok(())
}

#[test]
fn a_shared_landing_uses_the_selected_rooms_local_height() -> Result<(), String> {
    let mut level = partial_stair()?;
    let stair = level.stairs.first_mut().ok_or("flight")?;
    stair.x = 1.0;
    stair.width = 3.0;
    let mut landing = level.rooms.first().ok_or("lower")?.clone();
    landing.floor_y = 0.8;
    landing.x = 4.0;
    level.rooms.insert(0, landing);
    for _ in 0_u8..2 {
        crate::engine::loader::validate_level(&level)?;
        let surfaces = crate::engine::level::LevelSurfaces::new(&level);
        let floor = WalkableFloor::from_level(&level);
        for x in [4.0_f32, 4.000_1] {
            assert_eq!(floor.height_at(x, 1.5), Some(0.8));
            assert_eq!(
                surfaces.floor_y_at(x, 1.5),
                Some(0.8),
                "landing at {x} must not apply the rise twice"
            );
        }
        level.rooms.reverse();
    }
    Ok(())
}

#[test]
fn covered_flight_strips_do_not_rescan_every_hidden_break() {
    use crate::engine::level::FloorRect;
    let visits = std::cell::Cell::new(0_usize);
    let masks = (1_u16..=128).map(|i| {
        visits.set(visits.get().saturating_add(1));
        let x = 1.0 + f32::from(i) / 1024.0;
        let z = if i.is_multiple_of(2) { 1.0 } else { 1.5 };
        (x, x + 4.0, z, z + 2.0)
    });
    let mut area = 0.0;
    FloorRect::new((1.0, 5.0, 1.0, 3.0)).visible_parts(masks, |part| {
        let r = part.area;
        area = (r.x1 - r.x0).mul_add(r.z1 - r.z0, area);
    });
    assert!((area - 2.5 / 1024.0).abs() < 1.0e-6);
    assert!(
        visits.get() < 128 * 48,
        "{} mask visits for two exposed strips",
        visits.get()
    );
}

#[test]
fn an_unrelated_partition_cannot_change_a_slopes_lowest_underside() -> Result<(), String> {
    let mut level = paired_flights(false)?;
    level.rooms.first_mut().ok_or("room")?.floor_y = 4.0;
    let [slope, other] = level.ramps.as_mut_slice() else {
        return Err("ramps".into());
    };
    slope.rise = -1.0;
    other.x = 3.0;
    other.z = 3.5;
    crate::engine::loader::validate_level(&level)?;
    let floor = WalkableFloor::from_level(&level);
    let centre = glam::vec2(2.0, 2.0);
    let y = floor
        .lowest_room_underside_hull(centre, 0.1, 1.1)
        .ok_or("head")?;
    assert!((y - 2.85).abs() < 1.0e-5);
    let physical = floor.structural_patches();
    let first = physical
        .iter()
        .find(|p| {
            let [a, _, c, _] = p.corners;
            (a.x..=c.x).contains(&centre.x) && (a.z..=c.z).contains(&centre.y)
        })
        .ok_or("slab")?;
    assert!(
        (first.backing - y).abs() < 1.0e-5,
        "item and visual slab ends at {}, head at {y}",
        first.backing
    );
    Ok(())
}

#[test]
fn separated_staircases_do_not_pay_for_every_unrelated_crossing() -> Result<(), String> {
    use crate::engine::level::MAX_LEVEL_VERTICES;
    let mut level = partial_stair()?;
    let room = level.rooms.first_mut().ok_or("room")?;
    room.width = 100.0;
    room.depth = 100.0;
    let mut flight = level.stairs.pop().ok_or("flight")?;
    flight.width = 1.0;
    flight.depth = 0.5;
    flight.steps = 2;
    flight.rise = 0.4;
    for i in 0_u16..1000 {
        let col = f32::from(i % 32);
        let row = f32::from(i / 32);
        flight.x = row.mul_add(0.01, col.mul_add(3.0, 1.0));
        flight.z = col.mul_add(0.01, row.mul_add(3.0, 1.0));
        level.stairs.push(flight.clone());
    }
    let estimate = level.estimate_geometry();
    assert!(
        estimate.total_vertices <= MAX_LEVEL_VERTICES,
        "sparse {estimate:?}"
    );
    crate::engine::loader::validate_level(&level)?;
    Ok(())
}

#[test]
fn long_flat_rims_are_bounded_by_real_grid_breaks() -> Result<(), String> {
    let mut level = level_with_step()?;
    let room = level.rooms.first_mut().ok_or("room")?;
    room.depth = 120.0;
    let region = level.floor_regions.first_mut().ok_or("region")?;
    region.z = 0.0;
    region.depth = 120.0;
    crate::engine::loader::validate_level(&level)?;
    let collision = crate::engine::package::collision::CompiledCollision::from_level(&level);
    assert!(
        collision.walls.len() <= 24,
        "{} blockers for two straight, level sides",
        collision.walls.len()
    );
    for z in [0.01_f32, 9.5, 63.7, 119.99] {
        for x in [1.0_f32, 1.0005] {
            assert!(collision.walls.iter().any(|wall| wall.min_x <= x
                && wall.max_x >= x
                && wall.min_z <= z
                && wall.max_z >= z
                && wall.max_y > 0.99));
        }
    }
    Ok(())
}

#[test]
fn a_grid_partition_keeps_one_exposed_skirt_and_one_rim() -> Result<(), String> {
    let mut level = level_with_step()?;
    level.rooms.first_mut().ok_or("room")?.width = 24.0;
    let mut flight = partial_stair()?.stairs.pop().ok_or("flight")?;
    flight.x = 1.0;
    flight.width = 3.0;
    flight.z = 0.9;
    level.stairs.push(flight.clone());
    flight.x = 7.0;
    flight.width = 4.0;
    level.stairs.push(flight);
    let step = level.floor_regions.first_mut().ok_or("step")?;
    step.x = 18.0;
    step.width = 2.0;
    crate::engine::loader::validate_level(&level)?;
    let mesh = triangles_for(&level);
    let walls = level.collision_aabbs();
    for x in [18.0_f32, 20.0] {
        let hits = mesh
            .iter()
            .filter(|t| {
                t.iter().all(|p| (p.x - x).abs() < 1e-5)
                    && height_at(t.map(|p| Vec3::new(p.z, p.x, p.y)), 1.34, 0.46).is_some()
            })
            .count();
        assert_eq!(hits, 1, "skirt at {x}");
        assert_eq!(
            walls
                .iter()
                .filter(|w| w.min_x <= x
                    && w.max_x >= x
                    && w.min_z < 1.34
                    && w.max_z > 1.34
                    && w.max_y > 0.9)
                .count(),
            1,
            "rim at {x}"
        );
    }
    assert_top(&level, 18.42, 1.34, 1.0);
    Ok(())
}

#[test]
fn touching_storeys_cannot_paint_out_one_anothers_supported_treads() -> Result<(), String> {
    let mut level = partial_stair()?;
    let lower = level.stairs.first_mut().ok_or("flight")?;
    lower.x = 1.0;
    lower.width = 3.0;
    let mut upper = lower.clone();
    upper.x = 3.999_95;
    level.stairs.push(upper);
    let mut next = level.rooms.first().ok_or("room")?.clone();
    next.x = 4.0;
    next.floor_y = 4.0;
    level.rooms.push(next);
    for _ in 0_u8..2 {
        crate::engine::loader::validate_level(&level)?;
        let x = 3.999_975;
        assert_eq!(
            WalkableFloor::from_level(&level).height_at(x, 1.31),
            Some(0.8)
        );
        assert!(
            triangles_for(&level).into_iter().any(|t| upward(t)
                && t.iter().all(|p| (p.y - 0.8).abs() < 1e-6)
                && t.iter().any(|p| p.x >= 4.0)),
            "the last visible lower tread must actually reach the room edge"
        );
        level.stairs.reverse();
    }
    Ok(())
}
