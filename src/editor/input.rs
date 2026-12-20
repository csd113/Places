//! Input routing keeps modal edits, panels and viewport navigation separate.

use crate::engine::render::DrawableSize;
use sdl3::event::{Event, WindowEvent};
use sdl3::keyboard::{Keycode, Mod};
use sdl3::mouse::MouseButton;
use sdl3::video::Window;

use super::App;
use super::actions::{Pending, Popup};
use super::ui::{Action, Hit};

impl App {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "SDL delivers unrelated window, device and key events; this modal consumes only numeric-entry events."
    )]
    fn numeric_event(&mut self, event: &Event) -> bool {
        if let Some(Popup::Number {
            field,
            value,
            touched,
            error,
        }) = &mut self.popup
        {
            let mut apply = None;
            match event {
                Event::TextInput {
                    text,
                    timestamp: _,
                    window_id: _,
                } => {
                    if !text.is_empty() && value.len().saturating_add(text.len()) <= 64 {
                        value.push_str(text);
                        *touched = true;
                        *error = None;
                    }
                }
                Event::KeyDown {
                    keycode: Some(Keycode::Backspace),
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    keymod: _,
                    repeat: _,
                    which: _,
                    raw: _,
                } => {
                    *touched |= value.pop().is_some();
                    *error = None;
                }
                Event::KeyDown {
                    keycode: Some(Keycode::Return),
                    repeat: false,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    keymod: _,
                    which: _,
                    raw: _,
                } => apply = Some((*field, value.parse::<f32>(), *touched)),
                Event::KeyDown {
                    keycode: Some(Keycode::Escape),
                    repeat: false,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    keymod: _,
                    which: _,
                    raw: _,
                } => {
                    self.popup = if *field >= 100 && !self.dock.numeric {
                        Some(Popup::Gameplay { page: 0 })
                    } else if (7..=10).contains(field) {
                        Some(Popup::Shape)
                    } else {
                        None
                    }
                }
                Event::KeyDown {
                    keycode: Some(Keycode::A),
                    keymod,
                    timestamp: _,
                    window_id: _,
                    scancode: _,
                    repeat: _,
                    which: _,
                    raw: _,
                } if command(*keymod) => {
                    *touched |= !value.is_empty();
                    value.clear();
                    *error = None;
                }
                _ => {}
            }
            if let Some((edited_field, parsed, was_touched)) = apply {
                self.apply_number(edited_field, parsed, was_touched);
            }
            return true;
        }

        false
    }

    fn apply_number(
        &mut self,
        field: usize,
        parsed: Result<f32, std::num::ParseFloatError>,
        touched: bool,
    ) {
        let applied = parsed
            .map_err(|_error| "Enter a finite number such as 2.5.".to_string())
            .and_then(|number| {
                // Closing an untouched value field leaves the authored value intact.
                // Tool arguments such as the wall split midpoint still execute on Enter.
                if !touched
                    && number.is_finite()
                    && matches!(field, 0..=12 | super::actions::CHIMNEY_HEIGHT_FIELD | 100..)
                {
                    Ok(())
                } else {
                    self.apply_field(field, number)
                }
            });
        match applied {
            Ok(()) => {
                self.popup = if field >= 100 && !self.dock.numeric {
                    Some(Popup::Gameplay { page: 0 })
                } else if (7..=10).contains(&field) {
                    Some(Popup::Shape)
                } else {
                    None
                };
            }
            Err(message) => {
                if let Some(Popup::Number {
                    field: _,
                    value: _,
                    touched: _,
                    error,
                }) = &mut self.popup
                {
                    crate::engine::logging::warn(&message);
                    *error = Some(message);
                } else {
                    self.report(Err(message));
                }
            }
        }
    }

    fn modal_event(&mut self, event: &Event, window: &Window, hits: &[Hit]) -> bool {
        if self.popup.is_none()
            && self.translation.is_none()
            && self.wall_drag.is_none()
            && !(self.escalator.is_some()
                && matches!(
                    event,
                    Event::MouseMotion {
                        timestamp: _,
                        window_id: _,
                        which: _,
                        mousestate: _,
                        x: _,
                        y: _,
                        xrel: _,
                        yrel: _,
                    }
                ))
            && pointer_on_control(event, window, hits)
        {
            return false;
        }
        self.browser_event(event, window)
            || (self.popup.is_none() && self.focus_event(event, window, hits))
            || self.elevator_event(event, window)
            || (self.popup.is_none() && self.escalator_event(event, window))
            || self.reuse_event(event)
            || (self.popup.is_none() && self.construction_event(event, window))
            || self.flicker_event(event)
            || self.template_event(event)
            || self.behavior_event(event, window, hits)
            || self.cinematic_event(event, window, hits)
            || self.stair_event(event)
            || self.drag_event(event, window)
            || self.frosting_event(event, window, hits)
            || self.authoring_event(event)
            || self.project_text_event(event, window)
            || self.script_event(event, window)
            || self.component_text_event(event)
            || self.transform_event(event)
            || self.search_event(event)
            || self.numeric_event(event)
            || self.focus_event(event, window, hits)
    }

    fn focus_event(&mut self, event: &Event, window: &Window, hits: &[Hit]) -> bool {
        if let Event::KeyDown {
            keycode: Some(key),
            keymod,
            repeat: false,
            timestamp: _,
            window_id: _,
            scancode: _,
            which: _,
            raw: _,
        } = event
        {
            if *key == Keycode::Tab {
                let current = hits.iter().position(|hit| Some(hit.id) == self.ui_focus);
                let index = if keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD) {
                    current
                        .unwrap_or(0)
                        .checked_sub(1)
                        .unwrap_or_else(|| hits.len().saturating_sub(1))
                } else {
                    current
                        .map_or(0, |i| i.saturating_add(1))
                        .checked_rem(hits.len().max(1))
                        .unwrap_or(0)
                };
                self.ui_focus = hits.get(index).map(|hit| hit.id);
                self.dock.search = self.focused_action() == Some(Action::BrowserSearch);
                return true;
            }
            if *key == Keycode::Return
                && let Some(hit) = hits.iter().find(|hit| Some(hit.id) == self.ui_focus)
            {
                let result = self.activate(hit.action, window);
                self.report(result);
                return true;
            }
        }
        false
    }

    #[expect(
        clippy::rest_pattern_accessible_field,
        clippy::wildcard_enum_match_arm,
        reason = "Only pointer coordinates and Escape affect the ephemeral floor picker."
    )]
    fn play_floor_event(&mut self, event: &Event, window: &Window, hits: &[Hit]) -> bool {
        match event {
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                ..
            } => {
                self.play_floor_pick = false;
                self.status = "Play here cancelled. Saved spawn unchanged.".into();
                true
            }
            Event::MouseButtonDown {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            }
            | Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if let Some(point) = ui_point(window, [*x, *y])
                    && self.viewport.contains_ui(point)
                    && !hits.iter().any(|hit| hit.contains(point))
                {
                    if matches!(event, Event::MouseButtonUp { .. }) {
                        let result = self.play_floor_click(point);
                        self.report(result);
                    }
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn click(&mut self, window: &Window, hits: &[Hit], window_point: [f32; 2]) {
        let physical = window.size_in_pixels();
        if let Some(point) = super::layout::window_to_ui(
            DrawableSize::new(physical.0, physical.1),
            window.size(),
            window_point,
        ) {
            if let Some(hit) = hits.iter().find(|hit| hit.contains(point)) {
                self.dock.search = hit.action == Action::BrowserSearch;
                self.ui_focus = Some(hit.id);
                let result = self.activate(hit.action, window);
                self.report(result);
            } else if self.popup.is_none() && self.viewport.contains_ui(point) {
                self.dock.search = false;
                self.ui_focus = None;
                if self.navigation_click(point) {
                    return;
                }
                let picked = self.viewport.pick(point);
                if self.viewport.selected_rooms.is_some() {
                    if let Some(super::document::ObjectId::Room(index)) = picked {
                        let result = self.toggle_room(index);
                        self.report(result);
                    }
                    return;
                }
                if self.paint_circuit_pick(picked) {
                    return;
                }
                self.selected = picked;
                self.viewport.select(self.selected);
            }
        }
    }

    pub(super) fn event(&mut self, event: &Event, window: &Window, hits: &[Hit]) {
        if self.dialog_open {
            return;
        }
        if matches!(
            event,
            Event::Window {
                win_event: WindowEvent::FocusLost,
                timestamp: _,
                window_id: _
            }
        ) {
            self.dock.search = false;
            self.ui_focus = None;
        }
        if let Event::MouseButtonDown {
            mouse_btn: MouseButton::Left,
            x,
            y,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
        }
        | Event::MouseButtonUp {
            mouse_btn: MouseButton::Left,
            x,
            y,
            timestamp: _,
            window_id: _,
            which: _,
            clicks: _,
        } = event
            && ui_point(window, [*x, *y]).is_some_and(|point| {
                !hits
                    .iter()
                    .any(|hit| hit.action == Action::BrowserSearch && hit.contains(point))
            })
        {
            self.dock.search = false;
            if self.focused_action() == Some(Action::BrowserSearch) {
                self.ui_focus = None;
            }
        }
        if let Some(height) = super::ui::feedback_height(self)
            && feedback_pointer(event, window, self.viewport.layout(), hits, height)
            && !self.owns_frosting_release(event)
        {
            return;
        }
        let popup_before = self.popup.is_some();
        let catalog_before = popup_before && self.browser_page().is_some();
        let previous_focus = self.ui_focus;
        self.route_event(event, window, hits);
        let modal_now = self.popup.is_some();
        let number_popup = self.popup.as_ref().is_some_and(Popup::is_number);
        if popup_before && !number_popup {
            self.dock.numeric = false;
        }
        if !popup_before && modal_now {
            self.ui_return_focus = self.ui_focus.or(previous_focus);
            self.dock.numeric = number_popup;
            self.ui_focus = None;
            if self.dock.search && self.browser_page().is_some() {
                let (_, controls) = super::ui::build(self);
                self.ui_focus = controls
                    .iter()
                    .find(|hit| hit.action == Action::BrowserSearch)
                    .map(|hit| hit.id);
            }
        } else if popup_before && !modal_now {
            self.ui_focus = self.ui_return_focus.take();
            self.dock.search = self.focused_action() == Some(Action::BrowserSearch);
        }
        let (_, visible) = super::ui::build(self);
        if !popup_before && matches!(self.popup, Some(Popup::SceneSearch(_))) {
            self.ui_focus = visible
                .iter()
                .find(|hit| hit.action == Action::SceneSearch)
                .map(|hit| hit.id);
        }
        if modal_now && !catalog_before && self.browser_page().is_some() && self.dock.search {
            self.ui_focus = visible
                .iter()
                .find(|hit| hit.action == Action::BrowserSearch)
                .map(|hit| hit.id);
        }
        if !visible.iter().any(|hit| Some(hit.id) == self.ui_focus) {
            self.ui_focus = None;
        }
        if self.ui_focus.is_none() {
            self.ui_focus = visible
                .iter()
                .find(|hit| hit.action == Action::ProjectInput)
                .map(|hit| hit.id);
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Unrelated SDL events are routed to the viewport or ignored; the editor does not own every native event."
    )]
    fn route_event(&mut self, event: &Event, window: &Window, hits: &[Hit]) {
        if close_requested(event) {
            self.request(Pending::Close);
            return;
        }
        if self.runtime_event(event, window, hits) {
            return;
        }
        if self.play_floor_pick && self.play_floor_event(event, window, hits) {
            return;
        }
        if self.modal_event(event, window, hits) {
            return;
        }
        match event {
            Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                x,
                y,
                timestamp: _,
                window_id: _,
                which: _,
                clicks: _,
            } => {
                self.click(window, hits, [*x, *y]);
            }
            Event::MouseWheel {
                y,
                mouse_x,
                mouse_y,
                timestamp: _,
                window_id: _,
                which: _,
                x: _,
                direction: _,
                integer_x: _,
                integer_y: _,
            } if {
                let physical = window.size_in_pixels();
                super::layout::window_to_ui(
                    DrawableSize::new(physical.0, physical.1),
                    window.size(),
                    [*mouse_x, *mouse_y],
                )
                .is_some_and(|p| self.viewport.layout().scene_list(p))
            } =>
            {
                let count = self.scene_objects().len();
                self.object_scroll = if *y > 0.0 {
                    self.object_scroll.saturating_sub(1)
                } else {
                    self.object_scroll
                        .saturating_add(1)
                        .min(count.saturating_sub(3))
                };
            }
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                which: _,
                raw: _,
            } if self.popup.is_none() => {
                if *key == Keycode::Escape && self.viewport.selected_rooms.is_some() {
                    self.viewport.selected_rooms = None;
                    self.status = "Room selection cleared.".into();
                } else if let Some(action) = shortcut(*key, *keymod) {
                    let result = self.activate(action, window);
                    self.report(result);
                } else {
                    let _handled = self.viewport.handle_event(event);
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } => self.close_popup(),
            _ if self.popup.is_none()
                || matches!(
                    self.popup,
                    Some(Popup::Safety {
                        index: _,
                        preview: true
                    })
                ) =>
            {
                let _handled = self.viewport.handle_event(event);
            }
            _ => {}
        }
    }
}

