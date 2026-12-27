//! Explicit surface mounting. Numeric edits remain unconstrained so intentional
//! embedded scenery can be saved without a later transform silently repairing it.

use glam::{EulerRot, Quat, Vec3};

use super::{Document, ObjectId, Transform, objects};
use crate::engine::level::{
    CeilingProfileDef, LevelDef, LevelSurfaces, LightMount, RoomDef, WallAxis,
};
use crate::engine::loader::PropCatalog;
use crate::engine::props::PropAssets;
use crate::engine::spatial::Aabb;

/// Two millimetres separate mounting backs from their carrier, beyond the
/// geometry checker's 1.5 mm coplanarity tolerance without visible floating.
const CLEARANCE: f32 = 0.002;

/// The catalog housing is measured once when starting native placement.
pub(in crate::editor) struct FixturePlacement {
    pub id: String,
    pub mount: LightMount,
    bounds: Aabb,
}

impl FixturePlacement {
    pub(in crate::editor) fn new(id: String) -> Result<Self, String> {
        let mount = fixture_mount(&id);
        let bounds = fixture_bounds(
            &id,
            mount,
            &PropCatalog::load_default(),
            &mut PropAssets::load_default(),
        )?;
        Ok(Self { id, mount, bounds })
    }

    pub(in crate::editor) fn ceiling(
        &self,
        doc: &Document,
        at: [f32; 3],
        step: Option<f32>,
    ) -> Result<(serde_json::Value, ObjectId), String> {
        let room = doc
            .level()
            .rooms
            .iter()
            .filter(|room| {
                let (left, right, front, back) = room.bounds();
                (left..=right).contains(&at[0])
                    && (front..=back).contains(&at[2])
                    && room.floor_y <= at[1] + 0.05
            })
            .min_by(|a, b| {
                (a.floor_y - at[1])
                    .abs()
                    .total_cmp(&(b.floor_y - at[1]).abs())
            })
            .ok_or("Point at a room floor below the ceiling")?;
        let position = [at[0], room.ceiling_y_at(at[0], at[2]), at[2]];
        let pose = ceiling_mount(
            doc.level(),
            Transform {
                position,
                size: [0.5; 3],
                yaw_degrees: 0.0,
                pitch_degrees: 0.0,
                roll_degrees: 0.0,
            },
            self.bounds,
            step,
        )?;
        self.candidate(doc, pose.position, pose.yaw_degrees)
    }

    pub(in crate::editor) fn wall(
        &self,
        doc: &Document,
        wall: usize,
        ray: (Vec3, Vec3),
        step: Option<f32>,
    ) -> Result<(serde_json::Value, ObjectId), String> {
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
        let catalog = PropCatalog::load_default();
        let mut assets = PropAssets::load_default();
        let proposed = mounted_transform(
            self.level(),
            id,
            self.transform(id)?,
            snap_step,
            &catalog,
            &mut assets,
        )?;
        let mut edited = self.raw().clone();
        objects::set_transform(&mut edited, self.level(), id, proposed)?;
        if matches!(id, ObjectId::Light(_)) {
            // Explicit mounting owns the final point. Compiler grid alignment
            // must not subsequently move the housing off its checked carrier.
            drop(objects::object_mut(&mut edited, id)?.insert("align".into(), "none".into()));
        }
        self.accept_edit(edited)
    }
}

fn mounted_transform(
    level: &LevelDef,
    id: ObjectId,
    current: Transform,
    snap_step: Option<f32>,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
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
            let definition = catalog.get(&prop.model);
            let bounds = model_bounds(
                definition.model.as_deref(),
                prop.size.unwrap_or(definition.size),
                assets,
            )?;
            floor_mount(level, current, bounds, snap_step)
        }
        ObjectId::Light(index) => {
            let fixture = level
                .ceiling_lights
                .get(index)
                .ok_or("The selected fixture no longer exists")?;
            if fixture_mount(&fixture.fixture) != fixture.mount {
                return Err("Choose a fixture family matching the carrier: wall sconces mount to walls; ceiling housings mount to ceilings".into());
            }
            let bounds = fixture_bounds(&fixture.fixture, fixture.mount, catalog, assets)?;
            match fixture.mount {
                LightMount::Ceiling => ceiling_mount(level, current, bounds, snap_step),
                LightMount::Wall => wall_mount(level, current, bounds, snap_step),
            }
        }
        ObjectId::Decal(_)
        | ObjectId::Column(_)
        | ObjectId::Pillar(_)
        | ObjectId::ArcWall(_)
        | ObjectId::Room(_)
        | ObjectId::Wall(_)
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

