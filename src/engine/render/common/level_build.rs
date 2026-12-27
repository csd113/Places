//! Prepare one set of unlit surface and prop geometry for all runtime qualities.

use super::geometry::build_level_geometry_mesh_with_fixture_models;
use super::preview_cache::{
    PreviewDependencies, PreviewRequest, PreviewReuse, finish_dependencies,
};
use super::props::{PropMeshBatch, build_prop_batches, plan_prop_draws};
use super::{
    LevelDef, LevelMesh, LevelSurfaces, MaterialTable, PropDef, build_level_geometry_mesh,
};
use crate::engine::lighting::FixturePlacement;
use crate::engine::loader::PropCatalog;
use crate::engine::props::PropAssets;
use std::sync::Arc;
use std::time::Instant;

/// Build the same indexed meshes used by the compiler with logical materials.
pub fn build_level_geometry_with_assets(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    assets: &mut crate::engine::props::PropAssets,
) -> (LevelMesh, Vec<PropMeshBatch>) {
    let materials = logical_materials(level);
    let (build, _) = prepare_geometry(level, catalog, assets, &materials, None);
    (Arc::unwrap_or_clone(build.mesh), build.batches)
}

/// Stage-by-stage timings for one level build, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BuildTimings {
    pub placement_millis: f64,
    pub props_millis: f64,
    pub surfaces_millis: f64,
}

/// Structural data retained with each loaded level.
pub struct LevelBuild {
    pub mesh: Arc<LevelMesh>,
    pub batches: Vec<PropMeshBatch>,
    pub placement: FixturePlacement,
    pub timings: BuildTimings,
}

impl LevelBuild {
    /// CPU allocation inventory; shared batch payloads are counted once here.
    #[must_use]
    pub fn memory_breakdown(&self) -> serde_json::Value {
        let mut vertices = std::collections::HashSet::new();
        let mut indices = std::collections::HashSet::new();
        let mut images = std::collections::HashSet::new();
        let mut shared_instances = 0_usize;
        let mut prop_bytes = 0_usize;
        let mut expanded = 0_usize;
        let mut index_bytes = 0_usize;
        let mut image_bytes = 0_usize;
        for batch in &self.batches {
            if vertices.insert(batch.vertices.identity()) {
                shared_instances = shared_instances.saturating_add(
                    batch
                        .vertices
                        .shared()
                        .map_or(0, |shared| shared.placements.len()),
                );
                prop_bytes = prop_bytes.saturating_add(batch.vertices.retained_bytes());
                expanded = expanded.saturating_add(
                    batch
                        .vertices
                        .len()
                        .saturating_mul(std::mem::size_of::<super::Vertex>()),
                );
            }
            if indices.insert(Arc::as_ptr(&batch.indices)) {
                index_bytes = index_bytes.saturating_add(allocation_bytes(&batch.indices));
            }
            for image in &batch.textures {
                if images.insert(Arc::as_ptr(image)) {
                    image_bytes = image_bytes.saturating_add(image.rgba.capacity());
                }
            }
        }
        let architecture = self.mesh.ranges.iter().fold(0_usize, |bytes, range| {
            bytes
                .saturating_add(allocation_bytes(&range.vertices))
                .saturating_add(allocation_bytes(&range.indices))
        });
        serde_json::json!({
            "prop_canonical_instances":shared_instances,
            "architecture_bytes":architecture,
            "prop_vertex_bytes":prop_bytes,
            "prop_expanded_equivalent_bytes":expanded,
            "prop_index_bytes":index_bytes,
            "prop_image_bytes":image_bytes,
            "placement_bytes":self.placement.retained_heap_bytes(),
            "scope":"Unique CPU batch allocations. Shared images can overlap the model and material cache charges. Excludes GPU and transient decoding."
        })
    }

    /// Cost of another set of draw descriptors sharing all geometry, index
    /// buffers and pixels. Used before changing controls on a live visit.
    pub(crate) fn metadata_bytes(&self) -> usize {
        let initial = size_of::<Self>()
            .saturating_add(allocation_bytes(&self.batches))
            .saturating_add(self.placement.retained_heap_bytes());
        self.batches.iter().fold(initial, |bytes, batch| {
            bytes
                .saturating_add(batch.model.capacity())
                .saturating_add(allocation_bytes(&batch.submeshes))
                .saturating_add(allocation_bytes(&batch.source_primitives))
                .saturating_add(allocation_bytes(&batch.textures))
        })
    }

