//! A form view over ordinary event bindings. No second graph is saved.
//! Composite bindings remain editable in the existing event inspector.
use super::{Draft, Field, Tool, flag, number, text};
use crate::editor::document::{Document, gameplay, objects, record_array_mut};
use crate::engine::entities::{logic::LogicKind, volumes::PRESSURE_PLATE};
use crate::engine::level::LevelDef;
use serde_json::{Value, json};

pub(super) fn node_fields() -> Vec<Field> {
    vec![
        text("/id", "Name / flag ID", ""),
        text("/kind", "Node type", "all"),
        number("/seconds", "Delay seconds (delay only)", "1"),
        number("/threshold", "Count to (counter only)", "2"),
    ]
}

pub(super) fn arrival_fields() -> Vec<Field> {
    vec![
        text("/id", "Marker ID", ""),
        number("/x", "Floor X", "0"),
        number("/z", "Floor Z", "0"),
        number("/yaw_degrees", "Facing degrees (0 = -Z)", "0"),
    ]
}

pub(super) fn fields() -> Vec<Field> {
    vec![
        text("/source", "From object or node", ""),
        text("/event", "Event / node output", "enter_volume"),
        text("/command", "Action / node input", "on"),
        text("/target", "Target ID or map", ""),
        flag("/once", "One shot (false = repeat)", "false"),
        text("/marker", "Exit only / arrival marker", ""),
        text("/flags", "Exit only / comma-separated latches", ""),
    ]
}

pub(super) fn normalize_node(record: &mut Value) -> Result<(), String> {
    let kind: LogicKind =
        serde_json::from_value(record.clone()).map_err(|error| error.to_string())?;
    let object = record.as_object_mut().ok_or("Invalid node")?;
    if !matches!(kind, LogicKind::Counter { threshold: _ }) {
        drop(object.remove("threshold"));
    }
    if !matches!(kind, LogicKind::Delay { seconds: _ }) {
        drop(object.remove("seconds"));
    }
    Ok(())
}

pub(super) fn offers_choice(tool: Tool, path: &str) -> bool {
    (tool == Tool::Logic && path == "/kind") || (tool == Tool::Connection && path != "/flags")
}

struct Endpoint {
    id: String,
    path: String,
    events: &'static [&'static str],
}

fn endpoints(level: &LevelDef) -> Vec<Endpoint> {
    let mut sources = Vec::new();
    for (i, id) in level.volume_instance_ids().into_iter().enumerate() {
        sources.push(Endpoint {
            id,
            path: format!("/volumes/{i}"),
            events: &["enter_volume", "exit_volume", "dwell_volume"],
        });
    }
    for (i, node) in level.logic_nodes.iter().enumerate() {
        sources.push(Endpoint {
            id: node.id.clone(),
            path: format!("/logic_nodes/{i}"),
            events: &["on", "off"],
        });
    }
    for (i, timer) in level.timers.iter().enumerate() {
        sources.push(Endpoint {
            id: timer.id.clone(),
            path: format!("/timers/{i}"),
            events: &["timer"],
        });
    }
    for (i, (prop, id)) in level
        .props
        .iter()
        .zip(level.prop_instance_ids())
        .enumerate()
    {
        let events: &[_] = if prop.model == PRESSURE_PLATE {
            &["enter_volume", "exit_volume"]
        } else {
            &[
                "interact",
                "spawn",
                "animation_complete",
                "ai_state",
                "object_state",
                "caught",
            ]
        };
        sources.push(Endpoint {
            id,
            path: format!("/props/{i}"),
            events,
        });
    }
    for (collection, ids) in [
        ("doors", level.door_instance_ids()),
        ("ceiling_lights", level.light_instance_ids()),
    ] {
        for (i, id) in ids.into_iter().enumerate() {
            sources.push(Endpoint {
                id,
                path: format!("/{collection}/{i}"),
                events: &["interact", "object_state", "spawn"],
            });
        }
    }
    sources
}

