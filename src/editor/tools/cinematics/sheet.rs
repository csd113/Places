use super::{App, Command, Draft};
use crate::editor::document::cinematics::value_at;
use crate::editor::ui::{self, Action, Hit, Paint};
pub(in crate::editor) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::rect(v, [0.0, 38.0, 480.0, 204.0], [0.055, 0.08, 0.11, 1.0]);
    ui::text(v, "ADVANCED / CINEMATICS", 6.0, 42.0, ui::INK, 55);
    ui::popup_button(
        v,
        hits,
        [430.0, 40.0, 44.0, 12.0],
        "Close",
        Action::ClosePopup,
    );
    let Some(d) = &app.cinematics else {
        return;
    };
    setup(app, d, v, hits);
    sequences(app, d, v, hits);
    rows(d, v, hits);
    fields(d, v, hits);
    footer(d, v, hits);
}

fn setup(app: &App, d: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    for (x, width, label, command) in [
        (6.0, 36.0, "New", Command::New),
        (46.0, 42.0, "Apply", Command::Apply),
        (92.0, 43.0, "Remove", Command::Remove),
        (139.0, 76.0, "Capture start", Command::CaptureStart),
        (219.0, 81.0, "Capture endpoint", Command::CaptureEnd),
        (306.0, 44.0, "Check", Command::Preview),
        (354.0, 44.0, "Cancel", Command::Cancel),
    ] {
        let enabled = (command != Command::Remove || d.original.is_some())
            && (command != Command::CaptureEnd
                || value_at(&d.sequence, &format!("/steps/{}/motion/kind", d.row)) == "move");
        ui::button(
            v,
            hits,
            [x, 55.0, width, 12.0],
            label,
            Action::Cinematic(command),
            enabled,
        );
    }
    ui::text(
        v,
        value_at(&d.sequence, "/id").as_str().unwrap_or("New"),
        402.0,
        57.0,
        ui::INK,
        40,
    );
    let controller = d
        .owner
        .and_then(|id| {
            app.document
                .as_ref()?
                .objects()
                .iter()
                .find(|o| o.id == id)
                .map(|o| o.label.clone())
        })
        .unwrap_or_else(|| {
            if d.original.is_some() {
                "Events only".into()
            } else {
                "Choose trigger / prop".into()
            }
        });
    button(
        v,
        hits,
        [6.0, 70.0, 155.0, 12.0],
        &format!("Controller: {controller}"),
        Command::Owner,
    );
    button(
        v,
        hits,
        [165.0, 70.0, 170.0, 12.0],
        &format!(
            "End: {}",
            d.destination.as_deref().unwrap_or("Return control")
        ),
        Command::Destination,
    );
    button(
        v,
        hits,
        [339.0, 70.0, 135.0, 12.0],
        if d.once {
            if matches!(d.owner, Some(crate::editor::document::ObjectId::Prop(_))) {
                "Once on success"
            } else {
                "Once per reset"
            }
        } else {
            "Repeat"
        },
        Command::Once,
    );
}

fn sequences(app: &App, d: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(v, "SEQUENCES (click to edit)", 6.0, 86.0, ui::MUTED, 36);
    if let Some(rows) = app
        .document
        .as_ref()
        .and_then(|doc| value_at(doc.raw(), "/sequences").as_array())
    {
        for (slot, (index, row)) in rows
            .iter()
            .enumerate()
            .filter(|(_, r)| !value_at(r, "/cinematic").is_null())
            .skip(d.list_page.saturating_mul(6))
            .take(6)
            .enumerate()
        {
            button(
                v,
                hits,
                [6.0, 98.0 + line(slot), 110.0, 12.0],
                value_at(row, "/id").as_str().unwrap_or("?"),
                Command::Sequence(index),
            );
        }
    }
    button(
        v,
        hits,
        [6.0, 179.0, 52.0, 12.0],
        "< List",
        Command::ListPage(false),
    );
    button(
        v,
        hits,
        [62.0, 179.0, 54.0, 12.0],
        "List >",
        Command::ListPage(true),
    );
}

