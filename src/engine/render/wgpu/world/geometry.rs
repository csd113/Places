//! World vertex layout, packed ranges, chunk uploads and surface membership.

use super::super as gpu;
use crate::engine::materials::MaterialTable;
use crate::engine::render::cpu::geometry::water::WaterSheets;
use crate::engine::render::cpu::materials::{BatchPass, MaterialRenderState, batch_pass_for};
use crate::engine::render::cpu::mesh::{
    LevelMesh, LevelMeshRange, MaterialIndex, SurfaceKey, SurfaceKind, SurfaceShine, Vertex,
};
use crate::engine::render::cpu::{MeshChunk, MeshPacker};
use crate::engine::spatial::Aabb;
use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

/// Vertex attribute locations of [`WorldVertex`]. These must match the WGSL.
const WORLD_ATTRIB_POSITION: u32 = 0;
const WORLD_ATTRIB_NORMAL: u32 = 1;
const WORLD_ATTRIB_UV: u32 = 2;
const WORLD_ATTRIB_COLOR: u32 = 3;
const WORLD_ATTRIB_TANGENT: u32 = 4;
const WORLD_ATTRIB_HANDEDNESS: u32 = 5;
/// World attributes shared by opaque, translucent, skinned and shadow passes.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct WorldVertex {
    /// World-space position in metres.
    pub position: [f32; 3],
    /// Unit geometric surface normal (right-hand rule over the triangle).
    pub normal: [f32; 3],
    /// World-space tiling UV, one repeat per material tiling period.
    pub uv: [f32; 2],
    /// Linear RGBA material factor.
    pub color: [f32; 4],
    /// Unit UV-u tangent, orthogonalised against the normal.
    pub tangent: [f32; 3],
    /// Bitangent sign: `cross(normal, tangent) * handedness` is UV-v.
    pub handedness: f32,
    /// Static water tag: zero is dry; one is uncached water; larger exact
    /// integers add a one-based node hint. The vertex shader restores the
    /// original 0/1 coverage before interpolation, without adding mesh bytes.
    pub water_surface: f32,
}

impl From<&Vertex> for WorldVertex {
    fn from(vertex: &Vertex) -> Self {
        Self {
            position: vertex.pos,
            normal: vertex.normal,
            uv: vertex.uv,
            color: vertex.color,
            tangent: vertex.tangent,
            handedness: vertex.handedness,
            water_surface: 0.0,
        }
    }
}

impl From<Vertex> for WorldVertex {
    fn from(vertex: Vertex) -> Self {
        Self::from(&vertex)
    }
}

const WORLD_VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 7] = wgpu::vertex_attr_array![
    WORLD_ATTRIB_POSITION => Float32x3,
    WORLD_ATTRIB_NORMAL => Float32x3,
    WORLD_ATTRIB_UV => Float32x2,
    WORLD_ATTRIB_COLOR => Float32x4,
    WORLD_ATTRIB_TANGENT => Float32x3,
    WORLD_ATTRIB_HANDEDNESS => Float32,
    10 => Float32,
];

/// Bytes between consecutive world vertices.
pub const WORLD_VERTEX_STRIDE: u64 = gpu::buffer_element_bytes::<WorldVertex>();

/// The explicit world vertex buffer layout.
///
/// One interleaved buffer: position, normal, UV, in that byte order and
/// 4-byte-granular offsets (12, 24, 32), which every native backend accepts.
#[must_use]
pub const fn world_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    wgpu::VertexBufferLayout {
        array_stride: WORLD_VERTEX_STRIDE,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &WORLD_VERTEX_ATTRIBUTES,
    }
}

/// True when a renderer-neutral range belongs to the wgpu static world draw set.
///
/// The rule is the reference static world's own draw set: the architectural
/// families (floors, ceilings and walls, including every piece the neutral
/// builder emits under those kinds — ramps, stairs, half walls, columns,
/// archways, guardrails, thresholds, baseboards, reveals and window panes), the
/// fixture families (`Light`: luminous faces and housings) and the placeholder
/// boxes of props whose model could not be drawn (`PropFallback`).
/// `Decal` ranges are their own pass with their own depth bias and stay out.
///
/// Material-defined cut-out and translucent ranges are part of the set: their
/// pass is [`WorldDraw::pass`], and the pipelines differ, not the membership.
#[must_use]
const fn is_world_range(range: &LevelMeshRange) -> bool {
    matches!(
        range.key.kind,
        SurfaceKind::Floor
            | SurfaceKind::Ceiling
            | SurfaceKind::Wall
            | SurfaceKind::Light
            | SurfaceKind::PropFallback
    )
}