fn targets(doc: &Document, command: &str) -> Vec<String> {
    let level = doc.level();
    match command {
        "exit" => doc
            .level_ids()
            .filter(|id| *id != doc.level_id())
            .map(str::to_owned)
            .collect(),
        "open" | "close" => level
            .door_instance_ids()
            .into_iter()
            .chain(
                level
                    .props
                    .iter()
                    .zip(level.prop_instance_ids())
                    .filter(|(prop, _)| {
                        prop.animated_door.is_some() && prop.model != PRESSURE_PLATE
                    })
                    .map(|(_, id)| id),
            )
            .collect(),
        "light_on" | "light_off" => level
            .ceiling_lights
            .iter()
            .zip(level.light_instance_ids())
            .filter(|(light, _)| light.switchable)
            .map(|(_, id)| id)
            .chain(
                level
                    .props
                    .iter()
                    .zip(level.prop_instance_ids())
                    .filter(|(prop, _)| !prop.lights.is_empty())
                    .map(|(_, id)| id),
            )
            .collect(),
        _ => level
            .logic_nodes
            .iter()
            .filter(|node| {
                !matches!(command, "b_on" | "b_off")
                    || matches!(node.kind, LogicKind::All | LogicKind::Any)
            })
            .map(|node| node.id.clone())
            .collect(),
    }
}

fn value<'a>(record: &'a Value, field: &str) -> &'a str {
    record
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

pub(super) fn cycle(doc: &Document, draft: &mut Draft, index: usize) -> Result<(), String> {
    let Some((field, current)) = draft.fields.get(index) else {
        return Ok(());
    };
    let record = draft.record()?;
    let options = |choices: &[&str]| choices.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    let choices = match field.path.as_ref() {
        "/kind" => options(&["all", "any", "delay", "counter", "latch", "reset"]),
        "/source" => endpoints(doc.level())
            .into_iter()
            .map(|source| source.id)
            .collect(),
        "/event" => {
            let source = endpoints(doc.level())
                .into_iter()
                .find(|entry| entry.id == value(&record, "source"))
                .ok_or("Choose a source first")?;
            options(source.events)
        }
        "/command" => options(&[
            "on",
            "off",
            "b_on",
            "b_off",
            "reset",
            "open",
            "close",
            "light_on",
            "light_off",
            "exit",
        ]),
        "/target" => targets(doc, value(&record, "command")),
        "/once" => options(&["true", "false"]),
        "/marker" => {
            if value(&record, "command") != "exit" {
                return Err("Choose exit and a project map first".into());
            }
            let (_, _, target) = doc.project().read_level(Some(value(&record, "target")))?;
            target
                .arrivals
                .into_iter()
                .map(|marker| marker.id)
                .collect()
        }
        _ => return Ok(()),
    };
    let next = choices
        .iter()
        .position(|item| item == current)
        .map_or(0, |i| i.saturating_add(1));
    let selected = choices
        .get(next)
        .or_else(|| choices.first())
        .ok_or("No matching choices yet. Create and save a target first.")?;
    if let Some((_, content)) = draft.fields.get_mut(index) {
        content.clone_from(selected);
    }
    draft.active = None;
    draft.preview = false;
    Ok(())
}

fn project_binding(source: &Endpoint, index: usize, binding: &Value) -> Option<Value> {
    let [action] = binding.get("actions")?.as_array()?.as_slice() else {
        return None;
    };
    let command = match value(action, "action") {
        "signal" => value(action, "input"),
        "change_level" if action.get("level")?.is_object() => "exit",
        "set_light" => {
            if action.get("on")?.as_bool()? {
                "light_on"
            } else {
                "light_off"
            }
        }
        command @ ("open" | "close") => command,
        _ => return None,
    };
    let event = if source.path.starts_with("/logic_nodes/") {
        value(binding, "key")
    } else if binding.get("key").is_some_and(|key| !key.is_null()) {
        return None;
    } else {
        value(binding, "on")
    };
    let (target, marker, flags) = if command == "exit" {
        let destination = action.get("level")?;
        let flags: Vec<_> = destination
            .get("flags")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        (
            value(destination, "id"),
            value(destination, "marker"),
            flags.join(", "),
        )
    } else {
        (action.get("target")?.as_str()?, "", String::new())
    };
    Some(
        json!({"source":source.id,"index":index,"event":event,"command":command,"target":target,
        "once":binding.get("once").and_then(Value::as_bool).unwrap_or(false),"marker":marker,"flags":flags}),
    )
}

