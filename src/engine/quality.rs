//! Runtime texture, illumination and reflection budgets.

/// The texture classes a quality level budgets separately.
///
/// They are separate because their authored sizes and their sampling duties
/// differ: a tiling surface sheet covers metres of wall, a fitted fixture face
/// covers one panel, and a prop sheet covers one model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureClass {
    /// A tiling surface sheet (wall, floor, ceiling).
    Surface,
    /// A fitted fixture face.
    FixtureFace,
    /// A decal cut-out sheet.
    DecalSheet,
    /// A prop model's embedded sheet.
    Prop,
    /// A material's emissive mask.
    EmissionMask,
    /// A level's night-sky sheet.
    ///
    /// The sky is an equirectangular 2:1 sheet sampled by view direction: it
    /// repeats horizontally (the sphere's `u` seam) and clamps at the poles, so
    /// it is the one class whose two axes have different budgets and wrap.
    Sky,
}

/// High-quality edge budget: surfaces and fitted sheets at 1024.
const HIGH_SHEET_EDGE: u32 = 1_024;
/// High-quality edge budget: preserve reviewed detailed print sheets as well
/// as the ordinary 256-square prop atlases, without upsampling either.
const HIGH_PROP_EDGE: u32 = 1_024;
/// Medium-quality edge budget: native 256-square prop atlases retain three
/// quarters of their edge, between High's native artwork and Low's 128.
const MEDIUM_PROP_EDGE: u32 = 192;
/// High-quality edge budget: emissive masks at 512.
const HIGH_MASK_EDGE: u32 = 512;
/// High-quality edge budget: 2048x1024 panoramas.
const HIGH_SKY_EDGE: u32 = 2_048;
/// Medium-quality edge budget: 768x384 panoramas.
const MEDIUM_SKY_EDGE: u32 = 768;
/// Low-quality edge budget: sky sheets at 512 (512x256).
const LOW_SKY_EDGE: u32 = 512;
/// Medium-quality edge budget: sheets at 384, deliberately below the former
/// 512 budget without collapsing a 512-square native image to Low's 256.
const MEDIUM_SHEET_EDGE: u32 = 384;
/// Medium-quality edge budget: emissive masks at 192.
const MEDIUM_MASK_EDGE: u32 = 192;
/// Low-quality edge budget: sheets at 256.
const LOW_SHEET_EDGE: u32 = 256;
/// Low-quality edge budget: native props halved once, 256 -> 128.
const LOW_PROP_EDGE: u32 = 128;
/// Low-quality edge budget: emissive masks at 128.
const LOW_MASK_EDGE: u32 = 128;

/// Player quality for textures and live illumination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QualityLevel {
    /// Smallest texture and lighting budgets.
    Low,
    /// Intermediate texture and lighting budgets.
    Medium,
    /// The intended normal Places presentation: native textures, unchanged.
    #[default]
    High,
    /// Up to 2048 pixels for every texture class, subject to device admission.
    Ultra,
}

pub(crate) const ULTRA_TEXTURE_EDGE: u32 = 2_048;

impl QualityLevel {
    /// Every level, in player-facing order.
    pub const ALL: [Self; 4] = [Self::Low, Self::Medium, Self::High, Self::Ultra];

    /// The level a fresh install runs with.
    pub const DEFAULT: Self = Self::High;

