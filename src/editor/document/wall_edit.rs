//! Wall edits preserve world-space attachments and commit as one transaction.
use super::{Document, ObjectId, Transform, objects, persistence};
use crate::engine::level::{
    LevelDef, LevelSurfaces, OpeningShape, WallAxis, WallDef, WallOpeningDef,
};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::editor) enum WallSide {
    North,
    South,
    West,
    East,
}

impl WallSide {
    pub const fn length_faces(axis: WallAxis) -> [Self; 2] {
        match axis {
            WallAxis::X => [Self::North, Self::South],
            WallAxis::Z => [Self::West, Self::East],
        }
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::North => "north",
            Self::South => "south",
            Self::West => "west",
            Self::East => "east",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::North => "North",
            Self::South => "South",
            Self::West => "West",
            Self::East => "East",
        }
    }
}

pub(in crate::editor) fn broad_wall_face(
    wall: &WallDef,
    (origin, direction): (glam::Vec3, glam::Vec3),
) -> Result<(crate::engine::level::DecalSurface, f32, glam::Vec3), &'static str> {
    use crate::engine::level::DecalSurface;
    let (x, z) = wall.min_corner();
    let (face, yaw, distance) = match wall.axis() {
        WallAxis::X if direction.z > 0.0 => {
            (DecalSurface::WallNorth, 180.0, (z - origin.z) / direction.z)
        }
        WallAxis::X => (
            DecalSurface::WallSouth,
            0.0,
            (z + wall.depth.abs() - origin.z) / direction.z,
        ),
        WallAxis::Z if direction.x > 0.0 => {
            (DecalSurface::WallWest, 270.0, (x - origin.x) / direction.x)
        }
        WallAxis::Z => (
            DecalSurface::WallEast,
            90.0,
            (x + wall.width.abs() - origin.x) / direction.x,
        ),
    };
    if !(0.0..=500.0).contains(&distance) {
        return Err("Point at the broad face of the wall");
    }
    Ok((
        face,
        yaw,
        direction.mul_add(glam::Vec3::splat(distance), origin),
    ))
}

