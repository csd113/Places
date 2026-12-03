//! The live debris solver must report one floor cue and never offer a casing
//! as a pickup. One in-memory room and one rigid body require no asset or GPU.
use crate::engine::{
    level::LevelDef,
    physics::{
        FIXED_STEP, ImpactAudio, ItemWorld, MAX_BREAK_FRAGMENTS, MAX_PISTOL_CASINGS, PlayerContext,
    },
};
use glam::Vec3;

fn room() -> Result<LevelDef, String> {
    LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"pistol_casing","name":"Casing contact","spawn":{"x":1,"z":1},"rooms":[{"x":-3,"z":-3,"width":6,"depth":6,"height":3,"material":"home:hardwood_oak_01"}]}"#)
        .map_err(|error| error.to_string())
}

// A full casing pool must never take a slot from the existing fracture effect.
#[test]
fn pistol_casings_leave_the_fracture_reserve_intact() -> Result<(), String> {
    let mut world = ItemWorld::from_level(&room()?, &[]);
    let mut first = None;
    let empty: [u64; 0] = [];
    for _ in 0..MAX_PISTOL_CASINGS {
        assert_eq!(world.reserve_pistol_casing()?, empty);
        let key = world.next_fragment_key().ok_or("Missing casing slot")?;
        let _first = first.get_or_insert(key);
        world.spawn_pistol_fragment(key, Vec3::new(1.0, 0.75, 0.0), Vec3::Y)?;
    }
    assert_eq!(
        world.reserve_break_fragments(MAX_BREAK_FRAGMENTS)?,
        empty,
        "A full casing pool leaves all glass slots available",
    );
    let oldest = first.ok_or("Missing first casing")?;
    assert_eq!(world.reserve_pistol_casing()?, vec![oldest]);
    assert!(world.body_center(oldest).is_none());
    Ok(())
}

// The fallback must preserve real floor occlusion when the optional mesh
// index exceeds its size budget. The test only constructs one room.
#[test]
fn pistol_fallback_can_cut_a_ray_at_the_floor() -> Result<(), String> {
    let mut world = ItemWorld::from_level(&room()?, &[]);
    let range = world.pistol_architecture_reach(Vec3::new(1.0, 1.0, 0.0), Vec3::NEG_Y, 4.0);
    assert!((0.98..=1.02).contains(&range), "floor hit at {range}");
    Ok(())
}

#[test]
fn pistol_casing_lands_once_and_is_never_a_pickup() -> Result<(), String> {
    let level = room()?;
    let mut world = ItemWorld::from_level(&level, &[]);
    assert!(
        world.reserve_pistol_casing()?.is_empty(),
        "The first casing initializes an empty solver"
    );
    let key = world
        .next_fragment_key()
        .ok_or("Casing requires a debris slot")?;
    let position = Vec3::new(1.0, 0.75, 0.0);
    world.spawn_pistol_fragment(key, position, Vec3::new(0.3, 0.35, 0.0))?;
    assert_eq!(
        world.nearest_pickup(Vec3::new(0.0, 0.75, 0.0), Vec3::X),
        None,
        "The casing cannot become a carried item"
    );
    let player = PlayerContext {
        eye: Vec3::new(0.0, 1.6, 0.0),
        feet: Vec3::ZERO,
        height: 1.8,
        half: 0.3,
        view: Vec3::X,
        yaw: 0.0,
        active: false,
    };
    let mut audible = 0_u8;
    for _ in 0..180_u16 {
        world.step(FIXED_STEP, player, &[]);
        world.drain_impact_audio(|impact, route| {
            if impact.key == key {
                assert_eq!(
                    route,
                    ImpactAudio::PistolCasing,
                    "Casing uses its own cue instead of a generic collision"
                );
                audible = audible.saturating_add(1);
            }
        });
    }
    let landed = world.body_center(key).ok_or("Casing disappeared")?;
    assert!(
        (-0.025..0.06).contains(&landed.y),
        "Casing reached the floor at {landed:?}"
    );
    assert_eq!(audible, 1, "Only the first landing emits a cue");
    assert_eq!(
        world.retire_pistol_casings(),
        vec![key],
        "Reset retires the exact casing"
    );
    assert!(
        world.body_center(key).is_none(),
        "No collider survives reset"
    );
    Ok(())
}
