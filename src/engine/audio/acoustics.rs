//! Game-thread acoustic scene. Queries never run on the audio device thread.

use glam::Vec3;
use serde::{Deserialize, Serialize};

mod openings;
mod rooms;

use crate::engine::assets::AssetCatalog;
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::door::DoorRuntime;
use crate::engine::level::{LevelDef, LevelSurfaces, MusicId, RoomAmbience, WallAxis};
use openings::Opening;
use rooms::{Cell, Room, RoomBuilder};

/// Material absorption in low/mid/high bands and sound transmitted by a solid.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct AcousticMaterial {
    pub absorption: [f32; 3],
    pub transmission: f32,
}
impl Default for AcousticMaterial {
    fn default() -> Self {
        Self {
            absorption: [0.08, 0.16, 0.3],
            transmission: 0.16,
        }
    }
}
impl AcousticMaterial {
    const CERAMIC: Self = Self {
        absorption: [0.02, 0.04, 0.08],
        transmission: 0.2,
    };

    fn tagged(tags: &[String]) -> Option<Self> {
        tags.iter().find_map(|tag| match tag.as_str() {
            "acoustic:ceramic" => Some(Self::CERAMIC),
            "acoustic:plaster" => Some(Self {
                absorption: [0.05, 0.07, 0.1],
                transmission: 0.16,
            }),
            "acoustic:cloth" => Some(Self {
                absorption: [0.1, 0.38, 0.68],
                transmission: 0.75,
            }),
            "acoustic:furniture" => Some(Self {
                absorption: [0.05, 0.09, 0.14],
                transmission: 0.3,
            }),
            _ => None,
        })
    }

    /// Backward-compatible surface defaults; explicit material IDs override these.
    #[must_use]
    pub fn for_id(id: &str) -> Self {
        let name = id.to_ascii_lowercase();
        if name.contains("carpet") || name.contains("acoustic") || name.contains("ceiling_tile") {
            Self {
                absorption: [0.2, 0.65, 0.9],
                transmission: 0.1,
            }
        } else if name.contains("tile")
            || name.contains("concrete")
            || name.contains("glass")
            || name.contains("marble")
        {
            Self::CERAMIC
        } else if name.contains("wood") {
            Self {
                absorption: [0.15, 0.12, 0.2],
                transmission: 0.24,
            }
        } else {
            Self::default()
        }
    }
    /// Reject invalid authored coefficients rather than hiding a malformed room.
    /// # Errors
    /// Returns a coefficient outside the finite unit interval.
    pub fn validate(self) -> Result<(), String> {
        if self
            .absorption
            .into_iter()
            .chain([self.transmission])
            .all(|v| v.is_finite() && (0.0..=1.0).contains(&v))
        {
            Ok(())
        } else {
            Err("acoustic material coefficients must be finite in 0..1".into())
        }
    }
}

/// Optional level material overrides, keyed by the existing material identity.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AcousticMaterialDef {
    pub material: String,
    pub absorption: [f32; 3],
    pub transmission: f32,
}
impl AcousticMaterialDef {
    #[must_use]
    pub const fn properties(&self) -> AcousticMaterial {
        AcousticMaterial {
            absorption: self.absorption,
            transmission: self.transmission,
        }
    }
}
pub type AcousticMaterials = Vec<AcousticMaterialDef>;

/// Room authoring overrides; natural size/material response remains the default.
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct RoomAcoustics {
    pub wet: f32,
    pub decay_scale: f32,
}
impl Default for RoomAcoustics {
    fn default() -> Self {
        Self {
            wet: 0.18,
            decay_scale: 1.0,
        }
    }
}
impl RoomAcoustics {
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    /// # Errors
    /// Returns invalid reverb level or decay scaling.
    pub fn validate(self) -> Result<(), String> {
        if self.wet.is_finite()
            && (0.0..=0.5).contains(&self.wet)
            && self.decay_scale.is_finite()
            && (0.25..=2.0).contains(&self.decay_scale)
        {
            Ok(())
        } else {
            Err("room acoustics require wet in 0..0.5 and decay_scale in 0.25..2".into())
        }
    }
}

