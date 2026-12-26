//! Light circuits, fixture fields and local-source admission.

use crate::engine::level::LevelDef;

fn validate_light_circuits(level: &LevelDef) -> Result<(), String> {
    let mut states = std::collections::BTreeMap::new();
    for (i, light) in level.ceiling_lights.iter().enumerate() {
        if let Some(group) = light.switch_group.as_deref() {
            if !light.switchable || group.trim().is_empty() || group.len() > 64 {
                return Err(format!(
                    "Ceiling light {i} switch_group needs a switchable fixture and a nonempty name of at most 64 bytes"
                ));
            }
            if states
                .insert(group, light.enabled)
                .is_some_and(|enabled| enabled != light.enabled)
            {
                return Err(format!(
                    "Ceiling light {i} switch_group members must share initial power"
                ));
            }
        }
    }
    validate_prop_light_circuits(level, states)?;
    validate_power_switches(level)?;
    Ok(())
}

/// A circuit has one initial power state, independent of graphics quality.
fn validate_prop_light_circuits<'a>(
    level: &'a LevelDef,
    mut states: std::collections::BTreeMap<&'a str, bool>,
) -> Result<(), String> {
    let panel_circuits: std::collections::BTreeSet<_> =
        crate::engine::electrical_panel::circuit_names(level).collect();
    for (index, prop) in level.props.iter().enumerate() {
        let Some(group) = prop.switch_group.as_deref() else {
            continue;
        };
        if panel_circuits.contains(group) {
            return Err(format!(
                "Prop {index} cannot join an electrical panel's fixture circuit"
            ));
        }
        let Some(control) = prop.light_control().filter(|control| control.switchable) else {
            return Err(format!(
                "Prop {index} switch_group requires a switchable light component on a fixed prop"
            ));
        };
        if group.trim().is_empty() || group.len() > 64 {
            return Err(format!(
                "Prop {index} switch_group needs a nonempty name of at most 64 bytes"
            ));
        }
        let state = control.enabled;
        if states.get(group).is_some_and(|other| *other != state) {
            return Err(format!(
                "Prop {index} switch_group members must share initial power"
            ));
        }
        let _previous = states.insert(group, state);
    }
    Ok(())
}

/// Ceiling/wall fixture position, intensity, colour and mounting height.
pub(super) fn validate_ceiling_lights(level: &LevelDef) -> Result<(), String> {
    validate_light_circuits(level)?;
    for (i, light) in level.ceiling_lights.iter().enumerate() {
        if !light.ultraviolet.is_finite() || !(0.0..=8.0).contains(&light.ultraviolet) {
            return Err(format!(
                "Ceiling light {i} ultraviolet must be finite and between 0 and 8"
            ));
        }
        if light.caustics == Some(true) && !light.supports_caustics() {
            return Err(format!(
                "Ceiling light {i} caustics is supported only by pool round/wall fixture families"
            ));
        }
        if !light.x.is_finite() || !light.z.is_finite() || !light.rotation_degrees.is_finite() {
            return Err(format!(
                "Ceiling light {i} position and rotation must be finite numbers"
            ));
        }
        // The optional fixture intensity (`brightness`, also accepted as
        // `intensity`). Omitted means the standard 1.0 fixture; negative or
        // non-finite values are rejected, high values are clamped while baking.
        if let Some(brightness) = light.brightness {
            if !brightness.is_finite() {
                return Err(format!(
                    "Ceiling light {i} intensity must be a finite number"
                ));
            }
            if brightness < 0.0 {
                return Err(format!("Ceiling light {i} intensity cannot be negative"));
            }
        }
        // The optional emitted colour. Omitted means the standard warm
        // fixture; channels outside `[0, 1]` or non-finite values are
        // malformed data, exactly like a negative intensity.
        if let Some(color) = light.color
            && !color.is_valid()
        {
            return Err(format!(
                "Ceiling light {i} colour channels must be finite numbers between 0 and {}",
                crate::engine::lighting::MAX_LIGHT_COLOR
            ));
        }
        // A wall fixture is authored at its own world height. A ceiling
        // fixture normally derives its height from the ceiling, but may author
        // a world `y` to mount at a chosen height (a stacked building uses it
        // to pick a storey); either way an authored height must be finite.
        if light.mount == crate::engine::level::LightMount::Wall {
            match light.y {
                Some(y) if y.is_finite() => {}
                Some(_) => {
                    return Err(format!(
                        "Wall light {i} height (`y`) must be a finite number"
                    ));
                }
                None => {
                    return Err(format!(
                        "Wall light {i} needs a world height (`y`); a wall fixture cannot \
                         derive one from the ceiling"
                    ));
                }
            }
        }
        if let Some(y) = light.y
            && !y.is_finite()
        {
            return Err(format!(
                "Ceiling light {i} height (`y`) must be a finite number when authored"
            ));
        }
        // Optional range/falloff: a fixture may shape its own pool, but
        // malformed numbers are rejected rather than silently clamped, exactly
        // like an intensity.
        if let Some(range) = light.range
            && !(range.is_finite() && range > 0.0)
        {
            return Err(format!(
                "Ceiling light {i} range must be a positive finite number of metres"
            ));
        }
        // The optional independent emissive strength of the visible face.
        if let Some(emission) = light.emission
            && !(emission.is_finite() && emission >= 0.0)
        {
            return Err(format!(
                "Ceiling light {i} emission must be a finite number that is not negative"
            ));
        }
    }
    Ok(())
}

