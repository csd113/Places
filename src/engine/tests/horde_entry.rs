//! Two converging routes exercise the live reservation and clearance recheck.
//! Navigation is baked only for a single small in-memory test room.
use super::*;
use crate::engine::{
    collision::{WallAabb, index::CollisionIndex},
    health::{DamageTiming, HealthAction},
    nav::{NavMesh, reference_class},
    package::{collision::CompiledCollision, navigation::read_navigation},
};

#[derive(Default)]
struct Boards {
    slot: Option<usize>,
    releases: Vec<usize>,
}

impl EntryBoards for Boards {
    fn clearance(&self, _entry: &str, _passage: Passage) -> Clearance {
        self.slot
            .map_or(Clearance::Clear, |slot| Clearance::Blocked { slot })
    }

    fn release(&mut self, _entry: &str, slot: usize) -> Option<u64> {
        if self.slot == Some(slot) {
            self.slot = None;
            self.releases.push(slot);
            u64::try_from(slot).ok()
        } else {
            None
        }
    }
}

fn fixture_level() -> Result<LevelDef, String> {
    LevelDef::from_json(
        r#"{
        "schema":"places-level","format_version":1,"id":"horde","name":"Horde",
        "spawn":{"x":0,"z":6},"health":{"enabled":true},
        "rooms":[{"x":-2,"z":-3,"width":4,"depth":10,"height":3}],
        "props":[{"model":"mannequin","id":"horde:zombie:0","x":-1,"z":-2}],
        "game_mode":{"zombie_horde":{
            "zombies_per_round":2,"initial_health_hp":7,"initial_speed_mps":2,
            "health_increase_per_round_hp":5,"health_cap_hp":10,
            "speed_increase_per_round_mps":2,"speed_cap_mps":3
        }},
        "zombie_horde_spawns":[
            {"id":"front","entry":"entry","position":[0,0,-1.5]},
            {"id":"rear","entry":"entry","position":[0,0,-2.5]}
        ]
    }"#,
    )
    .map_err(|error| error.to_string())
}

fn fixture() -> Result<(EntityWorld, Passage, NavMesh), String> {
    let level = fixture_level()?;
    let passage = Passage {
        approach: Vec3::new(0.0, 0.0, -0.5),
        crossing_y: 1.0,
        landing: Vec3::new(0.0, 0.0, 0.75),
    };
    let approved = level
        .zombie_horde_spawns
        .iter()
        .map(|spawn| {
            let feet = Vec3::from_array(spawn.position);
            (
                spawn.id.as_str(),
                SpawnRoute {
                    required_door: None,
                    passage,
                    exterior: vec![feet, passage.approach],
                    interior_anchor: Vec3::new(0.0, 0.0, 1.1),
                },
            )
        })
        .collect();
    let mut world = EntityWorld::from_level(&level);
    world.configure_horde(&level, approved)?;
    let collision = CompiledCollision::from_level(&level);
    let (bytes, _) = crate::map_compiler::bake_navigation_with_collision(
        &level,
        &collision,
        1,
        &mut Vec::new(),
    )?;
    Ok((
        world,
        passage,
        NavMesh::from_record(read_navigation(&bytes)?)?,
    ))
}

#[derive(Default)]
struct Witness {
    attacked_repair: bool,
    saw_queue: bool,
    landed: Vec<EntityHandle>,
    paused: bool,
    block_until_tick: Option<u16>,
}

