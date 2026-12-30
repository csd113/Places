//! Wall edits preserve world-space attachments and commit as one transaction.
use super::{Document, ObjectId, Transform, objects, persistence};
use crate::engine::level::{
    LevelDef, LevelSurfaces, OpeningFit, OpeningShape, WallAxis, WallDef, WallOpeningDef,
    wall_point,
};
use serde::Deserialize as _;
use serde_json::{Value, json};

pub(super) mod perimeter;
pub(in crate::editor) mod segment;
pub(in crate::editor) mod snap;
pub(super) mod support;

/// Only an edit introducing a new conflict needs repair. Compare aperture
/// positions, not array slots, so removing an earlier wall or splitting a
/// section can keep an unrelated historical window editable.
pub(in crate::editor) fn validate_opening_edits(
    before: &LevelDef,
    after: &LevelDef,
) -> Result<(), String> {
    use std::collections::BTreeMap;
    let mut conflicts = clipped_openings(after);
    if conflicts.is_empty() {
        return Ok(());
    }
    let mut prior = BTreeMap::new();
    for (key, old) in clipped_openings(before) {
        let counts = prior.entry(key).or_insert_with(BTreeMap::new);
        let count = counts
            .entry((old.fit, old.glass, old.solid))
            .or_insert(0_usize);
        *count = count.saturating_add(1);
    }

    // Satisfy solid panes before decorative panes and bare cuts. For
    // each, spend a partial cut before a missing one so a repair cannot
    // consume the only match for an unchanged, more restricted opening.
    conflicts.sort_by_key(|(_, item)| (!item.solid, !item.glass, item.fit));
    for (key, conflict) in conflicts {
        if let Some(counts) = prior.get_mut(&key)
            && let Some((_, count)) =
                counts
                    .iter_mut()
                    .rev()
                    .find(|((fit, glass, solid), count)| {
                        **count > 0
                            && *fit <= conflict.fit
                            && (!conflict.glass || *glass)
                            && (!conflict.solid || *solid)
                    })
        {
            *count = count.saturating_sub(1);
            continue;
        }
        let extent = if conflict.fit == OpeningFit::Missing {
            "would have no cut"
        } else {
            "would fit only partially"
        };
        let pane = if conflict.glass {
            " The glass needs a complete opening."
        } else {
            ""
        };
        return Err(format!(
            "Wall {} opening {} {extent}.{pane} Lower the sill, resize the opening or raise the ceiling.",
            conflict.wall.saturating_add(1),
            conflict.opening.saturating_add(1)
        ));
    }
    Ok(())
}

struct ClippedOpening {
    wall: usize,
    opening: usize,
    fit: OpeningFit,
    glass: bool,
    solid: bool,
}

fn clipped_openings(level: &LevelDef) -> Vec<([u32; 7], ClippedOpening)> {
    let surfaces = LevelSurfaces::new(level);
    let mut conflicts = Vec::new();
    for (index, wall) in level.walls.iter().enumerate() {
        for (slot, opening) in wall.openings.iter().enumerate() {
            if opening.shape.is_arch() {
                continue;
            }
            let fit = surfaces.rectangular_opening_fit(wall, opening);
            if fit == OpeningFit::Full {
                continue;
            }
            let (x0, z0) = wall_point(wall, opening.offset);
            // Store authored extents directly. A split rebases the local
            // offset, so computing origin + (offset + width) can round
            // differently even with an identical world start and width.
            let key = [
                x0.to_bits(),
                z0.to_bits(),
                u32::from(wall.axis() == WallAxis::Z),
                opening.bottom(wall.y).to_bits(),
                opening.width.to_bits(),
                opening.height.to_bits(),
                wall.thickness().to_bits(),
            ];
            conflicts.push((
                key,
                ClippedOpening {
                    wall: index,
                    opening: slot,
                    fit,
                    glass: opening.glass_material().is_some(),
                    solid: opening.solid,
                },
            ));
        }
    }
    conflicts
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::editor) enum WallSide {
    North,
    South,
    West,
    East,
    Left,
    Right,
    Start,
    End,
    Top,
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
            Self::Left => "left",
            Self::Right => "right",
            Self::Start => "start",
            Self::End => "end",
            Self::Top => "top",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::North => "North",
            Self::South => "South",
            Self::West => "West",
            Self::East => "East",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Start => "Start",
            Self::End => "End",
            Self::Top => "Top",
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
    let frame = crate::engine::level::WallFrame::axis(wall);
    [frame.start, frame.end].map(|p| [p.x, wall.y + 0.12, p.y])
}

