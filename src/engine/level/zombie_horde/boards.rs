//! Authored horizontal board slots and their shared installed transforms.

use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

use super::{ExteriorSide, WindowEntry};
use crate::engine::{
    level::{
        LevelSurfaces, MAX_LEVEL_PHYSICS_PROPS, WALL_SLICE_EPS, WallAxis, WallDef, WallOpeningDef,
        WallSlice,
    },
    physics::config::MAX_ITEM_POSITION_M,
    spatial::Aabb,
};

pub const MAX_SLOTS_PER_WINDOW: u8 = 3;
pub const BOARD_MODEL: &str = "core:horde_barricade_plank";
pub const BOARD_MODEL_PATH: &str = "shared/props/horde_barricade_plank.glb";
const PLANK_SIZE: [f32; 3] = [1.4, 0.16, 0.045];
const JAMB_OVERLAP: f32 = 0.06;
const WALL_STANDOFF: f32 = 0.003;
const MIN_GAP: f32 = 0.06;
const MAX_HEIGHT_COVERAGE: f32 = 0.65;

/// One horizontal board. Slot indices are ordered from the sill upward.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardSlot {
    /// Metres from the sill to the board's bottom edge.
    pub bottom: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct BoardPose {
    /// World position of the plank's floor origin.
    pub position: [f32; 3],
    pub scale: f32,
    /// Local +X follows world +X on X walls, world +Z on Z walls.
    pub axis: WallAxis,
}

impl BoardPose {
    #[must_use]
    pub fn rotation(self) -> Quat {
        match self.axis {
            WallAxis::X => Quat::IDENTITY,
            WallAxis::Z => Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2),
        }
    }

    #[must_use]
    pub fn bounds(self) -> Aabb {
        let [x, y, z] = self.position;
        let [length, height, thickness] = PLANK_SIZE.map(|size| size * self.scale);
        let (width, depth) = match self.axis {
            WallAxis::X => (length, thickness),
            WallAxis::Z => (thickness, length),
        };
        let half_width = width * 0.5;
        let half_depth = depth * 0.5;
        Aabb {
            min: [x - half_width, y, z - half_depth],
            max: [x + half_width, y + height, z + half_depth],
        }
    }
}

pub(super) fn validate_board_catalog(
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<(), String> {
    if catalog.placeable(BOARD_MODEL).is_none_or(|entry| {
        entry.model.as_deref() != Some(BOARD_MODEL_PATH) || entry.size != Some(PLANK_SIZE)
    }) {
        return Err(format!(
            "Zombie Horde boards need the installed model '{BOARD_MODEL}' with its original size and path"
        ));
    }
    Ok(())
}

/// Load the model with the ordinary rigid-prop validator and check its origin
/// and dimensions against the authored slot contract.
///
/// # Errors
/// Rejects a missing, malformed or incompatible catalog entry or model file.
pub(super) fn board_model_bounds(
    assets: &mut crate::engine::props::PropAssets,
    catalog: &crate::engine::assets::AssetCatalog,
) -> Result<(Vec3, Vec3), String> {
    validate_board_catalog(catalog)?;
    let (min, max) = crate::engine::props::rigid_model_bounds(assets, catalog, BOARD_MODEL)?;
    let [width, height, depth] = PLANK_SIZE;
    let expected_min = [-width * 0.5, 0.0, -depth * 0.5];
    let expected_max = [width * 0.5, height, depth * 0.5];
    if min
        .into_iter()
        .chain(max)
        .zip(expected_min.into_iter().chain(expected_max))
        .any(|(actual, expected)| (actual - expected).abs() > 0.0001)
    {
        return Err(
            "Zombie Horde board mesh bounds must match its original size and origin".into(),
        );
    }
    // Installed collision and traversal both use the same authored dimensions.
    Ok((
        Vec3::from_array(expected_min),
        Vec3::from_array(expected_max),
    ))
}

const fn span(width: f32) -> f32 {
    2.0_f32.mul_add(JAMB_OVERLAP, width)
}

const fn scale(width: f32) -> f32 {
    span(width) / PLANK_SIZE[0]
}

pub(super) const fn wall_clearance(width: f32) -> f32 {
    PLANK_SIZE[2].mul_add(scale(width), WALL_STANDOFF)
}

pub(super) fn fit_slots(opening: &WallOpeningDef, count: u8) -> Result<Vec<BoardSlot>, String> {
    if count > MAX_SLOTS_PER_WINDOW {
        return Err(format!(
            "A Horde window supports up to {MAX_SLOTS_PER_WINDOW} boards"
        ));
    }
    let board_height = PLANK_SIZE[1] * scale(opening.width);
    let board_count = f32::from(count);
    let gap = board_count.mul_add(-board_height, opening.height) / (board_count + 1.0);
    Ok((0..count)
        .map(|index| BoardSlot {
            bottom: f32::from(index).mul_add(board_height + gap, gap),
        })
        .collect())
}

pub(super) fn poses<'a>(
    wall: &WallDef,
    opening: &WallOpeningDef,
    slice: WallSlice,
    side: ExteriorSide,
    slots: &'a [BoardSlot],
) -> impl Iterator<Item = BoardPose> + use<'a> {
    let scale = scale(opening.width);
    let along = opening.width.mul_add(0.5, opening.offset);
    let half_depth = PLANK_SIZE[2] * scale * 0.5;
    let standoff = half_depth + WALL_STANDOFF;
    let (min_x, min_z) = wall.min_corner();
    let face = match side {
        ExteriorSide::Min => wall.thickness() + standoff,
        ExteriorSide::Max => -standoff,
    };
    let axis = wall.axis();
    let (x, z) = match axis {
        WallAxis::X => (min_x + along, min_z + face),
        WallAxis::Z => (min_x + face, min_z + along),
    };
    slots.iter().map(move |slot| BoardPose {
        position: [x, slice.bottom + slot.bottom, z],
        axis,
        scale,
    })
}

