//! Room edges keep their opposite edge and world-space contents fixed. Related
//! perimeter walls/door leaves follow the moved edge in the same transaction.
mod eaves;

use super::{Document, ObjectId, objects};
use crate::engine::assets::AssetCatalog;
use crate::engine::level::{LevelDef, RoomDef, WALL_SLICE_EPS as EPS, WallAxis, WallDef};
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    West,
    East,
    North,
    South,
}
impl Edge {
    pub(crate) const ALL: [Self; 4] = [Self::West, Self::East, Self::North, Self::South];
    pub(in crate::editor) fn from_field(field: usize) -> Option<Self> {
        Self::ALL.get(field.checked_sub(20)?).copied()
    }
    pub(in crate::editor) const fn prompt(self) -> &'static str {
        match self {
            Self::West => "West edge X change (m, + east)",
            Self::East => "East edge X change (m, + east)",
            Self::North => "North edge Z change (m, + south)",
            Self::South => "South edge Z change (m, + south)",
        }
    }
    pub(in crate::editor) const fn target(self) -> &'static str {
        match self {
            Self::West => "edge-west",
            Self::East => "edge-east",
            Self::North => "edge-north",
            Self::South => "edge-south",
        }
    }
    pub(crate) const fn axis(self) -> usize {
        match self {
            Self::West | Self::East => 0,
            Self::North | Self::South => 2,
        }
    }
    const fn coordinate(self) -> &'static str {
        match self {
            Self::West | Self::East => "x",
            Self::North | Self::South => "z",
        }
    }
    const fn wall_axis(self) -> WallAxis {
        match self {
            Self::West | Self::East => WallAxis::Z,
            Self::North | Self::South => WallAxis::X,
        }
    }
    fn span(self, room: &RoomDef) -> (f32, f32) {
        match self.wall_axis() {
            WallAxis::X => (room.x, room.x + room.width),
            WallAxis::Z => (room.z, room.z + room.depth),
        }
    }
    pub(crate) const fn negative(self) -> bool {
        matches!(self, Self::West | Self::North)
    }
    fn plane(self, room: &RoomDef) -> f32 {
        match self {
            Self::West => room.x,
            Self::East => room.x + room.width,
            Self::North => room.z,
            Self::South => room.z + room.depth,
        }
    }
    pub(crate) fn handle(self, room: &RoomDef) -> [f32; 3] {
        let (left, right, near, far) = room.bounds();
        let y = room.floor_y + 0.12;
        match self {
            Self::West => [left, y, f32::midpoint(near, far)],
            Self::East => [right, y, f32::midpoint(near, far)],
            Self::North => [f32::midpoint(left, right), y, near],
            Self::South => [f32::midpoint(left, right), y, far],
        }
    }
}
fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.011
}
fn inside(room: &RoomDef, x: f32, z: f32) -> bool {
    let (left, right, front, back) = room.bounds();
    x >= left - 0.011 && x <= right + 0.011 && z >= front - 0.011 && z <= back + 0.011
}
impl Document {
    pub(in crate::editor) fn room_edge_raw(
        &self,
        id: ObjectId,
        edge: Edge,
        delta: f32,
    ) -> Result<Value, String> {
        let ObjectId::Room(index) = id else {
            return Err("Select a room to resize".into());
        };
        let old = self
            .level()
            .rooms
            .get(index)
            .ok_or("Room no longer exists")?;
        if !delta.is_finite() || delta.abs() > 100.0 {
            return Err("Resize distance must be finite and within 100m".into());
        }
        let mut new = old.clone();
        match edge {
            Edge::West => {
                new.x += delta;
                new.width -= delta;
            }
            Edge::East => new.width += delta,
            Edge::North => {
                new.z += delta;
                new.depth -= delta;
            }
            Edge::South => new.depth += delta,
        }
        if [new.x, new.z, new.width, new.depth].map(f32::to_bits)
            == [old.x, old.z, old.width, old.depth].map(f32::to_bits)
        {
            return Ok(self.raw().clone());
        }
        check_destination(self.level(), index, &new)?;
        let mut raw = self.raw().clone();
        let mut pose = self.transform(id)?;
        pose.position = [new.x, new.floor_y, new.z];
        pose.size = [new.width, new.height, new.depth];
        objects::set_transform(&mut raw, self.level(), id, pose)?;
        self.resize_shell(&mut raw, index, old, &new, &[(edge, delta)])?;
        Ok(raw)
    }

