//! Authored components, carry rules, triggers, fades and local effects.

use super::default_true;
use crate::engine::entities::components::StateValue;
use crate::engine::level::{
    BalloonDef, EventBindingDef, LevelDef, LevelSurfaces, authored_instance_id,
};
use serde::{Deserialize, Serialize};

/// Prompt shown for an interaction that names none.
pub const DEFAULT_INTERACTION_PROMPT: &str = "Interact";

/// One named option of a `material` component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialVariantDef {
    /// Variant name an action selects.
    pub name: String,
    /// Emission scale this variant selects; `0.0` makes the entity unlit.
    #[serde(default = "default_material_emission")]
    pub emission_scale: f32,
}

const fn default_material_emission() -> f32 {
    1.0
}

/// One typed component an authored entity carries.
///
/// Components are the reusable capabilities the runtime provides: an
/// `interactable` object can be aimed at, a `light` can be switched, a
/// `state` bag can be read by conditions, and so on. A component never carries
/// object-specific actions: the event bindings do that.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "component", rename_all = "snake_case")]
pub enum ComponentDef {
    /// Per-entity health, in half-heart HP units. Zero starting HP is dead
    /// unless the entity is immortal, in which case HP is not simulated.
    Health {
        max_hp: u16,
        starting_hp: u16,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        immortal: bool,
    },
    /// The entity can be aimed at and interacted with.
    Interactable {
        /// Prompt shown while aimed at; defaults to
        /// [`DEFAULT_INTERACTION_PROMPT`].
        #[serde(default)]
        prompt: Option<String>,
        /// Reach in metres; defaults to
        /// [`crate::engine::interact::DEFAULT_INTERACTION_REACH_M`] and is capped at
        /// [`crate::engine::interact::MAX_INTERACTION_REACH_M`].
        #[serde(default)]
        reach: Option<f32>,
        /// False starts the entity disabled: it is not aimable until an
        /// `enable` action runs.
        #[serde(default = "default_true")]
        enabled: bool,
        /// Display name a `toggle_label` action shows and hides.
        #[serde(default)]
        label: Option<String>,
    },
    /// The entity plays a named clip from its model's animation set.
    Animation {
        /// Clip name.
        clip: String,
        /// Playback rate multiplier; defaults to `1.0`.
        #[serde(default = "default_animation_speed")]
        speed: f32,
        /// Loop the clip; defaults to false (hold the last pose).
        #[serde(default)]
        looped: bool,
        /// Start playing immediately; defaults to false.
        #[serde(default)]
        playing: bool,
    },
    /// The entity emits a sound.
    Audio {
        /// Sound asset id.
        sound: String,
        /// Linear gain; defaults to `1.0`.
        #[serde(default = "default_audio_gain")]
        gain: f32,
        /// Loop until stopped.
        #[serde(default)]
        looped: bool,
        /// False starts muted.
        #[serde(default = "default_true")]
        enabled: bool,
        /// Start playing immediately.
        #[serde(default)]
        playing: bool,
        /// World follows simulation time; real continues at the original pitch.
        #[serde(default)]
        time_domain: crate::engine::audio::TimeDomain,
    },
    /// The entity is a light.
    Light {
        /// Initial illumination state; defaults to on.
        #[serde(default = "default_true")]
        enabled: bool,
        /// Whether a gameplay action can switch this light.
        #[serde(default)]
        switchable: bool,
        /// Emission scale of the visible face; defaults to `1.0`.
        #[serde(default = "default_material_emission")]
        emission_scale: f32,
    },
    /// The entity selects one of several emission profiles at runtime.
    Material {
        /// Every selectable variant; the first is the initial one when
        /// `current` is omitted.
        variants: Vec<MaterialVariantDef>,
        /// Initially selected variant; defaults to the first variant.
        #[serde(default)]
        current: Option<String>,
    },
    /// One typed state value on the entity.
    State {
        /// State name.
        name: String,
        /// Initial value.
        value: StateValue,
    },
    /// The entity removes itself after a bounded lifetime.
    Lifetime {
        /// Seconds until expiry; must be finite and positive.
        seconds: f32,
    },
    /// The entity is a steam emitter.
    Steam {
        /// Initial emitter state; defaults to on.
        #[serde(default = "default_true")]
        enabled: bool,
    },
    /// The entity is a water volume.
    Water {
        /// Initial swimming state; defaults to on.
        #[serde(default = "default_true")]
        enabled: bool,
    },
    /// Navigation agent metadata: the body this entity navigates with.
    NavAgent {
        /// Body radius in metres.
        radius: f32,
        /// Preferred speed in m/s.
        speed_mps: f32,
        /// Body height in metres; defaults to the player's standing height.
        #[serde(default = "default_nav_height")]
        height: f32,
        /// Largest surface rise the body walks up, in metres.
        #[serde(default = "default_nav_step_height")]
        step_height: f32,
        /// Largest walkable rise per metre of run.
        #[serde(default = "default_nav_max_slope")]
        max_slope: f32,
    },
    /// Navigation obstacle metadata: an explicit obstacle box for the bake.
    NavObstacle {
        /// `[width, height, depth]`; defaults to the entity's resolved size.
        #[serde(default)]
        size: Option<[f32; 3]>,
        /// False marks a purely decorative obstacle.
        #[serde(default = "default_true")]
        affects_nav: bool,
    },
    /// The entity runs a shared AI behavior.
    Ai(Box<crate::engine::ai::AiDef>),
    /// The AI stops and faces the player while a shared dynamic-light sample reaches it.
    LightResponse(LightResponseDef),
    /// The entity's opacity cycles on a looping authored period.
    Fade(FadeDef),
    /// One attached dynamic light on the entity.
    Glow(GlowDef),
    /// A single explicitly requested physical item attached to a posed hand.
    Carry(CarryDef),
    /// Hold a starter pistol and optionally engage explicit NPC instances.
    NpcPistol(crate::engine::entities::npc_pistol::Definition),
    /// One gently moving balloon with a fixed anchor and a curved string.
    Balloon(BalloonDef),
}

