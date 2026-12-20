//! Replay the same turn with the shipped cuboid and fitted convex pickup.

use std::f32::consts::{FRAC_PI_2, TAU};

use glam::Vec3;

use super::physics_clock::{body, standing_player};
use crate::engine::assets::AssetCatalog;
use crate::engine::interact::view_direction;
use crate::engine::physics::{
    BodyMotion, FIXED_STEP, HOLD_DISTANCE, ItemWorld, PhysicsDef, PlayerContext,
};
use crate::engine::props::{PropAssets, rigid_model_bounds};

fn facing(yaw: f32) -> PlayerContext {
    PlayerContext {
        yaw,
        view: view_direction(yaw, 0.0),
        ..standing_player(Vec3::ZERO, 1.6)
    }
}

#[test]
fn fast_turn_tracks_the_hand_for_weight_and_cushion() -> Result<(), String> {
    let catalog = AssetCatalog::load_default();
    let mut assets = PropAssets::load_default();
    for id in ["laboratory:weighted_cube", "home:cushion"] {
        let profile = catalog
            .get(id)
            .and_then(|entry| entry.physics.as_ref())
            .ok_or("missing pickup profile")?;
        let (min, max) = rigid_model_bounds(&mut assets, &catalog, id)?;
        let bounds = (Vec3::from_array(min), Vec3::from_array(max));
        let offset = bounds.0.lerp(bounds.1, 0.5);
        let player = facing(0.0);
        let start = player.eye + player.view * 1.35;
        let mut world = ItemWorld::default();
        world.spawn_authored(1, profile, bounds, start - offset, 0.0, 1.0)?;
        world.sync_context(player, &[]);
        assert!(world.pickup(1, player.eye, player.view, player.yaw), "{id}");
        world.step(FIXED_STEP, facing(0.1), &[]);
        let first = world.body_center(1).ok_or("missing pickup")?;
        assert!(
            (first.distance(start) / FIXED_STEP - 4.0).abs() < 0.01,
            "{id} accelerated during pickup"
        );
        for _ in 0_u8..20 {
            world.step(FIXED_STEP, player, &[]);
        }

        // 90 degrees in 250 ms needs 5.34 m/s. Cover both multiple solver
        // ticks per frame and the swept previews between ticks.
        for (frames, from, to) in [(15_u8, 0.0, FRAC_PI_2), (60, FRAC_PI_2, 0.0)] {
            let delta = 0.25 / f32::from(frames);
            let mut worst = 0.0_f32;
            for frame in 1..=frames {
                let yaw = (to - from).mul_add(f32::from(frame) / f32::from(frames), from);
                let aim = facing(yaw);
                world.step(delta, aim, &[]);
                let pose = body(&world, 1)?.render_pose;
                let visible = pose.position + pose.rotation.mul_vec3(offset);
                worst = worst.max(visible.distance(aim.eye + aim.view * HOLD_DISTANCE));
            }
            assert!(worst < 0.002, "{id}, {frames} frames, peak error {worst} m");
        }

        let before = world.body_center(1).ok_or("missing held centre")?;
        let rotation = body(&world, 1)?.pose.rotation;
        world.step(FIXED_STEP, facing(0.2), &[]);
        let after = world.body_center(1).ok_or("lost held centre")?;
        let angle = body(&world, 1)?.pose.rotation.angle_between(rotation);
        assert!(
            (after.distance(before) / FIXED_STEP - 7.0).abs() < 0.01,
            "{id} turn speed"
        );
        assert!(
            (angle / FIXED_STEP - 8.0).abs() < 0.01,
            "{id} rotation {angle}"
        );
        assert!(world.drop(), "{id} can be released during a fast turn");
        let released = body(&world, 1)?;
        assert_eq!(
            released.linear_velocity,
            Vec3::ZERO,
            "{id} inherited hand speed"
        );
        assert!(
            (released.angular_velocity.length() - 3.0).abs() < 0.001,
            "{id} release spin"
        );
    }
    Ok(())
}

#[test]
fn fast_turn_keeps_normal_contact_speed_and_pushes_only_loose_bodies() -> Result<(), String> {
    let player = facing(0.0);
    let start = player.eye + player.view * HOLD_DISTANCE;
    let half = Vec3::splat(0.1);
    for motion in [BodyMotion::Fixed, BodyMotion::Dynamic] {
        let mut world = ItemWorld::default();
        let held = PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            ..PhysicsDef::default()
        };
        world.spawn(1, &held, (-half, half), start, 0.0, 1.0)?;
        world.sync_context(player, &[]);
        assert!(
            world.pickup(1, player.eye, player.view, player.yaw),
            "grab the box"
        );
        world.step(FIXED_STEP, player, &[]);

        let shift = Vec3::X * 0.12;
        let moved = PlayerContext {
            eye: player.eye + shift,
            feet: player.feet + shift,
            yaw: TAU,
            ..player
        };
        world.step(FIXED_STEP, moved, &[]);
        let translated = world.body_center(1).ok_or("lost translated prop")?;
        assert!(
            (translated.distance(start) / FIXED_STEP - 4.0).abs() < 0.01,
            "straight movement must retain ordinary pursuit across a yaw wrap"
        );
        world.step(FIXED_STEP, player, &[]);

        // The 50 mm gap admits a normal step, but not a boosted one.
        let obstacle = start + Vec3::X * 0.25;
        world.spawn(
            2,
            &PhysicsDef {
                motion,
                ..PhysicsDef::default()
            },
            (-half, half),
            obstacle,
            0.0,
            1.0,
        )?;
        let turned = facing(0.15);
        world.step(FIXED_STEP, turned, &[]);
        let first = world.body_center(1).ok_or("missing carried box")?;
        assert!(
            (first.distance(start) / FIXED_STEP - 4.0).abs() < 0.01,
            "{motion:?} contact was accelerated"
        );
        for _ in 0_u8..5 {
            world.step(FIXED_STEP, turned, &[]);
            if motion == BodyMotion::Fixed {
                let (_, max) = world.body_bounds(1).ok_or("missing bounds")?;
                assert!(
                    max.x < obstacle.x - half.x,
                    "rotating corner crossed the wall"
                );
            }
        }
        if motion == BodyMotion::Dynamic {
            assert!(
                body(&world, 2)?.pose.position.x > obstacle.x,
                "normal push was lost"
            );
        }
    }
    Ok(())
}
