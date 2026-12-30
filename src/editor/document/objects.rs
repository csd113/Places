use serde_json::{Map, Value};

use crate::engine::level::{LevelDef, LevelSurfaces};

use super::geometry;

/// Supported editor collections. Other source collections remain untouched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Room,
    Wall,
    Prop,
    Ramp,
    FloorRegion,
    Light,
    Audio,
    Entity,
    Door,
    Trigger,
    FogRegion,
    GroundFog,
    SpawnPoint,
}

/// A selection addresses an array entry in the current document revision.
/// The UI clears/remaps selections after structural edits and history changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ObjectId {
    Decal(usize),
    Column(usize),
    Pillar(usize),
    ArcWall(usize),
    Room(usize),
    Wall(usize),
    WallSegment(usize),
    Prop(usize),
    Ramp(usize),
    FloorRegion(usize),
    Light(usize),
    Audio(usize),
    Door(usize),
    Trigger(usize),
    FogRegion(usize),
    GroundFog(usize),
    SpawnPoint(usize),
}

impl ObjectId {
    pub(crate) const fn collection(self) -> (&'static str, usize) {
        match self {
            Self::Decal(index) => ("decals", index),
            Self::Column(index) => ("columns", index),
            Self::Pillar(index) => ("pillars", index),
            Self::ArcWall(index) => ("arc_walls", index),
            Self::Room(index) => ("rooms", index),
            Self::Wall(index) => ("walls", index),
            Self::WallSegment(index) => ("wall_segments", index),
            Self::Prop(index) => ("props", index),
            Self::Ramp(index) => ("ramps", index),
            Self::FloorRegion(index) => ("floor_regions", index),
            Self::Light(index) => ("ceiling_lights", index),
            Self::Audio(index) => ("sound_emitters", index),
            Self::Door(index) => ("doors", index),
            Self::Trigger(index) => ("volumes", index),
            Self::FogRegion(index) => ("fog_regions", index),
            Self::GroundFog(index) => ("ground_fog", index),
            Self::SpawnPoint(index) => ("spawn_points", index),
        }
    }
}

/// Scalar authoring transform. Room/wall positions are minimum corners; a
/// prop's position is its floor-relative base and size is uniform scale.
///
/// Directed walls use start XYZ, [length, height, thickness] and a plan
/// heading in degrees from +X toward +Z.
///
/// Ramp/region Y is room-relative offset; ramp size Y is signed rise.
/// A region has no independent thickness, so its size Y is a fixed 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    pub position: [f32; 3],
    pub size: [f32; 3],
    pub yaw_degrees: f32,
    pub pitch_degrees: f32,
    pub roll_degrees: f32,
}

/// A concise object-list entry with the same IDs used by viewport picking.
#[derive(Clone, Debug)]
pub struct ObjectInfo {
    pub id: ObjectId,
    pub label: String,
    pub transform: Transform,
}

pub(super) fn enumerate(level: &LevelDef) -> Vec<ObjectInfo> {
    let rooms = level.rooms.iter().enumerate().map(|(index, _)| {
        (
            ObjectId::Room(index),
            format!("Room{}", index.saturating_add(1)),
        )
    });
    let walls = level.walls.iter().enumerate().map(|(index, _)| {
        (
            ObjectId::Wall(index),
            format!("Wall {}", index.saturating_add(1)),
        )
    });
    let props = level.props.iter().enumerate().map(|(index, prop)| {
        (
            ObjectId::Prop(index),
            prop.id.as_ref().unwrap_or(&prop.model).clone(),
        )
    });
    let ramps = level.ramps.iter().enumerate().map(|(index, _)| {
        (
            ObjectId::Ramp(index),
            format!("Ramp {}", index.saturating_add(1)),
        )
    });
    let regions = level.floor_regions.iter().enumerate().map(|(index, _)| {
        (
            ObjectId::FloorRegion(index),
            format!("Region {}", index.saturating_add(1)),
        )
    });
    let architecture = level
        .columns
        .iter()
        .enumerate()
        .map(|(i, _)| {
            (
                ObjectId::Column(i),
                format!("Rectangular pillar {}", i.saturating_add(1)),
            )
        })
        .chain(level.pillars.iter().enumerate().map(|(i, _)| {
            (
                ObjectId::Pillar(i),
                format!("Circular pillar {}", i.saturating_add(1)),
            )
        }))
        .chain(level.arc_walls.iter().enumerate().map(|(i, _)| {
            (
                ObjectId::ArcWall(i),
                format!("Curved wall {}", i.saturating_add(1)),
            )
        }));
    rooms
        .chain(level.decals.iter().enumerate().map(|(index, decal)| {
            (
                ObjectId::Decal(index),
                format!("Decal / {}", decal.material),
            )
        }))
        .chain(architecture)
        .chain(walls)
        .chain(level.wall_segments.iter().enumerate().map(|(index, _)| {
            (
                ObjectId::WallSegment(index),
                format!(
                    "Wall {} / endpoints",
                    level.walls.len().saturating_add(index).saturating_add(1)
                ),
            )
        }))
        .chain(props)
        .chain(ramps)
        .chain(regions)
        .filter_map(|(id, label)| {
            transform(level, id).ok().map(|transform| ObjectInfo {
                id,
                label,
                transform,
            })
        })
        .chain(super::gameplay::enumerate(level))
        .collect()
}

