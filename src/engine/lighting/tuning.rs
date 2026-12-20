//! Centralised numbers and fixture families.
//!
//! These are the values the baked model was calibrated with, plus the table that
//! says which appearance each built-in fixture id draws as. They are kept
//! together because they are declarations rather than computation: nothing here
//! loops, allocates or reads a level.

use super::color::LightColor;
use super::light::LightShape;

/// Floor area one standard fixture is expected to illuminate, in square metres.
///
/// This is the reference point of the density curve used by [`room_baseline`].
/// It is calibrated to the sparsest fixture grid the game shows: a large hall
/// with a handful of widely spaced panels (as the generated benchmark levels
/// and the demo's long corridor do) must still read as a lit commercial space
/// rather than a dark hall.
///
/// Because rooms sit somewhere between "one panel in a huge hall" and "a dense
/// grid in a small room", the raw area ratio spans more than two orders of
/// magnitude. [`compressed_density`] compresses that range logarithmically so a
/// regular grid lights the whole floor at roughly half brightness while small
/// rooms saturate slowly instead of clipping to white.
pub const REFERENCE_LIGHT_AREA_M2: f32 = 500.0;

/// Ceiling height at which a fixture delivers its nominal output, in metres.
pub const REFERENCE_CEILING_HEIGHT_M: f32 = 3.5;

/// Exponent of the ceiling-height correction: `(reference / height) ^ falloff`.
///
/// 0.5 is a deliberately gentle inverse square root: a 2.6 m corridor makes its
/// fixtures ~16% more effective, a 4 m room ~7% less. A physically accurate
/// inverse square would make tall spaces unusably dark.
pub const HEIGHT_FALLOFF: f32 = 0.5;

/// Brightness of a room with no effective fixtures at all, per channel.
///
/// Deliberately small: ambient may provide just enough visibility to keep
/// unlit geometry readable, but it must never substitute for fixtures. A room
/// without lights is dark by design; see [`ambient_color`].
pub const AMBIENT_LEVEL: f32 = 0.10;

/// Per-channel extinction of light in water, per metre of vertical path.
///
/// The offline transport solve treats an authored water surface as
/// transmissive and attenuates every direct weight and bounce gain of a
/// receiver below it with the bounded Beer-Lambert term
/// `exp(-sigma_c * depth)`, where `depth` is the receiver's vertical distance
/// below the surface clamped to the volume's resolved bottom. Red is absorbed
/// most strongly, so a basin reads blue-green with depth. The approximation is
/// deliberately bounded: no refraction, no scattering and no horizontal path
/// through the body, so a ray crossing a pool edge passes through one clean
/// extinction step rather than an integrated path. The authored room baseline
/// is attenuated with the same factors, so the fill and the physical solve
/// describe one water tint. It is calibration, like the rest of this module,
/// and [`crate::engine::lighting::transport::solver_fingerprint`] folds it in.
pub const WATER_EXTINCTION_PER_M: [f32; 3] = [0.35, 0.12, 0.05];

/// Hard upper bound on baked brightness, per channel. Values above 1.0 would
/// clip textured surfaces to flat white and wash the level out.
pub const MAX_BRIGHTNESS: f32 = 1.0;

/// Largest share of [`MAX_BRIGHTNESS`] a room baseline may claim, per channel.
///
/// The baseline is the room-wide *fill* every surface in a room receives; the
/// local direct pools and the bounce fill are the light that shapes a room,
/// and the pools are the only term a static occluder can remove — every
/// shadow in the game is a surface losing direct light. The three caps leave
/// the composition under `MAX_BRIGHTNESS` for all but the brightest clustered
/// surfaces: `BASELINE_MAX + LOCAL_LIGHT_MAX + FILL_MAX` is 1.15, and the
/// per-channel screen operators keep a single fixture or a single fill well
/// below their caps, so only a surface inside several overlapping pools at
/// once reaches the clamp (measured on the demo floor grid: 0.8% of texels).
///
/// The fill is deliberately the smaller shaping term: measured on the shipped
/// demo's floor grid, the median surface sits at 0.60 (0.54 with the
/// historical 0.60 fill) while the 5th percentile drops to 0.36, so the
/// lit/unlit span grows from 1.50x to 2.30x without lowering the bright end.
/// The fill must stay large enough to carry the ceilings and upper walls a
/// recessed fixture no longer points at: at 0.22 the demo's ceilings and
/// walls recover to within ~10% of the historical model while the pools keep
/// their structure. These are historical calibration measurements; the
/// saturating curve and the density compression are unchanged.
pub const BASELINE_MAX: f32 = 0.52;