/// Listener-independent path result, suitable for later perception consumers.
/// This contains no mixer/device handle and does not emit or implement AI.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct AcousticPath {
    pub transmission: f32,
    pub cutoff_hz: f32,
    pub budget_exhausted: bool,
}
impl Default for AcousticPath {
    fn default() -> Self {
        Self {
            transmission: 1.0,
            cutoff_hz: 20_000.0,
            budget_exhausted: false,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq)]
pub struct RoomResponse {
    pub wet: f32,
    pub decay_seconds: f32,
    pub damping: f32,
    pub size: [f32; 3],
    /// Round-trip metres to nearby reflecting faces, including the local roof.
    pub early_paths: [f32; 3],
}
struct Surface {
    bounds: WallAabb,
    material: AcousticMaterial,
    // Exact sloped prism face, y = x*slope.x + z*slope.z + slope.y.
    // The bool selects solid above (ceiling) or below (floor), inside bounds.
    plane: Option<(Vec3, bool)>,
}
struct Node {
    bounds: WallAabb,
    range: std::ops::Range<usize>,
    children: Option<[usize; 2]>,
}

/// Immutable BVH plus bounded dynamic door poses, rebuilt only on map install.
pub struct AcousticScene {
    surfaces: Vec<Surface>,
    nodes: Vec<Node>,
    doors: Vec<Option<DoorCollider>>,
    elevators: Vec<DoorCollider>,
    rooms: Vec<Room>,
    cells: Vec<Cell>,
    cell_nodes: Vec<Node>,
    openings: Vec<Opening>,
    pub(super) audio: super::LevelAudio,
    door_closed: Vec<f32>,
    pub revision: u64,
}
impl Default for AcousticScene {
    fn default() -> Self {
        Self {
            surfaces: Vec::new(),
            nodes: Vec::new(),
            doors: Vec::new(),
            elevators: Vec::new(),
            rooms: Vec::new(),
            cells: Vec::new(),
            cell_nodes: Vec::new(),
            openings: Vec::new(),
            audio: super::LevelAudio::default(),
            door_closed: Vec::new(),
            revision: 1,
        }
    }
}
impl AcousticScene {
    /// Resolve geometry and authored materials without a live asset catalog.
    #[must_use]
    pub fn build(level: &LevelDef) -> Self {
        Self::from_geometry(level, None, true)
    }

    /// Gameplay visibility needs the identical blockers, without installing
    /// listening areas, room connections or authored playback selections.
    #[must_use]
    pub(crate) fn for_visibility(level: &LevelDef) -> Self {
        Self::from_geometry(level, None, false)
    }

    /// Build playback-only room ownership and material responses alongside
    /// the ordinary blocker geometry. Gameplay visibility keeps its own path.
    #[must_use]
    pub fn for_playback(level: &LevelDef, assets: &AssetCatalog) -> Self {
        let _work = crate::engine::perf::workload::span("acoustics", 1);
        Self::from_geometry(level, Some(assets), true)
    }

    fn from_geometry(level: &LevelDef, assets: Option<&AssetCatalog>, playback: bool) -> Self {
        let mut scene = Self::default();
        let surfaces = LevelSurfaces::new(level);
        let material = |id: &str| {
            level
                .acoustic_materials
                .iter()
                .find(|entry| entry.material == id)
                .map_or_else(
                    || {
                        assets
                            .and_then(|catalog| catalog.material(id))
                            .and_then(|entry| AcousticMaterial::tagged(&entry.tags))
                            .unwrap_or_else(|| AcousticMaterial::for_id(id))
                    },
                    AcousticMaterialDef::properties,
                )
        };
        let mut rooms = scene.build_walls_and_rooms(level, &surfaces, &material, playback);
        // Reuse canonical cutout-aware architecture and authored solid-prop
        // proxies, without duplicating the material-bearing wall slices above.
        let mut known: std::collections::BTreeSet<_> = scene
            .surfaces
            .iter()
            .map(|surface| box_key(surface.bounds))
            .collect();
        scene.append_segments(level, &surfaces, &material, &mut rooms, &mut known);
        for bounds in level.item_collision_aabbs() {
            if known.insert(box_key(bounds)) {
                scene.surfaces.push(Surface {
                    bounds,
                    material: AcousticMaterial::default(),
                    plane: None,
                });
            }
        }
        append_horizontals(&mut scene, &mut rooms, level, &surfaces, &material);
        if !scene.surfaces.is_empty() {
            let _root = build_node(&mut scene.nodes, &mut scene.surfaces, 0, |surface| {
                surface.bounds
            });
        }
        let mut closed = Vec::new();
        for def in &level.doors {
            let door = DoorRuntime::new(def, level);
            scene.doors.push(door.has_leaf().then(|| door.collider()));
            scene.door_closed.push(closure(&door));
            if playback {
                closed.push(door.closed_collider());
            }
        }
        if playback {
            scene.audio.include(level);
            if !scene.cells.is_empty() {
                let _root = build_node(&mut scene.cell_nodes, &mut scene.cells, 0, |cell| {
                    cell.bounds
                });
            }
            rooms::add_contents(&mut rooms, level, &surfaces, assets, &material);
            scene.rooms = rooms
                .into_iter()
                .map(|room| room.finish(level, &material))
                .collect();
            scene.connect_rooms(level, &surfaces, &closed);
        }
        let elevators: Vec<_> = level
            .elevators
            .iter()
            .map(crate::engine::elevator::Elevator::new)
            .collect();
        scene.elevators.reserve(192); // Authored maximum: eight landings, 24 shared boxes each.
        scene.update_elevators(&elevators);
        scene
    }

