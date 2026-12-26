//! One immutable, bounded surface hierarchy per static mesh or body.
//!
//! Gameplay queries and the live GPU packer use the same alpha, material
//! and source-triangle identities. Geometry can be shared across instances.

mod alpha;
mod bvh;
pub(in crate::engine) mod tracing;

pub use alpha::{TransportAlphaSurface, TransportTextureAddress};

/// Minimum normal offset, equal to four single-precision rounding steps at
/// unit scale.
///
/// Actual receivers scale this bound with their world coordinates.
/// This is numerical separation, not a geometric centimetre-sized displacement.
pub const SURFACE_OFFSET_M: f32 = 4.0 * f32::EPSILON;

/// No metric dead zone: even a sub-millimetre neighbouring stair face blocks.
/// The double-precision intersection excludes only non-positive distances.
pub const RAY_EPS_M: f32 = 0.0;

/// Largest number of triangles a transport scene may contain.
///
/// The level format's own vertex budget keeps real content far below this; the
/// bound exists so a malformed asset cannot make the BVH build allocate
/// unbounded memory.
pub const MAX_TRANSPORT_TRIANGLES: usize = 4_194_304;

/// Triangles per BVH leaf.
const BVH_LEAF_TRIANGLES: usize = 4;

/// Depth cap of the BVH recursion, so a pathological triangle soup cannot
/// recurse without bound.
const BVH_MAX_DEPTH: u32 = 40;

/// One triangle of the transport scene, in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransportTriangle {
    /// First corner.
    pub p0: [f32; 3],
    /// Second corner.
    pub p1: [f32; 3],
    /// Third corner.
    pub p2: [f32; 3],
    /// Geometric normal, normalized and pointing away from the solid.
    pub normal: [f32; 3],
    /// Transformed vertex normals used by the material shader. Geometry and
    /// ray separation retain `normal`; diffuse integration interpolates these.
    pub shading_normals: [[f32; 3]; 3],
    /// Diffuse albedo in `0..=1`, already multiplied by the texture's average
    /// colour.
    pub albedo: [f32; 3],
    /// True when a ray passes straight through this triangle and it
    /// contributes no bounce albedo.
    /// Water transmits light to the geometry underneath it.
    pub transmissive: bool,
}

impl TransportTriangle {
    /// Builds a triangle, rejecting a degenerate or non-finite one.
    #[must_use]
    pub fn new(p0: [f32; 3], p1: [f32; 3], p2: [f32; 3], albedo: [f32; 3]) -> Option<Self> {
        if !p0
            .iter()
            .chain(p1.iter())
            .chain(p2.iter())
            .chain(albedo.iter())
            .all(|v| v.is_finite())
        {
            return None;
        }
        let e1 = sub(p1, p0);
        let e2 = sub(p2, p0);
        let cross = cross3(e1, e2);
        let area = length(cross);
        if !area.is_finite() || area <= 1.0e-12 {
            return None;
        }
        let normal = scale(cross, 1.0 / area);
        let clamped_albedo = [
            albedo[0].clamp(0.0, 1.0),
            albedo[1].clamp(0.0, 1.0),
            albedo[2].clamp(0.0, 1.0),
        ];
        Some(Self {
            p0,
            p1,
            p2,
            normal,
            shading_normals: [normal; 3],
            albedo: clamped_albedo,
            transmissive: false,
        })
    }

    /// Marks this triangle transmissive (or solid) in builder form.
    ///
    /// See [`TransportTriangle::transmissive`]; triangles start solid.
    #[must_use]
    pub const fn with_transmissive(mut self, transmissive: bool) -> Self {
        self.transmissive = transmissive;
        self
    }

    /// Retains valid transformed shading normals, falling back geometrically
    /// for a missing/degenerate import. Shadow geometry stays unchanged.
    #[must_use]
    pub fn with_shading_normals(mut self, normals: [[f32; 3]; 3]) -> Self {
        self.shading_normals = normals.map(|normal| normalize_or(normal, self.normal));
        self
    }
}

