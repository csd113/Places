//! Capability form state, typed entry, and selected-event routing.

use sdl3::event::Event;
use sdl3::keyboard::Keycode;

use crate::editor::App;
use crate::editor::actions::Popup;
use crate::editor::document::components::{Capability, Field, Kind};
use crate::editor::document::{EditRevision, ObjectHandle, ObjectId};
use crate::editor::ui::components::{
    Page, Section,
    choices::{self, Picker},
};
use crate::editor::ui::{Action, ControlId};
use crate::engine::level::EventKindName;

pub(in crate::editor) struct Selection {
    object: Option<ObjectHandle>,
    revision: Option<EditRevision>,
    pub picker: Option<Picker>,
    state_kind: Option<StateInput>,
    pub binding: usize,
    pub event: EventKindName,
    pub page: Page,
}
impl Default for Selection {
    fn default() -> Self {
        Self {
            object: None,
            revision: None,
            picker: None,
            state_kind: None,
            binding: 0,
            event: EventKindName::Interact,
            page: Section::Hub.first(),
        }
    }
}
impl App {
    fn component_owner(&self) -> Option<ObjectHandle> {
        self.document.as_ref()?.handle(self.selected?)
    }

    pub(in crate::editor) fn selected_binding(&self) -> usize {
        if self.component_selection.object == self.component_owner() {
            self.component_selection.binding
        } else {
            0
        }
    }

    pub(in crate::editor) fn selected_event(&self) -> EventKindName {
        if self.component_selection.object == self.component_owner() {
            self.component_selection.event
        } else if matches!(self.selected, Some(ObjectId::Trigger(_))) {
            EventKindName::EnterVolume
        } else {
            EventKindName::Interact
        }
    }

    fn select_component_binding(&mut self) {
        let count = self
            .document
            .as_ref()
            .zip(self.selected)
            .map_or(0, |(doc, id)| doc.binding_count(id));
        let owner = self.component_owner();
        if self.component_selection.object != owner {
            self.component_selection = Selection {
                object: owner,
                event: if matches!(self.selected, Some(ObjectId::Trigger(_))) {
                    EventKindName::EnterVolume
                } else {
                    EventKindName::Interact
                },
                ..Selection::default()
            };
        }
        self.component_selection.binding = self.component_selection.binding.min(count);
        let on = self
            .document
            .as_ref()
            .zip(self.selected)
            .and_then(|(doc, id)| doc.component_object(id))
            .and_then(|object| object.get("bindings"))
            .and_then(|bindings| bindings.get(self.component_selection.binding))
            .and_then(|binding| binding.get("on"))
            .cloned();
        self.component_selection.event = on
            .and_then(|value| serde_json::from_value(value).ok())
            .unwrap_or(self.component_selection.event);
    }

