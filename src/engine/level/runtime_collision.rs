//! Owned runtime collision models and their bounded compiled codecs.
//! Authoring definitions remain in the parent; public level paths are reexported.

mod ceiling;
mod ladders;
mod mesh;
mod physics;
mod water;

pub use ceiling::WalkableCeiling;
pub use ladders::{Ladder, Ladders};
pub use water::{WaterSample, WaterVolume, WaterVolumes};

pub use mesh::MeshClearance;
pub use physics::PhysicalPatch;

use super::{
    ArchitectureBox, CeilingProfileDef, FlightPart, FloorRect, LevelDef, LevelSurfaces,
    MIN_STRUCTURE_M, ROOM_EDGE_EPS_M, RampSurface, StairSurface, WallAxis,
};
use crate::engine::collision::WallAabb;
use crate::engine::package::binary::{Reader, Writer};

/// One floor region resolved into the walkable surface model.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WalkableRegion {
    x0: f32,
    x1: f32,
    z0: f32,
    z1: f32,
    /// World Y of the walkable surface inside the region.
    y: f32,
}

/// One ramp resolved into the walkable surface model.
///
/// It owns the ramp's [`RampSurface`] and its room's floor plane and answers
/// with `floor_y + surface.offset_at(...)`, so the controller resolves the exact
/// arithmetic the renderer used.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WalkableRamp {
    surface: RampSurface,
    floor_y: f32,
    /// Derived from the placement, not a change to the compiled floor wire format.
    belt: Option<usize>,
    overlay: bool,
}

const fn outward(axis: WallAxis) -> [glam::Vec2; 2] {
    match axis {
        WallAxis::X => [glam::Vec2::NEG_X, glam::Vec2::X],
        WallAxis::Z => [glam::Vec2::NEG_Y, glam::Vec2::Y],
    }
}

impl WalkableRamp {
    /// World Y of the sloped surface at `(x, z)`.
    fn height_at(&self, x: f32, z: f32) -> f32 {
        self.floor_y + self.surface.offset_at(x, z)
    }

    fn backing(&self, area: FloorRect) -> f32 {
        self.floor_y
            .min(self.height_at(area.x0, area.z0))
            .min(self.height_at(area.x1, area.z1))
    }

    fn body_limit(&self, head: f32) -> f32 {
        if self.overlay {
            head + crate::engine::escalator::SHELL_DEPTH
        } else {
            f32::INFINITY
        }
    }

    fn crossing(&self, start: f32, end: f32, y: f32) -> Option<f32> {
        let rise = self.surface.rise();
        (rise.abs() > crate::engine::collision::CONTACT_EPS).then(|| {
            let fraction = ((y - self.floor_y - self.surface.base_offset()) / rise).clamp(0.0, 1.0);
            (end - start).mul_add(fraction, start)
        })
    }

    fn for_each_body_barrier(
        &self,
        part: FlightPart,
        feet: f32,
        height: f32,
        step: f32,
        visit: &mut impl FnMut(&WallAabb, glam::Vec2),
    ) {
        let threshold = feet + step + crate::engine::collision::CONTACT_EPS;
        let backing = self.backing(part.prism);
        let limit = self.body_limit(feet + height);
        if feet + height <= backing + crate::engine::collision::CONTACT_EPS
            || self.floor_y + self.surface.high_offset() <= threshold
            || self.floor_y + self.surface.low_offset() >= limit
        {
            return;
        }
        let axis = self.surface.axis();
        let (run, across) = part.area.spans(axis);
        let ((start, end), _) = FloorRect::new(self.surface.bounds()).spans(axis);
        let rise = self.surface.rise();
        let crossing = self.crossing(start, end, threshold).unwrap_or(start);
        let ceiling = self.crossing(start, end, limit);
        let [backward, forward] = outward(axis);
        let [left, right] = outward(axis.perpendicular());
        let face = |a, b, width, depth| match axis {
            WallAxis::X => WallAabb::with_y(a, backing, b, width, 0.0, depth),
            WallAxis::Z => WallAabb::with_y(b, backing, a, depth, 0.0, width),
        };
        let end_face = |at| face(at, across.0, 0.0, across.1 - across.0);
        // The feet plane through a wedge also blocks an airborne approach
        // from inside its footprint. Emit a contour at a subdivision once.
        let interior = |at| at > start && at < end && at >= run.0 && at < run.1;
        if step <= 0.0 && interior(crossing) {
            visit(
                &end_face(crossing),
                if rise > 0.0 { backward } else { forward },
            );
        }
        if self.overlay
            && let Some(at) = ceiling.filter(|&at| interior(at))
        {
            visit(&end_face(at), if rise > 0.0 { forward } else { backward });
        }
        let (low, high) = if rise > 0.0 {
            (crossing, ceiling.unwrap_or(end))
        } else if rise < 0.0 {
            (ceiling.unwrap_or(start), crossing)
        } else {
            (start, end)
        };
        let low_at = run.0.max(low);
        let high_at = run.1.min(high);
        if low_at < high_at {
            for ((at, normal), edge) in [(across.0, left), (across.1, right)]
                .into_iter()
                .zip(part.edges(axis.perpendicular()))
            {
                if edge {
                    visit(&face(low_at, at, high_at - low_at, 0.0), normal);
                }
            }
        }
        for ((at, normal), edge) in [(run.0, backward), (run.1, forward)]
            .into_iter()
            .zip(part.edges(axis))
        {
            let top = match axis {
                WallAxis::X => self.height_at(at, across.0),
                WallAxis::Z => self.height_at(across.0, at),
            };
            if edge && top > threshold && top < limit {
                visit(&end_face(at), normal);
            }
        }
    }

    fn underside(&self, point: glam::Vec2, radius: f32, feet: f32, square: bool) -> Option<f32> {
        if !self.overlay {
            return None;
        }
        let (x0, x1, z0, z1) = self.surface.bounds();
        let x = point.x.clamp(x0, x1);
        let z = point.y.clamp(z0, z1);
        let dx = (x - point.x).abs();
        let dz = (z - point.y).abs();
        if (if square { dx.max(dz) } else { dx.hypot(dz) }) >= radius {
            return None;
        }
        let low_x = (point.x - radius).clamp(x0, x1);
        let high_x = (point.x + radius).clamp(x0, x1);
        let low_z = (point.y - radius).clamp(z0, z1);
        let high_z = (point.y + radius).clamp(z0, z1);
        let bottom = self
            .height_at(low_x, low_z)
            .min(self.height_at(high_x, high_z))
            - crate::engine::escalator::SHELL_DEPTH;
        (bottom > feet + crate::engine::collision::CONTACT_EPS).then_some(bottom)
    }
}

/// One staircase resolved into the walkable surface model.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WalkableStair {
    surface: StairSurface,
    floor_y: f32,
}

impl WalkableStair {
    /// World Y of the stepped surface at `(x, z)` (the rendered treads).
    fn height_at(&self, x: f32, z: f32) -> f32 {
        self.floor_y + self.surface.offset_at(x, z)
    }

    /// World Y of the surface the controller walks at `(x, z)`: the line
    /// through the nosings ([`StairSurface::pitch_offset_at`]).
    fn pitch_height_at(&self, x: f32, z: f32) -> f32 {
        self.floor_y + self.surface.pitch_offset_at(x, z)
    }

