//! Cooperative load cancellation and aggregate process-memory admission.
//! Operating budgets are separate from immutable package/decoder safety limits.
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;

/// A refused old/new world overlap, before either live owner is changed.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct MapAdmissionError {
    pub displayed: u64,
    pub incoming: u64,
    pub budget: u64,
}

impl MapAdmissionError {
    /// Unloading can help only when the incoming world fits on its own.
    pub const fn can_retry_after_unload(self) -> bool {
        self.displayed > 0 && self.incoming <= self.budget
    }
}

impl std::fmt::Display for MapAdmissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Map GPU budget exceeded: displayed {} + incoming {} charged bytes, budget {}. The current map is preserved.",
            self.displayed, self.incoming, self.budget
        )
    }
}

/// The overlap limit can sometimes be resolved by an explicit unload. A
/// device or representation limit cannot, even when the GPU is otherwise idle.
#[derive(Debug)]
pub enum InstallError {
    Budget(MapAdmissionError),
    Limit(String),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Budget(error) => error.fmt(f),
            Self::Limit(message) => f.write_str(message),
        }
    }
}

/// Include in-flight submissions in the displayed charge until their fence
/// signals. Count an allocation shared across configurations only once.
pub const fn admit_gpu(
    displayed: u64,
    incoming: u64,
    budget: u64,
) -> Result<(), MapAdmissionError> {
    if displayed.saturating_add(incoming) > budget {
        return Err(MapAdmissionError {
            displayed,
            incoming,
            budget,
        });
    }
    Ok(())
}

pub fn cpu_budget() -> u64 {
    configured_bytes("PLACES_LOAD_MEMORY_MIB")
        .unwrap_or_else(|error| {
            crate::engine::logging::warn_once("cpu-budget", error);
            Some(0)
        })
        .unwrap_or(4096 * MIB)
}

/// A device working-set recommendation is a pressure threshold, never free
/// VRAM. Leave half for other clients and resources outside map accounting.
/// Without a reliable estimate use a conservative allowance. Explicit limits
/// can lower it even below 128 MiB and are never rounded up.
#[derive(Clone, Copy, Debug)]
pub struct GpuBudget {
    pub limit: u64,
    pub working_set: Option<u64>,
}

impl GpuBudget {
    pub fn new(recommendation: Option<u64>) -> Result<Self, String> {
        let working_set = recommendation.filter(|bytes| *bytes != 0);
        let default = working_set.map_or(2048 * MIB, |bytes| bytes / 2);
        let requested = configured_bytes("PLACES_MAP_GPU_MIB")?.unwrap_or(default);
        let limit = working_set.map_or(requested, |bytes| {
            requested.min(bytes.saturating_sub(bytes / 4))
        });
        Ok(Self { limit, working_set })
    }
}

fn configured_bytes(name: &str) -> Result<Option<u64>, String> {
    let Some(raw) = std::env::var_os(name) else {
        return Ok(None);
    };
    raw.to_str()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .and_then(|mib| mib.checked_mul(MIB))
        .filter(|bytes| *bytes != 0)
        .map(Some)
        .ok_or_else(|| format!("{name} must be a positive whole number of MiB that fits in bytes"))
}

