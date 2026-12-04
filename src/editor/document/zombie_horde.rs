//! Level-owned Horde window designations and their draft spawn links.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::{Document, ObjectId, objects};
use crate::engine::level::{
    LevelDef,
    zombie_horde::{ExteriorSide, WindowEntry, is_empty_window},
};

impl Document {
    pub(in crate::editor) fn set_horde_window(
        &mut self,
        wall: usize,
        opening: usize,
        exterior: Option<ExteriorSide>,
    ) -> Result<(), String> {
        let cutout = self
            .level()
            .walls
            .get(wall)
            .and_then(|carrier| carrier.openings.get(opening))
            .filter(|window| is_empty_window(window))
            .ok_or("Choose an empty window on the selected wall")?;
        let mut raw = self.raw().clone();
        let record = objects::object_mut(&mut raw, ObjectId::Wall(wall))?
            .get_mut("openings")
            .and_then(|openings| openings.get_mut(opening))
            .and_then(Value::as_object_mut)
            .ok_or("Window opening no longer exists")?;
        if let Some(side) = exterior {
            if cutout.horde_entry.is_some() {
                return Err(
                    "Remove this designation before choosing a different exterior face".into(),
                );
            }
            let entry = WindowEntry {
                id: next_window_id(self.level())?,
                exterior: side,
            };
            drop(record.insert("horde_entry".into(), json!(entry)));
        } else if let Some(entry) = cutout.horde_entry.as_ref() {
            drop(record.remove("horde_entry"));
            unlink_spawns(&mut raw, |id| id == entry.id);
        }
        self.accept_edit(raw)
    }
}

fn next_window_id(level: &LevelDef) -> Result<String, String> {
    let assigned: BTreeSet<_> = level
        .walls
        .iter()
        .flat_map(|wall| &wall.openings)
        .filter_map(|opening| opening.horde_entry.as_ref().map(|entry| entry.id.as_str()))
        .collect();
    (1..=assigned.len().saturating_add(1))
        .map(|number| format!("horde-window-{number}"))
        .find(|id| !assigned.contains(id.as_str()))
        .ok_or_else(|| "Could not assign a unique Horde window ID".into())
}

pub(super) fn unlink_wall(raw: &mut Value, wall: &Value) {
    let removed: BTreeSet<_> = wall
        .get("openings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(window_id)
        .collect();
    if !removed.is_empty() {
        unlink_spawns(raw, |id| removed.contains(id));
    }
}

pub(in crate::editor) fn unlink_window(raw: &mut Value, opening: &Value) {
    if let Some(id) = window_id(opening) {
        unlink_spawns(raw, |entry| entry == id);
    }
}

fn window_id(opening: &Value) -> Option<&str> {
    opening.pointer("/horde_entry/id").and_then(Value::as_str)
}

fn unlink_spawns(raw: &mut Value, removed: impl Fn(&str) -> bool) {
    for spawn in raw
        .get_mut("zombie_horde_spawns")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(record) = spawn.as_object_mut()
            && record
                .get("entry")
                .and_then(Value::as_str)
                .is_some_and(&removed)
        {
            drop(record.remove("entry"));
        }
    }
}

pub(in crate::editor) fn clear_copied_designations(wall: &mut Map<String, Value>) {
    for opening in wall
        .get_mut("openings")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        if let Some(record) = opening.as_object_mut() {
            drop(record.remove("horde_entry"));
        }
    }
}
