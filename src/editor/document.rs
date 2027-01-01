//! Authoring documents keep raw JSON authoritative. Typed engine data is a
//! validated view, never the serialization source: future/unsupported fields
//! therefore survive ordinary edits and saves.

pub(crate) mod behavior;
pub(crate) mod cinematics;
pub(crate) mod circuits;
mod commands;
pub(crate) mod components;
mod dragging;
pub(crate) mod flicker;
mod fog;
mod game_modes;
pub(super) mod gameplay;
mod geometry;
mod history;
mod identity;
pub(super) use history::value_heap_charge;
mod local_floor;
mod member_publication;
pub(crate) mod room_resize;
pub(crate) mod wall_edit;
pub(super) mod zombie_horde;
pub(super) use objects::array_mut as record_array_mut;
pub(crate) mod intent;
pub(crate) mod mounting;
pub(super) mod objects;
pub(super) mod persistence;
pub(super) mod physics_placement;
mod project;
mod prop_hunt;
pub(super) mod references;
mod save;
pub(super) mod scripts;
pub(crate) mod signs;
mod source;
mod templates;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::engine::assets::AssetCatalog;
use crate::engine::level::LevelDef;
use crate::engine::project::{
    BuiltinAssetKind, BuiltinAssetRef, ProjectFolder, ProjectManifest, validate_level_assets,
};

pub(super) use commands::{ChangeSet, PreparedEdit};
pub use gameplay::GameplaySetting;
pub(super) use identity::{EditRevision, ObjectHandle};
pub use objects::{ObjectId, ObjectInfo, ObjectKind, Transform};
pub(super) use project::NewLevel;

use persistence::LevelDocument;

pub(super) const DEFAULT_FIXTURE: &str = "core:fluorescent_panel_01";

/// A private working copy can track its own successful writes without
/// treating arbitrary files discovered in the project as editor outputs.
pub(super) trait SavedOutput: Send + Sync {
    fn published(
        &self,
        path: &Path,
        created_parent: bool,
        size: u64,
        digest: &str,
        identity: Result<crate::engine::package::world::PackageFileIdentity, String>,
    );
}

/// One open project, retaining an independent document/history for each visited
/// level. Merely switching levels never writes or discards edits.
pub struct Document {
    project: ProjectFolder,
    revision: EditRevision,
    changes: Option<ChangeSet>,
    wall_mounts: wall_edit::support::Measurements,
    focus: super::focus::Focus,
    scripts: BTreeMap<String, scripts::ScriptDocument>,
    manifest_bytes: Vec<u8>,
    recovery_notice: Option<String>,
    pub(super) saved_output: Option<Box<dyn SavedOutput>>,
    pub(super) published_edits: bool,
    selected: LevelDocument,
    other_levels: BTreeMap<String, LevelDocument>,
}

const MAX_DOCUMENT_HEAP_CHARGE: usize = 256 * 1024 * 1024;

fn document_memory_error() -> String {
    "Editor document memory budget reached (256 MiB charged heap). Unsaved maps and undo/redo are preserved; save and reopen the project to release history before opening or editing more content.".into()
}

impl Document {
    pub(super) fn add_escalator(
        &mut self,
        fit: crate::engine::escalator::Fit,
    ) -> Result<ObjectId, String> {
        use crate::engine::escalator::MODEL;
        let mut raw = self.raw().clone();
        let [x, world_y, z] = fit.origin.to_array();
        let floor_y = crate::engine::level::LevelSurfaces::new(self.level())
            .floor_y_at(x, z)
            .ok_or("Escalator base must be inside the room")?;
        let id = objects::add(
            &mut raw,
            self.level(),
            ObjectKind::Prop,
            [x, world_y - floor_y, z],
            Some(MODEL),
        )?;
        objects::apply_mechanism_preset(&mut raw, id, MODEL)?;
        let prop = objects::object_mut(&mut raw, id)?;
        objects::set_number(prop, "rotation_degrees", fit.yaw);
        drop(prop.insert(
            "escalator".into(),
            serde_json::json!({"rise":fit.dimensions.rise,"placement":fit.placement}),
        ));
        self.accept_edit(raw)?;
        Ok(id)
    }

    fn heap_charge(&self) -> usize {
        std::iter::once(&self.selected)
            .chain(self.other_levels.values())
            .map(LevelDocument::heap_charge)
            .chain(
                self.scripts
                    .values()
                    .map(scripts::ScriptDocument::heap_charge),
            )
            .fold(0_usize, usize::saturating_add)
    }

