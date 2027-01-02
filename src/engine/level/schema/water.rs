//! Water volume footprints, material defaults and caustics.

use super::default_true;
use crate::engine::level::WaterMotionDef;
use serde::{Deserialize, Serialize};

/// The footprint shape of one authored water volume.
///
/// `rect` is the historical rectangular footprint from `width` × `depth`.
/// `circle` is a disc of `radius` inscribed in its bounding box: `x`/`z` stay
/// the minimum corner of that box, so the centre is `(x + radius, z + radius)`
/// and the footprint spans `x..x + 2 * radius`. The disc is what the surface
/// draws and what the controller samples, so a circle has no invisible square
/// swimming area.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaterShape {
    /// A rectangular footprint: `width` × `depth` from the `x`/`z` corner.
    #[default]
    Rect,
    /// A circular footprint: a disc of `radius` around the bounding box centre.
    Circle,
}

/// Installed lapping and contact sounds, independent of the visible material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaterSoundProfile {
    QuietPool,
}

/// One body of water: a footprint, a horizontal surface and the vertical
/// extent below it. The footprint is a rectangle (`shape: "rect"`, the
/// default) or a disc (`shape: "circle"`).
///
/// The volume is the authoring form of the engine's water feature. The surface
/// is drawn from the `material` (default [`DEFAULT_WATER_MATERIAL`]); the same
/// footprint and surface height are what the player controller samples to
/// decide between walking, wading and swimming, so what an author draws is
/// exactly what the player swims in.
///
/// `x`/`z` are always the minimum corner of the footprint's bounding box
/// (normalised, like a floor region): a rectangle spans `x..x + width`, and a
/// circle is the disc of `radius` inscribed in `x..x + 2 * radius`. A circle
/// may omit `width`/`depth`; if authored they must equal `2 * radius` (they
/// are the bounding box) or the volume is rejected.
///
/// `surface_y` is an absolute world height, like a fixture's `y`, so a pool
/// whose water level should sit below its deck can say so directly. `bottom_y`
/// is optional metadata for the volume's depth; the physics floor under the
/// water is always the level's own walkable floor, so a volume never needs to
/// describe geometry it does not own.
///
/// ```json
/// { "x": 8.0, "z": 10.0, "width": 12.0, "depth": 6.0,
///   "surface_y": -1.65, "bottom_y": -3.0 }
/// ```
/// ```json
/// { "shape": "circle", "x": 8.0, "z": 10.0, "radius": 2.5,
///   "surface_y": -1.65, "bottom_y": -3.0 }
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaterVolumeDef {
    /// Omit to keep the ordinary water sounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sound_profile: Option<WaterSoundProfile>,
    /// Footprint shape; defaults to the historical `rect`.
    #[serde(default)]
    pub shape: WaterShape,
    /// Minimum X of the footprint's bounding box.
    pub x: f32,
    /// Minimum Z of the footprint's bounding box.
    pub z: f32,
    /// Rectangle extent along X, `> 0`. Required for `rect`; for `circle`
    /// omitted, or exactly `2 * radius`.
    #[serde(default)]
    pub width: Option<f32>,
    /// Rectangle extent along Z, `> 0`. Required for `rect`; for `circle`
    /// omitted, or exactly `2 * radius`.
    #[serde(default)]
    pub depth: Option<f32>,
    /// Circle radius in metres, `> 0`. Required for `circle`, rejected for
    /// `rect`.
    #[serde(default)]
    pub radius: Option<f32>,
    /// World Y of the free surface.
    pub surface_y: f32,
    /// World Y of the volume's bottom; `None` resolves the lowest walkable
    /// floor under the footprint and falls back to `surface_y - 2.0`.
    #[serde(default)]
    pub bottom_y: Option<f32>,
    /// Surface material id; `None` uses [`DEFAULT_WATER_MATERIAL`].
    #[serde(default)]
    pub material: Option<String>,
    /// Effective opacity of the surface, `0.0..=1.0`. `None` uses
    /// [`DEFAULT_WATER_OPACITY`]; an authored value overrides the material.
    #[serde(default)]
    pub opacity: Option<f32>,
    /// Additional absorption per vertical metre. Zero preserves the authored
    /// surface opacity; positive values reduce basin transmission with depth.
    #[serde(default)]
    pub attenuation_per_metre: f32,
    /// Presentation controls for source-lit caustics beneath this volume.
    #[serde(default)]
    pub caustics: CausticsDef,
    /// Ripple presentation and horizontal fluid velocity, independent of light.
    #[serde(default, skip_serializing_if = "WaterMotionDef::is_default")]
    pub motion: WaterMotionDef,
    /// Whether the player swims in this volume. `false` keeps it decorative:
    /// the surface draws and the player walks or falls through it normally.
    #[serde(default = "default_true")]
    pub swimming: bool,
}