fn primitive_transform(level: &LevelDef, id: ObjectId) -> Result<Transform, String> {
    match id {
        ObjectId::Column(index) => level.columns.get(index).map(|piece| {
            let surfaces = LevelSurfaces::new(level);
            Transform {
                position: [piece.x, piece.base_y(&surfaces), piece.z],
                size: [
                    piece.width,
                    piece.top_y(&surfaces) - piece.base_y(&surfaces),
                    piece.depth,
                ],
                yaw_degrees: 0.0,
                pitch_degrees: 0.0,
                roll_degrees: 0.0,
            }
        }),
        ObjectId::Pillar(index) => level.pillars.get(index).map(|piece| {
            let surfaces = LevelSurfaces::new(level);
            Transform {
                position: [piece.x, piece.base_y(&surfaces), piece.z],
                size: [
                    piece.radius * 2.0,
                    piece.top_y(&surfaces) - piece.base_y(&surfaces),
                    piece.radius * 2.0,
                ],
                yaw_degrees: 0.0,
                pitch_degrees: 0.0,
                roll_degrees: 0.0,
            }
        }),
        ObjectId::ArcWall(index) => level.arc_walls.get(index).map(|piece| {
            let surfaces = LevelSurfaces::new(level);
            Transform {
                position: [piece.x, piece.base_y(&surfaces), piece.z],
                size: [
                    piece.radius * 2.0,
                    piece.top_y_at(&surfaces, piece.x, piece.z) - piece.base_y(&surfaces),
                    piece.thickness,
                ],
                yaw_degrees: piece.start_degrees,
                pitch_degrees: 0.0,
                roll_degrees: 0.0,
            }
        }),
        ObjectId::Decal(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::Prop(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_)
        | ObjectId::Light(_)
        | ObjectId::Audio(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_)
        | ObjectId::SpawnPoint(_) => None,
    }
    .ok_or_else(|| "The selected pillar or curved wall no longer exists".into())
}

pub(in crate::editor) fn transform(level: &LevelDef, id: ObjectId) -> Result<Transform, String> {
    if matches!(
        id,
        ObjectId::Light(_)
            | ObjectId::Audio(_)
            | ObjectId::Door(_)
            | ObjectId::Trigger(_)
            | ObjectId::FogRegion(_)
            | ObjectId::GroundFog(_)
            | ObjectId::SpawnPoint(_)
    ) {
        return super::gameplay::transform(level, id);
    }
    match id {
        ObjectId::Decal(index) => return super::signs::transform(level, index),
        ObjectId::Column(_) | ObjectId::Pillar(_) | ObjectId::ArcWall(_) => {
            return primitive_transform(level, id);
        }
        ObjectId::Room(index) => level.rooms.get(index).map(|room| Transform {
            position: [room.x, room.floor_y, room.z],
            size: [room.width, room.height, room.depth],
            yaw_degrees: 0.0_f32,
            pitch_degrees: 0.0,
            roll_degrees: 0.0,
        }),
        ObjectId::WallSegment(index) => super::wall_edit::segment::transform(level, index),
        ObjectId::Wall(index) => level.walls.get(index).map(|wall| Transform {
            position: [wall.x, wall.y, wall.z],
            size: [
                wall.width,
                wall.height.unwrap_or_else(|| {
                    LevelSurfaces::new(level)
                        .clear_ceiling_height_along(wall, wall.length() * 0.5_f32)
                }),
                wall.depth,
            ],
            yaw_degrees: 0.0_f32,
            pitch_degrees: 0.0,
            roll_degrees: 0.0,
        }),
        ObjectId::Prop(index) => level.props.get(index).map(prop_transform),
        ObjectId::Ramp(index) => level.ramps.get(index).map(|ramp| Transform {
            position: [ramp.x, ramp.offset_y, ramp.z],
            size: [ramp.width, ramp.rise, ramp.depth],
            yaw_degrees: 0.0_f32,
            pitch_degrees: 0.0,
            roll_degrees: 0.0,
        }),
        ObjectId::FloorRegion(index) => level.floor_regions.get(index).map(|region| Transform {
            position: [region.x, region.offset_y, region.z],
            size: [region.width, 1.0_f32, region.depth],
            yaw_degrees: 0.0_f32,
            pitch_degrees: 0.0,
            roll_degrees: 0.0,
        }),
        ObjectId::Light(_)
        | ObjectId::Audio(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_)
        | ObjectId::SpawnPoint(_) => None,
    }
    .ok_or_else(|| "The selected object no longer exists".into())
}

pub(super) fn set_transform(
    raw: &mut Value,
    level: &LevelDef,
    id: ObjectId,
    proposed: Transform,
) -> Result<(), String> {
    if !proposed
        .position
        .iter()
        .chain(&proposed.size)
        .all(|value| value.is_finite())
        || !proposed.yaw_degrees.is_finite()
        || !proposed.pitch_degrees.is_finite()
        || !proposed.roll_degrees.is_finite()
        || proposed.size.iter().enumerate().any(|(axis, value)| {
            *value <= 0.0_f32 && !(matches!(id, ObjectId::Ramp(_)) && axis == 1)
        })
    {
        return Err("Transform requires finite coordinates and positive sizes; only ramp rise may be negative".into());
    }
    if !matches!(id, ObjectId::Prop(_))
        && (proposed.pitch_degrees != 0.0 || proposed.roll_degrees != 0.0)
    {
        return Err("Pitch and roll belong to prop placements".into());
    }
    if matches!(
        id,
        ObjectId::Light(_)
            | ObjectId::Audio(_)
            | ObjectId::Door(_)
            | ObjectId::Trigger(_)
            | ObjectId::FogRegion(_)
            | ObjectId::GroundFog(_)
            | ObjectId::SpawnPoint(_)
    ) {
        return super::gameplay::set_transform(raw, level, id, proposed);
    }
    if let ObjectId::Decal(index) = id {
        return super::signs::set_transform(raw, level, index, proposed);
    }
    let current = transform(level, id)?;
    let object = object_mut(raw, id)?;
    match id {
        ObjectId::Decal(_) => return Err("Decal transform already handled".into()),
        ObjectId::Column(_) | ObjectId::Pillar(_) | ObjectId::ArcWall(_) => {
            set_primitive_transform(object, id, current, proposed)?;
        }
        ObjectId::Prop(_) => {
            let [scale, scale_y, scale_z] = proposed.size;
            if (scale - scale_y).abs() > 0.0001_f32 || (scale - scale_z).abs() > 0.0001_f32 {
                return Err("Props support uniform scale; set all scale axes equally".into());
            }
            write_prop_transform(object, current, proposed);
        }
        ObjectId::WallSegment(index) => {
            super::wall_edit::segment::set_transform(object, level, index, current, proposed)?;
        }
        ObjectId::Room(_) | ObjectId::Wall(_) => {
            let mut actual = proposed;
            let quarters = proposed.yaw_degrees / 90.0_f32;
            if (quarters - quarters.round()).abs() > 0.0001_f32 {
                return Err("Rooms and walls use 90 degree footprint rotations".into());
            }
            if proposed.yaw_degrees.abs() > 0.0001_f32 {
                require_simple_rotation(object, id)?;
                if quarters.rem_euclid(2.0_f32).abs() > 0.0001_f32 {
                    let [width, height, depth] = proposed.size;
                    let [x, y, z] = proposed.position;
                    actual.position = [
                        (width - depth).mul_add(0.5_f32, x),
                        y,
                        (depth - width).mul_add(0.5_f32, z),
                    ];
                    actual.size = [depth, height, width];
                }
            }
            if matches!(id, ObjectId::Room(_)) {
                write_room_transform(object, current, actual);
                return Ok(());
            }
            set_position(object, actual.position, "y");
            let [width, height, depth] = actual.size;
            set_number(object, "width", width);
            set_number(object, "depth", depth);
            // Omitted wall height follows the engine's local ceiling. A move
            // must not turn that profile into an arbitrary fixed-height wall.
            if object.get("height").is_some_and(|value| !value.is_null())
                || (height - current.size.get(1).copied().unwrap_or(height)).abs() > 0.0001_f32
            {
                set_number(object, "height", height);
            }
        }
        ObjectId::Ramp(_) | ObjectId::FloorRegion(_) => {
            geometry::set_transform(object, id, proposed)?;
        }
        ObjectId::Light(_)
        | ObjectId::Audio(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_)
        | ObjectId::SpawnPoint(_) => return Err("Unsupported geometry transform".into()),
    }
    Ok(())
}

/// A room's origin, floor and eave height can be implicit. Preserve their
/// original spelling and omission when editing a different dimension.
fn write_room_transform(record: &mut Map<String, Value>, before: Transform, after: Transform) {
    for ((key, old), new) in ["x", "floor_y", "z", "width", "height", "depth"]
        .into_iter()
        .zip(before.position.into_iter().chain(before.size))
        .zip(after.position.into_iter().chain(after.size))
    {
        if old.to_bits() != new.to_bits() {
            set_number(record, key, new);
        }
    }
}

fn set_primitive_transform(
    object: &mut Map<String, Value>,
    id: ObjectId,
    current: Transform,
    proposed: Transform,
) -> Result<(), String> {
    match id {
        ObjectId::Column(_) => {
            let quarters = proposed.yaw_degrees / 90.0;
            if (quarters - quarters.round()).abs() > 0.0001 {
                return Err("Rectangular pillars use 90 degree footprint rotations".into());
            }
            let [width, height, depth] = proposed.size;
            let odd = quarters.rem_euclid(2.0).abs() > 0.0001;
            let mut rotated = proposed;
            if odd {
                rotated.position[0] = (width - depth).mul_add(0.5, rotated.position[0]);
                rotated.position[2] = (depth - width).mul_add(0.5, rotated.position[2]);
            }
            set_primitive_position(object, current, rotated);
            set_number(object, "width", if odd { depth } else { width });
            set_number(object, "depth", if odd { width } else { depth });
            if object.get("height").is_some_and(|v| !v.is_null())
                || (height - current.size[1]).abs() > 0.0001
            {
                set_number(object, "height", height);
            }
        }
        ObjectId::Pillar(_) | ObjectId::ArcWall(_) => {
            let [diameter, height, depth] = proposed.size;
            if matches!(id, ObjectId::Pillar(_)) && proposed.yaw_degrees.abs() > 0.0001 {
                return Err(
                    "Circular pillars have no yaw; their material follows the circumference".into(),
                );
            }
            if matches!(id, ObjectId::Pillar(_)) && (diameter - depth).abs() > 0.0001 {
                return Err(
                    "Circular pillars have one diameter; change Width to resize the circle".into(),
                );
            }
            set_primitive_position(object, current, proposed);
            set_number(object, "radius", diameter * 0.5);
            if object.get("height").is_some_and(|v| !v.is_null())
                || (height - current.size[1]).abs() > 0.0001
            {
                set_number(object, "height", height);
            }
            if matches!(id, ObjectId::ArcWall(_)) {
                set_number(object, "thickness", depth);
                set_number(object, "start_degrees", proposed.yaw_degrees);
            }
        }
        ObjectId::Decal(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::Prop(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_)
        | ObjectId::Light(_)
        | ObjectId::Audio(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_)
        | ObjectId::SpawnPoint(_) => return Err("Select a pillar or curved wall".into()),
    }
    Ok(())
}

fn set_primitive_position(
    object: &mut Map<String, Value>,
    current: Transform,
    proposed: Transform,
) {
    let [x, y, z] = proposed.position;
    set_number(object, "x", x);
    set_number(object, "z", z);
    if object.get("y").is_some_and(|value| !value.is_null())
        || (y - current.position[1]).abs() > 0.0001
    {
        set_number(object, "y", y);
    }
}

pub(in crate::editor) fn architecture_bounds(
    level: &LevelDef,
    id: ObjectId,
) -> Option<crate::engine::spatial::Aabb> {
    let surfaces = LevelSurfaces::new(level);
    let boxes = if let ObjectId::Column(index) = id {
        level
            .columns
            .get(index)?
            .solid_box(&surfaces)
            .into_iter()
            .collect()
    } else if let ObjectId::Pillar(index) = id {
        level.pillars.get(index)?.collision_boxes(&surfaces)
    } else if let ObjectId::ArcWall(index) = id {
        level.arc_walls.get(index)?.collision_boxes(&surfaces)
    } else {
        return None;
    };
    boxes
        .into_iter()
        .map(|solid| crate::engine::spatial::Aabb {
            min: solid.min,
            max: solid.max,
        })
        .reduce(|a, b| a.union(&b))
}

fn require_simple_rotation(object: &Map<String, Value>, id: ObjectId) -> Result<(), String> {
    let complex = match id {
        ObjectId::Room(_) => {
            object
                .get("ceiling")
                .and_then(|ceiling| ceiling.get("kind"))
                .and_then(Value::as_str)
                .is_some_and(|kind| kind != "flat" && kind != "open")
                || object.contains_key("ceiling_tile_origin")
                || object.contains_key("ceiling_tile_rotation_degrees")
        }
        ObjectId::Wall(_) => ["openings", "faces", "face_shine"].iter().any(|key| {
            object.get(*key).is_some_and(|value| match value {
                Value::Array(entries) => !entries.is_empty(),
                Value::Object(entries) => !entries.is_empty(),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
            })
        }),
        ObjectId::Decal(_)
        | ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::Prop(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_)
        | ObjectId::Light(_)
        | ObjectId::Audio(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_)
        | ObjectId::SpawnPoint(_) => false,
    };
    if complex {
        return Err(
            "Rotation of profiled geometry or per-face/opening data requires later editor tools"
                .into(),
        );
    }
    Ok(())
}

pub(in crate::editor) fn add(
    raw: &mut Value,
    level: &LevelDef,
    kind: ObjectKind,
    position: [f32; 3],
    asset: Option<&str>,
) -> Result<ObjectId, String> {
    if position.iter().any(|value| !value.is_finite()) {
        return Err("Object coordinates must be finite".into());
    }
    if matches!(
        kind,
        ObjectKind::Light
            | ObjectKind::Audio
            | ObjectKind::Entity
            | ObjectKind::Door
            | ObjectKind::Trigger
            | ObjectKind::FogRegion
            | ObjectKind::GroundFog
            | ObjectKind::SpawnPoint
    ) {
        return super::gameplay::add(raw, level, kind, position, asset);
    }
    let [x, y, z] = position;
    let (collection, mut object) = match kind {
        ObjectKind::Room => (
            "rooms",
            serde_json::json!({"x":x, "floor_y":y, "z":z, "width":4.0_f32, "depth":4.0_f32, "height":2.7_f32}),
        ),
        ObjectKind::Wall => (
            "walls",
            serde_json::json!({"x":x, "y":y, "z":z, "width":4.0_f32, "depth":0.2_f32}),
        ),
        ObjectKind::Prop => {
            pin_prop_ids(raw, level)?;
            (
                "props",
                serde_json::json!({"id":unique_prop_id(raw)?, "model":asset.unwrap_or("core:chair"), "x":x, "y":y, "z":z, "solid":true}),
            )
        }
        ObjectKind::Ramp => (
            "ramps",
            serde_json::json!({"x":x, "offset_y":y, "z":z, "width":3.0_f32, "depth":1.0_f32, "rise":0.5_f32}),
        ),
        ObjectKind::FloorRegion => (
            "floor_regions",
            serde_json::json!({"x":x, "offset_y":y, "z":z, "width":2.0_f32, "depth":2.0_f32}),
        ),
        ObjectKind::Light
        | ObjectKind::Audio
        | ObjectKind::Entity
        | ObjectKind::Door
        | ObjectKind::Trigger
        | ObjectKind::FogRegion
        | ObjectKind::GroundFog
        | ObjectKind::SpawnPoint => return Err("Unsupported geometry kind".into()),
    };
    if kind != ObjectKind::Prop
        && let Some(material) = asset
    {
        drop(
            object
                .as_object_mut()
                .ok_or("Invalid object")?
                .insert("material".into(), material.into()),
        );
    }
    let entries = array_mut(raw, collection)?;
    let index = entries.len();
    entries.push(object);
    Ok(match kind {
        ObjectKind::Room => ObjectId::Room(index),
        ObjectKind::Wall => ObjectId::Wall(index),
        ObjectKind::Prop => ObjectId::Prop(index),
        ObjectKind::Ramp => ObjectId::Ramp(index),
        ObjectKind::FloorRegion => ObjectId::FloorRegion(index),
        ObjectKind::Light
        | ObjectKind::Audio
        | ObjectKind::Entity
        | ObjectKind::Door
        | ObjectKind::Trigger
        | ObjectKind::FogRegion
        | ObjectKind::GroundFog
        | ObjectKind::SpawnPoint => return Err("Unsupported geometry kind".into()),
    })
}

pub(super) fn delete(raw: &mut Value, level: &LevelDef, id: ObjectId) -> Result<(), String> {
    super::flicker::check_delete(raw, level, id)?;
    if matches!(id, ObjectId::Light(_)) {
        super::gameplay::pin_light_ids(raw, level)?;
    } else if matches!(id, ObjectId::Trigger(_)) {
        super::gameplay::pin_trigger_ids(raw, level)?;
    } else if matches!(id, ObjectId::Prop(_)) {
        pin_prop_ids(raw, level)?;
    }
    let (collection, index) = id.collection();
    let entries = array_mut(raw, collection)?;
    if index >= entries.len() {
        return Err("The selected object no longer exists".into());
    }
    let removed = entries.remove(index);
    if matches!(id, ObjectId::Wall(_)) {
        super::zombie_horde::unlink_wall(raw, &removed);
    }
    Ok(())
}

fn duplicate_offset(
    level: &LevelDef,
    id: ObjectId,
    [x, y, z]: [f32; 3],
) -> Result<[f32; 3], String> {
    if let ObjectId::Decal(index) = id {
        return super::signs::duplicate_position(level, index);
    }
    Ok([x + 0.5, y, z + 0.5])
}

fn independent_copy(raw: &mut Value, id: ObjectId) -> Result<Map<String, Value>, String> {
    let mut copy = object_mut(raw, id)?.clone();
    // A manual copy is independent. Only Reuse stamps create linked membership.
    for key in [
        "editor_instance_id",
        "editor_flicker",
        "editor_prefab",
        "editor_prefab_source",
        "editor_variation",
        "editor_surface_detail",
        "editor_surface_details",
    ] {
        drop(copy.remove(key));
    }
    if matches!(id, ObjectId::Wall(_)) {
        super::zombie_horde::clear_copied_designations(&mut copy);
    }
    Ok(copy)
}

pub(super) fn duplicate(
    raw: &mut Value,
    level: &LevelDef,
    id: ObjectId,
) -> Result<ObjectId, String> {
    if !matches!(id, ObjectId::WallSegment(_)) {
        super::gameplay::pin_gameplay_ids(raw, level)?;
    }
    if matches!(id, ObjectId::FogRegion(_) | ObjectId::GroundFog(_)) {
        return super::fog::duplicate(raw, level, id);
    }
    if let ObjectId::Prop(index) = id {
        let _prop = level.props.get(index).ok_or("Prop no longer exists")?;
        pin_prop_ids(raw, level)?;
    }
    let mut object = independent_copy(raw, id)?;
    if let ObjectId::WallSegment(index) = id {
        let shift = super::wall_edit::segment::duplicate_delta(level, index)?;
        super::wall_edit::segment::translate(&mut object, shift)?;
        let segments = array_mut(raw, "wall_segments")?;
        let copy = ObjectId::WallSegment(segments.len());
        segments.push(Value::Object(object));
        return Ok(copy);
    }
    let current = transform(level, id)?;
    let [_, y, _] = current.position;
    let offset = duplicate_offset(level, id, current.position)?;
    set_position(
        &mut object,
        offset,
        match id {
            ObjectId::Room(_) => "floor_y",
            ObjectId::Ramp(_) | ObjectId::FloorRegion(_) => "offset_y",
            ObjectId::Decal(_)
            | ObjectId::Column(_)
            | ObjectId::Pillar(_)
            | ObjectId::ArcWall(_)
            | ObjectId::Wall(_)
            | ObjectId::WallSegment(_)
            | ObjectId::Prop(_)
            | ObjectId::Light(_)
            | ObjectId::Audio(_)
            | ObjectId::Door(_)
            | ObjectId::Trigger(_)
            | ObjectId::FogRegion(_)
            | ObjectId::GroundFog(_)
            | ObjectId::SpawnPoint(_) => "y",
        },
    );
    if matches!(id, ObjectId::Prop(_)) {
        drop(object.insert("id".into(), unique_prop_id(raw)?.into()));
    } else if matches!(
        id,
        ObjectId::Light(_)
            | ObjectId::Audio(_)
            | ObjectId::Door(_)
            | ObjectId::Trigger(_)
            | ObjectId::SpawnPoint(_)
    ) {
        drop(object.insert(
            "id".into(),
            super::gameplay::unique_id(raw, "editor_copy")?.into(),
        ));
    }
    if matches!(id, ObjectId::Trigger(_)) {
        drop(object.remove("y"));
        set_number(&mut object, "bottom_y", y);
        set_number(&mut object, "top_y", y + current.size[1]);
    }
    if let ObjectId::SpawnPoint(point_index) = id
        && let Some(group_id) = level
            .spawn_points
            .get(point_index)
            .and_then(|point| point.group.as_deref())
        && let Some(group) = level.spawn_groups.iter().find(|group| group.id == group_id)
    {
        let copy_group = super::gameplay::unique_id(raw, "editor_spawn_group")?;
        array_mut(raw, "spawn_groups")?.push(
            serde_json::json!({"id":copy_group,"at_most_one_active":group.at_most_one_active}),
        );
        drop(object.insert("group".into(), copy_group.into()));
    }
    let (collection, _) = id.collection();
    let entries = array_mut(raw, collection)?;
    let index = entries.len();
    entries.push(Value::Object(object));
    Ok(match id {
        ObjectId::Decal(_) => ObjectId::Decal(index),
        ObjectId::Column(_) => ObjectId::Column(index),
        ObjectId::Pillar(_) => ObjectId::Pillar(index),
        ObjectId::ArcWall(_) => ObjectId::ArcWall(index),
        ObjectId::Room(_) => ObjectId::Room(index),
        ObjectId::Wall(_) => ObjectId::Wall(index),
        ObjectId::WallSegment(_) => ObjectId::WallSegment(index),
        ObjectId::Prop(_) => ObjectId::Prop(index),
        ObjectId::Ramp(_) => ObjectId::Ramp(index),
        ObjectId::FloorRegion(_) => ObjectId::FloorRegion(index),
        ObjectId::Light(_) => ObjectId::Light(index),
        ObjectId::Audio(_) => ObjectId::Audio(index),
        ObjectId::Door(_) => ObjectId::Door(index),
        ObjectId::Trigger(_) => ObjectId::Trigger(index),
        ObjectId::FogRegion(_) => ObjectId::FogRegion(index),
        ObjectId::GroundFog(_) => ObjectId::GroundFog(index),
        ObjectId::SpawnPoint(_) => ObjectId::SpawnPoint(index),
    })
}

pub(super) fn require_passive_prop(level: &LevelDef, index: usize) -> Result<(), String> {
    let prop = level
        .props
        .get(index)
        .ok_or("The selected prop no longer exists")?;
    if !prop.components.is_empty()
        || !prop.bindings.is_empty()
        || prop.physics.is_some()
        || prop.float.is_some()
        || !prop.lights.is_empty()
        || prop.span.is_some()
    {
        return Err(
            "Duplicating or replacing active/fitted props requires later editor tools".into(),
        );
    }
    Ok(())
}

pub(in crate::editor) fn pin_referenced_id(
    raw: &mut Value,
    level: &LevelDef,
    target: &str,
) -> Result<(), String> {
    pin_referenced_ids(raw, level, &std::collections::BTreeSet::from([target]))
}

/// The engine counts only anonymous siblings of the same model or fixture
/// basename. Assigning a name shifts the suffix of that counter and no other.
/// Trigger names use absolute positions, so a named trigger shifts nothing.
pub(in crate::editor) fn pin_referenced_ids(
    raw: &mut Value,
    level: &LevelDef,
    targets: &std::collections::BTreeSet<&str>,
) -> Result<(), String> {
    use crate::engine::level::authored_instance_id;
    if targets.is_empty() {
        return Ok(());
    }
    let mut counters = std::collections::BTreeSet::new();
    let props = level
        .props
        .iter()
        .zip(level.prop_instance_ids())
        .enumerate()
        .filter(|(_, (prop, _))| authored_instance_id(prop.id.as_deref()).is_none())
        .map(|(index, (prop, id))| (ObjectId::Prop(index), prop.model.as_str(), id));
    let lights = level
        .ceiling_lights
        .iter()
        .zip(level.light_ids())
        .enumerate()
        .filter(|(_, (light, _))| authored_instance_id(light.id.as_deref()).is_none())
        .map(|(index, (light, id))| (ObjectId::Light(index), light.fixture.as_str(), id));
    for (object, model, identity) in props.chain(lights) {
        let counter = (
            object.collection().0,
            model.rsplit(':').next().unwrap_or(model),
        );
        if targets.contains(identity.as_str()) {
            let _changed = counters.insert(counter);
        }
        if counters.contains(&counter) {
            drop(object_mut(raw, object)?.insert("id".into(), identity.into()));
        }
    }
    for (index, volume) in level.volumes.iter().enumerate() {
        let id = volume.instance_id(index);
        if targets.contains(id.as_str()) && authored_instance_id(volume.id.as_deref()).is_none() {
            drop(object_mut(raw, ObjectId::Trigger(index))?.insert("id".into(), id.into()));
        }
    }
    Ok(())
}

pub(in crate::editor) fn pin_prop_ids(raw: &mut Value, level: &LevelDef) -> Result<(), String> {
    for (index, id) in level.prop_instance_ids().into_iter().enumerate() {
        let object = object_mut(raw, ObjectId::Prop(index))?;
        if object
            .get("id")
            .and_then(Value::as_str)
            .is_none_or(|value| value.trim().is_empty())
        {
            drop(object.insert("id".into(), id.into()));
        }
    }
    Ok(())
}

fn unique_prop_id(raw: &Value) -> Result<String, String> {
    // The shared validator checks the complete namespace. Searching the raw
    // tree also avoids collisions with unsupported future instance records.
    for index in 1_u32..=1_000_000 {
        let candidate = format!("editor_prop_{index}");
        if !has_id(raw, &candidate) {
            return Ok(candidate);
        }
    }
    Err("No free editor prop identity remains".into())
}

fn has_id(value: &Value, candidate: &str) -> bool {
    match value {
        Value::Array(entries) => entries.iter().any(|entry| has_id(entry, candidate)),
        Value::Object(entries) => {
            entries.get("id").and_then(Value::as_str) == Some(candidate)
                || entries.values().any(|entry| has_id(entry, candidate))
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => false,
    }
}

pub(super) fn set_string(
    raw: &mut Value,
    id: ObjectId,
    key: &str,
    value: &str,
) -> Result<(), String> {
    if value.trim().is_empty() || value.starts_with("pack:") {
        return Err("Choose a built-in asset identity".into());
    }
    drop(object_mut(raw, id)?.insert(key.into(), value.into()));
    Ok(())
}

pub(super) fn set_prop_collision(
    raw: &mut Value,
    id: ObjectId,
    size: [f32; 3],
    solid: bool,
) -> Result<(), String> {
    if !matches!(id, ObjectId::Prop(_)) {
        return Err("Collision dimensions belong to a prop".into());
    }
    let object = object_mut(raw, id)?;
    drop(object.insert("size".into(), serde_json::json!(size)));
    drop(object.insert("solid".into(), solid.into()));
    Ok(())
}

pub(super) const fn prop_transform(prop: &crate::engine::level::PropDef) -> Transform {
    Transform {
        position: [prop.x, prop.y, prop.z],
        size: [prop.scale; 3],
        yaw_degrees: prop.rotation_degrees,
        pitch_degrees: prop.pitch_degrees,
        roll_degrees: prop.roll_degrees,
    }
}

/// Only touch the components actually edited. A pure translation must not
/// add absent rotation fields or round an untouched source coordinate.
pub(super) fn write_prop_transform(
    object: &mut Map<String, Value>,
    original: Transform,
    pose: Transform,
) {
    for (key, before, after) in [
        ("x", original.position[0], pose.position[0]),
        ("y", original.position[1], pose.position[1]),
        ("z", original.position[2], pose.position[2]),
        ("scale", original.size[0], pose.size[0]),
        ("rotation_degrees", original.yaw_degrees, pose.yaw_degrees),
        ("pitch_degrees", original.pitch_degrees, pose.pitch_degrees),
        ("roll_degrees", original.roll_degrees, pose.roll_degrees),
    ] {
        if before.to_bits() != after.to_bits() {
            set_number(object, key, after);
        }
    }
}

pub(super) fn set_position(
    object: &mut Map<String, Value>,
    position: [f32; 3],
    vertical_key: &str,
) {
    let [x, y, z] = position;
    set_number(object, "x", x);
    set_number(object, vertical_key, y);
    set_number(object, "z", z);
}

pub(super) fn set_number(object: &mut Map<String, Value>, key: &str, value: f32) {
    drop(object.insert(key.into(), Value::from(value)));
}

/// Apply a world-space displacement to a numeric field with a zero default.
/// Unchanged coordinates keep their original precision and presence.
pub(super) fn shift_number(object: &mut Map<String, Value>, key: &str, delta: f32) {
    if delta != 0.0 {
        let value = object.get(key).and_then(Value::as_f64).unwrap_or_default();
        drop(object.insert(key.into(), Value::from(value + f64::from(delta))));
    }
}

pub(in crate::editor) fn object_mut(
    raw: &mut Value,
    id: ObjectId,
) -> Result<&mut Map<String, Value>, String> {
    let (collection, index) = id.collection();
    array_mut(raw, collection)?
        .get_mut(index)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| "The selected object no longer exists".into())
}

pub(in crate::editor) fn array_mut<'a>(
    raw: &'a mut Value,
    collection: &str,
) -> Result<&'a mut Vec<Value>, String> {
    let root = raw.as_object_mut().ok_or("Scene must be a JSON object")?;
    root.entry(collection)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| format!("Unsupported scene collection: {collection}"))
}