/// The pass one range draws in, from its key and the resolved material alphas.
#[must_use]
fn range_pass(range: &LevelMeshRange, materials: &MaterialRenderState) -> BatchPass {
    let alpha = materials
        .alphas
        .get(usize::try_from(range.key.material).unwrap_or(usize::MAX))
        .copied();
    batch_pass_for(range.key.kind, range.key.has_material(), alpha)
}

/// One 16-bit-indexable GPU buffer pair.
pub struct WorldChunk {
    /// Interleaved [`WorldVertex`] data.
    pub vertex_buffer: wgpu::Buffer,
    /// `u16` triangle indices into `vertex_buffer`.
    pub index_buffer: wgpu::Buffer,
    /// Distinct vertices the chunk holds.
    pub vertex_count: u32,
    /// Indices the chunk holds in total.
    pub index_count: u32,
}

/// One drawable range inside a chunk.
///
/// Groups the chunk plus its index range with the material-stage fields: the
/// range's [`MaterialIndex`], its per-surface shine override and the
/// [`BatchPass`] its alpha contract implies. Those are the same values the
/// neutral `SurfaceKey` already carries, not a complete material: the renderer
/// resolves them through the existing material table.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldDraw {
    /// Which [`WorldChunk`] the range lives in.
    pub chunk: usize,
    /// First index in the chunk's index buffer.
    pub index_start: u32,
    /// Indices the draw covers.
    pub index_count: u32,
    /// Distinct vertices the range indexes.
    pub vertex_count: u32,
    /// World-space bounds the CPU frustum test uses.
    pub bounds: Aabb,
    /// The surface family, kept for the load-time family breakdown.
    pub kind: SurfaceKind,
    /// The range's material key, resolved to the material at upload.
    ///
    /// [`crate::engine::render::MATERIAL_NONE`] for an architectural range without a
    /// level material; such a draw samples the shared fallback sheet with the
    /// plain material state.
    pub material: MaterialIndex,
    /// The per-surface shine override the range authoried, if any. Part of the
    /// material identity: two surfaces sharing a material with different shine
    /// resolve to different GPU materials.
    pub shine: Option<SurfaceShine>,
    /// Per-pane diffusion override, copied from the prepared range.
    pub frosting: Option<crate::engine::level::GlassFrosting>,
    /// Whether the authored surface participates in lighting visibility.
    occludes: bool,
    /// Index of the renderer-neutral mesh range this draw came from.
    ///
    /// Keeps the range's reflection-plane identity available at material
    /// resolution, so one material used on two planes never collapses to a
    /// single GPU material state.
    pub range: usize,
    /// First triangle of the original range in this placement.
    first_triangle: usize,
    /// All indexed corners belong to a water surface.
    pub(super) water_only: bool,
    /// The material-defined pass this range draws in.
    pub pass: BatchPass,
}

impl WorldDraw {
    pub(super) fn water_sheet(&self) -> Option<(u32, MaterialIndex)> {
        let y = self.bounds.min[1].to_bits();
        (self.water_only && y == self.bounds.max[1].to_bits()).then_some((y, self.material))
    }

    pub(in crate::engine::render::wgpu) const fn surface_key(&self) -> SurfaceKey {
        SurfaceKey {
            kind: self.kind,
            material: self.material,
            shine: self.shine,
            frosting: self.frosting,
            occludes: self.occludes,
        }
    }
}

/// What one upload produced, as plain counters.
///
/// The load-time log records neutral and uploaded mesh counts together
/// so the two draw sets can be compared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorldGeometryStats {
    /// Distinct vertices in the renderer-neutral static mesh.
    pub mesh_vertices: usize,
    /// Indices in the renderer-neutral static mesh.
    pub mesh_indices: usize,
    /// Ranges in the renderer-neutral static mesh (every surface family).
    pub mesh_ranges: usize,
    /// Distinct vertices actually uploaded to the GPU (the world draw set).
    pub uploaded_vertices: usize,
    /// Indices actually uploaded to the GPU.
    pub uploaded_indices: usize,
    /// Draw ranges the upload produced.
    pub draws: usize,
    /// GPU buffer pairs the upload produced.
    pub chunks: usize,
    /// Bytes resident in world vertex buffers.
    pub vertex_bytes: usize,
    /// Bytes resident in world index buffers.
    pub index_bytes: usize,
}

