//! Personal purchase state and companion lifetime inside the Horde run.

use super::{
    Actor, EntityHandle, EntityWorld, Horde, Phase, WorldCommand, WorldContext, bodies_clear,
};
use crate::engine::{
    ai::AiDef,
    entities::spawn::{SpawnPointDef, SpawnTemplateDef},
    health::HealthAction,
    level::{
        ComponentDef,
        zombie_horde::{ROBOT_TEXTURE, Reward, RewardSwitch, ZOMBIE_MODEL},
    },
    nav::NavAgentProfile,
};
use glam::Vec3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PurchaseNotice {
    Bought(Reward),
    InsufficientPoints,
    AmmoFull,
    AmmoUnavailable,
    HealthFull,
    HealingUnavailable,
    RobotAlreadyActive,
    RobotUnavailable,
}

impl PurchaseNotice {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::Bought(Reward::Ammo) => "Ammo reserve refilled",
            Self::Bought(Reward::Healing) => "Health restored",
            Self::Bought(Reward::Robot) => "Friendly robot deployed",
            Self::InsufficientPoints => "Not enough points",
            Self::AmmoFull => "Ammo reserve is full",
            Self::AmmoUnavailable => "Ammo unavailable",
            Self::HealthFull => "Health is full",
            Self::HealingUnavailable => "Healing unavailable",
            Self::RobotAlreadyActive => "Your robot is already active",
            Self::RobotUnavailable => "Robot spawn unavailable",
        }
    }
}

pub(super) struct Robot {
    pub(super) actor: Actor,
    pub(super) handle: EntityHandle,
    buyer: Buyer,
}

pub(super) struct PendingRobot {
    robot: Robot,
    price: u16,
    buyer: Buyer,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Buyer {
    Player,
    Peer,
}

impl Robot {
    pub(super) fn target(&self, world: &EntityWorld) -> Option<(&str, Vec3)> {
        if !world.combat_has_hp(&self.actor.id) {
            return None;
        }
        Some((
            self.actor.id.as_str(),
            world.combat_position(&self.actor.id)?,
        ))
    }
}

impl EntityWorld {
    pub(crate) fn horde_purchase_balance_for(
        &self,
        buyer: Buyer,
        switch: RewardSwitch,
    ) -> Result<u32, PurchaseNotice> {
        let horde = self
            .horde
            .as_ref()
            .ok_or(PurchaseNotice::InsufficientPoints)?;
        if horde.pending_robot.is_some() {
            return Err(PurchaseNotice::RobotUnavailable);
        }
        if switch.reward == Reward::Robot
            && horde
                .robot
                .as_ref()
                .is_some_and(|robot| self.combat_has_hp(&robot.actor.id))
        {
            return Err(PurchaseNotice::RobotAlreadyActive);
        }
        self.horde_balance(buyer)
            .ok_or(PurchaseNotice::InsufficientPoints)?
            .checked_sub(u32::from(switch.price))
            .ok_or(PurchaseNotice::InsufficientPoints)
    }

    fn horde_balance(&self, buyer: Buyer) -> Option<u32> {
        match buyer {
            Buyer::Player => self.horde_player_points(),
            Buyer::Peer => self.horde_peer.as_ref().map(|peer| peer.points),
        }
    }

    pub(crate) const fn finish_horde_purchase_for(
        &mut self,
        buyer: Buyer,
        notice: PurchaseNotice,
        remaining: Option<u32>,
    ) {
        match buyer {
            Buyer::Player => {
                if let Some(horde) = &mut self.horde {
                    if let Some(balance) = remaining {
                        horde.player_points = balance;
                    }
                    horde.purchase_notice = Some((notice, 2.5));
                }
            }
            Buyer::Peer => {
                if let Some(peer) = &mut self.horde_peer {
                    if let Some(balance) = remaining {
                        peer.points = balance;
                    }
                    peer.notice = Some((notice, 2.5));
                }
            }
        }
    }

    pub(crate) fn buy_horde_peer_ammo(&mut self) -> Result<(), PurchaseNotice> {
        if !self.tool_settings().pistol {
            return Err(PurchaseNotice::AmmoUnavailable);
        }
        let peer = self
            .horde_peer
            .as_mut()
            .ok_or(PurchaseNotice::AmmoUnavailable)?;
        peer.pistol
            .refill_starter_reserve()
            .then_some(())
            .ok_or(PurchaseNotice::AmmoFull)
    }

