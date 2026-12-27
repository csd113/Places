//! Current skinned geometry shared by light queries and self-occlusion.
//! Deformation refits the topology without re-sampling material textures.
use crate::engine::lighting::transport::tracing::PoseMaterials;
use std::collections::HashMap;

use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::engine::lighting::posed_topology::{Node, Topology, Triangle};
use crate::engine::lighting::posed_visibility::{
    GeometryKey, PoseKey, ambient_changed, ambient_reach, materials_changed,
};
use crate::engine::render::common::CharacterScene;
use crate::engine::render::common::character::Character;
use crate::engine::spatial::Aabb;

struct GeometryCache {
    key: GeometryKey,
    geometry: super::posed_topology::Geometry,
}

struct PreparedGeometry {
    nodes: Vec<Node>,
    triangles: Vec<Triangle>,
    materials: Option<Vec<[u32; 4]>>,
    ambient: Vec<super::posed_ambient::Vertex>,
}

pub struct PosedVisibility {
    pub(super) ambient: super::posed_ambient::Ambient,
    pub nodes: wgpu::Buffer,
    pub triangles: wgpu::Buffer,
    pub materials: wgpu::Buffer,
    self_shadows: bool,
    pub generation: u64,
    pub error: Option<String>,
    pub node_count: usize,
    pub triangle_count: usize,
    keys: Vec<PoseKey>,
    roots: HashMap<usize, f32>,
    ambient_bases: HashMap<usize, f32>,
    geometry: HashMap<usize, GeometryCache>,
}

/// BENCH-only attribution, never selected by graphics/gameplay settings.
#[cfg(feature = "visual-diagnostics")]
pub(super) fn diagnostic_mode() -> &'static str {
    static MODE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    MODE.get_or_init(|| {
        if std::env::var("PLACES_BENCH").as_deref() != Ok("1") {
            return String::new();
        }
        std::env::var("PLACES_POSED_DIAGNOSTIC").unwrap_or_default()
    })
    .as_str()
}

#[cfg(not(feature = "visual-diagnostics"))]
pub(super) const fn diagnostic_mode() -> &'static str {
    ""
}

