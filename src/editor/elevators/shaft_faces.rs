//! Detect exact authored shaft-wall faces that compete with the moving wood cabin.
use crate::engine::level::{LevelDef, WallDef};

const PLANE_EPS: f32 = 0.0005;
const MIN_SHARED_SPAN: f32 = 0.01;
// Fitted elevator_cabin_70s GLB side skin, not the passenger collider. Use
// an interior rectangle away from the jamb, leaf pockets and edge trim.
const SIDE_X: f32 = 1.2;
const SIDE_START: f32 = 0.38;
const SIDE_END: f32 = 2.40;

#[derive(Clone, Copy)]
struct Face {
    x_plane: bool,
    plane: f32,
    run: [f32; 2],
    y: [f32; 2],
}

impl Face {
    fn on_wall(self, wall: &WallDef) -> Option<Self> {
        if !wall.openings.is_empty() {
            return None;
        }
        let (x, z) = wall.min_corner();
        let max_x = x + wall.width.abs();
        let max_z = z + wall.depth.abs();
        let (normal_extent, length_extent) = if self.x_plane {
            ([x, max_x], [z, max_z])
        } else {
            ([z, max_z], [x, max_x])
        };
        if !normal_extent
            .iter()
            .any(|v| (v - self.plane).abs() <= PLANE_EPS)
        {
            return None;
        }
        let [start, end] = length_extent;
        let [run_min, run_max] = self.run;
        let [y_min, y_max] = self.y;
        let run = [run_min.max(start), run_max.min(end)];
        let y = [y_min.max(wall.y), y_max.min(wall.y + wall.height?)];
        let [low, high] = run;
        let [bottom, top] = y;
        (high - low > MIN_SHARED_SPAN && top - bottom > MIN_SHARED_SPAN).then_some(Self {
            run,
            y,
            ..self
        })
    }

    fn matches(self, other: Self) -> bool {
        self.x_plane == other.x_plane
            && (self.plane - other.plane).abs() <= PLANE_EPS
            && self
                .run
                .into_iter()
                .chain(self.y)
                .zip(other.run.into_iter().chain(other.y))
                .all(|(a, b)| (a - b).abs() <= PLANE_EPS)
    }
}

struct Coincident<'a> {
    lift: &'a str,
    wall: usize,
    face: Face,
}

fn coincidences(level: &LevelDef) -> Vec<Coincident<'_>> {
    let mut result = Vec::new();
    for lift in &level.elevators {
        let (sin, cos) = lift.rotation_degrees.to_radians().sin_cos();
        let x_plane = if sin.abs() <= PLANE_EPS {
            true
        } else if cos.abs() <= PLANE_EPS {
            false
        } else {
            continue;
        };
        let mut landings = lift
            .stops
            .iter()
            .filter(|stop| stop.is_landing())
            .map(|stop| stop.y);
        let Some(start) = landings.next() else {
            continue;
        };
        let (low, high) = landings.fold((start, start), |(min, max), y| (min.min(y), max.max(y)));
        for side in [-SIDE_X, SIDE_X] {
            let a = lift.point(side, low + 0.10, SIDE_START);
            let b = lift.point(side, high + 2.45, SIDE_END);
            let (plane, from, to) = if x_plane {
                (a.x, a.z, b.z)
            } else {
                (a.z, a.x, b.x)
            };
            let swept = Face {
                x_plane,
                plane,
                run: [from.min(to), from.max(to)],
                y: [a.y, b.y],
            };
            for (wall, def) in level.walls.iter().enumerate() {
                if let Some(face) = swept.on_wall(def) {
                    result.push(Coincident {
                        lift: &lift.id,
                        wall,
                        face,
                    });
                }
            }
        }
    }
    result
}

/// Refuse only new exact conflicts. Old maps can open and unrelated edits can
/// still land. Legitimate jamb contacts and floors are outside this check.
pub(in crate::editor) fn validate_new(before: &LevelDef, after: &LevelDef) -> Result<(), String> {
    let previous = coincidences(before);
    if let Some(new) = coincidences(after).into_iter().find(|new| {
        !previous
            .iter()
            .any(|old| old.lift == new.lift && old.face.matches(new.face))
    }) {
        let axis = if new.face.x_plane { 'X' } else { 'Z' };
        return Err(format!(
            "Wall {} shares the moving side of lift '{}' at {axis}={:.3} m. It will flicker inside the cab. Move the shaft wall outside the cabin body or use the native elevator wall-fitting tool.",
            new.wall.saturating_add(1),
            new.lift,
            new.face.plane
        ));
    }
    Ok(())
}
