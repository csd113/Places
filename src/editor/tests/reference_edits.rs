//! Tiny in-memory edit regressions. Exercise v1 IDs, source extensions and
//! dispatch without writing a level fixture, loading assets or baking a map.

use serde_json::{Value, json};

use super::{Changes, check_deleted_target, delete_water, remap};
use crate::editor::document::{ObjectId, gameplay, objects};
use crate::engine::{
    entities::{EntityWorld, WorldCommand},
    level::LevelDef,
    loader::validate_level,
};

fn level(raw: &Value) -> Result<LevelDef, String> {
    let level = LevelDef::from_json(&raw.to_string()).map_err(|error| error.to_string())?;
    validate_level(&level)?;
    Ok(level)
}

#[test]
fn blank_light_and_trigger_ids_survive_shift_without_aliasing_removed_targets() -> Result<(), String>
{
    let original = json!({
        "schema":"places-level", "format_version":1_i32, "id":"entry", "name":"Reference fixture",
        "spawn":{"x":0_i32,"z":0_i32},
        "rooms":[{"x":0_i32,"z":0_i32,"width":8_i32,"depth":8_i32,"height":3_i32}],
        "ceiling_lights":[
            {"fixture":"core:fluorescent_panel_01","x":1_i32,"z":1_i32,"switchable":true},
            {"id":" \t\u{2003}","fixture":"core:fluorescent_panel_01","x":4_i32,"z":4_i32,"switchable":true}
        ],
        "volumes":[
            {"id":"","x":1_i32,"z":1_i32,"width":1_i32,"depth":1_i32},
            {"id":" \t","x":3_i32,"z":3_i32,"width":1_i32,"depth":1_i32,
             "bindings":[{"on":"enter_volume","actions":[
                 {"action":"set_light","target":"fluorescent_panel_01_2","on":false},
                 {"action":"enable","target":"trigger_2"}
             ]}]}
        ]
    });
    let before = level(&original)?;
    let labels: Vec<_> = gameplay::enumerate(&before)
        .into_iter()
        .map(|entry| entry.label)
        .collect();
    assert_eq!(
        labels,
        [
            "fluorescent_panel_01_1",
            "fluorescent_panel_01_2",
            "Trigger / trigger_1",
            "Trigger / trigger_2"
        ]
    );
    let mut edited = original;
    objects::delete(&mut edited, &before, ObjectId::Light(0))?;
    let after_lights = level(&edited)?;
    objects::delete(&mut edited, &after_lights, ObjectId::Trigger(0))?;
    let after = level(&edited)?;
    assert_eq!(after.light_instance_ids(), ["fluorescent_panel_01_2"]);
    assert_eq!(after.volume_instance_ids(), ["trigger_2"]);
    assert_eq!(edited.pointer("/ceiling_lights/0/x"), Some(&json!(4_i32)));
    assert_eq!(edited.pointer("/volumes/0/x"), Some(&json!(3_i32)));

    let mut world = EntityWorld::from_level(&after);
    assert!(
        world.handle_of("fluorescent_panel_01_1").is_none(),
        "removed fixture does not alias the survivor"
    );
    assert!(
        world.handle_of("trigger_1").is_none(),
        "removed trigger does not alias the survivor"
    );
    assert!(
        world.handle_of("trigger_2").is_some(),
        "surviving trigger is named and resolved"
    );
    let actions = &after
        .volumes
        .first()
        .ok_or("Missing volume")?
        .bindings
        .first()
        .ok_or("Missing binding")?
        .actions;
    let report = world.dispatch_on("trigger_2", actions);
    assert_eq!(report.missing_targets, 0);
    assert_eq!(world.take_light_toggles(), [(0, false)]);

    for (id, missing) in [
        (ObjectId::Light(0), "fluorescent_panel_01_2"),
        (ObjectId::Trigger(0), "trigger_2"),
    ] {
        // Keep an outside reference even when deleting the trigger that owned
        // the original binding.
        let mut referenced = edited.clone();
        *referenced
            .as_object_mut()
            .ok_or("Expected scene")?
            .entry("effects")
            .or_insert(Value::Null) = json!([{
            "id":"steam","kind":"steam","x":0_i32,"y":1_i32,"z":0_i32,
            "bindings":[{"on":"timer","actions":[{"action":"enable","target":missing}]}]
        }]);
        let prior = level(&referenced)?;
        objects::delete(&mut referenced, &prior, id)?;
        assert!(
            check_deleted_target(&mut referenced, &prior, id)
                .is_err_and(|error| error.contains(missing))
        );
        assert!(
            level(&referenced).is_err_and(|error| error.contains(missing)),
            "shared validation refuses a dangling target instead of retargeting it"
        );
    }
    Ok(())
}

