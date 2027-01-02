//! Projected editor guides submitted through the shared engine UI pass.

use std::collections::BTreeMap;

use glam::{Mat4, Vec2, Vec3, Vec4};

use super::camera::{dimension, pixel_float};
use crate::editor::ui::Paint;
use crate::engine::font::get_white_uv;
use crate::engine::level::{LevelDef, LevelSurfaces, WallAxis, zombie_horde::ExteriorSide};
use crate::engine::render::{DrawableSize, Vertex};
use crate::engine::spatial::Aabb;

/// Cached authoring-only boxes. They never enter the level mesh or package.
pub(super) struct VolumeGuide {
    pub bounds: Aabb,
    pub color: [f32; 4],
}

pub(super) fn ladder_volumes(level: &LevelDef) -> impl Iterator<Item = VolumeGuide> + '_ {
    level.ladders.iter().map(|ladder| {
        let (x0, x1, z0, z1) = ladder.bounds();
        VolumeGuide {
            bounds: Aabb {
                min: [x0, ladder.bottom_y, z0],
                max: [x1, ladder.top_y, z1],
            },
            color: [0.42, 0.82, 1.0, 0.055],
        }
    })
}

pub(super) struct HordeGuide {
    feet: Vec3,
    window: Option<Vec3>,
}

pub(super) fn horde_spawns(level: &LevelDef) -> Vec<HordeGuide> {
    if level.zombie_horde_spawns.is_empty() {
        return Vec::new();
    }
    let surfaces = LevelSurfaces::new(level);
    let mut windows = BTreeMap::new();
    for wall in &level.walls {
        if !wall
            .openings
            .iter()
            .any(|opening| opening.horde_entry.is_some())
        {
            continue;
        }
        let (x, z) = wall.min_corner();
        for (opening, slice) in surfaces.wall_openings_at_centres(wall) {
            let Some(entry) = &opening.horde_entry else {
                continue;
            };
            let face = match entry.exterior {
                ExteriorSide::Min => 0.0,
                ExteriorSide::Max => wall.thickness(),
            };
            let along = f32::midpoint(slice.start, slice.end);
            let y = f32::midpoint(slice.bottom, slice.top);
            let point = match wall.axis() {
                WallAxis::X => Vec3::new(x + along, y, z + face),
                WallAxis::Z => Vec3::new(x + face, y, z + along),
            };
            let _previous = windows.insert(entry.id.as_str(), point);
        }
    }
    level
        .zombie_horde_spawns
        .iter()
        .map(|spawn| HordeGuide {
            feet: Vec3::from_array(spawn.position),
            window: spawn
                .entry
                .as_deref()
                .and_then(|id| windows.get(id).copied()),
        })
        .collect()
}

pub(super) fn horde_boards(level: &LevelDef, visible: impl Fn(usize) -> bool) -> Vec<VolumeGuide> {
    let surfaces = LevelSurfaces::new(level);
    let mut guides = Vec::new();
    for (index, wall) in level.walls.iter().enumerate() {
        if !visible(index)
            || !wall.openings.iter().any(|opening| {
                opening
                    .horde_entry
                    .as_ref()
                    .is_some_and(|entry| !entry.boards.is_empty())
            })
        {
            continue;
        }
        for (opening, slice) in surfaces.wall_openings_at_centres(wall) {
            let Some(entry) = &opening.horde_entry else {
                continue;
            };
            guides.extend(
                entry
                    .board_poses(wall, opening, slice)
                    .map(|pose| VolumeGuide {
                        bounds: pose.bounds(),
                        color: [1.0, 0.65, 0.28, 0.24],
                    }),
            );
        }
    }
    guides
}

