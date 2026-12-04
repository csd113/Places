use super::{
    DiffuseReport, HardwareBackend, ProbeActivationReport, ProbePhaseReport, RtxBakeReport,
};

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