impl Witness {
    fn inspect(
        &mut self,
        world: &EntityWorld,
        boards: &mut Boards,
        passage: Passage,
        tick: u16,
    ) -> Result<(), String> {
        let mount = Aabb {
            min: [-0.7, 1.15, 0.23],
            max: [0.7, 1.33, 0.28],
        };
        let horde = world.horde.as_ref().ok_or("missing Horde")?;
        let pose = |zombie: &Zombie| {
            world
                .components
                .transforms
                .get(zombie.handle)
                .ok_or("missing live pose")
        };
        if let (Some(lead), Some(rear)) = (horde.zombies.first(), horde.zombies.get(1))
            && matches!(
                lead.phase,
                Phase::Swing {
                    elapsed: _,
                    pending: _
                }
            )
        {
            assert!(
                pose(lead)?.position.distance(pose(rear)?.position)
                    >= reference_class().radius * 2.0
            );
            self.saw_queue = true;
        }
        for zombie in &horde.zombies {
            match zombie.phase {
                Phase::Windup { elapsed: _ } if boards.releases == [0] => {
                    assert!(!world.committed_horde_clamber_conflicts(mount));
                    assert_eq!(
                        boards.releases,
                        [0],
                        "one board must release on the first swing"
                    );
                    boards.slot = Some(1);
                }
                Phase::Swing {
                    elapsed: _,
                    pending: Some(1),
                } if boards.slot == Some(1) => {
                    assert_eq!(
                        pose(zombie)?.position,
                        passage.approach,
                        "a repaired gap interrupts commitment outside"
                    );
                    self.attacked_repair = true;
                }
                Phase::Clamber { elapsed: _ } => {
                    assert!(world.committed_horde_clamber_conflicts(mount));
                    if self.block_until_tick.is_none() {
                        self.block_until_tick = Some(tick.saturating_add(300));
                    }
                    self.paused |= zombie.stalled > 0.0;
                    assert_eq!(
                        horde.windows.first().and_then(|window| window.occupant),
                        Some(zombie.handle)
                    );
                }
                Phase::InsideConnector if !self.landed.contains(&zombie.handle) => {
                    assert!(
                        self.block_until_tick.is_some_and(|until| tick >= until),
                        "a newly occupied landing must pause the committed clamber"
                    );
                    assert_eq!(
                        pose(zombie)?.position,
                        passage.landing,
                        "exact inside feet before pursuit"
                    );
                    self.landed.push(zombie.handle);
                }
                Phase::AtWindow
                | Phase::Approach { next: _ }
                | Phase::Windup { elapsed: _ }
                | Phase::Swing {
                    elapsed: _,
                    pending: _,
                }
                | Phase::InsideConnector
                | Phase::Pursuit => {}
            }
        }
        Ok(())
    }
}

#[test]
fn linked_zombies_queue_recheck_the_board_and_land_once_per_window() -> Result<(), String> {
    let (mut world, passage, navigation) = fixture()?;
    let mut boards = Boards {
        slot: Some(0),
        releases: Vec::new(),
    };
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let feet = Vec3::new(0.0, 0.0, 6.0);
    let mut ctx = WorldContext {
        delta_seconds: 0.05,
        player_walk_speed: 3.75,
        feet_from: feet,
        feet,
        eye: feet.with_y(1.6),
        body_height: 1.8,
        body_half: 0.3,
        form_model: None,
        walls: &[],
        index: &index,
        floor: &floor,
        nav: Some(&navigation),
    };
    let mut witness = Witness::default();
    for step in 0_u16..520 {
        ctx.feet = blocker_at_landing(&mut world, &witness, step, passage.landing, feet);
        ctx.feet_from = ctx.feet;
        ctx.eye = ctx.feet.with_y(1.6);
        let tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
        assert!(!tick.player_reset);
        witness.inspect(&world, &mut boards, passage, step)?;
        if witness.landed.len() == 1
            && let Some(&lead) = witness.landed.first()
            && world
                .components
                .transforms
                .get(lead)
                .is_some_and(|pose| pose.position.z > 1.65)
        {
            assert_eq!(
                world
                    .health_for_handle(lead)
                    .map(crate::engine::health::HealthState::max_hp),
                Some(7)
            );
            let _change = world
                .apply_entity_health(lead, HealthAction::Damage { hp: 7 })
                .map_err(|error| error.to_string())?;
        }
    }
    let horde = world.horde.as_ref().ok_or("missing Horde after ticks")?;
    assert_eq!(
        horde.spawned, 2,
        "the authored cap is a total, independent of deaths"
    );
    assert_eq!(horde.killed, 1, "{}", world.horde_snapshot());
    assert_eq!(horde.blocked, 0);
    assert_eq!(
        boards.releases,
        [0, 1],
        "every contact releases only one board"
    );
    assert!(
        witness.saw_queue && witness.attacked_repair,
        "both bodies converge and resume attacking after repair"
    );
    assert_eq!(witness.landed.len(), 2, "each zombie enters in turn");
    assert!(
        witness.paused,
        "committed clamber waits for a late landing occupant"
    );
    assert!(
        world.handle_of("horde:zombie:0").is_some(),
        "an authored ID survives a colliding runtime name"
    );

    world.reset_runtime();
    assert!(world.ai.is_empty());
    let reset = world.horde.as_ref().ok_or("missing Horde after reset")?;
    assert_eq!(reset.spawned, 0);
    assert!(reset.windows.iter().all(|window| window.occupant.is_none()));
    Ok(())
}

