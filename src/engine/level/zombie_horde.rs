//! Map-owned exterior spawns and designated window cutouts with barricades.
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{
    LevelDef, LevelSurfaces, MAX_LEVEL_PHYSICS_PROPS, PropDef, WallAxis, WallDef, WallOpeningDef,
    WallSlice,
};
use crate::engine::entities::spawn::MAX_LEVEL_SPAWN_POINTS;

mod boards;
mod mounts;
mod routing;
mod traversal;
pub use boards::{BOARD_MODEL, BOARD_MODEL_PATH, BoardPose, BoardSlot, MAX_SLOTS_PER_WINDOW};
pub use routing::{SpawnRoute, player_barriers, resolve_routes, validate_navigation_bytes};
pub use traversal::Passage;

pub const ZOMBIE_MODEL: &str = "mannequin";
pub const ZOMBIE_MODEL_PATH: &str = "entities/mannequin/model/mannequin.glb";
pub const ZOMBIE_TEXTURE: &str = "core:mannequin_skin_zombie";
pub const ZOMBIE_TEXTURE_PATH: &str = "entities/mannequin/textures/zombie-skin.webp";
pub const ROBOT_TEXTURE: &str = "core:mannequin_skin_robot";
const ROBOT_TEXTURE_PATH: &str = "entities/mannequin/textures/robot-skin.webp";
pub const CLAMBER_CLIP: &str = "zombie_window_clamber";
pub const CLAMBER_MOTION: &str = "entities/mannequin/model/mannequin_window_motion.glb";
pub const LAND_CLIP: &str = "land";
pub const RUNTIME_CAPABILITY: &str = "zombie-horde-entry-v1";
pub const ECONOMY_CAPABILITY: &str = "zombie-horde-economy-v1";
pub const PROGRESSION_CAPABILITY: &str = "zombie-horde-progression-v1";

pub fn requires_progression(level: &LevelDef) -> bool {
    level.doors.iter().any(|door| door.horde_price.is_some())
        || level
            .game_mode
            .as_ref()
            .and_then(|mode| mode.zombie_horde)
            .is_some_and(|rules| rules.alternating_waves || rules.round_delay_seconds.is_some())
}
pub const SWITCH_MODEL: &str = "home:wall_switch";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reward {
    Ammo,
    Healing,
    Robot,
}

