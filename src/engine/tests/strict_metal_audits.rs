use std::ffi::OsString;
use std::path::Path;

use super::{
    ATLAS_DUMP_ENV, BakeBackend, CPU_PROFILE_ENV, DUMP_ENV, GPU_PROBE_ENV, cpu_audits_allowed,
    requested_cpu_diagnostic, rtx_bake, scope_variant, scoped_directory,
};
use crate::engine::lighting::transport::probe_audit;
use crate::engine::quality::LightmapQuality;

#[test]
fn strict_gpu_backends_reject_cpu_diagnostic_options() {
    for flag in [
        DUMP_ENV,
        probe_audit::DUMP_ENV,
        CPU_PROFILE_ENV,
        GPU_PROBE_ENV,
        ATLAS_DUMP_ENV,
    ] {
        let enabled = |name: &str| (name == flag).then(|| OsString::from("1"));
        assert_eq!(
            requested_cpu_diagnostic(BakeBackend::MetalFullRequired, enabled),
            Some(flag),
            "active CPU diagnostic {flag} must be refused",
        );
        assert_eq!(
            requested_cpu_diagnostic(BakeBackend::RtxFullRequired, enabled),
            Some(flag),
        );
        for ordinary in [BakeBackend::Cpu, BakeBackend::Auto] {
            assert_eq!(requested_cpu_diagnostic(ordinary, enabled), None);
        }
    }
    for flag in ["PLACES_VERBOSE", "PLACES_SOLVER_PROFILE", ATLAS_DUMP_ENV] {
        let value = if flag == ATLAS_DUMP_ENV { "0" } else { "1" };
        let configured = |name: &str| (name == flag).then(|| OsString::from(value));
        assert_eq!(
            requested_cpu_diagnostic(BakeBackend::MetalFullRequired, configured),
            None
        );
    }
}

#[test]
fn strict_cpu_audits_stay_disabled_in_each_scope_and_restore_afterwards() {
    let root = Path::new("audit");
    let _ordinary = scope_variant(LightmapQuality::Full, true, true, BakeBackend::Cpu);
    assert_eq!(scoped_directory(root, DUMP_ENV), Some(root.join("full")));
    {
        let _strict = scope_variant(
            LightmapQuality::Full,
            true,
            true,
            BakeBackend::MetalFullRequired,
        );
        assert!(!cpu_audits_allowed());
        assert_eq!(scoped_directory(root, DUMP_ENV), None);
        assert_eq!(scoped_directory(root, probe_audit::DUMP_ENV), None);
    }
    let ((), _receipt) = rtx_bake::with_full_request(BakeBackend::MetalFullRequired, true, || {
        assert!(!cpu_audits_allowed());
        assert_eq!(scoped_directory(root, DUMP_ENV), None);
    });
    let ((), _vulkan_receipt) =
        rtx_bake::with_full_request(BakeBackend::RtxFullRequired, true, || {
            assert!(!cpu_audits_allowed());
            assert_eq!(scoped_directory(root, DUMP_ENV), None);
        });
    assert!(cpu_audits_allowed());
    assert_eq!(
        scoped_directory(root, probe_audit::DUMP_ENV),
        Some(root.join("full"))
    );
}
