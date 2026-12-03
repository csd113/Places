//! One floor and one sphere protect release at ordinary resting contact.
//! Pickup followed by immediate set-down must not be rejected as penetration;
//! a genuine overlapping player must still refuse release. No assets or GPU.

use crate::engine::level::LevelDef;
use crate::engine::physics::{
    BodyMotion, ItemPose, ItemWorld, PhysicsDef, PlayerContext, ShapeDef,
};
use glam::{Quat, Vec3};

fn release_room() -> Result<LevelDef, String> {
    LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"release","name":"Release","spawn":{"x":0,"z":0},"rooms":[{"x":-2,"z":-2,"width":4,"depth":4}]}"#).map_err(|error| error.to_string())
}

#[test]
fn resting_contact_allows_release_but_player_penetration_retains_ownership() -> Result<(), String> {
    let level = release_room()?;
    let mut world = ItemWorld::from_level(&level, &[]);
    world.spawn_authored(
        1,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            shape: Some(ShapeDef::Sphere { radius: 0.1 }),
            ..PhysicsDef::default()
        },
        (Vec3::new(-0.1, 0.0, -0.1), Vec3::new(0.1, 0.2, 0.1)),
        Vec3::new(0.0, -0.00001, -1.0),
        0.0,
        1.0,
    )?;
    let player = PlayerContext {
        half: crate::engine::collision::PLAYER_RADIUS,
        eye: Vec3::new(0.0, 1.6, 0.0),
        feet: Vec3::ZERO,
        height: 1.8,
        view: Vec3::new(0.0, -1.5, -1.0).normalize(),
        yaw: 0.0,
        active: true,
    };
    world.sync_context(player, &[]);
    assert!(
        world.pickup(1, player.eye, player.view, 0.0),
        "floor item is reachable"
    );
    assert!(
        world.can_drop(),
        "solver-scale resting contact is a valid release pose"
    );
    world.sync_context(
        PlayerContext {
            eye: Vec3::new(0.0, 1.6, -1.0),
            feet: Vec3::new(0.0, 0.0, -1.0),
            ..player
        },
        &[],
    );
    assert!(!world.drop(), "real body penetration must remain blocked");
    assert_eq!(world.held(), Some(1), "a blocked drop retains custody");
    world.sync_context(player, &[]);
    assert!(
        world.drop(),
        "retry after separation succeeds at resting contact"
    );
    assert!(
        world.held().is_none(),
        "one successful release clears custody"
    );
    Ok(())
}

// A held item has no body to query. One tiny room and one fixed shelf protect
// the release frame from an air drop or snapping to an out-of-reach support.
#[test]
fn npc_transfer_finds_actual_floor_and_shelf_contact() -> Result<(), String> {
    let mut world = ItemWorld::from_level(&release_room()?, &[]);
    let item = PhysicsDef {
        motion: BodyMotion::Dynamic,
        ..PhysicsDef::default()
    };
    let bounds = (Vec3::new(-0.04, 0.0, -0.18), Vec3::new(0.04, 0.06, 0.18));
    world.spawn_authored(1, &item, bounds, Vec3::new(1.0, 0.0, 1.0), 0.0, 1.0)?;
    assert!(world.remove_movable(1));
    world.install_fixed_shape(
        &PhysicsDef {
            motion: BodyMotion::Fixed,
            shape: Some(ShapeDef::Cuboid {
                half_extents: [0.4, 0.025, 0.3],
            }),
            ..PhysicsDef::default()
        },
        (Vec3::new(-0.4, -0.025, -0.3), Vec3::new(0.4, 0.025, 0.3)),
        Vec3::new(0.7, 0.475, 0.0),
        0.0,
        1.0,
    )?;
    let rotation = Quat::from_rotation_y(1.1);
    for (x, y, support) in [(-0.7, 0.04, 0.0), (0.7, 0.54, 0.5)] {
        let pose = world
            .transferred_support_pose(
                &item,
                bounds,
                1.0,
                ItemPose {
                    position: Vec3::new(x, y, 0.0),
                    rotation,
                },
            )
            .ok_or("missing near support")?;
        assert!((pose.position.y - support).abs() < 0.002);
        assert!(pose.rotation.abs_diff_eq(rotation, 0.0001));
        assert!(
            world
                .transferred_support_pose(
                    &item,
                    bounds,
                    1.0,
                    ItemPose {
                        position: Vec3::new(x, 0.8, 0.0),
                        rotation
                    },
                )
                .is_none()
        );
    }
    assert!(
        !world.contains_body(1),
        "support query cannot transfer ownership"
    );
    Ok(())
}
