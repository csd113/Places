//! Initialize form fields and construct a checked candidate from the captured target.

use super::{
    App, Cow, Detail, Field, Popup, Tool, Value, celestial_field, circulation, creatures, decks,
    elevators, fields, frosting, generators, route_fields, routes, wall_fields, walls,
    water_fields, wiring,
};
use crate::editor::{
    document::{self, ObjectId},
    tools::{railings, stairs},
};

fn form_index(
    app: &App,
    tool: Tool,
    requested: Option<usize>,
    collection: Option<&Value>,
) -> Result<usize, String> {
    Ok(if creatures::native(tool) {
        let Some(ObjectId::Prop(index)) = app.selected else {
            return Err("Select a native creature catalog prop first".into());
        };
        index
    } else if tool == Tool::Detail(Detail::Door) {
        let Some(ObjectId::Door(index)) = app.selected else {
            return Err("Select a placed door to edit its leaf and frame".into());
        };
        index
    } else if matches!(tool, Tool::Ceiling | Tool::LocalFloor) {
        let Some(ObjectId::Room(room_index)) = app.selected else {
            return Err("Select the owning room first".into());
        };
        room_index
    } else {
        requested
            .filter(|_| tool != Tool::EmptyWindow)
            .unwrap_or_else(|| collection.and_then(Value::as_array).map_or(0, Vec::len))
    })
}

pub(in crate::editor) struct Draft {
    pub(super) owner: Option<usize>,
    pub(super) wall: Option<ObjectId>,
    pub tool: Tool,
    pub(super) native_cursor: usize,
    pub(super) native_group: &'static str,
    pub(super) index: usize,
    pub(super) fields: Vec<(Field, String)>,
    pub(super) initial: std::collections::BTreeMap<Cow<'static, str>, String>,
    pub(super) active: Option<usize>,
    pub(super) issue: Option<(String, Option<usize>)>,
    pub(super) page: usize,
    pub(super) preview: bool,
    pub(super) prepared: Option<Box<document::PreparedEdit>>,
    pub(super) circulation: Option<circulation::Review>,
    pub(super) frost_view: Option<Box<crate::engine::level::LevelDef>>,
    pub(super) frosting: Option<crate::engine::level::GlassFrosting>,
    pub(super) frost_drag: Option<frosting::Drag>,
    pub(super) slice_z: bool,
    pub(in crate::editor) environment_before: bool,
    pub(super) expected: document::EditRevision,
    pub(super) target: Option<document::ObjectHandle>,
    pub(super) original: Option<Value>,
}
impl Draft {
    pub(super) fn new(app: &App, tool: Tool, requested: Option<usize>) -> Result<Self, String> {
        let doc = app.document.as_ref().ok_or("Open a project first")?;
        let owner = generators::owner(app, tool)?;
        let (index, mut original) = Self::original(app, tool, owner, requested)?;
        let wall = matches!(tool, Tool::WallSegment | Tool::WallTrim)
            .then(|| walls::id(doc.level(), index));
        generators::initialize(app, tool, owner, &mut original)?;
        creatures::initialize(app, tool, &mut original)?;
        if tool == Tool::Route && original.is_none() {
            original = Some(routes::start(app, doc.level())?);
        }
        if matches!(tool, Tool::Column | Tool::Pillar | Tool::ArcWall) && original.is_none() {
            let [x, _, z] = app.viewport.target();
            original = Some(serde_json::json!({"x":x,"z":z}));
        }
        if tool == Tool::WallTrim && original.is_none() {
            return Err("Select a wall before opening Automatic trim".into());
        }
        if tool == Tool::Elevator && original.is_none() {
            original = Some(elevators::new_record(app));
        }
        let source = doc
            .level()
            .global_illuminators
            .get(index)
            .filter(|_| tool == Tool::Sun);
        let mut fields = Vec::new();
        for field in form_fields(tool, original.as_ref()) {
            let derived = source.and_then(|light| celestial_field(light, &field.path));
            let source_value = if tool == Tool::LocalFloor && field.path.as_ref() == "/offset_y" {
                None
            } else {
                original
                    .as_ref()
                    .and_then(|record| record.pointer(&field.path))
                    .filter(|v| !v.is_null())
            };
            let content = derived
                .as_ref()
                .or(source_value)
                .map_or_else(|| field.default.into(), fields::display);
            let field_content =
                if tool == Tool::WallTrim && field.path.as_ref() == "/wall_selection" {
                    index.saturating_add(1).to_string()
                } else {
                    content
                };
            fields.push((field, field_content));
        }
        if tool == Tool::Connection {
            wiring::add_latches(&mut fields, doc.level(), original.as_ref());
        }
        Ok(Self {
            owner,
            wall,
            tool,
            native_cursor: 0,
            native_group: "patrol",
            index,
            initial: fields
                .iter()
                .map(|(field, value)| (field.path.clone(), value.clone()))
                .collect(),
            fields,
            active: None,
            issue: None,
            page: 0,
            preview: false,
            prepared: None,
            circulation: None,
            frost_view: None,
            frosting: frosting::initial(doc, tool, owner, index),
            frost_drag: None,
            slice_z: false,
            environment_before: match &app.popup {
                Some(Popup::AuthoringForm(existing)) => existing.environment_before,
                _ => app.viewport.environment_preview(),
            },
            expected: doc.revision(),
            target: Self::live_handle(doc, tool, owner, index, original.as_ref()),
            original,
        })
    }
    fn original(
        app: &App,
        tool: Tool,
        owner: Option<usize>,
        requested: Option<usize>,
    ) -> Result<(usize, Option<Value>), String> {
        let doc = app.document.as_ref().ok_or("Open a project first")?;
        if matches!(tool, Tool::WallSegment | Tool::WallTrim) {
            return walls::source(app, doc, tool, requested);
        }
        let links = (tool == Tool::Connection).then(|| wiring::records(doc));
        let collection = links
            .as_ref()
            .or_else(|| generators::collection(doc.raw(), tool, owner));
        let index = form_index(app, tool, requested, collection)?;
        let original = if tool.singleton() {
            collection.filter(|value| !value.is_null())
        } else {
            collection.and_then(|values| values.get(index))
        }
        .filter(|_| tool != Tool::Shaft)
        .cloned();
        if original
            .as_ref()
            .is_some_and(|record| !generators::admits(tool, record))
        {
            return Err("This record is controlled by a different construction tool".into());
        }
        Ok((index, original))
    }

