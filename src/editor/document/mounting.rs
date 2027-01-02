//! Explicit surface mounting. Numeric edits remain unconstrained so intentional
//! embedded scenery can be saved without a later transform silently repairing it.

use glam::{EulerRot, Quat, Vec2, Vec3};

use super::{Document, ObjectId, Transform, objects};
use crate::engine::assets::AssetCatalog;
use crate::engine::level::PropDef;
use crate::engine::level::{
    CeilingProfileDef, LevelDef, LevelSurfaces, LightMount, RoomDef, WallAxis, WallDef, WallFrame,
    WallSegmentDef,
};
use crate::engine::loader::PropCatalog;
use crate::engine::props::LoadedPropAsset;
use crate::engine::props::PropAssets;
use crate::engine::spatial::Aabb;
use std::sync::Arc;

/// Two millimetres separate mounting backs from their carrier, beyond the
/// geometry checker's 1.5 mm coplanarity tolerance without visible floating.
pub(in crate::editor) const CLEARANCE: f32 = 0.002;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::editor) enum Target {
    Floor,
    Ceiling,
    Wall,
    BackWall,
}

impl Target {
    pub(in crate::editor) const fn label(self) -> &'static str {
        match self {
            Self::Floor => "Floor",
            Self::Ceiling => "Ceiling",
            Self::Wall => "Near wall face",
            Self::BackWall => "Far wall face",
        }
    }

    pub(in crate::editor) fn for_object(
        level: &LevelDef,
        id: ObjectId,
    ) -> Result<&'static [Self], String> {
        match id {
            ObjectId::Prop(_) => Ok(&[Self::Floor, Self::Ceiling, Self::Wall, Self::BackWall]),
            ObjectId::Light(index) => {
                match level.ceiling_lights.get(index).map(|light| light.mount) {
                    Some(LightMount::Ceiling) => Ok(&[Self::Ceiling]),
                    Some(LightMount::Wall) => Ok(&[Self::Wall, Self::BackWall]),
                    None => Err("The fixture no longer exists.".into()),
                }
            }
            ObjectId::Decal(_)
            | ObjectId::Column(_)
            | ObjectId::Pillar(_)
            | ObjectId::ArcWall(_)
            | ObjectId::Room(_)
            | ObjectId::Wall(_)
            | ObjectId::WallSegment(_)
            | ObjectId::Ramp(_)
            | ObjectId::FloorRegion(_)
            | ObjectId::Audio(_)
            | ObjectId::Door(_)
            | ObjectId::Trigger(_)
            | ObjectId::FogRegion(_)
            | ObjectId::GroundFog(_)
            | ObjectId::SpawnPoint(_) => Err("Select a prop or fixture to mount.".into()),
        }
    }
}

/// The catalog housing is measured once when starting native placement.
pub(in crate::editor) struct FixturePlacement {
    pub id: String,
    pub mount: LightMount,
    pub(in crate::editor) bounds: Aabb,
}

impl FixturePlacement {
    pub(in crate::editor) fn new(
        id: String,
        catalog: &AssetCatalog,
        load: impl FnOnce(&str) -> Result<Arc<LoadedPropAsset>, String>,
    ) -> Result<Self, String> {
        if catalog.get(&id).is_none_or(|entry| !entry.is_light()) {
            return Err("Choose an installed light fixture first.".into());
        }
        let mount = fixture_mount(&id);
        let bounds = fixture_bounds(&id, mount, catalog, load)?;
        Ok(Self { id, mount, bounds })
    }

