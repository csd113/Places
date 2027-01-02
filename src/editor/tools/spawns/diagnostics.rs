//! Preserve the draft on failure and reveal an addressable control when the
//! failed entity or input is known. Engine validation remains authoritative.
use super::{Command, Draft, Page, Panel, Value, id};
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
        let field = if let Panel::Edit {
            field,
            value: _,
            replace,
        } = &mut self.panel
        {
            *replace = true;
            Some((Command::Accept, field.label))
        } else if let Command::Field(index) | Command::Reset(index) = command {
            self.fields()
                .get(index)
                .map(|field| (Command::Field(index), field.label))
        } else if command == Command::Apply {
            self.reveal(&problem)
        } else {
            None
        };
        self.error_target = field.map(|(control, _)| control);
        let message = if let Some((control, label)) = field {
            *focus = Some(ControlId::popup(Action::Spawn(control)));
            format!("{} / {label} - {problem}", self.page.name())
        } else {
            problem
        };
        self.error = Some(message);
    }

    fn reveal(&mut self, problem: &str) -> Option<(Command, &'static str)> {
        let (page, entry, path) = self.address(problem)?;
        self.page = page;
        self.show(entry);
        self.fields()
            .into_iter()
            .enumerate()
            .find_map(|(index, field)| {
                (field.path == path).then_some((Command::Field(index), field.label))
            })
    }

    fn address(&self, problem: &str) -> Option<(Page, usize, &'static str)> {
        for page in [Page::Point, Page::Template, Page::Group] {
            let prefix = format!("Spawn {} ", page.name().to_lowercase());
            if let Some((_, details)) = problem.split_once(&prefix)
                && let Some(index) = details.split_whitespace().next()?.parse::<usize>().ok()
                && self.list(page).get(index).is_some()
            {
                let reason = details
                    .split_once("`) ")
                    .map_or(details, |(_, message)| message);
                let key =
                    if reason.contains("duplicates") || reason.contains("well-formed identifier") {
                        "/id"
                    } else if page == Page::Point && reason.contains("group") {
                        "/group"
                    } else if page == Page::Point && reason.contains("template") {
                        "/template"
                    } else if page == Page::Template && reason.contains("model") {
                        "/model"
                    } else if page == Page::Template && reason.contains("lifetime_seconds") {
                        "/lifetime_seconds"
                    } else if page == Page::Template && reason.contains("scale") {
                        "/scale"
                    } else {
                        continue;
                    };
                return Some((page, index, key));
            }
        }
        if self.encounter.is_empty() {
            return None;
        }
        if problem.contains("Encounter control") {
            return Some((Page::Encounter, 0, "/control"));
        }
        if problem.contains("companion_point") {
            return Some((Page::Encounter, 0, "/companion_point"));
        }
        if problem.contains("cannot use exclusive spawn groups") {
            let companion = self.encounter.first()?.get("companion_point")?.as_str()?;
            let index = self.points.iter().position(|point| {
                (id(point) == companion || point.get("zone").is_some_and(Value::is_object))
                    && self.groups.iter().any(|group| {
                        point.get("group").and_then(Value::as_str) == Some(id(group))
                            && group.get("at_most_one_active").and_then(Value::as_bool)
                                == Some(true)
                    })
            })?;
            return Some((Page::Point, index, "/group"));
        }
        None
    }
}