/// Packs the world draw set of one renderer-neutral static mesh.
///
/// GPU-free so the draw set's coverage and counts are unit-testable: the
/// returned packer holds exactly the chunks the upload will turn into buffers,
/// and every [`WorldDraw`] addresses one placement of one selected range. The
/// neutral [`MeshPacker`] retains the original triangle boundaries.
/// An index is always 16-bit and a range can split across chunk buffers without
/// re-basing at draw time. An empty draw set produces no chunks or draws.
#[must_use]
fn pack_world_ranges(
    mesh: &LevelMesh,
    materials: &MaterialRenderState,
    water: &WaterSheets,
) -> (MeshPacker, Vec<WorldDraw>) {
    let mut packer = MeshPacker::default();
    let mut draws: Vec<WorldDraw> = Vec::new();
    for (range_index, range) in mesh.ranges.iter().enumerate() {
        if !is_world_range(range) {
            continue;
        }
        let pass = range_pass(range, materials);
        let wet = water.range(range_index);
        let placements = if pass == BatchPass::Translucent
            && !wet.is_empty()
            && wet.len().saturating_mul(3) < range.indices.len()
        {
            packer.push_partitioned(&range.vertices, &range.indices, |ordinal| {
                wet.binary_search_by_key(&ordinal, |item| item.triangle)
                    .is_ok()
            })
        } else {
            packer.push(&range.vertices, &range.indices)
        };
        append_world_draws(&mut draws, placements, range, range_index, pass);
    }
    (packer, draws)
}

/// Refinement keeps adjacent placements in one draw per original range/chunk.
fn append_world_draws(
    draws: &mut Vec<WorldDraw>,
    placements: Vec<crate::engine::render::cpu::mesh::PackedRange>,
    range: &LevelMeshRange,
    range_index: usize,
    pass: BatchPass,
) {
    let mut cursor = 0_usize;
    for packed in placements {
        let index_start = u32::try_from(packed.index_start).unwrap_or(u32::MAX);
        let index_count = u32::try_from(packed.index_count).unwrap_or(u32::MAX);
        let first_triangle = cursor;
        cursor = cursor.saturating_add(usize::try_from(index_count / 3).unwrap_or(usize::MAX));
        let vertex_count = u32::try_from(packed.vertex_count).unwrap_or(u32::MAX);
        if let Some(previous) = draws.last_mut()
            && previous.range == range_index
            && previous.chunk == packed.chunk
            && previous.index_start.saturating_add(previous.index_count) == index_start
        {
            previous.index_count = previous.index_count.saturating_add(index_count);
            previous.vertex_count = previous.vertex_count.saturating_add(vertex_count);
            continue;
        }
        draws.push(WorldDraw {
            chunk: packed.chunk,
            index_start,
            index_count,
            vertex_count,
            bounds: range.bounds,
            kind: range.key.kind,
            material: range.key.material,
            shine: range.key.shine,
            frosting: range.key.frosting,
            occludes: range.key.occludes,
            range: range_index,
            first_triangle,
            water_only: false,
            pass,
        });
    }
}

/// The static world mesh uploaded for the loaded level.
///
/// Persistent for the level's lifetime: one-time conversion at upload, never a
/// per-frame rebuild. Dropping it releases the GPU buffers.
pub struct WgpuWorldGeometry {
    pub(super) chunks: Vec<WorldChunk>,
    pub(super) editor_cutaway: bool,
    pub(super) draws: Vec<WorldDraw>,
    pub(super) pass_indices: WorldPassIndices,
    water_surfaces: Vec<gpu::water::WaterSurface>,
    glass_surfaces: Vec<gpu::refraction::GlassSurface>,
    pub occluders: crate::engine::render::cpu::occlusion::Occluders,
    stats: WorldGeometryStats,
}

/// Private staging owns at most one converted 16-bit chunk. Conversion yields
/// after 256 vertices or four milliseconds; no partial world is ever published.
pub(in crate::engine::render) struct WorldUpload {
    packer: MeshPacker,
    world: WgpuWorldGeometry,
    cursor: usize,
    vertices: Vec<WorldVertex>,
    wrote_upload: bool,
    water_hints: Option<Vec<u16>>,
    water: WaterSheets,
}
impl WorldUpload {
    pub(in crate::engine::render) fn occluder_source(
        &self,
    ) -> crate::engine::render::cpu::occlusion::OccluderSource {
        self.world.occluders.source()
    }

