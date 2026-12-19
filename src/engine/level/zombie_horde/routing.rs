//! Exterior-only routes from authored spawn feet to approved clamber approaches.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use glam::{Vec2, Vec3};

use crate::engine::{
    ai::movement::{AgentMove, surface_along_checked},
    collision::{
        DoorCollider, HorizontalWorld, STEP_EPS, WallAabb, disc_segment_blocked,
        door_segment_blocked, index::CollisionIndex, ray_aabb_entry,
    },
    door::Doors,
    nav::{NavBounds, NavDoorState, NavMesh, NavScratch, Path, PathQuery, reference_class},
    package::{MAX_COLLISION_BOXES, collision::CompiledCollision, navigation::read_navigation},
    progress::{cancellation_flag, check_cancelled},
};

use super::{
    ExteriorSide, LevelDef, LevelSurfaces, WallAxis, WallDef, enabled, entries,
    traversal::{Passage, open_column, resolve_passages},
};
use crate::engine::level::{WaterShape, WaterVolumeDef};

const ROUTE_EXPANSIONS: usize = 16_384;
const LEVEL_EXPANSIONS: usize = 1 << 20;

#[cfg(test)]
#[path = "../../tests/zombie_horde_routes.rs"]
mod tests;

/// Exact exterior waypoints and the validated connector back onto interior navigation.
pub struct SpawnRoute {
    pub(crate) required_door: Option<usize>,
    pub passage: Passage,
    pub exterior: Vec<Vec3>,
    pub interior_anchor: Vec3,
}

pub fn validate_navigation_bytes(
    level: &LevelDef,
    collision: &CompiledCollision,
    bytes: &[u8],
) -> Result<(), String> {
    if enabled(level) {
        let navigation = NavMesh::from_record(read_navigation(bytes)?)?;
        drop(resolve_routes(level, collision, &navigation)?);
    }
    Ok(())
}

/// Uses validated authored links and the already prepared collision/nav pair.
pub fn resolve_routes<'a>(
    level: &'a LevelDef,
    collision: &CompiledCollision,
    navigation: &NavMesh,
) -> Result<BTreeMap<&'a str, SpawnRoute>, String> {
    let mut routes = BTreeMap::new();
    if !enabled(level) {
        return Ok(routes);
    }
    check_cancelled()?;
    let class = navigation
        .class_index(&reference_class())
        .ok_or("Zombie Horde requires the baked humanoid navigation class")?;
    let index = CollisionIndex::build(&collision.walls);
    let doors = Doors::from_level(level);
    let leaves = doors.colliders();
    let physical = HorizontalWorld {
        index: &index,
        walls: &collision.walls,
        doors: &leaves,
        ceiling: &collision.ceiling,
        floor: &collision.floor,
        debug: false,
    };
    let passages = resolve_passages(level, &physical)?;
    let blockers = window_barriers(level, false)?;
    let cancelled = cancellation_flag();
    let exterior = ExteriorNavigation {
        doors: &doors,
        leaves: &leaves,
        cancelled: &cancelled,
        index: CollisionIndex::build(&blockers),
        blockers,
    };
    let bounds: BTreeMap<_, _> = entries(level)
        .map(|(wall, _, entry)| {
            let inside = match entry.exterior {
                ExteriorSide::Min => ExteriorSide::Max,
                ExteriorSide::Max => ExteriorSide::Min,
            };
            (
                entry.id.as_str(),
                [
                    outside_bounds(wall, entry.exterior),
                    outside_bounds(wall, inside),
                ],
            )
        })
        .collect();
    let mut search = Search {
        navigation,
        physical: &physical,
        exterior: &exterior,
        water: &level.water,
        class,
        scratch: NavScratch::new(),
        path: Path::new(),
        remaining: LEVEL_EXPANSIONS,
    };
    for spawn in &level.zombie_horde_spawns {
        check_cancelled()?;
        let id = spawn
            .entry
            .as_deref()
            .ok_or("Zombie Horde spawn has no window entry")?;
        let candidates = passages
            .get(id)
            .ok_or("Zombie Horde entry has no resolved approach")?;
        let regions = *bounds
            .get(id)
            .ok_or("Zombie Horde entry has no exterior face")?;
        let route = search
            .find(Vec3::from_array(spawn.position), candidates, regions)
            .map_err(|error| format!("Zombie Horde spawn '{}', entry '{id}': {error}", spawn.id))?;
        drop(routes.insert(spawn.id.as_str(), route));
    }
    assign_room_access(level, &mut routes)?;
    Ok(routes)
}

