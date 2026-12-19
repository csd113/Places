//! Exact exterior locomotion and single-owner window traversal for Zombie Horde.

mod rewards;
pub use rewards::Buyer;
pub use rewards::PurchaseNotice;

use std::collections::BTreeMap;

use glam::{Vec3, Vec3Swizzles};

use super::{
    EntityHandle, EntityWorld, WorldCommand, WorldContext, ai_player_target,
    encounter::{Actor, CombatTarget, SMACK_CONTACT, ZombieReaction},
    spawn::{SpawnPointDef, SpawnTemplateDef},
};
use crate::engine::{
    ai::{
        AiDef, AiTarget,
        movement::{AgentMove, MAX_MOVE_STEP_S, MoveStep},
    },
    collision::{
        CROUCH_HEIGHT, HorizontalWorld, STEP_EPS, WallAabb, door_segment_blocked,
        dynamic_disc_segment_blocked,
    },
    entity::PoseCue,
    game_mode::ZombieHordeSettings,
    health::{HealthAction, HealthState, HealthTarget},
    level::{
        ComponentDef, LevelDef,
        zombie_horde::{
            CLAMBER_CLIP, Passage, RewardSwitch, SpawnRoute, ZOMBIE_MODEL, ZOMBIE_TEXTURE,
        },
    },
    nav::NavAgentProfile,
    rules::pistol::{AmmoReadout, MagazineState, Trigger},
    spatial::Aabb,
};

const SPAWN_INTERVAL_S: f32 = 1.25;
const SPAWN_RETRY_S: f32 = 0.25;
const BLOCKED_TIMEOUT_S: f32 = 12.0;
const SMACK_SECONDS: f32 = 1.0;
const WINDUP_S: f32 = 0.28;
const RISE_S: f32 = 0.34;
const CROSS_S: f32 = 0.42;
const LAND_S: f32 = 0.32;
const CROSS_END_S: f32 = RISE_S + CROSS_S;
const CLAMBER_END_S: f32 = CROSS_END_S + LAND_S;
const WINDOW_MOTION_S: f32 = WINDUP_S + CLAMBER_END_S;
const MAX_ZOMBIE_BODIES: usize = 8;

struct DefeatedZombie {
    handle: EntityHandle,
    id: String,
    remaining: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clearance {
    UnknownEntry,
    Clear,
    Blocked { slot: usize },
}

/// The game adapter keeps mounted-board ownership in the physical item world.
pub trait EntryBoards {
    fn clearance(&self, entry: &str) -> Clearance;
    fn release(&mut self, entry: &str, slot: usize) -> Option<u64>;
}

#[derive(Clone, Copy)]
pub struct RoundStatus {
    pub number: u16,
    pub total: u16,
    pub defeated: u16,
    pub stalled: bool,
}

#[derive(Clone, Copy)]
pub enum SpawnRejection {
    CharacterBudget,
    RenderAdmission,
}

pub(super) struct Horde {
    routes: Vec<Route>,
    windows: Vec<Window>,
    player_barriers: Vec<WallAabb>,
    zombies: Vec<Zombie>,
    zombie_bodies: std::collections::VecDeque<DefeatedZombie>,
    native_ragdolls: bool,
    rules: ZombieHordeSettings,
    round: u16,
    character_slot: bool,
    spawn_clock: f32,
    round_break_remaining: Option<f64>,
    next_spawn: usize,
    next_entity: u64,
    spawned: u16,
    killed: u16,
    player_points: u32,
    reward_switches: BTreeMap<String, RewardSwitch>,
    robot: Option<rewards::Robot>,
    corpses: Vec<rewards::Corpse>,
    pending_robot: Option<rewards::PendingRobot>,
    purchase_notice: Option<(PurchaseNotice, f32)>,
    blocked: u16,
    boards_released: u16,
    last_board: Option<u64>,
    failure: Option<String>,
}

struct Route {
    required_door: Option<usize>,
    spawn: String,
    window: usize,
    passage: Passage,
    points: Vec<Vec3>,
    interior_anchor: Vec3,
}

struct Window {
    id: String,
    occupant: Option<EntityHandle>,
}

struct Zombie {
    actor: Actor,
    handle: EntityHandle,
    route: usize,
    phase: Phase,
    outside_speed: f32,
    stalled: f32,
    invalid_route_seconds: f32,
}

/// The host assigns the connection identity. Selection only scopes input
/// dispatch and private replies. Simulation always advances every participant.
#[derive(Default)]
pub(super) struct Peers {
    selected: u64,
    joined: BTreeMap<u64, Peer>,
}

impl Peers {
    fn as_ref(&self) -> Option<&Peer> {
        self.joined.get(&self.selected)
    }
    pub(super) fn as_mut(&mut self) -> Option<&mut Peer> {
        self.joined.get_mut(&self.selected)
    }
}

pub(super) struct Peer {
    feet: Option<Vec3>,
    host_alive: bool,
    health: HealthState,
    points: u32,
    pistol: MagazineState,
    last_strike: Option<f32>,
    notice: Option<(PurchaseNotice, f32)>,
    request: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PeerStatus {
    pub health: HealthState,
    pub points: u32,
    pub ammo: AmmoReadout,
    pub notice: Option<PurchaseNotice>,
    pub request: u64,
}

#[derive(Clone, Copy)]
enum Phase {
    Approach {
        next: usize,
    },
    AtWindow,
    Swing {
        elapsed: f32,
        pending: Option<usize>,
    },
    Windup {
        elapsed: f32,
    },
    Clamber {
        elapsed: f32,
    },
    InsideConnector,
    Pursuit,
}

impl Phase {
    const fn label(self) -> &'static str {
        match self {
            Self::Approach { next: _ } => "approach",
            Self::AtWindow => "at_window",
            Self::Swing {
                elapsed: _,
                pending: _,
            } => "board_attack",
            Self::Windup { elapsed: _ } => "clamber_windup",
            Self::Clamber { elapsed } if elapsed < RISE_S => "clamber_rise",
            Self::Clamber { elapsed } if elapsed < CROSS_END_S => "clamber_cross",
            Self::Clamber { elapsed: _ } => "clamber_land",
            Self::InsideConnector => "inside_connector",
            Self::Pursuit => "pursuit",
        }
    }
}

impl EntityWorld {
    pub(crate) fn configure_horde(
        &mut self,
        level: &LevelDef,
        mut approved: BTreeMap<&str, SpawnRoute>,
    ) -> Result<(), String> {
        let Some(rules) = level.game_mode.as_ref().and_then(|mode| mode.zombie_horde) else {
            return Ok(());
        };
        let mut windows: Vec<Window> = Vec::new();
        let mut routes = Vec::with_capacity(approved.len());
        for spawn in &level.zombie_horde_spawns {
            let entry = spawn
                .entry
                .as_deref()
                .ok_or("Zombie Horde spawn needs an entry")?;
            let approved_route = approved
                .remove(spawn.id.as_str())
                .ok_or("Zombie Horde spawn has no approved route")?;
            let window = windows
                .iter()
                .position(|window| window.id == entry)
                .unwrap_or_else(|| {
                    let index = windows.len();
                    windows.push(Window {
                        id: entry.into(),
                        occupant: None,
                    });
                    index
                });
            routes.push(Route {
                required_door: approved_route.required_door,
                spawn: spawn.id.clone(),
                window,
                passage: approved_route.passage,
                points: approved_route.exterior,
                interior_anchor: approved_route.interior_anchor,
            });
        }
        self.horde = Some(Horde {
            rules,
            routes,
            windows,
            player_barriers: crate::engine::level::zombie_horde::player_barriers(level)?,
            zombies: Vec::new(),
            zombie_bodies: std::collections::VecDeque::new(),
            native_ragdolls: false,
            round: 1,
            character_slot: true,
            spawn_clock: 0.0,
            round_break_remaining: None,
            next_spawn: 0,
            next_entity: 0,
            spawned: 0,
            killed: 0,
            player_points: 0,
            reward_switches: level
                .prop_instance_ids()
                .into_iter()
                .zip(&level.props)
                .filter_map(|(id, prop)| Some((id, prop.horde_reward?)))
                .collect(),
            robot: None,
            corpses: Vec::new(),
            pending_robot: None,
            purchase_notice: None,
            blocked: 0,
            boards_released: 0,
            last_board: None,
            failure: None,
        });
        Ok(())
    }

