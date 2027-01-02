//! Ordered event, condition and sequence editing. Only the selected lists
//! are drafted. Apply validates all affected owners as one document command.
mod choices;
mod diagnostics;
mod fields;
mod references;
pub(in crate::editor) use references::referenced_ids;
mod sheet;

use std::collections::BTreeMap;

use sdl3::{
    event::Event,
    keyboard::{Keycode, Mod},
};
use serde_json::{Value, json};

use crate::editor::{
    App, Document, ObjectId, Popup,
    document::{EditRevision, objects},
    ui::Action,
};
use crate::engine::{
    level::{EventKindName, MAX_ACTIONS_PER_SOURCE, MAX_BINDINGS_PER_ENTITY},
    loader::{BindingRole, BindingTarget},
};

use fields::{Field, Input};
pub(in crate::editor) use sheet::draw;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::editor) enum Section {
    Binding,
    Conditions,
    Actions,
    Sequences,
    Steps,
}

impl Section {
    const fn sequence(self) -> bool {
        matches!(self, Self::Sequences | Self::Steps)
    }

    const fn child(self) -> Option<&'static str> {
        match self {
            Self::Conditions => Some("when"),
            Self::Actions => Some("actions"),
            Self::Steps => Some("steps"),
            Self::Binding | Self::Sequences => None,
        }
    }

    const fn title(self) -> &'static str {
        match self {
            Self::Binding => "Events",
            Self::Conditions => "Conditions",
            Self::Actions => "Actions",
            Self::Sequences => "Sequences",
            Self::Steps => "Steps",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::editor) enum Command {
    Open,
    Owner(bool),
    Binding(bool),
    New,
    Section(Section),
    Add,
    Select(usize),
    Move(bool),
    Delete,
    Duplicate,
    ChangeKind,
    Field(usize),
    Clear(usize),
    Choose(usize),
    Page(bool),
    ApplyInput,
    Back,
    Commit,
}

struct Owner {
    collection: &'static str,
    index: usize,
    id: String,
    bindings: Vec<Value>,
    pending: Option<Value>,
    offer_interaction: bool,
    modified: bool,
}

impl Owner {
    fn needs_interaction(&self) -> bool {
        self.offer_interaction
            && self.bindings.iter().any(|binding| {
                binding.get("on").and_then(Value::as_str) == Some(EventKindName::Interact.name())
            })
    }
}

struct Pick {
    label: String,
    value: Value,
}

enum Assignment {
    Append,
    Property(String),
}

enum Panel {
    Inspect,
    Choose {
        title: String,
        destination: Assignment,
        choices: Vec<Pick>,
        page: usize,
    },
    Input {
        field: Field,
        text: String,
        replace: bool,
    },
}

pub(in crate::editor) struct Draft {
    base: EditRevision,
    owners: Vec<Owner>,
    owner: usize,
    targets: BTreeMap<String, BindingTarget>,
    sequences: Vec<Value>,
    sequences_changed: bool,
    section: Section,
    binding: usize,
    sequence: usize,
    item: usize,
    page: usize,
    panel: Panel,
    error: Option<String>,
    error_target: Option<Command>,
}

const ROWS: usize = 7;
const CHOICES: usize = 14;