    pub(in crate::editor) fn component_action(&mut self, action: Action) -> Result<bool, String> {
        if let Action::Components(page) = action {
            if !page.section.supports(self.selected) {
                return Err("Select a compatible object before editing this section.".into());
            }
            if page.section.requires_selection()
                && self.selected.is_some_and(|id| !self.editable(id))
            {
                return Err("Show and unlock the selection in Layers before editing.".into());
            }
            self.select_component_binding();
            self.component_selection.state_kind = None;
            self.show_component_page(page);
            return Ok(true);
        }
        if let Some(picker) = &mut self.component_selection.picker {
            let field = picker.field;
            if let Action::ComponentChoose(index) = action {
                picker.choose(index)?;
            } else if let Action::ComponentChoicePage(forward) = action {
                picker.change_page(forward);
                self.ui_focus = Some(ControlId::popup(Action::ComponentField(field)));
            } else if action == Action::ComponentApply {
                if let Err(message) = self.commit_choice()
                    && let Some(active) = &mut self.component_selection.picker
                {
                    active.error = Some(message);
                }
            } else if action != Action::ComponentField(field) {
                return Err("Finish or cancel the field selection first.".into());
            }
            return Ok(true);
        }
        if let Action::ComponentField(field) = action {
            self.open_component_field(field)?;
            return Ok(true);
        }
        if action == Action::ComponentApply {
            self.apply_component_text();
            return Ok(true);
        }
        let id = self
            .selected
            .ok_or("Select an object to edit this component.")?;
        if !self.editable(id) {
            return Err("Show and unlock the selection in Layers before editing.".into());
        }
        if self.component_state_action(action, id)? {
            return Ok(true);
        }
        self.component_object_action(action, id)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only capability actions on a selected owner reach this object dispatcher."
    )]
    fn component_object_action(&mut self, action: Action, id: ObjectId) -> Result<bool, String> {
        match action {
            Action::BindingSelect(forward) => {
                self.select_component_binding();
                let count = self
                    .document
                    .as_ref()
                    .ok_or("Open a project")?
                    .binding_count(id);
                self.component_selection.binding = if forward {
                    self.component_selection
                        .binding
                        .saturating_add(1)
                        .min(count.saturating_sub(1))
                } else {
                    self.component_selection.binding.saturating_sub(1)
                };
                self.select_component_binding();
            }
            Action::BindingNew => {
                self.select_component_binding();
                self.component_selection.binding = self
                    .document
                    .as_ref()
                    .ok_or("Open a project")?
                    .binding_count(id);
                self.component_selection.event = if matches!(id, ObjectId::Trigger(_)) {
                    EventKindName::EnterVolume
                } else {
                    EventKindName::Interact
                };
            }
            Action::BindingRemove => {
                let binding = self.selected_binding();
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .remove_binding(id, binding)?;
                self.component_selection.binding = binding.saturating_sub(1);
                self.changed();
            }
            Action::ComponentAdd(kind) => {
                self.create_component(id, kind, &[])?;
            }
            Action::ComponentVariant(command) => {
                let index = self
                    .document
                    .as_mut()
                    .ok_or("Open a project")?
                    .edit_variant(id, command)?;
                self.changed();
                self.show_component_page(Section::Component(Capability::Material).at(index));
            }
            Action::ComponentRemove(kind) => {
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .remove_component(id, kind)?;
                self.changed();
            }
            Action::CatalogFixedShape => {
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .use_catalog_fixed_shape(id, &self.catalog)?;
                self.changed();
            }
            Action::AttachedLightAdd => {
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .add_attached_light(id)?;
                self.changed();
            }
            Action::AttachedLightRemove(index) => {
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .remove_attached_light(id, index)?;
                self.changed();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "Only state and condition form commands belong here."
    )]
    fn component_state_action(&mut self, action: Action, id: ObjectId) -> Result<bool, String> {
        match action {
            Action::StateAdd => {
                self.component_selection.revision = self
                    .document
                    .as_ref()
                    .map(crate::editor::Document::revision);
                self.component_selection.state_kind = None;
                self.popup = Some(Popup::ComponentText {
                    field: Field::new(
                        crate::editor::document::components::Target::NewState,
                        "name",
                        "New Boolean state name",
                        Kind::Text,
                        "\"\"",
                    ),
                    value: String::new(),
                    page: Section::State.first(),
                    error: None,
                });
            }
            Action::StateRemove(index) => {
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .remove_state(id, index)?;
                self.changed();
            }
            Action::ConditionChoose(index) => {
                let condition = self
                    .document
                    .as_ref()
                    .ok_or("Open a project")?
                    .condition_choices()
                    .get(index)
                    .cloned()
                    .ok_or("Condition selection expired")?;
                let binding = self.selected_binding();
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .add_binding_condition(id, binding, condition)?;
                self.changed();
                self.component_selection.page = Section::Conditions.first();
                self.popup = Some(Popup::Components {
                    page: Section::Conditions.first(),
                });
            }
            Action::ConditionRemove(index) => {
                let binding = self.selected_binding();
                self.document
                    .as_mut()
                    .ok_or("Open a project")?
                    .remove_binding_condition(id, binding, index)?;
                self.changed();
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn show_component_page(&mut self, page: Page) {
        if let Some(Popup::ComponentText {
            field,
            page: _,
            value: _,
            error: _,
        }) = &self.popup
        {
            self.ui_focus = Some(ControlId::popup(Action::ComponentField(*field)));
        }
        self.component_selection.page = page;
        self.component_selection.picker = None;
        self.popup = Some(if page.section == Section::Trigger {
            Popup::Gameplay { page: page.offset }
        } else {
            Popup::Components { page }
        });
    }

    fn create_component(
        &mut self,
        id: ObjectId,
        kind: Capability,
        choices: &[String],
    ) -> Result<(), String> {
        if let Some(reason) = choices::blocked(self, kind, false) {
            return Err(reason.into());
        }
        if let Some(picker) = Picker::creation(self, kind, choices) {
            self.component_selection.revision = self
                .document
                .as_ref()
                .map(crate::editor::Document::revision);
            self.component_selection.object = self.component_owner();
            self.ui_focus = Some(ControlId::popup(Action::ComponentField(picker.field)));
            self.component_selection.picker = Some(picker);
            return Ok(());
        }
        self.document
            .as_mut()
            .ok_or("Open a project")?
            .add_component(id, kind, choices)?;
        self.changed();
        if self.component_selection.page.section == Section::Manage {
            self.show_component_page(Section::Component(kind).first());
        } else {
            self.component_selection.picker = None;
        }
        Ok(())
    }

    fn pending_binding(&self, doc: &crate::editor::Document, field: Field) -> bool {
        field.target
            == crate::editor::document::components::Target::Binding(self.selected_binding())
            && field.key == "on"
            && self
                .selected
                .is_some_and(|id| self.selected_binding() >= doc.binding_count(id))
    }

    pub(in crate::editor) fn component_field_value(
        &self,
        doc: &crate::editor::Document,
        field: Field,
    ) -> Result<serde_json::Value, String> {
        if self.pending_binding(doc, field) {
            Ok(self.selected_event().name().into())
        } else {
            doc.component_value(self.selected, field)
        }
    }

    fn open_component_field(&mut self, field: Field) -> Result<(), String> {
        if let Some(Popup::Gameplay { page }) = self.popup {
            if !matches!(self.selected, Some(ObjectId::Trigger(_))) {
                return Err("Select a trigger before editing this field.".into());
            }
            self.select_component_binding();
            self.component_selection.page = Section::Trigger.at(page);
        }
        let doc = self.document.as_ref().ok_or("Open a project")?;
        let current = self.component_field_value(doc, field)?;
        self.component_selection.revision = Some(doc.revision());
        self.component_selection.object = self.component_owner();
        self.component_selection.state_kind = None;
        if let Some(picker) = Picker::new(self, field, &current) {
            self.ui_focus = Some(ControlId::popup(Action::ComponentField(field)));
            self.component_selection.picker = Some(picker);
            self.popup = Some(Popup::Components {
                page: self.component_selection.page,
            });
        } else if field.kind == Kind::Bool {
            self.set_component_value(field, &(!current.as_bool().unwrap_or(false)).to_string())?;
        } else {
            self.popup = Some(Popup::ComponentText {
                field,
                value: plain_value(&current),
                page: self.component_selection.page,
                error: None,
            });
        }
        Ok(())
    }

    fn check_component_edit(&self) -> Result<(), String> {
        if self.component_selection.revision
            != self
                .document
                .as_ref()
                .map(crate::editor::Document::revision)
            || self.component_selection.object != self.component_owner()
        {
            return Err("The level or selection changed. Cancel and reopen this field.".into());
        }
        if self.component_selection.page.section.requires_selection()
            && !self.selected.is_some_and(|id| self.editable(id))
        {
            return Err("Show and unlock the selection before editing.".into());
        }
        Ok(())
    }

    fn set_component_value(&mut self, field: Field, value: &str) -> Result<(), String> {
        self.check_component_edit()?;
        let doc = self.document.as_ref().ok_or("Open a project")?;
        if self.pending_binding(doc, field) {
            self.component_selection.event =
                serde_json::from_value(value.into()).map_err(|e| e.to_string())?;
        } else {
            self.document
                .as_mut()
                .ok_or("Open a project")?
                .set_component_field(self.selected, field, value, &self.catalog)?;
            self.changed();
        }
        Ok(())
    }

    fn commit_choice(&mut self) -> Result<(), String> {
        self.check_component_edit()?;
        let picker = self
            .component_selection
            .picker
            .as_ref()
            .ok_or("Choose a value first.")?;
        let field = picker.field;
        let mut value = picker.value()?;
        if let Some((kind, prior)) = &picker.creating {
            let mut choices = prior.clone();
            choices.push(value);
            return self.create_component(
                self.selected.ok_or("Select the component owner")?,
                *kind,
                &choices,
            );
        }
        if field.kind == Kind::State {
            if let Some(kind) = StateInput::from_label(&value) {
                let current = self.component_field_value(
                    self.document.as_ref().ok_or("Open a project")?,
                    field,
                )?;
                self.popup = Some(Popup::ComponentText {
                    field: Field {
                        label: kind.label(),
                        ..field
                    },
                    value: plain_value(&current),
                    page: self.component_selection.page,
                    error: None,
                });
                self.component_selection.state_kind = Some(kind);
                self.component_selection.picker = None;
                return Ok(());
            }
            value.make_ascii_lowercase();
        }
        self.set_component_value(field, &value)?;
        self.show_component_page(self.component_selection.page);
        self.ui_focus = Some(ControlId::popup(Action::ComponentField(field)));
        Ok(())
    }

    fn apply_component_text(&mut self) {
        let Some(Popup::ComponentText {
            field,
            value,
            page,
            error: _,
        }) = &self.popup
        else {
            return;
        };
        let edited_page = *page;
        let edit = *field;
        // Enter on a projected default is navigation. The state picker can
        // deliberately change the type while leaving the displayed text intact.
        let state = self.component_selection.state_kind;
        let prepared = self.check_component_edit().and_then(|()| {
            if edit.target != crate::editor::document::components::Target::NewState {
                let doc = self.document.as_ref().ok_or("Open a project")?;
                let current = self.component_field_value(doc, edit)?;
                let same_type = match state {
                    Some(StateInput::Integer) => current.is_i64(),
                    Some(StateInput::Decimal) => current.is_f64(),
                    Some(StateInput::Text) => current.is_string(),
                    None => true,
                };
                if same_type && plain_value(&current) == *value {
                    return Ok(None);
                }
            }
            field_input(edit, value, state).map(Some)
        });
        let result = prepared
            .and_then(|input| input.map_or(Ok(()), |text| self.set_component_value(edit, &text)));
        if let Err(message) = result {
            crate::engine::logging::warn(&message);
            if let Some(Popup::ComponentText {
                field: _,
                value: _,
                page: _,
                error,
            }) = &mut self.popup
            {
                *error = Some(message);
            }
            return;
        }
        self.show_component_page(edited_page);
    }
    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "The modal consumes only bounded text entry and lets ordinary pointer events reach its controls."
    )]
    pub(in crate::editor) fn component_text_event(&mut self, event: &Event) -> bool {
        if matches!(self.popup, Some(Popup::Components { page: _ })) {
            return self.picker_event(event);
        }
        let button_focused = matches!(
            self.focused_action(),
            Some(Action::ComponentApply | Action::Components(_))
        );
        let Some(Popup::ComponentText {
            field: _,
            value,
            page,
            error,
        }) = &mut self.popup
        else {
            return false;
        };
        match event {
            Event::TextInput {
                text,
                timestamp: _,
                window_id: _,
            } => {
                if value.len().saturating_add(text.len()) <= 256
                    && !text.chars().any(char::is_control)
                {
                    value.push_str(text);
                    *error = None;
                }
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                repeat: _,
                which: _,
                raw: _,
            } => {
                let _removed = value.pop();
                *error = None;
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                timestamp: _,
                window_id: _,
                scancode: _,
                repeat: _,
                which: _,
                raw: _,
            } if crate::editor::input::command(*keymod) => {
                value.clear();
                *error = None;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Return),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } => {
                if button_focused {
                    return false;
                }
                self.apply_component_text();
                return true;
            }
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                timestamp: _,
                window_id: _,
                scancode: _,
                keymod: _,
                which: _,
                raw: _,
            } => {
                let origin = *page;
                self.show_component_page(origin);
                return true;
            }
            _ => return false,
        }
        self.ui_focus = None;
        true
    }

    #[expect(
        clippy::rest_pattern_accessible_field,
        reason = "Escape returns from a chooser without applying the draft."
    )]
    fn picker_event(&mut self, event: &Event) -> bool {
        let focused = self.focused_action();
        let Some(picker) = &mut self.component_selection.picker else {
            return false;
        };
        let action = Action::ComponentField(picker.field);
        if matches!(
            event,
            Event::KeyDown {
                keycode: Some(Keycode::Escape),
                repeat: false,
                ..
            }
        ) {
            self.show_component_page(self.component_selection.page);
            self.ui_focus = Some(ControlId::popup(action));
            return true;
        }
        focused == Some(action) && picker.edit(event)
    }
}

