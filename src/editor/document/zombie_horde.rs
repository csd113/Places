//! Level-owned Horde window designations and their draft spawn links.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::{Document, ObjectId, objects};
use crate::engine::level::{
    LevelDef,
    zombie_horde::{self, ExteriorSide, Reward, RewardSwitch, Spawn, WindowEntry, is_empty_window},
};

impl Document {
    pub(in crate::editor) fn set_horde_reward(
        &mut self,
        index: usize,
        reward: Option<Reward>,
    ) -> Result<(), String> {
        if !zombie_horde::enabled(self.level()) {
            return Err("Enable Zombie Horde before editing reward switches".into());
        }
        let prop = self
            .level()
            .props
            .get(index)
            .filter(|prop| zombie_horde::reward_switch_target(prop))
            .ok_or("Select an unassigned Wall Light Switch")?;
        let price = prop.horde_reward.map_or(100, |switch| switch.price);
        let mut raw = self.raw().clone();
        let record = objects::object_mut(&mut raw, ObjectId::Prop(index))?;
        if let Some(kind) = reward {
            drop(record.insert(
                "horde_reward".into(),
                json!(RewardSwitch {
                    reward: kind,
                    price
                }),
            ));
        } else {
            drop(record.remove("horde_reward"));
        }
        self.accept_edit(raw)
    }

    pub(in crate::editor) fn horde_spawn_entry(
        &self,
        wall: usize,
        opening: usize,
        spawn: Option<usize>,
    ) -> Result<&WindowEntry, String> {
        if !zombie_horde::enabled(self.level()) {
            return Err("Enable Zombie Horde before placing or linking spawns".into());
        }
        if spawn.is_some_and(|index| self.level().zombie_horde_spawns.get(index).is_none()) {
            return Err("Choose an existing Horde spawn again".into());
        }
        self.level()
            .walls
            .get(wall)
            .and_then(|carrier| carrier.openings.get(opening))
            .and_then(|cutout| cutout.horde_entry.as_ref())
            .ok_or_else(|| "Choose a designated Horde window".into())
    }

    pub(in crate::editor) fn horde_spawn_candidate(
        &self,
        wall: usize,
        opening: usize,
        spawn: Option<usize>,
        position: [f32; 3],
    ) -> Result<Value, String> {
        let entry = self.horde_spawn_entry(wall, opening, spawn)?;
        let spawns = &self.level().zombie_horde_spawns;
        let id = if let Some(index) = spawn {
            spawns
                .get(index)
                .ok_or("Choose an existing Horde spawn again")?
                .id
                .clone()
        } else {
            next_id(
                "horde-spawn",
                spawns.iter().map(|record| record.id.as_str()),
            )?
        };
        let mut raw = self.raw().clone();
        let records = objects::array_mut(&mut raw, "zombie_horde_spawns")?;
        let record = serde_json::to_value(Spawn {
            id,
            position,
            entry: Some(entry.id.clone()),
        })
        .map_err(|error| error.to_string())?;
        if let Some(index) = spawn {
            *records
                .get_mut(index)
                .ok_or("Horde spawn no longer exists")? = record;
        } else {
            records.push(record);
        }
        Ok(raw)
    }

    pub(in crate::editor) fn remove_horde_spawn(&mut self, index: usize) -> Result<(), String> {
        let mut raw = self.raw().clone();
        let records = objects::array_mut(&mut raw, "zombie_horde_spawns")?;
        if index >= records.len() {
            return Err("Horde spawn no longer exists".into());
        }
        drop(records.remove(index));
        self.accept_edit(raw)
    }

    pub(in crate::editor) fn set_horde_board_count(
        &mut self,
        wall: usize,
        opening: usize,
        count: u8,
    ) -> Result<bool, String> {
        if !zombie_horde::enabled(self.level()) {
            return Err("Enable Zombie Horde before fitting boards".into());
        }
        let (cutout, current) = self
            .level()
            .walls
            .get(wall)
            .and_then(|carrier| carrier.openings.get(opening))
            .and_then(|window| Some((window, window.horde_entry.as_ref()?)))
            .ok_or("Choose a designated Horde window")?;
        let boards = WindowEntry::fit_boards(cutout, count)?;
        if boards == current.boards {
            return Ok(false);
        }
        let mut raw = self.raw().clone();
        let entry = opening_record(&mut raw, wall, opening)?
            .get_mut("horde_entry")
            .and_then(Value::as_object_mut)
            .ok_or("Window designation no longer exists")?;
        if boards.is_empty() {
            drop(entry.remove("boards"));
        } else {
            drop(entry.insert("boards".into(), json!(boards)));
        }
        self.accept_edit(raw)?;
        Ok(true)
    }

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
        let record = opening_record(&mut raw, wall, opening)?;
        if let Some(side) = exterior {
            if cutout.horde_entry.is_some() {
                return Err(
                    "Remove this designation before choosing a different exterior face".into(),
                );
            }
            let entry = WindowEntry {
                id: next_window_id(self.level())?,
                exterior: side,
                boards: Vec::new(),
            };
            drop(record.insert("horde_entry".into(), json!(entry)));
        } else if let Some(entry) = cutout.horde_entry.as_ref() {
            drop(record.remove("horde_entry"));
            unlink_spawns(&mut raw, |id| id == entry.id);
        }
        self.accept_edit(raw)
    }
}

fn opening_record(
    raw: &mut Value,
    wall: usize,
    opening: usize,
) -> Result<&mut Map<String, Value>, String> {
    objects::object_mut(raw, ObjectId::Wall(wall))?
        .get_mut("openings")
        .and_then(|openings| openings.get_mut(opening))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "Window opening no longer exists".into())
}

fn next_window_id(level: &LevelDef) -> Result<String, String> {
    next_id(
        "horde-window",
        level
            .walls
            .iter()
            .flat_map(|wall| &wall.openings)
            .filter_map(|opening| opening.horde_entry.as_ref().map(|entry| entry.id.as_str())),
    )
}

fn next_id<'a>(prefix: &str, ids: impl Iterator<Item = &'a str>) -> Result<String, String> {
    let assigned: BTreeSet<_> = ids.collect();
    (1..=assigned.len().saturating_add(1))
        .map(|number| format!("{prefix}-{number}"))
        .find(|id| !assigned.contains(id.as_str()))
        .ok_or_else(|| format!("Could not assign a unique {prefix} ID"))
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
