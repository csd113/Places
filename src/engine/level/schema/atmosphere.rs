//! Global light, sky, local and ground fog, and the faces of void walls.

use super::{bool_is_true, default_true};
use crate::engine::level::{ArchitectureBox, CelestialVisualDef};
use serde::{Deserialize, Serialize};

/// Largest accepted sky brightness multiplier.
pub const MAX_SKY_BRIGHTNESS: f32 = 4.0;

/// Largest accepted sky ambient radiance.
pub const MAX_SKY_AMBIENT: f32 = 1.0;

/// Bounded authoring budget for map-wide directional sources.
pub const MAX_GLOBAL_ILLUMINATORS: usize = 8;

/// A static source at infinity, optionally sharing its direction with artwork.
///
/// Direction is light travel: negative Y means a source above the map.
/// Diffuse environment fill remains independent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalIlluminatorDef {
    pub id: String,
    #[serde(default)]
    pub kind: GlobalIlluminatorKind,
    pub direction: [f32; 3],
    #[serde(default = "default_global_color")]
    pub color: [f32; 3],
    #[serde(default = "default_sky_brightness")]
    pub intensity: f32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub cast_shadows: bool,
    #[serde(default = "default_true")]
    /// Original source field for inclusion in scene lighting. The file key
    /// stays stable across authored projects and source-bearing exports.
    pub bake: bool,
    /// Full angular diameter of the source, degrees (0 = hard shadow).
    #[serde(default = "default_global_angular_size")]
    pub angular_size_degrees: f32,
    /// Sun defaults on; generic directional sources opt in; moon never focuses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caustics: Option<bool>,
    /// Opt-in fitted sun/moon image, located by this source's light direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visual: Option<CelestialVisualDef>,
}

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GlobalIlluminatorKind {
    #[default]
    Directional,
    Sun,
    Moon,
}

const fn default_global_color() -> [f32; 3] {
    [1.0; 3]
}
const fn default_global_angular_size() -> f32 {
    0.5
}

impl GlobalIlluminatorDef {
    /// Resolved source eligibility, independent of current enabled state.
    #[must_use]
    pub fn caustics(&self) -> bool {
        self.kind != GlobalIlluminatorKind::Moon
            && self
                .caustics
                .unwrap_or(self.kind == GlobalIlluminatorKind::Sun)
    }

    /// Validate untrusted authoring data before normalization or baking.
    /// # Errors
    /// Returns a named error for malformed ids, vectors, colour or energy.
    pub fn validate(&self) -> Result<(), String> {
        if self.kind == GlobalIlluminatorKind::Moon && self.caustics == Some(true) {
            return Err(format!(
                "global illuminator `{}` is a moon and cannot enable caustics",
                self.id
            ));
        }
        if let Some(visual) = &self.visual {
            visual.validate()?;
            if self.kind == GlobalIlluminatorKind::Directional || !self.bake {
                return Err(format!(
                    "global illuminator `{}` visual requires kind sun/moon and scene lighting enabled (`bake` in source)",
                    self.id
                ));
            }
        }
        let valid_direction = self.direction.iter().all(|v| v.is_finite())
            && self
                .direction
                .iter()
                .map(|v| f64::from(*v).powi(2))
                .sum::<f64>()
                > 1.0e-20_f64;
        if !crate::engine::assets::is_valid_asset_id(&self.id)
            || !valid_direction
            || self
                .color
                .iter()
                .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
            || !self.intensity.is_finite()
            || !(0.0..=8.0).contains(&self.intensity)
            || !self.angular_size_degrees.is_finite()
            || !(0.0..=10.0).contains(&self.angular_size_degrees)
        {
            return Err(format!(
                "global illuminator `{}` needs a valid id, nonzero finite direction, colour in 0..=1, intensity in 0..=8 and angular size in 0..=10 degrees",
                self.id
            ));
        }
        Ok(())
    }
}

