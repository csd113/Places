//! Continuous square-player and circular-agent contact with upright solids.
//!
//! Ordinary sweeps start clear and never perform an escape teleport. The
//! configuration-space rectangle has straight faces and circular corners;
//! expanding an AABB by the radius alone would invent square invisible walls.

use super::{CONTACT_EPS, DoorCollider, UprightRect, WallAabb, index::CollisionIndex};
use glam::Vec2;

/// Distance kept before a hit to absorb f32 roundoff, in metres (20 microns).
const SWEEP_SKIN: f32 = 2e-5;
/// Squared displacement below which there is no meaningful sweep, in mÂ².
const MOTION_EPS_SQUARED: f32 = 1e-12;
/// Dot product tolerance for a grazing direction, in metres per sweep.
const GRAZING_EPS: f32 = 1e-8;
/// A bounded multi-contact solve; unused motion is discarded when exhausted.
const CONTACT_ITERATIONS: usize = 8;

#[derive(Debug, Clone, Copy)]
struct SweepHit {
    pub fraction: f32,
    pub normal: Vec2,
}

/// Borrowed physical geometry; the broad-phase index is shared with gameplay.
pub struct HorizontalWorld<'a> {
    pub index: &'a CollisionIndex,
    pub walls: &'a [WallAabb],
    pub doors: &'a [DoorCollider],
    pub ceiling: &'a crate::engine::level::WalkableCeiling,
    pub floor: &'a crate::engine::level::WalkableFloor,
    pub debug: bool,
}

const fn point_on_path(origin: Vec2, motion: Vec2, fraction: f32) -> Vec2 {
    Vec2::new(
        motion.x.mul_add(fraction, origin.x),
        motion.y.mul_add(fraction, origin.y),
    )
}

fn nearer(best: &mut Option<SweepHit>, candidate: SweepHit, motion: Vec2) {
    if candidate.fraction >= -GRAZING_EPS
        && candidate.fraction <= 1.0
        && motion.dot(candidate.normal) < -GRAZING_EPS
        && best.is_none_or(|hit| candidate.fraction < hit.fraction)
    {
        *best = Some(SweepHit {
            fraction: candidate.fraction.max(0.0),
            ..candidate
        });
    }
}

/// First incoming contact with the exact rounded rectangle.
fn cast_disc(from: Vec2, motion: Vec2, radius: f32, wall: &WallAabb) -> Option<SweepHit> {
    wall.oriented.map_or_else(
        || cast_axis_disc(from, motion, radius, wall),
        |rect| cast_oriented_disc(from, motion, radius, rect),
    )
}

fn cast_axis_disc(from: Vec2, motion: Vec2, radius: f32, wall: &WallAabb) -> Option<SweepHit> {
    let mut best = None;
    for (origin, direction, plane, other, other_delta, lo, hi, normal) in [
        (
            from.x,
            motion.x,
            wall.min_x - radius,
            from.y,
            motion.y,
            wall.min_z,
            wall.max_z,
            -Vec2::X,
        ),
        (
            from.x,
            motion.x,
            wall.max_x + radius,
            from.y,
            motion.y,
            wall.min_z,
            wall.max_z,
            Vec2::X,
        ),
        (
            from.y,
            motion.y,
            wall.min_z - radius,
            from.x,
            motion.x,
            wall.min_x,
            wall.max_x,
            -Vec2::Y,
        ),
        (
            from.y,
            motion.y,
            wall.max_z + radius,
            from.x,
            motion.x,
            wall.min_x,
            wall.max_x,
            Vec2::Y,
        ),
    ] {
        if direction.abs() <= GRAZING_EPS {
            continue;
        }
        let fraction = (plane - origin) / direction;
        let tangent = other_delta.mul_add(fraction, other);
        if tangent >= lo && tangent <= hi {
            nearer(&mut best, SweepHit { fraction, normal }, motion);
        }
    }
    let a = motion.length_squared();
    if a <= MOTION_EPS_SQUARED {
        return best;
    }
    for (corner, quadrant) in [
        (Vec2::new(wall.min_x, wall.min_z), Vec2::new(-1.0, -1.0)),
        (Vec2::new(wall.min_x, wall.max_z), Vec2::new(-1.0, 1.0)),
        (Vec2::new(wall.max_x, wall.min_z), Vec2::new(1.0, -1.0)),
        (Vec2::new(wall.max_x, wall.max_z), Vec2::new(1.0, 1.0)),
    ] {
        let offset = Vec2::new(from.x - corner.x, from.y - corner.y);
        let b = offset.dot(motion);
        let c = radius.mul_add(-radius, offset.length_squared());
        let discriminant = b.mul_add(b, -(a * c));
        if discriminant < 0.0 {
            continue;
        }
        let fraction = (-b - discriminant.sqrt()) / a;
        let normal = point_on_path(offset, motion, fraction);
        if normal.x * quadrant.x >= -GRAZING_EPS && normal.y * quadrant.y >= -GRAZING_EPS {
            nearer(
                &mut best,
                SweepHit {
                    fraction,
                    normal: normal.normalize_or_zero(),
                },
                motion,
            );
        }
    }
    best
}

