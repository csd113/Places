//! Exact model-origin samples for session-owned authored rigid props.

use super::{
    BodyMotion, ItemPose, ItemWorld, Runtime, model_shape, pose, query_filter, shape_contact,
    validated_item_pose,
};
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::level::{LevelSurfaces, PropDef};
use crate::engine::physics::world::{add, point, scaled, vector};
use crate::engine::props::model_collision::StockBox;
use glam::{Quat, Vec3};
use rapier3d::parry::bounding_volume::{Aabb, BoundingVolume};
use rapier3d::parry::query::{NonlinearRigidMotion, cast_shapes_nonlinear};
use rapier3d::prelude::{Pose, Ray, RigidBodyType, Shape, SharedShape, Vector};
use serde::{Deserialize, Serialize};

const CONTACT_TOLERANCE: f32 = 0.006;

#[cfg(test)]
#[path = "../../tests/shared_body_sweep.rs"]
mod tests;

/// Authored pickup collider without a simulation or a resident native world.
pub struct SharedPickupShape {
    shape: SharedShape,
    sweep_core: SharedShape,
    center: Vec3,
    radius: f32,
    pub(crate) fits_pickup: bool,
}

impl SharedPickupShape {
    pub(crate) fn new(
        profile: &crate::engine::physics::PhysicsDef,
        bounds: (Vec3, Vec3),
        scale: f32,
    ) -> Result<Self, String> {
        let (shape, center, radius) = model_shape(profile, bounds, scale)?;
        Self::from_shape(shape, center, radius)
    }

    fn from_shape(shape: SharedShape, center: Vec3, radius: f32) -> Result<Self, String> {
        let fits_pickup = crate::engine::physics::HOLD_DISTANCE.max(radius + 0.45) + radius
            <= crate::engine::physics::PICKUP_REACH;
        let sweep_core = contact_core(&shape)?;
        Ok(Self {
            shape,
            sweep_core,
            center,
            radius,
            fits_pickup,
        })
    }

    fn body_pose(&self, body: SharedBody) -> Pose {
        let rotation = Quat::from_array(body.rotation).normalize();
        pose(
            add(
                Vec3::from_array(body.position),
                rotation.mul_vec3(self.center),
            ),
            rotation,
        )
    }

    pub(crate) fn ray_entry(
        &self,
        target: SharedBody,
        eye: Vec3,
        direction: Vec3,
        reach: f32,
    ) -> Option<f32> {
        let position = Vec3::from_array(target.position);
        let rotation = Quat::from_array(target.rotation);
        let center = add(position, rotation.mul_vec3(self.center));
        let offset = Vec3::new(eye.x - center.x, eye.y - center.y, eye.z - center.z);
        let inverse = rotation.conjugate();
        let local = Ray::new(
            vector(inverse.mul_vec3(offset)),
            vector(inverse.mul_vec3(direction)),
        );
        self.shape.cast_local_ray(&local, reach, true)
    }

    pub(crate) fn sweep(&self, from: SharedBody, to: SharedBody) -> SharedPickupSweep<'_> {
        let start = Vec3::from_array(from.position);
        let end = Vec3::from_array(to.position);
        let start_turn = Quat::from_array(from.rotation).normalize();
        let end_turn = Quat::from_array(to.rotation).normalize();
        let turn = end_turn.mul_quat(start_turn.conjugate());
        let shortest = if turn.w < 0.0 {
            Quat::from_xyzw(-turn.x, -turn.y, -turn.z, -turn.w)
        } else {
            turn
        };
        let motion = NonlinearRigidMotion::new(
            pose(add(start, start_turn.mul_vec3(self.center)), start_turn),
            vector(Vec3::new(-self.center.x, -self.center.y, -self.center.z)),
            vector(Vec3::new(end.x - start.x, end.y - start.y, end.z - start.z)),
            vector(shortest.to_scaled_axis()),
        );
        SharedPickupSweep {
            shape: self,
            motion,
            start,
            end,
        }
    }
}

// Shrink the moving shape by at most the solver tolerance about its own
// origin. Actual endpoints are also checked with the full authored collider.
fn contact_core(shape: &SharedShape) -> Result<SharedShape, String> {
    let bounds = shape.compute_local_aabb();
    let extent = bounds
        .maxs
        .abs()
        .max(bounds.mins.abs())
        .max(Vector::splat(0.001));
    let largest = extent.max_element();
    let scale = 1.0 - (CONTACT_TOLERANCE / largest).min(0.10);
    shape
        .scale_dyn(Vector::splat(scale), 8)
        .map(|core| SharedShape(std::sync::Arc::from(core)))
        .ok_or_else(|| "Could not prepare the shared pickup contact volume".into())
}

