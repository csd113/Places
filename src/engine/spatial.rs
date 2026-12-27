//! Coarse spatial partitioning and view-frustum culling for static geometry.
//!
//! The renderer submits one draw per material range, so without culling a
//! camera pointed away from a prop field would still pay almost the full vertex
//! cost of invisible geometry. This module provides the two pieces that
//! prevent that: a world-space axis-aligned bounding box per render batch, and
//! a conservative box/frustum intersection test.
//!
//! The partitioning is deliberately simple — a uniform X/Z grid, no Y
//! subdivision, no hierarchy, no occlusion queries, nothing beyond what the
//! batch draw path reads. A cell is a column of space that covers the full height of
//! whatever stands in it, which stays correct for elevated rooms, gable
//! ceilings and recessed floors: `LevelSurfaces` supplies the vertical extent,
//! and batching only needs the X/Z footprint. Rooms stacked at the same X/Z
//! share a cell, so they share draw ranges; that is a batching granularity
//! limit, not a correctness one.
//!
//! Everything here is `no_std`-friendly pure math plus one `HashMap`-backed
//! builder; nothing allocates per frame.

use std::collections::HashMap;
use std::hash::Hash;

/// The axis-aligned half-extents of a yaw-rotated rectangle, in `(x, z)`.
///
/// Covers every rotated corner for collision, targeting, and navigation bounds.
#[must_use]
pub(crate) fn rotated_half_extents(
    half_width: f32,
    half_depth: f32,
    rotation_degrees: f32,
) -> (f32, f32) {
    let (sin, cos) = rotation_degrees.to_radians().sin_cos();
    let abs_sin = sin.abs();
    let abs_cos = cos.abs();
    (
        half_width.mul_add(abs_cos, half_depth * abs_sin),
        half_width.mul_add(abs_sin, half_depth * abs_cos),
    )
}

/// World-space axis-aligned bounding box.
///
/// There is deliberately no derived `Default`: `[0.0; 3]` for both corners is a
/// degenerate box *at the origin*, which would silently make every bounds
/// computation include the world origin and make culling far weaker than it
/// looks. The neutral element is [`Aabb::EMPTY`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

impl Default for Aabb {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Aabb {
    /// The empty box: min above max, so any point expands it to a real box.
    pub const EMPTY: Self = Self {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    /// A box containing exactly one point (non-finite input is ignored).
    #[must_use]
    pub fn from_point(point: [f32; 3]) -> Self {
        Self::EMPTY.expanded(point)
    }

    /// Grows the box (in place) to contain `point`. Non-finite coordinates are
    /// ignored so a malformed level cannot poison a batch's bounds into NaN and
    /// make it disappear or, worse, always pass the frustum test.
    pub fn expand(&mut self, point: [f32; 3]) {
        for ((min, max), value) in self
            .min
            .iter_mut()
            .zip(self.max.iter_mut())
            .zip(point.iter())
        {
            if value.is_finite() {
                *min = min.min(*value);
                *max = max.max(*value);
            }
        }
    }

    /// `expand` in builder form.
    #[must_use]
    pub fn expanded(mut self, point: [f32; 3]) -> Self {
        self.expand(point);
        self
    }

    /// Smallest box containing both inputs.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let mut result = *self;
        result.expand(other.min);
        result.expand(other.max);
        result
    }

    /// True when no finite point was ever added.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.min
            .iter()
            .zip(self.max.iter())
            .any(|(min, max)| min > max)
    }

    #[must_use]
    pub const fn centre(&self) -> [f32; 3] {
        [
            f32::midpoint(self.min[0], self.max[0]),
            f32::midpoint(self.min[1], self.max[1]),
            f32::midpoint(self.min[2], self.max[2]),
        ]
    }
}

