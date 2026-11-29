//! Baked and runtime lighting for Places.
//!
//! ```text
//! authored geometry, sources and materials
//!   -> resolved source identities, switchable membership and static visibility
//!   -> transport, lightmap charts, probes and prepared reflection radiance
//!   -> compiler/package records
//!   -> installed runtime fields and receiver sampling
//!   -> material responses, composed by the renderer
//! ```
//!
//! The compiler schedules preparation, validates and packages its results. The
//! renderer translates meshes and transforms into lighting inputs, publishes
//! movable-geometry revisions, and owns GPU layouts, textures, passes and
//! presentation. The editor authors source intent and chooses a preview/build
//! path. Game code sends source state and camera pose, then consumes beam
//! observations through the existing next-tick NPC response.
//!
//! Full reconstructs prepared HDR lightmaps and live receiver data. Authored
//! Static, its supported circuit alternatives, and live reflection capture remain
//! intentional. A failed Full load must not fall back to Static. Compiler
//! currentness hashes engine/compiler paths and bytes, so a source move can
//! invalidate strict currentness without invalidating an otherwise playable map.
//!
//! Lighting model
//! --------------
//! Every value below is a three-channel [`LightColor`], accumulated per channel;
//! a fixture emits the colour it authors, not one global tint.
//!
//! Every source is a [`LightSource`]: a shape (point, rectangle or line), an
//! authored colour, intensity, range, falloff curve and an `enabled` flag. A
//! visible fixture is geometry that owns one; a placed prop may own several.
//! Nothing about a fixture family or a material creates a light.
//!
//! 1. **Room baseline.** Every room sums the emitted colour of the light
//!    sources it owns (`colour x intensity x ceiling-height factor`), divides
//!    its strongest channel by its floor area and feeds that through a
//!    logarithmic compression and a smoothly saturating curve. This shared
//!    amplitude scales the summed RGB power without changing its hue above
//!    neutral ambient. The compression is what
//!    keeps the game's deliberately sparse large rooms (a long corridor or a
//!    hall with a handful of widely spaced panels) broadly illuminated without
//!    also saturating small, densely lit rooms; see [`compressed_density`]. A
//!    large room with two panels is dim; a small room with many panels
//!    approaches full brightness. The curve maps onto
//!    `[AMBIENT_LEVEL, BASELINE_MAX]`, never the full `[AMBIENT_LEVEL,
//!    MAX_BRIGHTNESS]` range: the baseline is the fill a static occluder cannot
//!    remove, so leaving the highlight headroom to the visibility-tested pools
//!    is what keeps a shadowed surface visibly darker than a lit one.
//!    The baseline is spatially aware: see *Partitions* below.
//! 2. **Local pools.** Every light adds a broad pool of its own colour that
//!    reaches zero at its own `range` on its own falloff curve (the default is
//!    the historical 6 m smooth cushion, so nothing authored before the generic
//!    model existed changed). The pool is measured to the light's emitting
//!    shape rather than to a point, so a panel reads as a panel and a tube as a
//!    tube. A pool only reaches a surface the light can actually see: see
//!    [`visibility`]. Visibility is sampled on the emitter's own rectangle, so
//!    a partially blocked pool fades over a penumbra; the tap count is a
//!    quality-profile choice ([`ShadowSampling`]), and one tap per axis is the
//!    historical hard edge the vertex-lit fallback still bakes with.
//! 3. **Opening blending.** Room areas joined by walk-through openings (doors
//!    and passages that reach the floor) mix a bounded fraction of each other's
//!    baseline near the opening, so light appears to leak through doorways
//!    instead of stopping at the threshold. The mixture follows the aperture,
//!    so an opening joins two areas through the hole it cuts rather than
//!    through the wall around it. Windows and vents are deliberately excluded:
//!    in this engine they usually face the outside, and a raised opening does
//!    not read as a walk-through connection. Only the openings of single walls
//!    are considered; there is no recursive propagation and no global solver.
//! 4. **Ambient floor.** A room without fixtures stays barely visible: the
//!    ambient contribution is deliberately small (see [`AMBIENT_LEVEL`]) and
//!    must never stand in for real fixtures. Unlit rooms are dark by design.
//!
//! Partitions
//! ----------
//! A room footprint is not assumed to be one open space. When opaque internal
//! walls split it into disconnected areas, each area gets its own baseline:
//! fixture power is spread over the area the fixture can actually reach, so a
//! lit half of a partitioned room cannot lend its baseline to the dark half
//! through the wall. Connectivity is decided by the same wall-solid geometry
//! the pools use, probed just below the ceiling, which is what makes a
//! full-height wall and a door's header separate while a wall that stops short
//! of the ceiling does not. A room that stays one connected volume keeps its
//! historical uniform baseline bit for bit; a doorway in an internal partition
//! still blends the two areas through [`LevelLighting::opening_blend`].
//! See [`LevelLighting::baseline_in_room`] and [`LevelLighting::zone_count`].
//!
//! Storeys and vertical isolation
//! ------------------------------
//! Floors and ceilings are lighting boundaries, not just surfaces. Every room
//! floor contributes zero-thickness horizontal interfaces at the same stair-step
//! heights collision walks on, and every ceiling contributes a solid body above
//! its plane, so a fixture cannot light through a floor slab — while a raised
//! platform, a lowered basin and an intentional vertical opening stay open,
//! because an interface never occupies room air. A ceiling fixture may author a
//! world `y` to pick its storey (see [`LevelLighting::fixture_y_for`]), and
//! whole-position samples resolve their room by height as well as footprint
//! (see [`LevelLighting::room_index_at_height`]). See [`visibility`].
//!
//! Opaque geometry matters
//! -----------------------
//! An opaque wall is a lighting boundary. A fixture's local pool is tested
//! against the same solid wall slices the geometry and collision use, so a
//! fixture behind a wall does not light the room on the other side — not with
//! white light and not with colour — while a doorway, window or vent still
//! transmits light through the hole it cuts. See [`visibility`].
//!
//! Placed props are lighting boundaries too. A static prop's real model
//! triangles are merged into a handful of oriented boxes (yaw included) and
//! tested by the same pools, so a washing machine grounds its own contact
//! shadow and a couch darkens the corner behind it. Emission stays separate:
//! a prop only illuminates through the generic [`LightSource`]s its level
//! entry attaches to it, never through its material. See [`occlusion`].
//!
//! Determinism and ownership
//! -------------------------
//! Overlapping and intersecting rooms are legal level design in this game, so
//! light ownership must be defined rather than rejected: a point (and therefore
//! a fixture) belongs to the *smallest-area* room that contains it, with ties
//! resolved by the level's own room order (`rooms`, then the optional `room`).
//! When rooms share a footprint at different heights, the fixture's own mount
//! height picks its storey first — see [`LevelLighting::room_index_at_height`].
//! Each fixture therefore contributes to exactly one room area and is never
//! counted twice.
//!
//! Ownership by runtime boundary
//! -----------------------------
//! - `switchable` owns prepared membership and the enabled prop-source filter.
//!   Renderer controller IDs, fixture face emission and Static atlas binding
//!   are kept separate from membership.
//! - `ultraviolet` owns source slots, receiver samples, grid density and dirty-
//!   region keys. The renderer clips/interpolates its mesh and packs the uniform.
//! - `preparation` owns bake quality, solve budgets and the prepared-atlas key.
//!   The shared editor and compiler build adapter applies package page limits
//!   before keying. Player compatibility is separate from compiler currentness.
//! - `caustics_field` owns sources, receiver lattice and visibility certificates;
//!   `caustics_controls` owns phase continuity and activation.
//!   The renderer supplies volumes and a movable-caster view, and encodes the GPU
//!   tree, textures and uploads. Moving receivers exclude only their own caster.
//! - `flashlight` owns placement policy and CPU observation/posed blocker sampling.
//!   Its WGSL owns geometric normal bias, comparison taps and caster opacity.
//!   Camera pose, input timing, texture sampling and shadow submission are adapters.
//! - `reflections` and `reflection_probe` own eligibility, routing, clustering and
//!   prefiltering. Shader weighting/taps/mips live here; capture transforms,
//!   target textures and readback remain renderer-owned. Live probe captures
//!   have only a base mip; their rough broad tap is distinct from packaged mips.
//! - `transport_surfaces` owns sampled material albedo and ray coverage policy.
//!   Renderer glue maps actual draw ranges and materials to those neutral inputs.
//!

