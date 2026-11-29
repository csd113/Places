//! Focused CPU regressions for stopped clocks, sequence ownership, escape
//! retries and live navigation topology. Small CPU fixtures load no assets or
//! map packages and need no native device.

use glam::Vec3;

use crate::engine::physics::{BodyMotion, ItemWorld, PhysicsDef};

use crate::engine::ai::movement::{AgentMove, MoveStep};
use crate::engine::ai::{AiBehavior, AiDef, AiOutcome, AiState, AiTarget, AiTickContext, AiWorld};
use crate::engine::collision::{DoorCollider, WallAabb};
use crate::engine::collision_index::CollisionIndex;
use crate::engine::door::Doors;
use crate::engine::entities::{EntityWorld, WorldContext, id::EntityHandle};
use crate::engine::level::{LevelDef, WalkableCeiling, WalkableFloor};
use crate::engine::nav::{
    NavAgentProfile, NavDoorState, NavMesh, NavScratch, NoDoors, PathQuery, PathResult,
};
use crate::engine::package::navigation::{
    CELL_SURFACE, NAV_DIRECTIONS, NO_NAV_LINK, NO_PORTAL, NO_REGION, NavGrid, NavPortal,
};

pub(super) fn grid(width: u32, depth: u32, walkable: &[usize]) -> NavGrid {
    let cells = usize::try_from(u64::from(width).saturating_mul(u64::from(depth))).unwrap_or(0);
    let mut mask = vec![0_u8; cells.div_ceil(8)];
    let mut regions = vec![NO_REGION; cells];
    for &cell in walkable {
        if let Some(byte) = mask.get_mut(cell / 8) {
            *byte |= 1 << (cell % 8);
        }
        if let Some(region) = regions.get_mut(cell) {
            *region = 0;
        }
    }
    let mut links = vec![[NO_NAV_LINK; 8]; cells];
    for &cell in walkable {
        let node = u32::try_from(cell).unwrap_or(u32::MAX);
        let cx = node.checked_rem(width).unwrap_or(0);
        let cz = node.checked_div(width).unwrap_or(0);
        for (direction, (dx, dz)) in NAV_DIRECTIONS.into_iter().enumerate() {
            let Some((nx, nz)) = cx.checked_add_signed(dx).zip(cz.checked_add_signed(dz)) else {
                continue;
            };
            if nx >= width || nz >= depth {
                continue;
            }
            let next = usize::try_from(
                u64::from(nz)
                    .saturating_mul(u64::from(width))
                    .saturating_add(u64::from(nx)),
            )
            .unwrap_or(usize::MAX);
            if walkable.contains(&next)
                && let Some(slot) = links.get_mut(cell).and_then(|row| row.get_mut(direction))
            {
                *slot = u32::try_from(next).unwrap_or(NO_NAV_LINK);
            }
        }
    }
    NavGrid {
        cell_m: 1.0,
        origin_x: 0.0,
        origin_z: 0.0,
        cells_x: width,
        cells_z: depth,
        column_offsets: (0..=u32::try_from(cells).unwrap_or(0)).collect(),
        links: vec![links],
        classes: vec![NavAgentProfile::reference().class()],
        cell_y: vec![0.0; cells],
        cell_flags: vec![CELL_SURFACE; cells],
        cell_headroom_cm: vec![300; cells],
        cell_portal: vec![NO_PORTAL; cells],
        portals: Vec::new(),
        walkable: vec![mask],
        region: vec![regions],
    }
}

pub(in crate::engine) struct Fixture {
    pub(in crate::engine) nav: NavMesh,
    pub(in crate::engine) doors: Doors,
    index: CollisionIndex,
    floor: WalkableFloor,
    ceiling: WalkableCeiling,
    walls: Vec<WallAabb>,
    pub(in crate::engine) obstacles: Vec<WallAabb>,
    targets: Vec<AiTarget>,
    noises: Vec<crate::engine::ai::AiStimulus>,
}

impl Fixture {
    fn new(record: NavGrid) -> Result<Self, String> {
        Ok(Self {
            nav: NavMesh::from_record(record)?,
            doors: Doors::default(),
            index: CollisionIndex::empty(),
            floor: WalkableFloor::default(),
            ceiling: WalkableCeiling::default(),
            walls: Vec::new(),
            obstacles: Vec::new(),
            targets: Vec::new(),
            noises: Vec::new(),
        })
    }

    pub(in crate::engine) fn context<'a>(
        &'a self,
        delta: f32,
        scripted: &'a [EntityHandle],
    ) -> AiTickContext<'a> {
        AiTickContext {
            delta,
            sim_time: 0.0,
            nav: Some(&self.nav),
            doors: &self.doors,
            door_version: self.doors.version(),
            walls: &self.walls,
            leaves: &[],
            index: &self.index,
            floor: &self.floor,
            ceiling: &self.ceiling,
            targets: &self.targets,
            stimuli: &self.noises,
            scripted,
            obstacles: &self.obstacles,
            sight_obstacles: &self.obstacles,
            sight_obstacle_keys: &[],
            objects: &[],
            player_visible: &[],
            use_acks: &[],
        }
    }
}

// The real obstacle handoff and a five-cell corridor catch accidental filtering
// of held props, or filtering only planning or only movement. Two bounded
// controller runs use one body and no asset loading or map bake.
#[test]
fn loose_item_allows_npc_travel_until_the_player_holds_it() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"loose_item_lane","name":"Loose item lane",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"width":5,"depth":1,"height":3}],
        "props":[{"id":"walker","model":"mannequin","x":0.5,"z":0.5,"solid":false,
          "components":[{"component":"nav_agent","radius":0.4,"speed_mps":1.25},
            {"component":"ai","behavior":"idler","walk_speed":1.25,"sight_range":0,"hearing_range":0}]}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let floor = WalkableFloor::from_level(&level);
    let nav = NavMesh::from_record(grid(5, 1, &[0, 1, 2, 3, 4]))?;
    let index = CollisionIndex::empty();
    let feet = Vec3::new(2.5, 0.0, 3.5);
    let ctx = WorldContext {
        delta_seconds: 0.1,
        player_walk_speed: 3.75,
        feet_from: feet,
        feet,
        eye: Vec3::new(2.5, 1.6, 3.5),
        body_height: 1.8,
        body_half: 0.4,
        form_model: None,
        walls: &[],
        index: &index,
        floor: &floor,
        nav: Some(&nav),
    };
    let mut items = ItemWorld::default();
    items.spawn_authored(
        1,
        &PhysicsDef {
            motion: BodyMotion::Dynamic,
            pickup: true,
            ..PhysicsDef::default()
        },
        (Vec3::new(-0.4, 0.0, -0.4), Vec3::new(0.4, 0.8, 0.4)),
        Vec3::new(2.5, 0.0, 0.5),
        0.0,
        1.0,
    )?;
    let run = |bodies: &ItemWorld| -> Result<f32, String> {
        let mut world = EntityWorld::from_level(&level);
        world.sync_item_obstacles(bodies);
        assert!(
            world.set_ai_navigation_goal("walker", Vec3::new(4.5, 0.0, 0.5)),
            "the walker should accept a navigation goal"
        );
        for _ in 0_i32..48_i32 {
            let _step = world.tick(&ctx);
        }
        let walker = world.ai().agent("walker").ok_or("Missing lane walker")?;
        Ok(walker.position.x)
    };
    let initial = items.body_center(1).ok_or("Missing lane blocker")?;
    assert!(
        run(&items)? > 4.2,
        "loose box must allow a complete crossing"
    );
    assert!(
        items.body_is_dormant(1),
        "the crossing must not wake the box"
    );
    assert_eq!(items.body_center(1), Some(initial), "the box must not move");

    let eye = Vec3::new(2.5, 1.0, 1.5);
    assert!(
        items.pickup(1, eye, (initial - eye).normalize(), 0.0),
        "player pickup must remain available for the same body"
    );
    assert!(run(&items)? < 2.1, "the held box must block this crossing");
    Ok(())
}

fn register(world: &mut AiWorld, slot: u32, def: AiDef, position: Vec3) -> EntityHandle {
    let handle = EntityHandle::from_parts(slot, 0);
    world.register(
        handle,
        &format!("agent_{slot}"),
        def,
        NavAgentProfile::reference(),
        position,
        0.0,
        false,
    );
    handle
}

