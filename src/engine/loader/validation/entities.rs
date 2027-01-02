//! One private entity namespace for components, actions and graph validation.

mod actions;
mod bindings;
mod components;
mod sequences;
mod volumes;

use bindings::authored_bindings;
pub(super) use bindings::validate_bindings;
pub use bindings::{BindingRole, BindingTarget, binding_targets};
pub use components::{MAX_LIFETIME_SECONDS, authored_audio_references, validate_installed_audio};
pub(super) use components::{validate_audio_references, validate_effects, validate_sound_emitters};
use components::{validate_carry_items, validate_components};
pub use sequences::collect_sequence_owners;
pub(super) use sequences::{validate_sequences, validate_timers, validate_zero_delay_cycles};
pub use volumes::validate_installed_item_filters;
pub(super) use volumes::validate_volumes;

use super::geometry::rect_overlaps_room;
use crate::engine::entities::logic::{Destination, LogicKind};
use crate::engine::entities::sequences::SequenceStepDef;
use crate::engine::entities::spawn::{
    MAX_LEVEL_SPAWN_GROUPS, MAX_LEVEL_SPAWN_POINTS, MAX_LEVEL_SPAWN_TEMPLATES,
};
use crate::engine::level::{ActionDef, ComponentDef, EventKindName, LevelDef};
use std::collections::{HashMap, HashSet};

/// Every authored id an action or condition can address, with the capability
/// facts those checks need.
///
/// One instance namespace covers props, doors, ceiling fixtures, trigger
/// volumes, timers and spawn points, exactly as the runtime addresses them;
/// sequences, spawn templates and spawn groups are separate resource
/// namespaces. See [`validate_instance_ids`].
#[derive(Default)]
pub(super) struct LevelIndex<'a> {
    lifecycle: HashSet<String>,
    routes: HashSet<&'a str>,
    transitions: HashSet<&'a str>,
    /// Entity instance ids, in authored order, mapped to their capability
    /// facts.
    entities: HashMap<String, EntityFacts<'a>>,
    /// Spawn template ids and the facts a template-born instance carries.
    spawn_templates: HashMap<String, EntityFacts<'a>>,
    /// Authored sequence ids.
    sequences: HashSet<String>,
    /// Authored spawn group ids.
    spawn_groups: HashSet<String>,
    /// Authored spawn point ids.
    spawn_points: HashSet<String>,
    /// Explicit runtime names reserved by authored spawn actions. They can be
    /// watched by an exact entity filter before that entity exists.
    named_spawns: HashSet<&'a str>,
    /// Groups declared by authored movable rigid bodies, separate from spawns.
    physics_reset_groups: HashSet<&'a str>,
    /// Sequence id -> every entity the sequence can run on, discovered from
    /// the authored `start_sequence` sites.
    pub(super) sequence_owners: HashMap<String, Vec<String>>,
    /// The world has two authored weather configurations to toggle between.
    weather_toggleable: bool,
    /// Continuous weather controls can reuse one seed and texture budget.
    weather_blendable: bool,
    weather_cycle: bool,
}

impl<'a> LevelIndex<'a> {
    /// The facts of one addressable entity: a placed record, or the instances
    /// a spawn template creates.
    fn facts_of(&self, id: &str) -> Option<&EntityFacts<'a>> {
        self.entities
            .get(id)
            .or_else(|| self.spawn_templates.get(id))
    }
}

/// What one authored record can do, derived from its kind and components.
///
/// The action, condition and binding checks read only these facts, so a target
/// that resolves always has a known capability set and every failure names the
/// record and the missing capability.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent capability bits, not mutually exclusive states"
)] // independent capability bits, not mutually exclusive states
#[derive(Default)]
struct EntityFacts<'a> {
    /// Diagnostic kind name, e.g. `prop` or `trigger volume`.
    kind: &'static str,
    /// True for a placed prop (the only record with a toggleable label).
    is_prop: bool,
    /// True for a door leaf.
    is_door: bool,
    /// True for a ceiling/wall fixture record.
    is_light_fixture: bool,
    /// True for an authored timer.
    is_timer: bool,
    logic: Option<LogicKind>,
    /// True for an authored trigger volume.
    is_volume: bool,
    /// True for an authored spawn point.
    is_spawn_point: bool,
    /// True for a spawn template (its instances carry the template's facts).
    is_spawn_template: bool,
    /// The entity carries an `interactable` component.
    has_interactable: bool,
    /// The authored `interactable` starts enabled.
    interactable_enabled: bool,
    /// The entity carries an `animation` component.
    has_animation: bool,
    is_feltling: bool,
    /// The entity carries a `light` component.
    has_light: bool,
    /// The entity's light (or fixture) can be switched at runtime.
    light_switchable: bool,
    /// The entity carries a `material` component.
    has_material: bool,
    /// The entity carries an `audio` component.
    has_audio: bool,
    /// Shared planner/mover is present.
    has_ai: bool,
    /// Authored item attachment contract.
    has_carry: bool,
    /// State names the entity authors.
    state_names: HashSet<&'a str>,
    /// Variant names of the entity's `material` component, in authored order.
    material_variants: Vec<&'a str>,
}