    fn tread_height(&self, index: u32) -> f32 {
        self.floor_y + self.surface.tread_offset(index)
    }

    fn face(&self, run: (f32, f32), across: (f32, f32), y: (f32, f32)) -> WallAabb {
        let (x, z, width, depth) = match self.surface.axis() {
            WallAxis::X => (run.0, across.0, run.1 - run.0, across.1 - across.0),
            WallAxis::Z => (across.0, run.0, across.1 - across.0, run.1 - run.0),
        };
        WallAabb::with_y(x, y.0, z, width, y.1 - y.0, depth)
    }

    /// Exact closed tread sides, front risers and the flight's far end.
    /// Only the outward face blocks entry; legal step-up and inside exits stay
    /// governed by the same pitch line and step allowance as ordinary walking.
    fn for_each_body_barrier(
        &self,
        part: FlightPart,
        feet: f32,
        height: f32,
        step: f32,
        visit: &mut impl FnMut(&WallAabb, glam::Vec2),
    ) {
        let backing = self.floor_y + self.surface.base_offset().min(0.0);
        let head = feet + height - crate::engine::collision::CONTACT_EPS;
        if head <= backing {
            return;
        }
        let tolerance = if step > 0.0 {
            crate::engine::collision::STEP_EPS
        } else {
            crate::engine::collision::CONTACT_EPS
        };
        let threshold = feet + step + tolerance;
        let axis = self.surface.axis();
        let (run, across) = part.area.spans(axis);
        let [backward, forward] = outward(axis);
        let [left, right] = outward(axis.perpendicular());
        let [low, high] = part.edges(axis);
        let (front, back, foot, head_edge) = if self.surface.reversed() {
            (forward, backward, high, low)
        } else {
            (backward, forward, low, high)
        };
        for index in self.surface.treads_in(run) {
            let top = self.tread_height(index);
            if top <= threshold {
                continue;
            }
            let tread = self.surface.tread_span(index);
            let (start, end) = (run.0.max(tread.0), run.1.min(tread.1));
            if start >= end {
                continue;
            }
            let (riser_at, back_at, at_foot, at_back, on_riser) = if self.surface.reversed() {
                (end, start, end >= run.1, start <= run.0, end >= tread.1)
            } else {
                (start, end, start <= run.0, end >= run.1, start <= tread.0)
            };
            for ((at, normal), edge) in [(across.0, left), (across.1, right)]
                .into_iter()
                .zip(part.edges(axis.perpendicular()))
            {
                if edge {
                    visit(&self.face((start, end), (at, at), (backing, top)), normal);
                }
            }
            if head_edge && at_back {
                visit(&self.face((back_at, back_at), across, (backing, top)), back);
            }
            let riser_bottom = if foot && at_foot {
                backing
            } else if on_riser && index > 0 {
                self.tread_height(index.saturating_sub(1))
            } else {
                continue;
            };
            // Grounded pitch-line walking may span multiple short treads with
            // its leading disc. Each legal riser is still an ordinary step;
            // airborne bodies must instead clear that riser's actual top.
            if riser_bottom < head
                && (step <= 0.0 || top - riser_bottom > step + crate::engine::collision::STEP_EPS)
            {
                visit(
                    &self.face((riser_at, riser_at), across, (riser_bottom, top)),
                    front,
                );
            }
        }
    }
}

/// One room of the walkable surface model.
#[derive(Debug, Clone, PartialEq)]
struct WalkableRoom {
    x0: f32,
    x1: f32,
    z0: f32,
    z1: f32,
    floor_y: f32,
    /// Ramps resolved against this room, in authored order (later wins).
    ramps: Vec<WalkableRamp>,
    /// Staircases resolved against this room, in authored order (later wins).
    stairs: Vec<WalkableStair>,
    /// Regions resolved against this room, in authored order (later wins).
    regions: Vec<WalkableRegion>,
}

impl WalkableRoom {
    const fn bounds(&self) -> FloorRect {
        FloorRect::new((self.x0, self.x1, self.z0, self.z1))
    }

    /// Resolve flat ownership over the actual contact area, including
    /// strips narrower than the spacing between hull probes.
    fn flat_support(&self, window: FloorRect, max_y: f32) -> Option<f32> {
        let area = self.bounds().intersection(window)?;
        let mut best = None;
        let flights = self
            .ramps
            .iter()
            .filter(|r| !r.overlay)
            .map(|r| r.surface.bounds())
            .chain(self.stairs.iter().map(|s| s.surface.bounds()));
        let region_bounds = |r: &WalkableRegion| (r.x0, r.x1, r.z0, r.z1);
        let mut consider = |candidate: FloorRect, height: f32, later: &[WalkableRegion]| {
            if height > max_y || best.is_some_and(|y| y >= height) {
                return;
            }
            let masks = flights.clone().chain(later.iter().map(region_bounds));
            candidate.visible_prisms(masks, |_| best = Some(height));
        };
        for (index, region) in self.regions.iter().enumerate().rev() {
            if let Some(visible) = area.intersection(FloorRect::new(region_bounds(region))) {
                consider(
                    visible,
                    region.y,
                    self.regions
                        .get(index.saturating_add(1)..)
                        .unwrap_or_default(),
                );
            }
        }
        consider(area, self.floor_y, &self.regions);
        best
    }

    fn later_ramps(&self, index: usize) -> impl Iterator<Item = (f32, f32, f32, f32)> + Clone {
        self.ramps
            .iter()
            .skip(index.saturating_add(1))
            .filter(|other| !other.overlay)
            .map(|other| other.surface.bounds())
    }

    fn ramp_parts<'a>(
        &'a self,
        window: FloorRect,
        mut visit: impl FnMut(&'a WalkableRamp, FlightPart),
    ) {
        for (index, ramp) in self.ramps.iter().enumerate() {
            let bounds = FloorRect::new(ramp.surface.bounds());
            if window.intersection(bounds).is_none() {
                continue;
            }
            // Overlay lanes deliberately keep both the belt and the floor
            // below. Their independently supported strips can span a void.
            let carrier = if ramp.overlay { bounds } else { self.bounds() };
            let later = self
                .later_ramps(index)
                .take(if ramp.overlay { 0 } else { usize::MAX });
            bounds.visible_parts(later, |part| {
                if let Some(area) = part.in_room(carrier) {
                    visit(ramp, area);
                }
            });
        }
    }

    fn stair_parts<'a>(
        &'a self,
        window: FloorRect,
        mut visit: impl FnMut(&'a WalkableStair, FlightPart),
    ) {
        for (index, stair) in self.stairs.iter().enumerate() {
            let bounds = FloorRect::new(stair.surface.bounds());
            if window.intersection(bounds).is_none() {
                continue;
            }
            let later = self
                .stairs
                .iter()
                .skip(index.saturating_add(1))
                .map(|other| other.surface.bounds());
            bounds.visible_parts(later, |part| {
                if let Some(area) = part.in_room(self.bounds()) {
                    visit(stair, area);
                }
            });
        }
    }
}

impl FloorRect {
    /// Conservative candidates for the whole sweep. Include contact at
    /// either endpoint, even where adding the tolerance rounds away.
    pub(crate) fn swept(from: glam::Vec2, to: glam::Vec2, radius: f32) -> Self {
        let half = radius + crate::engine::collision::CONTACT_EPS;
        Self::new((
            (from.x.min(to.x) - half).next_down(),
            (from.x.max(to.x) + half).next_up(),
            (from.y.min(to.y) - half).next_down(),
            (from.y.max(to.y) + half).next_up(),
        ))
    }