#[test]
fn stopped_clock_preserves_routes_and_released_scripted_agent_resumes() -> Result<(), String> {
    let fixture = Fixture::new(grid(5, 5, &(0..25).collect::<Vec<_>>()))?;
    let mut world = AiWorld::new();
    let start = Vec3::new(2.5, 0.0, 2.5);
    let handle = register(
        &mut world,
        0,
        AiDef {
            behavior: AiBehavior::Wanderer,
            wander_radius: 1.5,
            ..AiDef::default()
        },
        start,
    );
    assert!(world.force_state(
        "agent_0",
        AiState::Wander {
            destination: Vec3::new(3.5, 0.0, 2.5),
        },
    ));
    world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    let initial_agent = world.agent("agent_0").ok_or("missing agent")?;
    let route = initial_agent.path.clone();
    let waypoint = initial_agent.current_waypoint;
    let clock = initial_agent.clock;
    for delta in [0.0, -0.1, f32::NAN] {
        let mut out = AiOutcome::default();
        world.tick(&fixture.context(delta, &[]), &mut out);
        let stopped_agent = world.agent("agent_0").ok_or("missing stopped agent")?;
        assert_eq!(
            stopped_agent.path, route,
            "stopped time must retain the route"
        );
        assert_eq!(stopped_agent.current_waypoint, waypoint);
        assert!((stopped_agent.clock - clock).abs() < f32::EPSILON);
        assert!(out.moved.is_empty() && out.events.is_empty());
        assert_eq!(out.path_queries, 0);
    }
    let mut mover = AgentMove {
        position: start,
        yaw_degrees: 30.0,
        radius: 0.2,
        height: 1.8,
        step_height: 0.25,
        max_slope: 1.0,
        speed_mps: 1.0,
    };
    assert!(
        matches!(
            mover.step_with_leaves(
                Vec3::new(4.5, 0.0, 2.5),
                0.0,
                &[],
                &fixture.index,
                &fixture.floor,
                &[],
            ),
            MoveStep::Moved { position, yaw_degrees, speed_mps: _ }
                if position == start && (yaw_degrees - 30.0).abs() < f32::EPSILON
        ),
        "zero movement time must not report a distant waypoint as arrived"
    );
    world.tick(&fixture.context(0.05, &[handle]), &mut AiOutcome::default());
    let scripted_state = world
        .agent("agent_0")
        .ok_or("missing scripted agent")?
        .state;
    assert_eq!(scripted_state, AiState::Scripted);
    let mut resumed = AiOutcome::default();
    world.tick(&fixture.context(0.5, &[]), &mut resumed);
    let resumed_state = world.agent("agent_0").ok_or("missing resumed agent")?.state;
    assert!(
        matches!(resumed_state, AiState::Wander { destination: _ }),
        "sequence release must restore autonomous decisions"
    );
    assert!(resumed.path_queries > 0);
    assert!(world.set_light_response(handle, Some(Vec3::new(4.5, 1.5, 2.5))));
    let held_clock = world.agent("agent_0").ok_or("missing held agent")?.clock;
    let mut held = AiOutcome::default();
    world.tick(&fixture.context(0.05, &[]), &mut held);
    assert!(
        !held.moved.is_empty(),
        "the light hold must face the player"
    );
    let mut unchanged = AiOutcome::default();
    world.tick(&fixture.context(0.05, &[]), &mut unchanged);
    assert!(
        unchanged.moved.is_empty(),
        "an unchanged held pose needs no transform handoff"
    );
    let held_agent = world.agent("agent_0").ok_or("missing light-held agent")?;
    assert!(held_agent.position.distance(start) < f32::EPSILON);
    assert!((held_agent.clock - held_clock).abs() < f32::EPSILON);
    world.reset();
    let reset_agent = world.agent("agent_0").ok_or("missing reset agent")?;
    assert_eq!(reset_agent.state, AiState::Idle);
    assert!(reset_agent.light_look_target.is_none() && reset_agent.path.waypoints.is_empty());
    Ok(())
}

#[test]
fn trapped_prey_retries_are_bounded_and_perception_stays_staggered() -> Result<(), String> {
    let mut fixture = Fixture::new(grid(7, 3, &[8, 10]))?;
    let mut world = AiWorld::new();
    let _prey = register(
        &mut world,
        0,
        AiDef {
            behavior: AiBehavior::Prey,
            reacts_to: vec!["threat".into()],
            sight_fov_degrees: 360.0,
            flee_distance: 2.0,
            ..AiDef::default()
        },
        Vec3::new(1.5, 0.0, 1.5),
    );
    fixture.targets.push(AiTarget {
        handle: EntityHandle::from_parts(99, 0),
        instance_id: "threat".into(),
        role: Some("threat".into()),
        behavior: AiBehavior::Predator,
        position: Vec3::new(0.5, 0.0, 1.5),
        radius: 0.2,
        height: 1.8,
        caught: false,
    });
    let mut first = AiOutcome::default();
    world.tick(&fixture.context(0.05, &[]), &mut first);
    assert!(
        first.path_queries > 0,
        "fixture must attempt an unreachable escape"
    );
    for _ in 0_u8..14 {
        let mut quiet = AiOutcome::default();
        world.tick(&fixture.context(0.05, &[]), &mut quiet);
        assert_eq!(
            quiet.path_queries, 0,
            "the same trapped threat must respect the retry cadence"
        );
    }
    let mut retry = AiOutcome::default();
    world.tick(&fixture.context(0.1, &[]), &mut retry);
    assert!(retry.path_queries > 0, "bounded retries must still happen");

    let mut staggered = AiWorld::new();
    for slot in 0_u32..8 {
        let _agent = register(
            &mut staggered,
            slot,
            AiDef::default(),
            Vec3::new(1.5, 0.0, 1.5),
        );
    }
    let initial: Vec<_> = staggered
        .agents()
        .iter()
        .map(|agent| agent.last_perception_at)
        .collect();
    staggered.tick(&fixture.context(0.01, &[]), &mut AiOutcome::default());
    let checked = staggered
        .agents()
        .iter()
        .zip(&initial)
        .filter(|(agent, before)| agent.last_perception_at > **before)
        .count();
    assert_eq!(
        checked, 1,
        "first perception scans must use their authored registration phases"
    );
    Ok(())
}

struct LockedDoors;

struct SuspendedDoor(DoorCollider);

impl NavDoorState for SuspendedDoor {
    fn door_open(&self, _id: &str) -> bool {
        false
    }
    fn door_locked(&self, _id: &str) -> Option<bool> {
        Some(false)
    }
    fn door_leaf(&self, _id: &str) -> Option<DoorCollider> {
        Some(self.0)
    }
}

impl NavDoorState for LockedDoors {
    fn door_open(&self, _id: &str) -> bool {
        false
    }
    fn door_locked(&self, _id: &str) -> Option<bool> {
        Some(true)
    }
    fn door_leaf(&self, _id: &str) -> Option<DoorCollider> {
        None
    }
}

#[test]
fn nearest_point_and_shortcuts_obey_distance_and_live_topology() -> Result<(), String> {
    let point_mesh = NavMesh::from_record(grid(5, 3, &[0, 8]))?;
    let nearest = point_mesh
        .nearest(0, Vec3::new(1.99, 0.0, 1.99), 3.0, 0.1, &NoDoors, false)
        .ok_or("missing nearest point")?;
    assert_eq!(
        nearest.cell, 8,
        "an axial next-ring cell is closer than the first-ring diagonal"
    );

    let mut record = grid(2, 2, &[0, 1, 2, 3]);
    record.portals.push(NavPortal {
        door: "blocked".into(),
    });
    for cell in [1_usize, 2] {
        *record
            .cell_portal
            .get_mut(cell)
            .ok_or("missing corner cell")? = 0;
    }
    let door_mesh = NavMesh::from_record(record)?;
    let start = Vec3::new(0.5, 0.0, 0.5);
    let goal = Vec3::new(1.5, 0.0, 1.5);
    assert!(
        !door_mesh.segment_clear(0, start, goal, &LockedDoors, true),
        "shortcuts cannot cross blocked door corners"
    );
    assert!(matches!(
        door_mesh.path(
            &PathQuery {
                class: 0,
                start,
                goal,
                can_open_doors: true,
                max_expansions: 16,
                doors: &LockedDoors,
            },
            &mut NavScratch::new()
        ),
        crate::engine::nav::PathResult::Unreachable
    ));

    let mut ledge = grid(2, 1, &[0, 1]);
    *ledge.cell_y.get_mut(1).ok_or("missing ledge cell")? = 0.6;
    ledge.links = vec![vec![[NO_NAV_LINK; 8]; 2]];
    ledge.region = vec![vec![0, 1]];
    let ledge_mesh = NavMesh::from_record(ledge)?;
    assert!(
        !ledge_mesh.segment_clear(0, start, Vec3::new(1.5, 0.6, 0.5), &NoDoors, false),
        "string pulling must not turn a flat cliff into a walkable slope"
    );
    Ok(())
}

fn room_floor(rooms: &str) -> Result<(WalkableFloor, WalkableCeiling), String> {
    let level = LevelDef::from_json(&format!(
        r#"{{"schema":"places-level","format_version":1,"id":"nav_motion_fixture","name":"Navigation motion fixture","spawn":{{"x":0.5,"z":0.5}},"rooms":{rooms}}}"#
    ))
    .map_err(|error| error.to_string())?;
    Ok((
        WalkableFloor::from_level(&level),
        WalkableCeiling::from_level(&level),
    ))
}

