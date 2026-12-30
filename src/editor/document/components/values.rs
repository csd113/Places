//! Typed form parsing and raw JSON addressing, shared by all capability sections.

use super::{Capability, Field, Kind, Target};
use serde_json::{Map, Value};

pub(super) fn read(source: Option<&Value>, field: Field) -> Value {
    let Some(object) = source else {
        return field.fallback();
    };
    let record = match field.target {
        Target::Identity
        | Target::Object
        | Target::Health
        | Target::Tools
        | Target::GameMode
        | Target::ZombieHorde
        | Target::HordeReward
        | Target::Map
        | Target::MapPresentation
        | Target::Spawn
        | Target::Defaults
        | Target::Presentation
        | Target::Fog => Some(object),
        Target::NewState => None,
        Target::Physics => object.get("physics"),
        Target::Filter => object.get("filter"),
        Target::Component(kind) => {
            object
                .get("components")
                .and_then(Value::as_array)
                .and_then(|entries| {
                    entries
                        .iter()
                        .find(|entry| entry.get("component").and_then(Value::as_str) == Some(kind))
                })
        }
        Target::Variant(index) => Capability::Material
            .record(object)
            .and_then(|item| item.get("variants"))
            .and_then(|variants| variants.get(index)),
        Target::State(index) => object
            .get("components")
            .and_then(|entries| entries.get(index)),
        Target::Light(index) => object.get("lights").and_then(|entries| entries.get(index)),
        Target::Binding(index) => object
            .get("bindings")
            .and_then(|entries| entries.get(index)),
        Target::Condition(binding, index) => object
            .get("bindings")
            .and_then(|entries| entries.get(binding))
            .and_then(|entry| entry.get("when"))
            .and_then(|entries| entries.get(index)),
    };
    if field.target == Target::Component("fade") && field.key == "proximity" {
        return Value::Bool(
            record
                .and_then(|item| item.get("near_radius"))
                .is_some_and(Value::is_number),
        );
    }
    let value = record
        .and_then(|entry| entry.get(field.key))
        .cloned()
        .unwrap_or_else(|| field.fallback());
    if field.target == Target::Filter && field.key == "held" {
        return value.as_bool().map_or_else(
            || "any".into(),
            |held| if held { "held".into() } else { "unheld".into() },
        );
    }
    if field.target == Target::MapPresentation && value.is_null() {
        return "unlocked".into();
    }
    value
}

