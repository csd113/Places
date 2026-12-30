use super::parameters;
use super::{Command, ObjectId, Value, json};
use crate::editor::document::{Document, EditRevision, ObjectHandle, behavior::NpcTarget};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    Move,
    Wait,
    Investigate,
    Fetch,
    Use,
    Follow,
    Routine,
    Patrol,
    Hear,
    See,
}
impl Block {
    pub(crate) const ALL: [Self; 10] = [
        Self::Routine,
        Self::Move,
        Self::Wait,
        Self::Investigate,
        Self::Fetch,
        Self::Use,
        Self::Follow,
        Self::Patrol,
        Self::Hear,
        Self::See,
    ];
    const TASKS: [(&'static str, Self); 8] = [
        ("routine", Self::Routine),
        ("move", Self::Move),
        ("wait", Self::Wait),
        ("investigate", Self::Investigate),
        ("fetch", Self::Fetch),
        ("use", Self::Use),
        ("follow", Self::Follow),
        ("patrol", Self::Patrol),
    ];
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Move => "Move to location",
            Self::Wait => "Wait",
            Self::Investigate => "Investigate / search",
            Self::Fetch => "Fetch / deliver",
            Self::Use => "Use environment",
            Self::Follow => "Follow / escort",
            Self::Routine => "Ordered routine",
            Self::Patrol => "Patrol",
            Self::Hear => "When hearing",
            Self::See => "When seeing",
        }
    }
    fn value(self) -> Value {
        let contact = json!({"target":"","approach":[0.0_f32,0.0_f32,0.0_f32],"contact":[0.0_f32,1.0_f32,0.0_f32],"reach":1.5_f32,"yaw_degrees":0.0_f32,"kind":if matches!(self, Self::Fetch) { "shelf" } else { "interact" },"contact_seconds":0.35_f32,"hold_seconds":0.0_f32});
        match self {
            Self::Move => json!({"task":"move","point":[0.0_f32,0.0_f32,0.0_f32],"speed":1.2_f32}),
            Self::Wait => json!({"task":"wait","seconds":1.0_f32}),
            Self::Investigate => {
                json!({"task":"investigate","point":[0.0_f32,0.0_f32,0.0_f32],"seconds":8.0_f32,"radius":3.0_f32})
            }
            Self::Fetch => {
                json!({"task":"fetch","item":{"match":"id","value":""},"destination":contact,"search_radius":30.0_f32})
            }
            Self::Use => json!({"task":"use","point":contact}),
            Self::Follow => {
                json!({"task":"follow","target":"player","distance":1.6_f32,"memory_seconds":12.0_f32})
            }
            Self::Routine => json!({"task":"routine","steps":[],"looped":false}),
            Self::Patrol => {
                json!({"task":"patrol","points":[[0.0_f32,0.0_f32,0.0_f32]],"speed":1.2_f32,"memory_seconds":12.0_f32,"track_player":false,"decision_seconds":0.8_f32})
            }
            Self::Hear => {
                json!({"filter":{"sense":"hear","categories":[],"radius":12.0_f32},"response":{"response":"investigate","seconds":8.0_f32,"radius":3.0_f32}})
            }
            Self::See => {
                json!({"filter":{"sense":"see","player":true,"entities":false,"objects":[],"object_types":[],"range":20.0_f32,"fov_degrees":100.0_f32},"response":{"response":"investigate","seconds":8.0_f32,"radius":3.0_f32}})
            }
        }
    }
}
pub struct Row {
    pub path: String,
    pub label: String,
    pub depth: usize,
}
pub struct Field {
    pub path: String,
    pub label: String,
    pub value: Value,
    pub optional: bool,
}
pub struct Choices {
    pub path: String,
    pub values: Vec<String>,
    pub multiple: bool,
}
pub struct Draft {
    pub id: ObjectId,
    pub(super) owner: ObjectHandle,
    pub(super) template: Option<String>,
    pub root: std::path::PathBuf,
    pub level: String,
    pub expected: EditRevision,
    pub plan: Value,
    pub original_plan: Value,
    pub selected: Option<String>,
    pub row_page: usize,
    pub field_page: usize,
    pub edit: Option<(String, String)>,
    pub choices: Option<Choices>,
    pub locations: bool,
    pub runtime: Option<Vec<String>>,
    pub runtime_page: usize,
    pub drag: Option<(Command, [f32; 2])>,
}
impl Draft {
    pub(in crate::editor) fn field_info(
        &self,
        index: usize,
    ) -> Option<crate::editor::ui::FieldInfo> {
        let field = self.fields().into_iter().nth(index)?;
        let role = match field.path.rsplit('/').next() {
            Some(
                "behavior" | "task" | "categories" | "kind" | "match" | "target" | "objects"
                | "object_types" | "value",
            ) => "choice",
            Some("speed" | "yaw_degrees") => "number",
            _ if field.value.is_boolean() => "toggle",
            _ if field.value.is_number() => "number",
            _ => "text",
        };
        let value = self
            .edit
            .as_ref()
            .filter(|(key, _)| *key == field.path)
            .map_or_else(|| field.display(), |(_, text)| text.clone());
        Some(crate::editor::ui::FieldInfo::new(field.label, role, value))
    }