/// An optional equirectangular sky. Brightness scales the visible sheet.
/// Escaping diffuse rays receive the separately authored ambient radiance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkyDef {
    /// Catalog texture id of the equirectangular sheet.
    pub texture: String,
    /// Visual brightness multiplier, between 0.0 and
    /// [`MAX_SKY_BRIGHTNESS`].
    #[serde(default = "default_sky_brightness")]
    pub brightness: f32,
    /// Radiance an escaping ray sees in the prepared solve, between 0.0 and
    /// [`MAX_SKY_AMBIENT`]. Zero (the default) leaves the solve exactly as it
    /// was: an escaping ray contributes nothing.
    #[serde(default)]
    pub ambient: f32,
    /// Linear radiance colour of the diffuse dome, independent of artwork brightness.
    /// Omission preserves the established cool sky colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambient_color: Option<[f32; 3]>,
}

/// One-to-one brightness: the sheet is the authored exposure.
const fn default_sky_brightness() -> f32 {
    1.0
}

// ---------------------------------------------------------------------------
// Regional fog
// ---------------------------------------------------------------------------

/// Hard ceiling on the combined regional and ground fog volume count.
///
/// The renderer uploads a fixed-size uniform array of this many regions, so the
/// cap is a shader-budget bound rather than a parse bound: a level above it is
/// genuinely outside the verified envelope. The quality presets upload only a
/// prefix of the authored list (see `render::cpu::atmosphere`).
pub const MAX_FOG_REGIONS: usize = 16;

/// Largest per-metre extinction one fog region may author.
///
/// A regional layer is weather, not a blackout: at 0.5 per metre a 10 m view
/// is already `1 - exp(-25)` opaque, and the global atmosphere is meant to
/// stay readable through the layer.
pub const MAX_FOG_REGION_DENSITY: f32 = 0.5;

/// Longest fog region id the loader accepts, in characters.
pub const MAX_FOG_REGION_ID_CHARS: usize = 64;

/// Default horizontal soft edge of a fog region, in metres.
///
/// The authored box is the region's full-extinction core; the last
/// [`DEFAULT_FOG_FALLOFF_M`] metres before a side face ramp the contribution
/// down, so a region reads as a rolling layer rather than a cut-out.
pub const DEFAULT_FOG_FALLOFF_M: f32 = 2.0;

/// One authored regional fog volume.
///
/// A region is a world-space box that thickens the air *inside* it. Local
/// extinction is `density * horizontal_edge_factor * vertical_factor`;
/// the renderer integrates it along the eye-to-surface segment clipped to
/// the box, so surfaces beyond it receive the intervening mist as well.
/// The horizontal factor ramps from zero at the box side to one
/// `falloff_m` inside it; the vertical factor is one at and below `ground_y`
/// and fades linearly to zero at `top_y`. Regions never sum: the greatest
/// integrated optical depth wins (ties keep the lowest authoring index) and
/// global optical depth is added to the winner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FogRegionDef {
    /// Stable authoring id, required, non-empty, at most
    /// [`MAX_FOG_REGION_ID_CHARS`] characters and unique in the level.
    pub id: String,
    /// Minimum world corner of the box.
    pub min: [f32; 3],
    /// Maximum world corner of the box; strictly above `min` on every axis.
    pub max: [f32; 3],
    /// Extinction per metre inside the region; at most
    /// [`MAX_FOG_REGION_DENSITY`].
    pub density: f32,
    /// Colour the region mixes towards, each channel `0.0..=1.0`. Omitted uses
    /// the global fog colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    /// Horizontal soft edge inside the box, in metres. Omitted is
    /// [`DEFAULT_FOG_FALLOFF_M`]; `0.0` is a hard edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub falloff_m: Option<f32>,
    /// World Y the full-density ground layer starts at. Omitted is `min.y`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ground_y: Option<f32>,
    /// World Y the density has faded to zero at. Omitted is `max.y`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_y: Option<f32>,
}