    pub(super) const fn scene_target(&self) -> Option<ObjectId> {
        let index = self.index;
        match self.tool {
            Tool::Room => Some(ObjectId::Room(index)),
            Tool::Wall => Some(ObjectId::Wall(index)),
            Tool::WallSegment => self.wall,
            Tool::Column => Some(ObjectId::Column(index)),
            Tool::Pillar => Some(ObjectId::Pillar(index)),
            Tool::ArcWall => Some(ObjectId::ArcWall(index)),
            Tool::Light => Some(ObjectId::Light(index)),
            Tool::Ramp => Some(ObjectId::Ramp(index)),
            Tool::GlobalRegion => Some(ObjectId::FloorRegion(index)),
            Tool::Detail(Detail::Decal) => Some(ObjectId::Decal(index)),
            Tool::Detail(Detail::FogRegion) => Some(ObjectId::FogRegion(index)),
            Tool::Detail(Detail::GroundFog) => Some(ObjectId::GroundFog(index)),
            Tool::Detail(_)
            | Tool::Elevator
            | Tool::Recess
            | Tool::Surround
            | Tool::Glazing
            | Tool::EmptyWindow
            | Tool::RailPath
            | Tool::Tunnel
            | Tool::WallTrim
            | Tool::Shaft
            | Tool::Stairs
            | Tool::Rail
            | Tool::Water
            | Tool::Sky
            | Tool::Weather
            | Tool::Sun
            | Tool::Ceiling
            | Tool::AcousticMaterial
            | Tool::LocalFloor
            | Tool::GlobalPatch
            | Tool::Deck
            | Tool::Connection
            | Tool::Arrival
            | Tool::Logic
            | Tool::Route
            | Tool::Feltling
            | Tool::TallGuest => None,
        }
    }