impl PosedVisibility {
    pub fn new(device: &wgpu::Device) -> Self {
        let buffer = |label| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some(label),
                contents: &[0_u8; 48],
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            })
        };
        Self {
            ambient: super::posed_ambient::Ambient::new(device),
            nodes: buffer("places-posed-visibility-nodes"),
            triangles: buffer("places-posed-visibility-triangles"),
            materials: buffer("places-posed-materials"),
            self_shadows: false,
            generation: 0,
            error: None,
            node_count: 0,
            triangle_count: 0,
            keys: Vec::new(),
            roots: HashMap::new(),
            ambient_bases: HashMap::new(),
            geometry: HashMap::new(),
        }
    }

    pub fn root_for(&self, character: &crate::engine::render::common::character::Character) -> f32 {
        self.roots
            .get(&std::ptr::from_ref(character).addr())
            .copied()
            .unwrap_or(0.0)
    }

    pub fn ambient_for(
        &self,
        character: &crate::engine::render::common::character::Character,
    ) -> f32 {
        self.ambient_bases
            .get(&std::ptr::from_ref(character).addr())
            .copied()
            .unwrap_or(0.0)
    }

    pub fn device_bytes(&self) -> u64 {
        self.ambient
            .device_bytes()
            .saturating_add(self.nodes.size())
            .saturating_add(self.triangles.size())
            .saturating_add(self.materials.size())
    }

    fn admit(&self, frame: &PreparedGeometry, limit: u64, available: u64) -> Result<(), String> {
        use super::lighting_visibility::{bytes, capacity};
        let nodes = capacity(self.nodes.size(), bytes(&frame.nodes), limit)?;
        let triangles = capacity(self.triangles.size(), bytes(&frame.triangles), limit)?;
        let materials = capacity(
            self.materials.size(),
            frame.materials.as_deref().map_or(0, bytes),
            limit,
        )?;
        let ambient = self.ambient.projected_bytes(frame.ambient.len(), limit)?;
        let needed = nodes
            .saturating_add(triangles)
            .saturating_add(materials)
            .saturating_add(ambient);
        if needed > available {
            return Err(format!(
                "Posed visibility needs {needed} bytes, {available} available"
            ));
        }
        Ok(())
    }

    /// A settled pose/placement reuses its BVH and uploads nothing.
    pub fn update(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &CharacterScene,
        available: u64,
    ) {
        if diagnostic_mode() == "disabled" {
            self.keys.clear();
            self.geometry.clear();
            self.node_count = 0;
            self.triangle_count = 0;
            self.error = None;
            self.roots.clear();
            self.ambient_bases.clear();
            self.ambient.clear();
            return;
        }
        let characters = || {
            scene
                .characters()
                .iter()
                .chain(scene.runtime_characters())
                .filter(|character| character.casts_world_shadow())
        };
        let keys: Vec<_> = characters()
            .map(|character| PoseKey {
                identity: std::ptr::from_ref(character).addr(),
                geometry: geometry_key(character),
                opacity: character.opacity().to_bits(),
                tint: character.albedo_revision(),
                image: character
                    .texture()
                    .map_or(0, |image| std::sync::Arc::as_ptr(image).addr()),
                transform: character.transform().to_cols_array(),
            })
            .collect();
        let self_shadows = scene.real_self_shadows() && diagnostic_mode() != "direct-only";
        if self.keys == keys && self.self_shadows == self_shadows {
            return;
        }
        let changed_ambient =
            self.self_shadows != self_shadows || ambient_changed(&self.keys, &keys);
        let paint = materials_changed(&self.keys, &keys);
        self.self_shadows = self_shadows;
        self.keys = keys;
        self.geometry
            .retain(|identity, _| self.keys.iter().any(|key| key.identity == *identity));
        self.roots.clear();
        self.ambient_bases.clear();
        self.error = None;
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let frame = match self.gather_geometry(characters(), self_shadows, paint.then_some(limit)) {
            Ok(frame) => frame,
            Err(error) => {
                self.error = Some(error);
                self.ambient_bases.clear();
                self.ambient.clear();
                for key in &self.keys {
                    let _old = self.roots.insert(key.identity, -1.0);
                }
                return;
            }
        };
        if let Err(error) = self.admit(&frame, limit, available) {
            self.error = Some(error);
            self.ambient.clear();
            return;
        }
        self.publish_frame(device, queue, frame, changed_ambient);
    }

    fn publish_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: PreparedGeometry,
        ambient_changed: bool,
    ) {
        let PreparedGeometry {
            nodes,
            triangles,
            ambient: ambient_vertices,
            materials,
        } = frame;
        self.node_count = nodes.len();
        self.triangle_count = triangles.len();
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if !storage_fits(nodes.len(), triangles.len(), limit) {
            self.error = Some("Posed visibility exceeds the current storage binding budget".into());
        }
        if self.error.is_some() {
            self.ambient_bases.clear();
            self.ambient.clear();
            for key in &self.keys {
                let _previous_root = self.roots.insert(key.identity, -1.0);
            }
            return;
        }
        if nodes.is_empty() {
            self.ambient.clear();
            return;
        }
        let changed_nodes = upload(
            device,
            queue,
            &mut self.nodes,
            bytemuck::cast_slice::<Node, u8>(&nodes),
            limit,
        );
        let changed_triangles = upload(
            device,
            queue,
            &mut self.triangles,
            bytemuck::cast_slice::<Triangle, u8>(&triangles),
            limit,
        );
        let changed_materials = materials.is_some_and(|data| {
            upload(
                device,
                queue,
                &mut self.materials,
                bytemuck::cast_slice(&data),
                limit,
            )
        });
        let changed_ambient =
            self.prepare_ambient(device, queue, &ambient_vertices, ambient_changed);
        if changed_nodes || changed_triangles || changed_materials || changed_ambient {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    fn prepare_ambient(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vertices: &[super::posed_ambient::Vertex],
        changed: bool,
    ) -> bool {
        match self.ambient.prepare(
            device,
            queue,
            [&self.nodes, &self.triangles, &self.materials],
            vertices,
            changed,
        ) {
            Ok(changed_buffer) => changed_buffer,
            Err(error) => {
                self.error = Some(error);
                self.ambient_bases.clear();
                self.ambient.clear();
                false
            }
        }
    }

    fn gather_geometry<'a>(
        &mut self,
        characters: impl Iterator<Item = &'a crate::engine::render::common::character::Character>,
        refresh_ambient: bool,
        paint_limit: Option<u64>,
    ) -> Result<PreparedGeometry, String> {
        let mut frame = PreparedGeometry {
            nodes: Vec::with_capacity(self.node_count),
            triangles: Vec::with_capacity(self.triangle_count),
            materials: None,
            ambient: Vec::new(),
        };
        let mut materials = paint_limit.map(PoseMaterials::new).transpose()?;
        let mut ambient_count = 0_u32;
        for character in characters {
            let identity = std::ptr::from_ref(character).addr();
            self.cache_geometry(character)?;
            let cached = self
                .geometry
                .get_mut(&identity)
                .ok_or("Current character visibility cache is unavailable")?;
            if let Some(data) = &mut materials {
                cached.geometry.paint(character, data)?;
            }
            let topology = &cached.geometry.topology;
            let root = append_transformed(
                topology,
                character.opacity(),
                character.transform(),
                &mut frame.nodes,
                &mut frame.triangles,
            )?;
            let _previous_root = self.roots.insert(identity, root);
            if root > 0.0 && refresh_ambient {
                let _previous_base = self
                    .ambient_bases
                    .insert(identity, exact_root(ambient_count));
                ambient_count = ambient_count.saturating_add(
                    u32::try_from(character.asset().model.vertices.len())
                        .map_err(|error| error.to_string())?,
                );
                if ambient_count >= 16_777_214 {
                    return Err("Posed ambient vertex range exceeds exact indexing".into());
                }
                append_ambient(character, &cached.geometry.points, root, &mut frame.ambient)?;
            }
        }
        frame.materials = materials.map(PoseMaterials::finish);
        Ok(frame)
    }

    fn cache_geometry(&mut self, character: &Character) -> Result<(), String> {
        let identity = std::ptr::from_ref(character).addr();
        let key = geometry_key(character);
        let changed = self
            .geometry
            .get(&identity)
            .is_none_or(|cached| cached.key != key);
        if changed {
            if let Some(cached) = self
                .geometry
                .get_mut(&identity)
                .filter(|cached| cached.key.can_refit(&key))
            {
                cached.geometry.refit(character)?;
                cached.key = key;
            } else {
                let geometry = super::posed_topology::Geometry::new(character)?;
                drop(
                    self.geometry
                        .insert(identity, GeometryCache { key, geometry }),
                );
            }
        }
        Ok(())
    }
}

