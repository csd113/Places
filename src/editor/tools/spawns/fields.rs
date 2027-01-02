//! Finite, owner-specific spawn parameters. A displayed default is never
//! inserted by opening the sheet, including when its value is false or zero.
use super::{App, Draft, Page, Panel, Value, id, json};
use crate::editor::browser::ChoiceKind;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Input {
    Text,
    Number,
    Count,
    Toggle,
    Zone,
    Model,
    Texture,
    Template,
    Group,
    Control,
    Companion,
    CopyComponents,
}
#[derive(Clone, Copy)]
pub(super) struct Field {
    pub label: &'static str,
    pub path: &'static str,
    pub input: Input,
    pub default: Option<&'static str>,
}
pub(super) struct Choice {
    pub key: String,
    pub value: Value,
}
impl Choice {
    fn string(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            value: json!(key),
        }
    }
}
impl Field {
    const fn new(label: &'static str, path: &'static str, input: Input) -> Self {
        Self {
            label,
            path,
            input,
            default: None,
        }
    }
    const fn default(mut self, label: &'static str) -> Self {
        self.default = Some(label);
        self
    }
    pub(super) fn value(self, entry: &Value) -> Option<&Value> {
        entry.pointer(self.path).filter(|v| !v.is_null())
    }
    pub(super) fn display(self, entry: &Value) -> String {
        match self.value(entry) {
            None => self.default.unwrap_or("Choose...").into(),
            Some(Value::String(text)) if text.is_empty() => "Choose...".into(),
            Some(Value::String(text)) => text.clone(),
            Some(Value::Array(entries)) => format!("{} / Copy from placed actor", entries.len()),
            Some(Value::Object(_)) => "Enabled".into(),
            Some(Value::Bool(value)) => {
                if *value {
                    "On".into()
                } else {
                    "Off".into()
                }
            }
            Some(Value::Number(value)) => value.to_string(),
            Some(Value::Null) => String::new(),
        }
    }
    fn parse(self, text: &str) -> Result<Option<Value>, String> {
        if self.default.is_some() && text.is_empty() {
            return Ok(None);
        }
        let input = match self.input {
            Input::Text => {
                if !crate::engine::assets::is_valid_asset_id(text) {
                    return Err("Use letters, digits, dots, hyphens, underscores or colons. A colon cannot come first.".into());
                }
                json!(text)
            }
            Input::Number => {
                let number = text
                    .parse::<f32>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or("Enter a finite number.")?;
                match self.path {
                    "/scale" | "/lifetime_seconds" if number <= 0.0 => {
                        return Err("Enter a positive number.".into());
                    }
                    "/zone/width" | "/zone/depth" if !(0.5..=16.0).contains(&number) => {
                        return Err("Enter 0.5 to 16 metres.".into());
                    }
                    "/zone/cooldown_seconds" if !(0.1..=3600.0).contains(&number) => {
                        return Err("Enter 0.1 to 3600 seconds.".into());
                    }
                    _ => {}
                }
                Value::Number(
                    text.parse::<serde_json::Number>()
                        .map_err(|_error| "Enter a number.")?,
                )
            }
            Input::Count => {
                let maximum = if self.path == "/companion_count" {
                    u16::from(crate::engine::entities::encounter::MAX_COMPANIONS)
                } else {
                    20
                };
                let count = text
                    .parse::<u16>()
                    .ok()
                    .filter(|count| (1..=maximum).contains(count))
                    .ok_or_else(|| format!("Enter a whole number from 1 to {maximum}."))?;
                json!(count)
            }
            Input::Toggle
            | Input::Zone
            | Input::Model
            | Input::Texture
            | Input::Template
            | Input::Group
            | Input::Control
            | Input::Companion
            | Input::CopyComponents => return Err("Choose a listed option.".into()),
        };
        Ok(Some(input))
    }
}

fn encounter_control(prop: &crate::engine::level::PropDef) -> Option<&str> {
    use crate::engine::{entities::components::StateValue, level::ComponentDef};
    let control = prop.id.as_deref()?;
    crate::engine::project::validate_id(control).ok()?;
    ["start", "clear", "companion"].into_iter().all(|key| {
        prop.components.iter().any(|component| {
            matches!(component, ComponentDef::State {name, value: StateValue::Bool(false)} if name == key)
        })
    }).then_some(control)
}

