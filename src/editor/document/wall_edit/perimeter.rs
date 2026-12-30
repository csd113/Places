//! Cut the selected footprint into exposed runs before placing any wall.
use std::collections::BTreeSet;

use super::{
    Document, LevelDef, LevelSurfaces, MAX_WALL_LENGTH_M, MIN_WALL_LENGTH_M,
    WALL_EDGE_EPS_M as EPS, WallAxis, WallDef, basic_wall, check_overlaps, joint_span, objects,
    set_wall_length_span, wall_length_span, wall_record, wall_thickness_span,
};
use crate::engine::level::RoomDef;

type Span = (f32, f32);

#[derive(Clone, Copy)]
struct Edge<'a> {
    room: &'a RoomDef,
    axis: WallAxis,
    plane: f32,
    positive: bool,
    length: Span,
}

fn axes(room: &RoomDef, axis: WallAxis) -> (Span, Span) {
    let (x0, x1, z0, z1) = room.bounds();
    match axis {
        WallAxis::X => ((x0, x1), (z0, z1)),
        WallAxis::Z => ((z0, z1), (x0, x1)),
    }
}

impl Edge<'_> {
    // Clip against the union on the outside of this edge. Earlier rooms own
    // coincident faces (e.g. overlapping floor sections), independent of pick order.
    fn exposed(self, owner: usize, rooms: &[&RoomDef]) -> Vec<Span> {
        let mut cuts = Vec::new();
        for (i, room) in rooms.iter().enumerate() {
            if owner == i || (room.floor_y - self.room.floor_y).abs() > EPS {
                continue;
            }
            let (along, (min, max)) = axes(room, self.axis);
            let outside = if self.positive {
                self.plane - min
            } else {
                max - self.plane
            };
            if along.1 > self.length.0 + EPS
                && along.0 < self.length.1 - EPS
                && min <= self.plane + EPS
                && max >= self.plane - EPS
                && (outside > EPS || (i < owner && outside.abs() <= EPS))
            {
                cuts.push(along);
            }
        }
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        let (mut start, end) = self.length;
        let mut spans = Vec::new();
        for (low, high) in cuts {
            if low >= end {
                break;
            }
            if low > start + EPS {
                spans.push((start, low));
            }
            start = start.max(high);
        }
        if end > start + EPS {
            spans.push((start, end));
        }
        spans
    }

    fn coverage(self, level: &LevelDef, (low, high): Span) -> Option<Span> {
        // The full host counts, including every cutout. Reserve unexplained
        // breaks between existing pieces too. Only the outside tails are clear.
        let rectangles = level
            .walls
            .iter()
            .filter(|wall| wall.axis() == self.axis)
            .map(|wall| (wall.y, wall_thickness_span(wall), wall_length_span(wall)));
        let directed = level.wall_segments.iter().filter_map(|wall| {
            let frame = wall.frame()?;
            let (a, b, cross, side) = match self.axis {
                WallAxis::X => (frame.start.x, frame.end.x, frame.start.y, frame.end.y),
                WallAxis::Z => (frame.start.y, frame.end.y, frame.start.x, frame.end.x),
            };
            // An oblique contact at a corner is not coverage along the edge.
            if (cross - side).abs() > f32::EPSILON {
                return None;
            }
            Some((
                wall.y,
                (cross - frame.half_thickness, cross + frame.half_thickness),
                (a.min(b), a.max(b)),
            ))
        });
        rectangles
            .chain(directed)
            .filter_map(|(base, (min, max), (start, end))| {
                if (base - self.room.floor_y).abs() > EPS {
                    return None;
                }
                (self.plane >= min - EPS
                    && self.plane <= max + EPS
                    && end > low + EPS
                    && start < high - EPS)
                    .then_some((start, end))
            })
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
    }

    fn place(
        self,
        (mut start, end): Span,
        line: Span,
        drafts: &mut Vec<Draft>,
    ) -> Result<(), String> {
        if end - start < MIN_WALL_LENGTH_M - EPS {
            return Err(
                "A perimeter segment is shorter than 0.50 m. Adjust the room edges first.".into(),
            );
        }
        loop {
            if u64::try_from(drafts.len()).unwrap_or(u64::MAX)
                >= crate::engine::level::MAX_LEVEL_WALLS
            {
                return Err("Perimeter exceeds the map's wall limit.".into());
            }
            let stop = if end - start > MAX_WALL_LENGTH_M {
                (start + MAX_WALL_LENGTH_M).min(end - MIN_WALL_LENGTH_M)
            } else {
                end
            };
            if stop <= start {
                return Err("Perimeter is outside the editable coordinate range.".into());
            }
            let mut wall = basic_wall(
                self.axis,
                (start, stop),
                self.plane,
                self.room.floor_y,
                Some(self.positive),
            );
            // A flat wall must not inherit the roof of the first room at the
            // same XZ on a different storey. Gables keep the engine profile.
            if self.room.ceiling.is_flat() || self.room.ceiling.is_open() {
                wall.height = Some(self.room.height);
            }
            drafts.push(Draft {
                wall,
                extend_start: start <= line.0 + EPS && start <= self.length.0 + EPS,
                extend_end: stop >= line.1 - EPS && stop >= self.length.1 - EPS,
            });
            if stop >= end - EPS {
                return Ok(());
            }
            start = stop;
        }
    }
}

