//! Render statistics, GPU resource traces, shader probes and framebuffer readback.

use super::super as gpu;
use super::WgpuRenderer;
use super::device::validate_drawable;
use crate::engine::logging;
use crate::engine::render::cpu::SurfaceKind;
use crate::engine::render::cpu::character::EntityFrame;
use crate::engine::render::cpu::stats::{GpuTiming, LevelBuildStats, RenderStats};
use crate::engine::render::cpu::view::DrawableSize;
use gpu::character::WgpuCharacters;
use gpu::dynamic::WgpuDynamic;
use gpu::effects::WgpuEffects;
#[cfg(feature = "visual-diagnostics")]
use gpu::environment::EnvironmentBindings;
use gpu::material::WorldMaterials;
use gpu::postprocess::{PRESENTED_FORMAT, PostProcess};
use gpu::props::WgpuProps;
use gpu::readback::read_back_rgba;
use gpu::surface::{self, DEPTH_FORMAT};
use gpu::texture::TextureFiltering;
#[cfg(feature = "visual-diagnostics")]
use gpu::world::EnvironmentUniform;
use gpu::world::{WgpuWorldGeometry, WorldDrawTotals, WorldPipeline, WorldTextures};
#[cfg(feature = "visual-diagnostics")]
use sdl3::video::Window;
use std::sync::OnceLock;

/// Three warm steady frames only; the explicit diagnostic is excluded from timing.
pub(super) fn cpu_trace_start(seconds: f32) -> Option<std::time::Instant> {
    static WINDOW: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    let window = WINDOW.get_or_init(|| {
        (std::env::var_os("PLACES_BENCH").is_some()
            && std::env::var_os("PLACES_BENCH_CPU_TRACE").is_some())
        .then(|| {
            std::env::var("PLACES_BENCH_CPU_TRACE_START_SECONDS")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && (0.0..=60.0).contains(value))
                .unwrap_or(3.0)
        })
    });
    window
        .filter(|start| (*start..*start + 0.05).contains(&seconds))
        .map(|_| std::time::Instant::now())
}

pub(super) fn cpu_trace_finish(stage: &str, started: Option<std::time::Instant>) {
    if let Some(begin) = started {
        logging::info(format!(
            "[cpu-stage] {stage} {:.6} ms",
            begin.elapsed().as_secs_f64() * 1_000.0_f64
        ));
    }
}

pub(super) fn render_trace_start(seconds: f32) -> Option<std::time::Instant> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    let enabled = ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_RENDER_TRACE").as_deref() == Ok("1")
    });
    (*enabled && seconds >= 3.0).then(std::time::Instant::now)
}

pub(super) fn presentation_only_benchmark() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_NORENDER").as_deref() == Ok("1")
    })
}

/// Explicit swap-stage diagnosis; bounded logs are never timing acceptance.
pub(super) fn present_trace_finish(
    start_stamp: Option<std::time::Instant>,
    present_stamp: Option<std::time::Instant>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static REPORTS: AtomicUsize = AtomicUsize::new(0);
    let (Some(frame_started), Some(frame_presented)) = (start_stamp, present_stamp) else {
        return;
    };
    let completed = std::time::Instant::now();
    let ms = |end: std::time::Instant, begin| {
        end.saturating_duration_since(begin).as_secs_f64() * 1_000.0_f64
    };
    let total = ms(completed, frame_started);
    if (total >= 2.0_f64 || REPORTS.load(Ordering::Relaxed) < 3)
        && REPORTS.fetch_add(1, Ordering::Relaxed) < 96
    {
        logging::info(format!(
            "[present-cpu] total_ms={total:.6} present_ms={:.6} poll_ms={:.6}",
            ms(frame_presented, frame_started),
            ms(completed, frame_presented),
        ));
    }
}

/// Fixed scalar storage for explicit native resource-lifetime diagnostics.
/// Peaks describe sampled observations, including staged old/new worlds; they
/// do not claim to measure an unsampled driver allocation high-water mark.
#[cfg(feature = "visual-diagnostics")]
pub(super) struct GpuResourceTrace {
    frame: u64,
    peak: [isize; 16],
}

#[cfg(feature = "visual-diagnostics")]
impl GpuResourceTrace {
    pub(super) fn requested() -> Option<Self> {
        std::env::var("PLACES_GPU_RESOURCE_TRACE")
            .is_ok_and(|value| value.trim() == "1")
            .then_some(Self {
                frame: 0,
                peak: [0; 16],
            })
    }
}

/// The colour format a `PLACES_CAPTURE` read-back renders into.
///
/// The capture target must be the format the world pipelines were built for,
/// which is the configured surface format. RGBA byte order is restored on the
/// CPU after mapping, so a `Bgra8UnormSrgb` surface still produces the
/// capture contract's RGBA byte order.
pub(super) const fn capture_format(surface_format: wgpu::TextureFormat) -> wgpu::TextureFormat {
    surface_format
}

