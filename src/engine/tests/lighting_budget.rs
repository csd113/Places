//! Real host plans with synthetic device limits. No GPU or package required.
use super::{lighting::Plan, lighting_visibility::capacity, reflections::capture_bytes};
use crate::engine::lighting::sources::Sources;
use crate::engine::quality::{
    GraphicsAction, GraphicsSpec, QualityLevel, ReflectionQuality, graphics_action,
};
use crate::engine::resources::admit_gpu;

#[test]
fn receiver_targets_charge_one_queue_and_only_main_view_history() {
    use super::lighting::receivers::{View, bytes};
    use crate::engine::render::common::view::DrawableSize;
    // Two integer images, one half-float image, a worst-case work queue
    // and a separate copy of its dispatch header.
    let image = DrawableSize::new(1920, 1080);
    let shared = 1920_u64 * 1080 * (16 + 16 + 8 + 8) + 2 * 40;
    assert_eq!(
        bytes(image, View::Main),
        shared
            .saturating_add(32 * 1024 * 1024 + 1040 + 1920 * 1080 * 16 + 8 * 65_536 + 131_072 * 8)
    );
    assert_eq!(
        bytes(image, View::ExpandedMain),
        bytes(image, View::Main) + 32 * 1024 * 1024
    );
    let small = DrawableSize::new(1024, 1024);
    assert_eq!(bytes(small, View::ExpandedMain), bytes(small, View::Main));
    // Falling back to the primary queue does not shrink the separate
    // triangle index on an eligible main view.
    let large = DrawableSize::new(3840, 2160);
    assert_eq!(
        bytes(large, View::Main),
        3840_u64 * 2160 * 48 + 2 * 40 + 32 * 1024 * 1024 + 1040
    );
    assert_eq!(
        bytes(large, View::ExpandedMain),
        bytes(large, View::Main) + 32 * 1024 * 1024
    );

    // Capture support is bounded by both the pixel count and the queue
    // limit. Only the dummy path slot is needed alongside that scratch.
    assert_eq!(
        bytes(image, View::Capture),
        shared.saturating_add(128 + 131_072 * 8)
    );
    assert_eq!(
        bytes(DrawableSize::new(64, 64), View::Capture),
        64_u64 * 64 * (48 + 8) + 2 * 40 + 128
    );
    // The primary queue just fits the portable 128 MiB storage binding.
    // Preserve it and use serial support when the extension cannot fit.
    assert_eq!(
        bytes(DrawableSize::new(4096, 4080), View::Capture),
        4096_u64 * 4080 * 48 + 2 * 40 + 128
    );
    assert_eq!(bytes(DrawableSize::new(8192, 8192), View::Main), 0);
    assert_eq!(
        bytes(DrawableSize::new(u32::MAX, u32::MAX), View::Capture),
        0
    );
}

#[test]
fn lighting_selection_during_upload_waits_for_commit_then_applies_in_place() {
    let high = GraphicsSpec::DEFAULT;
    let low = GraphicsSpec {
        lighting: QualityLevel::Low,
        ..high
    };
    let textures = GraphicsSpec {
        quality: QualityLevel::Low,
        ..high
    };
    for (requested, resident, staged, expected) in [
        (low, high, Some(high), GraphicsAction::AwaitCommit),
        (high, high, Some(low), GraphicsAction::AwaitCommit),
        (low, high, None, GraphicsAction::Schedule),
        (high, low, None, GraphicsAction::Schedule),
        (high, high, Some(textures), GraphicsAction::CancelStale),
        (textures, high, Some(low), GraphicsAction::Schedule),
    ] {
        assert_eq!(
            graphics_action(requested, resident, staged, None, staged.is_some()),
            expected
        );
    }
}

#[test]
fn one_world_scales_without_exceeding_storage_or_layer_limits() -> Result<(), String> {
    let limits = wgpu::Limits::default();
    let lights = Sources::default();
    let geometry = limits
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size);
    let measure = |device: &wgpu::Limits, quality, size| {
        Plan::for_sources(device, quality, &lights, size, 64, &[])
    };
    let mut previous = 0_u64;
    for quality in QualityLevel::ALL {
        let plan = measure(&limits, quality, geometry)?;
        assert_eq!(plan.geometry, geometry);
        assert!(plan.targets > previous);
        assert!(plan.staging > 0);
        previous = plan.targets;
        assert!(measure(&limits, quality, geometry.saturating_add(1)).is_err());
        let too_few_layers = wgpu::Limits {
            max_texture_array_layers: 6,
            ..limits.clone()
        };
        assert!(measure(&too_few_layers, quality, geometry).is_err());
    }
    assert!(Plan::for_sources(&limits, QualityLevel::Low, &lights, 16, usize::MAX, &[]).is_err());
    Ok(())
}

#[test]
fn world_layout_keeps_five_groups_and_checks_fragment_limits() -> Result<(), String> {
    let mut native = wgpu::Limits {
        max_bind_groups: 5,
        max_storage_buffers_per_shader_stage: 10,
        max_storage_buffers_in_fragment_stage: 10,
        max_sampled_textures_per_shader_stage: 18,
        ..wgpu::Limits::default()
    };
    assert_eq!(
        super::renderer::world_device_limits(&native)?.max_bind_groups,
        5
    );
    native.max_storage_buffers_in_fragment_stage = 9;
    assert!(super::renderer::world_device_limits(&native).is_err());
    native.max_storage_buffers_in_fragment_stage = 10;
    native.max_bind_groups = 4;
    assert!(super::renderer::world_device_limits(&native).is_err());
    Ok(())
}

#[test]
fn admission_charges_caps_history_and_replacement_overlap() -> Result<(), String> {
    let limits = wgpu::Limits::default();
    let lights = Sources::default();
    let plan = |quality| Plan::for_sources(&limits, quality, &lights, 4096, 32, &[]);
    let old = plan(QualityLevel::High)?.resident();
    let next = plan(QualityLevel::Ultra)?;
    let full = capture_bytes(ReflectionQuality::Full, 2);
    let reduced = capture_bytes(ReflectionQuality::Medium, 2);
    assert_eq!(capture_bytes(ReflectionQuality::Off, 2), 0);
    assert_eq!(capture_bytes(ReflectionQuality::Full, 0), 0);
    assert_eq!(capture_bytes(ReflectionQuality::Full, usize::MAX), full);
    assert!(full > reduced && reduced > 0);
    let displayed = old.saturating_add(reduced);
    let incoming = next
        .resident()
        .saturating_sub(next.geometry)
        .saturating_add(full);
    let budget = displayed.saturating_add(incoming);
    assert!(admit_gpu(displayed, incoming, budget).is_ok());
    let refused = admit_gpu(displayed, incoming, budget.saturating_sub(1));
    assert!(
        refused.is_err_and(crate::engine::resources::MapAdmissionError::can_retry_after_unload)
    );
    assert!(
        admit_gpu(0, incoming, incoming.saturating_sub(1))
            .is_err_and(|error| !error.can_retry_after_unload())
    );
    assert_eq!(capacity(32, 33, 48)?, 48);
    assert_eq!(capacity(48, 8, 48)?, 48);
    assert!(capacity(32, 49, 48).is_err());
    Ok(())
}
