//! An endpoint draft always uses world XZ centreline coordinates. Only an
//! intentional change of direction converts an existing rectangular wall.
use super::{Document, ObjectId, Transform, WALL_DEFAULT_THICKNESS_M, objects};
use crate::engine::level::{LevelDef, LevelSurfaces, WallAxis, WallDef, WallFrame, WallSegmentDef};
use glam::Vec2;
use serde_json::{Map, Value, json};

type Record = Map<String, Value>;

pub(in crate::editor) fn frame(level: &LevelDef, id: ObjectId) -> Option<(WallFrame, f32)> {
    if let ObjectId::Wall(index) = id {
        let wall = level.walls.get(index)?;
        return Some((WallFrame::axis(wall), wall.y));
    }
    let ObjectId::WallSegment(index) = id else {
        return None;
    };
    let wall = level.wall_segments.get(index)?;
    Some((wall.frame()?, wall.y))
}

pub(in crate::editor) fn heading(run: WallFrame) -> f32 {
    run.tangent.y.atan2(run.tangent.x).to_degrees()
}

pub(in crate::editor) fn endpoint(
    start: Vec2,
    heading_degrees: f32,
    length: f32,
) -> Result<Vec2, String> {
    if !length.is_finite() || length <= 0.0 || !heading_degrees.is_finite() {
        return Err("Enter a positive length and finite heading in degrees".into());
    }
    // Exact cardinal headings must not leave a floating-point sliver.
    let degrees = heading_degrees.rem_euclid(360.0);
    let tangent = if degrees == 0.0 {
        Vec2::X
    } else if (degrees - 90.0).abs() < f32::EPSILON {
        Vec2::Y
    } else if (degrees - 180.0).abs() < f32::EPSILON {
        Vec2::NEG_X
    } else if (degrees - 270.0).abs() < f32::EPSILON {
        Vec2::NEG_Y
    } else {
        Vec2::from_angle(degrees.to_radians())
    };
    Ok(tangent.mul_add(Vec2::splat(length), start))
}

pub(in crate::editor::document) fn transform(level: &LevelDef, index: usize) -> Option<Transform> {
    let wall = level.wall_segments.get(index)?;
    let run = wall.frame()?;
    let height = wall.height.or_else(|| {
        let mid = run.length * 0.5;
        let slices = LevelSurfaces::new(level).segment_slices(wall);
        let slice = slices
            .iter()
            .find(|s| (s.start..=s.end).contains(&mid))
            .or_else(|| slices.first())?;
        Some(slice.top_at(run.point(mid.clamp(slice.start, slice.end), 0.0)) - wall.y)
    })?;
    Some(Transform {
        position: [run.start.x, wall.y, run.start.y],
        size: [run.length, height, wall.thickness],
        yaw_degrees: heading(run),
        pitch_degrees: 0.0,
        roll_degrees: 0.0,
    })
}

pub(in crate::editor::document) fn set_transform(
    record: &mut Record,
    level: &LevelDef,
    index: usize,
    current: Transform,
    proposed: Transform,
) -> Result<(), String> {
    let wall = level
        .wall_segments
        .get(index)
        .ok_or("Wall no longer exists")?;
    let [x, y, z] = proposed.position;
    let [length, height, thickness] = proposed.size;
    let changed = |a: f32, b: f32| a.to_bits() != b.to_bits();
    let start = Vec2::new(x, z);
    let delta = Vec2::new(x - wall.start[0], z - wall.start[1]);
    let turn =
        changed(length, current.size[0]) || changed(proposed.yaw_degrees, current.yaw_degrees);
    if turn || delta != Vec2::ZERO {
        let end = if turn {
            endpoint(start, proposed.yaw_degrees, length)?
        } else {
            Vec2::new(wall.end[0] + delta.x, wall.end[1] + delta.y)
        };
        if delta != Vec2::ZERO {
            drop(record.insert("start".into(), json!(start.to_array())));
        }
        drop(record.insert("end".into(), json!(end.to_array())));
    }
    for (key, old, new) in [
        ("y", wall.y, y),
        ("height", current.size[1], height),
        ("thickness", wall.thickness, thickness),
    ] {
        if changed(old, new) {
            objects::set_number(record, key, new);
        }
    }
    Ok(())
}