fn blocker_at_landing(
    world: &mut EntityWorld,
    witness: &Witness,
    step: u16,
    landing: Vec3,
    player_feet: Vec3,
) -> Vec3 {
    let Some(until) = witness.block_until_tick else {
        return player_feet;
    };
    let handoff = until.saturating_sub(25);
    if step < handoff {
        // A player may stay at the landing longer than the structural timeout.
        return landing;
    }
    if step == handoff {
        // Replace the player with the navigation bounds of a held crate.
        world.set_navigation_obstacles(std::iter::once(WallAabb::with_y(
            landing.x - 0.25,
            landing.y + 0.4,
            landing.z - 0.1,
            0.5,
            1.2,
            0.5,
        )));
    } else if step == until {
        world.set_navigation_obstacles(std::iter::empty());
    }
    player_feet
}

fn round_context<'a>(
    floor: &'a crate::engine::level::WalkableFloor,
    index: &'a CollisionIndex,
    navigation: &'a NavMesh,
) -> WorldContext<'a> {
    let feet = Vec3::new(0.0, 0.0, 6.0);
    WorldContext {
        delta_seconds: 0.05,
        player_walk_speed: 3.75,
        feet_from: feet,
        feet,
        eye: feet.with_y(1.6),
        body_height: 1.8,
        body_half: 0.3,
        form_model: None,
        walls: &[],
        index,
        floor,
        nav: Some(navigation),
    }
}

fn wait_for_spawn(
    world: &mut EntityWorld,
    ctx: &WorldContext<'_>,
    boards: &mut Boards,
) -> Result<(EntityHandle, String), String> {
    for _ in 0_u8..40 {
        let _tick = world.tick_simulation(ctx, true, None, Some(boards));
        if let Some(zombie) = world.horde.as_ref().and_then(|horde| horde.zombies.first()) {
            return Ok((zombie.handle, zombie.actor.id.clone()));
        }
    }
    Err("Zombie did not spawn within the test window".into())
}

// Use the existing tiny room to distinguish the killer from the player who
// landed an earlier hit, and to exercise repeated contact before reaping.
#[test]
fn only_direct_lethal_hits_pay_once_and_a_retry_resets_points() -> Result<(), String> {
    let (mut world, _, navigation) = fixture()?;
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let ctx = round_context(&floor, &index, &navigation);
    let mut boards = Boards::default();
    let (first, _) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    let player_hit = |entities: &mut EntityWorld, handle, hp| {
        entities
            .apply_player_hit(handle, hp, DamageTiming::Immediate)
            .map_err(|error| error.to_string())
    };
    let _nonlethal = player_hit(&mut world, first, 5)?;
    assert_eq!(world.horde_player_points(), Some(0));
    let _companion_kill = world
        .apply_pistol_hit(first)
        .map_err(|error| error.to_string())?;
    assert_eq!(world.horde_player_points(), Some(0));
    let _reaped = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    let (second, _) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    let _lethal = player_hit(&mut world, second, 7)?;
    assert_eq!(world.horde_player_points(), Some(100));
    assert!(player_hit(&mut world, second, 7)?.is_none());
    let _next_round = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    assert_eq!(world.horde_round().map(|round| round.number), Some(2));
    assert_eq!(world.horde_player_points(), Some(100));
    world.reset_runtime();
    assert_eq!(world.horde_player_points(), Some(0));
    Ok(())
}

