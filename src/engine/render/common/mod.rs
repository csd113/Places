use crate::engine::level::wall_segments;
use crate::engine::level::{
    FloorEdge, FloorPatchDef, LevelDef, LevelSurfaces, MaterialRef, PropDef, RoomDef,
    RoomFloorGrid, WallAxis, WallDef, WallSlice,
};
use crate::engine::materials::{MaterialTable, ResolvedMaterial};
use contact::PatchKind;

pub mod animation;
pub mod architecture;
pub mod atmosphere;
pub mod blood;
pub mod camera;
pub mod canonical_props;
pub mod character;
pub mod contact;
pub mod decals;
pub mod doors;
pub mod dynamic;
pub mod dynamic_visibility;
pub mod effects;
pub(in crate::engine::render) mod electrical_panels;
pub mod elevators;
pub mod fixtures;
pub mod framebuffer;
pub mod geometry;
mod globe_snow;
pub mod level_build;
pub mod light_transport;
pub mod materials;
pub mod mesh;
pub mod normal;
pub mod occlusion;
pub mod posed_normals;
pub mod postprocess;
pub mod preview_cache;
pub mod prop_vertices;
pub mod props;
pub mod reflections;
pub mod snow;
pub mod stats;
pub mod storm;
mod structure;
pub mod view;
pub mod water;

pub use crate::engine::lighting::attached_lights::{DynamicLight, DynamicLightSet};
pub use crate::engine::lighting::flashlight::Flashlight;
pub use animation::{
    AnimationEffect, EmissionAnimation, MAX_ANIMATION_DEPTH, MAX_FLICKER_HZ, MAX_PULSE_HZ,
};
pub use atmosphere::{FogRegion, FogState, LevelFog};
pub use character::{
    BLEND_TIME_CONSTANT_S, CHARACTER_BOUNDS_EXPANSION, CHARACTER_BOUNDS_MARGIN_M, Character,
    CharacterAnimator, CharacterScene, CharacterUpdate, IDLE_SWAY_HZ, MAX_CHARACTERS, SWIM_HZ,
    WALK_CYCLES_PER_METRE, character_vertex,
};
pub use decals::{
    DECAL_ALPHA_CUTOFF, DECAL_EXTERNAL_BASE, DECAL_MATERIALS, DECAL_POLYGON_OFFSET,
    DECAL_SURFACE_OFFSET_M, DECAL_TEST_MATERIAL, decal_external_sheet_ids, decal_material_slot,
    decal_sheet_index, decal_uv_rect, decal_uv_rect_full,
};
pub use dynamic::{
    DEMO_DRUM_ID, DEMO_MACHINE_ID, DEMO_SPIN_DEGREES_PER_SECOND, DynamicId, DynamicMesh,
    DynamicObject, DynamicScene, DynamicSubmesh, DynamicUpdate, MAX_DYNAMIC_MESHES,
    MAX_DYNAMIC_OBJECTS, MAX_RUNTIME_DYNAMIC_OBJECTS,
};
use fixtures::{add_flush_mount_fixture, add_panel_fixture, add_round_fixture, add_wall_fixture};
use geometry::build_level_geometry_mesh;
pub use level_build::{
    BuildTimings, GraphicsTransition, LevelBuild, build_authoring_preview, build_level_geometry,
    build_level_geometry_with_assets, build_level_geometry_with_catalog,
    build_level_geometry_with_catalog_and_materials, build_level_geometry_with_materials,
    logical_materials,
};
pub use mesh::{
    BatchRange, LevelMesh, LevelMeshBatches, LevelMeshRange, MATERIAL_NONE, MaterialIndex,
    MaterialSlot, SMOOTH_NORMAL, SurfaceKey, SurfaceKind, SurfaceShine, Vertex, dequantize_unit,
    spatial_cell_grid,
};
pub use mesh::{MeshChunk, MeshPacker, finish_indexed_mesh};
pub use props::{PropMeshBatch, PropSubmeshBatch};

/// Near and far plane of the scene projection, in metres.
///
/// The near plane is the usual first-person 10 cm: the player's collision keeps
/// the eye about a radius from every wall, so raising it further would buy
/// precision the game does not need while risking a clip when leaning into a
/// corner. The far plane covers the largest shipped level several times over.
///
/// The two multiply the *depth buffer's* precision: with a 24-bit fixed-point
/// buffer the eye-space resolution at distance `z` is
/// `z^2 * (far - near) / (far * near) * 2^-24`, i.e. about 0.6 µm at 1 m,
/// 60 µm at 10 m and 6 mm at the far plane. A decal's whole depth bias is two
/// of those steps, so it can never visibly lift a marking off its surface.
pub const SCENE_NEAR_M: f32 = 0.1;
// Covers the 140 x 140 m Backrooms diagonal with headroom. Spatial buckets,
// occlusion and prop budgets still bound submitted work. Near stays at 0.1 m.
pub const SCENE_FAR_M: f32 = 256.0;

/// Resolves level material ids into surface keys and render parameters.
///
/// The geometry builder only ever asks this for a slot (from the geometry it is
/// emitting) and a material id (from the level), so an id never decides which
/// surface family it draws on and the renderer contains no list of known
/// materials.
pub struct MaterialLookup<'a> {
    table: &'a MaterialTable,
}

impl<'a> MaterialLookup<'a> {
    pub const fn new(table: &'a MaterialTable) -> Self {
        Self { table }
    }

    /// The surface key for one slot and material reference.
    ///
    /// The reference's optional shine override becomes the key's quantised
    /// [`SurfaceShine`], so two surfaces that share a material but not a shine
    /// value batch separately and draw with their own glossiness.
    pub fn key(&self, slot: MaterialSlot, material: MaterialRef<'_>) -> SurfaceKey {
        SurfaceKey::with_shine(
            slot.kind(),
            self.index(material.id),
            material.shine.map(SurfaceShine::from_unit),
        )
    }

    fn index(&self, material_id: &str) -> MaterialIndex {
        self.table.index_of(material_id).unwrap_or(MATERIAL_NONE)
    }

    fn entry(&self, key: SurfaceKey) -> Option<&'a ResolvedMaterial> {
        if key.has_material() {
            self.table.entry(key.material)
        } else {
            None
        }
    }

    /// World metres covered by one repeat of a key's texture.
    fn tile_metres(&self, key: SurfaceKey) -> f32 {
        self.entry(key)
            .map_or(crate::engine::assets::DEFAULT_TILE_METRES, |entry| {
                entry.tile_metres
            })
    }

    /// The material's static tint; white for keys without a material.
    fn tint(&self, key: SurfaceKey) -> [f32; 3] {
        self.entry(key).map_or([1.0, 1.0, 1.0], |entry| entry.tint)
    }

    /// World-space UVs for a key at a `(a, b)` world pair.
    fn uv(&self, key: SurfaceKey, a: f32, b: f32) -> [f32; 2] {
        tiled_uv(a, b, self.tile_metres(key))
    }
}

/// World-space UVs at a material's tiling: one texture repeat every
/// `tile_metres` of world surface, in both directions.
///
/// This is the one convention every surface shares: a floor/ceiling passes
/// `(x, z)`, a wall passes `(along the wall, up the wall)`. Keeping it in one
/// place is what makes a metre of wall show the same amount of wallpaper
/// whatever the sheet's pixel size.
#[must_use]
pub fn tiled_uv(a: f32, b: f32, tile_metres: f32) -> [f32; 2] {
    let tile = if tile_metres.is_finite() && tile_metres > 0.0 {
        tile_metres
    } else {
        crate::engine::assets::DEFAULT_TILE_METRES
    };
    [a / tile, b / tile]
}

/// One mesh corner carries its position, RGB and texture coordinates together.
type ColoredCorner = ([f32; 3], [f32; 3], [f32; 2]);

fn add_quad(vertices: &mut Vec<Vertex>, [c0, c1, c2, c3]: [ColoredCorner; 4]) {
    let vertex = |(pos, [r, g, b], uv): ColoredCorner| Vertex {
        pos,
        color: [r, g, b, 1.0],
        uv,
        ..Vertex::UNLIT
    };
    vertices.push(vertex(c0));
    vertices.push(vertex(c1));
    vertices.push(vertex(c2));
    vertices.push(vertex(c0));
    vertices.push(vertex(c2));
    vertices.push(vertex(c3));
}

fn add_quad_flat(
    vertices: &mut Vec<Vertex>,
    [p0, p1, p2, p3]: [[f32; 3]; 4],
    color: [f32; 3],
    [uv0, uv1, uv2, uv3]: [[f32; 2]; 4],
) {
    add_quad(
        vertices,
        [
            (p0, color, uv0),
            (p1, color, uv1),
            (p2, color, uv2),
            (p3, color, uv3),
        ],
    );
}

/// Capture adjacent sections when testing wall slab contacts.
const WALL_CONTACT_MARGIN_M: f32 = 0.25;

/// Converts a renderer count (segment, vertex or pixel index) to `f32`.
///
/// Every count in this module is bounded by the level geometry and GPU buffer
/// sizes, far below 2^24, where an `usize` to `f32` conversion is exact.
#[expect(
    clippy::as_conversions,
    clippy::cast_precision_loss,
    reason = "counts are < 2^24, where f32 is exact"
)] // counts are < 2^24, where f32 is exact
const fn count_to_f32(value: usize) -> f32 {
    value as f32
}

fn quad_normal(points: [[f32; 3]; 4]) -> [f32; 3] {
    let [a, b, c, d] = points;
    let edge = |p: [f32; 3], q: [f32; 3]| glam::Vec3::new(p[0] - q[0], p[1] - q[1], p[2] - q[2]);
    let diagonal = edge(c, a);
    let first = edge(b, a).cross(diagonal);
    // A tapered reveal can collapse either edge. Winding is defined by
    // the surviving triangle, including when the first has zero area.
    first
        .try_normalize()
        .unwrap_or_else(|| diagonal.cross(edge(d, a)).normalize_or_zero())
        .to_array()
}

