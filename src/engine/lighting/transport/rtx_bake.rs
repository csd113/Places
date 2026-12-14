//! Compiler-scoped hardware ray queries and Full bake diagnostics. The live
//! renderer and editor previews do not select this backend.
use std::cell::RefCell;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use super::{
    AtomicBool, LightmapFailure, Ordering, TransportEmitter, TransportReceiver, TransportScene,
};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::engine::lighting::lightmap::{Chart, LightmapConfig, LightmapPatch};
#[cfg(any(target_os = "macos", target_os = "windows"))]
use crate::engine::lighting::transport_surfaces::{AlbedoResolution, albedo::AlbedoJobs};

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) const FULL_TRIANGLE_LIMIT: usize = 2_000_000;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) const FULL_TRIANGLE_TRIAL_LIMIT: usize = 4_000_000;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) const FULL_TRIANGLE_LIMIT_ENV: &str = "PLACES_BAKE_FULL_TRIANGLES";

/// The production admission limit, unless an explicit bounded trial opts in.
///
/// The default stays at two million. A trial value is accepted only between
/// the production limit and four million; the existing transport ceiling,
/// device buffer/binding checks and phase storage budget still apply after
/// this admission check.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) fn configured_full_triangle_limit() -> Result<usize, String> {
    let Ok(value) = std::env::var(FULL_TRIANGLE_LIMIT_ENV) else {
        return Ok(FULL_TRIANGLE_LIMIT);
    };
    if value.trim().is_empty() {
        return Ok(FULL_TRIANGLE_LIMIT);
    }
    let limit = value.trim().parse::<usize>().map_err(|error| {
        format!("{FULL_TRIANGLE_LIMIT_ENV} must be a whole triangle count: {error}")
    })?;
    if !(FULL_TRIANGLE_LIMIT..=FULL_TRIANGLE_TRIAL_LIMIT).contains(&limit) {
        return Err(format!(
            "{FULL_TRIANGLE_LIMIT_ENV}={limit} is outside the explicit trial range {FULL_TRIANGLE_LIMIT}..={FULL_TRIANGLE_TRIAL_LIMIT}"
        ));
    }
    Ok(limit)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) mod device;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) mod transport;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) use transport::post::assemble_resident_atlas;

#[cfg(test)]
#[path = "../../tests/rtx_probe_phase.rs"]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum HardwareBackend {
    #[default]
    Vulkan,
    Metal,
}

impl HardwareBackend {
    const fn is_native(self) -> bool {
        match self {
            Self::Vulkan => cfg!(target_os = "windows"),
            Self::Metal => cfg!(target_os = "macos"),
        }
    }

