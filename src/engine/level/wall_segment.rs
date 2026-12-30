use std::collections::HashMap;

use crate::engine::collision::UprightRect;
use glam::Vec2;
use serde::{Deserialize, Serialize};

use super::{LevelSurfaces, MaterialRef, TrimDef, WALL_SLICE_EPS, WallAxis, WallDef};

/// A directed straight wall. Endpoints lie on the centreline, in world XZ.
/// Looking along the run, left is the negative side of the frame's normal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WallSegmentDef {
    pub start: [f32; 2],
    pub end: [f32; 2],
    #[serde(default)]
    pub y: f32,
    pub thickness: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shine: Option<f32>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub faces: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub face_shine: HashMap<String, f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trim: Option<TrimDef>,
}

impl WallSegmentDef {
    pub(crate) const REVERSED_FACES: [(&str, &str); 2] = [("left", "right"), ("start", "end")];

    /// Also used for incomplete editor drafts. A zero run has no direction.
    #[must_use]
    pub fn frame(&self) -> Option<WallFrame> {
        let start = Vec2::from_array(self.start);
        let end = Vec2::from_array(self.end);
        let delta = Vec2::new(end.x - start.x, end.y - start.y);
        // The package reader reproduces this frame exactly on every target.
        #[expect(
            clippy::imprecise_flops,
            reason = "PCS1 requires a fixed sequence across platforms. hypot uses the system math library."
        )]
        let length = delta.x.mul_add(delta.x, delta.y * delta.y).sqrt();
        let half_thickness = self.thickness * 0.5;
        if !length.is_finite()
            || length <= 0.0
            || !half_thickness.is_finite()
            || half_thickness <= 0.0
        {
            return None;
        }
        let tangent = Vec2::new(delta.x / length, delta.y / length);
        Some(WallFrame {
            start,
            end,
            tangent,
            normal: tangent.perp(),
            length,
            half_thickness,
        })
    }

    /// Change the direction while keeping each finish on its physical face.
    pub fn reverse(&mut self) {
        std::mem::swap(&mut self.start, &mut self.end);
        for (a, b) in Self::REVERSED_FACES {
            swap_keys(&mut self.faces, a, b);
            swap_keys(&mut self.face_shine, a, b);
        }
    }

    #[must_use]
    pub(crate) fn resolved_body<'a>(&'a self, fallback: MaterialRef<'a>) -> MaterialRef<'a> {
        fallback.layer(self.material.as_deref(), self.shine)
    }

    #[must_use]
    pub fn face_ref<'a>(&'a self, name: &str, fallback: MaterialRef<'a>) -> MaterialRef<'a> {
        face_ref(
            name,
            self.resolved_body(fallback),
            &self.faces,
            &self.face_shine,
        )
    }
}

impl LevelSurfaces<'_> {
    /// A wall attachment must fit continuously across every room and roof
    /// transition on the chosen face. X is distance along the centreline.
    pub(crate) fn segment_supports_footprint(
        &self,
        segment: &WallSegmentDef,
        right: bool,
        along: (f32, f32),
        height: (f32, f32),
    ) -> bool {
        let Some(frame) = segment.frame() else {
            return false;
        };
        let (left, end) = along;
        let (bottom, top) = height;
        if !(left < end
            && bottom < top
            && left >= -WALL_SLICE_EPS
            && end <= frame.length + WALL_SLICE_EPS)
        {
            return false;
        }
        let across = if right {
            frame.half_thickness
        } else {
            -frame.half_thickness
        };
        let mut edge = left;
        for slice in self.segment_slices(segment) {
            if slice.end <= edge {
                continue;
            }
            if slice.start > edge + WALL_SLICE_EPS
                || slice.room.is_none()
                || bottom < slice.bottom - WALL_SLICE_EPS
            {
                return false;
            }
            let a = frame.point(edge, across);
            let b = frame.point(end.min(slice.end), across);
            if top > slice.top_at(a).min(slice.top_at(b)) + WALL_SLICE_EPS
                || slice
                    .edge_cuts(a, b)
                    .any(|t| top > slice.top_at(a.lerp(b, t)) + WALL_SLICE_EPS)
            {
                return false;
            }
            edge = slice.end;
            if edge + WALL_SLICE_EPS >= end {
                return true;
            }
        }
        false
    }
}

fn swap_keys<T>(map: &mut HashMap<String, T>, a: &str, b: &str) {
    let first = map.remove(a);
    if let Some(second) = map.remove(b) {
        let _previous = map.insert(a.to_owned(), second);
    }
    if let Some(value) = first {
        let _previous = map.insert(b.to_owned(), value);
    }
}

pub(super) fn face_ref<'a>(
    name: &str,
    body: MaterialRef<'a>,
    faces: &'a HashMap<String, String>,
    face_shine: &HashMap<String, f32>,
) -> MaterialRef<'a> {
    let material = faces
        .get(name)
        .map(String::as_str)
        .filter(|id| *id != body.id);
    body.layer(material, face_shine.get(name).copied())
}

/// Metres along and across a straight run, shared by both authored wall forms.
#[derive(Debug, Clone, Copy)]
pub struct WallFrame {
    pub start: Vec2,
    pub end: Vec2,
    pub tangent: Vec2,
    pub normal: Vec2,
    pub length: f32,
    pub half_thickness: f32,
}

impl WallFrame {
    /// Existing rectangular walls run in increasing X or Z from the minimum corner.
    #[must_use]
    pub fn axis(wall: &WallDef) -> Self {
        let (x, z) = wall.min_corner();
        let half_thickness = wall.thickness() * 0.5;
        let (start, tangent) = match wall.axis() {
            WallAxis::X => (Vec2::new(x, z + half_thickness), Vec2::X),
            WallAxis::Z => (Vec2::new(x + half_thickness, z), Vec2::Y),
        };
        let length = wall.length();
        Self {
            start,
            end: tangent.mul_add(Vec2::splat(length), start),
            tangent,
            normal: tangent.perp(),
            length,
            half_thickness,
        }
    }

    pub(crate) const fn footprint(self) -> UprightRect {
        UprightRect {
            start: self.start,
            tangent: self.tangent,
            length: self.length,
            half_thickness: self.half_thickness,
        }
    }

    #[must_use]
    pub const fn point(self, along: f32, across: f32) -> Vec2 {
        self.footprint().point(along, across)
    }

    #[must_use]
    pub const fn local(self, point: Vec2) -> Vec2 {
        self.footprint().local(point)
    }

    /// Start-left, end-left, end-right, start-right.
    #[must_use]
    pub fn corners(self) -> [Vec2; 4] {
        let edge = |point, across| self.normal.mul_add(Vec2::splat(across), point);
        [
            edge(self.start, -self.half_thickness),
            edge(self.end, -self.half_thickness),
            edge(self.end, self.half_thickness),
            edge(self.start, self.half_thickness),
        ]
    }
}