// Consecutive pieces can have different ceiling heights or a divider at
// their join. Keep that edit boundary, but solve gaps and corners across it.
fn plan_runs(runs: &mut [(Edge<'_>, Span)], level: &LevelDef) -> Result<Vec<Draft>, String> {
    runs.sort_unstable_by(|(a, _), (b, _)| {
        (a.axis == WallAxis::X, a.positive)
            .cmp(&(b.axis == WallAxis::X, b.positive))
            .then_with(|| a.room.floor_y.total_cmp(&b.room.floor_y))
            .then_with(|| a.plane.total_cmp(&b.plane))
    });
    let mut drafts = Vec::new();
    for row in runs.chunk_by_mut(|(a, _), (b, _)| {
        a.axis == b.axis
            && a.positive == b.positive
            && (a.room.floor_y - b.room.floor_y).abs() <= EPS
            && (a.plane - b.plane).abs() <= EPS
    }) {
        row.sort_unstable_by(|(_, a), (_, b)| a.0.total_cmp(&b.0));
        for group in row.chunk_by(|(_, a), (_, b)| (a.1 - b.0).abs() <= EPS) {
            let (Some(&(first, (low, _))), Some(&(_, (_, high)))) = (group.first(), group.last())
            else {
                continue;
            };
            let line = (low, high);
            let covered = first.coverage(level, line);
            for &(edge, (start, end)) in group {
                if let Some((a, b)) = covered {
                    for tail in [(start, end.min(a)), (start.max(b), end)] {
                        if tail.1 - tail.0 >= MIN_WALL_LENGTH_M - EPS {
                            edge.place(tail, line, &mut drafts)?;
                        }
                    }
                } else {
                    edge.place((start, end), line, &mut drafts)?;
                }
            }
        }
    }
    Ok(drafts)
}

struct Draft {
    wall: WallDef,
    extend_start: bool,
    extend_end: bool,
}

fn solve_corners(level: &LevelDef, drafts: &mut [Draft]) -> Result<(), String> {
    // Solve every endpoint against the same immutable proposal. At a concave
    // joint only the returning wall can extend. The clipped run must not creep
    // back into the shared interval, an opening or an adjacent wall.
    let spans: Vec<_> = drafts
        .iter()
        .map(|draft| {
            let neighbours = level
                .walls
                .iter()
                .chain(drafts.iter().map(|other| &other.wall));
            let (low, high) = joint_span(&draft.wall, neighbours);
            let (start, end) = wall_length_span(&draft.wall);
            (
                if draft.extend_start { low } else { start },
                if draft.extend_end { high } else { end },
            )
        })
        .collect();
    for (draft, (start, end)) in drafts.iter_mut().zip(spans) {
        set_wall_length_span(&mut draft.wall, start, end);
    }

    let surfaces = LevelSurfaces::new(level);
    for (index, draft) in drafts.iter().enumerate() {
        let wall = &draft.wall;
        if wall.height.is_none()
            && surfaces
                .wall_ceiling_room(wall, wall.length() * 0.5)
                .is_none_or(|room| (room.floor_y - wall.y).abs() > EPS)
        {
            return Err("A stacked roof is ambiguous. Place this wall manually.".into());
        }
        let neighbours = level
            .walls
            .iter()
            .chain(drafts.iter().take(index).map(|other| &other.wall));
        check_overlaps(wall, neighbours.enumerate(), |candidate| {
            candidate.height.unwrap_or_else(|| {
                surfaces.clear_ceiling_height_along(candidate, candidate.length() * 0.5)
            })
        })?;
        if level.walls.iter().any(|other| crosses_opening(wall, other)) {
            return Err(
                "A perimeter wall would block an opening. Adjust the selection first.".into(),
            );
        }
    }
    Ok(())
}

fn crosses_opening(wall: &WallDef, other: &WallDef) -> bool {
    if wall.axis() == other.axis() || (wall.y - other.y).abs() > EPS || other.openings.is_empty() {
        return false;
    }
    let (low, high) = wall_length_span(wall);
    let (min, max) = wall_thickness_span(other);
    let (start, end) = wall_thickness_span(wall);
    let origin = wall_length_span(other).0;
    high > min + EPS
        && low < max - EPS
        && other
            .openings
            .iter()
            .any(|cut| end > origin + cut.offset + EPS && start < origin + cut.end() - EPS)
}

impl Document {
    pub(in crate::editor) fn add_perimeter_walls(
        &mut self,
        selected: &BTreeSet<usize>,
    ) -> Result<usize, String> {
        let mut raw = self.raw().clone();
        let count = append(self.level(), &mut raw, selected)?;
        if count > 0 {
            self.accept_edit(raw)?;
        }
        Ok(count)
    }
}

pub(in crate::editor::document) fn append(
    level: &LevelDef,
    raw: &mut serde_json::Value,
    selected: &BTreeSet<usize>,
) -> Result<usize, String> {
    if selected.is_empty() {
        return Err("Select one or more floor rooms first.".into());
    }
    let rooms = selected
        .iter()
        .map(|&i| level.rooms.get(i).ok_or("Room selection expired."))
        .collect::<Result<Vec<_>, _>>()?;
    let mut runs = Vec::new();
    for (owner, &room) in rooms.iter().enumerate() {
        for axis in [WallAxis::X, WallAxis::Z] {
            let (length, (min, max)) = axes(room, axis);
            for (plane, positive) in [(min, true), (max, false)] {
                let edge = Edge {
                    room,
                    axis,
                    plane,
                    positive,
                    length,
                };
                runs.extend(
                    edge.exposed(owner, &rooms)
                        .into_iter()
                        .map(|span| (edge, span)),
                );
            }
        }
    }
    let mut drafts = plan_runs(&mut runs, level)?;
    if drafts.is_empty() {
        return Ok(0);
    }
    solve_corners(level, &mut drafts)?;
    objects::array_mut(raw, "walls")?.extend(drafts.iter().map(|draft| wall_record(&draft.wall)));
    Ok(drafts.len())
}
