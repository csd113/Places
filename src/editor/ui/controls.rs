//! The control namespace is independent of coordinates, caption text and focus.
//! Repeated commands carry a separate object, catalog or field target.
mod names;
mod targets;
pub(in crate::editor) use targets::object_target;

use super::{Action, App, Hit};
use crate::editor::document::components::{Kind, Target};
use crate::editor::{
    Popup, actions::gameplay, authoring, tools::behavior, tools::cinematics, tools::flicker,
    tools::reuse, tools::templates,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Region {
    Toolbar,
    Tools,
    Inspector,
    Placement,
    Footer,
    Popup,
    Progress,
    Test,
}

impl Region {
    const fn key(self) -> &'static str {
        match self {
            Self::Toolbar => "toolbar",
            Self::Tools => "tools",
            Self::Inspector => "inspector",
            Self::Placement => "placement",
            Self::Footer => "footer",
            Self::Popup => "dialog",
            Self::Progress => "progress",
            Self::Test => "test",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct ControlId {
    pub action: Action,
    pub region: Region,
}

impl ControlId {
    pub(in crate::editor) const fn popup(action: Action) -> Self {
        Self {
            action,
            region: Region::Popup,
        }
    }

    pub(in crate::editor) fn key(self) -> String {
        format!("{}.{}", self.region.key(), self.action.command())
    }
}

pub(in crate::editor) struct FieldInfo {
    label: String,
    role: &'static str,
    value: String,
}

impl FieldInfo {
    pub(in crate::editor) fn new(
        label: impl Into<String>,
        role: &'static str,
        value: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            role,
            value: value.into(),
        }
    }
}

impl Hit {
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Disabled actions without a specialized precondition use the panel and selection context."
    )]
    pub(in crate::editor) fn reason(&self, app: &App) -> Option<&'static str> {
        if self.enabled {
            return None;
        }
        if let Some(reason) = self.review_reason(app) {
            return Some(reason);
        }
        let message = match self.action {
            Action::PropHunt(command) => command.unavailable(),
            Action::Reuse(command) => {
                let Some(Popup::Reuse(draft)) = &app.popup else {
                    return Some("Open Reuse tools first.");
                };
                return draft.unavailable(command);
            }
            Action::Page(false)
            | Action::CommandPage(false)
            | Action::ScriptPage(false)
            | Action::ComponentChoicePage(false)
            | Action::RoomPage(false)
            | Action::ProjectPage(false)
            | Action::ScenePage(false)
            | Action::OperationPage(false) => "Already on the first page.",
            Action::Page(true)
            | Action::CommandPage(true)
            | Action::ScriptPage(true)
            | Action::ComponentChoicePage(true)
            | Action::RoomPage(true)
            | Action::ProjectPage(true)
            | Action::ScenePage(true)
            | Action::OperationPage(true) => "Already on the last page.",
            Action::Asset(op) => app
                .asset_target(op)
                .err()
                .unwrap_or("Choose a compatible asset."),
            Action::Cancel if app.compile.is_some() => "Cancellation is already in progress.",
            Action::Capture => "Start Places Editor with --capture-dir to enable F12 captures.",
            Action::Undo => "No earlier change to undo.",
            Action::Redo => "No later change to redo.",
            Action::New
            | Action::Open
            | Action::Build
            | Action::Project
            | Action::ProjectMembers
            | Action::Save
            | Action::Play
            | Action::PlayOptions
                if app.compile.is_some() =>
            {
                "Wait for the current operation or cancel it."
            }
            _ if app.document.is_none() => "Create or open a map first.",
            Action::ProjectSelect(_) => "This level is already open.",
            Action::ThumbnailRemove => "There is no thumbnail on this member.",
            Action::PlayExport | Action::ExportFolder => {
                "Build this map or export the complete project first."
            }
            Action::PerimeterWalls => "Select at least one visible, unlocked room.",
            Action::PreviewQuality => "Wait for the current preview or build to finish.",
            Action::Select(_) | Action::Lock => "Choose a visible, unlocked object in Layers.",
            Action::Materials => "Select a surface that accepts a material.",
            Action::ApplyPlacement => "Complete the placement draft first.",
            Action::ProjectCheck => "Finish the active operation before saving and checking.",
            Action::ScriptLink if app.selected.is_some_and(|id| !app.editable(id)) => {
                "Show and unlock the event owner before linking."
            }
            Action::ScriptLink => "Choose a prop, door, trigger, fixture or sound and its event.",
            Action::GameSetting(
                crate::editor::document::GameplaySetting::AudioNear
                | crate::editor::document::GameplaySetting::AudioFar,
            ) => "Select an installed sound cue before editing its range.",
            Action::Transform | Action::Gameplay | Action::Delete | Action::Duplicate => {
                "Select a visible, unlocked object to edit it."
            }
            Action::MountSurface => "Choose a visible, unlocked prop or light to mount.",
            Action::ProjectField(crate::editor::projects::Field::Export)
                if app.package_session.is_some() =>
            {
                "Recover an editable project before exporting editable sources."
            }
            Action::Physical(command) => command.unavailable(app),
            Action::Components(page)
                if matches!(page.section, super::components::Section::Component(_)) =>
            {
                "Use Add beside this component to enable its controls."
            }
            Action::Components(page) if page.section == super::components::Section::State => {
                super::components::choices::state_blocked(app)
                    .unwrap_or("Choose a prop, door or spawn point.")
            }
            Action::Components(page) if page.section.requires_selection() => {
                "Select an object that supports this section."
            }
            _ if app.selected.is_some_and(|id| !app.editable(id)) => {
                "Show and unlock the selection in Layers."
            }
            _ if app.compile.is_some() => "Wait for the current operation or cancel it.",
            _ if app.selected.is_none() => "Select a compatible object in the scene.",
            _ => "Unavailable for the current selection or tool.",
        };
        Some(message)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Review panels own a small subset of commands with task-specific prerequisites."
    )]
    fn review_reason(&self, app: &App) -> Option<&'static str> {
        Some(match self.action {
            Action::EmitterReset => {
                if app
                    .document
                    .as_ref()
                    .zip(app.selected)
                    .and_then(|(doc, id)| doc.component_object(id))
                    .and_then(|object| object.get("attenuation"))
                    .is_some_and(serde_json::Value::is_array)
                {
                    "Choose an installed cue before using its range."
                } else {
                    "This emitter already uses its cue's near and far distances."
                }
            }
            Action::ComponentApply => "Choose a listed value before applying this field.",
            Action::ComponentAdd(kind) | Action::ComponentRemove(kind) => {
                super::components::choices::blocked(
                    app,
                    kind,
                    matches!(self.action, Action::ComponentRemove(_)),
                )
                .unwrap_or("Choose a compatible component owner.")
            }
            Action::ComponentVariant(command) => {
                use crate::editor::document::components::VariantCommand;
                match command {
                    VariantCommand::Add => "Add a material controller first.",
                    VariantCommand::Move(_, false) => "This variant is first.",
                    VariantCommand::Move(_, true) => "This variant is last.",
                    VariantCommand::Remove(_) => {
                        "Keep one variant and change the initial choice before removing it."
                    }
                }
            }
            Action::StateAdd => {
                super::components::choices::state_blocked(app).unwrap_or("Select a state owner.")
            }
            Action::Components(page) if matches!(app.popup,Some(Popup::Components{page:active}) if active.section == page.section) => {
                if page.offset == 0 {
                    "Already on the first page."
                } else {
                    "Already on the last page."
                }
            }
            Action::CancelNavigation | Action::CancelSafety => {
                "Cancellation is already in progress."
            }
            Action::NavAgent(_) if app.navigation.is_current() => {
                "There is only one navigation body to inspect."
            }
            Action::NavUseAgent if app.navigation.is_current() => {
                "Choose a placed agent with a start position or pick a start."
            }
            Action::NavAgent(_)
            | Action::NavPick(_)
            | Action::NavUseAgent
            | Action::NavCoverage
            | Action::NavAllFloors
            | Action::NavSlice(_)
            | Action::NavClear => {
                if app.navigation.is_baking() {
                    "Wait for navigation to finish preparing."
                } else {
                    "Prepare navigation for the current map first."
                }
            }
            Action::PreviewGroup => "Choose one or more fixes for the group first.",
            Action::ApplyFix => "Wait for the correction preview to finish loading.",
            Action::IgnoredFindings => "No ignored findings have been saved.",
            Action::Finding(false) => "This is the first finding.",
            Action::Finding(true) => "This is the last finding.",
            Action::BuildLevel(_) if app.package_session.is_some() => {
                "Use Update to publish all levels in the opened package."
            }
            Action::BuildLevel(_) => "This level and its published output are already current.",
            _ => return None,
        })
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "The default role for a visible command is an ordinary button."
    )]
    fn role(&self) -> &'static str {
        match self.action {
            Action::CommandSearch
            | Action::BrowserSearch
            | Action::SceneSearch
            | Action::ProjectFilter
                if self.id.region != Region::Tools || self.action == Action::BrowserSearch =>
            {
                "search"
            }
            Action::ProjectInput => "text",
            Action::DockChoose(_)
            | Action::ChooseAsset(_)
            | Action::GameChoose(_, _)
            | Action::ComponentChoose(_)
            | Action::Select(_)
            | Action::ProjectSelect(_)
            | Action::ScriptOpen(_)
            | Action::TrimFinish(_) => "option",
            Action::DockTab(_) | Action::DockCatalog(_) => "tab",
            Action::Author(authoring::Command::Cycle(_)) | Action::EmitterClock => "choice",
            Action::Behavior(behavior::Command::Field(_)) => "field",
            Action::Field(_) | Action::TransformField(_) => "number",
            Action::GameSetting(setting) if gameplay::number_field(setting).is_some() => "number",
            Action::Mode
            | Action::Grid
            | Action::Snap
            | Action::Lock
            | Action::Layer(_)
            | Action::ChainWalls
            | Action::EnvironmentPreview
            | Action::MapSaving
            | Action::MapCrosshair
            | Action::GameSetting(_) => "toggle",
            Action::ComponentField(field) => match field.kind {
                Kind::Number | Kind::WholeNumber => "number",
                Kind::Bool => "toggle",
                Kind::Choice(_) | Kind::InstanceIds | Kind::State => "choice",
                Kind::Text
                    if field.target == Target::Defaults
                        || matches!(
                            (field.target, field.key),
                            (Target::Component("audio"), "sound")
                                | (
                                    Target::Component("carry"),
                                    "item" | "socket" | "idle_clip" | "walk_clip"
                                )
                                | (Target::Component("glow"), "socket")
                                | (Target::Component("animation"), "clip")
                                | (Target::Component("ai"), "move_clip" | "idle_clip")
                                | (Target::Component("material"), "current")
                        ) =>
                {
                    "choice"
                }
                Kind::Text | Kind::Vector => "text",
            },
            _ => "button",
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only editable fields, choices and switches expose a separate value."
    )]
    fn value(&self, app: &App) -> Option<String> {
        match self.action {
            Action::Field(index) | Action::Nudge(index, _) => {
                app.field(index).ok().map(|n| n.to_string())
            }
            Action::GameSetting(setting) => gameplay::number_field(setting)
                .and_then(|index| app.field(index).ok())
                .map(|n| n.to_string())
                .or_else(|| Some(self.label.clone())),
            Action::EmitterClock => {
                let crate::editor::ObjectId::Audio(index) = app.selected? else {
                    return None;
                };
                let clock = app
                    .document
                    .as_ref()?
                    .level()
                    .sound_emitters
                    .get(index)?
                    .time_domain;
                Some(
                    match clock {
                        crate::engine::audio::TimeDomain::World => "world",
                        crate::engine::audio::TimeDomain::Real => "real",
                    }
                    .into(),
                )
            }
            Action::ProjectInput => match &app.popup {
                Some(Popup::ProjectText {
                    value,
                    field: _,
                    error: _,
                }) => Some(value.clone()),
                _ => None,
            },
            Action::CommandSearch => Some(app.dock.commands.query.clone()),
            Action::ProjectFilter => match &app.popup {
                Some(Popup::ProjectMembers(picker)) => Some(picker.query.clone()),
                _ => None,
            },
            Action::SceneSearch => match &app.popup {
                Some(Popup::SceneSearch(query)) => Some(query.clone()),
                _ => None,
            },
            Action::BrowserSearch => Some(app.catalog_filter().query.clone()),
            Action::BrowserTheme => Some(app.browser_theme_label().into()),
            Action::Grid => Some(app.view.grid.to_string()),
            Action::Snap => Some(app.view.snap.to_string()),
            Action::Step => Some(app.step.to_string()),
            Action::EnvironmentPreview => Some(app.viewport.environment_preview().to_string()),
            Action::Mode => Some(self.label.clone()),
            Action::TransformField(index) => {
                let Some(Popup::Transform(draft)) = &app.popup else {
                    return None;
                };
                draft.fields.get(index).cloned()
            }
            Action::ComponentField(field) => app
                .component_field_value(app.document.as_ref()?, field)
                .ok()
                .map(|value| crate::editor::actions::components::plain_value(&value)),
            _ => super::inspector::asset_value(app, self.action).map(|(_, asset)| asset.to_owned()),
        }
    }

    fn specialist_field(&self, app: &App) -> Option<FieldInfo> {
        match (self.action, app.popup.as_ref()?) {
            (
                Action::Author(authoring::Command::Field(i) | authoring::Command::Cycle(i)),
                Popup::AuthoringForm(draft),
            ) => draft.control_info(i),
            (Action::Author(authoring::Command::Frosting), Popup::AuthoringForm(draft)) => {
                Some(draft.frosting_control())
            }
            (Action::Template(templates::Command::Field(i)), Popup::Template) => {
                app.template.as_ref()?.field_info(i)
            }
            (Action::Flicker(flicker::Command::Field(i)), Popup::Flicker) => {
                app.flicker.as_ref()?.field_info(i)
            }
            (Action::Reuse(reuse::Command::Field(i)), Popup::Reuse(draft)) => draft.field_info(i),
            (Action::Cinematic(cinematics::Command::Field(i)), Popup::Cinematics) => {
                app.cinematics.as_ref()?.field_info(i)
            }
            (Action::Behavior(behavior::Command::Field(i)), Popup::Behavior) => {
                app.behavior.as_ref()?.field_info(i)
            }
            (Action::Logic(command), Popup::Logic(draft)) => draft.field_info(command, &self.label),
            (Action::Spawn(command), Popup::Spawns(draft)) => draft.field_info(command),
            (Action::Physical(command), Popup::Physical(draft)) => {
                draft.field_info(command, &self.label)
            }
            (Action::PropHunt(command), Popup::PropHunt(panel)) => {
                panel.field_info(command, app.document.as_ref()?.level(), &self.label)
            }
            _ => None,
        }
    }

    pub(in crate::editor) fn describe(&self, app: &App) -> serde_json::Value {
        let field = self.specialist_field(app);
        let display = field
            .as_ref()
            .map_or_else(|| self.display_name(app), |info| info.label.as_str());
        let picker = app
            .component_selection
            .picker
            .as_ref()
            .filter(|picker| self.action == Action::ComponentField(picker.field));
        serde_json::json!({
            "id": self.id.key(),
            "command": self.action.command(),
            "action": self.action.command(),
            "target": self.target(app),
            "label": if picker.is_some() { "Filter options" } else { display },
            "role": if picker.is_some() { "search" } else { field.as_ref().map_or_else(|| self.role(), |info| info.role) },
            "value": picker.map_or_else(|| field.as_ref().map(|info| info.value.clone()).or_else(|| self.value(app)), |filter| Some(filter.query.clone())),
            "unit": unit(display),
            "enabled": self.enabled,
            "reason": self.reason(app),
            "bounds": self.rect,
            "center": self.center(),
            "focus": Some(self.id) == app.ui_focus,
            "shortcut": self.action.shortcut(),
        })
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Most controls already paint a full caption. Only unlabeled or value-only fields need expansion."
    )]
    fn display_name<'a>(&'a self, app: &'a App) -> &'a str {
        match self.action {
            Action::Field(i) | Action::Nudge(i, _) => app.field_label(i),
            Action::TransformField(i) => app.field_label(match i {
                7 => 11,
                8 => 12,
                _ => i,
            }),
            Action::ComponentField(field) => field.label,
            Action::GameSetting(setting) => {
                gameplay::number_field(setting).map_or(&self.label, |index| app.field_label(index))
            }
            Action::CommandSearch => "Search commands",
            Action::BrowserSearch => "Search catalog",
            Action::ProjectFilter => "Find levels by name or ID",
            Action::SceneSearch => "Find scene objects",
            Action::Step => "Snap step (m)",
            Action::ProjectInput
                if let Some(Popup::ProjectText {
                    field,
                    value: _,
                    error: _,
                }) = &app.popup =>
            {
                field.label()
            }
            _ if self.label.is_empty() => self.action.command(),
            _ => &self.label,
        }
    }
}

