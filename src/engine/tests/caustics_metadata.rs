//! Live source eligibility and bounded water controls.

use crate::engine::level::{CausticsDef, GlobalIlluminatorDef, LevelDef, LightDef};
use crate::engine::lighting::{
    FixturePlacement,
    sources::{Emitter, LightId, Sources},
};

#[test]
fn caustic_source_eligibility_survives_semantic_roundtrip() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema": "places-level", "format_version":1,"id":"caustics_metadata","name":"Caustics metadata",
        "spawn":{"x":0,"z":0},"ceiling_lights":[
            {"fixture":"core:pool_light_round","x":0,"z":0},
            {"fixture":"core:pool_light_wall","x":1,"z":0,"mount":"wall","y":1},
            {"fixture":"core:pool_light_round","x":2,"z":0,"caustics":false},
            {"fixture":"core:fluorescent_panel_01","x":3,"z":0},
            {"fixture":"home:ceiling_light_round","x":4,"z":0},
            {"fixture":"core:pool_light_round","x":5,"z":0,"enabled":false,"brightness":0,"color":[0,0,0]}
        ],"global_illuminators":[
            {"id":"sun","kind":"sun","direction":[0,-1,0]},
            {"id":"moon","kind":"moon","direction":[0,-1,0]},
            {"id":"generic","direction":[0,-1,0]},
            {"id":"focused","direction":[0,-1,0],"caustics":true}
        ]}"#,
    )
    .map_err(|error| error.to_string())?;
    let expected = [true, true, false, false, false, true];
    assert!(
        level
            .ceiling_lights
            .iter()
            .zip(expected)
            .all(|(light, eligible)| light.caustics() == eligible),
        "only pool fixture families default to eligible, and explicit opt-out persists"
    );
    let mut fluorescent = level
        .ceiling_lights
        .get(3)
        .ok_or("missing fluorescent fixture")?
        .clone();
    fluorescent.caustics = Some(true);
    assert!(
        !fluorescent.caustics(),
        "a fluorescent override must never become eligible"
    );
    let generic: LightDef = serde_json::from_str("{}").map_err(|error| error.to_string())?;
    assert!(
        !generic.to_source([0.0; 3], 0.0, 1.0).caustics,
        "generic sources default to ineligible"
    );
    let focused: LightDef =
        serde_json::from_str(r#"{"caustics":true}"#).map_err(|error| error.to_string())?;
    assert!(
        focused.to_source([0.0; 3], 0.0, 1.0).caustics,
        "generic sources may explicitly opt in"
    );
    let forbidden: GlobalIlluminatorDef =
        serde_json::from_str(r#"{"id":"moon","kind":"moon","direction":[0,-1,0],"caustics":true}"#)
            .map_err(|error| error.to_string())?;
    assert!(!forbidden.caustics(), "moon never resolves to eligible");
    assert!(
        forbidden.validate().is_err(),
        "moon opt-in must produce a validation error"
    );

    let serialized = serde_json::to_string(&level).map_err(|error| error.to_string())?;
    let decoded = LevelDef::from_json(&serialized).map_err(|error| error.to_string())?;
    let scene = Sources::resolve(&decoded, &FixturePlacement::new(&decoded));
    for (index, eligible) in expected.into_iter().enumerate() {
        let source = scene
            .lights
            .iter()
            .find_map(|light| match (light.id, light.emitter) {
                (
                    LightId::Fixture {
                        index: id,
                        aperture: _,
                    },
                    Emitter::Local(local),
                ) if id == index => Some(local.source),
                _ => None,
            })
            .ok_or("missing fixture")?;
        assert_eq!(source.caustics, eligible);
        if index == 5 {
            assert!(!source.enabled, "dark sources retain their initial power");
        }
    }
    assert_eq!(
        scene
            .lights
            .iter()
            .filter_map(|light| match light.emitter {
                Emitter::Global(global) => Some(global.caustics),
                Emitter::Local(_) | Emitter::Attachment(_) | Emitter::Spot(_) => None,
            })
            .collect::<Vec<_>>(),
        [true, false, false, true],
        "sun defaults on, moon and directional default off, directional opt-in persists"
    );
    Ok(())
}

#[test]
fn water_caustics_defaults_roundtrip_and_reject_nonfinite_or_unbounded_controls()
-> Result<(), String> {
    let defaults: CausticsDef = serde_json::from_str("{}").map_err(|error| error.to_string())?;
    assert_eq!(
        defaults,
        CausticsDef::default(),
        "omitted controls use the renderer defaults"
    );
    assert!(
        defaults.is_valid(),
        "default controls satisfy the bounded authoring contract"
    );
    let authored: CausticsDef =
        serde_json::from_str(r#"{"tint":[0.2,0.6,1],"speed":2,"strength":0.4}"#)
            .map_err(|error| error.to_string())?;
    let encoded = serde_json::to_string(&authored).map_err(|error| error.to_string())?;
    let decoded: CausticsDef = serde_json::from_str(&encoded).map_err(|error| error.to_string())?;
    assert_eq!(
        authored, decoded,
        "authored water controls survive semantic serialization"
    );
    for invalid in [
        CausticsDef {
            tint: [f32::NAN, 1.0, 1.0],
            ..defaults
        },
        CausticsDef {
            tint: [1.01, 1.0, 1.0],
            ..defaults
        },
        CausticsDef {
            speed: f32::INFINITY,
            ..defaults
        },
        CausticsDef {
            speed: -0.01,
            ..defaults
        },
        CausticsDef {
            speed: 8.01,
            ..defaults
        },
        CausticsDef {
            strength: -0.01,
            ..defaults
        },
        CausticsDef {
            strength: 1.01,
            ..defaults
        },
    ] {
        assert!(
            !invalid.is_valid(),
            "nonfinite or unbounded water controls must be rejected"
        );
    }
    Ok(())
}