pub fn endpoints(wall: &WallDef) -> [[f32; 3]; 2] {
    let y = wall.y + 0.12;
    match wall.axis() {
        WallAxis::X => [
            [wall.x, y, wall.depth.mul_add(0.5, wall.z)],
            [wall.x + wall.width, y, wall.depth.mul_add(0.5, wall.z)],
        ],
        WallAxis::Z => [
            [wall.width.mul_add(0.5, wall.x), y, wall.z],
            [wall.width.mul_add(0.5, wall.x), y, wall.z + wall.depth],
        ],
    }
}
fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.015
}
fn attached(wall: &WallDef, x: f32, z: f32) -> bool {
    x >= wall.x - 0.2
        && x <= wall.x + wall.width + 0.2
        && z >= wall.z - 0.2
        && z <= wall.z + wall.depth + 0.2
}
fn conflict(level: &LevelDef, wall: &WallDef, skip: Option<usize>) -> Result<(), String> {
    for (i, other) in level.walls.iter().enumerate() {
        if Some(i) == skip
            || wall.y >= other.y + other.height.unwrap_or(3.0) - 0.01
            || other.y >= wall.y + wall.height.unwrap_or(3.0) - 0.01
        {
            continue;
        }
        let overlap_x = (wall.x + wall.width).min(other.x + other.width) - wall.x.max(other.x);
        let overlap_z = (wall.z + wall.depth).min(other.z + other.depth) - wall.z.max(other.z);
        if overlap_x > 0.015 && overlap_z > 0.015 {
            let junction = wall.axis() != other.axis()
                && (overlap_x <= wall.thickness().max(other.thickness()) + 0.015
                    && overlap_z <= wall.thickness().max(other.thickness()) + 0.015);
            if !junction {
                return Err(format!(
                    "Wall overlaps Wall {}. Snap to an endpoint or move it clear.",
                    i.saturating_add(1)
                ));
            }
        }
    }
    Ok(())
}
#[derive(Clone, Copy)]
pub(in crate::editor) enum DoorwayTarget {
    WallFace(f32),
    Aperture { index: usize, offset: f32 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::editor) enum DoorwayPlacement {
    Rectangular,
    Arched(OpeningShape),
    WithLeaf,
    StyledLeaf(crate::engine::level::DoorKind),
}

impl DoorwayPlacement {
    const fn has_leaf(self) -> bool {
        matches!(self, Self::WithLeaf | Self::StyledLeaf(_))
    }
}

/// Reuses the native numeric field sheet with an exact world coordinate.
pub(in crate::editor) const SPLIT_FIELD: usize = 25;

impl Document {
    /// Splits a wall without moving its world-space fittings or changing its
    /// materials. Separate records allow different side finishes along a run.
    pub(in crate::editor) fn wall_split_candidate(
        &self,
        index: usize,
        coordinate: f32,
    ) -> Result<(Value, ObjectId), String> {
        let wall = self.level().walls.get(index).ok_or("Select a wall")?;
        if wall.width <= 0.0 || wall.depth <= 0.0 || !coordinate.is_finite() {
            return Err("Split requires positive wall extents and a finite coordinate".into());
        }
        let (axis, origin_key, extent_key, origin) = match wall.axis() {
            WallAxis::X => (WallAxis::X, "x", "width", wall.x),
            WallAxis::Z => (WallAxis::Z, "z", "depth", wall.z),
        };
        let distance = coordinate - origin;
        let length = wall.length();
        let minimum = 0.5_f32.max(wall.thickness() + 0.02);
        if distance < minimum || length - distance < minimum {
            return Err(
                "Keep both wall pieces at least 0.50 m long and longer than their thickness".into(),
            );
        }
        if wall.openings.iter().any(|opening| {
            let trim = opening
                .surround
                .as_ref()
                .map_or(0.0, |s| s.width + s.trim_width);
            (opening.offset - trim - 0.015..=opening.end() + trim + 0.015).contains(&distance)
        }) {
            return Err("Split a clear solid span, away from an opening or its trim".into());
        }
        let mut raw = self.raw().clone();
        let record = objects::object_mut(&mut raw, ObjectId::Wall(index))?;
        let mut far = record.clone();
        drop(record.insert(extent_key.into(), json!(distance)));
        drop(far.insert(origin_key.into(), json!(coordinate)));
        drop(far.insert(extent_key.into(), json!(length - distance)));
        if let Some(raw_openings) = record.remove("openings") {
            let entries = raw_openings.as_array().ok_or("Invalid openings")?;
            let (mut near_openings, mut far_openings) = (Vec::new(), Vec::new());
            for raw_entry in entries {
                let mut entry = raw_entry.clone();
                let offset = entry
                    .get("offset")
                    .and_then(Value::as_f64)
                    .ok_or("Missing opening offset")?;
                if offset < f64::from(distance) {
                    near_openings.push(entry);
                } else {
                    drop(
                        entry
                            .as_object_mut()
                            .ok_or("Invalid opening")?
                            .insert("offset".into(), json!(offset - f64::from(distance))),
                    );
                    far_openings.push(entry);
                }
            }
            drop(record.insert("openings".into(), json!(near_openings)));
            drop(far.insert("openings".into(), json!(far_openings)));
        }
        let records = objects::array_mut(&mut raw, "walls")?;
        let far_index = records.len();
        records.push(Value::Object(far));
        let (checked, _) = persistence::validate_raw(&raw, self.level_id())?;
        if ![index, far_index].iter().all(|i| {
            checked
                .walls
                .get(*i)
                .is_some_and(|part| part.axis() == axis)
        }) {
            return Err("A wall piece would change orientation".into());
        }
        Ok((raw, ObjectId::Wall(far_index)))
    }

    pub(in crate::editor) fn set_wall_side_material(
        &mut self,
        index: usize,
        side: WallSide,
        material: Option<&str>,
    ) -> Result<bool, String> {
        let wall = self.level().walls.get(index).ok_or("Select a wall")?;
        if !WallSide::length_faces(wall.axis()).contains(&side) {
            return Err("Wall orientation changed. Select one of its two length faces.".into());
        }
        if wall.faces.get(side.key()).map(String::as_str) == material {
            return Ok(false);
        }
        let mut raw = self.raw().clone();
        let record = objects::object_mut(&mut raw, ObjectId::Wall(index))?;
        let faces = record
            .entry("faces")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or("Invalid wall face materials")?;
        if let Some(material_id) = material {
            drop(faces.insert(side.key().into(), json!(material_id)));
        } else {
            drop(faces.remove(side.key()));
            if faces.is_empty() {
                drop(record.remove("faces"));
            }
        }
        self.accept_edit(raw)?;
        Ok(true)
    }

