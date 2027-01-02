//! One admission path for source commands. Preparation owns the validated pair;
//! committing consumes it and rechecks the live document and volatile inputs.
use super::{Document, EditRevision, LevelDef, ObjectHandle, ObjectId, ObjectInfo, Value};
use std::collections::BTreeSet;

pub(in crate::editor) struct PreparedEdit {
    base: EditRevision,
    raw: Value,
    level: LevelDef,
    bytes: usize,
}

impl PreparedEdit {
    pub(in crate::editor) fn into_preview(self) -> (Value, LevelDef) {
        (self.raw, self.level)
    }

    pub(in crate::editor) const fn raw(&self) -> &Value {
        &self.raw
    }

    pub(in crate::editor) const fn level(&self) -> &LevelDef {
        &self.level
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Domain {
    Selection,
    Labels,
    Validation,
    Assets,
    Geometry,
    Lighting,
    Scripts,
    Navigation,
    Build,
}

#[derive(Default)]
pub(in crate::editor) struct ChangeSet {
    affected: BTreeSet<Domain>,
    objects: Vec<ObjectId>,
}

impl ChangeSet {
    pub(super) fn script() -> Self {
        Self {
            affected: BTreeSet::from([Domain::Scripts, Domain::Validation, Domain::Build]),
            objects: Vec::new(),
        }
    }

    pub(super) fn metadata() -> Self {
        Self {
            affected: BTreeSet::from([Domain::Labels, Domain::Validation, Domain::Build]),
            objects: Vec::new(),
        }
    }

    fn classify(&mut self, key: &str, before: &Value, after: &Value) {
        self.affected.extend([Domain::Validation, Domain::Build]);
        match key {
            "author" | "description" | "name" | "editor" => {
                let _added = self.affected.insert(Domain::Labels);
            }
            "scripts" | "bindings" | "logic_nodes" | "timers" | "routes" | "transitions"
            | "cinematics" => {
                let _added = self.affected.insert(Domain::Scripts);
            }
            "saving" | "crosshair" | "health" | "tools" | "presentation" | "geometry_intent"
            | "prop_hunt" => {}
            // Horde changes viewport guides. Timing, movement and allowed
            // disguises do not alter geometry or invalidate resident models.
            "game_mode"
                if before.pointer("/game_mode/zombie_horde")
                    == after.pointer("/game_mode/zombie_horde") => {}
            "ceiling_lights"
            | "global_illuminators"
            | "lighting"
            | "sky"
            | "weather"
            | "weather_alternate"
            | "weather_cycle"
            | "environment"
            | "animated_emissions"
            | "effects"
            | "fog"
            | "fog_regions"
            | "ground_fog"
            | "ambient" => {
                self.affected.extend([Domain::Assets, Domain::Lighting]);
            }
            "sound_emitters" | "music" | "acoustic_materials" => {
                let _added = self.affected.insert(Domain::Assets);
            }
            _ => {
                // Unclassified fields may have indirect geometry or navigation effects.
                self.affected.extend([
                    Domain::Geometry,
                    Domain::Lighting,
                    Domain::Assets,
                    Domain::Navigation,
                ]);
            }
        }
    }

    pub(super) fn between(
        before: &Value,
        after: &Value,
        previous: &[ObjectInfo],
        next: &[ObjectInfo],
        selection_changed: bool,
    ) -> Self {
        let mut changes = Self::default();
        if selection_changed {
            let _added = changes.affected.insert(Domain::Selection);
        }
        if let (Some(old), Some(new)) = (before.as_object(), after.as_object()) {
            for (key, value) in old {
                if new.get(key) != Some(value) {
                    changes.classify(key, before, after);
                }
            }
            for key in new.keys().filter(|key| !old.contains_key(*key)) {
                changes.classify(key, before, after);
            }
        }
        let touched_objects = previous
            .iter()
            .chain(next)
            .map(|object| object.id)
            .filter(|id| {
                let (name, index) = id.collection();
                before.get(name).and_then(|values| values.get(index))
                    != after.get(name).and_then(|values| values.get(index))
            });
        changes.objects.extend(touched_objects);
        changes.objects.sort_unstable();
        changes.objects.dedup();
        changes
    }

    fn merge(&mut self, mut other: Self) {
        self.affected.append(&mut other.affected);
        self.objects.append(&mut other.objects);
        self.objects.sort_unstable();
        self.objects.dedup();
    }

    pub(in crate::editor) fn preview(&self) -> bool {
        [Domain::Geometry, Domain::Lighting, Domain::Assets]
            .iter()
            .any(|kind| self.affected.contains(kind))
    }

    pub(in crate::editor) fn navigation(&self) -> bool {
        self.affected.contains(&Domain::Navigation)
    }

    pub(in crate::editor) fn safety(&self) -> bool {
        self.affected.contains(&Domain::Validation)
    }

    pub(in crate::editor) fn build(&self) -> bool {
        self.affected.contains(&Domain::Build)
    }

    pub(in crate::editor) fn selection_changed(&self) -> bool {
        self.affected.contains(&Domain::Selection)
    }

    pub(in crate::editor) fn objects(&self) -> &[ObjectId] {
        &self.objects
    }
}

impl Document {
    pub(in crate::editor) const fn revision(&self) -> EditRevision {
        self.revision
    }

    pub(in crate::editor) fn handle(&self, id: ObjectId) -> Option<ObjectHandle> {
        self.selected.identities.object(id)
    }

    pub(in crate::editor) fn form_handle(
        &self,
        collection: &'static str,
        owner: Option<usize>,
        index: usize,
    ) -> Option<ObjectHandle> {
        let parent = match owner {
            Some(room) if collection == "tunnels" => Some(self.handle(ObjectId::Room(room))?),
            Some(wall) => Some(self.handle(ObjectId::Wall(wall))?),
            None => None,
        };
        self.selected.identities.get(parent, collection, index)
    }

    pub(in crate::editor) fn binding_handle(
        &self,
        collection: &'static str,
        owner: usize,
        binding: usize,
    ) -> Option<ObjectHandle> {
        let parent = self.selected.identities.get(None, collection, owner)?;
        self.selected
            .identities
            .get(Some(parent), "bindings", binding)
    }

    pub(in crate::editor) fn remember_selection(&mut self, selection: Option<ObjectId>) {
        self.selected.identities.selected = selection.filter(|id| self.handle(*id).is_some());
    }

    pub(in crate::editor) const fn selection(&self) -> Option<ObjectId> {
        self.selected.identities.selected
    }

    pub(in crate::editor) fn remember_focus(&mut self, focus: &crate::editor::focus::Focus) {
        self.focus.clone_from(focus);
    }

    pub(in crate::editor) const fn take_changes(&mut self) -> Option<ChangeSet> {
        self.changes.take()
    }

    pub(super) fn changed(&mut self, changes: ChangeSet) {
        self.revision = EditRevision::fresh();
        self.changes.get_or_insert_default().merge(changes);
    }

    pub(in crate::editor) fn prepare_candidate(&self, raw: Value) -> Result<PreparedEdit, String> {
        self.check_locked_edit(&raw)?;
        let (level, bytes) = self.validate_geometry_edit(&raw)?;
        if self.raw().get("walls") != raw.get("walls")
            || self.raw().get("elevators") != raw.get("elevators")
        {
            crate::editor::tools::elevators::shaft_faces::validate_new(self.level(), &level)?;
        }
        self.check_reference_changes(&raw, &level)?;
        Ok(PreparedEdit {
            base: self.revision(),
            raw,
            level,
            bytes,
        })
    }

    pub(in crate::editor) fn commit_candidate(&mut self, edit: PreparedEdit) -> Result<(), String> {
        self.install_candidate(edit, None)
    }

    /// A rectangular wall may change representation once, in the same
    /// admission that moves its endpoint. Undo and redo retain one identity.
    pub(in crate::editor) fn commit_wall(
        &mut self,
        source: ObjectId,
        target: ObjectId,
        edit: PreparedEdit,
    ) -> Result<(), String> {
        if source == target {
            return self.commit_candidate(edit);
        }
        let (ObjectId::Wall(old), ObjectId::WallSegment(index)) = (source, target) else {
            return Err("Reopen the wall endpoints after changing the selection".into());
        };
        let handle = self.handle(source).ok_or("Wall no longer exists")?;
        let level = self.level();
        if old >= level.walls.len()
            || index != level.wall_segments.len()
            || level.walls.len() != edit.level().walls.len().saturating_add(1)
            || edit.level().wall_segments.len() != index.saturating_add(1)
        {
            return Err("The wall changed since its endpoint preview".into());
        }
        self.commit_candidate(edit)?;
        self.selected.identities.inherit_wall(index, handle);
        self.remember_selection(Some(target));
        Ok(())
    }

    /// Only the explicit rename command can retain a session handle when a
    /// runtime ID changes. Replacement and collection edits get new handles.
    pub(in crate::editor) fn accept_rename(
        &mut self,
        id: ObjectId,
        raw: Value,
    ) -> Result<(), String> {
        let edit = self.prepare_candidate(raw)?;
        self.commit_rename(id, edit)
    }

    pub(in crate::editor) fn commit_rename(
        &mut self,
        id: ObjectId,
        edit: PreparedEdit,
    ) -> Result<(), String> {
        let (collection, index) = id.collection();
        let previous = self
            .raw()
            .get(collection)
            .and_then(Value::as_array)
            .ok_or("Missing rename owner")?;
        let next = edit
            .raw()
            .get(collection)
            .and_then(Value::as_array)
            .ok_or("Missing rename result")?;
        if self.handle(id).is_none()
            || previous.len() != next.len()
            || next
                .get(index)
                .and_then(|row| row.get("id"))
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err("A rename needs the same existing object and a valid identity".into());
        }
        self.install_candidate(edit, Some(id))
    }

    fn install_candidate(
        &mut self,
        edit: PreparedEdit,
        renamed: Option<ObjectId>,
    ) -> Result<(), String> {
        if edit.base != self.revision() {
            return Err(
                "The active map or its sources changed. Reopen the tool and try again.".into(),
            );
        }
        if self.raw() == edit.raw() {
            return Ok(());
        }
        self.check_locked_edit(edit.raw())?;
        crate::engine::loader::validate_live_level_assets(edit.level())?;
        self.admit_document_bytes(self.edit_charge(edit.raw()))?;
        let changes = self
            .selected
            .install_edit(edit.raw, edit.level, edit.bytes, renamed);
        self.changed(changes);
        Ok(())
    }
}