    pub(super) fn adjacent_record(&self, doc: &document::Document, next: bool) -> usize {
        if self.tool == Tool::WallSegment {
            return if next {
                self.index.saturating_add(1).min(walls::count(doc.level()))
            } else {
                self.index.saturating_sub(1)
            };
        }
        if self.tool == Tool::Deck {
            return decks::step(doc.level(), self.index, next);
        }
        let collection =
            generators::collection(doc.raw(), self.tool, self.owner).and_then(Value::as_array);
        let maximum = if self.tool == Tool::Connection {
            wiring::records(doc).as_array().map_or(0, Vec::len)
        } else {
            collection.map_or(0, Vec::len)
        };
        if let Some(records) = collection
            && self.tool != Tool::Connection
        {
            let editable = |index| {
                records
                    .get(index)
                    .is_some_and(|record| generators::admits(self.tool, record))
            };
            return if next {
                (self.index.saturating_add(1)..maximum)
                    .find(|&index| editable(index))
                    .unwrap_or(maximum)
            } else {
                (0..self.index)
                    .rev()
                    .find(|&index| editable(index))
                    .unwrap_or(self.index)
            };
        }
        if next {
            self.index.saturating_add(1).min(maximum)
        } else {
            self.index.saturating_sub(1)
        }
    }

    pub(super) fn preview_status(&self) -> String {
        if let Some(review) = &self.circulation {
            return review.status();
        }
        if self.tool == Tool::Room && self.target.is_none() {
            "Mint outline shows the new room. Apply adds the floor and ceiling. Add perimeter walls or openings next.".into()
        } else if matches!(self.tool, Tool::GlobalPatch | Tool::GlobalRegion) {
            "GLOBAL modifier preview: affects every overlapping storey. Use selected-room override for local ownership.".into()
        } else {
            "Validated preview; Apply commits, Cancel restores the scene.".into()
        }
    }

    pub(super) fn check_geometry(
        &self,
        doc: &document::Document,
        level: &crate::engine::level::LevelDef,
    ) -> Result<(), String> {
        if self.tool == Tool::Detail(Detail::GeometryIntent) {
            let area = level
                .geometry_intent
                .get(self.index)
                .ok_or("Missing review area")?;
            let (x0, x1, z0, z1) = area.bounds();
            if ![x0, x1, z0, z1].iter().all(|v| v.is_finite()) || x0 >= x1 || z0 >= z1 {
                return Err("Use finite review bounds with a nonzero width and depth".into());
            }
        } else if self.tool == Tool::Room && self.target.is_none() {
            let room = level.rooms.get(self.index).ok_or("Room draft is missing")?;
            document::room_resize::check_destination(level, self.index, room)?;
        } else if self.tool == Tool::Deck {
            decks::check(level, self.index)?;
            railings::preserve_support(doc.level(), level)?;
        } else if self.tool == Tool::Detail(Detail::VoidBox) {
            railings::preserve_support(doc.level(), level)?;
        } else if matches!(self.tool, Tool::Rail | Tool::RailPath) {
            railings::validate_changed(level, doc.level(), self.index)?;
        } else if self.tool == Tool::EmptyWindow
            || (matches!(self.tool, Tool::Detail(Detail::Opening) | Tool::Glazing)
                && self
                    .owner
                    .and_then(|owner| level.walls.get(owner))
                    .and_then(|wall| wall.openings.get(self.index))
                    .is_some_and(|opening| opening.kind == "window"))
        {
            generators::check_empty_window(level, self.owner, self.index)?;
        }
        Ok(())
    }