    pub(crate) fn around(point: glam::Vec2, half: f32) -> Self {
        Self::new((
            point.x - half,
            point.x + half,
            point.y - half,
            point.y + half,
        ))
    }
}

/// Owned, allocation-light floor model the player controller samples while
/// walking.
///
/// It is built once per level from the same [`LevelSurfaces`] queries the mesh
/// and collision use, so the height the player stands on is by construction the
/// height that was rendered. The player position is the only per-frame input;
/// the lookup is a linear scan over the level's rooms (bounded at 500 by the
/// loader) followed by that room's regions.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WalkableFloor {
    rooms: Vec<WalkableRoom>,
    // Query metadata only. The existing box owns every physical contact.
    // Rebuilt from authenticated source for compiled worlds.
    deck_tops: Vec<ArchitectureBox>,
    /// AI-only landing surfaces; omitted from the player/compiled collision floor.
    cabins: Vec<crate::engine::elevator::CabinFrame>,
}

fn deck_height(deck: &ArchitectureBox, x: f32, z: f32) -> Option<f32> {
    ((deck.min[0]..=deck.max[0]).contains(&x) && (deck.min[2]..=deck.max[2]).contains(&z))
        .then_some(deck.max[1])
}

enum Support<'a> {
    Room(&'a WalkableRoom),
    Overlay(&'a WalkableRamp),
    Deck(&'a ArchitectureBox),
}

impl Support<'_> {
    fn height(&self, x: f32, z: f32) -> Option<f32> {
        match self {
            Self::Room(room) => WalkableFloor::room_height_at(room, x, z, StairSampling::Stepped),
            Self::Overlay(ramp) => ramp.surface.contains(x, z).then(|| ramp.height_at(x, z)),
            Self::Deck(deck) => deck_height(deck, x, z),
        }
    }
}

/// Which vertical surface a staircase answers with.
///
/// The rendered treads and the controller's walking surface differ: the mesh,
/// the floor atlas and prop placement need the exact stepped geometry, while a
/// player must move continuously from one tread to the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StairSampling {
    /// The rendered treads: the step the point is on.
    Stepped,
    /// The line through the flight's nosings, level on the top tread.
    PitchLine,
}

enum RoomSurface<'a> {
    Flat(f32),
    Ramp(&'a WalkableRamp),
    Stair(&'a WalkableStair),
}

struct HullContact<'a> {
    height: f32,
    normal: glam::Vec3,
    surface: RoomSurface<'a>,
}

impl RoomSurface<'_> {
    fn height_at(&self, x: f32, z: f32, sampling: StairSampling) -> f32 {
        match self {
            Self::Flat(y) => *y,
            Self::Ramp(ramp) => ramp.height_at(x, z),
            Self::Stair(stair) => match sampling {
                StairSampling::Stepped => stair.height_at(x, z),
                StairSampling::PitchLine => stair.pitch_height_at(x, z),
            },
        }
    }

    fn is_graded(&self, x: f32, z: f32) -> bool {
        match self {
            Self::Flat(_) => false,
            Self::Ramp(ramp) => ramp.surface.rise().abs() > crate::engine::collision::CONTACT_EPS,
            Self::Stair(stair) => {
                // The pitch line levels off on the final tread.
                let surface = &stair.surface;
                surface.step_index(surface.fraction_at(x, z))
                    < surface.step_count().saturating_sub(1)
            }
        }
    }
}

mod support;

impl WalkableFloor {
    /// Retained room and nested surface storage for the prepared-world cache.
    #[must_use]
    pub(crate) fn retained_heap_bytes(&self) -> usize {
        self.rooms
            .iter()
            .fold(
                self.rooms
                    .capacity()
                    .saturating_mul(std::mem::size_of::<WalkableRoom>()),
                |bytes, room| {
                    bytes
                        .saturating_add(
                            room.ramps
                                .capacity()
                                .saturating_mul(std::mem::size_of::<WalkableRamp>()),
                        )
                        .saturating_add(
                            room.stairs
                                .capacity()
                                .saturating_mul(std::mem::size_of::<WalkableStair>()),
                        )
                        .saturating_add(
                            room.regions
                                .capacity()
                                .saturating_mul(std::mem::size_of::<WalkableRegion>()),
                        )
                },
            )
            .saturating_add(
                self.deck_tops
                    .capacity()
                    .saturating_mul(std::mem::size_of::<ArchitectureBox>()),
            )
            .saturating_add(
                self.cabins
                    .capacity()
                    .saturating_mul(std::mem::size_of::<crate::engine::elevator::CabinFrame>()),
            )
    }

