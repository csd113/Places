//! Static map-wide sources. No position, range or distance attenuation.
use crate::engine::level::GlobalIlluminatorDef;

/// Validated source shared by live lighting and water caustics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLight {
    /// Direction from every receiver towards the source.
    pub incoming: [f32; 3],
    pub color: [f32; 3],
    pub intensity: f32,
    pub cast_shadows: bool,
    /// Explicit source eligibility for water-focused direct lighting.
    pub caustics: bool,
    /// Half angular diameter, radians.
    pub angular_radius: f32,
}

impl DirectionalLight {
    #[must_use]
    pub fn from_definition(def: &GlobalIlluminatorDef) -> Option<Self> {
        Self::for_scene(def).filter(|source| source.intensity > 0.0)
    }

    /// Retain the authored direction when only the water channel is driven.
    pub(in crate::engine) fn for_scene(def: &GlobalIlluminatorDef) -> Option<Self> {
        if def.validate().is_err() || !def.bake {
            return None;
        }
        Some(Self {
            incoming: def.source_direction(),
            color: def.color,
            intensity: if def.enabled { def.intensity } else { 0.0 },
            cast_shadows: def.cast_shadows,
            caustics: def.caustics(),
            angular_radius: 0.5 * def.angular_size_degrees.to_radians(),
        })
    }
}