    pub(in crate::editor) fn ceiling(
        &self,
        doc: &Document,
        [x, y, z]: [f32; 3],
        step: Option<f32>,
        catalog: &AssetCatalog,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        use crate::engine::lighting::{FixtureKind, fixture_profile};
        let surfaces = LevelSurfaces::new(doc.level());
        let distance =
            |room: &RoomDef| (room.floor_y + surfaces.walkable_offset_in(room, x, z) - y).abs();
        let room = surfaces
            .rooms()
            .iter()
            .filter(|room| room.contains(x, z))
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .ok_or("Point at a room floor below the ceiling")?;
        let material = room
            .ceiling_material
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| doc.level().defaults.ceiling.trim());
        // Resolve a panel's material grid once, before checking the housing
        // against this particular storey. Free placement stays exact.
        let (anchor, spacing) = if step.is_some()
            && fixture_profile(&self.id).kind == FixtureKind::FluorescentPanel
            && let Some(entry) = catalog.get(material)
        {
            let period = entry
                .grid_metres
                .or(entry.tile_metres)
                .unwrap_or(crate::engine::assets::DEFAULT_TILE_METRES);
            (
                crate::engine::level::ceiling_grid_centre(room, x, z, period),
                None,
            )
        } else {
            ((x, z), step)
        };
        let pose = fit_ceiling(
            room,
            Transform {
                position: [anchor.0, room.eave_y(), anchor.1],
                size: [0.5; 3],
                yaw_degrees: 0.0,
                pitch_degrees: 0.0,
                roll_degrees: 0.0,
            },
            self.bounds,
            spacing,
            Quat::IDENTITY,
        )?;
        self.candidate(doc, pose.position, pose.yaw_degrees)
    }

    pub(in crate::editor) fn wall(
        &self,
        doc: &Document,
        id: ObjectId,
        ray: (Vec3, Vec3),
        step: Option<f32>,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        if let ObjectId::WallSegment(index) = id {
            let (position, yaw) = segment_hit(doc.level(), index, ray, self.bounds, step)?;
            return self.candidate(doc, position.to_array(), yaw);
        }
        let ObjectId::Wall(wall) = id else {
            return Err("Choose a wall face".into());
        };
        let carrier = doc
            .level()
            .walls
            .get(wall)
            .ok_or("Wall is no longer visible")?;
        let (face, yaw, at) = super::wall_edit::broad_wall_face(carrier, ray)?;
        let hw = self.bounds.min[0].abs().max(self.bounds.max[0].abs());
        let hh = self.bounds.min[1].abs().max(self.bounds.max[1].abs());
        let fitted = super::signs::fit_wall_footprint(doc.level(), wall, face, at, step, (hw, hh))
            .map_err(|_footprint| "Choose a solid wall area large enough for the fixture")?;
        if fitted.distance(at) > step.unwrap_or(0.0).max(hw.max(hh)) + CLEARANCE {
            return Err("Point closer to a clear area on this wall".into());
        }
        let position = Vec3::from_array(face.normal())
            .mul_add(Vec3::splat(CLEARANCE - self.bounds.min[2]), fitted);
        self.candidate(doc, position.to_array(), yaw)
    }

    fn candidate(
        &self,
        doc: &Document,
        position: [f32; 3],
        yaw: f32,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let mut raw = doc.raw().clone();
        let id = objects::add(
            &mut raw,
            doc.level(),
            super::ObjectKind::Light,
            position,
            Some(&self.id),
        )?;
        let fixture = objects::object_mut(&mut raw, id)?;
        drop(fixture.insert("y".into(), serde_json::json!(position[1])));
        drop(fixture.insert("mount".into(), serde_json::json!(self.mount)));
        if yaw != 0.0 {
            drop(fixture.insert("rotation_degrees".into(), serde_json::json!(yaw)));
        }
        Ok((raw, id))
    }
}

/// The catalog housing family determines its intended carrier.
pub(in crate::editor) fn fixture_mount(id: &str) -> LightMount {
    use crate::engine::lighting::{FixtureKind, fixture_profile};
    if fixture_profile(id).kind == FixtureKind::WallSconce {
        LightMount::Wall
    } else {
        LightMount::Ceiling
    }
}

impl Document {
    /// Mounts a prop to its floor or a fixture to its declared ceiling/wall.
    /// The actual model bounds, mounting back and carrier normal determine the
    /// origin; optional snapping affects only the carrier's tangent coordinates.
    ///
    /// # Errors
    /// Missing carriers/models or a mounting footprint that cannot fit are
    /// refused atomically. Gabled fixture mounts require manual placement since
    /// the fixture source contract represents yaw only.
    pub fn mount_to_surface(&mut self, id: ObjectId, snap_step: Option<f32>) -> Result<(), String> {
        if snap_step.is_some_and(|step| !step.is_finite() || step <= 0.0) {
            return Err("Mount snapping needs a positive finite step".into());
        }
        if matches!(id, ObjectId::Decal(_)) {
            return self.mount_sign(id, snap_step);
        }
        let edited = candidate_with_step(self.level(), self.raw(), id, snap_step)?;
        self.accept_edit(edited)
    }
}

