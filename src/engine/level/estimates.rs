//! Geometry budgets and conservative bounds on generated work.

use super::{
    ARCHWAY_SEGMENTS, LevelDef, LevelSurfaces, MAX_DECAL_QUADS, MAX_VOID_WALL_QUADS,
    WATER_DISC_SEGMENTS, WallAxis, WallSegmentDef, WaterShape, construction, surface_cells,
};

/// Number of quads a prop generates in its placeholder-box form. Real prop
/// geometry is batched separately and bounded by [`MAX_LEVEL_PROP_VERTICES`].
pub const MAX_PROP_QUADS: u64 = 6;
/// Preferred triangle count for one prop model (see `docs/assets/README.md`).
pub const PROP_TRIANGLE_TARGET: usize = 500;
/// Triangle count above which a prop model needs an explicit justification.
pub const PROP_TRIANGLE_REVIEW: usize = 800;
/// The Places art budget for one shipped prop model.
///
/// This is the count the prop tooling enforces when it builds the shipped
/// library, and the number `docs/assets/README.md` documents. It is deliberately
/// **not** an engine limit: a model from another source that lands above it
/// still loads, with an art-budget warning naming the count, because the
/// renderer handles it correctly. The visual language is protected by the
/// budget being the authored norm, not by refusing the file.
pub const PROP_TRIANGLE_BUDGET: usize = 1_500;
/// Art budget for one **skinned character** model's triangle count.
///
/// The prop art budget (1,500) is enforced by the prop toolkit and is the
/// right target for static architecture; a rigged creature legitimately
/// carries more detail because its limbs, head and face deform as one skin
/// (the shipped pumpkin-head skeleton is 2,278 triangles across 94 joints).
/// This is still half the engine ceiling and applies only to models that
/// declare a skin; an unskinned prop keeps the tighter budget.
pub const ENTITY_TRIANGLE_BUDGET: usize = 3_000;
/// Hard engine ceiling on one prop model's triangle count.
///
/// Sixteen times the static art budget: far above anything the Places visual
/// language wants, and still small enough that one model's vertices and the
/// level's instance budget stay bounded on a desktop. The separate 65,535
/// vertex ceiling and the primitive, material, image and placed-geometry
/// bounds are unchanged. A file above this is genuinely unsupported rather
/// than merely over budget.
pub const MAX_PROP_TRIANGLES: usize = 24_000;
/// Engine ceiling on the primitives (draw ranges) one prop model may declare.
///
/// Production GLBs split a model per material, so a handful is normal; the cap
/// exists so a pathological file cannot turn one prop into hundreds of draws.
pub const MAX_PROP_PRIMITIVES: usize = 32;
/// Engine ceiling on the materials one prop model may declare.
pub const MAX_PROP_MATERIALS: usize = 16;
/// Engine ceiling on the distinct images embedded in one prop model.
pub const MAX_PROP_IMAGES: usize = 16;
/// Hard ceiling on one prop model's vertex count (16-bit indices).
pub const MAX_PROP_VERTICES: usize = 65_535;
/// Engine ceiling on the joints one prop model's skin may declare.
///
/// A production character rig is a few dozen joints; the cap exists so a
/// pathological file cannot turn the per-frame pose evaluation into unbounded
/// work. The character path refuses a rig above this budget by name.
pub const MAX_PROP_JOINTS: usize = 128;
/// Engine ceiling on the animation clips one prop model may declare.
pub const MAX_PROP_ANIMATIONS: usize = 64;
/// Engine ceiling on the animation channels one prop model may declare,
/// summed over every clip.
pub const MAX_ANIMATION_CHANNELS: usize = 4_096;
/// Engine ceiling on the morph targets one prop primitive may declare.
///
/// Morph deltas are stored parallel to the model's vertices, so the cap keeps
/// a pathological file from multiplying the vertex arrays without bound.
pub const MAX_PROP_MORPH_TARGETS: usize = 32;
/// Engine ceiling on the morph targets one model may declare in total.
///
/// Deltas are stored parallel to the model's vertices, so the total cap (not
/// the per-primitive one) bounds the memory a morph-heavy asset can demand.
pub const MAX_PROP_MORPH_TARGETS_PER_MODEL: usize = 128;
/// The normal native edge length of a shipped prop texture.
///
/// 256x256 is the standard prop atlas size, not a special high-quality
/// variant: the refreshed pack ships at it, the prop toolkit treats it as the
/// unremarkable default, and `Full` uploads it unchanged. Larger embedded
/// textures from third-party GLBs still load (up to [`MAX_PROP_TEXTURE_SIZE`])
/// and are downscaled to the active profile's budget; no *shipped* atlas needs
/// more, because `Full` never samples a prop sheet above this size.
pub const PROP_TEXTURE_NATIVE_SIZE: u32 = 256;
/// Hard engine ceiling on a prop texture's edge length.
///
/// Matches the surface decoder's [`crate::engine::assets::MAX_TEXTURE_DIMENSION`]: a
/// GLB may carry a texture up to the same size any other asset may, and the
/// runtime quality level decides what actually reaches the GPU. High retains
/// its 1024 px budget; Ultra may use the original source edge.
pub const MAX_PROP_TEXTURE_SIZE: u32 = crate::engine::assets::MAX_TEXTURE_DIMENSION;
/// Decoded RGBA8 memory one prop texture may hold at the engine ceiling.
///
/// One 8192x8192 image (256 MiB). The parser rejects a larger edge before any
/// decode, so this is the largest allocation one embedded image can request.
pub const MAX_PROP_TEXTURE_BYTES: usize =
    crate::engine::assets::decoded_rgba_bytes(MAX_PROP_TEXTURE_SIZE, MAX_PROP_TEXTURE_SIZE);
