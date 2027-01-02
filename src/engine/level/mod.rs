//! The authored level record, its public schema and shared geometry queries.

mod balloon;
mod celestial;
mod colliders;
pub(crate) mod construction;
pub mod environment;
mod estimates;
mod ground;
mod opening_shape;
mod runtime_collision;
mod schema;
pub(crate) mod structure;
mod surfaces;
mod tessellation;
pub(crate) mod trim;
mod wall_segment;
mod wall_slices;
mod water_motion;
pub(crate) mod zombie_horde;

pub(crate) use colliders::opening_glass_bounds;
use estimates::clamped_ceil_u64;
pub use estimates::{
    ENTITY_TRIANGLE_BUDGET, GeometryEstimate, MAX_ANIMATION_CHANNELS, MAX_ARCHWAY_EXTRA_QUADS,
    MAX_BASEBOARD_QUADS, MAX_COLUMN_QUADS, MAX_GUARDRAIL_EXTRA_QUADS, MAX_HALF_WALL_QUADS,
    MAX_LEVEL_ARCHWAYS, MAX_LEVEL_AREA_TRIGGERS, MAX_LEVEL_BASEBOARDS, MAX_LEVEL_CEILING_LIGHTS,
    MAX_LEVEL_COLUMNS, MAX_LEVEL_FLOOR_AREA_M2, MAX_LEVEL_FLOOR_PATCHES, MAX_LEVEL_FLOOR_REGIONS,
    MAX_LEVEL_GUARDRAILS, MAX_LEVEL_HALF_WALLS, MAX_LEVEL_JSON_BYTES, MAX_LEVEL_LADDERS,
    MAX_LEVEL_MATERIALS, MAX_LEVEL_PROP_MODELS, MAX_LEVEL_PROP_VERTICES, MAX_LEVEL_PROPS,
    MAX_LEVEL_RAMPS, MAX_LEVEL_ROOMS, MAX_LEVEL_STAIRS, MAX_LEVEL_TEXTURE_BYTES,
    MAX_LEVEL_THRESHOLDS, MAX_LEVEL_TIMERS, MAX_LEVEL_VERTICES, MAX_LEVEL_WALLS,
    MAX_LEVEL_WATER_VOLUMES, MAX_PROP_ANIMATIONS, MAX_PROP_IMAGES, MAX_PROP_JOINTS,
    MAX_PROP_MATERIALS, MAX_PROP_MORPH_TARGETS, MAX_PROP_MORPH_TARGETS_PER_MODEL,
    MAX_PROP_PRIMITIVES, MAX_PROP_QUADS, MAX_PROP_TEXTURE_BYTES, MAX_PROP_TEXTURE_SIZE,
    MAX_PROP_TRIANGLES, MAX_PROP_VERTICES, MAX_RAMP_EXTRA_QUADS, MAX_ROOM_EXTENT_M,
    MAX_ROOM_HEIGHT_M, MAX_STAIR_EXTRA_QUADS, MAX_THRESHOLD_QUADS, MAX_WALL_OPENINGS,
    PROP_TEXTURE_NATIVE_SIZE, PROP_TEXTURE_PACK_BUDGET_BYTES, PROP_TRIANGLE_BUDGET,
    PROP_TRIANGLE_REVIEW, PROP_TRIANGLE_TARGET,
};
pub use schema::actions::{
    ActionDef, ConditionDef, EventBindingDef, EventKindName, MAX_ACTIONS_PER_SOURCE,
    MAX_BINDINGS_PER_ENTITY, validate_message, validate_run_feedback,
};
pub use schema::atmosphere::{
    DEFAULT_FOG_FALLOFF_M, FogRegionDef, GlobalIlluminatorDef, GlobalIlluminatorKind, GroundFogDef,
    MAX_FOG_REGION_DENSITY, MAX_FOG_REGION_ID_CHARS, MAX_FOG_REGIONS, MAX_GLOBAL_ILLUMINATORS,
    MAX_SKY_AMBIENT, MAX_SKY_BRIGHTNESS, MAX_VOID_WALL_ID_CHARS, MAX_VOID_WALL_QUADS,
    MAX_VOID_WALLS, SkyDef, VoidWallDef, VoidWallFace, VoidWallFaces,
};
pub use schema::components::{
    CarryDef, ComponentDef, DEFAULT_FADE_IN_SECONDS, DEFAULT_FADE_OUT_SECONDS,
    DEFAULT_FADE_PERIOD_SECONDS, DEFAULT_INTERACTION_PROMPT, DEFAULT_STEAM_MATERIAL,
    DEFAULT_TRIGGER_HEIGHT_M, EFFECT_KIND_STEAM, EffectDef, FadeDef, GlowDef, ItemReceiptDef,
    LightResponseDef, MAX_EFFECT_PARTICLES, MAX_FADE_PERIOD_SECONDS, MAX_FADE_SECONDS,
    MAX_GLOW_INTENSITY, MAX_GLOW_OFFSET_M, MAX_GLOW_RANGE_M, MAX_LEVEL_EFFECTS, MIN_GLOW_RANGE_M,
    MaterialVariantDef, ProximityFade, SoundEmitterDef, TriggerFilterDef, TriggerOccupancyDef,
    TriggerVolumeDef, default_fade_phase,
};
pub use schema::decals::{
    DecalAlign, DecalDef, DecalSurface, FloorPatchDef, MAX_DECAL_QUADS, MAX_DECAL_SIZE_M,
    MAX_LEVEL_DECALS, decal_quad_points, decal_quad_points_rotated,
};
pub use schema::doors::{
    DoorDef, DoorFrame, DoorKind, DoorMaterials, DoorObstruction, DoorStartState, DoorSwing,
    MAX_DOOR_DIMENSION_M, MAX_DOOR_FRAME_DEPTH_M, MAX_DOOR_SPEED_DEGREES, MAX_DOOR_SWING_DEGREES,
    MAX_LEVEL_DOORS, MIN_DOOR_SWING_DEGREES, SAUNA_DOOR_GLASS_MATERIAL,
    STANDALONE_DOOR_FRAME_DEPTH_M, door_materials,
};
pub(crate) use schema::flights::STAIR_CONTACT_EPS_M;
pub use schema::flights::{
    LadderDef, MAX_RAMP_RISE_M, MAX_RAMP_SLOPE, MAX_STAIR_RISER_M, MIN_STAIR_TREAD_M, RampDef,
    RampSurface, StairDef, StairSurface,
};
pub use schema::lights::{
    AnimatedEmissionDef, FLUORESCENT_PANEL_HOUSING_MATERIAL, FixtureAlign, LightDef,
    LightFixtureDef, LightMount, LightShapeKind, MAX_LEVEL_LIGHT_SOURCES, MAX_PROP_LIGHTS,
    StaticSwitchMode, fixture_face_material_index,
};
pub use schema::presentation::{PresentationLocks, TextureFilteringLock, VisualStyleLock};
pub use schema::props::{
    AnimatedDoorBox, AnimatedDoorDef, DEFAULT_FLOAT_PERIOD_S, MAX_FLOAT_HEEL_DEGREES,
    MAX_LEVEL_FLOAT_PROPS, MAX_LEVEL_PHYSICS_PROPS, MAX_PROP_SPAN_LENGTH_M, PROP_FALLBACK_SIZE,
    PROP_SPAN_COLLISION_STEP_M, PropDef, PropEmissionDef, PropFloatDef, PropLightControl,
    PropSpanDef,
};
pub use schema::rooms::{
    CeilingProfileDef, DEFAULT_CEILING_HEIGHT_M, FloorRegionDef, MusicId, ROOM_EDGE_EPS_M,
    RoomAmbience, RoomDef, ceiling_y_for_volume,
};
pub(crate) use schema::routes::valid_scope;
pub use schema::routes::{
    EntityRouteDef, MAX_LEVEL_ROUTES, MAX_ROUTE_PLAY_SECONDS, MAX_ROUTE_SPEED_MPS, MAX_ROUTE_STEPS,
    MAX_ROUTE_WAIT_SECONDS, RouteControl, RouteStepDef,
};
pub use schema::structures::{
    ARCHWAY_MIN_PIER_M, ARCHWAY_SEGMENTS, ArchitectureBox, ArchwayDef, BASEBOARD_DEFAULT_HEIGHT_M,
    BASEBOARD_DEFAULT_THICKNESS_M, BaseboardDef, BaseboardUvProjection, ColumnDef,
    GUARDRAIL_DEFAULT_HEIGHT_M, GUARDRAIL_DEFAULT_POST_SPACING_M, GUARDRAIL_MIDRAIL_THICKNESS_M,
    GUARDRAIL_MIDRAIL_TOP_M, GUARDRAIL_POST_SIZE_M, GUARDRAIL_RAIL_THICKNESS_M,
    GUARDRAIL_RAIL_WIDTH_M, GuardrailDef, MAX_LEVEL_PILLARS, PILLAR_COLLISION_BANDS,
    PILLAR_COLLISION_MAX_SPAN_DEGREES, PillarDef, THRESHOLD_DEFAULT_HEIGHT_M,
    THRESHOLD_DEFAULT_THICKNESS_M, ThresholdDef, TrimDef, TrimPlacement,
};
pub use schema::walls::{
    ARC_COLLISION_STEPS, ArcWallDef, DEFAULT_ARC_SWEEP_DEGREES, DEFAULT_ARC_WALL_THICKNESS_M,
    GlassFrosting, HalfWallDef, MAX_LEVEL_ARC_WALLS, OPENING_GLASS_THICKNESS_M,
    RIBBED_WINDOW_GLASS, ROUND_SEGMENTS_DEFAULT, ROUND_SEGMENTS_MAX, ROUND_SEGMENTS_MIN, WallAxis,
    WallDef, WallOpeningDef, round_point, round_segments_for,
};
pub(crate) use schema::walls::{
    ArcStation, MIN_WALL_ARCH_WIDTH, OpeningFit, is_ribbed_window_glass,
};
pub(in crate::engine) use schema::water::WATER_DISC_SEGMENTS;
pub use schema::water::{
    CausticsDef, DEFAULT_WATER_MATERIAL, DEFAULT_WATER_OPACITY, WaterShape, WaterSoundProfile,
    WaterVolumeDef,
};
use schema::{bool_is_true, default_true};
pub(crate) use wall_slices::WALL_SLICE_EPS;
pub use wall_slices::{WallSlice, wall_solid_slices, wall_solid_slices_profiled};
use wall_slices::{
    WallSliceDetail, clamp_wall_opening, wall_slice_base, wall_solid_slices_with_span_maximum,
    wall_top_at,
};

