use super::{
    Barricades, Clearance, MountedBoard, RepairState, validate_character_capacity,
    validate_lan_character_capacity,
};
use crate::engine::{
    entities::EntityWorld,
    health::{HealthAction, HealthTarget},
    level::{
        LevelDef, WallAxis,
        zombie_horde::{BoardPose, Passage},
    },
    physics::{BodyMotion, FIXED_STEP, ItemPose, ItemWorld, PhysicsDef, PlayerContext, ShapeDef},
    render::MAX_CHARACTERS,
};
use crate::game::{CollisionWorld, Game, spawn_position};
use glam::{Quat, Vec3};

// A full authored scene can never free an actor slot. Check the player-model
// reservation and opt-in policy directly without loading or rendering assets.
#[test]
fn horde_admission_requires_one_slot_after_the_player() -> Result<(), String> {
    let mut level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"budget","name":"Budget",
        "spawn":{"x":2,"z":2},"rooms":[{"width":8,"depth":8}],
        "health":{"enabled":true},"game_mode":{"zombie_horde":{}}
    }"#,
    )
    .map_err(|error| error.to_string())?;
    validate_character_capacity(&level, MAX_CHARACTERS - 2)?;
    let Err(error) = validate_character_capacity(&level, MAX_CHARACTERS - 1) else {
        return Err("The player would claim the last slot".into());
    };
    assert!(error.contains("at least one zombie"), "{error}");
    validate_lan_character_capacity(&level, MAX_CHARACTERS - 3)?;
    let Err(lan_error) = validate_lan_character_capacity(&level, MAX_CHARACTERS - 2) else {
        return Err("LAN would have no character slot left for a zombie".into());
    };
    assert!(lan_error.contains("both LAN players"), "{lan_error}");
    level.game_mode = None;
    validate_character_capacity(&level, MAX_CHARACTERS)?;
    Ok(())
}

// A death retry owns a full world reset and restores a loose, held board and
// a prop that was moved into its slot. The live-only remount must refuse that
// pose. One tiny CPU room and two item bodies suffice.
#[test]
fn death_retry_restores_player_and_the_authored_physics_layout() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"retry","name":"Retry",
        "spawn":{"x":2,"z":2},"rooms":[{"width":8,"depth":8}],
        "health":{"enabled":true},"game_mode":{"zombie_horde":{}}
    }"#,
    )
    .map_err(|error| error.to_string())?;
    let mut game = Game::new(
        spawn_position(&level),
        0.0,
        CollisionWorld::from_level(&level),
    );
    game.entities_mut()
        .configure_horde(&level, std::collections::BTreeMap::new())?;
    let spawn = game.player_position;
    assert!(!game.retry_after_death()?);
    game.set_benchmark_player_position(spawn + Vec3::X, 0.0, 0.0);
    let initial_hp = game.player_health().current_hp();
    game.apply_health_action(
        &HealthTarget::Player,
        HealthAction::Damage { hp: initial_hp },
    )?;
    assert!(game.player_is_dead());
    assert_eq!(
        game.death_retry_prompt("E").as_deref(),
        Some("PRESS E TO RETRY HORDE")
    );

    let mut world = ItemWorld::default();
    let loose = PhysicsDef {
        motion: BodyMotion::Dynamic,
        pickup: true,
        ..PhysicsDef::default()
    };
    let bounds = (Vec3::splat(-0.15), Vec3::splat(0.15));
    let mount = ItemPose {
        position: Vec3::new(0.0, 0.9, 0.0),
        rotation: Quat::IDENTITY,
    };
    world.spawn_mounted_item(1, &loose, bounds, mount, 1.0)?;
    assert!(world.release_mounted_item(1, Vec3::ZERO));
    let held_pose = ItemPose {
        position: mount.position + Vec3::Z * 0.5,
        ..mount
    };
    assert!(world.set_fixture_pose(1, held_pose));
    let eye = Vec3::new(0.0, 0.9, 1.1);
    assert!(world.pickup(1, eye, Vec3::NEG_Z, 0.0));
    let authored = Vec3::new(1.4, 0.4, 0.0);
    world.spawn_authored_oriented(2, &loose, bounds, authored, Quat::IDENTITY, 1.0)?;
    assert!(world.set_fixture_pose(2, mount));
    assert!(world.reset_mounted_items().is_err());

    assert!(game.retry_after_death()?);
    assert_eq!(game.world_reset_count(), 1);
    assert_eq!(game.player_health().current_hp(), initial_hp);
    assert_eq!(game.player_position, spawn);
    assert!(!game.can_retry_after_death());
    assert_eq!(world.restore_authored_layout()?, Vec::<u64>::new());
    assert_eq!(world.held(), None);
    assert!(world.mounted_item_installed(1));
    assert_eq!(world.body_pose_velocity(1), Some((mount, Vec3::ZERO)));
    let (crate_pose, velocity) = world.body_pose_velocity(2).ok_or("Authored prop missing")?;
    assert_eq!(crate_pose.position, authored);
    assert_eq!(velocity, Vec3::ZERO);
    Ok(())
}

