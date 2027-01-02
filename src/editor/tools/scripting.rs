//! Focused native source sheet; source buffers survive sheet/level changes and
//! join the existing unsaved/save/build guard. No external editor is required.

mod scope;
pub(in crate::editor) use scope::{Command, Scope, draw};

use crate::editor::{App, actions::Popup, ui::Action};
use sdl3::event::Event;
use sdl3::keyboard::Keycode;
use sdl3::video::Window;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) struct BindingTarget {
    revision: crate::editor::document::EditRevision,
    owner: crate::editor::document::ObjectHandle,
    binding: usize,
    entry: Option<crate::editor::document::ObjectHandle>,
    event: crate::engine::level::EventKindName,
}

impl BindingTarget {
    pub(in crate::editor) fn capture(app: &App) -> Result<Self, String> {
        use crate::editor::document::ObjectId;
        let id = app.selected.ok_or("Select an event owner first")?;
        if !matches!(
            id,
            ObjectId::Prop(_)
                | ObjectId::Door(_)
                | ObjectId::Trigger(_)
                | ObjectId::Light(_)
                | ObjectId::Audio(_)
        ) {
            return Err(
                "Select a prop, door, trigger, fixture or sound before linking a handler".into(),
            );
        }
        if !app.editable(id) {
            return Err("Show and unlock the event owner before linking a handler".into());
        }
        let doc = app.document.as_ref().ok_or("Open a project first")?;
        let binding = app.selected_binding();
        let count = doc.binding_count(id);
        let (collection, index) = id.collection();
        if binding > count {
            return Err("Select the current event in Capabilities before linking".into());
        }
        let event = if binding == count {
            app.selected_event()
        } else {
            let value = doc
                .component_object(id)
                .and_then(|record| record.get("bindings"))
                .and_then(|rows| rows.get(binding))
                .and_then(|record| record.get("on"))
                .ok_or("The selected event no longer exists")?;
            serde_json::from_value(value.clone()).map_err(|error| error.to_string())?
        };
        Ok(Self {
            revision: doc.revision(),
            owner: doc.handle(id).ok_or("The event owner no longer exists")?,
            binding,
            entry: doc.binding_handle(collection, index, binding),
            event,
        })
    }

    pub(in crate::editor) fn label(self) -> String {
        format!(
            "{} event {}",
            self.event.name(),
            self.binding.saturating_add(1)
        )
    }
}

#[derive(PartialEq, Eq)]
pub(in crate::editor) enum CheckStatus {
    Unchecked,
    Valid,
    Error,
    DetachedError(String),
}

impl App {
    pub(in crate::editor) fn clear_script_feedback(&mut self) {
        self.script_status = CheckStatus::Unchecked;
        self.script_feedback.clear();
        self.dock.diagnostic_page = 0;
    }

    pub(in crate::editor) const fn script_error(&self) -> bool {
        matches!(
            self.script_status,
            CheckStatus::Error | CheckStatus::DetachedError(_)
        ) && !self.script_feedback.is_empty()
    }

    pub(in crate::editor) fn detached_problem(&self) -> Option<&str> {
        if let CheckStatus::DetachedError(path) = &self.script_status
            && !self.script_feedback.is_empty()
        {
            return Some(path);
        }
        None
    }

    fn open_script_at_problem(&mut self, index: usize) -> Result<(), String> {
        let path = self
            .document
            .as_ref()
            .ok_or("Open project first")?
            .script_paths()
            .get(index)
            .cloned()
            .ok_or("Missing script")?;
        self.open_script_path(path)
    }

    fn open_script_path(&mut self, path: String) -> Result<(), String> {
        let location = self
            .script_problem()
            .filter(|(name, _)| *name == path)
            .and_then(|(_, line)| line);
        let doc = self.document.as_mut().ok_or("Open project first")?;
        doc.open_scope_script(&path)?;
        let line = location.unwrap_or(1).saturating_sub(1);
        let text = doc.script_text(&path).unwrap_or_default();
        let cursor = text
            .split_inclusive('\n')
            .take(line)
            .map(str::len)
            .sum::<usize>();
        let scroll = text
            .get(..cursor)
            .unwrap_or_default()
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            .saturating_sub(5);
        self.popup = Some(Popup::ScriptEdit {
            path,
            cursor,
            scroll,
            all: false,
        });
        Ok(())
    }

