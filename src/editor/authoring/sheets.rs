use super::{Action, App, Command, Draft, Hit, Paint, Popup, Tool, Value, ui};
pub(in crate::editor) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if let Some(Popup::AuthoringForm(draft)) = &app.popup
        && draft.preview
    {
        let top = if draft.tool == Tool::Glazing {
            191.0
        } else {
            207.0
        };
        ui::rect(
            v,
            [122.0, top, 348.0, 238.0 - top],
            [0.075, 0.11, 0.14, 1.0],
        );
        super::frosting::draw(app, draft, v, hits);
        let adjacent_room = draft.tool == Tool::Room && app.view.simple && !app.dock.advanced;
        ui::text(
            v,
            if adjacent_room {
                "ADJACENT ROOM PREVIEW / nothing added yet"
            } else if draft.tool == Tool::Glazing {
                "GLAZING PREVIEW"
            } else {
                "VALIDATED PREVIEW / source unchanged"
            },
            130.0,
            211.0,
            ui::INK,
            80,
        );
        for (x, label, action) in [
            (130.0, "Edit fields", Action::Author(Command::Field(0))),
            (242.0, "Apply", Action::Author(Command::Apply)),
            (354.0, "Cancel", Action::ClosePopup),
        ] {
            if !adjacent_room || action != Action::Author(Command::Field(0)) {
                ui::popup_button(v, hits, [x, 222.0, 105.0, 12.0], label, action);
            }
        }
        if draft.tool == Tool::Water {
            draw_water_slice(app, draft, v, hits);
        }
        return;
    }

    ui::dim_window(app, v, 0.65);
    ui::rect(v, [116.0, 40.0, 354.0, 197.0], [0.075, 0.11, 0.14, 1.0]);
    let Some(Popup::AuthoringForm(draft)) = &app.popup else {
        draw_hub(v, hits);
        return;
    };
    draw_form(app, draft, v, hits);
}

pub(in crate::editor) fn draw_trim_finish(
    app: &App,
    draft: &Draft,
    page: usize,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
) {
    ui::dim_window(app, v, 0.65);
    ui::rect(v, [116.0, 40.0, 354.0, 197.0], [0.075, 0.11, 0.14, 1.0]);
    ui::text(v, "PREMADE WALL TRIM FINISH", 126.0, 49.0, ui::INK, 80);
    let current = trim_material(draft);
    draw_trim_current(app, current, v);
    let ids = app.trim_choices();
    if ids.is_empty() {
        ui::text(v, "No installed trim finishes", 126.0, 90.0, ui::INK, 60);
    }
    for (offset, (index, id)) in ids
        .iter()
        .enumerate()
        .skip(page.saturating_mul(super::TRIM_FINISH_PAGE_SIZE))
        .take(super::TRIM_FINISH_PAGE_SIZE)
        .enumerate()
    {
        let [x, y, _, height] = crate::editor::browser::trim_tile_bounds(offset);
        ui::popup_button(
            v,
            hits,
            [x, y, 330.0, height],
            "",
            Action::TrimFinish(index),
        );
        if current == id {
            for edge in [
                [x - 0.8, y - 0.8, 331.6, 0.8],
                [x - 0.8, y + height, 331.6, 0.8],
                [x - 0.8, y, 0.8, height],
                [x + 330.0, y, 0.8, height],
            ] {
                ui::rect(v, edge, ui::ACCENT);
            }
        }
        let name = app
            .catalog
            .get(id)
            .map_or(id.as_str(), |entry| entry.display_name.as_str());
        ui::text(v, name, x + 46.0, y + 4.0, ui::INK, 70);
        ui::text(v, id, x + 46.0, y + 14.0, ui::MUTED, 70);
        if current == id {
            ui::text(v, "CURRENT", x + 300.0, y + 4.0, ui::ACCENT, 9);
        }
    }
    if page > 0 {
        ui::popup_button(
            v,
            hits,
            [126.0, 218.0, 50.0, 13.0],
            "< Prev",
            Action::Page(false),
        );
    }
    let pages = ids
        .len()
        .saturating_sub(1)
        .checked_div(super::TRIM_FINISH_PAGE_SIZE)
        .unwrap_or(0)
        .saturating_add(1);
    ui::text(
        v,
        &format!("{} / {pages}", page.saturating_add(1)),
        184.0,
        220.0,
        ui::MUTED,
        14,
    );
    if page.saturating_add(1) < pages {
        ui::popup_button(
            v,
            hits,
            [238.0, 218.0, 50.0, 13.0],
            "Next >",
            Action::Page(true),
        );
    }
    ui::popup_button(
        v,
        hits,
        [350.0, 218.0, 105.0, 13.0],
        "Close",
        Action::ClosePopup,
    );
}

