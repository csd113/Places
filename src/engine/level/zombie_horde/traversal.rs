//! The approved opening and body positions for an exterior-to-interior clamber.
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use glam::{Vec2, Vec3};

use crate::engine::{
    collision::{
        CONTACT_EPS, CROUCH_HEIGHT, DoorCollider, HorizontalWorld, STEP_EPS, WallAabb,
        disc_segment_blocked, door_segment_blocked, dynamic_disc_segment_blocked,
    },
    entities::encounter::ZOMBIE_SMACK_REACH_M,
    nav::{NAV_MOVE_SUBSTEP_M, reference_class},
    progress::check_cancelled,
    spatial::Aabb,
};

use super::{
    ExteriorSide, LevelDef, LevelSurfaces, WallAxis, WallDef, WallOpeningDef, enabled, entries,
};
use crate::engine::level::{FloorRect, WallSlice};

/// Standing approach and landing with the feet height used for crossing in a crouch.
#[derive(Clone, Copy)]
pub struct Passage {
    pub(crate) approach: Vec3,
    pub(crate) crossing_y: f32,
    pub(crate) landing: Vec3,
}

const MAX_SUPPORT_HEIGHTS: usize = 16;
/// A single clamber crosses at most one standing body length of wall, plus
/// the body clearance at both faces. Longer gaps need ordinary traversal.
const MAX_CLAMBER_DEPTH_M: f32 = reference_class().height;
const MAX_CROSSING_SUBSTEPS: u16 = 64;

#[cfg(test)]
#[path = "../../tests/zombie_horde_passages.rs"]
mod tests;

/// Resolves each linked, designated opening once from already validated level
/// geometry. Source edits can keep incomplete links until build or play.
pub(super) fn resolve_passages<'a>(
    level: &'a LevelDef,
    world: &HorizontalWorld<'_>,
) -> Result<BTreeMap<&'a str, Vec<Passage>>, String> {
    let mut passages = BTreeMap::new();
    if !enabled(level) {
        return Ok(passages);
    }
    let targets = level
        .zombie_horde_spawns
        .iter()
        .filter_map(|spawn| spawn.entry.as_deref())
        .collect::<BTreeSet<_>>();
    if targets.is_empty() {
        return Ok(passages);
    }
    check_cancelled()?;
    let surfaces = LevelSurfaces::new(level);
    for (wall, opening, entry) in entries(level) {
        if !targets.contains(entry.id.as_str()) {
            continue;
        }
        check_cancelled()?;
        let aperture = surfaces
            .wall_openings_at_centres(wall)
            .find_map(|(cutout, slice)| std::ptr::eq(cutout, opening).then_some(slice))
            .ok_or_else(|| format!("Zombie Horde entry '{}' has no resolved opening", entry.id))?;
        let viable = resolve_passage(level, world, wall, opening, aperture, entry)
            .map_err(|error| format!("Zombie Horde entry '{}': {error}", entry.id))?;
        drop(passages.insert(entry.id.as_str(), viable));
    }
    if passages.len() != targets.len() {
        return Err("Zombie Horde could not resolve every linked window entry".into());
    }
    Ok(passages)
}