    /// Inspector edits, complete transforms and the room/ceiling forms have
    /// already written the proposed room into this single, uncommitted tree.
    /// Translation carries the contents. Resizing keeps their local positions
    /// and measures width/depth from the west/north corner.
    pub(in crate::editor) fn fit_room_record(
        &self,
        raw: &mut Value,
        index: usize,
        catalog: Option<&AssetCatalog>,
        rotation: f32,
    ) -> Result<(), String> {
        let old = self
            .level()
            .rooms
            .get(index)
            .ok_or("Room no longer exists")?;
        let record = raw
            .get("rooms")
            .and_then(|rooms| rooms.get(index))
            .ok_or("Missing room")?;
        let mut new =
            RoomDef::deserialize(record).map_err(|error| format!("Invalid room: {error}"))?;
        let delta = [new.x - old.x, new.floor_y - old.floor_y, new.z - old.z];
        let width = new.width - old.width;
        let depth = new.depth - old.depth;
        let moved = delta.iter().any(|distance| *distance != 0.0);
        if !moved
            && width == 0.0
            && depth == 0.0
            && new.height.to_bits() == old.height.to_bits()
            && new.ceiling == old.ceiling
        {
            return Ok(());
        }
        if rotation.rem_euclid(360.0) > 0.0001 && eaves::has_walls(self.level(), old) {
            return Err("Rotating this room would detach its walls. Set width and depth with yaw 0, or edit the walls separately.".into());
        }
        check_destination(self.level(), index, &new)?;
        if moved {
            self.move_room_records(raw, index, delta, catalog)?;
            // Check the original occupants against the resized footprint in
            // their original coordinate system. Only the final pose is tested
            // against other rooms, never an intermediate position or size.
            new.x = old.x;
            new.z = old.z;
            new.floor_y = old.floor_y;
        }
        self.resize_shell(
            raw,
            index,
            old,
            &new,
            &[(Edge::East, width), (Edge::South, depth)],
        )
    }

    fn resize_shell(
        &self,
        raw: &mut Value,
        index: usize,
        old: &RoomDef,
        new: &RoomDef,
        edges: &[(Edge, f32)],
    ) -> Result<(), String> {
        check_support(self.raw(), self.level(), old, new)?;
        for &(edge, delta) in edges {
            if delta != 0.0 {
                check_shared_edge(self.level(), index, old, edge)?;
                resize_walls(raw, self.level(), index, old, edge, delta)?;
            }
        }
        if new.width < old.width || new.depth < old.depth {
            check_light_support(raw, self.level(), index, old, new)?;
        }
        eaves::resize(raw, self.level(), index, old, new)
    }
}

pub(in crate::editor) fn check_destination(
    level: &LevelDef,
    index: usize,
    new: &RoomDef,
) -> Result<(), String> {
    if new.width < 0.5 || new.depth < 0.5 {
        return Err("A room must retain at least 0.50m width and depth".into());
    }
    let (a, b, c, d) = new.bounds();
    for (other_index, other) in level.rooms.iter().enumerate() {
        let (oa, ob, oc, od) = other.bounds();
        let (left, right, front, back) = (a.max(oa), b.min(ob), c.max(oc), d.min(od));
        if other_index == index || right - left <= 0.01 || back - front <= 0.01 {
            continue;
        }
        // A gable peaks at its ridge, or at the closest point in the
        // overlapping footprint when the other storey ends before the ridge.
        let top = |room: &RoomDef| {
            let (x0, x1, z0, z1) = room.bounds();
            room.ceiling_y_at(
                f32::midpoint(x0, x1).clamp(left, right),
                f32::midpoint(z0, z1).clamp(front, back),
            )
        };
        if other.floor_y < top(new) - 0.01 && top(other) > new.floor_y + 0.01 {
            return Err(format!(
                "Room would overlap Room{}. Adjust the footprint, floor elevation or roof height.",
                other_index.saturating_add(1)
            ));
        }
    }
    Ok(())
}

