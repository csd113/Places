//! A field-specific selection stays in the form until Apply. Catalog filters
//! share the immutable search index without replacing the workspace's filter.
use super::{Action, App, Field, Hit, Kind, Page, Paint, Target, Value, button, text};
use crate::editor::{
    browser::ChoiceKind,
    document::{ObjectId, components::Capability as C},
    ui::{ACCENT, ERROR, MUTED},
};
use sdl3::{event::Event, keyboard::Keycode};

mod targets;

const ROWS: usize = 5;

struct Item {
    id: String,
    label: String,
    terms: String,
}

impl Item {
    fn reset(label: &str) -> Self {
        Self {
            id: String::new(),
            label: label.into(),
            terms: format!("reset inherit {}", label.to_lowercase()),
        }
    }
    fn named(id: &str) -> Self {
        Self {
            id: id.into(),
            label: id.into(),
            terms: id.to_lowercase(),
        }
    }
}

fn materials(app: &App) -> Vec<Item> {
    let mut surfaces = vec![Item {
        id: String::new(),
        label: "Use the built-in material".into(),
        terms: "inherit reset default".into(),
    }];
    surfaces.extend(
        app.browser
            .searchable(ChoiceKind::Materials)
            .map(|(id, terms)| {
                let name = app
                    .catalog
                    .get(id)
                    .map_or(id, |entry| entry.display_name.as_str());
                Item {
                    id: id.into(),
                    label: format!("{name} / {id}"),
                    terms: terms.to_owned(),
                }
            }),
    );
    surfaces
}

fn model(app: &App) -> Option<std::sync::Arc<crate::engine::props::LoadedPropAsset>> {
    let name = app
        .document
        .as_ref()?
        .capability_object(app.selected?)?
        .get("model")?
        .as_str()?;
    let path = app.catalog.placeable(name)?.model.as_deref()?;
    app.viewport.resident_model(path)
}

fn carry_item(prop: &crate::engine::level::PropDef) -> bool {
    prop.is_physics_movable()
        && prop
            .physics
            .as_ref()
            .is_some_and(crate::engine::physics::PhysicsDef::allows_npc_carry)
}

pub(in crate::editor) fn state_blocked(app: &App) -> Option<&'static str> {
    let doc = app.document.as_ref()?;
    let id = app.selected?;
    if let ObjectId::Prop(index) = id
        && doc.level().props.get(index)?.is_physics_movable()
    {
        return Some("Movable physics items support audio only.");
    }
    doc.capability_object(id)
        .is_none()
        .then_some("Assign a spawn template first.")
}

pub(in crate::editor) fn blocked(app: &App, kind: C, removing: bool) -> Option<&'static str> {
    let (Some(doc), Some(id)) = (&app.document, app.selected) else {
        return Some("Select a component owner.");
    };
    if !app.editable(id) {
        return Some("Show and unlock the selection in Layers.");
    }
    let blocked = kind.blocked(doc, id, removing);
    if removing || blocked.is_some() {
        return blocked;
    }
    if kind == C::Audio && app.sound_cues.is_empty() {
        return Some("Install a sound cue before adding audio.");
    }
    if kind == C::Carry && !doc.level().props.iter().any(carry_item) {
        return Some("Place a movable item that NPCs may carry first.");
    }
    if matches!(kind, C::Animation | C::Carry | C::Balloon) {
        let Some(asset) = model(app) else {
            return Some("Show the model and let the preview finish loading.");
        };
        if kind == C::Balloon {
            let has = |name: &str| asset.model.nodes.iter().any(|node| node.name == name);
            if !has("balloon_body")
                || !crate::engine::entities::balloon::STRING_NODE_NAMES
                    .iter()
                    .all(|name| has(name))
            {
                return Some("Select a balloon model with body and string nodes.");
            }
        } else if !asset
            .model
            .animations
            .iter()
            .any(|clip| !clip.name.trim().is_empty())
        {
            return Some("Choose a model with named animation clips.");
        } else if kind == C::Carry
            && !asset
                .model
                .nodes
                .iter()
                .any(|node| !node.name.trim().is_empty())
        {
            return Some("Choose a model with a named hand socket.");
        }
    }
    None
}

