//! Device-free regression for pistol one-shots stopped as unresolved entities.

use super::{Cue, PISTOL_SOURCE_BASE, PistolAudio};
use crate::engine::audio::SourceId;
use glam::Vec3;

#[test]
fn pistol_one_shots_survive_source_updates_without_moving_world_impacts() {
    let mut audio = PistolAudio::default();
    let (fire_slot, _) = Cue::Fire.slots();
    let (impact_slot, _) = Cue::Impact.slots();
    let fire = SourceId(PISTOL_SOURCE_BASE.saturating_sub(fire_slot));
    let impact = SourceId(PISTOL_SOURCE_BASE.saturating_sub(impact_slot));
    let hit = Vec3::new(1.0, 2.0, 3.0);
    audio.remember_position(fire, None);
    audio.remember_position(impact, Some(hit));
    for listener in [Vec3::ZERO, Vec3::ONE] {
        assert_eq!(
            audio.position(fire, listener),
            Some(listener),
            "listener-centred cue has a live source at each resolver update"
        );
        assert_eq!(
            audio.position(impact, listener),
            Some(hit),
            "a positional one-shot stays where it was emitted"
        );
        assert_eq!(
            audio.position(SourceId(17), listener),
            None,
            "this resolver does not own ordinary entity sounds"
        );
    }
}