impl Reward {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Ammo => "Ammo",
            Self::Healing => "Healing",
            Self::Robot => "Friendly robot",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RewardSwitch {
    pub reward: Reward,
    pub price: u16,
}

impl RewardSwitch {
    pub(crate) fn prompt(self) -> String {
        format!("{} | {} points", self.reward.name(), self.price)
    }
}

pub fn reward_switch_target(prop: &PropDef) -> bool {
    prop.model == SWITCH_MODEL
        && prop.light_switch.is_none()
        && prop.physics.is_none()
        && prop.float.is_none()
        && !prop.shadow_only
        && prop.components.is_empty()
        && prop.bindings.is_empty()
}

pub fn requires_economy(level: &LevelDef) -> bool {
    level
        .game_mode
        .as_ref()
        .and_then(|mode| mode.zombie_horde)
        .is_some_and(|rules| {
            rules.points_per_kill
                != crate::engine::game_mode::ZombieHordeSettings::default().points_per_kill
                || level.props.iter().any(|prop| prop.horde_reward.is_some())
        })
}

pub fn zombie_dependencies(
    level: &LevelDef,
) -> impl Iterator<Item = (crate::engine::package::DependencyKind, &'static str)> {
    use crate::engine::package::DependencyKind;
    std::iter::once(ZOMBIE_MODEL_PATH)
        .chain(crate::engine::props::motion_dependencies(ZOMBIE_MODEL_PATH))
        .map(|path| (DependencyKind::Model, path))
        .chain(std::iter::once((
            DependencyKind::Texture,
            ZOMBIE_TEXTURE_PATH,
        )))
        .chain(
            robot_rewards(level)
                .then_some([
                    (DependencyKind::Texture, ROBOT_TEXTURE_PATH),
                    (DependencyKind::Model, crate::engine::tools::CROWBAR_MODEL),
                ])
                .into_iter()
                .flatten(),
        )
}

pub fn robot_rewards(level: &LevelDef) -> bool {
    level.props.iter().any(|prop| {
        prop.horde_reward
            .is_some_and(|switch| switch.reward == Reward::Robot)
    })
}

pub fn validate_zombie_dependencies(
    level: &LevelDef,
    dependencies: &[crate::engine::package::PackageDependency],
) -> Result<(), String> {
    if enabled(level) {
        for (kind, path) in zombie_dependencies(level) {
            if !dependencies
                .iter()
                .any(|asset| asset.kind == kind && asset.path == path)
            {
                return Err(format!("Zombie Horde requires dependency '{path}'"));
            }
        }
    }
    Ok(())
}

fn validate_zombie_catalog(
    level: &LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<(), String> {
    if enabled(level)
        && (catalog
            .placeable(ZOMBIE_MODEL)
            .and_then(|entry| entry.model.as_deref())
            != Some(ZOMBIE_MODEL_PATH)
            || catalog.texture_path(ZOMBIE_TEXTURE) != Some(ZOMBIE_TEXTURE_PATH))
    {
        return Err("Zombie Horde needs the installed mannequin model and Zombie skin".into());
    }
    Ok(())
}

pub fn validate_zombie_assets(
    level: &LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
    assets: &mut crate::engine::props::PropAssets,
) -> Result<(), String> {
    let model = assets.resolve(ZOMBIE_MODEL_PATH)?;
    if !model.model.is_animatable()
        || [CLAMBER_CLIP, LAND_CLIP].into_iter().any(|clip| {
            !model
                .model
                .animations
                .iter()
                .any(|animation| animation.name == clip)
        })
    {
        return Err(
            "Zombie Horde needs the canonical mannequin and its window traversal and landing clips"
                .into(),
        );
    }
    drop(assets.character_texture(catalog, ZOMBIE_TEXTURE)?);
    if robot_rewards(level) {
        if catalog.texture_path(ROBOT_TEXTURE) != Some(ROBOT_TEXTURE_PATH) {
            return Err("Horde robot rewards require the installed Robot skin".into());
        }
        drop(assets.character_texture(catalog, ROBOT_TEXTURE)?);
        drop(assets.resolve(crate::engine::tools::CROWBAR_MODEL)?);
    }
    Ok(())
}

/// Exterior face along the thickness axis (Z on X walls, X on Z walls).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExteriorSide {
    Min,
    Max,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowEntry {
    /// Level-unique identity attached to this specific window.
    pub id: String,
    pub exterior: ExteriorSide,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub boards: Vec<BoardSlot>,
}

impl WindowEntry {
    /// Fit evenly spaced horizontal slots to the authored aperture.
    pub fn fit_boards(opening: &WallOpeningDef, count: u8) -> Result<Vec<BoardSlot>, String> {
        boards::fit_slots(opening, count)
    }

    /// Resolve the validated slots in stable bottom-to-top order.
    pub fn board_poses(
        &self,
        wall: &WallDef,
        opening: &WallOpeningDef,
        slice: WallSlice,
    ) -> impl Iterator<Item = BoardPose> {
        boards::poses(wall, opening, slice, self.exterior, &self.boards)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spawn {
    pub id: String,
    /// World position of the spawned actor's base.
    pub position: [f32; 3],
    /// Unassigned while the placement is an editor draft.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
}

#[cfg(test)]
#[path = "../tests/zombie_horde_links.rs"]
mod tests;

fn entries(level: &LevelDef) -> impl Iterator<Item = (&WallDef, &WallOpeningDef, &WindowEntry)> {
    level.walls.iter().flat_map(|wall| {
        wall.openings.iter().filter_map(move |opening| {
            opening
                .horde_entry
                .as_ref()
                .map(|entry| (wall, opening, entry))
        })
    })
}

/// Whether the mode needs the installed barricade model.
#[must_use]
pub fn has_boards(level: &LevelDef) -> bool {
    enabled(level) && entries(level).any(|(_, _, entry)| !entry.boards.is_empty())
}

pub use mounts::{MountedBoard, mount_boards, validate_board_mounts};

/// Checks the stock runtime asset identities used by the mode.
///
/// # Errors
/// Rejects a missing model or a catalog record with incompatible dimensions or path.
pub fn validate_runtime_catalog(
    level: &LevelDef,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<(), String> {
    validate_zombie_catalog(level, catalog)?;
    if has_boards(level) {
        boards::validate_board_catalog(catalog)?;
    }
    Ok(())
}

fn validate_id(id: &str, context: &'static str) -> Result<(), String> {
    // Keep the shared ID grammar while bounding its error allocation and
    // discarding text that could echo control characters from source input.
    if id.len() > 96 || crate::engine::project::validate_id(id).is_err() {
        return Err(format!(
            "Zombie Horde {context}: invalid ID; use 1–96 lowercase letters, digits, '_' or '-'"
        ));
    }
    Ok(())
}

#[must_use]
pub fn is_empty_window(opening: &WallOpeningDef) -> bool {
    opening.kind == "window"
        && opening.shape.is_rectangle()
        && opening.recess.is_none()
        && opening.glass_material().is_none()
        && !opening.solid
}

fn validate_reward_switches(level: &LevelDef) -> Result<(), String> {
    let active = enabled(level);
    for prop in &level.props {
        if let Some(switch) = prop.horde_reward {
            if active && !reward_switch_target(prop) {
                return Err("A Horde reward needs an unassigned, fixed Wall Light Switch".into());
            }
            if switch.price == 0 {
                return Err("Horde reward prices must be at least one point".into());
            }
        }
    }
    Ok(())
}

pub fn validate_authoring(level: &LevelDef) -> Result<(), String> {
    validate_reward_switches(level)?;
    if level.zombie_horde_spawns.len() > MAX_LEVEL_SPAWN_POINTS {
        return Err(format!(
            "Zombie Horde supports at most {MAX_LEVEL_SPAWN_POINTS} spawn points"
        ));
    }
    let mut surfaces = None;
    let mut by_id = BTreeMap::new();
    let mut board_bounds = Vec::new();
    for (wall, opening, entry) in entries(level) {
        if by_id.len() >= MAX_LEVEL_SPAWN_POINTS {
            return Err(format!(
                "Zombie Horde supports at most {MAX_LEVEL_SPAWN_POINTS} window entries"
            ));
        }
        validate_id(&entry.id, "window entry")?;
        if !is_empty_window(opening) {
            return Err(format!(
                "Zombie Horde entry '{}' must be an empty window cutout with a rectangular shape",
                entry.id
            ));
        }
        let geometry = surfaces.get_or_insert_with(|| LevelSurfaces::new(level));
        let Some((_, slice)) = geometry
            .wall_openings_at_centres(wall)
            .find(|(cutout, _)| std::ptr::eq(*cutout, opening))
        else {
            return Err(format!(
                "Zombie Horde entry '{}' has no clear opening in its wall",
                entry.id
            ));
        };
        boards::validate(geometry, wall, opening, slice, entry, &mut board_bounds)
            .map_err(|error| format!("Zombie Horde entry '{}' boards: {error}", entry.id))?;
        if by_id
            .insert(entry.id.as_str(), (wall, entry.exterior))
            .is_some()
        {
            return Err(format!(
                "Duplicate Zombie Horde window entry '{}'",
                entry.id
            ));
        }
    }
    let board_count = board_bounds.len();
    let movable_props = if board_count > 0 && enabled(level) {
        level
            .props
            .iter()
            .filter(|prop| prop.is_physics_movable())
            .count()
    } else {
        0
    };
    if board_count.saturating_add(movable_props) > MAX_LEVEL_PHYSICS_PROPS {
        return Err(format!(
            "Zombie Horde boards share the {MAX_LEVEL_PHYSICS_PROPS} movable physics prop slots"
        ));
    }
    let mut spawn_ids = BTreeSet::new();
    for spawn in &level.zombie_horde_spawns {
        validate_id(&spawn.id, "spawn")?;
        if !spawn_ids.insert(spawn.id.as_str()) {
            return Err(format!("Duplicate Zombie Horde spawn '{}'", spawn.id));
        }
        if !spawn
            .position
            .iter()
            .all(|coordinate| coordinate.is_finite())
        {
            return Err(format!(
                "Zombie Horde spawn '{}' needs a finite position",
                spawn.id
            ));
        }
        if let Some(id) = spawn.entry.as_deref() {
            validate_id(id, "spawn entry link")?;
            let (wall, side) = *by_id.get(id).ok_or_else(|| {
                format!(
                    "Zombie Horde spawn '{}' links to unknown entry '{id}'",
                    spawn.id
                )
            })?;
            if !on_exterior(wall, side, spawn.position) {
                return Err(format!(
                    "Zombie Horde spawn '{}' must be outside entry '{id}' on its designated exterior side",
                    spawn.id
                ));
            }
        }
    }
    Ok(())
}

fn on_exterior(wall: &WallDef, side: ExteriorSide, [x, _, z]: [f32; 3]) -> bool {
    let (min_x, min_z) = wall.min_corner();
    let (minimum, value) = match wall.axis() {
        WallAxis::X => (min_z, z),
        WallAxis::Z => (min_x, x),
    };
    let maximum = minimum + wall.thickness();
    minimum.is_finite()
        && maximum.is_finite()
        && match side {
            ExteriorSide::Min => value < minimum,
            ExteriorSide::Max => value > maximum,
        }
}

/// Called after authoring validation, at the boundary to build or play.
pub fn validate_playable(level: &LevelDef) -> Result<(), String> {
    for door in level.doors.iter().filter(|door| door.horde_price.is_some()) {
        if !enabled(level)
            || door.initial_state != super::DoorStartState::Closed
            || !door.components.iter().any(|component| {
                matches!(
                    component,
                    super::ComponentDef::Interactable {
                        enabled: true,
                        prompt: _,
                        reach: _,
                        label: _
                    }
                )
            })
        {
            return Err(format!(
                "Paid door '{}' requires Zombie Horde, a closed start and an enabled interaction",
                door.id
            ));
        }
    }
    if !enabled(level) {
        return Ok(());
    }
    if level.zombie_horde_spawns.is_empty() {
        return Err("Add a Zombie Horde spawn before building or playing this level".into());
    }
    if let Some(spawn) = level
        .zombie_horde_spawns
        .iter()
        .find(|spawn| spawn.entry.is_none())
    {
        return Err(format!(
            "Link Zombie Horde spawn '{}' to a designated window before building or playing",
            spawn.id
        ));
    }
    if !level.health.enabled {
        return Err("Zombie Horde requires health. Open Game Modes > Health and turn on Enable health for this map".into());
    }
    if !level.tools.pistol
        && level.props.iter().any(|prop| {
            prop.horde_reward
                .is_some_and(|switch| switch.reward == Reward::Ammo)
        })
    {
        return Err(
            "Horde ammo rewards require the starter pistol. Enable it in Game Modes > Tools."
                .into(),
        );
    }
    if level.saving {
        return Err(
            "Zombie Horde does not support in-game checkpoints. Turn off Gameplay saves in the map settings"
                .into(),
        );
    }
    Ok(())
}

pub fn enabled(level: &LevelDef) -> bool {
    level
        .game_mode
        .as_ref()
        .is_some_and(|mode| mode.zombie_horde.is_some())
}

#[derive(PartialEq)]
struct WindowGeometry<'a> {
    exterior: ExteriorSide,
    boards: &'a [BoardSlot],
    wall_position: [f32; 3],
    wall_size: [f32; 2],
    wall_height: Option<f32>,
    cutout: [f32; 4],
}

pub fn same_authored_links(compiled: &LevelDef, editable: &LevelDef) -> bool {
    fn rewards(level: &LevelDef) -> BTreeMap<String, RewardSwitch> {
        level
            .prop_instance_ids()
            .into_iter()
            .zip(&level.props)
            .filter_map(|(id, prop)| Some((id, prop.horde_reward?)))
            .collect()
    }

    fn signatures(level: &LevelDef) -> BTreeMap<&str, WindowGeometry<'_>> {
        entries(level)
            .map(|(wall, opening, entry)| {
                (
                    entry.id.as_str(),
                    WindowGeometry {
                        exterior: entry.exterior,
                        boards: &entry.boards,
                        wall_position: [wall.x, wall.y, wall.z],
                        wall_size: [wall.width, wall.depth],
                        wall_height: wall.height,
                        cutout: [opening.offset, opening.width, opening.height, opening.sill],
                    },
                )
            })
            .collect()
    }
    // Editable source has already been validated. Recovery only parses the
    // compiled copy, so validate its designations before indexing by ID.
    compiled.zombie_horde_spawns == editable.zombie_horde_spawns
        && validate_authoring(compiled).is_ok()
        && signatures(compiled) == signatures(editable)
        && rewards(compiled) == rewards(editable)
        && priced_doors(compiled).eq(priced_doors(editable))
}

fn priced_doors(level: &LevelDef) -> impl Iterator<Item = (&str, std::num::NonZeroU16)> {
    level
        .doors
        .iter()
        .filter_map(|door| Some((door.id.as_str(), door.horde_price?)))
}
