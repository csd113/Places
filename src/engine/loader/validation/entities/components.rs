//! Component values, carry eligibility and referenced audio and effect assets.

use super::EntityFacts;
use crate::engine::entities::sequences::SequenceStepDef;
use crate::engine::level::{ActionDef, ComponentDef, LevelDef};
use glam::Vec3;
use std::collections::HashSet;

/// Largest authored lifetime a `lifetime` component may declare, in seconds.
///
/// A bound, not a tuning knob: a lifetime exists to remove a temporary or
/// spawned entity, and one that can outlive an hour-long session is a typo
/// (or an entity that never expires) that would pin its spawn slot for the
/// whole run. The runtime reaps the entity at expiry.
pub const MAX_LIFETIME_SECONDS: f32 = 3600.0;

/// Validates one record's components and records the capabilities they grant.
///
/// A component kind that only makes sense once per entity may appear at most
/// once; `state` is the one repeatable kind, and then only with a distinct,
/// non-empty name. Every authored value is checked here, so a component that
/// could never behave is a named error instead of a runtime no-op.
pub(super) fn validate_components<'a>(
    context: &str,
    components: &'a [ComponentDef],
    facts: &mut EntityFacts<'a>,
) -> Result<(), String> {
    let mut singles: HashSet<&'static str> = HashSet::new();
    let mut state_names: HashSet<&'a str> = HashSet::new();
    for (i, component) in components.iter().enumerate() {
        if let ComponentDef::State { name, value: _ } = component {
            let state_name = name.trim();
            if state_name.is_empty() {
                return Err(format!(
                    "{context} `state` component {i} must name a non-empty state"
                ));
            }
            if !state_names.insert(state_name) {
                return Err(format!(
                    "{context} declares two `state` components named `{state_name}`; state names must be unique per entity"
                ));
            }
        } else {
            let kind = component.kind();
            if !singles.insert(kind) {
                return Err(format!(
                    "{context} declares more than one `{kind}` component; only `state` components may repeat, with distinct names"
                ));
            }
        }
        validate_component_value(context, i, component, facts)?;
    }
    validate_moving_components(context, components)?;
    facts.state_names = state_names;
    Ok(())
}

/// The carry reference is a placed item identity, for placed and spawned actors.
pub(super) fn validate_carry_items(
    context: &str,
    components: &[ComponentDef],
    level: &LevelDef,
    prop_ids: &[String],
) -> Result<(), String> {
    for component in components {
        if let ComponentDef::Carry(carry) = component
            && !level.props.iter().zip(prop_ids).any(|(item, identity)| {
                identity == &carry.item
                    && item.is_physics_movable()
                    && item
                        .physics
                        .as_ref()
                        .is_some_and(crate::engine::physics::PhysicsDef::allows_npc_carry)
            })
        {
            return Err(format!(
                "{context} carry item '{}' must name an authored movable pickup prop",
                carry.item
            ));
        }
    }
    Ok(())
}

