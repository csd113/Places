//! Tiny CPU-only mounting regressions protect non-floor-centred origins,
//! real carrier normals, back-vs-aperture contact and the millimetre clearance.
//! They need no GLB lookup, GPU or bake and finish in milliseconds.

use super::{Aabb, CLEARANCE, Transform, Vec3, ceiling_mount, corners, floor_mount, wall_mount};
use crate::engine::level::{LevelDef, LevelSurfaces};

fn scene() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"mounting","name":"Mount fixture",
        "spawn":{"x":2,"z":2},
        "rooms":[{"x":0,"z":0,"width":8,"depth":8,"height":4}],
        "walls":[{"x":0,"y":0,"z":0,"width":8,"depth":0.2,"height":4}],
        "ramps":[{"x":1,"z":1,"width":4,"depth":2,"rise":1}]
    }"#,
    )
    .map_err(|error| error.to_string())
}

fn pose(position: [f32; 3]) -> Transform {
    Transform {
        position,
        size: [1.0; 3],
        yaw_degrees: 31.0,
        pitch_degrees: 0.0,
        roll_degrees: 0.0,
    }
}

#[test]
fn mounting_uses_actual_base_top_and_back_with_carrier_normal() -> Result<(), String> {
    let level = scene()?;
    let local = Aabb {
        min: [-0.3, 0.12, -0.2],
        max: [0.3, 0.8, 0.2],
    };
    let mounted = floor_mount(&level, pose([2.0, -0.5, 2.0]), local, None)?;
    let rotation = glam::Quat::from_euler(
        glam::EulerRot::YXZ,
        mounted.yaw_degrees.to_radians(),
        mounted.pitch_degrees.to_radians(),
        mounted.roll_degrees.to_radians(),
    );
    let expected_normal = Vec3::new(-0.25, 1.0, 0.0).normalize();
    assert!(
        (rotation * Vec3::Y).distance(expected_normal) < 0.00001,
        "floor mounting aligns the model's actual up with the ramp normal"
    );
    let surfaces = LevelSurfaces::new(&level);
    let floor = surfaces.floor_y_at(2.0, 2.0).ok_or("No fixture floor")?;
    for local_point in corners(local) {
        let world = Vec3::new(
            mounted.position[0],
            floor + mounted.position[1],
            mounted.position[2],
        ) + rotation * local_point;
        let support = surfaces.floor_y_at(world.x, world.z).ok_or("No support")?;
        if (local_point.y - local.min[1]).abs() < f32::EPSILON {
            assert!(
                (world.y - support - CLEARANCE).abs() < 0.00001,
                "all four base corners contact the true sloped floor"
            );
        }
    }
    let ceiling = ceiling_mount(
        &level,
        pose([2.0, 3.0, 4.0]),
        Aabb {
            min: [-0.25, -0.03, -0.25],
            max: [0.25, 0.003, 0.25],
        },
        None,
    )?;
    assert!(
        (ceiling.position[1] + 0.003 + CLEARANCE - 4.0).abs() < 0.00001,
        "the protruding mounting top, not the luminous disc, touches the ceiling"
    );
    let wall = wall_mount(
        &level,
        pose([2.0, 2.0, 0.8]),
        Aabb {
            min: [-0.2, -0.1, 0.002],
            max: [0.2, 0.1, 0.113],
        },
        None,
    )?;
    assert!(
        wall.yaw_degrees.abs() < 0.00001,
        "the wall's interior face aims local +Z into the room"
    );
    assert!(
        (wall.position[2] + 0.002 - 0.2 - CLEARANCE).abs() < 0.00001,
        "the true back plane, not the luminous face, receives clearance"
    );
    let mut stepped = level.clone();
    stepped.floor_regions.push(
        serde_json::from_value(serde_json::json!({
            "x":2.1_f32,"z":3.0_f32,"width":1.0_f32,"depth":2.0_f32,"offset_y":0.5_f32
        }))
        .map_err(|error| error.to_string())?,
    );
    assert!(
        floor_mount(&stepped, pose([2.0, 0.0, 4.0]), local, None).is_err(),
        "mounting refuses a footprint spanning two incompatible support heights instead of leaving a visibly floating base"
    );
    let mut stacked = level.clone();
    let mut upper = stacked
        .rooms
        .first()
        .ok_or("Missing floor fixture")?
        .clone();
    upper.floor_y = 3.0;
    stacked.rooms.push(upper);
    let upper_mount = floor_mount(&stacked, pose([2.0, 2.9, 4.0]), local, None)?;
    assert!(
        (upper_mount.position[1] + local.min[1] - 3.0 - CLEARANCE).abs() < 0.00001,
        "floor mounting retains the nearest authored storey while source Y remains relative to the first carrier"
    );
    let mut gabled = level.clone();
    let room = gabled.rooms.first_mut().ok_or("Missing ceiling fixture")?;
    room.ceiling = crate::engine::level::CeilingProfileDef::Gable {
        ridge: crate::engine::level::WallAxis::X,
        ridge_rise: 1.0,
    };
    assert!(
        ceiling_mount(&gabled, pose([2.0, 3.0, 4.0]), local, None).is_err(),
        "a yaw-only fixture cannot silently float under an unrepresentable sloped mount"
    );
    Ok(())
}

