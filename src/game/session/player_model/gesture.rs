//! One interruptible visual gesture. Gameplay owns the contact and its timing.
use glam::Vec3;
use std::time::Duration;

use crate::engine::{
    entities::DispatchReport,
    interact::{self, Interactable},
    scene::{GestureKind, HandGesture},
};
use crate::game::{Game, zombie_horde::RepairTarget};

#[derive(Clone, Copy)]
enum Contact {
    Fixed(Vec3),
    Latch(usize),
    Lever(usize),
    Leaf {
        item: usize,
        part: usize,
        local: Vec3,
    },
}

impl Contact {
    fn point(self, game: &Game) -> Option<Vec3> {
        match self {
            Self::Fixed(point) => Some(point),
            Self::Latch(index) => Some(game.world.electrical_panels().get(index)?.door_grip()),
            Self::Lever(index) => Some(game.world.electrical_panels().get(index)?.lever_grip()),
            Self::Leaf { item, part, local } => {
                let leaf = game
                    .interactables()
                    .get(item)?
                    .leaves(game.door_colliders())?
                    .get(part)?;
                let (x, z) = leaf.world(local.x, local.z);
                Some(Vec3::new(x, leaf.hinge_y + local.y, z))
            }
        }
    }
}

pub(in crate::game) struct Playback {
    kind: GestureKind,
    contact: Option<Contact>,
    elapsed: Duration,
}

impl Playback {
    const fn new(kind: GestureKind, contact: Option<Contact>) -> Self {
        Self {
            kind,
            contact,
            elapsed: Duration::ZERO,
        }
    }

    pub(in crate::game) fn accepted(&self, report: &DispatchReport) -> bool {
        if report.interaction_refused {
            return false;
        }
        // A locked door can run other bindings. An accessible cabinet lever
        // moves even when it has no downstream wiring.
        if self.kind == GestureKind::Push {
            report.doors_acted > 0
        } else {
            self.kind == GestureKind::Pull || report.actions_run > 0
        }
    }

    const fn duration_ms(&self) -> u128 {
        match self.kind {
            GestureKind::Trigger => 160,
            GestureKind::Drop => 240,
            GestureKind::Press => 280,
            GestureKind::Throw => 320,
            GestureKind::Reach | GestureKind::Pass => 360,
            GestureKind::Push | GestureKind::Pull => 440,
            GestureKind::Work => 520,
        }
    }
}

impl Game {
    fn aimed_gesture(&self, kind: GestureKind, distance: f32) -> Playback {
        let point = self
            .view_direction()
            .mul_add(Vec3::splat(distance), self.player_position);
        Playback::new(kind, Some(Contact::Fixed(point)))
    }

    fn contact_gesture(
        &self,
        item: &Interactable,
        kind: GestureKind,
        eye: Vec3,
        direction: Vec3,
    ) -> Option<Playback> {
        let distance = interact::target_distance(eye, direction, item, self.door_colliders())?;
        let point = direction.mul_add(Vec3::splat(distance), eye);
        Some(Playback::new(kind, Some(Contact::Fixed(point))))
    }

    pub(in crate::game) fn interaction_gesture(&self, index: usize) -> Option<Playback> {
        let item = self.interactables().get(index)?;
        let id = item.id.as_str();
        if let Some((slot, panel)) = self
            .world
            .electrical_panels()
            .iter()
            .enumerate()
            .find(|(_, panel)| panel.id == id || panel.door_id == id)
        {
            let target = if panel.id == id {
                Contact::Lever(slot)
            } else {
                Contact::Latch(slot)
            };
            return item
                .enabled
                .then_some(Playback::new(GestureKind::Pull, Some(target)));
        }
        let kind = if item.door_index.is_some() || item.leaf_range.is_some() {
            GestureKind::Push
        } else if item.id.starts_with("@elevator:")
            || self.world.is_wall_switch(index)
            || self.world.is_light_switch_interaction(index)
        {
            GestureKind::Press
        } else {
            GestureKind::Reach
        };
        if item.enabled && (item.door_index.is_some() || item.leaf_range.is_some()) {
            let direction = self.view_direction().try_normalize()?;
            let doors = self.door_colliders();
            let (part, distance) = item.leaf_hit(self.player_position, direction, doors)?;
            let leaf = item.leaves(doors)?.get(part)?;
            let point = direction.mul_add(Vec3::splat(distance), self.player_position);
            let (u, v) = leaf.local(point.x, point.z);
            return Some(Playback::new(
                kind,
                Some(Contact::Leaf {
                    item: index,
                    part,
                    local: Vec3::new(u, point.y - leaf.hinge_y, v),
                }),
            ));
        }
        self.contact_gesture(item, kind, self.player_position, self.view_direction())
    }