pub struct SharedPickupSweep<'a> {
    shape: &'a SharedPickupShape,
    motion: NonlinearRigidMotion,
    start: Vec3,
    end: Vec3,
}

impl SharedPickupSweep<'_> {
    pub(crate) fn radius(&self) -> f32 {
        self.shape.radius + self.shape.center.length()
    }

    pub(crate) fn clears_wall(&self, wall: &WallAabb) -> bool {
        let half = Vec3::new(
            (wall.max_x - wall.min_x) * 0.5,
            (wall.max_y - wall.min_y) * 0.5,
            (wall.max_z - wall.min_z) * 0.5,
        );
        if half.min_element() <= 0.0 {
            return false;
        }
        if wall.max_y < self.start.y.min(self.end.y) - self.radius()
            || wall.min_y > self.start.y.max(self.end.y) + self.radius()
        {
            return true;
        }
        let center = Vec3::new(
            wall.min_x + half.x,
            wall.min_y + half.y,
            wall.min_z + half.z,
        );
        self.clears(
            pose(center, Quat::IDENTITY),
            SharedShape::cuboid(half.x, half.y, half.z).as_ref(),
        )
    }

    pub(crate) fn clears_door(&self, door: &DoorCollider) -> bool {
        let shape = SharedShape::cuboid(door.width * 0.5, door.height * 0.5, door.thickness * 0.5);
        self.clears(super::door_pose(door), shape.as_ref())
    }

    pub(crate) fn clears_fixed(&self, fixed: &SharedFixedShape) -> bool {
        self.clears(fixed.pose, fixed.shape.as_ref())
    }

    pub(crate) fn clears_item(&self, shape: &SharedPickupShape, body: SharedBody) -> bool {
        self.clears(shape.body_pose(body), shape.shape.as_ref())
    }

    fn bounds(&self) -> Aabb {
        let radius = self.radius();
        let min = super::subtract(self.start.min(self.end), Vec3::splat(radius));
        let max = add(self.start.max(self.end), Vec3::splat(radius));
        Aabb::new(vector(min), vector(max))
    }

    fn clears(&self, obstacle: Pose, shape: &dyn Shape) -> bool {
        let sweep = self.bounds();
        let fixed = shape.compute_aabb(&obstacle);
        if !sweep.intersects(&fixed) {
            return true;
        }
        let contacts_clear = [0.0_f32, 1.0_f32].into_iter().all(|time| {
            shape_contact(
                &self.motion.position_at_time(time),
                self.shape.shape.as_ref(),
                &obstacle,
                shape,
                0.0,
            )
            .is_ok_and(|contact| contact.is_none_or(|point| point.dist >= -CONTACT_TOLERANCE))
        });
        contacts_clear
            && cast_shapes_nonlinear(
                &self.motion,
                self.shape.sweep_core.as_ref(),
                &NonlinearRigidMotion::constant_position(obstacle),
                shape,
                0.0,
                1.0,
                true,
            )
            .is_ok_and(|hit| hit.is_none())
    }
}

/// Exact authored fixed physics collider for a detached member.
pub struct SharedFixedShape {
    pub(super) shape: SharedShape,
    pub(super) pose: Pose,
}

impl SharedFixedShape {
    pub(crate) fn from_stock(
        prop: &PropDef,
        boxes: &[StockBox],
        surfaces: &LevelSurfaces<'_>,
    ) -> Self {
        let floor = surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
        let origin = prop.placement_matrix(floor).transform_point3(Vec3::ZERO);
        let parts = boxes
            .iter()
            .map(|part| {
                let offset = scaled(part.center, prop.scale);
                let half = scaled(part.half, prop.scale);
                (
                    pose(offset, part.rotation()),
                    SharedShape::cuboid(half.x, half.y, half.z),
                )
            })
            .collect();
        Self {
            shape: SharedShape::compound(parts),
            pose: pose(origin, prop.orientation()),
        }
    }

    pub(crate) fn new(
        profile: &crate::engine::physics::PhysicsDef,
        bounds: (Vec3, Vec3),
        scale: f32,
        body: SharedBody,
    ) -> Result<Self, String> {
        let (shape, center, _) = model_shape(profile, bounds, scale)?;
        let rotation = Quat::from_array(body.rotation);
        Ok(Self {
            shape,
            pose: pose(
                add(Vec3::from_array(body.position), rotation.mul_vec3(center)),
                rotation,
            ),
        })
    }