pub(super) fn records(doc: &Document) -> Value {
    let mut links = Vec::new();
    for source in endpoints(doc.level()) {
        let bindings = doc
            .raw()
            .pointer(&source.path)
            .and_then(|object| object.get("bindings"))
            .and_then(Value::as_array);
        for (index, binding) in bindings.into_iter().flatten().enumerate() {
            if let Some(link) = project_binding(&source, index, binding) {
                links.push(link);
            }
        }
    }
    Value::Array(links)
}

fn action(doc: &Document, record: &Value) -> Result<Value, String> {
    let target = value(record, "target");
    if target.is_empty() {
        return Err("Choose an action target".into());
    }
    Ok(match value(record, "command") {
        command @ ("open" | "close") => json!({"action":command,"target":target}),
        command @ ("light_on" | "light_off") => {
            json!({"action":"set_light","target":target,"on":command == "light_on"})
        }
        input @ ("on" | "off" | "b_on" | "b_off" | "reset") => {
            json!({"action":"signal","target":target,"input":input})
        }
        "exit" => {
            if target == doc.level_id() {
                return Err("Choose another map for the exit".into());
            }
            let marker = value(record, "marker");
            let (_, _, destination) = doc.project().read_level(Some(target))?;
            if !destination
                .arrivals
                .iter()
                .any(|arrival| arrival.id == marker)
            {
                return Err(format!("Missing arrival marker '{marker}' in '{target}'"));
            }
            let mut level = json!({"id":target,"marker":marker});
            if !value(record, "flags").is_empty() {
                let flags: Vec<_> = value(record, "flags").split(',').map(str::trim).collect();
                for flag in &flags {
                    if !destination
                        .logic_nodes
                        .iter()
                        .any(|node| node.kind == LogicKind::Latch && node.id == *flag)
                    {
                        return Err(format!("Missing latch '{flag}' in '{target}'"));
                    }
                }
                drop(
                    level
                        .as_object_mut()
                        .ok_or("Invalid level")?
                        .insert("flags".into(), json!(flags)),
                );
            }
            json!({"action":"change_level","level":level})
        }
        _ => return Err("Use > to choose a supported action".into()),
    })
}

fn source_path(doc: &Document, record: &Value) -> Result<String, String> {
    let id = value(record, "source");
    endpoints(doc.level())
        .into_iter()
        .find(|source| source.id == id)
        .map(|source| source.path)
        .ok_or_else(|| format!("Unknown source '{id}'"))
}

pub(super) fn candidate(
    doc: &Document,
    original: Option<&Value>,
    record: Option<&Value>,
) -> Result<Value, String> {
    let mut raw = doc.raw().clone();
    let mut binding = json!({});
    let location = if let Some(previous) = original {
        let path = source_path(doc, previous)?;
        let bindings =
            record_array_mut(raw.pointer_mut(&path).ok_or("Missing source")?, "bindings")?;
        let index = previous
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| *i < bindings.len())
            .ok_or("Missing connection")?;
        binding = bindings.remove(index);
        Some((path, index))
    } else {
        None
    };
    let Some(link) = record else {
        return location
            .map(|_| raw)
            .ok_or_else(|| "No saved connection to delete".into());
    };
    objects::pin_prop_ids(&mut raw, doc.level())?;
    gameplay::pin_gameplay_ids(&mut raw, doc.level())?;
    let path = source_path(doc, link)?;
    let command = action(doc, link)?;
    doc.declare_transition(&mut raw, &command)?;
    let owner = raw.pointer_mut(&path).ok_or("Missing source")?;
    let event = value(link, "event");
    if original.is_none()
        && let Some(policy) = owner
            .as_object_mut()
            .and_then(|o| o.remove("editor_trigger_policy"))
    {
        binding = policy;
    }
    let fields = binding.as_object_mut().ok_or("Invalid event")?;
    drop(fields.remove("key"));
    if path.starts_with("/logic_nodes/") {
        drop(fields.insert("key".into(), event.into()));
        drop(fields.insert("on".into(), "object_state".into()));
    } else {
        drop(fields.insert("on".into(), event.into()));
    }
    drop(fields.insert(
        "once".into(),
        link.get("once").cloned().unwrap_or(Value::Bool(false)),
    ));
    drop(fields.insert("actions".into(), json!([command])));
    let bindings = record_array_mut(owner, "bindings")?;
    let index = location
        .filter(|(old, _)| *old == path)
        .map_or(bindings.len(), |(_, i)| i);
    bindings.insert(index, binding);
    Ok(raw)
}
