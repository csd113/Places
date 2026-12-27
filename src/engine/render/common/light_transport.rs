//! Resolve architecture and model triangles into the live ray hierarchy.
//! The compiler stores only mesh and material input. This conversion runs
//! on level admission and handles the same drawn surfaces in the editor.

use std::collections::BTreeMap;

use super::water::WaterSheets;
use crate::engine::level::LevelDef;
use crate::engine::lighting::transport::{
    TransportAlphaSurface, TransportScene, TransportTextureAddress, TransportTriangle,
};
use crate::engine::lighting::transport_surfaces::{
    alpha_surface, material_albedo, triangle_albedo,
};
use crate::engine::materials::MaterialTable;
use crate::engine::render::{LevelMesh, PropMeshBatch, SurfaceKey, SurfaceKind};
/// Identity follows the source material/primitive, rather than the texture
/// colour sampled at a triangle centroid. IDs are local to one prepared scene.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum SurfaceMaterial {
    Architecture(SurfaceKey),
    Prop {
        model: String,
        primitive: usize,
        controller: Option<u32>,
    },
    UnknownProp {
        batch: usize,
        primitive: usize,
    },
}

#[derive(Default)]
struct SurfaceAttributes {
    alpha: Vec<Option<TransportAlphaSurface>>,
    materials: Vec<u32>,
    identities: BTreeMap<SurfaceMaterial, u32>,
    unknown_batches: usize,
    emissions: BTreeMap<u32, crate::engine::lighting::transport::tracing::Emission>,
}

impl SurfaceAttributes {
    fn material(&mut self, source: SurfaceMaterial) -> u32 {
        let next = u32::try_from(self.identities.len())
            .unwrap_or(u32::MAX)
            .saturating_add(1);
        *self.identities.entry(source).or_insert(next)
    }

    // Decorative glow is visual only. Powered emitters contribute their
    // masked colour at the ray hit, modulated by the base layer in WGSL.
    fn prop_emission(
        &mut self,
        identity: u32,
        batch: &PropMeshBatch,
        emission: crate::engine::materials::MaterialEmission,
    ) {
        let Some(controller) = batch.light_control else {
            return;
        };
        if !emission.is_emissive() || self.emissions.contains_key(&identity) {
            return;
        }
        let mask = emission
            .mask
            .and_then(|index| batch.textures.get(usize::try_from(index).ok()?))
            .map(AsRef::as_ref);
        let [r, g, b] =
            crate::engine::lighting::transport_surfaces::material_albedo([1.0; 3], mask);
        let [red, green, blue] = emission.effective_color();
        let _previous = self.emissions.insert(
            identity,
            crate::engine::lighting::transport::tracing::Emission {
                color: [r * red, g * green, b * blue],
                controller: Some(controller),
            },
        );
    }

    fn push(&mut self, material: u32, alpha: Option<TransportAlphaSurface>) {
        self.materials.push(material);
        self.alpha.push(alpha);
    }

    const fn unknown_batch(&mut self) -> usize {
        let identity = self.unknown_batches;
        self.unknown_batches = self.unknown_batches.saturating_add(1);
        identity
    }
}

/// A single immutable ray scene shared by presentation collision and indirect
/// light. Keep the same water ownership through packing and admission.
pub fn prepare_runtime_transport(
    loaded: &crate::engine::loader::LoadedLevel,
    build: &crate::engine::render::LevelBuild,
    volumes: Option<&crate::engine::level::WaterVolumes>,
) -> Option<(std::sync::Arc<TransportScene>, WaterSheets)> {
    let water = volumes.map_or_else(
        || WaterSheets::new(&loaded.level, &build.mesh, &loaded.materials),
        |resolved| {
            WaterSheets::from_volumes(&loaded.level, &build.mesh, &loaded.materials, resolved)
        },
    );
    surface_scene(
        &loaded.level,
        &build.mesh,
        &build.batches,
        &loaded.materials,
        water,
    )
}

#[cfg(test)]
pub fn build_surface_scene(
    level: &LevelDef,
    mesh: &LevelMesh,
    batches: &[PropMeshBatch],
    materials: &MaterialTable,
) -> Option<(std::sync::Arc<TransportScene>, WaterSheets)> {
    surface_scene(
        level,
        mesh,
        batches,
        materials,
        WaterSheets::new(level, mesh, materials),
    )
}

fn surface_scene(
    level: &LevelDef,
    mesh: &LevelMesh,
    batches: &[PropMeshBatch],
    materials: &MaterialTable,
    water: WaterSheets,
) -> Option<(std::sync::Arc<TransportScene>, WaterSheets)> {
    let mut surfaces = SurfaceAttributes::default();
    let mut triangles = Vec::new();
    append_architecture_triangles(mesh, materials, &water, &mut triangles, &mut surfaces);
    append_prop_triangles(batches, &mut triangles, &mut surfaces);
    // Keep emitted radiance independent of the analytic source's power.
    // Per-prop intensity is constant. The shader applies live power using
    // the owner tag, even when several apertures share the same owner.
    for emission in surfaces.emissions.values_mut() {
        if let Some(control) = emission
            .controller
            .and_then(|index| usize::try_from(index).ok())
            .and_then(|index| index.checked_sub(level.ceiling_lights.len()))
            .and_then(|index| level.props.get(index))
            .and_then(crate::engine::level::PropDef::light_control)
        {
            emission.color = emission.color.map(|c| c * control.emission_scale);
        }
    }
    let scene = TransportScene::new(triangles)?
        .with_surface_alpha(surfaces.alpha)?
        .with_surface_materials(surfaces.materials)?
        .with_emissions(surfaces.emissions);
    Some((std::sync::Arc::new(scene), water))
}