    pub(crate) fn ray_entry(&self, eye: Vec3, direction: Vec3, reach: f32) -> Option<f32> {
        self.shape.cast_ray(
            &self.pose,
            &Ray::new(vector(eye), vector(direction)),
            reach,
            true,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SharedBody {
    pub(crate) position: [f32; 3],
    pub(crate) rotation: [f32; 4],
    pub(crate) linear: [f32; 3],
    pub(crate) angular: [f32; 3],
    pub(crate) resting: bool,
}

impl SharedBody {
    pub(crate) const fn placed(position: Vec3, rotation: Quat) -> Self {
        Self {
            position: position.to_array(),
            rotation: rotation.to_array(),
            linear: [0.0; 3],
            angular: [0.0; 3],
            resting: true,
        }
    }

    pub(crate) fn valid(self) -> bool {
        self.position
            .into_iter()
            .all(|value| value.abs() <= 100_000.0)
            && Quat::from_array(self.rotation).is_normalized()
            && [self.linear, self.angular]
                .into_iter()
                .all(|velocity| Vec3::from_array(velocity).length_squared() <= 400.0)
    }

    pub(crate) const fn at_rest(mut self) -> Self {
        self.linear = [0.0; 3];
        self.angular = [0.0; 3];
        self.resting = true;
        self
    }
}

impl ItemWorld {
    /// Tests the complete proposed path against the current solver geometry,
    /// including live doors, bodies and the native player proxy.
    pub(crate) fn shared_motion_clear(
        &mut self,
        key: u64,
        from: SharedBody,
        to: SharedBody,
    ) -> bool {
        if !from.valid() || !to.valid() {
            return false;
        }
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        runtime.refresh_queries();
        let Some(entry) = runtime.entries.get(&key) else {
            return false;
        };
        let Ok(shape) =
            SharedPickupShape::from_shape(entry.shape.clone(), entry.center, entry.radius)
        else {
            return false;
        };
        let motion = shape.sweep(from, to);
        let filter = query_filter().exclude_collider(entry.collider);
        runtime
            .world
            .intersect_aabb_conservative(motion.bounds(), filter)
            .all(|(_, collider)| motion.clears(*collider.position(), collider.shape()))
    }

    /// Test a proposed solver handoff before replacing the live collider pose.
    pub(crate) fn shared_body_clear(&mut self, key: u64, state: SharedBody) -> bool {
        if !state.valid() {
            return false;
        }
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        runtime.refresh_queries();
        let Some(entry) = runtime.entries.get(&key) else {
            return false;
        };
        let rotation = Quat::from_array(state.rotation);
        let target = pose(
            add(
                Vec3::from_array(state.position),
                rotation.mul_vec3(entry.center),
            ),
            rotation,
        );
        runtime.shared_pose_clear(entry, target)
    }

    /// Ownership can return even if contact temporarily blocks activation.
    /// Keep the last committed pose safely stationary until the solver can
    /// admit a dynamic body there, including after multiplayer is closed.
    pub(crate) fn restore_shared_release(&mut self, key: u64, state: SharedBody) -> bool {
        if self.shared_body_clear(key, state) {
            return self.apply_shared_body(key, state, false);
        }
        let applied = self.apply_shared_body(key, state.at_rest(), true);
        if applied {
            self.clear_shared_replica(key);
            if let Some(runtime) = &mut self.runtime {
                let _inserted = runtime.shared_releases.insert(key);
            }
        }
        applied
    }

    /// Advances the render-only pose of every remote-held kinematic prop.
    /// Authority, collision and the solver remain at the latest received pose.
    pub(crate) fn smooth_remote_visuals(&mut self, delta: f32) {
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        let step = if delta.is_finite() {
            delta.clamp(0.0, 0.1)
        } else {
            0.0
        };
        if step <= 0.0 {
            return;
        }
        let weight = 1.0 - (-step / 0.045).exp();
        for entry in runtime.entries.values_mut() {
            let Some(target) = entry.replica_target else {
                continue;
            };
            let Some(mut visual) = entry.replica_render else {
                continue;
            };
            if visual.position.distance_squared(target.position) > 4.0 {
                entry.replica_render = Some(target);
                continue;
            }
            visual = visual.interpolate(target, weight, entry.interpolation_center);
            entry.replica_render = Some(visual);
        }
    }

    /// Clears only the visual smoothing state; the solver/collider pose stays
    /// at its last authoritative value.
    pub(crate) fn clear_shared_replica(&mut self, key: u64) {
        if let Some(entry) = self
            .runtime
            .as_mut()
            .and_then(|runtime| runtime.entries.get_mut(&key))
        {
            entry.replica_render = None;
            entry.replica_target = None;
        }
    }
    pub(crate) fn sample_shared_body(&self, key: u64) -> Option<SharedBody> {
        let runtime = self.runtime.as_ref()?;
        let entry = runtime.entries.get(&key)?;
        let body = runtime.world.bodies.get(entry.body)?;
        if !entry.authored || !entry.allows_player_pickup() || entry.recovery.suspended {
            return None;
        }
        let model = if entry.dormant {
            entry.dormant_pose
        } else {
            entry.current
        };
        let mut sample = SharedBody::placed(model.position, model.rotation);
        if !entry.dormant && !body.is_sleeping() && !runtime.shared_releases.contains(&key) {
            sample.resting = false;
            sample.linear = point(body.linvel()).clamp_length_max(19.9).to_array();
            sample.angular = point(body.angvel()).clamp_length_max(19.9).to_array();
        }
        sample.valid().then_some(sample)
    }

    /// Transfers a committed body to the local solver or installs its kinematic
    /// replica. The only addressable bodies are authored pickup props.
    pub(crate) fn apply_shared_body(&mut self, key: u64, state: SharedBody, replica: bool) -> bool {
        if !state.valid() || self.held() == Some(key) {
            return false;
        }
        let Some(target) = validated_item_pose(
            ItemPose {
                position: Vec3::from_array(state.position),
                rotation: Quat::from_array(state.rotation),
            },
            1.0e-10,
        ) else {
            return false;
        };
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        let Some(entry) = runtime.entries.get(&key) else {
            return false;
        };
        if !entry.authored
            || !entry.allows_player_pickup()
            || entry.motion != BodyMotion::Dynamic
            || entry.recovery.suspended
        {
            return false;
        }
        let handle = entry.body;
        if !runtime.activate_key(key) {
            return false;
        }
        let _released = runtime.shared_releases.remove(&key);
        let Some(model) = runtime.entries.get_mut(&key) else {
            return false;
        };
        if replica {
            let snap = model
                .replica_render
                .is_none_or(|visual| visual.position.distance_squared(target.position) > 4.0);
            if snap {
                model.replica_render = Some(target);
            }
            model.replica_target = Some(target);
        } else {
            model.replica_render = None;
            model.replica_target = None;
        }
        let Some(body) = runtime.world.bodies.get_mut(handle) else {
            return false;
        };
        let rigid_pose = pose(
            add(target.position, target.rotation.mul_vec3(model.center)),
            target.rotation,
        );
        let kind = if replica {
            RigidBodyType::KinematicPositionBased
        } else {
            RigidBodyType::Dynamic
        };
        body.set_body_type(kind, true);
        body.set_position(rigid_pose, true);
        if replica {
            body.set_next_kinematic_position(rigid_pose);
        }
        body.set_linvel(
            if replica {
                Vector::ZERO
            } else {
                vector(Vec3::from_array(state.linear))
            },
            true,
        );
        body.set_angvel(
            if replica {
                Vector::ZERO
            } else {
                vector(Vec3::from_array(state.angular))
            },
            true,
        );
        if !replica && state.resting {
            body.sleep();
        }
        model.previous = target;
        model.current = target;
        model.solver_pose = Some(rigid_pose);
        runtime.refresh_queries();
        true
    }
}

impl Runtime {
    fn shared_pose_clear(&self, entry: &super::BodyEntry, target: Pose) -> bool {
        let filter = query_filter().exclude_collider(entry.collider);
        self.world
            .intersect_shape(target, entry.shape.as_ref(), filter)
            .all(|(_, other)| {
                shape_contact(
                    &target,
                    entry.shape.as_ref(),
                    other.position(),
                    other.shape(),
                    0.0,
                )
                .is_ok_and(|contact| contact.is_none_or(|point| point.dist >= -CONTACT_TOLERANCE))
            })
    }

    pub(super) fn resume_shared_releases(&mut self) {
        if self.shared_releases.is_empty() {
            return;
        }
        let candidates: Vec<_> = self.shared_releases.iter().copied().collect();
        for key in candidates {
            if self.held.as_ref().is_some_and(|held| held.key == key) {
                let _removed = self.shared_releases.remove(&key);
                continue;
            }
            let Some(entry) = self.entries.get(&key) else {
                let _removed = self.shared_releases.remove(&key);
                continue;
            };
            let handle = entry.body;
            if self
                .world
                .bodies
                .get(handle)
                .is_some_and(|body| self.shared_pose_clear(entry, *body.position()))
                && let Some(body) = self.world.bodies.get_mut(handle)
            {
                body.set_body_type(RigidBodyType::Dynamic, true);
                body.sleep();
                let _removed = self.shared_releases.remove(&key);
            }
        }
    }
}
