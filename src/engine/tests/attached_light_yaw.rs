//! Finite light axes must follow their parent pose in the live scene.

use crate::engine::level::LevelDef;
use crate::engine::lighting::{
    FixturePlacement,
    sources::{Emitter, LocalLight, Sources},
};

fn yaw_test_level() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"yaw","name":"Yaw",
        "spawn":{"x":1,"z":1},"rooms":[{"width":6,"depth":6,"height":3}],
        "ceiling_lights":[{"x":1,"z":1,"rotation_degrees":45,"fixture":"core:fluorescent_panel_01"}],
        "props":[{"model":"core:chair","x":3,"z":3,"rotation_degrees":30,"lights":[
            {"shape":"line","length":3,"offset":[0,1,0],"rotation_degrees":15},
            {"shape":"rect","half_width":1.5,"half_depth":0.1,"offset":[0,1,0],"rotation_degrees":15},
            {"shape":"line","length":3,"offset":[0,1,0],"rotation_degrees":60}]}]}"#,
    )
    .map_err(|error| error.to_string())
}

fn local_lights(level: &LevelDef) -> Vec<LocalLight> {
    Sources::resolve(level, &FixturePlacement::new(level))
        .lights
        .into_iter()
        .filter_map(|light| match light.emitter {
            Emitter::Local(local) => Some(local),
            Emitter::Attachment(_) | Emitter::Spot(_) | Emitter::Global(_) => None,
        })
        .collect()
}

#[test]
fn attached_light_yaw_rotates_line_and_panel_axes() -> Result<(), String> {
    let level = yaw_test_level()?;
    crate::engine::loader::validate_level(&level)?;
    let lights = local_lights(&level);
    let [stock, diagonal, rectangle, right_angle] = lights.as_slice() else {
        return Err("Expected a fixture and three attached sources".into());
    };
    let diagonal_extent = std::f32::consts::FRAC_1_SQRT_2 * 1.5;
    let axis = glam::Vec3::new(diagonal_extent, 0.0, -diagonal_extent);
    assert!(diagonal.u.abs_diff_eq(axis, 1.0e-5));
    assert!(rectangle.u.abs_diff_eq(axis, 1.0e-5));
    assert!(rectangle.v.dot(axis).abs() < 1.0e-5);
    assert!((rectangle.v.length() - 0.1).abs() < 1.0e-5);
    assert_eq!(right_angle.u, glam::Vec3::new(0.0, 0.0, 1.5));
    assert!(
        stock.v.z > stock.u.x,
        "stock aperture uses the mounting rule"
    );
    Ok(())
}

#[test]
fn attached_light_composes_extreme_yaw_and_keeps_invalid_local_fallback() -> Result<(), String> {
    let mut level = yaw_test_level()?;
    // This finite value is 120 degrees modulo a full turn. Doubling it
    // overflows f32, but the symmetric line should still resolve to 60 degrees.
    let extreme = f32::from_bits(0x7f7f_fff0);
    let cases = [
        (extreme, extreme, [0.75, 0.0, -1.299_038]),
        (-extreme, -extreme, [0.75, 0.0, 1.299_038]),
        (f32::MAX, 90.0, [0.0, 0.0, 1.5]),
        (30.0, f32::NAN, [1.5, 0.0, 0.0]),
    ];
    for (parent_yaw, local_yaw, expected_end) in cases {
        let [prop] = level.props.as_mut_slice() else {
            return Err("Expected one attached-light prop".into());
        };
        let [line, ..] = prop.lights.as_mut_slice() else {
            return Err("Expected an attached line".into());
        };
        prop.rotation_degrees = parent_yaw;
        line.rotation_degrees = local_yaw;
        let validation = crate::engine::loader::validate_level(&level);
        if local_yaw.is_finite() {
            validation?;
        } else {
            // Direct callers can still hand the resolver an unvalidated level.
            assert!(validation.is_err(), "The loader must reject non-finite yaw");
        }

        let lights = local_lights(&level);
        let end = lights.get(1).ok_or("Missing attached line")?.u;
        assert!(
            end.abs_diff_eq(glam::Vec3::from_array(expected_end), 1.0e-5),
            "Yaw {parent_yaw} + {local_yaw} must place the positive half axis at {expected_end:?}, got {end:?}"
        );
    }
    Ok(())
}

#[test]
fn fixture_markers_follow_the_mount_and_model_pivot() -> Result<(), String> {
    use glam::Vec3;
    let mut level = yaw_test_level()?;
    let mut upstairs = level.rooms.first().ok_or("missing room")?.clone();
    upstairs.floor_y = 4.0;
    level.rooms.push(upstairs);
    let placement = FixturePlacement::new(&level);
    let fixture = level.ceiling_lights.first_mut().ok_or("missing light")?;
    fixture.fixture = "laboratory:cassette".into();
    for (yaw, marker) in [
        (0.0, Vec3::new(2.0, 2.919, 1.0)),
        (90.0, Vec3::new(1.0, 2.919, 2.0)),
    ] {
        fixture.rotation_degrees = yaw;
        let matrix = placement.fixture_model_matrix(fixture);
        assert!(matrix.transform_point3(Vec3::X).abs_diff_eq(marker, 1.0e-5));
    }

    fixture.y = Some(5.75);
    fixture.mount = crate::engine::level::LightMount::Wall;
    fixture.fixture = "maintenance:warm_bulkhead".into();
    let matrix = placement.fixture_model_matrix(fixture);
    assert!(
        matrix
            .transform_point3(Vec3::Z)
            .abs_diff_eq(Vec3::new(2.0, 5.75, 1.0), 1.0e-5)
    );
    fixture.rotation_degrees = 30.0;
    let wall = placement.fixture_model_matrix(fixture);
    assert!(
        wall.transform_point3(Vec3::X)
            .abs_diff_eq(Vec3::new(1.866_025_4, 5.75, 0.5), 1.0e-5)
    );
    Ok(())
}