    pub(super) fn current(&self, doc: &Document, id: ObjectId) -> bool {
        self.id == id
            && self.root == doc.root()
            && self.level == doc.level_id()
            && self.expected == doc.revision()
            && doc.handle(id) == Some(self.owner)
    }

    pub(super) fn dirty(&self) -> bool {
        self.plan != self.original_plan || self.edit.is_some()
    }

    pub(crate) fn new(doc: &Document, id: ObjectId) -> Result<Self, String> {
        let plan = doc.behavior_value(id)?;
        let template = if let ObjectId::SpawnPoint(index) = id {
            Some(
                doc.level()
                    .spawn_points
                    .get(index)
                    .ok_or("Select an existing spawn point.")?
                    .template
                    .clone(),
            )
        } else {
            None
        };
        Ok(Self {
            id,
            owner: doc
                .handle(id)
                .ok_or("Select an existing NPC or spawn point.")?,
            template,
            root: doc.root().to_path_buf(),
            level: doc.level_id().into(),
            expected: doc.revision(),
            original_plan: plan.clone(),
            plan,
            selected: None,
            row_page: 0,
            field_page: 0,
            edit: None,
            choices: None,
            locations: false,
            drag: None,
            runtime: None,
            runtime_page: 0,
        })
    }
    pub(crate) fn toggle_alerts(&mut self) -> Result<(), String> {
        let enabled = self
            .plan
            .get("receive_alerts")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.assign("/receive_alerts", Some(json!(!enabled)))
    }
    pub(super) fn page_rows(&mut self, forward: bool) {
        self.row_page = if forward {
            self.row_page
                .saturating_add(1)
                .min(self.rows().len().saturating_sub(1) / 8)
        } else {
            self.row_page.saturating_sub(1)
        };
    }
    pub(crate) fn page_fields(&mut self, doc: &Document, forward: bool) {
        let count = if self.locations {
            doc.level().rooms.len()
        } else {
            self.choices
                .as_ref()
                .map_or_else(|| self.fields().len(), |choices| choices.values.len())
        };
        self.field_page = if forward {
            self.field_page
                .saturating_add(1)
                .min(count.saturating_sub(1) / 6)
        } else {
            self.field_page.saturating_sub(1)
        };
    }
    pub(crate) fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        for (index, request) in self
            .plan
            .get("tasks")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let path = format!("/tasks/{index}");
            append_rows(&mut rows, &path, request, 0);
        }
        for (index, sense) in self
            .plan
            .get("senses")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let label = format!(
                "IF {} -> {}",
                sense
                    .pointer("/filter/sense")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                sense
                    .pointer("/response/response")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
            );
            let path = format!("/senses/{index}");
            rows.push(Row {
                path: path.clone(),
                label,
                depth: 0,
            });
            if let Some(request) = sense.pointer("/response/request") {
                append_rows(&mut rows, &format!("{path}/response/request"), request, 1);
            }
        }
        rows
    }
    pub(crate) fn select(&mut self, index: usize) -> Result<(), String> {
        let rows = self.rows();
        self.selected = Some(
            rows.get(index)
                .ok_or("Block no longer exists")?
                .path
                .clone(),
        );
        self.field_page = 0;
        self.choices = None;
        Ok(())
    }
    pub(crate) fn add(&mut self, kind: Block, target: Option<usize>) -> Result<(), String> {
        if let Some(index) = target {
            self.select(index)?;
        }
        let path = if matches!(kind, Block::Hear | Block::See) {
            "/senses".to_string()
        } else {
            self.selected
                .as_deref()
                .and_then(|selected| self.plan.pointer(selected).map(|v| (selected, v)))
                .and_then(|(selected, value)| {
                    if value.get("task").and_then(Value::as_str) == Some("routine") {
                        Some(format!("{selected}/steps"))
                    } else if value.pointer("/definition/task").and_then(Value::as_str)
                        == Some("routine")
                    {
                        Some(format!("{selected}/definition/steps"))
                    } else if selected.contains("/steps/") {
                        selected
                            .rsplit_once('/')
                            .map(|(parent, _)| parent.to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "/tasks".into())
        };
        if path == "/tasks"
            && self
                .selected
                .as_deref()
                .is_some_and(|selected| selected.ends_with("/response/request"))
        {
            return Err("Use Response task to change this reaction. Select Routine to add steps, or Agent profile for startup tasks.".into());
        }
        if matches!(path.as_str(), "/tasks" | "/senses") && self.plan.pointer(&path).is_none() {
            self.assign(&path, Some(json!([])))?;
        }
        if path.matches("/steps").count() > 3 {
            return Err("A routine allows up to three nested steps.".into());
        }
        let entries = self
            .plan
            .pointer_mut(&path)
            .and_then(Value::as_array_mut)
            .ok_or("Select a routine or startup task")?;
        let bound = if path == "/tasks" || path == "/senses" {
            16
        } else {
            32
        };
        if entries.len() >= bound {
            return Err(format!("This container allows at most {bound} blocks"));
        }
        let value = if path == "/tasks" {
            let key = (1..=entries.len().saturating_add(1))
                .map(|i| format!("editor_task_{i}"))
                .find(|key| {
                    !entries
                        .iter()
                        .any(|v| v.get("key").and_then(Value::as_str) == Some(key))
                })
                .ok_or("No unique task key")?;
            json!({"key":key,"priority":20_u8,"definition":kind.value()})
        } else {
            kind.value()
        };
        let index = entries.len();
        entries.push(value);
        self.selected = Some(format!("{path}/{index}"));
        self.show_selection();
        Ok(())
    }
    pub(crate) fn remove(&mut self) -> Result<(), String> {
        let selected = self.selected.as_deref().ok_or("Select a block")?;
        let (parent, slot) = selected.rsplit_once('/').ok_or("Invalid block")?;
        let index = slot
            .parse::<usize>()
            .map_err(|_error| "Remove the whole perception rule")?;
        let entries = self
            .plan
            .pointer_mut(parent)
            .and_then(Value::as_array_mut)
            .ok_or("Remove the whole perception rule")?;
        if index >= entries.len() {
            return Err("Block no longer exists".into());
        }
        drop(entries.remove(index));
        self.selected = None;
        self.show_selection();
        Ok(())
    }
    pub(crate) fn reorder(&mut self, from: usize, to: Option<usize>) -> Result<(), String> {
        let rows = self.rows();
        let Some(target) = to.and_then(|index| rows.get(index)) else {
            return Ok(());
        };
        let source = rows.get(from).ok_or("Block no longer exists")?;
        let (parent, slot) = source.path.rsplit_once('/').ok_or("Invalid source")?;
        let (destination, ordinal) = target.path.rsplit_once('/').ok_or("Invalid target")?;
        if parent != destination {
            return Err("Reorder within the same routine or rule list; use the palette to add inside a different routine.".into());
        }
        let a = slot
            .parse::<usize>()
            .map_err(|_error| "Reorder the containing rule")?;
        let b = ordinal
            .parse::<usize>()
            .map_err(|_error| "Reorder the containing rule")?;
        let entries = self
            .plan
            .pointer_mut(parent)
            .and_then(Value::as_array_mut)
            .ok_or("Invalid block list")?;
        if a >= entries.len() || b >= entries.len() {
            return Err("Block no longer exists".into());
        }
        let value = entries.remove(a);
        entries.insert(b, value);
        self.selected = Some(format!("{parent}/{b}"));
        Ok(())
    }
    pub(super) fn show_selection(&mut self) {
        let rows = self.rows();
        self.row_page = rows
            .iter()
            .position(|row| self.selected.as_deref() == Some(&row.path))
            .map_or_else(
                || self.row_page.min(rows.len().saturating_sub(1) / 8),
                |index| index / 8,
            );
        self.field_page = 0;
        self.locations = false;
        self.choices = None;
    }
    pub(super) fn move_selected(&mut self, forward: bool) -> Result<(), String> {
        let rows = self.rows();
        let row = rows
            .iter()
            .position(|row| self.selected.as_deref() == Some(&row.path))
            .ok_or("Select a block first.")?;
        let source = rows.get(row).ok_or("Select a block first.")?;
        let (parent, slot) = source
            .path
            .rsplit_once('/')
            .ok_or("Choose a task or a rule.")?;
        let index = slot
            .parse::<usize>()
            .map_err(|_error| "Move the containing rule.")?;
        let next = if forward {
            index.saturating_add(1)
        } else {
            index.saturating_sub(1)
        };
        let path = format!("{parent}/{next}");
        let to = rows.iter().position(|r| r.path == path);
        self.reorder(row, to)?;
        self.show_selection();
        Ok(())
    }
    pub(crate) fn finish_field(&mut self) -> Result<(), String> {
        let Some((path, text)) = &self.edit else {
            return Ok(());
        };
        let field = self
            .fields()
            .into_iter()
            .find(|f| f.path == *path)
            .ok_or("Parameter no longer exists.")?;
        if *text == field.display() {
            // The form can display an inherited number or a rounded projection.
            // Navigation through a field must not author either representation.
            self.edit = None;
            return Ok(());
        }
        let key = path.rsplit('/').next().unwrap_or_default();
        let value = if text.is_empty() && field.optional {
            None
        } else if field.value.is_number() || matches!(key, "speed" | "yaw_degrees") {
            let number = text
                .parse::<serde_json::Number>()
                .map_err(|_error| format!("{} needs a finite number.", field.label))?;
            if !text.parse::<f32>().is_ok_and(f32::is_finite) {
                return Err("Enter a finite value in the indicated units.".into());
            }
            Some(Value::Number(number))
        } else if path == "/reacts_to" {
            Some(parameters::parse_roles(text))
        } else {
            Some(json!(text))
        };
        self.assign(&field.path, value)?;
        self.edit = None;
        Ok(())
    }
    pub(crate) fn open_field(&mut self, doc: &Document, index: usize) -> Result<(), String> {
        let fields = self.fields();
        let field = fields.get(index).ok_or("Field no longer exists")?;
        if let Some(value) = field.value.as_bool() {
            return self.assign(&field.path, Some(json!(!value)));
        }
        if field.value == "Remove point"
            && self.plan.pointer(&field.path).is_some_and(Value::is_array)
        {
            self.assign(&field.path, None)?;
            self.field_page = self
                .field_page
                .min(self.fields().len().saturating_sub(1) / 6);
            return Ok(());
        }
        let key = field.path.rsplit('/').next().unwrap_or_default();
        let mut choices = match key {
            "behavior" => parameters::names(),
            "task" => Block::TASKS
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            "categories" => [
                "movement", "door", "interact", "spawn", "impact", "sound", "alert",
            ]
            .map(str::to_owned)
            .to_vec(),
            "kind" => ["interact", "door", "chair", "switch", "shelf"]
                .map(str::to_owned)
                .to_vec(),
            "match" => ["id", "object_type"].map(str::to_owned).to_vec(),
            "target" | "objects" | "object_types" | "value" => {
                let source = NpcTarget::for_field(&self.plan, &field.path)
                    .ok_or("Choose the target type first.")?;
                let mut ids = source.choices(doc.level());
                if let ObjectId::Prop(actor_index) = self.id
                    && let Some(actor) = doc.level().prop_instance_ids().get(actor_index)
                    && !matches!(source, NpcTarget::ObjectType | NpcTarget::ItemType)
                {
                    let _removed = ids.remove(actor);
                }
                if let Some(items) = field.value.as_array() {
                    ids.extend(items.iter().filter_map(Value::as_str).map(str::to_owned));
                } else if ids.is_empty() {
                    return Err("No compatible targets. Check the interaction kind or place a matching object.".into());
                }
                ids.into_iter().collect()
            }
            _ => Vec::new(),
        };
        if field.value.is_array() && key != "reacts_to" {
            choices.insert(
                0,
                if key == "categories" {
                    "Any category"
                } else {
                    "Clear selection"
                }
                .into(),
            );
        }
        if choices.is_empty() {
            self.edit = Some((field.path.clone(), field.display()));
        } else {
            self.field_page = 0;
            self.choices = Some(Choices {
                path: field.path.clone(),
                values: choices,
                multiple: field.value.is_array(),
            });
        }
        Ok(())
    }
    pub(crate) fn choose(&mut self, index: usize) -> Result<(), String> {
        let choice = self.choices.as_ref().ok_or("Open a choice field")?;
        let selected = choice
            .values
            .get(index)
            .ok_or("Choice no longer exists")?
            .clone();
        let path = choice.path.clone();
        if let Some(definition) = path.strip_suffix("/task") {
            if self.plan.pointer(&path).and_then(Value::as_str) != Some(selected.as_str()) {
                let (_, block) = Block::TASKS
                    .into_iter()
                    .find(|(name, _)| *name == selected)
                    .ok_or("Choose a supported response task")?;
                self.assign(definition, Some(block.value()))?;
            }
            self.show_selection();
        } else if choice.multiple {
            if self.plan.pointer(&path).is_none() {
                self.assign(&path, Some(json!([])))?;
            }
            let values = self
                .plan
                .pointer_mut(&path)
                .and_then(Value::as_array_mut)
                .ok_or("Invalid selection list")?;
            if index == 0 {
                values.clear();
            } else if let Some(selected_index) =
                values.iter().position(|v| v.as_str() == Some(&selected))
            {
                drop(values.remove(selected_index));
            } else {
                values.push(json!(selected));
            }
        } else {
            self.assign(&path, Some(json!(selected)))?;
            let field_path = path;
            self.choices = None;
            self.field_page = self
                .fields()
                .iter()
                .position(|field| field.path == field_path)
                .unwrap_or(0)
                / 6;
        }
        Ok(())
    }
    pub(crate) fn response(&mut self, kind: u8) -> Result<(), String> {
        let selected = self.selected.as_deref().ok_or("Select a perception rule")?;
        let rule = self
            .plan
            .pointer_mut(selected)
            .and_then(Value::as_object_mut)
            .ok_or("Select a perception rule")?;
        if !rule.contains_key("filter") {
            return Err("Select the IF hearing/sight block first".into());
        }
        let response = match kind {
            0 => json!({"response":"investigate","seconds":8.0_f32,"radius":3.0_f32}),
            1 => {
                json!({"response":"task","request":{"key":"perception_response","priority":60_u8,"definition":Block::Routine.value()}})
            }
            2 => json!({"response":"alert","radius":20.0_f32,"hops":1_u8}),
            _ => return Err("Unknown response".into()),
        };
        if rule
            .get("response")
            .and_then(|current| current.get("response"))
            != response.get("response")
        {
            drop(rule.insert("response".into(), response));
        }
        if kind == 1 {
            self.selected = Some(format!("{selected}/response/request"));
        }
        self.show_selection();
        Ok(())
    }
    pub(crate) fn location(&mut self, doc: &Document, index: usize) -> Result<(), String> {
        let room = doc
            .level()
            .rooms
            .get(index)
            .ok_or("Room no longer exists")?;
        let point = json!([
            f32::mul_add(room.width, 0.5_f32, room.x),
            room.floor_y,
            f32::mul_add(room.depth, 0.5_f32, room.z)
        ]);
        let Some(selected) = self.selected.as_deref() else {
            if self.plan.get("hide_anchors").is_none() {
                self.assign("/hide_anchors", Some(json!([])))?;
            }
            let anchors = self
                .plan
                .get_mut("hide_anchors")
                .and_then(Value::as_array_mut)
                .ok_or("Invalid shelter list")?;
            if anchors.len() >= 16 {
                return Err("An agent can have up to 16 shelters.".into());
            }
            anchors.push(point);
            self.field_page = self.fields().len().saturating_sub(4) / 6;
            return Ok(());
        };
        let value = self
            .plan
            .pointer_mut(selected)
            .ok_or("Block no longer exists")?;
        let task = if value.get("definition").is_some() {
            value.get_mut("definition").ok_or("Missing definition")?
        } else {
            value
        };
        match task.get("task").and_then(Value::as_str) {
            Some("move"|"investigate")=>{*task.get_mut("point").ok_or("Missing point")?=point;},
            Some("patrol")=>{let points=task.get_mut("points").and_then(Value::as_array_mut).ok_or("Missing patrol")?;if points.len()>=32{return Err("Patrol has 32 points".into());}points.push(point);},
            _=>return Err("Location is available for Move, Investigate and Patrol. Contact/approach points use precise fields.".into()),
        }
        Ok(())
    }
}
fn append_rows(rows: &mut Vec<Row>, path: &str, value: &Value, depth: usize) {
    if depth > 4 {
        return;
    }
    let definition = value.get("definition").unwrap_or(value);
    let kind = definition
        .get("task")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let label = value
        .get("key")
        .and_then(Value::as_str)
        .map_or_else(|| kind.to_string(), |key| format!("{key}: {kind}"));
    rows.push(Row {
        path: path.into(),
        label,
        depth,
    });
    let base = if value.get("definition").is_some() {
        format!("{path}/definition")
    } else {
        path.into()
    };
    for (index, step) in definition
        .get("steps")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        append_rows(
            rows,
            &format!("{base}/steps/{index}"),
            step,
            depth.saturating_add(1),
        );
    }
}
impl Field {
    pub(super) fn display(&self) -> String {
        match &self.value {
            Value::Null => String::new(),
            Value::String(v) => v.clone(),
            Value::Array(values) if self.path == "/reacts_to" => parameters::render_roles(values),
            Value::Array(values) => values
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" | "),
            value @ (Value::Bool(_) | Value::Number(_) | Value::Object(_)) => value.to_string(),
        }
    }
}
