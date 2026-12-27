//! Single-group WGSL compute pipelines with contiguous resource bindings.

pub(super) fn pipeline(
    device: &wgpu::Device,
    label: &'static str,
    source: &'static str,
) -> wgpu::ComputePipeline {
    pipeline_with_constants(device, label, source, &[])
}

pub(super) fn pipeline_with_constants(
    device: &wgpu::Device,
    label: &'static str,
    source: &'static str,
    constants: &[(&str, f64)],
) -> wgpu::ComputePipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: None,
        module: &module,
        entry_point: None,
        compilation_options: wgpu::PipelineCompilationOptions {
            constants,
            ..Default::default()
        },
        cache: None,
    })
}

pub(super) fn group<const N: usize>(
    device: &wgpu::Device,
    pipeline: &wgpu::ComputePipeline,
    resources: [wgpu::BindingResource<'_>; N],
) -> wgpu::BindGroup {
    let mut binding = 0_u32;
    let entries = resources.map(|resource| {
        let entry = wgpu::BindGroupEntry { binding, resource };
        binding = binding.saturating_add(1);
        entry
    });
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("lighting-compute-resources"),
        layout: &pipeline.get_bind_group_layout(0),
        entries: &entries,
    })
}