/// Runtime surfaces and the leaf order shared by CPU and GPU traversal.
pub struct TransportScene {
    triangles: Vec<TransportTriangle>,
    /// Alpha coverage belongs to the authored material; geometry stays compact.
    surface_alpha: Vec<Option<TransportAlphaSurface>>,
    /// Material identities reference the runtime emission table.
    surface_materials: Vec<u32>,
    /// Material radiance and controller identity, independent of lamp intensity.
    emissions: std::collections::BTreeMap<u32, tracing::Emission>,
    /// Ray-tree nodes containing Blend surfaces, for a sparse throughput walk.
    blend_nodes: Vec<bool>,
    /// Ray kernels need corners and identity, rather than shading/material data.
    /// Packed leaf data avoids chasing the larger shading/material records.
    ray_triangles: Vec<RayTriangle>,
    ray_nodes: Vec<BvhNode>,
}

impl std::fmt::Debug for TransportScene {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransportScene")
            .field("triangles", &self.triangles.len())
            .field("nodes", &self.ray_nodes.len())
            .finish_non_exhaustive()
    }
}

/// Compact leaf geometry. Surface data remains in authored order.
struct RayTriangle {
    corners: [[f32; 3]; 3],
    surface: u32,
    transmissive: bool,
}

/// One BVH node: a bounds box and either a leaf range or a child index.
#[derive(Clone, Copy, Debug)]
struct BvhNode {
    min: [f32; 3],
    max: [f32; 3],
    /// First entry of this node's range in [`TransportScene::order`].
    first: u32,
    /// Leaf triangle count; `0` for an interior node.
    count: u32,
    /// Right child index for an interior node.
    right: u32,
}

