use super::{App, Command as C, Draft, OPTIONS, Page, Panel, ROWS, Value, id};
use crate::editor::{
    operation_feedback::draw_field_error,
    ui::{self, ACCENT, Action, Hit, INK, MUTED, Paint},
};

struct Sheet<'a, 'v> {
    paint: &'a mut Paint<'v>,
    hits: &'a mut Vec<Hit>,
}

fn height(row: usize, step: f32, start: f32) -> f32 {
    f32::from(u16::try_from(row).unwrap_or_default()).mul_add(step, start)
}

impl Sheet<'_, '_> {
    fn button(&mut self, bounds: [f32; 4], label: &str, command: C, enabled: bool) {
        ui::button(
            self.paint,
            self.hits,
            bounds,
            label,
            Action::Spawn(command),
            enabled,
        );
    }
    fn entries(&mut self, draft: &Draft) {
        for (i, page) in Page::ALL.into_iter().enumerate() {
            let x = height(i, 112.0, 15.0);
            self.button(
                [x, 25.0, 109.0, 14.0],
                &format!("{}s   {}", page.name(), draft.list(page).len()),
                C::Page(page),
                true,
            );
            if page == draft.page {
                ui::rect(self.paint, [x, 38.0, 109.0, 1.2], ACCENT);
            }
        }
        let items = draft.items();
        for (index, item) in items.iter().enumerate().skip(draft.first).take(ROWS) {
            let y = height(index.saturating_sub(draft.first), 15.0, 47.0);
            self.button([15.0, y, 134.0, 13.0], id(item), C::Entry(index), true);
            if draft.selected == index {
                ui::rect(self.paint, [15.0, y, 2.0, 13.0], ACCENT);
            }
        }
        if items.is_empty() {
            ui::text(self.paint, "No entries yet.", 18.0, 49.0, MUTED, 30);
        }
        self.button(
            [15.0, 184.0, 65.0, 12.0],
            "Previous",
            C::Prev,
            draft.first > 0,
        );
        self.button(
            [84.0, 184.0, 65.0, 12.0],
            "Next",
            C::Next,
            draft.first.saturating_add(ROWS) < items.len(),
        );
        let single = draft.page == Page::Encounter;
        self.button(
            [15.0, 200.0, 42.0, 13.0],
            "Add",
            C::Add,
            !single || items.is_empty(),
        );
        self.button(
            [60.0, 200.0, 41.0, 13.0],
            "Copy",
            C::Duplicate,
            !single && draft.current().is_some(),
        );
        self.button(
            [104.0, 200.0, 45.0, 13.0],
            "Remove",
            C::Remove,
            draft.current().is_some(),
        );
    }
    fn fields(&mut self, draft: &Draft) {
        let Some(record) = draft.current() else {
            let guidance = match draft.page {
                Page::Template => "Add a template, then choose its installed model.",
                Page::Point => "Add a point at the camera target and select its template.",
                Page::Group => "Add a group, then assign points to it.",
                Page::Encounter => "Add a control and an ordinary companion point.",
            };
            ui::text_px(self.paint, guidance, 162.0, 49.0, INK, 296.0);
            return;
        };
        for (index, field) in draft.fields().into_iter().enumerate() {
            let y = height(index, 14.2, 46.0);
            ui::text_px(self.paint, field.label, 161.0, y + 3.0, MUTED, 94.0);
            let optional = field.default.is_some();
            self.button(
                [258.0, y, if optional { 158.0 } else { 204.0 }, 12.5],
                &field.display(record),
                C::Field(index),
                true,
            );
            if optional {
                self.button(
                    [419.0, y, 43.0, 12.5],
                    "Reset",
                    C::Reset(index),
                    field.value(record).is_some(),
                );
            }
        }
        if draft.page == Page::Template {
            let components = record
                .get("components")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|component| component.get("component")?.as_str())
                .collect::<Vec<_>>();
            ui::text_px(self.paint, "BORN WITH", 162.0, 143.0, ACCENT, 300.0);
            for (row, chunk) in components.chunks(4).take(5).enumerate() {
                ui::text_px(
                    self.paint,
                    &chunk.join("  /  "),
                    162.0,
                    height(row, 10.0, 156.0),
                    INK,
                    300.0,
                );
            }
        } else if draft.page == Page::Encounter {
            for (row, text) in [
                "Enable health. Disable map saving. Use 1-20 zone spawns.",
                "The control needs false states start, clear and companion.",
                "Use visible mannequin templates with AI and no expiry.",
                "A companion needs positive health and an ordinary point.",
                "Leave exclusive groups off for encounter points.",
            ]
            .into_iter()
            .enumerate()
            {
                ui::text_px(
                    self.paint,
                    text,
                    162.0,
                    height(row, 13.0, 102.0),
                    INK,
                    300.0,
                );
            }
        }
    }
    fn detail(&mut self, draft: &Draft) {
        match &draft.panel {
            Panel::Inspect => {
                self.entries(draft);
                self.fields(draft);
                ui::popup_button(
                    self.paint,
                    self.hits,
                    [290.0, 244.0, 78.0, 15.0],
                    "Cancel",
                    Action::ClosePopup,
                );
                self.button([372.0, 244.0, 90.0, 15.0], "Apply all", C::Apply, true);
            }
            Panel::Edit {
                field,
                value,
                replace,
            } => {
                ui::text_px(self.paint, field.label, 18.0, 56.0, ACCENT, 430.0);
                ui::rect(self.paint, [18.0, 70.0, 444.0, 22.0], ui::SURFACE);
                ui::text_px(
                    self.paint,
                    &format!("> {value}"),
                    25.0,
                    77.0,
                    if *replace { ACCENT } else { INK },
                    430.0,
                );
                ui::text_px(
                    self.paint,
                    "Return accepts the value. Esc restores the previous value.",
                    18.0,
                    103.0,
                    MUTED,
                    420.0,
                );
                self.button([290.0, 244.0, 78.0, 15.0], "Back", C::Back, true);
                self.button([372.0, 244.0, 90.0, 15.0], "Accept", C::Accept, true);
            }
            Panel::Choices {
                field,
                items,
                query,
                first,
            } => {
                ui::text_px(
                    self.paint,
                    &format!("{}    /    Type to filter    > {query}", field.label),
                    18.0,
                    35.0,
                    INK,
                    442.0,
                );
                let filtered = Draft::filtered(items, query);
                let count = Draft::filtered(items, query).count();
                for (index, (position, choice)) in filtered.skip(*first).take(OPTIONS).enumerate() {
                    let x = if index < OPTIONS / 2 { 16.0 } else { 242.0 };
                    let y = height(index % (OPTIONS / 2), 19.0, 55.0);
                    self.button([x, y, 221.0, 16.0], &choice.key, C::Choose(position), true);
                }
                if count == 0 {
                    ui::text(
                        self.paint,
                        "No matches. Clear the filter with Cmd/Ctrl A.",
                        17.0,
                        60.0,
                        MUTED,
                        80,
                    );
                }
                self.button([18.0, 244.0, 78.0, 15.0], "Previous", C::Prev, *first > 0);
                self.button(
                    [99.0, 244.0, 78.0, 15.0],
                    "Next",
                    C::Next,
                    first.saturating_add(OPTIONS) < count,
                );
                self.button([372.0, 244.0, 90.0, 15.0], "Back", C::Back, true);
            }
        }
    }
}

pub(in crate::editor) fn draw(
    app: &App,
    draft: &Draft,
    paint: &mut Paint<'_>,
    hits: &mut Vec<Hit>,
) {
    ui::dim_window(app, paint, 0.62);
    ui::rect(paint, [8.0, 5.0, 464.0, 262.0], ui::PANEL);
    ui::text(paint, "SPAWNS AND ENCOUNTERS", 16.0, 12.0, ACCENT, 42);
    ui::text_px(
        paint,
        "Gameplay actors   /   Player Start is separate",
        213.0,
        12.0,
        MUTED,
        246.0,
    );
    let mut sheet = Sheet { paint, hits };
    sheet.detail(draft);
    if let Some(error) = &draft.error {
        draw_field_error(sheet.paint, error, [16.0, 217.0], 104, 3);
    } else if matches!(draft.panel, Panel::Inspect) {
        ui::text_px(
            sheet.paint,
            "Changes stay in this draft until Apply all. Events and actions edits the selected actor's bindings.",
            16.0,
            225.0,
            MUTED,
            446.0,
        );
    }
}
