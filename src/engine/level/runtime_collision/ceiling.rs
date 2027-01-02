//! Installed overhead profiles, body clearance and the ceiling collision codec.

use super::{collision_box_limit, collision_values_finite, write_collision_count};
use crate::engine::collision::WallAabb;
use crate::engine::level::{
    CeilingProfileDef, LevelDef, ROOM_EDGE_EPS_M, WallAxis, ceiling_y_for_volume,
};
use crate::engine::package::binary::{Reader, Writer};

/// One room of the walkable ceiling model.
///
/// The room's profile maths stay in [`ceiling_y_for_volume`], so the ceiling a
/// jumping player bumps against is by construction the same surface the mesh
/// and the fixtures resolved.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct WalkableCeilingRoom {
    /// Room footprint `(x0, x1, z0, z1)`, normalised.
    pub(super) bounds: (f32, f32, f32, f32),
    pub(super) floor_y: f32,
    height: f32,
    pub(super) profile: CeilingProfileDef,
}

impl WalkableCeilingRoom {
    /// True when `(x, z)` lies inside the footprint, with the same edge
    /// tolerance every other surface query uses.
    fn contains(&self, x: f32, z: f32) -> bool {
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        let (x0, x1, z0, z1) = self.bounds;
        x >= x0 - ROOM_EDGE_EPS_M
            && x <= x1 + ROOM_EDGE_EPS_M
            && z >= z0 - ROOM_EDGE_EPS_M
            && z <= z1 + ROOM_EDGE_EPS_M
    }

    /// World Y of this room's ceiling at `(x, z)`.
    pub(super) fn ceiling_y_at(&self, x: f32, z: f32) -> f32 {
        ceiling_y_for_volume(self.bounds, self.floor_y, self.height, self.profile, x, z)
    }

    /// Exact height extrema where a disc meets this flat or gabled patch.
    fn disc_height_range(&self, point: glam::Vec2, radius: f32) -> Option<[f32; 2]> {
        self.shape_height_range(point, radius, false)
    }

    pub(super) fn height_above_disc(
        &self,
        point: glam::Vec2,
        radius: f32,
        feet: f32,
    ) -> Option<f32> {
        let [height, _] = self.disc_height_range(point, radius)?;
        (height > feet + crate::engine::collision::CONTACT_EPS).then_some(height)
    }

    fn hull_height_range(&self, point: glam::Vec2, radius: f32) -> Option<[f32; 2]> {
        self.shape_height_range(point, radius, true)
    }

    fn shape_height_range(&self, point: glam::Vec2, radius: f32, square: bool) -> Option<[f32; 2]> {
        let (x0, x1, z0, z1) = self.bounds;
        let x = point.x.clamp(x0, x1);
        let z = point.y.clamp(z0, z1);
        let dx = point.x - x;
        let dz = point.y - z;
        if if square {
            dx.abs() >= radius || dz.abs() >= radius
        } else {
            dx.mul_add(dx, dz * dz) >= radius * radius
        } {
            return None;
        }
        if self.profile == CeilingProfileDef::Flat {
            let height = self.floor_y + self.height;
            return Some([height, height]);
        }
        let reach_x = if square {
            radius
        } else {
            (radius.mul_add(radius, -(dz * dz))).max(0.0).sqrt()
        };
        let reach_z = if square {
            radius
        } else {
            (radius.mul_add(radius, -(dx * dx))).max(0.0).sqrt()
        };
        let lo_x = (point.x - reach_x).clamp(x0, x1);
        let hi_x = (point.x + reach_x).clamp(x0, x1);
        let lo_z = (point.y - reach_z).clamp(z0, z1);
        let hi_z = (point.y + reach_z).clamp(z0, z1);
        // A gable is constant along its ridge. The perpendicular endpoints
        // give its minimum; the ridge, when touched, gives its maximum.
        let heights = [
            self.ceiling_y_at(lo_x, z),
            self.ceiling_y_at(hi_x, z),
            self.ceiling_y_at(x, lo_z),
            self.ceiling_y_at(x, hi_z),
            self.ceiling_y_at(f32::midpoint(x0, x1).clamp(lo_x, hi_x), z),
            self.ceiling_y_at(x, f32::midpoint(z0, z1).clamp(lo_z, hi_z)),
        ];
        Some(
            heights
                .into_iter()
                .fold([f32::INFINITY, f32::NEG_INFINITY], |[low, high], value| {
                    [low.min(value), high.max(value)]
                }),
        )
    }
}