pub(super) fn volumes(level: &crate::engine::level::LevelDef) -> Vec<VolumeGuide> {
    let mut result: Vec<_> = level
        .volumes
        .iter()
        .map(|volume| {
            let (x0, x1, z0, z1) = volume.bounds();
            let (bottom, top) = volume.resolved_y_bounds(level);
            VolumeGuide {
                bounds: Aabb {
                    min: [x0, bottom, z0],
                    max: [x1, top, z1],
                },
                color: if volume
                    .bindings
                    .iter()
                    .flat_map(|binding| &binding.actions)
                    .any(|action| {
                        matches!(
                            action,
                            crate::engine::level::ActionDef::SaveCheckpoint { name: _ }
                        )
                    }) {
                    [1.0, 0.75, 0.2, 0.12]
                } else {
                    [0.3, 0.9, 0.72, 0.06]
                },
            }
        })
        .collect();
    result.extend(level.fog_regions.iter().map(|fog| VolumeGuide {
        bounds: Aabb {
            min: fog.min,
            max: fog.max,
        },
        color: [0.67, 0.56, 1.0, 0.025],
    }));
    result.extend(level.ground_fog.iter().map(|fog| VolumeGuide {
        bounds: Aabb {
            min: [fog.min[0], fog.ground_y, fog.min[1]],
            max: [fog.max[0], fog.ground_y + fog.height, fog.max[1]],
        },
        color: [0.5, 0.72, 1.0, 0.025],
    }));
    result.extend(level.sound_emitters.iter().map(|sound| VolumeGuide {
        bounds: Aabb {
            min: [sound.x - 0.12, sound.y - 0.12, sound.z - 0.12],
            max: [sound.x + 0.12, sound.y + 0.12, sound.z + 0.12],
        },
        color: [0.35, 0.75, 1.0, 0.1],
    }));
    let surfaces = crate::engine::level::LevelSurfaces::new(level);
    result.extend(level.spawn_points.iter().map(|point| {
        let y = point
            .y
            .unwrap_or_else(|| surfaces.floor_y_at(point.x, point.z).unwrap_or(0.0));
        VolumeGuide {
            bounds: Aabb {
                min: [point.x - 0.2, y, point.z - 0.2],
                max: [point.x + 0.2, y + 0.4, point.z + 0.2],
            },
            color: [1.0, 0.45, 0.8, 0.06],
        }
    }));
    result
}

pub(super) struct Guides {
    vertices: Vec<Vertex>,
    matrix: Mat4,
    size: DrawableSize,
    viewport: [f32; 4],
}

impl Guides {
    pub fn new(
        matrix: Mat4,
        size: DrawableSize,
        viewport: [f32; 4],
        mut vertices: Vec<Vertex>,
    ) -> Self {
        vertices.clear();
        Self {
            vertices,
            matrix,
            size,
            viewport,
        }
    }

