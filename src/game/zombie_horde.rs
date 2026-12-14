//! Runtime ownership of the installed and released boards for Horde windows.

use std::collections::BTreeMap;

use glam::Vec3;

use super::Game;
use crate::engine::{
    ai::AiState,
    collision::{WallAabb, ray_aabb_entry},
    entities::{
        EntityWorld,
        horde::{Buyer, Clearance, EntryBoards, Offer, PurchaseNotice, RoundStatus},
    },
    level::{
        LevelDef,
        zombie_horde::{self, BOARD_MODEL, MountedBoard, Reward},
    },
    physics::{ItemWorld, PICKUP_REACH, PlayerContext},
    props::PropAssets,
    render::{DrawableSize, MAX_CHARACTERS, RenderCamera, Renderer, Vertex},
    spatial::Aabb,
};

#[cfg(test)]
#[path = "tests/horde_barricades.rs"]
mod tests;

pub(crate) fn validate_character_capacity(level: &LevelDef, placed: usize) -> Result<(), String> {
    validate_character_slots(level, placed, 0)
}

pub(super) fn validate_lan_character_capacity(
    level: &LevelDef,
    placed: usize,
) -> Result<(), String> {
    if level.doors.len() > super::multiplayer::scene::MAX_SCENE_DOORS
        && level.doors.iter().any(|door| door.horde_price.is_some())
    {
        return Err("Too many doors to share this Horde level on LAN".into());
    }
    validate_character_slots(level, placed, 1)
}

/// LAN admission checks the minimum viable pair. A four-player host also
/// needs room for both later arrivals before advertising an open lobby.
pub(super) fn validate_horde_host(level: &LevelDef, placed: usize) -> Result<(), String> {
    validate_lan_character_capacity(level, placed)?;
    validate_character_slots(level, placed, 3)
}

fn validate_character_slots(level: &LevelDef, placed: usize, guests: usize) -> Result<(), String> {
    if !zombie_horde::enabled(level) {
        return Ok(());
    }
    // The player and companion can both stay alive between waves.
    let robot = zombie_horde::robot_rewards(level);
    let reserved = 2_usize
        .saturating_add(usize::from(robot))
        .saturating_add(guests);
    let max_placed = MAX_CHARACTERS.saturating_sub(reserved);
    if placed > max_placed {
        let players = match guests {
            0 => "the player",
            1 => "both LAN players",
            _ => "four LAN players",
        };
        let additional = if robot { " and one friendly robot" } else { "" };
        return Err(format!(
            "Zombie Horde needs character slots for {players}, at least one zombie{additional}. Reduce animated placements from {placed} to {max_placed} or fewer."
        ));
    }
    Ok(())
}

pub(crate) const fn admits_horde_character(renderer: &Renderer, reserved_slots: usize) -> bool {
    renderer.character_count().saturating_add(reserved_slots) < MAX_CHARACTERS
}

/// Authored mount identity and geometry. `ItemWorld` owns each persistent body
/// and is the source of truth for whether it is still installed.
#[derive(Default)]
pub struct Barricades {
    entries: BTreeMap<String, Vec<MountedBoard>>,
}

impl Barricades {
    pub(crate) fn prepare(
        level: &LevelDef,
        catalog: &crate::engine::assets::AssetCatalog,
        assets: &mut PropAssets,
        world: &mut ItemWorld,
    ) -> Result<Self, String> {
        Ok(Self {
            entries: zombie_horde::mount_boards(level, catalog, assets, world)?,
        })
    }

    pub(crate) fn install_visuals(&self, renderer: &mut Renderer) -> Result<(), String> {
        renderer
            .spawn_runtime_model_instances(
                BOARD_MODEL,
                self.boards().map(|board| {
                    let pose = board.pose();
                    (
                        board.key,
                        pose.position.to_array(),
                        pose.rotation.to_array(),
                        board.installed_pose.scale,
                    )
                }),
            )
            .map_err(|key| format!("Renderer refused Zombie Horde barricade board {key}"))
    }

    /// Every installed slot guards its entry, even above the crouched sweep.
    /// Loose planks remain ordinary physics items until reinstalled.
    #[must_use]
    pub(crate) fn clearance(&self, world: &ItemWorld, entry: &str) -> Clearance {
        let Some(boards) = self.entries.get(entry) else {
            return Clearance::UnknownEntry;
        };
        for (slot, board) in boards.iter().enumerate() {
            if world.mounted_item_installed(board.key) {
                return Clearance::Blocked { slot };
            }
        }
        Clearance::Clear
    }

