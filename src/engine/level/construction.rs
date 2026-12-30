//! Deterministic construction attachments, shared by rendering, collision and Safety.
use super::{
    ArchitectureBox, GuardrailDef, LevelDef, LevelDefaults, LevelSurfaces, MaterialRef,
    OpeningFacet, OpeningShape, RoomDef, WallAxis, WallDef, WallOpeningDef,
};
use crate::engine::collision::{CROUCH_HEIGHT, PLAYER_HEIGHT, PLAYER_RADIUS};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecessDef {
    pub depth: f32,
    #[serde(default)]
    pub positive_face: bool,
    #[serde(default)]
    pub back_material: Option<String>,
    #[serde(default)]
    pub side_material: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SurroundDef {
    pub width: f32,
    pub projection: f32,
    #[serde(default)]
    pub sill_projection: f32,
    #[serde(default)]
    pub trim_width: f32,
    #[serde(default)]
    pub material: Option<String>,
    #[serde(default)]
    pub sill_material: Option<String>,
    #[serde(default)]
    pub trim_material: Option<String>,
}

/// Local room coordinates; moving the room carries the passage with it.
/// Endpoints are the centres of the two open mouths, on the room's floor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TunnelDef {
    pub start: [f32; 2],
    pub end: [f32; 2],
    pub width: f32,
    pub clearance: f32,
    pub thickness: f32,
    #[serde(default, skip_serializing_if = "OpeningShape::is_rectangle")]
    pub shape: OpeningShape,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<String>,
}

/// The face of a projecting window surround that finishes the opening.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WindowFace {
    SillTop,
    Jamb { axis: WallAxis, positive: bool },
}

pub struct Piece<'a> {
    pub bounds: ArchitectureBox,
    pub material: Option<MaterialRef<'a>>,
    pub faceted_base: Option<(WallAxis, [f32; 2])>,
    pub(crate) window_face: Option<WindowFace>,
}

fn material(id: Option<&String>) -> Option<MaterialRef<'_>> {
    id.map(|value| MaterialRef::with_shine(value, None))
}

fn wall_piece<'a>(
    wall: &WallDef,
    along: [f32; 2],
    y: [f32; 2],
    across: [f32; 2],
    mat: Option<MaterialRef<'a>>,
) -> Option<Piece<'a>> {
    let (x, z) = wall.length_origin();
    let (low, high) = match wall.axis() {
        WallAxis::X => (
            [x + along[0], y[0], z + across[0]],
            [x + along[1], y[1], z + across[1]],
        ),
        WallAxis::Z => (
            [x + across[0], y[0], z + along[0]],
            [x + across[1], y[1], z + along[1]],
        ),
    };
    ArchitectureBox::from_corners(low, high).map(|bounds| Piece {
        bounds,
        material: mat,
        faceted_base: None,
        window_face: None,
    })
}

pub fn wall_pieces(wall: &WallDef) -> Vec<Piece<'_>> {
    wall_attachments(wall, wall.material_ref())
}

/// Resolve the carrier finish before applying the opening's material choices.
/// Explicit linings, frames, sills and trim keep their own material defaults.
pub fn resolved_wall_pieces<'a>(wall: &'a WallDef, defaults: &'a LevelDefaults) -> Vec<Piece<'a>> {
    wall_attachments(wall, Some(wall.resolved_body(defaults.wall_ref())))
}

fn wall_attachments<'a>(wall: &'a WallDef, body: Option<MaterialRef<'a>>) -> Vec<Piece<'a>> {
    let mut result = Vec::new();
    for opening in &wall.openings {
        let [a, b] = [opening.offset, opening.end()];
        let [bottom, top] = [opening.bottom(wall.y), opening.top(wall.y)];
        let thickness = wall.thickness();
        if let Some(recess) = &opening.recess {
            result.extend(recess_pieces(wall, opening, recess, body));
        }
        if let Some(frame) = &opening.surround {
            let w = frame.width;
            let window = opening.kind == "window";
            let axis = wall.axis();
            let jamb = |positive| window.then_some(WindowFace::Jamb { axis, positive });
            let mat = material(frame.material.as_ref()).or(body);
            let faces: &[bool] = opening.recess.as_ref().map_or(&[false, true], |r| {
                if r.positive_face { &[true] } else { &[false] }
            });
            for positive in faces {
                let across = if *positive {
                    [thickness, thickness + frame.projection]
                } else {
                    [-frame.projection, 0.0]
                };
                // Only the inner face of each jamb points into the opening.
                for (along, vertical, face) in [
                    ([a - w, a], [bottom, top], jamb(true)),
                    ([b, b + w], [bottom, top], jamb(false)),
                    ([a - w, b + w], [top, top + w], None),
                ] {
                    if let Some(mut piece) = wall_piece(wall, along, vertical, across, mat) {
                        piece.window_face = face;
                        result.push(piece);
                    }
                }
                if frame.sill_projection > 0.0 && opening.sill >= w {
                    let sill_across = if *positive {
                        [thickness, thickness + frame.sill_projection]
                    } else {
                        [-frame.sill_projection, 0.0]
                    };
                    if let Some(mut sill) = wall_piece(
                        wall,
                        [a - w, b + w],
                        [bottom - w, bottom],
                        sill_across,
                        material(frame.sill_material.as_ref()).or(mat),
                    ) {
                        sill.window_face = window.then_some(WindowFace::SillTop);
                        result.push(sill);
                    }
                }
                let t = frame.trim_width;
                if t > 0.0 {
                    let trim_across = if *positive {
                        [thickness, frame.projection.mul_add(0.5, thickness)]
                    } else {
                        [-frame.projection * 0.5, 0.0]
                    };
                    for (along, vertical) in [
                        ([a - w - t, a - w], [bottom, top + w]),
                        ([b + w, b + w + t], [bottom, top + w]),
                        ([a - w - t, b + w + t], [top + w, top + w + t]),
                    ] {
                        result.extend(wall_piece(
                            wall,
                            along,
                            vertical,
                            trim_across,
                            material(frame.trim_material.as_ref()).or(mat),
                        ));
                    }
                }
            }
        }
    }
    result
}