pub(crate) mod attached_lights;
mod bake;
pub(in crate::engine) mod caustics_controls;
pub(in crate::engine) mod caustics_field;
pub(crate) mod character_cavity;
mod color;
pub(in crate::engine) mod contact_shadows;
pub mod directional;
mod directional_index;
pub(crate) mod elevator;
pub(in crate::engine) mod entity_receivers;
pub(crate) mod flashlight;
mod floor_recovery;
mod light;
pub mod lightmap;
pub(in crate::engine) mod posed_topology;
pub(in crate::engine) mod posed_visibility;
pub(in crate::engine) mod preparation;
pub(crate) mod prepared_source;
pub(crate) mod probe_placement;
pub mod probes;
pub(crate) mod prop_receivers;
pub(in crate::engine) mod receiver_refresh;
pub(crate) mod reflection_probe;
pub(crate) mod reflections;
pub(crate) mod studio_preview;
pub(crate) mod switchable;
pub mod transport;
pub(in crate::engine) mod transport_surfaces;
pub(in crate::engine) mod ultraviolet;

/// Compiled lighting record version, for the package codec and fingerprints.
pub(crate) const LIGHTING_RECORD_VERSION: u16 = bake::COMPILED_VERSION;
mod math;
mod occlusion;
pub(crate) use occlusion::{preparation_assets_scope, set_preparation_assets};
mod static_circuit;
mod tuning;
mod visibility;