/// Cross-component physical requirements for anchored or navigating actors.
fn validate_moving_components(context: &str, components: &[ComponentDef]) -> Result<(), String> {
    let has_ai = components
        .iter()
        .any(|component| matches!(component, ComponentDef::Ai(_)));
    let has_body = components.iter().any(|component| {
        matches!(
            component,
            ComponentDef::NavAgent {
                radius: _,
                speed_mps: _,
                height: _,
                step_height: _,
                max_slope: _
            }
        )
    });
    if !has_ai
        && components
            .iter()
            .any(|component| matches!(component, ComponentDef::Carry(_)))
    {
        return Err(format!(
            "{context} authors carry without an AI locomotion owner"
        ));
    }
    if has_ai && !has_body {
        return Err(format!(
            "{context} authors an `ai` component without a `nav_agent` body; an agent needs \
             the physical profile its baked navigation class is selected by"
        ));
    }
    if !has_ai
        && components
            .iter()
            .any(|component| matches!(component, ComponentDef::LightResponse(_)))
    {
        return Err(format!(
            "{context} authors `light_response` without an `ai` component; the response needs an AI locomotion owner"
        ));
    }
    if let Some(radius) = components.iter().find_map(|component| {
        if let ComponentDef::NavAgent {
            radius,
            speed_mps: _,
            height: _,
            step_height: _,
            max_slope: _,
        } = component
        {
            Some(*radius)
        } else {
            None
        }
    }) {
        for component in components {
            if let ComponentDef::Ai(def) = component
                && let Some(area) = def.home_bounds
            {
                let bounds = area.nav_bounds(radius);
                if area.width <= radius * 2.0
                    || area.depth <= radius * 2.0
                    || def
                        .hide_anchors
                        .iter()
                        .any(|anchor| !bounds.contains(Vec3::from_array(*anchor)))
                {
                    return Err(format!(
                        "{context} `ai` home_bounds must contain the body and every hide anchor with radius clearance"
                    ));
                }
            }
        }
    }
    // AI translates the placement-local anchor; its frame retains the same
    // analytic balloon pose. Routes/float remain excluded at the prop boundary.
    Ok(())
}