    const fn full_result(self, cpu_fallback: bool) -> LightingBakeBackend {
        match (self, cpu_fallback) {
            (Self::Metal, false) => LightingBakeBackend::MetalFull,
            (Self::Metal, true) => LightingBakeBackend::MetalFullWithCpu,
            (Self::Vulkan, false) => LightingBakeBackend::RtxFull,
            (Self::Vulkan, true) => LightingBakeBackend::RtxFullWithCpu,
        }
    }
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct SurfacePostReport {
    denoised_texels: u32,
    denoise_rays: u32,
    filled_texels: u32,
    fill_target_texels: u32,
    fill_rays: u32,
    planning_ms: f64,
    setup_ms: f64,
    packing_ms: f64,
    upload_wait_ms: f64,
    upload_submissions: usize,
    tile_submissions: usize,
    dispatches: usize,
    encode_submit_ms: f64,
    tile_wait_ms: f64,
    readback_ms: f64,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct AtlasReport {
    pages: usize,
    batches: usize,
    milliseconds: f64,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub(super) struct ChartWaterReport {
    receiver_rows: usize,
    water_bodies: usize,
    gpu_rows: usize,
    attenuated_rows: usize,
    readback_batches: usize,
    // Installed into the shared receivers and retained by the compiler attempt.
    applied: bool,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
enum WallShadowSkip {
    NoRectangleSources,
    NoReceiverRays,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
struct WallShadowReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped: Option<WallShadowSkip>,
    considered_charts: usize,
    candidate_emitters: usize,
    selected_charts: usize,
    gpu_rays: usize,
    hardware_queries: u64,
    readback_batches: usize,
    applied: bool,
    refinement_adopted: bool,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct DiffuseReport {
    pub(super) setup_ms: f64,
    pub(super) dispatch_ms: f64,
    pub(super) readback_ms: f64,
    pub(super) receiver_rays: usize,
    pub(super) gpu_rays: u64,
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) shadow_and_connectivity_rays: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) probe_activation: Option<ProbeActivationReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) probe_compression: Option<ProbeCompressionReport>,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct ProbeActivationReport {
    pub(super) gpu_water_probes: u32,
    /// GPU near-surface checks for activation. Compiler phase selection is separate.
    pub(super) gpu_near_probes: u32,
    pub(super) gpu_near_blocked_probes: u32,
    /// Rows whose geometry was already checked while selecting the lattice phase.
    pub(super) gpu_phase_reused_probes: u32,
    pub(super) gpu_outward_checks: u32,
    pub(super) gpu_closed_probes: u32,
    pub(super) active_probes: usize,
    pub(super) attenuated_probes: usize,
    pub(super) milliseconds: f64,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct ProbePhaseReport {
    pub(super) applied: bool,
    pub(super) evaluated_phases: usize,
    pub(super) selected_phase: usize,
    pub(super) centered_rooms: usize,
    pub(super) selected_rooms: usize,
    pub(super) gpu_rows: u64,
    pub(super) gpu_near_checks: u64,
    pub(super) gpu_outward_checks: u64,
    pub(super) milliseconds: f64,
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct MaterialAlbedoReport {
    pub(super) applied: bool,
    pub(super) destinations: usize,
    pub(super) image_groups: usize,
    pub(super) batches: usize,
    pub(super) gpu_material_rows: u64,
    pub(super) gpu_prop_rows: u64,
    pub(super) gpu_mean_samples: u64,
    pub(super) gpu_prop_reads: u64,
    pub(super) milliseconds: f64,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct ProbeCompressionReport {
    pub(super) gpu_pairs: u32,
    pub(super) milliseconds: f64,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct IndirectReport {
    pub(super) gpu_texels: usize,
    pub(super) dispatches: usize,
    pub(super) milliseconds: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BakeBackend {
    Auto,
    Cpu,
    #[cfg(target_os = "macos")]
    Metal,
    Rtx,
    RtxUnchecked,
    RtxFullRequired,
    MetalFullRequired,
}

pub const BACKEND_ENV: &str = "PLACES_BAKE_BACKEND";

impl BakeBackend {
    pub(crate) fn selected() -> Result<Self, String> {
        match std::env::var(BACKEND_ENV).as_deref() {
            Ok("" | "auto") | Err(std::env::VarError::NotPresent) => Ok(Self::Auto),
            Ok("cpu") => Ok(Self::Cpu),
            #[cfg(target_os = "macos")]
            Ok("metal-certified") => Ok(Self::Metal),
            Ok("rtx") => Ok(Self::Rtx),
            Ok("rtx-unchecked") => Ok(Self::RtxUnchecked),
            Ok("rtx-full" | "rtx-full-required") => Ok(Self::RtxFullRequired),
            Ok("metal-full-required") => Ok(Self::MetalFullRequired),
            Ok(value) => Err(format!("unknown PLACES_BAKE_BACKEND value: {value}")),
            Err(error) => Err(format!("could not read PLACES_BAKE_BACKEND: {error}")),
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Auto => "native GPU",
            Self::Cpu => "CPU",
            Self::MetalFullRequired => "Metal GPU",
            Self::RtxFullRequired => "Vulkan RTX",
            #[cfg(target_os = "macos")]
            Self::Metal => "Metal + CPU",
            Self::Rtx => "RTX + CPU",
            Self::RtxUnchecked => "unchecked RTX + CPU",
        }
    }

    pub(crate) const fn requires_gpu(self) -> bool {
        matches!(self, Self::MetalFullRequired | Self::RtxFullRequired)
    }

    pub(crate) const fn cache_key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            #[cfg(target_os = "macos")]
            Self::Metal => "metal-direct-certified",
            Self::Rtx => "rtx",
            Self::RtxUnchecked => "rtx-unchecked",
            // Previous Auto builds could publish CPU lighting under a GPU
            // request key. Only the strict build path can write these keys.
            Self::RtxFullRequired => "vulkan-rtx-full-required-v1",
            Self::MetalFullRequired => "metal-full-required-v1",
        }
    }
}

/// Actual result of a Full lighting build or reuse decision.
#[derive(Clone, Copy, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LightingBakeBackend {
    Cpu,
    #[default]
    CpuFallback,
    MetalCertified,
    #[serde(rename = "metal-ray-query-full")]
    MetalFull,
    #[serde(rename = "metal-ray-query-full+cpu")]
    MetalFullWithCpu,
    #[serde(rename = "vulkan-rtx-ray-query-full")]
    RtxFull,
    #[serde(rename = "vulkan-rtx-ray-query-full+cpu")]
    RtxFullWithCpu,
    #[serde(rename = "vulkan-rtx-ray-query+cpu")]
    RtxChecked,
    #[serde(rename = "vulkan-rtx-ray-query-unchecked+cpu")]
    RtxUnchecked,
    NoLightmaps,
    Reused,
}

impl LightingBakeBackend {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU",
            Self::CpuFallback => "CPU fallback",
            Self::MetalCertified => "Metal certified direct + CPU",
            Self::MetalFull => "Metal Full GPU transport",
            Self::MetalFullWithCpu => "Metal Full GPU transport with CPU fallback",
            Self::RtxFull => "RTX GPU",
            Self::RtxFullWithCpu => "RTX GPU with CPU fallback",
            Self::RtxChecked => "RTX checked + CPU",
            Self::RtxUnchecked => "RTX unchecked direct + CPU",
            Self::NoLightmaps => "no lightmap charts",
            Self::Reused => "reused lighting",
        }
    }
}

/// Evidence collected from missing GPU writes, never inferred from proximity.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MissingSample {
    pub index: usize,
    pub batch: usize,
    pub first: usize,
    pub end: usize,
    pub position: [f32; 3],
    pub surface: Option<u32>,
    pub triangle: Option<[[f32; 3]; 3]>,
    pub room: Option<usize>,
    pub pass: String,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct CoverageFailure {
    pub samples: Vec<MissingSample>,
    pub bounds: Option<[[f32; 3]; 2]>,
}

pub const SAMPLE_LIMIT: usize = 6;

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl CoverageFailure {
    pub(super) fn missing(&mut self, sample: MissingSample) {
        let point = sample.position;
        if !point.into_iter().all(f32::is_finite) {
            return;
        }
        let [lo, hi] = self.bounds.get_or_insert([point, point]);
        for ((min, max), v) in lo.iter_mut().zip(hi).zip(point) {
            *min = min.min(v);
            *max = max.max(v);
        }
        // Spread examples across distinct dispatches, not adjacent texels.
        if self.samples.len() < SAMPLE_LIMIT
            && !self
                .samples
                .iter()
                .any(|p| p.pass == sample.pass && p.batch == sample.batch)
        {
            self.samples.push(sample);
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl MissingSample {
    pub(super) fn receiver(
        scene: &TransportScene,
        receiver: &TransportReceiver,
        index: usize,
        first: usize,
        end: usize,
        batch: usize,
        pass: String,
    ) -> Self {
        let triangle = usize::try_from(receiver.surface)
            .ok()
            .and_then(|i| scene.triangles.get(i))
            .map(|t| [t.p0, t.p1, t.p2]);
        Self {
            index,
            first,
            end,
            batch,
            pass,
            position: receiver.position,
            triangle,
            surface: triangle.map(|_| receiver.surface),
            room: None,
        }
    }
}

/// Hardware attempt and its fallback diagnostics for a fresh Full build.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct RtxBakeReport {
    #[serde(skip)]
    pub(crate) coverage_failure: Option<Box<CoverageFailure>>,
    backend_used: LightingBakeBackend,
    hardware: HardwareBackend,
    pub(super) unchecked: bool,
    pub(super) full_transport: bool,
    require_full: bool,
    pub(super) diffuse: Vec<DiffuseReport>,
    pub(super) diffuse_fallbacks: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) indirect: Vec<IndirectReport>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) indirect_fallbacks: Vec<String>,
    pub(super) full_direct: Vec<DirectReport>,
    pub(super) full_direct_fallbacks: Vec<String>,
    pub(super) probes: Vec<DiffuseReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) probe_phase: Option<ProbePhaseReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) probe_phase_failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) material_albedo: Option<MaterialAlbedoReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    material_albedo_failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chart_water: Option<ChartWaterReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    chart_water_failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wall_shadows: Option<WallShadowReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    wall_shadows_failure: Option<String>,
    #[serde(skip)]
    strict_phase_output_rows: usize,
    #[serde(skip)]
    strict_phase_output_layers: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_atlas_layers: Option<usize>,
    #[serde(skip)]
    pub(super) base_probe_clearance: Option<std::sync::Arc<[bool]>>,
    pub(super) probe_fallbacks: Vec<String>,
    pub(super) surface_post: Vec<SurfacePostReport>,
    pub(super) surface_post_fallbacks: Vec<String>,
    pub(super) atlases: Vec<AtlasReport>,
    pub(super) atlas_fallbacks: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    reflection_prefilter_fallbacks: Vec<String>,
    fallback_reason: Option<String>,
    adapter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    buffer_limits: Option<[u64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_device_error: Option<String>,
    device_and_pipeline_ms: f64,
    geometry_and_as_ms: f64,
    ray_upload_ms: f64,
    submit_and_wait_ms: f64,
    readback_ms: f64,
    exact_resolve_ms: f64,
    pub(super) stencil_plan_ms: f64,
    pub(super) stencil_apply_ms: f64,
    pub(super) base_direct_ms: f64,
    /// Input triangles before transmissive exclusions.
    input_triangles: usize,
    /// Submitted opaque triangles in the hardware primitive mapping.
    opaque_triangles: usize,
    /// Submitted opaque plus alpha triangles.
    triangles: usize,
    excluded_triangles: usize,
    /// Effective Full admission limit for this attempt (2M by default, bounded
    /// trial up to 4M only when explicitly requested).
    #[serde(default)]
    triangle_limit: usize,
    alpha_cutout_triangles: usize,
    alpha_blend_triangles: usize,
    batches: usize,
    query_rays: usize,
    gpu_traced_rays: usize,
    gpu_hits: usize,
    gpu_misses: usize,
    certified_blockers: usize,
    accepted_gpu_hits: usize,
    accepted_gpu_misses: usize,
    cpu_certificate_rays: usize,
    pub(super) duplicate_cpu_rays: usize,
    pub(super) query_cpu_fallbacks: usize,
    pub(super) unsupported_material_rays: usize,
    discarded_gpu_rays: usize,
    whole_pass_rays: usize,
}

impl RtxBakeReport {
    pub(crate) fn required_failure(&self, quality: &str, reason: &str) -> String {
        let adapter = self.adapter.as_deref().unwrap_or("not opened");
        let limits = self
            .buffer_limits
            .map_or_else(String::new, |[buffer, binding]| {
                format!(", max buffer {buffer} B, max storage binding {binding} B")
            });
        let fault = self
            .first_device_error
            .as_deref()
            .map_or_else(String::new, |error| format!("\nFirst GPU fault: {error}"));
        let coverage = self.output_atlas_layers.map_or_else(String::new, |layers| {
            format!(
                "\nOutput layers {layers}, receipts: direct {}, indirect {}, surface post {}, atlas {}",
                self.full_direct.len(),
                self.indirect.len(),
                self.surface_post.len(),
                self.atlases.len()
            )
        });
        format!(
            "required {:?} {quality} bake failed: {reason}\nGPU: {adapter}; triangles {}, limit {}{limits}{fault}{coverage}",
            self.hardware, self.triangles, self.triangle_limit
        )
    }