    /// Conservative retained data size. Shared images are counted once within
    /// this build and may also be owned by another cache.
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        let mut bytes = self
            .metadata_bytes()
            .saturating_add(std::mem::size_of::<LevelMesh>())
            .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
            .saturating_add(allocation_bytes(&self.mesh.ranges));
        for range in &self.mesh.ranges {
            bytes = bytes
                .saturating_add(allocation_bytes(&range.vertices))
                .saturating_add(allocation_bytes(&range.indices));
        }
        let mut images = std::collections::HashSet::new();
        for batch in &self.batches {
            bytes = bytes.saturating_add(
                std::mem::size_of::<Vec<super::Vertex>>()
                    .saturating_mul(2)
                    .saturating_add(std::mem::size_of::<usize>().saturating_mul(4)),
            );
            bytes = bytes
                .saturating_add(batch.vertices.retained_bytes())
                .saturating_add(allocation_bytes(&batch.indices));
            for image in &batch.textures {
                if images.insert(Arc::as_ptr(image)) {
                    bytes = bytes
                        .saturating_add(std::mem::size_of_val(image.as_ref()))
                        .saturating_add(std::mem::size_of::<usize>().saturating_mul(2))
                        .saturating_add(image.rgba.capacity());
                }
            }
        }
        bytes
    }
}

/// Vec capacity is required here: a slice omits allocated unused elements.
const fn allocation_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity().saturating_mul(std::mem::size_of::<T>())
}

/// Prepare validated, renderer-independent records for publication. The
/// caller resolves materials and fingerprints dependencies before entering.
pub fn prepare_compiled_level_geometry(
    level: &LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    materials: &MaterialTable,
) -> Result<LevelBuild, String> {
    crate::engine::progress::check_cancelled()?;
    let (build, _) = prepare_geometry(level, catalog, assets, materials, None);
    crate::engine::progress::check_cancelled()?;
    Ok(build)
}

/// Full, uncached preparation for editor preview verification.
pub fn build_authoring_preview(
    level: &LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    materials: &MaterialTable,
) -> LevelBuild {
    prepare_geometry(
        level,
        catalog,
        assets,
        materials,
        Some(PreviewReuse::default()),
    )
    .0
}

/// Reuse the preceding preview's immutable mesh and unchanged model batches.
pub fn build_authoring_preview_reusing(
    level: &LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    materials: &MaterialTable,
    request: &PreviewRequest<'_>,
) -> (LevelBuild, PreviewDependencies) {
    prepare_geometry(
        level,
        catalog,
        assets,
        materials,
        Some(PreviewReuse::select(level, request)),
    )
}

fn prepare_geometry(
    level: &LevelDef,
    catalog: &PropCatalog,
    assets: &mut PropAssets,
    materials: &MaterialTable,
    preview: Option<PreviewReuse<'_>>,
) -> (LevelBuild, PreviewDependencies) {
    let started = Instant::now();
    let placement = FixturePlacement::new(level);
    let placement_millis = elapsed_millis(started);
    let props_started = Instant::now();
    let is_preview = preview.is_some();
    let reuse = preview.unwrap_or_default();
    let mut prop_reuse = reuse.prop_reuse();
    let (mut batches, fallbacks) = reuse.inspect.map_or_else(
        || {
            let surfaces = LevelSurfaces::new(level);
            let draws = plan_prop_draws(level, catalog, assets, &surfaces, materials);
            let batches = build_prop_batches(
                level,
                catalog,
                assets,
                &placement,
                materials,
                &draws,
                is_preview.then_some(&mut prop_reuse),
            );
            (batches, draws.fallbacks(level))
        },
        |previous| (previous.to_vec(), Vec::new()),
    );
    if is_preview
        && reuse.inspect.is_none()
        && let Err(error) = super::canonical_props::share_canonical_props(
            &mut batches,
            level,
            catalog,
            assets,
            &placement,
        )
    {
        crate::engine::logging::info(format_args!("[props] preview sharing interrupted: {error}"));
    }
    let complete_props = fallbacks.is_empty();
    let props_millis = elapsed_millis(props_started);
    let surfaces_started = Instant::now();
    let reusable_mesh = reuse.mesh.filter(|build| {
        complete_props
            && fixture_model_identity(&batches, level.ceiling_lights.len())
                == fixture_model_identity(&build.batches, level.ceiling_lights.len())
    });
    let reused_mesh = reusable_mesh.is_some();
    let mesh = reusable_mesh.map_or_else(
        || {
            let controls = fixture_model_controls(&batches, level.ceiling_lights.len());
            Arc::new(build_level_geometry_mesh_with_fixture_models(
                level, catalog, &fallbacks, &placement, materials, &controls,
            ))
        },
        |build| Arc::clone(&build.mesh),
    );
    let timings = BuildTimings {
        placement_millis,
        props_millis,
        surfaces_millis: elapsed_millis(surfaces_started),
    };
    (
        LevelBuild {
            mesh,
            batches,
            placement,
            timings,
        },
        finish_dependencies(reuse, prop_reuse, reused_mesh, complete_props),
    )
}