/// Exact straight body-disc sweep used by baked links and AI movement.
/// Step rims use the querying body's step height, rather than the player's.
#[expect(
    clippy::too_many_arguments,
    reason = "one physical body and indexed segment probe"
)]
pub fn disc_segment_blocked(
    from: Vec2,
    to: Vec2,
    radius: f32,
    feet: f32,
    height: f32,
    step_height: f32,
    index: &CollisionIndex,
    walls: &[WallAabb],
) -> bool {
    let motion = Vec2::new(to.x - from.x, to.y - from.y);
    let mut blocked = false;
    index.for_each_swept_disc(from, to, radius, walls, |wall| {
        if wall.max_y <= feet + wall.step_up.min(step_height) + super::STEP_EPS
            || wall.min_y + CONTACT_EPS >= feet + height
        {
            return;
        }
        if wall.overlaps_disc(from.x, from.y, radius)
            || wall.overlaps_disc(to.x, to.y, radius)
            || cast_disc(from, motion, radius, wall).is_some()
        {
            blocked = true;
        }
    });
    blocked
}

/// Dynamic bodies can settle into an actor after a drop. Permit a separating
/// sweep from that initial overlap, while retaining exact sweeps for clear starts.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "finite horizontal contact vectors"
)]
pub fn dynamic_disc_segment_blocked(
    from: Vec2,
    to: Vec2,
    radius: f32,
    feet: f32,
    height: f32,
    solids: &[WallAabb],
) -> bool {
    solids.iter().any(|solid| {
        if !solid.blocks_body(feet, height) {
            return false;
        }
        if solid.overlaps_disc(from.x, from.y, radius) {
            let (point, bounds) = solid
                .oriented
                .map_or((from, *solid), |rect| (rect.local(from), rect.local_box()));
            let offset = point - bounds.closest_point(point);
            let normal = if offset.length_squared() > MOTION_EPS_SQUARED {
                offset
            } else {
                [
                    (point.x - bounds.min_x, Vec2::NEG_X),
                    (bounds.max_x - point.x, Vec2::X),
                    (point.y - bounds.min_z, Vec2::NEG_Y),
                    (bounds.max_z - point.y, Vec2::Y),
                ]
                .into_iter()
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map_or(Vec2::ZERO, |(_, normal)| normal)
            };
            let outward = solid.oriented.map_or(normal, |rect| rect.rotate(normal));
            return (to - from).dot(outward) < -GRAZING_EPS;
        }
        solid.overlaps_disc(to.x, to.y, radius)
            || cast_disc(from, to - from, radius, solid).is_some()
    })
}

