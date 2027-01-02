//! Water sampling, depth and footprint queries and the installed volume codec.

use super::{collision_values_finite, write_collision_count};
use crate::engine::level::{
    DEFAULT_WATER_MATERIAL, LevelDef, LevelSurfaces, WaterMotionDef, WaterShape, WaterSoundProfile,
};
use crate::engine::package::binary::{Reader, Writer};
use crate::engine::package::collision::{
    MAX_COLLISION_WATER_MATERIAL_BYTES, MAX_COLLISION_WATER_VOLUMES,
};

/// One water volume resolved against the level's floors: a footprint, a
/// horizontal surface, a bottom and the author's material/opacity/swimming
/// contract.
///
/// The bottom is resolved once, at level load: an authored `bottom_y` is kept,
/// and an omitted one becomes the lowest walkable floor under the footprint
/// (so a basin's water is as deep as the basin) with a `surface_y - 2.0`
/// fallback for a volume that floats over the void. Physics always stands on
/// the level's own walkable floor; the resolved bottom exists so authors and
/// renders can reason about the body as a whole.
#[derive(Debug, Clone, PartialEq)]
pub struct WaterVolume {
    /// Footprint shape: the rectangle `x0..x1` × `z0..z1`, or the disc of
    /// [`WaterVolume::radius`] inscribed in that bounding box.
    pub shape: WaterShape,
    pub x0: f32,
    pub x1: f32,
    pub z0: f32,
    pub z1: f32,
    /// Circle radius in metres; `0.0` for a rectangle.
    pub radius: f32,
    /// World Y of the free surface.
    pub surface_y: f32,
    /// World Y of the resolved bottom, always below `surface_y`.
    pub bottom_y: f32,
    /// Authored surface material id, or `None` for [`DEFAULT_WATER_MATERIAL`].
    pub material: Option<String>,
    /// Effective opacity of the surface, `0.0..=1.0`.
    pub opacity: f32,
    /// Whether the controller swims in this volume.
    pub swimming: bool,
    /// Whether the volume participates in the water sampling at all.
    ///
    /// A `disable` action clears this: the surface still draws (it is baked
    /// geometry) but the controller walks or falls through the volume.
    pub enabled: bool,
    /// Source controls restored beside compiled collision geometry.
    pub motion: WaterMotionDef,
    pub sound_profile: Option<WaterSoundProfile>,
}

impl WaterShape {
    /// Tests a resolved footprint shared by collision and light transport.
    pub(crate) fn contains_footprint(
        self,
        [x0, x1, z0, z1]: [f32; 4],
        radius: f32,
        [x, z]: [f32; 2],
    ) -> bool {
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        match self {
            Self::Rect => x >= x0 && x <= x1 && z >= z0 && z <= z1,
            Self::Circle => {
                let dx = x - f32::midpoint(x0, x1);
                let dz = z - f32::midpoint(z0, z1);
                dx.mul_add(dx, dz * dz) < radius * radius
            }
        }
    }
}

impl WaterVolume {
    /// Footprint centre `(x, z)`: the bounding box midpoint for a rectangle
    /// and the disc's centre for a circle.
    #[must_use]
    pub const fn center(&self) -> (f32, f32) {
        (
            f32::midpoint(self.x0, self.x1),
            f32::midpoint(self.z0, self.z1),
        )
    }

    /// True when `(x, z)` lies inside the footprint: the rectangle, or the
    /// disc.
    ///
    /// A circle's rim is the wall line and is **dry** (strictly inside the
    /// radius), so its bounding box's axis extremes are not water.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        self.shape
            .contains_footprint([self.x0, self.x1, self.z0, self.z1], self.radius, [x, z])
    }

    /// True when the whole disc of `radius` around `(x, z)` lies inside this
    /// volume's own footprint.
    ///
    /// A rectangle keeps the historical box containment; a circle requires the
    /// disc to fit inside the circle, so a floating prop can never poke past
    /// the rim of a round pool.
    #[must_use]
    pub fn contains_disc(&self, x: f32, z: f32, radius: f32) -> bool {
        if !x.is_finite() || !z.is_finite() || !radius.is_finite() || radius < 0.0 {
            return false;
        }
        match self.shape {
            WaterShape::Rect => {
                x - radius >= self.x0
                    && x + radius <= self.x1
                    && z - radius >= self.z0
                    && z + radius <= self.z1
            }
            WaterShape::Circle => {
                let (cx, cz) = self.center();
                let dx = x - cx;
                let dz = z - cz;
                let clearance = self.radius - radius;
                clearance >= 0.0 && dx.mul_add(dx, dz * dz) <= clearance * clearance
            }
        }
    }

    /// Resolved depth below the surface, in metres; always positive.
    #[must_use]
    pub fn depth(&self) -> f32 {
        (self.surface_y - self.bottom_y).max(0.0)
    }

    /// Surface material id: the authored one, or [`DEFAULT_WATER_MATERIAL`].
    #[must_use]
    pub fn material_id(&self) -> &str {
        self.material.as_deref().unwrap_or(DEFAULT_WATER_MATERIAL)
    }
}

