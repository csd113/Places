//! Window frosting uses the glazing form preview and the ordinary document history.
use sdl3::event::{Event, WindowEvent};
use sdl3::keyboard::{Keycode, Mod};
use sdl3::mouse::MouseButton;
use sdl3::video::Window;

use super::{Action, App, Command, Draft, Hit, Paint, Popup, Tool, Value, generators, ui};
use crate::editor::document::Document;
use crate::engine::level::{GlassFrosting, is_ribbed_window_glass};

const SLIDER: Action = Action::Author(Command::Frosting);
pub(super) const PATH: &str = "/glass_frosting";

#[derive(Clone, Copy)]
pub(super) struct Drag {
    before: Option<GlassFrosting>,
    preview: bool,
    canceled: bool,
}

pub(super) fn source_value(value: GlassFrosting) -> Value {
    Value::from(value.percent())
}

pub(super) fn initial(
    doc: &Document,
    tool: Tool,
    owner: Option<usize>,
    index: usize,
) -> Option<GlassFrosting> {
    owner
        .filter(|_| tool == Tool::Glazing)
        .and_then(|wall| doc.level().walls.get(wall))
        .and_then(|wall| wall.openings.get(index))
        .and_then(|opening| opening.glass_frosting)
}

fn glass_material(draft: &Draft) -> Option<&str> {
    (draft.tool == Tool::Glazing)
        .then(|| {
            draft
                .fields
                .iter()
                .find(|(field, _)| field.path == "/glass")
        })?
        .map(|(_, value)| value.trim())
}

fn percent(draft: &Draft) -> u8 {
    draft.frosting.map_or_else(
        || {
            // The preset's light frost is displayed as a starting point for
            // arrow-key changes. Its actual filter stays in the legacy path.
            if glass_material(draft).is_some_and(is_ribbed_window_glass) {
                4
            } else {
                0
            }
        },
        GlassFrosting::percent,
    )
}

pub(super) fn draw(app: &App, draft: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let Some(glass) = glass_material(draft).and_then(|id| app.catalog.material(id)) else {
        return;
    };
    if glass.alpha_mode.as_deref() != Some("blend") {
        return;
    }
    ui::text(v, "Frosting", 255.0, 200.0, ui::INK, 10);
    let fraction = f32::from(percent(draft)) / f32::from(GlassFrosting::MAX);
    ui::popup_slider(v, hits, [302.0, 196.0, 78.0, 14.0], fraction, SLIDER);
    let label = draft
        .frosting
        .map_or_else(|| "Auto".into(), |value| format!("{}%", value.percent()));
    ui::text(v, &label, 385.0, 200.0, ui::INK, 5);
    if draft.frosting.is_some() {
        ui::popup_button(
            v,
            hits,
            [414.0, 196.0, 41.0, 14.0],
            "Preset",
            Action::Author(Command::ResetFrosting),
        );
    }
}

fn saved_window<'a>(doc: &'a Document, draft: &Draft) -> Option<&'a Value> {
    let record = generators::collection(doc.raw(), draft.tool, draft.owner)?.get(draft.index)?;
    (generators::glazable(record)
        && record.get("glass").and_then(Value::as_str).map(str::trim) == glass_material(draft))
    .then_some(record)
}

fn pointer_value(hit: &Hit, window: &Window, x: f32, y: f32) -> Option<GlassFrosting> {
    let [ui_x, _] = crate::editor::input::ui_point(window, [x, y])?;
    let fraction = hit.horizontal_fraction(ui_x);
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The fraction is clamped to [0, 1] before quantization to whole percent."
    )]
    let percent = (fraction * f32::from(GlassFrosting::MAX)).round() as u8;
    GlassFrosting::try_from(percent).ok()
}

impl App {
    pub(in crate::editor) fn owns_frosting_release(&self, event: &Event) -> bool {
        matches!(&self.popup, Some(Popup::AuthoringForm(draft)) if draft.frost_drag.is_some())
            && matches!(
                event,
                Event::MouseButtonUp {
                    mouse_btn: MouseButton::Left,
                    x: _,
                    y: _,
                    timestamp: _,
                    window_id: _,
                    which: _,
                    clicks: _,
                }
            )
    }

