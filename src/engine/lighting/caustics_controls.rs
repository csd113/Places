//! Live water-caustic controls, independent of GPU tree and uniform layout.

use crate::engine::level::CausticsDef;

pub(in crate::engine) const fn phase_at(seconds: f32, speed: f32, phase_offset: f32) -> f32 {
    seconds.mul_add(speed, phase_offset)
}

/// A rejected update is distinct from a valid no-op, which needs no upload.
pub(in crate::engine) enum WaterUpdate {
    Invalid,
    Unchanged,
    Changed {
        controls: CausticsDef,
        phase_offset: f32,
    },
}

pub(in crate::engine) fn water_update(
    previous: CausticsDef,
    phase_offset: f32,
    seconds: f32,
    tint: Option<[f32; 3]>,
    speed: Option<f32>,
    strength: Option<f32>,
) -> WaterUpdate {
    let controls = CausticsDef {
        tint: tint.unwrap_or(previous.tint),
        speed: speed.unwrap_or(previous.speed),
        strength: strength.unwrap_or(previous.strength),
    };
    if !controls.is_valid() {
        return WaterUpdate::Invalid;
    }
    if controls.tint.map(f32::to_bits) == previous.tint.map(f32::to_bits)
        && controls.speed.to_bits() == previous.speed.to_bits()
        && controls.strength.to_bits() == previous.strength.to_bits()
    {
        return WaterUpdate::Unchanged;
    }
    WaterUpdate::Changed {
        controls,
        phase_offset: phase_at(seconds, previous.speed - controls.speed, phase_offset),
    }
}

pub(in crate::engine) fn water_can_focus(tint: [f32; 3], strength: f32) -> bool {
    strength > 0.0 && tint.iter().any(|channel| *channel > 0.0)
}

pub(in crate::engine) fn focus_active(
    enabled: bool,
    source_active: bool,
    flashlight_active: bool,
    has_focus_water: impl FnOnce() -> bool,
) -> bool {
    enabled && (source_active || flashlight_active) && has_focus_water()
}

pub(in crate::engine) fn receiver_active(
    source_active: bool,
    has_focus_water: impl FnOnce() -> bool,
) -> bool {
    source_active && has_focus_water()
}
