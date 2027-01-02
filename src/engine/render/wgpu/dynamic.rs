//! Dynamic object upload, placement and visibility.
//!
//! The neutral scene supplies geometry and material slots. Moving an object
//! updates its transform and shadow bounds while keeping immutable meshes
//! resident. The fragment shader evaluates the current lighting field.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use super::environment::{EnvironmentBindings, Receiver, SharedEnvironment};
use super::lighting::entities::{Caster, Rigid, Subject};
use super::material::{EmissionRecord, GpuMaterial};
use super::texture::{CacheOutcome, GpuTexture, TextureCache};
use super::world::{EnvironmentUniform, WORLD_VERTEX_STRIDE, WorldVertex};
use crate::engine::materials::{MaterialEmission, TextureOrigin};
use crate::engine::quality::{TextureClass, TextureQuality};
use crate::engine::render::common::dynamic::{DynamicId, DynamicMesh, DynamicObject, DynamicScene};
use crate::engine::render::common::materials::BatchPass;
use crate::engine::spatial::Aabb;

fn mesh_id(mesh: &Arc<DynamicMesh>) -> usize {
    Arc::as_ptr(mesh).addr()
}

fn vertex_bytes(mesh: &DynamicMesh) -> u64 {
    u64::try_from(mesh.vertices.len())
        .unwrap_or(u64::MAX)
        .saturating_mul(WORLD_VERTEX_STRIDE)
        .max(4)
}

fn index_bytes(mesh: &DynamicMesh) -> u64 {
    u64::try_from(mesh.indices.len())
        .unwrap_or(u64::MAX)
        .saturating_mul(2)
        .saturating_add(3)
        & !3
}

fn geometry_bytes(mesh: &DynamicMesh) -> u64 {
    vertex_bytes(mesh).saturating_add(index_bytes(mesh).max(4))
}

#[derive(Clone)]
pub(super) struct GeometryBuffers {
    vertex: wgpu::Buffer,
    index: wgpu::Buffer,
}

impl GeometryBuffers {
    fn new(device: &wgpu::Device, mesh: &DynamicMesh) -> Self {
        Self {
            vertex: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("places-wgpu-dynamic-vertices"),
                size: vertex_bytes(mesh),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            index: super::world::staged_index_buffer(
                device,
                mesh.indices.len(),
                "places-wgpu-dynamic-indices",
            ),
        }
    }
}

/// An exact destination plan and a cursor for at most one transfer window
/// per step. Nothing allocates until the renderer admits the whole plan.
pub(super) struct GeometryUpload {
    wanted: HashSet<usize>,
    sources: VecDeque<Arc<DynamicMesh>>,
    buffers: HashMap<usize, GeometryBuffers>,
    destination_bytes: u64,
    allocated_bytes: u64,
    vertex: usize,
    index: usize,
}

impl GeometryUpload {
    pub fn plan(
        scene: &DynamicScene,
        reuse: Option<&WgpuDynamic>,
        max_buffer: u64,
    ) -> Result<Self, String> {
        Self::plan_meshes(
            scene.objects().iter().map(DynamicObject::mesh),
            reuse,
            max_buffer,
        )
    }

