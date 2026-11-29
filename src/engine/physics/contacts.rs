//! Bounded contact onsets and optional frame histories.

use std::collections::HashMap;

use rapier3d::prelude::ColliderHandle;
use serde::Serialize;

use super::FIXED_STEP;

const MAX_CONTACTS: usize = super::MAX_ITEM_BODIES * 8;
const MAX_CONTACT_PAIRS: usize = 256;

/// Optional item-pair data collected from the fixed steps in a frame.
#[derive(Clone, Copy, Default, Eq, PartialEq)]
pub enum ContactHistory {
    #[default]
    None,
    Impulses,
    PairsAndImpulses,
}

/// Positive solved item-pair impulse, maximized across this frame's substeps.
/// Speculative geometry with zero solver impulse is excluded.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ContactImpulse {
    pub pair: [u64; 2],
    pub impulse: f32,
}

#[derive(Default)]
pub(super) struct FrameContacts {
    pairs: Vec<[u64; 2]>,
    impulses: Vec<ContactImpulse>,
}

impl FrameContacts {
    pub fn clear(&mut self) {
        self.pairs.clear();
        self.impulses.clear();
    }

    pub fn remove(&mut self, key: u64) {
        self.pairs.retain(|pair| !pair.contains(&key));
        self.impulses.retain(|contact| !contact.pair.contains(&key));
    }

    pub fn pairs(&self) -> Vec<[u64; 2]> {
        let mut pairs = self.pairs.clone();
        pairs.sort_unstable();
        pairs
    }

    pub fn impulses(&self) -> Vec<ContactImpulse> {
        let mut impulses = self.impulses.clone();
        impulses.sort_unstable_by_key(|contact| contact.pair);
        impulses
    }

    pub fn record(
        &mut self,
        demand: ContactHistory,
        impulse: f32,
        keys: impl FnOnce() -> (Option<u64>, Option<u64>),
    ) {
        let positive = impulse.is_finite() && impulse > 0.0;
        if demand == ContactHistory::None || (demand == ContactHistory::Impulses && !positive) {
            return;
        }
        let (Some(a), Some(b)) = keys() else {
            return;
        };
        if a == b {
            return;
        }
        let pair = [a.min(b), a.max(b)];
        if demand == ContactHistory::PairsAndImpulses
            && self.pairs.len() < MAX_CONTACT_PAIRS
            && !self.pairs.contains(&pair)
        {
            self.pairs.push(pair);
        }
        if positive {
            // This cap is independent of the geometry list. A full impulse
            // list still has to update the maximum for an admitted pair.
            if let Some(row) = self.impulses.iter_mut().find(|row| row.pair == pair) {
                row.impulse = row.impulse.max(impulse);
            } else if self.impulses.len() < MAX_CONTACT_PAIRS {
                self.impulses.push(ContactImpulse { pair, impulse });
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/contact_history.rs"]
mod contact_history_tests;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Pair([ColliderHandle; 2]);

impl Pair {
    fn new(first: ColliderHandle, second: ColliderHandle) -> Self {
        if first.into_raw_parts() <= second.into_raw_parts() {
            Self([first, second])
        } else {
            Self([second, first])
        }
    }
}

struct ContactState {
    touching: bool,
    seen: bool,
    cooldown: f32,
}

#[derive(Default)]
pub(super) struct ContactOnsets {
    pairs: HashMap<Pair, ContactState>,
}

impl ContactOnsets {
    pub fn begin_step(&mut self) {
        // Each pair changes only its own timers; iteration order cannot affect output.
        #[allow(
            clippy::iter_over_hash_type,
            reason = "Independent pair timers have no order-dependent output"
        )]
        for state in self.pairs.values_mut() {
            state.seen = false;
            state.cooldown = (state.cooldown - FIXED_STEP).max(0.0);
        }
    }

    pub fn observe(&mut self, first: ColliderHandle, second: ColliderHandle, impulse: f32) -> bool {
        // Speculative contact geometry alone supplies no physical onset.
        if !impulse.is_finite() || impulse <= 0.0 {
            return false;
        }
        let pair = Pair::new(first, second);
        if self.pairs.len() == MAX_CONTACTS && !self.pairs.contains_key(&pair) {
            return false;
        }
        let state = self.pairs.entry(pair).or_insert(ContactState {
            touching: false,
            seen: false,
            cooldown: 0.0,
        });
        state.seen = true;
        let onset = !state.touching && state.cooldown <= 0.0 && impulse >= 0.01;
        if onset {
            state.cooldown = 0.15;
        }
        onset
    }

    pub fn finish_step(&mut self) {
        self.pairs.retain(|_, state| {
            state.touching = state.seen;
            state.seen || state.cooldown > 0.0
        });
    }

    pub fn remove_collider(&mut self, handle: ColliderHandle) {
        self.pairs.retain(|pair, _| !pair.0.contains(&handle));
    }
}
