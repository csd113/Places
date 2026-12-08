//! Places' quality levels: how much texture data may reach the GPU, how the
//! world is rendered and how the static lighting is baked.
//!
//! Four player-facing levels — [`QualityLevel::Low`], [`QualityLevel::Medium`],
//! [`QualityLevel::High`] and [`QualityLevel::Ultra`] — answer one question:
//! **how much work may the renderer do?** There are no hardware-specific tiers,
//! no auto-detection and no per-setting zoo.
//!
//! ```text
//! source PNG (asset)  ──decode──▶  Ultra runtime image (original source)
//!                     ──decode──▶  High runtime image  (native artwork)
//!                     ──decode──▶  Medium runtime image (384 px sheet budget)
//!                     ──decode──▶  Low runtime image (a quarter of it)
//! ```
//!
//! All four levels use the same assets and the same source images. A lower
//! level is not a second art library: it is the same PNG, downscaled further,
//! so the visual identity (and every id, material and fixture) stays identical.
//!
//! High uploads the native artwork unchanged — a 256x256 prop atlas stays
//! 256x256, and a 1024x1024 surface sheet stays 1024x1024. Ultra removes the
//! class budgets and retains the accepted source dimensions, including GLB
//! images, within the decoder, device and checked memory bounds. Medium and Low
//! are optional display-budget reductions for players who want them: sheets at
//! 384 and 256, and native 256 px prop atlases at 192 and 128. The trade is an
//! intentional quality/performance choice, not a hardware requirement of the
//! desktop target, and it never changes the size of the asset stored in the
//! repository.
//!
//! Ordinary images remain bounded by [`crate::engine::assets::MAX_TEXTURE_DIMENSION`];
//! 2:1 skies have their own [`crate::engine::assets::MAX_SKY_TEXTURE_DIMENSION`] limit.
//! A quality level only decides how much of an *accepted* source reaches the
//! GPU; it never upscales or raises the source limit.
//!
//! Texture quality is independent of player-selected lighting. Static retains
//! the cheaper vertex-lighting path; Full loads the offline full-quality bake.
//! The historical Medium bake configuration remains only for decoding legacy
//! packages and internal compatibility fixtures. New packages compile Static
//! and Full, and saved Medium lighting migrates to Full.
//!
//! Downscaling happens at upload/level-load time through
//! [`crate::engine::materials::RawImage::downscaled_to`] and is cached with the texture
//! it produced. Runtime packages already contain their solved lightmaps; the
//! offline compiler owns transport, chart planning and atlas generation.

/// The two-variant profile form of the validated budgets.
///
/// [`QualityLevel`] is the player-facing three-level setting; this type is the
/// two-tier boundary the lightmap planner, the lightmap content key and other
/// validated callers consume. [`QualityLevel::profile`] maps a level onto it,
/// and every [`QualityLevel`] decision for Low and High delegates back to the
/// values here, so the validated profile behaviour cannot drift.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum QualityProfile {
    /// The intended normal Places presentation: native textures, unchanged.
    #[default]
    Full,
    /// The optional reduced-texture presentation: same assets, smaller sheets.
    Low,
}

/// The texture classes a quality level budgets separately.
///
/// They are separate because their authored sizes and their sampling duties
/// differ: a tiling surface sheet covers metres of wall, a fitted fixture face
/// covers one panel, and a prop sheet covers one model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureClass {
    /// A tiling surface sheet (wall, floor, ceiling).
    Surface,
    /// A fitted fixture face.
    FixtureFace,
    /// A decal cut-out sheet.
    DecalSheet,
    /// A prop model's embedded sheet.
    Prop,
    /// A material's emissive mask.
    EmissionMask,
    /// A level's night-sky sheet.
    ///
    /// The sky is an equirectangular 2:1 sheet sampled by view direction: it
    /// repeats horizontally (the sphere's `u` seam) and clamps at the poles, so
    /// it is the one class whose two axes have different budgets and wrap.
    Sky,
}