/// Decoded RGBA8 budget for the whole shipped prop pack.
///
/// A deliberately desktop-scale limit: 128 MiB accommodates reviewed 1024-square
/// party cloths, 512-square wrapping and their ink masks. The measured catalog
/// uses 89.434 MiB by unique PNG identity after the utility kit import. Equal
/// decoded family images share allocations. The cap still
/// refuses a pathological or accidentally duplicated multi-gigabyte set
/// before it can become resident.
pub const PROP_TEXTURE_PACK_BUDGET_BYTES: usize = 128 * 1024 * 1024;

/// Hard ceiling on the number of distinct prop models a single level may use.
///
/// Raised to 4096 from the previous 1024: the cap is a lookup-table bound
/// (one decoded-and-uploaded model set), not a per-frame cost, and a generated
/// level may legitimately reference every registered model plus user imports.
/// Like [`MAX_LEVEL_PROP_VERTICES`] this is *not* a level rejection: placements
/// past the cap draw their placeholder boxes, exactly as they did at 256, and
/// the level still loads and collides. The cap exists so one level's decoded
/// model set stays bounded.
pub const MAX_LEVEL_PROP_MODELS: usize = 4_096;
/// Upper bound on the summed prop vertex count a level may expand into after
/// instance transforms are baked, keeping one level's prop geometry bounded.
///
/// Raised to 24 000 000 from the previous 6 000 000, in lockstep with
/// [`MAX_LEVEL_VERTICES`]: prop vertices are one half of the level's generated
/// geometry budget, and the extended capacity fixture
/// (`capacity_beyond_former_limits.json`, 20 001+ props) expands to roughly
/// 6.3 M prop vertices — the cap is four times that measured workload. The
/// loader reports the count when a level exceeds it, and the remaining
/// placements draw their placeholder boxes instead of disappearing.
pub const MAX_LEVEL_PROP_VERTICES: usize = 24_000_000;
/// Hard ceiling on the number of rooms a level may define.
///
/// Raised to 8000 from 2000 in the 2026 capacity pass: the extended capacity
/// fixture authors 8 000 rooms and validates, and rooms are `Vec`-backed
/// footprints read through [`crate::engine::level::LevelSurfaces`]' lookup grid, so
/// the cap is an authoring bound rather than a per-frame cost. It stays a
/// *rejection*: a file above it is outside the measured envelope.
pub const MAX_LEVEL_ROOMS: u64 = 8_000;
/// Hard ceiling on the number of walls a level may define.
///
/// Raised to 60 000 from 20 000: collision goes through the spatial
/// [`crate::engine::collision_index::CollisionIndex`], so per-frame wall queries no
/// longer scale with the wall count, and the extended capacity fixture
/// validates 60 000 walls while `zoo_audit` pins the indexed query equal to
/// the linear scan.
pub const MAX_LEVEL_WALLS: u64 = 60_000;
/// Maximum authored fixture count, checked before resolving apertures.
pub const MAX_LEVEL_CEILING_LIGHTS: u64 = 50_000;
/// Hard ceiling on the number of placed props a level may define.
///
/// Raised to 100 000 from 20 000: a prop placement is one `PropDef` and one
/// instanced transform, and the extended capacity fixture validates 100 000
/// placements, expanding to about 600 000 vertices with the shipped prop
/// geometry budget. The expansion itself stays bounded by
/// [`MAX_LEVEL_PROP_VERTICES`] and [`MAX_LEVEL_PROP_MODELS`], which are not
/// rejections.
pub const MAX_LEVEL_PROPS: u64 = 100_000;
/// Largest room width or depth a level may author, in metres.
///
/// The historical cap was 2000 m. The sparse capacity fixture spans ±4 km with
/// geometry and gameplay in every quadrant, so the cap is raised to 8192 m —
/// still inside `f32`'s exact-integer range and far below the point where world
/// space loses centimetre precision. A single larger room is refused by name.
pub const MAX_ROOM_EXTENT_M: f32 = 8_192.0;
/// Largest room clear height a level may author, in metres.
pub const MAX_ROOM_HEIGHT_M: f32 = 50.0;
/// Hard ceiling on the number of local floor regions a level may define.
///
/// Raised to 8000 from 2000 in the 2026 capacity pass; regions are queried
/// through the floor's own lookup rather than scanned linearly, so the cap is
/// an authoring bound.
pub const MAX_LEVEL_FLOOR_REGIONS: u64 = 8_000;
/// Hard ceiling on the number of floor patches a level may define.
///
/// A patch is a material override, not geometry, so this only bounds parse and
/// lookup cost; it is deliberately the same order as the region budget.
pub const MAX_LEVEL_FLOOR_PATCHES: u64 = 8_000;
/// Hard ceiling on the number of water volumes a level may define.
///
/// One volume draws one surface quad, so this only bounds the per-frame water
/// sample loop and the static mesh's footprint; it matches the floor-region
/// budget deliberately.
pub const MAX_LEVEL_WATER_VOLUMES: u64 = 8_000;
/// Hard ceiling on the number of ladders a level may define.
///
/// Ladders are sampled linearly by the controller like water volumes, and they
/// do not draw geometry of their own (the visual ladder is a prop), so this is
/// a generous authoring bound rather than a rendering budget. Raised to 1024
/// from 256: even the linear scan is a handful of comparisons per ladder.
pub const MAX_LEVEL_LADDERS: u64 = 1_024;
/// Hard ceiling on the number of timers a level may define.
///
/// Timers are advanced linearly every tick and each carries one small runtime
/// record, so this is an authoring bound rather than a performance budget.
pub const MAX_LEVEL_TIMERS: usize = 256;
/// Hard ceiling on the number of area triggers a level may define.
///
/// A balanced AABB tree selects swept-actor candidates and previously occupied
/// boxes for exact tests. Triggers do not draw runtime geometry or join player
/// collision. This bounds source metadata and deliberately overlapping active
/// sets. [`crate::engine::entities::events::EventQueue::MAX_QUEUED_EVENTS`] is
/// sized to hold one occurrence per trigger so a busy tick cannot drop work.
pub const MAX_LEVEL_AREA_TRIGGERS: u64 = 4_000;
/// Hard ceiling on the number of openings a single wall may declare.
pub const MAX_WALL_OPENINGS: usize = 64;
/// Hard ceiling on the number of ramps a level may define.
pub const MAX_LEVEL_RAMPS: u64 = 2_000;
/// Hard ceiling on the number of staircases a level may define.
pub const MAX_LEVEL_STAIRS: u64 = 2_000;
/// Hard ceiling on the number of half walls a level may define.
pub const MAX_LEVEL_HALF_WALLS: u64 = 8_000;
/// Hard ceiling on the number of columns a level may define.
pub const MAX_LEVEL_COLUMNS: u64 = 8_000;
/// Hard ceiling on the number of archways a level may define.
pub const MAX_LEVEL_ARCHWAYS: u64 = 2_000;
/// Hard ceiling on the number of guardrails a level may define.
pub const MAX_LEVEL_GUARDRAILS: u64 = 8_000;
/// Hard ceiling on the number of threshold strips a level may define.
pub const MAX_LEVEL_THRESHOLDS: u64 = 4_000;
/// Hard ceiling on the number of baseboard runs a level may define.
pub const MAX_LEVEL_BASEBOARDS: u64 = 8_000;
/// Allowance for the ends and sides of one unsplit ramp.
pub const MAX_RAMP_EXTRA_QUADS: u64 = 12;
/// Additional allowance for one unsplit staircase.
pub const MAX_STAIR_EXTRA_QUADS: u64 = 8;
/// Upper bound on the quads one half wall emits: length faces, ends and caps.
pub const MAX_HALF_WALL_QUADS: u64 = 6;
/// Upper bound on the quads one column emits.
pub const MAX_COLUMN_QUADS: u64 = 6;
/// Allowance for the archway piers, reveals, block ends and cap.
pub const MAX_ARCHWAY_EXTRA_QUADS: u64 = 16;
/// Upper bound on the quads a guardrail emits beyond its posts.
pub const MAX_GUARDRAIL_EXTRA_QUADS: u64 = 16;
/// Upper bound on the quads one threshold strip emits.
pub const MAX_THRESHOLD_QUADS: u64 = 5;
/// Upper bound on the quads one baseboard run emits: a front run, a cap split
/// into up to two trimmed pieces (each a triangle fan of at most two triangles)
/// and two end faces.
pub const MAX_BASEBOARD_QUADS: u64 = 8;
/// Hard byte ceiling on a standalone level JSON file before it is parsed.
///
/// The shipped demo's source is about 0.8 MB and the extended capacity
/// fixture (`capacity_beyond_former_limits.json`) about 14.4 MB, so this is
/// ample headroom for a hand-authored or generated level while still refusing
/// an accidentally huge file before it is read into memory. The embedded
/// fallback demo is exempt (it is compiled in).
pub const MAX_LEVEL_JSON_BYTES: u64 = 32 * 1024 * 1024;
/// Sanity budget for total authored floor area, in square metres.
///
/// Floor rendering no longer scales with area, but absurdly large levels still
/// stress collision, fill rate and level-design tooling, so a generous cap is
/// kept as a sanity guard. Raised to 64 km² from 16 km² in the 2026 capacity
/// pass, so four 4 km × 4 km quadrant rooms (the sparse coordinate regression)
/// plus a dense interior fit together with the same headroom the previous cap
/// gave the sparse fixture alone.
pub const MAX_LEVEL_FLOOR_AREA_M2: u64 = 64_000_000;
/// Sanity budget on the estimated number of generated vertices.
///
/// Raised to 24 000 000 from the previous 8 000 000, in lockstep with
/// [`MAX_LEVEL_PROP_VERTICES`]: the estimate counts six vertices per generated
/// quad (an upper bound for a quad emitted without index sharing), so this is
/// four million quads. The extended capacity fixture's estimate is measured in
/// `target/agent-work/places-expansion-compact/01/lane-b/evidence.md`. It
/// remains the loader's upper-bound estimate, not an allocation.
pub const MAX_LEVEL_VERTICES: u64 = 24_000_000;
/// Hard ceiling on the number of distinct materials a level may reference.
///
/// This is the explicit replacement for the silent `u16` collapse the
/// material index used to have: [`crate::engine::render::MaterialIndex`] is 32 bits,
/// but 131 072 (2 × 65 536) distinct materials in one map is already far
/// beyond any authored level, and refusing the count by name — before a
/// single image is decoded or uploaded — is honest where saturation is not.
/// The loader counts exactly the ids
/// [`crate::engine::materials::referenced_material_ids`] resolves, which is the set
/// the renderer binds, so the validator and the draw path agree by
/// construction.
pub const MAX_LEVEL_MATERIALS: u64 = 131_072;
/// Total distinct decoded RGBA texture bytes allowed for one level.
/// GPU admission accounts for fitted images and scene resources separately.
pub const MAX_LEVEL_TEXTURE_BYTES: usize = 1 << 30;