    pub(crate) fn buy_horde_peer_healing(&mut self) -> Result<(), PurchaseNotice> {
        let peer = self
            .horde_peer
            .as_mut()
            .ok_or(PurchaseNotice::HealingUnavailable)?;
        let missing = peer
            .health
            .max_hp()
            .saturating_sub(peer.health.current_hp());
        if missing == 0 {
            return Err(PurchaseNotice::HealthFull);
        }
        peer.health
            .apply(HealthAction::Heal { hp: missing }, &self.health_settings)
            .map_err(|_error| PurchaseNotice::HealingUnavailable)?
            .map(|_| ())
            .ok_or(PurchaseNotice::HealingUnavailable)
    }

    pub(crate) fn horde_purchase_notice(&self) -> Option<PurchaseNotice> {
        self.horde
            .as_ref()?
            .purchase_notice
            .map(|(notice, _)| notice)
    }

    pub(crate) fn horde_robot_space_clear(&self, position: Vec3) -> bool {
        let profile = NavAgentProfile::reference();
        bodies_clear(&self.ai.target_snapshot(), None, position, position)
            && !self.item_obstacles.locomotion.iter().any(|item| {
                item.blocks_body(position.y, profile.height)
                    && item.overlaps_disc(position.x, position.z, profile.radius)
            })
    }

    pub(crate) fn stage_horde_robot_for(
        &mut self,
        buyer: Buyer,
        position: Vec3,
        yaw_degrees: f32,
        price: u16,
    ) -> Result<(), PurchaseNotice> {
        let _balance = self.horde_purchase_balance_for(
            buyer,
            RewardSwitch {
                reward: Reward::Robot,
                price,
            },
        )?;
        if !position.is_finite() || !yaw_degrees.is_finite() {
            return Err(PurchaseNotice::RobotUnavailable);
        }
        let serial = self.next_dynamic_key;
        let id = (0..=self.store.len())
            .map(|suffix| format!("horde:robot:{serial}:{suffix}"))
            .find(|id| !self.names.contains(id))
            .ok_or(PurchaseNotice::RobotUnavailable)?;
        let template = robot_template();
        let point = SpawnPointDef {
            id: String::new(),
            zone: None,
            x: position.x,
            y: Some(position.y),
            z: position.z,
            yaw_degrees,
            template: String::new(),
            group: None,
            bindings: Vec::new(),
        };
        let handle = self
            .spawn_from_template(&point, &template, None, Some(&id), 0)
            .map_err(|error| {
                crate::engine::logging::warn(format_args!("Horde robot spawn refused: {error:?}"));
                PurchaseNotice::RobotUnavailable
            })?;
        if let Some(horde) = &mut self.horde {
            horde.pending_robot = Some(PendingRobot {
                robot: Robot {
                    actor: Actor::new(id, false),
                    handle,
                    buyer,
                },
                price,
                buyer,
            });
        }
        Ok(())
    }

    pub(crate) fn is_horde_reward_robot(&self, entity: u64) -> bool {
        let Some(pending) = self
            .horde
            .as_ref()
            .and_then(|horde| horde.pending_robot.as_ref())
        else {
            return false;
        };
        self.handle_for_dynamic_key(entity) == Some(pending.robot.handle)
    }

    /// Remove the previous corpse when the renderer receives the replacement
    /// command, after any earlier transition in that command batch.
    pub(crate) fn retire_horde_robot_for_replacement(&mut self) -> Option<(u64, String)> {
        let horde = self.horde.as_mut()?;
        let _pending = horde.pending_robot.as_ref()?;
        let previous = horde.robot.take()?;
        let render_key = self.dynamic_key(previous.handle);
        let _removed = self.despawn_handle(previous.handle);
        render_key.map(|key| (key, previous.actor.id))
    }