fn trim_material(draft: &Draft) -> &str {
    draft
        .fields
        .iter()
        .find(|(field, _)| field.path.as_ref() == "/trim/material")
        .map_or("", |(_, value)| value.as_str())
}

fn draw_trim_current(app: &App, current: &str, v: &mut Paint<'_>) {
    if let Some(entry) = app.catalog.get(current) {
        ui::text_px(
            v,
            &format!("Current: {} / {current}", entry.display_name),
            126.0,
            61.0,
            ui::MUTED,
            334.0,
        );
    } else {
        ui::text_px(
            v,
            &format!(
                "Saved finish is unavailable: {current}. Choosing one replaces it only when you Apply."
            ),
            126.0,
            61.0,
            ui::ERROR,
            334.0,
        );
    }
}

fn draw_form(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(
        v,
        &format!(
            "{} / record {}",
            draft.tool.title(),
            draft.index.saturating_add(1)
        ),
        126.0,
        49.0,
        ui::INK,
        85,
    );
    if let Some(prerequisite) = draft.glazing_prerequisite() {
        ui::text(v, prerequisite, 126.0, 77.0, ui::INK, 85);
        draw_form_navigation(app, draft, v, hits);
        ui::popup_button(
            v,
            hits,
            [350.0, 218.0, 105.0, 13.0],
            "Close",
            Action::ClosePopup,
        );
        return;
    }
    if draft.tool == Tool::Elevator {
        super::elevators::draw(draft, v, hits);
    } else if draft.tool == Tool::WallTrim && draft.page > 0 {
        draw_wall_selection(app, draft, v, hits);
    } else {
        draw_form_fields(app, draft, v, hits);
    }
    if draft.tool == Tool::Route && !draft.preview {
        for (x, label, kind) in [
            (126.0, "+ Move", "move"),
            (211.0, "+ Wait", "wait"),
            (296.0, "+ Pose", "play"),
            (381.0, "- Last", "remove"),
        ] {
            ui::popup_button(
                v,
                hits,
                [x, 198.0, 75.0, 12.0],
                label,
                Action::Author(Command::RouteStep(kind)),
            );
        }
    } else if super::creatures::native(draft.tool) {
        super::creatures::draw_actions(draft, v, hits);
    } else if draft.tool == Tool::Glazing {
        ui::popup_button(
            v,
            hits,
            [126.0, 196.0, 121.0, 15.0],
            super::generators::RIBBED_GLAZING_NAME,
            Action::Author(Command::RibbedGlazing),
        );
        super::frosting::draw(app, draft, v, hits);
    } else if draft.tool != Tool::Elevator {
        ui::text(v, form_hint(draft.tool), 126.0, 197.0, ui::INK, 90);
    }
    for (x, label, action) in [
        (126.0, "Preview", Action::Author(Command::Preview)),
        (238.0, "Apply", Action::Author(Command::Apply)),
        (350.0, "Cancel", Action::ClosePopup),
    ] {
        ui::popup_button(v, hits, [x, 218.0, 105.0, 13.0], label, action);
    }
    draw_form_navigation(app, draft, v, hits);
}