#[test]
fn release_retries_and_reset_restores_the_same_carryable_slot() -> Result<(), String> {
    let mut world = ItemWorld::default();
    let loose = PhysicsDef {
        motion: BodyMotion::Dynamic,
        pickup: true,
        ..PhysicsDef::default()
    };
    let bounds = (Vec3::new(-0.7, 0.0, -0.0225), Vec3::new(0.7, 0.16, 0.0225));
    let lower = MountedBoard {
        key: 20,
        installed_pose: BoardPose {
            position: [0.0, 0.8, 0.0],
            scale: 2.0,
            axis: WallAxis::X,
        },
        inward: Vec3::Z,
    };
    let upper = MountedBoard {
        key: 21,
        installed_pose: BoardPose {
            position: [0.0, 2.0, 0.0],
            ..lower.installed_pose
        },
        ..lower
    };
    for board in [lower, upper] {
        world.spawn_mounted_item(
            board.key,
            &loose,
            bounds,
            board.pose(),
            board.installed_pose.scale,
        )?;
    }
    let barricades = Barricades {
        entries: [("entry".into(), vec![lower, upper])].into(),
    };
    let passage = Passage {
        approach: Vec3::new(0.0, 0.0, -0.5),
        crossing_y: 0.4,
        landing: Vec3::new(0.0, 0.0, 0.5),
    };
    let clearance = |items: &ItemWorld| barricades.clearance(items, "entry", passage);
    let eye = Vec3::new(0.0, 1.0, 1.1);
    assert_eq!(clearance(&world), Clearance::Blocked { slot: 0 });
    assert_eq!(world.nearest_pickup(eye, Vec3::NEG_Z), None);

    let obstruction = 1;
    let obstruct = |items: &mut ItemWorld| {
        items.spawn(obstruction, &loose, bounds, lower.pose().position, 0.0, 1.0)
    };
    obstruct(&mut world)?;
    world.validate_installed_mount(lower.key)?;
    assert_eq!(barricades.release(&mut world, "entry", 0), None);
    assert_eq!(clearance(&world), Clearance::Blocked { slot: 0 });
    assert!(world.remove(obstruction));

    assert_eq!(barricades.release(&mut world, "entry", 0), Some(lower.key));
    assert_eq!(barricades.release(&mut world, "entry", 0), None);
    assert_eq!(clearance(&world), Clearance::Clear);
    assert_eq!(world.body_motion(upper.key), Some(BodyMotion::Fixed));
    let player = PlayerContext {
        half: 0.3,
        eye,
        feet: Vec3::new(0.0, -0.6, 1.1),
        height: 1.6,
        view: Vec3::NEG_Z,
        yaw: 0.0,
        active: true,
    };
    for _ in 0..10_u8 {
        world.step(FIXED_STEP, player, &[]);
    }
    let released = world
        .body_pose_velocity(lower.key)
        .ok_or("Released board missing")?;
    assert!(released.0.position.z > 0.01 && released.1.y < 0.0);
    assert_eq!(world.nearest_pickup(eye, Vec3::NEG_Z), Some(lower.key));
    assert!(world.pickup(lower.key, eye, Vec3::NEG_Z, 0.0));
    assert!(!world.remove_movable(lower.key));

    obstruct(&mut world)?;
    assert!(world.reset_mounted_items().is_err());
    assert_eq!(world.held(), Some(lower.key));
    assert_eq!(clearance(&world), Clearance::Clear);
    assert!(world.remove(obstruction));
    world.reset_mounted_items()?;
    assert_eq!(world.held(), None);
    assert_eq!(world.snapshots().len(), 2);
    assert_eq!(clearance(&world), Clearance::Blocked { slot: 0 });
    assert_eq!(world.nearest_pickup(eye, Vec3::NEG_Z), None);
    let (pose, velocity) = world
        .body_pose_velocity(lower.key)
        .ok_or("Reset board missing")?;
    assert!(pose.position.abs_diff_eq(lower.pose().position, 1.0e-6));
    assert!(velocity.abs_diff_eq(Vec3::ZERO, 1.0e-6));
    assert_eq!(barricades.release(&mut world, "entry", 0), Some(lower.key));
    Ok(())
}

