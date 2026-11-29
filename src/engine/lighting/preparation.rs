//! Lighting quality selection and the prepared-atlas content key.

use crate::engine::level::LevelDef;

use super::lightmap::{LightmapConfig, LightmapMode, content_key_with_extra};
use super::transport::{SolveOptions, solver_fingerprint};
use super::{BakeConfig, LevelLighting};

/// What a level build should do about lightmaps, and against which budget.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightmapBuildOptions {
    /// Bake and stamp lightmaps, or prepare the intentional Static path.
    pub mode: LightmapMode,
    /// Density and page budget the lightmapped path packs against.
    pub config: LightmapConfig,
    /// Profile the config came from; only used for the content key.
    pub profile: crate::engine::quality::QualityProfile,
    /// The shadow bake to run: taps and prop-occlusion cell.
    pub bake: BakeConfig,
    /// Transport budget: emitter taps, diffuse bounces and gather samples.
    pub solve: SolveOptions,
}

impl LightmapBuildOptions {
    /// The options one quality level implies for a mode.
    ///
    /// The lightmap configuration and the bake come from the level; the profile
    /// is only the protected content-key boundary (`Medium` and `High` both map
    /// to `Full`, and the key itself keeps their configs and bake settings
    /// apart).
    #[must_use]
    pub const fn for_level(
        level: crate::engine::quality::QualityLevel,
        mode: LightmapMode,
    ) -> Self {
        Self {
            mode,
            config: level.lightmap_config(),
            profile: level.profile(),
            bake: level.bake_config(),
            solve: match mode {
                LightmapMode::On => solve_options_for_profile(level.profile()),
                LightmapMode::Off => SolveOptions {
                    taps_per_axis: 1,
                    bounces: 0,
                    gather_samples: 1,
                    workers: 1,
                },
            },
        }
    }

    /// The options one validated profile implies for a mode.
    ///
    /// Kept for the callers that deliberately work at the profile boundary
    /// (the lightmap audits and tests); the renderer always uses
    /// [`Self::for_lightmaps`].
    #[must_use]
    pub const fn for_profile(
        profile: crate::engine::quality::QualityProfile,
        mode: LightmapMode,
    ) -> Self {
        Self {
            mode,
            config: LightmapConfig::for_profile(profile),
            profile,
            bake: profile.bake_config(),
            solve: solve_options_for_profile(profile),
        }
    }

    /// The options the Lightmaps quality implies.
    ///
    /// This is the renderer's entry point now that Lightmaps is its own
    /// setting: [`crate::engine::quality::LightmapQuality::Off`] builds the historical
    /// vertex-lit level, and Medium/Full bake against their own density, page
    /// budget and shadow bake. The overall [`crate::engine::quality::QualityLevel`] no
    /// longer decides any of it, so `Low + Lightmaps Full` bakes a Full atlas
    /// and `High + Lightmaps Off` stays vertex-lit.
    #[must_use]
    pub const fn for_lightmaps(lightmaps: crate::engine::quality::LightmapQuality) -> Self {
        Self::for_lightmap_quality(
            lightmaps,
            match lightmaps.lightmap_config() {
                Some(_) => LightmapMode::On,
                None => LightmapMode::Off,
            },
        )
    }

    /// [`Self::for_lightmaps`] with an explicit mode for preparation tools.
    #[must_use]
    pub const fn for_lightmap_quality(
        lightmaps: crate::engine::quality::LightmapQuality,
        mode: LightmapMode,
    ) -> Self {
        let config = match lightmaps.lightmap_config() {
            Some(config) => config,
            None => match crate::engine::quality::LightmapQuality::Full.lightmap_config() {
                Some(config) => config,
                None => LightmapConfig::for_profile(crate::engine::quality::QualityProfile::Full),
            },
        };
        let bake = match lightmaps.bake_config() {
            Some(bake) => bake,
            None => BakeConfig::HARD,
        };
        Self {
            mode,
            config,
            profile: lightmaps.profile(),
            bake,
            solve: solve_options_for_lightmaps(lightmaps),
        }
    }

    /// Atlas identity after the caller applies the package storage budget.
    pub(in crate::engine) fn content_key(
        self,
        level: &LevelDef,
        lighting: &LevelLighting,
    ) -> String {
        let mut extra = Vec::with_capacity(32);
        extra.extend_from_slice(&lighting.occlusion_fingerprint().to_le_bytes());
        extra.push(self.bake.sampling.taps_per_axis);
        extra.extend_from_slice(&self.bake.prop_occlusion_cell_m.to_bits().to_le_bytes());
        extra.extend_from_slice(&super::model_fingerprint().to_le_bytes());
        extra.extend_from_slice(&solver_fingerprint().to_le_bytes());
        extra.push(self.solve.taps_per_axis);
        extra.push(self.solve.bounces);
        extra.extend_from_slice(
            &u32::try_from(self.solve.gather_samples)
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        content_key_with_extra(level, &self.config, self.profile, &extra)
    }
}

/// The transport budget one lightmap quality selects.
///
/// `Off` never solves; `Medium` runs one diffuse bounce with a coarse emitter
/// tap pattern; `Full` runs two with the full pattern. The two prepared
/// qualities therefore ship genuinely different transport data, not the same
/// solve at a different resolution.
#[must_use]
const fn solve_options_for_lightmaps(
    quality: crate::engine::quality::LightmapQuality,
) -> SolveOptions {
    match quality {
        crate::engine::quality::LightmapQuality::Off => SolveOptions {
            taps_per_axis: 1,
            bounces: 0,
            gather_samples: 1,
            workers: 1,
        },
        crate::engine::quality::LightmapQuality::Medium => SolveOptions {
            taps_per_axis: 2,
            bounces: 1,
            gather_samples: 32,
            workers: 1,
        },
        crate::engine::quality::LightmapQuality::Full => SolveOptions {
            taps_per_axis: 3,
            bounces: 2,
            gather_samples: 128,
            workers: 1,
        },
    }
}

/// The transport budget one quality profile selects (audits and tests).
#[must_use]
const fn solve_options_for_profile(
    profile: crate::engine::quality::QualityProfile,
) -> SolveOptions {
    match profile {
        crate::engine::quality::QualityProfile::Low => SolveOptions {
            taps_per_axis: 1,
            bounces: 0,
            gather_samples: 1,
            workers: 1,
        },
        crate::engine::quality::QualityProfile::Full => SolveOptions {
            taps_per_axis: 2,
            bounces: 1,
            gather_samples: 32,
            workers: 1,
        },
    }
}
