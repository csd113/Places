//! Straight wall faces for both attached trim and automatic baseboards.

use super::{LevelDef, LevelSurfaces, TrimDef, WallAxis, WallDef, baseboard_segments_at};
use crate::engine::level::{RoomDef, WALL_SLICE_EPS, WallSegmentDef};

#[derive(Clone, Copy)]
pub enum Carrier<'a> {
    Axis(&'a WallDef),
    Directed(&'a WallSegmentDef),
}

#[derive(Clone, Copy)]
pub struct Face {
    pub name: &'static str,
    pub start: (f32, f32),
    pub end: (f32, f32),
    pub rotation_degrees: f32,
}

impl Face {
    pub(crate) fn direction(self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.cos(), -radians.sin())
    }
    pub(crate) fn across(self) -> (f32, f32) {
        let radians = self.rotation_degrees.to_radians();
        (radians.sin(), radians.cos())
    }
    const fn axis(
        name: &'static str,
        start: (f32, f32),
        end: (f32, f32),
        rotation_degrees: f32,
    ) -> Self {
        Self {
            name,
            start,
            end,
            rotation_degrees,
        }
    }
    fn directed(name: &'static str, start: glam::Vec2, end: glam::Vec2) -> Self {
        let angle = (start.y - end.y).atan2(end.x - start.x).to_degrees();
        Self::axis(name, (start.x, start.y), (end.x, end.y), angle)
    }
    pub(crate) fn length(self) -> f32 {
        (self.end.0 - self.start.0).hypot(self.end.1 - self.start.1)
    }
}

impl<'a> Carrier<'a> {
    pub(crate) fn all(level: &'a LevelDef) -> impl Iterator<Item = Self> {
        level
            .walls
            .iter()
            .map(Self::Axis)
            .chain(level.wall_segments.iter().map(Self::Directed))
    }

    pub(crate) const fn trim(self) -> Option<&'a TrimDef> {
        match self {
            Self::Axis(wall) => wall.trim.as_ref(),
            Self::Directed(wall) => wall.trim.as_ref(),
        }
    }

    pub(crate) const fn base(self) -> f32 {
        match self {
            Self::Axis(wall) => wall.y,
            Self::Directed(wall) => wall.y,
        }
    }

    pub(super) const fn height(self) -> Option<f32> {
        match self {
            Self::Axis(wall) => wall.height,
            Self::Directed(wall) => wall.height,
        }
    }

    pub(crate) fn material(self, name: &str, default: &'a str) -> &'a str {
        let fallback = crate::engine::level::MaterialRef::id(default);
        match self {
            Self::Axis(wall) => wall.face_ref(name, fallback).id,
            Self::Directed(wall) => wall.face_ref(name, fallback).id,
        }
    }

    /// Each board's positive across direction points out of its wall.
    pub(crate) fn faces(self) -> Option<[Face; 2]> {
        let wall = match self {
            Self::Axis(wall) => wall,
            Self::Directed(segment) => {
                let [a, b, c, d] = segment.frame()?.corners();
                return Some([Face::directed("right", d, c), Face::directed("left", b, a)]);
            }
        };
        let (x, z) = wall.min_corner();
        let (right, far) = (x + wall.width.abs(), z + wall.depth.abs());
        Some(match wall.axis() {
            WallAxis::X => [
                Face::axis("south", (x, far), (right, far), 0.0),
                Face::axis("north", (right, z), (x, z), 180.0),
            ],
            WallAxis::Z => [
                Face::axis("east", (right, far), (right, z), 90.0),
                Face::axis("west", (x, z), (x, far), 270.0),
            ],
        })
    }

    pub(super) fn room_at<'s>(
        self,
        surfaces: &LevelSurfaces<'s>,
        x: f32,
        z: f32,
    ) -> Option<&'s RoomDef> {
        match self {
            Self::Axis(wall) => surfaces.wall_room_at(wall, x, z),
            Self::Directed(wall) => surfaces
                .rooms()
                .iter()
                .filter(|r| {
                    r.contains(x, z)
                        && (r.floor_y <= wall.y + WALL_SLICE_EPS
                            || r.floor_y + surfaces.walkable_offset_in(r, x, z)
                                <= wall.y + WALL_SLICE_EPS)
                        && r.ceiling_y_at(x, z) > wall.y
                })
                .min_by(|a, b| {
                    (a.floor_y - wall.y)
                        .abs()
                        .total_cmp(&(b.floor_y - wall.y).abs())
                }),
        }
    }

    pub(crate) fn floor_at(self, surfaces: &LevelSurfaces<'_>, x: f32, z: f32) -> Option<f32> {
        let room = self.room_at(surfaces, x, z)?;
        Some(room.floor_y + surfaces.walkable_offset_in(room, x, z))
    }

    pub(super) fn band_top(self, surfaces: &LevelSurfaces<'_>, top: f32) -> f32 {
        match self {
            Self::Axis(wall) => surfaces.wall_band_top(wall, top),
            Self::Directed(wall) => surfaces
                .segment_slices(wall)
                .iter()
                .map(|slice| slice.low_top)
                .fold(top, f32::min),
        }
    }

    pub(crate) fn spans(self, face: Face, base: f32, top: f32) -> Vec<(f32, f32)> {
        let length = face.length();
        let Self::Axis(wall) = self else {
            return vec![(0.0, length)];
        };
        let forward = match wall.axis() {
            WallAxis::X => face.end.0 > face.start.0,
            WallAxis::Z => face.end.1 > face.start.1,
        };
        baseboard_segments_at(wall, length, forward, base, top)
    }
}
