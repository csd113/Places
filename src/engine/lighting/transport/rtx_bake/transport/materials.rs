//! Prepare the hardware primitive mapping and numeric alpha data shared by all bake passes.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::engine::materials::{AlphaMode, RawImage};

use super::super::super::TransportTextureAddress;
use super::{
    AtomicBool, RESIDENT, RtxBakeReport, SceneData, TransportScene, Usage, bytes, device, index,
    upload,
};

/// Only immutable data belongs here. Receiver charts, light lists, overrides and
/// writable fields are private to a phase. Alpha replacement renews the scene key.
pub(super) struct Geometry {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub failed: Arc<AtomicBool>,
    pub acceleration: wgpu::Tlas,
    pub data: wgpu::Buffer,
    pub materials: [u32; 4],
    pub tags: Vec<u32>,
    key: Arc<()>,
}

impl Geometry {
    pub(super) fn get(
        scene: &TransportScene,
        report: &mut RtxBakeReport,
    ) -> Result<Arc<Self>, String> {
        let (device, queue, failed) = device::open_device(report)?;
        if failed.load(super::Ordering::Relaxed) {
            return Err("GPU failed before transport geometry setup".into());
        }
        let key = &scene.acceleration_identity;
        let cached = RESIDENT.with(|slot| {
            let mut state = slot.borrow_mut();
            let resident = state.as_mut()?;
            if let Some(geometry) = &resident.geometry
                && geometry.device == device
                && Arc::ptr_eq(key, &geometry.key)
            {
                return Some(Arc::clone(geometry));
            }
            resident.geometry = None;
            None
        });
        if let Some(geometry) = cached {
            return Ok(geometry);
        }

        let mesh = MaterialGeometry::new(scene, report)?;
        let acceleration =
            device::build_as_geometry(&device, &queue, &mesh.vertices, mesh.opaque_vertices)?;
        let mut packed = SceneData::default();
        let _triangles = packed.add_surface_triangles(scene)?;
        let materials = mesh.pack(&mut packed)?;
        let tags = mesh.probe_material_tags(materials[1], scene.triangles.len())?;
        drop(mesh);
        device::check_storage_full(
            &device,
            "resident geometry",
            &[("geometry", bytes::<[f32; 4]>(packed.0.len()))],
            0,
        )?;
        let memory = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let data = upload(
            &device,
            "Immutable transport geometry",
            &packed.0,
            Usage::STORAGE,
        );
        let validation_error = pollster::block_on(validation.pop());
        let memory_error = pollster::block_on(memory.pop());
        if let Some(error) = validation_error.or(memory_error) {
            return Err(error.to_string());
        }
        let geometry = Arc::new(Self {
            device,
            queue,
            failed,
            acceleration,
            data,
            materials,
            tags,
            key: Arc::clone(key),
        });
        RESIDENT.with(|slot| {
            if let Some(resident) = slot.borrow_mut().as_mut() {
                if resident.device.as_ref() != Some(&geometry.device) {
                    resident.device = Some(geometry.device.clone());
                    resident.pipelines.clear();
                }
                resident.geometry = Some(Arc::clone(&geometry));
            }
        });
        Ok(geometry)
    }

    pub(super) fn context(&self) -> (wgpu::Device, wgpu::Queue, Arc<AtomicBool>) {
        (
            self.device.clone(),
            self.queue.clone(),
            Arc::clone(&self.failed),
        )
    }
}

struct MaterialGeometry<'a> {
    vertices: Vec<[f32; 3]>,
    opaque_vertices: usize,
    opaque_surfaces: Vec<u32>,
    alpha_surfaces: Vec<(u32, &'a super::super::super::TransportAlphaSurface)>,
}

impl<'a> MaterialGeometry<'a> {
    fn new(scene: &'a TransportScene, report: &mut RtxBakeReport) -> Result<Self, String> {
        let total = scene.ray_triangles.len();
        let limit = if report.triangle_limit == 0 {
            super::super::FULL_TRIANGLE_LIMIT
        } else {
            report.triangle_limit
        };
        super::device::check_full_triangle_budget(total, limit)?;
        let mut vertices = Vec::new();
        let mut opaque_surfaces = Vec::new();
        let mut alpha_vertices = Vec::new();
        let mut alpha_surfaces = Vec::new();
        let mut blends = 0_usize;
        for triangle in &scene.ray_triangles {
            if triangle.transmissive {
                continue;
            }
            let alpha = scene
                .surface_alpha
                .get(usize::try_from(triangle.surface).unwrap_or(usize::MAX))
                .and_then(Option::as_ref)
                .filter(|surface| surface.alpha.mode != AlphaMode::Opaque);
            if let Some(surface) = alpha {
                alpha_vertices.extend_from_slice(&triangle.corners);
                alpha_surfaces.push((triangle.surface, surface));
                blends = blends.saturating_add(usize::from(surface.alpha.mode == AlphaMode::Blend));
            } else {
                vertices.extend_from_slice(&triangle.corners);
                opaque_surfaces.push(triangle.surface);
            }
        }
        if opaque_surfaces.is_empty() {
            return Err("Full RTX transport needs an opaque geometry segment".into());
        }
        let opaque_vertices = vertices.len();
        vertices.append(&mut alpha_vertices);
        report.input_triangles = total;
        report.opaque_triangles = opaque_surfaces.len();
        report.triangles = opaque_surfaces.len().saturating_add(alpha_surfaces.len());
        report.excluded_triangles = total.saturating_sub(report.triangles);
        report.alpha_cutout_triangles = alpha_surfaces.len().saturating_sub(blends);
        report.alpha_blend_triangles = blends;
        crate::engine::logging::info(format_args!(
            "[bake-rtx-geometry] input_triangles={total} submitted_opaque={} submitted_alpha_cutout={} submitted_alpha_blend={blends} submitted_total={} excluded_transmissive={} limit={limit}",
            opaque_surfaces.len(),
            report.alpha_cutout_triangles,
            report.triangles,
            report.excluded_triangles,
        ));
        Ok(Self {
            vertices,
            opaque_vertices,
            opaque_surfaces,
            alpha_surfaces,
        })
    }

