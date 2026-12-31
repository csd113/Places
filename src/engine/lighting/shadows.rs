//! Resident shadow sets are keyed by source identity, independent of draw
//! order. Invalidation considers both the occupied and vacated caster bounds.

use glam::Vec3;

use super::sources::{Emitter, LightId, LiveLight, Spotlight};
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{Aabb, Frustum};

#[cfg(test)]
#[path = "../tests/shadow_residency.rs"]
mod tests;

pub const FACES: u32 = 6;
// A half-resolution cube packs its first four faces into one layer
// and the remaining pair into another. Each layer has exactly one owner.
const COMPACT_LAYERS: u32 = 2;
const SETS_PER_CUBE: usize = 3;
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
    pub fn new(quality: QualityLevel, count: usize, layer_limit: u32) -> Self {
        let (edge, sets, refresh) = match quality {
            QualityLevel::Low => (256, 12, 3),
            QualityLevel::Medium => (384, 16, 4),
            QualityLevel::High => (512, 24, 6),
            QualityLevel::Ultra => (768, 32, 8),
        };
        // Use available array layers to keep fixed lights at the same
        // resolution throughout the view. Bound expansion by the number
        // of compact sets the original pool could already hold. Admission
        // still checks the actual allocation, including replacement overlap.
        let available = usize::try_from(layer_limit / FACES).unwrap_or(0);
        let limit = available.clamp(sets, sets.saturating_mul(SETS_PER_CUBE));
        Self {
            edge,
            sets: limit.min(count).max(1),
            refresh,
        }
    }

    /// Rings around the four centre texels. Low and Medium use a
    /// symmetric subset so moving edges retain the same centre of mass.
    pub const fn filter_taps(quality: QualityLevel) -> u32 {
        match quality {
            QualityLevel::Low => 4,
            QualityLevel::Medium => 8,
            QualityLevel::High => 12,
            QualityLevel::Ultra => 16,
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
    pub spot: Option<glam::Mat4>,
    radius: f32,
    drop_m: f32,
    pub edge: u32,
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Finite world-space camera coordinates snap to the existing two-metre grid."
)]
fn sun_origin(eye: Vec3) -> Vec3 {
    (eye / 2.0).round() * 2.0
}

impl Projection {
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
                spot: Some(light.projection()),
                radius: light.range,
                drop_m: 0.0,
                edge,
            },
            Emitter::Global(sun) => Self {
                // Step the active region in 2 m increments. World-space texel
                // snapping happens in the light basis to keep the depth stable.
                origin: sun_origin(eye),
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
    /// Pending faces must never sample depth from the previous occupant.
    pending: u8,
    // A pending face without bounds requires an unconditional refresh.
    regions: [Option<Aabb>; 6],
    age: u32,
    selected: bool,
}

#[derive(Clone, Copy)]
pub struct Resident {
    pub layer: u32,
    pub projection: Projection,
    /// Dirty faces withheld from both raster and probe sampling.
    pub pending: u8,
}

impl Resident {
    const fn readable(self) -> bool {
        // Directional filters cross cascade boundaries. Cube projection
        // selects exactly one guarded face before all its filtered taps.
        self.pending == 0
            || (self.projection.sun.is_none() && self.projection.faces() & !self.pending != 0)
    }
}

pub struct Update {
    pub source: usize,
    pub resident: Resident,
    pub mask: u8,
    pub regions: [Option<Aabb>; 6],
}

impl Update {
    /// A complete layer can use a single attachment clear. A partial
    /// update must preserve every other face on the same layer.
    pub fn replaces_layer(&self, face: u32) -> bool {
        let layer = if face < 4 { 0x0f } else { 0x30 };
        self.mask & layer == self.resident.projection.faces() & layer
            && self
                .regions
                .iter()
                .enumerate()
                .all(|(index, region)| layer & (1 << index) == 0 || region.is_none())
    }
}

fn uses_atlas(light: &LiveLight) -> bool {
    // The local beam has a dedicated higher-resolution depth target.
    light.id != LightId::Beam(Spotlight::Local)
        && !matches!(light.emitter, Emitter::Global(sun) if !sun.cast_shadows)
        && light.casts()
}

type DirtyArea = fn(Projection, u32, Aabb) -> u32;

/// Charge a full attachment for pass overhead and the actual dirty area
/// for depth work. Even tiny scissored updates therefore have a bounded
/// cost in camera uploads and draw submissions.
struct Refresh {
    faces: u32,
    work: u64,
    layer: u64,
    area: Option<DirtyArea>,
}