// Solo coverage cannot distinguish two accounts or exercise a guest's finite
// weapon state. Reuse one small navigation fixture and no network or renderer.
#[test]
fn horde_peer_kill_credit_and_robot_debit_stay_with_the_peer() -> Result<(), String> {
    let (mut world, _, navigation) = fixture()?;
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let ctx = round_context(&floor, &index, &navigation);
    let mut boards = Boards::default();
    world.set_horde_peer(true, Some(ctx.feet), true);
    world.tool_settings.pistol = true;
    assert!(world.acknowledge_horde_request(1));
    assert!(!world.acknowledge_horde_request(1));
    let magazine = crate::engine::rules::pistol::MAGAZINE;
    assert!(world.horde_peer_shoot());
    assert!(
        !world.horde_peer_shoot(),
        "a second shot in the same host frame must wait for cycling"
    );
    let cycle = |entities: &mut EntityWorld| -> Result<(), String> {
        let peer = entities.horde_peer.as_mut().ok_or("Missing peer")?;
        let _cues = peer.pistol.advance(0.11);
        Ok(())
    };
    for _ in 1..magazine {
        cycle(&mut world)?;
        assert!(world.horde_peer_shoot());
    }
    cycle(&mut world)?;
    assert!(!world.horde_peer_shoot());
    world.horde_peer_reload();
    assert!(!world.horde_peer_shoot());

    let (zombie, _) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    let ammo = world.horde_peer_status().ok_or("Missing peer state")?.ammo;
    assert_eq!(ammo.loaded, magazine);
    assert_eq!(ammo.reserve, 0);
    world
        .buy_horde_peer_ammo()
        .map_err(PurchaseNotice::message)?;
    assert_eq!(world.buy_horde_peer_ammo(), Err(PurchaseNotice::AmmoFull));
    let _host_hit = world
        .apply_player_hit(zombie, 5, DamageTiming::Immediate)
        .map_err(|error| error.to_string())?;
    let peer_hit = |entities: &mut EntityWorld| {
        entities
            .apply_horde_peer_hit(zombie, 2, DamageTiming::Immediate)
            .map_err(|error| error.to_string())
    };
    assert!(peer_hit(&mut world)?.is_some_and(crate::engine::health::HealthChange::became_dead));
    assert!(peer_hit(&mut world)?.is_none());
    assert_eq!(world.horde_peer_status().map(|peer| peer.points), Some(100));
    assert_eq!(world.horde_player_points(), Some(0));

    let buy = |entities: &mut EntityWorld| {
        entities
            .stage_horde_robot_for(Buyer::Peer, Vec3::new(0.0, 0.0, 5.0), 0.0, 25)
            .map_err(PurchaseNotice::message)?;
        entities
            .commands
            .iter()
            .find_map(|command| {
                if let WorldCommand::SpawnDynamic {
                    entity,
                    model: _,
                    character_texture: _,
                    position: _,
                    yaw_degrees: _,
                    scale: _,
                } = command
                {
                    entities.is_horde_reward_robot(*entity).then_some(*entity)
                } else {
                    None
                }
            })
            .ok_or("Missing peer robot render key")
    };
    let refused = buy(&mut world)?;
    assert!(world.finish_horde_robot_spawn(refused, false));
    assert_eq!(world.horde_peer_status().map(|peer| peer.points), Some(100));
    let admitted = buy(&mut world)?;
    assert!(world.finish_horde_robot_spawn(admitted, true));
    assert!(!world.finish_horde_robot_spawn(admitted, true));
    assert_eq!(
        buy(&mut world),
        Err(PurchaseNotice::RobotAlreadyActive.message())
    );
    assert_eq!(world.horde_peer_status().map(|peer| peer.points), Some(75));
    assert_eq!(world.horde_player_points(), Some(0));
    world.reset_runtime();
    assert_eq!(world.horde_peer_status().map(|peer| peer.points), Some(0));
    Ok(())
}