fn cast_oriented_disc(
    from: Vec2,
    motion: Vec2,
    radius: f32,
    rect: UprightRect,
) -> Option<SweepHit> {
    let hit = cast_axis_disc(
        rect.local(from),
        rect.project(motion),
        radius,
        &rect.local_box(),
    )?;
    Some(SweepHit {
        fraction: hit.fraction,
        normal: rect.rotate(hit.normal),
    })
}

/// Exact straight sweep against the current live door leaf poses.
pub fn door_segment_blocked(
    from: Vec2,
    to: Vec2,
    radius: f32,
    feet: f32,
    height: f32,
    doors: &[DoorCollider],
) -> bool {
    doors.iter().any(|door| {
        door.hinge_y + door.height > feet + super::STEP_EPS
            && door.hinge_y + CONTACT_EPS < feet + height
            && (door.overlaps_disc(from.x, from.y, radius)
                || door.overlaps_disc(to.x, to.y, radius)
                || cast_oriented_disc(
                    from,
                    Vec2::new(to.x - from.x, to.y - from.y),
                    radius,
                    door.footprint(),
                )
                .is_some())
    })
}

// Swept separating-axis intervals for an axis-aligned player box against an
// oriented rectangle. The four face axes give the exact Minkowski obstacle;
// rotating the camera never rotates the player's hull.
fn square_cast(
    from: Vec2,
    motion: Vec2,
    radius: f32,
    center: Vec2,
    half: Vec2,
    direction: Vec2,
) -> Option<SweepHit> {
    let offset = Vec2::new(from.x - center.x, from.y - center.y);
    let mut enter = f32::NEG_INFINITY;
    let mut leave = f32::INFINITY;
    let mut normal = Vec2::ZERO;
    let mut contact_depth = f32::INFINITY;
    let mut contact_normal = Vec2::ZERO;
    for (axis, extent) in super::oriented::square_axes(half, direction, radius) {
        let point = offset.dot(axis);
        // Match the radius tolerance in square_start_clear. A hull accepted
        // inside that contact band must still block incoming motion; treating
        // its negative entry time as a miss can bury it on the next substep.
        let depth = (extent - point.abs()) / (axis.x.abs() + axis.y.abs());
        if depth < contact_depth {
            contact_depth = depth;
            contact_normal = if point >= 0.0 {
                axis
            } else {
                Vec2::new(-axis.x, -axis.y)
            };
        }
        let speed = motion.dot(axis);
        if speed.abs() < GRAZING_EPS {
            if point.abs() >= extent {
                return None;
            }
            continue;
        }
        let first = (-extent - point) / speed;
        let last = (extent - point) / speed;
        let near = first.min(last);
        if near > enter {
            enter = near;
            normal = if speed > 0.0 {
                Vec2::new(-axis.x, -axis.y)
            } else {
                axis
            };
        }
        leave = leave.min(first.max(last));
        if enter > leave {
            return None;
        }
    }
    if (0.0..=CONTACT_EPS).contains(&contact_depth) {
        return (motion.dot(contact_normal) < -GRAZING_EPS).then_some(SweepHit {
            fraction: 0.0,
            normal: contact_normal,
        });
    }
    ((-GRAZING_EPS..=1.0).contains(&enter) && leave >= 0.0).then_some(SweepHit {
        fraction: enter.max(0.0),
        normal,
    })
}

fn square_wall(from: Vec2, motion: Vec2, radius: f32, wall: &WallAabb) -> Option<SweepHit> {
    if let Some(rect) = wall.oriented {
        return square_oriented(from, motion, radius, rect);
    }
    square_cast(
        from,
        motion,
        radius,
        Vec2::new(
            f32::midpoint(wall.min_x, wall.max_x),
            f32::midpoint(wall.min_z, wall.max_z),
        ),
        Vec2::new(
            (wall.max_x - wall.min_x) * 0.5,
            (wall.max_z - wall.min_z) * 0.5,
        ),
        Vec2::X,
    )
}

