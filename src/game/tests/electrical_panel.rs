//! Small native aiming and checkpoint test, without assets, GPU or a full bake.
use super::super::{AppState, CollisionWorld, EYE_HEIGHT, Game, Settings};
use crate::engine::level::LevelDef;
use crate::game::input::{Control, InputState, ScriptedHold};
use glam::Vec3;
use serde_json::json;

fn aim(game: &Game) -> Option<String> {
    game.interaction_target()
        .and_then(|slot| game.interactables().get(slot))
        .map(|item| item.id.clone())
}

fn settle(game: &mut Game) {
    for _ in 0..35_u8 {
        game.set_benchmark_simulation_delta(1.0 / 60.0);
        game.update_player_movement(&mut InputState::default(), &Settings::default());
    }
}

fn assert_power(game: &Game, on: bool) -> Result<(), String> {
    let states = game.entities().light_states();
    assert_eq!(
        states.len(),
        usize::from(FIXTURES),
        "every authored fixture remains present"
    );
    assert!(
        states.iter().all(|(_, enabled)| *enabled == on),
        "master power applies to the entire circuit"
    );
    let panel = game
        .entities()
        .electrical_panels()
        .first()
        .ok_or("missing cabinet")?;
    let [_, lever] = panel.parts();
    let visual_tip = lever.rotation.mul_vec3(Vec3::Z).y;
    assert!(
        panel.powered() == on
            && if on {
                visual_tip > 0.5
            } else {
                visual_tip < -0.5
            },
        "settled lever pose matches the latched output"
    );
    Ok(())
}

fn assert_fixture_emission_handoff(game: &mut Game, on: bool) {
    let toggles = game.take_light_toggles();
    assert_eq!(
        toggles.len(),
        usize::from(FIXTURES),
        "every fixture reaches the native renderer"
    );
    assert!(
        toggles.iter().all(|(_, enabled)| *enabled == on),
        "lit faces and compiled emitter controls receive the same power state"
    );
}

const FIXTURES: u16 = 27;

fn circuit_scene_with(count: u16, fixed_light: bool) -> Result<LevelDef, String> {
    let mut lights: Vec<_> = (0..count)
        .map(|i| {
            let (fixture, mount) = if i < 23 {
                ("core:fluorescent_panel_01", "ceiling")
            } else {
                ("maintenance:warm_bulkhead", "wall")
            };
            json!({
                "id":format!("light_{i}"),"fixture":fixture,"mount":mount,"x":1_u32,"y":2.1_f32,"z":1_u32,
                "switch_group":"main","enabled":true,"switchable":true
            })
        })
        .collect();
    if fixed_light {
        lights.push(json!({
            "id":"fixed_light","fixture":"core:fluorescent_panel_01",
            "x":3_u32,"z":2_u32,"enabled":true
        }));
    }
    let level: LevelDef = serde_json::from_value(json!({
        "schema":"places-level","format_version":1_u32,"id":"panel","name":"Electrical panel",
        "saving":true,"requires_full_lighting":true,"spawn":{"x":2_u32,"z":2_u32},
        "rooms":[{"width":8_u32,"depth":8_u32,"height":3_u32}],
        "walls":[{"x":0_u32,"z":0.8_f32,"width":7_u32,"depth":0.198_f32,"height":3_u32}],
        "props":[{
            "id":"panel","model":"maintenance:electrical_panel","x":2_u32,"y":EYE_HEIGHT - 0.02,"z":1_u32,
            "solid":true,"electrical_panel":{},"light_switch":"main","components":[
                {"component":"interactable"},{"component":"state","name":"noticed","value":false}
            ],"bindings":[{"on":"interact","key":"off","actions":[{"action":"set_state","name":"noticed","value":true}]}]
        }],"ceiling_lights":lights
    })).map_err(|error| error.to_string())?;
    Ok(level)
}