fn draw_form_fields(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    for (index, (field, value)) in draft
        .fields
        .iter()
        .enumerate()
        .skip(draft.page.saturating_mul(6))
        .take(6)
    {
        let row = u16::try_from(index % 6).unwrap_or(0);
        let y = f32::from(row).mul_add(18.0, 66.0);
        let label = if draft.tool == Tool::Route {
            field
                .path
                .split('/')
                .nth(2)
                .and_then(|part| part.parse::<usize>().ok())
                .map_or_else(
                    || field.label.to_owned(),
                    |step| format!("Step {} / {}", step.saturating_add(1), field.label),
                )
        } else if super::creatures::native(draft.tool) && field.path.contains("/routes/")
            || super::creatures::native(draft.tool) && field.path.contains("/tall_guest/")
        {
            format!(
                "{} {}",
                field
                    .path
                    .trim_start_matches('/')
                    .replace("feltling/", "")
                    .replace("tall_guest/", ""),
                field.label
            )
        } else {
            field.label.to_owned()
        };
        let display_value = if let super::Kind::Choice {
            fallback,
            options: _,
        } = field.kind
        {
            let current = if value.is_empty() {
                fallback
            } else {
                value.as_str()
            };
            std::borrow::Cow::Owned(format!("{current} >"))
        } else if draft.tool == Tool::Glazing
            && draft.active != Some(index)
            && field.path == "/glass"
            && value == crate::engine::level::RIBBED_WINDOW_GLASS
        {
            std::borrow::Cow::Borrowed(super::generators::RIBBED_GLAZING_NAME)
        } else if field.path == "/trim/material" && app.view.simple && !app.dock.advanced {
            app.catalog.get(value).map_or_else(
                || std::borrow::Cow::Owned(format!("Unavailable: {value}")),
                |entry| std::borrow::Cow::Borrowed(entry.display_name.as_str()),
            )
        } else {
            std::borrow::Cow::Borrowed(value.as_str())
        };
        ui::text(v, &label, 126.0, y + 3.0, ui::INK, 43);
        let cycle = super::wiring::offers_choice(draft.tool, &field.path);
        if cycle {
            ui::popup_button(
                v,
                hits,
                [433.0, y, 23.0, 14.0],
                ">",
                Action::Author(Command::Cycle(index)),
            );
        }
        ui::popup_button(
            v,
            hits,
            [290.0, y, if cycle { 141.0 } else { 166.0 }, 14.0],
            &format!(
                "{}{display_value}{}",
                if draft.active == Some(index) {
                    "> "
                } else {
                    ""
                },
                if field.path == "/trim/material" && app.view.simple && !app.dock.advanced {
                    " >"
                } else {
                    ""
                }
            ),
            Action::Author(Command::Field(index)),
        );
    }
}

fn draw_form_navigation(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    if matches!(draft.tool, Tool::Elevator | Tool::EmptyWindow) {
        return;
    }
    if draft.tool == Tool::WallTrim {
        let count = app
            .document
            .as_ref()
            .map_or(0, |doc| doc.level().walls.len());
        if draft.page > 0 {
            ui::popup_button(
                v,
                hits,
                [126.0, 180.0, 100.0, 12.0],
                "< Settings / walls",
                Action::Author(Command::Page(false)),
            );
        }
        if draft.page.saturating_mul(6) < count {
            ui::popup_button(
                v,
                hits,
                [238.0, 180.0, 105.0, 12.0],
                "Choose walls >",
                Action::Author(Command::Page(true)),
            );
        }
    } else {
        draw_navigation(draft, v, hits, app.view.simple);
    }
}

fn draw_hub(v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(v, "SPACE, ENVIRONMENT AND LOGIC", 126.0, 50.0, ui::INK, 80);
    for (index, tool) in [
        Tool::Elevator,
        Tool::Ramp,
        Tool::Stairs,
        Tool::Rail,
        Tool::Water,
        Tool::Sky,
        Tool::Weather,
        Tool::Sun,
        Tool::Ceiling,
        Tool::LocalFloor,
        Tool::GlobalPatch,
        Tool::GlobalRegion,
        Tool::Route,
        Tool::AcousticMaterial,
        Tool::Shaft,
        Tool::Light,
        Tool::Logic,
        Tool::Connection,
        Tool::Arrival,
    ]
    .into_iter()
    .enumerate()
    {
        let x = f32::from(u16::try_from(index % 2).unwrap_or(0)).mul_add(170.0, 126.0);
        let y = f32::from(u16::try_from(index / 2).unwrap_or(0)).mul_add(18.0, 62.0);
        ui::popup_button(
            v,
            hits,
            [x, y, 160.0, 18.0],
            if tool == Tool::Elevator {
                "Elevator: enter coordinates"
            } else {
                tool.title()
            },
            if tool == Tool::Elevator {
                Action::Author(Command::Create(tool))
            } else {
                Action::Author(Command::Open(tool))
            },
        );
    }
    ui::text(
        v,
        "Select a room to edit ceiling or local surfaces.",
        126.0,
        221.0,
        ui::INK,
        90,
    );
    ui::popup_button(
        v,
        hits,
        [350.0, 218.0, 105.0, 13.0],
        "Close",
        Action::ClosePopup,
    );
}

