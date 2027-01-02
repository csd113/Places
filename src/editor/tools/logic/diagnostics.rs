//! Diagnostics point to real controls in the current draft. Validation
//! failures with no definite record or field retain the original message.
use super::{Command, Draft, Panel, ROWS, Section, Value, fields};
use crate::editor::ui::{Action, ControlId};

impl Draft {
    pub(in crate::editor) fn diagnostic(&self) -> Option<(&str, Option<Command>)> {
        Some((self.error.as_deref()?, self.error_target))
    }

    pub(super) fn reject(
        &mut self,
        command: Command,
        problem: String,
        focus: &mut Option<ControlId>,
    ) {
        let field = if let Panel::Input {
            field,
            text: _,
            replace,
        } = &mut self.panel
        {
            *replace = true;
            Some((Command::ApplyInput, field.label.clone()))
        } else if let Command::Field(index) | Command::Clear(index) = command {
            fields::for_record(self)
                .into_iter()
                .nth(index)
                .map(|field| (Command::Field(index), field.label))
        } else if command == Command::Commit {
            self.reveal(&problem)
        } else {
            None
        };
        self.error_target = field.as_ref().map(|(control, _)| *control);
        let message = if let Some((control, label)) = field {
            *focus = Some(ControlId::popup(Action::Logic(control)));
            format!("{} / {label} - {problem}", self.section.title())
        } else {
            problem
        };
        self.error = Some(message);
    }

    fn reveal(&mut self, problem: &str) -> Option<(Command, String)> {
        let located = self.reveal_record(problem);
        // Stale revisions, locks and unrelated project failures must not be
        // attributed to a convenient empty field on the current page.
        if !located && !problem.contains("handler") && !problem.contains("logic node") {
            return None;
        }
        if located
            && self.section.child().is_some()
            && self.rows().is_empty()
            && !self.parents().is_empty()
        {
            return Some((Command::Add, "Add".into()));
        }
        let row = self.current()?;
        let controls = fields::for_record(self);
        let index = controls
            .iter()
            .position(|field| {
                !field.optional
                    && row
                        .pointer(&field.path)
                        .and_then(Value::as_str)
                        .is_some_and(|value| value.trim().is_empty())
            })
            .or_else(|| {
                let detail = problem
                    .rsplit_once("`) ")
                    .map_or(problem, |(_, message)| message);
                let key = failed_key(detail)?;
                controls.iter().position(|field| field.path.ends_with(key))
            })?;
        let label = controls.get(index)?.label.clone();
        self.page = index / ROWS;
        Some((Command::Field(index), label))
    }

    fn reveal_record(&mut self, problem: &str) -> bool {
        if let Some(sequence) = position(problem, "Sequence ")
            && self.sequences.get(sequence).is_some()
        {
            self.sequence = sequence;
            let step = position(problem, " step ");
            self.section = if step.is_some() || problem.contains("declares no steps") {
                Section::Steps
            } else {
                Section::Sequences
            };
            self.select(step.unwrap_or(sequence));
        } else if let Some(binding) = position(problem, " binding ")
            && let Some(owner) = self.owners.iter().position(|entry| {
                entry.modified
                    && entry.bindings.get(binding).is_some()
                    && problem.contains(&format!("(`{}`) binding {binding}", entry.id))
            })
        {
            self.owner = owner;
            self.binding = binding;
            let action = position(problem, " action ");
            let condition = position(problem, " condition ");
            self.section = if action.is_some() || problem.contains("at least one action") {
                Section::Actions
            } else if condition.is_some() {
                Section::Conditions
            } else {
                Section::Binding
            };
            self.select(action.or(condition).unwrap_or(binding));
        } else {
            return false;
        }
        true
    }
}

fn position(message: &str, prefix: &str) -> Option<usize> {
    message
        .split_once(prefix)?
        .1
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn failed_key(problem: &str) -> Option<&'static str> {
    [
        ("cooldown_seconds", "/cooldown_seconds"),
        ("handler", "/handler"),
        ("module", "/script"),
        ("speed", "/speed"),
        ("timeout", "/timeout"),
        ("clip", "/clip"),
        ("variant", "/variant"),
        ("seconds", "/seconds"),
        ("state name", "/name"),
        ("logic node", "/target"),
        ("unknown sequence", "/sequence"),
        ("unknown spawn point", "/point"),
        ("unknown spawn template", "/template"),
        ("unknown spawn group", "/group"),
        ("target", "/target"),
        ("listens for", "/on"),
        ("duplicates", "/id"),
        ("well-formed identifier", "/id"),
    ]
    .into_iter()
    .find_map(|(word, key)| problem.contains(word).then_some(key))
}