fn circuit_scene() -> Result<LevelDef, String> {
    let level = circuit_scene_with(FIXTURES, false)?;
    crate::engine::loader::validate_level(&level)?;
    Ok(level)
}

#[test]
fn electrical_panel_lever_stays_independent_and_can_repower_a_dark_room() -> Result<(), String> {
    let level = circuit_scene()?;
    let eye = Vec3::new(2.0, EYE_HEIGHT, 2.0);
    let clear_eye = Vec3::new(2.0, EYE_HEIGHT, 2.55);
    let mut game = Game::new(eye, 0.0, CollisionWorld::from_level(&level));
    game.set_app_state(AppState::Playing);
    assert_power(&game, true)?;
    assert_eq!(
        aim(&game).as_deref(),
        Some("@panel:panel:door"),
        "closed door covers the lever"
    );
    let lever_aim = game
        .interactables()
        .index_of("panel")
        .ok_or("missing lever")?;
    assert!(
        game.dispatch_interaction_at(Some(lever_aim)).is_none(),
        "even explicit stale aim cannot use the closed lever"
    );
    let opened = game.dispatch_interaction().ok_or("cannot open cabinet")?;
    assert_eq!(opened.lights_toggled, 0, "opening never affects output");
    settle(&mut game);
    assert!(
        game.entities()
            .electrical_panels()
            .first()
            .is_some_and(|panel| !panel.lever_accessible()),
        "the player safely blocks the swing when standing too close"
    );
    game.set_benchmark_player_position(clear_eye, 0.0, 0.0);
    settle(&mut game);
    assert_eq!(
        aim(&game).as_deref(),
        Some("panel"),
        "the exposed lever becomes the native aim target"
    );
    let off = game
        .dispatch_interaction()
        .ok_or("cannot switch off power")?;
    assert_eq!(off.lights_toggled, 1, "one native circuit transaction");
    assert_eq!(
        off.actions_run, 2,
        "existing keyed wiring reacts to lever movement only"
    );
    settle(&mut game);
    assert_power(&game, false)?;
    assert_fixture_emission_handoff(&mut game, false);
    let door = game
        .interactables()
        .index_of("@panel:panel:door")
        .ok_or("missing door")?;
    let closing = game
        .dispatch_interaction_at(Some(door))
        .ok_or("cannot close cabinet")?;
    assert_eq!(closing.lights_toggled, 0, "closing leaves the power off");
    settle(&mut game);
    let checkpoint = game.entities().checkpoint()?;
    let mut resumed = Game::new(clear_eye, 0.0, CollisionWorld::from_level(&level));
    resumed.set_app_state(AppState::Playing);
    resumed.entities_mut().restore_checkpoint(&checkpoint)?;
    assert_power(&resumed, false)?;
    let reopening = resumed
        .dispatch_interaction()
        .ok_or("cannot aim at the door in darkness")?;
    assert_eq!(
        reopening.lights_toggled, 0,
        "reopening restores access, not power"
    );
    settle(&mut resumed);
    assert_eq!(
        aim(&resumed).as_deref(),
        Some("panel"),
        "lever prompt remains targetable with all LEDs off"
    );
    let _on = resumed
        .dispatch_interaction()
        .ok_or("cannot restore power from darkness")?;
    settle(&mut resumed);
    assert_power(&resumed, true)?;
    assert_fixture_emission_handoff(&mut resumed, true);
    Ok(())
}

