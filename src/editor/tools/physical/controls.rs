//! Semantic values and unavailable reasons for the same controls shown on screen.
use super::{App, Command, Draft, Field, Flag, List, Popup, Shape};
use crate::editor::ui::FieldInfo;
use crate::engine::physics::BodyMotion;

impl Draft {
    pub(in crate::editor) fn field_info(
        &self,
        command: Command,
        caption: &str,
    ) -> Option<FieldInfo> {
        let selected = caption.ends_with(" (selected)");
        let label = caption.strip_suffix(" (selected)").unwrap_or(caption);
        let (title, rendered) = label.split_once("  ").unwrap_or((label, ""));
        Some(match command {
            Command::Input(field) => {
                let role = if matches!(
                    field,
                    Field::Name | Field::Group | Field::Texture | Field::Material
                ) {
                    "text"
                } else {
                    "number"
                };
                let value = self
                    .active
                    .as_ref()
                    .filter(|input| input.field == field)
                    .map_or_else(|| self.value(field).ok(), |input| Some(input.text.clone()))?;
                FieldInfo::new(title, role, value)
            }
            Command::Toggle(Flag::Caustics) | Command::Falloff => {
                FieldInfo::new(title, "choice", rendered)
            }
            Command::Toggle(_) => FieldInfo::new(title, "toggle", selected.to_string()),
            Command::Mechanism(action) => self.mechanism_field(action)?,
            Command::Page(page) => FieldInfo::new(label, "tab", (self.page == page).to_string()),
            Command::Shape(_)
            | Command::Primitive(_)
            | Command::Motion(_)
            | Command::LightShape(_)
            | Command::Choose(_) => FieldInfo::new(label, "option", selected.to_string()),
            Command::Next(list) | Command::Previous(list) => {
                let direction = if matches!(command, Command::Next(_)) {
                    "Next"
                } else {
                    "Previous"
                };
                let (name, value) = match list {
                    List::Material => ("material", self.current_asset().unwrap_or_default().into()),
                    List::Texture => ("skin", self.current_asset().unwrap_or_default().into()),
                    List::Group => ("reset group", self.value(Field::Group).ok()?),
                    List::Slot => ("material slot", self.slot.to_string()),
                    List::Point => ("hull point", self.point.saturating_add(1).to_string()),
                    List::Part => ("compound part", self.part.saturating_add(1).to_string()),
                    List::Light => ("light source", self.light.saturating_add(1).to_string()),
                };
                FieldInfo::new(format!("{direction} {name}"), "choice", value)
            }
            Command::Projection => FieldInfo::new(
                "Collider projection",
                "choice",
                if self.side_view {
                    "Front X/Y"
                } else {
                    "Top X/Z"
                },
            ),
            Command::Browse
            | Command::Back
            | Command::Open
            | Command::Add(_)
            | Command::Remove(_)
            | Command::ColorDefault
            | Command::Check
            | Command::Apply => return None,
        })
    }

    const fn motion_reason(&self) -> &'static str {
        if let Some(reason) = self.model.fixed_error {
            return reason;
        }
        if self.model.fit.is_err() {
            return "Wait for the model to load and reopen its measured profile.";
        }
        if self.properties.float.is_some() {
            return "Disable surface float before adding physics.";
        }
        if self.properties.span.is_some()
            || !self.properties.material_overrides.is_empty()
            || self.properties.character_texture.is_some()
        {
            return "Clear span, fitted materials and character texture before adding physics.";
        }
        if !self.properties.lights.is_empty() {
            return "Attached lights need a fixed owner.";
        }
        "This model or its components do not support movable physics."
    }
}

impl Command {
    pub(in crate::editor) fn unavailable(self, app: &App) -> &'static str {
        if let Self::Mechanism(action) = self {
            return action.unavailable();
        }
        let Some(Popup::Physical(draft)) = &app.popup else {
            return "Select a visible, unlocked prop to edit its physics.";
        };
        match self {
            Self::Motion(_) => draft.motion_reason(),
            Self::Shape(Shape::Installed) => {
                "This model has no installed shape. Choose a primitive or compound."
            }
            Self::Toggle(Flag::Solid) => {
                "Movable contacts follow the rigid body. Choose scenery or fixed physics."
            }
            Self::Toggle(Flag::Size) => "Span owns the contact width. Disable it on Model first.",
            Self::Toggle(Flag::Pickup)
                if draft
                    .body()
                    .is_ok_and(|body| body.motion == BodyMotion::Kinematic) =>
            {
                "Kinematic bodies cannot be picked up."
            }
            Self::Toggle(Flag::Pickup) => "The installed model does not allow pickup.",
            Self::Toggle(Flag::NpcOnly) => "NPC-only movement requires Dynamic physics.",
            Self::Toggle(Flag::Emission) => "Add a Light component before enabling slot emission.",
            Self::Toggle(Flag::Float) => {
                "Clear the span, fitted materials, skin or other pose owner before floating."
            }
            Self::Toggle(Flag::Span) => {
                "Span requires upright static scenery without components, bindings or a motion controller."
            }
            Self::Next(list) | Self::Previous(list) => match list {
                List::Part => "Add a second compound part first.",
                List::Point => "Choose a hull with multiple points.",
                List::Material => "No installed material is available.",
                List::Texture => "No fitted character texture is installed.",
                List::Light => "Add a second light source first.",
                List::Group => "Create a reset group first.",
                List::Slot => "This model has only one material slot.",
            },
            Self::Remove(list) => match list {
                List::Part => "A compound needs at least one part.",
                List::Point => "A hull needs at least four points.",
                List::Material => "This slot already uses its original fitted material.",
                List::Texture => "The mannequin already uses its original skin.",
                List::Light => "Add a source before removing one.",
                List::Group => "No reset group is assigned.",
                List::Slot => "Material slots belong to the installed model.",
            },
            Self::Add(List::Light)
                if draft.properties.lights.len() >= crate::engine::level::MAX_PROP_LIGHTS =>
            {
                "The prop has reached the attached light limit."
            }
            Self::Add(List::Light) => {
                "Movable props and extractor hoods cannot own attached lights."
            }
            Self::Add(List::Part) => "This compound is at the part limit.",
            Self::Add(List::Point) => "This hull is at the point limit.",
            Self::ColorDefault => "This source already uses the default light colour.",
            Self::Choose(_) if app.browser.pending() => {
                "Wait for the installed texture to finish loading."
            }
            Self::Choose(_) => {
                "This sheet must be an installed opaque 1024 x 1024 character texture."
            }
            Self::Browse => "Choose a supported model or material slot before browsing.",
            Self::Shape(_)
            | Self::Primitive(_)
            | Self::Mechanism(_)
            | Self::Toggle(_)
            | Self::Page(_)
            | Self::Input(_)
            | Self::Add(_)
            | Self::LightShape(_)
            | Self::Falloff
            | Self::Projection
            | Self::Back
            | Self::Check
            | Self::Apply
            | Self::Open => "Choose a visible, unlocked prop.",
        }
    }
}
