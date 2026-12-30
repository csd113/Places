//! Exact horizontal footprints for static segments and moving leaves.
//! Only broad-phase queries may treat an oriented solid as its world AABB.

use glam::{Vec2, Vec3};

use super::{DoorCollider, WallAabb};

/// A straight run from the centre of the start cap. Vertical bounds remain
/// on the owning solid, so clipping a clearance band never changes the plan.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UprightRect {
    pub start: Vec2,
    pub tangent: Vec2,
    pub length: f32,
    pub half_thickness: f32,
}

/// Separating axes of a world-aligned square and a rectangle, with their
/// combined half extents. Sweeps, placement and overlap use the same sum.
pub(super) fn square_axes(half: Vec2, tangent: Vec2, radius: f32) -> [(Vec2, f32); 4] {
    let normal = Vec2::new(-tangent.y, tangent.x);
    [Vec2::X, Vec2::Y, tangent, normal].map(|axis| {
        let extent = half.y.mul_add(
            normal.dot(axis).abs(),
            half.x.mul_add(
                tangent.dot(axis).abs(),
                radius * (axis.x.abs() + axis.y.abs()),
            ),
        );
        (axis, extent)
    })
}

impl UprightRect {
    pub(crate) const fn normal(self) -> Vec2 {
        Vec2::new(-self.tangent.y, self.tangent.x)
    }

    pub(crate) const fn center(self) -> Vec2 {
        self.point(self.length * 0.5, 0.0)
    }

    pub(crate) const fn half(self) -> Vec2 {
        Vec2::new(self.length * 0.5, self.half_thickness)
    }

    pub(crate) const fn point(self, along: f32, across: f32) -> Vec2 {
        Vec2::new(
            (-self.tangent.y).mul_add(across, self.tangent.x.mul_add(along, self.start.x)),
            self.tangent
                .x
                .mul_add(across, self.tangent.y.mul_add(along, self.start.y)),
        )
    }

    pub(crate) const fn local(self, point: Vec2) -> Vec2 {
        self.project(Vec2::new(point.x - self.start.x, point.y - self.start.y))
    }

    pub(crate) const fn project(self, vector: Vec2) -> Vec2 {
        Vec2::new(
            vector.x.mul_add(self.tangent.x, vector.y * self.tangent.y),
            vector.x.mul_add(-self.tangent.y, vector.y * self.tangent.x),
        )
    }

    pub(crate) const fn rotate(self, vector: Vec2) -> Vec2 {
        Vec2::new(
            self.tangent.x.mul_add(vector.x, -self.tangent.y * vector.y),
            self.tangent.y.mul_add(vector.x, self.tangent.x * vector.y),
        )
    }

    pub(crate) fn distance_squared(self, point: Vec2) -> f32 {
        let local = self.local(point);
        let along = local.x - local.x.clamp(0.0, self.length);
        let across = local.y - local.y.clamp(-self.half_thickness, self.half_thickness);
        along.mul_add(along, across * across)
    }

    pub(crate) fn depenetrate(self, point: Vec2, radius: f32) -> Option<Vec2> {
        let local = self.local(point);
        let bounds = self.local_box();
        let result = super::depenetrate_axis(local, radius, &bounds)?;
        Some(self.point(result.x, result.y))
    }

    /// Axis-aligned equivalent in the rectangle's own horizontal frame.
    pub(super) fn local_box(self) -> WallAabb {
        WallAabb::with_y(
            0.0,
            0.0,
            -self.half_thickness,
            self.length,
            1.0,
            self.half_thickness * 2.0,
        )
    }

    fn projection_radius(self, axis: Vec2) -> f32 {
        self.half_thickness.mul_add(
            self.normal().dot(axis).abs(),
            self.length * 0.5 * self.tangent.dot(axis).abs(),
        )
    }

    pub(super) fn overlaps(self, other: Self) -> bool {
        let first = self.center();
        let second = other.center();
        let offset = Vec2::new(second.x - first.x, second.y - first.y);
        [self.tangent, self.normal(), other.tangent, other.normal()]
            .into_iter()
            .all(|axis| {
                offset.dot(axis).abs()
                    < self.projection_radius(axis) + other.projection_radius(axis)
            })
    }