/// One wall face parallel to the wall's length axis, ready to emit as a strip
/// of quads.
///
/// Sample the top edge so walls follow roof profiles.
///
/// UVs are world-space at the material's `tile_metres` period, and are
/// oriented so the image reads the way it was authored from the side the face
/// looks into: the image's top row is at the face's top, and its left edge is
/// on the viewer's left (`flip_u` is set for the faces whose outward normal
/// makes the world length axis run the other way). A creator can therefore put
/// a sign, a border or a directional pattern in a wall PNG and see it upright
/// and unmirrored in game.
struct WallFaceStrip<'a, Y: Fn(f32) -> f32, S: Fn(f32, f32) -> [f32; 3]> {
    /// The wall's length axis.
    axis: WallAxis,
    /// World position of the face across the wall's thickness.
    face: f32,
    /// World start of the face along the length axis.
    l0: f32,
    /// World end of the face along the length axis.
    l1: f32,
    /// World Y of the face's bottom edge.
    bottom: [f32; 2],
    /// The face's top edge at a length offset.
    top_at: Y,
    /// Parent wall's texture origin, independent of opening fragments.
    uv_v_ref: f32,
    /// Material shade at a world length/height, using the parent wall's span.
    shade_at: S,
    /// Whether the winding runs against the length axis.
    reversed: bool,
    /// Whether `u` is negated so the face reads unmirrored from its own side.
    flip_u: bool,
    contacts: &'a contact::Contacts,
    owner: usize,
    tile_metres: f32,
}

impl<Y: Fn(f32) -> f32, S: Fn(f32, f32) -> [f32; 3]> WallFaceStrip<'_, Y, S> {
    /// A world point on the face.
    const fn point(&self, at: f32, y: f32) -> [f32; 3] {
        match self.axis {
            WallAxis::X => [at, y, self.face],
            WallAxis::Z => [self.face, y, at],
        }
    }

    /// World-space tile UV of a point, at the face's own V reference.
    fn uv(&self, v_ref: f32, at: f32, y: f32) -> [f32; 2] {
        let u = if self.flip_u { -at } else { at };
        tiled_uv(u, v_ref - y, self.tile_metres)
    }

    /// Adjacent segments share the same height and colour at the boundary.
    fn boundaries(&self) -> Vec<WallBoundary> {
        let segments = usize::try_from(wall_segments((self.l1 - self.l0).abs())).unwrap_or(1);
        let boundary_count = segments.saturating_add(1);
        let mut boundaries: Vec<WallBoundary> = Vec::with_capacity(boundary_count);
        for boundary in 0..boundary_count {
            let at =
                self.l0 + (self.l1 - self.l0) * count_to_f32(boundary) / count_to_f32(segments);
            let top = (self.top_at)(at);
            let fraction = count_to_f32(boundary) / count_to_f32(segments);
            let bottom = (self.bottom[1] - self.bottom[0])
                .mul_add(fraction, self.bottom[0])
                .min(top);
            boundaries.push((
                at,
                top,
                bottom,
                (self.shade_at)(at, bottom),
                (self.shade_at)(at, top),
            ));
        }
        boundaries
    }

    /// Emits the face's merged lighting runs as quads.
    fn emit(&self, vertices: &mut Vec<Vertex>) {
        let uv_v_ref = self.uv_v_ref;
        let segments = usize::try_from(wall_segments((self.l1 - self.l0).abs())).unwrap_or(1);
        let boundaries = self.boundaries();
        for (start, end) in merge_wall_runs(&boundaries, segments) {
            let (first_index, second_index) = if self.reversed {
                (end, start)
            } else {
                (start, end)
            };
            let (
                Some(&(first_at, first_top, first_y, first_bottom_color, first_top_color)),
                Some(&(second_at, second_top, second_y, second_bottom_color, second_top_color)),
            ) = (boundaries.get(first_index), boundaries.get(second_index))
            else {
                continue;
            };
            if first_top <= first_y && second_top <= second_y {
                continue;
            }
            // Wound so the face's front side is the room the `normal` direction
            // points into (the outward side of the wall).
            let corners = [
                self.point(first_at, first_top),
                self.point(second_at, second_top),
                self.point(second_at, second_y),
                self.point(first_at, first_y),
            ];
            let first = vertices.len();
            add_quad(
                vertices,
                [
                    (
                        corners[0],
                        first_top_color,
                        self.uv(uv_v_ref, first_at, first_top),
                    ),
                    (
                        corners[1],
                        second_top_color,
                        self.uv(uv_v_ref, second_at, second_top),
                    ),
                    (
                        corners[2],
                        second_bottom_color,
                        self.uv(uv_v_ref, second_at, second_y),
                    ),
                    (
                        corners[3],
                        first_bottom_color,
                        self.uv(uv_v_ref, first_at, first_y),
                    ),
                ],
            );
            contact::clip_quad(
                self.contacts,
                vertices,
                first,
                PatchKind::Section(self.owner, self.axis),
                None,
            );
            // Intersections on sloping faces need the source wall's gradient,
            // which is not affine across the clipped polygon.
            if let Some(clipped) = vertices.get_mut(first..) {
                for vertex in clipped {
                    if corners.contains(&vertex.pos) {
                        continue;
                    }
                    let [x, y, z] = vertex.pos;
                    let at = match self.axis {
                        WallAxis::X => x,
                        WallAxis::Z => z,
                    };
                    let [red, green, blue] = (self.shade_at)(at, y);
                    vertex.color = [red, green, blue, 1.0];
                    vertex.uv = self.uv(uv_v_ref, at, y);
                }
            }
        }
    }
}

/// Emits one wall face parallel to the wall's length axis as a strip of quads.
#[expect(
    clippy::too_many_arguments,
    reason = "one emitter per face; see `WallFaceStrip`"
)] // one emitter per face; see `WallFaceStrip`
fn add_wall_length_face(
    vertices: &mut Vec<Vertex>,
    axis: WallAxis,
    l0: f32,
    l1: f32,
    face: f32,
    bottom: [f32; 2],
    top_at: impl Fn(f32) -> f32,
    uv_v_ref: f32,
    shade_at: impl Fn(f32, f32) -> [f32; 3],
    reversed: bool,
    flip_u: bool,
    contacts: &contact::Contacts,
    owner: usize,
    tile_metres: f32,
) {
    let strip = WallFaceStrip {
        axis,
        face,
        l0,
        l1,
        bottom,
        top_at,
        uv_v_ref,
        shade_at,
        reversed,
        flip_u,
        contacts,
        owner,
        tile_metres,
    };
    strip.emit(vertices);
}

/// One boundary sample of a wall length face: length offset, top edge and the
/// shaded colours of the bottom and top edge there.
type WallBoundary = (f32, f32, f32, [f32; 3], [f32; 3]);

/// Merges adjacent boundary samples whose colours and top edge are flat.
///
/// Returns the surviving `(start, end)` boundary index pairs, each covering one
/// emitted quad. Adjacent segments share a corner, so every boundary is sampled
/// once and a merged strip keeps a single value at each surviving edge.
fn merge_wall_runs(boundaries: &[WallBoundary], segments: usize) -> Vec<(usize, usize)> {
    let matches_run =
        |reference: &WallBoundary, candidate: &WallBoundary| {
            reference
                .3
                .iter()
                .zip(&candidate.3)
                .all(|(reference_channel, candidate_channel)| {
                    (candidate_channel - reference_channel).abs() <= TINT_MERGE_EPS
                })
                && reference.4.iter().zip(&candidate.4).all(
                    |(reference_channel, candidate_channel)| {
                        (candidate_channel - reference_channel).abs() <= TINT_MERGE_EPS
                    },
                )
                && (candidate.1 - reference.1).abs() <= HEIGHT_MERGE_EPS
                && (candidate.2 - reference.2).abs() <= HEIGHT_MERGE_EPS
        };
    let mut runs = Vec::new();
    let mut start = 0;
    while start < segments {
        let Some(reference) = boundaries.get(start) else {
            break;
        };
        // `end` is the run's far boundary. It starts one segment ahead (a run
        // always covers at least one segment) and grows while the boundary at
        // `end` still matches the reference, so the face's final boundary is
        // tested like every other one.
        let mut end = start.saturating_add(1);
        while end <= segments
            && boundaries
                .get(end)
                .is_some_and(|candidate| matches_run(reference, candidate))
        {
            end = end.saturating_add(1);
        }
        // `end` is the first boundary that does not belong to the run (or
        // `segments + 1` when the whole face does), so the run ends one short.
        let last_segment = end.saturating_sub(1).max(start.saturating_add(1));
        if boundaries.get(last_segment).is_none() {
            break;
        }
        runs.push((start, last_segment));
        start = last_segment;
    }
    runs
}

/// Tolerance for treating two walls as occupying the same plane, in metres.
///
/// It is the same 1 mm tolerance the floor cut lines and wall cross-section
/// merging already use, so a wall that is "the same wall" to those steps is
/// also the same wall here.
const WALL_COINCIDENCE_EPS: f32 = 1e-3;

/// Current pre-release geometry revision; superseded layouts require recompilation.
pub const GEOMETRY_REVISION: u32 = 17;

/// One material run of a coalesced wall group: a rectangle in the group's own
/// (length, height) space over which the visible material is constant.
///
/// A run is the intersection of the group's solid volume with one authored
/// member's solid volume, so a wall that is coincident with another only over
/// part of its height (a longer wall in the next room, an overlay that stops at
/// a skirting) still contributes exactly the material the authored surfaces
/// used to show, once. The faces are ordered like the two length faces the
/// emitter walks: the low-thickness face first (north on an X-axis wall, west
/// on a Z-axis wall), the high-thickness face second (south/east).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::engine::render) struct WallMaterialRun {
    faces: [SurfaceKey; 2],
    /// Key used by sills, headers and reveals inside this run.
    pub body: SurfaceKey,
}

/// One wall the geometry builder emits.
///
/// A wall on its own is emitted exactly as authored. Several walls that
/// overlap in the same plane (same axis and thickness span, overlapping length
/// and overlapping height) are coincident geometry: a material overlay, a wall
/// continued into the next room, a second slab sharing a corner. They are
/// resolved into one synthetic wall whose solid volume is the *union* of the
/// group's solid patches and whose (length, height) cells carry the last
/// covering member's material, so every surface is emitted once and there is no
/// second coplanar mesh to fight for the same depth value.
pub(in crate::engine::render) enum WallUnit<'a> {
    Plain {
        index: usize,
        wall: &'a WallDef,
    },
    Coalesced {
        /// Every authored wall index this unit resolves.
        members: Vec<usize>,
        /// The synthetic wall, boxed: it is materialised per group and much
        /// larger than a plain unit's borrowed reference, so the enum stays
        /// small by value.
        wall: Box<WallDef>,
        /// The group's solid profile in the unit wall's local length space.
        slices: Vec<WallSlice>,
        runs: Vec<WallMaterialRun>,
    },
}