pub fn segment_endpoints(wall: &crate::engine::level::WallSegmentDef) -> [[f32; 3]; 2] {
    [wall.start, wall.end].map(|[x, z]| [x, wall.y + 0.12, z])
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.015
}

/// Basic-mode wall thickness, in metres.
const WALL_DEFAULT_THICKNESS_M: f32 = 0.2;
const MIN_WALL_LENGTH_M: f32 = 0.5;
const MAX_WALL_LENGTH_M: f32 = 100.0;
/// Floor edge tolerance when deciding that a drawn wall lies on a room edge.
const WALL_EDGE_EPS_M: f32 = 1.0e-3;
/// Endpoint tolerance for an intended right-angle wall joint.
const WALL_JOINT_EPS_M: f32 = 1.0e-3;

fn wall_length_span(wall: &WallDef) -> (f32, f32) {
    match wall.axis() {
        WallAxis::X => (
            wall.x.min(wall.x + wall.width),
            wall.x.max(wall.x + wall.width),
        ),
        WallAxis::Z => (
            wall.z.min(wall.z + wall.depth),
            wall.z.max(wall.z + wall.depth),
        ),
    }
}

fn wall_thickness_span(wall: &WallDef) -> (f32, f32) {
    match wall.axis() {
        WallAxis::X => (
            wall.z.min(wall.z + wall.depth),
            wall.z.max(wall.z + wall.depth),
        ),
        WallAxis::Z => (
            wall.x.min(wall.x + wall.width),
            wall.x.max(wall.x + wall.width),
        ),
    }
}

fn set_wall_length_span(wall: &mut WallDef, low: f32, high: f32) {
    match wall.axis() {
        WallAxis::X => {
            wall.x = low;
            wall.width = high - low;
        }
        WallAxis::Z => {
            wall.z = low;
            wall.depth = high - low;
        }
    }
}

// Both Basic tools inherit defaults.wall and place the same slab on a floor edge.
fn basic_wall(
    axis: WallAxis,
    (length_low, length_high): (f32, f32),
    cross: f32,
    floor: f32,
    side: Option<bool>,
) -> WallDef {
    let thickness = WALL_DEFAULT_THICKNESS_M;
    let (across_low, across_high) = match side {
        Some(true) => (cross, cross + thickness),
        Some(false) => (cross - thickness, cross),
        None => (
            f32::mul_add(-thickness, 0.5, cross),
            f32::mul_add(thickness, 0.5, cross),
        ),
    };
    let (x, z, width, depth) = if axis == WallAxis::X {
        (
            length_low,
            across_low,
            length_high - length_low,
            across_high - across_low,
        )
    } else {
        (
            across_low,
            length_low,
            across_high - across_low,
            length_high - length_low,
        )
    };
    WallDef {
        trim: None,
        x,
        y: floor,
        z,
        width,
        depth,
        height: None,
        faces: std::collections::HashMap::new(),
        material: None,
        shine: None,
        face_shine: std::collections::HashMap::new(),
        openings: Vec::new(),
    }
}

fn wall_record(wall: &WallDef) -> Value {
    let mut record = json!({
        "x": wall.x, "z": wall.z, "y": wall.y,
        "width": wall.width, "depth": wall.depth
    });
    if let Some(height) = wall.height
        && let Some(fields) = record.as_object_mut()
    {
        let _previous = fields.insert("height".into(), json!(height));
    }
    record
}