// Failure and repeated GPU replies must never charge the player twice or
// leave an unusable actor behind. Reuse the tiny Horde fixture.
#[test]
fn robot_purchase_charges_only_after_render_admission() -> Result<(), String> {
    let (mut world, _, navigation) = fixture()?;
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let ctx = round_context(&floor, &index, &navigation);
    let mut boards = Boards::default();
    let (zombie, _) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    let _kill = world
        .apply_player_hit(zombie, 7, DamageTiming::Immediate)
        .map_err(|error| error.to_string())?;
    let start_purchase = |entities: &mut EntityWorld| {
        entities
            .stage_horde_robot_for(Buyer::Player, Vec3::new(0.0, 0.0, 5.0), 0.0, 25)
            .map_err(PurchaseNotice::message)?;
        entities
            .commands
            .iter()
            .rev()
            .find_map(|command| {
                let WorldCommand::SpawnDynamic {
                    entity,
                    model: _,
                    character_texture: _,
                    position: _,
                    yaw_degrees: _,
                    scale: _,
                } = command
                else {
                    return None;
                };
                entities.is_horde_reward_robot(*entity).then_some(*entity)
            })
            .ok_or("Missing robot render key")
    };
    let first = start_purchase(&mut world)?;
    assert_eq!(world.horde_player_points(), Some(100));
    assert!(world.finish_horde_robot_spawn(first, false));
    assert!(world.handle_for_dynamic_key(first).is_none());
    assert_eq!(world.horde_player_points(), Some(100));
    let interrupted = start_purchase(&mut world)?;
    // A same-frame transition can discard the renderer's spawn command.
    let _discarded_commands = world.take_commands();
    let _tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    assert!(world.handle_for_dynamic_key(interrupted).is_none());
    assert_eq!(world.horde_player_points(), Some(100));
    let second = start_purchase(&mut world)?;
    assert!(world.finish_horde_robot_spawn(second, true));
    assert!(!world.finish_horde_robot_spawn(second, true));
    assert_eq!(world.horde_player_points(), Some(75));
    let robot = world
        .horde_robot_id()
        .ok_or("Missing admitted robot")?
        .to_owned();
    assert_eq!(
        start_purchase(&mut world),
        Err(PurchaseNotice::RobotAlreadyActive.message())
    );
    assert_eq!(world.horde_robot_id(), Some(robot.as_str()));
    assert_eq!(world.horde_player_points(), Some(75));
    let deceased = world
        .handle_for_dynamic_key(second)
        .ok_or("Missing current robot")?;
    let _damage = world
        .apply_entity_health(deceased, HealthAction::Damage { hp: 12 })
        .map_err(|error| error.to_string())?;
    let replacement = start_purchase(&mut world)?;
    let _discarded_replacement = world.take_commands();
    let _replacement_tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    assert!(world.handle_for_dynamic_key(replacement).is_none());
    assert_eq!(world.handle_for_dynamic_key(second), Some(deceased));
    assert_eq!(world.horde_player_points(), Some(75));
    let admitted_replacement = start_purchase(&mut world)?;
    assert_eq!(
        world.retire_horde_robot_for_replacement(),
        Some((second, robot))
    );
    assert!(world.finish_horde_robot_spawn(admitted_replacement, true));
    assert_eq!(world.horde_player_points(), Some(50));
    world.reset_runtime();
    assert_eq!(world.horde_player_points(), Some(0));
    assert!(world.horde_robot_id().is_none());
    assert!(world.handle_for_dynamic_key(second).is_none());
    assert!(world.handle_for_dynamic_key(admitted_replacement).is_none());
    Ok(())
}

#[test]
fn paid_doors_charge_one_buyer_and_keep_the_round_quota() -> Result<(), String> {
    use crate::engine::{door::Doors, level::DoorDef};
    let (mut world, _, navigation) = fixture()?;
    let mut level = fixture_level()?;
    for (id, price) in [("storage", 200_u16), ("shortcut", 400)] {
        level.doors.push(DoorDef {
            id: id.into(),
            x: 1.0,
            z: 3.0,
            horde_price: std::num::NonZeroU16::new(price),
            ..DoorDef::default()
        });
    }
    world.doors = Doors::from_level(&level);
    let feet = Vec3::new(0.0, 0.0, 4.0);
    world.set_horde_peer(true, Some(feet), true);
    world.horde_peer.as_mut().ok_or("Missing peer")?.points = 500;
    let horde = world.horde.as_mut().ok_or("Missing Horde")?;
    horde
        .routes
        .first_mut()
        .ok_or("Missing route")?
        .required_door = Some(0);
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let ctx = round_context(&floor, &index, &navigation);
    let mut boards = Boards::default();
    let (first, _) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    let lead = world
        .horde
        .as_ref()
        .and_then(|run| run.zombies.first())
        .ok_or("Missing first zombie")?;
    assert_eq!(lead.route, 1);
    world.buy_horde_door(Buyer::Player, 0, feet);
    assert_eq!(
        world.horde_purchase_notice(),
        Some(PurchaseNotice::InsufficientPoints)
    );
    world.buy_horde_door(Buyer::Peer, 1, feet);
    assert_eq!(world.doors.is_locked("shortcut"), Some(true));
    assert_eq!(world.doors.is_locked("storage"), Some(true));
    assert!(!world.doors.set_locked("storage", false));
    world.horde.as_mut().ok_or("Missing Horde")?.player_points = 300;
    world.buy_horde_door(Buyer::Peer, 0, feet);
    world.buy_horde_door(Buyer::Player, 0, feet);
    assert_eq!(world.horde_player_points(), Some(300));
    assert_eq!(world.horde_peer_status().map(|peer| peer.points), Some(300));
    let _moved = world.doors.advance(2.0, |_, _| false);
    assert!(!world.doors.toggle("storage"));
    assert!(!world.doors.request_close("storage"));
    let mut replica = EntityWorld::from_level(&level);
    replica.restore_horde_doors(&world.doors.checkpoint())?;
    assert_eq!(replica.doors.is_locked("storage"), Some(false));
    assert!(!replica.doors.request_close("storage"));
    let _kill = world
        .apply_entity_health(first, HealthAction::Damage { hp: 7 })
        .map_err(|error| error.to_string())?;
    let _tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    let _second = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    let run = world.horde.as_ref().ok_or("Missing Horde")?;
    assert_eq!(run.zombies.first().map(|zombie| zombie.route), Some(0));
    assert_eq!(
        world
            .horde_round()
            .map(|round| (round.total, round.defeated)),
        Some((2, 1))
    );
    world.reset_runtime();
    assert_eq!(world.doors.is_locked("storage"), Some(true));
    Ok(())
}