    pub(super) fn reset_horde(&mut self) {
        for peer in self.horde_peer.joined.values_mut() {
            let Ok(health) = self.health_settings.initial_player_health() else {
                continue;
            };
            peer.health = health;
            peer.feet = None;
            peer.points = 0;
            peer.pistol = MagazineState::default();
            peer.last_strike = None;
            peer.notice = None;
        }
        if let Some(mut horde) = self.horde.take() {
            for zombie in horde.zombies.drain(..) {
                let _removed = self.despawn_handle(zombie.handle);
            }
            for body in horde.zombie_bodies.drain(..) {
                let _removed = self.despawn_handle(body.handle);
            }
            for window in &mut horde.windows {
                window.occupant = None;
            }
            horde.round = 1;
            horde.spawn_clock = 0.0;
            horde.round_break_remaining = None;
            horde.next_spawn = 0;
            horde.spawned = 0;
            horde.killed = 0;
            horde.player_points = 0;
            if let Some(robot) = horde.robot.take() {
                let _removed = self.despawn_handle(robot.handle);
            }
            for corpse in horde.corpses.drain(..) {
                let _removed = self.despawn_handle(corpse.robot.handle);
            }
            horde.cancel_unconfirmed_robot(self);
            horde.purchase_notice = None;
            horde.blocked = 0;
            horde.boards_released = 0;
            horde.last_board = None;
            horde.failure = None;
            self.horde = Some(horde);
        }
    }

    pub(crate) const fn has_horde(&self) -> bool {
        self.horde.is_some()
    }

    pub(crate) fn player_barriers(&self) -> &[WallAabb] {
        self.horde
            .as_ref()
            .map_or(&[], |horde| &horde.player_barriers)
    }

    pub(crate) const fn select_horde_peer(&mut self, id: u64) {
        self.horde_peer.selected = id;
    }

    pub(crate) fn living_horde_guests(&self) -> bool {
        self.horde_peer
            .joined
            .values()
            .any(|peer| !peer.health.is_dead())
    }

    pub(crate) fn set_horde_peer(&mut self, joined: bool, feet: Option<Vec3>, host_alive: bool) {
        if !joined {
            let _left = self.horde_peer.joined.remove(&self.horde_peer.selected);
            return;
        }
        if let Some(peer) = self.horde_peer.as_mut() {
            peer.feet = feet;
            peer.host_alive = host_alive;
        } else if let Ok(health) = self.health_settings.initial_player_health() {
            let _new = self.horde_peer.joined.insert(
                self.horde_peer.selected,
                Peer {
                    feet,
                    host_alive,
                    health,
                    points: 0,
                    pistol: MagazineState::default(),
                    last_strike: None,
                    notice: None,
                    request: 0,
                },
            );
        }
    }

    pub(crate) fn horde_peer_health(&self) -> Option<HealthState> {
        self.horde_peer.as_ref().map(|peer| peer.health)
    }

    pub(crate) fn horde_peer_status(&self) -> Option<PeerStatus> {
        let peer = self.horde_peer.as_ref()?;
        Some(PeerStatus {
            health: peer.health,
            points: peer.points,
            ammo: peer.pistol.readout(),
            notice: peer.notice.map(|(notice, _)| notice),
            request: peer.request,
        })
    }

    pub(crate) fn acknowledge_horde_request(&mut self, request: u64) -> bool {
        let Some(peer) = self.horde_peer.as_mut() else {
            return false;
        };
        if request <= peer.request {
            return false;
        }
        peer.request = request;
        true
    }

    pub(crate) fn horde_peer_shoot(&mut self) -> bool {
        self.tool_settings().pistol
            && self.horde_peer.as_mut().is_some_and(|peer| {
                !peer.health.is_dead() && peer.pistol.pull_horde_peer_trigger() == Trigger::Fired
            })
    }

    pub(crate) fn horde_peer_reload(&mut self) {
        if self.tool_settings().pistol
            && let Some(peer) = self.horde_peer.as_mut()
            && !peer.health.is_dead()
        {
            let _started = peer.pistol.begin_reload();
        }
    }

    pub(crate) fn horde_peer_cancel_reload(&mut self) {
        if let Some(peer) = self.horde_peer.as_mut() {
            peer.pistol.cancel_reload();
        }
    }

    pub(crate) fn horde_peer_strike(&mut self) -> bool {
        let tools = self.tool_settings();
        let now = self.sim_time();
        let Some(peer) = self
            .horde_peer
            .as_mut()
            .filter(|peer| !peer.health.is_dead())
        else {
            return false;
        };
        if !tools.crowbar
            || peer
                .last_strike
                .is_some_and(|last| last + tools.swings_per_second.recip() > now)
        {
            return false;
        }
        peer.last_strike = Some(now);
        true
    }

    pub(super) fn hit_horde_peer(&mut self, id: u64, action: HealthAction) {
        if let Some(peer) = self.horde_peer.joined.get_mut(&id) {
            let _damage = peer.health.apply(action, &self.health_settings);
        }
    }

    pub(crate) fn horde_wave_count(&self, round: u16) -> Option<u16> {
        Some(self.horde.as_ref()?.rules.wave_count(round))
    }