/// World-space bounds of a local-space box placed by `transform`.
///
/// For each world axis, select the extreme contribution of each local axis
/// before adding them in the same order as `Mat4::transform_point3`. This
/// gives the eight-corner bounds even for mirrored and sheared poses, without
/// rounding a thin box inward through a centre/extent conversion.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Affine interval endpoints use floating-point vector arithmetic only."
)]
pub fn transform_bounds(local: &Aabb, transform: &glam::Mat4) -> Aabb {
    let [x0, y0, z0] = local.min;
    let [x1, y1, z1] = local.max;
    let (xa, xb) = (transform.x_axis * x0, transform.x_axis * x1);
    let (ya, yb) = (transform.y_axis * y0, transform.y_axis * y1);
    let (za, zb) = (transform.z_axis * z0, transform.z_axis * z1);
    let low = (xa.min(xb) + ya.min(yb) + za.min(zb) + transform.w_axis).truncate();
    let high = (xa.max(xb) + ya.max(yb) + za.max(zb) + transform.w_axis).truncate();
    if low.is_finite() && high.is_finite() {
        return Aabb {
            min: low.to_array(),
            max: high.to_array(),
        };
    }
    // Preserve expand's per-coordinate handling of empty or overflowing boxes.
    let mut bounds = Aabb::EMPTY;
    for x in [local.min[0], local.max[0]] {
        for y in [local.min[1], local.max[1]] {
            for z in [local.min[2], local.max[2]] {
                let point = transform.transform_point3(glam::Vec3::new(x, y, z));
                bounds.expand([point.x, point.y, point.z]);
            }
        }
    }
    bounds
}

/// Conservative overlap with the convex hull of a finite emitter and a receiver
/// region. A blocker between receiver lattice rays still intersects this hull.
///
/// Degenerate point/plane boxes are valid. Invalid bounds fail closed, and mere
/// boundary contact counts as overlap; callers own source-owner exclusions and
/// the open receiver/source endpoint contract. This performs no allocation.
#[must_use]
pub fn finite_light_region_overlaps(source: Aabb, receivers: Aabb, blocker: Aabb) -> bool {
    let (Some(emitter), Some(targets), Some(obstacle)) = (
        LightRegionBox::new(source),
        LightRegionBox::new(receivers),
        LightRegionBox::new(blocker),
    ) else {
        return true;
    };
    let separates = |axis| {
        let emitter_interval = emitter.project(axis);
        let receiver_interval = targets.project(axis);
        let hull_interval = LightProjection {
            min: emitter_interval.min.min(receiver_interval.min),
            max: emitter_interval.max.max(receiver_interval.max),
            magnitude: emitter_interval.magnitude.max(receiver_interval.magnitude),
        };
        !hull_interval.overlaps(obstacle.project(axis))
    };
    if LIGHT_REGION_AXES.into_iter().any(separates) {
        return false;
    }
    // A shared supporting plane of two axis-aligned boxes contains a box edge.
    // Projected matching-sign corners supply its linking edge; crossing that
    // edge with the remaining world axis supplies the sloping plane normal.
    // Any tested axis is safe: only disjoint support intervals reject a box.
    for (axis, corners) in [
        (glam::DVec3::X, [0_u8, 2, 4, 6]),
        (glam::DVec3::Y, [0_u8, 1, 4, 5]),
        (glam::DVec3::Z, [0_u8, 1, 2, 3]),
    ] {
        for corner in corners {
            let target = targets.corner(corner);
            let start = emitter.corner(corner);
            let link = glam::DVec3::new(target.x - start.x, target.y - start.y, target.z - start.z);
            if separates(link.cross(axis)) {
                return false;
            }
        }
    }
    true
}