    fn pack(&self, packed: &mut SceneData) -> Result<[u32; 4], String> {
        let opaque = packed.append_indices(self.opaque_surfaces.iter().copied())?;
        let mut images = BTreeMap::new();
        let mut metadata = Vec::with_capacity(self.alpha_surfaces.len().saturating_mul(4));
        let mut blend = false;
        for &(surface, material) in &self.alpha_surfaces {
            let [image_base, width, height] = match material.image.as_ref() {
                Some(image) => image_entry(packed, &mut images, image)?,
                None => [0; 3],
            };
            let blended = material.alpha.mode == AlphaMode::Blend;
            blend |= blended;
            let flags = u32::from(material.address == TransportTextureAddress::Repeat)
                | (u32::from(blended) << 1_u32);
            let [[u0, v0], [u1, v1], [u2, v2]] = material.uv;
            let [a0, a1, a2] = material.vertex_alpha;
            metadata.extend([
                [surface, image_base, width, height].map(f32::from_bits),
                [u0, v0, u1, v1],
                [u2, v2, material.alpha.opacity, material.alpha.cutoff],
                [a0, a1, a2, f32::from_bits(flags)],
            ]);
        }
        let alpha = packed.append(metadata)?;
        Ok([
            opaque,
            alpha,
            index(self.alpha_surfaces.len())?,
            u32::from(blend),
        ])
    }

    fn probe_material_tags(
        &self,
        alpha_base: u32,
        surface_count: usize,
    ) -> Result<Vec<u32>, String> {
        // Transmissive and blend surfaces keep the skip tag. A cutout names
        // the exact same numeric-alpha record used by the hardware ray.
        let mut tags = vec![0_u32; surface_count];
        for &surface in &self.opaque_surfaces {
            let tag = tags
                .get_mut(usize::try_from(surface).map_err(|error| error.to_string())?)
                .ok_or("missing opaque probe BVH surface")?;
            *tag = 1;
        }
        for (primitive, &(surface, alpha)) in self.alpha_surfaces.iter().enumerate() {
            if alpha.alpha.mode == AlphaMode::Blend {
                continue;
            }
            let tag = tags
                .get_mut(usize::try_from(surface).map_err(|error| error.to_string())?)
                .ok_or("missing cutout probe BVH surface")?;
            *tag = index(primitive)?
                .checked_mul(4)
                .and_then(|entry| entry.checked_add(alpha_base))
                .and_then(|record| record.checked_add(2))
                .ok_or("probe BVH cutout record overflow")?;
        }
        Ok(tags)
    }
}

fn image_entry(
    packed: &mut SceneData,
    images: &mut BTreeMap<usize, [u32; 3]>,
    image: &Arc<RawImage>,
) -> Result<[u32; 3], String> {
    let key = Arc::as_ptr(image).addr();
    if let Some(&entry) = images.get(&key) {
        return Ok(entry);
    }
    let _pixel_count = image
        .width
        .checked_mul(image.height)
        .ok_or("RTX alpha image exceeds shader pixel index bounds")?;
    // Sixteen level-zero alpha values per vec4. The frame uses the source's
    // numeric alpha and shares its texels between all triangles using the image.
    let offset = packed.append(image.rgba.chunks(64).map(|pixels| {
        let mut words = [0_u32; 4];
        for (word, group) in words.iter_mut().zip(pixels.chunks(16)) {
            let mut bytes = [0_u8; 4];
            for (slot, &[_, _, _, alpha]) in bytes.iter_mut().zip(group.as_chunks::<4>().0) {
                *slot = alpha;
            }
            *word = u32::from_le_bytes(bytes);
        }
        words.map(f32::from_bits)
    }))?;
    let entry = [offset, image.width, image.height];
    let _prior = images.insert(key, entry);
    Ok(entry)
}
