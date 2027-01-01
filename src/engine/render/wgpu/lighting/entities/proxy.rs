//! Fit a capsule and a coarse convex mesh to each substantial joint once.
//! Mesh corners retain original vertex indices, including blended skin weights.

use super::Shape;
use crate::engine::gltf::{PropModel, PropSkin};
use crate::engine::level::LevelSurfaces;
use crate::engine::render::common::character::Character;
use crate::engine::spatial::Aabb;
use glam::{Mat3, Vec3, Vec3Swizzles};

pub(super) const PARTS: usize = 24;
pub(super) const CORNERS: usize = 10;
const MIN_PART: f32 = 0.035;

fn extent(bounds: Aabb) -> f32 {
    let [x, y, z] = bounds.min;
    let [right, top, back] = bounds.max;
    (right - x).max(top - y).max(back - z)
}

// Small bones still contribute their skinned outline. Merge nearby tips
// (e.g. fingers) into the closest substantial ancestor in the bind pose.
// Determine ownership before moving points so joint order cannot affect it.
fn group_tips(groups: &mut [Vec<(u16, Vec3)>], skin: &PropSkin, scale: f32) {
    let mut owners = vec![None; skin.nodes.len()];
    for (slot, (&node, points)) in skin.joints.iter().zip(groups.iter()).enumerate() {
        let bounds = points
            .iter()
            .fold(Aabb::EMPTY, |b, (_, p)| b.expanded(p.to_array()));
        if extent(bounds) >= MIN_PART * scale
            && let Some(owner) = owners.get_mut(usize::from(node))
        {
            *owner = Some((slot, bounds));
        }
    }
    for (slot, &node) in skin.joints.iter().enumerate() {
        let chain = std::iter::successors(Some(node), |&i| skin.nodes.get(usize::from(i))?.parent);
        let Some((parent, bounds)) = chain
            .take(4)
            .find_map(|i| owners.get(usize::from(i)).copied().flatten())
        else {
            continue;
        };
        if slot != parent
            && let Ok([tips, base]) = groups.get_disjoint_mut([slot, parent])
        {
            let low = Vec3::from(bounds.min);
            let high = Vec3::from(bounds.max);
            if tips
                .iter()
                .all(|(_, p)| p.distance(p.clamp(low, high)) <= 0.06 * scale)
            {
                base.append(tips);
            }
        }
    }
}

struct Part {
    joint: usize,
    ends: [Vec3; 2],
    radius: f32,
    corners: [u16; CORNERS],
    foot: bool,
    attachment: Option<Attachment>,
}

// Connect only adjacent parts of the rig. A narrow shoulder or elbow
// can disappear when two independently fitted hulls both trim the seam.
struct Attachment {
    joint: usize,
    point: Vec3,
    width: f32,
}

pub(in crate::engine::render::wgpu) struct Proxy(Vec<Part>);

impl Proxy {
    pub(in crate::engine::render::wgpu) fn new(model: &PropModel) -> Self {
        let Some(skin) = &model.skin else {
            return Self(Vec::new());
        };
        let mut groups = vec![Vec::new(); skin.joints.len()];
        let mut bounds = Aabb::EMPTY;
        for (index, ((vertex, joints), weights)) in model
            .vertices
            .iter()
            .zip(&model.joints)
            .zip(&model.weights)
            .enumerate()
        {
            bounds.expand(vertex.pos);
            if let Some((&joint, _)) = joints
                .iter()
                .zip(weights)
                .filter(|(_, w)| **w > 0.0)
                .max_by(|a, b| a.1.total_cmp(b.1))
                && let Some(group) = groups.get_mut(usize::from(joint))
                && let Ok(i) = u16::try_from(index)
            {
                group.push((i, Vec3::from(vertex.pos)));
            }
        }
        let scale = extent(bounds);
        group_tips(&mut groups, skin, scale);
        let mut parts: Vec<_> = groups
            .iter()
            .enumerate()
            .filter_map(|(joint, points)| {
                let node = skin.nodes.get(usize::from(*skin.joints.get(joint)?))?;
                let name = node.name.to_ascii_lowercase();
                let foot = name.contains("foot") || name.contains("paw");
                Part::fit(joint, points, scale, foot)
            })
            .collect();
        // Suppress finger-sized fragments first on rigs with many small bones.
        parts.sort_by(|a, b| {
            b.foot
                .cmp(&a.foot)
                .then_with(|| b.area().total_cmp(&a.area()))
        });
        parts.truncate(PARTS);
        for i in 0..parts.len() {
            let Some(child) = parts.get(i).filter(|p| !p.foot) else {
                continue;
            };
            let Some(parent) = skin
                .joints
                .get(child.joint)
                .and_then(|&node| skin.nodes.get(usize::from(node)))
                .and_then(|node| node.parent)
            else {
                continue;
            };
            let Some(base) = parts
                .iter()
                .find(|p| skin.joints.get(p.joint) == Some(&parent))
            else {
                continue;
            };
            if let Some((attachment, reverse)) = child.connect(base)
                && let Some(part) = parts.get_mut(i)
            {
                part.attachment = Some(attachment);
                if reverse {
                    part.ends.reverse();
                }
            }
        }
        Self(parts)
    }

