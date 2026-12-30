//! Display order and selection come directly from the project's manifest.
//! Filtering never changes the document or the meaning of a row index.

use super::{Action, App, Event, Hit, Keycode, Paint, Popup, ui};
use crate::editor::Document;

const PAGE: usize = 7;

#[derive(Default)]
pub(in crate::editor) struct Picker {
    pub query: String,
    matches: Vec<usize>,
    start: usize,
}

impl Picker {
    pub(super) fn new(doc: &Document) -> Self {
        let mut picker = Self::default();
        picker.filter(doc);
        if let Some(row) = doc.level_ids().position(|id| id == doc.level_id()) {
            picker.start = (row / PAGE).saturating_mul(PAGE);
        }
        picker
    }

    fn filter(&mut self, doc: &Document) {
        self.start = 0;
        self.matches.clear();
        let words = self.query.to_lowercase();
        for (index, member) in doc.manifest().levels.iter().enumerate() {
            if !words.is_empty() {
                let title = member.display_name.to_lowercase();
                let id = member.id.to_lowercase();
                if !words
                    .split_whitespace()
                    .all(|word| title.contains(word) || id.contains(word))
                {
                    continue;
                }
            }
            self.matches.push(index);
        }
    }

    pub(super) const fn page(&mut self, forward: bool) {
        if !forward {
            self.start = self.start.saturating_sub(PAGE);
        } else if self.start.saturating_add(PAGE) < self.matches.len() {
            self.start = self.start.saturating_add(PAGE);
        }
    }

    pub(super) fn draw(&self, app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
        let Some(doc) = &app.document else {
            return;
        };
        let manifest = doc.manifest();
        ui::text(
            v,
            "SWITCH LEVEL  /  Pending edits stay in this project",
            30.0,
            36.0,
            ui::INK,
            102,
        );
        let search = if self.query.is_empty() {
            "Find by title or level ID".into()
        } else {
            format!("Find  {}", self.query)
        };
        ui::popup_button(
            v,
            hits,
            [30.0, 49.0, 420.0, 15.0],
            &search,
            Action::ProjectFilter,
        );
        for (slot, &index) in self.matches.iter().skip(self.start).take(PAGE).enumerate() {
            let Some(member) = manifest.levels.get(index) else {
                continue;
            };
            let current = member.id == doc.level_id();
            let entry = member.id == manifest.entry_level;
            let title = if member.display_name.is_empty() {
                "(uses ID)"
            } else {
                &member.display_name
            };
            let text = format!(
                "{}{}{}{}  /  {}",
                if current { "Open  " } else { "" },
                if entry { "Entry  " } else { "" },
                if doc.level_has_edits(&member.id) {
                    "* "
                } else {
                    ""
                },
                title,
                member.id
            );
            let y = f32::from(u16::try_from(slot).unwrap_or(0)).mul_add(18.0, 70.0);
            ui::button(
                v,
                hits,
                [30.0, y, 420.0, 15.5],
                &text,
                Action::ProjectSelect(index),
                !current,
            );
        }
        if self.matches.is_empty() {
            ui::text(
                v,
                "No matching level. Clear the search to see all levels.",
                30.0,
                84.0,
                ui::MUTED,
                102,
            );
        }
        self.draw_pages(v, hits);
    }

    fn draw_pages(&self, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
        let count = self.matches.len();
        let end = self.start.saturating_add(PAGE).min(count);
        ui::text(
            v,
            &format!(
                "{}-{} of {count}   * unsaved",
                self.start.saturating_add(1).min(count),
                end
            ),
            30.0,
            207.0,
            ui::MUTED,
            46,
        );
        ui::button(
            v,
            hits,
            [220.0, 202.0, 70.0, 15.0],
            "Previous",
            Action::ProjectPage(false),
            self.start > 0,
        );
        ui::button(
            v,
            hits,
            [296.0, 202.0, 70.0, 15.0],
            "Next",
            Action::ProjectPage(true),
            end < count,
        );
        ui::popup_button(
            v,
            hits,
            [372.0, 202.0, 78.0, 15.0],
            "Project",
            Action::Project,
        );
    }
}

impl App {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only member search text, scrolling and search navigation belong to this panel."
    )]
    pub(in crate::editor) fn project_picker_event(&mut self, event: &Event) -> bool {
        let focused = self.focused_action() == Some(Action::ProjectFilter);
        let (Some(Popup::ProjectMembers(picker)), Some(doc)) = (&mut self.popup, &self.document)
        else {
            return false;
        };
        match event {
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: _,
                keymod: _,
                timestamp: _,
                window_id: _,
                scancode: _,
                which: _,
                raw: _,
            } => {
                self.popup = Some(Popup::Project);
                return true;
            }
            Event::MouseWheel {
                y,
                timestamp: _,
                window_id: _,
                which: _,
                x: _,
                direction,
                mouse_x: _,
                mouse_y: _,
                integer_x: _,
                integer_y: _,
            } => {
                if *y != 0.0 {
                    picker.page(
                        (*y < 0.0) != (*direction == sdl3::mouse::MouseWheelDirection::Flipped),
                    );
                }
                return true;
            }
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } if focused => {
                if u64::try_from(picker.query.len().saturating_add(text.len()))
                    .is_ok_and(|size| size <= crate::engine::project::MAX_MANIFEST_BYTES)
                {
                    picker.query.push_str(text);
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                repeat: _,
                timestamp: _,
                window_id: _,
                scancode: _,
                which: _,
                raw: _,
            } if focused && crate::editor::input::command(*keymod) => picker.query.clear(),
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                repeat: _,
                keymod: _,
                timestamp: _,
                window_id: _,
                scancode: _,
                which: _,
                raw: _,
            } if focused => {
                let _removed = picker.query.pop();
            }
            Event::KeyDown {
                keycode: Some(Keycode::Return | Keycode::KpEnter),
                repeat: false,
                keymod: _,
                timestamp: _,
                window_id: _,
                scancode: _,
                which: _,
                raw: _,
            } if focused => {
                if let [index] = picker.matches.as_slice()
                    && let Some(member) = doc.manifest().levels.get(*index)
                    && member.id != doc.level_id()
                {
                    self.ui_focus = Some(ui::ControlId::popup(Action::ProjectSelect(*index)));
                }
                return true;
            }
            _ => return false,
        }
        picker.filter(doc);
        true
    }
}
