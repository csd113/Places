//! Host-owned authored state, independent of any one TCP connection or visit.

use super::{Role, horde, play::PeerPose};
use crate::engine::entities::events::PeerGuidance;
use crate::engine::entities::horde::RoundStatus;
use crate::engine::entities::{EntityWorld, SharedLight, SharedLighting};
use crate::engine::level::{LevelDef, LevelSurfaces, PropDef};
use crate::engine::physics::{SharedBody, prop_fracture};
use glam::Vec3;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

const RECORDS_PER_FRAME: usize = 12;
// Shareable authored items follow the movable-prop policy. Lights retain their
// own established bound: widening props must not widen the lighting wire set.
const ITEM_LIMIT: usize = crate::engine::physics::MAX_BODIES;
const LIGHT_LIMIT: usize = 256;
const SETTLEMENT_TIME: Duration = Duration::from_millis(1800);

pub(in crate::game) fn shareable(prop: &PropDef) -> bool {
    prop.physics
        .as_ref()
        .is_some_and(crate::engine::physics::PhysicsDef::allows_player_pickup)
        && prop_fracture::eligible(prop).is_none()
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct Aim {
    eye: [f32; 3],
    direction: [f32; 3],
}

impl Aim {
    pub(in crate::game) const fn new(eye: Vec3, direction: Vec3) -> Self {
        Self {
            eye: eye.to_array(),
            direction: direction.to_array(),
        }
    }

    pub(in crate::game) const fn eye(self) -> Vec3 {
        Vec3::from_array(self.eye)
    }
    pub(in crate::game) const fn direction(self) -> Vec3 {
        Vec3::from_array(self.direction)
    }

    pub(super) fn valid(self) -> bool {
        self.eye.into_iter().all(|value| value.abs() <= 100_000.0)
            && self.direction().is_normalized()
    }

    pub(in crate::game) fn matches(self, pose: &PeerPose) -> bool {
        let feet = pose.pose.feet();
        let eye = self.eye();
        pose.received.elapsed() < Duration::from_secs(1)
            && (feet.y - 0.5..=feet.y + 2.5).contains(&eye.y)
            && Vec3::new(feet.x, 0.0, feet.z).distance_squared(Vec3::new(eye.x, 0.0, eye.z)) <= 1.0
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::game) enum Intent {
    PickUp {
        slot: u64,
        version: u32,
        ticket: u32,
        aim: Aim,
    },
    Motion {
        slot: u64,
        version: u32,
        body: SharedBody,
        released: bool,
    },
    Abandon {
        slot: u64,
        version: u32,
    },
    Switch {
        slot: u64,
        version: u32,
        aim: Aim,
    },
    /// A guest's ordinary interaction with an authored target. The host
    /// re-resolves the target against the peer pose before dispatching it.
    Interact {
        target: String,
        aim: Aim,
    },
}

impl Intent {
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::PickUp {
                slot: _,
                version: _,
                ticket: _,
                aim,
            }
            | Self::Switch {
                slot: _,
                version: _,
                aim,
            } => aim.valid(),
            Self::Motion {
                slot: _,
                version: _,
                body,
                released: _,
            } => body.valid(),
            Self::Abandon {
                slot: _,
                version: _,
            } => true,
            Self::Interact { target, aim } => {
                !target.trim().is_empty()
                    && target.len() <= 128
                    && !target.chars().any(char::is_control)
                    && aim.valid()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct SharedItem {
    pub(in crate::game) slot: u64,
    #[serde(skip)]
    pub(in crate::game) native_key: u64,
    pub(in crate::game) version: u32,
    pub(in crate::game) holder: Option<Role>,
    pub(in crate::game) driver: Role,
    pub(in crate::game) body: SharedBody,
}

impl SharedItem {
    fn valid(self) -> bool {
        self.holder.is_none_or(|holder| holder == self.driver) && self.body.valid()
    }

    fn reclaim(&mut self) -> Option<Self> {
        self.version = self.version.checked_add(1)?;
        self.holder = None;
        self.driver = Role::Host;
        self.body = self.body.at_rest();
        Some(*self)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(in crate::game) enum WorldFrame {
    Records {
        items: Vec<SharedItem>,
        lights: Vec<SharedLight>,
        light_version: u32,
        ready: bool,
    },
    Pickup {
        ticket: u32,
        item: Option<SharedItem>,
    },
    Guidance {
        title: String,
        lines: Vec<String>,
    },
}

impl WorldFrame {
    pub(super) const fn is_bulk(&self) -> bool {
        !matches!(self, Self::Pickup { ticket: _, item: _ })
    }

    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Records {
                items,
                lights,
                light_version: _,
                ready: _,
            } => {
                items.len().saturating_add(lights.len()) <= RECORDS_PER_FRAME
                    && items.iter().all(|item| item.valid())
            }
            Self::Pickup { ticket: _, item } => item.is_none_or(SharedItem::valid),
            Self::Guidance { title, lines } => {
                crate::engine::level::validate_message(title, lines).is_ok()
            }
        }
    }
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum WorldPacket {
    Intent { epoch: u32, intent: Intent },
    State { epoch: u32, frame: WorldFrame },
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ItemChange {
    Ownership,
    Motion,
}

pub(in crate::game) struct MemberWorld {
    pub(in crate::game) items: BTreeMap<u64, SharedItem>,
    pub(in crate::game) lights: SharedLighting,
    pub(in crate::game) light_version: u32,
    changed_items: BTreeSet<(ItemChange, u64)>,
    changed_lights: BTreeMap<u64, SharedLight>,
    motion_leases: BTreeMap<u64, MotionLease>,
}

struct MotionLease {
    owner: u64,
    last: Instant,
    settling: Option<(Instant, [f32; 3])>,
}

impl MemberWorld {
    pub(in crate::game) fn new(level: &LevelDef, lights: SharedLighting) -> Result<Self, String> {
        let surfaces = LevelSurfaces::new(level);
        let mut items = BTreeMap::new();
        for ((index, prop), id) in level
            .props
            .iter()
            .enumerate()
            .zip(level.prop_instance_ids())
        {
            if !shareable(prop) {
                continue;
            }
            let slot = crate::engine::package::hash::authored_slot(&id);
            let position = Vec3::new(
                prop.x,
                surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
                prop.z,
            );
            let body = SharedBody::placed(position, prop.orientation());
            if !body.valid() {
                return Err("Invalid shared authored prop pose".into());
            }
            {
                let previous = items.insert(
                    slot,
                    SharedItem {
                        slot,
                        native_key: prop_fracture::authored_item_key(index),
                        version: 0,
                        holder: None,
                        driver: Role::Host,
                        body,
                    },
                );
                if previous.is_some() {
                    return Err("Duplicate shared authored prop identity".into());
                }
            }
        }
        if items.len() > ITEM_LIMIT {
            return Err(format!(
                "This map has too many shareable multiplayer props (limit {ITEM_LIMIT})"
            ));
        }
        if lights.states().count() > LIGHT_LIMIT {
            return Err(format!(
                "This map has too many shared multiplayer lights (limit {LIGHT_LIMIT})"
            ));
        }
        Ok(Self {
            items,
            lights,
            light_version: 0,
            changed_items: BTreeSet::new(),
            changed_lights: BTreeMap::new(),
            motion_leases: BTreeMap::new(),
        })
    }

    pub(in crate::game) fn check_resident_layout(&self, resident: &Self) -> Result<(), String> {
        if !self.items.keys().eq(resident.items.keys())
            || self.lights.states().count() != resident.lights.states().count()
            || !self
                .lights
                .states()
                .all(|state| resident.lights.admits(state))
        {
            return Err("The live map differs from its shared object membership".into());
        }
        Ok(())
    }

    /// Apply the authoritative visit to private bodies and fixture bindings.
    /// The live ledger, its pending deltas and leases stay untouched on failure.
    pub(in crate::game) fn restore_resident(
        &mut self,
        previous: &Self,
        world: &mut EntityWorld,
        items: &mut crate::engine::physics::ItemWorld,
    ) -> Result<(), String> {
        previous.check_resident_layout(self)?;
        for (slot, item) in &mut self.items {
            let source = previous.items.get(slot).ok_or("Missing shared item")?;
            let key = item.native_key;
            // A pose cached earlier in the upload was never displayed.
            // Start interpolation at the latest accepted position.
            items.clear_shared_replica(key);
            let applied = if source.driver == Role::Host && source.holder.is_none() {
                items.restore_shared_release(key, source.body)
            } else {
                items.apply_shared_body(key, source.body, source.driver != Role::Host)
            };
            if !applied {
                return Err(format!("Could not restore shared item {key}"));
            }
            *item = SharedItem {
                native_key: key,
                ..*source
            };
        }
        for light in previous.lights.states() {
            if !self.lights.apply(world, light) {
                return Err("Could not restore a shared fixture state".into());
            }
        }
        self.light_version = previous.light_version;
        Ok(())
    }

    pub(in crate::game) fn bind_resident(&mut self, resident: Self) {
        for (slot, item) in &mut self.items {
            if let Some(binding) = resident.items.get(slot) {
                item.native_key = binding.native_key;
            }
        }
        self.lights = resident.lights;
    }

    pub(in crate::game) fn claim(
        &mut self,
        role: Role,
        slot: u64,
        version: u32,
    ) -> Option<SharedItem> {
        self.claim_for(role, slot, version, 0)
    }

    pub(in crate::game) fn owned_by(&self, slot: u64, connection: u64) -> bool {
        self.motion_leases
            .get(&slot)
            .is_some_and(|lease| lease.owner == connection)
    }

    pub(in crate::game) fn claim_for(
        &mut self,
        role: Role,
        slot: u64,
        version: u32,
        connection: u64,
    ) -> Option<SharedItem> {
        if self.items.values().any(|item| {
            item.holder == Some(role)
                && (role == Role::Host || self.owned_by(item.slot, connection))
        }) {
            return None;
        }
        let item = self.items.get_mut(&slot)?;
        if item.version != version || item.holder.is_some() {
            return None;
        }
        item.version = item.version.checked_add(1)?;
        item.holder = Some(role);
        item.driver = role;
        if role == Role::Guest {
            let _previous = self.motion_leases.insert(
                slot,
                MotionLease {
                    owner: connection,
                    last: Instant::now(),
                    settling: None,
                },
            );
        } else {
            let _removed = self.motion_leases.remove(&slot);
        }
        let _inserted = self.changed_items.insert((ItemChange::Ownership, slot));
        Some(*item)
    }

    pub(in crate::game) fn motion(
        &mut self,
        role: Role,
        slot: u64,
        version: u32,
        body: SharedBody,
        released: bool,
    ) -> Option<SharedItem> {
        let item = self.items.get_mut(&slot)?;
        if item.version != version || item.driver != role || !body.valid() {
            return None;
        }
        if item.body == body && !released {
            return None;
        }
        if released {
            if item.holder != Some(role) {
                return None;
            }
            item.version = item.version.checked_add(1)?;
            item.holder = None;
        }
        item.body = body;
        if let Some(lease) = self.motion_leases.get_mut(&slot) {
            lease.last = Instant::now();
            if released {
                lease.settling = Some((lease.last, body.position));
            }
        }
        if released {
            let _inserted = self.changed_items.insert((ItemChange::Ownership, slot));
        } else {
            let _inserted = self.changed_items.insert((ItemChange::Motion, slot));
        }
        Some(*item)
    }

    pub(in crate::game) fn motion_allowed(
        &self,
        slot: u64,
        version: u32,
        body: SharedBody,
    ) -> bool {
        let Some(item) = self
            .items
            .get(&slot)
            .filter(|item| item.driver == Role::Guest && item.version == version)
        else {
            return false;
        };
        let Some(lease) = self.motion_leases.get(&slot) else {
            return false;
        };
        let position = Vec3::from_array(body.position);
        let allowance = lease
            .last
            .elapsed()
            .as_secs_f32()
            .min(0.20)
            .mul_add(15.0, 0.45);
        body.valid()
            && position.distance_squared(Vec3::from_array(item.body.position))
                <= allowance * allowance
            && lease.settling.is_none_or(|(start, origin)| {
                start.elapsed() <= SETTLEMENT_TIME
                    && position.distance_squared(Vec3::from_array(origin)) <= 16.0
            })
    }

    pub(in crate::game) fn finish_remote_drop(
        &mut self,
        slot: u64,
        force_rest: bool,
    ) -> Option<SharedItem> {
        let item = self.items.get_mut(&slot)?;
        if item.driver != Role::Guest || item.holder.is_some() {
            return None;
        }
        item.version = item.version.checked_add(1)?;
        item.driver = Role::Host;
        if force_rest {
            item.body = item.body.at_rest();
        }
        let _removed = self.motion_leases.remove(&slot);
        let _inserted = self.changed_items.insert((ItemChange::Ownership, slot));
        Some(*item)
    }

    pub(in crate::game) fn expired_motion(&self) -> impl Iterator<Item = SharedItem> + '_ {
        self.motion_leases.iter().filter_map(|(slot, lease)| {
            let _expired = lease
                .settling
                .filter(|(since, _)| since.elapsed() > SETTLEMENT_TIME)?;
            self.items.get(slot).copied()
        })
    }

    pub(in crate::game) fn reclaimed(
        &mut self,
        role: Role,
        slot: u64,
        version: u32,
    ) -> Option<SharedItem> {
        let item = self.items.get_mut(&slot)?;
        if item.version != version || item.driver != role {
            return None;
        }
        let record = item.reclaim()?;
        let _removed = self.motion_leases.remove(&slot);
        let _inserted = self.changed_items.insert((ItemChange::Ownership, slot));
        Some(record)
    }

    /// A successful physics reset supersedes pending pickups and motion, even
    /// for a resting prop whose position happens to be unchanged.
    pub(in crate::game) fn reset_items(
        &mut self,
        keys: &[u64],
        sample: impl Fn(u64) -> Option<SharedBody>,
    ) -> Result<(), String> {
        let mut changes = Vec::new();
        for item in self.items.values_mut() {
            if keys.binary_search(&item.native_key).is_err() {
                continue;
            }
            let mut reset = *item;
            reset.body = sample(item.native_key)
                .filter(|body| body.valid())
                .ok_or("Could not sample a reset multiplayer prop")?;
            let record = reset
                .reclaim()
                .ok_or("Multiplayer prop version exhausted")?;
            changes.push((item, record));
        }
        for (item, record) in changes {
            *item = record;
            let _lease = self.motion_leases.remove(&record.slot);
            let _queued = self
                .changed_items
                .insert((ItemChange::Ownership, record.slot));
        }
        Ok(())
    }

    pub(in crate::game) fn reclaim_guest(&mut self, connection: u64) -> Vec<SharedItem> {
        self.motion_leases
            .retain(|_, lease| lease.owner != connection);
        self.items
            .values_mut()
            .filter(|item| {
                item.driver == Role::Guest && !self.motion_leases.contains_key(&item.slot)
            })
            .filter_map(|item| {
                let record = item.reclaim()?;
                let _inserted = self
                    .changed_items
                    .insert((ItemChange::Ownership, record.slot));
                Some(record)
            })
            .collect()
    }

    pub(in crate::game) fn switch(&mut self, slot: u64, version: u32) -> Vec<SharedLight> {
        let Some(next) = version
            .checked_add(1)
            .filter(|_| version == self.light_version)
        else {
            return Vec::new();
        };
        let states = self.lights.toggle(slot);
        if !states.is_empty() {
            self.light_version = next;
            self.changed_lights
                .extend(states.iter().map(|state| (state.group, *state)));
        }
        states
    }

    pub(in crate::game) fn observe_lights(&mut self, world: &EntityWorld) {
        let changes = self.lights.observe(world);
        if !changes.is_empty() {
            self.light_version = self.light_version.saturating_add(1);
            self.changed_lights
                .extend(changes.into_iter().map(|state| (state.group, state)));
        }
    }

    fn project(&self, mut frame: WorldFrame, recipient: u64) -> WorldFrame {
        // The established wire roles are relative to the recipient. Observers
        // follow the host stream even when another guest has the lease.
        if let WorldFrame::Records {
            items,
            lights: _,
            light_version: _,
            ready: _,
        } = &mut frame
        {
            for item in items {
                if item.driver == Role::Guest && !self.owned_by(item.slot, recipient) {
                    item.driver = Role::Host;
                    item.holder = item.holder.map(|_| Role::Host);
                }
            }
        }
        frame
    }

    fn frames(&self) -> VecDeque<WorldFrame> {
        let mut result = VecDeque::new();
        for items in self
            .items
            .values()
            .copied()
            .collect::<Vec<_>>()
            .chunks(RECORDS_PER_FRAME)
        {
            result.push_back(WorldFrame::Records {
                items: items.into(),
                lights: Vec::new(),
                light_version: self.light_version,
                ready: false,
            });
        }
        for lights in self
            .lights
            .states()
            .collect::<Vec<_>>()
            .chunks(RECORDS_PER_FRAME)
        {
            result.push_back(WorldFrame::Records {
                items: Vec::new(),
                lights: lights.into(),
                light_version: self.light_version,
                ready: false,
            });
        }
        result.push_back(WorldFrame::Records {
            items: Vec::new(),
            lights: Vec::new(),
            light_version: self.light_version,
            ready: true,
        });
        result
    }

    fn delta(&mut self) -> Option<WorldFrame> {
        // Publish ownership edges first and reserve room for switches even
        // while a full frame of physics bodies keeps moving.
        let reserved = self.changed_lights.len().min(RECORDS_PER_FRAME / 2);
        let mut items = Vec::new();
        while items.len() < RECORDS_PER_FRAME.saturating_sub(reserved)
            && let Some((change, slot)) = self.changed_items.pop_first()
        {
            if change == ItemChange::Ownership {
                let _coalesced = self.changed_items.remove(&(ItemChange::Motion, slot));
            }
            if let Some(item) = self.items.get(&slot) {
                items.push(*item);
            }
        }
        let lights: Vec<_> = self
            .changed_lights
            .values()
            .take(RECORDS_PER_FRAME.saturating_sub(items.len()))
            .copied()
            .collect();
        for state in &lights {
            let _removed = self.changed_lights.remove(&state.group);
        }
        (!items.is_empty() || !lights.is_empty()).then_some(WorldFrame::Records {
            items,
            lights,
            light_version: self.light_version,
            ready: false,
        })
    }
}

/// The hand follows the request ray, even if the guest turns before the reply.
#[derive(Clone, Copy)]
pub(in crate::game) struct PendingSwitch {
    pub slot: u64,
    pub version: u32,
    pub sent: Instant,
    pub aim: Aim,
}

#[derive(Default)]
pub(in crate::game) struct SharedWorld {
    pub(in crate::game) members: BTreeMap<String, MemberWorld>,
    pub(in crate::game) delivery: Delivery,
    pub(in crate::game) local_epoch: u32,
    pub(in crate::game) replica: Option<MemberWorld>,
    pub(in crate::game) ready: bool,
    seen_items: BTreeSet<u64>,
    seen_lights: BTreeSet<u64>,
    pub(in crate::game) pending_pickup: Option<(u32, u64)>,
    /// Local feedback only. No optimistic light changes or extra wire messages.
    pub(in crate::game) pending_switch: Option<PendingSwitch>,
    local_hold: Option<u64>,
    request_notice: Option<(Instant, &'static str)>,
    last_action_update: Option<Instant>,
    pub(in crate::game) next_ticket: u32,
    last_motion: Option<Instant>,
    pub(in crate::game) pending_layout: Option<(u64, Role, MemberWorld)>,
    pub(in crate::game) released: BTreeSet<(u64, u32)>,
    horde_host: horde::HostRun,
}

/// Connection-scoped visit and reliable responses. Never copy the host's
/// physical simulation or restart its match when another visitor arrives.
#[derive(Default)]
pub(in crate::game) struct Delivery {
    pub(in crate::game) connection: u64,
    pub(in crate::game) guest: Option<String>,
    pub(in crate::game) guest_sight: Option<std::sync::Arc<super::sight::MemberSight>>,
    guest_epoch: u32,
    frames: VecDeque<WorldFrame>,
    guidance: Option<(SyncSender<PeerGuidance>, Receiver<PeerGuidance>)>,
}

impl Delivery {
    pub(in crate::game) fn here(&self, member: &str) -> Option<u32> {
        (self.guest.as_deref() == Some(member)).then_some(self.guest_epoch)
    }
}

impl SharedWorld {
    pub(in crate::game) fn show_request(&mut self, message: &'static str) {
        self.request_notice = Some((Instant::now(), message));
    }

    pub(in crate::game) fn request_notice(&mut self) -> Option<&'static str> {
        let (started, text) = self.request_notice?;
        if started.elapsed() < Duration::from_millis(500) {
            return Some(text);
        }
        self.request_notice = None;
        None
    }

    pub(in crate::game) const fn picked_up(&mut self, key: u64) {
        self.local_hold = Some(key);
        self.request_notice = None;
    }

    pub(in crate::game) fn motion_due(&mut self, held: Option<u64>) -> bool {
        let released = self.local_hold.take_if(|key| Some(*key) != held).is_some();
        if released
            || self
                .last_motion
                .is_none_or(|last| last.elapsed() >= Duration::from_millis(100))
        {
            self.last_motion = Some(Instant::now());
            return true;
        }
        false
    }

    // At most five early updates per second, within both scene budgets.
    pub(super) fn expedite_action(&mut self) -> bool {
        if self.delivery.guest.is_none()
            || self
                .last_action_update
                .is_some_and(|last| last.elapsed() < Duration::from_millis(200))
        {
            return false;
        }
        self.last_action_update = Some(Instant::now());
        self.horde_host.request_update();
        true
    }

    pub(in crate::game) fn arrival(
        &mut self,
        member: String,
        epoch: u32,
        schema: Option<MemberWorld>,
    ) -> Result<(), String> {
        if let Some(layout) = schema {
            if let Some(existing) = self.members.get(&member) {
                existing.check_resident_layout(&layout)?;
            } else {
                let _previous = self.members.insert(member.clone(), layout);
            }
        }
        self.delivery.frames = self
            .members
            .get(&member)
            .map_or_else(VecDeque::new, |layout| {
                layout
                    .frames()
                    .into_iter()
                    .map(|frame| layout.project(frame, self.delivery.connection))
                    .collect()
            });
        self.delivery.guest = Some(member);
        self.delivery.guest_epoch = epoch;
        // A deferred interaction from an earlier visit cannot reach a new guest.
        self.delivery.guidance = Some(sync_channel(8));
        self.horde_host.request_update();
        Ok(())
    }

    pub(in crate::game) fn departed(&mut self, member: &str, epoch: u32) -> Vec<SharedItem> {
        if self.delivery.guest.as_deref() != Some(member) || self.delivery.guest_epoch != epoch {
            return Vec::new();
        }
        self.delivery.frames.clear();
        self.delivery.guidance = None;
        self.delivery.guest_sight = None;
        self.delivery
            .guest
            .take()
            .and_then(|target| self.members.get_mut(&target))
            .map_or_else(Vec::new, |layout| {
                layout.reclaim_guest(self.delivery.connection)
            })
    }

    pub(in crate::game) fn pickup_reply(
        &mut self,
        ticket: u32,
        item: Option<SharedItem>,
    ) -> Result<(), String> {
        if self.delivery.frames.len() >= 64 {
            return Err("Shared item requests exceeded the response buffer".into());
        }
        self.delivery
            .frames
            .push_back(WorldFrame::Pickup { ticket, item });
        Ok(())
    }

    pub(in crate::game) fn guidance_sender(&self) -> Option<SyncSender<PeerGuidance>> {
        self.delivery
            .guidance
            .as_ref()
            .map(|(sender, _)| sender.clone())
    }

    pub(in crate::game) fn distribute_changes(&mut self, others: &mut [super::GuestLink]) {
        for (member, layout) in &mut self.members {
            let mut recipients = std::iter::once(&self.delivery)
                .chain(others.iter().map(|link| &link.delivery))
                .filter(|delivery| delivery.guest.as_ref() == Some(member))
                .peekable();
            if recipients.peek().is_none() || recipients.any(|d| d.frames.len() >= 48) {
                continue;
            }
            if let Some(delta) = layout.delta() {
                for delivery in std::iter::once(&mut self.delivery)
                    .chain(others.iter_mut().map(|link| &mut link.delivery))
                    .filter(|delivery| delivery.guest.as_ref() == Some(member))
                {
                    delivery
                        .frames
                        .push_back(layout.project(delta.clone(), delivery.connection));
                }
            }
        }
    }

    pub(in crate::game) fn outgoing(&mut self) -> Option<(String, u32, WorldFrame)> {
        let target = self.delivery.guest.as_ref()?;
        let frame = self.delivery.frames.pop_front().or_else(|| {
            let PeerGuidance { title, lines } =
                self.delivery.guidance.as_ref()?.1.try_recv().ok()?;
            Some(WorldFrame::Guidance { title, lines })
        })?;
        Some((target.clone(), self.delivery.guest_epoch, frame))
    }

    pub(in crate::game) fn retry(&mut self, frame: WorldFrame) {
        self.delivery.frames.push_front(frame);
    }

    pub(in crate::game) fn outgoing_horde(
        &mut self,
        member: &str,
        reset_count: u64,
        round: RoundStatus,
        now: Instant,
    ) -> Result<Option<(u32, horde::State)>, String> {
        if self.delivery.guest.as_deref() != Some(member) {
            return Ok(None);
        }
        Ok(self
            .horde_host
            .outgoing(reset_count, round, now)?
            .map(|state| (self.delivery.guest_epoch, state)))
    }

    pub(in crate::game) const fn horde_state_sent(&mut self, now: Instant) {
        self.horde_host.sent(now);
    }

    pub(in crate::game) fn current_horde_run(
        &self,
        reset_count: u64,
        intent: horde::Intent,
    ) -> bool {
        self.horde_host.matches(reset_count, intent.run)
    }

    pub(in crate::game) fn guest_epoch(&self) -> Option<u32> {
        self.delivery
            .guest
            .as_ref()
            .map(|_| self.delivery.guest_epoch)
    }

    pub(in crate::game) const fn replace_host_horde_world(&mut self) {
        self.horde_host.replace_live_world();
    }

    pub(in crate::game) const fn guest_can_play(&self) -> bool {
        self.ready
    }

    pub(in crate::game) fn reset_baseline(&mut self) {
        self.ready = false;
        self.pending_pickup = None;
        self.pending_switch = None;
        self.local_hold = None;
        self.request_notice = None;
        self.seen_items.clear();
        self.seen_lights.clear();
        self.released.clear();
    }

    pub(in crate::game) fn validate_frame(
        &mut self,
        items: &[SharedItem],
        lights: &[SharedLight],
        ready: bool,
    ) -> bool {
        let Some(layout) = self.replica.as_ref() else {
            return false;
        };
        if !items
            .iter()
            .all(|item| layout.items.contains_key(&item.slot))
            || !lights.iter().all(|state| layout.lights.admits(*state))
        {
            return false;
        }
        if !self.ready {
            self.seen_items.extend(items.iter().map(|item| item.slot));
            self.seen_lights
                .extend(lights.iter().map(|light| light.group));
            return !ready
                || (layout.items.len() == self.seen_items.len()
                    && layout.lights.states().count() == self.seen_lights.len());
        }
        !ready
    }
}
