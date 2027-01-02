//! Animated characters on wgpu.
//!
//! The renderer-neutral [`CharacterScene`] owns the rigs, the placement
//! transforms and the pose evaluation; this module owns the GPU side:
//!
//! * one **shared index buffer per distinct model**, retained for opaque/cutout
//!   and shadow draws, plus a reusable per-instance BLEND ordering buffer;
//! * one **mutable vertex buffer per character**, written by compute deformation or CPU fallback
//!   only on the frames the animator's pose revision changes;
//! * one group-3 environment per character carrying the placement model
//!   matrix and the character's current opacity; the vertices are skinned in
//!   model space, so the shader applies the placement exactly like the static
//!   prop path;
//! * one plain GPU material per mesh submesh, shared by every character of
//!   that model, and one [`BatchPass`] per submesh from its glTF material.
//!
//! Colour carries material albedo only. The per-character environment supplies
//! the same current HDR probe payload as dynamic models. A blended submesh (the sheet
//! ghost) draws in the sorted translucent pass with its opacity applied.
//! Nothing here is created per frame: `sync` reuses the buffers and materials
//! uploaded with the level and writes only the environments whose placement or
//! opacity changed.

use std::collections::HashMap;
use std::sync::Arc;

use glam::Mat4;

#[path = "character_arms.rs"]
mod arms;
#[path = "character_blend.rs"]
pub(super) mod blend;

use super::character_transparency::{BlendTriangle, CharacterSpan, CharacterTransparency};
use super::environment::{EnvironmentBindings, FrameEnvironment, Receiver, SharedEnvironment};
use super::material::{EmissionRecord, GpuMaterial};
use super::skinning::{GpuPose, SkinPipeline, SkinSource};
use super::texture::{CacheOutcome, GpuTexture, TextureCache};
use super::world::{EnvironmentUniform, WORLD_VERTEX_STRIDE, WorldVertex};
use crate::engine::lighting::character_cavity::CharacterCavity;
use crate::engine::materials::TextureOrigin;
use crate::engine::quality::{TextureClass, TextureQuality};
use crate::engine::render::common::character::{
    Character, CharacterScene, SkinNormalCache, character_vertex,
};
use crate::engine::render::common::materials::BatchPass;
use crate::engine::scene::ArmView;
use crate::engine::spatial::Aabb;

/// Only explicit camera draws can select a hidden character's arm geometry.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CharacterPass {
    Surface,
    Emission,
    Shadow,
    FlashlightShadow,
    FirstPerson,
}

/// One distinct model uploaded in model space.
struct CharacterMeshGpu {
    shadow: super::lighting::entities::Proxy,
    source: Arc<crate::engine::props::LoadedPropAsset>,
    skin_source: Option<SkinSource>,
    /// Triangle indices, shared by every character of this model.
    index_buffer: wgpu::Buffer,
    index_count: u32,
    /// Only BLEND topology participates in view-dependent ordering.
    blend_triangles: Vec<BlendTriangle>,
    /// Distinct vertices one character of this model re-poses.
    vertex_count: u32,
    /// GPU sheet per model texture.
    textures: Vec<Arc<GpuTexture>>,
    /// One entry per drawable primitive.
    submeshes: Vec<CharacterSubmeshGpu>,
    /// Material slot per submesh, shared by every character of this model.
    materials: Vec<usize>,
    /// Emission flag per submesh.
    emissive: Vec<bool>,
    /// Rest transforms and clips preserve a usable outward orientation.
    culling_safe: bool,
}

impl CharacterMeshGpu {
    fn transparency(
        &self,
        device: &wgpu::Device,
        character: &Character,
    ) -> Option<CharacterTransparency> {
        (!self.blend_triangles.is_empty()).then(|| {
            CharacterTransparency::new(
                device,
                character.asset().model.vertices.len(),
                self.blend_triangles.len(),
            )
        })
    }
}

/// The pass one source submesh's alpha contract maps to for a character.
///
/// A `MASK` material draws in the cut-out pass; a `BLEND` material (a glTF
/// `alphaMode: "BLEND"`, exported for the sheet ghost) draws in the sorted
/// translucent character pass. A zero-opacity blend is invisible and draws in
/// neither. Pure, so the classification is unit-testable without a device.
#[must_use]
const fn character_submesh_pass(alpha: crate::engine::materials::MaterialAlpha) -> BatchPass {
    BatchPass::of(alpha)
}

/// Coalesces adjacent opaque/cutout ranges with identical material state once,
/// during upload. Vertex joint ownership and blend ordering are untouched.
fn coalesced_submeshes(
    sources: &[crate::engine::gltf::PropSubmesh],
) -> Vec<crate::engine::gltf::PropSubmesh> {
    let mut ranges: Vec<crate::engine::gltf::PropSubmesh> = Vec::with_capacity(sources.len());
    for source in sources.iter().filter(|source| source.index_count > 0) {
        if let Some(previous) = ranges.last_mut() {
            let same_material = previous.material == source.material
                && previous.texture == source.texture
                && previous.emission == source.emission
                && previous.alpha == source.alpha
                && previous.response == source.response
                && previous.double_sided == source.double_sided;
            let adjacent =
                previous.first_index.checked_add(previous.index_count) == Some(source.first_index);
            if same_material
                && adjacent
                && source.alpha.mode != crate::engine::materials::AlphaMode::Blend
                && let Some(count) = previous.index_count.checked_add(source.index_count)
            {
                previous.index_count = count;
                continue;
            }
        }
        ranges.push(*source);
    }
    ranges
}

/// One primitive of a character model.
#[derive(Clone, Copy)]
struct CharacterSubmeshGpu {
    /// Index into [`CharacterMeshGpu::textures`], or `None` for a primitive
    /// whose material has no texture (it draws the shared fallback sheet, like
    /// the static prop path).
    texture: Option<usize>,
    first_index: u32,
    index_count: u32,
    /// Contiguous left and right arm prefixes of the full draw.
    arm_indices: [u32; 2],
    /// The pass the primitive's glTF material draws in.
    ///
    /// A `MASK` material selects the cut-out pass; a `BLEND` material (the
    /// sheet ghost's exported `alphaMode`) selects the sorted translucent pass.
    pass: BatchPass,
    /// The primitive explicitly asks to render both sides.
    double_sided: bool,
}

/// Which neutral-scene character a GPU entry belongs to.
///
/// A placed character is addressed by its stable index in
/// [`CharacterScene::characters`]; a runtime-spawned actor by its instance id,
/// because the runtime list is not index-stable.
enum CharacterKey {
    Placed(usize),
    Runtime(String),
}

impl CharacterKey {
    fn resolve<'a>(&self, scene: &'a CharacterScene) -> Option<&'a Character> {
        match self {
            Self::Placed(slot) => scene.characters().get(*slot),
            Self::Runtime(instance_id) => scene.runtime_character(instance_id),
        }
    }
}