fn mounted_transform(
    level: &LevelDef,
    id: ObjectId,
    current: Transform,
    target: Target,
    snap_step: Option<f32>,
    bounds: Aabb,
) -> Result<Transform, String> {
    match id {
        ObjectId::Prop(index) => {
            let prop = level
                .props
                .get(index)
                .ok_or("The selected prop no longer exists")?;
            if prop.span.is_some() || prop.float.is_some() {
                return Err("Fitted spans and floating props own their mounting pose; use their authored placement".into());
            }
            if target == Target::Floor {
                return floor_mount(level, current, bounds, snap_step);
            }
            if prop.animated_door.is_some()
                || prop.escalator.is_some()
                || prop.electrical_panel.is_some()
            {
                return Err("Use this articulated model's own placement tool.".into());
            }
            mount_prop(level, current, bounds, target, snap_step)
        }
        ObjectId::Light(index) => {
            let fixture = level
                .ceiling_lights
                .get(index)
                .ok_or("The selected fixture no longer exists")?;
            if fixture_mount(&fixture.fixture) != fixture.mount {
                return Err("Choose a fixture family matching the carrier: wall sconces mount to walls; ceiling housings mount to ceilings".into());
            }
            match fixture.mount {
                LightMount::Ceiling => ceiling_mount(level, current, bounds, snap_step),
                LightMount::Wall => wall_mount(
                    level,
                    current,
                    bounds,
                    snap_step,
                    target == Target::BackWall,
                ),
            }
        }
        ObjectId::Decal(_)
        | ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
        | ObjectId::WallSegment(_)
        | ObjectId::Ramp(_)
        | ObjectId::FloorRegion(_)
        | ObjectId::Audio(_)
        | ObjectId::Door(_)
        | ObjectId::Trigger(_)
        | ObjectId::FogRegion(_)
        | ObjectId::GroundFog(_)
        | ObjectId::SpawnPoint(_) => {
            Err("Surface mounting belongs to props and light fixtures".into())
        }
    }
}

pub(in crate::editor) fn measure(
    level: &LevelDef,
    id: ObjectId,
    catalog: &AssetCatalog,
    load: impl FnOnce(&str) -> Result<Arc<LoadedPropAsset>, String>,
) -> Result<Aabb, String> {
    if let ObjectId::Prop(index) = id {
        let prop = level.props.get(index).ok_or("Select an existing model.")?;
        return model_bounds(&prop.model, prop.size, catalog, load);
    }
    if let ObjectId::Light(index) = id {
        let light = level
            .ceiling_lights
            .get(index)
            .ok_or("Select an existing fixture.")?;
        return fixture_bounds(&light.fixture, light.mount, catalog, load);
    }
    Err("Select a prop or fixture to mount.".into())
}

/// Analysis uses the same contact calculation as the tool, without creating
/// an edit or cloning the scene for each object that might need a correction.
pub(in crate::editor) fn floor_contact(
    level: &LevelDef,
    index: usize,
    catalog: &AssetCatalog,
    assets: &mut PropAssets,
) -> Result<f32, String> {
    let id = ObjectId::Prop(index);
    let bounds = measure(level, id, catalog, |path| assets.resolve(path))?;
    let current = objects::transform(level, id)?;
    Ok(floor_mount(level, current, bounds, None)?.position[1])
}

pub(in crate::editor) fn prop_bounds(
    model: &str,
    catalog: &AssetCatalog,
    load: impl FnOnce(&str) -> Result<Arc<LoadedPropAsset>, String>,
) -> Result<Aabb, String> {
    model_bounds(model, None, catalog, load)
}

pub(super) fn seat_new_model(
    level: &LevelDef,
    raw: &mut serde_json::Value,
    id: ObjectId,
    catalog: &AssetCatalog,
    step: Option<f32>,
    load: impl FnOnce(&str) -> Result<Arc<LoadedPropAsset>, String>,
) -> Result<(), String> {
    let model = objects::object_mut(raw, id)?
        .get("model")
        .and_then(serde_json::Value::as_str)
        .ok_or("Choose a model to place.")?;
    let bounds = prop_bounds(model, catalog, load)?;
    seat_candidate(level, raw, id, step, bounds)
}