/// What one point inside a water volume reports to the controller.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterSample {
    /// Sound of the same enabled volume that supplied this contact.
    pub sound_profile: Option<WaterSoundProfile>,
    /// World Y of the free surface.
    pub surface_y: f32,
    /// World Y of the volume's resolved bottom.
    pub bottom_y: f32,
    /// Surface-to-bottom depth, in metres.
    pub depth: f32,
    /// Horizontal fluid velocity in world XZ metres per second.
    pub flow: [f32; 2],
    /// Whether the volume allows swimming.
    pub swimming: bool,
}

/// The level's water volumes, resolved once at load time.
///
/// Lookups are linear over the level's authored volumes (bounded by
/// [`MAX_LEVEL_WATER_VOLUMES`](crate::engine::level::MAX_LEVEL_WATER_VOLUMES)) and allocation-free, exactly like the walkable
/// floor's room scan; a level with no `water` array is empty and every query
/// returns `None`, which is the historical dry level.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WaterVolumes {
    volumes: Vec<WaterVolume>,
}

/// Points sampled per rectangle when resolving an omitted `bottom_y`: the
/// centre and the four footprint corners.
const WATER_BOTTOM_SAMPLES: [(f32, f32); 5] =
    [(0.5, 0.5), (0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)];

/// Points sampled per circle when resolving an omitted `bottom_y`: the centre
/// and four points at half the radius, on the diagonals. They lie strictly
/// inside the disc, so the resolution samples the circle's own footprint
/// rather than the bounding box corners a square would wrongly include.
const WATER_CIRCLE_SAMPLES: [(f32, f32); 5] = [
    (0.0, 0.0),
    (-0.353_553_4, -0.353_553_4),
    (0.353_553_4, -0.353_553_4),
    (0.353_553_4, 0.353_553_4),
    (-0.353_553_4, 0.353_553_4),
];

impl WaterVolumes {
    /// Retained volume and material-id storage for the prepared-world cache.
    #[must_use]
    pub(crate) fn retained_heap_bytes(&self) -> usize {
        self.volumes.iter().fold(
            self.volumes
                .capacity()
                .saturating_mul(std::mem::size_of::<WaterVolume>()),
            |bytes, volume| {
                bytes.saturating_add(volume.material.as_ref().map_or(0, String::capacity))
            },
        )
    }

