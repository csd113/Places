//! Protect the gameplay-to-shader boundary that previously published an
//! unrestricted point light through closed stock. This tiny CPU check covers
//! rotated/elevated cars, their real eased seal and the packed GPU ABI; it has
//! no assets, device, scene preparation or map bake.
use super::{Cabin, Light};
use crate::engine::elevator::{Elevator, ElevatorDef, Phase, Stop};
use crate::engine::lighting::elevator::cabin_light;
use glam::Vec3;

fn cabin_lights(
    elevator: &Elevator,
) -> Vec<crate::engine::lighting::attached_lights::DynamicLight> {
    elevator
        .def
        .stops
        .iter()
        .enumerate()
        .filter(|(_, stop)| stop.is_landing())
        .map(|(index, stop)| {
            cabin_light(
                &elevator.def,
                index,
                stop.y,
                elevator.landing_opening(index),
            )
        })
        .collect()
}

#[test]
fn cabin_light_keeps_the_interior_on_and_tracks_the_actual_seal() -> Result<(), String> {
    let definition = ElevatorDef {
        id: "dark".into(),
        x: 7.0,
        z: -3.0,
        rotation_degrees: 90.0,
        stops: vec![Stop {
            label: "G".into(),
            y: 4.0,
            level: None,
            arrival_elevator: None,
        }],
        disabled_basement: false,
        initial_stop: 0,
        speed_mps: 1.5,
    };
    let mut elevator = Elevator::new(&definition);
    for (opening, gap) in [(0.0, -0.004), (0.5, 0.3365), (1.0, 0.677)] {
        elevator.opening = opening;
        let light = cabin_lights(&elevator)
            .into_iter()
            .next()
            .ok_or("Missing fixed cabin light")?;
        assert!(light.is_well_formed());
        assert_eq!(
            light.intensity, 2.0,
            "Closing must not extinguish the interior"
        );
        assert!(light.position.distance(definition.point(0.0, 6.3, 1.2)) < 0.0001);
        let enclosure = light.enclosure.ok_or("Missing cabin visibility")?;
        assert!((enclosure.half_gap - gap).abs() < 0.00001);
        assert_eq!(enclosure.origin, Vec3::new(7.0, 4.0, -3.0));
        let gpu = Light::attachment((&light).into(), 1, 512);
        assert_eq!(gpu.axis_u, [7.0, 4.0, -3.0, enclosure.half_gap]);
        assert!(gpu.axis_v[0].abs() < 0.0001);
        assert_eq!(gpu.axis_v[1], -1.0);
        assert_eq!(gpu.axis_v[2], 1.0);
        assert!(Cabin::profile().doors[2] < Cabin::profile().doors[0]);
        for (actual, expected) in Cabin::profile()
            .doors
            .into_iter()
            .zip([0.31, 0.29, 0.16, 0.14])
        {
            assert!(
                (actual - expected).abs() < 0.00001,
                "Light tracks follow the rendered 20 mm skin, not collision stock"
            );
        }
    }
    elevator.phase = Phase::Moving;
    elevator.opening = 0.0;
    let light = cabin_lights(&elevator)
        .into_iter()
        .next()
        .ok_or("Missing fixed cabin light")?;
    let gpu = Light::attachment((&light).into(), 1, 512);
    assert_eq!(gpu.axis_u[1], 4.0);
    assert!(Cabin::profile().doors[0] > Cabin::profile().doors[2]);
    assert!(Cabin::profile().doors[1] > Cabin::profile().doors[3]);
    let mut ordinary_glow = light;
    ordinary_glow.enclosure = None;
    assert_eq!(
        Light::attachment((&ordinary_glow).into(), 1, 512).axis_v,
        [0.0; 4]
    );
    assert_unselected_cabin_lighting(elevator)
}

// The stationary-ride fix retains both cabins. This bounded extension protects
// the unique integration regression: selecting an upper landing must neither
// move the lower light nor give its sealed doors the upper gap.
fn assert_unselected_cabin_lighting(mut elevator: Elevator) -> Result<(), String> {
    elevator.def.stops.push(Stop {
        label: "1".into(),
        y: 9.0,
        level: None,
        arrival_elevator: None,
    });
    assert!(elevator.arrive_at(1));
    elevator.opening = 0.5;
    let fixed = cabin_lights(&elevator);
    assert_eq!(fixed.len(), 2);
    let lower = fixed
        .first()
        .ok_or("Missing lower light")?
        .enclosure
        .ok_or("Missing lower enclosure")?;
    let upper = fixed
        .get(1)
        .ok_or("Missing upper light")?
        .enclosure
        .ok_or("Missing upper enclosure")?;
    assert_eq!(lower.origin, elevator.def.point(0.0, 4.0, 0.0));
    assert_eq!(upper.origin, elevator.def.point(0.0, 9.0, 0.0));
    assert!((lower.half_gap + 0.004).abs() < 0.00001);
    assert!((upper.half_gap - 0.3365).abs() < 0.00001);
    Ok(())
}
