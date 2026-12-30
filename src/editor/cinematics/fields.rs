//! Only cinematic pose, duration, motion and aim fields are editable here.
//! Other sequence actions and extension data belong to their own tools.

use serde_json::{Value, json};

use super::{Draft, value_at, value_at_mut};

struct Fields<'a> {
    sequence: &'a Value,
    list: Vec<(String, String)>,
}

impl Fields<'_> {
    fn add(&mut self, path: String) {
        let current = value_at(self.sequence, &path);
        if let Some(text) = current.as_str() {
            self.list.push((path, text.to_owned()));
        } else if current.is_number() {
            self.list.push((path, current.to_string()));
        }
    }

    fn vector(&mut self, path: &str) {
        for index in 0_u8..3 {
            self.add(format!("{path}/{index}"));
        }
    }

    fn angles(&mut self, path: &str) {
        self.add(format!("{path}/yaw_degrees"));
        self.add(format!("{path}/pitch_degrees"));
    }

    fn target(&mut self, path: &str) {
        if value_at(self.sequence, &format!("{path}/kind")) == "entity" {
            self.add(format!("{path}/id"));
            let offset = format!("{path}/offset");
            if self.sequence.pointer(&offset).is_none() {
                for index in 0_u8..3 {
                    self.list
                        .push((format!("{offset}/{index}"), "0".to_owned()));
                }
            } else {
                self.vector(&offset);
            }
        } else {
            self.vector(&format!("{path}/position"));
        }
    }

    fn shot(&mut self, row: &str) {
        let motion = format!("{row}/motion");
        match value_at(self.sequence, &format!("{motion}/kind")).as_str() {
            Some("move") => self.vector(&format!("{motion}/position")),
            Some("follow") => {
                self.target(&format!("{motion}/target"));
                self.vector(&format!("{motion}/offset"));
            }
            Some("orbit") => {
                self.target(&format!("{motion}/target"));
                for key in ["radius", "height", "start_degrees", "sweep_degrees"] {
                    self.add(format!("{motion}/{key}"));
                }
            }
            _ => {}
        }
        let aim = format!("{row}/aim");
        match value_at(self.sequence, &format!("{aim}/kind")).as_str() {
            Some("angles") => self.angles(&aim),
            Some("look_at") => self.target(&format!("{aim}/target")),
            _ => {}
        }
    }
}

impl Draft {
    pub(in crate::editor) fn field_target(&self, index: usize) -> Option<String> {
        self.fields().into_iter().nth(index).map(|(path, _)| path)
    }

    pub(in crate::editor) fn field_info(
        &self,
        index: usize,
    ) -> Option<crate::editor::ui::FieldInfo> {
        let (path, value) = self.fields().into_iter().nth(index)?;
        let label = super::sheet::field_label(&path, self.row);
        let role = if self.sequence.pointer(&path).is_some_and(Value::is_string) {
            "text"
        } else {
            "number"
        };
        let current = self
            .edit
            .as_ref()
            .filter(|(key, _)| *key == path)
            .map_or(value, |(_, text)| text.clone());
        Some(crate::editor::ui::FieldInfo::new(label, role, current))
    }

    pub(super) fn fields(&self) -> Vec<(String, String)> {
        let mut fields = Fields {
            sequence: &self.sequence,
            list: Vec::new(),
        };
        if self.original.is_none() {
            fields.add("/id".to_owned());
        }
        fields.vector("/cinematic/start/position");
        fields.angles("/cinematic/start");
        let row = format!("/steps/{}", self.row);
        match value_at(&self.sequence, &format!("{row}/step")).as_str() {
            Some("camera") => {
                fields.add(format!("{row}/seconds"));
                fields.shot(&row);
            }
            Some("wait") => fields.add(format!("{row}/seconds")),
            Some("wait_animation") => {
                fields.add(format!("{row}/timeout"));
                fields.add(format!("{row}/clip"));
            }
            Some("move") => {
                for key in ["x", "y", "z", "speed"] {
                    fields.add(format!("{row}/{key}"));
                }
            }
            Some("face") => fields.add(format!("{row}/yaw_degrees")),
            _ => {}
        }
        fields.list
    }

    pub(super) fn finish(&mut self) -> Result<(), String> {
        let Some((path, text)) = &self.edit else {
            return Ok(());
        };
        let original = self.sequence.pointer(path);
        let value = if original.is_some_and(Value::is_string) {
            Value::String(text.clone())
        } else {
            let number = text
                .parse::<f32>()
                .map_err(|error| format!("Enter a finite number ({error})"))?;
            if !number.is_finite() {
                return Err("Enter a finite number".into());
            }
            if let Some(previous) = original.and_then(Value::as_number) {
                if previous.to_string() == *text {
                    self.edit = None;
                    return Ok(());
                }
            } else if let Some((target, _)) = path.rsplit_once("/offset/") {
                if number == 0.0 {
                    self.edit = None;
                    return Ok(());
                }
                let record = value_at_mut(&mut self.sequence, target)?
                    .as_object_mut()
                    .ok_or("Target has changed")?;
                let _offset = record
                    .entry("offset")
                    .or_insert_with(|| json!([0_i32, 0_i32, 0_i32]));
            }
            json!(number)
        };
        *value_at_mut(&mut self.sequence, path)? = value;
        self.edit = None;
        Ok(())
    }
}

/// Overlay just the known fields of a camera record. In particular, capture
/// must not replace unrelated authored extensions on the start view or aim.
pub(super) fn set(
    record: &mut Value,
    replacement: Value,
    changed_kind: &[&str],
) -> Result<(), String> {
    let fields = record.as_object_mut().ok_or("Invalid camera record")?;
    let Value::Object(values) = replacement else {
        return Err("Invalid camera fields".into());
    };
    for key in changed_kind {
        if !values.contains_key(*key) {
            drop(fields.remove(*key));
        }
    }
    fields.extend(values);
    Ok(())
}