/// A separate ground-hugging mist layer.
///
/// The footprint uses world X/Z;
/// density fades linearly from `ground_y` to `ground_y + height`, with zero
/// local extinction below its base. Ground layers share the bounded regional
/// fog GPU budget rather than adding an unbounded atmospheric pass.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroundFogDef {
    /// Stable authoring identity, unique across both fog collections.
    pub id: String,
    /// Minimum world X/Z corner of the footprint.
    pub min: [f32; 2],
    /// Maximum world X/Z corner, strictly above `min` on both axes.
    pub max: [f32; 2],
    /// World height of the full-density layer base.
    pub ground_y: f32,
    /// Positive thickness of the mist, in metres.
    pub height: f32,
    /// Extinction per metre, in `0..=MAX_FOG_REGION_DENSITY`.
    pub density: f32,
    /// Optional display sRGB tint; omission follows the global fog colour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    /// Horizontal soft edge, in metres; omission uses the regional default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub falloff_m: Option<f32>,
}

impl GroundFogDef {
    /// Resolves the footprint/height authoring shape to the shared volume
    /// contract. Called only during validation and level installation.
    #[must_use]
    pub fn as_region(&self) -> FogRegionDef {
        let [min_x, min_z] = self.min;
        let [max_x, max_z] = self.max;
        let top_y = self.ground_y + self.height;
        FogRegionDef {
            id: self.id.clone(),
            min: [min_x, self.ground_y, min_z],
            max: [max_x, top_y, max_z],
            density: self.density,
            color: self.color,
            falloff_m: self.falloff_m,
            ground_y: Some(self.ground_y),
            top_y: Some(top_y),
        }
    }
}

// ---------------------------------------------------------------------------
// Void walls
// ---------------------------------------------------------------------------

/// Hard ceiling on authored void-wall boxes.
pub const MAX_VOID_WALLS: usize = 256;

/// Longest void wall id the loader accepts, in characters.
pub const MAX_VOID_WALL_ID_CHARS: usize = 64;

/// Upper bound on the quads one void wall emits: six faces, two quads each for
/// `faces: "both"`.
pub const MAX_VOID_WALL_QUADS: u64 = 12;

/// Which of a void wall box's faces are emitted, and which way their normals
/// point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoidWallFaces {
    /// The box seen from inside it: every emitted face's normal points into
    /// the box (a shell around a space the camera stands in).
    #[default]
    Inward,
    /// The box seen from outside it: every emitted face's normal points away
    /// from the box (a slab or plate the camera looks at).
    Outward,
    /// Both directions: two quads per face, one per direction.
    Both,
}

impl VoidWallFaces {
    /// The default, `inward`, so serde can skip the key.
    #[must_use]
    pub const fn is_inward(self) -> bool {
        matches!(self, Self::Inward)
    }
}

/// `skip_serializing_if` helper: the default `inward` facing is never written,
/// so a level that omits it round-trips byte-identically.
///
/// Takes a reference because that is serde's `skip_serializing_if` contract;
/// the type is a one-byte enum, and the signature is not ours to choose.
#[must_use]
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde requires a reference for skip_serializing_if even though the enum is small and Copy."
)]
const fn void_wall_faces_is_inward(faces: &VoidWallFaces) -> bool {
    faces.is_inward()
}

/// One opaque void wall / floor box: a real surface slab that hides the void
/// the level did not build.
///
/// Unlike a `wall` slab, a void wall is not tied to a room, its footprint can
/// lie anywhere in the world, and each of its box faces is emitted with an
/// explicitly authored normal ([`VoidWallFaces`]). It is ordinary opaque
/// geometry: it blocks sight because it is drawn, it is fogged exactly once
/// like every other surface, and it shades through the same material pipeline.
/// It is never a fade or a black overlay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoidWallDef {
    /// Optional authoring id; non-empty, at most [`MAX_VOID_WALL_ID_CHARS`]
    /// characters and unique when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Minimum world corner of the box.
    pub min: [f32; 3],
    /// Maximum world corner of the box; strictly above `min` on every axis.
    pub max: [f32; 3],
    /// Wall material, also used on top unless this box is a deck.
    pub material: String,
    /// Opts a closed, outward solid into architectural walking support.
    /// This is also the floor material of its top face.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deck_material: Option<String>,
    /// Which faces are emitted and which way their normals point.
    #[serde(default, skip_serializing_if = "void_wall_faces_is_inward")]
    pub faces: VoidWallFaces,
    /// Whether the authored box collides, exactly like a solid prop's `size`
    /// box. Defaults to true.
    #[serde(default = "default_true", skip_serializing_if = "bool_is_true")]
    pub solid: bool,
    /// Whether the box acts as a lighting occluder. Defaults to true.
    #[serde(default = "default_true", skip_serializing_if = "bool_is_true")]
    pub occludes: bool,
}