fn resolve_passage(
    level: &LevelDef,
    world: &HorizontalWorld<'_>,
    wall: &WallDef,
    opening: &WallOpeningDef,
    aperture: WallSlice,
    entry: &super::WindowEntry,
) -> Result<Vec<Passage>, String> {
    let class = reference_class();
    if wall.thickness() > MAX_CLAMBER_DEPTH_M {
        return Err("wall is deeper than one humanoid body length for a single clamber".into());
    }
    let highest_crossing = aperture.top - CROUCH_HEIGHT;
    let body_width = class.radius * 2.0;
    if aperture.end - aperture.start < body_width || highest_crossing < aperture.bottom {
        return Err("clear opening must fit the humanoid crouched body".into());
    }
    let clearance = if entry.boards.is_empty() {
        0.0
    } else {
        super::boards::wall_clearance(aperture.end - aperture.start)
    };
    let [outside, inside] = faces(wall, aperture, entry.exterior, clearance);
    if !outside.is_finite() || !inside.is_finite() {
        return Err("opening faces must have finite world positions".into());
    }
    let support = aperture.bottom - class.height..=highest_crossing;
    let approaches = supports(level, world, outside, &support, aperture.bottom)?;
    if approaches.is_empty() {
        return Err("no clear, supported exterior approach within clamber reach".into());
    }
    let landings = supports(level, world, inside, &support, aperture.bottom)?;
    if landings.is_empty() {
        return Err("no clear, supported interior landing within clamber reach".into());
    }
    // Retain one usable landing per exterior height. A later route can then
    // choose a passage on the spawning actor's reachable storey.
    let mut height_in_reach = false;
    let mut boards_out_of_reach = false;
    let mut viable = Vec::new();
    let mut crossings = BTreeMap::new();
    let boards: Vec<_> = entry
        .board_poses(wall, opening, aperture)
        .map(super::BoardPose::bounds)
        .collect();
    for approach in approaches {
        for &landing in &landings {
            check_cancelled()?;
            let passage = Passage {
                approach,
                crossing_y: aperture.bottom.max(approach.y).max(landing.y),
                landing,
            };
            if passage.crossing_y - approach.y.min(landing.y) > class.height + STEP_EPS {
                continue;
            }
            height_in_reach = true;
            if !passage.vertical_clear(world) {
                continue;
            }
            let clear = match crossings.entry(passage.crossing_y.to_bits()) {
                Entry::Occupied(previous) => *previous.get(),
                Entry::Vacant(slot) => *slot.insert(
                    Crossing {
                        from: outside,
                        to: inside,
                        feet: passage.crossing_y,
                    }
                    .clear(world)?,
                ),
            };
            if clear {
                if boards.iter().any(|&board| !passage.reaches_board(board)) {
                    boards_out_of_reach = true;
                    continue;
                }
                viable.push(passage);
                break;
            }
        }
    }
    if viable.is_empty() {
        return Err(if boards_out_of_reach {
            "an installed board blocks the crossing beyond the zombie's strike reach"
        } else if height_in_reach {
            "solid geometry blocks the clamber between the approach and landing"
        } else {
            "support heights exceed the humanoid's standing reach"
        }
        .into());
    }
    Ok(viable)
}

fn faces(
    wall: &WallDef,
    aperture: WallSlice,
    exterior: ExteriorSide,
    interior_clearance: f32,
) -> [Vec2; 2] {
    let (x, z) = wall.min_corner();
    let across = reference_class().radius + STEP_EPS;
    let along = f32::midpoint(aperture.start, aperture.end);
    let (min_clearance, max_clearance) = match exterior {
        ExteriorSide::Min => (0.0, interior_clearance),
        ExteriorSide::Max => (interior_clearance, 0.0),
    };
    let [min_side, max_side] = match wall.axis() {
        WallAxis::X => [
            Vec2::new(x + along, z - across - min_clearance),
            Vec2::new(x + along, z + wall.thickness() + across + max_clearance),
        ],
        WallAxis::Z => [
            Vec2::new(x - across - min_clearance, z + along),
            Vec2::new(x + wall.thickness() + across + max_clearance, z + along),
        ],
    };
    match exterior {
        ExteriorSide::Min => [min_side, max_side],
        ExteriorSide::Max => [max_side, min_side],
    }
}

fn supports(
    level: &LevelDef,
    world: &HorizontalWorld<'_>,
    point: Vec2,
    limits: &std::ops::RangeInclusive<f32>,
    sill: f32,
) -> Result<Vec<Vec3>, String> {
    check_cancelled()?;
    let class = reference_class();
    let mut heights = Vec::<f32>::new();
    let mut overflow = false;
    world.floor.for_each_walk_surface(point.x, point.y, |y| {
        if limits.contains(&y)
            && !heights
                .iter()
                .any(|candidate| candidate.to_bits() == y.to_bits())
        {
            if heights.len() == MAX_SUPPORT_HEIGHTS {
                overflow = true;
            } else {
                heights.push(y);
            }
        }
    });
    if overflow {
        return Err("opening exceeds the stacked support validation budget".into());
    }
    let mut viable = Vec::new();
    for y in heights {
        check_cancelled()?;
        if !level.water.iter().any(|water| {
            water.swimming
                && water.contains(point.x, point.y)
                && water.surface_y > y + class.step_height
        }) && open_column(world, point, y, class.height)
        {
            viable.push(Vec3::new(point.x, y, point.y));
        }
    }
    viable.sort_by(|a, b| {
        (a.y - sill)
            .abs()
            .total_cmp(&(b.y - sill).abs())
            .then(a.y.total_cmp(&b.y))
    });
    Ok(viable)
}