fn recess_pieces<'a>(
    wall: &'a WallDef,
    opening: &WallOpeningDef,
    recess: &'a RecessDef,
    body: Option<MaterialRef<'a>>,
) -> Vec<Piece<'a>> {
    let mut result = Vec::new();
    let [a, b] = [opening.offset, opening.end()];
    let [bottom, top] = [opening.bottom(wall.y), opening.top(wall.y)];
    let thickness = wall.thickness();
    let lining = 0.005;
    // Only the cavity-facing liner receives the back material. The remaining
    // solid retains the carrier material on the opposite exterior wall face.
    let (back, bulk, cavity) = if recess.positive_face {
        let face = thickness - recess.depth;
        (
            [face - lining, face],
            [0.0, face - lining],
            [face, thickness],
        )
    } else {
        let face = recess.depth;
        (
            [face, face + lining],
            [face + lining, thickness],
            [0.0, face],
        )
    };
    for (across, mat) in [
        (back, material(recess.back_material.as_ref()).or(body)),
        (bulk, body),
    ] {
        result.extend(wall_piece(wall, [a, b], [bottom, top], across, mat));
    }
    let side = material(recess.side_material.as_ref()).or(body);
    for (along, vertical) in [
        ([a, a + lining], [bottom, top]),
        ([b - lining, b], [bottom, top]),
        ([a + lining, b - lining], [bottom, bottom + lining]),
        ([a + lining, b - lining], [top - lining, top]),
    ] {
        result.extend(wall_piece(wall, along, vertical, cavity, side));
    }
    result
}

impl TunnelDef {
    pub(crate) fn axis(&self) -> WallAxis {
        let dx = (self.end[0] - self.start[0]).abs();
        let dz = (self.end[1] - self.start[1]).abs();
        WallAxis::of(dx, dz)
    }

    pub fn bounds(&self, room: &RoomDef) -> ArchitectureBox {
        let half = self.width * 0.5;
        let along_x = self.axis() == WallAxis::X;
        let (x0, x1, z0, z1) = if along_x {
            (
                self.start[0].min(self.end[0]),
                self.start[0].max(self.end[0]),
                self.start[1] - half,
                self.start[1] + half,
            )
        } else {
            (
                self.start[0] - half,
                self.start[0] + half,
                self.start[1].min(self.end[1]),
                self.start[1].max(self.end[1]),
            )
        };
        ArchitectureBox {
            min: [room.x + x0, room.floor_y, room.z + z0],
            max: [room.x + x1, room.floor_y + self.clearance, room.z + z1],
        }
    }
    pub(crate) fn material_ref(&self) -> Option<MaterialRef<'_>> {
        material(self.material.as_ref())
    }

    pub(crate) fn facets(&self) -> Vec<OpeningFacet> {
        self.shape.facets(0.0, self.width, self.clearance)
    }

    pub fn pieces(&self, room: &RoomDef) -> Vec<Piece<'_>> {
        self.shell(room, false)
    }

    fn shell(&self, room: &RoomDef, faceted: bool) -> Vec<Piece<'_>> {
        let envelope = self.bounds(room);
        let [x0, y0, z0] = envelope.min;
        let [x1, y1, z1] = envelope.max;
        let t = self.thickness;
        let along_x = self.axis() == WallAxis::X;
        let sides = if along_x {
            [
                ([x0, y0, z0 - t], [x1, y1 + t, z0]),
                ([x0, y0, z1], [x1, y1 + t, z1 + t]),
            ]
        } else {
            [
                ([x0 - t, y0, z0], [x0, y1 + t, z1]),
                ([x1, y0, z0], [x1 + t, y1 + t, z1]),
            ]
        };
        let material = self.material_ref();
        let piece = |(a, b)| {
            ArchitectureBox::from_corners(a, b).map(|bounds| Piece {
                bounds,
                material,
                faceted_base: None,
                window_face: None,
            })
        };
        let mut shell: Vec<_> = sides.into_iter().filter_map(piece).collect();
        if self.shape.is_arch() {
            // Extrude the complete arch profile between the two mouths.
            let origin = if along_x { z0 } else { x0 };
            let profile = if faceted {
                self.facets()
            } else {
                self.shape.collision_bands(0.0, self.width, self.clearance)
            };
            shell.extend(profile.into_iter().filter_map(|band| {
                let height = band.height.map(|value| y0 + value);
                let bottom = height[0].min(height[1]);
                let start = origin + band.span[0];
                let end = origin + band.span[1];
                let mut column = piece(if along_x {
                    ([x0, bottom, start], [x1, y1 + t, end])
                } else {
                    ([start, bottom, z0], [end, y1 + t, z1])
                })?;
                column.faceted_base =
                    faceted.then_some((if along_x { WallAxis::Z } else { WallAxis::X }, height));
                Some(column)
            }));
        } else if let Some(roof) = piece(([x0, y1, z0], [x1, y1 + t, z1])) {
            shell.push(roof);
        }
        shell
    }
}