    pub(in crate::game) fn shared_switch_gesture(
        &mut self,
        control: &Interactable,
        eye: Vec3,
        direction: Vec3,
    ) {
        if let Some(contact) = self.contact_gesture(control, GestureKind::Press, eye, direction) {
            self.gesture = Some(contact);
        }
    }

    /// Ordinary guest requests have no per-action reply. Show the local attempt
    /// only after enqueueing it, without dispatching against the replica.
    pub(in crate::game) fn guest_interaction_gesture(&mut self, index: usize) {
        if let Some(contact) = self.interaction_gesture(index) {
            if contact.kind == GestureKind::Push
                && self
                    .interactables()
                    .get(index)
                    .and_then(|item| self.world.door_status(&item.id))
                    .is_some_and(|door| door.locked)
            {
                return;
            }
            self.gesture = Some(contact);
        }
    }

    pub(crate) fn reward_gesture(&mut self, index: usize, distance: f32) {
        if self.player_is_dead() || self.noclip_enabled() {
            return;
        }
        let Some(item) = self.interactables().get(index) else {
            return;
        };
        // The purchase may be denied after a physical button press. A priced
        // door loses its leaf on success, so retain the original hit distance.
        if let Some(slot) = item.door_index {
            let point = self
                .view_direction()
                .mul_add(Vec3::splat(distance), self.player_position);
            self.purchased_door_gesture(slot, point);
        } else {
            self.gesture = Some(self.aimed_gesture(GestureKind::Press, distance));
        }
    }

    pub(in crate::game) fn purchased_door_gesture(&mut self, slot: usize, point: Vec3) {
        if !self.player_is_dead()
            && !self.noclip_enabled()
            && self
                .world
                .doors()
                .get(slot)
                .is_some_and(|door| !door.is_locked())
        {
            self.gesture = Some(Playback::new(
                GestureKind::Push,
                Some(Contact::Fixed(point)),
            ));
        }
    }

    pub(crate) fn repair_gesture(&mut self, target: &RepairTarget) {
        self.gesture = Some(self.aimed_gesture(GestureKind::Work, target.distance));
    }

    pub(in crate::game) const fn empty_trigger_gesture(&mut self) {
        self.gesture = Some(Playback::new(GestureKind::Trigger, None));
    }

    pub(crate) fn activate_gesture(&mut self, distance: f32) {
        self.gesture = Some(self.aimed_gesture(GestureKind::Reach, distance));
    }

    /// A release continues from each viewer's last posed grip. The prop may
    /// already have left the local physics world on the handoff frame.
    pub(crate) const fn release_gesture(&mut self, kind: GestureKind) {
        self.gesture = Some(Playback::new(kind, None));
    }

    pub(crate) const fn cancel_hand_gesture(&mut self) {
        self.gesture = None;
    }

    pub(in crate::game) fn hand_gesture(&mut self, delta: f32) -> Option<HandGesture> {
        let playback = self.gesture.as_mut()?;
        playback.elapsed = playback
            .elapsed
            .saturating_add(Duration::try_from_secs_f32(delta).unwrap_or_default());
        let elapsed = playback.elapsed.as_millis();
        let duration = playback.duration_ms();
        if elapsed >= duration {
            self.gesture = None;
            return None;
        }
        let kind = playback.kind;
        let contact = match playback.contact {
            Some(contact) => Some(contact.point(self)?.to_array()),
            None => None,
        };
        Some(HandGesture {
            kind,
            progress: u8::try_from(elapsed.saturating_mul(255).checked_div(duration)?).ok()?,
            contact,
        })
    }
}