    fn build_walls_and_rooms<'a>(
        &mut self,
        level: &LevelDef,
        surfaces: &LevelSurfaces<'a>,
        material: &impl Fn(&str) -> AcousticMaterial,
        playback: bool,
    ) -> Vec<RoomBuilder<'a>> {
        let default_wall = material(&level.defaults.wall);
        let mut rooms: Vec<_> = surfaces
            .rooms()
            .iter()
            .filter(|_| playback)
            .map(|room| RoomBuilder::new(room, level, material, default_wall))
            .collect();
        for wall in &level.walls {
            let (origin_x, origin_z) = wall.length_origin();
            let mat = wall_material(wall, &level.defaults.wall, material);
            let slices = surfaces.wall_solid_slices(wall);
            // Each room sees walls in authored order, with only this profile live.
            for room in &mut rooms {
                room.add_wall(wall, &slices, mat, default_wall);
            }
            for slice in slices {
                let bounds = match wall.axis() {
                    WallAxis::X => WallAabb::with_y(
                        origin_x + slice.start,
                        slice.bottom,
                        wall.z.min(wall.z + wall.depth),
                        slice.end - slice.start,
                        slice.top - slice.bottom,
                        wall.depth.abs(),
                    ),
                    WallAxis::Z => WallAabb::with_y(
                        wall.x.min(wall.x + wall.width),
                        slice.bottom,
                        origin_z + slice.start,
                        wall.width.abs(),
                        slice.top - slice.bottom,
                        slice.end - slice.start,
                    ),
                };
                self.surfaces.push(Surface {
                    bounds,
                    material: mat,
                    plane: None,
                });
            }
            for opening in &wall.openings {
                if let Some(glass) = opening.glass_material()
                    && let Some(bounds) = crate::engine::level::opening_glass_bounds(wall, opening)
                {
                    self.surfaces.push(Surface {
                        bounds,
                        material: material(glass),
                        plane: None,
                    });
                }
            }
        }
        rooms
    }

    fn append_segments(
        &mut self,
        level: &LevelDef,
        surfaces: &LevelSurfaces<'_>,
        material: &impl Fn(&str) -> AcousticMaterial,
        rooms: &mut [RoomBuilder<'_>],
        known: &mut std::collections::BTreeSet<BarrierKey>,
    ) {
        for segment in &level.wall_segments {
            let Some(frame) = segment.frame() else {
                continue;
            };
            let faces = ["left", "right"]
                .map(|name| material(segment.face_ref(name, level.defaults.wall_ref()).id));
            let barrier = face_average(faces);
            for slice in surfaces.segment_slices(segment) {
                if let Some(owner) = slice.room.and_then(|i| rooms.get_mut(i)) {
                    owner.add_segment(slice, frame, faces, material(&level.defaults.wall));
                }
                let solid = WallAabb::segment(frame, &slice);
                // The general collision pass must not add an unclipped copy
                // of this carrier over its own pitched roof.
                let _new = known.insert(box_key(solid));
                slice.roof_bands(frame, |axis, [low, high], plane| {
                    let mut bounds = solid;
                    match axis {
                        WallAxis::X => {
                            bounds.min_x = low;
                            bounds.max_x = high;
                        }
                        WallAxis::Z => {
                            bounds.min_z = low;
                            bounds.max_z = high;
                        }
                    }
                    self.surfaces.push(Surface {
                        bounds,
                        material: barrier,
                        plane: Some((plane, false)),
                    });
                });
            }
        }
    }

    /// Adopt the exact restored poses, including changes smaller than
    /// the movement threshold for an ongoing acoustic path.
    pub(crate) fn reset_dynamic(
        &mut self,
        doors: &crate::engine::door::Doors,
        elevators: &[crate::engine::elevator::Elevator],
    ) {
        self.doors.fill(None);
        self.update_doors(doors);
        self.update_elevators(elevators);
    }

    /// Updates exact oriented leaves and invalidates cached paths on a pose change.
    pub fn update_doors(&mut self, doors: &crate::engine::door::Doors) {
        for ((saved, closed), door) in self
            .doors
            .iter_mut()
            .zip(&mut self.door_closed)
            .zip(doors.iter())
        {
            *closed = closure(door);
            let pose = door.has_leaf().then(|| door.collider());
            let changed = match (*saved, pose) {
                (Some(a), Some(b)) => (a.dir_x - b.dir_x).abs() + (a.dir_z - b.dir_z).abs() > 0.002,
                _ => saved.is_some() != pose.is_some(),
            };
            if changed {
                *saved = pose;
                self.revision = self.revision.wrapping_add(1);
            }
        }
    }
    /// Reuses fixed-capacity storage and the collision visitor, with no per-voice geometry.
    pub fn update_elevators(&mut self, elevators: &[crate::engine::elevator::Elevator]) {
        let mut index = 0_usize;
        let mut changed = false;
        for elevator in elevators {
            elevator.visit_colliders(|pose| {
                if let Some(saved) = self.elevators.get_mut(index) {
                    changed |= *saved != pose;
                    *saved = pose;
                } else {
                    self.elevators.push(pose);
                    changed = true;
                }
                index = index.saturating_add(1);
            });
        }
        changed |= self.elevators.len() != index;
        self.elevators.truncate(index);
        if changed {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }
    #[must_use]
    pub const fn counts(&self) -> [usize; 3] {
        [self.surfaces.len(), self.nodes.len(), self.doors.len()]
    }
    /// Strict static geometry visibility for gameplay evidence. Includes sliced
    /// walls, glazing, fixed props, floors and ceilings. It applies no default
    /// transmission, and budget exhaustion blocks evidence. Live leaves remain
    /// the caller's responsibility.
    #[must_use]
    pub fn static_clear(&self, from: Vec3, to: Vec3) -> bool {
        from.is_finite()
            && to.is_finite()
            && visit(
                &self.nodes,
                &self.surfaces,
                |bounds| segment_box(from, to, bounds),
                |surface| surface_span(from, to, surface).is_none(),
            )
    }

    /// At most 256 BVH nodes on the direct segment, 256 hinged leaves and 192
    /// elevator boxes. Verify at most one short alternate route for a blocked
    /// segment. No alternate path is admitted on budget exhaustion.
    #[must_use]
    pub fn path(&self, from: Vec3, to: Vec3) -> AcousticPath {
        let mut path = AcousticPath::default();
        let mut hits = Hits::default();
        if !visit(
            &self.nodes,
            &self.surfaces,
            |bounds| segment_box(from, to, bounds),
            |surface| {
                if let Some(span) = surface_span(from, to, surface) {
                    hits.insert(span, surface.material);
                }
                true
            },
        ) {
            path.budget_exhausted = true;
            block(&mut path, AcousticMaterial::default());
        }
        for (door, material) in self
            .doors
            .iter()
            .flatten()
            .take(256)
            .map(|door| {
                (
                    door,
                    AcousticMaterial {
                        absorption: [0.15, 0.3, 0.55],
                        transmission: 0.23,
                    },
                )
            })
            .chain(
                self.elevators
                    .iter()
                    .take(192)
                    .map(|door| (door, AcousticMaterial::default())),
            )
        {
            if let Some(span) = door_span(from, to, door) {
                hits.insert(span, material);
            }
        }
        for hit in hits.entries.into_iter().flatten() {
            block(&mut path, hit.material);
        }
        if hits.overflow {
            path.budget_exhausted = true;
            path.transmission = 0.025;
            path.cutoff_hz = path.cutoff_hz.min(450.0);
        }
        if !path.budget_exhausted && path.transmission < 0.5 && !self.openings.is_empty() {
            self.indirect_path(from, to, &mut path);
        }
        path
    }
    /// Find the actual floor cell, then choose the highest visible support below
    /// the listener. At a coplanar seam the same first owner as terrain wins.
    fn owner(&self, position: Vec3) -> Option<usize> {
        if !position.is_finite() {
            return None;
        }
        let mut best = None::<(f32, usize)>;
        let complete = visit(
            &self.cell_nodes,
            &self.cells,
            |b| contains(b, position),
            |cell| {
                if let Some(y) = cell.support(position, &self.rooms)
                    && best.is_none_or(|(height, index)| {
                        y > height || (y.to_bits() == height.to_bits() && cell.owner < index)
                    })
                {
                    best = Some((y, cell.owner));
                }
                true
            },
        );
        if complete {
            best.map(|(_, index)| index)
        } else {
            None
        }
    }

    /// Explicit air and score selections belong to the physical occupant.
    /// Reflections may blend through an opening, authored selections never do.
    #[must_use]
    pub fn room_audio_at(&self, position: Vec3) -> (Option<RoomAmbience>, Option<MusicId>) {
        if self.audio.is_empty() {
            return (None, None);
        }
        self.owner(position)
            .and_then(|index| self.rooms.get(index))
            .map_or((None, None), |room| (room.ambience, room.music))
    }

    /// Three-band Sabine estimate, including the local vault, material response
    /// and the current unblocked area of actual shared openings.
    #[must_use]
    pub fn room_at(&self, position: Vec3) -> RoomResponse {
        let Some(owner) = self.owner(position) else {
            return RoomResponse::default();
        };
        let Some(room) = self.rooms.get(owner) else {
            return RoomResponse::default();
        };
        let response = room.response_at(position, self);
        if response.wet <= 0.0 {
            return response;
        }
        let mut result = self.blend_at_opening(owner, position, response);
        if !room.in_passage(position) {
            // A partition, curve or open bay can put the nearest reflecting
            // face well away from a room's nominal edge.
            let [x, y, z] = result.early_paths;
            result.early_paths = [
                self.early_path(position, WallAxis::X, x),
                y,
                self.early_path(position, WallAxis::Z, z),
            ];
        }
        result
    }

    /// One bounded diameter per horizontal axis, shared by all world voices.
    /// The largest useful round trip fits the existing 8,000-frame delay.
    fn early_path(&self, position: Vec3, axis: WallAxis, fallback: f32) -> f32 {
        const RADIUS: f32 = 28.0;
        let endpoint = |offset| match axis {
            WallAxis::X => Vec3::new(position.x + offset, position.y, position.z),
            WallAxis::Z => Vec3::new(position.x, position.y, position.z + offset),
        };
        let from = endpoint(-RADIUS);
        let to = endpoint(RADIUS);
        let mut closest = RADIUS;
        let mut observe = |(start, end): (f32, f32)| {
            let distance = (start - 0.5).max(0.5 - end).max(0.0) * (2.0 * RADIUS);
            closest = closest.min(distance);
        };
        if !visit(
            &self.nodes,
            &self.surfaces,
            |bounds| segment_box(from, to, bounds),
            |surface| {
                if let Some(span) = surface_span(from, to, surface) {
                    observe(span);
                }
                true
            },
        ) {
            return fallback;
        }
        for door in self
            .doors
            .iter()
            .flatten()
            .take(256)
            .chain(self.elevators.iter().take(192))
        {
            if let Some(span) = door_span(from, to, door) {
                observe(span);
            }
        }
        if closest < RADIUS {
            (2.0 * closest).max(0.5)
        } else {
            fallback
        }
    }
}

fn closure(door: &DoorRuntime) -> f32 {
    if door.has_leaf() {
        1.0 - door.angle().to_radians().sin().abs()
    } else {
        0.0
    }
}
fn block(path: &mut AcousticPath, material: AcousticMaterial) {
    path.transmission = (path.transmission * material.transmission).max(0.025);
    path.cutoff_hz = path.cutoff_hz.min(
        (1.0 - material.absorption.get(2).copied().unwrap_or_default()).mul_add(2_500.0, 450.0),
    );
}
fn contains(b: WallAabb, p: Vec3) -> bool {
    p.x >= b.min_x - 0.02
        && p.x <= b.max_x + 0.02
        && p.y >= b.min_y - 0.02
        && p.y <= b.max_y + 0.02
        && p.z >= b.min_z - 0.02
        && p.z <= b.max_z + 0.02
}
fn segment_box(from: Vec3, to: Vec3, b: WallAabb) -> bool {
    segment_span(from, to, b).is_some()
}
fn segment_span(from: Vec3, to: Vec3, b: WallAabb) -> Option<(f32, f32)> {
    let mut enter = 0.001_f32;
    let mut leave = 0.999_f32;
    let world = [
        (from.x, to.x, b.min_x, b.max_x),
        (from.y, to.y, b.min_y, b.max_y),
        (from.z, to.z, b.min_z, b.max_z),
    ];
    // Keep the world-axis limits of each roof band, then intersect the
    // actual sides and ends in wall space. Axis-only nodes stay on the fast path.
    let local = b.oriented.map(|_| {
        let (low, high) = b.local_bounds();
        let start = b.local_point(from);
        let end = b.local_point(to);
        [
            (start.x, end.x, low.x, high.x),
            (start.z, end.z, low.z, high.z),
        ]
    });
    for (origin, end, low, high) in world.into_iter().chain(local.into_iter().flatten()) {
        let delta = end - origin;
        if delta.abs() < 1.0e-6 {
            if origin < low || origin > high {
                return None;
            }
        } else {
            let a = (low - origin) / delta;
            let c = (high - origin) / delta;
            enter = enter.max(a.min(c));
            leave = leave.min(a.max(c));
            if enter > leave {
                return None;
            }
        }
    }
    Some((enter, leave))
}
/// Share the fixed-depth traversal between collision and spatial ownership.
/// Return false on an early stop or exhausted query, never a partial success.
fn visit<T>(
    nodes: &[Node],
    values: &[T],
    intersects: impl Fn(WallAabb) -> bool,
    mut accept: impl FnMut(&T) -> bool,
) -> bool {
    let mut stack = [0_usize; 64];
    let mut len = usize::from(!nodes.is_empty());
    for _ in 0..256_u16 {
        if len == 0 {
            return true;
        }
        len = len.saturating_sub(1);
        let Some(node) = stack.get(len).and_then(|index| nodes.get(*index)) else {
            return false;
        };
        if !intersects(node.bounds) {
            continue;
        }
        if let Some(children) = node.children {
            for child in children {
                let Some(slot) = stack.get_mut(len) else {
                    return false;
                };
                *slot = child;
                len = len.saturating_add(1);
            }
        } else if !values
            .get(node.range.clone())
            .is_some_and(|items| items.iter().all(&mut accept))
        {
            return false;
        }
    }
    len == 0
}

fn build_node<T>(
    nodes: &mut Vec<Node>,
    surfaces: &mut [T],
    base: usize,
    bounds_of: impl Fn(&T) -> WallAabb + Copy,
) -> usize {
    let bounds = surfaces.iter().fold(
        WallAabb {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            min_z: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
            max_z: f32::NEG_INFINITY,
            step_up: 0.0,
            oriented: None,
        },
        |mut b, s| {
            let item = bounds_of(s);
            b.min_x = b.min_x.min(item.min_x);
            b.min_y = b.min_y.min(item.min_y);
            b.min_z = b.min_z.min(item.min_z);
            b.max_x = b.max_x.max(item.max_x);
            b.max_y = b.max_y.max(item.max_y);
            b.max_z = b.max_z.max(item.max_z);
            b
        },
    );
    let index = nodes.len();
    nodes.push(Node {
        bounds,
        range: base..base.saturating_add(surfaces.len()),
        children: None,
    });
    if surfaces.len() > 4 {
        let extent = Vec3::new(
            bounds.max_x - bounds.min_x,
            bounds.max_y - bounds.min_y,
            bounds.max_z - bounds.min_z,
        );
        let axis: u8 = if extent.y > extent.x.max(extent.z) {
            1
        } else if extent.x >= extent.z {
            0
        } else {
            2
        };
        surfaces.sort_unstable_by(|a, b| {
            let center = |s: &T| {
                let item = bounds_of(s);
                match axis {
                    0 => item.min_x + item.max_x,
                    1 => item.min_y + item.max_y,
                    _ => item.min_z + item.max_z,
                }
            };
            center(a).total_cmp(&center(b))
        });
        let half = surfaces.len() / 2;
        let (left, right) = surfaces.split_at_mut(half);
        let children = [
            build_node(nodes, left, base, bounds_of),
            build_node(nodes, right, base.saturating_add(half), bounds_of),
        ];
        if let Some(node) = nodes.get_mut(index) {
            node.children = Some(children);
        }
    }
    index
}

// Distinct oriented walls can share an AABB. An axis-aligned prop inside
// that same box must also remain a separate acoustic barrier.
type BarrierKey = ([u32; 6], Option<[u32; 6]>);
fn box_key(bounds: WallAabb) -> BarrierKey {
    let extent = [
        bounds.min_x,
        bounds.max_x,
        bounds.min_y,
        bounds.max_y,
        bounds.min_z,
        bounds.max_z,
    ]
    .map(f32::to_bits);
    let footprint = bounds.oriented.map(|rect| {
        [
            rect.start.x,
            rect.start.y,
            rect.tangent.x,
            rect.tangent.y,
            rect.length,
            rect.half_thickness,
        ]
        .map(f32::to_bits)
    });
    (extent, footprint)
}

fn wall_material(
    wall: &crate::engine::level::WallDef,
    default: &str,
    material: &impl Fn(&str) -> AcousticMaterial,
) -> AcousticMaterial {
    let names = match wall.axis() {
        WallAxis::X => ["north", "south"],
        WallAxis::Z => ["west", "east"],
    };
    face_average(names.map(|name| {
        material(
            wall.face_ref(name, crate::engine::level::MaterialRef::id(default))
                .id,
        )
    }))
}

fn face_average([front, back]: [AcousticMaterial; 2]) -> AcousticMaterial {
    AcousticMaterial {
        absorption: std::array::from_fn(|i| {
            f32::midpoint(
                front.absorption.get(i).copied().unwrap_or_default(),
                back.absorption.get(i).copied().unwrap_or_default(),
            )
        }),
        transmission: f32::midpoint(front.transmission, back.transmission),
    }
}

/// Use the same convex terrain patches as rendered backing and rigid bodies.
/// Material-only cuts subdivide these prisms without changing their geometry.
fn append_horizontals(
    scene: &mut AcousticScene,
    rooms: &mut [RoomBuilder<'_>],
    level: &LevelDef,
    surfaces: &LevelSurfaces<'_>,
    material: &impl Fn(&str) -> AcousticMaterial,
) {
    use crate::engine::level::{WalkableCeiling, WalkableFloor};
    let floors = WalkableFloor::from_level(level).structural_patches();
    let ceilings = WalkableCeiling::from_level(level).physical_patches(&floors);
    let water = rooms::Water::new(level, !rooms.is_empty());
    let grids: Vec<_> = surfaces
        .rooms()
        .iter()
        .map(|room| surfaces.finish_grid(room))
        .collect();
    for patch in floors.iter().chain(&ceilings) {
        let [origin, along_x, opposite, along_z] = patch.corners;
        let (centre_x, centre_z) = (
            f32::midpoint(origin.x, opposite.x),
            f32::midpoint(origin.z, opposite.z),
        );
        let Some((owner, room)) = surfaces.rooms().iter().enumerate().find(|(_, room)| {
            (room.floor_y - patch.room_floor_y).abs() < 1.0e-4
                && room.contains(centre_x, centre_z)
                && (!patch.ceiling
                    || (room.ceiling_y_at(centre_x, centre_z)
                        - f32::midpoint(origin.y, opposite.y))
                    .abs()
                        < 1.0e-4)
        }) else {
            continue;
        };
        let sx = (along_x.y - origin.y) / (along_x.x - origin.x);
        let sz = (along_z.y - origin.y) / (along_z.z - origin.z);
        let height = |(px, pz)| sx.mul_add(px - origin.x, sz.mul_add(pz - origin.z, origin.y));
        if patch.ceiling {
            push_plane(
                &mut scene.surfaces,
                (origin.x, opposite.x, origin.z, opposite.z),
                height,
                patch.backing,
                true,
                material(
                    room.ceiling_material
                        .as_deref()
                        .unwrap_or(&level.defaults.ceiling),
                ),
            );
            continue;
        }
        let Some(grid) = grids.get(owner) else {
            continue;
        };
        let cell = Cell::new(owner, room, patch, sx, sz);
        if !rooms.is_empty() && patch.belt.is_none() {
            scene.cells.push(cell);
        }
        for z_span in grid.zs.windows(2) {
            let &[z0, z1] = z_span else {
                continue;
            };
            for x_span in grid.xs.windows(2) {
                let &[x0, x1] = x_span else {
                    continue;
                };
                let bounds = (
                    x0.max(origin.x),
                    x1.min(opposite.x),
                    z0.max(origin.z),
                    z1.min(opposite.z),
                );
                if bounds.0 >= bounds.1 || bounds.2 >= bounds.3 {
                    continue;
                }
                let centre = (
                    f32::midpoint(bounds.0, bounds.1),
                    f32::midpoint(bounds.2, bounds.3),
                );
                let id = floor_material(level, surfaces, room, centre);
                let finish = material(id);
                if patch.belt.is_none()
                    && let Some(builder) = rooms.get_mut(owner)
                {
                    builder.add_floor(cell, bounds, finish, &water);
                }
                push_plane(
                    &mut scene.surfaces,
                    bounds,
                    height,
                    patch.backing,
                    false,
                    finish,
                );
            }
        }
    }
}

fn floor_material<'a>(
    level: &'a LevelDef,
    surfaces: &LevelSurfaces<'a>,
    room: &'a crate::engine::level::RoomDef,
    (x, z): (f32, f32),
) -> &'a str {
    let base = room.material.as_deref().unwrap_or(&level.defaults.floor);
    if let Some(ramp) = surfaces.ramp_at(x, z) {
        return ramp.material.as_deref().unwrap_or(base);
    }
    if let Some(stair) = surfaces.stair_at(x, z) {
        return stair.material.as_deref().unwrap_or(base);
    }
    surfaces
        .region_at(x, z)
        .and_then(|region| region.material.as_deref())
        .or_else(|| {
            level
                .floor_patches
                .iter()
                .rev()
                .find(|patch| {
                    x >= patch.x
                        && x <= patch.x + patch.width
                        && z >= patch.z
                        && z <= patch.z + patch.depth
                })
                .map(|patch| patch.material.as_str())
        })
        .unwrap_or(base)
}

