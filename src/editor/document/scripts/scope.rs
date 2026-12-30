//! An ordinary scene link is undoable. Manifest links are explicit Save All
//! operations, staged beside the same guarded script and member writes.

use std::collections::BTreeSet;

use crate::editor::document::{Document, Value};
use crate::engine::level::LevelDef;
use crate::engine::project::{ProjectFolder, ProjectManifest, ProjectPath, read_bounded_file};
use crate::engine::scripting::{self, MAX_SOURCE_BYTES};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum ScopeKind {
    Scene,
    Member,
    Project,
}

#[derive(Clone, Copy, Default)]
pub(in crate::editor) struct Links {
    scene: bool,
    member: bool,
    project: bool,
}

impl Links {
    pub(in crate::editor) const fn has(self, kind: ScopeKind) -> bool {
        match kind {
            ScopeKind::Scene => self.scene,
            ScopeKind::Member => self.member,
            ScopeKind::Project => self.project,
        }
    }

    pub(in crate::editor) const fn active(self) -> bool {
        self.scene || self.member || self.project
    }
}

fn managed_paths(raw: &Value) -> impl Iterator<Item = &str> {
    let fixtures = crate::engine::project::flicker::linked_scripts(raw).map(|(_, path)| path);
    let behaviors = raw
        .get("props")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|prop| {
            prop.pointer("/editor_behavior/script")
                .and_then(Value::as_str)
        });
    fixtures.chain(behaviors)
}

fn managed(raw: &Value, name: &str) -> bool {
    managed_paths(raw).any(|path| path.eq_ignore_ascii_case(name))
}

impl Document {
    pub(in crate::editor) fn script_links(&self, name: &str) -> Links {
        let contains = |paths: &[ProjectPath]| paths.iter().any(|path| path.as_str() == name);
        Links {
            scene: contains(&self.level().scripts),
            member: self
                .manifest()
                .levels
                .iter()
                .any(|level| level.id == self.level_id() && contains(&level.scripts)),
            project: contains(&self.manifest().scripts),
        }
    }

    pub(in crate::editor) fn script_label(&self, name: &str) -> String {
        let scope = self.script_links(name);
        let mut labels = Vec::new();
        if !scope.active() {
            labels.push("Unlinked here");
        }
        if scope.project {
            labels.push("Project");
        }
        if scope.member {
            labels.push("Member");
        }
        if scope.scene {
            labels.push("Scene");
        }
        if managed(self.raw(), name) {
            labels.push("Managed");
        }
        if let Some(buffer) = self.scripts.get(name) {
            if buffer.pending {
                labels.push("New");
            }
            if buffer.is_dirty() {
                labels.push("Edited");
            }
        }
        format!("{}   {name}", labels.join(" / "))
    }

    pub(in crate::editor) fn known_modules(&self) -> Vec<String> {
        let mut known: BTreeSet<_> = self.scripts.keys().cloned().collect();
        known.extend(self.script_paths());
        known.extend(
            self.manifest()
                .levels
                .iter()
                .flat_map(|entry| &entry.scripts)
                .chain(
                    self.other_levels
                        .values()
                        .flat_map(|entry| &entry.level().scripts),
                )
                .map(|path| path.as_str().to_owned()),
        );
        known.into_iter().collect()
    }

    /// Explicit source repair only. Opening a detached file must never run it
    /// or add it to a scene, including when its current draft does not compile.
    pub(in crate::editor) fn open_scope_script(&mut self, name: &str) -> Result<(), String> {
        if self.script_links(name).active() {
            return self.open_script(name);
        }
        let path = ProjectPath::new(name.to_owned())?;
        path.require_role("scripts", "luau")?;
        self.check_module_owner(name)?;
        self.open_script_buffer(name)
    }

    pub(in crate::editor) fn change_script_link(
        &mut self,
        name: &str,
        kind: ScopeKind,
    ) -> Result<(), String> {
        let path = ProjectPath::new(name.to_owned())?;
        path.require_role("scripts", "luau")?;
        let adding = !self.script_links(name).has(kind);
        if adding {
            self.check_module_owner(name)?;
        }
        if kind == ScopeKind::Scene {
            return self.change_scene_link(&path, adding);
        }
        let mut manifest = self.manifest().clone();
        let links = if kind == ScopeKind::Project {
            &mut manifest.scripts
        } else {
            &mut manifest
                .levels
                .iter_mut()
                .find(|entry| entry.id == self.level_id())
                .ok_or("Member no longer exists")?
                .scripts
        };
        if adding {
            links.push(path);
        } else {
            links.retain(|link| link != &path);
        }
        manifest.validate()?;
        for member in manifest
            .levels
            .iter()
            .filter(|entry| kind == ScopeKind::Project || entry.id == self.level_id())
        {
            self.inspect_member(&member.id, |_, level| {
                self.check_scope_sources(&manifest, level.clone())
            })
            .map_err(|error| format!("{}: {error}", member.display_name))?;
        }
        self.save_documents(true, Some(self.manifest_output(&manifest)?), None)
    }

