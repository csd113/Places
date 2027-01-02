//! Overlap admission and resource charges for live, staged and retiring allocations.

use super::super as gpu;
use super::device::validate_drawable;
use super::dynamic::DoorSources;
use super::{WgpuRenderer, scene_lighting};
use crate::engine::loader::LoadedLevel;
use crate::engine::logging;
use crate::engine::quality::{
    AntiAliasing, QualityLevel, RenderScale, TextureClass, TextureQuality,
};
use crate::engine::render::cpu::level_build::LevelBuild;
use crate::engine::render::cpu::view::DrawableSize;
use gpu::dynamic::{GeometryUpload, WgpuDynamic};
use gpu::postprocess::PostProcess;
use gpu::reflections::planar_size_for;
use gpu::texture::TextureCache;
use std::sync::Arc;

// Retain the existing per-world allowance for reflection/raster resources,
// dynamic geometry, fallback resources and native allocation overhead. Sky
// and decal sheets are accounted separately when their data is available.
const MAP_GPU_WORLD_RESERVE: u64 = 128 * 1024 * 1024;
// A named partition of the existing dynamic allowance, not another reserve.
// Charge exact destination payload above it, including outstanding retirements.
pub(super) const DYNAMIC_RESERVE: u64 = 8 * 1024 * 1024;
// One ordinary planar colour + depth target lives in the world reserve.
// Bigger targets get charged above the reserve, including while retiring.
pub(super) const PLANAR_RESERVE: u64 = 16 * 1024 * 1024;

pub(in crate::engine::render) struct MapGpuPlan {
    pub(super) setup: scene_lighting::Setup,
    geometry: u64,
    surfaces: u64,
    fixtures: u64,
    models: u64,
    early_transfer_peak: u64,
    pub(super) transfer: u64,
    pub(super) images: gpu::texture::PlannedImages,
    pub(super) auxiliary: gpu::texture::AuxiliaryTextureBudget,
    idle: u64,
    pub(super) model_keys: ModelImageKeys,
    pub(super) sources: std::collections::VecDeque<gpu::texture::TextureSource>,
}

type ModelImageKeys = Vec<(std::sync::Weak<crate::engine::materials::RawImage>, String)>;

impl MapGpuPlan {
    pub(super) fn resident(&self) -> u64 {
        [
            self.geometry,
            self.surfaces,
            self.fixtures,
            self.models,
            self.setup.resident(),
        ]
        .into_iter()
        .fold(MAP_GPU_WORLD_RESERVE, u64::saturating_add)
    }

    pub(super) fn peak(&self, drawable: u64) -> u64 {
        self.resident()
            .saturating_sub(self.auxiliary.shared)
            .saturating_add(self.transfer)
            .max(self.early_transfer_peak)
            .saturating_add(self.idle)
            .saturating_add(drawable)
    }
}

pub(super) fn charge_model_images(
    images: &[Arc<crate::engine::materials::RawImage>],
    parts: &[(Option<u16>, Option<u32>, Option<u32>)],
    add: &mut impl FnMut(
        &Arc<crate::engine::materials::RawImage>,
        gpu::texture::TextureSemantic,
        TextureClass,
    ),
) {
    use gpu::texture::TextureSemantic;
    for (index, image) in images.iter().enumerate() {
        if !gpu::material::ultraviolet_only_texture(index, parts.iter().copied()) {
            add(image, TextureSemantic::BaseColorDisplay, TextureClass::Prop);
        }
        if u32::try_from(index).is_ok_and(|slot| parts.iter().any(|part| part.2 == Some(slot))) {
            add(
                image,
                TextureSemantic::DataLinear,
                TextureClass::EmissionMask,
            );
        }
    }
}

fn surface_texture_uses(
    table: &crate::engine::materials::MaterialTable,
    build: &LevelBuild,
) -> Vec<(bool, bool)> {
    use crate::engine::render::cpu::mesh::SurfaceKind;
    let mut uses = vec![(false, false); table.textures().len()];
    // Door and other CPU-only material references are also in the table.
    for range in &build.mesh.ranges {
        if range.indices.is_empty()
            || !matches!(
                range.key.kind,
                SurfaceKind::Floor | SurfaceKind::Ceiling | SurfaceKind::Wall
            )
        {
            continue;
        }
        let Some(material) = table
            .entries()
            .get(usize::try_from(range.key.material).unwrap_or(usize::MAX))
        else {
            continue;
        };
        if let Some(flags) =
            uses.get_mut(usize::try_from(material.texture_index).unwrap_or(usize::MAX))
        {
            flags.0 = true;
        }
        for slot in [
            material.response.normal,
            material.emission.mask,
            material.response.fluorescence.mask,
        ]
        .into_iter()
        .flatten()
        {
            if let Some(flags) = uses.get_mut(usize::try_from(slot).unwrap_or(usize::MAX)) {
                flags.1 = true;
            }
        }
    }
    uses
}