impl TransportScene {
    /// Construct one hierarchy after validating geometry and material factors.
    #[must_use]
    pub fn new(triangles: Vec<TransportTriangle>) -> Option<Self> {
        if triangles.len() > MAX_TRANSPORT_TRIANGLES
            || triangles.iter().any(|triangle| {
                TransportTriangle::new(triangle.p0, triangle.p1, triangle.p2, triangle.albedo)
                    .is_none()
                    || !triangle.normal.iter().all(|value| value.is_finite())
                    || (length(triangle.normal) - 1.0).abs() > 1.0e-4
                    || triangle.shading_normals.iter().any(|normal| {
                        !normal.iter().all(|value| value.is_finite())
                            || (length(*normal) - 1.0).abs() > 1.0e-4
                    })
                    || triangle
                        .albedo
                        .iter()
                        .any(|value| !(0.0..=1.0).contains(value))
            })
        {
            return None;
        }
        let hierarchy_started = std::time::Instant::now();
        let count = triangles.len();
        let centroids: Vec<[f32; 3]> = triangles
            .iter()
            .map(|triangle| scale(add(add(triangle.p0, triangle.p1), triangle.p2), 1.0 / 3.0))
            .collect();
        let (ray_nodes, ray_order) = bvh::build(&triangles, &centroids);
        let ray_triangles = ray_order
            .into_iter()
            .map(|index| {
                let triangle = triangles.get(usize::try_from(index).ok()?)?;
                Some(RayTriangle {
                    corners: [triangle.p0, triangle.p1, triangle.p2],
                    surface: index,
                    transmissive: triangle.transmissive,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        crate::engine::logging::info(format_args!(
            "[transport-structure] triangles={count} ray_bvh_ms={:.3}",
            hierarchy_started.elapsed().as_secs_f64() * 1_000.0_f64
        ));
        Some(Self {
            triangles,
            surface_alpha: Vec::new(),
            surface_materials: Vec::new(),
            emissions: std::collections::BTreeMap::new(),
            blend_nodes: Vec::new(),
            ray_triangles,
            ray_nodes,
        })
    }

    /// Attach one scene-local authored material identity per triangle. A
    #[must_use]
    pub fn with_surface_materials(mut self, identities: Vec<u32>) -> Option<Self> {
        if identities.len() != self.triangles.len() {
            return None;
        }
        self.surface_materials = identities;
        Some(self)
    }

    /// Number of triangles in the scene.
    #[must_use]
    pub const fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// True when the straight segment `a -> b` crosses any triangle.
    ///
    /// Every positive-distance blocker counts at the origin. Only the far
    /// endpoint has a floating-point reconstruction allowance, so an emitter
    /// lying on its own face does not shadow itself after ray normalization.
    #[must_use]
    pub fn occluded(&self, a: [f32; 3], b: [f32; 3]) -> bool {
        ShadowSegment::between(a, b)
            .is_some_and(|ray| self.any_hit(ray.origin, ray.direction, ray.limit))
    }

    /// Any triangle hit along `origin + t * direction` for `t` in
    /// `(RAY_EPS_M, max_t)`.
    fn any_hit(&self, origin: [f32; 3], direction: [f32; 3], max_t: f32) -> bool {
        if self.ray_nodes.is_empty() {
            return false;
        }
        let Some(ray) = PreparedRay::new(origin, direction) else {
            return false;
        };
        let inv = [
            safe_inverse(direction[0]),
            safe_inverse(direction[1]),
            safe_inverse(direction[2]),
        ];
        let mut stack: [u32; 64] = [0; 64];
        let mut depth = 0_usize;
        let Some(first) = self.ray_nodes.first() else {
            return false;
        };
        if ray_slab_entry(first, origin, inv, max_t, ray.parallel).is_none() {
            return false;
        }
        let mut node_index = 0_u32;
        while let Some(node) = self
            .ray_nodes
            .get(usize::try_from(node_index).unwrap_or(usize::MAX))
        {
            if node.count > 0 {
                let start = usize::try_from(node.first).unwrap_or(usize::MAX);
                let end = start.saturating_add(usize::try_from(node.count).unwrap_or(usize::MAX));
                for triangle in self.ray_triangles.get(start..end).unwrap_or_default() {
                    if triangle.transmissive {
                        continue;
                    }
                    if let Some(t) = ray.corners(triangle.corners)
                        && t > RAY_EPS_M
                        && t < max_t
                        && alpha::blocks(
                            &self.surface_alpha,
                            triangle.surface,
                            triangle.corners,
                            || ray.point_at(t),
                        )
                    {
                        return true;
                    }
                }
            } else {
                let left = node.first;
                let right = node.right;
                let left_entry = self
                    .ray_nodes
                    .get(usize::try_from(left).unwrap_or(usize::MAX))
                    .and_then(|child| ray_slab_entry(child, origin, inv, max_t, ray.parallel));
                let right_entry = self
                    .ray_nodes
                    .get(usize::try_from(right).unwrap_or(usize::MAX))
                    .and_then(|child| ray_slab_entry(child, origin, inv, max_t, ray.parallel));
                if let (Some(left_t), Some(right_t)) = (left_entry, right_entry) {
                    let (near, far) = if left_t <= right_t {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    if depth >= stack.len() {
                        // The stack is sized for the depth cap; falling back to
                        // a full scan keeps a deepest-level miss correct rather
                        // than silently unshadowed.
                        return self.linear_any_hit(origin, direction, max_t);
                    }
                    if let Some(slot) = stack.get_mut(depth) {
                        *slot = far;
                    }
                    depth = depth.saturating_add(1);
                    node_index = near;
                    continue;
                }
                if left_entry.is_some() {
                    node_index = left;
                    continue;
                }
                if right_entry.is_some() {
                    node_index = right;
                    continue;
                }
            }
            if depth == 0 {
                break;
            }
            depth = depth.saturating_sub(1);
            node_index = stack.get(depth).copied().unwrap_or(0);
        }
        false
    }

    /// The nearest triangle hit along `origin + t * direction`, with its
    /// distance and index.
    ///
    /// Equal-distance hits use the lowest original surface ordinal. This
    /// stays deterministic when the BVH build order changes.
    #[must_use]
    pub fn intersect(&self, origin: [f32; 3], direction: [f32; 3]) -> Option<(f32, usize)> {
        let ray = PreparedRay::new(origin, direction)?;
        let inv = [
            safe_inverse(direction[0]),
            safe_inverse(direction[1]),
            safe_inverse(direction[2]),
        ];
        let nodes = &self.ray_nodes;
        let triangles = &self.ray_triangles;
        let surface_alpha = &self.surface_alpha;
        let mut best: Option<(f32, usize)> = None;
        let mut stack: [(u32, f32); 64] = [(0, 0.0); 64];
        let mut depth = 0_usize;
        let mut node_index = 0_u32;
        let mut entry_t = ray.node_entry(nodes.first()?, origin, inv, f32::INFINITY)?;
        while let Some(node) = nodes.get(usize::try_from(node_index).unwrap_or(usize::MAX)) {
            let limit = best.map_or(f32::INFINITY, |(distance, _)| {
                // Slabs round subtraction/reciprocal/multiplication in f32;
                // triangles round only after evaluating the distance in f64.
                // Expand traversal to discover ties, never accepted geometry.
                (0_i32..8_i32).fold(distance, |value, _| value.next_up())
            });
            if entry_t > limit {
                // fall through to the pop below
            } else if node.count > 0 {
                let start = usize::try_from(node.first).unwrap_or(usize::MAX);
                let end = start.saturating_add(usize::try_from(node.count).unwrap_or(usize::MAX));
                for triangle in triangles.get(start..end).unwrap_or_default() {
                    if triangle.transmissive {
                        continue;
                    }
                    if let Some(t) = ray.corners(triangle.corners)
                        && t > RAY_EPS_M
                        && alpha::blocks(surface_alpha, triangle.surface, triangle.corners, || {
                            ray.point_at(t)
                        })
                    {
                        let surface = usize::try_from(triangle.surface).ok()?;
                        if best.is_none_or(|(distance, index)| {
                            t < distance || (t.to_bits() == distance.to_bits() && surface < index)
                        }) {
                            best = Some((t, surface));
                        }
                    }
                }
            } else {
                // Visit the nearer child first so the best hit prunes sooner.
                let left = node.first;
                let right = node.right;
                let left_entry = nodes
                    .get(usize::try_from(left).unwrap_or(usize::MAX))
                    .and_then(|child| ray.node_entry(child, origin, inv, limit));
                let right_entry = nodes
                    .get(usize::try_from(right).unwrap_or(usize::MAX))
                    .and_then(|child| ray.node_entry(child, origin, inv, limit));
                match (left_entry, right_entry) {
                    (Some(left_t), Some(right_t)) => {
                        let (near, near_t, far, far_t) = if left_t <= right_t {
                            (left, left_t, right, right_t)
                        } else {
                            (right, right_t, left, left_t)
                        };
                        if depth >= stack.len() {
                            break;
                        }
                        if let Some(slot) = stack.get_mut(depth) {
                            *slot = (far, far_t);
                        }
                        depth = depth.saturating_add(1);
                        entry_t = near_t;
                        node_index = near;
                        continue;
                    }
                    (Some(left_t), None) => {
                        entry_t = left_t;
                        node_index = left;
                        continue;
                    }
                    (None, Some(right_t)) => {
                        entry_t = right_t;
                        node_index = right;
                        continue;
                    }
                    (None, None) => {}
                }
            }
            if depth == 0 {
                break;
            }
            depth = depth.saturating_sub(1);
            (node_index, entry_t) = stack.get(depth).copied().unwrap_or((0, 0.0));
        }
        best
    }

    /// Exact immutable triangle selected by the alpha-aware runtime ray query.
    #[must_use]
    pub fn hit_triangle(&self, index: usize) -> Option<&TransportTriangle> {
        self.triangles.get(index)
    }

    /// Fallback full scan used only when the traversal stack saturates.
    fn linear_any_hit(&self, origin: [f32; 3], direction: [f32; 3], max_t: f32) -> bool {
        let Some(ray) = PreparedRay::new(origin, direction) else {
            return false;
        };
        self.triangles.iter().enumerate().any(|(index, triangle)| {
            !triangle.transmissive
                && ray.triangle(triangle).is_some_and(|t| {
                    t > RAY_EPS_M
                        && t < max_t
                        && alpha::blocks(
                            &self.surface_alpha,
                            u32::try_from(index).unwrap_or(u32::MAX),
                            [triangle.p0, triangle.p1, triangle.p2],
                            || ray.point_at(t),
                        )
                })
        })
    }
}

/// Tight SAH bounds must round traversal intervals outward: subtraction,
/// reciprocal and multiplication each round in f32. Four machine epsilons
/// cover both endpoint errors and padding rounding. Exactly parallel axes
/// constrain only origin containment, never the distance interval. Triangle
/// acceptance and world geometry are unchanged.
#[expect(
    clippy::suboptimal_flops,
    reason = "Conservative slab padding retains the existing separately rounded extent and endpoint."
)]
fn ray_slab_entry(
    node: &BvhNode,
    origin: [f32; 3],
    inverse: [f32; 3],
    max_t: f32,
    parallel: [bool; 3],
) -> Option<f32> {
    let mut t_min = 0.0_f32;
    let mut t_max = if max_t.is_finite() {
        max_t + max_t.abs() * (4.0 * f32::EPSILON)
    } else {
        max_t
    };
    for ((((o, inv), min), max), is_parallel) in origin
        .into_iter()
        .zip(inverse)
        .zip(node.min)
        .zip(node.max)
        .zip(parallel)
    {
        if is_parallel {
            if o < min || o > max {
                return None;
            }
            continue;
        }
        let mut near = (min - o) * inv;
        let mut far = (max - o) * inv;
        if near > far {
            std::mem::swap(&mut near, &mut far);
        }
        if far.is_finite() {
            far += far.abs() * (4.0 * f32::EPSILON);
        }
        t_min = t_min.max(near);
        t_max = t_max.min(far);
        if t_min > t_max {
            return None;
        }
    }
    Some(t_min.max(0.0))
}

/// Finite segment with a rounding allowance at its endpoint.
#[derive(Clone, Copy)]
struct ShadowSegment {
    origin: [f32; 3],
    direction: [f32; 3],
    limit: f32,
}

impl ShadowSegment {
    #[expect(
        clippy::suboptimal_flops,
        reason = "The endpoint guard preserves the CPU segment's separate rounding before subtraction."
    )]
    fn between(origin: [f32; 3], endpoint: [f32; 3]) -> Option<Self> {
        let direction = sub(endpoint, origin);
        let distance = length(direction);
        if !distance.is_finite() || distance <= RAY_EPS_M {
            return None;
        }
        let unit = scale(direction, 1.0 / distance);
        let endpoint_scale = endpoint
            .iter()
            .fold(distance.max(1.0), |scale, value| scale.max(value.abs()));
        let limit = distance - SURFACE_OFFSET_M * endpoint_scale;
        (limit > 0.0).then_some(Self {
            origin,
            direction: unit,
            limit,
        })
    }
}

/// Double-sided watertight ray/triangle test. Translate before projecting onto
/// the dominant ray axis, then evaluate the three oriented edge functions in
/// f64. Shared edges use the same products in reverse order in either triangle,
/// avoiding cracks and f32 cancellation on long, oblique rays. No barycentric
/// epsilon expands geometry and no fixed distance discards nearby blockers.
/// Projection state shared by all triangle tests along one ray.
struct PreparedRay {
    origin: [f64; 3],
    direction: [f32; 3],
    parallel: [bool; 3],
    dominant: usize,
    horizontal: usize,
    vertical: usize,
    depth: f64,
    shear_x: f64,
    shear_y: f64,
}

impl PreparedRay {
    #[inline]
    fn node_entry(
        &self,
        node: &BvhNode,
        origin: [f32; 3],
        inverse: [f32; 3],
        limit: f32,
    ) -> Option<f32> {
        ray_slab_entry(node, origin, inverse, limit, self.parallel)
    }

