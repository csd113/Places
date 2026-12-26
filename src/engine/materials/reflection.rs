//! Authored reflection policy.
//!
//! A material chooses local cube sampling, a planar reflection or neither.
//! The renderer routes visible surfaces, updates captures from the live scene,
//! and combines them with eligible screen-space hits. Runtime preferences
//! control capture and sampling budgets without changing the source material.

/// Largest accepted reflection strength.
pub const MAX_REFLECTION_STRENGTH: f32 = 1.0;

/// Reflection strength a material keeps when it authors a mode but no strength.
///
/// Restrained on purpose: a marked surface should read as *reflective*, not as
/// a mirror. Content that wants a true mirror writes a higher strength.
pub const DEFAULT_REFLECTION_STRENGTH: f32 = 0.45;

/// Where a material's reflection image comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReflectionMode {
    /// No reflection at all: the default for a material that authors no
    /// reflection mode.
    #[default]
    None,
    /// Use a refreshed local cube sampled along the reflected direction.
    Probe,
    /// A real second view of the level, mirrored through the surface's own
    /// plane. Drawn once per active plane per frame and only where a material
    /// explicitly asks for it.
    Planar,
}

impl ReflectionMode {
    /// Every mode, in report order.
    pub const ALL: [Self; 3] = [Self::None, Self::Probe, Self::Planar];

    /// Stable lowercase name, as written in the catalog and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Probe => "probe",
            Self::Planar => "planar",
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

    /// True when this mode samples anything.
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }

    /// True when this mode needs the planar reflection pass.
    #[must_use]
    pub const fn is_planar(self) -> bool {
        matches!(self, Self::Planar)
    }
}

/// The reflection half of a material.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialReflection {
    pub mode: ReflectionMode,
    /// `0.0..=1.0`, folded into the reflected colour on top of the material's
    /// specular weight.
    pub strength: f32,
}

impl MaterialReflection {
    /// No reflection: a material that authors no reflection mode.
    pub const NONE: Self = Self {
        mode: ReflectionMode::None,
        strength: 0.0,
    };

    /// A reflection of the given mode and strength.
    #[must_use]
    pub const fn new(mode: ReflectionMode, strength: f32) -> Self {
        Self { mode, strength }
    }

    /// True when this reflection can change a pixel.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.mode.is_active() && self.strength > 0.0
    }

    /// True when the reflection needs the per-frame planar pass.
    #[must_use]
    pub const fn is_planar(&self) -> bool {
        self.is_active() && self.mode.is_planar()
    }

    /// Clamps every value into its documented range.
    #[must_use]
    pub const fn sanitized(self) -> Self {
        let strength = if self.strength.is_finite() {
            self.strength.clamp(0.0, MAX_REFLECTION_STRENGTH)
        } else {
            0.0
        };
        Self {
            mode: self.mode,
            strength,
        }
    }
}

impl Default for MaterialReflection {
    fn default() -> Self {
        Self::NONE
    }
}