/// Owned, allocation-light ceiling model a controller samples while jumping.
///
/// It is built once per level from the same rooms and profiles
/// [`LevelSurfaces::ceiling_y_at`](crate::engine::level::LevelSurfaces::ceiling_y_at) resolves against, including a gable's
/// ridge, but borrows nothing from the definition. Unlike the borrowing query a
/// point outside every room answers `None`: an off-room spawn or a walkable
/// void has no ceiling to clamp against.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalkableCeiling {
    pub(super) rooms: Vec<WalkableCeilingRoom>,
}

impl WalkableCeiling {
    /// Retained room storage for the prepared-world cache.
    #[must_use]
    pub(crate) const fn retained_heap_bytes(&self) -> usize {
        self.rooms
            .capacity()
            .saturating_mul(std::mem::size_of::<WalkableCeilingRoom>())
    }

    /// Builds the ceiling model for a level.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let rooms = level
            .room_iter()
            // An open-ceiling room has no surface to clamp a jumping player
            // against; it contributes nothing to this model.
            .filter(|room| !room.ceiling.is_open())
            .map(|room| WalkableCeilingRoom {
                bounds: room.bounds(),
                floor_y: if room.floor_y.is_finite() {
                    room.floor_y
                } else {
                    0.0
                },
                height: room.height,
                profile: room.ceiling,
            })
            .collect();
        Self { rooms }
    }

    /// True when the level contains no rooms at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    /// World Y of the ceiling over `(x, z)`, or `None` outside every room.
    ///
    /// The first room in level order containing the point wins, matching the
    /// ownership rule of [`LevelSurfaces::ceiling_y_at`](crate::engine::level::LevelSurfaces::ceiling_y_at).
    #[must_use]
    pub fn ceiling_y_at(&self, x: f32, z: f32) -> Option<f32> {
        self.rooms
            .iter()
            .find(|room| room.contains(x, z))
            .map(|room| room.ceiling_y_at(x, z))
    }

    /// Lowest ceiling touched by the body disc and above its feet.
    ///
    /// The vertical reference prevents a lower storey's ceiling from pulling
    /// an airborne player down. Sampling the whole disc prevents head clipping
    /// at room edges and on pitched ceilings. Surfaces below the feet can
    /// instead receive a descending player through [`Self::surface_below_disc`].
    #[must_use]
    pub fn ceiling_above_disc(&self, x: f32, z: f32, radius: f32, feet: f32) -> Option<f32> {
        self.rooms
            .iter()
            .filter_map(|room| room.height_above_disc(glam::Vec2::new(x, z), radius, feet))
            .min_by(f32::total_cmp)
    }

    /// Same authored surfaces queried by the fixed square player hull.
    pub(crate) fn ceiling_above_hull(&self, x: f32, z: f32, radius: f32, feet: f32) -> Option<f32> {
        self.rooms
            .iter()
            .filter_map(|room| {
                let [height, _] = room.hull_height_range(glam::Vec2::new(x, z), radius)?;
                (height > feet + crate::engine::collision::CONTACT_EPS).then_some(height)
            })
            .min_by(f32::total_cmp)
    }

    /// Highest emitted ceiling plane beneath a descending player's disc.
    ///
    /// A ceiling is also a solid platform from above; selecting it as an
    /// underside while already above it was the stacked-balcony teleport.
    #[must_use]
    pub fn surface_below_disc(&self, point: glam::Vec2, radius: f32, max_y: f32) -> Option<f32> {
        self.rooms
            .iter()
            .filter_map(|room| room.disc_height_range(point, radius).map(|[_, high]| high))
            .filter(|height| *height <= max_y)
            .max_by(f32::total_cmp)
    }

    /// Same authored surfaces queried by the fixed square player hull.
    pub(crate) fn surface_below_hull(
        &self,
        point: glam::Vec2,
        radius: f32,
        max_y: f32,
    ) -> Option<f32> {
        self.rooms
            .iter()
            .filter_map(|room| room.hull_height_range(point, radius).map(|[_, high]| high))
            .filter(|height| *height <= max_y)
            .max_by(f32::total_cmp)
    }

    /// Ceiling patches crossing a body, including a pitched plane crossing its feet.
    pub(crate) fn for_each_body_contact(
        &self,
        point: glam::Vec2,
        radius: f32,
        feet: f32,
        height: f32,
        mut visit: impl FnMut([f32; 2]),
    ) {
        for room in &self.rooms {
            if let Some([low, high]) = room.disc_height_range(point, radius)
                && low < feet + height - crate::engine::collision::CONTACT_EPS
                && high > feet + crate::engine::collision::CONTACT_EPS
            {
                visit([low, high]);
            }
        }
    }

    /// Same authored surfaces queried by the fixed square player hull.
    pub(crate) fn for_each_hull_contact(
        &self,
        point: glam::Vec2,
        radius: f32,
        feet: f32,
        height: f32,
        mut visit: impl FnMut([f32; 2]),
    ) {
        for room in &self.rooms {
            if let Some([low, high]) = room.hull_height_range(point, radius)
                && low < feet + height - crate::engine::collision::CONTACT_EPS
                && high > feet + crate::engine::collision::CONTACT_EPS
            {
                visit([low, high]);
            }
        }
    }

    /// Horizontal footprints of ceiling patches crossing the live body band.
    /// A jump beside a low room must hit the edge of its ceiling as a solid;
    /// a later downward clamp cannot repair that lateral penetration.
    pub(crate) fn for_each_body_barrier(
        &self,
        feet: f32,
        height: f32,
        mut visit: impl FnMut(&WallAabb),
    ) {
        let low = feet + crate::engine::collision::CONTACT_EPS;
        let high = feet + height - crate::engine::collision::CONTACT_EPS;
        for room in &self.rooms {
            let (x0, x1, z0, z1) = room.bounds;
            let eave = room.floor_y + room.height;
            match room.profile {
                CeilingProfileDef::Gable { ridge, ridge_rise } if ridge_rise > 0.0 => {
                    if high <= eave || low >= eave + ridge_rise {
                        continue;
                    }
                    let inner = 1.0 - ((high - eave) / ridge_rise).clamp(0.0, 1.0);
                    let outer = 1.0 - ((low - eave) / ridge_rise).clamp(0.0, 1.0);
                    let (a, b) = match ridge {
                        WallAxis::X => (z0, z1),
                        WallAxis::Z => (x0, x1),
                    };
                    let centre = f32::midpoint(a, b);
                    let half = (b - a) * 0.5;
                    for (start, end) in [
                        (half.mul_add(-outer, centre), half.mul_add(-inner, centre)),
                        (half.mul_add(inner, centre), half.mul_add(outer, centre)),
                    ] {
                        let wall = match ridge {
                            WallAxis::X => {
                                WallAabb::with_y(x0, low, start, x1 - x0, height, end - start)
                            }
                            WallAxis::Z => {
                                WallAabb::with_y(start, low, z0, end - start, height, z1 - z0)
                            }
                        };
                        visit(&wall);
                    }
                }
                CeilingProfileDef::Flat
                | CeilingProfileDef::Gable {
                    ridge: _,
                    ridge_rise: _,
                } if eave > low && eave < high => {
                    visit(&WallAabb::with_y(x0, eave, z0, x1 - x0, 0.0, z1 - z0));
                }
                CeilingProfileDef::Flat
                | CeilingProfileDef::Gable {
                    ridge: _,
                    ridge_rise: _,
                }
                | CeilingProfileDef::Open => {}
            }
        }
    }

    /// Encodes this ceiling model into a compiled collision record: the room
    /// count, then each room's footprint, eave and profile.
    ///
    /// # Errors
    ///
    /// Returns a named error when the model holds more rooms than
    /// [`crate::engine::package::MAX_COLLISION_BOXES`].
    pub(crate) fn write_compiled(&self, writer: &mut Writer) -> Result<(), String> {
        write_collision_count(
            writer,
            self.rooms.len(),
            collision_box_limit(),
            "walkable ceiling room count",
        )?;
        for room in &self.rooms {
            write_ceiling_room(writer, room);
        }
        Ok(())
    }

    /// Decodes a ceiling model from a compiled collision record.
    ///
    /// # Errors
    ///
    /// Returns a named error when the record is truncated, declares an
    /// out-of-range count, or holds a malformed room or profile.
    pub(crate) fn read_compiled(reader: &mut Reader<'_>) -> Result<Self, String> {
        let room_count = reader.count(collision_box_limit(), "walkable ceiling room count")?;
        let mut rooms = Vec::with_capacity(room_count.min(1024));
        for _ in 0..room_count {
            rooms.push(read_ceiling_room(reader)?);
        }
        Ok(Self { rooms })
    }
}

