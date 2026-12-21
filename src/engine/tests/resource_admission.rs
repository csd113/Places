//! Budget boundary/overflow and cancellation regressions. These small fixtures
//! protect concurrent admission and parser progress, beyond package-format tests;
//! no OS pressure, asset, GPU or map-bake dependency is required.
use super::{DecodeBudget, Reservation, enter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Per-request counters include scoped variant workers and exclude parallel tests.
#[derive(Default)]
pub struct PackageReads {
    semantics: AtomicU64,
    catalogs: AtomicU64,
    meshes: AtomicU64,
}

impl PackageReads {
    pub fn entry(&self, name: &str) {
        if name == "semantics.json" {
            let _prior = self.semantics.fetch_add(1, Ordering::Relaxed);
        } else if std::path::Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mesh"))
        {
            let _prior = self.meshes.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn catalog(&self) {
        let _prior = self.catalogs.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> [u64; 3] {
        [&self.semantics, &self.catalogs, &self.meshes].map(|count| count.load(Ordering::Relaxed))
    }
}

#[test]
fn shared_reservations_refuse_overflow_and_release_on_drop() -> Result<(), String> {
    let budget = Arc::new(DecodeBudget {
        cancelled: Arc::new(AtomicBool::new(false)),
        decoded: AtomicU64::new(0),
        reads: PackageReads::default(),
        refused: AtomicBool::new(false),
        reserved: AtomicU64::new(0),
        limit: 1024,
        scan_limits: None,
        measured_usage: None,
    });
    budget.reserve(128, 896)?;
    let owner = Reservation {
        budget: Some(Arc::clone(&budget)),
        bytes: 896,
    };
    assert!(
        budget.reserve(128, 1).is_err(),
        "in-flight allocation counts against the same aggregate budget"
    );
    assert!(
        budget.reserve(u64::MAX, 1).is_err(),
        "overflow must refuse rather than wrap"
    );
    {
        let _scope = enter(Some(Arc::clone(&budget)));
        assert!(
            super::checkpoint().is_err(),
            "asset fallback cannot clear a budget refusal"
        );
    }
    drop(owner);
    assert_eq!(budget.reserved.load(Ordering::Acquire), 0);
    budget.reserve(1024, 0)?;
    Ok(())
}

#[test]
fn cancelled_binary_decode_does_not_consume_the_next_block() {
    let cancelled = Arc::new(AtomicBool::new(true));
    let _scope = enter(Some(DecodeBudget::new(cancelled)));
    let bytes = vec![0_u8; 65_536];
    let mut reader = crate::engine::package::binary::Reader::new(&bytes);
    assert!(reader.bytes(bytes.len()).is_err());
    assert_eq!(
        reader.remaining(),
        bytes.len(),
        "cancelled decoding preserves the cursor"
    );
}

// Respect an explicit test-runner limit without mutating process-wide settings.
#[test]
fn map_gpu_budget_defaults_to_four_gib_and_respects_overrides() {
    let expected = std::env::var("PLACES_MAP_GPU_MIB")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .map_or(4_294_967_296, |mib| mib.clamp(128, 8192) << 20_u32);
    assert_eq!(super::gpu_budget(), expected);
}

// Protects the recovery choice from offering a futile unload for a map that
// cannot fit alone. Pure integer boundary fixture; no map/device/OS pressure.
#[test]
fn unload_retry_is_offered_only_when_incoming_world_fits() {
    use super::MapAdmissionError;
    let overlap = MapAdmissionError {
        displayed: 1250,
        incoming: 1215,
        budget: 2048,
    };
    assert!(overlap.can_retry_after_unload());
    assert!(
        !MapAdmissionError {
            incoming: 2049,
            ..overlap
        }
        .can_retry_after_unload()
    );
    assert!(
        !MapAdmissionError {
            displayed: 0,
            ..overlap
        }
        .can_retry_after_unload()
    );
    assert!(
        MapAdmissionError {
            incoming: 2048,
            ..overlap
        }
        .can_retry_after_unload()
    );
}

// A tiny low-budget nested Value parse proves collection reservations propagate
// below the root. Uses the shared real parser, no large fixture or OS pressure.
#[test]
fn nested_semantic_allocations_refuse_without_losing_outer_cancellation() {
    let budget = Arc::new(DecodeBudget {
        cancelled: Arc::new(AtomicBool::new(false)),
        decoded: AtomicU64::new(0),
        reads: PackageReads::default(),
        refused: AtomicBool::new(false),
        reserved: AtomicU64::new(0),
        limit: 4096,
        scan_limits: None,
        measured_usage: Some(0),
    });
    let _scope = enter(Some(Arc::clone(&budget)));
    assert_eq!(
        crate::engine::package::semantics::decode::<serde_json::Value>("[[1]]").ok(),
        Some(serde_json::json!([[1_u32]])),
        "small nested values still fit"
    );
    let text = format!("[[{}]]", vec!["{}"; 128].join(","));
    let result = crate::engine::package::semantics::decode::<serde_json::Value>(&text);
    assert!(
        result.is_err(),
        "nested object slots must be admitted before growth"
    );
    assert!(budget.refused.load(Ordering::Relaxed));
    assert_eq!(budget.reserved.load(Ordering::Acquire), 0);
    assert!(
        super::checkpoint().is_err(),
        "refusal remains sticky in the worker"
    );
}

// A catalog's decoded-byte limit stops subsequent parser work without
// exhausting the surrounding regular-world budget or using wall-clock waits.
#[test]
fn bounded_catalog_decode_does_not_leak_into_ordinary_admission() -> Result<(), String> {
    let _normal = enter(Some(DecodeBudget::with_test_limit(1024)));
    {
        let scan = DecodeBudget::for_catalog_scan(std::time::Duration::MAX, 8);
        let _catalog = enter(Some(Arc::clone(&scan)));
        super::decoded(7);
        super::checkpoint()?;
        super::decoded(1);
        assert!(scan.scan_budget_exhausted());
        assert!(super::checkpoint().is_err());
    }
    super::checkpoint()
}