    pub fn grid(&mut self, camera: &super::Camera, floor: f32) {
        let height = (camera.render_camera().position.y - floor).abs();
        if self.size.is_empty() || !height.is_finite() || height < 0.001 || !self.matrix.is_finite()
        {
            return;
        }
        let reach = camera
            .distance
            .mul_add(3.0, 16.0)
            .max(height * 2.0)
            .clamp(48.0, 240.0);
        let footprint = self.grid_footprint(camera.target, floor, reach);
        if footprint.len() < 3 {
            return;
        }
        for along_x in [true, false] {
            let coordinate = |p: &Vec3| if along_x { p.z } else { p.x };
            let first = footprint
                .iter()
                .map(coordinate)
                .fold(f32::INFINITY, f32::min)
                .ceil();
            let last = footprint
                .iter()
                .map(coordinate)
                .fold(f32::NEG_INFINITY, f32::max);
            // The clipped floor spans at most 480 metres on either world axis.
            for offset in 0..=480_u16 {
                let at = first + f32::from(offset);
                if at > last {
                    break;
                }
                let mut lo = f32::INFINITY;
                let mut hi = f32::NEG_INFINITY;
                for (a, b) in footprint.iter().zip(footprint.iter().cycle().skip(1)) {
                    let start = coordinate(a);
                    let end = coordinate(b);
                    if at < start.min(end) || at > start.max(end) || (end - start).abs() < 0.000_01
                    {
                        continue;
                    }
                    let p = a.lerp(*b, (at - start) / (end - start));
                    let along = if along_x { p.x } else { p.z };
                    lo = lo.min(along);
                    hi = hi.max(along);
                }
                if lo < hi {
                    let points = [lo, hi].map(|v| {
                        if along_x {
                            Vec3::new(v, floor, at)
                        } else {
                            Vec3::new(at, floor, v)
                        }
                    });
                    let (color, width) = if at != 0.0 {
                        ([0.38, 0.48, 0.56, 0.12], 0.25)
                    } else if along_x {
                        ([0.85, 0.28, 0.23, 0.32], 0.45)
                    } else {
                        ([0.25, 0.48, 0.95, 0.32], 0.45)
                    };
                    let projected = points.map(|p| self.matrix.mul_vec4(p.extend(1.0)));
                    if projected.iter().any(|p| !p.is_finite() || p.w <= 0.000_01) {
                        continue;
                    }
                    let colors = projected.map(|p| {
                        let mut tint = color;
                        tint[3] *= (reach / p.w - 1.0).clamp(0.0, 1.0) * (height / 0.15).min(1.0);
                        tint
                    });
                    self.stroke(projected.map(|p| self.point(p)), colors, width);
                }
            }
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Clip planes use floating point matrix rows in homogeneous coordinates."
    )]
    fn grid_footprint(&self, target: Vec3, floor: f32, reach: f32) -> Vec<Vec3> {
        let [left, top, right, bottom] = self.viewport;
        let [x0, y0, x1, y1] = self.size.ui_bounds();
        let ndc_x = |x: f32| (x - x0).mul_add(2.0 / (x1 - x0), -1.0);
        let ndc_y = |y: f32| (y - y0).mul_add(-2.0 / (y1 - y0), 1.0);
        let [x, y, z, w] = self
            .matrix
            .transpose()
            .to_cols_array_2d()
            .map(Vec4::from_array);
        let mut polygon = vec![
            Vec3::new(target.x - reach, floor, target.z - reach),
            Vec3::new(target.x + reach, floor, target.z - reach),
            Vec3::new(target.x + reach, floor, target.z + reach),
            Vec3::new(target.x - reach, floor, target.z + reach),
        ];
        let mut clipped = Vec::with_capacity(10);
        // Clip before perspective division so a horizon crossing never needs an infinite ray.
        for plane in [
            z + w,
            Vec4::W * reach - w,
            x - w * ndc_x(left),
            w * ndc_x(right) - x,
            y - w * ndc_y(bottom),
            w * ndc_y(top) - y,
        ] {
            clipped.clear();
            for (a, b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
                let start = plane.dot(a.extend(1.0));
                let end = plane.dot(b.extend(1.0));
                if start >= 0.0 {
                    clipped.push(*a);
                }
                if (start >= 0.0) != (end >= 0.0) {
                    clipped.push(a.lerp(*b, start / (start - end)));
                }
            }
            std::mem::swap(&mut polygon, &mut clipped);
        }
        polygon
    }