fn component_items(app: &App, field: Field) -> Option<Vec<Item>> {
    let doc = app.document.as_ref()?;
    let mut entries = Vec::new();
    match (field.target, field.key) {
        (Target::Component("carry"), "item") => entries.extend(
            doc.level()
                .props
                .iter()
                .zip(doc.level().prop_instance_ids())
                .filter(|(prop, _)| carry_item(prop))
                .map(|(_, id)| Item::named(&id)),
        ),
        (Target::Component("material"), "current") => {
            entries.push(Item::reset("Auto - first variant"));
            let material = C::Material.record(doc.capability_object(app.selected?)?)?;
            entries.extend(
                material
                    .get("variants")?
                    .as_array()?
                    .iter()
                    .filter_map(|entry| Some(Item::named(entry.get("name")?.as_str()?))),
            );
        }
        (Target::Component("carry" | "glow"), "socket") => {
            if field.target == Target::Component("glow") {
                entries.push(Item::reset("Use the local offset"));
            }
            if let Some(asset) = model(app) {
                entries.extend(
                    asset
                        .model
                        .nodes
                        .iter()
                        .filter(|node| !node.name.trim().is_empty())
                        .map(|node| Item::named(&node.name)),
                );
            }
        }
        (
            Target::Component("carry" | "ai" | "animation"),
            "clip" | "idle_clip" | "move_clip" | "walk_clip",
        ) => {
            if field.target == Target::Component("ai") {
                entries.push(Item::reset("Use default animation"));
            }
            if let Some(asset) = model(app) {
                entries.extend(
                    asset
                        .model
                        .animations
                        .iter()
                        .filter(|clip| !clip.name.trim().is_empty())
                        .map(|clip| Item::named(&clip.name)),
                );
            }
        }
        _ => return None,
    }
    let mut seen = std::collections::HashSet::new();
    entries.retain(|item| seen.insert(item.id.clone()));
    Some(entries)
}

pub(in crate::editor) struct Picker {
    pub field: Field,
    pub creating: Option<(C, Vec<String>)>,
    entries: Vec<Item>,
    selected: Vec<String>,
    pub query: String,
    visible: Vec<usize>,
    page: usize,
    pub error: Option<String>,
}

impl Picker {
    pub(in crate::editor) fn creation(app: &App, kind: C, prior: &[String]) -> Option<Self> {
        let (key, label) = match (kind, prior.len()) {
            (C::Animation, 0) => ("clip", "Choose animation clip"),
            (C::Audio, 0) => ("sound", "Choose attached sound"),
            (C::Carry, 0) => ("item", "Carry 1/4 - Requested pickup item"),
            (C::Carry, 1) => ("socket", "Carry 2/4 - Hand socket"),
            (C::Carry, 2) => ("idle_clip", "Carry 3/4 - Idle clip"),
            (C::Carry, 3) => ("walk_clip", "Carry 4/4 - Walk clip"),
            _ => return None,
        };
        let field = Field::new(
            Target::Component(kind.key()),
            key,
            label,
            Kind::Text,
            "null",
        );
        let mut picker = Self::new(app, field, &Value::Null)?;
        picker.creating = Some((kind, prior.to_vec()));
        Some(picker)
    }

    pub(in crate::editor) fn new(app: &App, field: Field, current: &Value) -> Option<Self> {
        let mut selected = Vec::new();
        let entries = match field.kind {
            Kind::Choice(choices) => choices.iter().map(|choice| Item::named(choice)).collect(),
            Kind::InstanceIds => {
                let level = app.document.as_ref()?.level();
                selected = current
                    .as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect();
                targets::choices(level, app.selected, &selected)
            }
            Kind::Text if field.target == Target::Defaults => materials(app),
            Kind::Text if field.target == Target::Component("audio") && field.key == "sound" => {
                app.sound_cues.iter().map(|id| Item::named(id)).collect()
            }
            Kind::Text => component_items(app, field)?,
            Kind::State => {
                let mode = if current.is_string() {
                    "Text"
                } else if current.is_f64() {
                    "Decimal"
                } else if current.is_number() {
                    "Integer"
                } else if current.as_bool() == Some(true) {
                    "True"
                } else {
                    "False"
                };
                selected.push(mode.into());
                ["True", "False", "Integer", "Decimal", "Text"]
                    .iter()
                    .map(|id| Item::named(id))
                    .collect()
            }
            Kind::Vector | Kind::WholeNumber | Kind::Number | Kind::Bool => {
                return None;
            }
        };
        if let Some(value) = current.as_str()
            && field.kind != Kind::State
            && entries.iter().any(|entry| entry.id == value)
        {
            selected.push(value.to_owned());
        }
        let page = entries
            .iter()
            .position(|item| selected.contains(&item.id))
            .unwrap_or_default()
            / ROWS;
        let visible = (0..entries.len()).collect();
        Some(Self {
            field,
            creating: None,
            entries,
            selected,
            query: String::new(),
            visible,
            page,
            error: None,
        })
    }

    pub(in crate::editor) fn target(&self, index: usize) -> Option<&str> {
        self.entries.get(index).map(|item| item.id.as_str())
    }

    pub(in crate::editor) fn choose(&mut self, index: usize) -> Result<(), String> {
        let row = self.entries.get(index).ok_or("Choose a visible option.")?;
        if !self.visible.contains(&index) {
            return Err("This option is hidden by the current filter.".into());
        }
        if self.field.kind != Kind::InstanceIds {
            self.selected.clear();
        }
        if let Some(existing) = self.selected.iter().position(|id| id == &row.id) {
            let _old = self.selected.remove(existing);
        } else {
            let limit = crate::engine::entities::npc_pistol::MAX_TARGETS;
            if self.field.kind == Kind::InstanceIds && self.selected.len() >= limit {
                return Err(format!("Choose up to {limit} target NPCs."));
            }
            self.selected.push(row.id.clone());
        }
        self.error = None;
        Ok(())
    }

