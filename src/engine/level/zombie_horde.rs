//! Map-owned exterior spawns and designated window cutouts.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{LevelDef, LevelSurfaces, WallAxis, WallDef, WallOpeningDef};
use crate::engine::entities::spawn::MAX_LEVEL_SPAWN_POINTS;

mod routing;
mod traversal;
pub use routing::{resolve_routes, validate_navigation_bytes};

/// Exterior face along the thickness axis (Z on X walls, X on Z walls).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExteriorSide {
    Min,
    Max,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowEntry {
    /// Level-unique identity attached to this specific window.
    pub id: String,
    pub exterior: ExteriorSide,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spawn {
    pub id: String,
    /// World position of the spawned actor's base.
    pub position: [f32; 3],
    /// Unassigned while the placement is an editor draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
}

#[cfg(test)]
#[path = "../tests/zombie_horde_links.rs"]
mod tests;

fn entries(level: &LevelDef) -> impl Iterator<Item = (&WallDef, &WallOpeningDef, &WindowEntry)> {
    level.walls.iter().flat_map(|wall| {
        wall.openings.iter().filter_map(move |opening| {
            opening
                .horde_entry
                .as_ref()
                .map(|entry| (wall, opening, entry))
        })
    })
}

fn validate_id(id: &str, context: &'static str) -> Result<(), String> {
    // Keep the shared ID grammar while bounding its error allocation and
    // discarding text that could echo control characters from source input.
    if id.len() > 96 || crate::engine::project::validate_id(id).is_err() {
        return Err(format!(
            "Zombie Horde {context}: invalid ID; use 1–96 lowercase letters, digits, '_' or '-'"
        ));
    }
    Ok(())
}

#[must_use]
pub fn is_empty_window(opening: &WallOpeningDef) -> bool {
    opening.kind == "window"
        && opening.shape.is_rectangle()
        && opening.recess.is_none()
        && opening.glass_material().is_none()
        && !opening.solid
}

pub fn validate_authoring(level: &LevelDef) -> Result<(), String> {
    if level.zombie_horde_spawns.len() > MAX_LEVEL_SPAWN_POINTS {
        return Err(format!(
            "Zombie Horde supports at most {MAX_LEVEL_SPAWN_POINTS} spawn points"
        ));
    }
    let mut surfaces = None;
    let mut by_id = BTreeMap::new();
    for (wall, opening, entry) in entries(level) {
        if by_id.len() >= MAX_LEVEL_SPAWN_POINTS {
            return Err(format!(
                "Zombie Horde supports at most {MAX_LEVEL_SPAWN_POINTS} window entries"
            ));
        }
        validate_id(&entry.id, "window entry")?;
        if !is_empty_window(opening) {
            return Err(format!(
                "Zombie Horde entry '{}' must be an empty window cutout with a rectangular shape",
                entry.id
            ));
        }
        let geometry = surfaces.get_or_insert_with(|| LevelSurfaces::new(level));
        if !geometry
            .wall_openings_at_centres(wall)
            .any(|(cutout, _)| std::ptr::eq(cutout, opening))
        {
            return Err(format!(
                "Zombie Horde entry '{}' has no clear opening in its wall",
                entry.id
            ));
        }
        if by_id
            .insert(entry.id.as_str(), (wall, entry.exterior))
            .is_some()
        {
            return Err(format!(
                "Duplicate Zombie Horde window entry '{}'",
                entry.id
            ));
        }
    }
    let mut spawn_ids = BTreeSet::new();
    for spawn in &level.zombie_horde_spawns {
        validate_id(&spawn.id, "spawn")?;
        if !spawn_ids.insert(spawn.id.as_str()) {
            return Err(format!("Duplicate Zombie Horde spawn '{}'", spawn.id));
        }
        if !spawn
            .position
            .iter()
            .all(|coordinate| coordinate.is_finite())
        {
            return Err(format!(
                "Zombie Horde spawn '{}' needs a finite position",
                spawn.id
            ));
        }
        if let Some(id) = spawn.entry.as_deref() {
            validate_id(id, "spawn entry link")?;
            let (wall, side) = *by_id.get(id).ok_or_else(|| {
                format!(
                    "Zombie Horde spawn '{}' links to unknown entry '{id}'",
                    spawn.id
                )
            })?;
            if !on_exterior(wall, side, spawn.position) {
                return Err(format!(
                    "Zombie Horde spawn '{}' must be outside entry '{id}' on its designated exterior side",
                    spawn.id
                ));
            }
        }
    }
    Ok(())
}

fn on_exterior(wall: &WallDef, side: ExteriorSide, [x, _, z]: [f32; 3]) -> bool {
    let (min_x, min_z) = wall.min_corner();
    let (minimum, value) = match wall.axis() {
        WallAxis::X => (min_z, z),
        WallAxis::Z => (min_x, x),
    };
    let maximum = minimum + wall.thickness();
    minimum.is_finite()
        && maximum.is_finite()
        && match side {
            ExteriorSide::Min => value < minimum,
            ExteriorSide::Max => value > maximum,
        }
}

/// Called after authoring validation, at the boundary to build or play.
pub fn validate_playable(level: &LevelDef) -> Result<(), String> {
    if !enabled(level) {
        return Ok(());
    }
    if level.zombie_horde_spawns.is_empty() {
        return Err("Add a Zombie Horde spawn before building or playing this level".into());
    }
    if let Some(spawn) = level
        .zombie_horde_spawns
        .iter()
        .find(|spawn| spawn.entry.is_none())
    {
        return Err(format!(
            "Link Zombie Horde spawn '{}' to a designated window before building or playing",
            spawn.id
        ));
    }
    Ok(())
}

pub fn enabled(level: &LevelDef) -> bool {
    level
        .game_mode
        .as_ref()
        .is_some_and(|mode| mode.zombie_horde.is_some())
}

#[derive(PartialEq)]
struct WindowGeometry {
    exterior: ExteriorSide,
    wall_position: [f32; 3],
    wall_size: [f32; 2],
    wall_height: Option<f32>,
    cutout: [f32; 4],
}

pub fn same_authored_links(compiled: &LevelDef, editable: &LevelDef) -> bool {
    fn signatures(level: &LevelDef) -> BTreeMap<&str, WindowGeometry> {
        entries(level)
            .map(|(wall, opening, entry)| {
                (
                    entry.id.as_str(),
                    WindowGeometry {
                        exterior: entry.exterior,
                        wall_position: [wall.x, wall.y, wall.z],
                        wall_size: [wall.width, wall.depth],
                        wall_height: wall.height,
                        cutout: [opening.offset, opening.width, opening.height, opening.sill],
                    },
                )
            })
            .collect()
    }
    // Editable source has already been validated. Recovery only parses the
    // compiled copy, so validate its designations before indexing by ID.
    compiled.zombie_horde_spawns == editable.zombie_horde_spawns
        && validate_authoring(compiled).is_ok()
        && signatures(compiled) == signatures(editable)
}
