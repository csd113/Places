//! Event-specific controls. Only a deliberate field edit writes a value.
//! A missing option is different from an explicit false, zero or empty string.
mod agents;

use super::{BindingRole as Role, Draft, Section, Value, choices::Source, json};

pub(super) enum Input {
    Text,
    Number,
    Count,
    Strings,
    State,
    Toggle,
    Pick(Source),
}

pub(super) struct Field {
    pub label: String,
    pub path: String,
    pub input: Input,
    pub optional: bool,
}

impl Field {
    fn new(label: &str, path: &str, input: Input) -> Self {
        Self {
            label: label.into(),
            path: format!("/{path}"),
            input,
            optional: false,
        }
    }

    const fn optional(mut self) -> Self {
        self.optional = true;
        self
    }

    pub(super) fn edit_text(&self, value: Option<&Value>) -> String {
        match (&self.input, value) {
            (Input::State, Some(Value::String(text))) => format!("text:{text}"),
            (Input::Strings, Some(Value::Array(list))) => list
                .iter()
                .map(|entry| {
                    display(Some(entry))
                        .replace('\\', "\\\\")
                        .replace('|', "\\|")
                })
                .collect::<Vec<_>>()
                .join("|"),
            _ => display(value),
        }
    }

    pub(super) fn parse(&self, text: &str, record: &Value) -> Result<Option<Value>, String> {
        if text.is_empty() && self.optional {
            return Ok(None);
        }
        let value = match self.input {
            Input::Text => {
                if self.path == "/id"
                    && !self.optional
                    && !crate::engine::assets::is_valid_asset_id(text)
                {
                    return Err("Use a sequence ID with letters, digits, dots, hyphens, underscores or internal colons.".into());
                }
                Value::String(text.into())
            }
            Input::Strings => Value::Array(split_list(text)),
            Input::Number => {
                let number = text
                    .parse::<serde_json::Number>()
                    .map_err(|_error| "Enter a finite number.")?;
                let input = text
                    .parse::<f32>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or("The number is outside the supported range.")?;
                check_number(&self.path, input, record)?;
                Value::Number(number)
            }
            Input::Count => Value::from(
                text.parse::<u32>()
                    .map_err(|_error| "Enter a non-negative whole number.")?,
            ),
            Input::State => {
                if let Some(literal) = text.strip_prefix("text:") {
                    Value::String(literal.into())
                } else if let Ok(flag) = text.parse::<bool>() {
                    Value::Bool(flag)
                } else if let Ok(number) = text.parse::<i64>() {
                    Value::from(number)
                } else if let Ok(number) = text.parse::<f32>() {
                    if !number.is_finite() {
                        return Err("Enter a finite state value.".into());
                    }
                    text.parse::<serde_json::Number>()
                        .map_or_else(|_error| Value::from(number), Value::Number)
                } else {
                    Value::String(text.into())
                }
            }
            Input::Toggle | Input::Pick(_) => {
                return Err("Choose one of the listed options.".into());
            }
        };
        Ok(Some(value))
    }

    pub(super) const fn hint(&self) -> &'static str {
        match self.input {
            Input::Text => "Enter text. Return accepts the value and Esc cancels.",
            Input::Number => "Enter a finite value in the indicated units.",
            Input::Count => "Enter a whole number.",
            Input::State => {
                "Use true, false, a number or text. Prefix with text: to keep literal text."
            }
            Input::Strings => {
                "Separate entries with |. Use \\| for a literal bar and \\\\ for a backslash."
            }
            Input::Toggle | Input::Pick(_) => "Choose a value.",
        }
    }
}