/// Estimated generated geometry for a level, used to bound memory use before
/// building vertex data. This conservative upper bound is not a reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GeometryEstimate {
    pub floor_area_m2: u64,
    pub floor_quads: u64,
    pub ceiling_quads: u64,
    pub wall_quads: u64,
    pub light_quads: u64,
    pub prop_quads: u64,
    pub decal_quads: u64,
    pub total_vertices: u64,
}

/// `value` clamped into `[0, max]` and rounded up, as `u64`.
///
/// A non-finite `value` counts as zero, matching what a float-to-integer cast
/// of a `NaN` has always produced.
pub(super) const fn clamped_ceil_u64(value: f32, max: f32) -> u64 {
    let clamped = value.clamp(0.0, max);
    if !clamped.is_finite() {
        return 0;
    }
    // The clamp bounds the value to `[0, max]` and every call site passes a
    // `max` of 1_000_000, so the cast is in range; `ceil` has already removed
    // the fraction.
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The clamp bounds the value to `[0, max]` and every call site passes a `max` of 1_000_000, so the cast is in range; `ceil` has already removed the fraction."
    )]
    let result = clamped.ceil() as u64;
    result
}

impl LevelDef {
    /// A single wall can cut many separate floor finishes, even with no
    /// wall-to-wall contact. Each interior division of a cutter can split
    /// two more strips on opposite sides. Count only lines it crosses.
    fn floor_contact_quads(&self, xs: &[f32], zs: &[f32]) -> u64 {
        let (Some(&x0), Some(&x1), Some(&z0), Some(&z1)) =
            (xs.first(), xs.last(), zs.first(), zs.last())
        else {
            return 0;
        };
        let crossings = |cuts: &[f32], low, high| {
            let first = cuts.partition_point(|&at| at <= low);
            let end = cuts.partition_point(|&at| at < high);
            u64::try_from(end.saturating_sub(first)).unwrap_or(u64::MAX)
        };
        let mut count = 0_u64;
        for wall in &self.walls {
            let (x, z) = wall.min_corner();
            let right = x + wall.width.abs();
            let far = z + wall.depth.abs();
            if right > x0 && x < x1 && far > z0 && z < z1 {
                count = count
                    .saturating_add(crossings(xs, x, right))
                    .saturating_add(crossings(zs, z, far));
            }
        }
        for frame in self.wall_segments.iter().filter_map(WallSegmentDef::frame) {
            let corners = frame.corners();
            let low = corners
                .into_iter()
                .fold(glam::Vec2::INFINITY, glam::Vec2::min);
            let high = corners
                .into_iter()
                .fold(glam::Vec2::NEG_INFINITY, glam::Vec2::max);
            if high.x > x0 && low.x < x1 && high.y > z0 && low.y < z1 {
                // A cut line crosses a convex footprint on at most two edges.
                count = count
                    .saturating_add(crossings(xs, low.x, high.x))
                    .saturating_add(crossings(zs, low.y, high.y));
            }
        }
        count.saturating_mul(2)
    }