/// Extends a wall end across a perpendicular wall it meets. A Basic-mode L
/// corner otherwise keeps the two centreline rectangles and leaves the outer
/// square open. Only an end that already reaches the other wall's solid is
/// extended, so authored gaps remain gaps.
fn extend_wall_to_perpendicular_joints(level: &LevelDef, wall: &mut WallDef, skip: Option<usize>) {
    let neighbours = level
        .walls
        .iter()
        .enumerate()
        .filter_map(|(index, other)| (Some(index) != skip).then_some(other));
    let (low, high) = joint_span(wall, neighbours);
    if (low, high) != wall_length_span(wall) {
        set_wall_length_span(wall, low, high);
    }
}

fn joint_span<'a>(wall: &WallDef, neighbours: impl Iterator<Item = &'a WallDef>) -> (f32, f32) {
    let axis = wall.axis();
    let (start, end) = wall_length_span(wall);
    let (mut low, mut high) = (start, end);
    let mut limits = (f32::NEG_INFINITY, f32::INFINITY);
    let (own_low, own_high) = wall_thickness_span(wall);
    for other in neighbours {
        if !near(other.y, wall.y) {
            continue;
        }
        let (other_low, other_high) = wall_length_span(other);
        let (other_thickness_low, other_thickness_high) = wall_thickness_span(other);
        if other.axis() == axis {
            // A neighbouring room can already cover the end of the divider.
            // Limit only the extension, leaving actual overlaps to validation.
            if own_high.min(other_thickness_high)
                > own_low.max(other_thickness_low) + WALL_EDGE_EPS_M
            {
                if other_high <= start + WALL_EDGE_EPS_M {
                    limits.0 = limits.0.max(other_high.min(start));
                }
                if other_low >= end - WALL_EDGE_EPS_M {
                    limits.1 = limits.1.min(other_low.max(end));
                }
            }
            continue;
        }
        let reaches_other = |at: f32| {
            at >= other_thickness_low - WALL_JOINT_EPS_M
                && at <= other_thickness_high + WALL_JOINT_EPS_M
        };
        let other_meets_own_thickness = (other_low >= own_low - WALL_JOINT_EPS_M
            && other_low <= own_high + WALL_JOINT_EPS_M)
            || (other_high >= own_low - WALL_JOINT_EPS_M
                && other_high <= own_high + WALL_JOINT_EPS_M);
        if !other_meets_own_thickness {
            continue;
        }
        if reaches_other(low) && other_thickness_low < low {
            low = other_thickness_low;
        }
        if reaches_other(high) && other_thickness_high > high {
            high = other_thickness_high;
        }
    }
    (low.max(limits.0), high.min(limits.1))
}

/// The rooms whose floors form one continuous run under an axis-aligned wall
/// line. Endpoints may lie in different adjoining rooms.
fn wall_floor_run(
    level: &LevelDef,
    start: [f32; 3],
    end: [f32; 3],
    along_x: bool,
) -> Result<Vec<usize>, String> {
    let floor = start[1];
    let (span_low, span_high) = if along_x {
        (start[0].min(end[0]), start[0].max(end[0]))
    } else {
        (start[2].min(end[2]), start[2].max(end[2]))
    };
    let cross = if along_x { start[2] } else { start[0] };
    let mut runs: Vec<(f32, f32, usize)> = Vec::new();
    for (index, room) in level.rooms.iter().enumerate() {
        let (x0, x1, z0, z1) = room.bounds();
        let (room_low, room_high, across) = if along_x {
            (x0, x1, (z0, z1))
        } else {
            (z0, z1, (x0, x1))
        };
        if !near(room.floor_y, floor)
            || cross < across.0 - WALL_EDGE_EPS_M
            || cross > across.1 + WALL_EDGE_EPS_M
        {
            continue;
        }
        let low = span_low.max(room_low);
        let high = span_high.min(room_high);
        if high - low > WALL_EDGE_EPS_M {
            runs.push((low, high, index));
        }
    }
    runs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut covered = span_low;
    let mut floor_rooms = Vec::new();
    for (low, high, index) in runs {
        if low > covered + WALL_EDGE_EPS_M {
            break;
        }
        covered = covered.max(high);
        floor_rooms.push(index);
        if covered >= span_high - WALL_EDGE_EPS_M {
            return Ok(floor_rooms);
        }
    }
    Err("Keep the wall on continuous room floor; create or extend the rooms first".into())
}