/// Conservative overlap with a receiver box swept toward a distant source.
///
/// `incoming` points from receivers toward that source; its magnitude
/// does not affect the result. No arbitrary far endpoint clips the prism.
///
/// Invalid bounds or a non-finite/zero direction fail closed. Boundary contact
/// counts as overlap; endpoint and source-owner exclusions remain the caller's
/// responsibility. The six separating-axis tests allocate nothing.
#[must_use]
pub fn directional_light_region_overlaps(
    incoming: [f32; 3],
    receivers: Aabb,
    blocker: Aabb,
) -> bool {
    let (Some(targets), Some(obstacle)) =
        (LightRegionBox::new(receivers), LightRegionBox::new(blocker))
    else {
        return true;
    };
    if !incoming.iter().all(|component| component.is_finite())
        || !incoming.iter().any(|component| *component != 0.0)
    {
        return true;
    }
    let direction = glam::DVec3::from_array(incoming.map(f64::from));
    let separates = |axis: glam::DVec3| {
        let mut prism = targets.project(axis);
        let drift = axis.dot(direction);
        if drift > 0.0_f64 {
            prism.max = f64::INFINITY;
        } else if drift < 0.0_f64 {
            prism.min = f64::NEG_INFINITY;
        }
        !prism.overlaps(obstacle.project(axis))
    };
    !LIGHT_REGION_AXES
        .into_iter()
        .chain(LIGHT_REGION_AXES.map(|axis| direction.cross(axis)))
        .any(separates)
}

const LIGHT_REGION_AXES: [glam::DVec3; 3] = [glam::DVec3::X, glam::DVec3::Y, glam::DVec3::Z];

#[derive(Clone, Copy)]
struct LightRegionBox {
    min: glam::DVec3,
    max: glam::DVec3,
}

impl LightRegionBox {
    fn new(bounds: Aabb) -> Option<Self> {
        (bounds
            .min
            .iter()
            .chain(&bounds.max)
            .all(|value| value.is_finite())
            && bounds
                .min
                .iter()
                .zip(bounds.max)
                .all(|(low, high)| *low <= high))
        .then(|| Self {
            min: glam::DVec3::from_array(bounds.min.map(f64::from)),
            max: glam::DVec3::from_array(bounds.max.map(f64::from)),
        })
    }

    const fn corner(self, mask: u8) -> glam::DVec3 {
        glam::DVec3::new(
            if mask & 1 == 0 {
                self.min.x
            } else {
                self.max.x
            },
            if mask & 2 == 0 {
                self.min.y
            } else {
                self.max.y
            },
            if mask & 4 == 0 {
                self.min.z
            } else {
                self.max.z
            },
        )
    }

    fn project(self, axis: glam::DVec3) -> LightProjection {
        self.min
            .to_array()
            .into_iter()
            .zip(self.max.to_array())
            .zip(axis.to_array())
            .fold(
                LightProjection::ZERO,
                |mut result, ((low, high), component)| {
                    let first = low * component;
                    let second = high * component;
                    result.min += first.min(second);
                    result.max += first.max(second);
                    result.magnitude += first.abs().max(second.abs());
                    result
                },
            )
    }
}

#[derive(Clone, Copy)]
struct LightProjection {
    min: f64,
    max: f64,
    magnitude: f64,
}

impl LightProjection {
    const ZERO: Self = Self {
        min: 0.0,
        max: 0.0,
        magnitude: 0.0,
    };

    const fn overlaps(self, other: Self) -> bool {
        // Inputs are finite f32 values widened before subtracting or projecting.
        // Even their largest products fit f64. The absolute-product sum bounds
        // cancellation error; retaining a small roundoff band is conservative.
        let tolerance = 64.0_f64 * f64::EPSILON * self.magnitude.max(other.magnitude);
        self.min <= other.max + tolerance && other.min <= self.max + tolerance
    }
}

#[cfg(test)]
#[path = "tests/light_regions.rs"]
mod light_region_tests;

/// Integer X/Z grid cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CellKey {
    pub x: i32,
    pub z: i32,
}