impl WallUnit<'_> {
    const fn wall(&self) -> &WallDef {
        match self {
            Self::Plain { wall, index: _ } => wall,
            Self::Coalesced {
                wall,
                members: _,
                slices: _,
                runs: _,
            } => wall,
        }
    }

    /// Every authored wall index whose volume this unit emits.
    fn members(&self) -> &[usize] {
        match self {
            Self::Plain { index, wall: _ } => std::slice::from_ref(index),
            Self::Coalesced {
                members,
                wall: _,
                slices: _,
                runs: _,
            } => members,
        }
    }

    /// The earliest authored wall index this unit emits.
    ///
    /// A coalesced group's members are collected in authored order, so this is
    /// the group's first member. It is the unit's ordering key for cross-wall
    /// cap ownership: the lower key keeps an overlap, the higher one subtracts
    /// it (see `emit_wall_caps`).
    fn first_member(&self) -> usize {
        match self {
            Self::Plain { index, wall: _ } => *index,
            Self::Coalesced {
                members,
                wall: _,
                slices: _,
                runs: _,
            } => members.first().copied().unwrap_or(0),
        }
    }

    /// The unit's solid profile, in the unit wall's local length space.
    ///
    /// A plain wall cuts its own openings; a coalesced group carries the union
    /// already resolved by [`coalesce_wall_group`].
    fn slices(&self, surfaces: &LevelSurfaces<'_>) -> Vec<WallSlice> {
        match self {
            Self::Plain { wall, index: _ } => surfaces.wall_mesh_slices(wall),
            Self::Coalesced {
                slices,
                members: _,
                wall: _,
                runs: _,
            } => slices.clone(),
        }
    }

    /// Group resolution and merging keep exactly one finish per solid
    /// slice. A shared edge cannot disambiguate which side owns the paint.
    fn material_run(&self, index: usize) -> Option<WallMaterialRun> {
        match self {
            Self::Plain { index: _, wall: _ } => None,
            Self::Coalesced {
                runs,
                members: _,
                wall: _,
                slices: _,
            } => runs.get(index).copied(),
        }
    }
}

/// Wall facts the coincidence grouping compares.
#[derive(Clone, Copy)]
struct WallSlab {
    axis: WallAxis,
    /// Thickness span across the length axis (min, max).
    thickness: (f32, f32),
    /// World base and top of the wall.
    base: f32,
    top: f32,
    /// World span along the length axis (start, end).
    length: (f32, f32),
}

/// World Y span of a wall: its authored base and its top, which follows the
/// room ceiling profile when the wall does not author an explicit height.
///
/// The top is the maximum over the wall's length (a gable-end wall reaches the
/// ridge in the middle), so collision and coalescing both see the conservative
/// extent while the emitter clips each face against the exact local ceiling.
fn wall_vertical_extent(wall: &WallDef, surfaces: &LevelSurfaces<'_>) -> (f32, f32) {
    let length = wall.length();
    let breaks = surfaces.wall_profile_breaks(wall);
    let mut base = wall.y;
    let mut top = f32::NEG_INFINITY;
    let probes = std::iter::once(0.0)
        .chain(std::iter::once(length))
        .chain(breaks.iter().copied());
    for at in probes {
        let clear = wall
            .height
            .unwrap_or_else(|| surfaces.clear_ceiling_height_along(wall, at));
        let candidate = wall.y + clear;
        base = base.min(candidate);
        top = top.max(candidate);
    }
    (base, top)
}

fn wall_slab(wall: &WallDef, surfaces: &LevelSurfaces<'_>) -> Option<WallSlab> {
    let axis = wall.axis();
    let (x0, x1) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (z0, z1) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let thickness = match axis {
        WallAxis::X => (z0, z1),
        WallAxis::Z => (x0, x1),
    };
    let length_span = match axis {
        WallAxis::X => (x0, x1),
        WallAxis::Z => (z0, z1),
    };
    let length = wall.length();
    if !length.is_finite() || length <= WALL_COINCIDENCE_EPS {
        return None;
    }
    let (base, top) = wall_vertical_extent(wall, surfaces);
    if !base.is_finite() || !top.is_finite() || top <= base + WALL_COINCIDENCE_EPS {
        return None;
    }
    Some(WallSlab {
        axis,
        thickness,
        base,
        top,
        length: length_span,
    })
}

/// The two length-face keys and the body key of one wall.
fn wall_material_keys(
    wall: &WallDef,
    default_wall: MaterialRef<'_>,
    materials: &MaterialLookup<'_>,
) -> ([SurfaceKey; 2], SurfaceKey) {
    let wall_ref = wall.material_ref().unwrap_or(default_wall);
    let axis = wall.axis();
    let (low_name, high_name) = match axis {
        WallAxis::X => ("north", "south"),
        WallAxis::Z => ("west", "east"),
    };
    let face = |name: &str| {
        materials.key(
            MaterialSlot::Wall,
            wall.face_ref(name).unwrap_or(default_wall),
        )
    };
    (
        [face(low_name), face(high_name)],
        materials.key(MaterialSlot::Wall, wall_ref),
    )
}

/// Root of a union-find set, with path compression.
///
/// Indices always come from the wall enumeration, so they stay in range; a
/// missing entry simply ends the walk instead of panicking.
fn find_root(parent: &mut [usize], index: usize) -> usize {
    let mut root = index;
    loop {
        let Some(&next) = parent.get(root) else {
            return root;
        };
        if next == root {
            break;
        }
        root = next;
    }
    let mut cursor = index;
    while let Some(&next) = parent.get(cursor) {
        if next == root {
            break;
        }
        if let Some(slot) = parent.get_mut(cursor) {
            *slot = root;
        }
        cursor = next;
    }
    root
}

/// One authored wall's solid patch, in world length coordinates, for the
/// group union.
#[derive(Clone, Copy, Debug)]
struct MemberSolid {
    index: usize,
    start: f32,
    end: f32,
    bottom: f32,
    top: f32,
}

/// The resolved wall emission plan for one level build.
pub(in crate::engine::render) struct WallLayout<'a> {
    /// One emission unit per wall or coincident group, in authored order.
    pub units: Vec<WallUnit<'a>>,
    /// Flat sections used for early ceiling and slab clipping.
    pub coverages: Vec<WallCoverage>,
}

pub(in crate::engine::render) fn wall_layout<'a>(
    level: &'a LevelDef,
    surfaces: &LevelSurfaces<'_>,
    materials: &MaterialLookup<'_>,
) -> WallLayout<'a> {
    let default_wall = level.defaults.wall_ref();
    let walls = &level.walls;
    let slabs: Vec<Option<WallSlab>> = walls.iter().map(|wall| wall_slab(wall, surfaces)).collect();
    let joins: Vec<_> = walls
        .iter()
        .zip(&slabs)
        .enumerate()
        .map(|(index, (wall, slab_option))| {
            if wall.openings.iter().any(|opening| opening.shape.is_arch()) {
                return None;
            }
            let slab = slab_option.as_ref()?;
            let height = wall.height?;
            if wall_has_cap_contacts(index, slab, &slabs) {
                return None;
            }
            Some(WallJoinKey {
                frame: [
                    wall.y.to_bits(),
                    height.to_bits(),
                    slab.thickness.0.to_bits(),
                    slab.thickness.1.to_bits(),
                ],
                room: geometry::wall_parent_room(level, wall, slab.base, slab.top),
                rooms: wall_join_rooms(level, slab)?,
                materials: wall_material_keys(wall, default_wall, materials),
            })
        })
        .collect();
    let groups = wall_groups(&slabs, Some(joins.as_slice()));

    let mut units: Vec<WallUnit<'a>> = Vec::with_capacity(groups.len());
    let mut cap_groups: Vec<_> = (0..walls.len()).collect();
    for group in groups {
        // The whole collinear group has one priority against a crossing
        // partition, even when different height frames require separate
        // emission. Otherwise pairwise precedence can form a cycle.
        if let Some(&first) = group.first() {
            for &index in &group {
                if let Some(group_id) = cap_groups.get_mut(index) {
                    *group_id = first;
                }
            }
        }
        // Only a common rigid frame can be represented by rectangular cells.
        // Other unions keep each source's own aperture, UVs and gradient.
        // The contact tree clips those faces against the other real prisms.
        let host = group.first().and_then(|&i| walls.get(i));
        let common_frame = host.is_some_and(|first| {
            first.height.is_some()
                && group.iter().all(|&index| {
                    walls.get(index).is_some_and(|wall| {
                        wall.y.to_bits() == first.y.to_bits()
                            && wall.height == first.height
                            && !wall.openings.iter().any(|opening| opening.shape.is_arch())
                    })
                })
        });
        if group.len() == 1 || !common_frame {
            units.extend(group.into_iter().filter_map(|index| {
                Some(WallUnit::Plain {
                    index,
                    wall: walls.get(index)?,
                })
            }));
            continue;
        }
        if let Some(unit) =
            coalesce_wall_group(&group, &slabs, walls, surfaces, materials, default_wall)
        {
            units.push(unit);
        }
    }
    // The unit each authored wall is emitted by, keyed by the unit's earliest
    // member: the deterministic order the cross-wall cap ownership rule uses.
    // A wall outside every unit keeps its own index, which is also its order.
    units.sort_by_key(WallUnit::first_member);
    let mut owners: Vec<usize> = (0..walls.len()).collect();
    for unit in &units {
        let first = unit.first_member();
        for &member in unit.members() {
            if let Some(owner) = owners.get_mut(member) {
                *owner = first;
            }
        }
    }
    let coverages = walls
        .iter()
        .enumerate()
        .map(|(index, wall)| {
            wall_coverage(
                owners.get(index).copied().unwrap_or(index),
                cap_groups.get(index).copied().unwrap_or(index),
                wall,
                surfaces,
            )
        })
        .collect();
    WallLayout { units, coverages }
}

// Matching parent frames preserve both texture V phase and material shade.
// Ceiling-following walls deliberately have no key: coalescing them into a
// rigid synthetic slab would discard their roof profile.
#[derive(PartialEq, Eq)]
struct WallJoinKey {
    frame: [u32; 4],
    room: Option<usize>,
    rooms: Vec<usize>,
    materials: ([SurfaceKey; 2], SurfaceKey),
}

