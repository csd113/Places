//! A pair of world-anchored lattices share one probe pool. Toroidal slots keep
//! their history across camera steps. Only cells inside authored volumes are
//! scheduled. The GPU classifies solids and tests per-receiver visibility.

use glam::{IVec3, Vec3};

use crate::engine::level::LevelDef;
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{Aabb, Frustum};

pub const MAX_UPDATES: usize = 512;
pub const RAYS: u32 = 64;
// Two rows of diffuse coefficients, metadata and history, then a 16²
// octahedral visibility map with a one-texel folded border on every side.
const TILE_WIDTH: u32 = 18;
const TILE_HEIGHT: u32 = 20;
const RESET: u32 = 2;
const MOVED: u32 = 4;
// One bit per octant and dominant axis of the first-hit direction.
const SECTOR_SHIFT: u32 = 3;
const ALL_SECTORS: u32 = 0xff_ffff << SECTOR_SHIFT;
const COARSE: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Invalidate later bounces and prioritize the whole lighting circuit.
    Power,
    /// A moving emitter or changed albedo can reuse the first-hit geometry.
    Radiance,
    /// A caster can invalidate both diffuse energy and first-hit geometry.
    Geometry,
}

impl Change {
    pub const fn emitter(switched: bool) -> Self {
        if switched {
            Self::Power
        } else {
            Self::Radiance
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub dimensions: [u32; 3],
    /// Near horizontal and vertical spacing, followed by the outer spacing.
    pub spacing: [f32; 4],
    updates: usize,
    burst: usize,
}

impl Profile {
    pub const fn new(quality: QualityLevel) -> Self {
        let (side, height, step, updates, burst) = match quality {
            QualityLevel::Low => (12, 5, 1.85, 24, 96),
            QualityLevel::Medium => (14, 6, 1.60, 40, 144),
            QualityLevel::High => (18, 6, 1.35, 72, 224),
            QualityLevel::Ultra => (22, 8, 1.05, 128, 352),
        };
        Self {
            dimensions: [side, height, side],
            spacing: [step, 1.125, step * 3.0, 1.85],
            updates,
            burst,
        }
    }

    pub const fn texture_size(self) -> [u32; 2] {
        let [x, y, z] = self.dimensions;
        [
            x.saturating_mul(y).saturating_mul(TILE_WIDTH),
            z.saturating_mul(2).saturating_mul(TILE_HEIGHT),
        ]
    }

    const fn step(self, level: usize) -> Vec3 {
        let [near, dy, far, fy] = self.spacing;
        if level == 0 {
            Vec3::new(near, dy, near)
        } else {
            Vec3::new(far, fy, far)
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Site {
    cell: IVec3,
    point: Vec3,
    active: bool,
    flags: u32,
    last: u32,
    samples: u16,
}

/// Exclude directions that cannot reach the box. X, Y and Z contribute
/// the three sign bits of a sector in each of the three axis masks. A
/// component can dominate only if it can reach the nearest other two.
/// Include ties and touching faces so changes can safely be unioned.
fn changed_sectors(point: Vec3, region: Aabb) -> u32 {
    let axis = |min: f32, max: f32, origin: f32, positive: u32| {
        let signs = if min > origin {
            positive
        } else if max < origin {
            0xff ^ positive
        } else {
            0xff
        };
        let near = (min - origin).max(origin - max).max(0.0);
        let far = (max - origin).max(origin - min);
        (signs, near, far)
    };
    let (sx, near_x, far_x) = axis(region.min[0], region.max[0], point.x, 0xaa);
    let (sy, near_y, far_y) = axis(region.min[1], region.max[1], point.y, 0xcc);
    let (sz, near_z, far_z) = axis(region.min[2], region.max[2], point.z, 0xf0);
    let octants = sx & sy & sz;
    let closest = near_x.max(near_y).max(near_z);
    let mask = |far: f32| if far >= closest { octants } else { 0 };
    (mask(far_x) | (mask(far_y) << 8) | (mask(far_z) << 16)) << SECTOR_SHIFT
}

struct Candidate {
    index: usize,
    priority: f32,
}

pub struct Field {
    pub profile: Profile,
    pub lower: [IVec3; 2],
    pub frame: u32,
    pub jobs: Vec<[i32; 4]>,
    pub sky: [f32; 3],
    pub active: usize,
    rooms: Vec<Aabb>,
    bounds: Aabb,
    slots: Vec<Site>,
    candidates: Vec<Candidate>,
    burst: u8,
}

impl Field {
    pub fn new(quality: QualityLevel, level: &LevelDef) -> Self {
        let profile = Profile::new(quality);
        let slots = profile
            .dimensions
            .into_iter()
            .fold(2_u32, u32::saturating_mul);
        let rooms: Vec<_> = level
            .rooms
            .iter()
            .map(|room| {
                let end_x = room.x + room.width;
                let end_z = room.z + room.depth;
                Aabb {
                    min: [room.x.min(end_x), room.floor_y, room.z.min(end_z)],
                    max: [
                        room.x.max(end_x),
                        room.floor_y + room.height + room.ceiling.ridge_rise_m(),
                        room.z.max(end_z),
                    ],
                }
            })
            .collect();
        Self {
            profile,
            lower: [IVec3::splat(i32::MIN); 2],
            frame: 0,
            active: 0,
            sky: super::sky_radiance(level),
            bounds: rooms
                .iter()
                .fold(Aabb::EMPTY, |bounds, room| bounds.union(room)),
            rooms,
            slots: vec![Site::default(); usize::try_from(slots).unwrap_or(0)],
            candidates: Vec::new(),
            jobs: Vec::with_capacity(MAX_UPDATES),
            burst: 3,
        }
    }

    /// A switched aperture invalidates history in its entire influence plus
    /// the adjacent bounce region. Moving occluders increase local urgency.
    pub fn changed(&mut self, bounds: Option<Aabb>, change: Change) {
        // Unknown coverage means everything may have changed. Never clamp
        // against a non-finite or inverted AABB.
        let coverage =
            bounds.filter(|b| !b.is_empty() && b.min.into_iter().chain(b.max).all(f32::is_finite));
        let mut dirty = false;
        for site in self.slots.iter_mut().filter(|site| site.active) {
            if let Some(region) = coverage {
                let radius = if change == Change::Power {
                    4.5
                } else if site.flags & COARSE == 0 {
                    1.8
                } else {
                    5.4
                };
                let closest = site
                    .point
                    .clamp(Vec3::from_array(region.min), Vec3::from_array(region.max));
                if closest.distance_squared(site.point) > radius * radius {
                    continue;
                }
            }
            site.flags |= match change {
                Change::Power => RESET,
                Change::Radiance => MOVED,
                Change::Geometry => {
                    MOVED
                        | coverage.map_or(ALL_SECTORS, |region| changed_sectors(site.point, region))
                }
            };
            dirty = true;
        }
        if dirty && change == Change::Power {
            self.burst = 3;
        }
    }

    fn occupied_rows(bounds: Aabb, step: f32) -> (i32, i32) {
        let row = |y: f32| (y / step - 0.51).clamp(-1.0e7, 1.0e7);
        let [first, last, _] =
            Vec3::new(row(bounds.min[1]).ceil(), row(bounds.max[1]).floor(), 0.0)
                .as_ivec3()
                .to_array();
        (first, last)
    }

    /// Bits 0 and 1 indicate that the fine volume reaches the authored
    /// bottom and top. An exposed moving edge fades to coarser sampling.
    /// A resting boundary at a floor or ceiling still has full support.
    pub fn fixed_edges(&self) -> i32 {
        let (first, last) = Self::occupied_rows(self.bounds, self.profile.spacing[1]);
        let base = self.lower[0].y;
        let rows = i32::try_from(self.profile.dimensions[1]).unwrap_or_default();
        i32::from(base <= first) | (i32::from(base.saturating_add(rows) > last) << 1)
    }

    // A centred volume at eye height usually wastes several layers below
    // ground. Prefer the authored vertical extent while retaining the view
    // cell, even in free flight. No relocation of individual world sites.
    fn vertical_start(bounds: Aabb, height: i32, step: f32, center: i32) -> i32 {
        let centered = center.saturating_sub(height / 2);
        if bounds.is_empty() {
            return centered;
        }
        let (first, last) = Self::occupied_rows(bounds, step);
        let upper = last.saturating_sub(height.saturating_sub(1));
        centered
            .clamp(first.min(upper), first.max(upper))
            .clamp(center.saturating_sub(height.saturating_sub(1)), center)
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Grid dimensions are at most 22 and positions are clamped before signed vector arithmetic."
    )]
    fn scroll(&mut self, eye: Vec3) {
        let [x, y, z] = self.profile.dimensions;
        let shape = glam::UVec3::new(x, y, z).as_ivec3();
        let cell_count = shape.x * shape.y * shape.z;
        for (level, minimum) in self.lower.iter_mut().enumerate() {
            let step = self.profile.step(level);
            let center = (eye / step)
                .floor()
                .clamp(Vec3::splat(-1.0e7), Vec3::splat(1.0e7))
                .as_ivec3();
            let mut low = center - shape / 2_i32;
            low.y = Self::vertical_start(self.bounds, shape.y, step.y, center.y);
            if low == *minimum {
                continue;
            }
            // Crossing a level or respawning beyond the near footprint
            // deserves the same prompt initialization as a newly loaded map.
            if level == 0 && (low.cmpge(*minimum + shape) | minimum.cmpge(low + shape)).any() {
                self.burst = 3;
            }
            *minimum = low;
            let base = if level == 0 { 0_i32 } else { cell_count };
            for index in 0_i32..cell_count {
                let local = IVec3::new(
                    index % shape.x,
                    (index / shape.x) % shape.y,
                    index / (shape.x * shape.y),
                );
                let cell = low + local;
                let torus = cell.rem_euclid(shape);
                let flat = base + torus.x + shape.x * (torus.y + shape.y * torus.z);
                let Some(site) = self
                    .slots
                    .get_mut(usize::try_from(flat).unwrap_or(usize::MAX))
                else {
                    continue;
                };
                if site.cell == cell && site.active {
                    continue;
                }
                let point = (cell.as_vec3() + Vec3::new(0.43, 0.51, 0.57)) * step;
                let active = self.rooms.iter().any(|room| {
                    point.cmpge(Vec3::from_array(room.min)).all()
                        && point.cmple(Vec3::from_array(room.max)).all()
                });
                *site = Site {
                    cell,
                    point,
                    active,
                    flags: RESET | ALL_SECTORS | if level == 0 { 0 } else { COARSE },
                    last: self.frame,
                    ..Site::default()
                };
            }
        }
    }

    /// Decreasing urgency with range never overrules unbounded update age.
    /// Even probes behind the camera participate in off-screen bounce.
    pub fn schedule(&mut self, eye: Vec3, frustum: &Frustum) {
        self.frame = self.frame.wrapping_add(1);
        self.scroll(eye);
        self.candidates.clear();
        self.jobs.clear();
        self.active = 0;
        for (index, site) in self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, site)| site.active)
        {
            self.active = self.active.saturating_add(1);
            let age = self.frame.wrapping_sub(site.last);
            let near = site.flags & COARSE == 0;
            let seen = frustum.intersects_aabb(&Aabb::from_point(site.point.to_array()));
            let changed = site.flags & (RESET | MOVED) != 0;
            let range = site.point.distance(eye);
            if !changed && site.samples >= 8 && age < if near && seen { 20 } else { 80 } {
                continue;
            }
            let interest = if seen { 1.0 } else { 0.42 };
            // Give a new outer cell the priority of a fine probe about 7 m
            // away. This puts distant receivers in the first visible batch
            // without delaying nearby contacts or oversampling the coarse grid.
            let detail = if near {
                1.0
            } else if seen && site.samples == 0 {
                1.05
            } else {
                0.30
            };
            let recency = if site.flags & RESET != 0 {
                80.0
            } else if changed {
                16.0
            } else {
                0.0
            };
            let wait = f32::from(u16::try_from(age).unwrap_or(u16::MAX));
            let importance = interest * detail;
            let priority = wait.mul_add(
                0.18 + importance,
                importance * (recency + 40.0 / (1.0 + range)),
            );
            self.candidates.push(Candidate { index, priority });
        }
        let count = if self.burst != 0 {
            self.profile.burst
        } else {
            self.profile.updates
        };
        self.burst = self.burst.saturating_sub(1);
        if self.candidates.len() > count {
            let _boundary = self.candidates.select_nth_unstable_by(count, |a, b| {
                b.priority
                    .total_cmp(&a.priority)
                    .then(a.index.cmp(&b.index))
            });
            self.candidates.truncate(count);
        }
        for candidate in &self.candidates {
            if let Some(site) = self.slots.get_mut(candidate.index) {
                self.jobs.push(
                    site.cell
                        .extend(i32::try_from(site.flags).unwrap_or_default())
                        .to_array(),
                );
                site.last = self.frame;
                site.samples = if site.flags & (RESET | MOVED) != 0 {
                    1
                } else {
                    site.samples.saturating_add(1)
                };
                site.flags &= COARSE;
            }
        }
    }
}