/// Authored one-item handoff contract. Offsets/rotations are in the named
/// animated node's local frame; the item keeps its authored scale and texture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CarryDef {
    /// Exact authored movable item identity; accepting a model alias is forbidden.
    pub item: String,
    /// Named posed node, e.g. the approved R2 `hand.R`.
    pub socket: String,
    /// Metres in socket space.
    #[serde(default)]
    pub offset: [f32; 3],
    /// XYZ local Euler degrees.
    #[serde(default)]
    pub rotation_degrees: [f32; 3],
    /// Loop while stationary after accepting the item.
    pub idle_clip: String,
    /// Loop while the ordinary AI navigator moves.
    pub walk_clip: String,
}

impl CarryDef {
    /// Bounded names and finite, local attachment transforms.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        [&self.item, &self.socket, &self.idle_clip, &self.walk_clip]
            .into_iter()
            .all(|text| !text.is_empty() && text.len() <= 96 && !text.chars().any(char::is_control))
            && self.offset.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
            && self
                .rotation_degrees
                .iter()
                .all(|v| v.is_finite() && v.abs() <= 360.0)
    }
}

/// An opt-in response to measured direct illumination from the handheld light.
///
/// The renderer supplies incident intensity after cone, distance and geometry
/// visibility. Threshold hysteresis and a short release hold prevent a soft
/// beam edge from alternating locomotion every frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LightResponseDef {
    /// Hide the body whenever direct handheld illumination is absent.
    /// This does not extend visibility through the locomotion release grace.
    #[serde(default)]
    pub reveal_only: bool,
    /// Incident intensity needed to start the response; finite `0 < v <= 8`.
    #[serde(default = "default_light_response_enter")]
    pub enter_intensity: f32,
    /// Intensity which maintains an existing response; `0 < v <= enter`.
    #[serde(default = "default_light_response_exit")]
    pub exit_intensity: f32,
    /// Seconds held after the beam leaves; finite `0 <= v <= 1`.
    #[serde(default = "default_light_response_release")]
    pub release_seconds: f32,
}

