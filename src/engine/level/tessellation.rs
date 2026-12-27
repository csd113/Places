//! Shared subdivision rules for architecture emission and allocation bounds.
//! Matching the cell count in both places preserves every authored edge,
//! collision inset and material split when scene lighting changes.

const CELL_M: f32 = 2.5;
pub(super) const MAX_SURFACE_CELLS: u16 = 12;
const MAX_WALL_SEGMENTS: u16 = 8;

fn cells(extent_m: f32, limit: u16) -> u32 {
    if !extent_m.is_finite() {
        return 1;
    }
    let count = (1..limit)
        .find(|n| extent_m <= f32::from(*n) * CELL_M)
        .unwrap_or(limit);
    u32::from(count)
}

pub(in crate::engine) fn surface_cells(extent_m: f32) -> u32 {
    cells(extent_m, MAX_SURFACE_CELLS)
}

pub(in crate::engine) fn wall_segments(length_m: f32) -> u32 {
    cells(length_m, MAX_WALL_SEGMENTS)
}
