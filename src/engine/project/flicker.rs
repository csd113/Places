//! Source-side illumination flicker metadata, shared before editor and compiler work.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::level::LevelDef;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Flicker {
    pub enabled: bool,
    pub circuit: bool,
    pub autostart: bool,
    pub steady: f32,
    pub dark: f32,
    pub gap: f32,
    pub pulses: u8,
    pub delay: f32,
}
impl Default for Flicker {
    fn default() -> Self {
        Self {
            enabled: false,
            circuit: false,
            autostart: true,
            steady: 3.0,
            dark: 0.12,
            gap: 0.1,
            pulses: 1,
            delay: 0.0,
        }
    }
}
impl Flicker {
    pub fn validate(&self) -> Result<(), String> {
        for (label, value, minimum, maximum) in [
            ("Steady seconds", self.steady, 0.1, 300.0),
            ("Dark seconds", self.dark, 0.05, 300.0),
            ("Burst gap seconds", self.gap, 0.05, 30.0),
            ("Start delay seconds", self.delay, 0.0, 3600.0),
        ] {
            if !value.is_finite() || !(minimum..=maximum).contains(&value) {
                return Err(format!("{label} must be {minimum} to {maximum}"));
            }
        }
        if !(1..=8).contains(&self.pulses) {
            return Err("Burst count must be 1 to 8".into());
        }
        Ok(())
    }
}

pub fn members(level: &LevelDef, index: usize, circuit: bool) -> Result<Vec<usize>, String> {
    let lights = &level.ceiling_lights;
    let selected = lights
        .get(index)
        .ok_or("Selected fixture no longer exists")?;
    if !circuit {
        if selected.switch_group.is_some() {
            return Err("This fixture belongs to a shared circuit. Choose Circuit, or clear Shared circuit in Configure > Components > Light controller first.".into());
        }
        return Ok(vec![index]);
    }
    let group = selected
        .switch_group
        .as_ref()
        .ok_or("Set Shared circuit in Configure > Components > Light controller first")?;
    if level
        .props
        .iter()
        .any(|p| p.switch_group.as_ref() == Some(group))
    {
        return Err("This circuit includes prop lights. The flicker controller needs a fixture-only circuit.".into());
    }
    let members: Vec<_> = lights
        .iter()
        .enumerate()
        .filter_map(|(i, light)| (light.switch_group.as_ref() == Some(group)).then_some(i))
        .collect();
    if members
        .iter()
        .filter_map(|i| lights.get(*i))
        .any(|l| l.enabled != selected.enabled)
    {
        return Err("Circuit members must have the same authored Casts light state".into());
    }
    Ok(members)
}

fn records(raw: &Value) -> impl Iterator<Item = (usize, &Value)> {
    raw.get("ceiling_lights")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(index, light)| light.get("editor_flicker").map(|meta| (index, meta)))
}

/// Scan the other controllers once, even when a single switch owns many fixtures.
#[must_use]
pub fn overlaps(
    raw: &Value,
    owner: Option<usize>,
    requested: &std::collections::BTreeSet<&str>,
) -> bool {
    records(raw).any(|(index, meta)| {
        Some(index) != owner
            && meta.pointer("/settings/enabled").and_then(Value::as_bool) == Some(true)
            && meta
                .get("members")
                .and_then(Value::as_array)
                .is_some_and(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .any(|id| requested.contains(id))
                })
    })
}

pub(super) fn validate(raw: &Value, level: &LevelDef) -> Result<(), String> {
    let mut light_ids = None;
    let mut claimed = std::collections::BTreeSet::new();
    for (index, meta) in records(raw) {
        let field = format!("ceiling_lights[{index}].editor_flicker");
        let settings: Flicker = serde_json::from_value(
            meta.get("settings")
                .cloned()
                .ok_or_else(|| format!("{field}.settings: missing flicker settings"))?,
        )
        .map_err(|error| format!("{field}.settings: {error}"))?;
        settings
            .validate()
            .map_err(|error| format!("{field}.settings: {error}"))?;
        if !settings.enabled {
            continue;
        }
        if level.ceiling_lights.get(index).map(|light| light.enabled)
            != meta.get("authored_on").and_then(Value::as_bool)
        {
            return Err(format!(
                "{field}.authored_on: Disable illumination flicker before changing Casts light, then apply it again."
            ));
        }
        let current = members(level, index, settings.circuit)
            .map_err(|error| format!("{field}.members: {error}"))?;
        let ids = light_ids.get_or_insert_with(|| level.light_instance_ids());
        let expected: Vec<_> = current.iter().filter_map(|i| ids.get(*i)).collect();
        if meta.get("members") != Some(&json!(expected)) {
            return Err(format!(
                "{field}.members: Disable illumination flicker before changing its circuit members or fixture IDs, then apply it again."
            ));
        }
        for member in current {
            if !claimed.insert(member) {
                return Err(format!(
                    "{field}.members: Overlapping illumination flicker controllers"
                ));
            }
            if !level
                .ceiling_lights
                .get(member)
                .is_some_and(|light| light.switchable)
            {
                return Err(format!(
                    "ceiling_lights[{member}].switchable: Disable illumination flicker before clearing Switchable"
                ));
            }
        }
        let path = meta.get("script").and_then(Value::as_str).ok_or_else(|| {
            format!("{field}.script: Enabled flicker requires its linked Luau module")
        })?;
        if !level
            .scripts
            .iter()
            .any(|reference| reference.as_str() == path)
        {
            return Err(format!(
                "{field}.script: Disable illumination flicker before unlinking its module {path:?}"
            ));
        }
    }
    Ok(())
}

// Called after the source metadata has been validated. The editor can still
// edit or save invalid Luau text; only the link must resolve to a project file.
pub(super) fn linked_scripts(raw: &Value) -> impl Iterator<Item = (usize, &str)> {
    records(raw).filter_map(|(index, meta)| {
        if meta.pointer("/settings/enabled").and_then(Value::as_bool) == Some(true) {
            meta.get("script")
                .and_then(Value::as_str)
                .map(|path| (index, path))
        } else {
            None
        }
    })
}
