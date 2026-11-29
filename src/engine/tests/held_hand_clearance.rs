//! A cushion and one fixed block distinguish a clear carry path from a query
//! that treats the cushion as if it had to pass through the camera. A second
//! block checks the true swept obstruction. No assets, bake or GPU required.

use glam::Vec3;

use crate::engine::physics::{
    BodyMotion, FIXED_STEP, HOLD_DISTANCE, ItemWorld, PhysicsDef, PlayerContext, ShapeDef,
};

fn fixed_block(
    items: &mut ItemWorld,
    key: u64,
    block_bounds: (Vec3, Vec3),
    centre: Vec3,
) -> Result<(), String> {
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
}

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

    // The near-hand fixture has a 28 mm core gap along Z, but projects less
    // than the cushion's bounding radius away from the hand on the view ray.
    assert!(world.remove(2), "retire the first overhang");
    fixed_block(
        &mut world,
        2,
        (Vec3::new(-0.2, -0.1, -0.006), Vec3::new(0.2, 0.1, 0.006)),
        Vec3::new(0.0, 1.905, -0.7585),
    )?;
    for _ in 0_u8..24 {
        world.step(FIXED_STEP, player, &[]);
    }
    let near_hand = render_centre(&world)?;
    assert!(
        near_hand.distance(hand) < 0.003,
        "a near-hand overhang that touches neither the reach ray nor the item cannot move it: {near_hand:?}"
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

// A thin pole and one fixed tick distinguish the real swept camera clearance
// from a bounding sphere that wraps across the camera. No assets or bake.
#[test]
fn long_pole_takes_the_direct_path_beside_the_camera() -> Result<(), String> {
    let mut world = ItemWorld::default();
    let centre = Vec3::new(0.62, 1.65, 0.55);
    let eye = Vec3::new(0.0, 1.65, 0.0);
    let aim = (centre - eye).normalize();
    let initial = PlayerContext {
        half: 0.4,
        feet: Vec3::ZERO,
        eye,
        height: 1.8,
        view: aim,
        yaw: aim.x.atan2(-aim.z),
        active: true,
    };
    let half = Vec3::new(0.02, 0.75, 0.02);
    world.spawn_authored(
        1,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            shape: Some(ShapeDef::Cuboid {
                half_extents: half.to_array(),
            }),
            pickup: true,
            ..PhysicsDef::default()
        },
        (-half, half),
        centre,
        0.0,
        1.0,
    )?;
    world.sync_context(initial, &[]);
    assert!(
        world.pickup(1, eye, aim, initial.yaw),
        "the pole is in unobstructed reach"
    );
    let view = Vec3::new(1.0, 0.0, -1.0).normalize();
    let turned = PlayerContext {
        view,
        yaw: std::f32::consts::FRAC_PI_4,
        ..initial
    };
    let hand = eye + view * HOLD_DISTANCE.max(half.length() + 0.45);
    world.step(FIXED_STEP, turned, &[]);
    let moved = world.body_center(1).ok_or("lost pole")? - centre;
    assert!(
        moved.length() > 0.02 && moved.normalize().dot((hand - centre).normalize()) > 0.99,
        "the pole clears both the player hull and camera and must head straight for the hand: {moved:?}"
    );
    Ok(())
}

// A V-shaped sign and a rear wall reproduce the native pickup at the end of
// an aisle. The steep aim needs a shoulder route, but levelling the view
// opens a nearer orbit to the hand. No map, assets, or GPU are needed.
#[test]
fn levelling_the_view_releases_the_sign_from_its_pickup_detour() -> Result<(), String> {
    let mut world = ItemWorld::default();
    let half = Vec3::new(0.1525, 0.3052, 0.173_145);
    let base = Vec3::new(2.15, 0.0, 3.0);
    let eye = Vec3::new(2.0, 1.6, 3.8);
    let aim = (base + Vec3::Y * half.y - eye).normalize();
    let looking_down = PlayerContext {
        half: 0.4,
        feet: eye.with_y(0.0),
        eye,
        height: 1.8,
        view: aim,
        yaw: aim.x.atan2(-aim.z),
        active: true,
    };
    let mut points = Vec::new();
    for x in [-half.x, half.x] {
        points.extend([
            [x, -half.y, -half.z],
            [x, -half.y, half.z],
            [x, half.y, 0.0],
        ]);
    }
    world.spawn_authored(
        1,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            shape: Some(ShapeDef::ConvexHull { points }),
            pickup: true,
            ..PhysicsDef::default()
        },
        (
            Vec3::new(-half.x, 0.0, -half.z),
            Vec3::new(half.x, 0.6104, half.z),
        ),
        base,
        0.0,
        1.0,
    )?;
    fixed_block(
        &mut world,
        2,
        (Vec3::new(-2.0, -1.4, -0.1), Vec3::new(2.0, 1.4, 0.1)),
        Vec3::new(2.0, 1.4, 4.3),
    )?;
    world.sync_context(looking_down, &[]);
    assert!(
        world.pickup(1, eye, aim, looking_down.yaw),
        "the sign must start as a genuine steep pickup"
    );
    for _ in 0_u8..65 {
        world.step(FIXED_STEP, looking_down, &[]);
    }
    let level_view = PlayerContext {
        view: Vec3::NEG_Z,
        yaw: 0.0,
        ..looking_down
    };
    for _ in 0_u8..100 {
        world.step(FIXED_STEP, level_view, &[]);
    }
    let held = world.body_center(1).ok_or("lost sign")?;
    let hand = eye + Vec3::NEG_Z * HOLD_DISTANCE.max(half.length() + 0.45);
    assert!(
        held.distance(hand) < 0.01,
        "the raised aim must recover its clear hand without the player moving: {held:?} vs {hand:?}"
    );
    Ok(())
}