    pub(crate) fn restore_horde_doors(
        &mut self,
        records: &[crate::engine::door::Checkpoint],
    ) -> Result<(), String> {
        if !self.doors.iter().any(|door| door.def.horde_price.is_some()) {
            return if records.is_empty() {
                Ok(())
            } else {
                Err("Unexpected Horde doors".into())
            };
        }
        if !self.doors.matches_checkpoint(records) {
            self.doors.restore_checkpoint(records)?;
            self.rebuild_door_colliders();
            self.sync_door_interactables();
        }
        Ok(())
    }

    pub(crate) fn horde_round(&self) -> Option<RoundStatus> {
        self.horde.as_ref().map(|horde| RoundStatus {
            number: horde.round,
            total: horde.rules.wave_count(horde.round),
            defeated: horde.killed,
            stalled: horde.failure.is_some(),
        })
    }

    pub(crate) fn live_robot_rounds(&self, id: &str) -> Option<u8> {
        let robot = self.horde.as_ref()?.robot.as_ref()?;
        (robot.actor.id == id && self.combat_has_hp(id)).then_some(robot.rounds)
    }

    pub(crate) fn horde_actors(
        &self,
    ) -> impl Iterator<Item = (&str, bool, Vec3, f32, Option<PoseCue>)> {
        self.horde
            .iter()
            .flat_map(|horde| {
                horde
                    .zombies
                    .iter()
                    .map(|zombie| (zombie.actor.id.as_str(), zombie.handle, false))
                    .chain(
                        horde
                            .zombie_bodies
                            .iter()
                            .map(|body| (body.id.as_str(), body.handle, false)),
                    )
                    .chain(
                        horde
                            .robot
                            .iter()
                            .chain(horde.corpses.iter().map(|corpse| &corpse.robot))
                            .map(|robot| (robot.actor.id.as_str(), robot.handle, true)),
                    )
            })
            .filter_map(|(id, handle, robot)| {
                let transform = self.components.transforms.get(handle)?;
                let speed = self.ai.agent(id).map_or(0.0, |agent| agent.speed_mps);
                Some((
                    id,
                    robot,
                    self.horde_render_position(handle, transform.position),
                    transform.yaw_degrees,
                    self.horde_pose(handle, speed),
                ))
            })
    }

    pub(crate) fn horde_player_points(&self) -> Option<u32> {
        self.horde.as_ref().map(|horde| horde.player_points)
    }

    pub(crate) fn horde_reward_at(&self, index: usize) -> Option<Offer> {
        let item = self.interactables().get(index)?;
        let horde = self.horde.as_ref()?;
        if let Some(slot) = item.door_index {
            return self
                .doors
                .get(slot)
                .filter(|door| door.is_locked())?
                .def
                .horde_price
                .map(|_| Offer::Door(slot));
        }
        horde
            .reward_switches
            .get(&item.id)
            .copied()
            .map(Offer::Switch)
    }

    pub(super) fn install_horde_reward_interaction(
        &mut self,
        handle: EntityHandle,
        reward: RewardSwitch,
    ) {
        let _previous = self.components.interactables.insert(
            handle,
            super::InteractableComponent {
                prompt: reward.prompt(),
                reach: crate::engine::interact::DEFAULT_INTERACTION_REACH_M,
                enabled: true,
                label: None,
                label_visible: false,
            },
        );
    }

    pub(super) fn credit_horde_player_kill(&mut self, handle: EntityHandle) {
        if let Some(horde) = &mut self.horde
            && horde.zombies.iter().any(|zombie| zombie.handle == handle)
        {
            horde.player_points = horde
                .player_points
                .saturating_add(u32::from(horde.rules.points_per_kill));
        }
    }

    pub(super) fn credit_horde_peer_kill(&mut self, handle: EntityHandle) {
        if let (Some(horde), Some(peer)) = (&self.horde, self.horde_peer.as_mut())
            && horde.zombies.iter().any(|zombie| zombie.handle == handle)
        {
            peer.points = peer
                .points
                .saturating_add(u32::from(horde.rules.points_per_kill));
        }
    }

    pub(crate) fn horde_zombie_handle(&self, id: &str) -> Option<EntityHandle> {
        self.horde
            .as_ref()?
            .zombies
            .iter()
            .find(|zombie| zombie.actor.id == id)
            .map(|zombie| zombie.handle)
    }

    /// Only the native player has a solver and a dynamic character renderer
    /// that can transfer these actors into articulated physics.
    pub(crate) const fn enable_horde_ragdolls(&mut self) {
        if let Some(horde) = &mut self.horde {
            horde.native_ragdolls = true;
        }
    }

    pub(crate) const fn set_horde_character_slot(&mut self, available: bool) {
        if let Some(horde) = &mut self.horde {
            horde.character_slot = available;
        }
    }

    pub(crate) fn is_horde_spawn(&self, entity: u64) -> bool {
        self.handle_for_dynamic_key(entity).is_some_and(|handle| {
            self.horde
                .as_ref()
                .is_some_and(|horde| horde.zombies.iter().any(|zombie| zombie.handle == handle))
        })
    }

    /// A renderer may refuse a runtime spawn after simulation allocated it.
    /// Retire only the actor attached to that exact live render key.
    pub(crate) fn reject_horde_spawn(&mut self, entity: u64, reason: SpawnRejection) -> bool {
        let Some(handle) = self.handle_for_dynamic_key(entity) else {
            return false;
        };
        let Some(horde) = &mut self.horde else {
            return false;
        };
        let Some(index) = horde
            .zombies
            .iter()
            .position(|zombie| zombie.handle == handle)
        else {
            return false;
        };
        let zombie = horde.zombies.remove(index);
        zombie.release_window(&horde.routes, &mut horde.windows);
        horde.spawned = horde.spawned.saturating_sub(1);
        match reason {
            SpawnRejection::CharacterBudget => {
                horde.character_slot = false;
            }
            SpawnRejection::RenderAdmission => {
                horde.blocked = horde.blocked.saturating_add(1);
                let message = format!("Zombie Horde halted: renderer refused {}", zombie.actor.id);
                crate::engine::logging::warn(format_args!("{message}"));
                let _failure = horde.failure.get_or_insert(message);
            }
        }
        let _retired = self.despawn_handle(handle);
        self.rebuild_entity_frames();
        true
    }

    /// A committed crossing retains its complete approved path until landing.
    /// Windup can still recheck the boards and return to attacking.
    pub(crate) fn committed_horde_clamber_conflicts(&self, entry: &str, mount: Aabb) -> bool {
        self.horde.as_ref().is_some_and(|horde| {
            horde.zombies.iter().any(|zombie| {
                matches!(zombie.phase, Phase::Clamber { elapsed: _ })
                    && horde.routes.get(zombie.route).is_some_and(|route| {
                        horde
                            .windows
                            .get(route.window)
                            .is_some_and(|window| window.id == entry)
                            || route.passage.hits_board(mount)
                    })
            })
        })
    }