/// One planar face of a void wall box: the quad's corners in winding order
/// (its front points along `normal`) and its unit normal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoidWallFace {
    /// Corners in winding order.
    pub points: [[f32; 3]; 4],
    /// Outward unit normal of the emitted quad.
    pub normal: [f32; 3],
}

impl VoidWallDef {
    /// The box's two corners, normalised so `min` is the low corner.
    #[must_use]
    pub const fn bounds(&self) -> ([f32; 3], [f32; 3]) {
        (
            [
                self.min[0].min(self.max[0]),
                self.min[1].min(self.max[1]),
                self.min[2].min(self.max[2]),
            ],
            [
                self.min[0].max(self.max[0]),
                self.min[1].max(self.max[1]),
                self.min[2].max(self.max[2]),
            ],
        )
    }

    /// The box as a solid volume, or `None` when it has no usable extent.
    #[must_use]
    pub fn resolved_box(&self) -> Option<ArchitectureBox> {
        ArchitectureBox::from_corners(self.min, self.max)
    }

    /// A suspended deck uses the same volume and collider as its box.
    #[must_use]
    pub(crate) fn deck_box(&self) -> Option<ArchitectureBox> {
        if self.deck_material.is_some() && self.solid && self.faces == VoidWallFaces::Outward {
            self.resolved_box()
        } else {
            None
        }
    }

    /// The box's faces as drawn, in a fixed order: the three negative faces
    /// (-X, -Y, -Z) then the three positive ones (+X, +Y, +Z), each with its
    /// authored facing.
    ///
    /// `inward` and `outward` return one quad per face (6 total); `both`
    /// returns the outward set then the inward set (12 total). Inward quads
    /// are the same rectangles with reversed winding, and their `normal`
    /// points into the box.
    #[must_use]
    pub fn faces(&self) -> Vec<VoidWallFace> {
        let (min, max) = self.bounds();
        let outward = outward_faces(min, max);
        match self.faces {
            VoidWallFaces::Outward => outward.to_vec(),
            VoidWallFaces::Inward => outward.iter().map(reversed).collect(),
            VoidWallFaces::Both => {
                let mut faces: Vec<VoidWallFace> = outward.to_vec();
                faces.extend(outward.iter().map(reversed));
                faces
            }
        }
    }
}

/// A face with the same rectangle wound the other way and its normal negated.
fn reversed(face: &VoidWallFace) -> VoidWallFace {
    let [a, b, c, d] = face.points;
    VoidWallFace {
        points: [a, d, c, b],
        normal: [-face.normal[0], -face.normal[1], -face.normal[2]],
    }
}

/// The six outward-wound faces of an axis-aligned box.
///
/// Every quad's front (`p0 -> p1 -> p2` right-hand rule) points along its own
/// outward normal, matching the winding the box-like architecture emitters
/// already use.
#[must_use]
const fn outward_faces(min: [f32; 3], max: [f32; 3]) -> [VoidWallFace; 6] {
    let [x0, y0, z0] = min;
    let [x1, y1, z1] = max;
    [
        VoidWallFace {
            points: [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
            normal: [-1.0, 0.0, 0.0],
        },
        VoidWallFace {
            points: [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
            normal: [0.0, -1.0, 0.0],
        },
        VoidWallFace {
            points: [[x1, y0, z0], [x0, y0, z0], [x0, y1, z0], [x1, y1, z0]],
            normal: [0.0, 0.0, -1.0],
        },
        VoidWallFace {
            points: [[x1, y0, z1], [x1, y0, z0], [x1, y1, z0], [x1, y1, z1]],
            normal: [1.0, 0.0, 0.0],
        },
        VoidWallFace {
            points: [[x0, y1, z1], [x1, y1, z1], [x1, y1, z0], [x0, y1, z0]],
            normal: [0.0, 1.0, 0.0],
        },
        VoidWallFace {
            points: [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
            normal: [0.0, 0.0, 1.0],
        },
    ]
}
