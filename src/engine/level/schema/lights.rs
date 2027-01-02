//! Light sources, fixture mounting, switches and animated emission.

use crate::engine::level::EventBindingDef;
use crate::engine::lighting::{DEFAULT_LIGHT_COLOR, LightColor};
use serde::{Deserialize, Serialize};

/// Ordinary non-emissive material on a fluorescent panel's metal troffer.
/// The luminous diffuser keeps its separate fitted fixture-sheet slot.
pub const FLUORESCENT_PANEL_HOUSING_MATERIAL: &str = "core:fluorescent_panel_housing";

/// A fixture face is addressed by its authored ordinal in the level, just
/// like a model diffuser and its circuit controller.
///
/// Two lights can share a texture without coupling their colour or emission.
#[must_use]
pub fn fixture_face_material_index(fixture_index: usize) -> u32 {
    u32::try_from(fixture_index).unwrap_or(u32::MAX)
}

/// Where a light fixture is mounted inside its room.
///
/// The level's `ceiling_lights` array holds every fixture, including
/// wall-mounted ones, which author `"mount": "wall"` plus a world-space `y`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LightMount {
    /// Ceiling-mounted; the fixture hangs just below the room's ceiling and
    /// `y` is derived, not authored.
    #[default]
    Ceiling,
    /// Wall-mounted at the authored world `y`, facing `rotation_degrees`.
    Wall,
}

/// How a ceiling fixture resolves its horizontal position at level load.
///
/// Ceiling appearance is a world-space material tile: the sheet repeats every
/// `tile_metres` from the world origin, and the artwork paints its panel grid
/// at `grid_metres` (four 1 m panels inside the office's 2 m tile, for
/// example). A fluorescent panel that does not sit on the panel grid crosses
/// the T-bar, which reads as a misplaced fitting rather than a built one — so
/// grid alignment is the default and snaps a panel's centre to the nearest
/// panel centre. Levels that want exact authored coordinates (an off-grid
/// installation, a prop-backed look) author `"align": "none"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FixtureAlign {
    /// Snap onto the ceiling material's tile grid (the default).
    #[default]
    Grid,
    /// Keep the authored `x`/`z` exactly.
    None,
}

/// Ceiling or wall light fixture. Brightness controls emitted power.
/// The optional linear RGB colour tints illumination and the diffuser.
/// The housing uses its own material.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LightFixtureDef {
    /// Stable per-instance id, distinct from the shared `fixture` catalog id.
    ///
    /// Omitted means the deterministic default `<fixture short name>_<n>`,
    /// counted like [`PropDef::id`](crate::engine::level::PropDef::id). The id names the fixture for duplicate
    /// validation and for `toggle` actions on [`Self::switchable`] fixtures.
    #[serde(default)]
    pub id: Option<String>,
    pub fixture: String,
    pub x: f32,
    pub z: f32,
    #[serde(default)]
    pub rotation_degrees: f32,
    #[serde(default)]
    pub brightness: Option<f32>,
    /// Optional linear colour override for this fixture.
    #[serde(default)]
    pub color: Option<LightColor>,
    /// Horizontal alignment applied at load; omitted means
    /// [`FixtureAlign::Grid`].
    ///
    /// Grid alignment only moves grid-panel fixtures (the office fluorescent
    /// family) under a flat ceiling; it snaps `x`/`z` to the ceiling
    /// material's visible panel centres and leaves every other field
    /// untouched. See [`LevelDef::align_ceiling_fixtures`](crate::engine::level::LevelDef::align_ceiling_fixtures).
    #[serde(default)]
    pub align: FixtureAlign,
    /// Ceiling (default) or wall mounting.
    #[serde(default)]
    pub mount: LightMount,
    /// World mounting-plane Y. Required for wall fixtures; an explicit ceiling
    /// fixture Y selects its storey and is preserved. Omission hangs the fixture
    /// just below the resolved room ceiling.
    #[serde(default)]
    pub y: Option<f32>,
    /// Distance at which the light reaches zero, in metres. Omitted means
    /// [`crate::engine::lighting::DEFAULT_LIGHT_RANGE_M`] (the historical pool radius).
    #[serde(default)]
    pub range: Option<f32>,
    /// Falloff curve; omitted means `smooth` (the historical pool curve).
    #[serde(default)]
    pub falloff: Option<crate::engine::lighting::LightFalloff>,
    /// Whether the fixture emits environmental light. A decorative
    /// diffuser can remain visibly emissive with this flag off.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Pool round/wall fixtures focus light by default; `false` opts out.
    /// Other fixture families cannot opt in, including fluorescent panels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caustics: Option<bool>,
    /// Independent emissive strength for the fixture's visible face.
    ///
    /// Omitted means the face glows with the fixture's own `brightness`, the
    /// historical behaviour. Authoring it decouples the two sides of the
    /// fixture: a dying tube can read fully bright while casting its dim light,
    /// and a screen-like face can glow without its light being raised to match.
    /// The value drives only the material emission; illumination always comes
    /// from `brightness` (and only while `enabled`).
    #[serde(default)]
    pub emission: Option<f32>,
    /// Whether a map action can switch this fixture on and off at runtime.
    ///
    /// The circuit controls emitted radiance and the visible fixture together.
    /// Disabled light sources can still have a separately authored glow.
    #[serde(default)]
    pub switchable: bool,
    /// Optional circuit shared by fixtures that always switch together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub switch_group: Option<String>,
    /// Compatibility metadata retained for lossless source round trips.
    #[serde(default)]
    pub static_switch: StaticSwitchMode,
    /// Legacy presentation preference. All live quality levels follow the circuit.
    #[serde(default)]
    pub hold_in_static: bool,
    /// Ultraviolet excitation, separate from visible RGB and face emission.
    #[serde(default)]
    pub ultraviolet: f32,
    /// What this fixture's events do.
    #[serde(default)]
    pub bindings: Vec<EventBindingDef>,
}

