//! Fit the opaque pieces of a rigid mesh once, independently of its collider.
//! Cluster triangles spatially so material seams don't split boards and a
//! connected mesh can still have openings between its legs or a hooked end.

use super::Shape;
use crate::engine::materials::AlphaMode;
use crate::engine::render::common::{Vertex, dynamic::DynamicMesh};
use crate::engine::spatial::Aabb;
use bytemuck::Zeroable;
use glam::{Mat4, Vec3};
use std::sync::Arc;

#[cfg(test)]
#[path = "../../../../tests/rigid_shadows.rs"]
mod tests;

pub(super) const PARTS: usize = 12;

#[derive(Clone)]
pub(in crate::engine::render::wgpu) struct Rigid(Arc<[Part]>);

// A replacement can have the same pose and bounds but a different silhouette.
// Retain the fitted geometry until the last receiver has left the cache.
impl PartialEq for Rigid {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

enum Part {
    Solid {
        centre: Vec3,
        half: Vec3,
        section: Section,
    },
    Link {
        start: Vec3,
        end: Vec3,
        radius: f32,
    },
}

enum Section {
    Box,
    Cylinder(usize),
    Ellipsoid,
}

impl Rigid {
    pub(in crate::engine::render::wgpu) fn new(mesh: &DynamicMesh) -> Self {
        let opaque = mesh.submeshes.iter().filter_map(|part| {
            if part.alpha.mode != AlphaMode::Opaque || part.alpha.opacity <= 0.0 {
                return None;
            }
            let start = usize::try_from(part.first_index).ok()?;
            let count = usize::try_from(part.index_count).ok()?;
            mesh.indices.get(start..start.checked_add(count)?)
        });
        let triangles = opaque
            .flat_map(|indices| indices.as_chunks::<3>().0)
            .filter_map(|face| {
                let [Some(a), Some(b), Some(c)] = face.map(|i| mesh.vertices.get(usize::from(i)))
                else {
                    return None;
                };
                Some(Aabb::EMPTY.expanded(a.pos).expanded(b.pos).expanded(c.pos))
            });
        let mut faces: Vec<_> = triangles.collect();
        let mut pieces = simplify(&mut faces);
        let curve = refine(&mut pieces, &faces);
        let solids = pieces
            .into_iter()
            .map(|bounds| Part::fit(bounds, &mesh.vertices));
        let links = curve.iter().flat_map(|(slices, axis)| {
            slices
                .array_windows()
                .take_while(|[_, b]| !b.is_empty())
                .map(move |&[a, b]| Part::link(a, b, *axis))
        });
        Self(solids.chain(links).collect())
    }

