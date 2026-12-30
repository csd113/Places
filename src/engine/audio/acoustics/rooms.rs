//! Install-time estimates from physical floor cells and exposed surfaces.

use super::{
    AcousticMaterial, AcousticScene, AssetCatalog, LevelDef, LevelSurfaces, MusicId, Node,
    RoomAmbience, RoomResponse, Vec3, WallAabb, WallAxis, build_node, visit, wall_room_area,
};
use crate::engine::level::{
    CeilingProfileDef, OpeningFacet, PROP_FALLBACK_SIZE, PhysicalPatch, RoomDef, SegmentSlice,
    WallDef, WallFrame, WallSlice, WaterVolumeDef, ceiling_y_for_volume, construction::TunnelDef,
};

#[derive(Clone, Copy)]
pub(super) struct Cell {
    pub(super) owner: usize,
    pub(super) bounds: WallAabb,
    plane: Vec3,
}

impl Cell {
    pub(super) fn new(
        owner: usize,
        room: &RoomDef,
        patch: &PhysicalPatch,
        sx: f32,
        sz: f32,
    ) -> Self {
        let [a, b, c, d] = patch.corners;
        let floor = a.y.min(b.y).min(c.y).min(d.y);
        let top = room.ridge_y().unwrap_or_else(|| room.eave_y());
        Self {
            owner,
            bounds: WallAabb::with_y(a.x, floor, a.z, c.x - a.x, top - floor, c.z - a.z),
            plane: Vec3::new(sx, sx.mul_add(-a.x, sz.mul_add(-a.z, a.y)), sz),
        }
    }

    const fn height(&self, x: f32, z: f32) -> f32 {
        self.plane
            .x
            .mul_add(x, self.plane.z.mul_add(z, self.plane.y))
    }

    pub(super) fn support(&self, p: Vec3, rooms: &[Room]) -> Option<f32> {
        let b = self.bounds;
        if p.x < b.min_x || p.x > b.max_x || p.z < b.min_z || p.z > b.max_z {
            return None;
        }
        let y = self.height(p.x, p.z);
        (p.y >= y - 0.02 && p.y <= rooms.get(self.owner)?.ceiling_at(p) + 0.02).then_some(y)
    }
}

struct Surface<'a> {
    volume: &'a WaterVolumeDef,
    bounds: WallAabb,
    material: AcousticMaterial,
}

/// Only needed while computing exposed area. The highest free surface replaces
/// the submerged floor even when several authored water volumes overlap.
pub(super) struct Water<'a> {
    surfaces: Vec<Surface<'a>>,
    nodes: Vec<Node>,
}

impl<'a> Water<'a> {
    pub(super) fn new(level: &'a LevelDef, playback: bool) -> Self {
        let mut surfaces: Vec<_> = level
            .water
            .iter()
            .filter(|_| playback)
            .map(|volume| {
                let (x0, x1, z0, z1) = volume.bounds();
                let material = level
                    .acoustic_materials
                    .iter()
                    .find(|entry| entry.material == volume.material_id())
                    .map_or(
                        AcousticMaterial {
                            absorption: [0.01, 0.02, 0.03],
                            transmission: 0.2,
                        },
                        super::AcousticMaterialDef::properties,
                    );
                Surface {
                    volume,
                    bounds: WallAabb::with_y(x0, volume.surface_y, z0, x1 - x0, 0.0, z1 - z0),
                    material,
                }
            })
            .collect();
        let mut nodes = Vec::new();
        if !surfaces.is_empty() {
            let _root = build_node(&mut nodes, &mut surfaces, 0, |s| s.bounds);
        }
        Self { surfaces, nodes }
    }