/// Walk the authored price order once. Each door must touch an accessible room.
/// A shortcut connects two already accessible rooms and never gates an entry again.
fn assign_room_access(
    level: &LevelDef,
    routes: &mut BTreeMap<&str, SpawnRoute>,
) -> Result<(), String> {
    let mut doors = level
        .doors
        .iter()
        .enumerate()
        .filter_map(|(index, door)| Some((door.horde_price?, index, door)))
        .collect::<Vec<_>>();
    if doors.is_empty() {
        return Ok(());
    }
    doors.sort_unstable_by_key(|&(price, _, _)| price);
    let room = |x: f32, z: f32| {
        let mut rooms = level
            .rooms
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.contains(x, z));
        let (index, _) = rooms
            .next()
            .ok_or("Horde progression needs a room on both sides of each paid door")?;
        if rooms.next().is_some() {
            return Err("Horde progression requires unambiguous room footprints");
        }
        Ok(index)
    };
    let mut access = BTreeMap::from([(room(level.spawn.x, level.spawn.z)?, None)]);
    let mut last = None;
    for (price, index, door) in doors {
        if last == Some(price) {
            return Err("Give each Horde door a different price".into());
        }
        last = Some(price);
        let (dx, dz) = door.closed_direction();
        let x = dx.mul_add(door.width * 0.5, door.x);
        let z = dz.mul_add(door.width * 0.5, door.z);
        let side = |distance: f32| room((-dz).mul_add(distance, x), dx.mul_add(distance, z));
        let radius = reference_class().radius;
        let (first, second) = (side(-radius)?, side(radius)?);
        if first == second || !(access.contains_key(&first) || access.contains_key(&second)) {
            return Err(format!(
                "Horde door '{}' must connect two different rooms in price order",
                door.id
            ));
        }
        let _first = access.entry(first).or_insert(Some(index));
        let _second = access.entry(second).or_insert(Some(index));
    }
    for route in routes.values_mut() {
        let landing = route.passage.landing;
        route.required_door = *access
            .get(&room(landing.x, landing.z)?)
            .ok_or("Horde window landing has no paid route from the starting room")?;
    }
    if routes.values().all(|route| route.required_door.is_some()) {
        return Err("Add a Horde spawn with a landing in the starting room".into());
    }
    Ok(())
}

struct Search<'a> {
    navigation: &'a NavMesh,
    physical: &'a HorizontalWorld<'a>,
    exterior: &'a ExteriorNavigation<'a>,
    water: &'a [WaterVolumeDef],
    class: usize,
    scratch: NavScratch,
    path: Path,
    remaining: usize,
}

