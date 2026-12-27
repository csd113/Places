//! Renderer-neutral scene preparation and the public rendering facade.
//!
//! Common code prepares geometry and material references for both the compiler
//! and the renderer. The native backend installs those assets, constructs the
//! live lighting resources, and renders the player or editor viewport.

mod common;
pub(crate) use common::canonical_props::share_canonical_props;
#[cfg(test)]
pub(crate) use common::elevators::fixed_landings as elevator_landings;
pub use common::prop_vertices::PropVertices;
pub(crate) use common::props::override_material_textures as override_prop_textures;
pub(crate) use common::subtract_rectangles;
mod facade;
pub mod font;
pub mod weather;
mod wgpu;

pub use crate::engine::level::{decal_quad_points, decal_quad_points_rotated};
pub use crate::engine::lighting::flashlight::Flashlight;
pub use common::blood::ShotImpact;
pub use common::blood::{BloodEmission, MAX_REQUESTS as MAX_BLOOD_REQUESTS};
pub use common::camera::RenderCamera;
pub(crate) use common::character::PhysicalCharacterPose;
pub(crate) use common::level_build::prepare_compiled_level_geometry;
use common::light_transport::prepare_runtime_transport;
#[cfg(test)]
pub(crate) fn test_surface_scene(
    level: &crate::engine::level::LevelDef,
) -> Result<std::sync::Arc<crate::engine::lighting::transport::TransportScene>, String> {
    common::light_transport::build_surface_scene(
        level,
        &build_level_geometry(level),
        &[],
        &crate::engine::materials::MaterialTable::default(),
    )
    .map(|(scene, _)| scene)
    .ok_or_else(|| "no caster geometry".to_owned())
}
pub use common::materials::MaterialRenderState;
pub use common::reflections::routing_from_mesh;
pub use common::stats::{
    GpuTiming, GpuTimingSample, GpuTimingUnavailable, LevelBuildStats, RenderStats,
};
pub use common::view::{
    DrawableSize, UI_REFERENCE_HEIGHT, UI_REFERENCE_WIDTH, UiViewport, reference_aspect_ratio,
    vertical_fov_for_aspect,
};
pub use common::{
    AnimationEffect, BLEND_TIME_CONSTANT_S, BatchRange, BuildTimings, CHARACTER_BOUNDS_EXPANSION,
    CHARACTER_BOUNDS_MARGIN_M, Character, CharacterAnimator, CharacterScene, CharacterUpdate,
    DECAL_ALPHA_CUTOFF, DECAL_EXTERNAL_BASE, DECAL_MATERIALS, DECAL_POLYGON_OFFSET,
    DECAL_SURFACE_OFFSET_M, DECAL_TEST_MATERIAL, DEMO_DRUM_ID, DEMO_MACHINE_ID,
    DEMO_SPIN_DEGREES_PER_SECOND, DynamicId, DynamicMesh, DynamicObject, DynamicScene,
    DynamicSubmesh, DynamicUpdate, EmissionAnimation, FogRegion, FogState, GEOMETRY_REVISION,
    GraphicsTransition, IDLE_SWAY_HZ, LevelBuild, LevelFog, LevelMesh, LevelMeshBatches,
    LevelMeshRange, MATERIAL_NONE, MAX_ANIMATION_DEPTH, MAX_CHARACTERS, MAX_DYNAMIC_MESHES,
    MAX_DYNAMIC_OBJECTS, MAX_FLICKER_HZ, MAX_PULSE_HZ, MAX_RUNTIME_DYNAMIC_OBJECTS, MaterialIndex,
    MaterialSlot, PropMeshBatch, PropSubmeshBatch, SWIM_HZ, SurfaceKey, SurfaceKind, SurfaceShine,
    Vertex, WALK_CYCLES_PER_METRE, build_authoring_preview, build_level_geometry,
    build_level_geometry_with_assets, build_level_geometry_with_catalog,
    build_level_geometry_with_catalog_and_materials, build_level_geometry_with_materials,
    character_vertex, decal_external_sheet_ids, decal_material_slot, decal_sheet_index,
    decal_uv_rect, decal_uv_rect_full, dequantize_unit, logical_materials, spatial_cell_grid,
    tiled_uv,
};
pub use facade::{PreparedCaustics, PreparedGeometry, Renderer, RuntimeModelInfo};
// The surface creation and ownership contract lives in `render::wgpu::surface`:
// the raw-window-handle implementation reports the window's content view and
// wgpu attaches its own Metal layer, so no backend-specific window flag has to
// be applied before the window is built.

/// A validated PNG shown in a reserved UI rectangle. No world material/filtering.
#[derive(Clone)]
pub struct UiImage {
    pub bounds: [f32; 4],
    pub image: std::sync::Arc<crate::engine::materials::RawImage>,
}

pub(crate) use common::level_build::build_authoring_preview_reusing;
pub(crate) use common::preview_cache::{PreviewDependencies, PreviewRequest};