    /// Builds the walkable surface model for a level.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let surfaces = LevelSurfaces::new(level);
        let tread_strips = escalator_strips(level, &surfaces);
        let mut rooms = Vec::with_capacity(surfaces.rooms().len());
        for (index, room) in surfaces.rooms().iter().enumerate() {
            let (x0, x1, z0, z1) = room.bounds();
            let floor_y = if room.floor_y.is_finite() {
                room.floor_y
            } else {
                0.0
            };
            let regions = surfaces
                .regions_for_room(room)
                .into_iter()
                .map(|region| {
                    let (rx0, rx1, rz0, rz1) = region.bounds();
                    WalkableRegion {
                        x0: rx0,
                        x1: rx1,
                        z0: rz0,
                        z1: rz1,
                        y: floor_y + region.offset(),
                    }
                })
                .collect();
            let ramps = surfaces
                .ramps_for_room(room)
                .into_iter()
                .map(|ramp| WalkableRamp {
                    surface: ramp.surface(),
                    floor_y,
                    belt: None,
                    overlay: false,
                })
                .chain(
                    tread_strips
                        .iter()
                        .filter(|(_, strip)| strip.room == index)
                        .map(|&(slot, strip)| WalkableRamp {
                            surface: strip.surface,
                            floor_y,
                            belt: Some(slot),
                            overlay: strip.overlay,
                        }),
                )
                .collect();
            let stairs = surfaces
                .stairs_for_room(room)
                .into_iter()
                .map(|stair| WalkableStair {
                    surface: stair.surface(),
                    floor_y,
                })
                .collect();
            rooms.push(WalkableRoom {
                x0,
                x1,
                z0,
                z1,
                floor_y,
                ramps,
                stairs,
                regions,
            });
        }
        Self {
            rooms,
            deck_tops: level
                .void_walls
                .iter()
                .filter_map(super::VoidWallDef::deck_box)
                .collect(),
            cabins: Vec::new(),
        }
    }

    /// PCL1 stores belt geometry as ordinary ramps and deck slabs as
    /// solids. Reattach these semantic tags before route or live sampling.
    pub(crate) fn bind_supports(&mut self, level: &LevelDef) {
        self.bind_escalator_lanes(level);
        self.deck_tops = level
            .void_walls
            .iter()
            .filter_map(super::VoidWallDef::deck_box)
            .collect();
    }

    fn deck_heights(&self, x: f32, z: f32) -> impl Iterator<Item = f32> + '_ {
        self.deck_tops
            .iter()
            .filter_map(move |deck| deck_height(deck, x, z))
    }

    /// Gather candidates for a dense batch of exact stepped queries. The
    /// borrow lasts only for this solve, so a moving deck or changed floor
    /// cannot leave a stale candidate set. The window is a broad phase only.
    pub(crate) fn support_window(
        &self,
        center: glam::Vec2,
    ) -> impl FnMut(f32, f32, f32) -> Option<f32> + '_ {
        let mut area = FloorRect::around(center, 2.0);
        let mut surfaces = Vec::new();
        self.gather_support(area, &mut surfaces);
        move |x, z, max_y| {
            if !(area.x0..=area.x1).contains(&x) || !(area.z0..=area.z1).contains(&z) {
                area = FloorRect::around(glam::Vec2::new(x, z), 2.0);
                self.gather_support(area, &mut surfaces);
            }
            surfaces
                .iter()
                .filter_map(|surface| surface.height(x, z))
                .filter(|height| *height <= max_y)
                .max_by(f32::total_cmp)
        }
    }

    fn gather_support<'a>(&'a self, area: FloorRect, out: &mut Vec<Support<'a>>) {
        let touches =
            |(x0, x1, z0, z1)| x1 >= area.x0 && x0 <= area.x1 && z1 >= area.z0 && z0 <= area.z1;
        out.clear();
        // Room inclusion has an epsilon and samples clamp to that room.
        // Keep its exact ramp, stair and region precedence in room_height_at.
        out.extend(
            self.rooms
                .iter()
                .filter(|room| {
                    touches((
                        room.x0 - ROOM_EDGE_EPS_M,
                        room.x1 + ROOM_EDGE_EPS_M,
                        room.z0 - ROOM_EDGE_EPS_M,
                        room.z1 + ROOM_EDGE_EPS_M,
                    ))
                })
                .map(Support::Room),
        );
        // Overlays can extend beyond the source room.
        out.extend(
            self.rooms
                .iter()
                .flat_map(|room| &room.ramps)
                .filter(|ramp| ramp.overlay && touches(ramp.surface.bounds()))
                .map(Support::Overlay),
        );
        out.extend(
            self.deck_tops
                .iter()
                .filter(|deck| touches((deck.min[0], deck.max[0], deck.min[2], deck.max[2])))
                .map(Support::Deck),
        );
    }

    /// Reattaches lane identity to the certified floor surfaces after package
    /// decoding, without altering the compiled floor codec or older maps.
    fn bind_escalator_lanes(&mut self, level: &LevelDef) {
        let surfaces = LevelSurfaces::new(level);
        for (slot, strip) in escalator_strips(level, &surfaces) {
            if let Some(room) = self.rooms.get_mut(strip.room)
                && let Some(ramp) = room
                    .ramps
                    .iter_mut()
                    .rev()
                    .find(|ramp| ramp.surface == strip.surface)
            {
                ramp.belt = Some(slot);
                ramp.overlay = strip.overlay;
            }
        }
    }

    /// Navigation may walk into an open cabin. Live door colliders gate each
    /// landing; the player still uses the actual car floor at its current Y.
    #[must_use]
    pub fn with_elevator_landings(level: &LevelDef) -> Self {
        Self::from_level(level).including_landings(level)
    }

    pub(in crate::engine) fn including_landings(mut self, level: &LevelDef) -> Self {
        self.cabins.clear();
        for def in &level.elevators {
            for stop in def.stops.iter().filter(|s| s.is_landing()) {
                self.cabins.push(crate::engine::elevator::CabinFrame {
                    origin: def.point(0.0, stop.y, 0.0),
                    rotation_degrees: def.rotation_degrees,
                });
            }
        }
        self
    }

    /// True when the level contains no rooms at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    /// World Y of the walkable floor at `(x, z)`, or `None` outside every room.
    ///
    /// This is the *rendered* surface: on a staircase it answers with the tread
    /// the point is on, exactly like [`LevelSurfaces::floor_y_at`]. Use
    /// [`Self::walk_height_at`] for the surface a walking player's feet follow,
    /// which is continuous across a flight.
    ///
    /// The first room in level order containing the point wins, matching
    /// [`LevelSurfaces::floor_y_at`]; inside it a ramp or staircase covering the
    /// point wins over the last authored floor region, exactly as the surface
    /// queries resolve it.
    #[must_use]
    pub fn height_at(&self, x: f32, z: f32) -> Option<f32> {
        self.resolve_height_at(x, z, StairSampling::Stepped)
    }

    /// Rendered support of one room in level order, preserving its own ramp,
    /// stair and region ownership even under an overlapping upper storey.
    /// Diagnostics must not borrow the first room's slopes for every storey.
    #[must_use]
    pub(crate) fn height_in_room(&self, index: usize, x: f32, z: f32) -> Option<f32> {
        self.rooms
            .get(index)
            .and_then(|room| Self::room_height_at(room, x, z, StairSampling::Stepped))
    }

    /// World Y of the surface the player's feet follow while walking at
    /// `(x, z)`, or `None` outside every room.
    ///
    /// Resolves exactly like [`Self::height_at`] except on a staircase, where
    /// it answers with the line through the flight's nosings
    /// ([`StairSurface::pitch_offset_at`]). Sampling that line during movement
    /// makes the foot height rise and fall continuously from tread to tread
    /// instead of jumping one riser per boundary, while the rendered treads,
    /// collision rims and prop placement keep using the stepped surface.
    #[must_use]
    pub fn walk_height_at(&self, x: f32, z: f32) -> Option<f32> {
        self.resolve_height_at(x, z, StairSampling::PitchLine)
    }

    /// Closest continuous walking support within one permitted step of the
    /// current feet. Retains storey ownership for legacy scripted routes.
    #[must_use]
    pub fn walk_height_near(&self, x: f32, z: f32, feet: f32, step: f32) -> Option<f32> {
        if ![x, z, feet, step].iter().all(|value| value.is_finite()) || step < 0.0 {
            return None;
        }
        let mut nearest: Option<f32> = None;
        self.for_each_walk_surface(x, z, |height| {
            let delta = (height - feet).abs();
            if delta <= step + crate::engine::collision::STEP_EPS
                && nearest.is_none_or(|previous| delta < (previous - feet).abs())
            {
                nearest = Some(height);
            }
        });
        nearest
    }

    /// Visits every authored walking surface at a point, including stacked rooms.
    ///
    /// The compiler uses the same stair pitch line as physical movement. Room
    /// ownership is retained within each storey; duplicate adjoining surfaces
    /// are harmless and may be deduplicated by the caller.
    pub(crate) fn for_each_walk_surface(&self, x: f32, z: f32, mut visit: impl FnMut(f32)) {
        for room in &self.rooms {
            if let Some(height) = Self::room_height_at(room, x, z, StairSampling::PitchLine) {
                visit(height);
            }
            for ramp in room
                .ramps
                .iter()
                .filter(|ramp| ramp.overlay && ramp.surface.contains(x, z))
            {
                visit(ramp.height_at(x, z));
            }
        }
        self.deck_heights(x, z).for_each(&mut visit);
        for cabin in &self.cabins {
            let local = cabin.local(glam::Vec3::new(x, cabin.origin.y, z));
            if local.x.abs() <= 1.2 && local.z >= -0.2 && local.z <= 2.4 {
                visit(cabin.origin.y);
            }
        }
    }

    /// True when this exact storey's walking surface is a ramp or stair pitch.
    #[must_use]
    pub(crate) fn walk_surface_sloped(&self, x: f32, z: f32, y: f32) -> bool {
        self.rooms.iter().any(|room| {
            room.ramps.iter().any(|ramp| {
                ramp.overlay
                    && ramp.surface.contains(x, z)
                    && (ramp.height_at(x, z) - y).abs() <= crate::engine::collision::STEP_EPS
            }) || (Self::room_height_at(room, x, z, StairSampling::PitchLine)
                .is_some_and(|height| (height - y).abs() <= crate::engine::collision::STEP_EPS)
                && (room
                    .ramps
                    .iter()
                    .any(|ramp| !ramp.overlay && ramp.surface.contains(x, z))
                    || room.stairs.iter().any(|stair| stair.surface.contains(x, z))))
        })
    }

    /// Highest rendered floor no higher than `max_y`, across all storeys.
    ///
    /// Rendering retains authored room ownership. Physical contacts must also
    /// consider the other emitted floors in a stacked footprint: an unrelated
    /// upper floor must not hide a lower landing surface.
    #[must_use]
    pub fn height_below(&self, x: f32, z: f32, max_y: f32) -> Option<f32> {
        self.resolve_height_below(x, z, max_y, StairSampling::Stepped)
    }

    /// Room and ramp-edge support includes the feet disc beyond its centre.
    /// Stair walking remains centre-sampled so its first riser occurs at the
    /// actual flight foot, followed by the continuous nosing pitch line.
    #[must_use]
    pub fn height_below_disc(&self, point: glam::Vec2, radius: f32, max_y: f32) -> Option<f32> {
        let mut best = None;
        let window = FloorRect::around(point, radius);
        let mut offer = |x, z, y| {
            if point.distance_squared(glam::Vec2::new(x, z)) < radius * radius
                && y <= max_y
                && best.is_none_or(|previous| y > previous)
            {
                best = Some(y);
            }
        };
        for room in &self.rooms {
            let x = point.x.clamp(room.x0, room.x1);
            let z = point.y.clamp(room.z0, room.z1);
            if let Some(y) = Self::room_height_at(room, x, z, StairSampling::Stepped) {
                offer(x, z, y);
            }
            // A descending body's leading edge can land on a ramp even
            // while its centre still samples the lower floor beside it.
            room.ramp_parts(window, |ramp, part| {
                let rx = point.x.clamp(part.area.x0, part.area.x1);
                let rz = point.y.clamp(part.area.z0, part.area.z1);
                offer(rx, rz, ramp.height_at(rx, rz));
            });
        }
        best
    }

    /// Highest support touched by a fixed square hull. Explicit ramps and
    /// treads and flat regions are clipped to its whole rectangular footprint
    /// with the same last-owner precedence as point support.
    pub(crate) fn hull_support(
        &self,
        point: glam::Vec2,
        half: f32,
        max_y: f32,
    ) -> Option<(f32, glam::Vec3)> {
        self.hull_support_sampled(point, half, max_y, StairSampling::Stepped)
            .map(|contact| (contact.height, contact.normal))
    }

    /// Grounded support follows the stair nosings over the complete hull.
    /// Airborne contacts keep the real treads through `hull_support`.
    pub(crate) fn walking_hull_support(
        &self,
        point: glam::Vec2,
        half: f32,
        max_y: f32,
    ) -> Option<(f32, glam::Vec3)> {
        self.hull_support_sampled(point, half, max_y, StairSampling::PitchLine)
            .map(|contact| (contact.height, contact.normal))
    }

    pub(crate) fn walking_hull_support_with_belt(
        &self,
        point: glam::Vec2,
        half: f32,
        max_y: f32,
    ) -> Option<(f32, Option<usize>)> {
        self.hull_support_sampled(point, half, max_y, StairSampling::PitchLine)
            .map(|contact| {
                let belt = match contact.surface {
                    RoomSurface::Ramp(ramp) => ramp.belt,
                    RoomSurface::Stair(_) | RoomSurface::Flat(_) => None,
                };
                (contact.height, belt)
            })
    }

    /// Keep the owner selected over the hull. A second point probe at
    /// its centre can miss a slope or select a different painted flight.
    pub(super) fn supporting_flight(
        &self,
        point: glam::Vec2,
        half: f32,
        feet: f32,
        max_y: f32,
    ) -> Option<super::ground::FlightContact<'_>> {
        use super::ground::FlightContact;
        let contact = self.hull_support_sampled(point, half, max_y, StairSampling::PitchLine)?;
        if (contact.height - feet).abs() > crate::engine::collision::CONTACT_EPS {
            return None;
        }
        match contact.surface {
            RoomSurface::Ramp(ramp) if ramp.overlay || ramp.belt.is_some() => {
                Some(FlightContact::Belt)
            }
            RoomSurface::Ramp(ramp) => Some(FlightContact::Ramp(&ramp.surface)),
            RoomSurface::Stair(stair) => Some(FlightContact::Stair(&stair.surface)),
            RoomSurface::Flat(_) => None,
        }
    }

    pub(crate) fn escalator_under_point(&self, feet: glam::Vec3) -> Option<usize> {
        let eps = crate::engine::escalator::SUPPORT_EPS;
        if let Some(slot) = self
            .rooms
            .iter()
            .flat_map(|room| &room.ramps)
            .find_map(|ramp| {
                (ramp.overlay
                    && ramp.surface.contains(feet.x, feet.z)
                    && (ramp.height_at(feet.x, feet.z) - feet.y).abs() <= eps)
                    .then_some(ramp.belt)
                    .flatten()
            })
        {
            return Some(slot);
        }
        let room = self.rooms.iter().find(|room| {
            Self::room_height_at(room, feet.x, feet.z, StairSampling::PitchLine)
                .is_some_and(|height| (height - feet.y).abs() <= eps)
        })?;
        room.ramps
            .iter()
            .rev()
            .find(|ramp| ramp.surface.contains(feet.x, feet.z))?
            .belt
    }

    fn hull_support_sampled(
        &self,
        point: glam::Vec2,
        half: f32,
        max_y: f32,
        sampling: StairSampling,
    ) -> Option<HullContact<'_>> {
        let mut best: Option<HullContact<'_>> = None;
        let mut offer = |height: f32, normal: glam::Vec3, surface| {
            if height <= max_y && best.as_ref().is_none_or(|current| height >= current.height) {
                best = Some(HullContact {
                    height,
                    normal,
                    surface,
                });
            }
        };
        for room in &self.rooms {
            let window = FloorRect::around(point, half);
            if window.intersection(room.bounds()).is_none() {
                continue;
            }
            if let Some(height) = room.flat_support(window, max_y) {
                offer(height, glam::Vec3::Y, RoomSurface::Flat(height));
            }
            room.ramp_parts(window, |ramp, part| {
                let Some(area) = part.area.intersection(window) else {
                    return;
                };
                let height = ramp
                    .height_at(area.x0, area.z0)
                    .max(ramp.height_at(area.x1, area.z1));
                // Clipping changes the extent, never the authored pitch.
                let gradient = ramp.surface.rise() / ramp.surface.length();
                let normal = match ramp.surface.axis() {
                    WallAxis::X => glam::Vec3::new(-gradient, 1.0, 0.0),
                    WallAxis::Z => glam::Vec3::new(0.0, 1.0, -gradient),
                }
                .normalize();
                if height > max_y && !ramp.overlay {
                    let centre = ramp.height_at(
                        point.x.clamp(area.x0, area.x1),
                        point.y.clamp(area.z0, area.z1),
                    );
                    offer(centre, normal, RoomSurface::Ramp(ramp));
                    offer(
                        ramp.height_at(area.x0, area.z0)
                            .min(ramp.height_at(area.x1, area.z1)),
                        normal,
                        RoomSurface::Ramp(ramp),
                    );
                } else {
                    offer(height, normal, RoomSurface::Ramp(ramp));
                }
            });
            room.stair_parts(window, |stair, part| {
                let Some(area) = part.area.intersection(window) else {
                    return;
                };
                let axis = stair.surface.axis();
                let (run, _) = area.spans(axis);
                let middle = match axis {
                    WallAxis::X => point.x,
                    WallAxis::Z => point.y,
                };
                for at in [run.0, middle.clamp(run.0, run.1), run.1] {
                    let step = stair.surface.tread_beside(at, at < run.1);
                    let stepped = stair.tread_height(step);
                    if stepped <= max_y {
                        let height = match sampling {
                            StairSampling::Stepped => stepped,
                            StairSampling::PitchLine => match axis {
                                WallAxis::X => stair.pitch_height_at(at, area.z0),
                                WallAxis::Z => stair.pitch_height_at(area.x0, at),
                            },
                        };
                        offer(height.min(max_y), glam::Vec3::Y, RoomSurface::Stair(stair));
                    }
                }
            });
        }
        best
    }

    /// Exposed ramp/flight perimeters and stair risers in the live body band.
    ///
    /// Clip the sloping side at the exact feet plane (or grounded step reach),
    /// rather than making a whole-run box whose highest endpoint walls off the
    /// low end. Both signed rises share the rendered ramp's surface arithmetic.
    /// Ramp interiors stay heightfields; stair contacts use actual tread spans.
    /// Reject distant flights before looking for later owners. Subdivide
    /// the full footprint so the sweep window cannot create an edge.
    pub(crate) fn for_each_terrain_barrier(
        &self,
        window: FloorRect,
        feet: f32,
        height: f32,
        step: f32,
        mut visit: impl FnMut(&WallAabb, glam::Vec2),
    ) {
        for room in &self.rooms {
            room.ramp_parts(window, |ramp, part| {
                ramp.for_each_body_barrier(part, feet, height, step, &mut visit);
            });
            room.stair_parts(window, |stair, part| {
                stair.for_each_body_barrier(part, feet, height, step, &mut visit);
            });
        }
    }

    /// A raised room's floor also blocks a head approaching from underneath.
    /// Regions in the player's own room are solid step volumes, handled by
    /// their rims; they are not an underside to clamp the player downward.
    #[must_use]
    pub fn lowest_room_underside(&self, point: glam::Vec2, radius: f32, feet: f32) -> Option<f32> {
        self.rooms
            .iter()
            .filter_map(|room| Self::room_underside_disc(room, point, radius, feet))
            .chain(self.overlay_undersides(point, radius, feet, false))
            .min_by(f32::total_cmp)
    }

    fn overlay_undersides(
        &self,
        point: glam::Vec2,
        radius: f32,
        feet: f32,
        square: bool,
    ) -> impl Iterator<Item = f32> + '_ {
        self.rooms
            .iter()
            .flat_map(|room| &room.ramps)
            .filter_map(move |ramp| ramp.underside(point, radius, feet, square))
    }

    /// The prism beneath a surviving ramp reaches its own low end.
    /// An overwritten or unsupported extension cannot lower this ceiling.
    fn backing_at(room: &WalkableRoom, x: f32, z: f32) -> Option<f32> {
        let (surface, _, _) = Self::room_surface_at(room, x, z)?;
        let mut low = room
            .floor_y
            .min(surface.height_at(x, z, StairSampling::Stepped));
        if let RoomSurface::Ramp(winner) = surface {
            let point = glam::Vec2::new(x, z);
            room.ramp_parts(FloorRect::swept(point, point, 0.0), |ramp, part| {
                let area = part.area;
                if std::ptr::eq(ramp, winner)
                    && (area.x0..=area.x1).contains(&x)
                    && (area.z0..=area.z1).contains(&z)
                {
                    low = low.min(ramp.backing(part.prism));
                }
            });
        }
        Some(low - MIN_STRUCTURE_M)
    }

    fn room_underside_disc(
        room: &WalkableRoom,
        point: glam::Vec2,
        radius: f32,
        feet: f32,
    ) -> Option<f32> {
        let above_feet = feet + crate::engine::collision::CONTACT_EPS;
        if !matches!(
            room.floor_y.partial_cmp(&above_feet),
            Some(std::cmp::Ordering::Greater)
        ) {
            return None;
        }
        let x = point.x.clamp(room.x0, room.x1);
        let z = point.y.clamp(room.z0, room.z1);
        if point.distance_squared(glam::Vec2::new(x, z)) >= radius * radius {
            return None;
        }
        Self::backing_at(room, x, z).filter(|height| *height > above_feet)
    }

    /// Same authored surfaces queried by the fixed square player hull.
    pub(crate) fn lowest_room_underside_hull(
        &self,
        point: glam::Vec2,
        radius: f32,
        feet: f32,
    ) -> Option<f32> {
        self.rooms
            .iter()
            .filter(|room| room.floor_y > feet + crate::engine::collision::CONTACT_EPS)
            .filter_map(|room| {
                let x = point.x.clamp(room.x0, room.x1);
                let z = point.y.clamp(room.z0, room.z1);
                if (point.x - x).abs() >= radius || (point.y - z).abs() >= radius {
                    return None;
                }
                Self::backing_at(room, x, z)
                    .filter(|height| *height > feet + crate::engine::collision::CONTACT_EPS)
            })
            .chain(self.overlay_undersides(point, radius, feet, true))
            .min_by(f32::total_cmp)
    }

    /// Outer floor boundaries with a sample of the real surface at contact.
    /// Local regions, ramps and stairs determine the edge height, so a room's
    /// base floor cannot fabricate a slab through a recessed region.
    pub(crate) fn for_each_boundary(
        &self,
        mut visit: impl FnMut(&WallAabb, &dyn Fn(f32, f32) -> f32),
    ) {
        for room in &self.rooms {
            let bounds = WallAabb::with_y(
                room.x0,
                room.floor_y,
                room.z0,
                room.x1 - room.x0,
                0.0,
                room.z1 - room.z0,
            );
            let surface = |x: f32, z: f32| {
                Self::room_height_at(room, x, z, StairSampling::Stepped).unwrap_or(room.floor_y)
            };
            visit(&bounds, &surface);
        }
    }

    /// Highest walking surface within the supplied vertical reach.
    #[must_use]
    pub fn walk_height_below(&self, x: f32, z: f32, max_y: f32) -> Option<f32> {
        // Reach is measured against the real tread, not the smoothing pitch
        // line. A legal first riser must remain climbable when that line has
        // already advanced partway toward the next nosing.
        let base = self
            .rooms
            .iter()
            .filter_map(|room| {
                let tread = Self::room_height_at(room, x, z, StairSampling::Stepped)?;
                (tread <= max_y).then(|| {
                    (
                        tread,
                        Self::room_height_at(room, x, z, StairSampling::PitchLine),
                    )
                })
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .and_then(|(_, pitch)| pitch);
        base.into_iter()
            .chain(self.overlay_heights(x, z).filter(|height| *height <= max_y))
            .chain(self.deck_heights(x, z).filter(|height| *height <= max_y))
            .max_by(f32::total_cmp)
    }

    /// Exact architectural footing and whether its support line is graded.
    /// Runtime room-edge tolerance may bridge a seam, but must not invent a deck.
    pub(crate) fn attachment_surface_below(
        &self,
        x: f32,
        z: f32,
        max_y: f32,
    ) -> Option<(f32, bool)> {
        const ROUNDING: f32 = 0.000_01;
        self.rooms
            .iter()
            .filter(|room| {
                ((room.x0 - ROUNDING)..=(room.x1 + ROUNDING)).contains(&x)
                    && ((room.z0 - ROUNDING)..=(room.z1 + ROUNDING)).contains(&z)
            })
            .filter_map(|room| {
                let (surface, room_x, room_z) = Self::room_surface_at(room, x, z)?;
                (surface.height_at(room_x, room_z, StairSampling::Stepped) <= max_y).then(|| {
                    (
                        surface.height_at(room_x, room_z, StairSampling::PitchLine),
                        surface.is_graded(room_x, room_z),
                    )
                })
            })
            .chain(
                self.deck_heights(x, z)
                    .filter(|height| *height <= max_y)
                    .map(|height| (height, false)),
            )
            .max_by(|(a, _), (b, _)| a.total_cmp(b))
    }

    fn resolve_height_below(
        &self,
        x: f32,
        z: f32,
        max_y: f32,
        sampling: StairSampling,
    ) -> Option<f32> {
        self.rooms
            .iter()
            .filter_map(|room| Self::room_height_at(room, x, z, sampling))
            .chain(self.overlay_heights(x, z))
            .chain(self.deck_heights(x, z))
            .filter(|height| *height <= max_y)
            .max_by(f32::total_cmp)
    }

    /// The height resolution shared by [`Self::height_at`] and
    /// [`Self::walk_height_at`]; `stair_sampling` selects the staircase's
    /// surface, everything else resolves identically.
    fn resolve_height_at(&self, x: f32, z: f32, stair_sampling: StairSampling) -> Option<f32> {
        self.rooms
            .iter()
            .find_map(|room| Self::room_height_at(room, x, z, stair_sampling))
            .into_iter()
            .chain(self.overlay_heights(x, z))
            .max_by(f32::total_cmp)
    }

    fn overlay_heights(&self, x: f32, z: f32) -> impl Iterator<Item = f32> + '_ {
        self.rooms
            .iter()
            .flat_map(|room| &room.ramps)
            .filter(move |ramp| ramp.overlay && ramp.surface.contains(x, z))
            .map(move |ramp| ramp.height_at(x, z))
    }

    fn room_height_at(
        room: &WalkableRoom,
        x: f32,
        z: f32,
        stair_sampling: StairSampling,
    ) -> Option<f32> {
        let (surface, room_x, room_z) = Self::room_surface_at(room, x, z)?;
        Some(surface.height_at(room_x, room_z, stair_sampling))
    }

    /// Authored floor-relative positions omit moving belt strips. Use the
    /// same ordinary floor as collision, including its stored membership.
    pub(crate) fn placement_height_at(&self, x: f32, z: f32) -> Option<f32> {
        self.rooms.iter().find_map(|room| {
            let (surface, px, pz) = Self::room_surface(room, x, z, false)?;
            Some(surface.height_at(px, pz, StairSampling::Stepped))
        })
    }

    fn room_surface_at(room: &WalkableRoom, x: f32, z: f32) -> Option<(RoomSurface<'_>, f32, f32)> {
        Self::room_surface(room, x, z, true)
    }

    fn room_surface(
        room: &WalkableRoom,
        x: f32,
        z: f32,
        include_belts: bool,
    ) -> Option<(RoomSurface<'_>, f32, f32)> {
        if !x.is_finite() || !z.is_finite() {
            return None;
        }
        if x < room.x0 - ROOM_EDGE_EPS_M
            || x > room.x1 + ROOM_EDGE_EPS_M
            || z < room.z0 - ROOM_EDGE_EPS_M
            || z > room.z1 + ROOM_EDGE_EPS_M
        {
            return None;
        }
        // Edge tolerance belongs to room selection. Clamp surface samples to
        // that room so a region ending at the shared edge cannot disappear
        // in the epsilon strip and briefly expose the lower base floor.
        let room_x = x.clamp(room.x0, room.x1);
        let room_z = z.clamp(room.z0, room.z1);
        if let Some(ramp) = room.ramps.iter().rev().find(|ramp| {
            !ramp.overlay
                && (include_belts || ramp.belt.is_none())
                && ramp.surface.contains(room_x, room_z)
        }) {
            return Some((RoomSurface::Ramp(ramp), room_x, room_z));
        }
        if let Some(stair) = room
            .stairs
            .iter()
            .rev()
            .find(|stair| stair.surface.contains(room_x, room_z))
        {
            return Some((RoomSurface::Stair(stair), room_x, room_z));
        }
        for region in room.regions.iter().rev() {
            if room_x >= region.x0
                && room_x <= region.x1
                && room_z >= region.z0
                && room_z <= region.z1
            {
                return Some((RoomSurface::Flat(region.y), room_x, room_z));
            }
        }
        Some((RoomSurface::Flat(room.floor_y), room_x, room_z))
    }

    /// Encodes this floor model into a compiled collision record: the room
    /// count, then each room's footprint, ramps, staircases and regions.
    ///
    /// # Errors
    ///
    /// Returns a named error when the model holds more rooms than
    /// [`crate::engine::package::MAX_COLLISION_BOXES`], or a room holds more ramps,
    /// stairs or regions than that same bound.
    pub(crate) fn write_compiled(&self, writer: &mut Writer) -> Result<(), String> {
        write_collision_count(
            writer,
            self.rooms.len(),
            collision_box_limit(),
            "walkable floor room count",
        )?;
        for room in &self.rooms {
            write_walkable_room(writer, room)?;
        }
        Ok(())
    }

    /// Decodes a floor model from a compiled collision record.
    ///
    /// # Errors
    ///
    /// Returns a named error when the record is truncated, declares an
    /// out-of-range count, or holds a non-finite or inverted value.
    pub(crate) fn read_compiled(reader: &mut Reader<'_>) -> Result<Self, String> {
        let room_count = reader.count(collision_box_limit(), "walkable floor room count")?;
        let mut rooms = Vec::with_capacity(room_count.min(1024));
        for _ in 0..room_count {
            rooms.push(read_walkable_room(reader)?);
        }
        Ok(Self {
            rooms,
            deck_tops: Vec::new(),
            cabins: Vec::new(),
        })
    }
}