const fn default_light_response_enter() -> f32 {
    0.035
}

const fn default_light_response_exit() -> f32 {
    0.005
}

const fn default_light_response_release() -> f32 {
    0.20
}

impl Default for LightResponseDef {
    fn default() -> Self {
        Self {
            reveal_only: false,
            enter_intensity: default_light_response_enter(),
            exit_intensity: default_light_response_exit(),
            release_seconds: default_light_response_release(),
        }
    }
}

impl LightResponseDef {
    /// True when thresholds and the bounded release hold are meaningful.
    #[must_use]
    pub fn is_valid(self) -> bool {
        self.enter_intensity.is_finite()
            && self.exit_intensity.is_finite()
            && self.release_seconds.is_finite()
            && self.enter_intensity > 0.0
            && self.enter_intensity <= 8.0
            && self.exit_intensity > 0.0
            && self.exit_intensity <= self.enter_intensity
            && (0.0..=1.0).contains(&self.release_seconds)
    }
}

/// One authored `fade` cycle or proximity fade: a looping opacity animation,
/// or an opacity driven by the player's distance from the entity.
///
/// The cycle form (the historical one):
///
/// ```json
/// { "component": "fade", "period_seconds": 6.0, "phase": 0.25,
///   "min_opacity": 0.0, "max_opacity": 1.0, "enabled": true }
/// ```
///
/// The proximity form: when `near_radius` and `far_radius` are authored, the
/// entity fades out as the player approaches and fades back in as the player
/// retreats. `x`/`z` are irrelevant here; the distance is the player's
/// horizontal distance to the entity's live position.
///
/// ```json
/// { "component": "fade", "near_radius": 3.0, "far_radius": 6.0,
///   "fade_out_seconds": 1.5, "fade_in_seconds": 3.0 }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FadeDef {
    /// Cycle length in seconds; finite, `0 < p` and at most
    /// [`MAX_FADE_PERIOD_SECONDS`]. Defaults to
    /// [`DEFAULT_FADE_PERIOD_SECONDS`]; ignored when the proximity fields are
    /// authored.
    #[serde(default = "default_fade_period")]
    pub period_seconds: f32,
    /// Cycle phase in `0..=1`; omitted resolves the deterministic
    /// per-instance phase from [`default_fade_phase`].
    #[serde(default)]
    pub phase: Option<f32>,
    /// Lowest opacity of the cycle; defaults to `0.0`.
    #[serde(default = "default_fade_min_opacity")]
    pub min_opacity: f32,
    /// Highest opacity of the cycle; defaults to `1.0`.
    #[serde(default = "default_fade_max_opacity")]
    pub max_opacity: f32,
    /// False holds [`FadeDef::max_opacity`] instead of cycling; defaults to
    /// true.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Distance in metres at which the entity begins fading out as the player
    /// approaches; finite and `> 0`. Omitted keeps the cosine cycle.
    #[serde(default)]
    pub near_radius: Option<f32>,
    /// Distance in metres beyond which the entity begins fading back in;
    /// finite and `> near_radius`. Required exactly when `near_radius` is
    /// authored.
    #[serde(default)]
    pub far_radius: Option<f32>,
    /// Seconds the fade out takes across the full opacity range; finite,
    /// `> 0` and at most [`MAX_FADE_SECONDS`]. Defaults to
    /// [`DEFAULT_FADE_OUT_SECONDS`].
    #[serde(default)]
    pub fade_out_seconds: Option<f32>,
    /// Seconds the fade in takes across the full opacity range; finite, `> 0`
    /// and at most [`MAX_FADE_SECONDS`]. Defaults to
    /// [`DEFAULT_FADE_IN_SECONDS`].
    #[serde(default)]
    pub fade_in_seconds: Option<f32>,
}