/// A new unit inherits its earliest member's cap priority. Keep sections
/// with intersecting wall footprints separate so interleaved authored walls
/// retain the exact material ownership of every coplanar cap intersection.
fn wall_has_cap_contacts(index: usize, slab: &WallSlab, slabs: &[Option<WallSlab>]) -> bool {
    let bounds = |value: &WallSlab| match value.axis {
        WallAxis::X => (value.length, value.thickness),
        WallAxis::Z => (value.thickness, value.length),
    };
    let (x, z) = bounds(slab);
    slabs.iter().enumerate().any(|(other_index, candidate)| {
        let Some(other) = candidate else { return false };
        let (ox, oz) = bounds(other);
        index != other_index
            && x.0.max(ox.0) < x.1.min(ox.1)
            && z.0.max(oz.0) < z.1.min(oz.1)
            && slab.base <= other.top + WALL_COINCIDENCE_EPS
            && slab.top >= other.base - WALL_COINCIDENCE_EPS
    })
}

/// A merged strip must not change the strict face-room selection made at
/// its midpoint. Require the same complete room memberships along its length;
/// partial contacts and pitched roofs remain separate rather than guessing.
fn wall_join_rooms(level: &LevelDef, slab: &WallSlab) -> Option<Vec<usize>> {
    let overlaps = |(x0, x1, z0, z1): (f32, f32, f32, f32)| {
        let (along, across) = match slab.axis {
            WallAxis::X => ((x0, x1), (z0, z1)),
            WallAxis::Z => ((z0, z1), (x0, x1)),
        };
        along.1 > slab.length.0
            && along.0 < slab.length.1
            && across.1 >= slab.thickness.0 - WALL_CONTACT_MARGIN_M
            && across.0 <= slab.thickness.1 + WALL_CONTACT_MARGIN_M
    };
    // These profiles can change strict height ownership along a face even
    // inside one room. Keep their original sections instead of inferring it.
    if level
        .floor_regions
        .iter()
        .map(crate::engine::level::FloorRegionDef::bounds)
        .chain(
            level
                .ramps
                .iter()
                .map(crate::engine::level::RampDef::bounds),
        )
        .chain(
            level
                .stairs
                .iter()
                .map(crate::engine::level::StairDef::bounds),
        )
        .any(overlaps)
    {
        return None;
    }
    let mut rooms = Vec::new();
    for (index, room) in level.room_iter().enumerate() {
        let (x0, x1, z0, z1) = room.bounds();
        let (along, across) = match slab.axis {
            WallAxis::X => ((x0, x1), (z0, z1)),
            WallAxis::Z => ((z0, z1), (x0, x1)),
        };
        if along.1 <= slab.length.0
            || along.0 >= slab.length.1
            || across.1 < slab.thickness.0 - WALL_CONTACT_MARGIN_M
            || across.0 > slab.thickness.1 + WALL_CONTACT_MARGIN_M
        {
            continue;
        }
        if along.0 > slab.length.0
            || along.1 < slab.length.1
            || matches!(
                room.ceiling,
                crate::engine::level::CeilingProfileDef::Gable {
                    ridge: _,
                    ridge_rise: _
                }
            )
        {
            return None;
        }
        rooms.push(index);
    }
    Some(rooms)
}

/// Groups coincident collinear wall slabs transitively (union-find over wall
/// indices), in first-appearance order so the emitted range order stays
/// deterministic and follows the authored wall order.
///
/// Two walls group when they share a plane and a thickness span and overlap in
/// *both* their length span and their height span. Requiring the spans to
/// overlap rather than to be equal is what lets a wall continued into the next
/// room (a different base or top) resolve into the same single surface as the
/// wall it continues from.
fn wall_groups(
    slabs: &[Option<WallSlab>],
    joins: Option<&[Option<WallJoinKey>]>,
) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..slabs.len()).collect();
    for (i, slab) in slabs.iter().enumerate() {
        let Some(a) = *slab else { continue };
        for (j, other) in slabs.iter().enumerate().skip(i.saturating_add(1)) {
            let Some(b) = *other else { continue };
            if a.axis != b.axis
                || (a.thickness.0 - b.thickness.0).abs() > WALL_COINCIDENCE_EPS
                || (a.thickness.1 - b.thickness.1).abs() > WALL_COINCIDENCE_EPS
            {
                continue;
            }
            // The two footprints must overlap for the walls to share a surface.
            let (a_start, a_end) = a.length;
            let (b_start, b_end) = b.length;
            let shared_start = a_start.max(b_start);
            let shared_end = a_end.min(b_end);
            if shared_end - shared_start <= WALL_COINCIDENCE_EPS {
                continue;
            }
            let shared_base = a.base.max(b.base);
            let shared_top = a.top.min(b.top);
            if shared_top - shared_base <= WALL_COINCIDENCE_EPS {
                continue;
            }
            let (root_a, root_b) = (find_root(&mut parent, i), find_root(&mut parent, j));
            if root_a != root_b
                && let Some(slot) = parent.get_mut(root_b)
            {
                *slot = root_a;
            }
        }
    }

    if let Some(join_keys) = joins {
        connect_wall_sections(slabs, join_keys, &mut parent);
    }

    let mut group_of: Vec<Option<usize>> = vec![None; slabs.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (i, slab) in slabs.iter().enumerate() {
        if slab.is_none() {
            continue;
        }
        let root = find_root(&mut parent, i);
        let group_index = group_of.get(root).copied().flatten().unwrap_or_else(|| {
            let index = groups.len();
            if let Some(slot) = group_of.get_mut(root) {
                *slot = Some(index);
            }
            groups.push(Vec::new());
            index
        });
        if let Some(group) = groups.get_mut(group_index) {
            group.push(i);
        }
    }
    groups
}

/// Connect only isolated, matching-frame sections after the legacy overlap
/// resolution. Never bridge a gap or reframe an existing overlay group.
fn connect_wall_sections(
    slabs: &[Option<WallSlab>],
    joins: &[Option<WallJoinKey>],
    parent: &mut [usize],
) {
    // Keep existing overlapping groups intact. An overlay with a different
    // height/material must not transitively drag its neighbour into a new
    // shade/UV frame merely because one member happens to match it.
    let mut sizes = vec![0_usize; slabs.len()];
    for index in 0..slabs.len() {
        let root = find_root(parent, index);
        if let Some(size) = sizes.get_mut(root) {
            *size = size.saturating_add(1);
        }
    }
    let isolated: Vec<_> = (0..slabs.len())
        .map(|index| {
            let root = find_root(parent, index);
            sizes.get(root) == Some(&1)
        })
        .collect();
    for (i, slab) in slabs.iter().enumerate() {
        let Some(a) = slab else { continue };
        let Some(Some(key)) = joins.get(i) else {
            continue;
        };
        if isolated.get(i) != Some(&true) {
            continue;
        }
        for (j, other) in slabs.iter().enumerate().skip(i.saturating_add(1)) {
            let Some(b) = other else { continue };
            let shared_start = a.length.0.max(b.length.0);
            let shared_end = a.length.1.min(b.length.1);
            if isolated.get(j) != Some(&true)
                || joins.get(j).and_then(Option::as_ref) != Some(key)
                || a.axis != b.axis
                // Never bridge even a small positive authored gap.
                || shared_end < shared_start
                || shared_end - shared_start > WALL_COINCIDENCE_EPS
            {
                continue;
            }
            let (root_a, root_b) = (find_root(parent, i), find_root(parent, j));
            if root_a != root_b
                && let Some(slot) = parent.get_mut(root_b)
            {
                *slot = root_a;
            }
        }
    }
}

/// Union length span of a group of coincident walls.
fn group_union_span(group: &[usize], slabs: &[Option<WallSlab>]) -> (f32, f32) {
    group
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), index| {
            let (start, end) = slabs
                .get(*index)
                .copied()
                .flatten()
                .map_or((0.0, 0.0), |slab| slab.length);
            (lo.min(start), hi.max(end))
        })
}

/// Exact rectangles only. Contact prisms handle the remaining slopes.
#[derive(Debug)]
pub(in crate::engine::render) struct WallCoverage {
    /// The first member of the emitting unit prevents self-clipping.
    owner: usize,
    /// The first member of the collinear union controls crossing caps.
    cap_group: usize,
    axis: WallAxis,
    /// World span across the wall's thickness axis.
    thickness: (f32, f32),
    /// Solid rectangles as `(world length start, world length end, bottom Y,
    /// top Y)`.
    solids: Vec<(f32, f32, f32, f32)>,
}

/// Resolves one authored wall's solid volume and its solid patches.
fn wall_coverage(
    owner: usize,
    cap_group: usize,
    wall: &WallDef,
    surfaces: &LevelSurfaces<'_>,
) -> WallCoverage {
    let axis = wall.axis();
    let (x0, x1) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (z0, z1) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let thickness = match axis {
        WallAxis::X => (z0, z1),
        WallAxis::Z => (x0, x1),
    };
    let (origin_x, origin_z) = wall.length_origin();
    let origin = match axis {
        WallAxis::X => origin_x,
        WallAxis::Z => origin_z,
    };
    let slices = surfaces.wall_mesh_slices(wall);
    let mut solids: Vec<(f32, f32, f32, f32)> = slices
        .iter()
        .filter(|slice| {
            slice.sloped_bottom.is_none()
                && (wall.height.is_some()
                    || surfaces
                        .wall_ceiling_room(wall, f32::midpoint(slice.start, slice.end))
                        .is_some_and(|room| {
                            room.ceiling.ridge_axis().is_none()
                                && wall.y.to_bits() == room.floor_y.to_bits()
                        }))
        })
        .map(|slice| {
            (
                origin + slice.start,
                origin + slice.end,
                slice.bottom,
                slice.top,
            )
        })
        .collect();
    solids.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    WallCoverage {
        owner,
        cap_group,
        axis,
        thickness,
        solids,
    }
}

/// Subtracts covered rectangles from an exposed `(across low, across high,
/// bottom, top)` rectangle, returning the disjoint remaining rectangles.
///
/// Both axes are cut at every covered edge, so the result is an exact
/// partition: a wall end half-covered by a thinner abutting wall keeps exactly
/// the half that is still exposed.
pub fn subtract_rectangles(
    exposed: (f32, f32, f32, f32),
    covered: &[(f32, f32, f32, f32)],
) -> Vec<(f32, f32, f32, f32)> {
    subtract_rectangles_with_tolerance(exposed, covered, WALL_COINCIDENCE_EPS)
}