/// Source-compatible circuit metadata. Runtime switching always follows gameplay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StaticSwitchMode {
    #[default]
    Disabled,
    Prepared,
}

impl LightFixtureDef {
    /// Whether the fixture family supports water caustics.
    #[must_use]
    pub fn supports_caustics(&self) -> bool {
        crate::engine::lighting::fixture_profile(&self.fixture).supports_caustics()
    }

    /// Resolved source eligibility, independent of current enabled state.
    #[must_use]
    pub fn caustics(&self) -> bool {
        self.supports_caustics() && self.caustics.unwrap_or(true)
    }

    /// Actual retained source count, including disabled fixture apertures.
    #[must_use]
    pub fn source_count(&self) -> usize {
        if crate::engine::lighting::fixture_profile(&self.fixture)
            .paired_emitter_offset_y()
            .is_some()
        {
            2
        } else {
            1
        }
    }

    /// Authored fixture intensity, sanitised for rendering.
    ///
    /// * omitted (or `NaN`) -> `1.0`, the standard fixture;
    /// * negative -> `0.0` (no output) rather than invalid negative lighting;
    /// * non-finite -> the finite [`MAX_LIGHT_INTENSITY`](crate::engine::lighting::MAX_LIGHT_INTENSITY) or `0.0`.
    ///
    /// Environmental output is independent of the visible diffuser.
    #[must_use]
    pub fn intensity(&self) -> f32 {
        self.brightness
            .map_or(1.0, crate::engine::lighting::sanitize_intensity)
    }

    /// Authored emissive strength of the fixture's visible face.
    ///
    /// Defaults to the fixture's own [`Self::intensity`], so an existing level
    /// keeps its appearance; an authored value lets the face read at a
    /// different brightness from the light the fixture casts.
    #[must_use]
    pub fn emission_intensity(&self) -> f32 {
        self.emission.map_or_else(
            || self.intensity(),
            |value| {
                if value.is_finite() {
                    value.clamp(0.0, crate::engine::materials::MAX_EMISSION_INTENSITY)
                } else if value.is_sign_positive() {
                    crate::engine::materials::MAX_EMISSION_INTENSITY
                } else {
                    0.0
                }
            },
        )
    }

    /// Visible diffuser radiance before power and animation controls.
    #[must_use]
    pub fn face_radiance(&self) -> [f32; 3] {
        let strength = self.emission_intensity();
        self.emitted_color()
            .to_array()
            .map(|channel| channel * strength)
    }

    /// Emitted light colour, sanitised for rendering.
    /// Omitted uses the selected fixture's default; authored channels are clamped
    /// into `[0, 1]` and non-finite channels emit nothing (see
    /// [`LightColor::sanitized`]). This is the single source of truth for the
    /// coloured environmental illumination and the fixture's luminous face.
    #[must_use]
    pub fn emitted_color(&self) -> LightColor {
        self.color
            .unwrap_or_else(|| {
                crate::engine::lighting::fixture_profile(&self.fixture).default_color()
            })
            .sanitized()
    }

