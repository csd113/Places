//! Protects copy-on-apply, crash-safe map saves, legacy defaults and stale-file
//! refusal with two tiny source maps and no renderer/assets/bake (milliseconds).
use crate::editor::document::components::{Field, Kind, Target};
use crate::editor::document::{Document, ObjectId};
use crate::engine::game_mode::GameMode;

struct Fixture(std::path::PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleanup = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn game_mode_copies_survive_preset_changes_and_reject_disk_conflicts() -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("places-game-modes-{}", std::process::id()));
    std::fs::create_dir(&root).map_err(|error| error.to_string())?;
    let fixture = Fixture(root);
    let mut first = Document::create(&fixture.0.join("first"), "first", "First")?;
    assert!(
        first.level().game_mode.is_none() && !first.level().health.enabled,
        "old maps keep legacy defaults"
    );
    let original = first.raw().clone();
    let id = ObjectId::Prop(0);
    for (target, key, value, kind) in [
        (Target::GameMode, "name", "Quick explore", Kind::Text),
        (Target::GameMode, "walk_speed", "6", Kind::Number),
        (Target::Tools, "crowbar", "true", Kind::Bool),
    ] {
        first.set_component_field(id, Field::new(target, key, "Mode", kind, "null"), value)?;
    }
    assert!(
        !first.level().health.enabled,
        "speed and inventory never enable health"
    );
    let mode = GameMode::from_level(first.level());
    let library = fixture.0.join("presets");
    super::super::game_modes::save_preset(&library, &mode, &[])?;
    first.save_all()?;
    let mut second = Document::create(&fixture.0.join("second"), "second", "Second")?;
    second.apply_game_mode(&mode)?;
    second.save_all()?;
    let library_before = super::super::game_modes::read_presets(&library)?;
    let mut replacement = mode.clone();
    replacement.mode.walk_speed = 2.0;
    replacement.health.enabled = true;
    super::super::game_modes::save_preset(&library, &replacement, &library_before)?;
    assert_eq!(
        GameMode::from_level(Document::open(first.root())?.level()),
        mode,
        "preset edits must not modify saved maps"
    );
    assert_eq!(
        GameMode::from_level(Document::open(second.root())?.level()),
        mode,
        "copies on other maps are independent"
    );
    second.apply_game_mode(&replacement)?;
    assert!(second.undo(), "preset application is one undoable edit");
    assert_eq!(GameMode::from_level(second.level()), mode);
    assert!(second.redo(), "preset application supports redo");
    assert!(second.level().health.enabled, "explicit opt-in copied");
    let before_invalid = second.raw().clone();
    for invalid in ["0", "10.1", "NaN"] {
        assert!(
            second
                .set_component_field(
                    id,
                    Field::new(
                        Target::GameMode,
                        "walk_speed",
                        "Speed",
                        Kind::Number,
                        "3.75"
                    ),
                    invalid
                )
                .is_err(),
            "invalid speed rejected"
        );
        assert_eq!(
            second.raw(),
            &before_invalid,
            "invalid edit must not change source"
        );
    }
    second.save_all()?;
    let snapshots = crate::engine::package::project::snapshot(second.project(), &|| Ok(()))?;
    assert!(
        snapshots.contains_key(&replacement.project_path()?),
        "project export includes the selected copy"
    );
    check_conflict(&mut first, &mode, &replacement)?;
    assert!(
        original.get("game_mode").is_none(),
        "opening an old map creates no mode"
    );
    Ok(())
}

#[test]
fn zombie_horde_editor_round_rules_save_and_undo_without_losing_placements() -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("places-editor-horde-{}", std::process::id()));
    std::fs::create_dir(&root).map_err(|error| error.to_string())?;
    let fixture = Fixture(root);
    let mut doc = Document::create(&fixture.0.join("map"), "map", "Horde rules")?;
    let mut draft = doc.raw().clone();
    drop(
        draft
            .as_object_mut()
            .ok_or("Expected a map object")?
            .insert(
                "zombie_horde_spawns".into(),
                serde_json::json!([{
                    "id": "draft-spawn",
                    "position": [0.0_f32, 0.0_f32, 0.0_f32]
                }]),
            ),
    );
    doc.accept_edit(draft)?;
    doc.set_zombie_horde_enabled(true)?;
    doc.set_zombie_horde_enabled(false)?;
    assert!(doc.level().game_mode.is_none());

    let mut with_null_rules = doc.raw().clone();
    drop(
        with_null_rules
            .as_object_mut()
            .ok_or("Expected a map object")?
            .insert(
                "game_mode".into(),
                serde_json::json!({"zombie_horde": null}),
            ),
    );
    doc.accept_edit(with_null_rules)?;
    let default_motion = doc.level().game_mode.clone();
    assert!(default_motion.is_some());
    doc.set_zombie_horde_enabled(true)?;
    doc.set_zombie_horde_enabled(false)?;
    assert_eq!(doc.level().game_mode, default_motion);

    let mut original = GameMode::from_level(doc.level());
    original.mode.name = "Custom horde map".into();
    original.mode.walk_speed = 6.0;
    original.health.enabled = true;
    original.tools.crowbar = true;
    doc.apply_game_mode(&original)?;
    doc.set_zombie_horde_enabled(true)?;
    let mut expected = original.clone();
    expected.mode.zombie_horde = Some(crate::engine::game_mode::ZombieHordeSettings::default());
    assert_eq!(GameMode::from_level(doc.level()), expected);

    let count = Field::new(
        Target::ZombieHorde,
        "zombies_per_round",
        "Zombies per round",
        Kind::WholeNumber,
        "20",
    );
    let selection = ObjectId::Prop(0);
    assert!(doc.set_component_field(selection, count, "257").is_err());
    assert_eq!(GameMode::from_level(doc.level()), expected);
    doc.set_component_field(selection, count, "24")?;
    assert_eq!(doc.component_value(selection, count), 24_u16);
    doc.save_all()?;
    let mut reopened = Document::open(doc.root())?;
    assert_eq!(reopened.component_value(selection, count), 24_u16);
    reopened.set_zombie_horde_enabled(false)?;
    assert_eq!(GameMode::from_level(reopened.level()), original);
    assert_eq!(
        reopened.level().zombie_horde_spawns,
        doc.level().zombie_horde_spawns
    );
    assert!(
        reopened
            .set_component_field(selection, count, "25")
            .is_err()
    );
    assert!(reopened.undo());
    assert_eq!(reopened.component_value(selection, count), 24_u16);
    Ok(())
}

fn check_conflict(
    first: &mut Document,
    mode: &GameMode,
    replacement: &GameMode,
) -> Result<(), String> {
    let mode_path = first.root().join(mode.project_path()?.as_str());
    let saved_source =
        std::fs::read(first.root().join("levels/first.json")).map_err(|error| error.to_string())?;
    std::fs::write(&mode_path, replacement.bytes()?).map_err(|error| error.to_string())?;
    first.set_crosshair(false)?;
    assert!(
        first.save_all().is_err(),
        "outside mode edits must stop save"
    );
    assert!(
        Document::open(first.root()).is_err(),
        "outside mode edits must stop reopen"
    );
    assert_eq!(
        std::fs::read(first.root().join("levels/first.json")).map_err(|error| error.to_string())?,
        saved_source,
        "failed save leaves level intact"
    );
    Ok(())
}
