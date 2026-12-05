//! Basic spawn management and window selection.

use super::{Action, Document, Hit, INK, MUTED, Vertex, button, pagination, text};
use crate::editor::App;
use crate::editor::construction::Tool;
use crate::engine::level::zombie_horde::{self, WindowEntry};

pub(in crate::editor) const PAGE: usize = 23;
const WINDOWS_PER_PAGE: usize = 5;

pub(in crate::editor) const fn spawn_page(index: usize) -> usize {
    index.saturating_mul(100).saturating_add(PAGE)
}

pub(super) fn draw(
    document: &Document,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    requested_index: usize,
) {
    let level = document.level();
    let spawns = &level.zombie_horde_spawns;
    let enabled = zombie_horde::enabled(level);
    button(
        v,
        hits,
        [260.0, 83.0, 120.0, 10.0],
        "Place exterior spawn >",
        Action::HordeSpawnWindows {
            spawn: None,
            page: 0,
        },
        enabled,
    );
    let index = requested_index.min(spawns.len().saturating_sub(1));
    let Some(spawn) = spawns.get(index) else {
        text(
            v,
            "Choose a designated window to place your first spawn.",
            140.0,
            105.0,
            MUTED,
            68,
        );
        return;
    };
    text(
        v,
        &format!(
            "{} of {} / {}",
            index.saturating_add(1),
            spawns.len(),
            spawn.id
        ),
        140.0,
        105.0,
        INK,
        68,
    );
    let [x, y, z] = spawn.position;
    text(
        v,
        &format!("Feet X {x:.2}  Y {y:.2}  Z {z:.2} m"),
        140.0,
        118.0,
        MUTED,
        68,
    );
    text(
        v,
        &format!("Window: {}", spawn.entry.as_deref().unwrap_or("Unassigned")),
        140.0,
        131.0,
        INK,
        68,
    );
    button(
        v,
        hits,
        [140.0, 147.0, 120.0, 11.0],
        "Link or move >",
        Action::HordeSpawnWindows {
            spawn: Some(index),
            page: 0,
        },
        enabled,
    );
    button(
        v,
        hits,
        [265.0, 147.0, 115.0, 11.0],
        "Remove spawn",
        Action::RemoveHordeSpawn(index),
        true,
    );
    text(
        v,
        "Quick Test checks approach and inside landing.",
        140.0,
        166.0,
        MUTED,
        68,
    );
    pagination(v, hits, PAGE, index, spawns.len());
}

pub(in crate::editor) fn draw_windows(
    app: &App,
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    spawn: Option<usize>,
    requested_page: usize,
) {
    let Some(document) = &app.document else {
        return;
    };
    text(v, "CHOOSE HORDE WINDOW", 140.0, 73.0, super::ACCENT, 62);
    button(
        v,
        hits,
        [140.0, 83.0, 60.0, 10.0],
        "< Spawns",
        Action::Components(spawn_page(spawn.unwrap_or(0))),
        true,
    );
    button(
        v,
        hits,
        [330.0, 196.0, 50.0, 11.0],
        "Close",
        Action::ClosePopup,
        true,
    );
    let level = document.level();
    let windows = level.walls.iter().enumerate().flat_map(|(wall, carrier)| {
        carrier
            .openings
            .iter()
            .enumerate()
            .filter_map(move |(opening, cutout)| {
                cutout
                    .horde_entry
                    .as_ref()
                    .map(|entry| (wall, opening, entry))
            })
    });
    let count = windows.clone().count();
    if count == 0 {
        text(
            v,
            "Designate an empty window in Horde > Windows.",
            140.0,
            106.0,
            MUTED,
            68,
        );
        return;
    }
    let pages = count.div_ceil(WINDOWS_PER_PAGE);
    let page = requested_page.min(pages.saturating_sub(1));
    for (row, window) in windows
        .skip(page.saturating_mul(WINDOWS_PER_PAGE))
        .take(WINDOWS_PER_PAGE)
        .enumerate()
    {
        let y = f32::from(u16::try_from(row).unwrap_or(0)).mul_add(15.0, 100.0);
        window_row(v, hits, y, window, spawn);
    }
    for (x, label, next, active) in [
        (140.0, "< Previous", page.saturating_sub(1), page > 0),
        (
            205.0,
            "Next >",
            page.saturating_add(1),
            page.saturating_add(1) < pages,
        ),
    ] {
        button(
            v,
            hits,
            [x, 182.0, 60.0, 10.0],
            label,
            Action::HordeSpawnWindows { spawn, page: next },
            active,
        );
    }
}

fn window_row(
    v: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    y: f32,
    (wall, opening, entry): (usize, usize, &WindowEntry),
    spawn: Option<usize>,
) {
    text(
        v,
        &format!(
            "Wall {} / window {} / {}",
            wall.saturating_add(1),
            opening.saturating_add(1),
            entry.id
        ),
        140.0,
        y + 1.0,
        INK,
        47,
    );
    if let Some(index) = spawn {
        button(
            v,
            hits,
            [310.0, y, 32.0, 11.0],
            "Link",
            Action::LinkHordeSpawn {
                spawn: index,
                wall,
                opening,
            },
            true,
        );
    }
    button(
        v,
        hits,
        [345.0, y, 35.0, 11.0],
        if spawn.is_some() { "Move" } else { "Place" },
        Action::Place(Tool::HordeSpawn {
            wall,
            opening,
            spawn,
        }),
        true,
    );
}
