//! Named fields bind directly to the typed draft. Empty optional values restore
//! engine defaults without manufacturing an explicit replacement.

use super::Draft;
use super::shape::Primitive;
use crate::engine::assets::AssetCatalog;
use crate::engine::level::{AnimatedDoorBox, PropEmissionDef, PropFloatDef, PropSpanDef};
use crate::engine::physics::WaterPhysicsDef;
use crate::engine::physics::config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    const fn read(self, [x, y, z]: [f32; 3]) -> f32 {
        match self {
            Self::X => x,
            Self::Y => y,
            Self::Z => z,
        }
    }

    const fn write(self, [x, y, z]: &mut [f32; 3], value: f32) {
        match self {
            Self::X => *x = value,
            Self::Y => *y = value,
            Self::Z => *z = value,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum Field {
    Mass,
    Friction,
    Bounce,
    LinearDamping,
    AngularDamping,
    Group,
    Size(Axis),
    Half(Axis),
    Offset(Axis),
    ContactCenter(Axis),
    ContactSize(Axis),
    Point(Axis),
    Radius,
    HalfHeight,
    Volume,
    LinearDrag,
    AngularDrag,
    DraftDepth,
    Bob,
    BobSeconds,
    Heel,
    HeelSeconds,
    Phase,
    Name,
    SourceLength,
    Length,
    Rise,
    Chimney,
    Texture,
    Slot,
    Material,
    EmissionColor(Axis),
    Emission,
    LightOffset(Axis),
    LightAngle,
    LightColor(Axis),
    Intensity,
    Range,
    HalfWidth,
    HalfDepth,
    LightLength,
}

fn number(text: &str) -> Result<f32, String> {
    let parsed = text
        .parse::<f32>()
        .map_err(|error| format!("Enter a number ({error})"))?;
    if !parsed.is_finite() {
        return Err("Enter a finite number".into());
    }
    Ok(parsed)
}

fn bounded(text: &str, label: &str, range: std::ops::RangeInclusive<f32>) -> Result<f32, String> {
    let value = number(text)?;
    if range.contains(&value) {
        Ok(value)
    } else {
        Err(format!(
            "{label} must be between {} and {}.",
            range.start(),
            range.end()
        ))
    }
}

fn shape_length(text: &str) -> Result<f32, String> {
    bounded(
        text,
        "Shape length (m)",
        config::MIN_SHAPE_LENGTH_M..=config::MAX_SHAPE_LENGTH_M,
    )
}

fn optional(text: &str) -> Result<Option<f32>, String> {
    (!text.is_empty()).then(|| number(text)).transpose()
}

impl Draft {
    fn drag(&self) -> Result<WaterPhysicsDef, String> {
        self.body()?
            .water
            .ok_or_else(|| "Enable custom water response first".into())
    }

    fn drag_mut(&mut self) -> Result<&mut WaterPhysicsDef, String> {
        self.body_mut()?
            .water
            .as_mut()
            .ok_or_else(|| "Enable custom water response first".into())
    }

    fn float(&self) -> Result<PropFloatDef, String> {
        self.properties
            .float
            .ok_or_else(|| "Enable surface float first".into())
    }

    fn float_mut(&mut self) -> Result<&mut PropFloatDef, String> {
        self.properties
            .float
            .as_mut()
            .ok_or_else(|| "Enable surface float first".into())
    }

    fn span(&self) -> Result<PropSpanDef, String> {
        self.properties
            .span
            .ok_or_else(|| "Enable span first".into())
    }

    fn span_mut(&mut self) -> Result<&mut PropSpanDef, String> {
        self.properties
            .span
            .as_mut()
            .ok_or_else(|| "Enable span first".into())
    }

    fn emission(&self) -> Result<&PropEmissionDef, String> {
        self.properties
            .emission_overrides
            .get(&self.slot)
            .ok_or_else(|| "Enable slot emission first".into())
    }

    fn emission_mut(&mut self) -> Result<&mut PropEmissionDef, String> {
        self.properties
            .emission_overrides
            .get_mut(&self.slot)
            .ok_or_else(|| "Enable slot emission first".into())
    }

    pub(super) fn value(&self, field: Field) -> Result<String, String> {
        let p = &self.properties;
        let val = match field {
            Field::Name => return Ok(p.display_name.clone().unwrap_or_default()),
            Field::Group => return Ok(self.body()?.reset_group.clone().unwrap_or_default()),
            Field::Texture => return Ok(p.character_texture.clone().unwrap_or_default()),
            Field::Material => {
                return Ok(p
                    .material_overrides
                    .get(&self.slot)
                    .cloned()
                    .unwrap_or_default());
            }
            Field::Slot => return Ok(self.slot.to_string()),
            Field::Mass => Some(self.body()?.mass_kg),
            Field::Friction => Some(self.body()?.friction),
            Field::Bounce => Some(self.body()?.restitution),
            Field::LinearDamping => Some(self.body()?.linear_damping),
            Field::AngularDamping => Some(self.body()?.angular_damping),
            Field::Size(axis) => p.size.map(|size| axis.read(size)),
            Field::ContactCenter(axis) => Some(axis.read(self.contact()?.center)),
            Field::ContactSize(axis) => Some(axis.read(self.contact()?.size)),
            Field::Offset(axis) => Some(axis.read(self.part()?.offset)),
            Field::Point(axis) => self
                .points()?
                .get(self.point)
                .map(|point| axis.read(*point)),
            Field::Half(_) | Field::Radius | Field::HalfHeight => Some(self.dimension(field)?),
            Field::Volume => self.drag()?.displaced_volume_m3,
            Field::LinearDrag => Some(self.drag()?.linear_drag),
            Field::AngularDrag => Some(self.drag()?.angular_drag),
            Field::DraftDepth => Some(self.float()?.draft),
            Field::Bob => Some(self.float()?.bob),
            Field::BobSeconds => Some(self.float()?.bob_seconds),
            Field::Heel => Some(self.float()?.heel_degrees),
            Field::HeelSeconds => Some(self.float()?.heel_seconds),
            Field::Phase => self.float()?.phase,
            Field::SourceLength => Some(self.span()?.source_length),
            Field::Length => Some(self.span()?.length),
            Field::Rise => Some(self.span()?.rise),
            Field::Chimney => p.chimney_height,
            Field::EmissionColor(axis) => Some(axis.read(self.emission()?.color)),
            Field::Emission => Some(self.emission()?.intensity),
            Field::LightOffset(axis) => Some(axis.read(self.light()?.offset)),
            Field::LightAngle => Some(self.light()?.rotation_degrees),
            Field::LightColor(axis) => Some(
                axis.read(
                    self.light()?
                        .color
                        .unwrap_or(crate::engine::lighting::DEFAULT_LIGHT_COLOR)
                        .to_array(),
                ),
            ),
            Field::Intensity => self.light()?.intensity,
            Field::Range => self.light()?.range,
            Field::HalfWidth => self.light()?.half_width,
            Field::HalfDepth => self.light()?.half_depth,
            Field::LightLength => self.light()?.length,
        };
        Ok(val.map_or_else(String::new, |x| x.to_string()))
    }

    fn dimension(&self, field: Field) -> Result<f32, String> {
        match (field, self.primitive()?) {
            (Field::Half(axis), Primitive::Box(size)) => Ok(axis.read(size)),
            (Field::Radius, Primitive::Sphere(radius) | Primitive::Cylinder(_, radius)) => {
                Ok(radius)
            }
            (Field::HalfHeight, Primitive::Cylinder(height, _)) => Ok(height),
            _ => Err("This dimension belongs to a different collider".into()),
        }
    }

    fn select_slot(&mut self, text: &str) -> Result<(), String> {
        let slot = text
            .parse::<u16>()
            .map_err(|error| format!("Enter a material slot number ({error})"))?;
        if usize::from(slot) >= self.model.slots {
            return Err(format!(
                "This model has {} slots, numbered from 0",
                self.model.slots
            ));
        }
        self.slot = slot;
        Ok(())
    }

    fn assign_material(&mut self, text: &str, catalog: &AssetCatalog) -> Result<(), String> {
        if text.is_empty() {
            drop(self.properties.material_overrides.remove(&self.slot));
        } else if catalog.material(text).is_some() {
            self.asset_allowed(super::List::Material)?;
            drop(
                self.properties
                    .material_overrides
                    .insert(self.slot, text.to_owned()),
            );
        } else {
            return Err(
                "Enter an installed material ID or clear to restore the fitted material".into(),
            );
        }
        Ok(())
    }

    fn set_contact(&mut self, axis: Axis, size: bool, text: &str) -> Result<(), String> {
        let value = number(text)?;
        let slot = self.contact_index.saturating_add(1);
        let limit = AnimatedDoorBox::MAX_LOCAL_M;
        if size {
            if !AnimatedDoorBox::allows_size(value) {
                let dimension = match axis {
                    Axis::X => "width",
                    Axis::Y => "height",
                    Axis::Z => "depth",
                };
                return Err(format!(
                    "Box {slot} {dimension} must be greater than 0 and at most {limit} m."
                ));
            }
            axis.write(&mut self.contact_mut()?.size, value);
        } else {
            if !AnimatedDoorBox::allows_center(value) {
                return Err(format!(
                    "Box {slot} centre {axis:?} must be between -{limit} and {limit} m."
                ));
            }
            axis.write(&mut self.contact_mut()?.center, value);
        }
        Ok(())
    }

    fn set_size(&mut self, axis: Axis, text: &str) -> Result<(), String> {
        let length = number(text)?;
        if length <= 0.0 {
            return Err(format!("Contact size {axis:?} must be greater than 0 m."));
        }
        axis.write(
            self.properties.size.as_mut().ok_or("Enable custom size")?,
            length,
        );
        if axis == Axis::X
            && let Some(span) = &mut self.properties.span
        {
            span.source_length = length;
        }
        Ok(())
    }

    pub(super) fn set(
        &mut self,
        field: Field,
        text: &str,
        catalog: &AssetCatalog,
    ) -> Result<(), String> {
        let string = || (!text.is_empty()).then(|| text.to_owned());
        match field {
            Field::Mass => self.body_mut()?.mass_kg = bounded(text, "Mass (kg)", config::MASS_KG)?,
            Field::Friction => {
                self.body_mut()?.friction = bounded(text, "Friction", config::FRICTION)?;
            }
            Field::Bounce => {
                self.body_mut()?.restitution = bounded(text, "Bounce", config::RESTITUTION)?;
            }
            Field::LinearDamping => {
                self.body_mut()?.linear_damping = bounded(text, "Linear damping", config::DAMPING)?;
            }
            Field::AngularDamping => {
                self.body_mut()?.angular_damping =
                    bounded(text, "Angular damping", config::DAMPING)?;
            }
            Field::Group => self.body_mut()?.reset_group = string(),
            Field::ContactCenter(axis) => self.set_contact(axis, false, text)?,
            Field::ContactSize(axis) => self.set_contact(axis, true, text)?,
            Field::Size(axis) => self.set_size(axis, text)?,
            Field::Offset(axis) => axis.write(&mut self.part_mut()?.offset, number(text)?),
            Field::Point(axis) => {
                let index = self.point;
                axis.write(
                    self.points_mut()?
                        .get_mut(index)
                        .ok_or("Select a hull point")?,
                    number(text)?,
                );
            }
            Field::Half(axis) => axis.write(self.half_mut()?, shape_length(text)?),
            Field::Radius | Field::HalfHeight => {
                *self.radius_mut(field == Field::HalfHeight)? = shape_length(text)?;
            }
            Field::Volume => self.drag_mut()?.displaced_volume_m3 = optional(text)?,
            Field::LinearDrag => {
                self.drag_mut()?.linear_drag = bounded(text, "Linear drag", config::WATER_DRAG)?;
            }
            Field::AngularDrag => {
                self.drag_mut()?.angular_drag = bounded(text, "Angular drag", config::WATER_DRAG)?;
            }
            Field::DraftDepth => self.float_mut()?.draft = number(text)?,
            Field::Bob => self.float_mut()?.bob = number(text)?,
            Field::BobSeconds => self.float_mut()?.bob_seconds = number(text)?,
            Field::Heel => self.float_mut()?.heel_degrees = number(text)?,
            Field::HeelSeconds => self.float_mut()?.heel_seconds = number(text)?,
            Field::Phase => self.float_mut()?.phase = optional(text)?,
            Field::Name => self.properties.display_name = string(),
            Field::SourceLength => {
                let length = number(text)?;
                self.span_mut()?.source_length = length;
                Axis::X.write(
                    self.properties
                        .size
                        .as_mut()
                        .ok_or("Span requires a contact size")?,
                    length,
                );
            }
            Field::Length => self.span_mut()?.length = number(text)?,
            Field::Rise => self.span_mut()?.rise = number(text)?,
            Field::Chimney => self.properties.chimney_height = optional(text)?,
            Field::Texture => {
                if !text.is_empty() {
                    self.asset_allowed(super::List::Texture)?;
                    if crate::editor::browser::character_sheet(catalog, text).is_none() {
                        return Err("Choose an installed fitted character texture or clear for the original.".into());
                    }
                }
                self.properties.character_texture = string();
            }
            Field::Slot => self.select_slot(text)?,
            Field::Material => self.assign_material(text, catalog)?,
            Field::EmissionColor(axis) => {
                axis.write(&mut self.emission_mut()?.color, number(text)?);
            }
            Field::Emission => self.emission_mut()?.intensity = number(text)?,
            Field::LightOffset(axis) => axis.write(&mut self.light_mut()?.offset, number(text)?),
            Field::LightAngle => self.light_mut()?.rotation_degrees = number(text)?,
            Field::LightColor(axis) => {
                let light = self.light_mut()?;
                let mut color = light
                    .color
                    .unwrap_or(crate::engine::lighting::DEFAULT_LIGHT_COLOR)
                    .to_array();
                axis.write(&mut color, number(text)?);
                light.color = Some(color.into());
            }
            Field::Intensity => self.light_mut()?.intensity = optional(text)?,
            Field::Range => self.light_mut()?.range = optional(text)?,
            Field::HalfWidth => self.light_mut()?.half_width = Some(number(text)?),
            Field::HalfDepth => self.light_mut()?.half_depth = Some(number(text)?),
            Field::LightLength => self.light_mut()?.length = Some(number(text)?),
        }
        Ok(())
    }
}