#[test]
fn mounted_panel_is_not_reported_as_a_duplicate_surface() -> Result<(), String> {
    // Closing Time exposed an actual mount/checker conflict: the old 1 mm
    // clearance was reported as a confirmed duplicate. Two tiny mesh checks
    // protect the shared operation without assets, lighting or a map bake.
    let mut mounted_scene = scene()?;
    mounted_scene.ramps.clear();
    let panel = ceiling_mount(
        &mounted_scene,
        pose([4.0, 3.0, 4.0]),
        Aabb {
            min: [-0.6, -0.1, -0.3],
            max: [0.6, 0.0, 0.3],
        },
        None,
    )?;
    mounted_scene.ceiling_lights.push(
        serde_json::from_value(serde_json::json!({
            "fixture":"core:fluorescent_panel_01","x":4.0_f32,"z":4.0_f32,
            "y":panel.position[1],"align":"none"
        }))
        .map_err(|error| error.to_string())?,
    );
    let mounted_report =
        crate::map_compiler::geometry_check::check_level(&mounted_scene, "mounted panel", true);
    assert!(
        !mounted_report
            .findings
            .iter()
            .any(|finding| finding.check == "duplicate-surface"),
        "an ordinary mounted fixture must pass the production coplanarity checker"
    );
    mounted_scene
        .ceiling_lights
        .first_mut()
        .ok_or("Missing panel")?
        .y = Some(4.0);
    let touching_report =
        crate::map_compiler::geometry_check::check_level(&mounted_scene, "touching panel", true);
    assert!(
        touching_report
            .findings
            .iter()
            .any(|finding| finding.check == "duplicate-surface"),
        "the regression must still detect a genuinely coincident fixture face"
    );
    Ok(())
}

#[test]
fn a_model_on_the_upper_landing_does_not_add_the_flight_twice() -> Result<(), String> {
    let mut level = scene()?;
    level.rooms.first_mut().ok_or("carrier")?.width = 5.0;
    let mut upper = level.rooms.first().ok_or("carrier")?.clone();
    upper.x = 5.0;
    upper.floor_y = 1.0;
    level.rooms.insert(0, upper);
    crate::engine::loader::validate_level(&level)?;
    let local = Aabb {
        min: [0.0, 0.0, -0.1],
        max: [0.3, 0.8, 0.1],
    };
    let mut at = pose([5.0, 0.0, 2.0]);
    at.yaw_degrees = 0.0;
    for _ in 0_u8..2 {
        let mounted = floor_mount(&level, at, local, None)?;
        assert!(
            mounted.roll_degrees.abs() < 1e-5 && (mounted.position[1] - CLEARANCE).abs() < 1e-5
        );
        level.rooms.reverse();
    }
    Ok(())
}

#[test]
fn a_sign_and_a_light_require_actual_face_height_across_their_whole_back() -> Result<(), String> {
    use super::super::signs::fit_wall_footprint;
    use crate::engine::level::{CeilingProfileDef, DecalSurface, WallAxis};

    let mut level = scene()?;
    level.ramps.clear();
    let room = level.rooms.first_mut().ok_or("room")?;
    room.height = 3.0;
    room.ceiling = CeilingProfileDef::Gable {
        ridge: WallAxis::X,
        ridge_rise: 2.0,
    };
    let wall = level.walls.first_mut().ok_or("wall")?;
    wall.height = None;
    wall.z = -0.75;
    wall.depth = 1.0;
    let bounds = Aabb {
        min: [-0.2, -0.15, 0.0],
        max: [0.2, 0.15, 0.12],
    };
    for (face, z, expected) in [
        (DecalSurface::WallNorth, -0.75_f32, 2.85_f32),
        (DecalSurface::WallSouth, 0.25, 2.975),
    ] {
        let at = Vec3::new(2.0, 3.25, z);
        let fitted = fit_wall_footprint(&level, 0, face, at, None, (0.2, 0.15))?;
        let mounted = wall_mount(&level, pose(at.to_array()), bounds, None)?;
        assert!((fitted.y - expected).abs() < 1.0e-5, "{face:?} {fitted:?}");
        assert!(
            (mounted.position[1] - expected).abs() < 1.0e-5,
            "{face:?} {:?}",
            mounted.position
        );
    }
    level.rooms.first_mut().ok_or("room")?.ceiling = CeilingProfileDef::Gable {
        ridge: WallAxis::Z,
        ridge_rise: 2.0,
    };
    let at = Vec3::new(2.0, 4.5, 0.25);
    // The low corner at X=1.8 meets the slope at Y=3.9.
    let fitted = fit_wall_footprint(&level, 0, DecalSurface::WallSouth, at, None, (0.2, 0.15))?;
    assert!((fitted.y - 3.75).abs() < 1.0e-5, "{fitted:?}");
    let mounted = wall_mount(&level, pose(at.to_array()), bounds, None)?;
    assert!(
        (mounted.position[1] - 3.75).abs() < 1.0e-5,
        "{:?}",
        mounted.position
    );
    let shifted = Aabb {
        min: [-0.2, 0.0, 0.0],
        max: [0.2, 0.30, 0.12],
    };
    let off_centre = wall_mount(&level, pose(at.to_array()), shifted, None)?;
    assert!(
        (off_centre.position[1] - 3.6).abs() < 1.0e-5,
        "{:?}",
        off_centre.position
    );
    Ok(())
}