fn check_number(path: &str, value: f32, row: &Value) -> Result<(), String> {
    use crate::engine::entities::sequences::{
        MAX_SEQUENCE_ANIMATION_TIMEOUT_S, MAX_SEQUENCE_WAIT_S,
    };
    let action = row
        .get("action")
        .filter(|action| action.is_object())
        .unwrap_or(row);
    match path {
        "/cooldown_seconds" if value < 0.0 => Err("Enter a non-negative cooldown.".into()),
        "/timeout" if !(0.0..=MAX_SEQUENCE_ANIMATION_TIMEOUT_S).contains(&value) => Err(format!(
            "Enter 0 to {MAX_SEQUENCE_ANIMATION_TIMEOUT_S} seconds."
        )),
        "/seconds"
            if tag(row, "step") == "wait" && !(0.0..=MAX_SEQUENCE_WAIT_S).contains(&value) =>
        {
            Err(format!("Enter 0 to {MAX_SEQUENCE_WAIT_S} seconds."))
        }
        "/seconds" | "/action/seconds"
            if tag(action, "action") == "start_timer" && value <= 0.0 =>
        {
            Err("Enter a positive timer period or reset to the timer default.".into())
        }
        "/speed" if tag(row, "step") == "move" && value <= 0.0 => {
            Err("Enter a positive speed.".into())
        }
        _ => Ok(()),
    }
}

fn split_list(text: &str) -> Vec<Value> {
    let mut values = Vec::new();
    let mut entry = String::new();
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '|' {
            values.push(Value::String(std::mem::take(&mut entry)));
        } else if character == '\\' && matches!(characters.peek(), Some('|' | '\\')) {
            if let Some(literal) = characters.next() {
                entry.push(literal);
            }
        } else {
            entry.push(character);
        }
    }
    values.push(Value::String(entry));
    values
}

pub(super) fn display(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(list)) => list
            .iter()
            .map(|entry| display(Some(entry)))
            .collect::<Vec<_>>()
            .join(" | "),
        Some(Value::Object(map)) => ["kind", "action", "task", "response", "sense", "id", "key"]
            .into_iter()
            .find_map(|key| map.get(key)?.as_str())
            .unwrap_or("Configured")
            .replace('_', " "),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => number.to_string(),
    }
}

