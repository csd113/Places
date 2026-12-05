//! In-place mount transitions for runtime-owned items.

use glam::Vec3;
use rapier3d::prelude::{
    Collider, InteractionGroups, Pose, QueryFilter, Ray, RigidBody, RigidBodyType, SharedShape,
};

use super::{
    BodyEntry, BodyMotion, ItemAccess, ItemAdmission, ItemPose, ItemWorld, PhysicsDef, Runtime,
    add, loose_item_groups, point, pose, query_filter, shape_contact, subtract, vector,
};
use crate::engine::physics::{ImpactRelease, PICKUP_REACH};

impl ItemWorld {
    /// The fixed mount occupies its ordinary item slot for its entire lifetime.
    pub(crate) fn spawn_mounted_item(
        &mut self,
        key: u64,
        loose: &PhysicsDef,
        bounds: (Vec3, Vec3),
        mount: ItemPose,
        scale: f32,
    ) -> Result<(), String> {
        if !loose.allows_player_pickup() || loose.reset_group.is_some() {
            return Err("A mounted item needs a pickup profile and owns its reset".into());
        }
        self.spawn_with_admission(key, loose, bounds, mount, scale, ItemAdmission::Mounted)
    }

    pub(crate) fn release_mounted_item(&mut self, key: u64, velocity: Vec3) -> bool {
        if !velocity.is_finite() || !self.mounted_item_installed(key) {
            return false;
        }
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        runtime.refresh_queries();
        let Some(entry) = runtime.entries.get(&key) else {
            return false;
        };
        let handle = entry.body;
        let collider = entry.collider;
        let (Some(fixed), Some(mount)) = (
            runtime.world.bodies.get(handle),
            runtime.world.colliders.get(collider),
        ) else {
            return false;
        };
        if !fixed.is_enabled() || !mount.is_enabled() {
            return false;
        }
        let position = *fixed.position();
        let filter = query_filter().exclude_collider(collider);
        if !runtime.mount_pose_clear(position, &entry.shape, filter) {
            return false;
        }
        let (Some(placed), Some(body), Some(physical_collider)) = (
            runtime.entries.get_mut(&key),
            runtime.world.bodies.get_mut(handle),
            runtime.world.colliders.get_mut(collider),
        ) else {
            return false;
        };
        placed.access = ItemAccess::PlayerPickup;
        placed.motion = BodyMotion::Dynamic;
        body.set_body_type(RigidBodyType::Dynamic, true);
        body.set_linvel(vector(velocity), true);
        physical_collider.set_collision_groups(loose_item_groups());
        runtime.world.wake_up(handle, true);
        runtime.refresh_queries();
        true
    }

    /// Admits the installed collision against exactly the immutable geometry
    /// that normal physics loads. Live bodies may temporarily block release.
    pub(crate) fn validate_installed_mount(&self, key: u64) -> Result<(), String> {
        let runtime = self
            .runtime
            .as_ref()
            .ok_or("Mounted item world is missing")?;
        let mount = runtime.entries.get(&key).ok_or("Mounted item is missing")?;
        let fixed = |_, collider: &Collider| collider.is_enabled() && collider.parent().is_none();
        if !runtime.mount_pose_clear(
            authored_solver_pose(mount),
            &mount.shape,
            query_filter().predicate(&fixed),
        ) {
            return Err(
                "Installed board overlaps immutable collision; move the window or the obstruction"
                    .into(),
            );
        }
        Ok(())
    }