/// Full-quality edge budget: surfaces and fitted sheets at 1024.
const FULL_SHEET_EDGE: u32 = 1_024;
/// Full-quality edge budget: preserve reviewed detailed print sheets as well
/// as the ordinary 256-square prop atlases, without upsampling either.
const FULL_PROP_EDGE: u32 = 1_024;
/// Medium-quality edge budget: native 256-square prop atlases retain three
/// quarters of their edge, between High's native artwork and Low's 128.
const MEDIUM_PROP_EDGE: u32 = 192;
/// Full-quality edge budget: emissive masks at 512.
const FULL_MASK_EDGE: u32 = 512;
/// Full-quality edge budget: 2048x1024 panoramas.
const FULL_SKY_EDGE: u32 = 2_048;
/// Medium-quality edge budget: 768x384 panoramas.
const MEDIUM_SKY_EDGE: u32 = 768;
/// Low-quality edge budget: sky sheets at 512 (512x256).
const LOW_SKY_EDGE: u32 = 512;
/// Medium-quality edge budget: sheets at 384, deliberately below the former
/// 512 budget without collapsing a 512-square native image to Low's 256.
const MEDIUM_SHEET_EDGE: u32 = 384;
/// Medium-quality edge budget: emissive masks at 192.
const MEDIUM_MASK_EDGE: u32 = 192;
/// Low-quality edge budget: sheets at 256.
const LOW_SHEET_EDGE: u32 = 256;
/// Low-quality edge budget: native props halved once, 256 -> 128.
const LOW_PROP_EDGE: u32 = 128;
/// Low-quality edge budget: emissive masks at 128.
const LOW_MASK_EDGE: u32 = 128;

/// Medium-quality lightmap density: 12 texels per world metre, between Low's
/// 9 and High's 16.
const MEDIUM_LIGHTMAP_DENSITY: f32 = 12.0;
/// Medium-quality prop-occlusion grid cell, in metres: between Low's 0.15 and
/// High's 0.075.
const MEDIUM_PROP_OCCLUSION_CELL_M: f32 = 0.11;

impl QualityProfile {
    /// Every profile, in report order.
    pub const ALL: [Self; 2] = [Self::Full, Self::Low];

    /// The profile a level loads with when nothing is authored.
    pub const DEFAULT: Self = Self::Full;