    fn new(origin: [f32; 3], direction: [f32; 3]) -> Option<Self> {
        let dominant = if direction[0].abs() > direction[1].abs() {
            if direction[0].abs() > direction[2].abs() {
                0
            } else {
                2
            }
        } else if direction[1].abs() > direction[2].abs() {
            1
        } else {
            2
        };
        let depth = f64::from(*direction.get(dominant)?);
        if depth.abs() <= f64::MIN_POSITIVE || !depth.is_finite() {
            return None;
        }
        let horizontal = dominant.saturating_add(1) % 3;
        let vertical = horizontal.saturating_add(1) % 3;
        Some(Self {
            origin: origin.map(f64::from),
            direction,
            parallel: direction.map(|component| component == 0.0),
            dominant,
            horizontal,
            vertical,
            depth,
            shear_x: f64::from(*direction.get(horizontal)?) / depth,
            shear_y: f64::from(*direction.get(vertical)?) / depth,
        })
    }

    fn triangle(&self, triangle: &TransportTriangle) -> Option<f32> {
        self.corners([triangle.p0, triangle.p1, triangle.p2])
    }

    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        reason = "Validated ray positions intentionally return to the f32 geometry domain for coverage interpolation."
    )]
    fn point_at(&self, distance: f32) -> [f32; 3] {
        let advance =
            |direction, origin| f64::from(direction).mul_add(f64::from(distance), origin) as f32;
        [
            advance(self.direction[0], self.origin[0]),
            advance(self.direction[1], self.origin[1]),
            advance(self.direction[2], self.origin[2]),
        ]
    }

    #[expect(
        clippy::suboptimal_flops,
        reason = "Watertight edge and distance tests depend on separate rounding of products and their ordered sums."
    )]
    fn corners(&self, corners: [[f32; 3]; 3]) -> Option<f32> {
        let project = |point: [f32; 3]| {
            let translated = [
                f64::from(point[0]) - self.origin[0],
                f64::from(point[1]) - self.origin[1],
                f64::from(point[2]) - self.origin[2],
            ];
            let dominant = *translated.get(self.dominant)?;
            Some([
                *translated.get(self.horizontal)? - self.shear_x * dominant,
                *translated.get(self.vertical)? - self.shear_y * dominant,
                dominant,
            ])
        };
        let [first, second, third] = corners;
        let a = project(first)?;
        let b = project(second)?;
        let c = project(third)?;
        let edge_a = c[0] * b[1] - c[1] * b[0];
        let edge_b = a[0] * c[1] - a[1] * c[0];
        let edge_c = b[0] * a[1] - b[1] * a[0];
        if (edge_a < 0.0_f64 || edge_b < 0.0_f64 || edge_c < 0.0_f64)
            && (edge_a > 0.0_f64 || edge_b > 0.0_f64 || edge_c > 0.0_f64)
        {
            return None;
        }
        let determinant = edge_a + edge_b + edge_c;
        if determinant.abs() <= f64::MIN_POSITIVE {
            return None;
        }
        // Preserve the baseline's f64 divisions and accumulation order. Depth
        // divisions are unnecessary for triangles rejected by the edge test.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::as_conversions,
            reason = "The intersection intentionally rounds the f64 reference calculation to f32; non-finite results are rejected immediately below."
        )]
        let distance = ((edge_a * (a[2] / self.depth)
            + edge_b * (b[2] / self.depth)
            + edge_c * (c[2] / self.depth))
            / determinant) as f32;
        if !distance.is_finite() {
            return None;
        }
        if distance.abs() < f32::MIN_POSITIVE && determinant * self.depth > 0.0 {
            Some(f32::MIN_POSITIVE)
        } else {
            Some(distance)
        }
    }
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn scale(v: [f32; 3], factor: f32) -> [f32; 3] {
    [v[0] * factor, v[1] * factor, v[2] * factor]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[2].mul_add(b[2], a[1].mul_add(b[1], a[0] * b[0]))
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1].mul_add(b[2], -(a[2] * b[1])),
        a[2].mul_add(b[0], -(a[0] * b[2])),
        a[0].mul_add(b[1], -(a[1] * b[0])),
    ]
}

fn length(v: [f32; 3]) -> f32 {
    dot(v, v).sqrt()
}

fn normalize_or(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len = length(v);
    if len.is_finite() && len > 1.0e-6 {
        scale(v, 1.0 / len)
    } else {
        fallback
    }
}

fn safe_inverse(value: f32) -> f32 {
    if value.abs() <= 1.0e-20 {
        if value.is_sign_negative() {
            -1.0e20
        } else {
            1.0e20
        }
    } else {
        1.0 / value
    }
}