    /// Restore all released mounts together after checking their destinations.
    pub(crate) fn reset_mounted_items(&mut self) -> Result<(), String> {
        let Some(runtime) = self.runtime.as_mut() else {
            return Ok(());
        };
        let released: Vec<_> = runtime
            .entries
            .iter()
            .filter_map(|(&key, entry)| {
                (entry.is_mount() && entry.motion == BodyMotion::Dynamic).then_some(key)
            })
            .collect();
        if released.is_empty() {
            return Ok(());
        }
        runtime.refresh_queries();
        let stands_in_place = |handle, collider: &Collider| {
            collider.is_enabled()
                && runtime
                    .key_for_collider(handle)
                    .is_none_or(|key| released.binary_search(&key).is_err())
        };
        let remaining = query_filter().predicate(&stands_in_place);
        for key in &released {
            let entry = runtime.entries.get(key).ok_or("Mounted item is missing")?;
            if !runtime.mount_pose_clear(authored_solver_pose(entry), &entry.shape, remaining) {
                return Err("Move clear of the Zombie Horde window and remove items from its board slots before resetting barricades".into());
            }
        }
        if runtime
            .held
            .as_ref()
            .is_some_and(|held| released.contains(&held.key))
        {
            runtime.restore_carry_contacts();
            runtime.held = None;
        }
        for key in released {
            runtime.restore_mount(key);
        }
        runtime.refresh_queries();
        Ok(())
    }

    pub(crate) fn mounted_item_installed(&self, key: u64) -> bool {
        self.runtime
            .as_ref()
            .and_then(|runtime| runtime.entries.get(&key))
            .is_some_and(|entry| entry.is_mount() && entry.motion == BodyMotion::Fixed)
    }

    pub(crate) fn loose_mount_pose(&self, key: u64) -> Option<ItemPose> {
        let entry = self.runtime.as_ref()?.entries.get(&key)?;
        (entry.is_mount() && entry.motion != BodyMotion::Fixed).then_some(entry.current)
    }

    /// Applies the host's mount state to the corresponding authored board.
    /// Loose replicas are kinematic and keep the host's exact placement.
    pub(crate) fn apply_mount_replica(&mut self, key: u64, loose: Option<ItemPose>) -> bool {
        let Some(runtime) = &mut self.runtime else {
            return false;
        };
        let Some(entry) = runtime
            .entries
            .get_mut(&key)
            .filter(|entry| entry.is_mount())
        else {
            return false;
        };
        if let Some(pose) = loose {
            if !pose.position.is_finite() || !pose.rotation.is_normalized() {
                return false;
            }
            if entry.motion == BodyMotion::Kinematic && entry.current == pose {
                return true;
            }
            entry.motion = BodyMotion::Kinematic;
            entry.access = ItemAccess::Ordinary;
            if let Some(collider) = runtime.world.colliders.get_mut(entry.collider) {
                collider.set_collision_groups(loose_item_groups());
            }
            runtime.restore_resting_pose(key, pose);
        } else if entry.motion != BodyMotion::Fixed {
            runtime.restore_mount(key);
        } else {
            return true;
        }
        runtime.refresh_queries();
        true
    }

    #[must_use]
    pub(crate) fn held_mounted_item(&self) -> Option<u64> {
        let runtime = self.runtime.as_ref()?;
        let key = runtime.held.as_ref()?.key;
        runtime.held_mount(key).map(|_| key)
    }

    /// Hard geometry hides the empty slot when selecting an interaction.
    /// Movable obstructions are checked separately so a visible blocked
    /// mount still retains the board when Interact is pressed.
    pub(crate) fn mount_visible(&self, key: u64, eye: Vec3, view: Vec3, reach: f32) -> bool {
        let Some(runtime) = self.runtime.as_ref() else {
            return false;
        };
        let opaque = |handle, collider: &Collider| {
            collider.is_enabled()
                && collider.parent().is_none_or(|parent| {
                    runtime
                        .doors
                        .iter()
                        .any(|&(body, npc)| body == parent && !npc)
                        || runtime.key_for_collider(handle).is_some_and(|found| {
                            found != key
                                && runtime
                                    .entries
                                    .get(&found)
                                    .is_some_and(|entry| entry.motion == BodyMotion::Fixed)
                        })
                })
        };
        let ray = Ray::new(vector(eye), vector(view));
        runtime
            .world
            .cast_ray(&ray, reach, true, query_filter().predicate(&opaque))
            .is_none()
    }

