//! Optional directed-wall collision companion. PCL1 always contains exactly
//! the axis-aligned prefix. Each following slice stores a start, unit tangent,
//! length, half thickness and the two vertical limits (eight little-endian f32s).
//! No broad-phase bounds are trusted from the archive.

use super::{
    CompiledCollision, MAX_COLLISION_BOXES, MAX_COLLISION_BYTES, Reader, WallAabb, Writer,
};
use crate::engine::collision::UprightRect;
use crate::engine::level::{LevelDef, LevelSurfaces};
use crate::engine::resources::checkpoint;

pub const SEGMENT_RECORD_VERSION: u16 = 1;
const MAGIC: [u8; 4] = *b"PCS1";
const HEADER: usize = 10;
const STRIDE: usize = 8 * size_of::<f32>();

fn fields(wall: &WallAabb) -> Result<[f32; 8], String> {
    let UprightRect {
        start,
        tangent,
        length,
        half_thickness,
    } = wall.oriented.ok_or("Expected the oriented wall suffix")?;
    let values = [
        start.x,
        start.y,
        tangent.x,
        tangent.y,
        length,
        half_thickness,
        wall.min_y,
        wall.max_y,
    ];
    if !values.iter().all(|value| value.is_finite())
        || (tangent.length_squared() - 1.0).abs() > 1.0e-5
        || length <= 0.0
        || half_thickness <= 0.0
        || wall.max_y <= wall.min_y
        || wall.step_up != 0.0
    {
        return Err("Invalid directed wall collision slice".into());
    }
    Ok(values)
}

fn check_size(axis_bytes: usize, companion_bytes: usize) -> Result<(), String> {
    if u64::try_from(axis_bytes.saturating_add(companion_bytes)).unwrap_or(u64::MAX)
        > MAX_COLLISION_BYTES
    {
        return Err("Combined wall collision records exceed the byte limit".into());
    }
    Ok(())
}

/// Encode the exact static world shared with navigation and Test Map.
///
/// # Errors
///
/// Rejects invalid or interleaved solids, cancellation and exceeded limits.
pub fn write_records(collision: &CompiledCollision) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let Some(first) = collision
        .walls
        .iter()
        .position(|wall| wall.oriented.is_some())
    else {
        return super::write_collision(collision).map(|bytes| (bytes, None));
    };
    let (axis, segments) = collision.walls.split_at(first);
    let bytes = super::write_axis_record(collision, axis)?;
    let length = segments.len().saturating_mul(STRIDE).saturating_add(HEADER);
    check_size(bytes.len(), length)?;
    let mut record = Writer::with_capacity(length);
    record.bytes(&MAGIC);
    record.u16(SEGMENT_RECORD_VERSION);
    record.u32(u32::try_from(segments.len()).map_err(|error| error.to_string())?);
    for (slot, wall) in segments.iter().enumerate() {
        if slot.is_multiple_of(4096) {
            checkpoint()?;
        }
        for value in fields(wall)? {
            record.f32(value);
        }
    }
    Ok((bytes, Some(record.into_bytes())))
}

/// Admit only the canonical ordered solids of the same prepared semantics.
/// The manifest also caps both payload lengths together before reading either.
///
/// # Errors
///
/// Rejects malformed data, any disagreement with the level and cancellation.
pub fn read_segments(
    bytes: &[u8],
    level: &LevelDef,
    collision: &mut CompiledCollision,
) -> Result<(), String> {
    check_size(0, bytes.len())?;
    if level.wall_segments.is_empty() || collision.walls.iter().any(|wall| wall.oriented.is_some())
    {
        return Err("Unexpected or duplicate directed wall collision record".into());
    }
    let mut reader = Reader::new(bytes);
    if reader.bytes(4)? != MAGIC || reader.u16()? != SEGMENT_RECORD_VERSION {
        return Err("Unsupported directed wall collision header".into());
    }
    let remaining = MAX_COLLISION_BOXES.saturating_sub(collision.walls.len());
    let count = reader.count(
        u64::try_from(remaining).unwrap_or(u64::MAX),
        "directed wall slices",
    )?;
    if count == 0 || count.checked_mul(STRIDE) != Some(reader.remaining()) {
        return Err("Directed wall collision count or payload length is invalid".into());
    }
    let surfaces = LevelSurfaces::new(level);
    let mut admitted = Vec::with_capacity(count.min(1024));
    for (index, segment) in level.wall_segments.iter().enumerate() {
        checkpoint()?;
        let frame = segment
            .frame()
            .ok_or("Invalid directed wall collision frame")?;
        let slices = surfaces.segment_slices(segment);
        if slices.is_empty() || admitted.len().saturating_add(slices.len()) > count {
            return Err(format!(
                "Missing collision slices for directed wall {index}"
            ));
        }
        for slice in slices {
            if admitted.len().is_multiple_of(4096) {
                checkpoint()?;
            }
            let wall = WallAabb::segment(frame, &slice);
            for expected in fields(&wall)? {
                let value = reader.f32()?;
                if !value.is_finite() || value.to_bits() != expected.to_bits() {
                    return Err(format!(
                        "Collision disagrees with directed wall {index} at slice {}",
                        admitted.len()
                    ));
                }
            }
            admitted.push(wall);
        }
    }
    if !reader.is_empty() || admitted.len() != count {
        return Err("Unexpected extra directed wall collision data".into());
    }
    collision.walls.extend(admitted);
    Ok(())
}
