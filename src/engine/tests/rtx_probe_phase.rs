use super::{
    DiffuseReport, HardwareBackend, ProbeActivationReport, ProbePhaseReport, RtxBakeReport,
};

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[test]
fn missing_writes_are_bounded_across_batches() {
    use super::{CoverageFailure, MissingSample, SAMPLE_LIMIT};
    let mut coverage = CoverageFailure::default();
    for row in 0_u16..40 {
        let index = usize::from(row);
        let first = index & !1;
        coverage.missing(MissingSample {
            index,
            first,
            end: first.saturating_add(2),
            batch: index / 2,
            position: [f32::from(row), 1.5, 3.0],
            triangle: None,
            room: Some(0),
            surface: None,
            pass: "base probe".into(),
        });
    }
    assert_eq!(coverage.samples.len(), SAMPLE_LIMIT);
    assert_eq!(
        coverage.samples.last().map(|sample| sample.batch),
        SAMPLE_LIMIT.checked_sub(1)
    );
    assert_eq!(coverage.bounds, Some([[0.0, 1.5, 3.0], [39.0, 1.5, 3.0]]));
}

#[test]
fn required_metal_phase_receipts_cover_exactly_the_retained_probe_layers() {
    let layer = DiffuseReport {
        probe_activation: Some(ProbeActivationReport {
            gpu_phase_reused_probes: 4,
            ..ProbeActivationReport::default()
        }),
        ..DiffuseReport::default()
    };
    let mut report = RtxBakeReport {
        hardware: HardwareBackend::Metal,
        require_full: true,
        probe_phase: Some(ProbePhaseReport {
            applied: true,
            evaluated_phases: 1,
            gpu_rows: 4,
            ..ProbePhaseReport::default()
        }),
        probes: vec![layer.clone()],
        ..RtxBakeReport::default()
    };
    report.require_probe_phase_for_output(4, 1);
    assert!(!report.has_required_probe_phase());
    report.probes.push(layer.clone());
    assert!(report.has_required_probe_phase());
    report.probes.push(layer);
    assert!(!report.has_required_probe_phase());
}