    pub(in crate::engine::render::wgpu) const fn water_sheets(&self) -> &WaterSheets {
        &self.water
    }

    pub fn new(
        mesh: &LevelMesh,
        materials: &MaterialRenderState,
        editor_cutaway: bool,
        water: WaterSheets,
        reuse: Option<crate::engine::render::cpu::occlusion::Occluders>,
    ) -> Self {
        let (packer, draws) = pack_world_ranges(mesh, materials, &water);
        crate::engine::perf::startup_mark("world geometry: pack");

        let chunks = Vec::new();
        let uploaded_vertices: usize = packer.chunks.iter().map(|chunk| chunk.vertices.len()).sum();
        let uploaded_indices: usize = packer.chunks.iter().map(|chunk| chunk.indices.len()).sum();
        let stats = WorldGeometryStats {
            mesh_vertices: mesh.vertex_count,
            mesh_indices: mesh.index_count,
            mesh_ranges: mesh.ranges.len(),
            uploaded_vertices,
            uploaded_indices,
            draws: draws.len(),
            chunks: packer.chunks.len(),
            vertex_bytes: uploaded_vertices
                .saturating_mul(usize::try_from(WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX)),
            index_bytes: packer
                .chunks
                .iter()
                .map(|chunk| index_buffer_bytes(chunk.indices.len()))
                .fold(0, usize::saturating_add),
        };
        let occluders = reuse.unwrap_or_else(|| {
            crate::engine::render::cpu::occlusion::Occluders::new(
                mesh.ranges
                    .iter()
                    .filter(|range| {
                        matches!(
                        range.key.kind,
                        SurfaceKind::Floor | SurfaceKind::Ceiling | SurfaceKind::Wall
                    ) && range_pass(range, materials) == BatchPass::Opaque
                        // Editor cutaway can discard ceilings that would
                        // otherwise prove coverage over visible windows.
                        && !(editor_cutaway && range.key.kind == SurfaceKind::Ceiling)
                        // The active mirror is absent from its own capture.
                        // It cannot prove coverage shared with reflected views.
                        && !materials
                            .reflections
                            .get(usize::try_from(range.key.material).unwrap_or(usize::MAX))
                            .is_some_and(|reflection| reflection.mode.is_planar())
                    })
                    .flat_map(|range| {
                        range
                            .indices
                            .as_chunks::<3>()
                            .0
                            .iter()
                            .filter_map(|&[a, b, c]| {
                                Some((
                                    [
                                        range.vertices.get(usize::from(a))?.pos,
                                        range.vertices.get(usize::from(b))?.pos,
                                        range.vertices.get(usize::from(c))?.pos,
                                    ],
                                    range.key.casts_shadow(),
                                ))
                            })
                    }),
            )
        });
        let pass_indices = WorldPassIndices::new(&draws);
        let world = WgpuWorldGeometry {
            chunks,
            editor_cutaway,
            draws,
            pass_indices,
            water_surfaces: Vec::new(),
            glass_surfaces: Vec::new(),
            occluders,
            stats,
        };
        Self {
            packer,
            world,
            cursor: 0,
            vertices: Vec::new(),
            wrote_upload: false,
            water_hints: None,
            water,
        }
    }
    pub fn advance(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        water_source: Option<(&crate::engine::level::LevelDef, &MaterialTable)>,
    ) -> bool {
        self.wrote_upload = false;
        if self.water_hints.is_none() {
            let _work = crate::engine::perf::workload::span("water_hints", 1);
            self.water_hints = water_source.map(|(level, _)| gpu::caustics::surface_hints(level));
        }
        let began = std::time::Instant::now();
        let Some(chunk) = self.packer.chunks.get_mut(self.cursor) else {
            return true;
        };
        let conversion = crate::engine::perf::workload::span(
            "world_convert",
            chunk.vertices.len().saturating_sub(self.vertices.len()),
        );
        while self.vertices.len() < chunk.vertices.len() {
            let end = self
                .vertices
                .len()
                .saturating_add(256)
                .min(chunk.vertices.len());
            for vertex in chunk
                .vertices
                .get(self.vertices.len()..end)
                .unwrap_or_default()
            {
                self.vertices.push(WorldVertex::from(vertex));
            }
            if began.elapsed() >= std::time::Duration::from_millis(4) {
                return false;
            }
        }
        drop(conversion);
        self.wrote_upload = true;
        let _work = crate::engine::perf::workload::span(
            "world_copy",
            self.vertices.len().saturating_mul(size_of::<WorldVertex>()),
        );
        mark_water_surfaces(
            &mut self.vertices,
            chunk,
            &mut self.world.draws,
            self.cursor,
            self.water_hints.as_deref().unwrap_or_default(),
            &self.water,
            &mut self.world.water_surfaces,
        );
        self.world
            .glass_surfaces
            .extend(gpu::refraction::glass_surfaces(
                &self.vertices,
                &chunk.indices,
                &self.world.draws,
                self.cursor,
                water_source.map(|(_, table)| table),
            ));
        if !self.world.water_surfaces.is_empty() || !self.world.glass_surfaces.is_empty() {
            self.world.occluders.enable_refraction_quads();
        }
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("places-wgpu-world-vertices"),
            size: u64::try_from(self.vertices.len())
                .unwrap_or(u64::MAX)
                .saturating_mul(WORLD_VERTEX_STRIDE)
                .max(4),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !self.vertices.is_empty() {
            queue.write_buffer(&vertex_buffer, 0, bytemuck::cast_slice(&self.vertices));
        }
        let index_buffer = upload_index_buffer(device, &chunk.indices, "places-wgpu-world-indices");
        self.world.chunks.push(WorldChunk {
            vertex_buffer,
            index_buffer,
            vertex_count: u32::try_from(chunk.vertices.len()).unwrap_or(u32::MAX),
            index_count: u32::try_from(chunk.indices.len()).unwrap_or(u32::MAX),
        });
        // Release each packed CPU chunk as soon as its queue write owns the data.
        *chunk = MeshChunk::default();
        self.vertices.clear();
        self.cursor = self.cursor.saturating_add(1);
        self.cursor >= self.packer.chunks.len()
    }
    pub(in crate::engine::render::wgpu) const fn wrote_upload(&self) -> bool {
        self.wrote_upload
    }