pub fn pieces(level: &LevelDef) -> Vec<Piece<'_>> {
    construction_pieces(level, false)
}

pub fn mesh_pieces(level: &LevelDef) -> Vec<Piece<'_>> {
    construction_pieces(level, true)
}

fn construction_pieces(level: &LevelDef, faceted: bool) -> Vec<Piece<'_>> {
    let mut pieces: Vec<_> = level
        .walls
        .iter()
        .flat_map(|wall| resolved_wall_pieces(wall, &level.defaults))
        .collect();
    for room in &level.rooms {
        for tunnel in &room.tunnels {
            pieces.extend(tunnel.shell(room, faceted));
        }
    }
    pieces
}

/// The actual backing slabs as ordinary wall carriers for the existing fitted
/// fixture operation. These are derived views, never serialized child objects.
pub fn recess_mount_carriers(wall: &WallDef) -> Vec<WallDef> {
    let mut result = Vec::new();
    for opening in &wall.openings {
        let Some(recess) = &opening.recess else {
            continue;
        };
        let mut isolated = wall.clone();
        isolated.openings = vec![opening.clone()];
        let Some(bounds) = wall_pieces(&isolated).first().map(|p| p.bounds) else {
            continue;
        };
        let mut carrier = wall.clone();
        carrier.x = bounds.min[0];
        carrier.y = bounds.min[1];
        carrier.z = bounds.min[2];
        carrier.width = bounds.max[0] - bounds.min[0];
        carrier.depth = bounds.max[2] - bounds.min[2];
        carrier.height = Some(bounds.max[1] - bounds.min[1]);
        carrier.openings.clear();
        carrier.trim = None;
        carrier.material = recess
            .back_material
            .clone()
            .or_else(|| wall.material.clone());
        result.push(carrier);
    }
    result
}

/// Expand a path into ordinary guardrail runs. Each corner is an explicit run
/// boundary; the exact existing rail renderer and slope collider consume it.
pub fn rail_runs(rail: &GuardrailDef, level: &LevelDef) -> Vec<GuardrailDef> {
    if rail.path.is_empty() {
        return vec![rail.clone()];
    }
    let surfaces = LevelSurfaces::new(level);
    let mut runs = Vec::new();
    let mut start = [rail.x, rail.z];
    let mut carried_y = rail.y;
    for end in &rail.path {
        let dx = end[0] - start[0];
        let dz = end[1] - start[1];
        let mut cuts = vec![0.0_f32, 1.0];
        if rail.y.is_none() && rail.rise.is_none() {
            for bounds in level
                .stairs
                .iter()
                .map(super::StairDef::bounds)
                .chain(level.ramps.iter().map(super::RampDef::bounds))
            {
                for (edge, origin, delta) in [
                    (bounds.0, start[0], dx),
                    (bounds.1, start[0], dx),
                    (bounds.2, start[1], dz),
                    (bounds.3, start[1], dz),
                ] {
                    if delta.abs() > 0.0001 {
                        let t = (edge - origin) / delta;
                        if t > 0.0001 && t < 0.9999 {
                            cuts.push(t);
                        }
                    }
                }
            }
        }
        cuts.sort_by(f32::total_cmp);
        cuts.dedup_by(|a, b| (*a - *b).abs() < 0.0001);
        if cuts.len() > 130 {
            return Vec::new();
        }
        for pair in cuts.windows(2) {
            let &[near, far] = pair else {
                continue;
            };
            let first = [dx.mul_add(near, start[0]), dz.mul_add(near, start[1])];
            let last = [dx.mul_add(far, start[0]), dz.mul_add(far, start[1])];
            let middle = [
                f32::midpoint(first[0], last[0]),
                f32::midpoint(first[1], last[1]),
            ];
            let floor_at = |point: [f32; 2]| {
                let floor = surfaces.floor_y_at(middle[0], middle[1]).unwrap_or(0.0);
                surfaces.stair_at(middle[0], middle[1]).map_or_else(
                    || {
                        surfaces
                            .floor_y_at(
                                (middle[0] - point[0]).mul_add(0.0001, point[0]),
                                (middle[1] - point[1]).mul_add(0.0001, point[1]),
                            )
                            .unwrap_or(floor)
                    },
                    |stair| {
                        floor - stair.offset_at(middle[0], middle[1])
                            + stair.surface().pitch_offset_at(point[0], point[1])
                    },
                )
            };
            let mut run = rail.clone();
            run.path.clear();
            run.x = first[0];
            run.z = first[1];
            run.length = dx.hypot(dz) * (far - near);
            run.rotation_degrees = (-dz).atan2(dx).to_degrees();
            // Auto mode samples the existing floor profile per section. Explicit
            // Y/rise remains available for manually supported angled geometry.
            run.y = Some(carried_y.unwrap_or_else(|| floor_at(first)));
            if rail.rise.is_none() {
                run.rise = Some(floor_at(last) - floor_at(first));
            }
            runs.push(run);
        }
        if (rail.y.is_some() || rail.rise.is_some())
            && let Some(last) = runs.last()
        {
            carried_y = Some(last.base_y_at(&surfaces, 1.0));
        }
        start = *end;
    }
    runs
}

