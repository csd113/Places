//! The Basic suspended deck tool joins two existing flat rooms over one clear room.
use super::{Field, Value, number, text};
use crate::engine::level::{ArchitectureBox, LevelDef, RoomDef, VoidWallDef, WalkableFloor};

const SEAM_EPS: f32 = crate::engine::collision::CONTACT_EPS;
const LANDING_PROBE_M: f32 = 0.05;
const CLEAR_HEIGHT_M: f32 = 2.0;

pub(super) fn fields() -> Vec<Field> {
    vec![
        number("/min/0", "West X / world m", ""),
        number("/max/0", "East X / world m", ""),
        number("/min/2", "North Z / world m", ""),
        number("/max/2", "South Z / world m", ""),
        number("/max/1", "Top Y / match both landings", ""),
        number("/min/1", "Underside Y / world m", ""),
        text("/deck_material", "Top material / blank = floor", ""),
        text("/material", "Fascia material / blank = wall", ""),
        text("/id", "Deck ID / optional", ""),
    ]
}

pub(super) fn first(level: &LevelDef) -> usize {
    level
        .void_walls
        .iter()
        .position(is_deck)
        .unwrap_or(level.void_walls.len())
}

pub(super) fn step(level: &LevelDef, index: usize, next: bool) -> usize {
    if next {
        level
            .void_walls
            .iter()
            .enumerate()
            .skip(index.saturating_add(1))
            .find_map(|(i, wall)| is_deck(wall).then_some(i))
            .unwrap_or(level.void_walls.len())
    } else {
        level
            .void_walls
            .iter()
            .enumerate()
            .take(index)
            .rfind(|(_, wall)| is_deck(wall))
            .map_or(index, |(i, _)| i)
    }
}

const fn is_deck(wall: &VoidWallDef) -> bool {
    wall.deck_material.is_some()
}

pub(super) fn normalize(record: &mut Value, level: &LevelDef) -> Result<(), String> {
    let fields = record.as_object_mut().ok_or("Invalid deck record")?;
    let _top = fields
        .entry("deck_material")
        .or_insert_with(|| Value::String(level.defaults.floor.clone()));
    let _fascia = fields
        .entry("material")
        .or_insert_with(|| Value::String(level.defaults.wall.clone()));
    drop(fields.insert("faces".into(), Value::String("outward".into())));
    drop(fields.insert("solid".into(), Value::Bool(true)));
    drop(fields.insert("occludes".into(), Value::Bool(true)));
    Ok(())
}