fn rows(d: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(v, "ORDERED STEPS", 122.0, 86.0, ui::MUTED, 32);
    if let Some(rows) = value_at(&d.sequence, "/steps").as_array() {
        let start = (d.row / 5).saturating_mul(5);
        for (index, row) in rows.iter().enumerate().skip(start).take(5) {
            let label = value_at(row, "/motion/kind")
                .as_str()
                .or_else(|| {
                    if value_at(row, "/action/action") == "run_script" {
                        Some("Script")
                    } else {
                        value_at(row, "/step").as_str()
                    }
                })
                .unwrap_or("?");
            button(
                v,
                hits,
                [122.0, 98.0 + line(index.saturating_sub(start)), 119.0, 12.0],
                &format!(
                    "{} {} {label}",
                    if index == d.row { ">" } else { " " },
                    index.saturating_add(1)
                ),
                Command::Row(index),
            );
        }
        if start > 0 {
            button(
                v,
                hits,
                [122.0, 165.0, 56.0, 12.0],
                "< Steps",
                Command::Row(start.saturating_sub(1)),
            );
        }
        let next = start.saturating_add(5);
        if next < rows.len() {
            button(
                v,
                hits,
                [182.0, 165.0, 59.0, 12.0],
                "Steps >",
                Command::Row(next),
            );
        }
    }
    for (slot, (label, command)) in [
        ("Up", Command::Up),
        ("Down", Command::Down),
        ("Delete", Command::RemoveRow),
    ]
    .into_iter()
    .enumerate()
    {
        button(
            v,
            hits,
            [122.0 + column(slot), 179.0, 37.0, 12.0],
            label,
            command,
        );
    }
    for (slot, label) in ["Move", "Follow", "Orbit", "Wait", "Script"]
        .into_iter()
        .enumerate()
    {
        if let Ok(kind) = u8::try_from(slot) {
            button(
                v,
                hits,
                [6.0 + column(slot), 195.0, 37.0, 12.0],
                label,
                Command::Add(kind),
            );
        }
    }
}

fn fields(d: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(
        v,
        "FIELDS / world metres; angles in degrees",
        248.0,
        86.0,
        ui::MUTED,
        60,
    );
    for (index, (path, value)) in d
        .fields()
        .iter()
        .enumerate()
        .skip(d.page.saturating_mul(7))
        .take(7)
    {
        // Short display values do not round or rewrite the stored camera pose.
        let display = d
            .sequence
            .pointer(path)
            .and_then(serde_json::Value::as_f64)
            .map_or_else(|| value.clone(), |number| format!("{number:.3}"));
        let text = d
            .edit
            .as_ref()
            .filter(|(p, _)| p == path)
            .map_or(display.as_str(), |(_, text)| text.as_str());
        let label = field_label(path, d.row);
        button(
            v,
            hits,
            [248.0, 98.0 + line(index % 7), 226.0, 12.0],
            &format!("{label}: {text}"),
            Command::Field(index),
        );
    }
    button(
        v,
        hits,
        [248.0, 195.0, 38.0, 12.0],
        "< Fields",
        Command::Page(false),
    );
    button(
        v,
        hits,
        [290.0, 195.0, 38.0, 12.0],
        "Fields >",
        Command::Page(true),
    );
    let row = value_at(&d.sequence, &format!("/steps/{}", d.row));
    if value_at(row, "/step") == "camera" {
        let aim = value_at(row, "/aim/kind")
            .as_str()
            .unwrap_or("keep")
            .replace('_', " ");
        button(
            v,
            hits,
            [332.0, 195.0, 72.0, 12.0],
            &format!("Aim: {aim}"),
            Command::Aim,
        );
        if value_at(row, "/motion/kind") == "move" {
            let easing = value_at(row, "/motion/easing").as_str().unwrap_or("linear");
            button(
                v,
                hits,
                [408.0, 195.0, 66.0, 12.0],
                &format!("Ease: {easing}"),
                Command::Easing,
            );
        }
    }
}

