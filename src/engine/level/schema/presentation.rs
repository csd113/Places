//! Authored presentation and texture filtering locks.

use serde::{Deserialize, Serialize};

/// One authored visual-style lock.
///
/// `Standard` is an explicit lock too: only an omitted value leaves the
/// player's own visual style in charge. Values match the player setting so a
/// package and the renderer share one vocabulary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualStyleLock {
    /// The ordinary graded image.
    #[default]
    Standard,
    /// Curved-screen scanline treatment.
    Crt,
    /// The older degraded image treatment.
    Legacy,
    /// The VHS tape treatment.
    Vhs,
}

impl VisualStyleLock {
    /// Stable persisted name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Crt => "crt",
            Self::Legacy => "legacy",
            Self::Vhs => "vhs",
        }
    }

    /// Player-facing label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Crt => "CRT",
            Self::Legacy => "Legacy",
            Self::Vhs => "VHS",
        }
    }

    /// Value the post-process style uniform consumes.
    #[must_use]
    pub const fn shader_value(self) -> f32 {
        match self {
            Self::Standard => 0.0,
            Self::Crt => 1.0,
            Self::Legacy => 2.0,
            Self::Vhs => 3.0,
        }
    }
}

/// One authored texture-filtering lock.
///
/// The three values are the existing player-facing presets. Omission, not
/// `High`, is the unlocked state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextureFilteringLock {
    /// 4x requested anisotropy.
    Low,
    /// 8x requested anisotropy.
    Medium,
    /// The default: 16x requested anisotropy.
    #[default]
    High,
}

impl TextureFilteringLock {
    /// Every value in player-facing order.
    pub const ALL: [Self; 3] = [Self::Low, Self::Medium, Self::High];

    /// Stable persisted name shared with the player setting.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// A map's independent presentation locks.
///
/// An empty value preserves the player's saved settings. Each field is
/// independent: a map may lock style, filtering, both or neither. This value
/// is authored data, never a player preference, so applying it never writes
/// `settings.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PresentationLocks {
    /// Locked visual style, or the player's own when omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visual_style: Option<VisualStyleLock>,
    /// Locked texture filtering, or the player's own when omitted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub texture_filtering: Option<TextureFilteringLock>,
}

impl PresentationLocks {
    /// True when neither option is controlled by the map.
    #[must_use]
    pub const fn is_unlocked(&self) -> bool {
        self.visual_style.is_none() && self.texture_filtering.is_none()
    }
}