    fn admit_document_bytes(&mut self, additional: usize) -> Result<(), String> {
        while self.heap_charge().saturating_add(additional) > MAX_DOCUMENT_HEAP_CHARGE {
            let clean = self
                .other_levels
                .iter()
                .find(|(_, document)| !document.is_dirty() && document.history().usage().0 == 0)
                .map(|(id, _)| id.clone());
            let Some(id) = clean else {
                return Err(document_memory_error());
            };
            drop(self.other_levels.remove(&id));
        }
        Ok(())
    }
    /// Opens the manifest or project folder using the shared confined API.
    ///
    /// # Errors
    /// Rejects unsupported schemas, malformed scenes and unsafe project paths.
    pub fn open(path: &Path) -> Result<Self, String> {
        Self::open_member(path, None)
    }

    fn open_member(path: &Path, id: Option<&str>) -> Result<Self, String> {
        let (root, _) = ProjectFolder::resolve_manifest(path)?;
        save::ensure_idle(&root)?;
        member_publication::ensure_idle(&root)?;
        let (project, manifest_bytes) = ProjectFolder::open_snapshot(path)?;
        let selected = LevelDocument::open(&project, id, |charge| {
            if charge > MAX_DOCUMENT_HEAP_CHARGE {
                Err(document_memory_error())
            } else {
                Ok(())
            }
        })?;
        save::ensure_idle(project.root())?;
        Ok(Self {
            project,
            revision: EditRevision::fresh(),
            changes: None,
            wall_mounts: wall_edit::support::Measurements::default(),
            focus: super::focus::Focus::default(),
            scripts: BTreeMap::new(),
            manifest_bytes,
            recovery_notice: None,
            saved_output: None,
            published_edits: false,
            selected,
            other_levels: BTreeMap::new(),
        })
    }

    pub(super) fn open_with_recovery(path: &Path, id: Option<&str>) -> Result<Self, String> {
        let (root, _) = ProjectFolder::resolve_manifest(path)?;
        let mut stages = crate::engine::perf::loading::StageTimer::new("editor-open");
        let restored = save::recover(&root)?;
        stages.step("recovery");
        let mut document = Self::open_member(path, id)?;
        stages.step("document");
        document.recovery_notice = restored
            .then(|| "Restored the previous saved revision after an interrupted save.".into());
        Ok(document)
    }

    pub(super) fn recovery_notice(&self) -> Option<&str> {
        self.recovery_notice.as_deref()
    }

    /// Creates a new folder with one small floor/ceiling and a built-in light.
    /// The parent must exist; an existing destination is never overwritten.
    ///
    /// # Errors
    /// Rejects invalid IDs, existing destinations and filesystem failures.
    pub fn create(path: &Path, id: &str, name: &str) -> Result<Self, String> {
        persistence::create_project(path, id, name, None)?;
        Self::open(path)
    }

    #[must_use]
    pub const fn project(&self) -> &ProjectFolder {
        &self.project
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        self.project.root()
    }

    #[must_use]
    pub const fn manifest(&self) -> &ProjectManifest {
        self.project.manifest()
    }

    #[must_use]
    pub fn level_id(&self) -> &str {
        &self.selected.level().id
    }