fn records(raw: &Value, key: &str) -> Vec<Value> {
    raw.get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn effect_ids(level: &crate::engine::level::LevelDef) -> Vec<String> {
    level
        .effects
        .iter()
        .enumerate()
        .map(|(index, effect)| {
            crate::engine::level::authored_instance_id(effect.id.as_deref()).map_or_else(
                || format!("effect_{}", index.saturating_add(1)),
                str::to_owned,
            )
        })
        .collect()
}

fn shift(index: usize, forward: bool, count: usize) -> usize {
    if forward {
        index.saturating_add(1).min(count.saturating_sub(1))
    } else {
        index.saturating_sub(1)
    }
}

impl Draft {
    pub(in crate::editor) fn field_info(
        &self,
        command: Command,
        caption: &str,
    ) -> Option<crate::editor::ui::FieldInfo> {
        use crate::editor::ui::FieldInfo;
        match command {
            Command::Field(index) => {
                let field = fields::for_record(self).into_iter().nth(index)?;
                let value = self.current()?.pointer(&field.path);
                let role = match field.input {
                    Input::Text | Input::Strings | Input::State => "text",
                    Input::Number | Input::Count => "number",
                    Input::Toggle => "toggle",
                    Input::Pick(_) => "choice",
                };
                let text = if value.is_none_or(Value::is_null) {
                    caption.to_owned()
                } else {
                    field.edit_text(value)
                };
                Some(FieldInfo::new(field.label, role, text))
            }
            Command::Choose(index) => {
                let Panel::Choose {
                    choices,
                    title: _,
                    destination: _,
                    page: _,
                } = &self.panel
                else {
                    return None;
                };
                let choice = choices.get(index)?;
                Some(FieldInfo::new(
                    &choice.label,
                    "option",
                    fields::display(Some(&choice.value)),
                ))
            }
            Command::Section(page) => Some(FieldInfo::new(
                page.title(),
                "tab",
                (self.section == page).to_string(),
            )),
            Command::ApplyInput => {
                let Panel::Input {
                    field,
                    text,
                    replace: _,
                } = &self.panel
                else {
                    return None;
                };
                Some(FieldInfo::new(
                    format!("Set {}", field.label),
                    "button",
                    text,
                ))
            }
            Command::Open
            | Command::Owner(_)
            | Command::Binding(_)
            | Command::New
            | Command::Add
            | Command::Select(_)
            | Command::Move(_)
            | Command::Delete
            | Command::Duplicate
            | Command::ChangeKind
            | Command::Clear(_)
            | Command::Page(_)
            | Command::Back
            | Command::Commit => None,
        }
    }

    fn new(doc: &Document, selected: Option<ObjectId>) -> Result<Self, String> {
        let level = doc.level();
        let targets = crate::engine::loader::binding_targets(level)?;
        let mut owners = Vec::new();
        let mut owner = 0;
        let selected_source = selected.map(ObjectId::collection);
        for (collection, ids) in [
            ("props", level.prop_instance_ids()),
            ("doors", level.door_instance_ids()),
            ("ceiling_lights", level.light_instance_ids()),
            ("volumes", level.volume_instance_ids()),
            ("timers", level.timer_instance_ids()),
            (
                "logic_nodes",
                level
                    .logic_nodes
                    .iter()
                    .map(|node| node.id.clone())
                    .collect(),
            ),
            ("spawn_points", level.spawn_point_instance_ids()),
            (
                "spawn_templates",
                level
                    .spawn_templates
                    .iter()
                    .map(|point| point.id.clone())
                    .collect(),
            ),
            (
                "sound_emitters",
                level
                    .sound_emitters
                    .iter()
                    .map(|sound| sound.id.clone())
                    .collect(),
            ),
            ("effects", effect_ids(level)),
        ] {
            for (index, id) in ids.into_iter().enumerate() {
                let record = doc
                    .raw()
                    .get(collection)
                    .and_then(|entries| entries.get(index))
                    .ok_or_else(|| format!("Cannot resolve {id} in the current source."))?;
                if selected_source == Some((collection, index)) {
                    owner = owners.len();
                }
                owners.push(Owner {
                    collection,
                    index,
                    id,
                    bindings: records(record, "bindings"),
                    pending: record.get("editor_trigger_policy").cloned(),
                    offer_interaction: collection == "props"
                        && !record
                            .get("components")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .any(|component| {
                                component.get("component").and_then(Value::as_str)
                                    == Some("interactable")
                            }),
                    modified: false,
                });
            }
        }
        let section = if owners.is_empty() {
            Section::Sequences
        } else {
            Section::Binding
        };
        Ok(Self {
            base: doc.revision(),
            targets,
            owners,
            owner,
            section,
            binding: 0,
            sequences: records(doc.raw(), "sequences"),
            sequences_changed: false,
            sequence: 0,
            item: 0,
            page: 0,
            panel: Panel::Inspect,
            error: None,
            error_target: None,
        })
    }

    pub(in crate::editor) const fn wants_text(&self) -> bool {
        matches!(
            self.panel,
            Panel::Input {
                field: _,
                text: _,
                replace: _
            }
        )
    }

    pub(in crate::editor) fn target(&self, command: Command) -> Option<String> {
        let owner = if self.section.sequence() {
            self.sequences
                .get(self.sequence)
                .and_then(|sequence| sequence.get("id"))
                .and_then(Value::as_str)
                .unwrap_or("new")
        } else {
            self.source().map_or("level", |owner| owner.id.as_str())
        };
        let parent = self.parent();
        let section = self.section.title();
        let index = self.index();
        match command {
            Command::Section(page) => Some(page.title().into()),
            Command::Select(row) => Some(format!("{owner}/{parent}/{section}/{row}")),
            Command::Field(field) | Command::Clear(field) => Some(format!(
                "{owner}/{parent}/{section}/{index}{}",
                fields::for_record(self).get(field)?.path
            )),
            Command::Choose(choice) => {
                let Panel::Choose {
                    title,
                    destination: _,
                    choices,
                    page: _,
                } = &self.panel
                else {
                    return None;
                };
                Some(format!(
                    "{owner}/{parent}/{section}/{index}/{title}/{}",
                    choices.get(choice)?.label
                ))
            }
            Command::Open
            | Command::Commit
            | Command::New
            | Command::Owner(_)
            | Command::Binding(_)
            | Command::Move(_)
            | Command::Delete
            | Command::Duplicate
            | Command::ChangeKind
            | Command::Add
            | Command::Page(_)
            | Command::Back => None,
            Command::ApplyInput => {
                let Panel::Input {
                    field,
                    text: _,
                    replace: _,
                } = &self.panel
                else {
                    return None;
                };
                Some(format!("{owner}/{parent}/{section}/{index}{}", field.path))
            }
        }
    }

    fn source(&self) -> Option<&Owner> {
        self.owners.get(self.owner)
    }

    fn logic_source(&self) -> bool {
        self.source()
            .is_some_and(|source| source.collection == "logic_nodes")
    }

    fn event_names(&self) -> Vec<&'static str> {
        use EventKindName as E;
        if self.logic_source() {
            return vec![E::ObjectState.name()];
        }
        let owner = self
            .source()
            .and_then(|source| self.targets.get(&source.id));
        let supports = |role| owner.is_some_and(|target| target.allows(role));
        let mut names = Vec::new();
        if supports(BindingRole::Interaction)
            || self.source().is_some_and(|source| source.offer_interaction)
        {
            names.push(E::Interact.name());
        }
        if supports(BindingRole::Volume) {
            names.extend([
                E::EnterVolume.name(),
                E::ExitVolume.name(),
                E::DwellVolume.name(),
            ]);
        }
        if supports(BindingRole::Animation) {
            names.push(E::AnimationComplete.name());
        }
        names.extend(
            [
                E::Timer,
                E::ObjectState,
                E::SequenceComplete,
                E::Spawn,
                E::AiState,
                E::Caught,
            ]
            .map(E::name),
        );
        names
    }

    fn parents(&self) -> &[Value] {
        if self.section.sequence() {
            &self.sequences
        } else {
            self.source().map_or(&[], |owner| owner.bindings.as_slice())
        }
    }

    const fn parent(&self) -> usize {
        if self.section.sequence() {
            self.sequence
        } else {
            self.binding
        }
    }

    fn rows(&self) -> &[Value] {
        self.section.child().map_or_else(
            || self.parents(),
            |key| {
                self.parents()
                    .get(self.parent())
                    .and_then(|record| record.get(key))
                    .and_then(Value::as_array)
                    .map_or(&[], Vec::as_slice)
            },
        )
    }

    fn rows_mut(&mut self) -> Result<&mut Vec<Value>, String> {
        let parent = self.parent();
        let parents = if self.section.sequence() {
            self.sequences_changed = true;
            &mut self.sequences
        } else {
            let owner = self
                .owners
                .get_mut(self.owner)
                .ok_or("Choose an event owner first.")?;
            owner.modified = true;
            &mut owner.bindings
        };
        if let Some(key) = self.section.child() {
            let record = parents
                .get_mut(parent)
                .ok_or("Create an event or sequence first.")?;
            objects::array_mut(record, key)
        } else {
            Ok(parents)
        }
    }

    const fn index(&self) -> usize {
        if self.section.child().is_some() {
            self.item
        } else {
            self.parent()
        }
    }

    fn current(&self) -> Option<&Value> {
        self.rows().get(self.index())
    }

    fn select(&mut self, position: usize) {
        let index = position.min(self.rows().len().saturating_sub(1));
        match self.section {
            Section::Binding => self.binding = index,
            Section::Sequences => self.sequence = index,
            Section::Conditions | Section::Actions | Section::Steps => self.item = index,
        }
        self.page = 0;
        self.panel = Panel::Inspect;
    }

    fn append(&mut self, value: Value) -> Result<(), String> {
        let limit = match self.section {
            Section::Binding => MAX_BINDINGS_PER_ENTITY,
            Section::Conditions => usize::MAX,
            Section::Actions => MAX_ACTIONS_PER_SOURCE,
            Section::Sequences => crate::engine::entities::sequences::MAX_LEVEL_SEQUENCES,
            Section::Steps => crate::engine::entities::sequences::MAX_SEQUENCE_STEPS,
        };
        let rows = self.rows_mut()?;
        let index = rows.len();
        if index >= limit {
            return Err(format!("This list is limited to {limit} entries."));
        }
        rows.push(value);
        self.select(index);
        Ok(())
    }

    fn create_parent(&mut self) -> Result<(), String> {
        self.item = 0;
        if self.section.sequence() {
            self.section = Section::Sequences;
            let id = (1..=self.sequences.len().saturating_add(1))
                .map(|index| format!("sequence_{index}"))
                .find(|id| {
                    !self
                        .sequences
                        .iter()
                        .any(|s| s.get("id").and_then(Value::as_str) == Some(id))
                })
                .ok_or("Choose a unique sequence ID.")?;
            self.append(json!({"id":id, "steps":[{"step":"wait","seconds":1}]}))
        } else {
            self.section = Section::Binding;
            let event = self
                .event_names()
                .first()
                .copied()
                .ok_or("Select an event source.")?;
            let mut binding = self
                .source()
                .filter(|source| source.bindings.is_empty())
                .and_then(|source| source.pending.clone())
                .unwrap_or_else(|| json!({}));
            let fields = binding
                .as_object_mut()
                .ok_or("Invalid pending trigger policy.")?;
            let _on = fields.entry("on").or_insert(json!(event));
            if self.logic_source() {
                let _output = fields.entry("key").or_insert(json!("on"));
            }
            drop(fields.insert("actions".into(), json!([])));
            self.append(binding)?;
            self.section = Section::Actions;
            self.pick_kind(true)
        }
    }

    fn collect_changes(&self, doc: &Document) -> Result<Value, String> {
        if doc.revision() != self.base {
            return Err("The map changed. Reopen Events before applying this draft.".into());
        }
        let mut raw = doc.raw().clone();
        let mut linked = references::Changes::default();
        for owner in self.owners.iter().filter(|owner| owner.modified) {
            let current = doc
                .raw()
                .get(owner.collection)
                .and_then(|records| records.get(owner.index))
                .and_then(|record| record.get("bindings"))
                .and_then(Value::as_array);
            if current.map_or(&[][..], Vec::as_slice) == owner.bindings {
                continue;
            }
            linked.compare(current.map_or(&[][..], Vec::as_slice), &owner.bindings);
            for binding in &owner.bindings {
                for action in binding
                    .get("actions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    doc.declare_transition(&mut raw, action)?;
                }
            }
            let object = raw
                .get_mut(owner.collection)
                .and_then(|array| array.get_mut(owner.index))
                .and_then(Value::as_object_mut)
                .ok_or("The event source no longer exists.")?;
            if owner.needs_interaction() {
                Document::enable_event_interaction(object)?;
            }
            if !owner.bindings.is_empty() || object.contains_key("bindings") {
                drop(object.insert("bindings".into(), Value::Array(owner.bindings.clone())));
            }
            if !owner.bindings.is_empty() {
                drop(object.remove("editor_trigger_policy"));
            }
        }
        if self.sequences_changed
            && doc
                .raw()
                .get("sequences")
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice)
                != self.sequences
        {
            linked.compare(
                doc.raw()
                    .get("sequences")
                    .and_then(Value::as_array)
                    .map_or(&[][..], Vec::as_slice),
                &self.sequences,
            );
            for sequence in &self.sequences {
                for action in sequence
                    .get("steps")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|step| step.get("action"))
                {
                    doc.declare_transition(&mut raw, action)?;
                }
            }
            if !self.sequences.is_empty() || raw.get("sequences").is_some() {
                objects::array_mut(&mut raw, "sequences")?.clone_from(&self.sequences);
            }
        }
        linked.validate_scripts(doc)?;
        objects::pin_referenced_ids(&mut raw, doc.level(), &linked.added())?;
        Ok(raw)
    }

    fn pick_kind(&mut self, append: bool) -> Result<(), String> {
        let choices = choices::kinds(self.section);
        let destination = if append {
            Assignment::Append
        } else {
            Assignment::Property(String::new())
        };
        self.pick(self.section.title(), destination, choices)
    }

    fn pick(
        &mut self,
        title: &str,
        destination: Assignment,
        choices: Vec<Pick>,
    ) -> Result<(), String> {
        if choices.is_empty() {
            return Err(format!(
                "{title} has no compatible entries in this project."
            ));
        }
        self.panel = Panel::Choose {
            title: title.to_owned(),
            destination,
            choices,
            page: 0,
        };
        Ok(())
    }

    fn assign(&mut self, path: &str, value: Option<Value>) -> Result<(), String> {
        let index = self.index();
        let record = self
            .rows_mut()?
            .get_mut(index)
            .ok_or("Choose a row first.")?;
        fields::assign(record, path, value)?;
        self.panel = Panel::Inspect;
        self.error = None;
        self.page = self
            .page
            .min(fields::for_record(self).len().saturating_sub(1) / ROWS);
        Ok(())
    }

    fn choose(&mut self, index: usize) -> Result<(), String> {
        let Panel::Choose {
            destination,
            choices,
            title: _,
            page: _,
        } = &self.panel
        else {
            return Err("Open a choice list first.".into());
        };
        let value = choices
            .get(index)
            .ok_or("That choice has changed.")?
            .value
            .clone();
        match destination {
            Assignment::Append => self.append(value),
            Assignment::Property(path) => self.assign(&path.clone(), Some(value)),
        }
    }

    fn edit(&mut self, app: &mut App, index: usize, clear: bool) -> Result<(), String> {
        let field = fields::for_record(self)
            .into_iter()
            .nth(index)
            .ok_or("Select an existing field.")?;
        if clear && field.optional {
            return self.assign(&field.path, None);
        }
        let current = self
            .current()
            .and_then(|record| record.pointer(&field.path));
        match &field.input {
            Input::Toggle => self.assign(
                &field.path,
                Some(Value::Bool(
                    !current.and_then(Value::as_bool).unwrap_or(false),
                )),
            ),
            Input::Pick(options) => {
                if let choices::Source::Handler(path) = options {
                    app.document
                        .as_mut()
                        .ok_or("Open a project first.")?
                        .open_script(path)?;
                }
                let entries = choices::values(app, self, options, &field.path)?;
                self.pick(&field.label, Assignment::Property(field.path), entries)
            }
            Input::Text | Input::Number | Input::Count | Input::Strings | Input::State => {
                let text = field.edit_text(current);
                self.panel = Panel::Input {
                    field,
                    text,
                    replace: true,
                };
                Ok(())
            }
        }
    }

    fn submit(&mut self) -> Result<(), String> {
        let Panel::Input {
            field,
            text,
            replace: _,
        } = &self.panel
        else {
            return Err("Select a field first.".into());
        };
        // Enter on an untouched field is a navigation gesture. Display text
        // cannot encode numeric source precision or omitted optional defaults.
        if *text
            == field.edit_text(
                self.current()
                    .and_then(|record| record.pointer(&field.path)),
            )
        {
            self.panel = Panel::Inspect;
            self.error = None;
            return Ok(());
        }
        let value = field.parse(text, self.current().ok_or("Choose a row first.")?)?;
        self.assign(&field.path.clone(), value)
    }

    fn change_page(&mut self, forward: bool) {
        if let Panel::Choose {
            choices,
            page,
            title: _,
            destination: _,
        } = &mut self.panel
        {
            *page = shift(*page, forward, choices.len().div_ceil(CHOICES));
        } else {
            self.page = shift(
                self.page,
                forward,
                fields::for_record(self).len().div_ceil(ROWS),
            );
        }
    }

    fn command(&mut self, app: &mut App, command: Command) -> Result<(), String> {
        self.error = None;
        let index = self.index();
        match command {
            Command::Open | Command::Commit => {
                return Err("This operation requires a project.".into());
            }
            Command::Owner(forward) => {
                self.owner = shift(self.owner, forward, self.owners.len());
                self.binding = 0;
                self.item = 0;
                self.page = 0;
            }
            Command::Binding(forward) => {
                let next = shift(self.parent(), forward, self.parents().len());
                if self.section.sequence() {
                    self.sequence = next;
                } else {
                    self.binding = next;
                }
                self.item = 0;
                self.page = 0;
            }
            Command::Section(section) => {
                self.section = section;
                self.item = 0;
                self.page = 0;
            }
            Command::New => self.create_parent()?,
            Command::Add => self.pick_kind(true)?,
            Command::Select(row) => self.select(row),
            Command::Move(forward) => {
                let next = shift(index, forward, self.rows().len());
                if next != index {
                    self.rows_mut()?.swap(index, next);
                    self.select(next);
                }
            }
            Command::Delete => {
                let rows = self.rows_mut()?;
                if index < rows.len() {
                    drop(rows.remove(index));
                }
                self.select(index);
            }
            Command::Duplicate => {
                let mut value = self.current().cloned().ok_or("Select an entry first.")?;
                if self.section == Section::Binding {
                    if let Some(record) = value.as_object_mut() {
                        drop(record.remove("id"));
                    }
                } else if self.section == Section::Sequences {
                    let name = value
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("sequence");
                    let copy = format!("{name}_copy");
                    drop(
                        value
                            .as_object_mut()
                            .ok_or("Invalid sequence.")?
                            .insert("id".into(), copy.into()),
                    );
                }
                self.append(value)?;
            }
            Command::ChangeKind => self.pick_kind(false)?,
            Command::Field(field) => self.edit(app, field, false)?,
            Command::Clear(field) => self.edit(app, field, true)?,
            Command::Choose(choice) => self.choose(choice)?,
            Command::Page(forward) => self.change_page(forward),
            Command::ApplyInput => self.submit()?,
            Command::Back => self.panel = Panel::Inspect,
        }
        Ok(())
    }
}