    pub(in crate::editor) fn value(&self) -> Result<String, String> {
        if self.field.kind == Kind::InstanceIds {
            serde_json::to_string(&self.selected).map_err(|error| error.to_string())
        } else {
            self.selected
                .first()
                .cloned()
                .ok_or_else(|| "Select an option first.".into())
        }
    }

    pub(in crate::editor) fn change_page(&mut self, forward: bool) {
        self.page = if forward {
            self.page
                .saturating_add(1)
                .min(self.visible.len().saturating_sub(1) / ROWS)
        } else {
            self.page.saturating_sub(1)
        };
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        clippy::rest_pattern_accessible_field,
        reason = "Only filter text and navigation keys belong to the chooser."
    )]
    pub(in crate::editor) fn edit(&mut self, event: &Event) -> bool {
        match event {
            Event::TextInput { text, .. }
                if self.query.len().saturating_add(text.len()) <= 100
                    && !text.chars().any(char::is_control) =>
            {
                self.query.push_str(text);
            }
            Event::KeyDown {
                keycode: Some(Keycode::Backspace),
                ..
            } => {
                let _last = self.query.pop();
            }
            Event::KeyDown {
                keycode: Some(Keycode::A),
                keymod,
                ..
            } if crate::editor::input::command(*keymod) => self.query.clear(),
            Event::KeyDown {
                keycode: Some(Keycode::Return),
                repeat: false,
                ..
            } => {
                if let Some(&index) = self.visible.get(self.page.saturating_mul(ROWS)) {
                    self.error = self.choose(index).err();
                }
                return true;
            }
            _ => return false,
        }
        let terms = self.query.to_lowercase();
        self.visible.clear();
        self.visible
            .extend(self.entries.iter().enumerate().filter_map(|(index, item)| {
                terms
                    .split_whitespace()
                    .all(|word| item.terms.contains(word))
                    .then_some(index)
            }));
        self.page = 0;
        true
    }

    pub(super) fn draw(&self, v: &mut Paint<'_>, hits: &mut Vec<Hit>, parent: Page) {
        text(v, self.field.label, 140.0, 73.0, ACCENT, 59);
        button(
            v,
            hits,
            [140.0, 83.0, 240.0, 11.0],
            &format!("Filter: {}|", self.query),
            Action::ComponentField(self.field),
            true,
        );
        let first = self.page.saturating_mul(ROWS);
        for (offset, &index) in self.visible.iter().skip(first).take(ROWS).enumerate() {
            if let Some(item) = self.entries.get(index) {
                let marker = if self.selected.contains(&item.id) {
                    "[x]"
                } else {
                    "[ ]"
                };
                let y = f32::from(u16::try_from(offset).unwrap_or_default()).mul_add(13.0, 97.0);
                button(
                    v,
                    hits,
                    [140.0, y, 240.0, 11.0],
                    &format!("{marker} {}", item.label),
                    Action::ComponentChoose(index),
                    true,
                );
            }
        }
        if self.visible.is_empty() {
            text(v, "No matching options", 140.0, 100.0, MUTED, 59);
        }
        if let Some(message) = &self.error {
            text(v, message, 140.0, 162.0, ERROR, 59);
        } else {
            text(
                v,
                "Choose an option, then Apply. Esc keeps the old value.",
                140.0,
                162.0,
                MUTED,
                59,
            );
        }
        let pages = self.visible.len().div_ceil(ROWS).max(1);
        button(
            v,
            hits,
            [140.0, 174.0, 50.0, 11.0],
            "< Previous",
            Action::ComponentChoicePage(false),
            self.page > 0,
        );
        text(
            v,
            &format!("{}/{pages}", self.page.saturating_add(1)),
            195.0,
            176.0,
            MUTED,
            11,
        );
        button(
            v,
            hits,
            [242.0, 174.0, 50.0, 11.0],
            "Next >",
            Action::ComponentChoicePage(true),
            self.page.saturating_add(1) < pages,
        );
        button(
            v,
            hits,
            [140.0, 194.0, 68.0, 12.0],
            "< Back",
            Action::Components(parent),
            true,
        );
        button(
            v,
            hits,
            [310.0, 194.0, 70.0, 12.0],
            if self
                .creating
                .as_ref()
                .is_some_and(|(kind, prior)| *kind == C::Carry && prior.len() < 3)
            {
                "Continue >"
            } else {
                "Apply"
            },
            Action::ComponentApply,
            !self.selected.is_empty() || self.field.kind == Kind::InstanceIds,
        );
    }
}