/// Emitted colour used by fixtures that do not author one.
///
/// A restrained, slightly aged institutional fluorescent: warm enough to read
/// as artificial light, far from a saturated yellow. Centralised here so the
/// level schema, the bake and its local pools cannot drift apart. The
/// fixture's visible face is texture-first and never consumes this colour.
pub const DEFAULT_LIGHT_COLOR: LightColor = LightColor::rgb(1.0, 0.96, 0.88);

/// Ambient fill colour per channel: neutral, small and fixed.
#[must_use]
pub const fn ambient_color() -> LightColor {
    LightColor::grey(AMBIENT_LEVEL)
}

/// Colour of the sky's ambient radiance term, per linear channel.
///
/// Without an authored linear `sky.ambient_color`, this cool blue-grey
/// is what makes a moonless night dome read as sky rather than as a grey lift.
/// The term is only ever fed to the prepared transport solve, and only when a
/// level declares a sky with a nonzero ambient.
pub const SKY_AMBIENT_COLOR: [f32; 3] = [0.42, 0.52, 0.72];

/// Radius in metres over which one fixture's local pool fades to nothing.
///
/// This is the historical reach and stays the default `range`: the directional
/// pool shape, not a shortened reach, is what turns the row profile around.
/// A light may author its own `range`.
pub const LOCAL_LIGHT_RADIUS_M: f32 = 6.0;

/// Brightness a ceiling fixture's direct pool has on the surface directly
/// beneath its emitter.
///
/// A ceiling fixture's direct pool is directional: the shape is
/// `lateral * incidence`, where `lateral = (1 - dh/range)^2` falls with the
/// horizontal distance `dh` from the emitting rectangle and
/// `incidence = vertical / distance` is the cosine of a horizontal surface's
/// view. The floor beneath the panel is the local maximum; the ceiling plane
/// the panel is recessed into gets no direct light at all (it is above the
/// emitter). Wall sconces and prop lights keep the historical isotropic ball
/// instead, on their own authored falloff curve.
///
/// The strength is calibrated so a standard office panel (`intensity`
/// 0.6-0.7, 2.6-2.7 m ceiling) reaches the direct cap under itself while a
/// surface outside its lateral reach gets nothing. It deliberately exceeds
/// [`LOCAL_LIGHT_MAX`]: the cap bounds the *screen composition* of a cluster,
/// not one fixture, so a single standard fixture cannot exceed the cap and a
/// cluster saturates it smoothly without discarding colour.
pub const LOCAL_LIGHT_STRENGTH: f32 = 0.60;

/// Cap on the screened direct-pool composition, per channel.
///
/// Feeds the screen operator `cap * (1 - prod(1 - min(c_i, cap) / cap))`:
/// one fixture is the identity, overlaps grow monotonically and sublinearly,
/// and per-channel colour is preserved (the historical sum-and-clamp replaced
/// an overlapping cluster with flat grey).
pub const LOCAL_LIGHT_MAX: f32 = 0.45;

/// Brightness of one fixture's bounce fill at the emitter.
///
/// The fill is the room's first reflected light: a recessed panel does not
/// point at its own ceiling, but the room's bounce does, so the ceiling around
/// a fixture and the upper walls receive a broad weak halo instead of the bare
/// ambient floor. The shape is the historical smooth cushion, isotropic, out
/// to [`FILL_RANGE_MULTIPLIER`] times the light's range, visibility-tested
/// like the direct pool so walls still cast.
pub const FILL_STRENGTH: f32 = 0.26;

/// Cap on the screened bounce-fill composition, per channel.
///
/// Picked to keep ceilings and upper walls within about a tenth of the
/// historical model while the direct pools still own the floor structure; a
/// smaller cap leaves rooms with fixture-light floors and unlit ceilings.
pub const FILL_MAX: f32 = 0.26;

/// How much farther than its direct `range` a light's bounce fill reaches.
///
/// `1.5` gives a 6 m fixture a 9 m halo — enough for the ceiling and upper
/// walls around a fixture, which is the fill's job. The value is deliberately
/// modest: every extra metre of fill reach multiplies the light candidates a
/// sample must test (the per-texel bake does one visibility test per candidate),
/// and the direct pool already carries long vertical reaches on its own. At
/// least `1.0` so the fill can never be narrower than the direct pool.
pub const FILL_RANGE_MULTIPLIER: f32 = 1.5;

/// Radius in metres over which light leaks through a doorway or passage.
pub const OPENING_BLEND_RADIUS_M: f32 = 6.0;

/// Fraction of the neighbouring room's baseline mixed in at the opening itself.
/// 0.5 makes both sides of a threshold meet at the average of the two rooms,
/// which is what removes the hard brightness step.
pub const OPENING_BLEND_STRENGTH: f32 = 0.5;

/// Vertical distance above an opening over which the blend fades out: light
/// does not pass through the solid wall above a door header.
pub const OPENING_VERTICAL_FADE_M: f32 = 1.0;