pub(super) fn seat_candidate(
    level: &LevelDef,
    raw: &mut serde_json::Value,
    id: ObjectId,
    step: Option<f32>,
    bounds: Aabb,
) -> Result<(), String> {
    let record = objects::object_mut(raw, id)?;
    let prop: PropDef = serde_json::from_value(serde_json::Value::Object(record.clone()))
        .map_err(|error| format!("Cannot place this model: {error}"))?;
    if prop.span.is_some() || prop.float.is_some() {
        return Ok(());
    }
    let initial = objects::prop_transform(&prop);
    let pose = floor_mount(level, initial, bounds, step)?;
    objects::write_prop_transform(record, initial, pose);
    Ok(())
}

fn fixture_bounds(
    fixture: &str,
    mount: LightMount,
    catalog: &AssetCatalog,
    load: impl FnOnce(&str) -> Result<Arc<LoadedPropAsset>, String>,
) -> Result<Aabb, String> {
    let profile = crate::engine::lighting::fixture_profile(fixture);
    if let Some(model) = crate::engine::lighting::fixture_model_id(fixture) {
        let mut bounds = model_bounds(model, None, catalog, load)?;
        bounds.min[1] += profile.model_offset_y;
        bounds.max[1] += profile.model_offset_y;
        return Ok(bounds);
    }
    Ok(match mount {
        LightMount::Ceiling => Aabb {
            min: [-profile.half_width, -0.1, -profile.half_depth],
            max: [profile.half_width, 0.0, profile.half_depth],
        },
        LightMount::Wall => Aabb {
            min: [-profile.half_width, -0.1, 0.0],
            max: [profile.half_width, 0.1, 0.11],
        },
    })
}

fn model_bounds(
    model: &str,
    size_override: Option<[f32; 3]>,
    catalog: &AssetCatalog,
    load: impl FnOnce(&str) -> Result<Arc<LoadedPropAsset>, String>,
) -> Result<Aabb, String> {
    let definition = catalog
        .placeable(model)
        .ok_or_else(|| format!("Missing installed model {model}"))?;
    if let Some(model_path) = definition.model.as_deref() {
        let asset = load(model_path)
            .map_err(|error| format!("Cannot measure mounting model {model_path}: {error}"))?;
        let (min, max) = asset
            .model
            .bounds()
            .ok_or("Mounting model contains no finite geometry")?;
        Ok(Aabb { min, max })
    } else {
        let size = size_override
            .or(definition.size)
            .ok_or("No dimensions available for this model.")?;
        Ok(Aabb {
            min: [-size[0] * 0.5, 0.0, -size[2] * 0.5],
            max: [size[0] * 0.5, size[1], size[2] * 0.5],
        })
    }
}

fn snapped(value: f32, step: Option<f32>) -> f32 {
    step.map_or(value, |spacing| (value / spacing).round() * spacing)
}

fn corners(bounds: Aabb) -> impl Iterator<Item = Vec3> {
    [bounds.min[0], bounds.max[0]]
        .into_iter()
        .flat_map(move |x| {
            [bounds.min[1], bounds.max[1]]
                .into_iter()
                .flat_map(move |y| {
                    [bounds.min[2], bounds.max[2]]
                        .into_iter()
                        .map(move |z| Vec3::new(x, y, z))
                })
        })
}