/// Largest/deepest cell coordinate accepted from level data.
///
/// `f32 -> i32` saturates anyway, but clamping explicitly keeps cell keys stable
/// and comparable for absurd coordinates instead of relying on cast saturation.
const CELL_LIMIT: i32 = 1 << 20;

/// [`CELL_LIMIT`] as an `f32`. `1 << 20` is a power of two, so this is exact.
const CELL_LIMIT_F32: f32 = 1_048_576.0;

/// Smallest useful cell size, in metres.
///
/// The grid is a *partition*, so the number of static draw batches a level can
/// ever produce is bounded by `cells x surface kinds`. That bound is what keeps
/// the optimisation from back-firing into hundreds of tiny draw calls, and this
/// constant is the culling-granularity end of the trade.
pub const SPATIAL_CELL_MIN_METRES: f32 = 12.0;

/// Largest cell size, in metres. Without a ceiling, a very large level would
/// collapse into one batch per material and lose culling entirely.
pub const SPATIAL_CELL_MAX_METRES: f32 = 40.0;

/// Roughly how many cells should span each axis of a level's geometry.
///
/// Levels smaller than `TARGET * MIN` metres keep the minimum cell size; larger
/// ones grow their cells so the cell count (and therefore the batch count) stays
/// bounded instead of growing with the square of the level.
pub const SPATIAL_CELL_TARGET_PER_AXIS: f32 = 8.0;

/// Per-axis world-space cell grid anchored at the world origin.
///
/// A corridor 200 m long and 20 m wide needs fine cells along its length and
/// coarse ones across it, so the two axes are sized independently.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CellGrid {
    pub x: f32,
    pub z: f32,
}

impl CellGrid {
    /// A square grid with exactly the requested cell size.
    ///
    /// Used by the `PLACES_CELL_METRES` tuning override, which must be able to
    /// sweep *outside* the adaptive range: the clamp below is only a guard
    /// against nonsense values, not a policy.
    #[must_use]
    pub fn uniform(cell_metres: f32) -> Self {
        let size = if cell_metres.is_finite() && cell_metres >= 0.5 {
            cell_metres.min(4096.0)
        } else {
            SPATIAL_CELL_MIN_METRES
        };
        Self { x: size, z: size }
    }

    /// A grid sized so a level of this extent keeps a bounded cell count.
    ///
    /// The cell size is the level's extent over
    /// [`SPATIAL_CELL_TARGET_PER_AXIS`], clamped so a small level keeps a useful
    /// culling granularity and a huge one does not become one giant batch.
    #[must_use]
    pub fn for_extent(extent_x: f32, extent_z: f32) -> Self {
        Self {
            x: adaptive_cell(extent_x),
            z: adaptive_cell(extent_z),
        }
    }

    /// The cell containing `point`. Non-finite coordinates fall back to cell
    /// (0, 0) rather than producing an unusable key.
    #[must_use]
    pub fn cell_of(&self, point: [f32; 3]) -> CellKey {
        CellKey {
            x: cell_axis(point[0], self.x),
            z: cell_axis(point[2], self.z),
        }
    }

    /// Cell size to report to the developer log.
    #[must_use]
    pub fn describe(&self) -> String {
        if (self.x - self.z).abs() < 1e-3 {
            format!("{:.0} m", self.x)
        } else {
            format!("{:.0}x{:.0} m", self.x, self.z)
        }
    }
}

/// Chooses the adaptive cell size for one axis of a level of this extent.
fn adaptive_cell(extent: f32) -> f32 {
    if !extent.is_finite() || extent <= 0.0 {
        return SPATIAL_CELL_MIN_METRES;
    }
    (extent / SPATIAL_CELL_TARGET_PER_AXIS).clamp(SPATIAL_CELL_MIN_METRES, SPATIAL_CELL_MAX_METRES)
}

/// Convenience wrapper for a square grid, used by tests and simple callers.
#[must_use]
pub fn cell_of(point: [f32; 3], cell_metres: f32) -> CellKey {
    CellGrid::uniform(cell_metres).cell_of(point)
}

