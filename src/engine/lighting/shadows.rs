//! Resident shadow sets are keyed by source identity, independent of draw
//! order. Invalidation considers both the occupied and vacated caster bounds.

use glam::Vec3;

use super::flashlight::Flashlight;
use super::sources::{Emitter, LightId, LiveLight, Spotlight};
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{Aabb, Frustum};

pub const FACES: u32 = 6;
pub const NEAR: f32 = 0.015;
/// Overscan keeps the comparison footprint inside each face.
pub const GUARD: f32 = 1.04;
/// The near cascade uses four overlapping quadrants. The other two
/// layers hold the middle and far maps. Integer texel scale ratios keep
/// all six grids world-anchored when the shared origin moves.
pub const SUN_EXTENT: f32 = 32.0;
pub const SUN_DEPTH: f32 = 256.0;
const SUN_FACES: u8 = 0b11_1111;

pub fn sun_tile(face: u32, edge: u32) -> ([f32; 2], f32) {
    if face >= 4 {
        return (
            [0.0; 2],
            if face == 4 {
                SUN_EXTENT / 3.0
            } else {
                SUN_EXTENT
            },
        );
    }
    let half = SUN_EXTENT / 12.0;
    let shift = half - 8.0 * half / f32::from(u16::try_from(edge).unwrap_or(1));
    let x = if face & 1 == 0 { -shift } else { shift };
    let y = if face & 2 == 0 { shift } else { -shift };
    ([x, y], half)
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Light-space texel snapping and the orthonormal basis use finite vectors."
)]
pub fn sun_frame(incoming: Vec3, origin: Vec3, edge: u32) -> (Vec3, Vec3, Vec3) {
    let up = if incoming.y.abs() > 0.99 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let right = up.cross(incoming).normalize();
    let vertical = incoming.cross(right);
    let step = (2.0 * SUN_EXTENT) / f32::from(u16::try_from(edge).unwrap_or(1));
    let snap = |axis: Vec3| (axis.dot(origin) / step).round() * step;
    (
        right * snap(right) + vertical * snap(vertical) + incoming * snap(incoming),
        right,
        vertical,
    )
}

#[derive(Clone, Copy)]
pub struct Budget {
    pub edge: u32,
    pub sets: usize,
    refresh: usize,
}

impl Budget {
    pub fn new(quality: QualityLevel, count: usize) -> Self {
        let (edge, sets, refresh) = match quality {
            QualityLevel::Low => (256, 12, 3),
            QualityLevel::Medium => (384, 16, 4),
            QualityLevel::High => (512, 24, 6),
            QualityLevel::Ultra => (768, 32, 8),
        };
        Self {
            edge,
            sets: sets.min(count).max(1),
            refresh,
        }
    }

    /// Rings around the hardware-filtered centre. Low and Medium use a
    /// symmetric subset so moving edges retain the same centre of mass.
    pub const fn filter_taps(quality: QualityLevel) -> u32 {
        match quality {
            QualityLevel::Low => 4,
            QualityLevel::Medium => 8,
            QualityLevel::High | QualityLevel::Ultra => 12,
        }
    }

    pub fn depth_bytes(self) -> u64 {
        u64::from(self.edge)
            .pow(2)
            .saturating_mul(u64::from(self.layers()))
            .saturating_mul(4)
    }

    pub fn layers(self) -> u32 {
        // Bounded by the largest supported number of sets.
        u32::try_from(self.sets).unwrap_or(0).saturating_mul(FACES)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Projection {
    pub origin: Vec3,
    pub reach: f32,
    pub sun: Option<Vec3>,
    pub spot: Option<Flashlight>,
    radius: f32,
    drop_m: f32,
    pub edge: u32,
}

impl Projection {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite world-space projection and grid snapping."
    )]
    fn for_light(emitter: Emitter, eye: Vec3, edge: u32) -> Self {
        match emitter {
            Emitter::Local(local) => Self {
                origin: Vec3::from_array(local.source.position),
                reach: local.source.range + local.extent() + local.drop_m,
                sun: None,
                spot: None,
                radius: local.source.range + local.extent(),
                drop_m: local.drop_m,
                edge,
            },
            Emitter::Attachment(light) => Self {
                origin: light.position,
                reach: light.radius,
                sun: None,
                spot: None,
                radius: light.radius,
                drop_m: 0.0,
                edge,
            },
            Emitter::Spot(light) => Self {
                origin: light.position,
                reach: light.range,
                sun: None,
                spot: Some(light),
                radius: light.range,
                drop_m: 0.0,
                edge,
            },
            Emitter::Global(sun) => Self {
                // Step the active region in 2 m increments. World-space texel
                // snapping happens in the light basis to keep the depth stable.
                origin: (eye / 2.0).round() * 2.0,
                reach: SUN_DEPTH,
                sun: Some(Vec3::from_array(sun.incoming)),
                spot: None,
                radius: SUN_EXTENT,
                drop_m: 0.0,
                edge,
            },
        }
    }