impl Refresh {
    fn new(budget: Budget, limit: usize, area: Option<DirtyArea>) -> Self {
        let count = u32::try_from(limit.min(budget.sets))
            .unwrap_or_default()
            .saturating_mul(FACES);
        let layer = u64::from(budget.edge).pow(2);
        Self {
            faces: if area.is_some() {
                budget.layers()
            } else {
                count
            },
            work: layer.saturating_mul(2).saturating_mul(u64::from(count)),
            layer,
            area,
        }
    }

    fn reserve(&mut self, entry: &Entry) -> bool {
        let count = entry.pending.count_ones();
        let Some(left) = self.faces.checked_sub(count) else {
            return false;
        };
        let overhead = self.layer.saturating_mul(u64::from(count));
        if overhead > self.work {
            return false;
        }
        let full = entry.projection.edge.saturating_pow(2);
        let pixels = entry
            .regions
            .iter()
            .enumerate()
            .filter(|(index, _)| entry.pending & (1 << index) != 0)
            .map(|(index, region)| {
                let cost = self.area.zip(*region).map_or(full, |(area, bounds)| {
                    area(
                        entry.projection,
                        u32::try_from(index).unwrap_or_default(),
                        bounds,
                    )
                });
                u64::from(cost.min(full))
            })
            .sum::<u64>();
        let Some(work) = self.work.checked_sub(overhead.saturating_add(pixels)) else {
            return false;
        };
        self.faces = left;
        self.work = work;
        true
    }
}

struct Candidate {
    index: usize,
    id: LightId,
    priority: f32,
    projection: Projection,
}

pub struct ShadowCache {
    pub budget: Budget,
    // Full sets grow from layer zero. Half-size local cubes grow from
    // the other end so a changing mix only displaces boundary entries.
    full: Vec<Option<Entry>>,
    compact: Vec<Option<Entry>>,
    candidates: Vec<Candidate>,
    pub assignments: Vec<Option<Resident>>,
    pub updates: Vec<Update>,
    initialized: bool,
    settled: bool,
}

impl ShadowCache {
    pub fn new(budget: Budget) -> Self {
        Self {
            budget,
            full: vec![None; budget.sets],
            compact: Vec::new(),
            candidates: Vec::new(),
            assignments: Vec::new(),
            updates: Vec::new(),
            initialized: false,
            settled: false,
        }
    }

    fn resident(&self, id: LightId) -> Option<&Entry> {
        self.full
            .iter()
            .chain(&self.compact)
            .flatten()
            .find(|entry| entry.id == id)
    }

    /// Only the peer beam has a probe-readable spotlight layer. Pending
    /// and parked layers are absent from the published assignments.
    pub fn has_peer_depth(&self) -> bool {
        self.assignments
            .iter()
            .rev()
            .flatten()
            .any(|resident| resident.projection.spot.is_some())
    }