impl FadeDef {
    /// The proximity contract, when both radii are authored.
    ///
    /// The two fade times resolve their documented defaults, so a validated
    /// level always carries a complete contract.
    #[must_use]
    pub fn proximity(&self) -> Option<ProximityFade> {
        let near_radius = self.near_radius?;
        let far_radius = self.far_radius?;
        Some(ProximityFade {
            near_radius,
            far_radius,
            fade_out_seconds: self.fade_out_seconds.unwrap_or(DEFAULT_FADE_OUT_SECONDS),
            fade_in_seconds: self.fade_in_seconds.unwrap_or(DEFAULT_FADE_IN_SECONDS),
        })
    }
}

/// The proximity half of a `fade` component: two hysteresis radii and the two
/// linear fade times.
///
/// The contract is the same the runtime controller implements: the entity
/// starts fading out once the player is inside `near_radius`, starts fading in
/// only once the player is beyond `far_radius`, and holds its current
/// direction between the two, so walking across the band never flaps. A fade
/// always advances from its *current* opacity at `1 / seconds` of the
/// `min_opacity..=max_opacity` range per second, so an interrupted fade
/// reverses with no jump.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProximityFade {
    /// Distance in metres at which the entity begins fading out.
    pub near_radius: f32,
    /// Distance in metres beyond which the entity begins fading back in.
    pub far_radius: f32,
    /// Seconds the fade out takes across the full opacity range.
    pub fade_out_seconds: f32,
    /// Seconds the fade in takes across the full opacity range.
    pub fade_in_seconds: f32,
}

/// Largest authored fade period, in seconds.
///
/// A bound, not a tuning knob: a fade shorter than a frame would alias and a
/// cycle longer than an hour is a typo that reads as a stuck entity.
pub const MAX_FADE_PERIOD_SECONDS: f32 = 3600.0;

/// Largest authored proximity fade time, in seconds.
///
/// A bound, not a tuning knob: ten minutes is already slower than any ghost
/// entrance, and a longer value is a typo that reads as a stuck entity.
pub const MAX_FADE_SECONDS: f32 = 600.0;

/// Cycle length a `fade` component uses when it authors none. The cycle is
/// ignored in proximity mode, so a proximity fade may omit it.
pub const DEFAULT_FADE_PERIOD_SECONDS: f32 = 6.0;

/// How long the proximity fade out takes when it authors no time.
pub const DEFAULT_FADE_OUT_SECONDS: f32 = 1.5;

/// How long the proximity fade in takes when it authors no time.
pub const DEFAULT_FADE_IN_SECONDS: f32 = 3.0;

const fn default_fade_period() -> f32 {
    DEFAULT_FADE_PERIOD_SECONDS
}

/// One authored `glow` component: a light attached to the entity or one of
/// its animated sockets.
///
/// ```json
/// { "component": "glow", "color": [0.45, 0.95, 1.0], "intensity": 0.6,
///   "range": 3.5, "socket": "flame", "offset": [0.0, 0.1, 0.0],
///   "fade": true }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlowDef {
    /// False removes the attached light until an `enable` action; defaults to true.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Linear colour; each channel finite in `0..=1`; defaults to warm white.
    #[serde(default = "default_glow_color")]
    pub color: [f32; 3],
    /// Intensity; defaults to `0.5`, finite between `0` and
    /// [`MAX_GLOW_INTENSITY`].
    #[serde(default = "default_glow_intensity")]
    pub intensity: f32,
    /// Reach in metres; defaults to `3.0`, finite between
    /// [`MIN_GLOW_RANGE_M`] and [`MAX_GLOW_RANGE_M`].
    #[serde(default = "default_glow_range")]
    pub range: f32,
    /// Animated joint/node name the light attaches to; omitted uses
    /// [`GlowDef::offset`].
    #[serde(default)]
    pub socket: Option<String>,
    /// Entity-local offset in metres; omitted is the entity origin. Each axis
    /// is finite with magnitude at most [`MAX_GLOW_OFFSET_M`].
    #[serde(default)]
    pub offset: [f32; 3],
    /// True multiplies the intensity by the entity's fade opacity; defaults
    /// to true.
    #[serde(default = "default_true")]
    pub fade: bool,
}