pub(super) fn ui_point(window: &Window, point: [f32; 2]) -> Option<[f32; 2]> {
    let (width, height) = window.size_in_pixels();
    super::layout::window_to_ui(DrawableSize::new(width, height), window.size(), point)
}
pub(super) fn command(modifiers: Mod) -> bool {
    modifiers.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD)
}

#[expect(
    clippy::wildcard_enum_match_arm,
    reason = "Only the listed native keys are editor shortcuts; all other keys are viewport input."
)]
fn shortcut(key: Keycode, modifiers: Mod) -> Option<Action> {
    if command(modifiers) {
        match key {
            Keycode::S => Some(Action::Save),
            Keycode::O => Some(Action::Open),
            Keycode::N => Some(Action::New),
            Keycode::D => Some(Action::Duplicate),
            Keycode::Z => Some(if modifiers.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD) {
                Action::Redo
            } else {
                Action::Undo
            }),
            Keycode::Y => Some(Action::Redo),
            Keycode::B => Some(Action::Build),
            Keycode::P => Some(if modifiers.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD) {
                Action::PlayCamera
            } else {
                Action::Play
            }),
            _ => None,
        }
    } else {
        match key {
            Keycode::F12 => Some(Action::Capture),
            Keycode::Delete | Keycode::Backspace => Some(Action::Delete),
            Keycode::Left => Some(Action::Nudge(0, false)),
            Keycode::Right => Some(Action::Nudge(0, true)),
            Keycode::Up => Some(Action::Nudge(2, false)),
            Keycode::Down => Some(Action::Nudge(2, true)),
            Keycode::PageUp => Some(Action::Nudge(1, true)),
            Keycode::PageDown => Some(Action::Nudge(1, false)),
            Keycode::R => Some(Action::Nudge(6, true)),
            Keycode::Plus | Keycode::Equals | Keycode::KpPlus => Some(Action::Nudge(3, true)),
            Keycode::Minus | Keycode::KpMinus => Some(Action::Nudge(3, false)),
            _ => None,
        }
    }
}