pub use balloon::{BalloonColor, BalloonDef};
pub use celestial::CelestialVisualDef;
pub use ground::GroundSurfaces;
pub(crate) use opening_shape::OpeningFacet;
pub use opening_shape::OpeningShape;
use opening_shape::facet_at;
pub use runtime_collision::{
    Ladder, Ladders, WalkableCeiling, WalkableFloor, WaterSample, WaterVolume, WaterVolumes,
};
pub(crate) use runtime_collision::{MeshClearance, PhysicalPatch};
pub use surfaces::{
    FLOOR_CUT_EPS, LevelSurfaces, MIN_STRUCTURE_M, RIM_BACKING, RIM_PROBE_M, RIM_SEGMENT_M,
    RoomFloorGrid, SegmentSlice, axis_positions, cut_positions, wall_point,
};
pub(crate) use surfaces::{FlightPart, FloorEdge, FloorRect};
pub(in crate::engine) use tessellation::{surface_cells, wall_segments};
pub use wall_segment::{WallFrame, WallSegmentDef};
pub use water_motion::WaterMotionDef;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::engine::entities::sequences::SequenceDef;
use crate::engine::entities::spawn::{SpawnGroupDef, SpawnPointDef, SpawnTemplateDef};
use crate::engine::entities::timers::TimerDef;