/// Upper-room ordering previously stranded or raised a lower actor. The same
/// two-room fixture checks exact thin-solid contact and partial progress in a
/// single call; it builds only the floor sampler and never bakes a map.
#[test]
fn mover_keeps_storey_and_real_partial_progress_at_thin_live_solids() -> Result<(), String> {
    let (floor, ceiling) = room_floor(
        r#"[{"x":0.0,"z":0.0,"width":7.0,"depth":7.0,"floor_y":3.0},
             {"x":0.0,"z":0.0,"width":7.0,"depth":7.0,"floor_y":0.0}]"#,
    )?;
    let mut body = AgentMove {
        position: Vec3::new(1.0, 0.0, 3.0),
        yaw_degrees: 0.0,
        radius: 0.1,
        height: 0.5,
        step_height: 0.2,
        max_slope: 1.0,
        speed_mps: 8.0,
    };
    let solid = WallAabb::with_y(1.45, 0.0, 2.0, 0.01, 1.0, 2.0);
    let result = body.step_with_solids(
        Vec3::new(6.0, 0.0, 3.0),
        0.1,
        &[],
        &CollisionIndex::empty(),
        &floor,
        &ceiling,
        &[],
        &[solid],
    );
    let MoveStep::Moved {
        position,
        yaw_degrees: _,
        speed_mps,
    } = result
    else {
        return Err("movement before contact must be retained".into());
    };
    assert!(
        position.x > 1.1 && position.x <= 1.35001,
        "thin solid must stop the swept body: {position:?}"
    );
    assert!(
        position.y.abs() < 1.0e-6,
        "first authored upper room must not replace current storey"
    );
    assert!(
        (speed_mps - position.distance(Vec3::new(1.0, 0.0, 3.0)) / 0.1).abs() < 1.0e-5,
        "reported speed must measure actual displacement before obstruction"
    );
    let mut fixture = Fixture::new(grid(7, 7, &(0_usize..49).collect::<Vec<_>>()))?;
    fixture.floor = floor;
    fixture.ceiling = ceiling;
    let mut world = AiWorld::new();
    let _handle = register(&mut world, 0, AiDef::default(), Vec3::new(1.5, 0.0, 3.5));
    assert!(world.set_navigation_goal("agent_0", Vec3::new(5.5, 0.0, 3.5)));
    for _ in 0_u16..20 {
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    }
    assert!(
        world
            .agent("agent_0")
            .ok_or("missing lower actor")?
            .position
            .x
            > 2.0,
        "long local probes under another storey must retain the lower route"
    );
    let (close_floor, close_ceiling) = room_floor(
        r#"[{"x":0.0,"z":0.0,"width":3.0,"depth":3.0,"floor_y":0.3},
             {"x":0.0,"z":0.0,"width":3.0,"depth":3.0,"floor_y":0.0}]"#,
    )?;
    body.position = Vec3::new(0.5, 0.0, 1.5);
    body.height = 0.1;
    body.step_height = 0.4;
    assert!(
        matches!(
            body.step_with_solids(
                Vec3::new(2.5, 0.0, 1.5), 0.05, &[], &CollisionIndex::empty(),
                &close_floor, &close_ceiling, &[], &[],
            ),
            MoveStep::Moved { position: close_position, yaw_degrees: _, speed_mps: _ }
                if close_position.x > 0.5 && close_position.y.abs() < 1.0e-6
        ),
        "a tiny body must retain the lower close storey even when the upper floor lies within step reach"
    );
    body.height = 1.8;
    assert!(
        matches!(
            body.step_with_solids(
                Vec3::new(2.5, 0.0, 1.5),
                0.05,
                &[],
                &CollisionIndex::empty(),
                &close_floor,
                &close_ceiling,
                &[],
                &[],
            ),
            MoveStep::Blocked
        ),
        "a body taller than the storey gap must not step through the upper slab"
    );
    Ok(())
}

/// Native ramp walking stopped when a node was inside the horizontal arrival
/// radius but outside its 3D radius: the mover returned Arrived while the route
/// follower required movement. One floor sampler and one step protect that
/// tolerance boundary, with no navigation bake, assets or native resources.
#[test]
fn sloped_waypoint_inside_horizontal_tolerance_still_advances_in_three_dimensions()
-> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"ramp_arrival","name":"Ramp arrival",
        "spawn":{"x":10.5,"z":4.0},"rooms":[{"x":10.0,"z":0.0,"width":10.0,"depth":8.0,"height":6.0}],
        "ramps":[{"x":11.0,"z":2.5,"width":7.5,"depth":2.0,"rise":3.0}]}"#,
    ).map_err(|error| error.to_string())?;
    let mut body = AgentMove {
        position: Vec3::new(17.455, 2.582, 2.918),
        yaw_degrees: 0.0,
        radius: 0.3,
        height: 1.8,
        step_height: 0.4,
        max_slope: 1.0,
        speed_mps: 1.4,
    };
    let waypoint = Vec3::new(17.5, 2.6, 2.9);
    let tolerance = crate::engine::ai::movement::arrival_radius(body.radius);
    assert!((waypoint.x - body.position.x).hypot(waypoint.z - body.position.z) < tolerance);
    assert!(waypoint.distance(body.position) > tolerance);
    assert!(
        matches!(body.step_with_solids(
        waypoint, 0.05, &[], &CollisionIndex::empty(),
        &WalkableFloor::from_level(&level), &WalkableCeiling::from_level(&level), &[], &[],
    ), MoveStep::Moved { position, yaw_degrees: _, speed_mps: _ }
        if position.distance(waypoint) < tolerance),
        "a ramp node outside the 3D radius must advance rather than report a premature arrival"
    );
    Ok(())
}

/// A current physics blocker previously existed only in Rapier, so paths and
/// AI passed through it. This 35-node corridor exercises ordinary ticks while
/// blocked, then removes the snapshot and checks finite-cadence recovery.
#[test]
fn live_props_block_ai_and_cleared_obstructions_resume_on_bounded_retries() -> Result<(), String> {
    let mut fixture = Fixture::new(grid(7, 5, &(0_usize..35).collect::<Vec<_>>()))?;
    (fixture.floor, fixture.ceiling) =
        room_floor(r#"[{"x":0.0,"z":0.0,"width":7.0,"depth":5.0}]"#)?;
    fixture
        .obstacles
        .push(WallAabb::with_y(2.9, 0.0, -1.0, 0.2, 2.0, 7.0));
    let mut world = AiWorld::new();
    let _handle = register(&mut world, 0, AiDef::default(), Vec3::new(0.5, 0.0, 2.5));
    let goal = Vec3::new(6.5, 0.0, 2.5);
    assert!(world.set_navigation_goal("agent_0", goal));
    let mut queries = 0_usize;
    for _ in 0_u16..40 {
        let mut out = AiOutcome::default();
        world.tick(&fixture.context(0.05, &[]), &mut out);
        queries = queries.saturating_add(out.path_queries);
        let agent = world.agent("agent_0").ok_or("missing obstructed actor")?;
        assert!(
            agent.position.x + agent.profile.radius <= 2.9,
            "live prop must never be crossed while blocked"
        );
    }
    assert!(
        (1..=5).contains(&queries),
        "unchanged failure must not search every frame"
    );
    fixture.obstacles.clear();
    for _ in 0_u16..140 {
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    }
    assert!(
        world
            .agent("agent_0")
            .ok_or("missing recovered actor")?
            .position
            .distance(goal)
            < 0.23,
        "the normal planner and mover must recover after the prop is removed"
    );
    Ok(())
}

/// Two ordinary movers previously occupied each other. A 49-node open floor
/// protects physical passing, then a twelve-agent burst verifies that a shared
/// eight-query cap defers work fairly instead of starving later agents.
#[test]
fn opposing_actors_pass_without_overlap_and_query_budget_rotates() -> Result<(), String> {
    let mut fixture = Fixture::new(grid(7, 7, &(0_usize..49).collect::<Vec<_>>()))?;
    (fixture.floor, fixture.ceiling) =
        room_floor(r#"[{"x":0.0,"z":0.0,"width":7.0,"depth":7.0}]"#)?;
    let mut world = AiWorld::new();
    let _handle = register(&mut world, 0, AiDef::default(), Vec3::new(1.5, 0.0, 3.5));
    let _second_handle = register(&mut world, 1, AiDef::default(), Vec3::new(5.5, 0.0, 3.5));
    assert!(world.set_navigation_goal("agent_0", Vec3::new(5.5, 0.0, 3.5)));
    assert!(world.set_navigation_goal("agent_1", Vec3::new(1.5, 0.0, 3.5)));
    for _ in 0_u16..140 {
        fixture.targets = world
            .agents()
            .iter()
            .map(|agent| AiTarget {
                handle: agent.handle,
                instance_id: agent.instance_id.clone(),
                role: agent.role.clone(),
                behavior: agent.def.behavior,
                position: agent.position,
                radius: agent.profile.radius,
                height: agent.profile.height,
                caught: false,
            })
            .collect();
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
        let first = world.agent("agent_0").ok_or("missing first mover")?;
        let second = world.agent("agent_1").ok_or("missing second mover")?;
        assert!(
            first.position.distance(second.position) + 1.0e-5
                >= first.profile.radius + second.profile.radius,
            "passing actors must not overlap in any tick"
        );
    }
    assert!(
        world
            .agent("agent_0")
            .ok_or("missing first arrival")?
            .position
            .x
            > 5.0
    );
    assert!(
        world
            .agent("agent_1")
            .ok_or("missing second arrival")?
            .position
            .x
            < 2.0
    );

    world.clear();
    fixture.targets.clear();
    for slot in 0_u32..12 {
        let _burst_handle = register(&mut world, slot, AiDef::default(), Vec3::new(0.5, 0.0, 0.5));
        assert!(world.set_navigation_goal(&format!("agent_{slot}"), Vec3::new(6.5, 0.0, 6.5)));
    }
    for _ in 0_u16..4 {
        let mut out = AiOutcome::default();
        world.tick(&fixture.context(0.05, &[]), &mut out);
        assert!(out.path_queries <= crate::engine::ai::MAX_PATH_QUERIES_PER_TICK);
    }
    assert!(
        world.agents().iter().all(|agent| agent.path_queries > 0),
        "later agents must receive a deferred search opportunity"
    );
    Ok(())
}

/// A fast door formerly tested only the final angle and crossed a body at
/// mid-swing. One leaf and three navigation nodes prove intermediate contact,
/// transient planner blockage and reopening after the obstruction clears.
#[test]
fn fast_obstructed_door_checks_its_swing_and_routes_recover_after_clear() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"door_probe","name":"Door probe",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"x":0.0,"z":0.0,"width":20.0,"depth":20.0}],
        "doors":[{"id":"probe","x":10.0,"z":10.0,"width":1.0,"height":2.0,
        "rotation_degrees":0.0,"swing_degrees":90.0,"open_speed_degrees":720.0,
        "open_direction":"left","initial_state":"closed","material":"unused"}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let mut doors = Doors::from_level(&level);
    assert!(doors.request_open("probe"));
    let _moved = doors.advance(0.5, |_, leaf| {
        let angle = leaf.dir_z.abs().atan2(leaf.dir_x.abs()).to_degrees();
        (40.0..50.0).contains(&angle)
    });
    let leaf = doors.get(0).ok_or("missing probe door")?;
    assert!(
        leaf.obstructed && leaf.angle().abs() < 50.0,
        "an intermediate actor must stop a fast leaf before its clear final pose"
    );
    assert!(doors.door_obstructed("probe"));
    let mut record = grid(3, 1, &[0, 1, 2]);
    record.portals.push(NavPortal {
        door: "probe".into(),
    });
    *record.cell_portal.get_mut(1).ok_or("missing portal cell")? = 0;
    let nav = NavMesh::from_record(record)?;
    let start = Vec3::new(0.5, 0.0, 0.5);
    let goal = Vec3::new(2.5, 0.0, 0.5);
    assert!(
        !matches!(nav.path(&PathQuery { class: 0, start, goal, can_open_doors: true, max_expansions: 16, doors: &doors }, &mut NavScratch::new()), PathResult::Path(path) if path.complete),
        "open capability must not treat a physically obstructed leaf as passable"
    );
    let _moved_after_clear = doors.advance(0.5, |_, _| false);
    assert!(doors.door_open("probe") && !doors.door_obstructed("probe"));
    assert!(
        matches!(nav.path(&PathQuery { class: 0, start, goal, can_open_doors: true, max_expansions: 16, doors: &doors }, &mut NavScratch::new()), PathResult::Path(path) if path.complete),
        "clearing the obstacle must restore the ordinary route without a rebake"
    );
    Ok(())
}