/// Half-extents of a fixture's luminous panel, matching the ceiling-light
/// geometry in [`crate::engine::render`] (a 1.2 x 0.6 m panel).
pub const FIXTURE_HALF_WIDTH_M: f32 = 0.6;
/// See [`FIXTURE_HALF_WIDTH_M`].
pub const FIXTURE_HALF_DEPTH_M: f32 = 0.3;

/// Distance a fixture hangs below its room's ceiling, in metres.
pub const FIXTURE_DROP_M: f32 = 0.01;

/// Fallback height of a wall-mounted fixture with no authored `y`, as a
/// distance above its room's floor.
///
/// Validation requires a `y` for new content; this only keeps a hand-edited
/// level finite instead of panicking.
pub const WALL_LIGHT_DEFAULT_HEIGHT_M: f32 = 1.7;

/// Distance a wall face is probed away from itself when the bake resolves which
/// room the face opens into, in metres.
///
/// Shared with the geometry emitter, which uses the same probe when it samples
/// the face's baked illumination, so the room a face is lit by and the room its
/// light samples are resolved in cannot drift apart.
pub const WALL_FACE_PROBE_M: f32 = 0.25;

/// Which built-in fixture family a `fixture` id draws as.
///
/// The catalog owns the *identity* of a fixture (`core:pool_light_round`) and
/// the PNG that is its visible face; this table owns only the mesh family the
/// code generates for it: the luminous footprint the bake treats as a light
/// source, and the generated-quad budget the level estimate reserves. Fixture
/// appearance and emitted light colour stay separate concepts — a fixture's
/// `color` is authored per placed light.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixtureKind {
    /// Recessed twin-tube ceiling panel: the office fluorescent.
    FluorescentPanel,
    /// Round recessed ceiling downlight.
    RoundRecessed,
    /// Wall-mounted luminaire; needs `mount: "wall"` and a `y`.
    WallSconce,
    /// Shallow round drum with a diffuser disc: the residential flush mount.
    FlushMount,
    /// Narrow enclosed UV tube; its response is authored separately.
    BlacklightTube,
}

impl FixtureKind {
    /// Every family, in the order a level's fixture sheets are indexed.
    ///
    /// [`FixtureKind::index`] is the slot a level's resolved fixture sheets are
    /// stored under and the key its light batches carry, so the order is part
    /// of the mesh format. It is not a draw order or a bake order.
    pub const ALL: [Self; 5] = [
        Self::FluorescentPanel,
        Self::RoundRecessed,
        Self::WallSconce,
        Self::FlushMount,
        Self::BlacklightTube,
    ];

    /// Slot of this family in a level's resolved fixture sheets.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::FluorescentPanel => 0,
            Self::RoundRecessed => 1,
            Self::WallSconce => 2,
            Self::FlushMount => 3,
            Self::BlacklightTube => 4,
        }
    }
}

/// Appearance, footprint and geometry budget of one fixture family.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FixtureProfile {
    pub kind: FixtureKind,
    /// Optional authored GLB, rendered through the ordinary static model path.
    pub model: Option<&'static str>,
    /// Half-extent along the fixture's own width axis, in metres.
    pub half_width: f32,
    /// Half-extent along the fixture's own depth axis, in metres.
    pub half_depth: f32,
    /// Upper bound on the quads the renderer emits for one fixture, used by
    /// the level geometry estimate.
    pub quads: u64,
    /// Translation from the mounting plane to the delivered model origin.
    pub model_offset_y: f32,
    /// Measured luminous plane and aperture for authored model housings.
    pub emitter_override: Option<(f32, LightShape)>,
    /// Only these delivered material slots follow fixture emission/circuits.
    pub emissive_slots: &'static [u16],
    wall: WallFixture,
    mall: Option<MallCeilingFixture>,
}

/// Named wall luminaires can share a carrier without sharing an aperture,
/// source colour, or fitted fallback face.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WallFixture {
    #[default]
    Generic,
    PoolStrips,
    WarmBulkhead,
}

/// Original Mall ceiling fixtures share the normal mount and circuit paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MallCeilingFixture {
    AtriumTray,
    ShopDownlight,
}

impl FixtureProfile {
    /// Default linear RGB output when a placement does not author a colour.
    #[must_use]
    pub const fn default_color(self) -> LightColor {
        if self.mall.is_some() {
            return LightColor::rgb(1.0, 0.96, 0.90);
        }
        match self.wall {
            WallFixture::WarmBulkhead => LightColor::rgb(1.0, 0.44, 0.12),
            WallFixture::Generic | WallFixture::PoolStrips => DEFAULT_LIGHT_COLOR,
        }
    }