fn same_appearance(
    left: Option<&Arc<crate::engine::loader::RawImage>>,
    right: Option<&Arc<crate::engine::loader::RawImage>>,
) -> bool {
    match (left, right) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

#[derive(PartialEq, Eq)]
enum Occlusion {
    None,
    Body,
    FlashlightOnly,
}

impl Occlusion {
    const fn for_actor(actor: &Character) -> Self {
        if actor.shadow_only() {
            Self::FlashlightOnly
        } else if actor.occludes() {
            Self::Body
        } else {
            Self::None
        }
    }
}

/// One live character's GPU state.
struct CharacterGpu {
    birth: u64,
    texture_image: Option<Arc<crate::engine::loader::RawImage>>,
    shared_pose: Option<usize>,
    previous_owner: Option<usize>,
    transparency: Option<CharacterTransparency>,
    blend_batch: Option<usize>,
    /// Cached appearance binding; index geometry is shared across all skins.
    texture: Option<Arc<GpuTexture>>,
    /// Slot into [`WgpuCharacters::meshes`].
    mesh: usize,
    /// The neutral-scene character this entry draws. `upload` may skip a
    /// character whose mesh cannot be uploaded, so the GPU list is not always
    /// a 1:1 copy of the scene's.
    key: CharacterKey,
    /// This character's mutable deformed vertex buffer.
    vertex_buffer: wgpu::Buffer,
    /// This character's environment binding: placement and current irradiance.
    environment: EnvironmentBindings,
    /// Reused CPU vertices; a pending pose is uploaded before this sync returns.
    pose: CharacterVertexState,
    /// The placement matrix the environment uniform currently holds.
    uploaded_transform: Mat4,
    /// Current pose bounds transformed by the uploaded placement.
    world_bounds: Aabb,
    visible: bool,
    arms: Option<ArmView>,
    casts_flashlight_shadow: bool,
    occlusion: Occlusion,
}

impl CharacterGpu {
    const fn present(&self) -> bool {
        self.visible || self.casts_flashlight_shadow || self.arms.is_some()
    }

    fn draws(&self, pass: CharacterPass) -> bool {
        // Replicas can change beam-only visibility without a mesh upload.
        let full = self.environment.uploaded_uniform().entity_slot == 0;
        match pass {
            CharacterPass::FlashlightShadow => {
                self.casts_flashlight_shadow
                    && (full || self.occlusion == Occlusion::FlashlightOnly)
            }
            CharacterPass::Shadow => full && self.visible && self.occlusion == Occlusion::Body,
            CharacterPass::Surface | CharacterPass::Emission => self.visible,
            CharacterPass::FirstPerson => !self.visible && self.arms.is_some(),
        }
    }

    fn sync_environment(
        &mut self,
        queue: &wgpu::Queue,
        frame: FrameEnvironment<'_>,
        character: &Character,
        posed: &super::posed_visibility::PosedVisibility,
    ) {
        let _changed = self.environment.update_receiver(
            queue,
            frame,
            Receiver {
                model: character.transform(),
                root: posed.root_for(character),
                ambient: posed.ambient_for(character),
                opacity: draw_opacity(character, self.arms),
                local_probes: frame.base.local_probes,
            },
        );
        self.uploaded_transform = character.transform();
    }

    fn sync_presence(&mut self, character: &Character) {
        self.visible = character.draw_body();
        self.arms = character.first_person_arms();
        self.casts_flashlight_shadow = character.casts_flashlight_shadow();
        self.occlusion = Occlusion::for_actor(character);
    }
}

const fn draw_opacity(character: &Character, arms: Option<ArmView>) -> f32 {
    if arms.is_some() {
        1.0
    } else {
        character.opacity()
    }
}

/// One model's invariant vertex fields survive pose updates. This state belongs
/// to one character, so equal vertex counts in different models cannot alias it.
struct CharacterVertexState {
    gpu: Option<GpuPose>,
    triangle_normals: Option<crate::engine::render::common::posed_normals::PosedNormals>,
    revision: Option<u64>,
    albedo_revision: u64,
    bounds: Aabb,
    vertices: Vec<WorldVertex>,
    pending_upload: std::ops::Range<usize>,
}

impl CharacterVertexState {
    fn new(model: &crate::engine::gltf::PropModel) -> Self {
        Self {
            gpu: None,
            triangle_normals: crate::engine::render::common::posed_normals::PosedNormals::new(
                model,
            ),
            revision: None,
            albedo_revision: 0,
            bounds: Aabb::EMPTY,
            vertices: Vec::with_capacity(model.vertices.len()),
            pending_upload: 0..0,
        }
    }

    fn uploaded(
        ctx: &CharacterUploadContext<'_>,
        mesh: &CharacterMeshGpu,
        pipeline: Option<&SkinPipeline>,
        character: &Character,
        output: &wgpu::Buffer,
    ) -> Self {
        let mut pose = Self::new(&character.asset().model);
        let _prepared = pose.prepare(character, true, None);
        ctx.queue
            .write_buffer(output, 0, bytemuck::cast_slice(&pose.vertices));
        if let (Some(source), Some(compute)) = (&mesh.skin_source, pipeline) {
            pose.gpu = GpuPose::new(
                ctx.device,
                source,
                output,
                compute,
                &character.asset().model,
                character.animator(),
            );
        }
        pose
    }

    fn needs_pose(&self, revision: u64, present: bool) -> bool {
        present && self.revision != Some(revision)
    }

    fn prepare(
        &mut self,
        character: &Character,
        present: bool,
        posed: Option<&super::posed_visibility::PosedVisibility>,
    ) -> bool {
        let animator = character.animator();
        let albedo_revision = character.albedo_revision();
        // Colour changes (for example latex tint) need one full refresh. The
        // following pose can return to compute without rescanning colours per frame.
        let colour_changed = present && self.albedo_revision != albedo_revision;
        if colour_changed {
            self.albedo_revision = albedo_revision;
            if let Some(gpu) = &mut self.gpu {
                gpu.active = false;
                gpu.pending = false;
            }
        }
        if !colour_changed
            && self.needs_pose(animator.revision(), present)
            && let Some(bounds) = self.gpu.as_mut().and_then(|gpu| gpu.prepare(animator))
        {
            self.bounds = bounds;
            self.revision = Some(animator.revision());
            self.pending_upload = 0..0;
            return true;
        }
        self.pending_upload = 0..0;
        let changed = colour_changed || self.needs_pose(animator.revision(), present);
        if changed {
            // Compute may have overwritten the buffer independently. Its
            // CPU copy is never accepted as a dirty-range reference.
            let cpu_owned = self.gpu.is_none() && self.revision.is_some();
            (self.bounds, self.pending_upload) = WgpuCharacters::fill_posed_vertices(
                character,
                posed.and_then(|cache| cache.points_for(character)),
                self.triangle_normals.as_mut(),
                &mut self.vertices,
                cpu_owned,
            );
            self.revision = Some(animator.revision());
        }
        changed
    }

    fn upload(&self, queue: &wgpu::Queue, buffer: &wgpu::Buffer) -> bool {
        let Some(vertices) = self
            .vertices
            .get(self.pending_upload.clone())
            .filter(|data| !data.is_empty())
        else {
            return false;
        };
        let offset = u64::try_from(self.pending_upload.start)
            .unwrap_or_default()
            .saturating_mul(WORLD_VERTEX_STRIDE);
        let _work =
            crate::engine::perf::workload::span("fallback_write", std::mem::size_of_val(vertices));
        queue.write_buffer(buffer, offset, bytemuck::cast_slice(vertices));
        true
    }
}

/// What one character upload or frame did, as plain counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CharacterGpuStats {
    /// Distinct models uploaded.
    pub meshes: usize,
    /// Shared geometry created in this publication.
    pub mesh_uploads: usize,
    /// New per-actor pose/environment resources in this publication.
    pub character_uploads: usize,
    /// Live characters.
    pub characters: usize,
    /// Unculled source primitive ranges; actual view draws can merge or split them.
    pub draws: usize,
    /// Distinct vertices the scene re-poses, summed over characters.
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

/// Every character the level draws.
#[derive(Default)]
pub struct WgpuCharacters {
    environment: SharedEnvironment,
    // A new world starts counting again. The revision belongs to its uploaded actors.
    runtime_generation: u64,
    pose_owners: HashMap<(usize, u32), usize>,
    skin_pipeline: Option<SkinPipeline>,
    blend_batches: Vec<blend::BlendBatch>,
    meshes: Vec<CharacterMeshGpu>,
    characters: Vec<CharacterGpu>,
    /// Resolved during pose sync, independent of runtime instance names.
    viewer: Option<usize>,
    materials: Vec<GpuMaterial>,
    /// Shared sheet bound by a submesh whose material declares no texture, so
    /// an untextured primitive still draws instead of disappearing.
    fallback: Option<Arc<GpuTexture>>,
    stats: CharacterGpuStats,
}

/// Below this total changed vertex count, a frame avoids worker dispatch.
/// Work is independent per character; a one-character scene also stays serial.
const PARALLEL_SKINNING_MIN_VERTICES: usize = 8_192;

const fn skinning_min_characters(changed_vertices: usize) -> usize {
    if changed_vertices >= PARALLEL_SKINNING_MIN_VERTICES {
        2
    } else {
        usize::MAX
    }
}

/// The renderer state a character upload needs: the shared texture cache, the
/// material and environment layouts, atmosphere and the reflection views
/// the environment binds.
pub struct CharacterUploadContext<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub cache: &'a mut TextureCache,
    pub material_layout: &'a wgpu::BindGroupLayout,
    pub environment_layout: &'a wgpu::BindGroupLayout,
    pub caustics: &'a super::caustics::Caustics,
    /// Scene environment used as the base for each actor's placement.
    pub environment: EnvironmentUniform,
    pub probes: &'a [&'a wgpu::TextureView],
    pub planar: &'a wgpu::TextureView,
    pub probe_fallback: &'a wgpu::TextureView,
    pub planar_fallback: &'a wgpu::TextureView,
    pub level: TextureQuality,
    pub real_self_shadows: bool,
}

