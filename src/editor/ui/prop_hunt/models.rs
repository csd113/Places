//! Thumbnail coordinates are shared with the asynchronous catalog image pass.
use super::{App, C, Field, Panel, Sheet, draw_field_error, ui, wrapped};
use crate::editor::tools::prop_hunt::Filter;

fn top(index: usize) -> f32 {
    f32::from(u16::try_from(index).unwrap_or_default()).mul_add(29.0, 84.0)
}

pub(in crate::editor) fn image_rect(index: usize) -> [f32; 4] {
    [18.0, top(index), 26.0, 26.0]
}

impl Sheet<'_, '_> {
    fn filters(&mut self, panel: &Panel) {
        let models = &panel.models;
        let editing = panel.wants_text();
        let query = &models.query;
        let search = if editing {
            let tail = query
                .chars()
                .skip(query.chars().count().saturating_sub(32))
                .collect::<String>();
            format!("{tail}|")
        } else if query.is_empty() {
            "Search names or IDs".to_owned()
        } else {
            format!("Find  {query}")
        };
        self.button(
            [18.0, 44.0, 146.0, 15.0],
            &search,
            C::Edit(Field::Search),
            true,
        );
        if editing {
            self.button([168.0, 44.0, 56.0, 15.0], "Find", C::Confirm, true);
            self.button([228.0, 44.0, 58.0, 15.0], "Cancel", C::CancelInput, true);
            ui::text(
                self.v,
                "Search updates as you type.",
                297.0,
                48.0,
                ui::MUTED,
                41,
            );
        } else {
            self.button(
                [168.0, 44.0, 38.0, 15.0],
                "Clear",
                C::ClearSearch,
                !query.is_empty(),
            );
            for (x, label, filter) in [
                (219.0, "Eligible", Filter::Eligible),
                (279.0, "All", Filter::All),
                (339.0, "Allowed", Filter::Allowed),
            ] {
                self.button([x, 44.0, 56.0, 15.0], label, C::Filter(filter), true);
                if models.filter == filter {
                    ui::rect(self.v, [x, 59.0, 56.0, 1.2], ui::ACCENT);
                }
            }
            self.button([406.0, 44.0, 56.0, 15.0], "Refresh", C::Refresh, true);
        }
        let placed = models.rows.iter().filter(|row| row.placed != 0).count();
        let allowed = models.rows.iter().filter(|row| row.allowed).count();
        let label = format!(
            "{} of {placed} placed models eligible   /   {allowed} allowed   /   {} results",
            models.eligible,
            models.visible.len()
        );
        ui::text(self.v, &label, 18.0, 69.0, ui::INK, 108);
    }

    pub(super) fn models(&mut self, app: &App, panel: &Panel) {
        self.filters(panel);
        let models = &panel.models;
        if models.visible.is_empty() {
            let message = if !models.query.is_empty() {
                "No matches in this filter. Clear the search or switch to All."
            } else if models.filter == Filter::Allowed {
                "No allowed models yet. Choose Eligible and allow at least one disguise."
            } else if !app.viewport.document_scene_ready() {
                "Wait for the scene to load, then choose Refresh to measure the placed models."
            } else {
                "Place a rigid, stationary object first. Choose All to see why a placement was rejected."
            };
            wrapped(self.v, message, [18.0, 105.0], ui::MUTED, 106, 3);
        }
        for (row_index, (index, row)) in models.shown().enumerate() {
            let y = top(row_index);
            ui::rect(self.v, image_rect(row_index), ui::SURFACE);
            let color = if row.allowed { ui::ACCENT } else { ui::INK };
            let label = format!("{}/{}   {}", row.usable, row.placed, row.name);
            ui::text_px(self.v, &label, 50.0, y + 1.0, color, 263.0);
            ui::text_px(self.v, &row.id, 50.0, y + 9.5, ui::MUTED, 263.0);
            if let Some(problem) = row.reason() {
                ui::text_px(self.v, problem, 50.0, y + 18.0, ui::ERROR, 263.0);
            } else {
                ui::text_px(
                    self.v,
                    app.browser.feedback(&row.id),
                    50.0,
                    y + 18.0,
                    ui::MUTED,
                    263.0,
                );
            }
            self.button(
                [319.0, y + 5.0, 59.0, 16.0],
                "Details",
                C::Inspect(index),
                true,
            );
            self.button(
                [382.0, y + 5.0, 80.0, 16.0],
                if row.allowed {
                    "Remove"
                } else if row.usable > 0 {
                    "Allow"
                } else {
                    "Unavailable"
                },
                C::ToggleModel(index),
                row.allowed || row.usable > 0,
            );
        }
        if let Some(error) = &panel.error {
            draw_field_error(self.v, error, [18.0, 201.0], 106, 4);
        } else if let Some(detail) = models.detail() {
            wrapped(self.v, &detail, [18.0, 201.0], ui::INK, 108, 4);
        } else {
            wrapped(
                self.v,
                "Counts show usable / placed instances. Only eligible placements can be copied in play. Details explains rejected instances.",
                [18.0, 204.0],
                ui::MUTED,
                108,
                3,
            );
        }
        let pages = models.pages().max(1);
        self.button(
            [18.0, 239.0, 75.0, 15.0],
            "Previous",
            C::Page(false),
            models.page > 0,
        );
        ui::text(
            self.v,
            &format!("Page {} / {pages}", models.page.saturating_add(1)),
            199.0,
            243.0,
            ui::MUTED,
            28,
        );
        self.button(
            [387.0, 239.0, 75.0, 15.0],
            "Next",
            C::Page(true),
            models.page.saturating_add(1) < pages,
        );
    }
}