    fn curved_wall_quads(&self, surfaces: &LevelSurfaces<'_>) -> u64 {
        let mut wall_quads = 0_u64;
        for piece in &self.arc_walls {
            let segments = u64::from(piece.resolved_segments());
            let ends = if piece.is_full_ring() { 0 } else { 2 };
            wall_quads = wall_quads
                .saturating_add(segments.saturating_mul(4))
                .saturating_add(ends);
            for chord in piece.chords(surfaces) {
                surfaces.chord_cap(chord, |clip| {
                    // A rectangular clip can leave an octagon. A fan of
                    // six triangles uses at most six folded quads.
                    if clip.is_some() {
                        wall_quads = wall_quads.saturating_add(6);
                    }
                });
            }
        }
        for piece in &self.pillars {
            wall_quads = wall_quads
                .saturating_add(u64::from(piece.resolved_segments()))
                .saturating_add(2);
        }
        for piece in &self.archways {
            let mut caps = 0_u64;
            surfaces.archway_cap(piece, piece.base_y(surfaces) + piece.height, |_| {
                caps = caps.saturating_add(1);
            });
            wall_quads = wall_quads
                .saturating_add(caps.saturating_sub(1))
                .saturating_add(
                    // Front, back and soffit each follow every segment.
                    u64::from(ARCHWAY_SEGMENTS)
                        .saturating_mul(3)
                        .saturating_add(MAX_ARCHWAY_EXTRA_QUADS),
                );
        }
        wall_quads
    }