    pub(super) fn horde_scripted_handles(&self) -> impl Iterator<Item = EntityHandle> + '_ {
        self.horde
            .iter()
            .flat_map(|horde| &horde.zombies)
            .filter(|zombie| !matches!(zombie.phase, Phase::Pursuit))
            .map(|zombie| zombie.handle)
    }

    pub(super) fn tick_horde(
        &mut self,
        ctx: &WorldContext<'_>,
        boards: &mut dyn EntryBoards,
    ) -> bool {
        let Some(mut horde) = self.horde.take() else {
            return false;
        };
        for peer in self.horde_peer.joined.values_mut() {
            let _regeneration = peer
                .health
                .tick_regeneration(ctx.delta_seconds, &self.health_settings);
            if peer.health.is_dead() {
                peer.pistol.cancel_reload();
            } else {
                let _cues = peer.pistol.advance(ctx.delta_seconds);
            }
            rewards::expire_notice(&mut peer.notice, ctx.delta_seconds);
        }
        horde.cancel_unconfirmed_robot(self);
        horde.tick(self, ctx, boards);
        self.horde = Some(horde);
        true
    }

    fn spawn_horde_zombie(
        &mut self,
        id: String,
        route: usize,
        position: Vec3,
        quarters: u32,
        speed: f32,
    ) -> Result<Zombie, String> {
        let health =
            HealthState::from_quarter_hearts(quarters).map_err(|error| error.to_string())?;
        let profile = NavAgentProfile::reference();
        let template = SpawnTemplateDef {
            id: String::new(),
            model: ZOMBIE_MODEL.into(),
            character_texture: Some(ZOMBIE_TEXTURE.into()),
            scale: 1.0,
            shadow_only: false,
            lifetime_seconds: None,
            components: vec![
                ComponentDef::Ai(Box::new(AiDef {
                    role: Some("zombie".into()),
                    sight_range: 0.0,
                    hearing_range: 0.0,
                    ..AiDef::default()
                })),
                ComponentDef::NavAgent {
                    radius: profile.radius,
                    height: profile.height,
                    max_slope: profile.max_slope,
                    step_height: profile.step_height,
                    speed_mps: speed,
                },
            ],
            bindings: Vec::new(),
        };
        let point = SpawnPointDef {
            id: String::new(),
            zone: None,
            x: position.x,
            y: Some(position.y),
            z: position.z,
            yaw_degrees: 0.0,
            template: String::new(),
            group: None,
            bindings: Vec::new(),
        };
        let handle = self
            .spawn_from_template(&point, &template, None, Some(&id), 0)
            .map_err(|error| format!("Zombie Horde spawn {id}: {error:?}"))?;
        self.install_finite_health(handle, health);
        let _previous_reaction = self
            .components
            .zombie_reactions
            .insert(handle, ZombieReaction::default());
        Ok(Zombie {
            actor: Actor::new(id, false),
            handle,
            route,
            phase: Phase::Approach { next: 1 },
            outside_speed: 0.0,
            stalled: 0.0,
            invalid_route_seconds: 0.0,
        })
    }

    fn publish_horde_pose(&mut self, handle: EntityHandle, position: Vec3, yaw_degrees: f32) {
        if self
            .ai
            .apply_sequence_transform(handle, position, yaw_degrees, None)
            && let Some(transform) = self.components.transforms.get_mut(handle)
        {
            transform.position = position;
            transform.yaw_degrees = yaw_degrees;
            if let Some(entity) = self.dynamic_key(handle) {
                self.commands.push(WorldCommand::SetDynamicTransform {
                    entity,
                    position,
                    yaw_degrees,
                });
            }
        }
    }