fn fixture_bounds(
    fixture: &str,
    mount: LightMount,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
) -> Result<Aabb, String> {
    let profile = crate::engine::lighting::fixture_profile(fixture);
    if let Some(model) = crate::engine::lighting::fixture_model_id(fixture) {
        let definition = catalog.get(model);
        let mut bounds = model_bounds(definition.model.as_deref(), definition.size, assets)?;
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
    path: Option<&str>,
    size: [f32; 3],
    assets: &mut PropAssets,
) -> Result<Aabb, String> {
    if let Some(model_path) = path {
        let asset = assets
            .resolve(model_path)
            .map_err(|error| format!("Cannot measure mounting model {model_path}: {error}"))?;
        let (min, max) = asset
            .model
            .bounds()
            .ok_or("Mounting model contains no finite geometry")?;
        Ok(Aabb { min, max })
    } else {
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
    let rotation = Quat::from_rotation_arc(Vec3::Y, normal)
        .mul_quat(Quat::from_rotation_y(transform.yaw_degrees.to_radians()));
    let (yaw, pitch, roll) = rotation.to_euler(EulerRot::YXZ);
    transform.yaw_degrees = yaw.to_degrees();
    transform.pitch_degrees = pitch.to_degrees();
    transform.roll_degrees = roll.to_degrees();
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

fn ceiling_mount(
    level: &LevelDef,
    mut transform: Transform,
    bounds: Aabb,
    snap_step: Option<f32>,
) -> Result<Transform, String> {
    let x = snapped(transform.position[0], snap_step);
    let z = snapped(transform.position[2], snap_step);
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
    if !matches!(room.ceiling, CeilingProfileDef::Flat) {
        return Err("This fixture needs a flat mounting ceiling; use manual placement for a gable or open roof".into());
    }
    let rotation = if crate::engine::lighting::fixture_is_turned(transform.yaw_degrees) {
        Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2)
    } else {
        Quat::IDENTITY
    };
    let mut top = f32::NEG_INFINITY;
    for point in corners(bounds) {
        let relative = rotation.mul_vec3(point);
        if !room.contains(x + relative.x, z + relative.z) {
            return Err("The housing footprint extends beyond this ceiling; move it inward or adjust manually".into());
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
) -> Result<Transform, String> {
    let surfaces = LevelSurfaces::new(level);
    let origin = Vec3::from_array(transform.position);
    let mut best: Option<(f32, Vec3, f32)> = None;
    let backing = crate::engine::level::construction::recess_mount_carriers(level);
    for wall in level.walls.iter().chain(&backing) {
        let (x, z) = wall.min_corner();
        let (requested, faces) = match wall.axis() {
            WallAxis::X => (origin.x - x, [(Vec3::NEG_Z, 180.0_f32), (Vec3::Z, 0.0)]),
            WallAxis::Z => (origin.z - z, [(Vec3::NEG_X, 270.0), (Vec3::X, 90.0)]),
        };
        for slice in surfaces.wall_mount_slices(wall) {
            for (normal, yaw) in faces {
                // Local +X turns with the fixture. Fit the actual back
                // corners, including models with an off-centre origin.
                let [left, right] = if normal.z < 0.0 || normal.x > 0.0 {
                    [-bounds.max[0], -bounds.min[0]]
                } else {
                    [bounds.min[0], bounds.max[0]]
                };
                let low = slice.start - left;
                let high = slice.end - right;
                if low > high {
                    continue;
                }
                let along = snapped(requested, snap_step).clamp(low, high);
                let positive = normal.x > 0.0 || normal.z > 0.0;
                let Some([sill, lintel]) = surfaces.wall_face_limits(
                    wall,
                    &slice,
                    positive,
                    [along + left, along + right],
                ) else {
                    continue;
                };
                let bottom = sill - bounds.min[1];
                let top = lintel - bounds.max[1];
                if bottom > top {
                    continue;
                }
                let y = snapped(origin.y, snap_step).clamp(bottom, top);
                let across = if positive { wall.thickness() } else { 0.0 };
                let face = match wall.axis() {
                    WallAxis::X => Vec3::new(x + along, y, z + across),
                    WallAxis::Z => Vec3::new(x + across, y, z + along),
                };
                let offset = CLEARANCE - bounds.min[2];
                let position = Vec3::new(
                    normal.x.mul_add(offset, face.x),
                    normal.y.mul_add(offset, face.y),
                    normal.z.mul_add(offset, face.z),
                );
                let distance = origin.distance_squared(position);
                if best.is_none_or(|(prior, _, _)| distance < prior) {
                    best = Some((distance, position, yaw));
                }
            }
        }
    }
    let (_, position, yaw) =
        best.ok_or("No solid wall face has enough room for the fixture housing")?;
    transform.position = position.to_array();
    transform.yaw_degrees = yaw;
    Ok(transform)
}

#[cfg(test)]
#[path = "../tests/mounting.rs"]
mod tests;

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
    let catalog = PropCatalog::load_default();
    let mut assets = PropAssets::load_default();
    let pose = mounted_transform(
        level,
        id,
        objects::transform(level, id)?,
        step,
        &catalog,
        &mut assets,
    )?;
    let mut result = raw.clone();
    objects::set_transform(&mut result, level, id, pose)?;
    Ok(result)
}