fn floor_headroom(world: &HorizontalWorld<'_>, point: Vec2, feet: f32, height: f32) -> bool {
    world
        .floor
        .lowest_room_underside(point, reference_class().radius, feet)
        .is_none_or(|underside| underside >= feet + height - CONTACT_EPS)
}

pub(super) fn open_column(
    world: &HorizontalWorld<'_>,
    point: Vec2,
    feet: f32,
    height: f32,
) -> bool {
    let radius = reference_class().radius;
    let mut ceiling_blocked = false;
    world
        .ceiling
        .for_each_body_contact(point, radius, feet, height, |_| ceiling_blocked = true);
    !ceiling_blocked
        && floor_headroom(world, point, feet, height)
        && !disc_segment_blocked(
            point,
            point,
            radius,
            feet,
            height,
            0.0,
            world.index,
            world.walls,
        )
        && !door_segment_blocked(point, point, radius, feet, height, world.doors)
}

impl Passage {
    fn reaches_board(self, board: Aabb) -> bool {
        let shoulder = self
            .approach
            .with_y(reference_class().height.mul_add(0.75, self.approach.y));
        let nearest = shoulder.clamp(Vec3::from_array(board.min), Vec3::from_array(board.max));
        shoulder.distance_squared(nearest) <= ZOMBIE_SMACK_REACH_M * ZOMBIE_SMACK_REACH_M
    }

    pub(crate) fn overlaps_clamber(self, other: Self) -> bool {
        let class = reference_class();
        let pad = class.radius + 0.01;
        let bounds = |passage: Self| {
            let lower = passage.approach.min(passage.landing);
            let upper = passage.approach.max(passage.landing);
            (
                Vec3::new(lower.x - pad, lower.y, lower.z - pad),
                Vec3::new(
                    upper.x + pad,
                    passage.crossing_y + class.height,
                    upper.z + pad,
                ),
            )
        };
        let (lower, upper) = bounds(self);
        let (other_lower, other_upper) = bounds(other);
        lower.cmplt(other_upper).all() && other_lower.cmplt(upper).all()
    }

    /// Tests the approved body envelope against current dynamic obstruction.
    pub(crate) fn blocked_by(self, solids: &[WallAabb]) -> bool {
        solids.iter().any(|bounds| self.hits_bounds(bounds))
    }

    fn hits_bounds(self, bounds: &WallAabb) -> bool {
        let class = reference_class();
        let horizontal = |point: Vec3| Vec2::new(point.x, point.z);
        [self.approach, self.landing].into_iter().any(|point| {
            let transition_height = class.height.max(self.crossing_y - point.y + CROUCH_HEIGHT);
            bounds.blocks_body(point.y, transition_height)
                && bounds.overlaps_disc(point.x, point.z, class.radius)
        }) || dynamic_disc_segment_blocked(
            horizontal(self.approach),
            horizontal(self.landing),
            class.radius,
            self.crossing_y,
            CROUCH_HEIGHT,
            std::slice::from_ref(bounds),
        )
    }

    /// True if an installed collider blocks this approved clamber's rise,
    /// crouch sweep or landing transition.
    pub(crate) fn hits_board(self, board: Aabb) -> bool {
        let [min_x, min_y, min_z] = board.min;
        let [max_x, max_y, max_z] = board.max;
        let bounds = WallAabb::with_y(
            min_x,
            min_y,
            min_z,
            max_x - min_x,
            max_y - min_y,
            max_z - min_z,
        );
        self.hits_bounds(&bounds)
    }

    pub(crate) fn blocked_by_doors(self, doors: &[DoorCollider]) -> bool {
        let class = reference_class();
        let horizontal = |point: Vec3| Vec2::new(point.x, point.z);
        [self.approach, self.landing].into_iter().any(|point| {
            door_segment_blocked(
                horizontal(point),
                horizontal(point),
                class.radius,
                point.y,
                class.height.max(self.crossing_y - point.y + CROUCH_HEIGHT),
                doors,
            )
        }) || door_segment_blocked(
            horizontal(self.approach),
            horizontal(self.landing),
            class.radius,
            self.crossing_y,
            CROUCH_HEIGHT,
            doors,
        )
    }