fn footer(d: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let row = value_at(&d.sequence, &format!("/steps/{}", d.row));
    let left = [6.0, 210.0, 235.0, 12.0];
    let right = [248.0, 210.0, 226.0, 12.0];
    if value_at(row, "/step") == "camera" {
        for (bounds, label, path, reason, command) in [
            (
                left,
                "Motion target",
                "/motion/target",
                "Choose Follow or Orbit to track a target",
                Command::Target,
            ),
            (
                right,
                "Look at",
                "/aim/target",
                "Choose Look at to track a second target",
                Command::AimTarget,
            ),
        ] {
            let target = value_at(row, path);
            let text = if target.is_null() {
                reason.to_owned()
            } else {
                let id = value_at(target, "/id").as_str().unwrap_or("point");
                format!("{label}: {id} >")
            };
            ui::button(
                v,
                hits,
                bounds,
                &text,
                Action::Cinematic(command),
                !target.is_null(),
            );
        }
    } else if value_at(row, "/action/action") == "run_script" {
        let script = value_at(row, "/action/script")
            .as_str()
            .filter(|path| !path.is_empty());
        let handler = value_at(row, "/action/handler")
            .as_str()
            .filter(|name| !name.is_empty());
        button(
            v,
            hits,
            left,
            &format!("Script: {}", script.unwrap_or("Choose a linked module")),
            Command::Script,
        );
        ui::button(
            v,
            hits,
            right,
            &format!(
                "Handler: {}",
                handler.unwrap_or("Choose an exported handler")
            ),
            Action::Cinematic(Command::Handler),
            script.is_some(),
        );
    } else {
        ui::text(
            v,
            "Edit other sequence actions in Events. Apply this draft before switching.",
            6.0,
            212.0,
            ui::MUTED,
            100,
        );
    }
    ui::text(
        v,
        "Interact spends Once on success. Entering a trigger spends Once immediately.",
        6.0,
        226.0,
        ui::MUTED,
        130,
    );
    ui::text(
        v,
        "Offsets use world axes. Follow or orbit may cut. Test level changes in the exported project.",
        6.0,
        235.0,
        ui::MUTED,
        130,
    );
}

fn button(v: &mut Paint<'_>, hits: &mut Vec<Hit>, rect: [f32; 4], label: &str, command: Command) {
    ui::popup_button(v, hits, rect, label, Action::Cinematic(command));
}
fn line(index: usize) -> f32 {
    f32::from(u16::try_from(index).unwrap_or(0)) * 13.0
}
fn column(index: usize) -> f32 {
    f32::from(u16::try_from(index).unwrap_or(0)) * 40.0
}

pub(super) fn field_label(path: &str, row: usize) -> String {
    let name = path
        .strip_prefix(&format!("/steps/{row}/"))
        .or_else(|| path.strip_prefix("/cinematic/"))
        .unwrap_or(path);
    let mut label = name
        .trim_start_matches('/')
        .split('/')
        .map(|part| match part {
            "0" => "X",
            "1" => "Y",
            "2" => "Z",
            "start" => "Start view",
            "position" => "position",
            "yaw_degrees" => "yaw degrees",
            "pitch_degrees" => "pitch degrees",
            "seconds" => "Duration (s)",
            "timeout" => "Timeout (s)",
            "speed" => "Speed (m/s)",
            "x" => "X (m)",
            "y" => "Y (m)",
            "z" => "Z (m)",
            "motion" => "Camera",
            "aim" => "Look-at",
            "target" => "target",
            "offset" => "world offset",
            "id" => "ID",
            "radius" => "radius metres",
            "height" => "height metres",
            "start_degrees" => "start angle degrees",
            "sweep_degrees" => "sweep degrees",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ");
    if name.contains("/position/") || name.contains("/offset/") {
        label.push_str(" (m)");
    }
    label
}
