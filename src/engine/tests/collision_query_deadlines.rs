//! Exact rays at query deadlines catch stale BVH leaves even when the body's
//! own pose is already correct. Two small in-memory worlds need no map bake.

use super::{ItemPose, ItemWorld, PlayerContext, query_filter, vector};
use crate::engine::collision::DoorCollider;
use crate::engine::physics::{BodyMotion, FIXED_STEP, PhysicsDef, ShapeDef};
use glam::{Quat, Vec3};
use rapier3d::prelude::{ColliderHandle, Ray};

fn player() -> PlayerContext {
    PlayerContext {
        feet: Vec3::ZERO,
        eye: Vec3::new(0.0, 1.6, 0.0),
        height: 1.8,
        half: 0.3,
        active: true,
        view: Vec3::NEG_Z,
        yaw: 0.0,
    }
}

fn hits(world: &ItemWorld, collider: ColliderHandle, origin: Vec3) -> bool {
    world.runtime.as_ref().is_some_and(|runtime| {
        let only =
            |handle, shape: &rapier3d::prelude::Collider| handle == collider && shape.is_enabled();
        let ray = Ray::new(vector(origin), vector(Vec3::NEG_Z));
        runtime
            .world
            .cast_ray(&ray, 6.0, true, query_filter().predicate(&only))
            .is_some()
    })
}

fn proxy(world: &ItemWorld, index: usize) -> Option<ColliderHandle> {
    let runtime = world.runtime.as_ref()?;
    let &(body, _) = runtime.doors.get(index)?;
    runtime.world.bodies.get(body)?.colliders().first().copied()
}

fn mechanism_world(standing: PlayerContext, doors: &[DoorCollider]) -> Result<ItemWorld, String> {
    let mut world = ItemWorld::default();
    world.sync_context(standing, doors);
    let bounds = (Vec3::splat(-0.1), Vec3::splat(0.1));
    world.spawn(
        1,
        &PhysicsDef {
            motion: BodyMotion::Kinematic,
            shape: Some(ShapeDef::Sphere { radius: 0.1 }),
            ..PhysicsDef::default()
        },
        bounds,
        Vec3::new(16.0, 1.0, -2.0),
        0.0,
        1.0,
    )?;
    assert!(
        world
            .first_body_hit(Vec3::new(16.0, 1.0, 0.0), Vec3::NEG_Z, 4.0)
            .is_some(),
        "new item must be queryable without a solve"
    );
    Ok(world)
}

#[test]
fn queries_publish_player_stance_and_proxy_motion_at_existing_deadlines() -> Result<(), String> {
    let standing = player();
    let closed = DoorCollider::from_pose([4.0, 0.0, -2.0], [1.0, 0.0], 2.0, 0.1, 2.0);
    let npc = DoorCollider {
        npc_body: true,
        ..DoorCollider::from_pose([9.0, 0.0, -2.0], [1.0, 0.0], 1.0, 0.6, 1.8)
    };
    let mut world = mechanism_world(standing, &[closed, npc])?;
    let player_collider = world
        .runtime
        .as_ref()
        .ok_or("Missing runtime")?
        .player_collider;
    let door_collider = proxy(&world, 0).ok_or("Missing door proxy")?;
    let npc_collider = proxy(&world, 1).ok_or("Missing NPC proxy")?;
    let standing_ray = Vec3::new(0.0, 1.6, 2.0);
    for (collider, ray, name) in [
        (player_collider, standing_ray, "player"),
        (door_collider, Vec3::new(5.0, 1.0, 0.0), "door"),
        (npc_collider, Vec3::new(9.5, 1.0, 0.0), "NPC proxy"),
    ] {
        assert!(hits(&world, collider, ray), "new {name} must be registered");
    }

    let stance = PlayerContext {
        height: 0.95,
        eye: Vec3::new(0.0, 0.8, 0.0),
        ..standing
    };
    let turned = DoorCollider {
        dir_x: 0.0,
        dir_z: 1.0,
        ..closed
    };
    let moved_npc = DoorCollider {
        hinge_x: 12.0,
        ..npc
    };
    world.sync_context(stance, &[turned, moved_npc]);
    assert!(
        !hits(&world, player_collider, standing_ray),
        "crouch removes the upper hull"
    );
    assert!(
        hits(&world, player_collider, Vec3::new(0.0, 0.8, 2.0)),
        "crouch retains the lower hull"
    );
    assert!(
        !hits(&world, door_collider, Vec3::new(5.0, 1.0, 0.0)),
        "turned door vacates old bounds"
    );
    assert!(
        hits(&world, npc_collider, Vec3::new(12.5, 1.0, 0.0)),
        "moved NPC is visible before any solve"
    );
    let disabled = PlayerContext {
        active: false,
        ..stance
    };
    world.step(FIXED_STEP, disabled, &[turned, moved_npc]);
    assert!(
        !hits(&world, player_collider, Vec3::new(0.0, 0.8, 2.0)),
        "inactive player does not block rays"
    );
    let reenabled = PlayerContext {
        feet: Vec3::X * 3.0,
        eye: Vec3::new(3.0, 0.8, 0.0),
        ..stance
    };
    world.sync_context(reenabled, &[turned, moved_npc]);
    assert!(
        hits(&world, player_collider, Vec3::new(3.0, 0.8, 2.0)),
        "re-enabled player needs current bounds before the next solve"
    );

    check_solved_proxies(&mut world, reenabled, closed, door_collider, moved_npc);
    Ok(())
}