pub(in crate::editor::document) fn duplicate_delta(
    level: &LevelDef,
    index: usize,
) -> Result<[f32; 3], String> {
    let (run, _) = frame(level, ObjectId::WallSegment(index)).ok_or("Select an existing wall")?;
    let distance = run.half_thickness.mul_add(2.0, 0.5);
    Ok([run.normal.x * distance, 0.0, run.normal.y * distance])
}

pub(in crate::editor) fn translate(
    record: &mut Record,
    [dx, dy, dz]: [f32; 3],
) -> Result<(), String> {
    for key in ["start", "end"] {
        let point = record
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .filter(|p| p.len() == 2)
            .ok_or("Missing wall endpoint")?;
        for (coordinate, distance) in point.iter_mut().zip([dx, dz]) {
            if distance != 0.0 {
                *coordinate = Value::from(
                    coordinate.as_f64().ok_or("Invalid wall coordinate")? + f64::from(distance),
                );
            }
        }
    }
    if dy != 0.0 {
        let y = record.get("y").and_then(Value::as_f64).unwrap_or_default();
        drop(record.insert("y".into(), Value::from(y + f64::from(dy))));
    }
    Ok(())
}

pub(super) fn draw(
    doc: &Document,
    [start_x, y, start_z]: [f32; 3],
    [end_x, _, end_z]: [f32; 3],
) -> Result<(Value, ObjectId), String> {
    let mut raw = doc.raw().clone();
    let rows = objects::array_mut(&mut raw, "wall_segments")?;
    let id = ObjectId::WallSegment(rows.len());
    rows.push(json!({"start":[start_x,start_z], "end":[end_x,end_z], "y":y, "thickness":WALL_DEFAULT_THICKNESS_M}));
    Ok((raw, id))
}

pub(in crate::editor) fn intersects_bounds(
    run: WallFrame,
    (left, right, near, far): (f32, f32, f32, f32),
) -> bool {
    use crate::engine::collision::WallAabb;
    run.footprint().solid(0.0, 1.0).overlaps_box(&WallAabb::new(
        left,
        near,
        right - left,
        far - near,
    ))
}

const fn axis_faces(axis: WallAxis) -> [&'static str; 4] {
    match axis {
        WallAxis::X => ["north", "south", "west", "east"],
        WallAxis::Z => ["east", "west", "north", "south"],
    }
}

fn map_faces(record: &mut Record, axis: WallAxis, to_directed: bool) -> Result<(), String> {
    for key in ["faces", "face_shine"] {
        let Some(fields) = record.get_mut(key).and_then(Value::as_object_mut) else {
            continue;
        };
        for (axis_key, segment_key) in axis_faces(axis)
            .into_iter()
            .zip(["left", "right", "start", "end"])
        {
            let (old, new) = if to_directed {
                (axis_key, segment_key)
            } else {
                (segment_key, axis_key)
            };
            if let Some(value) = fields.remove(old)
                && fields.insert(new.into(), value).is_some()
            {
                return Err(format!(
                    "Both {key}.{old} and {key}.{new} are set. Resolve the conflicting finishes first."
                ));
            }
        }
    }
    Ok(())
}

pub(in crate::editor) fn project_axis(doc: &Document, index: usize) -> Result<Value, String> {
    let axis = doc
        .level()
        .walls
        .get(index)
        .ok_or("Select an existing wall")?;
    let run = WallFrame::axis(axis);
    let mut record = doc
        .raw()
        .get("walls")
        .and_then(|rows| rows.get(index))
        .and_then(Value::as_object)
        .ok_or("Missing wall source")?
        .clone();
    for key in ["x", "z", "width", "depth", "openings"] {
        drop(record.remove(key));
    }
    map_faces(&mut record, axis.axis(), true)?;
    drop(record.insert("start".into(), json!(run.start.to_array())));
    drop(record.insert("end".into(), json!(run.end.to_array())));
    drop(record.insert("thickness".into(), json!(axis.thickness())));
    Ok(Value::Object(record))
}