    pub(super) fn toggle_wall(&mut self, index: usize) {
        if self.tool != Tool::WallTrim {
            return;
        }
        if let Some((_, value)) = self
            .fields
            .iter_mut()
            .find(|(field, _)| field.path.as_ref() == "/wall_selection")
        {
            let number = index.saturating_add(1);
            let mut selected: std::collections::BTreeSet<usize> = value
                .split(',')
                .filter_map(|part| part.trim().parse().ok())
                .collect();
            if !selected.remove(&number) {
                let _inserted = selected.insert(number);
            }
            *value = selected
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(",");
            self.preview = false;
        }
    }
    pub(super) fn glazing_prerequisite(&self) -> Option<&'static str> {
        (self.tool == Tool::Glazing
            && self.original.as_ref().is_some_and(|record| {
                record
                    .get("horde_entry")
                    .is_some_and(|entry| !entry.is_null())
            }))
        .then_some("Remove the designation in Zombie Horde > Windows to glaze.")
    }

    pub(super) fn record(&self) -> Result<Value, String> {
        if let Some(prerequisite) = self.glazing_prerequisite() {
            return Err(prerequisite.into());
        }
        let mut record = if self.tool == Tool::EmptyWindow {
            serde_json::json!({"kind":"window"})
        } else if self.tool == Tool::LocalFloor {
            serde_json::json!({})
        } else {
            self.original
                .clone()
                .unwrap_or_else(|| serde_json::json!({}))
        };
        for (field, content) in &self.fields {
            // A batch trim edit copies the selected wall's attachment.
            // Retain its sparse overrides, including inherited dimensions.
            if self.tool == Tool::WallTrim
                && field.path.starts_with("/trim/")
                && !self.changed_field(&field.path)
            {
                continue;
            }
            if !self.write_field(field, content) {
                continue;
            }
            set_path(&mut record, &field.path, field.parse(content)?)?;
        }
        if self.tool == Tool::Logic
            && (self.target.is_none()
                || self.changed_field("/kind")
                || self.changed_field("/threshold")
                || self.changed_field("/seconds"))
        {
            wiring::normalize_node(&mut record)?;
        } else if self.tool == Tool::Connection {
            wiring::write_latches(self, &mut record)?;
        }
        if creatures::native(self.tool) {
            creatures::normalize(self.tool, &mut record)?;
        }
        if self.tool == Tool::Elevator {
            elevators::normalize(&record)?;
        }
        if self.tool == Tool::Sun {
            self.apply_celestial_fields(&mut record)?;
        }
        if self.tool == Tool::WallSegment {
            walls::resolve(self, &mut record)?;
        }
        self.finish_fields(&mut record)?;
        self.finish_trim(&mut record)?;
        self.finish_pane(&mut record)?;
        if self.tool == Tool::Recess
            && record.pointer("/surround/width").is_none()
            && let Some(object) = record.as_object_mut()
        {
            drop(object.remove("surround"));
        }
        Ok(record)
    }

    pub(super) fn reset_attached_trim(&mut self, index: usize) {
        if self
            .fields
            .get(index)
            .is_some_and(|(field, _)| field.path.as_ref() == "/trim/placement")
        {
            for (field, value) in &mut self.fields {
                if field.path.starts_with("/trim/") {
                    field.default.clone_into(value);
                }
            }
        }
    }

    fn finish_trim(&self, record: &mut Value) -> Result<(), String> {
        if !matches!(
            self.tool,
            Tool::WallTrim | Tool::ArcWall | Tool::Pillar | Tool::Column
        ) || record.pointer("/trim/placement").is_some()
        {
            return Ok(());
        }
        if !self.changed_field("/trim/placement")
            && ["/trim/height", "/trim/thickness", "/trim/material"]
                .iter()
                .any(|path| self.changed_field(path))
        {
            return Err("Choose bottom, top or both before editing the attached trim.".into());
        }
        // Absent trim inherits material skirting. Explicit 'none' suppresses it.
        if self.tool == Tool::WallTrim
            || self.target.is_none()
            || self.changed_field("/trim/placement")
        {
            drop(record.as_object_mut().ok_or("Invalid trim")?.remove("trim"));
        }
        Ok(())
    }
    fn live_handle(
        doc: &document::Document,
        tool: Tool,
        owner: Option<usize>,
        index: usize,
        original: Option<&Value>,
    ) -> Option<document::ObjectHandle> {
        if matches!(tool, Tool::WallSegment | Tool::WallTrim) {
            doc.handle(walls::id(doc.level(), index))
        } else if tool == Tool::Connection {
            wiring::handle(doc, original)
        } else {
            doc.form_handle(tool.collection(), owner, index)
        }
    }

    pub(super) fn check_target(&self, doc: &document::Document) -> Result<(), String> {
        let live = Self::live_handle(
            doc,
            self.tool,
            self.owner,
            self.index,
            self.original.as_ref(),
        );
        if doc.revision() != self.expected || self.target != live {
            return Err("Scene changed; reopen the authoring form".into());
        }
        Ok(())
    }
    pub(super) fn candidate(
        &self,
        doc: &document::Document,
        catalog: &crate::engine::assets::AssetCatalog,
    ) -> Result<Value, String> {
        let mut record = self.record()?;
        if self.tool == Tool::WallSegment {
            return walls::candidate(self, doc, record);
        }
        if self.tool == Tool::Connection {
            return wiring::candidate(doc, self.original.as_ref(), Some(&record));
        }
        if self.tool == Tool::Shaft {
            stairs::check_numeric_shaft(doc, &record, catalog)?;
            return stairs::numeric_shaft_candidate(doc, &record);
        }
        if self.tool == Tool::WallTrim {
            let selection = record
                .as_object_mut()
                .ok_or("Invalid trim draft")?
                .remove("wall_selection")
                .ok_or("Choose wall numbers")?;
            let indices: std::collections::BTreeSet<usize> = selection
                .as_str()
                .ok_or("Enter comma separated wall numbers")?
                .split(',')
                .map(|part| {
                    part.trim()
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| i.checked_sub(1))
                        .ok_or_else(|| {
                            "Use wall numbers from the scene list, for example 1,3,4".to_string()
                        })
                })
                .collect::<Result<_, _>>()?;
            let mut raw = doc.raw().clone();
            for index in indices {
                let wall = document::objects::object_mut(&mut raw, walls::id(doc.level(), index))?;
                if let Some(trim) = record.get("trim") {
                    drop(wall.insert("trim".into(), trim.clone()));
                } else {
                    drop(wall.remove("trim"));
                }
            }
            return Ok(raw);
        }
        if self.tool == Tool::LocalFloor {
            return doc.local_floor_candidate(self.index, &record);
        }
        let mut raw = doc.raw().clone();
        if self.tool == Tool::Light {
            if let Some(original) = doc
                .raw()
                .get("ceiling_lights")
                .and_then(|lights| lights.get(self.index))
            {
                if original.get("fixture") != record.get("fixture") {
                    document::gameplay::pin_light_ids(&mut raw, doc.level())?;
                    let pinned =
                        document::objects::object_mut(&mut raw, ObjectId::Light(self.index))?;
                    if let Some(id) = pinned.get("id") {
                        drop(
                            record
                                .as_object_mut()
                                .ok_or("Invalid fixture")?
                                .insert("id".into(), id.clone()),
                        );
                    }
                }
            } else {
                let id = document::gameplay::unique_id(&raw, "editor_light")?;
                drop(
                    record
                        .as_object_mut()
                        .ok_or("Invalid fixture")?
                        .insert("id".into(), id.into()),
                );
            }
        }
        if self.tool == Tool::Deck {
            decks::normalize(&mut record, doc.level())?;
        }
        if self.tool == Tool::Elevator {
            elevators::link_destinations(doc, &record, &mut raw)?;
        }
        self.pair_weather_resources(&mut raw, &record)?;
        self.store_record(&mut raw, record)?;
        if self.tool == Tool::Wall {
            return document::wall_edit::fit_record(doc.level(), self.index, raw);
        }
        if matches!(self.tool, Tool::Room | Tool::Ceiling) && self.index < doc.level().rooms.len() {
            doc.fit_room_record(&mut raw, self.index, Some(catalog), 0.0)?;
        }
        Ok(raw)
    }

    fn store_record(&self, raw: &mut Value, record: Value) -> Result<(), String> {
        if self.tool.singleton() {
            drop(
                raw.as_object_mut()
                    .ok_or("Invalid level")?
                    .insert(self.tool.collection().into(), record),
            );
        } else {
            let values = generators::collection_mut(raw, self.tool, self.owner)?;
            if self.index == values.len() {
                values.push(record);
            } else if self.tool == Tool::EmptyWindow {
                return Err("Reopen Add empty window to append a new opening".into());
            } else {
                *values
                    .get_mut(self.index)
                    .ok_or("Record no longer exists")? = record;
            }
        }
        Ok(())
    }
}

