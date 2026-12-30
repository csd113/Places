//! A single ordered list and detail pane for event sources and sequences.
use super::{App, CHOICES, Command as C, Draft, Panel, ROWS, Section, Value, fields};
use crate::editor::{
    operation_feedback::draw_field_error,
    ui::{self, Action, Hit, Paint},
};

struct Sheet<'a, 'v> {
    v: &'a mut Paint<'v>,
    hits: &'a mut Vec<Hit>,
}

impl Sheet<'_, '_> {
    fn control(&mut self, rect: [f32; 4], label: &str, command: C, enabled: bool) {
        ui::button(
            self.v,
            self.hits,
            rect,
            label,
            Action::Logic(command),
            enabled,
        );
    }

    fn heading(&mut self, draft: &Draft) {
        let sequence = draft.section.sequence();
        let owner = if sequence {
            "Level sequences".into()
        } else {
            draft.source().map_or_else(
                || "Add an event source to the map".to_owned(),
                |source| format!("{} / {}", source.collection.replace('_', " "), source.id),
            )
        };
        self.control(
            [18.0, 24.0, 16.0, 13.0],
            "<",
            C::Owner(false),
            !sequence && draft.owner > 0,
        );
        ui::text_px(self.v, &owner, 39.0, 27.0, ui::INK, 177.0);
        self.control(
            [219.0, 24.0, 16.0, 13.0],
            ">",
            C::Owner(true),
            !sequence && draft.owner.saturating_add(1) < draft.owners.len(),
        );
        self.control(
            [244.0, 24.0, 16.0, 13.0],
            "<",
            C::Binding(false),
            draft.parent() > 0,
        );
        let count = draft.parents().len();
        ui::text_px(
            self.v,
            &format!(
                "{} {} / {}",
                if sequence { "Sequence" } else { "Event" },
                draft.parent().saturating_add(1).min(count),
                count
            ),
            265.0,
            27.0,
            ui::INK,
            88.0,
        );
        self.control(
            [355.0, 24.0, 16.0, 13.0],
            ">",
            C::Binding(true),
            draft.parent().saturating_add(1) < count,
        );
        self.control(
            [376.0, 24.0, 86.0, 13.0],
            if sequence { "+ Sequence" } else { "+ Event" },
            C::New,
            sequence || draft.source().is_some(),
        );
        for (index, section) in [
            Section::Binding,
            Section::Conditions,
            Section::Actions,
            Section::Sequences,
            Section::Steps,
        ]
        .into_iter()
        .enumerate()
        {
            let x = offset(index, 89.5, 18.0);
            self.control(
                [x, 42.0, 86.0, 14.0],
                section.title(),
                C::Section(section),
                section.sequence() || draft.source().is_some(),
            );
            if draft.section == section {
                ui::rect(self.v, [x, 56.0, 86.0, 1.5], ui::ACCENT);
            }
        }
    }

    fn rows(&mut self, draft: &Draft) {
        let selected = draft.index();
        let rows = draft.rows();
        let count = rows.len();
        let first = selected.saturating_sub(3).min(count.saturating_sub(6));
        for (i, item) in rows.iter().enumerate().skip(first).take(6) {
            let key = match draft.section {
                Section::Binding => "on",
                Section::Conditions => "check",
                Section::Actions => "action",
                Section::Sequences => "id",
                Section::Steps => "step",
            };
            let name = fields::display(item.get(key)).replace('_', " ");
            let label = format!("{}  {name}", i.saturating_add(1));
            let y = offset(i.saturating_sub(first), 15.5, 64.0);
            self.control([18.0, y, 130.0, 14.0], &label, C::Select(i), true);
            if i == selected {
                ui::rect(self.v, [18.0, y, 2.2, 14.0], ui::ACCENT);
            }
        }
        if rows.is_empty() {
            ui::text(self.v, "Nothing here yet.", 21.0, 72.0, ui::MUTED, 29);
        }
        self.control(
            [18.0, 159.0, 63.0, 13.0],
            "Move up",
            C::Move(false),
            selected > 0,
        );
        self.control(
            [85.0, 159.0, 63.0, 13.0],
            "Down",
            C::Move(true),
            selected.saturating_add(1) < count,
        );
        self.control(
            [18.0, 175.0, 63.0, 13.0],
            "Duplicate",
            C::Duplicate,
            count > 0,
        );
        self.control([85.0, 175.0, 63.0, 13.0], "Remove", C::Delete, count > 0);
        if draft.section.child().is_some() {
            self.control(
                [18.0, 191.0, 63.0, 13.0],
                "+ Add",
                C::Add,
                !draft.parents().is_empty(),
            );
            self.control(
                [85.0, 191.0, 63.0, 13.0],
                "Change type",
                C::ChangeKind,
                count > 0,
            );
        }
    }