    /// Starting range when the level has not authored one.
    #[must_use]
    pub const fn default_range(self) -> f32 {
        match self.mall {
            Some(MallCeilingFixture::AtriumTray) => 6.5,
            Some(MallCeilingFixture::ShopDownlight) => 5.0,
            None => super::light::DEFAULT_LIGHT_RANGE_M,
        }
    }

    /// Spacing of the legacy Pool wall fixture's two independent light strips.
    #[must_use]
    pub const fn paired_emitter_offset_y(self) -> Option<f32> {
        match self.wall {
            WallFixture::PoolStrips => Some(0.045),
            WallFixture::Generic | WallFixture::WarmBulkhead => None,
        }
    }

    /// Whether this housing focuses light through water by default.
    #[must_use]
    pub const fn supports_caustics(self) -> bool {
        (matches!(self.kind, FixtureKind::RoundRecessed) && self.mall.is_none())
            || matches!(self.wall, WallFixture::PoolStrips)
    }

    /// Whether this fixture needs its own sheet instead of its family's sheet.
    #[must_use]
    pub const fn uses_private_face(self) -> bool {
        matches!(self.wall, WallFixture::WarmBulkhead) || self.mall.is_some()
    }

    /// Width and height half-extents plus forward depth of the fallback lens.
    #[must_use]
    pub const fn wall_fallback_size(self) -> [f32; 3] {
        match self.wall {
            WallFixture::WarmBulkhead => [0.103, 0.206, 0.125],
            WallFixture::Generic | WallFixture::PoolStrips => [0.20, 0.10, 0.11],
        }
    }

    /// Outer body footprint, used for mesh bounds and gable mount clearance.
    #[must_use]
    pub const fn shape(self) -> LightShape {
        LightShape::Rect {
            half_width: self.half_width,
            half_depth: self.half_depth,
        }
    }

    /// Actual luminous footprint, separate from the non-emissive body frame.
    ///
    /// The aperture follows the diffuser. Wall sources also clear the housing.
    #[must_use]
    pub const fn emission_shape(self) -> LightShape {
        if let Some((_, shape)) = self.emitter_override {
            return shape;
        }
        if self.model.is_some() {
            return match self.kind {
                FixtureKind::RoundRecessed => LightShape::Rect {
                    // Inscribed taps stay within the delivered circular lens.
                    half_width: 0.151_320_86,
                    half_depth: 0.151_320_86,
                },
                FixtureKind::WallSconce => LightShape::Rect {
                    half_width: 0.176,
                    half_depth: 0.0001,
                },
                FixtureKind::FluorescentPanel => LightShape::Rect {
                    half_width: 0.56,
                    half_depth: 0.28,
                },
                FixtureKind::FlushMount | FixtureKind::BlacklightTube => self.shape(),
            };
        }
        match self.kind {
            FixtureKind::FluorescentPanel => LightShape::Rect {
                half_width: self.half_width - PANEL_BORDER_WIDTH_M,
                half_depth: self.half_depth - PANEL_BORDER_DEPTH_M,
            },
            FixtureKind::FlushMount => LightShape::Rect {
                // Inscribed in the actual 0.148 m diffuser, clear of its rim.
                half_width: 0.104_651_8,
                half_depth: 0.104_651_8,
            },
            FixtureKind::BlacklightTube => LightShape::Rect {
                half_width: 0.56,
                half_depth: 0.07,
            },
            FixtureKind::RoundRecessed | FixtureKind::WallSconce => self.shape(),
        }
    }

    /// Luminous plane relative to the mounting plane the mesh resolver uses.
    #[must_use]
    pub const fn emission_y(self, mount_y: f32) -> f32 {
        if let Some((local_y, _)) = self.emitter_override {
            return mount_y + self.model_offset_y + local_y;
        }
        if self.model.is_some() {
            return match self.kind {
                FixtureKind::FluorescentPanel => mount_y - 0.04,
                FixtureKind::RoundRecessed => mount_y - ROUND_LENS_DROP_M,
                FixtureKind::WallSconce | FixtureKind::FlushMount | FixtureKind::BlacklightTube => {
                    mount_y
                }
            };
        }
        match self.kind {
            FixtureKind::FluorescentPanel => mount_y - PANEL_BODY_DROP_M + PANEL_LIP_M,
            FixtureKind::FlushMount => mount_y - FLUSH_MOUNT_BODY_DROP_M,
            FixtureKind::BlacklightTube => mount_y - BLACKLIGHT_LENS_DROP_M,
            FixtureKind::RoundRecessed => mount_y - ROUND_LENS_DROP_M,
            FixtureKind::WallSconce => mount_y,
        }
    }

    /// Leave room between a narrow emitter and a projecting cage. Taps just
    /// beyond the bars magnify their shadows across the mounting wall.
    const fn wall_emission_offset(self) -> Option<f32> {
        let minimum = match self.wall {
            WallFixture::PoolStrips => 0.111_f32,
            WallFixture::WarmBulkhead => 0.152_f32,
            WallFixture::Generic => return None,
        };
        let (half_width, _) = self.emission_shape().half_extents();
        let clearance = (self.half_depth - half_width).max(0.0);
        Some(minimum.max(self.half_depth + clearance))
    }