pub(super) fn set_path(record: &mut Value, path: &str, value: Option<Value>) -> Result<(), String> {
    if value.is_none() && record.pointer(path).is_none() {
        return Ok(());
    }
    let segments: Vec<_> = path.trim_start_matches('/').split('/').collect();
    let mut target = record;
    for (index, key) in segments.iter().enumerate() {
        let last = index.saturating_add(1) == segments.len();
        if target.is_null() {
            *target = if key.parse::<usize>().is_ok() {
                serde_json::json!([])
            } else {
                serde_json::json!({})
            };
        }
        if let Ok(slot) = key.parse::<usize>() {
            let values = target.as_array_mut().ok_or("Invalid vector field")?;
            while values.len() <= slot {
                values.push(Value::Null);
            }
            if last {
                *values.get_mut(slot).ok_or("Invalid vector index")? = value.unwrap_or(Value::Null);
                return Ok(());
            }
            target = values.get_mut(slot).ok_or("Invalid vector index")?;
        } else {
            let object = target.as_object_mut().ok_or("Invalid record field")?;
            if last {
                if let Some(entry) = value {
                    drop(object.insert((*key).into(), entry));
                } else {
                    drop(object.remove(*key));
                }
                return Ok(());
            }
            let array = segments
                .get(index.saturating_add(1))
                .is_some_and(|next| next.parse::<usize>().is_ok());
            target = object.entry((*key).to_owned()).or_insert_with(|| {
                if array {
                    serde_json::json!([])
                } else {
                    serde_json::json!({})
                }
            });
        }
    }
    Ok(())
}

