//! Translate skinned character meshes into local posed lighting geometry.
use crate::engine::lighting::posed_topology::Topology;
use crate::engine::lighting::transport::{TransportTextureAddress, tracing::PoseMaterials};
use crate::engine::lighting::transport_surfaces::{alpha_surface, triangle_albedo};
use crate::engine::render::common::character::Character;
use glam::Vec3;

pub(super) struct Geometry {
    pub topology: Topology,
    /// Exact local posed positions shared by topology and ambient preparation.
    pub points: Vec<Vec3>,
}

impl Geometry {
    pub fn new(character: &Character, layout: Option<&Topology>) -> Result<Self, String> {
        let model = &character.asset().model;
        let mut points = Vec::with_capacity(model.vertices.len());
        positions(character, &mut points)?;
        if let Some(template) = layout {
            let topology = template.instance(&points)?;
            return Ok(Self { topology, points });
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
        Ok(Self { topology, points })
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
        // Keep this allocation and skin each vertex once. Ambient sampling
        // consumes the same positions after the topology has been refitted.
        positions(character, &mut self.points)?;
        self.topology.refit(&self.points)
    }
}

fn positions(character: &Character, output: &mut Vec<Vec3>) -> Result<(), String> {
    output.clear();
    let model = &character.asset().model;
    for (index, vertex) in model.vertices.iter().enumerate() {
        let point = Vec3::from_array(character.animator().skin_position(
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