    pub(super) fn overlaps_square(self, point: Vec2, radius: f32) -> bool {
        let center = self.center();
        let offset = Vec2::new(point.x - center.x, point.y - center.y);
        square_axes(self.half(), self.tangent, radius)
            .into_iter()
            .all(|(axis, extent)| offset.dot(axis).abs() < extent)
    }

    pub(crate) const fn corners(self) -> [Vec2; 4] {
        let half = self.half_thickness;
        [
            self.point(0.0, -half),
            self.point(self.length, -half),
            self.point(self.length, half),
            self.point(0.0, half),
        ]
    }

    /// Bounds of the actual intersection with a cardinal corridor. Each
    /// vertex is a clipped edge endpoint or a contained corridor corner.
    pub(crate) fn clipped_bounds(self, min: Vec2, max: Vec2) -> Option<(Vec2, Vec2)> {
        let mut low = Vec2::splat(f32::INFINITY);
        let mut high = Vec2::splat(f32::NEG_INFINITY);
        let mut add = |point: Vec2| {
            low = low.min(point);
            high = high.max(point);
        };
        for corner in [min, Vec2::new(min.x, max.y), max, Vec2::new(max.x, min.y)] {
            let local = self.local(corner);
            if (0.0..=self.length).contains(&local.x) && local.y.abs() <= self.half_thickness {
                add(corner);
            }
        }
        let corners = self.corners();
        for (start, end) in corners.into_iter().zip(corners.into_iter().cycle().skip(1)) {
            let delta = Vec2::new(end.x - start.x, end.y - start.y);
            let Some((x0, x1)) = super::slab_axis(start.x, delta.x, min.x, max.x) else {
                continue;
            };
            let Some((z0, z1)) = super::slab_axis(start.y, delta.y, min.y, max.y) else {
                continue;
            };
            let near = x0.max(z0).max(0.0);
            let far = x1.min(z1).min(1.0);
            if near <= far {
                add(start.lerp(end, near));
                add(start.lerp(end, far));
            }
        }
        low.cmple(high).all().then_some((low, high))
    }

    pub(crate) fn solid(self, bottom: f32, top: f32) -> WallAabb {
        self.with_envelope(bottom, top, self.corners())
    }

    fn with_envelope(self, bottom: f32, top: f32, authored: [Vec2; 4]) -> WallAabb {
        // Include both the exact authored endpoints and the slice-local
        // representation used for narrow-phase queries after preparation.
        let corners = self.corners().into_iter().chain(authored);
        let low = corners.clone().fold(self.start, Vec2::min);
        let high = corners.fold(self.start, Vec2::max);
        WallAabb {
            min_x: low.x.next_down(),
            max_x: high.x.next_up(),
            min_z: low.y.next_down(),
            max_z: high.y.next_up(),
            min_y: bottom,
            max_y: top,
            step_up: 0.0,
            oriented: Some(self),
        }
    }
}

impl DoorCollider {
    pub(super) const fn footprint(&self) -> UprightRect {
        UprightRect {
            start: Vec2::new(self.hinge_x, self.hinge_z),
            tangent: Vec2::new(self.dir_x, self.dir_z),
            length: self.width,
            half_thickness: self.thickness * 0.5,
        }
    }
}

impl WallAabb {
    pub(crate) fn segment(
        frame: crate::engine::level::WallFrame,
        slice: &crate::engine::level::SegmentSlice,
    ) -> Self {
        UprightRect {
            start: frame.point(slice.start, 0.0),
            tangent: frame.tangent,
            length: slice.end - slice.start,
            half_thickness: frame.half_thickness,
        }
        .with_envelope(slice.bottom, slice.top, slice.corners(frame))
    }