/// Native closing-door recovery deadlocked after unlock: the obstructed start
/// portal prevented a route, so no successful route ever requested reopening.
/// One leaf and 21 hand-authored nodes protect a bounded nearby retry without
/// making a locked door operable or requiring a full map bake.
#[test]
fn obstructed_closing_start_portal_can_request_reopening_after_unlock() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"door_recovery","name":"Door recovery",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"x":0.0,"z":0.0,"width":7.0,"depth":3.0}],
        "doors":[{"id":"probe","x":3.0,"z":2.2,"width":1.4,"height":2.2,
        "rotation_degrees":90.0,"swing_degrees":90.0,"open_speed_degrees":240.0,
        "open_direction":"left","initial_state":"open","material":"unused"}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let mut record = grid(7, 3, &(0_usize..21).collect::<Vec<_>>());
    record.portals.push(NavPortal {
        door: "probe".into(),
    });
    *record
        .cell_portal
        .get_mut(9)
        .ok_or("missing occupied portal")? = 0;
    let mut fixture = Fixture::new(record)?;
    fixture.floor = WalkableFloor::from_level(&level);
    fixture.ceiling = WalkableCeiling::from_level(&level);
    fixture.doors = Doors::from_level(&level);
    let position = Vec3::new(2.724_319, 0.0, 1.04321);
    assert!(fixture.doors.request_close("probe"));
    let _door_steps = fixture.doors.advance(0.5, |_, candidate| {
        candidate.overlaps_disc(position.x, position.z, 0.3)
    });
    assert!(fixture.doors.door_obstructed("probe"));
    let _locked = fixture.doors.set_locked("probe", true);
    let mut world = AiWorld::new();
    let _actor = register(
        &mut world,
        0,
        AiDef {
            can_open_doors: true,
            ..AiDef::default()
        },
        position,
    );
    assert!(world.set_navigation_goal("agent_0", Vec3::new(1.5, 0.0, 1.5)));
    let mut locked = AiOutcome::default();
    world.tick(&fixture.context(0.05, &[]), &mut locked);
    assert!(
        locked.door_requests.is_empty(),
        "a locked leaf must never be reopened by AI"
    );
    let _unlocked = fixture.doors.set_locked("probe", false);
    let mut request = AiOutcome::default();
    world.tick(&fixture.context(0.8, &[]), &mut request);
    assert_eq!(
        request.door_requests.len(),
        1,
        "a failed start portal still needs one nearby reopen request"
    );
    for _ in 0_u8..4 {
        let mut held = AiOutcome::default();
        world.tick(&fixture.context(0.05, &[]), &mut held);
        assert!(
            held.door_requests.is_empty(),
            "nearby recovery must share the path-attempt cooldown"
        );
    }
    assert!(fixture.doors.request_open("probe"));
    let _reopened_steps = fixture.doors.advance(0.5, |_, _| false);
    assert!(fixture.doors.door_open("probe"));
    for _ in 0_u16..100 {
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    }
    assert!(
        world
            .agent("agent_0")
            .ok_or("missing recovered actor")?
            .position
            .distance(Vec3::new(1.5, 0.0, 1.5))
            < 0.06,
        "ordinary movement must resume after the closing leaf is reopened"
    );
    Ok(())
}