    /// The clip is local to a 0.85 m rise. Keep its support hand at the
    /// approved sill while the simulation owns the full collision sweep.
    pub(super) fn horde_render_position(&self, handle: EntityHandle, position: Vec3) -> Vec3 {
        let Some(horde) = self.horde.as_ref() else {
            return position;
        };
        let Some(zombie) = horde.zombies.iter().find(|z| z.handle == handle) else {
            return position;
        };
        let Some(route) = horde.routes.get(zombie.route) else {
            return position;
        };
        let passage = route.passage;
        let rise = passage.crossing_y - passage.approach.y;
        let extra = rise - 0.85;
        let shift = match zombie.phase {
            Phase::Windup { elapsed } => extra.max(0.0) * (elapsed / WINDUP_S).clamp(0.0, 1.0),
            Phase::Clamber { elapsed } if elapsed < RISE_S => {
                let t = elapsed / RISE_S;
                // On low ledges the trailing foot remains grounded until push-off.
                let support = if extra < 0.0 {
                    ((t - 0.22) / 0.55).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                extra * (1.0 - t) * support
            }
            Phase::Clamber { elapsed } if elapsed > CROSS_END_S => {
                let t = (elapsed - CROSS_END_S) / LAND_S;
                (passage.crossing_y - passage.landing.y - 0.85) * t * (1.0 - t)
            }
            Phase::Approach { next: _ }
            | Phase::AtWindow
            | Phase::Swing {
                elapsed: _,
                pending: _,
            }
            | Phase::Clamber { elapsed: _ }
            | Phase::InsideConnector
            | Phase::Pursuit => 0.0,
        };
        position.with_y(position.y + shift)
    }

    pub(super) fn horde_pose(&self, handle: EntityHandle, speed_mps: f32) -> Option<PoseCue> {
        if let Some(robot) = self.horde.as_ref()?.robot.as_ref()
            && robot.handle == handle
        {
            return Some(PoseCue::Gait {
                name: if speed_mps > 0.01 {
                    "pistol_walk"
                } else {
                    "pistol_idle"
                }
                .into(),
                speed_mps,
            });
        }
        let zombie = self
            .horde
            .as_ref()?
            .zombies
            .iter()
            .find(|zombie| zombie.handle == handle)?;
        let gait = |gait_speed, swing_progress| PoseCue::ZombieGait {
            speed_mps: gait_speed,
            swing_progress,
            flinch_progress: self.zombie_flinch_progress(&zombie.actor.id),
        };
        let (name, progress) = match zombie.phase {
            Phase::Windup { elapsed } => (CLAMBER_CLIP, elapsed / WINDOW_MOTION_S),
            Phase::Clamber { elapsed } => (CLAMBER_CLIP, (WINDUP_S + elapsed) / WINDOW_MOTION_S),
            Phase::Approach { next: _ } | Phase::InsideConnector => {
                return Some(gait(zombie.outside_speed, None));
            }
            Phase::AtWindow => return Some(gait(0.0, None)),
            Phase::Swing {
                elapsed,
                pending: _,
            } => return Some(gait(0.0, Some(elapsed / SMACK_SECONDS))),
            Phase::Pursuit => return Some(gait(speed_mps, zombie.actor.smack_progress())),
        };
        Some(PoseCue::Action {
            name: name.into(),
            progress,
        })
    }

    pub(crate) fn horde_snapshot(&self) -> serde_json::Value {
        self.horde.as_ref().map_or(serde_json::Value::Null, |horde| serde_json::json!({
            "round": horde.round,
            "round_break_remaining_seconds": horde.round_break_remaining,
            "spawned": horde.spawned,
            "spawn_total": horde.rules.wave_count(horde.round),
            "speed_mps": horde.rules.wave_speed(horde.round),
            "health_hp": f64::from(horde.rules.wave_quarter_hearts(horde.round)) / 2.0_f64,
            "killed": horde.killed,
            "player_points": horde.player_points,
            "purchase": horde.purchase_notice.map(|(notice, _)| notice.message()),
            "robot": horde.robot.as_ref().map(|robot| serde_json::json!({
                "id": robot.actor.id, "admitted": true,
                "health": self.health_for_handle(robot.handle),
                "rounds": robot.rounds, "remaining_seconds": robot.remaining.max(0.0),
            })),
            "guests": self.horde_peer.joined.iter().map(|(id,peer)| serde_json::json!({"id": id,"feet":peer.feet,"points":peer.points,"health":peer.health,"ammo":peer.pistol.readout(),"request":peer.request})).collect::<Vec<_>>(),
            "robot_bodies": horde.corpses.iter().map(|body| serde_json::json!({
                "id": body.robot.actor.id, "remaining_seconds":body.remaining,
            })).collect::<Vec<_>>(),
            "zombie_bodies": horde.zombie_bodies.iter().map(|body| serde_json::json!({
                "id":body.id, "remaining_seconds":body.remaining,
            })).collect::<Vec<_>>(),
            "blocked": horde.blocked,
            "boards_released": horde.boards_released,
            "last_board": horde.last_board.map(|key| key.to_string()),
            "failure": horde.failure,
            "windows": horde.windows.iter().map(|window| serde_json::json!({
                "id": window.id,
                "occupant": window.occupant.and_then(|handle| self.id_of(handle)),
            })).collect::<Vec<_>>(),
            "zombies": horde.zombies.iter().filter_map(|zombie| {
                let route = horde.routes.get(zombie.route)?;
                let transform = self.components.transforms.get(zombie.handle)?;
                let window = horde.windows.get(route.window)?;
                Some(serde_json::json!({
                    "id": zombie.actor.id, "spawn": route.spawn, "entry": window.id,
                    "phase": zombie.phase.label(), "position": transform.position.to_array(),
                    "approach": route.passage.approach.to_array(),
                    "landing": route.passage.landing.to_array(),
                    "interior_anchor": route.interior_anchor.to_array(),
                    "stalled_seconds": zombie.stalled,
                    "ground_speed_mps": if matches!(zombie.phase, Phase::Pursuit) {
                        self.ai.agent(&zombie.actor.id).map(|agent| agent.speed_mps)
                    } else {
                        Some(zombie.outside_speed)
                    },
                    "health": self.entity_health(&zombie.actor.id),
                    "quarter_hearts": self.health_for_handle(zombie.handle).map(HealthState::quarter_hearts),
                }))
            }).collect::<Vec<_>>(),
        }))
    }
}

impl Horde {
    fn retire_bodies(&mut self, entities: &mut EntityWorld, delta: f32) {
        self.zombie_bodies.retain_mut(|body| {
            if entities.physics_actors.contains_key(&body.id) {
                body.remaining -= f64::from(delta);
                if body.remaining > 0.0_f64 {
                    return true;
                }
            } else if entities.commands.iter().any(|cmd| {
                matches!(cmd,
                    WorldCommand::Ragdoll {target, enabled: true, velocity: _} if target == &body.id
                )
            }) {
                return true;
            }
            let _removed = entities.despawn_handle(body.handle);
            false
        });
        if (!self.character_slot || entities.live_spawns.len() >= super::spawn::MAX_LIVE_SPAWNS)
            && let Some(oldest) = self.zombie_bodies.pop_front()
        {
            let _removed = entities.despawn_handle(oldest.handle);
        }
    }

    fn reap_defeats(&mut self, entities: &mut EntityWorld) {
        let mut slots = crate::engine::physics::ragdoll::MAX_RAGDOLLS
            .saturating_sub(entities.physics_actors.len())
            .saturating_sub(1);
        self.zombies.retain_mut(|zombie| {
            let health = entities.health_for_handle(zombie.handle);
            if health.is_some_and(|state| !state.is_dead())
                && entities.components.transforms.contains(zombie.handle)
            {
                return true;
            }
            zombie.release_window(&self.routes, &mut self.windows);
            if health.is_some_and(HealthState::is_dead) {
                self.killed = self.killed.saturating_add(1);
                if self.native_ragdolls
                    && slots > 0
                    && entities.components.transforms.contains(zombie.handle)
                {
                    if self.zombie_bodies.len() >= MAX_ZOMBIE_BODIES
                        && let Some(oldest) = self.zombie_bodies.pop_front()
                    {
                        let _removed = entities.despawn_handle(oldest.handle);
                    }
                    let _alive = entities.combat_alive(&mut zombie.actor, 0.0);
                    self.zombie_bodies.push_back(DefeatedZombie {
                        handle: zombie.handle,
                        id: std::mem::take(&mut zombie.actor.id),
                        remaining: 10.0,
                    });
                    slots = slots.saturating_sub(1);
                    return false;
                }
            } else {
                self.blocked = self.blocked.saturating_add(1);
                let _failure = self.failure.get_or_insert_with(|| {
                    format!(
                        "Zombie Horde halted: {} disappeared without a defeat",
                        zombie.actor.id
                    )
                });
            }
            let _removed = entities.despawn_handle(zombie.handle);
            false
        });
    }

    /// The defeat tick starts the break. Only subsequent simulation steps
    /// count toward it. Keep the completed quota visible to peers meanwhile.
    fn waiting_for_round(&mut self, seconds: f32, delta: f32) -> bool {
        let left = self.round_break_remaining.map_or_else(
            || f64::from(seconds),
            |remaining| remaining - f64::from(delta),
        );
        self.round_break_remaining = (left > 0.0_f64).then_some(left);
        self.round_break_remaining.is_some()
    }

