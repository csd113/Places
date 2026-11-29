// Same editor geometry and footing checks used by Preview/Apply, with a
// one-room atrium and two landings. A guardrail must bear on the deck itself;
// raising its base or deleting the deck must not fabricate support.
#[test]
fn suspended_deck_requires_flush_landings_and_keeps_rail_footing() -> Result<(), String> {
    use crate::engine::level::LevelDef;
    let mut scene = LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"deck_fixture","name":"Deck fixture",
        "spawn":{"x":0.75,"z":1.5},
        "rooms":[
            {"x":0,"z":0,"width":4,"depth":4,"height":8},
            {"x":-2,"z":0,"width":2,"depth":4,"floor_y":3.5,"height":4.5},
            {"x":4,"z":0,"width":2,"depth":4,"floor_y":3.5,"height":4.5}
        ],
        "void_walls":[{"min":[0,3.25,0.5],"max":[4,3.5,3.5],"faces":"outward",
            "material":"home:wall_paint_offwhite_01","deck_material":"core:pool_tile_deck_01"}],
        "guardrails":[{"x":0,"z":0.58,"y":3.5,"rise":0,"length":1,
            "path":[[4,0.58]],"height":1,"post_spacing":1.2}]
    }"#,
    )
    .map_err(|err| err.to_string())?;
    crate::editor::authoring::decks::check(&scene, 0)?;
    let mut legacy = scene.clone();
    legacy.void_walls.clear();
    legacy.guardrails.clear();
    crate::editor::railings::validate_changed(&scene, &legacy, 0)?;
    let mut missing = scene.clone();
    missing.void_walls.clear();
    assert!(
        crate::editor::railings::preserve_support(&scene, &missing).is_err(),
        "removing a loaded deck cannot strand a railing"
    );
    let mut lift = scene.clone();
    lift.guardrails.first_mut().ok_or("missing rail")?.y = Some(3.52);
    assert!(
        crate::editor::railings::validate_changed(&lift, &scene, 0).is_err(),
        "a lifted post cannot bear on the top"
    );
    scene.rooms.get_mut(2).ok_or("missing landing")?.floor_y = 3.52;
    assert!(
        crate::editor::authoring::decks::check(&scene, 0).is_err(),
        "an upper landing lip must be refused"
    );
    Ok(())
}
