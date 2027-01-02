//! The static level mesh emitter.
//!
//! Floors, ceilings, recess skirts, walls, fixtures and decals are written into
//! a scratch buffer per material run and split into spatial batches on the way
//! into the mesh, so the emitting code itself is free of grid awareness.

mod architecture;
mod contact;
pub(in crate::engine::render) mod decals;
mod fixtures;
mod floors;
mod segment;
mod structure;
mod walls;
pub(in crate::engine::render) mod water;

use super::{
    LevelMesh, MATERIAL_NONE, MaterialIndex, MaterialSlot, SMOOTH_NORMAL, SurfaceKey, SurfaceKind,
    SurfaceShine, Vertex, count_to_f32, finish_indexed_mesh, spatial_cell_grid,
};
use crate::engine::level::{LevelDef, LevelSurfaces, MaterialRef, PropDef, WallAxis};
use crate::engine::lighting::FixturePlacement;
use crate::engine::materials::{MaterialTable, ResolvedMaterial};
use crate::engine::spatial::SpatialBuckets;

pub use contact::subtract_rectangles;

/// The immutable inputs every emitter stage of one level build shares.
#[derive(Clone, Copy)]
struct EmitContext<'a, 's> {
    level: &'a LevelDef,
    contacts: &'s contact::Contacts,
    trim_owner: Option<usize>,
    surfaces: &'s LevelSurfaces<'a>,
    placement: &'a FixturePlacement,
    materials: &'a MaterialLookup<'a>,
    /// Every authored wall's solid volume, so a wall face an abutting wall
    /// already covers is never emitted underneath it.
    coverages: &'s [WallCoverage],
}

pub(super) fn build_level_geometry_mesh(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    fallback_props: &[&PropDef],
    placement: &FixturePlacement,
    materials: &MaterialTable,
) -> LevelMesh {
    build_level_geometry_mesh_with_fixture_models(
        level,
        catalog,
        fallback_props,
        placement,
        materials,
        &[],
    )
}

pub(super) fn build_level_geometry_mesh_with_fixture_models(
    level: &LevelDef,
    catalog: &crate::engine::loader::PropCatalog,
    fallback_props: &[&PropDef],
    placement: &FixturePlacement,
    materials: &MaterialTable,
    fixture_controls: &[u32],
) -> LevelMesh {
    let surfaces = LevelSurfaces::new(level);
    let lookup = MaterialLookup::new(materials);
    let walls = walls::wall_layout(level, &surfaces, &lookup);
    let contacts = contact::Contacts::new(level, &surfaces, &walls.coverages);
    let context = EmitContext {
        level,
        contacts: &contacts,
        trim_owner: None,
        surfaces: &surfaces,
        placement,
        materials: &lookup,
        coverages: &walls.coverages,
    };
    // Emitters still write whole quads into one scratch buffer; the bucket
    // builder splits each run by spatial cell on the way into the mesh. That
    // keeps the emitting code free of any grid awareness.
    let mut scratch: Vec<Vertex> = Vec::new();
    let grid = spatial_cell_grid(level);
    let mut buckets = SpatialBuckets::<SurfaceKey>::with_grid(grid);
    let mut water = SpatialBuckets::with_grid(grid);

    // Buckets determine draw order. Build the walls before ceilings so their
    // final, clipped top edges participate in ceiling triangulation.
    floors::emit_floors(&context, &mut buckets, &mut scratch, surfaces.rooms());
    structure::emit(&context, &mut buckets, &mut scratch);
    // A water draw can bind only one plane. Keep the plane separate from
    // dry geometry even if a deck uses the very same floor material.
    water::emit_water(&context, &mut water, &mut scratch);
    let tops = walls::emit_walls(&context, &walls, &mut buckets, &mut scratch);
    floors::emit_ceilings(
        &context,
        &mut buckets,
        &mut scratch,
        surfaces.rooms(),
        &tops,
    );
    architecture::emit_architecture(&context, &mut buckets, &mut scratch);
    walls::emit_glass_panes(&context, &mut buckets, &mut scratch);
    fixtures::emit_fixtures(&context, &mut buckets, &mut scratch, fixture_controls);
    emit_prop_fallbacks(
        &context,
        catalog,
        fallback_props,
        &mut buckets,
        &mut scratch,
    );
    decals::emit_decals(&context, catalog, &mut buckets, &mut scratch);

    finish_indexed_mesh(buckets, water)
}