    /// Checks the view ray and authored pose in the synchronized physics scene.
    /// The held board itself cannot occlude or obstruct its own mount.
    pub(crate) fn held_mount_clear(&self, key: u64, eye: Vec3, view: Vec3, reach: f32) -> bool {
        if !eye.is_finite() || !view.is_finite() || !reach.is_finite() || reach <= 0.0 {
            return false;
        }
        let Some(runtime) = self.runtime.as_ref() else {
            return false;
        };
        let Some((entry, body)) = runtime.held_mount(key) else {
            return false;
        };
        let blocker = |handle, collider: &Collider| {
            collider.is_enabled() && handle != entry.collider && handle != runtime.player_collider
        };
        let clear_ray = |direction, distance| {
            let ray = Ray::new(vector(eye), vector(direction));
            runtime
                .world
                .cast_ray(&ray, distance, true, query_filter().predicate(&blocker))
                .is_none()
        };
        // Carry can retain a blocked body until it returns to the hand.
        // A snap cannot retrieve a board stranded behind a wall or a door.
        let offset = subtract(point(body.position().translation), eye);
        let board_reach = offset.length();
        board_reach <= PICKUP_REACH + entry.radius
            && offset
                .try_normalize()
                .is_none_or(|direction| clear_ray(direction, board_reach))
            && clear_ray(view, reach)
            && runtime.held_mount_pose_clear(entry)
    }

    /// Reuses the live held body and its collider at their original mount.
    /// Caller checks the interaction and traversal policy before snapping.
    pub(crate) fn remount_held_item(&mut self, key: u64) -> bool {
        let Some(runtime) = self.runtime.as_mut() else {
            return false;
        };
        runtime.refresh_queries();
        if !runtime
            .held_mount(key)
            .is_some_and(|(entry, _)| runtime.held_mount_pose_clear(entry))
        {
            return false;
        }
        runtime.restore_carry_contacts();
        runtime.held = None;
        runtime.restore_mount(key);
        runtime.refresh_queries();
        runtime.populate_counts(&mut self.stats);
        true
    }
}

fn authored_solver_pose(entry: &BodyEntry) -> Pose {
    let mount = entry.authored_pose;
    pose(
        add(mount.position, mount.rotation.mul_vec3(entry.center)),
        mount.rotation,
    )
}

impl Runtime {
    fn held_mount(&self, key: u64) -> Option<(&BodyEntry, &RigidBody)> {
        let entry = self.entries.get(&key)?;
        let body = self.world.bodies.get(entry.body)?;
        if self.held.as_ref()?.key != key
            || !entry.is_mount()
            || entry.motion != BodyMotion::Dynamic
            || !body.is_kinematic()
            || !body.is_enabled()
            || !self.world.colliders.get(entry.collider)?.is_enabled()
        {
            return None;
        }
        Some((entry, body))
    }

    fn held_mount_pose_clear(&self, entry: &BodyEntry) -> bool {
        self.mount_pose_clear(
            authored_solver_pose(entry),
            &entry.shape,
            query_filter().exclude_collider(entry.collider),
        )
    }

    pub(super) fn restore_mount(&mut self, key: u64) {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.access = ItemAccess::Ordinary;
            entry.motion = BodyMotion::Fixed;
            entry.release = ImpactRelease::Natural;
            entry.release_serial = 0;
            entry.originating_release = ImpactRelease::Natural;
            entry.release_source = key;
            entry.release_incident = 0;
            if let Some(collider) = self.world.colliders.get_mut(entry.collider) {
                collider.set_collision_groups(InteractionGroups::all());
            }
        }
        self.restore_authored_body(key);
        self.clear_item_contacts(key);
    }

    pub(super) fn mount_pose_clear(
        &self,
        position: Pose,
        shape: &SharedShape,
        filter: QueryFilter<'_>,
    ) -> bool {
        self.world
            .intersect_shape(position, shape.as_ref(), filter)
            .all(|(_, other)| {
                shape_contact(
                    &position,
                    shape.as_ref(),
                    other.position(),
                    other.shape(),
                    0.0,
                )
                .is_ok_and(|contact| {
                    contact.is_none_or(|surface| {
                        surface.dist >= -crate::engine::collision::CONTACT_EPS
                    })
                })
            })
    }
}