/// Short swept boxes preserve angled paths and sloped stair clearance instead
/// of filling the entire axis-aligned bounding rectangle of a diagonal run.
pub fn rail_collision(rail: &GuardrailDef, level: &LevelDef) -> Vec<ArchitectureBox> {
    let surfaces = LevelSurfaces::new(level);
    if rail.path.is_empty() {
        return rail.solid_box(&surfaces).into_iter().collect();
    }
    let mut result = Vec::new();
    let runs = rail_runs(rail, level);
    for (index, run) in runs.iter().enumerate() {
        for step in 0..=1000_u16 {
            let along = f32::from(step) * 0.15;
            if along >= run.length {
                break;
            }
            let end = (along + 0.15).min(run.length);
            let mut piece = run.clone();
            let at = run.point_at(along / run.length, 0.0);
            piece.x = at.0;
            piece.z = at.1;
            piece.length = end - along;
            piece.y = Some(run.base_y_at(&surfaces, along / run.length));
            piece.rise = Some(run.resolved_rise(&surfaces) * (end - along) / run.length);
            if let Some(bounds) = piece.solid_box(&surfaces) {
                result.push(bounds);
            }
        }
        if let (_, Some(next)) = rail_neighbors(&runs, index) {
            let (x, z) = run.point_at(1.0, 0.0);
            let miter = rail_miter(run, next).unwrap_or(0.0).abs();
            let half = super::GUARDRAIL_RAIL_WIDTH_M * 0.5 * (1.0 + miter);
            result.extend(ArchitectureBox::from_corners(
                [
                    x - half,
                    run.base_y_at(&surfaces, 1.0).min(next.base_y(&surfaces)) - 0.2,
                    z - half,
                ],
                [
                    x + half,
                    run.base_y_at(&surfaces, 1.0).max(next.base_y(&surfaces)) + run.height(),
                    z + half,
                ],
            ));
        }
    }
    result
}

/// The post positions of one guardrail run, resolved before any post is
/// emitted.
///
/// Every `post_spacing` from the start, then the run's end when that leaves a
/// real gap; when the remainder is shorter than a quarter bay (floored at two
/// post widths), the last regular post moves onto the run's end instead, so a
/// 2.5 m run at 1.2 m spacing no longer draws a doubled end post.
pub fn rail_post_positions(rail: &GuardrailDef) -> Vec<f32> {
    post_positions(rail.length, rail.post_spacing())
}

fn post_positions(run: f32, spacing: f32) -> Vec<f32> {
    let post_half = super::GUARDRAIL_POST_SIZE_M * 0.5;
    let mut positions: Vec<f32> = Vec::with_capacity(64);
    for index in 0..=512_u16 {
        let along = f32::from(index) * spacing;
        if along > run + 1e-3 {
            break;
        }
        let at = along.min(run);
        if positions
            .last()
            .is_none_or(|previous| at - previous >= post_half)
        {
            positions.push(at);
        }
    }
    if let Some(last) = positions.last().copied()
        && last < run - 1.0e-3
    {
        let crowded = (spacing * 0.25).max(post_half * 2.0);
        if run - last < crowded {
            if let Some(slot) = positions.last_mut() {
                *slot = run;
            }
        } else if run - last > post_half {
            positions.push(run);
        }
    }
    positions
}

/// Layout of the visible pieces in one run. Character barriers deliberately
/// keep their separate conservative geometry.
pub struct RailGeometry {
    pub origin: [f32; 2],
    pub rotation_degrees: f32,
    pub length: f32,
    pub base_y: f32,
    rise: f32,
    height: f32,
    spacing: f32,
    glazed: bool,
    miters: [f32; 2],
    caps: [bool; 2],
    shared_start: bool,
    end_post_span: Option<[f32; 2]>,
}

impl RailGeometry {
    pub(crate) fn new(
        rail: &GuardrailDef,
        (previous, next): (Option<&GuardrailDef>, Option<&GuardrailDef>),
        surfaces: &LevelSurfaces<'_>,
    ) -> Option<Self> {
        if !rail.length.is_finite()
            || rail.length <= 0.0
            || !rail.x.is_finite()
            || !rail.z.is_finite()
            || !rail.rotation_degrees.is_finite()
        {
            return None;
        }
        let base_y = rail.base_y(surfaces);
        let end_y = rail.base_y_at(surfaces, 1.0);
        let next_y = next.map(|n| n.base_y(surfaces));
        let height = rail.height();
        Some(Self {
            origin: [rail.x, rail.z],
            rotation_degrees: rail.rotation_degrees,
            length: rail.length,
            base_y,
            rise: rail.resolved_rise(surfaces),
            height,
            spacing: rail.post_spacing(),
            glazed: rail.glass.is_some(),
            miters: [
                previous.and_then(|p| rail_miter(rail, p)).unwrap_or(0.0),
                next.and_then(|n| rail_miter(rail, n)).unwrap_or(0.0),
            ],
            caps: [
                previous.is_none_or(|p| (p.base_y_at(surfaces, 1.0) - base_y).abs() > 0.0001),
                next_y.is_none_or(|y| (end_y - y).abs() > 0.0001),
            ],
            shared_start: previous.is_some(),
            end_post_span: next_y.map(|y| {
                [
                    end_y.min(y),
                    end_y.max(y) + height - super::GUARDRAIL_RAIL_THICKNESS_M,
                ]
            }),
        })
    }

