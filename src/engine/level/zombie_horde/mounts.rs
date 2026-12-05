//! Shared rigid-body preparation for compiler admission and live levels.

use std::collections::BTreeMap;

use glam::Vec3;

use super::{
    BoardPose, ExteriorSide, LevelDef, LevelSurfaces, WallAxis, boards::board_model_bounds,
};
use crate::engine::{
    assets::AssetCatalog,
    package::collision::CompiledCollision,
    physics::{BodyMotion, ItemPose, ItemWorld, PhysicsDef},
    props::PropAssets,
};

// Distinct from authored prop, fragment, console and equipment key ranges.
const BOARD_KEY_BASE: u64 = 0xb000_0000_0000_0000;
const RELEASE_SPEED: f32 = 0.65;

#[derive(Clone, Copy)]
pub struct MountedBoard {
    pub key: u64,
    pub installed_pose: BoardPose,
    pub inward: Vec3,
}

impl MountedBoard {
    #[must_use]
    pub fn pose(self) -> ItemPose {
        ItemPose {
            position: Vec3::from_array(self.installed_pose.position),
            rotation: self.installed_pose.rotation(),
        }
    }

    #[must_use]
    pub fn release_velocity(self) -> Vec3 {
        Vec3::from_array(self.inward.to_array().map(|axis| axis * RELEASE_SPEED))
    }

    #[must_use]
    pub fn on_interior_side(self, position: Vec3) -> bool {
        let [x, y, z] = self.installed_pose.position;
        self.inward
            .dot(Vec3::new(position.x - x, position.y - y, position.z - z))
            > 0.0
    }
}

/// Installs the authored mounts into a private, preconfigured physics world.
///
/// # Errors
/// Rejects missing geometry, incompatible installed assets or blocked mounts.
pub fn mount_boards(
    level: &LevelDef,
    catalog: &AssetCatalog,
    assets: &mut PropAssets,
    world: &mut ItemWorld,
) -> Result<BTreeMap<String, Vec<MountedBoard>>, String> {
    if !super::enabled(level) {
        return Ok(BTreeMap::new());
    }
    let model_bounds = super::has_boards(level)
        .then(|| board_model_bounds(assets, catalog))
        .transpose()?;
    let surfaces = LevelSurfaces::new(level);
    let mut next_key = BOARD_KEY_BASE;
    let loose = PhysicsDef {
        motion: BodyMotion::Dynamic,
        mass_kg: 2.0,
        pickup: true,
        ..PhysicsDef::default()
    };
    let mut entries = BTreeMap::new();
    for (wall, opening, entry) in super::entries(level) {
        let mut boards = Vec::new();
        if !entry.boards.is_empty() {
            let bounds = model_bounds.ok_or("Zombie Horde board model bounds are missing")?;
            let slice = surfaces
                .wall_openings_at_centres(wall)
                .find_map(|(cutout, slice)| std::ptr::eq(cutout, opening).then_some(slice))
                .ok_or_else(|| {
                    format!("Zombie Horde entry '{}' has no board aperture", entry.id)
                })?;
            let sign = match entry.exterior {
                ExteriorSide::Min => 1.0,
                ExteriorSide::Max => -1.0,
            };
            let inward = match wall.axis() {
                WallAxis::X => Vec3::new(0.0, 0.0, sign),
                WallAxis::Z => Vec3::new(sign, 0.0, 0.0),
            };
            for installed_pose in entry.board_poses(wall, opening, slice) {
                crate::engine::resources::checkpoint()?;
                let board = MountedBoard {
                    key: next_key,
                    installed_pose,
                    inward,
                };
                world
                    .spawn_mounted_item(
                        board.key,
                        &loose,
                        bounds,
                        board.pose(),
                        installed_pose.scale,
                    )
                    .and_then(|()| world.validate_installed_mount(board.key))
                    .map_err(|error| format!("Zombie Horde entry '{}' board: {error}", entry.id))?;
                next_key = next_key.saturating_add(1);
                boards.push(board);
            }
        }
        let _previous = entries.insert(entry.id.clone(), boards);
    }
    Ok(entries)
}

/// Checks the same mounted geometry used by the native test and game.
///
/// # Errors
/// Rejects walls, fixed props or other immutable collision overlapping a board.
pub fn validate_board_mounts(
    level: &LevelDef,
    collision: &CompiledCollision,
    catalog: &AssetCatalog,
    assets: &mut PropAssets,
) -> Result<(), String> {
    let mut world = ItemWorld::from_level(level, &collision.walls);
    world.install_level_fixed_props(level, &LevelSurfaces::new(level), catalog, assets)?;
    drop(mount_boards(level, catalog, assets, &mut world)?);
    Ok(())
}
