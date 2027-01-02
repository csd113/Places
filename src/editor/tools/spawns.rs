//! Reusable actors, their locations and encounter ownership share a draft.
//! Binding order, unrelated placement data and omitted options remain intact.
mod diagnostics;
mod fields;
mod sheet;

use crate::editor::{App, Document, ObjectId, Popup, document::EditRevision};
use fields::{Choice, Field};
use sdl3::{event::Event, keyboard::Keycode};
use serde_json::{Value, json};

pub(in crate::editor) use sheet::draw;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::editor) enum Page {
    Point,
    Template,
    Group,
    Encounter,
}

impl Page {
    const ALL: [Self; 4] = [Self::Point, Self::Template, Self::Group, Self::Encounter];
    const fn key(self) -> &'static str {
        match self {
            Self::Point => "spawn_points",
            Self::Template => "spawn_templates",
            Self::Group => "spawn_groups",
            Self::Encounter => "encounter",
        }
    }
    const fn name(self) -> &'static str {
        match self {
            Self::Point => "Point",
            Self::Template => "Template",
            Self::Group => "Group",
            Self::Encounter => "Encounter",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::editor) enum Command {
    Page(Page),
    Entry(usize),
    Field(usize),
    Reset(usize),
    Choose(usize),
    Add,
    Duplicate,
    Remove,
    Prev,
    Next,
    Back,
    Apply,
    Accept,
}

enum Panel {
    Inspect,
    Edit {
        field: Field,
        value: String,
        replace: bool,
    },
    Choices {
        field: Field,
        items: Vec<Choice>,
        query: String,
        first: usize,
    },
}

pub(in crate::editor) struct Draft {
    base: EditRevision,
    points: Vec<Value>,
    point_origins: Vec<Option<crate::editor::document::ObjectHandle>>,
    templates: Vec<Value>,
    groups: Vec<Value>,
    encounter: Vec<Value>,
    page: Page,
    selected: usize,
    first: usize,
    panel: Panel,
    error: Option<String>,
    error_target: Option<Command>,
}

const ROWS: usize = 9;
const OPTIONS: usize = 16;

