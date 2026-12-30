//! Field-specific choices and resets feed the ordinary source form. The catalog
//! stays in Browser, including search, theme, cached tiles and asset identity.
use super::{App, Draft, Field, Kind, Tool, Value, number};
use crate::editor::browser::ChoiceKind;
use serde::Deserialize as _;
use std::borrow::Cow;
use std::rc::Rc;

pub(super) fn catalog_kind(field: &Field) -> Option<ChoiceKind> {
    if !matches!(field.kind, Kind::Text) {
        return None;
    }
    match field.path.as_ref() {
        "/fixture" => Some(ChoiceKind::Fixtures),
        "/texture" => Some(ChoiceKind::Skies),
        "/trim/material" => Some(ChoiceKind::Trims),
        "/glass" => Some(ChoiceKind::Glass),
        "/material" => Some(ChoiceKind::Materials),
        path if path.ends_with("_material")
            || path.ends_with("/material")
            || path.starts_with("/faces/") =>
        {
            Some(ChoiceKind::Materials)
        }
        _ => None,
    }
}

pub(in crate::editor) fn catalog_choices(app: &App, draft: &Draft) -> Rc<[String]> {
    if draft.tool == Tool::Detail(super::Detail::Emission) {
        return app.browser.choices(ChoiceKind::Emissions);
    }
    let kind = draft
        .fields
        .get(draft.native_cursor)
        .and_then(|(field, _)| catalog_kind(field))
        .unwrap_or(ChoiceKind::Trims);
    let choices = app.browser.choices(kind);
    if kind == ChoiceKind::Fixtures
        && let Some((_, mount)) = draft
            .fields
            .iter()
            .find(|(field, _)| field.path == "/mount")
    {
        let target = if mount == "wall" {
            crate::engine::level::LightMount::Wall
        } else {
            crate::engine::level::LightMount::Ceiling
        };
        return choices
            .iter()
            .filter(|id| crate::editor::document::mounting::fixture_mount(id) == target)
            .cloned()
            .collect();
    }
    choices
}

pub(super) fn path_fields(source: Option<&Value>) -> Vec<Field> {
    let mut fields = Tool::RailPath.fields();
    fields.extend([
        number("/shine", "Rail shine 0..1", ""),
        number("/post_shine", "Post shine 0..1", ""),
    ]);
    if let Some(points) = source
        .and_then(|record| record.get("path"))
        .and_then(Value::as_array)
    {
        for (index, _) in points.iter().enumerate() {
            for (axis, label) in [(0_usize, "End X m"), (1, "End Z m")] {
                let mut field = number("", label, "");
                field.path = Cow::Owned(format!("/path/{index}/{axis}"));
                fields.push(field);
            }
        }
    }
    fields
}