fn push_plane(
    output: &mut Vec<Surface>,
    (x0, x1, z0, z1): (f32, f32, f32, f32),
    y_at: impl Fn((f32, f32)) -> f32,
    backing: f32,
    ceiling: bool,
    material: AcousticMaterial,
) {
    if x1 <= x0 || z1 <= z0 {
        return;
    }
    let y = y_at((x0, z0));
    let sx = (y_at((x1, z0)) - y) / (x1 - x0);
    let sz = (y_at((x0, z1)) - y) / (z1 - z0);
    let plane = Vec3::new(sx, sz.mul_add(-z0, sx.mul_add(-x0, y)), sz);
    let heights = [y, y_at((x1, z0)), y_at((x0, z1)), y_at((x1, z1))];
    let mut bounds = WallAabb::with_y(
        x0,
        heights.into_iter().fold(f32::INFINITY, f32::min),
        z0,
        x1 - x0,
        0.0,
        z1 - z0,
    );
    bounds.max_y = heights.into_iter().fold(f32::NEG_INFINITY, f32::max);
    if ceiling {
        bounds.max_y = backing;
    } else {
        bounds.min_y = backing;
    }
    // Remove grid subdivisions only when their exact material and plane agree.
    // Each room owns a small build-time list; queries never merge or allocate.
    loop {
        let adjacent = output.iter().position(|saved| {
            saved.material == material
                && saved.plane == Some((plane, ceiling))
                && if ceiling {
                    saved.bounds.max_y.to_bits() == backing.to_bits()
                } else {
                    saved.bounds.min_y.to_bits() == backing.to_bits()
                }
                && ((saved.bounds.min_x.to_bits() == bounds.min_x.to_bits()
                    && saved.bounds.max_x.to_bits() == bounds.max_x.to_bits()
                    && (saved.bounds.max_z.to_bits() == bounds.min_z.to_bits()
                        || saved.bounds.min_z.to_bits() == bounds.max_z.to_bits()))
                    || (saved.bounds.min_z.to_bits() == bounds.min_z.to_bits()
                        && saved.bounds.max_z.to_bits() == bounds.max_z.to_bits()
                        && (saved.bounds.max_x.to_bits() == bounds.min_x.to_bits()
                            || saved.bounds.min_x.to_bits() == bounds.max_x.to_bits())))
        });
        let Some(index) = adjacent else { break };
        let saved = output.swap_remove(index).bounds;
        bounds.min_x = bounds.min_x.min(saved.min_x);
        bounds.max_x = bounds.max_x.max(saved.max_x);
        bounds.min_y = bounds.min_y.min(saved.min_y);
        bounds.max_y = bounds.max_y.max(saved.max_y);
        bounds.min_z = bounds.min_z.min(saved.min_z);
        bounds.max_z = bounds.max_z.max(saved.max_z);
    }
    output.push(Surface {
        bounds,
        material,
        plane: Some((plane, ceiling)),
    });
}