/// Profile byte code of a flat ceiling.
const CEILING_PROFILE_FLAT: u8 = 0;

/// Profile byte code of a gable ceiling.
const CEILING_PROFILE_GABLE: u8 = 1;

/// Ridge-axis byte code of a gable running along X.
const CEILING_RIDGE_X: u8 = 0;

/// Ridge-axis byte code of a gable running along Z.
const CEILING_RIDGE_Z: u8 = 1;

/// Encodes one walkable ceiling room: its footprint, eave and profile.
fn write_ceiling_room(writer: &mut Writer, room: &WalkableCeilingRoom) {
    let (x0, x1, z0, z1) = room.bounds;
    writer.f32(x0);
    writer.f32(x1);
    writer.f32(z0);
    writer.f32(z1);
    writer.f32(room.floor_y);
    writer.f32(room.height);
    match room.profile {
        // An open room never reaches the record: `WalkableCeiling::from_level`
        // filters it. A stray one degrades to its eave (flat), never a panic.
        CeilingProfileDef::Flat | CeilingProfileDef::Open => writer.u8(CEILING_PROFILE_FLAT),
        CeilingProfileDef::Gable { ridge, ridge_rise } => {
            writer.u8(CEILING_PROFILE_GABLE);
            writer.u8(match ridge {
                WallAxis::X => CEILING_RIDGE_X,
                WallAxis::Z => CEILING_RIDGE_Z,
            });
            writer.f32(ridge_rise);
        }
    }
}