    /// Stable lowercase name, as written in `settings.json` and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Low => "low",
        }
    }

    /// Parses a profile name, case-insensitively and ignoring surrounding
    /// whitespace. Unknown names are `None` (the caller keeps its current
    /// profile), never a silent fallback.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        Self::ALL
            .into_iter()
            .find(|profile| profile.name().eq_ignore_ascii_case(trimmed))
    }

    /// Largest edge length, in texels, an image of `class` may reach the GPU
    /// with under this profile.
    ///
    /// The returned value is a *runtime* budget: the source PNG may legally be
    /// larger (up to [`crate::engine::assets::MAX_TEXTURE_DIMENSION`]) and is downscaled
    /// once, at load time, to fit.
    #[must_use]
    pub const fn budget(self, class: TextureClass) -> u32 {
        match (self, class) {
            (
                Self::Full,
                TextureClass::Surface | TextureClass::FixtureFace | TextureClass::DecalSheet,
            ) => FULL_SHEET_EDGE,
            (Self::Full, TextureClass::Prop) => FULL_PROP_EDGE,
            (Self::Full, TextureClass::EmissionMask) => FULL_MASK_EDGE,
            (Self::Full, TextureClass::Sky) => FULL_SKY_EDGE,
            (
                Self::Low,
                TextureClass::Surface | TextureClass::FixtureFace | TextureClass::DecalSheet,
            ) => LOW_SHEET_EDGE,
            (Self::Low, TextureClass::Prop) => LOW_PROP_EDGE,
            (Self::Low, TextureClass::EmissionMask) => LOW_MASK_EDGE,
            (Self::Low, TextureClass::Sky) => LOW_SKY_EDGE,
        }
    }

    /// True when this profile draws the optional surface response.
    ///
    /// The response is the normal-map perturbation and the view-dependent sheen
    /// a material may author ([`crate::engine::materials::response`]). Both profiles draw
    /// the same geometry and the same albedo, emission and alpha; Low simply
    /// leaves the response term out, which is the one per-fragment cost a
    /// constrained GPU can drop without changing what an author authored. It is
    /// a shader gate, not a different asset: the same PNGs and the same
    /// materials reach the GPU under either profile.
    #[must_use]
    pub const fn draws_surface_response(self) -> bool {
        matches!(self, Self::Full)
    }

    /// Emitter taps per axis for the baked local-pool visibility test.
    ///
    /// `1` is the historical centre-only test (a hard shadow edge), `2` the
    /// five-tap quincunx and `3` the nine-tap 3x3 grid. See
    /// [`crate::engine::lighting::ShadowSampling`]: the taps average a pool's visibility
    /// over the fixture's own emitting rectangle, so a partially blocked pool
    /// fades over a real penumbra instead of ending on a hard line.
    ///
    /// The values are measured, not guessed. On the shipped demo Full's 3x3 grid
    /// is indistinguishable from the quincunx (all 19 fixed views: 0.00 % of
    /// pixels differ by more than 24/255, worst case 13/255) while costing 1.8x
    /// the lightmap fill, so Full takes the quincunx. Low keeps the single
    /// centre tap: it is the cheapest bake (one visibility test per shaded
    /// sample, ~2.3x cheaper than Low with five taps), its 11 cm texels already
    /// smooth the edge, and the five-tap penumbra moves at most 5.5 % of a view's
    /// pixels there. The tap count is a *cost* tier as much as a look tier.
    #[must_use]
    pub const fn shadow_taps_per_axis(self) -> u8 {
        match self {
            Self::Full => 2,
            Self::Low => 1,
        }
    }

    /// Grid cell, in metres, a prop model's triangles are ground into for the
    /// bake's occlusion boxes.
    ///
    /// A finer cell derives more, smaller boxes: a prop's contact shadow and
    /// the pool it blocks follow the model more closely, at a higher bake cost
    /// and a larger occluder set. `Full` uses 0.075 m (half the historical
    /// grid, the finest cell the shipped models resolve without hitting the
    /// box caps); `Low` keeps the historical 0.15 m.
    #[must_use]
    pub const fn prop_occlusion_cell_m(self) -> f32 {
        match self {
            Self::Full => 0.075,
            Self::Low => 0.15,
        }
    }

    /// Every shadow and lightmap setting this profile implies, in one value.
    ///
    /// The lightmap cache key and the bake both read this, so a density, page
    /// or padding change can never leave the two disagreeing about which atlas
    /// a profile describes.
    #[must_use]
    pub const fn lightmap_config(self) -> crate::engine::lighting::lightmap::LightmapConfig {
        crate::engine::lighting::lightmap::LightmapConfig::for_profile(self)
    }

    /// The bake settings this profile implies, in the one value
    /// [`crate::engine::lighting::LevelLighting::bake_with`] consumes.
    ///
    /// This is what keeps the shadow quality differences *centralised*: a
    /// profile answers with its tap count and prop-occlusion cell here, and
    /// nothing else in the renderer needs to know either number.
    #[must_use]
    pub const fn bake_config(self) -> crate::engine::lighting::BakeConfig {
        crate::engine::lighting::BakeConfig {
            sampling: crate::engine::lighting::ShadowSampling {
                taps_per_axis: self.shadow_taps_per_axis(),
            },
            prop_occlusion_cell_m: self.prop_occlusion_cell_m(),
        }
    }
}