/// Check the retained source budget without constructing a source array.
fn validate_light_source_counts(counts: impl IntoIterator<Item = usize>) -> Result<(), String> {
    counts.into_iter().try_fold(0_u64, |count, next| {
        let total = count.saturating_add(u64::try_from(next).unwrap_or(u64::MAX));
        if total > crate::engine::level::MAX_LEVEL_LIGHT_SOURCES {
            Err(format!("Level declares {total} local light sources; the limit is {} including disabled sources", crate::engine::level::MAX_LEVEL_LIGHT_SOURCES))
        } else { Ok(total) }
    }).map(|_| ())
}

/// Validate the generic light sources a placed object owns.
///
/// These are the engine-level lights of [`crate::engine::lighting::LightSource`]: a
/// shape, a local offset, a colour and a pool. A malformed light is a level
/// error — unlike an unknown prop model, which degrades to a placeholder box —
/// because a light is authored data the engine can check completely.
pub(super) fn validate_prop_lights(level: &LevelDef) -> Result<(), String> {
    validate_light_source_counts(
        level
            .ceiling_lights
            .iter()
            .map(crate::engine::level::LightFixtureDef::source_count)
            .chain(level.props.iter().map(|prop| prop.lights.len())),
    )?;
    for (i, prop) in level.props.iter().enumerate() {
        crate::engine::level::LightDef::validate_attached(&prop.lights, format_args!("Prop {i}"))?;
    }
    Ok(())
}

fn validate_power_switches(level: &LevelDef) -> Result<(), String> {
    for (index, prop) in level.props.iter().enumerate() {
        if let Some(group) = prop.light_switch.as_deref() {
            if prop.electrical_panel.is_some()
                && level.props.iter().enumerate().any(|(other, candidate)| {
                    index != other && candidate.light_switch.as_deref() == Some(group)
                })
            {
                return Err(format!(
                    "Prop {index} electrical panel must be the only power switch for its circuit"
                ));
            }
            if prop.physics.is_some()
                || prop.float.is_some()
                || prop.animated_door.is_some()
                || !prop.components.iter().any(|component| {
                    matches!(
                        component,
                        crate::engine::level::ComponentDef::Interactable {
                            enabled: true,
                            prompt: _,
                            reach: _,
                            label: _
                        }
                    )
                })
                || !level
                    .ceiling_lights
                    .iter()
                    .any(|fixture| fixture.switch_group.as_deref() == Some(group))
            {
                return Err(format!(
                    "Prop {index} circuit switch needs a fixed enabled interactable and an existing fixture circuit"
                ));
            }
        }
    }
    Ok(())
}
