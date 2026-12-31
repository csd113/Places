//! A pair of world-anchored lattices share one probe pool. Toroidal slots keep
//! their history across camera steps. Only cells inside authored volumes are
//! scheduled. The GPU classifies solids and tests per-receiver visibility.

use glam::{IVec3, UVec3, Vec3};

use super::sources::{Influence, LightId, LiveLight};
use crate::engine::collision::WallAabb;
use crate::engine::level::{LevelDef, LevelSurfaces, RoomDef, WalkableFloor};
use crate::engine::quality::QualityLevel;
use crate::engine::spatial::{Aabb, Frustum};

pub const MAX_UPDATES: usize = 512;
pub const RAYS: u32 = 64;

/// A prop that fits inside a metre is smaller than the finest grid pitch.
/// Use the scaled model diagonal for movable props so turning or stopping
/// cannot change their sampling tier. Invalid bounds keep full support.
pub fn small_receiver(bounds: Aabb, scale: f32) -> bool {
    let diagonal = Vec3::from_array(bounds.min).distance(Vec3::from_array(bounds.max));
    scale > 0.0 && !bounds.is_empty() && diagonal * scale <= 1.0
}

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
// The first rotation can see empty neighbours. Give visible sites another
// two turns with populated history before relying on background updates.
const PHASES: u16 = 8;
// Keep all eight angular strata of a site together. Only distribute
// complete sites, never partially published lobes, across frames.
const MOTION_FRAMES: u16 = 3;
pub const INITIAL_PASSES: u16 = 3;
const CONVERGED: u16 = INITIAL_PASSES * PHASES;
const NEAR_REFRESH: u32 = 20;
const BACKGROUND_REFRESH: u32 = 80;

#[derive(Clone, Copy)]
pub enum Change {
    /// Re-evaluate illumination across the whole switched circuit.
    Power(Aabb),
    /// One old or new footprint, including appearance and disappearance.
    Emitter(Influence),
    /// Changed albedo can reuse the first-hit geometry.
    Radiance(Option<Aabb>),
    /// A caster can invalidate both diffuse energy and first-hit geometry.
    Geometry(Option<Aabb>),
}

const CENTER: Vec3 = Vec3::new(0.43, 0.51, 0.57);
const TILES_PER_ROW: u32 = 128;

fn room_bounds(room: &RoomDef) -> Aabb {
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
}

// Only extend the lattice where the rendered floor actually drops. Clipped
// patches account for overlapping footprints, ramps and individual treads.
// The box is a broad phase, never proof that a site is in open space.
fn recessed_bounds(level: &LevelDef) -> Aabb {
    let mut bounds = Aabb::EMPTY;
    if level
        .floor_regions
        .iter()
        .all(|region| region.offset() >= 0.0)
        && level.ramps.iter().all(|ramp| ramp.low_offset() >= 0.0)
        && level
            .stairs
            .iter()
            .all(|stair| stair.base_offset() >= 0.0 && stair.rise() >= 0.0)
    {
        return bounds;
    }
    for patch in WalkableFloor::from_level(level).structural_patches() {
        if patch.belt.is_some() || patch.corners.iter().all(|p| p.y >= patch.room_floor_y) {
            continue;
        }
        for corner in patch.corners {
            bounds.expand([corner.x, corner.y.min(patch.room_floor_y), corner.z]);
        }
        bounds.max[1] = bounds.max[1].max(patch.room_floor_y);
    }
    bounds
}

/// Static bounds shared by GPU allocation planning and live field placement.
#[derive(Clone, Copy)]
pub struct Coverage {
    rooms: Aabb,
    recesses: Aabb,
}

impl Coverage {
    pub fn new(level: &LevelDef) -> Self {
        Self {
            rooms: level
                .rooms
                .iter()
                .map(room_bounds)
                .fold(Aabb::EMPTY, |a, b| a.union(&b)),
            recesses: recessed_bounds(level),
        }
    }

    fn bounds(self) -> Aabb {
        self.rooms.union(&self.recesses)
    }
}