    pub(super) fn pose(
        &self,
        actor: &Character,
        surfaces: &LevelSurfaces<'_>,
        index: u32,
        shapes: &mut Vec<Shape>,
    ) {
        for part in &self.0 {
            let Some(delta) = actor.animator().joint_delta(part.joint) else {
                continue;
            };
            let matrix = actor.transform().mul_mat4(&delta);
            let [a, b] = part.ends.map(|p| matrix.transform_point3(p));
            let radius = part.radius * matrix.x_axis.truncate().length();
            if !a.is_finite() || !b.is_finite() || !radius.is_finite() || radius <= 0.0 {
                continue;
            }
            let corners = part.corners.map(|i| actor.posed_vertex(i).unwrap_or(a));
            if part.foot {
                let centre = a.midpoint(b);
                let sole = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
                if let Some(y) = surfaces.floor_under(centre.x, centre.z, sole + 0.065) {
                    let lift = (sole - y).max(0.0);
                    let weight = (1.0 - lift / (radius * 5.0).clamp(0.14, 0.32)).max(0.0);
                    if weight > 0.0 {
                        let on_floor = |p: Vec3| Vec3::new(p.x, y, p.z);
                        shapes.push(Shape::sole(
                            index,
                            on_floor(a),
                            on_floor(b),
                            lift.mul_add(0.45, radius * 1.6),
                            weight,
                        ));
                    }
                }
            }
            shapes.push(Shape {
                a: a.to_array(),
                b: b.to_array(),
                index,
                radius,
                hull: corners.map(|p| p.to_array()),
                kind: if part.foot { Shape::FOOT } else { Shape::BODY },
                weight: 1.0,
                join: part
                    .attachment
                    .as_ref()
                    .and_then(|link| {
                        let parent = actor.animator().joint_delta(link.joint)?;
                        let point = actor
                            .transform()
                            .transform_point3(parent.transform_point3(link.point));
                        let width = radius * link.width;
                        (point.is_finite() && point.distance(a) < 6.0 * width)
                            .then(|| point.extend(width).to_array())
                    })
                    .unwrap_or_default(),
            });
        }
    }
}

impl Part {
    // Pair the proximal tip with an interior point on the parent. A
    // genuinely separated accessory must never grow a long connecting bar.
    fn connect(&self, parent: &Self) -> Option<(Attachment, bool)> {
        let [p, q] = parent.ends;
        let direction = Vec3::new(q.x - p.x, q.y - p.y, q.z - p.z).try_normalize();
        let closest = |tip: Vec3| {
            let t = direction.map_or(0.0, |axis| {
                ((axis.dot(tip) - axis.dot(p)) / p.distance(q)).clamp(0.0, 1.0)
            });
            p.lerp(q, t)
        };
        let [a, b] = self.ends;
        let [first, second] = self.ends.map(closest);
        let reverse = b.distance_squared(second) < a.distance_squared(first);
        let (tip, centre) = if reverse { (b, second) } else { (a, first) };
        let distance = tip.distance(centre);
        if distance < parent.radius * 0.55 || distance > self.radius.mul_add(2.4, parent.radius) {
            return None;
        }
        let point = centre.lerp(tip, 0.42 * parent.radius / distance);
        Some((
            Attachment {
                joint: parent.joint,
                point,
                width: 0.88 * self.radius.min(parent.radius) / self.radius,
            },
            reverse,
        ))
    }

    fn area(&self) -> f32 {
        let [a, b] = self.ends;
        self.radius * (a.distance(b) + self.radius)
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite floating-point frame and covariance math uses glam operators, with guarded normalization and division."
    )]
    fn fit(joint: usize, points: &[(u16, Vec3)], scale: f32, foot: bool) -> Option<Self> {
        let mut bounds = Aabb::EMPTY;
        for &(_, p) in points {
            bounds.expand(p.to_array());
        }
        if bounds.is_empty() {
            return None;
        }
        let size = Vec3::from(bounds.max) - Vec3::from(bounds.min);
        if size.max_element() < MIN_PART * scale {
            return None;
        }
        // Power iteration follows the long axis even on a diagonal bind pose.
        let centre = Vec3::from(bounds.centre());
        let mut covariance = Mat3::ZERO;
        for &(_, p) in points {
            let v = p - centre;
            covariance += Mat3::from_cols(v * v.x, v * v.y, v * v.z);
        }
        let mut axis = if size.x >= size.y.max(size.z) {
            Vec3::X
        } else if size.y >= size.z {
            Vec3::Y
        } else {
            Vec3::Z
        };
        for _ in 0..5_u8 {
            axis = (covariance * axis).try_normalize()?;
        }
        let (u, v) = axis.any_orthonormal_pair();
        let frame = Mat3::from_cols(axis, u, v);
        let local = |p| frame.transpose() * (p - centre);
        let mut extent = Aabb::EMPTY;
        for &(_, p) in points {
            extent.expand(local(p).to_array());
        }
        let half = (Vec3::from(extent.max) - Vec3::from(extent.min)) * 0.5;
        let radius = (half.yz().element_sum() * 0.45).max(0.004 * scale);
        let mid = centre + frame * Vec3::from(extent.centre());
        let arm = axis * radius.mul_add(-0.8, half.x).max(0.0);
        // Eight diagonal supports give the hull its taper. Retain both
        // poles as well, so rounded heads and elbows keep their full span.
        let corners = std::array::from_fn(|i| {
            let sign = |bit| if i & bit == 0 { -1.0 } else { 1.0 };
            let direction = match i {
                8 => axis,
                9 => -axis,
                _ => frame * (Vec3::new(sign(1), sign(2), sign(4)) / half.max(Vec3::splat(1e-6))),
            };
            points
                .iter()
                .max_by(|a, b| a.1.dot(direction).total_cmp(&b.1.dot(direction)))
                .map_or(0, |p| p.0)
        });
        Some(Self {
            joint,
            ends: [mid - arm, mid + arm],
            radius,
            corners,
            foot,
            attachment: None,
        })
    }
}
