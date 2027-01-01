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
    bounds: Option<Aabb>,
    ambient: Option<AmbientStamp>,
}

/// Compare to the placement actually staged. A pure translation can skip
/// ambient computation until a different actor changes pose later.
#[derive(PartialEq)]
struct AmbientStamp {
    key: GeometryKey,
    transform: [u32; 16],
    root: u32,
    offset: u32,
    opacity: u32,
}

struct AmbientInput<'a> {
    character: &'a Character,
    root: f32,
    first: u32,
    end: u32,
    changed: bool,
}

/// A contiguous span of posed actors. A stationary actor between spans
/// keeps both its existing node offsets and its transformed triangles.
#[derive(Default)]
struct GeometryWrite {
    node_base: usize,
    triangle_base: usize,
    nodes: usize,
    triangles: usize,
    actors: Vec<ActorWrite>,
}

struct ActorWrite {
    identity: u64,
    node_base: u32,
    triangle_base: u32,
    transform: Mat4,
    opacity: f32,
}

#[derive(Default)]
struct PreparedGeometry<'a> {
    writes: Vec<GeometryWrite>,
    motion: Option<Aabb>,
    node_count: usize,
    triangle_count: usize,
    materials: Option<Vec<[u32; 4]>>,
    ambient: Vec<AmbientInput<'a>>,
    ambient_count: u32,
}

fn byte_offset<T>(index: usize) -> u64 {
    u64::try_from(index.saturating_mul(size_of::<T>())).unwrap_or(u64::MAX)
}

impl PreparedGeometry<'_> {
    fn begin_write(&mut self) -> Result<&mut GeometryWrite, String> {
        if self
            .writes
            .last()
            .is_none_or(|write| write.node_base.saturating_add(write.nodes) != self.node_count)
        {
            self.writes.push(GeometryWrite {
                node_base: self.node_count,
                triangle_base: self.triangle_count,
                ..GeometryWrite::default()
            });
        }
        self.writes
            .last_mut()
            .ok_or_else(|| "No queued posed geometry".into())
    }
}