fn escalator_strips(
    level: &LevelDef,
    surfaces: &LevelSurfaces<'_>,
) -> Vec<(usize, crate::engine::escalator::SupportStrip)> {
    crate::engine::escalator::support_lanes(level, surfaces)
        .into_iter()
        .enumerate()
        .flat_map(|(slot, (owner, lane))| {
            lane.support_strips(level, owner)
                .into_iter()
                .flatten()
                .map(move |strip| (slot, strip))
        })
        .collect()
}

/// The collision-record entry bound as a `u64` reader limit.
fn collision_box_limit() -> u64 {
    u64::try_from(crate::engine::package::MAX_COLLISION_BOXES).unwrap_or(u64::MAX)
}

/// True when every value is finite.
fn collision_values_finite(values: &[f32]) -> bool {
    values.iter().all(|value| value.is_finite())
}

/// Writes one counted section header, rejecting counts over `limit`.
fn write_collision_count(
    writer: &mut Writer,
    length: usize,
    limit: u64,
    what: &str,
) -> Result<(), String> {
    if u64::try_from(length).unwrap_or(u64::MAX) > limit {
        return Err(format!("{what} {length} exceeds the limit {limit}"));
    }
    writer.u32(u32::try_from(length).map_err(|error| format!("{what} is too large: {error}"))?);
    Ok(())
}