    /// Resolve a diagnostic against the actual project list. Text supplied by a
    /// script cannot introduce another path into the source opener.
    pub(in crate::editor) fn script_problem(&self) -> Option<(&str, Option<usize>)> {
        if !self.script_error() {
            return None;
        }
        let message = self.script_feedback.as_str();
        let source = if let Some(path) = self.detached_problem() {
            path
        } else {
            let paths = self.document.as_ref()?.script_paths();
            let (at, path) = paths
                .iter()
                .filter_map(|name| message.find(name).map(|at| (at, name)))
                .min_by_key(|(at, path)| (*at, std::cmp::Reverse(path.len())))?;
            message.get(at..at.saturating_add(path.len()))?
        };
        let line = message.split(source).skip(1).find_map(|suffix| {
            let text = suffix
                .strip_prefix("\"]")
                .unwrap_or(suffix)
                .strip_prefix(':')?;
            text.split_once(':')?
                .0
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
        });
        Some((source, line))
    }

    fn check_current_script(&mut self) -> Result<(), String> {
        self.dock.diagnostic_page = 0;
        let doc = self.document.as_ref().ok_or("Open project first")?;
        let detached = if let Some(Popup::ScriptEdit {
            path,
            cursor: _,
            scroll: _,
            all: _,
        }) = &self.popup
            && !doc.script_links(path).active()
        {
            Some(path)
        } else {
            None
        };
        let result = detached.map_or_else(
            || doc.check_scripts(),
            |path| doc.check_detached_script(path),
        );
        if let Err(problem) = result {
            self.script_status = detached.map_or(CheckStatus::Error, |path| {
                CheckStatus::DetachedError(path.clone())
            });
            self.script_feedback = problem.chars().take(4096).collect();
            self.status =
                "Luau check failed. Review diagnostics, then return to the source module.".into();
            self.popup = Some(Popup::ScriptDiagnostics);
            return Ok(());
        }
        self.script_status = CheckStatus::Valid;
        self.script_feedback = detached.map_or_else(
            || "Luau initialization and linked export checks passed. Play exercises runtime arguments and effects.".into(),
            |path| format!("{path} passed a source-only check. Its links are unchanged."),
        );
        self.status = if detached.is_some() {
            "Source check passed. Open Link scope to connect it here."
        } else {
            "Luau initialization and exports passed. Play verifies handler behavior."
        }
        .into();
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "This focused dispatcher consumes only script sheet controls"
    )]
    pub(in crate::editor) fn script_action(&mut self, action: Action) -> Result<bool, String> {
        match action {
            Action::ScriptScope(command) => self.script_scope(command)?,
            Action::Scripts => self.popup = Some(Popup::Scripts),
            Action::ScriptNew => {
                if self.compile.is_some() {
                    return Err("Finish the build before adding scripts".into());
                }
                let path = self
                    .document
                    .as_mut()
                    .ok_or("Open project first")?
                    .create_script()?;
                self.popup = Some(Popup::ScriptEdit {
                    path,
                    cursor: 0,
                    scroll: 0,
                    all: false,
                });
                self.changed();
                self.status =
                    "Module staged for this scene. Check the draft, then Save to publish it."
                        .into();
            }
            Action::ScriptOpen(index) => self.open_script_at_problem(index)?,
            Action::ScriptDiagnostics => self.popup = Some(Popup::ScriptDiagnostics),
            Action::ScriptCheck => self.check_current_script()?,
            Action::ScriptLink => {
                let target = BindingTarget::capture(self)?;
                if let Some(Popup::ScriptEdit {
                    path,
                    cursor: _,
                    scroll: _,
                    all: _,
                }) = &self.popup
                {
                    let names = self
                        .document
                        .as_ref()
                        .ok_or("Open project first")?
                        .script_handlers(path)?;
                    if names.is_empty() {
                        return Err("No event handlers exported. Add a named Luau function to the returned table.".into());
                    }
                    self.popup = Some(Popup::ScriptHandlers {
                        target,
                        path: path.clone(),
                        names,
                        page: 0,
                    });
                }
            }
            Action::ScriptHandler(index) => self.link_script_handler(index)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn link_script_handler(&mut self, index: usize) -> Result<(), String> {
        if let Some(Popup::ScriptHandlers {
            target,
            path,
            names,
            page: _,
        }) = &self.popup
        {
            if BindingTarget::capture(self)? != *target {
                return Err("The event owner or binding changed. Choose the handler again.".into());
            }
            let binding = target.binding;
            let event = target.event;
            let doc = self.document.as_mut().ok_or("Open project first")?;
            let handler = names.get(index).ok_or("Missing handler")?;
            if !doc.script_handlers(path)?.contains(handler) {
                return Err(
                    "The handler changed. Open the module and choose another export.".into(),
                );
            }
            doc.add_binding_action(
                self.selected.ok_or("Select an event owner first")?,
                binding,
                event,
                serde_json::json!({"action":"run_script","script":path,"handler":handler}),
            )?;
            self.status = format!(
                "Linked {path} / {handler} to {} event {}.",
                event.name(),
                binding.saturating_add(1)
            );
            self.changed();
            self.popup = Some(Popup::Components {
                page: crate::editor::ui::components::Section::Actions.first(),
            });
        }
        Ok(())
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::too_many_lines,
        reason = "SDL source editing consumes text/navigation keys and leaves unrelated events to ordinary modal routing"
    )]
    pub(in crate::editor) fn script_event(&mut self, event: &Event, window: &Window) -> bool {
        if let Some(Popup::ScriptScope(scope)) = &mut self.popup {
            return scope.event(event, window, self.document.as_ref());
        }
        let Some(Popup::ScriptEdit {
            path,
            cursor,
            scroll,
            all,
        }) = &mut self.popup
        else {
            return false;
        };
        let Some(doc) = &mut self.document else {
            return false;
        };
        let Some(buffer) = doc.script_text(path) else {
            return false;
        };
        *cursor = buffer.floor_char_boundary((*cursor).min(buffer.len()));
        let before = (*cursor, *scroll, *all);
        let mut source = std::borrow::Cow::Borrowed(buffer);
        if let Event::KeyDown {
            keycode: Some(key),
            keymod,
            repeat: _,
            timestamp: _,
            window_id: _,
            scancode: _,
            which: _,
            raw: _,
        } = event
            && crate::editor::input::command(*keymod)
            && matches!(*key, Keycode::Z | Keycode::Y)
        {
            let redo = *key == Keycode::Y
                || keymod
                    .intersects(sdl3::keyboard::Mod::LSHIFTMOD | sdl3::keyboard::Mod::RSHIFTMOD);
            if doc.script_history(path, redo) {
                let restored = doc.script_text(path).unwrap_or_default();
                *cursor = restored.len();
                *scroll = restored.split('\n').count().saturating_sub(20);
                *all = false;
                self.changed();
                self.status = if redo {
                    "Redid script edit. Check this revision before playing."
                } else {
                    "Undid script edit. Check this revision before playing."
                }
                .into();
            }
            return true;
        }
        let mut insertion = None;
        let mut handled = true;
        let mut save = false;
        let mut check = false;
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } => insertion = Some(text.clone()),
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                repeat: _,
                timestamp: _,
                window_id: _,
                scancode: _,
                which: _,
                raw: _,
            } => {
                let command = crate::editor::input::command(*keymod);
                match *key {
                    Keycode::S if command => save = true,
                    Keycode::B if command => check = true,
                    Keycode::A if command => *all = true,
                    Keycode::C if command && *all => {
                        if let Err(problem) =
                            window.subsystem().clipboard().set_clipboard_text(&source)
                        {
                            self.status = problem.to_string();
                        }
                    }
                    Keycode::V if command => {
                        match window.subsystem().clipboard().clipboard_text() {
                            Ok(value) => insertion = Some(value),
                            Err(problem) => self.status = problem.to_string(),
                        }
                    }
                    Keycode::Return | Keycode::KpEnter => insertion = Some("\n".into()),
                    Keycode::Tab => insertion = Some("    ".into()),
                    Keycode::Backspace => {
                        if *all {
                            source.to_mut().clear();
                            *cursor = 0;
                            *all = false;
                        } else if let Some(previous) = source.get(..*cursor).and_then(|prefix| {
                            prefix.char_indices().next_back().map(|(index, _)| index)
                        }) {
                            drop(source.to_mut().drain(previous..*cursor));
                            *cursor = previous;
                        }
                    }
                    Keycode::Delete => {
                        if *all {
                            source.to_mut().clear();
                            *cursor = 0;
                            *all = false;
                        } else if let Some(next) = source.get(*cursor..).and_then(|suffix| {
                            suffix
                                .chars()
                                .next()
                                .map(|c| cursor.saturating_add(c.len_utf8()))
                        }) {
                            drop(source.to_mut().drain(*cursor..next));
                        }
                    }
                    Keycode::Left => {
                        *all = false;
                        *cursor = source
                            .get(..*cursor)
                            .and_then(|prefix| {
                                prefix.char_indices().next_back().map(|(index, _)| index)
                            })
                            .unwrap_or(0);
                    }
                    Keycode::Right => {
                        *all = false;
                        *cursor = source
                            .get(*cursor..)
                            .and_then(|suffix| {
                                suffix
                                    .chars()
                                    .next()
                                    .map(|c| cursor.saturating_add(c.len_utf8()))
                            })
                            .unwrap_or(source.len());
                    }
                    Keycode::Home => {
                        *all = false;
                        *cursor = source
                            .get(..*cursor)
                            .and_then(|prefix| {
                                prefix.rfind('\n').map(|index| index.saturating_add(1))
                            })
                            .unwrap_or(0);
                    }
                    Keycode::End => {
                        *all = false;
                        *cursor = source
                            .get(*cursor..)
                            .and_then(|suffix| {
                                suffix.find('\n').map(|index| cursor.saturating_add(index))
                            })
                            .unwrap_or(source.len());
                    }
                    Keycode::Up | Keycode::Down => {
                        *all = false;
                        *cursor = vertical_cursor(&source, *cursor, *key == Keycode::Down);
                    }
                    Keycode::Escape => handled = false,
                    _ => {}
                }
            }
            Event::MouseWheel {
                y,
                timestamp: _,
                window_id: _,
                which: _,
                x: _,
                direction: _,
                integer_x: _,
                integer_y: _,
                mouse_x: _,
                mouse_y: _,
            } => {
                *scroll = if *y > 0.0 {
                    scroll.saturating_sub(3)
                } else {
                    scroll
                        .saturating_add(3)
                        .min(source.lines().count().saturating_sub(20))
                };
            }
            _ => handled = false,
        }
        if let Some(value) = insertion {
            let normalized = value.replace('\r', "");
            let retained = if *all { 0 } else { source.len() };
            if retained.saturating_add(normalized.len()) <= 65_536 {
                if *all {
                    source.to_mut().clear();
                    *cursor = 0;
                    *all = false;
                }
                source.to_mut().insert_str(*cursor, &normalized);
                *cursor = cursor.saturating_add(normalized.len());
            } else {
                self.status = "Script exceeds 64 KiB; insertion refused".into();
            }
        }
        if handled {
            let line = source
                .get(..*cursor)
                .map_or(0, |prefix| prefix.bytes().filter(|c| *c == b'\n').count());
            if !matches!(
                event,
                Event::MouseWheel {
                    y: _,
                    timestamp: _,
                    window_id: _,
                    which: _,
                    x: _,
                    direction: _,
                    integer_x: _,
                    integer_y: _,
                    mouse_x: _,
                    mouse_y: _
                }
            ) {
                if line < *scroll {
                    *scroll = line;
                } else if line >= scroll.saturating_add(20) {
                    *scroll = line.saturating_sub(19);
                }
            }
            if let std::borrow::Cow::Owned(text) = source
                && text != buffer
            {
                if let Err(problem) = doc.set_script_text(path, text) {
                    (*cursor, *scroll, *all) = before;
                    self.status = problem;
                    return true;
                }
                self.changed();
                self.status = "Source changed. Check this buffer with Cmd/Ctrl B.".into();
            }
            if save {
                let saved = self.save();
                self.report(saved);
            }
            if check {
                let checked = self.script_action(Action::ScriptCheck).map(|_| ());
                self.report(checked);
            }
        }
        handled
    }
}

fn vertical_cursor(source: &str, cursor: usize, down: bool) -> usize {
    let prefix = source.get(..cursor).unwrap_or_default();
    let start = prefix.rfind('\n').map_or(0, |i| i.saturating_add(1));
    let column = source
        .get(start..cursor)
        .unwrap_or_default()
        .chars()
        .count();
    let next = if down {
        source
            .get(cursor..)
            .and_then(|tail| tail.find('\n'))
            .map(|i| cursor.saturating_add(i).saturating_add(1))
    } else {
        source
            .get(..start.saturating_sub(1))
            .map(|before| before.rfind('\n').map_or(0, |i| i.saturating_add(1)))
    };
    next.map_or(cursor, |offset| {
        source
            .get(offset..)
            .unwrap_or_default()
            .split('\n')
            .next()
            .unwrap_or_default()
            .char_indices()
            .nth(column)
            .map_or_else(
                || {
                    offset.saturating_add(
                        source
                            .get(offset..)
                            .unwrap_or_default()
                            .split('\n')
                            .next()
                            .unwrap_or_default()
                            .len(),
                    )
                },
                |(i, _)| offset.saturating_add(i),
            )
    })
}
