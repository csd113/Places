//! Schedule whole cube updates without coupling scene changes to frame time.

use super::MAX_REFLECTION_PROBES;
use crate::engine::quality::ReflectionQuality;

/// Spend more rays on the wider cones in the smaller, rougher levels.
pub fn taps(quality: ReflectionQuality, mip: u32) -> u32 {
    let base = match quality {
        ReflectionQuality::Full => 8_u32,
        ReflectionQuality::Medium => 4,
        ReflectionQuality::Simple => 2,
        ReflectionQuality::Off => 0,
    };
    base.saturating_mul(mip.saturating_add(1)).min(64)
}

#[derive(Clone, Copy, Default)]
struct Anchor {
    // Zero until a complete set of faces is ready. Age also provides fairness
    // when the camera crosses into a different cluster part-way through a sweep.
    age: u16,
    confidence: f32,
    stale: bool,
}

#[derive(Clone, Copy)]
pub struct Face {
    pub probe: usize,
    pub side: usize,
    /// Weight of the previous filtered cube on publication.
    pub history: f32,
}

impl Face {
    pub const fn last(self) -> bool {
        self.side == 5
    }
}

#[derive(Default)]
pub struct Schedule {
    anchors: [Anchor; MAX_REFLECTION_PROBES],
    active: usize,
    side: usize,
    delay: u8,
    interrupted: bool,
}

impl Schedule {
    pub fn invalidate(&mut self) {
        for anchor in &mut self.anchors {
            anchor.stale = true;
        }
        // Drop an incomplete set after a switch, but allow progress even
        // under rapid flicker. A stale publication cannot accumulate history.
        if self.side != 0 && !self.interrupted {
            self.side = 0;
            self.interrupted = true;
        }
        self.delay = 0;
    }

    pub fn anchors(
        &self,
        positions: impl Iterator<Item = [f32; 3]>,
    ) -> [[f32; 4]; MAX_REFLECTION_PROBES] {
        let mut values = [[0.0; 4]; MAX_REFLECTION_PROBES];
        for ((value, state), [x, y, z]) in values.iter_mut().zip(&self.anchors).zip(positions) {
            *value = [x, y, z, state.confidence];
        }
        values
    }

    /// Advance once per presented frame. Expensive work is capped at one
    /// scene view regardless of how many lights, actors or switches changed.
    pub fn advance(
        &mut self,
        quality: ReflectionQuality,
        nearest: usize,
        count: usize,
    ) -> Option<Face> {
        if quality == ReflectionQuality::Off || count == 0 {
            return None;
        }
        let resident = self.anchors.get_mut(..count)?;
        for anchor in resident.iter_mut() {
            anchor.age = anchor.age.saturating_add(1);
            if anchor.stale {
                anchor.confidence = (anchor.confidence - 0.2).max(0.0);
            } else if anchor.confidence > 0.0 {
                anchor.confidence = (anchor.confidence + 0.2).min(1.0);
            }
        }
        let urgent = resident.iter().any(|a| a.stale || a.confidence == 0.0);
        if !urgent && self.delay > 0 {
            self.delay = self.delay.saturating_sub(1);
            return None;
        }
        // Missing or invalidated cubes always advance immediately.
        self.delay = if urgent {
            0
        } else {
            match quality {
                ReflectionQuality::Simple => 2,
                ReflectionQuality::Medium => 1,
                ReflectionQuality::Full | ReflectionQuality::Off => 0,
            }
        };
        if self.side == 0 {
            self.active = resident
                .iter()
                .enumerate()
                .max_by_key(|(index, anchor)| {
                    let priority = if *index == nearest { 7 } else { 0 };
                    (
                        anchor.age >= 24,
                        anchor.stale || anchor.confidence == 0.0,
                        anchor.age.saturating_add(priority),
                    )
                })?
                .0;
        }
        let anchor = resident.get_mut(self.active)?;
        let job = Face {
            probe: self.active,
            side: self.side,
            history: if anchor.stale || anchor.confidence == 0.0 {
                0.0
            } else {
                0.16
            },
        };
        if job.last() {
            anchor.age = 0;
            anchor.stale = false;
            anchor.confidence = anchor.confidence.max(0.2);
            self.side = 0;
            self.interrupted = false;
        } else {
            self.side = self.side.saturating_add(1);
        }
        Some(job)
    }
}