/// One component's authored values, and the capability it grants.
#[expect(clippy::too_many_lines, reason = "one match arm per component kind")] // one match arm per component kind
fn validate_component_value<'a>(
    context: &str,
    i: usize,
    component: &'a ComponentDef,
    facts: &mut EntityFacts<'a>,
) -> Result<(), String> {
    match component {
        ComponentDef::Health {
            max_hp,
            starting_hp,
            immortal: _,
        } => {
            let _validated = crate::engine::health::HealthState::new(*starting_hp, *max_hp)
                .map_err(|error| format!("{context}: {error}"))?;
        }
        ComponentDef::Interactable {
            prompt,
            reach,
            enabled,
            label,
        } => {
            if prompt
                .as_deref()
                .is_some_and(|prompt_text| prompt_text.trim().is_empty())
            {
                return Err(format!(
                    "{context} `interactable` component {i} prompt must not be blank when \
                     specified"
                ));
            }
            if label
                .as_deref()
                .is_some_and(|label_text| label_text.trim().is_empty())
            {
                return Err(format!(
                    "{context} `interactable` component {i} label must not be blank when \
                     specified"
                ));
            }
            if let Some(reach_m) = reach
                && !(reach_m.is_finite()
                    && *reach_m > 0.0
                    && *reach_m <= crate::engine::interact::MAX_INTERACTION_REACH_M)
            {
                return Err(format!(
                    "{context} `interactable` component {i} reach ({reach_m:?} m) must be \
                     between 0 and {} metres",
                    crate::engine::interact::MAX_INTERACTION_REACH_M
                ));
            }
            facts.has_interactable = true;
            facts.interactable_enabled = *enabled;
        }
        ComponentDef::Animation {
            clip,
            speed: _,
            looped: _,
            playing: _,
        } => {
            if clip.trim().is_empty() {
                return Err(format!(
                    "{context} `animation` component {i} clip must not be blank"
                ));
            }
            facts.has_animation = true;
        }
        ComponentDef::Audio {
            sound,
            gain,
            looped: _,
            enabled: _,
            playing: _,
            time_domain: _,
        } => {
            if sound.trim().is_empty() {
                return Err(format!(
                    "{context} `audio` component {i} sound must not be blank"
                ));
            }
            if !gain.is_finite() || !(0.0..=1.0).contains(gain) {
                return Err(format!(
                    "{context} `audio` component {i} gain must be finite and within 0..=1"
                ));
            }
            facts.has_audio = true;
        }
        ComponentDef::Light {
            emission_scale,
            switchable,
            enabled: _,
        } => {
            if !emission_scale.is_finite() || *emission_scale < 0.0 {
                return Err(format!(
                    "{context} `light` component {i} emission_scale ({emission_scale:?}) \
                     must be a finite number that is not negative"
                ));
            }
            if *switchable && !facts.is_prop {
                return Err(format!(
                    "{context} `light` component {i} switching requires a fixed placed prop"
                ));
            }
            facts.has_light = true;
            facts.light_switchable = *switchable;
        }
        ComponentDef::Material { variants, current } => {
            if variants.is_empty() {
                return Err(format!(
                    "{context} `material` component {i} must declare at least one variant"
                ));
            }
            let mut names: HashSet<&str> = HashSet::new();
            for (j, variant) in variants.iter().enumerate() {
                let name = variant.name.trim();
                if name.is_empty() {
                    return Err(format!(
                        "{context} `material` component {i} variant {j} must name a \
                         non-empty variant"
                    ));
                }
                if !names.insert(name) {
                    return Err(format!(
                        "{context} `material` component {i} declares variant `{name}` twice; \
                         variant names must be unique"
                    ));
                }
                if !variant.emission_scale.is_finite() || variant.emission_scale < 0.0 {
                    return Err(format!(
                        "{context} `material` component {i} variant `{name}` emission_scale \
                         ({:?}) must be a finite number that is not negative",
                        variant.emission_scale
                    ));
                }
                facts.material_variants.push(name);
            }
            if let Some(current_name) = current {
                let trimmed_current = current_name.trim();
                if trimmed_current.is_empty() {
                    return Err(format!(
                        "{context} `material` component {i} current must not be blank when \
                         specified"
                    ));
                }
                if !names.contains(trimmed_current) {
                    return Err(format!(
                        "{context} `material` component {i} current `{trimmed_current}` is not one \
                         of its variants"
                    ));
                }
            }
            facts.has_material = true;
        }
        ComponentDef::Lifetime { seconds } => {
            if !seconds.is_finite() || *seconds <= 0.0 || *seconds > MAX_LIFETIME_SECONDS {
                return Err(format!(
                    "{context} `lifetime` component {i} seconds ({seconds:?}) must be a \
                     finite number between 0 and {MAX_LIFETIME_SECONDS}"
                ));
            }
        }
        ComponentDef::NavAgent {
            radius,
            speed_mps,
            height,
            step_height,
            max_slope,
        } => {
            let valid = radius.is_finite()
                && *radius > 0.0
                && speed_mps.is_finite()
                && *speed_mps > 0.0
                && height.is_finite()
                && *height > 0.0
                && step_height.is_finite()
                && *step_height > 0.0
                && max_slope.is_finite()
                && *max_slope > 0.0;
            if !valid {
                return Err(format!(
                    "{context} `nav_agent` component {i} radius, speed_mps, height, \
                     step_height and max_slope must be finite and positive"
                ));
            }
        }
        ComponentDef::Ai(def) => {
            facts.has_ai = true;
            if !def.is_valid() {
                return Err(format!(
                    "{context} `ai` component {i} has an invalid behavior, speed, range, tag, home_bounds, shelter or clip"
                ));
            }
        }
        ComponentDef::Carry(def) => {
            facts.has_carry = true;
            if !def.is_valid() {
                return Err(format!(
                    "{context} carry component {i} requires bounded names, offsets within 2 m and rotations within 360 degrees"
                ));
            }
        }
        ComponentDef::LightResponse(def) => {
            if !def.is_valid() {
                return Err(format!(
                    "{context} `light_response` component {i} requires finite 0 < exit_intensity <= enter_intensity <= 8 and release_seconds in 0..=1"
                ));
            }
        }
        ComponentDef::Fade(def) => {
            if !def.period_seconds.is_finite()
                || def.period_seconds <= 0.0
                || def.period_seconds > crate::engine::level::MAX_FADE_PERIOD_SECONDS
            {
                return Err(format!(
                    "{context} `fade` component {i} period_seconds ({:?}) must be a finite \
                     number between 0 and {}",
                    def.period_seconds,
                    crate::engine::level::MAX_FADE_PERIOD_SECONDS
                ));
            }
            if let Some(phase) = def.phase
                && !(phase.is_finite() && (0.0..=1.0).contains(&phase))
            {
                return Err(format!(
                    "{context} `fade` component {i} phase ({phase:?}) must be a finite number \
                     between 0 and 1"
                ));
            }
            for (name, value) in [
                ("min_opacity", def.min_opacity),
                ("max_opacity", def.max_opacity),
            ] {
                if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                    return Err(format!(
                        "{context} `fade` component {i} {name} ({value:?}) must be a finite \
                         number between 0 and 1"
                    ));
                }
            }
            if def.min_opacity > def.max_opacity {
                return Err(format!(
                    "{context} `fade` component {i} min_opacity ({:?}) must not exceed \
                     max_opacity ({:?})",
                    def.min_opacity, def.max_opacity
                ));
            }
            // The proximity contract is all-or-nothing: both radii, in order,
            // and the two fade times only alongside them.
            match (def.near_radius, def.far_radius) {
                (None, None) => {
                    if def.fade_out_seconds.is_some() || def.fade_in_seconds.is_some() {
                        return Err(format!(
                            "{context} `fade` component {i} authors fade_out_seconds/\
                             fade_in_seconds without near_radius and far_radius"
                        ));
                    }
                }
                (Some(near), Some(far)) => {
                    if !near.is_finite() || near <= 0.0 {
                        return Err(format!(
                            "{context} `fade` component {i} near_radius ({near:?}) must be a \
                             finite number greater than 0"
                        ));
                    }
                    if !far.is_finite() || far <= near {
                        return Err(format!(
                            "{context} `fade` component {i} far_radius ({far:?}) must be a \
                             finite number greater than near_radius ({near:?})"
                        ));
                    }
                    for (name, value) in [
                        ("fade_out_seconds", def.fade_out_seconds),
                        ("fade_in_seconds", def.fade_in_seconds),
                    ] {
                        if let Some(coefficient) = value
                            && (!coefficient.is_finite()
                                || coefficient <= 0.0
                                || coefficient > crate::engine::level::MAX_FADE_SECONDS)
                        {
                            return Err(format!(
                                "{context} `fade` component {i} {name} ({coefficient:?}) must be a \
                                 finite number between 0 and {}",
                                crate::engine::level::MAX_FADE_SECONDS
                            ));
                        }
                    }
                }
                (Some(_), None) => {
                    return Err(format!(
                        "{context} `fade` component {i} authors near_radius without far_radius"
                    ));
                }
                (None, Some(_)) => {
                    return Err(format!(
                        "{context} `fade` component {i} authors far_radius without near_radius"
                    ));
                }
            }
        }
        ComponentDef::Balloon(def) => {
            if !facts.is_prop && !facts.is_spawn_template {
                return Err(format!(
                    "{context} `balloon` component {i} requires a prop or spawn template"
                ));
            }
            if let Some((field, bound)) = def.invalid_field() {
                return Err(format!(
                    "{context} `balloon` component {i} {field} must be finite within {bound}"
                ));
            }
        }
        ComponentDef::Glow(def) => {
            if !def
                .color
                .iter()
                .all(|channel| channel.is_finite() && (0.0..=1.0).contains(channel))
            {
                return Err(format!(
                    "{context} `glow` component {i} color ({:?}) must be three finite channels \
                     between 0 and 1",
                    def.color
                ));
            }
            if !def.intensity.is_finite()
                || !(0.0..=crate::engine::level::MAX_GLOW_INTENSITY).contains(&def.intensity)
            {
                return Err(format!(
                    "{context} `glow` component {i} intensity ({:?}) must be a finite number \
                     between 0 and {}",
                    def.intensity,
                    crate::engine::level::MAX_GLOW_INTENSITY
                ));
            }
            if !def.range.is_finite()
                || !(crate::engine::level::MIN_GLOW_RANGE_M
                    ..=crate::engine::level::MAX_GLOW_RANGE_M)
                    .contains(&def.range)
            {
                return Err(format!(
                    "{context} `glow` component {i} range ({:?}) must be a finite number \
                     between {} and {} metres",
                    def.range,
                    crate::engine::level::MIN_GLOW_RANGE_M,
                    crate::engine::level::MAX_GLOW_RANGE_M
                ));
            }
            if def
                .socket
                .as_deref()
                .is_some_and(|socket| socket.trim().is_empty())
            {
                return Err(format!(
                    "{context} `glow` component {i} socket must not be blank when specified"
                ));
            }
            if !def.offset.iter().all(|axis| {
                axis.is_finite() && axis.abs() <= crate::engine::level::MAX_GLOW_OFFSET_M
            }) {
                return Err(format!(
                    "{context} `glow` component {i} offset ({:?}) must be three finite numbers \
                     within +/-{} metres",
                    def.offset,
                    crate::engine::level::MAX_GLOW_OFFSET_M
                ));
            }
        }
        ComponentDef::NpcPistol(_)
        | ComponentDef::State { name: _, value: _ }
        | ComponentDef::Steam { enabled: _ }
        | ComponentDef::Water { enabled: _ }
        | ComponentDef::NavObstacle {
            size: _,
            affects_nav: _,
        } => {}
    }
    Ok(())
}