fn subtract_rectangles_with_tolerance(
    exposed: (f32, f32, f32, f32),
    covered: &[(f32, f32, f32, f32)],
    tolerance: f32,
) -> Vec<(f32, f32, f32, f32)> {
    let (a0, a1, b0, b1) = exposed;
    if a1 - a0 <= tolerance || b1 - b0 <= tolerance {
        return Vec::new();
    }
    let mut a_cuts = vec![a0, a1];
    let mut b_cuts = vec![b0, b1];
    let mut clipped: Vec<(f32, f32, f32, f32)> = Vec::new();
    for &(ca0, ca1, cb0, cb1) in covered {
        let low_a = ca0.max(a0);
        let high_a = ca1.min(a1);
        let low_b = cb0.max(b0);
        let high_b = cb1.min(b1);
        if high_a - low_a <= tolerance || high_b - low_b <= tolerance {
            continue;
        }
        a_cuts.push(low_a);
        a_cuts.push(high_a);
        b_cuts.push(low_b);
        b_cuts.push(high_b);
        clipped.push((low_a, high_a, low_b, high_b));
    }
    if clipped.is_empty() {
        return vec![exposed];
    }
    a_cuts.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    a_cuts.dedup_by(|x, y| (*x - *y).abs() <= tolerance);
    b_cuts.sort_by(|x, y| x.partial_cmp(y).unwrap_or(std::cmp::Ordering::Equal));
    b_cuts.dedup_by(|x, y| (*x - *y).abs() <= tolerance);

    let mut remaining = Vec::new();
    for a_pair in a_cuts.windows(2) {
        let &[a_low, a_high] = a_pair else { continue };
        for b_pair in b_cuts.windows(2) {
            let &[b_low, b_high] = b_pair else { continue };
            if a_high - a_low <= tolerance || b_high - b_low <= tolerance {
                continue;
            }
            let a_mid = f32::midpoint(a_low, a_high);
            let b_mid = f32::midpoint(b_low, b_high);
            let is_covered = clipped.iter().any(|(ca0, ca1, cb0, cb1)| {
                a_mid >= *ca0 - tolerance
                    && a_mid <= *ca1 + tolerance
                    && b_mid >= *cb0 - tolerance
                    && b_mid <= *cb1 + tolerance
            });
            if !is_covered {
                remaining.push((a_low, a_high, b_low, b_high));
            }
        }
    }
    remaining
}

/// Coalesces coincident rectangular sections with one shared rigid frame.
/// A solid covers an earlier aperture. Last paint wins within each cell.
fn coalesce_wall_group<'a>(
    group: &[usize],
    slabs: &[Option<WallSlab>],
    walls: &'a [WallDef],
    surfaces: &LevelSurfaces<'_>,
    materials: &MaterialLookup<'_>,
    default_wall: MaterialRef<'_>,
) -> Option<WallUnit<'a>> {
    let (lo, hi) = group_union_span(group, slabs);
    let host_index = *group.first()?;
    let host = walls.get(host_index)?;

    let solids = group_member_solids(group, walls, surfaces);

    let (mut slices, mut runs) = group_solid_cells(&solids, lo, hi, walls, materials, default_wall);
    // Folding neighbouring cells is what keeps an ordinary group down to one
    // quad per face.
    frames_merge(&mut slices, &mut runs);

    // The synthetic wall spans the group's whole union, sharing the host's
    // thickness; its solid profile and materials travel separately. Collision
    // keeps using the authored walls, so this is a rendering-only resolution.
    let (t0, t1) = match host.axis() {
        WallAxis::X => (
            host.z.min(host.z + host.depth),
            host.z.max(host.z + host.depth),
        ),
        WallAxis::Z => (
            host.x.min(host.x + host.width),
            host.x.max(host.x + host.width),
        ),
    };
    let mut wall = host.clone();
    wall.openings = Vec::new();
    match host.axis() {
        WallAxis::X => {
            wall.x = lo;
            wall.width = hi - lo;
            wall.z = t0;
            wall.depth = t1 - t0;
        }
        WallAxis::Z => {
            wall.z = lo;
            wall.depth = hi - lo;
            wall.x = t0;
            wall.width = t1 - t0;
        }
    }
    Some(WallUnit::Coalesced {
        members: group.to_vec(),
        wall: Box::new(wall),
        slices,
        runs,
    })
}

/// Every member's solid patches, in world length coordinates.
fn group_member_solids(
    group: &[usize],
    walls: &[WallDef],
    surfaces: &LevelSurfaces<'_>,
) -> Vec<MemberSolid> {
    let mut solids: Vec<MemberSolid> = Vec::new();
    for index in group {
        let Some(wall) = walls.get(*index) else {
            continue;
        };
        let (origin_x, origin_z) = wall.length_origin();
        let origin = match wall.axis() {
            WallAxis::X => origin_x,
            WallAxis::Z => origin_z,
        };
        for slice in surfaces.wall_mesh_slices(wall) {
            solids.push(MemberSolid {
                index: *index,
                start: origin + slice.start,
                end: origin + slice.end,
                bottom: slice.bottom,
                top: slice.top,
            });
        }
    }
    solids
}

/// Partitions a group's union into `(length, height)` cells, each carrying the
/// material of the last member whose solid volume covers it.
fn group_solid_cells(
    solids: &[MemberSolid],
    lo: f32,
    hi: f32,
    walls: &[WallDef],
    materials: &MaterialLookup<'_>,
    default_wall: MaterialRef<'_>,
) -> (Vec<WallSlice>, Vec<WallMaterialRun>) {
    let mut length_cuts: Vec<f32> = vec![lo, hi];
    for solid in solids {
        if solid.end <= lo + WALL_COINCIDENCE_EPS || solid.start >= hi - WALL_COINCIDENCE_EPS {
            continue;
        }
        length_cuts.push(solid.start.clamp(lo, hi));
        length_cuts.push(solid.end.clamp(lo, hi));
    }
    length_cuts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    length_cuts.dedup_by(|a, b| (*a - *b).abs() <= WALL_COINCIDENCE_EPS);

    let default_face = materials.key(MaterialSlot::Wall, default_wall);
    let mut slices: Vec<WallSlice> = Vec::new();
    let mut runs: Vec<WallMaterialRun> = Vec::new();
    for pair in length_cuts.windows(2) {
        let &[start, end] = pair else { continue };
        if end - start <= WALL_COINCIDENCE_EPS {
            continue;
        }
        // Members whose patch spans this length segment completely.
        let covering: Vec<&MemberSolid> = solids
            .iter()
            .filter(|solid| {
                solid.start <= start + WALL_COINCIDENCE_EPS
                    && solid.end >= end - WALL_COINCIDENCE_EPS
            })
            .collect();
        if covering.is_empty() {
            continue;
        }
        let mut y_cuts: Vec<f32> = Vec::new();
        for solid in &covering {
            y_cuts.push(solid.bottom);
            y_cuts.push(solid.top);
        }
        y_cuts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        y_cuts.dedup_by(|a, b| (*a - *b).abs() <= WALL_COINCIDENCE_EPS);
        for y_pair in y_cuts.windows(2) {
            let &[bottom, top] = y_pair else { continue };
            if top - bottom <= WALL_COINCIDENCE_EPS {
                continue;
            }
            let middle = f32::midpoint(bottom, top);
            // The last covering member in authored order owns the cell.
            let mut visible: Option<usize> = None;
            for solid in &covering {
                if solid.bottom <= middle && solid.top >= middle {
                    visible = Some(solid.index);
                }
            }
            let Some(index) = visible else { continue };
            let (faces, body) = walls
                .get(index)
                .map_or(([default_face, default_face], default_face), |wall| {
                    wall_material_keys(wall, default_wall, materials)
                });
            slices.push(WallSlice {
                start: start - lo,
                end: end - lo,
                bottom,
                top,
                sloped_bottom: None,
            });
            runs.push(WallMaterialRun { faces, body });
        }
    }
    (slices, runs)
}

/// Folds adjacent cells of one coalesced group whose solid profile and
/// material are identical into one span, horizontally and vertically.
///
/// Merging is what keeps an ordinary group down to one quad per face; it also
/// removes the interior boundary those cells would otherwise emit a pair of
/// coincident caps along.
fn frames_merge(slices: &mut Vec<WallSlice>, runs: &mut Vec<WallMaterialRun>) {
    // A horizontal merge can expose a vertical one and vice versa, so the two
    // passes alternate until neither changes anything. Each pass only removes
    // entries, so the loop is bounded by the input cell count.
    for _ in 0..slices.len() {
        let before = slices.len();
        merge_cells(slices, runs, false);
        merge_cells(slices, runs, true);
        if slices.len() == before {
            break;
        }
    }
}

/// One ordered pass of [`frames_merge`]: `vertical` folds cells that share a
/// length span, otherwise cells that share a height span.
fn merge_cells(slices: &mut Vec<WallSlice>, runs: &mut Vec<WallMaterialRun>, vertical: bool) {
    let mut merged_slices: Vec<WallSlice> = Vec::with_capacity(slices.len());
    let mut merged_runs: Vec<WallMaterialRun> = Vec::with_capacity(runs.len());
    for (slice, run) in slices.drain(..).zip(runs.drain(..)) {
        let flat = |a: f32, b: f32| (a - b).abs() <= WALL_COINCIDENCE_EPS;
        let adjacent = merged_slices.last().is_some_and(|last| {
            if vertical {
                flat(last.start, slice.start)
                    && flat(last.end, slice.end)
                    && flat(last.top, slice.bottom)
            } else {
                flat(last.end, slice.start)
                    && flat(last.bottom, slice.bottom)
                    && flat(last.top, slice.top)
            }
        });
        let same_material = merged_runs
            .last()
            .is_some_and(|last| last.faces == run.faces && last.body == run.body);
        if adjacent && same_material {
            if let Some(last) = merged_slices.last_mut() {
                last.end = last.end.max(slice.end);
                last.top = last.top.max(slice.top);
                last.bottom = last.bottom.min(slice.bottom);
            }
        } else {
            merged_slices.push(slice);
            merged_runs.push(run);
        }
    }
    *slices = merged_slices;
    *runs = merged_runs;
}

