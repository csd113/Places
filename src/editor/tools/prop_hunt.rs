//! Map-local team deployment and portable rules for a reusable game mode.
//! The panel owns only transient input and a prepared placement. All document
//! writes use the same revision guard, selection history and Undo as other tools.
mod commands;
mod input;
mod models;
mod starts;

use crate::editor::{
    App, Popup,
    document::{EditRevision, PreparedEdit},
};
use crate::engine::{
    game_mode::{self, PropHuntRules},
    level::{LevelDef, SpawnDef},
};

pub(in crate::editor) use commands::{Command, Field, Filter, Phase, Section};
use input::Input;
use models::Models;
use starts::Start;
pub(in crate::editor) use starts::{Slot, Team};

#[derive(Clone, Copy)]
pub(in crate::editor) enum Edit<'a> {
    Enabled(bool),
    Duration(Phase, u16),
    Model(&'a str),
    Start(Slot, Option<&'a SpawnDef>),
}

pub(in crate::editor) fn rules(level: &LevelDef) -> Option<&PropHuntRules> {
    level.game_mode.as_ref()?.prop_hunt.as_ref()
}

pub(in crate::editor) struct Panel {
    revision: EditRevision,
    pub section: Section,
    pub models: Models,
    pub input: Option<Input>,
    pub start: Option<Start>,
    pub blocker: Option<String>,
    pub error: Option<String>,
}

impl Panel {
    pub(in crate::editor) fn field_info(
        &self,
        command: Command,
        level: &LevelDef,
        caption: &str,
    ) -> Option<crate::editor::ui::FieldInfo> {
        use crate::editor::ui::FieldInfo;
        match command {
            Command::Edit(field) => {
                let (label, role, value) = match field {
                    Field::Duration(Phase::Setup) => (
                        "Setup (s)",
                        "number",
                        rules(level)?.setup_seconds.to_string(),
                    ),
                    Field::Duration(Phase::Hunt) => {
                        ("Hunt (s)", "number", rules(level)?.hunt_seconds.to_string())
                    }
                    Field::Search => ("Find props", "search", self.models.query.clone()),
                    Field::X => (
                        "Start X (m)",
                        "number",
                        self.start.as_ref()?.pose.x.to_string(),
                    ),
                    Field::Z => (
                        "Start Z (m)",
                        "number",
                        self.start.as_ref()?.pose.z.to_string(),
                    ),
                    Field::Facing => (
                        "Facing (deg)",
                        "number",
                        self.start.as_ref()?.pose.yaw_degrees.to_string(),
                    ),
                };
                Some(FieldInfo::new(label, role, value))
            }
            Command::Enable(_) => Some(FieldInfo::new(
                "Prop Hunt",
                "toggle",
                rules(level).is_some().to_string(),
            )),
            Command::ToggleModel(index) => {
                let model = self.models.rows.get(index)?;
                Some(FieldInfo::new(
                    &model.name,
                    "toggle",
                    model.allowed.to_string(),
                ))
            }
            Command::Section(section) => Some(FieldInfo::new(
                caption,
                "tab",
                (self.section == section).to_string(),
            )),
            Command::Filter(filter) => Some(FieldInfo::new(
                caption,
                "option",
                (self.models.filter == filter).to_string(),
            )),
            Command::Confirm => Some(FieldInfo::new(
                caption,
                "button",
                &self.input.as_ref()?.text,
            )),
            Command::Open
            | Command::CancelInput
            | Command::ClearSearch
            | Command::Page(_)
            | Command::Inspect(_)
            | Command::Refresh
            | Command::Start(_)
            | Command::Remove(_)
            | Command::Turn(_)
            | Command::Frame
            | Command::PickFloor
            | Command::ApplyStart
            | Command::CancelStart => None,
        }
    }

    fn new(app: &App) -> Result<Self, String> {
        let doc = app.document.as_ref().ok_or("Open a map first.")?;
        let level = doc.level();
        let models = Models::new(app, level);
        let blocker = Self::blocker(app, level, &models);
        Ok(Self {
            revision: doc.revision(),
            section: Section::Rules,
            models,
            input: None,
            start: None,
            blocker,
            error: None,
        })
    }

    fn blocker(app: &App, level: &LevelDef, models: &Models) -> Option<String> {
        if !game_mode::prop_hunt_enabled(level) {
            return None;
        }
        let mut prepared = level.clone();
        crate::map_compiler::prepare_level(&mut prepared, &app.catalog, None);
        game_mode::validate_playable(&prepared)
            .err()
            .or_else(|| models.problem())
    }

    fn refresh(&mut self, app: &App, measure: bool) -> Result<(), String> {
        let doc = app.document.as_ref().ok_or("Open a map first.")?;
        self.revision = doc.revision();
        if measure {
            self.models.refresh(app, doc.level());
        } else {
            self.models.update(doc.level());
        }
        self.blocker = Self::blocker(app, doc.level(), &self.models);
        Ok(())
    }

    fn current(&self, app: &App) -> Result<(), String> {
        if app
            .document
            .as_ref()
            .is_some_and(|doc| doc.revision() == self.revision)
        {
            return Ok(());
        }
        Err("The level changed. Close Prop Hunt and reopen it before editing.".into())
    }

    pub(in crate::editor) const fn wants_text(&self) -> bool {
        self.input.is_some()
    }

    fn start_mut(&mut self) -> Result<&mut Start, String> {
        self.start
            .as_mut()
            .ok_or_else(|| "Select a team start first.".into())
    }

    fn update(&mut self, app: &mut App, edit: Edit<'_>) -> Result<(), String> {
        app.edit_hunt(edit)?;
        self.refresh(app, false)
    }

    fn toggle(&mut self, app: &mut App, index: usize) -> Result<(), String> {
        let row = self.models.current(index)?;
        if !row.allowed && row.usable == 0 {
            return Err(row
                .reason()
                .unwrap_or("Choose an eligible placement.")
                .into());
        }
        app.edit_hunt(Edit::Model(&row.id))?;
        self.refresh(app, false)
    }

    fn command(&mut self, app: &mut App, command: Command) -> Result<(), String> {
        self.current(app)?;
        self.error = None;
        match command {
            Command::Open => return Err("Prop Hunt is already open.".into()),
            Command::Enable(enabled) => self.update(app, Edit::Enabled(enabled))?,
            Command::Section(section) => {
                self.input = None;
                self.section = section;
                if section == Section::Models && !self.models.measured {
                    self.refresh(app, true)?;
                }
            }
            Command::Refresh => self.refresh(app, true)?,
            Command::Edit(field) => self.begin_edit(app, field)?,
            Command::Confirm => self.submit(app)?,
            Command::CancelInput => self.cancel_input(),
            Command::ClearSearch => {
                self.input = None;
                self.models.query.clear();
                self.models.page = 0;
                self.models.filter();
            }
            Command::Filter(filter) => {
                self.input = None;
                self.models.filter = filter;
                self.models.page = 0;
                self.models.filter();
            }
            Command::Page(next) => {
                self.input = None;
                self.models.page = if next {
                    self.models.page.saturating_add(1)
                } else {
                    self.models.page.saturating_sub(1)
                };
                self.models.filter();
            }
            Command::ToggleModel(index) => self.toggle(app, index)?,
            Command::Inspect(index) => self.models.inspect(index)?,
            Command::Start(slot) => self.start = Some(Start::open(app, slot)?),
            Command::Remove(slot) => self.update(app, Edit::Start(slot, None))?,
            Command::Turn(right) => self.start_mut()?.turn(app, right),
            Command::Frame => self.start_mut()?.frame(app),
            Command::PickFloor => {
                let start = self.start_mut()?;
                start.picking = !start.picking;
            }
            Command::ApplyStart => {
                self.start_mut()?.apply(app)?;
                self.start = None;
                app.clear_prop_hunt_preview();
                self.refresh(app, false)?;
            }
            Command::CancelStart => {
                self.start = None;
                app.clear_prop_hunt_preview();
            }
        }
        Ok(())
    }
}

impl App {
    fn edit_hunt(&mut self, edit: Edit<'_>) -> Result<(), String> {
        let candidate = self
            .document
            .as_ref()
            .ok_or("Open a map first.")?
            .hunt_candidate(edit)?;
        self.commit_hunt(candidate)
    }

    fn commit_hunt(&mut self, candidate: PreparedEdit) -> Result<(), String> {
        self.check_focused_edit(candidate.raw())?;
        let doc = self.document.as_mut().ok_or("Open a map first.")?;
        let previous = doc.revision();
        doc.commit_candidate(candidate)?;
        if doc.revision() == previous {
            self.status = "Prop Hunt settings are unchanged.".into();
            return Ok(());
        }
        self.changed();
        self.status = "Prop Hunt updated. Undo restores the previous settings.".into();
        Ok(())
    }

    pub(in crate::editor) fn prop_hunt_action(&mut self, command: Command) -> Result<(), String> {
        if command == Command::Open {
            self.popup = Some(Popup::PropHunt(Box::new(Panel::new(self)?)));
            return Ok(());
        }
        if !matches!(self.popup, Some(Popup::PropHunt(_))) {
            return Err("Open Prop Hunt in Game Modes first.".into());
        }
        if let Some(Popup::PropHunt(mut panel)) = self.popup.take() {
            if let Err(problem) = panel.command(self, command) {
                panel.error = Some(problem);
            }
            self.popup = Some(Popup::PropHunt(panel));
        }
        Ok(())
    }
}