fn check_shared_edge(
    level: &LevelDef,
    index: usize,
    old: &RoomDef,
    edge: Edge,
) -> Result<(), String> {
    let (a, b, c, d) = old.bounds();
    let at = edge.plane(old);
    for (other_index, other) in level.rooms.iter().enumerate() {
        if other_index == index
            || other.floor_y >= old.eave_y() - 0.01
            || other.eave_y() <= old.floor_y + 0.01
        {
            continue;
        }
        let (oa, ob, oc, od) = other.bounds();
        let shared = if edge.axis() == 0 {
            (near(oa, at) || near(ob, at)) && oc < d && od > c
        } else {
            (near(oc, at) || near(od, at)) && oa < b && ob > a
        };
        if shared {
            return Err(format!(
                "The {edge:?} edge joins Room{}. Use Room shape to resize an outer edge.",
                other_index.saturating_add(1)
            ));
        }
    }
    Ok(())
}

fn check_support(
    raw: &Value,
    level: &LevelDef,
    old: &RoomDef,
    new: &RoomDef,
) -> Result<(), String> {
    // Expansion leaves all content in world coordinates. A shrink must not
    // strand any supported instance, modifier, route, or local floor override.
    if new.width >= old.width && new.depth >= old.depth {
        return Ok(());
    }
    for prop in &level.props {
        if inside(old, prop.x, prop.z) {
            let size = prop
                .size
                .unwrap_or(crate::engine::level::PROP_FALLBACK_SIZE);
            let bounds = prop.placement_bounds(old.floor_y, size);
            if !inside(new, bounds.min[0], bounds.min[2])
                || !inside(new, bounds.max[0], bounds.max[2])
            {
                return Err(format!(
                    "Shrink would remove support from {}. Move it first.",
                    prop.id.as_ref().unwrap_or(&prop.model)
                ));
            }
        }
    }
    if inside(old, level.spawn.x, level.spawn.z) && !inside(new, level.spawn.x, level.spawn.z) {
        return Err("Shrink would remove the player spawn's support".into());
    }
    if let Some(teams) = &level.prop_hunt
        && teams
            .props
            .iter()
            .chain(&teams.hunters)
            .any(|start| inside(old, start.x, start.z) && !inside(new, start.x, start.z))
    {
        return Err("Move the Prop Hunt start inside the new footprint before shrinking.".into());
    }
    for key in [
        "ramps",
        "stairs",
        "floor_regions",
        "floor_patches",
        "water",
        "volumes",
        "spawn_points",
        "fog_regions",
        "ground_fog",
        "routes",
        "guardrails",
        "half_walls",
        "columns",
        "archways",
        "thresholds",
        "baseboards",
        "arc_walls",
        "pillars",
    ] {
        if raw
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|records| {
                records
                    .iter()
                    .any(|record| intersects_removed(record, old, new))
            })
        {
            return Err(format!(
                "Shrinking requires reviewing {key}; expansion keeps their world coordinates intact."
            ));
        }
    }
    Ok(())
}