    fn at(&self, x: f32, z: f32, floor: f32, top: f32) -> Option<(f32, AcousticMaterial)> {
        let mut result = None;
        let mut height = floor;
        let complete = visit(
            &self.nodes,
            &self.surfaces,
            |b| {
                x >= b.min_x
                    && x <= b.max_x
                    && z >= b.min_z
                    && z <= b.max_z
                    && b.min_y <= top
                    && b.max_y > floor
            },
            |surface| {
                let volume = surface.volume;
                if volume.surface_y > height && volume.surface_y <= top && volume.contains(x, z) {
                    height = volume.surface_y;
                    result = Some((height, surface.material));
                }
                true
            },
        );
        if complete { result } else { None }
    }
}

#[derive(Default)]
struct Absorption {
    area: f32,
    bands: [f32; 3],
}

impl Absorption {
    fn add(&mut self, area: f32, material: AcousticMaterial) {
        self.area += area;
        for (total, coefficient) in self.bands.iter_mut().zip(material.absorption) {
            *total = area.mul_add(coefficient, *total);
        }
    }

    fn response(&self, room: &RoomDef, size: [f32; 3], volume: f32) -> Enclosure {
        let area = self.area.max(1.0);
        let [_, mid, high] = self.bands;
        let absorption = self
            .bands
            .into_iter()
            .zip([0.2_f32, 0.6, 0.2])
            .map(|(value, weight)| value.max(0.0) * weight)
            .sum::<f32>();
        Enclosure {
            response: RoomResponse {
                wet: if room.ceiling.is_open() {
                    0.0
                } else {
                    room.acoustics.wet * (1.0 - mid / area).clamp(0.1, 1.0)
                },
                decay_seconds: 0.0,
                damping: (high / area).clamp(0.05, 0.95),
                size,
                early_paths: [0.0; 3],
            },
            decay_numerator: 0.161 * volume.max(0.0) * room.acoustics.decay_scale,
            absorption,
        }
    }
}

struct Enclosure {
    response: RoomResponse,
    decay_numerator: f32,
    absorption: f32,
}

impl Enclosure {
    fn at(&self, paths: [f32; 3], opening_area: f32) -> RoomResponse {
        RoomResponse {
            decay_seconds: (self.decay_numerator / (self.absorption + opening_area).max(1.0))
                .clamp(0.12, 3.0),
            early_paths: paths.map(|distance| (2.0 * distance).max(0.5)),
            ..self.response
        }
    }
}

pub(super) struct RoomBuilder<'a> {
    room: &'a RoomDef,
    size: [f32; 3],
    volume: f32,
    surfaces: Absorption,
}

impl<'a> RoomBuilder<'a> {
    pub(super) fn new(
        room: &'a RoomDef,
        level: &LevelDef,
        material: &impl Fn(&str) -> AcousticMaterial,
        wall: AcousticMaterial,
    ) -> Self {
        let (x0, x1, z0, z1) = room.bounds();
        let w = x1 - x0;
        let d = z1 - z0;
        let rise = room.ceiling.ridge_rise_m();
        let h = rise.mul_add(0.5, room.height);
        let (length, span) = if room.ceiling.ridge_axis() == Some(WallAxis::X) {
            (w, d)
        } else {
            (d, w)
        };
        let mut surfaces = Absorption::default();
        surfaces.add(rise.mul_add(span, 2.0 * (w + d) * room.height), wall);
        if !room.ceiling.is_open() {
            let ceiling = material(
                room.ceiling_material
                    .as_deref()
                    .unwrap_or(&level.defaults.ceiling),
            );
            surfaces.add(length * span.hypot(2.0 * rise), ceiling);
        }
        Self {
            room,
            size: [w, h, d],
            volume: w * d * h,
            surfaces,
        }
    }

