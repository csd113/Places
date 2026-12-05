//! View-scoped wave cues piggybacked on the ordinary LAN pose clock.

use super::{play::PeerPose, protocol::Invitation};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const FRESH_FOR: Duration = Duration::from_millis(500);
// At least one entry for every pose sent during the freshness window.
const RECENT_POSES: usize = 16;
const QUEUED_WAVES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Visits {
    pub(super) local: u32,
    pub(super) peer: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Wave {
    sender_visit: u32,
    recipient_visit: u32,
    echo: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Actor {
    pub(super) visit: u32,
    pub(super) reset: u64,
}

pub(in crate::game) struct PeerWave {
    actor: Actor,
    local_reset: u64,
    expires: Instant,
}

impl PeerWave {
    pub(super) fn matches(&self, pose: &PeerPose) -> bool {
        self.actor == pose.actor && Instant::now() < self.expires
    }
}

pub(super) struct Clock {
    serial: u64,
    issued: VecDeque<(u64, u64, Instant)>,
    peer: Option<(u64, Instant)>,
    last_wave: u64,
}

impl Clock {
    pub(super) fn new(invitation: Invitation) -> Self {
        // Admission tickets are unique per connection. The reserved high bit
        // leaves room for a monotonic sequence over any practical session.
        let mut hasher = DefaultHasher::new();
        invitation.hash(&mut hasher);
        let seed = hasher.finish() >> 1_u32;
        Self {
            serial: seed,
            issued: VecDeque::with_capacity(RECENT_POSES),
            peer: None,
            last_wave: 0,
        }
    }

    pub(super) fn clear_visit(&mut self) {
        self.peer = None;
        self.issued.clear();
    }

    pub(super) fn issue_pose(&mut self, reset: u64, now: Instant) -> u64 {
        self.serial = self.serial.saturating_add(1);
        if self.issued.len() == RECENT_POSES {
            let _oldest = self.issued.pop_front();
        }
        self.issued.push_back((self.serial, reset, now));
        self.serial
    }

    pub(super) const fn observe_pose(&mut self, stamp: u64, now: Instant) {
        self.peer = Some((stamp, now));
    }

    pub(super) fn outgoing(&self, visits: Visits, now: Instant) -> Option<Wave> {
        let (echo, received) = self.peer?;
        (now.saturating_duration_since(received) < FRESH_FOR).then_some(Wave {
            sender_visit: visits.local,
            recipient_visit: visits.peer,
            echo,
        })
    }

    pub(super) fn received(
        &mut self,
        visits: Visits,
        wave: Wave,
        stamp: u64,
        actor: Actor,
        now: Instant,
    ) -> Option<PeerWave> {
        if wave.sender_visit != visits.peer
            || wave.recipient_visit != visits.local
            || stamp <= self.last_wave
        {
            return None;
        }
        let &(_, local_reset, issued) = self
            .issued
            .iter()
            .find(|(token, _, _)| *token == wave.echo)?;
        let expires = issued.checked_add(FRESH_FOR)?;
        if now >= expires {
            return None;
        }
        self.last_wave = stamp;
        Some(PeerWave {
            actor,
            local_reset,
            expires,
        })
    }
}

#[derive(Default)]
pub(super) struct Mailbox(Mutex<Slots>);

#[derive(Default)]
struct Slots {
    member: Option<String>,
    departing: bool,
    receiving: bool,
    outgoing: VecDeque<(u64, Instant)>,
    incoming: VecDeque<PeerWave>,
}

impl Mailbox {
    pub(super) fn set_member(&self, member: Option<&str>, local_arrival: bool) {
        if let Ok(mut slots) = self.0.lock() {
            slots.member = member.map(str::to_owned);
            slots.outgoing.clear();
            slots.incoming.clear();
            if local_arrival {
                slots.departing = false;
            }
        }
    }

    pub(super) fn depart(&self) {
        if let Ok(mut slots) = self.0.lock() {
            slots.departing = true;
            slots.outgoing.clear();
            slots.incoming.clear();
        }
    }

    pub(super) fn set_receiving(&self, allowed: bool) {
        if let Ok(mut slots) = self.0.lock() {
            slots.receiving = allowed;
            if !allowed {
                slots.incoming.clear();
            }
        }
    }

    pub(super) fn request(&self, member: &str, reset: u64, now: Instant) {
        if let Ok(mut slots) = self.0.lock()
            && !slots.departing
            && slots.member.as_deref() == Some(member)
        {
            if slots.outgoing.len() == QUEUED_WAVES {
                let _oldest = slots.outgoing.pop_front();
            }
            slots.outgoing.push_back((reset, now));
        }
    }

    pub(super) fn take_request(&self, reset: u64, now: Instant) -> bool {
        let Ok(mut slots) = self.0.lock() else {
            return false;
        };
        if slots.departing {
            return false;
        }
        while let Some(&(serial, requested)) = slots.outgoing.front() {
            if serial < reset || now.saturating_duration_since(requested) >= FRESH_FOR {
                let _stale = slots.outgoing.pop_front();
            } else if serial == reset {
                let _ready = slots.outgoing.pop_front();
                return true;
            } else {
                // The main thread reported a reset before its next pose.
                break;
            }
        }
        false
    }

    pub(super) fn receive(&self, wave: PeerWave) {
        if let Ok(mut slots) = self.0.lock()
            && !slots.departing
            && slots.receiving
        {
            if slots.incoming.len() == QUEUED_WAVES {
                let _oldest = slots.incoming.pop_front();
            }
            slots.incoming.push_back(wave);
        }
    }

    pub(super) fn take_received(&self, member: &str, reset: u64, now: Instant) -> Option<PeerWave> {
        let mut slots = self.0.lock().ok()?;
        if slots.departing || !slots.receiving || slots.member.as_deref() != Some(member) {
            slots.incoming.clear();
            return None;
        }
        while let Some(wave) = slots.incoming.pop_front() {
            if wave.local_reset == reset && now < wave.expires {
                return Some(wave);
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "../tests/multiplayer_wave.rs"]
mod tests;
