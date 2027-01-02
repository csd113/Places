use crate::editor::ui::{self, Action, Hit, Paint};
use crate::editor::{App, actions::Popup};

const MODULES: usize = 12;
const DIAGNOSTIC_LINES: usize = 20;

impl App {
    pub(in crate::editor) fn page_scripts(&mut self, forward: bool) {
        let (page, count) = if matches!(self.popup, Some(Popup::ScriptDiagnostics)) {
            (
                &mut self.dock.diagnostic_page,
                diagnostics(&self.script_feedback)
                    .len()
                    .div_ceil(DIAGNOSTIC_LINES),
            )
        } else if matches!(self.popup, Some(Popup::Scripts))
            && let Some(doc) = &self.document
        {
            (
                &mut self.dock.script_page,
                doc.script_paths().len().div_ceil(MODULES),
            )
        } else {
            return;
        };
        let last = count.saturating_sub(1);
        *page = if forward {
            page.saturating_add(1).min(last)
        } else {
            (*page).min(last).saturating_sub(1)
        };
    }
}

fn pagination(v: &mut Paint<'_>, hits: &mut Vec<Hit>, requested: usize, pages: usize) -> usize {
    let page = requested.min(pages.saturating_sub(1));
    if pages > 1 {
        ui::button(
            v,
            hits,
            [264.0, 53.0, 48.0, 11.0],
            "< Previous",
            Action::ScriptPage(false),
            page > 0,
        );
        ui::text(
            v,
            &format!("{}/{pages}", page.saturating_add(1)),
            318.0,
            55.0,
            ui::MUTED,
            10,
        );
        ui::button(
            v,
            hits,
            [366.0, 53.0, 48.0, 11.0],
            "Next >",
            Action::ScriptPage(true),
            page.saturating_add(1) < pages,
        );
    }
    page
}

pub(in crate::editor) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::rect(v, [0.0, 38.0, 480.0, 204.0], [0.055, 0.08, 0.11, 1.0]);
    let Some(doc) = &app.document else {
        return;
    };
    match &app.popup {
        Some(Popup::Scripts) => {
            draw_modules(doc, v, hits, app.dock.script_page);
        }
        Some(Popup::ScriptHandlers {
            target,
            path,
            names,
            page,
        }) => {
            ui::text(
                v,
                &format!("LINK TO {} / {path}", target.label()),
                8.0,
                43.0,
                ui::INK,
                125,
            );
            ui::button(
                v,
                hits,
                [8.0, 53.0, 45.0, 11.0],
                "Previous",
                Action::Page(false),
                *page > 0,
            );
            ui::button(
                v,
                hits,
                [57.0, 53.0, 45.0, 11.0],
                "Next",
                Action::Page(true),
                page.saturating_add(1) < names.len().div_ceil(20),
            );
            {
                for (index, name) in names
                    .iter()
                    .enumerate()
                    .skip(page.saturating_mul(20))
                    .take(20)
                {
                    ui::popup_button(
                        v,
                        hits,
                        [
                            if index % 20 < 10 { 8.0 } else { 242.0 },
                            f32::from(u16::try_from(index % 10).unwrap_or(0)).mul_add(15.0, 80.0),
                            228.0,
                            13.0,
                        ],
                        name,
                        Action::ScriptHandler(index),
                    );
                }
            }
        }
        Some(Popup::ScriptEdit {
            path,
            cursor,
            scroll,
            all,
        }) => {
            draw_source(app, v, hits, path, *cursor, *scroll, *all);
        }
        Some(Popup::ScriptDiagnostics) => {
            draw_diagnostics(app, v, hits);
        }
        _ => {}
    }
    ui::popup_button(
        v,
        hits,
        [420.0, 53.0, 48.0, 11.0],
        "Close",
        Action::ClosePopup,
    );
}

fn location(source: &str, cursor: usize) -> (usize, usize) {
    let prefix = source.get(..cursor).unwrap_or_default();
    let line = prefix.bytes().filter(|c| *c == b'\n').count();
    let column = prefix
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .chars()
        .count();
    (line, column)
}