fn cell_axis(value: f32, cell_metres: f32) -> i32 {
    if !value.is_finite() || !cell_metres.is_finite() || cell_metres <= 0.0 {
        return 0;
    }
    let index = (value / cell_metres).floor();
    if index <= -CELL_LIMIT_F32 {
        -CELL_LIMIT
    } else if index >= CELL_LIMIT_F32 {
        CELL_LIMIT
    } else {
        // `index` is inside `(-2^20, 2^20)` here, so it is an integral value
        // that fits `i32` exactly: the cast neither truncates nor saturates.
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            reason = "`index` is inside `(-2^20, 2^20)` here, so it is an integral value that fits `i32` exactly: the cast neither truncates nor saturates."
        )]
        {
            index as i32
        }
    }
}

/// View frustum as six world-space half-space planes.
///
/// Each plane is `(a, b, c, d)` with the convention that a point `p` is inside
/// when `a*p.x + b*p.y + c*p.z + d >= 0`. The extraction follows Gribb–Hartmann
/// and is configured for the depth convention the renderer actually uses
/// (see [`DepthRange`]).
#[derive(Clone, Copy, Debug)]
pub struct Frustum {
    planes: [[f32; 4]; 6],
}

/// Clip-space depth convention of the projection the frustum is extracted from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepthRange {
    /// `z_ndc` in `[-1, 1]`: the classic OpenGL convention
    /// (`glam::camera::rh::proj::opengl::perspective`).
    NegativeOneToOne,
    /// `z_ndc` in `[0, 1]`: what `glam::camera::rh::proj::directx::perspective` produces, and what
    /// this renderer uses.
    ZeroToOne,
}

impl Frustum {
    /// Extracts the six planes from a combined view-projection matrix.
    ///
    /// `mvp` is the same matrix uploaded to `u_mvp`, so the frustum always
    /// matches what the GPU is about to clip against — including pitch, roll,
    /// an odd aspect ratio or a resized drawable.
    #[must_use]
    pub fn from_view_projection(mvp: &glam::Mat4, depth: DepthRange) -> Self {
        // glam stores matrices column-major; rows are the transposed axes.
        let row = |index: usize| -> [f32; 4] {
            [
                mvp.col(0)[index],
                mvp.col(1)[index],
                mvp.col(2)[index],
                mvp.col(3)[index],
            ]
        };
        let row0 = row(0);
        let row1 = row(1);
        let row2 = row(2);
        let row3 = row(3);

        let add = |a: [f32; 4], b: [f32; 4]| [a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]];
        let sub = |a: [f32; 4], b: [f32; 4]| [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];

        let near = match depth {
            DepthRange::NegativeOneToOne => add(row3, row2),
            DepthRange::ZeroToOne => row2,
        };

        Self {
            planes: [
                add(row3, row0), // left:   x_clip >= -w
                sub(row3, row0), // right:  x_clip <=  w
                add(row3, row1), // bottom: y_clip >= -w
                sub(row3, row1), // top:    y_clip <=  w
                near,            // near
                sub(row3, row2), // far:    z_clip <=  w
            ],
        }
    }

    /// Unit forward axis of a perspective view, or zero for an
    /// orthographic projection. The side planes sum to twice the row
    /// that produces clip-space w, independent of width and aspect.
    pub(crate) fn perspective_direction(&self) -> glam::Vec3 {
        let left = self.planes[0];
        let right = self.planes[1];
        glam::Vec3::new(left[0] + right[0], left[1] + right[1], left[2] + right[2])
            .normalize_or_zero()
    }

    /// Conservative box/frustum test.
    ///
    /// Returns `false` only when the box is *definitely* fully outside at least
    /// one plane. A box that straddles a plane, or that contains the camera,
    /// always returns `true`, so this can never cull visible geometry.
    #[must_use]
    pub fn intersects_aabb(&self, bounds: &Aabb) -> bool {
        if bounds.is_empty() {
            // Nothing to draw; treat as "not visible" so it costs no draw call.
            return false;
        }
        for plane in &self.planes {
            // The box's furthest corner along the plane normal: if even that is
            // behind the plane, every corner is.
            let furthest = [
                if plane[0] >= 0.0 {
                    bounds.max[0]
                } else {
                    bounds.min[0]
                },
                if plane[1] >= 0.0 {
                    bounds.max[1]
                } else {
                    bounds.min[1]
                },
                if plane[2] >= 0.0 {
                    bounds.max[2]
                } else {
                    bounds.min[2]
                },
            ];
            let distance = plane[2].mul_add(
                furthest[2],
                plane[1].mul_add(furthest[1], plane[0] * furthest[0]),
            ) + plane[3];
            if distance < 0.0 {
                return false;
            }
        }
        true
    }
}