/// Wall end cap or opening reveal oriented along the length axis.
/// The four corners supply per-vertex material colour. UVs follow
/// horizontal world distance and height.
#[expect(
    clippy::too_many_arguments,
    reason = "Wall cross sections need orientation, thickness, corners and material."
)]
fn add_wall_cross_quad(
    vertices: &mut Vec<Vertex>,
    axis: WallAxis,
    at: f32,
    thickness: (f32, f32),
    bottom: f32,
    top: [f32; 2],
    facing_positive: bool,
    contacts: &contact::Contacts,
    owner: usize,
    corners: [[f32; 3]; 4],
    tile_metres: f32,
) {
    let (t0, t1) = thickness;
    let [top_low, top_high] = top;
    let uv_top = top_low.max(top_high);
    // Start at the low-thickness bottom edge and wind around the section.
    let (a, b, c, d) = match axis {
        // Length runs along X, so the cross section lies in the Z/Y plane.
        WallAxis::X => (
            ([at, bottom, t0], corners[0]),
            ([at, bottom, t1], corners[1]),
            ([at, top_high, t1], corners[2]),
            ([at, top_low, t0], corners[3]),
        ),
        // Length runs along Z, so the cross section lies in the X/Y plane.
        WallAxis::Z => (
            ([t0, bottom, at], corners[0]),
            ([t1, bottom, at], corners[1]),
            ([t1, top_high, at], corners[2]),
            ([t0, top_low, at], corners[3]),
        ),
    };
    // Forward order faces -X for a Z/Y section and +Z for an X/Y section.
    // Select the outward winding while carrying each corner's color and UV.
    let order = if facing_positive == (axis == WallAxis::Z) {
        [a, b, c, d]
    } else {
        [b, a, d, c]
    };
    let uv = |point: [f32; 3]| match axis {
        WallAxis::X => tiled_uv(point[2], uv_top - point[1], tile_metres),
        WallAxis::Z => tiled_uv(point[0], uv_top - point[1], tile_metres),
    };
    let first = vertices.len();
    add_quad(
        vertices,
        [
            (order[0].0, order[0].1, uv(order[0].0)),
            (order[1].0, order[1].1, uv(order[1].0)),
            (order[2].0, order[2].1, uv(order[2].0)),
            (order[3].0, order[3].1, uv(order[3].0)),
        ],
    );
    contact::clip_quad(contacts, vertices, first, PatchKind::End(owner, axis), None);
}

/// Emit the catalogued fallback box with its authored colour.
fn add_prop_box(
    vertices: &mut Vec<Vertex>,
    prop: &PropDef,
    size: [f32; 3],
    color: [f32; 3],
    base_y: f32,
) {
    let half_w = size[0] * 0.5;
    let span_rise = prop
        .span
        .map_or(0.0, |span| span.rise * size[0] / span.length);
    let half_h = (size[1] - span_rise.abs()) * 0.5;
    let half_d = size[2] * 0.5;
    let rotation = prop.orientation();
    let origin = glam::Vec3::new(prop.x, base_y + prop.y, prop.z);
    let corner = |sx: f32, sy: f32, sz: f32| -> [f32; 3] {
        let relative = rotation.mul_vec3(glam::Vec3::new(
            sx * half_w,
            sx.mul_add(span_rise * 0.5, sy.mul_add(half_h, half_h)),
            sz * half_d,
        ));
        [
            origin.x + relative.x,
            origin.y + relative.y,
            origin.z + relative.z,
        ]
    };

    // Corner signs per face: top, bottom, south (+Z), north (-Z), west (-X), east (+X).
    let faces: [[(f32, f32, f32); 4]; 6] = [
        [
            (-1.0, 1.0, -1.0),
            (-1.0, 1.0, 1.0),
            (1.0, 1.0, 1.0),
            (1.0, 1.0, -1.0),
        ],
        [
            (-1.0, -1.0, -1.0),
            (1.0, -1.0, -1.0),
            (1.0, -1.0, 1.0),
            (-1.0, -1.0, 1.0),
        ],
        [
            (-1.0, -1.0, 1.0),
            (1.0, -1.0, 1.0),
            (1.0, 1.0, 1.0),
            (-1.0, 1.0, 1.0),
        ],
        [
            (1.0, -1.0, -1.0),
            (-1.0, -1.0, -1.0),
            (-1.0, 1.0, -1.0),
            (1.0, 1.0, -1.0),
        ],
        [
            (-1.0, -1.0, -1.0),
            (-1.0, -1.0, 1.0),
            (-1.0, 1.0, 1.0),
            (-1.0, 1.0, -1.0),
        ],
        [
            (1.0, -1.0, 1.0),
            (1.0, -1.0, -1.0),
            (1.0, 1.0, -1.0),
            (1.0, 1.0, 1.0),
        ],
    ];
    let uvs = [[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]];

    for face in &faces {
        let points = [
            corner(face[0].0, face[0].1, face[0].2),
            corner(face[1].0, face[1].1, face[1].2),
            corner(face[2].0, face[2].1, face[2].2),
            corner(face[3].0, face[3].1, face[3].2),
        ];
        let colors = [color; 4];
        add_quad(
            vertices,
            [
                (points[0], colors[0], uvs[0]),
                (points[1], colors[1], uvs[1]),
                (points[2], colors[2], uvs[2]),
                (points[3], colors[3], uvs[3]),
            ],
        );
    }
}

/// Wall face shading multipliers, shared by the wall builder and by decals so
/// a decal printed on a wall is shaded like the wall around it. Faces are the
/// ones the `WallDef::faces` names select: north/east are the low/high
/// thickness faces of an X/Z wall.
const WALL_FACE_NORTH_MULT: f32 = 1.00;
const WALL_FACE_SOUTH_MULT: f32 = 0.88;
const WALL_FACE_WEST_MULT: f32 = 0.84;
const WALL_FACE_EAST_MULT: f32 = 0.94;

/// Ceiling surfaces carry this tint so a ceiling panel is dimmer than the
/// fixture it hangs from. Decals on a ceiling use it too, for the same reason.
const CEILING_TINT: [f32; 3] = [0.72, 0.72, 0.70];

/// Per-decal shading tint: the surface family's face shade, so a decal sits in
/// the same light as the surface it is printed on.
#[must_use]
pub const fn decal_surface_tint(surface: crate::engine::level::DecalSurface) -> [f32; 3] {
    use crate::engine::level::DecalSurface;
    let mult = match surface {
        DecalSurface::Floor => 1.0,
        DecalSurface::Ceiling => return CEILING_TINT,
        DecalSurface::WallNorth => WALL_FACE_NORTH_MULT,
        DecalSurface::WallSouth => WALL_FACE_SOUTH_MULT,
        DecalSurface::WallWest => WALL_FACE_WEST_MULT,
        DecalSurface::WallEast => WALL_FACE_EAST_MULT,
    };
    [mult, mult, mult]
}

/// Emits one decal as a lit quad carrying the shared decal sheet.
///
/// The prepared receiver supplies the corners before presentation bias.
///
/// 1. Its vertical placement follows the *actual* floor or ceiling under it, so
///    a decal in an elevated room or a recessed region stays on the surface
///    instead of being left behind at the authored world Y. Wall decals keep
///    their authored height, since a wall is not a horizontal surface.
/// 2. It is displaced [`DECAL_SURFACE_OFFSET_M`] along the surface normal — the
///    geometry half of the decal depth solution documented on
///    [`DECAL_POLYGON_OFFSET`] — so it can never occupy exactly the same depth
///    plane as its parent surface. The displacement is tiny and perpendicular
///    to the surface, so the marking still reads as printed/painted on it.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam vector math is float-only and cannot cause integer overflow or panic"
)] // glam vector math is float-only and cannot overflow or panic
fn add_decal_quad(
    vertices: &mut Vec<Vertex>,
    decal: &crate::engine::level::DecalDef,
    surfaces: &LevelSurfaces<'_>,
    uv: [[f32; 2]; 4],
) {
    let Some(mut points) = surfaces.decal_receiver(decal) else {
        return;
    };
    let normal = glam::Vec3::from(decal.surface.normal());
    // The single place a decal acquires its depth separation: offset along the
    // surface normal, after the horizontal snap above so the lift is measured
    // from the surface the decal actually lies on.
    for point in &mut points {
        let lifted = glam::Vec3::from(*point) + normal * DECAL_SURFACE_OFFSET_M;
        *point = lifted.to_array();
    }
    let tint = decal_surface_tint(decal.surface);
    let colors = [tint; 4];
    let first = vertices.len();
    add_quad(
        vertices,
        [
            (points[0], colors[0], uv[0]),
            (points[1], colors[1], uv[1]),
            (points[2], colors[2], uv[2]),
            (points[3], colors[3], uv[3]),
        ],
    );
    for vertex in vertices.get_mut(first..).into_iter().flatten() {
        vertex.color[3] *= decal.opacity;
    }
}

/// True when a cell is still uncovered, so a growing rectangle can never
/// re-emit an earlier one. Out-of-range cells count as covered.
fn cell_is_covered(covered: &[bool], cells_x: usize, ix: usize, iz: usize) -> bool {
    covered
        .get(iz.saturating_mul(cells_x).saturating_add(ix))
        .copied()
        .unwrap_or(true)
}

/// True when every cell of the inclusive `ix0..=ix1` x `iz0..=iz1` rectangle is
/// still uncovered.
fn region_free(
    covered: &[bool],
    cells_x: usize,
    ix0: usize,
    ix1: usize,
    iz0: usize,
    iz1: usize,
) -> bool {
    covered
        .chunks(cells_x)
        .skip(iz0)
        .take(iz1.saturating_sub(iz0).saturating_add(1))
        .all(|row| {
            row.iter()
                .skip(ix0)
                .take(ix1.saturating_sub(ix0).saturating_add(1))
                .all(|cell| !cell)
        })
}

/// True when a room can be tessellated without producing invalid geometry.
///
/// Malformed rooms (non-finite or non-positive dimensions) are skipped rather
/// than allowed to poison the vertex buffer with NaN positions; the loader
/// rejects them long before this point.
fn room_is_tessellatable(room: &crate::engine::level::RoomDef) -> bool {
    room.x.is_finite()
        && room.z.is_finite()
        && room.height.is_finite()
        && room.width > 0.0
        && room.depth > 0.0
}

/// Preserve material colour differences across trimmed wall runs.
const TINT_MERGE_EPS: f32 = 1.0 / 512.0;

/// Height tolerance within which a merged surface counts as planar, in metres.
const HEIGHT_MERGE_EPS: f32 = 1e-4;