fn visible_source(source: &str, scroll: usize, column: usize) -> impl Iterator<Item = String> + '_ {
    source.split('\n').skip(scroll).take(20).map(move |line| {
        line.chars()
            .skip(column.saturating_sub(110))
            .take(128)
            .collect()
    })
}

pub(in crate::editor) fn script_context(app: &App) -> Option<serde_json::Value> {
    let doc = app.document.as_ref()?;
    let revision = doc.revision().sequence();
    if let Some(Popup::ScriptScope(scope)) = &app.popup {
        return Some(scope.context());
    }
    if let Some(Popup::ScriptEdit {
        path,
        cursor,
        scroll,
        all,
    }) = &app.popup
    {
        let source = doc.script_text(path)?;
        let (line, column) = location(source, *cursor);
        return Some(serde_json::json!({
            "kind":"script", "target":path, "revision":revision, "label":doc.script_label(path),
            "line":line.saturating_add(1), "column":column.saturating_add(1), "bytes":source.len(),
            "selected_all":all,"first_line":scroll.saturating_add(1),
            "visible_lines":visible_source(source,*scroll,column).collect::<Vec<_>>(),
        }));
    }
    if let Some(Popup::ScriptHandlers {
        target,
        path,
        names: _,
        page,
    }) = &app.popup
    {
        return Some(serde_json::json!({
            "kind":"script-handlers","target":path,"revision":revision,"owner":target.label(),"page":page,
        }));
    }
    if matches!(app.popup, Some(Popup::ScriptDiagnostics)) {
        let problem = app.script_problem();
        return Some(serde_json::json!({
            "kind":"script-diagnostics", "target":problem.map(|(path,_)|path), "line":problem.and_then(|(_,line)|line),
            "revision":revision,"page":app.dock.diagnostic_page,
        }));
    }
    None
}

fn draw_source(
    app: &App,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    path: &str,
    cursor: usize,
    scroll: usize,
    all: bool,
) {
    let Some(doc) = &app.document else {
        return;
    };
    ui::text(v, &doc.script_label(path), 8.0, 43.0, ui::INK, 115);
    let binding_control = if doc.script_links(path).active() {
        (106.0, 70.0, "Link handler >", Action::ScriptLink)
    } else {
        (
            106.0,
            70.0,
            "Link scope >",
            Action::ScriptScope(crate::editor::tools::scripting::Command::Open),
        )
    };
    for (x, w, label, action) in [
        (8.0, 45.0, "Save", Action::Save),
        (57.0, 45.0, "Check", Action::ScriptCheck),
        binding_control,
        (180.0, 60.0, "Modules >", Action::Scripts),
        (244.0, 65.0, "Diagnostics", Action::ScriptDiagnostics),
    ] {
        let enabled = action != Action::ScriptLink
            || crate::editor::tools::scripting::BindingTarget::capture(app).is_ok();
        ui::button(v, hits, [x, 53.0, w, 11.0], label, action, enabled);
    }
    ui::text(
        v,
        "Enter/Tab edit | arrows/Home/End move | Cmd A/C/V | Cmd S save | Cmd B check | Esc keeps buffer",
        8.0,
        68.0,
        ui::INK,
        130,
    );
    let source = doc.script_text(path).unwrap_or_default();
    let (line, column) = location(source, cursor);
    let horizontal = column.saturating_sub(110);
    for (index, display) in visible_source(source, scroll, column).enumerate() {
        let y = f32::from(u16::try_from(index).unwrap_or(0)).mul_add(7.5, 80.0);
        ui::text(
            v,
            &format!("{:>3}", scroll.saturating_add(index).saturating_add(1)),
            5.0,
            y,
            [0.4, 0.6, 0.6, 1.0],
            4,
        );
        ui::text_px(
            v,
            &display,
            20.0,
            y,
            if all {
                [0.37, 0.86, 0.71, 1.0]
            } else {
                ui::INK
            },
            455.0,
        );
        if scroll.saturating_add(index) == line {
            ui::rect(
                v,
                [
                    f32::from(u16::try_from(column.saturating_sub(horizontal)).unwrap_or(0))
                        .mul_add(4.0, 20.0),
                    y,
                    0.5,
                    5.5,
                ],
                [0.5, 1.0, 0.8, 1.0],
            );
        }
    }
    ui::text(
        v,
        &format!(
            "Line {} column {} / {} bytes{}",
            line.saturating_add(1),
            column.saturating_add(1),
            source.len(),
            if all { " / all selected" } else { "" }
        ),
        8.0,
        233.0,
        ui::INK,
        100,
    );
}