    pub(super) fn add_wall(
        &mut self,
        wall: &WallDef,
        slices: &[WallSlice],
        authored: AcousticMaterial,
        default_wall: AcousticMaterial,
    ) {
        let area = slices
            .iter()
            .map(|slice| {
                wall_room_area(
                    self.room,
                    wall,
                    slice.start,
                    slice.end,
                    slice.bottom,
                    slice.top,
                )
            })
            .sum::<f32>();
        if area <= 0.0 {
            return;
        }
        let (x0, x1, z0, z1) = self.room.bounds();
        let (x, z) = wall.min_corner();
        let interior = match wall.axis() {
            WallAxis::X => z > z0 + 0.02 && z + wall.depth.abs() < z1 - 0.02,
            WallAxis::Z => x > x0 + 0.02 && x + wall.width.abs() < x1 - 0.02,
        };
        if interior {
            self.surfaces.add(2.0 * area, authored);
            self.volume = (-area).mul_add(wall.thickness(), self.volume);
        } else {
            self.surfaces.add(-area, default_wall);
            self.surfaces.add(area, authored);
        }
    }

    /// Integrate the two actual side areas, including any pitch changes
    /// inside the span. A face outside a boundary room contributes nothing.
    pub(super) fn add_segment(
        &mut self,
        slice: SegmentSlice,
        frame: WallFrame,
        finishes: [AcousticMaterial; 2],
        default_wall: AcousticMaterial,
    ) {
        let [a, b, c, d] = slice.corners(frame);
        let areas = [(a, b), (d, c)].map(|(from, to)| {
            if !self
                .room
                .contains(f32::midpoint(from.x, to.x), f32::midpoint(from.y, to.y))
            {
                return 0.0;
            }
            let height = |p: glam::Vec2| {
                (slice.top_at(p).min(self.room.ceiling_y_at(p.x, p.y))
                    - slice.bottom.max(self.room.floor_y))
                .max(0.0)
            };
            let mut previous = from;
            let mut area = 0.0;
            for point in slice
                .edge_cuts(from, to)
                .map(|t| from.lerp(to, t))
                .chain(std::iter::once(to))
            {
                area = previous
                    .distance(point)
                    .mul_add(f32::midpoint(height(previous), height(point)), area);
                previous = point;
            }
            area
        });
        for (area, finish) in areas.into_iter().zip(finishes) {
            self.surfaces.add(area, finish);
        }
        let [left, right] = areas;
        if left > 0.0 && right > 0.0 {
            self.volume = (-(left + right)).mul_add(frame.half_thickness, self.volume);
        } else {
            self.surfaces.add(-(left + right), default_wall);
        }
    }

    pub(super) fn add_floor(
        &mut self,
        cell: Cell,
        (x0, x1, z0, z1): (f32, f32, f32, f32),
        floor: AcousticMaterial,
        water: &Water<'_>,
    ) {
        let area = (x1 - x0) * (z1 - z0);
        let slope = cell.plane.x.hypot(cell.plane.z).hypot(1.0);
        if water.surfaces.is_empty() {
            self.surfaces.add(area * slope, floor);
            let height = cell.height(f32::midpoint(x0, x1), f32::midpoint(z0, z1));
            self.volume = (self.room.floor_y - height).mul_add(area, self.volume);
            return;
        }
        // Cells already follow ramp, tread, finish and basin boundaries.
        // Subsample only the remaining free-surface edge (including circles).
        for fx in [0.25_f32, 0.75] {
            for fz in [0.25_f32, 0.75] {
                let x = fx.mul_add(x1 - x0, x0);
                let z = fz.mul_add(z1 - z0, z0);
                let y = cell.height(x, z);
                let top = self.room.ceiling_y_at(x, z);
                let (height, mat, factor) = water
                    .at(x, z, y, top)
                    .map_or((y, floor, slope), |(surface, mat)| (surface, mat, 1.0));
                self.surfaces.add(0.25 * area * factor, mat);
                self.volume = (self.room.floor_y - height).mul_add(0.25 * area, self.volume);
            }
        }
    }

    pub(super) fn finish(
        self,
        level: &LevelDef,
        material: &impl Fn(&str) -> AcousticMaterial,
    ) -> Room {
        let room = self.room;
        let (x, _, z, _) = room.bounds();
        let [w, _, d] = self.size;
        Room {
            bounds: WallAabb::with_y(x, room.floor_y, z, w, room.height, d),
            ceiling: room.ceiling,
            ambience: room.ambience,
            music: room.music,
            enclosure: self.surfaces.response(room, self.size, self.volume),
            passages: room
                .tunnels
                .iter()
                .map(|tunnel| Passage::new(tunnel, room, level, material))
                .collect(),
            openings: Vec::new(),
        }
    }
}

