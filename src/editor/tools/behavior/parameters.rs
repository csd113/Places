//! Values in a behavior draft are sparse. Defaults are presentation only.
//! A single submitted field changes only that key in the original record.
use super::{Draft, Value, json, model::Field};
use crate::engine::ai::{
    AiBehavior, AiDef,
    authoring::{SenseRule, TaskDef, TaskRequest},
};

/// Roles are exact strings. Spaces at a boundary are part of a role.
pub(super) fn parse_roles(text: &str) -> Value {
    let mut roles = Vec::new();
    let mut role = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '|' {
            roles.push(Value::String(std::mem::take(&mut role)));
        } else if ch == '\\' && matches!(chars.peek(), Some('|' | '\\')) {
            if let Some(literal) = chars.next() {
                role.push(literal);
            }
        } else {
            role.push(ch);
        }
    }
    roles.push(Value::String(role));
    Value::Array(roles)
}

pub(super) fn render_roles(roles: &[Value]) -> String {
    roles
        .iter()
        .filter_map(Value::as_str)
        .map(|role| role.replace('\\', "\\\\").replace('|', "\\|"))
        .collect::<Vec<_>>()
        .join("|")
}

pub(super) fn profile(plan: &Value) -> Vec<Field> {
    let defaults = serde_json::to_value(AiDef::default()).unwrap_or_default();
    let mut fields = Vec::new();
    for (key, label) in [
        ("behavior", "Baseline behavior"),
        ("role", "My role"),
        ("reacts_to", r"React to roles (| splits, \| literal)"),
        ("can_open_doors", "Open unlocked doors"),
        ("walk_speed", "Walk (m/s)"),
        ("run_speed", "Run (m/s)"),
        ("sight_range", "Sight (m, 0 disables)"),
        ("sight_fov_degrees", "Horizontal field of view (deg)"),
        ("hearing_range", "Hearing (m, 0 disables)"),
        ("flee_distance", "Flee separation (m)"),
        ("pursue_distance", "Pursuit limit (m)"),
        ("search_after_seconds", "Time to search (s)"),
        ("search_radius", "Search radius (m)"),
        ("catch_radius", "Catch radius (m)"),
        ("catch_height", "Catch height (m)"),
        ("wander_radius", "Wander radius (m)"),
        ("idle_seconds", "Idle time (s)"),
        ("hide_seconds", "Hidden time (s)"),
        ("idle_clip", "Stopped clip"),
        ("move_clip", "Moving clip"),
    ] {
        fields.push(Field {
            path: format!("/{key}"),
            label: label.into(),
            value: plan
                .get(key)
                .or_else(|| defaults.get(key))
                .cloned()
                .unwrap_or_default(),
            optional: true,
        });
    }
    if let Some(area) = plan.get("home_bounds").filter(|area| area.is_object()) {
        for (key, label) in [
            ("x", "Home X"),
            ("z", "Home Z"),
            ("width", "Home width"),
            ("depth", "Home depth"),
            ("min_y", "Lowest floor"),
            ("max_y", "Highest floor"),
        ] {
            fields.push(Field {
                path: format!("/home_bounds/{key}"),
                label: format!("{label} (m)"),
                value: area.get(key).cloned().unwrap_or_default(),
                optional: false,
            });
        }
    }
    if let Some(anchors) = plan.get("hide_anchors").and_then(Value::as_array) {
        for (index, anchor) in anchors.iter().enumerate() {
            append_fields(
                &mut fields,
                &format!("/hide_anchors/{index}"),
                &format!("Shelter {} (m)", index.saturating_add(1)),
                anchor,
            );
            remove_point(&mut fields, "shelter", "/hide_anchors", index);
        }
    }
    fields
}

fn remove_point(fields: &mut Vec<Field>, label: &str, path: &str, index: usize) {
    fields.push(Field {
        path: format!("{path}/{index}"),
        label: format!("Remove {label} {}", index.saturating_add(1)),
        value: Value::String("Remove point".into()),
        optional: false,
    });
}

pub(super) fn names() -> Vec<String> {
    use AiBehavior as A;
    [
        A::Idler,
        A::Wanderer,
        A::Prey,
        A::Predator,
        A::Follower,
        A::Skittish,
    ]
    .into_iter()
    .map(|kind| kind.name().to_owned())
    .collect()
}

fn resolved<T: serde::de::DeserializeOwned + serde::Serialize>(value: &Value) -> Option<Value> {
    serde_json::from_value::<T>(value.clone())
        .ok()
        .and_then(|field| serde_json::to_value(field).ok())
}

impl Draft {
    pub(in crate::editor) fn fields(&self) -> Vec<Field> {
        let Some(path) = &self.selected else {
            return profile(&self.plan);
        };
        let Some(value) = self.plan.pointer(path) else {
            return vec![];
        };
        let projected = if value.get("filter").is_some() {
            resolved::<SenseRule>(value)
        } else if value.get("definition").is_some() {
            resolved::<TaskRequest>(value)
        } else {
            resolved::<TaskDef>(value)
        };
        let mut fields = Vec::new();
        append_fields(&mut fields, path, "", projected.as_ref().unwrap_or(value));
        fields
    }

