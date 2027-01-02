//! Installed ladders, climbing queries and the ladder collision codec.

use super::{collision_values_finite, write_collision_count};
use crate::engine::level::LevelDef;
use crate::engine::package::binary::{Reader, Writer};
use crate::engine::package::collision::MAX_COLLISION_LADDERS;

/// One ladder resolved against the level, ready for the controller.
///
/// The facing vector is the direction the climber moves while climbing, in the
/// same convention as player movement: `(sin(yaw), -cos(yaw))` in `(x, z)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ladder {
    pub x0: f32,
    pub x1: f32,
    pub z0: f32,
    pub z1: f32,
    pub bottom_y: f32,
    pub top_y: f32,
    pub facing_x: f32,
    pub facing_z: f32,
}

impl Ladder {
    /// The footprint's centre `(x, z)`.
    #[must_use]
    pub const fn center(&self) -> (f32, f32) {
        (
            f32::midpoint(self.x0, self.x1),
            f32::midpoint(self.z0, self.z1),
        )
    }

    /// True when the player's disc at `(x, z)` touches the footprint.
    #[must_use]
    pub fn overlaps_disc(&self, x: f32, z: f32, radius: f32) -> bool {
        let closest_x = x.clamp(self.x0, self.x1);
        let closest_z = z.clamp(self.z0, self.z1);
        let dx = x - closest_x;
        let dz = z - closest_z;
        dx.mul_add(dx, dz * dz) < radius * radius
    }

    /// True when the player is on the approach side of the ladder: the side the
    /// climber comes from, opposite the climb direction.
    ///
    /// Incidental contact from the exit side never attaches: a player standing
    /// on the deck beyond the ladder is past its centre along `facing`.
    #[must_use]
    pub fn approach_side(&self, x: f32, z: f32) -> bool {
        let (cx, cz) = self.center();
        (x - cx).mul_add(self.facing_x, (z - cz) * self.facing_z) <= 0.0
    }

    /// True when the body spanning `[eye - body_height, eye]` overlaps the
    /// ladder's authored vertical reach.
    #[must_use]
    pub fn overlaps_body_y(&self, eye: f32, body_height: f32) -> bool {
        eye > self.bottom_y && eye - body_height < self.top_y
    }

    /// The component of a movement direction along the climb direction.
    ///
    /// The direction need not be normalised; the caller normalises once. A
    /// positive value means "climb up", negative "climb down".
    #[must_use]
    pub fn climb_intent(&self, dir_x: f32, dir_z: f32) -> f32 {
        dir_x.mul_add(self.facing_x, dir_z * self.facing_z)
    }
}

/// The level's ladders, resolved once at load time.
///
/// Lookups are linear over the authored list, like the water volumes; a level
/// with no `ladders` array is empty and every query misses.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Ladders {
    ladders: Vec<Ladder>,
}

impl Ladders {
    /// Retained ladder storage for the prepared-world cache.
    #[must_use]
    pub(crate) const fn retained_heap_bytes(&self) -> usize {
        self.ladders
            .capacity()
            .saturating_mul(std::mem::size_of::<Ladder>())
    }

    /// An empty set: every query misses.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ladders: Vec::new(),
        }
    }

    /// Resolves every authored ladder.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let mut ladders = Vec::with_capacity(level.ladders.len());
        for def in &level.ladders {
            let (x0, x1, z0, z1) = def.bounds();
            if !x0.is_finite()
                || !x1.is_finite()
                || !z0.is_finite()
                || !z1.is_finite()
                || !def.bottom_y.is_finite()
                || !def.top_y.is_finite()
                || def.top_y <= def.bottom_y
            {
                continue;
            }
            let yaw = if def.facing_degrees.is_finite() {
                def.facing_degrees.to_radians()
            } else {
                0.0
            };
            ladders.push(Ladder {
                x0,
                x1,
                z0,
                z1,
                bottom_y: def.bottom_y,
                top_y: def.top_y,
                facing_x: yaw.sin(),
                facing_z: -yaw.cos(),
            });
        }
        Self { ladders }
    }

    /// True when the level defines no ladders.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.ladders.is_empty()
    }

    /// Number of resolved ladders.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.ladders.len()
    }

    /// The ladder at `index`, if it exists.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Ladder> {
        self.ladders.get(index)
    }

    /// The first ladder whose footprint the disc at `(x, z)` touches.
    #[must_use]
    pub fn overlapping(&self, x: f32, z: f32, radius: f32) -> Option<usize> {
        self.ladders
            .iter()
            .position(|ladder| ladder.overlaps_disc(x, z, radius))
    }

    /// Encodes this ladder set into a compiled collision record: the count,
    /// then each ladder's footprint, reach and facing.
    ///
    /// # Errors
    ///
    /// Returns a named error when the set holds more ladders than the format
    /// admits.
    pub(crate) fn write_compiled(&self, writer: &mut Writer) -> Result<(), String> {
        write_collision_count(
            writer,
            self.ladders.len(),
            MAX_COLLISION_LADDERS,
            "ladder count",
        )?;
        for ladder in &self.ladders {
            write_ladder(writer, ladder);
        }
        Ok(())
    }

    /// Decodes a ladder set from a compiled collision record.
    ///
    /// # Errors
    ///
    /// Returns a named error when the record is truncated, declares an
    /// out-of-range count, or holds a malformed ladder.
    pub(crate) fn read_compiled(reader: &mut Reader<'_>) -> Result<Self, String> {
        let count = reader.count(MAX_COLLISION_LADDERS, "ladder count")?;
        let mut ladders = Vec::with_capacity(count.min(256));
        for _ in 0..count {
            ladders.push(read_ladder(reader)?);
        }
        Ok(Self { ladders })
    }
}

/// Encodes one ladder volume.
fn write_ladder(writer: &mut Writer, ladder: &Ladder) {
    writer.f32(ladder.x0);
    writer.f32(ladder.x1);
    writer.f32(ladder.z0);
    writer.f32(ladder.z1);
    writer.f32(ladder.bottom_y);
    writer.f32(ladder.top_y);
    writer.f32(ladder.facing_x);
    writer.f32(ladder.facing_z);
}

/// Decodes one ladder volume.
fn read_ladder(reader: &mut Reader<'_>) -> Result<Ladder, String> {
    let x0 = reader.f32()?;
    let x1 = reader.f32()?;
    let z0 = reader.f32()?;
    let z1 = reader.f32()?;
    let bottom_y = reader.f32()?;
    let top_y = reader.f32()?;
    let facing_x = reader.f32()?;
    let facing_z = reader.f32()?;
    if !collision_values_finite(&[x0, x1, z0, z1, bottom_y, top_y, facing_x, facing_z]) {
        return Err("ladder has a non-finite value".to_string());
    }
    if x0 > x1 || z0 > z1 {
        return Err("ladder bounds are inverted".to_string());
    }
    Ok(Ladder {
        x0,
        x1,
        z0,
        z1,
        bottom_y,
        top_y,
        facing_x,
        facing_z,
    })
}