fn floor_mount(
    level: &LevelDef,
    mut transform: Transform,
    bounds: Aabb,
    snap_step: Option<f32>,
) -> Result<Transform, String> {
    let surfaces = LevelSurfaces::new(level);
    let x = snapped(transform.position[0], snap_step);
    let z = snapped(transform.position[2], snap_step);
    let source_base = surfaces
        .floor_y_at(x, z)
        .ok_or("Place the prop over a room surface before mounting it")?;
    let reference_y = source_base + transform.position[1];
    transform.position = [x, 0.0, z];
    let candidates = surfaces.rooms().iter().filter(|room| room.contains(x, z));
    let height = |room: &RoomDef| room.floor_y + surfaces.walkable_offset_in(room, x, z);
    let distance = |room: &RoomDef| (height(room) - reference_y).abs();
    let carrier = candidates
        .clone()
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .ok_or("Place the prop over a room surface before mounting it")?;
    let mount = |room: &RoomDef| mount_on_floor(&surfaces, room, transform, bounds, source_base);
    let result = mount(carrier);
    if result.is_err() {
        // At a flush join the same pivot can belong to a slope and a
        // level deck. Accept the one that actually bears all four corners.
        for room in candidates
            .filter(|r| !std::ptr::eq(*r, carrier) && (height(r) - height(carrier)).abs() <= 0.0001)
        {
            if let Ok(fit) = mount(room) {
                return Ok(fit);
            }
        }
    }
    result
}

fn mount_on_floor(
    surfaces: &LevelSurfaces<'_>,
    carrier: &RoomDef,
    mut transform: Transform,
    bounds: Aabb,
    source_base: f32,
) -> Result<Transform, String> {
    let [x, _, z] = transform.position;
    let (offset, slope) = surfaces.walkable_surface_in(carrier, x, z);
    let floor = carrier.floor_y + offset;
    let normal = slope.map_or(Vec3::Y, |ramp| {
        let (dx, dz) = match ramp.axis() {
            WallAxis::X => (ramp.rise / ramp.width, 0.0),
            WallAxis::Z => (0.0, ramp.rise / ramp.depth),
        };
        Vec3::new(-dx, 1.0, -dz).normalize()
    });
    let authored = pose_rotation(transform);
    let rotation =
        if slope.is_some() && transform.pitch_degrees == 0.0 && transform.roll_degrees == 0.0 {
            let tilted = Quat::from_rotation_arc(Vec3::Y, normal).mul_quat(authored);
            let (yaw, pitch, roll) = tilted.to_euler(EulerRot::YXZ);
            transform.yaw_degrees = yaw.to_degrees();
            transform.pitch_degrees = pitch.to_degrees();
            transform.roll_degrees = roll.to_degrees();
            tilted
        } else {
            authored
        };
    let mut lift = f32::NEG_INFINITY;
    for point in corners(bounds) {
        let relative = rotation.mul_vec3(Vec3::from_array(
            point
                .to_array()
                .map(|coordinate| coordinate * transform.size[0]),
        ));
        let world = Vec3::new(x + relative.x, floor + relative.y, z + relative.z);
        let Some(owner) = surfaces.rooms().iter().find(|room| {
            room.contains(world.x, world.z) && (room.floor_y - carrier.floor_y).abs() <= 0.0001
        }) else {
            return Err("The model footprint extends beyond its supporting surface; adjust manually or move it inward".into());
        };
        let support = owner.floor_y + surfaces.walkable_offset_in(owner, world.x, world.z);
        let expected_support =
            floor - normal.x.mul_add(relative.x, normal.z * relative.z) / normal.y;
        if (support - expected_support).abs() > 0.002 {
            return Err("The model footprint crosses a surface step or slope boundary; move it onto one surface or adjust manually".into());
        }
        lift = lift.max(support - world.y);
    }
    transform.position[1] = floor - source_base + lift + CLEARANCE;
    Ok(transform)
}

fn pose_rotation(pose: Transform) -> Quat {
    Quat::from_euler(
        EulerRot::YXZ,
        pose.yaw_degrees.to_radians(),
        pose.pitch_degrees.to_radians(),
        pose.roll_degrees.to_radians(),
    )
}

