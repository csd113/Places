//! A tiny two-stop fixture protects the witnessed coplanar cab failure and
//! ensures a genuinely flush front facade remains valid. No GPU or assets.
use super::shaft_faces::validate_new;
use crate::engine::level::LevelDef;

#[test]
fn new_shaft_face_conflicts_are_rejected_without_blocking_old_maps_or_the_jamb()
-> Result<(), String> {
    let empty = LevelDef::from_json(r#"{
        "schema":"places-level", "format_version":1, "id":"lift", "name":"Lift", "spawn":{"x":2,"z":5},
        "rooms":[{"x":0,"z":0,"width":10,"depth":10,"height":8}],
        "elevators":[{"id":"public_lift","x":5,"z":2.8,"rotation_degrees":180,
           "stops":[{"label":"1","y":0},{"label":"2","y":3.5}]}]
    }"#).map_err(|error| error.to_string())?;
    let solid = |x: f32, z: f32, width: f32, depth: f32| {
        serde_json::from_value(
            serde_json::json!({"x":x,"z":z,"width":width,"depth":depth,"height":6.25_f32}),
        )
        .map_err(|error| error.to_string())
    };
    let mut old = empty.clone();
    old.walls.push(solid(3.62, 0.25, 0.18, 2.532)?);
    let Err(error) = validate_new(&empty, &old) else {
        return Err("coincident shaft face was not refused".into());
    };
    assert!(error.contains("Wall 1"));
    assert!(error.contains("public_lift"));
    assert!(error.contains("X=3.800"));
    validate_new(&old, &old)?;
    let mut corrected = empty.clone();
    corrected.walls.push(solid(3.369, 0.25, 0.18, 2.330)?);
    corrected.walls.push(solid(6.451, 0.25, 0.18, 2.330)?);
    corrected.walls.push(solid(3.55, 2.782, 0.70, 0.018)?);
    validate_new(&old, &corrected)?;

    let mut rotated = empty;
    rotated
        .elevators
        .first_mut()
        .ok_or("fixture lift missing")?
        .rotation_degrees = 90.0;
    let clear = rotated.clone();
    rotated.walls.push(solid(5.38, 1.42, 2.02, 0.18)?);
    let Err(rotated_error) = validate_new(&clear, &rotated) else {
        return Err("rotated shaft conflict was not localised".into());
    };
    assert!(rotated_error.contains("Z=1.600"));
    Ok(())
}