#[derive(Default)]
struct Recesses {
    floor: WalkableFloor,
    solids: Box<[WallAabb]>,
}

impl Recesses {
    fn new(level: &LevelDef, bounds: Aabb) -> Self {
        if bounds.is_empty() {
            return Self::default();
        }
        // Placement blockers omit artificial step barriers. Keep the exact
        // oriented footprints and leave moving geometry to the live traces.
        let mut solids = level.placement_collision_aabbs(&LevelSurfaces::new(level));
        solids.retain(|wall| {
            wall.min_y < bounds.max[1]
                && wall.max_y > bounds.min[1]
                && wall.min_x <= bounds.max[0]
                && wall.max_x >= bounds.min[0]
                && wall.min_z <= bounds.max[2]
                && wall.max_z >= bounds.min[2]
        });
        Self {
            floor: WalkableFloor::from_level(level),
            solids: solids.into_boxed_slice(),
        }
    }

    fn contains(&self, rooms: &[Aabb], point: Vec3) -> bool {
        let [x, y, z] = point.to_array();
        rooms.iter().enumerate().any(|(index, room)| {
            y < room.min[1]
                && x >= room.min[0]
                && x <= room.max[0]
                && z >= room.min[2]
                && z <= room.max[2]
                && self
                    .floor
                    .height_in_room(index, x, z)
                    .is_some_and(|floor| y > floor)
        }) && !self
            .solids
            .iter()
            .any(|wall| y >= wall.min_y && y <= wall.max_y && wall.supports_center(x, z))
    }
}

/// Visibility and interpolation must visit the same fine-grid corners.
#[derive(Clone, Copy, Debug)]
pub enum FineFilter {
    Tetrahedral,
    Balanced,
    Trilinear,
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub dimensions: [UVec3; 2],
    /// Near horizontal and vertical spacing, followed by the outer spacing.
    pub spacing: [f32; 4],
    pub filter: FineFilter,
    updates: usize,
    burst: usize,
    maintenance_period: u32,
}

impl Profile {
    pub fn new(quality: QualityLevel, coverage: Coverage) -> Self {
        // Keep local support dense even on Simple. Missing near sites cost
        // much more than they save when each pixel must search distant bands.
        let (side, height, step, updates, burst, maintenance_period, filter) = match quality {
            QualityLevel::Low => (18, 6, 1.35, 18, 96, 6, FineFilter::Tetrahedral),
            QualityLevel::Medium => (18, 6, 1.35, 36, 144, 5, FineFilter::Balanced),
            QualityLevel::High => (18, 6, 1.35, 72, 224, 4, FineFilter::Balanced),
            QualityLevel::Ultra => (22, 8, 1.05, 128, 352, 2, FineFilter::Trilinear),
        };
        let minimum = UVec3::new(side, height, side);
        let bounds = coverage.bounds();
        let mut profile = Self {
            dimensions: [minimum; 2],
            spacing: [step, 1.125, step * 3.0, 1.85],
            filter,
            updates,
            burst,
            maintenance_period,
        };
        if !bounds.is_empty() {
            // Preserve the spacing and minimum extent in every axis. Spend
            // unused width on length in corridors before adding extra floors.
            let fit = |level, factor| {
                let (lo, hi) = occupied(bounds, profile.step(level));
                let span = (hi.saturating_sub(lo).saturating_add(IVec3::ONE))
                    .max(IVec3::ZERO)
                    .as_uvec3();
                let cap = side.saturating_mul(factor);
                let area = cap.saturating_mul(cap);
                let x = span
                    .x
                    .max(side)
                    .min(area.checked_div(span.z.clamp(side, cap)).unwrap_or(side));
                let z = span.z.max(side).min(area.checked_div(x).unwrap_or(side));
                let y = span.y.max(height).min(
                    area.saturating_mul(height)
                        .checked_div(x.saturating_mul(z))
                        .unwrap_or(height),
                );
                UVec3::new(x, y, z)
            };
            profile.dimensions = [fit(0, 3), fit(1, 2)];
        }
        profile
    }