fn mount_prop(
    level: &LevelDef,
    mut pose: Transform,
    bounds: Aabb,
    target: Target,
    step: Option<f32>,
) -> Result<Transform, String> {
    let surfaces = LevelSurfaces::new(level);
    let [x, offset, z] = pose.position;
    pose.position[1] = surfaces.floor_y_at(x, z).unwrap_or(0.0) + offset;
    let wall = matches!(target, Target::Wall | Target::BackWall);
    if wall {
        // Align local +Z with the chosen surface normal. Keep both authored
        // tilt angles when computing the complete back and tangent extent.
        pose.yaw_degrees = 0.0;
    }
    let local = glam::Mat4::from_scale_rotation_translation(
        Vec3::splat(pose.size[0]),
        pose_rotation(pose),
        Vec3::ZERO,
    );
    let envelope = crate::engine::spatial::transform_bounds(&bounds, &local);
    let mut result = if wall {
        wall_mount(level, pose, envelope, step, target == Target::BackWall)?
    } else {
        let owner = level
            .rooms
            .iter()
            .filter(|room| room.contains(x, z) && room.floor_y <= pose.position[1] + CLEARANCE)
            .min_by(|a, b| {
                (a.floor_y - pose.position[1])
                    .abs()
                    .total_cmp(&(b.floor_y - pose.position[1]).abs())
            })
            .ok_or("Place the prop within a room below its ceiling.")?;
        pose.position[1] = owner.ceiling_y_at(x, z);
        fit_ceiling(owner, pose, envelope, step, Quat::IDENTITY)?
    };
    let [px, y, pz] = result.position;
    // Props store a local offset. The pivot can cross a storey boundary
    // while fitting a back plane, so resolve the base again at the final XZ.
    result.position[1] = y - surfaces.floor_y_at(px, pz).unwrap_or(0.0);
    Ok(result)
}

fn ceiling_mount(
    level: &LevelDef,
    transform: Transform,
    bounds: Aabb,
    snap_step: Option<f32>,
) -> Result<Transform, String> {
    let [x, _, z] = transform.position;
    let room = level
        .rooms
        .iter()
        .filter(|room| room.contains(x, z))
        .min_by(|a, b| {
            (a.ceiling_y_at(x, z) - transform.position[1])
                .abs()
                .total_cmp(&(b.ceiling_y_at(x, z) - transform.position[1]).abs())
        })
        .ok_or("Place the fixture below a room ceiling before mounting it")?;
    let rotation = if crate::engine::lighting::fixture_is_turned(transform.yaw_degrees) {
        Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2)
    } else {
        Quat::IDENTITY
    };
    fit_ceiling(room, transform, bounds, snap_step, rotation)
}

fn fit_ceiling(
    room: &RoomDef,
    mut transform: Transform,
    bounds: Aabb,
    step: Option<f32>,
    rotation: Quat,
) -> Result<Transform, String> {
    if room.ceiling.is_open() {
        return Err("This room is open to the sky. Choose a room with a ceiling.".into());
    }
    if !matches!(room.ceiling, CeilingProfileDef::Flat) {
        return Err(
            "This model needs a flat ceiling. Use an exact pose for a pitched roof.".into(),
        );
    }
    let [original_x, _, original_z] = transform.position;
    let (x, z) = step.map_or((original_x, original_z), |spacing| {
        let (u, v) = room.ceiling_tile_local(original_x, original_z);
        room.ceiling_tile_world(snapped(u, Some(spacing)), snapped(v, Some(spacing)))
    });
    let mut top = f32::NEG_INFINITY;
    for point in corners(bounds) {
        let relative = rotation.mul_vec3(point);
        if !room.contains(x + relative.x, z + relative.z) {
            return Err(
                "The model extends beyond this ceiling. Move it inward or adjust manually".into(),
            );
        }
        top = top.max(relative.y);
    }
    transform.position = [x, room.ceiling_y_at(x, z) - top - CLEARANCE, z];
    Ok(transform)
}