fn geometry_key(character: &Character) -> GeometryKey {
    GeometryKey {
        asset: std::ptr::from_ref(character.asset().as_ref()).addr(),
        actor: character.blood_identity(),
        pose: character.animator().revision(),
    }
}

fn append_ambient(
    character: &crate::engine::render::common::character::Character,
    points: &[Vec3],
    root: f32,
    output: &mut Vec<super::posed_ambient::Vertex>,
) -> Result<(), String> {
    let model = &character.asset().model;
    let transform = character.transform();
    let normal_transform = transform.inverse().transpose();
    let (scale, rotation, _translation) = transform.to_scale_rotation_translation();
    let uniform_scale = scale.abs().max_element().max(1.0e-6);
    let first = output.len();
    let mut bounds = Aabb::EMPTY;
    let mut normals =
        crate::engine::render::common::character::SkinNormalCache::new(character.animator());
    for (index, vertex) in model.vertices.iter().enumerate() {
        let joints = model.joints.get(index).copied().unwrap_or([0; 4]);
        let weights = model.weights.get(index).copied().unwrap_or([0.0; 4]);
        let local = points
            .get(index)
            .copied()
            .ok_or("Current posed ambient position is unavailable")?;
        let point = transform.transform_point3(local);
        bounds.expand(point.to_array());
        let normal = normal_transform
            .transform_vector3(Vec3::from_array(vertex.normal.map_or([0.0; 3], |normal| {
                normals.skin_normal(joints, weights, normal)
            })))
            .normalize_or_zero();
        output.push(super::posed_ambient::Vertex {
            position_root: [point.x, point.y, point.z, root],
            normal_scale: [normal.x, normal.y, normal.z, uniform_scale],
            rotation: rotation.to_array(),
            reach: [0.0; 4],
        });
    }
    let reach = ambient_reach(&bounds);
    for vertex in output.iter_mut().skip(first) {
        vertex.reach[0] = reach;
    }
    Ok(())
}