/// One worker request and its explicitly inherited decoder tasks share reservations.
pub struct DecodeBudget {
    pub cancelled: Arc<AtomicBool>,
    pub decoded: AtomicU64,
    refused: AtomicBool,
    reserved: Mutex<Reservations>,
    limit: u64,
    scan_limits: Option<(Instant, Duration, u64)>,
}
impl DecodeBudget {
    pub fn new(cancelled: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self {
            cancelled,
            decoded: AtomicU64::new(0),
            refused: AtomicBool::new(false),
            reserved: Mutex::default(),
            limit: cpu_budget(),
            scan_limits: None,
        })
    }

    pub(crate) fn for_catalog_scan(time: Duration, decoded: u64) -> Arc<Self> {
        let cancelled = current().map_or_else(
            || Arc::new(AtomicBool::new(false)),
            |budget| Arc::clone(&budget.cancelled),
        );
        Arc::new(Self {
            cancelled,
            decoded: AtomicU64::new(0),
            refused: AtomicBool::new(false),
            reserved: Mutex::default(),
            limit: cpu_budget(),
            scan_limits: Some((Instant::now(), time, decoded)),
        })
    }

    pub(crate) fn scan_budget_exhausted(&self) -> bool {
        self.scan_limits.is_some_and(|(started, time, bytes)| {
            started.elapsed() >= time || self.decoded.load(Ordering::Relaxed) >= bytes
        })
    }
}
thread_local! { static CURRENT: RefCell<Option<Arc<DecodeBudget>>> = const { RefCell::new(None) }; }
pub struct DecodeScope(Option<Arc<DecodeBudget>>);
impl Drop for DecodeScope {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            let _previous = current.replace(self.0.take());
        });
    }
}
pub fn current() -> Option<Arc<DecodeBudget>> {
    CURRENT.with(|current| current.borrow().clone())
}
pub fn enter(budget: Option<Arc<DecodeBudget>>) -> DecodeScope {
    DecodeScope(CURRENT.with(|current| current.replace(budget)))
}
/// Reuse worker cancellation/reservations, or admit synchronous CLI/menu work.
pub fn admission_scope() -> DecodeScope {
    enter(Some(current().unwrap_or_else(|| {
        DecodeBudget::new(Arc::new(AtomicBool::new(false)))
    })))
}
/// Independent admission for one batch member while retaining job cancellation.
pub fn batch_member_scope() -> DecodeScope {
    enter(Some(DecodeBudget::new(current().map_or_else(
        || Arc::new(AtomicBool::new(false)),
        |budget| Arc::clone(&budget.cancelled),
    ))))
}
pub fn checkpoint() -> Result<(), String> {
    CURRENT.with(|current| {
        if let Some(budget) = current.borrow().as_ref() {
            if budget.cancelled.load(Ordering::Relaxed) {
                crate::engine::progress::cancellation_observed();
                return Err("Map preparation cancelled".into());
            }
            if budget.scan_budget_exhausted() { return Err("Retained map scan reached its discovery budget".into()); }
            if budget.refused.load(Ordering::Relaxed) { return Err("Map memory budget exceeded; the current map is preserved. Return to the menu before retrying.".into()); }
        }
        Ok(())
    })
}
pub fn decoded(bytes: usize) {
    if let Some(budget) = current() {
        let _previous = budget
            .decoded
            .fetch_add(u64::try_from(bytes).unwrap_or(u64::MAX), Ordering::Relaxed);
    }
}

/// A short-lived allocation reservation. Existing worlds are never evicted by it.
/// Measured process commit includes active maps, cache owners, driver allocations,
/// and other CPU state. Reservations cover simultaneous decoders before allocation.
pub struct Reservation {
    budget: Option<Arc<DecodeBudget>>,
    bytes: u64,
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(budget) = &self.budget {
            let mut charges = budget
                .reserved
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            charges.live = charges.live.saturating_sub(self.bytes);
            charges.spare = 0;
        }
    }
}
pub fn allocation(bytes: usize) -> Result<Reservation, String> {
    checkpoint()?;
    let budget = current();
    let requested_bytes = u64::try_from(bytes).map_err(|error| error.to_string())?;
    if let Some(state) = &budget {
        state.reserve(requested_bytes, false)?;
    }
    Ok(Reservation {
        budget,
        bytes: requested_bytes,
    })
}