    /// Loosens one installed board from its original window/slot. On success
    /// the same keyed body and visual become a normal carryable prop. A blocked
    /// release or repeated call leaves ownership and pose unchanged.
    pub fn release(&self, world: &mut ItemWorld, entry: &str, slot: usize) -> Option<u64> {
        let board = self.entries.get(entry)?.get(slot)?;
        world
            .release_mounted_item(board.key, board.release_velocity())
            .then_some(board.key)
    }

    fn repair_target(
        &self,
        world: &ItemWorld,
        entities: &EntityWorld,
        player: PlayerContext,
    ) -> Option<RepairTarget> {
        if !player.active || !player.feet.is_finite() {
            return None;
        }
        let key = world.held_mounted_item()?;
        let (entry, board) = self.entries.iter().find_map(|(entry, boards)| {
            boards
                .iter()
                .find(|board| board.key == key)
                .map(|board| (entry, board))
        })?;
        let view = player.view.try_normalize()?;
        let bounds = board.installed_pose.bounds();
        let distance = ray_aabb_entry(player.eye, view, bounds.min, bounds.max)
            .filter(|&distance| distance.is_finite() && distance <= PICKUP_REACH)?;
        if !world.mount_visible(key, player.eye, view, distance) {
            return None;
        }
        let state = if !board.on_interior_side(player.eye) || !board.on_interior_side(player.feet) {
            RepairState::Outside
        } else if entities.committed_horde_clamber_conflicts(entry, bounds) {
            RepairState::Clamber
        } else if humanoid_overlaps_mount(entities, bounds)
            || !world.held_mount_clear(key, player.eye, view, distance)
        {
            RepairState::Obstructed
        } else {
            RepairState::Ready
        };
        Some(RepairTarget {
            key,
            distance,
            bounds,
            state,
        })
    }

    fn repair(
        &self,
        world: &mut ItemWorld,
        entities: &EntityWorld,
        player: PlayerContext,
        key: u64,
    ) -> bool {
        self.repair_target(world, entities, player)
            .is_some_and(|target| target.key == key && target.state == RepairState::Ready)
            && world.remount_held_item(key)
    }

    pub(crate) fn reset(
        &self,
        world: &mut ItemWorld,
        renderer: &mut Renderer,
    ) -> Result<(), String> {
        world.reset_mounted_items()?;
        for board in self.boards() {
            let pose = board.pose();
            renderer.publish_physics_prop_pose(
                board.key,
                pose.position.to_array(),
                pose.rotation.to_array(),
            );
        }
        Ok(())
    }

    pub(crate) fn has_boards(&self) -> bool {
        self.boards().next().is_some()
    }

    pub(crate) fn board_keys(&self) -> impl Iterator<Item = u64> + '_ {
        self.boards().map(|board| board.key)
    }

    fn boards(&self) -> impl Iterator<Item = &MountedBoard> {
        self.entries.values().flatten()
    }
}

