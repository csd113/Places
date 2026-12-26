//! Current direct-light controls, independent of any receiver lattice.
use crate::engine::level::{CausticsDef, LevelDef};
use crate::engine::lighting::FixturePlacement;
use crate::engine::lighting::caustics_controls::{WaterUpdate, phase_at, water_update};
use crate::engine::lighting::sources::Sources;

#[test]
fn water_controls_share_apertures_and_handle_unlit_sources_without_rewiring() -> Result<(), String>
{
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"water","name":"Water",
        "spawn":{"x":0,"z":0},"rooms":[{"x":-2,"z":-2,"width":4,"depth":4,"floor_y":-1,"height":4}],
        "water":[{"x":-0.8,"z":-0.8,"width":1.6,"depth":1.6,"surface_y":0,"bottom_y":-1}],
        "ceiling_lights":[
            {"id":"wall","fixture":"core:pool_light_wall","mount":"wall","x":0,"z":0,"y":2,"brightness":1,"switchable":true},
            {"id":"excluded","fixture":"core:fluorescent_panel_01","x":0,"z":0,"brightness":1}],
        "global_illuminators":[
            {"id":"sun","kind":"sun","direction":[0,-1,0],"enabled":false,"intensity":0,"color":[0,0,0]},
            {"id":"moon","kind":"moon","direction":[0,-1,0],"intensity":8,"color":[0,1,0]}
        ]}"#,
    ).map_err(|error| error.to_string())?;
    let mut scene = Sources::resolve(&level, &FixturePlacement::new(&level));
    let red = [1.0, 0.0, 0.0];
    assert_eq!(
        scene.set_focus("wall", None, Some(4.0), Some(red)),
        Some(true)
    );
    assert_eq!(scene.set_focus("wall", None, Some(4.0), None), Some(false));
    assert_eq!(
        scene.set_focus("wall", Some(false), Some(f32::NAN), None),
        None
    );
    assert_eq!(scene.set_focus("unknown", Some(true), None, None), None);
    assert_eq!(
        scene.set_focus("excluded", Some(true), Some(2.0), None),
        Some(false)
    );
    assert_eq!(
        scene.set_focus("sun", Some(true), Some(1.0), Some(red)),
        Some(true)
    );
    let [a, b, excluded, sun, moon] = scene.lights.as_slice() else {
        return Err("Unexpected light expansion".into());
    };
    assert_eq!(
        a.focus_radiance().map(f32::to_bits),
        [2.0, 0.0, 0.0].map(f32::to_bits)
    );
    assert_eq!(
        a.focus_radiance().map(f32::to_bits),
        b.focus_radiance().map(f32::to_bits)
    );
    assert!(!excluded.affects_water() && !moon.affects_water());
    assert!(sun.affects_water() && !sun.active());
    assert!(scene.set_enabled(0, false).is_some());
    assert!(!scene.lights.iter().take(2).any(|lamp| lamp.affects_water()));
    assert_eq!(scene.set_focus("wall", Some(true), None, None), Some(true));
    let mut replacement = Sources::resolve(&level, &FixturePlacement::new(&level));
    replacement.inherit_controls(&scene);
    assert!(replacement.set_enabled(0, false).is_none());
    assert_eq!(replacement.lights, scene.lights);
    assert!(scene.set_enabled(0, true).is_some());
    assert!(scene.lights.iter().take(2).all(|lamp| lamp.affects_water()));
    Ok(())
}

#[test]
fn speed_changes_preserve_water_phase_and_reject_invalid_combinations() -> Result<(), &'static str>
{
    let earlier = CausticsDef::default();
    let seconds = 12.75;
    let old = phase_at(seconds, earlier.speed, 0.25);
    let WaterUpdate::Changed {
        controls,
        phase_offset,
    } = water_update(earlier, 0.25, seconds, None, Some(3.0), None)
    else {
        return Err("valid change should update the water clock");
    };
    assert!((phase_at(seconds, controls.speed, phase_offset) - old).abs() < 0.00001);
    assert!(matches!(
        water_update(controls, phase_offset, seconds, None, Some(2.0), Some(-0.1)),
        WaterUpdate::Invalid
    ));
    Ok(())
}