    /// Source centre in the same mounting frame as the authored model.
    #[must_use]
    pub fn emission_position(self, mount: [f32; 3], rotation_degrees: f32) -> [f32; 3] {
        let [x, y, z] = mount;
        if let Some(offset) = self.wall_emission_offset() {
            let (sin, cos) = rotation_degrees.to_radians().sin_cos();
            return [offset.mul_add(sin, x), y, offset.mul_add(cos, z)];
        }
        [x, self.emission_y(y), z]
    }
}

/// How far the fluorescent housing drops below its mounting plane, in metres.
pub const PANEL_BODY_DROP_M: f32 = 0.045;
/// How far the diffuser is recessed above the frame's bottom, in metres.
pub const PANEL_LIP_M: f32 = 0.012;
/// Frame border along the panel's 1.2 m width axis, in metres.
pub const PANEL_BORDER_WIDTH_M: f32 = 0.04;
/// Frame border along the panel's 0.6 m depth axis, in metres.
///
/// These borders preserve the luminous aperture's exact 2:1 aspect.
pub const PANEL_BORDER_DEPTH_M: f32 = 0.02;

/// Outer radius of the residential flush-mount fixture's diffuser, in metres.
///
/// The body footprint is separate from the inscribed luminous aperture.
pub const FLUSH_MOUNT_RADIUS_M: f32 = 0.16;
/// Drum depth shared by the visible Home diffuser and its light-source plane.
pub const FLUSH_MOUNT_BODY_DROP_M: f32 = 0.07;
/// Opaque rim inset around the Home diffuser.
pub const FLUSH_MOUNT_DIFFUSER_INSET_M: f32 = 0.012;
/// Distance from the batten's mount to its fitted luminous lens.
pub const BLACKLIGHT_LENS_DROP_M: f32 = 0.046;
/// Pool diffuser depth, also retained by its procedural model fallback.
pub const ROUND_LENS_DROP_M: f32 = 0.017;

/// Every fixture id with a built-in appearance, in catalog order.
///
/// The catalog/renderer consistency test keeps this list, the catalog's
/// `asset_type: "light"` entries and each entry's visible-face PNG in
/// agreement, so a catalogued fixture can never silently render as some other
/// fixture or fall back to an untextured sheet.
pub const LIGHT_FIXTURE_IDS: [&str; 15] = [
    "core:fluorescent_panel_01",
    "core:pool_light_round",
    "core:pool_light_wall",
    "home:ceiling_light_round",
    "arcade:blacklight_tube",
    "arcade:fluorescent_panel_01",
    "backrooms:light_fluorescent_recessed",
    "backrooms:light_fluorescent_surface",
    "backrooms:light_fluorescent_hanging",
    "backrooms:light_fluorescent_damaged",
    "backrooms:light_fluorescent_missing_diffuser",
    "maintenance:warm_bulkhead",
    "mall:atrium_flush_tray",
    "mall:shop_recessed_downlight",
    "laboratory:cassette",
];

/// The profile of a fixture family.
#[must_use]
pub const fn fixture_profile_for_kind(kind: FixtureKind) -> FixtureProfile {
    match kind {
        FixtureKind::FluorescentPanel => FixtureProfile {
            kind,
            wall: WallFixture::Generic,
            mall: None,
            model: None,
            model_offset_y: 0.0,
            emitter_override: None,
            emissive_slots: &[2],
            half_width: FIXTURE_HALF_WIDTH_M,
            half_depth: FIXTURE_HALF_DEPTH_M,
            // One luminous diffuser plus four housing side walls, a four-strip
            // bottom frame and one full opaque backplate.
            quads: 10,
        },
        FixtureKind::BlacklightTube => FixtureProfile {
            kind,
            wall: WallFixture::Generic,
            mall: None,
            model: None,
            model_offset_y: 0.0,
            emitter_override: None,
            emissive_slots: &[2],
            half_width: 0.6,
            half_depth: 0.075,
            quads: 7,
        },
        FixtureKind::RoundRecessed => FixtureProfile {
            kind,
            wall: WallFixture::Generic,
            mall: None,
            model: None,
            model_offset_y: 0.0,
            emitter_override: None,
            emissive_slots: &[2],
            half_width: 0.22,
            half_depth: 0.22,
            quads: 34,
        },
        FixtureKind::WallSconce => FixtureProfile {
            kind,
            wall: WallFixture::Generic,
            mall: None,
            model: None,
            model_offset_y: 0.0,
            emitter_override: None,
            emissive_slots: &[2],
            half_width: 0.20,
            half_depth: 0.09,
            quads: 6,
        },
        FixtureKind::FlushMount => FixtureProfile {
            kind,
            wall: WallFixture::Generic,
            mall: None,
            model: None,
            model_offset_y: 0.0,
            emitter_override: None,
            emissive_slots: &[2],
            half_width: FLUSH_MOUNT_RADIUS_M,
            half_depth: FLUSH_MOUNT_RADIUS_M,
            quads: 35,
        },
    }
}