    pub(super) fn place(&self, model: Mat4, index: u32, shapes: &mut Vec<Shape>) {
        for part in self.0.iter() {
            let (centre, half, section) = match part {
                Part::Solid {
                    centre,
                    half,
                    section,
                } => (model.transform_point3(*centre), half, section),
                Part::Link { start, end, radius } => {
                    shapes.push(Shape {
                        index,
                        a: model.transform_point3(*start).to_array(),
                        b: model.transform_point3(*end).to_array(),
                        radius: *radius * model.x_axis.truncate().length(),
                        kind: Shape::BODY,
                        ..Shape::zeroed()
                    });
                    continue;
                }
            };
            let mut axes = [
                model.transform_vector3(Vec3::new(half.x, 0.0, 0.0)),
                model.transform_vector3(Vec3::new(0.0, half.y, 0.0)),
                model.transform_vector3(Vec3::new(0.0, 0.0, half.z)),
            ];
            let kind = match section {
                Section::Box => Shape::RIGID,
                Section::Cylinder(longitudinal) => {
                    // The first two axes span the round section in the shader.
                    axes.swap(2, *longitudinal);
                    Shape::CYLINDER
                }
                Section::Ellipsoid => Shape::ELLIPSOID,
            };
            let mut hull = [[0.0; 3]; super::proxy::CORNERS];
            let mut radius = 0.0_f32;
            for (dst, axis) in hull.iter_mut().zip(axes) {
                *dst = axis.to_array();
                radius += axis.length_squared();
            }
            shapes.push(Shape {
                index,
                a: centre.to_array(),
                b: centre.to_array(),
                radius: radius.sqrt(),
                kind,
                hull,
                ..Shape::zeroed()
            });
        }
    }
}

// Surface area estimates mean projected area. Volume penalizes filling a void
// between thin plates. Normalize to keep decisions independent of model units.
fn cost(bounds: Aabb, scale: f32) -> f32 {
    let [x, y, z] = bounds.min;
    let [right, top, back] = bounds.max;
    let dx = (right - x) / scale;
    let dy = (top - y) / scale;
    let dz = (back - z) / scale;
    let area = dx.mul_add(dy + dz, dy * dz);
    0.4_f32.mul_add(area, 0.001_f32.mul_add(dx + dy + dz, dx * dy * dz))
}

fn simplify(faces: &mut [Aabb]) -> Vec<Aabb> {
    const CANDIDATES: usize = 32;
    let whole = faces.iter().fold(Aabb::EMPTY, |a, b| a.union(b));
    let [left, bottom, front] = whole.min;
    let [right, top, back] = whole.max;
    let scale = (right - left).max(top - bottom).max(back - front);
    if !scale.is_finite() || scale <= 0.0 {
        return Vec::new();
    }
    // Seed with large surfaces. Absorb adjacent faces when the new box
    // occupies no more space. Limit the later pair search on dense meshes.
    faces.sort_unstable_by(|a, b| cost(*b, scale).total_cmp(&cost(*a, scale)));
    let mut parts: Vec<Aabb> = Vec::with_capacity(CANDIDATES);
    for &face in faces.iter() {
        let full = parts.len() == CANDIDATES;
        let growth = |piece: &Aabb| cost(piece.union(&face), scale) - cost(*piece, scale);
        if let Some(best) = parts
            .iter_mut()
            .min_by(|a, b| growth(a).total_cmp(&growth(b)))
            && (full || growth(best) <= cost(face, scale) + 0.000_002)
        {
            *best = best.union(&face);
        } else {
            parts.push(face);
        }
    }
    while parts.len() > 1 {
        let mut best = None;
        let mut increase = f32::INFINITY;
        for (i, a) in parts.iter().enumerate() {
            for (j, b) in parts.iter().enumerate().take(i) {
                let sum = cost(*a, scale) + cost(*b, scale);
                let combined = a.union(b);
                let penalty = (cost(combined, scale) - sum) / (sum.sqrt() + 0.025);
                if penalty < increase {
                    increase = penalty;
                    best = Some((i, j, combined));
                }
            }
        }
        if parts.len() <= PARTS && increase > 0.002 {
            break;
        }
        let Some((i, j, combined)) = best else { break };
        if let Some(dst) = parts.get_mut(j) {
            *dst = combined;
        }
        let _merged = parts.swap_remove(i);
    }
    // A closed shell of planks often costs more than a single solid.
    if parts.len() > PARTS
        || cost(whole, scale) <= parts.iter().map(|p| cost(*p, scale)).sum::<f32>()
    {
        parts.clear();
        parts.push(whole);
    }
    parts
}

// Spend spare slots on the part with the largest empty side profile.
// A straight shaft gains nothing from this, but a bent handle or hook
// can recover its curve. Clip the triangle bounds so adjacent slices meet.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Finite model-space projections onto a unit axis and bounded slice fractions."
)]
fn refine(parts: &mut Vec<Aabb>, faces: &[Aabb]) -> Option<([Aabb; 8], Vec3)> {
    let spare = PARTS.saturating_sub(parts.len());
    if spare == 0 {
        return None;
    }
    let count = u8::try_from(spare.saturating_add(1).min(8)).unwrap_or(1);
    let mut best = None;
    let mut saved = 0.0;
    for (index, part) in parts.iter().enumerate() {
        let low = Vec3::from(part.min);
        let high = Vec3::from(part.max);
        let size = high - low;
        let Some(&axis) = Vec3::AXES.get(size.max_position()) else {
            continue;
        };
        let profile = |span: Vec3| span.dot(axis) * span.dot(Vec3::ONE - axis);
        let area = profile(size);
        if area <= saved {
            continue;
        }
        let mut slices = [Aabb::EMPTY; 8];
        let step = size.dot(axis) / f32::from(count);
        for face in faces {
            let start = Vec3::from(face.min);
            let end = Vec3::from(face.max);
            if start.cmplt(low).any() || end.cmpgt(high).any() {
                continue;
            }
            let from = start.dot(axis);
            let to = end.dot(axis);
            for (slice, bin) in slices.iter_mut().zip(0..count) {
                let edge = step.mul_add(f32::from(bin), low.dot(axis));
                if from > edge + step || to < edge {
                    continue;
                }
                slice.expand((start + axis * (edge - from).max(0.0)).to_array());
                slice.expand((end - axis * (to - edge - step).max(0.0)).to_array());
            }
        }
        let used: f32 = slices
            .iter()
            .filter(|b| !b.is_empty())
            .map(|b| profile(Vec3::from(b.max) - Vec3::from(b.min)))
            .sum();
        if used > 0.0 && used < area * 0.85 && area - used > saved {
            saved = area - used;
            best = Some((index, slices, axis, step));
        }
    }
    let (index, slices, axis, step) = best?;
    let _replaced = parts.swap_remove(index);
    let used = slices.iter().take(usize::from(count));
    // Adjacent cuts in a thin curve would each fade to half strength
    // at their seam. Round links follow the centreline continuously.
    let compact = count >= 3
        && used.clone().all(|slice| {
            let size = Vec3::from(slice.max) - Vec3::from(slice.min);
            size.min_element() > step * 0.45 && size.max_element() < step * 3.5
        });
    if compact
        && slices
            .array_windows()
            .take(usize::from(count.saturating_sub(1)))
            .all(|[a, b]| {
                let forward = Vec3::from(b.min) - Vec3::from(a.max);
                let reverse = Vec3::from(a.min) - Vec3::from(b.max);
                forward.max(reverse).max_element() <= step * 0.0001
            })
    {
        return Some((slices, axis));
    }
    parts.extend(used.copied().filter(|slice| !slice.is_empty()));
    None
}