    fn base_at(&self, along: f32) -> f32 {
        self.rise.mul_add(along / self.length, self.base_y)
    }

    // A low metal shoe supports a single glass plane. It meets the top
    // channel and the next run edge-on without any paired coplanar faces.
    const GLASS_SHOE_TOP: f32 = 0.1;

    pub(crate) fn glazing(&self) -> Option<RailBand<'_>> {
        let height = self.height - super::GUARDRAIL_RAIL_THICKNESS_M;
        self.glazed.then_some(RailBand {
            run: self,
            height,
            thickness: height - Self::GLASS_SHOE_TOP,
        })
    }

    pub(crate) fn bands(&self) -> [RailBand<'_>; 2] {
        [
            (self.height, super::GUARDRAIL_RAIL_THICKNESS_M),
            (
                if self.glazed {
                    Self::GLASS_SHOE_TOP
                } else {
                    super::GUARDRAIL_MIDRAIL_TOP_M
                },
                super::GUARDRAIL_MIDRAIL_THICKNESS_M,
            ),
        ]
        .map(|(height, thickness)| RailBand {
            run: self,
            height,
            thickness,
        })
    }

    /// Post centres and heights, including the one shared post at each join.
    pub(crate) fn posts(&self) -> impl Iterator<Item = (f32, f32, f32)> + '_ {
        post_positions(self.length, self.spacing)
            .into_iter()
            .filter(|&at| !self.shared_start || at >= 0.0001)
            .filter_map(|at| {
                let base = self.base_at(at);
                let own = [base, base + self.height - super::GUARDRAIL_RAIL_THICKNESS_M];
                let [bottom, top] = if self.length - at < 0.0001 {
                    self.end_post_span.unwrap_or(own)
                } else {
                    own
                };
                (top - bottom > 1e-3).then_some((at, bottom, top))
            })
    }
}

/// One horizontal or sloped member of the open railing in run coordinates.
pub struct RailBand<'a> {
    run: &'a RailGeometry,
    height: f32,
    pub thickness: f32,
}

impl RailBand<'_> {
    pub(crate) const fn length(&self) -> f32 {
        self.run.length
    }

    pub(crate) fn top_at(&self, along: f32) -> f32 {
        self.run.base_at(along) + self.height
    }

    pub(crate) fn end(&self, at: f32) -> (bool, f32) {
        let [start, end] = self.run.caps;
        let [left, right] = self.run.miters;
        if at < 0.0001 {
            (start, left)
        } else {
            (end, right)
        }
    }

    pub(crate) fn corner(&self, at: f32, across: f32, upper: bool) -> [f32; 3] {
        let (_, miter) = self.end(at);
        let along = miter.mul_add(across, at);
        let y = self.top_at(along) - if upper { 0.0 } else { self.thickness };
        [along, across, y]
    }
}

pub fn rail_neighbors(
    runs: &[GuardrailDef],
    index: usize,
) -> (Option<&GuardrailDef>, Option<&GuardrailDef>) {
    let closed = runs.len() > 2
        && runs.first().zip(runs.last()).is_some_and(|(first, last)| {
            let (x, z) = last.point_at(1.0, 0.0);
            (first.x - x).hypot(first.z - z) < 0.0001
        });
    let previous = index
        .checked_sub(1)
        .and_then(|i| runs.get(i))
        .or_else(|| closed.then(|| runs.last()).flatten());
    let next = runs
        .get(index.saturating_add(1))
        .or_else(|| closed.then(|| runs.first()).flatten());
    (previous, next)
}

/// Tangent bisector in the current run's local frame. One shared formula
/// controls the mitered mesh and its conservative corner collision coverage.
pub fn rail_miter(run: &GuardrailDef, neighbor: &GuardrailDef) -> Option<f32> {
    let (dx, dz) = run.direction();
    let (nx, nz) = neighbor.direction();
    let (ax, az) = run.across();
    let denominator = (dx + nx).mul_add(dx, (dz + nz) * dz);
    (denominator > 0.0001).then(|| -(dx + nx).mul_add(ax, (dz + nz) * az) / denominator)
}