impl Search<'_> {
    fn find(
        &mut self,
        spawn: Vec3,
        candidates: &[Passage],
        [bounds, interior]: [NavBounds; 2],
    ) -> Result<SpawnRoute, String> {
        let start = self
            .anchor(spawn, bounds)?
            .ok_or("authored spawn has no safe connection to its exterior navigation storey")?;
        let mut has_interior_anchor = false;
        for &passage in candidates {
            check_cancelled()?;
            let Some(interior_anchor) = self.anchor(passage.landing, interior)? else {
                continue;
            };
            has_interior_anchor = true;
            let Some(goal) = self.anchor(passage.approach, bounds)? else {
                continue;
            };
            if self.remaining == 0 {
                return Err("exterior route validation exhausted its level search budget".into());
            }
            let limit = self.remaining.min(ROUTE_EXPANSIONS);
            let query = PathQuery {
                class: self.class,
                start,
                goal,
                can_open_doors: false,
                max_expansions: limit,
                doors: self.exterior,
            };
            let result = self.navigation.path_into_bounded(
                &query,
                &mut self.scratch,
                &mut self.path,
                Some(bounds),
            );
            check_cancelled()?;
            self.remaining = self.remaining.saturating_sub(self.path.expanded);
            if result.is_err()
                || !self.path.complete
                || !self.path.door_requests.is_empty()
                || self
                    .path
                    .waypoints
                    .first()
                    .is_none_or(|point| !same_point(*point, start))
                || self
                    .path
                    .waypoints
                    .last()
                    .is_none_or(|point| !same_point(*point, goal))
            {
                continue;
            }
            let mut waypoints = Vec::with_capacity(self.path.waypoints.len().saturating_add(2));
            waypoints.push(spawn);
            waypoints.extend(self.path.waypoints.iter().copied());
            waypoints.push(passage.approach);
            waypoints.dedup();
            return Ok(SpawnRoute {
                required_door: None,
                passage,
                exterior: waypoints,
                interior_anchor,
            });
        }
        Err(if has_interior_anchor {
            "no complete exterior route to a supported approach within the search budget"
        } else {
            "landing has no safe connector to its interior navigation storey"
        }
        .into())
    }

    fn anchor(&self, feet: Vec3, bounds: NavBounds) -> Result<Option<Vec3>, String> {
        let grid = self.navigation.grid();
        let body = reference_class();
        if !bounds.contains(feet)
            || self.water.iter().any(|water| {
                swimming_depth(water, feet.y, body.step_height) && water.contains(feet.x, feet.z)
            })
            || self
                .physical
                .floor
                .walk_height_near(feet.x, feet.z, feet.y, 0.0)
                .is_none()
            || !open_column(self.physical, horizontal(feet), feet.y, body.height)
        {
            return Ok(None);
        }
        let Some((x, z)) = grid.cell_at(feet.x, feet.z) else {
            return Ok(None);
        };
        // The exact point can be clear even when this column's centred
        // cylinder clips a wall. Admit adjacent centres only with an actual
        // short, grounded, same-storey connector.
        let mut best = None;
        let mut distance_limit = grid.cell_m * grid.cell_m * 2.0;
        for dz in -1_i32..=1_i32 {
            for dx in -1_i32..=1_i32 {
                check_cancelled()?;
                let (Some(cx), Some(cz)) = (x.checked_add_signed(dx), z.checked_add_signed(dz))
                else {
                    continue;
                };
                let (wx, wz) = grid.cell_center(cx, cz);
                let distance = Vec2::new(wx, wz).distance_squared(horizontal(feet));
                if distance >= distance_limit {
                    continue;
                }
                let Some((cell, y)) = grid
                    .column_range(cx, cz)
                    .filter_map(|cell| grid.surface(cell).map(|height| (cell, height)))
                    .min_by(|a, b| (a.1 - feet.y).abs().total_cmp(&(b.1 - feet.y).abs()))
                else {
                    continue;
                };
                let point = Vec3::new(wx, y, wz);
                if bounds.contains(point)
                    && self
                        .navigation
                        .cell_passable(self.class, cell, self.exterior, false)
                    && self.connected(feet, point)
                    && self.connected(point, feet)
                {
                    best = Some(point);
                    distance_limit = distance;
                }
            }
        }
        Ok(best)
    }

    fn connected(&self, exact: Vec3, cell: Vec3) -> bool {
        let world = self.physical;
        let body = reference_class();
        let actor = AgentMove {
            position: exact,
            yaw_degrees: 0.0,
            radius: body.radius,
            height: body.height,
            step_height: body.step_height,
            max_slope: body.max_slope,
            speed_mps: 0.0,
        };
        let from = horizontal(exact);
        let to = horizontal(cell);
        let water: Vec<_> = self
            .water
            .iter()
            .filter(|water| {
                let (x0, x1, z0, z1) = water.bounds();
                water.swimming
                    && x0 <= from.x.max(to.x)
                    && x1 >= from.x.min(to.x)
                    && z0 <= from.y.max(to.y)
                    && z1 >= from.y.min(to.y)
            })
            .collect();
        if surface_along_checked(
            &actor,
            to,
            world.floor,
            world.ceiling,
            world.index,
            world.walls,
            |start, end| {
                !water
                    .iter()
                    .any(|volume| swimming_segment(volume, start, end, body.step_height))
            },
        )
        .is_none_or(|floor| (floor - cell.y).abs() > STEP_EPS)
        {
            return false;
        }
        let feet = exact.y.min(cell.y);
        let height = body.height + (exact.y - cell.y).abs();
        !disc_segment_blocked(
            from,
            to,
            body.radius,
            feet,
            height,
            body.step_height,
            world.index,
            world.walls,
        ) && !self
            .exterior
            .obstacle_segment_blocked(exact, cell, body.radius, body.height)
    }
}

const fn horizontal(point: Vec3) -> Vec2 {
    Vec2::new(point.x, point.z)
}

fn same_point(a: Vec3, b: Vec3) -> bool {
    a.distance_squared(b) <= STEP_EPS * STEP_EPS
}

fn swimming_depth(water: &WaterVolumeDef, feet: f32, step_height: f32) -> bool {
    water.swimming && water.surface_y > feet + step_height
}