    /// Conservative AABB vs each overscanned cube pyramid. A touched seam
    /// deliberately dirties both projections. A downlight never samples +Y.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Bounds and nearest-point distances use finite world-space vectors."
    )]
    fn affected(self, region: Aabb) -> u8 {
        if region.is_empty() {
            return 0;
        }
        if let Some(incoming) = self.sun {
            let (origin, right, vertical) = sun_frame(incoming, self.origin, self.edge);
            let centre = Vec3::from_array(region.centre()) - origin;
            let half = (Vec3::from_array(region.max) - Vec3::from_array(region.min)) * 0.5;
            // Project the whole volume onto both light-space axes. At
            // the quadrant seams both overlapping views need refreshing.
            if centre.dot(incoming).abs() - half.dot(incoming.abs()) > SUN_DEPTH * 0.5 {
                return 0;
            }
            let mut dirty = 0_u8;
            for face in 0..FACES {
                let ([x, y], extent) = sun_tile(face, self.edge);
                if (centre.dot(right) - x).abs() <= extent + half.dot(right.abs())
                    && (centre.dot(vertical) - y).abs() <= extent + half.dot(vertical.abs())
                {
                    dirty |= 1 << face;
                }
            }
            return dirty;
        }
        let low = Vec3::from_array(region.min) - self.origin;
        let high = Vec3::from_array(region.max) - self.origin;
        let nearest = Vec3::ZERO.clamp(low, high).abs();
        let mut distance = nearest;
        if self.drop_m > 0.0 {
            if low.y > 0.01 || high.y < -self.drop_m {
                return 0;
            }
            distance.y = 0.0;
        }
        if distance.length_squared() > self.radius * self.radius {
            return 0;
        }
        if self.spot.is_some() {
            return 1;
        }
        let mut mask = 0_u8;
        for (axis, transverse) in [
            (0_usize, nearest.y.max(nearest.z)),
            (1, nearest.x.max(nearest.z)),
            (2, nearest.x.max(nearest.y)),
        ] {
            let threshold = (transverse / GUARD).max(NEAR);
            if high[axis] >= threshold {
                mask |= 1 << (axis * 2);
            }
            if -low[axis] >= threshold {
                mask |= 2 << (axis * 2);
            }
        }
        mask & self.faces()
    }

    const fn faces(self) -> u8 {
        if self.sun.is_some() {
            SUN_FACES
        } else if self.spot.is_some() {
            1
        } else if self.drop_m > 0.0 {
            0b11_1011
        } else {
            0b11_1111
        }
    }
}

#[derive(Clone, Copy)]
struct Entry {
    id: LightId,
    projection: Projection,
    /// A pending set must never sample depth from the previous occupant.
    pending: u8,
    age: u32,
}

#[derive(Clone, Copy)]
pub struct Resident {
    pub layer: u32,
    pub mask: u8,
    pub projection: Projection,
}

struct Candidate {
    index: usize,
    id: LightId,
    priority: f32,
    projection: Projection,
}

pub struct ShadowCache {
    pub budget: Budget,
    slots: Vec<Option<Entry>>,
    candidates: Vec<Candidate>,
    pub assignments: Vec<Option<Resident>>,
    pub updates: Vec<Resident>,
    initialized: bool,
}

impl ShadowCache {
    pub fn new(budget: Budget) -> Self {
        Self {
            budget,
            slots: vec![None; budget.sets],
            candidates: Vec::new(),
            assignments: Vec::new(),
            updates: Vec::new(),
            initialized: false,
        }
    }

    fn slot(&self, id: LightId) -> Option<usize> {
        self.slots
            .iter()
            .position(|entry| entry.is_some_and(|value| value.id == id))
    }