fn append_transformed(
    topology: &Topology,
    opacity: f32,
    transform: Mat4,
    nodes: &mut Vec<Node>,
    triangles: &mut Vec<Triangle>,
) -> Result<f32, String> {
    if !topology
        .triangles
        .iter()
        .any(|triangle| triangle.a_solid[3] > 0.0)
    {
        return Ok(0.0);
    }
    let node_base = u32::try_from(nodes.len())
        .map_err(|error| format!("Posed visibility node range exceeds u32: {error}"))?;
    let triangle_base = u32::try_from(triangles.len())
        .map_err(|error| format!("Posed visibility triangle range exceeds u32: {error}"))?;
    if node_base >= 16_777_214 {
        return Err("Posed visibility root exceeds exact float indexing".into());
    }
    for source in &topology.nodes {
        let mut node = *source;
        let bounds = crate::engine::render::common::props::transform_bounds(
            &Aabb {
                min: node.minimum,
                max: node.maximum,
            },
            &transform,
        );
        node.minimum = bounds.min;
        node.maximum = bounds.max;
        node.first = node.first.saturating_add(if node.count == 0 {
            node_base
        } else {
            triangle_base
        });
        node.escape = node.escape.saturating_add(node_base);
        nodes.push(node);
    }
    for source in &topology.triangles {
        let point = transform.transform_point3(Vec3::from_slice(&source.a_solid[..3]));
        let edge0 = transform.transform_vector3(Vec3::from_slice(&source.edge0[..3]));
        let edge1 = transform.transform_vector3(Vec3::from_slice(&source.edge1[..3]));
        triangles.push(Triangle {
            a_solid: [point.x, point.y, point.z, opacity],
            edge0: [edge0.x, edge0.y, edge0.z, source.edge0[3]],
            edge1: [edge1.x, edge1.y, edge1.z, source.edge1[3]],
        });
    }
    Ok(exact_root(node_base))
}

#[expect(
    clippy::cast_precision_loss,
    clippy::as_conversions,
    reason = "Validated node roots are integers strictly below 2^24 and therefore exactly representable as f32"
)]
const fn exact_root(base: u32) -> f32 {
    base.saturating_add(1) as f32
}

fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    buffer: &mut wgpu::Buffer,
    bytes: &[u8],
    limit: u64,
) -> bool {
    let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
    let changed = buffer.size() < size;
    if changed {
        *buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-posed-visibility-capacity"),
            size: size.checked_next_power_of_two().unwrap_or(size).min(limit),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
    }
    queue.write_buffer(buffer, 0, bytes);
    changed
}

fn storage_fits(nodes: usize, triangles: usize, limit: u64) -> bool {
    [nodes, triangles]
        .into_iter()
        .all(|count| u64::try_from(count).unwrap_or(u64::MAX).saturating_mul(48) <= limit)
}