/// Install an exact built-in mechanism on a new, passive placement. An active
/// prop must not silently lose its authored locks, bindings or custom state.
pub(in crate::editor) fn apply_mechanism_preset(
    raw: &mut Value,
    id: ObjectId,
    model: &str,
) -> Result<(), String> {
    let candidate = if model == crate::engine::escalator::MODEL {
        Some(serde_json::json!({
            "display_name": "Mall escalator",
            "escalator": {},
            "solid": false,
            "occludes": false,
            "components": [
                { "component": "interactable", "reach": 2.2_f32, "prompt": "Toggle escalator" },
                { "component": "animation", "clip": crate::engine::escalator::CLIP, "looped": true, "playing": false }
            ],
            "bindings": [{
                "on": "interact",
                "actions": [{ "action": "toggle_animation", "clip": crate::engine::escalator::CLIP }]
            }]
        }))
    } else {
        panel_preset(model)
            .or_else(|| laboratory_preset(model))
            .or_else(|| crate::engine::animated_door::preset(model))
            .or_else(|| crate::game::audio::christmas::music_box_preset(model))
    };
    let Some(preset) = candidate else {
        return Ok(());
    };
    let object = object_mut(raw, id)?;
    if object.get("animated_door").is_some()
        || object.get("escalator").is_some_and(Value::is_object)
        || object.get("electrical_panel").is_some_and(Value::is_object)
        || ["components", "bindings"].iter().any(|key| {
            object
                .get(*key)
                .and_then(Value::as_array)
                .is_some_and(|items| !items.is_empty())
        })
    {
        return Err(
            "Place a new mechanism preset instead of replacing an active gameplay object".into(),
        );
    }
    for key in [
        "animated_door",
        "escalator",
        "electrical_panel",
        "components",
        "bindings",
        "display_name",
        "occludes",
        "size",
        "solid",
    ] {
        if let Some(value) = preset.get(key) {
            drop(object.insert(key.into(), value.clone()));
        }
    }
    Ok(())
}