#[test]
fn noclip_interact_latches_once_and_uses_an_exposed_lever_not_its_door() -> Result<(), String> {
    let level = circuit_scene()?;
    let eye = Vec3::new(2.0, EYE_HEIGHT, 2.55);
    let mut game = Game::new(eye, 0.0, CollisionWorld::from_level(&level));
    game.set_app_state(AppState::Playing);
    let _entered_with_door_closed = game.set_noclip(true)?;
    assert_eq!(aim(&game), None, "the cabinet door is not a light control");
    assert!(
        game.dispatch_interaction().is_none(),
        "Interact must not open the door in noclip"
    );
    let _disabled = game.set_noclip(false)?;

    let _open = game.dispatch_interaction().ok_or("cabinet door")?;
    settle(&mut game);
    let _enabled = game.set_noclip(true)?;
    assert_eq!(aim(&game).as_deref(), Some("panel"));
    let mut input = InputState::default();
    input.apply_move_script(
        &[ScriptedHold {
            control: Control::Interact,
            first_seconds: 0.0,
            last_seconds: 1.0,
        }],
        0.0,
    );
    game.update_player_movement(&mut input, &Settings::default());
    assert!(
        game.take_interact_press(),
        "noclip must latch the normal Interact edge"
    );
    assert_eq!(
        game.dispatch_interaction()
            .ok_or("switch not dispatched")?
            .lights_toggled,
        1
    );
    game.update_player_movement(&mut input, &Settings::default());
    assert!(
        !game.take_interact_press(),
        "holding Interact must not repeat"
    );
    assert!(
        game.noclip_enabled(),
        "using the switch must not exit noclip"
    );
    settle(&mut game);
    assert_power(&game, false)?;
    assert_fixture_emission_handoff(&mut game, false);
    Ok(())
}

#[test]
fn electrical_panel_does_not_broaden_trigger_or_local_light_controls() -> Result<(), String> {
    use crate::engine::entities::MAX_EVENTS_PER_TICK;
    use crate::engine::{entities::events::EventKind, level::ActionDef};
    let level = LevelDef::from_json(r#"{
        "schema":"places-level","format_version":1,"id":"panel_isolation","name":"Separate controls",
        "requires_full_lighting":true,"spawn":{"x":2,"z":2.55},
        "rooms":[{"width":8,"depth":8,"height":3}],
        "walls":[{"x":0,"z":0.8,"width":7,"depth":0.198,"height":3}],
        "props":[{"id":"panel","model":"maintenance:electrical_panel","solid":true,"x":2,"y":1.6,"z":1,
            "electrical_panel":{},"light_switch":"master","components":[{"component":"interactable"}]},
            {"id":"local_switch","model":"home:wall_switch","x":4,"z":1,"light_switch":"local","components":[{"component":"interactable"}]}],
        "ceiling_lights":[
          {"id":"master_a","fixture":"core:fluorescent_panel_01","x":1,"z":2,"switchable":true,"switch_group":"master"},
          {"id":"master_b","fixture":"core:fluorescent_panel_01","x":2,"z":2,"switchable":true,"switch_group":"master"},
          {"id":"local_a","fixture":"core:fluorescent_panel_01","x":3,"z":2,"switchable":true,"switch_group":"local"},
          {"id":"local_b","fixture":"core:fluorescent_panel_01","x":4,"z":2,"switchable":true,"switch_group":"local"},
          {"id":"isolated","fixture":"core:fluorescent_panel_01","x":5,"z":2,"switchable":true}],
        "volumes":[{"id":"trigger","x":6,"z":6,"width":1,"depth":1,"bottom_y":0,"top_y":2,"bindings":[
          {"on":"enter_volume","actions":[{"action":"set_light","target":"isolated","on":false}]}]}]
    }"#).map_err(|error| error.to_string())?;
    crate::engine::loader::validate_level(&level)?;
    check_shared_fixture_circuit(&level)?;
    let eye = Vec3::new(2.0, EYE_HEIGHT, 2.55);
    let mut game = Game::new(eye, 0.0, CollisionWorld::from_level(&level));
    game.set_app_state(AppState::Playing);
    let read = |state: &Game| {
        state
            .entities()
            .light_states()
            .into_iter()
            .map(|(_, enabled)| enabled)
            .collect::<Vec<_>>()
    };
    let refused = game.dispatch_actions(
        &[ActionDef::SetLight {
            target: Some("master_a".into()),
            on: false,
        }],
        None,
    );
    assert_eq!(
        refused.unsupported, 1,
        "one member cannot change the panel circuit by action"
    );
    assert_eq!(
        read(&game),
        [true; 5],
        "direct command does not affect the panel or its neighbors"
    );
    let _open = game.dispatch_interaction().ok_or("panel door")?;
    settle(&mut game);
    let panel = game.interaction_target().ok_or("panel lever")?;
    let world = game.entities_mut();
    let trigger = world.handle_of("trigger").ok_or("fixture trigger")?;
    let targets = world.interactables();
    let local = targets.index_of("local_switch").ok_or("local switch")?;
    let centres = [panel, local].map(|slot| targets.get(slot).map(|item| item.bounds.centre()));
    for with_trigger in [false, true] {
        if with_trigger {
            assert!(world.emit(EventKind::EnterVolume, trigger, "", None));
        }
        for _ in 0..MAX_EVENTS_PER_TICK {
            assert!(world.emit(EventKind::Timer, trigger, "", None));
        }
    }
    let off = game.dispatch_interaction().ok_or("panel lever")?;
    let used = game.dispatch_interaction_at(Some(local)).ok_or("local")?;
    assert_eq!(off.lights_toggled, 1);
    assert_eq!(used.lights_toggled, 1, "exclude the trigger's light");
    assert!(!game.entities().events().is_empty(), "queued presses");
    settle(&mut game);
    let clicks = game.entities_mut().take_switch_clicks();
    assert!(clicks.iter().map(|v| Some(v.to_array())).eq(centres));
    assert_eq!(
        read(&game),
        [false; 5],
        "local switch and isolated trigger work with the panel off"
    );
    let checkpoint = game.entities().checkpoint()?;
    let mut resumed = Game::new(eye, 0.0, CollisionWorld::from_level(&level));
    resumed.set_app_state(AppState::Playing);
    resumed.entities_mut().restore_checkpoint(&checkpoint)?;
    assert_eq!(
        read(&resumed),
        [false; 5],
        "all three control states restore separately"
    );
    let _on = resumed
        .dispatch_interaction()
        .ok_or("restore panel power")?;
    assert_eq!(
        read(&resumed),
        [true, true, false, false, false],
        "restoring the panel cannot repower an independent circuit or fixture"
    );
    Ok(())
}

