//! Exercise the real source and sidecar admission with one small in-memory map.
use serde_json::{Value, json};

use super::{GameMode, ModeInfo, ZombieHordeSettings};
use crate::engine::{level::LevelDef, project::source::read_level_source};

const LEGACY: &str = r#"{"schema":"places-level","format_version":1,"id":"horde","name":"Horde","spawn":{"x":2,"z":2},"rooms":[{"x":0,"z":0,"width":4,"depth":4,"height":3}]}"#;

fn with_mode(mode: Value) -> Result<Vec<u8>, String> {
    let mut raw: Value = serde_json::from_str(LEGACY).map_err(|error| error.to_string())?;
    drop(
        raw.as_object_mut()
            .ok_or("fixture source is not an object")?
            .insert("game_mode".into(), mode),
    );
    serde_json::to_vec(&raw).map_err(|error| error.to_string())
}

#[test]
fn zombie_horde_source_and_sidecar_round_trip() -> Result<(), String> {
    let (_, legacy) = read_level_source(LEGACY.as_bytes())?;
    assert!(legacy.game_mode.is_none());
    let legacy_fields = json!({"name":"Legacy mode","walk_speed":4.0_f64});
    let (_, legacy_mode) = read_level_source(&with_mode(legacy_fields.clone())?)?;
    let portable = GameMode::from_level(&legacy_mode);
    assert!(portable.mode.zombie_horde.is_none());
    assert_eq!(
        serde_json::to_value(&portable.mode).map_err(|error| error.to_string())?,
        legacy_fields,
        "absent Horde rules must preserve legacy sidecar serialization"
    );

    let (_, defaults) = read_level_source(&with_mode(json!({"zombie_horde":{}}))?)?;
    assert_eq!(
        defaults.game_mode.and_then(|mode| mode.zombie_horde),
        Some(ZombieHordeSettings::default())
    );

    let authored = ZombieHordeSettings {
        alternating_waves: true,
        round_delay_seconds: Some(7.5),
        zombies_per_round: 24,
        initial_speed_mps: 2.0,
        speed_increase_per_round_mps: 0.25,
        speed_cap_mps: 4.0,
        initial_health_hp: 12,
        health_increase_per_round_hp: 3,
        health_cap_hp: 30,
        points_per_kill: 75,
    };
    let (_, level) = read_level_source(&with_mode(json!({"zombie_horde":authored}))?)?;
    let source = serde_json::to_vec(&level).map_err(|error| error.to_string())?;
    let (_, reopened) = read_level_source(&source)?;
    assert_eq!(reopened.game_mode, level.game_mode);
    let sidecar = GameMode::from_level(&reopened);
    let bytes = sidecar.bytes()?;
    sidecar.verify_copy(&bytes)?;
    assert_eq!(
        GameMode::from_bytes(&bytes)?.mode.zombie_horde,
        Some(authored)
    );
    Ok(())
}

#[test]
fn zombie_horde_rejects_out_of_range_and_inconsistent_rules() -> Result<(), String> {
    for (invalid, message) in [
        (json!({"zombies_per_round":0_i32}), "zombies per round"),
        (json!({"zombies_per_round":257_i32}), "zombies per round"),
        (json!({"speed_cap_mps":11.0_f64}), "speed and cap"),
        (json!({"initial_speed_mps":6.0_f64}), "speed cannot exceed"),
        (
            json!({"speed_increase_per_round_mps":-0.1_f64}),
            "speed increase",
        ),
        (json!({"initial_health_hp":0_i32}), "health and cap"),
        (json!({"health_cap_hp":17_i32}), "health cannot exceed"),
        (json!({"points_per_kill":0_i32}), "points per kill"),
        (
            json!({"health_increase_per_round_hp":1_001_i32}),
            "health increase",
        ),
    ] {
        let error = read_level_source(&with_mode(json!({"zombie_horde":invalid}))?)
            .err()
            .ok_or("invalid Horde rules were accepted")?;
        assert!(error.contains(message), "{error}");
    }

    let mut in_memory = LevelDef::from_json(LEGACY).map_err(|error| error.to_string())?;
    in_memory.game_mode = Some(ModeInfo {
        zombie_horde: Some(ZombieHordeSettings {
            speed_increase_per_round_mps: f32::NAN,
            ..ZombieHordeSettings::default()
        }),
        ..ModeInfo::default()
    });
    assert!(GameMode::from_level(&in_memory).bytes().is_err());
    Ok(())
}

// A priced switch has a runtime meaning in a Horde map. Recovering the same
// switch at a different price must not silently replace that meaning.
#[test]
fn horde_reward_price_must_survive_source_and_runtime_recovery() -> Result<(), String> {
    use crate::engine::level::zombie_horde::{requires_economy, same_authored_links};

    let read = |price: u16| -> Result<LevelDef, String> {
        let mut raw: Value = serde_json::from_str(LEGACY).map_err(|error| error.to_string())?;
        let root = raw
            .as_object_mut()
            .ok_or("fixture source is not an object")?;
        drop(root.insert("game_mode".into(), json!({"zombie_horde":{}})));
        drop(root.insert(
            "props".into(),
            json!([{
                "id":"reward", "model":"home:wall_switch", "x":1_u16, "y":1_u16, "z":1_u16,
                "horde_reward":{"reward":"healing", "price":price}
            }]),
        ));
        read_level_source(raw.to_string().as_bytes()).map(|(_, level)| level)
    };
    let original = read(75)?;
    assert!(requires_economy(&original));
    assert!(same_authored_links(&original, &read(75)?));
    assert!(!same_authored_links(&original, &read(80)?));
    assert!(read(0).is_err());
    Ok(())
}