/// Authored gloss is a finite coefficient, from matte to fully glossy.
pub(crate) fn valid_shine(coefficient: f32) -> bool {
    (0.0..=1.0).contains(&coefficient)
}

/// A level's reference to one surface material: the material id plus an
/// optional per-surface `shine` override.
///
/// The id keeps its meaning from the material definition (its texture, tint,
/// sheen colour and reflection behaviour); the override only changes how
/// glossy *this* surface is, so a level can lay matte institutional linoleum
/// without a second catalog material. `None` keeps the material's own default.
///
/// Authoring is a sibling key in the level JSON:
///
/// ```json
/// { "material": "core:linoleum_polished_01", "shine": 0.05 }
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MaterialRef<'a> {
    /// Material id exactly as the level wrote it.
    pub id: &'a str,
    /// Author-facing per-surface shine, `0.0..=1.0`; `None` keeps the
    /// material's default.
    pub shine: Option<f32>,
}

impl<'a> MaterialRef<'a> {
    /// A reference that keeps the material's default shine.
    #[must_use]
    pub const fn id(id: &'a str) -> Self {
        Self { id, shine: None }
    }

    /// A reference with an optional per-surface shine override.
    #[must_use]
    pub const fn with_shine(id: &'a str, shine: Option<f32>) -> Self {
        Self { id, shine }
    }

    /// A surface may change the finish independently of the inherited material.
    /// Selecting an explicit material starts from that material's own finish.
    #[must_use]
    pub(crate) const fn layer(self, material: Option<&'a str>, shine: Option<f32>) -> Self {
        match material {
            Some(id) => Self::with_shine(id, shine),
            None if shine.is_some() => Self::with_shine(self.id, shine),
            None => self,
        }
    }

    /// True when a shine value has been authored for this surface.
    #[must_use]
    pub const fn has_shine(&self) -> bool {
        self.shine.is_some()
    }
}

// Optional authored identities share one blank/whitespace policy with the editor.
pub(crate) fn authored_instance_id(id: Option<&str>) -> Option<&str> {
    id.map(str::trim).filter(|trimmed| !trimmed.is_empty())
}

/// Player initial spawn position and orientation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnDef {
    pub x: f32,
    pub z: f32,
    #[serde(default)]
    pub yaw_degrees: f32,
}

/// Default material codes for room surfaces.
///
/// Each id has a matching `*_shine` override so a level can make every default
/// floor matte (or every default wall slightly satin) in one place; an omitted
/// shine keeps the material's own default.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LevelDefaults {
    #[serde(default)]
    pub wall: String,
    #[serde(default)]
    pub floor: String,
    #[serde(default)]
    pub ceiling: String,
    /// Per-surface shine override for [`Self::wall`].
    #[serde(default)]
    pub wall_shine: Option<f32>,
    /// Per-surface shine override for [`Self::floor`].
    #[serde(default)]
    pub floor_shine: Option<f32>,
    /// Per-surface shine override for [`Self::ceiling`].
    #[serde(default)]
    pub ceiling_shine: Option<f32>,
}

impl LevelDefaults {
    /// The default wall material reference.
    #[must_use]
    pub fn wall_ref(&self) -> MaterialRef<'_> {
        MaterialRef::with_shine(&self.wall, self.wall_shine)
    }

    /// The default floor material reference.
    #[must_use]
    pub fn floor_ref(&self) -> MaterialRef<'_> {
        MaterialRef::with_shine(&self.floor, self.floor_shine)
    }

    /// The default ceiling material reference.
    #[must_use]
    pub fn ceiling_ref(&self) -> MaterialRef<'_> {
        MaterialRef::with_shine(&self.ceiling, self.ceiling_shine)
    }
}