/// Mean position of a vertex run (the empty case is never called).
fn centroid(vertices: &[crate::engine::render::Vertex]) -> [f32; 3] {
    let mut centre = [0.0f32; 3];
    for vertex in vertices {
        centre[0] += vertex.pos[0];
        centre[1] += vertex.pos[1];
        centre[2] += vertex.pos[2];
    }
    let count = {
        // Clamped to `[1, 2^24]`, the exact range of consecutive integers in
        // `f32`, so the cast is lossless for every run a level can build.
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "Clamped to `[1, 2^24]`, the exact range of consecutive integers in `f32`, so the cast is lossless for every run a level can build."
        )]
        {
            vertices.len().clamp(1, 1 << 24_i32) as f32
        }
    };
    [centre[0] / count, centre[1] / count, centre[2] / count]
}

/// Builds spatially bucketed vertex ranges from a stream of contiguous quads.
///
/// Every emitter in `render::common` writes whole quads (six vertices) into a scratch
/// buffer. Feeding those runs here splits them by the cell containing each quad's
/// centroid, so a room, a 40-metre wall or a single fixture all end up in the
/// right cells without the emitting code knowing anything about the grid.
///
/// `G` is a caller-defined group label (the renderer uses its surface/material
/// enum). Buckets are keyed by `(group, cell)` and drained group-major, so all
/// cells of one material stay adjacent and a draw loop only has to bind each
/// texture once. `()` is the natural label when a caller does not need one.
pub struct SpatialBuckets<G = ()> {
    grid: CellGrid,
    buckets: HashMap<(G, CellKey), Vec<crate::engine::render::Vertex>>,
}

impl<G: Copy + Ord + Hash> SpatialBuckets<G> {
    /// Creates buckets for the given grid resolution.
    #[must_use]
    pub fn new(cell_metres: f32) -> Self {
        Self::with_grid(CellGrid::uniform(cell_metres))
    }

    /// Creates buckets for an explicit per-axis grid.
    #[must_use]
    pub fn with_grid(grid: CellGrid) -> Self {
        Self {
            grid,
            buckets: HashMap::new(),
        }
    }

    /// Splits a contiguous run of triangle-list vertices into whole quads and
    /// routes each quad to the cell containing its centroid.
    ///
    /// This is the right choice for long surfaces: a 40-metre wall is cut into
    /// cell-sized pieces that can be culled independently. A trailing partial
    /// quad (never produced by the emitters, but cheap to handle) is attached to
    /// the last cell so no vertex is ever dropped.
    pub fn add_quads(&mut self, group: G, vertices: &[crate::engine::render::Vertex]) {
        const QUAD: usize = 6;
        for quad in vertices.chunks(QUAD) {
            let key = (group, self.grid.cell_of(centroid(quad)));
            self.buckets.entry(key).or_default().extend_from_slice(quad);
        }
    }