/// Resolves every authored sound request before compilation or package admission.
pub fn authored_audio_references(level: &LevelDef) -> Vec<&str> {
    let components = level
        .props
        .iter()
        .flat_map(|prop| &prop.components)
        .chain(level.doors.iter().flat_map(|door| &door.components))
        .chain(
            level
                .spawn_templates
                .iter()
                .flat_map(|template| &template.components),
        );
    let mut sounds: Vec<&str> = components
        .filter_map(|component| {
            if let ComponentDef::Audio {
                sound,
                gain: _,
                looped: _,
                enabled: _,
                playing: _,
                time_domain: _,
            } = component
            {
                Some(sound.as_str())
            } else {
                None
            }
        })
        .collect();
    sounds.extend(
        level
            .sound_emitters
            .iter()
            .map(|emitter| emitter.sound.as_str()),
    );
    let binding_groups = level.all_bindings();
    let binding_actions = binding_groups
        .iter()
        .flat_map(|bindings| bindings.iter())
        .flat_map(|binding| &binding.actions);
    let sequence_actions = level
        .sequences
        .iter()
        .flat_map(|sequence| &sequence.steps)
        .filter_map(|step| {
            if let SequenceStepDef::Action { action } = step {
                Some(action)
            } else {
                None
            }
        });
    sounds.extend(
        binding_actions
            .chain(sequence_actions)
            .filter_map(|action| {
                if let ActionDef::PlaySound {
                    sound: Some(sound),
                    target: _,
                    looped: _,
                } = action
                {
                    Some(sound.as_str())
                } else {
                    None
                }
            }),
    );
    sounds
}