fn square_oriented(from: Vec2, motion: Vec2, radius: f32, rect: UprightRect) -> Option<SweepHit> {
    square_cast(
        from,
        motion,
        radius,
        rect.center(),
        rect.half(),
        rect.tangent,
    )
}

pub fn square_overlaps_wall(point: Vec2, radius: f32, wall: &WallAabb) -> bool {
    if let Some(rect) = wall.oriented {
        return rect.overlaps_square(point, radius);
    }
    point.x + radius > wall.min_x
        && point.x - radius < wall.max_x
        && point.y + radius > wall.min_z
        && point.y - radius < wall.max_z
}

pub fn square_overlaps_door(point: Vec2, radius: f32, door: &DoorCollider) -> bool {
    door.footprint().overlaps_square(point, radius)
}

fn square_start_clear(world: &HorizontalWorld<'_>, point: Vec2, body: (f32, f32, f32)) -> bool {
    let (feet, height, radius) = body;
    let mut clear = true;
    world.index.for_each_disc(
        point.x,
        point.y,
        radius * std::f32::consts::SQRT_2,
        world.walls,
        |wall| {
            if wall.max_y > feet + CONTACT_EPS
                && wall.min_y < feet + height - CONTACT_EPS
                && square_overlaps_wall(point, radius - CONTACT_EPS, wall)
            {
                clear = false;
            }
        },
    );
    clear
        && !world.doors.iter().any(|door| {
            door.overlaps_body_y(feet, height)
                && square_overlaps_door(point, radius - CONTACT_EPS, door)
        })
}

/// Accepted positions after the hull advances to a contact or finishes a slide.
pub struct PlayerHullSweep {
    positions: [(Vec2, f32); CONTACT_ITERATIONS],
    len: usize,
    end: Vec2,
    end_fraction: f32,
}

impl PlayerHullSweep {
    const fn new(from: Vec2) -> Self {
        Self {
            positions: [(from, 0.0); CONTACT_ITERATIONS],
            len: 0,
            end: from,
            end_fraction: 0.0,
        }
    }

    fn advance(&mut self, position: Vec2, fraction: f32) {
        if position != self.end
            && let Some(point) = self.positions.get_mut(self.len)
        {
            *point = (position, fraction);
            self.end_fraction = fraction;
            self.len = self.len.saturating_add(1);
        }
        self.end = position;
    }

    pub(crate) fn contact_positions(&self) -> &[(Vec2, f32)] {
        self.positions
            .get(..self.len.saturating_sub(1))
            .unwrap_or_default()
    }

    pub(crate) const fn end_fraction(&self) -> f32 {
        self.end_fraction
    }

    pub(crate) const fn end(&self) -> Vec2 {
        self.end
    }
}

fn player_wall_hit(
    world: &HorizontalWorld<'_>,
    position: Vec2,
    remaining: Vec2,
    (feet, height, radius): (f32, f32, f32),
    player_barriers: &[WallAabb],
) -> Option<SweepHit> {
    let mut best = None;
    let mut visit = |wall: &WallAabb| {
        if wall.max_y <= feet + CONTACT_EPS || wall.min_y >= feet + height - CONTACT_EPS {
            return;
        }
        if let Some(hit) = square_wall(position, remaining, radius, wall) {
            if world.debug {
                crate::engine::logging::warn(format_args!(
                    "[movement] candidate collider=box identity={:?} bounds={wall:?} hit_time={} normal={:?}",
                    world
                        .walls
                        .iter()
                        .position(|candidate| std::ptr::eq(candidate, wall)),
                    hit.fraction,
                    hit.normal
                ));
            }
            nearer(&mut best, hit, remaining);
        }
    };
    world.index.for_each_swept_disc(
        position,
        point_on_path(position, remaining, 1.0),
        radius * std::f32::consts::SQRT_2,
        world.walls,
        &mut visit,
    );
    // These cutouts join the wall sweep without entering sight, item or NPC queries.
    for wall in player_barriers {
        visit(wall);
    }
    best
}

