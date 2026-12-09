//! One resolution path for authored presentation locks against player settings.
//!
//! A map may lock visual style, texture filtering, both or neither. The
//! locked value wins only while that map is loaded; the player's saved value
//! is never changed. Every consumer (menus, solo play, LAN host and guests,
//! native editor playtest) resolves through [`resolve`].

use crate::engine::level::{PresentationLocks, TextureFilteringLock, VisualStyleLock};
use crate::game::settings::{Settings, VisualStyle};

/// The presentation a running world should use right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectivePresentation {
    /// The style whose shader value reaches the renderer.
    pub visual_style: VisualStyle,
    /// Canonical filtering name (`"low"`, `"medium"` or `"high"`).
    pub texture_filtering: &'static str,
    /// True when the loaded map, not the player, selected the style.
    pub visual_style_locked: bool,
    /// True when the loaded map, not the player, selected filtering.
    pub texture_filtering_locked: bool,
}

/// Resolves one player's settings against the current map's locks.
///
/// An unlocked field returns the player's own persisted value. A lock returns
/// the authored value even when it is Standard or High; omission is the only
/// unlocked state.
#[must_use]
pub fn resolve(settings: &Settings, locks: PresentationLocks) -> EffectivePresentation {
    EffectivePresentation {
        visual_style: locks
            .visual_style
            .map_or(settings.visual_style, visual_style),
        texture_filtering: locks.texture_filtering.map_or_else(
            || settings.texture_filtering_preset(),
            TextureFilteringLock::name,
        ),
        visual_style_locked: locks.visual_style.is_some(),
        texture_filtering_locked: locks.texture_filtering.is_some(),
    }
}

const fn visual_style(style: VisualStyleLock) -> VisualStyle {
    match style {
        VisualStyleLock::Standard => VisualStyle::Standard,
        VisualStyleLock::Crt => VisualStyle::Crt,
        VisualStyleLock::Legacy => VisualStyle::Legacy,
        VisualStyleLock::Vhs => VisualStyle::Vhs,
    }
}