    fn change_scene_link(&mut self, path: &ProjectPath, adding: bool) -> Result<(), String> {
        if !adding && managed(self.raw(), path.as_str()) {
            return Err("Detach this generated controller in Behavior or Flicker first. Its source will be preserved.".into());
        }
        let mut raw = self.raw().clone();
        let paths = raw
            .as_object_mut()
            .ok_or("Invalid scene")?
            .entry("scripts")
            .or_insert_with(|| Value::Array(Vec::new()))
            .as_array_mut()
            .ok_or("Invalid scene script list")?;
        if adding {
            paths.push(Value::String(path.as_str().to_owned()));
        } else {
            paths.retain(|value| value.as_str() != Some(path.as_str()));
        }
        let candidate = self.prepare_candidate(raw)?;
        self.check_scope_sources(self.manifest(), candidate.level().clone())?;
        self.commit_candidate(candidate)
    }

    /// Controllers are private to their owning scene even when another
    /// member happens to know or type the path. Prefer unsaved member state.
    fn check_module_owner(&self, name: &str) -> Result<(), String> {
        self.check_owners(&[name], &BTreeSet::new(), None)
    }

    /// Replaying an old scene command cannot take a module back from another
    /// member, or silently turn a shared module into a private controller.
    pub(in crate::editor::document) fn check_restored_script_owners(
        &self,
        raw: &Value,
        level: &LevelDef,
    ) -> Result<(), String> {
        let restoring = level.id == self.level_id();
        if restoring
            && level.scripts == self.level().scripts
            && managed_paths(raw).eq(managed_paths(self.raw()))
        {
            return Ok(());
        }
        let mut owners = BTreeSet::new();
        for path in managed_paths(raw) {
            if !level.scripts.iter().any(|script| script.as_str() == path) {
                return Err(format!(
                    "The controller module '{path}' must be linked to its own scene."
                ));
            }
            if !owners.insert(path) {
                return Err(format!("Multiple controllers cannot own '{path}'."));
            }
        }
        let changes: Vec<_> = level
            .scripts
            .iter()
            .filter(|script| {
                !restoring
                    || !self.level().scripts.contains(script)
                    || owners.contains(script.as_str()) && !managed(self.raw(), script.as_str())
            })
            .map(ProjectPath::as_str)
            .collect();
        self.check_owners(&changes, &owners, Some(&level.id))
    }

    fn check_owners(
        &self,
        paths: &[&str],
        controllers: &BTreeSet<&str>,
        replacing: Option<&str>,
    ) -> Result<(), String> {
        if paths.is_empty() {
            return Ok(());
        }
        let alias = |other: &str| {
            paths
                .iter()
                .any(|&name| other != name && other.eq_ignore_ascii_case(name))
        };
        if self.known_modules().iter().any(|other| alias(other)) {
            return Err("Use the exact spelling of the existing module path".into());
        }
        let declared = self.manifest().scripts.iter().chain(
            self.manifest()
                .levels
                .iter()
                .flat_map(|entry| &entry.scripts),
        );
        for path in declared {
            if controllers.contains(path.as_str()) && paths.contains(&path.as_str()) {
                return Err(format!(
                    "Remove the shared link to '{}' before restoring its controller.",
                    path.as_str()
                ));
            }
        }
        for entry in &self.manifest().levels {
            if replacing == Some(entry.id.as_str()) {
                continue;
            }
            self.inspect_member(&entry.id, |raw, level| {
                if let Some(name) = managed_paths(raw).find(|path| paths.iter().any(|name| name.eq_ignore_ascii_case(path))) {
                    return Err(format!("Open in the owning scene, or detach in Behavior or Flicker before sharing '{name}'."));
                }
                for script in &level.scripts {
                    let path = script.as_str();
                    if alias(path) {
                        return Err("Use the exact spelling of the existing module path".into());
                    }
                    if controllers.contains(path) && paths.contains(&path) {
                        return Err(format!("Remove the scene link to '{path}' before restoring its controller."));
                    }
                }
                Ok(())
            }).map_err(|error| format!("{}: {error}", entry.display_name))?;
        }
        Ok(())
    }

    fn inspect_member(
        &self,
        id: &str,
        inspect: impl FnOnce(&Value, &LevelDef) -> Result<(), String>,
    ) -> Result<(), String> {
        let cached = if id == self.level_id() {
            Some(&self.selected)
        } else {
            self.other_levels.get(id)
        };
        if let Some(live) = cached {
            return inspect(live.raw(), live.level());
        }
        let snapshot = self.inspect_source(id)?;
        inspect(&snapshot.raw, &snapshot.level)
    }

    pub(in crate::editor::document) fn check_scope_sources(
        &self,
        manifest: &ProjectManifest,
        mut level: LevelDef,
    ) -> Result<(), String> {
        ProjectFolder::attach_manifest_scripts(manifest, &mut level, |path| {
            self.module_source(path)
        })?;
        scripting::check_level(&level)
    }

    pub(in crate::editor::document) fn module_source(
        &self,
        path: &ProjectPath,
    ) -> Result<String, String> {
        path.require_role("scripts", "luau")?;
        if let Some(text) = self.script_text(path.as_str()) {
            return Ok(text.to_owned());
        }
        let bytes = read_bounded_file(&self.project.resolve(path)?, MAX_SOURCE_BYTES)?;
        String::from_utf8(bytes).map_err(|error| format!("{}: {error}", path.as_str()))
    }
}
