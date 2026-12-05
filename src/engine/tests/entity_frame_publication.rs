//! A retained batch must carry all final poses and visuals even when one
//! controller changes only its cue. One room, one rig, no navigation or bake.
use crate::engine::collision_index::CollisionIndex;
use crate::engine::entities::{EntityWorld, WorldContext};
use crate::engine::entity::{EntityFrame, PoseCue, RouteWorld};
use crate::engine::level::{LevelDef, WalkableFloor};
use glam::Vec3;

fn context<'a>(floor: &'a WalkableFloor, index: &'a CollisionIndex) -> WorldContext<'a> {
    let feet = Vec3::new(2.0, 0.0, 2.0);
    WorldContext {
        delta_seconds: 0.05,
        player_walk_speed: 3.75,
        feet_from: feet,
        feet,
        eye: Vec3::new(feet.x, 1.6, feet.z),
        body_height: 1.8,
        body_half: 0.2,
        form_model: None,
        walls: &[],
        index,
        floor,
        nav: None,
    }
}

fn frame<'a>(frames: &'a [EntityFrame], id: &str) -> Result<&'a EntityFrame, String> {
    frames
        .iter()
        .find(|frame| frame.instance_id == id)
        .ok_or_else(|| format!("missing frame for {id}"))
}

#[test]
fn combined_tick_publishes_final_creature_route_and_fade_state() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{
            "schema": "places-level", "format_version": 1, "id": "frame_publication",
            "name": "Frame publication", "spawn": {"x": 2, "z": 2},
            "rooms": [{"x": 0, "z": 0, "width": 12, "depth": 9, "height": 4}],
            "props": [
                {"id": "prey", "model": "feltling", "x": 7, "z": 3,
                 "feltling": {"mode": "wait"}},
                {"id": "route", "model": "feltling", "x": 3, "z": 4,
                 "components": [
                     {"component": "fade", "near_radius": 3, "far_radius": 4,
                      "fade_out_seconds": 0.5},
                     {"component": "glow", "color": [0.3, 0.4, 0.5]}
                 ]},
                {"id": "cycle", "model": "feltling", "x": 9, "z": 5,
                 "components": [
                     {"component": "fade", "period_seconds": 0.7, "phase": 0.0}
                 ]}
            ],
            "routes": [{"id": "route", "steps": [
                {"step": "wait", "seconds": 0.08},
                {"step": "play", "clip": "Idle_A", "loop": true, "seconds": 0.08},
                {"step": "move_to", "x": 4, "z": 4, "speed": 0.6}
            ]}]
        }"#,
    )
    .map_err(|error| error.to_string())?;
    let floor = WalkableFloor::from_level(&level);
    let index = CollisionIndex::empty();
    let routes = RouteWorld {
        walls: &[],
        floor: &floor,
        index: &index,
    };
    let ctx = context(&floor, &index);
    let mut world = EntityWorld::from_level(&level);
    let authored = world.entity_frames().to_vec();
    let mut saw_still_pose_change = false;
    let mut saw_motion = false;
    for _ in 0_u8..10 {
        let tick = world.tick_with_routes(&ctx, &routes, None, None);
        assert!(
            !tick.player_reset,
            "the unbound fixture should never request a reset"
        );
        let retained = world.entity_frames().to_vec();
        world.rebuild_entity_frames();
        assert_eq!(retained, world.entity_frames());
        let route = world.route_state("route").ok_or("missing route")?;
        saw_still_pose_change |= route.position.x.to_bits() == 3.0_f32.to_bits()
            && matches!(
                route.cue,
                PoseCue::Clip {
                    name: _,
                    once: _,
                    paused: _
                }
            );
        saw_motion |= route.position.x > 3.0;
    }
    assert!(
        saw_still_pose_change && saw_motion,
        "exercise a stationary cue change before walking"
    );
    for id in ["prey", "route", "cycle"] {
        let initial = frame(&authored, id)?;
        let current = frame(world.entity_frames(), id)?;
        assert_ne!(initial, current, "{id} should have published a change");
        if id == "route" {
            assert!(
                initial.opacity > current.opacity,
                "proximity fade should advance"
            );
            assert_eq!(initial.glow, current.glow);
            assert!(
                current.glow.is_some(),
                "fade must retain the attached light cue"
            );
        }
    }
    Ok(())
}

// Losing the last consumer-visible component must invalidate a retained list
// even if the Feltling is disabled and a route is only waiting.
#[test]
fn waiting_frames_refresh_after_external_route_edit_and_lifetime_despawn() -> Result<(), String> {
    use crate::engine::level::ActionDef;
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"frame_expiry","name":"Frame expiry",
        "spawn":{"x":1,"z":1},"rooms":[{"x":0,"z":0,"width":8,"depth":8}],
        "props":[{"id":"prey","model":"feltling","x":6,"z":6,"feltling":{"mode":"wait"}},
                 {"id":"route","model":"core:rubber_duck","x":3,"z":3}],
        "routes":[{"id":"route","steps":[{"step":"wait","seconds":0.08},
            {"step":"play","clip":"idle","loop":true,"seconds":6}]}],
        "spawn_templates":[{"id":"prop","model":"core:rubber_duck","lifetime_seconds":0.04,
                            "shadow_only":true}],
        "spawn_points":[{"id":"point","x":2,"z":2,"template":"prop"}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let floor = WalkableFloor::from_level(&level);
    let index = CollisionIndex::empty();
    let routes = RouteWorld {
        walls: &[],
        floor: &floor,
        index: &index,
    };
    let ctx = context(&floor, &index);
    let mut world = EntityWorld::from_level(&level);
    let report = world.dispatch_actions(
        &[
            ActionDef::Disable {
                target: Some("prey".into()),
            },
            ActionDef::SpawnEntity {
                point: Some("point".into()),
                template: None,
                group: None,
                name: Some("temporary".into()),
            },
        ],
        None,
    );
    assert_eq!(report.spawned, 1);
    assert!(
        world
            .entity_frames()
            .iter()
            .any(|frame| frame.instance_id == "temporary" && frame.shadow_only),
        "the spawn initially owns a shadow-only frame",
    );
    let tick = world.tick_with_routes(&ctx, &routes, None, None);
    assert_eq!(tick.despawned, 1);
    assert!(
        !world
            .entity_frames()
            .iter()
            .any(|frame| frame.instance_id == "temporary"),
        "an expired spawn cannot retain its render flags",
    );
    let cue_tick = world.tick_with_routes(&ctx, &routes, None, None);
    assert!(
        cue_tick.frames_dirty
            && world
                .entity_frames()
                .iter()
                .any(|frame| frame.instance_id == "route"
                    && frame.cue.as_ref().and_then(PoseCue::clip_name) == Some("idle")),
        "a transition at the same position must publish its new playback cue",
    );
    assert!(
        !world
            .tick_with_routes(&ctx, &routes, None, None)
            .frames_dirty,
        "a stable cue and disabled creature do not dirty the retained frames",
    );
    let pose = Vec3::new(4.0, 0.0, 3.0);
    world
        .route_states_mut()
        .first_mut()
        .ok_or("missing route")?
        .position = pose;
    world.update_entities(0.0, &routes, None);
    assert_eq!(
        world
            .entity_frames()
            .iter()
            .find(|frame| frame.instance_id == "route")
            .and_then(|frame| frame.transform),
        Some((pose, 0.0)),
        "a manual pose edit is published even with zero time to advance",
    );
    Ok(())
}
