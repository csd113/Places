//! Optional surface response in the linear HDR material shader.
//!
//! Normal maps perturb the shading normal in the tangent frame. Specular
//! colour and roughness describe view-dependent sheen. Texture filtering,
//! reflection routing and transparency are independent decisions. The same
//! material response applies to installed geometry and moving models.

/// Largest accepted normal-map strength multiplier.
pub const MAX_NORMAL_STRENGTH: f32 = 2.0;

/// Normal-map strength used when a material authors a normal map but no
/// explicit strength.
pub const DEFAULT_NORMAL_STRENGTH: f32 = 1.0;

/// Largest accepted specular strength (and specular colour channel).
pub const MAX_SPECULAR: f32 = 1.0;

/// Largest accepted author-facing shine value.
///
/// `shine` is the author's knob for glossiness: `0.0` is completely matte,
/// `0.5` semi-gloss and `1.0` extremely glossy. It is not a mirror — mirrors
/// are [`crate::engine::materials::ReflectionMode::Planar`], a separate behaviour.
pub const MAX_SHINE: f32 = 1.0;

/// Roughness a fully matte surface authors.
///
/// `roughness` is the shader-facing inverse of shine (`roughness = 1 - shine`)
/// where one is completely matte, so this is the upper bound
/// [`MaterialResponse::sanitized`] clamps to.
pub const MAX_ROUGHNESS: f32 = 1.0;

/// Roughness a material keeps when it authors no shine and no roughness.
///
/// It only matters to a material that also authors a specular strength — a
/// material without one has no sheen to shape — so the default is the visibly
/// glossy-but-not-mirror middle: `specular: 0.4` on its own reads as plastic,
/// and an author wanting a matte surface writes `shine: 0.0`.
pub const DEFAULT_ROUGHNESS: f32 = 0.6;

/// Shine a material keeps when it authors no shine and no roughness.
///
/// The author-facing spelling of [`DEFAULT_ROUGHNESS`]; the two are inverses
/// and pinned together by a test.
pub const DEFAULT_SHINE: f32 = 1.0 - DEFAULT_ROUGHNESS;

/// The shader-facing roughness of an author-facing shine value.
///
/// Shine is a `0.0..=1.0` scale where one is extremely glossy, so the engine's
/// internal roughness is its inverse. A non-finite value degrades to the
/// documented default rather than to a NaN the shader would spread.
#[must_use]
pub fn roughness_from_shine(shine: f32) -> f32 {
    if shine.is_finite() {
        (1.0 - shine).clamp(0.0, MAX_ROUGHNESS)
    } else {
        DEFAULT_ROUGHNESS
    }
}

/// The author-facing shine of the engine's internal roughness value.
#[must_use]
pub fn shine_from_roughness(roughness: f32) -> f32 {
    if roughness.is_finite() {
        (1.0 - roughness).clamp(0.0, MAX_SHINE)
    } else {
        DEFAULT_SHINE
    }
}

/// Default alpha cut-off of a [`AlphaMode::Cutout`] material.
pub const DEFAULT_ALPHA_CUTOFF: f32 = 0.5;

/// The response half of a material: how its surface reacts to the light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialResponse {
    /// Optional normal-map texture, as an index into the owner's texture list
    /// (the material table for level materials). `None` means the geometric
    /// normal alone.
    pub normal: Option<u32>,
    /// Multiplier applied to the normal map's decoded `xy`, `0.0..=2.0`.
    pub normal_strength: f32,
    /// Sheen colour: a scalar strength premultiplied by white, or an authored
    /// RGB. Each channel is `0.0..=1.0`; zero means no sheen at all.
    pub specular: [f32; 3],
    /// `0.0` is a mirror-tight sheen, `1.0` is fully matte; the shader-facing
    /// inverse of the author's `shine` ([`roughness_from_shine`]).
    pub roughness: f32,
    /// UV pigment response, independent of the normal/sheen quality gate.
    pub fluorescence: super::MaterialFluorescence,
}

impl MaterialResponse {
    /// No response: a material that authors no normal map and no sheen.
    pub const NONE: Self = Self {
        normal: None,
        normal_strength: DEFAULT_NORMAL_STRENGTH,
        specular: [0.0; 3],
        roughness: DEFAULT_ROUGHNESS,
        fluorescence: super::MaterialFluorescence::NONE,
    };

    /// A response with a normal map and no sheen.
    #[must_use]
    pub const fn with_normal(normal: Option<u32>, normal_strength: f32) -> Self {
        Self {
            normal,
            normal_strength,
            ..Self::NONE
        }
    }

    /// A sheen of the given strength, in white, at the given roughness.
    #[must_use]
    pub const fn with_sheen(strength: f32, roughness: f32) -> Self {
        Self {
            specular: [strength; 3],
            roughness,
            ..Self::NONE
        }
    }

    /// A sheen of the given strength, in white, at the given author-facing
    /// shine.
    #[must_use]
    pub const fn with_shine(strength: f32, shine: f32) -> Self {
        Self {
            specular: [strength; 3],
            roughness: 1.0 - shine,
            ..Self::NONE
        }
    }