#[test]
fn alternating_waves_keep_quarters_and_only_players_recover() -> Result<(), String> {
    let (mut world, _, navigation) = fixture()?;
    let horde = world.horde.as_mut().ok_or("Missing Horde")?;
    horde.rules.alternating_waves = true;
    let rules = horde.rules;
    for (round, count, quarters, speed) in [
        (1, 2, 14, 2.0_f32),
        (2, 2, 15, 2.08),
        (3, 3, 15, 2.08),
        (4, 3, 16, 2.16),
        (49, 26, 38, 3.92),
        (50, 26, 39, 4.0),
        (51, 27, 39, 4.0),
        (510, 256, 269, 4.0),
        (511, 256, 270, 4.0),
    ] {
        assert_eq!(rules.wave_count(round), count);
        assert_eq!(rules.wave_quarter_hearts(round), quarters);
        assert!((rules.wave_speed(round) - speed).abs() < 0.0001);
    }
    horde.round = 2;
    world.health_settings.regeneration = true;
    world.health_settings.regeneration_delay_seconds = 0.0;
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let ctx = round_context(&floor, &index, &navigation);
    let (handle, _) = wait_for_spawn(&mut world, &ctx, &mut Boards::default())?;
    let _hit = world
        .apply_player_hit(handle, 7, DamageTiming::Immediate)
        .map_err(|error| error.to_string())?;
    world.tick_health(10.0);
    assert_eq!(
        world
            .health_for_handle(handle)
            .map(HealthState::quarter_hearts),
        Some(1)
    );
    let _kill = world
        .apply_player_hit(handle, 1, DamageTiming::Immediate)
        .map_err(|error| error.to_string())?;
    assert_eq!(world.horde_player_points(), Some(100));
    Ok(())
}