    /// Upper bound on the extra floor and wall quads the architectural pieces
    /// contribute: ramps and staircases count as walking surfaces, everything
    /// else as wall-like geometry.
    fn architecture_estimate(&self) -> (u64, u64) {
        let mut floor_quads: u64 = 0;
        let mut wall_quads: u64 = 0;
        let surfaces = LevelSurfaces::new(self);
        for (index, ramp) in self.ramps.iter().enumerate() {
            let cells = u64::from(surface_cells(ramp.width.abs()))
                .saturating_mul(u64::from(surface_cells(ramp.depth.abs())));
            let mut exposed = 0_u64;
            if let Some((_, room)) = surfaces.ramp_room(ramp) {
                surfaces.ramp_parts(index, |part| {
                    exposed =
                        exposed.saturating_add(surfaces.flight_quads(part, room.floor_y, None));
                });
            }
            floor_quads =
                floor_quads.saturating_add(exposed.max(cells.saturating_add(MAX_RAMP_EXTRA_QUADS)));
        }
        for (index, stair) in self.stairs.iter().enumerate() {
            let whole = u64::from(stair.step_count())
                .saturating_mul(4)
                .saturating_add(MAX_STAIR_EXTRA_QUADS);
            let mut exposed = 0_u64;
            if let Some((_, room)) = surfaces.stair_room(stair) {
                surfaces.stair_parts(index, |part| {
                    exposed = exposed.saturating_add(surfaces.flight_quads(
                        part,
                        room.floor_y,
                        Some(stair.surface()),
                    ));
                });
            }
            wall_quads = wall_quads.saturating_add(whole.max(exposed));
        }
        for _ in &self.half_walls {
            wall_quads = wall_quads.saturating_add(MAX_HALF_WALL_QUADS);
        }
        for _ in &self.columns {
            wall_quads = wall_quads.saturating_add(MAX_COLUMN_QUADS);
        }
        wall_quads = wall_quads.saturating_add(self.curved_wall_quads(&surfaces));
        for rail in self
            .guardrails
            .iter()
            .flat_map(|rail| construction::rail_runs(rail, self))
        {
            let posts = clamped_ceil_u64(rail.length / rail.post_spacing(), 1024.0);
            wall_quads = wall_quads
                .saturating_add(posts.saturating_add(2).saturating_mul(4))
                .saturating_add(MAX_GUARDRAIL_EXTRA_QUADS);
        }
        for wall in &self.walls {
            wall_quads = wall_quads.saturating_add(
                u64::try_from(construction::wall_pieces(wall).len())
                    .unwrap_or(u64::MAX)
                    .saturating_mul(MAX_COLUMN_QUADS),
            );
        }
        for tunnel in self.rooms.iter().flat_map(|room| &room.tunnels) {
            // Two mouth faces and one fitted sheet per facet, plus exterior and jambs.
            let quads = if tunnel.shape.is_arch() {
                u64::try_from(tunnel.facets().len())
                    .unwrap_or(u64::MAX)
                    .saturating_mul(3)
                    .saturating_add(9)
            } else {
                3 * MAX_COLUMN_QUADS
            };
            wall_quads = wall_quads.saturating_add(quads);
        }
        for _ in &self.thresholds {
            wall_quads = wall_quads.saturating_add(MAX_THRESHOLD_QUADS);
        }
        for _ in &self.baseboards {
            wall_quads = wall_quads.saturating_add(MAX_BASEBOARD_QUADS);
        }
        // A void wall is six faces of one quad (twelve for `faces: "both"`),
        // all wall-like.
        for _ in &self.void_walls {
            wall_quads = wall_quads.saturating_add(MAX_VOID_WALL_QUADS);
        }
        (floor_quads, wall_quads)
    }