pub fn validate(level: &LevelDef) -> Result<(), String> {
    let surfaces = LevelSurfaces::new(level);
    for (i, wall) in level.walls.iter().enumerate() {
        for (j, opening) in wall.openings.iter().enumerate() {
            if opening.kind == "recess" && opening.recess.is_none() {
                return Err("A recess requires a depth and solid backing; use passage/window for a through-cut".into());
            }
            if opening.recess.is_none() && opening.surround.is_none() {
                continue;
            }
            let prefix = format!(
                "Wall {} opening {}",
                i.saturating_add(1),
                j.saturating_add(1)
            );
            if opening.width < 0.05 || opening.height < 0.05 {
                return Err(format!(
                    "{prefix}: construction openings need at least 0.05 m width and height"
                ));
            }
            let height = wall.height.unwrap_or_else(|| {
                surfaces
                    .ceiling_y_along(wall, opening.offset)
                    .min(surfaces.ceiling_y_along(wall, opening.end()))
                    - wall.y
            });
            if opening.sill + opening.height > height + 0.0001 {
                return Err(format!("{prefix}: opening exceeds supported wall height"));
            }
            if wall.openings.iter().enumerate().any(|(k, other)| {
                k != j
                    && other.offset < opening.end() + 0.01
                    && other.end() > opening.offset - 0.01
                    && other.sill < opening.sill + opening.height + 0.01
                    && other.sill + other.height > opening.sill - 0.01
            }) {
                return Err(format!(
                    "{prefix}: construction attachment overlaps another aperture; adjust its dimensions"
                ));
            }
            if let Some(recess) = &opening.recess {
                if !recess.depth.is_finite()
                    || recess.depth < 0.02
                    || recess.depth > wall.thickness() - 0.05
                {
                    return Err(format!(
                        "{prefix}: recess needs 0.02 m depth and at least 0.05 m solid backing. Thicken this wall explicitly or use Make Doorway for a through-cut"
                    ));
                }
                if opening.glass.is_some() || opening.solid {
                    return Err(format!(
                        "{prefix}: recess backing is solid; remove opening glazing"
                    ));
                }
            }
            if let Some(frame) = &opening.surround {
                validate_surround(wall, opening, frame, height, &prefix)?;
            }
        }
    }
    validate_rails(level)?;
    for (i, room) in level.rooms.iter().enumerate() {
        if room.tunnels.len() > 16 {
            return Err("A room supports at most 16 tunnels and passages".into());
        }
        for (j, tunnel) in room.tunnels.iter().enumerate() {
            validate_tunnel(level, room, tunnel).map_err(|e| {
                format!(
                    "Room {} tunnel {}: {e}",
                    i.saturating_add(1),
                    j.saturating_add(1)
                )
            })?;
        }
    }
    Ok(())
}

fn validate_surround(
    wall: &WallDef,
    opening: &WallOpeningDef,
    frame: &SurroundDef,
    height: f32,
    prefix: &str,
) -> Result<(), String> {
    if [
        frame.width,
        frame.projection,
        frame.sill_projection,
        frame.trim_width,
    ]
    .iter()
    .any(|v| !v.is_finite())
        || !(0.02..=0.3).contains(&frame.width)
        || !(0.005..=0.2).contains(&frame.projection)
        || !(0.0..=0.4).contains(&frame.sill_projection)
        || !(0.0..=0.15).contains(&frame.trim_width)
    {
        return Err(format!(
            "{prefix}: use frame width 0.02..0.30 m, projection 0.005..0.20 m, sill 0..0.40 m and trim 0..0.15 m"
        ));
    }
    let margin = frame.width + frame.trim_width;
    if opening.offset < margin
        || opening.end() + margin > wall.length()
        || opening.sill + opening.height + margin > height
    {
        return Err(format!(
            "{prefix}: frame/trim must fit inside the carrier wall edges"
        ));
    }
    let lower = |o: &WallOpeningDef| {
        o.sill
            - o.surround.as_ref().map_or(0.0, |f| {
                if f.sill_projection > 0.0 && o.sill >= f.width {
                    f.width
                } else {
                    0.0
                }
            })
    };
    if wall.openings.iter().any(|other| {
        let other_margin = other
            .surround
            .as_ref()
            .map_or(0.0, |f| f.width + f.trim_width);
        !std::ptr::eq(opening, other)
            && opening.offset - margin < other.end() + other_margin - 0.0001
            && opening.end() + margin > other.offset - other_margin + 0.0001
            && lower(opening) < other.sill + other.height + other_margin - 0.0001
            && opening.sill + opening.height + margin > lower(other) + 0.0001
    }) {
        return Err(format!(
            "{prefix}: frame/trim overlaps a neighboring aperture or surround; reduce its width or move the openings explicitly"
        ));
    }
    Ok(())
}

fn overlaps(a: ArchitectureBox, b: ArchitectureBox) -> bool {
    a.min[0] < b.max[0] - 0.0001
        && a.max[0] > b.min[0] + 0.0001
        && a.min[1] < b.max[1] - 0.0001
        && a.max[1] > b.min[1] + 0.0001
        && a.min[2] < b.max[2] - 0.0001
        && a.max[2] > b.min[2] + 0.0001
}

fn overlaps_solid(piece: ArchitectureBox, solid: &crate::engine::collision::WallAabb) -> bool {
    let bounds = ArchitectureBox {
        min: [solid.min_x, solid.min_y, solid.min_z],
        max: [solid.max_x, solid.max_y, solid.max_z],
    };
    if !overlaps(piece, bounds) {
        return false;
    }
    if solid.oriented.is_none() {
        return true;
    }
    // Apply the same contact allowance to a true segment crossing.
    let inset = ArchitectureBox {
        min: piece.min.map(|v| v + 0.0001),
        max: piece.max.map(|v| v - 0.0001),
    };
    solid.overlaps_box(&inset.to_wall_aabb())
}

