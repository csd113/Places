//! Fixture and circuit controllers, with direct links to asset appearance.
use crate::editor::{
    App,
    actions::Popup,
    document::{Document, EditRevision, ObjectHandle, ObjectId, flicker::Flicker},
    ui::{self, Action, Hit, Paint},
};
use sdl3::{event::Event, keyboard::Keycode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    Tab,
    GlowPreset(usize),
    Enabled,
    Scope,
    Auto,
    Preset,
    Field(usize),
    Apply,
    Replace,
    Edit,
    Reload,
}
pub(in crate::editor) struct Draft {
    root: std::path::PathBuf,
    level: String,
    label: String,
    id: ObjectId,
    expected: EditRevision,
    owner: ObjectHandle,
    config: Flicker,
    values: [String; 5],
    active: Option<usize>,
    dirty: bool,
    preset: usize,
}
pub(in crate::editor) const FIELDS: [(&str, &str); 5] = [
    ("steady", "Steady seconds"),
    ("dark", "Dark seconds"),
    ("pulses", "Burst count"),
    ("gap", "Burst gap seconds"),
    ("delay", "Start delay seconds"),
];

impl Draft {
    pub(in crate::editor) fn field_info(&self, index: usize) -> Option<ui::FieldInfo> {
        let (_, label) = *FIELDS.get(index)?;
        let role = "number";
        Some(ui::FieldInfo::new(label, role, self.values.get(index)?))
    }
    fn new(doc: &Document, id: ObjectId) -> Result<Self, String> {
        let ObjectId::Light(index) = id else {
            return Err("Select a light fixture to author flicker".into());
        };
        let config = doc.flicker_config(id)?;
        Ok(Self {
            root: doc.root().into(),
            level: doc.level_id().into(),
            label: doc
                .level()
                .light_instance_ids()
                .get(index)
                .cloned()
                .ok_or("Missing fixture identity")?,
            id,
            expected: doc.revision(),
            owner: doc.handle(id).ok_or("Select an existing fixture")?,
            values: [
                config.steady.to_string(),
                config.dark.to_string(),
                config.pulses.to_string(),
                config.gap.to_string(),
                config.delay.to_string(),
            ],
            config,
            active: None,
            dirty: false,
            preset: 0,
        })
    }
    fn cycle_preset(&mut self) {
        self.preset = self.preset.saturating_add(1) % 3;
        let (steady, dark, pulses, gap): (f32, f32, u8, f32) = match self.preset {
            1 => (2.0, 0.08, 3, 0.1),
            2 => (8.0, 1.2, 1, 0.1),
            _ => (3.0, 0.12, 1, 0.1),
        };
        self.values[0] = steady.to_string();
        self.values[1] = dark.to_string();
        self.values[2] = pulses.to_string();
        self.values[3] = gap.to_string();
        self.config.enabled = true;
        self.dirty = true;
    }
    fn number(&self, index: usize, label: &str) -> Result<f32, String> {
        self.values
            .get(index)
            .ok_or("Missing form field")?
            .parse::<f32>()
            .map_err(|_e| format!("{label} needs a number"))
    }
    fn settings(&self) -> Result<Flicker, String> {
        Ok(Flicker {
            steady: self.number(0, "Steady seconds")?,
            dark: self.number(1, "Dark seconds")?,
            pulses: self
                .values
                .get(2)
                .ok_or("Missing burst count")?
                .parse::<u8>()
                .map_err(|_e| "Burst count must be an integer from 1 to 8")?,
            gap: self.number(3, "Burst gap seconds")?,
            delay: self.number(4, "Start delay seconds")?,
            ..self.config.clone()
        })
    }
}
impl App {
    pub(in crate::editor) fn flicker_action(&mut self, action: Action) -> Result<bool, String> {
        let Action::Flicker(command) = action else {
            return Ok(false);
        };
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        let selected = self.selected.ok_or("Select a light fixture")?;
        if matches!(command, Command::Open | Command::Reload) {
            self.open_flicker(command, selected)?;
            return Ok(true);
        }
        let draft = self.flicker.as_mut().ok_or("Open Light flicker first")?;
        if draft.expected != doc.revision()
            || doc.handle(draft.id) != Some(draft.owner)
            || selected != draft.id
        {
            return Err(
                "The scene or selected fixture changed. Reload to use the current fixture.".into(),
            );
        }
        draft.active = None;
        match command {
            Command::Open | Command::Reload => {}
            Command::Tab | Command::GlowPreset(_) => {
                if draft.dirty {
                    return Err("Apply the pending illumination changes or Reload before opening asset glow.".into());
                }
                let ObjectId::Light(index) = draft.id else {
                    return Err("Choose a fixture first".into());
                };
                let fixture = doc
                    .level()
                    .ceiling_lights
                    .get(index)
                    .ok_or("The fixture was removed")?
                    .fixture
                    .clone();
                let preset = if let Command::GlowPreset(which) = command {
                    Some(GLOW_PRESETS.get(which).ok_or("Unknown glow preset")?.1)
                } else {
                    None
                };
                self.edit_animated_emission(&fixture, preset)?;
            }
            Command::Field(index) => draft.active = Some(index),
            Command::Enabled => {
                draft.config.enabled = !draft.config.enabled;
                draft.dirty = true;
            }
            Command::Scope => {
                draft.config.circuit = !draft.config.circuit;
                draft.dirty = true;
            }
            Command::Auto => {
                draft.config.autostart = !draft.config.autostart;
                draft.dirty = true;
            }
            Command::Preset => draft.cycle_preset(),
            Command::Edit => {
                if draft.dirty {
                    return Err(
                        "Apply pending flicker fields or Reload before editing its script".into(),
                    );
                }
                let path = doc
                    .flicker_script(draft.id)?
                    .ok_or("Apply an enabled illumination preset first")?;
                doc.open_script(&path)?;
                self.popup = Some(Popup::ScriptEdit {
                    path,
                    cursor: 0,
                    scroll: 0,
                    all: false,
                });
            }
            Command::Apply | Command::Replace => {
                if self.compile.is_some() {
                    return Err("Finish the build before changing flicker".into());
                }
                let settings = draft.settings()?;
                doc.apply_flicker(draft.id, &settings, command == Command::Replace)?;
                draft.config = settings;
                draft.dirty = false;
                if draft.expected == doc.revision() {
                    self.status = "No illumination changes. Existing module kept.".into();
                } else {
                    draft.expected = doc.revision();
                    self.script_feedback.clear();
                    self.changed();
                    self.status =
                        "Illumination controller updated. Test Map uses the draft source.".into();
                }
            }
        }
        Ok(true)
    }
    fn open_flicker(&mut self, command: Command, selected: ObjectId) -> Result<(), String> {
        let doc = self.document.as_ref().ok_or("Open a project first")?;
        if command == Command::Reload {
            self.flicker = Some(Draft::new(doc, selected)?);
        } else {
            let same = self.flicker.as_ref().is_some_and(|d| {
                d.root == doc.root() && d.level == doc.level_id() && d.id == selected
            });
            if !same && self.flicker.as_ref().is_some_and(|d| d.dirty) {
                self.popup = Some(Popup::Flicker);
                self.status = "Pending fields belong to the previous fixture. Apply there, or Reload to discard and use this selection.".into();
                return Ok(());
            }
            if !same
                || self
                    .flicker
                    .as_ref()
                    .is_some_and(|d| !d.dirty && d.expected != doc.revision())
            {
                self.flicker = Some(Draft::new(doc, selected)?);
            }
        }
        self.popup = Some(Popup::Flicker);
        Ok(())
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "The modal text editor consumes focused editing events only."
    )]
    pub(in crate::editor) fn flicker_event(&mut self, event: &Event) -> bool {
        if !matches!(self.popup, Some(Popup::Flicker)) {
            return false;
        }
        let Some(draft) = &mut self.flicker else {
            return false;
        };
        if matches!(
            event,
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                ..
            }
        ) {
            return draft.active.take().is_some();
        }
        let Some(index) = draft.active else {
            return false;
        };
        let Some(value) = draft.values.get_mut(index) else {
            return false;
        };
        match event {
            Event::TextInput { text, .. } => {
                if value.len().saturating_add(text.len()) <= 96 {
                    value.push_str(text);
                    draft.dirty = true;
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                ..
            } if crate::editor::input::command(*keymod) => {
                value.clear();
                draft.dirty = true;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                ..
            } => {
                let _removed = value.pop();
                draft.dirty = true;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Return | Keycode::Tab),
                ..
            } => {
                draft.active = None;
                return !matches!(
                    event,
                    Event::KeyDown {
                        keycode: Some(Keycode::Tab),
                        ..
                    }
                );
            }
            Event::MouseButtonUp { .. } => return false,
            _ => {}
        }
        true
    }
}
fn button(v: &mut Paint<'_>, hits: &mut Vec<Hit>, rect: [f32; 4], label: &str, command: Command) {
    ui::popup_button(v, hits, rect, label, Action::Flicker(command));
}
fn field(v: &mut Paint<'_>, hits: &mut Vec<Hit>, draft: &Draft, index: usize, rect: [f32; 3]) {
    let Some(&(_, label)) = FIELDS.get(index) else {
        return;
    };
    button(
        v,
        hits,
        [rect[0], rect[1], rect[2], 13.0],
        &format!(
            "{}{}: {}",
            if draft.active == Some(index) {
                "> "
            } else {
                ""
            },
            label,
            draft.values.get(index).map_or("", String::as_str)
        ),
        Command::Field(index),
    );
}
const GLOW_PRESETS: [(&str, (f32, f32)); 3] = [
    ("Subtle fault", (9.5, 0.55)),
    ("Stutter", (7.5, 0.6)),
    ("Slow", (2.0, 0.8)),
];