    /// This response's author-facing shine: `1.0 - roughness`.
    #[must_use]
    pub fn shine(&self) -> f32 {
        shine_from_roughness(self.roughness)
    }

    /// True when the optional normal or sheen response can change a pixel.
    /// Fluorescence has an independent gate and remains live at every quality.
    ///
    /// A response without a normal map and without a sheen is exactly
    /// [`MaterialResponse::NONE`], so the draw path can skip its uniform work
    /// (and its normal-map texture fetch) for every material without a response.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.has_normal() || self.has_sheen()
    }

    /// True when a normal map is bound.
    #[must_use]
    pub const fn has_normal(&self) -> bool {
        self.normal.is_some()
    }

    /// True when the material has a sheen that can actually show.
    ///
    /// Roughness only shapes the sheen; the strength is what switches it on, so
    /// a material without a specular colour has no sheen at any roughness.
    #[must_use]
    pub fn has_sheen(&self) -> bool {
        self.specular[0] > 0.0 || self.specular[1] > 0.0 || self.specular[2] > 0.0
    }

    /// Clamps every value into its documented range, mapping non-finite input
    /// to the neutral default rather than to a NaN a shader would spread.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let channel = |value: f32| {
            if value.is_finite() {
                value.clamp(0.0, MAX_SPECULAR)
            } else {
                0.0
            }
        };
        let strength = if self.normal_strength.is_finite() {
            self.normal_strength.clamp(0.0, MAX_NORMAL_STRENGTH)
        } else {
            DEFAULT_NORMAL_STRENGTH
        };
        let roughness = if self.roughness.is_finite() {
            self.roughness.clamp(0.0, MAX_ROUGHNESS)
        } else {
            DEFAULT_ROUGHNESS
        };
        Self {
            normal: self.normal,
            normal_strength: strength,
            specular: [
                channel(self.specular[0]),
                channel(self.specular[1]),
                channel(self.specular[2]),
            ],
            roughness,
            fluorescence: self.fluorescence.sanitized(),
        }
    }
}

impl Default for MaterialResponse {
    fn default() -> Self {
        Self::NONE
    }
}

/// How a material's pixels combine with what is already in the framebuffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlphaMode {
    /// Ignore the texture's alpha channel; every texel is opaque. The default,
    /// and what every material authored before transparency existed gets.
    #[default]
    Opaque,
    /// Discard texels below the material's cut-off, write the rest opaquely.
    /// Drawn in the opaque pass with an alpha-tested fragment stage.
    Cutout,
    /// Blend the surface over the framebuffer with its alpha as coverage.
    /// Drawn in the sorted, depth-write-disabled translucent pass.
    Blend,
}

impl AlphaMode {
    /// Every mode, in report order.
    pub const ALL: [Self; 3] = [Self::Opaque, Self::Cutout, Self::Blend];

    /// Stable lowercase name, as written in the catalog and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Opaque => "opaque",
            Self::Cutout => "cutout",
            Self::Blend => "blend",
        }
    }

    /// Parses a mode name, case-insensitively. Unknown names are `None`, which
    /// the caller reports as a catalog error rather than silently ignoring.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        Self::ALL
            .into_iter()
            .find(|mode| mode.name().eq_ignore_ascii_case(trimmed))
    }

    /// True when the surface must be drawn in the translucent pass.
    #[must_use]
    pub const fn is_translucent(self) -> bool {
        matches!(self, Self::Blend)
    }

    /// True when the fragment stage must discard texels below the cut-off.
    #[must_use]
    pub const fn is_cutout(self) -> bool {
        matches!(self, Self::Cutout)
    }
}

/// The alpha half of a material: mode, opacity multiplier and cut-off.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialAlpha {
    pub mode: AlphaMode,
    /// Multiplier applied to the sampled alpha, `0.0..=1.0`.
    pub opacity: f32,
    /// Alpha below which a [`AlphaMode::Cutout`] texel is discarded.
    pub cutoff: f32,
}

impl MaterialAlpha {
    /// Fully opaque: the state of every material without alpha fields.
    pub const OPAQUE: Self = Self {
        mode: AlphaMode::Opaque,
        opacity: 1.0,
        cutoff: DEFAULT_ALPHA_CUTOFF,
    };

    /// A translucent material at the given opacity.
    #[must_use]
    pub const fn blend(opacity: f32) -> Self {
        Self {
            mode: AlphaMode::Blend,
            opacity,
            cutoff: DEFAULT_ALPHA_CUTOFF,
        }
    }

    /// True when this material draws in the translucent pass.
    #[must_use]
    pub const fn is_translucent(&self) -> bool {
        self.mode.is_translucent() && self.opacity > 0.0
    }

    /// True when this material needs the alpha-tested fragment stage.
    #[must_use]
    pub const fn is_cutout(&self) -> bool {
        self.mode.is_cutout()
    }

    /// Clamps every value into its documented range.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let unit = |value: f32, fallback: f32| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                fallback
            }
        };
        Self {
            mode: self.mode,
            opacity: unit(self.opacity, 1.0),
            cutoff: unit(self.cutoff, DEFAULT_ALPHA_CUTOFF),
        }
    }
}

impl Default for MaterialAlpha {
    fn default() -> Self {
        Self::OPAQUE
    }
}