    pub(super) fn assign(&mut self, path: &str, value: Option<Value>) -> Result<(), String> {
        let (parent, key) = path.rsplit_once('/').ok_or("Invalid behavior parameter")?;
        let owner = self
            .plan
            .pointer_mut(parent)
            .ok_or("Select an existing block first")?;
        if let Some(map) = owner.as_object_mut() {
            if let Some(input) = value {
                drop(map.insert(key.to_owned(), input));
            } else {
                drop(map.remove(key));
            }
        } else {
            let index = key
                .parse::<usize>()
                .map_err(|_error| "Invalid point index")?;
            let list = owner.as_array_mut().ok_or("Expected a list of points")?;
            let previous = list.get_mut(index).ok_or("Choose an existing point")?;
            if let Some(input) = value {
                *previous = input;
            } else if parent.ends_with("/points") && list.len() == 1 {
                return Err("A patrol needs at least one point.".into());
            } else {
                drop(list.remove(index));
            }
        }
        Ok(())
    }

    pub(super) fn reset_field(&mut self, index: usize) -> Result<(), String> {
        let fields = self.fields();
        let field = fields
            .get(index)
            .filter(|f| f.optional)
            .ok_or("This parameter is required.")?;
        self.assign(&field.path, None)
    }

    pub(super) fn home(&mut self, doc: &crate::editor::Document) -> Result<(), String> {
        if self.plan.get("home_bounds").is_some_and(Value::is_object) {
            self.assign("/home_bounds", None)?;
            self.field_page = 0;
        } else {
            let [x, _, z] = doc.transform(self.id)?.position;
            let room = doc
                .level()
                .rooms
                .iter()
                .find(|area| {
                    x >= area.x
                        && x <= area.x + area.width
                        && z >= area.z
                        && z <= area.z + area.depth
                })
                .ok_or("Place the actor inside a room before setting home bounds.")?;
            self.assign(
                "/home_bounds",
                Some(json!({
                    "x":room.x,"z":room.z,"width":room.width,"depth":room.depth,
                    "min_y":room.floor_y,"max_y":room.floor_y
                })),
            )?;
            self.field_page = self
                .fields()
                .iter()
                .position(|f| f.path == "/home_bounds/x")
                .unwrap_or_default()
                / 6;
        }
        Ok(())
    }
}

fn append_fields(fields: &mut Vec<Field>, path: &str, label: &str, value: &Value) {
    match value {
        Value::Object(map) => {
            if path.ends_with("/response/request/definition")
                && let Some(task) = map.get("task")
            {
                fields.push(Field {
                    path: format!("{path}/task"),
                    label: "Response task (changing replaces settings)".into(),
                    value: task.clone(),
                    optional: false,
                });
            }
            for (key, child) in map {
                if matches!(key.as_str(), "steps" | "request")
                    || matches!(key.as_str(), "task" | "sense" | "response") && !child.is_object()
                {
                    continue;
                }
                if key == "speed" {
                    fields.push(Field {
                        path: format!("{path}/{key}"),
                        label: "Speed (m/s)".into(),
                        value: child.clone(),
                        optional: map.get("task").and_then(Value::as_str) == Some("move"),
                    });
                    continue;
                }
                let title = key.replace('_', " ");
                let caption = if label.is_empty() || key == "definition" || label == "definition" {
                    title
                } else {
                    format!("{label} / {title}")
                };
                append_fields(fields, &format!("{path}/{key}"), &caption, child);
            }
        }
        Value::Array(values) if !values.is_empty() && !values.iter().all(Value::is_string) => {
            for (index, child) in values.iter().enumerate() {
                let point = path.ends_with("/points");
                let heading = if point {
                    format!("Patrol {} (m)", index.saturating_add(1))
                } else {
                    format!(
                        "{label} {}",
                        ["X", "Y", "Z"].get(index).copied().unwrap_or("point")
                    )
                };
                append_fields(fields, &format!("{path}/{index}"), &heading, child);
                if point {
                    remove_point(fields, "patrol point", path, index);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) | Value::Array(_) => {
            let key = path.rsplit('/').next().unwrap_or_default();
            let optional = matches!(
                key,
                "clip"
                    | "socket"
                    | "yaw_degrees"
                    | "kind"
                    | "reach"
                    | "contact_seconds"
                    | "hold_seconds"
                    | "search_radius"
                    | "looped"
                    | "track_player"
                    | "decision_seconds"
                    | "categories"
                    | "objects"
                    | "object_types"
                    | "entities"
                    | "player"
            );
            fields.push(Field {
                path: path.into(),
                label: label.into(),
                value: value.clone(),
                optional,
            });
        }
    }
}
