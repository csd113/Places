use super::document::Document;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

mod document;
mod fog;
mod geometry;
mod play_here;

mod gameplay;

mod scripting;

mod components;

mod editor_phase;

mod circuits;
mod flicker;

mod trim;

mod wall_workflow;

mod utility_lights;

mod cinematics;

mod game_modes;

mod deck;

// Single-project tests own their temporary directory only after creation succeeds.
struct Fixture(PathBuf);

impl Fixture {
    fn create(id: &str, title: &str) -> Result<(Self, Document), String> {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "places-editor-{id}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let doc = Document::create(&path, id, title)?;
        Ok((Self(path), doc))
    }

    fn with_level(level: serde_json::Value) -> Result<Self, String> {
        let (fixture, mut doc) = Self::create("entry", "Entry")?;
        doc.accept_edit(level)?;
        doc.save_all()?;
        Ok(fixture)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _cleanup = std::fs::remove_dir_all(&self.0);
    }
}