    pub(crate) fn finish_horde_robot_spawn(&mut self, entity: u64, admitted: bool) -> bool {
        if !self.is_horde_reward_robot(entity) {
            return false;
        }
        let Some(horde) = &mut self.horde else {
            return false;
        };
        let Some(pending) = horde.pending_robot.take() else {
            return false;
        };
        let clear = horde.robot.is_none();
        let remaining = self
            .horde_balance(pending.buyer)
            .and_then(|balance| balance.checked_sub(u32::from(pending.price)));
        if let Some(balance) = remaining.filter(|_| admitted && clear)
            && let Some(world_horde) = &mut self.horde
        {
            world_horde.robot = Some(pending.robot);
            self.finish_horde_purchase_for(
                pending.buyer,
                PurchaseNotice::Bought(Reward::Robot),
                Some(balance),
            );
        } else {
            let _removed = self.despawn_handle(pending.robot.handle);
            self.finish_horde_purchase_for(pending.buyer, PurchaseNotice::RobotUnavailable, None);
        }
        true
    }

    pub(in crate::engine::entities) fn horde_robot_id(&self) -> Option<&str> {
        let robot = self.horde.as_ref()?.robot.as_ref()?;
        self.combat_has_hp(&robot.actor.id)
            .then_some(robot.actor.id.as_str())
    }
}

impl Horde {
    pub(super) fn cancel_unconfirmed_robot(&mut self, world: &mut EntityWorld) {
        let Some(pending) = self.pending_robot.take() else {
            return;
        };
        // Both native loops process the spawn before the next simulation tick.
        // A command left pending here was interrupted, for example by map travel.
        if let Some(key) = world.dynamic_key(pending.robot.handle) {
            world.commands.retain(|command| {
                !matches!(command, WorldCommand::SpawnDynamic { entity, model: _, character_texture: _, position: _, yaw_degrees: _, scale: _ } if *entity == key)
            });
        }
        let _removed = world.despawn_handle(pending.robot.handle);
        match pending.buyer {
            Buyer::Player => self.purchase_notice = Some((PurchaseNotice::RobotUnavailable, 2.5)),
            Buyer::Peer => {
                world.finish_horde_purchase_for(
                    Buyer::Peer,
                    PurchaseNotice::RobotUnavailable,
                    None,
                );
            }
        }
    }

    pub(super) fn tick_purchase_notice(&mut self, seconds: f32) {
        expire_notice(&mut self.purchase_notice, seconds);
    }

    pub(super) fn advance_robot(&mut self, world: &mut EntityWorld, ctx: &WorldContext<'_>) {
        let Some(robot) = &mut self.robot else {
            return;
        };
        if world.combat_alive(&mut robot.actor, ctx.delta_seconds) {
            let inside = self
                .zombies
                .iter()
                .filter(|zombie| matches!(zombie.phase, Phase::Pursuit))
                .map(|zombie| &zombie.actor);
            let follow = match robot.buyer {
                Buyer::Player => ctx.feet,
                Buyer::Peer => world
                    .horde_peer
                    .as_ref()
                    .and_then(|peer| peer.feet)
                    .unwrap_or(ctx.feet),
            };
            world.advance_companion(&mut robot.actor, inside, ctx, follow);
        }
    }
}

pub(super) fn expire_notice(notice: &mut Option<(PurchaseNotice, f32)>, seconds: f32) {
    if let Some((_, remaining)) = notice {
        *remaining -= seconds;
        if *remaining <= 0.0 {
            *notice = None;
        }
    }
}

fn robot_template() -> SpawnTemplateDef {
    const ROBOT_HP: u16 = 12;
    const WALK_MPS: f32 = 2.25;
    let profile = NavAgentProfile::reference();
    SpawnTemplateDef {
        id: String::new(),
        model: ZOMBIE_MODEL.into(),
        character_texture: Some(ROBOT_TEXTURE.into()),
        scale: 1.0,
        shadow_only: false,
        lifetime_seconds: None,
        components: vec![
            ComponentDef::Ai(Box::new(AiDef {
                sight_range: 0.0,
                hearing_range: 0.0,
                walk_speed: WALK_MPS,
                run_speed: 4.5,
                ..AiDef::default()
            })),
            ComponentDef::NavAgent {
                radius: profile.radius,
                height: profile.height,
                max_slope: profile.max_slope,
                step_height: profile.step_height,
                speed_mps: WALK_MPS,
            },
            ComponentDef::Health {
                max_hp: ROBOT_HP,
                starting_hp: ROBOT_HP,
                immortal: false,
            },
        ],
        bindings: Vec::new(),
    }
}