impl EntityFacts<'_> {
    /// A record of `kind` with no authored capabilities.
    fn of(kind: &'static str) -> Self {
        Self {
            kind,
            ..Self::default()
        }
    }

    /// True when an action can turn this entity's light on and off.
    const fn light_capable(&self) -> bool {
        self.is_light_fixture || self.has_light
    }
}

/// Stable instance identities, component values and resource namespaces.
///
/// Every placed record shares one instance-id namespace per level: props,
/// doors, ceiling fixtures, trigger volumes, timers and spawn points. An id is
/// authored or deterministically defaulted (see
/// [`crate::engine::level::LevelDef::prop_instance_ids`]); duplicates and malformed
/// values are named errors. Sequence, spawn-template and spawn-group ids are
/// separate resource namespaces with the same uniqueness contract within
/// their own kind.
///
/// The same pass validates every authored component on the records that carry
/// them and builds the capability index the binding checks read.
#[expect(clippy::too_many_lines, reason = "one cohesive id + capability pass")] // one cohesive id + capability pass
pub(super) fn validate_instance_ids(level: &LevelDef) -> Result<LevelIndex<'_>, String> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut first: HashMap<&str, String> = HashMap::new();
    let mut index = LevelIndex {
        routes: level.routes.iter().map(|route| route.id.trim()).collect(),
        transitions: level.transitions.iter().map(String::as_str).collect(),
        named_spawns: named_spawn_ids(level),
        physics_reset_groups: level.physics_reset_groups().collect(),
        weather_toggleable: level.weather.is_some() && level.weather_alternate.is_some(),
        weather_blendable: level
            .weather
            .as_ref()
            .zip(level.weather_alternate.as_ref())
            .is_some_and(|(base, alternate)| {
                crate::engine::weather::strength_compatible(base, alternate)
            }),
        weather_cycle: level.weather_cycle.is_some(),
        ..LevelIndex::default()
    };

    let prop_ids = level.prop_instance_ids();
    for (i, id) in prop_ids.iter().enumerate() {
        validate_instance_id(&mut seen, &mut first, id, &format!("Prop {i}"), "instance")?;
        if level
            .props
            .get(i)
            .is_some_and(crate::engine::level::PropDef::supports_lifecycle)
        {
            let _added = index.lifecycle.insert(id.clone());
        }
    }
    let light_ids = level.light_instance_ids();
    for (i, id) in light_ids.iter().enumerate() {
        validate_instance_id(
            &mut seen,
            &mut first,
            id,
            &format!("Ceiling light {i}"),
            "instance",
        )?;
    }
    let door_ids = level.door_instance_ids();
    for (i, id) in door_ids.iter().enumerate() {
        validate_instance_id(&mut seen, &mut first, id, &format!("Door {i}"), "instance")?;
    }
    let volume_ids = level.volume_instance_ids();
    for (i, id) in volume_ids.iter().enumerate() {
        validate_instance_id(
            &mut seen,
            &mut first,
            id,
            &format!("Trigger volume {i}"),
            "instance",
        )?;
    }
    for (i, timer) in level.timers.iter().enumerate() {
        validate_instance_id(
            &mut seen,
            &mut first,
            timer.id.as_str(),
            &format!("Timer {i}"),
            "instance",
        )?;
    }
    validate_logic(level, &mut index, &mut seen, &mut first)?;
    for (i, emitter) in level.sound_emitters.iter().enumerate() {
        validate_instance_id(
            &mut seen,
            &mut first,
            &emitter.id,
            &format!("Sound emitter {i}"),
            "instance",
        )?;
    }
    for (i, point) in level.spawn_points.iter().enumerate() {
        validate_instance_id(
            &mut seen,
            &mut first,
            point.id.as_str(),
            &format!("Spawn point {i}"),
            "instance",
        )?;
    }
    // Water volumes and effect emitters become entities with synthesized ids:
    // an authored id that shadows one would make the volume/emitter
    // unreachable to `enable`/`disable`.
    let water_ids = level.water_instance_ids();
    for (i, id) in water_ids.iter().enumerate() {
        validate_instance_id(
            &mut seen,
            &mut first,
            id,
            &format!("Water volume {i}"),
            "instance",
        )?;
    }
    let effect_ids: Vec<String> = level
        .effects
        .iter()
        .enumerate()
        .map(|(i, effect)| {
            effect
                .id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map_or_else(|| format!("effect_{}", i.saturating_add(1)), str::to_string)
        })
        .collect();
    for (i, id) in effect_ids.iter().enumerate() {
        validate_instance_id(
            &mut seen,
            &mut first,
            id,
            &format!("Effect {i}"),
            "instance",
        )?;
    }

    // Resource namespaces: sequences, spawn templates and spawn groups are
    // addressed by resource name, so duplicates are errors within each kind
    // (an id shared across kinds is unambiguous).
    let mut sequence_seen: HashSet<&str> = HashSet::new();
    let mut sequence_first: HashMap<&str, String> = HashMap::new();
    for (i, sequence) in level.sequences.iter().enumerate() {
        validate_instance_id(
            &mut sequence_seen,
            &mut sequence_first,
            sequence.id.as_str(),
            &format!("Sequence {i}"),
            "sequence",
        )?;
        let _new_entry = index.sequences.insert(sequence.id.trim().to_string());
    }
    let mut template_seen: HashSet<&str> = HashSet::new();
    let mut template_first: HashMap<&str, String> = HashMap::new();
    for (i, template) in level.spawn_templates.iter().enumerate() {
        let context = format!("Spawn template {i}");
        validate_instance_id(
            &mut template_seen,
            &mut template_first,
            template.id.as_str(),
            &context,
            "spawn template",
        )?;
        let mut facts = EntityFacts::of("spawn template");
        facts.is_spawn_template = true;
        validate_components(&context, &template.components, &mut facts)?;
        validate_carry_items(&context, &template.components, level, &prop_ids)?;
        drop(
            index
                .spawn_templates
                .insert(template.id.trim().to_string(), facts),
        );
    }
    let mut group_seen: HashSet<&str> = HashSet::new();
    let mut group_first: HashMap<&str, String> = HashMap::new();
    for (i, group) in level.spawn_groups.iter().enumerate() {
        validate_instance_id(
            &mut group_seen,
            &mut group_first,
            group.id.as_str(),
            &format!("Spawn group {i}"),
            "spawn group",
        )?;
        let _new_entry_2 = index.spawn_groups.insert(group.id.trim().to_string());
    }

    // Capability facts for every placed record, in authored order.
    for (i, prop) in level.props.iter().enumerate() {
        let Some(id) = prop_ids.get(i) else {
            continue;
        };
        let context = format!("Prop {i} (`{id}`)");
        if let Some(name) = prop.display_name.as_deref()
            && name.trim().is_empty()
        {
            return Err(format!(
                "{context} display_name must not be blank when specified"
            ));
        }
        let mut facts = EntityFacts::of("prop");
        facts.is_door = prop.animated_door.is_some();
        facts.is_volume =
            facts.is_door && prop.model == crate::engine::entities::volumes::PRESSURE_PLATE;
        facts.is_prop = true;
        validate_components(&context, &prop.components, &mut facts)?;
        facts.has_animation |= prop.feltling.is_some();
        facts.is_feltling = prop.feltling.is_some();
        validate_carry_items(&context, &prop.components, level, &prop_ids)?;
        if prop.light_control().is_some()
            && (prop.float.is_some()
                || prop.is_physics_movable()
                || prop.components.iter().any(|component| {
                    matches!(
                        component,
                        ComponentDef::Animation {
                            clip: _,
                            speed: _,
                            looped: _,
                            playing: _
                        } | ComponentDef::Ai(_)
                            | ComponentDef::Balloon(_)
                    )
                }))
        {
            return Err(format!(
                "{context} a light controller requires a fixed prop"
            ));
        }
        if prop.emission_overrides.len() > crate::engine::level::MAX_PROP_MATERIALS
            || prop.emission_overrides.iter().any(|(slot, emission)| {
                usize::from(*slot) >= crate::engine::level::MAX_PROP_MATERIALS
                    || emission
                        .color
                        .iter()
                        .any(|channel| !channel.is_finite() || !(0.0..=1.0).contains(channel))
                    || !emission.intensity.is_finite()
                    || !(0.0..=8.0).contains(&emission.intensity)
            })
        {
            return Err(format!(
                "{context} emission_overrides need valid material slots, linear colours in 0..=1 and intensity in 0..=8"
            ));
        }
        if !prop.emission_overrides.is_empty() && !facts.has_light {
            return Err(format!(
                "{context} emission_overrides require a light controller"
            ));
        }
        if prop
            .components
            .iter()
            .any(|component| matches!(component, ComponentDef::Balloon(_)))
            && (prop.float.is_some() || level.routes.iter().any(|route| route.id.trim() == id))
        {
            return Err(format!(
                "{context} `balloon` cannot float or follow a route; its anchor is fixed"
            ));
        }
        drop(index.entities.insert(id.clone(), facts));
    }
    for (i, door) in level.doors.iter().enumerate() {
        let Some(id) = door_ids.get(i) else {
            continue;
        };
        let context = format!("Door {i} (`{id}`)");
        let mut facts = EntityFacts::of("door");
        facts.is_door = true;
        validate_components(&context, &door.components, &mut facts)?;
        drop(index.entities.insert(id.clone(), facts));
    }
    let panel_circuits: std::collections::BTreeSet<_> =
        crate::engine::electrical_panel::circuit_names(level).collect();
    for (i, fixture) in level.ceiling_lights.iter().enumerate() {
        let Some(id) = light_ids.get(i) else {
            continue;
        };
        let mut facts = EntityFacts::of("ceiling light");
        facts.is_light_fixture = true;
        facts.light_switchable = fixture.switchable
            && !fixture
                .switch_group
                .as_deref()
                .is_some_and(|group| panel_circuits.contains(group));
        drop(index.entities.insert(id.clone(), facts));
    }
    for (i, _volume) in level.volumes.iter().enumerate() {
        let Some(id) = volume_ids.get(i) else {
            continue;
        };
        let mut facts = EntityFacts::of("trigger volume");
        facts.is_volume = true;
        drop(index.entities.insert(id.clone(), facts));
    }
    // Water volumes and effect emitters become entities too (they carry no
    // components), so an `enable`/`disable` action can name one: the same
    // resolution the runtime performs when it creates their controllers.
    for id in &water_ids {
        drop(
            index
                .entities
                .insert(id.clone(), EntityFacts::of("water volume")),
        );
    }
    for id in &effect_ids {
        drop(index.entities.insert(id.clone(), EntityFacts::of("effect")));
    }
    for emitter in &level.sound_emitters {
        let mut facts = EntityFacts::of("sound emitter");
        facts.has_audio = true;
        drop(index.entities.insert(emitter.id.trim().to_string(), facts));
    }
    for timer in &level.timers {
        let id = timer.id.trim();
        let mut facts = EntityFacts::of("timer");
        facts.is_timer = true;
        drop(index.entities.insert(id.to_string(), facts));
    }
    for point in &level.spawn_points {
        let id = point.id.trim();
        let _new_entry_3 = index.spawn_points.insert(id.to_string());
        let mut facts = EntityFacts::of("spawn point");
        facts.is_spawn_point = true;
        drop(index.entities.insert(id.to_string(), facts));
    }
    Ok(index)
}