fn surface_span(from: Vec3, to: Vec3, surface: &Surface) -> Option<(f32, f32)> {
    let (mut enter, mut leave) = segment_span(from, to, surface.bounds)?;
    let Some((plane, ceiling)) = surface.plane else {
        return Some((enter, leave));
    };
    let sign = if ceiling { 1.0 } else { -1.0 };
    let distance = |p: Vec3| sign * (p.y - plane.x.mul_add(p.x, plane.z.mul_add(p.z, plane.y)));
    let start = distance(from);
    let delta = distance(to) - start;
    if delta.abs() < 1.0e-6 {
        return (start >= 0.0).then_some((enter, leave));
    }
    let crossing = -start / delta;
    if delta > 0.0 {
        enter = enter.max(crossing);
    } else {
        leave = leave.min(crossing);
    }
    (enter <= leave).then_some((enter, leave))
}

fn door_span(from: Vec3, to: Vec3, door: &DoorCollider) -> Option<(f32, f32)> {
    let local = |v: Vec3| {
        Vec3::new(
            (v.x - door.hinge_x).mul_add(door.dir_x, (v.z - door.hinge_z) * door.dir_z),
            v.y,
            (v.z - door.hinge_z).mul_add(door.dir_x, -(v.x - door.hinge_x) * door.dir_z),
        )
    };
    segment_span(
        local(from),
        local(to),
        WallAabb::with_y(
            0.0,
            door.hinge_y,
            -door.thickness * 0.5,
            door.width,
            door.height,
            door.thickness,
        ),
    )
}