    /// Stable lowercase name, as written in `settings.json` and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Ultra => "ultra",
        }
    }

    /// Player-facing label for the settings screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Low => "Low",
            Self::Medium => "Medium",
            Self::High => "High",
            Self::Ultra => "Ultra",
        }
    }

    /// Parses a level name, case-insensitively and ignoring surrounding
    /// whitespace.
    ///
    /// An unknown name is `None` (the caller decides whether to keep its
    /// current level or fall back to the default), never a silent surprise
    /// here.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        Self::ALL
            .into_iter()
            .find(|level| level.name().eq_ignore_ascii_case(trimmed))
    }

    /// Largest edge length, in texels, an image of `class` may reach the GPU
    /// with under this level.
    ///
    /// The returned value is a *runtime* budget: the source image may legally be
    /// larger (up to [`crate::engine::assets::MAX_TEXTURE_DIMENSION`]) and is downscaled
    /// once, at load time, to fit.
    #[must_use]
    pub const fn budget(self, class: TextureClass) -> u32 {
        match class {
            TextureClass::Surface | TextureClass::FixtureFace | TextureClass::DecalSheet => {
                self.texture_edge(LOW_SHEET_EDGE, MEDIUM_SHEET_EDGE, HIGH_SHEET_EDGE)
            }
            TextureClass::Prop => {
                self.texture_edge(LOW_PROP_EDGE, MEDIUM_PROP_EDGE, HIGH_PROP_EDGE)
            }
            TextureClass::EmissionMask => {
                self.texture_edge(LOW_MASK_EDGE, MEDIUM_MASK_EDGE, HIGH_MASK_EDGE)
            }
            TextureClass::Sky => self.texture_edge(LOW_SKY_EDGE, MEDIUM_SKY_EDGE, HIGH_SKY_EDGE),
        }
    }

    const fn texture_edge(self, low: u32, medium: u32, high: u32) -> u32 {
        match self {
            Self::Low => low,
            Self::Medium => medium,
            Self::High => high,
            Self::Ultra => ULTRA_TEXTURE_EDGE,
        }
    }

    /// True when this level draws the optional surface response.
    ///
    /// The response is the normal-map perturbation and the view-dependent sheen
    /// a material may author ([`crate::engine::materials::response`]). Low leaves it
    /// out. Medium, High and Ultra draw it.
    #[must_use]
    pub const fn draws_surface_response(self) -> bool {
        !matches!(self, Self::Low)
    }
}

/// The player-facing Reflections quality: which optional reflection sources
/// exist and at what probe resolution.
///
/// Independent of texture and lighting quality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ReflectionQuality {
    /// No dynamic reflection work: no probes, no planar mirror.
    Off,
    /// The intermediate probe resolution with the planar mirror enabled.
    Medium,
    /// The full probe resolution with the planar mirror enabled.
    #[default]
    Full,
}

impl ReflectionQuality {
    /// Every level, in selector order.
    pub const ALL: [Self; 3] = [Self::Off, Self::Medium, Self::Full];

    /// The default a fresh install runs with.
    pub const DEFAULT: Self = Self::Full;

    /// Stable lowercase name, as written in `settings.json` and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Medium => "medium",
            Self::Full => "full",
        }
    }

    /// Player-facing label for the settings screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Medium => "Medium",
            Self::Full => "Full",
        }
    }

    /// Parses a level name, case-insensitively and ignoring surrounding
    /// whitespace. Unknown names are `None`, never a silent fallback.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let trimmed = name.trim();
        Self::ALL
            .into_iter()
            .find(|level| level.name().eq_ignore_ascii_case(trimmed))
    }

    /// True when the probe cubemaps exist and are sampled.
    #[must_use]
    pub const fn draws_probes(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// True when the planar mirror pass may run.
    #[must_use]
    pub const fn draws_planar(self) -> bool {
        matches!(self, Self::Medium | Self::Full)
    }

    /// The preset default for an overall quality level.
    #[must_use]
    pub const fn default_for(quality: QualityLevel) -> Self {
        match quality {
            QualityLevel::Low => Self::Off,
            QualityLevel::Medium => Self::Medium,
            QualityLevel::High | QualityLevel::Ultra => Self::Full,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AntiAliasing {
    #[default]
    Off,
    Fxaa,
    Smaa,
}

impl AntiAliasing {
    #[must_use]
    pub const fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Fxaa => "FXAA",
            Self::Smaa => "SMAA",
        }
    }

    #[must_use]
    pub const fn step(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Off, true) | (Self::Smaa, false) => Self::Fxaa,
            (Self::Fxaa, true) | (Self::Off, false) => Self::Smaa,
            (Self::Smaa, true) | (Self::Fxaa, false) => Self::Off,
        }
    }
}

impl<'de> serde::Deserialize<'de> for AntiAliasing {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Legacy(bool),
            Mode(String),
        }
        Ok(match Saved::deserialize(deserializer)? {
            Saved::Legacy(true) => Self::Fxaa,
            Saved::Mode(name) if name == "fxaa" => Self::Fxaa,
            Saved::Mode(name) if name == "smaa" => Self::Smaa,
            Saved::Legacy(false) | Saved::Mode(_) => Self::Off,
        })
    }
}