/// Largest authored glow intensity.
pub const MAX_GLOW_INTENSITY: f32 = 8.0;

/// Smallest authored glow range, in metres.
pub const MIN_GLOW_RANGE_M: f32 = 0.05;

/// Largest authored glow range, in metres.
pub const MAX_GLOW_RANGE_M: f32 = 64.0;

/// Largest absolute glow offset per entity-local axis, in metres.
pub const MAX_GLOW_OFFSET_M: f32 = 4.0;

const fn default_fade_min_opacity() -> f32 {
    0.0
}

const fn default_fade_max_opacity() -> f32 {
    1.0
}

const fn default_glow_color() -> [f32; 3] {
    [1.0, 0.86, 0.6]
}

const fn default_glow_intensity() -> f32 {
    0.5
}

const fn default_glow_range() -> f32 {
    3.0
}

/// Deterministic default fade phase for an instance id, in `0..1`.
///
/// The hash is FNV-1a over the id's bytes, reduced to its top 24 bits so the
/// fraction is exact in `f32` and can never reach `1.0`. Two different ids get
/// independent phases, and one id always gets the same phase, so a group of
/// ghosts desynchronises without an authored `phase` and a reload never
/// re-rolls it.
#[must_use]
pub fn default_fade_phase(instance_id: &str) -> f32 {
    const FNV_OFFSET_BASIS: u32 = 0x811c_9dc5;
    const FNV_PRIME: u32 = 0x0100_0193;
    // 2^24, exactly representable in f32.
    const DENOMINATOR: f32 = 16_777_216.0;
    let mut hash = FNV_OFFSET_BASIS;
    for byte in instance_id.as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    #[expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "the top 24 bits are exact in f32"
    )] // the top 24 bits are exact in f32
    let numerator = (hash >> 8_i32) as f32;
    numerator / DENOMINATOR
}

const fn default_animation_speed() -> f32 {
    1.0
}

const fn default_nav_height() -> f32 {
    crate::engine::collision::PLAYER_HEIGHT
}

const fn default_nav_step_height() -> f32 {
    crate::engine::collision::PLAYER_STEP_HEIGHT
}

const fn default_nav_max_slope() -> f32 {
    crate::engine::nav::NAV_MAX_SLOPE
}

const fn default_audio_gain() -> f32 {
    1.0
}

/// A sound-only entity, independent of visible props and model geometry.
/// Coordinates are world space; `spatial: false` produces ambient playback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "serialized loop, enable, initial playback and spatial policies are independent authoring choices"
)]
pub struct SoundEmitterDef {
    /// Optional near/far spatial attenuation; omission retains the cue defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attenuation: Option<[f32; 2]>,
    pub id: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub z: f32,
    pub sound: String,
    #[serde(default = "default_audio_gain")]
    pub gain: f32,
    #[serde(default)]
    pub looped: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub playing: bool,
    #[serde(default = "default_true")]
    pub spatial: bool,
    #[serde(default)]
    pub time_domain: crate::engine::audio::TimeDomain,
    #[serde(default)]
    pub bindings: Vec<EventBindingDef>,
}

/// Which occupants can activate an authored trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TriggerFilterDef {
    /// Only the player's feet, preserving the original level contract.
    #[default]
    Player,
    /// Authored rigid props whose pickup policy permits a player to carry them.
    Carryable,
    /// Live AI actors, including runtime spawns and native creatures.
    Npc,
    /// Physical items matching every supplied selector.
    Item {
        /// Exact catalog asset id; omitted accepts any item asset.
        #[serde(default)]
        asset: Option<String>,
        /// Exact stable placed instance id; omitted accepts any instance.
        #[serde(default)]
        instance: Option<String>,
        /// Restrict to held or unheld items; omitted accepts either.
        #[serde(default)]
        held: Option<bool>,
    },
    /// One exact shared entity identity, including a fixed prop, routed actor,
    /// fixture or named runtime spawn. Its live base position is sampled.
    Entity { instance: String },
    /// The player and all physical items, including held items.
    Any,
}