/// Decodes one walkable ceiling room.
fn read_ceiling_room(reader: &mut Reader<'_>) -> Result<WalkableCeilingRoom, String> {
    let x0 = reader.f32()?;
    let x1 = reader.f32()?;
    let z0 = reader.f32()?;
    let z1 = reader.f32()?;
    let floor_y = reader.f32()?;
    let height = reader.f32()?;
    if !collision_values_finite(&[x0, x1, z0, z1, floor_y, height]) {
        return Err("walkable ceiling room has a non-finite value".to_string());
    }
    if x0 > x1 || z0 > z1 {
        return Err("walkable ceiling room bounds are inverted".to_string());
    }
    let profile = match reader.u8()? {
        CEILING_PROFILE_FLAT => CeilingProfileDef::Flat,
        CEILING_PROFILE_GABLE => {
            let ridge = match reader.u8()? {
                CEILING_RIDGE_X => WallAxis::X,
                CEILING_RIDGE_Z => WallAxis::Z,
                other => return Err(format!("unknown gable ridge axis code {other}")),
            };
            let ridge_rise = reader.f32()?;
            if !ridge_rise.is_finite() {
                return Err("walkable gable has a non-finite ridge rise".to_string());
            }
            CeilingProfileDef::Gable { ridge, ridge_rise }
        }
        other => return Err(format!("unknown ceiling profile code {other}")),
    };
    Ok(WalkableCeilingRoom {
        bounds: (x0, x1, z0, z1),
        floor_y,
        height,
        profile,
    })
}