    fn tick(
        &mut self,
        entities: &mut EntityWorld,
        ctx: &WorldContext<'_>,
        boards: &mut dyn EntryBoards,
    ) {
        self.tick_purchase_notice(ctx.delta_seconds);
        self.retire_bodies(entities, ctx.delta_seconds);
        self.reap_defeats(entities);
        if self.failure.is_none()
            && self.spawned == self.rules.wave_count(self.round)
            && self.killed == self.spawned
            && self.zombies.is_empty()
        {
            if let Some(seconds) = self.rules.round_delay_seconds {
                if self.waiting_for_round(seconds, ctx.delta_seconds) {
                    self.advance_robot(entities, ctx);
                    return;
                }
                // The authored wait replaces the first interval of the wave.
                self.spawn_clock = SPAWN_INTERVAL_S;
            }
            self.round = self.round.saturating_add(1);
            self.spawned = 0;
            self.killed = 0;
            if self.rules.round_delay_seconds.is_none() {
                self.spawn_clock = 0.0;
                return;
            }
        }
        let robot = self.robot.as_ref().and_then(|robot| robot.target(entities));
        let speed = self.rules.wave_speed(self.round);
        let mut bodies = entities.ai.target_snapshot();
        bodies.push(ai_player_target(ctx));
        let mut clambers = self
            .zombies
            .iter()
            .filter_map(|zombie| {
                matches!(zombie.phase, Phase::Clamber { elapsed: _ })
                    .then(|| {
                        self.routes
                            .get(zombie.route)
                            .map(|route| (zombie.handle, route.passage))
                    })
                    .flatten()
            })
            .collect::<Vec<_>>();
        for zombie in &mut self.zombies {
            let Some(route) = self.routes.get(zombie.route) else {
                continue;
            };
            let Some(window) = self.windows.get_mut(route.window) else {
                continue;
            };
            let was_clambering = matches!(zombie.phase, Phase::Clamber { elapsed: _ });
            let released = zombie.step(
                entities,
                ctx,
                boards,
                &mut bodies,
                &clambers,
                route,
                window,
                speed,
                robot,
            );
            match (
                was_clambering,
                matches!(zombie.phase, Phase::Clamber { elapsed: _ }),
            ) {
                (false, true) => clambers.push((zombie.handle, route.passage)),
                (true, false) => clambers.retain(|(handle, _)| *handle != zombie.handle),
                (false, false) | (true, true) => {}
            }
            if let Some(board) = released {
                self.boards_released = self.boards_released.saturating_add(1);
                self.last_board = Some(board);
            }
        }
        self.zombies.retain(|zombie| {
            if zombie.invalid_route_seconds < BLOCKED_TIMEOUT_S {
                return true;
            }
            let _removed = entities.despawn_handle(zombie.handle);
            bodies.retain(|body| body.handle != zombie.handle);
            self.blocked = self.blocked.saturating_add(1);
            let _first_failure = self.failure.get_or_insert_with(|| {
                let message = format!(
                    "Zombie Horde halted: {} could not continue its approved route during {}",
                    zombie.actor.id,
                    zombie.phase.label(),
                );
                crate::engine::logging::warn(format_args!("{message}"));
                message
            });
            zombie.release_window(&self.routes, &mut self.windows);
            false
        });
        entities
            .ai
            .queue_horde_crossings(&entities.doors, |handle, from, to| {
                bodies_clear(&bodies, Some(handle), from, to)
            });
        self.advance_robot(entities, ctx);
        self.try_spawn(entities, &bodies, ctx.delta_seconds);
    }

    fn try_spawn(&mut self, entities: &mut EntityWorld, bodies: &[AiTarget], delta: f32) {
        if !self.character_slot
            || self.spawned >= self.rules.wave_count(self.round)
            || self.failure.is_some()
            || entities.live_spawns.len() >= super::spawn::MAX_LIVE_SPAWNS
            || entities.spawns_this_tick >= super::spawn::MAX_SPAWNS_PER_TICK
        {
            return;
        }
        self.spawn_clock += delta;
        if self.spawn_clock < SPAWN_INTERVAL_S {
            return;
        }
        self.spawn_clock = SPAWN_INTERVAL_S - SPAWN_RETRY_S;
        for (index, route) in self
            .routes
            .iter()
            .enumerate()
            .skip(self.next_spawn)
            .chain(self.routes.iter().enumerate().take(self.next_spawn))
        {
            if route.required_door.is_some_and(|slot| {
                entities
                    .doors
                    .get(slot)
                    .is_none_or(|door| door.phase() != crate::engine::door::DoorPhase::Open)
            }) {
                continue;
            }
            let Some(&position) = route.points.first() else {
                continue;
            };
            if !bodies_clear(bodies, None, position, position)
                || entities.item_obstacles.locomotion.iter().any(|item| {
                    let class = NavAgentProfile::reference();
                    item.blocks_body(position.y, class.height)
                        && item.overlaps_disc(position.x, position.z, class.radius)
                })
            {
                continue;
            }
            let Some(next_entity) = self.next_entity.checked_add(1) else {
                self.failure = Some("Zombie Horde exhausted its runtime entity IDs".into());
                break;
            };
            let id = format!("horde:zombie:{}", self.next_entity);
            let available_id = if entities.handle_of(&id).is_none() {
                Some(id)
            } else {
                (1..=entities.store.len())
                    .map(|suffix| format!("{id}:{suffix}"))
                    .find(|candidate| entities.handle_of(candidate).is_none())
            };
            let Some(runtime_id) = available_id else {
                self.failure =
                    Some("Zombie Horde could not allocate a unique runtime entity".into());
                break;
            };
            match entities.spawn_horde_zombie(
                runtime_id,
                index,
                position,
                self.rules.wave_quarter_hearts(self.round),
                self.rules.wave_speed(self.round),
            ) {
                Ok(zombie) => {
                    self.zombies.push(zombie);
                    self.spawned = self.spawned.saturating_add(1);
                    self.next_entity = next_entity;
                    self.next_spawn = index
                        .saturating_add(1)
                        .checked_rem(self.routes.len())
                        .unwrap_or(0);
                    self.spawn_clock = 0.0;
                }
                Err(error) => {
                    crate::engine::logging::warn(format_args!("{error}"));
                    self.failure = Some(error);
                }
            }
            break;
        }
    }
}

#[derive(Clone, Copy)]
pub enum Offer {
    Door(usize),
    Switch(RewardSwitch),
}

impl Zombie {
    fn release_window(&self, routes: &[Route], windows: &mut [Window]) {
        if let Some(route) = routes.get(self.route)
            && let Some(window) = windows.get_mut(route.window)
            && window.occupant == Some(self.handle)
        {
            window.occupant = None;
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one actor step binds its route, window, bodies and game adapters"
    )]
    fn step(
        &mut self,
        entities: &mut EntityWorld,
        ctx: &WorldContext<'_>,
        boards: &mut dyn EntryBoards,
        bodies: &mut [AiTarget],
        clambers: &[(EntityHandle, Passage)],
        route: &Route,
        window: &mut Window,
        speed: f32,
        robot: Option<(&str, Vec3)>,
    ) -> Option<u64> {
        let transform = entities.components.transforms.get(self.handle).copied()?;
        self.outside_speed = 0.0;
        let mut released = None;
        let (position, yaw) = match self.phase {
            Phase::Pursuit => {
                self.pursue(entities, ctx, transform.position, speed, robot);
                return None;
            }
            Phase::Approach { next } => {
                let (position, yaw, waypoint) =
                    self.walk(entities, ctx, bodies, &route.points, transform, next, speed);
                self.phase = if waypoint < route.points.len() {
                    Phase::Approach { next: waypoint }
                } else {
                    Phase::AtWindow
                };
                (position, yaw)
            }
            Phase::InsideConnector => {
                let (position, yaw, waypoint) = self.walk(
                    entities,
                    ctx,
                    bodies,
                    std::slice::from_ref(&route.interior_anchor),
                    transform,
                    0,
                    speed,
                );
                if waypoint > 0 {
                    self.phase = Phase::Pursuit;
                }
                (position, yaw)
            }
            Phase::Clamber { elapsed } => {
                let passage = route.passage;
                let position =
                    self.clamber_step(entities, bodies, passage, elapsed, ctx.delta_seconds);
                if matches!(self.phase, Phase::InsideConnector) {
                    window.occupant = None;
                }
                (position, facing(passage.approach, passage.landing))
            }
            Phase::AtWindow
            | Phase::Windup { elapsed: _ }
            | Phase::Swing {
                elapsed: _,
                pending: _,
            } => {
                released = self.work_window(
                    entities,
                    ctx,
                    boards,
                    bodies,
                    clambers,
                    route.passage,
                    window,
                );
                let target_yaw = facing(route.passage.approach, route.passage.landing);
                let yaw = crate::engine::entity::turn_toward(
                    transform.yaw_degrees.to_radians(),
                    target_yaw.to_radians(),
                    crate::engine::entity::ENTITY_TURN_RATE_DEGREES_PER_SECOND.to_radians()
                        * ctx.delta_seconds,
                )
                .to_degrees();
                (transform.position, yaw)
            }
        };
        entities.publish_horde_pose(self.handle, position, yaw);
        if let Some(body) = bodies.iter_mut().find(|body| body.handle == self.handle) {
            body.position = position;
        }
        released
    }