/// One of Places' four player-facing quality levels.
///
/// The level is the authoritative player setting and the one every renderer
/// subsystem is parameterised by. It answers with the texture edge budgets
/// ([`Self::budget`]), the scene-target scale (through `scene_target_size`),
/// the lightmap and bake configuration ([`Self::lightmap_config`],
/// [`Self::bake_config`]), the surface-response gate
/// ([`Self::draws_surface_response`]) and
/// the reflection probe face size.
///
/// Low and High delegate to the validated [`QualityProfile`] values, so a level
/// can never drift from the profile the lightmap planner and content key use;
/// Medium introduces intermediate values, and Ultra retains the source image
/// while matching High for every non-texture preset decision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum QualityLevel {
    /// The reduced presentation: quarter-size sheets and the cheapest bake.
    Low,
    /// The intermediate presentation: 384 px sheets, the drawable scene
    /// target and a denser bake than Low.
    Medium,
    /// The intended normal Places presentation: native textures, unchanged.
    #[default]
    High,
    /// Original source dimensions for every texture class, within device and
    /// checked memory budgets. Render scale, filtering and bake behavior match
    /// High.
    Ultra,
}

/// Texture budget sentinel meaning "retain the accepted source dimensions".
///
/// It is never a texel edge: [`crate::engine::materials::RawImage::downscaled_to`]
/// treats zero as no reduction, so no upscale or synthetic 0-pixel image can
/// result. Device limits are checked by the uploader.
pub const SOURCE_TEXTURE_BUDGET: u32 = 0;