/// The connector uses the nav bake's depth rule on each grounded substep.
/// Clip to the deep part before testing the swept centre against the footprint.
fn swimming_segment(water: &WaterVolumeDef, a: Vec3, b: Vec3, step_height: f32) -> bool {
    let (low, high) = if a.y <= b.y { (a, b) } else { (b, a) };
    if !swimming_depth(water, low.y, step_height) {
        return false;
    }
    let deep_end = swimming_depth(water, high.y, step_height);
    let end = if deep_end {
        high
    } else {
        let fraction = ((water.surface_y - step_height - low.y) / (high.y - low.y)).clamp(0.0, 1.0);
        low.lerp(high, fraction)
    };
    let (x0, x1, z0, z1) = water.bounds();
    let dx = end.x - low.x;
    let dz = end.z - low.z;
    match water.shape {
        WaterShape::Rect => ray_aabb_entry(
            Vec3::new(low.x, 0.0, low.z),
            Vec3::new(dx, 0.0, dz),
            [x0, 0.0, z0],
            [x1, 0.0, z1],
        )
        .is_some_and(|entry| entry < 1.0 || (deep_end && entry <= 1.0)),
        WaterShape::Circle => {
            let length_squared = dx.mul_add(dx, dz * dz);
            if length_squared <= 0.0 {
                return water.contains(low.x, low.z);
            }
            let centre_x = f32::midpoint(x0, x1) - low.x;
            let centre_z = f32::midpoint(z0, z1) - low.z;
            let closest = (centre_x.mul_add(dx, centre_z * dz) / length_squared).clamp(0.0, 1.0);
            water.contains(dx.mul_add(closest, low.x), dz.mul_add(closest, low.z))
        }
    }
}

fn outside_bounds(wall: &WallDef, exterior: ExteriorSide) -> NavBounds {
    let (x, z) = wall.min_corner();
    let radius = reference_class().radius;
    let mut bounds = NavBounds {
        min: Vec3::splat(f32::MIN),
        max: Vec3::splat(f32::MAX),
    };
    match (wall.axis(), exterior) {
        (WallAxis::X, ExteriorSide::Min) => bounds.max.z = z - radius,
        (WallAxis::X, ExteriorSide::Max) => bounds.min.z = z + wall.thickness() + radius,
        (WallAxis::Z, ExteriorSide::Min) => bounds.max.x = x - radius,
        (WallAxis::Z, ExteriorSide::Max) => bounds.min.x = x + wall.thickness() + radius,
    }
    bounds
}

/// Exterior routing excludes every window. Players are barred only from
/// designated entries, irrespective of spawn links or mounted board count.
pub fn player_barriers(level: &LevelDef) -> Result<Vec<WallAabb>, String> {
    window_barriers(level, true)
}

fn window_barriers(level: &LevelDef, entries_only: bool) -> Result<Vec<WallAabb>, String> {
    let surfaces = LevelSurfaces::new(level);
    let mut boxes = Vec::new();
    for wall in &level.walls {
        if !wall.openings.iter().any(|opening| opening.kind == "window") {
            continue;
        }
        check_cancelled()?;
        let (x, z) = wall.min_corner();
        for (opening, slice) in surfaces.wall_openings_at_centres(wall) {
            if opening.kind != "window"
                || opening.recess.is_some()
                || (entries_only && opening.horde_entry.is_none())
            {
                continue;
            }
            if boxes.len() >= MAX_COLLISION_BOXES {
                return Err("Zombie Horde window barriers exceed the collision budget".into());
            }
            let (length, thickness, height) = (
                slice.end - slice.start,
                wall.thickness(),
                slice.top - slice.bottom,
            );
            boxes.push(match wall.axis() {
                WallAxis::X => {
                    WallAabb::with_y(x + slice.start, slice.bottom, z, length, height, thickness)
                }
                WallAxis::Z => {
                    WallAabb::with_y(x, slice.bottom, z + slice.start, thickness, height, length)
                }
            });
        }
    }
    Ok(boxes)
}

struct ExteriorNavigation<'a> {
    doors: &'a Doors,
    leaves: &'a [DoorCollider],
    cancelled: &'a AtomicBool,
    index: CollisionIndex,
    blockers: Vec<WallAabb>,
}

impl NavDoorState for ExteriorNavigation<'_> {
    fn obstacle_blocked(&self, position: Vec3, radius: f32, height: f32) -> bool {
        self.obstacle_segment_blocked(position, position, radius, height)
    }

    fn obstacle_segment_blocked(&self, from: Vec3, to: Vec3, radius: f32, height: f32) -> bool {
        let feet = from.y.min(to.y);
        let body_band = height + (from.y - to.y).abs();
        // A cell may name only one portal. Check every authored-pose leaf
        // independently, bounded by the validated level's 64-door limit.
        self.cancelled.load(Ordering::Relaxed)
            || door_segment_blocked(
                horizontal(from),
                horizontal(to),
                radius,
                feet,
                body_band,
                self.leaves,
            )
            || disc_segment_blocked(
                horizontal(from),
                horizontal(to),
                radius,
                feet,
                body_band,
                0.0,
                &self.index,
                &self.blockers,
            )
    }

    fn door_open(&self, id: &str) -> bool {
        self.doors.door_open(id)
    }

    fn door_locked(&self, id: &str) -> Option<bool> {
        self.doors.door_locked(id)
    }

    fn door_leaf(&self, id: &str) -> Option<DoorCollider> {
        self.doors.door_leaf(id)
    }
}
