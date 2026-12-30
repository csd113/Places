//! Draft-only checks for the centre of a climb. A missing landing can be
//! authored in the next edit, so these samples never veto a valid record.
use glam::{Vec2, Vec3};

use super::{Detail, Tool};
use crate::editor::viewport::{AscentGuide, Viewport};
use crate::engine::{
    collision::{
        CONTACT_EPS, PLAYER_HEIGHT, PLAYER_RADIUS, PLAYER_STEP_HEIGHT, WallAabb,
        square_overlaps_wall,
    },
    level::{
        Ladders, LevelDef, LevelSurfaces, RoomDef, StairSurface, WalkableCeiling, WalkableFloor,
        WallAxis,
    },
    spatial::Aabb,
};

pub(super) fn new_run(tool: Tool, room: &RoomDef) -> serde_json::Value {
    let (x0, x1, z0, z1) = room.bounds();
    let (length, span) = if tool == Tool::Stairs {
        (4.0, 1.5)
    } else {
        (3.0, 1.0)
    };
    let (width, depth) = if x1 - x0 >= z1 - z0 {
        (length, span)
    } else {
        (span, length)
    };
    serde_json::json!({
        "x": f32::mul_add(width, -0.5, f32::midpoint(x0, x1)),
        "z": f32::mul_add(depth, -0.5, f32::midpoint(z0, z1)),
        "width": width,
        "depth": depth,
    })
}

pub(super) struct Review {
    bounds: Aabb,
    guide: AscentGuide,
    pub contacts: String,
    pub clearance: String,
}

impl Review {
    pub(super) fn show(&self, viewport: &mut Viewport) {
        viewport.preview_ascent(self.bounds, self.guide);
    }

    pub(super) fn status(&self) -> String {
        format!("{}. {}.", self.contacts, self.clearance)
    }

    pub(super) fn warning(&self) -> bool {
        self.guide.attached != [true; 2] || self.guide.obstruction.is_some()
    }
}

struct Flight {
    bounds: (f32, f32, f32, f32),
    base: Vec3,
    top: Vec3,
    facing: Vec2,
    reach: f32,
}

enum Pitch {
    Ladder,
    Ramp,
    Stairs { surface: StairSurface, floor: f32 },
}

impl Pitch {
    fn walking_point(&self, mut point: Vec3) -> Vec3 {
        if let Self::Stairs { surface, floor } = self {
            point.y = floor + surface.pitch_offset_at(point.x, point.z);
        }
        point
    }
}

impl Flight {
    fn run(bounds: (f32, f32, f32, f32), base: Vec3, top: Vec3) -> Self {
        Self {
            bounds,
            base,
            top,
            facing: Vec2::new(top.x - base.x, top.z - base.z).normalize_or_zero(),
            reach: PLAYER_RADIUS,
        }
    }

    fn ladder(level: &LevelDef, index: usize) -> Option<Self> {
        let ladders = Ladders::from_level(level);
        let ladder = ladders.get(index)?;
        let (x, z) = ladder.center();
        let facing = Vec2::new(ladder.facing_x, ladder.facing_z);
        // Distance from the centre to the actual exit face, even at a diagonal.
        let to_edge = |half: f32, direction: f32| {
            if direction.abs() < f32::EPSILON {
                f32::INFINITY
            } else {
                half / direction.abs()
            }
        };
        let edge = to_edge(ladder.x1 - x, facing.x).min(to_edge(ladder.z1 - z, facing.y));
        Some(Self {
            bounds: (ladder.x0, ladder.x1, ladder.z0, ladder.z1),
            base: Vec3::new(x, ladder.bottom_y, z),
            top: Vec3::new(x, ladder.top_y, z),
            facing,
            reach: edge + PLAYER_RADIUS,
        })
    }

    fn landing(&self, floor: &WalkableFloor, end: Vec3, sign: f32) -> (Vec3, bool) {
        let x = self.facing.x.mul_add(sign * self.reach, end.x);
        let z = self.facing.y.mul_add(sign * self.reach, end.z);
        let support = floor.walk_height_near(x, z, end.y, PLAYER_STEP_HEIGHT);
        (Vec3::new(x, support.unwrap_or(end.y), z), support.is_some())
    }

    fn review(&self, level: &LevelDef, surfaces: &LevelSurfaces<'_>, pitch: &Pitch) -> Review {
        let floor = WalkableFloor::from_level(level);
        let ceiling = WalkableCeiling::from_level(level);
        let (x0, x1, z0, z1) = self.bounds;
        let first = pitch.walking_point(self.base);
        let (entry, lower) = self.landing(&floor, first, -1.0);
        let (exit, upper) = self.landing(&floor, self.top, 1.0);
        let mut solids = level.placement_collision_aabbs(surfaces);
        solids.retain(|wall| {
            wall.max_x >= x0.min(entry.x).min(exit.x) - PLAYER_RADIUS
                && wall.min_x <= x1.max(entry.x).max(exit.x) + PLAYER_RADIUS
                && wall.max_z >= z0.min(entry.z).min(exit.z) - PLAYER_RADIUS
                && wall.min_z <= z1.max(entry.z).max(exit.z) + PLAYER_RADIUS
        });
        let mut limit = Clearance::default();
        if matches!(pitch, Pitch::Ladder) {
            // Even a very tall climb must catch a thin deck between storeys.
            limit.sample(&floor, &ceiling, &solids, self.base, self.top.y);
        } else {
            // The player's stair pitch is continuous even between tread centres.
            for step in 0_u8..=16 {
                let point = pitch.walking_point(self.base.lerp(self.top, f32::from(step) / 16.0));
                limit.sample(&floor, &ceiling, &solids, point, point.y);
            }
        }
        for (point, attached) in [(entry, lower), (exit, upper)] {
            if attached {
                limit.sample(&floor, &ceiling, &solids, point, point.y);
            }
        }
        let contact = |attached| {
            if attached {
                "attached"
            } else {
                "needs landing"
            }
        };
        Review {
            bounds: Aabb {
                min: [x0, self.base.y, z0],
                max: [x1, self.top.y, z1],
            },
            guide: AscentGuide {
                path: [entry, first, self.top, exit],
                attached: [lower, upper],
                obstruction: limit.obstruction(),
            },
            contacts: format!(
                "Entry Y {:.2} m {}   /   Exit Y {:.2} m {}",
                entry.y,
                contact(lower),
                exit.y,
                contact(upper)
            ),
            clearance: limit.message(),
        }
    }
}