fn validate_tunnel(level: &LevelDef, room: &RoomDef, tunnel: &TunnelDef) -> Result<(), String> {
    validate_tunnel_profile(tunnel)?;
    let dx = (tunnel.end[0] - tunnel.start[0]).abs();
    let dz = (tunnel.end[1] - tunnel.start[1]).abs();
    if dx.min(dz) > 0.0001 || !(1.0..=30.0).contains(&dx.max(dz)) {
        return Err("choose a straight X or Z route 1..30 m long; angled, bent and vertical tunnels are unsupported".into());
    }
    if !room.ceiling.is_flat()
        || room.height < PLAYER_HEIGHT + 0.1
        || tunnel.clearance + tunnel.thickness > room.height
    {
        return Err(
            "use a flat room with standing headroom at both mouths and room for the roof".into(),
        );
    }
    let b = tunnel.bounds(room);
    let landing = PLAYER_RADIUS.mul_add(2.0, 0.1);
    let mut envelope = b;
    envelope.min[0] -= if dx > dz { landing } else { tunnel.thickness };
    envelope.max[0] += if dx > dz { landing } else { tunnel.thickness };
    envelope.min[2] -= if dx > dz { tunnel.thickness } else { landing };
    envelope.max[2] += if dx > dz { tunnel.thickness } else { landing };
    let height = if tunnel.shape.is_arch() {
        (tunnel.clearance + tunnel.thickness).max(PLAYER_HEIGHT + 0.05)
    } else {
        PLAYER_HEIGHT + 0.05
    };
    envelope.max[1] = room.floor_y + height;
    if envelope.min[0] < room.x
        || envelope.max[0] > room.x + room.width
        || envelope.min[2] < room.z
        || envelope.max[2] > room.z + room.depth
    {
        return Err(
            "keep the full shell and 0.9 m entry/exit landings on the owning room floor".into(),
        );
    }
    // The same world solids used by the player include props and opening backs.
    // Remove generated tunnels from the comparison, then test the whole
    // envelope, including space to finish ducking/standing at either mouth.
    let mut obstacle_level = level.clone();
    for other in &mut obstacle_level.rooms {
        other.tunnels.clear();
    }
    for collider in obstacle_level.collision_aabbs() {
        if overlaps_solid(envelope, &collider) {
            return Err("route or landing intersects existing collision; move the endpoints or obstacle explicitly".into());
        }
    }
    tunnel_obstacles(level, tunnel, envelope)
}

fn validate_tunnel_profile(tunnel: &TunnelDef) -> Result<(), String> {
    if tunnel
        .start
        .iter()
        .chain(&tunnel.end)
        .any(|v| !v.is_finite())
        || !(0.05..=0.3).contains(&tunnel.thickness)
    {
        return Err("use finite mouth coordinates and shell thickness 0.05..0.30 m".into());
    }
    if tunnel.shape.is_arch() {
        if !(1.8..=3.0).contains(&tunnel.width) || !(2.0..=3.0).contains(&tunnel.clearance) {
            return Err("use an arch width 1.8..3 m and crown height 2..3 m".into());
        }
        let edge = tunnel.width.mul_add(0.5, PLAYER_RADIUS + 0.025);
        let facets = tunnel
            .shape
            .collision_bands(0.0, tunnel.width, tunnel.clearance);
        if super::facet_at(&facets, edge)
            .is_none_or(|facet| facet.height_at(edge) < PLAYER_HEIGHT + 0.025)
        {
            return Err("widen or raise the arch to leave standing clearance at the centre".into());
        }
    } else if !(0.9..=3.0).contains(&tunnel.width)
        || !(CROUCH_HEIGHT + 0.05..=PLAYER_HEIGHT - 0.2).contains(&tunnel.clearance)
    {
        return Err(
            "use width 0.9..3 m, crouch clearance 0.95..1.60 m and shell 0.05..0.30 m".into(),
        );
    }
    Ok(())
}

fn rect_overlaps(bounds: (f32, f32, f32, f32), envelope: ArchitectureBox) -> bool {
    bounds.0 < envelope.max[0]
        && bounds.1 > envelope.min[0]
        && bounds.2 < envelope.max[2]
        && bounds.3 > envelope.min[2]
}