impl Default for LevelDefaults {
    fn default() -> Self {
        Self {
            wall: "core:wallpaper_yellow_01".into(),
            floor: "core:carpet_beige_01".into(),
            ceiling: "core:ceiling_panel_01".into(),
            wall_shine: None,
            floor_shine: None,
            ceiling_shine: None,
        }
    }
}

/// One intent annotation for the map geometry checker.
///
/// A plan rectangle where a named **heuristic** finding is deliberate — an
/// open-plan edge between two rooms, a carpet hole, a pit — and must not be
/// reported. The checker reads these; the runtime ignores them. An annotation
/// never suppresses a confirmed defect and only covers its own rectangle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeometryIntentDef {
    /// Check id to suppress (`room-leak`, `missing-wall`, `ghost-collider`,
    /// `curve-coarse`, ...); omitted suppresses every heuristic check inside
    /// the rectangle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<String>,
    /// Minimum corner of the annotation's footprint, like a wall.
    pub x: f32,
    pub z: f32,
    pub width: f32,
    pub depth: f32,
    /// Why the space is intentional. Free text for the report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl GeometryIntentDef {
    /// Footprint `(x0, x1, z0, z1)`, normalised.
    #[must_use]
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        (
            self.x.min(self.x + self.width),
            self.x.max(self.x + self.width),
            self.z.min(self.z + self.depth),
            self.z.max(self.z + self.depth),
        )
    }

    /// True when this annotation covers `(x, z)` for `check`.
    #[must_use]
    pub fn covers(&self, check: &str, x: f32, z: f32) -> bool {
        let (x0, x1, z0, z1) = self.bounds();
        x >= x0
            && x <= x1
            && z >= z0
            && z <= z1
            && self.check.as_deref().is_none_or(|name| name == check)
    }
}

/// The only level format version the engine reads.
///
/// The engine is pre-release and there is exactly one current schema; a level
/// whose `format_version` differs is rejected by name rather than migrated.
pub const LEVEL_FORMAT_VERSION: u32 = 1;

/// Identifies the current level schema independently of historical revision numbers.
pub const LEVEL_SCHEMA: &str = "places-level";

fn deserialize_level_schema<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let schema = String::deserialize(deserializer)?;
    if schema != LEVEL_SCHEMA {
        return Err(serde::de::Error::custom(
            "unsupported level schema; recreate the source using places-level revision 1",
        ));
    }
    Ok(schema)
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if requires a borrowed field callback"
)]
const fn bool_is_false(value: &bool) -> bool {
    !*value
}