/// True when the surface heights over a grid rectangle are coplanar, so a
/// merged quad cannot fold across a slope or a ridge.
///
/// The check compares every corner of the rectangle with the bilinear
/// interpolation of three of them, which is exact for the piecewise-linear
/// surfaces the builder emits (flat planes and gable slopes).
fn grid_rect_is_planar(
    xs: &[f32],
    zs: &[f32],
    y_at: &impl Fn(f32, f32) -> f32,
    ix0: usize,
    ix1: usize,
    iz0: usize,
    iz1: usize,
) -> bool {
    let (Some(&x0), Some(&x1)) = (xs.get(ix0), xs.get(ix1.saturating_add(1))) else {
        return false;
    };
    let (Some(&z0), Some(&z1)) = (zs.get(iz0), zs.get(iz1.saturating_add(1))) else {
        return false;
    };
    let (span_x, span_z) = (x1 - x0, z1 - z0);
    if span_x <= 0.0 || span_z <= 0.0 {
        return false;
    }
    let (y00, y10, y01) = (y_at(x0, z0), y_at(x1, z0), y_at(x0, z1));
    let (Some(columns), Some(rows)) = (
        xs.get(ix0..=ix1.saturating_add(1)),
        zs.get(iz0..=iz1.saturating_add(1)),
    ) else {
        return false;
    };
    for z in rows {
        for x in columns {
            let expected = y00 + (y10 - y00) * (x - x0) / span_x + (y01 - y00) * (z - z0) / span_z;
            if (y_at(*x, *z) - expected).abs() > HEIGHT_MERGE_EPS {
                return false;
            }
        }
    }
    true
}

/// One material region of a floor, ramp or ceiling.
struct SurfaceGrid<'a, Y: Fn(f32, f32) -> f32> {
    tint: [f32; 3],
    /// World Y of the surface at a grid corner. A flat floor returns a
    /// constant; a ceiling built on a gable profile returns the profile height,
    /// so the mesh conforms to the same function lighting and collision use.
    y_at: Y,
    /// Ceilings run the opposite winding to floors so they face down.
    ceiling: bool,
    /// `Some((label, cell_labels))` emits only the cells carrying that label and
    /// never merges across a label boundary, which is what gives a floor patch
    /// or floor region its exact rectangular edge. `None` emits every cell.
    region: Option<(u32, &'a [u32])>,
}

/// The merge state of one floor/ceiling grid pass.
///
/// Holds the grid, its corner colours and the covered-cell lattice so the
/// greedy rectangle builder reads as one small method instead of a wall of
/// loop conditions inside the emitter.
struct GridMerger<'a, Y: Fn(f32, f32) -> f32> {
    xs: &'a [f32],
    zs: &'a [f32],
    /// Cells already emitted, or outside the selected region.
    covered: Vec<bool>,
    cells_x: usize,
    cells_z: usize,
    y_at: &'a Y,
}

impl<'a, Y: Fn(f32, f32) -> f32> GridMerger<'a, Y> {
    /// Creates the merge state, marking every cell outside `region` covered so
    /// a growing rectangle stops at the label boundary.
    fn new(xs: &'a [f32], zs: &'a [f32], region: Option<(u32, &[u32])>, y_at: &'a Y) -> Self {
        let cells_x = xs.len().saturating_sub(1);
        let cells_z = zs.len().saturating_sub(1);
        let mut covered = vec![false; cells_x.saturating_mul(cells_z)];
        if let Some((label, labels)) = region {
            for (index, cell) in covered.iter_mut().enumerate() {
                *cell = labels.get(index).copied() != Some(label);
            }
        }
        Self {
            xs,
            zs,
            covered,
            cells_x,
            cells_z,
            y_at,
        }
    }

    /// Grows the largest rectangle starting at `(ix, iz)`, marks its cells
    /// covered and returns its inclusive `(ix, ix1, iz, iz1)` bounds.
    /// Stop at region boundaries or changes in slope.
    fn grow(&mut self, ix: usize, iz: usize) -> Option<(usize, usize, usize, usize)> {
        if cell_is_covered(&self.covered, self.cells_x, ix, iz) {
            return None;
        }
        let mut ix1 = ix;
        while ix1.saturating_add(1) < self.cells_x
            && region_free(
                &self.covered,
                self.cells_x,
                ix,
                ix1.saturating_add(1),
                iz,
                iz,
            )
            && grid_rect_is_planar(
                self.xs,
                self.zs,
                self.y_at,
                ix,
                ix1.saturating_add(1),
                iz,
                iz,
            )
        {
            ix1 = ix1.saturating_add(1);
        }
        let mut iz1 = iz;
        while iz1.saturating_add(1) < self.cells_z
            && region_free(
                &self.covered,
                self.cells_x,
                ix,
                ix1,
                iz,
                iz1.saturating_add(1),
            )
            && grid_rect_is_planar(
                self.xs,
                self.zs,
                self.y_at,
                ix,
                ix1,
                iz,
                iz1.saturating_add(1),
            )
        {
            iz1 = iz1.saturating_add(1);
        }
        for z in iz..=iz1 {
            for x in ix..=ix1 {
                if let Some(cell) = self
                    .covered
                    .get_mut(z.saturating_mul(self.cells_x).saturating_add(x))
                {
                    *cell = true;
                }
            }
        }
        Some((ix, ix1, iz, iz1))
    }
}

/// Merge coplanar cells without spanning holes or material boundaries.
fn emit_surface_grid(
    vertices: &mut Vec<Vertex>,
    xs: &[f32],
    zs: &[f32],
    surface: SurfaceGrid<'_, impl Fn(f32, f32) -> f32>,
    uv: impl Fn(f32, f32) -> [f32; 2],
    contacts: Option<&contact::Contacts>,
) {
    let SurfaceGrid {
        tint,
        y_at,
        ceiling,
        region,
    } = surface;
    let cells_x = xs.len().saturating_sub(1);
    let cells_z = zs.len().saturating_sub(1);
    if cells_x == 0 || cells_z == 0 {
        return;
    }
    let mut merger = GridMerger::new(xs, zs, region, &y_at);

    for iz in 0..cells_z {
        for ix in 0..cells_x {
            let Some((ix1, iz1)) = merger.grow(ix, iz).map(|(_, ix1, _, iz1)| (ix1, iz1)) else {
                continue;
            };
            let (Some(&ax), Some(&bx)) = (xs.get(ix), xs.get(ix1.saturating_add(1))) else {
                continue;
            };
            let (Some(&az), Some(&bz)) = (zs.get(iz), zs.get(iz1.saturating_add(1))) else {
                continue;
            };
            let xz = if ceiling {
                [[ax, az], [bx, az], [bx, bz], [ax, bz]]
            } else {
                [[ax, bz], [bx, bz], [bx, az], [ax, az]]
            };
            let first = vertices.len();
            add_quad(
                vertices,
                xz.map(|[x, z]| ([x, y_at(x, z), z], tint, uv(x, z))),
            );
            if let Some(index) = contacts {
                let kind = if ceiling {
                    PatchKind::Ceiling
                } else {
                    PatchKind::Floor
                };
                contact::clip_quad(index, vertices, first, kind, None);
            }
        }
    }
}

/// True when `(x, z)` lies inside a floor patch's rectangle.
fn patch_contains(patch: &FloorPatchDef, x: f32, z: f32) -> bool {
    let x0 = patch.x.min(patch.x + patch.width);
    let x1 = patch.x.max(patch.x + patch.width);
    let z0 = patch.z.min(patch.z + patch.depth);
    let z1 = patch.z.max(patch.z + patch.depth);
    x >= x0 && x <= x1 && z >= z0 && z <= z1
}

/// One resolved floor surface of a room: the vertical offset of its cells from
/// the room floor and the material key they draw with.
#[derive(Clone, Copy, PartialEq)]
struct FloorSurface {
    offset: f32,
    key: SurfaceKey,
}

struct FloorPlates<'a> {
    upper: &'a [crate::engine::escalator::Lane],
    lower: &'a [crate::engine::escalator::Lane],
    room: &'a RoomDef,
}

/// Resolves every floor grid cell of a room to its surface (height offset and
/// material), returning the distinct surfaces and one label per cell.
///
/// Later floor patches win over earlier ones, and both sit on top of the room's
/// own floor material. The height comes from the shared grid the collision rims
/// and the walkable surface are built from, so a cell's label can never disagree
/// with the height the player stands at.
fn floor_surfaces(
    grid: &RoomFloorGrid,
    surfaces_at: &LevelSurfaces<'_>,
    base_key: SurfaceKey,
    patches: &[&FloorPatchDef],
    materials: &MaterialLookup<'_>,
    plates: &FloorPlates<'_>,
) -> (Vec<FloorSurface>, Vec<u32>) {
    let (cells_x, cells_z) = (grid.cells_x(), grid.cells_z());
    let mut surfaces: Vec<FloorSurface> = Vec::new();
    let mut labels = vec![u32::MAX; cells_x.saturating_mul(cells_z)];
    for iz in 0..cells_z {
        let (Some(&z0), Some(&z1)) = (grid.zs.get(iz), grid.zs.get(iz.saturating_add(1))) else {
            continue;
        };
        let z = f32::midpoint(z0, z1);
        for ix in 0..cells_x {
            let (Some(&x0), Some(&x1)) = (grid.xs.get(ix), grid.xs.get(ix.saturating_add(1)))
            else {
                continue;
            };
            let x = f32::midpoint(x0, x1);
            // The flight supplies the exposed top. Its independent
            // structural patch still supplies the underside and backing.
            let offset = grid.offset_at(ix, iz);
            let cell = crate::engine::level::FloorRect::new((x0, x1, z0, z1));
            if surfaces_at.ramp_in_cell(cell).is_some()
                || surfaces_at.stair_in_cell(plates.room, cell).is_some()
                || plates
                    .upper
                    .iter()
                    .any(|lane| lane.covers_upper_plate(x, z))
                || plates.lower.iter().any(|lane| {
                    lane.covers_lower_fixture((x0, x1, z0, z1), plates.room.floor_y + offset)
                })
            {
                continue;
            }
            // Material precedence: the region's own material, then the latest
            // floor patch, then the room's floor material. Each carrier's own
            // shine override travels with it.
            let key = surfaces_at
                .region_in_cell((x0, x1, z0, z1))
                .and_then(crate::engine::level::FloorRegionDef::floor_ref)
                .map_or_else(
                    || {
                        patches
                            .iter()
                            .rev()
                            .find(|patch| patch_contains(patch, x, z))
                            .map_or(base_key, |patch| {
                                materials.key(MaterialSlot::Floor, patch.material_ref())
                            })
                    },
                    |material| materials.key(MaterialSlot::Floor, material),
                );
            let resolved = FloorSurface { offset, key };
            let label = surfaces
                .iter()
                .position(|existing| *existing == resolved)
                .map_or_else(
                    || {
                        let index = surfaces.len();
                        surfaces.push(resolved);
                        u32::try_from(index).unwrap_or(u32::MAX)
                    },
                    |index| u32::try_from(index).unwrap_or(u32::MAX),
                );
            if let Some(value) = labels.get_mut(iz.saturating_mul(cells_x).saturating_add(ix)) {
                *value = label;
            }
        }
    }
    (surfaces, labels)
}