    pub(crate) fn full_transport_failure(&self) -> Option<&str> {
        if !self.full_transport {
            return None;
        }
        if let Some(reason) = self.wall_shadows_failure.as_deref() {
            return Some(reason);
        }
        if let Some(reason) = self.chart_water_failure.as_deref() {
            return Some(reason);
        }
        [
            &self.full_direct_fallbacks,
            &self.diffuse_fallbacks,
            &self.indirect_fallbacks,
            &self.probe_fallbacks,
            &self.surface_post_fallbacks,
            &self.atlas_fallbacks,
        ]
        .into_iter()
        .find_map(|reasons| reasons.first().map(String::as_str))
        .or_else(|| self.preparation_failure())
        .or(self.first_device_error.as_deref())
        .or(self.fallback_reason.as_deref())
        .or_else(|| {
            (!self.has_required_probe_phase())
                .then_some("required Metal probes have no complete applied GPU phase receipt")
        })
        .or_else(|| {
            self.probes
                .iter()
                .any(|pass| pass.probe_activation.as_ref().is_none_or(|stage| stage.gpu_water_probes == 0))
                .then_some("Full probes have incomplete GPU activation receipts")
        })
        .or_else(|| {
            self.probes
                .iter()
                .any(|pass| pass.probe_compression.as_ref().is_none_or(|stage| stage.gpu_pairs == 0))
                .then_some("Full probes have incomplete GPU compression receipts")
        })
        .or_else(|| {
            let counts = [
                self.full_direct.len(),
                self.indirect.len(),
                self.surface_post.len(),
                self.atlases.len(),
            ];
            self.output_atlas_layers
                .is_none_or(|layers| counts != [layers; 4])
                .then_some("Full direct, indirect, surface post and atlas receipts do not cover every output layer")
        })
        .or_else(|| {
            let traced = self.full_direct.iter().any(|layer| layer.rays > 0)
                || self
                    .diffuse
                    .iter()
                    .chain(&self.probes)
                    .any(|pass| pass.gpu_rays > 0)
                || self
                    .surface_post
                    .iter()
                    .any(|pass| pass.denoise_rays > 0 || pass.fill_rays > 0);
            (!traced).then_some("Full hardware lighting traced no rays")
        })
    }