pub struct PosedVisibility {
    pub(super) ambient: super::posed_ambient::Ambient,
    pub nodes: wgpu::Buffer,
    pub triangles: wgpu::Buffer,
    pub materials: wgpu::Buffer,
    self_shadows: bool,
    pub generation: u64,
    // Unlike buffer generation, changes for in-place writes and departures.
    pub(super) revision: u64,
    // Changed world-space roots for a single refit. None requires invalidation.
    pub(super) motion: Option<Aabb>,
    pub(super) has_blend: bool,
    pub error: Option<String>,
    pub node_count: usize,
    pub triangle_count: usize,
    keys: Vec<PoseKey>,
    // Runtime storage can move as actors enter and leave. The birth ID
    // survives a relocation and changes on every new incarnation.
    roots: HashMap<u64, f32>,
    ambient_bases: HashMap<u64, f32>,
    geometry: HashMap<u64, GeometryCache>,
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
            revision: 0,
            motion: None,
            has_blend: false,
            error: None,
            node_count: 0,
            triangle_count: 0,
            keys: Vec::new(),
            roots: HashMap::new(),
            ambient_bases: HashMap::new(),
            geometry: HashMap::new(),
        }
    }

    /// The CPU fallback and cavity-normal solver consume these exact local
    /// positions only for the same actor, source asset and animation pose.
    pub(super) fn points_for(&self, character: &Character) -> Option<&[Vec3]> {
        let key = geometry_key(character);
        let cached = self.geometry.get(&key.actor)?;
        (self.error.is_none() && cached.key == key).then_some(cached.geometry.points.as_slice())
    }

    pub fn root_for(&self, character: &crate::engine::render::common::character::Character) -> f32 {
        self.roots
            .get(&character.blood_identity())
            .copied()
            .unwrap_or(0.0)
    }

    pub fn ambient_for(
        &self,
        character: &crate::engine::render::common::character::Character,
    ) -> f32 {
        self.ambient_bases
            .get(&character.blood_identity())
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

    fn admit(
        &self,
        frame: &PreparedGeometry<'_>,
        limit: u64,
        available: u64,
    ) -> Result<(), String> {
        use super::lighting_visibility::{bytes, capacity};
        if frame.materials.is_none()
            && (frame.node_count != self.node_count || frame.triangle_count != self.triangle_count)
        {
            return Err("Posed geometry layout changed without a material rebuild".into());
        }
        let nodes = capacity(
            self.nodes.size(),
            byte_offset::<Node>(frame.node_count),
            limit,
        )?;
        let triangles = capacity(
            self.triangles.size(),
            byte_offset::<Triangle>(frame.triangle_count),
            limit,
        )?;
        let materials = capacity(
            self.materials.size(),
            frame.materials.as_deref().map_or(0, bytes),
            limit,
        )?;
        let ambient = self.ambient.projected_bytes(
            usize::try_from(frame.ambient_count).unwrap_or(usize::MAX),
            limit,
        )?;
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
        let _total = crate::engine::perf::workload::span("pose_total", 1);
        if !scene.real_self_shadows() || diagnostic_mode() == "disabled" {
            if self.node_count != 0 {
                self.revision = self.revision.saturating_add(1);
            }
            self.has_blend = false;
            self.motion = None;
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
        if self.error.is_none() && self.keys == keys && self.self_shadows == self_shadows {
            return;
        }
        self.revision = self.revision.saturating_add(1);
        self.motion = None;
        // Pure translation changes world occlusion, but not the actor's
        // self-occlusion. Pending work still needs the latest world inputs.
        let refresh_ambient = self.error.is_some()
            || self.ambient.pending()
            || self.self_shadows != self_shadows
            || ambient_changed(&self.keys, &keys);
        let paint = self.error.is_some() || materials_changed(&self.keys, &keys);
        self.self_shadows = self_shadows;
        let previous = std::mem::replace(&mut self.keys, keys);
        self.geometry.retain(|_, cached| {
            self.keys
                .iter()
                .any(|key| cached.key.can_refit(&key.geometry))
        });
        self.roots.clear();
        if refresh_ambient {
            self.ambient_bases.clear();
        }
        self.error = None;
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        let frame = match self.gather_geometry(
            characters(),
            self_shadows && refresh_ambient,
            paint.then_some(limit),
            &previous,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                self.error = Some(error);
                self.ambient_bases.clear();
                self.ambient.clear();
                for key in &self.keys {
                    let _old = self.roots.insert(key.geometry.actor, -1.0);
                }
                return;
            }
        };
        if let Err(error) = self.admit(&frame, limit, available) {
            self.error = Some(error);
            self.ambient.clear();
            return;
        }
        if !paint {
            self.motion = frame.motion;
        }
        self.publish_frame(device, queue, frame, refresh_ambient);
    }

    fn publish_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: PreparedGeometry<'_>,
        ambient_changed: bool,
    ) {
        let _work = crate::engine::perf::workload::span("pose_publish", frame.writes.len());
        let PreparedGeometry {
            writes,
            node_count,
            triangle_count,
            motion: _,
            ambient: ambient_inputs,
            ambient_count,
            materials,
        } = frame;
        self.node_count = node_count;
        self.triangle_count = triangle_count;
        let limits = device.limits();
        let limit = limits
            .max_storage_buffer_binding_size
            .min(limits.max_buffer_size);
        if !storage_fits(node_count, triangle_count, limit) {
            self.error = Some("Posed visibility exceeds the current storage binding budget".into());
        }
        if self.error.is_some() {
            self.ambient_bases.clear();
            self.ambient.clear();
            for key in &self.keys {
                let _previous_root = self.roots.insert(key.geometry.actor, -1.0);
            }
            return;
        }
        if node_count == 0 {
            self.ambient.clear();
            return;
        }
        // Membership, asset or material changes repaint every actor in
        // one run. Partial writes always use the previous allocation.
        let mut replaced = false;
        for write in &writes {
            match self.write_geometry(device, queue, write, limit) {
                Ok(grew) => replaced |= grew,
                Err(error) => {
                    self.error = Some(error);
                    self.ambient_bases.clear();
                    self.ambient.clear();
                    self.generation = self.generation.wrapping_add(1);
                    return;
                }
            }
        }
        let changed_materials = materials.is_some_and(|data| {
            upload(
                device,
                queue,
                &mut self.materials,
                0,
                bytemuck::cast_slice(&data),
                limit,
            )
        });
        let changed_ambient =
            ambient_changed && self.prepare_ambient(device, queue, ambient_count, &ambient_inputs);
        if replaced || changed_materials || changed_ambient {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Fill queue-owned staging directly after the whole layout passes
    /// admission. Each view is consumed on drop and belongs to wgpu until
    /// the submitted copy completes. No mapped memory survives this call.
    fn write_geometry(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        write: &GeometryWrite,
        limit: u64,
    ) -> Result<bool, String> {
        let (mut node_view, node_growth) = stage::<Node>(
            device,
            queue,
            &mut self.nodes,
            write.node_base,
            write.nodes,
            limit,
        )?;
        let (mut triangle_view, triangle_growth) = stage::<Triangle>(
            device,
            queue,
            &mut self.triangles,
            write.triangle_base,
            write.triangles,
            limit,
        )?;
        let mut nodes = node_view.slice(..);
        let mut triangles = triangle_view.slice(..);
        let _pack = crate::engine::perf::workload::span("pose_pack", write.triangles);
        let mut jobs = Vec::with_capacity(write.actors.len());
        for actor in &write.actors {
            let topology = &self
                .geometry
                .get(&actor.identity)
                .ok_or("Missing admitted character geometry")?
                .geometry
                .topology;
            let tree = nodes
                .split_off(..topology.nodes.len().saturating_mul(size_of::<Node>()))
                .ok_or("Posed node upload exceeded its range")?;
            let mesh = triangles
                .split_off(
                    ..topology
                        .triangles
                        .len()
                        .saturating_mul(size_of::<Triangle>()),
                )
                .ok_or("Posed triangle upload exceeded its range")?;
            jobs.push((actor, topology, tree, mesh, Ok(())));
        }
        crate::engine::runtime_work::for_each_mut(
            &mut jobs,
            pose_threshold(write.triangles, 3),
            |(actor, topology, tree, mesh, result)| {
                *result = pack_geometry(actor, topology, tree, mesh);
            },
        );
        for (_, _, _, _, result) in jobs {
            result?;
        }
        if !nodes.is_empty() || !triangles.is_empty() {
            return Err("Posed upload did not fill its admitted range".into());
        }
        Ok(node_growth || triangle_growth)
    }

    fn prepare_ambient(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        count: u32,
        inputs: &[AmbientInput<'_>],
    ) -> bool {
        match self.ambient.prepare(
            device,
            [&self.nodes, &self.triangles, &self.materials],
            count,
            inputs
                .iter()
                .map(|actor| (actor.first..actor.end, actor.changed)),
            |buffer, full| stage_ambient(&self.geometry, inputs, queue, buffer, full),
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
        characters: impl Iterator<Item = &'a Character> + Clone,
        refresh_ambient: bool,
        paint_limit: Option<u64>,
        previous: &[PoseKey],
    ) -> Result<PreparedGeometry<'a>, String> {
        let mut frame = PreparedGeometry::default();
        let mut materials = paint_limit.map(PoseMaterials::new).transpose()?;
        self.refit_many(characters.clone())?;
        for (index, character) in characters.enumerate() {
            let dirty = materials.is_some() || self.keys.get(index) != previous.get(index);
            let identity = character.blood_identity();
            self.cache_geometry(character)?;
            let cached = self
                .geometry
                .get_mut(&identity)
                .ok_or("Current character visibility cache is unavailable")?;
            if let Some(data) = &mut materials {
                cached.geometry.paint(character, data)?;
            }
            let topology = &cached.geometry.topology;
            let root = plan_transform(topology, character, &mut frame, dirty)?;
            if dirty {
                let new = topology.nodes.first().filter(|_| root > 0.0).map(|node| {
                    crate::engine::render::common::props::transform_bounds(
                        &Aabb {
                            min: node.minimum,
                            max: node.maximum,
                        },
                        &character.transform(),
                    )
                });
                for region in cached.bounds.into_iter().chain(new) {
                    frame.motion = Some(frame.motion.map_or(region, |old| old.union(&region)));
                }
                cached.bounds = new;
            }
            let _previous_root = self.roots.insert(identity, root);
            if root > 0.0 && refresh_ambient {
                let first = frame.ambient_count;
                let _previous_base = self.ambient_bases.insert(identity, exact_root(first));
                frame.ambient_count = first.saturating_add(
                    u32::try_from(character.asset().model.vertices.len())
                        .map_err(|error| error.to_string())?,
                );
                if frame.ambient_count >= 16_777_214 {
                    return Err("Posed ambient vertex range exceeds exact indexing".into());
                }
                let stamp = AmbientStamp {
                    key: cached.key,
                    transform: character.transform().to_cols_array().map(f32::to_bits),
                    root: root.to_bits(),
                    offset: first,
                    opacity: character.opacity().to_bits(),
                };
                let changed = materials.is_some() || cached.ambient.as_ref() != Some(&stamp);
                cached.ambient = Some(stamp);
                frame.ambient.push(AmbientInput {
                    character,
                    root,
                    first,
                    end: frame.ambient_count,
                    changed,
                });
            }
        }
        if let Some(data) = materials {
            self.has_blend = data.has_blend();
            frame.materials = Some(data.finish());
        }
        Ok(frame)
    }

    /// Refit only independent existing layouts on the bounded pool. Fresh
    /// layouts, paint, GPU offsets, error selection and publication all remain
    /// in scene order. Small scenes avoid both the pool and the work list.
    fn refit_many<'a>(
        &mut self,
        characters: impl Iterator<Item = &'a Character>,
    ) -> Result<(), String> {
        const MIN_ACTORS: usize = 4;
        if self.geometry.len() < MIN_ACTORS {
            return Ok(());
        }
        let mut jobs = Vec::new();
        let mut points = 0_usize;
        for character in characters {
            let key = geometry_key(character);
            if self
                .geometry
                .get(&key.actor)
                .is_some_and(|current| current.key != key && current.key.can_refit(&key))
                && let Some(cache) = self.geometry.remove(&key.actor)
            {
                points = points.saturating_add(cache.geometry.points.len());
                jobs.push((character, key, cache, Ok(())));
            }
        }
        let _batch = crate::engine::perf::workload::span("refit_batch", points);
        let threshold = pose_threshold(points, MIN_ACTORS);
        crate::engine::runtime_work::for_each_mut(
            &mut jobs,
            threshold,
            |(character, _, cache, result)| {
                *result = cache.geometry.refit(character);
            },
        );
        for (_, key, mut cache, result) in jobs {
            result?;
            cache.key = key;
            drop(self.geometry.insert(key.actor, cache));
        }
        Ok(())
    }

    fn cache_geometry(&mut self, character: &Character) -> Result<(), String> {
        let key = geometry_key(character);
        let identity = key.actor;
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
                // Retention above guarantees the asset is still live. New
                // actors are painted independently after this refit.
                let layout = self
                    .geometry
                    .values()
                    .find(|cached| cached.key.asset == key.asset)
                    .map(|cached| &cached.geometry);
                let geometry = super::posed_topology::Geometry::new(character, layout)?;
                drop(self.geometry.insert(
                    identity,
                    GeometryCache {
                        key,
                        geometry,
                        bounds: None,
                        ambient: None,
                    },
                ));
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

/// Split only sufficiently large, independent spans. Each job receives
/// disjoint queue memory. Submission and error selection stay in scene order.
const fn pose_threshold(size: usize, actors: usize) -> usize {
    if size >= 12_000 { actors } else { usize::MAX }
}

fn pack_geometry(
    actor: &ActorWrite,
    topology: &Topology,
    nodes: &mut wgpu::wgt::WriteOnly<'_, [u8]>,
    triangles: &mut wgpu::wgt::WriteOnly<'_, [u8]>,
) -> Result<(), String> {
    let &ActorWrite {
        node_base,
        triangle_base,
        transform,
        opacity,
        identity: _,
    } = actor;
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
        nodes
            .split_off(..size_of::<Node>())
            .ok_or("Posed node upload exceeded its range")?
            .copy_from_slice(bytemuck::bytes_of(&node));
    }
    for source in &topology.triangles {
        let point = transform.transform_point3(Vec3::from_slice(&source.a_solid[..3]));
        let edge0 = transform.transform_vector3(Vec3::from_slice(&source.edge0[..3]));
        let edge1 = transform.transform_vector3(Vec3::from_slice(&source.edge1[..3]));
        let triangle = Triangle {
            a_solid: [point.x, point.y, point.z, opacity],
            edge0: [edge0.x, edge0.y, edge0.z, source.edge0[3]],
            edge1: [edge1.x, edge1.y, edge1.z, source.edge1[3]],
        };
        triangles
            .split_off(..size_of::<Triangle>())
            .ok_or("Posed triangle upload exceeded its range")?
            .copy_from_slice(bytemuck::bytes_of(&triangle));
    }
    Ok(())
}

fn stage_ambient(
    geometry: &HashMap<u64, GeometryCache>,
    inputs: &[AmbientInput<'_>],
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    full: bool,
) -> Result<(), String> {
    use super::posed_ambient::Vertex;
    // Keep stable vertex addresses so unchanged actors can retain both
    // their input and their last completed self-occlusion result.
    for run in inputs.chunk_by(|a, b| full || a.changed == b.changed) {
        let Some(first) = run.first().filter(|actor| full || actor.changed) else {
            continue;
        };
        let offset = byte_offset::<Vertex>(usize::try_from(first.first).unwrap_or(usize::MAX));
        let count = run.iter().fold(0_usize, |sum, actor| {
            sum.saturating_add(actor.character.asset().model.vertices.len())
        });
        let size = wgpu::BufferSize::new(byte_offset::<Vertex>(count))
            .ok_or("Empty posed ambient range")?;
        let allocation = crate::engine::perf::workload::span(
            "ambient_write",
            count.saturating_mul(size_of::<Vertex>()),
        );
        let mut view = queue
            .write_buffer_with(buffer, offset, size)
            .ok_or("Cannot stage ambient inputs")?;
        drop(allocation);
        let _pack = crate::engine::perf::workload::span("ambient_pack", count);
        let mut bytes = view.slice(..);
        let mut jobs = Vec::with_capacity(run.len());
        for actor in run {
            let points = &geometry
                .get(&actor.character.blood_identity())
                .ok_or("Missing ambient geometry")?
                .geometry
                .points;
            if points.len() != actor.character.asset().model.vertices.len() {
                return Err("Current posed ambient positions are incomplete".into());
            }
            let out = bytes
                .split_off(..points.len().saturating_mul(size_of::<Vertex>()))
                .ok_or("Ambient range too small")?;
            jobs.push((actor, points, out, Ok(())));
        }
        let minimum = pose_threshold(count, 3);
        crate::engine::runtime_work::for_each_mut(
            &mut jobs,
            minimum,
            |(actor, points, out, result)| {
                *result = fill_ambient(actor.character, points, actor.root, out);
            },
        );
        for (_, _, _, result) in jobs {
            result?;
        }
    }
    Ok(())
}

fn fill_ambient(
    character: &Character,
    points: &[Vec3],
    root: f32,
    output: &mut wgpu::wgt::WriteOnly<'_, [u8]>,
) -> Result<(), String> {
    use super::posed_ambient::Vertex;
    let model = &character.asset().model;
    let transform = character.transform();
    let normal_transform = transform.inverse().transpose();
    let (scale, rotation, _translation) = transform.to_scale_rotation_translation();
    let uniform_scale = scale.abs().max_element().max(1.0e-6);
    // Queue-owned memory is write-only. Compute the exact world-space
    // extent before writing each vertex once.
    let mut bounds = Aabb::EMPTY;
    for &point in points {
        bounds.expand(transform.transform_point3(point).to_array());
    }
    let reach = ambient_reach(&bounds);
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
        let normal = normal_transform
            .transform_vector3(Vec3::from_array(vertex.normal.map_or([0.0; 3], |normal| {
                normals.skin_normal(joints, weights, normal)
            })))
            .normalize_or_zero();
        let packed = Vertex {
            position_root: [point.x, point.y, point.z, root],
            normal_scale: [normal.x, normal.y, normal.z, uniform_scale],
            rotation: rotation.to_array(),
            reach: [reach, 0.0, 0.0, 0.0],
        };
        output
            .split_off(..size_of::<Vertex>())
            .ok_or("Truncated ambient input")?
            .copy_from_slice(bytemuck::bytes_of(&packed));
    }
    Ok(())
}

fn plan_transform(
    topology: &Topology,
    character: &Character,
    frame: &mut PreparedGeometry<'_>,
    dirty: bool,
) -> Result<f32, String> {
    if !topology
        .triangles
        .iter()
        .any(|triangle| triangle.a_solid[3] > 0.0)
    {
        return Ok(0.0);
    }
    let node_base = u32::try_from(frame.node_count)
        .map_err(|error| format!("Posed visibility node range exceeds u32: {error}"))?;
    let triangle_base = u32::try_from(frame.triangle_count)
        .map_err(|error| format!("Posed visibility triangle range exceeds u32: {error}"))?;
    if node_base >= 16_777_214 {
        return Err("Posed visibility root exceeds exact float indexing".into());
    }
    if dirty {
        let write = frame.begin_write()?;
        write.nodes = write.nodes.saturating_add(topology.nodes.len());
        write.triangles = write.triangles.saturating_add(topology.triangles.len());
        write.actors.push(ActorWrite {
            identity: character.blood_identity(),
            node_base,
            triangle_base,
            transform: character.transform(),
            opacity: character.opacity(),
        });
    }
    frame.node_count = frame.node_count.saturating_add(topology.nodes.len());
    frame.triangle_count = frame
        .triangle_count
        .saturating_add(topology.triangles.len());
    Ok(exact_root(node_base))
}

#[expect(
    clippy::cast_precision_loss,
    clippy::as_conversions,
    reason = "Validated node roots are integers strictly below 2^24 and therefore exactly representable as f32"
)]
pub(super) const fn exact_root(base: u32) -> f32 {
    base.saturating_add(1) as f32
}