/// Bounds follow the submitted pose, with only a numeric guard for CPU/GPU
/// matrix rounding. The absolute term is 0.1 mm; the relative term covers a
/// few float operations when placements use larger world coordinates.
fn posed_world_bounds(pose: &Aabb, transform: &Mat4) -> Aabb {
    let mut bounds = crate::engine::render::common::props::transform_bounds(pose, transform);
    if !bounds.is_empty() {
        for (min, max) in bounds.min.iter_mut().zip(bounds.max.iter_mut()) {
            let margin = min.abs().max(max.abs()).mul_add(8.0 * f32::EPSILON, 1.0e-4);
            *min -= margin;
            *max += margin;
        }
    }
    bounds
}

const CULLING_DETERMINANT_MIN: f32 = 1.0e-8;

fn positive_orientation(matrix: &Mat4) -> bool {
    let determinant = matrix.determinant();
    matrix.is_finite() && determinant.is_finite() && determinant > CULLING_DETERMINANT_MIN
}

/// Imported reflected/singular bind hierarchies, scaling clips and morphs have
/// no stable global winding contract, so their opaque primitives remain two-sided.
/// Ordinary skeletal rotation deformation retains the authored material side.
fn character_mesh_culling_safe(model: &crate::engine::gltf::PropModel) -> bool {
    model.morph_targets.is_empty()
        && node_hierarchy_culling_safe(&model.nodes)
        && model.skin.as_ref().is_none_or(|skin| {
            node_hierarchy_culling_safe(&skin.nodes)
                && skin.inverse_bind.iter().all(positive_orientation)
        })
        && model.animations.iter().all(|clip| {
            clip.channels
                .iter()
                .all(|channel| channel.path != crate::engine::gltf::AnimationPath::Scale)
        })
}

fn node_hierarchy_culling_safe(nodes: &[crate::engine::gltf::PropNode]) -> bool {
    nodes.iter().all(|node| {
        let mut global = node.local_transform();
        if !positive_orientation(&global) {
            return false;
        }
        let mut ancestor = node.parent;
        // Parsing rejects cycles. The cap also bounds malformed hierarchies
        // without allocating another hierarchy cache.
        for _ in 0..nodes.len() {
            let Some(parent) = ancestor else {
                return positive_orientation(&global);
            };
            let Some(parent_node) = nodes.get(usize::from(parent)) else {
                return false;
            };
            global = parent_node.local_transform().mul_mat4(&global);
            ancestor = parent_node.parent;
        }
        false
    })
}

impl WgpuCharacters {
    fn for_scene(scene: &CharacterScene) -> Self {
        Self {
            runtime_generation: scene.runtime_generation(),
            ..Self::default()
        }
    }

    pub(super) const fn needs_upload(resident: Option<&Self>, scene: &CharacterScene) -> bool {
        match resident {
            Some(uploaded) => uploaded.runtime_generation != scene.runtime_generation(),
            None => !scene.is_empty(),
        }
    }

    fn reuse_skin_pipeline(
        device: &wgpu::Device,
        previous: Option<&Self>,
        pipeline: Option<SkinPipeline>,
    ) -> SkinPipeline {
        pipeline
            .or_else(|| previous.and_then(|old| old.skin_pipeline.clone()))
            .unwrap_or_else(|| SkinPipeline::new(device))
    }

    pub(super) fn prepared_pipeline(&self) -> Option<SkinPipeline> {
        self.skin_pipeline.clone()
    }