impl QualityLevel {
    /// Every level, in player-facing order.
    pub const ALL: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Ultra];

    /// The level a fresh install runs with.
    pub const DEFAULT: Self = Self::High;

    /// Stable lowercase name, as written in `settings.json` and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Ultra => "ultra",
        }
    }

    /// Player-facing label for the settings screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Ultra => "Ultra",
        }
    }

    /// Parses a level name, case-insensitively and ignoring surrounding
    /// whitespace.
    ///
    /// An unknown name is `None` (the caller decides whether to keep its
    /// current level or fall back to the default), never a silent surprise
    /// here.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        Self::ALL
            .into_iter()
            .find(|level| level.name().eq_ignore_ascii_case(trimmed))
    }

    /// The validated profile this level maps onto at the protected lightmap
    /// content-key boundary.
    ///
    /// Low maps to Low; Medium and High both map to Full, because the content
    /// key already folds the full lightmap configuration (density, page edge,
    /// padding) and the bake settings into the hash, so Medium and High never
    /// share a cache entry.
    #[must_use]
    pub const fn profile(self) -> QualityProfile {
        match self {
            Self::Low => QualityProfile::Low,
            Self::Medium | Self::High | Self::Ultra => QualityProfile::Full,
        }
    }

    /// Largest edge length, in texels, an image of `class` may reach the GPU
    /// with under this level.
    ///
    /// The returned value is a *runtime* budget: the source PNG may legally be
    /// larger (up to [`crate::engine::assets::MAX_TEXTURE_DIMENSION`]) and is downscaled
    /// once, at load time, to fit.
    #[must_use]
    pub const fn budget(self, class: TextureClass) -> u32 {
        match self {
            Self::Low => QualityProfile::Low.budget(class),
            Self::Medium => match class {
                TextureClass::Surface | TextureClass::FixtureFace | TextureClass::DecalSheet => {
                    MEDIUM_SHEET_EDGE
                }
                TextureClass::Prop => MEDIUM_PROP_EDGE,
                TextureClass::EmissionMask => MEDIUM_MASK_EDGE,
                TextureClass::Sky => MEDIUM_SKY_EDGE,
            },
            Self::High => QualityProfile::Full.budget(class),
            Self::Ultra => SOURCE_TEXTURE_BUDGET,
        }
    }

    /// True when this level draws the optional surface response.
    ///
    /// The response is the normal-map perturbation and the view-dependent sheen
    /// a material may author ([`crate::engine::materials::response`]). Low leaves it
    /// out; Medium and High draw it.
    #[must_use]
    pub const fn draws_surface_response(self) -> bool {
        match self {
            Self::Low => QualityProfile::Low.draws_surface_response(),
            Self::Medium | Self::High | Self::Ultra => {
                QualityProfile::Full.draws_surface_response()
            }
        }
    }

    /// Emitter taps per axis for the baked local-pool visibility test.
    ///
    /// `1` is the historical centre-only test (a hard shadow edge) and `2` the
    /// five-tap quincunx; see [`QualityProfile::shadow_taps_per_axis`] for the
    /// measurement behind the two-tap choice. Low keeps the single centre tap,
    /// Medium and High take the quincunx.
    #[must_use]
    pub const fn shadow_taps_per_axis(self) -> u8 {
        match self {
            Self::Low => QualityProfile::Low.shadow_taps_per_axis(),
            Self::Medium | Self::High | Self::Ultra => QualityProfile::Full.shadow_taps_per_axis(),
        }
    }

    /// Grid cell, in metres, a prop model's triangles are ground into for the
    /// bake's occlusion boxes.
    ///
    /// High resolves the finest contact shadows (0.075 m), Medium an
    /// intermediate 0.11 m and Low the historical 0.15 m.
    #[must_use]
    pub const fn prop_occlusion_cell_m(self) -> f32 {
        match self {
            Self::Low => QualityProfile::Low.prop_occlusion_cell_m(),
            Self::Medium => MEDIUM_PROP_OCCLUSION_CELL_M,
            Self::High | Self::Ultra => QualityProfile::Full.prop_occlusion_cell_m(),
        }
    }

    /// Every shadow and lightmap setting this level implies, in one value.
    ///
    /// The lightmap cache key and the bake both read this, so a density, page
    /// or padding change can never leave the two disagreeing about which atlas
    /// a level describes.
    #[must_use]
    pub const fn lightmap_config(self) -> crate::engine::lighting::lightmap::LightmapConfig {
        let full =
            crate::engine::lighting::lightmap::LightmapConfig::for_profile(QualityProfile::Full);
        match self {
            Self::Low => {
                crate::engine::lighting::lightmap::LightmapConfig::for_profile(QualityProfile::Low)
            }
            Self::Medium => crate::engine::lighting::lightmap::LightmapConfig {
                texels_per_metre: MEDIUM_LIGHTMAP_DENSITY,
                page_edge: full.page_edge,
                max_pages: crate::engine::lighting::lightmap::LIGHTMAP_ATLAS_LOWER_MAX_PAGES,
                padding: full.padding,
                bytes_per_texel: full.bytes_per_texel,
            },
            Self::High | Self::Ultra => full,
        }
    }

    /// The bake settings this level implies, in the one value
    /// [`crate::engine::lighting::LevelLighting::bake_with`] consumes.
    ///
    /// This is what keeps the shadow quality differences *centralised*: a level
    /// answers with its tap count and prop-occlusion cell here, and nothing
    /// else in the renderer needs to know either number.
    #[must_use]
    pub const fn bake_config(self) -> crate::engine::lighting::BakeConfig {
        let full = QualityProfile::Full.bake_config();
        match self {
            Self::Low => QualityProfile::Low.bake_config(),
            Self::Medium => crate::engine::lighting::BakeConfig {
                sampling: crate::engine::lighting::ShadowSampling {
                    taps_per_axis: full.sampling.taps_per_axis,
                },
                prop_occlusion_cell_m: MEDIUM_PROP_OCCLUSION_CELL_M,
            },
            Self::High | Self::Ultra => full,
        }
    }
}

