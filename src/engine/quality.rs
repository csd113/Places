//! Runtime texture, illumination and reflection budgets.

/// Texture classes retain distinct sampling and cache identities.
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
    /// its horizontal and vertical wrap modes differ.
    Sky,
}

/// Resident image budget. The class still determines colour, data and wrapping semantics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextureQuality {
    LowMemory,
    #[default]
    Standard,
    Ultra,
}

impl TextureQuality {
    pub const ALL: [Self; 3] = [Self::LowMemory, Self::Standard, Self::Ultra];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LowMemory => "low_memory",
            Self::Standard => "standard",
            Self::Ultra => "ultra",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::LowMemory => "512 px (low memory)",
            Self::Standard => "1024 px",
            Self::Ultra => "2048 px",
        }
    }

    #[must_use]
    pub const fn edge(self) -> u32 {
        match self {
            Self::LowMemory => 512,
            Self::Standard => 1024,
            Self::Ultra => 2048,
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tier| tier.name().eq_ignore_ascii_case(name.trim()))
    }
}

/// Linear resolution of the 3D scene relative to the physical drawable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub enum RenderScale {
    #[serde(rename = "75%")]
    Percent75,
    #[serde(rename = "85%")]
    Percent85,
    #[default]
    #[serde(rename = "100%")]
    Native,
}

impl RenderScale {
    pub const ALL: [Self; 3] = [Self::Percent75, Self::Percent85, Self::Native];

    #[must_use]
    pub const fn percent(self) -> u32 {
        match self {
            Self::Percent75 => 75,
            Self::Percent85 => 85,
            Self::Native => 100,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Percent75 => "75%",
            Self::Percent85 => "85%",
            Self::Native => "100%",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim() {
            "75" | "75%" => Some(Self::Percent75),
            "85" | "85%" => Some(Self::Percent85),
            "100" | "100%" => Some(Self::Native),
            _ => None,
        }
    }
}

/// The five linked choices in a player preset. Display effects remain independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preset {
    pub scale: RenderScale,
    pub textures: TextureQuality,
    pub filtering: &'static str,
    pub lighting: QualityLevel,
    pub reflections: ReflectionQuality,
}

/// Overall presets and the four independent live lighting budgets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum QualityLevel {
    /// Simple lighting.
    Low,
    /// Balanced lighting.
    Medium,
    /// Full lighting and the fresh-install preset.
    #[default]
    High,
    /// Maximum lighting.
    Ultra,
}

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

    #[must_use]
    pub const fn lighting_label(self) -> &'static str {
        match self {
            Self::Low => "Simple",
            Self::Medium => "Balanced",
            Self::High => "Full",
            Self::Ultra => "Maximum",
        }
    }

    /// One definition for fresh defaults, saved preferences, overrides and live selection.
    #[must_use]
    pub const fn preset(self) -> Preset {
        let (scale, textures, filtering, reflections) = match self {
            Self::Low => (
                RenderScale::Percent75,
                TextureQuality::Standard,
                "low",
                ReflectionQuality::Simple,
            ),
            Self::Medium => (
                RenderScale::Percent85,
                TextureQuality::Standard,
                "medium",
                ReflectionQuality::Medium,
            ),
            Self::High => (
                RenderScale::Native,
                TextureQuality::Standard,
                "high",
                ReflectionQuality::Full,
            ),
            Self::Ultra => (
                RenderScale::Native,
                TextureQuality::Ultra,
                "high",
                ReflectionQuality::Full,
            ),
        };
        Preset {
            scale,
            textures,
            filtering,
            lighting: self,
            reflections,
        }
    }
}

/// The player-facing Reflections quality: which optional reflection sources
/// exist and at what probe resolution.
///
/// Independent of texture and lighting quality.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReflectionQuality {
    /// No dynamic reflection work: no probes, no planar mirror.
    Off,
    /// Compact cubemaps and short screen rays without planar captures.
    Simple,
    /// The intermediate probe resolution with the planar mirror enabled.
    Medium,
    /// The full probe resolution with the planar mirror enabled.
    #[default]
    Full,
}

impl ReflectionQuality {
    /// Every level, in selector order.
    pub const ALL: [Self; 4] = [Self::Off, Self::Simple, Self::Medium, Self::Full];

    /// The default a fresh install runs with.
    pub const DEFAULT: Self = Self::Full;

    /// Stable lowercase name, as written in `settings.json` and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Simple => "simple",
            Self::Medium => "medium",
            Self::Full => "full",
        }
    }

    /// Player-facing label for the settings screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Simple => "Simple",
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
        quality.preset().reflections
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
    /// Only a change to this field requires new image residency.
    pub textures: TextureQuality,
    /// Scene and scene-dependent attachments. Presentation remains native.
    pub scale: RenderScale,
    /// Direct, indirect and shadow budgets.
    pub lighting: QualityLevel,
    /// The canonical Texture Filtering preset name.
    pub filtering: &'static str,
    /// Whether the emissive/bloom chain runs.
    pub bloom: bool,
    /// Scene anti-aliasing before visual style and UI composition.
    pub anti_aliasing: AntiAliasing,
    /// Whether probe cubemaps and the planar mirror exist.
    pub reflections: ReflectionQuality,
}

impl GraphicsSpec {
    /// The fresh-install configuration.
    pub const DEFAULT: Self = Self {
        textures: QualityLevel::DEFAULT.preset().textures,
        scale: QualityLevel::DEFAULT.preset().scale,
        lighting: QualityLevel::DEFAULT.preset().lighting,
        filtering: QualityLevel::DEFAULT.preset().filtering,
        bloom: true,
        anti_aliasing: AntiAliasing::Off,
        reflections: QualityLevel::DEFAULT.preset().reflections,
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
/// reflections, scene scale, filtering, AA and bloom can apply in place. Reconcile
/// these after the upload commits, including a change back to resident values.
#[must_use]
pub fn graphics_action(
    requested: GraphicsSpec,
    applied: GraphicsSpec,
    staged: Option<GraphicsSpec>,
    failed: Option<GraphicsSpec>,
    in_flight: bool,
) -> GraphicsAction {
    if staged.is_some_and(|upload| upload.textures == requested.textures) {
        return GraphicsAction::AwaitCommit;
    }
    if in_flight && requested.textures == applied.textures {
        // A graphics rebuild is obsolete even when the new frame controls differ.
        // The caller alone can cancel a graphics install, never a map change.
        return GraphicsAction::CancelStale;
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