// A replicated switch updates the same logical circuit as a local click. A
// receiver can click it again without replaying panel or arbitrary bindings.
fn check_shared_fixture_circuit(level: &LevelDef) -> Result<(), String> {
    use crate::engine::entities::{EntityWorld, SharedLighting};
    let mut authority = SharedLighting::inspect(level);
    assert!(authority.switch_slot("panel").is_none());
    let local = authority
        .switch_slot("local_switch")
        .ok_or("Missing shared wall switch")?;
    let mut receiver = EntityWorld::from_level(level);
    let mut layout = SharedLighting::from_world(&receiver, level);
    for state in authority.toggle(local) {
        assert!(layout.apply(&mut receiver, state));
    }
    assert_eq!(
        receiver.light_states(),
        vec![(0, true), (1, true), (2, false), (3, false), (4, true)]
    );
    let local_index = receiver
        .interactables()
        .index_of("local_switch")
        .ok_or("Missing native wall switch")?;
    let _used = receiver
        .dispatch_interaction(Some(local_index))
        .ok_or("Native switch refused")?;
    assert!(
        receiver
            .light_states()
            .into_iter()
            .all(|(_, enabled)| enabled)
    );
    assert_eq!(
        authority.observe(&receiver).len(),
        1,
        "a native circuit change publishes only its authored group"
    );
    assert!(
        authority.observe(&receiver).is_empty(),
        "an unchanged circuit needs no second publication"
    );
    layout.reconcile_replica(&mut receiver);
    assert_eq!(
        receiver.light_states(),
        vec![(0, true), (1, true), (2, false), (3, false), (4, true)]
    );
    let _used_again = receiver
        .dispatch_interaction(Some(local_index))
        .ok_or("Reconciled native switch refused")?;
    assert!(
        receiver
            .light_states()
            .into_iter()
            .all(|(_, enabled)| enabled),
        "reconciliation restored power as well as the fixture output"
    );
    Ok(())
}