pub fn sweep_player_hull_path(
    world: &HorizontalWorld<'_>,
    path: (Vec2, Vec2),
    body: (f32, f32, f32),
    allow_steps: bool,
    player_barriers: &[WallAabb],
) -> PlayerHullSweep {
    let (from, to) = path;
    let (feet, height, radius) = body;
    let mut remaining = Vec2::new(to.x - from.x, to.y - from.y);
    let mut trace = PlayerHullSweep::new(from);
    if !square_start_clear(world, from, body) {
        return trace;
    }
    let mut elapsed = 0.0_f32;
    for _ in 0..CONTACT_ITERATIONS {
        let position = trace.end();
        if remaining.length_squared() <= MOTION_EPS_SQUARED {
            break;
        }
        let mut best = player_wall_hit(world, position, remaining, body, player_barriers);
        for door in world.doors {
            if !door.overlaps_body_y(feet, height) {
                continue;
            }
            if let Some(hit) = square_oriented(position, remaining, radius, door.footprint()) {
                nearer(&mut best, hit, remaining);
            }
        }
        world.ceiling.for_each_body_barrier(feet, height, |wall| {
            if let Some(hit) = square_wall(position, remaining, radius, wall) {
                nearer(&mut best, hit, remaining);
            }
        });
        world.floor.for_each_boundary(|wall, surface| {
            let Some(hit) = square_wall(position, remaining, radius, wall) else {
                return;
            };
            let contact = wall.closest_point(point_on_path(position, remaining, hit.fraction));
            let top = surface(contact.x, contact.y);
            let step = if allow_steps {
                super::PLAYER_STEP_HEIGHT
            } else {
                0.0
            };
            if top > feet + step + CONTACT_EPS && top < feet + height - CONTACT_EPS {
                nearer(&mut best, hit, remaining);
            }
        });
        world.floor.for_each_terrain_barrier(
            crate::engine::level::FloorRect::swept(
                position,
                point_on_path(position, remaining, 1.0),
                radius,
            ),
            feet,
            height,
            if allow_steps {
                super::PLAYER_STEP_HEIGHT
            } else {
                0.0
            },
            |wall, outward| {
                if let Some(hit) = square_wall(position, remaining, radius, wall)
                    && hit.normal.dot(outward) > GRAZING_EPS
                {
                    // Terrain faces block entry from outside. A body following
                    // the ramp/stair walking surface can leave from inside,
                    // including when its leading disc reaches a higher end.
                    nearer(&mut best, hit, remaining);
                }
            },
        );
        let Some(hit) = best else {
            trace.advance(point_on_path(position, remaining, 1.0), 1.0);
            break;
        };
        let distance = remaining.length();
        // Keep at least one representable coordinate increment before contact.
        // A fixed micron margin disappears at large world coordinates.
        let skin = SWEEP_SKIN.max(position.abs().max_element().max(1.0) * f32::EPSILON);
        let advance = (hit.fraction - skin / distance).max(0.0);
        if world.debug {
            crate::engine::logging::warn(format_args!(
                "[movement] sweep from={position:?} requested={remaining:?} time={} contact={:?} normal={:?} classification=wall",
                hit.fraction,
                point_on_path(position, remaining, hit.fraction),
                hit.normal
            ));
        }
        elapsed = (1.0 - elapsed).mul_add(advance, elapsed);
        trace.advance(point_on_path(position, remaining, advance), elapsed);
        remaining = Vec2::new(remaining.x * (1.0 - advance), remaining.y * (1.0 - advance));
        let incoming = remaining.dot(hit.normal).min(0.0);
        remaining = point_on_path(remaining, hit.normal, -incoming);
    }
    trace
}