// A wall fixture can move with its host. Check its final position, including
// an origin change in the same transform, before refusing a shrink.
fn check_light_support(
    raw: &Value,
    level: &LevelDef,
    index: usize,
    old: &RoomDef,
    new: &RoomDef,
) -> Result<(), String> {
    let room = raw
        .get("rooms")
        .and_then(|v| v.get(index))
        .ok_or("Missing room")?;
    let coordinate =
        |record: &Value, name: &str| record.get(name).and_then(Value::as_f64).unwrap_or_default();
    let left = coordinate(room, "x");
    let front = coordinate(room, "z");
    for (i, light) in level.ceiling_lights.iter().enumerate() {
        if !inside(old, light.x, light.z) {
            continue;
        }
        let record = raw
            .get("ceiling_lights")
            .and_then(|v| v.get(i))
            .ok_or("Missing fixture")?;
        let x = coordinate(record, "x") - left;
        let z = coordinate(record, "z") - front;
        if x < -0.011_f64
            || x > f64::from(new.width) + 0.011_f64
            || z < -0.011_f64
            || z > f64::from(new.depth) + 0.011_f64
        {
            return Err(format!(
                "Shrink would leave light {} outside its room. Move the fixture first.",
                i.saturating_add(1)
            ));
        }
    }
    Ok(())
}

fn move_edge_hosts<'a>(
    raw: &mut Value,
    level: &'a LevelDef,
    owner: usize,
    room: &RoomDef,
    edge: Edge,
    delta: f32,
) -> Result<Vec<&'a WallDef>, String> {
    let at = edge.plane(room);
    let (low, high) = edge.span(room);
    let mut moved = Vec::new();
    for (index, wall) in level.walls.iter().enumerate() {
        if wall.axis() != edge.wall_axis() || (wall.y - room.floor_y).abs() > EPS {
            continue;
        }
        let (along, across) = match edge.wall_axis() {
            WallAxis::X => (wall.x, wall.z),
            WallAxis::Z => (wall.z, wall.x),
        };
        let end = along + wall.length();
        if at < across - EPS
            || at > across + wall.thickness() + EPS
            || end <= low + EPS
            || along >= high - EPS
        {
            continue;
        }
        if along < low - 0.25
            || end > high + 0.25
            || eaves::shared_by(level, owner, room, wall).is_some()
        {
            return Err(format!(
                "Wall {} spans another space. Split the wall before resizing this edge.",
                index.saturating_add(1)
            ));
        }
        let record = objects::object_mut(raw, ObjectId::Wall(index))?;
        objects::shift_number(record, edge.coordinate(), delta);
        moved.push(wall);
    }
    Ok(moved)
}

fn attached(moved: &[&WallDef], [x, z]: [f32; 2]) -> bool {
    moved.iter().any(|host| {
        let frame = crate::engine::level::WallFrame::axis(host);
        let local = frame.local(glam::Vec2::new(x, z));
        local.x >= -EPS
            && local.x <= frame.length + EPS
            && local.y.abs() <= frame.half_thickness + EPS
    })
}