fn records(doc: &Document, page: Page) -> Vec<Value> {
    doc.raw()
        .get(page.key())
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn id(entry: &Value) -> &str {
    entry
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("Encounter")
}

impl Draft {
    pub(in crate::editor) fn field_info(
        &self,
        command: Command,
    ) -> Option<crate::editor::ui::FieldInfo> {
        use crate::editor::ui::FieldInfo;
        use fields::Input;
        match command {
            Command::Field(index) => {
                let field = *self.fields().get(index)?;
                let role = match field.input {
                    Input::Text => "text",
                    Input::Number | Input::Count => "number",
                    Input::Zone | Input::Toggle => "toggle",
                    Input::Model
                    | Input::Texture
                    | Input::Template
                    | Input::Group
                    | Input::Control
                    | Input::Companion
                    | Input::CopyComponents => "choice",
                };
                Some(FieldInfo::new(
                    field.label,
                    role,
                    field.display(self.current()?),
                ))
            }
            Command::Choose(index) => {
                let Panel::Choices {
                    items,
                    field: _,
                    query: _,
                    first: _,
                } = &self.panel
                else {
                    return None;
                };
                let key = &items.get(index)?.key;
                Some(FieldInfo::new(key, "option", key))
            }
            Command::Page(page) => Some(FieldInfo::new(
                page.name(),
                "tab",
                (self.page == page).to_string(),
            )),
            Command::Accept => {
                let Panel::Edit {
                    field,
                    value,
                    replace: _,
                } = &self.panel
                else {
                    return None;
                };
                Some(FieldInfo::new(
                    format!("Accept {}", field.label),
                    "button",
                    value,
                ))
            }
            Command::Entry(index) => {
                let key = id(self.items().get(index)?);
                Some(FieldInfo::new(key, "option", key))
            }
            Command::Reset(_)
            | Command::Add
            | Command::Duplicate
            | Command::Remove
            | Command::Prev
            | Command::Next
            | Command::Back
            | Command::Apply => None,
        }
    }

    fn new(doc: &Document, selected: Option<ObjectId>) -> Self {
        let index = if let Some(ObjectId::SpawnPoint(index)) = selected {
            index
        } else {
            0
        };
        Self {
            base: doc.revision(),
            points: records(doc, Page::Point),
            point_origins: (0..doc.level().spawn_points.len())
                .map(|point| doc.handle(ObjectId::SpawnPoint(point)))
                .collect(),
            templates: records(doc, Page::Template),
            groups: records(doc, Page::Group),
            encounter: doc
                .raw()
                .get("encounter")
                .filter(|value| value.is_object())
                .cloned()
                .into_iter()
                .collect(),
            page: Page::Point,
            selected: index,
            first: (index / ROWS).saturating_mul(ROWS),
            panel: Panel::Inspect,
            error: None,
            error_target: None,
        }
    }
    pub(in crate::editor) const fn wants_text(&self) -> bool {
        !matches!(self.panel, Panel::Inspect)
    }

    pub(in crate::editor) fn target(&self, command: Command) -> Option<String> {
        let owner = self.current().map_or("new", id);
        let key = self.page.key();
        match command {
            Command::Entry(index) => Some(format!("{key}/{}", id(self.items().get(index)?))),
            Command::Field(index) | Command::Reset(index) => {
                Some(format!("{key}/{owner}{}", self.fields().get(index)?.path))
            }
            Command::Choose(index) => {
                let Panel::Choices {
                    field,
                    items,
                    query: _,
                    first: _,
                } = &self.panel
                else {
                    return None;
                };
                Some(format!(
                    "{key}/{owner}{}/{}",
                    field.path,
                    items.get(index)?.key
                ))
            }
            Command::Page(page) => Some(page.key().into()),
            Command::Add
            | Command::Remove
            | Command::Duplicate
            | Command::Apply
            | Command::Back
            | Command::Prev
            | Command::Next => Some(format!("{key}/{owner}")),
            Command::Accept => {
                let Panel::Edit {
                    field,
                    value: _,
                    replace: _,
                } = &self.panel
                else {
                    return None;
                };
                Some(format!("{key}/{owner}{}", field.path))
            }
        }
    }

    fn list(&self, page: Page) -> &[Value] {
        match page {
            Page::Point => &self.points,
            Page::Template => &self.templates,
            Page::Group => &self.groups,
            Page::Encounter => &self.encounter,
        }
    }
    fn items(&self) -> &[Value] {
        self.list(self.page)
    }
    const fn items_mut(&mut self) -> &mut Vec<Value> {
        match self.page {
            Page::Point => &mut self.points,
            Page::Template => &mut self.templates,
            Page::Group => &mut self.groups,
            Page::Encounter => &mut self.encounter,
        }
    }
    fn current(&self) -> Option<&Value> {
        self.items().get(self.selected)
    }
    fn show(&mut self, index: usize) {
        self.selected = index.min(self.items().len().saturating_sub(1));
        self.first = (self.selected / ROWS).saturating_mul(ROWS);
        self.panel = Panel::Inspect;
    }
    fn switch(&mut self, page: Page) {
        let linked = self
            .current()
            .and_then(|entry| match page {
                Page::Template => entry.get("template"),
                Page::Group => entry.get("group"),
                Page::Point => entry.get("companion_point"),
                Page::Encounter => None,
            })
            .and_then(Value::as_str);
        let selected = self
            .list(page)
            .iter()
            .position(|item| Some(id(item)) == linked)
            .unwrap_or(0);
        self.page = page;
        self.show(selected);
    }
    fn unique(&self, doc: &Document) -> Result<String, String> {
        let prefix = self.page.name().to_lowercase();
        let placed = doc.level().prop_instance_ids();
        (1..=usize::MAX)
            .map(|i| format!("{prefix}_{i}"))
            .find(|key| {
                !placed.contains(key)
                    && !Page::ALL
                        .into_iter()
                        .flat_map(|page| self.list(page))
                        .any(|item| id(item) == key)
            })
            .ok_or_else(|| "Choose a unique ID.".into())
    }
    fn add(&mut self, app: &App, duplicate: bool) -> Result<(), String> {
        let doc = app.document.as_ref().ok_or("Open a project first.")?;
        let identity = self.unique(doc)?;
        let entry = if duplicate {
            if self.page == Page::Encounter {
                return Err("Only one encounter belongs to this level.".into());
            }
            let mut copy = self.current().cloned().ok_or("Choose an entry to copy.")?;
            drop(
                copy.as_object_mut()
                    .ok_or("Invalid entry.")?
                    .insert("id".into(), json!(identity)),
            );
            copy
        } else {
            match self.page {
                Page::Point => {
                    if self.templates.is_empty() {
                        return Err("Add a template and choose its model first.".into());
                    }
                    let [x, y, z] = app.supported_position(false)?;
                    json!({"id":identity,"x":x,"y":y,"z":z,"template":""})
                }
                Page::Template => json!({"id":identity,"model":""}),
                Page::Group => json!({"id":identity}),
                Page::Encounter => {
                    if !self.encounter.is_empty() {
                        return Err("This level already has an encounter.".into());
                    }
                    json!({"control":"","companion_point":""})
                }
            }
        };
        let index = self.items().len();
        if self.page == Page::Point {
            self.point_origins.push(None);
        }
        self.items_mut().push(entry);
        self.show(index);
        Ok(())
    }
    fn command(&mut self, app: &App, command: Command) -> Result<(), String> {
        self.error = None;
        match command {
            Command::Add | Command::Duplicate => self.add(app, command == Command::Duplicate)?,
            Command::Remove => {
                let index = self.selected;
                if self.current().is_none() {
                    return Err("Choose an entry to remove.".into());
                }
                if self.page == Page::Point {
                    let _removed = self.point_origins.remove(index);
                }
                drop(self.items_mut().remove(index));
                self.show(index);
            }
            Command::Page(page) => self.switch(page),
            Command::Entry(index) => self.show(index),
            Command::Field(index) | Command::Reset(index) => {
                self.edit(app, index, command == Command::Reset(index))?;
            }
            Command::Choose(index) => {
                let Panel::Choices {
                    field,
                    items,
                    first: _,
                    query: _,
                } = &self.panel
                else {
                    return Err("Open a list first.".into());
                };
                self.assign(
                    *field,
                    Some(items.get(index).ok_or("Selection expired.")?.value.clone()),
                )?;
            }
            Command::Next | Command::Prev => {
                let forward = command == Command::Next;
                if let Panel::Choices {
                    field: _,
                    items,
                    query,
                    first,
                } = &mut self.panel
                {
                    let count = Self::filtered(items, query).count();
                    *first = offset(*first, count, OPTIONS, forward);
                } else {
                    self.first = offset(self.first, self.items().len(), ROWS, forward);
                }
            }
            Command::Back => self.panel = Panel::Inspect,
            Command::Accept => self.accept_text()?,
            Command::Apply => return Err("Apply the complete draft.".into()),
        }
        Ok(())
    }

    /// Keep a renamed point's session handle only when it is the original
    /// row. Removing one and adding another at the same index is a replacement.
    fn rename(&self, doc: &Document, raw: &mut Value) -> Option<ObjectId> {
        if self.points.len() != doc.level().spawn_points.len() {
            return None;
        }
        let mut changes = self
            .points
            .iter()
            .zip(&doc.level().spawn_points)
            .enumerate()
            .filter(|(_, (new, old))| id(new) != old.id);
        let (index, (new, old)) = changes.next()?;
        let owner = ObjectId::SpawnPoint(index);
        let handle = doc.handle(owner)?;
        if changes.next().is_some() || self.point_origins.get(index)? != &Some(handle) {
            return None;
        }
        Document::retarget_instance(raw, owner, &old.id, id(new));
        Some(owner)
    }

    fn commit(&self, app: &mut App) -> Result<(), String> {
        let doc = app.document.as_ref().ok_or("Open a project first.")?;
        if self.base != doc.revision() {
            return Err("The project changed. Reopen Spawns before applying.".into());
        }
        let mut raw = doc.raw().clone();
        let fields = raw.as_object_mut().ok_or("Invalid level.")?;
        for page in [Page::Point, Page::Template, Page::Group] {
            let entries = self.list(page);
            if fields.contains_key(page.key()) || !entries.is_empty() {
                drop(fields.insert(page.key().into(), Value::Array(entries.to_vec())));
            }
        }
        if let Some(encounter) = self.encounter.first() {
            drop(fields.insert("encounter".into(), encounter.clone()));
        } else if fields.get("encounter").is_some_and(Value::is_object) {
            drop(fields.remove("encounter"));
        }
        let rename = self.rename(doc, &mut raw);
        app.check_focused_edit(&raw)?;
        let edit = doc.prepare_candidate(raw)?;
        crate::engine::project::validate_level_assets(edit.level(), &app.catalog)?;
        let active = app.document.as_mut().ok_or("Open a project first.")?;
        if let Some(owner) = rename {
            active.commit_rename(owner, edit)?;
        } else {
            active.commit_candidate(edit)?;
        }
        if self.page == Page::Point && self.current().is_some() {
            app.selected = Some(ObjectId::SpawnPoint(self.selected));
        } else {
            app.selected = active.selection();
        }
        app.changed();
        app.status = "Applied spawns. Use Events and actions to trigger or despawn actors.".into();
        Ok(())
    }
}

fn offset(first: usize, count: usize, size: usize, forward: bool) -> usize {
    if forward {
        first.saturating_add(size).min(
            count
                .saturating_sub(1)
                .checked_div(size)
                .unwrap_or_default()
                .saturating_mul(size),
        )
    } else {
        first.saturating_sub(size)
    }
}

impl App {
    pub(in crate::editor) fn open_spawns(&mut self) -> Result<bool, String> {
        let doc = self.document.as_ref().ok_or("Open a project first.")?;
        self.popup = Some(Popup::Spawns(Box::new(Draft::new(doc, self.selected))));
        Ok(true)
    }
    pub(in crate::editor) fn spawn_action(&mut self, command: Command) -> Result<bool, String> {
        let Some(Popup::Spawns(mut draft)) = self.popup.take() else {
            return Err("Open Spawns first.".into());
        };
        let result = if command == Command::Apply {
            draft.commit(self)
        } else {
            draft.command(self, command)
        };
        if let Err(problem) = result {
            draft.reject(command, problem, &mut self.ui_focus);
        } else if command == Command::Apply {
            return Ok(true);
        }
        self.popup = Some(Popup::Spawns(draft));
        Ok(true)
    }
    pub(in crate::editor) fn spawn_event(&mut self, event: &Event) -> bool {
        let Some(Popup::Spawns(draft)) = &mut self.popup else {
            return false;
        };
        if !draft.wants_text() {
            return false;
        }
        if let Event::TextInput {
            text,
            timestamp: _,
            window_id: _,
        } = event
        {
            draft.type_text(Some(text), false);
            return true;
        }
        if let Event::KeyDown {
            keycode: Some(key),
            keymod,
            timestamp: _,
            window_id: _,
            scancode: _,
            repeat: _,
            which: _,
            raw: _,
        } = event
        {
            if *key == Keycode::Escape {
                draft.panel = Panel::Inspect;
                draft.error = None;
            } else if *key == Keycode::Backspace {
                draft.type_text(None, false);
            } else if *key == Keycode::A && crate::editor::input::command(*keymod) {
                draft.type_text(None, true);
            } else if matches!(*key, Keycode::Return | Keycode::KpEnter)
                && matches!(
                    draft.panel,
                    Panel::Edit {
                        field: _,
                        value: _,
                        replace: _
                    }
                )
            {
                if let Err(problem) = draft.accept_text() {
                    draft.reject(Command::Accept, problem, &mut self.ui_focus);
                }
            } else if *key == Keycode::Tab || matches!(*key, Keycode::Return | Keycode::KpEnter) {
                return false;
            }
            return true;
        }
        false
    }
}
