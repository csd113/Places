//! Articulated skeletal ownership in the ordinary item solver, never a second world.

use glam::{Mat4, Quat, Vec3};
use rapier3d::prelude::{
    GenericJointBuilder, Group, InteractionGroups, InteractionTestMode, JointAxesMask, JointAxis,
    RigidBodyBuilder, RigidBodyHandle, SpringCoefficients,
};
use serde::Serialize;
use std::ops::Mul;

use super::collision::{add, point, pose, quaternion, scaled, subtract, vector};
use super::world::{ItemWorld, PLAYER_LOCOMOTION_GROUP, Runtime};
use crate::engine::gltf::PropSkin;

#[path = "ragdoll_profile.rs"]
mod profile;
use profile::Profile;
pub(crate) use profile::has_character_profile;

// Bits 0..6 remain reserved for ordinary scenery/items. One distinct bit per
// articulated body excludes self-collision while retaining corpse collisions.
// Twenty zombies, five companions and the player must coexist until explicit clear.
pub const MAX_RAGDOLLS: usize = 26;

/// Immutable current/previous displayed poses; captured only at handoff.
pub struct RagdollInput<'a> {
    pub skin: &'a PropSkin,
    pub globals: &'a [Mat4],
    pub previous: &'a [Mat4],
    pub placement: Mat4,
    pub previous_placement: Mat4,
    pub delta: f32,
}

pub(super) struct BoneBody {
    node: usize,
    pub body: RigidBodyHandle,
    previous: Mat4,
    current: Mat4,
    scale: Vec3,
}

pub(super) struct Ragdoll {
    pub bodies: Vec<BoneBody>,
    slot: u32,
    parents: Vec<Option<usize>>,
    moving: bool,
    bounds: crate::engine::spatial::Aabb,
    locals: Vec<Mat4>,
    order: Vec<usize>,
    placement_inverse: Mat4,
}

#[derive(Serialize)]
pub struct RagdollSnapshot {
    pub id: String,
    pub bodies: usize,
    pub joints: usize,
    pub sleeping: usize,
    pub max_anchor_error_m: f32,
    pub max_speed_mps: f32,
    pub max_angular_speed_rps: f32,
    pub min_quiet_seconds: f32,
    pub max_penetration_m: f32,
    pub world_positions: Vec<[f32; 3]>,
}

fn validate_pose(input: &RagdollInput<'_>, velocity: Vec3) -> Result<Vec3, String> {
    if input.globals.len() != input.skin.nodes.len()
        || input.previous.len() != input.globals.len()
        || !velocity.is_finite()
        || velocity.length() > 15.0
        || !input.placement.is_finite()
        || !input.previous_placement.is_finite()
        || input.previous_placement.determinant() <= 1.0e-8
        || !input.delta.is_finite()
        || input.placement.w_axis.truncate().abs().max_element() > 100_000.0
        || input
            .globals
            .iter()
            .chain(input.previous)
            .any(|matrix| !matrix.is_finite() || matrix.determinant() <= 1.0e-8)
    {
        return Err("ragdoll needs finite, invertible poses and a velocity at most 15 m/s".into());
    }
    let (scale, _, _) = input.placement.to_scale_rotation_translation();
    if !scale.is_finite()
        || !(0.25..=3.0).contains(&scale.x)
        || subtract(scale, Vec3::splat(scale.x)).abs().max_element() > 0.001
    {
        return Err("ragdoll requires a positive uniform placement scale in 0.25..=3".into());
    }
    if input
        .skin
        .mesh_node
        .and_then(|node| input.globals.get(usize::from(node)))
        .is_some_and(|mesh| !mesh.abs_diff_eq(Mat4::IDENTITY, 0.001))
    {
        return Err("ragdoll profile requires an identity skinned mesh transform".into());
    }
    for matrix in input.globals.iter().chain(input.previous) {
        let (bone_scale, bone_rotation, bone_position) = matrix.to_scale_rotation_translation();
        if !Mat4::from_scale_rotation_translation(bone_scale, bone_rotation, bone_position)
            .abs_diff_eq(*matrix, 0.001)
            || bone_position.abs().max_element() > 1_024.0
        {
            return Err("ragdoll does not support sheared or out-of-range bones".into());
        }
    }
    Ok(scale)
}

