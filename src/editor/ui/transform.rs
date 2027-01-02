//! A deliberate advanced pose sheet leaves ordinary single-field edits intact.

use super::{ACCENT, Action, Hit, INK, MUTED, Paint, exact_text, popup_button, rect, text};
use crate::editor::document::ObjectId;
use crate::editor::tools::transform::{Draft, Error};

const fn field_labels(id: ObjectId) -> [&'static str; 9] {
    if matches!(id, ObjectId::WallSegment(_)) {
        [
            "Start X",
            "Base Y",
            "Start Z",
            "Length",
            "Height",
            "Thickness",
            "Heading",
            "Pitch",
            "Roll",
        ]
    } else {
        [
            "X", "Y", "Z", "Width", "Height", "Depth", "Yaw", "Pitch", "Roll",
        ]
    }
}

pub(in crate::editor) fn draw(
    app: &crate::editor::App,
    draft: &Draft,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
) {
    if draft.preview {
        draw_preview(v, hits);
        return;
    }
    super::dim_window(app, v, 0.6);
    rect(v, [116.0, 49.0, 354.0, 184.0], super::PANEL);
    text(v, "COMPLETE TRANSFORM", 126.0, 58.0, ACCENT, 75);
    let mut field_detail = None;
    let labels = field_labels(draft.id);
    for (index, label) in labels.into_iter().enumerate() {
        if matches!(draft.id, ObjectId::Decal(_)) && index == 5 {
            continue;
        }
        if matches!(draft.id, ObjectId::Pillar(_)) && matches!(index, 5 | 6) {
            continue;
        }
        if matches!(draft.id, ObjectId::Prop(_)) && matches!(index, 4 | 5) {
            continue;
        }
        if !matches!(draft.id, ObjectId::Prop(_)) && index >= 7 {
            continue;
        }
        let col = u16::try_from(index / 3).unwrap_or(0);
        let row = u16::try_from(index % 3).unwrap_or(0);
        let x = f32::from(col).mul_add(111.0, 126.0);
        let y = f32::from(row).mul_add(30.0, 87.0);
        let field_label = if index == 6 && matches!(draft.id, ObjectId::Decal(_)) {
            "In-plane spin"
        } else if index == 3 && matches!(draft.id, ObjectId::Prop(_)) {
            "Scale"
        } else if index == 3 && matches!(draft.id, ObjectId::Pillar(_)) {
            "Diameter"
        } else if index == 4 && matches!(draft.id, ObjectId::Ramp(_)) {
            "Rise"
        } else {
            label
        };
        text(
            v,
            field_label,
            x,
            y,
            super::AXIS_COLORS.get(index).copied().unwrap_or(MUTED),
            23,
        );
        let value = draft.fields.get(index).map_or("", String::as_str);
        if draft.active == Some(index)
            || (draft.active.is_none()
                && app.focused_action() == Some(Action::TransformField(index)))
        {
            field_detail = Some((field_label, value));
        }
        popup_button(
            v,
            hits,
            [x, y + 9.0, 101.0, 13.0],
            value,
            Action::TransformField(index),
        );
        if draft.active == Some(index) {
            text(v, "<", x + 94.0, y + 12.0, ACCENT, 1);
        }
        if matches!(draft.error, Some(Error::Field(field)) if field == index) {
            text(v, "Enter a finite number", x, y + 22.0, super::ERROR, 27);
        }
    }
    draw_field_detail(v, field_detail);
    if let Some(Error::Pose(error)) = &draft.error {
        crate::editor::build::feedback::draw_field_error(v, error, [126.0, 183.0], 82, 3);
    } else {
        text(
            v,
            "Y uses the selection's authored coordinate basis.",
            126.0,
            184.0,
            INK,
            85,
        );
        text(
            v,
            "Cmd/Ctrl A clears a field. Enter finishes typing.",
            126.0,
            195.0,
            MUTED,
            85,
        );
    }
    for (x, label, action) in [
        (126.0, "Preview", Action::TransformPreview),
        (238.0, "Apply pose", Action::TransformApply),
        (350.0, "Cancel", Action::ClosePopup),
    ] {
        popup_button(v, hits, [x, 213.0, 101.0, 13.0], label, action);
    }
}

fn draw_field_detail(v: &mut Paint<'_>, field: Option<(&str, &str)>) {
    if let Some((label, value)) = field {
        exact_text(v, &format!("{label}  {value}"), [126.0, 70.0], INK);
    } else {
        text(
            v,
            "Edit all fields, preview, then apply once.",
            126.0,
            70.0,
            MUTED,
            80,
        );
    }
}

fn draw_preview(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    rect(v, [122.0, 207.0, 348.0, 31.0], super::PANEL);
    text(
        v,
        "POSE PREVIEW / source unchanged",
        130.0,
        211.0,
        ACCENT,
        60,
    );
    popup_button(
        v,
        hits,
        [130.0, 222.0, 105.0, 12.0],
        "Edit pose",
        Action::TransformEdit,
    );
    popup_button(
        v,
        hits,
        [242.0, 222.0, 105.0, 12.0],
        "Apply pose",
        Action::TransformApply,
    );
    popup_button(
        v,
        hits,
        [354.0, 222.0, 105.0, 12.0],
        "Cancel",
        Action::ClosePopup,
    );
}
