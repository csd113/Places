//! Fixed-capacity trigger paths retain reversals between solver intervals.

use glam::{Quat, Vec3};
use rapier3d::parry::bounding_volume::Aabb;
use rapier3d::prelude::SharedShape;

use super::collision::{add, point, pose, subtract};
use super::world::ItemPose;

/// Frame start, twelve fixed solver intervals and a possible final carry pose.
pub(super) const MAX_TRIGGER_PATH_POINTS: usize = 14;

/// Current physics observation, independent of whether a trigger needs a sweep.
#[derive(Debug, Clone, Copy)]
pub struct ItemPhysicalBody {
    pub key: u64,
    pub release: Option<super::ReleaseIdentity>,
    pub current_bounds: crate::engine::collision::WallAabb,
    /// The published transform position (the rigid origin during a turn).
    pub current: Vec3,
    /// The authored model origin, independent of the trigger sweep basis.
    pub model_origin: Vec3,
    pub rotation: Quat,
    /// Actual shape AABB centre, including for an off-centre rotating shape.
    pub centre: Vec3,
    /// Fixed-orientation bodies retain their actual world AABB half extents.
    /// Turning bodies use the shape's enclosing sphere around its rigid origin,
    /// covering every intermediate orientation, including off-centre compounds.
    pub half_extents: Vec3,
    pub held: bool,
    /// True only for a sleeping dynamic solver body, never a dormant item.
    pub sleeping: bool,
    pub up_y: f32,
}

/// Frame-swept collision bounds for item trigger checks, without allocation.
#[derive(Debug, Clone, Copy)]
pub struct ItemTriggerBody {
    pub physical: ItemPhysicalBody,
    pub previous: Vec3,
    path: [Vec3; MAX_TRIGGER_PATH_POINTS],
    centre_path: [Vec3; MAX_TRIGGER_PATH_POINTS],
    times: [f64; MAX_TRIGGER_PATH_POINTS],
    path_len: u8,
}

impl ItemTriggerBody {
    /// Ordered frame start, solved substep positions and final carried position.
    /// Every segment must be sampled: endpoints alone can hide a bounce.
    #[must_use]
    pub fn path(&self) -> &[Vec3] {
        self.path
            .get(..usize::from(self.path_len))
            .unwrap_or_default()
    }

    /// Frame fractions of the fixed solver ticks shared by both paths.
    #[must_use]
    pub fn path_times(&self) -> &[f64] {
        self.times
            .get(..usize::from(self.path_len))
            .unwrap_or_default()
    }

    /// Actual shape AABB centres, without the rotation-safe overlap envelope.
    #[must_use]
    pub fn centre_path(&self) -> &[Vec3] {
        self.centre_path
            .get(..usize::from(self.path_len))
            .unwrap_or_default()
    }
}

pub(super) struct TriggerPath {
    origins: [Vec3; MAX_TRIGGER_PATH_POINTS],
    centres: [Vec3; MAX_TRIGGER_PATH_POINTS],
    times: [f64; MAX_TRIGGER_PATH_POINTS],
    len: u8,
    rotation: Quat,
    sample: Option<ShapeSample>,
    rotated: bool,
}

/// Geometry only. The current frame's path, rotation envelope, occupancy and
/// body flags still have to be published even when this sample can be reused.
#[derive(Clone, Copy)]
struct ShapeSample {
    model_pose: ItemPose,
    origin: Vec3,
    centre: Vec3,
    bounds: Aabb,
}

impl ShapeSample {
    fn new(model_pose: ItemPose, center: Vec3, shape: &SharedShape) -> Self {
        let origin = add(model_pose.position, model_pose.rotation.mul_vec3(center));
        let bounds = shape.compute_aabb(&pose(origin, model_pose.rotation));
        Self {
            model_pose,
            origin,
            centre: point(bounds.center()),
            bounds,
        }
    }
}

impl TriggerPath {
    pub fn new(initial: ItemPose, center: Vec3, shape: &SharedShape, capture: bool) -> Self {
        let mut path = Self {
            origins: [Vec3::ZERO; MAX_TRIGGER_PATH_POINTS],
            centres: [Vec3::ZERO; MAX_TRIGGER_PATH_POINTS],
            times: [0.0_f64; MAX_TRIGGER_PATH_POINTS],
            len: 0,
            rotation: initial.rotation,
            sample: None,
            rotated: false,
        };
        path.reset(initial, center, shape, capture);
        path
    }

    pub fn reset(&mut self, initial: ItemPose, center: Vec3, shape: &SharedShape, capture: bool) {
        self.rotation = initial.rotation;
        self.rotated = false;
        self.len = 0;
        if capture {
            self.record(initial, center, shape, 0.0);
        }
    }