fn resize_walls(
    raw: &mut Value,
    level: &LevelDef,
    owner: usize,
    room: &RoomDef,
    edge: Edge,
    delta: f32,
) -> Result<(), String> {
    let moved = move_edge_hosts(raw, level, owner, room, edge, delta)?;
    let at = edge.plane(room);
    let (low, high) = edge.span(room);
    for (index, wall) in level.walls.iter().enumerate() {
        if wall.axis() == edge.wall_axis() || (wall.y - room.floor_y).abs() > EPS {
            continue;
        }
        let (start, cross) = match wall.axis() {
            WallAxis::X => (wall.x, f32::mul_add(wall.depth, 0.5, wall.z)),
            WallAxis::Z => (wall.z, f32::mul_add(wall.width, 0.5, wall.x)),
        };
        let anchor = if edge.negative() {
            start
        } else {
            start + wall.length()
        };
        let point = match wall.axis() {
            WallAxis::X => [anchor, cross],
            WallAxis::Z => [cross, anchor],
        };
        if cross < low - EPS
            || cross > high + EPS
            || ((anchor - at).abs() > EPS && !attached(&moved, point))
        {
            continue;
        }
        if let Some(other) = eaves::shared_by(level, owner, room, wall) {
            return Err(format!(
                "Wall {} also bounds Room{}. Split or separate the shared wall before resizing this edge.",
                index.saturating_add(1),
                other.saturating_add(1)
            ));
        }
        let change = if edge.negative() { -delta } else { delta };
        let length = wall.length() + change;
        if length < 0.05 || length <= wall.thickness() {
            return Err("Resize would collapse a perimeter wall. Leave more space or shorten a different run.".into());
        }
        let shift = if edge.negative() { delta } else { 0.0 };
        if wall
            .openings
            .iter()
            .any(|opening| opening.offset - shift < 0.0 || opening.end() - shift > length)
        {
            return Err("Resize would cut through an opening. Move the opening first.".into());
        }
        let record = objects::object_mut(raw, ObjectId::Wall(index))?;
        objects::shift_number(record, edge.coordinate(), shift);
        objects::shift_number(
            record,
            if edge.axis() == 0 { "width" } else { "depth" },
            change,
        );
        for opening in record
            .get_mut("openings")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let object = opening.as_object_mut().ok_or("Invalid opening")?;
            objects::shift_number(object, "offset", -shift);
        }
    }
    resize_joint_ends(raw, level, room, &moved, edge, delta)?;
    check_fixed_fittings(level, room, &moved)?;
    move_decals(raw, level, room, &moved, edge, delta)?;
    move_fittings(raw, level, room, &moved, edge, delta)
}

/// Follow only centreline ends physically attached to the moving wall.
/// Freestanding partitions retain both world coordinates.
fn resize_joint_ends(
    raw: &mut Value,
    level: &LevelDef,
    room: &RoomDef,
    moved: &[&crate::engine::level::WallDef],
    edge: Edge,
    delta: f32,
) -> Result<(), String> {
    let coordinate = usize::from(edge.axis() == 2);
    for (index, wall) in level.wall_segments.iter().enumerate() {
        if (wall.y - room.floor_y).abs() > EPS {
            continue;
        }
        let (low, high) = edge.span(room);
        let [a, b] = [wall.start, wall.end].map(|[x, z]| match edge.wall_axis() {
            WallAxis::X => (x, z),
            WallAxis::Z => (z, x),
        });
        if (a.1 - b.1).abs() <= EPS
            && (a.1 - edge.plane(room)).abs() <= wall.thickness.mul_add(0.5, EPS)
            && a.0.min(b.0) < high - EPS
            && a.0.max(b.0) > low + EPS
        {
            return Err(format!(
                "Directed wall {} lines the {edge:?} edge. Move its endpoints away from this edge before resizing.",
                index.saturating_add(1)
            ));
        }
        for (key, point) in [("start", wall.start), ("end", wall.end)] {
            if !attached(moved, point) {
                continue;
            }
            let name = ObjectId::WallSegment(index);
            let value = objects::object_mut(raw, name)?
                .get_mut(key)
                .and_then(|endpoint| endpoint.get_mut(coordinate))
                .ok_or("Missing wall endpoint")?;
            *value = Value::from(value.as_f64().ok_or("Invalid wall endpoint")? + f64::from(delta));
        }
    }
    Ok(())
}