    pub fn plan_meshes<'a>(
        meshes: impl Iterator<Item = &'a Arc<DynamicMesh>>,
        reuse: Option<&WgpuDynamic>,
        max_buffer: u64,
    ) -> Result<Self, String> {
        let mut upload = Self {
            wanted: HashSet::new(),
            sources: VecDeque::new(),
            buffers: HashMap::new(),
            destination_bytes: 0,
            allocated_bytes: 0,
            vertex: 0,
            index: 0,
        };
        let existing: HashSet<_> = reuse
            .into_iter()
            .flat_map(|gpu| gpu.meshes.iter().map(|mesh| mesh_id(&mesh.source)))
            .collect();
        for mesh in meshes {
            let id = mesh_id(mesh);
            if !upload.wanted.insert(id) || existing.contains(&id) {
                continue;
            }
            if vertex_bytes(mesh).max(index_bytes(mesh).max(4)) > max_buffer {
                return Err(format!(
                    "Dynamic mesh {} exceeds the device buffer limit",
                    mesh.model_path
                ));
            }
            upload.destination_bytes = upload
                .destination_bytes
                .saturating_add(geometry_bytes(mesh));
            upload.sources.push_back(Arc::clone(mesh));
        }
        Ok(upload)
    }

    pub const fn destination_bytes(&self) -> u64 {
        self.destination_bytes
    }

    pub const fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
    }

    pub const fn ready(&self) -> bool {
        self.sources.is_empty()
    }

    pub fn matches(&self, scene: &DynamicScene) -> bool {
        self.wanted
            == scene
                .objects()
                .iter()
                .map(|object| mesh_id(object.mesh()))
                .collect()
    }

    pub fn retiring_bytes(&self, old: &WgpuDynamic) -> u64 {
        old.meshes
            .iter()
            .filter(|mesh| !self.wanted.contains(&mesh_id(&mesh.source)))
            .fold(0_u64, |total, mesh| {
                total.saturating_add(geometry_bytes(&mesh.source))
            })
    }

    pub fn inherit_buffers(&mut self, gpu: &WgpuDynamic) {
        for mesh in &gpu.meshes {
            let id = mesh_id(&mesh.source);
            if self.wanted.contains(&id) {
                let _retained = self.buffers.entry(id).or_insert_with(|| GeometryBuffers {
                    vertex: mesh.vertex_buffer.clone(),
                    index: mesh.index_buffer.clone(),
                });
            }
        }
    }

    /// Bytes of already allocated destinations that the next plan won't use.
    pub fn abandoned_bytes(&self, next: &Self) -> u64 {
        self.buffers
            .iter()
            .filter(|(id, _)| !next.wanted.contains(id))
            .fold(0_u64, |bytes, (_, buf)| {
                bytes
                    .saturating_add(buf.vertex.size())
                    .saturating_add(buf.index.size())
            })
    }

    /// Transfer pending ownership without repeating completed copies. The
    /// prior partial mesh, if still wanted, keeps its offsets and goes first.
    /// The renderer retains its in-flight fence across the handoff.
    pub fn reuse_staged(&mut self, previous: Self) {
        let partial = previous.sources.front().map(mesh_id);
        // Preserve the proposed mesh order, not hash-table iteration order.
        let mut previous_buffers = previous.buffers;
        for mesh in &self.sources {
            let id = mesh_id(mesh);
            if let Some(buffers) = previous_buffers.remove(&id) {
                self.allocated_bytes = self
                    .allocated_bytes
                    .saturating_add(buffers.vertex.size())
                    .saturating_add(buffers.index.size());
                let _new = self.buffers.insert(id, buffers);
            }
        }
        self.sources.retain(|mesh| {
            let id = mesh_id(mesh);
            Some(id) == partial || !self.buffers.contains_key(&id)
        });
        if let Some(index) = self
            .sources
            .iter()
            .position(|mesh| Some(mesh_id(mesh)) == partial)
            && let Some(mesh) = self.sources.remove(index)
        {
            self.sources.push_front(mesh);
            self.vertex = previous.vertex;
            self.index = previous.index;
        }
    }

    /// Check destinations before replacing any live draw state.
    pub fn has_ready_buffers(&self, retained: Option<&WgpuDynamic>) -> bool {
        if !self.ready() {
            return false;
        }
        let retained_ids: HashSet<_> = retained
            .into_iter()
            .flat_map(|gpu| gpu.meshes.iter().map(|mesh| mesh_id(&mesh.source)))
            .collect();
        self.wanted
            .iter()
            .all(|id| self.buffers.contains_key(id) || retained_ids.contains(id))
    }

    pub fn allows(&self, mesh: &Arc<DynamicMesh>) -> bool {
        self.wanted.contains(&mesh_id(mesh))
    }

    pub fn finish(self) -> (HashSet<usize>, HashMap<usize, GeometryBuffers>) {
        (self.wanted, self.buffers)
    }

    /// Queue at most `PREPARED_COPY_BYTES` of 4-byte-aligned writes. The
    /// renderer owns the fence and won't reuse the window until retirement.
    pub fn advance(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<bool, GeometryCopyError> {
        let mut remaining = super::texture::PREPARED_COPY_BYTES;
        for _ in 0_u8..32 {
            let Some(mesh) = self.sources.front() else {
                break;
            };
            let buffers = self.buffers.entry(mesh_id(mesh)).or_insert_with(|| {
                self.allocated_bytes = self.allocated_bytes.saturating_add(geometry_bytes(mesh));
                GeometryBuffers::new(device, mesh)
            });
            if self.vertex < mesh.vertices.len() {
                let end = self
                    .vertex
                    .saturating_add(
                        usize::try_from(remaining.saturating_div(WORLD_VERTEX_STRIDE))
                            .map_err(GeometryCopyError::Conversion)?,
                    )
                    .min(mesh.vertices.len());
                if end == self.vertex {
                    break;
                }
                let vertices: Vec<_> = mesh
                    .vertices
                    .get(self.vertex..end)
                    .ok_or(GeometryCopyError::Range)?
                    .iter()
                    .copied()
                    .map(WorldVertex::from)
                    .collect();
                let bytes: &[u8] = bytemuck::cast_slice(&vertices);
                let offset = u64::try_from(self.vertex)
                    .ok()
                    .and_then(|cursor| cursor.checked_mul(WORLD_VERTEX_STRIDE))
                    .ok_or(GeometryCopyError::Size)?;
                let size = u64::try_from(bytes.len()).map_err(GeometryCopyError::Conversion)?;
                remaining = remaining.checked_sub(size).ok_or(GeometryCopyError::Size)?;
                queue.write_buffer(&buffers.vertex, offset, bytes);
                self.vertex = end;
                if end < mesh.vertices.len() {
                    break;
                }
            }
            if self.index < mesh.indices.len() {
                let end = self
                    .index
                    .saturating_add(
                        usize::try_from(remaining.saturating_div(4).saturating_mul(2))
                            .map_err(GeometryCopyError::Conversion)?,
                    )
                    .min(mesh.indices.len());
                if end == self.index {
                    break;
                }
                let count = u64::try_from(
                    end.checked_sub(self.index)
                        .ok_or(GeometryCopyError::Range)?,
                )
                .map_err(GeometryCopyError::Conversion)?;
                let size = count
                    .checked_mul(2)
                    .and_then(|bytes| bytes.checked_next_multiple_of(4))
                    .ok_or(GeometryCopyError::Size)?;
                remaining = remaining.checked_sub(size).ok_or(GeometryCopyError::Size)?;
                super::world::write_index_slice(
                    queue,
                    &buffers.index,
                    &mesh.indices,
                    self.index,
                    end,
                );
                self.index = end;
                if end < mesh.indices.len() {
                    break;
                }
            }
            let _finished = self.sources.pop_front();
            self.vertex = 0;
            self.index = 0;
        }
        Ok(remaining != super::texture::PREPARED_COPY_BYTES)
    }
}

#[derive(Debug)]
pub(super) enum GeometryCopyError {
    Range,
    Size,
    Conversion(std::num::TryFromIntError),
}

impl std::fmt::Display for GeometryCopyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Range => "dynamic geometry copy cursor falls outside the source mesh",
            Self::Size => "dynamic geometry copy cannot fit the reserved transfer window",
            Self::Conversion(error) => {
                return write!(
                    formatter,
                    "dynamic geometry copy size conversion failed: {error}"
                );
            }
        })
    }
}