struct BodyPose {
    model: Mat4,
    current: Mat4,
    previous: Mat4,
}

fn displayed_bodies(input: &RagdollInput<'_>, profile: &Profile) -> Result<Vec<BodyPose>, String> {
    profile
        .segments
        .iter()
        .map(|segment| {
            let global = input
                .globals
                .get(segment.node)
                .ok_or("missing displayed bone")?;
            let previous = input
                .previous
                .get(segment.node)
                .ok_or("missing previous bone")?;
            Ok(BodyPose {
                model: *global,
                current: input.placement.mul_mat4(global),
                previous: input.previous_placement.mul_mat4(previous),
            })
        })
        .collect()
}

fn install_bodies(
    runtime: &mut Runtime,
    delta: f32,
    poses: &[BodyPose],
    profile: &Profile,
    scale: Vec3,
    groups: InteractionGroups,
    velocity: Vec3,
) -> Vec<BoneBody> {
    let mut bodies: Vec<BoneBody> = Vec::with_capacity(profile.segments.len());
    let inverse_delta = if (0.000_01..=0.1).contains(&delta) {
        delta.recip()
    } else {
        0.0
    };
    let contact_scale = (profile.contact_scale * scale.x).clamp(0.05, 1.0);
    // Preserve the mannequin's established solver response. Fitted profiles
    // can put several long limbs on a single pivot, especially the triped.
    let (linear_drag, angular_drag) = if profile.mannequin {
        (0.35, 2.0)
    } else {
        (0.85, 6.0)
    };
    for (segment, entry) in profile.segments.iter().zip(poses) {
        let world = entry.current;
        let previous = entry.previous;
        let (bone_scale, rotation, position) = world.to_scale_rotation_translation();
        let (_, previous_rotation, previous_position) = previous.to_scale_rotation_translation();
        let linear = add(
            scaled(subtract(position, previous_position), inverse_delta).clamp_length_max(5.0),
            velocity,
        );
        let angular = scaled(
            rotation
                .mul_quat(previous_rotation.conjugate())
                .to_scaled_axis(),
            inverse_delta,
        );
        let collider = profile.collider(segment, bone_scale, scale.x);
        let (body, _) = runtime.world.insert(
            RigidBodyBuilder::dynamic()
                .pose(pose(position, rotation))
                .linvel(vector(linear))
                .angvel(vector(angular.clamp_length_max(12.0)))
                .linear_damping(linear_drag)
                // Tiny capsules need proportional padding and stronger
                // angular drag to dissipate repeated contact corrections.
                .angular_damping((angular_drag / contact_scale).min(12.0))
                .ccd_enabled(true)
                .additional_solver_iterations(8)
                .can_sleep(true),
            collider
                .friction(0.65)
                .restitution(0.0)
                .contact_skin(0.001 * contact_scale)
                .collision_groups(groups),
        );
        if let Some(installed) = runtime.world.bodies.get_mut(body) {
            // Ignore sub-centimetre contact corrections after a full quiet second;
            // ordinary Rapier contacts still wake the whole articulated island.
            let activation = installed.activation_mut();
            activation.normalized_linear_threshold = 0.10;
            activation.time_until_sleep = 1.0;
        }
        bodies.push(BoneBody {
            node: segment.node,
            body,
            previous: world,
            current: world,
            scale: bone_scale,
        });
    }
    bodies
}