/// Encodes one walkable room: its footprint and floor, then its ramps,
/// staircases and regions.
fn write_walkable_room(writer: &mut Writer, room: &WalkableRoom) -> Result<(), String> {
    writer.f32(room.x0);
    writer.f32(room.x1);
    writer.f32(room.z0);
    writer.f32(room.z1);
    writer.f32(room.floor_y);
    write_collision_count(
        writer,
        room.ramps.len(),
        collision_box_limit(),
        "walkable ramp count",
    )?;
    for ramp in &room.ramps {
        write_walkable_ramp(writer, ramp);
    }
    write_collision_count(
        writer,
        room.stairs.len(),
        collision_box_limit(),
        "walkable stair count",
    )?;
    for stair in &room.stairs {
        write_walkable_stair(writer, stair);
    }
    write_collision_count(
        writer,
        room.regions.len(),
        collision_box_limit(),
        "walkable region count",
    )?;
    for region in &room.regions {
        write_walkable_region(writer, region);
    }
    Ok(())
}

/// Decodes one walkable room.
fn read_walkable_room(reader: &mut Reader<'_>) -> Result<WalkableRoom, String> {
    let x0 = reader.f32()?;
    let x1 = reader.f32()?;
    let z0 = reader.f32()?;
    let z1 = reader.f32()?;
    let floor_y = reader.f32()?;
    if !collision_values_finite(&[x0, x1, z0, z1, floor_y]) {
        return Err("walkable room has a non-finite value".to_string());
    }
    if x0 > x1 || z0 > z1 {
        return Err("walkable room bounds are inverted".to_string());
    }
    let ramp_count = reader.count(collision_box_limit(), "walkable ramp count")?;
    let mut ramps = Vec::with_capacity(ramp_count.min(1024));
    for _ in 0..ramp_count {
        ramps.push(read_walkable_ramp(reader)?);
    }
    let stair_count = reader.count(collision_box_limit(), "walkable stair count")?;
    let mut stairs = Vec::with_capacity(stair_count.min(1024));
    for _ in 0..stair_count {
        stairs.push(read_walkable_stair(reader)?);
    }
    let region_count = reader.count(collision_box_limit(), "walkable region count")?;
    let mut regions = Vec::with_capacity(region_count.min(1024));
    for _ in 0..region_count {
        regions.push(read_walkable_region(reader)?);
    }
    Ok(WalkableRoom {
        x0,
        x1,
        z0,
        z1,
        floor_y,
        ramps,
        stairs,
        regions,
    })
}

