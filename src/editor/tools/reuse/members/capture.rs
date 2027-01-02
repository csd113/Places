//! Check the actual spatial extent of features that cannot yet be stamped.
//! A first corner can lie outside the room or on a different storey.
use super::{EPS, LevelDef, LevelSurfaces, RoomDef, inside};
use crate::engine::level::{ArchitectureBox, construction::rail_collision};

type Bounds = (f32, f32, f32, f32);

fn crosses(room: &RoomDef, (x0, x1, z0, z1): Bounds) -> bool {
    let (west, east, north, south) = room.bounds();
    x1 > west + EPS && x0 < east - EPS && z1 > north + EPS && z0 < south - EPS
}

fn overlaps(room: &RoomDef, bounds: Bounds, low: f32, high: f32) -> bool {
    let top = room.ridge_y().unwrap_or_else(|| room.eave_y());
    low < top - EPS && high >= room.floor_y - EPS && crosses(room, bounds)
}

fn block(room: &RoomDef, [x0, y0, z0]: [f32; 3], [x1, y1, z1]: [f32; 3]) -> bool {
    overlaps(room, (x0, x1, z0, z1), y0, y1)
}

fn strip(room: &RoomDef, (x0, z0): (f32, f32), (x1, z1): (f32, f32), y: f32) -> bool {
    if y < room.floor_y - EPS || y >= room.ridge_y().unwrap_or_else(|| room.eave_y()) - EPS {
        return false;
    }
    // Clip the entire run, including strips on a room edge.
    let (west, east, north, south) = room.bounds();
    let (mut start, mut end) = (0.0_f32, 1.0_f32);
    for (a, delta, low, high) in [(x0, x1 - x0, west, east), (z0, z1 - z0, north, south)] {
        if delta.abs() <= EPS {
            if a < low - EPS || a > high + EPS {
                return false;
            }
            continue;
        }
        let near = (low - a) / delta;
        let far = (high - a) / delta;
        start = start.max(near.min(far));
        end = end.min(near.max(far));
    }
    end > start
}

pub(in crate::editor::tools::reuse) fn unsupported(
    level: &LevelDef,
    room: &RoomDef,
) -> Option<&'static str> {
    let surfaces = LevelSurfaces::new(level);
    if level.ramps.iter().any(|r| crosses(room, r.bounds())) {
        return Some("the ramp");
    }
    if level.stairs.iter().any(|s| crosses(room, s.bounds())) {
        return Some("the stairs");
    }
    if level
        .floor_regions
        .iter()
        .any(|r| crosses(room, r.bounds()))
    {
        return Some("the floor region");
    }
    if level
        .floor_patches
        .iter()
        .any(|p| crosses(room, p.bounds()))
    {
        return Some("the floor patch");
    }
    if level
        .ladders
        .iter()
        .any(|l| overlaps(room, l.bounds(), l.bottom_y, l.top_y))
    {
        return Some("the ladder");
    }
    if level.half_walls.iter().any(|wall| {
        let base = wall.base_y(&surfaces);
        overlaps(room, wall.bounds(), base, base + wall.height)
    }) {
        return Some("the half wall");
    }
    if level.archways.iter().any(|arch| {
        let base = arch.base_y(&surfaces);
        overlaps(room, arch.bounds(), base, base + arch.height)
    }) {
        return Some("the archway");
    }
    let intersects = |b: ArchitectureBox| block(room, b.min, b.max);
    if level
        .arc_walls
        .iter()
        .any(|arc| arc.collision_boxes(&surfaces).into_iter().any(intersects))
    {
        return Some("the curved wall");
    }
    if level
        .guardrails
        .iter()
        .any(|rail| rail_collision(rail, level).into_iter().any(intersects))
    {
        return Some("the guardrail");
    }
    if level.thresholds.iter().any(|run| {
        strip(
            room,
            run.point_at(0.0, 0.0),
            run.point_at(1.0, 0.0),
            run.base_y(&surfaces),
        )
    }) {
        return Some("the threshold");
    }
    if level.baseboards.iter().any(|run| {
        strip(
            room,
            run.point_at(0.0, 0.0),
            run.point_at(1.0, 0.0),
            run.base_y(&surfaces),
        )
    }) {
        return Some("the manual baseboard");
    }
    other_features(level, room, &surfaces)
}

fn other_features(
    level: &LevelDef,
    room: &RoomDef,
    surfaces: &LevelSurfaces<'_>,
) -> Option<&'static str> {
    let point = |x, y, z| {
        inside(room, x, z) && y >= room.floor_y - EPS && y < room.ceiling_y_at(x, z) - EPS
    };
    if level.decals.iter().any(|decal| {
        let Some(corners) = surfaces.decal_receiver(decal) else {
            return inside(room, decal.x, decal.z);
        };
        let mut low = glam::Vec3::splat(f32::INFINITY);
        let mut high = glam::Vec3::splat(f32::NEG_INFINITY);
        for corner in corners {
            low = low.min(corner.into());
            high = high.max(corner.into());
        }
        block(
            room,
            low.to_array().map(|v| 2.0_f32.mul_add(-EPS, v)),
            high.to_array().map(|v| 2.0_f32.mul_add(EPS, v)),
        )
    }) {
        return Some("the decal");
    }
    if level.water.iter().any(|water| {
        let (west, east, north, south) = room.bounds();
        let (x0, x1, z0, z1) = water.bounds();
        overlaps(
            room,
            water.bounds(),
            water.bottom_y.unwrap_or(room.floor_y),
            water.surface_y,
        ) && water.contains(
            f32::midpoint(x0, x1).clamp(west, east),
            f32::midpoint(z0, z1).clamp(north, south),
        )
    }) {
        return Some("the water volume");
    }
    if level.volumes.iter().any(|volume| {
        let (low, high) = volume.resolved_y_bounds(level);
        overlaps(room, volume.bounds(), low, high)
    }) {
        return Some("the trigger volume");
    }
    if level
        .fog_regions
        .iter()
        .any(|fog| block(room, fog.min, fog.max))
    {
        return Some("the fog region");
    }
    if level.ground_fog.iter().any(|ground| {
        let fog = ground.as_region();
        block(room, fog.min, fog.max)
    }) {
        return Some("the ground fog");
    }
    if level.sound_emitters.iter().any(|s| point(s.x, s.y, s.z)) {
        return Some("the sound emitter");
    }
    if level.spawn_points.iter().any(|s| {
        let y =
            s.y.or_else(|| surfaces.floor_y_at(s.x, s.z))
                .unwrap_or(room.floor_y);
        point(s.x, y, s.z)
            || s.zone.as_ref().is_some_and(|zone| {
                let (w, d) = (zone.width * 0.5, zone.depth * 0.5);
                overlaps(room, (s.x - w, s.x + w, s.z - d, s.z + d), y, y)
            })
    }) {
        return Some("the spawn point");
    }
    if level.effects.iter().any(|e| {
        let (w, d) = (e.width * 0.5, e.depth * 0.5);
        overlaps(
            room,
            (e.x - w, e.x + w, e.z - d, e.z + d),
            e.y,
            e.y + e.height,
        )
    }) {
        return Some("the effect");
    }
    None
}
