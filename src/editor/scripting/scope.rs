//! Scope choices are independent declarations. A module is initialized once
//! per scene even when a shared and a local declaration overlap.

use crate::editor::App;
use crate::editor::actions::Popup;
use crate::editor::document::scripts::{Links, ScopeKind};
use crate::editor::document::{Document, EditRevision};
use crate::editor::ui::{self, Action, Hit, Paint};
use sdl3::event::Event;
use sdl3::keyboard::Keycode;
use sdl3::video::Window;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Command {
    Open,
    Browse(bool),
    Path,
    Choose(ScopeKind),
    Edit,
    Apply,
}

impl Command {
    pub(in crate::editor) const fn id(self) -> &'static str {
        match self {
            Self::Open => "scripts.scope",
            Self::Browse(true) => "scripts.scope-next",
            Self::Browse(false) => "scripts.scope-previous",
            Self::Path => "scripts.scope-path",
            Self::Choose(_) => "scripts.scope-choose",
            Self::Apply => "scripts.scope-apply",
            Self::Edit => "scripts.scope-edit",
        }
    }

    pub(in crate::editor) fn target(self, app: &App) -> Option<String> {
        match self {
            Self::Choose(kind) => Some(format!("{kind:?}")),
            Self::Edit => {
                if let Some(Popup::ScriptScope(scope)) = &app.popup {
                    Some(scope.path.clone())
                } else {
                    app.detached_problem().map(str::to_owned)
                }
            }
            Self::Open | Self::Path | Self::Browse(_) | Self::Apply => None,
        }
    }
}

pub(in crate::editor) struct Scope {
    revision: EditRevision,
    member: String,
    known: Vec<String>,
    path: String,
    links: Links,
    kind: ScopeKind,
    editing: bool,
    replace: bool,
    feedback: Option<String>,
}

impl Scope {
    fn new(doc: &Document, selected: Option<&str>) -> Self {
        let known = doc.known_modules();
        let path = selected
            .unwrap_or_else(|| {
                known
                    .iter()
                    .find(|name| doc.script_links(name).active())
                    .or_else(|| known.first())
                    .map_or("", String::as_str)
            })
            .to_owned();
        let links = doc.script_links(&path);
        Self {
            revision: doc.revision(),
            member: doc.level_title().to_owned(),
            known,
            path,
            links,
            kind: ScopeKind::Scene,
            editing: false,
            replace: false,
            feedback: None,
        }
    }

    pub(in crate::editor) fn context(&self) -> serde_json::Value {
        serde_json::json!({
            "kind":"script-scope", "target":self.path, "member":self.member, "revision":self.revision.sequence(),
            "scope":format!("{:?}", self.kind), "editing":self.editing, "error":self.feedback,
            "scene":self.links.has(ScopeKind::Scene), "project":self.links.has(ScopeKind::Project),
            "member_link":self.links.has(ScopeKind::Member),
        })
    }

    pub(in crate::editor) const fn wants_text(&self) -> bool {
        self.editing
    }

    fn execute(&mut self, command: Command, doc: &mut Document) -> Result<(), String> {
        if self.revision != doc.revision() {
            return Err("The project changed. Reopen module scope.".into());
        }
        self.editing = false;
        self.feedback = None;
        match command {
            Command::Browse(forward) => {
                let current = self.known.iter().position(|name| name == &self.path);
                let next = if forward {
                    current.map_or(0, |i| i.saturating_add(1))
                } else {
                    current.filter(|&i| i > 0).map_or_else(
                        || self.known.len().saturating_sub(1),
                        |i| i.saturating_sub(1),
                    )
                };
                self.path.clone_from(
                    self.known
                        .get(next)
                        .or_else(|| self.known.first())
                        .ok_or("No known script modules")?,
                );
            }
            Command::Path => {
                self.editing = true;
                self.replace = true;
            }
            Command::Choose(kind) => self.kind = kind,
            Command::Apply => {
                doc.change_script_link(&self.path, self.kind)?;
                self.revision = doc.revision();
                self.known = doc.known_modules();
            }
            Command::Open | Command::Edit => {}
        }
        self.links = doc.script_links(&self.path);
        Ok(())
    }