/// The level definition: rooms, geometry, props, fixtures and interactions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LevelDef {
    /// Copied rules identity and movement override; absent on legacy maps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_mode: Option<crate::engine::game_mode::ModeInfo>,
    /// Authored placements and links belong to this level, outside portable mode rules.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zombie_horde_spawns: Vec<zombie_horde::Spawn>,
    /// Team starts are level-relative. Changing presets never moves them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prop_hunt: Option<crate::engine::game_mode::PropHuntDef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encounter: Option<crate::engine::entities::encounter::EncounterDef>,
    /// Map-dependent inventory; tools remain distinct from carried physics props.
    #[serde(default)]
    pub tools: crate::engine::tools::ToolSettings,
    /// Reusable health rules selected for this map.
    #[serde(default)]
    pub health: crate::engine::health::HealthSettings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elevators: Vec<crate::engine::elevator::ElevatorDef>,
    /// Standalone distributable release; owning projects supply their own version.
    #[serde(default)]
    pub package_version: crate::engine::package::release::ReleaseVersion,
    /// Opt-in local gameplay checkpoints. Omission preserves fresh-run behavior.
    #[serde(default, skip_serializing_if = "bool_is_false")]
    pub saving: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acoustic_materials: crate::engine::audio::acoustics::AcousticMaterials,
    /// Legacy request for full switch behaviour. Every runtime quality supports it.
    #[serde(default, skip_serializing_if = "bool_is_false")]
    pub requires_full_lighting: bool,
    /// Presentation only. Console override lasts until the next map load.
    #[serde(default = "default_true", skip_serializing_if = "bool_is_true")]
    pub crosshair: bool,
    /// Explicit permitted transition destinations, validated against project membership.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transitions: Vec<String>,
    /// Optional named player entry points, independent of the default spawn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arrivals: Vec<crate::engine::entities::logic::ArrivalDef>,
    /// Headless entities in the ordinary event/action namespace.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logic_nodes: Vec<crate::engine::entities::logic::LogicNodeDef>,
    /// Authoring references resolved only through the owning project.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<crate::engine::project::ProjectPath>,
    /// Compiler snapshot for this single map; never read from the filesystem by Play.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub script_sources: Vec<crate::engine::scripting::ScriptSource>,
    #[serde(deserialize_with = "deserialize_level_schema")]
    pub schema: String,
    pub format_version: u32,
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub author: String,
    /// Independent authored visual-style and texture-filtering locks.
    ///
    /// An omitted or empty value leaves each player's own saved settings in
    /// charge. Locks are presentation-only: they do not change quality,
    /// lighting, resolution or performance preferences.
    #[serde(default, skip_serializing_if = "PresentationLocks::is_unlocked")]
    pub presentation: PresentationLocks,
    /// Optional visible sky with independent indirect radiance.
    #[serde(default)]
    pub sky: Option<SkyDef>,
    /// Fixed authored display presentation and global atmosphere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<environment::EnvironmentDef>,
    /// Optional presentation-only weather; omission preserves every existing default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather: Option<crate::engine::weather::WeatherDef>,
    /// Optional alternate presentation selected by the `toggle_weather` action.
    /// A newly loaded world always begins with `weather`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather_alternate: Option<crate::engine::weather::WeatherDef>,
    /// Optional cycle; omission leaves manual weather controls in charge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather_cycle: Option<crate::engine::weather::WeatherCycleDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global_illuminators: Vec<GlobalIlluminatorDef>,
    /// Optional regional fog volumes, in authoring order.
    ///
    /// Each region thickens the air inside its own world-space box. Empty on
    /// every level that does not ask for one, and omitted from the serialized
    /// level entirely, so a fog-less level round-trips byte-identically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fog_regions: Vec<FogRegionDef>,
    /// Independently authored ground mist. Regional and ground fog together
    /// admit at most `MAX_FOG_REGIONS` volumes; both use one renderer pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ground_fog: Vec<GroundFogDef>,
    /// Every room section, in ownership order.
    #[serde(default)]
    pub rooms: Vec<RoomDef>,
    pub spawn: SpawnDef,
    #[serde(default)]
    pub defaults: LevelDefaults,
    #[serde(default)]
    pub walls: Vec<WallDef>,
    /// Free-angle straight runs, with their own ordered centreline endpoints.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wall_segments: Vec<WallSegmentDef>,
    #[serde(default)]
    pub floor_patches: Vec<FloorPatchDef>,
    /// Rectangular local floor areas with their own vertical offset (recesses,
    /// raised platforms).
    #[serde(default)]
    pub floor_regions: Vec<FloorRegionDef>,
    /// Rectangular bodies of water: surface, footprint and swimming contract.
    #[serde(default)]
    pub water: Vec<WaterVolumeDef>,
    /// Climbable ladder volumes: footprint, vertical reach and the direction
    /// the climber faces.
    #[serde(default)]
    pub ladders: Vec<LadderDef>,
    /// Straight sloped walking surfaces (ramps).
    #[serde(default)]
    pub ramps: Vec<RampDef>,
    /// Straight stepped walking surfaces (staircases).
    #[serde(default)]
    pub stairs: Vec<StairDef>,
    /// Solid half-height walls: partitions, parapets and knee walls.
    #[serde(default)]
    pub half_walls: Vec<HalfWallDef>,
    /// Solid square or rectangular columns/posts.
    #[serde(default)]
    pub columns: Vec<ColumnDef>,
    /// Opaque void wall / floor boxes: real surfaces that hide the void.
    ///
    /// Omitted from the serialized level when empty, so a level without one
    /// round-trips byte-identically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub void_walls: Vec<VoidWallDef>,
    /// Data-authored arc (curved) walls on a circular plan.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arc_walls: Vec<ArcWallDef>,
    /// Solid circular pillars.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pillars: Vec<PillarDef>,
    /// Arched openings through a wall block.
    #[serde(default)]
    pub archways: Vec<ArchwayDef>,
    /// Guardrails and stair handrails.
    #[serde(default)]
    pub guardrails: Vec<GuardrailDef>,
    /// Floor threshold strips: the transition between two floor materials.
    #[serde(default)]
    pub thresholds: Vec<ThresholdDef>,
    /// Baseboard / skirting runs along a wall.
    #[serde(default)]
    pub baseboards: Vec<BaseboardDef>,
    /// Local surface decals (signs, floor markings, warnings).
    #[serde(default)]
    pub decals: Vec<DecalDef>,
    /// Every placed fixture in stable source order.
    ///
    /// The key holds every fixture, including wall-mounted ones, which author
    /// `"mount": "wall"` plus a world-space `y`. A fixture is visible geometry
    /// that owns one generic light; lights attached to props live on the prop
    /// instead (see [`PropDef::lights`]).
    #[serde(default)]
    pub ceiling_lights: Vec<LightFixtureDef>,
    /// Placed props / furniture / appliances.
    #[serde(default)]
    pub props: Vec<PropDef>,
    /// Interactive door leaves with their own state machine, collision and
    /// map-wireable actions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub doors: Vec<DoorDef>,
    /// Localized ambient effects (sauna steam and future emitters).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<EffectDef>,
    /// Sound-only ambient or positional entities, using installed built-in cues.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sound_emitters: Vec<SoundEmitterDef>,
    /// Authored trigger volumes: entering or leaving emits an event.
    #[serde(default)]
    pub volumes: Vec<TriggerVolumeDef>,
    /// Authored timers: one entity each, whose `on: "timer"` bindings run when
    /// the timer fires.
    #[serde(default)]
    pub timers: Vec<TimerDef>,
    /// Authored sequences: ordered steps an entity runs as one operation.
    #[serde(default)]
    pub sequences: Vec<SequenceDef>,
    /// Authored spawn templates: typed prefabs an action can instantiate.
    #[serde(default)]
    pub spawn_templates: Vec<SpawnTemplateDef>,
    /// Authored spawn points: where a template appears.
    #[serde(default)]
    pub spawn_points: Vec<SpawnPointDef>,
    /// Authored spawn groups: at-most-one-active rules for spawn points.
    #[serde(default)]
    pub spawn_groups: Vec<SpawnGroupDef>,
    /// Authored movement/pose routes for placed entities, keyed by instance
    /// id.
    #[serde(default)]
    pub routes: Vec<EntityRouteDef>,
    /// Material glow animations. This presentation channel is independent
    /// of circuit and fixture power. Use light actions for electrical changes.
    #[serde(default)]
    pub animated_emissions: Vec<AnimatedEmissionDef>,
    /// One intent annotation for the map geometry checker.
    ///
    /// A plan rectangle where a named **heuristic** finding is deliberate — an
    /// open-plan edge between two rooms, a carpet hole, a pit — and must not be
    /// reported. The checker reads these; the runtime ignores them. An
    /// annotation never suppresses a confirmed defect and only covers its own
    /// rectangle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub geometry_intent: Vec<GeometryIntentDef>,
}

