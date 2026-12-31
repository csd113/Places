//! Bound reflection work while retaining coherent views.

use super::MAX_REFLECTION_PROBES;
use crate::engine::quality::{QualityLevel, ReflectionQuality};

/// The view that produced the resident pool image. Always compare against
/// the capture itself so small per-frame movements cannot accumulate.
#[derive(Clone, Copy)]
pub struct PoolCapture {
    pub plane: usize,
    pub quality: QualityLevel,
    pub frame: u64,
    pub lamps: u32,
    pub eye: glam::Vec3,
    pub projection: glam::Mat4,
}

impl PoolCapture {
    pub fn reusable_for(self, next: Self, height: f32) -> bool {
        if self.plane != next.plane || self.lamps != next.lamps || self.quality != next.quality {
            return false;
        }
        let age = next.frame.saturating_sub(self.frame);
        if age == 0 {
            return true;
        }
        let (still, moving, distance, turn) = match self.quality {
            QualityLevel::Low => return false,
            QualityLevel::Medium => (8, 3, 0.115_f32, 0.025_f32),
            // The stored projection handles rotation. Bound translation more
            // tightly near the water, where reflected parallax changes fastest.
            QualityLevel::High => (4, 3, (height * 0.06).min(0.095), 0.020),
            QualityLevel::Ultra => (2, 1, 0.0, 0.0),
        };
        if self.projection == next.projection && self.eye == next.eye {
            return age < still;
        }
        // Compare the three camera axes with their projection scales intact.
        // This also rejects large FOV changes and abrupt camera cuts.
        age < moving
            && self.eye.distance_squared(next.eye) <= distance * distance
            && [0, 1, 3].into_iter().all(|row| {
                let a = self.projection.row(row).truncate();
                let b = next.projection.row(row).truncate();
                a.distance_squared(b) <= a.length_squared() * turn * turn
            })
    }
}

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

const ALL_FACES: u8 = 0b11_1111;

#[derive(Clone, Copy, Default)]
struct Anchor {
    age: u16,
    maintenance_age: u16,
    confidence: f32,
    dirty: u8,
    stale: bool,
    // Revisit the initial image once the diffuse field has had time to
    // settle. A static scene can then rest until its inputs change.
    settling: bool,
}

impl Anchor {
    fn tick(&mut self, animated: bool) {
        self.age = self.age.saturating_add(1);
        if animated || self.settling {
            self.maintenance_age = self.maintenance_age.saturating_add(1);
        }
        if self.stale {
            self.confidence = (self.confidence - 0.2).max(0.0);
        } else if self.confidence > 0.0 {
            self.confidence = (self.confidence + 0.2).min(1.0);
        }
    }

    fn requested(&mut self, interval: u16) -> u8 {
        let dirty = std::mem::take(&mut self.dirty);
        self.settling = self.confidence == 0.0 || dirty != 0;
        // Repeated edits on a single face must not freeze the others.
        if self.confidence == 0.0 || self.maintenance_age >= interval {
            ALL_FACES
        } else {
            dirty
        }
    }
}

#[derive(Clone, Copy)]
pub struct Face {
    pub probe: usize,
    pub side: usize,
    /// Nonzero only when the last requested face completes this image.
    pub publish: u8,
    pub history: f32,
}

#[derive(Default)]
pub struct Schedule {
    anchors: [Anchor; MAX_REFLECTION_PROBES],
    active: usize,
    remaining: u8,
    captured: u8,
    delay: u8,
    interrupted: bool,
    deferred: bool,
}

impl Schedule {
    pub fn invalidate(&mut self) {
        for anchor in &mut self.anchors {
            anchor.stale = true;
            anchor.dirty = ALL_FACES;
        }
        // Restart once on a discontinuity. Continuous changes still
        // complete an image instead of starving the last faces.
        if self.remaining != 0 && !self.interrupted {
            self.remaining = 0;
            self.interrupted = true;
        }
        self.delay = 0;
    }

    pub fn dirty_faces(&mut self, probe: usize, mask: u8) {
        if let Some(anchor) = self.anchors.get_mut(probe) {
            // A face still waiting for its turn will see the new scene.
            // Queue changes to an already captured face for the next image.
            let pending = if probe == self.active {
                self.remaining
            } else {
                0
            };
            anchor.dirty |= mask & !pending;
            anchor.settling |= mask & pending != 0;
        }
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

    /// Render at most one face. A scene change takes precedence over
    /// periodic maintenance for animated materials and water.
    pub fn advance(
        &mut self,
        quality: ReflectionQuality,
        lighting: QualityLevel,
        nearest: Option<usize>,
        count: usize,
        animated: bool,
        busy: bool,
    ) -> Option<Face> {
        let (interval, spacing) = match quality {
            ReflectionQuality::Off => return None,
            ReflectionQuality::Simple => (180, 5),
            ReflectionQuality::Medium => (108, 4),
            ReflectionQuality::Full if lighting == QualityLevel::Ultra => (36, 2),
            ReflectionQuality::Full => (72, 3),
        };
        let resident = self.anchors.get_mut(..count)?;
        for anchor in resident.iter_mut() {
            anchor.tick(animated);
        }
        let preferred = nearest?;
        let urgent = resident
            .iter()
            .any(|a| a.dirty != 0 || a.stale || a.confidence == 0.0)
            || (self.remaining != 0 && resident.get(self.active)?.settling);
        if !urgent && self.delay > 0 {
            self.delay = self.delay.saturating_sub(1);
            return None;
        }
        if !urgent && self.remaining == 0 && !resident.iter().any(|a| a.maintenance_age >= interval)
        {
            return None;
        }
        if !urgent && busy && !self.deferred {
            self.deferred = true;
            return None;
        }
        if self.remaining == 0 {
            self.active = resident
                .iter()
                .enumerate()
                .filter(|(_, a)| {
                    a.dirty != 0 || a.confidence == 0.0 || a.maintenance_age >= interval
                })
                .max_by_key(|(index, a)| {
                    let preference = if *index == preferred { 7 } else { 0 };
                    (
                        a.stale || a.confidence == 0.0,
                        // After one sweep's grace period, give due work
                        // equal priority to continuing changes elsewhere.
                        a.dirty != 0 || a.maintenance_age >= interval.saturating_add(6),
                        a.age.saturating_add(preference),
                    )
                })?
                .0;
            self.remaining = resident.get_mut(self.active)?.requested(interval);
            self.captured = 0;
        }
        let anchor = resident.get_mut(self.active)?;
        let first = self.remaining.trailing_zeros();
        let side = usize::try_from(first).ok()?;
        let bit = 1_u8.checked_shl(first)?;
        self.remaining &= !bit;
        self.captured |= bit;
        let last = self.remaining == 0;
        self.delay = if urgent { 0 } else { spacing };
        self.deferred = false;
        let job = Face {
            probe: self.active,
            side,
            publish: if last { self.captured } else { 0 },
            history: if anchor.settling || anchor.stale {
                0.0
            } else {
                0.16
            },
        };
        if last {
            anchor.age = 0;
            if self.captured == ALL_FACES {
                anchor.maintenance_age = 0;
            }
            anchor.stale = false;
            anchor.confidence = anchor.confidence.max(0.2);
            self.interrupted = false;
        }
        Some(job)
    }
}