pub(in crate::engine::loader::validation) fn validate_audio_references(
    level: &LevelDef,
) -> Result<(), String> {
    let selected = crate::engine::audio::LevelAudio::from(level);
    if !selected.is_empty() {
        selected.validate_metadata(crate::engine::paths::assets()?)?;
    }
    validate_installed_audio(authored_audio_references(level))
}

pub fn validate_installed_audio<'a>(
    sounds: impl IntoIterator<Item = &'a str>,
) -> Result<(), String> {
    let mut cues = sounds.into_iter().peekable();
    if cues.peek().is_none() {
        return Ok(());
    }
    let root = crate::engine::assets::resolve_asset_root().ok_or_else(|| {
        "Authored audio requires an installed assets/audio/catalog.json".to_string()
    })?;
    let catalog = crate::engine::audio::AudioCatalog::load(&root)?;
    for sound in cues {
        if !catalog.contains(sound) {
            return Err(format!(
                "Unknown authored audio cue `{sound}` in assets/audio/catalog.json"
            ));
        }
    }
    Ok(())
}

pub(in crate::engine::loader::validation) fn validate_sound_emitters(
    level: &LevelDef,
) -> Result<(), String> {
    const MAX_SOUND_EMITTERS: usize = 256;
    if level.sound_emitters.len() > MAX_SOUND_EMITTERS {
        return Err(format!(
            "Level contains too many sound emitters (limit: {MAX_SOUND_EMITTERS})"
        ));
    }
    for (index, emitter) in level.sound_emitters.iter().enumerate() {
        if emitter.attenuation.is_some_and(|[near, far]| {
            !near.is_finite() || !far.is_finite() || near < 0.0 || far <= near || far > 1_000.0
        }) {
            return Err(format!(
                "Sound emitter {index} attenuation requires 0 <= near < far <= 1000 metres"
            ));
        }
        if [emitter.x, emitter.y, emitter.z]
            .iter()
            .any(|value| !value.is_finite())
            || !emitter.gain.is_finite()
            || !(0.0..=1.0).contains(&emitter.gain)
            || emitter.sound.trim().is_empty()
        {
            return Err(format!(
                "Sound emitter {index} needs finite world coordinates, gain in 0..=1, and a sound cue"
            ));
        }
    }
    Ok(())
}