#[derive(Clone, Copy)]
enum StateInput {
    Integer,
    Decimal,
    Text,
}

impl StateInput {
    fn from_label(label: &str) -> Option<Self> {
        match label {
            "Integer" => Some(Self::Integer),
            "Decimal" => Some(Self::Decimal),
            "Text" => Some(Self::Text),
            _ => None,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Integer => "State value (integer)",
            Self::Decimal => "State value (decimal)",
            Self::Text => "State value (text)",
        }
    }
}

pub(in crate::editor) fn plain_value(value: &serde_json::Value) -> String {
    use serde_json::Value;
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(plain_value).collect::<Vec<_>>().join(", "),
        Value::Null => String::new(),
        Value::Bool(_) | Value::Number(_) | Value::Object(_) => value.to_string(),
    }
}

/// Parse the editor's typed controls before passing the values to the shared
/// component validator. No user-entered object or array syntax is accepted.
fn field_input(field: Field, value: &str, state: Option<StateInput>) -> Result<String, String> {
    if field.optional() && value.trim().is_empty() {
        return Ok(String::new());
    }
    if field.kind == Kind::Vector {
        let mut axes = value
            .split(|ch: char| ch == ',' || ch.is_whitespace())
            .filter(|part| !part.is_empty());
        let mut values = [0.0_f32; 3];
        for axis in &mut values {
            *axis = axes
                .next()
                .and_then(|part| part.parse::<f32>().ok())
                .filter(|number| number.is_finite())
                .ok_or("Enter three finite values separated by commas.")?;
        }
        if axes.next().is_some() {
            return Err("Only three values fit this field.".into());
        }
        return serde_json::to_string(&values).map_err(|error| error.to_string());
    }
    if field.kind != Kind::State {
        return Ok(value.to_owned());
    }
    match state.ok_or("Choose a state value type.")? {
        StateInput::Integer => value
            .trim()
            .parse::<i64>()
            .map(|integer| integer.to_string())
            .map_err(|_error| "Enter a whole number.".into()),
        StateInput::Decimal => {
            let number = value
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|number| number.is_finite())
                .ok_or("Enter a finite decimal number.")?;
            serde_json::to_string(&number).map_err(|error| error.to_string())
        }
        StateInput::Text => serde_json::to_string(value).map_err(|error| error.to_string()),
    }
}