fn diagnostic_action(app: &App, path: &str) -> Option<Action> {
    if app.detached_problem() == Some(path) {
        return Some(Action::ScriptScope(
            crate::editor::tools::scripting::Command::Edit,
        ));
    }
    app.document
        .as_ref()?
        .script_paths()
        .iter()
        .position(|candidate| candidate == path)
        .map(Action::ScriptOpen)
}

fn draw_diagnostics(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::text(
        v,
        "LUAU DIAGNOSTICS / last check or Play",
        8.0,
        43.0,
        ui::INK,
        125,
    );
    ui::popup_button(
        v,
        hits,
        [8.0, 53.0, 60.0, 11.0],
        "Modules >",
        Action::Scripts,
    );
    let lines = diagnostics(&app.script_feedback);
    if let Some((path, line)) = app.script_problem()
        && let Some(action) = diagnostic_action(app, path)
    {
        let label = line.map_or_else(
            || "Open at error >".to_owned(),
            |number| format!("Open at error / line {number} >"),
        );
        ui::popup_button(v, hits, [72.0, 53.0, 145.0, 11.0], &label, action);
    }
    if lines.is_empty() {
        ui::text(
            v,
            "No current diagnostics. Check the module to refresh.",
            8.0,
            80.0,
            ui::MUTED,
            110,
        );
    }
    let page = pagination(
        v,
        hits,
        app.dock.diagnostic_page,
        lines.len().div_ceil(DIAGNOSTIC_LINES),
    );
    for (index, line) in lines
        .iter()
        .skip(page.saturating_mul(DIAGNOSTIC_LINES))
        .take(DIAGNOSTIC_LINES)
        .enumerate()
    {
        ui::text(
            v,
            line,
            8.0,
            f32::from(u16::try_from(index).unwrap_or(0)).mul_add(7.5, 80.0),
            ui::INK,
            110,
        );
    }
}

fn diagnostics(feedback: &str) -> Vec<String> {
    feedback
        .lines()
        .flat_map(|line| {
            line.chars()
                .collect::<Vec<_>>()
                .chunks(110)
                .map(|chunk| chunk.iter().collect::<String>())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn draw_modules(
    doc: &crate::editor::Document,
    v: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
    requested: usize,
) {
    ui::text(
        v,
        "LEVEL SCRIPTS / shared project + selected map",
        8.0,
        43.0,
        ui::INK,
        125,
    );
    ui::popup_button(
        v,
        hits,
        [8.0, 53.0, 63.0, 11.0],
        "+ Blank module",
        Action::ScriptNew,
    );
    ui::popup_button(
        v,
        hits,
        [75.0, 53.0, 44.0, 11.0],
        "Check all",
        Action::ScriptCheck,
    );
    ui::text(
        v,
        "Select a prop, door, trigger, fixture or sound event, open a module, then Link handler.",
        8.0,
        69.0,
        ui::INK,
        126,
    );
    ui::popup_button(
        v,
        hits,
        [123.0, 53.0, 77.0, 11.0],
        "Event templates >",
        Action::Template(crate::editor::tools::templates::Command::Open),
    );
    ui::popup_button(
        v,
        hits,
        [204.0, 53.0, 55.0, 11.0],
        "Scope >",
        Action::ScriptScope(crate::editor::tools::scripting::Command::Open),
    );
    let paths = doc.script_paths();
    let page = pagination(v, hits, requested, paths.len().div_ceil(MODULES));
    for (index, path) in paths
        .iter()
        .enumerate()
        .skip(page.saturating_mul(MODULES))
        .take(MODULES)
    {
        ui::popup_button(
            v,
            hits,
            [
                8.0,
                f32::from(u16::try_from(index % MODULES).unwrap_or(0)).mul_add(13.0, 80.0),
                460.0,
                11.0,
            ],
            &doc.script_label(path),
            Action::ScriptOpen(index),
        );
    }
}