    /// Authored range, or the selected fixture's default when omitted.
    #[must_use]
    pub fn range(&self) -> f32 {
        self.range
            .filter(|value| value.is_finite() && *value > 0.0)
            .map_or_else(
                || crate::engine::lighting::fixture_profile(&self.fixture).default_range(),
                |value| {
                    value.clamp(
                        crate::engine::lighting::MIN_LIGHT_RANGE_M,
                        crate::engine::lighting::MAX_LIGHT_RANGE_M,
                    )
                },
            )
    }

    /// Authored falloff curve, or the documented default when omitted.
    #[must_use]
    pub fn falloff(&self) -> crate::engine::lighting::LightFalloff {
        self.falloff.unwrap_or_default()
    }
}

/// Authoring-level shape name of a prop-attached light.
///
/// The serialized form is flat — `{"shape": "rect", "half_width": 0.3, ...}` —
/// so a level stays readable and the validator can report one field at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LightShapeKind {
    /// A single point: an indicator LED, a small lamp.
    #[default]
    Point,
    /// A flat panel: a screen, a sign face, a diffuser.
    Rect,
    /// A tube: a fluorescent batten, a neon strip.
    Line,
}

/// One generic light attached to a placed object.
///
/// This is how an object — a vending machine, a TV, an arcade cabinet, a
/// future glowing prop — owns illumination without a new hardcoded light
/// family: the light's shape and numbers live here, and its position is an
/// offset in the prop's own local frame. Emission stays a separate property of
/// the object's material; a light authored here is the only way a prop
/// illuminates anything.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightDef {
    /// Shape of the emitting surface; defaults to `point`.
    #[serde(default)]
    pub shape: LightShapeKind,
    /// Half-extent along the local X axis, in metres (`rect` only).
    #[serde(default)]
    pub half_width: Option<f32>,
    /// Half-extent along the local Z axis, in metres (`rect` only).
    #[serde(default)]
    pub half_depth: Option<f32>,
    /// Total length along the local X axis, in metres (`line` only).
    #[serde(default)]
    pub length: Option<f32>,
    /// Position of the light's centre in the object's local frame, in metres.
    #[serde(default)]
    pub offset: [f32; 3],
    /// Yaw of the light's shape about Y, relative to the object, in degrees.
    #[serde(default)]
    pub rotation_degrees: f32,
    /// Emitted colour; omitted means [`DEFAULT_LIGHT_COLOR`].
    #[serde(default)]
    pub color: Option<LightColor>,
    /// Authored intensity; `brightness` is accepted as an alias. Omitted means
    /// the standard fixture strength (`1.0`).
    #[serde(default, alias = "brightness")]
    pub intensity: Option<f32>,
    /// Distance at which the light reaches zero, in metres. Omitted means
    /// [`crate::engine::lighting::DEFAULT_LIGHT_RANGE_M`].
    #[serde(default)]
    pub range: Option<f32>,
    /// Falloff curve; omitted means `smooth`.
    #[serde(default)]
    pub falloff: Option<crate::engine::lighting::LightFalloff>,
    /// Whether the light illuminates at all; defaults to `true`.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Generic sources opt in explicitly; omitted means no water caustics.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caustics: Option<bool>,
}

impl LightDef {
    /// Validate an authored attached-light set before placement or compilation.
    pub(crate) fn validate_attached(
        lights: &[Self],
        owner: impl std::fmt::Display,
    ) -> Result<(), String> {
        if lights.len() > MAX_PROP_LIGHTS {
            return Err(format!(
                "{owner} declares {} attached lights; the limit is {}",
                lights.len(),
                MAX_PROP_LIGHTS
            ));
        }
        for (j, light) in lights.iter().enumerate() {
            if !light.offset.iter().all(|value| value.is_finite())
                || !light.rotation_degrees.is_finite()
            {
                return Err(format!(
                    "{owner} light {j} offset and rotation must be finite numbers"
                ));
            }
            if let Some(intensity) = light.intensity
                && !(intensity.is_finite() && intensity >= 0.0)
            {
                return Err(format!(
                    "{owner} light {j} intensity must be a finite number that is not negative"
                ));
            }
            if let Some(color) = light.color
                && !color.is_valid()
            {
                return Err(format!(
                    "{owner} light {j} colour channels must be finite numbers between 0 and {}",
                    crate::engine::lighting::MAX_LIGHT_COLOR
                ));
            }
            if let Some(range) = light.range
                && !(range.is_finite() && range > 0.0)
            {
                return Err(format!(
                    "{owner} light {j} range must be a positive finite number of metres"
                ));
            }
            if !light.shape().is_valid() {
                return Err(format!(
                    "{owner} light {j} has malformed {} dimensions; every extent must be \
                     finite, positive and within the engine caps",
                    light.shape().name()
                ));
            }
        }
        Ok(())
    }

