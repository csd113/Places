//! Scene lighting defaults and dimensions of the supported fixture families.

use super::color::LightColor;
use super::light::LightShape;

/// Reference mounting height for authored ceiling power, in metres.
pub const REFERENCE_CEILING_HEIGHT_M: f32 = 3.5;

/// Default linear radiance tint for the source and its luminous face.
pub const DEFAULT_LIGHT_COLOR: LightColor = LightColor::rgb(1.0, 0.96, 0.88);

/// Environment colour used when a sky supplies ambient strength alone.
pub const SKY_AMBIENT_COLOR: [f32; 3] = [0.42, 0.52, 0.72];

/// Radiometric scale for a unit-strength local emitter.
pub const LOCAL_LIGHT_STRENGTH: f32 = 0.60;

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

/// Fixture mesh and luminous aperture family. The asset catalog
/// supplies the model and fitted sheet. Each placement sets its own tint.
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

/// Upper bound on an authored intensity before mount compensation.
pub const MAX_LIGHT_INTENSITY: f32 = 8.0;
