use glam::Vec3;

use crate::engine::physics::{
    BodyMotion, BodySnapshot, ItemWorld, PhysicsDef, PlayerContext, ShapeDef,
};

fn player(active: bool) -> PlayerContext {
    PlayerContext {
        eye: Vec3::new(-2.0, 0.15, 0.0),
        feet: Vec3::new(-2.0, 0.0, 0.0),
        height: 1.8,
        half: 0.2,
        view: Vec3::X,
        yaw: -std::f32::consts::FRAC_PI_2,
        active,
    }
}

fn spawn(
    world: &mut ItemWorld,
    key: u64,
    mass: f32,
    radius: f32,
    position: Vec3,
) -> Result<(), String> {
    world.spawn(
        key,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            mass_kg: mass,
            shape: Some(ShapeDef::Cuboid {
                half_extents: [radius; 3],
            }),
            friction: 0.6,
            restitution: 0.0,
            linear_damping: 0.0,
            angular_damping: 0.0,
            ..PhysicsDef::default()
        },
        (Vec3::splat(-radius), Vec3::splat(radius)),
        position,
        0.0,
        1.0,
    )
}

fn body(world: &ItemWorld, key: u64) -> Result<BodySnapshot, String> {
    world
        .snapshots()
        .into_iter()
        .find(|body| body.key == key)
        .ok_or_else(|| format!("missing body {key}"))
}

// A near-zero positive scale has long gaps between solver ticks. One cube and
// one real second protect responsive swept control plus clean tick/release
// history, independently of the existing explicit pause/zero-scale tests.
#[test]
fn slow_world_carry_stays_responsive_between_physical_ticks() -> Result<(), String> {
    let mut world = ItemWorld::default();
    let mut context = PlayerContext {
        eye: Vec3::new(-2.0, 2.0, 0.0),
        ..player(true)
    };
    spawn(&mut world, 1, 1.0, 0.1, Vec3::new(-1.15, 2.0, 0.0))?;
    world.sync_context(context, &[]);
    assert!(
        world.pickup(1, context.eye, context.view, context.yaw),
        "slow fixture must start in the hand"
    );
    world.set_time_scale(0.01)?;
    for frame in 1_u16..=240 {
        context.eye.x = f32::from(frame) / 240.0 - 2.0;
        context.feet.x = context.eye.x;
        world.sync_context(context, &[]);
        world.step(1.0 / 240.0, context, &[]);
        let carried_x = body(&world, 1)?.pose.position.x;
        assert!(
            (carried_x - context.eye.x - 0.85).abs() < 0.003,
            "frame {frame}: slow carrying must respond on control frames, including the solver tick (body {carried_x}, eye {})",
            context.eye.x
        );
    }
    assert_eq!(
        world.simulation_state().fixed_steps,
        1,
        "slow scale must preserve the scaled world clock"
    );
    assert!(
        world.drop(),
        "the swept preview must remain a valid release pose"
    );
    assert!(
        (body(&world, 1)?.linear_velocity.x - 1.0).abs() < 0.001,
        "release inherits real controller speed, without the slow solver's synthetic velocity"
    );
    Ok(())
}