fn wall_mount(
    level: &LevelDef,
    mut transform: Transform,
    bounds: Aabb,
    snap_step: Option<f32>,
    opposite: bool,
) -> Result<Transform, String> {
    let surfaces = LevelSurfaces::new(level);
    let origin = Vec3::from_array(transform.position);
    // Select a geometric carrier first. An opening on that carrier must not
    // silently transfer a light to the next wall across the room.
    let carriers = level
        .walls
        .iter()
        .map(Carrier::Axis)
        .chain(level.wall_segments.iter().map(Carrier::Segment));
    let (wall, right, _) = carriers
        .filter_map(|wall| {
            let (frame, base) = wall.frame()?;
            let local = frame.local(Vec2::new(origin.x, origin.z));
            let along = local.x.clamp(0.0, frame.length);
            let near = local.y >= 0.0;
            let across = if near {
                frame.half_thickness
            } else {
                -frame.half_thickness
            };
            let roof = match wall {
                Carrier::Axis(axis) => {
                    base + axis
                        .height
                        .unwrap_or_else(|| surfaces.clear_ceiling_height_along(axis, along))
                }
                Carrier::Segment(segment) => surfaces
                    .segment_slices(segment)
                    .into_iter()
                    .find(|part| (part.start..=part.end).contains(&along))?
                    .top_at(frame.point(along, across)),
            };
            if origin.y < base - CLEARANCE || origin.y > roof + CLEARANCE {
                return None;
            }
            Some((
                wall,
                near ^ opposite,
                (local.x - along).hypot(local.y - across),
            ))
        })
        .min_by(|a, b| a.2.total_cmp(&b.2))
        .ok_or("No wall at this height. Choose a position on the same storey.")?;
    let (position, yaw) = fit_back(&surfaces, wall, origin, bounds, right, snap_step)
        .or_else(|| {
            let Carrier::Axis(axis) = wall else { return None };
            crate::engine::level::construction::recess_mount_carriers(axis)
                .iter().filter(|back| back.axis() == axis.axis()).find_map(|back| fit_back(&surfaces, Carrier::Axis(back), origin, bounds, right, snap_step))
        })
        .ok_or("The nearest wall cannot support this footprint. Move clear of openings, edges and the roof.")?;
    transform.position = position.to_array();
    transform.yaw_degrees = yaw;
    Ok(transform)
}

impl Document {
    pub(in crate::editor) fn switch_candidate(
        &self,
        wall_id: ObjectId,
        ray: (Vec3, Vec3),
        bounds: Aabb,
        step: Option<f32>,
        catalog: &AssetCatalog,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let surfaces = LevelSurfaces::new(self.level());
        let (position, yaw) = if let ObjectId::WallSegment(index) = wall_id {
            segment_hit(self.level(), index, ray, bounds, step)?
        } else {
            let ObjectId::Wall(index) = wall_id else {
                return Err("Choose a wall face".into());
            };
            let wall = self
                .level()
                .walls
                .get(index)
                .ok_or("The wall is no longer present.")?;
            let (face, _, hit) = super::wall_edit::broad_wall_face(wall, ray)?;
            let [x, _, z] = face.normal();
            let right = WallFrame::axis(wall).normal.dot(Vec2::new(x, z)) > 0.0;
            fit_back(&surfaces, Carrier::Axis(wall), hit, bounds, right, step)
                .ok_or("Point at a solid wall face clear of edges and openings.")?
        };
        let offset = position.y - surfaces.floor_y_at(position.x, position.z).unwrap_or(0.0);
        let (mut raw, id) = self.catalog_add_candidate(
            super::ObjectKind::Prop,
            [position.x, offset, position.z],
            Some(crate::editor::tools::lighting::WALL_SWITCH),
            catalog,
        )?;
        if yaw != 0.0 {
            objects::set_number(objects::object_mut(&mut raw, id)?, "rotation_degrees", yaw);
        }
        Ok((raw, id))
    }
}

#[derive(Clone, Copy)]
enum Carrier<'a> {
    Axis(&'a WallDef),
    Segment(&'a WallSegmentDef),
}

impl Carrier<'_> {
    fn frame(self) -> Option<(WallFrame, f32)> {
        match self {
            Self::Axis(wall) => Some((WallFrame::axis(wall), wall.y)),
            Self::Segment(wall) => Some((wall.frame()?, wall.y)),
        }
    }
}

pub(in crate::editor) fn segment_hit(
    level: &LevelDef,
    index: usize,
    (origin, direction): (Vec3, Vec3),
    bounds: Aabb,
    step: Option<f32>,
) -> Result<(Vec3, f32), String> {
    let wall = level
        .wall_segments
        .get(index)
        .ok_or("The wall is no longer present.")?;
    let frame = wall.frame().ok_or("Choose two distinct endpoints.")?;
    let side = frame.local(Vec2::new(origin.x, origin.z)).y;
    let approach = frame.normal.dot(Vec2::new(direction.x, direction.z));
    if side.abs() < frame.half_thickness || approach.abs() < f32::EPSILON {
        return Err("Point at the long face, clear of the wall ends.".into());
    }
    let distance = (frame.half_thickness.copysign(side) - side) / approach;
    if !distance.is_finite() || distance < 0.0 {
        return Err("Point at the front of the chosen face.".into());
    }
    let hit = direction.mul_add(Vec3::splat(distance), origin);
    let along = frame.local(Vec2::new(hit.x, hit.z)).x;
    if !(0.0..=frame.length).contains(&along) {
        return Err("Point at a long face, away from the cap.".into());
    }
    fit_back(
        &LevelSurfaces::new(level),
        Carrier::Segment(wall),
        hit,
        bounds,
        side >= 0.0,
        step,
    )
    .ok_or_else(|| "The footprint needs a solid wall clear of the ends, floor and roof.".into())
}