fn fixture_model_identity(batches: &[PropMeshBatch], count: usize) -> Vec<(&str, Option<u32>)> {
    batches
        .iter()
        .filter(|batch| {
            batch
                .light_control
                .is_some_and(|index| usize::try_from(index).is_ok_and(|ordinal| ordinal < count))
        })
        .map(|batch| (batch.model.as_str(), batch.light_control))
        .collect()
}

fn fixture_model_controls(batches: &[PropMeshBatch], count: usize) -> Vec<u32> {
    batches
        .iter()
        .filter_map(|batch| batch.light_control)
        .filter(|index| usize::try_from(*index).is_ok_and(|ordinal| ordinal < count))
        .collect()
}

/// Milliseconds since `started`.
fn elapsed_millis(started: std::time::Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

/// What the renderer is doing about a graphics change, for a cheap status hint.
///
/// `Preparing` names the GPU preparation stage so the game loop can show a status
/// message without any expensive query. The previous configuration keeps
/// rendering throughout a `Preparing` transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsTransition {
    /// Nothing is in flight; the applied configuration is fully resident.
    Idle,
    /// Work is in progress; the previous configuration keeps rendering.
    Preparing(&'static str),
}

impl GraphicsTransition {
    /// True when no transition is in flight.
    #[must_use]
    pub const fn is_idle(self) -> bool {
        matches!(self, Self::Idle)
    }
}

/// The shipped catalog, loaded once per process for geometry-only callers.
pub fn shipped_asset_catalog() -> &'static crate::engine::assets::AssetCatalog {
    static CATALOG: std::sync::OnceLock<crate::engine::assets::AssetCatalog> =
        std::sync::OnceLock::new();
    CATALOG.get_or_init(crate::engine::assets::AssetCatalog::load_default)
}

/// The logical material table for a level, resolved through the shipped
/// catalog with no image decoding.
#[must_use]
pub fn logical_materials(level: &LevelDef) -> MaterialTable {
    MaterialTable::logical(level, shipped_asset_catalog(), None)
}

/// Builds level geometry using only built-in prop fallbacks.
///
/// Callers that can resolve the prop catalog should prefer
/// [`build_level_geometry_with_catalog`].
#[must_use]
pub fn build_level_geometry(level: &LevelDef) -> LevelMesh {
    build_level_geometry_with_catalog(level, &crate::engine::loader::PropCatalog::builtin())
}

/// Builds level geometry using the shipped catalog's logical materials.
#[must_use]
pub fn build_level_geometry_with_materials(
    level: &LevelDef,
    materials: &MaterialTable,
) -> LevelMesh {
    build_level_geometry_with_catalog_and_materials(
        level,
        &crate::engine::loader::PropCatalog::builtin(),
        materials,
    )
}

/// Builds level geometry, drawing every prop as its catalogue placeholder box
/// (no GLB assets are read). Used by tests and by the asset-less fallback path.
#[must_use]
pub fn build_level_geometry_with_catalog(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
) -> LevelMesh {
    let materials = logical_materials(level);
    build_level_geometry_with_catalog_and_materials(level, catalog, &materials)
}

/// [`build_level_geometry_with_catalog`] with an explicitly resolved material
/// table.
#[must_use]
pub fn build_level_geometry_with_catalog_and_materials(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    materials: &MaterialTable,
) -> LevelMesh {
    let placement = FixturePlacement::new(level);
    // The asset-less path draws placeholders. Floating props belong exclusively
    // to the dynamic scene.
    let fallbacks: Vec<&PropDef> = level
        .props
        .iter()
        .filter(|prop| prop.float.is_none())
        .collect();
    build_level_geometry_mesh(level, catalog, &fallbacks, &placement, materials)
}
