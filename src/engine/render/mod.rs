//! Renderer-neutral scene preparation and the public rendering facade.
//!
//! CPU code prepares geometry and material references for both the compiler
//! and the renderer. The native backend installs those assets, constructs the
//! live lighting resources, and renders the player or editor viewport.

mod cpu;
pub(crate) use cpu::canonical_props::share_canonical_props;
pub(crate) use cpu::geometry::subtract_rectangles;
pub use cpu::prop_vertices::PropVertices;
pub(crate) use cpu::props::override_material_textures as override_prop_textures;
pub(crate) use cpu::props::{PropDraw, plan_prop_draws};
mod facade;
pub mod font;
pub mod text;
pub mod weather;
mod wgpu;

pub use crate::engine::level::{decal_quad_points, decal_quad_points_rotated};
pub use crate::engine::lighting::flashlight::Flashlight;
pub use cpu::blood::ShotImpact;
pub use cpu::blood::{BloodEmission, MAX_REQUESTS as MAX_BLOOD_REQUESTS};
pub use cpu::camera::RenderCamera;
pub(crate) use cpu::character::PhysicalCharacterPose;
pub(crate) use cpu::level_build::prepare_compiled_level_geometry;
use cpu::light_transport::prepare_runtime_transport;
pub use cpu::materials::MaterialRenderState;
pub use cpu::reflections::routing_from_mesh;
pub use cpu::stats::{
    GpuTiming, GpuTimingSample, GpuTimingUnavailable, LevelBuildStats, RenderStats,
};
pub use cpu::view::{
    DrawableSize, UI_REFERENCE_HEIGHT, UI_REFERENCE_WIDTH, UiViewport, reference_aspect_ratio,
    vertical_fov_for_aspect,
};
pub use cpu::{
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
pub(crate) use facade::{InitialItem, RuntimeInstance, VisibilitySource};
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

pub(crate) use cpu::level_build::build_authoring_preview_reusing;
pub(crate) use cpu::preview_cache::{PreviewDependencies, PreviewRequest};