pub(in crate::editor) fn draw(app: &App, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::rect(v, [0.0, 38.0, 480.0, 204.0], [0.055, 0.08, 0.11, 1.0]);
    ui::text(
        v,
        &format!(
            "LIGHT FLICKER: {}",
            app.flicker
                .as_ref()
                .map_or("Select fixture", |d| d.label.as_str())
        ),
        8.0,
        43.0,
        ui::INK,
        105,
    );
    ui::popup_button(
        v,
        hits,
        [422.0, 41.0, 50.0, 11.0],
        "Close",
        Action::ClosePopup,
    );
    let Some(d) = &app.flicker else {
        return;
    };
    let Some(doc) = &app.document else {
        return;
    };
    button(
        v,
        hits,
        [8.0, 58.0, 110.0, 14.0],
        "Asset glow / Pulse >",
        Command::Tab,
    );
    for (which, (title, _)) in GLOW_PRESETS.iter().enumerate() {
        let x = f32::from(u16::try_from(which).unwrap_or_default()).mul_add(61.0, 122.0);
        button(
            v,
            hits,
            [x, 58.0, 58.0, 14.0],
            title,
            Command::GlowPreset(which),
        );
    }
    button(
        v,
        hits,
        [310.0, 58.0, 162.0, 14.0],
        if d.config.enabled {
            "Illumination flicker on"
        } else {
            "Illumination flicker off"
        },
        Command::Enabled,
    );
    draw_illumination(d, doc, v, hits);
    draw_footer(d, v, hits);
}