/// Paths are built solely by the controls below. In particular a text value
/// can never select a different member, property, action or array.
pub(super) fn assign(record: &mut Value, path: &str, value: Option<Value>) -> Result<(), String> {
    if path.is_empty() {
        let replacement = value.ok_or("Select a replacement first.")?;
        if !same_kind(record, &replacement) {
            *record = replacement;
        }
        return Ok(());
    }
    let (prefix, key) = path.rsplit_once('/').ok_or("Invalid event field.")?;
    // An omitted optional displacement has a zero default. Only materialize
    // it when the author edits an axis, preserving every other optional field.
    if matches!(key, "0" | "1" | "2")
        && let Some((parent, vector)) = prefix.rsplit_once('/')
        && matches!(vector, "offset" | "velocity")
        && let Some(fields) = record.pointer_mut(parent).and_then(Value::as_object_mut)
        && fields.get(vector).is_none_or(Value::is_null)
    {
        drop(fields.insert(vector.to_owned(), json!([0_i32, 0_i32, 0_i32])));
    }
    let parent = record
        .pointer_mut(prefix)
        .ok_or("Choose the parent option first.")?;
    match parent {
        Value::Object(fields) => {
            if let Some(input) = value {
                // The task action and its optional request share a single key.
                if key == "key"
                    && fields.get("action").and_then(Value::as_str) == Some("ai_task")
                    && let Some(request) = fields.get_mut("request").and_then(Value::as_object_mut)
                {
                    drop(request.insert("key".into(), input.clone()));
                }
                if key == "level"
                    && fields.get("action").and_then(Value::as_str) == Some("change_level")
                {
                    set_destination(fields, input)?;
                } else if (key == "flags"
                    || matches!(key, "objects" | "object_types")
                        && fields.get("sense").and_then(Value::as_str) == Some("see"))
                    && input.is_string()
                {
                    let list = fields
                        .entry(key)
                        .or_insert_with(|| Value::Array(Vec::new()))
                        .as_array_mut()
                        .ok_or("Choose a list of names first.")?;
                    if list.contains(&input) {
                        list.retain(|entry| *entry != input);
                    } else {
                        list.push(input);
                    }
                } else if !fields.get(key).is_some_and(|old| same_kind(old, &input)) {
                    drop(fields.insert(key.to_owned(), input));
                }
            } else {
                drop(fields.remove(key));
            }
        }
        Value::Array(entries) => {
            let index = key
                .parse::<usize>()
                .map_err(|_error| "Invalid list position.")?;
            if index == entries.len() {
                entries.push(value.ok_or("Choose an item to add.")?);
            } else if let Some(slot) = entries.get_mut(index) {
                if let Some(input) = value {
                    if !same_kind(slot, &input) {
                        *slot = input;
                    }
                } else {
                    drop(entries.remove(index));
                }
            } else {
                return Err("The list selection changed.".into());
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {
            return Err("This event field needs a different parent type.".into());
        }
    }
    Ok(())
}

fn set_destination(
    fields: &mut serde_json::Map<String, Value>,
    mut input: Value,
) -> Result<(), String> {
    if let Some(flags) = fields.get("level").and_then(|level| level.get("flags")) {
        if let Some(link) = input.as_object_mut() {
            drop(link.insert("flags".into(), flags.clone()));
        } else if flags.as_array().is_some_and(|names| !names.is_empty()) {
            return Err("Clear Shared latch flags before switching to a player start.".into());
        }
    }
    drop(fields.insert("level".into(), input));
    Ok(())
}

fn same_kind(old: &Value, new: &Value) -> bool {
    [
        "action", "step", "check", "kind", "task", "response", "sense",
    ]
    .into_iter()
    .any(|key| {
        old.get(key)
            .and_then(Value::as_str)
            .is_some_and(|kind| new.get(key).and_then(Value::as_str) == Some(kind))
    })
}

fn text(label: &str, key: &str) -> Field {
    Field::new(label, key, Input::Text)
}
fn number(label: &str, key: &str) -> Field {
    Field::new(label, key, Input::Number)
}
fn flag(label: &str, key: &str) -> Field {
    Field::new(label, key, Input::Toggle)
}
fn count(label: &str, key: &str) -> Field {
    Field::new(label, key, Input::Count)
}
fn choose(label: &str, key: &str, source: Source) -> Field {
    Field::new(label, key, Input::Pick(source))
}
fn options(label: &str, key: &str, values: &'static [&'static str]) -> Field {
    choose(label, key, Source::Values(values))
}
fn target(role: Role) -> Field {
    choose("Target", "target", Source::Target(role))
}
fn vector(out: &mut Vec<Field>, label: &str, path: &str) {
    for (index, axis) in ["X", "Y", "Z"].into_iter().enumerate() {
        out.push(number(
            &format!("{label} {axis}"),
            &format!("{path}/{index}"),
        ));
    }
}
fn tag<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(super) fn for_record(draft: &Draft) -> Vec<Field> {
    let Some(record) = draft.current() else {
        return Vec::new();
    };
    match draft.section {
        Section::Binding => vec![
            choose("Event", "on", Source::Event),
            if draft.logic_source() {
                options("Output", "key", &["on", "off"])
            } else {
                text("Filter key", "key").optional()
            },
            text("Binding ID", "id").optional(),
            flag("Run once", "once").optional(),
            number("Cooldown (s)", "cooldown_seconds").optional(),
        ],
        Section::Conditions => condition_fields(record),
        Section::Actions => action_fields(record, draft),
        Section::Sequences => sequence_fields(record),
        Section::Steps => step_fields(record, draft),
    }
}

fn condition_fields(record: &Value) -> Vec<Field> {
    let instance = |role| choose("Target", "target", Source::Instance(role));
    match tag(record, "check") {
        "state" => vec![
            instance(Role::State),
            choose(
                "State name",
                "name",
                Source::States(tag(record, "target").into()),
            ),
            Field::new("Expected value", "equals", Input::State),
        ],
        "locked" | "unlocked" | "door_open" | "door_closed" => vec![instance(Role::Door)],
        _ => vec![instance(Role::Any)],
    }
}

fn sequence_fields(record: &Value) -> Vec<Field> {
    let mut fields = vec![
        text("Sequence ID", "id"),
        flag("Loop sequence", "looped").optional(),
        options("After move", "after_move", &["return_home", "stay"]).optional(),
    ];
    if record.get("cinematic").is_none_or(Value::is_null) {
        fields.push(choose(
            "Start camera",
            "cinematic",
            Source::Variants(vec![(
                "Add camera start",
                json!({"start":{"position":[0_i32,1.6_f64,0_i32],"yaw_degrees":0_i32,"pitch_degrees":0_i32}}),
            )]),
        ));
    } else {
        fields.push(
            choose(
                "Camera start",
                "cinematic",
                Source::Variants(vec![(
                    "Keep camera start",
                    record.get("cinematic").cloned().unwrap_or_default(),
                )]),
            )
            .optional(),
        );
        vector(&mut fields, "Start (m)", "cinematic/start/position");
        fields.extend([
            number("Yaw (deg)", "cinematic/start/yaw_degrees"),
            number("Pitch (deg)", "cinematic/start/pitch_degrees"),
        ]);
    }
    fields
}

fn step_fields(record: &Value, draft: &Draft) -> Vec<Field> {
    match tag(record, "step") {
        "wait" => vec![number("Wait (s)", "seconds")],
        "wait_animation" => vec![
            text("Animation clip", "clip").optional(),
            number("Timeout (s)", "timeout").optional(),
        ],
        "move" => movement_fields(false),
        "face" => vec![number("Yaw (deg)", "yaw_degrees")],
        "emit" => vec![
            choose("Event", "on", Source::Emit),
            text("Key", "key").optional(),
        ],
        "set_state" => state_fields(),
        "camera" => camera_fields(record),
        "action" => {
            let mut fields = vec![choose("Run action", "action", Source::Action)];
            if let Some(action) = record.get("action") {
                fields.extend(action_fields(action, draft).into_iter().map(|mut field| {
                    field.path.insert_str(0, "/action");
                    field
                }));
            }
            fields
        }
        _ => vec![],
    }
}

fn camera_target(out: &mut Vec<Field>, record: &Value, path: &str) {
    out.push(choose(
        "Camera target",
        path,
        Source::Variants(vec![
            (
                "World point",
                json!({"kind":"point","position":[0_i32,1_i32,0_i32]}),
            ),
            (
                "Follow entity",
                json!({"kind":"entity","id":"","offset":[0_i32,0_i32,0_i32]}),
            ),
        ]),
    ));
    if record
        .pointer(&format!("/{path}/kind"))
        .and_then(Value::as_str)
        == Some("entity")
    {
        out.push(choose(
            "Entity",
            &format!("{path}/id"),
            Source::Instance(Role::Any),
        ));
        vector(out, "Offset (m)", &format!("{path}/offset"));
    } else {
        vector(out, "Point (m)", &format!("{path}/position"));
    }
}

fn camera_fields(record: &Value) -> Vec<Field> {
    let mut out = vec![
        number("Duration (s)", "seconds"),
        choose(
            "Motion",
            "motion",
            Source::Variants(vec![
                (
                    "Move to point",
                    json!({"kind":"move","position":[0_i32,1.6_f64,0_i32]}),
                ),
                (
                    "Follow",
                    json!({"kind":"follow","target":{"kind":"point","position":[0_i32,0_i32,0_i32]},"offset":[0_i32,1.6_f64,0_i32]}),
                ),
                (
                    "Orbit",
                    json!({"kind":"orbit","target":{"kind":"point","position":[0_i32,0_i32,0_i32]},"radius":2_i32,"height":1.6_f64,"start_degrees":0_i32,"sweep_degrees":90_i32}),
                ),
            ]),
        ),
    ];
    match record.pointer("/motion/kind").and_then(Value::as_str) {
        Some("move") => {
            vector(&mut out, "Destination (m)", "motion/position");
            out.push(options("Easing", "motion/easing", &["linear", "smooth"]).optional());
        }
        Some("follow") => {
            camera_target(&mut out, record, "motion/target");
            vector(&mut out, "Follow (m)", "motion/offset");
        }
        Some("orbit") => {
            camera_target(&mut out, record, "motion/target");
            out.extend([
                number("Radius (m)", "motion/radius"),
                number("Height (m)", "motion/height"),
                number("Start (deg)", "motion/start_degrees"),
                number("Sweep (deg)", "motion/sweep_degrees"),
            ]);
        }
        _ => {}
    }
    out.push(
        choose(
            "Camera aim",
            "aim",
            Source::Variants(vec![
                ("Keep facing", json!({"kind":"keep"})),
                (
                    "Yaw and pitch",
                    json!({"kind":"angles","yaw_degrees":0_i32,"pitch_degrees":0_i32}),
                ),
                (
                    "Look at",
                    json!({"kind":"look_at","target":{"kind":"point","position":[0_i32,1_i32,0_i32]}}),
                ),
            ]),
        )
        .optional(),
    );
    match record.pointer("/aim/kind").and_then(Value::as_str) {
        Some("angles") => out.extend([
            number("Yaw (deg)", "aim/yaw_degrees"),
            number("Pitch (deg)", "aim/pitch_degrees"),
        ]),
        Some("look_at") => camera_target(&mut out, record, "aim/target"),
        _ => {}
    }
    out
}

fn movement_fields(action: bool) -> Vec<Field> {
    let mut out = Vec::new();
    if action {
        out.push(target(Role::Template).optional());
    }
    let speed = number("Speed (m/s)", "speed");
    out.extend([
        number("X (m)", "x"),
        number("Y (m)", "y").optional(),
        number("Z (m)", "z"),
        if action { speed.optional() } else { speed },
    ]);
    out
}

fn state_fields() -> Vec<Field> {
    vec![
        text("State name", "name"),
        Field::new("Value", "value", Input::State),
    ]
}

fn action_fields(record: &Value, draft: &Draft) -> Vec<Field> {
    match tag(record, "action") {
        "open" | "close" | "lock" | "unlock" => vec![target(Role::Door).optional()],
        "toggle" => vec![target(Role::Switch).optional()],
        "enable" | "disable" | "stop_sequence" => vec![target(Role::Any).optional()],
        "toggle_label" => vec![target(Role::Label).optional()],
        "set_prompt" => vec![
            target(Role::Interaction).optional(),
            text("Prompt", "prompt"),
        ],
        "set_light" => vec![target(Role::Light).optional(), flag("On", "on")],
        "start_timer" => vec![
            target(Role::Timer).optional(),
            number("Period (s)", "seconds").optional(),
            flag("Repeat", "repeat").optional(),
        ],
        "stop_timer" => vec![target(Role::Timer).optional()],
        "start_sequence" => vec![
            choose("Sequence", "sequence", Source::Sequence),
            target(Role::Any).optional(),
        ],
        "play_sound" => vec![
            target(Role::Sound).optional(),
            choose("Sound", "sound", Source::Sound).optional(),
            flag("Loop", "loop").optional(),
        ],
        "stop_sound" => vec![target(Role::Sound).optional()],
        "play_animation" | "toggle_animation" => {
            let mut out = vec![
                target(Role::Animation).optional(),
                text("Clip", "clip").optional(),
            ];
            if tag(record, "action") == "play_animation" {
                out.push(flag("Loop", "loop").optional());
            }
            out
        }
        "signal" => vec![
            target(Role::Node),
            choose(
                "Input",
                "input",
                Source::Signal(tag(record, "target").into()),
            ),
        ],
        "set_state" => {
            let mut out = vec![target(Role::State).optional()];
            let mut controls = state_fields();
            let owner = record.get("target").and_then(Value::as_str).or_else(|| {
                draft
                    .source()
                    .filter(|_| !draft.section.sequence())
                    .map(|source| source.id.as_str())
            });
            if let Some(id) = owner
                && draft
                    .targets
                    .get(id)
                    .is_some_and(|facts| !facts.states.is_empty())
                && let Some(name) = controls.first_mut()
            {
                *name = choose("State name", "name", Source::States(id.into()));
            }
            out.extend(controls);
            out
        }
        "move_object" => movement_fields(true),
        "change_material" => vec![
            target(Role::Material).optional(),
            choose(
                "Material variant",
                "variant",
                Source::Material(tag(record, "target").into()),
            ),
        ],
        "run_script" => vec![
            choose("Module", "script", Source::Script),
            choose(
                "Handler",
                "handler",
                Source::Handler(tag(record, "script").into()),
            ),
        ],
        "change_level" => {
            let mut out = vec![choose("Destination", "level", Source::Destination)];
            if record.pointer("/level/marker").is_some() {
                out.push(choose("Shared latch flags", "level/flags", Source::Flags).optional());
            }
            out
        }
        _ => world_action_fields(record),
    }
}

fn world_action_fields(record: &Value) -> Vec<Field> {
    match tag(record, "action") {
        "spawn_entity" => vec![
            choose("Point", "point", Source::Point).optional(),
            choose("Template", "template", Source::Template).optional(),
            choose("Group", "group", Source::Group).optional(),
            text("Runtime name", "name").optional(),
        ],
        "set_active" => vec![
            Field::new("Actor IDs (| separated)", "targets", Input::Strings),
            flag("Active", "active"),
        ],
        "reset_scope" => vec![Field::new(
            "Owner IDs (| separated)",
            "targets",
            Input::Strings,
        )],
        "actor_route" => {
            let mut fields = vec![
                text("Spawn name or group", "target"),
                options(
                    "Operation",
                    "operation",
                    &["assign", "start", "stop", "restart"],
                ),
            ];
            if tag(record, "operation") == "assign" {
                fields.push(choose("Route", "route", Source::Route));
            }
            fields
        }
        "despawn_entity" => vec![choose("Entity or group", "target", Source::Despawn)],
        "set_weather_strength" => vec![
            number("Strength", "strength"),
            number("Transition (s)", "transition_seconds"),
        ],
        "set_weather_cycle" => vec![flag("Cycle enabled", "enabled")],
        "save_checkpoint" => vec![text("Slot title", "name")],
        "show_message" => vec![
            text("Title", "title"),
            Field::new("Lines", "lines", Input::Strings),
        ],
        "show_conversation" => vec![
            choose("First actor", "actors/0", Source::Target(Role::Agent)),
            choose("Second actor", "actors/1", Source::Target(Role::Agent)),
            text("Title", "title"),
            text("Speech", "line"),
        ],
        "end_run" => vec![
            flag("Won", "won"),
            text("Title", "title"),
            text("Detail", "detail"),
        ],
        "health" => health_fields(record),
        "player_form" => vec![
            choose("Model", "model", Source::Form).optional(),
            number("Scale", "scale").optional(),
        ],
        "activate_physics_group" | "reset_physics_group" => {
            vec![choose("Physics group", "group", Source::Physics)]
        }
        "mannequin_pins" => vec![
            target(Role::Pins),
            choose("Physics group", "group", Source::Physics),
            flag("Enabled", "enabled").optional(),
        ],
        "ragdoll" => {
            let mut out = vec![target(Role::Any).optional(), flag("Enabled", "enabled")];
            vector(&mut out, "Velocity (m/s)", "velocity");
            out
        }
        "blood" => {
            let mut out = vec![count("Droplets", "emission/droplets")];
            vector(&mut out, "Origin (m)", "emission/origin");
            vector(&mut out, "Direction", "emission/direction");
            out
        }
        "navigate" | "ai_senses" | "ai_pause" | "ai_task" | "handoff_item" | "release_item"
        | "retire_hidden" => agents::fields(record),
        _ => Vec::new(),
    }
}

fn health_fields(record: &Value) -> Vec<Field> {
    let mut out = vec![choose(
        "Affects",
        "target",
        Source::Variants(vec![
            ("Player", json!({"kind":"player"})),
            ("Entity", json!({"kind":"entity","id":""})),
        ]),
    )];
    if record.pointer("/target/kind").and_then(Value::as_str) == Some("entity") {
        out.push(choose("Entity", "target/id", Source::Target(Role::Any)));
    }
    out.extend([
        options("Change", "change/kind", &["damage", "heal", "health_kit"]),
        count("HP", "change/hp"),
    ]);
    out
}
