//! Sample room boundaries, flood reachable space and check the player spawn.

use super::colliders::Collider;
use super::openings::opening_covers;
use super::{Checker, Severity, usize_to_f32};
use crate::engine::collision::{CROUCH_HEIGHT, DoorCollider, PLAYER_STEP_HEIGHT, WallAabb};
use crate::engine::level::{LevelSurfaces, RoomDef, WalkableFloor};
use std::collections::VecDeque;

/// The player body used for the room-leak flood fill: the crouched height, so
/// a route a crouched player could take still counts as connected.
const LEAK_BODY_HEIGHT_M: f32 = CROUCH_HEIGHT;
/// Body radius used for the room-leak flood fill, slightly under the player's,
/// so a cell gap narrower than the real body is still blocked.
const LEAK_BODY_RADIUS_M: f32 = 0.25;
/// Cell size of the leak flood fill, in metres.
const LEAK_CELL_M: f32 = 0.25;
/// How far outside its own footprint a room's flood fill may spread, in metres.
const LEAK_MARGIN_M: f32 = 2.0;
/// Spacing of the perimeter coverage samples, in metres.
const PERIMETER_STEP_M: f32 = 0.5;
/// Uncovered perimeter run length that is worth reporting, in metres.
const MISSING_RUN_M: f32 = 1.0;