fn check_solved_proxies(
    world: &mut ItemWorld,
    reenabled: PlayerContext,
    closed: DoorCollider,
    door_collider: ColliderHandle,
    moved_npc: DoorCollider,
) {
    let target = ItemPose {
        position: Vec3::new(20.0, 1.0, -2.0),
        rotation: Quat::IDENTITY,
    };
    assert!(
        world.set_kinematic_pose(1, target),
        "assign mechanism target"
    );
    let arriving_door = DoorCollider {
        hinge_x: 6.0,
        ..closed
    };
    world.step(FIXED_STEP, reenabled, &[arriving_door, moved_npc]);
    assert!(
        hits(world, door_collider, Vec3::new(7.0, 1.0, 0.0)),
        "solved door blocks at its new location"
    );
    assert_eq!(
        world
            .first_body_hit(Vec3::new(20.0, 1.0, 0.0), Vec3::NEG_Z, 4.0)
            .map(|(key, _)| key),
        Some(1),
        "solved mechanism publishes its new broad-phase bounds in the same step"
    );
    assert!(
        world
            .first_body_hit(Vec3::new(16.0, 1.0, 0.0), Vec3::NEG_Z, 4.0)
            .is_none(),
        "solved mechanism leaves its old bounds"
    );
}

#[test]
fn reset_and_fractional_carry_publish_bounds_without_waiting_for_a_solve() -> Result<(), String> {
    let mut world = ItemWorld::default();
    let context = player();
    let pos = Vec3::new(0.0, 1.6, -0.8);
    world.sync_context(context, &[]);
    world.spawn_authored(
        1,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            reset_group: Some("query_fixture".into()),
            shape: Some(ShapeDef::Sphere { radius: 0.02 }),
            ..PhysicsDef::default()
        },
        (Vec3::splat(-0.02), Vec3::splat(0.02)),
        pos,
        0.0,
        1.0,
    )?;
    let (body, collider) = {
        let runtime = world.runtime.as_mut().ok_or("Missing runtime")?;
        let entry = runtime.entries.get_mut(&1).ok_or("Missing item")?;
        entry.recovery.suspended = true;
        (entry.body, entry.collider)
    };
    {
        let runtime = world.runtime.as_mut().ok_or("Missing runtime")?;
        runtime
            .world
            .bodies
            .get_mut(body)
            .ok_or("Missing body")?
            .set_enabled(false);
        runtime
            .world
            .colliders
            .get_mut(collider)
            .ok_or("Missing collider")?
            .set_enabled(false);
    }
    world.step_once(context, &[])?;
    assert_eq!(
        world.nearest_pickup(context.eye, context.view),
        None,
        "suspended item must not be queryable"
    );
    let reset = world.reset_group("query_fixture")?;
    assert_eq!(
        reset.reset_count, 1,
        "reset restores just the suspended fixture"
    );
    assert_eq!(
        world.nearest_pickup(context.eye, context.view),
        Some(1),
        "reset re-enables the item in the query tree immediately"
    );

    world.resume();
    assert!(
        world.pickup(1, context.eye, context.view, context.yaw),
        "acquire the restored item"
    );
    let sideways = PlayerContext {
        feet: Vec3::X,
        eye: context.eye + Vec3::X,
        ..context
    };
    world.step(FIXED_STEP * 0.8, sideways, &[]);
    assert_eq!(world.stats().substeps, 0, "only a carry preview should run");
    let preview = world
        .snapshots()
        .first()
        .ok_or("Missing preview pose")?
        .pose;
    assert!(
        preview.position.x > 0.02,
        "preview must actually move the carried item"
    );
    assert!(
        hits(&world, collider, preview.position + Vec3::Z),
        "the carry preview meets a ray at its live position"
    );
    assert!(
        !hits(&world, collider, pos + Vec3::Z),
        "the carried shape leaves the old ray"
    );
    world.step(FIXED_STEP, sideways, &[]);
    let solved = world.snapshots().first().ok_or("Missing solved pose")?.pose;
    assert_ne!(
        solved, preview,
        "the next tick consumes the preview and advances the carried body"
    );
    assert!(
        hits(&world, collider, solved.position + Vec3::Z),
        "the post-solve query finds the now-current carry pose"
    );
    Ok(())
}