// The route tests do not clear a quota or measure later-wave locomotion.
// Reuses one small in-memory navigation room and ordinary health actions.
#[test]
fn full_quota_advances_round_and_capped_stats_drive_living_zombies() -> Result<(), String> {
    let (mut world, _, navigation) = fixture()?;
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let ctx = round_context(&floor, &index, &navigation);
    let mut boards = Boards::default();
    let mut previous_ids = Vec::new();
    for spawn in 1_u8..=2 {
        let (handle, id) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
        previous_ids.push(id);
        let health = world
            .health_for_handle(handle)
            .ok_or("Missing live health")?;
        assert_eq!(health.current_hp(), 7);
        let _damage = world
            .apply_entity_health(handle, HealthAction::Damage { hp: 7 })
            .map_err(|problem| problem.to_string())?;
        let _tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
        let horde = world.horde.as_ref().ok_or("Missing Horde")?;
        if spawn == 1 {
            assert_eq!((horde.round, horde.spawned, horde.killed), (1, 1, 1));
        } else {
            assert_eq!((horde.round, horde.spawned, horde.killed), (2, 0, 0));
        }
    }
    let (handle, id) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    assert!(!previous_ids.contains(&id));
    assert_eq!(
        world
            .health_for_handle(handle)
            .map(crate::engine::health::HealthState::current_hp),
        Some(10)
    );
    let position = |entities: &EntityWorld| {
        entities
            .components
            .transforms
            .get(handle)
            .map(|pose| pose.position)
            .ok_or("Missing zombie transform")
    };
    let from = position(&world)?;
    let _first_move = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    let speed = position(&world)?.distance(from) / ctx.delta_seconds;
    assert!((speed - 3.0).abs() < 0.001, "outside speed {speed}");

    let mut reached_pursuit_speed = false;
    for _ in 0_u8..100 {
        let _tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
        let agent = world.ai.agent(&id).ok_or("Missing navigation agent")?;
        assert!(agent.speed_mps <= 3.001);
        reached_pursuit_speed |= agent.speed_mps > 2.9;
    }
    assert!(
        reached_pursuit_speed,
        "interior navigation uses the capped wave speed"
    );
    Ok(())
}

// A blocked spawn consumes no quota, while disappearance of an admitted actor
// must stall the round. The same fixture checks a fresh reset handle and that
// a renderer refusal rolls back admission without a defeat.
#[test]
fn obstruction_and_disappearance_cannot_clear_a_round() -> Result<(), String> {
    let (mut world, _, navigation) = fixture()?;
    let floor = world.floor.clone();
    let index = CollisionIndex::empty();
    let ctx = round_context(&floor, &index, &navigation);
    let mut boards = Boards::default();
    world.set_navigation_obstacles(std::iter::once(WallAabb::with_y(
        -0.4, 0.0, -2.8, 0.8, 2.0, 2.0,
    )));
    for _ in 0_u8..40 {
        let _tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    }
    let obstructed = world.horde.as_ref().ok_or("Missing Horde")?;
    assert_eq!(
        (obstructed.round, obstructed.spawned, obstructed.killed),
        (1, 0, 0)
    );
    assert!(obstructed.failure.is_none());
    world.set_navigation_obstacles(std::iter::empty());
    let (handle, id) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    assert!(world.despawn_handle(handle));
    for _ in 0_u8..40 {
        let _tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    }
    let stalled = world.horde.as_ref().ok_or("Missing Horde")?;
    assert_eq!((stalled.round, stalled.spawned, stalled.killed), (1, 1, 0));
    assert!(stalled.failure.is_some());
    world.reset_runtime();
    let (retry_handle, retry_id) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    assert_ne!(retry_handle, handle);
    assert_ne!(retry_id, id);
    let horde = world.horde.as_ref().ok_or("Missing Horde")?;
    assert_eq!((horde.round, horde.spawned, horde.killed), (1, 1, 0));
    assert!(horde.failure.is_none());

    let key = world
        .dynamic_key(retry_handle)
        .ok_or("Missing render key")?;
    assert!(world.reject_horde_spawn(key, SpawnRejection::CharacterBudget));
    let deferred = world.horde.as_ref().ok_or("Missing Horde")?;
    assert_eq!(
        (deferred.round, deferred.spawned, deferred.killed),
        (1, 0, 0)
    );
    assert!(deferred.failure.is_none());
    assert!(!world.reject_horde_spawn(key, SpawnRejection::RenderAdmission));
    assert!(world.handle_of(&retry_id).is_none());
    for _ in 0_u8..40 {
        let _tick = world.tick_simulation(&ctx, true, None, Some(&mut boards));
    }
    assert!(world.ai.is_empty());
    world.set_horde_character_slot(true);
    let (candidate, _) = wait_for_spawn(&mut world, &ctx, &mut boards)?;
    let candidate_key = world.dynamic_key(candidate).ok_or("Missing render key")?;
    assert!(world.reject_horde_spawn(candidate_key, SpawnRejection::RenderAdmission));
    let rejected = world.horde.as_ref().ok_or("Missing Horde")?;
    assert_eq!(
        (rejected.round, rejected.spawned, rejected.killed),
        (1, 0, 0)
    );
    assert!(rejected.failure.is_some());
    Ok(())
}