fn move_fittings(
    raw: &mut Value,
    level: &LevelDef,
    room: &RoomDef,
    moved: &[&crate::engine::level::WallDef],
    edge: Edge,
    delta: f32,
) -> Result<(), String> {
    for (index, door) in level.doors.iter().enumerate() {
        let floor = crate::engine::level::LevelSurfaces::new(level)
            .floor_y_at(door.x, door.z)
            .unwrap_or(0.0);
        if near(floor, room.floor_y)
            && moved.iter().any(|wall| {
                door.x >= wall.x - 0.05
                    && door.x <= wall.x + wall.width + 0.05
                    && door.z >= wall.z - 0.05
                    && door.z <= wall.z + wall.depth + 0.05
            })
        {
            let record = objects::object_mut(raw, ObjectId::Door(index))?;
            objects::shift_number(record, edge.coordinate(), delta);
        }
    }
    for (index, light) in level.ceiling_lights.iter().enumerate() {
        if light.mount == crate::engine::level::LightMount::Wall
            && light
                .y
                .is_some_and(|y| y >= room.floor_y && y <= room.eave_y())
            && moved.iter().any(|wall| {
                light.x >= wall.x - 0.2
                    && light.x <= wall.x + wall.width + 0.2
                    && light.z >= wall.z - 0.2
                    && light.z <= wall.z + wall.depth + 0.2
            })
        {
            let record = objects::object_mut(raw, ObjectId::Light(index))?;
            objects::shift_number(record, edge.coordinate(), delta);
        }
    }
    Ok(())
}
// Unknown positional forms are conservatively reviewed; known distant rectangles
// do not prevent shrinking an unrelated room.
fn intersects_removed(record: &Value, old: &RoomDef, new: &RoomDef) -> bool {
    let coordinate = |key| record.get(key).and_then(Value::as_f64);
    if let (Some(x), Some(z)) = (coordinate("x"), coordinate("z")) {
        let width = coordinate("width")
            .or_else(|| coordinate("radius").map(|v| v * 2.0_f64))
            .unwrap_or(0.0);
        let depth = coordinate("depth")
            .or_else(|| coordinate("radius").map(|v| v * 2.0_f64))
            .unwrap_or(0.0);
        let radius = coordinate("radius").unwrap_or(0.0);
        let (left, right, front, back) = (
            x - radius,
            x + width - radius,
            z - radius,
            z + depth - radius,
        );
        let overlaps = left <= f64::from(old.x + old.width)
            && right >= f64::from(old.x)
            && front <= f64::from(old.z + old.depth)
            && back >= f64::from(old.z);
        let retained = left >= f64::from(new.x)
            && right <= f64::from(new.x + new.width)
            && front >= f64::from(new.z)
            && back <= f64::from(new.z + new.depth);
        overlaps && !retained
    } else {
        true
    }
}

fn fitting_near(walls: &[&crate::engine::level::WallDef], x: f32, z: f32) -> bool {
    walls.iter().any(|wall| {
        x >= wall.x - 0.2
            && x <= wall.x + wall.width + 0.2
            && z >= wall.z - 0.2
            && z <= wall.z + wall.depth + 0.2
    })
}
fn check_fixed_fittings(
    level: &LevelDef,
    room: &RoomDef,
    walls: &[&crate::engine::level::WallDef],
) -> Result<(), String> {
    for prop in &level.props {
        if prop.physics.is_none()
            && prop.y > 0.2
            && inside(room, prop.x, prop.z)
            && fitting_near(walls, prop.x, prop.z)
        {
            return Err(format!(
                "Fixed elevated prop {} may be attached to this wall. Move/review it before resizing.",
                prop.id.as_ref().unwrap_or(&prop.model)
            ));
        }
    }
    Ok(())
}
fn move_decals(
    raw: &mut Value,
    level: &LevelDef,
    room: &RoomDef,
    walls: &[&crate::engine::level::WallDef],
    edge: Edge,
    delta: f32,
) -> Result<(), String> {
    for (index, decal) in level.decals.iter().enumerate() {
        if decal.y >= room.floor_y
            && decal.y <= room.eave_y()
            && decal
                .surface
                .normal()
                .get(edge.axis())
                .is_some_and(|normal| normal.abs() > 0.5)
            && fitting_near(walls, decal.x, decal.z)
        {
            let record = raw
                .get_mut("decals")
                .and_then(Value::as_array_mut)
                .and_then(|records| records.get_mut(index))
                .and_then(Value::as_object_mut)
                .ok_or("Decal record missing")?;
            objects::shift_number(record, edge.coordinate(), delta);
        }
    }
    Ok(())
}