    fn pursue(
        &mut self,
        entities: &mut EntityWorld,
        ctx: &WorldContext<'_>,
        position: Vec3,
        speed: f32,
        robot: Option<(&str, Vec3)>,
    ) {
        self.actor.advance_cooldown(ctx.delta_seconds);
        let guests = &entities.horde_peer.joined;
        let host_distance = if guests.values().all(|peer| peer.host_alive) {
            position.distance_squared(ctx.feet)
        } else {
            f32::INFINITY
        };
        let player = guests
            .iter()
            .filter(|(_, peer)| !peer.health.is_dead())
            .filter_map(|(&id, peer)| Some((id, peer.feet?)))
            .map(|(id, feet)| {
                (
                    CombatTarget::HordePeer(id),
                    feet,
                    position.distance_squared(feet),
                )
            })
            .filter(|(_, _, distance)| *distance < host_distance)
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .unwrap_or((CombatTarget::HordeHost, ctx.feet, host_distance));
        let (target, goal) = robot
            .filter(|(id, feet)| {
                entities.combat_has_hp(id) && position.distance_squared(*feet) < player.2
            })
            .map_or((player.0, player.1), |(id, feet)| {
                (
                    CombatTarget::Authored(HealthTarget::Entity { id: id.into() }),
                    feet,
                )
            });
        self.actor.set_robot_target(&target);
        entities.zombie_combat(&mut self.actor, position, goal, speed, target, ctx);
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "route walking uses live collision, bodies and its entry owner"
    )]
    fn walk(
        &mut self,
        entities: &EntityWorld,
        ctx: &WorldContext<'_>,
        bodies: &[AiTarget],
        points: &[Vec3],
        transform: super::Transform,
        mut next: usize,
        speed: f32,
    ) -> (Vec3, f32, usize) {
        let class = NavAgentProfile::reference();
        let mut mover = AgentMove {
            position: transform.position,
            yaw_degrees: transform.yaw_degrees,
            radius: class.radius,
            height: class.height,
            step_height: class.step_height,
            max_slope: class.max_slope,
            speed_mps: speed,
        };
        let physical = HorizontalWorld {
            walls: ctx.walls,
            index: ctx.index,
            floor: &entities.floor,
            ceiling: &entities.ceiling,
            doors: &entities.door_colliders,
            debug: false,
        };
        let mut remaining = ctx.delta_seconds.min(MAX_MOVE_STEP_S);
        let mut walked = 0.0f32;
        let mut invalid_route = false;
        for _ in 0_u8..64 {
            let Some(&point) = points.get(next) else {
                self.clear_stall();
                break;
            };
            if remaining <= 0.0 {
                break;
            }
            let from = mover.position;
            let yaw = mover.yaw_degrees;
            match mover.step_exact(
                point,
                remaining,
                &physical,
                &entities.item_obstacles.locomotion,
            ) {
                MoveStep::Arrived => next = next.saturating_add(1),
                MoveStep::Blocked => {
                    mover.position = from;
                    mover.yaw_degrees = yaw;
                    // A current door, carried item or other movable blocker can
                    // clear at any time. Only the authored sweep can invalidate
                    // a route; check it independently when live motion stalls.
                    let mut structural_probe = mover;
                    let authored = HorizontalWorld {
                        doors: &[],
                        ..physical
                    };
                    invalid_route = matches!(
                        structural_probe.step_exact(point, remaining, &authored, &[]),
                        MoveStep::Blocked
                    );
                    break;
                }
                MoveStep::Moved {
                    position,
                    yaw_degrees: _,
                    speed_mps: _,
                } => {
                    if !bodies_clear(bodies, Some(self.handle), from, position) {
                        mover.position = from;
                        mover.yaw_degrees = yaw;
                        break;
                    }
                    let travel = (position.x - from.x).hypot(position.z - from.z);
                    walked += travel;
                    remaining -= travel / speed;
                    if position.xz() != point.xz() || (position.y - point.y).abs() > STEP_EPS {
                        break;
                    }
                    next = next.saturating_add(1);
                }
            }
        }
        if next >= points.len() || walked > 0.0 {
            self.clear_stall();
        } else {
            self.wait_for_route(ctx.delta_seconds, invalid_route);
        }
        self.outside_speed = walked / ctx.delta_seconds;
        (mover.position, mover.yaw_degrees, next)
    }

