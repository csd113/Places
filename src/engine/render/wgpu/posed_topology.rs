//! Translate skinned character meshes into local posed lighting geometry.
use crate::engine::gltf::PropModel;
use crate::engine::lighting::posed_topology::Topology;
use crate::engine::lighting::transport::{TransportTextureAddress, tracing::PoseMaterials};
use crate::engine::lighting::transport_surfaces::{alpha_surface, triangle_albedo};
use crate::engine::render::common::character::{Character, CharacterAnimator};
use glam::Vec3;
use std::collections::HashMap;
use std::sync::Arc;

/// UV, normal and material seams duplicate bind vertices. Each entry names
/// the first identical skin input, never a later vertex or another actor.
fn skin_sources(model: &PropModel) -> Result<Arc<[u16]>, String> {
    let mut first = HashMap::with_capacity(model.vertices.len());
    let mut sources = Vec::with_capacity(model.vertices.len());
    for (index, vertex) in model.vertices.iter().enumerate() {
        let key = (
            vertex.pos.map(f32::to_bits),
            model.joints.get(index).copied().unwrap_or_default(),
            model
                .weights
                .get(index)
                .copied()
                .unwrap_or_default()
                .map(f32::to_bits),
        );
        let slot = u16::try_from(index)
            .map_err(|error| format!("Posed vertex index exceeds u16: {error}"))?;
        sources.push(*first.entry(key).or_insert(slot));
    }
    let _count = crate::engine::perf::workload::span("unique_skin", first.len());
    Ok(sources.into())
}

pub(super) struct Geometry {
    pub topology: Topology,
    sources: Arc<[u16]>,
    /// Exact local posed positions shared by topology and ambient preparation.
    pub points: Vec<Vec3>,
}

impl Geometry {
    pub fn new(character: &Character, layout: Option<&Self>) -> Result<Self, String> {
        let model = &character.asset().model;
        let mut points = Vec::with_capacity(model.vertices.len());
        let sources = match layout {
            Some(template) => Arc::clone(&template.sources),
            None => skin_sources(model)?,
        };
        positions(model, character.animator(), &sources, &mut points)?;
        if let Some(template) = layout {
            let topology = template.topology.instance(&points)?;
            return Ok(Self {
                topology,
                sources,
                points,
            });
        }
        let primitives = model.submeshes.iter().map(|part| {
            let start = usize::try_from(part.first_index).map_err(|e| e.to_string())?;
            let end = start
                .checked_add(usize::try_from(part.index_count).map_err(|e| e.to_string())?)
                .ok_or("Posed index range overflow")?;
            let indices = model
                .indices
                .get(start..end)
                .ok_or("Posed primitive range is unavailable")?;
            Ok(indices.as_chunks::<3>().0)
        });
        let topology = Topology::new(&points, primitives)?;
        Ok(Self {
            topology,
            sources,
            points,
        })
    }

    /// Vertex tint and primitive texture follow the colour pass, including
    /// per-actor overrides on the first submesh only.
    pub fn paint(
        &mut self,
        character: &Character,
        materials: &mut PoseMaterials,
    ) -> Result<(), String> {
        let model = &character.asset().model;
        self.topology.paint(|primitive, corners| {
            let part = model
                .submeshes
                .get(primitive)
                .ok_or("Missing posed primitive")?;
            let base = part
                .texture
                .and_then(|slot| model.textures.get(usize::from(slot)));
            let image = if primitive == 0 {
                character.texture().or(base)
            } else {
                base
            };
            let mut colors = [[0.0; 4]; 3];
            let mut uv = [[0.0; 2]; 3];
            for ((color, coord), id) in colors.iter_mut().zip(&mut uv).zip(corners) {
                let index = usize::from(id);
                *color = *character
                    .albedo()
                    .get(index)
                    .ok_or("Missing posed albedo")?;
                *coord = model.vertices.get(index).ok_or("Missing posed UV")?.uv;
            }
            let albedo = triangle_albedo([1.0; 3], colors, uv, image.map(AsRef::as_ref));
            let coverage = alpha_surface(
                part.alpha,
                image.cloned(),
                uv,
                colors.map(|color| color[3]),
                TransportTextureAddress::Clamp,
            );
            materials.surface(albedo, coverage.as_ref())
        })
    }

    pub fn refit(&mut self, character: &Character) -> Result<(), String> {
        // Keep original indexing for painted faces and ambient receivers.
        let skin = crate::engine::perf::workload::span("skin", self.points.len());
        positions(
            &character.asset().model,
            character.animator(),
            &self.sources,
            &mut self.points,
        )?;
        drop(skin);
        let _work = crate::engine::perf::workload::span("refit", self.points.len());
        self.topology.refit(&self.points)
    }
}

fn positions(
    model: &PropModel,
    animator: &CharacterAnimator,
    sources: &[u16],
    output: &mut Vec<Vec3>,
) -> Result<(), String> {
    output.clear();
    if sources.len() != model.vertices.len() {
        return Err("Mismatched posed visibility layout".into());
    }
    for (index, (vertex, &source)) in model.vertices.iter().zip(sources).enumerate() {
        if let Some(&point) = output.get(usize::from(source)) {
            output.push(point);
            continue;
        }
        let point = Vec3::from_array(animator.skin_position(
            model.joints.get(index).copied().unwrap_or([0; 4]),
            model.weights.get(index).copied().unwrap_or([0.0; 4]),
            vertex.pos,
        ));
        if !point.is_finite() {
            return Err("Nonfinite posed visibility vertex".into());
        }
        output.push(point);
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/posed_seams.rs"]
mod posed_seams;
