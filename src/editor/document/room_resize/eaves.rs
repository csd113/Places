//! Perimeter generation pins the height of a flat wall to its own storey.
//! Only a full-height run on one room boundary follows a changed eave.

use super::{LevelDef, ObjectId, RoomDef, Value, WallAxis, objects};
use crate::engine::level::{WALL_SLICE_EPS as EPS, WallDef};

pub(super) fn has_walls(level: &LevelDef, room: &RoomDef) -> bool {
    let (left, right, front, back) = room.bounds();
    level.walls.iter().any(|wall| {
        (wall.y - room.floor_y).abs() <= EPS
            && wall.x <= right + EPS
            && wall.x + wall.width >= left - EPS
            && wall.z <= back + EPS
            && wall.z + wall.depth >= front - EPS
    }) || level.wall_segments.iter().any(|wall| {
        (wall.y - room.floor_y).abs() <= EPS
            && wall.frame().is_some_and(|frame| {
                super::super::wall_edit::segment::intersects_bounds(frame, room.bounds())
            })
    })
}

fn on_edge(wall: &WallDef, room: &RoomDef) -> bool {
    let (left, right, front, back) = room.bounds();
    let (start, end, low, high, along, across) = match wall.axis() {
        WallAxis::X => (
            wall.x,
            wall.x + wall.width,
            wall.z,
            wall.z + wall.depth,
            (left, right),
            (front, back),
        ),
        WallAxis::Z => (
            wall.z,
            wall.z + wall.depth,
            wall.x,
            wall.x + wall.width,
            (front, back),
            (left, right),
        ),
    };
    start >= along.0 - EPS
        && end <= along.1 + EPS
        && <[f32; 2]>::from(across)
            .into_iter()
            .any(|edge| edge >= low - EPS && edge <= high + EPS)
}

fn shared(wall: &WallDef, other: &RoomDef) -> bool {
    let (left, right, front, back) = other.bounds();
    match wall.axis() {
        WallAxis::X => {
            wall.x < right - EPS
                && wall.x + wall.width > left + EPS
                && wall.z <= back + EPS
                && wall.z + wall.depth >= front - EPS
        }
        WallAxis::Z => {
            wall.z < back - EPS
                && wall.z + wall.depth > front + EPS
                && wall.x <= right + EPS
                && wall.x + wall.width >= left - EPS
        }
    }
}

pub(super) fn shared_by(
    level: &LevelDef,
    index: usize,
    old: &RoomDef,
    wall: &WallDef,
) -> Option<usize> {
    level.rooms.iter().enumerate().find_map(|(slot, room)| {
        (slot != index
            && room.floor_y < old.eave_y() - EPS
            && room.eave_y() > old.floor_y + EPS
            && shared(wall, room))
        .then_some(slot)
    })
}

pub(super) fn resize(
    raw: &mut Value,
    level: &LevelDef,
    index: usize,
    old: &RoomDef,
    new: &RoomDef,
) -> Result<(), String> {
    // A gabled perimeter already inherits the local ceiling. Switching back
    // to flat or open keeps that inheritance and any deliberate fixed walls.
    let follow_roof = new.ceiling.ridge_axis().is_some();
    if old.ceiling.ridge_axis().is_some()
        || (!follow_roof && old.height.to_bits() == new.height.to_bits())
    {
        return Ok(());
    }
    let surfaces = crate::engine::level::LevelSurfaces::new(level);
    for (i, wall) in level.walls.iter().enumerate() {
        if (wall.y - old.floor_y).abs() > EPS
            || wall.height.map(f32::to_bits) != Some(old.height.to_bits())
            || !on_edge(wall, old)
        {
            continue;
        }
        if let Some(other) = shared_by(level, index, old, wall) {
            return Err(format!(
                "Wall {} also touches Room{}. Set its height separately before changing the room height.",
                i.saturating_add(1),
                other.saturating_add(1)
            ));
        }
        let record = objects::object_mut(raw, ObjectId::Wall(i))?;
        if follow_roof {
            if surfaces
                .wall_ceiling_room(wall, wall.length() * 0.5)
                .is_none_or(|owner| !std::ptr::eq(owner, old))
            {
                return Err(format!(
                    "Wall {} has an ambiguous roof. Check its storey and set its height separately before changing the ceiling.",
                    i.saturating_add(1)
                ));
            }
            drop(record.remove("height"));
        } else {
            objects::set_number(record, "height", new.height);
        }
    }
    Ok(())
}