fn validate_logic<'a>(
    level: &'a LevelDef,
    index: &mut LevelIndex<'_>,
    seen: &mut HashSet<&'a str>,
    first: &mut HashMap<&'a str, String>,
) -> Result<(), String> {
    if level.logic_nodes.len() > crate::engine::entities::logic::MAX_LOGIC_NODES
        || level.arrivals.len() > 128
    {
        return Err("A level supports 256 logic nodes and 128 arrivals".into());
    }
    let mut delays = 0_usize;
    for node in &level.logic_nodes {
        let id = &node.id;
        validate_instance_id(seen, first, id, "Logic node", "instance")?;
        if id.trim() != id || id.len() > 64 {
            return Err("Logic IDs must be unpadded and at most 64 bytes".into());
        }
        if let LogicKind::Delay { seconds } = node.kind {
            delays = delays.saturating_add(1);
            if !seconds.is_finite() || seconds <= 0.0 || seconds > 3600.0 {
                return Err(format!(
                    "Delay '{id}' needs a positive duration up to one hour"
                ));
            }
        }
        if matches!(node.kind, LogicKind::Counter { threshold: 0 }) {
            return Err(format!("Counter '{id}' needs a positive threshold"));
        }
        if node.bindings.iter().any(|binding| {
            binding.on != EventKindName::ObjectState
                || !matches!(binding.key.as_deref(), Some("on" | "off"))
        }) {
            return Err(format!(
                "Logic node '{id}' needs an on or off object-state output"
            ));
        }
        let mut facts = EntityFacts::of("logic node");
        facts.logic = Some(node.kind);
        facts.state_names.extend(["a", "b", "active", "count"]);
        drop(index.entities.insert(id.clone(), facts));
    }
    if delays > 0
        && delays.saturating_add(level.timers.len()) > crate::engine::level::MAX_LEVEL_TIMERS
    {
        return Err("Too many timers and delays in this level".into());
    }
    let mut markers = HashSet::new();
    let surfaces = crate::engine::level::LevelSurfaces::new(level);
    for marker in &level.arrivals {
        let point = &marker.spawn;
        if !valid_marker(&marker.id)
            || !markers.insert(&marker.id)
            || !point.x.is_finite()
            || !point.z.is_finite()
            || !point.yaw_degrees.is_finite()
            || surfaces.floor_y_at(point.x, point.z).is_none()
        {
            return Err(format!(
                "Arrival '{}' needs a unique ID and a supported floor",
                marker.id
            ));
        }
    }
    Ok(())
}