/// How a volume combines its eligible occupants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerOccupancyDef {
    /// Each eligible actor produces its own entry and exit events.
    #[default]
    PerActor,
    /// Emit on the first entry and final exit across all eligible actors.
    Aggregate,
}

/// Physical receipt policy, independent of the exact item and held selectors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemReceiptDef {
    /// Preserve conservative swept shape overlap, including rotating bodies.
    #[default]
    Overlap,
    /// The physical shape's bounding-box centre must cross the receiver.
    Centre,
    /// The centre must rest inside while the unheld dynamic body is asleep.
    SettledCentre,
}

/// One authored trigger volume.
///
/// The volume is an axis-aligned box: a rectangular `(x, z)` footprint and a
/// vertical `bottom_y..top_y` band. The shared entity runtime samples eligible
/// player, item and NPC sweeps after movement. It emits `enter_volume` and
/// `exit_volume` on occupancy edges and `dwell_volume` after a continuous
/// visit. Bindings own action, one-shot and cooldown policy.
///
/// ```json
/// { "id": "pit_hole_1", "x": 9.6, "z": -26.2, "width": 1.6, "depth": 1.6,
///   "bottom_y": -3.2, "top_y": -0.05,
///   "bindings": [{ "on": "enter_volume",
///                  "actions": [{ "action": "reset_to_start" }] }] }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerVolumeDef {
    /// Stable instance id. Omitted means the deterministic default
    /// `trigger_<n>` with `n` the 1-based authored position.
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Lowest world Y of the volume. Omitted resolves the walkable floor under
    /// the footprint centre (`0.0` outside every room).
    #[serde(default)]
    pub bottom_y: Option<f32>,
    /// Highest world Y of the volume. Omitted resolves
    /// `bottom_y + DEFAULT_TRIGGER_HEIGHT_M`.
    #[serde(default)]
    pub top_y: Option<f32>,
    /// Eligible occupants; omitted preserves player-only behavior.
    #[serde(default)]
    pub filter: TriggerFilterDef,
    /// Per-actor events, or first-enter/last-exit aggregate events.
    #[serde(default)]
    pub occupancy: TriggerOccupancyDef,
    /// Optional stricter physical-item receipt; player/entity points are unchanged.
    #[serde(default)]
    pub item_receipt: ItemReceiptDef,
    /// Continuous occupancy required for a dwell event (one second by default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dwell_seconds: Option<f32>,
    /// What the volume's occupancy edges do.
    #[serde(default)]
    pub bindings: Vec<EventBindingDef>,
}

impl TriggerVolumeDef {
    pub(crate) fn instance_id(&self, index: usize) -> String {
        authored_instance_id(self.id.as_deref()).map_or_else(
            || format!("trigger_{}", index.saturating_add(1)),
            str::to_owned,
        )
    }

    /// Footprint as `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }

    /// Resolved vertical bounds: authored values, or the level floor under the
    /// footprint centre plus [`DEFAULT_TRIGGER_HEIGHT_M`].
    #[must_use]
    pub fn resolved_y_bounds(&self, level: &LevelDef) -> (f32, f32) {
        let (x0, x1, z0, z1) = self.bounds();
        let floor = LevelSurfaces::new(level)
            .floor_y_at(f32::midpoint(x0, x1), f32::midpoint(z0, z1))
            .unwrap_or(0.0);
        let bottom = self.bottom_y.filter(|y| y.is_finite()).unwrap_or(floor);
        let top = self
            .top_y
            .filter(|y| y.is_finite())
            .unwrap_or(bottom + DEFAULT_TRIGGER_HEIGHT_M);
        (bottom, top)
    }
}

/// Default height of an area trigger whose `top_y` is omitted, in metres.
pub const DEFAULT_TRIGGER_HEIGHT_M: f32 = 2.0;