#[derive(Default)]
struct Clearance {
    tightest: Option<(f32, Vec3)>,
    blocked: Option<Vec3>,
}

impl Clearance {
    fn sample(
        &mut self,
        floor: &WalkableFloor,
        ceiling: &WalkableCeiling,
        solids: &[WallAabb],
        feet: Vec3,
        destination_y: f32,
    ) {
        let at = Vec2::new(feet.x, feet.z);
        let half = PLAYER_RADIUS - CONTACT_EPS;
        let mut above = ceiling.ceiling_above_hull(feet.x, feet.z, half, feet.y);
        if let Some(underside) = floor.lowest_room_underside_hull(at, half, feet.y) {
            above = Some(above.map_or(underside, |y| y.min(underside)));
        }
        for wall in solids {
            if !square_overlaps_wall(at, half, wall) {
                continue;
            }
            if wall.min_y > feet.y + CONTACT_EPS {
                above = Some(above.map_or(wall.min_y, |y| y.min(wall.min_y)));
            } else if wall.blocks_body(feet.y, PLAYER_HEIGHT) && self.blocked.is_none() {
                self.blocked = Some(feet);
            }
        }
        if let Some(y) = above {
            let clearance = (y - destination_y).max(0.0);
            if self.tightest.is_none_or(|(height, _)| clearance < height) {
                let point = Vec3::new(feet.x, destination_y.min(y), feet.z);
                self.tightest = Some((clearance, point));
            }
        }
    }

    fn obstruction(&self) -> Option<Vec3> {
        self.blocked.or_else(|| {
            self.tightest
                .filter(|(height, _)| *height + CONTACT_EPS < PLAYER_HEIGHT)
                .map(|(_, point)| point)
        })
    }

    fn message(&self) -> String {
        if let Some(point) = self.blocked {
            return format!(
                "Blocked at X {:.2}, Z {:.2}. Move the climb or clear the solid",
                point.x, point.z
            );
        }
        match self.tightest {
            Some((height, _)) if height + CONTACT_EPS < PLAYER_HEIGHT => format!(
                "Low headroom {height:.2} m / need {PLAYER_HEIGHT:.2} m. Lower the climb or open a shaft"
            ),
            Some((height, _)) => {
                format!("Sampled headroom {height:.2} m / need {PLAYER_HEIGHT:.2} m")
            }
            None => "No overhead found along the sampled centre line".into(),
        }
    }
}

pub(super) fn review(tool: Tool, level: &LevelDef, index: usize) -> Option<Review> {
    if !matches!(
        tool,
        Tool::Ramp | Tool::Stairs | Tool::Detail(Detail::Ladder)
    ) {
        return None;
    }
    let surfaces = LevelSurfaces::new(level);
    if tool == Tool::Detail(Detail::Ladder) {
        let flight = Flight::ladder(level, index)?;
        return Some(flight.review(level, &surfaces, &Pitch::Ladder));
    }
    if tool == Tool::Ramp {
        let ramp = level.ramps.get(index)?;
        let (_, owner) = surfaces.ramp_room(ramp)?;
        let (x, z) = ramp.end_point(false);
        let (a, b) = ramp.end_point(true);
        let base = Vec3::new(x, owner.floor_y + ramp.low_offset(), z);
        let top = Vec3::new(a, owner.floor_y + ramp.high_offset(), b);
        let flight = Flight::run(ramp.bounds(), base, top);
        return Some(flight.review(level, &surfaces, &Pitch::Ramp));
    }
    let stair = level.stairs.get(index)?;
    let (_, owner) = surfaces.stair_room(stair)?;
    let (x0, x1, z0, z1) = stair.bounds();
    let end = |high: bool, height: f32| {
        let far = high != stair.reverse;
        let y = owner.floor_y + height;
        match stair.axis() {
            WallAxis::X => Vec3::new(if far { x1 } else { x0 }, y, f32::midpoint(z0, z1)),
            WallAxis::Z => Vec3::new(f32::midpoint(x0, x1), y, if far { z1 } else { z0 }),
        }
    };
    let flight = Flight::run(
        stair.bounds(),
        end(false, stair.base_offset()),
        end(true, stair.top_offset()),
    );
    let pitch = Pitch::Stairs {
        surface: stair.surface(),
        floor: owner.floor_y,
    };
    Some(flight.review(level, &surfaces, &pitch))
}