    /// Adds a whole run to the single cell containing its centroid.
    ///
    /// Used for things that must not be cut in half — a prop placeholder box
    /// straddling a cell boundary should stay one draw range, exactly like the
    /// real prop geometry it stands in for.
    pub fn add_run(&mut self, group: G, vertices: &[crate::engine::render::Vertex]) {
        if vertices.is_empty() {
            return;
        }
        let key = (group, self.grid.cell_of(centroid(vertices)));
        self.buckets
            .entry(key)
            .or_default()
            .extend_from_slice(vertices);
    }

    /// Number of occupied cells (diagnostics and tests).
    #[must_use]
    pub fn cell_count(&self) -> usize {
        self.buckets.len()
    }

    /// Emits the buckets in a deterministic order.
    ///
    /// The grid is sparse (`HashMap`), so the iteration order is not stable
    /// between runs. Sorting the keys makes the resulting vertex order, and
    /// therefore the whole built mesh, byte-for-byte reproducible — the
    /// lighting audit relies on that.
    pub fn drain_sorted(&mut self) -> Vec<((G, CellKey), Vec<crate::engine::render::Vertex>)> {
        let mut keys: Vec<(G, CellKey)> = self.buckets.keys().copied().collect();
        keys.sort_unstable();
        keys.into_iter()
            .filter_map(|key| self.buckets.remove(&key).map(|vertices| (key, vertices)))
            .collect()
    }

    /// Converts every bucket into an indexed range.
    ///
    /// Quads arrive as six vertices each. Indexing turns that into four distinct
    /// vertices plus six indices, and also merges quads that share an edge with
    /// identical attributes (adjacent wall segments, neighbouring floor-lighting
    /// rectangles), so the GPU shades roughly a third fewer vertices for exactly
    /// the same triangles.
    ///
    /// A range is flushed and a new one started whenever it would need more than
    /// [`MAX_INDEX_VERTICES`] vertices, which is what keeps the index type at
    /// 16-bit — the width this mesh format was designed around.
    pub fn drain_indexed(&mut self) -> Vec<((G, CellKey), IndexedRange)> {
        let mut keys: Vec<(G, CellKey)> = self.buckets.keys().copied().collect();
        keys.sort_unstable();
        let mut ranges: Vec<((G, CellKey), IndexedRange)> = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(run) = self.buckets.remove(&key) else {
                continue;
            };
            for range in index_run(&run) {
                ranges.push((key, range));
            }
        }
        ranges
    }
}

/// Upper bound on vertices in one 16-bit-indexed range.
///
/// Index 65535 is the largest `GL_UNSIGNED_SHORT` can address, so a range may
/// hold at most 65536 vertices. Batches are flushed before overflowing rather
/// than silently dropping geometry.
pub const MAX_INDEX_VERTICES: usize = 65_536;

/// One contiguous, indexable range of triangle-list geometry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexedRange {
    pub vertices: Vec<crate::engine::render::Vertex>,
    pub indices: Vec<u16>,
    pub bounds: Aabb,
}

