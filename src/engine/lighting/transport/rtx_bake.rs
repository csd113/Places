//! Compiler-scoped opt-in for opaque hardware visibility. Publishing is
//! still owned by the map compiler. No runtime renderer state is used.
use std::cell::RefCell;

#[cfg(target_os = "windows")]
pub(super) mod device;
#[cfg(target_os = "windows")]
pub(super) mod transport;
#[cfg(target_os = "windows")]
pub(in crate::engine::lighting) use transport::post::assemble_resident_atlas;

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
    denoise_ms: f64,
    fill_ms: f64,
    readback_ms: f64,
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct AtlasReport {
    pages: usize,
    batches: usize,
    milliseconds: f64,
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
}

/// Receipt for the optional Full direct-light backend, independent of the
/// serialized lighting format and of the reflection probe renderer.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct RtxBakeReport {
    backend_used: String,
    pub(super) unchecked: bool,
    pub(super) full_transport: bool,
    require_full: bool,
    pub(super) diffuse: Vec<DiffuseReport>,
    pub(super) diffuse_fallbacks: Vec<String>,
    pub(super) full_direct: Vec<DirectReport>,
    pub(super) full_direct_fallbacks: Vec<String>,
    pub(super) probes: Vec<DiffuseReport>,
    pub(super) probe_fallbacks: Vec<String>,
    pub(super) surface_post: Vec<SurfacePostReport>,
    pub(super) surface_post_fallbacks: Vec<String>,
    pub(super) atlases: Vec<AtlasReport>,
    pub(super) atlas_fallbacks: Vec<String>,
    fallback_reason: Option<String>,
    adapter: Option<String>,
    device_and_pipeline_ms: f64,
    geometry_and_as_ms: f64,
    ray_upload_ms: f64,
    submit_and_wait_ms: f64,
    readback_ms: f64,
    exact_resolve_ms: f64,
    pub(super) stencil_plan_ms: f64,
    pub(super) stencil_apply_ms: f64,
    pub(super) base_direct_ms: f64,
    triangles: usize,
    excluded_triangles: usize,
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
    pub(crate) fn required_failure(&self) -> Option<&str> {
        if !self.require_full {
            return None;
        }
        [
            &self.full_direct_fallbacks,
            &self.diffuse_fallbacks,
            &self.probe_fallbacks,
            &self.surface_post_fallbacks,
            &self.atlas_fallbacks,
        ]
        .into_iter()
        .find_map(|reasons| reasons.first().map(String::as_str))
        .or(self.fallback_reason.as_deref())
        .or_else(|| {
            (self.backend_used != "vulkan-rtx-ray-query-full"
                || self.full_direct.is_empty()
                || self.full_direct.len() != self.surface_post.len()
                || self.surface_post.len() != self.atlases.len())
            .then_some("RTX direct, surface post and atlas receipts do not cover the same layers")
        })
    }

    pub(crate) const fn used_full_gpu(&self) -> bool {
        self.full_transport
            && (!self.full_direct.is_empty()
                || !self.diffuse.is_empty()
                || !self.probes.is_empty()
                || !self.surface_post.is_empty())
    }
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(super) struct DirectReport {
    pub(super) rays: usize,
    pub(super) refined_receivers: usize,
    pub(super) milliseconds: f64,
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

pub fn full_required_selected() -> bool {
    std::env::var("PLACES_BAKE_BACKEND").as_deref() == Ok("rtx-full-required")
}

/// Activate the experimental backend only within a single compiler Full build.
/// The environment toggle is never consulted by the live renderer or preview.
pub fn with_full_request<T>(
    full: bool,
    operation: impl FnOnce() -> T,
) -> (T, Option<RtxBakeReport>) {
    if !full {
        return (operation(), None);
    }
    let requested = std::env::var("PLACES_BAKE_BACKEND");
    let require_full = requested.as_deref() == Ok("rtx-full-required");
    let (unchecked, full_transport) = match requested.as_deref() {
        Ok("rtx") => (false, false),
        Ok("rtx-unchecked") => (true, false),
        Ok("rtx-full" | "rtx-full-required") => (true, true),
        _ => return (operation(), None),
    };
    let reason = if cfg!(target_os = "windows") {
        "no eligible Full base-direct stencil"
    } else {
        "the experimental hardware lightmap path is only enabled on Windows"
    };
    let restore = Restore(ACTIVE.with(|state| {
        state.replace(Some(RtxBakeReport {
            backend_used: "cpu-fallback".into(),
            unchecked,
            full_transport,
            require_full,
            fallback_reason: Some(reason.into()),
            ..RtxBakeReport::default()
        }))
    }));
    #[cfg(target_os = "windows")]
    let _resident_scope = transport::post::ResidentScope::new();
    let result = operation();
    let report = ACTIVE.with(RefCell::take);
    drop(restore);
    (result, report)
}

#[cfg(target_os = "windows")]
pub(super) fn request() -> Option<RtxBakeReport> {
    ACTIVE.with(|state| state.borrow().clone())
}

#[cfg(target_os = "windows")]
pub(super) fn record(report: RtxBakeReport) {
    ACTIVE.with(|state| {
        let _previous = state.replace(Some(report));
    });
}

#[cfg(target_os = "windows")]
pub(in crate::engine::lighting) fn full_transport_required() -> bool {
    ACTIVE.with(|state| {
        state
            .borrow()
            .as_ref()
            .is_some_and(|report| report.require_full)
    })
}

#[cfg(target_os = "windows")]
pub(super) fn full_transport_requested() -> bool {
    ACTIVE.with(|state| {
        state
            .borrow()
            .as_ref()
            .is_some_and(|report| report.full_transport)
    })
}

#[cfg(target_os = "windows")]
pub(super) fn used_full_surface_transport() -> bool {
    ACTIVE.with(|state| {
        state
            .borrow()
            .as_ref()
            .is_some_and(|report| !report.full_direct.is_empty() || !report.diffuse.is_empty())
    })
}

#[cfg(target_os = "windows")]
pub(super) fn record_gpu_direct(stats: DirectReport) {
    ACTIVE.with(|state| {
        if let Some(report) = state.borrow_mut().as_mut() {
            report.backend_used = "vulkan-rtx-ray-query-full".into();
            report.fallback_reason = None;
            report.full_direct.push(stats);
        }
    });
}

#[cfg(target_os = "windows")]
impl RtxBakeReport {
    pub(super) fn fallback(&mut self, reason: impl Into<String>) {
        self.backend_used = "cpu-fallback".into();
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
            self.backend_used = "vulkan-rtx-ray-query-unchecked+cpu".into();
            self.fallback_reason = None;
        } else if self.certified_blockers == 0 {
            self.fallback("hardware produced no exact opaque blocker certificates");
        } else {
            self.backend_used = "vulkan-rtx-ray-query+cpu".into();
            self.fallback_reason = None;
        }
    }
}