/// Lighting's Static and Full paths, plus the readable legacy Medium bake.
///
/// This is deliberately independent of [`QualityLevel`]: the overall quality
/// setting never rewrites a selected lighting path, so `Low + Lighting Full`
/// and `High + Lighting Static` are both valid. The
/// setting owns the whole bake configuration (atlas density/page and the
/// shadow taps/prop-occlusion cell), so two configurations that produce
/// different baked texels can never share a cache entry.
///
/// The sampled atlas keeps its own fixed clamped linear sampler; this setting
/// never touches ordinary world Texture Filtering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LightmapQuality {
    /// Static vertex lighting, without a lightmap atlas.
    Off,
    /// The old intermediate atlas, retained for package inspection and compatibility.
    Medium,
    /// The full/high-quality atlas.
    #[default]
    Full,
}

impl LightmapQuality {
    /// The two selectable lighting paths. Medium remains readable in old packages.
    pub const ALL: [Self; 2] = [Self::Off, Self::Full];

    /// The default a fresh install runs with.
    pub const DEFAULT: Self = Self::Full;

    /// Stable lowercase name, as written in `settings.json` and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Medium => "medium",
            Self::Full => "full",
        }
    }

    /// Player-facing label for the settings screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Static",
            Self::Medium => "Medium",
            Self::Full => "Full",
        }
    }

    /// Parses a level name, case-insensitively and ignoring surrounding
    /// whitespace. Unknown names are `None`, never a silent fallback.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        if trimmed.eq_ignore_ascii_case("static") {
            return Some(Self::Off);
        }
        [Self::Off, Self::Medium, Self::Full]
            .into_iter()
            .find(|level| level.name().eq_ignore_ascii_case(trimmed))
    }

    /// True when no lightmap is baked or sampled.
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// The atlas configuration this level bakes against, or `None` for
    /// [`Self::Off`] (which never builds a plan).
    ///
    /// Medium retains eight pages at twelve texels per metre; Full supports ten
    /// pages at sixteen. The complete config participates in the content key,
    /// so a changed page policy cannot reuse an atlas from an earlier policy.
    #[must_use]
    pub const fn lightmap_config(
        self,
    ) -> Option<crate::engine::lighting::lightmap::LightmapConfig> {
        let full =
            crate::engine::lighting::lightmap::LightmapConfig::for_profile(QualityProfile::Full);
        match self {
            Self::Off => None,
            Self::Medium => Some(crate::engine::lighting::lightmap::LightmapConfig {
                texels_per_metre: MEDIUM_LIGHTMAP_DENSITY,
                page_edge: full.page_edge,
                max_pages: crate::engine::lighting::lightmap::LIGHTMAP_ATLAS_LOWER_MAX_PAGES,
                padding: full.padding,
                bytes_per_texel: full.bytes_per_texel,
            }),
            Self::Full => Some(full),
        }
    }

    /// The shadow bake this level runs, or `None` for [`Self::Off`].
    ///
    /// The vertex-lit fallback always bakes with the historical hard-shadow
    /// configuration, exactly as it did before lightmap qualities existed; that
    /// is the build path's decision, not this setting's.
    #[must_use]
    pub const fn bake_config(self) -> Option<crate::engine::lighting::BakeConfig> {
        match self {
            Self::Off => None,
            Self::Medium => Some(QualityLevel::Medium.bake_config()),
            Self::Full => Some(QualityProfile::Full.bake_config()),
        }
    }

    /// The profile the protected lightmap content-key boundary consumes.
    ///
    /// The key hashes the concrete [`Self::lightmap_config`] and
    /// [`Self::bake_config`] values as well, so Medium and Full still never
    /// share an entry even though both answer `Full` here.
    #[must_use]
    pub const fn profile(self) -> QualityProfile {
        QualityProfile::Full
    }

    /// The preset default for an overall quality level.
    #[must_use]
    pub const fn default_for(quality: QualityLevel) -> Self {
        match quality {
            QualityLevel::Low => Self::Off,
            QualityLevel::Medium | QualityLevel::High | QualityLevel::Ultra => Self::Full,
        }
    }
}

