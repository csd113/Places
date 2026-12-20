use super::{
    HardwareBackend, bounce_kernel, diffuse_batch, direct::stencil_kernel, probes::trace_kernel,
};

#[test]
fn diffuse_submissions_count_both_layers_and_bound_queued_work() -> Result<(), String> {
    assert_eq!(diffuse_batch(HardwareBackend::Metal, 1)?, (256, 1_024));
    assert_eq!(diffuse_batch(HardwareBackend::Metal, 2)?, (128, 1_024));
    assert_eq!(diffuse_batch(HardwareBackend::Vulkan, 1)?, (4_096, 16_384));
    assert_eq!(diffuse_batch(HardwareBackend::Vulkan, 2)?, (2_048, 16_384));
    Ok(())
}

#[test]
fn transport_shader_validates_stencil_bounce_and_probe_workgroups() -> Result<(), String> {
    use wgpu::naga::valid::{Capabilities, ValidationFlags, Validator};

    let source = include_str!("../lighting/transport/rtx_bake/full_transport.wgsl");
    let module =
        wgpu::naga::front::wgsl::parse_str(source).map_err(|error| error.emit_to_string(source))?;
    let mut validator = Validator::new(
        ValidationFlags::all(),
        Capabilities::default() | Capabilities::RAY_QUERY,
    );
    let _info = validator
        .validate(&module)
        .map_err(|error| error.emit_to_string(source))?;
    let (metal_probe, metal_rows) = trace_kernel(HardwareBackend::Metal);
    let (vulkan_probe, vulkan_rows) = trace_kernel(HardwareBackend::Vulkan);
    assert_eq!((metal_rows, vulkan_rows), (32, 1_024));
    for (kernel, lanes) in [
        (stencil_kernel(HardwareBackend::Metal), 64),
        (stencil_kernel(HardwareBackend::Vulkan), 32),
        (bounce_kernel(HardwareBackend::Metal), 128),
        (bounce_kernel(HardwareBackend::Vulkan), 32),
        (metal_probe, 256),
        (vulkan_probe, 32),
    ] {
        let entry = module
            .entry_points
            .iter()
            .find(|entry| entry.name == kernel)
            .ok_or("missing transport kernel")?;
        assert_eq!(entry.workgroup_size, [lanes, 1, 1]);
    }
    Ok(())
}
