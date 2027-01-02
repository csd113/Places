//! AI actions edit the engine's scoped task request and sense rules directly.
use super::{
    Field, Role, Source, Value, choose, count, flag, json, number, options, tag, target, text,
    vector,
};

pub(super) fn fields(record: &Value) -> Vec<Field> {
    let kind = tag(record, "action");
    if matches!(kind, "handoff_item" | "release_item" | "retire_hidden") {
        return vec![target(Role::Carry)];
    }
    let mut out = vec![target(Role::Agent)];
    match kind {
        "navigate" => {
            vector(&mut out, "Goal (m)", "position");
            out.push(number("Speed (m/s)", "speed_mps").optional());
        }
        "ai_pause" => out.extend([text("Pause key", "key"), flag("Paused", "paused")]),
        "ai_task" => {
            out.push(text("Task key", "key"));
            if let Some(request) = record.get("request").filter(|request| !request.is_null()) {
                out.push(
                    choose(
                        "Request",
                        "request",
                        Source::Variants(vec![("Keep assignment", request.clone())]),
                    )
                    .optional(),
                );
                request_fields(&mut out, record, "request");
            } else {
                out.push(choose(
                    "Assign or clear",
                    "request",
                    Source::Variants(vec![("Assign task", request_value(tag(record, "key")))]),
                ));
            }
        }
        "ai_senses" => senses(&mut out, record),
        _ => {}
    }
    out
}

fn request_value(key: &str) -> Value {
    json!({"key":key,"priority":50,"definition":{"task":"wait","seconds":2}})
}

fn request_fields(out: &mut Vec<Field>, record: &Value, path: &str) {
    if path != "request" {
        out.push(text("Request key", &format!("{path}/key")));
    }
    out.push(count("Priority (0-200)", &format!("{path}/priority")));
    task(out, record, &format!("{path}/definition"), 0);
}

fn task_kinds(depth: u8) -> Source {
    let point = json!({"target":"","approach":[0_i32,0_i32,0_i32],"contact":[0_i32,1_i32,0_i32]});
    let mut types = vec![
        ("Move", json!({"task":"move","point":[0_i32,0_i32,0_i32]})),
        ("Wait", json!({"task":"wait","seconds":2_i32})),
        (
            "Investigate",
            json!({"task":"investigate","point":[0_i32,0_i32,0_i32],"seconds":5_i32,"radius":1_i32}),
        ),
        (
            "Fetch",
            json!({"task":"fetch","item":{"match":"id","value":""},"destination":point}),
        ),
        ("Use", json!({"task":"use","point":point})),
        (
            "Follow",
            json!({"task":"follow","target":"player","distance":2_i32,"memory_seconds":5_i32}),
        ),
        (
            "Patrol",
            json!({"task":"patrol","points":[[0_i32,0_i32,0_i32]],"speed":1_i32,"memory_seconds":5_i32}),
        ),
    ];
    if depth < 3 {
        types.push((
            "Routine",
            json!({"task":"routine","steps":[{"task":"wait","seconds":1_i32}]}),
        ));
    }
    Source::Variants(types)
}

fn task(out: &mut Vec<Field>, record: &Value, path: &str, depth: u8) {
    let select = choose("Task", path, task_kinds(depth));
    out.push(if depth > 0 { select.optional() } else { select });
    let Some(entry) = record.pointer(&format!("/{path}")) else {
        return;
    };
    match tag(entry, "task") {
        "wait" => out.push(number("Wait (s)", &format!("{path}/seconds"))),
        "move" | "investigate" => {
            vector(out, "Goal (m)", &format!("{path}/point"));
            if tag(entry, "task") == "move" {
                out.push(number("Speed (m/s)", &format!("{path}/speed")).optional());
            } else {
                out.extend([
                    number("Duration (s)", &format!("{path}/seconds")),
                    number("Radius (m)", &format!("{path}/radius")),
                ]);
            }
        }
        "follow" => out.extend([
            choose("Follow actor", &format!("{path}/target"), Source::Npc),
            number("Distance (m)", &format!("{path}/distance")),
            number("Memory (s)", &format!("{path}/memory_seconds")),
        ]),
        "fetch" => {
            out.extend([
                options(
                    "Match by",
                    &format!("{path}/item/match"),
                    &["id", "object_type"],
                ),
                choose(
                    "Movable item or model",
                    &format!("{path}/item/value"),
                    Source::Npc,
                ),
                number("Search radius (m)", &format!("{path}/search_radius")).optional(),
            ]);
            use_point(out, &format!("{path}/destination"));
        }
        "use" => use_point(out, &format!("{path}/point")),
        "patrol" => {
            out.extend([
                number("Speed (m/s)", &format!("{path}/speed")),
                number("Memory (s)", &format!("{path}/memory_seconds")),
                flag("Track player", &format!("{path}/track_player")).optional(),
                number("Decision (s)", &format!("{path}/decision_seconds")).optional(),
            ]);
            let count = entry
                .get("points")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            for index in 0..count {
                let prefix = format!("{path}/points/{index}");
                out.push(
                    choose(
                        &format!("Point {}", index.saturating_add(1)),
                        &prefix,
                        Source::Variants(vec![("Reset to origin", json!([0_i32, 0_i32, 0_i32]))]),
                    )
                    .optional(),
                );
                vector(out, "Point (m)", &prefix);
            }
            if count < 32 {
                out.push(choose(
                    "Add point",
                    &format!("{path}/points/{count}"),
                    Source::Variants(vec![("New point", json!([0_i32, 0_i32, 0_i32]))]),
                ));
            }
        }
        "routine" if depth < 3 => {
            out.push(flag("Loop routine", &format!("{path}/looped")).optional());
            let count = entry
                .get("steps")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            for index in 0..count {
                task(
                    out,
                    record,
                    &format!("{path}/steps/{index}"),
                    depth.saturating_add(1),
                );
            }
            if count < 32 {
                out.push(choose(
                    "Add task",
                    &format!("{path}/steps/{count}"),
                    task_kinds(depth.saturating_add(1)),
                ));
            }
        }
        _ => {}
    }
}