/// The effective graphics settings as one comparable value.
///
/// The game loop needs to answer one question every frame: *is the
/// configuration the player asked for the configuration the renderer holds?*
/// Comparing the whole [`Settings`](crate::game::settings::Settings) struct would
/// compare unrelated fields (a window size, a binding), and comparing raw
/// strings would let two spellings of one preset look different. This value is
/// the engine-neutral projection both sides agree on: the effective settings
/// produce one, the renderer produces the same one for what it has resident,
/// and equality is the settled state.
///
/// The filtering preset is carried as its canonical name (`"low"`,
/// `"medium"`, `"high"`) rather than a renderer type, so the settings layer and
/// the renderer never have to import each other's internals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphicsSpec {
    /// The overall quality level: texture budgets and scene target.
    pub quality: QualityLevel,
    /// The lighting path, including optional material response. May be Low
    /// while texture quality remains Medium or High.
    pub lighting: QualityLevel,
    /// The canonical Texture Filtering preset name.
    pub filtering: &'static str,
    /// Whether the emissive/bloom chain runs.
    pub bloom: bool,
    /// Whether the scene receives FXAA before the visual style and UI.
    pub anti_aliasing: AntiAliasing,
    /// Whether probe cubemaps and the planar mirror exist.
    pub reflections: ReflectionQuality,
}

impl GraphicsSpec {
    /// The fresh-install configuration.
    pub const DEFAULT: Self = Self {
        quality: QualityLevel::DEFAULT,
        lighting: QualityLevel::DEFAULT,
        filtering: "high",
        bloom: true,
        anti_aliasing: AntiAliasing::Off,
        reflections: ReflectionQuality::DEFAULT,
    };
}

/// What the game loop owes the outstanding graphics request.
///
/// Derived only from engine-neutral values: the effective settings, what the
/// renderer has resident, the configuration a staged GPU install will commit
/// (`None` while the CPU preparation is still running, which snapshots the
/// request when staging starts) and the request that most recently failed to
/// apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GraphicsAction {
    /// The requested configuration is resident and nothing outstanding will
    /// replace it: no work is owed.
    Settled,
    /// The upload can finish. Any remaining frame settings can apply in place.
    AwaitCommit,
    /// The requested configuration is not resident and nothing outstanding
    /// will produce it: schedule (or restart) the transition.
    Schedule,
    /// An outstanding install targets a superseded configuration while the
    /// requested configuration is already resident: cancel it instead of
    /// letting it commit an older selection.
    CancelStale,
    /// The requested configuration already failed to apply. The player's
    /// selection stands, but the same request is not retried until it changes.
    Held,
}

/// What the game loop should do about the outstanding graphics request.
///
/// Pure and total, so the transition contract is testable without a GPU:
/// `staged` is the configuration an in-flight GPU install will commit (`None`
/// when the CPU preparation has not staged its resources yet, in which case it
/// will snapshot whatever is requested when it does), and `in_flight` is true
/// while any preparation is outstanding.
///
/// A staged upload with the requested texture budget can finish. Lighting,
/// reflections, filtering, AA and bloom do not require a new world. Reconcile
/// these after the upload commits, including a change back to resident values.
#[must_use]
pub fn graphics_action(
    requested: GraphicsSpec,
    applied: GraphicsSpec,
    staged: Option<GraphicsSpec>,
    failed: Option<GraphicsSpec>,
    in_flight: bool,
) -> GraphicsAction {
    if staged.is_some_and(|upload| upload.quality == requested.quality) {
        return GraphicsAction::AwaitCommit;
    }
    if requested == applied {
        return if staged.is_some() {
            GraphicsAction::CancelStale
        } else {
            GraphicsAction::Settled
        };
    }
    if in_flight && staged.is_none() {
        // The CPU preparation has not staged its resources yet; it will
        // snapshot the current request, so it already targets it.
        return GraphicsAction::AwaitCommit;
    }
    if failed == Some(requested) {
        return GraphicsAction::Held;
    }
    GraphicsAction::Schedule
}

/// Applies only the preset's edge cap; device and GPU budget checks belong to upload.
#[must_use]
pub fn fit_image(
    image: &crate::engine::materials::RawImage,
    level: QualityLevel,
    class: TextureClass,
) -> std::borrow::Cow<'_, crate::engine::materials::RawImage> {
    image
        .downscaled_to(level.budget(class))
        .map_or(std::borrow::Cow::Borrowed(image), std::borrow::Cow::Owned)
}