    pub(super) fn level_title(&self) -> &str {
        self.manifest()
            .level(Some(self.level_id()))
            .ok()
            .map(|level| level.display_name.as_str())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| self.level_id())
    }

    pub(super) fn editor_title(&self) -> String {
        let project = &self.manifest().name;
        let title = self.level_title();
        if project == title {
            title.to_owned()
        } else {
            format!("{project} / {title}")
        }
    }

    /// Resolves the selected map's actual source file on every call.
    ///
    /// # Errors
    /// Returns a missing/unsafe source or manifest entry error.
    pub fn selected_source_path(&self) -> Result<PathBuf, String> {
        let level = self.project.manifest().level(Some(self.level_id()))?;
        self.project.resolve(&level.source)
    }

    pub fn level_ids(&self) -> impl Iterator<Item = &str> {
        self.project
            .manifest()
            .levels
            .iter()
            .map(|level| level.id.as_str())
    }

    // Reference checks inspect one uncached member at a time without
    // evicting the user's history or changing the active document.
    fn inspect_source(&self, id: &str) -> Result<crate::engine::project::LevelSource, String> {
        self.project.read_level_with_admission(Some(id), |bytes| {
            let additional = source::opening_charge(bytes)?;
            if self.heap_charge().saturating_add(additional) > MAX_DOCUMENT_HEAP_CHARGE {
                return Err(document_memory_error());
            }
            Ok(())
        })
    }

    /// Prefer the live sibling over its disk snapshot without mutating selection.
    pub(super) fn member_level(&self, id: &str) -> Result<std::borrow::Cow<'_, LevelDef>, String> {
        use std::borrow::Cow;
        if id == self.level_id() {
            return Ok(Cow::Borrowed(self.level()));
        }
        if let Some(member) = self.other_levels.get(id) {
            return Ok(Cow::Borrowed(member.level()));
        }
        self.inspect_source(id)
            .map(|snapshot| Cow::Owned(snapshot.level))
    }

    /// Selects a declared level, retaining every visited level's unsaved edits.
    ///
    /// # Errors
    /// Leaves the current level intact if the new source cannot be read.
    pub fn select_level(&mut self, id: &str) -> Result<(), String> {
        if id == self.level_id() {
            return Ok(());
        }
        let next = if let Some(cached) = self.other_levels.remove(id) {
            cached
        } else {
            let project = self.project.clone();
            LevelDocument::open(&project, Some(id), |charge| {
                self.admit_document_bytes(charge)
            })?
        };
        let previous = std::mem::replace(&mut self.selected, next);
        self.revision = EditRevision::fresh();
        self.changes = None;
        self.focus = super::focus::Focus::default();
        drop(
            self.other_levels
                .insert(previous.level().id.clone(), previous),
        );
        Ok(())
    }

    pub(super) fn resource_snapshot(&self) -> serde_json::Value {
        let (documents, revisions, history_bytes) = std::iter::once(&self.selected)
            .chain(self.other_levels.values())
            .fold(
                (0_usize, 0_usize, 0_usize),
                |(documents, revisions, bytes), d| {
                    let (count, size) = d.history().usage();
                    (
                        documents.saturating_add(1),
                        revisions.saturating_add(count),
                        bytes.saturating_add(size),
                    )
                },
            );
        serde_json::json!({"documents":documents,"history_revisions":revisions,"history_serialized_bytes":history_bytes,"document_heap_charge":self.heap_charge(),"document_heap_budget":MAX_DOCUMENT_HEAP_CHARGE,"history_policy":"64 revisions / 32 MiB per stack; 256 MiB aggregate document admission; unsaved work and histories pinned"})
    }

    #[must_use]
    pub const fn level(&self) -> &LevelDef {
        self.selected.level()
    }

    #[must_use]
    pub const fn raw(&self) -> &Value {
        self.selected.raw()
    }

    #[must_use]
    pub fn objects(&self) -> &[ObjectInfo] {
        &self.selected.objects
    }

    /// Changes this map's crosshair default through ordinary undo/save history.
    /// # Errors
    /// Rejects invalid resulting level data.
    pub fn set_saving(&mut self, enabled: bool) -> Result<(), String> {
        let mut edited = self.raw().clone();
        drop(
            edited
                .as_object_mut()
                .ok_or("Invalid level")?
                .insert("saving".into(), Value::Bool(enabled)),
        );
        self.accept_edit(edited)
    }

    /// Changes this map's crosshair default through ordinary history.
    /// # Errors
    /// Rejects invalid resulting level data.
    pub fn set_crosshair(&mut self, enabled: bool) -> Result<(), String> {
        let mut edited = self.raw().clone();
        let object = edited
            .as_object_mut()
            .ok_or("Level source must be an object")?;
        drop(object.insert("crosshair".into(), Value::Bool(enabled)));
        self.accept_edit(edited)
    }

    /// Returns authored coordinates. Prop Y remains relative to its floor;
    /// prop size is its uniform scale repeated on all three axes.
    ///
    /// # Errors
    /// Rejects stale selections after deletion or undo.
    pub fn transform(&self, id: ObjectId) -> Result<Transform, String> {
        objects::transform(self.level(), id)
    }

    /// Applies a transform and its attached edits in one undo step. Isolated
    /// rooms carry their contents, and room dimensions fit their perimeter.
    /// Axis-aligned geometry accepts quarter-turn footprint rotations only.
    ///
    /// # Errors
    /// Rejects invalid numbers, unsupported rotations and invalid scene edits.
    pub fn set_transform(&mut self, id: ObjectId, transform: Transform) -> Result<(), String> {
        let edit = self.prepare_transform(id, transform)?;
        self.commit_candidate(edit)
    }

    /// Validates the complete attachment edit without changing source/history.
    /// # Errors
    /// Rejects unsupported transforms and invalid resulting scene geometry.
    pub fn preview_transform(
        &self,
        id: ObjectId,
        transform: Transform,
    ) -> Result<LevelDef, String> {
        self.transform_candidate(id, transform)
            .map(|(_, level)| level)
    }

    pub(in crate::editor) fn transform_candidate(
        &self,
        id: ObjectId,
        transform: Transform,
    ) -> Result<(Value, LevelDef), String> {
        let edit = self.prepare_transform(id, transform)?;
        Ok(edit.into_preview())
    }

    pub(super) fn prepare_transform(
        &self,
        id: ObjectId,
        transform: Transform,
    ) -> Result<PreparedEdit, String> {
        self.prepare_placement(id, transform, None)
    }

    pub(super) fn prepare_placement(
        &self,
        id: ObjectId,
        transform: Transform,
        catalog: Option<&AssetCatalog>,
    ) -> Result<PreparedEdit, String> {
        self.prepare_candidate(self.transform_raw(id, transform, catalog)?)
    }

    fn transform_raw(
        &self,
        id: ObjectId,
        transform: Transform,
        catalog: Option<&AssetCatalog>,
    ) -> Result<Value, String> {
        if let ObjectId::Wall(index) = id {
            return wall_edit::edit_raw(self.raw(), self.level(), index, transform);
        }
        let mut edited = self.raw().clone();
        objects::set_transform(&mut edited, self.level(), id, transform)?;
        if let ObjectId::Room(index) = id {
            self.fit_room_record(&mut edited, index, catalog, transform.yaw_degrees)?;
        }
        Ok(edited)
    }

    /// Adds one room, wall or built-in prop at authored coordinates.
    /// `asset` optionally selects the floor/wall material or prop model.
    ///
    /// # Errors
    /// Rejects invalid coordinates or an invalid resulting scene.
    pub fn add(
        &mut self,
        kind: ObjectKind,
        position: [f32; 3],
        asset: Option<&str>,
    ) -> Result<ObjectId, String> {
        let mut edited = self.raw().clone();
        let id = objects::add(&mut edited, self.level(), kind, position, asset)?;
        self.accept_edit(edited)?;
        Ok(id)
    }

    /// Adds a validated built-in asset and captures catalog collision dimensions,
    /// solidity, placement physics and attached lights in the same undo step.
    ///
    /// # Errors
    /// Rejects incompatible assets, missing prop dimensions or invalid edits.
    pub fn add_with_catalog(
        &mut self,
        kind: ObjectKind,
        position: [f32; 3],
        asset: Option<&str>,
        catalog: &AssetCatalog,
    ) -> Result<ObjectId, String> {
        let (edited, id) = self.catalog_add_candidate(kind, position, asset, catalog)?;
        self.accept_edit(edited)?;
        Ok(id)
    }

    pub(super) fn add_mounted_model(
        &mut self,
        kind: ObjectKind,
        position: [f32; 3],
        asset: &str,
        catalog: &AssetCatalog,
        step: Option<f32>,
        load: impl FnOnce(&str) -> Result<std::sync::Arc<crate::engine::props::LoadedPropAsset>, String>,
    ) -> Result<ObjectId, String> {
        if !matches!(kind, ObjectKind::Prop | ObjectKind::Entity) {
            return Err("Select a prop or actor to mount".into());
        }
        let (mut edited, id) = self.catalog_add_candidate(kind, position, Some(asset), catalog)?;
        mounting::seat_new_model(self.level(), &mut edited, id, catalog, step, load)?;
        self.accept_edit(edited)?;
        Ok(id)
    }

    /// The hit and the model bounds are measured in the active viewport.
    /// Only X/Z snap. Convert the chosen storey's absolute height to the
    /// floor-relative convention before fitting the model's contact points.
    pub(super) fn floor_prop_candidate(
        &self,
        model: &str,
        [x, y, z]: [f32; 3],
        catalog: &AssetCatalog,
        bounds: crate::engine::spatial::Aabb,
    ) -> Result<(Value, ObjectId), String> {
        let base = crate::engine::level::LevelSurfaces::new(self.level())
            .floor_y_at(x, z)
            .ok_or("The snapped position is outside the floor. Move inward or turn off snap.")?;
        let (mut raw, id) =
            self.catalog_add_candidate(ObjectKind::Prop, [x, y - base, z], Some(model), catalog)?;
        mounting::seat_candidate(self.level(), &mut raw, id, None, bounds)?;
        Ok((raw, id))
    }

    fn catalog_add_candidate(
        &self,
        kind: ObjectKind,
        position: [f32; 3],
        asset: Option<&str>,
        catalog: &AssetCatalog,
    ) -> Result<(Value, ObjectId), String> {
        let model = asset.unwrap_or(if kind == ObjectKind::Entity {
            "mannequin"
        } else {
            "core:chair"
        });
        if matches!(kind, ObjectKind::Prop | ObjectKind::Entity)
            || (asset.is_some()
                && matches!(
                    kind,
                    ObjectKind::Room
                        | ObjectKind::Wall
                        | ObjectKind::Ramp
                        | ObjectKind::FloorRegion
                ))
        {
            BuiltinAssetRef {
                kind: if matches!(kind, ObjectKind::Prop | ObjectKind::Entity) {
                    BuiltinAssetKind::Model
                } else {
                    BuiltinAssetKind::Material
                },
                id: model.into(),
            }
            .validate(catalog, None)?;
        }
        let mut edited = self.raw().clone();
        let id = objects::add(&mut edited, self.level(), kind, position, asset)?;
        if matches!(kind, ObjectKind::Prop | ObjectKind::Entity) {
            let entry = catalog.placeable(model).ok_or("Choose a built-in prop")?;
            let size = entry
                .size
                .ok_or("The selected prop has no catalog dimensions")?;
            objects::set_prop_collision(&mut edited, id, size, entry.solid)?;
            if let Some(profile) = &entry.editor_placement_physics {
                let physics = serde_json::to_value(profile).map_err(|error| error.to_string())?;
                drop(objects::object_mut(&mut edited, id)?.insert("physics".into(), physics));
            }
            if !entry.editor_placement_lights.is_empty() {
                let lights = serde_json::to_value(&entry.editor_placement_lights)
                    .map_err(|error| error.to_string())?;
                drop(objects::object_mut(&mut edited, id)?.insert("lights".into(), lights));
            }
            objects::apply_mechanism_preset(&mut edited, id, model)?;
        }
        Ok((edited, id))
    }

    /// Deletes the selected object; semantic references must remain valid.
    ///
    /// # Errors
    /// Rejects stale selections or deletion that breaks scene references.
    pub fn delete(&mut self, id: ObjectId) -> Result<(), String> {
        self.delete_with_circuits(id)
    }

    /// Copies a basic object with a small offset. Passive props receive a new
    /// explicit identity; active gameplay instances require later tooling.
    ///
    /// # Errors
    /// Rejects stale selections, active instances or invalid duplicates.
    pub fn duplicate(&mut self, id: ObjectId) -> Result<ObjectId, String> {
        let mut edited = self.raw().clone();
        let copy = objects::duplicate(&mut edited, self.level(), id)?;
        self.accept_edit(edited)?;
        Ok(copy)
    }

    /// Changes a room's floor material or a wall's default face material.
    ///
    /// # Errors
    /// Rejects props, stale selections or invalid material identities.
    pub fn set_material(&mut self, id: ObjectId, material: &str) -> Result<(), String> {
        if !Self::supports_surface_material(id) {
            return Err("Select a room or wall to change its material".into());
        }
        self.set_object_string(id, "material", material)
    }

    pub(super) const fn supports_surface_material(id: ObjectId) -> bool {
        matches!(
            id,
            ObjectId::Column(_)
                | ObjectId::Pillar(_)
                | ObjectId::ArcWall(_)
                | ObjectId::Room(_)
                | ObjectId::Wall(_)
                | ObjectId::WallSegment(_)
                | ObjectId::Ramp(_)
                | ObjectId::FloorRegion(_)
                | ObjectId::Door(_)
        )
    }

    pub(super) fn set_door_style(&mut self, id: ObjectId, style: &str) -> Result<(), String> {
        if !matches!(id, ObjectId::Door(_)) {
            return Err("Select a door first".into());
        }
        self.set_object_string(id, "kind", style)
    }
    pub(super) fn set_ceiling_material(
        &mut self,
        id: ObjectId,
        material: &str,
    ) -> Result<(), String> {
        if !matches!(id, ObjectId::Room(_)) {
            return Err("Select a room ceiling first".into());
        }
        self.set_object_string(id, "ceiling_material", material)
    }

    /// Changes the model of a passive prop without replacing its other data.
    ///
    /// # Errors
    /// Rejects non-props, active instances or invalid scene changes.
    pub fn set_model(&mut self, id: ObjectId, model: &str) -> Result<(), String> {
        let ObjectId::Prop(index) = id else {
            return Err("Select a prop to change its model".into());
        };
        objects::require_passive_prop(self.level(), index)?;
        let mut edited = self.raw().clone();
        objects::pin_prop_ids(&mut edited, self.level())?;
        objects::set_string(&mut edited, id, "model", model)?;
        self.accept_edit(edited)
    }

    fn set_object_string(&mut self, id: ObjectId, key: &str, value: &str) -> Result<(), String> {
        let mut edited = self.raw().clone();
        objects::set_string(&mut edited, id, key, value)?;
        self.accept_edit(edited)
    }

    pub(crate) fn check_locked_edit(&self, edited: &Value) -> Result<(), String> {
        self.focus
            .check_edit(self.raw(), self.level(), self.objects(), edited)
    }

    pub(super) fn check_locked_scene(
        before: &Value,
        level: &LevelDef,
        objects: &[ObjectInfo],
        edited: &Value,
        focus: &super::focus::Focus,
    ) -> Result<(), String> {
        use std::collections::HashMap;
        // Count exact records, including unknown fields. A remaining duplicate
        // cannot substitute for an edited protected placement.
        let mut changes = BTreeMap::new();
        let mut frequencies = BTreeMap::new();
        for object in objects {
            let (key, index) = object.id.collection();
            if !*changes
                .entry(key)
                .or_insert_with(|| before.get(key) != edited.get(key))
            {
                continue;
            }
            let hidden = !focus.included(level, object.id);
            if !hidden && focus.editable(before, object.id) {
                continue;
            }
            let old = before
                .get(key)
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            let new = edited
                .get(key)
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            let Some(original) = old.get(index) else {
                continue;
            };
            let counts = frequencies.entry(key).or_insert_with(|| {
                let mut tally = HashMap::new();
                for record in old {
                    let (prior, _) = tally.entry(record).or_insert((0_usize, 0_usize));
                    *prior = prior.saturating_add(1);
                }
                for record in new {
                    if let Some((_, retained)) = tally.get_mut(record) {
                        *retained = retained.saturating_add(1);
                    }
                }
                tally
            });
            if counts
                .get(original)
                .is_some_and(|(prior, retained)| retained < prior)
                && (hidden || !Self::explicit_unlock(before, edited, key, old, new, original))
            {
                return Err(format!(
                    "{} is locked, hidden or outside isolation. Show and unlock it before editing it or its attachments.",
                    object.label
                ));
            }
        }
        Ok(())
    }

    fn explicit_unlock(
        before: &Value,
        edited: &Value,
        key: &str,
        old: &[Value],
        new: &[Value],
        original: &Value,
    ) -> bool {
        let Some((index, (_, changed))) = old
            .iter()
            .zip(new)
            .enumerate()
            .find(|(_, (a, b))| a == &original && a != b)
        else {
            return false;
        };
        if changed.get("editor_locked") != Some(&Value::Bool(false)) {
            return false;
        }
        let mut unlocked = original.clone();
        if let Some(record) = unlocked.as_object_mut() {
            drop(record.insert("editor_locked".into(), Value::Bool(false)));
        }
        unlocked == *changed
            && old.len() == new.len()
            && old
                .iter()
                .zip(new)
                .enumerate()
                .all(|(i, (a, b))| i == index || a == b)
            && before
                .as_object()
                .zip(edited.as_object())
                .is_some_and(|(prior, after)| {
                    prior.len() == after.len()
                        && prior
                            .iter()
                            .all(|(name, value)| name == key || after.get(name) == Some(value))
                })
    }
    fn edit_charge(&self, edited: &Value) -> usize {
        history::value_heap_charge(edited)
            .saturating_add(self.selected.byte_count().saturating_mul(2))
    }

    fn validate_source_edit(&self, edited: &Value) -> Result<(LevelDef, usize), String> {
        let validated = persistence::validate_raw(edited, self.level_id())?;
        if ["decals", "rooms", "defaults"]
            .iter()
            .any(|key| self.raw().get(key) != edited.get(key))
        {
            signs::validate_grid_edits(self.level(), &validated.0)?;
        }
        if ["wall_segments", "rooms"]
            .iter()
            .any(|key| self.raw().get(key) != edited.get(key))
        {
            self.wall_mounts.preserve(self, edited, &validated.0)?;
        }
        Ok(validated)
    }

    fn validate_geometry_edit(&self, edited: &Value) -> Result<(LevelDef, usize), String> {
        let validated = self.validate_source_edit(edited)?;
        if ["walls", "rooms"]
            .iter()
            .any(|key| self.raw().get(key) != edited.get(key))
        {
            wall_edit::validate_opening_edits(self.level(), &validated.0)?;
        }
        Ok(validated)
    }

    pub(super) fn accept_edit(&mut self, edited: Value) -> Result<(), String> {
        if &edited == self.raw() {
            return Ok(());
        }
        let edit = self.prepare_candidate(edited)?;
        self.commit_candidate(edit)
    }

    #[must_use]
    pub const fn can_undo(&self) -> bool {
        self.selected.history().can_undo()
    }

    #[must_use]
    pub const fn can_redo(&self) -> bool {
        self.selected.history().can_redo()
    }

    /// Restores one revision if its cross-member links are still valid.
    pub fn undo(&mut self) -> bool {
        self.restore_history(false).unwrap_or(false)
    }

    /// Reapplies one undone revision if its links are still valid.
    pub fn redo(&mut self) -> bool {
        self.restore_history(true).unwrap_or(false)
    }

    pub(in crate::editor) fn restore_history(&mut self, redo: bool) -> Result<bool, String> {
        let Some(raw) = self.selected.history().candidate(redo) else {
            return Ok(false);
        };
        // Sibling edits, including saved edits made since this snapshot, can
        // have introduced new dependents. Validate without touching a cursor.
        let checked = persistence::validate_raw(raw, self.level_id()).and_then(|(level, _)| {
            self.check_restored_links(raw, &level)?;
            Ok(level)
        });
        let level = checked.map_err(|error| {
            let step = if redo { "redo" } else { "undo" };
            format!("Cannot {step} in '{}'. {error}", self.level_id())
        })?;
        let changes = self
            .selected
            .restore_history(redo, level)
            .ok_or("The history step is no longer available.")?;
        self.changed(changes);
        Ok(true)
    }

    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.selected.is_dirty()
            || self.other_levels.values().any(LevelDocument::is_dirty)
            || self.scripts.values().any(scripts::ScriptDocument::is_dirty)
    }

    pub(super) fn level_has_edits(&self, id: &str) -> bool {
        if self.level_id() == id {
            self.selected_is_dirty()
        } else {
            self.other_levels
                .get(id)
                .is_some_and(LevelDocument::is_dirty)
        }
    }

    #[must_use]
    pub const fn selected_is_dirty(&self) -> bool {
        self.selected.is_dirty()
    }

    /// Runs the shared built-in asset checks before save/build. The application
    /// supplies its installed catalog rather than creating another resolver.
    ///
    /// # Errors
    /// Names the first absent or incompatible asset in a visited level.
    pub fn validate_assets(&self, catalog: &AssetCatalog) -> Result<(), String> {
        for document in std::iter::once(&self.selected).chain(self.other_levels.values()) {
            validate_level_assets(document.level(), catalog)?;
        }
        Ok(())
    }

    /// Atomically saves the selected source, preserving the manifest and all
    /// unknown JSON fields. Source conflicts leave disk and history untouched.
    ///
    /// # Errors
    /// Rejects validation failures, external changes, unsafe paths and I/O errors.
    pub fn save(&mut self) -> Result<(), String> {
        self.save_documents(false, None, None)
    }

    /// Saves all dirty members and scripts under one project writer lock.
    /// Every output and rollback copy is staged before publishing any file.
    ///
    /// # Errors
    /// Rejects validation failures, external changes, unsafe paths and I/O errors.
    pub fn save_all(&mut self) -> Result<(), String> {
        self.save_documents(true, None, None)
    }
}
