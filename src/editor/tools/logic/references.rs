//! Compare only the edited binding and sequence trees. Reordering an existing
//! action or changing a message must not assign IDs to unrelated map objects.
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Changes<'a> {
    before: Links<'a>,
    after: Links<'a>,
}

#[derive(Default)]
struct Links<'a> {
    ids: BTreeSet<&'a str>,
    handlers: BTreeSet<(&'a str, &'a str)>,
}

impl<'a> Changes<'a> {
    pub(super) fn compare(&mut self, before: &'a [Value], after: &'a [Value]) {
        for record in before {
            collect(record, &mut self.before);
        }
        for record in after {
            collect(record, &mut self.after);
        }
    }

    pub(super) fn added(&self) -> BTreeSet<&'a str> {
        self.after
            .ids
            .difference(&self.before.ids)
            .copied()
            .collect()
    }

    // A module switch can leave a syntactically valid handler from the
    // previous module. Consult each changed live buffer once at Apply.
    pub(super) fn validate_scripts(&self, doc: &super::Document) -> Result<(), String> {
        let mut last = None;
        let mut exports = Vec::new();
        for (module, handler) in self
            .after
            .handlers
            .difference(&self.before.handlers)
            .copied()
        {
            if last != Some(module) {
                exports = doc.script_handlers(module)?;
                last = Some(module);
            }
            if !exports.iter().any(|export| export == handler) {
                return Err(format!(
                    "Choose a handler exported by {module}. '{handler}' is unavailable."
                ));
            }
        }
        Ok(())
    }
}

pub(in crate::editor) fn referenced_ids(action: &Value) -> BTreeSet<&str> {
    let mut links = Links::default();
    collect(action, &mut links);
    links.ids
}

fn collect<'a>(value: &'a Value, links: &mut Links<'a>) {
    if let Some(record) = value.as_object() {
        if record.get("action").and_then(Value::as_str) == Some("run_script")
            && let Some(module) = record.get("script").and_then(Value::as_str)
            && let Some(handler) = record.get("handler").and_then(Value::as_str)
        {
            let _new = links.handlers.insert((module, handler));
        }
        for (key, field) in record {
            if matches!(key.as_str(), "target" | "instance")
                || (key == "id" && record.get("kind").and_then(Value::as_str) == Some("entity"))
                || (key == "value" && record.get("match").and_then(Value::as_str) == Some("id"))
            {
                links.ids.extend(field.as_str());
            }
            if matches!(key.as_str(), "actors" | "entities" | "objects")
                && let Some(items) = field.as_array()
            {
                links.ids.extend(items.iter().filter_map(Value::as_str));
            }
            collect(field, links);
        }
    } else if let Some(items) = value.as_array() {
        for item in items {
            collect(item, links);
        }
    }
}