fn water_fixture() -> Value {
    json!({
        "schema":"places-level", "format_version":1_i32, "id":"entry", "name":"Water references",
        "spawn":{"x":0_i32,"z":0_i32},
        "rooms":[{"x":0_i32,"z":0_i32,"width":8_i32,"depth":8_i32,"height":3_i32}],
        "water":[
            {"x":1_i32,"z":1_i32,"width":1_i32,"depth":1_i32,"surface_y":0.5_f32,"bottom_y":0_i32},
            {"x":3_i32,"z":3_i32,"width":1_i32,"depth":1_i32,"surface_y":0.5_f32,"bottom_y":0_i32,
             "future":{"target":"water_2","exact":0.123_456_789_012_345_68_f64}},
            {"x":5_i32,"z":5_i32,"width":1_i32,"depth":1_i32,"surface_y":0.5_f32,"bottom_y":0_i32}
        ],
        "volumes":[{"id":"zone","x":0_i32,"z":0_i32,"width":1_i32,"depth":1_i32,
            "filter":{"kind":"entity","instance":"water_2"},"bindings":[
            {"on":"enter_volume","key":" water_2 ","when":[{"check":"enabled","target":"water_3"},{"check":"enabled","target":" water_3 "}],"actions":[
                {"action":"disable","target":" water_2 "},
                {"action":"show_message","title":"Title","lines":["water_1"],"target":"water_1"}
            ]}
        ]}],
        "sequences":[{"id":"camera","cinematic":{"start":{"position":[0_i32,2_i32,1_i32],"yaw_degrees":0_i32,"pitch_degrees":0_i32}},"steps":[
            {"step":"camera","seconds":1_i32,
             "motion":{"kind":"follow","target":{"kind":"entity","id":"water_2"},"offset":[0_i32,0_i32,0_i32]}}
        ]}],
        "props":[{"id":"watcher","model":"core:chair","x":6_i32,"z":6_i32,"solid":false,"components":[
            {"component":"ai","tasks":[{"key":"follow","priority":2_u8,"definition":
                {"task":"follow","target":"water_2","distance":1_i32,"memory_seconds":1_i32}}],
             "senses":[{"filter":{"sense":"see","objects":["water_3"," water_2 "],"range":10_i32,"fov_degrees":90_i32},
                "response":{"response":"investigate","seconds":1_i32,"radius":1_i32}}]},
            {"component":"nav_agent","radius":0.3_f32,"height":1.8_f32,"speed_mps":1_i32}
        ]}],
        "future_root":{"target":"water_1"}
    })
}

