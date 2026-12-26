//! Material emission controls how bright the surface appears.
//!
//! Linear colour, strength and optional texture masks feed the HDR material
//! pass. A separate emitter supplies direct illumination. Indirect transport
//! can also pick up eligible emissive surfaces at a ray hit. Fixture faces
//! retain their own fitted texture and controllable radiance.

/// Largest accepted emissive colour channel.
pub const MAX_EMISSION_COLOR: f32 = 1.0;

/// Largest authored emissive intensity multiplier.
pub const MAX_EMISSION_INTENSITY: f32 = 8.0;

/// Emissive intensity used when a material authors an emissive colour but no
/// explicit intensity.
pub const DEFAULT_EMISSION_INTENSITY: f32 = 1.0;

/// A material's emission: colour, strength and optional mask.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialEmission {
    /// Emissive colour, each channel between zero and [`MAX_EMISSION_COLOR`].
    pub color: [f32; 3],
    /// Scalar multiplier between zero and [`MAX_EMISSION_INTENSITY`].
    pub intensity: f32,
    /// Optional emissive mask, expressed as an index into whichever texture
    /// table the owner uses (the material table for level materials, the model
    /// texture list for GLB props). `None` means the surface's own texture
    /// shapes the emission.
    pub mask: Option<u32>,
}

impl MaterialEmission {
    /// A non-emissive material: the default for every material that does not
    /// author emission, and the state old assets keep.
    pub const NONE: Self = Self {
        color: [0.0, 0.0, 0.0],
        intensity: 0.0,
        mask: None,
    };

    /// An unmasked emissive colour at the given intensity.
    #[must_use]
    pub const fn new(color: [f32; 3], intensity: f32) -> Self {
        Self {
            color,
            intensity,
            mask: None,
        }
    }

    /// The same emission restricted to a mask texture.
    #[must_use]
    pub const fn with_mask(self, mask: Option<u32>) -> Self {
        Self { mask, ..self }
    }

    /// True when the material actually emits: a positive strength on a colour
    /// that is not black.
    #[must_use]
    pub const fn is_emissive(&self) -> bool {
        self.intensity > 0.0 && (self.color[0] > 0.0 || self.color[1] > 0.0 || self.color[2] > 0.0)
    }

    /// The value a renderer uploads: colour premultiplied by intensity.
    #[must_use]
    pub const fn effective_color(&self) -> [f32; 3] {
        [
            self.color[0] * self.intensity,
            self.color[1] * self.intensity,
            self.color[2] * self.intensity,
        ]
    }

    /// Clamps every value into the documented range, mapping non-finite input
    /// to "no emission" rather than to a NaN a shader would spread.
    #[must_use]
    pub fn sanitized(self) -> Self {
        let channel = |value: f32| {
            if value.is_finite() {
                value.clamp(0.0, MAX_EMISSION_COLOR)
            } else {
                0.0
            }
        };
        let intensity = if self.intensity.is_finite() {
            self.intensity.clamp(0.0, MAX_EMISSION_INTENSITY)
        } else if self.intensity.is_sign_positive() {
            MAX_EMISSION_INTENSITY
        } else {
            0.0
        };
        Self {
            color: [
                channel(self.color[0]),
                channel(self.color[1]),
                channel(self.color[2]),
            ],
            intensity,
            mask: self.mask,
        }
    }
}

impl Default for MaterialEmission {
    fn default() -> Self {
        Self::NONE
    }
}