/// Speculative reuse must never turn an otherwise admissible request into
/// a sticky refusal. Keep the upper half of the budget for required work.
pub fn optional_scratch(bytes: usize) -> Option<Reservation> {
    checkpoint().ok()?;
    let budget = current()?;
    let requested = u64::try_from(bytes).ok()?;
    {
        let mut charges = budget.reserved.lock().ok()?;
        charges
            .charge(requested, false, budget.limit / 2, || {
                let _work = crate::engine::perf::workload::span("memory", 1);
                process_memory_bytes().unwrap_or(u64::MAX)
            })
            .ok()?;
    }
    Some(Reservation {
        budget: Some(budget),
        bytes: requested,
    })
}

impl Reservation {
    /// Extend a parser's reservation before deserializing another retained item.
    pub(crate) fn grow(&mut self, bytes: usize) -> Result<(), String> {
        checkpoint()?;
        let additional = u64::try_from(bytes).map_err(|error| error.to_string())?;
        let total = self
            .bytes
            .checked_add(additional)
            .ok_or("Semantic allocation overflow")?;
        if let Some(budget) = &self.budget {
            budget.reserve(additional, true)?;
        }
        self.bytes = total;
        Ok(())
    }
}

/// Windows private commit; Linux/macOS resident bytes where available. These are
/// process measures, never added to GPU bytes (unified memory would double count).
#[cfg(target_os = "windows")]
pub fn process_memory_bytes() -> Option<u64> {
    #[repr(C)]
    struct Counters {
        cb: u32,
        faults: u32,
        peak_rss: usize,
        rss: usize,
        peak_page: usize,
        page: usize,
        peak_nonpage: usize,
        nonpage: usize,
        commit: usize,
        peak_commit: usize,
        private: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
    }
    #[link(name = "psapi")]
    unsafe extern "system" {
        fn GetProcessMemoryInfo(
            process: *mut std::ffi::c_void,
            counters: *mut Counters,
            size: u32,
        ) -> i32;
    }
    let size = u32::try_from(std::mem::size_of::<Counters>()).ok()?;
    let mut counters = Counters {
        cb: size,
        faults: 0,
        peak_rss: 0,
        rss: 0,
        peak_page: 0,
        page: 0,
        peak_nonpage: 0,
        nonpage: 0,
        commit: 0,
        peak_commit: 0,
        private: 0,
    };
    // SAFETY: the pseudo-handle belongs to this process; the initialized repr(C)
    // structure and its exact size remain exclusively borrowed for the call.
    let process = unsafe { GetCurrentProcess() };
    // SAFETY: the process pseudo-handle is valid and counters has exactly size bytes.
    let success = unsafe { GetProcessMemoryInfo(process, &raw mut counters, size) };
    (success != 0)
        .then(|| u64::try_from(counters.private).ok())
        .flatten()
}
#[cfg(not(target_os = "windows"))]
pub fn process_memory_bytes() -> Option<u64> {
    crate::engine::perf::process_resident_bytes()
}

pub fn decode<T>(bytes: &[u8], read: impl FnOnce(&[u8]) -> Result<T, String>) -> Result<T, String> {
    let _reservation = allocation(bytes.len().saturating_mul(2))?;
    read(bytes)
}

/// At most one small precharged block is shared by all incremental readers
/// of a request. Admission and release update both amounts atomically under
/// the same lock. A competing or larger allocation discards spare headroom
/// before checking its exact size. Spare bytes can never cause a refusal.
#[derive(Default)]
struct Reservations {
    live: u64,
    spare: u64,
}

impl Reservations {
    fn charge(
        &mut self,
        bytes: u64,
        incremental: bool,
        limit: u64,
        measure: impl FnOnce() -> u64,
    ) -> Result<(), u64> {
        const BLOCK: u64 = 64 * 1024;
        if incremental && bytes <= self.spare {
            self.spare = self.spare.saturating_sub(bytes);
            self.live = self.live.saturating_add(bytes);
            return Ok(());
        }
        self.spare = 0;
        let used = measure();
        let next = self.live.checked_add(bytes).ok_or(used)?;
        let available = limit
            .checked_sub(used)
            .and_then(|left| left.checked_sub(next))
            .ok_or(used)?;
        self.live = next;
        // Stay exact near the limit and never speculate on large allocations.
        if incremental && bytes < BLOCK && available >= 2 * BLOCK {
            self.spare = BLOCK.saturating_sub(bytes);
        }
        Ok(())
    }
}