impl App {
    pub(in crate::editor) fn logic_action(&mut self, action: Action) -> Result<bool, String> {
        let Action::Logic(command) = action else {
            return Ok(false);
        };
        let doc = self.document.as_ref().ok_or("Open a project first.")?;
        if command == Command::Open {
            self.popup = Some(Popup::Logic(Box::new(Draft::new(doc, self.selected)?)));
            return Ok(true);
        }
        let Some(Popup::Logic(mut draft)) = self.popup.take() else {
            return Err("Open Events and actions first.".into());
        };
        let result = if command == Command::Commit {
            draft.collect_changes(doc).and_then(|raw| {
                self.check_focused_edit(&raw)?;
                let active = self.document.as_mut().ok_or("Open a project first.")?;
                let edit = active.prepare_candidate(raw)?;
                active.commit_candidate(edit)
            })
        } else {
            draft.command(self, command)
        };
        if let Err(error) = result {
            draft.reject(command, error, &mut self.ui_focus);
        } else if command == Command::Commit {
            self.changed();
            self.status = "Applied events and sequences in one undo step.".into();
            return Ok(true);
        }
        self.popup = Some(Popup::Logic(draft));
        Ok(true)
    }

    pub(in crate::editor) fn logic_event(&mut self, event: &Event) -> bool {
        let Some(Popup::Logic(draft)) = &mut self.popup else {
            return false;
        };
        let Panel::Input {
            text,
            replace,
            field: _,
        } = &mut draft.panel
        else {
            return false;
        };
        if let Event::TextInput {
            text: typed,
            timestamp: _,
            window_id: _,
        } = event
        {
            if std::mem::take(replace) {
                text.clear();
            }
            if text.len().saturating_add(typed.len())
                <= usize::try_from(crate::engine::level::MAX_LEVEL_JSON_BYTES).unwrap_or(usize::MAX)
            {
                text.push_str(typed);
            }
            draft.error = None;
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
            } else if matches!(*key, Keycode::Return | Keycode::KpEnter) {
                if let Err(problem) = draft.submit() {
                    draft.reject(Command::ApplyInput, problem, &mut self.ui_focus);
                }
            } else if *key == Keycode::Backspace {
                if std::mem::take(replace) {
                    text.clear();
                } else {
                    let _removed = text.pop();
                }
                draft.error = None;
            } else if *key == Keycode::A
                && keymod.intersects(Mod::LCTRLMOD | Mod::RCTRLMOD | Mod::LGUIMOD | Mod::RGUIMOD)
            {
                *replace = true;
            }
            return true;
        }
        false
    }
}