/// Placeholder boxes for every prop whose real model is unavailable
/// (unknown catalogue entry, missing file, malformed GLB).
///
/// Real prop geometry is added by `build_level_geometry_with_assets`, which
/// batches instances per model and draws them with their own texture.
fn emit_prop_fallbacks(
    context: &EmitContext<'_, '_>,
    catalog: &crate::engine::loader::PropCatalog,
    fallback_props: &[&PropDef],
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for prop in fallback_props {
        if prop.shadow_only {
            continue;
        }
        let entry = catalog.get(&prop.model);
        let size = prop.resolved_size(entry.size);
        if !prop.x.is_finite()
            || !prop.y.is_finite()
            || !prop.z.is_finite()
            || !prop.rotation_degrees.is_finite()
            || !prop.pitch_degrees.is_finite()
            || !prop.roll_degrees.is_finite()
            || !prop.scale.is_finite()
            || !size.iter().all(|v| v.is_finite() && *v > 0.0)
            || !entry.color.iter().all(|c| c.is_finite())
        {
            continue;
        }
        scratch.clear();
        let base_y = context.surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0);
        add_prop_box(scratch, prop, size, entry.color, base_y);
        // Whole run, not per quad: a placeholder box straddling a cell boundary
        // must stay one draw range, like the real prop geometry it stands in for.
        buckets.add_run(
            SurfaceKey::bare(SurfaceKind::PropFallback).with_occlusion(prop.occludes),
            scratch,
        );
    }
}

/// A wall face's albedo: its material's tint, scaled by the directional face
/// multiplier and the bottom/top gradient. Nothing here knows a material id:
/// the tint comes from the resolved table.
fn scaled_wall_color(
    materials: &MaterialLookup<'_>,
    key: SurfaceKey,
    mult: f32,
    grad: f32,
) -> [f32; 3] {
    let tint = materials.tint(key);
    [
        (tint[0] * mult * grad).min(1.0),
        (tint[1] * mult * grad).min(1.0),
        (tint[2] * mult * grad).min(1.0),
    ]
}

/// Resolves level material ids into surface keys and render parameters.
///
/// The geometry builder only ever asks this for a slot (from the geometry it is
/// emitting) and a material id (from the level), so an id never decides which
/// surface family it draws on and the renderer contains no list of known
/// materials.
struct MaterialLookup<'a> {
    table: &'a MaterialTable,
}

impl<'a> MaterialLookup<'a> {
    const fn new(table: &'a MaterialTable) -> Self {
        Self { table }
    }

    /// The surface key for one slot and material reference.
    ///
    /// The reference's optional shine override becomes the key's quantised
    /// [`SurfaceShine`], so two surfaces that share a material but not a shine
    /// value batch separately and draw with their own glossiness.
    fn key(&self, slot: MaterialSlot, material: MaterialRef<'_>) -> SurfaceKey {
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

/// Tolerance for treating two walls as occupying the same plane, in metres.
///
/// It is the same 1 mm tolerance the floor cut lines and wall cross-section
/// merging already use, so a wall that is "the same wall" to those steps is
/// also the same wall here.
const WALL_COINCIDENCE_EPS: f32 = 1e-3;

/// Exact rectangles only. Contact prisms handle the remaining slopes.
#[derive(Debug)]
struct WallCoverage {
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

/// Height tolerance within which a merged surface counts as planar, in metres.
const HEIGHT_MERGE_EPS: f32 = 1e-4;

/// Directional shade multiplier applied to the top of a wall face.
const WALL_TOP_GRADIENT: f32 = 1.05;
/// Directional shade multiplier applied to the bottom of a wall face.
const WALL_BOTTOM_GRADIENT: f32 = 0.92;