    /// Estimates the generated geometry for this level using saturating
    /// arithmetic, so malformed input cannot overflow the calculation.
    #[must_use]
    pub fn estimate_geometry(&self) -> GeometryEstimate {
        let mut floor_area_m2: u64 = 0;
        let mut floor_quads: u64 = 0;
        let mut ceiling_quads: u64 = 0;
        let surfaces = LevelSurfaces::new(self);
        let lanes = crate::engine::escalator::support_lanes(self, &surfaces);
        for (index, room) in self.room_iter().enumerate() {
            let w = clamped_ceil_u64(room.width, 1_000_000.0);
            let d = clamped_ceil_u64(room.depth, 1_000_000.0);
            floor_area_m2 = floor_area_m2.saturating_add(w.saturating_mul(d));

            // The shared tessellation rule caps each base axis at 12. Patches
            // and regions add two exact cuts per axis. A gable adds one ridge.
            let cells_x = u64::from(surface_cells(room.width.abs()));
            let cells_z = u64::from(surface_cells(room.depth.abs()));
            let belts = lanes
                .iter()
                .filter(|&&(owner, lane)| lane.cuts_deck_in(index, owner))
                .map(|&(_, lane)| lane.floor_cuts());
            let plates = lanes
                .iter()
                .filter(|&&(owner, _)| owner == index)
                .map(|&(_, lane)| lane.lower_fixture_cuts());
            let regions = !self.floor_regions_for_room(room).is_empty();
            // A bare carrier has an underside and up to four open edges.
            floor_quads = floor_quads.saturating_add(5);
            for (xs, zs) in surfaces.floor_cuts(room, belts.chain(plates)).bands() {
                let cols = u64::try_from(xs.len()).unwrap_or(u64::MAX);
                let rows = u64::try_from(zs.len()).unwrap_or(u64::MAX);
                let cells = cols
                    .saturating_sub(1)
                    .saturating_mul(rows.saturating_sub(1));
                floor_quads = floor_quads
                    .saturating_add(cells)
                    .saturating_add(self.floor_contact_quads(&xs, &zs));
                if regions {
                    // One skirt and one backing band per exposed edge,
                    // with the perimeter counted on both axes.
                    let edges = cols
                        .saturating_mul(rows)
                        .saturating_mul(2)
                        .saturating_add(cols.saturating_mul(2))
                        .saturating_add(rows.saturating_mul(2));
                    floor_quads = floor_quads.saturating_add(edges);
                }
            }

            let (ridge_x, ridge_z) = match room.ceiling.ridge_axis() {
                Some(WallAxis::X) => (0, 1),
                Some(WallAxis::Z) => (1, 0),
                None => (0, 0),
            };
            let ceiling_cells = cells_x
                .saturating_add(ridge_x)
                .saturating_mul(cells_z.saturating_add(ridge_z));
            ceiling_quads = ceiling_quads.saturating_add(ceiling_cells);
        }

        // Each fan segment enters the spatial grid as a folded quad.
        for volume in &self.water {
            floor_quads = floor_quads.saturating_add(match volume.shape {
                WaterShape::Rect => 1,
                WaterShape::Circle => u64::try_from(WATER_DISC_SEGMENTS).unwrap_or(u64::MAX),
            });
        }

        let mut wall_quads = surfaces
            .wall_mesh_quads(&self.walls)
            .saturating_add(surfaces.segment_mesh_quads(&self.wall_segments));
        // Architectural pieces. Ramps and staircases are walking surfaces (their
        // top faces join the floor count); half walls, columns, archways,
        // guardrails, thresholds and baseboards are wall-like solids and trim.
        // Every count is an upper bound, so the estimate keeps bounding what the
        // builder emits.
        let (arch_floor_quads, arch_wall_quads) = self.architecture_estimate();
        floor_quads = floor_quads.saturating_add(arch_floor_quads);
        wall_quads = wall_quads.saturating_add(arch_wall_quads);

        let mut light_quads = 0_u64;
        for light in &self.ceiling_lights {
            let profile = crate::engine::lighting::fixture_profile(&light.fixture);
            if profile.kind == crate::engine::lighting::FixtureKind::FluorescentPanel {
                // The diffuser remains Light; the existing twelve body quads
                // now bind an ordinary Wall material. Total geometry is unchanged.
                wall_quads = wall_quads.saturating_add(profile.quads.saturating_sub(1));
                light_quads = light_quads.saturating_add(1);
            } else {
                light_quads = light_quads.saturating_add(profile.quads);
            }
        }
        let prop_quads = u64::try_from(self.props.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(MAX_PROP_QUADS);
        let decal_quads = u64::try_from(self.decals.len())
            .unwrap_or(u64::MAX)
            .saturating_mul(MAX_DECAL_QUADS);
        let total_quads = floor_quads
            .saturating_add(ceiling_quads)
            .saturating_add(wall_quads)
            .saturating_add(light_quads)
            .saturating_add(prop_quads)
            .saturating_add(decal_quads);

        GeometryEstimate {
            floor_area_m2,
            floor_quads,
            ceiling_quads,
            wall_quads,
            light_quads,
            prop_quads,
            decal_quads,
            total_vertices: total_quads.saturating_mul(6),
        }
    }
}