    pub(crate) fn preparation_failure(&self) -> Option<&str> {
        self.material_albedo_failure
            .as_deref()
            .or(self.wall_shadows_failure.as_deref())
            .or(self.probe_phase_failure.as_deref())
    }

    pub(crate) fn require_probe_phase_for_output(&mut self, rows: usize, switchable_layers: usize) {
        if self.hardware == HardwareBackend::Metal && self.require_full {
            self.strict_phase_output_rows = rows;
            self.strict_phase_output_layers = switchable_layers.saturating_add(1);
        }
    }

    pub(crate) const fn require_atlas_layers_for_output(&mut self, switchable_layers: usize) {
        self.output_atlas_layers = Some(switchable_layers.saturating_add(1));
    }

    fn has_required_probe_phase(&self) -> bool {
        let rows = self.strict_phase_output_rows;
        if rows == 0 {
            return true;
        }
        self.probe_phase.as_ref().is_some_and(|phase| {
            let expected = u64::try_from(rows.saturating_mul(phase.evaluated_phases));
            phase.applied
                && phase.selected_phase < phase.evaluated_phases
                && phase.evaluated_phases <= 64
                && expected == Ok(phase.gpu_rows)
        }) && self.probes.len() == self.strict_phase_output_layers
            && self.probes.iter().all(|pass| {
                pass.probe_activation.as_ref().is_some_and(|activation| {
                    usize::try_from(activation.gpu_phase_reused_probes) == Ok(rows)
                })
            })
    }

