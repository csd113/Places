//! Contact admission and posed floor projection share one two-room fixture.
//! Neither needs assets, a map bake or a GPU.
use super::{ContactProjection, contact_shadow};
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::spatial::Aabb;

fn contact_level() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"contact","name":"Contact",
        "spawn":{"x":0,"z":0},"rooms":[
        {"x":-2,"z":-2,"width":4,"depth":4,"floor_y":3},
        {"x":-2,"z":-2,"width":4,"depth":4,"floor_y":0}]}"#,
    )
    .map_err(|error| error.to_string())
}

#[test]
fn buried_contact_rejects_overhead_floors_without_losing_supported_casters() -> Result<(), String> {
    let level = contact_level()?;
    let surfaces = LevelSurfaces::new(&level);
    let shadow = |bottom, top| {
        contact_shadow(
            Aabb {
                min: [-0.3, bottom, -0.3],
                max: [0.3, top, 0.3],
            },
            &surfaces,
            [0.0, 1.0, 0.0],
            ContactProjection::Midpoint,
        )
    };
    assert!(
        shadow(-2.0, -1.35).is_none(),
        "buried crate cannot project up through its floor"
    );
    assert!(
        shadow(-0.65, 0.0).is_none(),
        "a top flush with the floor remains wholly buried"
    );
    let lower = shadow(0.0, 0.65).ok_or("lost lower-storey resting contact")?;
    let upper = shadow(3.0, 3.65).ok_or("lost upper-storey resting contact")?;
    assert!(
        lower.position_floor[3].abs() < f32::EPSILON,
        "upper room order must not steal lower support"
    );
    assert!(
        (upper.position_floor[3] - 3.0).abs() < f32::EPSILON,
        "upper storey keeps its floor"
    );
    let held = shadow(0.25, 0.9).ok_or("lost low held/suspended contact")?;
    assert!(
        (held.incoming[3] - 0.5).abs() < f32::EPSILON,
        "existing suspended attenuation survives"
    );
    assert!(
        shadow(0.6, 1.25).is_none(),
        "high held objects retain distance fade-out"
    );
    assert!(
        shadow(-0.1, 0.55).is_some(),
        "partly embedded visible casters remain eligible"
    );
    // Regression: a downward residual lobe displaced Tall Guest's grounding
    // footprint by over three metres although it stood on this floor.
    let downward = contact_shadow(
        Aabb {
            min: [-0.7, 0.0, -0.5],
            max: [0.7, 3.5, 0.5],
        },
        &surfaces,
        [-0.245_791_63, -0.730_540_16, -0.637_100_8],
        ContactProjection::Midpoint,
    )
    .ok_or("lost grounded character under residual floor light")?;
    assert_eq!(downward.incoming, [0.0, 1.0, 0.0, 1.0]);
    let overhead = contact_shadow(
        Aabb {
            min: [-0.7, 0.0, -0.5],
            max: [0.7, 3.5, 0.5],
        },
        &surfaces,
        [0.6, 0.8, 0.0],
        ContactProjection::Midpoint,
    )
    .ok_or("lost valid overhead projection")?;
    assert!((overhead.incoming[0] - 0.6).abs() < 0.000_001);
    assert!((overhead.incoming[1] - 0.8).abs() < 0.000_001);
    Ok(())
}

// A posed character elevated and lowered at the same tilted light. Only the
// air gap should move its grounding footprint, not the animated torso height.
// Reuse the lower storey for two CPU samples of the CPU and WGSL inputs.
#[test]
fn posed_contact_stays_at_the_base_and_projects_only_across_an_air_gap() -> Result<(), String> {
    let level = contact_level()?;
    let surfaces = LevelSurfaces::new(&level);
    let grounding = |bottom| {
        contact_shadow(
            Aabb {
                min: [1.1, bottom, -0.6],
                max: [1.5, 1.8, -0.2],
            },
            &surfaces,
            [0.6, 0.8, 0.0],
            ContactProjection::Base,
        )
        .ok_or("lost posed contact")
    };
    let resting = grounding(0.0)?;
    let elevated = grounding(0.2)?;
    assert!(
        (resting.position_floor[0] - 1.3).abs() < 1.0e-6
            && (resting.position_floor[2] + 0.4).abs() < 1.0e-6,
        "grounding is centred at the current world-space subject"
    );
    assert!(
        (resting.position_floor[1] - resting.position_floor[3]).abs() < f32::EPSILON,
        "the light angle cannot detach a ground contact"
    );
    let displacement = -(elevated.position_floor[1] - elevated.position_floor[3])
        * elevated.incoming[0]
        / elevated.incoming[1];
    assert!(
        (displacement + 0.15).abs() < 1.0e-6,
        "a raised contact still projects away from the source, across only the air gap"
    );
    Ok(())
}

// A casing must use its own bounds instead of inheriting the large-prop radius
// floor. The same fixture checks stationary and airborne inputs plus an ordinary
// debris control without assets, a map bake or a GPU.
#[test]
fn compact_debris_contact_stays_small_and_fades_close_to_the_floor() -> Result<(), String> {
    let level = contact_level()?;
    let surfaces = LevelSurfaces::new(&level);
    let debris = |bottom, projection| {
        contact_shadow(
            Aabb {
                min: [-0.008, bottom, -0.012],
                max: [0.008, bottom + 0.016, 0.012],
            },
            &surfaces,
            [0.6, 0.8, 0.0],
            projection,
        )
    };
    let resting = debris(0.0, ContactProjection::Compact).ok_or("lost settled casing")?;
    let moving = debris(0.04, ContactProjection::Compact).ok_or("lost low bouncing casing")?;
    let ordinary = debris(0.04, ContactProjection::Midpoint).ok_or("lost ordinary debris")?;
    assert!((resting.radius_height[0] - 0.014).abs() < 1.0e-6);
    assert!((resting.radius_height[1] - 0.018).abs() < 1.0e-6);
    assert!(resting.position_floor[1].abs() < 1.0e-6);
    assert!((moving.radius_height[0] - 0.016).abs() < 1.0e-6);
    assert!((moving.position_floor[1] - 0.04).abs() < 1.0e-6);
    assert!((moving.incoming[3] - 0.5).abs() < 1.0e-6);
    assert!(debris(0.081, ContactProjection::Compact).is_none());
    assert!((ordinary.radius_height[0] - 0.1372).abs() < 1.0e-6);
    assert!((ordinary.incoming[3] - 0.92).abs() < 1.0e-6);
    Ok(())
}
