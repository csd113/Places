//! Lighting for the live scene. Fixture placement is shared by compilation,
//! the editor and play. Sources, visibility, indirect radiance and reflection
//! state follow the active scene at runtime.

pub(crate) mod attached_lights;
mod placement;
pub use placement::FixturePlacement;
pub(in crate::engine) mod caustics_controls;
pub(crate) mod character_cavity;
pub(in crate::engine) mod clusters;
mod color;
pub mod directional;
pub(crate) mod elevator;
pub(crate) mod flashlight;
pub(in crate::engine) mod indirect;
mod light;
pub(in crate::engine) mod posed_topology;
pub(in crate::engine) mod posed_visibility;
pub(crate) mod reflection_probe;
pub(crate) mod reflections;
pub(crate) mod screen;
pub(in crate::engine) mod shadows;
pub(in crate::engine) mod sources;
#[cfg(test)]
pub(crate) use sources::{Emitter, Sources};
pub mod transport;
pub(in crate::engine) mod transport_surfaces;

mod math;
mod tuning;
pub use color::{LightColor, MAX_LIGHT_COLOR};
pub use light::{
    DEFAULT_LIGHT_RANGE_M, LightFalloff, LightShape, LightSource, MAX_LIGHT_RANGE_M,
    MIN_LIGHT_RANGE_M,
};
pub use math::{
    ceiling_height_factor, fixture_half_extents_for, fixture_is_turned, sanitize_intensity,
};
pub use tuning::{
    BLACKLIGHT_LENS_DROP_M, DEFAULT_LIGHT_COLOR, FIXTURE_DROP_M, FLUSH_MOUNT_BODY_DROP_M,
    FLUSH_MOUNT_DIFFUSER_INSET_M, FixtureKind, FixtureProfile, LOCAL_LIGHT_STRENGTH,
    MAX_LIGHT_INTENSITY, PANEL_BODY_DROP_M, PANEL_BORDER_DEPTH_M, PANEL_BORDER_WIDTH_M,
    PANEL_LIP_M, REFERENCE_CEILING_HEIGHT_M, ROUND_LENS_DROP_M, SKY_AMBIENT_COLOR,
    WALL_LIGHT_DEFAULT_HEIGHT_M, fixture_model_id, fixture_profile,
};

/// Authored indirect sky energy for live illumination.
pub(crate) fn sky_radiance(level: &crate::engine::level::LevelDef) -> [f32; 3] {
    let Some(sky) = level.sky.as_ref() else {
        return [0.0; 3];
    };
    let ambient = if sky.ambient.is_finite() {
        sky.ambient
            .clamp(0.0, crate::engine::level::MAX_SKY_AMBIENT)
    } else {
        0.0
    };
    sky.ambient_color
        .unwrap_or(SKY_AMBIENT_COLOR)
        .map(|channel| {
            if channel.is_finite() {
                channel.clamp(0.0, MAX_LIGHT_COLOR) * ambient
            } else {
                0.0
            }
        })
}