/// Appends every architecture range's triangles to the transport scene.
///
/// Decals and luminous fixture faces are skipped; opaque fixture housings,
/// walls, floors, ceilings, architecture and prop fallbacks occlude. Water transmits into its attenuating
/// body; other surfaces retain the renderer's alpha coverage at each ray hit.
fn append_architecture_triangles(
    mesh: &LevelMesh,
    materials: &MaterialTable,
    water: &WaterSheets,
    triangles: &mut Vec<TransportTriangle>,
    surfaces: &mut SurfaceAttributes,
) {
    for (index, range) in mesh.ranges.iter().enumerate() {
        if !range.key.casts_shadow() {
            continue;
        }
        let fixture_housing = range.key.kind == SurfaceKind::Light;
        let entry = materials.entry(range.key.material);
        let material = entry.map_or([0.8; 3], |item| {
            material_albedo(item.tint, item.image.as_deref())
        });
        let wet = water.range(index);
        let identity = surfaces.material(SurfaceMaterial::Architecture(range.key));
        for (ordinal, chunk) in range.indices.as_chunks::<3>().0.iter().enumerate() {
            let (Some(a), Some(b), Some(c)) = (chunk.first(), chunk.get(1), chunk.get(2)) else {
                continue;
            };
            let (Some(va), Some(vb), Some(vc)) = (
                range.vertices.get(usize::from(*a)),
                range.vertices.get(usize::from(*b)),
                range.vertices.get(usize::from(*c)),
            ) else {
                continue;
            };
            // Bare fixture vertices carry their authored body albedo in this
            // deferred-lighting mesh, including the blacklight's dark paint.
            let albedo = if fixture_housing {
                let [red, green, blue, _] = va.color;
                [red, green, blue]
            } else {
                material
            };
            if let Some(triangle) = TransportTriangle::new(va.pos, vb.pos, vc.pos, albedo) {
                let water_surface = wet
                    .binary_search_by_key(&ordinal, |item| item.triangle)
                    .is_ok();
                triangles.push(
                    triangle
                        .with_shading_normals([va.normal, vb.normal, vc.normal])
                        .with_transmissive(water_surface),
                );
                surfaces.push(
                    identity,
                    if water_surface {
                        None
                    } else {
                        entry.and_then(|resolved| {
                            alpha_surface(
                                resolved.alpha,
                                resolved.image.clone(),
                                [va.uv, vb.uv, vc.uv],
                                [va.color[3], vb.color[3], vc.color[3]],
                                TransportTextureAddress::Repeat,
                            )
                        })
                    },
                );
            }
        }
    }
}

/// Prop sheets clamp their UVs; alpha coverage and material factors match the
/// draw path without turning the whole card into either a blocker or a hole.
fn append_prop_triangles(
    batches: &[PropMeshBatch],
    triangles: &mut Vec<TransportTriangle>,
    surfaces: &mut SurfaceAttributes,
) {
    for batch in batches {
        if !batch.casts_static_lighting {
            continue;
        }
        let unknown_batch = surfaces.unknown_batch();
        for (primitive, submesh) in batch.submeshes.iter().enumerate() {
            // Finished batches omit empty primitives. Only the retained
            // original source slot can be shared safely across those batches.
            // Decoded packages have no offline sidecar: keep their materials
            // scoped to this batch rather than guessing from draw ordinal.
            let source_primitive = if batch.source_primitives.len() == batch.submeshes.len() {
                batch.source_primitives.get(primitive).copied()
            } else {
                None
            };
            let material = source_primitive.map_or(
                SurfaceMaterial::UnknownProp {
                    batch: unknown_batch,
                    primitive,
                },
                |source_slot| SurfaceMaterial::Prop {
                    model: batch.model.clone(),
                    primitive: source_slot,
                    controller: batch.light_control,
                },
            );
            let identity = surfaces.material(material);
            surfaces.prop_emission(identity, batch, submesh.emission);
            let start = usize::try_from(submesh.first_index).unwrap_or(usize::MAX);
            let count = usize::try_from(submesh.index_count).unwrap_or(usize::MAX);
            let end = start.saturating_add(count);
            let image = submesh
                .texture
                .and_then(|index| batch.textures.get(usize::from(index)));
            let mut index = start;
            while index < end {
                let Some(chunk) = batch.indices.get(index..index.saturating_add(3)) else {
                    break;
                };
                index = index.saturating_add(3);
                let (Some(a), Some(b), Some(c)) = (chunk.first(), chunk.get(1), chunk.get(2))
                else {
                    continue;
                };
                let (Some(va), Some(vb), Some(vc)) = (
                    batch.vertices.get(usize::from(*a)),
                    batch.vertices.get(usize::from(*b)),
                    batch.vertices.get(usize::from(*c)),
                ) else {
                    continue;
                };
                let colors = [va.color, vb.color, vc.color];
                let uv = [va.uv, vb.uv, vc.uv];
                let albedo = triangle_albedo([1.0; 3], colors, uv, image.map(AsRef::as_ref));
                if let Some(triangle) = TransportTriangle::new(va.pos, vb.pos, vc.pos, albedo) {
                    triangles
                        .push(triangle.with_shading_normals([va.normal, vb.normal, vc.normal]));
                    surfaces.push(
                        identity,
                        alpha_surface(
                            submesh.alpha,
                            image.cloned(),
                            uv,
                            [va.color[3], vb.color[3], vc.color[3]],
                            TransportTextureAddress::Clamp,
                        ),
                    );
                }
            }
        }
    }
}