/// Snaps the nearest wall face to a nearby room floor edge while the author
/// drags the body. The body keeps its current side of the wall centreline, so
/// an outward perimeter wall stays outward and a centred legacy wall settles
/// inward instead of gaining a half-thickness overhang.
pub(in crate::editor) fn snap_wall_pose_to_floor_edge(
    level: &LevelDef,
    mut pose: Transform,
    step: f32,
) -> Transform {
    let axis = WallAxis::of(pose.size[0].abs(), pose.size[2].abs());
    let (length_low, length_high, across_low, across_high) = match axis {
        WallAxis::X => (
            pose.position[0],
            pose.position[0] + pose.size[0],
            pose.position[2],
            pose.position[2] + pose.size[2],
        ),
        WallAxis::Z => (
            pose.position[2],
            pose.position[2] + pose.size[2],
            pose.position[0],
            pose.position[0] + pose.size[0],
        ),
    };
    let center = f32::midpoint(across_low, across_high);
    let threshold = (step * 0.5).max(WALL_DEFAULT_THICKNESS_M.mul_add(0.5, 0.01));
    let mut best: Option<(f32, f32)> = None;
    for room in &level.rooms {
        if !near(room.floor_y, pose.position[1]) {
            continue;
        }
        let (x0, x1, z0, z1) = room.bounds();
        let (room_low, room_high, edge_low, edge_high) = match axis {
            WallAxis::X => (x0, x1, z0, z1),
            WallAxis::Z => (z0, z1, x0, x1),
        };
        if length_high <= room_low + WALL_EDGE_EPS_M || length_low >= room_high - WALL_EDGE_EPS_M {
            continue;
        }
        for (edge, low_edge) in [(edge_low, true), (edge_high, false)] {
            let (face, delta) = if (center - edge).abs() <= WALL_EDGE_EPS_M {
                if low_edge {
                    (across_low, edge - across_low)
                } else {
                    (across_high, edge - across_high)
                }
            } else if center > edge {
                (across_low, edge - across_low)
            } else {
                (across_high, edge - across_high)
            };
            let distance = (face - edge).abs();
            if distance <= threshold
                && best.is_none_or(|(best_distance, _)| distance < best_distance)
            {
                best = Some((distance, delta));
            }
        }
    }
    if let Some((_, delta)) = best {
        match axis {
            WallAxis::X => pose.position[2] += delta,
            WallAxis::Z => pose.position[0] += delta,
        }
    }
    pose
}

/// Which side of a snapped floor edge the wall body should occupy. `true`
/// means the edge is the wall's minimum thickness face (the body extends in
/// +X/+Z); `false` means it is the maximum face. Conflicting shared-boundary
/// rooms fall back to a centred wall instead of guessing.
fn wall_edge_body_side(
    level: &LevelDef,
    rooms: &[usize],
    cross: f32,
    along_x: bool,
) -> Option<bool> {
    let mut side = None;
    for index in rooms {
        let Some(room) = level.rooms.get(*index) else {
            continue;
        };
        let (x0, x1, z0, z1) = room.bounds();
        let (low, high) = if along_x { (z0, z1) } else { (x0, x1) };
        let edge_side = if (cross - low).abs() <= WALL_EDGE_EPS_M {
            Some(true)
        } else if (cross - high).abs() <= WALL_EDGE_EPS_M {
            Some(false)
        } else {
            None
        };
        let Some(resolved_side) = edge_side else {
            continue;
        };
        if side.is_some_and(|previous| previous != resolved_side) {
            return None;
        }
        side = Some(resolved_side);
    }
    side
}
fn attached(wall: &WallDef, x: f32, z: f32) -> bool {
    x >= wall.x - 0.2
        && x <= wall.x + wall.width + 0.2
        && z >= wall.z - 0.2
        && z <= wall.z + wall.depth + 0.2
}
fn conflict(level: &LevelDef, wall: &WallDef, skip: Option<usize>) -> Result<(), String> {
    let surfaces = LevelSurfaces::new(level);
    check_overlaps(
        wall,
        level
            .walls
            .iter()
            .enumerate()
            .filter(|(index, _)| Some(*index) != skip),
        |candidate| {
            candidate.height.unwrap_or_else(|| {
                surfaces.clear_ceiling_height_along(candidate, candidate.length() * 0.5)
            })
        },
    )
}

