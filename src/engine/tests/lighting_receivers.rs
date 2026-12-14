//! Contact shadows must follow the slope of the receiver on the correct storey.
use super::{ContactProjection, contact_shadow};
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::spatial::Aabb;

#[test]
fn contact_receiver_plane_tracks_slope_and_own_storey() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"contact","name":"Contact",
        "spawn":{"x":0,"z":0},"rooms":[
          {"x":-2,"z":-2,"width":4,"depth":4,"floor_y":0,"height":3},
          {"x":-2,"z":-2,"width":4,"depth":4,"floor_y":4,"height":3}],
        "ramps":[{"x":-1,"z":-2,"width":2,"depth":4,"rise":1}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let surfaces = LevelSurfaces::new(&level);
    for (bottom, floor) in [(0.5_f32, 0.5_f32), (4.5, 4.5)] {
        let shadow = contact_shadow(
            Aabb {
                min: [-0.2, bottom, -0.2],
                max: [0.2, bottom + 0.4, 0.2],
            },
            &surfaces,
            [0.0, 1.0, 0.0],
            ContactProjection::Midpoint,
        )
        .ok_or("missing contact")?;
        assert!(
            (shadow.position_floor[3] - floor).abs() < 0.0001,
            "stacked floors must retain the subject's own support"
        );
        let plane = glam::Vec4::from_array(shadow.receiver_plane);
        assert!(
            plane.dot(glam::vec4(0.0, floor + 0.25, 1.0, 1.0)).abs() < 0.0001,
            "receiver plane must follow the slope beyond the subject centre"
        );
        assert!(
            plane.dot(glam::vec4(0.0, floor + 4.0, 0.0, 1.0)).abs() > 3.0,
            "another storey cannot receive this contact"
        );
    }
    Ok(())
}