pub(super) fn validate(
    surfaces: &LevelSurfaces<'_>,
    wall: &WallDef,
    opening: &WallOpeningDef,
    slice: WallSlice,
    entry: &WindowEntry,
    installed: &mut Vec<Aabb>,
) -> Result<(), &'static str> {
    let slots = &entry.boards;
    if slots.is_empty() {
        return Ok(());
    }
    if slots.len() > usize::from(MAX_SLOTS_PER_WINDOW) {
        return Err("fit at most three boards");
    }
    if installed.len().saturating_add(slots.len()) > MAX_LEVEL_PHYSICS_PROPS {
        return Err("too many barricade boards in this level");
    }
    if !(0.58..=2.68).contains(&opening.width) {
        return Err("choose a window between 0.58 and 2.68 m wide");
    }
    let board_height = PLANK_SIZE[1] * scale(opening.width);
    let aperture_height = slice.top - slice.bottom;
    let mut mounting_area = opening.clone();
    mounting_area.offset = opening.offset - JAMB_OVERLAP;
    mounting_area.width = span(opening.width);
    let start = mounting_area.offset;
    let end = mounting_area.end();
    if start < 0.0
        || end > wall.length()
        || !surfaces.wall_contains_rectangular_opening(wall, &mounting_area)
    {
        return Err("boards need an unclipped opening and 6 cm of wall on both sides");
    }
    let mut edge = MIN_GAP;
    let mut covered = 0.0;
    for (slot, pose) in slots.iter().zip(entry.board_poses(wall, opening, slice)) {
        let bottom = slot.bottom;
        let top = bottom + board_height;
        if !bottom.is_finite()
            || bottom + WALL_SLICE_EPS < MIN_GAP
            || top + MIN_GAP > aperture_height + WALL_SLICE_EPS
        {
            return Err("leave a 6 cm gap between the boards and the sill and head");
        }
        if bottom + WALL_SLICE_EPS < edge {
            return Err("order the boards from bottom to top with at least 6 cm between them");
        }
        edge = top + MIN_GAP;
        covered += board_height;
        if wall.openings.iter().any(|other| {
            !std::ptr::eq(other, opening)
                && other.offset < end
                && other.end() > start
                && other.sill < opening.sill + top
                && other.sill + other.height > opening.sill + bottom
        }) {
            return Err("a board overlaps another opening");
        }
        let bounds = pose.bounds();
        if !bounds
            .min
            .into_iter()
            .chain(bounds.max)
            .all(|coordinate| coordinate.abs() <= MAX_ITEM_POSITION_M)
        {
            return Err("board pose is outside the physics world");
        }
        if installed.iter().any(|other| overlaps(bounds, *other)) {
            return Err("a board overlaps another window's mounted board");
        }
        installed.push(bounds);
    }
    if covered > aperture_height * MAX_HEIGHT_COVERAGE {
        return Err("boards must cover no more than 65% of the opening height");
    }
    Ok(())
}

fn overlaps(first: Aabb, second: Aabb) -> bool {
    let first_min = glam::Vec3::from_array(first.min);
    let first_max = glam::Vec3::from_array(first.max);
    let second_min = glam::Vec3::from_array(second.min);
    let second_max = glam::Vec3::from_array(second.max);
    first_min.cmplt(second_max).all() && second_min.cmplt(first_max).all()
}