/// Show the short spelling of engine floats serialized through a JSON value.
/// Preserve integers and numbers with extra source precision verbatim.
pub(super) fn display(value: &Value) -> String {
    if value.is_f64()
        && let Some(exact) = value.as_f64()
        && let Ok(short) = f32::deserialize(value)
        && f64::from(short).to_bits() == exact.to_bits()
    {
        return short.to_string();
    }
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

impl Field {
    pub(super) fn unit(&self) -> Option<&'static str> {
        if !matches!(self.kind, Kind::Number) {
            return None;
        }
        let path = self.path.as_ref();
        match path.rsplit('/').next()? {
            "open_speed_degrees" | "close_speed_degrees" => Some("deg/s"),
            "heading" => Some("deg"),
            name if name.ends_with("_degrees") || name.ends_with("_deg") => Some("deg"),
            "seconds" => Some("s"),
            name if name.ends_with("_seconds") => Some("s"),
            "hz" => Some("Hz"),
            "speed_mps" | "flow_speed" => Some("m/s"),
            "x" | "y" | "z" | "width" | "depth" | "length" | "height" | "thickness" | "size"
            | "offset" | "offset_y" | "range" | "bottom_y" | "top_y" | "ground_y" | "surface_y"
            | "floor_y" | "rise" | "ridge_rise" | "radius" | "post_spacing" | "opening_width"
            | "opening_height" | "sill" | "arch_rise" | "clearance" | "frame_depth"
            | "frame_center" | "projection" | "trim_width" | "uv_offset" => Some("m"),
            name if name.ends_with("_m") => Some("m"),
            _ if [
                "/start/",
                "/end/",
                "/min/",
                "/max/",
                "/path/",
                "/ceiling_tile_origin/",
            ]
            .iter()
            .any(|prefix| path.starts_with(prefix)) =>
            {
                Some("m")
            }
            _ => None,
        }
    }

    pub(super) fn parse(&self, input: &str) -> Result<Option<Value>, String> {
        let text = input.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let value = match self.kind {
            Kind::Text
            | Kind::Choice {
                options: _,
                fallback: _,
            }
            | Kind::Level
            | Kind::Arrival => Value::String(text.into()),
            Kind::Number | Kind::InitialStop => {
                let number = text
                    .parse::<serde_json::Number>()
                    .map_err(|_error| format!("{} needs a finite number.", self.label))?;
                if (self.path.ends_with("/shine")
                    || self.path.ends_with("_shine")
                    || self.path.contains("/face_shine/"))
                    && !text
                        .parse::<f32>()
                        .is_ok_and(crate::engine::level::valid_shine)
                {
                    return Err(format!("{} must be between 0 and 1.", self.label));
                }
                Value::Number(number)
            }
            Kind::Bool => Value::Bool(
                text.parse::<bool>()
                    .map_err(|_error| format!("{} needs true or false.", self.label))?,
            ),
        };
        Ok(Some(value))
    }
}

impl Draft {
    pub(in crate::editor) fn diagnostic(&self) -> Option<(&str, Option<usize>)> {
        self.issue
            .as_ref()
            .map(|(message, index)| (message.as_str(), *index))
    }

    /// Local parse errors identify the field exactly. A rejected one-field
    /// edit can be corrected at its source. Do not guess at multi-field errors.
    pub(super) fn show_issue(&mut self, message: String) -> Option<usize> {
        let parse_error = self
            .fields
            .iter()
            .position(|(field, text)| self.write_field(field, text) && field.parse(text).is_err());
        let index = parse_error.or_else(|| {
            let mut changed = self
                .fields
                .iter()
                .enumerate()
                .filter(|(_, (field, _))| self.changed_field(&field.path));
            let (first, _) = changed.next()?;
            changed.next().is_none().then_some(first)
        });
        self.issue = Some((message, index));
        if let Some(selected) = index {
            self.native_cursor = selected;
            self.page = if self.tool == Tool::Elevator {
                super::elevators::field_page(selected)
            } else {
                selected / 6
            };
            self.active = parse_error;
        }
        index
    }

    pub(in crate::editor) const fn target_handle(
        &self,
    ) -> Option<crate::editor::document::ObjectHandle> {
        self.target
    }

    pub(in crate::editor) fn carrier(&self) -> Option<crate::editor::document::ObjectId> {
        use crate::editor::document::ObjectId;
        let index = self.owner?;
        Some(if self.tool == Tool::Tunnel {
            ObjectId::Room(index)
        } else {
            ObjectId::Wall(index)
        })
    }

    pub(in crate::editor) fn picker_path(&self) -> Option<&str> {
        self.field_info(self.native_cursor).map(|(path, _, _)| path)
    }

    pub(in crate::editor) const fn base_revision(&self) -> crate::editor::document::EditRevision {
        self.expected
    }