impl Part {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Project finite model-space widths perpendicular to the slicing axis."
    )]
    fn link(a: Aabb, b: Aabb, axis: Vec3) -> Self {
        let radius = |section: Aabb| {
            let size = Vec3::from(section.max) - Vec3::from(section.min);
            // The wider dimension includes travel along the bend.
            let cross = size * (Vec3::ONE - axis);
            (cross.element_sum() - cross.max_element()) * 0.5
        };
        Self::Link {
            start: a.centre().into(),
            end: b.centre().into(),
            radius: f32::midpoint(radius(a), radius(b)),
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Model-space float normalization uses a positive lower bound for flat pieces."
    )]
    fn fit(bounds: Aabb, vertices: &[Vertex]) -> Self {
        let centre = Vec3::from(bounds.centre());
        let half = (Vec3::from(bounds.max) - Vec3::from(bounds.min)) * 0.5;
        let mut radial = Vec3::ZERO;
        let mut distance = 0.0_f32;
        let extent = half.max(Vec3::splat(1e-6));
        for vertex in vertices {
            let d = (Vec3::from(vertex.pos) - centre).abs();
            if d.cmple(half + Vec3::splat(1e-6)).all() {
                let v = d / extent;
                let total = v.length_squared();
                radial = radial.max(Vec3::splat(total) - v * v);
                distance = distance.max(total);
            }
        }
        // In normalized coordinates a cylinder fits a unit circle across
        // one axis, a ball fits it across all three, a box reaches sqrt(2).
        let section = if distance == 0.0 {
            Section::Box
        } else if distance <= 1.15 {
            Section::Ellipsoid
        } else if radial.min_element() <= 1.15 {
            Section::Cylinder(radial.min_position())
        } else {
            Section::Box
        };
        Self::Solid {
            centre,
            half,
            section,
        }
    }
}
