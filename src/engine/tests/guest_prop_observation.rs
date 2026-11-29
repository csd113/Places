//! One released body in a flat room verifies the live item-52 sensing seam
//! without a solver step, rendering, map build, or actor patrol.
use super::{PropScene, Scene};
use crate::engine::entities::EntityWorld;
use crate::engine::level::LevelDef;
use crate::engine::physics::{BodyMotion, ItemWorld, PhysicsDef};
use glam::Vec3;

#[test]
fn compact_throw_still_reflects_for_tall_guest_and_rejects_stale_release() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"guest_reflection","name":"Guest reflection",
          "spawn":{"x":0,"z":0},"rooms":[{"x":-2,"z":-2,"width":4,"depth":4,"height":4}],
          "props":[{"id":"guest","model":"tall-guest","x":-1,"z":-1,"solid":false,"tall_guest":{}},
                   {"id":"puck","model":"core:rubber_duck","x":0,"z":0}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let mut entities = EntityWorld::from_level(&level);
    assert_eq!(
        entities.guests.len(),
        1,
        "the native Tall Guest must be live"
    );
    let puck = entities.handle_of("puck").ok_or("missing prop identity")?;
    let mut physics = ItemWorld::from_level(&level, &[]);
    physics.set_capture_trigger_paths(entities.needs_item_trigger_paths(["puck"]));
    assert!(
        !physics.captures_trigger_paths(),
        "no item-aware volume in this room"
    );
    let centre = Vec3::new(0.0, 1.0, 0.0);
    let eye = Vec3::new(0.0, 1.0, 1.0);
    physics.spawn(
        17,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            ..PhysicsDef::default()
        },
        (Vec3::splat(-0.15), Vec3::splat(0.15)),
        centre,
        0.0,
        1.0,
    )?;
    let release = |world: &mut ItemWorld| -> Result<_, String> {
        assert!(
            world.pickup(17, eye, Vec3::NEG_Z, 0.0),
            "the puck must be picked up"
        );
        assert!(world.throw(Vec3::NEG_Z), "the puck must be thrown");
        world
            .physical_bodies()
            .next()
            .ok_or_else(|| "missing current body".into())
    };
    let first = release(&mut physics)?.release.ok_or("first release")?;
    let body = release(&mut physics)?;
    let latest = body.release.ok_or("latest release")?;
    assert_ne!(first, latest, "successive throws must differ by generation");
    entities.observe_physical_bodies(physics.physical_bodies().map(|item| (item, "puck")));
    assert!(
        entities.ai_physical.contains_key(&puck),
        "observation is joined to the live handle"
    );
    let solids = [body.current_bounds];
    let scene = PropScene {
        prey_leaf_start: 0,
        prey: &[],
        items: &entities.ai_physical,
        layout: &entities.guest_acoustics,
        ambient: &[],
        doors: &entities.doors,
        leaves: &[],
        solids: &solids,
    };
    assert!(
        scene.reflect(first, eye, Vec3::NEG_Z).is_none(),
        "stale first throw must not reflect"
    );
    let reflection = scene
        .reflect(latest, eye, Vec3::NEG_Z)
        .ok_or("latest throw was not visible through its own exact bound")?;
    assert_eq!(
        reflection.point, centre,
        "reflection uses the actual shape centre"
    );
    assert!(!reflection.sleeping, "live released body remains awake");
    Ok(())
}
