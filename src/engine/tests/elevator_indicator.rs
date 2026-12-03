//! The suspended housing must follow the rendered support on each landing.
//! Four triangles cover differing landing faces and rotations without assets
//! or a map bake. There is no coverage for this fitting in the door state tests.

use super::{FASCIA_FRONT, FASCIA_TOP, INDICATOR_TOP, IndicatorMount};
use crate::engine::{
    elevator::ElevatorDef,
    lighting::transport::{TransportScene, TransportTriangle},
};

fn face(
    definition: &ElevatorDef,
    floor: f32,
    depth: f32,
) -> Result<[TransportTriangle; 2], String> {
    let a = definition.point(-0.27, floor + 2.35, depth).into();
    let b = definition.point(-0.27, floor + 2.83, depth).into();
    let c = definition.point(0.27, floor + 2.35, depth).into();
    let d = definition.point(0.27, floor + 2.83, depth).into();
    Ok([
        TransportTriangle::new(a, b, c, [1.0; 3]).ok_or("First wall triangle")?,
        TransportTriangle::new(b, d, c, [1.0; 3]).ok_or("Second wall triangle")?,
    ])
}

#[test]
fn indicator_seats_on_each_landing_face_or_on_the_cabin_header() -> Result<(), String> {
    for rotation_degrees in [0.0, 73.0, 180.0, 270.0] {
        let definition = ElevatorDef {
            id: "indicator".into(),
            x: 4.0,
            z: -3.0,
            rotation_degrees,
            stops: vec![],
            disabled_basement: false,
            initial_stop: 0,
            speed_mps: 1.5,
        };
        let mut triangles = face(&definition, 0.0, -0.06)?.to_vec();
        triangles.extend(face(&definition, 3.5, 0.0)?);
        let scene = TransportScene::new(triangles, vec![]).ok_or("Landing wall scene")?;
        for (floor, depth) in [(0.0, -0.06), (3.5, 0.0)] {
            let mount = IndicatorMount::fit(&definition, floor, Some(&scene));
            assert!(
                mount.y_shift.abs() < f32::EPSILON,
                "Wall preserves indicator height"
            );
            assert!(
                (mount.depth - depth).abs() < 0.0001,
                "Mount follows the actual landing face"
            );
        }
        let detached = IndicatorMount::fit(&definition, 7.0, Some(&scene));
        assert!(
            (detached.depth - FASCIA_FRONT).abs() < f32::EPSILON
                && (INDICATOR_TOP + detached.y_shift - FASCIA_TOP).abs() < f32::EPSILON,
            "Free-standing stock must still support the housing"
        );
    }
    Ok(())
}