    fn properties(&mut self, draft: &Draft) {
        let fields = fields::for_record(draft);
        if fields.is_empty() {
            let hint = if draft.current().is_some() {
                "This step takes no further values."
            } else if draft.parents().is_empty() {
                "Add an event or sequence to begin."
            } else {
                "Choose Add to append an entry."
            };
            ui::text(self.v, hint, 163.0, 70.0, ui::MUTED, 67);
        }
        for (index, field) in fields
            .iter()
            .enumerate()
            .skip(draft.page.saturating_mul(ROWS))
            .take(ROWS)
        {
            let y = offset(index % ROWS, 17.5, 64.0);
            let value = draft.current().and_then(|row| row.pointer(&field.path));
            ui::text_px(self.v, &field.label, 161.0, y + 3.0, ui::INK, 100.0);
            let text = if value.is_none_or(Value::is_null) {
                if field.path.ends_with("/target") && field.optional {
                    "Self"
                } else if field.optional {
                    "Default"
                } else {
                    "Choose or enter"
                }
                .to_owned()
            } else {
                fields::display(value)
            };
            self.control(
                [264.0, y, if field.optional { 151.0 } else { 198.0 }, 14.0],
                if text.is_empty() { "Set value" } else { &text },
                C::Field(index),
                true,
            );
            if field.optional {
                self.control(
                    [418.0, y, 44.0, 14.0],
                    "Reset",
                    C::Clear(index),
                    value.is_some(),
                );
            }
        }
        if fields.len() > ROWS {
            self.pager(draft.page, fields.len().div_ceil(ROWS), 191.0);
        }
    }

    fn pager(&mut self, page: usize, pages: usize, y: f32) {
        self.control(
            [264.0, y, 59.0, 13.0],
            "< Previous",
            C::Page(false),
            page > 0,
        );
        ui::text(
            self.v,
            &format!("{} / {pages}", page.saturating_add(1)),
            339.0,
            y + 3.0,
            ui::MUTED,
            14,
        );
        self.control(
            [403.0, y, 59.0, 13.0],
            "Next >",
            C::Page(true),
            page.saturating_add(1) < pages,
        );
    }

    fn content(&mut self, draft: &Draft) {
        match &draft.panel {
            Panel::Inspect => {
                self.heading(draft);
                self.rows(draft);
                self.properties(draft);
                ui::popup_button(
                    self.v,
                    self.hits,
                    [270.0, 236.0, 91.0, 14.0],
                    "Discard",
                    Action::ClosePopup,
                );
                self.control([365.0, 236.0, 97.0, 14.0], "Apply changes", C::Commit, true);
            }
            Panel::Choose {
                title,
                choices,
                page,
                destination: _,
            } => {
                ui::text(
                    self.v,
                    &format!("Choose · {title}"),
                    19.0,
                    28.0,
                    ui::ACCENT,
                    87,
                );
                for (index, pick) in choices
                    .iter()
                    .enumerate()
                    .skip(page.saturating_mul(CHOICES))
                    .take(CHOICES)
                {
                    let x = offset(index % 2, 225.0, 18.0);
                    let y = offset((index % CHOICES) / 2, 19.0, 45.0);
                    self.control([x, y, 219.0, 16.0], &pick.label, C::Choose(index), true);
                }
                self.pager(*page, choices.len().div_ceil(CHOICES), 188.0);
                self.control([18.0, 188.0, 82.0, 13.0], "Back", C::Back, true);
            }
            Panel::Input {
                field,
                text,
                replace,
            } => {
                ui::text(self.v, &field.label, 24.0, 38.0, ui::ACCENT, 96);
                ui::rect(self.v, [24.0, 56.0, 430.0, 36.0], ui::SURFACE);
                let start = text.chars().count().saturating_sub(96);
                let tail = text.chars().skip(start).collect::<String>();
                ui::text_px(
                    self.v,
                    &format!("{tail}|"),
                    30.0,
                    69.0,
                    if *replace { ui::ACCENT } else { ui::INK },
                    416.0,
                );
                ui::text(self.v, field.hint(), 24.0, 101.0, ui::MUTED, 99);
                ui::text(
                    self.v,
                    "Cmd/Ctrl A replaces the value. Enter confirms.",
                    24.0,
                    113.0,
                    ui::MUTED,
                    99,
                );
                self.control([24.0, 137.0, 96.0, 15.0], "Set value", C::ApplyInput, true);
                self.control([126.0, 137.0, 73.0, 15.0], "Cancel", C::Back, true);
            }
        }
    }
}

fn offset(index: usize, step: f32, base: f32) -> f32 {
    f32::from(u16::try_from(index).unwrap_or_default()).mul_add(step, base)
}

pub(in crate::editor) fn draw(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::dim_window(app, v, 0.55);
    ui::rect(v, [10.0, 15.0, 460.0, 243.0], ui::PANEL);
    Sheet { v, hits }.content(draft);
    if let Some(error) = &draft.error {
        draw_field_error(v, error, [18.0, 208.0], 101, 3);
    } else {
        ui::text(
            v,
            if draft.source().is_some_and(super::Owner::needs_interaction) {
                "Apply also adds an enabled Interact prompt. Edit it in Object settings."
            } else {
                "Conditions must all pass. Actions run in list order. Apply creates one undo step."
            },
            18.0,
            214.0,
            ui::MUTED,
            104,
        );
    }
}