fn laboratory_preset(model: &str) -> Option<Value> {
    match model {
        crate::engine::entities::volumes::PRESSURE_PLATE => Some(serde_json::json!({
            "animated_door": {
                "clip": "depress",
                "boxes": [{
                    "node":"plate_base", "center":[0,0.021_f32,0],
                    "size":[0.88_f32,0.042_f32,0.88_f32], "grounding":true
                }]
            },
            "occludes":false,
            "solid":false,
            "components":[{"component":"animation","clip":"depress"}],
            "bindings":[
                {"on":"enter_volume","actions":[{"action":"open"}]},
                {"on":"exit_volume","actions":[{"action":"close"}]}
            ]
        })),
        "laboratory:indicator" => Some(serde_json::json!({
            "components":[{"component":"light","enabled":false,"switchable":true}]
        })),
        _ => None,
    }
}

fn panel_preset(model: &str) -> Option<Value> {
    (model == crate::engine::electrical_panel::MODEL).then(|| {
        serde_json::json!({
            "display_name": "Electrical Panel",
            "electrical_panel": {},
            "solid": true,
            "size": crate::engine::electrical_panel::SIZE,
            "components": [
                { "component": "interactable", "reach": 1.8_f32, "prompt": "Toggle panel lever" }
            ]
        })
    })
}
