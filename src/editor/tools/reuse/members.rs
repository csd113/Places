//! Select reuse members on the same storey as their authored carrier.
//! Floor-relative props and doors can sit in a room above the first XZ hit.
use super::{Document, LevelDef, RoomDef, array, inside, number};
use crate::engine::{
    level::{LevelSurfaces, WALL_SLICE_EPS as EPS},
    lighting::FixturePlacement,
};
use serde_json::{Map, Value};

mod capture;
pub(super) use capture::unsupported;

pub(super) fn check_structures(level: &LevelDef, room: &RoomDef) -> Result<(), String> {
    let (west, east, north, south) = room.bounds();
    let ceiling = room.ridge_y().unwrap_or_else(|| room.eave_y());
    let overlaps = |[x0, y0, z0]: [f32; 3], [x1, y1, z1]: [f32; 3]| {
        x1 > west + EPS
            && x0 < east - EPS
            && z1 > north + EPS
            && z0 < south - EPS
            && y1 > room.floor_y - EPS
            && y0 < ceiling - EPS
    };
    for item in &level.void_walls {
        let (min, max) = item.bounds();
        if overlaps(min, max) {
            return Err("A deck or void box intersects this room. Keep structural boxes outside a reusable room.".into());
        }
    }
    for lift in &level.elevators {
        let mut low = glam::Vec3::splat(f32::INFINITY);
        let mut high = glam::Vec3::splat(f32::NEG_INFINITY);
        for stop in lift.stops.iter().filter(|stop| stop.is_landing()) {
            for x in [-1.45, 1.45] {
                for z in [-0.32, 2.48] {
                    let corner = lift.point(x, stop.y, z);
                    low = low.min(corner);
                    high = high.max(corner);
                }
            }
        }
        high.y += crate::engine::elevator::HEIGHT;
        if overlaps(low.to_array(), high.to_array()) {
            return Err(format!(
                "Elevator {} intersects this room. Capture a room clear of the cabin and shaft.",
                lift.id
            ));
        }
    }
    Ok(())
}

/// Convert a floor-relative placement to the selected room's local height.
/// At the source XZ the runtime's first floor can be on a lower storey.
pub(super) fn localize(
    record: &mut Map<String, Value>,
    level: &LevelDef,
    room: &RoomDef,
) -> Result<(), String> {
    let coordinate = |key: &str| {
        record
            .get(key)
            .and_then(|value| serde::Deserialize::deserialize(value).ok())
            .unwrap_or(0.0)
    };
    let floor = LevelSurfaces::new(level)
        .floor_y_at(coordinate("x"), coordinate("z"))
        .ok_or("A prefab furnishing has no supporting room.")?;
    let offset = floor - room.floor_y;
    if offset != 0.0 {
        let y = record.get("y").and_then(Value::as_f64).unwrap_or_default();
        drop(record.insert("y".into(), Value::from(y + f64::from(offset))));
    }
    Ok(())
}

fn room_at_base(level: &LevelDef, x: f32, y: f32, z: f32) -> Option<usize> {
    level
        .rooms
        .iter()
        .enumerate()
        .filter(|(_, room)| room.contains(x, z) && room.floor_y <= y + EPS)
        .min_by(|(_, a), (_, b)| b.floor_y.total_cmp(&a.floor_y))
        .map(|(index, _)| index)
        .or_else(|| LevelSurfaces::new(level).room_index_at(x, z))
}

pub(super) fn prop_owner(doc: &Document, index: usize) -> Option<usize> {
    let level = doc.level();
    let prop = level.props.get(index)?;
    let base = LevelSurfaces::new(level).floor_y_at(prop.x, prop.z)?;
    // A seeded sink may put the visible base just below the upper floor.
    // Restore and re-seed against the same room that owns the saved pose.
    let offset = array(doc.raw(), "props")
        .get(index)
        .and_then(|record| record.pointer("/editor_variation/base"))
        .map_or(prop.y, |saved| number(saved, "y", prop.y));
    room_at_base(level, prop.x, base + offset, prop.z)
}

