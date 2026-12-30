//! Releasable wall snaps, in the same centreline frame as rendering.
use super::ObjectId;
use crate::engine::level::{LevelDef, WallFrame};
use glam::Vec2;

#[derive(Clone, Copy, Default)]
pub(in crate::editor) enum Snap {
    #[default]
    Free,
    Grid,
    Axis,
    Endpoint,
    Edge,
    Floor,
}

impl Snap {
    pub(in crate::editor) const fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Grid => "Grid",
            Self::Axis => "Axis",
            Self::Endpoint => "Endpoint",
            Self::Edge => "Wall joint",
            Self::Floor => "Floor edge",
        }
    }
}

pub(in crate::editor) fn point(
    level: &LevelDef,
    position: [f32; 3],
    fixed: Option<Vec2>,
    skip: Option<ObjectId>,
    grid: Option<f32>,
) -> ([f32; 3], Snap) {
    let Some(step) = grid.filter(|s| s.is_finite() && *s > 0.0) else {
        return (position, Snap::Free);
    };
    let [x, y, z] = position;
    let at = Vec2::new(x, z);
    let reach = (step * 0.65).clamp(0.08, 0.26);
    let mut choice = Vec2::new((x / step).round() * step, (z / step).round() * step);
    let mut snap = Snap::Grid;
    if let Some(anchor) = fixed {
        let delta = Vec2::new((x - anchor.x).abs(), (z - anchor.y).abs());
        if delta.x.min(delta.y) <= reach {
            if delta.x < delta.y {
                choice.x = anchor.x;
            } else {
                choice.y = anchor.y;
            }
            snap = Snap::Axis;
        }
    }
    let frames = level
        .walls
        .iter()
        .enumerate()
        .filter(|(i, w)| skip != Some(ObjectId::Wall(*i)) && (w.y - y).abs() < 0.05)
        .map(|(_, w)| WallFrame::axis(w))
        .chain(
            level
                .wall_segments
                .iter()
                .enumerate()
                .filter(|(i, w)| skip != Some(ObjectId::WallSegment(*i)) && (w.y - y).abs() < 0.05)
                .filter_map(|(_, w)| w.frame()),
        );
    let mut endpoint = None;
    let mut edge = None;
    for wall in frames {
        for p in [wall.start, wall.end] {
            nearest(&mut endpoint, p, at, reach);
        }
        let local = wall.local(at);
        if (0.0..=wall.length).contains(&local.x) {
            let along = wall.local(choice).x.clamp(0.0, wall.length);
            let p = wall.point(along, 0.0);
            if local.y.abs() <= reach + wall.half_thickness {
                nearest(
                    &mut edge,
                    p,
                    at,
                    step.mul_add(0.5, reach + wall.half_thickness),
                );
            }
        }
    }
    if let Some((p, _)) = endpoint {
        return ([p.x, y, p.y], Snap::Endpoint);
    }
    if let Some((p, _)) = edge {
        return ([p.x, y, p.y], Snap::Edge);
    }
    for room in level.rooms.iter().filter(|r| (r.floor_y - y).abs() < 0.05) {
        let (left, right, near, far) = room.bounds();
        if at.x >= left - reach
            && at.x <= right + reach
            && at.y >= near - reach
            && at.y <= far + reach
        {
            for plane in [left, right] {
                if (plane - at.x).abs() <= reach {
                    choice.x = plane;
                    snap = Snap::Floor;
                }
            }
            for plane in [near, far] {
                if (plane - at.y).abs() <= reach {
                    choice.y = plane;
                    snap = Snap::Floor;
                }
            }
        }
    }
    ([choice.x, y, choice.y], snap)
}

fn nearest(best: &mut Option<(Vec2, f32)>, p: Vec2, cursor: Vec2, reach: f32) {
    let distance = cursor.distance_squared(p);
    if distance <= reach * reach && best.is_none_or(|(_, previous)| distance < previous) {
        *best = Some((p, distance));
    }
}