impl WgpuRenderer {
    /// A conservative ceiling for initial settling. A working-set recommendation
    /// is a pressure signal, never a count of unallocated bytes. Leave room for
    /// map data and simultaneous lighting generations even before the first load.
    pub(crate) fn auto_quality_limits(&self, aa: AntiAliasing) -> (QualityLevel, TextureQuality) {
        const MIB: u64 = 1024 * 1024;
        let size = self.drawable_size;
        let targets = self.post.as_ref().map_or_else(
            || {
                gpu::postprocess::planned_bytes(
                    RenderScale::Native,
                    size,
                    aa,
                    gpu::lighting::receivers::View::main(&self.device),
                    false,
                )
            },
            |post| post.planned_attachment_bytes(RenderScale::Native, size, aa),
        );
        let limits = self.device.limits();
        let available = self.gpu_budget.limit.saturating_sub(targets);
        let world = self
            .resident_world_charge()
            .saturating_sub(self.receiver_history.bytes());
        // Native attachments already account for pixel count, AA, and
        // receiver storage. Reserve the installed world before grading the
        // remaining budget for a lighting transition.
        let headroom = available.saturating_sub(world);
        let constrained = available < 768 * MIB || headroom < available / 8;
        let hardware = matches!(
            self.adapter_info.device_type,
            wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
        );
        let full = hardware
            && self.anisotropy_supported()
            && self
                .device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY)
            && limits.max_bind_groups >= 6
            && limits.max_texture_array_layers >= 512
            && limits.max_storage_buffer_binding_size >= 256 * MIB;
        let level = if constrained || size.is_empty() || !hardware {
            QualityLevel::Low
        } else if full && headroom >= 3072 * MIB {
            QualityLevel::Ultra
        } else if full && headroom >= 2048 * MIB {
            QualityLevel::High
        } else {
            QualityLevel::Medium
        };
        let textures = if constrained {
            TextureQuality::LowMemory
        } else if full && available >= 3072 * MIB {
            TextureQuality::Ultra
        } else {
            TextureQuality::Standard
        };
        logging::info(format_args!(
            "[auto-quality] drawable={}x{} targets={targets} world={world} budget={} working_set={:?} full_path={full} ceiling={level:?} textures_max={textures:?}",
            size.width, size.height, self.gpu_budget.limit, self.gpu_budget.working_set,
        ));
        (level, textures)
    }

    /// Check both installed and outstanding display generations before accepting a resize.
    pub fn check_drawable_admission(&self, size: DrawableSize) -> Result<(), String> {
        self.check_attachment_admission(size, self.anti_aliasing_requested)
    }

    pub(super) fn check_attachment_admission(
        &self,
        size: DrawableSize,
        aa: AntiAliasing,
    ) -> Result<(), String> {
        validate_drawable(size, self.device.limits().max_texture_dimension_2d)?;
        if size.is_empty() {
            return Ok(());
        }
        let Some(post) = self.post.as_ref() else {
            return Ok(());
        };
        let charge_for = |level| {
            let planned = post.planned_attachment_bytes(level, size, aa);
            let depth = if self.tool_visible() {
                gpu::postprocess::target_bytes(
                    crate::engine::render::cpu::framebuffer::scene_target_size(level, size),
                    gpu::surface::DEPTH_FORMAT,
                )
            } else {
                0
            };
            planned.saturating_add(depth)
        };
        let pending_scale = self
            .prepared_install
            .as_ref()
            .map_or(self.graphics_requested.scale, |pending| {
                pending.graphics.scale
            });
        let post_charge = charge_for(self.graphics_applied.scale)
            .max(charge_for(pending_scale))
            .max(
                post.attachment_bytes()
                    .saturating_add(self.retained_tool_depth_bytes()),
            );
        let evictable = self
            .receiver_history
            .bytes()
            .saturating_add(self.retiring_history_bytes);
        let current_mirror = self
            .live_planar_bytes()
            .saturating_add(self.retiring_planar_bytes);
        let mirror_delta = self
            .reflections
            .planar_quality(self.lighting_quality)
            .map_or(0, |tier| {
                gpu::reflections::planar_bytes(planar_size_for(size, tier), self.capture_view)
                    .saturating_sub(PLANAR_RESERVE)
                    .saturating_sub(current_mirror.saturating_sub(PLANAR_RESERVE))
            });
        let total = self
            .resident_world_charge()
            .saturating_sub(evictable)
            .saturating_add(self.pending_world_charge())
            .saturating_add(post_charge)
            .saturating_add(self.retained_frozen_bytes())
            .saturating_add(mirror_delta);
        let limit = self.gpu_budget.limit;
        if total > limit {
            return Err(format!(
                "Display drawable {}x{} refused by the map GPU budget ({total} > {limit} charged bytes)",
                size.width, size.height
            ));
        }
        Ok(())
    }

    const fn charge_dynamic_bytes(&self, bytes: u64) -> u64 {
        bytes.saturating_sub(if self.map_gpu_charge == 0 {
            0
        } else {
            DYNAMIC_RESERVE
        })
    }

    fn dynamic_resident_bytes(&self) -> u64 {
        self.world_dynamic
            .as_ref()
            .map_or(0, WgpuDynamic::geometry_bytes)
            .saturating_add(self.tool_geometry_bytes())
            .saturating_add(self.retiring_dynamic_bytes)
    }

    pub(super) fn dynamic_growth_charge(&self, destination: u64) -> u64 {
        let live = self.dynamic_resident_bytes();
        self.charge_dynamic_bytes(live.saturating_add(destination))
            .saturating_sub(self.charge_dynamic_bytes(live))
    }

    pub(super) fn reserve_runtime_geometry(&mut self, mut plan: GeometryUpload) {
        if let Some(previous) = self.runtime_dynamic.take() {
            let abandoned = previous.abandoned_bytes(&plan);
            plan.reuse_staged(previous);
            self.retire_runtime_geometry(abandoned);
        }
        self.runtime_dynamic = Some(plan);
    }

    pub(super) fn runtime_geometry_total(&mut self, plan: &GeometryUpload) -> u64 {
        let destination = plan.destination_bytes();
        let abandoned = self
            .runtime_dynamic
            .as_ref()
            .map_or(0, |old| old.abandoned_bytes(plan));
        let retiring_copy = self.retiring_runtime_dynamic_copy
            || (abandoned != 0 && self.upload_complete.is_some());
        let total = self
            .world_charge_with_dynamic(destination, abandoned, retiring_copy)
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(self.pending_world_charge());
        // New geometry waits for the upload window. Immediate texture
        // uploads still account for all live and retiring buffers below.
        let planned = total.saturating_sub(self.retiring_history_bytes);
        if planned > self.gpu_budget.limit {
            let required = planned.saturating_sub(self.receiver_history.bytes());
            self.release_receiver_history();
            return required;
        }
        planned
    }

    /// Admission covers both live worlds while uploads are staged. Drawable
    /// attachments and the serialized transfer window are shared, not per-world.
    pub(in crate::engine::render) fn admit_prepared(
        &mut self,
        loaded: &LoadedLevel,
        build: &Arc<LevelBuild>,
        assets: &crate::engine::props::PropAssets,
        geometry: &crate::engine::render::PreparedGeometry,
    ) -> Result<(MapGpuPlan, TextureCache), crate::engine::resources::InstallError> {
        use crate::engine::resources::InstallError;
        let _work = crate::engine::perf::workload::span("gpu_admission", 1);
        let _available = self
            .upload_window_available()
            .map_err(InstallError::Limit)?;
        let setup = scene_lighting::Setup::measure(
            &self.device.limits(),
            self.capture_view,
            self.graphics_requested,
            loaded,
            build,
            geometry.rays.bytes(),
            geometry.upload.water_sheets(),
        )
        .map_err(InstallError::Limit)?;
        let mut plan = Self::map_gpu_plan(
            loaded,
            build,
            assets,
            geometry,
            self.graphics_requested.textures,
            self.device.limits().max_texture_dimension_2d,
            setup,
        );
        plan.geometry = plan
            .geometry
            .saturating_add(geometry.decals.geometry_bytes());
        let limit = self.gpu_budget.limit;
        // Transport cannot start until the queue callback. Project only the
        // owners that survive it, then recheck actual charges in Transport.
        let attachments = self
            .transition_attachment_bytes(self.graphics_requested.scale)
            .saturating_sub(self.retiring_frozen_bytes);
        let mut cached = self.textures.idle_texel_bytes();
        let old = self.settled_world_charge();
        if old
            .saturating_add(plan.peak(attachments))
            .saturating_add(cached)
            > limit
            && cached != 0
        {
            self.textures.release_unreferenced();
            cached = self.textures.idle_texel_bytes();
        }
        let mut textures = self.textures.clone();
        textures.finish_install_plan();
        if self.graphics_requested.textures == self.installed_quality {
            textures.begin_level();
        } else {
            textures.release_profile_textures();
        }
        plan.auxiliary = gpu::texture::AuxiliaryTextureBudget::new(
            limit,
            &self.textures,
            &textures,
            &plan.images,
        );
        plan.idle = cached;
        let next = plan.peak(attachments);
        let total = old.saturating_add(next);
        logging::info(format!(
            "[map-budget-plan] geometry={} surfaces={} fixtures={} models={} world_reserve={} lighting={} drawable={} staged_copy={} early_transfer_peak={} source_model_rgba={} total={total}",
            plan.geometry,
            plan.surfaces,
            plan.fixtures,
            plan.models,
            MAP_GPU_WORLD_RESERVE,
            plan.setup.resident(),
            attachments,
            plan.transfer,
            plan.early_transfer_peak,
            assets.stats().texture_bytes,
        ));
        crate::engine::resources::admit_gpu(old, next, limit).map_err(InstallError::Budget)?;
        self.release_receiver_history();
        logging::info(format!(
            "[map-budget] gpu_displayed={old} gpu_incoming={next} gpu_cache={cached} shared={} gpu_limit={limit} cpu_process={:?} cpu_limit={}",
            plan.auxiliary.shared,
            crate::engine::resources::process_memory_bytes(),
            crate::engine::resources::cpu_budget()
        ));
        Ok((plan, textures))
    }

    fn map_gpu_geometry(build: &LevelBuild, world_bytes: usize) -> usize {
        let prop_bytes = |batches: &[crate::engine::render::PropMeshBatch]| {
            batches.iter().fold(0_usize, |bytes, batch| {
                bytes
                    .saturating_add(batch.vertices.len().saturating_mul(
                        usize::try_from(gpu::world::WORLD_VERTEX_STRIDE).unwrap_or(usize::MAX),
                    ))
                    .saturating_add(batch.indices.len().saturating_mul(2))
            })
        };
        world_bytes.saturating_add(prop_bytes(&build.batches))
    }

    fn map_gpu_plan(
        loaded: &LoadedLevel,
        build: &LevelBuild,
        assets: &crate::engine::props::PropAssets,
        prepared: &crate::engine::render::PreparedGeometry,
        quality: TextureQuality,
        device_max_edge: u32,
        setup: scene_lighting::Setup,
    ) -> MapGpuPlan {
        use crate::engine::materials::{RawImage, TextureOrigin};
        use gpu::texture::{TextureKey, TextureSemantic, TextureWrap};
        let world_bytes = prepared.upload.geometry_bytes();
        let geometry = Self::map_gpu_geometry(build, world_bytes);
        let edge = quality.edge().min(device_max_edge);
        let table = &loaded.materials;
        let semantic_counts = surface_texture_uses(table, build);
        // Cache identity includes both the full GPU key and the pack lifetime.
        let mut images = gpu::texture::PlannedImages::new();
        let mut sources = std::collections::VecDeque::new();
        let mut add = |key: TextureKey, origin, image: &Arc<RawImage>, stage: bool| match images
            .entry((key, origin == TextureOrigin::Pack))
        {
            std::collections::hash_map::Entry::Occupied(_) => 0,
            std::collections::hash_map::Entry::Vacant(slot) => {
                let bytes = gpu::texture::mip_chain_bytes(image, edge);
                if stage {
                    sources.push_back(gpu::texture::TextureSource {
                        key: slot.key().0.clone(),
                        origin,
                        image: Arc::clone(image),
                    });
                }
                let _new = slot.insert(bytes);
                bytes
            }
        };
        let mut surfaces = 0_u64;
        for (texture, (color, data)) in table.textures().iter().zip(semantic_counts) {
            for (used, semantic) in [
                (color, TextureSemantic::BaseColorDisplay),
                (data, TextureSemantic::DataLinear),
            ] {
                if used {
                    surfaces = surfaces.saturating_add(add(
                        TextureKey::new(texture, semantic, quality),
                        texture.origin,
                        &texture.image,
                        true,
                    ));
                }
            }
        }
        let mut fixtures = 0_u64;
        for sheet in &loaded.light_sheets {
            fixtures = fixtures.saturating_add(add(
                TextureKey {
                    logical: sheet.key.clone(),
                    semantic: TextureSemantic::BaseColorDisplay,
                    class: TextureClass::FixtureFace,
                    level: quality,
                    wrap: TextureWrap::Clamp,
                },
                sheet.origin,
                &sheet.image,
                true,
            ));
        }

        let (models, model_keys) = Self::charge_plan_models(
            &prepared.draws.doors,
            build,
            assets,
            quality,
            &mut |key, origin, image| add(key, origin, image, false),
        );
        let early_world = u64::try_from(world_bytes).unwrap_or(u64::MAX);
        let early_transfer_peak =
            MAP_GPU_WORLD_RESERVE.saturating_add(early_world.saturating_mul(2));
        MapGpuPlan {
            geometry: u64::try_from(geometry).unwrap_or(u64::MAX),
            surfaces,
            fixtures,
            models,
            early_transfer_peak,
            transfer: gpu::texture::PREPARED_COPY_BYTES
                .saturating_mul(2)
                .max(setup.plan.geometry),
            setup,
            auxiliary: gpu::texture::AuxiliaryTextureBudget::default(),
            idle: 0,
            images,
            model_keys,
            sources,
        }
    }

    fn charge_plan_models(
        doors: &DoorSources,
        build: &LevelBuild,
        assets: &crate::engine::props::PropAssets,
        quality: TextureQuality,
        add: &mut impl FnMut(
            gpu::texture::TextureKey,
            crate::engine::materials::TextureOrigin,
            &Arc<crate::engine::materials::RawImage>,
        ) -> u64,
    ) -> (u64, ModelImageKeys) {
        use crate::engine::materials::{RawImage, TextureOrigin};
        use gpu::texture::{TextureKey, TextureSemantic, TextureWrap};
        let _work = crate::engine::perf::workload::span("charge_models", 1);
        let mut models = 0_u64;
        let mut source_keys = std::collections::HashMap::new();
        let mut add_model = |image: &Arc<RawImage>, semantic, class| {
            let logical = source_keys.entry(Arc::as_ptr(image)).or_insert_with(|| {
                (
                    Arc::downgrade(image),
                    assets
                        .cached_image_key(image)
                        .unwrap_or_else(|| gpu::texture::model_image_key(image)),
                )
            });
            models = models.saturating_add(add(
                TextureKey {
                    logical: logical.1.clone(),
                    semantic,
                    class,
                    level: quality,
                    wrap: TextureWrap::Clamp,
                },
                TextureOrigin::Catalog,
                image,
            ));
        };
        let mut add_parts = |sheets: &[Arc<RawImage>], parts: &[_]| {
            charge_model_images(sheets, parts, &mut add_model);
        };
        for model in assets.resident_models() {
            let parts: Vec<_> = model
                .submeshes
                .iter()
                .map(|part| {
                    (
                        part.texture,
                        part.emission.mask,
                        part.response.fluorescence.mask,
                    )
                })
                .collect();
            add_parts(&model.textures, &parts);
        }
        for batch in &build.batches {
            let parts: Vec<_> = batch
                .submeshes
                .iter()
                .map(|part| {
                    (
                        part.texture,
                        part.emission.mask,
                        part.response.fluorescence.mask,
                    )
                })
                .collect();
            add_parts(&batch.textures, &parts);
        }
        for image in assets.resident_character_images() {
            add_model(image, TextureSemantic::BaseColorDisplay, TextureClass::Prop);
        }
        for (_, door) in doors {
            for image in &door.textures {
                add_model(image, TextureSemantic::BaseColorDisplay, TextureClass::Prop);
            }
        }
        (models, source_keys.into_values().collect())
    }

    pub(super) fn live_planar_bytes(&self) -> u64 {
        self.reflection_targets.planar().map_or(0, |target| {
            gpu::reflections::planar_bytes(target.size, self.capture_view)
        })
    }

    fn settled_world_charge(&self) -> u64 {
        // Runtime uploads are cancelled on staging. Dynamic and planar
        // reserves apply to the surviving allocations, not the retired sum.
        let dynamic = self
            .dynamic_resident_bytes()
            .saturating_sub(self.retiring_dynamic_bytes);
        self.map_gpu_charge
            .saturating_add(self.light_bytes())
            .saturating_add(self.textures.runtime_extra_bytes())
            .saturating_add(self.charge_dynamic_bytes(dynamic))
            .saturating_add(self.live_planar_bytes().saturating_sub(PLANAR_RESERVE))
    }

    pub(super) fn resident_world_charge(&self) -> u64 {
        let destination = self
            .runtime_dynamic
            .as_ref()
            .map_or(0, GeometryUpload::destination_bytes);
        self.world_charge_with_dynamic(destination, 0, self.retiring_runtime_dynamic_copy)
    }

    fn world_charge_with_dynamic(
        &self,
        destination: u64,
        retiring: u64,
        retiring_copy: bool,
    ) -> u64 {
        let live_dynamic = self.dynamic_resident_bytes().saturating_add(retiring);
        let transfer = if destination != 0 || retiring_copy {
            gpu::texture::PREPARED_COPY_BYTES
        } else {
            0
        };
        self.map_gpu_charge
            .saturating_add(self.receiver_history.bytes())
            .saturating_add(self.retiring_history_bytes)
            .saturating_add(self.retiring_world_bytes)
            .saturating_add(self.light_bytes())
            .saturating_add(self.charge_dynamic_bytes(live_dynamic.saturating_add(destination)))
            .saturating_add(transfer)
            .saturating_add(self.tool_geometry_transfer_bytes)
            .saturating_add(self.textures.runtime_extra_bytes())
            .saturating_add(
                self.live_planar_bytes()
                    .saturating_add(self.retiring_planar_bytes)
                    .saturating_sub(PLANAR_RESERVE),
            )
    }

    pub(super) fn pending_world_charge(&self) -> u64 {
        self.prepared_install.as_ref().map_or(0, |pending| {
            pending
                .incoming_peak
                .saturating_add(pending.auxiliary_texture_budget.resident)
        })
    }

    pub(super) fn live_frame_bytes(&self) -> u64 {
        self.post
            .as_ref()
            .map_or(0, PostProcess::attachment_bytes)
            .saturating_add(self.retained_tool_depth_bytes())
            .saturating_add(self.retained_frozen_bytes())
    }

    pub(super) fn retained_frozen_bytes(&self) -> u64 {
        self.frozen_transition
            .as_ref()
            .map_or(0, |frame| frame.bytes)
            .saturating_add(self.retiring_frozen_bytes)
    }

    pub(super) fn retained_tool_depth_bytes(&self) -> u64 {
        self.tool_depth.as_ref().map_or(0, |(size, _)| {
            gpu::postprocess::target_bytes(*size, gpu::surface::DEPTH_FORMAT)
        })
    }

    pub(super) fn planned_tool_depth_bytes(&self, scale: RenderScale) -> u64 {
        if !self.tool_visible() {
            return 0;
        }
        let size =
            crate::engine::render::cpu::framebuffer::scene_target_size(scale, self.drawable_size);
        gpu::postprocess::target_bytes(size, gpu::surface::DEPTH_FORMAT)
    }

    pub(super) fn refresh_runtime_image_admission(&mut self) {
        let base = self
            .resident_world_charge()
            .saturating_sub(self.textures.runtime_extra_bytes())
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(self.pending_world_charge());
        let room = self.gpu_budget.limit.saturating_sub(base);
        self.textures.set_runtime_extra_limit(
            room,
            self.publishing_world || self.prepared_install.is_some(),
        );
    }

    pub(super) fn transition_attachment_bytes(&self, incoming: RenderScale) -> u64 {
        self.post
            .as_ref()
            .map_or(0, |post| {
                let resident = post
                    .attachment_bytes()
                    .saturating_add(self.retained_tool_depth_bytes());
                let projected = |level| {
                    post.planned_attachment_bytes(
                        level,
                        self.drawable_size,
                        self.anti_aliasing_requested,
                    )
                    .saturating_add(self.planned_tool_depth_bytes(level))
                };
                resident
                    .max(projected(self.graphics_applied.scale))
                    .max(projected(incoming))
            })
            .saturating_add(self.retained_frozen_bytes())
    }
}