/// Estimate exposed areas once. An absorptive dressing does not add a blocker.
pub(super) fn add_contents(
    rooms: &mut [RoomBuilder<'_>],
    level: &LevelDef,
    surfaces: &LevelSurfaces<'_>,
    assets: Option<&AssetCatalog>,
    material: &impl Fn(&str) -> AcousticMaterial,
) {
    for prop in &level.props {
        let Some(entry) = assets.and_then(|catalog| catalog.placeable(&prop.model)) else {
            continue;
        };
        let Some(finish) = AcousticMaterial::tagged(&entry.tags) else {
            continue;
        };
        let Some(room) = surfaces
            .room_index_at(prop.x, prop.z)
            .and_then(|i| rooms.get_mut(i))
        else {
            continue;
        };
        let [w, h, d] = prop.resolved_size(entry.size.unwrap_or(PROP_FALLBACK_SIZE));
        let area = if entry.tags.iter().any(|tag| tag == "acoustic:cloth") {
            (2.0 * w.max(d)).mul_add(h, w * d)
        } else {
            (w + d).mul_add(h, w * d)
        };
        room.surfaces.add(area.clamp(0.0, 64.0), finish);
    }
    for arc in &level.arc_walls {
        let base = arc.base_y(surfaces);
        let inner = material(arc.inner_ref(&level.defaults).id);
        let outer = material(arc.outer_ref(&level.defaults).id);
        for [a, b] in arc.chords(surfaces) {
            let x = f32::midpoint(a.centre.0, b.centre.0);
            let z = f32::midpoint(a.centre.1, b.centre.1);
            let Some(room) = surfaces.room_index_at(x, z).and_then(|i| rooms.get_mut(i)) else {
                continue;
            };
            let height = (f32::midpoint(a.top, b.top) - base).max(0.0);
            let length = |p: (f32, f32), q: (f32, f32)| (q.0 - p.0).hypot(q.1 - p.1);
            room.surfaces.add(length(a.inner, b.inner) * height, inner);
            room.surfaces.add(length(a.outer, b.outer) * height, outer);
            room.volume = (-length(a.centre, b.centre) * height)
                .mul_add(length(a.inner, a.outer), room.volume);
        }
    }
}

pub(super) struct Room {
    pub(super) bounds: WallAabb,
    pub(super) ambience: Option<RoomAmbience>,
    pub(super) music: Option<MusicId>,
    pub(super) openings: Vec<usize>,
    ceiling: CeilingProfileDef,
    enclosure: Enclosure,
    passages: Vec<Passage>,
}

impl Room {
    pub(super) fn in_passage(&self, p: Vec3) -> bool {
        self.passages
            .iter()
            .any(|passage| super::contains(passage.bounds, p))
    }

    pub(super) fn ceiling_at(&self, p: Vec3) -> f32 {
        let b = self.bounds;
        ceiling_y_for_volume(
            (b.min_x, b.max_x, b.min_z, b.max_z),
            b.min_y,
            b.max_y - b.min_y,
            self.ceiling,
            p.x,
            p.z,
        )
    }

    pub(super) fn response_at(&self, p: Vec3, scene: &AcousticScene) -> RoomResponse {
        let b = self.bounds;
        let paths = [
            (p.x - b.min_x).min(b.max_x - p.x),
            self.ceiling_at(p) - p.y,
            (p.z - b.min_z).min(b.max_z - p.z),
        ];
        let leaks = self
            .openings
            .iter()
            .filter_map(|index| scene.openings.get(*index))
            .map(|opening| opening.leakage(scene))
            .sum();
        let response = self.enclosure.at(paths, leaks);
        self.passages
            .iter()
            .find_map(|passage| passage.at(p, response))
            .unwrap_or(response)
    }
}

/// A tunnel shell has a separate local cross-section. Its two open mouths
/// shorten the tail and blend into the parent volume as the listener exits.
struct Passage {
    bounds: WallAabb,
    along_x: bool,
    facets: Vec<OpeningFacet>,
    mouth_area: f32,
    enclosure: Enclosure,
}

impl Passage {
    fn new(
        tunnel: &TunnelDef,
        room: &RoomDef,
        level: &LevelDef,
        material: &impl Fn(&str) -> AcousticMaterial,
    ) -> Self {
        let bounds = tunnel.bounds(room).to_wall_aabb();
        let along_x = tunnel.axis() == WallAxis::X;
        let w = bounds.max_x - bounds.min_x;
        let d = bounds.max_z - bounds.min_z;
        let length = if along_x { w } else { d };
        let facets = tunnel.facets();
        let (mouth_area, perimeter) = facets.first().map_or_else(
            || {
                (
                    tunnel.width * tunnel.clearance,
                    2.0_f32.mul_add(tunnel.clearance, tunnel.width),
                )
            },
            |first| {
                let [spring, _] = first.height;
                facets
                    .iter()
                    .fold((0.0_f32, 2.0 * spring), |(area, lining), facet| {
                        let [x0, x1] = facet.span;
                        let [y0, y1] = facet.height;
                        (
                            (x1 - x0).mul_add(f32::midpoint(y0, y1), area),
                            lining + (x1 - x0).hypot(y1 - y0),
                        )
                    })
            },
        );
        let mut surfaces = Absorption::default();
        surfaces.add(
            perimeter * length,
            material(tunnel.material.as_deref().unwrap_or(&level.defaults.wall)),
        );
        surfaces.add(
            tunnel.width * length,
            material(room.material.as_deref().unwrap_or(&level.defaults.floor)),
        );
        let size = [w, mouth_area / tunnel.width.max(0.01), d];
        Self {
            bounds,
            along_x,
            facets,
            mouth_area,
            enclosure: surfaces.response(room, size, length * mouth_area),
        }
    }

    fn at(&self, p: Vec3, room: RoomResponse) -> Option<RoomResponse> {
        let b = self.bounds;
        if !super::contains(b, p) {
            return None;
        }
        let dx = (p.x - b.min_x).min(b.max_x - p.x);
        let dz = (p.z - b.min_z).min(b.max_z - p.z);
        let depth = if self.along_x { dx } else { dz };
        let across = if self.along_x {
            p.z - b.min_z
        } else {
            p.x - b.min_x
        };
        let top = self
            .facets
            .iter()
            .find(|facet| {
                let [min, max] = facet.span;
                across >= min && across <= max
            })
            .map_or(b.max_y, |facet| b.min_y + facet.height_at(across));
        if p.y > top + 0.02 {
            return None;
        }
        let height = top - p.y;
        // No reflecting end cap at the mouth. Use the two side-wall paths.
        let paths = if self.along_x {
            [p.z - b.min_z, height, b.max_z - p.z]
        } else {
            [p.x - b.min_x, height, b.max_x - p.x]
        };
        Some(room.blend(
            self.enclosure.at(paths, 2.0 * self.mouth_area),
            (depth / 0.75).clamp(0.0, 1.0),
        ))
    }
}

impl RoomResponse {
    pub(super) fn blend(self, other: Self, amount: f32) -> Self {
        let mix = |a, b| amount.mul_add(b - a, a);
        let array = |mut left: [f32; 3], right: [f32; 3]| {
            for (a, b) in left.iter_mut().zip(right) {
                *a = mix(*a, b);
            }
            left
        };
        Self {
            wet: mix(self.wet, other.wet),
            decay_seconds: mix(self.decay_seconds, other.decay_seconds),
            damping: mix(self.damping, other.damping),
            size: array(self.size, other.size),
            early_paths: array(self.early_paths, other.early_paths),
        }
    }
}