    pub const fn geometry_bytes(&self) -> usize {
        self.world
            .stats
            .vertex_bytes
            .saturating_add(self.world.stats.index_bytes)
    }
    pub fn finish(mut self) -> WgpuWorldGeometry {
        self.world.stats.uploaded_vertices = self
            .world
            .chunks
            .iter()
            .map(|chunk| usize::try_from(chunk.vertex_count).unwrap_or(usize::MAX))
            .sum();
        self.world.stats.uploaded_indices = self
            .world
            .chunks
            .iter()
            .map(|chunk| usize::try_from(chunk.index_count).unwrap_or(usize::MAX))
            .sum();
        self.world
    }
}

/// Immutable classification shared by scene, emission and visibility draws.
/// Keep packed order within each class; only translucent submission sorts it.
#[derive(Default)]
pub(super) struct WorldPassIndices {
    opaque: Vec<u32>,
    cutout: Vec<u32>,
    translucent: Vec<u32>,
}

impl WorldPassIndices {
    fn new(draws: &[WorldDraw]) -> Self {
        let mut indices = Self::default();
        for (index, draw) in draws.iter().enumerate() {
            let draw_index = u32::try_from(index).unwrap_or(u32::MAX);
            match draw.pass {
                BatchPass::Opaque => indices.opaque.push(draw_index),
                BatchPass::Cutout => indices.cutout.push(draw_index),
                BatchPass::Translucent => indices.translucent.push(draw_index),
            }
        }
        indices
    }

    pub(super) fn for_pass(&self, pass: BatchPass) -> &[u32] {
        match pass {
            BatchPass::Opaque => &self.opaque,
            BatchPass::Cutout => &self.cutout,
            BatchPass::Translucent => &self.translucent,
        }
    }
}

impl WgpuWorldGeometry {
    /// Transfer the exact uploaded water footprint to its presentation owner.
    pub(in crate::engine::render::wgpu) fn take_water_surfaces(
        &mut self,
    ) -> Vec<gpu::water::WaterSurface> {
        std::mem::take(&mut self.water_surfaces)
    }

    pub fn take_glass_surfaces(&mut self) -> Vec<gpu::refraction::GlassSurface> {
        std::mem::take(&mut self.glass_surfaces)
    }

    #[must_use]
    pub fn draws(&self) -> &[WorldDraw] {
        &self.draws
    }