pub(in crate::editor) fn unit(label: &str) -> Option<&'static str> {
    label
        .split(" / ")
        .find_map(|part| unit_suffix(part).or_else(|| unit_suffix(part.split_once(" (")?.0)))
}

fn unit_suffix(label: &str) -> Option<&'static str> {
    let name = label
        .strip_suffix(" X")
        .or_else(|| label.strip_suffix(" Y"))
        .or_else(|| label.strip_suffix(" Z"))
        .unwrap_or(label);
    if name.ends_with("(%)") {
        Some("%")
    } else if name.ends_with("(degrees)")
        || name.ends_with("(deg)")
        || name.ends_with(" degrees")
        || name.ends_with(" deg")
    {
        Some("deg")
    } else if name.ends_with(" deg/s")
        || name.ends_with("(deg/s)")
        || name.ends_with(" degrees per second")
    {
        Some("deg/s")
    } else if name.ends_with(" Hz") || name.ends_with("(Hz)") {
        Some("Hz")
    } else if name.ends_with("(m/s)") || name.ends_with(" m/s") {
        Some("m/s")
    } else if name.ends_with("(m3)") {
        Some("m3")
    } else if name.ends_with(" kg") || name.ends_with("(kg)") {
        Some("kg")
    } else if name.ends_with(" s") || name.ends_with("(s)") || name.ends_with(" seconds") {
        Some("s")
    } else if name.ends_with(" m")
        || name.ends_with("(m)")
        || name.ends_with("local m)")
        || name.ends_with(" metres")
    {
        Some("m")
    } else {
        None
    }
}