/// A short body lifting a legal step formerly skipped a suspended solid
/// between its disjoint old/new body bands. One floor sampler and two nodes
/// protect the common static/item/door sweep, planner overlay and smoothing;
/// an unobstructed rim step must still pass. No assets or map bake are used.
#[test]
fn lifted_short_body_sweeps_solids_between_disjoint_endpoint_bands() -> Result<(), String> {
    let level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"lifted_body","name":"Lifted body",
        "spawn":{"x":0.5,"z":0.5},"rooms":[{"x":0.0,"z":0.0,"width":2.0,"depth":2.0}],
        "floor_regions":[{"x":1.0,"z":0.0,"width":1.0,"depth":2.0,"offset_y":0.4}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let floor = WalkableFloor::from_level(&level);
    let ceiling = WalkableCeiling::from_level(&level);
    let step_walls = level.collision_aabbs();
    let index = CollisionIndex::build(&step_walls);
    let body = AgentMove {
        position: Vec3::new(0.975, 0.0, 1.0),
        yaw_degrees: 0.0,
        radius: 0.02,
        height: 0.1,
        step_height: 0.4,
        max_slope: 1.0,
        speed_mps: 1.0,
    };
    let waypoint = Vec3::new(1.2, 0.4, 1.0);
    let mut clear_body = body;
    assert!(
        matches!(clear_body.step_with_solids(
        waypoint, 0.05, &step_walls, &index, &floor, &ceiling, &[], &[],
    ), MoveStep::Moved { position, yaw_degrees: _, speed_mps: _ } if (position.y - 0.4).abs() < 1.0e-5),
        "the full envelope must retain the legal stepped-rim exemption"
    );
    let suspended = WallAabb::with_y(0.99, 0.2, 0.8, 0.02, 0.1, 0.4);
    let leaf = DoorCollider::from_pose([1.0, 0.2, 0.8], [0.0, 1.0], 0.4, 0.02, 0.1);
    let mut static_walls = step_walls.clone();
    static_walls.push(suspended);
    let static_index = CollisionIndex::build(&static_walls);
    for (walls, collision_index, leaves, items) in [
        (static_walls.as_slice(), &static_index, &[][..], &[][..]),
        (
            step_walls.as_slice(),
            &index,
            &[][..],
            std::slice::from_ref(&suspended),
        ),
        (
            step_walls.as_slice(),
            &index,
            std::slice::from_ref(&leaf),
            &[][..],
        ),
    ] {
        let mut blocked_body = body;
        assert!(
            matches!(
                blocked_body.step_with_solids(
                    waypoint,
                    0.05,
                    walls,
                    collision_index,
                    &floor,
                    &ceiling,
                    leaves,
                    items,
                ),
                MoveStep::Blocked
            ),
            "lifting through an intermediate static, item or leaf solid must be refused"
        );
    }
    assert_lifted_route_blockage(&body, suspended)
}

fn assert_lifted_route_blockage(body: &AgentMove, suspended: WallAabb) -> Result<(), String> {
    let mut record = grid(2, 1, &[0, 1]);
    *record.classes.first_mut().ok_or("missing class")? =
        crate::engine::package::navigation::NavClass {
            radius: body.radius,
            height: body.height,
            step_height: body.step_height,
            max_slope: body.max_slope,
        };
    *record.cell_y.get_mut(1).ok_or("missing upper surface")? = 0.4;
    let mut fixture = Fixture::new(record)?;
    fixture.obstacles.push(suspended);
    let from = Vec3::new(0.5, 0.0, 0.5);
    let to = Vec3::new(1.5, 0.4, 0.5);
    // Move the same thin suspended item onto this two-node segment's Z.
    *fixture.obstacles.first_mut().ok_or("missing item")? =
        WallAabb::with_y(0.99, 0.2, 0.3, 0.02, 0.1, 0.4);
    let ctx = fixture.context(0.05, &[]);
    assert!(!ctx.obstacle_blocked(from, body.radius, body.height));
    assert!(!ctx.obstacle_blocked(to, body.radius, body.height));
    assert!(ctx.obstacle_segment_blocked(from, to, body.radius, body.height));
    assert!(
        !fixture.nav.segment_clear(0, from, to, &ctx, false),
        "smoothing must check the lifted body envelope"
    );
    assert!(
        !matches!(fixture.nav.path(&PathQuery {
        class: 0, start: from, goal: to, can_open_doors: false, max_expansions: 8, doors: &ctx,
    }, &mut NavScratch::new()), PathResult::Path(path) if path.complete),
        "A* must not certify the suspended-solid crossing that actual movement rejects"
    );
    let mut door_record = fixture.nav.grid().clone();
    door_record.portals.push(NavPortal {
        door: "suspended".into(),
    });
    *door_record
        .cell_portal
        .first_mut()
        .ok_or("missing door portal")? = 0;
    let door_mesh = NavMesh::from_record(door_record)?;
    let suspended_door = SuspendedDoor(DoorCollider::from_pose(
        [1.0, 0.2, 0.3],
        [0.0, 1.0],
        0.4,
        0.02,
        0.1,
    ));
    assert!(
        !matches!(door_mesh.path(&PathQuery {
        class: 0, start: from, goal: to, can_open_doors: false, max_expansions: 8, doors: &suspended_door,
    }, &mut NavScratch::new()), PathResult::Path(path) if path.complete),
        "a closed leaf between disjoint body bands must obstruct a lifted route"
    );
    let openable = door_mesh.path(
        &PathQuery {
            class: 0,
            start: from,
            goal: to,
            can_open_doors: true,
            max_expansions: 8,
            doors: &suspended_door,
        },
        &mut NavScratch::new(),
    );
    assert!(
        matches!(openable, PathResult::Path(path) if path.complete && path.door_requests == ["suspended"]),
        "an agent that can open the crossed leaf must actually request it despite clear endpoint body bands"
    );
    Ok(())
}

// The ghost vignette needs a real run without changing the actor's future walk
// speed. One 25-cell CPU fixture also proves malformed speed cannot replace a
// valid goal; no assets, GPU or map bake and only three simulation ticks.
#[test]
fn scripted_run_speed_is_bounded_and_plain_navigation_restores_walking() -> Result<(), String> {
    let mut fixture = Fixture::new(grid(5, 5, &(0_usize..25).collect::<Vec<_>>()))?;
    let (floor, ceiling) = room_floor(r#"[{"x":0,"z":0,"width":5,"depth":5,"height":3}]"#)?;
    fixture.floor = floor;
    fixture.ceiling = ceiling;
    let mut world = AiWorld::new();
    let def = AiDef::default();
    let walk_speed = def.walk_speed;
    let _handle = register(&mut world, 0, def, Vec3::new(1.5, 0.0, 1.5));
    let goal = Vec3::new(3.5, 0.0, 1.5);
    assert!(world.set_navigation_goal_with_speed("agent_0", goal, Some(2.8)));
    assert!(!world.set_navigation_goal_with_speed("agent_0", Vec3::ZERO, Some(f32::NAN)));
    assert_eq!(
        world
            .agent("agent_0")
            .ok_or("missing agent")?
            .navigation_goal,
        Some(goal)
    );
    for _ in 0_u8..2 {
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    }
    let running = world.agent("agent_0").ok_or("missing agent")?;
    assert!(
        running.speed_mps > walk_speed,
        "position={:?} speed={} override={:?} waypoints={:?}",
        running.position,
        running.speed_mps,
        running.navigation_speed,
        running.path.waypoints
    );
    assert!(world.set_navigation_goal("agent_0", goal));
    world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    let agent = world.agent("agent_0").ok_or("missing agent")?;
    assert!(agent.navigation_speed.is_none());
    assert!(agent.speed_mps <= walk_speed + 1.0e-5);
    world.reset();
    assert!(
        world
            .agent("agent_0")
            .ok_or("missing reset agent")?
            .navigation_speed
            .is_none()
    );
    Ok(())
}

// A moving target used to erase its pursuer's route between budgeted searches.
// This 81-cell fixture checks continuous pursuit, bounded queries and immediate
// explicit stopping in 12 ticks; no baked map, assets or renderer.
#[test]
fn moving_targets_keep_routes_between_replans_and_hold_stops() -> Result<(), String> {
    let mut fixture = Fixture::new(grid(9, 9, &(0_usize..81).collect::<Vec<_>>()))?;
    let (floor, ceiling) = room_floor(r#"[{"x":0,"z":0,"width":9,"depth":9,"height":3}]"#)?;
    fixture.floor = floor;
    fixture.ceiling = ceiling;
    let mut world = AiWorld::new();
    let _handle = register(&mut world, 0, AiDef::default(), Vec3::new(1.5, 0.0, 1.5));
    for step in 0_u16..12 {
        let goal = Vec3::new(7.5, 0.0, f32::from(step).mul_add(0.3, 2.0));
        assert!(world.set_navigation_goal_with_speed("agent_0", goal, Some(2.0)));
        world.set_combat_facing("agent_0", goal);
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
        if step > 1 {
            assert!(
                world.agent("agent_0").ok_or("agent")?.speed_mps > 0.1,
                "pursuit stopped at {step}"
            );
        }
    }
    let agent = world.agent("agent_0").ok_or("agent")?;
    assert!(
        agent.path_queries <= 4,
        "target updates must respect query cooldown"
    );
    let stopped = agent.position;
    assert!(world.set_navigation_goal("agent_0", stopped));
    world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    assert_eq!(world.agent("agent_0").ok_or("agent")?.position, stopped);
    Ok(())
}

// A short certified corridor and a live non-target actor verify that a
// periodic pursuit replan cannot restart the stall window or its first leg.
#[test]
fn equivalent_pursuit_replan_preserves_stall_until_route_really_changes() -> Result<(), String> {
    let mut fixture = Fixture::new(grid(7, 1, &(0..7).collect::<Vec<_>>()))?;
    (fixture.floor, fixture.ceiling) =
        room_floor(r#"[{"x":0,"z":0,"width":7,"depth":1,"height":3}]"#)?;
    fixture.targets = vec![
        AiTarget {
            handle: crate::engine::ai::PLAYER_TARGET_HANDLE,
            instance_id: "player".into(),
            role: Some("player".into()),
            behavior: AiBehavior::Idler,
            position: Vec3::new(6.5, 0.0, 0.5),
            radius: 0.3,
            height: 1.8,
            caught: false,
        },
        AiTarget {
            handle: EntityHandle::from_parts(99, 0),
            instance_id: "blocker".into(),
            role: None,
            behavior: AiBehavior::Idler,
            position: Vec3::new(1.24, 0.0, 0.5),
            radius: 0.5,
            height: 1.8,
            caught: false,
        },
    ];
    let mut world = AiWorld::new();
    let _actor = register(
        &mut world,
        0,
        AiDef {
            behavior: AiBehavior::Predator,
            reacts_to: vec!["player".into()],
            sight_fov_degrees: 360.0,
            ..AiDef::default()
        },
        Vec3::new(0.5, 0.0, 0.5),
    );
    let mut checked = false;
    let mut deadlock = false;
    for _ in 0..18_u8 {
        let last = world.agent("agent_0").ok_or("agent")?;
        let before = last.stuck_seconds;
        let queries = last.path_queries;
        world.tick(&fixture.context(0.04, &[]), &mut AiOutcome::default());
        let current = world.agent("agent_0").ok_or("agent")?;
        if queries > 0 && current.path_queries > queries && before > 0.35 {
            checked = true;
            assert!(
                current.stuck_seconds >= before || current.path.waypoints.is_empty(),
                "equivalent replan must retain the active stalled leg"
            );
        }
        deadlock |= before > 0.45 && current.path.waypoints.is_empty();
    }
    assert!(
        checked && deadlock,
        "the equivalent 0.50 s replan must leave time to detect a 0.55 s deadlock"
    );
    Ok(())
}

// These two tiny fixtures protect the outward-search deadline, genuine observed
// memory and completed-route admission, absent from ordinary chase coverage.
// They use at most 81 synthetic cells, no assets/bakes/GPU and bounded CPU ticks.
#[test]
fn predator_search_deadline_uses_observations_and_completed_routes() -> Result<(), String> {
    let mut f = Fixture::new(grid(9, 9, &(0..81).collect::<Vec<_>>()))?;
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"search_floor","name":"Search floor","spawn":{"x":1,"z":1},"rooms":[{"x":0,"z":0,"width":9,"depth":9,"height":3}]}"#).map_err(|error| error.to_string())?;
    f.floor = WalkableFloor::from_level(&level);
    f.ceiling = WalkableCeiling::from_level(&level);
    let mut world = AiWorld::new();
    let def = AiDef {
        behavior: AiBehavior::Predator,
        reacts_to: vec!["player".into()],
        sight_fov_degrees: 360.0,
        search_after_seconds: 1.0,
        search_radius: 6.0,
        wander_radius: 0.65,
        ..AiDef::default()
    };
    let handle = register(&mut world, 0, def.clone(), Vec3::new(4.5, 0.0, 4.5));
    let seen = Vec3::new(4.5, 0.0, 6.5);
    f.targets.push(AiTarget {
        handle: crate::engine::ai::PLAYER_TARGET_HANDLE,
        instance_id: "player".into(),
        role: Some("player".into()),
        behavior: AiBehavior::Idler,
        position: seen,
        radius: 0.3,
        height: 1.8,
        caught: false,
    });
    world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
    f.targets.first_mut().ok_or("target")?.position = Vec3::splat(99.0);
    world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
    let investigating = world.agent("agent_0").ok_or("agent")?;
    assert!(matches!(investigating.state, AiState::Investigate { point } if point == seen));
    assert!(
        investigating.controller.runs.is_empty(),
        "baseline memory must not pin a task owner"
    );
    for _ in 0_u8..5 {
        world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
    }
    let searching = world.agent("agent_0").ok_or("agent")?;
    let AiState::Wander { destination } = searching.state else {
        return Err("No outward search".into());
    };
    assert!(destination.distance(seen) >= 2.0);
    assert!(
        searching.path.complete,
        "partial/unreachable routes cannot become search goals"
    );
    assert!(
        destination.x < 9.0 && destination.z < 9.0,
        "hidden live target is never a search goal"
    );
    let memory = searching.search.as_ref().ok_or("search memory")?;
    let until = memory.until;
    assert_eq!(memory.point, seen);
    let mut record = crate::engine::ai::travel::Record::capture(searching, |_| None)?;
    let turn = glam::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
    record.transform(Vec3::ZERO, Vec3::new(20.0, 0.0, 0.0), turn);
    let mut restored = AiWorld::new();
    let _restored_handle = register(&mut restored, 0, def, Vec3::ZERO);
    restored.restore_passenger("agent_0", &record, Vec3::ZERO, 0.0, |_| None)?;
    let restored_memory = restored
        .agent("agent_0")
        .ok_or("restored")?
        .search
        .as_ref()
        .ok_or("restored memory")?;
    assert_eq!(restored_memory.until, until);
    assert!(
        restored_memory
            .point
            .distance(turn * seen + Vec3::new(20.0, 0.0, 0.0))
            < 0.001
    );
    let mut stay_position = None;
    let mut moved_beyond_roam = false;
    for _ in 0_u8..40 {
        let mut out = AiOutcome::default();
        world.tick(&f.context(0.05, &[]), &mut out);
        let actor = world.agent("agent_0").ok_or("searching actor")?;
        let on_search_leg =
            matches!(actor.state, AiState::Wander { destination: next } if next == destination);
        let outside_roam =
            (actor.position.x - actor.home.x).hypot(actor.position.z - actor.home.z) > 0.65;
        if let Some(held_position) = stay_position {
            moved_beyond_roam |= on_search_leg
                && outside_roam
                && actor.position.distance(held_position) > 0.15
                && !out.moved.is_empty();
        } else if on_search_leg && outside_roam {
            stay_position = Some(actor.position);
            world.complete_script_move(handle, crate::engine::entities::sequences::AfterMove::Stay);
        }
    }
    assert!(
        moved_beyond_roam,
        "Stay must leave the active lost-target search leg walking beyond the roam radius"
    );
    Ok(())
}

#[test]
fn predator_search_refuses_unavailable_areas_and_reacts_to_fresh_noise_and_sight()
-> Result<(), String> {
    for limited in [false, true] {
        let mut f = Fixture::new(grid(1, 1, &[0]))?;
        let mut world = AiWorld::new();
        let mut def = AiDef {
            behavior: AiBehavior::Predator,
            reacts_to: vec!["player".into()],
            sight_fov_degrees: 360.0,
            search_after_seconds: 0.5,
            ..AiDef::default()
        };
        assert!(def.is_valid());
        def.search_radius = 1.0;
        assert!(!def.is_valid());
        def.search_radius = 12.0;
        if limited {
            def.home_bounds = Some(crate::engine::ai::AiHomeBounds {
                x: 0.0,
                z: 0.0,
                width: 0.1,
                depth: 0.1,
                min_y: 0.0,
                max_y: 0.0,
            });
        }
        let _handle = register(&mut world, 0, def, Vec3::new(0.5, 0.0, 0.5));
        f.targets.push(AiTarget {
            handle: crate::engine::ai::PLAYER_TARGET_HANDLE,
            instance_id: "player".into(),
            role: Some("player".into()),
            behavior: AiBehavior::Idler,
            position: Vec3::new(0.5, 0.0, 2.5),
            radius: 0.3,
            height: 1.8,
            caught: false,
        });
        world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
        f.targets.first_mut().ok_or("target")?.position = Vec3::splat(99.0);
        for _ in 0_u8..8 {
            world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
        }
        let actor = world.agent("agent_0").ok_or("actor")?;
        assert!(matches!(actor.state, AiState::Idle));
        assert!(
            actor.path_goal.is_none(),
            "a trapped monster must not install an unreachable route"
        );
        let last_seen = actor.last_seen_at;
        f.noises.push(crate::engine::ai::AiStimulus {
            position: Vec3::new(0.5, 0.0, 1.5),
            radius: 6.0,
            loudness: 1.0,
            category: "movement".into(),
            source: None,
            age: 0.0,
            player_movement: None,
            movement_serial: None,
        });
        world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
        let heard = world.agent("agent_0").ok_or("actor")?;
        assert!(matches!(heard.state, AiState::Investigate { point: _ }));
        let until = heard.search.as_ref().ok_or("memory")?.until;
        for _ in 0_u8..12 {
            f.noises.first_mut().ok_or("noise")?.age += 0.25;
            world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
        }
        let quiet = world.agent("agent_0").ok_or("actor")?;
        assert_eq!(
            quiet.last_seen_at, last_seen,
            "hearing must never become a visual sighting"
        );
        assert_eq!(
            quiet.search.as_ref().ok_or("memory")?.until,
            until,
            "one retained noise cannot rearm the timer"
        );
        assert!(matches!(quiet.state, AiState::Idle));
        f.noises.clear();
        f.targets.first_mut().ok_or("target")?.position = Vec3::new(0.5, 0.0, 1.5);
        world.tick(&f.context(0.25, &[]), &mut AiOutcome::default());
        let reacquired = world.agent("agent_0").ok_or("actor")?;
        assert!(matches!(reacquired.state, AiState::Pursue { target: _ }));
        assert!(reacquired.last_seen_at > last_seen);
    }
    Ok(())
}

// Nine anchors force a continuation beyond the eight-query frame budget. The
// disconnected case protects liveness; the other cases protect shortest-route
// and authored tie order across batches. Two agents also exercise budget fairness.
#[test]
fn shelter_sweeps_finish_fairly_and_compare_later_reachable_routes() -> Result<(), String> {
    let cells: Vec<usize> = (0..60).filter(|i| ![3, 4].contains(&(i % 20))).collect();
    let mut record = grid(20, 3, &cells);
    for &cell in &cells {
        if cell % 20 >= 5 {
            *record
                .region
                .first_mut()
                .and_then(|r| r.get_mut(cell))
                .ok_or("region")? = 1;
        }
    }
    let mut fixture = Fixture::new(record)?;
    fixture.targets.push(AiTarget {
        handle: EntityHandle::from_parts(100, 0),
        instance_id: "threat".into(),
        role: Some("threat".into()),
        behavior: AiBehavior::Predator,
        position: Vec3::new(0.5, 0.0, 2.5),
        radius: 0.2,
        height: 1.0,
        caught: false,
    });
    let nearest = [1.5, 0.0, 1.5];
    let mut disconnected: Vec<_> = (5_u16..13)
        .map(|x| [f32::from(x) + 0.5, 0.0, 1.5])
        .collect();
    disconnected.push(nearest);
    let mut later_nearer = vec![[2.5, 0.0, 1.5]; 8];
    later_nearer.push(nearest);
    let first_tie = [1.5, 0.0, 0.5];
    let mut tied = vec![[2.5, 0.0, 1.5]; 9];
    *tied.first_mut().ok_or("first tie")? = first_tie;
    *tied.last_mut().ok_or("last tie")? = [1.5, 0.0, 2.5];
    for (anchors, expected) in [
        (disconnected, nearest),
        (later_nearer, nearest),
        (tied, first_tie),
    ] {
        let mut world = AiWorld::new();
        for slot in 1..=2 {
            let _handle = register(
                &mut world,
                slot,
                AiDef {
                    behavior: AiBehavior::Skittish,
                    reacts_to: vec!["threat".into()],
                    hide_anchors: anchors.clone(),
                    sight_fov_degrees: 360.0,
                    hearing_range: 0.0,
                    ..AiDef::default()
                },
                Vec3::new(0.5, 0.0, 1.5),
            );
        }
        let mut selected = [false; 2];
        for tick in 0_u8..50 {
            let mut out = AiOutcome::default();
            world.tick(&fixture.context(0.1, &[]), &mut out);
            assert!(out.path_queries <= crate::engine::ai::MAX_PATH_QUERIES_PER_TICK);
            for (index, agent) in world.agents().iter().enumerate() {
                if let AiState::Hide { destination } = agent.state {
                    assert!(destination.distance(Vec3::from_array(expected)) < 0.001);
                    *selected.get_mut(index).ok_or("agent")? = true;
                }
                if tick == 0 {
                    assert_eq!(
                        agent.position,
                        Vec3::new(0.5, 0.0, 1.5),
                        "pending routes share one stationary origin"
                    );
                }
            }
            if selected.iter().all(|done| *done) {
                break;
            }
        }
        assert!(
            selected.iter().all(|done| *done),
            "both agents eventually reach their ninth candidate"
        );
    }
    Ok(())
}

/// A small in-memory floor uses the normal navigation bake to include the
/// entire swing portal (rather than tagging a single hand-picked cell).
fn door_retreat_fixture() -> Result<Fixture, String> {
    door_retreat_fixture_with_detour(false)
}

pub(in crate::engine) fn door_retreat_fixture_with_detour(detour: bool) -> Result<Fixture, String> {
    let mut level = LevelDef::from_json(
        r#"{"schema":"places-level","format_version":1,"id":"retreat","name":"Retreat",
         "spawn":{"x":0.5,"z":0.5},"rooms":[{"x":0,"z":0,"width":6,"depth":4}],
         "walls":[{"x":0,"z":2,"width":6,"depth":0.1,"height":2.8,
                   "openings":[{"offset":2,"width":1.4,"height":2.2}]}],
         "doors":[{"id":"swing","x":2,"z":2.05,"width":1.4,"height":2.2,
                   "swing_degrees":90,"open_direction":"left","obstruction":"stop"}]}"#,
    )
    .map_err(|error| error.to_string())?;
    if detour {
        let wall = level.walls.first_mut().ok_or("missing divider")?;
        let mut passage = wall.openings.first().ok_or("missing opening")?.clone();
        passage.offset = 0.3;
        passage.width = 1.2;
        wall.openings.push(passage);
    }
    let floor = WalkableFloor::from_level(&level);
    let ceiling = WalkableCeiling::from_level(&level);
    let doors = Doors::from_level(&level);
    let walls = level.collision_aabbs();
    let (grid, _) = crate::map_compiler::navigation::bake(
        &crate::map_compiler::navigation::NavBakeInput {
            level: &level,
            walls: &walls,
            floor: &floor,
            ceiling: &ceiling,
            doors: &doors,
            classes: &[NavAgentProfile::reference().class()],
            obstacles: &[],
            walk_proxies: &[],
        },
        &crate::map_compiler::navigation::NavBakeOptions::default(),
    )?;
    let mut fixture = Fixture::new(grid)?;
    fixture.index = CollisionIndex::build(&walls);
    fixture.walls = walls;
    fixture.floor = floor;
    fixture.ceiling = ceiling;
    fixture.doors = doors;
    Ok(fixture)
}

fn door_tick(world: &mut AiWorld, fixture: &mut Fixture) -> Result<AiOutcome, String> {
    let leaves = fixture.doors.colliders();
    let mut context = fixture.context(0.05, &[]);
    context.leaves = &leaves;
    let mut out = AiOutcome::default();
    world.tick(&context, &mut out);
    let actor = world.agent("agent_0").ok_or("missing door actor")?;
    for (id, _) in &out.door_requests {
        let _started = fixture.doors.request_open_from(id, Some(actor.position));
    }
    let _steps = fixture.doors.advance(0.05, |_, leaf| {
        (leaf.overlaps_body_y(actor.position.y, actor.profile.height)
            && leaf.overlaps_disc(actor.position.x, actor.position.z, actor.profile.radius))
            || fixture
                .obstacles
                .iter()
                .any(|solid| crate::engine::entities::door_pose_hits_box(leaf, solid))
            || fixture.targets.iter().any(|target| {
                leaf.overlaps_body_y(target.position.y, target.height)
                    && leaf.overlaps_disc(target.position.x, target.position.z, target.radius)
            })
    });
    Ok(out)
}

fn in_baked_portal(nav: &NavMesh, point: Vec3) -> bool {
    let grid = nav.grid();
    grid.cell_at(point.x, point.z)
        .and_then(|(x, z)| grid.index_of(x, z))
        .and_then(|node| grid.cell_portal.get(node))
        .is_some_and(|id| *id != NO_PORTAL)
}

// Protect the deadlock where a physically clear retreat starts inside many
// live portal cells. The one-door fixture also proves a wall-sized obstruction
// remains solid and switching the route away drops the opening interaction.
#[test]
fn one_way_door_retreat_respects_portal_obstruction_and_changed_leg() -> Result<(), String> {
    let start = Vec3::new(2.7, 0.0, 1.5);
    let target = Vec3::new(2.7, 0.0, 2.7);
    let radius = 1.45;
    for blocked in [false, true] {
        let mut fixture = door_retreat_fixture()?;
        assert!(
            fixture
                .nav
                .grid()
                .cell_portal
                .iter()
                .filter(|id| **id != NO_PORTAL)
                .count()
                > 20
        );
        assert!(
            in_baked_portal(&fixture.nav, start),
            "actor must start inside the full baked portal"
        );
        let mut world = AiWorld::new();
        let _actor = register(
            &mut world,
            0,
            AiDef {
                behavior: AiBehavior::Wanderer,
                can_open_doors: true,
                walk_speed: 1.2,
                wander_radius: radius,
                idle_seconds: 20.0,
                ..AiDef::default()
            },
            start,
        );
        assert!(world.force_state(
            "agent_0",
            AiState::Wander {
                destination: target
            }
        ));
        let _first = door_tick(&mut world, &mut fixture)?;
        if blocked {
            // Install three solid sides only after the initial route was built.
            // The closed leaf and its jambs cover the fourth side.
            fixture.obstacles.extend([
                WallAabb::with_y(2.10, 0.0, 0.5, 0.1, 2.1, 1.56),
                WallAabb::with_y(3.21, 0.0, 0.5, 0.1, 2.1, 1.56),
                WallAabb::with_y(2.20, 0.0, 1.08, 1.01, 2.1, 0.1),
            ]);
        }
        let mut cleared_portal = false;
        let mut moved_back = false;
        for _ in 0_u8..80 {
            let was_open = fixture.doors.door_open("swing");
            let _out = door_tick(&mut world, &mut fixture)?;
            let position = world.agent("agent_0").ok_or("missing actor")?.position;
            assert!((position.x - start.x).hypot(position.z - start.z) <= radius);
            if !was_open {
                moved_back |= position.z < start.z - 0.08;
                cleared_portal |= !in_baked_portal(&fixture.nav, position);
            }
        }
        if blocked {
            assert!(
                !cleared_portal && !fixture.doors.door_open("swing"),
                "real solids must prevent retreat and opening"
            );
            fixture.obstacles.clear();
            assert!(world.set_navigation_goal("agent_0", Vec3::new(2.7, 0.0, 0.7)));
            for _ in 0_u8..24 {
                assert!(
                    door_tick(&mut world, &mut fixture)?
                        .door_requests
                        .is_empty(),
                    "new route must never request the old door"
                );
            }
            let rerouted = world.agent("agent_0").ok_or("missing rerouted actor")?;
            assert!(
                rerouted.position.z < 1.0,
                "the new leg must leave the old door behind"
            );
        } else {
            assert!(
                moved_back && cleared_portal,
                "actor must physically retreat through the marked portal"
            );
            assert!(
                fixture.doors.door_open("swing"),
                "leaf must fully open after retreat"
            );
            let reached = world
                .agent("agent_0")
                .ok_or("missing routed actor")?
                .position;
            assert!(
                reached.z > 2.4,
                "actor should resume its route across the door: {reached:?}"
            );
        }
    }
    Ok(())
}

// A 20 cm grid with a sub-metre radius reproduces the projected-goal bug in
// a compact room. Observing multiple goals and accepted movement prevents a
// range check that technically passes by freezing the agent.
#[test]
fn small_wander_radius_keeps_multiple_real_goals_and_walks() -> Result<(), String> {
    let mut fixture = door_retreat_fixture()?;
    let home = Vec3::new(4.8, 0.0, 2.8);
    let radius = 0.65;
    let mut world = AiWorld::new();
    let _actor = register(
        &mut world,
        0,
        AiDef {
            behavior: AiBehavior::Wanderer,
            wander_radius: radius,
            idle_seconds: 0.35,
            walk_speed: 0.75,
            ..AiDef::default()
        },
        home,
    );
    let mut goals = Vec::new();
    let mut moved = false;
    for _ in 0_u16..180 {
        let _out = door_tick(&mut world, &mut fixture)?;
        let actor = world.agent("agent_0").ok_or("missing wanderer")?;
        let distance = |p: Vec3| (p.x - home.x).hypot(p.z - home.z);
        assert!(
            distance(actor.position) <= radius,
            "accepted feet left the radius"
        );
        moved |= distance(actor.position) > 0.15;
        if let AiState::Wander { destination } = actor.state {
            assert!(
                distance(destination) <= radius,
                "projected goal left the radius"
            );
            if !goals.contains(&destination) {
                goals.push(destination);
            }
        }
    }
    assert!(
        moved && goals.len() > 2,
        "the wanderer must choose and walk to distinct goals"
    );
    Ok(())
}

// A dynamic near-cell obstacle permits fallback while the sparse grid cannot
// plan at all. The physical body still makes a real, bounded approach.
#[test]
fn wander_empty_route_fallback_accepts_only_bounded_motion() -> Result<(), String> {
    let mut fixture = Fixture::new(grid(5, 3, &[0]))?;
    fixture.floor = door_retreat_fixture()?.floor;
    fixture
        .obstacles
        .push(WallAabb::with_y(3.24, 0.0, 1.82, 0.1, 2.1, 0.2));
    let home = Vec3::new(2.5, 0.0, 1.5);
    let start = Vec3::new(3.08, 0.0, 1.5);
    let mut world = AiWorld::new();
    let actor = register(
        &mut world,
        0,
        AiDef {
            behavior: AiBehavior::Wanderer,
            wander_radius: 0.65,
            idle_seconds: 10.0,
            ..AiDef::default()
        },
        home,
    );
    assert!(world.apply_sequence_transform(actor, start, 0.0, None));
    assert!(world.force_state(
        "agent_0",
        AiState::Wander {
            destination: Vec3::new(3.05, 0.0, 1.8),
        }
    ));
    let mut travelled = false;
    for _ in 0_u8..16 {
        let out = door_tick(&mut world, &mut fixture)?;
        let npc = world.agent("agent_0").ok_or("missing actor")?;
        assert!(
            npc.path.waypoints.is_empty(),
            "the fixture must exercise the empty-route fallback"
        );
        assert!((npc.position.x - home.x).hypot(npc.position.z - home.z) <= 0.65);
        travelled |= !out.moved.is_empty() && npc.position.distance(start) > 0.08;
    }
    assert!(
        travelled,
        "a clear bounded direction must make physical progress"
    );
    Ok(())
}

// The actor starts in the swing portal, with a real leaf blocker and retreat
// walls that leave a route only by stepping toward the divider, then turning
// away from the blocked opening. The original goal stays in effect.
#[test]
fn obstructed_one_way_door_replans_to_same_goal_via_passage() -> Result<(), String> {
    let mut fixture = door_retreat_fixture_with_detour(true)?;
    let start = Vec3::new(2.7, 0.0, 1.1);
    let goal = Vec3::new(2.7, 0.0, 2.9);
    assert!(
        in_baked_portal(&fixture.nav, start),
        "actor starts in the baked swing"
    );
    let mut world = AiWorld::new();
    let _actor = register(
        &mut world,
        0,
        AiDef {
            behavior: AiBehavior::Wanderer,
            idle_seconds: 0.25,
            walk_speed: 1.5,
            ..AiDef::default()
        },
        start,
    );
    assert!(world.force_state("agent_0", AiState::Wander { destination: goal }));
    fixture
        .obstacles
        .push(WallAabb::with_y(0.3, 0.0, 1.9, 1.2, 2.1, 0.3));
    let _initial = door_tick(&mut world, &mut fixture)?;
    let planned = world.agent("agent_0").ok_or("missing actor")?;
    assert_eq!(
        planned.path.door_requests,
        ["swing"],
        "initial route uses the swing door"
    );
    fixture.obstacles.extend([
        WallAabb::with_y(1.90, 0.0, 0.0, 0.10, 2.1, 1.00),
        WallAabb::with_y(3.35, 0.0, 0.0, 0.10, 2.1, 1.00),
        WallAabb::with_y(2.00, 0.0, 0.40, 1.35, 2.1, 0.10),
    ]);
    fixture.targets.push(AiTarget {
        handle: EntityHandle::from_parts(9, 0),
        instance_id: "blocker".into(),
        role: None,
        behavior: AiBehavior::Idler,
        position: Vec3::new(3.25, 0.0, 1.76),
        radius: 0.14,
        height: 1.8,
        caught: false,
    });
    let mut opened = false;
    let mut blocked_in_portal = false;
    let mut timed_out = false;
    let mut used_passage = false;
    for tick in 0_u16..140 {
        if tick == 14 {
            // Keep the passage blocked through the first opening-version
            // replan. Clearing this box does not change the door version.
            assert!(
                blocked_in_portal,
                "the actor must wait inside the obstructed swing first"
            );
            let _cleared_passage = fixture.obstacles.remove(0);
        }
        let before = world.agent("agent_0").ok_or("missing actor")?.position;
        let _out = door_tick(&mut world, &mut fixture)?;
        let actor = world.agent("agent_0").ok_or("missing actor")?;
        opened |= fixture.doors.door_open("swing");
        blocked_in_portal |= fixture.doors.door_obstructed("swing")
            && in_baked_portal(&fixture.nav, actor.position)
            && actor.position.distance(start) < 0.06;
        timed_out |= actor.path.waypoints.is_empty()
            && actor.path_age >= actor.def.idle_seconds
            && actor
                .path_failed_at
                .is_some_and(|failed| failed <= actor.clock - crate::engine::ai::PATH_RETRY_S);
        assert!(actor.navigation_goal.is_none());
        assert!(
            matches!(actor.state, AiState::Wander { destination } if destination == goal),
            "the ordinary wander goal must survive the door timeout"
        );
        if before.z < 2.05 && actor.position.z >= 2.05 {
            assert!(
                actor.position.x <= 1.5,
                "only the alternative passage may cross the divider"
            );
            used_passage = true;
        }
        if actor.position.distance(goal) < 0.45 {
            break;
        }
    }
    let actor = world.agent("agent_0").ok_or("missing actor")?;
    assert!(timed_out, "exercise the obstructed door's timeout");
    assert!(
        blocked_in_portal && !opened && fixture.doors.door_obstructed("swing"),
        "solid must keep the leaf blocked"
    );
    assert!(
        used_passage && actor.position.distance(goal) < 0.45,
        "the wanderer must approach the same goal by the passage: {:?}, {:?}",
        actor.position,
        actor.path
    );
    Ok(())
}

// A blocked goal cell can produce a complete route to a reachable projection.
#[test]
fn post_return_retries_after_reaching_a_projection_of_blocked_home() -> Result<(), String> {
    use crate::engine::entities::sequences::AfterMove;

    let mut fixture = Fixture::new(grid(5, 3, &(0..15).collect::<Vec<_>>()))?;
    (fixture.floor, fixture.ceiling) = room_floor(r#"[{"width":5,"depth":3}]"#)?;
    let home = Vec3::new(0.5, 0.0, 1.5);
    let displaced = Vec3::new(3.5, 0.0, 1.5);
    let blocker = WallAabb::with_y(0.35, 0.0, 1.35, 0.3, 2.0, 0.3);
    fixture.obstacles.push(blocker);
    let door_version = fixture.doors.version();
    let mut world = AiWorld::new();
    let handle = register(&mut world, 0, AiDef::default(), home);
    assert!(world.apply_sequence_transform(handle, displaced, 0.0, None));
    world.complete_script_move(handle, AfterMove::ReturnHome);

    let mut projected = false;
    let mut exhausted = false;
    for _ in 0_u8..80 {
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
        let actor = world.agent("agent_0").ok_or("missing blocked returner")?;
        projected |= actor.path.complete
            && actor
                .path
                .reached()
                .is_some_and(|point| point.distance(home) > 0.06);
        exhausted |= projected && actor.path.waypoints.is_empty();
        assert!(
            matches!(actor.state, AiState::Return { destination } if destination == home),
            "the live blocker must leave the authored return pending"
        );
        assert!(
            !blocker.overlaps_disc(actor.position.x, actor.position.z, actor.profile.radius),
            "the return must respect the dynamic blocker"
        );
    }
    let short_of_home = world.agent("agent_0").ok_or("missing blocked returner")?;
    assert!(
        exhausted && short_of_home.position.distance(displaced) > 1.0,
        "the actor must walk to the end of the projected route"
    );
    assert!(
        short_of_home.path_queries <= 7,
        "home retries must stay bounded"
    );

    fixture.obstacles.clear();
    for _ in 0_u8..60 {
        world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
    }
    assert_eq!(fixture.doors.version(), door_version);
    let actor = world.agent("agent_0").ok_or("missing returner")?;
    assert!(matches!(actor.state, AiState::Idle));
    assert!(
        actor.position.distance(home) < 0.06,
        "actor must walk to the authored home"
    );
    Ok(())
}

// Use live observation to interrupt an already moving short return, then
// withdraw the stimulus. The actual chase, escape and follow each must hand
// motion back to the original post instead of dropping the outstanding intent.
#[test]
fn post_return_resumes_after_reactive_motion() -> Result<(), String> {
    use crate::engine::entities::sequences::AfterMove;
    let mut fixture = Fixture::new(grid(9, 9, &(0..81).collect::<Vec<_>>()))?;
    let level = LevelDef::from_json(r#"{"schema":"places-level","format_version":1,"id":"post_reaction","name":"Post reaction","spawn":{"x":1,"z":1},"rooms":[{"width":9,"depth":9}]}"#)
        .map_err(|error| error.to_string())?;
    fixture.floor = WalkableFloor::from_level(&level);
    fixture.ceiling = WalkableCeiling::from_level(&level);
    let home = Vec3::new(3.5, 0.0, 4.5);
    let displaced = Vec3::new(4.5, 0.0, 4.5);
    for behavior in [AiBehavior::Predator, AiBehavior::Prey, AiBehavior::Follower] {
        let mut world = AiWorld::new();
        let actor = register(
            &mut world,
            0,
            AiDef {
                behavior,
                reacts_to: vec!["guide".into()],
                sight_fov_degrees: 360.0,
                search_after_seconds: 0.5,
                flee_distance: 4.0,
                ..AiDef::default()
            },
            home,
        );
        assert!(world.apply_sequence_transform(actor, displaced, 0.0, None));
        world.complete_script_move(actor, AfterMove::ReturnHome);
        for _ in 0_u8..4 {
            world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
        }
        let returning = world.agent("agent_0").ok_or("missing returner")?;
        assert!(matches!(returning.state, AiState::Return { destination } if destination == home));
        assert!(
            returning.position.x < displaced.x,
            "return must already be walking"
        );
        fixture.targets.push(AiTarget {
            handle: EntityHandle::from_parts(9, 0),
            instance_id: "guide".into(),
            role: Some("guide".into()),
            behavior: AiBehavior::Idler,
            position: Vec3::new(7.5, 0.0, 4.5),
            radius: 0.3,
            height: 1.8,
            caught: false,
        });
        let mut preempted = false;
        let reaction_ticks = if behavior == AiBehavior::Prey { 28 } else { 12 };
        for _ in 0_u8..reaction_ticks {
            world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
            let npc = world.agent("agent_0").ok_or("missing reacting actor")?;
            preempted |= npc.speed_mps > 0.01
                && match behavior {
                    AiBehavior::Predator => matches!(npc.state, AiState::Pursue { target: _ }),
                    AiBehavior::Prey => matches!(
                        npc.state,
                        AiState::Flee {
                            threat: _,
                            destination: _
                        }
                    ),
                    AiBehavior::Follower => matches!(npc.state, AiState::Follow { target: _ }),
                    AiBehavior::Idler | AiBehavior::Wanderer | AiBehavior::Skittish => false,
                };
        }
        assert!(preempted, "{behavior:?} must take priority");
        fixture.targets.clear();
        let mut resumed = false;
        for _ in 0_u16..160 {
            world.tick(&fixture.context(0.05, &[]), &mut AiOutcome::default());
            let npc = world.agent("agent_0").ok_or("missing returning actor")?;
            resumed |= matches!(npc.state, AiState::Return { destination } if destination == home)
                && npc.speed_mps > 0.01;
            if resumed && npc.position.distance(home) < 0.06 {
                break;
            }
        }
        let npc = world.agent("agent_0").ok_or("missing actor")?;
        assert!(
            resumed && npc.position.distance(home) < 0.06,
            "{behavior:?} must resume to the authored post: {:?}",
            npc.position
        );
    }
    Ok(())
}
