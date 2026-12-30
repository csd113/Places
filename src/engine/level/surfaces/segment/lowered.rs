//! Exact support intervals where the base of a directed run is below the
//! room datum. Later regions win, then stairs, then ramps, matching the
//! walkable surface resolver even where a higher layer hides a recess.

use super::{FloorRect, LevelSurfaces, RoomDef, WallAxis, WallFrame, interval};
use crate::engine::level::{RampDef, StairDef};
use std::collections::BTreeMap;

type Span = (f32, f32);

struct Edge {
    at: f32,
    layer: usize,
    enters: bool,
    allowed: Option<Span>,
}

/// Intersect the centreline with all active walking layers. A covering
/// layer is active across its entire footprint, even where too high.
pub(super) fn spans(
    surfaces: &LevelSurfaces<'_>,
    room: &RoomDef,
    frame: WallFrame,
    limit: f32,
) -> Vec<Span> {
    let bounds = FloorRect::new(room.bounds());
    let mut edges = Vec::new();
    let mut add = |area: FloorRect, eligible: Option<FloorRect>| {
        let project = |rect: FloorRect| {
            let clipped = bounds.intersection(rect)?;
            interval(frame, clipped, 0.0)
        };
        let Some((start, end)) = project(area) else {
            return;
        };
        let layer = edges.len();
        let allowed = eligible.and_then(project);
        edges.push(Edge {
            at: start,
            layer,
            enters: true,
            allowed,
        });
        edges.push(Edge {
            at: end,
            layer,
            enters: false,
            allowed: None,
        });
    };
    for region in surfaces.regions {
        let area = FloorRect::new(region.bounds());
        add(area, (region.offset() <= limit).then_some(area));
    }
    for stair in surfaces.stairs {
        if surfaces.stair_supported_in(stair, room) {
            add(FloorRect::new(stair.bounds()), treads(stair, limit));
        }
    }
    for ramp in surfaces.ramps {
        add(FloorRect::new(ramp.bounds()), slope(ramp, limit));
    }
    edges.sort_unstable_by(|a, b| a.at.total_cmp(&b.at));
    let mut active = BTreeMap::<usize, Option<Span>>::new();
    let mut result = Vec::<Span>::new();
    let mut previous = 0.0_f32;
    for edge in edges {
        if let Some((_, Some((from, to)))) = active.last_key_value() {
            let low = previous.max(*from);
            let high = edge.at.min(*to);
            if low < high {
                if let Some((_, end)) = result.last_mut()
                    && *end >= low
                {
                    *end = high;
                } else {
                    result.push((low, high));
                }
            }
        }
        if edge.enters {
            let _prior = active.insert(edge.layer, edge.allowed);
        } else {
            let _removed = active.remove(&edge.layer);
        }
        previous = edge.at;
    }
    result
}

/// Locate the first unsupported riser using exact tread coordinates. Avoid
/// iterating a count from source before level admission is complete.
fn treads(stair: &StairDef, limit: f32) -> Option<FloorRect> {
    let surface = stair.surface();
    let mut begin = 0_u32;
    let mut end = surface.step_count();
    while begin < end {
        let mid = u32::midpoint(begin, end);
        if surface.tread_offset(mid) <= limit {
            begin = mid.saturating_add(1);
        } else {
            end = mid;
        }
    }
    let (low, high) = surface.tread_span(begin.checked_sub(1)?);
    let mut area = FloorRect::new(stair.bounds());
    match (surface.axis(), surface.reversed()) {
        (WallAxis::X, false) => area.x1 = high,
        (WallAxis::X, true) => area.x0 = low,
        (WallAxis::Z, false) => area.z1 = high,
        (WallAxis::Z, true) => area.z0 = low,
    }
    Some(area)
}

fn slope(ramp: &RampDef, limit: f32) -> Option<FloorRect> {
    if limit < ramp.low_offset() {
        return None;
    }
    let mut area = FloorRect::new(ramp.bounds());
    if limit < ramp.high_offset() {
        let fraction = (limit - ramp.base_offset()) / ramp.rise();
        let (start, end) = match ramp.axis() {
            WallAxis::X => (&mut area.x0, &mut area.x1),
            WallAxis::Z => (&mut area.z0, &mut area.z1),
        };
        let at = (*end - *start).mul_add(fraction, *start);
        if ramp.rise() > 0.0 {
            *end = at;
        } else {
            *start = at;
        }
    }
    Some(area)
}