    fn vertical_clear(&self, world: &HorizontalWorld<'_>) -> bool {
        let class = reference_class();
        [self.approach, self.landing].into_iter().all(|point| {
            let transition_height = class.height.max(self.crossing_y - point.y + CROUCH_HEIGHT);
            open_column(
                world,
                Vec2::new(point.x, point.z),
                point.y,
                transition_height,
            )
        })
    }
}

struct Crossing {
    from: Vec2,
    to: Vec2,
    feet: f32,
}

impl Crossing {
    fn clear(&self, world: &HorizontalWorld<'_>) -> Result<bool, String> {
        let radius = reference_class().radius;
        let feet = self.feet;
        let distance = self.from.distance(self.to);
        if !distance.is_finite()
            || distance <= 0.0
            || distance > f32::from(MAX_CROSSING_SUBSTEPS) * NAV_MOVE_SUBSTEP_M
        {
            return Err("opening exceeds the finite clamber sweep budget".into());
        }
        check_cancelled()?;
        if disc_segment_blocked(
            self.from,
            self.to,
            radius,
            feet,
            CROUCH_HEIGHT,
            0.0,
            world.index,
            world.walls,
        ) || door_segment_blocked(self.from, self.to, radius, feet, CROUCH_HEIGHT, world.doors)
            || self.surface_blocked(world)?
        {
            return Ok(false);
        }
        // The existing agent mover samples floor undersides at navigation
        // substeps. Wall, door and terrain contacts use continuous sweeps.
        for sample in 1..=MAX_CROSSING_SUBSTEPS {
            check_cancelled()?;
            let travel = f32::from(sample) * NAV_MOVE_SUBSTEP_M;
            let point = self.from.lerp(self.to, (travel / distance).min(1.0));
            if !floor_headroom(world, point, feet, CROUCH_HEIGHT) {
                return Ok(false);
            }
            if travel >= distance {
                return Ok(true);
            }
        }
        Err("opening exceeds the clamber sweep budget".into())
    }

    fn surface_blocked(&self, world: &HorizontalWorld<'_>) -> Result<bool, String> {
        let mut blocked = false;
        let feet = self.feet;
        world
            .ceiling
            .for_each_body_barrier(feet, CROUCH_HEIGHT, |barrier| {
                blocked = blocked || self.hits(barrier);
            });
        check_cancelled()?;
        let direction = Vec2::new(self.to.x - self.from.x, self.to.y - self.from.y);
        world.floor.for_each_terrain_barrier(
            FloorRect::swept(self.from, self.to, reference_class().radius),
            feet,
            CROUCH_HEIGHT,
            0.0,
            |barrier, outward| {
                blocked = blocked || (direction.dot(outward) < 0.0 && self.hits(barrier));
            },
        );
        check_cancelled()?;
        world.floor.for_each_boundary(|boundary, surface| {
            if blocked || boundary.supports_center(self.from.x, self.from.y) || !self.hits(boundary)
            {
                return;
            }
            // At first contact a straight, axis-aligned disc reaches this
            // nearest point of the rectangular room boundary.
            let top = surface(
                self.from.x.clamp(boundary.min_x, boundary.max_x),
                self.from.y.clamp(boundary.min_z, boundary.max_z),
            );
            blocked = top > feet + CONTACT_EPS && top < feet + CROUCH_HEIGHT - CONTACT_EPS;
        });
        Ok(blocked)
    }

    fn hits(&self, boundary: &WallAabb) -> bool {
        let radius = reference_class().radius;
        // Surface queries already selected the vertical band. Give the
        // emitted planar boundary that band for the existing disc sweep.
        let band = WallAabb {
            min_y: self.feet,
            max_y: self.feet + CROUCH_HEIGHT,
            step_up: 0.0,
            ..*boundary
        };
        band.overlaps_disc(self.from.x, self.from.y, radius)
            || dynamic_disc_segment_blocked(
                self.from,
                self.to,
                radius,
                self.feet,
                CROUCH_HEIGHT,
                std::slice::from_ref(&band),
            )
    }
}
