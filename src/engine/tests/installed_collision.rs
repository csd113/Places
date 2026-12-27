//! Player, agent and item support agree on a narrow tread after PCL1 decoding.
use crate::engine::level::LevelDef;
use crate::engine::package::collision::{CompiledCollision, read_collision, write_collision};
use crate::engine::physics::{BodyMotion, ItemWorld, PhysicsDef, ShapeDef};
use crate::game::{CollisionWorld, EYE_HEIGHT};
use glam::Vec3;

#[test]
fn a_checked_floor_keeps_its_own_tread_membership_for_all_occupants() -> Result<(), String> {
    let source = LevelDef::from_json(
        r#"{
       "schema":"places-level","format_version":1,"id":"tread","name":"Tread",
       "spawn":{"x":3.999975,"z":1.5},"rooms":[{"width":4,"depth":4,"height":3}],
       "stairs":[{"x":3.99995,"z":1,"width":4,"depth":1,"rise":0.8,"steps":4}]
    }"#,
    )
    .map_err(|e| e.to_string())?;
    crate::engine::loader::validate_level(&source)?;
    let mut plain = source.clone();
    plain.stairs.clear();
    let (x, z) = (source.spawn.x, source.spawn.z);
    for (input, expected) in [(&plain, 0.0_f32), (&source, 0.2)] {
        let bytes = write_collision(&CompiledCollision::from_level(input))?;
        let collision = CollisionWorld::from_compiled(input, read_collision(&bytes)?, None);
        assert_eq!(collision.floor.height_at(x, z), Some(expected));
        assert_eq!(
            collision.world.floor.height_at(x, z),
            Some(expected),
            "agent ground"
        );
        let mut items = ItemWorld::from_installed(
            input,
            &collision.walls,
            &collision.floor,
            &collision.ceiling,
            &collision.water,
            &crate::engine::materials::MaterialTable::default(),
        );
        items.spawn(
            1,
            &PhysicsDef {
                motion: BodyMotion::Kinematic,
                shape: Some(ShapeDef::Sphere { radius: 0.1 }),
                ..PhysicsDef::default()
            },
            (Vec3::splat(-0.1), Vec3::splat(0.1)),
            Vec3::new(1.0, 1.0, 1.0),
            0.0,
            1.0,
        )?;
        assert_eq!(
            items.passenger_space_clear(Vec3::new(3.98, 0.1, z), 1.0, 0.14),
            expected == 0.0,
            "item slab"
        );
        let eye = crate::game::installed_spawn(input, &collision.floor);
        assert!(
            (eye.y - EYE_HEIGHT - expected).abs() < 1.0e-5,
            "player spawn"
        );
    }
    Ok(())
}