#[cfg(feature = "visual-diagnostics")]
fn allocation_report(device: &wgpu::Device) -> Option<serde_json::Value> {
    let report = device.generate_allocator_report()?;
    let mut labels = std::collections::BTreeMap::<&str, (usize, u64)>::new();
    for allocation in &report.allocations {
        let value = labels.entry(&allocation.name).or_default();
        value.0 = value.0.saturating_add(1);
        value.1 = value.1.saturating_add(allocation.size);
    }
    let label_rows: Vec<_> = labels.into_iter().map(|(name, (count, bytes))| serde_json::json!({"name":name,"allocations":count,"bytes":bytes})).collect();
    let blocks: Vec<_> = report.blocks.iter().map(|block| {
        let allocations = report.allocations.get(block.allocations.clone()).unwrap_or(&[]);
        let allocated = allocations.iter().fold(0_u64,|bytes, allocation|bytes.saturating_add(allocation.size));
        serde_json::json!({"reserved_bytes":block.size,"allocated_bytes":allocated,"allocations":allocations.len()})
    }).collect();
    Some(
        serde_json::json!({"allocated_bytes":report.total_allocated_bytes,"reserved_bytes":report.total_reserved_bytes,"unused_block_capacity_bytes":report.total_reserved_bytes.saturating_sub(report.total_allocated_bytes),"blocks":blocks,"labels":label_rows,"scope":"Backend allocator host/device blocks together. Reserved capacity is not process RSS; do not add these overlapping counters to WDDM/process totals. Explicit attribution run, not FPS evidence."}),
    )
}

#[cfg(feature = "visual-diagnostics")]
fn allocation_report_for_event(
    device: &wgpu::Device,
    event: &str,
    frame: u64,
) -> Option<serde_json::Value> {
    if std::env::var("PLACES_GPU_ALLOCATION_TRACE").as_deref() != Ok("1")
        || !(matches!(
            event,
            "install-committed" | "level-unloaded" | "unloaded" | "unload"
        ) || (event == "frame" && frame.is_multiple_of(300)))
    {
        return None;
    }
    allocation_report(device)
}

impl WgpuRenderer {
    /// Bounded slow-frame evidence; opt-in runs are never authoritative timings.
    pub(super) fn render_trace_finish(
        &self,
        stamps: [Option<std::time::Instant>; 6],
        captured: Option<usize>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static REPORTS: AtomicUsize = AtomicUsize::new(0);
        let acquire = self.acquire_wait;
        let local_atlas = self
            .scene_pipeline
            .as_ref()
            .is_some_and(WorldPipeline::local_architecture);
        let planar_extent = captured.and_then(|_| {
            Some(
                self.reflection_targets
                    .planar()?
                    .paths
                    .as_ref()?
                    .extent
                    .get(),
            )
        });
        let [
            Some(start),
            Some(polled),
            Some(prepared),
            Some(encoding),
            Some(encoded),
            Some(submitted),
        ] = stamps
        else {
            return;
        };
        let total = start.elapsed().as_secs_f64() * 1_000.0_f64;
        if (total >= 4.0_f64 || REPORTS.load(Ordering::Relaxed) < 3)
            && REPORTS.fetch_add(1, Ordering::Relaxed) < 96
        {
            let ms = |end: std::time::Instant, begin| {
                end.saturating_duration_since(begin).as_secs_f64() * 1_000.0_f64
            };
            logging::info(format!(
                "[render-cpu] total_ms={total:.6} poll_setup_ms={:.6} prepare_ms={:.6} acquire_ms={:.6} encode_ms={:.6} submit_ms={:.6} local_atlas={local_atlas} planar_receivers={planar_extent:?}",
                ms(polled, start),
                ms(prepared, polled),
                acquire.unwrap_or_default().as_secs_f64() * 1_000.0_f64,
                ms(encoded, encoding),
                ms(submitted, encoded),
            ));
        }
    }

    #[cfg(feature = "visual-diagnostics")]
    pub(super) fn run_native_shader_probes(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) -> Result<(), String> {
        // Explicit native shader acceptance probe. It uses this window's Metal
        // device and never allocates or waits in a normal game/benchmark run.
        if std::env::var("PLACES_BENCH").is_ok_and(|value| value == "1")
            && std::env::var("PLACES_BENCH_PRESENT_PROBE").is_ok_and(|value| value == "1")
        {
            gpu::postprocess::run_present_probe(device, queue)?;
        }
        if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_BLOOM_PROBE").as_deref() == Ok("1")
        {
            gpu::postprocess::run_bloom_probe(device, queue)?;
        }
        Ok(())
    }

