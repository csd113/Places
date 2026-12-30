//! Script buffers share project conflict checks and atomic publication. Invalid
//! source may be saved for later editing; Check/Build requires valid Luau.

mod scope;
pub(in crate::editor) use scope::{Links, ScopeKind};

use super::{ChangeSet, Document, LevelDef, save};
use crate::engine::project::{ProjectPath, read_bounded_file};
use crate::engine::scripting::{MAX_SOURCE_BYTES, ScriptSource};

pub(super) struct ScriptDocument {
    pub(super) path: std::path::PathBuf,
    pub(super) disk: Vec<u8>,
    pub(super) pending: bool,
    pub text: String,
    undo: std::collections::VecDeque<String>,
    redo: Vec<String>,
}
impl ScriptDocument {
    pub(super) fn heap_charge(&self) -> usize {
        self.disk
            .capacity()
            .saturating_add(self.text.capacity())
            .saturating_add(
                self.undo
                    .iter()
                    .chain(&self.redo)
                    .map(String::capacity)
                    .fold(0_usize, usize::saturating_add),
            )
    }
    pub fn is_dirty(&self) -> bool {
        self.text.as_bytes() != self.disk
    }
}

impl Document {
    #[must_use]
    pub fn script_paths(&self) -> Vec<String> {
        let mut paths: Vec<_> = self
            .manifest()
            .scripts
            .iter()
            .chain(
                self.manifest()
                    .levels
                    .iter()
                    .filter(|level| level.id == self.level_id())
                    .flat_map(|level| &level.scripts),
            )
            .chain(&self.level().scripts)
            .map(|path| path.as_str().to_string())
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// # Errors
    /// Stages an in-memory module and links it in one level history entry.
    pub fn create_script(&mut self) -> Result<String, String> {
        self.create_script_edit(self.raw().clone(),
            "--!strict\n-- Add start, update, or named event handlers.\n-- Save scalar state here if the module becomes stateful.\nreturn {\n    checkpoint_state = function() return {} end,\n    restore_state = function(state) end,\n}\n",
            |_raw, _path| Ok(()))
    }

    pub(super) fn create_script_edit(
        &mut self,
        mut raw: serde_json::Value,
        source: &str,
        configure: impl Fn(&mut serde_json::Value, &str) -> Result<(), String>,
    ) -> Result<String, String> {
        if source.len() > usize::try_from(MAX_SOURCE_BYTES).unwrap_or(0) {
            return Err("Script exceeds 64 KiB".into());
        }
        self.admit_script_buffer()?;
        for number in 1..=1000u16 {
            let relative = format!("scripts/{}_{number}.luau", self.level_id());
            let path = self.root().join(&relative);
            if self
                .scripts
                .keys()
                .any(|name| name.eq_ignore_ascii_case(&relative))
                || !save::available(self.root(), &path)?
            {
                continue;
            }
            let paths = raw
                .as_object_mut()
                .ok_or("Invalid level")?
                .entry("scripts")
                .or_insert_with(|| serde_json::json!([]))
                .as_array_mut()
                .ok_or("Invalid scripts")?;
            if paths.len() >= 16 {
                return Err("Maximum 16 modules per map".into());
            }
            paths.push(serde_json::json!(relative));
            configure(&mut raw, &relative)?;
            let buffer = ScriptDocument {
                path,
                pending: true,
                disk: source.as_bytes().to_vec(),
                text: source.into(),
                undo: std::collections::VecDeque::new(),
                redo: Vec::new(),
            };
            self.admit_document_bytes(
                buffer
                    .heap_charge()
                    .saturating_add(super::history::value_heap_charge(&raw))
                    .saturating_add(self.selected.byte_count().saturating_mul(2)),
            )?;
            let edit = self.prepare_candidate(raw)?;
            self.admit_created_module(edit.level(), &relative, source)?;
            // Module creation is part of the command, and remains in memory
            // across undo/redo. Only explicit save may publish the new file.
            self.commit_candidate(edit)?;
            drop(self.scripts.insert(relative.clone(), buffer));
            return Ok(relative);
        }
        Err("No unique script filename available".into())
    }

    /// Check only the new module's initialization. Other linked buffers can
    /// still contain unfinished source, but the aggregate project limits apply.
    fn admit_created_module(
        &self,
        level: &LevelDef,
        name: &str,
        source: &str,
    ) -> Result<(), String> {
        let mut snapshot = level.clone();
        self.project.attach_scripts_from(&mut snapshot, |path| {
            if path.as_str() == name {
                Ok(source.to_owned())
            } else {
                self.module_source(path)
            }
        })?;
        crate::engine::scripting::validate_sources(&snapshot)?;
        let module = snapshot
            .script_sources
            .iter()
            .find(|module| module.path.as_str() == name)
            .ok_or("The generated module was not attached to the candidate scene")?;
        crate::engine::scripting::check(std::slice::from_ref(module))
    }

    fn admit_script_buffer(&self) -> Result<(), String> {
        if self.scripts.len() >= 64 {
            return Err(
                "At most 64 source buffers may be open; save and reopen project to release buffers"
                    .into(),
            );
        }
        Ok(())
    }

    /// # Errors
    /// Open a declared module from the selected map's source list.
    pub fn open_script(&mut self, name: &str) -> Result<(), String> {
        if !self.script_links(name).active() {
            return Err("Script is not linked to this level".into());
        }
        self.open_script_buffer(name)
    }

    fn open_script_buffer(&mut self, name: &str) -> Result<(), String> {
        let module = ProjectPath::new(name.into())?;
        module.require_role("scripts", "luau")?;
        if self.scripts.contains_key(name) {
            return Ok(());
        }
        self.admit_script_buffer()?;
        self.admit_document_bytes(
            usize::try_from(MAX_SOURCE_BYTES)
                .unwrap_or(usize::MAX)
                .saturating_mul(2),
        )?;
        let path = self.project.resolve(&module)?;
        if self.scripts.values().any(|buffer| buffer.path == path) {
            return Err("Use the original spelling of the open module path".into());
        }
        let disk = read_bounded_file(&path, MAX_SOURCE_BYTES)?;
        let text = String::from_utf8(disk.clone()).map_err(|e| e.to_string())?;
        drop(self.scripts.insert(
            name.into(),
            ScriptDocument {
                path,
                pending: false,
                disk,
                text,
                undo: std::collections::VecDeque::new(),
                redo: Vec::new(),
            },
        ));
        Ok(())
    }

    #[must_use]
    pub fn script_text(&self, name: &str) -> Option<&str> {
        self.scripts.get(name).map(|script| script.text.as_str())
    }

    /// # Errors
    /// Edits a bounded UTF-8 buffer without touching disk or the viewport.
    pub fn set_script_text(&mut self, name: &str, text: String) -> Result<(), String> {
        if text.len() > usize::try_from(MAX_SOURCE_BYTES).unwrap_or(0) {
            return Err("Script exceeds 64 KiB".into());
        }
        if self.script_text(name) == Some(text.as_str()) {
            return Ok(());
        }
        self.admit_document_bytes(text.capacity())?;
        let script = self.scripts.get_mut(name).ok_or("Open script first")?;
        script
            .undo
            .push_back(std::mem::replace(&mut script.text, text));
        script.redo.clear();
        while script.undo.len() > 16 {
            drop(script.undo.pop_front());
        }
        self.changed(ChangeSet::script());
        Ok(())
    }

    /// Restores a bounded source edit; scene undo remains independent.
    pub fn script_history(&mut self, name: &str, redo: bool) -> bool {
        let Some(script) = self.scripts.get_mut(name) else {
            return false;
        };
        let next = if redo {
            script.redo.pop()
        } else {
            script.undo.pop_back()
        };
        let Some(text) = next else {
            return false;
        };
        let previous = std::mem::replace(&mut script.text, text);
        if redo {
            script.undo.push_back(previous);
        } else {
            script.redo.push(previous);
        }
        self.changed(ChangeSet::script());
        true
    }

    /// Script checks and Test Map must see the same unsaved scene and buffers.
    pub(in crate::editor) fn level_with_scripts(&self) -> Result<LevelDef, String> {
        let mut level = self.level().clone();
        self.project
            .attach_scripts_from(&mut level, |path| self.module_source(path))?;
        crate::engine::scripting::validate_sources(&level)?;
        Ok(level)
    }

    /// # Errors
    /// Checks all selected source buffers and named action exports in a bounded VM.
    pub fn check_scripts(&self) -> Result<(), String> {
        crate::engine::scripting::check_level(&self.level_with_scripts()?)
    }

    /// A source-only check never makes a detached buffer visible to a scene.
    pub(in crate::editor) fn check_detached_script(&self, name: &str) -> Result<(), String> {
        if self.script_links(name).active() {
            return Err("The module is linked. Check its scene instead.".into());
        }
        let path = ProjectPath::new(name.to_owned())?;
        path.require_role("scripts", "luau")?;
        let source = self
            .script_text(name)
            .ok_or("Open the module first")?
            .to_owned();
        crate::engine::scripting::check(&[ScriptSource { path, source }])
    }

    /// # Errors
    /// Lists exported handlers from the current bounded buffer for trigger linking.
    pub fn script_handlers(&self, name: &str) -> Result<Vec<String>, String> {
        if !self.script_links(name).active() {
            return Err("This module is no longer linked to the current scene".into());
        }
        let path = ProjectPath::new(name.to_owned())?;
        let source = self.module_source(&path)?;
        let mut handlers = crate::engine::scripting::handlers(&ScriptSource { path, source })?;
        // Checkpoint hooks use the scalar-table ABI, never the event API.
        handlers
            .retain(|handler| !matches!(handler.as_str(), "restore_state" | "checkpoint_state"));
        Ok(handlers)
    }

    pub(super) fn check_script_links(&self, document: &super::LevelDocument) -> Result<(), String> {
        let check = |path: &ProjectPath| {
            path.require_role("scripts", "luau")?;
            if !self
                .scripts
                .get(path.as_str())
                .is_some_and(|script| script.pending)
            {
                drop(self.project.resolve(path)?);
            }
            Ok::<(), String>(())
        };
        for (index, name) in crate::engine::project::flicker::linked_scripts(document.raw()) {
            ProjectPath::new(name.into())
                .and_then(|reference| check(&reference))
                .map_err(|error| {
                    format!("ceiling_lights[{index}].editor_flicker.script: {name:?}: {error}")
                })?;
        }
        for path in &document.level().scripts {
            check(path)?;
        }
        Ok(())
    }

    pub(super) fn preflight_scripts(&self) -> Result<(), String> {
        for (name, script) in &self.scripts {
            if script.pending {
                if (self.linked(name, true) || script.is_dirty())
                    && !save::available(self.root(), &script.path)?
                {
                    return Err(format!(
                        "A different script already uses '{name}'. Preserve it before saving."
                    ));
                }
                continue;
            }
            let resolved = self.project.resolve(&ProjectPath::new(name.clone())?)?;
            if resolved != script.path
                || read_bounded_file(&resolved, MAX_SOURCE_BYTES)? != script.disk
            {
                return Err(format!(
                    "Script changed outside editor; reopen project before saving: {name}"
                ));
            }
        }
        Ok(())
    }

    pub(super) fn linked(&self, name: &str, all: bool) -> bool {
        std::iter::once(&self.selected)
            .chain(self.other_levels.values().filter(|_| all))
            .any(|member| {
                member
                    .level()
                    .scripts
                    .iter()
                    .any(|path| path.as_str() == name)
            })
    }
}