    pub(crate) fn wall_segment_candidate(
        &self,
        start: [f32; 3],
        end: [f32; 3],
    ) -> Result<(Value, ObjectId), String> {
        if start.into_iter().chain(end).any(|v| !v.is_finite()) {
            return Err("Wall points must be finite".into());
        }
        let dx = (end[0] - start[0]).abs();
        let dz = (end[2] - start[2]).abs();
        if dx.max(dz) < 0.5 {
            return Err("Click an endpoint at least 0.50m from the start".into());
        }
        if dx.max(dz) > 100.0 {
            return Err("Wall segments are limited to 100m".into());
        }
        let along_x = dx >= dz;
        let x = if along_x {
            start[0].min(end[0])
        } else {
            start[0] - 0.1
        };
        let z = if along_x {
            start[2] - 0.1
        } else {
            start[2].min(end[2])
        };
        let floor = start[1];
        let mid = [
            f32::midpoint(start[0], end[0]),
            f32::midpoint(start[2], end[2]),
        ];
        let _room = self
            .level()
            .rooms
            .iter()
            .find(|r| {
                let (left, right, front, back) = r.bounds();
                mid[0] >= left
                    && mid[0] <= right
                    && mid[1] >= front
                    && mid[1] <= back
                    && near(r.floor_y, floor)
                    && start[0] >= left - 0.01
                    && start[0] <= right + 0.01
                    && end[0] >= left - 0.01
                    && end[0] <= right + 0.01
                    && start[2] >= front - 0.01
                    && start[2] <= back + 0.01
                    && end[2] >= front - 0.01
                    && end[2] <= back + 0.01
            })
            .ok_or("Keep the wall on the same room floor; create or extend the room first")?;
        let mut raw = self.raw().clone();
        let records = objects::array_mut(&mut raw, "walls")?;
        let id = ObjectId::Wall(records.len());
        records.push(json!({"x":x,"z":z,"y":floor,"width":if along_x {dx}else{0.2},"depth":if along_x {0.2}else{dz}}));
        let (level, _) = persistence::validate_raw(&raw, self.level_id())?;
        conflict(
            self.level(),
            level.walls.last().ok_or("Missing wall")?,
            None,
        )?;
        Ok((raw, id))
    }

    pub(crate) fn wall_edit_preview(
        &self,
        index: usize,
        pose: Transform,
    ) -> Result<(Value, LevelDef), String> {
        self.validated_preview(edit_raw(self.raw(), self.level(), index, pose)?)
    }