fn check_overlaps<'a>(
    wall: &WallDef,
    neighbours: impl Iterator<Item = (usize, &'a WallDef)>,
    height: impl Fn(&WallDef) -> f32,
) -> Result<(), String> {
    for (i, other) in neighbours {
        let overlap_x = (wall.x + wall.width).min(other.x + other.width) - wall.x.max(other.x);
        let overlap_z = (wall.z + wall.depth).min(other.z + other.depth) - wall.z.max(other.z);
        if overlap_x > 0.015
            && overlap_z > 0.015
            && wall.y < other.y + height(other) - 0.01
            && other.y < wall.y + height(wall) - 0.01
        {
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
        if record.contains_key("editor_prefab") {
            return Err("Detach this linked prefab before splitting the wall, or split its source wall and update the instance.".into());
        }
        let mut far = record.clone();
        // The second run is a distinct object. A later source recapture
        // assigns it a fresh member key without duplicating the old identity.
        for key in [
            "editor_instance_id",
            "editor_prefab_source",
            "editor_surface_details",
        ] {
            drop(far.remove(key));
        }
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
        let (checked, _) = self.validate_geometry_edit(&raw)?;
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
        id: ObjectId,
        side: WallSide,
        material: Option<&str>,
    ) -> Result<bool, String> {
        let materials = if let ObjectId::Wall(index) = id {
            let wall = self.level().walls.get(index).ok_or("Select a wall")?;
            if !WallSide::length_faces(wall.axis()).contains(&side) {
                return Err("Wall orientation changed. Select one of its two length faces.".into());
            }
            &wall.faces
        } else if let ObjectId::WallSegment(index) = id {
            if !matches!(
                side,
                WallSide::Left | WallSide::Right | WallSide::Start | WallSide::End | WallSide::Top
            ) {
                return Err("Choose a face of the directed wall".into());
            }
            &self
                .level()
                .wall_segments
                .get(index)
                .ok_or("Select a wall")?
                .faces
        } else {
            return Err("Select a wall first".into());
        };
        if materials.get(side.key()).map(String::as_str) == material {
            return Ok(false);
        }
        let mut raw = self.raw().clone();
        let record = objects::object_mut(&mut raw, id)?;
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
        let length = dx.hypot(dz);
        if length == 0.0 {
            return Err("Move the end away from the start".into());
        }
        // The rectangular workflow deliberately fits ordinary runs to a
        // floor edge. Free runs, including very short/long cardinal ones,
        // use the segment validator's actual precision and clearance limits.
        if (dx > 0.0 && dz > 0.0) || !(MIN_WALL_LENGTH_M..=MAX_WALL_LENGTH_M).contains(&length) {
            return segment::draw(self, start, end);
        }
        let along_x = dx > 0.0;
        let floor = start[1];
        let floor_rooms = wall_floor_run(self.level(), start, end, along_x)?;
        let (length_low, length_high) = if along_x {
            (start[0].min(end[0]), start[0].max(end[0]))
        } else {
            (start[2].min(end[2]), start[2].max(end[2]))
        };
        let cross = if along_x { start[2] } else { start[0] };
        let axis = if along_x { WallAxis::X } else { WallAxis::Z };
        let side = wall_edge_body_side(self.level(), &floor_rooms, cross, along_x);
        let mut wall = basic_wall(axis, (length_low, length_high), cross, floor, side);
        extend_wall_to_perpendicular_joints(self.level(), &mut wall, None);
        let mut raw = self.raw().clone();
        let records = objects::array_mut(&mut raw, "walls")?;
        let id = ObjectId::Wall(records.len());
        records.push(wall_record(&wall));
        conflict(self.level(), &wall, None)?;
        Ok((raw, id))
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
        let _validated = self.validate_geometry_edit(&raw)?;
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
                objects::shift_number(door_record, "x", delta[0]);
                objects::shift_number(door_record, "z", delta[2]);
                let new_floor = surfaces
                    .floor_y_at(door.x + delta[0], door.z + delta[2])
                    .ok_or("Move would leave a door outside a room")?;
                let elevation = base + delta[1] - new_floor;
                if (door.y - elevation).abs() > f32::EPSILON {
                    objects::set_number(door_record, "y", elevation);
                }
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
                for (key, offset) in ["x", "y", "z"].into_iter().zip(delta) {
                    objects::shift_number(r, key, offset);
                }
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
                for (key, offset) in ["x", "y", "z"].into_iter().zip(delta) {
                    objects::shift_number(r, key, offset);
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
    let (candidate, _) = persistence::validate_raw(&raw, &level.id)?;
    validate_opening_edits(level, &candidate)?;
    Ok(raw)
}

fn extend_edited_wall(
    level: &LevelDef,
    raw: &mut Value,
    index: usize,
    wall: &mut WallDef,
) -> Result<(), String> {
    let (length_low, length_high) = wall_length_span(wall);
    extend_wall_to_perpendicular_joints(level, wall, Some(index));
    let (extended_low, extended_high) = wall_length_span(wall);
    if (extended_low - length_low).abs() <= WALL_JOINT_EPS_M
        && (extended_high - length_high).abs() <= WALL_JOINT_EPS_M
    {
        return Ok(());
    }
    let record = objects::object_mut(raw, ObjectId::Wall(index))?;
    for (key, value) in [
        ("x", wall.x),
        ("z", wall.z),
        ("width", wall.width),
        ("depth", wall.depth),
    ] {
        drop(record.insert(key.into(), json!(value)));
    }
    Ok(())
}

/// Shared attachment-preserving wall candidate used by direct edits and Safety.
pub(super) fn edit_raw(
    source: &Value,
    level: &LevelDef,
    index: usize,
    pose: Transform,
) -> Result<Value, String> {
    let mut raw = source.clone();
    objects::set_transform(&mut raw, level, ObjectId::Wall(index), pose)?;
    let old = level.walls.get(index).ok_or("Wall no longer exists")?;
    let original = source
        .get("walls")
        .and_then(|rows| rows.get(index))
        .ok_or("Missing wall source")?;
    let record = objects::object_mut(&mut raw, ObjectId::Wall(index))?;
    for (key, previous) in [
        ("x", old.x),
        ("y", old.y),
        ("z", old.z),
        ("width", old.width),
        ("depth", old.depth),
    ] {
        if record
            .get(key)
            .and_then(|v| f32::deserialize(v).ok())
            .map(f32::to_bits)
            == Some(previous.to_bits())
        {
            if let Some(value) = original.get(key) {
                drop(record.insert(key.into(), value.clone()));
            } else {
                drop(record.remove(key));
            }
        }
    }
    fit_record(level, index, raw)
}

/// Admit exact rectangular forms with the same join, opening and fixture
/// treatment as a viewport edit. The input tree retains untouched fields.
pub(in crate::editor) fn fit_record(
    level: &LevelDef,
    index: usize,
    mut raw: Value,
) -> Result<Value, String> {
    let row = raw
        .get("walls")
        .and_then(|rows| rows.get(index))
        .ok_or("Missing wall")?;
    let mut new = WallDef::deserialize(row).map_err(|error| format!("Invalid wall: {error}"))?;
    if let Some(old) = level.walls.get(index)
        && [old.x, old.y, old.z, old.width, old.depth].map(f32::to_bits)
            == [new.x, new.y, new.z, new.width, new.depth].map(f32::to_bits)
    {
        if new.height.map(f32::to_bits) != old.height.map(f32::to_bits) {
            conflict(level, &new, Some(index))?;
        }
        return Ok(raw);
    }
    let sides = WallSide::length_faces(new.axis());
    if new
        .faces
        .keys()
        .chain(new.face_shine.keys())
        .any(|key| !sides.iter().any(|side| side.key() == key.as_str()))
    {
        return Err("Reset side finishes and shine before changing the wall axis. Apply the footprint, then reopen to finish the new sides.".into());
    }
    if new.width <= 0.0 || new.depth <= 0.0 {
        return Err("Wall width and depth must both be positive.".into());
    }
    extend_edited_wall(level, &mut raw, index, &mut new)?;
    let Some(old) = level.walls.get(index) else {
        conflict(level, &new, None)?;
        return Ok(raw);
    };
    fit_existing(level, index, raw, old, &new)
}

fn fit_existing(
    level: &LevelDef,
    index: usize,
    mut raw: Value,
    old: &WallDef,
    new: &WallDef,
) -> Result<Value, String> {
    let delta = [new.x - old.x, new.y - old.y, new.z - old.z];
    let resized = (old.width - new.width).abs() > 0.0001 || (old.depth - new.depth).abs() > 0.0001;
    if old.axis() != new.axis() {
        let fitted = has_fittings(level, old);
        if fitted {
            return Err(
                "Walls with fittings keep their axis. Draw a new segment to turn a corner.".into(),
            );
        }
        require_connected_ends(level, index, old, new)?;
        conflict(level, new, Some(index))?;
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
    if new.length() < MIN_WALL_LENGTH_M {
        return Err("Keep at least 0.50m of wall".into());
    }
    let shift = if resized { origin_shift } else { 0.0 };
    for opening in &old.openings {
        if opening.offset < shift || opening.end() - shift > new.length() {
            return Err("Resize would cut through an opening. Move the doorway or use the opposite endpoint.".into());
        }
    }
    require_connected_ends(level, index, old, new)?;
    conflict(level, new, Some(index))?;
    let record = objects::object_mut(&mut raw, ObjectId::Wall(index))?;
    if resized && origin_shift != 0.0 {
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
    move_fittings(&mut raw, level, old, new, resized, delta)?;
    Ok(raw)
}

fn require_connected_ends(
    level: &LevelDef,
    index: usize,
    old: &WallDef,
    proposed: &WallDef,
) -> Result<(), String> {
    // A wall fitting can sit clear of its supporting face. Use the physical
    // joint tolerance here so a narrow air gap cannot count as a connection.
    let joins = |wall: &WallDef, [x, _, z]: [f32; 3]| {
        x >= wall.x - WALL_JOINT_EPS_M
            && x <= wall.x + wall.width + WALL_JOINT_EPS_M
            && z >= wall.z - WALL_JOINT_EPS_M
            && z <= wall.z + wall.depth + WALL_JOINT_EPS_M
    };
    let old_ends = endpoints(old);
    let new_ends = endpoints(proposed);
    for (i, other) in level.walls.iter().enumerate() {
        if i == index || !near(old.y, other.y) {
            continue;
        }
        for (before, after) in old_ends.into_iter().zip(new_ends) {
            if joins(other, before) && (!near(proposed.y, other.y) || !joins(other, after)) {
                return Err(format!(
                    "This endpoint joins Wall {}. Resize the room edge to move a connected perimeter, or drag the free endpoint.",
                    i.saturating_add(1)
                ));
            }
        }
    }
    Ok(())
}