    /// Emits the one startup diagnostic for the wgpu path.
    ///
    /// Developer telemetry: printed only when `PLACES_VERBOSE` is set. The
    /// adapter line is what proves which native backend actually initialized.
    pub(super) fn log_startup(&self) {
        logging::event(format!(
            "[renderer] wgpu | adapter: {} | backend: {:?} | PCI: {:04x}:{:04x} | device type: {:?} | surface format: {:?} | present mode: {:?} | alpha mode: {:?} | depth format: {:?} | drawable: {}x{}",
            self.adapter_info.name,
            self.adapter_info.backend,
            self.adapter_info.vendor,
            self.adapter_info.device,
            self.adapter_info.device_type,
            self.config.format,
            self.config.present_mode,
            self.config.alpha_mode,
            DEPTH_FORMAT,
            self.drawable_size.width,
            self.drawable_size.height
        ));
        logging::info(format!(
            "[wgpu] GPU timing: {} | pass timestamps supported={} requested={} | encoder timestamps supported={} | period={} ns/tick | scope=union of GPU pass stage spans (scene, planar, bloom, resolve, UI, surface copy); overlaps count once, disjoint gaps excluded; includes GPU scheduling stalls, not active utilization",
            self.gpu_timer.status().status(),
            self.adapter
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY),
            self.device
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY),
            self.adapter
                .features()
                .contains(wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS),
            self.gpu_timer.period_ns(),
        ));
        if surface::target_is_raw_display(self.config.format) {
            logging::info("[wgpu] copying encoded display values directly to the 8-bit surface");
        } else if !surface::surface_format_is_srgb(self.config.format) {
            logging::warn(format!(
                "[wgpu] unexpected surface format {:?} uses encoded display copying",
                self.config.format
            ));
        }
        // What the three Texture Filtering presets request, and whether this
        // adapter can honour it: every preset is trilinear plus anisotropy at
        // 4x/8x/16x, and an adapter without the downlevel capability clamps to
        // 1x while keeping the same linear levels. The active preset itself is
        // reported by `set_texture_filtering`, which the engine applies after
        // construction (and again on a live change).
        let world_presets = TextureFiltering::ALL
            .into_iter()
            .map(|level| format!("{} {}x", level.name(), level.anisotropy()))
            .collect::<Vec<_>>()
            .join(" / ");
        logging::info(format!(
            "[wgpu] texture filtering: world presets {world_presets} requested | anisotropy {}",
            if self.textures.anisotropy_supported() {
                "supported"
            } else {
                "unsupported (world presets clamp to 1x)"
            },
        ));
    }

    /// Actual character clocks and attached socket lights for native tracing.
    #[must_use]
    pub fn character_animation_diagnostics(&self, frames: &[EntityFrame]) -> serde_json::Value {
        self.characters.animation_diagnostics(frames)
    }

    /// Emits the three once-per-level resolution diagnostics: world geometry,
    /// textures and materials. Never per frame.
    pub(super) fn log_level_resolution(
        &self,
        world: &WgpuWorldGeometry,
        textures: &WorldTextures,
        materials: &WorldMaterials,
    ) {
        let world_stats = world.stats();
        logging::info(format!(
            "[wgpu] world upload: {} vertices, {} indices, {} draws in {} chunk(s) \
             (neutral mesh: {} vertices, {} indices, {} ranges)",
            world_stats.uploaded_vertices,
            world_stats.uploaded_indices,
            world_stats.draws,
            world_stats.chunks,
            world_stats.mesh_vertices,
            world_stats.mesh_indices,
            world_stats.mesh_ranges,
        ));
        let texture_stats = textures.stats();
        logging::info(format!(
            "[wgpu] textures: {} unique, {} uploaded, {} cache hits, {} fallbacks, \
             {} missing of {} draws ({} bytes resident, max edge {}px, {} filtering)",
            texture_stats.unique,
            texture_stats.uploads,
            texture_stats.cache_hits,
            texture_stats.fallback_draws,
            texture_stats.missing,
            texture_stats.draws,
            texture_stats.resident_bytes,
            texture_stats.max_edge,
            self.filtering.name(),
        ));
        let material_stats = materials.stats();
        logging::info(format!(
            "[wgpu] materials: {} resolved ({} response, {} reflection-eligible), \
             {} normal maps ({} uploaded, {} cache hits), \
             {} opaque / {} cutout / {} translucent of {} draws (enabled response, {} textures)",
            material_stats.materials,
            material_stats.response_materials,
            material_stats.reflection_eligible,
            material_stats.normal_maps,
            material_stats.normal_uploads,
            material_stats.normal_cache_hits,
            material_stats.opaque_draws,
            material_stats.cutout_draws,
            material_stats.translucent_draws,
            world_stats.draws,
            self.texture_quality.name(),
        ));
    }

    /// Selects a development view without touching authored or prepared data.
    #[cfg(feature = "visual-diagnostics")]
    pub fn set_visual_diagnostic(&mut self, mode: gpu::diagnostics::VisualDiagnosticMode) {
        self.visual_diagnostic = mode;
        self.trace_visual_diagnostic("select", None);
    }

    /// The currently selected development view.
    #[cfg(feature = "visual-diagnostics")]
    #[must_use]
    pub const fn visual_diagnostic(&self) -> gpu::diagnostics::VisualDiagnosticMode {
        self.visual_diagnostic
    }

    #[cfg(feature = "visual-diagnostics")]
    pub(super) const fn visual_diagnostic_active(&self) -> bool {
        !self.visual_diagnostic.is_final()
    }

    /// The last level upload's counters.
    #[must_use]
    pub const fn level_stats(&self) -> LevelBuildStats {
        self.level_stats
    }

    /// Requests detailed stats for subsequent surface submissions.
    pub(crate) const fn enable_render_stats(&mut self) {
        self.collect_render_stats = true;
    }

    /// The most recently submitted frame's counters, if requested.
    #[must_use]
    pub const fn render_stats(&self) -> RenderStats {
        self.render_stats
    }

    pub(crate) const fn frame_id(&self) -> u64 {
        self.gpu_timer.frame_id()
    }

    pub(crate) const fn acquire_wait(&self) -> Option<std::time::Duration> {
        self.acquire_wait
    }

    pub(crate) const fn display_paced(&self) -> bool {
        !matches!(self.config.present_mode, wgpu::PresentMode::Immediate)
    }

    /// Latest completed GPU render-pass sample; asynchronous readback lag is
    /// described by its unique id and measured renderer frame id.
    #[must_use]
    pub const fn gpu_timing(&self) -> GpuTiming {
        self.gpu_timer.status()
    }

    pub(crate) const fn set_gpu_timing_requested(&mut self, requested: bool) {
        self.gpu_timer.set_requested(requested);
    }

    /// World draw ranges in the loaded level.
    #[must_use]
    pub fn static_batch_count(&self) -> usize {
        self.world.as_ref().map_or(0, |world| world.draws().len())
    }

    /// Prepared prop submesh groups in the loaded level.
    #[must_use]
    pub fn prop_draw_count(&self) -> usize {
        self.world_props
            .as_ref()
            .map_or(0, |props| props.stats().draws)
    }

    /// Decoded prop-model statistics.
    #[must_use]
    pub fn prop_asset_stats(&self) -> crate::engine::props::PropAssetStats {
        self.prop_assets.stats()
    }

    /// World draw ranges per surface family, in `SurfaceKind::ALL` order.
    #[must_use]
    pub fn static_batch_family_breakdown(&self) -> [usize; SurfaceKind::ALL.len()] {
        self.world.as_ref().map_or(
            [0; SurfaceKind::ALL.len()],
            WgpuWorldGeometry::family_breakdown,
        )
    }

    #[cfg(feature = "visual-diagnostics")]
    fn refraction_diagnostics(&self) -> serde_json::Value {
        serde_json::json!({
            "glass_active": self.glass_active,
            "glass_triangles": self.glass_surfaces.len(),
            "snapshot_texel_bytes": self.refraction_snapshot.as_ref().map_or(0, gpu::refraction::Snapshot::bytes),
            "snapshot_shares_emissive": self.refraction_snapshot.is_some(),
            "scene_copies": u8::from(self.refraction_region.is_some()),
            "scene_copy": self.refraction_region.map(|([x, y], size)| [x, y, size.width, size.height]),
        })
    }

    #[cfg(feature = "visual-diagnostics")]
    fn water_diagnostics(&self) -> serde_json::Value {
        serde_json::json!({
            "active": self.water_active,
            "interactions": self.water_interactions.diagnostics(),
        })
    }

    pub(crate) fn globe_sample(&self) -> (u32, Option<[f32; 3]>) {
        self.world_effects
            .as_ref()
            .map_or((0, None), WgpuEffects::globe_sample)
    }

    /// Records one frame's world submission into the neutral counters.
    pub(super) fn record_render_stats(
        &mut self,
        totals: WorldDrawTotals,
        frame: &gpu::world::WorldFrame,
    ) {
        let _work = crate::engine::perf::workload::span("extra_stats", totals.dynamic_draws);
        let world = self.world.as_ref().map_or_default(WgpuWorldGeometry::stats);
        let props = self.world_props.as_ref().map_or_default(WgpuProps::stats);
        let dynamic = self
            .world_dynamic
            .as_ref()
            .map_or_default(WgpuDynamic::stats);
        let geometry = crate::engine::render::cpu::stats::SceneVisibility {
            world: self.world.as_ref().map_or_else(Default::default, |scene| {
                scene.geometry_visibility(frame, self.culling)
            }),
            props: self
                .world_props
                .as_ref()
                .map_or_else(Default::default, |scene| {
                    scene.geometry_visibility(frame, self.culling)
                }),
            dynamic: self
                .world_dynamic
                .as_ref()
                .map_or_else(Default::default, |scene| {
                    scene.geometry_visibility(frame, self.culling)
                }),
            characters: self
                .world_characters
                .as_ref()
                .map_or_else(Default::default, |scene| {
                    scene.geometry_visibility(frame, self.culling)
                }),
            decals: self.decals.as_ref().map_or_else(Default::default, |scene| {
                scene.geometry_visibility(frame, self.culling)
            }),
            effects: totals.effect_geometry,
        };
        let visibility = geometry.total();
        let characters = self
            .world_characters
            .as_ref()
            .map_or_default(WgpuCharacters::stats);
        let decals = self
            .decals
            .as_ref()
            .map_or_default(gpu::decals::WgpuDecals::stats);
        self.render_stats = RenderStats {
            geometry,
            total_vertices: visibility.eligible_vertices,
            visible_vertices: visibility.visible_vertices,
            visible_indices: totals.visible_indices,
            culled_vertices: visibility
                .eligible_vertices
                .saturating_sub(visibility.visible_vertices),
            total_batches: visibility.eligible_batches,
            visible_batches: visibility.visible_batches,
            draw_calls: totals.draw_calls,
            dynamic_draws: totals.dynamic_draws,
            dynamic_vertices: dynamic.vertices,
            vbo_bytes: world
                .vertex_bytes
                .saturating_add(props.vertex_bytes)
                .saturating_add(dynamic.vertex_bytes)
                .saturating_add(characters.vertex_bytes)
                .saturating_add(decals.vertex_bytes),
            index_bytes: world
                .index_bytes
                .saturating_add(props.index_bytes)
                .saturating_add(dynamic.index_bytes)
                .saturating_add(characters.index_bytes)
                .saturating_add(decals.index_bytes),
            texture_binds: totals.texture_binds,
            material_changes: totals.material_binds,
            reflection_passes: u32::try_from(self.reflection_passes).unwrap_or(u32::MAX),
        };
    }

    /// Receipts describe actual bindings at capture time, after live settings
    /// actions and resource commits, rather than treating startup as applied.
    #[cfg(feature = "visual-diagnostics")]
    fn trace_visual_diagnostic(&self, event: &str, capture_totals: Option<&WorldDrawTotals>) {
        let uniform = self
            .environment
            .as_ref()
            .map(EnvironmentBindings::uploaded_uniform);
        let world = self.world.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({
                "vertices": stats.uploaded_vertices, "indices": stats.uploaded_indices,
                "draws": stats.draws, "chunks": stats.chunks,
                "vertex_bytes": stats.vertex_bytes, "index_bytes": stats.index_bytes,
            })
        });
        let props = self.world_props.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({"vertices": stats.vertices, "indices": stats.indices,
                "draws": stats.draws, "chunks": stats.chunks, "texture_bytes": stats.resident_bytes})
        });
        let dynamic = self.world_dynamic.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({"objects": stats.objects, "meshes": stats.meshes,
                "draws": stats.draws, "vertices": stats.vertices})
        });
        let characters = self.world_characters.as_ref().map(|geometry| {
            let stats = geometry.stats();
            serde_json::json!({"characters": stats.characters, "meshes": stats.meshes,
                "draws": stats.draws, "vertices": stats.vertices})
        });
        let probes = self
            .reflection_targets
            .probes()
            .iter()
            .map(|probe| {
                serde_json::json!({"position": probe.position, "face_size": probe.face_size,
                "mip_levels": probe.mip_levels})
            })
            .collect::<Vec<_>>();
        let receipt = serde_json::json!({
            "event": event, "mode": self.visual_diagnostic.name(),
            "meaning": self.visual_diagnostic.meaning(), "level": self.level_id,
            "requested": self.graphics_requested.diagnostic_state(),
            "applied": self.graphics_applied.diagnostic_state(),
            "capture_submission": capture_totals.map(gpu::diagnostics::capture_submission),
            "surface_submission": {"source": "last surface RenderStats; may remain zero or stale when acquisition is skipped",
                "geometry": self.render_stats.geometry,
                "draw_calls": self.render_stats.draw_calls, "visible_batches": self.render_stats.visible_batches,
                "visible_vertices": self.render_stats.visible_vertices, "texture_binds": self.render_stats.texture_binds,
                "material_changes": self.render_stats.material_changes},
            "resident": {
                "quality": self.installed_quality.name(), "lighting": self.lighting_quality.name(),
                "filtering": self.filtering.name(), "reflection_enabled": self.reflections_enabled,
                "flashlight_shadow_edge": self.flashlight_shadow.as_ref().map(|shadow| shadow.edge),
                "reflection_anchors": self.reflection_targets.anchors(),
                "reflection_probes": probes, "active_probe": self.active_probe,
                "active_plane": self.active_plane, "planar_passes_this_frame": self.reflection_passes, "planar_resident": self.reflection_targets.planar().is_some(),
                "lighting_uniform": uniform.map(|value| serde_json::json!({
                    "fog_density": value.fog_density, "fog_region_count": value.fog_region_count})),
                "world": world, "props": props, "dynamic": dynamic, "characters": characters, "pistol_view_lighting": self.pistol_view_lighting_diagnostic(),
                "lighting": self.live.as_ref().map(gpu::lighting::Lighting::diagnostic),
                "runtime_visibility_scene": self.world_surfaces.is_some(),
                "real_character_self_shadows": self.real_character_self_shadows,
                "posed_self_visibility": {"nodes":self.static_visibility.posed.node_count,"triangles":self.static_visibility.posed.triangle_count,"generation":self.static_visibility.posed.generation,"ambient_vertices":self.static_visibility.posed.ambient.vertex_count(),"ambient_device_bytes":self.static_visibility.posed.ambient.device_bytes(),"error":self.static_visibility.posed.error},
                "movable_visibility": self.dynamic_visibility.stats(),
                "movable_visibility_error": self.dynamic_visibility_error,
                "entity_uniform_bytes": std::mem::size_of::<EnvironmentUniform>(),
            },
            "frame": {"drawable": [self.drawable_size.width, self.drawable_size.height],
                "scene_size": self.post.as_ref().and_then(PostProcess::diagnostic_scene_size)
                    .map(|size| [size.width, size.height]),
                "scene_format": "Rgba16Float linear HDR", "base_color_format": "Rgba8UnormSrgb decoded to linear",
                "world_uploaded_selector": self.world_pipeline.as_ref().and_then(WorldPipeline::uploaded_visual_selector),
                "scene_uploaded_selector": self.scene_pipeline.as_ref().and_then(WorldPipeline::uploaded_visual_selector),
                "culling": self.culling, "bloom_requested": self.bloom_requested,
                "bloom_allowed": self.bloom_requested && !self.visual_diagnostic_active(),
                "diagnostic_identity_post": self.visual_diagnostic_active(),
                "display_encoding": if self.visual_diagnostic_active() {
                    "numeric diagnostic RGB converted to linear with inverse sRGB, then one presentation encoding; no exposure, shoulder, grade or bloom"
                } else { "linear HDR + bloom, fixed exposure, hue-preserving shoulder, sRGB, display grade" },
                "sky_decals_effects_suppressed": self.visual_diagnostic_active()},
        });
        logging::info(format!("[visual-diagnostic] {receipt}"));
    }

    /// Reject capture work after a fatal device or drawable failure.
    fn validate_capture_device(&mut self) -> Result<(), String> {
        if self.check_device_lost() {
            return Err(self
                .fatal
                .clone()
                .unwrap_or_else(|| "GPU device unavailable for capture".to_string()));
        }
        validate_drawable(
            self.drawable_size,
            self.device.limits().max_texture_dimension_2d,
        )?;
        #[cfg(feature = "visual-diagnostics")]
        self.audit_character_deformation()?;
        Ok(())
    }

    #[cfg(feature = "visual-diagnostics")]
    fn audit_character_deformation(&self) -> Result<(), String> {
        if std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_SKIN_AUDIT").as_deref() == Ok("1")
            && let Some(characters) = &self.world_characters
        {
            characters.audit_deformation(&self.device, &self.queue, &self.characters)?;
        }
        Ok(())
    }

    pub(super) fn trace_posed_ambient(&self) {
        if std::env::var("PLACES_BENCH").as_deref() != Ok("1")
            || std::env::var_os("PLACES_POSED_AMBIENT_DUMP").is_none()
        {
            return;
        }
        match self
            .static_visibility
            .posed
            .ambient
            .diagnostic_values(&self.device, &self.queue)
        {
            Ok(values) => logging::info(format!(
                "[posed-ambient] {}",
                serde_json::json!({"values":values})
            )),
            Err(error) => logging::info(format!(
                "[posed-ambient] {}",
                serde_json::json!({"error":error})
            )),
        }
    }

    /// Reads back the last rendered frame as a top-down RGBA8 image.
    ///
    /// The post path's presented image already carries the resolved scene and
    /// the HUD in raw display space, so the capture re-encodes that chain — the same pipelines, bind
    /// groups, camera state and CPU frustum test the last [`Self::render_scene`]
    /// used — and copies the presented image into an offscreen `Rgba8Unorm`
    /// capture texture with no transfer function, so the measured pixels are
    /// exactly the displayed values (an sRGB capture target would add a
    /// hardware conversion to every one). The direct fallback renders through the surface-format
    /// pipeline into an sRGB capture texture instead, exactly as it presents.
    /// Rendering offscreen rather than reading the acquired surface makes both
    /// paths work with `PLACES_BENCH_NOSWAP`.
    ///
    /// This is the one-shot `PLACES_CAPTURE` developer diagnostic, not a frame
    /// path: an ordinary frame creates no capture resource, and one capture
    /// allocates only for its own duration.
    ///
    /// # Errors
    ///
    /// Returns a message when the drawable is empty, no frame has been
    /// rendered, or the world pipeline/depth target has not been built.
    pub fn capture_default_framebuffer(
        &mut self,
    ) -> Result<crate::engine::loader::RawImage, String> {
        self.validate_capture_device()?;
        self.prepare_capture_ambient();
        if self.backdrop.is_some() || self.startup_pipelines.is_some() {
            return self.capture_startup_frame();
        }
        if self.frozen_transition.is_some() {
            return self.capture_transition_frame();
        }
        if self.drawable_size.is_empty() {
            return Err("drawable has zero size; nothing to capture".to_string());
        }
        let Some(frame) = self.last_frame else {
            return Err("no frame has been rendered yet; nothing to capture".to_string());
        };
        let Some(pipeline) = self.world_pipeline.as_ref() else {
            return Err("the world pipeline is not built; nothing to capture".to_string());
        };
        let width = self.drawable_size.width.max(1);
        let height = self.drawable_size.height.max(1);
        // The post path copies the raw presented image with no transfer
        // function, so its capture texture is raw too; only the direct
        // fallback renders through the surface-format pipeline and needs the
        // surface's format here.
        let post_presented = self
            .post
            .as_ref()
            .and_then(PostProcess::presented_view)
            .is_some();
        if !post_presented && self.depth.is_none() {
            return Err("the depth target does not exist; nothing to capture".into());
        }
        let format = if post_presented {
            PRESENTED_FORMAT
        } else {
            capture_format(pipeline.format())
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-wgpu-capture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("capture-started");
        // The presented target already carries the frame *and* the HUD (the
        // post path blends the UI into it before encoding it to the surface),
        // so the post-path capture is its raw copy: display-space bytes
        // with no sRGB round trip. The
        // direct fallback re-renders the body and replays the last UI list.
        self.submit_capture_scene(&view, &frame);
        if post_presented {
            // The capture re-renders the resolved scene into the presented
            // target, replays the HUD there, then copies the presented image into
            // the capture target. Re-rendering rather than copying the live
            // presented image keeps `PLACES_BENCH_NOSWAP` captures working even
            // when no surface texture could be acquired.
            let presented = self
                .post
                .as_ref()
                .and_then(PostProcess::presented_view)
                .cloned();
            if let Some(presented_size) = presented {
                if !self.last_ui.is_empty() {
                    self.ensure_ui_pipeline(PRESENTED_FORMAT);
                    let presented_drawable = self.presented_drawable();
                    if let Some(ui) = self.ui.as_mut() {
                        let ui_vertices = std::mem::take(&mut self.last_ui);
                        let _draw_stats = ui.render(
                            &self.device,
                            &self.queue,
                            &presented_size,
                            &ui_vertices,
                            presented_drawable,
                            None,
                        );
                        self.last_ui = ui_vertices;
                    }
                }
                let mut copy =
                    self.device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("places-wgpu-capture-presented"),
                        });
                if let Some(post) = self.post.as_ref() {
                    post.encode_present_raw_to(&mut copy, &view);
                }
                let _submission_2 = self.queue.submit([copy.finish()]);
            }
        } else {
            self.replay_capture_ui(&view, self.config.format, self.drawable_size);
        }
        let captured = read_back_rgba(&self.device, &self.queue, &texture, width, height, format);
        drop(view);
        drop(texture);
        #[cfg(feature = "visual-diagnostics")]
        self.trace_gpu_resources("capture-finished");
        captured
    }

    fn capture_transition_frame(&self) -> Result<crate::engine::loader::RawImage, String> {
        let post = self
            .post
            .as_ref()
            .filter(|post| post.presented_view().is_some())
            .ok_or("Frozen transition has no presented target")?;
        let width = self.drawable_size.width.max(1);
        let height = self.drawable_size.height.max(1);
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("places-transition-capture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            texture_binding_view_dimension: None,
            format: PRESENTED_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-copy-frozen-display"),
            });
        post.encode_present_raw_to(&mut encoder, &view);
        let _submitted = self.queue.submit([encoder.finish()]);
        read_back_rgba(
            &self.device,
            &self.queue,
            &texture,
            width,
            height,
            PRESENTED_FORMAT,
        )
    }

    pub(super) fn replay_capture_ui(
        &mut self,
        view: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        drawable: DrawableSize,
    ) {
        if self.last_ui.is_empty() {
            return;
        }
        self.ensure_ui_pipeline(format);
        if let Some(ui) = self.ui.as_mut() {
            let _stats = ui.render(
                &self.device,
                &self.queue,
                view,
                &self.last_ui,
                drawable,
                None,
            );
        }
    }

    /// Submits the capture's scene and then receipts the exact encoded totals.
    fn submit_capture_scene(&mut self, view: &wgpu::TextureView, frame: &gpu::world::WorldFrame) {
        self.prepare_visibility(frame);
        self.update_receiver_motion();
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("places-wgpu-capture"),
            });
        if let Some(characters) = self.world_characters.as_mut() {
            characters.encode_blend_poses(&mut encoder);
        }
        let timing = std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_TIMED_CAPTURE").as_deref() == Ok("1");
        if timing {
            self.gpu_timer.begin_frame(&self.queue);
        }
        if let Some(live) = &mut self.live {
            live.clusters.encode(
                &mut encoder,
                &self.queue,
                &self.gpu_timer,
                frame.view_projection,
            );
        }
        let timer = timing.then_some(&self.gpu_timer);
        let (capture_totals, resolve) =
            if let Some(post) = self.post.as_ref().filter(|post| post.is_ready()) {
                self.encode_post_into(&mut encoder, post, frame, timer, None, None)
            } else {
                (self.encode_direct(&mut encoder, view, frame, timer), None)
            };
        if let (Some(path), Some(post)) = (resolve, &self.post) {
            drop(post.resolve_begin(&mut encoder, path, timer));
        }
        if self.queue.submit([encoder.finish()]).is_some() {
            self.finish_receiver_motion();
        }
        if timing {
            self.gpu_timer.finish_frame_submitted(&self.queue);
            let mut completed = true;
            // The first poll retires the original submission. Collecting then
            // submits the timestamp resolve; the second poll completes that
            // map. Match the existing production timer's Metal ordering.
            for _ in 0_u8..2_u8 {
                if self
                    .device
                    .poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: Some(std::time::Duration::from_secs(5)),
                    })
                    .is_err()
                {
                    completed = false;
                    break;
                }
                self.gpu_timer.collect_ready(&self.device, &self.queue);
            }
            crate::engine::logging::info(format_args!(
                "PILOT_CAPTURE_TIMING completed={completed} drawable={}x{} draws={} status={:?}",
                self.drawable_size.width,
                self.drawable_size.height,
                capture_totals.draw_calls,
                self.gpu_timer.status(),
            ));
        }
        #[cfg(feature = "visual-diagnostics")]
        self.trace_visual_diagnostic("capture", Some(&capture_totals));
    }

    /// Explicit stress diagnostics sample once a second at 60 fps; normal
    /// builds compile out the field, branch and all counter work.
    #[cfg(feature = "visual-diagnostics")]
    pub(super) fn trace_gpu_resource_frame(&mut self) {
        let Some(trace) = self.gpu_resource_trace.as_mut() else {
            return;
        };
        trace.frame = trace.frame.saturating_add(1);
        if trace.frame == 1 || trace.frame.is_multiple_of(60) {
            self.trace_gpu_resources("frame");
        }
    }

    /// HAL counters include resources kept alive by submitted work and bind
    /// groups. Logging is limited to opt-in lifecycle and periodic samples.
    #[cfg(feature = "visual-diagnostics")]
    pub(super) fn trace_gpu_resources(&mut self, event: &str) {
        let Some(trace) = self.gpu_resource_trace.as_mut() else {
            return;
        };
        let counters = self.device.get_internal_counters().hal;
        let current = [
            counters.buffers.read(),
            counters.textures.read(),
            counters.texture_views.read(),
            counters.bind_groups.read(),
            counters.bind_group_layouts.read(),
            counters.render_pipelines.read(),
            counters.compute_pipelines.read(),
            counters.pipeline_layouts.read(),
            counters.samplers.read(),
            counters.command_encoders.read(),
            counters.shader_modules.read(),
            counters.query_sets.read(),
            counters.fences.read(),
            counters.memory_allocations.read(),
            counters.buffer_memory.read(),
            counters.texture_memory.read(),
        ];
        for (peak, live) in trace.peak.iter_mut().zip(current) {
            *peak = (*peak).max(live);
        }
        let (frame, peak) = (trace.frame, trace.peak);
        let supports_memory_counters = self.adapter_info.backend != wgpu::Backend::Metal;
        #[cfg(target_os = "macos")]
        let metal_layer = self.metal_layer_diagnostics();
        #[cfg(not(target_os = "macos"))]
        let metal_layer: Option<serde_json::Value> = None;
        let model_stats = self.prop_assets.stats();
        let receipt = serde_json::json!({
            "allocator": allocation_report_for_event(&self.device, event, frame),
            "unix_time_us":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok().and_then(|duration|u64::try_from(duration.as_micros()).ok()),
            "event": event, "frame": frame, "level": self.level_id,
            "backend": surface::native_backend_label(),
            "live": Self::describe_gpu_counters(current, supports_memory_counters),
            "observed_peak": Self::describe_gpu_counters(peak, supports_memory_counters),
            "memory_scope": "HAL-reported bytes where supported; Metal HAL memory counters unavailable. Texel budgets below exclude driver overhead and are partial, not summed allocations; active/pending caches may share sheets.",
            "model_cpu": {"geometry_and_skin_vertex_bytes":model_stats.geometry_and_skin_bytes,"encoded_glb_bytes":model_stats.encoded_input_bytes,"decoded_texture_bytes":model_stats.texture_bytes,"scope":"One shared model cache; decoded images overlap prop textures and are not added twice. Excludes animation metadata."},
            "texture_cache": self.textures.diagnostic_retention(),
            "pending_texture_cache": self.prepared_install.as_ref().map(|pending| pending.textures.diagnostic_retention()),
            "receiver_history_bytes": self.receiver_history.bytes(),
            "retiring_history_bytes": self.retiring_history_bytes,
            "post_attachment_texel_bytes": self.post.as_ref().map_or(0, PostProcess::attachment_bytes),
            "tool_depth_texel_bytes": self.retained_tool_depth_bytes(),
            "frozen_frame_texel_bytes": self.retained_frozen_bytes(),
            "post_retiring": self.post_retiring,
            "admission": {
                "resident_including_retiring": self.resident_world_charge(),
                "retiring_world": self.retiring_world_bytes,
                "pending": self.pending_world_charge(),
                "frame": self.live_frame_bytes(),
                "budget": self.gpu_budget.limit,
                "lighting_including_staging": self.light_bytes(),
                "posed_bytes": self.static_visibility.posed.device_bytes(),
                "rigid_bytes": self.live.as_ref().map_or(0, |live| live.probes.body_bytes()),
                "reflection_capture_bytes": self.reflection_targets.device_bytes(self.capture_view),
                "flashlight_depth_bytes": self.flashlight_shadow.as_ref().map_or(0, |shadow| u64::from(shadow.edge).pow(2).saturating_mul(4)),
            },
            "planar_live_bytes": self.live_planar_bytes(),
            "planar_retiring_bytes": self.retiring_planar_bytes,
            "runtime_image_extra_bytes": self.textures.runtime_extra_bytes(),
            "refraction": self.refraction_diagnostics(),
            "water": self.water_diagnostics(),
            "lighting": self.live.as_ref().map(gpu::lighting::Lighting::diagnostic),
            "prop_geometry": self.world_props.as_ref().map(|props| serde_json::json!({"vertex_bytes":props.stats().vertex_bytes,"index_bytes":props.stats().index_bytes,"instance_bytes":props.stats().instance_bytes,"canonical_meshes":props.stats().canonical_meshes,"canonical_instances":props.stats().canonical_instances,"buffer_requested_bytes":props.geometry_buffer_bytes(),"layout":"shared geometry with placement transforms and tints, literal buffers for unmatched meshes"})),
            "transparency_sort_scratch_bytes": {"scene":self.scene_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes), "emission":self.emissive_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes), "capture":self.capture_pipeline.as_ref().map_or(0, WorldPipeline::transparency_scratch_bytes)},
            "character_geometry": self.world_characters.as_ref().map(|characters|serde_json::json!({"vertex_bytes":characters.stats().vertex_bytes,"index_bytes":characters.stats().index_bytes,"characters":characters.stats().characters,"shared_models":characters.stats().meshes,"transparency_cpu_bytes":characters.transparency_cpu_bytes(),"blend_batch_cpu_bytes":characters.blend_batch_cpu_bytes(),"blend_batch_gpu_bytes":characters.blend_batch_gpu_bytes(),"receiver_preparation":characters.receiver_preparation_diagnostics()})),
            "drawable": [self.drawable_size.width, self.drawable_size.height],
            "surface_present_mode": surface::present_mode_label(self.config.present_mode),
            "surface_desired_frame_latency": self.config.desired_maximum_frame_latency,
            "surface_format": format!("{:?}", self.config.format),
            "metal_layer": metal_layer,
            "window_native_focus": self.window.as_ref().map(Window::has_input_focus),
            "window_native_flags": self.window.as_ref().map(|window| format!("{:?}", window.window_flags())),
            "mip_cpu_worker_running":gpu::texture::is_preparing(),
            "staging": self.prepared_install.is_some(), "fatal": self.fatal,
        });
        logging::info(format!("[gpu-resources] {receipt}"));
    }

    #[cfg(feature = "visual-diagnostics")]
    fn describe_gpu_counters(values: [isize; 16], supported_memory: bool) -> serde_json::Value {
        let names = [
            "buffers",
            "textures",
            "texture_views",
            "bind_groups",
            "bind_group_layouts",
            "render_pipelines",
            "compute_pipelines",
            "pipeline_layouts",
            "samplers",
            "command_encoders",
            "shader_modules",
            "query_sets",
            "fences",
            "memory_allocations",
            "buffer_bytes",
            "texture_bytes",
        ];
        serde_json::Value::Object(
            names
                .into_iter()
                .zip(values)
                .map(|(name, value)| {
                    let encoded_value = if !supported_memory
                        && matches!(
                            name,
                            "buffer_bytes" | "texture_bytes" | "memory_allocations"
                        ) {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!(value)
                    };
                    (name.to_string(), encoded_value)
                })
                .collect(),
        )
    }

    #[cfg(all(feature = "visual-diagnostics", target_os = "macos"))]
    fn metal_layer_diagnostics(&self) -> Option<serde_json::Value> {
        // SAFETY: Read-only properties under the HAL layer lock; neither the
        // guarded surface nor its native resources are mutated or destroyed.
        let surface = unsafe { self.surface.as_ref()?.as_hal::<wgpu::hal::api::Metal>() }?;
        let layer = surface.render_layer().lock();
        let drawable = layer.drawableSize();
        let state = serde_json::json!({
            "display_sync_enabled": layer.displaySyncEnabled(),
            "maximum_drawable_count": layer.maximumDrawableCount(),
            "presents_with_transaction": layer.presentsWithTransaction(),
            "allows_next_drawable_timeout": layer.allowsNextDrawableTimeout(),
            "drawable": [drawable.width, drawable.height],
        });
        drop(layer);
        Some(state)
    }
}