    /// Report changes to the peer depth from actors outside the world ray tree.
    pub fn invalidate(&mut self, regions: Option<&[Aabb]>, handheld_only: &[Aabb]) -> bool {
        if regions.is_some_and(<[Aabb]>::is_empty) && handheld_only.is_empty() {
            return false;
        }
        let mut peer_changed = false;
        for entry in self.full.iter_mut().chain(&mut self.compact).flatten() {
            if let Some(changes) = regions {
                let spot = entry.projection.spot.map(|matrix| {
                    Frustum::from_view_projection(
                        &matrix,
                        crate::engine::spatial::DepthRange::NegativeOneToOne,
                    )
                });
                let extra = if spot.is_some() { handheld_only } else { &[] };
                for (index, &bounds) in changes.iter().chain(extra).enumerate() {
                    if spot
                        .as_ref()
                        .is_some_and(|view| !view.intersects_aabb(&bounds))
                    {
                        continue;
                    }
                    let mask = entry.projection.affected(bounds);
                    peer_changed |= index >= changes.len() && mask != 0;
                    // Include both vacated and occupied regions. In particular a
                    // second invalidation before scheduling cannot narrow a
                    // deferred refresh or override a loss of history.
                    for (face, region) in entry.regions.iter_mut().enumerate() {
                        let bit = 1 << face;
                        if mask & bit != 0 {
                            *region = if entry.pending & bit == 0 {
                                Some(bounds)
                            } else {
                                region.map(|old| old.union(&bounds))
                            };
                        }
                    }
                    entry.pending |= mask;
                }
            } else {
                entry.pending = entry.projection.faces();
                entry.regions = [None; 6];
            }
            if entry.selected && entry.pending != 0 {
                self.settled = false;
            }
        }
        peer_changed
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite position differences and influence bounds use floating-point vectors."
    )]
    fn select(&mut self, lights: &[LiveLight], eye: Vec3, frustum: &Frustum) {
        self.candidates.clear();
        for (index, light) in lights
            .iter()
            .enumerate()
            .filter(|(_, light)| uses_atlas(light))
        {
            let resident = self.resident(light.id);
            let priority = match light.emitter {
                Emitter::Spot(_) => 1.0e5,
                Emitter::Attachment(moving) => {
                    (moving.radius + 0.25) / (moving.position.distance(eye) + 0.25)
                }
                Emitter::Global(_) => 1.0e6,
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
                    importance * if visible { 1.0 } else { 0.18 }
                }
            };
            self.candidates.push(Candidate {
                index,
                id: light.id,
                priority: priority
                    * if resident.is_some_and(|entry| entry.selected) {
                        1.15
                    } else {
                        1.0
                    },
                projection: Projection::for_light(light.emitter, eye, self.budget.edge),
            });
        }
        self.pack_under_pressure(lights);
        self.candidates.sort_unstable_by(|a, b| {
            b.priority
                .total_cmp(&a.priority)
                .then_with(|| a.id.cmp(&b.id))
        });
        let requested = self.candidates.len();
        self.partition_layers();
        self.settled = self.candidates.len() == requested;
    }

    fn pack_under_pressure(&mut self, lights: &[LiveLight]) {
        // Every three packed local projections save two full cubes.
        // Minimize the number packed. Shorter reaches have a smaller
        // world-space texel at their far plane. Neither the eye nor
        // the frustum can change a selected light's sampling pitch.
        let excess = self.candidates.len().saturating_sub(self.budget.sets);
        if excess == 0 {
            return;
        }
        let needed = excess
            .saturating_mul(SETS_PER_CUBE)
            .div_ceil(SETS_PER_CUBE - 1);
        self.candidates.sort_unstable_by(|a, b| {
            a.projection
                .reach
                .total_cmp(&b.projection.reach)
                .then(a.id.cmp(&b.id))
        });
        for candidate in self
            .candidates
            .iter_mut()
            .filter(|item| {
                lights
                    .get(item.index)
                    .is_some_and(|light| matches!(light.emitter, Emitter::Local(_)))
            })
            .take(needed)
        {
            candidate.projection.edge = self.budget.edge / 2;
        }
    }

    fn partition_layers(&mut self) {
        let mut full = 0_usize;
        let mut compact = 0_usize;
        self.candidates.retain(|item| {
            let small = item.projection.edge < self.budget.edge;
            let large_count = full.saturating_add(usize::from(!small));
            let small_count = compact.saturating_add(usize::from(small));
            if large_count.saturating_add(small_count.div_ceil(SETS_PER_CUBE)) > self.budget.sets {
                return false;
            }
            full = large_count;
            compact = small_count;
            true
        });
        let available = self
            .budget
            .sets
            .saturating_sub(compact.div_ceil(SETS_PER_CUBE));
        let split = self.full.len().max(full).min(available);
        self.full.resize(split, None);
        self.compact.resize(
            self.budget
                .sets
                .saturating_sub(split)
                .saturating_mul(SETS_PER_CUBE),
            None,
        );
        // Park switched-off depth only in spare space. It receives the
        // same invalidations as active depth and never blocks an eviction.
        for slot in self.full.iter_mut().chain(&mut self.compact) {
            let Some(entry) = slot else { continue };
            let candidate = self.candidates.iter().find(|item| item.id == entry.id);
            if candidate.is_some_and(|item| item.projection.edge != entry.projection.edge) {
                *slot = None;
            } else {
                entry.selected = candidate.is_some();
            }
        }
    }

    fn reusable(&self, lights: &[LiveLight], eye: Vec3, changed: bool) -> bool {
        if !self.settled || self.assignments.len() != lights.len() {
            return false;
        }
        if !changed {
            return self.candidates.iter().all(|candidate| {
                candidate.projection.sun.is_none() || candidate.projection.origin == sun_origin(eye)
            });
        }
        // Colour, water strength and the local beam can change every frame
        // without affecting atlas ownership. Verify the same set and slots.
        self.candidates.len() == lights.iter().filter(|light| uses_atlas(light)).count()
            && self.candidates.iter().all(|candidate| {
                lights.get(candidate.index).is_some_and(|light| {
                    candidate.id == light.id
                        && uses_atlas(light)
                        && candidate.projection
                            == Projection::for_light(light.emitter, eye, candidate.projection.edge)
                })
            })
    }

    pub fn prepare(
        &mut self,
        lights: &[LiveLight],
        eye: Vec3,
        frustum: &Frustum,
        changed: bool,
        dirty_area: DirtyArea,
    ) -> bool {
        // With every requested set resident the camera can change only
        // directional projections. Under pressure keep ranking every frame.
        if self.reusable(lights, eye, changed) {
            self.updates.clear();
            return false;
        }
        let limit = if self.initialized {
            self.budget.refresh
        } else {
            self.budget.sets
        };
        // Keep the original hard ceiling for the first fill and warm-up.
        let area = self.initialized.then_some(dirty_area);
        self.schedule(lights, eye, frustum, Refresh::new(self.budget, limit, area));
        true
    }

    /// Fill at most twelve faces per frame behind the visible atlas. Use the same
    /// invalidation and fairness rules so motion cannot resurrect stale depth.
    pub fn prefill(&mut self, lights: &[LiveLight], eye: Vec3, frustum: &Frustum) -> bool {
        self.schedule(lights, eye, frustum, Refresh::new(self.budget, 2, None));
        self.assignments
            .iter()
            .flatten()
            .filter(|set| set.pending == 0)
            .count()
            == self.candidates.len()
    }

    fn schedule(
        &mut self,
        lights: &[LiveLight],
        eye: Vec3,
        frustum: &Frustum,
        mut remaining: Refresh,
    ) {
        self.assignments.clear();
        self.assignments.resize(lights.len(), None);
        self.updates.clear();
        self.select(lights, eye, frustum);
        // Carry pending work ahead of a fresh request after a bounded wait.
        let age = |id| {
            self.full
                .iter()
                .chain(&self.compact)
                .flatten()
                .find(|e| e.id == id)
                .map_or(0, |e| e.age)
        };
        self.candidates
            .sort_by_key(|item| std::cmp::Reverse(age(item.id) / 2));
        for candidate in &self.candidates {
            let compact = candidate.projection.edge < self.budget.edge;
            let slots = if compact {
                &mut self.compact
            } else {
                &mut self.full
            };
            let Some((slot, target)) = claim(slots, candidate.id) else {
                continue;
            };
            let entry = target.get_or_insert(Entry {
                id: candidate.id,
                projection: candidate.projection,
                pending: candidate.projection.faces(),
                regions: [None; 6],
                age: 0,
                selected: true,
            });
            if entry.projection != candidate.projection {
                entry.projection = candidate.projection;
                entry.pending = candidate.projection.faces();
                entry.regions = [None; 6];
            }
            let mut record = Resident {
                layer: if compact {
                    self.budget
                        .layers()
                        .saturating_sub(slot.saturating_add(1).saturating_mul(COMPACT_LAYERS))
                } else {
                    slot.saturating_mul(FACES)
                },
                projection: entry.projection,
                pending: 0,
            };
            if entry.pending != 0 && remaining.reserve(entry) {
                self.updates.push(Update {
                    source: candidate.index,
                    resident: record,
                    mask: entry.pending,
                    regions: std::mem::take(&mut entry.regions),
                });
                entry.pending = 0;
                entry.age = 0;
            } else if entry.pending != 0 {
                self.settled = false;
                entry.age = entry.age.saturating_add(1);
                record.pending = entry.pending;
                if !record.readable() {
                    continue;
                }
            }
            if let Some(assignment) = self.assignments.get_mut(candidate.index) {
                *assignment = Some(record);
            }
        }
        self.settled &= self.assignments.iter().flatten().count() == self.candidates.len();
        self.initialized = true;
    }
}

fn claim(slots: &mut [Option<Entry>], id: LightId) -> Option<(u32, &mut Option<Entry>)> {
    let index = slots
        .iter()
        .position(|slot| slot.is_some_and(|e| e.id == id))
        .or_else(|| slots.iter().position(Option::is_none))
        .or_else(|| {
            slots
                .iter()
                .position(|slot| slot.is_some_and(|e| !e.selected))
        })?;
    let slot = slots.get_mut(index)?;
    if slot.is_some_and(|entry| entry.id != id) {
        *slot = None;
    }
    Some((u32::try_from(index).ok()?, slot))
}