    /// An empty set: every query misses.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            volumes: Vec::new(),
        }
    }

    /// Resolves every volume against the level's walkable floors.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let surfaces = LevelSurfaces::new(level);
        let mut volumes = Vec::with_capacity(level.water.len());
        for def in &level.water {
            let (x0, x1, z0, z1) = def.bounds();
            if !x0.is_finite() || !x1.is_finite() || !z0.is_finite() || !z1.is_finite() {
                continue;
            }
            // A degenerate footprint is malformed input the loader rejects;
            // resolution skips it so it can never draw or answer a query.
            if x1 <= x0 || z1 <= z0 {
                continue;
            }
            let radius = match def.shape {
                WaterShape::Circle => match def.radius {
                    Some(radius) if radius.is_finite() && radius > 0.0 => radius,
                    _ => continue,
                },
                WaterShape::Rect => 0.0,
            };
            let surface_y = def.surface_y;
            if !surface_y.is_finite() {
                continue;
            }
            let bottom = def
                .bottom_y
                .filter(|value| value.is_finite())
                .unwrap_or_else(|| {
                    let mut lowest = f32::INFINITY;
                    match def.shape {
                        WaterShape::Rect => {
                            for (u, v) in WATER_BOTTOM_SAMPLES {
                                let x = (x1 - x0).mul_add(u, x0);
                                let z = (z1 - z0).mul_add(v, z0);
                                if let Some(floor) = surfaces.floor_y_at(x, z) {
                                    lowest = lowest.min(floor);
                                }
                            }
                        }
                        WaterShape::Circle => {
                            let (cx, cz) = (f32::midpoint(x0, x1), f32::midpoint(z0, z1));
                            for (du, dv) in WATER_CIRCLE_SAMPLES {
                                let x = radius.mul_add(du, cx);
                                let z = radius.mul_add(dv, cz);
                                if let Some(floor) = surfaces.floor_y_at(x, z) {
                                    lowest = lowest.min(floor);
                                }
                            }
                        }
                    }
                    if lowest.is_finite() {
                        lowest
                    } else {
                        surface_y - 2.0
                    }
                });
            // A bottom at or above the surface has no body to swim in; keep it
            // strictly below so depth() is always positive.
            let bottom_y = if bottom < surface_y {
                bottom
            } else {
                surface_y - 0.05
            };
            volumes.push(WaterVolume {
                shape: def.shape,
                x0,
                x1,
                z0,
                z1,
                radius,
                surface_y,
                bottom_y,
                material: def.material.clone(),
                opacity: if def.attenuation_per_metre > 0.0 {
                    (1.0 - def.opacity()).mul_add(
                        -(-def.attenuation_per_metre * (surface_y - bottom_y)).exp(),
                        1.0,
                    )
                } else {
                    def.opacity()
                },
                swimming: def.swimming,
                enabled: true,
                motion: def.motion,
                sound_profile: def.sound_profile,
            });
        }
        Self { volumes }
    }

    /// Restore source-only controls without changing the collision record layout.
    #[must_use]
    pub fn with_source_controls(mut self, level: &LevelDef) -> Self {
        for (volume, source) in self.volumes.iter_mut().zip(&level.water) {
            volume.motion = source.motion;
            volume.sound_profile = source.sound_profile;
        }
        self
    }

    /// Enables or disables the volume at `index`.
    ///
    /// Returns whether the state changed; an out-of-range index returns false.
    /// A disabled volume is skipped by every query, so the controller treats
    /// its footprint as dry.
    pub fn set_enabled(&mut self, index: usize, enabled: bool) -> bool {
        let Some(volume) = self.volumes.get_mut(index) else {
            return false;
        };
        if volume.enabled == enabled {
            return false;
        }
        volume.enabled = enabled;
        true
    }

    /// True when the level defines no volumes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.volumes.is_empty()
    }

    /// Number of resolved volumes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.volumes.len()
    }

    /// Every resolved volume, in authored order.
    #[must_use]
    pub fn volumes(&self) -> &[WaterVolume] {
        &self.volumes
    }

    /// The water at `(x, z, y)`, or `None` when the point is outside every
    /// footprint or above its surface.
    ///
    /// Overlapping volumes resolve like overlapping floor regions: the last one
    /// authored wins.
    #[must_use]
    pub fn sample(&self, x: f32, z: f32, y: f32) -> Option<WaterSample> {
        if !y.is_finite() {
            return None;
        }
        for volume in self.volumes.iter().rev() {
            if !volume.enabled || !volume.contains(x, z) || y > volume.surface_y {
                continue;
            }
            return Some(WaterSample {
                sound_profile: volume.sound_profile,
                surface_y: volume.surface_y,
                bottom_y: volume.bottom_y,
                depth: volume.depth(),
                flow: volume.motion.flow(),
                swimming: volume.swimming,
            });
        }
        None
    }

    /// World Y of the topmost surface covering `(x, z)`, ignoring height.
    #[must_use]
    pub fn surface_y_at(&self, x: f32, z: f32) -> Option<f32> {
        self.volumes
            .iter()
            .filter(|volume| volume.enabled && volume.contains(x, z))
            .map(|volume| volume.surface_y)
            .reduce(f32::max)
    }

    /// True when some volume contains the whole horizontal disc of `radius`
    /// around `(x, z)`.
    ///
    /// This is the containment guarantee behind a floating prop: the authored
    /// footprint (plus its heel excursion) must fit inside one basin, so the
    /// hull can never poke through a rim, whatever the phase. A circle
    /// requires the disc to fit inside the circle, not merely inside its
    /// bounding box.
    #[must_use]
    pub fn contains_disc(&self, x: f32, z: f32, radius: f32) -> bool {
        if !x.is_finite() || !z.is_finite() || !radius.is_finite() || radius < 0.0 {
            return false;
        }
        self.volumes
            .iter()
            .filter(|volume| volume.enabled)
            .any(|volume| volume.contains_disc(x, z, radius))
    }

    /// Encodes this volume set into a compiled collision record: the volume
    /// count, then each volume's footprint, surface, bottom and contract.
    ///
    /// # Errors
    ///
    /// Returns a named error when the set holds more volumes than the format
    /// admits or a material id is longer than the record bound.
    pub(crate) fn write_compiled(&self, writer: &mut Writer) -> Result<(), String> {
        write_collision_count(
            writer,
            self.volumes.len(),
            MAX_COLLISION_WATER_VOLUMES,
            "water volume count",
        )?;
        for volume in &self.volumes {
            write_water_volume(writer, volume)?;
        }
        Ok(())
    }

    /// Decodes a volume set from a compiled collision record.
    ///
    /// # Errors
    ///
    /// Returns a named error when the record is truncated, declares an
    /// out-of-range count, or holds a malformed volume.
    pub(crate) fn read_compiled(reader: &mut Reader<'_>) -> Result<Self, String> {
        let volume_count = reader.count(MAX_COLLISION_WATER_VOLUMES, "water volume count")?;
        let mut volumes = Vec::with_capacity(volume_count.min(256));
        for _ in 0..volume_count {
            volumes.push(read_water_volume(reader)?);
        }
        Ok(Self { volumes })
    }
}