fn draw_navigation(draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>, simple: bool) {
    let editable = draft.glazing_prerequisite().is_none();
    if editable && draft.page > 0 {
        ui::popup_button(
            v,
            hits,
            [126.0, 180.0, 48.0, 12.0],
            "< Page",
            Action::Author(Command::Page(false)),
        );
    }
    if editable && draft.page.saturating_add(1).saturating_mul(6) < draft.fields.len() {
        ui::popup_button(
            v,
            hits,
            [180.0, 180.0, 48.0, 12.0],
            if matches!(draft.tool, Tool::Column | Tool::Pillar) {
                "Trim >"
            } else {
                "Page >"
            },
            Action::Author(Command::Page(true)),
        );
    }
    if simple && matches!(draft.tool, Tool::Column | Tool::Pillar | Tool::ArcWall) {
        return;
    }
    if !draft.tool.singleton()
        && !matches!(
            draft.tool,
            Tool::Ceiling | Tool::LocalFloor | Tool::Feltling | Tool::TallGuest | Tool::Shaft
        )
    {
        for (x, label, action) in [
            (238.0, "<", Action::Author(Command::Record(false))),
            (270.0, ">", Action::Author(Command::Record(true))),
            (302.0, "New", Action::Author(Command::New)),
        ] {
            ui::popup_button(v, hits, [x, 180.0, 30.0, 12.0], label, action);
        }
    }
    if !matches!(draft.tool, Tool::Ceiling | Tool::LocalFloor | Tool::Shaft) {
        ui::popup_button(
            v,
            hits,
            [350.0, 180.0, 105.0, 12.0],
            if super::creatures::native(draft.tool) {
                "Remove controller"
            } else {
                "Delete record"
            },
            Action::Author(Command::Delete),
        );
    }
}

fn draw_water_slice(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let Some(doc) = &app.document else { return };
    let Ok(record) = draft.record() else { return };
    let value = |key: &str, default: f32| {
        record
            .get(key)
            .and_then(Value::as_f64)
            .and_then(|n| n.to_string().parse::<f32>().ok())
            .unwrap_or(default)
    };
    let x = value("x", 0.0);
    let z = value("z", 0.0);
    let width = value("width", 2.0 * value("radius", 1.0));
    let depth = value("depth", 2.0 * value("radius", 1.0));
    let surface = value("surface_y", 0.0);
    let bottom = value("bottom_y", surface - 2.0);
    let floor = crate::engine::level::WalkableFloor::from_level(doc.level());
    let (origin, length, across) = if draft.slice_z {
        (z, depth, width.mul_add(0.5, x))
    } else {
        (x, width, depth.mul_add(0.5, z))
    };
    let low = bottom - 1.0;
    let high = surface + 1.0;
    let screen_y = |height: f32| {
        ((height - low) / (high - low))
            .clamp(0.0, 1.0)
            .mul_add(-80.0, 151.0)
    };
    ui::rect(v, [292.0, 42.0, 173.0, 133.0], [0.055, 0.08, 0.1, 0.95]);
    ui::text(
        v,
        &format!(
            "{} slice / Y {bottom:.2}..{surface:.2}",
            if draft.slice_z { "Z" } else { "X" }
        ),
        298.0,
        49.0,
        ui::INK,
        42,
    );
    ui::rect(
        v,
        [
            298.0 + 160.0 / (length + 2.0),
            screen_y(surface),
            160.0 * length / (length + 2.0),
            screen_y(bottom) - screen_y(surface),
        ],
        [0.2, 0.55, 0.85, 0.35],
    );
    for index in 0_u16..160 {
        let axis = origin - 1.0 + (length + 2.0) * f32::from(index) / 160.0;
        let (sx, sz) = if draft.slice_z {
            (across, axis)
        } else {
            (axis, across)
        };
        for room in 0..doc.level().rooms.len() {
            if let Some(height) = floor.height_in_room(room, sx, sz) {
                ui::rect(
                    v,
                    [298.0 + f32::from(index), screen_y(height), 1.0, 1.5],
                    [0.9, 0.82, 0.55, 1.0],
                );
            }
        }
    }
    ui::text(v, "Blue: water; gold: surface", 298.0, 155.0, ui::INK, 42);
    ui::popup_button(
        v,
        hits,
        [298.0, 164.0, 160.0, 10.0],
        "Switch X / Z slice",
        Action::Author(Command::Slice),
    );
}