    pub fn wall_ends(&mut self, handles: &[[f32; 3]; 2]) {
        for (i, p) in handles.iter().enumerate() {
            if let Some([x, y]) = self.project(Vec3::from_array(*p)) {
                let mut paint = Paint(&mut self.vertices);
                crate::editor::ui::rect(
                    &mut paint,
                    [x - 3.0, y - 3.0, 6.0, 6.0],
                    [0.37, 0.95, 0.8, 1.0],
                );
                crate::editor::ui::text(
                    &mut paint,
                    if i == 0 { "Start" } else { "End" },
                    x + 4.0,
                    y - 3.0,
                    [0.9, 1.0, 0.95, 1.0],
                    8,
                );
            }
        }
    }
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite validated connector guides use bounded metre-space offsets."
    )]
    pub fn duct_ports(&mut self, ports: &[crate::editor::tools::ducts::WorldPort; 2]) {
        for (port, color) in ports
            .iter()
            .zip([[0.3, 1.0, 0.5, 1.0], [1.0, 0.35, 0.7, 1.0]])
        {
            let p = port.position;
            let w = port.normal.cross(port.height);
            self.line(p, p + port.normal * 0.35, color, 1.8);
            self.line(p - port.height * 0.12, p + port.height * 0.12, color, 1.4);
            self.line(p - w * 0.12, p + w * 0.12, color, 1.4);
        }
    }

    pub fn room_edges(&mut self, handles: &[[f32; 3]; 4]) {
        for handle in handles {
            if let Some([x, y]) = self.project(Vec3::from_array(*handle)) {
                crate::editor::ui::rect(
                    &mut Paint(&mut self.vertices),
                    [x - 2.5, y - 2.5, 5.0, 5.0],
                    [1.0, 0.74, 0.2, 1.0],
                );
            }
        }
    }

    pub fn selected_floor(&mut self, handles: &[[f32; 3]; 4]) {
        let [[x0, y, _], [x1, _, _], [_, _, z0], [_, _, z1]] = *handles;
        let corners = [[x0, y, z0], [x1, y, z0], [x1, y, z1], [x0, y, z1]];
        self.face(corners, [0.1, 0.85, 0.72, 0.25]);
        for (a, b) in corners.into_iter().zip(corners.into_iter().cycle().skip(1)) {
            self.line(
                Vec3::from_array(a),
                Vec3::from_array(b),
                [0.1, 1.0, 0.84, 1.0],
                1.6,
            );
        }
    }

    pub fn selection(&mut self, bounds: Aabb) {
        self.box_lines(bounds, [1.0, 0.74, 0.2, 1.0]);
        self.selection_axes(bounds);
    }

    pub fn wall_selection(&mut self, bounds: Aabb, corners: &[Vec2; 4]) {
        let base = corners.map(|p| Vec3::new(p.x, bounds.min[1], p.y));
        let top = corners.map(|p| Vec3::new(p.x, bounds.max[1], p.y));
        self.outline(base, top, [1.0, 0.74, 0.2, 1.0]);
        self.selection_axes(bounds);
    }

    fn selection_axes(&mut self, bounds: Aabb) {
        let centre = Vec3::from_array(bounds.centre());
        for (axis, color) in [Vec3::X, Vec3::Y, Vec3::Z]
            .into_iter()
            .zip(crate::editor::ui::AXIS_COLORS)
        {
            self.axis(centre, axis, color);
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite world-space navigation guides use float offsets for x-ray visibility."
    )]
    pub fn navigation(
        &mut self,
        coverage: &[crate::editor::safety::navigation::Coverage],
        route: &[Vec3],
        start: Option<Vec3>,
        goal: Option<Vec3>,
    ) {
        for cell in coverage {
            let Vec3 { x, y, z } = cell.position;
            let h = cell.half;
            self.face(
                [
                    [x - h, y, z - h],
                    [x + h, y, z - h],
                    [x + h, y, z + h],
                    [x - h, y, z + h],
                ],
                cell.color,
            );
        }
        for pair in route.windows(2) {
            if let [first, second] = pair {
                self.line(
                    *first + Vec3::Y * 0.08,
                    *second + Vec3::Y * 0.08,
                    [1.0, 0.92, 0.3, 1.0],
                    1.3,
                );
            }
        }
        for (endpoint, color) in [(start, [0.3, 1.0, 0.5, 1.0]), (goal, [1.0, 0.35, 0.7, 1.0])] {
            if let Some(position) = endpoint {
                self.line(position, position + Vec3::Y * 0.65, color, 1.5);
                self.line(
                    position - Vec3::X * 0.18 + Vec3::Y * 0.08,
                    position + Vec3::X * 0.18 + Vec3::Y * 0.08,
                    color,
                    1.1,
                );
                self.line(
                    position - Vec3::Z * 0.18 + Vec3::Y * 0.08,
                    position + Vec3::Z * 0.18 + Vec3::Y * 0.08,
                    color,
                    1.1,
                );
            }
        }
    }

    pub fn project(&self, position: Vec3) -> Option<[f32; 2]> {
        let projected = self.matrix.mul_vec4(position.extend(1.0));
        if projected.w <= 0.000_01 || projected.z + projected.w <= 0.0 {
            return None;
        }
        let point = self.point(projected);
        let [left, top, right, bottom] = self.viewport;
        (point.x >= left && point.x < right && point.y >= top && point.y < bottom)
            .then_some(point.to_array())
    }

    /// Translucent x-ray guides keep non-rendering gameplay volumes visible
    /// while authoring. Clip every face to the viewport and near plane.
    pub fn volume(&mut self, guide: &VolumeGuide) {
        let [x0, y0, z0] = guide.bounds.min;
        let [x1, y1, z1] = guide.bounds.max;
        for face in [
            [[x0, y0, z0], [x1, y0, z0], [x1, y1, z0], [x0, y1, z0]],
            [[x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1]],
            [[x0, y0, z0], [x0, y0, z1], [x0, y1, z1], [x0, y1, z0]],
            [[x1, y0, z0], [x1, y0, z1], [x1, y1, z1], [x1, y1, z0]],
            [[x0, y0, z0], [x1, y0, z0], [x1, y0, z1], [x0, y0, z1]],
            [[x0, y1, z0], [x1, y1, z0], [x1, y1, z1], [x0, y1, z1]],
        ] {
            self.face(face, guide.color);
        }
        let [r, g, b, _] = guide.color;
        self.box_lines(guide.bounds, [r, g, b, 0.65]);
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite clipped projected guide vertices use floating point interpolation."
    )]
    fn face(&mut self, face: [[f32; 3]; 4], color: [f32; 4]) {
        let projected: Vec<_> = face
            .into_iter()
            .map(|point| self.matrix * Vec3::from_array(point).extend(1.0))
            .collect();
        let mut near_clipped = Vec::new();
        for (first, second) in projected
            .iter()
            .zip(projected.iter().cycle().skip(1))
            .take(projected.len())
        {
            let first_distance = first.z + first.w;
            let second_distance = second.z + second.w;
            if first_distance > 0.0 {
                near_clipped.push(*first);
            }
            if (first_distance > 0.0) != (second_distance > 0.0) {
                near_clipped
                    .push(first.lerp(*second, first_distance / (first_distance - second_distance)));
            }
        }
        let mut polygon: Vec<_> = near_clipped
            .into_iter()
            .filter(|point| point.w > 0.000_01)
            .map(|point| self.point(point))
            .collect();
        let [left, top, right, bottom] = self.viewport;
        for (axis, edge, greater) in [
            (0_usize, left, true),
            (0, right, false),
            (1, top, true),
            (1, bottom, false),
        ] {
            let mut clipped = Vec::new();
            let coordinate = |point: Vec2| if axis == 0 { point.x } else { point.y };
            for (first, second) in polygon
                .iter()
                .zip(polygon.iter().cycle().skip(1))
                .take(polygon.len())
            {
                let start = coordinate(*first) - edge;
                let end = coordinate(*second) - edge;
                let inside = if greater { start >= 0.0 } else { start <= 0.0 };
                let next_inside = if greater { end >= 0.0 } else { end <= 0.0 };
                if inside {
                    clipped.push(*first);
                }
                if inside != next_inside {
                    clipped.push(first.lerp(*second, start / (start - end)));
                }
            }
            polygon = clipped;
        }
        let Some(first) = polygon.first() else {
            return;
        };
        let uv = get_white_uv();
        for (second, third) in polygon.iter().skip(1).zip(polygon.iter().skip(2)) {
            for point in [first, second, third] {
                self.vertices
                    .push(Vertex::new([point.x, point.y, 0.0], color, [uv[0], uv[1]]));
            }
        }
    }

    pub fn landing_marker(&mut self, point: Vec3) {
        let [x, y, z] = point.to_array();
        self.box_lines(
            Aabb {
                min: [x - 0.15, y, z - 0.15],
                max: [x + 0.15, y + 0.2, z + 0.15],
            },
            [1.0, 0.79, 0.28, 1.0],
        );
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "The viewport marker uses world-space floating point vector offsets."
    )]
    pub fn player_start(&mut self, eye: Vec3, yaw: f32) {
        use crate::engine::collision::PLAYER_RADIUS;
        let color = [0.43, 1.0, 0.78, 0.9];
        let feet = eye - Vec3::Y * (crate::game::EYE_HEIGHT - 0.025);
        let forward = Vec3::new(yaw.sin(), 0.0, -yaw.cos());
        let side = forward.cross(Vec3::Y);
        let point = |segment: u8| {
            let angle = f32::from(segment) * std::f32::consts::TAU / 24.0;
            feet + PLAYER_RADIUS * (forward * angle.cos() + side * angle.sin())
        };
        for segment in 0..24_u8 {
            self.line(point(segment), point(segment.saturating_add(1)), color, 1.6);
        }
        let arrow = feet + forward * 0.95;
        self.line(feet, arrow, color, 2.6);
        for side_offset in [-0.2, 0.2] {
            self.line(
                arrow,
                arrow - forward * 0.28 + side * side_offset,
                color,
                2.6,
            );
        }
        self.line(feet, eye, [0.43, 1.0, 0.78, 0.48], 1.4);
        self.line(eye, eye + forward * 0.3, color, 1.8);
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "The viewport marker uses world-space floating point vector offsets."
    )]
    pub fn horde_spawn(&mut self, guide: &HordeGuide) {
        let color = if guide.window.is_some() {
            [0.85, 0.57, 1.0, 1.0]
        } else {
            [1.0, 0.67, 0.22, 1.0]
        };
        let start = guide.feet + Vec3::Y * 0.55;
        self.line(guide.feet, start, color, 1.5);
        self.line(
            guide.feet - Vec3::X * 0.16,
            guide.feet + Vec3::X * 0.16,
            color,
            1.5,
        );
        self.line(
            guide.feet - Vec3::Z * 0.16,
            guide.feet + Vec3::Z * 0.16,
            color,
            1.5,
        );
        if let Some(window) = guide.window {
            let direction = window - start;
            let base = window - direction.normalize_or_zero() * direction.length().min(0.38) * 0.65;
            let wing = direction.cross(Vec3::Y).normalize_or_zero() * 0.13;
            self.line(start, window, color, 1.5);
            self.line(base + wing, window, color, 1.5);
            self.line(base - wing, window, color, 1.5);
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Arrowheads and contact markers use finite world-space vector offsets."
    )]
    pub fn ascent(&mut self, guide: &super::AscentGuide) {
        let [entry, base, top, exit] = guide.path;
        let route = [1.0, 0.92, 0.38, 1.0];
        let warning = [1.0, 0.34, 0.24, 1.0];
        self.line(entry, base, route, 1.7);
        self.line(base, top, route, 1.7);
        self.line(top, exit, route, 1.7);
        let forward = (exit - top).normalize_or_zero();
        let side = forward.cross(Vec3::Y);
        for sign in [-1.0_f32, 1.0] {
            self.line(
                exit,
                exit - forward * 0.24 + side * (0.15 * sign),
                route,
                2.0,
            );
        }
        for (point, attached) in [entry, exit].into_iter().zip(guide.attached) {
            let color = if attached {
                [0.32, 1.0, 0.7, 1.0]
            } else {
                warning
            };
            self.line(point - side * 0.26, point + side * 0.26, color, 2.0);
            self.line(point, point + Vec3::Y * 0.32, color, 1.7);
        }
        if let Some(point) = guide.obstruction {
            let head = point + Vec3::Y * crate::engine::collision::PLAYER_HEIGHT;
            self.line(point, head, warning, 2.0);
            self.line(head - side * 0.24, head + side * 0.24, warning, 2.0);
        }
    }

    pub fn diagnostic(&mut self, bounds: Aabb, surfaces: &[[[f32; 3]; 3]], ready: bool) {
        let (outline, edges) = if ready {
            ([0.26, 0.88, 0.57, 1.0], [0.4, 1.0, 0.68, 1.0])
        } else {
            ([1.0, 0.25, 0.3, 1.0], [1.0, 0.3, 0.45, 1.0])
        };
        self.box_lines(bounds, outline);
        for triangle in surfaces {
            for (first, second) in triangle.iter().zip(triangle.iter().cycle().skip(1)).take(3) {
                self.line(
                    Vec3::from_array(*first),
                    Vec3::from_array(*second),
                    edges,
                    1.2,
                );
            }
        }
    }

    fn box_lines(&mut self, bounds: Aabb, color: [f32; 4]) {
        let [x0, y0, z0] = bounds.min;
        let [x1, y1, z1] = bounds.max;
        let bottom = [
            Vec3::new(x0, y0, z0),
            Vec3::new(x1, y0, z0),
            Vec3::new(x1, y0, z1),
            Vec3::new(x0, y0, z1),
        ];
        let top = [
            Vec3::new(x0, y1, z0),
            Vec3::new(x1, y1, z0),
            Vec3::new(x1, y1, z1),
            Vec3::new(x0, y1, z1),
        ];
        self.outline(bottom, top, color);
    }

    fn outline(&mut self, bottom: [Vec3; 4], top: [Vec3; 4], color: [f32; 4]) {
        for ring in [bottom, top] {
            for (start, end) in ring
                .into_iter()
                .zip(ring.into_iter().cycle().skip(1))
                .take(4)
            {
                self.line(start, end, color, 0.65);
            }
        }
        for (start, end) in bottom.into_iter().zip(top) {
            self.line(start, end, color, 0.65);
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Guide axis positions use finite floating point vectors."
    )]
    fn axis(&mut self, origin: Vec3, direction: Vec3, color: [f32; 4]) {
        self.line(origin, origin + direction, color, 0.9);
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Projection, near clipping and guide width use finite floating point vectors."
    )]
    fn line(&mut self, start: Vec3, end: Vec3, color: [f32; 4], width: f32) {
        let mut first = self.matrix * start.extend(1.0);
        let mut second = self.matrix * end.extend(1.0);
        let near_first = first.z + first.w;
        let near_second = second.z + second.w;
        if near_first <= 0.0 && near_second <= 0.0 {
            return;
        }
        if near_first <= 0.0 {
            first = first.lerp(second, near_first / (near_first - near_second));
        }
        if near_second <= 0.0 {
            second = second.lerp(first, near_second / (near_second - near_first));
        }
        let Some(segment) = clip(self.point(first), self.point(second), self.viewport) else {
            return;
        };
        self.stroke(segment.into(), [color; 2], width);
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Guide widths and endpoints use finite floating point vectors."
    )]
    fn stroke(&mut self, [a, b]: [Vec2; 2], [start, end]: [[f32; 4]; 2], width: f32) {
        let delta = b - a;
        if !delta.is_finite() || delta.length_squared() < 0.000_1 {
            return;
        }
        let side = Vec2::new(-delta.y, delta.x).normalize() * width * 0.5;
        let uv = get_white_uv();
        for (position, color) in [
            (a - side, start),
            (b - side, end),
            (b + side, end),
            (a - side, start),
            (b + side, end),
            (a + side, start),
        ] {
            self.vertices.push(Vertex::new(
                [position.x, position.y, 0.0],
                color,
                [uv[0], uv[1]],
            ));
        }
    }

    fn point(&self, clip: Vec4) -> Vec2 {
        let viewport = self.size.ui_viewport();
        Vec2::new(
            ((clip.x / clip.w + 1.0) * dimension(self.size.width))
                .mul_add(0.5, -pixel_float(viewport.x))
                * 480.0
                / pixel_float(viewport.width).max(1.0),
            ((1.0 - clip.y / clip.w) * dimension(self.size.height))
                .mul_add(0.5, -pixel_float(viewport.y))
                * 272.0
                / pixel_float(viewport.height).max(1.0),
        )
    }

    pub fn finish(self) -> Vec<Vertex> {
        self.vertices
    }
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "Screen clipping interpolates finite floating point positions."
)]
fn clip(start: Vec2, end: Vec2, viewport: [f32; 4]) -> Option<(Vec2, Vec2)> {
    let delta = end - start;
    let mut low = 0.0_f32;
    let mut high = 1.0_f32;
    let [left, top, right, bottom] = viewport;
    for (p, q) in [
        (-delta.x, start.x - left),
        (delta.x, right - start.x),
        (-delta.y, start.y - top),
        (delta.y, bottom - start.y),
    ] {
        if p.abs() < 0.000_001 {
            if q < 0.0 {
                return None;
            }
        } else if p < 0.0 {
            low = low.max(q / p);
        } else {
            high = high.min(q / p);
        }
    }
    (low <= high).then_some((start + delta * low, start + delta * high))
}
