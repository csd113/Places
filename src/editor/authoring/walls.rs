//! Both source representations share one numbered wall list. Numeric edits
//! and viewport gestures use the same centreline geometry and conversion.
use super::{App, Draft, Field, Tool, number, room_anchor, text};
use crate::editor::document::{Document, ObjectId, objects, wall_edit::segment};
use crate::engine::level::{LevelDef, WallSegmentDef};
use glam::Vec2;
use serde_json::{Value, json};

pub(super) const fn count(level: &LevelDef) -> usize {
    level.walls.len().saturating_add(level.wall_segments.len())
}

pub(super) const fn id(level: &LevelDef, number: usize) -> ObjectId {
    match number.checked_sub(level.walls.len()) {
        Some(index) => ObjectId::WallSegment(index),
        None => ObjectId::Wall(number),
    }
}

pub(super) fn source(
    app: &App,
    doc: &Document,
    tool: Tool,
    requested: Option<usize>,
) -> Result<(usize, Option<Value>), String> {
    let level = doc.level();
    let slot = requested.unwrap_or_else(|| count(level));
    let wall = id(level, slot);
    if tool == Tool::WallSegment {
        if let ObjectId::Wall(index) = wall {
            return Ok((slot, Some(segment::project_axis(doc, index)?)));
        }
        if slot == count(level) {
            let [x, y, z] = room_anchor(app, doc).map_or_else(
                || app.viewport.target(),
                |room| {
                    [
                        room.width.mul_add(0.5, room.x),
                        room.floor_y,
                        room.depth.mul_add(0.5, room.z),
                    ]
                },
            );
            return Ok((
                slot,
                Some(json!({"start":[x-1.0_f32,z],"end":[x+1.0_f32,z],"y":y,"thickness":0.2})),
            ));
        }
    }
    let (name, index) = wall.collection();
    let record = doc
        .raw()
        .get(name)
        .and_then(|rows| rows.get(index))
        .ok_or("Select an existing wall first")?;
    Ok((slot, Some(record.clone())))
}

pub(super) fn fields() -> Vec<Field> {
    vec![
        number("/start/0", "Start X", "1"),
        number("/start/1", "Start Z", "1"),
        number("/end/0", "End X", "3"),
        number("/end/1", "End Z", "1"),
        number("/length", "Length override m", ""),
        number("/heading", "Heading deg (+X to +Z)", ""),
        number("/y", "Base Y m", "0"),
        number("/height", "Height / blank = ceiling", ""),
        number("/thickness", "Thickness m", "0.2"),
        text("/material", "Wall finish / inherit", ""),
        number("/shine", "Wall shine 0..1 / inherit", ""),
        text("/faces/left", "Left finish / wall", ""),
        number("/face_shine/left", "Left shine / wall", ""),
        text("/faces/right", "Right finish / wall", ""),
        number("/face_shine/right", "Right shine / wall", ""),
        text("/faces/start", "Start finish / wall", ""),
        number("/face_shine/start", "Start shine / wall", ""),
        text("/faces/end", "End finish / wall", ""),
        number("/face_shine/end", "End shine / wall", ""),
        text("/faces/top", "Top finish / wall", ""),
        number("/face_shine/top", "Top shine / wall", ""),
    ]
}

fn value<'a>(draft: &'a Draft, path: &str) -> &'a str {
    draft
        .fields
        .iter()
        .find(|(f, _)| f.path == path)
        .map_or("", |(_, v)| v.trim())
}

fn override_number(draft: &Draft, path: &str, original: f32) -> Result<f32, String> {
    match value(draft, path) {
        "" => Ok(original),
        text => text
            .parse()
            .map_err(|_error| format!("Enter a number for {}", path.trim_start_matches('/'))),
    }
}