    /// The upload counters.
    #[must_use]
    pub const fn stats(&self) -> WorldGeometryStats {
        self.stats
    }

    /// Draw ranges per surface family, in [`SurfaceKind::ALL`] order.
    #[must_use]
    pub fn family_breakdown(&self) -> [usize; SurfaceKind::ALL.len()] {
        let mut breakdown = [0usize; SurfaceKind::ALL.len()];
        for draw in &self.draws {
            if let Some(slot) = breakdown.get_mut(draw.kind.index()) {
                *slot = slot.saturating_add(1);
            }
        }
        breakdown
    }
}

/// Account for each allocation separately. Padding an odd triangle extends
/// the buffer but does not extend the logical index range.
pub(in crate::engine::render::wgpu) const fn index_buffer_bytes(count: usize) -> usize {
    if count == 0 {
        4
    } else {
        count.div_ceil(2).saturating_mul(4)
    }
}

/// Uploads 16-bit indices with wgpu's required four-byte copy padding. An odd
/// triangle count has an odd index count; padding storage must not add indices
/// to the draw. Mapped initialization avoids an unaligned queue write.
pub(in crate::engine::render::wgpu) fn upload_index_buffer(
    device: &wgpu::Device,
    indices: &[u16],
    label: &str,
) -> wgpu::Buffer {
    let contents = if indices.is_empty() {
        &[0_u16; 2]
    } else {
        indices
    };
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(contents),
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
    })
}

/// Allocate the final index buffer without copying an entire primitive on the UI thread.
pub(in crate::engine::render::wgpu) fn staged_index_buffer(
    device: &wgpu::Device,
    count: usize,
    label: &str,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: u64::try_from(index_buffer_bytes(count)).unwrap_or(u64::MAX),
        usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

/// Callers use even offsets and bounded slices. Only the final odd u16 is padded.
pub(in crate::engine::render::wgpu) fn write_index_slice(
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    indices: &[u16],
    start: usize,
    end: usize,
) {
    let values = indices.get(start..end).unwrap_or_default();
    if values.is_empty() {
        return;
    }
    let offset = u64::try_from(start).unwrap_or(u64::MAX).saturating_mul(2);
    if values.len().is_multiple_of(2) {
        queue.write_buffer(buffer, offset, bytemuck::cast_slice(values));
    } else {
        let mut padded = values.to_vec();
        padded.push(0);
        queue.write_buffer(buffer, offset, bytemuck::cast_slice(&padded));
    }
}

/// Apply the preflight's triangle ownership to this upload placement.
/// Shared wet and dry corners have distinct indices at this point.
fn mark_water_surfaces(
    vertices: &mut [WorldVertex],
    chunk: &MeshChunk,
    draws: &mut [WorldDraw],
    chunk_index: usize,
    hints: &[u16],
    water: &WaterSheets,
    surfaces: &mut Vec<gpu::water::WaterSurface>,
) {
    for draw in draws.iter_mut().filter(|draw| {
        draw.chunk == chunk_index
            && draw.kind == SurfaceKind::Floor
            && draw.pass == BatchPass::Translucent
    }) {
        let wet = water.range(draw.range);
        if wet.is_empty() {
            continue;
        }
        let start = usize::try_from(draw.index_start).unwrap_or(usize::MAX);
        let end = start.saturating_add(usize::try_from(draw.index_count).unwrap_or(0));
        let Some(indices) = chunk.indices.get(start..end) else {
            continue;
        };
        let triangles = indices.as_chunks::<3>().0;
        for item in wet
            .iter()
            .skip_while(|item| item.triangle < draw.first_triangle)
        {
            let Some(triangle) = triangles.get(item.triangle.saturating_sub(draw.first_triangle))
            else {
                break;
            };
            for index in triangle {
                if let Some(vertex) = vertices.get_mut(usize::from(*index))
                    && vertex.water_surface <= 1.0
                {
                    vertex.water_surface =
                        1.0 + f32::from(hints.get(item.volume).copied().unwrap_or(0));
                }
            }
        }
        // The same material range can contain dry and wet triangles, and
        // the packer can split a range between multiple chunks.
        draw.water_only = !indices.is_empty()
            && indices.iter().all(|&index| {
                vertices
                    .get(usize::from(index))
                    .is_some_and(|vertex| vertex.water_surface > 0.5)
            });
        surfaces.extend(gpu::water::surface_bounds(vertices, indices, draw.range));
    }
}