/// Distance below which a grid-aligned fixture counts as already settled: a
/// snap that moves a centre by less than this is float residue, not a move.
pub const ALIGN_SETTLED_EPS_M: f32 = 1.0e-4;

/// The snapped centre of one grid-aligned ceiling fixture, or `None` when the
/// fixture does not qualify for grid alignment.
///
/// See [`LevelDef::align_ceiling_fixtures`] for the qualification rules and the
/// snap formula. `default_ceiling` is [`LevelDefaults::ceiling`], used when the
/// room over the fixture does not override its ceiling material.
fn grid_aligned_fixture_centre(
    surfaces: &LevelSurfaces<'_>,
    default_ceiling: &str,
    light: &LightFixtureDef,
    materials: &crate::engine::materials::MaterialTable,
) -> Option<(f32, f32)> {
    if light.align != FixtureAlign::Grid || light.mount != LightMount::Ceiling {
        return None;
    }
    if !light.x.is_finite() || !light.z.is_finite() {
        return None;
    }
    if crate::engine::lighting::fixture_profile(&light.fixture).kind
        != crate::engine::lighting::FixtureKind::FluorescentPanel
    {
        return None;
    }
    if !surfaces.ceiling_is_flat_at(light.x, light.z) {
        return None;
    }
    let room = surfaces.room_at(light.x, light.z)?;
    // The geometry builder resolves a room ceiling exactly this way: the
    // room's own `ceiling_material` first, else the level default. Only the
    // material's id matters for tiling, so the table lookup below sees the
    // same period the ceiling mesh tiles at.
    let material_id = room
        .ceiling_material
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| default_ceiling.trim());
    // The visible panel module, not the sheet repeat: a ceiling sheet may
    // paint four 1 m panels inside a 2 m texture tile, and a fixture belongs
    // at a panel's centre rather than on the T-bar between four of them.
    let period = materials.entry_of(material_id)?.grid_metres;
    if !period.is_finite() || period <= 0.0 {
        return None;
    }
    Some(ceiling_grid_centre(room, light.x, light.z, period))
}

/// Centre of the nearest panel in the room's tile frame. Both interactive
/// fixture placement and preparation use the material's valid grid period.
pub(crate) fn ceiling_grid_centre(room: &RoomDef, x: f32, z: f32, period: f32) -> (f32, f32) {
    let half = period * 0.5;
    let snap = |value: f32| period.mul_add(((value - half) / period).round(), half);
    let (local_x, local_z) = room.ceiling_tile_local(x, z);
    room.ceiling_tile_world(snap(local_x), snap(local_z))
}

impl LevelDef {
    /// Authored movable physics reset groups, in placement order.
    /// Several bodies may name the same group; developer-spawned profiles do
    /// not create an authored group or an action reference.
    pub fn physics_reset_groups(&self) -> impl Iterator<Item = &str> {
        self.props
            .iter()
            .filter(|prop| prop.is_physics_movable())
            .filter_map(|prop| prop.physics.as_ref()?.reset_group.as_deref())
    }