fn valid_marker(id: &str) -> bool {
    id.len() <= 64 && crate::engine::assets::is_valid_asset_id(id)
}

fn validate_destination(index: &LevelIndex<'_>, destination: &Destination) -> Result<(), String> {
    if !index.transitions.contains(destination.id()) {
        return Err(format!(
            "Undeclared level transition '{}'",
            destination.id()
        ));
    }
    if let Destination::Marker {
        id: _,
        marker,
        flags,
    } = destination
    {
        if !valid_marker(marker) || flags.len() > 32 {
            return Err("Choose a valid arrival marker and at most 32 flags".into());
        }
        let mut seen = HashSet::new();
        for flag in flags {
            if !seen.insert(flag)
                || index.entities.get(flag).and_then(|facts| facts.logic) != Some(LogicKind::Latch)
            {
                return Err(format!("Carried flag '{flag}' must name a distinct latch"));
            }
        }
    }
    Ok(())
}

/// Validates one authored id and records it for duplicate detection.
///
/// `namespace` names the uniqueness contract the id belongs to (`instance`,
/// `sequence`, `spawn template`, `spawn group`), so a duplicate error says
/// exactly which set of names it collided with.
fn validate_instance_id<'a>(
    seen: &mut HashSet<&'a str>,
    first: &mut HashMap<&'a str, String>,
    id: &'a str,
    context: &str,
    namespace: &str,
) -> Result<(), String> {
    let trimmed = id.trim();
    if !crate::engine::assets::is_valid_asset_id(trimmed) {
        return Err(format!(
            "{context} id `{id}` must be a non-empty, well-formed identifier"
        ));
    }
    if !seen.insert(trimmed) {
        let first_context = first
            .get(trimmed)
            .map_or_else(|| "an earlier record".to_string(), String::clone);
        return Err(format!(
            "{context} id `{trimmed}` duplicates `{first_context}`; {namespace} ids must be unique \
             per level"
        ));
    }
    drop(first.insert(trimmed, context.to_string()));
    Ok(())
}