    /// The engine-level shape this authored light describes.
    #[must_use]
    pub fn shape(&self) -> crate::engine::lighting::LightShape {
        match self.shape {
            LightShapeKind::Point => crate::engine::lighting::LightShape::Point,
            LightShapeKind::Rect => crate::engine::lighting::LightShape::Rect {
                half_width: self.half_width.unwrap_or(0.0),
                half_depth: self.half_depth.unwrap_or(0.0),
            },
            LightShapeKind::Line => crate::engine::lighting::LightShape::Line {
                length: self.length.unwrap_or(0.0),
            },
        }
    }

    /// Authored intensity, sanitised exactly like a fixture's `brightness`.
    #[must_use]
    pub fn intensity(&self) -> f32 {
        self.intensity
            .map_or(1.0, crate::engine::lighting::sanitize_intensity)
    }

    /// Finite, bounded source colour.
    #[must_use]
    pub fn emitted_color(&self) -> LightColor {
        self.color.unwrap_or(DEFAULT_LIGHT_COLOR).sanitized()
    }

    /// Authored range, or the documented default when omitted.
    #[must_use]
    pub fn range(&self) -> f32 {
        self.range
            .filter(|value| value.is_finite() && *value > 0.0)
            .map_or(crate::engine::lighting::DEFAULT_LIGHT_RANGE_M, |value| {
                value.clamp(
                    crate::engine::lighting::MIN_LIGHT_RANGE_M,
                    crate::engine::lighting::MAX_LIGHT_RANGE_M,
                )
            })
    }

    /// Authored falloff curve, or the documented default when omitted.
    #[must_use]
    pub fn falloff(&self) -> crate::engine::lighting::LightFalloff {
        self.falloff.unwrap_or_default()
    }

    /// This authored light as an engine-level source at a resolved world
    /// position, with every value sanitised.
    ///
    /// `scale` is the owning object's scale: it scales the emitter's shape and
    /// (at the call site) its offset, exactly as object geometry scales.
    #[must_use]
    pub fn to_source(
        &self,
        position: [f32; 3],
        rotation_degrees: f32,
        scale: f32,
    ) -> crate::engine::lighting::LightSource {
        crate::engine::lighting::LightSource {
            shape: self.shape().scaled(scale),
            position,
            rotation_degrees,
            color: self.emitted_color(),
            intensity: self.intensity(),
            range: self.range(),
            falloff: self.falloff(),
            enabled: self.enabled,
            caustics: self.caustics.unwrap_or(false),
        }
    }
}

/// Default for the `enabled` field of lights and fixtures.
const fn default_enabled() -> bool {
    true
}

/// Largest authored light array on one prop.
pub const MAX_PROP_LIGHTS: usize = 16;

/// Authored local-source ceiling including disabled sources. Scene admission
/// also checks GPU storage, cluster dimensions and transfer requirements.
pub const MAX_LEVEL_LIGHT_SOURCES: u64 = 1_000_000;

/// One animated emission a level declares, by material or fixture asset id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnimatedEmissionDef {
    /// Material or fixture asset whose emissive term animates. Unused IDs do
    /// nothing; a fixture ID animates every matching placement's luminous face.
    pub material: String,
    /// `pulse` or `flicker`. Defaults to `pulse`.
    #[serde(default)]
    pub effect: Option<String>,
    /// Cycles per second; the effect's own default when absent.
    #[serde(default)]
    pub hz: Option<f32>,
    /// How far the emission may fall below its authored value.
    #[serde(default)]
    pub depth: Option<f32>,
    /// Phase offset in cycles, so two signs do not breathe in lockstep.
    #[serde(default)]
    pub phase: Option<f32>,
}