/// Corners of a vertical transition face, wound so the quad's normal points
/// toward the lower floor (out of the higher floor's volume).
const fn skirt_points(
    axis: WallAxis,
    positive: bool,
    at: f32,
    span: (f32, f32),
    low: f32,
    high: f32,
) -> [[f32; 3]; 4] {
    let (s0, s1) = span;
    match (axis, positive) {
        (WallAxis::X, false) => [[at, low, s0], [at, low, s1], [at, high, s1], [at, high, s0]],
        (WallAxis::X, true) => [[at, low, s1], [at, low, s0], [at, high, s0], [at, high, s1]],
        (WallAxis::Z, false) => [[s1, low, at], [s0, low, at], [s0, high, at], [s1, high, at]],
        (WallAxis::Z, true) => [[s0, low, at], [s1, low, at], [s1, high, at], [s0, high, at]],
    }
}

/// One vertical transition face to emit: its side, position, length span,
/// vertical extent and material.
#[derive(Clone, Copy)]
struct SkirtFace {
    axis: WallAxis,
    positive: bool,
    at: f32,
    span: (f32, f32),
    low: f32,
    high: f32,
    key: SurfaceKey,
}

/// Corner shades of a transition face: the low corners take the darker shade
/// and the high corners the brighter one, in the same order the wall emitter
/// shades sills and headers.
fn skirt_corner_shades(tint: [f32; 3], mult: f32) -> [[f32; 3]; 4] {
    let shade_of = |grad: f32| {
        [
            (tint[0] * mult * grad).min(1.0),
            (tint[1] * mult * grad).min(1.0),
            (tint[2] * mult * grad).min(1.0),
        ]
    };
    let bottom_shade = shade_of(0.92);
    let top_shade = shade_of(1.05);
    [bottom_shade, bottom_shade, top_shade, top_shade]
}

/// Emits one vertical transition between floor regions.
fn emit_skirt_face(
    buckets: &mut crate::engine::spatial::SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
    materials: &MaterialLookup<'_>,
    face: SkirtFace,
) {
    let SkirtFace {
        axis,
        positive,
        at,
        span,
        low,
        high,
        key,
    } = face;
    if high - low <= HEIGHT_MERGE_EPS {
        return;
    }
    let mult = match (axis, positive) {
        (WallAxis::Z, false) => WALL_FACE_NORTH_MULT,
        (WallAxis::Z, true) => WALL_FACE_SOUTH_MULT,
        (WallAxis::X, false) => WALL_FACE_WEST_MULT,
        (WallAxis::X, true) => WALL_FACE_EAST_MULT,
    };
    let colors = skirt_corner_shades(materials.tint(key), mult);
    let points = skirt_points(axis, positive, at, span, low, high);
    let uv = |point: [f32; 3]| match axis {
        WallAxis::X => materials.uv(key, point[2], high - point[1]),
        WallAxis::Z => materials.uv(key, point[0], high - point[1]),
    };
    scratch.clear();
    add_quad(
        scratch,
        [
            (points[0], colors[0], uv(points[0])),
            (points[1], colors[1], uv(points[1])),
            (points[2], colors[2], uv(points[2])),
            (points[3], colors[3], uv(points[3])),
        ],
    );
    buckets.add_quads(key, scratch);
}

/// Emits the vertical transition faces around a room's floor regions.
///
/// Every grid edge whose two sides stand at different heights gets a real quad
/// spanning the difference, and a region cell at the room's boundary is closed
/// against the room's own floor plane, so a depression is never an open hole
/// into the void. The face carries the region's `edge_material` when authored,
/// otherwise the room's wall material, so transition surfaces always have a
/// deterministic texture.
fn emit_floor_skirts(
    buckets: &mut crate::engine::spatial::SpatialBuckets<SurfaceKey>,
    room: &RoomDef,
    grid: &RoomFloorGrid,
    context: &geometry::EmitContext<'_, '_>,
    belts: &[crate::engine::escalator::Lane],
) {
    let mut faces = floor_skirt_faces(room, grid, context);
    // The actual tread and landing plate close this break. Retain the deck
    // skirt on both flanks, but not across the moving lane itself.
    faces.retain(|face| {
        let (x, z) = match face.axis {
            WallAxis::X => (face.at, f32::midpoint(face.span.0, face.span.1)),
            WallAxis::Z => (f32::midpoint(face.span.0, face.span.1), face.at),
        };
        !belts.iter().any(|lane| lane.covers_crest_face(x, z))
    });
    let mut scratch = Vec::new();
    for face in merge_skirt_faces(faces) {
        emit_skirt_face(buckets, &mut scratch, context.materials, face);
    }
}

/// Interior pairs and adjoining room pairs use the same negative-to-positive
/// order. A shared boundary is visited from its negative side only. A true
/// outer edge returns to this room's own plane in either orientation.
fn floor_skirt_faces(
    room: &RoomDef,
    grid: &RoomFloorGrid,
    context: &geometry::EmitContext<'_, '_>,
) -> Vec<SkirtFace> {
    let mut faces = Vec::new();
    if context.level.floor_regions.is_empty() {
        return faces;
    }
    for (axis, planes, lines) in [
        (WallAxis::X, &grid.xs, &grid.zs),
        (WallAxis::Z, &grid.zs, &grid.xs),
    ] {
        let (Some(&start), Some(&end)) = (lines.first(), lines.last()) else {
            continue;
        };
        let along = match axis {
            WallAxis::X => WallAxis::Z,
            WallAxis::Z => WallAxis::X,
        };
        for (index, &at) in planes.iter().enumerate() {
            let first = index == 0;
            let last = index.saturating_add(1) == planes.len();
            let plane = FloorEdge {
                along,
                at,
                span: (start, end),
            };
            // A region in the *other* room need not cross this room's
            // interior, so its endpoints can be absent from this grid.
            let mut boundary;
            let cuts = if first || last {
                boundary = context.surfaces.edge_cuts(plane);
                boundary.extend_from_slice(lines);
                boundary.sort_by(f32::total_cmp);
                boundary.dedup();
                &boundary
            } else {
                lines
            };
            for &span in cuts.array_windows::<2>() {
                let edge = FloorEdge {
                    span: span.into(),
                    ..plane
                };
                if first && context.surfaces.edge_has_room(edge, room.floor_y, false) {
                    continue;
                }
                let has_right = !last || context.surfaces.edge_has_room(edge, room.floor_y, true);
                let owns = |bounds, positive| edge.contact(bounds, positive).is_some();
                let flight = |side| {
                    context.level.ramps.iter().any(|r| owns(r.bounds(), side))
                        || context.level.stairs.iter().any(|s| {
                            owns(s.bounds(), side)
                                && context.surfaces.stair_room(s).is_some_and(|(_, owner)| {
                                    (owner.floor_y - room.floor_y).abs()
                                        <= crate::engine::level::STAIR_CONTACT_EPS_M
                                })
                        })
                };
                if (!first && flight(false)) || (has_right && flight(true)) {
                    continue;
                }
                let region = |side| {
                    context
                        .level
                        .floor_regions
                        .iter()
                        .rev()
                        .find(|r| owns(r.bounds(), side))
                };
                let left = if first { None } else { region(false) };
                let right = if has_right { region(true) } else { None };
                let low_side =
                    room.floor_y + left.map_or(0.0, crate::engine::level::FloorRegionDef::offset);
                let high_side =
                    room.floor_y + right.map_or(0.0, crate::engine::level::FloorRegionDef::offset);
                if (low_side - high_side).abs() <= HEIGHT_MERGE_EPS {
                    continue;
                }
                let material = right
                    .or(left)
                    .and_then(crate::engine::level::FloorRegionDef::edge_ref)
                    .unwrap_or_else(|| context.level.defaults.wall_ref());
                faces.push(SkirtFace {
                    axis,
                    at,
                    span: edge.span,
                    positive: low_side > high_side,
                    low: low_side.min(high_side),
                    high: low_side.max(high_side),
                    key: context.materials.key(MaterialSlot::Wall, material),
                });
            }
        }
    }
    faces
}

/// Coalesce only coplanar faces with identical heights, orientation,
/// room and material. Gaps, steps, corners and holes stay split.
fn merge_skirt_faces(mut faces: Vec<SkirtFace>) -> Vec<SkirtFace> {
    faces.sort_by(|a, b| {
        u8::from(a.axis == WallAxis::Z)
            .cmp(&u8::from(b.axis == WallAxis::Z))
            .then_with(|| a.positive.cmp(&b.positive))
            .then_with(|| a.at.total_cmp(&b.at))
            .then_with(|| a.low.total_cmp(&b.low))
            .then_with(|| a.high.total_cmp(&b.high))
            .then_with(|| a.key.cmp(&b.key))
            .then_with(|| a.span.0.total_cmp(&b.span.0))
    });
    let mut merged: Vec<SkirtFace> = Vec::with_capacity(faces.len());
    for face in faces {
        if let Some(last) = merged.last_mut()
            && last.axis == face.axis
            && last.positive == face.positive
            && last.at.to_bits() == face.at.to_bits()
            && last.low.to_bits() == face.low.to_bits()
            && last.high.to_bits() == face.high.to_bits()
            && last.key == face.key
            && last.span.1.total_cmp(&face.span.0).is_eq()
        {
            last.span.1 = face.span.1;
        } else {
            merged.push(face);
        }
    }
    merged
}

/// Flushes the quads appended to `scratch` since `cursor` into `key`'s bucket.
///
/// Walls write their length faces, sills, headers and reveals into one scratch
/// buffer; flushing the run a face produced is what lets each face carry its own
/// material while the emitters stay unchanged. Whole quads only, as everywhere
/// else in the builder.
fn flush_wall_run(
    buckets: &mut crate::engine::spatial::SpatialBuckets<SurfaceKey>,
    scratch: &[Vertex],
    cursor: &mut usize,
    key: SurfaceKey,
) {
    if *cursor >= scratch.len() {
        return;
    }
    buckets.add_quads(key, scratch.get(*cursor..).unwrap_or_default());
    *cursor = scratch.len();
}

#[cfg(test)]
#[path = "../../tests/compiled_sections.rs"]
mod compiled_sections_tests;
#[cfg(test)]
#[path = "../../tests/round_architecture.rs"]
mod round_architecture;