/// The player-facing Reflections quality: which optional reflection sources
/// exist and at what probe resolution.
///
/// Independent of [`QualityLevel`] and of the Lightmaps setting, so
/// `Low + Reflections Full` is valid. Turning reflections off retires the probe
/// cubemaps and the planar target instead of leaving stale captures bound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReflectionQuality {
    /// No dynamic reflection work: no probes, no planar mirror.
    Off,
    /// The intermediate probe resolution with the planar mirror enabled.
    Medium,
    /// The full probe resolution with the planar mirror enabled.
    #[default]
    Full,
}

impl ReflectionQuality {
    /// Every level, in selector order.
    pub const ALL: [Self; 3] = [Self::Off, Self::Medium, Self::Full];

    /// The default a fresh install runs with.
    pub const DEFAULT: Self = Self::Full;

    /// Stable lowercase name, as written in `settings.json` and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Medium => "medium",
            Self::Full => "full",
        }
    }

    /// Player-facing label for the settings screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Medium => "Medium",
            Self::Full => "Full",
        }
    }

    /// Parses a level name, case-insensitively and ignoring surrounding
    /// whitespace. Unknown names are `None`, never a silent fallback.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        Self::ALL
            .into_iter()
            .find(|level| level.name().eq_ignore_ascii_case(trimmed))
    }

    /// True when the probe cubemaps exist and are sampled.
    #[must_use]
    pub const fn draws_probes(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// True when the planar mirror pass may run.
    #[must_use]
    pub const fn draws_planar(self) -> bool {
        matches!(self, Self::Medium | Self::Full)
    }

    /// The preset default for an overall quality level.
    #[must_use]
    pub const fn default_for(quality: QualityLevel) -> Self {
        match quality {
            QualityLevel::Low => Self::Off,
            QualityLevel::Medium => Self::Medium,
            QualityLevel::High | QualityLevel::Ultra => Self::Full,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AntiAliasing {
    #[default]
    Off,
    Fxaa,
    Smaa,
}

impl AntiAliasing {
    #[must_use]
    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Fxaa => "FXAA",
            Self::Smaa => "SMAA",
        }
    }

    #[must_use]
    pub const fn step(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Off, true) | (Self::Smaa, false) => Self::Fxaa,
            (Self::Fxaa, true) | (Self::Off, false) => Self::Smaa,
            (Self::Smaa, true) | (Self::Fxaa, false) => Self::Off,
        }
    }
}

impl<'de> serde::Deserialize<'de> for AntiAliasing {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Legacy(bool),
            Mode(String),
        }
        Ok(match Saved::deserialize(deserializer)? {
            Saved::Legacy(true) => Self::Fxaa,
            Saved::Mode(name) if name == "fxaa" => Self::Fxaa,
            Saved::Mode(name) if name == "smaa" => Self::Smaa,
            Saved::Legacy(false) | Saved::Mode(_) => Self::Off,
        })
    }
}

/// The effective graphics settings as one comparable value.
///
/// The game loop needs to answer one question every frame: *is the
/// configuration the player asked for the configuration the renderer holds?*
/// Comparing the whole [`Settings`](crate::game::settings::Settings) struct would
/// compare unrelated fields (a window size, a binding), and comparing raw
/// strings would let two spellings of one preset look different. This value is
/// the engine-neutral projection both sides agree on: the effective settings
/// produce one, the renderer produces the same one for what it has resident,
/// and equality is the settled state.
///
/// The filtering preset is carried as its canonical name (`"low"`,
/// `"medium"`, `"high"`) rather than a renderer type, so the settings layer and
/// the renderer never have to import each other's internals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphicsSpec {
    /// The overall quality level: texture budgets and scene target.
    pub quality: QualityLevel,
    /// The lighting path, including optional material response. May be Low
    /// while texture quality remains Medium or High.
    pub lighting: QualityLevel,
    /// The canonical Texture Filtering preset name.
    pub filtering: &'static str,
    /// Whether the emissive/bloom chain runs.
    pub bloom: bool,
    /// Whether the scene receives FXAA before the visual style and UI.
    pub anti_aliasing: AntiAliasing,
    /// The lightmap atlas quality the level's variant must provide.
    pub lightmaps: LightmapQuality,
    /// Whether probe cubemaps and the planar mirror exist.
    pub reflections: ReflectionQuality,
}