    pub(in crate::editor) fn doorway_candidate(
        &self,
        index: usize,
        target: DoorwayTarget,
        placement: DoorwayPlacement,
    ) -> Result<(Value, ObjectId), String> {
        let wall = self
            .level()
            .walls
            .get(index)
            .ok_or("Click a wall to place a doorway")?;
        let mut raw = self.raw().clone();
        let at = match target {
            DoorwayTarget::WallFace(offset) | DoorwayTarget::Aperture { offset, index: _ } => {
                offset
            }
        };
        let contains_offset =
            |opening: &WallOpeningDef| (opening.offset..=opening.end()).contains(&at);
        if wall
            .openings
            .iter()
            .any(|opening| contains_offset(opening) && opening.glass.is_some())
        {
            return Err("This opening contains glazing. Remove or reconfigure its pane before fitting a door.".into());
        }
        if placement.has_leaf()
            && wall
                .openings
                .iter()
                .any(|opening| contains_offset(opening) && opening.shape.is_arch())
        {
            return Err("Choose a rectangular doorway to fit a door leaf.".into());
        }
        let can_fit = |opening: &WallOpeningDef| opening.reaches_floor() && opening.is_door();
        let existing = match target {
            DoorwayTarget::WallFace(_) => wall
                .openings
                .iter()
                .find(|opening| contains_offset(opening) && can_fit(opening)),
            DoorwayTarget::Aperture {
                index: aperture_index,
                offset: _,
            } => wall
                .openings
                .get(aperture_index)
                .filter(|opening| contains_offset(opening) && can_fit(opening)),
        };
        if let Some(opening) = existing
            && !placement.has_leaf()
        {
            return Err(if opening.shape.is_arch() {
                "This wall already has an arched opening here. Choose a clear part of the wall."
            } else {
                "This wall already has a doorway here. Choose Add Door to fit a functional leaf."
            }
            .into());
        }
        let opening = if let Some(o) = existing {
            [o.offset, o.width, o.height]
        } else {
            if matches!(
                target,
                DoorwayTarget::Aperture {
                    index: _,
                    offset: _
                }
            ) {
                return Err("Choose a floor-level door or passage, or a clear wall face".into());
            }
            append_doorway(
                &mut raw,
                self.level(),
                wall,
                ObjectId::Wall(index),
                at,
                placement,
            )?
        };
        let id = if placement.has_leaf() {
            let id = fit_door(&mut raw, self.level(), wall, opening)?;
            if let DoorwayPlacement::StyledLeaf(style) = placement {
                drop(objects::object_mut(&mut raw, id)?.insert("kind".into(), json!(style)));
            }
            id
        } else {
            ObjectId::Wall(index)
        };
        let _validated = persistence::validate_raw(&raw, self.level_id())?;
        Ok((raw, id))
    }
}

fn append_doorway(
    raw: &mut Value,
    level: &LevelDef,
    wall: &WallDef,
    id: ObjectId,
    at: f32,
    placement: DoorwayPlacement,
) -> Result<[f32; 3], String> {
    let height = wall
        .height
        .unwrap_or_else(|| LevelSurfaces::new(level).clear_ceiling_height_along(wall, at));
    let shape = match placement {
        DoorwayPlacement::Arched(shape) => shape,
        DoorwayPlacement::Rectangular
        | DoorwayPlacement::WithLeaf
        | DoorwayPlacement::StyledLeaf(_) => OpeningShape::Rectangle,
    };
    let (width, min_length): (f32, f32) = match shape {
        OpeningShape::FloorArch => (2.4, 2.6),
        OpeningShape::Arch => (1.6, 1.8),
        OpeningShape::Rectangle => (1.0, 1.2),
    };
    if wall.length() < min_length || height < 2.25 {
        return Err(format!(
            "This opening needs a wall at least {min_length:.2}m long and 2.25m high"
        ));
    }
    let offset = width
        .mul_add(-0.5, at)
        .clamp(0.1, (wall.length() - (width + 0.1)).max(0.1));
    if wall
        .openings
        .iter()
        .any(|o| offset < o.end() + 0.05 && offset + width > o.offset - 0.05)
    {
        return Err(
            "Doorway conflicts with another opening. Choose a clear part of the wall.".into(),
        );
    }
    let r = objects::object_mut(raw, id)?;
    let entries = r
        .entry("openings")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or("Invalid openings")?;
    let mut opening =
        json!({"kind":"door","offset":offset,"width":width,"height":2.2_f32,"sill":0.0_f32});
    if shape.is_arch() {
        drop(
            opening
                .as_object_mut()
                .ok_or("Invalid opening record")?
                .insert("shape".into(), json!(shape)),
        );
    }
    entries.push(opening);
    Ok([offset, width, 2.2])
}

fn move_fittings(
    raw: &mut Value,
    level: &LevelDef,
    old: &WallDef,
    proposed: &WallDef,
    resized: bool,
    delta: [f32; 3],
) -> Result<(), String> {
    let surfaces = LevelSurfaces::new(level);
    for (i, door) in level.doors.iter().enumerate() {
        let base = surfaces.floor_y_at(door.x, door.z).unwrap_or(0.0) + door.y;
        if attached(old, door.x, door.z)
            && base >= old.y - 0.05
            && base < old.y + old.height.unwrap_or(3.0)
        {
            if resized {
                if !attached(proposed, door.x, door.z) {
                    return Err("Resize would detach a door; move it first".into());
                }
            } else {
                let door_record = objects::object_mut(raw, ObjectId::Door(i))?;
                drop(door_record.insert("x".into(), json!(door.x + delta[0])));
                drop(door_record.insert("z".into(), json!(door.z + delta[2])));
                let new_floor = surfaces
                    .floor_y_at(door.x + delta[0], door.z + delta[2])
                    .ok_or("Move would leave a door outside a room")?;
                drop(door_record.insert("y".into(), json!(base + delta[1] - new_floor)));
            }
        }
    }
    for prop in &level.props {
        if prop.physics.is_none()
            && prop.y > 0.2
            && attached(old, prop.x, prop.z)
            && delta.iter().any(|d| d.abs() > 0.001)
        {
            return Err(format!(
                "Fixed elevated prop {} may be wall mounted. Move or review it first.",
                prop.id.as_ref().unwrap_or(&prop.model)
            ));
        }
    }
    for (i, light) in level.ceiling_lights.iter().enumerate() {
        if light.mount == crate::engine::level::LightMount::Wall
            && attached(old, light.x, light.z)
            && light
                .y
                .is_some_and(|y| y >= old.y && y < old.y + old.height.unwrap_or(3.0))
        {
            if resized && !attached(proposed, light.x, light.z) {
                return Err("Resize would detach a wall light; move it first".into());
            }
            if !resized {
                let r = objects::object_mut(raw, ObjectId::Light(i))?;
                drop(r.insert("x".into(), json!(light.x + delta[0])));
                drop(r.insert("z".into(), json!(light.z + delta[2])));
                drop(r.insert("y".into(), json!(light.y.unwrap_or(old.y) + delta[1])));
            }
        }
    }
    for (i, decal) in level.decals.iter().enumerate() {
        if attached(old, decal.x, decal.z)
            && decal.surface.normal()[1].abs() < 0.5
            && decal.y >= old.y
            && decal.y < old.y + old.height.unwrap_or(3.0)
        {
            if resized && !attached(proposed, decal.x, decal.z) {
                return Err("Resize would detach a decal; move it first".into());
            }
            if !resized {
                let r = raw
                    .get_mut("decals")
                    .and_then(Value::as_array_mut)
                    .and_then(|r| r.get_mut(i))
                    .and_then(Value::as_object_mut)
                    .ok_or("Missing decal")?;
                for (k, v) in [
                    ("x", decal.x + delta[0]),
                    ("y", decal.y + delta[1]),
                    ("z", decal.z + delta[2]),
                ] {
                    drop(r.insert(k.into(), json!(v)));
                }
            }
        }
    }
    Ok(())
}

fn has_fittings(level: &LevelDef, old: &WallDef) -> bool {
    !old.openings.is_empty()
        || level.doors.iter().any(|d| attached(old, d.x, d.z))
        || level
            .ceiling_lights
            .iter()
            .any(|l| l.mount == crate::engine::level::LightMount::Wall && attached(old, l.x, l.z))
        || level
            .decals
            .iter()
            .any(|d| d.surface.normal()[1].abs() < 0.5 && attached(old, d.x, d.z))
        || level
            .props
            .iter()
            .any(|p| p.y > 0.2 && attached(old, p.x, p.z))
}

fn fit_door(
    raw: &mut Value,
    level: &LevelDef,
    wall: &WallDef,
    [offset, width, opening_height]: [f32; 3],
) -> Result<ObjectId, String> {
    if width < 0.65 || opening_height < 1.9 {
        return Err("This opening is too small for a functional door".into());
    }
    let (x, z, yaw) = match wall.axis() {
        WallAxis::X => (
            wall.x + offset + 0.04,
            f32::mul_add(wall.depth, 0.5, wall.z),
            0.0,
        ),
        WallAxis::Z => (
            f32::mul_add(wall.width, 0.5, wall.x),
            wall.z + offset + width - 0.04,
            90.0,
        ),
    };
    if level
        .doors
        .iter()
        .any(|d| (d.x - x).abs() < 0.2 && (d.z - z).abs() < 0.2)
    {
        return Err("A functional door is already fitted here".into());
    }
    let floor = LevelSurfaces::new(level)
        .floor_y_at(x, z)
        .ok_or("Door hinge needs a room floor")?;
    let id = objects::add(raw, level, super::ObjectKind::Door, [x, 0.0, z], None)?;
    let r = objects::object_mut(raw, id)?;
    for (key, value) in [
        ("rotation_degrees", yaw),
        ("width", width - 0.08),
        ("height", opening_height - 0.05),
        ("y", wall.y - floor),
    ] {
        drop(r.insert(key.into(), json!(value)));
    }
    drop(r.insert("bidirectional".into(), json!(true)));
    Ok(id)
}

/// Shared validated wall candidate used by Safety corrections.
pub fn edit_candidate(
    source: &Value,
    level: &LevelDef,
    index: usize,
    pose: Transform,
) -> Result<Value, String> {
    let raw = edit_raw(source, level, index, pose)?;
    let _validated = persistence::validate_raw(&raw, &level.id)?;
    Ok(raw)
}

/// Shared attachment-preserving wall candidate used by direct edits and Safety.
pub(super) fn edit_raw(
    source: &Value,
    level: &LevelDef,
    index: usize,
    pose: Transform,
) -> Result<Value, String> {
    let old = level.walls.get(index).ok_or("Wall no longer exists")?;
    let mut raw = source.clone();
    objects::set_transform(&mut raw, level, ObjectId::Wall(index), pose)?;
    let new: WallDef = serde_json::from_value(
        raw.get("walls")
            .and_then(|a| a.get(index))
            .ok_or("Missing wall")?
            .clone(),
    )
    .map_err(|e| e.to_string())?;
    let delta = [new.x - old.x, new.y - old.y, new.z - old.z];
    let resized = (old.width - new.width).abs() > 0.0001 || (old.depth - new.depth).abs() > 0.0001;
    if old.axis() != new.axis() {
        let fitted = has_fittings(level, old);
        if fitted {
            return Err(
                "Walls with fittings keep their axis. Draw a new segment to turn a corner.".into(),
            );
        }
        conflict(level, &new, Some(index))?;
        return Ok(raw);
    }
    let origin_shift = if old.axis() == WallAxis::X {
        delta[0]
    } else {
        delta[2]
    };
    let perpendicular = if old.axis() == WallAxis::X {
        delta[2]
    } else {
        delta[0]
    };
    if resized && (perpendicular.abs() > 0.001 || delta[1].abs() > 0.001) {
        return Err("Resize the length or move the wall in separate steps".into());
    }
    let mut proposed = old.clone();
    proposed.x = new.x;
    proposed.y = new.y;
    proposed.z = new.z;
    proposed.width = new.width;
    proposed.depth = new.depth;
    proposed.height = new.height;
    if proposed.length() < 0.5 {
        return Err("Keep at least 0.50m of wall".into());
    }
    let new_length = proposed.length();
    for opening in &mut proposed.openings {
        if resized {
            opening.offset -= origin_shift;
        }
        if opening.offset < 0.0 || opening.end() > new_length {
            return Err("Resize would cut through an opening. Move the doorway or use the opposite endpoint.".into());
        }
    }
    // Keep existing junctions closed. Unconnected partitions remain freely movable.
    let old_ends = endpoints(old);
    let new_ends = endpoints(&proposed);
    for (i, other) in level.walls.iter().enumerate() {
        if i == index || !near(old.y, other.y) {
            continue;
        }
        for (before, after) in old_ends.iter().zip(new_ends) {
            if attached(other, before[0], before[2]) && !attached(other, after[0], after[2]) {
                return Err(format!(
                    "This endpoint joins Wall {}. Resize the room edge to move a connected perimeter, or drag the free endpoint.",
                    i.saturating_add(1)
                ));
            }
        }
    }
    conflict(level, &proposed, Some(index))?;
    let record = objects::object_mut(&mut raw, ObjectId::Wall(index))?;
    if resized {
        for opening in record
            .get_mut("openings")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let offset = opening
                .get("offset")
                .and_then(Value::as_f64)
                .ok_or("Missing opening offset")?;
            drop(
                opening
                    .as_object_mut()
                    .ok_or("Invalid opening")?
                    .insert("offset".into(), json!(offset - f64::from(origin_shift))),
            );
        }
    }
    move_fittings(&mut raw, level, old, &proposed, resized, delta)?;
    Ok(raw)
}