/// The profile a fixture id draws with.
///
/// Unknown ids deliberately resolve to the office fluorescent panel: levels
/// written before the fixture table existed, or against a future catalog, keep
/// loading and keep lighting the room. The catalog consistency test reports the
/// mismatch instead of the renderer failing at load.
#[must_use]
pub fn fixture_profile(fixture_id: &str) -> FixtureProfile {
    let kind = match fixture_id {
        "core:pool_light_round" | "mall:shop_recessed_downlight" => FixtureKind::RoundRecessed,
        "core:pool_light_wall" | "maintenance:warm_bulkhead" => FixtureKind::WallSconce,
        "home:ceiling_light_round" => FixtureKind::FlushMount,
        "arcade:blacklight_tube" => FixtureKind::BlacklightTube,
        _ => FixtureKind::FluorescentPanel,
    };
    let mut profile = fixture_profile_for_kind(kind);
    profile.model = fixture_model_id(fixture_id);
    match fixture_id {
        "core:pool_light_wall" => profile.wall = WallFixture::PoolStrips,
        "maintenance:warm_bulkhead" => {
            profile.wall = WallFixture::WarmBulkhead;
            profile.half_width = 0.144_119_02;
            profile.half_depth = 0.151;
            profile.emitter_override = Some((
                0.0,
                LightShape::Rect {
                    half_width: 0.072,
                    half_depth: 0.0001,
                },
            ));
            profile.emissive_slots = &[1];
        }
        _ => {}
    }
    if profile.model.is_some() && kind == FixtureKind::RoundRecessed {
        profile.half_width = 0.25;
        profile.half_depth = 0.25;
    }
    // Original GLBs are floor-origin assets. Their measured tops mount at the
    // ceiling; source taps stay just below the delivered diffuser/tube surface.
    let utility = match fixture_id {
        "laboratory:cassette" => Some((0.071, 0.011, 0.54, 0.257)),
        "backrooms:light_fluorescent_recessed" => Some((0.0675, 0.018, 0.56, 0.26)),
        "backrooms:light_fluorescent_surface" => Some((0.1085, 0.018, 0.56, 0.26)),
        "backrooms:light_fluorescent_hanging" => Some((0.6715, 0.018, 0.56, 0.26)),
        "backrooms:light_fluorescent_missing_diffuser" => Some((0.0675, 0.016, 0.53, 0.14)),
        // The broken fragment moves this asset's floor origin downward.
        "backrooms:light_fluorescent_damaged" => Some((0.166_221_23, 0.1146, 0.53, 0.14)),
        _ => None,
    };
    if let Some((height, emitter_y, half_width, half_depth)) = utility {
        profile.model_offset_y = -height;
        profile.emitter_override = Some((
            emitter_y,
            LightShape::Rect {
                half_width,
                half_depth,
            },
        ));
        // Damaged diffuser fragments stay passive; only the intact tubes glow.
        profile.emissive_slots = &[2];
    }
    let mall = match fixture_id {
        "mall:atrium_flush_tray" => Some((
            MallCeilingFixture::AtriumTray,
            [0.592, 0.292],
            0.052,
            -0.006,
            [0.525, 0.230],
        )),
        "mall:shop_recessed_downlight" => Some((
            MallCeilingFixture::ShopDownlight,
            [0.094, 0.094],
            0.040,
            -0.005,
            [0.044, 0.044],
        )),
        _ => None,
    };
    if let Some((variant, [body_x, body_z], height, emitter_y, [half_width, half_depth])) = mall {
        profile.mall = Some(variant);
        profile.half_width = body_x;
        profile.half_depth = body_z;
        profile.model_offset_y = -height;
        // These taps are below the delivered diffuser, in air, not in the rim.
        profile.emitter_override = Some((
            emitter_y,
            LightShape::Rect {
                half_width,
                half_depth,
            },
        ));
        profile.emissive_slots = &[4];
    }
    profile
}