impl GraphicsSpec {
    /// The fresh-install configuration.
    pub const DEFAULT: Self = Self {
        quality: QualityLevel::DEFAULT,
        lighting: QualityLevel::DEFAULT,
        filtering: "high",
        bloom: true,
        anti_aliasing: AntiAliasing::Off,
        lightmaps: LightmapQuality::DEFAULT,
        reflections: ReflectionQuality::DEFAULT,
    };
}

/// What the game loop owes the outstanding graphics request.
///
/// Derived only from engine-neutral values: the effective settings, what the
/// renderer has resident, the configuration a staged GPU install will commit
/// (`None` while the CPU preparation is still running, which snapshots the
/// request when staging starts) and the request that most recently failed to
/// apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsAction {
    /// The requested configuration is resident and nothing outstanding will
    /// replace it: no work is owed.
    Settled,
    /// An outstanding preparation targets exactly the requested configuration;
    /// let it finish.
    AwaitCommit,
    /// The requested configuration is not resident and nothing outstanding
    /// will produce it: schedule (or restart) the transition.
    Schedule,
    /// An outstanding install targets a superseded configuration while the
    /// requested configuration is already resident: cancel it instead of
    /// letting it commit an older selection.
    CancelStale,
    /// The requested configuration already failed to apply. The player's
    /// selection stands, but the same request is not retried until it changes.
    Held,
}

/// What the game loop should do about the outstanding graphics request.
///
/// Pure and total, so the transition contract is testable without a GPU:
/// `staged` is the configuration an in-flight GPU install will commit (`None`
/// when the CPU preparation has not staged its resources yet, in which case it
/// will snapshot whatever is requested when it does), and `in_flight` is true
/// while any preparation is outstanding.
///
/// The rules, in order: a stale staged install never wins over the resident
/// configuration the player asked for again; an install that matches the
/// request is awaited; a request that already failed is held; everything else
/// is scheduled.
#[must_use]
pub fn graphics_action(
    requested: GraphicsSpec,
    applied: GraphicsSpec,
    staged: Option<GraphicsSpec>,
    failed: Option<GraphicsSpec>,
    in_flight: bool,
) -> GraphicsAction {
    if requested == applied {
        return match staged {
            // An install of the configuration already resident changes
            // nothing: let it commit rather than restarting identical work.
            Some(staged_config) if staged_config == requested => GraphicsAction::AwaitCommit,
            // An install of a superseded configuration can only overwrite the
            // resident one; cancel it.
            Some(_) => GraphicsAction::CancelStale,
            None => GraphicsAction::Settled,
        };
    }
    if staged == Some(requested) {
        return GraphicsAction::AwaitCommit;
    }
    if in_flight && staged.is_none() {
        // The CPU preparation has not staged its resources yet; it will
        // snapshot the current request, so it already targets it.
        return GraphicsAction::AwaitCommit;
    }
    if failed == Some(requested) {
        return GraphicsAction::Held;
    }
    GraphicsAction::Schedule
}

/// Applies only the preset's edge cap; device and GPU budget checks belong to upload.
#[must_use]
pub fn fit_image(
    image: &crate::engine::materials::RawImage,
    level: QualityLevel,
    class: TextureClass,
) -> std::borrow::Cow<'_, crate::engine::materials::RawImage> {
    image.downscaled_to(level.budget(class)).map_or_else(
        || std::borrow::Cow::Borrowed(image),
        std::borrow::Cow::Owned,
    )
}
