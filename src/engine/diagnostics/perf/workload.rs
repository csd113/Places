//! Opt-in, per-thread aggregate work for native benchmark attribution.
//! Nested costs overlap. Keep this out of latency and throughput runs.
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Instant;

type Counts = BTreeMap<&'static str, (u64, u64, u64)>;

thread_local! {
    static COUNTS: RefCell<Counts> = const { RefCell::new(BTreeMap::new()) };
}

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("PLACES_BENCH").as_deref() == Ok("1")
            && std::env::var("PLACES_BENCH_WORK").as_deref() == Ok("1")
    })
}

pub struct Span {
    name: &'static str,
    units: usize,
    start: Instant,
}

pub fn span(name: &'static str, units: usize) -> Option<Span> {
    enabled().then(|| Span {
        name,
        units,
        start: Instant::now(),
    })
}

impl Drop for Span {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed().as_nanos();
        COUNTS.with_borrow_mut(|counts| {
            let (calls, units, ns) = counts.entry(self.name).or_default();
            *calls = calls.saturating_add(1);
            *units = units.saturating_add(u64::try_from(self.units).unwrap_or(u64::MAX));
            *ns = ns.saturating_add(u64::try_from(elapsed).unwrap_or(u64::MAX));
        });
    }
}

pub fn report(stage: &str, id: u64) {
    if enabled() {
        COUNTS.with_borrow_mut(|counts| {
            if !counts.is_empty() {
                crate::engine::logging::info(format_args!(
                    "[work] {stage} {id} {}",
                    serde_json::json!(counts)
                ));
                counts.clear();
            }
        });
    }
}