    pub fn invalidate(&mut self, regions: Option<&[Aabb]>) {
        for entry in self.slots.iter_mut().flatten() {
            if let Some(changes) = regions {
                for &bounds in changes {
                    entry.pending |= entry.projection.affected(bounds);
                }
            } else {
                entry.pending = entry.projection.faces();
            }
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite position differences and influence bounds use floating-point vectors."
    )]
    fn select(&mut self, lights: &[LiveLight], eye: Vec3, frustum: &Frustum) {
        self.candidates.clear();
        for (index, light) in lights.iter().enumerate().filter(|(_, light)| light.casts()) {
            let resident = self
                .slot(light.id)
                .and_then(|i| self.slots.get(i))
                .copied()
                .flatten();
            let (priority, edge) = match light.emitter {
                Emitter::Spot(_) => {
                    if light.id == LightId::Beam(Spotlight::Local) {
                        // Local beam retains its own higher-resolution depth target.
                        continue;
                    }
                    (1.0e5, self.budget.edge)
                }
                Emitter::Attachment(moving) => {
                    let priority = (moving.radius + 0.25) / (moving.position.distance(eye) + 0.25);
                    (priority, self.budget.edge)
                }
                Emitter::Global(sun) => {
                    if !sun.cast_shadows {
                        continue;
                    }
                    (1.0e6, self.budget.edge)
                }
                Emitter::Local(local) => {
                    let center = Vec3::from_array(local.source.position);
                    let range = local.source.range + local.extent();
                    let radius = Vec3::splat(range);
                    let bounds = Aabb {
                        min: (center - radius - Vec3::Y * local.drop_m).to_array(),
                        max: (center + radius).to_array(),
                    };
                    let visible = frustum.intersects_aabb(&bounds);
                    let distance = (center - eye).length();
                    let importance = (range + 0.25) / (distance + 0.25);
                    let priority = importance * if visible { 1.0 } else { 0.18 };
                    let threshold =
                        if resident.is_some_and(|r| r.projection.edge == self.budget.edge) {
                            0.42
                        } else {
                            0.55
                        };
                    let edge = if importance < threshold {
                        self.budget.edge / 2
                    } else {
                        self.budget.edge
                    };
                    (priority, edge)
                }
            };
            self.candidates.push(Candidate {
                index,
                id: light.id,
                priority: priority * if resident.is_some() { 1.15 } else { 1.0 },
                projection: Projection::for_light(light.emitter, eye, edge),
            });
        }
        self.candidates.sort_unstable_by(|a, b| {
            b.priority
                .total_cmp(&a.priority)
                .then_with(|| a.id.cmp(&b.id))
        });
        self.candidates.truncate(self.budget.sets);
        for slot in &mut self.slots {
            if slot.is_some_and(|entry| !self.candidates.iter().any(|item| item.id == entry.id)) {
                *slot = None;
            }
        }
    }

    pub fn prepare(&mut self, lights: &[LiveLight], eye: Vec3, frustum: &Frustum) {
        let limit = if self.initialized {
            self.budget.refresh
        } else {
            self.budget.sets
        };
        self.schedule(lights, eye, frustum, limit);
    }

    /// Fill at most two sets per frame behind the visible atlas. Use the same
    /// invalidation and fairness rules so motion cannot resurrect stale depth.
    pub fn prefill(&mut self, lights: &[LiveLight], eye: Vec3, frustum: &Frustum) -> bool {
        self.schedule(lights, eye, frustum, 2);
        self.slots.iter().flatten().all(|entry| entry.pending == 0)
    }

    fn schedule(&mut self, lights: &[LiveLight], eye: Vec3, frustum: &Frustum, limit: usize) {
        self.assignments.clear();
        self.assignments.resize(lights.len(), None);
        self.updates.clear();
        self.select(lights, eye, frustum);
        // Carry pending work ahead of a fresh request after a bounded wait.
        let age = |id| {
            self.slots
                .iter()
                .flatten()
                .find(|e| e.id == id)
                .map_or(0, |e| e.age)
        };
        self.candidates
            .sort_by_key(|item| std::cmp::Reverse(age(item.id) / 2));
        for candidate in &self.candidates {
            let index = self
                .slot(candidate.id)
                .or_else(|| self.slots.iter().position(Option::is_none));
            let Some((slot, target)) =
                index.and_then(|i| self.slots.get_mut(i).map(|target| (i, target)))
            else {
                continue;
            };
            let entry = target.get_or_insert(Entry {
                id: candidate.id,
                projection: candidate.projection,
                pending: candidate.projection.faces(),
                age: 0,
            });
            if entry.projection != candidate.projection {
                entry.projection = candidate.projection;
                entry.pending = candidate.projection.faces();
            }
            let record = Resident {
                layer: u32::try_from(slot).unwrap_or(0).saturating_mul(FACES),
                projection: entry.projection,
                mask: entry.pending,
            };
            if entry.pending != 0 {
                if self.updates.len() >= limit {
                    entry.age = entry.age.saturating_add(1);
                    continue;
                }
                self.updates.push(record);
                entry.pending = 0;
                entry.age = 0;
            }
            if let Some(assignment) = self.assignments.get_mut(candidate.index) {
                *assignment = Some(record);
            }
        }
        self.initialized = true;
    }
}