pub use bake::{
    BakeConfig, BakeTerms, BakedLight, LevelLighting, LightingSummary, PoolTerm, RoomLighting,
    ZoneLighting,
};
pub use color::{LightColor, MAX_LIGHT_COLOR};
pub use light::{
    DEFAULT_LIGHT_RANGE_M, LINE_LIGHT_HALF_THICKNESS_M, LightFalloff, LightShape, LightSource,
    MAX_LIGHT_HALF_EXTENT_M, MAX_LIGHT_LENGTH_M, MAX_LIGHT_RANGE_M, MIN_LIGHT_RANGE_M,
};
pub use math::{
    ceiling_height_factor, compressed_density, effective_power, fixture_half_extents,
    fixture_half_extents_for, fixture_is_turned, light_grid_cells, room_baseline,
    sanitize_intensity, saturating_brightness, smooth_falloff, wall_light_segments,
    zone_grid_cells,
};
pub use tuning::{
    AMBIENT_LEVEL, BLACKLIGHT_LENS_DROP_M, DEFAULT_LIGHT_COLOR, FILL_MAX, FILL_RANGE_MULTIPLIER,
    FILL_STRENGTH, FIXTURE_DROP_M, FIXTURE_HALF_DEPTH_M, FIXTURE_HALF_WIDTH_M,
    FLUSH_MOUNT_BODY_DROP_M, FLUSH_MOUNT_DIFFUSER_INSET_M, FLUSH_MOUNT_RADIUS_M, FixtureKind,
    FixtureProfile, HEIGHT_FALLOFF, LIGHT_FIXTURE_IDS, LIGHT_GRID_CELL_M, LOCAL_LIGHT_MAX,
    LOCAL_LIGHT_RADIUS_M, LOCAL_LIGHT_STRENGTH, MAX_BRIGHTNESS, MAX_LIGHT_GRID_CELLS,
    MAX_LIGHT_INTENSITY, MAX_WALL_LIGHT_SEGMENTS, MAX_ZONE_GRID_CELLS, MIN_ROOM_AREA_M2,
    OPENING_BLEND_RADIUS_M, OPENING_BLEND_STRENGTH, OPENING_VERTICAL_FADE_M, PANEL_BODY_DROP_M,
    PANEL_BORDER_DEPTH_M, PANEL_BORDER_WIDTH_M, PANEL_LIP_M, REFERENCE_CEILING_HEIGHT_M,
    REFERENCE_LIGHT_AREA_M2, ROUND_LENS_DROP_M, SKY_AMBIENT_COLOR, WALL_FACE_PROBE_M,
    WALL_LIGHT_DEFAULT_HEIGHT_M, ZONE_GRID_CELL_M, ambient_color, fixture_model_id,
    fixture_profile, fixture_profile_for_kind, model_fingerprint,
};
pub use visibility::{QuerySite, ShadowSampling, Visibility};

/// Authored incident sky energy shared by prepared and Static lighting.
pub(crate) fn sky_radiance(level: &crate::engine::level::LevelDef) -> [f32; 3] {
    let Some(sky) = level.sky.as_ref() else {
        return [0.0; 3];
    };
    let ambient = if sky.ambient.is_finite() {
        sky.ambient
            .clamp(0.0, crate::engine::level::MAX_SKY_AMBIENT)
    } else {
        0.0
    };
    sky.ambient_color
        .unwrap_or(SKY_AMBIENT_COLOR)
        .map(|channel| {
            if channel.is_finite() {
                channel.clamp(0.0, MAX_LIGHT_COLOR) * ambient
            } else {
                0.0
            }
        })
}
