//! Compiler-scoped opt-in for exact opaque hardware visibility. Publishing is
//! still owned by the map compiler. No runtime renderer state is used.
use std::cell::RefCell;

#[cfg(target_os = "windows")]
pub(super) mod device;

/// Receipt for the optional Full direct-light backend, independent of the
/// serialized lighting format and of the reflection probe renderer.
#[derive(Clone, Debug, Default, serde::Deserialize, serde::Serialize)]
pub struct RtxBakeReport {
    backend_used: String,
    fallback_reason: Option<String>,
    adapter: Option<String>,
    device_and_pipeline_ms: f64,
    geometry_and_as_ms: f64,
    ray_upload_ms: f64,
    submit_and_wait_ms: f64,
    readback_ms: f64,
    exact_resolve_ms: f64,
    triangles: usize,
    excluded_triangles: usize,
    batches: usize,
    query_rays: usize,
    certified_blockers: usize,
    query_cpu_fallbacks: usize,
    whole_pass_rays: usize,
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

/// Activate the experimental backend only within a single compiler Full build.
/// The environment toggle is never consulted by the live renderer or preview.
pub fn with_full_request<T>(
    full: bool,
    operation: impl FnOnce() -> T,
) -> (T, Option<RtxBakeReport>) {
    if !full || std::env::var("PLACES_BAKE_BACKEND").as_deref() != Ok("rtx") {
        return (operation(), None);
    }
    let reason = if cfg!(target_os = "windows") {
        "no eligible Full base-direct stencil"
    } else {
        "the experimental hardware lightmap path is only enabled on Windows"
    };
    let restore = Restore(ACTIVE.with(|state| {
        state.replace(Some(RtxBakeReport {
            backend_used: "cpu-fallback".into(),
            fallback_reason: Some(reason.into()),
            ..RtxBakeReport::default()
        }))
    }));
    let result = operation();
    let report = ACTIVE.with(RefCell::take);
    drop(restore);
    (result, report)
}

#[cfg(target_os = "windows")]
pub(super) fn requested() -> bool {
    ACTIVE.with(|state| state.borrow().is_some())
}

#[cfg(target_os = "windows")]
pub(super) fn record(report: RtxBakeReport) {
    ACTIVE.with(|state| {
        let _previous = state.replace(Some(report));
    });
}

#[cfg(target_os = "windows")]
impl RtxBakeReport {
    pub(super) fn fallback(&mut self, reason: impl Into<String>) {
        self.backend_used = "cpu-fallback".into();
        self.fallback_reason = Some(reason.into());
        // Partial work was abandoned. No ray from it contributed to the output.
        self.certified_blockers = 0;
        self.query_cpu_fallbacks = self.query_rays;
    }

    pub(super) fn finish(&mut self, whole_pass_rays: usize) {
        self.whole_pass_rays = whole_pass_rays;
        if self.certified_blockers == 0 {
            self.fallback("hardware produced no exact opaque blocker certificates");
        } else {
            self.backend_used = "vulkan-rtx-ray-query+cpu".into();
            self.fallback_reason = None;
        }
    }
}
