//! The embedded test sees the selected map and unsaved scripts without publishing either.
use crate::editor::{Document, document::ObjectKind};
use std::{fs, path::PathBuf};
struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleaned = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn test_snapshot_keeps_unsaved_edits_and_history_separate_from_disk() -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("places-play-here-{}", std::process::id()));
    let fixture = Fixture(root);
    let mut doc = Document::create(&fixture.0, "play_here", "Play here")?;
    let first = doc.level_id().to_string();
    doc.add_level("second")?;
    doc.select_level(&first)?;
    let source = doc.root().join("levels").join(format!("{first}.json"));
    let saved = fs::read(&source).map_err(|error| error.to_string())?;
    let script = doc.create_script()?;
    let script_path = doc.root().join(&script);
    let original = fs::read(&script_path).map_err(|error| error.to_string())?;
    let edit = "return { start = function() end }";
    doc.set_script_text(&script, edit.into())?;
    let walls = doc.level().walls.len();
    let _wall = doc.add(ObjectKind::Wall, [2.0, 0.0, 2.0], None)?;
    let _second = doc.add(ObjectKind::Wall, [4.0, 0.0, 2.0], None)?;
    assert!(doc.undo(), "fixture provides an independent redo step");
    let before = (
        doc.raw().clone(),
        doc.is_dirty(),
        doc.can_undo(),
        doc.can_redo(),
    );
    let snapshot = doc.level_with_scripts()?;
    assert_eq!(snapshot.id, first);
    assert_eq!(snapshot.walls.len(), walls.saturating_add(1));
    let [module] = snapshot.script_sources.as_slice() else {
        return Err("expected only the script linked to this level".into());
    };
    assert_eq!(module.source, edit);
    assert_eq!(
        fs::read(script_path).map_err(|error| error.to_string())?,
        original
    );
    assert_eq!(
        before,
        (
            doc.raw().clone(),
            doc.is_dirty(),
            doc.can_undo(),
            doc.can_redo()
        ),
        "preparing a test must preserve the document and undo/redo"
    );
    assert_eq!(
        saved,
        fs::read(&source).map_err(|error| error.to_string())?,
        "preparing a test must not write the saved source"
    );
    doc.select_level("second")?;
    let second = doc.level_with_scripts()?;
    assert_eq!(second.id, "second");
    assert!(
        second.script_sources.is_empty(),
        "scripts must not cross levels"
    );
    Ok(())
}