    fn sample(&mut self, current: ItemPose, center: Vec3, shape: &SharedShape) -> ShapeSample {
        if let Some(previous) = self.sample
            && previous.model_pose == current
        {
            return previous;
        }
        let sample = ShapeSample::new(current, center, shape);
        self.sample = Some(sample);
        sample
    }

    pub fn record_rotation(&mut self, rotation: Quat) {
        self.rotated |= rotation != self.rotation;
    }

    pub fn record(&mut self, current: ItemPose, center: Vec3, shape: &SharedShape, time: f32) {
        let index = usize::from(self.len);
        let sample = self.sample(current, center, shape);
        if let Some(((origin_slot, centre_slot), time_slot)) = self
            .origins
            .get_mut(index)
            .zip(self.centres.get_mut(index))
            .zip(self.times.get_mut(index))
        {
            *origin_slot = sample.origin;
            *centre_slot = sample.centre;
            *time_slot = f64::from(time);
            self.record_rotation(current.rotation);
            self.len = self.len.saturating_add(1);
        }
    }

    pub fn current_bounds(
        &mut self,
        current: ItemPose,
        center: Vec3,
        shape: &SharedShape,
        radius: f32,
    ) -> TriggerBounds {
        // Without sweep capture, only observers sample the final pose. The
        // same core bounds also supply the unrotated swept envelope.
        let ShapeSample {
            model_pose: _,
            origin,
            centre,
            bounds,
        } = self.sample(current, center, shape);
        let rotated = self.rotated || current.rotation != self.rotation;
        TriggerBounds {
            origin,
            centre,
            offset: (!rotated).then(|| subtract(centre, origin)),
            half_extents: if rotated {
                Vec3::splat(radius)
            } else {
                point(bounds.half_extents())
            },
            current_bounds: crate::engine::collision::WallAabb::with_y(
                bounds.mins.x,
                bounds.mins.y,
                bounds.mins.z,
                bounds.maxs.x - bounds.mins.x,
                bounds.maxs.y - bounds.mins.y,
                bounds.maxs.z - bounds.mins.z,
            ),
        }
    }

    pub fn snapshot(
        &self,
        mut physical: ItemPhysicalBody,
        bounds: TriggerBounds,
    ) -> ItemTriggerBody {
        let TriggerBounds {
            origin,
            centre,
            offset: centre_offset,
            half_extents: _,
            current_bounds: _,
        } = bounds;
        let mut path = self.origins;
        let mut centre_path = self.centres;
        let mut times = self.times;
        let mut path_len = self.len;
        let last_index = usize::from(path_len.saturating_sub(1));
        if (path_len == 0
            || (path_len > 1 && times.get(last_index).is_some_and(|time| *time < 1.0_f64))
            || path
                .get(last_index)
                .is_some_and(|previous| *previous != origin)
            || centre_path
                .get(last_index)
                .is_some_and(|previous| *previous != centre))
            && let Some((origin_destination, time_destination)) = path
                .get_mut(usize::from(path_len))
                .zip(times.get_mut(usize::from(path_len)))
        {
            *time_destination = 1.0_f64;
            *origin_destination = origin;
            if let Some(centre_destination) = centre_path.get_mut(usize::from(path_len)) {
                *centre_destination = centre;
            }
            path_len = path_len.saturating_add(1);
        }
        if let Some(offset) = centre_offset {
            for path_point in path.get_mut(..usize::from(path_len)).unwrap_or_default() {
                *path_point = add(*path_point, offset);
            }
        }
        let last = usize::from(path_len.saturating_sub(1));
        physical.current = path.get(last).copied().unwrap_or(physical.current);
        physical.centre = centre_path.get(last).copied().unwrap_or(physical.centre);
        ItemTriggerBody {
            previous: path.first().copied().unwrap_or(physical.current),
            physical,
            path,
            centre_path,
            times,
            path_len,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct TriggerBounds {
    origin: Vec3,
    centre: Vec3,
    offset: Option<Vec3>,
    half_extents: Vec3,
    current_bounds: crate::engine::collision::WallAabb,
}

impl TriggerBounds {
    pub fn physical(self, key: u64, pose: ItemPose) -> ItemPhysicalBody {
        let rotation = pose.rotation;
        ItemPhysicalBody {
            key,
            release: None,
            current_bounds: self.current_bounds,
            // Match the existing endpoint arithmetic, including its rounding.
            current: self
                .offset
                .map_or(self.origin, |offset| add(self.origin, offset)),
            centre: self.centre,
            model_origin: pose.position,
            rotation,
            half_extents: self.half_extents,
            held: false,
            sleeping: false,
            up_y: rotation.mul_vec3(Vec3::Y).y,
        }
    }
}