/// One distinct model uploaded in model space.
struct DynamicMeshGpu {
    source: Arc<DynamicMesh>,
    shadow: Option<Rigid>,
    vertex_buffer: wgpu::Buffer,
    index_buffer: wgpu::Buffer,
    vertex_count: u32,
    index_count: u32,
    /// GPU sheet per model texture.
    textures: Vec<Arc<GpuTexture>>,
    uv_masks: Vec<Option<Arc<GpuTexture>>>,
    /// One entry per drawable primitive.
    submeshes: Vec<DynamicSubmeshGpu>,
}

/// One primitive of a dynamic model.
#[derive(Clone, Copy)]
struct DynamicSubmeshGpu {
    double_sided: bool,
    /// Shared scalar material response for every mesh route.
    response: crate::engine::materials::MaterialResponse,
    /// Index into [`DynamicMeshGpu::textures`].
    texture: usize,
    /// This primitive's own emission, before any object override.
    emission: MaterialEmission,
    /// The material's alpha contract.
    alpha: crate::engine::materials::MaterialAlpha,
    /// The draw pass the alpha contract puts this primitive in.
    pass: BatchPass,
    /// Index into the mesh's texture list of the emission mask, if authored.
    mask: Option<usize>,
    first_index: u32,
    index_count: u32,
}

/// One live object's GPU state.
struct DynamicObjectGpu {
    id: DynamicId,
    visible: bool,
    occludes: bool,
    diagnostic_hidden: bool,
    culling_reflected: Option<bool>,
    probe_scale: f32,
    /// Slot into [`WgpuDynamic::meshes`].
    mesh: usize,
    /// This object's model transform and shared atmosphere.
    environment: EnvironmentBindings,
    /// World-space bounds from the last [`WgpuDynamic::sync_geometry`].
    world_bounds: Aabb,
    /// Indices into [`WgpuDynamic::materials`], one per mesh submesh.
    materials: Vec<usize>,
    /// True per submesh after the object's emission override is applied.
    emissive: Vec<bool>,
    albedo_tint: [f32; 3],
    emission: Option<MaterialEmission>,
    emission_scale: f32,
}

fn rigid_environment(base: &EnvironmentUniform, object: &DynamicObject) -> EnvironmentUniform {
    let mut uniform = base.with_model(object.transform());
    uniform.local_probes = local_probes(object);
    uniform
}

fn local_probes(object: &DynamicObject) -> u32 {
    u32::from(crate::engine::lighting::indirect::small_receiver(
        object.mesh().bounds,
        object.scale(),
    ))
}

/// What one dynamic upload or frame did, as plain counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct DynamicGpuStats {
    /// Distinct models uploaded.
    pub meshes: usize,
    /// Geometry allocations in the latest membership publication.
    pub mesh_uploads: usize,
    /// Object material/environment allocations in that publication.
    pub object_uploads: usize,
    /// Live objects.
    pub objects: usize,
    /// Unculled per-object primitive ranges; actual commands are reported by `RenderStats`.
    pub draws: usize,
    /// Distinct vertices the scene draws, summed over objects.
    pub vertices: usize,
    /// Vertex bytes resident.
    pub vertex_bytes: usize,
    /// Index bytes resident.
    pub index_bytes: usize,
    /// Model sheets uploaded this level load.
    pub texture_uploads: usize,
    /// Model sheets the cache already held.
    pub texture_cache_hits: usize,
}

/// Every dynamic object the level draws.
#[derive(Default)]
pub struct WgpuDynamic {
    environment: SharedEnvironment,
    groups_dirty: bool,
    meshes: Vec<DynamicMeshGpu>,
    objects: Vec<DynamicObjectGpu>,
    materials: Vec<GpuMaterial>,
    stats: DynamicGpuStats,
    instance_groups: Vec<RigidInstanceGroup>,
    /// Current submission owner for each object, independent of draw order.
    instance_slots: Vec<Option<usize>>,
}

/// The mesh fixes texture bindings, alpha and primitive order. All remaining
/// material overrides must match, including signed zero in the uploaded values.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct InstanceKey {
    mesh: usize,
    occludes: bool,
    reflected: Option<bool>,
    tint: [u32; 3],
    emission: Option<([u32; 3], u32, Option<u32>)>,
    scale: u32,
    local_probes: u32,
}

impl DynamicObjectGpu {
    fn instance_key(&self) -> InstanceKey {
        InstanceKey {
            mesh: self.mesh,
            occludes: self.occludes,
            reflected: self.culling_reflected,
            tint: self.albedo_tint.map(f32::to_bits),
            emission: self
                .emission
                .map(|e| (e.color.map(f32::to_bits), e.intensity.to_bits(), e.mask)),
            scale: self.emission_scale.to_bits(),
            local_probes: self.environment.uploaded_uniform().local_probes,
        }
    }
}

/// Preserve the allocation across temporary overrides. A diverging member
/// draws independently without disabling the other copies of this mesh.
pub struct RigidInstanceGroup {
    source: Arc<DynamicMesh>,
    member_ids: Vec<DynamicId>,
    members: Vec<usize>,
    key: InstanceKey,
    pub objects: Vec<usize>,
    environment: EnvironmentBindings,
    pub instances: super::prop_instances::DynamicInstances,
}

pub struct DynamicSubmission<'a> {
    pub object: usize,
    pub group: Option<(usize, &'a RigidInstanceGroup)>,
    pub bounds: Aabb,
    pub environment: &'a wgpu::BindGroup,
}

fn same_fragment_environment(a: &EnvironmentUniform, b: &EnvironmentUniform) -> bool {
    // Instances supply their own transform and probe slot. All members
    // must still agree on the fragment lighting path.
    let fragment = std::mem::offset_of!(EnvironmentUniform, posed_root);
    let slot = std::mem::offset_of!(EnvironmentUniform, entity_slot);
    let shared = std::mem::offset_of!(EnvironmentUniform, planar_matrix);
    (a.entity_slot == 0) == (b.entity_slot == 0)
        && bytemuck::bytes_of(a).get(fragment..slot) == bytemuck::bytes_of(b).get(fragment..slot)
        && bytemuck::bytes_of(a).get(shared..) == bytemuck::bytes_of(b).get(shared..)
}