fn install_joints(
    runtime: &mut Runtime,
    profile: &Profile,
    scale: Vec3,
    poses: &[BodyPose],
    bodies: &[BoneBody],
) {
    for ((segment, child), child_pose) in profile.segments.iter().zip(bodies).zip(poses) {
        let Some(parent_slot) = segment.parent else {
            continue;
        };
        let (Some(parent), Some(parent_pose)) = (bodies.get(parent_slot), poses.get(parent_slot))
        else {
            continue;
        };
        // Use the displayed translations to avoid snapping on entry. Rest frames
        // set anatomical axes. Only expand a limit when the entry pose already exceeds it.
        let anchor = parent_pose.model.inverse().mul_mat4(&child_pose.model);
        let (_, current_rotation, local_anchor) = anchor.to_scale_rotation_translation();
        let anchor_scale = if profile.mannequin {
            Vec3::splat(scale.x)
        } else {
            let (parent_scale, _, _) = parent_pose.model.to_scale_rotation_translation();
            parent_scale.mul(scale)
        };
        let frame_position = local_anchor.mul(anchor_scale);
        let frame_rotation = segment.rest_rotation;
        let relative = frame_rotation.conjugate().mul_quat(current_rotation);
        let initial_angles = relative.to_scaled_axis().to_array();
        let mut joint = GenericJointBuilder::new(JointAxesMask::LOCKED_SPHERICAL_AXES)
            .local_frame1(pose(frame_position, frame_rotation))
            .local_frame2(pose(Vec3::ZERO, Quat::IDENTITY))
            .contacts_enabled(false)
            // Damped compliance stops limit rows feeding repeated contact corrections.
            .softness(SpringCoefficients::new(120.0, 4.0));
        for ((axis, [min, max]), angle) in [JointAxis::AngX, JointAxis::AngY, JointAxis::AngZ]
            .into_iter()
            .zip(segment.limits)
            .zip(initial_angles)
        {
            joint = joint.limits(axis, [min.min(angle - 0.05), max.max(angle + 0.05)]);
            if !profile.mannequin {
                // Dampen relative rotation at fitted joints without pulling
                // limbs toward a target pose or forcing the body to sleep.
                joint = joint.motor_velocity(axis, 0.0, 32.0);
            }
        }
        let _joint = runtime
            .world
            .insert_impulse_joint(parent.body, child.body, joint);
    }
}

impl ItemWorld {
    /// Strikes the nearest articulated collider within an already occluded ray.
    /// Bone bodies never enter the ordinary pickup registry. The impulse acts
    /// at the actual surface, so joints transfer both translation and rotation.
    pub fn strike_ragdoll(&mut self, eye: Vec3, direction: Vec3, reach: f32) -> Option<String> {
        if !eye.is_finite() || !reach.is_finite() || !(0.0..=4.0).contains(&reach) {
            return None;
        }
        let aim = direction
            .try_normalize()
            .filter(|value| value.is_finite())?;
        let runtime = self.runtime.as_mut()?;
        let articulated = |_, collider: &rapier3d::prelude::Collider| {
            collider.is_enabled()
                && collider.parent().is_some_and(|parent| {
                    runtime
                        .ragdolls
                        .values()
                        .any(|ragdoll| ragdoll.bodies.iter().any(|bone| bone.body == parent))
                })
        };
        let ray = rapier3d::prelude::Ray::new(vector(eye), vector(aim));
        let (collider, distance) = runtime.world.cast_ray(
            &ray,
            reach,
            true,
            super::collision::query_filter().predicate(&articulated),
        )?;
        let handle = runtime.world.colliders.get(collider)?.parent()?;
        let id = runtime.ragdolls.iter().find_map(|(id, ragdoll)| {
            ragdoll
                .bodies
                .iter()
                .any(|bone| bone.body == handle)
                .then(|| id.clone())
        })?;
        let contact = add(eye, scaled(aim, distance));
        let body = runtime.world.bodies.get_mut(handle)?;
        body.apply_impulse_at_point(
            vector(scaled(aim, body.mass() * 3.0)),
            vector(contact),
            true,
        );
        Some(id)
    }

    #[cfg(test)]
    pub(super) fn start_ragdoll(
        &mut self,
        id: &str,
        input: &RagdollInput<'_>,
        velocity: Vec3,
    ) -> Result<(), String> {
        self.install_ragdoll(id, input, Profile::mannequin(input.skin)?, velocity)
    }

