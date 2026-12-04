//! The live solver must reject a shared pose path whose endpoints miss a wall.

use super::{ItemWorld, SharedBody, WallAabb};
use crate::engine::level::LevelDef;
use crate::engine::physics::{BodyMotion, PhysicsDef, PlayerContext};
use glam::{Quat, Vec3};

#[test]
fn resident_shared_body_cannot_cross_a_thin_live_wall() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"live_sweep",
        "name":"Live sweep","spawn":{"x":2,"z":2},"rooms":[{"width":8,"depth":8,"height":3}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let wall = WallAabb::with_y(-0.01, 0.0, -1.0, 0.02, 0.7, 2.0);
    let mut world = ItemWorld::from_level(&level, &[wall]);
    let start = Vec3::new(-0.75, 0.40, 0.0);
    let end = Vec3::new(0.75, 0.40, 0.0);
    world.spawn_authored_oriented(
        1,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            ..PhysicsDef::default()
        },
        (Vec3::splat(-0.10), Vec3::splat(0.10)),
        start,
        Quat::IDENTITY,
        1.0,
    )?;
    world.sync_context(
        PlayerContext {
            half: crate::engine::collision::PLAYER_RADIUS,
            eye: Vec3::new(2.0, 1.5, 2.0),
            feet: Vec3::new(2.0, 0.0, 2.0),
            height: 1.8,
            view: Vec3::NEG_Z,
            yaw: 0.0,
            active: true,
        },
        &[],
    );
    let source = SharedBody::placed(start, Quat::IDENTITY);
    let target = SharedBody::placed(end, Quat::IDENTITY);
    assert!(world.shared_body_clear(1, source));
    assert!(world.shared_body_clear(1, target));
    assert!(!world.shared_motion_clear(1, source, target));
    let above = SharedBody::placed(Vec3::new(-0.75, 1.2, 0.0), Quat::IDENTITY);
    let beyond = SharedBody::placed(Vec3::new(0.75, 1.2, 0.0), Quat::IDENTITY);
    assert!(world.shared_motion_clear(1, above, beyond));
    Ok(())
}