#[derive(Clone, Copy)]
struct Hit {
    span: (f32, f32),
    material: AcousticMaterial,
}
#[derive(Default)]
struct Hits {
    entries: [Option<Hit>; 32],
    overflow: bool,
}
impl Hits {
    fn insert(&mut self, mut span: (f32, f32), mut material: AcousticMaterial) {
        // Touching leaves, coincident carrier cells and slabs are one barrier.
        // Merge intervals transitively, independently of BVH traversal order.
        loop {
            let overlap = self.entries.iter().position(|entry| {
                entry.is_some_and(|hit| {
                    hit.span.0 <= span.1 + 1.0e-6 && hit.span.1 >= span.0 - 1.0e-6
                })
            });
            let Some(index) = overlap else { break };
            if let Some(hit) = self.entries.get_mut(index).and_then(Option::take) {
                span = (span.0.min(hit.span.0), span.1.max(hit.span.1));
                material.transmission = material.transmission.min(hit.material.transmission);
                for (value, other) in material.absorption.iter_mut().zip(hit.material.absorption) {
                    *value = value.max(other);
                }
            }
        }
        if let Some(slot) = self.entries.iter_mut().find(|entry| entry.is_none()) {
            *slot = Some(Hit { span, material });
        } else {
            self.overflow = true;
        }
    }
}

