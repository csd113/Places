use super::{ReflectionQuality, Schedule};

#[test]
fn refresh_is_bounded_complete_and_fair() -> Result<(), &'static str> {
    let mut schedule = Schedule::default();
    assert!(schedule.advance(ReflectionQuality::Off, 0, 2).is_none());
    assert!(schedule.advance(ReflectionQuality::Full, 0, 0).is_none());
    let mut published = [0usize; 2];
    for frame in 0..120 {
        let face = schedule
            .advance(ReflectionQuality::Full, 1, 2)
            .ok_or("missing scheduled face")?;
        if frame < 12 {
            assert_eq!(face.probe, usize::from(frame < 6));
            assert_eq!(face.history, 0.0);
        }
        assert_eq!(face.side, frame % 6);
        if face.last() {
            let count = published.get_mut(face.probe).ok_or("invalid target")?;
            *count = count.saturating_add(1);
        }
    }
    assert!(published.iter().all(|n| *n >= 5));
    let count = (0_u32..24)
        .filter(|_| schedule.advance(ReflectionQuality::Medium, 0, 2).is_some())
        .count();
    assert_eq!(count, 12);
    Ok(())
}

#[test]
fn switch_rejects_incomplete_faces_without_flicker_starvation() -> Result<(), &'static str> {
    let mut schedule = Schedule::default();
    for _ in 0_u32..16 {
        let _face = schedule
            .advance(ReflectionQuality::Full, 0, 2)
            .ok_or("missing scheduled face")?;
    }
    schedule.invalidate();
    let mut completed = [false; 2];
    for frame in 0_u32..48 {
        let face = schedule
            .advance(ReflectionQuality::Full, 0, 2)
            .ok_or("missing scheduled face")?;
        if frame == 0 {
            assert_eq!(face.side, 0);
        }
        assert_eq!(face.history, 0.0);
        *completed.get_mut(face.probe).ok_or("invalid target")? |= face.last();
        schedule.invalidate();
    }
    assert_eq!(completed, [true, true]);
    Ok(())
}