/// Authored spawn templates, points and groups: resolvable, finite and
/// bounded.
///
/// An `at_most_one_active` group is deliberately allowed to be shared by
/// several spawn points: that is the encounter mechanism (several candidate
/// spots, one live member), and the runtime refuses a second live member, so
/// no check is needed here.
pub(super) fn validate_spawns(level: &LevelDef, index: &LevelIndex<'_>) -> Result<(), String> {
    if level.spawn_templates.len() > MAX_LEVEL_SPAWN_TEMPLATES {
        return Err(format!(
            "Level contains too many spawn templates: {} (limit: {MAX_LEVEL_SPAWN_TEMPLATES})",
            level.spawn_templates.len()
        ));
    }
    if level.spawn_points.len() > MAX_LEVEL_SPAWN_POINTS {
        return Err(format!(
            "Level contains too many spawn points: {} (limit: {MAX_LEVEL_SPAWN_POINTS})",
            level.spawn_points.len()
        ));
    }
    if level.spawn_groups.len() > MAX_LEVEL_SPAWN_GROUPS {
        return Err(format!(
            "Level contains too many spawn groups: {} (limit: {MAX_LEVEL_SPAWN_GROUPS})",
            level.spawn_groups.len()
        ));
    }
    for (i, template) in level.spawn_templates.iter().enumerate() {
        let id = template.id.trim();
        let context = format!("Spawn template {i} (`{id}`)");
        let model = template.model.trim();
        if model.is_empty() {
            return Err(format!("{context} must reference a non-empty model id"));
        }
        if model == crate::engine::props::extractor_hood::MODEL {
            return Err(format!(
                "{context}: the Home Extractor Hood requires a static prop placement"
            ));
        }
        if !template.scale.is_finite() || template.scale <= 0.0 {
            return Err(format!("{context} scale must be a finite positive number"));
        }
        if let Some(seconds) = template.lifetime_seconds
            && (!seconds.is_finite() || seconds <= 0.0)
        {
            return Err(format!(
                "{context} lifetime_seconds must be a finite positive number when specified"
            ));
        }
    }
    for (i, point) in level.spawn_points.iter().enumerate() {
        let id = point.id.trim();
        let context = format!("Spawn point {i} (`{id}`)");
        if !point.x.is_finite()
            || !point.z.is_finite()
            || !point.yaw_degrees.is_finite()
            || point.y.is_some_and(|y| !y.is_finite())
        {
            return Err(format!("{context} position and yaw must be finite numbers"));
        }
        let template = point.template.trim();
        if template.is_empty() {
            return Err(format!(
                "{context} must reference a non-empty spawn template id"
            ));
        }
        if !index.spawn_templates.contains_key(template) {
            return Err(format!(
                "{context} references unknown spawn template `{template}`"
            ));
        }
        if let Some(group) = point.group.as_deref() {
            let group_id = group.trim();
            if group_id.is_empty() {
                return Err(format!("{context} group must not be blank when specified"));
            }
            if !index.spawn_groups.contains(group_id) {
                return Err(format!(
                    "{context} references unknown spawn group `{group_id}`"
                ));
            }
        }
    }
    Ok(())
}