fn humanoid_overlaps_mount(entities: &EntityWorld, bounds: Aabb) -> bool {
    let [min_x, min_y, min_z] = bounds.min;
    let [max_x, max_y, max_z] = bounds.max;
    let board = WallAabb {
        min_x,
        min_y,
        min_z,
        max_x,
        max_y,
        max_z,
        step_up: 0.0,
    };
    entities.ai().agents().iter().any(|agent| {
        let feet = agent.position;
        !agent.caught
            && !matches!(agent.state, AiState::Hidden)
            && board.blocks_body(feet.y, agent.profile.height)
            && board.overlaps_disc(feet.x, feet.z, agent.profile.radius)
            && entities
                .health_for_handle(agent.handle)
                .is_none_or(|health| !health.is_dead())
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RepairState {
    Ready,
    Outside,
    Obstructed,
    Clamber,
}

#[derive(Clone, Copy)]
pub(crate) struct RepairTarget {
    pub(crate) key: u64,
    pub(super) distance: f32,
    bounds: Aabb,
    state: RepairState,
}

impl RepairTarget {
    pub(crate) fn snapshot(self) -> serde_json::Value {
        let status = match self.state {
            RepairState::Ready => "ready",
            RepairState::Outside => "outside",
            RepairState::Obstructed => "obstructed",
            RepairState::Clamber => "clamber",
        };
        serde_json::json!({"kind":"board_repair", "key":self.key.to_string(), "status":status})
    }

    pub(crate) fn append_outline(
        self,
        vertices: &mut Vec<Vertex>,
        camera: &RenderCamera,
        drawable: DrawableSize,
    ) {
        if self.state == RepairState::Ready {
            super::world_labels::append_authoring_box(
                vertices,
                self.bounds.min,
                self.bounds.max,
                true,
                camera,
                drawable,
            );
        }
    }

    pub(crate) fn prompt(self, key_binding: &str) -> String {
        match self.state {
            RepairState::Ready => format!("{key_binding}  Reinstall board"),
            RepairState::Outside => "Repair the window from inside".into(),
            RepairState::Obstructed => "Clear space at the board slot".into(),
            RepairState::Clamber => "Wait for the zombie to cross".into(),
        }
    }
}

pub(super) fn round_label(round: RoundStatus, points: u32) -> String {
    if round.defeated == round.total && !round.stalled {
        return format!(
            "ROUND {} CLEAR | INTERMISSION | {points} POINTS",
            round.number
        );
    }
    let state = if round.stalled { " | STALLED" } else { "" };
    format!(
        "ROUND {} | {}/{} DEFEATED{state} | {points} POINTS",
        round.number, round.defeated, round.total
    )
}

impl Game {
    pub(crate) const fn sync_horde_character_slot(&mut self, renderer: &Renderer, reserved: usize) {
        self.world
            .set_horde_character_slot(admits_horde_character(renderer, reserved));
    }

    pub(crate) fn horde_status_label(&self) -> Option<String> {
        let round = self.world.horde_round()?;
        let points = self.world.horde_player_points()?;
        Some(round_label(round, points))
    }

    pub(crate) fn horde_purchase_message(&self) -> Option<&'static str> {
        self.world
            .horde_purchase_notice()
            .map(PurchaseNotice::message)
    }

    pub(crate) fn prepare_horde_robot_render(&mut self, entity: u64) -> bool {
        if !self.world.is_horde_reward_robot(entity) {
            return false;
        }
        let _retired = self.world.retire_horde_robot_for_replacement();
        true
    }

    pub(super) fn append_horde_hud(&self, vertices: &mut Vec<Vertex>) {
        if let Some(status) = self.horde_status_label() {
            super::ui::draw_text(vertices, &status, 12.0, 12.0, 0.85, [1.0; 3]);
        }
        if let Some(message) = self.horde_purchase_message() {
            super::ui::draw_text(vertices, message, 12.0, 25.0, 0.85, [1.0; 3]);
        }
    }

    /// Handles only the native aiming path's selected switch. Other world
    /// interactions continue through the authored event dispatcher.
    pub(crate) fn try_horde_purchase(&mut self, index: usize) -> bool {
        let Some(switch) = self.world.horde_reward_at(index) else {
            return false;
        };
        if self.player_is_dead() || self.noclip_enabled() {
            return true;
        }
        let player = self.physical_player_context();
        self.buy_horde_reward(Buyer::Player, switch, player.feet, player.yaw);
        true
    }

    pub(super) fn try_horde_peer_purchase(&mut self, switch: Offer, feet: Vec3, yaw: f32) {
        self.buy_horde_reward(Buyer::Peer, switch, feet, yaw);
    }

    fn buy_horde_reward(&mut self, buyer: Buyer, offer: Offer, feet: Vec3, yaw: f32) {
        let switch = match offer {
            Offer::Door(index) => return self.world.buy_horde_door(buyer, index, feet),
            Offer::Switch(switch) => switch,
        };
        let purchase = self
            .world
            .horde_purchase_balance_for(buyer, switch)
            .and_then(|balance| {
                match (buyer, switch.reward) {
                    (Buyer::Player, Reward::Ammo) => self.buy_horde_ammo()?,
                    (Buyer::Player, Reward::Healing) => self.buy_horde_healing()?,
                    (Buyer::Peer, Reward::Ammo) => self.world.buy_horde_peer_ammo()?,
                    (Buyer::Peer, Reward::Healing) => self.world.buy_horde_peer_healing()?,
                    (_, Reward::Robot) => {
                        let (position, facing) = self
                            .horde_robot_spawn(feet, yaw)
                            .ok_or(PurchaseNotice::RobotUnavailable)?;
                        self.world
                            .stage_horde_robot_for(buyer, position, facing, switch.price)?;
                        return Ok(None);
                    }
                }
                Ok(Some(balance))
            });
        match purchase {
            Ok(Some(balance)) => self.world.finish_horde_purchase_for(
                buyer,
                PurchaseNotice::Bought(switch.reward),
                Some(balance),
            ),
            Ok(None) => {} // The spawn command will confirm or roll back the purchase.
            Err(notice) => self.world.finish_horde_purchase_for(buyer, notice, None),
        }
    }

    fn buy_horde_ammo(&mut self) -> Result<(), PurchaseNotice> {
        use crate::engine::rules::pistol::AmmoMode;
        self.reconcile_tools();
        if !self.world.tool_settings().pistol || self.tools.pistol.readout().mode != AmmoMode::Off {
            return Err(PurchaseNotice::AmmoUnavailable);
        }
        self.tools
            .pistol
            .supply_reserve(self.world.horde_reserve_limit())
            .then_some(())
            .ok_or(PurchaseNotice::AmmoFull)
    }

    fn buy_horde_healing(&mut self) -> Result<(), PurchaseNotice> {
        use crate::engine::health::{HealthAction, HealthTarget};
        let previous = self.player_health().current_hp();
        let missing = self.player_health().max_hp().saturating_sub(previous);
        if missing == 0 {
            return Err(PurchaseNotice::HealthFull);
        }
        self.apply_health_action(&HealthTarget::Player, HealthAction::Heal { hp: missing })
            .map_err(|_error| PurchaseNotice::HealingUnavailable)?;
        (self.player_health().current_hp() > previous)
            .then_some(())
            .ok_or(PurchaseNotice::HealingUnavailable)
    }

    fn horde_robot_spawn(&self, feet: Vec3, yaw: f32) -> Option<(Vec3, f32)> {
        use crate::engine::nav::{NavAgentProfile, reference_class};
        let navigation = self.navigation()?;
        let class = navigation.class_index(&reference_class())?;
        let doors = self.world.doors();
        let profile = NavAgentProfile::reference();
        let local_feet = self.physical_player_context().feet;
        let (sin, cos) = yaw.sin_cos();
        [
            Vec3::new(cos, 0.0, sin),
            Vec3::new(-cos, 0.0, -sin),
            Vec3::new(-sin, 0.0, cos),
            Vec3::new(sin, 0.0, -cos),
        ]
        .into_iter()
        .find_map(|direction| {
            let desired = direction.mul_add(Vec3::splat(1.3), feet);
            let spot = navigation
                .nearest(class, desired, 0.3, 0.0, doors, false)?
                .position;
            (spot.distance_squared(feet) >= 0.81
                && spot.distance_squared(local_feet) >= 0.81
                && navigation.segment_clear(class, feet, spot, doors, false)
                && self.body_fits_for(spot, profile.height, profile.radius)
                && self.world.horde_robot_space_clear(spot))
            .then_some((spot, yaw.to_degrees()))
        })
    }

    pub(crate) fn reset_horde_physics(
        &self,
        world: &mut ItemWorld,
        renderer: &mut Renderer,
    ) -> Result<(), String> {
        let retired = world.restore_authored_layout()?;
        let _removed = renderer.despawn_runtime_models(&retired);
        world.for_each_pose(|key, pose| {
            let _shown = renderer.set_runtime_model_visible(key, true);
            renderer.publish_physics_prop_pose(
                key,
                pose.position.to_array(),
                pose.rotation.to_array(),
            );
        });
        world.sync_context(self.physical_player_context(), self.door_colliders());
        Ok(())
    }

    pub(super) fn board_repair_target(&self, world: &ItemWorld) -> Option<RepairTarget> {
        self.barricades
            .repair_target(world, self.entities(), self.physical_player_context())
    }

    pub(crate) fn repair_carried_board(&self, world: &mut ItemWorld, key: u64) -> bool {
        let player = self.physical_player_context();
        world.sync_context(player, self.door_colliders());
        self.barricades.repair(world, self.entities(), player, key)
    }
}

pub(super) struct LiveEntryBoards<'a> {
    pub barricades: &'a Barricades,
    pub items: &'a mut ItemWorld,
}

impl EntryBoards for LiveEntryBoards<'_> {
    fn clearance(&self, entry: &str) -> Clearance {
        self.barricades.clearance(self.items, entry)
    }

    fn release(&mut self, entry: &str, slot: usize) -> Option<u64> {
        self.barricades.release(self.items, entry, slot)
    }
}