pub(super) fn room_indices(doc: &Document, index: usize, key: &str) -> Result<Vec<usize>, String> {
    let level = doc.level();
    let room = level
        .rooms
        .get(index)
        .ok_or("Selected room no longer exists")?;
    let surfaces = LevelSurfaces::new(level);
    let indices = match key {
        "props" => level
            .props
            .iter()
            .enumerate()
            .filter(|(i, prop)| inside(room, prop.x, prop.z) && prop_owner(doc, *i) == Some(index))
            .map(|(i, _)| i)
            .collect(),
        "doors" => level
            .doors
            .iter()
            .enumerate()
            .filter(|(_, door)| {
                inside(room, door.x, door.z)
                    && room_at_base(level, door.x, door.base_y(level), door.z) == Some(index)
            })
            .map(|(i, _)| i)
            .collect(),
        "ceiling_lights" => {
            let placement = FixturePlacement::new(level);
            level
                .ceiling_lights
                .iter()
                .enumerate()
                .filter(|(_, light)| {
                    inside(room, light.x, light.z)
                        && placement.room_index_at_height(
                            light.x,
                            placement.fixture_y_for(light),
                            light.z,
                        ) == Some(index)
                })
                .map(|(i, _)| i)
                .collect()
        }
        "wall_segments" => directed(level, index, room)?,
        "walls" => footprints(
            level,
            index,
            room,
            level
                .walls
                .iter()
                .map(|w| ((w.x, w.x + w.width, w.z, w.z + w.depth), w.y)),
        )?,
        "columns" => footprints(
            level,
            index,
            room,
            level
                .columns
                .iter()
                .map(|column| (column.bounds(), column.base_y(&surfaces))),
        )?,
        "pillars" => footprints(
            level,
            index,
            room,
            level.pillars.iter().map(|pillar| {
                (
                    (
                        pillar.x - pillar.radius,
                        pillar.x + pillar.radius,
                        pillar.z - pillar.radius,
                        pillar.z + pillar.radius,
                    ),
                    pillar.base_y(&surfaces),
                )
            }),
        )?,
        _ => return Err(format!("Unsupported room member type {key}")),
    };
    Ok(indices)
}

fn footprints(
    level: &LevelDef,
    index: usize,
    room: &RoomDef,
    records: impl Iterator<Item = ((f32, f32, f32, f32), f32)>,
) -> Result<Vec<usize>, String> {
    let (left, right, front, back) = room.bounds();
    let mut selected = Vec::new();
    for (i, ((x0, x1, z0, z1), y)) in records.enumerate() {
        if x0 >= right - EPS || x1 <= left + EPS || z0 >= back - EPS || z1 <= front + EPS {
            continue;
        }
        let x = f32::midpoint(x0.max(left), x1.min(right));
        let z = f32::midpoint(z0.max(front), z1.min(back));
        if room_at_base(level, x, y, z) != Some(index) {
            continue;
        }
        if !inside(room, x0, z0) || !inside(room, x1, z1) {
            return Err("A wall or pillar crosses the room boundary. Split or move it inside before capture.".into());
        }
        selected.push(i);
    }
    Ok(selected)
}

fn directed(level: &LevelDef, index: usize, room: &RoomDef) -> Result<Vec<usize>, String> {
    let surfaces = LevelSurfaces::new(level);
    let mut selected = Vec::new();
    for (i, segment) in level.wall_segments.iter().enumerate() {
        let slices = surfaces.segment_slices(segment);
        if !slices.iter().any(|slice| slice.room == Some(index)) {
            continue;
        }
        if slices.iter().any(|slice| slice.room != Some(index))
            || [segment.start, segment.end]
                .into_iter()
                .any(|[x, z]| !inside(room, x, z))
        {
            return Err(format!(
                "Directed wall {} spans rooms. Move both endpoints into one room before capture.",
                i.saturating_add(1)
            ));
        }
        selected.push(i);
    }
    Ok(selected)
}