/// Shape code of a rectangular compiled water volume.
const WATER_SHAPE_RECT: u8 = 0;
/// Shape code of a circular compiled water volume.
const WATER_SHAPE_CIRCLE: u8 = 1;

/// Encodes one water volume: footprint, shape, surface, bottom, contract and
/// material.
///
/// The current record includes the shape byte and circle radius after
/// `opacity`; superseded records would misread the shape byte as `swimming`,
/// so it is refused by name.
fn write_water_volume(writer: &mut Writer, volume: &WaterVolume) -> Result<(), String> {
    writer.f32(volume.x0);
    writer.f32(volume.x1);
    writer.f32(volume.z0);
    writer.f32(volume.z1);
    writer.f32(volume.surface_y);
    writer.f32(volume.bottom_y);
    writer.f32(volume.opacity);
    match volume.shape {
        WaterShape::Rect => {
            writer.u8(WATER_SHAPE_RECT);
            writer.f32(0.0);
        }
        WaterShape::Circle => {
            writer.u8(WATER_SHAPE_CIRCLE);
            writer.f32(volume.radius);
        }
    }
    writer.bool(volume.swimming);
    match volume.material.as_deref() {
        None => writer.u8(0),
        Some(material) => {
            if u64::try_from(material.len()).unwrap_or(u64::MAX)
                > MAX_COLLISION_WATER_MATERIAL_BYTES
            {
                return Err(format!(
                    "water volume material id is {} bytes \
                     (limit {MAX_COLLISION_WATER_MATERIAL_BYTES})",
                    material.len()
                ));
            }
            writer.u8(1);
            writer.str(material)?;
        }
    }
    Ok(())
}

/// Decodes one water volume, rejecting a malformed shape/radius combination.
fn read_water_volume(reader: &mut Reader<'_>) -> Result<WaterVolume, String> {
    let x0 = reader.f32()?;
    let x1 = reader.f32()?;
    let z0 = reader.f32()?;
    let z1 = reader.f32()?;
    let surface_y = reader.f32()?;
    let bottom_y = reader.f32()?;
    let opacity = reader.f32()?;
    if !collision_values_finite(&[x0, x1, z0, z1, surface_y, bottom_y, opacity]) {
        return Err("water volume has a non-finite value".to_string());
    }
    if x1 <= x0 || z1 <= z0 {
        return Err("water volume bounds are inverted or empty".to_string());
    }
    let shape = match reader.u8()? {
        WATER_SHAPE_RECT => WaterShape::Rect,
        WATER_SHAPE_CIRCLE => WaterShape::Circle,
        other => return Err(format!("unknown water volume shape code {other}")),
    };
    let radius = reader.f32()?;
    if !radius.is_finite() {
        return Err("water volume has a non-finite radius".to_string());
    }
    match shape {
        WaterShape::Rect => {
            if radius != 0.0 {
                return Err("rectangular water volume carries a radius".to_string());
            }
        }
        WaterShape::Circle => {
            if radius <= 0.0 {
                return Err("circular water volume radius must be positive".to_string());
            }
            // The bounding box and the radius describe one disc; a record
            // whose box does not match a radius would make the drawn surface
            // and the membership test disagree.
            let diameter = 2.0 * radius;
            if (x1 - x0 - diameter).abs() > 1.0e-3 || (z1 - z0 - diameter).abs() > 1.0e-3 {
                return Err("circular water volume bounds do not match its radius".to_string());
            }
        }
    }
    let swimming = reader.bool()?;
    let material = match reader.u8()? {
        0 => None,
        1 => Some(reader.str(MAX_COLLISION_WATER_MATERIAL_BYTES)?),
        other => return Err(format!("invalid water material marker {other}")),
    };
    Ok(WaterVolume {
        shape,
        x0,
        x1,
        z0,
        z1,
        radius,
        surface_y,
        bottom_y,
        material,
        opacity,
        swimming,
        enabled: true,
        motion: WaterMotionDef::default(),
        sound_profile: None,
    })
}