impl WaterVolumeDef {
    pub(crate) fn instance_id(index: usize) -> String {
        format!("water_{}", index.saturating_add(1))
    }

    /// Footprint as `(x0, x1, z0, z1)`, normalised.
    ///
    /// A rectangle's fallback `0.0` extent or a circle's fallback `0.0` radius
    /// is a malformed volume the loader rejects; resolution skips a degenerate
    /// footprint so it can never draw or answer a query.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let (width, depth) = match self.shape {
            WaterShape::Rect => (self.width.unwrap_or(0.0), self.depth.unwrap_or(0.0)),
            WaterShape::Circle => {
                let diameter = 2.0 * self.radius.unwrap_or(0.0);
                (diameter, diameter)
            }
        };
        (
            self.x.min(self.x + width),
            self.x.max(self.x + width),
            self.z.min(self.z + depth),
            self.z.max(self.z + depth),
        )
    }

    /// True when `(x, z)` lies inside the footprint: the rectangle, or the
    /// disc of [`WaterVolumeDef::radius`] around the bounding box centre.
    ///
    /// A circle's rim is the wall line and is **dry**: membership is strictly
    /// inside the radius, so the four axis extremes of the bounding box are not
    /// water the way a square's edges would be.
    #[must_use]
    pub fn contains(&self, x: f32, z: f32) -> bool {
        if !x.is_finite() || !z.is_finite() {
            return false;
        }
        let (x0, x1, z0, z1) = self.bounds();
        match self.shape {
            WaterShape::Rect => x >= x0 && x <= x1 && z >= z0 && z <= z1,
            WaterShape::Circle => {
                let radius = 0.5 * (x1 - x0);
                let dx = x - f32::midpoint(x0, x1);
                let dz = z - f32::midpoint(z0, z1);
                dx.mul_add(dx, dz * dz) < radius * radius
            }
        }
    }

    /// Surface material id: the authored one, or [`DEFAULT_WATER_MATERIAL`].
    #[must_use]
    pub fn material_id(&self) -> &str {
        self.material.as_deref().unwrap_or(DEFAULT_WATER_MATERIAL)
    }

    /// Effective surface opacity, sanitised to `0.0..=1.0`.
    #[must_use]
    pub const fn opacity(&self) -> f32 {
        match self.opacity {
            Some(opacity) if opacity.is_finite() => opacity.clamp(0.0, 1.0),
            _ => DEFAULT_WATER_OPACITY,
        }
    }
}

/// Fan segments one circular water surface draws with.
///
/// With 48 segments, a circular surface looks round without using much of the
/// level's geometry budget. A fixed count also gives an authored circle the
/// same vertices every time.
pub(in crate::engine) const WATER_DISC_SEGMENTS: usize = 48;

/// The material a water volume draws with when it names none.
pub const DEFAULT_WATER_MATERIAL: &str = "core:water_pool_01";

/// Effective surface opacity of a water volume that names none.
///
/// Opaque enough to read as a distinct surface, translucent enough that the
/// basin floor and walls stay visible through it.
pub const DEFAULT_WATER_OPACITY: f32 = 0.62;

/// Per-water modulation of eligible incident light; this creates no emission.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CausticsDef {
    /// Linear RGB multiplier, each channel in `0..=1`.
    #[serde(default = "default_caustics_tint")]
    pub tint: [f32; 3],
    /// Animation speed multiplier in `0..=8`; zero holds the pattern still.
    #[serde(default = "default_caustics_speed")]
    pub speed: f32,
    /// Focus strength in `0..=1`; zero disables caustics for this water.
    #[serde(default = "default_caustics_strength")]
    pub strength: f32,
}

const fn default_caustics_tint() -> [f32; 3] {
    [1.0; 3]
}

const fn default_caustics_speed() -> f32 {
    1.35
}

const fn default_caustics_strength() -> f32 {
    0.24
}

impl Default for CausticsDef {
    fn default() -> Self {
        Self {
            tint: default_caustics_tint(),
            speed: default_caustics_speed(),
            strength: default_caustics_strength(),
        }
    }
}

impl CausticsDef {
    /// All authored controls are finite and inside the supported bounds.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.tint
            .iter()
            .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
            && self.speed.is_finite()
            && (0.0..=8.0).contains(&self.speed)
            && self.strength.is_finite()
            && (0.0..=1.0).contains(&self.strength)
    }
}