impl Draft {
    pub(super) fn fields(&self) -> Vec<Field> {
        use Input as I;
        let mut fields = Vec::new();
        if self.page != Page::Encounter {
            fields.push(Field::new("ID", "/id", I::Text));
        }
        match self.page {
            Page::Point => {
                fields.extend([
                    Field::new("Template", "/template", I::Template),
                    Field::new("Group", "/group", I::Group).default("Ungrouped"),
                    Field::new("X (m)", "/x", I::Number).default("0"),
                    Field::new("World Y (m)", "/y", I::Number).default("Find floor"),
                    Field::new("Z (m)", "/z", I::Number).default("0"),
                    Field::new("Facing (deg)", "/yaw_degrees", I::Number).default("0"),
                    Field::new("Spawn zone", "/zone", I::Zone).default("Single point"),
                ]);
                if self
                    .current()
                    .and_then(|point| point.get("zone"))
                    .is_some_and(Value::is_object)
                {
                    fields.extend([
                        Field::new("Count (1-20)", "/zone/count", I::Count).default("10"),
                        Field::new("Cooldown (s)", "/zone/cooldown_seconds", I::Number)
                            .default("1"),
                        Field::new("Width (m)", "/zone/width", I::Number).default("2"),
                        Field::new("Depth (m)", "/zone/depth", I::Number).default("2"),
                    ]);
                }
            }
            Page::Template => fields.extend([
                Field::new("Model", "/model", I::Model),
                Field::new("Character texture", "/character_texture", I::Texture)
                    .default("Model default"),
                Field::new("Scale", "/scale", I::Number).default("1"),
                Field::new("Shadow only", "/shadow_only", I::Toggle).default("Off"),
                Field::new("Lifetime (s)", "/lifetime_seconds", I::Number).default("Until removed"),
                Field::new("Replace components", "/components", I::CopyComponents)
                    .default("Copy from placed actor"),
            ]),
            Page::Group => fields.push(
                Field::new("At most one active", "/at_most_one_active", I::Toggle).default("Off"),
            ),
            Page::Encounter => fields.extend([
                Field::new("Control prop", "/control", I::Control),
                Field::new("Companion point", "/companion_point", I::Companion),
                Field::new("Companions (1-5)", "/companion_count", I::Count).default("1"),
            ]),
        }
        fields
    }
    fn choices(&self, app: &App, input: Input) -> Result<Vec<Choice>, String> {
        let doc = app.document.as_ref().ok_or("Open a project first.")?;
        let items: Vec<Choice> = match input {
            Input::Model | Input::Texture => {
                let kind = if matches!(input, Input::Texture) {
                    if !matches!(
                        self.current()
                            .and_then(|row| row.get("model"))
                            .and_then(Value::as_str),
                        Some("mannequin" | "core:mannequin_black")
                    ) {
                        return Err("Choose a canonical mannequin model before fitting a character texture.".into());
                    }
                    ChoiceKind::CharacterTextures
                } else {
                    ChoiceKind::Models
                };
                app.browser
                    .searchable(kind)
                    .map(|(id, _)| Choice::string(id))
                    .collect()
            }
            Input::Control => doc
                .level()
                .props
                .iter()
                .filter_map(encounter_control)
                .map(Choice::string)
                .collect(),
            Input::Companion => self
                .points
                .iter()
                .filter(|entry| entry.get("zone").is_none_or(Value::is_null))
                .map(|entry| Choice::string(id(entry)))
                .collect(),
            Input::Template => self
                .templates
                .iter()
                .map(|entry| Choice::string(id(entry)))
                .collect(),
            Input::Group => self
                .groups
                .iter()
                .map(|entry| Choice::string(id(entry)))
                .collect(),
            Input::CopyComponents => doc
                .level()
                .prop_instance_ids()
                .into_iter()
                .enumerate()
                .filter_map(|(index, key)| {
                    let value = doc.raw().get("props")?.get(index)?.get("components")?;
                    value
                        .as_array()
                        .filter(|items| !items.is_empty())
                        .map(|_| Choice {
                            key,
                            value: value.clone(),
                        })
                })
                .collect(),
            Input::Text | Input::Number | Input::Count | Input::Toggle | Input::Zone => {
                return Err("This field does not have a list.".into());
            }
        };
        if items.is_empty() {
            return Err(match input {
                Input::Group => "Create a group first, or leave this point ungrouped.",
                Input::Template => "Create a template first and choose its model.",
                Input::Control => "Use a named prop with false states start, clear and companion.",
                Input::Companion => "Create an ordinary point without a spawn zone.",
                Input::CopyComponents => {
                    "Configure an actor in the scene first. Its components can then be copied here."
                }
                Input::Texture | Input::Model => "No compatible assets are installed.",
                Input::Text | Input::Number | Input::Count | Input::Toggle | Input::Zone => {
                    "No options."
                }
            }
            .into());
        }
        Ok(items)
    }
    pub(super) fn filtered<'a>(
        items: &'a [Choice],
        query: &str,
    ) -> impl Iterator<Item = (usize, &'a Choice)> {
        let filter = query.to_lowercase();
        items.iter().enumerate().filter(move |(_, choice)| {
            filter.is_empty() || choice.key.to_lowercase().contains(&filter)
        })
    }
    pub(super) fn assign(&mut self, field: Field, value: Option<Value>) -> Result<(), String> {
        let index = self.selected;
        let record = self.items_mut().get_mut(index).ok_or("Select an entry.")?;
        let (prefix, key) = field.path.rsplit_once('/').ok_or("Invalid field.")?;
        let map = record
            .pointer_mut(prefix)
            .and_then(Value::as_object_mut)
            .ok_or("Select the parent option first.")?;
        if let Some(input) = value {
            drop(map.insert(key.into(), input));
        } else {
            drop(map.remove(key));
        }
        self.panel = Panel::Inspect;
        Ok(())
    }
    pub(super) fn edit(&mut self, app: &App, index: usize, clear: bool) -> Result<(), String> {
        let field = *self
            .fields()
            .get(index)
            .ok_or("Select an available field.")?;
        let record = self.current().ok_or("Add an entry first.")?;
        if clear && field.default.is_some() {
            return self.assign(field, None);
        }
        match field.input {
            Input::Zone => {
                let next = field.value(record).is_none().then(|| json!({}));
                self.assign(field, next)
            }
            Input::Toggle => self.assign(
                field,
                Some(json!(
                    !field
                        .value(record)
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                )),
            ),
            Input::Text | Input::Number | Input::Count => {
                let value = if field.value(record).is_some() {
                    field.display(record)
                } else {
                    String::new()
                };
                self.panel = Panel::Edit {
                    field,
                    value,
                    replace: true,
                };
                Ok(())
            }
            choice @ (Input::Control
            | Input::Companion
            | Input::CopyComponents
            | Input::Template
            | Input::Group
            | Input::Model
            | Input::Texture) => {
                self.panel = Panel::Choices {
                    field,
                    items: self.choices(app, choice)?,
                    first: 0,
                    query: String::new(),
                };
                Ok(())
            }
        }
    }
    pub(super) fn accept_text(&mut self) -> Result<(), String> {
        let Panel::Edit {
            field,
            value,
            replace: _,
        } = &self.panel
        else {
            return Err("Choose an input field first.".into());
        };
        if self.current().is_some_and(|record| {
            field
                .value(record)
                .map_or(value.is_empty(), |_| field.display(record) == *value)
        }) {
            self.panel = Panel::Inspect;
            self.error = None;
            return Ok(());
        }
        let input = field.parse(value)?;
        if field.path == "/id"
            && self
                .items()
                .iter()
                .enumerate()
                .any(|(index, item)| index != self.selected && id(item).trim() == value)
        {
            return Err(format!(
                "The name '{value}' is already in use on this page."
            ));
        }
        self.assign(*field, input)
    }
    pub(super) fn type_text(&mut self, text: Option<&str>, all: bool) {
        let buffer = match &mut self.panel {
            Panel::Edit {
                field: _,
                value,
                replace,
            } => {
                if std::mem::replace(replace, all) {
                    value.clear();
                }
                value
            }
            Panel::Choices {
                field: _,
                items: _,
                query,
                first,
            } => {
                *first = 0;
                query
            }
            Panel::Inspect => return,
        };
        self.error = None;
        if all {
            buffer.clear();
        } else if let Some(typed) = text {
            if u64::try_from(buffer.len().saturating_add(typed.len()))
                .is_ok_and(|len| len <= crate::engine::level::MAX_LEVEL_JSON_BYTES)
            {
                buffer.push_str(typed);
            }
        } else {
            let _removed = buffer.pop();
        }
    }
}