pub(in crate::editor) fn check(level: &LevelDef, index: usize) -> Result<(), String> {
    let deck = level
        .void_walls
        .get(index)
        .and_then(VoidWallDef::deck_box)
        .ok_or("Enter six ordered deck bounds")?;
    let [x0, bottom, z0] = deck.min;
    let [x1, top, z1] = deck.max;
    if (x1 - x0).min(z1 - z0) < 1.2 {
        return Err("Deck needs at least 1.20 m of width and length".into());
    }
    // Scope the first editor tool to one ordinary tall space. Do not mistake
    // an existing region or another storey's floor for the air to be spanned.
    let air = level.rooms.iter().any(|room| {
        let (rx0, rx1, rz0, rz1) = room.bounds();
        room.ceiling.is_flat()
            && room.floor_y + CLEAR_HEIGHT_M <= bottom
            && top + CLEAR_HEIGHT_M <= room.floor_y + room.height
            && rx0 <= x0
            && x1 <= rx1
            && rz0 <= z0
            && z1 <= rz1
    });
    if !air
        || level.rooms.iter().any(|room| {
            overlaps_footprint(room, &deck)
                && room.floor_y > bottom - CLEAR_HEIGHT_M
                && room.floor_y < top + CLEAR_HEIGHT_M
        })
    {
        return Err(
            "Deck must cross one tall clear room, with at least 2 m above and below".into(),
        );
    }
    if level.void_walls.iter().enumerate().any(|(i, wall)| {
        i != index
            && wall.solid
            && wall
                .resolved_box()
                .is_some_and(|volume| intersects(volume, deck))
    }) {
        return Err("Deck overlaps an existing solid box".into());
    }
    let margins = (
        x0 - LANDING_PROBE_M,
        x1 + LANDING_PROBE_M,
        z0 - LANDING_PROBE_M,
        z1 + LANDING_PROBE_M,
    );
    if level
        .floor_regions
        .iter()
        .map(crate::engine::level::FloorRegionDef::bounds)
        .chain(
            level
                .ramps
                .iter()
                .map(crate::engine::level::RampDef::bounds),
        )
        .chain(
            level
                .stairs
                .iter()
                .map(crate::engine::level::StairDef::bounds),
        )
        .any(|(lo_x, hi_x, lo_z, hi_z)| {
            lo_x < margins.1 && hi_x > margins.0 && lo_z < margins.3 && hi_z > margins.2
        })
    {
        return Err("Use flat unmodified room floors at and below the deck junctions".into());
    }
    let floors = WalkableFloor::from_level(level);
    let has_ends = [(true, x0, x1), (false, z0, z1)]
        .into_iter()
        .any(|(along_x, lo, hi)| {
            [(lo, false), (hi, true)]
                .into_iter()
                .all(|(end, positive)| {
                    level.rooms.iter().enumerate().any(|(room_id, room)| {
                        flush_landing(&floors, room, room_id, deck, along_x, end, positive)
                    })
                })
        });
    if has_ends {
        Ok(())
    } else {
        Err("Both ends must meet existing room floors flush, across the full deck width".into())
    }
}

fn overlaps_footprint(room: &RoomDef, deck: &ArchitectureBox) -> bool {
    let (x0, x1, z0, z1) = room.bounds();
    x0 < deck.max[0] - SEAM_EPS
        && x1 > deck.min[0] + SEAM_EPS
        && z0 < deck.max[2] - SEAM_EPS
        && z1 > deck.min[2] + SEAM_EPS
}

fn intersects(a: ArchitectureBox, b: ArchitectureBox) -> bool {
    a.min
        .into_iter()
        .zip(a.max)
        .zip(b.min.into_iter().zip(b.max))
        .all(|((lo_a, hi_a), (lo_b, hi_b))| lo_a < hi_b - SEAM_EPS && hi_a > lo_b + SEAM_EPS)
}

fn flush_landing(
    floor: &WalkableFloor,
    room: &RoomDef,
    room_id: usize,
    deck: ArchitectureBox,
    along_x: bool,
    end: f32,
    positive: bool,
) -> bool {
    let (x0, x1, z0, z1) = room.bounds();
    let [along_lo, along_hi, across_lo, across_hi, deck_lo, deck_hi] = if along_x {
        [x0, x1, z0, z1, deck.min[2], deck.max[2]]
    } else {
        [z0, z1, x0, x1, deck.min[0], deck.max[0]]
    };
    let probe = if positive {
        end + LANDING_PROBE_M
    } else {
        end - LANDING_PROBE_M
    };
    let edge = if positive { along_lo } else { along_hi };
    let top = deck.max[1];
    (top - room.floor_y).abs() <= SEAM_EPS
        && (end - edge).abs() <= SEAM_EPS
        && room.height >= CLEAR_HEIGHT_M
        && (along_lo..=along_hi).contains(&probe)
        && across_lo <= deck_lo
        && deck_hi <= across_hi
        && [deck_lo, f32::midpoint(deck_lo, deck_hi), deck_hi]
            .into_iter()
            .all(|cross| {
                let (x, z) = if along_x {
                    (probe, cross)
                } else {
                    (cross, probe)
                };
                floor
                    .height_in_room(room_id, x, z)
                    .is_some_and(|y| (y - top).abs() <= SEAM_EPS)
            })
}