    fn clamber_step(
        &mut self,
        entities: &EntityWorld,
        bodies: &[AiTarget],
        passage: Passage,
        previous: f32,
        delta: f32,
    ) -> Vec3 {
        let target = (previous + delta).min(CLAMBER_END_S);
        let mut elapsed = previous;
        let mut position = clamber_position(passage, previous);
        // Test each leg separately even if a single simulation tick crosses a
        // corner of the approved rise/level crossing/descent.
        for (end, crouching) in [(RISE_S, false), (CROSS_END_S, true), (CLAMBER_END_S, false)] {
            let next = target.min(end);
            if next <= elapsed {
                continue;
            }
            let candidate = clamber_position(passage, next);
            let mut profile = NavAgentProfile::reference();
            if crouching {
                profile.height = CROUCH_HEIGHT;
            }
            let from = position.xz();
            let to = candidate.xz();
            let feet = position.y.min(candidate.y);
            let height = profile.height + (position.y - candidate.y).abs();
            let items = &entities.item_obstacles.locomotion;
            let item_blocked = if from == to {
                items.iter().any(|item| {
                    item.blocks_body(feet, height)
                        && item.overlaps_disc(from.x, from.y, profile.radius)
                })
            } else {
                dynamic_disc_segment_blocked(from, to, profile.radius, feet, height, items)
            };
            if item_blocked
                || door_segment_blocked(
                    from,
                    to,
                    profile.radius,
                    feet,
                    height,
                    &entities.door_colliders,
                )
                || !bodies.iter().all(|body| {
                    body.clears_segment(
                        Some(self.handle),
                        profile,
                        position,
                        candidate,
                        body.position,
                    )
                })
            {
                break;
            }
            position = candidate;
            elapsed = next;
        }
        if elapsed > previous {
            self.clear_stall();
        } else {
            self.wait_for_route(delta, false);
        }
        self.phase = if elapsed >= CLAMBER_END_S {
            Phase::InsideConnector
        } else {
            Phase::Clamber { elapsed }
        };
        position
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "check the current board, body and passage claim together"
    )]
    fn work_window(
        &mut self,
        entities: &EntityWorld,
        ctx: &WorldContext<'_>,
        boards: &mut dyn EntryBoards,
        bodies: &[AiTarget],
        clambers: &[(EntityHandle, Passage)],
        passage: Passage,
        window: &mut Window,
    ) -> Option<u64> {
        if window.occupant.is_some_and(|owner| owner != self.handle) {
            self.wait_for_route(ctx.delta_seconds, false);
            return None;
        }
        window.occupant = Some(self.handle);
        let clearance = boards.clearance(&window.id);
        self.wait_for_route(ctx.delta_seconds, clearance == Clearance::UnknownEntry);
        if let Phase::Swing {
            elapsed: previous,
            mut pending,
        } = self.phase
        {
            let elapsed = previous + ctx.delta_seconds;
            let mut released = None;
            if elapsed >= SMACK_SECONDS * SMACK_CONTACT
                && let Some(slot) = pending.take()
                && clearance == (Clearance::Blocked { slot })
            {
                released = boards.release(&window.id, slot);
                if released.is_some() {
                    self.clear_stall();
                }
            }
            self.phase = if elapsed < SMACK_SECONDS {
                Phase::Swing { elapsed, pending }
            } else {
                Phase::AtWindow
            };
            return released;
        }
        self.phase = match clearance {
            Clearance::Blocked { slot } => Phase::Swing {
                elapsed: 0.0,
                pending: Some(slot),
            },
            Clearance::Clear
                if self.clamber_clear(entities, bodies, passage)
                    && clambers
                        .iter()
                        .all(|(_, crossing)| !passage.overlaps_clamber(*crossing)) =>
            {
                self.clear_stall();
                let elapsed = match self.phase {
                    Phase::Windup { elapsed } => elapsed + ctx.delta_seconds,
                    Phase::AtWindow
                    | Phase::Approach { next: _ }
                    | Phase::Swing {
                        elapsed: _,
                        pending: _,
                    }
                    | Phase::Clamber { elapsed: _ }
                    | Phase::InsideConnector
                    | Phase::Pursuit => 0.0,
                };
                if elapsed >= WINDUP_S {
                    Phase::Clamber { elapsed: 0.0 }
                } else {
                    Phase::Windup { elapsed }
                }
            }
            Clearance::Clear | Clearance::UnknownEntry => Phase::AtWindow,
        };
        None
    }

    fn wait_for_route(&mut self, delta: f32, invalid_route: bool) {
        self.stalled += delta;
        self.invalid_route_seconds = if invalid_route {
            self.invalid_route_seconds + delta
        } else {
            0.0
        };
    }

    const fn clear_stall(&mut self) {
        self.stalled = 0.0;
        self.invalid_route_seconds = 0.0;
    }

    fn clamber_clear(&self, entities: &EntityWorld, bodies: &[AiTarget], passage: Passage) -> bool {
        !passage.blocked_by(&entities.item_obstacles.locomotion)
            && !passage.blocked_by_doors(&entities.door_colliders)
            && bodies_clear(
                bodies,
                Some(self.handle),
                passage.approach.with_y(passage.crossing_y),
                passage.landing.with_y(passage.crossing_y),
            )
            && bodies_clear(
                bodies,
                Some(self.handle),
                passage.landing,
                passage.landing.with_y(passage.crossing_y),
            )
    }
}

/// Only the route endpoint uses the underlying walking surface. The normal
/// budgeted path query projects off-mesh XZ onto nearby clear cells and
/// checks connectivity with live doors and obstacles. Keep actual feet for
/// target selection, facing, reach and the sight ray at contact.
pub(super) fn pursuit_goal(ctx: &WorldContext<'_>, feet: Vec3) -> Vec3 {
    let profile = NavAgentProfile::reference();
    let Some(floor) = ctx
        .floor
        .walk_height_below(feet.x, feet.z, feet.y + STEP_EPS)
    else {
        return feet;
    };
    let rise = feet.y - floor;
    if rise > profile.step_height + STEP_EPS && rise <= profile.height {
        feet.with_y(floor)
    } else {
        feet
    }
}

fn clamber_position(passage: Passage, elapsed: f32) -> Vec3 {
    let raised = passage.approach.with_y(passage.crossing_y);
    let lowered = passage.landing.with_y(passage.crossing_y);
    if elapsed < RISE_S {
        passage.approach.lerp(raised, elapsed / RISE_S)
    } else if elapsed < CROSS_END_S {
        raised.lerp(lowered, (elapsed - RISE_S) / CROSS_S)
    } else if elapsed < CLAMBER_END_S {
        lowered.lerp(passage.landing, (elapsed - CROSS_END_S) / LAND_S)
    } else {
        passage.landing
    }
}

fn bodies_clear(bodies: &[AiTarget], actor: Option<EntityHandle>, from: Vec3, to: Vec3) -> bool {
    let profile = NavAgentProfile::reference();
    bodies
        .iter()
        .all(|body| body.clears_segment(actor, profile, from, to, body.position))
}

fn facing(from: Vec3, to: Vec3) -> f32 {
    (to.x - from.x).atan2(to.z - from.z).to_degrees()
}

#[cfg(test)]
#[path = "../tests/horde_entry.rs"]
mod tests;