    /// Validates the character profile, displayed pose and budget before creating handles.
    /// # Errors
    /// Unregistered or invalid rig, invalid pose, duplicate actor or exhausted budgets.
    pub(crate) fn start_character_ragdoll(
        &mut self,
        id: &str,
        input: &RagdollInput<'_>,
        asset: &crate::engine::props::LoadedPropAsset,
        velocity: Vec3,
    ) -> Result<(), String> {
        self.install_ragdoll(id, input, Profile::for_character(asset)?, velocity)
    }

    fn install_ragdoll(
        &mut self,
        id: &str,
        input: &RagdollInput<'_>,
        profile: Profile,
        velocity: Vec3,
    ) -> Result<(), String> {
        let scale = validate_pose(input, velocity)?;
        if self.runtime.as_ref().is_some_and(|runtime| {
            runtime.ragdolls.contains_key(id)
                || runtime.ragdolls.len() >= MAX_RAGDOLLS
                || runtime
                    .ordinary_solver_body_count()
                    .saturating_add(profile.segments.len())
                    > super::MAX_SOLVER_BODIES
        }) {
            return Err("ragdoll already active or shared body/ragdoll budget exhausted".into());
        }
        let poses = displayed_bodies(input, &profile)?;
        let locals = profile
            .parents
            .iter()
            .zip(input.globals)
            .map(|(parent, &global)| {
                parent
                    .and_then(|index| input.globals.get(index))
                    .map_or(global, |matrix| matrix.inverse().mul_mat4(&global))
            })
            .collect();
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        let serial_solver_pool = crate::engine::runtime_work::serial_pool()?;
        let runtime = self.initialize(
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            serial_solver_pool,
        );
        let slot = (6_u32..32)
            .find(|candidate| {
                runtime
                    .ragdolls
                    .values()
                    .all(|ragdoll| ragdoll.slot != *candidate)
            })
            .ok_or("ragdoll collision group budget exhausted")?;
        let membership = Group::from_bits_retain(1_u32.checked_shl(slot).unwrap_or(0));
        // A controller-defined player step must not impart a solver impulse.
        // Preserve all other physics contacts and explicit strike queries.
        let groups = InteractionGroups::new(
            membership,
            Group::ALL & !(membership | PLAYER_LOCOMOTION_GROUP),
            InteractionTestMode::And,
        );
        let bodies = install_bodies(
            runtime,
            input.delta,
            &poses,
            &profile,
            scale,
            groups,
            velocity,
        );
        install_joints(runtime, &profile, scale, &poses, &bodies);
        let bounds = body_bounds(&runtime.world, &bodies);
        let _previous = runtime.ragdolls.insert(
            id.to_string(),
            Ragdoll {
                bodies,
                slot,
                locals,
                parents: profile.parents,
                moving: true,
                bounds,
                order: profile.order,
                placement_inverse: input.placement.inverse(),
            },
        );
        Ok(())
    }

    /// Reuses a former item identity for physical contact reporting only.
    pub fn alias_ragdoll_contacts(&mut self, id: &str, key: u64) {
        let Some(runtime) = self.runtime.as_mut() else {
            return;
        };
        let Some(ragdoll) = runtime.ragdolls.get(id) else {
            return;
        };
        for bone in &ragdoll.bodies {
            if let Some(body) = runtime.world.bodies.get(bone.body) {
                for collider in body.colliders() {
                    let _old = runtime.contact_aliases.insert(*collider, key);
                }
            }
        }
    }

    /// Removes all articulated bodies; Rapier retires their joints/colliders too.
    pub fn remove_ragdoll(&mut self, id: &str) -> bool {
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        let Some(ragdoll) = runtime.ragdolls.remove(id) else {
            return false;
        };
        for bone in ragdoll.bodies {
            if let Some(body) = runtime.world.bodies.get(bone.body) {
                for collider in body.colliders() {
                    let _old = runtime.contact_aliases.remove(collider);
                }
            }
            let _removed = runtime.world.remove_body(bone.body);
        }
        true
    }