#[test]
fn refused_repair_retains_ownership_until_the_original_mount_is_clear() -> Result<(), String> {
    let entities = EntityWorld::default();
    let mut world = ItemWorld::default();
    let board = MountedBoard {
        key: 20,
        installed_pose: BoardPose {
            position: [0.0, 0.8, 0.0],
            scale: 1.0,
            axis: WallAxis::Z,
        },
        inward: Vec3::X,
    };
    let loose = PhysicsDef {
        motion: BodyMotion::Dynamic,
        pickup: true,
        ..PhysicsDef::default()
    };
    let bounds = (Vec3::new(-0.7, 0.0, -0.0225), Vec3::new(0.7, 0.16, 0.0225));
    world.spawn_mounted_item(board.key, &loose, bounds, board.pose(), 1.0)?;
    let barricades = Barricades {
        entries: [("entry".into(), vec![board])].into(),
    };
    assert_eq!(barricades.release(&mut world, "entry", 0), Some(board.key));
    let loose_pose = ItemPose {
        position: Vec3::new(0.42, 0.80, 0.25),
        ..board.pose()
    };
    assert!(world.set_fixture_pose(board.key, loose_pose));
    let inside = PlayerContext {
        eye: Vec3::new(1.3, 0.88, 0.0),
        feet: Vec3::new(1.3, 0.0, 0.0),
        height: 1.0,
        half: 0.3,
        view: Vec3::NEG_X,
        yaw: 0.0,
        active: true,
    };
    world.sync_context(inside, &[]);
    assert!(world.pickup(board.key, inside.eye, inside.view, inside.yaw));
    let state = |items: &ItemWorld, player| {
        barricades
            .repair_target(items, &entities, player)
            .map(|target| target.state)
    };
    let at = |x, view| PlayerContext {
        eye: inside.eye.with_x(x),
        feet: inside.feet.with_x(x),
        view,
        ..inside
    };
    assert!(!barricades.repair(&mut world, &entities, inside, 999));
    for (player, expected) in [
        (at(-1.3, Vec3::X), Some(RepairState::Outside)),
        (at(0.1, inside.view), Some(RepairState::Obstructed)),
        (at(2.4, inside.view), None),
        (at(1.3, Vec3::NAN), None),
    ] {
        world.sync_context(player, &[]);
        assert_eq!(state(&world, player), expected);
        assert!(!barricades.repair(&mut world, &entities, player, board.key));
    }

    world.sync_context(inside, &[]);
    let ahead = Vec3::new(0.75, 0.88, 0.0);
    let blocked = Some(RepairState::Obstructed);
    let key = 1;
    for (position, motion, expected) in [
        (ahead, BodyMotion::Fixed, None),
        (ahead, BodyMotion::Dynamic, blocked),
        (ahead.with_z(0.16), BodyMotion::Dynamic, blocked),
        (Vec3::new(0.0, 0.88, 0.60), BodyMotion::Dynamic, blocked),
    ] {
        let obstruction = PhysicsDef {
            motion,
            shape: Some(ShapeDef::Sphere { radius: 0.10 }),
            ..PhysicsDef::default()
        };
        world.spawn(key, &obstruction, bounds, position, 0.0, 1.0)?;
        assert_eq!(state(&world, inside), expected, "{position} {motion:?}");
        assert!(!barricades.repair(&mut world, &entities, inside, board.key));
        assert!(world.remove(key));
    }
    assert_eq!(world.held(), Some(board.key));
    let (retained, _) = world
        .body_pose_velocity(board.key)
        .ok_or("Held body missing")?;
    assert!(retained.position.abs_diff_eq(loose_pose.position, 1.0e-6));
    assert_eq!(state(&world, inside), Some(RepairState::Ready));
    assert!(barricades.repair(&mut world, &entities, inside, board.key));
    assert_eq!(world.held(), None);
    assert_eq!(world.body_motion(board.key), Some(BodyMotion::Fixed));
    assert_eq!(world.snapshots().len(), 1);
    let (installed, velocity) = world.body_pose_velocity(board.key).ok_or("Mount missing")?;
    let original = board.pose();
    assert!(installed.position.abs_diff_eq(original.position, 1.0e-6));
    assert!(installed.rotation.abs_diff_eq(original.rotation, 1.0e-6));
    assert!(velocity.abs_diff_eq(Vec3::ZERO, 1.0e-6));
    assert_eq!(barricades.release(&mut world, "entry", 0), Some(board.key));
    Ok(())
}

#[test]
fn installed_mount_rejects_an_immutable_off_centre_intersection() -> Result<(), String> {
    let mut world = ItemWorld::default();
    let bounds = (Vec3::new(-0.7, 0.0, -0.025), Vec3::new(0.7, 0.16, 0.025));
    world.install_fixed_shape(
        &PhysicsDef {
            shape: Some(ShapeDef::Sphere { radius: 0.15 }),
            ..PhysicsDef::default()
        },
        bounds,
        Vec3::new(0.65, 0.75, 0.0),
        0.0,
        1.0,
    )?;
    world.spawn_mounted_item(
        20,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            ..PhysicsDef::default()
        },
        bounds,
        ItemPose {
            position: Vec3::new(0.0, 0.8, 0.0),
            rotation: Quat::IDENTITY,
        },
        1.0,
    )?;
    assert!(
        world
            .validate_installed_mount(20)
            .is_err_and(|problem| problem.contains("immutable collision"))
    );
    Ok(())
}