impl DecodeBudget {
    fn reserve(&self, requested_bytes: u64, incremental: bool) -> Result<(), String> {
        let mut charges = self.reserved.lock().map_err(|error| error.to_string())?;
        let result = charges.charge(requested_bytes, incremental, self.limit, || {
            let _work = crate::engine::perf::workload::span("memory", 1);
            process_memory_bytes().unwrap_or(0)
        });
        let live = charges.live;
        drop(charges);
        if let Err(used) = result {
            self.refused.store(true, Ordering::Relaxed);
            return Err(format!(
                "Map memory budget exceeded: process {used} + pending {} + allocation {requested_bytes} bytes, budget {}. The current map is preserved; close other applications or return to the menu before retrying.",
                live, self.limit
            ));
        }
        Ok(())
    }
}

/// Read-only Windows heap ownership/commit snapshot for explicit resource traces.
/// This includes native/driver heaps, not only Rust, and excludes `VirtualAlloc`
/// allocations outside those heaps. It never compacts or trims the allocator.
#[cfg(target_os = "windows")]
pub fn heap_diagnostics() -> Option<serde_json::Value> {
    #[repr(C)]
    #[derive(Default)]
    struct Summary {
        cb: u32,
        allocated: usize,
        committed: usize,
        reserved: usize,
        max_reserve: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetProcessHeaps(count: u32, heaps: *mut *mut std::ffi::c_void) -> u32;
        fn HeapSummary(heap: *mut std::ffi::c_void, flags: u32, summary: *mut Summary) -> i32;
    }
    // SAFETY: A null buffer and zero count query only the current process's count.
    let count = unsafe { GetProcessHeaps(0, std::ptr::null_mut()) };
    if count == 0 || count > 1_024 {
        return None;
    }
    let mut heaps = vec![std::ptr::null_mut(); usize::try_from(count).ok()?];
    // SAFETY: The buffer holds count handles and is exclusively borrowed.
    let copied = unsafe { GetProcessHeaps(count, heaps.as_mut_ptr()) };
    if copied == 0 || copied > count {
        return None;
    }
    let mut allocated = 0_usize;
    let mut committed = 0_usize;
    let mut reserved = 0_usize;
    let mut reported = 0_u32;
    for heap in heaps.iter().take(usize::try_from(copied).ok()?) {
        let mut summary = Summary {
            cb: u32::try_from(std::mem::size_of::<Summary>()).ok()?,
            ..Summary::default()
        };
        // SAFETY: The handle was returned for this process. The initialized
        // repr(C) structure has the exact cb size and is exclusively borrowed.
        let success = unsafe { HeapSummary(*heap, 0, &raw mut summary) };
        if success != 0_i32 {
            allocated = allocated.saturating_add(summary.allocated);
            committed = committed.saturating_add(summary.committed);
            reserved = reserved.saturating_add(summary.reserved);
            reported = reported.saturating_add(1);
        }
    }
    if reported == 0 {
        return None;
    }
    Some(
        serde_json::json!({"heaps":copied,"reported":reported,"allocated_bytes":allocated,"committed_bytes":committed,"reserved_bytes":reserved,"scope":"All process heaps; native/driver allocations may be included. VirtualAlloc allocations outside heaps are excluded. Not added to process/GPU bytes."}),
    )
}
#[cfg(not(target_os = "windows"))]
pub const fn heap_diagnostics() -> Option<serde_json::Value> {
    None
}

#[cfg(test)]
#[path = "../tests/reservation_pressure.rs"]
mod reservation_pressure;