    pub(in crate::editor) fn control_info(
        &self,
        index: usize,
    ) -> Option<crate::editor::ui::FieldInfo> {
        let (field, _) = self.fields.get(index)?;
        let (path, _, value) = self.field_info(index)?;
        let label = super::sheets::field_label(self, field);
        let role = match field.kind {
            Kind::Bool => "toggle",
            Kind::Number => "number",
            Kind::Text
                if catalog_kind(field).is_none()
                    && !path.contains("/prey_targets/")
                    && !(self.tool == Tool::Route
                        && (path == "/id" || path.ends_with("/clip"))) =>
            {
                "text"
            }
            Kind::Text
            | Kind::Level
            | Kind::Arrival
            | Kind::InitialStop
            | Kind::Choice {
                options: _,
                fallback: _,
            } => "choice",
        };
        Some(crate::editor::ui::FieldInfo::new(label, role, value))
    }

    pub(in crate::editor) fn field_info(&self, index: usize) -> Option<(&str, &str, &str)> {
        let (field, value) = self.fields.get(index)?;
        let shown = if value.is_empty()
            && let Kind::Choice {
                options: _,
                fallback,
            } = field.kind
        {
            fallback
        } else {
            value.as_str()
        };
        Some((field.path.as_ref(), field.label, shown))
    }

    /// A list edit changes the field paths. Rebase displayed values on that
    /// draft so a later change back to a former value is still recorded.
    pub(super) fn replace_record(&mut self, record: Value) {
        self.fields = super::form_fields(self.tool, Some(&record))
            .into_iter()
            .map(|field| {
                let value = record
                    .pointer(&field.path)
                    .filter(|v| !v.is_null())
                    .map_or_else(|| field.default.to_owned(), display);
                (field, value)
            })
            .collect();
        self.initial = self
            .fields
            .iter()
            .map(|(field, value)| (field.path.clone(), value.clone()))
            .collect();
        self.original = Some(record);
        self.preview = false;
        self.prepared = None;
        self.active = None;
    }

    pub(super) fn changed_field(&self, path: &str) -> bool {
        self.fields
            .iter()
            .any(|(field, value)| field.path == path && self.initial.get(path) != Some(value))
    }

    /// A displayed fallback is a hint, never permission to write an override.
    /// Apply only differences to existing records. Multi-axis controls form a
    /// single value; a changed coordinate fills the other displayed channels.
    pub(super) fn write_field(&self, field: &Field, current: &str) -> bool {
        let path = field.path.as_ref();
        if self.tool == Tool::WallSegment && matches!(path, "/heading" | "/length") {
            return false;
        }
        if self.tool == Tool::Connection && super::wiring::latch_name(path).is_some() {
            return false;
        }
        if self.tool == Tool::Logic
            && self.changed_field("/kind")
            && matches!(path, "/seconds" | "/threshold")
        {
            return true;
        }
        if self.weather_endpoint().is_some() && path == "/pair_weather_resources" {
            return false;
        }
        if self.tool == Tool::Sun
            && matches!(
                path,
                "/azimuth_degrees" | "/elevation_degrees" | "/show_disc"
            )
        {
            return false;
        }
        if self.target.is_none()
            || matches!(self.tool, Tool::WallTrim | Tool::LocalFloor | Tool::Shaft)
            || self.initial.get(path).is_none_or(|value| value != current)
            || self.tool == Tool::Glazing
                && matches!(path, "/glass" | "/solid")
                && self
                    .original
                    .as_ref()
                    .is_none_or(|record| record.get("glass").is_none_or(Value::is_null))
            || path.starts_with("/surround/")
                && (self.tool == Tool::Surround
                    || self.fields.iter().any(|(entry, value)| {
                        entry.path.starts_with("/surround/")
                            && self.initial.get(&entry.path) != Some(value)
                    }))
                && self
                    .original
                    .as_ref()
                    .is_none_or(|record| record.get("surround").is_none_or(Value::is_null))
        {
            return true;
        }
        if let Some((group, index)) = path.rsplit_once('/')
            && index.parse::<usize>().is_ok()
            && self
                .original
                .as_ref()
                .is_none_or(|record| record.pointer(group).is_none_or(Value::is_null))
            && self.fields.iter().any(|(other, value)| {
                other
                    .path
                    .rsplit_once('/')
                    .is_some_and(|(prefix, _)| prefix == group)
                    && self.initial.get(&other.path) != Some(value)
            })
        {
            return true;
        }
        false
    }