    #[must_use]
    pub fn has_ragdoll(&self, id: &str) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|runtime| runtime.ragdolls.contains_key(id))
    }

    /// Writes interpolated global bones into retained animator storage. Descendants
    /// without a body (fingers, head tip) retain their entry local transform.
    pub fn write_ragdoll_pose(&self, id: &str, output: &mut [Mat4]) -> bool {
        let Some(ragdoll) = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.ragdolls.get(id))
        else {
            return false;
        };
        if output.len() != ragdoll.locals.len() {
            return false;
        }
        let alpha = (self.accumulator / super::FIXED_STEP).clamp(0.0, 1.0);
        let mut changed = false;
        // Physical nodes publish first so authored followers can also depend on
        // bones outside their original GLB branch (e.g. the Tall Guest's feet).
        for bone in &ragdoll.bodies {
            let world = if bone.previous == bone.current {
                bone.current
            } else {
                let (_, before_rotation, before_position) =
                    bone.previous.to_scale_rotation_translation();
                let (_, rotation, position) = bone.current.to_scale_rotation_translation();
                Mat4::from_scale_rotation_translation(
                    bone.scale,
                    before_rotation.slerp(rotation, alpha),
                    before_position.lerp(position, alpha),
                )
            };
            let global = ragdoll.placement_inverse.mul_mat4(&world);
            if let Some(target) = output.get_mut(bone.node) {
                changed |= *target != global;
                *target = global;
            }
        }
        for &index in &ragdoll.order {
            let Some(&local) = ragdoll.locals.get(index) else {
                continue;
            };
            let global = ragdoll
                .parents
                .get(index)
                .copied()
                .flatten()
                .and_then(|parent| output.get(parent))
                .map_or(local, |parent| parent.mul_mat4(&local));
            if let Some(target) = output.get_mut(index) {
                changed |= *target != global;
                *target = global;
            }
        }
        changed
    }

    /// Live pelvis positions and collider envelopes for scripts and interaction.
    pub fn ragdoll_roots(
        &self,
    ) -> impl Iterator<Item = (&str, Vec3, crate::engine::spatial::Aabb)> {
        self.runtime.iter().flat_map(|runtime| {
            runtime.ragdolls.iter().filter_map(|(id, ragdoll)| {
                let root = runtime.world.bodies.get(ragdoll.bodies.first()?.body)?;
                Some((id.as_str(), point(root.translation()), ragdoll.bounds))
            })
        })
    }

    /// Exact retained solver resources, including the player proxy and static geometry.
    #[must_use]
    pub fn solver_resources(&self) -> serde_json::Value {
        self.runtime.as_ref().map_or_else(|| serde_json::json!({"bodies":0_usize,"colliders":0_usize,"joints":0_usize,"ragdolls":0_usize,"bone_pose_caches":0_usize}), |runtime|
            serde_json::json!({"bodies":runtime.world.bodies.len(),"colliders":runtime.world.colliders.len(),
                "joints":runtime.world.impulse_joints.len(),"ragdolls":runtime.ragdolls.len(),
                "bone_pose_caches":runtime.ragdolls.values().map(|ragdoll| ragdoll.locals.len()).sum::<usize>()}))
    }

    #[must_use]
    pub fn ragdoll_snapshots(&self) -> Vec<RagdollSnapshot> {
        let Some(runtime) = self.runtime.as_ref() else {
            return Vec::new();
        };
        runtime
            .ragdolls
            .iter()
            .map(|(id, ragdoll)| {
                let handles: Vec<_> = ragdoll.bodies.iter().map(|bone| bone.body).collect();
                let bodies: Vec<_> = handles
                    .iter()
                    .filter_map(|handle| runtime.world.bodies.get(*handle))
                    .collect();
                let anchor_error = runtime
                    .world
                    .impulse_joints()
                    .filter(|(_, joint)| handles.contains(&joint.body1()))
                    .filter_map(|(_, joint)| {
                        let first = runtime
                            .world
                            .bodies
                            .get(joint.body1())?
                            .position()
                            .transform_point(joint.data.local_frame1.translation);
                        let second = runtime
                            .world
                            .bodies
                            .get(joint.body2())?
                            .position()
                            .transform_point(joint.data.local_frame2.translation);
                        Some(subtract(point(first), point(second)).length())
                    })
                    .fold(0.0_f32, f32::max);
                let penetration = runtime
                    .world
                    .contact_pairs()
                    .filter(|contact| {
                        [contact.collider1, contact.collider2].iter().any(|handle| {
                            runtime
                                .world
                                .colliders
                                .get(*handle)
                                .and_then(rapier3d::prelude::Collider::parent)
                                .is_some_and(|body| handles.contains(&body))
                        })
                    })
                    .flat_map(|contact| contact.manifolds().iter())
                    .flat_map(|manifold| &manifold.points)
                    .map(|point| (-point.dist).max(0.0))
                    .fold(0.0_f32, f32::max);
                RagdollSnapshot {
                    id: id.clone(),
                    bodies: bodies.len(),
                    joints: runtime
                        .world
                        .impulse_joints()
                        .filter(|(_, joint)| handles.contains(&joint.body1()))
                        .count(),
                    sleeping: bodies.iter().filter(|body| body.is_sleeping()).count(),
                    max_anchor_error_m: anchor_error,
                    max_penetration_m: penetration,
                    max_speed_mps: bodies
                        .iter()
                        .map(|body| body.linvel().length())
                        .fold(0.0_f32, f32::max),
                    max_angular_speed_rps: bodies
                        .iter()
                        .map(|body| body.angvel().length())
                        .fold(0.0_f32, f32::max),
                    min_quiet_seconds: bodies
                        .iter()
                        .map(|body| body.activation().time_since_can_sleep)
                        .fold(f32::INFINITY, f32::min),
                    world_positions: bodies
                        .iter()
                        .map(|body| point(body.translation()).to_array())
                        .collect(),
                }
            })
            .collect()
    }
}