fn upload(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    buffer: &mut wgpu::Buffer,
    offset: u64,
    bytes: &[u8],
    limit: u64,
) -> bool {
    let _work = crate::engine::perf::workload::span("pose_write", bytes.len());
    let size = offset.saturating_add(u64::try_from(bytes.len()).unwrap_or(u64::MAX));
    let changed = ensure_capacity(device, buffer, size, limit);
    queue.write_buffer(buffer, offset, bytes);
    changed
}

fn stage<T>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    buffer: &mut wgpu::Buffer,
    first: usize,
    count: usize,
    limit: u64,
) -> Result<(wgpu::QueueWriteBufferView, bool), String> {
    let _work =
        crate::engine::perf::workload::span("pose_write", count.saturating_mul(size_of::<T>()));
    let offset = byte_offset::<T>(first);
    let bytes = wgpu::BufferSize::new(byte_offset::<T>(count)).ok_or("Empty pose upload")?;
    let size = offset
        .checked_add(bytes.get())
        .filter(|size| *size <= limit)
        .ok_or("Posed buffer limit exceeded")?;
    let changed = ensure_capacity(device, buffer, size, limit);
    let view = queue
        .write_buffer_with(buffer, offset, bytes)
        .ok_or("Could not stage posed geometry")?;
    Ok((view, changed))
}

fn ensure_capacity(
    device: &wgpu::Device,
    buffer: &mut wgpu::Buffer,
    size: u64,
    limit: u64,
) -> bool {
    let changed = buffer.size() < size;
    if changed {
        *buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-posed-visibility-capacity"),
            size: size.checked_next_power_of_two().unwrap_or(size).min(limit),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
    }
    changed
}

fn storage_fits(nodes: usize, triangles: usize, limit: u64) -> bool {
    [nodes, triangles]
        .into_iter()
        .all(|count| u64::try_from(count).unwrap_or(u64::MAX).saturating_mul(48) <= limit)
}