fn tunnel_obstacles(
    level: &LevelDef,
    tunnel: &TunnelDef,
    envelope: ArchitectureBox,
) -> Result<(), String> {
    let surfaces = LevelSurfaces::new(level);
    for prop in &level.props {
        let bounds = prop.placement_bounds(
            surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0),
            prop.size.unwrap_or(super::PROP_FALLBACK_SIZE),
        );
        if overlaps(
            envelope,
            ArchitectureBox {
                min: bounds.min,
                max: bounds.max,
            },
        ) {
            return Err(
                "a prop's placement bounds intersect the route or landing; move it explicitly"
                    .into(),
            );
        }
    }
    for light in &level.ceiling_lights {
        let profile = crate::engine::lighting::fixture_profile(&light.fixture);
        let radius = profile.half_width.hypot(profile.half_depth);
        let y = light
            .y
            .unwrap_or_else(|| surfaces.ceiling_y_at(light.x, light.z));
        let bounds = ArchitectureBox {
            min: [light.x - radius, y - 0.4, light.z - radius],
            max: [light.x + radius, y + 0.2, light.z + radius],
        };
        if overlaps(envelope, bounds) {
            return Err("a fixture housing is too close to the route or landing; move the light or passage explicitly".into());
        }
    }
    if level
        .ramps
        .iter()
        .map(super::RampDef::bounds)
        .chain(level.stairs.iter().map(super::StairDef::bounds))
        .chain(
            level
                .floor_regions
                .iter()
                .map(super::FloorRegionDef::bounds),
        )
        .any(|r| rect_overlaps(r, envelope))
    {
        return Err("route and both landings need one level floor; ramps, stairs and floor regions are unsupported".into());
    }
    for other_room in &level.rooms {
        for other in &other_room.tunnels {
            if !std::ptr::eq(other, tunnel)
                && other
                    .pieces(other_room)
                    .iter()
                    .any(|piece| overlaps(envelope, piece.bounds))
            {
                return Err(
                    "another tunnel intersects this shell or its entry/exit landings".into(),
                );
            }
        }
        if other_room.floor_y > envelope.min[1] + 0.001
            && other_room.floor_y < envelope.max[1]
            && rect_overlaps(other_room.bounds(), envelope)
        {
            return Err(
                "an upper floor intersects the passage or standing landing clearance".into(),
            );
        }
    }
    for leaf in crate::engine::door::Doors::from_level(level).colliders() {
        let mut bounds = ArchitectureBox {
            min: [f32::INFINITY, leaf.hinge_y, f32::INFINITY],
            max: [
                f32::NEG_INFINITY,
                leaf.hinge_y + leaf.height,
                f32::NEG_INFINITY,
            ],
        };
        for (t, side) in [(0.0, -1.0), (0.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
            let (x, z) = leaf.point_at(t, side);
            bounds.min[0] = bounds.min[0].min(x);
            bounds.min[2] = bounds.min[2].min(z);
            bounds.max[0] = bounds.max[0].max(x);
            bounds.max[2] = bounds.max[2].max(z);
        }
        if overlaps(envelope, bounds) {
            return Err("a door leaf's authored pose intersects the route or landing; move the route explicitly".into());
        }
    }
    Ok(())
}

fn validate_rails(level: &LevelDef) -> Result<(), String> {
    for (i, rail) in level.guardrails.iter().enumerate() {
        if rail.path.len() > 32 || rail.path.iter().flatten().any(|v| !v.is_finite()) {
            return Err(format!(
                "Railing {}: use at most 32 finite path endpoints",
                i.saturating_add(1)
            ));
        }
        if rail.path.is_empty() {
            continue;
        }
        let runs = rail_runs(rail, level);
        if runs.is_empty() || runs.len() > 128 || runs.iter().map(|r| r.length).sum::<f32>() > 200.0
        {
            return Err(
                "Railing path is too complex; use at most 128 surface sections and 200 m total"
                    .into(),
            );
        }
        let mut start = [rail.x, rail.z];
        for end in &rail.path {
            if !(0.2..=100.0).contains(&(end[0] - start[0]).hypot(end[1] - start[1])) {
                return Err(format!(
                    "Railing {}: sections must be 0.2..100 m; remove repeated points",
                    i.saturating_add(1)
                ));
            }
            start = *end;
        }
        validate_path_fit(level, rail, &runs)?;
    }
    Ok(())
}

fn validate_path_fit(
    level: &LevelDef,
    rail: &GuardrailDef,
    runs: &[GuardrailDef],
) -> Result<(), String> {
    let surfaces = LevelSurfaces::new(level);
    for (index, run) in runs.iter().enumerate() {
        if let (_, Some(next)) = rail_neighbors(runs, index) {
            let miter = rail_miter(run, next)
                .ok_or("Railing path doubles back at a corner; choose a wider turn")?;
            if miter.abs() * super::GUARDRAIL_RAIL_WIDTH_M * 0.5
                > run.length.min(next.length) * 0.45
            {
                return Err("Railing corner is too tight for its sections; move the corner or lengthen the sections".into());
            }
        }
    }
    for run in runs {
        if run.rise().abs() > super::MAX_RAMP_SLOPE.mul_add(run.length, 0.001) {
            return Err(
                "Railing route is too steep; add a supported landing or change endpoints".into(),
            );
        }
        for step in 0..=1000_u16 {
            let at = (f32::from(step) * 0.1).min(run.length);
            let (x, z) = run.point_at(at / run.length, 0.0);
            let floor = surfaces.floor_y_at(x, z).ok_or(
                "Railing path leaves supported room floors; add a floor or move the endpoints",
            )?;
            if rail.y.is_none()
                && rail.rise.is_none()
                && (run.base_y_at(&surfaces, at / run.length) - floor).abs() > 0.46
            {
                return Err(
                    "Railing path crosses an abrupt floor change; add a corner at the landing"
                        .into(),
                );
            }
            let base = run.base_y_at(&surfaces, at / run.length);
            let roof = surfaces.ceiling_y_at(x, z);
            if surfaces.room_at(x, z).is_some_and(|r| !r.ceiling.is_open())
                && roof > base
                && roof < base + rail.height
            {
                return Err(
                    "Railing/fence height intersects the room ceiling; lower its height".into(),
                );
            }
            if at >= run.length {
                break;
            }
        }
    }
    let mut obstacles = level.clone();
    obstacles.guardrails.clear();
    let colliders = obstacles.collision_aabbs();
    if rail_collision(rail, level).iter().any(|piece| {
        colliders
            .iter()
            .any(|c| c.max_y > piece.min[1] + 0.21 && overlaps_solid(*piece, c))
    }) {
        return Err("Railing path intersects existing collision; move its path clear of walls, props and passage shells".into());
    }
    Ok(())
}