/// Completed model housings adopted by existing fixture authoring ids.
#[must_use]
pub fn fixture_model_id(fixture_id: &str) -> Option<&'static str> {
    match fixture_id {
        "core:fluorescent_panel_01" => Some("core:office_fluorescent_panel_housing"),
        "laboratory:cassette" => Some("laboratory:cassette_housing"),
        "core:pool_light_round" => Some("core:pool_light_round_housing"),
        "core:pool_light_wall" => Some("core:pool_light_wall_housing"),
        "maintenance:warm_bulkhead" => Some("maintenance:warm_bulkhead_housing"),
        "mall:atrium_flush_tray" => Some("mall:atrium_tray_housing"),
        "mall:shop_recessed_downlight" => Some("mall:shop_downlight_housing"),
        "backrooms:light_fluorescent_recessed" => Some("backrooms:fluorescent_recessed"),
        "backrooms:light_fluorescent_surface" => {
            Some("backrooms:fluorescent_surface_active_housing")
        }
        "backrooms:light_fluorescent_hanging" => Some("backrooms:fluorescent_hanging"),
        "backrooms:light_fluorescent_damaged" => Some("backrooms:fluorescent_damaged"),
        "backrooms:light_fluorescent_missing_diffuser" => {
            Some("backrooms:fluorescent_missing_diffuser")
        }
        _ => None,
    }
}

/// Cell size of the baked lighting grid used to tessellate floors, ceilings and
/// wall faces.
///
/// Smaller cells sample the pools more smoothly; the cell count is capped per
/// surface so the generated geometry stays bounded.
pub const LIGHT_GRID_CELL_M: f32 = 2.5;

/// Maximum subdivisions per axis of one floor or ceiling.
pub const MAX_LIGHT_GRID_CELLS: u32 = 12;

/// Cell size of the *baseline zone* grid, in metres.
///
/// Zones are a lookup structure, not geometry: the area a partitioned room's
/// baseline is resolved in. They must be fine enough that a narrow air region
/// (a 1.4 m corridor between two partition walls) contains a cell centre of
/// its own; at the 2.5 m light-grid cell size both neighbours' centres landed
/// inside the walls and the corridor's samples were assigned to unrelated
/// zones, which drew an 8% baseline seam across open floor. Half the
/// light-grid cell guarantees any air region wider than 1.25 m owns a centre.
pub const ZONE_GRID_CELL_M: f32 = 1.25;

/// Maximum baseline-zone cells per room axis.
///
/// Larger than [`MAX_LIGHT_GRID_CELLS`] because the zone grid costs no
/// geometry: 48 cells over a 60 m room still resolves zones at 1.25 m, and the
/// flood fill and nearest-air resolution stay bounded at 48x48.
pub const MAX_ZONE_GRID_CELLS: u32 = 48;

/// Maximum segments one wall face is split into along its length.
pub const MAX_WALL_LIGHT_SEGMENTS: u32 = 8;

/// Highest fixture intensity that still adds light while baking. Authored
/// values above this are clamped rather than rejected (see
/// [`crate::engine::level::CeilingLightDef::intensity`]).
pub const MAX_LIGHT_INTENSITY: f32 = 8.0;

/// Smallest floor area used by the density calculation, guarding degenerate
/// zero-area rooms against division by zero.
pub const MIN_ROOM_AREA_M2: f32 = 0.01;

/// Distance a sample may sit outside a room's footprint and still count as
/// inside it. Wall faces, floors and ceilings sit exactly on room boundaries.
/// The level model owns the value so baked lighting, geometry and collision
/// share one ownership tolerance.
pub(super) const ROOM_EDGE_EPS_M: f32 = crate::engine::level::ROOM_EDGE_EPS_M;

/// Distance inside a room probed when deciding which rooms an opening joins.
pub(super) const OPENING_PROBE_M: f32 = 0.05;

/// How far below the lower of two adjacent baseline cells' ceilings the
/// partition-connectivity probe runs, in metres.
///
/// The probe has to be high enough to be blocked by the solid header above a
/// door (which stops light from being shared as if the wall were not there)
/// while staying clear of a wall that deliberately stops short of the ceiling
/// (which light passes over). 15 cm below the ceiling separates all real
/// partitions from all real openings in this engine.
pub(super) const ZONE_PROBE_DROP_M: f32 = 0.15;

/// Minimum height of a baseline-connectivity probe above the room's base floor,
/// in metres. Keeps a probe inside a room whose clear height is barely above the
/// room floor (a raised region can push the ceiling close).
pub(super) const ZONE_PROBE_MIN_ABOVE_FLOOR_M: f32 = 0.1;

/// Step size, in metres, of the walk that moves a surface sample out of an
/// opaque wall it happens to lie inside (see [`LevelLighting::clear_sample`]).
pub(super) const CLEAR_SAMPLE_STEP_M: f32 = 0.05;

/// Maximum number of steps that walk may take before it gives up and uses the
/// room centre, bounding the cost of a pathological level.
pub(super) const CLEAR_SAMPLE_MAX_STEPS: u32 = 64;

