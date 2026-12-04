//! Select an existing window before choosing which face is outside.

use super::{Action, Document, Hit, INK, MUTED, ObjectId, Vertex, button, text};
use crate::editor::authoring::{Command, Tool};
use crate::editor::document::wall_edit::WallSide;
use crate::engine::level::zombie_horde::{ExteriorSide, WindowEntry, is_empty_window};

pub(super) const PAGE: usize = 22;

pub(super) fn draw(
    selected: Option<ObjectId>,
    document: &Document,
    vertices: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    selected_opening: usize,
) {
    let Some(ObjectId::Wall(wall_index)) = selected else {
        text(
            vertices,
            "Select a wall in the scene, then reopen this page.",
            140.0,
            105.0,
            MUTED,
            68,
        );
        return;
    };
    let Some(wall) = document.level().walls.get(wall_index) else {
        return;
    };
    button(
        vertices,
        hits,
        [260.0, 83.0, 120.0, 10.0],
        "Add empty window >",
        Action::Author(Command::Create(Tool::EmptyWindow)),
        true,
    );
    let mut eligible = wall
        .openings
        .iter()
        .enumerate()
        .filter(|(_, window)| is_empty_window(window));
    let Some((opening, window)) = eligible
        .clone()
        .find(|(index, _)| *index == selected_opening)
        .or_else(|| eligible.clone().next())
    else {
        text(
            vertices,
            "This wall has no empty rectangular windows.",
            140.0,
            105.0,
            MUTED,
            68,
        );
        return;
    };
    text(
        vertices,
        &format!(
            "Window {} on wall {}",
            opening.saturating_add(1),
            wall_index.saturating_add(1),
        ),
        140.0,
        105.0,
        INK,
        68,
    );
    text(
        vertices,
        &format!(
            "Near edge {:.2} m along / sill {:.2} m up",
            window.offset, window.sill
        ),
        140.0,
        116.0,
        MUTED,
        68,
    );
    let previous = eligible.clone().rfind(|(index, _)| *index < opening);
    let next = eligible.find(|(index, _)| *index > opening);
    for (x, label, destination) in [(140.0, "< Previous", previous), (227.0, "Next >", next)] {
        let index = destination.map_or(opening, |(index, _)| index);
        button(
            vertices,
            hits,
            [x, 128.0, 82.0, 10.0],
            label,
            Action::Components(index.saturating_mul(100).saturating_add(PAGE)),
            destination.is_some(),
        );
    }
    designation(
        vertices,
        hits,
        WallSide::length_faces(wall.axis()),
        window.horde_entry.as_ref(),
        |exterior| Action::SetHordeWindow {
            wall: wall_index,
            opening,
            exterior,
        },
    );
}

fn designation(
    vertices: &mut Vec<Vertex>,
    hits: &mut Vec<Hit>,
    [near_face, far_face]: [WallSide; 2],
    existing: Option<&WindowEntry>,
    action: impl Fn(Option<ExteriorSide>) -> Action,
) {
    if let Some(entry) = existing {
        let side = match entry.exterior {
            ExteriorSide::Min => near_face,
            ExteriorSide::Max => far_face,
        };
        text(
            vertices,
            &format!("Outside: {} / {}", side.label(), entry.id),
            140.0,
            149.0,
            INK,
            68,
        );
        button(
            vertices,
            hits,
            [140.0, 162.0, 132.0, 11.0],
            "Remove designation",
            action(None),
            true,
        );
        text(
            vertices,
            "Linked spawns become unassigned. Undo restores them.",
            140.0,
            179.0,
            MUTED,
            68,
        );
    } else {
        text(
            vertices,
            "Choose the exterior face to designate this window.",
            140.0,
            149.0,
            MUTED,
            68,
        );
        for (x, face, exterior) in [
            (140.0, near_face, ExteriorSide::Min),
            (261.0, far_face, ExteriorSide::Max),
        ] {
            button(
                vertices,
                hits,
                [x, 162.0, 119.0, 11.0],
                &format!("Outside: {}", face.label()),
                action(Some(exterior)),
                true,
            );
        }
    }
}
