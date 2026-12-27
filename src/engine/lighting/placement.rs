//! Shared fixture mounting and room ownership for geometry and live sources.
//! Positions are derived from authored surfaces, with no illumination data.

use super::tuning::{
    FIXTURE_DROP_M, REFERENCE_CEILING_HEIGHT_M, WALL_LIGHT_DEFAULT_HEIGHT_M, fixture_profile,
};
use crate::engine::level::{
    CeilingProfileDef, LevelDef, LightFixtureDef, LightMount, ROOM_EDGE_EPS_M,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RoomVolume {
    /// Room footprint (normalised so `x0 <= x1`).
    pub x0: f32,
    pub x1: f32,
    pub z0: f32,
    pub z1: f32,
    /// World Y of the room's own floor plane.
    pub floor_y: f32,
    /// Clear eave height in metres (always positive): floor to `height`.
    pub height_m: f32,
    /// Ceiling profile of the room, sanitised for lookup.
    pub profile: CeilingProfileDef,
    /// Floor area in square metres.
    pub area_m2: f32,
}

impl RoomVolume {
    /// World Y of this room's ceiling surface at `(x, z)`.
    #[must_use]
    pub fn ceiling_y_at(&self, x: f32, z: f32) -> f32 {
        crate::engine::level::ceiling_y_for_volume(
            (self.x0, self.x1, self.z0, self.z1),
            self.floor_y,
            self.height_m,
            self.profile,
            x,
            z,
        )
    }

    /// Vertical span of the room's air at `(x, z)`: floor to ceiling.
    fn span_at(&self, x: f32, z: f32) -> (f32, f32) {
        let ceiling = self.ceiling_y_at(x, z);
        let ceiling_y = if ceiling.is_finite() {
            ceiling
        } else {
            self.floor_y + self.height_m
        };
        (self.floor_y, ceiling_y)
    }
}

#[derive(Clone, Copy, Debug)]
struct Region {
    bounds: (f32, f32, f32, f32),
    offset: f32,
}

/// Conservative XZ candidates in original room order. Quantile boundaries keep
/// the fixed 16-by-16 table useful for sparse layouts without coordinate casts.
#[derive(Clone, Debug, Default)]
struct RoomIndex {
    x_edges: Vec<f32>,
    z_edges: Vec<f32>,
    cells: Vec<Vec<usize>>,
}

impl RoomIndex {
    fn new(rooms: &[RoomVolume]) -> Self {
        if rooms.len() <= 8
            || rooms.iter().any(|room| {
                [room.x0, room.x1, room.z0, room.z1]
                    .iter()
                    .any(|bound| !bound.is_finite())
            })
        {
            return Self {
                cells: vec![(0..rooms.len()).collect()],
                ..Self::default()
            };
        }
        let edges = |mut values: Vec<f32>| {
            values.sort_by(f32::total_cmp);
            (1_usize..16)
                .filter_map(|step| values.get(values.len().saturating_mul(step) / 16).copied())
                .collect::<Vec<_>>()
        };
        let x_edges = edges(rooms.iter().map(|room| room.x0 - ROOM_EDGE_EPS_M).collect());
        let z_edges = edges(rooms.iter().map(|room| room.z0 - ROOM_EDGE_EPS_M).collect());
        let mut cells = vec![Vec::new(); 256];
        for (index, room) in rooms.iter().enumerate() {
            let x0 = x_edges.partition_point(|edge| *edge <= room.x0 - ROOM_EDGE_EPS_M);
            let x1 = x_edges.partition_point(|edge| *edge <= room.x1 + ROOM_EDGE_EPS_M);
            let z0 = z_edges.partition_point(|edge| *edge <= room.z0 - ROOM_EDGE_EPS_M);
            let z1 = z_edges.partition_point(|edge| *edge <= room.z1 + ROOM_EDGE_EPS_M);
            for z in z0..=z1 {
                for x in x0..=x1 {
                    if let Some(cell) = cells.get_mut(z.saturating_mul(16).saturating_add(x)) {
                        cell.push(index);
                    }
                }
            }
        }
        Self {
            x_edges,
            z_edges,
            cells,
        }
    }

    fn candidates(&self, x: f32, z: f32) -> &[usize] {
        if !x.is_finite() || !z.is_finite() {
            return &[];
        }
        let cell = if self.cells.len() <= 1 {
            0
        } else {
            let x_partition = self.x_edges.partition_point(|edge| *edge <= x);
            let z_partition = self.z_edges.partition_point(|edge| *edge <= z);
            z_partition.saturating_mul(16).saturating_add(x_partition)
        };
        self.cells.get(cell).map_or(&[], Vec::as_slice)
    }
}

/// Corner clearance under a sloped ceiling keeps the entire panel below the roof.
fn panel_min_ceiling_y(
    room: Option<&RoomVolume>,
    fallback: f32,
    x: f32,
    z: f32,
    half_w: f32,
    half_d: f32,
) -> f32 {
    let Some(room_index) = room else {
        return fallback;
    };
    let mut lowest = f32::INFINITY;
    for corner_x in [x - half_w, x + half_w] {
        for corner_z in [z - half_d, z + half_d] {
            lowest = lowest.min(room_index.ceiling_y_at(corner_x, corner_z));
        }
    }
    if lowest.is_finite() { lowest } else { fallback }
}

/// Structural data shared by emitters, rendered fixtures and editor picking.
#[derive(Clone, Debug, Default)]
pub struct FixturePlacement {
    rooms: Vec<RoomVolume>,
    room_index: RoomIndex,
    regions: Vec<Region>,
    default_ceiling_y: f32,
}

impl FixturePlacement {
    #[must_use]
    pub fn new(level: &LevelDef) -> Self {
        let mut rooms = Vec::new();
        let mut first = None;
        for room in level.room_iter() {
            let _eave = first.get_or_insert_with(|| room.eave_y());
            let x0 = room.x.min(room.x + room.width);
            let x1 = room.x.max(room.x + room.width);
            let z0 = room.z.min(room.z + room.depth);
            let z1 = room.z.max(room.z + room.depth);
            let width = if (x1 - x0).is_finite() {
                (x1 - x0).max(0.0)
            } else {
                0.0
            };
            let depth = if (z1 - z0).is_finite() {
                (z1 - z0).max(0.0)
            } else {
                0.0
            };
            let height_m = if room.height.is_finite() && room.height > 0.0 {
                room.height
            } else {
                REFERENCE_CEILING_HEIGHT_M
            };
            // The eave height remains the placement datum outdoors and for a malformed gable.
            let profile = match room.ceiling {
                crate::engine::level::CeilingProfileDef::Gable {
                    ridge_rise,
                    ridge: _,
                } if !(ridge_rise.is_finite() && ridge_rise > 0.0) => {
                    crate::engine::level::CeilingProfileDef::Flat
                }
                crate::engine::level::CeilingProfileDef::Open => {
                    crate::engine::level::CeilingProfileDef::Flat
                }
                profile @ (crate::engine::level::CeilingProfileDef::Flat
                | crate::engine::level::CeilingProfileDef::Gable {
                    ridge: _,
                    ridge_rise: _,
                }) => profile,
            };
            rooms.push(RoomVolume {
                x0,
                x1,
                z0,
                z1,
                floor_y: if room.floor_y.is_finite() {
                    room.floor_y
                } else {
                    0.0
                },
                height_m,
                profile,
                area_m2: width * depth,
            });
        }
        let regions = level
            .floor_regions
            .iter()
            .map(|r| Region {
                bounds: r.bounds(),
                offset: r.offset(),
            })
            .collect();
        Self {
            room_index: RoomIndex::new(&rooms),
            rooms,
            regions,
            default_ceiling_y: first.unwrap_or(REFERENCE_CEILING_HEIGHT_M),
        }
    }

    pub(super) fn rooms(&self) -> &[RoomVolume] {
        &self.rooms
    }

    pub(crate) fn retained_heap_bytes(&self) -> usize {
        const fn allocation<T>(v: &Vec<T>) -> usize {
            v.capacity().saturating_mul(std::mem::size_of::<T>())
        }
        let index = &self.room_index;
        let cells = index
            .cells
            .iter()
            .map(allocation)
            .fold(allocation(&index.cells), usize::saturating_add);
        cells
            .saturating_add(allocation(&index.x_edges))
            .saturating_add(allocation(&index.z_edges))
            .saturating_add(allocation(&self.rooms))
            .saturating_add(allocation(&self.regions))
    }

    /// The room a world position belongs to, or `None` outside every room.
    ///
    /// Deterministic ownership rule for the overlapping/intersecting rooms this
    /// engine allows: the *smallest-area* containing room wins, and equal areas
    /// keep the level's own room order. This is the single shared containment
    /// helper used for lighting, so fixtures are never double counted.
    #[must_use]
    pub fn room_index_at(&self, x: f32, z: f32) -> Option<usize> {
        self.indexed_room(x, None, z)
    }

    /// The room whose air volume contains `(x, y, z)`.
    ///
    /// Room footprints may overlap — stacked rooms share XZ — so a lookup that
    /// ignored Y would resolve a point on the upper floor to whichever of the
    /// two rooms the area tie-break preferred. This prefers the smallest room
    /// whose vertical span at `(x, z)` contains `y`, then falls back to the
    /// historical footprint rule when `y` is outside every span (a point above
    /// a roof, for example).
    #[must_use]
    pub fn room_index_at_height(&self, x: f32, y: f32, z: f32) -> Option<usize> {
        self.indexed_room(x, Some(y), z)
            .or_else(|| y.is_finite().then(|| self.room_index_at(x, z)).flatten())
    }

    fn indexed_room(&self, x: f32, y: Option<f32>, z: f32) -> Option<usize> {
        if !x.is_finite() || !z.is_finite() || y.is_some_and(|value| !value.is_finite()) {
            return None;
        }
        let margin = ROOM_EDGE_EPS_M;
        // Recesses alter the lower boundary of the air volume, never the
        // mounting plane. Later floor regions win, as in LevelSurfaces.
        let floor_offset = y.map_or(0.0, |_| {
            self.regions
                .iter()
                .rev()
                .find(|region| {
                    let (x0, x1, z0, z1) = region.bounds;
                    x >= x0 && x <= x1 && z >= z0 && z <= z1
                })
                .map_or(0.0, |region| region.offset)
        });
        let mut best: Option<usize> = None;
        for &index in self.room_index.candidates(x, z) {
            let Some(room) = self.rooms.get(index) else {
                continue;
            };
            if x < room.x0 - margin
                || x > room.x1 + margin
                || z < room.z0 - margin
                || z > room.z1 + margin
            {
                continue;
            }
            if let Some(mount_y) = y {
                let (floor, ceiling) = room.span_at(x, z);
                if mount_y < floor + floor_offset - ROOM_EDGE_EPS_M
                    || mount_y > ceiling + ROOM_EDGE_EPS_M
                {
                    continue;
                }
            }
            match best {
                Some(current)
                    if self
                        .rooms
                        .get(current)
                        .is_some_and(|info| info.area_m2 <= room.area_m2) => {}
                _ => best = Some(index),
            }
        }
        best
    }

    /// Lowest safe panel height across the fixture footprint.
    #[must_use]
    pub fn fixture_panel_y(&self, x: f32, z: f32, half_w: f32, half_d: f32) -> f32 {
        panel_min_ceiling_y(
            self.room_index_at(x, z)
                .and_then(|index| self.rooms.get(index)),
            self.default_ceiling_y,
            x,
            z,
            half_w.max(0.0),
            half_d.max(0.0),
        ) - FIXTURE_DROP_M
    }

    /// Local housing to world space. Ceiling models keep their quarter turn,
    /// while a wall model faces local +Z before its exact authored yaw.
    pub(crate) fn fixture_model_matrix(&self, fixture: &LightFixtureDef) -> glam::Mat4 {
        let rotation = if fixture.mount == LightMount::Wall {
            fixture.rotation_degrees
        } else if super::fixture_is_turned(fixture.rotation_degrees) {
            -90.0
        } else {
            0.0
        };
        glam::Mat4::from_rotation_translation(
            glam::Quat::from_rotation_y(rotation.to_radians()),
            glam::Vec3::new(
                fixture.x,
                self.fixture_y_for(fixture) + fixture_profile(&fixture.fixture).model_offset_y,
                fixture.z,
            ),
        )
    }

    /// Explicit world heights take precedence over automatic mounting.
    #[must_use]
    pub fn fixture_y_for(&self, light: &LightFixtureDef) -> f32 {
        match light.mount {
            LightMount::Wall => self.wall_fixture_y(light.x, light.z, light.y),
            LightMount::Ceiling => {
                if let Some(y) = light.y.filter(|y| y.is_finite()) {
                    return y;
                }
                let profile = fixture_profile(&light.fixture);
                let (half_w, half_d) = profile.shape().half_extents_rotated(light.rotation_degrees);
                self.fixture_panel_y(light.x, light.z, half_w, half_d)
            }
        }
    }

    #[must_use]
    pub fn wall_fixture_y(&self, x: f32, z: f32, authored: Option<f32>) -> f32 {
        authored.filter(|y| y.is_finite()).unwrap_or_else(|| {
            self.room_index_at(x, z)
                .and_then(|index| self.rooms.get(index))
                .map_or(0.0, |room| room.floor_y)
                + WALL_LIGHT_DEFAULT_HEIGHT_M
        })
    }
}
