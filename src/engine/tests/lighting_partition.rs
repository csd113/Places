use super::{Plan, Sources};
use crate::engine::lighting::flashlight::Flashlight;
use crate::engine::quality::QualityLevel;
use glam::Vec3;

#[test]
fn staged_header_catches_a_beam_switched_during_prefill() -> Result<(), String> {
    let mut scene = Sources::default();
    let staged = Plan::for_sources(
        &wgpu::Limits::default(),
        QualityLevel::High,
        &scene,
        0,
        0,
        &[],
    )?;
    let beam = Flashlight {
        position: Vec3::ZERO,
        direction: Vec3::NEG_Z,
        color: [1.0; 3],
        intensity: 4.0,
        range: 12.0,
        inner_cos: 0.93,
        outer_cos: 0.81,
    };
    let refresh = |sources: &mut Sources, light| {
        sources.update_attachments(std::iter::empty(), light, None, staged.capacity)
    };
    assert!(refresh(&mut scene, Some(beam))?.is_some());
    assert!(refresh(&mut scene, Some(beam))?.is_none());
    let mut header = staged.header;
    assert!(header.sync_sources(&scene)?);
    assert_eq!((header.counts[0], header.counts[1]), (1, 1));
    assert!(!header.sync_sources(&scene)?);
    assert!(refresh(&mut scene, None)?.is_some());
    assert!(header.sync_sources(&scene)?);
    assert_eq!(header.counts, staged.header.counts);
    Ok(())
}