    fn insert(&mut self, text: &str) {
        let retained = if self.replace { 0 } else { self.path.len() };
        if retained.saturating_add(text.len()) > 240 || text.chars().any(char::is_control) {
            self.feedback =
                Some("Project paths allow at most 240 bytes without control characters.".into());
            return;
        }
        if self.replace {
            self.path.clear();
            self.replace = false;
        }
        self.path.push_str(text);
        self.feedback = None;
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only the focused project path consumes text and keyboard edits."
    )]
    pub(super) fn event(
        &mut self,
        event: &Event,
        window: &Window,
        document: Option<&Document>,
    ) -> bool {
        if !self.editing {
            return false;
        }
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } => self.insert(text),
            Event::KeyDown {
                keycode: Some(key),
                keymod,
                timestamp: _,
                window_id: _,
                scancode: _,
                repeat: _,
                which: _,
                raw: _,
            } => {
                let shortcut = crate::editor::input::command(*keymod);
                match *key {
                    Keycode::A if shortcut => self.replace = true,
                    Keycode::V if shortcut => match window.subsystem().clipboard().clipboard_text()
                    {
                        Ok(text) => self.insert(text.trim()),
                        Err(error) => self.feedback = Some(error.to_string()),
                    },
                    Keycode::Delete | Keycode::Backspace => {
                        if self.replace {
                            self.path.clear();
                            self.replace = false;
                        } else {
                            let _last = self.path.pop();
                        }
                        self.feedback = None;
                    }
                    Keycode::Escape => return false,
                    Keycode::Tab | Keycode::KpEnter | Keycode::Return => {
                        self.editing = false;
                        self.links = document
                            .map_or_else(Links::default, |doc| doc.script_links(&self.path));
                        return *key != Keycode::Tab;
                    }
                    _ => {}
                }
            }
            _ => return false,
        }
        true
    }
}

impl App {
    fn edit_scope_source(&mut self) -> Result<(), String> {
        let path = if let Some(Popup::ScriptScope(scope)) = &self.popup {
            let doc = self.document.as_ref().ok_or("Open a project first")?;
            if scope.revision != doc.revision() {
                return Err("The project changed. Reopen module scope.".into());
            }
            if scope.editing || scope.path.is_empty() {
                return Err("Finish entering the module path first.".into());
            }
            scope.path.clone()
        } else if matches!(self.popup, Some(Popup::ScriptDiagnostics)) {
            self.detached_problem()
                .ok_or("Check the detached module again.")?
                .to_owned()
        } else {
            return Err("Open script scope first".into());
        };
        self.open_script_path(path)
    }

    pub(super) fn script_scope(&mut self, command: Command) -> Result<(), String> {
        if command == Command::Edit {
            if let Err(problem) = self.edit_scope_source() {
                let Some(Popup::ScriptScope(scope)) = &mut self.popup else {
                    return Err(problem);
                };
                scope.feedback = Some(problem);
            }
            return Ok(());
        }
        let doc = self.document.as_mut().ok_or("Open a project first")?;
        if command == Command::Open {
            let selected = if let Some(Popup::ScriptEdit {
                path,
                cursor: _,
                scroll: _,
                all: _,
            }) = &self.popup
            {
                Some(path.as_str())
            } else {
                None
            };
            self.popup = Some(Popup::ScriptScope(Box::new(Scope::new(doc, selected))));
            return Ok(());
        }
        let Some(Popup::ScriptScope(scope)) = &mut self.popup else {
            return Err("Open script scope first".into());
        };
        if command == Command::Apply {
            if self.compile.is_some() {
                scope.feedback =
                    Some("Finish the current build before changing script scope.".into());
                return Ok(());
            }
            if scope.kind != ScopeKind::Scene
                && let Err(problem) = doc.validate_assets(&self.catalog)
            {
                scope.feedback = Some(problem);
                return Ok(());
            }
        }
        if let Err(problem) = scope.execute(command, doc) {
            scope.feedback = Some(problem);
        } else if command == Command::Apply {
            self.status = if scope.kind == ScopeKind::Scene {
                "Updated the scene link. Save to publish it. The module source is preserved."
            } else {
                "Saved project sources and module scope. The module source is preserved."
            }
            .into();
            self.clear_script_feedback();
            self.changed();
        }
        Ok(())
    }
}