fn draw_wall_selection(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let Some(doc) = &app.document else { return };
    let selection = draft
        .fields
        .iter()
        .find(|(field, _)| field.path.as_ref() == "/wall_selection")
        .map_or("", |(_, value)| value.as_str());
    for (index, wall) in doc
        .level()
        .walls
        .iter()
        .enumerate()
        .skip(draft.page.saturating_sub(1).saturating_mul(6))
        .take(6)
    {
        let number = index.saturating_add(1);
        let checked = selection
            .split(',')
            .filter_map(|part| part.trim().parse::<usize>().ok())
            .any(|value| value == number);
        let y = f32::from(u16::try_from(index % 6).unwrap_or(0)).mul_add(18.0, 66.0);
        ui::popup_button(
            v,
            hits,
            [126.0, y, 330.0, 14.0],
            &format!(
                "[{}] Wall {number} / X {:.2} Z {:.2} / {:.2}m",
                if checked { "x" } else { " " },
                wall.x,
                wall.z,
                wall.length()
            ),
            Action::Author(Command::ToggleWall(index)),
        );
    }
}

fn form_hint(tool: Tool) -> &'static str {
    if tool == Tool::Logic {
        "Use > for All, Any, Delay, Counter, Latch or Reset. Wire inputs separately."
    } else if tool == Tool::Connection {
        "Type or use > to choose. Linked exit flags on page 2. Blank = carry none."
    } else if tool == Tool::Arrival {
        "Save the marker, then choose it in the departing map's Wiring sheet."
    } else if tool == Tool::Shaft {
        "Cuts BOTH floors/ceilings; tall carrier. Add stairs and landings next."
    } else if tool == Tool::Deck {
        "Join flush room floors. Keep barriers until both long edges are protected."
    } else if tool == Tool::Stairs {
        "Positive rise; Page > reverse ascent. Cut the shaft first."
    } else if tool == Tool::Light {
        "World Y selects the storey. Blank follows the first room ceiling."
    } else if tool == Tool::Elevator {
        "Clear side shaft 2.6 x 2.5 m; matching hall openings. More > stops."
    } else if matches!(tool, Tool::GlobalPatch | Tool::GlobalRegion) {
        "GLOBAL: affects ALL overlapping storeys."
    } else if matches!(
        tool,
        Tool::Column | Tool::Pillar | Tool::ArcWall | Tool::WallTrim
    ) {
        "Click trim to cycle. Blank height follows ceiling."
    } else if tool == Tool::Tunnel {
        "One flat room; 0.9 m clear landings. Esc cancels."
    } else if tool == Tool::Recess {
        "Solid backing required. More > materials / optional trim."
    } else if tool == Tool::EmptyWindow {
        "Fit the window within the wall and clear of other openings."
    } else if tool == Tool::Surround {
        "Follows opening size. Delete removes surround only."
    } else if tool == Tool::RailPath {
        "Corners use X,Z pairs; blank Y/rise follows the floor."
    } else {
        "Blank = automatic / omitted. Ctrl/Cmd A clears."
    }
}