/// The renderer state a dynamic upload needs: the shared texture cache, the
/// material and environment layouts, fog and the reflection views
/// the environment binds.
pub struct DynamicUploadContext<'a> {
    pub world_scene: bool,
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub cache: &'a mut TextureCache,
    pub material_layout: &'a wgpu::BindGroupLayout,
    pub environment_layout: &'a wgpu::BindGroupLayout,
    pub caustics: &'a super::caustics::Caustics,
    /// Shared level environment for per-object transforms.
    pub environment: EnvironmentUniform,
    /// Bounded live reflection views.
    pub probes: &'a [&'a wgpu::TextureView],
    pub planar: &'a wgpu::TextureView,
    pub probe_fallback: &'a wgpu::TextureView,
    pub planar_fallback: &'a wgpu::TextureView,
    pub level: TextureQuality,
}

impl WgpuDynamic {
    /// Uploads every mesh and object of one scene.
    ///
    /// Called after the level's static resources exist, once per dynamic
    /// spawn. An empty scene produces an empty value.
    #[must_use]
    // One cohesive level upload: the per-model loop and the per-object loop
    // share the same counters and context.
    #[expect(
        clippy::too_many_lines,
        reason = "One cohesive level upload: the per-model loop and the per-object loop share the same counters and context."
    )]
    pub(super) fn upload(
        ctx: &mut DynamicUploadContext<'_>,
        scene: &DynamicScene,
        previous: Option<Self>,
        mut buffers: HashMap<usize, GeometryBuffers>,
        admitted: Option<&HashSet<usize>>,
    ) -> Self {
        let mut timer = crate::engine::perf::loading::StageTimer::new("dynamic-upload");
        let mut value = Self::default();
        if scene.is_empty() {
            return value;
        }
        // Source Arcs keep identities alive while old slots are reconciled.
        // Only live meshes survive; registered but unused neutral slots cost no GPU memory.
        let old = previous.unwrap_or_default();
        let mut old_meshes: HashMap<_, _> = old
            .meshes
            .into_iter()
            .map(|mesh| (Arc::as_ptr(&mesh.source).addr(), mesh))
            .collect();
        let mut old_objects: HashMap<_, _> = old
            .objects
            .into_iter()
            .map(|object| (object.id, object))
            .collect();
        let mut old_materials: Vec<_> = old.materials.into_iter().map(Some).collect();
        value.instance_groups = old.instance_groups;
        value.environment = old.environment;
        let mut mesh_slots = HashMap::new();
        for object in scene.objects() {
            let mesh = object.mesh();
            let identity = Arc::as_ptr(mesh).addr();
            if mesh_slots.contains_key(&identity)
                || admitted.is_some_and(|ids| !ids.contains(&identity))
            {
                continue;
            }
            if let Some(retained) = old_meshes.remove(&identity) {
                let _previous = mesh_slots.insert(identity, value.meshes.len());
                value.meshes.push(retained);
                continue;
            }
            let Some(mesh_buffers) = buffers.remove(&identity) else {
                crate::engine::logging::warn(format!(
                    "Dynamic mesh {} has no prepared buffers",
                    mesh.model_path
                ));
                continue;
            };
            let _previous = mesh_slots.insert(identity, value.meshes.len());
            value.stats.mesh_uploads = value.stats.mesh_uploads.saturating_add(1);
            let mut mesh_timer = crate::engine::perf::loading::StageTimer::new("dynamic-mesh");
            let mut textures: Vec<Arc<GpuTexture>> = Vec::with_capacity(mesh.textures.len());
            for (index, image) in mesh.textures.iter().enumerate() {
                if super::material::ultraviolet_only_texture(
                    index,
                    mesh.submeshes.iter().map(|part| {
                        (
                            part.texture,
                            part.emission.mask,
                            part.response.fluorescence.mask,
                        )
                    }),
                ) {
                    textures.push(ctx.cache.fallback());
                    continue;
                }
                let logical = ctx.cache.model_image_key(image);
                let (outcome, texture) = ctx.cache.get_or_upload_fitted(
                    ctx.device,
                    ctx.queue,
                    &logical,
                    image.as_ref(),
                    TextureClass::Prop,
                    TextureOrigin::Catalog,
                    ctx.level,
                );
                match outcome {
                    CacheOutcome::Uploaded => {
                        value.stats.texture_uploads = value.stats.texture_uploads.saturating_add(1);
                    }
                    CacheOutcome::Reused => {
                        value.stats.texture_cache_hits =
                            value.stats.texture_cache_hits.saturating_add(1);
                    }
                }
                textures.push(texture);
            }
            mesh_timer.step("sheets");
            let uv_masks = mesh
                .textures
                .iter()
                .enumerate()
                .map(|(index, image)| {
                    let slot = u32::try_from(index).unwrap_or(u32::MAX);
                    mesh.submeshes
                        .iter()
                        .any(|submesh| submesh.response.fluorescence.mask == Some(slot))
                        .then(|| {
                            super::material::upload_uv_mask(
                                ctx.device,
                                ctx.queue,
                                ctx.cache,
                                &format!("dynamic:{}:uv", mesh.model_path),
                                image,
                                ctx.level,
                            )
                        })
                })
                .collect();
            mesh_timer.step("masks");
            // Untextured primitives still draw with the asset-backed white
            // fallback; they must not borrow another primitive's texture.
            let white = textures.len();
            textures.push(ctx.cache.fallback());
            let submeshes: Vec<DynamicSubmeshGpu> = mesh
                .submeshes
                .iter()
                .map(|submesh| DynamicSubmeshGpu {
                    double_sided: submesh.double_sided,
                    response: submesh.response,
                    texture: submesh.texture.map_or(white, usize::from).min(white),
                    emission: submesh.emission,
                    alpha: submesh.alpha,
                    pass: BatchPass::of(submesh.alpha),
                    mask: submesh
                        .emission
                        .mask
                        .map(|index| usize::try_from(index).unwrap_or(usize::MAX))
                        .filter(|index| *index < white),
                    first_index: submesh.first_index,
                    index_count: submesh.index_count,
                })
                .collect();
            value.meshes.push(Self::assemble_mesh(
                mesh_buffers,
                mesh,
                textures,
                uv_masks,
                submeshes,
            ));
            mesh_timer.step("buffers");
        }
        timer.step("meshes");
        for object in scene.objects() {
            let Some(mesh_index) = mesh_slots.get(&Arc::as_ptr(object.mesh()).addr()).copied()
            else {
                continue;
            };
            let entity_slot = if ctx.world_scene && object.probe_lit() {
                if object.occludes
                    && let Some(mesh) = value.meshes.get_mut(mesh_index)
                {
                    let _proxy = mesh.shadow.get_or_insert_with(|| Rigid::new(&mesh.source));
                }
                super::lighting::entities::prop_slot(value.objects.len())
            } else {
                0
            };
            if let Some(mut retained) = old_objects.remove(&object.id()).filter(|entry| {
                entry.albedo_tint.map(f32::to_bits) == object.albedo_tint().map(f32::to_bits)
                    && entry.emission == object.emission()
                    && entry.emission_scale.to_bits() == object.emission_scale().to_bits()
            }) {
                retained.mesh = mesh_index;
                retained.occludes = object.occludes;
                retained.environment.set_entity_slot(ctx.queue, entity_slot);
                for slot in &mut retained.materials {
                    if let Some(material) = old_materials.get_mut(*slot).and_then(Option::take) {
                        *slot = value.materials.len();
                        value.materials.push(material);
                    }
                }
                value.objects.push(retained);
                continue;
            }
            value.stats.object_uploads = value.stats.object_uploads.saturating_add(1);
            let mut environment = EnvironmentBindings::new(
                ctx.device,
                ctx.queue,
                ctx.environment_layout,
                ctx.cache,
                ctx.probes,
                ctx.planar,
                ctx.probe_fallback,
                ctx.planar_fallback,
                ctx.caustics,
                &rigid_environment(&ctx.environment, object),
            );
            environment.set_entity_slot(ctx.queue, entity_slot);
            let Some(mesh) = value.meshes.get(mesh_index) else {
                continue;
            };
            let mut materials = Vec::with_capacity(mesh.submeshes.len());
            let mut emissive = Vec::with_capacity(mesh.submeshes.len());
            for submesh in &mesh.submeshes {
                let emission = object.emission().unwrap_or(submesh.emission);
                let mask_texture = submesh
                    .mask
                    .and_then(|index| mesh.textures.get(index).cloned());
                let record = EmissionRecord::material(emission, mask_texture.is_some())
                    .with_scale(object.emission_scale());
                let mask = mask_texture.unwrap_or_else(|| ctx.cache.fallback());
                let uv_mask = submesh
                    .response
                    .fluorescence
                    .mask
                    .and_then(|index| {
                        mesh.uv_masks
                            .get(usize::try_from(index).unwrap_or(usize::MAX))
                    })
                    .and_then(Clone::clone)
                    .unwrap_or_else(|| ctx.cache.fallback());
                value.materials.push(GpuMaterial::model_with_fluorescence(
                    ctx.device,
                    ctx.queue,
                    ctx.material_layout,
                    ctx.cache,
                    &mask,
                    &uv_mask,
                    super::material::ModelMaterial {
                        albedo_tint: object.albedo_tint(),
                        emission: record,
                        alpha: submesh.alpha,
                        response: submesh.response,
                        response_enabled: true,
                        local_probes: false,
                    },
                ));
                materials.push(value.materials.len().saturating_sub(1));
                emissive.push(object.emission_for(submesh.emission).is_emissive());
            }
            value.objects.push(DynamicObjectGpu {
                id: object.id(),
                visible: object.visible(),
                occludes: object.occludes,
                diagnostic_hidden: super::diagnostic_model_hidden(&object.mesh().model_path),
                culling_reflected: super::world::culling_reflected(object.transform()),
                probe_scale: object.scale(),
                mesh: mesh_index,
                environment,
                world_bounds: object.world_bounds(),
                materials,
                emissive,
                albedo_tint: object.albedo_tint(),
                emission: object.emission(),
                emission_scale: object.emission_scale(),
            });
        }
        timer.step("objects");
        value.prepare_instance_groups(ctx);
        value.sync_instance_groups(ctx.queue);
        timer.step("instances");
        value.finish_stats(scene);
        value
    }

    fn prepare_instance_groups(&mut self, ctx: &DynamicUploadContext<'_>) {
        if ctx.device.limits().max_bind_groups < 6 {
            return;
        }
        let specialized = super::world::specialized_instances();
        let mut previous = std::mem::take(&mut self.instance_groups);
        let mut partitions = Vec::<(InstanceKey, Vec<usize>)>::new();
        let mut keys = HashMap::new();
        for (slot, object) in self.objects.iter().enumerate() {
            let Some(mesh) = self.meshes.get(object.mesh) else {
                continue;
            };
            // Cutouts stay on their ordinary specialized path and transparent
            // instances must always join the global back-to-front sort.
            if (specialized && object.culling_reflected.is_none())
                || mesh.submeshes.iter().any(|part| {
                    part.pass == BatchPass::Translucent
                        || (specialized && part.pass != BatchPass::Opaque)
                })
            {
                continue;
            }
            let key = object.instance_key();
            let index = *keys.entry(key).or_insert_with(|| {
                let next = partitions.len();
                partitions.push((key, Vec::new()));
                next
            });
            if let Some((_, members)) = partitions.get_mut(index) {
                members.push(slot);
            }
        }
        self.instance_slots.resize(self.objects.len(), None);
        for (key, objects) in partitions {
            let Some(mesh) = self.meshes.get(key.mesh).filter(|_| objects.len() >= 2) else {
                continue;
            };
            let member_ids: Vec<_> = objects
                .iter()
                .filter_map(|slot| self.objects.get(*slot).map(|object| object.id))
                .collect();
            if let Some(index) = previous.iter().position(|group| {
                Arc::ptr_eq(&group.source, &mesh.source) && group.member_ids == member_ids
            }) {
                let mut retained = previous.remove(index);
                retained.members = objects;
                retained.key = key;
                self.instance_groups.push(retained);
                continue;
            }
            let environment = EnvironmentBindings::new(
                ctx.device,
                ctx.queue,
                ctx.environment_layout,
                ctx.cache,
                ctx.probes,
                ctx.planar,
                ctx.probe_fallback,
                ctx.planar_fallback,
                ctx.caustics,
                &ctx.environment,
            );
            let instances = super::prop_instances::DynamicInstances::new(ctx.device, objects.len());
            self.instance_groups.push(RigidInstanceGroup {
                source: Arc::clone(&mesh.source),
                member_ids,
                key,
                objects: Vec::with_capacity(objects.len()),
                members: objects,
                environment,
                instances,
            });
        }
    }

    fn sync_instance_groups(&mut self, queue: &wgpu::Queue) {
        self.groups_dirty = false;
        self.instance_slots.fill(None);
        for (index, group) in self.instance_groups.iter_mut().enumerate() {
            group.objects.clear();
            let members = group.members.iter().filter_map(|&slot| {
                self.objects
                    .get(slot)
                    .filter(|object| object.visible)
                    .map(|object| (slot, object))
            });
            let Some((_, reference)) = members
                .clone()
                .find(|(_, object)| object.instance_key() == group.key)
                .or_else(|| members.clone().next())
            else {
                continue;
            };
            let uniform = reference.environment.uploaded_uniform();
            let key = reference.instance_key();
            group.objects.extend(members.filter_map(|(slot, object)| {
                (object.instance_key() == key
                    && same_fragment_environment(uniform, object.environment.uploaded_uniform()))
                .then_some(slot)
            }));
            if group.objects.len() < 2 {
                group.objects.clear();
                continue;
            }
            for &slot in &group.objects {
                if let Some(owner) = self.instance_slots.get_mut(slot) {
                    *owner = Some(index);
                }
            }
            let common = uniform.with_model(glam::Mat4::IDENTITY);
            let _stats = group.environment.update(queue, &common);
            group.instances.update(
                queue,
                group.objects.iter().filter_map(|&slot| {
                    self.objects
                        .get(slot)
                        .map(|object| object.environment.uploaded_uniform())
                }),
            );
        }
    }

    pub(super) fn groups(&self) -> &[RigidInstanceGroup] {
        &self.instance_groups
    }

    pub(super) fn occludes(&self, slot: usize) -> bool {
        self.objects.get(slot).is_some_and(|object| {
            object.occludes && object.environment.uploaded_uniform().entity_slot == 0
        })
    }

    pub fn submission(&self, slot: usize) -> Option<DynamicSubmission<'_>> {
        let group = self
            .instance_slots
            .get(slot)
            .copied()
            .flatten()
            .and_then(|index| Some((index, self.instance_groups.get(index)?)));
        if let Some((_, instances)) = group {
            if instances.objects.first() != Some(&slot) {
                return None;
            }
            let (object, bounds) = instances
                .objects
                .iter()
                .find_map(|index| self.world_bounds(*index).map(|bounds| (*index, bounds)))?;
            Some(DynamicSubmission {
                object,
                group,
                bounds,
                environment: instances.environment.bind_group(),
            })
        } else {
            Some(DynamicSubmission {
                object: slot,
                group: None,
                bounds: self.world_bounds(slot)?,
                environment: self.environment(slot)?,
            })
        }
    }

    /// Updates a material variant without recreating model buffers, textures or
    /// bindings. Stable identity prevents a removed scene slot addressing a new
    /// object. The neutral scene remains the source for future level uploads.
    pub fn set_object_emission_scale(
        &mut self,
        queue: &wgpu::Queue,
        id: DynamicId,
        scale: f32,
    ) -> bool {
        if !scale.is_finite() || scale < 0.0 {
            return false;
        }
        let Some((slot, object)) = self
            .objects
            .iter_mut()
            .enumerate()
            .find(|(_, object)| object.id == id)
        else {
            return false;
        };
        if object.emission_scale.to_bits() == scale.to_bits() {
            return true;
        }
        let Some(mesh) = self.meshes.get(object.mesh) else {
            return false;
        };
        for ((material_slot, emissive), submesh) in object
            .materials
            .iter()
            .zip(&mut object.emissive)
            .zip(&mesh.submeshes)
        {
            let Some(material) = self.materials.get_mut(*material_slot) else {
                continue;
            };
            material.write_emission_scale(queue, scale);
            let emission = object.emission.unwrap_or(submesh.emission);
            *emissive = MaterialEmission {
                intensity: emission.intensity * scale,
                ..emission
            }
            .is_emissive();
        }
        object.emission_scale = scale;
        // A controller may write between synchronization and encoding.
        // A repeat change can also bring an independent member back.
        if self.instance_slots.get(slot).is_some_and(Option::is_some) {
            self.sync_instance_groups(queue);
        } else {
            self.groups_dirty = true;
        }
        true
    }

    fn assemble_mesh(
        buffers: GeometryBuffers,
        mesh: &Arc<DynamicMesh>,
        textures: Vec<Arc<GpuTexture>>,
        uv_masks: Vec<Option<Arc<GpuTexture>>>,
        submeshes: Vec<DynamicSubmeshGpu>,
    ) -> DynamicMeshGpu {
        DynamicMeshGpu {
            source: Arc::clone(mesh),
            shadow: None,
            vertex_buffer: buffers.vertex,
            index_buffer: buffers.index,
            vertex_count: u32::try_from(mesh.vertices.len()).unwrap_or(u32::MAX),
            index_count: u32::try_from(mesh.indices.len()).unwrap_or(u32::MAX),
            textures,
            uv_masks,
            submeshes,
        }
    }

    pub(super) fn geometry_bytes(&self) -> u64 {
        self.meshes.iter().fold(0_u64, |total, mesh| {
            total.saturating_add(geometry_bytes(&mesh.source))
        })
    }

    /// Fills the per-frame counters.
    fn finish_stats(&mut self, scene: &DynamicScene) {
        self.stats.meshes = self.meshes.len();
        self.stats.objects = self.objects.len();
        self.stats.draws = scene.draw_count();
        self.stats.vertices = scene.vertex_count();
        let vertex_stride = usize::try_from(WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX);
        self.stats.vertex_bytes = self
            .meshes
            .iter()
            .map(|mesh| {
                usize::try_from(mesh.vertex_count)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(vertex_stride)
            })
            .sum();
        self.stats.index_bytes = self
            .meshes
            .iter()
            .map(|mesh| {
                usize::try_from(mesh.index_count)
                    .unwrap_or(usize::MAX)
                    .saturating_mul(std::mem::size_of::<u16>())
            })
            .sum();
    }

    /// Rewrites only weather, preserving each actor's placement.
    pub fn update_storm(
        &mut self,
        queue: &wgpu::Queue,
        storm: &crate::engine::render::common::storm::StormUniform,
    ) {
        self.environment.set_storm(storm);
        for entry in &mut self.objects {
            entry.environment.update_storm(queue, storm);
        }
        for group in &mut self.instance_groups {
            group.environment.update_storm(queue, storm);
        }
    }

    pub(super) fn probe_receivers(&self) -> impl Iterator<Item = Subject<'_>> {
        self.objects.iter().filter_map(|object| {
            let uniform = object.environment.uploaded_uniform();
            if !object.visible || uniform.entity_slot == 0 {
                return None;
            }
            Some(Subject {
                slot: uniform.entity_slot,
                bounds: object.world_bounds,
                opacity: f32::from(object.occludes),
                caster: self.meshes.get(object.mesh)?.shadow.as_ref().map(|proxy| {
                    Caster::Prop(proxy, glam::Mat4::from_cols_array_2d(&uniform.model))
                }),
            })
        })
    }

    /// Moving world casters, including door leaves. A rotated leaf's broad
    /// bounds conservatively shorten the shadow near its open edge.
    pub(super) fn shadow_blockers(&self) -> impl Iterator<Item = Aabb> + '_ {
        self.objects.iter().enumerate().filter_map(|(i, object)| {
            (object.visible && self.occludes(i)).then_some(object.world_bounds)
        })
    }

    /// Publishes changed transforms and atmosphere, and refreshes culling bounds.
    pub fn sync_geometry(
        &mut self,
        queue: &wgpu::Queue,
        scene: &DynamicScene,
        environment: &EnvironmentUniform,
    ) {
        let _work = crate::engine::perf::workload::span("sync_dynamic", self.objects.len());
        let frame = self.environment.frame(environment);
        for (slot, object) in self.objects.iter_mut().enumerate() {
            let Some(live) = scene
                .objects()
                .get(slot)
                .filter(|live| live.id() == object.id)
                .or_else(|| scene.get(object.id))
            else {
                // A staged replacement can leave an old draw in the table
                // until the copy fence completes. Never apply a different
                // object's pose to it, or draw a despawned object.
                self.groups_dirty |= object.visible;
                object.visible = false;
                continue;
            };
            let visible = live.visible() && !object.diagnostic_hidden;
            let moved = visible && object.environment.moved(live.transform());
            let changed = visible != object.visible || moved;
            self.groups_dirty |= changed;
            object.visible = visible;
            if !visible {
                continue;
            }
            if moved {
                object.world_bounds = live.world_bounds();
                object.culling_reflected = super::world::culling_reflected(live.transform());
            }
            if !moved
                && object.probe_scale.to_bits() == live.scale().to_bits()
                && object.environment.current(frame)
            {
                continue;
            }
            object.probe_scale = live.scale();
            self.groups_dirty |= object.environment.update_receiver(
                queue,
                frame,
                Receiver {
                    model: live.transform(),
                    root: environment.posed_root,
                    ambient: environment.posed_ambient_base,
                    opacity: environment.opacity,
                    local_probes: local_probes(live),
                },
            );
        }
        if self.groups_dirty {
            self.sync_instance_groups(queue);
        }
        self.stats.draws = scene.draw_count();
        self.stats.vertices = scene.vertex_count();
    }

    /// Changes draw visibility without releasing any object or mesh resources.
    /// The next ordinary sync refreshes restored lighting and frame counters.
    pub fn set_object_visible(&mut self, id: DynamicId, visible: bool) -> bool {
        let Some(object) = self.objects.iter_mut().find(|object| object.id == id) else {
            return false;
        };
        let shown = visible && !object.diagnostic_hidden;
        self.groups_dirty |= object.visible != shown;
        object.visible = shown;
        true
    }

    pub(super) fn has_visible_draw(&self, id: DynamicId) -> bool {
        self.objects
            .iter()
            .any(|object| object.id == id && object.visible)
    }

    /// Checks the neutral slot hint against the published GPU object. A
    /// membership edit can temporarily leave their orders out of step.
    pub(super) fn restore_object_visibility_at(&mut self, id: DynamicId, slot: usize) {
        if let Some(object) = self.objects.get_mut(slot).filter(|object| object.id == id) {
            let visible = !object.diagnostic_hidden;
            if object.visible != visible {
                self.groups_dirty = true;
                object.visible = visible;
            }
        } else {
            let _restored = self.set_object_visible(id, true);
        }
    }

    /// The exact uniform last sent for the scene slot.
    #[must_use]
    pub fn diagnostic_uniform(&self, slot: usize) -> Option<&EnvironmentUniform> {
        self.objects
            .get(slot)
            .map(|object| object.environment.uploaded_uniform())
    }

    /// Lighting/model values in the exact CPU mirror of the last GPU upload.
    /// No command submission or GPU readback occurs on this diagnostic path.
    #[must_use]
    pub fn diagnostic_lighting_snapshot(&self, slot: usize) -> Option<serde_json::Value> {
        let uniform = self.diagnostic_uniform(slot)?;
        Some(serde_json::json!({
            "visible": self.objects.get(slot)?.visible,
            "entity_slot": uniform.entity_slot,
            "model": uniform.model,
            "normal_model": uniform.normal_model,
        }))
    }

    /// The upload and frame counters.
    #[must_use]
    pub const fn stats(&self) -> DynamicGpuStats {
        self.stats
    }

    /// One object's environment binding.
    #[must_use]
    pub fn environment(&self, object: usize) -> Option<&wgpu::BindGroup> {
        self.objects
            .get(object)
            .filter(|gpu_object| gpu_object.visible)
            .map(|gpu_object| gpu_object.environment.bind_group())
    }

    /// One object's world bounds.
    #[must_use]
    pub fn world_bounds(&self, object: usize) -> Option<Aabb> {
        self.objects
            .get(object)
            .filter(|gpu_object| gpu_object.visible)
            .map(|gpu_object| gpu_object.world_bounds)
    }

    /// One object's geometry: vertex buffer, index buffer, index range of one
    /// submesh.
    #[must_use]
    pub fn geometry(
        &self,
        object: usize,
        submesh: usize,
    ) -> Option<(&wgpu::Buffer, &wgpu::Buffer, u32, u32)> {
        let gpu_object = self.objects.get(object)?;
        let mesh = self.meshes.get(gpu_object.mesh)?;
        let mesh_part = mesh.submeshes.get(submesh)?;
        Some((
            &mesh.vertex_buffer,
            &mesh.index_buffer,
            mesh_part.first_index,
            mesh_part.index_count,
        ))
    }

    /// The number of submeshes one object draws.
    #[must_use]
    pub fn submesh_count(&self, object: usize) -> usize {
        self.objects
            .get(object)
            .filter(|gpu_object| gpu_object.visible)
            .and_then(|gpu_object| self.meshes.get(gpu_object.mesh))
            .map_or(0, |mesh| mesh.submeshes.len())
    }

    /// The number of live objects.
    #[must_use]
    pub const fn object_count(&self) -> usize {
        self.objects.len()
    }

    /// The draw pass one object's submesh belongs to.
    #[must_use]
    pub fn submesh_pass(&self, object: usize, submesh: usize) -> Option<BatchPass> {
        let gpu_object = self.objects.get(object)?;
        let mesh = self.meshes.get(gpu_object.mesh)?;
        mesh.submeshes.get(submesh).map(|mesh_part| mesh_part.pass)
    }

    /// Unknown submesh metadata preserves two-sided rendering.
    pub fn submesh_double_sided(&self, object: usize, submesh: usize) -> bool {
        self.objects
            .get(object)
            .and_then(|entry| self.meshes.get(entry.mesh))
            .and_then(|mesh| mesh.submeshes.get(submesh))
            .is_none_or(|part| part.double_sided)
    }

    pub fn culling_reflected(&self, object: usize) -> Option<bool> {
        self.objects
            .get(object)
            .and_then(|entry| entry.culling_reflected)
    }

    /// True when the object's submesh emits.
    #[must_use]
    pub fn submesh_emissive(&self, object: usize, submesh: usize) -> bool {
        self.objects
            .get(object)
            .and_then(|gpu_object| gpu_object.emissive.get(submesh))
            .copied()
            .unwrap_or(false)
    }

    /// The material slot of one object's submesh.
    #[must_use]
    pub fn material_slot(&self, object: usize, submesh: usize) -> Option<usize> {
        self.objects.get(object)?.materials.get(submesh).copied()
    }

    /// The GPU material of one slot.
    #[must_use]
    pub fn material(&self, slot: usize) -> Option<&GpuMaterial> {
        self.materials.get(slot)
    }

    /// The texture of one object's submesh.
    #[must_use]
    pub fn submesh_texture(&self, object: usize, submesh: usize) -> Option<&GpuTexture> {
        let gpu_object = self.objects.get(object)?;
        let mesh = self.meshes.get(gpu_object.mesh)?;
        let mesh_part = mesh.submeshes.get(submesh)?;
        mesh.textures.get(mesh_part.texture).map(Arc::as_ref)
    }

    /// The distinct vertices one object indexes.
    #[must_use]
    pub fn object_vertex_count(&self, object: usize) -> usize {
        let Some(gpu_object) = self.objects.get(object) else {
            return 0;
        };
        self.meshes.get(gpu_object.mesh).map_or(0, |mesh| {
            usize::try_from(mesh.vertex_count).unwrap_or(usize::MAX)
        })
    }
}

impl WgpuDynamic {
    /// Source geometry visibility, independent of instancing and alpha-class commands.
    pub fn geometry_visibility(
        &self,
        frame: &super::world::WorldFrame,
        cull: bool,
    ) -> crate::engine::render::common::stats::GeometryVisibility {
        let mut result = crate::engine::render::common::stats::GeometryVisibility::default();
        for (index, object) in self
            .objects
            .iter()
            .enumerate()
            .filter(|(_, object)| object.visible)
        {
            if let Some(mesh) = self.meshes.get(object.mesh) {
                result.record(
                    self.object_vertex_count(index),
                    mesh.submeshes.len(),
                    !cull || frame.visible(&object.world_bounds),
                );
            }
        }
        result
    }
}
