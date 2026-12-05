//! Runtime ownership of the installed and released boards for Horde windows.

use std::collections::BTreeMap;

use super::Game;
use crate::engine::{
    ai::AiState,
    collision::{WallAabb, ray_aabb_entry},
    entities::{
        EntityWorld,
        horde::{Clearance, EntryBoards},
    },
    level::{
        LevelDef,
        zombie_horde::{self, BOARD_MODEL, MountedBoard, Passage},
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
    // The local player's model occupies a runtime slot even in first person.
    let max_placed = MAX_CHARACTERS.saturating_sub(2);
    if zombie_horde::enabled(level) && placed > max_placed {
        return Err(format!(
            "Zombie Horde needs character slots for the player and at least one zombie. Reduce animated placements from {placed} to {max_placed} or fewer."
        ));
    }
    Ok(())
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

    /// Checks the installed slots in sill-to-head order for an approved passage
    /// belonging to the specified window. Loose boards are ordinary live items.
    #[must_use]
    pub(crate) fn clearance(&self, world: &ItemWorld, entry: &str, passage: Passage) -> Clearance {
        let Some(boards) = self.entries.get(entry) else {
            return Clearance::UnknownEntry;
        };
        for (slot, board) in boards.iter().enumerate() {
            if world.mounted_item_installed(board.key)
                && passage.hits_board(board.installed_pose.bounds())
            {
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
        let board = self.boards().find(|board| board.key == key)?;
        let view = player.view.try_normalize()?;
        let bounds = board.installed_pose.bounds();
        let distance = ray_aabb_entry(player.eye, view, bounds.min, bounds.max)
            .filter(|&distance| distance.is_finite() && distance <= PICKUP_REACH)?;
        if !world.mount_visible(key, player.eye, view, distance) {
            return None;
        }
        let state = if !board.on_interior_side(player.eye) || !board.on_interior_side(player.feet) {
            RepairState::Outside
        } else if entities.committed_horde_clamber_conflicts(bounds) {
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

impl Game {
    pub(crate) const fn sync_horde_character_slot(&mut self, renderer: &Renderer) {
        self.world
            .set_horde_character_slot(renderer.character_count() < MAX_CHARACTERS);
    }

    pub(crate) fn horde_status_label(&self) -> Option<String> {
        let round = self.world.horde_round()?;
        let state = if round.stalled { " | STALLED" } else { "" };
        Some(format!(
            "ROUND {} | {}/{} DEFEATED{state}",
            round.number, round.defeated, round.total
        ))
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
    fn clearance(&self, entry: &str, passage: Passage) -> Clearance {
        self.barricades.clearance(self.items, entry, passage)
    }

    fn release(&mut self, entry: &str, slot: usize) -> Option<u64> {
        self.barricades.release(self.items, entry, slot)
    }
}
