//! Orientation and resolution of runtime cubemaps.

/// Maximum mip levels in a live reflection target.
pub const MAX_PROBE_MIPS: u32 = 7;

/// The six cube face directions, in the GL cube order the capture uses.
///
/// The GPU capture uses this same order.
pub const CUBE_FACE_DIRECTIONS: [[f32; 3]; 6] = [
    [1.0, 0.0, 0.0],  // +X
    [-1.0, 0.0, 0.0], // -X
    [0.0, 1.0, 0.0],  // +Y
    [0.0, -1.0, 0.0], // -Y
    [0.0, 0.0, 1.0],  // +Z
    [0.0, 0.0, -1.0], // -Z
];

/// The up vector of each cube face, in the same order as
/// [`CUBE_FACE_DIRECTIONS`].
pub const CUBE_FACE_UPS: [[f32; 3]; 6] = [
    [0.0, -1.0, 0.0],
    [0.0, -1.0, 0.0],
    [0.0, 0.0, 1.0],
    [0.0, 0.0, -1.0],
    [0.0, -1.0, 0.0],
    [0.0, -1.0, 0.0],
];

/// The mip level count a face edge of `edge` texels supports: the base level
/// plus every halving down to one texel, capped at [`MAX_PROBE_MIPS`].
///
/// A zero edge (nothing to capture) still answers one level, so callers can use
/// this as a bound without special-casing an empty probe set.
#[must_use]
pub const fn mip_levels_for(edge: u32) -> u32 {
    if edge == 0 {
        return 1;
    }
    let levels = edge.ilog2().saturating_add(1);
    if levels > MAX_PROBE_MIPS {
        MAX_PROBE_MIPS
    } else {
        levels
    }
}