/// Project one actual wall face/opening onto this room, clipping both length
/// and height. Normalized footprints permit walls beginning outside the room.
fn wall_room_area(
    room: &crate::engine::level::RoomDef,
    wall: &crate::engine::level::WallDef,
    start: f32,
    end: f32,
    bottom: f32,
    top: f32,
) -> f32 {
    let (x0, x1, z0, z1) = room.bounds();
    let (wx, wz) = wall.min_corner();
    if wx + wall.width.abs() < x0 || wx > x1 || wz + wall.depth.abs() < z0 || wz > z1 {
        return 0.0;
    }
    let (origin, low, high, across) = match wall.axis() {
        WallAxis::X => (wx, x0, x1, wall.depth.abs().mul_add(0.5, wz).clamp(z0, z1)),
        WallAxis::Z => (wz, z0, z1, wall.width.abs().mul_add(0.5, wx).clamp(x0, x1)),
    };
    let a = (origin + start.min(end)).max(low).max(origin);
    let b = (origin + start.max(end))
        .min(high)
        .min(origin + wall.length());
    let clipped_bottom = bottom.max(room.floor_y).max(wall.y);
    let clipped_top = wall.height.map_or(top, |height| top.min(wall.y + height));
    if a >= b || clipped_bottom >= clipped_top {
        return 0.0;
    }
    let ceiling_at = |along| match wall.axis() {
        WallAxis::X => room.ceiling_y_at(along, across),
        WallAxis::Z => room.ceiling_y_at(across, along),
    };
    let ridge = room
        .ridge_across()
        .filter(|_| {
            room.ceiling
                .ridge_axis()
                .is_some_and(|axis| axis != wall.axis())
        })
        .unwrap_or(a)
        .clamp(a, b);
    [(a, ridge), (ridge, b)]
        .into_iter()
        .map(|(left, right)| {
            let (y0, y1) = (ceiling_at(left), ceiling_at(right));
            let mut cuts = [left, right, left, right];
            if (y1 - y0).abs() > 1.0e-6 {
                for (slot, height) in cuts.iter_mut().skip(2).zip([clipped_bottom, clipped_top]) {
                    *slot = ((height - y0) / (y1 - y0))
                        .clamp(0.0, 1.0)
                        .mul_add(right - left, left);
                }
            }
            cuts.sort_unstable_by(f32::total_cmp);
            cuts.windows(2)
                .map(|span| {
                    let l = span.first().copied().unwrap_or(left);
                    let r = span.get(1).copied().unwrap_or(right);
                    (r - l)
                        * f32::midpoint(
                            (ceiling_at(l).min(clipped_top) - clipped_bottom).max(0.0),
                            (ceiling_at(r).min(clipped_top) - clipped_bottom).max(0.0),
                        )
                })
                .sum::<f32>()
        })
        .sum()
}