pub(super) const ADJACENT_ROOM_DEPTH: f32 = 4.0;

pub(super) fn room_anchor<'a>(
    app: &App,
    doc: &'a document::Document,
) -> Option<&'a crate::engine::level::RoomDef> {
    let Some(ObjectId::Room(slot)) = app.selected else {
        return None;
    };
    doc.level().rooms.get(slot)
}

pub(super) fn default_room(app: &App, doc: &document::Document) -> Value {
    let anchor = room_anchor(app, doc);
    let x = anchor.map_or_else(
        || {
            doc.level()
                .rooms
                .iter()
                .map(|room| room.x + room.width)
                .fold(0.0_f32, f32::max)
        },
        |room| room.x + room.width,
    );

    serde_json::json!({"x":x,"z":anchor.map_or(0.0,|room|room.z),
                "floor_y":anchor.map_or(0.0,|room|room.floor_y),"width":ADJACENT_ROOM_DEPTH,"depth":anchor.map_or(ADJACENT_ROOM_DEPTH,|room|room.depth),
                "height":anchor.map_or(2.7,|room|room.height)})
}

pub(super) fn form_fields(tool: Tool, record: Option<&Value>) -> Vec<Field> {
    if creatures::native(tool) {
        creatures::fields(tool, record)
    } else if tool == Tool::Wall {
        wall_fields(record)
    } else if tool == Tool::RailPath {
        fields::path_fields(record)
    } else if tool == Tool::Glazing {
        generators::glazing_fields(record)
    } else if tool == Tool::Elevator {
        elevators::fields(record)
    } else if tool == Tool::Route {
        route_fields(record)
    } else if tool == Tool::Water
        && record.and_then(|r| r.get("shape")).and_then(Value::as_str) == Some("circle")
    {
        water_fields("")
    } else {
        tool.fields()
    }
}