fn plan(draft: &Draft) -> Result<(Vec2, Vec2), String> {
    let number = |path| {
        value(draft, path)
            .parse::<f32>()
            .map_err(|_error| "Enter numeric X and Z endpoints".to_string())
    };
    let start = Vec2::new(number("/start/0")?, number("/start/1")?);
    let end = Vec2::new(number("/end/0")?, number("/end/1")?);
    if !start.is_finite() || !end.is_finite() {
        return Err("Enter finite coordinates for both endpoints".into());
    }
    if value(draft, "/length").is_empty() && value(draft, "/heading").is_empty() {
        return Ok((start, end));
    }
    if draft.changed_field("/end/0") || draft.changed_field("/end/1") {
        return Err("Edit either the end coordinates or the length and heading overrides. Reset the other fields first.".into());
    }
    let delta = Vec2::new(end.x - start.x, end.y - start.y);
    let length = override_number(draft, "/length", delta.x.hypot(delta.y))?;
    let heading = override_number(draft, "/heading", delta.y.atan2(delta.x).to_degrees())?;
    Ok((start, segment::endpoint(start, heading, length)?))
}

pub(super) fn readout(draft: &Draft) -> String {
    let Ok((start, end)) = plan(draft) else {
        return "Use end X/Z or length and heading".into();
    };
    let v = Vec2::new(end.x - start.x, end.y - start.y);
    format!(
        "{:.3} m   {:.2} deg   End {:.2}, {:.2}",
        v.x.hypot(v.y),
        v.y.atan2(v.x).to_degrees(),
        end.x,
        end.y
    )
}

pub(super) fn resolve(draft: &Draft, record: &mut Value) -> Result<(), String> {
    let (start, end) = plan(draft)?;
    if start == end {
        return Err("Move the end away from the start".into());
    }
    if !value(draft, "/length").is_empty() || !value(draft, "/heading").is_empty() {
        drop(
            record
                .as_object_mut()
                .ok_or("Invalid wall draft")?
                .insert("end".into(), json!(end.to_array())),
        );
    }
    Ok(())
}

pub(super) fn reverse(draft: &mut Draft) -> Result<(), String> {
    if draft.tool != Tool::WallSegment {
        return Err("Open Wall endpoints first".into());
    }
    let mut record = draft.record()?;
    let fields = record.as_object_mut().ok_or("Missing wall record")?;
    let start = fields.remove("start").ok_or("Missing starting point")?;
    let end = fields.remove("end").ok_or("Missing ending point")?;
    drop(fields.insert("start".into(), end));
    drop(fields.insert("end".into(), start));
    // The raw decimal and omitted keys are part of the source. Swapping via
    // a decoded f32 would expand, for example, 0.18 on every reversal.
    for key in ["faces", "face_shine"] {
        let Some(values) = fields.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        for (a, b) in WallSegmentDef::REVERSED_FACES {
            let first = values.remove(a);
            if let Some(second) = values.remove(b) {
                drop(values.insert(a.into(), second));
            }
            if let Some(value) = first {
                drop(values.insert(b.into(), value));
            }
        }
    }
    draft.replace_record(record);
    Ok(())
}

pub(super) fn candidate(draft: &Draft, doc: &Document, record: Value) -> Result<Value, String> {
    let source = id(doc.level(), draft.index);
    if let ObjectId::Wall(index) = source {
        return segment::axis_candidate(doc, index, record).map(|(raw, _)| raw);
    }
    let mut raw = doc.raw().clone();
    let (name, index) = source.collection();
    let values = objects::array_mut(&mut raw, name)?;
    if index == values.len() {
        values.push(record);
    } else {
        *values
            .get_mut(index)
            .ok_or("The selected wall no longer exists")? = record;
    }
    Ok(raw)
}

pub(super) fn result_id(doc: &Document, draft: &Draft, candidate: &LevelDef) -> Option<ObjectId> {
    let source = draft.wall?;
    if draft.tool != Tool::WallSegment {
        return None;
    }
    if candidate.walls.len() < doc.level().walls.len() {
        Some(ObjectId::WallSegment(doc.level().wall_segments.len()))
    } else {
        Some(source)
    }
}
