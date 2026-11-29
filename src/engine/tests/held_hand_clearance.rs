//! A cushion and one fixed block distinguish a clear carry path from a query
//! that treats the cushion as if it had to pass through the camera. A second
//! block checks the true swept obstruction. No assets, bake or GPU required.

use glam::Vec3;

use crate::engine::physics::{
    BodyMotion, FIXED_STEP, HOLD_DISTANCE, ItemWorld, PhysicsDef, PlayerContext, ShapeDef,
};

#[test]
fn cushion_reaches_clear_hand_beyond_a_shallow_overhang() -> Result<(), String> {
    let mut world = ItemWorld::default();
    let player = PlayerContext {
        half: 0.4,
        feet: Vec3::ZERO,
        eye: Vec3::new(0.0, 1.65, 0.0),
        height: 1.8,
        view: Vec3::NEG_Z,
        yaw: 0.0,
        active: true,
    };
    let centre_offset = Vec3::new(0.0, 0.16, 0.0);
    let bounds = (
        Vec3::new(-0.165, 0.0, -0.0575),
        Vec3::new(0.165, 0.32, 0.0575),
    );
    world.spawn_authored(
        1,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            shape: Some(ShapeDef::Cuboid {
                half_extents: [0.165, 0.16, 0.0575],
            }),
            mass_kg: 0.25,
            pickup: true,
            ..PhysicsDef::default()
        },
        bounds,
        Vec3::new(0.0, 1.49, -1.2),
        0.0,
        1.0,
    )?;
    let fixed_block = |items: &mut ItemWorld, key, block_bounds, centre| {
        items.spawn(
            key,
            &PhysicsDef {
                motion: BodyMotion::Fixed,
                ..PhysicsDef::default()
            },
            block_bounds,
            centre,
            0.0,
            1.0,
        )
    };
    fixed_block(
        &mut world,
        2,
        (Vec3::new(-0.5, -0.1, -0.05), Vec3::new(0.5, 0.1, 0.05)),
        Vec3::new(0.0, 1.905, -0.22),
    )?;
    world.sync_context(player, &[]);
    assert!(
        world.pickup(1, player.eye, player.view, player.yaw),
        "eye ray clears the overhang"
    );
    for _ in 0_u8..24 {
        world.step(FIXED_STEP, player, &[]);
    }
    let render_centre = |items: &ItemWorld| {
        let mut centre = None;
        items.for_each_pose(|key, pose| {
            if key == 1 {
                centre = Some(pose.position + pose.rotation.mul_vec3(centre_offset));
            }
        });
        centre.ok_or("held cushion did not publish a pose")
    };
    let hand = Vec3::new(0.0, 1.65, -HOLD_DISTANCE);
    let carried = render_centre(&world)?;
    assert!(
        carried.distance(hand) < 0.003,
        "only the actual carry path should sweep the cushion: {carried:?} vs {hand:?}"
    );

    fixed_block(
        &mut world,
        3,
        (Vec3::new(-0.5, -0.75, -0.05), Vec3::new(0.5, 0.75, 0.05)),
        Vec3::new(0.0, 1.4, -1.1),
    )?;
    let moved = PlayerContext {
        eye: Vec3::new(0.0, 1.65, -0.22),
        feet: Vec3::new(0.0, 0.0, -0.22),
        ..player
    };
    for _ in 0_u8..24 {
        world.step(FIXED_STEP, moved, &[]);
    }
    let blocked = render_centre(&world)?;
    assert!(
        (-0.997..-0.9).contains(&blocked.z),
        "the actual cushion must stop against the wall before its leading face intersects: {blocked:?}"
    );
    assert!(
        world.throw(player.view),
        "swept nonoverlap still permits release"
    );
    Ok(())
}