    /// A live field keeps its toroidal owners only when both lattices match
    /// exactly. Interpolation and update budgets do not move the sites.
    pub(crate) fn same_grid(self, other: Self) -> bool {
        self.dimensions == other.dimensions
            && self.spacing.map(f32::to_bits) == other.spacing.map(f32::to_bits)
    }

    pub fn cells(self) -> [u32; 2] {
        self.dimensions
            .map(|size| size.to_array().into_iter().fold(1, u32::saturating_mul))
    }

    pub fn texture_size(self) -> [u32; 2] {
        let [near, far] = self.cells();
        [
            TILES_PER_ROW * TILE_WIDTH,
            near.saturating_add(far)
                .div_ceil(TILES_PER_ROW)
                .saturating_mul(TILE_HEIGHT),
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

fn occupied(bounds: Aabb, step: Vec3) -> (IVec3, IVec3) {
    let cell = |[x, y, z]: [f32; 3]| {
        Vec3::new(
            x / step.x - CENTER.x,
            y / step.y - CENTER.y,
            z / step.z - CENTER.z,
        )
        .clamp(Vec3::splat(-1.0e7), Vec3::splat(1.0e7))
    };
    (
        cell(bounds.min).ceil().as_ivec3(),
        cell(bounds.max).floor().as_ivec3(),
    )
}

#[derive(Clone, Copy, Default)]
struct Site {
    cell: IVec3,
    point: Vec3,
    active: bool,
    flags: u32,
    last: u32,
    samples: u16,
    motion_age: u16,
    influence: f32,
}

impl Site {
    // A site just outside the view can support visible surfaces.
    fn supports_view(&self, frustum: &Frustum, step: Vec3) -> bool {
        let [dx, dy, dz] = step.to_array();
        let [x, y, z] = self.point.to_array();
        frustum.intersects_aabb(&Aabb {
            min: [x - dx, y - dy, z - dz],
            max: [x + dx, y + dy, z + dz],
        })
    }

    // A switch can reach many more cells than fit in a burst. Give
    // priority to the light's core over the halo of later bounces.
    fn switch(&mut self, region: Aabb) {
        let center = Vec3::from_array(region.centre());
        let radius_sq = center.distance_squared(Vec3::from_array(region.max)) / 3.0;
        let fraction = self.point.distance_squared(center) / radius_sq.max(1.0);
        self.influence = self.influence.max((1.0 + fraction).recip());
    }

    const fn age_motion(&mut self) -> u16 {
        if self.flags & (MOVED | RESET) != MOVED {
            self.motion_age = 0;
            return 0;
        }
        // A second change cannot reset the wait. Unknown and complete
        // changes remain eligible immediately, and join the oldest-first
        // rotation if ordinary priority still hasn't served them.
        self.motion_age = self.motion_age.saturating_add(1);
        let sectors = self.flags & ALL_SECTORS;
        if (sectors == 0 || sectors == ALL_SECTORS) && self.motion_age <= MOTION_FRAMES {
            0
        } else {
            self.motion_age
        }
    }

    // A single replacement stratum would change the contribution of every
    // stationary lamp during motion. Only first coverage (RESET with all
    // sectors and no motion) seeds progressively. Match complete_probe.
    const fn needs_full_update(self) -> bool {
        self.flags & MOVED != 0 || self.flags & (RESET | ALL_SECTORS) == RESET
    }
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

fn slot_index(start: u32, shape: IVec3, cell: IVec3) -> usize {
    let [x, y, z] = cell.rem_euclid(shape).as_uvec3().to_array();
    let [width, height, _] = shape.as_uvec3().to_array();
    let row = z.saturating_mul(height).saturating_add(y);
    let index = row
        .saturating_mul(width)
        .saturating_add(x)
        .saturating_add(start);
    usize::try_from(index).unwrap_or(usize::MAX)
}

struct Candidate {
    index: usize,
    priority: f32,
    motion_age: u16,
}

impl Candidate {
    fn oldest_motion(&self, other: &Self) -> std::cmp::Ordering {
        other
            .motion_age
            .cmp(&self.motion_age)
            .then_with(|| self.priority_order(other))
    }

    fn priority_order(&self, other: &Self) -> std::cmp::Ordering {
        other
            .priority
            .total_cmp(&self.priority)
            .then(self.index.cmp(&other.index))
    }
}

pub struct Field {
    pub profile: Profile,
    pub lower: [IVec3; 2],
    pub support: [[Vec3; 2]; 2],
    pub site_bounds: [Vec3; 2],
    pub frame: u32,
    pub jobs: Vec<[i32; 4]>,
    pub sky: [f32; 3],
    pub active: usize,
    rooms: Vec<Aabb>,
    coverage: Coverage,
    recesses: Recesses,
    slots: Vec<Site>,
    candidates: Vec<Candidate>,
    burst: u8,
    maintenance_due: bool,
    complete: usize,
    switched: usize,
}

impl Field {
    pub fn new(quality: QualityLevel, coverage: Coverage, level: &LevelDef) -> Self {
        let profile = Profile::new(quality, coverage);
        let [near, far] = profile.cells();
        let slots = near.saturating_add(far);
        let rooms: Vec<_> = level.rooms.iter().map(room_bounds).collect();
        Self {
            profile,
            lower: [IVec3::splat(i32::MIN); 2],
            support: [[Vec3::ZERO; 2]; 2],
            site_bounds: [Vec3::ZERO; 2],
            frame: 0,
            active: 0,
            sky: super::sky_radiance(level),
            coverage,
            recesses: Recesses::new(level, coverage.recesses),
            rooms,
            slots: vec![Site::default(); usize::try_from(slots).unwrap_or(0)],
            candidates: Vec::new(),
            jobs: Vec::with_capacity(MAX_UPDATES),
            burst: 3,
            maintenance_due: false,
            complete: 0,
            switched: 0,
        }
    }

    /// Keep the light grid stationary on each axis where all rooms fit,
    /// with one cell spare for snapping. Larger axes still follow the eye.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Grid extents and positions are bounded floating-point vectors with a positive cell size."
    )]
    pub(crate) fn light_grid_origin(&self, eye: Vec3, grid: [u32; 3], pitch: f32) -> Vec3 {
        let span = glam::UVec3::from_array(grid).as_vec3() * pitch;
        let lo = Vec3::from_array(self.coverage.rooms.min);
        let hi = Vec3::from_array(self.coverage.rooms.max);
        let fits = (hi - lo + Vec3::splat(pitch)).cmple(span);
        let center = Vec3::select(fits, (hi + lo) * 0.5, eye);
        (center / pitch).floor() * pitch - span * 0.5
    }

    /// Only fixed fixtures use the circuit prepass. A moving source can
    /// enter or leave the live list without switching any other lamp.
    pub fn light_changed(&mut self, light: &LiveLight) {
        if matches!(
            light.id,
            LightId::Fixture {
                index: _,
                aperture: _
            }
        ) {
            if let Some(region) = light.local_bounds() {
                self.changed(Change::Power(region));
            }
        } else if let Some(influence) = light.influence() {
            self.changed(Change::Emitter(influence));
        }
    }

    pub fn changed(&mut self, change: Change) {
        let bounds = match change {
            Change::Power(region) => Some(region),
            Change::Emitter(influence) => Some(influence.bounds()),
            Change::Radiance(region) | Change::Geometry(region) => region,
        };
        let power = matches!(change, Change::Power(_));
        let coverage =
            bounds.filter(|b| !b.is_empty() && b.min.into_iter().chain(b.max).all(f32::is_finite));
        let mut dirty = false;
        let mut invalidate = |site: &mut Site| {
            if !site.active {
                return;
            }
            site.flags |= match change {
                Change::Power(_) => {
                    if let Some(region) = coverage {
                        site.switch(region);
                    }
                    RESET
                }
                Change::Radiance(_) | Change::Emitter(_) => MOVED,
                Change::Geometry(_) => {
                    MOVED
                        | coverage.map_or(ALL_SECTORS, |region| changed_sectors(site.point, region))
                }
            };
            dirty = true;
        };
        if let Some(region) = coverage {
            let min = Vec3::from_array(region.min);
            let max = Vec3::from_array(region.max);
            let [near, _] = self.profile.cells();
            let grids = self
                .lower
                .into_iter()
                .zip(self.profile.dimensions)
                .zip([0, near]);
            for (level, ((minimum, shape), start)) in grids.enumerate() {
                if minimum == IVec3::splat(i32::MIN) {
                    continue;
                }
                let radius = if power {
                    4.5
                } else if level == 0 {
                    1.8
                } else {
                    5.4
                };
                let halo = Aabb {
                    min: region.min.map(|value| value - radius),
                    max: region.max.map(|value| value + radius),
                };
                let (lo, hi) = occupied(halo, self.profile.step(level));
                // Include a guard cell for rounded endpoints. Moving lights
                // use the actual sphere or sector inside this search box.
                let size = shape.as_ivec3();
                let end = minimum.saturating_add(size);
                let first = lo.saturating_sub(IVec3::ONE).max(minimum);
                let last = hi.saturating_add(IVec3::splat(2)).min(end);
                if first.cmpge(last).any() {
                    continue;
                }
                let reaches = |point: Vec3| {
                    if let Change::Emitter(light) = change {
                        light.reaches(point, radius)
                    } else {
                        point.clamp(min, max).distance_squared(point) <= radius * radius
                    }
                };
                for z in first.z..last.z {
                    for y in first.y..last.y {
                        for x in first.x..last.x {
                            let slot = slot_index(start, size, IVec3::new(x, y, z));
                            if let Some(site) = self.slots.get_mut(slot)
                                && reaches(site.point)
                            {
                                invalidate(site);
                            }
                        }
                    }
                }
            }
        } else {
            // Unknown or invalid coverage cannot safely exclude any cell.
            for site in &mut self.slots {
                invalidate(site);
            }
        }
        if dirty && power {
            self.burst = 3;
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Admitted profiles contain at most 50,336 cells and positions are clamped before signed vector arithmetic."
    )]
    fn scroll(&mut self, eye: Vec3) {
        let previous = self.lower;
        let [near, _] = self.profile.cells();
        let grids = self
            .lower
            .iter_mut()
            .zip(&mut self.support)
            .zip(self.profile.dimensions);
        for (level, ((minimum, support), size)) in grids.enumerate() {
            let shape = size.as_ivec3();
            let cell_count = shape.x * shape.y * shape.z;
            let step = self.profile.step(level);
            let center = (eye / step - CENTER).clamp(Vec3::splat(-1.0e7), Vec3::splat(1.0e7));
            let (first, last) = occupied(self.coverage.bounds(), step);
            let span = shape - IVec3::ONE;
            let fixed = (last - first).cmple(span);
            // Keep every occupied cell in place on axes that fit. A free
            // camera can still leave the volume, with room to fade first.
            let guard = Vec3::splat(4.0);
            let resting = (first - (span - (last - first)) / 2_i32).as_vec3();
            let start = center - span.as_vec3();
            let anchored = resting.clamp(start - guard, center + guard);
            let scrolling = center - span.as_vec3() * 0.5;
            let low = Vec3::select(fixed, anchored, scrolling).round().as_ivec3();
            // Use the intersection of possible rounded windows. At a
            // torus wrap the retiring and incoming rows both have zero
            // influence. Authored edges retain full interpolation support.
            *support = [
                Vec3::select(fixed, start - guard, scrolling) + Vec3::splat(0.5),
                Vec3::select(fixed, center + guard, scrolling) + span.as_vec3() - Vec3::splat(0.5),
            ];
            if low == *minimum {
                continue;
            }
            // Crossing a level or respawning beyond the near footprint
            // deserves the same prompt initialization as a newly loaded map.
            if level == 0 && (low.cmpge(*minimum + shape) | minimum.cmpge(low + shape)).any() {
                self.burst = 3;
            }
            let initialized = *minimum != IVec3::splat(i32::MIN);
            *minimum = low;
            let base = if level == 0 { 0 } else { near };
            for index in 0_i32..cell_count {
                let local = IVec3::new(
                    index % shape.x,
                    (index / shape.x) % shape.y,
                    index / (shape.x * shape.y),
                );
                let cell = low + local;
                let Some(site) = self.slots.get_mut(slot_index(base, shape, cell)) else {
                    continue;
                };
                // Room membership is fixed for this field, including empty cells.
                if initialized && site.cell == cell {
                    continue;
                }
                let point = (cell.as_vec3() + CENTER) * step;
                let inside = |room: &Aabb| {
                    point.cmpge(Vec3::from_array(room.min)).all()
                        && point.cmple(Vec3::from_array(room.max)).all()
                };
                let active = self.rooms.iter().any(inside)
                    || (inside(&self.coverage.recesses)
                        && self.recesses.contains(&self.rooms, point));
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
        if self.lower != previous {
            let extent = self
                .slots
                .iter()
                .filter(|s| s.active)
                .fold(Aabb::EMPTY, |bounds, s| bounds.expanded(s.point.to_array()));
            if !extent.is_empty() {
                let lo = Vec3::from_array(extent.min);
                let hi = Vec3::from_array(extent.max);
                // The GPU also forms an offset as (base - point) + tap * step.
                // Allow for the two-cell extension, rounding the site on both
                // devices and cancellation of the two terms at the receiver.
                let scale = lo.abs().max(hi.abs()) + self.profile.step(1) * 3.0;
                let guard = scale * (16.0 * f32::EPSILON);
                self.site_bounds = [lo - guard, hi + guard];
            }
        }
    }

    pub fn initialized(&self) -> bool {
        self.lower[0] != IVec3::splat(i32::MIN)
    }

    // The first picture must not expose partially installed neighbours.
    // Give it a guard of two cells for the biased interpolation footprints.
    // The remaining volume converges in the ordinary background rotation.
    pub fn prime(&mut self, eye: Vec3, frustum: &Frustum) {
        self.frame = 1;
        self.scroll(eye);
        self.jobs.clear();
        self.active = 0;
        self.switched = 0;
        for site in self.slots.iter_mut().filter(|site| site.active) {
            self.active = self.active.saturating_add(1);
            let outer = site.flags & COARSE;
            let pitch = self.profile.step(usize::from(outer != 0));
            if !frustum.intersects_aabb(&Aabb {
                min: pitch.mul_add(Vec3::splat(-2.0), site.point).to_array(),
                max: pitch.mul_add(Vec3::splat(2.0), site.point).to_array(),
            }) {
                continue;
            }
            let flags = outer | MOVED | ALL_SECTORS;
            self.jobs.push(
                site.cell
                    .extend(i32::try_from(flags).unwrap_or_default())
                    .to_array(),
            );
            site.flags = outer;
            site.samples = CONVERGED;
            site.last = self.frame;
        }
        self.complete = self.jobs.len();
    }

    /// Motion and switches refresh all eight angular strata together. Extra
    /// trace groups follow the ordinary group for each job, in probe order.
    pub fn trace_groups(&self) -> u32 {
        let extra = self
            .complete
            .saturating_mul(usize::from(PHASES.saturating_sub(1)));
        u32::try_from(self.jobs.len().saturating_add(extra)).unwrap_or_default()
    }

    /// Evaluate switched sites once before their neighbours sample
    /// them, so later bounces respond in the same frame.
    pub fn switch_groups(&self) -> [u32; 2] {
        [
            u32::try_from(self.switched).unwrap_or_default(),
            u32::from(PHASES),
        ]
    }

    /// Decreasing urgency with range never overrules unbounded update age.
    /// Even probes behind the camera participate in off-screen bounce.
    pub fn schedule(&mut self, eye: Vec3, frustum: &Frustum, capture_due: bool) {
        self.frame = self.frame.wrapping_add(1);
        let previous = self.lower;
        self.scroll(eye);
        self.candidates.clear();
        self.jobs.clear();
        self.complete = 0;
        self.switched = 0;
        self.active = 0;
        let mut foreground = 0_usize;
        let mut maintenance = true;
        let mut moving = 0_usize;
        let mut overdue = 0_usize;
        let mut switched = 0_usize;
        let axis = frustum.perspective_direction();
        // Express priority in frames of work. A full refresh can take
        // much longer in a large building than in a single room.
        let sweep = self
            .slots
            .len()
            .checked_div(self.profile.updates)
            .unwrap_or_default();
        let cycle = f32::from(u16::try_from(sweep).unwrap_or(u16::MAX)).max(32.0);
        for (index, site) in self
            .slots
            .iter_mut()
            .enumerate()
            .filter(|(_, site)| site.active)
        {
            self.active = self.active.saturating_add(1);
            let age = self.frame.wrapping_sub(site.last);
            let near = site.flags & COARSE == 0;
            let changed = site.flags & (RESET | MOVED) != 0;
            // Even a visible, important site cannot qualify before this age.
            let earliest = if near {
                NEAR_REFRESH
            } else {
                BACKGROUND_REFRESH
            };
            if !changed && site.samples >= CONVERGED && age < earliest {
                continue;
            }
            let seen = site.supports_view(frustum, self.profile.step(usize::from(!near)));
            // Nearby sites also feed the later bounce from surfaces just
            // outside the frustum. Give them time to exchange radiance
            // before the camera moves through their interpolation cells.
            let range = site.point.distance(eye);
            let proximity = (1.0 - range / (8.0 * self.profile.spacing[0])).max(0.0);
            let important = seen || proximity > 0.0;
            let refining = site.samples < if important { CONVERGED } else { PHASES };
            let refresh = if seen { earliest } else { BACKGROUND_REFRESH };
            if !changed && !refining && age < refresh {
                continue;
            }
            if seen && site.influence >= 0.5 {
                switched = switched.saturating_add(1);
            }
            if seen && (changed || refining) {
                foreground = foreground.saturating_add(1);
            }
            maintenance &= !changed && !refining;
            let wait = f32::from(u16::try_from(age).unwrap_or(u16::MAX));
            let interest = if seen {
                1.0
            } else if site.samples == 0 {
                // Seed the background before nearby sites spend another
                // rotation refining. Turning must not expose empty cells.
                proximity.mul_add(0.35, 0.65)
            } else {
                proximity.mul_add(0.70, 0.30)
            };
            // Service genuine changes before refinement. Prefer strong
            // light changes, then rotate through other dirty sites.
            // The bounded bonuses cannot starve an older offscreen update.
            let benefit = if site.samples == 0 {
                2.0_f32.mul_add(cycle, if near { 0.0 } else { 4.0 })
            } else if changed {
                // At distance, prioritize the centre of the view. Nearby
                // sites can cover much of the screen even at the edge
                // of the frustum, so preserve their proximity priority.
                let mut influence = site.influence;
                if influence > 0.0 && axis != Vec3::ZERO && range > 0.0 {
                    let [x, y, z] = site.point.to_array();
                    let relative = Vec3::new(x - eye.x, y - eye.y, z - eye.z);
                    let cosine = (axis.dot(relative) / range).clamp(0.0, 1.0);
                    let projected = cosine * cosine * cosine;
                    influence *= proximity.mul_add(1.0 - projected, projected);
                }
                32.0_f32.mul_add(wait.min(8.0), influence.mul_add(16.0, 3.0) * cycle)
            } else if site.samples < PHASES {
                proximity.mul_add(0.5, 1.5) * cycle
            } else if refining {
                (1.0 + proximity) * cycle
            } else {
                0.0
            };
            let priority =
                wait.mul_add(0.25 + interest, interest * (benefit + 40.0 / (1.0 + range)));
            let motion_age = site.age_motion();
            moving = moving.saturating_add(usize::from(motion_age != 0));
            overdue = overdue.saturating_add(usize::from(motion_age > MOTION_FRAMES));
            self.candidates.push(Candidate {
                index,
                priority,
                motion_age,
            });
        }
        if self.ready_to_update(maintenance, capture_due && previous == self.lower) {
            self.schedule_candidates(foreground, switched, moving, overdue);
        }
    }

    // A periodic sweep can collide with every other planar capture.
    // Defer only settled work, and never defer it twice in a row.
    fn ready_to_update(&mut self, maintenance: bool, yield_to_capture: bool) -> bool {
        let deferred = std::mem::take(&mut self.maintenance_due);
        if self.burst != 0 || !maintenance || deferred {
            return true;
        }
        if !self.frame.is_multiple_of(self.profile.maintenance_period) {
            return false;
        }
        self.maintenance_due = yield_to_capture && !self.candidates.is_empty();
        !self.maintenance_due
    }

    fn schedule_candidates(
        &mut self,
        foreground: usize,
        switched: usize,
        moving: usize,
        overdue: usize,
    ) {
        let count = if self.burst != 0 || foreground > self.profile.updates {
            // Keep the visible part of a switched light together. Use
            // only slots already admitted in the fixed dispatch buffer.
            self.profile.burst.max(switched).min(MAX_UPDATES)
        } else {
            self.profile.updates
        };
        if self.burst == 0 && moving > self.profile.updates {
            self.spread_motion(moving);
        }
        self.select_updates(count, overdue);
        self.burst = self.burst.saturating_sub(1);
        self.fill_jobs();
    }

    fn select_updates(&mut self, count: usize, overdue: usize) {
        if self.candidates.len() <= count {
            return;
        }
        // Releasing a deferred site to ordinary priority alone can
        // leave a vacated surface behind the eye waiting through an
        // entire crowd animation. After the distribution window,
        // rotate the oldest changes through at most one third of the
        // existing budget. Preserve switch and first-view bursts.
        let reserve = if self.burst == 0 {
            overdue.min(count.div_ceil(usize::from(MOTION_FRAMES)))
        } else {
            0
        };
        if reserve != 0 {
            let _oldest = self
                .candidates
                .select_nth_unstable_by(reserve, Candidate::oldest_motion);
        }
        let (_, remaining) = self.candidates.split_at_mut(reserve);
        let _boundary = remaining
            .select_nth_unstable_by(count.saturating_sub(reserve), Candidate::priority_order);
        self.candidates.truncate(count);
    }

    // Smooth a crowd's repeated motion across at most three ordinary
    // batches where capacity permits. Prefer the oldest pending sites,
    // then visible and nearby support. A deadline releases the remaining
    // work to normal scheduling even under continuous invalidation.
    // Spare slots stay available for first coverage and refinement.
    fn spread_motion(&mut self, moving: usize) {
        let batch = self
            .profile
            .updates
            .max(moving.div_ceil(usize::from(MOTION_FRAMES)));
        let _boundary = self
            .candidates
            .select_nth_unstable_by(batch, Candidate::oldest_motion);
        let mut admitted = 0_usize;
        self.candidates.retain(|work| {
            if work.motion_age == 0 {
                return true;
            }
            admitted = admitted.saturating_add(1);
            admitted <= batch || work.motion_age >= MOTION_FRAMES
        });
    }

    fn fill_jobs(&mut self) {
        for candidate in &self.candidates {
            if let Some(site) = self.slots.get_mut(candidate.index) {
                let index = self.jobs.len();
                self.jobs.push(
                    site.cell
                        .extend(i32::try_from(site.flags).unwrap_or_default())
                        .to_array(),
                );
                site.last = self.frame;
                site.samples = if site.needs_full_update() {
                    // Keep these jobs first so the extra groups need no index buffer.
                    self.jobs.swap(self.complete, index);
                    if site.flags & RESET != 0 {
                        self.jobs.swap(self.switched, self.complete);
                        self.switched = self.switched.saturating_add(1);
                    }
                    self.complete = self.complete.saturating_add(1);
                    PHASES
                } else if site.flags & (RESET | MOVED) != 0 {
                    1
                } else {
                    site.samples.saturating_add(1)
                };
                site.motion_age = 0;
                site.influence = 0.0;
                site.flags &= COARSE;
            }
        }
    }
}
