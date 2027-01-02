//! Local top/front outlines. Work is bounded by the primitive and point limits.

use crate::editor::tools::physical::Draft;
use crate::editor::tools::physical::shape::Primitive;
use crate::editor::ui::{self, ACCENT, INK, MUTED, Paint};
use crate::engine::font::get_white_uv;
use crate::engine::render::Vertex;

type Point = [f32; 2];

fn project([x, y, z]: [f32; 3], side: bool) -> Point {
    [x, if side { -y } else { z }]
}

fn outline(shape: Primitive<'_>, origin: [f32; 3], side: bool) -> Vec<Point> {
    let [x, y] = project(origin, side);
    let rectangle = |width: f32, height: f32| {
        vec![
            [x - width, y - height],
            [x + width, y - height],
            [x + width, y + height],
            [x - width, y + height],
        ]
    };
    match shape {
        Primitive::Box(half) => {
            let [w, h] = project(half, side);
            rectangle(w, h.abs())
        }
        Primitive::Cylinder(height, radius) if side => rectangle(radius, height),
        Primitive::Sphere(radius) | Primitive::Cylinder(_, radius) => (0_u16..32)
            .map(|i| {
                let (sin, cos) = (f32::from(i) * std::f32::consts::TAU / 32.0).sin_cos();
                [radius.mul_add(cos, x), radius.mul_add(sin, y)]
            })
            .collect(),
        Primitive::Hull(points) => {
            let vertices = points
                .iter()
                .map(|point| {
                    let [dx, dy] = project(*point, side);
                    [x + dx, y + dy]
                })
                .collect();
            convex_envelope(vertices)
        }
    }
}

fn convex_envelope(mut points: Vec<Point>) -> Vec<Point> {
    fn half(points: impl Iterator<Item = Point>) -> Vec<Point> {
        let mut edge: Vec<Point> = Vec::new();
        for [x, y] in points {
            while let [.., [ax, ay], [bx, by]] = edge.as_slice() {
                if (bx - ax) * (y - ay) > (by - ay) * (x - ax) {
                    break;
                }
                let _interior = edge.pop();
            }
            edge.push([x, y]);
        }
        let _duplicate = edge.pop();
        edge
    }
    points.sort_unstable_by(|[ax, ay], [bx, by]| ax.total_cmp(bx).then_with(|| ay.total_cmp(by)));
    points.dedup();
    let mut lower = half(points.iter().copied());
    lower.extend(half(points.iter().rev().copied()));
    lower
}

fn segment(v: &mut Paint<'_>, [start_x, start_y]: Point, [end_x, end_y]: Point, color: [f32; 4]) {
    let length = (end_x - start_x).hypot(end_y - start_y);
    if length <= f32::EPSILON {
        return;
    }
    let dx = (end_y - start_y) * 0.45 / length;
    let dy = (start_x - end_x) * 0.45 / length;
    let [white_u, white_v, _, _] = get_white_uv();
    let start_left = [start_x - dx, start_y - dy, 0.0];
    let end_left = [end_x - dx, end_y - dy, 0.0];
    let end_right = [end_x + dx, end_y + dy, 0.0];
    let start_right = [start_x + dx, start_y + dy, 0.0];
    for pos in [
        start_left,
        end_left,
        end_right,
        start_left,
        end_right,
        start_right,
    ] {
        v.0.push(Vertex {
            pos,
            color,
            uv: [white_u, white_v],
            ..Vertex::UNLIT
        });
    }
}

pub(super) fn draw(v: &mut Paint<'_>, draft: &Draft) {
    ui::rect(v, [336.0, 51.0, 128.0, 93.0], [0.075, 0.09, 0.115, 1.0]);
    let Ok(bounds) = draft.model.bounds() else {
        return;
    };
    let Ok(body) = draft.body() else { return };
    let side = draft.side_view;
    let center = bounds.center().to_array();
    let boxed = Primitive::Box(bounds.half().to_array());
    let mut paths = vec![(outline(boxed, center, side), MUTED)];
    let mut selected = None;
    if let Ok(parts) = draft.parts() {
        for (i, part) in parts.iter().enumerate() {
            let color = if i == draft.part {
                ACCENT
            } else {
                [0.5, 0.65, 0.9, 1.0]
            };
            paths.push((
                outline(Primitive::from(&part.shape), part.offset, side),
                color,
            ));
        }
    } else if body.motion.is_movable() || body.shape.is_some() {
        paths.push((
            outline(draft.primitive().unwrap_or(boxed), center, side),
            ACCENT,
        ));
    }
    if let Ok(points) = draft.points()
        && let Some(point) = points.get(draft.point)
    {
        let [cx, cy] = project(draft.part().map_or(center, |part| part.offset), side);
        let [px, py] = project(*point, side);
        selected = Some([cx + px, cy + py]);
    }
    let mut left = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    let mut top = f32::INFINITY;
    let mut bottom = f32::NEG_INFINITY;
    for [x, y] in paths
        .iter()
        .flat_map(|(path, _)| path.iter().copied())
        .chain(selected)
    {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        left = left.min(x);
        right = right.max(x);
        top = top.min(y);
        bottom = bottom.max(y);
    }
    let scale = (116.0 / (right - left)).min(81.0 / (bottom - top));
    if !scale.is_finite() || scale <= 0.0 {
        return;
    }
    let screen = |[x, y]: Point| {
        [
            (x - left.midpoint(right)).mul_add(scale, 400.0),
            (y - top.midpoint(bottom)).mul_add(scale, 97.5),
        ]
    };
    for (path, color) in paths {
        for (a, b) in path.iter().zip(path.iter().cycle().skip(1)) {
            segment(v, screen(*a), screen(*b), color);
        }
    }
    if let Some(point) = selected {
        let [x, y] = screen(point);
        ui::rect(v, [x - 1.8, y - 1.8, 3.6, 3.6], INK);
    }
}