impl Runtime {
    pub(super) fn owned_body_count(&self) -> usize {
        self.entries.len().saturating_add(
            self.ragdolls
                .values()
                .map(|ragdoll| ragdoll.bodies.len())
                .sum::<usize>(),
        )
    }

    pub(super) fn update_ragdolls(&mut self, before_step: bool) {
        for ragdoll in self.ragdolls.values_mut() {
            if before_step {
                if ragdoll.moving {
                    for bone in &mut ragdoll.bodies {
                        bone.previous = bone.current;
                    }
                }
                continue;
            }
            let mut moved = false;
            for bone in &mut ragdoll.bodies {
                if let Some(body) = self.world.bodies.get(bone.body)
                    && (ragdoll.moving || !body.is_sleeping())
                {
                    let current = Mat4::from_scale_rotation_translation(
                        bone.scale,
                        quaternion(*body.rotation()),
                        point(body.translation()),
                    );
                    moved |= current != bone.current;
                    bone.current = current;
                }
            }
            ragdoll.moving = moved;
            if moved {
                ragdoll.bounds = body_bounds(&self.world, &ragdoll.bodies);
            }
        }
    }
}

fn body_bounds(
    world: &rapier3d::prelude::PhysicsWorld,
    bodies: &[BoneBody],
) -> crate::engine::spatial::Aabb {
    let mut bounds = crate::engine::spatial::Aabb::EMPTY;
    for bone in bodies {
        if let Some(body) = world.bodies.get(bone.body) {
            for handle in body.colliders() {
                if let Some(collider) = world.colliders.get(*handle) {
                    let aabb = collider.compute_aabb();
                    bounds.expand(aabb.mins.to_array());
                    bounds.expand(aabb.maxs.to_array());
                }
            }
        }
    }
    bounds
}