    fn preview_frosting(&mut self, value: Option<GlassFrosting>) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return Ok(());
        };
        if draft.frosting != value {
            draft.frosting = value;
            draft.active = None;
            self.checked_authoring_form(false)?;
        }
        Ok(())
    }

    fn commit_frosting(&mut self) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return Ok(());
        };
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        let Some(saved) = saved_window(doc, draft) else {
            // New panes and material changes are still part of the glazing draft.
            return Ok(());
        };
        let value = draft.frosting.map(source_value);
        if saved.get("glass_frosting") == value.as_ref() {
            return Ok(());
        }
        let mut raw = draft.expected.clone();
        let pane = generators::collection_mut(&mut raw, draft.tool, draft.owner)?
            .get_mut(draft.index)
            .ok_or("Window no longer exists")?;
        super::set_path(pane, PATH, value)?;
        self.check_focused_edit(&raw)?;
        let Some(Popup::AuthoringForm(current_form)) = &mut self.popup else {
            return Ok(());
        };
        let document = self.document.as_mut().ok_or("Open a project first")?;
        document.apply_authoring_edit(&current_form.expected, raw)?;
        current_form.expected = document.raw().clone();
        let refresh_draft = current_form.preview;
        self.changed();
        // Keep pending edits visible after the history transaction rebuilds
        // the saved scene. The frosting commit only writes the slider value.
        if refresh_draft && let Err(error) = self.checked_authoring_form(false) {
            self.report(Err(error));
            return Ok(());
        }
        self.status = "Window frosting updated. Undo restores the previous value.".into();
        Ok(())
    }

    fn restore_frosting(&mut self, drag: Drag) {
        if let Some(Popup::AuthoringForm(draft)) = &mut self.popup {
            draft.frosting = drag.before;
            draft.preview = drag.preview;
        }
        if drag.preview {
            let result = self.checked_authoring_form(false);
            self.report(result);
        } else if let Some(doc) = &self.document {
            self.viewport.rebuild(doc.level());
        }
    }

    pub(super) fn change_frosting(&mut self, value: Option<GlassFrosting>) -> Result<(), String> {
        let Some(Popup::AuthoringForm(draft)) = &self.popup else {
            return Ok(());
        };
        let previous = Drag {
            before: draft.frosting,
            preview: draft.preview,
            canceled: false,
        };
        if previous.before == value {
            return Ok(());
        }
        let result = self
            .preview_frosting(value)
            .and_then(|()| self.commit_frosting());
        if result.is_err() {
            self.restore_frosting(previous);
        }
        result
    }

    fn finish_frosting(&mut self, drag: Drag, value: Option<GlassFrosting>) {
        let result = self.preview_frosting(value).and_then(|()| {
            if value == drag.before {
                Ok(())
            } else {
                self.commit_frosting()
            }
        });
        if result.is_err() {
            self.restore_frosting(drag);
        }
        self.report(result);
    }

    #[expect(
        clippy::rest_pattern_accessible_field,
        clippy::wildcard_enum_match_arm,
        reason = "Only the slider's pointer and focused keyboard events are consumed."
    )]
    pub(in crate::editor) fn frosting_event(
        &mut self,
        event: &Event,
        window: &Window,
        hits: &[Hit],
    ) -> bool {
        let Some(Popup::AuthoringForm(draft)) = &mut self.popup else {
            return false;
        };
        let slider = hits.iter().find(|hit| hit.action == SLIDER);
        let focused = self.ui_focus.is_some_and(|id| id.action == SLIDER);
        let dragging = draft.frost_drag.is_some_and(|drag| !drag.canceled);
        match event {
            Event::MouseButtonDown {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } if let Some(hit) = slider
                && crate::editor::input::ui_point(window, [*x, *y])
                    .is_some_and(|p| hit.contains(p)) =>
            {
                self.ui_focus = Some(hit.id);
                draft.frost_drag = Some(Drag {
                    before: draft.frosting,
                    preview: draft.preview,
                    canceled: false,
                });
                let result = self.preview_frosting(pointer_value(hit, window, *x, *y));
                self.report(result);
            }
            Event::MouseButtonDown {
                mouse_btn: MouseButton::Left,
                ..
            } if !dragging => {
                // Some platforms drop the old release after focus loss.
                // A fresh click on another control starts a new gesture.
                draft.frost_drag = None;
                return false;
            }
            Event::MouseMotion { x, y, .. } if dragging => {
                if let Some(value) = slider.and_then(|hit| pointer_value(hit, window, *x, *y)) {
                    let result = self.preview_frosting(Some(value));
                    self.report(result);
                }
            }
            Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } if let Some(drag) = draft.frost_drag.take() => {
                if !drag.canceled {
                    let value = slider
                        .and_then(|hit| pointer_value(hit, window, *x, *y))
                        .or(draft.frosting);
                    self.finish_frosting(drag, value);
                }
            }
            Event::Window {
                win_event: WindowEvent::FocusLost,
                ..
            }
            | Event::KeyDown {
                keycode: Some(Keycode::Escape),
                ..
            } if let Some(drag) = draft.frost_drag.filter(|drag| !drag.canceled) => {
                draft.frost_drag = Some(Drag {
                    canceled: true,
                    ..drag
                });
                self.restore_frosting(drag);
            }
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                ..
            } if focused
                && !dragging
                && !keymod
                    .intersects(Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD) =>
            {
                let current = percent(draft);
                let value = match *key {
                    Keycode::Left | Keycode::Down => current.saturating_sub(1),
                    Keycode::Right | Keycode::Up => {
                        current.saturating_add(1).min(GlassFrosting::MAX)
                    }
                    Keycode::Home => 0,
                    Keycode::End => GlassFrosting::MAX,
                    _ => return false,
                };
                let result = self.change_frosting(GlassFrosting::try_from(value).ok());
                self.report(result);
            }
            _ => return false,
        }
        true
    }
}