    /// Candidate centres on the expanded shape's faces for spawn recovery.
    /// The caller checks the complete body against all nearby solids.
    pub(crate) fn square_exits(&self, point: Vec2, radius: f32, mut visit: impl FnMut(Vec2)) {
        if let Some(rect) = self.oriented {
            let center = rect.center();
            let offset = Vec2::new(point.x - center.x, point.y - center.y);
            for (axis, extent) in square_axes(rect.half(), rect.tangent, radius) {
                for face in [-extent, extent] {
                    let distance = face - offset.dot(axis);
                    visit(Vec2::new(
                        axis.x.mul_add(distance, point.x),
                        axis.y.mul_add(distance, point.y),
                    ));
                }
            }
        } else {
            for x in [self.min_x - radius, self.max_x + radius] {
                visit(Vec2::new(x, point.y));
            }
            for z in [self.min_z - radius, self.max_z + radius] {
                visit(Vec2::new(point.x, z));
            }
        }
    }

    pub(crate) fn closest_point(&self, point: Vec2) -> Vec2 {
        self.oriented.map_or_else(
            || {
                Vec2::new(
                    point.x.clamp(self.min_x, self.max_x),
                    point.y.clamp(self.min_z, self.max_z),
                )
            },
            |rect| {
                let local = rect.local(point);
                rect.point(
                    local.x.clamp(0.0, rect.length),
                    local.y.clamp(-rect.half_thickness, rect.half_thickness),
                )
            },
        )
    }

    pub(crate) fn contains_strict(&self, x: f32, z: f32, margin: f32) -> bool {
        self.oriented.map_or(
            x > self.min_x + margin
                && x < self.max_x - margin
                && z > self.min_z + margin
                && z < self.max_z - margin,
            |rect| {
                let local = rect.local(Vec2::new(x, z));
                local.x > margin
                    && local.x < rect.length - margin
                    && local.y.abs() < rect.half_thickness - margin
            },
        )
    }

    pub(crate) const fn footprint(&self) -> UprightRect {
        if let Some(rect) = self.oriented {
            rect
        } else {
            UprightRect {
                start: Vec2::new(self.min_x, f32::midpoint(self.min_z, self.max_z)),
                tangent: Vec2::X,
                length: self.max_x - self.min_x,
                half_thickness: (self.max_z - self.min_z) * 0.5,
            }
        }
    }

    pub(crate) fn overlaps_box(&self, other: &Self) -> bool {
        self.min_y < other.max_y
            && self.max_y > other.min_y
            && self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_z < other.max_z
            && self.max_z > other.min_z
            && ((self.oriented.is_none() && other.oriented.is_none())
                || self.footprint().overlaps(other.footprint()))
    }

    pub(crate) fn overlaps_leaf(&self, leaf: &DoorCollider) -> bool {
        leaf.overlaps_body_y(self.min_y, self.max_y - self.min_y)
            && self.footprint().overlaps(leaf.footprint())
    }

    pub(crate) const fn local_point(&self, point: Vec3) -> Vec3 {
        if let Some(rect) = self.oriented {
            let local = rect.local(Vec2::new(point.x, point.z));
            Vec3::new(local.x, point.y, local.y)
        } else {
            point
        }
    }

    pub(crate) const fn local_bounds(&self) -> (Vec3, Vec3) {
        if let Some(rect) = self.oriented {
            (
                Vec3::new(0.0, self.min_y, -rect.half_thickness),
                Vec3::new(rect.length, self.max_y, rect.half_thickness),
            )
        } else {
            (
                Vec3::new(self.min_x, self.min_y, self.min_z),
                Vec3::new(self.max_x, self.max_y, self.max_z),
            )
        }
    }

    pub(crate) fn segment_intersects(&self, from: Vec3, to: Vec3) -> bool {
        let delta = Vec3::new(to.x - from.x, to.y - from.y, to.z - from.z);
        self.ray_entry(from, delta)
            .is_some_and(|entry| entry <= 1.0)
    }

    pub(crate) fn ray_entry(&self, origin: Vec3, direction: Vec3) -> Option<f32> {
        let (low, high) = self.local_bounds();
        let projected = self.oriented.map_or(direction, |rect| {
            let delta = rect.project(Vec2::new(direction.x, direction.z));
            Vec3::new(delta.x, direction.y, delta.y)
        });
        super::ray_aabb_entry(
            self.local_point(origin),
            projected,
            low.to_array(),
            high.to_array(),
        )
    }
}