    fn weather_endpoint(&self) -> Option<&'static str> {
        if self.tool == Tool::Weather {
            Some("weather_alternate")
        } else if self.tool == Tool::Detail(super::Detail::WeatherAlternate) {
            Some("weather")
        } else {
            None
        }
    }

    pub(super) fn pair_weather_resources(
        &self,
        raw: &mut Value,
        record: &Value,
    ) -> Result<(), String> {
        let Some(other) = self.weather_endpoint() else {
            return Ok(());
        };
        if !self
            .fields
            .iter()
            .any(|(field, value)| field.path == "/pair_weather_resources" && value == "true")
        {
            return Ok(());
        }
        let endpoint = raw
            .get_mut(other)
            .and_then(Value::as_object_mut)
            .ok_or("Set the other snowfall endpoint before matching count and material")?;
        for key in ["count", "material"] {
            if let Some(value) = record.get(key) {
                drop(endpoint.insert(key.into(), value.clone()));
            } else {
                drop(endpoint.remove(key));
            }
        }
        Ok(())
    }

    pub(super) fn apply_celestial_fields(&self, record: &mut Value) -> Result<(), String> {
        let object = record.as_object_mut().ok_or("Invalid directional source")?;
        if self.target.is_none()
            || self.changed_field("/azimuth_degrees")
            || self.changed_field("/elevation_degrees")
        {
            let degrees = |path: &str| {
                self.fields
                    .iter()
                    .find(|(field, _)| field.path == path)
                    .and_then(|(_, value)| value.parse::<f32>().ok())
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| format!("Enter finite degrees for {path}"))
            };
            let direction = crate::engine::level::GlobalIlluminatorDef::direction_from_angles(
                degrees("/azimuth_degrees")?,
                degrees("/elevation_degrees")?,
            )?;
            drop(object.insert("direction".into(), serde_json::json!(direction)));
        }
        let show = self
            .fields
            .iter()
            .any(|(field, value)| field.path == "/show_disc" && value == "true");
        if self.target.is_none() || self.changed_field("/show_disc") {
            if show {
                let visual = object.entry("visual").or_insert(Value::Null);
                if visual.is_null() {
                    *visual = serde_json::json!({});
                }
            } else {
                drop(object.remove("visual"));
            }
        } else if !show
            && (self.changed_field("/visual/angular_size_degrees")
                || self.changed_field("/visual/brightness"))
        {
            return Err("Enable Show sun/moon texture before changing the disc".into());
        }
        Ok(())
    }

    pub(super) fn finish_fields(&self, record: &mut Value) -> Result<(), String> {
        if self.tool == Tool::Ceiling
            && let Some(ceiling) = record.get_mut("ceiling").and_then(Value::as_object_mut)
        {
            if ceiling.get("kind").and_then(Value::as_str) == Some("gable")
                && self.changed_field("/ceiling/kind")
            {
                let _ridge = ceiling.entry("ridge").or_insert_with(|| "x".into());
                let _rise = ceiling
                    .entry("ridge_rise")
                    .or_insert_with(|| Value::from(1_u32));
            } else if self.changed_field("/ceiling/kind") {
                drop(ceiling.remove("ridge"));
                drop(ceiling.remove("ridge_rise"));
            } else if ceiling.get("kind").and_then(Value::as_str) != Some("gable")
                && (self.changed_field("/ceiling/ridge")
                    || self.changed_field("/ceiling/ridge_rise"))
            {
                return Err("Choose a gabled ceiling before editing its ridge".into());
            }
        }
        if self.tool == Tool::Water && (self.target.is_none() || self.changed_field("/shape")) {
            let water = record.as_object_mut().ok_or("Missing water volume")?;
            if water.get("shape").and_then(Value::as_str) == Some("circle") {
                drop(water.remove("width"));
                drop(water.remove("depth"));
                let _radius = water.entry("radius").or_insert_with(|| Value::from(1_u32));
            } else {
                drop(water.remove("radius"));
                let _width = water.entry("width").or_insert_with(|| Value::from(2_u32));
                let _depth = water.entry("depth").or_insert_with(|| Value::from(2_u32));
            }
        }
        let channels = if self.tool == Tool::Sky {
            Some(("ambient_color", 3))
        } else if self.tool == Tool::Ceiling {
            Some(("ceiling_tile_origin", 2))
        } else if self.tool == Tool::Detail(super::Detail::Baseboard) {
            Some(("miters", 2))
        } else if matches!(
            self.tool,
            Tool::Light | Tool::Detail(super::Detail::FogRegion | super::Detail::GroundFog)
        ) {
            Some(("color", 3))
        } else {
            None
        };
        if let Some((key, count)) = channels
            && let Some(values) = record.get(key).and_then(Value::as_array)
            && (values.len() != count || values.iter().any(Value::is_null))
        {
            if !values.iter().all(Value::is_null) {
                return Err(format!(
                    "Complete all {count} values for {key} or reset the group to inherit"
                ));
            }
            drop(record.as_object_mut().ok_or("Invalid record")?.remove(key));
        }
        Ok(())
    }

    pub(super) fn reset_field(&mut self, index: usize) -> Result<(), String> {
        let (field, _) = self.fields.get(index).ok_or("Choose a visible field")?;
        if self.tool == Tool::Detail(super::Detail::Opening) && field.path == "/glass" {
            self.clear_pane();
            return Ok(());
        }
        if self.tool == Tool::WallSegment
            && matches!(
                field.path.as_ref(),
                "/start/0" | "/start/1" | "/end/0" | "/end/1" | "/y" | "/thickness"
            )
        {
            let previous = self
                .initial
                .get(&field.path)
                .cloned()
                .ok_or("Missing endpoint default")?;
            if let Some((_, value)) = self.fields.get_mut(index) {
                *value = previous;
            }
            self.active = None;
            self.preview = false;
            return Ok(());
        }
        let vector = [
            "/color/",
            "/ceiling_tile_origin/",
            "/ambient_color/",
            "/miters/",
        ]
        .into_iter()
        .find(|prefix| field.default.is_empty() && field.path.starts_with(prefix));
        for (slot, (entry, value)) in self.fields.iter_mut().enumerate() {
            if slot == index || vector.is_some_and(|prefix| entry.path.starts_with(prefix)) {
                entry.default.clone_into(value);
            }
        }
        self.active = None;
        self.preview = false;
        Ok(())
    }

    pub(super) fn change_path(&mut self, add: bool) -> Result<(), String> {
        if self.tool != Tool::RailPath {
            return Err("Choose a railing path first".into());
        }
        let mut record = self.record()?;
        let points = record
            .get_mut("path")
            .and_then(Value::as_array_mut)
            .ok_or("Choose a railing with editable endpoints")?;
        if add {
            let last = points.last().ok_or("Choose a path start")?;
            let x = last
                .get(0)
                .and_then(Value::as_f64)
                .ok_or("Enter an endpoint X")?;
            let z = last
                .get(1)
                .and_then(Value::as_f64)
                .ok_or("Enter an endpoint Z")?;
            points.push(serde_json::json!([x + 1.0_f64, z]));
        } else if points.len() > 1 {
            drop(points.pop());
        } else {
            return Err("Keep one endpoint, or delete the path".into());
        }
        self.replace_record(record);
        self.page = self.fields.len().saturating_sub(1) / 6;
        Ok(())
    }
}
