//! Captures bottle contacts before a later CCD substep can overwrite their solved impulse.
use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use glam::Vec3;
use rapier3d::parry::utils::PoseOpt;
use rapier3d::prelude::{
    ColliderHandle, ColliderSet, CollisionEvent, ContactPair, EventHandler, Real, RigidBodySet,
    SoftBodySet, SoftBodyTearEvent,
};

use super::super::{BodyEntry, ImpactBudget, collider_key, impact_contact, incoming_velocity};
use super::BreakableBody;

pub(in crate::engine::physics::world) struct Witness {
    pub(in crate::engine::physics::world) key: u64,
    pub(in crate::engine::physics::world) pair: [ColliderHandle; 2],
    pub(in crate::engine::physics::world) position: Vec3,
    pub(in crate::engine::physics::world) speed: f32,
    pub(in crate::engine::physics::world) impulse: f32,
    pub(in crate::engine::physics::world) fracture: bool,
    pub(super) landing: Option<(f32, bool)>,
}

impl Witness {
    pub(in crate::engine::physics::world) fn pair_key(&self) -> [(u32, u32); 2] {
        let mut key = self.pair.map(ColliderHandle::into_raw_parts);
        key.sort_unstable();
        key
    }
}

pub(in crate::engine::physics::world) struct Step<'a> {
    entries: &'a BTreeMap<u64, BodyEntry>,
    breakables: &'a BTreeMap<u64, BreakableBody>,
    held: Option<u64>,
    player: (ColliderHandle, Vec3),
    first: Mutex<Vec<Witness>>,
}

impl<'a> Step<'a> {
    pub(in crate::engine::physics::world) const fn new(
        entries: &'a BTreeMap<u64, BodyEntry>,
        breakables: &'a BTreeMap<u64, BreakableBody>,
        held: Option<u64>,
        player: (ColliderHandle, Vec3),
    ) -> Self {
        Self {
            entries,
            breakables,
            held,
            player,
            first: Mutex::new(Vec::new()),
        }
    }

    pub(in crate::engine::physics::world) fn finish(self) -> Vec<Witness> {
        self.first
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn candidate(&self, colliders: &ColliderSet, handle: ColliderHandle) -> Option<(u64, bool)> {
        let key = collider_key(colliders, handle)?;
        let entry = self.entries.get(&key)?;
        let bottle = self.breakables.get(&key)?;
        let held = self.held == Some(key);
        (bottle.is_bottle()
            && bottle.pieces.is_empty()
            && !held
            && !entry.dormant
            && !entry.recovery.suspended)
            .then_some((key, bottle.can_test(key, entry, held)))
    }
}

impl EventHandler for Step<'_> {
    fn handle_collision_event(
        &self,
        _: &RigidBodySet,
        _: &ColliderSet,
        _: CollisionEvent,
        _: Option<&ContactPair>,
    ) {
    }

    fn handle_contact_force_event(
        &self,
        _: Real,
        bodies: &RigidBodySet,
        colliders: &ColliderSet,
        contact: &ContactPair,
        _: Real,
    ) {
        let impulse = contact.total_impulse_magnitude();
        if !impulse.is_finite() || impulse <= 0.001 {
            return;
        }
        let pair = [contact.collider1, contact.collider2];
        let keys = pair.map(|handle| self.candidate(colliders, handle));
        if keys == [None, None] {
            return;
        }
        let incoming = |handle, at| {
            incoming_velocity(self.entries, (colliders, bodies), self.player, handle, at)
        };
        let Some((position, relative_speed, normal)) = impact_contact(colliders, contact, incoming)
        else {
            return;
        };
        let mut first = self.first.lock().unwrap_or_else(PoisonError::into_inner);
        let directions = [normal, super::super::scaled(normal, -1.0)];
        for ((candidate, handle), direction) in keys.into_iter().zip(pair).zip(directions) {
            let Some((key, can_fracture)) = candidate else {
                continue;
            };
            // Relative speed alone cannot qualify a hit delivered by the other body.
            let speed = relative_speed.min(incoming(handle, position).dot(direction));
            let previous = first.iter().any(|witness| witness.key == key);
            let landed = first
                .iter()
                .any(|witness| witness.key == key && witness.landing.is_some());
            let landing = (!landed)
                .then(|| {
                    let entry = self.entries.get(&key)?;
                    let center = super::super::point(bodies.get(entry.body)?.center_of_mass()).y;
                    support_height(contact, colliders, handle, center)
                        .map(|height| (height, entry.impact_motion.linear.y.abs() < 0.2))
                })
                .flatten();
            // An earlier lateral strike may spend the throw, but does not spend
            // the descent. Observe the first solved upward support for that too.
            if landing.is_some()
                || (!previous && (can_fracture || ImpactBudget::meaningful(speed, impulse)))
            {
                first.push(Witness {
                    key,
                    pair,
                    position,
                    speed,
                    impulse,
                    fracture: false,
                    landing,
                });
            }
        }
    }

    fn handle_soft_body_tear_event(&self, _: &SoftBodySet, _: &SoftBodyTearEvent) {}
}

/// Refer the bottle centre to the actual solver contact plane, not the last
/// frame position. Correct the signed normal gap/penetration before comparing
/// height so the answer does not depend on support height or step phase.
fn support_height(
    contact: &ContactPair,
    colliders: &ColliderSet,
    bottle: ColliderHandle,
    center_y: f32,
) -> Option<f32> {
    let left = colliders.get(contact.collider1)?;
    let right = colliders.get(contact.collider2)?;
    let sign = if bottle == contact.collider1 {
        1.0
    } else {
        -1.0
    };
    contact
        .manifolds()
        .iter()
        .filter_map(|manifold| {
            let normal = manifold.data.normal;
            let y = normal.y * sign;
            if y >= -0.45 {
                return None;
            }
            let lpose = manifold.subshape_pos1().prepend_to(left.position());
            let rpose = manifold.subshape_pos2().prepend_to(right.position());
            let solved = manifold
                .points
                .iter()
                .filter(|point| point.data.impulse > 0.0)
                .max_by(|a, b| a.data.impulse.total_cmp(&b.data.impulse))?;
            let lpoint = lpose.transform_point(solved.local_p1);
            let rpoint = rpose.transform_point(solved.local_p2);
            let dist =
                super::super::subtract(super::super::point(rpoint), super::super::point(lpoint))
                    .dot(super::super::point(normal));
            let height = center_y + dist / y;
            height.is_finite().then_some((solved.data.impulse, height))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, height)| height)
}

pub(in crate::engine::physics::world) fn commit_witnesses(
    first: &mut [Witness],
    breakables: &mut BTreeMap<u64, BreakableBody>,
    entries: &BTreeMap<u64, BodyEntry>,
) {
    for contact in first {
        if let Some(entry) = entries.get(&contact.key)
            && let Some(bottle) = breakables.get_mut(&contact.key)
        {
            if entry.recovery.suspended {
                continue;
            }
            let thrown =
                bottle.witness_contact(contact.key, entry, false, contact.speed, contact.impulse);
            let fallen = contact
                .landing
                .is_some_and(|(height, stable)| bottle.witness_landing(height, stable));
            contact.fracture = thrown || fallen;
        }
    }
}