/// Encodes one ramp's detached surface and the floor plane it sits on.
fn write_walkable_ramp(writer: &mut Writer, ramp: &WalkableRamp) {
    writer.f32(ramp.surface.x);
    writer.f32(ramp.surface.z);
    writer.f32(ramp.surface.width);
    writer.f32(ramp.surface.depth);
    writer.f32(ramp.surface.offset_y);
    writer.f32(ramp.surface.rise);
    writer.f32(ramp.floor_y);
}

/// Decodes one walkable ramp, rejecting malformed surfaces.
fn read_walkable_ramp(reader: &mut Reader<'_>) -> Result<WalkableRamp, String> {
    let x = reader.f32()?;
    let z = reader.f32()?;
    let width = reader.f32()?;
    let depth = reader.f32()?;
    let offset_y = reader.f32()?;
    let rise = reader.f32()?;
    let floor_y = reader.f32()?;
    if !collision_values_finite(&[x, z, width, depth, offset_y, rise, floor_y]) {
        return Err("walkable ramp has a non-finite value".to_string());
    }
    if width == 0.0 || depth == 0.0 {
        return Err("walkable ramp has a zero width or depth".to_string());
    }
    Ok(WalkableRamp {
        surface: RampSurface {
            x,
            z,
            width,
            depth,
            offset_y,
            rise,
        },
        floor_y,
        belt: None,
        overlay: false,
    })
}