pub(super) fn parse(field: Field, text: &str) -> Result<Value, String> {
    if field.optional() && text.trim().is_empty() {
        return Ok(Value::Null);
    }
    match field.kind {
        Kind::Text
            if field.target == Target::Map && field.key == "name" && text.trim().is_empty() =>
        {
            Err("Level name cannot be blank".into())
        }
        Kind::Text => Ok(text.into()),
        Kind::WholeNumber if field.target == Target::Object && field.key == "horde_price" => {
            match text.parse::<u16>() {
                Ok(0) => Ok(Value::Null),
                Ok(price) => Ok(Value::from(price)),
                Err(_) => Err("Enter 1 to 65535 points or 0 to remove the price".into()),
            }
        }
        Kind::InstanceIds => {
            let ids: Vec<String> = serde_json::from_str(text)
                .map_err(|_error| "Choose NPC instances in the target picker.")?;
            serde_json::to_value(ids).map_err(|error| error.to_string())
        }
        Kind::WholeNumber => text.parse::<u16>().map(Value::from).map_err(|_error| {
            match (field.target, field.key) {
                (Target::ZombieHorde, "zombies_per_round") => "Enter a whole number from 1 to 256",
                (Target::ZombieHorde, "points_per_kill") => "Enter whole points from 1 to 1000",
                (Target::HordeReward, "price") => "Enter whole points from 1 to 65535",
                _ => "Enter a whole HP amount from 0 to 65535",
            }
            .into()
        }),
        Kind::Number => {
            let shine = field.target == Target::Defaults && field.key.ends_with("_shine");
            let number: f32 = text.parse().map_err(|_error| "Enter a finite number")?;
            if !number.is_finite() {
                return Err("Enter a finite number".into());
            }
            if shine && !(0.0..=1.0).contains(&number) {
                return Err("Use a shine from 0 to 1, or leave it empty to inherit.".into());
            }
            // The engine consumes finite f32 values. Keep the editor's decimal
            // spelling instead of widening a rounded f32 to an f64.
            text.parse::<serde_json::Number>()
                .or_else(|_| number.to_string().parse())
                .map(Value::Number)
                .map_err(|_error| "Enter a finite number".into())
        }
        Kind::Bool => text
            .parse::<bool>()
            .map(Value::Bool)
            .map_err(|_error| "Choose true or false".into()),
        Kind::Choice(choices) => {
            if !choices.contains(&text) {
                return Err("Choose a listed option".into());
            }
            if field.target == Target::MapPresentation && text == "unlocked" {
                return Ok(Value::Null);
            }
            if field.target == Target::Filter && field.key == "held" {
                return Ok(match text {
                    "held" => Value::Bool(true),
                    "unheld" => Value::Bool(false),
                    _ => Value::Null,
                });
            }
            Ok(text.into())
        }
        Kind::Vector => {
            let vector: [f32; 3] = serde_json::from_str(text)
                .map_err(|_error| "Enter three finite numbers separated by commas.")?;
            if vector.iter().any(|value| !value.is_finite()) {
                return Err("Vector must contain finite numbers".into());
            }
            if field.target == Target::Component("nav_obstacle")
                && vector.iter().any(|axis| *axis <= 0.0)
            {
                return Err(
                    "Set positive width, height and depth or leave blank for model size.".into(),
                );
            }
            serde_json::from_str(text).map_err(|error| error.to_string())
        }
        Kind::State => {
            let state =
                serde_json::from_str::<crate::engine::entities::components::StateValue>(text)
                    .map_err(|_error| "Enter true, false, an integer, a decimal or text")?;
            if matches!(state, crate::engine::entities::components::StateValue::Float(number) if !number.is_finite())
            {
                return Err("Use a finite state value.".into());
            }
            serde_json::from_str(text).map_err(|error| error.to_string())
        }
    }
}

pub(super) fn record_mut(
    object: &mut Map<String, Value>,
    target: Target,
) -> Result<&mut Map<String, Value>, String> {
    let record = match target {
        Target::Identity
        | Target::Object
        | Target::Health
        | Target::Tools
        | Target::GameMode
        | Target::ZombieHorde
        | Target::Map
        | Target::MapPresentation
        | Target::Spawn
        | Target::Defaults
        | Target::Presentation
        | Target::Fog => return Ok(object),
        Target::HordeReward => object.get_mut("horde_reward"),
        Target::NewState => None,
        Target::Physics => object.get_mut("physics"),
        Target::Filter => object.get_mut("filter"),
        Target::Component(kind) => object
            .get_mut("components")
            .and_then(Value::as_array_mut)
            .and_then(|entries| {
                entries
                    .iter_mut()
                    .find(|entry| entry.get("component").and_then(Value::as_str) == Some(kind))
            }),
        Target::Variant(index) => record_mut(object, Target::Component("material"))?
            .get_mut("variants")
            .and_then(|variants| variants.get_mut(index)),
        Target::State(index) => object
            .get_mut("components")
            .and_then(|entries| entries.get_mut(index)),
        Target::Light(index) => object
            .get_mut("lights")
            .and_then(|entries| entries.get_mut(index)),
        Target::Binding(index) => object
            .get_mut("bindings")
            .and_then(|entries| entries.get_mut(index)),
        Target::Condition(binding, index) => object
            .get_mut("bindings")
            .and_then(|entries| entries.get_mut(binding))
            .and_then(|entry| entry.get_mut("when"))
            .and_then(|entries| entries.get_mut(index)),
    };
    record
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "This capability or event no longer exists; select it again".into())
}
