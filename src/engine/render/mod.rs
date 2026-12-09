//! Rendering: a renderer-neutral preparation layer behind a narrow facade.
//!
//! The module is split into a neutral half and the wgpu backend:
//!
//! - [`common`] — renderer-neutral engine preparation: level geometry emitters,
//!   meshes, materials-to-draw-state resolution, reflection routing and mirror
//!   maths, fog, emission animation, the frame/camera description and the view
//!   maths. Nothing here names a GPU type; it is the data the renderer draws.
//! - [`facade`] — [`Renderer`], the one rendering type the engine names. It
//!   owns the wgpu renderer and exposes the engine's operations; the engine
//!   never imports a backend module.
//! - [`wgpu`] — the wgpu implementation: the instance, surface, adapter,
//!   device, queue and depth target, plus the static world, texture and material
//!   systems, the baked lightmap atlas, reflection probes and the planar
//!   mirror, props and dynamic objects, fixture emission, decals, fog, the
//!   offscreen bloom chain and resolve, and the HUD. It consumes the
//!   renderer-neutral `common` data; see `docs/RENDERER.md`.
//!
//! The rest of the engine talks to rendering through the [`Renderer`] facade
//! re-exported here; it never imports a backend module. See
//! `docs/ARCHITECTURE.md` for the ownership rules and dependency direction
//! this split enforces.

mod common;
pub(crate) use common::canonical_props::share_canonical_props;
#[cfg(test)]
pub(crate) use common::elevators::fixed_landings as elevator_landings;
pub use common::prop_vertices::PropVertices;
pub(crate) use common::props::override_material_textures as override_prop_textures;
pub(crate) use common::props::{PropDraw, PropDraws, plan_prop_draws};
pub(crate) use common::subtract_rectangles;
#[cfg(test)]
pub(in crate::engine) use common::{
    dynamic::SpawnOrientation, dynamic_visibility::DynamicVisibility,
};
#[cfg(test)]
pub(in crate::engine) use wgpu::caustics::{
    MAX_VISIBILITY_UPLOADS, upload_spans as caustics_upload_spans,
};
mod facade;
pub mod font;
pub mod weather;
mod wgpu;

pub use crate::engine::lighting::flashlight::Flashlight;
pub use crate::engine::lighting::ultraviolet::MAX_BLACKLIGHTS;
pub use common::blood::ShotImpact;
pub use common::blood::{BloodEmission, MAX_REQUESTS as MAX_BLOOD_REQUESTS};
pub use common::camera::RenderCamera;
pub(crate) use common::character::PhysicalCharacterPose;
pub(crate) use common::level_build::{
    LightmapFillOutcome, PreparedLightmapBuild, dump_lightmaps_for_level,
    fill_lightmaps_cancellable, lightmap_content_key, prepare_compiled_level_geometry,
    prepare_local_lightmap_geometry, set_fill_workers,
};
pub(crate) use common::light_transport::prepare_runtime_transport;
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
    GraphicsTransition, IDLE_SWAY_HZ, LIGHTMAP_NONE, LevelBuild, LevelFog, LevelMesh,
    LevelMeshBatches, LevelMeshRange, LightmapBuildOptions, MATERIAL_NONE, MAX_ANIMATION_DEPTH,
    MAX_CHARACTERS, MAX_DYNAMIC_MESHES, MAX_DYNAMIC_OBJECTS, MAX_FLICKER_HZ, MAX_PULSE_HZ,
    MAX_RUNTIME_DYNAMIC_OBJECTS, MaterialIndex, MaterialSlot, PROBE_EPSILON_M, PropMeshBatch,
    PropSubmeshBatch, SWIM_HZ, StaticLightState, SurfaceKey, SurfaceKind, SurfaceShine, Vertex,
    WALK_CYCLES_PER_METRE, blend_decal_range_indices, build_authoring_environment_preview,
    build_authoring_preview, build_level_geometry, build_level_geometry_timed,
    build_level_geometry_with_assets, build_level_geometry_with_assets_and_lighting,
    build_level_geometry_with_assets_and_lighting_and_materials, build_level_geometry_with_catalog,
    build_level_geometry_with_catalog_and_materials, build_level_geometry_with_materials,
    character_vertex, decal_external_sheet_ids, decal_material_slot, decal_quad_points,
    decal_quad_points_rotated, decal_sheet_index, decal_uv_rect, decal_uv_rect_full,
    dequantize_unit, logical_materials, relight_blend_decal_ranges, spatial_cell_grid, tiled_uv,
};
pub use facade::{PreparedCaustics, PreparedGeometry, Renderer, RuntimeModelInfo};
pub use wgpu::reflections::{PROBE_FACE_SIZE_FULL, PROBE_FACE_SIZE_MEDIUM, ProbeFaceReadback};

pub(crate) struct PrefilteredProbes {
    pub(crate) face_edge: u32,
    pub(crate) chains: Vec<Vec<[Vec<u8>; 6]>>,
    pub(crate) written_texels: u32,
    pub(crate) filtered_texels: u32,
}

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
pub(crate) use common::preview_cache::{PreviewDependencies, PreviewReuse};

/// Exact GPU upload planning exposed for explicit developer diagnostics.
pub use wgpu::lightmap::{pair_upload_plan, upload_stats as lightmap_upload_stats};