/// Encodes one staircase's detached surface and the floor plane it sits on.
fn write_walkable_stair(writer: &mut Writer, stair: &WalkableStair) {
    writer.f32(stair.surface.x);
    writer.f32(stair.surface.z);
    writer.f32(stair.surface.width);
    writer.f32(stair.surface.depth);
    writer.f32(stair.surface.offset_y);
    writer.f32(stair.surface.rise);
    writer.u32(stair.surface.steps);
    writer.f32(stair.floor_y);
}

/// Decodes one walkable staircase, rejecting malformed surfaces.
fn read_walkable_stair(reader: &mut Reader<'_>) -> Result<WalkableStair, String> {
    let x = reader.f32()?;
    let z = reader.f32()?;
    let width = reader.f32()?;
    let depth = reader.f32()?;
    let offset_y = reader.f32()?;
    let rise = reader.f32()?;
    // `steps` is a `u32`, so a decoded count can never be negative.
    let steps = reader.u32()?;
    let floor_y = reader.f32()?;
    if !collision_values_finite(&[x, z, width, depth, offset_y, rise, floor_y]) {
        return Err("walkable stair has a non-finite value".to_string());
    }
    if width == 0.0 || depth == 0.0 {
        return Err("walkable stair has a zero width or depth".to_string());
    }
    Ok(WalkableStair {
        surface: StairSurface {
            x,
            z,
            width,
            depth,
            offset_y,
            rise,
            steps,
        },
        floor_y,
    })
}

/// Encodes one floor region.
fn write_walkable_region(writer: &mut Writer, region: &WalkableRegion) {
    writer.f32(region.x0);
    writer.f32(region.x1);
    writer.f32(region.z0);
    writer.f32(region.z1);
    writer.f32(region.y);
}

/// Decodes one floor region.
fn read_walkable_region(reader: &mut Reader<'_>) -> Result<WalkableRegion, String> {
    let x0 = reader.f32()?;
    let x1 = reader.f32()?;
    let z0 = reader.f32()?;
    let z1 = reader.f32()?;
    let y = reader.f32()?;
    if !collision_values_finite(&[x0, x1, z0, z1, y]) {
        return Err("walkable region has a non-finite value".to_string());
    }
    if x0 > x1 || z0 > z1 {
        return Err("walkable region bounds are inverted".to_string());
    }
    Ok(WalkableRegion { x0, x1, z0, z1, y })
}

#[cfg(test)]
#[path = "../tests/support_window.rs"]
mod support_window;
