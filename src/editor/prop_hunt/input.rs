//! SDL text events and floor picks stay inside the same modal panel. Numeric
//! confirmation goes through the command dispatcher, including keyboard Enter.
use super::{App, Command, Edit, Field, Panel, Phase, Popup, rules};
use crate::editor::{
    input::{command, ui_point},
    ui::Action,
};
use sdl3::{event::Event, keyboard::Keycode, mouse::MouseButton, video::Window};

pub(in crate::editor) struct Input {
    pub field: Field,
    pub text: String,
    pub replace: bool,
    previous: String,
}

impl Panel {
    pub(super) fn begin_edit(&mut self, app: &App, field: Field) -> Result<(), String> {
        let text = match field {
            Field::Duration(phase) => {
                let level = app.document.as_ref().ok_or("Open a map.")?.level();
                let settings = rules(level).ok_or("Enable Prop Hunt first.")?;
                match phase {
                    Phase::Setup => settings.setup_seconds.to_string(),
                    Phase::Hunt => settings.hunt_seconds.to_string(),
                }
            }
            Field::Search => self.models.query.clone(),
            Field::X => self.start_mut()?.pose.x.to_string(),
            Field::Z => self.start_mut()?.pose.z.to_string(),
            Field::Facing => self.start_mut()?.pose.yaw_degrees.to_string(),
        };
        self.input = Some(Input {
            previous: text.clone(),
            text,
            field,
            replace: true,
        });
        Ok(())
    }

    pub(super) fn cancel_input(&mut self) {
        if let Some(input) = self.input.take()
            && input.field == Field::Search
        {
            self.models.query = input.previous;
            self.models.filter();
        }
    }

    pub(super) fn submit(&mut self, app: &mut App) -> Result<(), String> {
        let input = self.input.as_ref().ok_or("Choose a field first.")?;
        let value = input.text.trim();
        match input.field {
            Field::Duration(phase) => {
                let seconds = value
                    .parse::<u16>()
                    .map_err(|error| format!("Enter a whole number of seconds ({error})."))?;
                self.update(app, Edit::Duration(phase, seconds))?;
            }
            Field::Search => {}
            Field::X | Field::Z | Field::Facing => {
                let number = value
                    .parse::<f32>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or("Enter a finite number.")?;
                let field = input.field;
                let start = self.start_mut()?;
                if field == Field::Facing {
                    start.pose.yaw_degrees = number;
                    start.preview(app);
                } else {
                    if field == Field::X {
                        start.pose.x = number;
                    } else {
                        start.pose.z = number;
                    }
                    start.move_to(app, None);
                }
            }
        }
        self.input = None;
        Ok(())
    }

    fn type_text(&mut self, typed: Option<&str>) {
        let Some(input) = &mut self.input else {
            return;
        };
        if std::mem::take(&mut input.replace) {
            input.text.clear();
        }
        if let Some(text) = typed {
            if input.text.len().saturating_add(text.len()) <= 128
                && !text.chars().any(char::is_control)
            {
                input.text.push_str(text);
            }
        } else {
            let _last = input.text.pop();
        }
        if input.field == Field::Search {
            self.models.query.clone_from(&input.text);
            self.models.page = 0;
            self.models.filter();
        }
        self.error = None;
    }
}

impl App {
    pub(in crate::editor) fn picks_hunt_floor(&self, point_ui: [f32; 2]) -> bool {
        let Some(Popup::PropHunt(panel)) = &self.popup else {
            return false;
        };
        let layout = self.viewport.layout();
        let [_, top] = layout.point([0.0, 50.0], true);
        let [_, bottom] = layout.point([0.0, 216.0], true);
        panel.input.is_none()
            && panel.start.as_ref().is_some_and(|start| start.picking)
            && (top..bottom).contains(&point_ui[1])
            && self.viewport.contains_ui(point_ui)
    }

    fn hunt_floor_click(&mut self, window: &Window, point: [f32; 2]) -> bool {
        let Some(point_ui) = ui_point(window, point) else {
            return false;
        };
        if !self.picks_hunt_floor(point_ui) {
            return false;
        }
        let Some(Popup::PropHunt(mut panel)) = self.popup.take() else {
            return false;
        };
        let picked = panel.current(self).and_then(|()| {
            if !self.viewport.document_scene_ready() {
                return Err("Wait for the current scene preview before picking a floor.".to_owned());
            }
            self.viewport
                .pick_walkable_floor(point_ui)
                .map_err(str::to_owned)
        });
        match picked {
            Ok(hit) => {
                if let Some(start) = panel.start.as_mut() {
                    start.move_to(self, Some(hit));
                    panel.error = None;
                }
            }
            Err(problem) => panel.error = Some(problem),
        }
        self.popup = Some(Popup::PropHunt(panel));
        true
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only editing keys, text and an explicit click on the floor belong to this modal."
    )]
    pub(in crate::editor) fn prop_hunt_event(&mut self, event: &Event, window: &Window) -> bool {
        let focus = self.focused_action();
        let Some(Popup::PropHunt(panel)) = &mut self.popup else {
            return false;
        };
        let action = match event {
            Event::MouseButtonUp {
                mouse_btn: MouseButton::Left,
                x,
                y,
                ..
            } if panel.input.is_none()
                && panel.start.as_ref().is_some_and(|start| start.picking) =>
            {
                return self.hunt_floor_click(window, [*x, *y]);
            }
            Event::TextInput { text, .. } if panel.wants_text() => {
                panel.type_text(Some(text));
                return true;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                ..
            } if panel.wants_text() => {
                panel.type_text(None);
                return true;
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                ..
            } if command(*keymod) && panel.wants_text() => {
                if let Some(input) = &mut panel.input {
                    input.replace = true;
                }
                return true;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                ..
            } if panel.wants_text() => Command::CancelInput,
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                ..
            } if panel.start.is_some() => Command::CancelStart,
            Event::KeyDown {
                keycode: Some(Keycode::Return | Keycode::KpEnter),
                repeat: false,
                ..
            } if panel.wants_text() && focus != Some(Action::PropHunt(Command::CancelInput)) => {
                Command::Confirm
            }
            Event::KeyDown {
                keycode: Some(Keycode::Tab),
                ..
            } => return false,
            Event::KeyDown { .. } if panel.wants_text() => {
                return focus != Some(Action::PropHunt(Command::CancelInput));
            }
            _ => return false,
        };
        let result = self.activate(Action::PropHunt(action), window);
        self.report(result);
        true
    }
}