fn fit_back(
    surfaces: &LevelSurfaces<'_>,
    carrier: Carrier<'_>,
    origin: Vec3,
    bounds: Aabb,
    right: bool,
    snap_step: Option<f32>,
) -> Option<(Vec3, f32)> {
    let (frame, base) = carrier.frame()?;
    let along = snapped(frame.local(Vec2::new(origin.x, origin.z)).x, snap_step);
    let y = snapped(origin.y, snap_step).max(base - bounds.min[1]);
    // Local +Z faces out of the wall. Local +X points down the run on
    // the right side and up the run on the left, including asymmetric pivots.
    let (left, end) = if right {
        (along + bounds.min[0], along + bounds.max[0])
    } else {
        (along - bounds.max[0], along - bounds.min[0])
    };
    let (low, high) = (y + bounds.min[1], y + bounds.max[1]);
    let supported = match carrier {
        Carrier::Axis(wall) => surfaces.wall_supports_footprint(
            wall,
            &surfaces.wall_mount_slices(wall),
            right == (wall.axis() == WallAxis::X),
            [left, end],
            [low, high],
        ),
        Carrier::Segment(wall) => {
            surfaces.segment_supports_footprint(wall, right, (left, end), (low, high))
        }
    };
    if !supported {
        return None;
    }
    let normal = if right {
        frame.normal
    } else {
        Vec2::new(-frame.normal.x, -frame.normal.y)
    };
    let yaw = normal.x.atan2(normal.y).to_degrees().rem_euclid(360.0);
    let depth = frame.half_thickness + CLEARANCE - bounds.min[2];
    let face = frame.point(along, if right { depth } else { -depth });
    Some((Vec3::new(face.x, y, face.y), yaw))
}

/// Preview the existing surface mount operation without touching history.
pub(in crate::editor) fn candidate(
    level: &LevelDef,
    raw: &serde_json::Value,
    id: ObjectId,
) -> Result<serde_json::Value, String> {
    candidate_with_step(level, raw, id, None)
}

pub(super) fn candidate_with_step(
    level: &LevelDef,
    raw: &serde_json::Value,
    id: ObjectId,
    step: Option<f32>,
) -> Result<serde_json::Value, String> {
    let target = Target::for_object(level, id)?
        .first()
        .copied()
        .ok_or("No mounting surface")?;
    let catalog = PropCatalog::load_default();
    let bounds = measure(level, id, catalog.assets(), |path| {
        PropAssets::load_default().resolve(path)
    })?;
    fit(level, raw, id, target, step, bounds)
}

pub(in crate::editor) fn fit(
    level: &LevelDef,
    raw: &serde_json::Value,
    id: ObjectId,
    target: Target,
    step: Option<f32>,
    bounds: Aabb,
) -> Result<serde_json::Value, String> {
    if !Target::for_object(level, id)?.contains(&target) {
        return Err("The selected model does not fit this carrier type.".into());
    }
    if step.is_some_and(|value| !value.is_finite() || value <= 0.0) {
        return Err("Mount snapping needs a positive finite step.".into());
    }
    let pose = mounted_transform(
        level,
        id,
        objects::transform(level, id)?,
        target,
        step,
        bounds,
    )?;
    let mut result = raw.clone();
    objects::set_transform(&mut result, level, id, pose)?;
    if matches!(id, ObjectId::Light(_)) {
        // A manually fitted position already incorporates the local tile frame.
        drop(objects::object_mut(&mut result, id)?.insert("align".into(), "none".into()));
    }
    Ok(result)
}