fn draw_illumination(d: &Draft, doc: &Document, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let label = doc.flicker_members(d.id, d.config.circuit).map_or_else(
        |e| e,
        |members| {
            format!(
                "{} / {} fixture(s)",
                if d.config.circuit {
                    "Current shared circuit"
                } else {
                    "Individual fixture"
                },
                members.len()
            )
        },
    );
    button(
        v,
        hits,
        [8.0, 78.0, 464.0, 14.0],
        &format!("Scope > {label}"),
        Command::Scope,
    );
    field(v, hits, d, 0, [8.0, 104.0, 222.0]);
    field(v, hits, d, 1, [242.0, 104.0, 230.0]);
    field(v, hits, d, 2, [8.0, 124.0, 222.0]);
    field(v, hits, d, 3, [242.0, 124.0, 230.0]);
    field(v, hits, d, 4, [8.0, 144.0, 222.0]);
    button(
        v,
        hits,
        [242.0, 144.0, 230.0, 13.0],
        if d.config.autostart {
            "Run on load: Yes"
        } else {
            "Run on load: No / paused"
        },
        Command::Auto,
    );
    ui::text(
        v,
        "On uses the authored power. Off switches the light and its face together.",
        8.0,
        166.0,
        ui::MUTED,
        125,
    );
    ui::text(
        v,
        "Use Test Map to check the timing with gameplay switches and scripts.",
        8.0,
        176.0,
        ui::MUTED,
        125,
    );
}
fn draw_footer(d: &Draft, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    button(
        v,
        hits,
        [8.0, 188.0, 222.0, 13.0],
        &format!(
            "Preset > {}",
            ["Brief dropouts", "Stutter burst", "Slow outage"]
                .get(d.preset)
                .copied()
                .unwrap_or("Custom")
        ),
        Command::Preset,
    );
    button(
        v,
        hits,
        [242.0, 188.0, 230.0, 13.0],
        "Reload / discard pending fields",
        Command::Reload,
    );
    button(
        v,
        hits,
        [8.0, 207.0, 222.0, 14.0],
        "Apply fixture / circuit settings",
        Command::Apply,
    );
    button(
        v,
        hits,
        [242.0, 207.0, 230.0, 14.0],
        "Edit generated Luau / handlers >",
        Command::Edit,
    );
    button(
        v,
        hits,
        [8.0, 225.0, 222.0, 12.0],
        "Replace link / keep source",
        Command::Replace,
    );
    ui::text(
        v,
        "Explicit takeover; never overwrites source.",
        242.0,
        227.0,
        ui::MUTED,
        62,
    );
}