    pub(crate) fn finish_full_transport(&mut self) {
        if self.full_transport {
            self.backend_used = if self.full_transport_failure().is_none() {
                self.hardware.full_result(false)
            } else if !self.full_direct.is_empty()
                || !self.diffuse.is_empty()
                || !self.probes.is_empty()
                || !self.surface_post.is_empty()
            {
                self.hardware.full_result(true)
            } else if matches!(
                self.backend_used,
                LightingBakeBackend::RtxChecked | LightingBakeBackend::RtxUnchecked
            ) {
                self.backend_used
            } else {
                LightingBakeBackend::CpuFallback
            };
        }
    }

    pub(crate) fn base_probe_clearance(&self) -> Option<&[bool]> {
        self.base_probe_clearance.as_deref()
    }

    pub(crate) fn record_reflection_fallback(&mut self, quality: &str, error: &str) {
        self.backend_used = self.hardware.full_result(true);
        self.reflection_prefilter_fallbacks
            .push(format!("{quality}: {error}"));
    }

    pub(crate) const fn backend_used(&self) -> LightingBakeBackend {
        self.backend_used
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn prepare_chart_water(
    scene: &TransportScene,
    receivers: &mut [TransportReceiver],
    cancel: Option<&AtomicBool>,
) -> Result<bool, LightmapFailure> {
    let Some(mut report) = request().filter(|report| report.full_transport) else {
        return Ok(false);
    };
    let result = match transport::chart_water::apply(scene, receivers, cancel, &mut report) {
        Ok(stage) => {
            let execution = if stage.applied {
                "gpu"
            } else if stage.receiver_rows == 0 {
                "no-receivers"
            } else {
                "no-water"
            };
            crate::engine::logging::info(format_args!(
                "[bake-chart-water] execution={execution} receivers={} bodies={} gpu_rows={} attenuated_rows={} readback_batches={}",
                stage.receiver_rows,
                stage.water_bodies,
                stage.gpu_rows,
                stage.attenuated_rows,
                stage.readback_batches,
            ));
            report.chart_water = Some(stage);
            Ok(true)
        }
        Err(reason) => {
            let failure = format!("chart receiver water: {reason}");
            crate::engine::logging::warn(format_args!("[bake-chart-water] {failure}"));
            report.chart_water_failure = Some(failure);
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                Err(LightmapFailure::FillSize)
            } else if report.require_full {
                Err(LightmapFailure::RtxRequired)
            } else {
                Ok(false)
            }
        }
    };
    record(report);
    result
}

/// Record when the renderer's ordinary atlas plan accepts the candidate.
pub(in crate::engine) fn note_wall_refinement() {
    ACTIVE.with(|state| {
        if let Some(walls) = state
            .borrow_mut()
            .as_mut()
            .and_then(|report| report.wall_shadows.as_mut())
            && walls.applied
        {
            walls.refinement_adopted = true;
        }
    });
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) fn prepare_wall_shadows(
    scene: Option<&TransportScene>,
    emitters: &[TransportEmitter],
    charts: &[(LightmapPatch, Chart)],
    config: LightmapConfig,
    has_rectangles: bool,
) -> Result<Option<Vec<usize>>, LightmapFailure> {
    let Some(mut report) = request().filter(|report| report.full_transport) else {
        return Ok(None);
    };
    if !has_rectangles {
        report.wall_shadows = Some(WallShadowReport {
            skipped: Some(WallShadowSkip::NoRectangleSources),
            ..WallShadowReport::default()
        });
        crate::engine::logging::info("[bake-wall-detail] execution=no-rectangle-sources");
        record(report);
        return Ok(Some(Vec::new()));
    }
    let input = transport::wall_shadows::Input {
        scene,
        emitters,
        charts,
        config,
    };
    let output = match transport::wall_shadows::solve(&input, &mut report) {
        Ok(result) => {
            let stage = WallShadowReport {
                skipped: (result.dispatches == 0).then_some(WallShadowSkip::NoReceiverRays),
                considered_charts: result.selection.considered_charts,
                candidate_emitters: result.selection.candidates,
                selected_charts: result.selection.charts.len(),
                gpu_rays: result.selection.rays,
                hardware_queries: result.traversals,
                readback_batches: result.dispatches,
                applied: result.dispatches > 0,
                refinement_adopted: false,
            };
            let execution = if stage.applied {
                "gpu"
            } else {
                "no-receiver-rays"
            };
            crate::engine::logging::info(format_args!(
                "[bake-wall-detail] execution={execution} charts={} candidates={} rays={} selected={} hardware_queries={} readback_batches={}",
                stage.considered_charts,
                stage.candidate_emitters,
                stage.gpu_rays,
                stage.selected_charts,
                stage.hardware_queries,
                stage.readback_batches,
            ));
            report.wall_shadows = Some(stage);
            Ok(Some(result.selection.charts))
        }
        Err(reason) => {
            let failure = format!("wall-shadow chart density: {reason}");
            crate::engine::logging::warn(format_args!("[bake-wall-detail] {failure}"));
            report.wall_shadows_failure = Some(failure);
            if crate::engine::progress::check_cancelled().is_err() {
                Err(LightmapFailure::FillSize)
            } else if report.require_full {
                Err(LightmapFailure::RtxRequired)
            } else {
                Ok(None)
            }
        }
    };
    record(report);
    output
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) fn prepare_material_albedo(
    jobs: &AlbedoJobs,
    triangles: &mut [super::TransportTriangle],
) -> AlbedoResolution {
    let Some(mut report) = request().filter(|report| report.full_transport) else {
        return AlbedoResolution::RequiredFailure;
    };
    let outcome = jobs
        .validate(triangles.len(), report.triangle_limit)
        .and_then(|destinations| {
            if destinations == 0 {
                return Ok(None);
            }
            transport::material_albedo::solve(jobs, triangles, destinations, &mut report).map(Some)
        });
    let result = match outcome {
        Ok(stage) => {
            report.material_albedo = stage;
            AlbedoResolution::Complete
        }
        Err(error) => {
            crate::engine::logging::warn(format_args!(
                "[bake-material-albedo] GPU failure: {error}"
            ));
            report.material_albedo_failure = Some(format!("material albedo preparation: {error}"));
            if report.require_full {
                AlbedoResolution::RequiredFailure
            } else {
                AlbedoResolution::RetryOnCpu
            }
        }
    };
    record(report);
    result
}

#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub(super) struct DirectReport {
    pub(super) empty_rows: usize,
    pub(super) input_bytes: u64,
    pub(super) dispatches: usize,
    pub(super) prepare_ms: f64,
    pub(super) packing_ms: f64,
    pub(super) wait_decode_ms: f64,
    #[serde(default)]
    pub(super) receiver_rows: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) skipped: Option<DirectSkip>,
    pub(super) rays: usize,
    #[serde(default)]
    pub(super) fine_rect_rays: usize,
    pub(super) refined_receivers: usize,
    pub(super) milliseconds: f64,
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum DirectSkip {
    NoDirectSources,
}

#[cfg(target_os = "windows")]
#[derive(Clone, Copy)]
pub(super) enum RayDecision {
    Blocked,
    Visible,
    Cpu,
    CheckMissOnCpu,
}

thread_local! {
    static ACTIVE: RefCell<Option<RtxBakeReport>> = const { RefCell::new(None) };
}

struct Restore(Option<RtxBakeReport>);

impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.with(|state| {
            let _discard = state.replace(self.0.take());
        });
    }
}