impl Checker<'_> {
    /// Suspicious void leaks and wall runs with no wall or opening.
    pub(super) fn check_rooms(&mut self, surfaces: &LevelSurfaces<'_>, colliders: &[Collider]) {
        let boxes: Vec<WallAabb> = colliders.iter().map(|collider| collider.aabb).collect();
        let floor = WalkableFloor::from_level(self.level);
        let doors: Vec<_> = self
            .level
            .doors
            .iter()
            .map(|door| crate::engine::door::DoorRuntime::new(door, self.level).collider())
            .collect();
        for (index, room) in self.level.room_iter().enumerate() {
            if !room.width.is_finite() || !room.depth.is_finite() {
                continue;
            }
            self.check_room_leak(index, room, &floor, &boxes, &doors);
            self.check_room_perimeter(index, room, surfaces, &boxes, &doors);
        }
    }

    fn check_room_leak(
        &mut self,
        index: usize,
        room: &RoomDef,
        floor: &WalkableFloor,
        boxes: &[WallAabb],
        doors: &[DoorCollider],
    ) {
        let (x0, x1, z0, z1) = room.bounds();
        let ex0 = x0 - LEAK_MARGIN_M;
        let ex1 = x1 + LEAK_MARGIN_M;
        let ez0 = z0 - LEAK_MARGIN_M;
        let ez1 = z1 + LEAK_MARGIN_M;
        let mut cell = LEAK_CELL_M;
        // Bound the grid: coarsen until the cell budget fits.
        while cell < 4.0 && grid_cells(ex0, ex1, ez0, ez1, cell) > 250_000 {
            cell *= 2.0;
        }
        let cells_x = span_cells(ex0, ex1, cell);
        let cells_z = span_cells(ez0, ez1, cell);
        let point = |ix: usize, iz: usize| -> (f32, f32) {
            (
                (usize_to_f32(ix) + 0.5).mul_add(cell, ex0),
                (usize_to_f32(iz) + 0.5).mul_add(cell, ez0),
            )
        };
        // Seeds: every cell inside the room's footprint.
        let mut visited = vec![false; cells_x.saturating_mul(cells_z)];
        let mut queue: VecDeque<(usize, usize, f32)> = VecDeque::new();
        for ix in 0..cells_x {
            for iz in 0..cells_z {
                let (x, z) = point(ix, iz);
                if let Some(seed_foot) = floor.height_in_room(index, x, z) {
                    let slot = iz.saturating_mul(cells_x).saturating_add(ix);
                    if let Some(entry) = visited.get_mut(slot)
                        && !*entry
                    {
                        *entry = true;
                        queue.push_back((ix, iz, seed_foot));
                    }
                }
            }
        }
        let mut exit: Option<(f32, f32, f32, f32)> = None;
        // Each cell resolves its own walkable floor: a room that contains a
        // deep basin is blocked at the basin's level by the basin's own rims,
        // and a deck-level wall must not be treated as passable just because
        // the room centre happens to be lower.
        let blocked = |x: f32, z: f32, cell_foot: f32| {
            // Outside every room there is no floor; the step keeps the foot it
            // came from, so a wall at the room edge still blocks an escape
            // instead of becoming passable because the void resolves to no
            // walkable surface.
            boxes.iter().any(|boxed| {
                boxed.overlaps_disc(x, z, LEAK_BODY_RADIUS_M)
                    && boxed.blocks_body(cell_foot, LEAK_BODY_HEIGHT_M)
            }) || doors.iter().any(|door| {
                door.overlaps_body_y(cell_foot, LEAK_BODY_HEIGHT_M)
                    && door.depenetrate(x, z, LEAK_BODY_RADIUS_M).is_some()
            })
        };
        while let Some((ix, iz, current_foot)) = queue.pop_front() {
            if self.cancelled() {
                return;
            }
            for (dx, dz) in [
                (1i32, 0i32),
                (-1_i32, 0_i32),
                (0_i32, 1_i32),
                (0_i32, -1_i32),
            ] {
                let Some(nx) = step_index(ix, dx) else {
                    continue;
                };
                let Some(nz) = step_index(iz, dz) else {
                    continue;
                };
                if nx >= cells_x || nz >= cells_z {
                    continue;
                }
                let slot = nz.saturating_mul(cells_x).saturating_add(nx);
                let Some(entry) = visited.get_mut(slot) else {
                    continue;
                };
                if *entry {
                    continue;
                }
                let (px, pz) = point(nx, nz);
                let landing = floor.height_below(px, pz, current_foot + PLAYER_STEP_HEIGHT);
                let next_foot = landing.unwrap_or(current_foot);
                if blocked(px, pz, next_foot) {
                    continue;
                }
                *entry = true;
                queue.push_back((nx, nz, next_foot));
                // Outside the room and outside every room: the void.
                if !room.contains(px, pz) && landing.is_none() {
                    let penetration = (x0 - px).max(px - x1).max(z0 - pz).max(pz - z1);
                    let candidate = (px, next_foot, pz, penetration);
                    if exit.is_none_or(|(_, _, _, depth)| penetration > depth) {
                        exit = Some(candidate);
                    }
                }
            }
        }
        if let Some((x, foot, z, depth)) = exit {
            self.push(
                "room-leak",
                Severity::Warning,
                format!("room {index}"),
                format!(
                    "the room's walkable space reaches the void {depth:.2} m outside its footprint; \
                     no authored-pose barrier or supporting storey explains it. Doors use their starting pose; opening a leaf can expose a route. The bounded flood samples one reachable height per cell, not every motion or storey transition"
                ),
                [x, foot, z],
            );
        }
    }

    fn check_room_perimeter(
        &mut self,
        index: usize,
        room: &RoomDef,
        surfaces: &LevelSurfaces<'_>,
        boxes: &[WallAabb],
        doors: &[DoorCollider],
    ) {
        let (x0, x1, z0, z1) = room.bounds();
        if x1 - x0 <= 0.0 || z1 - z0 <= 0.0 {
            return;
        }
        // The perimeter is sampled at the room's own floor plane, which is the
        // plane walls and openings are authored against; a recess deeper in
        // the room does not move its walls.
        let foot = if room.floor_y.is_finite() {
            room.floor_y
        } else {
            0.0
        };
        let probe_y = foot + 0.5;
        let mut runs: Vec<([f32; 3], [f32; 3], f32)> = Vec::new();
        for (ex0, ez0, ex1, ez1) in [
            (x0, z0, x1, z0),
            (x0, z1, x1, z1),
            (x0, z0, x0, z1),
            (x1, z0, x1, z1),
        ] {
            let length = (ex1 - ex0).abs().max((ez1 - ez0).abs());
            let steps = span_cells(0.0, length, PERIMETER_STEP_M).max(1);
            let mut open_run: Option<([f32; 3], [f32; 3], f32)> = None;
            for step in 0..=steps {
                let fraction = usize_to_f32(step) / usize_to_f32(steps);
                let x = (ex1 - ex0).mul_add(fraction, ex0);
                let z = (ez1 - ez0).mul_add(fraction, ez0);
                let covered = boxes.iter().any(|boxed| {
                    boxed.overlaps_disc(x, z, 0.05) && boxed.blocks_body(foot, LEAK_BODY_HEIGHT_M)
                }) || doors.iter().any(|door| {
                    door.overlaps_body_y(foot, LEAK_BODY_HEIGHT_M)
                        && door.depenetrate(x, z, 0.05).is_some()
                }) || opening_covers(self.level, surfaces, x, z, probe_y);
                let piece = length / usize_to_f32(steps);
                if covered {
                    if let Some((start, end, run_length)) = open_run.take()
                        && run_length >= MISSING_RUN_M
                    {
                        runs.push((start, end, run_length));
                    }
                    continue;
                }
                match open_run.as_mut() {
                    Some((_, end, run_length)) => {
                        *end = [x, probe_y, z];
                        *run_length += piece;
                    }
                    None => {
                        open_run = Some(([x, probe_y, z], [x, probe_y, z], piece));
                    }
                }
            }
            if let Some((start, end, run_length)) = open_run
                && run_length >= MISSING_RUN_M
            {
                runs.push((start, end, run_length));
            }
        }
        for (start, end, length) in runs {
            let position = [
                f32::midpoint(start[0], end[0]),
                probe_y,
                f32::midpoint(start[2], end[2]),
            ];
            self.push(
                "missing-wall",
                Severity::Warning,
                format!("room {index}"),
                format!("a {length:.2} m perimeter run has no wall solid and no authored opening"),
                position,
            );
        }
    }

    /// The spawn point should be inside a room, or the player boots over the
    /// void at the fallback floor.
    pub(super) fn check_spawn(&mut self, surfaces: &LevelSurfaces<'_>) {
        let spawn = &self.level.spawn;
        if !spawn.x.is_finite() || !spawn.z.is_finite() {
            self.push(
                "spawn-invalid",
                Severity::Error,
                "spawn",
                "spawn coordinates must be finite",
                [spawn.x, 0.0, spawn.z],
            );
            return;
        }
        if surfaces.room_at(spawn.x, spawn.z).is_none() {
            self.push(
                "spawn-outside-room",
                Severity::Warning,
                "spawn",
                "the spawn point is outside every room; the walkable floor falls back to y = 0",
                [spawn.x, 0.0, spawn.z],
            );
        }
    }
}

/// Number of cells a span resolves to.
fn span_cells(low: f32, high: f32, cell: f32) -> usize {
    let value = ((high - low) / cell).ceil();
    if !value.is_finite() || value <= 0.0 {
        return 1;
    }
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The finite integral geometry sample count is clamped to 1..=1000000 before converting to u64."
    )]
    // Bounded below by 1 and above by the caller's own cell budget.
    let cells = value.clamp(1.0, 1.0e6) as u64;
    usize::try_from(cells).unwrap_or(1)
}

/// Cell count of a 2D grid over a span pair.
fn grid_cells(x0: f32, x1: f32, z0: f32, z1: f32, cell: f32) -> usize {
    span_cells(x0, x1, cell).saturating_mul(span_cells(z0, z1, cell))
}

/// `index + step` as a `usize`, or `None` when it would go negative.
fn step_index(index: usize, step: i32) -> Option<usize> {
    let value = i64::try_from(index).unwrap_or(0);
    let stepped = value.checked_add(i64::from(step))?;
    usize::try_from(stepped).ok()
}