pub(in crate::editor) fn draw(scope: &Scope, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    ui::rect(v, [26.0, 20.0, 428.0, 232.0], ui::PANEL);
    ui::text(v, "LUAU MODULE SCOPE", 36.0, 30.0, ui::ACCENT, 36);
    ui::text_px(v, &scope.member, 182.0, 30.0, ui::INK, 254.0);
    let action = Action::ScriptScope;
    let path = if scope.path.is_empty() {
        "scripts/name.luau"
    } else {
        &scope.path
    };
    ui::popup_button(
        v,
        hits,
        [36.0, 48.0, 408.0, 15.0],
        path,
        action(Command::Path),
    );
    if scope.editing {
        ui::rect(v, [36.0, 62.0, 408.0, 1.0], ui::ACCENT);
    }
    let known = !scope.known.is_empty();
    ui::button(
        v,
        hits,
        [36.0, 69.0, 70.0, 14.0],
        "< Previous",
        action(Command::Browse(false)),
        known,
    );
    ui::button(
        v,
        hits,
        [111.0, 69.0, 70.0, 14.0],
        "Next >",
        action(Command::Browse(true)),
        known,
    );
    ui::text_px(
        v,
        "Browse or type a path. Edit keeps links unchanged.",
        188.0,
        73.0,
        ui::MUTED,
        256.0,
    );
    for (x, kind, label) in [
        (36.0, ScopeKind::Scene, "Scene"),
        (174.0, ScopeKind::Member, "Member"),
        (312.0, ScopeKind::Project, "Project"),
    ] {
        let state = if scope.editing {
            "Editing"
        } else if scope.links.has(kind) {
            "Linked"
        } else {
            "Off"
        };
        ui::popup_button(
            v,
            hits,
            [x, 94.0, 132.0, 16.0],
            &format!("{label}  /  {state}"),
            action(Command::Choose(kind)),
        );
        if scope.kind == kind {
            ui::rect(v, [x, 109.0, 132.0, 1.0], ui::ACCENT);
        }
    }
    details(scope, v, hits);
}

fn details(scope: &Scope, v: &mut Paint<'_>, hits: &mut Vec<Hit>) {
    let description = match scope.kind {
        ScopeKind::Scene => {
            "Scene links live in this map. Apply once, then Undo or Save as needed."
        }
        ScopeKind::Member => {
            "Member links live in the project manifest and load for this map only."
        }
        ScopeKind::Project => {
            "Project links load for every map. Each member is checked before publication."
        }
    };
    ui::text_px(v, description, 36.0, 121.0, ui::INK, 407.0);
    ui::text_px(
        v,
        "A module runs once per map. Source edits affect every linked map.",
        36.0,
        135.0,
        ui::MUTED,
        407.0,
    );
    ui::text_px(
        v,
        "Detaching keeps the source. Remove dependent actions or controllers first.",
        36.0,
        149.0,
        ui::MUTED,
        407.0,
    );
    if let Some(problem) = &scope.feedback {
        crate::editor::operation_feedback::draw_field_error(v, problem, [36.0, 164.0], 84, 4);
    } else if scope.kind != ScopeKind::Scene {
        ui::text_px(
            v,
            "Save scope publishes all dirty sources in the open project.",
            36.0,
            173.0,
            ui::ACCENT,
            407.0,
        );
    }
    let apply = match (scope.kind, scope.links.has(scope.kind)) {
        (ScopeKind::Scene, true) => "Detach from scene",
        (ScopeKind::Scene, false) => "Link to scene",
        (ScopeKind::Member | ScopeKind::Project, true) => "Detach and save scope",
        (ScopeKind::Member | ScopeKind::Project, false) => "Link and save scope",
    };
    ui::button(
        v,
        hits,
        [36.0, 222.0, 159.0, 17.0],
        apply,
        Action::ScriptScope(Command::Apply),
        !scope.editing && !scope.path.is_empty(),
    );
    ui::button(
        v,
        hits,
        [198.0, 222.0, 80.0, 17.0],
        "Edit source",
        Action::ScriptScope(Command::Edit),
        !scope.editing && !scope.path.is_empty(),
    );
    ui::popup_button(
        v,
        hits,
        [281.0, 222.0, 81.0, 17.0],
        "Modules",
        Action::Scripts,
    );
    ui::popup_button(
        v,
        hits,
        [365.0, 222.0, 79.0, 17.0],
        "Close",
        Action::ClosePopup,
    );
}