/// The same triangle/material/coverage preparation, in a movable mesh's local
/// space. The resulting ray resource has no light sources or bake work.
#[must_use]
pub(super) fn dynamic_mesh_visibility_scene(
    mesh: &super::dynamic::DynamicMesh,
) -> Option<TransportScene> {
    let batch = PropMeshBatch {
        model: mesh.model_path.clone(),
        light_control: None,
        casts_static_lighting: true,
        // DynamicMesh filters empty source primitives too. Its isolated ray
        // scene can preserve material continuity within each draw submesh
        // without pretending the compressed ordinal is an original source ID.
        source_primitives: Vec::new(),
        textures: mesh.textures.clone(),
        submeshes: mesh
            .submeshes
            .iter()
            .map(|submesh| crate::engine::render::PropSubmeshBatch {
                response: submesh.response,
                texture: submesh.texture,
                emission: submesh.emission,
                alpha: submesh.alpha,
                first_index: submesh.first_index,
                index_count: submesh.index_count,
            })
            .collect(),
        vertices: (mesh.vertices.clone()).into(),
        indices: (mesh.indices.clone()).into(),
        bounds: mesh.bounds,
    };
    let mut triangles = Vec::new();
    let mut surfaces = SurfaceAttributes::default();
    append_prop_triangles(&[batch], &mut triangles, &mut surfaces);
    TransportScene::new(triangles)?
        .with_surface_alpha(surfaces.alpha)?
        .with_surface_materials(surfaces.materials)
}

/// Current posed triangles retain the model's shared material/PNG alpha
/// contract and the same per-instance coverage multiplier as its draw.
pub(in crate::engine::render) fn character_visibility_scene(
    character: &super::character::Character,
) -> Option<TransportScene> {
    let model = &character.asset().model;
    let mut textures = model.textures.clone();
    // The fitted sheet affects only the first primitive, even if more
    // primitives share its original texture slot.
    let fitted = if let Some(sheet) = character.texture() {
        let slot = u16::try_from(textures.len()).ok()?;
        textures.push(sheet.clone());
        Some(slot)
    } else {
        None
    };
    let vertices: Vec<_> = model
        .vertices
        .iter()
        .enumerate()
        .map(|(index, vertex)| {
            let joints = model.joints.get(index).copied().unwrap_or([0; 4]);
            let weights = model.weights.get(index).copied().unwrap_or([0.0; 4]);
            super::character::character_vertex(
                character.albedo().get(index).copied().unwrap_or([1.0; 4]),
                vertex.uv,
                character
                    .animator()
                    .skin_position(joints, weights, vertex.pos),
            )
        })
        .collect();
    let batch = PropMeshBatch {
        model: character.asset().model_path.clone(),
        light_control: None,
        casts_static_lighting: true,
        source_primitives: Vec::new(),
        textures,
        submeshes: model
            .submeshes
            .iter()
            .enumerate()
            .map(|(index, submesh)| {
                let mut alpha = submesh.alpha;
                // Coverage is scaled at each actual intersection, preserving
                // MASK thresholds and layered BLEND transmission. OPAQUE
                // primitives retain their existing solid draw contract.
                alpha.opacity *= character.opacity();
                super::props::PropSubmeshBatch {
                    response: submesh.response,
                    texture: if index == 0 {
                        fitted.or(submesh.texture)
                    } else {
                        submesh.texture
                    },
                    emission: submesh.emission,
                    alpha,
                    first_index: submesh.first_index,
                    index_count: submesh.index_count,
                }
            })
            .collect(),
        vertices: vertices.into(),
        indices: (model.indices.clone()).into(),
        bounds: character.world_bounds(),
    };
    let mut triangles = Vec::new();
    let mut surfaces = SurfaceAttributes::default();
    append_prop_triangles(&[batch], &mut triangles, &mut surfaces);
    TransportScene::new(triangles)?
        .with_surface_alpha(surfaces.alpha)?
        .with_surface_materials(surfaces.materials)
}