fn use_point(out: &mut Vec<Field>, path: &str) {
    out.push(choose("Use target", &format!("{path}/target"), Source::Npc));
    vector(out, "Approach (m)", &format!("{path}/approach"));
    vector(out, "Contact (m)", &format!("{path}/contact"));
    out.extend([
        options(
            "Interaction",
            &format!("{path}/kind"),
            &["interact", "door", "chair", "switch", "shelf"],
        )
        .optional(),
        number("Yaw (deg)", &format!("{path}/yaw_degrees")).optional(),
        number("Reach (m)", &format!("{path}/reach")).optional(),
        number("Time to touch (s)", &format!("{path}/contact_seconds")).optional(),
        number("Hold (s)", &format!("{path}/hold_seconds")).optional(),
        text("Animation clip", &format!("{path}/clip")).optional(),
        text("Hand socket", &format!("{path}/socket")).optional(),
    ]);
}

fn senses(out: &mut Vec<Field>, record: &Value) {
    let Some(rules) = record.get("rules").and_then(Value::as_array) else {
        return;
    };
    for (index, rule) in rules.iter().enumerate() {
        let prefix = format!("rules/{index}");
        let filter = format!("{prefix}/filter");
        let response = format!("{prefix}/response");
        out.push(
            choose(
                &format!("Rule {}", index.saturating_add(1)),
                &prefix,
                Source::Variants(vec![("Keep rule", rule.clone())]),
            )
            .optional(),
        );
        out.push(choose(
            "Sense",
            &filter,
            Source::Variants(vec![
                ("Hear", json!({"sense":"hear","radius":10_i32})),
                (
                    "See",
                    json!({"sense":"see","player":true,"range":10_i32,"fov_degrees":90_i32}),
                ),
            ]),
        ));
        if rule.pointer("/filter/sense").and_then(Value::as_str) == Some("hear") {
            out.extend([
                choose(
                    "Noise categories",
                    &format!("{filter}/categories"),
                    Source::Noise(
                        rule.pointer("/filter/categories")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default(),
                    ),
                )
                .optional(),
                number("Radius (m)", &format!("{filter}/radius")),
            ]);
        } else {
            out.extend([
                flag("See player", &format!("{filter}/player")).optional(),
                flag("See entities", &format!("{filter}/entities")).optional(),
                choose("Sight objects", &format!("{filter}/objects"), Source::Npc).optional(),
                choose(
                    "Sight object types",
                    &format!("{filter}/object_types"),
                    Source::Npc,
                )
                .optional(),
                number("Range (m)", &format!("{filter}/range")),
                number("Field of view (deg)", &format!("{filter}/fov_degrees")),
            ]);
        }
        out.push(choose(
            "Response",
            &response,
            Source::Variants(vec![
                (
                    "Investigate",
                    json!({"response":"investigate","seconds":3_i32,"radius":1_i32}),
                ),
                (
                    "Task",
                    json!({"response":"task","request":request_value("respond")}),
                ),
                (
                    "Alert",
                    json!({"response":"alert","radius":10_i32,"hops":1_i32}),
                ),
            ]),
        ));
        match rule.pointer("/response/response").and_then(Value::as_str) {
            Some("task") => request_fields(out, record, &format!("{response}/request")),
            Some("alert") => out.extend([
                number("Radius (m)", &format!("{response}/radius")),
                count("Alert hops", &format!("{response}/hops")),
            ]),
            _ => out.extend([
                number("Duration (s)", &format!("{response}/seconds")),
                number("Radius (m)", &format!("{response}/radius")),
            ]),
        }
    }
    if rules.len() < 16 {
        out.push(choose(
            "Add rule",
            &format!("rules/{}", rules.len()),
            Source::Variants(vec![(
                "Listen for a sound",
                json!({"filter":{"sense":"hear","radius":10_i32},"response":{"response":"investigate","seconds":3_i32,"radius":1_i32}})
            )]),
        ));
    }
}