pub(in crate::editor) fn axis_candidate(
    doc: &Document,
    index: usize,
    mut record: Value,
) -> Result<(Value, ObjectId), String> {
    use serde::Deserialize as _;
    let level = doc.level();
    let old = level.walls.get(index).ok_or("Wall no longer exists")?;
    let next = WallSegmentDef::deserialize(&record).map_err(|e| format!("Wall endpoints: {e}"))?;
    let run = next
        .frame()
        .ok_or("Use two distinct endpoints and a positive thickness")?;
    let original = WallFrame::axis(old);
    let [_, _, start, end] = axis_faces(old.axis());
    let directed_end_finish =
        [("start", start), ("end", end), ("top", "top")]
            .iter()
            .any(|(key, previous)| {
                next.faces
                    .get(*key)
                    .is_some_and(|finish| Some(finish) != old.faces.get(*previous))
                    || next
                        .face_shine
                        .get(*key)
                        .is_some_and(|shine| Some(shine) != old.face_shine.get(*previous))
            });
    let unchanged_extent = original.start == run.start
        && original.end == run.end
        && old.thickness().to_bits() == next.thickness.to_bits();
    let rectangular = (super::MIN_WALL_LENGTH_M..=super::MAX_WALL_LENGTH_M).contains(&run.length)
        && run.length > next.thickness
        && original.tangent == run.tangent;
    if !directed_end_finish && (unchanged_extent || rectangular) {
        let mut raw = keep_axis(doc, index, old, &next, run)?;
        let style = record.as_object_mut().ok_or("Invalid wall")?;
        map_faces(style, old.axis(), false)?;
        let target = objects::object_mut(&mut raw, ObjectId::Wall(index))?;
        for key in ["height", "material", "shine", "trim", "faces", "face_shine"] {
            if let Some(value) = style.remove(key) {
                drop(target.insert(key.into(), value));
            } else {
                drop(target.remove(key));
            }
        }
        return Ok((raw, ObjectId::Wall(index)));
    }
    check_conversion(level, old)?;
    let mut raw = doc.raw().clone();
    let walls = objects::array_mut(&mut raw, "walls")?;
    if index >= walls.len() {
        return Err("Wall no longer exists".into());
    }
    drop(walls.remove(index));
    let segments = objects::array_mut(&mut raw, "wall_segments")?;
    let id = ObjectId::WallSegment(segments.len());
    segments.push(record);
    Ok((raw, id))
}

fn keep_axis(
    doc: &Document,
    index: usize,
    old: &WallDef,
    next: &WallSegmentDef,
    run: WallFrame,
) -> Result<Value, String> {
    let original = WallFrame::axis(old);
    if original.start == run.start
        && original.end == run.end
        && old.y.to_bits() == next.y.to_bits()
        && old.thickness().to_bits() == next.thickness.to_bits()
    {
        return Ok(doc.raw().clone());
    }
    let mut pose = doc.transform(ObjectId::Wall(index))?;
    let offset = run.normal.abs();
    pose.position = [
        (-offset.x).mul_add(run.half_thickness, run.start.x),
        next.y,
        (-offset.y).mul_add(run.half_thickness, run.start.y),
    ];
    let (width, depth) = match old.axis() {
        WallAxis::X => (run.length, next.thickness),
        WallAxis::Z => (next.thickness, run.length),
    };
    pose.size = [width, next.height.unwrap_or(pose.size[1]), depth];
    super::edit_raw(doc.raw(), doc.level(), index, pose)
}

fn check_conversion(level: &LevelDef, wall: &WallDef) -> Result<(), String> {
    if !wall.openings.is_empty() {
        return Err("This wall has openings. Keep its axis or move the openings to another wall before turning it.".into());
    }
    if super::has_fittings(level, wall) {
        return Err("This wall carries a door, fixture, sign or raised prop. Move its fittings before changing its direction.".into());
    }
    Ok(())
}