/// Effects: count, kind, bounds and material.
pub(in crate::engine::loader::validation) fn validate_effects(
    level: &LevelDef,
) -> Result<(), String> {
    if level.effects.len() > crate::engine::level::MAX_LEVEL_EFFECTS {
        return Err(format!(
            "Level contains too many effects: {} (limit: {})",
            level.effects.len(),
            crate::engine::level::MAX_LEVEL_EFFECTS
        ));
    }
    for (i, effect) in level.effects.iter().enumerate() {
        if !effect
            .kind
            .eq_ignore_ascii_case(crate::engine::level::EFFECT_KIND_STEAM)
        {
            return Err(format!(
                "Effect {i} has unknown kind `{}`; expected `{}`",
                effect.kind,
                crate::engine::level::EFFECT_KIND_STEAM
            ));
        }
        if !effect.x.is_finite()
            || !effect.y.is_finite()
            || !effect.z.is_finite()
            || !effect.width.is_finite()
            || !effect.depth.is_finite()
            || !effect.height.is_finite()
            || !effect.size.is_finite()
            || !effect.drift.is_finite()
            || !effect.lifetime_seconds.is_finite()
        {
            return Err(format!("Effect {i} parameters must be finite numbers"));
        }
        if effect.width <= 0.0 || effect.depth <= 0.0 || effect.height <= 0.0 || effect.size <= 0.0
        {
            return Err(format!(
                "Effect {i} width, depth, height and size must be positive"
            ));
        }
        if effect.count == 0 || effect.count > crate::engine::level::MAX_EFFECT_PARTICLES {
            return Err(format!(
                "Effect {i} count must be between 1 and {}",
                crate::engine::level::MAX_EFFECT_PARTICLES
            ));
        }
        if effect.drift < 0.0 {
            return Err(format!("Effect {i} drift cannot be negative"));
        }
        if effect.lifetime_seconds <= 0.0 || effect.lifetime_seconds > 60.0 {
            return Err(format!(
                "Effect {i} lifetime_seconds must be between 0 and 60"
            ));
        }
        if let Some(material) = effect.material.as_deref()
            && material.trim().is_empty()
        {
            return Err(format!(
                "Effect {i} material must not be blank when specified"
            ));
        }
    }
    Ok(())
}