#[expect(
    clippy::wildcard_enum_match_arm,
    clippy::rest_pattern_accessible_field,
    reason = "Only left-pointer edges can activate controls; other SDL events and metadata belong to their existing handlers."
)]
fn pointer_on_control(event: &Event, window: &Window, hits: &[Hit]) -> bool {
    let point = match event {
        Event::MouseButtonDown {
            mouse_btn: MouseButton::Left,
            x,
            y,
            ..
        }
        | Event::MouseButtonUp {
            mouse_btn: MouseButton::Left,
            x,
            y,
            ..
        } => [*x, *y],
        _ => return false,
    };
    ui_point(window, point).is_some_and(|p| hits.iter().any(|hit| hit.contains(p)))
}

const fn close_requested(event: &Event) -> bool {
    matches!(
        event,
        Event::Quit { timestamp: _ }
            | Event::Window {
                win_event: WindowEvent::CloseRequested,
                timestamp: _,
                window_id: _
            }
    )
}

#[expect(
    clippy::wildcard_enum_match_arm,
    clippy::rest_pattern_accessible_field,
    reason = "Only pointer position determines whether opaque progress chrome owns this event."
)]
fn feedback_pointer(
    event: &Event,
    window: &Window,
    layout: super::layout::Layout,
    hits: &[Hit],
    height: f32,
) -> bool {
    let window_position = match event {
        Event::MouseButtonDown { x, y, .. }
        | Event::MouseButtonUp { x, y, .. }
        | Event::MouseMotion { x, y, .. } => [*x, *y],
        Event::MouseWheel {
            mouse_x, mouse_y, ..
        } => [*mouse_x, *mouse_y],
        _ => return false,
    };
    ui_point(window, window_position).is_some_and(|point| {
        let [left, _, right, bottom] = layout.bounds;
        point[0] >= left
            && point[0] < right
            && point[1] >= height.mul_add(-layout.scale, bottom)
            && point[1] < bottom
            && !hits.iter().any(|hit| hit.contains(point))
    })
}
