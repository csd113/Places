//! Closed choices for the event vocabulary. New variants have small explicit
//! drafts. Opening an existing row does not materialize its omitted defaults.
use super::{App, BindingRole, Draft, Pick, Section, Value, json};

pub(super) enum Source {
    Event,
    Emit,
    Target(BindingRole),
    Instance(BindingRole),
    Material(String),
    Despawn,
    Route,
    Signal(String),
    Noise(Vec<Value>),
    Npc,
    States(String),
    Sequence,
    Script,
    Handler(String),
    Destination,
    Flags,
    Group,
    Point,
    Template,
    Sound,
    Form,
    Physics,
    Values(&'static [&'static str]),
    Variants(Vec<(&'static str, Value)>),
    Action,
}

fn pick(label: &str, value: Value) -> Pick {
    Pick {
        label: label.to_owned(),
        value,
    }
}

fn labels(values: impl IntoIterator<Item = impl Into<String>>) -> Vec<Pick> {
    values
        .into_iter()
        .map(|option| {
            let value = option.into();
            pick(&value, Value::String(value.clone()))
        })
        .collect()
}

pub(super) fn values(
    app: &App,
    draft: &Draft,
    kind: &Source,
    path: &str,
) -> Result<Vec<Pick>, String> {
    let doc = app.document.as_ref().ok_or("Open a project first.")?;
    let level = doc.level();
    Ok(match kind {
        Source::Event => labels(draft.event_names()),
        Source::Emit => labels([
            "interact",
            "enter_volume",
            "exit_volume",
            "dwell_volume",
            "timer",
            "object_state",
            "sequence_complete",
            "spawn",
            "animation_complete",
            "ai_state",
            "caught",
        ]),
        Source::Target(role) => targets(draft, *role, false),
        Source::Instance(role) => targets(draft, *role, true),
        Source::Material(id) => material_variants(level, draft, id),
        Source::Route => labels(level.routes.iter().map(|route| route.id.clone())),
        Source::Despawn => {
            let mut choices = targets(draft, BindingRole::Any, true);
            for group in &level.spawn_groups {
                // The runtime resolves an instance before a same-named group.
                if draft
                    .targets
                    .get(&group.id)
                    .is_none_or(|facts| facts.allows(BindingRole::Template))
                {
                    choices.push(pick(&format!("Group / {}", group.id), json!(group.id)));
                }
            }
            choices
        }
        Source::Signal(id) => signals(level, id),
        Source::Noise(current) => noise_categories(current),
        Source::Npc => npc_targets(level, draft, path)?,
        Source::States(id) => labels(
            &draft
                .targets
                .get(id)
                .ok_or("Choose a target with authored states first.")?
                .states,
        ),
        Source::Sequence => labels(
            draft
                .sequences
                .iter()
                .filter_map(|entry| entry.get("id")?.as_str()),
        ),
        Source::Script => labels(doc.script_paths()),
        Source::Handler(script) => labels(doc.script_handlers(script)?),
        Source::Flags => latch_flags(doc, draft, path)?,
        Source::Destination => {
            let mut options = Vec::new();
            for id in doc.level_ids() {
                let member = doc.member_level(id)?;
                options.push(pick(&format!("{id} / Player start"), json!(id)));
                for marker in &member.arrivals {
                    options.push(pick(
                        &format!("{id} / {}", marker.id),
                        json!({"id":id,"marker":marker.id}),
                    ));
                }
            }
            options
        }
        Source::Group => labels(level.spawn_groups.iter().map(|group| &group.id)),
        Source::Point => labels(level.spawn_points.iter().map(|point| &point.id)),
        Source::Template => labels(level.spawn_templates.iter().map(|template| &template.id)),
        Source::Sound => labels(&app.sound_cues),
        Source::Form => labels(
            app.browser
                .searchable(crate::editor::browser::ChoiceKind::Models)
                .map(|(id, _)| id)
                .filter(|model| crate::engine::representation::is_eligible(model)),
        ),
        Source::Physics => {
            let unique: std::collections::BTreeSet<_> = level
                .props
                .iter()
                .filter_map(|prop| prop.physics.as_ref()?.reset_group.as_deref())
                .collect();
            labels(unique)
        }
        Source::Values(options) => labels(options.iter().copied()),
        Source::Variants(options) => options
            .iter()
            .map(|(label, value)| pick(label, value.clone()))
            .collect(),
        Source::Action => actions(),
    })
}

fn npc_targets(
    level: &crate::engine::level::LevelDef,
    draft: &Draft,
    path: &str,
) -> Result<Vec<Pick>, String> {
    use crate::editor::document::behavior::NpcTarget;
    let record = draft.current().ok_or("Choose an AI action first.")?;
    let source =
        NpcTarget::for_field(record, path).ok_or("Select the task or interaction type first.")?;
    let mut names = source.choices(level);
    if !matches!(source, NpcTarget::ItemType | NpcTarget::ObjectType) {
        let action = record
            .get("action")
            .filter(|value| value.is_object())
            .unwrap_or(record);
        if let Some(owner) = action.get("target").and_then(Value::as_str) {
            let _removed = names.remove(owner);
        }
    }
    if !matches!(source, NpcTarget::Object | NpcTarget::ObjectType) || path.ends_with("/target") {
        return Ok(labels(names));
    }
    Ok(list_choices(record, path, names))
}

fn latch_flags(doc: &super::Document, draft: &Draft, path: &str) -> Result<Vec<Pick>, String> {
    use crate::engine::entities::logic::LogicKind;
    let record = draft
        .current()
        .ok_or("Choose a linked destination first.")?;
    let target = path
        .strip_suffix("/flags")
        .and_then(|parent| record.pointer(parent))
        .and_then(|link| link.get("id"))
        .and_then(Value::as_str)
        .ok_or("Choose an arrival marker first.")?;
    let member = doc.member_level(target)?;
    let available: std::collections::BTreeSet<_> = member
        .logic_nodes
        .iter()
        .filter(|node| node.kind == LogicKind::Latch)
        .map(|node| &node.id)
        .collect();
    let shared = doc
        .level()
        .logic_nodes
        .iter()
        .filter(|node| node.kind == LogicKind::Latch && available.contains(&node.id))
        .map(|node| node.id.clone())
        .collect();
    Ok(list_choices(record, path, shared))
}

// Preserve unresolved entries as explicit removals. Both sight filters and
// transition latches admit at most 32 names per list.
fn list_choices(
    record: &Value,
    path: &str,
    mut names: std::collections::BTreeSet<String>,
) -> Vec<Pick> {
    let selected = record
        .pointer(path)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    names.extend(selected.iter().filter_map(Value::as_str).map(str::to_owned));
    names
        .into_iter()
        .filter_map(|name| {
            let present = selected.iter().any(|entry| entry.as_str() == Some(&name));
            if !present && selected.len() >= 32 {
                return None;
            }
            let verb = if present { "Remove" } else { "Include" };
            Some(Pick {
                label: format!("{verb} {name}"),
                value: Value::String(name),
            })
        })
        .collect()
}

fn noise_categories(current: &[Value]) -> Vec<Pick> {
    let categories = [
        "movement", "door", "interact", "spawn", "impact", "sound", "alert",
    ];
    categories
        .into_iter()
        .filter_map(|kind| {
            let mut next = current.to_vec();
            let label = if next.iter().any(|entry| entry == kind) {
                next.retain(|entry| entry != kind);
                format!("Remove {kind}")
            } else if next.len() < categories.len() {
                next.push(kind.into());
                format!("Include {kind}")
            } else {
                return None;
            };
            Some(pick(&label, Value::Array(next)))
        })
        .collect()
}

fn targets(draft: &Draft, role: BindingRole, instance: bool) -> Vec<Pick> {
    labels(
        draft
            .targets
            .iter()
            .filter(|(_, facts)| {
                if instance && facts.allows(BindingRole::Template) {
                    false
                } else if instance && role == BindingRole::State {
                    // Logic nodes expose read-only states, while timers and volumes
                    // accept runtime writes without necessarily declaring any keys.
                    !facts.states.is_empty()
                } else {
                    facts.allows(role)
                }
            })
            .map(|(id, _)| id),
    )
}

fn signals(level: &crate::engine::level::LevelDef, id: &str) -> Vec<Pick> {
    use crate::engine::entities::logic::LogicKind;
    if level
        .logic_nodes
        .iter()
        .any(|node| node.id == id && matches!(node.kind, LogicKind::All | LogicKind::Any))
    {
        labels(["on", "off", "b_on", "b_off", "reset"])
    } else {
        labels(["on", "off", "reset"])
    }
}

fn material_variants(level: &crate::engine::level::LevelDef, draft: &Draft, id: &str) -> Vec<Pick> {
    let owner = if !id.is_empty() {
        Some(id)
    } else if draft.section.sequence() {
        None
    } else {
        draft.source().map(|source| source.id.as_str())
    };
    let names: std::collections::BTreeSet<_> = level
        .spawn_templates
        .iter()
        .filter(|template| owner.is_none_or(|name| template.id == name))
        .flat_map(|template| &template.components)
        .filter_map(|component| {
            if let crate::engine::level::ComponentDef::Material {
                variants,
                current: _,
            } = component
            {
                Some(variants)
            } else {
                None
            }
        })
        .flatten()
        .map(|variant| &variant.name)
        .collect();
    labels(names)
}

pub(super) fn kinds(section: Section) -> Vec<Pick> {
    match section {
        Section::Conditions => [
            ("State equals", "state"),
            ("Enabled", "enabled"),
            ("Disabled", "disabled"),
            ("Locked", "locked"),
            ("Unlocked", "unlocked"),
            ("Door open", "door_open"),
            ("Door closed", "door_closed"),
            ("Sequence running", "sequence_running"),
            ("Sequence idle", "sequence_idle"),
        ]
        .into_iter()
        .map(|(name, tag)| {
            if tag == "state" {
                pick(
                    name,
                    json!({"check":tag,"target":"","name":"","equals":true}),
                )
            } else {
                pick(name, json!({"check":tag,"target":""}))
            }
        })
        .collect(),
        Section::Actions => actions(),
        Section::Steps => vec![
            pick("Wait", json!({"step":"wait","seconds":1})),
            pick(
                "Run action",
                json!({"step":"action","action":{"action":"toggle"}}),
            ),
            pick("Move", json!({"step":"move","x":0,"z":0,"speed":1})),
            pick("Face", json!({"step":"face","yaw_degrees":0})),
            pick(
                "Wait for animation",
                json!({"step":"wait_animation","timeout":5}),
            ),
            pick("Emit event", json!({"step":"emit","on":"timer"})),
            pick(
                "Set state",
                json!({"step":"set_state","name":"","value":true}),
            ),
            pick(
                "Move camera",
                json!({"step":"camera","seconds":2,"motion":{"kind":"move","position":[0,1.6,0]}}),
            ),
            pick("Stop", json!({"step":"stop"})),
        ],
        Section::Binding | Section::Sequences => Vec::new(),
    }
}

fn actions() -> Vec<Pick> {
    let mut operations: Vec<_> = [
        ("Open door", "open"),
        ("Close door", "close"),
        ("Toggle door or light", "toggle"),
        ("Enable", "enable"),
        ("Disable", "disable"),
        ("Lock door", "lock"),
        ("Unlock door", "unlock"),
        ("Toggle label", "toggle_label"),
        ("Play animation", "play_animation"),
        ("Toggle animation", "toggle_animation"),
        ("Play sound", "play_sound"),
        ("Stop sound", "stop_sound"),
        ("Start timer", "start_timer"),
        ("Stop timer", "stop_timer"),
        ("Stop sequence", "stop_sequence"),
        ("Spawn entity", "spawn_entity"),
        ("Toggle weather", "toggle_weather"),
        ("Return to start", "reset_to_start"),
        ("Resume checkpoint", "resume_checkpoint"),
        ("Player form", "player_form"),
    ]
    .into_iter()
    .map(|(label, tag)| pick(label, json!({"action":tag})))
    .collect();
    operations.extend([
        pick("Set light", json!({"action":"set_light","on":true})),
        pick("Signal logic node", json!({"action":"signal","target":"","input":"on"})),
        pick("Set state", json!({"action":"set_state","name":"","value":true})),
        pick("Set prompt", json!({"action":"set_prompt","prompt":"Interact"})),
        pick("Change material", json!({"action":"change_material","variant":""})),
        pick("Move object", json!({"action":"move_object","x":0_i32,"z":0_i32})),
        pick("Start sequence", json!({"action":"start_sequence","sequence":""})),
        pick("Run script", json!({"action":"run_script","script":"","handler":""})),
        pick("Change level", json!({"action":"change_level","level":""})),
        pick("Save checkpoint", json!({"action":"save_checkpoint","name":"Checkpoint"})),
        pick("Change health", json!({"action":"health","target":{"kind":"player"},"change":{"kind":"heal","hp":1_i32}})),
        pick("Show message", json!({"action":"show_message","title":"Message","lines":[""]})),
        pick("Show conversation", json!({"action":"show_conversation","actors":["",""],"title":"","line":""})),
        pick("End run", json!({"action":"end_run","won":true,"title":"","detail":""})),
        pick("Set weather strength", json!({"action":"set_weather_strength","strength":1_i32,"transition_seconds":1_i32})),
        pick("Set weather cycle", json!({"action":"set_weather_cycle","enabled":true})),
        pick("Activate or deactivate actors", json!({"action":"set_active","targets":[],"active":true})),
        pick("Reset selected owners", json!({"action":"reset_scope","targets":[]})),
        pick("Control spawned actor route", json!({"action":"actor_route","target":"","operation":"assign","route":""})),
        pick("Despawn entity", json!({"action":"despawn_entity","target":""})),
        pick("Reset physics group", json!({"action":"reset_physics_group","group":""})),
        pick("Activate physics group", json!({"action":"activate_physics_group","group":""})),
        pick("Set mannequin pins", json!({"action":"mannequin_pins","group":"","target":""})),
        pick("Ragdoll", json!({"action":"ragdoll","enabled":true,"velocity":[0_i32,0_i32,0_i32]})),
        pick("Impact and blood", json!({"action":"blood","emission":{"origin":[0_i32,1_i32,0_i32],"direction":[0_i32,-1_i32,0_i32],"droplets":0_i32}})),
        pick("AI navigation", json!({"action":"navigate","target":"","position":[0_i32,0_i32,0_i32]})),
        pick("AI senses", json!({"action":"ai_senses","target":"","rules":[]})),
        pick("Pause AI", json!({"action":"ai_pause","target":"","key":"pause","paused":true})),
        pick("Assign AI task", json!({"action":"ai_task","target":"","key":"task"})),
        pick("Hand off carried item", json!({"action":"handoff_item","target":""})),
        pick("Release carried item", json!({"action":"release_item","target":""})),
        pick("Retire hidden actor", json!({"action":"retire_hidden","target":""})),
    ]);
    operations
}