#[test]
fn positional_water_remap_keeps_the_authored_target_and_opaque_json() -> Result<(), String> {
    let mut raw = water_fixture();
    let before = level(&raw)?;
    assert_eq!(
        before.water_instance_ids(),
        ["water_1", "water_2", "water_3"]
    );
    assert_water_conditions(&before)?;
    let old_water = raw.pointer("/water/1").cloned().ok_or("Missing water")?;

    let mut refused = raw.clone();
    *refused
        .pointer_mut("/volumes/0/bindings/0/actions/0/target")
        .ok_or("Missing target")? = json!("water_1");
    assert!(
        delete_water(&mut refused, 0).is_err_and(|e| e.contains("water_1")),
        "reject a deleted, still-referenced water ID even if a survivor would inherit its spelling"
    );

    let mut refused_ai = raw.clone();
    *refused_ai
        .pointer_mut("/props/0/components/0/senses/0/filter/objects/0")
        .ok_or("Missing sense")? = json!("water_1");
    assert!(
        delete_water(&mut refused_ai, 0)
            .is_err_and(|error| error.contains("props[0].components[0]")),
        "an exact authored AI object must not pick up the deleted basin's reused name"
    );
    let mut refused_key = raw.clone();
    *refused_key
        .pointer_mut("/volumes/0/bindings/0/key")
        .ok_or("Missing key")? = json!("water_1");
    assert!(
        delete_water(&mut refused_key, 0)
            .is_err_and(|error| error.contains("activate a different event key"))
    );
    delete_water(&mut raw, 0)?;
    assert_eq!(
        raw.pointer("/props/0/components/0/tasks/0/definition/target"),
        Some(&json!("water_1"))
    );
    assert_eq!(
        raw.pointer("/props/0/components/0/senses/0/filter/objects"),
        Some(&json!(["water_2", " water_2 "]))
    );
    let after = level(&raw)?;
    assert_water_conditions(&after)?;
    assert_eq!(after.water_instance_ids(), ["water_1", "water_2"]);
    assert_eq!(raw.pointer("/water/0"), Some(&old_water));
    assert_volume_key(&raw, "water_1", " water_1 ");
    assert_eq!(raw.pointer("/water/1/x"), Some(&json!(5_i32)));
    assert_eq!(
        raw.pointer("/volumes/0/bindings/0/actions/0/target"),
        Some(&json!(" water_1 "))
    );
    assert_eq!(
        raw.pointer("/volumes/0/bindings/0/when/0/target"),
        Some(&json!("water_2"))
    );
    assert_eq!(
        raw.pointer("/sequences/0/steps/0/motion/target/id"),
        Some(&json!("water_1"))
    );
    assert_eq!(
        raw.pointer("/volumes/0/bindings/0/actions/1/target"),
        Some(&json!("water_1"))
    );
    assert_eq!(raw.pointer("/future_root/target"), Some(&json!("water_1")));
    let mut world = EntityWorld::from_level(&after);
    drop(world.take_commands());
    let action = after
        .volumes
        .first()
        .and_then(|v| v.bindings.first())
        .and_then(|b| b.actions.first())
        .ok_or("Missing water control")?;
    let report = world.dispatch_actions(std::slice::from_ref(action), None);
    assert_eq!(report.missing_targets, 0);
    assert!(
        world.take_commands().iter().any(|command| matches!(
            command,
            WorldCommand::SetWaterEnabled {
                index: 0,
                enabled: false
            }
        )),
        "the rewritten action operates the runtime controller for the same basin"
    );

    // A permutation must use original identities in one pass, not cascade
    // water_1 -> water_2 -> water_1 in the same action or camera target.
    assert_water_permutation(raw, &old_water)
}

fn assert_water_permutation(mut raw: Value, old_water: &Value) -> Result<(), String> {
    let changes = Changes::from([
        ("water_1".into(), Some("water_2".into())),
        ("water_2".into(), Some("water_1".into())),
    ]);
    objects::array_mut(&mut raw, "water")?.swap(0, 1);
    remap(&mut raw, &changes)?;
    let _reordered = level(&raw)?;
    assert_eq!(raw.pointer("/water/1"), Some(old_water));
    assert_volume_key(&raw, "water_2", " water_2 ");
    assert_eq!(
        raw.pointer("/volumes/0/bindings/0/actions/0/target"),
        Some(&json!(" water_2 "))
    );
    assert_eq!(
        raw.pointer("/volumes/0/bindings/0/when/0/target"),
        Some(&json!("water_1"))
    );
    Ok(())
}

fn assert_water_conditions(level: &LevelDef) -> Result<(), String> {
    let binding = level
        .volumes
        .first()
        .and_then(|v| v.bindings.first())
        .ok_or("Missing binding")?;
    let world = EntityWorld::from_level(level);
    let holds: Vec<_> = binding
        .when
        .iter()
        .map(|test| world.condition_holds(test))
        .collect();
    assert_eq!(
        holds,
        [true, false],
        "renumbering does not activate a padded condition"
    );
    Ok(())
}

fn assert_volume_key(raw: &Value, filter: &str, key: &str) {
    assert_eq!(
        raw.pointer("/volumes/0/filter/instance"),
        Some(&json!(filter))
    );
    assert_eq!(raw.pointer("/volumes/0/bindings/0/key"), Some(&json!(key)));
}