/// Resolution of the X/Z occupancy grid a prop model's triangles are ground
/// into before their boxes are merged, in metres.
///
/// This is the width of the smallest shadow detail a prop can cast. 0.15 m is
/// far below the 2.5 m surface sampling grid while leaving a chair as a
/// handful of boxes, and it is the same order as a real piece of furniture's
/// leg/rail spacing.
pub(super) const PROP_OCCLUSION_CELL_M: f32 = 0.15;

/// Largest occupancy grid a prop model may produce per axis.
///
/// A model larger than `CELL_M x this` is ground at a proportionally coarser
/// cell instead, so one pathological asset cannot turn box derivation into an
/// unbounded scan. Ordinary furniture (couch, vending machine) stays well
/// inside it at the calibrated cell size.
pub(super) const PROP_OCCLUSION_MAX_CELLS_PER_AXIS: usize = 96;

/// Two adjacent occupied columns merge into one box only when their Y spans
/// agree within this tolerance, in metres.
pub(super) const PROP_OCCLUSION_MERGE_EPS_M: f32 = 1.0e-4;

/// Thickness given to a flat, zero-height occupied span (a single-quad shelf,
/// a rug, a curtain rail), in metres.
///
/// Without a minimum a horizontal quad would collapse to a zero-height box and
/// silently stop occluding; a couple of centimetres is enough for a crossing
/// segment to be robustly inside it, without visibly inflating the prop.
pub(super) const PROP_OCCLUSION_MIN_THICKNESS_M: f32 = 0.02;

/// Squared X/Z area below which a triangle counts as a line when it is ground
/// into the occupancy grid, in square metres.
///
/// A closed mesh's vertical faces project to zero area in X/Z, and they are
/// exactly the panels — a guardrail, a cabinet door, a curtain — that must
/// still occlude.
pub(super) const PROP_OCCLUSION_DEGENERATE_AREA2_M2: f32 = 1.0e-6;

/// Hard cap on the occlusion boxes one prop model may contribute.
///
/// Boxes are emitted in the deterministic grid scan order (rows of Z, then X),
/// so hitting the cap keeps the low-Z / low-X part of the model. Ordinary
/// shipped assets merge into far fewer boxes (a crate is one, a chair about
/// eight); the cap exists so a pathological mesh cannot make one placement
/// expensive.
pub(super) const MAX_PROP_OCCLUSION_BOXES_PER_MODEL: usize = 64;

/// Hard cap on the occlusion boxes every static prop of one level contributes.
///
/// Props are processed in level order and a prop that would exceed the cap
/// contributes no further boxes, so the occluder set (and the bake cost) stays
/// bounded no matter how many props a level places.
pub(super) const MAX_PROP_OCCLUSION_BOXES_PER_LEVEL: usize = 4096;

/// Deterministic fingerprint of the lighting equation's constants.
///
/// The lightmap content key folds this in, so a recalibration of the bake
/// (a new baseline cap, pool strength, fill strength, reach curve or doorway
/// blend) can never silently reuse an atlas baked by the previous numbers.
/// Structural changes that alter texel layout still raise
/// [`crate::engine::lighting::lightmap::LIGHTMAP_FORMAT_VERSION`]; this covers the
/// numeric calibration the version does not describe.
#[must_use]
pub fn model_fingerprint() -> u64 {
    // A tiny FNV-1a over the constants' bit patterns. Nothing here depends on
    // call order or platform byte order beyond the explicit `to_le_bytes`.
    fn write(hash: &mut u64, bits: u32) {
        for byte in bits.to_le_bytes() {
            *hash ^= u64::from(byte);
            *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    // Structural equation changes are tracked by transport::SOLVER_REVISION.
    for value in [
        AMBIENT_LEVEL,
        MAX_BRIGHTNESS,
        BASELINE_MAX,
        REFERENCE_LIGHT_AREA_M2,
        REFERENCE_CEILING_HEIGHT_M,
        HEIGHT_FALLOFF,
        LOCAL_LIGHT_RADIUS_M,
        LOCAL_LIGHT_STRENGTH,
        LOCAL_LIGHT_MAX,
        FILL_STRENGTH,
        FILL_MAX,
        FILL_RANGE_MULTIPLIER,
        OPENING_BLEND_RADIUS_M,
        OPENING_BLEND_STRENGTH,
        OPENING_VERTICAL_FADE_M,
        FIXTURE_DROP_M,
        PANEL_BODY_DROP_M,
        PANEL_LIP_M,
        PANEL_BORDER_WIDTH_M,
        PANEL_BORDER_DEPTH_M,
    ] {
        write(&mut hash, value.to_bits());
    }
    for fixture in ["core:pool_light_wall", "maintenance:warm_bulkhead"] {
        if let Some(offset) = fixture_profile(fixture).wall_emission_offset() {
            write(&mut hash, offset.to_bits());
        }
    }
    hash
}