/// Scope hardware state to one attempt at a compiler Full lightmap fill.
pub fn with_full_request<T>(
    backend: BakeBackend,
    lightmapped: bool,
    operation: impl FnOnce() -> T,
) -> (T, Option<RtxBakeReport>) {
    if !lightmapped {
        return (operation(), None);
    }
    let hardware = if backend == BakeBackend::MetalFullRequired {
        HardwareBackend::Metal
    } else {
        HardwareBackend::Vulkan
    };
    let (unchecked, full_transport, require_full) = match backend {
        BakeBackend::RtxFullRequired => (true, true, true),
        BakeBackend::MetalFullRequired => (false, true, true),
        BakeBackend::RtxUnchecked => (true, false, false),
        BakeBackend::Rtx => (false, false, false),
        BakeBackend::Auto | BakeBackend::Cpu => return (operation(), None),
        #[cfg(target_os = "macos")]
        BakeBackend::Metal => return (operation(), None),
    };
    let reason = if hardware.is_native() {
        "no eligible Full base-direct stencil"
    } else {
        match hardware {
            HardwareBackend::Metal => "Metal Full lightmap baking is only enabled on macOS",
            HardwareBackend::Vulkan => "Vulkan RTX lightmap baking is only enabled on Windows",
        }
    };
    let triangle_limit = match configured_full_triangle_limit() {
        Ok(limit) => limit,
        Err(error) => {
            crate::engine::logging::warn(format_args!("[bake-rtx-admission] {error}"));
            FULL_TRIANGLE_LIMIT
        }
    };
    if triangle_limit > FULL_TRIANGLE_LIMIT {
        crate::engine::logging::info(format_args!(
            "[bake-rtx-admission] explicit Full triangle trial limit={triangle_limit} default={FULL_TRIANGLE_LIMIT} trial_max={FULL_TRIANGLE_TRIAL_LIMIT}"
        ));
    }
    let restore = Restore(ACTIVE.with(|state| {
        state.replace(Some(RtxBakeReport {
            hardware,
            unchecked,
            full_transport,
            require_full,
            triangle_limit,
            fallback_reason: Some(reason.into()),
            ..RtxBakeReport::default()
        }))
    }));
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let _resident_scope = transport::post::ResidentScope::new();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let _resident_device = device::ResidentScope::new();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let _resident_transport = transport::ResidentScope::new();
    let result = operation();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let first_device_error = device::first_device_error();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let first_device_error = None;
    let report = ACTIVE.with(RefCell::take).map(|mut receipt| {
        receipt.first_device_error = first_device_error;
        receipt
    });
    drop(restore);
    (result, report)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn request() -> Option<RtxBakeReport> {
    ACTIVE.with(|state| {
        state
            .borrow()
            .as_ref()
            .filter(|report| report.hardware.is_native())
            .cloned()
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn record(report: RtxBakeReport) {
    ACTIVE.with(|state| {
        let _previous = state.replace(Some(report));
    });
}

pub(super) fn strict_gpu_active() -> bool {
    ACTIVE.with(|state| {
        state
            .borrow()
            .as_ref()
            .is_some_and(|report| report.require_full)
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) fn full_transport_required() -> bool {
    ACTIVE.with(|state| {
        state
            .borrow()
            .as_ref()
            .is_some_and(|report| report.hardware.is_native() && report.require_full)
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(in crate::engine::lighting) fn full_transport_requested() -> bool {
    ACTIVE.with(|state| {
        state
            .borrow()
            .as_ref()
            .is_some_and(|report| report.hardware.is_native() && report.full_transport)
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn used_full_surface_transport() -> bool {
    ACTIVE.with(|state| {
        state.borrow().as_ref().is_some_and(|report| {
            report.full_direct.iter().any(|pass| pass.skipped.is_none())
                || !report.diffuse.is_empty()
        })
    })
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn record_full_direct(stats: DirectReport) {
    ACTIVE.with(|state| {
        if let Some(report) = state.borrow_mut().as_mut() {
            report.fallback_reason = None;
            report.full_direct.push(stats);
        }
    });
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) fn record_empty_direct(receiver_rows: usize) {
    if full_transport_requested() {
        crate::engine::logging::info(format_args!(
            "[bake-rtx-direct] execution=no-direct-sources receivers={receiver_rows}"
        ));
        record_full_direct(DirectReport {
            receiver_rows,
            skipped: Some(DirectSkip::NoDirectSources),
            ..DirectReport::default()
        });
    }
}

#[cfg(target_os = "windows")]
impl RtxBakeReport {
    pub(super) fn fallback(&mut self, reason: impl Into<String>) {
        self.backend_used = LightingBakeBackend::CpuFallback;
        self.fallback_reason = Some(reason.into());
        // Partial work was abandoned. No ray from it contributed to the output.
        self.certified_blockers = 0;
        self.accepted_gpu_hits = 0;
        self.accepted_gpu_misses = 0;
        self.discarded_gpu_rays = self.gpu_traced_rays;
    }

    pub(super) fn finish(&mut self, whole_pass_rays: usize) {
        self.whole_pass_rays = whole_pass_rays;
        if self.unchecked
            && self
                .accepted_gpu_hits
                .saturating_add(self.accepted_gpu_misses)
                > 0
        {
            self.backend_used = LightingBakeBackend::RtxUnchecked;
            self.fallback_reason = None;
        } else if self.certified_blockers == 0 {
            self.fallback("hardware produced no exact opaque blocker certificates");
        } else {
            self.backend_used = LightingBakeBackend::RtxChecked;
            self.fallback_reason = None;
        }
    }
}