    /// # Errors
    ///
    /// Returns the `serde_json` error when the document is not valid JSON or
    /// does not match the level schema.
    pub fn from_json(json_str: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json_str)
    }

    /// Iterates over every room section without cloning or allocating.
    pub fn room_iter(&self) -> std::slice::Iter<'_, RoomDef> {
        self.rooms.iter()
    }

    /// Stable per-instance id for every placed prop, in array order.
    ///
    /// An authored `id` wins (trimmed). Otherwise the default is
    /// `<model short name>_<n>`, where the short name is the text after the
    /// last `:` and `n` counts, in array order, the placements that do not
    /// author an id — `<short>_<n>` is the same shape the level tooling
    /// writes. Deterministic for a given document, never derived from time,
    /// randomness or a mutable object's model filename.
    #[must_use]
    pub fn prop_instance_ids(&self) -> Vec<String> {
        let mut counters: HashMap<&str, usize> = HashMap::new();
        self.props
            .iter()
            .map(|prop| {
                if let Some(id) = prop
                    .id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                {
                    return id.to_string();
                }
                let short = prop.model.rsplit(':').next().unwrap_or(&prop.model);
                let count = counters.entry(short).or_insert(0);
                *count = count.saturating_add(1);
                format!("{short}_{count}")
            })
            .collect()
    }

    /// Stable per-instance id for every door, in array order.
    ///
    /// A door's id is required and authored; this accessor exists so id
    /// validation and action resolution can treat doors exactly like props and
    /// fixtures.
    #[must_use]
    pub fn door_instance_ids(&self) -> Vec<String> {
        self.doors.iter().map(|door| door.id.clone()).collect()
    }

    /// Stable per-instance id for every light fixture, in array order.
    ///
    /// Same scheme as [`Self::prop_instance_ids`], counting per fixture short
    /// name. A switchable fixture's id is the name a `toggle` action addresses.
    #[must_use]
    pub fn light_instance_ids(&self) -> Vec<String> {
        self.light_ids().collect()
    }

    pub(crate) fn light_ids(&self) -> impl Iterator<Item = String> {
        let mut counters: HashMap<&str, usize> = HashMap::new();
        self.ceiling_lights.iter().map(move |fixture| {
            if let Some(id) = authored_instance_id(fixture.id.as_deref()) {
                return id.to_string();
            }
            let short = fixture
                .fixture
                .rsplit(':')
                .next()
                .unwrap_or(&fixture.fixture);
            let count = counters.entry(short).or_insert(0);
            *count = count.saturating_add(1);
            format!("{short}_{count}")
        })
    }

    /// Stable per-instance id for every trigger volume, in array order.
    ///
    /// An authored `id` wins; otherwise `trigger_<n>` with `n` the 1-based
    /// authored position.
    #[must_use]
    pub fn volume_instance_ids(&self) -> Vec<String> {
        self.volumes
            .iter()
            .enumerate()
            .map(|(index, volume)| volume.instance_id(index))
            .collect()
    }

    /// Positional instance id for every water volume, in array order.
    #[must_use]
    pub fn water_instance_ids(&self) -> Vec<String> {
        self.water
            .iter()
            .enumerate()
            .map(|(index, _)| WaterVolumeDef::instance_id(index))
            .collect()
    }

    /// Stable id for every timer, in array order.
    #[must_use]
    pub fn timer_instance_ids(&self) -> Vec<String> {
        self.timers
            .iter()
            .map(|timer| timer.id.trim().to_string())
            .collect()
    }

    /// Stable id for every spawn point, in array order.
    #[must_use]
    pub fn spawn_point_instance_ids(&self) -> Vec<String> {
        self.spawn_points
            .iter()
            .map(|point| point.id.trim().to_string())
            .collect()
    }

    /// Every binding authored anywhere in the level, in a stable order:
    /// props, doors, fixtures, volumes, effects, timers, logic nodes, spawn
    /// points, spawn templates and sound emitters.
    #[must_use]
    pub fn all_bindings(&self) -> Vec<&[EventBindingDef]> {
        let mut all: Vec<&[EventBindingDef]> = Vec::new();
        for prop in &self.props {
            all.push(&prop.bindings);
        }
        for door in &self.doors {
            all.push(&door.bindings);
        }
        for fixture in &self.ceiling_lights {
            all.push(&fixture.bindings);
        }
        for volume in &self.volumes {
            all.push(&volume.bindings);
        }
        for effect in &self.effects {
            all.push(&effect.bindings);
        }
        for timer in &self.timers {
            all.push(&timer.bindings);
        }
        for node in &self.logic_nodes {
            all.push(&node.bindings);
        }
        for point in &self.spawn_points {
            all.push(&point.bindings);
        }
        for template in &self.spawn_templates {
            all.push(&template.bindings);
        }
        for emitter in &self.sound_emitters {
            all.push(&emitter.bindings);
        }
        all
    }

    /// Snaps grid-aligned fluorescent panels onto their ceiling material's
    /// world tile grid, returning how many fixture centres moved.
    ///
    /// A fixture qualifies when all of the following hold:
    ///
    /// * [`LightFixtureDef::align`] is [`FixtureAlign::Grid`] (the default);
    /// * its family is the grid panel
    ///   ([`crate::engine::lighting::FixtureKind::FluorescentPanel`]) and it mounts to
    ///   the ceiling;
    /// * it stands inside a room whose ceiling is flat
    ///   ([`LevelSurfaces::ceiling_is_flat_at`]) — a gable or an off-room
    ///   fixture has no single ceiling plane to align to;
    /// * the room's `ceiling_material` (else `defaults.ceiling`) resolves a
    ///   positive finite `grid_metres` through `materials`, the table the
    ///   geometry builder samples its tiling from (`grid_metres` defaults to
    ///   the material's `tile_metres`).
    ///
    /// The centre snaps per axis to the nearest cell centre of the material's
    /// world panel grid:
    ///
    /// ```text
    /// snapped = ((v - T / 2) / T).round() * T + T / 2
    /// ```
    ///
    /// where `T` is the material's `grid_metres` and `v` is the authored `x`
    /// or `z`. `f32::round` is half-away-from-zero, so a value exactly on a
    /// cell boundary deterministically moves to the higher cell. Only `x`/`z`
    /// change; rotation, brightness, colour, range, falloff and emission are
    /// untouched. This keeps the source, the housing, the diffuser and
    /// collision on one position: everything downstream reads the same
    /// `ceiling_lights` array.
    ///
    /// Levels that author `"align": "none"` are never moved, and a level with
    /// no ceiling material period (an unresolved or blank ceiling id) stays
    /// exactly where it was authored.
    pub fn align_ceiling_fixtures(
        &mut self,
        materials: &crate::engine::materials::MaterialTable,
    ) -> usize {
        let mut moved = 0usize;
        let mut targets: Vec<(usize, f32, f32)> = Vec::new();
        {
            let surfaces = LevelSurfaces::new(self);
            for (index, light) in self.ceiling_lights.iter().enumerate() {
                let Some((x, z)) = grid_aligned_fixture_centre(
                    &surfaces,
                    &self.defaults.ceiling,
                    light,
                    materials,
                ) else {
                    continue;
                };
                if (x - light.x).abs() > ALIGN_SETTLED_EPS_M
                    || (z - light.z).abs() > ALIGN_SETTLED_EPS_M
                {
                    moved = moved.saturating_add(1);
                }
                targets.push((index, x, z));
            }
        }
        for (index, x, z) in targets {
            if let Some(light) = self.ceiling_lights.get_mut(index) {
                light.x = x;
                light.z = z;
            }
        }
        moved
    }

    /// Snaps every `align: "ceiling_grid"` ceiling decal onto its ceiling's
    /// tile grid, in the room's own tile frame. Returns how many decals moved.
    ///
    /// A decal qualifies when it is a ceiling decal on a flat ceiling, inside a
    /// room whose resolved ceiling material declares a positive finite period
    /// (its visible panel module, falling back to the sheet repeat). The snap
    /// formula is the light-fixture one applied in the room's ceiling tile
    /// frame (origin and rotation), so a rotated or offset grid places its
    /// decals on its own panels rather than on an assumed global grid. The in-plane rotation composition happens at
    /// emission ([`Self::ceiling_decal_rotation`]), so this pass is idempotent
    /// and the authored rotation is never rewritten.
    pub fn snap_ceiling_decals(
        &mut self,
        materials: &crate::engine::materials::MaterialTable,
    ) -> usize {
        let mut moved = 0usize;
        let mut targets: Vec<(usize, f32, f32)> = Vec::new();
        {
            let surfaces = LevelSurfaces::new(self);
            for (index, decal) in self.decals.iter().enumerate() {
                let Some((x, z)) =
                    surfaces.decal_grid_centre(&self.defaults.ceiling, decal, materials)
                else {
                    continue;
                };
                if (x - decal.x).abs() > ALIGN_SETTLED_EPS_M
                    || (z - decal.z).abs() > ALIGN_SETTLED_EPS_M
                {
                    moved = moved.saturating_add(1);
                }
                targets.push((index, x, z));
            }
        }
        for (index, x, z) in targets {
            if let Some(decal) = self.decals.get_mut(index) {
                decal.x = x;
                decal.z = z;
            }
        }
        moved
    }

    /// The in-plane rotation one decal draws with.
    ///
    /// A `ceiling_grid` decal composes the ceiling tile frame's own rotation
    /// with its authored `rotation_degrees`, so vents stay square to a rotated
    /// tile grid; every other decal draws its authored value. Composition lives
    /// here rather than in [`Self::snap_ceiling_decals`] so the snap pass is
    /// idempotent and the level file keeps the author's intent.
    #[must_use]
    pub fn ceiling_decal_rotation(&self, decal: &DecalDef) -> f32 {
        LevelSurfaces::new(self).decal_rotation(decal)
    }

    /// Check the actual prepared centres. The raw document may still be
    /// opened for repairs without projecting its unsnapped grid decals.
    pub(crate) fn check_prepared_decals(&self) -> Result<(), String> {
        let surfaces = LevelSurfaces::new(self);
        for (index, decal) in self.decals.iter().enumerate() {
            surfaces.check_decal_receiver(index, decal)?;
        }
        Ok(())
    }

    /// Floor regions overlapping the given room, in authored order.
    ///
    /// A region is not scoped to one room: like a material-only floor patch it
    /// applies to every room it overlaps, resolved against that room's own
    /// `floor_y`. This is the single list the mesh, the collision rims and the
    /// walkable surface all read.
    #[must_use]
    pub fn floor_regions_for_room(&self, room: &RoomDef) -> Vec<&FloorRegionDef> {
        LevelSurfaces::new(self).regions_for_room(room)
    }

    /// Ramps overlapping the given room's footprint, in authored order.
    #[must_use]
    pub fn ramps_for_room(&self, room: &RoomDef) -> Vec<&RampDef> {
        LevelSurfaces::new(self).ramps_for_room(room)
    }

    /// Staircases overlapping the given room's footprint, in authored order.
    #[must_use]
    pub fn stairs_for_room(&self, room: &RoomDef) -> Vec<&StairDef> {
        LevelSurfaces::new(self).stairs_for_room(room)
    }
}