// One tiny generated room checks the exact admission edge and scoped exception
// without trusting the production constant as its expected result.
#[test]
fn electrical_panel_admits_96_sources_but_not_97() -> Result<(), String> {
    use crate::engine::loader::validate_level;

    for count in [64, 96] {
        let level = circuit_scene_with(count, true)?;
        validate_level(&level)?;
        let sources: usize = level
            .ceiling_lights
            .iter()
            .filter(|light| light.switchable)
            .map(crate::engine::level::LightFixtureDef::baked_source_count)
            .sum();
        assert_eq!(sources, usize::from(count), "count actual baked sources");
    }
    let error = validate_level(&circuit_scene_with(97, true)?)
        .err()
        .ok_or("97 switched sources were admitted")?;
    assert!(error.contains("up to 96 fixture sources"), "{error}");
    let mut split = circuit_scene_with(96, true)?;
    split
        .ceiling_lights
        .first_mut()
        .ok_or("missing switched fixture")?
        .switch_group = Some("other".into());
    assert!(
        validate_level(&split).is_err(),
        "two large groups remain invalid"
    );
    let mut not_full = circuit_scene_with(96, true)?;
    not_full.requires_full_lighting = false;
    assert!(validate_level(&not_full).is_err(), "Full remains mandatory");
    for count in [8, 9] {
        let mut ordinary = circuit_scene_with(count, true)?;
        ordinary
            .props
            .first_mut()
            .ok_or("missing switch")?
            .electrical_panel = None;
        assert_eq!(
            validate_level(&ordinary).is_ok(),
            count == 8,
            "ordinary switch budget remains eight"
        );
    }
    Ok(())
}

fn opened_breaker(level: &LevelDef) -> Result<(Game, usize), String> {
    let mut game = Game::new(
        Vec3::new(2.0, EYE_HEIGHT, 2.55),
        0.0,
        CollisionWorld::from_level(level),
    );
    game.set_app_state(AppState::Playing);
    let _opened = game.dispatch_interaction().ok_or("cannot open cabinet")?;
    settle(&mut game);
    let switch_index = game.interactables().index_of("panel").ok_or("no lever")?;
    assert_eq!(
        game.interaction_target(),
        Some(switch_index),
        "physical lever is exposed"
    );
    Ok((game, switch_index))
}

// Two native presses exercise all 96 members, not just the representative,
// while the unlinked lamp is left untouched. No wall-time assertion in CI.
#[test]
fn electrical_panel_hands_every_fixture_to_the_renderer_at_96() -> Result<(), String> {
    let level = circuit_scene_with(96, true)?;
    crate::engine::loader::validate_level(&level)?;
    let (mut game, switch_index) = opened_breaker(&level)?;
    let _initial = game.take_light_toggles();
    for on in [false, true] {
        let report = game
            .dispatch_interaction_at(Some(switch_index))
            .ok_or("lever use failed")?;
        assert_eq!(report.lights_toggled, 1, "one breaker transaction");
        let mut updates = game.take_light_toggles();
        updates.sort_unstable();
        assert!(
            updates
                .into_iter()
                .eq((0..96_usize).map(|index| (index, on))),
            "each of the 96 controlled fixtures changes exactly once"
        );
        let states = game.light_states();
        assert_eq!(states.len(), 97, "includes the fixed lamp");
        assert_eq!(states.last(), Some(&(96, true)), "fixed lamp remains on");
        assert!(
            states.iter().take(96).all(|(_, active)| *active == on),
            "all breaker fixtures follow the physical lever"
        );
    }
    Ok(())
}