/// Converts one run of `6 * n` triangle-list vertices into indexed ranges.
///
/// Deduplication is deliberately *not* a global pass: a vertex is reused only
/// when every attribute is bit-identical, and indices are always assigned in
/// emission order, so the output depends only on the input run. That keeps the
/// build deterministic without sorting or hashing in a way that could reorder
/// geometry.
fn index_run(run: &[crate::engine::render::Vertex]) -> Vec<IndexedRange> {
    const QUAD: usize = 6;
    let mut ranges: Vec<IndexedRange> = Vec::new();
    let mut current = IndexedRange::default();
    // Preserve sharp edges and mirrored UV seams even when the shared
    // corners have identical diffuse colour and UV coordinates.
    let mut seen: HashMap<[u32; 13], u16> = HashMap::new();

    for quad in run.chunks(QUAD) {
        // A quad needs at most four new vertices; start a new range instead of
        // overflowing the 16-bit index space. The bound is written as
        // `MAX_INDEX_VERTICES - QUAD` to test `len + QUAD > MAX_INDEX_VERTICES`
        // without an addition that could overflow.
        if current.vertices.len() > MAX_INDEX_VERTICES - QUAD {
            ranges.push(std::mem::take(&mut current));
            seen.clear();
        }

        // Every emitter writes a quad as (p0, p1, p2, p0, p2, p3): four corners
        // with two repeated. Indexing keeps p0..p3 and re-derives the repeat,
        // which is where the six-to-four saving comes from. A short trailing run
        // is treated as a single triangle rather than being discarded.
        let corner_sources = [
            quad.first(),
            quad.get(1),
            quad.get(2),
            if quad.len() >= QUAD {
                quad.last()
            } else {
                None
            },
        ];
        let (normal, mirrored) = quad_orientation(quad);
        let mut corners = [0u16; 4];
        for (corner, source) in corners.iter_mut().zip(corner_sources) {
            let Some(vertex) = source else {
                break;
            };
            let key = vertex_key(vertex, normal, mirrored);
            *corner = if let Some(index) = seen.get(&key) {
                *index
            } else {
                let index = u16::try_from(current.vertices.len()).unwrap_or(u16::MAX);
                current.vertices.push(*vertex);
                current.bounds.expand(vertex.pos);
                let _previous_value = seen.insert(key, index);
                index
            };
        }
        if quad.len() >= 3 {
            current
                .indices
                .extend_from_slice(&[corners[0], corners[1], corners[2]]);
            // A face can be a triangle encoded in the quad form (the emitter
            // repeats the last corner): its second triangle has no area, so it
            // is dropped rather than stored. `corners` are deduplicated vertex
            // indices, so a repeated corner compares equal exactly when the
            // emitter repeated it.
            if quad.len() >= QUAD && corners[2] != corners[3] {
                current
                    .indices
                    .extend_from_slice(&[corners[0], corners[2], corners[3]]);
            }
        }
    }
    if !current.vertices.is_empty() {
        ranges.push(current);
    }
    ranges
}

#[expect(
    clippy::arithmetic_side_effects,
    reason = "glam position and UV differences use IEEE float arithmetic"
)]
fn quad_orientation(quad: &[crate::engine::render::Vertex]) -> ([u32; 3], bool) {
    for [a, b, c] in quad.as_chunks::<3>().0 {
        let origin = glam::Vec3::from_array(a.pos);
        let edge = |v: &crate::engine::render::Vertex| glam::Vec3::from_array(v.pos) - origin;
        let Some(normal) = edge(b).cross(edge(c)).try_normalize() else {
            continue;
        };
        let u = glam::Vec2::from_array(a.uv);
        let mirrored =
            (glam::Vec2::from_array(b.uv) - u).perp_dot(glam::Vec2::from_array(c.uv) - u) < 0.0;
        return (
            normal
                .to_array()
                .map(|x| if x == 0.0 { 0 } else { x.to_bits() }),
            mirrored,
        );
    }
    ([0; 3], false)
}

/// Exact material and orientation key. Only explicitly smooth rings
/// average adjacent normals once the mesh is partitioned.
fn vertex_key(
    vertex: &crate::engine::render::Vertex,
    normal: [u32; 3],
    mirrored: bool,
) -> [u32; 13] {
    [
        vertex.pos[0].to_bits(),
        vertex.pos[1].to_bits(),
        vertex.pos[2].to_bits(),
        vertex.color[0].to_bits(),
        vertex.color[1].to_bits(),
        vertex.color[2].to_bits(),
        vertex.color[3].to_bits(),
        vertex.uv[0].to_bits(),
        vertex.uv[1].to_bits(),
        normal[0],
        normal[1],
        normal[2],
        u32::from(mirrored) | (u32::from(vertex.normal.iter().all(|&value| value == 0.0)) << 1),
    ]
}