    /// Uploads every character of one scene, building the shared meshes,
    /// per-character vertex buffers and environments.
    ///
    /// Placed characters and runtime-spawned actors upload through the same
    /// path; only the key each entry resolves through differs. Called after the
    /// level's static resources and probes exist, once per level install, per
    /// graphics change and whenever a runtime spawn or despawn changes the
    /// scene. An empty scene produces an empty value.
    #[must_use]
    pub(super) fn upload(
        ctx: &mut CharacterUploadContext<'_>,
        scene: &CharacterScene,
        previous: Option<Self>,
        pipeline: Option<SkinPipeline>,
    ) -> Self {
        let mut value = Self::for_scene(scene);
        if scene.is_empty() {
            return value;
        }
        value.fallback = Some(ctx.cache.fallback());
        // Runtime admission rebuilds character bindings on the same device.
        // Retain its compiled deformation pipeline across those rebuilds.
        value.skin_pipeline = Some(Self::reuse_skin_pipeline(
            ctx.device,
            previous.as_ref(),
            pipeline,
        ));
        let old = previous.unwrap_or_default();
        let mut old_meshes: HashMap<_, _> = old
            .meshes
            .into_iter()
            .map(|mesh| (Arc::as_ptr(&mesh.source).addr(), mesh))
            .collect();
        let mut old_characters: HashMap<_, _> = old
            .characters
            .into_iter()
            .map(|character| (character.birth, character))
            .collect();
        let mut old_materials: Vec<_> = old.materials.into_iter().map(Some).collect();
        value.blend_batches = old.blend_batches;
        value.environment = old.environment;
        let mut mesh_slots = HashMap::new();
        let entries = scene
            .characters()
            .iter()
            .enumerate()
            .map(|(slot, character)| (CharacterKey::Placed(slot), character))
            .chain(scene.runtime_characters().iter().filter_map(|character| {
                character
                    .instance_id()
                    .map(|id| (CharacterKey::Runtime(id.to_string()), character))
            }));
        for (key, character) in entries {
            let identity = Arc::as_ptr(character.asset()).addr();
            let mesh_index = if let Some(index) = mesh_slots.get(&identity).copied() {
                index
            } else {
                let mesh = if let Some(mut retained) = old_meshes.remove(&identity) {
                    for slot in &mut retained.materials {
                        if let Some(material) = old_materials.get_mut(*slot).and_then(Option::take)
                        {
                            *slot = value.materials.len();
                            value.materials.push(material);
                        }
                    }
                    retained
                } else if let Some(created) = Self::upload_mesh(ctx, &mut value, character.asset())
                {
                    value.stats.mesh_uploads = value.stats.mesh_uploads.saturating_add(1);
                    created
                } else {
                    continue;
                };
                let index = value.meshes.len();
                value.meshes.push(mesh);
                let _previous_value = mesh_slots.insert(identity, index);
                index
            };
            if let Some(mut retained) = old_characters.remove(&character.blood_identity()) {
                retained.mesh = mesh_index;
                retained.key = key;
                retained.blend_batch = None;
                if !same_appearance(retained.texture_image.as_ref(), character.texture()) {
                    retained.texture = Self::upload_appearance(ctx, &mut value, character);
                    retained.texture_image = character.texture().cloned();
                }
                value.characters.push(retained);
                continue;
            }
            value.stats.character_uploads = value.stats.character_uploads.saturating_add(1);
            if let Some(created) =
                Self::upload_character(ctx, &mut value, key, character, mesh_index)
            {
                value.characters.push(created);
            }
        }
        if !ctx.real_self_shadows {
            for (index, gpu) in value.characters.iter_mut().enumerate() {
                gpu.environment
                    .set_entity_slot(ctx.queue, super::lighting::entities::character_slot(index));
            }
        }
        value.upload_blend_batches(ctx, scene);
        value.viewer = value.characters.iter().position(|gpu| gpu.arms.is_some());
        value.finish_stats();
        value
    }

