//! Opt-in, bounded encounter ownership over the ordinary spawn/AI/health systems.
use super::components::StateValue;
use super::{EntityWorld, WorldContext};
use crate::engine::entity::PoseCue;
use crate::engine::{
    ai::{AiState, NAVIGATION_OVERRIDE_SPEED_MPS},
    game_mode::PLAYER_WALK_SPEED_MPS,
    health::{HealthAction, HealthTarget},
    level::{ComponentDef, LevelDef},
    logging,
};
use glam::Vec3;
use serde::{Deserialize, Serialize};

pub(in crate::engine) mod zombie_motion;
pub(super) use zombie_motion::SMACK_CONTACT;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EncounterDef {
    #[serde(default = "one_companion", skip_serializing_if = "is_one_companion")]
    pub companion_count: u8,
    pub control: String,
    pub companion_point: String,
}

pub const MAX_COMPANIONS: u8 = 5;
pub(in crate::engine) const ZOMBIE_SMACK_REACH_M: f32 = 1.25;
const ZOMBIE_FLINCH_SECONDS: f32 = 0.30;
const fn one_companion() -> u8 {
    1
}
// Serde's skip predicate requires a reference to the serialized field.
#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde requires a reference predicate"
)]
const fn is_one_companion(count: &u8) -> bool {
    *count == 1
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpawnZoneDef {
    pub cooldown_seconds: f32,
    pub count: u16,
    pub width: f32,
    pub depth: f32,
}
impl Default for SpawnZoneDef {
    fn default() -> Self {
        Self {
            cooldown_seconds: 1.0,
            count: 10,
            width: 2.0,
            depth: 2.0,
        }
    }
}

struct Zone {
    point: String,
    rules: SpawnZoneDef,
    elapsed: f32,
    spawned: u16,
}
pub(super) struct Actor {
    pub(super) id: String,
    pub(super) dead: bool,
    cooldown: f32,
    fast: bool,
    target_robot: Option<String>,
    target_enemy: Option<String>,
    swing: Option<Swing>,
    contact_this_tick: bool,
}
struct Swing {
    interval: f32,
    pending: bool,
    target: CombatTarget,
}
struct AttackIntent {
    goal: Vec3,
    speed: f32,
    reach: f32,
    interval: f32,
    target: CombatTarget,
    hp: u16,
    animation: MeleeAnimation,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum CombatTarget {
    Authored(HealthTarget),
    HordeHost,
    HordePeer(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MeleeAnimation {
    Smack,
    Crowbar,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct ZombieReaction {
    hit_at: Option<f32>,
}

impl ZombieReaction {
    fn progress(self, now: f32) -> Option<f32> {
        let progress = (now - self.hit_at?) / ZOMBIE_FLINCH_SECONDS;
        (0.0..1.0).contains(&progress).then_some(progress)
    }
}

fn swing_progress(remaining: f32, interval: f32) -> f32 {
    (1.0 - remaining / interval).clamp(0.0, 1.0)
}
pub(super) struct Encounter {
    definition: EncounterDef,
    zones: Vec<Zone>,
    zombies: Vec<Actor>,
    robots: Vec<Actor>,
    started: bool,
    round: u64,
    announcement_seconds: f32,
    failure: Option<String>,
}
impl Encounter {
    pub(super) fn from_level(level: &LevelDef) -> Option<Self> {
        Some(Self {
            definition: level.encounter.clone()?,
            zones: level
                .spawn_points
                .iter()
                .filter_map(|p| {
                    p.zone.map(|rules| Zone {
                        point: p.id.clone(),
                        rules,
                        elapsed: 0.0,
                        spawned: 0,
                    })
                })
                .collect(),
            zombies: Vec::with_capacity(20),
            robots: Vec::with_capacity(usize::from(MAX_COMPANIONS)),
            started: false,
            round: 0,
            announcement_seconds: 0.0,
            failure: None,
        })
    }
}

/// # Errors
/// Rejects unbounded spawns, invalid clocks and missing opt-in health.
pub fn validate(level: &LevelDef) -> Result<(), String> {
    let mut total = 0_u16;
    for point in &level.spawn_points {
        if let Some(zone) = point.zone {
            if !zone.cooldown_seconds.is_finite()
                || !(0.1..=3600.0).contains(&zone.cooldown_seconds)
                || zone.count == 0
                || zone.count > 20
                || ![zone.width, zone.depth]
                    .into_iter()
                    .all(|v| v.is_finite() && (0.5..=16.0).contains(&v))
            {
                return Err("Spawn zones require 1..20 actors, 0.1..3600 second cooldown and 0.5..16 metre sides".into());
            }
            total = total.saturating_add(zone.count);
        }
    }
    if let Some(def) = &level.encounter {
        if !(1..=MAX_COMPANIONS).contains(&def.companion_count) {
            return Err("Encounter companion_count must be between 1 and 5".into());
        }
        if !level.health.enabled || total == 0 || total > 20 {
            return Err(
                "An encounter requires explicitly enabled health and 1..20 total zone spawns"
                    .into(),
            );
        }
        if !level
            .spawn_points
            .iter()
            .any(|p| p.id == def.companion_point && p.zone.is_none())
        {
            return Err("Encounter companion_point must name an ordinary spawn point".into());
        }
        crate::engine::project::validate_id(&def.control)?;
        if level.saving {
            return Err("Encounter checkpoints are not supported; disable map saving".into());
        }
        let control = level
            .props
            .iter()
            .find(|p| p.id.as_deref() == Some(&def.control))
            .ok_or("Encounter control must name a placed prop")?;
        for key in ["start", "clear", "companion"] {
            if !control.components.iter().any(|c| matches!(c, crate::engine::level::ComponentDef::State { name, value: StateValue::Bool(false) } if name == key)) {
                return Err(format!("Encounter control requires false boolean state `{key}`"));
            }
        }
        for point in level
            .spawn_points
            .iter()
            .filter(|p| p.zone.is_some() || p.id == def.companion_point)
        {
            let template = level
                .spawn_templates
                .iter()
                .find(|t| t.id == point.template)
                .ok_or("Encounter point requires a spawn template")?;
            let health = template.components.iter().find(|c| c.kind() == "health");
            let mortal_and_alive = health.map_or_else(
                || point.zone.is_some(),
                |component| {
                    matches!(component, ComponentDef::Health {
                    starting_hp, max_hp: _, immortal: false
                } if *starting_hp > 0)
                },
            );
            if template.lifetime_seconds.is_some()
                || template.shadow_only
                || !matches!(
                    template.model.as_str(),
                    "mannequin" | "core:mannequin_black"
                )
                || !template
                    .components
                    .iter()
                    .any(|c| matches!(c, ComponentDef::Ai(_)))
                || !mortal_and_alive
            {
                return Err("Encounter templates require a visible mannequin with AI, positive mortal health (authored for companions) and no lifetime".into());
            }
            if point.group.as_ref().is_some_and(|id| {
                level
                    .spawn_groups
                    .iter()
                    .any(|g| &g.id == id && g.at_most_one_active)
            }) {
                return Err("Encounter points cannot use exclusive spawn groups".into());
            }
        }
    }
    Ok(())
}

impl EntityWorld {
    #[must_use]
    pub const fn has_encounter(&self) -> bool {
        self.encounter.is_some()
    }

    pub fn clear_encounter(&mut self) {
        if let Some(mut encounter) = self.encounter.take() {
            self.clear_zombies(&mut encounter);
            self.clear_companions(&mut encounter);
            self.encounter = Some(encounter);
        }
    }
    fn clear_companions(&mut self, encounter: &mut Encounter) {
        for robot in encounter.robots.drain(..) {
            self.remove_combat_actor(&robot.id);
        }
    }
    fn toggle_companions(&mut self, encounter: &mut Encounter) {
        if !encounter.robots.is_empty() {
            self.clear_companions(encounter);
            return;
        }
        let count = encounter.definition.companion_count;
        for index in 0..count {
            let id = if index == 0 {
                "encounter:robot".into()
            } else {
                format!("encounter:robot:{index}")
            };
            let offset = Vec3::new(
                f32::from(count.saturating_sub(1)).mul_add(-0.5, f32::from(index)) * 1.4,
                0.0,
                0.0,
            );
            match self.spawn_combat_actor(
                &encounter.definition.companion_point,
                &id,
                false,
                Some(offset),
            ) {
                Ok(robot) => encounter.robots.push(robot),
                Err(error) => {
                    self.clear_companions(encounter);
                    encounter.failure = Some(error);
                    break;
                }
            }
        }
    }
    fn remove_combat_actor(&mut self, id: &str) {
        if let Some(handle) = self.handle_of(id) {
            let _removed = self.despawn_handle(handle);
        }
    }
    fn clear_zombies(&mut self, encounter: &mut Encounter) {
        for actor in encounter.zombies.drain(..) {
            self.remove_combat_actor(&actor.id);
        }
        for zone in &mut encounter.zones {
            zone.elapsed = 0.0;
            zone.spawned = 0;
        }
        encounter.started = false;
        encounter.announcement_seconds = 0.0;
        encounter.failure = None;
    }
    fn encounter_signal(&mut self, control: &str, key: &str) -> bool {
        let Some(handle) = self.handle_of(control) else {
            return false;
        };
        let Some(state) = self.components.states.get_mut(handle) else {
            return false;
        };
        if state.get(key).and_then(StateValue::as_bool) != Some(true) {
            return false;
        }
        let _reset = state.set(key, StateValue::Bool(false));
        true
    }
    pub(super) fn tick_encounter(&mut self, ctx: &WorldContext<'_>) -> bool {
        if !self.health_settings.enabled {
            return false;
        }
        let Some(mut encounter) = self.encounter.take() else {
            return false;
        };
        encounter.announcement_seconds =
            (encounter.announcement_seconds - ctx.delta_seconds).max(0.0);
        if self.encounter_signal(&encounter.definition.control, "clear") {
            self.clear_zombies(&mut encounter);
        }
        if self.encounter_signal(&encounter.definition.control, "companion") {
            self.toggle_companions(&mut encounter);
        }
        if self.encounter_signal(&encounter.definition.control, "start") && !encounter.started {
            encounter.started = true;
            encounter.round = encounter.round.wrapping_add(1);
            encounter.announcement_seconds = 3.0;
        }
        if encounter.started {
            self.spawn_encounter_zombies(&mut encounter, ctx.delta_seconds);
        }
        self.advance_combat(&mut encounter, ctx);
        self.encounter = Some(encounter);
        true
    }
    fn spawn_combat_actor(
        &mut self,
        point: &str,
        id: &str,
        fast: bool,
        offset: Option<Vec3>,
    ) -> Result<Actor, String> {
        let mut authored = self
            .spawn_points
            .iter()
            .find(|p| p.id == point)
            .cloned()
            .ok_or("Missing encounter spawn point")?;
        if let Some(displacement) = offset {
            let rotated = glam::Quat::from_rotation_y(authored.yaw_degrees.to_radians())
                .mul_vec3(displacement);
            authored.x += rotated.x;
            authored.z += rotated.z;
        }
        let handle = self
            .spawn_at_point(&authored, None, None, Some(id), 0)
            .map_err(|error| format!("Encounter spawn {id}: {error:?}"))?;
        // The encounter supplies the role, not the mannequin model or its skin.
        if authored.zone.is_some() {
            self.install_default_zombie_health(handle);
            let _reaction = self
                .components
                .zombie_reactions
                .insert(handle, ZombieReaction::default());
        }
        Ok(Actor::new(id.into(), fast))
    }
    fn spawn_encounter_zombies(&mut self, encounter: &mut Encounter, delta: f32) {
        for zone in &mut encounter.zones {
            if zone.spawned >= zone.rules.count {
                continue;
            }
            zone.elapsed += delta;
            if zone.elapsed < zone.rules.cooldown_seconds {
                continue;
            }
            let index = encounter.zombies.len();
            let id = format!("encounter:zombie:{index}");
            let phase = u64::try_from(index)
                .unwrap_or(0)
                .wrapping_mul(7)
                .wrapping_add(encounter.round);
            // Cycle four inset positions; source points remain unchanged and clocks independent.
            let corner = zone.spawned % 4;
            let offset = Vec3::new(
                if corner % 2 == 0 { -0.25 } else { 0.25 } * zone.rules.width,
                0.0,
                if corner < 2 { -0.25 } else { 0.25 } * zone.rules.depth,
            );
            match self.spawn_combat_actor(&zone.point, &id, phase % 5 == 0, Some(offset)) {
                Ok(actor) => {
                    encounter.zombies.push(actor);
                    zone.spawned = zone.spawned.saturating_add(1);
                    zone.elapsed = (zone.elapsed - zone.rules.cooldown_seconds).max(0.0);
                }
                Err(error) => {
                    encounter.failure = Some(error);
                    encounter.started = false;
                    break;
                }
            }
        }
    }
    pub(super) fn combat_position(&self, id: &str) -> Option<Vec3> {
        self.components
            .transforms
            .get(self.handle_of(id)?)
            .map(|t| t.position)
    }
    pub(super) fn combat_has_hp(&self, id: &str) -> bool {
        self.entity_health(id)
            .is_some_and(|health| !health.is_dead())
    }
    pub(super) fn combat_alive(&mut self, actor: &mut Actor, delta: f32) -> bool {
        actor.advance_cooldown(delta);
        if actor.dead {
            return false;
        }
        if !self.combat_has_hp(&actor.id) {
            actor.dead = true;
            let _requested = self.request_ragdoll(&actor.id, true, [0.0; 3]);
            return false;
        }
        true
    }
    fn advance_combat(&mut self, encounter: &mut Encounter, ctx: &WorldContext<'_>) {
        let robot_positions: Vec<_> = encounter
            .robots
            .iter_mut()
            .filter_map(|robot| {
                self.combat_alive(robot, ctx.delta_seconds)
                    .then(|| {
                        self.combat_position(&robot.id)
                            .map(|p| (robot.id.clone(), p))
                    })
                    .flatten()
            })
            .collect();
        for zombie in &mut encounter.zombies {
            if !self.combat_alive(zombie, ctx.delta_seconds) {
                continue;
            }
            let Some(position) = self.combat_position(&zombie.id) else {
                continue;
            };
            // Positions can be reused, but earlier contacts change health immediately.
            let nearest_robot = robot_positions
                .iter()
                .filter(|(id, _)| self.combat_has_hp(id))
                .min_by(|(_, a), (_, b)| {
                    position
                        .distance_squared(*a)
                        .total_cmp(&position.distance_squared(*b))
                })
                .filter(|(_, p)| {
                    position.distance_squared(*p) < position.distance_squared(ctx.feet)
                });
            zombie.target_robot = nearest_robot.map(|(id, _)| id.clone());
            let goal = nearest_robot.map_or(ctx.feet, |(_, p)| *p);
            let target = zombie
                .target_robot
                .as_ref()
                .map_or(HealthTarget::Player, |id| HealthTarget::Entity {
                    id: id.clone(),
                });
            let speed = (ctx.player_walk_speed * if zombie.fast { 1.1 } else { 0.9 })
                .min(*NAVIGATION_OVERRIDE_SPEED_MPS.end());
            self.zombie_combat(
                zombie,
                position,
                goal,
                speed,
                CombatTarget::Authored(target),
                ctx,
            );
        }
        for robot in &mut encounter.robots {
            // Zombie contacts may have killed this companion after its cooldown update.
            if !robot.dead && self.combat_has_hp(&robot.id) {
                self.advance_companion(robot, encounter.zombies.iter(), ctx, ctx.feet);
            }
        }
    }

    pub(super) fn zombie_combat(
        &mut self,
        zombie: &mut Actor,
        position: Vec3,
        goal: Vec3,
        speed: f32,
        target: CombatTarget,
        ctx: &WorldContext<'_>,
    ) {
        self.combat_step(
            zombie,
            position,
            &AttackIntent {
                goal,
                speed,
                reach: ZOMBIE_SMACK_REACH_M,
                interval: 1.0,
                target,
                hp: 1,
                animation: MeleeAnimation::Smack,
            },
            ctx,
        );
    }
    pub(super) fn advance_companion<'a>(
        &mut self,
        robot: &mut Actor,
        zombies: impl Iterator<Item = &'a Actor>,
        ctx: &WorldContext<'_>,
        follow: Vec3,
    ) {
        let Some(position) = self.combat_position(&robot.id) else {
            return;
        };
        let target = zombies
            .filter(|z| !z.dead && self.combat_has_hp(&z.id))
            .filter_map(|z| self.combat_position(&z.id).map(|p| (z, p)))
            .min_by(|(a, pa), (b, pb)| {
                let pursues_robot =
                    |z: &Actor| z.target_robot.as_deref() == Some(robot.id.as_str());
                pursues_robot(b).cmp(&pursues_robot(a)).then_with(|| {
                    // Keep an equally suitable opponent until a different one
                    // is clearly nearer. Own pursuers still take precedence.
                    let score = |z: &Actor, p: Vec3| {
                        position.distance_squared(p)
                            * if robot.target_enemy.as_deref() == Some(z.id.as_str()) {
                                0.8
                            } else {
                                1.0
                            }
                    };
                    score(a, *pa).total_cmp(&score(b, *pb))
                })
            })
            .filter(|_| !self.npc_has_pistol(&robot.id));
        if let Some((zombie, goal)) = target {
            robot.target_enemy = Some(zombie.id.clone());
            let rules = self.tool_settings;
            self.combat_step(
                robot,
                position,
                &AttackIntent {
                    goal,
                    speed: ctx
                        .player_walk_speed
                        .min(*NAVIGATION_OVERRIDE_SPEED_MPS.end()),
                    reach: rules.reach_m,
                    interval: rules.swings_per_second.recip(),
                    target: CombatTarget::Authored(HealthTarget::Entity {
                        id: zombie.id.clone(),
                    }),
                    hp: rules.damage_hp,
                    animation: MeleeAnimation::Crowbar,
                },
                ctx,
            );
        } else {
            robot.target_enemy = None;
            robot.swing = None;
            let destination = if position.distance(follow) > 2.5 {
                follow
            } else {
                position
            };
            // The player can walk faster than a navigation override allows.
            let walk_speed = ctx.player_walk_speed;
            if !PLAYER_WALK_SPEED_MPS.contains(&walk_speed)
                || !self.ai.set_navigation_goal_with_speed(
                    &robot.id,
                    destination,
                    Some(walk_speed.min(*NAVIGATION_OVERRIDE_SPEED_MPS.end())),
                )
            {
                logging::warn_once(
                    "encounter:companion-follow-goal",
                    format_args!(
                        "Companion '{}' rejected follow goal {destination:?} at {walk_speed} m/s",
                        robot.id
                    ),
                );
                // A rejected request must never leave an older follow or attack goal active.
                if let Some(hold) = self.ai.agent(&robot.id).map(|agent| agent.position)
                    && !self.ai.set_navigation_goal(&robot.id, hold)
                {
                    let _cleared = self.ai.force_state(&robot.id, AiState::Idle);
                }
            }
            self.ai.set_combat_facing(&robot.id, follow);
        }
    }
    fn combat_step(
        &mut self,
        actor: &mut Actor,
        position: Vec3,
        intent: &AttackIntent,
        ctx: &WorldContext<'_>,
    ) {
        let distance = position.distance(intent.goal);
        let in_reach = distance <= intent.reach;
        if actor.cooldown <= 0.0 {
            // A skipped tick can cross both contact and recovery. Resolve the
            // previous smack before replacing it, keeping the same cooldown.
            if intent.animation == MeleeAnimation::Smack {
                self.resolve_combat_contact(actor, position, intent, ctx, in_reach);
            }
            actor.swing = None;
        }
        let can_engage = actor.swing.is_none()
            && in_reach
            && self.combat_sight_clear(ctx, position, intent.goal);
        let pursuing = !can_engage && actor.swing.is_none();
        let destination = if !pursuing {
            position
        } else if matches!(
            intent.target,
            CombatTarget::HordeHost | CombatTarget::HordePeer(_)
        ) {
            super::horde::pursuit_goal(ctx, intent.goal)
        } else {
            intent.goal
        };
        // A nearby target behind a barrier still needs ordinary pursuit speed.
        let speed = if in_reach && pursuing {
            intent.speed
        } else {
            // Brake into reach instead of sliding at full speed into a swing.
            intent
                .speed
                .min(((distance - intent.reach).max(0.0) * 16.0).sqrt().max(0.35))
        };
        let _goal = self.ai.set_combat_navigation_goal(
            &actor.id,
            destination,
            speed.max(*NAVIGATION_OVERRIDE_SPEED_MPS.start()),
        );
        self.ai.set_combat_facing(&actor.id, intent.goal);
        if can_engage && actor.cooldown <= 0.0 {
            actor.cooldown = intent.interval;
            actor.swing = Some(Swing {
                interval: intent.interval,
                pending: true,
                target: intent.target.clone(),
            });
        }
        self.resolve_combat_contact(actor, position, intent, ctx, in_reach);
    }

    fn resolve_combat_contact(
        &mut self,
        actor: &mut Actor,
        position: Vec3,
        intent: &AttackIntent,
        ctx: &WorldContext<'_>,
        in_reach: bool,
    ) {
        let Some(swing) = actor.swing.as_mut() else {
            return;
        };
        let reached_marker = match intent.animation {
            MeleeAnimation::Smack => {
                swing_progress(actor.cooldown, swing.interval) >= SMACK_CONTACT
            }
            MeleeAnimation::Crowbar => actor.cooldown <= swing.interval * 0.68,
        };
        if !swing.pending || !reached_marker {
            return;
        }
        swing.pending = false;
        actor.contact_this_tick = true;
        // A single contact per swing, rechecked against the original target at contact time.
        if in_reach
            && swing.target == intent.target
            && self.combat_sight_clear(ctx, position, intent.goal)
        {
            let action = HealthAction::Damage { hp: intent.hp };
            match &intent.target {
                CombatTarget::Authored(target) => {
                    let _hit = self.dispatch_health(target, action);
                }
                CombatTarget::HordeHost => {
                    let _hit = self.dispatch_health(&HealthTarget::Player, action);
                }
                CombatTarget::HordePeer(id) => self.hit_horde_peer(*id, action),
            }
        }
    }
    fn combat_sight_clear(&self, ctx: &WorldContext<'_>, position: Vec3, goal: Vec3) -> bool {
        crate::engine::ai::perception::sight_clear_with_solids(
            ctx.index,
            ctx.walls,
            self.door_colliders(),
            &self.item_obstacles.all,
            Vec3::new(position.x, position.y + 1.0, position.z),
            Vec3::new(goal.x, goal.y + 1.0, goal.z),
            false,
        )
    }
    pub(super) fn encounter_pose(&self, id: &str, speed_mps: f32) -> Option<PoseCue> {
        let e = self.encounter.as_ref()?;
        if let Some(zombie) = e.zombies.iter().find(|z| z.id == id && !z.dead) {
            return Some(PoseCue::ZombieGait {
                speed_mps,
                swing_progress: zombie.smack_progress(),
                flinch_progress: self.zombie_flinch_progress(id),
            });
        }
        let robot = e.robots.iter().find(|a| a.id == id)?;
        self.companion_pose(robot, speed_mps)
    }

    pub(super) fn companion_pose(&self, robot: &Actor, speed_mps: f32) -> Option<PoseCue> {
        if robot.dead || !self.combat_has_hp(&robot.id) || self.npc_has_pistol(&robot.id) {
            return None;
        }
        let Some(swing) = robot.swing.as_ref() else {
            return Some(PoseCue::Gait {
                name: if speed_mps > 0.01 {
                    "crowbar_run"
                } else {
                    "crowbar_idle"
                }
                .into(),
                speed_mps,
            });
        };
        Some(PoseCue::Action {
            name: "crowbar_swing".into(),
            progress: swing_progress(robot.cooldown, swing.interval),
        })
    }

    pub(super) fn zombie_flinch_progress(&self, id: &str) -> Option<f32> {
        self.components
            .zombie_reactions
            .get(self.handle_of(id)?)?
            .progress(self.sim_time)
    }

    pub(super) fn note_zombie_damage(&mut self, handle: super::EntityHandle, alive: bool) {
        let Some(reaction) = self.components.zombie_reactions.get_mut(handle) else {
            return;
        };
        reaction.hit_at = alive.then_some(self.sim_time);
        // Crowbar damage can arrive after the world tick published its frame.
        // Update just this cue so the recoil can draw on that same frame.
        let Some(id) = self.names.id_of(handle).map(super::EntityId::as_str) else {
            return;
        };
        for frame in &mut self.entity_frames {
            if frame.instance_id == id
                && let Some(PoseCue::ZombieGait {
                    speed_mps: _,
                    swing_progress: _,
                    flinch_progress,
                }) = frame.cue.as_mut()
            {
                *flinch_progress = alive.then_some(0.0);
                break;
            }
        }
    }
    #[must_use]
    pub fn companion_tool_id(&self, index: u8) -> Option<&str> {
        if index == MAX_COMPANIONS {
            return self.horde_robot_id().filter(|id| !self.npc_has_pistol(id));
        }
        self.encounter
            .as_ref()?
            .robots
            .get(usize::from(index))
            .filter(|r| !r.dead && !self.npc_has_pistol(&r.id))
            .map(|r| r.id.as_str())
    }
    #[must_use]
    pub fn encounter_subtitle(&self) -> Option<&str> {
        let e = self.encounter.as_ref()?;
        e.failure
            .as_deref()
            .or_else(|| (e.announcement_seconds > 0.0).then_some("zombies incoming"))
    }

    #[must_use]
    pub fn encounter_snapshot(&self) -> serde_json::Value {
        self.encounter.as_ref().map_or(serde_json::Value::Null,|e|serde_json::json!({
            "started":e.started,"round":e.round,"failure":e.failure,"entities":self.store.len(),"components":self.components.len(),"bindings":self.bindings.len(),"live_spawns":self.live_spawns.len(),"ai_agents":self.ai.agents().len(),"dynamic_keys":self.dynamic_keys.len(),"zombies":e.zombies.iter().map(|z|serde_json::json!({
                "id":z.id,"dead":z.dead,"fast":z.fast,"targets_robot":z.target_robot.is_some(),"target_robot":z.target_robot,
                "swing_progress":z.smack_progress(),"contact_this_tick":z.contact_this_tick,"flinch_progress":self.zombie_flinch_progress(&z.id)
            })).collect::<Vec<_>>(),
            "robot":e.robots.first().map(|r|serde_json::json!({"id":r.id,"dead":r.dead,"swing_remaining":r.cooldown})),
            "robots":e.robots.iter().map(|r|serde_json::json!({"id":r.id,"dead":r.dead,"swing_remaining":r.cooldown})).collect::<Vec<_>>(),
            "zones":e.zones.iter().map(|z|serde_json::json!({"id":z.point,"spawned":z.spawned,"elapsed":z.elapsed})).collect::<Vec<_>>() }))
    }
}

impl Actor {
    pub(super) const fn new(id: String, fast: bool) -> Self {
        Self {
            id,
            dead: false,
            cooldown: 0.0,
            fast,
            target_robot: None,
            target_enemy: None,
            swing: None,
            contact_this_tick: false,
        }
    }

    pub(super) fn advance_cooldown(&mut self, delta: f32) {
        self.cooldown = (self.cooldown - delta).max(0.0);
        self.contact_this_tick = false;
    }

    pub(super) fn set_robot_target(&mut self, target: &CombatTarget) {
        self.target_robot = match target {
            CombatTarget::Authored(HealthTarget::Player)
            | CombatTarget::HordeHost
            | CombatTarget::HordePeer(_) => None,
            CombatTarget::Authored(HealthTarget::Entity { id }) => Some(id.clone()),
        };
    }

    pub(super) fn smack_progress(&self) -> Option<f32> {
        if self.dead {
            None
        } else if self.contact_this_tick {
            // Display the actual contact key on the tick that checks damage,
            // even when a coarse step would otherwise jump past that pose.
            Some(SMACK_CONTACT)
        } else {
            self.swing
                .as_ref()
                .map(|swing| swing_progress(self.cooldown, swing.interval))
        }
    }
}

#[cfg(test)]
#[path = "../tests/encounter.rs"]
mod tests;