impl ComponentDef {
    /// Stable diagnostic name of this component kind.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Health {
                max_hp: _,
                starting_hp: _,
                immortal: _,
            } => "health",
            Self::Interactable {
                prompt: _,
                reach: _,
                enabled: _,
                label: _,
            } => "interactable",
            Self::Animation {
                clip: _,
                speed: _,
                looped: _,
                playing: _,
            } => "animation",
            Self::Audio {
                sound: _,
                gain: _,
                looped: _,
                enabled: _,
                playing: _,
                time_domain: _,
            } => "audio",
            Self::Light {
                enabled: _,
                switchable: _,
                emission_scale: _,
            } => "light",
            Self::Material {
                variants: _,
                current: _,
            } => "material",
            Self::State { name: _, value: _ } => "state",
            Self::Lifetime { seconds: _ } => "lifetime",
            Self::Steam { enabled: _ } => "steam",
            Self::Water { enabled: _ } => "water",
            Self::NavAgent {
                radius: _,
                speed_mps: _,
                height: _,
                step_height: _,
                max_slope: _,
            } => "nav_agent",
            Self::NavObstacle {
                size: _,
                affects_nav: _,
            } => "nav_obstacle",
            Self::Ai(_) => "ai",
            Self::LightResponse(_) => "light_response",
            Self::Fade(_) => "fade",
            Self::Glow(_) => "glow",
            Self::Balloon(_) => "balloon",
            Self::Carry(_) => "carry",
            Self::NpcPistol(_) => "npc_pistol",
        }
    }
}

/// One localized ambient effect emitter.
///
/// Steam uses a bounded plume of translucent billboards for presentation.
/// It has no collision and casts no shadow.
///
/// ```json
/// { "kind": "steam", "x": 4.0, "y": 0.0, "z": 2.0,
///   "width": 1.2, "depth": 0.8, "height": 1.8,
///   "count": 24, "size": 0.35, "drift": 0.25 }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectDef {
    /// Optional stable id, for diagnostics and future actions.
    #[serde(default)]
    pub id: Option<String>,
    /// Effect kind. Only `steam` exists.
    pub kind: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub z: f32,
    /// Emitter footprint width along X, in metres.
    #[serde(default = "default_effect_footprint_m")]
    pub width: f32,
    /// Emitter footprint depth along Z, in metres.
    #[serde(default = "default_effect_footprint_m")]
    pub depth: f32,
    /// Plume height above the emitter, in metres.
    #[serde(default = "default_effect_height_m")]
    pub height: f32,
    /// Particle budget. Bounded by [`MAX_EFFECT_PARTICLES`].
    #[serde(default = "default_effect_count")]
    pub count: u32,
    /// Particle billboard size, in metres.
    #[serde(default = "default_effect_size_m")]
    pub size: f32,
    /// Horizontal wander amplitude, in metres.
    #[serde(default)]
    pub drift: f32,
    /// Seconds one particle takes to cross the plume.
    #[serde(default = "default_effect_lifetime_s")]
    pub lifetime_seconds: f32,
    /// Material used for the billboards. Defaults to the built-in steam
    /// material.
    #[serde(default)]
    pub material: Option<String>,
    /// Initial emitter state; defaults to on.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// What this emitter's events do.
    #[serde(default)]
    pub bindings: Vec<EventBindingDef>,
}

const fn default_effect_footprint_m() -> f32 {
    0.8
}
const fn default_effect_height_m() -> f32 {
    1.6
}
const fn default_effect_count() -> u32 {
    24
}
const fn default_effect_size_m() -> f32 {
    0.35
}
const fn default_effect_lifetime_s() -> f32 {
    3.0
}

/// The material an effect uses when it names none.
pub const DEFAULT_STEAM_MATERIAL: &str = "core:steam_01";

/// The only effect kind the engine implements.
pub const EFFECT_KIND_STEAM: &str = "steam";

/// Hard cap on one effect's particle count.
pub const MAX_EFFECT_PARTICLES: u32 = 128;
/// Hard cap on the effects one level may declare.
pub const MAX_LEVEL_EFFECTS: usize = 64;
