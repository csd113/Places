//! Input routing keeps modal edits, panels and viewport navigation separate.

use crate::engine::render::DrawableSize;
use sdl3::event::{Event, WindowEvent};
use sdl3::keyboard::{Keycode, Mod};
use sdl3::mouse::MouseButton;
use sdl3::video::Window;

use super::App;
use super::actions::{Pending, Popup};
use super::ui::{Action, ControlId, Hit, Press};

impl App {
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only numeric entry owns these text keys. Tab, button activation and pointer events use normal focus routing."
    )]
    fn numeric_event(&mut self, event: &Event) -> bool {
        let button_focused = matches!(
            self.focused_action(),
            Some(Action::NumberApply | Action::NumberCancel)
        );
        let Some(Popup::Number {
            field: _,
            value,
            touched,
            error,
        }) = &mut self.popup
        else {
            return false;
        };
        match event {
            Event::TextInput { text, .. } => {
                if !text.is_empty()
                    && !text.chars().any(char::is_control)
                    && value.len().saturating_add(text.len()) <= 64
                {
                    value.push_str(text);
                    *touched = true;
                    *error = None;
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                ..
            } => {
                *touched |= value.pop().is_some();
                *error = None;
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                ..
            } if command(*keymod) => {
                *touched |= !value.is_empty();
                value.clear();
                *error = None;
            }
            Event::KeyDown {
                keycode: Some(key @ (Keycode::Escape | Keycode::Return)),
                repeat: false,
                ..
            } => {
                if *key == Keycode::Return && button_focused {
                    return false;
                }
                let action = if *key == Keycode::Escape {
                    Action::NumberCancel
                } else {
                    Action::NumberApply
                };
                if let Err(message) = self.number_action(action) {
                    self.report(Err(message));
                }
                return true;
            }
            _ => return false,
        }
        self.ui_focus = None;
        true
    }

    pub(super) fn number_action(&mut self, action: Action) -> Result<bool, String> {
        let Some(Popup::Number {
            field,
            value,
            touched,
            error: _,
        }) = &self.popup
        else {
            return Err("Reopen the numeric field before applying a value.".into());
        };
        if action == Action::NumberCancel {
            self.close_number(*field);
        } else if action == Action::NumberApply {
            self.apply_number(*field, value.parse::<f32>(), *touched);
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    fn close_number(&mut self, field: usize) {
        self.popup = if field >= 100 && !self.dock.numeric {
            Some(Popup::Gameplay { page: 0 })
        } else if (7..=10).contains(&field) {
            Some(Popup::Shape)
        } else {
            None
        };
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
            Ok(()) => self.close_number(field),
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
        // Finish captured manipulation before the dock can consume Tab, Enter
        // or a wheel event and transfer focus to a different command.
        if self.translation.is_some() {
            return self.drag_event(event, window);
        }
        if self.wall_drag.is_some() {
            return self.construction_event(event, window);
        }
        if self.viewport.drag_camera(event) {
            return true;
        }
        if self.command_search_event(event, window, hits) {
            return true;
        }
        if self.popup.is_none()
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
            || self.prop_hunt_event(event, window)
            || self.flicker_event(event)
            || self.template_event(event)
            || self.behavior_event(event, window, hits)
            || self.cinematic_event(event, window, hits)
            || self.stair_event(event)
            || self.drag_event(event, window)
            || self.frosting_event(event, window, hits)
            || self.authoring_event(event)
            || self.project_picker_event(event)
            || self.project_text_event(event, window)
            || self.script_event(event, window)
            || self.component_text_event(event)
            || self.physical_event(event)
            || self.logic_event(event)
            || self.spawn_event(event)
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
                let split = current.unwrap_or_default().min(hits.len());
                let (before, after) = hits.split_at(split);
                let next = if keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD) {
                    before
                        .iter()
                        .rev()
                        .chain(after.iter().rev())
                        .find(|hit| hit.enabled)
                } else {
                    after
                        .iter()
                        .skip(usize::from(current.is_some()))
                        .chain(before)
                        .find(|hit| hit.enabled)
                        .or_else(|| after.first().filter(|hit| hit.enabled))
                };
                self.ui_focus = next.map(|hit| hit.id);
                self.dock.search = self.focused_action() == Some(Action::BrowserSearch);
                return true;
            }
            if *key == Keycode::Return
                && let Some(hit) = hits.iter().find(|hit| Some(hit.id) == self.ui_focus)
            {
                self.activate_hit(hit, window);
                return true;
            }
        }
        false
    }

    /// A keyboard command can replace the picker or draft between the two
    /// pointer edges. Ordinary clicks already consumed their press on release.
    pub(super) fn end_unrelated_pick(&mut self, action: Action) {
        self.chrome.press = Press::Idle;
        if matches!(
            action,
            Action::Mode
                | Action::Grid
                | Action::Step
                | Action::Snap
                | Action::Focus
                | Action::Capture
                | Action::Workspace
                | Action::CommandSearch
                | Action::CommandPage(_)
                | Action::Help
                | Action::ClosePopup
                | Action::BuildDetails
                | Action::OperationDetails
                | Action::OperationPage(_)
                | Action::OperationDismiss
        ) {
            return;
        }
        self.play_floor_pick = None;
        if !matches!(
            action,
            Action::NavPick(_)
                | Action::NavAgent(_)
                | Action::NavCoverage
                | Action::NavSlice(_)
                | Action::NavAllFloors
        ) {
            self.cancel_navigation_pick();
        }
        if !matches!(action, Action::Lighting(_)) {
            self.cancel_circuit_pick();
        }
        if self.elevators.mode.is_some() && !matches!(action, Action::Elevator(_)) {
            self.cancel_elevator_tool();
        }
        if self.escalator.is_some()
            && !matches!(
                action,
                Action::Escalator(_)
                    | Action::NumberApply
                    | Action::NumberCancel
                    | Action::CancelPlacement
            )
        {
            self.cancel_placement();
        }
    }

    const fn picking_scene(&self) -> bool {
        self.play_floor_pick.is_some()
            || self.lighting.painting
            || self.lighting.preview_off
            || self.viewport.selected_rooms.is_some()
            || (self.navigation.visible && self.navigation.pick_goal.is_some())
    }

    fn cancel_scene_pick(&mut self) {
        if let Some(target) = self.play_floor_pick.take() {
            self.status = match target {
                super::play_here::FloorTarget::Start => {
                    "Player Start placement cancelled. Start unchanged."
                }
                super::play_here::FloorTarget::Test => {
                    "Play Here cancelled. Player Start unchanged."
                }
            }
            .into();
        } else if self.viewport.selected_rooms.take().is_some() {
            self.status = "Room selection cleared.".into();
        } else if self.navigation.visible && self.navigation.pick_goal.is_some() {
            self.cancel_navigation_pick();
        } else {
            self.cancel_circuit_pick();
        }
    }

    #[expect(
        clippy::rest_pattern_accessible_field,
        clippy::wildcard_enum_match_arm,
        reason = "Only exposed pointer coordinates and Escape affect a pending scene pick."
    )]
    fn scene_pick_event(&mut self, event: &Event, window: &Window, hits: &[Hit]) -> bool {
        if self.popup.is_some() || !self.picking_scene() {
            return false;
        }
        match event {
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                ..
            } if !(self.dock.search && self.focused_action() == Some(Action::BrowserSearch)) => {
                self.cancel_scene_pick();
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
                    // Reserve Down as well as Up. A selected wall or transform
                    // handle under the pointer must never turn a pick into a drag.
                    if matches!(event, Event::MouseButtonUp { .. }) {
                        if self.play_floor_pick.is_some() {
                            let result = self.play_floor_click(point);
                            self.report(result);
                        } else {
                            self.click(window, hits, [*x, *y]);
                        }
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
            if let Some(hit) = hits.iter().rev().find(|hit| hit.contains(point)) {
                self.activate_hit(hit, window);
            } else if self.popup.is_none() && self.viewport.contains_ui(point) {
                if self.navigation_click(point) {
                    return;
                }
                if !self.viewport.document_scene_ready() {
                    self.status = "Wait for the current scene before selecting an object.".into();
                    return;
                }
                self.dock.search = false;
                self.ui_focus = None;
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

    pub(super) fn activate_hit(&mut self, hit: &Hit, window: &Window) {
        if let Some(reason) = hit.reason(self) {
            self.status = reason.into();
            self.chrome.hover = Some(hit.id);
            return;
        }
        if matches!(self.popup, Some(Popup::Workspace))
            && !matches!(
                hit.action,
                Action::CommandSearch | Action::CommandPage(_) | Action::ClosePopup
            )
        {
            self.popup = None;
        }
        self.dock.search = hit.action == Action::BrowserSearch;
        self.ui_focus = Some(hit.id);
        let result = self.activate(hit.action, window);
        self.report(result);
    }

    /// Keep one snapshot across all input owners. Defer rebuilding until the
    /// next event that consumes controls, or the next presented frame.
    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Only event kinds affect edit context and invalidation. Individual handlers consume their own SDL metadata."
    )]
    pub(super) fn dispatch_event(&mut self, incoming: &Event, window: &Window) {
        // Resize and DPI changes can precede another pointer edge in this pump.
        // Sync before the hit cache is consumed, even when a dialog owns input.
        if matches!(incoming, Event::Window { .. }) {
            self.viewport.sync_window(window);
            self.invalidate_chrome();
        }
        let focus_lost;
        let event = if let Event::Window {
            win_event: WindowEvent::Minimized | WindowEvent::Hidden,
            timestamp,
            window_id,
        } = incoming
        {
            focus_lost = Event::Window {
                timestamp: *timestamp,
                window_id: *window_id,
                win_event: WindowEvent::FocusLost,
            };
            &focus_lost
        } else {
            incoming
        };
        let lost_focus = matches!(
            event,
            Event::Window {
                win_event: WindowEvent::FocusLost,
                ..
            }
        );
        if matches!(
            event,
            Event::Window {
                win_event: WindowEvent::FocusGained,
                ..
            }
        ) {
            self.browser.recheck_previews();
        }
        if lost_focus {
            self.viewport.cancel_navigation();
            self.chrome.press = Press::Idle;
            self.chrome.hover = None;
            self.dock.search = false;
            self.ui_focus = None;
            self.invalidate_chrome();
        }
        self.viewport.release_navigation(event);
        if self.dialog_open && !lost_focus && !close_requested(event) {
            return;
        }
        if matches!(
            event,
            Event::KeyDown { .. }
                | Event::KeyUp { .. }
                | Event::MouseButtonDown { .. }
                | Event::MouseButtonUp { .. }
                | Event::TextInput { .. }
        ) {
            self.remember_edit_context();
        }
        let motion = matches!(event, Event::MouseMotion { .. });
        let edge = matches!(
            event,
            Event::KeyDown { .. }
                | Event::MouseButtonDown { .. }
                | Event::MouseButtonUp { .. }
                | Event::MouseWheel { .. }
        );
        if edge {
            self.refresh_chrome();
        } else if motion {
            self.refresh_motion_layout();
        } else if !lost_focus
            && !close_requested(event)
            && !self.runtime_active()
            && !self.runtime_preparing()
            && !matches!(event, Event::TextInput { .. } | Event::KeyUp { .. })
        {
            return;
        }
        let controls = std::mem::take(&mut self.chrome.controls);
        let hover = self.chrome.hover;
        let old_focus = self.ui_focus;
        let changes = self.tool_active() || self.frosting_pressed();
        if self.pointer_admitted(event, window, &controls) {
            let previous = self.popup.as_ref().map(std::mem::discriminant);
            self.route_event(event, window, &controls);
            self.restore_focus(previous, old_focus);
        }
        self.chrome.controls = controls;
        if edge
            || self.ui_focus != old_focus
            || matches!(event, Event::TextInput { .. })
            || close_requested(event)
        {
            self.invalidate_chrome();
        } else if motion && (changes || self.chrome.hover != hover) {
            self.repaint_after_motion();
        }
    }

    const fn frosting_pressed(&self) -> bool {
        matches!(
            self.chrome.press,
            Press::Control {
                id: ControlId {
                    action: Action::Author(super::authoring::Command::Frosting),
                    region: _
                },
                target: _,
                revision: _,
                selection: _,
                enabled: _
            }
        )
    }

    const fn tool_active(&self) -> bool {
        self.placement.is_some()
            || self.elevators.mode.is_some()
            || self.escalator.is_some()
            || self.translation.is_some()
            || self.wall_drag.is_some()
    }

    /// A release can complete the gesture that pressed here, never a control
    /// newly exposed by a popup, selection change or cancelled placement.
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only pointer locations, button identity and cancellation affect pointer ownership."
    )]
    fn pointer_admitted(&mut self, event: &Event, window: &Window, hits: &[Hit]) -> bool {
        if matches!(
            event,
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                ..
            }
        ) {
            self.chrome.press = Press::Idle;
            self.viewport.cancel_navigation();
        }
        let coordinates = match event {
            Event::MouseButtonDown { x, y, .. }
            | Event::MouseButtonUp { x, y, .. }
            | Event::MouseMotion { x, y, .. } => [*x, *y],
            Event::MouseWheel {
                mouse_x, mouse_y, ..
            } => [*mouse_x, *mouse_y],
            _ => return true,
        };
        let Some(point) = ui_point(window, coordinates) else {
            self.chrome.press = Press::Idle;
            return false;
        };
        let hit = hits.iter().rev().find(|hit| hit.contains(point));
        if matches!(event, Event::MouseMotion { .. }) {
            self.chrome.hover = hit.filter(|row| !row.enabled).map(|row| row.id);
        }
        let captured = self.capture_active(event);
        if !captured
            && let Some(height) = super::ui::feedback_height(self)
            && feedback_pointer(event, window, self.viewport.layout(), hits, height)
        {
            if matches!(
                event,
                Event::MouseButtonUp {
                    mouse_btn: MouseButton::Left,
                    ..
                }
            ) {
                self.chrome.press = Press::Idle;
            }
            return false;
        }
        let over_scene = self.exposed_scene_at(point) && hit.is_none();
        match event {
            Event::MouseButtonDown {
                mouse_btn: MouseButton::Left,
                ..
            } => {
                self.viewport.cancel_navigation();
                if hit.is_none_or(|row| row.action != Action::BrowserSearch) {
                    self.dock.search = false;
                    if self.focused_action() == Some(Action::BrowserSearch) {
                        self.ui_focus = None;
                    }
                }
                self.chrome.press = self.start_press(hit, over_scene);
                !matches!(self.chrome.press, Press::Idle)
            }
            Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                ..
            } => {
                let press = std::mem::take(&mut self.chrome.press);
                captured || self.matches_press(press, hit, over_scene)
            }
            Event::MouseButtonDown { .. } if !self.runtime_active() => {
                over_scene
                    || matches!(
                        self.popup,
                        Some(Popup::Safety {
                            index: _,
                            preview: true
                        })
                    ) && self.viewport.contains_ui(point)
                        && hit.is_none()
            }
            _ => true,
        }
    }

    pub(super) fn exposed_scene_at(&self, point: [f32; 2]) -> bool {
        self.document.is_some()
            && !self.dialog_open
            && ((self.popup.is_none() && self.viewport.contains_ui(point))
                || self.picks_hunt_floor(point))
    }

    fn start_press(&mut self, hit: Option<&Hit>, over_scene: bool) -> Press {
        let revision = self.document.as_ref().map(super::Document::revision);
        if let Some(row) = hit {
            return Press::Control {
                id: row.id,
                target: row.target(self),
                revision,
                selection: self.selected,
                enabled: row.enabled,
            };
        }
        if self.popup.is_some() && !over_scene {
            return Press::Dialog;
        }
        if over_scene {
            if self.lighting.preview_off {
                self.status = "Circuit preview. Restore or press Esc before editing.".into();
                return Press::Idle;
            }
            if self.tool_active() || self.runtime_active() || self.viewport.document_scene_ready() {
                return Press::Scene(revision);
            }
            self.status = "Wait for the current scene before picking.".into();
        }
        Press::Idle
    }

    fn matches_press(&self, press: Press, hit: Option<&Hit>, over_scene: bool) -> bool {
        match press {
            Press::Idle => false,
            Press::Scene(revision) => {
                over_scene && self.document.as_ref().map(super::Document::revision) == revision
            }
            Press::Dialog => self.popup.is_some() && hit.is_none() && !over_scene,
            Press::Control {
                id,
                target,
                revision,
                selection,
                enabled,
            } => hit.is_some_and(|row| {
                row.id == id
                    && row.enabled == enabled
                    && self.selected == selection
                    && self.document.as_ref().map(super::Document::revision) == revision
                    && row.target(self) == target
            }),
        }
    }

    fn capture_active(&self, event: &Event) -> bool {
        self.translation.is_some()
            || self.wall_drag.is_some()
            || self.owns_frosting_release(event)
            || (matches!(self.popup, Some(Popup::Behavior))
                && self
                    .behavior
                    .as_ref()
                    .is_some_and(|draft| draft.drag.is_some()))
    }

    fn restore_focus(
        &mut self,
        previous: Option<std::mem::Discriminant<Popup>>,
        old: Option<ControlId>,
    ) {
        let current = self.popup.as_ref().map(std::mem::discriminant);
        if current == previous {
            return;
        }
        let number = self.popup.as_ref().is_some_and(Popup::is_number);
        self.dock.numeric = previous.is_none() && number;
        if previous.is_none() {
            self.ui_return_focus = self.ui_focus.or(old);
        }
        if current.is_none() {
            self.ui_focus = self.ui_return_focus.take();
            self.dock.search = self.focused_action() == Some(Action::BrowserSearch);
            return;
        }
        self.viewport.cancel_navigation();
        self.chrome.hover = None;
        self.ui_focus = match &self.popup {
            Some(Popup::Workspace) => {
                self.dock.commands = super::ui::Search::default();
                Some(ControlId::popup(Action::CommandSearch))
            }
            Some(Popup::SceneSearch(_)) => Some(ControlId::popup(Action::SceneSearch)),
            Some(Popup::ProjectMembers(_)) => Some(ControlId::popup(Action::ProjectFilter)),
            Some(Popup::Components { page: _ } | Popup::Gameplay { page: _ })
                if matches!(self.focused_action(), Some(Action::ComponentField(_))) =>
            {
                self.ui_focus
            }
            Some(Popup::ProjectText {
                field: _,
                value: _,
                error: _,
            }) => Some(ControlId::popup(Action::ProjectInput)),
            _ if self.dock.search && self.browser_page().is_some() => {
                Some(ControlId::popup(Action::BrowserSearch))
            }
            _ => None,
        };
    }
    fn global_key(&mut self, key: Keycode, keymod: Mod, window: &Window) -> bool {
        if key == Keycode::F12 {
            self.request_capture();
            return true;
        }
        if key == Keycode::M
            && command(keymod)
            && keymod.intersects(Mod::LSHIFTMOD | Mod::RSHIFTMOD)
            && self.document.is_some()
        {
            let result = self.activate(Action::Mode, window);
            self.report(result);
            return true;
        }
        false
    }

    fn activate_shortcut(&mut self, action: Action, hits: &[Hit], window: &Window) {
        if let Some(reason) = hits
            .iter()
            .find(|hit| hit.action == action)
            .and_then(|hit| hit.reason(self))
        {
            self.status = reason.into();
        } else {
            let result = self.activate(action, window);
            self.report(result);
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
            && self.global_key(*key, *keymod, window)
        {
            return;
        }
        if self.scene_pick_event(event, window, hits) {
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
                y: _,
                mouse_x,
                mouse_y,
                timestamp: _,
                window_id: _,
                which: _,
                x: _,
                direction: _,
                integer_x: _,
                integer_y: _,
            } if ui_point(window, [*mouse_x, *mouse_y]).is_none_or(|point| {
                !self.viewport.contains_ui(point) || hits.iter().any(|hit| hit.contains(point))
            }) => {}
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
                if let Some(action) = shortcut(*key, *keymod) {
                    self.activate_shortcut(action, hits, window);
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
            Keycode::K => Some(Action::Workspace),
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
            Keycode::F => Some(Action::Focus),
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
