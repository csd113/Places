//! Check opening fit, clearance and intersections with other walls.

use super::{Checker, Severity};
use crate::engine::level::{LevelDef, LevelSurfaces, OpeningFit, WallAxis, WallDef};

impl Checker<'_> {
    /// Overlapping opening pairs and openings that miss the wall solid.
    pub(super) fn check_openings(&mut self, surfaces: &LevelSurfaces<'_>) {
        for (index, wall) in self.level.walls.iter().enumerate() {
            let wall_base = wall.y;
            let arch_top = wall
                .openings
                .iter()
                .any(|o| o.shape.is_arch())
                .then(|| wall_extent_pair(wall, surfaces).1);
            for (first, opening) in wall.openings.iter().enumerate() {
                let start = opening.offset;
                let end = opening.end();
                let bottom = opening.bottom(wall_base);
                let top = opening.top(wall_base);
                if end <= start || top <= bottom {
                    continue;
                }
                let fit = if !opening.shape.is_arch() {
                    surfaces.rectangular_opening_fit(wall, opening)
                } else if arch_top.is_some_and(|limit| bottom > limit + 1.0e-3) {
                    OpeningFit::Missing
                } else {
                    OpeningFit::Full
                };
                let problem = match fit {
                    OpeningFit::Missing => Some(("opening-unused", "no cut survives")),
                    OpeningFit::Partial => Some(("opening-partial", "only part of the cut fits")),
                    OpeningFit::Full => None,
                };
                if let Some((check, issue)) = problem {
                    let pane = if opening.solid {
                        " The glass and its blocker keep their authored size."
                    } else if opening.glass_material().is_some() {
                        " The glass keeps its authored size."
                    } else {
                        ""
                    };
                    self.push(check,Severity::Warning,format!("wall {index} opening {first}"),
                        format!("At this wall height {issue}.{pane} Lower the sill, resize the opening or raise the roof."),
                        wall_point(wall,f32::midpoint(start,end),bottom));
                    if fit == OpeningFit::Missing {
                        continue;
                    }
                }
                for (second, other) in wall
                    .openings
                    .iter()
                    .enumerate()
                    .skip(first.saturating_add(1))
                {
                    let other_start = other.offset;
                    let other_end = other.end();
                    let overlaps_length = end > other_start + 1.0e-3 && start < other_end - 1.0e-3;
                    let other_bottom = other.bottom(wall_base);
                    let other_top = other.top(wall_base);
                    let overlaps_vertically =
                        top > other_bottom + 1.0e-3 && bottom < other_top - 1.0e-3;
                    if overlaps_length && overlaps_vertically {
                        self.push(
                            "opening-overlap",
                            Severity::Error,
                            format!("wall {index} openings {first}/{second}"),
                            "two openings overlap; the wall resolves them as one merged hole",
                            wall_point(
                                wall,
                                f32::midpoint(start.max(other_start), end.min(other_end)),
                                bottom,
                            ),
                        );
                    }
                }
            }
        }
    }
}

/// A wall's base and top, mirroring the engine's conservative vertical extent.
fn wall_extent_pair(wall: &WallDef, surfaces: &LevelSurfaces<'_>) -> (f32, f32) {
    let length = wall.length();
    let breaks = surfaces.wall_profile_breaks(wall);
    let mut base = wall.y;
    let mut top = f32::NEG_INFINITY;
    let probes = std::iter::once(0.0)
        .chain(std::iter::once(length))
        .chain(breaks.iter().copied());
    for at in probes {
        let clear = wall
            .height
            .unwrap_or_else(|| surfaces.clear_ceiling_height_along(wall, at));
        let candidate = wall.y + clear;
        base = base.min(candidate);
        top = top.max(candidate);
    }
    (base, top)
}

/// A world point on the wall's centre plane.
fn wall_point(wall: &WallDef, along: f32, y: f32) -> [f32; 3] {
    let (x, z) = crate::engine::level::wall_point(wall, along);
    [x, y, z]
}

/// True when a point at `y` passes through some wall opening or archway.
pub(super) fn opening_covers(
    level: &LevelDef,
    surfaces: &LevelSurfaces<'_>,
    x: f32,
    z: f32,
    y: f32,
) -> bool {
    for wall in &level.walls {
        let (origin_x, origin_z) = wall.length_origin();
        let (along, across) = match wall.axis() {
            WallAxis::X => (x - origin_x, z),
            WallAxis::Z => (z - origin_z, x),
        };
        let (t0, t1) = wall_t0_t1(wall);
        if across < t0 - 0.3 || across > t1 + 0.3 {
            continue;
        }
        let local_y = y - wall.y;
        for opening in &wall.openings {
            if along >= opening.offset - 0.05
                && along <= opening.end() + 0.05
                && local_y >= opening.sill - 0.05
                && local_y <= opening.sill + opening.clearance_at(along) + 0.05
            {
                return true;
            }
        }
    }
    for archway in &level.archways {
        let (x0, x1, z0, z1) = archway.bounds();
        if x < x0 - 0.1 || x > x1 + 0.1 || z < z0 - 0.1 || z > z1 + 0.1 {
            continue;
        }
        let along = match archway.axis() {
            WallAxis::X => x - x0,
            WallAxis::Z => z - z0,
        };
        let (open_start, open_end) = archway.opening_span();
        let base = archway.base_y(surfaces);
        let height = archway.arch_height_at(along);
        if along >= open_start - 0.05 && along <= open_end + 0.05 && y <= base + height + 0.05 {
            return true;
        }
    }
    false
}

/// A wall's two across-thickness planes.
fn wall_t0_t1(wall: &WallDef) -> (f32, f32) {
    let (min_x, max_x) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (min_z, max_z) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    match wall.axis() {
        WallAxis::X => (min_z, max_z),
        WallAxis::Z => (min_x, max_x),
    }
}