    fn upload_character(
        ctx: &mut CharacterUploadContext<'_>,
        value: &mut Self,
        key: CharacterKey,
        character: &Character,
        mesh_index: usize,
    ) -> Option<CharacterGpu> {
        let mesh = value.meshes.get(mesh_index)?;
        let vertex_buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-character-vertices"),
            size: u64::from(mesh.vertex_count)
                .saturating_mul(WORLD_VERTEX_STRIDE)
                .max(4),
            usage: wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let arms = character.first_person_arms();
        let pending_environment = ctx
            .environment
            .with_model(character.transform())
            .with_opacity(draw_opacity(character, arms));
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
            &pending_environment,
        );
        let pose = CharacterVertexState::uploaded(
            ctx,
            mesh,
            value.skin_pipeline.as_ref(),
            character,
            &vertex_buffer,
        );
        let world_bounds = posed_world_bounds(&pose.bounds, &character.transform());
        let transparency = mesh.transparency(ctx.device, character);
        let texture = Self::upload_appearance(ctx, value, character);
        Some(CharacterGpu {
            birth: character.blood_identity(),
            texture_image: character.texture().cloned(),
            shared_pose: None,
            previous_owner: None,
            transparency,
            blend_batch: None,
            texture,
            mesh: mesh_index,
            key,
            vertex_buffer,
            environment,
            pose,
            uploaded_transform: character.transform(),
            world_bounds,
            visible: character.draw_body(),
            arms,
            casts_flashlight_shadow: character.casts_flashlight_shadow(),
            occlusion: Occlusion::for_actor(character),
        })
    }

    fn upload_appearance(
        ctx: &mut CharacterUploadContext<'_>,
        value: &mut Self,
        character: &Character,
    ) -> Option<Arc<GpuTexture>> {
        character.texture().map(|image| {
            let logical = super::texture::model_image_key(image);
            let (outcome, texture) = ctx.cache.get_or_upload_fitted(
                ctx.device,
                ctx.queue,
                &logical,
                image,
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
            texture
        })
    }

    /// Uploads one model's shared index buffer, textures, materials and
    /// submeshes.
    ///
    /// There is no vertex buffer here: every character owns its own mutable
    /// vertex buffer because every character's pose differs.
    fn upload_mesh(
        ctx: &mut CharacterUploadContext<'_>,
        value: &mut Self,
        asset: &Arc<crate::engine::props::LoadedPropAsset>,
    ) -> Option<CharacterMeshGpu> {
        let model = &asset.model;
        if model.indices.is_empty() || model.submeshes.is_empty() {
            return None;
        }
        let textures = Self::upload_display_textures(ctx, value, asset);
        let mut submeshes: Vec<CharacterSubmeshGpu> = Vec::with_capacity(model.submeshes.len());
        let mut materials: Vec<usize> = Vec::with_capacity(model.submeshes.len());
        let mut emissive: Vec<bool> = Vec::with_capacity(model.submeshes.len());
        let mut blend_triangles = Vec::new();
        let cavity = CharacterCavity::new(asset, ctx.real_self_shadows);
        for source in coalesced_submeshes(&model.submeshes) {
            if character_submesh_pass(source.alpha) == BatchPass::Translucent {
                let start = usize::try_from(source.first_index).ok()?;
                let end = start.checked_add(usize::try_from(source.index_count).ok()?)?;
                for triangle in model.indices.get(start..end)?.as_chunks::<3>().0 {
                    let indices = *triangle;
                    blend_triangles.push(BlendTriangle {
                        indices,
                        submesh: submeshes.len(),
                    });
                }
            }
            let texture = source
                .texture
                .map(usize::from)
                .filter(|index| *index < textures.len());
            let mask = source
                .emission
                .mask
                .map(|index| usize::try_from(index).unwrap_or(usize::MAX))
                .filter(|index| *index < textures.len());
            let record = EmissionRecord::material(source.emission, mask.is_some());
            let mask_texture = mask
                .and_then(|index| textures.get(index).cloned())
                .unwrap_or_else(|| ctx.cache.fallback());
            let uv_mask = Self::upload_response_mask(ctx, asset, source.response.fluorescence);
            value.materials.push(GpuMaterial::model_with_fluorescence(
                ctx.device,
                ctx.queue,
                ctx.material_layout,
                ctx.cache,
                &mask_texture,
                &uv_mask,
                super::material::ModelMaterial {
                    albedo_tint: [1.0; 3],
                    emission: record,
                    alpha: source.alpha,
                    response: cavity.material_response(source.material, source.response),
                    response_enabled: true,
                    local_probes: true,
                },
            ));
            materials.push(value.materials.len().saturating_sub(1));
            emissive.push(record.is_emissive());
            let pass = character_submesh_pass(source.alpha);
            submeshes.push(CharacterSubmeshGpu {
                texture,
                first_index: source.first_index,
                index_count: source.index_count,
                arm_indices: [0; 2],
                pass,
                double_sided: source.double_sided,
            });
        }
        if submeshes.is_empty() {
            return None;
        }
        let packed = arms::pack(model, &mut submeshes)?;
        let index_buffer =
            super::world::upload_index_buffer(ctx.device, &packed, "places-wgpu-character-indices");
        Some(CharacterMeshGpu {
            shadow: super::lighting::entities::Proxy::new(model),
            source: Arc::clone(asset),
            skin_source: SkinSource::new(ctx.device, ctx.queue, model),
            index_buffer,
            index_count: u32::try_from(model.indices.len()).unwrap_or(u32::MAX),
            blend_triangles,
            vertex_count: u32::try_from(model.vertices.len()).unwrap_or(u32::MAX),
            textures,
            submeshes,
            materials,
            emissive,
            culling_safe: character_mesh_culling_safe(model),
        })
    }

    /// Uploads display sheets while keeping numeric-only texture slots stable.
    fn upload_display_textures(
        ctx: &mut CharacterUploadContext<'_>,
        value: &mut Self,
        asset: &crate::engine::props::LoadedPropAsset,
    ) -> Vec<Arc<GpuTexture>> {
        let model = &asset.model;
        let mut textures: Vec<Arc<GpuTexture>> = Vec::with_capacity(model.textures.len());
        for (index, image) in model.textures.iter().enumerate() {
            if super::material::ultraviolet_only_texture(
                index,
                model.submeshes.iter().map(|part| {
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
            let logical = super::texture::model_image_key(image);
            let (outcome, texture) = ctx.cache.get_or_upload_fitted(
                ctx.device,
                ctx.queue,
                &logical,
                image,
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
        textures
    }

    /// Resolves one fitted numeric response mask independently of display colour.
    fn upload_response_mask(
        ctx: &mut CharacterUploadContext<'_>,
        asset: &crate::engine::props::LoadedPropAsset,
        fluorescence: crate::engine::materials::MaterialFluorescence,
    ) -> Arc<GpuTexture> {
        let Some(image) = fluorescence.mask.and_then(|index| {
            asset
                .model
                .textures
                .get(usize::try_from(index).unwrap_or(usize::MAX))
        }) else {
            return ctx.cache.fallback();
        };
        super::material::upload_uv_mask(
            ctx.device,
            ctx.queue,
            ctx.cache,
            &format!("character:{}:uv", asset.model_path),
            image,
            ctx.level,
        )
    }

    /// Only pose and albedo can change within a character's model lifetime.
    /// Keep the remaining wire fields intact; bounds still measure every exact
    /// submitted position. No allocation after the initial model-sized fill.
    fn fill_posed_vertices(
        character: &Character,
        shared: Option<&[glam::Vec3]>,
        mut triangle_normals: Option<
            &mut crate::engine::render::common::posed_normals::PosedNormals,
        >,
        out: &mut Vec<WorldVertex>,
        cpu_owned: bool,
    ) -> (Aabb, std::ops::Range<usize>) {
        let model = &character.asset().model;
        let animator = character.animator();
        let albedo = character.albedo();
        let compare = cpu_owned && out.len() == model.vertices.len();
        let mut first = out.len();
        let mut end = 0_usize;
        if out.len() != model.vertices.len() {
            out.clear();
            out.extend(model.vertices.iter().map(|vertex| {
                WorldVertex::from(character_vertex([1.0; 4], vertex.uv, vertex.pos))
            }));
        }
        let mut bounds = Aabb::EMPTY;
        if let Some(scratch) = triangle_normals.as_mut() {
            scratch.update(model, animator, shared);
        }
        let mut normals = SkinNormalCache::new(animator);
        for (index, (vertex, posed)) in model.vertices.iter().zip(out.iter_mut()).enumerate() {
            let joints = model.joints.get(index).copied().unwrap_or([0; 4]);
            let weights = model.weights.get(index).copied().unwrap_or([0.0; 4]);
            let previous = (posed.position, posed.normal, posed.color);
            posed.position = shared
                .and_then(|points| points.get(index))
                .copied()
                .or_else(|| triangle_normals.as_ref()?.position(index))
                .map_or_else(
                    || animator.skin_position(joints, weights, vertex.pos),
                    |point| point.to_array(),
                );
            bounds.expand(posed.position);
            let colour = albedo.get(index).copied().unwrap_or([1.0; 4]);
            posed.color = colour;
            posed.normal = triangle_normals
                .as_ref()
                .and_then(|scratch| scratch.normal(index))
                .unwrap_or_else(|| {
                    vertex.normal.map_or([0.0; 3], |normal| {
                        normals.skin_normal(joints, weights, normal)
                    })
                });
            if compare
                && (previous.0.map(f32::to_bits) != posed.position.map(f32::to_bits)
                    || previous.1.map(f32::to_bits) != posed.normal.map(f32::to_bits)
                    || previous.2.map(f32::to_bits) != posed.color.map(f32::to_bits))
            {
                first = first.min(index);
                end = index.saturating_add(1);
            }
        }
        let range = if compare {
            first.min(end)..end
        } else {
            0..out.len()
        };
        (bounds, range)
    }

    /// Fills the per-frame counters.
    fn finish_stats(&mut self) {
        self.stats.meshes = self.meshes.len();
        self.stats.characters = self.characters.len();
        self.stats.draws = self
            .characters
            .iter()
            .map(|character| {
                self.meshes
                    .get(character.mesh)
                    .map_or(0, |mesh| mesh.submeshes.len())
            })
            .sum();
        self.stats.vertices = self
            .characters
            .iter()
            .map(|character| {
                self.meshes.get(character.mesh).map_or(0, |mesh| {
                    usize::try_from(mesh.vertex_count).unwrap_or(usize::MAX)
                })
            })
            .sum();
        let vertex_stride = usize::try_from(WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX);
        self.stats.vertex_bytes = self
            .characters
            .iter()
            .map(|character| {
                self.meshes.get(character.mesh).map_or(0, |mesh| {
                    usize::try_from(mesh.vertex_count)
                        .unwrap_or(usize::MAX)
                        .saturating_mul(vertex_stride)
                })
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
            .sum::<usize>()
            .saturating_add(
                self.characters
                    .iter()
                    .filter_map(|entry| entry.transparency.as_ref())
                    .map(|state| usize::try_from(state.buffer.size()).unwrap_or(usize::MAX))
                    .fold(0, usize::saturating_add),
            );
    }

    /// Rewrites only weather, preserving each actor's placement.
    pub fn update_storm(
        &mut self,
        queue: &wgpu::Queue,
        storm: &crate::engine::render::common::storm::StormUniform,
    ) {
        self.environment.set_storm(storm);
        for entry in &mut self.characters {
            entry.environment.update_storm(queue, storm);
        }
    }

    /// Update GPU palettes or CPU fallback vertices for new pose revisions.
    /// Placed and spawned characters share the scene's fog, reflections, light
    /// sources and world-space diffuse field. A settled pose reuses its geometry.
    pub fn sync_geometry(
        &mut self,
        queue: &wgpu::Queue,
        scene: &CharacterScene,
        environment: &EnvironmentUniform,
        posed: &super::posed_visibility::PosedVisibility,
    ) -> usize {
        let _sync = crate::engine::perf::workload::span("sync_character", self.characters.len());
        let frame = self.environment.frame(environment);
        let changed_vertices = self
            .characters
            .iter()
            .filter_map(|gpu| {
                // Only the CPU fallback has enough per-vertex work to justify
                // worker dispatch. Palette/bounds preparation stays inline.
                if gpu.pose.gpu.as_ref().is_some_and(|skin| skin.active) {
                    return None;
                }
                let character = gpu.key.resolve(scene)?;
                gpu.pose
                    .needs_pose(
                        character.animator().revision(),
                        character.draw_body()
                            || character.casts_flashlight_shadow()
                            || character.first_person_arms().is_some(),
                    )
                    .then_some(character.asset().model.vertices.len())
            })
            .fold(0_usize, usize::saturating_add);
        let min_characters = skinning_min_characters(changed_vertices);
        if self.characters.len() < min_characters
            || crate::engine::runtime_work::global().workers() == 1
        {
            return self.sync_inline(queue, scene, frame, posed);
        }
        crate::engine::runtime_work::for_each_mut(&mut self.characters, min_characters, |gpu| {
            let Some(character) = gpu.key.resolve(scene) else {
                return;
            };
            gpu.sync_presence(character);
            let present = gpu.present();
            let pose_changed = gpu.pose.prepare(character, present, Some(posed));
            if !present {
                return;
            }
            if character.transform() != gpu.uploaded_transform || pose_changed {
                gpu.world_bounds = posed_world_bounds(&gpu.pose.bounds, &character.transform());
            }
        });

        // The bounded CPU work has joined: all wgpu queue writes remain on
        // the caller thread and each uploaded revision names the finished pose.
        let mut uploaded = 0usize;
        for gpu in &mut self.characters {
            let Some(scene_character) = gpu.key.resolve(scene) else {
                continue;
            };
            if !gpu.present() {
                continue;
            }
            // A fade is a per-frame environment write, so the comparison also
            // covers opacity: a still, settled pose writes nothing, while a
            // fading ghost rewrites only its own uniform.
            if let Some(skin) = &gpu.pose.gpu {
                skin.upload(queue);
            }
            if gpu.pose.upload(queue, &gpu.vertex_buffer) {
                uploaded = uploaded.saturating_add(1);
            }

            gpu.sync_environment(queue, frame, scene_character, posed);
        }
        self.share_exact_poses(scene);
        uploaded
    }

    /// Inline preparation uploads each pose immediately from its retained
    /// target, avoiding staged uniform copies in the serial path.
    fn sync_inline(
        &mut self,
        queue: &wgpu::Queue,
        scene: &CharacterScene,
        frame: FrameEnvironment<'_>,
        posed: &super::posed_visibility::PosedVisibility,
    ) -> usize {
        let mut uploaded = 0_usize;
        for gpu in &mut self.characters {
            let Some(character) = gpu.key.resolve(scene) else {
                continue;
            };
            gpu.sync_presence(character);
            let transform_changed = character.transform() != gpu.uploaded_transform;
            let present = gpu.present();
            let pose_changed = gpu.pose.prepare(character, present, Some(posed));
            // Keep the prepared revision, transform and receiver keys stale
            // while every draw pass is disabled. Restoration catches up in
            // this same sync; animation and socket clocks never stop.
            if !present {
                continue;
            }
            if let Some(skin) = &gpu.pose.gpu {
                skin.upload(queue);
            }
            if gpu.pose.upload(queue, &gpu.vertex_buffer) {
                uploaded = uploaded.saturating_add(1);
            }
            gpu.sync_environment(queue, frame, character, posed);
            if transform_changed || pose_changed {
                gpu.world_bounds = posed_world_bounds(&gpu.pose.bounds, &gpu.uploaded_transform);
            }
        }
        self.share_exact_poses(scene);
        uploaded
    }

    /// Reuse only the same model, bit-identical joint palette and albedo. Placement,
    /// lighting, opacity and appearance bindings remain owned by each instance.
    fn share_exact_poses(&mut self, scene: &CharacterScene) {
        self.pose_owners.clear();
        self.viewer = None;
        for index in 0..self.characters.len() {
            let (earlier, tail) = self.characters.split_at_mut(index);
            let Some(entry) = tail.first_mut() else {
                continue;
            };
            if entry.shared_pose.take().is_some()
                && let Some(gpu) = &mut entry.pose.gpu
            {
                // Losing a previous alias must restore this instance's own output
                // even when its animator revision did not change this frame.
                gpu.pending = gpu.active;
            }
            if entry.arms.is_some() {
                self.viewer = Some(index);
            }
            if !entry.present() {
                continue;
            }
            let (Some(gpu), Some(character)) = (&entry.pose.gpu, entry.key.resolve(scene)) else {
                continue;
            };
            if !gpu.active {
                continue;
            }
            let key = (entry.mesh, gpu.palette_hash);
            let mut candidate = self.pose_owners.get(&key).copied();
            while let Some(slot) = candidate {
                let Some(previous) = earlier.get(slot) else {
                    break;
                };
                candidate = previous.previous_owner;
                let (Some(pose), Some(owner)) = (&previous.pose.gpu, previous.key.resolve(scene))
                else {
                    continue;
                };
                if gpu.same_pose(pose)
                    && bytemuck::cast_slice::<[f32; 4], u8>(character.albedo())
                        == bytemuck::cast_slice::<[f32; 4], u8>(owner.albedo())
                {
                    entry.shared_pose = Some(slot);
                    if let Some(shared) = &mut entry.pose.gpu {
                        shared.pending = false;
                    }
                    break;
                }
            }
            // Keep one owner for each exact appearance, even on hash collisions.
            if entry.shared_pose.is_none() {
                entry.previous_owner = self.pose_owners.insert(key, index);
            }
        }
    }

    /// Submit deformation before any shadow, reflection or surface uses the buffer.
    pub fn encode_deformation(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        timing: Option<wgpu::ComputePassTimestampWrites<'_>>,
    ) -> bool {
        let Some(pipeline) = &self.skin_pipeline else {
            return false;
        };
        if !self
            .characters
            .iter()
            .any(|c| c.pose.gpu.as_ref().is_some_and(|g| g.active && g.pending))
        {
            return false;
        }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("places-character-deformation"),
            timestamp_writes: timing,
        });
        for character in &mut self.characters {
            if let Some(gpu) = &mut character.pose.gpu
                && gpu.active
                && gpu.pending
            {
                pipeline.encode(&mut pass, gpu);
                gpu.pending = false;
            }
        }
        true
    }

    pub fn deformation_pending(&self) -> bool {
        self.characters
            .iter()
            .any(|c| c.pose.gpu.as_ref().is_some_and(|g| g.active && g.pending))
    }

    /// The upload and frame counters.
    #[must_use]
    pub const fn stats(&self) -> CharacterGpuStats {
        self.stats
    }

    /// The number of live characters.
    #[must_use]
    pub const fn character_count(&self) -> usize {
        self.characters.len()
    }

    /// One character's environment binding.
    #[must_use]
    pub fn environment(&self, character: usize) -> Option<&wgpu::BindGroup> {
        self.characters
            .get(character)
            .map(|gpu_character| gpu_character.environment.bind_group())
    }

    /// Immediately publishes explicit presence for all mesh and shadow passes.
    pub fn set_presence(&mut self, character: usize, visible: bool, casts_shadow: bool) {
        if let Some(entry) = self.characters.get_mut(character) {
            entry.visible = visible;
            entry.casts_flashlight_shadow = casts_shadow;
            if visible {
                entry.arms = None;
            }
        }
    }

    /// Tool fallback and the draw must agree even on a missing or incompatible skin.
    pub(super) fn view_arm_character(&self) -> Option<usize> {
        let index = self.viewer?;
        let entry = self.characters.get(index)?;
        let arms = entry.arms.filter(|_| !entry.visible)?;
        self.meshes
            .get(entry.mesh)?
            .submeshes
            .iter()
            .any(|part| part.arm_range(arms).is_some())
            .then_some(index)
    }

    #[cfg(feature = "visual-diagnostics")]
    pub(super) fn tool_arm_uniform(&self) -> Option<&EnvironmentUniform> {
        let entry = self.characters.get(self.view_arm_character()?)?;
        Some(entry.environment.uploaded_uniform())
    }

    /// Self-lighting is consumed only by a drawn receiving character. Use the
    /// same current posed bounds as the draw list; shadow-only geometry does
    /// not sample these receiver resources.
    pub fn posed_visibility_needed(
        &self,
        base: f32,
        frame: &super::world::WorldFrame,
        cull: bool,
    ) -> bool {
        self.characters.iter().any(|entry| {
            entry
                .environment
                .uploaded_uniform()
                .posed_ambient_base
                .to_bits()
                == base.to_bits()
                && (entry.arms.is_some()
                    || (entry.visible && (!cull || frame.visible(&entry.world_bounds))))
        })
    }

    pub(super) fn probe_receivers<'a>(
        &'a self,
        scene: &'a CharacterScene,
    ) -> impl Iterator<Item = super::lighting::entities::Subject<'a>> {
        self.characters.iter().filter_map(move |entry| {
            let uniform = entry.environment.uploaded_uniform();
            if uniform.entity_slot == 0 || !(entry.visible || entry.arms.is_some()) {
                return None;
            }
            let casts = entry.visible && entry.occlusion == Occlusion::Body;
            Some(super::lighting::entities::Subject {
                slot: uniform.entity_slot,
                bounds: entry.world_bounds,
                opacity: if casts { uniform.opacity } else { 0.0 },
                caster: self
                    .meshes
                    .get(entry.mesh)
                    .map(|mesh| &mesh.shadow)
                    .zip(entry.key.resolve(scene))
                    .map(|(proxy, actor)| {
                        super::lighting::entities::Caster::Character(proxy, actor)
                    }),
            })
        })
    }

    /// One character's world bounds.
    #[must_use]
    pub fn world_bounds(&self, character: usize) -> Option<Aabb> {
        self.characters
            .get(character)
            .map(|entry| entry.world_bounds)
    }

    /// Join submitted poses to their actors by the same keys used for draws.
    /// This includes runtime entries and excludes any failed GPU admissions.
    pub(super) fn posed_characters<'a>(
        &'a self,
        scene: &'a CharacterScene,
    ) -> impl Iterator<Item = (&'a Character, Aabb)> + 'a {
        self.characters.iter().filter_map(move |entry| {
            entry
                .key
                .resolve(scene)
                .map(|character| (character, entry.world_bounds))
        })
    }

    pub(super) fn has_draws(&self, pass: CharacterPass) -> bool {
        self.characters.iter().any(|entry| entry.draws(pass))
    }

    /// One character's geometry: its own vertex buffer, the shared index
    /// buffer and one submesh's index range.
    #[must_use]
    pub(super) fn geometry(
        &self,
        character: usize,
        submesh: usize,
        pass: CharacterPass,
    ) -> Option<(&wgpu::Buffer, &wgpu::Buffer, u32, u32)> {
        let entry = self.characters.get(character)?;
        if !entry.draws(pass) {
            return None;
        }
        let mesh = self.meshes.get(entry.mesh)?;
        let mesh_part = mesh.submeshes.get(submesh)?;
        // Opaque shadows have no fragment stage. Apply its uniform fade
        // threshold here, using the exact opacity uploaded for this pose.
        if matches!(
            pass,
            CharacterPass::FlashlightShadow | CharacterPass::Shadow
        ) && mesh_part.pass == BatchPass::Opaque
            && entry.environment.uploaded_uniform().opacity < 0.5
        {
            return None;
        }
        let (first_index, index_count) = if pass == CharacterPass::FirstPerson {
            mesh_part.arm_range(entry.arms?)?
        } else {
            (mesh_part.first_index, mesh_part.index_count)
        };
        Some((
            &self
                .characters
                .get(entry.shared_pose.unwrap_or(character))?
                .vertex_buffer,
            &mesh.index_buffer,
            first_index,
            index_count,
        ))
    }

    /// Prepare only visible BLEND characters for this view, before its queue
    /// submission. Main and planar captures submit separately, so the retained
    /// buffer can be reused safely; scene/emission share the main view order.
    pub fn prepare_transparency(
        &mut self,
        queue: &wgpu::Queue,
        scene: &CharacterScene,
        frame: &super::world::WorldFrame,
        cull: bool,
    ) {
        for entry in &mut self.characters {
            if !entry.visible || (cull && !frame.visible(&entry.world_bounds)) {
                continue;
            }
            let (Some(state), Some(mesh), Some(character)) = (
                &mut entry.transparency,
                self.meshes.get(entry.mesh),
                entry.key.resolve(scene),
            ) else {
                continue;
            };
            state.prepare(
                queue,
                &mesh.blend_triangles,
                &character.asset().model,
                character.animator(),
                (
                    entry.uploaded_transform,
                    frame.eye,
                    entry.blend_batch.is_none(),
                ),
            );
        }
        self.prepare_blend_batches(queue, frame, cull);
    }

    /// View-ordered triangles join the same list as glass, water and other actors.
    pub(super) fn transparent_spans(
        &self,
        character: usize,
    ) -> impl Iterator<Item = (CharacterSpan, f32)> + '_ {
        self.characters
            .get(character)
            .filter(|entry| entry.visible && entry.blend_batch.is_none())
            .into_iter()
            .flat_map(move |entry| {
                let mesh = self.meshes.get(entry.mesh);
                entry
                    .transparency
                    .as_ref()
                    .into_iter()
                    .flat_map(|state| state.order.iter().enumerate())
                    .filter_map(move |(index, triangle)| {
                        let source = mesh?.blend_triangles.get(triangle.source)?;
                        Some((
                            CharacterSpan {
                                batch: None,
                                submesh: source.submesh,
                                first_index: u32::try_from(index).ok()?.checked_mul(3)?,
                                index_count: 3,
                            },
                            triangle.distance,
                        ))
                    })
            })
    }

    pub(super) fn transparent_geometry(
        &self,
        character: usize,
    ) -> Option<(&wgpu::Buffer, &wgpu::Buffer)> {
        let entry = self.characters.get(character)?;
        Some((
            &self
                .characters
                .get(entry.shared_pose.unwrap_or(character))?
                .vertex_buffer,
            &entry.transparency.as_ref()?.buffer,
        ))
    }

    /// Retained CPU ordering scratch, excluding shared immutable topology.
    #[cfg(feature = "visual-diagnostics")]
    pub fn transparency_cpu_bytes(&self) -> usize {
        self.characters
            .iter()
            .filter_map(|entry| entry.transparency.as_ref())
            .map(CharacterTransparency::cpu_bytes)
            .fold(0, usize::saturating_add)
            .saturating_add(
                self.meshes
                    .iter()
                    .map(|mesh| {
                        mesh.blend_triangles
                            .capacity()
                            .saturating_mul(std::mem::size_of::<BlendTriangle>())
                    })
                    .fold(0, usize::saturating_add),
            )
    }

    /// The number of submeshes one character draws.
    #[must_use]
    pub fn submesh_count(&self, character: usize) -> usize {
        self.characters
            .get(character)
            .and_then(|entry| self.meshes.get(entry.mesh))
            .map_or(0, |mesh| mesh.submeshes.len())
    }

    /// The pass one character's submesh draws in.
    #[must_use]
    pub fn submesh_pass(&self, character: usize, submesh: usize) -> Option<BatchPass> {
        let entry = self.characters.get(character)?;
        let mesh = self.meshes.get(entry.mesh)?;
        mesh.submeshes.get(submesh).map(|mesh_part| mesh_part.pass)
    }

    /// The material's two-sided contract; missing data stays conservative.
    #[must_use]
    pub fn submesh_double_sided(&self, character: usize, submesh: usize) -> bool {
        self.characters
            .get(character)
            .and_then(|entry| self.meshes.get(entry.mesh))
            .and_then(|mesh| mesh.submeshes.get(submesh))
            .is_none_or(|mesh_part| mesh_part.double_sided)
    }

    /// Selects placement winding only for an eligible bind hierarchy and
    /// clips. Singular/non-finite placements remain two-sided as well.
    #[must_use]
    pub fn culling_reflected(&self, character: usize) -> Option<bool> {
        let entry = self.characters.get(character)?;
        let mesh = self.meshes.get(entry.mesh)?;
        if !mesh.culling_safe {
            return None;
        }
        super::world::culling_reflected(entry.uploaded_transform)
    }

    /// True when one character has at least one submesh in `pass`.
    ///
    /// The translucent pass sorts only the characters that can actually draw
    /// there, so a fully opaque model never enters the ordering.
    #[must_use]
    pub fn has_submesh_pass(&self, character: usize, pass: BatchPass) -> bool {
        let Some(entry) = self.characters.get(character) else {
            return false;
        };
        let Some(mesh) = self.meshes.get(entry.mesh) else {
            return false;
        };
        mesh.submeshes.iter().any(|submesh| submesh.pass == pass)
    }

    /// True when the character's submesh emits.
    #[must_use]
    pub fn submesh_emissive(&self, character: usize, submesh: usize) -> bool {
        self.characters
            .get(character)
            .and_then(|entry| self.meshes.get(entry.mesh))
            .and_then(|mesh| mesh.emissive.get(submesh))
            .copied()
            .unwrap_or(false)
    }

    /// The material slot of one character's submesh.
    #[must_use]
    pub fn material_slot(&self, character: usize, submesh: usize) -> Option<usize> {
        let entry = self.characters.get(character)?;
        let mesh = self.meshes.get(entry.mesh)?;
        mesh.materials.get(submesh).copied()
    }

    /// The GPU material of one slot.
    #[must_use]
    pub fn material(&self, slot: usize) -> Option<&GpuMaterial> {
        self.materials.get(slot)
    }

    /// The texture of one character's submesh, or the shared fallback sheet
    /// for a primitive whose material declares none.
    #[must_use]
    pub fn submesh_texture(&self, character: usize, submesh: usize) -> Option<&GpuTexture> {
        let entry = self.characters.get(character)?;
        let mesh = self.meshes.get(entry.mesh)?;
        let mesh_part = mesh.submeshes.get(submesh)?;
        if submesh == 0
            && let Some(texture) = entry.texture.as_deref()
        {
            return Some(texture);
        }
        mesh_part
            .texture
            .and_then(|index| mesh.textures.get(index).map(Arc::as_ref))
            .or(self.fallback.as_deref())
    }

    /// The distinct vertices one character re-poses.
    #[must_use]
    pub fn character_vertex_count(&self, character: usize) -> usize {
        self.characters
            .get(character)
            .and_then(|entry| self.meshes.get(entry.mesh))
            .map_or(0, |mesh| {
                usize::try_from(mesh.vertex_count).unwrap_or(usize::MAX)
            })
    }
}

#[cfg(feature = "visual-diagnostics")]
#[path = "character_audit.rs"]
mod audit;

impl WgpuCharacters {
    /// Source geometry visibility, independent of instancing and alpha-class commands.
    pub fn geometry_visibility(
        &self,
        frame: &super::world::WorldFrame,
        cull: bool,
    ) -> crate::engine::render::common::stats::GeometryVisibility {
        let mut result = crate::engine::render::common::stats::GeometryVisibility::default();
        for (index, character) in self
            .characters
            .iter()
            .enumerate()
            .filter(|(_, character)| character.visible)
        {
            if let Some(mesh) = self.meshes.get(character.mesh) {
                result.record(
                    self.character_vertex_count(index),
                    mesh.submeshes.len(),
                    !cull || frame.visible(&character.world_bounds),
                );
            }
        }
        result
    }
}