pub fn named_spawn_ids(level: &LevelDef) -> HashSet<&str> {
    let mut names = HashSet::new();
    for bindings in level.all_bindings() {
        for action in bindings.iter().flat_map(|binding| &binding.actions) {
            if let ActionDef::SpawnEntity {
                name: Some(name),
                template: _,
                point: _,
                group: _,
            } = action
            {
                let _ = names.insert(name.trim());
            }
        }
    }
    for step in level.sequences.iter().flat_map(|sequence| &sequence.steps) {
        if let SequenceStepDef::Action {
            action:
                ActionDef::SpawnEntity {
                    name: Some(name),
                    template: _,
                    point: _,
                    group: _,
                },
        } = step
        {
            let _ = names.insert(name.trim());
        }
    }
    names
}

/// Existing authored action sites, shared with Luau export/reference validation.
pub fn script_calls(level: &LevelDef) -> Vec<(&crate::engine::project::ProjectPath, &str)> {
    let mut calls = Vec::new();
    for record in authored_bindings(level) {
        for binding in record.bindings {
            for action in &binding.actions {
                if let ActionDef::RunScript { script, handler } = action {
                    calls.push((script, handler.as_str()));
                }
            }
        }
    }
    for effect in &level.effects {
        for binding in &effect.bindings {
            for action in &binding.actions {
                if let ActionDef::RunScript { script, handler } = action {
                    calls.push((script, handler.as_str()));
                }
            }
        }
    }
    for sequence in &level.sequences {
        for step in &sequence.steps {
            if let crate::engine::entities::sequences::SequenceStepDef::Action {
                action: ActionDef::RunScript { script, handler },
            } = step
            {
                calls.push((script, handler.as_str()));
            }
        }
    }
    calls
}

pub fn validation_has_checkpoints(level: &LevelDef) -> bool {
    let checkpoint = |action: &ActionDef| {
        matches!(
            action,
            ActionDef::SaveCheckpoint { name: _ } | ActionDef::ResumeCheckpoint
        )
    };
    authored_bindings(level).iter().any(|record| record.bindings.iter().any(|binding|binding.actions.iter().any(checkpoint)))
        || level.effects.iter().any(|effect|effect.bindings.iter().any(|binding|binding.actions.iter().any(checkpoint)))
        || level.sequences.iter().any(|sequence|sequence.steps.iter().any(|step|matches!(step,crate::engine::entities::sequences::SequenceStepDef::Action {action} if checkpoint(action))))
}
