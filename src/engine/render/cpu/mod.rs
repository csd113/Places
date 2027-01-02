//! Shared CPU scene preparation for compiled levels, editor previews and live rendering.

use crate::engine::level::{LevelDef, LevelSurfaces, PropDef};
use crate::engine::materials::MaterialTable;

pub mod animation;
pub mod atmosphere;
pub mod blood;
pub mod camera;
pub mod canonical_props;
pub mod character;
pub mod doors;
pub mod dynamic;
pub mod dynamic_visibility;
pub mod effects;
pub(in crate::engine::render) mod electrical_panels;
pub mod elevators;
pub mod framebuffer;
pub mod geometry;
mod globe_snow;
pub mod level_build;
pub mod light_transport;
pub mod materials;
pub mod mesh;
pub mod normal;
pub mod occlusion;
pub mod posed_normals;
pub mod postprocess;
pub mod preview_cache;
pub mod prop_vertices;
pub mod props;
pub mod reflections;
pub mod snow;
pub mod stats;
pub mod storm;
pub mod view;

pub use crate::engine::lighting::attached_lights::{DynamicLight, DynamicLightSet};
pub use crate::engine::lighting::flashlight::Flashlight;
pub use animation::{
    AnimationEffect, EmissionAnimation, MAX_ANIMATION_DEPTH, MAX_FLICKER_HZ, MAX_PULSE_HZ,
};
pub use atmosphere::{FogRegion, FogState, LevelFog};
pub use character::{
    BLEND_TIME_CONSTANT_S, CHARACTER_BOUNDS_EXPANSION, CHARACTER_BOUNDS_MARGIN_M, Character,
    CharacterAnimator, CharacterScene, CharacterUpdate, IDLE_SWAY_HZ, MAX_CHARACTERS, SWIM_HZ,
    WALK_CYCLES_PER_METRE, character_vertex,
};
pub use dynamic::{
    DEMO_DRUM_ID, DEMO_MACHINE_ID, DEMO_SPIN_DEGREES_PER_SECOND, DynamicId, DynamicMesh,
    DynamicObject, DynamicScene, DynamicSubmesh, DynamicUpdate, MAX_DYNAMIC_MESHES,
    MAX_DYNAMIC_OBJECTS, MAX_RUNTIME_DYNAMIC_OBJECTS,
};
pub use geometry::decals::{
    DECAL_ALPHA_CUTOFF, DECAL_EXTERNAL_BASE, DECAL_MATERIALS, DECAL_POLYGON_OFFSET,
    DECAL_SURFACE_OFFSET_M, DECAL_TEST_MATERIAL, decal_external_sheet_ids, decal_material_slot,
    decal_sheet_index, decal_uv_rect, decal_uv_rect_full,
};
pub use geometry::tiled_uv;

pub use level_build::{
    BuildTimings, GraphicsTransition, LevelBuild, build_authoring_preview, build_level_geometry,
    build_level_geometry_with_assets, build_level_geometry_with_catalog,
    build_level_geometry_with_catalog_and_materials, build_level_geometry_with_materials,
    logical_materials,
};
pub use mesh::{
    BatchRange, LevelMesh, LevelMeshBatches, LevelMeshRange, MATERIAL_NONE, MaterialIndex,
    MaterialSlot, SMOOTH_NORMAL, SurfaceKey, SurfaceKind, SurfaceShine, Vertex, dequantize_unit,
    spatial_cell_grid,
};
pub use mesh::{MeshChunk, MeshPacker, finish_indexed_mesh};
pub use props::{PropMeshBatch, PropSubmeshBatch};

/// Near and far plane of the scene projection, in metres.
///
/// The near plane is the usual first-person 10 cm: the player's collision keeps
/// the eye about a radius from every wall, so raising it further would buy
/// precision the game does not need while risking a clip when leaning into a
/// corner. The far plane covers the largest shipped level several times over.
///
/// The two multiply the *depth buffer's* precision: with a 24-bit fixed-point
/// buffer the eye-space resolution at distance `z` is
/// `z^2 * (far - near) / (far * near) * 2^-24`, i.e. about 0.6 µm at 1 m,
/// 60 µm at 10 m and 6 mm at the far plane. A decal's whole depth bias is two
/// of those steps, so it can never visibly lift a marking off its surface.
pub const SCENE_NEAR_M: f32 = 0.1;
// Covers the 140 x 140 m Backrooms diagonal with headroom. Spatial buckets,
// occlusion and prop budgets still bound submitted work. Near stays at 0.1 m.
pub const SCENE_FAR_M: f32 = 256.0;

/// Converts a renderer count (segment, vertex or pixel index) to `f32`.
///
/// Every count in this module is bounded by the level geometry and GPU buffer
/// sizes, far below 2^24, where an `usize` to `f32` conversion is exact.
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "counts are < 2^24, where f32 is exact"
)] // counts are < 2^24, where f32 is exact
const fn count_to_f32(value: usize) -> f32 {
    value as f32
}

/// Current pre-release geometry revision; superseded layouts require recompilation.
pub const GEOMETRY_REVISION: u32 = 17;
