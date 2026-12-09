//! Detect exact authored shaft-wall faces that compete with the moving wood cabin.
use crate::engine::level::{LevelDef, LevelSurfaces, WallAxis, WallDef};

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
    fn on_wall(self, wall: &WallDef, surfaces: &LevelSurfaces<'_>) -> Vec<Self> {
        if !wall.openings.is_empty() {
            return Vec::new();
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
            return Vec::new();
        }
        let [start, end] = length_extent;
        let [run_min, run_max] = self.run;
        let run = [run_min.max(start), run_max.min(end)];
        let [run_low, run_high] = run;
        let [y_min, y_max] = self.y;
        if run_high - run_low <= MIN_SHARED_SPAN || wall.y >= y_max {
            return Vec::new();
        }
        if let Some(height) = wall.height {
            let y = [y_min.max(wall.y), y_max.min(wall.y + height)];
            let [y_low, y_high] = y;
            return (y_high - y_low > MIN_SHARED_SPAN)
                .then_some(Self { run, y, ..self })
                .into_iter()
                .collect();
        }

        let length = wall.length();
        if !length.is_finite() || length <= PLANE_EPS {
            return Vec::new();
        }
        let axis = wall.axis();
        let (origin_x, origin_z) = wall.length_origin();
        let origin = if axis == WallAxis::X {
            origin_x
        } else {
            origin_z
        };
        let run_is_length =
            (self.x_plane && axis == WallAxis::Z) || (!self.x_plane && axis == WallAxis::X);
        if !run_is_length {
            return self
                .end_face(wall, surfaces, run, self.plane - origin, length)
                .into_iter()
                .collect();
        }
        self.length_faces(wall, surfaces, run, origin, length)
    }

    fn end_face(
        self,
        wall: &WallDef,
        surfaces: &LevelSurfaces<'_>,
        run: [f32; 2],
        at: f32,
        length: f32,
    ) -> Option<Self> {
        let top = Self::top_at_length(wall, surfaces, at.clamp(0.0, length));
        let [y_min, y_max] = self.y;
        let y = [y_min.max(wall.y), y_max.min(top)];
        let [y_low, y_high] = y;
        (y_high - y_low > MIN_SHARED_SPAN).then_some(Self { run, y, ..self })
    }

    fn top_at_length(wall: &WallDef, surfaces: &LevelSurfaces<'_>, at: f32) -> f32 {
        surfaces.wall_span_tops(wall, at, at).map_or_else(
            || wall.y + surfaces.clear_ceiling_height_along(wall, at),
            |[first, second]| first.max(second),
        )
    }

    fn length_faces(
        self,
        wall: &WallDef,
        surfaces: &LevelSurfaces<'_>,
        run: [f32; 2],
        origin: f32,
        length: f32,
    ) -> Vec<Self> {
        let [run_low, run_high] = run;
        let local_run = [
            (run_low - origin).clamp(0.0, length),
            (run_high - origin).clamp(0.0, length),
        ];
        let [local_low, local_high] = local_run;
        if local_high - local_low <= MIN_SHARED_SPAN {
            return Vec::new();
        }
        let mut cuts = vec![local_low, local_high];
        cuts.extend(
            surfaces
                .wall_profile_breaks(wall)
                .into_iter()
                .filter(|at| *at > local_low && *at < local_high),
        );
        cuts.sort_by(f32::total_cmp);
        cuts.dedup_by(|left, right| (*left - *right).abs() <= PLANE_EPS);

        let [y_min, _y_max] = self.y;
        let mut faces = Vec::new();
        for span in cuts.windows(2) {
            let &[span_start, span_end] = span else {
                continue;
            };
            if span_end - span_start <= PLANE_EPS {
                continue;
            }
            if let Some(face) = self.span_face(wall, surfaces, span_start, span_end, origin, y_min)
            {
                faces.push(face);
            }
        }
        faces
    }

    fn span_face(
        self,
        wall: &WallDef,
        surfaces: &LevelSurfaces<'_>,
        span_start: f32,
        span_end: f32,
        origin: f32,
        y_min: f32,
    ) -> Option<Self> {
        let [top_start, top_end] = surfaces
            .wall_span_tops(wall, span_start, span_end)
            .unwrap_or_else(|| {
                [
                    wall.y + surfaces.clear_ceiling_height_along(wall, span_start),
                    wall.y + surfaces.clear_ceiling_height_along(wall, span_end),
                ]
            });
        let (clip_start, clip_end) = if top_start <= y_min && top_end <= y_min {
            return None;
        } else if top_start > y_min && top_end > y_min {
            (span_start, span_end)
        } else {
            let t = (y_min - top_start) / (top_end - top_start);
            let at = (span_end - span_start).mul_add(t, span_start);
            if top_start > y_min {
                (span_start, at)
            } else {
                (at, span_end)
            }
        };
        if clip_end - clip_start <= PLANE_EPS {
            return None;
        }
        let top_at = |at: f32| {
            (top_end - top_start).mul_add((at - span_start) / (span_end - span_start), top_start)
        };
        let [_, y_max] = self.y;
        let top = y_max.min(top_at(clip_end).max(top_at(clip_start)));
        let y = [y_min.max(wall.y), top];
        let [y_low, y_high] = y;
        (y_high - y_low > MIN_SHARED_SPAN).then_some(Self {
            run: [clip_start + origin, clip_end + origin],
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
    let surfaces = LevelSurfaces::new(level);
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
                result.extend(
                    swept
                        .on_wall(def, &surfaces)
                        .into_iter()
                        .map(|face| Coincident {
                            lift: &lift.id,
                            wall,
                            face,
                        }),
                );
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
