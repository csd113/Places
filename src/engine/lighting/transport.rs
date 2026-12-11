//! Offline HDR static light transport for the prepared lightmaps.
//!
//! This module is the compiler's transport solver. It replaces the historical
//! display-space pool/blend heuristic for the *prepared* lightmap path with a
//! real visibility-tested solve in linear HDR:
//!
//! 1. **Direct illumination.** Every light source is sampled on its authored
//!    shape (point, rectangle or line) with a fixed tap pattern, each tap
//!    shadow-tested against the static triangle set. The visible fraction of the
//!    emitter is the soft shadow term, so an extended panel produces a
//!    penumbra instead of a hard edge.
//! 2. **Diffuse bounces.** Every receiver traces a deterministic hemisphere
//!    gather and reads the hit triangle's solved irradiance through a bounded,
//!    visibility-tested surface cache. Each order reads the previous order,
//!    giving colored indirect illumination without reinjecting direct light.
//! 3. **Directional encoding.** Every contribution is stored as a mean plus a
//!    first moment: `irradiance += 0.5 w`, `moment += 0.5 w * omega`, where
//!    `omega` points from the receiver toward the light. The compact stored
//!    form sums the per-channel moments into one vector `g = sum_c m_c`
//!    ([`LightmapTexel::direction`]) and reconstructs the calibrated sharp
//!    cosine
//!    `light_c(n) = max(0, I_c + (I_c / sum I) * (2 * max(0, dot(g, n)) - |g|))`,
//!    which is exact for any number of contributions sharing one direction
//!    (`2 * I_c * max(0, cos)`), evaluates its nonlinear step on the scalar
//!    `dot(g, n)` of the interpolated moment (so a hardware interpolation
//!    between texels cannot sweep a discontinuous parameterisation), and
//!    collapses to the isotropic mean where the moment cancels, so tiled and
//!    curved surfaces react to their real normals instead of receiving one
//!    isotropic value.
//!
//! Units and normalization
//! ------------------------
//! Values are linear HDR "display light": the same scale the historical bake
//! produced for a white surface (`LOCAL_LIGHT_STRENGTH * intensity *
//! height_factor * shape * visibility`), extended above 1.0 by real transport.
//! The authored falloff curve and range are kept as the game's calibrated
//! fixture response; direct light is not divided by distance squared, which
//! would replace the shipped pool shape. Bounce uses a diffuse angular integral
//! with an explicit calibration constant
//! ([`BOUNCE_GAIN`]) so the indirect term is bounded and testable.
//!
//! Determinism and parallelism
//! ---------------------------
//! Every receiver's value is a pure function of its index and the immutable
//! scene, so a parallel solve and a serial solve produce identical values (the
//! tests compare them under a tight tolerance). Work is partitioned by output
//! index with scoped threads; there is no global lock, no shared accumulator
//! and no per-worker allocation of the scene. A cancellation flag is polled
//! between output indices.
//!
//! What is still runtime
//! ---------------------
//! Nothing in this module runs in the player. The player decodes the solved
//! pages and samples them; the probe field the renderer interpolates for moving
//! objects is solved here too, offline.

use std::sync::atomic::{AtomicBool, Ordering};

mod alpha;
mod bvh;
#[cfg(target_os = "macos")]
pub(crate) mod metal_bake;
pub(crate) mod rtx_bake;
pub use rtx_bake::{LightingBakeBackend, RtxBakeReport};
pub(crate) mod probe_audit;
pub mod runtime_visibility;
mod surface_cache;

pub use alpha::{TransportAlphaSurface, TransportTextureAddress};

use crate::engine::level::WaterShape;
use crate::engine::lighting::lightmap::{
    Chart, LightmapFailure, LightmapPatch, LightmapTexel, PatchKind,
};
use crate::engine::lighting::probes::{
    ProbeDirectField, ProbeField, ProbeSample, ProbeSwitchableField, lattice_axis_centre,
};
use crate::engine::lighting::{AMBIENT_LEVEL, LevelLighting, LightFalloff, LightShape};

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

/// Minimum dot product for compatible geometric or shading normals.
#[expect(
    clippy::suboptimal_flops,
    reason = "Keep the existing expression for the shared surface-normal tolerance as a compile-time value."
)]
const SHARED_NORMAL_DOT: f32 = 1.0 - 8.0 * f32::EPSILON;

/// Calibration of the bounce estimator.
///
/// The bounce pass integrates the diffuse transfer unbiassed (uniform
/// hemisphere ray sampling with the sample's own solid-angle weight), so the
/// physical value is `1`. The constant exists as the single documented knob a
/// recalibration of the authored direct strength would use together; it is not
/// an ambient floor and never adds light where no ray found a surface.
pub const BOUNCE_GAIN: f32 = 1.0;

/// Most bounce rays one receiver traces per bounce pass.
pub const MAX_BOUNCE_RAYS: usize = 256;

/// Bounce rays one receiver traces when the caller does not choose a budget.
pub const DEFAULT_BOUNCE_RAYS: usize = 48;

/// Edge length of one bounce-cache cell, in metres.
///
/// A bounce ray reads the previous pass's solved light at its hit point from a
/// coarse 3D grid; smaller cells sharpen the indirect transfer and cost memory,
/// bounded by [`MAX_CACHE_CELLS`] per axis.
const CACHE_CELL_M: f32 = 0.75;

/// Cap on bounce-cache cells per axis.
const MAX_CACHE_CELLS: usize = 96;

/// HDR values at or below this pass through the display tone map unchanged, so
/// only genuine highlights compress.
///
/// The shader uses the same value to preserve the calibrated look of shipped lights.
pub const SOFT_KNEE: f32 = 0.8;

/// The display conversion the renderer applies to reconstructed HDR light.
///
/// Below [`SOFT_KNEE`] the value passes through; above it a C1-continuous
/// exponential shoulder compresses toward 1.0:
/// `knee + (1 - knee) * (1 - exp(-(x - knee) / (1 - knee)))`.
/// The knee's derivative is 1 on both sides, so a lit surface at the knee is
/// unchanged by the conversion.
#[must_use]
pub fn soft_clip(color: [f32; 3]) -> [f32; 3] {
    color.map(soft_clip_channel)
}

/// One channel of [`soft_clip`], as a scalar.
#[must_use]
#[expect(
    clippy::suboptimal_flops,
    reason = "The calibrated shoulder uses separate multiply and add rounding, matching the display tone map."
)]
pub fn soft_clip_channel(value: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    if value <= SOFT_KNEE {
        return value.max(0.0);
    }
    let overflow = value - SOFT_KNEE;
    let shoulder = 1.0 - SOFT_KNEE;
    SOFT_KNEE + shoulder * (1.0 - (-(overflow / shoulder)).exp())
}

/// Revision of the transport solver's maths and constants.
///
/// The lightmap content key includes [`solver_fingerprint`], so changing the
/// solver's equations or calibration invalidates every cached atlas instead of
/// silently reusing pages the previous solver produced.
#[must_use]
pub fn solver_fingerprint() -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = FNV_OFFSET;
    for bits in [
        SOLVER_REVISION,
        u64::from(crate::engine::lighting::probes::PROBE_FIELD_RECORD_VERSION),
        u64::from(crate::engine::lighting::probes::PROBE_SPACING_M.to_bits()),
        u64::try_from(crate::engine::lighting::probes::MAX_PROBE_CELLS).unwrap_or(u64::MAX),
        u64::try_from(PROBE_BAKE_RAYS).unwrap_or(u64::MAX),
        u64::from(PROBE_CLEARANCE_M.to_bits()),
        u64::from(SOFT_KNEE.to_bits()),
        u64::from(BOUNCE_GAIN.to_bits()),
        u64::try_from(MAX_BOUNCE_RAYS).unwrap_or(u64::MAX),
        u64::from(CACHE_CELL_M.to_bits()),
        u64::try_from(MAX_CACHE_CELLS).unwrap_or(u64::MAX),
        u64::from(SURFACE_OFFSET_M.to_bits()),
        u64::from(RAY_EPS_M.to_bits()),
        u64::from(super::tuning::WATER_EXTINCTION_PER_M[0].to_bits()),
        u64::from(super::tuning::WATER_EXTINCTION_PER_M[1].to_bits()),
        u64::from(super::tuning::WATER_EXTINCTION_PER_M[2].to_bits()),
    ] {
        for byte in bits.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    hash
}

/// Current pre-release solver revision; superseded layouts require recompilation.
pub const SOLVER_REVISION: u64 = 19;

/// Largest worker count the solver will start.
pub const MAX_TRANSPORT_WORKERS: usize = 12;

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
    ///
    /// The shipped renderer draws a water volume's surface and an
    /// alpha-transparent architecture pane as openings the vertex-lit bake
    /// transmits light through, so the transport solve marks them here instead
    /// of treating them as solid blockers. Both `any_hit`/`occluded` and
    /// `intersect` skip a transmissive triangle, which means a shadow ray
    /// ignores it and a bounce ray continues to the next real hit behind it.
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

    /// Normalized barycentric interpolation, matching the runtime fragment
    /// shader. Double precision keeps thin model triangles well conditioned.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::as_conversions,
        reason = "Double-precision barycentric calculations intentionally round their clamped unit weights to the f32 shader domain; normalize_or retains the geometric fallback for invalid interpolation."
    )]
    pub fn shading_normal_at(&self, point: [f32; 3]) -> [f32; 3] {
        let origin = self.p0.map(f64::from);
        let difference = |endpoint: [f32; 3]| {
            [
                f64::from(endpoint[0]) - origin[0],
                f64::from(endpoint[1]) - origin[1],
                f64::from(endpoint[2]) - origin[2],
            ]
        };
        let edge_u = difference(self.p1);
        let edge_v = difference(self.p2);
        let delta = difference(point);
        let product = |left: [f64; 3], right: [f64; 3]| {
            left.iter().zip(right).map(|(a, b)| a * b).sum::<f64>()
        };
        let uu = product(edge_u, edge_u);
        let uv = product(edge_u, edge_v);
        let vv = product(edge_v, edge_v);
        let determinant = uu.mul_add(vv, -(uv * uv));
        if !determinant.is_finite() || determinant <= 0.0_f64 {
            return self.normal;
        }
        let pu = product(delta, edge_u);
        let pv = product(delta, edge_v);
        let weight_u = (pu.mul_add(vv, -(pv * uv)) / determinant).clamp(0.0, 1.0) as f32;
        let weight_v = (pv.mul_add(uu, -(pu * uv)) / determinant).clamp(0.0, 1.0) as f32;
        let sum = (weight_u + weight_v).max(1.0);
        let barycentric = [
            1.0 - (weight_u + weight_v) / sum,
            weight_u / sum,
            weight_v / sum,
        ];
        let interpolate = |components: [f32; 3]| {
            components
                .into_iter()
                .zip(barycentric)
                .map(|(component, weight)| component * weight)
                .sum()
        };
        let [[ax, ay, az], [bx, by, bz], [cx, cy, cz]] = self.shading_normals;
        let interpolated = [
            interpolate([ax, bx, cx]),
            interpolate([ay, by, cy]),
            interpolate([az, bz, cz]),
        ];
        normalize_or(interpolated, self.normal)
    }

    /// Two-sided area, in square metres.
    #[must_use]
    pub fn area(&self) -> f32 {
        0.5 * length(cross3(sub(self.p1, self.p0), sub(self.p2, self.p0)))
    }
}

/// The emitting shape of one transport light, in world space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EmitterShape {
    /// A single point.
    Point,
    /// A rectangle: `u` and `v` are the world-space half-extent vectors.
    Rect {
        /// Half-extent along one panel axis.
        u: [f32; 3],
        /// Half-extent along the other panel axis.
        v: [f32; 3],
    },
    /// A straight tube: `direction` is the unit axis, `half_length` its half
    /// extent.
    Line {
        /// Unit direction of the tube.
        direction: [f32; 3],
        /// Half the tube length, in metres.
        half_length: f32,
    },
}

impl EmitterShape {
    /// The largest distance from the centre to any point of the shape.
    #[must_use]
    pub fn bounding_radius(&self) -> f32 {
        match *self {
            Self::Point => 0.0,
            Self::Rect { u, v } => length(add(u, v)).max(length(sub(u, v))),
            Self::Line {
                half_length,
                direction: _,
            } => half_length.max(0.0),
        }
    }

    /// The shape's sample points, stratified over its extent.
    ///
    /// `taps` is clamped to `1..=3` per axis. A point yields one sample; a
    /// rectangle a `taps x taps` grid; a line `taps` points along its axis.
    #[must_use]
    pub fn samples(&self, taps: u8) -> Vec<[f32; 3]> {
        let mut samples = Vec::with_capacity(self.sample_count(taps));
        self.for_each_sample(taps, |sample| samples.push(sample));
        samples
    }

    fn sample_count(&self, taps: u8) -> usize {
        let count = usize::from(taps.clamp(1, 3));
        match self {
            Self::Point => 1,
            Self::Rect { u: _, v: _ } => count.saturating_mul(count),
            Self::Line {
                direction: _,
                half_length: _,
            } => count,
        }
    }

    /// The same fixed tap order as `samples`, without allocating per receiver.
    fn for_each_sample(&self, taps: u8, mut visit: impl FnMut([f32; 3])) {
        let tap_count = usize::from(taps.clamp(1, 3));
        match *self {
            Self::Point => visit([0.0; 3]),
            Self::Rect { u, v } => for_each_rect_sample(u, v, tap_count, visit),
            Self::Line {
                direction,
                half_length,
            } => {
                for i in 0..tap_count {
                    let a = tap_offset(i, tap_count);
                    visit(scale(direction, half_length * a));
                }
            }
        }
    }
}

fn for_each_rect_sample(u: [f32; 3], v: [f32; 3], axis: usize, mut visit: impl FnMut([f32; 3])) {
    for i in 0..axis {
        for j in 0..axis {
            let a = rectangle_tap_offset(i, axis);
            let b = rectangle_tap_offset(j, axis);
            visit(add(scale(u, a), scale(v, b)));
        }
    }
}

const COARSE_RECT_AXIS: u8 = 3;
const COARSE_RECT_COUNT: usize = 9;
const FINE_RECT_AXIS: usize = 6;

#[derive(Clone, Copy)]
enum DirectEmitterTaps {
    Standard(u8),
    FullSurface,
}

impl DirectEmitterTaps {
    const fn axis(self) -> u8 {
        match self {
            Self::Standard(axis) => axis,
            Self::FullSurface => COARSE_RECT_AXIS,
        }
    }
}

/// Midpoint of one equal-area rectangle cell, strictly inside `(-1, 1)`.
///
/// Boundary taps assign finite weight to a zero-area aperture edge, which
/// overstates its housing lip's shadow; midpoint quadrature integrates the
/// luminous area while retaining real obstruction tests for every ray.
fn rectangle_tap_offset(index: usize, count: usize) -> f32 {
    let cells = f32::from(u16::try_from(count).unwrap_or(u16::MAX)).max(1.0);
    let sample = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
    (sample.mul_add(2.0, 1.0) - cells) / cells
}

/// Offset of tap `index` of `count`, in `-1..=1`.
fn tap_offset(index: usize, count: usize) -> f32 {
    if count <= 1 {
        return 0.0;
    }
    let last = f32::from(u16::try_from(count.saturating_sub(1)).unwrap_or(u16::MAX)).max(1.0);
    let sample_index = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
    sample_index.mul_add(2.0 / last, -1.0)
}

/// One resolved light in the transport scene.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransportEmitter {
    /// World-space centre of the emitting shape.
    pub position: [f32; 3],
    /// The shape itself.
    pub shape: EmitterShape,
    /// Emitted colour, each channel in `0..=1`.
    pub color: [f32; 3],
    /// Authored intensity.
    pub intensity: f32,
    /// Distance at which the contribution reaches zero, in metres.
    pub range: f32,
    /// The authored falloff curve.
    pub falloff: LightFalloff,
    /// Ceiling-height correction of the owning room.
    pub height_factor: f32,
    /// True when this is a ceiling-mounted fixture: its reach is measured
    /// horizontally from the emitting shape (the historical directional pool),
    /// so a tall chamber's floor stays lit. Its downward emitting face and
    /// the receiver each supply their own cosine: a wall level with a panel
    /// must not receive full source energy and reflect it onto the ceiling.
    pub directional: bool,
    /// `Some(light_index)` when this emitter is a switchable fixture: its
    /// contribution is solved separately so a runtime switch can select it.
    pub switchable: Option<usize>,
}

/// Solve-local immutable quadrature, with the dense rectangle stencil shared
/// by every Full surface receiver that needs it.
struct PreparedEmitter {
    samples: [Vec<[f32; 3]>; 3],
    fine_rect_samples: Vec<[f32; 3]>,
    horizontal_extents: (f32, f32),
    reach: f32,
    reach_squared: f32,
    strength: f32,
}

impl PreparedEmitter {
    fn new(emitter: &TransportEmitter) -> Self {
        let reach = emitter.range + emitter.shape.bounding_radius();
        let fine_rect_samples = if let EmitterShape::Rect { u, v } = emitter.shape {
            let mut points = Vec::with_capacity(FINE_RECT_AXIS.pow(2));
            for_each_rect_sample(u, v, FINE_RECT_AXIS, |offset| {
                points.push(add(emitter.position, offset));
            });
            points
        } else {
            Vec::new()
        };
        Self {
            fine_rect_samples,
            samples: std::array::from_fn(|index| {
                let taps = u8::try_from(index.saturating_add(1)).unwrap_or(3);
                emitter
                    .shape
                    .samples(taps)
                    .into_iter()
                    .map(|offset| add(emitter.position, offset))
                    .collect()
            }),
            horizontal_extents: emitter.horizontal_extents(),
            reach,
            reach_squared: reach * reach,
            strength: crate::engine::lighting::LOCAL_LIGHT_STRENGTH
                * emitter.intensity
                * emitter.height_factor,
        }
    }

    #[expect(
        clippy::imprecise_flops,
        reason = "The fixture falloff and reach check use the existing squared sum and square root rounding."
    )]
    fn horizontal_distance(&self, emitter: &TransportEmitter, point: [f32; 3]) -> f32 {
        let (half_w, half_d) = self.horizontal_extents;
        let dx = ((point[0] - emitter.position[0]).abs() - half_w).max(0.0);
        let dz = ((point[2] - emitter.position[2]).abs() - half_d).max(0.0);
        (dx * dx + dz * dz).sqrt()
    }
}

/// Global source disk quadrature is independent from every receiver.
struct PreparedGlobalLight {
    directions: [Vec<[f32; 3]>; 3],
    weights: [[f32; 3]; 3],
}

impl PreparedGlobalLight {
    fn new(light: &crate::engine::lighting::directional::DirectionalLight) -> Self {
        let counts = [1_u16, 2, 3].map(|taps| {
            if light.angular_radius > 0.0 {
                taps.pow(2)
            } else {
                1
            }
        });
        Self {
            directions: counts.map(|count| {
                (0..count)
                    .map(|sample| light.sample_direction(sample, count))
                    .collect()
            }),
            weights: counts.map(|count| {
                light
                    .color
                    .map(|value| value * light.intensity / f32::from(count))
            }),
        }
    }
}

impl TransportEmitter {
    /// Projected emission of a ceiling face, independently of receiver angle.
    /// `incoming` points from the receiver towards a source tap; the source's
    /// downward normal therefore gives this positive vertical cosine.
    const fn emission_factor(&self, incoming: [f32; 3]) -> f32 {
        if self.directional {
            incoming[1].max(0.0)
        } else {
            1.0
        }
    }

    fn is_valid(&self) -> bool {
        self.position
            .iter()
            .chain(&self.color)
            .all(|value| value.is_finite())
            && self.color.iter().all(|value| (0.0..=1.0).contains(value))
            && self.intensity.is_finite()
            && self.intensity >= 0.0
            && self.range.is_finite()
            && self.range > 0.0
            && self.height_factor.is_finite()
            && self.height_factor >= 0.0
            && match self.shape {
                EmitterShape::Point => true,
                EmitterShape::Rect { u, v } => {
                    u.iter().chain(&v).all(|value| value.is_finite())
                        && self.shape.bounding_radius().is_finite()
                }
                EmitterShape::Line {
                    direction,
                    half_length,
                } => {
                    direction.iter().all(|value| value.is_finite())
                        && (length(direction) - 1.0).abs() < 1.0e-4
                        && half_length.is_finite()
                        && half_length >= 0.0
                }
            }
    }

    /// Builds the transport emitter for one baked light.
    ///
    /// `switchable` is the light's index when its fixture is a switchable one,
    /// so the solver can split its contribution into its own layer set.
    #[must_use]
    pub fn from_baked(
        light: &crate::engine::lighting::BakedLight,
        switchable: Option<usize>,
    ) -> Self {
        let source = light.source;
        let shape = match source.shape {
            LightShape::Point => EmitterShape::Point,
            LightShape::Rect {
                half_width: _,
                half_depth: _,
            } => {
                let (u, v) = light.footprint().half_axes();
                EmitterShape::Rect {
                    u: [u.x, 0.0, u.y],
                    v: [v.x, 0.0, v.y],
                }
            }
            LightShape::Line { length } => EmitterShape::Line {
                direction: light.emitter_yaw.line_direction(),
                half_length: length * 0.5,
            },
        };
        Self {
            position: source.position,
            shape,
            color: [
                source.color.r.clamp(0.0, 1.0),
                source.color.g.clamp(0.0, 1.0),
                source.color.b.clamp(0.0, 1.0),
            ],
            intensity: if source.intensity.is_finite() {
                source.intensity.max(0.0)
            } else {
                0.0
            },
            range: if source.range.is_finite() {
                source.range.max(1.0e-3)
            } else {
                1.0
            },
            falloff: source.falloff,
            height_factor: if light.height_factor.is_finite() {
                light.height_factor.max(0.0)
            } else {
                1.0
            },
            directional: light.directional,
            switchable,
        }
    }

    /// The horizontal half-extents of the emitting shape in world X/Z.
    fn horizontal_extents(&self) -> (f32, f32) {
        match self.shape {
            EmitterShape::Point => (0.0, 0.0),
            EmitterShape::Rect { u, v } => (u[0].abs() + v[0].abs(), u[2].abs() + v[2].abs()),
            EmitterShape::Line {
                direction,
                half_length,
            } => (
                direction[0].abs() * half_length,
                direction[2].abs() * half_length,
            ),
        }
    }

    /// Distance from `point` to the emitter's horizontal footprint, in metres.
    #[expect(
        clippy::imprecise_flops,
        reason = "The fixture falloff and reach check use the existing squared sum and square root rounding."
    )]
    fn horizontal_distance(&self, point: [f32; 3]) -> f32 {
        let (half_w, half_d) = self.horizontal_extents();
        let dx = ((point[0] - self.position[0]).abs() - half_w).max(0.0);
        let dz = ((point[2] - self.position[2]).abs() - half_d).max(0.0);
        (dx * dx + dz * dz).sqrt()
    }

    /// True when this emitter can reach `point` at all.
    pub(super) fn reaches(&self, point: [f32; 3]) -> bool {
        if self.directional {
            return self.horizontal_distance(point) <= self.range + self.shape.bounding_radius();
        }
        let d = sub(point, self.position);
        let reach = self.range + self.shape.bounding_radius();
        dot(d, d) <= reach * reach
    }

    /// The contribution of this emitter at `point` with unit albedo, plus the
    /// mean direction toward it. This summary query supplies scalar source
    /// support; physical receiver integration uses `accumulate_direct` so the
    /// separate tap directions retain their actual cosine and moments.
    ///
    /// `scene` supplies the shadow tests; `taps` is the per-axis emitter tap
    /// count. Returns `(weight, direction)` where both are zero when nothing is
    /// visible.
    #[must_use]
    pub fn direct(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        taps: u8,
    ) -> ([f32; 3], [f32; 3]) {
        self.direct_from(scene, point, point, taps)
    }

    fn direct_support<'a>(
        &self,
        prepared: &'a PreparedEmitter,
        point: [f32; 3],
        taps: u8,
    ) -> Option<(&'a [[f32; 3]], f32)> {
        if self.intensity <= 0.0 {
            return None;
        }
        let distance = if self.directional {
            let distance = prepared.horizontal_distance(self, point);
            if distance > prepared.reach {
                return None;
            }
            distance
        } else {
            let delta = sub(point, self.position);
            let squared_distance = dot(delta, delta);
            if squared_distance > prepared.reach_squared {
                return None;
            }
            // The former falloff used the negated delta; its three squares
            // are identical. Reuse the same distance without a second dot.
            squared_distance.sqrt()
        };
        let falloff = self.falloff.factor(distance / self.range);
        if !falloff.is_finite() || falloff <= 0.0 {
            return None;
        }
        let samples = prepared
            .samples
            .get(usize::from(taps.clamp(1, 3).saturating_sub(1)))?;
        Some((samples, prepared.strength * falloff))
    }

    fn tap_weight(
        &self,
        strength: f32,
        throughput: f32,
        emission: f32,
        count: f32,
        attenuation: [f32; 3],
    ) -> [f32; 3] {
        attenuate(
            self.color
                .map(|color| color * strength * throughput * emission / count),
            attenuation,
        )
    }

    /// Integrate actual incoming directions instead of normalizing their sum.
    /// The calibrated fixture falloff remains one source-wide scalar; only the
    /// per-tap visibility, coverage and cosine are integrated independently.
    #[expect(
        clippy::too_many_arguments,
        reason = "Surface and probe callers provide distinct receiver positions, ray origins, optional normals, transmission and tap budgets to this shared integration."
    )]
    fn accumulate_direct(
        &self,
        prepared: &PreparedEmitter,
        scene: &TransportScene,
        accumulator: &mut Accumulator,
        point: [f32; 3],
        ray_origin: [f32; 3],
        normal: Option<[f32; 3]>,
        attenuation: [f32; 3],
        taps: DirectEmitterTaps,
    ) -> (u64, usize) {
        self.accumulate_direct_with(
            prepared,
            scene,
            accumulator,
            point,
            ray_origin,
            normal,
            attenuation,
            taps,
            &mut |origin, sample| scene.transmittance(origin, sample),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Only the coarse finite visibility callback varies; emitter accumulation and fine taps remain canonical."
    )]
    fn accumulate_direct_with(
        &self,
        prepared: &PreparedEmitter,
        scene: &TransportScene,
        accumulator: &mut Accumulator,
        point: [f32; 3],
        ray_origin: [f32; 3],
        normal: Option<[f32; 3]>,
        attenuation: [f32; 3],
        taps: DirectEmitterTaps,
        coarse_visibility: &mut impl FnMut([f32; 3], [f32; 3]) -> f32,
    ) -> (u64, usize) {
        let Some((samples, strength)) = self.direct_support(prepared, point, taps.axis()) else {
            return (0, 0);
        };
        if !strength.is_finite() {
            accumulator.surface_light = [f32::NAN; 3];
            return (0, 0);
        }
        let mut fine: &[[f32; 3]] = &[];
        let coarse_transmission = if matches!(taps, DirectEmitterTaps::FullSurface)
            && !prepared.fine_rect_samples.is_empty()
        {
            let transmissions: [f32; COARSE_RECT_COUNT] = std::array::from_fn(|index| {
                samples
                    .get(index)
                    .map_or(0.0, |&sample| coarse_visibility(ray_origin, sample))
            });
            let [first, rest @ ..] = transmissions;
            if rest.iter().any(|value| value.to_bits() != first.to_bits()) {
                // Retain every coarse ray so a narrow opening seen by that
                // stencil cannot disappear when the denser lattice is added.
                fine = &prepared.fine_rect_samples;
            }
            Some(transmissions)
        } else {
            None
        };
        let sample_count = samples.len().saturating_add(fine.len());
        let count = f32::from(u8::try_from(sample_count).unwrap_or(1).max(1));
        let mut signature = 0_u64;
        for (index, sample) in samples.iter().chain(fine).copied().enumerate() {
            let throughput = coarse_transmission
                .as_ref()
                .and_then(|transmissions| transmissions.get(index))
                .copied()
                .unwrap_or_else(|| {
                    if index < samples.len() {
                        coarse_visibility(ray_origin, sample)
                    } else {
                        scene.transmittance(ray_origin, sample)
                    }
                });
            // The original source taps still drive receiver-stencil refinement.
            if index < samples.len() {
                signature = coverage::visibility_key(signature, index, throughput.to_bits());
            }
            if throughput <= 0.0 {
                continue;
            }
            let delta = sub(sample, point);
            let length = length(delta);
            if length <= 1.0e-6 {
                continue;
            }
            let direction = scale(delta, 1.0 / length);
            let emission = self.emission_factor(direction);
            let weight = self.tap_weight(strength, throughput, emission, count, attenuation);
            if let Some(surface_normal) = normal {
                accumulate_surface_lobe(accumulator, weight, direction, surface_normal);
            } else {
                accumulate_lobe(accumulator, weight, direction);
            }
        }
        (signature, sample_count)
    }

    fn accumulate_reflected_rect(
        &self,
        prepared: &PreparedEmitter,
        scene: &TransportScene,
        surface_light: &mut [f32; 3],
        receiver: &TransportReceiver,
        taps: u8,
    ) {
        let Some((samples, strength)) = self.direct_support(prepared, receiver.position, taps)
        else {
            return;
        };
        if !strength.is_finite() {
            *surface_light = [f32::NAN; 3];
            return;
        }
        let count = f32::from(u8::try_from(samples.len()).unwrap_or(1).max(1));
        for &sample in samples {
            let delta = sub(sample, receiver.position);
            let length = length(delta);
            if length <= 1.0e-6 {
                continue;
            }
            let direction = scale(delta, 1.0 / length);
            let emission = self.emission_factor(direction);
            let cosine = dot(direction, receiver.normal).max(0.0);
            // With bounded color, attenuation, transmission and emission,
            // the tap weight stays finite. A zero product adds at most a signed zero;
            // the sum starts at +0 and cannot acquire -0. Keep poisoned sums
            // and non-finite geometry on the ordinary arithmetic path.
            if (cosine == 0.0 || emission == 0.0)
                && length.is_finite()
                && cosine.is_finite()
                && emission <= 1.0
                && surface_light.iter().all(|value| !value.is_nan())
            {
                continue;
            }
            let throughput = scene.transmittance(receiver.ray_origin, sample);
            if throughput <= 0.0 {
                continue;
            }
            let weight =
                self.tap_weight(strength, throughput, emission, count, receiver.attenuation);
            accumulate_surface_energy(surface_light, weight, cosine);
        }
    }

    fn visibility(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        ray_origin: [f32; 3],
        taps: u8,
        emission_weighted: bool,
    ) -> (f32, [f32; 3]) {
        let total = f32::from(
            u8::try_from(self.shape.sample_count(taps))
                .unwrap_or(1)
                .max(1),
        );
        let mut transmitted = 0.0_f32;
        let mut direction = [0.0_f32; 3];
        let mut centre_direction = [0.0_f32; 3];
        let mut first = true;
        self.shape.for_each_sample(taps, |offset| {
            let sample = add(self.position, offset);
            let throughput = scene.transmittance(ray_origin, sample);
            if throughput <= 0.0 {
                return;
            }
            let to_light = sub(sample, point);
            let distance = length(to_light);
            if distance > 1.0e-6 {
                let unit = scale(to_light, 1.0 / distance);
                let weight = throughput
                    * if emission_weighted {
                        self.emission_factor(unit)
                    } else {
                        1.0
                    };
                transmitted += weight;
                direction = add(direction, scale(unit, weight));
                if first {
                    centre_direction = unit;
                    first = false;
                }
            }
        });
        if transmitted <= 0.0 {
            return (0.0, [0.0; 3]);
        }
        let visible_fraction = transmitted / total;
        (visible_fraction, normalize_or(direction, centre_direction))
    }

    fn direct_from(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        ray_origin: [f32; 3],
        taps: u8,
    ) -> ([f32; 3], [f32; 3]) {
        let (weight, direction, _) = self.direct_with_visibility(scene, point, ray_origin, taps);
        (weight, direction)
    }

    /// Evaluate at the shared shading point while tracing from its safe origin.
    fn direct_with_visibility(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        ray_origin: [f32; 3],
        taps: u8,
    ) -> ([f32; 3], [f32; 3], f32) {
        if !self.intensity.is_finite() || self.intensity <= 0.0 {
            return ([0.0; 3], [0.0; 3], 0.0);
        }
        if !self.reaches(point) {
            return ([0.0; 3], [0.0; 3], 0.0);
        }
        let (visible_fraction, average) = self.visibility(scene, point, ray_origin, taps, true);
        if visible_fraction <= 0.0 {
            return ([0.0; 3], [0.0; 3], 0.0);
        }
        // The shape term uses the emitter's own reach convention on the
        // authored falloff curve; the visible tap fraction is the soft shadow.
        let falloff_distance = if self.directional {
            self.horizontal_distance(point)
        } else {
            length(sub(self.position, point))
        };
        let shape = self.falloff.factor(falloff_distance / self.range);
        if !shape.is_finite() || shape <= 0.0 {
            return ([0.0; 3], [0.0; 3], 0.0);
        }
        let strength = crate::engine::lighting::LOCAL_LIGHT_STRENGTH
            * self.intensity
            * self.height_factor
            * shape
            * visible_fraction;
        if !strength.is_finite() {
            // Propagate overflow to the solve's numeric validator instead of
            // silently removing an invalid emitter from the lighting field.
            return ([f32::NAN; 3], [0.0; 3], visible_fraction);
        }
        if strength <= 0.0 {
            return ([0.0; 3], [0.0; 3], 0.0);
        }
        let weight = [
            self.color[0] * strength,
            self.color[1] * strength,
            self.color[2] * strength,
        ];
        (weight, average, visible_fraction)
    }
}

/// A decoded lightmap receiver: one atlas texel with its world position and
/// orientation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransportReceiver {
    /// World-space position of the texel, already offset off its surface.
    pub position: [f32; 3],
    /// Ray origin inset by a numerical bound from the chart boundary. Shading
    /// and cache positions stay shared across coplanar chart edges.
    pub ray_origin: [f32; 3],
    /// Surface normal at the texel.
    pub normal: [f32; 3],
    /// Diffuse albedo at the texel.
    pub albedo: [f32; 3],
    /// World-space area the texel covers, in square metres.
    pub area: f32,
    /// Index of the scene triangle the texel belongs to, or `u32::MAX` when
    /// no triangle was close enough. The bounce cache uses it to read a hit
    /// surface's own light instead of a co-planar surface across a wall.
    pub surface: u32,
    /// Per-channel water extinction this receiver's gathered light passes
    /// through, computed once from the scene's water bodies: `[1; 3]` above
    /// every surface, and `exp(-sigma_c * depth)` per overlapped body for a
    /// receiver below one. It multiplies the direct weights, the bounce gains
    /// and the authored baseline target exactly once each, so the physical
    /// solve and the chart/probe fill describe one water tint.
    pub attenuation: [f32; 3],
}

/// One resolved water body the solve transmits through and attenuates in.
///
/// Mirrors [`crate::engine::level::WaterVolume`] as plain scene data: the level's own
/// resolution decides the footprint, surface and bottom, and the solver only
/// needs the footprint, the vertical extent and the extinction to decide how much
/// light reaches a point below the surface. The corresponding surface
/// triangles are marked [`TransportTriangle::transmissive`] at build time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransportWaterBody {
    /// Resolved footprint shape.
    pub shape: WaterShape,
    /// Footprint minimum X.
    pub x0: f32,
    /// Footprint maximum X.
    pub x1: f32,
    /// Footprint minimum Z.
    pub z0: f32,
    /// Footprint maximum Z.
    pub z1: f32,
    /// Resolved circle radius, or zero for rectangles.
    pub radius: f32,
    /// World Y of the free surface.
    pub surface_y: f32,
    /// World Y of the resolved bottom.
    pub bottom_y: f32,
    /// Per-channel extinction, per metre of vertical submerged path.
    pub extinction: [f32; 3],
}

impl TransportWaterBody {
    /// One body from a resolved level water volume, with the solver's
    /// calibrated extinction.
    #[must_use]
    pub const fn from_volume(volume: &crate::engine::level::WaterVolume) -> Self {
        Self {
            shape: volume.shape,
            x0: volume.x0.min(volume.x1),
            x1: volume.x0.max(volume.x1),
            z0: volume.z0.min(volume.z1),
            z1: volume.z0.max(volume.z1),
            radius: volume.radius,
            surface_y: volume.surface_y,
            bottom_y: volume.bottom_y,
            extinction: super::tuning::WATER_EXTINCTION_PER_M,
        }
    }
}

/// One probe's authored baseline target and the room it resolves to.
///
/// The target is the room area's baseline above [`AMBIENT_LEVEL`] at the
/// probe's own position, before water attenuation; the room is the same
/// [`LevelLighting::room_index_at_height`] resolution the compiler's own probe
/// labelling uses; the position drives continuous fill lookup independently of
/// room groups or chart boundaries.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProbeTarget {
    /// World position used by the continuous fixture-support field.
    pub position: [f32; 3],
    /// Target per channel, before water attenuation.
    pub target: [f32; 3],
    /// Resolved room index, or `-1` outside every room.
    pub room: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ProbeLattice {
    min: [f32; 3],
    cell: f32,
    dims: [usize; 3],
}

impl ProbeLattice {
    fn count(self) -> usize {
        self.dims
            .iter()
            .fold(1_usize, |count, dim| count.saturating_mul(*dim))
    }

    fn position(self, index: usize) -> [f32; 3] {
        let indices = <[usize; 3]>::from(lattice_from_index(index, self.dims))
            .map(|value| f32::from(u16::try_from(value).unwrap_or(u16::MAX)));
        let centre = |axis_index, min| lattice_axis_centre(min, axis_index, self.cell);
        [
            centre(indices[0], self.min[0]),
            centre(indices[1], self.min[1]),
            centre(indices[2], self.min[2]),
        ]
    }
}

/// One solved chart: the receiver set plus its HDR texels.
#[derive(Clone, Debug, PartialEq)]
pub struct SolvedChart {
    /// The receivers, row-major like the chart.
    pub receivers: Vec<TransportReceiver>,
    /// The solved texels, row-major like the chart.
    pub texels: Vec<LightmapTexel>,
}

/// The complete transport result of one variant.
#[derive(Clone, Debug, PartialEq)]
pub struct TransportSolution {
    /// The always-on solve, one entry per chart in plan order.
    pub charts: Vec<SolvedChart>,
    /// One entry per switchable light, in the order the caller supplied: the
    /// light index and its own contribution per chart.
    pub switchable: Vec<(usize, Vec<SolvedChart>)>,
    /// Primary direct-pass visibility rays (not secondary-hit shadow queries).
    pub direct_rays: usize,
    /// Gather directions evaluated, including geometric-horizon rejections.
    pub bounce_rays: usize,
    /// Occupied cells in the last bounce pass's cache.
    pub cache_cells: usize,
}

/// One solve: the chart result plus the optional probe field.
#[derive(Clone, Debug, PartialEq)]
pub struct TransportSolve {
    /// The per-chart solved texels.
    pub solution: TransportSolution,
    /// The prepared irradiance field for moving objects, when requested. Probe
    /// rooms are unassigned (`-1`) until the compiler labels them.
    pub probes: Option<ProbeField>,
}

/// Solver budget and quality selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SolveOptions {
    /// Emitter taps per axis, clamped to `1..=3`.
    pub taps_per_axis: u8,
    /// Diffuse bounce gathers, clamped to `0..=3`.
    pub bounces: u8,
    /// Bounce rays one receiver traces per bounce pass, clamped to
    /// `1..=MAX_BOUNCE_RAYS`.
    pub gather_samples: usize,
    /// Worker threads; `1` selects the serial reference path.
    pub workers: usize,
}

impl Default for SolveOptions {
    fn default() -> Self {
        Self {
            taps_per_axis: 2,
            bounces: 1,
            gather_samples: 32,
            workers: 1,
        }
    }
}

/// The static triangle set, its BVH and the lights, ready to solve against.
///
/// Built once per package variant by the compiler and then queried from every
/// worker; nothing in it changes during a solve.
pub struct TransportScene {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    acceleration_identity: std::sync::Arc<()>,
    triangles: Vec<TransportTriangle>,
    /// Alpha coverage belongs to the authored material; geometry stays compact.
    surface_alpha: Vec<Option<TransportAlphaSurface>>,
    /// Scene-local authored material identities; zero retains the analytical
    /// albedo boundary contract when no production material metadata exists.
    surface_materials: Vec<u32>,
    /// Ray-tree nodes containing Blend surfaces, for a sparse throughput walk.
    blend_nodes: Vec<bool>,
    finite_shadow_transmission: bool,
    /// Physical samples per metre, before integer chart dimensions are rounded.
    chart_sample_density: Vec<f32>,
    order: Vec<u32>,
    /// Ray kernels need corners and identity, rather than shading/material data.
    /// Packed leaf data avoids chasing the larger shading/material records.
    ray_triangles: Vec<RayTriangle>,
    ray_nodes: Vec<BvhNode>,
    /// Original traversal resolves equal-distance surfaces deterministically.
    legacy_ray_triangles: Vec<RayTriangle>,
    nodes: Vec<BvhNode>,
    emitters: Vec<TransportEmitter>,
    prepared_emitters: Vec<PreparedEmitter>,
    /// Stable representative source and member sources of each authored circuit.
    switchable_groups: Vec<(usize, Vec<usize>)>,
    global_lights: Vec<crate::engine::lighting::directional::DirectionalLight>,
    prepared_global_lights: Vec<PreparedGlobalLight>,
    /// Resolved water bodies the solve transmits through and attenuates in.
    water: Vec<TransportWaterBody>,
    /// Per-texel authored baseline target in receiver order (see
    /// [`receiver_targets`]); empty when the scene predates a real chart plan.
    receiver_target: Vec<[f32; 3]>,
    /// Per-probe authored baseline target and room in flat probe order (see
    /// [`probe_targets`]); empty when no probe lattice was supplied.
    probe_target: Vec<ProbeTarget>,
    /// Original receiver layout and its validated phase. Both remain fixed
    /// across target preparation and the solve; legacy callers use the centre.
    probe_layout: Option<(ProbeLattice, ProbeLattice)>,
    /// Winning GPU placement, in lattice order. Zero denotes an unplaced probe.
    probe_phase_rooms: Option<std::sync::Arc<[u32]>>,
    /// (Scene emitter slot, stable compiled source ID) for direct energy
    /// replaced by runtime receiver evaluation. Unselected sources stay baked.
    runtime_direct_lights: Vec<(usize, u32)>,
    /// Radiance an escaping bounce ray sees, per linear channel. Zero unless
    /// the level authored a sky with a nonzero `ambient`.
    sky_radiance: [f32; 3],
}

impl std::fmt::Debug for TransportScene {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransportScene")
            .field("triangles", &self.triangles.len())
            .field("nodes", &self.nodes.len())
            .field("emitters", &self.emitters.len())
            .field("global_lights", &self.global_lights.len())
            .field("water", &self.water.len())
            .field("receiver_target", &self.receiver_target.len())
            .field("probe_target", &self.probe_target.len())
            .finish_non_exhaustive()
    }
}

/// Compact, contiguous BVH-leaf input: 48 bytes in each packed order.
/// Full triangles remain authoritative for surfaces/materials and probes.
struct RayTriangle {
    corners: [[f32; 3]; 3],
    surface: u32,
    /// Preserve the original box eligibility independently of the ray layout.
    canonical_leaf: u32,
    transmissive: bool,
}

impl RayTriangle {
    fn canonical_entry(
        &self,
        nodes: &[BvhNode],
        origin: [f32; 3],
        inverse: [f32; 3],
        check: bool,
    ) -> Option<f32> {
        if !check {
            return Some(0.0);
        }
        nodes
            .get(usize::try_from(self.canonical_leaf).ok()?)
            .and_then(|leaf| slab_entry(leaf, origin, inverse, f32::INFINITY))
    }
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

/// Calls `visit(u, v)` for every texel of one chart, rows then columns, in the
/// order [`TransportScene::receivers`] emits receivers.
///
/// Every walk that must line up with the solved texel list (receiver
/// construction, [`receiver_targets`], [`probe_targets`]) goes through this
/// one loop so the orders cannot drift apart. A zero-sized axis emits nothing.
fn for_each_texel(chart: &Chart, mut visit: impl FnMut(f32, f32)) {
    let width = usize::try_from(chart.width).unwrap_or(0);
    let height = usize::try_from(chart.height).unwrap_or(0);
    if width == 0 || height == 0 {
        return;
    }
    for j in 0..height {
        let v = texel_axis(j, height);
        for i in 0..width {
            let u = texel_axis(i, width);
            visit(u, v);
        }
    }
}

/// Separate the origin by a bound on single-precision position rounding.
/// The bound depends on world-coordinate magnitude, never on ray length, so
/// a long grazing ray cannot acquire a larger geometric light-leak allowance.
pub(crate) fn receiver_position(point: [f32; 3], normal: [f32; 3]) -> [f32; 3] {
    let magnitude = point
        .iter()
        .fold(1.0_f32, |scale, value| scale.max(value.abs()));
    let offset = SURFACE_OFFSET_M * magnitude;
    [
        normal[0].mul_add(offset, point[0]),
        normal[1].mul_add(offset, point[1]),
        normal[2].mul_add(offset, point[2]),
    ]
}

/// Select the owning side of an edge before the normal separation. A texel
/// exactly on a two-sided wall/riser cannot infer that side from the hit
/// triangle's winding. Inset only boundary samples by a few rounding steps
/// toward their patch interior; this cannot cross the adjoining solid face.
fn receiver_ray_origin(patch: &LightmapPatch, u: f32, v: f32, normal: [f32; 3]) -> [f32; 3] {
    let point = patch.point_at(u, v);
    let magnitude = point
        .iter()
        .fold(1.0_f32, |scale, value| scale.max(value.abs()));
    let inset = 2.0 * SURFACE_OFFSET_M * magnitude;
    if patch.is_triangular() {
        let (inner_u, inner_v) = triangle_receiver_uv(patch, u, v, inset);
        return receiver_position(patch.point_at(inner_u, inner_v), normal);
    }
    let (width, height) = patch.extent_m();
    let inset_axis = |coordinate: f32, extent: f32| {
        if extent > 0.0 {
            let margin = (inset / extent).min(0.25);
            coordinate.clamp(margin, 1.0 - margin)
        } else {
            coordinate
        }
    };
    receiver_position(
        patch.point_at(inset_axis(u, width), inset_axis(v, height)),
        normal,
    )
}

/// All three triangle edges own an air side, including the chart diagonal.
/// Use physical edge altitudes so acute clipped corners get the same rounding
/// separation as rectangular charts. Interior samples retain their location.
fn triangle_receiver_uv(patch: &LightmapPatch, u: f32, v: f32, inset: f32) -> (f32, f32) {
    let (mut unit_u, mut unit_v) = (u.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    if unit_u + unit_v > 1.0 {
        (unit_u, unit_v) = (1.0 - unit_v, 1.0 - unit_u);
    }
    let area = length(cross3(patch.u_axis, patch.v_axis));
    let opposite_edges = [
        length(sub(patch.v_axis, patch.u_axis)),
        length(patch.v_axis),
        length(patch.u_axis),
    ];
    let weights = [1.0 - unit_u - unit_v, unit_u, unit_v];
    let toward_centre =
        weights
            .into_iter()
            .zip(opposite_edges)
            .fold(0.0_f32, |amount, (weight, edge)| {
                let margin = (inset * edge / area).min(0.25);
                if weight < margin {
                    amount.max((margin - weight) / (1.0 / 3.0 - weight))
                } else {
                    amount
                }
            });
    (
        (1.0 / 3.0 - unit_u).mul_add(toward_centre, unit_u),
        (1.0 / 3.0 - unit_v).mul_add(toward_centre, unit_v),
    )
}

/// The authored baseline target of one position inside a resolved room: the
/// room area's baseline less [`AMBIENT_LEVEL`], per channel, clamped at zero.
///
/// This is the smooth floor's value at zero physical illumination: a
/// fixture-free room's baseline is exactly [`AMBIENT_LEVEL`], so its target is
/// exactly zero and deliberate darkness is preserved.
fn target_in_room(lighting: &LevelLighting, room: usize, x: f32, z: f32) -> [f32; 3] {
    let baseline = lighting.baseline_in_room(room, x, z).to_array();
    baseline.map(|channel| {
        let value = channel - AMBIENT_LEVEL;
        if value.is_finite() {
            value.max(0.0)
        } else {
            0.0
        }
    })
}

/// The authored baseline target and resolved room at one world position: the
/// baseline of the room whose air contains it, or zero and `-1` outside every
/// room.
fn target_and_room_at(lighting: &LevelLighting, point: [f32; 3]) -> ([f32; 3], i32) {
    lighting
        .room_index_at_height(point[0], point[1], point[2])
        .map_or(([0.0; 3], -1), |room| {
            (
                target_in_room(lighting, room, point[0], point[2]),
                i32::try_from(room).unwrap_or(i32::MAX),
            )
        })
}

/// Architectural receivers share the same spatial fill, including ceilings.
const fn chart_receives_fill(kind: PatchKind) -> bool {
    matches!(
        kind,
        PatchKind::Floor | PatchKind::Wall | PatchKind::Skirt | PatchKind::Ceiling
    )
}

/// Fill eligibility in the same flat order as the chart receivers.
fn chart_fill_eligibility(charts: &[(LightmapPatch, Chart)]) -> impl Iterator<Item = bool> + '_ {
    charts.iter().flat_map(|(patch, chart)| {
        let count = usize::try_from(chart.width)
            .unwrap_or(0)
            .saturating_mul(usize::try_from(chart.height).unwrap_or(0));
        std::iter::repeat_n(chart_receives_fill(patch.kind), count)
    })
}

/// Smooth, chart-independent protection against a broken near-black solve.
/// At zero light this adds the authored target; at four times the target it
/// joins the unchanged physical solve with a continuous first derivative.
/// The output slope is always at least one half, unlike a hard minimum which
/// erases every gradient below its threshold. Zero targets preserve darkness.
#[expect(
    clippy::suboptimal_flops,
    reason = "The authored fill curve retains its rounded cutoff and separates the multiply from subtraction."
)]
fn baseline_fill(current: f32, target: f32) -> f32 {
    if !target.is_finite() || target <= 0.0 || !current.is_finite() {
        return 0.0;
    }
    let remaining = (1.0 - 0.25 * (current / target)).max(0.0);
    target * remaining * remaining
}

/// Add the smooth floor at the receiver normal without changing the stored
/// directional moment. Inverting the reconstruction's common colour ratio
/// makes the requested lift exact, even for coloured directional light.
fn fill_texel(texel: &mut LightmapTexel, normal: [f32; 3], target: [f32; 3]) {
    let current = texel.light_at(normal);
    let fill = [
        baseline_fill(current[0], target[0]),
        baseline_fill(current[1], target[1]),
        baseline_fill(current[2], target[2]),
    ];
    let added: f32 = fill.iter().sum();
    if added <= 0.0 {
        return;
    }
    let new_mean = texel.irradiance.iter().sum::<f32>() + added;
    let new_light = current.iter().sum::<f32>() + added;
    for ((slot, current_light), added_light) in texel.irradiance.iter_mut().zip(current).zip(fill) {
        *slot = (current_light + added_light) * (new_mean / new_light);
    }
}

/// The authored baseline target of every chart texel, in exactly the order
/// [`TransportScene::receivers`] builds receivers.
///
/// A hinted wall texel uses the room whose air strictly contains its surface
/// point, then its chart's strictly resolved room, then the face's parent hint.
/// Roomless wall receivers and other families keep the patch's resolved `room`
/// hint when set. A texel in no room resolves by the historical footprint
/// lookup. A certified open coplanar floor join caps only the extra target in
/// its bounded strip. The same cap applies on a certified continuous wall
/// when the air path along its face is clear. The target is the room area's
/// baseline above [`AMBIENT_LEVEL`], not the full vertex-lit sample. The continuous soft floor
/// preserves at least half the physical gradient and becomes the identity above
/// four times the target. A texel in no room gets zero.
/// The lookup is the baked zone grid, so it stays cheap per texel.
///
/// Targets are produced for *every* chart so the list stays index-aligned
/// with [`TransportScene::receivers`]; [`chart_receives_fill`] is the single
/// decision of which kinds the fill pass consumes
/// ([`TransportScene::apply_chart_fill`]).
#[must_use]
pub fn receiver_targets(
    lighting: &LevelLighting,
    charts: &[(LightmapPatch, Chart)],
) -> Vec<[f32; 3]> {
    use super::floor_recovery::{FloorRecovery, WallRecovery};

    let floor_recovery = FloorRecovery::new(lighting, charts);
    let wall_recovery = WallRecovery::new(lighting, charts);
    let target = |room, x, z| target_in_room(lighting, room, x, z);
    let mut out = Vec::new();
    for (patch, chart) in charts {
        let width = usize::try_from(chart.width).unwrap_or(0);
        let height = usize::try_from(chart.height).unwrap_or(0);
        out.reserve(width.saturating_mul(height));
        if width == 0 || height == 0 {
            continue;
        }
        let floor_join = floor_recovery.for_patch(patch);
        let wall_join = wall_recovery.for_patch(lighting, patch);
        let wall_owner = (patch.kind == PatchKind::Wall && patch.room.is_some())
            .then(|| {
                let centre = patch.point_at(0.5, 0.5);
                lighting.room_index_strict_at_height(centre[0], centre[1], centre[2])
            })
            .flatten();
        for_each_texel(chart, |u, v| {
            let point = patch.point_at(u, v);
            let origin = receiver_ray_origin(patch, u, v, patch_normal(patch));
            let resolved = if patch.kind == PatchKind::Wall && patch.room.is_some() {
                lighting
                    .room_index_strict_at_height(point[0], point[1], point[2])
                    .or(wall_owner)
                    .or(patch.room)
            } else {
                patch.room
            };
            let room =
                resolved.or_else(|| lighting.room_index_at_height(point[0], point[1], point[2]));
            let original = room.map_or([0.0; 3], |room_index| {
                target(room_index, origin[0], origin[2])
            });
            let floor_target = floor_join.cap(point, target, original);
            out.push(wall_join.cap(lighting, room, point, origin, target, floor_target));
        });
    }
    out
}

/// The authored baseline target and room of every probe, in the flat probe
/// order [`bake_probe_field`] writes.
///
/// The probe lattice is the one the chart receiver set implies, so the target
/// vector lines up index for index with the baked field. A probe is an air
/// point: its room is resolved by height at its own position, and a probe
/// outside every room gets zero and room `-1`, exactly like a texel.
#[must_use]
pub fn probe_targets(
    lighting: &LevelLighting,
    charts: &[(LightmapPatch, Chart)],
) -> Vec<ProbeTarget> {
    chart_probe_lattice(charts).map_or_default(|lattice| lattice_probe_targets(lighting, lattice))
}

fn chart_probe_lattice(charts: &[(LightmapPatch, Chart)]) -> Option<ProbeLattice> {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    for (patch, chart) in charts {
        let width = usize::try_from(chart.width).unwrap_or(0);
        let height = usize::try_from(chart.height).unwrap_or(0);
        positions.reserve(width.saturating_mul(height));
        if width == 0 || height == 0 {
            continue;
        }
        let normal = patch_normal(patch);
        for_each_texel(chart, |u, v| {
            positions.push(receiver_position(patch.point_at(u, v), normal));
        });
    }
    let (min, cell, dims) = probe_lattice(positions.iter())?;
    Some(ProbeLattice { min, cell, dims })
}

fn lattice_probe_targets(lighting: &LevelLighting, lattice: ProbeLattice) -> Vec<ProbeTarget> {
    let count = lattice.count();
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let position = lattice.position(index);
        let (target, room) = target_and_room_at(lighting, position);
        out.push(ProbeTarget {
            position,
            target,
            room,
        });
    }
    out
}

fn probe_room_coverage(
    lattice: ProbeLattice,
    room_count: usize,
    owner: &impl Fn([f32; 3]) -> Option<usize>,
    valid_air: &impl Fn([f32; 3]) -> Option<usize>,
) -> Vec<bool> {
    let mut covered = vec![false; room_count];
    let mut remaining = room_count;
    for index in 0..lattice.count() {
        let position = lattice.position(index);
        let Some(room) = owner(position) else {
            continue;
        };
        if covered.get(room).is_some_and(|value| !value)
            && valid_air(position) == Some(room)
            && let Some(value) = covered.get_mut(room)
        {
            *value = true;
            remaining = remaining.saturating_sub(1);
            if remaining == 0 {
                break;
            }
        }
    }
    covered
}

fn probe_room_counts(
    lattice: ProbeLattice,
    room_count: usize,
    owner: &impl Fn([f32; 3]) -> Option<usize>,
    valid_air: &impl Fn([f32; 3]) -> Option<usize>,
) -> Vec<usize> {
    let mut counts = vec![0_usize; room_count];
    for index in 0..lattice.count() {
        let position = lattice.position(index);
        let Some(room) = owner(position) else {
            continue;
        };
        if counts.get(room).is_some()
            && valid_air(position) == Some(room)
            && let Some(count) = counts.get_mut(room)
        {
            *count = count.saturating_add(1);
        }
    }
    counts
}

fn choose_probe_phase(
    original: ProbeLattice,
    room_count: usize,
    owner: impl Fn([f32; 3]) -> Option<usize>,
    valid_air: impl Fn([f32; 3]) -> Option<usize>,
) -> ProbeLattice {
    let baseline = probe_room_coverage(original, room_count, &owner, &valid_air);
    let mut balance = ProbePhaseBalance::new(&baseline);
    if balance.baseline_count == room_count {
        return original;
    }
    let mut best = original;
    for candidate in probe_phase_candidates(original) {
        let counts = probe_room_counts(candidate, room_count, &owner, &valid_air);
        if balance.improves(counts) {
            best = candidate;
        }
    }
    best
}

fn probe_phase_candidates(original: ProbeLattice) -> impl Iterator<Item = ProbeLattice> {
    // The original plus 63 distinct phases; there is no spacing/cap change.
    const PHASES: [f32; 4] = [0.0, -0.25, 0.25, -0.5];
    PHASES.into_iter().flat_map(|x| {
        PHASES.into_iter().flat_map(move |y| PHASES.into_iter().map(move |z| [x, y, z]))
    }).skip(1).map(move |shift| {
        #[expect(
            clippy::suboptimal_flops,
            reason = "Rounding the phase shift before addition preserves probe positions and room-coverage ties."
        )]
        let min = [
            original.min[0] + shift[0] * original.cell,
            original.min[1] + shift[1] * original.cell,
            original.min[2] + shift[2] * original.cell,
        ];
        ProbeLattice { min, ..original }
    })
}

struct ProbePhaseBalance<'a> {
    baseline: &'a [bool],
    baseline_count: usize,
    best_count: usize,
    best_balance: Vec<usize>,
}

impl<'a> ProbePhaseBalance<'a> {
    fn new(baseline: &'a [bool]) -> Self {
        let baseline_count = baseline.iter().filter(|value| **value).count();
        Self {
            baseline,
            baseline_count,
            best_count: baseline_count,
            best_balance: Vec::new(),
        }
    }

    fn improves(&mut self, mut counts: Vec<usize>) -> bool {
        if self
            .baseline
            .iter()
            .zip(&counts)
            .any(|(required, count)| *required && *count == 0)
        {
            return false;
        }
        let count = counts.iter().filter(|value| **value > 0).count();
        if count <= self.baseline_count {
            return false;
        }
        // Balance the least populated rooms first. Equal scores keep the earlier phase.
        counts.sort_unstable();
        if count > self.best_count || (count == self.best_count && counts > self.best_balance) {
            self.best_count = count;
            self.best_balance = counts;
            return true;
        }
        false
    }
}

/// The origin, cell size and counts of the probe lattice a receiver set
/// implies, or `None` when the set is empty or not finite.
///
/// [`bake_probe_field`] and [`probe_targets`] both derive the lattice here, so
/// the baked field and its targets cannot disagree about the grid.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    reason = "Finite extents and positive spacing yield axis counts clamped to 1..=64 before truncation; the resulting small counts convert exactly back to f32 for centering."
)]
fn probe_lattice<'a>(
    positions: impl IntoIterator<Item = &'a [f32; 3]>,
) -> Option<([f32; 3], f32, [usize; 3])> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for position in positions {
        if !position.iter().all(|value| value.is_finite()) {
            return None;
        }
        for axis in 0..3 {
            if let (Some(value), Some(low), Some(high)) =
                (position.get(axis), min.get_mut(axis), max.get_mut(axis))
            {
                *low = low.min(*value);
                *high = high.max(*value);
            }
        }
    }
    if !min[0].is_finite() || !min.iter().all(|value| value.is_finite()) {
        return None;
    }
    if !max.iter().all(|value| value.is_finite()) {
        return None;
    }
    let cap = f32::from(
        u16::try_from(crate::engine::lighting::probes::MAX_PROBE_CELLS).unwrap_or(u16::MAX),
    );
    for (high, low) in max.iter_mut().zip(min) {
        if *high - low < crate::engine::lighting::probes::PROBE_SPACING_M {
            *high = low + crate::engine::lighting::probes::PROBE_SPACING_M;
        }
    }
    let extent = sub(max, min);
    if !extent
        .iter()
        .all(|value| value.is_finite() && *value >= 0.0)
    {
        return None;
    }
    let cell = extent.iter().fold(
        crate::engine::lighting::probes::PROBE_SPACING_M,
        |cell, current_cell| cell.max(current_cell / cap),
    );
    let dims = extent.map(|size| (size / cell).ceil().clamp(1.0, cap) as usize);
    // Keep every axis centered in the authored bounds, including an axis
    // smaller than a cell after a large world forces coarser spacing.
    for ((low, high), count) in min.iter_mut().zip(max).zip(dims) {
        #[expect(
            clippy::suboptimal_flops,
            reason = "Centre placement retains separately rounded products and subtraction to preserve exact probe locations."
        )]
        let lower_bound = f32::midpoint(*low, high) - 0.5 * count as f32 * cell;
        *low = lower_bound;
    }
    Some((min, cell, dims))
}

impl TransportScene {
    /// Builds the scene and its acceleration structure.
    ///
    /// Returns `None` for malformed triangles/emitters or a triangle count
    /// beyond [`MAX_TRANSPORT_TRIANGLES`]. Geometry preparation counts skipped
    /// degenerate triangles before constructing this validated scene.
    #[must_use]
    pub fn new(triangles: Vec<TransportTriangle>, emitters: Vec<TransportEmitter>) -> Option<Self> {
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
            || emitters.iter().any(|emitter| !emitter.is_valid())
        {
            return None;
        }
        let hierarchy_started = std::time::Instant::now();
        let count = triangles.len();
        let mut order: Vec<u32> = (0..count)
            .map(|index| u32::try_from(index).unwrap_or(u32::MAX))
            .collect();
        let centroids: Vec<[f32; 3]> = triangles
            .iter()
            .map(|triangle| scale(add(add(triangle.p0, triangle.p1), triangle.p2), 1.0 / 3.0))
            .collect();
        let mut nodes: Vec<BvhNode> = Vec::with_capacity(count.saturating_mul(2).max(1));
        if count > 0 {
            let _build_node_status =
                build_node(&triangles, &centroids, &mut order, &mut nodes, 0, count, 0);
        }
        let mut canonical_leaves = vec![0_u32; count];
        for (index, node) in nodes.iter().enumerate().filter(|(_, node)| node.count > 0) {
            let first = usize::try_from(node.first).ok()?;
            let end = first.checked_add(usize::try_from(node.count).ok()?)?;
            for surface in order.get(first..end)? {
                *canonical_leaves.get_mut(usize::try_from(*surface).ok()?)? =
                    u32::try_from(index).ok()?;
            }
        }
        let pack = |indices: &[u32]| {
            indices
                .iter()
                .map(|index| {
                    let slot = usize::try_from(*index).ok()?;
                    let triangle = triangles.get(slot)?;
                    Some(RayTriangle {
                        corners: [triangle.p0, triangle.p1, triangle.p2],
                        surface: *index,
                        canonical_leaf: *canonical_leaves.get(slot)?,
                        transmissive: triangle.transmissive,
                    })
                })
                .collect::<Option<Vec<_>>>()
        };
        let legacy_ray_triangles = pack(&order)?;
        let canonical_ms = hierarchy_started.elapsed().as_secs_f64() * 1_000.0_f64;
        let ray_started = std::time::Instant::now();
        let (ray_nodes, ray_order) = bvh::build(&triangles, &centroids);
        let ray_triangles = pack(&ray_order)?;
        crate::engine::logging::info(format_args!(
            "[transport-structure] triangles={count} canonical_bvh_ms={canonical_ms:.3} ray_bvh_ms={:.3}",
            ray_started.elapsed().as_secs_f64() * 1_000.0_f64
        ));
        Some(Self {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            acceleration_identity: std::sync::Arc::new(()),
            triangles,
            surface_alpha: Vec::new(),
            surface_materials: Vec::new(),
            blend_nodes: Vec::new(),
            finite_shadow_transmission: true,
            chart_sample_density: Vec::new(),
            order,
            ray_triangles,
            ray_nodes,
            legacy_ray_triangles,
            nodes,
            prepared_emitters: emitters.iter().map(PreparedEmitter::new).collect(),
            emitters,
            switchable_groups: Vec::new(),
            global_lights: Vec::new(),
            prepared_global_lights: Vec::new(),
            water: Vec::new(),
            receiver_target: Vec::new(),
            probe_target: Vec::new(),
            probe_layout: None,
            probe_phase_rooms: None,
            runtime_direct_lights: Vec::new(),
            sky_radiance: [0.0; 3],
        })
    }

    /// Restricts receiver metadata for an explicitly non-final local editor solve.
    /// Geometry, lights, alpha and water remain complete; omitted receivers mean
    /// indirect light beyond the preview halo is approximate. No cache key is reused.
    pub(crate) fn restrict_preview_receivers(
        mut self,
        charts: &[(LightmapPatch, Chart)],
        selected: &[bool],
    ) -> Self {
        let mut offset = 0usize;
        let mut targets = Vec::new();
        let mut density = Vec::new();
        for (index, (_, chart)) in charts.iter().enumerate() {
            let count = usize::try_from(chart.width)
                .unwrap_or(0)
                .saturating_mul(usize::try_from(chart.height).unwrap_or(0));
            if selected.get(index).copied().unwrap_or(false) {
                targets.extend_from_slice(
                    self.receiver_target
                        .get(offset..offset.saturating_add(count))
                        .unwrap_or_default(),
                );
                if let Some(value) = self.chart_sample_density.get(index) {
                    density.push(*value);
                }
            }
            offset = offset.saturating_add(count);
        }
        self.receiver_target = targets;
        self.chart_sample_density = density;
        self.probe_target.clear();
        self.probe_layout = None;
        self.probe_phase_rooms = None;
        self
    }

    /// Attaches the resolved water bodies the solve transmits through and
    /// attenuates in.
    #[must_use]
    pub fn with_water(mut self, water: Vec<TransportWaterBody>) -> Self {
        self.water = water;
        self
    }

    /// Attach one scene-local authored material identity per triangle. A
    /// nonzero shared identity permits incident light to continue across
    /// texture colour variation; zero keeps the conservative albedo guard.
    #[must_use]
    pub fn with_surface_materials(mut self, identities: Vec<u32>) -> Option<Self> {
        if identities.len() != self.triangles.len() {
            return None;
        }
        self.surface_materials = identities;
        Some(self)
    }

    fn same_surface_material(
        &self,
        left: u32,
        right: u32,
        left_albedo: [f32; 3],
        right_albedo: [f32; 3],
    ) -> bool {
        let identity = |surface| {
            self.surface_materials
                .get(usize::try_from(surface).unwrap_or(usize::MAX))
                .copied()
                .unwrap_or(0)
        };
        match (identity(left), identity(right)) {
            (0, 0) => {
                left_albedo
                    .iter()
                    .zip(right_albedo)
                    .all(|(reference_value, candidate_value)| {
                        (*reference_value - candidate_value).abs() <= 1.0e-5
                    })
            }
            (left_identity, right_identity) => {
                left_identity != 0 && left_identity == right_identity
            }
        }
    }

    /// Attach chart densities in plan order, independent of atlas dimensions.
    /// An empty table retains the analytical chart-spacing fallback.
    #[must_use]
    pub fn with_chart_sample_density(mut self, density: Vec<f32>) -> Option<Self> {
        if density
            .iter()
            .any(|value| !value.is_finite() || *value <= 0.0 || !value.recip().is_finite())
        {
            return None;
        }
        self.chart_sample_density = density;
        Some(self)
    }

    pub(super) fn chart_sample_pitch(&self, chart: usize) -> Option<f32> {
        self.chart_sample_density
            .get(chart)
            .map(|density| density.recip())
    }

    /// Map-wide directional sources, evaluated with infinite visibility rays.
    #[must_use]
    pub fn with_global_lights(
        mut self,
        lights: Vec<crate::engine::lighting::directional::DirectionalLight>,
    ) -> Self {
        self.prepared_global_lights =
            if lights.len() <= crate::engine::level::MAX_GLOBAL_ILLUMINATORS {
                lights.iter().map(PreparedGlobalLight::new).collect()
            } else {
                Vec::new()
            };
        self.global_lights = lights;
        self
    }

    fn accumulate_global(
        &self,
        accumulator: &mut Accumulator,
        origin: [f32; 3],
        normal: Option<[f32; 3]>,
        attenuation: [f32; 3],
        taps: u8,
    ) -> (u64, usize) {
        let mut signature = 0_u64;
        let mut rays = 0_usize;
        let tap_index = usize::from(taps.clamp(1, 3).saturating_sub(1));
        for (index, (light, prepared)) in self
            .global_lights
            .iter()
            .zip(&self.prepared_global_lights)
            .enumerate()
        {
            let (Some(weight), Some(directions)) = (
                prepared.weights.get(tap_index),
                prepared.directions.get(tap_index),
            ) else {
                continue;
            };
            let transmitted_weight = attenuate(*weight, attenuation);
            for (sample, direction) in directions.iter().copied().enumerate() {
                if light.cast_shadows {
                    rays = rays.saturating_add(1);
                }
                let throughput = if light.cast_shadows {
                    let (hit, throughput) = self.intersect_transport(origin, direction);
                    if hit.is_some() { 0.0 } else { throughput }
                } else {
                    1.0
                };
                signature = coverage::visibility_key(
                    signature,
                    index.saturating_mul(9).saturating_add(sample),
                    throughput.to_bits(),
                );
                if throughput <= 0.0 {
                    continue;
                }
                let transmitted = scale(transmitted_weight, throughput);
                if let Some(surface_normal) = normal {
                    accumulate_surface_lobe(accumulator, transmitted, direction, surface_normal);
                } else {
                    accumulate_lobe(accumulator, transmitted, direction);
                }
            }
        }
        (signature, rays)
    }

    /// One physical receiver query shared by coverage and diagnostics.
    /// Returns the actual integral, a per-tap coverage signature and ray count.
    fn direct_sample(
        &self,
        receiver: &TransportReceiver,
        emitters: &[usize],
        global: bool,
        taps: u8,
    ) -> DirectLightingSample {
        self.direct_sample_with(receiver, emitters, global, taps, &mut |origin, sample| {
            self.transmittance(origin, sample)
        })
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn coarse_shadow_segments(
        &self,
        receiver: &TransportReceiver,
        emitters: &[usize],
        taps: u8,
        mut visit: impl FnMut([f32; 3], [f32; 3]),
    ) {
        for index in emitters {
            let (Some(emitter), Some(prepared)) = (
                self.emitters.get(*index),
                self.prepared_emitters.get(*index),
            ) else {
                continue;
            };
            if let Some((samples, strength)) =
                emitter.direct_support(prepared, receiver.position, taps)
                && strength.is_finite()
            {
                for &sample in samples {
                    visit(receiver.ray_origin, sample);
                }
            }
        }
    }

    fn direct_sample_with(
        &self,
        receiver: &TransportReceiver,
        emitters: &[usize],
        global: bool,
        taps: u8,
        coarse_visibility: &mut impl FnMut([f32; 3], [f32; 3]) -> f32,
    ) -> DirectLightingSample {
        let mut result = DirectLightingSample::default();
        for index in emitters {
            let (Some(emitter), Some(prepared)) = (
                self.emitters.get(*index),
                self.prepared_emitters.get(*index),
            ) else {
                continue;
            };
            let (signature, rays) = emitter.accumulate_direct_with(
                prepared,
                self,
                &mut result.light,
                receiver.position,
                receiver.ray_origin,
                Some(receiver.normal),
                receiver.attenuation,
                if taps == COARSE_RECT_AXIS {
                    DirectEmitterTaps::FullSurface
                } else {
                    DirectEmitterTaps::Standard(taps)
                },
                coarse_visibility,
            );
            result.visibility =
                coverage::visibility_key(result.visibility, *index, 0) ^ signature.rotate_left(7);
            result.rays = result.rays.saturating_add(rays);
        }
        if global {
            let (signature, rays) = self.accumulate_global(
                &mut result.light,
                receiver.ray_origin,
                Some(receiver.normal),
                receiver.attenuation,
                taps,
            );
            result.visibility ^= signature.rotate_left(17);
            result.rays = result.rays.saturating_add(rays);
        }
        result
    }

    /// Attaches the per-texel authored baseline targets in receiver order.
    ///
    /// The targets come from [`receiver_targets`] and must cover the same
    /// chart set the solve is called with; a length mismatch fails the solve
    /// rather than silently disabling or misaligning the chart fill.
    #[must_use]
    pub fn with_receiver_target(mut self, target: Vec<[f32; 3]>) -> Self {
        self.receiver_target = target;
        self
    }

    /// Attaches the per-probe authored baseline targets and rooms in flat
    /// probe order.
    ///
    /// The targets come from [`probe_targets`] and are indexed exactly like
    /// the probe lattice [`bake_probe_field`] writes; a length mismatch
    /// fails the bake instead of silently disabling its fill.
    #[must_use]
    pub fn with_probe_target(mut self, target: Vec<ProbeTarget>) -> Self {
        self.probe_target = target;
        self.probe_layout = None;
        self.probe_phase_rooms = None;
        self
    }

    pub(crate) fn probe_phase_rooms(&self) -> Option<&[u32]> {
        self.probe_phase_rooms.as_deref()
    }

    fn probe_is_clear_in_lattice(&self, index: usize, position: [f32; 3]) -> bool {
        self.probe_phase_rooms().map_or_else(
            || self.probe_is_clear(position),
            |rooms| rooms.get(index).is_some_and(|room| *room != 0),
        )
    }

    /// Keep the centred lattice when every room has valid air support. If a
    /// room is missed, test at most 64 deterministic quarter-cell phases using
    /// the compiler's complete placement predicate. A phase must preserve
    /// every originally covered room and recover at least one missing room.
    /// Complete valid-probe counts balance the least populated rooms before
    /// choosing among equally complete phases; one boundary probe is not a
    /// reason to stop the search.
    #[must_use]
    pub(crate) fn with_validated_probe_targets(
        mut self,
        level: &crate::engine::level::LevelDef,
        lighting: &LevelLighting,
        charts: &[(LightmapPatch, Chart)],
    ) -> Option<Self> {
        let Some(original) = chart_probe_lattice(charts) else {
            return Some(self);
        };
        let surfaces = crate::engine::level::LevelSurfaces::new(level);
        let walls = level.collision_aabbs();
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some(mut report) = rtx_bake::request().filter(|report| report.full_transport) {
            match rtx_bake::transport::probes::phase::select(
                &self,
                original,
                &surfaces,
                lighting,
                &walls,
                &mut report,
            ) {
                Ok((selected, rooms)) => {
                    self.probe_target = lattice_probe_targets(lighting, selected);
                    self.probe_layout = Some((original, selected));
                    self.probe_phase_rooms = Some(rooms.into());
                    rtx_bake::record(report);
                    return Some(self);
                }
                Err(error) => {
                    crate::engine::logging::warn(format_args!(
                        "[bake-probe-phase] GPU failure: {error}"
                    ));
                    report.probe_phase_failure = Some(format!("probe phase selection: {error}"));
                    rtx_bake::record(report);
                    if rtx_bake::full_transport_required() {
                        return None;
                    }
                }
            }
        }
        let selected = choose_probe_phase(
            original,
            lighting.rooms().len(),
            |[x, y, z]| lighting.room_index_at_height(x, y, z),
            |position| {
                crate::engine::lighting::probe_placement::placement_at(
                    position, &surfaces, lighting, &self, &walls,
                )
                .0
            },
        );
        self.probe_target = lattice_probe_targets(lighting, selected);
        self.probe_layout = Some((original, selected));
        Some(self)
    }

    /// Selects a bounded, globally stable set of always-on source coefficients.
    /// Entries reference this scene's filtered emitter order and the original
    /// compiled lighting source order respectively. Invalid maps fail the solve.
    #[must_use]
    pub fn with_runtime_direct_lights(mut self, sources: Vec<(usize, u32)>) -> Self {
        self.runtime_direct_lights = sources;
        self
    }

    /// Combines fixtures on an authored circuit into one selectable atlas pass.
    #[must_use]
    pub fn with_switchable_groups(mut self, groups: Vec<(usize, Vec<usize>)>) -> Self {
        self.switchable_groups = groups;
        self
    }

    /// Attaches the sky radiance an escaping bounce ray sees.
    ///
    /// Zero (the default) preserves the historical "an interior has no sky"
    /// behaviour exactly; a level's `sky.ambient` is the only producer.
    #[must_use]
    pub const fn with_sky(mut self, radiance: [f32; 3]) -> Self {
        self.sky_radiance = radiance;
        self
    }

    /// The per-channel water attenuation a point at `position` receives.
    ///
    /// Every body whose footprint contains the point and whose surface is at
    /// or above it contributes `exp(-sigma_c * depth)` with `depth` clamped to
    /// the body's resolved bottom; overlapping bodies multiply. A point above
    /// every surface, outside every footprint, or with a non-finite
    /// coordinate gets `[1; 3]`.
    #[must_use]
    pub fn attenuation_at(&self, position: [f32; 3]) -> [f32; 3] {
        if !position.iter().all(|value| value.is_finite()) {
            return [1.0; 3];
        }
        let mut out = [1.0_f32; 3];
        for body in &self.water {
            if position[1] > body.surface_y
                || !body.shape.contains_footprint(
                    [body.x0, body.x1, body.z0, body.z1],
                    body.radius,
                    [position[0], position[2]],
                )
            {
                continue;
            }
            let reach = (body.surface_y - body.bottom_y).max(0.0);
            let depth = (body.surface_y - position[1]).clamp(0.0, reach);
            if depth <= 0.0 {
                continue;
            }
            for channel in 0..3 {
                let sigma = body
                    .extinction
                    .get(channel)
                    .copied()
                    .unwrap_or(0.0)
                    .max(0.0);
                if let Some(slot) = out.get_mut(channel) {
                    *slot *= (-sigma * depth).exp();
                }
            }
        }
        out
    }

    /// Number of triangles in the scene.
    #[must_use]
    pub const fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// Number of emitters in the scene.
    #[must_use]
    pub const fn emitter_count(&self) -> usize {
        self.emitters.len()
    }

    /// The emitters.
    #[must_use]
    pub fn emitters(&self) -> &[TransportEmitter] {
        &self.emitters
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
                        && self
                            .nodes
                            .get(usize::try_from(triangle.canonical_leaf).unwrap_or(usize::MAX))
                            .is_some_and(|leaf| slab_entry(leaf, origin, inv, max_t).is_some())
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
    /// Used by the bounce pass, which needs both the hit surface's albedo and
    /// the world point where the cache is read. Traversal visits the nearer
    /// child first and prunes a node whose entry is already past the best hit.
    #[must_use]
    pub fn intersect(&self, origin: [f32; 3], direction: [f32; 3]) -> Option<(f32, usize)> {
        let ray = PreparedRay::new(origin, direction)?;
        let inv = [
            safe_inverse(direction[0]),
            safe_inverse(direction[1]),
            safe_inverse(direction[2]),
        ];
        let (best, tied) = Self::intersect_tree::<true>(
            &self.ray_nodes,
            &self.ray_triangles,
            &self.nodes,
            &self.surface_alpha,
            &ray,
            origin,
            inv,
        );
        if tied {
            // Equal-distance faces and a leaf entry rounded past its own hit
            // need historical traversal to preserve the chosen surface exactly.
            Self::intersect_tree::<false>(
                &self.nodes,
                &self.legacy_ray_triangles,
                &self.nodes,
                &self.surface_alpha,
                &ray,
                origin,
                inv,
            )
            .0
        } else {
            best
        }
    }

    /// Exact immutable triangle selected by the alpha-aware runtime ray query.
    #[must_use]
    pub fn hit_triangle(&self, index: usize) -> Option<&TransportTriangle> {
        self.triangles.get(index)
    }

    fn intersect_tree<const FIND_TIES: bool>(
        nodes: &[BvhNode],
        triangles: &[RayTriangle],
        canonical_nodes: &[BvhNode],
        surface_alpha: &[Option<TransportAlphaSurface>],
        ray: &PreparedRay,
        origin: [f32; 3],
        inv: [f32; 3],
    ) -> (Option<(f32, usize)>, bool) {
        let mut best: Option<(f32, usize)> = None;
        let mut tied = false;
        let mut stack: [(u32, f32); 64] = [(0, 0.0); 64];
        let mut depth = 0_usize;
        let mut node_index = 0_u32;
        let Some(mut entry_t) = nodes
            .first()
            .and_then(|root| ray.node_entry::<FIND_TIES>(root, origin, inv, f32::INFINITY))
        else {
            return (None, false);
        };
        while let Some(node) = nodes.get(usize::try_from(node_index).unwrap_or(usize::MAX)) {
            let limit = best.map_or(f32::INFINITY, |(distance, _)| {
                if FIND_TIES {
                    // Slabs round subtraction/reciprocal/multiplication in f32;
                    // triangles round only after evaluating the distance in f64.
                    // Expand traversal to discover ties, never accepted geometry.
                    (0_i32..8_i32).fold(distance, |value, _| value.next_up())
                } else {
                    distance
                }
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
                        let Some(canonical_entry) =
                            triangle.canonical_entry(canonical_nodes, origin, inv, FIND_TIES)
                        else {
                            continue;
                        };
                        let surface = usize::try_from(triangle.surface).unwrap_or(usize::MAX);
                        if best.is_none_or(|(distance, _)| t < distance) {
                            best = Some((t, surface));
                            tied = canonical_entry > t;
                        } else if best.is_some_and(|(distance, index)| {
                            t.to_bits() == distance.to_bits() && index != surface
                        }) {
                            tied = true;
                        }
                    }
                }
            } else {
                // Visit the nearer child first so the best hit prunes sooner.
                let left = node.first;
                let right = node.right;
                let left_entry = nodes
                    .get(usize::try_from(left).unwrap_or(usize::MAX))
                    .and_then(|child| ray.node_entry::<FIND_TIES>(child, origin, inv, limit));
                let right_entry = nodes
                    .get(usize::try_from(right).unwrap_or(usize::MAX))
                    .and_then(|child| ray.node_entry::<FIND_TIES>(child, origin, inv, limit));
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
        (best, tied)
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

    /// The nearest triangle's albedo and index within `radius` metres.
    ///
    /// Used at scene-build time to attach receiver albedo and surface identity
    /// to lightmap texels, which sit on (or one bias step off) their own
    /// surface. The search is BVH-accelerated and prunes by the point-to-box
    /// distance, so it is logarithmic in the triangle count rather than a full
    /// scan.
    #[must_use]
    pub fn surface_sample(&self, point: [f32; 3], radius: f32) -> Option<([f32; 3], usize)> {
        self.near_surface(point, radius, false, None)
    }

    fn near_surface(
        &self,
        point: [f32; 3],
        radius: f32,
        solid_only: bool,
        normal: Option<[f32; 3]>,
    ) -> Option<([f32; 3], usize)> {
        self.near_surface_with_distance(point, radius, solid_only, normal, point_triangle_distance)
    }

    fn near_surface_with_distance<D: Into<f64>>(
        &self,
        point: [f32; 3],
        radius: f32,
        solid_only: bool,
        normal: Option<[f32; 3]>,
        triangle_distance: impl Fn([f32; 3], &TransportTriangle) -> D,
    ) -> Option<([f32; 3], usize)> {
        if self.nodes.is_empty() || !point.iter().all(|value| value.is_finite()) {
            return None;
        }
        let radius_sq = if radius.is_finite() && radius > 0.0 {
            radius * radius
        } else {
            0.0
        };
        let mut best: Option<(f64, usize, [f32; 3])> = None;
        let mut stack: [u32; 64] = [0; 64];
        let mut depth = 0_usize;
        let mut node_index = 0_u32;
        while let Some(node) = self
            .nodes
            .get(usize::try_from(node_index).unwrap_or(usize::MAX))
        {
            if point_box_distance_squared(point, node.min, node.max) <= radius_sq {
                if node.count > 0 {
                    let start = usize::try_from(node.first).unwrap_or(usize::MAX);
                    let end =
                        start.saturating_add(usize::try_from(node.count).unwrap_or(usize::MAX));
                    for entry in start..end {
                        let Some(index) = self.order.get(entry) else {
                            continue;
                        };
                        let Some(triangle) = self
                            .triangles
                            .get(usize::try_from(*index).unwrap_or(usize::MAX))
                        else {
                            continue;
                        };
                        if solid_only && triangle.transmissive {
                            continue;
                        }
                        if solid_only
                            && !alpha::blocks(
                                &self.surface_alpha,
                                *index,
                                [triangle.p0, triangle.p1, triangle.p2],
                                || point,
                            )
                        {
                            continue;
                        }
                        // At a shared hard edge several faces are equally close.
                        // Receiver identity must follow its own geometric face.
                        // A shallow fold is also a different plane: accepting
                        // it here clips coverage against the neighbour while
                        // tracing from this patch, shadowing half the footprint.
                        if normal.is_some_and(|surface_normal| {
                            dot(surface_normal, triangle.normal) < SHARED_NORMAL_DOT
                        }) {
                            continue;
                        }
                        let triangle_index = usize::try_from(*index).unwrap_or(usize::MAX);
                        let distance = triangle_distance(point, triangle).into();
                        if distance.is_finite()
                            && distance <= f64::from(radius)
                            && best.is_none_or(|(current, _, _)| distance < current)
                        {
                            best = Some((distance, triangle_index, triangle.albedo));
                        }
                    }
                } else {
                    let left = node.first;
                    let right = node.right;
                    if depth >= stack.len() {
                        break;
                    }
                    if let Some(slot) = stack.get_mut(depth) {
                        *slot = right;
                    }
                    depth = depth.saturating_add(1);
                    node_index = left;
                    continue;
                }
            }
            if depth == 0 {
                break;
            }
            depth = depth.saturating_sub(1);
            node_index = stack.get(depth).copied().unwrap_or(0);
        }
        best.map(|(_, index, albedo)| (albedo, index))
    }

    /// True when a probe is clear of opaque surfaces and is not detectably
    /// inside a closed outward-wound solid (including placed prop geometry).
    /// Six nearest-hit directions provide a conservative solid test: only six
    /// exiting backfaces reject a volume. Open/non-manifold meshes still rely
    /// on the compiler's authored floor, ceiling and wall-volume checks.
    #[must_use]
    pub fn probe_is_clear(&self, position: [f32; 3]) -> bool {
        if !self.probe_is_away_from_surfaces(position) {
            return false;
        }
        let directions = [
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
        ];
        !directions.iter().all(|direction| {
            self.intersect(position, *direction)
                .and_then(|(_, index)| self.triangles.get(index))
                .is_some_and(|triangle| dot(triangle.normal, *direction) > 0.0)
        })
    }

    fn probe_is_away_from_surfaces(&self, position: [f32; 3]) -> bool {
        position.iter().all(|value| value.is_finite())
            && self
                .near_surface(position, PROBE_CLEARANCE_M, true, None)
                .is_none()
    }

    /// Convenience wrapper returning only the nearest triangle's albedo.
    #[must_use]
    pub fn surface_albedo(
        &self,
        point: [f32; 3],
        _normal: [f32; 3],
        radius: f32,
    ) -> Option<[f32; 3]> {
        self.surface_sample(point, radius).map(|(albedo, _)| albedo)
    }

    fn switchable_emitter_groups(&self) -> Vec<(usize, Vec<usize>)> {
        if self.switchable_groups.is_empty() {
            return self
                .emitters
                .iter()
                .enumerate()
                .filter_map(|(index, emitter)| emitter.switchable.map(|light| (light, vec![index])))
                .collect();
        }
        self.switchable_groups
            .iter()
            .map(|(representative, members)| {
                let emitters = self
                    .emitters
                    .iter()
                    .enumerate()
                    .filter_map(|(index, emitter)| {
                        emitter
                            .switchable
                            .filter(|source| members.contains(source))
                            .map(|_| index)
                    })
                    .collect();
                (*representative, emitters)
            })
            .collect()
    }

    fn switchable_groups_are_valid(&self) -> bool {
        if self.switchable_groups.is_empty() {
            return true;
        }
        let sources: Vec<usize> = self
            .emitters
            .iter()
            .filter_map(|emitter| emitter.switchable)
            .collect();
        self.switchable_groups
            .iter()
            .all(|(representative, members)| {
                members.first() == Some(representative)
                    && members.len() <= crate::engine::electrical_panel::MAX_CIRCUIT_SOURCES
                    && members.iter().all(|source| sources.contains(source))
            })
            && sources.iter().all(|source| {
                self.switchable_groups
                    .iter()
                    .flat_map(|(_, members)| members)
                    .filter(|member| *member == source)
                    .count()
                    == 1
            })
    }

    /// Large fixture circuits retain their direct terms in their switched
    /// probe plane instead of silently dropping lights beyond eight live slots.
    pub(super) fn prepares_switchable_direct(&self) -> bool {
        self.switchable_groups.iter().any(|(_, members)| {
            members.len() > crate::engine::lighting::probes::MAX_RUNTIME_PROBE_LIGHTS
        })
    }

    fn inputs_are_valid(&self) -> bool {
        let nonnegative = |values: &[f32]| {
            values
                .iter()
                .all(|value| value.is_finite() && *value >= 0.0)
        };
        nonnegative(&self.sky_radiance)
            && self.switchable_groups_are_valid()
            && self.runtime_direct_lights.len()
                <= crate::engine::lighting::probes::MAX_RUNTIME_PROBE_LIGHTS
            && self.runtime_direct_lights.iter().all(|(slot, _)| {
                self.emitters
                    .get(*slot)
                    .is_some_and(|emitter| emitter.switchable.is_none() && emitter.intensity > 0.0)
            })
            && self.runtime_direct_lights.array_windows::<2>().all(
                |[(prev_slot, prev_id), (next_slot, next_id)]| {
                    prev_slot < next_slot && prev_id < next_id
                },
            )
            && self.global_lights.len() <= crate::engine::level::MAX_GLOBAL_ILLUMINATORS
            && self
                .global_lights
                .iter()
                .all(crate::engine::lighting::directional::DirectionalLight::is_valid)
            && self
                .receiver_target
                .iter()
                .all(|target| nonnegative(target))
            && self.probe_target.iter().all(|target| {
                nonnegative(&target.target)
                    && target.position.iter().all(|value| value.is_finite())
                    && (-1_i32..=i32::from(i16::MAX)).contains(&target.room)
            })
            && self.water.iter().all(|water| {
                [
                    water.x0,
                    water.x1,
                    water.z0,
                    water.z1,
                    water.radius,
                    water.surface_y,
                    water.bottom_y,
                ]
                .iter()
                .all(|value| value.is_finite())
                    && water.x0 <= water.x1
                    && water.z0 <= water.z1
                    && (water.shape == WaterShape::Rect || water.radius > 0.0)
                    && water.bottom_y <= water.surface_y
                    && nonnegative(&water.extinction)
            })
    }

    /// Solves one variant's chart set.
    ///
    /// # Errors
    ///
    /// Returns [`LightmapFailure::InvalidConfig`] for a zero worker count,
    /// [`LightmapFailure::FillNonFinite`] when a chart's texel count is not
    /// exactly the plan's, and never returns a partial result.
    pub fn solve(
        &self,
        charts: &[(LightmapPatch, Chart)],
        options: SolveOptions,
        cancel: Option<&AtomicBool>,
    ) -> Result<TransportSolution, LightmapFailure> {
        Ok(self
            .solve_with_probes(charts, options, cancel, false)?
            .solution)
    }

    /// [`Self::solve`], also preparing the irradiance field when `bake_probes`
    /// is set.
    ///
    /// The probes are solved from the same base pass that produced the chart
    /// atlas, so the field and the lightmaps can never describe different
    /// worlds.
    ///
    /// # Errors
    ///
    /// Same as [`Self::solve`].
    pub fn solve_with_probes(
        &self,
        charts: &[(LightmapPatch, Chart)],
        options: SolveOptions,
        cancel: Option<&AtomicBool>,
        bake_probes: bool,
    ) -> Result<TransportSolve, LightmapFailure> {
        if options.workers == 0 {
            return Err(LightmapFailure::InvalidConfig);
        }
        if !self.inputs_are_valid() {
            return Err(LightmapFailure::FillNonFinite);
        }
        if !self.chart_sample_density.is_empty() && self.chart_sample_density.len() != charts.len()
        {
            return Err(LightmapFailure::FillSize);
        }
        if let Err(error) = diagnostics::dump_gpu_probe(self, charts) {
            crate::engine::logging::warn(format_args!("[solver-probe] {error}"));
        }
        if let Err(error) = diagnostics::profile_cpu(
            self,
            charts,
            cancel,
            options.workers.clamp(1, MAX_TRANSPORT_WORKERS),
        ) {
            crate::engine::logging::warn(format_args!("[solver-cpu-profile] {error}"));
        }
        let workers = options.workers.clamp(1, MAX_TRANSPORT_WORKERS);
        let taps = options.taps_per_axis.clamp(1, 3);
        let bounces = options.bounces.min(3);
        let bounce_samples = options.gather_samples.clamp(1, MAX_BOUNCE_RAYS);
        let base_emitters: Vec<usize> = self
            .emitters
            .iter()
            .enumerate()
            .filter(|(_, emitter)| emitter.switchable.is_none() && emitter.intensity > 0.0)
            .map(|(index, _)| index)
            .collect();
        let switchable_emitters = self.switchable_emitter_groups();
        if !switchable_emitters.is_empty() {
            return self.solve_circuits(
                charts,
                &base_emitters,
                &switchable_emitters,
                SolveOptions {
                    taps_per_axis: taps,
                    bounces,
                    gather_samples: bounce_samples,
                    workers,
                },
                cancel,
                bake_probes,
            );
        }
        let mut direct_rays = 0usize;
        let mut bounce_rays = 0usize;
        let mut cache_cells = 0usize;
        let mut probes: Option<ProbeField> = None;
        let base = self.solve_pass(
            charts,
            &base_emitters,
            true,
            taps,
            bounces,
            bounce_samples,
            workers,
            cancel,
            &mut direct_rays,
            &mut bounce_rays,
            &mut cache_cells,
            if bake_probes { Some(&mut probes) } else { None },
        )?;
        Ok(TransportSolve {
            solution: TransportSolution {
                charts: base,
                switchable: Vec::new(),
                direct_rays,
                bounce_rays,
                cache_cells,
            },
            probes,
        })
    }

    /// One solve over a fixed emitter subset.
    ///
    /// `apply_fill` gates the authored baseline fill: the base solve gets it, a
    /// switchable fixture's own layer must not (the runtime already adds that
    /// layer on top of the base, so a fill in both would double it).
    #[expect(
        clippy::too_many_arguments,
        reason = "internal pass driver; the arguments are the pass's whole budget"
    )] // internal pass driver; the arguments are the pass's whole budget
    fn solve_pass(
        &self,
        charts: &[(LightmapPatch, Chart)],
        emitters: &[usize],
        apply_fill: bool,
        taps: u8,
        bounces: u8,
        bounce_samples: usize,
        workers: usize,
        cancel: Option<&AtomicBool>,
        direct_rays: &mut usize,
        bounce_rays: &mut usize,
        cache_cells: &mut usize,
        probes: Option<&mut Option<ProbeField>>,
    ) -> Result<Vec<SolvedChart>, LightmapFailure> {
        let prepared = ReceiverSet::new(self, charts, cancel)?;
        self.solve_prepared_pass(
            charts,
            &prepared,
            emitters,
            apply_fill,
            taps,
            bounces,
            bounce_samples,
            workers,
            cancel,
            direct_rays,
            bounce_rays,
            cache_cells,
            probes,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "The solve stage receives existing per-pass buffers, counters and cancellation by reference so its caller owns their lifetimes across passes."
    )]
    fn solve_prepared_pass(
        &self,
        charts: &[(LightmapPatch, Chart)],
        prepared: &ReceiverSet,
        emitters: &[usize],
        apply_fill: bool,
        taps: u8,
        bounces: u8,
        bounce_samples: usize,
        workers: usize,
        cancel: Option<&AtomicBool>,
        direct_rays: &mut usize,
        bounce_rays: &mut usize,
        cache_cells: &mut usize,
        probes: Option<&mut Option<ProbeField>>,
    ) -> Result<Vec<SolvedChart>, LightmapFailure> {
        crate::engine::progress::stage(if apply_fill {
            "building base receivers"
        } else {
            "building switched receivers"
        });
        let receivers = &prepared.receivers;
        let audit = StageAudit {
            charts,
            receivers,
            dump: apply_fill,
        };
        let receiver_ms = if apply_fill {
            prepared.receiver_ms
        } else {
            0.0_f64
        };
        let direct_started = std::time::Instant::now();
        let count = receivers.len();
        if !self.receiver_target.is_empty() && self.receiver_target.len() != count {
            return Err(LightmapFailure::FillSize);
        }
        let (direct, traced_rays) = coverage::direct_pass(
            self, charts, receivers, emitters, apply_fill, taps, workers, cancel,
        )?;
        let direct_ms = direct_started.elapsed().as_secs_f64() * 1_000.0_f64;
        let bounce_started = std::time::Instant::now();
        let mut accumulators = direct.clone();
        if accumulators.iter().any(|value| !value.is_finite()) {
            return Err(LightmapFailure::FillNonFinite);
        }
        *direct_rays = direct_rays.saturating_add(traced_rays);
        audit.accumulators("direct", &accumulators);
        if bounces > 0
            && (!emitters.is_empty()
                || (apply_fill && !self.global_lights.is_empty())
                || self.sky_radiance.iter().any(|channel| *channel > 0.0))
        {
            let (combined, rays, cells) = self.bounce_orders(
                receivers,
                emitters,
                prepared.cache(self, charts),
                accumulators,
                SolveOptions {
                    taps_per_axis: taps,
                    bounces,
                    gather_samples: bounce_samples,
                    workers,
                },
                apply_fill,
                cancel,
            )?;
            accumulators = combined;
            *cache_cells = cells;
            audit.accumulators("bounced", &accumulators);
            *bounce_rays = bounce_rays.saturating_add(rays);
        }
        let bounce_ms = bounce_started.elapsed().as_secs_f64() * 1_000.0_f64;
        self.finish_pass(
            charts,
            prepared,
            &direct,
            emitters,
            accumulators,
            apply_fill,
            SolveOptions {
                taps_per_axis: taps,
                bounces,
                gather_samples: bounce_samples,
                workers,
            },
            cancel,
            probes,
            [receiver_ms, direct_ms, bounce_ms],
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Finish owns the final field while borrowing the aligned direct field, receivers and optional probe publication slot."
    )]
    fn finish_pass(
        &self,
        charts: &[(LightmapPatch, Chart)],
        prepared: &ReceiverSet,
        direct: &[Accumulator],
        emitters: &[usize],
        accumulators: Vec<Accumulator>,
        apply_fill: bool,
        options: SolveOptions,
        cancel: Option<&AtomicBool>,
        probes: Option<&mut Option<ProbeField>>,
        timings: [f64; 3],
    ) -> Result<Vec<SolvedChart>, LightmapFailure> {
        let receivers = &prepared.receivers;
        let SolveOptions {
            taps_per_axis: taps,
            bounces,
            workers,
            gather_samples: _,
        } = options;
        let [receiver_ms, direct_ms, bounce_ms] = timings;
        let audit = StageAudit {
            charts,
            receivers,
            dump: apply_fill,
        };
        if probes.is_some()
            && apply_fill
            && probe_audit::enabled()
            && let Err(error) =
                probe_audit::dump_receivers(self, charts, receivers, &accumulators, bounces)
        {
            crate::engine::logging::warn(format_args!("[probe-diagnostics] {error}"));
        }
        let indirect = separate_indirect(accumulators, direct, cancel)?;
        let probe_started = std::time::Instant::now();
        if let Some(probe_field) = probes {
            *probe_field = Some(bake_probe_field(
                self,
                receivers,
                prepared.cache(self, charts),
                &indirect,
                emitters,
                taps,
                bounces,
                workers,
                cancel,
                apply_fill,
            )?);
        }
        let probe_ms = probe_started.elapsed().as_secs_f64() * 1_000.0_f64;
        let filter_started = std::time::Instant::now();
        // Direct visibility is deterministic and has no gather noise. Filtering
        // it chart-locally moves shadow edges and changes gradients at seams.
        // Denoise only the diffuse gather, then encode the complete integral.
        if apply_fill {
            self.audit_indirect(charts, receivers, &indirect, taps);
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some((filtered, resident, filter_ms, fill_ms)) =
            rtx_bake::transport::post::process(&rtx_bake::transport::post::PostInput {
                scene: self,
                charts,
                receivers,
                indirect: &indirect,
                direct,
                workers,
                apply_fill,
                cancel,
            })?
        {
            let solved = assemble_solved_charts(charts, receivers, &filtered)?;
            rtx_bake::transport::post::retain(&solved, resident);
            crate::engine::logging::info(format_args!(
                "[transport-timing] base={apply_fill} taps={taps} bounces={bounces} receivers_ms={receiver_ms:.3} direct_visibility_ms={direct_ms:.3} indirect_ms={bounce_ms:.3} probes_ms={probe_ms:.3} filter_ms={filter_ms:.3} fill_ms={fill_ms:.3}"
            ));
            return Ok(solved);
        }
        crate::engine::progress::stage("filtering indirect light");
        let mut filtered = filter::filter_accumulators(
            self, charts, receivers, &indirect, direct, workers, cancel,
        )?;
        audit.texels("filtered", filtered.iter().copied());
        let filter_ms = filter_started.elapsed().as_secs_f64() * 1_000.0_f64;
        let fill_started = std::time::Instant::now();
        if apply_fill {
            filtered = self.apply_chart_fill(charts, receivers, filtered, workers, cancel)?;
        }
        if filtered
            .iter()
            .any(|texel| !texel.is_finite() || texel.irradiance.iter().any(|value| *value < 0.0))
        {
            return Err(LightmapFailure::FillNonFinite);
        }
        audit.texels("filled", filtered.iter().copied());
        crate::engine::logging::info(format_args!(
            "[transport-timing] base={apply_fill} taps={taps} bounces={bounces} receivers_ms={receiver_ms:.3} direct_visibility_ms={direct_ms:.3} indirect_ms={bounce_ms:.3} probes_ms={probe_ms:.3} filter_ms={filter_ms:.3} fill_ms={:.3}",
            fill_started.elapsed().as_secs_f64() * 1_000.0_f64
        ));
        assemble_solved_charts(charts, receivers, &filtered)
    }

    fn audit_indirect(
        &self,
        charts: &[(LightmapPatch, Chart)],
        receivers: &[TransportReceiver],
        indirect: &[Accumulator],
        taps: u8,
    ) {
        audit_stage(
            "indirect",
            true,
            charts,
            receivers,
            indirect
                .iter()
                .zip(receivers)
                .map(|(value, receiver)| compress_surface(value, receiver.normal)),
        );
        if let Err(error) = diagnostics::dump_components(self, charts, receivers, taps) {
            crate::engine::logging::warn(format_args!("[lighting-diagnostics] {error}"));
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Each bounce sequence works from borrowed receivers and cache plus an owned accumulator field and explicit cancellation."
    )]
    fn bounce_orders(
        &self,
        receivers: &[TransportReceiver],
        emitters: &[usize],
        cache: &RadianceCache,
        mut accumulators: Vec<Accumulator>,
        options: SolveOptions,
        apply_fill: bool,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Vec<Accumulator>, usize, usize), LightmapFailure> {
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        if let Some(mut report) = rtx_bake::request().filter(|report| report.full_transport) {
            let input = rtx_bake::transport::DiffuseInput {
                scene: self,
                receivers,
                emitters,
                cache,
                options,
                global: apply_fill,
                cancel,
            };
            let mut combined = accumulators.clone();
            let solved = rtx_bake::transport::diffuse(
                &input,
                &mut report,
                std::slice::from_mut(&mut combined),
                None,
            )
            .and_then(|stats| stats.ok_or_else(|| "missing single-layer GPU solve".to_owned()));
            match solved {
                Ok(stats) => {
                    let rays = stats.receiver_rays;
                    report.diffuse.push(stats);
                    rtx_bake::record(report);
                    return Ok((combined, rays, cache.occupied_cells()));
                }
                Err(reason) => {
                    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                        return Err(LightmapFailure::FillSize);
                    }
                    crate::engine::logging::warn(format_args!(
                        "[bake-rtx] diffuse GPU failure: {reason}"
                    ));
                    report
                        .diffuse_fallbacks
                        .push(format!("diffuse transport: {reason}"));
                    rtx_bake::record(report);
                    if rtx_bake::full_transport_required() {
                        return Err(LightmapFailure::RtxRequired);
                    }
                }
            }
        }
        let mut bounce_count = 0usize;
        let cache_cells = cache.occupied_cells();
        // Gather reads only the exact surface integral; directional moments stay
        // in the full direct/total accumulators. Reuse this RGB buffer each order.
        let mut previous_order: Vec<[f32; 3]> = accumulators
            .iter()
            .map(|value| value.surface_light)
            .collect();
        for pass_index in 0..options.bounces {
            let order_started = std::time::Instant::now();
            crate::engine::logging::info(format_args!(
                "[transport-progress] diffuse_order={}/{} receivers={} samples={} workers={}",
                pass_index.saturating_add(1),
                options.bounces,
                receivers.len(),
                options.gather_samples,
                options.workers
            ));
            // Each pass is one diffuse order. The first samples direct
            // irradiance at the actual secondary hit; later orders sample
            // the previous pass. Cosine importance sampling retains inverse
            // PDF weights for angular moments and the exact surface integral.
            let gained = self.bounce_pass(
                receivers,
                &previous_order,
                cache,
                options.gather_samples,
                pass_index,
                apply_fill,
                options.workers,
                cancel,
                emitters,
                options.taps_per_axis,
            )?;
            bounce_count = bounce_count.saturating_add(
                receivers
                    .len()
                    .saturating_mul(options.gather_samples.clamp(1, MAX_BOUNCE_RAYS)),
            );
            let gather_ms = order_started.elapsed().as_secs_f64() * 1_000.0_f64;
            let accumulation_started = std::time::Instant::now();
            for (slot, value) in accumulators.iter_mut().zip(&gained) {
                add_scaled(slot, value, 1.0);
            }
            if accumulators
                .iter()
                .chain(&gained)
                .any(|value| !value.is_finite())
            {
                return Err(LightmapFailure::FillNonFinite);
            }
            for (previous, gain) in previous_order.iter_mut().zip(&gained) {
                *previous = gain.surface_light;
            }
            crate::engine::logging::info(format_args!(
                "[transport-order] shared_layers=1 order={pass_index} gather_ms={gather_ms:.3} accumulation_ms={:.3}",
                accumulation_started.elapsed().as_secs_f64() * 1_000.0_f64
            ));
        }
        Ok((accumulators, bounce_count, cache_cells))
    }

    /// CPU reference receivers used by the diagnostic and geometry tests.
    fn receivers(
        &self,
        charts: &[(LightmapPatch, Chart)],
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransportReceiver>, LightmapFailure> {
        let mut receivers = self.receiver_geometry(charts, cancel)?;
        self.apply_cpu_chart_water(&mut receivers, cancel)?;
        Ok(receivers)
    }

    /// The shared geometry and albedo before resolving water attenuation.
    fn receiver_geometry(
        &self,
        charts: &[(LightmapPatch, Chart)],
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<TransportReceiver>, LightmapFailure> {
        let mut out = Vec::new();
        for (patch, chart) in charts {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(LightmapFailure::FillSize);
            }
            let width = usize::try_from(chart.width).unwrap_or(0);
            let height = usize::try_from(chart.height).unwrap_or(0);
            out.reserve(width.saturating_mul(height));
            if width == 0 || height == 0 {
                continue;
            }
            let normal = patch_normal(patch);
            let texel_count = f32::from(u16::try_from(width).unwrap_or(u16::MAX))
                * f32::from(u16::try_from(height).unwrap_or(u16::MAX));
            let first_area = patch.sample_area_m2(1.0, 0.0) / texel_count;
            let second_area = patch.sample_area_m2(0.0, 1.0) / texel_count;
            for_each_texel(chart, |u, v| {
                let texel_area = if u >= v { first_area } else { second_area };
                let area = if texel_area.is_finite() && texel_area > 0.0 {
                    texel_area
                } else {
                    1.0e-4
                };
                let point = patch.point_at(u, v);
                let position = receiver_position(point, normal);
                let ray_origin = receiver_ray_origin(patch, u, v, normal);
                let sampled = self.near_surface(point, 0.2, false, Some(normal));
                let shading_normal = if patch.kind == PatchKind::Prop {
                    sampled
                        .and_then(|(_, index)| self.triangles.get(index))
                        .map_or(normal, |triangle| triangle.shading_normal_at(point))
                } else {
                    normal
                };
                let albedo = sampled.map_or([0.55, 0.55, 0.55], |(albedo, _)| albedo);
                let surface = sampled.map_or(u32::MAX, |(_, index)| {
                    u32::try_from(index).unwrap_or(u32::MAX)
                });
                out.push(TransportReceiver {
                    position,
                    ray_origin,
                    normal: shading_normal,
                    albedo,
                    area,
                    surface,
                    attenuation: [1.0; 3],
                });
            });
        }
        if out.iter().any(|receiver| {
            !receiver
                .position
                .iter()
                .chain(&receiver.ray_origin)
                .chain(&receiver.normal)
                .chain(&receiver.albedo)
                .all(|value| value.is_finite())
        }) {
            return Err(LightmapFailure::FillNonFinite);
        }
        Ok(out)
    }

    fn apply_cpu_chart_water(
        &self,
        receivers: &mut [TransportReceiver],
        cancel: Option<&AtomicBool>,
    ) -> Result<(), LightmapFailure> {
        if self.water.is_empty() || receivers.is_empty() {
            return Ok(());
        }
        // The private receiver set can contain an incomplete diagnostic GPU
        // attempt. Rebuild every row before any CPU consumer gets the set.
        for tile in receivers.chunks_mut(4096) {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(LightmapFailure::FillSize);
            }
            for receiver in tile {
                let attenuation = self.attenuation_at(receiver.position);
                if attenuation.iter().any(|value| !value.is_finite()) {
                    return Err(LightmapFailure::FillNonFinite);
                }
                receiver.attenuation = attenuation;
            }
        }
        crate::engine::logging::info(format_args!(
            "[bake-chart-water] execution=cpu receivers={} bodies={}",
            receivers.len(),
            self.water.len(),
        ));
        Ok(())
    }

    /// Continuous support of the authored emitter ranges, independent of
    /// chart partitioning and surface orientation. Directional sources retain
    /// their horizontal reach so a tall ceiling can illuminate its floor.
    /// A target-only scene retains its explicit recovery target; a scene of
    /// switchable emitters contributes no permanent support.
    fn baseline_support(&self, point: [f32; 3]) -> f32 {
        self.baseline_support_from(point, point)
    }

    /// Source falloff uses the physical receiver position. Surface visibility
    /// uses the same owning-side origin as direct transport; an edge position
    /// alone can still lie exactly on an adjoining perpendicular face.
    fn baseline_support_from(&self, point: [f32; 3], ray_origin: [f32; 3]) -> f32 {
        if self.emitters.is_empty() {
            return 1.0;
        }
        self.emitters
            .iter()
            .filter(|emitter| emitter.switchable.is_none() && emitter.intensity > 0.0)
            .fold(0.0_f32, |best, emitter| {
                let distance = if emitter.directional {
                    emitter.horizontal_distance(point)
                } else {
                    length(sub(emitter.position, point))
                };
                let support = emitter.falloff.factor(distance / emitter.range);
                if !support.is_finite() || support <= best {
                    return best;
                }
                // Visibility is at most one, so this source cannot improve the
                // existing maximum when its unoccluded support is already lower.
                // Authored room fill uses geometric source support, not the
                // projected emission used by physical direct/bounce transport.
                let visible = support * emitter.visibility(self, point, ray_origin, 3, false).0;
                if visible.is_finite() {
                    best.max(visible)
                } else {
                    best
                }
            })
    }

    /// Applies the same continuous response at every architectural receiver.
    /// Chart size, mean, neighbouring texels and tessellation never enter the
    /// correction. Water attenuates the target before evaluating the response;
    /// only the always-on base solve calls this pass.
    fn apply_chart_fill(
        &self,
        charts: &[(LightmapPatch, Chart)],
        receivers: &[TransportReceiver],
        texels: Vec<LightmapTexel>,
        workers: usize,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<LightmapTexel>, LightmapFailure> {
        if self.receiver_target.len() != receivers.len() {
            return Ok(texels);
        }
        let eligible: Vec<_> = chart_fill_eligibility(charts).collect();
        if eligible.len() != texels.len() || receivers.len() != texels.len() {
            return Err(LightmapFailure::FillSize);
        }
        // Visibility-supported fill is independent per texel. Share the
        // immutable scene and preserve each texel's exact arithmetic order.
        crate::engine::progress::stage("receiver recovery");
        parallel_map(texels.len(), workers, cancel, |index| {
            #[expect(
                clippy::indexing_slicing,
                reason = "The scheduler emits indices below texels.len(), and the checks above require all four arrays to have that length."
            )]
            let (mut texel, receiver, target, fill) = (
                texels[index],
                &receivers[index],
                self.receiver_target[index],
                eligible[index],
            );
            if fill {
                self.apply_receiver_fill(&mut texel, receiver, target);
            }
            texel
        })
    }

    fn apply_receiver_fill(
        &self,
        texel: &mut LightmapTexel,
        receiver: &TransportReceiver,
        target: [f32; 3],
    ) {
        if target.iter().any(|channel| *channel > 0.0) {
            fill_texel(
                texel,
                receiver.normal,
                scale(
                    attenuate(target, receiver.attenuation),
                    self.baseline_support_from(receiver.position, receiver.ray_origin),
                ),
            );
        }
    }

    /// Dynamic-object probes use the same local response, avoiding a second
    /// room-mean correction that depends on the probe lattice's coverage.
    fn apply_probe_fill(&self, baked: &mut [(ProbeSample, [f32; 3])]) {
        if self.probe_target.len() != baked.len() {
            return;
        }
        for (index, (target, (probe, attenuation))) in
            self.probe_target.iter().zip(baked.iter_mut()).enumerate()
        {
            if target.room < 0_i32
                || target.target.iter().all(|channel| *channel <= 0.0)
                || !self.probe_is_clear_in_lattice(index, target.position)
            {
                continue;
            }
            let support = self.baseline_support(target.position);
            for ((slot, target_channel), transmission) in probe
                .irradiance
                .iter_mut()
                .zip(target.target)
                .zip(*attenuation)
            {
                *slot += baseline_fill(*slot, target_channel * transmission * support);
            }
        }
    }

    /// One bounce pass with cosine-PDF-compensated hemisphere samples.
    ///
    /// Every receiver uses the same per-pass deterministic angular sequence,
    /// making serial and parallel results identical and preventing chart order
    /// or tessellation from changing the sampled directions. A ray that escapes
    /// the scene contributes the level's sky radiance — zero without a `sky`,
    /// which is the historical "an interior has no sky" behaviour — and a ray
    /// that hits a surface contributes that surface's solved outgoing radiance
    /// times its albedo, weighted by the sample's solid angle.
    #[expect(
        clippy::too_many_arguments,
        reason = "The per-order gather explicitly shares aligned receivers, previous values and cache with workers and cancellation."
    )]
    fn bounce_pass(
        &self,
        receivers: &[TransportReceiver],
        current: &[[f32; 3]],
        cache: &RadianceCache,
        samples: usize,
        pass_index: u8,
        include_sky: bool,
        workers: usize,
        cancel: Option<&AtomicBool>,
        emitters: &[usize],
        taps: u8,
    ) -> Result<Vec<Accumulator>, LightmapFailure> {
        let count = samples.clamp(1, MAX_BOUNCE_RAYS);
        let inverse_count = 1.0 / f32::from(u16::try_from(count).unwrap_or(u16::MAX));
        let audit = diagnostics::enabled().then(GatherAudit::default);
        crate::engine::progress::stage(format!(
            "{} bounce {}",
            if include_sky { "base" } else { "switched" },
            pass_index.saturating_add(1)
        ));
        let directions = hemisphere_sequence(count, pass_index);
        let gathered = parallel_map(receivers.len(), workers, cancel, |index| {
            let Some(receiver) = receivers.get(index) else {
                return Accumulator::default();
            };
            let geometric_normal = self
                .triangles
                .get(usize::try_from(receiver.surface).unwrap_or(usize::MAX))
                .map_or(receiver.normal, |triangle| triangle.normal);
            let mut accumulator = Accumulator::default();
            let axes = hemisphere_axes(receiver.normal);
            // Reusing the same azimuths at every point turns a wall end into
            // coherent radial bands. Rotate the shared hemisphere by a stable
            // world-space phase, independent of chart order and worker index.
            let rotation = surface_gather_rotation(receiver.position, pass_index);
            for local in &directions {
                // Cosine PDF is cos(theta)/PI; the stored angular lobe
                // integrates solid angle, so retain its inverse density.
                let sample_weight = inverse_count / local[2];
                let direction = gather_direction(receiver.normal, axes, *local, rotation);
                // Smooth shading normals can tilt below the actual face. Such
                // directions have no visible geometric hemisphere and must not
                // hit this face's back and recycle its own illumination.
                if dot(direction, geometric_normal) <= 0.0 {
                    record_gather(audit.as_ref(), GatherEvent::Horizon);
                    continue;
                }
                let origin = receiver.ray_origin;
                record_gather(audit.as_ref(), GatherEvent::Traced);
                let (nearest_hit, throughput) = self.intersect_transport(origin, direction);
                let Some((distance, triangle_index)) = nearest_hit else {
                    record_gather(audit.as_ref(), GatherEvent::Escaped);
                    // An escaping ray sees the level's sky radiance, which is
                    // zero unless the level authored `sky.ambient`: the night
                    // dome is the only environment term the solver has. The
                    // same per-sample weight as a bounce is used, so one
                    // calibration governs both and the term is bounded.
                    if include_sky
                        && pass_index == 0
                        && self.sky_radiance.iter().any(|channel| *channel > 0.0)
                    {
                        let weight = [
                            self.sky_radiance[0] * sample_weight * BOUNCE_GAIN,
                            self.sky_radiance[1] * sample_weight * BOUNCE_GAIN,
                            self.sky_radiance[2] * sample_weight * BOUNCE_GAIN,
                        ];
                        accumulate_surface_lobe(
                            &mut accumulator,
                            attenuate(scale(weight, throughput), receiver.attenuation),
                            direction,
                            receiver.normal,
                        );
                    }
                    continue;
                };
                let hit_position = add(origin, scale(direction, distance));
                let Some(triangle) = self.triangles.get(triangle_index) else {
                    continue;
                };
                record_gather(audit.as_ref(), GatherEvent::Hit);
                // Opaque triangles occlude from both sides, but their prepared
                // front irradiance is not emitted through their back faces.
                if dot(direction, triangle.normal) >= 0.0 {
                    record_gather(audit.as_ref(), GatherEvent::Backface);
                    continue;
                }
                // Direct visibility can change within one cache cell. Reading
                // a lit lower-wall representative at its shadowed top creates
                // a false ceiling glow, so the first reflected direct term
                // uses the actual secondary hit. Later diffuse orders retain
                // the visibility-tested surface cache.
                let radiance = if pass_index == 0 {
                    self.reflected_direct_at(
                        hit_position,
                        triangle_index,
                        emitters,
                        include_sky,
                        taps,
                    )
                } else {
                    self.reflected_stencil(
                        hit_position,
                        triangle_index,
                        receivers,
                        cache,
                        audit.as_ref(),
                    )
                    .sample(current)
                };
                if radiance.iter().all(|value| *value <= 0.0) {
                    record_gather(audit.as_ref(), GatherEvent::ZeroRadiance);
                }
                // Diffuse radiance is reflected irradiance / PI. The cosine
                // PDF cancels PI, leaving 1/(count*cos(theta)) in sample_weight
                // for the stored angular moments and exact cosine integral.
                // Multiply by the hit surface's albedo. The
                // receiver's own albedo is deliberately absent: the shader
                // multiplies the stored light by the receiver's base colour
                // exactly once. The receiver's water attenuation multiplies
                // the whole pass's gain exactly once, so a submerged texel
                // gathers a tinted bounce and never a double-attenuated one.
                let weight = scale(
                    scale(attenuate(triangle.albedo, radiance), sample_weight),
                    BOUNCE_GAIN,
                );
                accumulate_surface_lobe(
                    &mut accumulator,
                    attenuate(scale(weight, throughput), receiver.attenuation),
                    direction,
                    receiver.normal,
                );
            }
            accumulator
        })?;
        if let Some(counters) = audit {
            counters.report(pass_index, 1, receivers.len().saturating_mul(count));
        }
        Ok(gathered)
    }
    fn reflected_stencil(
        &self,
        point: [f32; 3],
        surface: usize,
        receivers: &[TransportReceiver],
        cache: &RadianceCache,
        audit: Option<&GatherAudit>,
    ) -> batch::SurfaceStencil {
        let stencil = cache.surface_stencil(self, point, surface, receivers, audit);
        if stencil.is_empty() {
            record_gather(audit, GatherEvent::CacheEmpty);
        } else if stencil.is_fallback() {
            record_gather(audit, GatherEvent::CacheFallback);
        }
        stencil
    }

    /// Source irradiance at an actual secondary hit, before its albedo.
    /// Retain the hit's geometric air side, interpolated shading normal,
    /// source-layer ownership, alpha visibility and water response.
    fn reflected_direct_at(
        &self,
        point: [f32; 3],
        surface: usize,
        emitters: &[usize],
        global: bool,
        taps: u8,
    ) -> [f32; 3] {
        let Some(triangle) = self.triangles.get(surface) else {
            return [0.0; 3];
        };
        let position = receiver_position(point, triangle.normal);
        let receiver = TransportReceiver {
            position,
            ray_origin: position,
            normal: triangle.shading_normal_at(point),
            albedo: triangle.albedo,
            area: 0.0,
            surface: u32::try_from(surface).unwrap_or(u32::MAX),
            attenuation: self.attenuation_at(position),
        };
        let can_skip_zero = self.finite_shadow_transmission
            && receiver.attenuation.iter().all(|value| value.is_finite());
        let mut light = Accumulator::default();
        for &index in emitters {
            let (Some(emitter), Some(prepared)) =
                (self.emitters.get(index), self.prepared_emitters.get(index))
            else {
                continue;
            };
            if can_skip_zero && matches!(emitter.shape, EmitterShape::Rect { u: _, v: _ }) {
                emitter.accumulate_reflected_rect(
                    prepared,
                    self,
                    &mut light.surface_light,
                    &receiver,
                    taps,
                );
            } else {
                let _visibility = emitter.accumulate_direct(
                    prepared,
                    self,
                    &mut light,
                    receiver.position,
                    receiver.ray_origin,
                    Some(receiver.normal),
                    receiver.attenuation,
                    DirectEmitterTaps::Standard(taps),
                );
            }
        }
        if global {
            let _visibility = self.accumulate_global(
                &mut light,
                receiver.ray_origin,
                Some(receiver.normal),
                receiver.attenuation,
                taps,
            );
        }
        light.surface_light
    }

    /// Reconstructs the light a receiver sees at one normal, in HDR units.
    #[must_use]
    pub fn intensity_at(
        &self,
        position: [f32; 3],
        normal: [f32; 3],
        options: SolveOptions,
    ) -> LightmapTexel {
        let receiver = TransportReceiver {
            position,
            ray_origin: position,
            normal,
            albedo: [0.0; 3],
            area: 0.0,
            surface: u32::MAX,
            attenuation: self.attenuation_at(position),
        };
        let emitters = self
            .emitters
            .iter()
            .enumerate()
            .filter_map(|(index, emitter)| {
                (emitter.switchable.is_none() && emitter.intensity > 0.0).then_some(index)
            })
            .collect::<Vec<_>>();
        let sampled = self.direct_sample(
            &receiver,
            &emitters,
            true,
            options.taps_per_axis.clamp(1, 3),
        );
        compress_surface(&sampled.light, normal)
    }
}

struct StageAudit<'a> {
    charts: &'a [(LightmapPatch, Chart)],
    receivers: &'a [TransportReceiver],
    dump: bool,
}

impl StageAudit<'_> {
    fn accumulators(&self, stage: &str, values: &[Accumulator]) {
        self.texels(
            stage,
            values
                .iter()
                .zip(self.receivers)
                .map(|(value, receiver)| compress_surface(value, receiver.normal)),
        );
    }

    fn texels(&self, stage: &str, values: impl Iterator<Item = LightmapTexel>) {
        audit_stage(stage, self.dump, self.charts, self.receivers, values);
    }
}

fn audit_stage(
    stage: &str,
    dump: bool,
    charts: &[(LightmapPatch, Chart)],
    receivers: &[TransportReceiver],
    values: impl Iterator<Item = LightmapTexel>,
) {
    // Iterating can compress and reconstruct lighting even when no files are
    // requested: verbose CPU metrics are separate from hardware receipts.
    if !diagnostics::cpu_audits_allowed() {
        return;
    }
    if dump && diagnostics::enabled() {
        let collected_values = values.collect::<Vec<_>>();
        if let Err(error) =
            diagnostics::dump_stage(stage, charts, receivers, collected_values.iter().copied())
        {
            crate::engine::logging::warn(format_args!("[lighting-diagnostics] {error}"));
        }
        audit_stage_metrics(stage, charts, receivers, collected_values.into_iter());
    } else {
        audit_stage_metrics(stage, charts, receivers, values);
    }
}

/// Opt-in stage measurements before display compression, grouped by room and
/// architectural family. Area weighting prevents tiny charts dominating a report.
fn audit_stage_metrics(
    stage: &str,
    charts: &[(LightmapPatch, Chart)],
    receivers: &[TransportReceiver],
    values: impl Iterator<Item = LightmapTexel>,
) {
    if !crate::engine::logging::verbose() {
        return;
    }
    let mut regions = std::collections::BTreeMap::<String, (f32, f32, f32, f32)>::new();
    let mut samples = receivers.iter().zip(values);
    for (patch, chart) in charts {
        let key = format!("room={:?} kind={:?}", patch.room, patch.kind);
        let entry = regions.entry(key).or_default();
        for _ in 0..chart.width.saturating_mul(chart.height) {
            let Some((receiver, texel)) = samples.next() else {
                break;
            };
            let light = texel.light_at(receiver.normal);
            let luma = channel_luminance(light);
            entry.0 += receiver.area;
            let weighted_luma = receiver.area * luma;
            entry.1 += weighted_luma;
            entry.2 = entry.2.max(luma);
            // At 1.4 the calibrated shoulder retains <5% of an input
            // gradient. Report lost lighting contrast, not emissive pixels.
            if luma > 1.4 {
                entry.3 += receiver.area;
            }
        }
    }
    for (region, (area, sum, peak, shoulder)) in regions {
        if area > 0.0 {
            crate::engine::logging::info(format_args!(
                "[transport-audit] stage={stage} {region} mean={:.6} peak={peak:.6} shoulder_fraction={:.6}",
                sum / area,
                shoulder / area
            ));
        }
    }
}

fn assemble_solved_charts(
    charts: &[(LightmapPatch, Chart)],
    receivers: &[TransportReceiver],
    filtered: &[LightmapTexel],
) -> Result<Vec<SolvedChart>, LightmapFailure> {
    let mut out = Vec::with_capacity(charts.len());
    let mut offset = 0usize;
    for (_, chart) in charts {
        let texels = usize::try_from(chart.width)
            .unwrap_or(0)
            .saturating_mul(usize::try_from(chart.height).unwrap_or(0));
        let end = offset.saturating_add(texels);
        let mut receivers_out = Vec::with_capacity(texels);
        let mut texels_out = Vec::with_capacity(texels);
        for index in offset..end {
            let Some(receiver) = receivers.get(index) else {
                return Err(LightmapFailure::FillSize);
            };
            let Some(value) = filtered.get(index) else {
                return Err(LightmapFailure::FillSize);
            };
            receivers_out.push(*receiver);
            texels_out.push(*value);
        }
        if texels_out.len() != texels {
            return Err(LightmapFailure::FillSize);
        }
        out.push(SolvedChart {
            receivers: receivers_out,
            texels: texels_out,
        });
        offset = end;
    }
    if offset != receivers.len() {
        return Err(LightmapFailure::FillSize);
    }
    Ok(out)
}

/// One receiver's accumulated lobe before the shader reconstruction.
///
/// The solver accumulates the exact first-order field: a mean `irradiance`
/// per channel and, per channel, a direction-weighted moment
/// `sum 0.5 * w_c * omega`. The compact stored form is derived from this by
/// [`compress`], so the moment is only an intermediate, never a lossy
/// container.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Accumulator {
    irradiance: [f32; 3],
    /// `moment[channel][axis]` = `sum 0.5 * w_channel * omega_axis`.
    moment: [[f32; 3]; 3],
    /// Exact cosine integral at the receiver normal, before directional compression.
    surface_light: [f32; 3],
}

fn separate_indirect(
    mut combined: Vec<Accumulator>,
    direct: &[Accumulator],
    cancel: Option<&AtomicBool>,
) -> Result<Vec<Accumulator>, LightmapFailure> {
    if combined.len() != direct.len() || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(LightmapFailure::FillSize);
    }
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    if let Some(indirect) = rtx_bake::transport::indirect::solve(&combined, direct, cancel)? {
        return Ok(indirect);
    }
    for (value, direct_term) in combined.iter_mut().zip(direct) {
        add_scaled(value, direct_term, -1.0);
    }
    Ok(combined)
}

#[derive(Clone, Copy, Default)]
struct DirectLightingSample {
    light: Accumulator,
    visibility: u64,
    rays: usize,
}

/// Immutable solve-local geometry. No radiance or per-order directions live here.
/// The lazy cache is identical for gathers and probes over these exact receivers.
struct ReceiverSet {
    receivers: Vec<TransportReceiver>,
    cache: std::sync::OnceLock<RadianceCache>,
    receiver_ms: f64,
}

impl ReceiverSet {
    fn new(
        scene: &TransportScene,
        charts: &[(LightmapPatch, Chart)],
        cancel: Option<&AtomicBool>,
    ) -> Result<Self, LightmapFailure> {
        let started = std::time::Instant::now();
        let mut receivers = scene.receiver_geometry(charts, cancel)?;
        if !scene.receiver_target.is_empty() && scene.receiver_target.len() != receivers.len() {
            return Err(LightmapFailure::FillSize);
        }
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let gpu_water = rtx_bake::prepare_chart_water(scene, &mut receivers, cancel)?;
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let gpu_water = false;
        if !gpu_water {
            scene.apply_cpu_chart_water(&mut receivers, cancel)?;
        }
        let receiver_ms = started.elapsed().as_secs_f64() * 1_000.0_f64;
        if std::env::var_os("PLACES_SOLVER_PROFILE").is_some() {
            crate::engine::logging::info(format_args!(
                "[transport-owned] receivers={} receiver_capacity_bytes={} max_energy_layers=2 receiver_build_ms={receiver_ms:.3}",
                receivers.len(),
                receivers
                    .capacity()
                    .saturating_mul(std::mem::size_of::<TransportReceiver>()),
            ));
        }
        Ok(Self {
            receivers,
            cache: std::sync::OnceLock::new(),
            receiver_ms,
        })
    }

    fn cache(&self, scene: &TransportScene, charts: &[(LightmapPatch, Chart)]) -> &RadianceCache {
        self.cache.get_or_init(|| {
            let started = std::time::Instant::now();
            let mut cache = RadianceCache::build(&self.receivers, &scene.triangles);
            cache.surface = Some(surface_cache::SurfaceCache::new(
                charts,
                &self.receivers,
                scene.triangles.len(),
            ));
            crate::engine::logging::info(format_args!(
                "[transport-cache] receivers={} build_ms={:.3}",
                self.receivers.len(),
                started.elapsed().as_secs_f64() * 1_000.0_f64,
            ));
            if std::env::var_os("PLACES_SOLVER_PROFILE").is_some() {
                let bytes = cache
                    .cells
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Vec<CacheRepresentative>>())
                    .saturating_add(cache.cells.iter().fold(0_usize, |total, cell| {
                        total.saturating_add(
                            cell.capacity()
                                .saturating_mul(std::mem::size_of::<CacheRepresentative>()),
                        )
                    }))
                    .saturating_add(
                        cache
                            .surface
                            .as_ref()
                            .map_or(0, surface_cache::SurfaceCache::capacity_bytes),
                    );
                crate::engine::logging::info(format_args!(
                    "[transport-owned] immutable_cache_capacity_bytes={bytes}"
                ));
            }
            cache
        })
    }
}

/// Dump-only aggregate counters; normal solves allocate no counter state.
#[derive(Default)]
struct GatherAudit {
    horizon: std::sync::atomic::AtomicUsize,
    traced: std::sync::atomic::AtomicUsize,
    escaped: std::sync::atomic::AtomicUsize,
    hits: std::sync::atomic::AtomicUsize,
    backfaces: std::sync::atomic::AtomicUsize,
    cache_empty: std::sync::atomic::AtomicUsize,
    cache_fallback: std::sync::atomic::AtomicUsize,
    zero_radiance: std::sync::atomic::AtomicUsize,
    cache_cells_examined: std::sync::atomic::AtomicUsize,
    cache_candidates_examined: std::sync::atomic::AtomicUsize,
    connectivity_rays: std::sync::atomic::AtomicUsize,
    blocked_nearest: std::sync::atomic::AtomicUsize,
    cache_normal_rejections: std::sync::atomic::AtomicUsize,
}

#[derive(Clone, Copy)]
enum GatherEvent {
    Horizon,
    Traced,
    Escaped,
    Hit,
    Backface,
    CacheEmpty,
    CacheFallback,
    ZeroRadiance,
    CacheCell,
    CacheCandidate,
    ConnectivityRay,
    BlockedNearest,
    CacheNormalRejection,
}

fn record_gather(audit: Option<&GatherAudit>, event: GatherEvent) {
    let Some(measurements) = audit else {
        return;
    };
    let counter = match event {
        GatherEvent::Horizon => &measurements.horizon,
        GatherEvent::Traced => &measurements.traced,
        GatherEvent::Escaped => &measurements.escaped,
        GatherEvent::Hit => &measurements.hits,
        GatherEvent::Backface => &measurements.backfaces,
        GatherEvent::CacheEmpty => &measurements.cache_empty,
        GatherEvent::CacheFallback => &measurements.cache_fallback,
        GatherEvent::ZeroRadiance => &measurements.zero_radiance,
        GatherEvent::CacheCell => &measurements.cache_cells_examined,
        GatherEvent::CacheCandidate => &measurements.cache_candidates_examined,
        GatherEvent::ConnectivityRay => &measurements.connectivity_rays,
        GatherEvent::BlockedNearest => &measurements.blocked_nearest,
        GatherEvent::CacheNormalRejection => &measurements.cache_normal_rejections,
    };
    let _previous = counter.fetch_add(1, Ordering::Relaxed);
}

impl GatherAudit {
    fn report(&self, order: u8, layers: usize, geometric_samples: usize) {
        let payload = serde_json::json!({
            "diffuse_order": order.saturating_add(1),
            "active_energy_layers": layers,
            "geometric_samples": geometric_samples,
            "logical_samples": geometric_samples.saturating_mul(layers),
            "horizon_rejections": self.horizon.load(Ordering::Relaxed),
            "traced_paths": self.traced.load(Ordering::Relaxed),
            "escaping_paths": self.escaped.load(Ordering::Relaxed),
            "opaque_or_mask_hits": self.hits.load(Ordering::Relaxed),
            "backface_hits": self.backfaces.load(Ordering::Relaxed),
            "cache_empty": self.cache_empty.load(Ordering::Relaxed),
            "cache_nearest_fallback": self.cache_fallback.load(Ordering::Relaxed),
            "all_active_layers_zero_radiance_hits": self.zero_radiance.load(Ordering::Relaxed),
            "cache_cells_examined": self.cache_cells_examined.load(Ordering::Relaxed),
            "cache_candidate_visits": self.cache_candidates_examined.load(Ordering::Relaxed),
            "cache_connectivity_rays": self.connectivity_rays.load(Ordering::Relaxed),
            "cache_blocked_nearest": self.blocked_nearest.load(Ordering::Relaxed),
            "cache_normal_rejections": self.cache_normal_rejections.load(Ordering::Relaxed),
            "meaning": "Cell/candidate counts are actual visits, including nearest searches and repeated fallback visits, not unique entries. Connectivity rays are exact visibility tests. Aggregate geometric paths; logical samples count independent energy layers. Cache-empty is absent visible support, while zero radiance can be valid darkness. Dump-enabled counts include instrumentation cost."
        });
        crate::engine::logging::info(format_args!("[transport-gather] {payload}"));
    }
}

impl Accumulator {
    fn is_finite(&self) -> bool {
        self.irradiance
            .iter()
            .chain(self.moment.iter().flatten())
            .chain(&self.surface_light)
            .all(|value| value.is_finite())
    }
}

/// Adds one contribution to the accumulated field with the 0.5 mean split the
/// stored reconstruction inverts.
fn accumulate_lobe(accumulator: &mut Accumulator, weight: [f32; 3], direction: [f32; 3]) {
    for channel in 0..3 {
        let Some(w) = weight.get(channel) else {
            continue;
        };
        if *w <= 0.0 {
            continue;
        }
        if let Some(slot) = accumulator.irradiance.get_mut(channel) {
            *slot += 0.5 * w;
        }
        let Some(moment) = accumulator.moment.get_mut(channel) else {
            continue;
        };
        for axis in 0..3 {
            if let (Some(slot), Some(component)) = (moment.get_mut(axis), direction.get(axis)) {
                *slot += 0.5 * w * component;
            }
        }
    }
}

/// Retain the cosine integral before the moment representation loses the
/// individual directions. Opposing grazing lights have zero irradiance at an
/// upward receiver even though their stored means are positive.
fn accumulate_surface_lobe(
    accumulator: &mut Accumulator,
    weight: [f32; 3],
    direction: [f32; 3],
    normal: [f32; 3],
) {
    accumulate_lobe(accumulator, weight, direction);
    let cosine = dot(direction, normal).max(0.0);
    accumulate_surface_energy(&mut accumulator.surface_light, weight, cosine);
}

#[expect(
    clippy::suboptimal_flops,
    reason = "Per-channel products are rounded before they enter the existing irradiance sum."
)]
fn accumulate_surface_energy(surface_light: &mut [f32; 3], weight: [f32; 3], cosine: f32) {
    for (slot, channel) in surface_light.iter_mut().zip(weight) {
        *slot += channel * cosine;
    }
}

/// Preserve the exact cosine integral at the geometric normal while keeping
/// the compact directional response for normal maps. Compression alone is not
/// an energy integral: a uniform hemisphere reconstructed 50% too brightly.
fn compress_surface(accumulator: &Accumulator, normal: [f32; 3]) -> LightmapTexel {
    compress_surface_with_floor(accumulator, normal, 0.0)
}

fn compress_surface_with_floor(
    accumulator: &Accumulator,
    normal: [f32; 3],
    relative_floor: f32,
) -> LightmapTexel {
    let mut texel = compress(accumulator);
    let reconstructed: f32 = texel.light_at(normal).iter().sum();
    let target: f32 = accumulator.surface_light.iter().sum();
    let mean: f32 = texel.irradiance.iter().sum();
    // If cancellation leaves less than one stored half-float step of the
    // unscaled mean, the fitted moment is not resolvable in the saved atlas.
    // Keep the cosine integral without amplifying it at other normals.
    if reconstructed <= 0.0 || (relative_floor > 0.0 && reconstructed <= mean * relative_floor) {
        texel.irradiance = accumulator.surface_light;
        texel.direction = [0.0; 3];
        return texel;
    }
    texel.irradiance = accumulator
        .surface_light
        .map(|value| value * mean / reconstructed);
    texel.direction = scale(texel.direction, target / reconstructed);
    // Filtering can retain a neighbour's positive cosine integral while the
    // aggregate moment nearly cancels at this normal. Scaling that tiny
    // reconstruction creates huge opposing f32 terms and loses the integral.
    // As for an exactly zero reconstruction above, retain the finite physical
    // integral isotropically when the directional encoding is ill-conditioned.
    // Invalid source energy still reaches the caller's unchanged strict gate.
    if accumulator.is_finite()
        && accumulator.irradiance.iter().all(|value| *value >= 0.0)
        && accumulator.surface_light.iter().all(|value| *value >= 0.0)
        && mean.is_finite()
        && target.is_finite()
        && normal.iter().all(|value| value.is_finite())
        && !surface_energy_matches(texel, normal, accumulator.surface_light)
    {
        texel.irradiance = accumulator.surface_light;
        texel.direction = [0.0; 3];
    }
    texel
}

/// Floating-point encoding tolerance, independent of artistic brightness.
#[expect(
    clippy::suboptimal_flops,
    reason = "Keep the original rounding of the absolute-plus-relative energy tolerance."
)]
fn surface_energy_matches(texel: LightmapTexel, normal: [f32; 3], expected: [f32; 3]) -> bool {
    texel.is_finite()
        && texel
            .light_at(normal)
            .iter()
            .zip(expected)
            .all(|(actual, target)| {
                target.is_finite() && (*actual - target).abs() <= 1.0e-5 + 1.0e-4 * target.abs()
            })
}

/// Multiplies one sampled weight by a receiver's per-channel attenuation.
fn attenuate(weight: [f32; 3], attenuation: [f32; 3]) -> [f32; 3] {
    [
        weight[0] * attenuation[0],
        weight[1] * attenuation[1],
        weight[2] * attenuation[2],
    ]
}

/// Compresses an accumulated field into the stored moment form.
///
/// The stored `direction` is the vector sum of the per-channel moments
/// `g = sum_c m_c`; the stored `irradiance` is the accumulated mean and the
/// reserved `axis` is written `[0.5, 0.5]`. The reconstruction
/// `max(0, I_c + (I_c / sum I) * (2 * max(0, dot(g, n)) - |g|))` is exact for a
/// single shared direction of any colour and evaluates its nonlinear step on
/// the scalar `dot(g, n)`, so a texel that gathers several directions (`g`
/// partially cancels) reconstructs to the mean plus a smaller directional term
/// instead of picking one dominant lobe.
fn compress(accumulator: &Accumulator) -> LightmapTexel {
    let mut direction = [0.0_f32; 3];
    for moment in &accumulator.moment {
        for (slot, value) in direction.iter_mut().zip(moment) {
            *slot += value;
        }
    }
    LightmapTexel {
        irradiance: accumulator.irradiance,
        direction,
        axis: [0.5, 0.5],
    }
}

/// Per-channel luminance weights used only for thresholds and filtering.
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

#[expect(
    clippy::suboptimal_flops,
    reason = "The ordered channel products and additions retain their current rounding for energy comparisons."
)]
fn channel_luminance(color: [f32; 3]) -> f32 {
    color[0] * LUMA[0] + color[1] * LUMA[1] + color[2] * LUMA[2]
}

/// Bakes the prepared irradiance field a moving object samples at runtime.
///
/// Every probe cell inside a room gets the same direct emitters the lightmap
/// solve used plus one ray-traced diffuse gather against the solved static
/// surfaces, so the field carries the room's real brightness, colour and
/// dominant direction. Probes outside every room, and probes the compiler
/// labels afterwards as inside a wall, stay invalid and are never sampled.
/// Water attenuation applies to the probe's direct and gathered light exactly
/// as it does to a chart receiver. Each probe then uses the same continuous
/// baseline response as static receivers, preserving at least half its local
/// physical gradient without depending on room means or lattice coverage.
///
/// # Errors
///
/// Returns [`LightmapFailure::InvalidConfig`] for an empty or unaddressable
/// receiver set and propagates cancellation as a fill failure.
// one bake, every input explicit
#[expect(
    clippy::too_many_arguments,
    reason = "Probe baking borrows the aligned surface/cache inputs and keeps bake budget, cancellation and base-field policy explicit."
)]
fn bake_probe_field(
    scene: &TransportScene,
    receivers: &[TransportReceiver],
    cache: &RadianceCache,
    values: &[Accumulator],
    emitters: &[usize],
    taps: u8,
    bounces: u8,
    workers: usize,
    cancel: Option<&AtomicBool>,
    base: bool,
) -> Result<ProbeField, LightmapFailure> {
    let Some((original_min, original_cell, original_dims)) =
        probe_lattice(receivers.iter().map(|receiver| &receiver.position))
    else {
        return Err(LightmapFailure::InvalidConfig);
    };
    let original = ProbeLattice {
        min: original_min,
        cell: original_cell,
        dims: original_dims,
    };
    let lattice = match scene.probe_layout {
        Some((expected, selected)) if expected == original => selected,
        Some(_) => return Err(LightmapFailure::FillSize),
        None => original,
    };
    let ProbeLattice { min, cell, dims } = lattice;
    let count = lattice.count();
    if count == 0 || count > crate::engine::lighting::probes::MAX_PROBES {
        return Err(LightmapFailure::InvalidConfig);
    }
    if !scene.probe_target.is_empty() && scene.probe_target.len() != count {
        return Err(LightmapFailure::FillSize);
    }
    if scene
        .probe_phase_rooms()
        .is_some_and(|rooms| rooms.len() != count)
    {
        return Err(LightmapFailure::FillSize);
    }
    if scene.probe_layout.is_some()
        && scene
            .probe_target
            .iter()
            .enumerate()
            .any(|(index, target)| {
                target.position.map(f32::to_bits) != lattice.position(index).map(f32::to_bits)
            })
    {
        return Err(LightmapFailure::FillSize);
    }
    let rays = PROBE_BAKE_RAYS;
    let audit = base && diagnostics::directory(probe_audit::DUMP_ENV).is_some();
    crate::engine::progress::stage_with_unit("solving irradiance probes", "probes");
    let lighting = ProbeLighting {
        receivers,
        cache,
        indirect: (bounces > 0).then_some(values),
        emitters,
        taps,
        base,
    };
    let (baked, recovered_on_gpu) =
        solve_probe_lighting(scene, &lighting, lattice, workers, cancel, audit)?;
    let (mut baked_charts, remainder): (Vec<_>, Vec<_>) = baked
        .into_iter()
        .map(|(probe, attenuation, local, diagnostic)| ((probe, attenuation), (local, diagnostic)))
        .unzip();
    let (local_probes, diagnostics): (Vec<_>, Vec<_>) = remainder.into_iter().unzip();
    // Use the same local support field and continuous response as the atlas.
    if base && !recovered_on_gpu {
        scene.apply_probe_fill(&mut baked_charts);
    }
    if baked_charts
        .iter()
        .any(|(probe, _)| probe.validate().is_err())
    {
        return Err(LightmapFailure::FillNonFinite);
    }
    let probes = baked_charts.into_iter().map(|(probe, _)| probe).collect();
    let field = ProbeField {
        switchable_indirect: Vec::new(),
        min,
        cell_m: cell,
        dims: [
            u32::try_from(dims[0]).unwrap_or(u32::MAX),
            u32::try_from(dims[1]).unwrap_or(u32::MAX),
            u32::try_from(dims[2]).unwrap_or(u32::MAX),
        ],
        probes,
        local_direct: Some(ProbeDirectField {
            light_indices: scene
                .runtime_direct_lights
                .iter()
                .map(|(_, source)| *source)
                .collect(),
            probes: local_probes,
        }),
    };
    if field.validate_local_direct().is_err() {
        return Err(LightmapFailure::FillNonFinite);
    }
    if audit && let Err(error) = probe_audit::dump_bake(&field, &diagnostics, rays, bounces) {
        crate::engine::logging::warn(format_args!("[probe-diagnostics] {error}"));
    }
    Ok(field)
}

type BakedProbe = (
    ProbeSample,
    [f32; 3],
    LightmapTexel,
    Option<probe_audit::ProbeAudit>,
);

fn solve_probe_lighting(
    scene: &TransportScene,
    lighting: &ProbeLighting<'_>,
    lattice: ProbeLattice,
    workers: usize,
    cancel: Option<&AtomicBool>,
    audit: bool,
) -> Result<(Vec<BakedProbe>, bool), LightmapFailure> {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        if audit
            && let Some(mut report) = rtx_bake::request().filter(|report| report.full_transport)
        {
            let reason = "GPU probes cannot run with the CPU probe audit";
            report.probe_fallbacks.push(reason.into());
            rtx_bake::record(report);
            if rtx_bake::full_transport_required() {
                return Err(LightmapFailure::RtxRequired);
            }
        }
        if !audit && let Some(field) = bake_rtx_probes(scene, lighting, lattice, cancel)? {
            return Ok((field, true));
        }
    }
    parallel_map(lattice.count(), workers, cancel, |index| {
        bake_probe(scene, lighting, lattice.position(index), index, audit)
    })
    .map(|field| (field, false))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn bake_rtx_probes(
    scene: &TransportScene,
    lighting: &ProbeLighting<'_>,
    lattice: ProbeLattice,
    cancel: Option<&AtomicBool>,
) -> Result<Option<Vec<BakedProbe>>, LightmapFailure> {
    let Some(mut report) = rtx_bake::request().filter(|report| report.full_transport) else {
        return Ok(None);
    };
    let result =
        match rtx_bake::transport::probes::solve(scene, lighting, lattice, cancel, &mut report) {
            Ok((field, stats)) => {
                report.probes.push(stats);
                Some(field)
            }
            Err(reason) => {
                if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                    return Err(LightmapFailure::FillSize);
                }
                crate::engine::logging::warn(format_args!(
                    "[bake-rtx] probe GPU failure: {reason}"
                ));
                report
                    .probe_fallbacks
                    .push(format!("probe lighting: {reason}"));
                None
            }
        };
    rtx_bake::record(report);
    if result.is_none() && rtx_bake::full_transport_required() {
        return Err(LightmapFailure::RtxRequired);
    }
    Ok(result)
}

fn append_switchable_probe_field(
    probes: &mut Option<ProbeField>,
    light_index: usize,
    switched: Option<ProbeField>,
) -> Result<(), LightmapFailure> {
    let (Some(base), Some(plane)) = (probes.as_mut(), switched) else {
        return Ok(());
    };
    if base.min.map(f32::to_bits) != plane.min.map(f32::to_bits)
        || base.cell_m.to_bits() != plane.cell_m.to_bits()
        || base.dims != plane.dims
        || base.probes.len() != plane.probes.len()
    {
        return Err(LightmapFailure::FillSize);
    }
    base.switchable_indirect.push(ProbeSwitchableField {
        light_index: u32::try_from(light_index).map_err(|_index| LightmapFailure::FillSize)?,
        probes: plane.probes.into_iter().map(ProbeSample::texel).collect(),
    });
    base.validate_switchable_indirect()
        .map_err(|_invalid| LightmapFailure::FillNonFinite)
}

fn probe_front_face(
    triangle: &TransportTriangle,
    direction: [f32; 3],
    diagnostic: &mut Option<probe_audit::ProbeAudit>,
) -> bool {
    let front = dot(direction, triangle.normal) < 0.0;
    if !front && let Some(back_diagnostic) = diagnostic {
        back_diagnostic.surface_hits = back_diagnostic.surface_hits.saturating_add(1);
        back_diagnostic.zero_radiance_hits = back_diagnostic.zero_radiance_hits.saturating_add(1);
    }
    front
}

/// Accumulate the always-on finite sources and, when requested, their support.
fn accumulate_probe_emitters(
    scene: &TransportScene,
    accumulator: &mut Accumulator,
    position: [f32; 3],
    attenuation: [f32; 3],
    taps: u8,
    audit: bool,
) -> Vec<usize> {
    let mut visible_emitters = Vec::new();
    for (emitter_index, (emitter, prepared)) in scene
        .emitters
        .iter()
        .zip(&scene.prepared_emitters)
        .enumerate()
    {
        if emitter.switchable.is_some() || emitter.intensity <= 0.0 {
            continue;
        }
        let previous = accumulator.irradiance;
        let _emitter_sample_status = emitter.accumulate_direct(
            prepared,
            scene,
            accumulator,
            position,
            position,
            None,
            attenuation,
            DirectEmitterTaps::Standard(taps),
        );
        if audit
            && accumulator
                .irradiance
                .iter()
                .zip(previous)
                .any(|(actual, before)| *actual > before)
        {
            visible_emitters.push(emitter_index);
        }
    }
    visible_emitters
}

fn selected_probe_direct(
    scene: &TransportScene,
    position: [f32; 3],
    attenuation: [f32; 3],
    taps: u8,
) -> LightmapTexel {
    let mut local = Accumulator::default();
    for (slot, _) in &scene.runtime_direct_lights {
        if let (Some(emitter), Some(prepared)) = (
            scene.emitters.get(*slot),
            scene.prepared_emitters.get(*slot),
        ) {
            let _sample = emitter.accumulate_direct(
                prepared,
                scene,
                &mut local,
                position,
                position,
                None,
                attenuation,
                DirectEmitterTaps::Standard(taps),
            );
        }
    }
    compress(&local)
}

fn initial_probe_contributions(
    scene: &TransportScene,
    position: [f32; 3],
    attenuation: [f32; 3],
    lighting: &ProbeLighting<'_>,
    audit: bool,
) -> (Accumulator, LightmapTexel, Vec<usize>) {
    let mut combined = Accumulator::default();
    let taps = lighting.taps;
    if !lighting.base {
        if scene.prepares_switchable_direct() {
            for slot in lighting.emitters {
                if let (Some(emitter), Some(prepared)) = (
                    scene.emitters.get(*slot),
                    scene.prepared_emitters.get(*slot),
                ) {
                    let _sample = emitter.accumulate_direct(
                        prepared,
                        scene,
                        &mut combined,
                        position,
                        position,
                        None,
                        attenuation,
                        DirectEmitterTaps::Standard(taps),
                    );
                }
            }
        }
        return (combined, LightmapTexel::ZERO, Vec::new());
    }
    let _global = scene.accumulate_global(&mut combined, position, None, attenuation, taps);
    let visible =
        accumulate_probe_emitters(scene, &mut combined, position, attenuation, taps, audit);
    let local = selected_probe_direct(scene, position, attenuation, taps);
    (combined, local, visible)
}

/// Direct light is evaluated at the actual ray hit. Only higher orders borrow
/// visible coplanar cached irradiance; no direct shadow edge is interpolated.
struct ProbeLighting<'a> {
    receivers: &'a [TransportReceiver],
    cache: &'a RadianceCache,
    indirect: Option<&'a [Accumulator]>,
    emitters: &'a [usize],
    taps: u8,
    base: bool,
}

impl ProbeLighting<'_> {
    fn at_hit(&self, scene: &TransportScene, point: [f32; 3], surface: usize) -> [f32; 3] {
        let direct = scene.reflected_direct_at(point, surface, self.emitters, self.base, self.taps);
        let indirect = self.indirect.map_or([0.0; 3], |values| {
            self.cache
                .sample_surface(scene, point, surface, self.receivers, values)
                .surface_light
        });
        add(direct, indirect)
    }
}

fn bake_probe(
    scene: &TransportScene,
    lighting: &ProbeLighting<'_>,
    position: [f32; 3],
    index: usize,
    audit: bool,
) -> (
    ProbeSample,
    [f32; 3],
    LightmapTexel,
    Option<probe_audit::ProbeAudit>,
) {
    let rays = PROBE_BAKE_RAYS;
    let inverse_rays = 1.0 / f32::from(u16::try_from(rays).unwrap_or(u16::MAX));
    let attenuation = scene.attenuation_at(position);
    let target_room = scene
        .probe_target
        .get(index)
        .map_or(-1_i32, |target| target.room);
    let clear = scene.probe_is_clear_in_lattice(index, position);
    let skip = !clear || (!scene.probe_target.is_empty() && target_room < 0_i32);
    if skip {
        return (
            ProbeSample {
                room: -1,
                axis: [0.5; 2],
                ..ProbeSample::default()
            },
            attenuation,
            LightmapTexel::ZERO,
            audit.then(|| {
                probe_audit::ProbeAudit::new(position, target_room, &Accumulator::default())
            }),
        );
    }
    let (mut accumulator, local_direct, visible_emitters) =
        initial_probe_contributions(scene, position, attenuation, lighting, audit);
    let mut diagnostic =
        audit.then(|| probe_audit::ProbeAudit::new(position, target_room, &accumulator));
    if let Some(chart_diagnostic) = &mut diagnostic {
        chart_diagnostic.visible_emitters = visible_emitters;
        chart_diagnostic.selected_direct = local_direct.irradiance;
        chart_diagnostic.selected_direct_moment = local_direct.direction;
    }
    let mut indirect = Accumulator::default();
    for ray in 0..rays {
        let direction = probe_direction(ray);
        let (nearest_hit, throughput) = scene.intersect_transport(position, direction);
        let Some((distance, triangle_index)) = nearest_hit else {
            if let Some(chart_diagnostic) = &mut diagnostic {
                chart_diagnostic.escaping_rays = chart_diagnostic.escaping_rays.saturating_add(1);
            }
            // Environment radiance is an incoming contribution just like
            // a reflected surface, with the same sphere-mean convention.
            if lighting.base {
                accumulate_lobe(
                    &mut indirect,
                    attenuate(
                        scale(scene.sky_radiance, 2.0 * inverse_rays * throughput),
                        attenuation,
                    ),
                    direction,
                );
            }
            continue;
        };
        let Some(triangle) = scene.triangles.get(triangle_index) else {
            continue;
        };
        let hit_position = add(position, scale(direction, distance));
        if !probe_front_face(triangle, direction, &mut diagnostic) {
            continue;
        }
        let radiance = lighting.at_hit(scene, hit_position, triangle_index);
        if let Some(chart_diagnostic) = &mut diagnostic {
            chart_diagnostic.surface_hits = chart_diagnostic.surface_hits.saturating_add(1);
            if radiance.iter().all(|channel| *channel <= 0.0) {
                chart_diagnostic.zero_radiance_hits =
                    chart_diagnostic.zero_radiance_hits.saturating_add(1);
            }
        }
        let weight = scale(attenuate(triangle.albedo, radiance), 2.0 * inverse_rays);
        accumulate_lobe(
            &mut indirect,
            attenuate(scale(weight, throughput), attenuation),
            direction,
        );
    }
    if let Some(chart_diagnostic) = &mut diagnostic {
        let texel = compress(&indirect);
        chart_diagnostic.indirect = texel.irradiance;
        chart_diagnostic.indirect_moment = texel.direction;
    }
    add_scaled(&mut accumulator, &indirect, 1.0);
    let texel = compress(&accumulator);
    (
        crate::engine::lighting::probes::ProbeSample {
            irradiance: texel.irradiance,
            direction: texel.direction,
            axis: texel.axis,
            room: -1,
        },
        attenuation,
        local_direct,
        diagnostic,
    )
}

/// Antipodal probe gather budget, selected against occluded high-sample
/// controls. Surface and air-point quadrature have distinct angular support.
pub const PROBE_BAKE_RAYS: usize = 512;

/// Minimum air clearance around a probe, in metres. This is a placement
/// constraint, not the much smaller numerical ray-origin offset.
pub const PROBE_CLEARANCE_M: f32 = 0.05;

/// Shared stratified antipodal directions. Pairing cancels a constant
/// environment's moment exactly; sharing directions makes neighboring probes
/// depend on changes in geometry/light rather than independent random noise.
#[expect(
    clippy::cast_precision_loss,
    clippy::as_conversions,
    reason = "The private caller enumerates 512 probe rays, so pair is 0..255 and half is 256; their f32 conversions are exact."
)]
#[expect(
    clippy::suboptimal_flops,
    reason = "Round the squared vertical component before computing the existing sampling radius."
)]
fn probe_direction(ray: usize) -> [f32; 3] {
    let pair = ray / 2;
    let half = PROBE_BAKE_RAYS / 2;
    let y = (pair as f32 + 0.5) / half as f32;
    let radius = (1.0 - y * y).sqrt();
    // Bit-reversed azimuth plus stratified height gives a low-discrepancy
    // hemisphere; its antipode preserves a constant field's zero moment.
    let azimuth = f32::from(u16::try_from(pair).unwrap_or(0).reverse_bits()) / 65_536.0;
    let phi = std::f32::consts::TAU * azimuth;
    let (sin, cos) = phi.sin_cos();
    let direction = [radius * cos, y, radius * sin];
    if ray.is_multiple_of(2) {
        direction
    } else {
        scale(direction, -1.0)
    }
}

/// The lattice coordinates of a flat probe index.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Both divisors are normalized with max(1), so these unsigned divisions and remainders cannot panic."
)]
fn lattice_from_index(index: usize, dims: [usize; 3]) -> (usize, usize, usize) {
    let x = index % dims[0].max(1);
    let y = (index / dims[0].max(1)) % dims[1].max(1);
    let z = index / dims[0].max(1) / dims[1].max(1);
    (x, y, z)
}

/// The previous pass's solved light on a coarse 3D grid.
///
/// A bounce ray reads this cache at its hit point, which is what turns one
/// bounce pass into a full diffuse gather without a receiver-to-receiver
/// quadratic loop. Each cell keeps one representative for every triangle
/// occupying it, so adjacent charts cannot evict each other's light. A lookup
/// only accepts representatives on the hit surface's own side: a cell
/// that straddles a wall therefore cannot migrate a lit room's light through
/// the solid, and a hit whose neighbourhood holds no receiver on its side reads
/// zero instead of a neighbour's light.
struct RadianceCache {
    min: [f32; 3],
    cell: f32,
    dims: [usize; 3],
    /// One receiver per (cell, triangle), chosen nearest the cell centre.
    cells: Vec<Vec<CacheRepresentative>>,
    surface: Option<surface_cache::SurfaceCache>,
}

#[derive(Clone, Copy)]
struct CacheRepresentative {
    receiver: usize,
    distance: f32,
    /// Conservative normal bins occupy existing padding on 64-bit targets.
    normal_mask: u32,
}

/// Three disjoint bins per normal component; this is only a rejection filter.
/// The exact approximate-plane predicate still admits every candidate in order.
fn cache_normal_bin(value: f32) -> u32 {
    if value < -0.5 {
        1
    } else if value > 0.5 {
        4
    } else {
        2
    }
}

fn cache_normal_query(normal: [f32; 3]) -> u32 {
    if !normal.iter().all(|value| value.is_finite()) {
        return 0;
    }
    cache_normal_bin(normal[0])
        | (cache_normal_bin(normal[1]) << 3_u32)
        | (cache_normal_bin(normal[2]) << 6_u32)
}

fn cache_normal_mask(normal: [f32; 3]) -> u32 {
    // Twice same_lighting_plane's component tolerance conservatively covers
    // subtraction rounding at both bin edges. Non-finite values reject nothing.
    let margin = 16.0 * f32::EPSILON;
    let component = |value: f32| {
        if !value.is_finite() {
            return 7;
        }
        u32::from(value <= -0.5 + margin)
            | (u32::from(value >= -0.5 - margin && value <= 0.5 + margin) << 1_u32)
            | (u32::from(value >= 0.5 - margin) << 2_u32)
    };
    component(normal[0]) | (component(normal[1]) << 3_u32) | (component(normal[2]) << 6_u32)
}

/// The hit plane and air-side endpoint are invariant throughout a cache lookup.
#[derive(Clone, Copy)]
struct SurfaceCacheTarget<'a> {
    triangle: &'a TransportTriangle,
    ray_origin: [f32; 3],
    normal_query: u32,
}

impl<'a> SurfaceCacheTarget<'a> {
    fn new(scene: &'a TransportScene, surface: usize, point: [f32; 3]) -> Option<Self> {
        let hit = scene.triangles.get(surface)?;
        // Keep the existing projection and coordinate-scaled offset exactly.
        let on_plane = sub(
            point,
            scale(hit.normal, dot(sub(point, hit.p0), hit.normal)),
        );
        Some(Self {
            triangle: hit,
            ray_origin: receiver_position(on_plane, hit.normal),
            normal_query: cache_normal_query(hit.normal),
        })
    }
}

impl RadianceCache {
    fn build(receivers: &[TransportReceiver], triangles: &[TransportTriangle]) -> Self {
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for receiver in receivers {
            for ((value, low), high) in receiver.position.into_iter().zip(&mut min).zip(&mut max) {
                *low = low.min(value);
                *high = high.max(value);
            }
        }
        if !min[0].is_finite() {
            return Self {
                min: [0.0; 3],
                cell: CACHE_CELL_M,
                dims: [0, 0, 0],
                cells: Vec::new(),
                surface: None,
            };
        }
        let extent = [
            (max[0] - min[0]).max(0.0),
            (max[1] - min[1]).max(0.0),
            (max[2] - min[2]).max(0.0),
        ];
        let mut dims = [1usize; 3];
        let mut cell = CACHE_CELL_M;
        for (dim, size) in dims.iter_mut().zip(extent) {
            let requested = (size / CACHE_CELL_M).ceil().max(1.0);
            let cap = f32::from(u16::try_from(MAX_CACHE_CELLS).unwrap_or(u16::MAX)).max(1.0);
            let capped = requested.min(cap);
            #[expect(
                clippy::as_conversions,
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "The integral cache dimension is capped at MAX_CACHE_CELLS (96) before conversion."
            )]
            // Bounded by MAX_CACHE_CELLS (96), so the cast is exact.
            let count = capped as usize;
            *dim = count.max(1);
            // The cell size is the largest one that keeps every receiver
            // inside the grid, so the cache is both bounded and complete.
            cell = cell.max(size / f32::from(u16::try_from(count.max(1)).unwrap_or(1)));
        }
        let cell_m = if cell.is_finite() && cell > 1.0e-4 {
            cell
        } else {
            CACHE_CELL_M
        };
        let total = dims[0].saturating_mul(dims[1]).saturating_mul(dims[2]);
        let mut cells: Vec<Vec<usize>> = vec![Vec::new(); total];
        for (index, receiver) in receivers.iter().enumerate() {
            let Some(cell_index) = cache_insertion_cell(receiver.position, min, max, cell_m, dims)
            else {
                continue;
            };
            let centre = cell_centre(cell_index, min, cell_m, dims);
            #[expect(
                clippy::suboptimal_flops,
                reason = "Cache representative selection depends on the existing rounding of the ordered sum of squared distances."
            )]
            let distance = (receiver.position[0] - centre[0]).powi(2)
                + (receiver.position[1] - centre[1]).powi(2)
                + (receiver.position[2] - centre[2]).powi(2);
            let Some(entries) = cells.get_mut(cell_index) else {
                continue;
            };
            if let Some(previous) = entries.iter_mut().find(|entry| {
                receivers
                    .get(**entry)
                    .is_some_and(|candidate| candidate.surface == receiver.surface)
            }) {
                let old_distance = receivers.get(*previous).map_or(f32::INFINITY, |candidate| {
                    dot(
                        sub(candidate.position, centre),
                        sub(candidate.position, centre),
                    )
                });
                if receivers.get(*previous).is_some_and(|candidate| {
                    cache_sample_order(
                        distance,
                        receiver.position,
                        old_distance,
                        candidate.position,
                        cell_m,
                    )
                    .is_lt()
                }) {
                    *previous = index;
                }
            } else {
                entries.push(index);
            }
        }
        let representatives = cache_representatives(cells, receivers, triangles, min, cell_m, dims);
        Self {
            min,
            cell: cell_m,
            dims,
            cells: representatives,
            surface: None,
        }
    }

    /// Number of cells that hold a representative receiver.
    fn occupied_cells(&self) -> usize {
        self.cells.iter().filter(|cell| !cell.is_empty()).count()
    }

    /// Select a visible coplanar representative without borrowing another
    /// plane's light, including the opposite face of a thin wall in the cell.
    fn representative_at(
        &self,
        scene: &TransportScene,
        cell: usize,
        target: SurfaceCacheTarget<'_>,
        receivers: &[TransportReceiver],
    ) -> Option<usize> {
        self.representative_at_audited::<false>(scene, cell, target, receivers, None)
    }

    fn representative_at_audited<const AUDIT: bool>(
        &self,
        scene: &TransportScene,
        cell: usize,
        target: SurfaceCacheTarget<'_>,
        receivers: &[TransportReceiver],
        audit: Option<&GatherAudit>,
    ) -> Option<usize> {
        if AUDIT {
            record_gather(audit, GatherEvent::CacheCell);
        }
        let hit = target.triangle;
        let candidates = self.cells.get(cell)?.iter().filter_map(|entry| {
            if AUDIT {
                record_gather(audit, GatherEvent::CacheCandidate);
            }
            if entry.normal_mask & target.normal_query != target.normal_query {
                if AUDIT {
                    record_gather(audit, GatherEvent::CacheNormalRejection);
                }
                return None;
            }
            let index = entry.receiver;
            let receiver = receivers.get(index)?;
            let candidate = scene
                .triangles
                .get(usize::try_from(receiver.surface).ok()?)?;
            if !same_lighting_plane(hit, candidate) {
                return None;
            }
            Some((entry.distance, index))
        });
        // Usually the nearest compatible sample is visible. Test it once;
        // only search the remaining candidates when a real divider blocks it.
        let compare = |(left, li): &(f32, usize), (right, ri): &(f32, usize)| {
            let lp = receivers.get(*li).map_or([0.0; 3], |r| r.position);
            let rp = receivers.get(*ri).map_or([0.0; 3], |r| r.position);
            cache_sample_order(*left, lp, *right, rp, self.cell)
        };
        let (_, closest) = candidates.clone().min_by(compare)?;
        if AUDIT {
            record_gather(audit, GatherEvent::ConnectivityRay);
        }
        if let Some(receiver) = receivers.get(closest)
            && !scene.occluded(receiver.ray_origin, target.ray_origin)
        {
            return Some(closest);
        }
        if AUDIT {
            record_gather(audit, GatherEvent::BlockedNearest);
        }
        candidates
            .filter(|(_, index)| {
                *index != closest
                    && receivers.get(*index).is_some_and(|receiver| {
                        if AUDIT {
                            record_gather(audit, GatherEvent::ConnectivityRay);
                        }
                        !scene.occluded(receiver.ray_origin, target.ray_origin)
                    })
            })
            .min_by(compare)
            .map(|(_, index)| index)
    }

    /// Interpolated cached light at `point`, restricted to visible samples on
    /// the hit triangle's oriented plane.
    fn sample_surface(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        surface: usize,
        receivers: &[TransportReceiver],
        values: &[Accumulator],
    ) -> Accumulator {
        if let Some(stencil) = self
            .surface
            .as_ref()
            .and_then(|cache| cache.stencil(scene, point, surface, receivers))
        {
            return stencil.sample_accumulators(values);
        }
        if self.cells.is_empty() || !point.iter().all(|value| value.is_finite()) {
            return Accumulator::default();
        }
        let Some(target) = SurfaceCacheTarget::new(scene, surface, point) else {
            return Accumulator::default();
        };
        let coords = [
            (point[0] - self.min[0]) / self.cell - 0.5,
            (point[1] - self.min[1]) / self.cell - 0.5,
            (point[2] - self.min[2]) / self.cell - 0.5,
        ];
        let base = [coords[0].floor(), coords[1].floor(), coords[2].floor()];
        let frac = [
            (coords[0] - base[0]).clamp(0.0, 1.0),
            (coords[1] - base[1]).clamp(0.0, 1.0),
            (coords[2] - base[2]).clamp(0.0, 1.0),
        ];
        let mut total = Accumulator::default();
        let mut weight_sum = 0.0_f32;
        for dz in 0_i16..2_i16 {
            for dy in 0_i16..2_i16 {
                for dx in 0_i16..2_i16 {
                    let weight = (if dx == 0_i16 { 1.0 - frac[0] } else { frac[0] })
                        * (if dy == 0_i16 { 1.0 - frac[1] } else { frac[1] })
                        * (if dz == 0_i16 { 1.0 - frac[2] } else { frac[2] });
                    if weight <= 0.0 {
                        continue;
                    }
                    let cell = [
                        base[0] + f32::from(dx),
                        base[1] + f32::from(dy),
                        base[2] + f32::from(dz),
                    ];
                    let Some(index) = lattice_cell(cell, self.dims) else {
                        continue;
                    };
                    let Some(receiver) = self.representative_at(scene, index, target, receivers)
                    else {
                        continue;
                    };
                    let Some(value) = values.get(receiver) else {
                        continue;
                    };
                    // A single architectural triangle can straddle a divider.
                    // Surface identity alone cannot isolate its two sides.
                    weight_sum += weight;
                    add_scaled(&mut total, value, weight);
                }
            }
        }
        if weight_sum <= 0.0 {
            return self.nearest_visible_surface(scene, point, surface, base, receivers, values);
        }
        let inverse = 1.0 / weight_sum;
        for ((surface_light, irradiance), moment) in total
            .surface_light
            .iter_mut()
            .zip(&mut total.irradiance)
            .zip(&mut total.moment)
        {
            *surface_light *= inverse;
            *irradiance *= inverse;
            for slot in moment {
                *slot *= inverse;
            }
        }
        total
    }
    fn nearest_visible_surface(
        &self,
        scene: &TransportScene,
        point: [f32; 3],
        surface: usize,
        base: [f32; 3],
        receivers: &[TransportReceiver],
        values: &[Accumulator],
    ) -> Accumulator {
        // No interpolatable representative: fall back to the nearest
        // representative on the correct side within a bounded
        // neighbourhood, then to zero.
        let Some(target) = SurfaceCacheTarget::new(scene, surface, point) else {
            return Accumulator::default();
        };
        let mut best: Option<(f32, Accumulator)> = None;
        for dz in -2_i16..=2 {
            for dy in -2_i16..=2 {
                for dx in -2_i16..=2 {
                    let cell = [
                        base[0] + f32::from(dx),
                        base[1] + f32::from(dy),
                        base[2] + f32::from(dz),
                    ];
                    let Some(index) = lattice_cell(cell, self.dims) else {
                        continue;
                    };
                    let distance = dx.abs().saturating_add(dy.abs()).saturating_add(dz.abs());
                    let search_distance = f32::from(distance);
                    // Test distance before visibility: this candidate cannot
                    // replace the best, even if its connectivity ray succeeds.
                    if best.is_some_and(|(current, _)| search_distance >= current) {
                        continue;
                    }
                    let Some(receiver) = self.representative_at(scene, index, target, receivers)
                    else {
                        continue;
                    };
                    let Some(value) = values.get(receiver) else {
                        continue;
                    };
                    best = Some((search_distance, *value));
                }
            }
        }
        best.map_or_else(Accumulator::default, |(_, value)| value)
    }
}

/// The reference cache comparison uses an immutable centre and dot product.
/// Retain its representative order and ties; do not sort approximate planes.
fn cache_representatives(
    cells: Vec<Vec<usize>>,
    receivers: &[TransportReceiver],
    triangles: &[TransportTriangle],
    min: [f32; 3],
    cell: f32,
    dims: [usize; 3],
) -> Vec<Vec<CacheRepresentative>> {
    cells
        .into_iter()
        .enumerate()
        .map(|(index, entries)| {
            let centre = cell_centre(index, min, cell, dims);
            entries
                .into_iter()
                .filter_map(|receiver_index| {
                    let receiver = receivers.get(receiver_index)?;
                    let delta = sub(receiver.position, centre);
                    Some(CacheRepresentative {
                        receiver: receiver_index,
                        distance: dot(delta, delta),
                        normal_mask: usize::try_from(receiver.surface)
                            .ok()
                            .and_then(|surface| triangles.get(surface))
                            .map_or(u32::MAX, |triangle| cache_normal_mask(triangle.normal)),
                    })
                })
                .collect()
        })
        .collect()
}

/// Grid-equivalent samples can differ by a few rounding steps when authored
/// through differently sized charts. Resolve distance ties spatially, so a
/// triangle or chart iteration order cannot select another cache sample.
fn cache_sample_order(
    left: f32,
    lp: [f32; 3],
    right: f32,
    rp: [f32; 3],
    cell: f32,
) -> std::cmp::Ordering {
    let distance_error = 32.0 * f32::EPSILON * cell.powi(2).max(left).max(right);
    if (left - right).abs() > distance_error {
        return left.total_cmp(&right);
    }
    for (a, b) in lp.iter().zip(rp) {
        let error = 8.0 * f32::EPSILON * a.abs().max(b.abs()).max(1.0);
        if (*a - b).abs() > error {
            return a.total_cmp(&b);
        }
    }
    std::cmp::Ordering::Equal
}

/// Irradiance may interpolate across a coplanar triangulation edge. The hit
/// triangle still supplies its own albedo; charts, materials and geometry are
/// never merged. Visibility checks keep disconnected pieces isolated.
fn same_lighting_plane(left: &TransportTriangle, right: &TransportTriangle) -> bool {
    if left
        .normal
        .iter()
        .zip(right.normal)
        .any(|(a, b)| (*a - b).abs() > 8.0 * f32::EPSILON)
    {
        return false;
    }
    let magnitude = left
        .p0
        .iter()
        .chain(&right.p0)
        .fold(1.0_f32, |scale, v| scale.max(v.abs()));
    dot(left.normal, sub(right.p0, left.p0)).abs() <= 2.0 * SURFACE_OFFSET_M * magnitude
}

/// Adds one accumulator scaled by `weight` into `total`.
fn add_scaled(total: &mut Accumulator, value: &Accumulator, weight: f32) {
    for (channel, (surface_light, source_light)) in total
        .surface_light
        .iter_mut()
        .zip(value.surface_light)
        .enumerate()
    {
        let scaled_surface_light = weight * source_light;
        *surface_light += scaled_surface_light;
        if let (Some(slot), Some(source)) = (
            total.irradiance.get_mut(channel),
            value.irradiance.get(channel),
        ) {
            *slot += weight * source;
        }
        if let (Some(slot), Some(source)) =
            (total.moment.get_mut(channel), value.moment.get(channel))
        {
            for axis in 0..3 {
                if let (Some(component), Some(source_component)) =
                    (slot.get_mut(axis), source.get(axis))
                {
                    *component += weight * source_component;
                }
            }
        }
    }
}

/// The world-space centre of one lattice cell.
#[expect(
    clippy::cast_precision_loss,
    clippy::as_conversions,
    clippy::arithmetic_side_effects,
    reason = "Private callers enumerate the radiance cache capped at 96 cells per axis, so coordinates convert exactly to f32; max(1) makes every decomposition divisor nonzero."
)]
fn cell_centre(index: usize, min: [f32; 3], cell: f32, dims: [usize; 3]) -> [f32; 3] {
    let mut remaining = index;
    let mut lattice = [0usize; 3];
    for axis in (0..3).rev() {
        let size = dims.get(axis).copied().unwrap_or(1).max(1);
        if let Some(slot) = lattice.get_mut(axis) {
            *slot = remaining % size;
        }
        remaining /= size;
    }
    [
        lattice_axis_centre(min[0], lattice[0] as f32, cell),
        lattice_axis_centre(min[1], lattice[1] as f32, cell),
        lattice_axis_centre(min[2], lattice[2] as f32, cell),
    ]
}

/// Insert a sample within the measured receiver bounds. The upper edge
/// belongs to the last cell even when its normalized coordinate rounds up to
/// the cell count. Query indices still use the open upper lattice bound.
fn cache_insertion_cell(
    position: [f32; 3],
    min: [f32; 3],
    max: [f32; 3],
    cell: f32,
    dims: [usize; 3],
) -> Option<usize> {
    let mut lattice = [0.0; 3];
    for (axis, (coordinate, count)) in lattice.iter_mut().zip(dims).enumerate() {
        let value = *position.get(axis)?;
        let low = *min.get(axis)?;
        let high = *max.get(axis)?;
        if !(low..=high).contains(&value) {
            return None;
        }
        let grid = (value - low) / cell;
        if !grid.is_finite() {
            return None;
        }
        let last = u16::try_from(count.checked_sub(1)?).ok()?;
        *coordinate = grid.min(f32::from(last));
    }
    lattice_cell(lattice, dims)
}

/// The flat grid index of a lattice cell, or `None` when outside the grid.
fn lattice_cell(lattice: [f32; 3], dims: [usize; 3]) -> Option<usize> {
    let mut index = 0usize;
    for (value, dim) in lattice.into_iter().zip(dims) {
        if !value.is_finite() || value < 0.0 {
            return None;
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "Finite nonnegative float casts saturate; out-of-grid results are rejected and flattening uses checked arithmetic."
        )]
        // The value is finite and non-negative; the range check against `dims`
        // rejects anything that would truncate past the grid.
        let cell = value as usize;
        if cell >= dim {
            return None;
        }
        index = index.checked_mul(dim)?.checked_add(cell)?;
    }
    Some(index)
}

/// A deterministic base sequence seed. Surface gathers rotate sequence zero
/// by their world-space position; probes use their lattice index.
fn ray_seed(receiver: usize, pass: u8) -> u64 {
    u64::try_from(receiver)
        .unwrap_or(u64::MAX)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(pass).wrapping_mul(0xD1B5_4A32_D192_ED03))
        | 1
}

/// One `0..1` value from a `SplitMix64` sequence.
fn next_unit(state: &mut u64) -> f32 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31_i32;
    // The top 24 bits are uniform enough for a ray direction, and 2^24 is
    // exactly representable in f32.
    #[expect(
        clippy::as_conversions,
        clippy::cast_precision_loss,
        reason = "Shifting retains only 24 bits, checked to fit u32; all such integers convert exactly to f32 before normalization by 2^24."
    )]
    // The shift keeps the value inside 24 bits by construction.
    let value = u32::try_from(z >> 40_i32).unwrap_or(0) as f32 / 16_777_216.0;
    value.min(1.0)
}

/// Transform a canonical hemisphere direction around `normal`.
///
/// The Duff et al. branchless orthonormal basis keeps the sampling frame
/// continuous across the normal's sign changes, so a chart boundary cannot
/// produce a visible seam from the ray directions alone.
#[expect(
    clippy::suboptimal_flops,
    reason = "The signed basis keeps each multiply and add rounded separately."
)]
fn hemisphere_axes(normal: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let sign = if normal[2] >= 0.0 { 1.0 } else { -1.0 };
    let a = -1.0 / (sign + normal[2]);
    let b = normal[0] * normal[1] * a;
    let t1 = [
        1.0 + sign * normal[0] * normal[0] * a,
        sign * b,
        -sign * normal[0],
    ];
    let t2 = [b, sign + normal[1] * normal[1] * a, -normal[1]];
    (t1, t2)
}

// Diagnostic ray reproduction retains the original scalar entry point.
fn hemisphere_sample(normal: [f32; 3], local: [f32; 3]) -> [f32; 3] {
    let (tangent, bitangent) = hemisphere_axes(normal);
    hemisphere_from_local(normal, tangent, bitangent, local)
}

/// Decorrelate finite diffuse gathers without tying them to atlas layout.
/// Millimetre-scale quantization makes coincident chart-edge coordinates share
/// a phase despite their final floating-point construction rounding. Rotation
/// preserves the hemisphere, each polar sample and its solid-angle weight.
fn surface_gather_rotation(point: [f32; 3], pass: u8) -> (f32, f32) {
    let mut state = ray_seed(0, pass);
    for coordinate in point {
        let bits = (coordinate * 1024.0).round().to_bits();
        let canonical = if bits.trailing_zeros() >= 31 { 0 } else { bits };
        state = (state ^ u64::from(canonical)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    (std::f32::consts::TAU * next_unit(&mut state)).sin_cos()
}

fn gather_direction(
    normal: [f32; 3],
    axes: ([f32; 3], [f32; 3]),
    local: [f32; 3],
    rotation: (f32, f32),
) -> [f32; 3] {
    let (sin, cos) = rotation;
    #[expect(
        clippy::suboptimal_flops,
        reason = "Preserve the existing rounding of the two terms in the tangent-space rotation."
    )]
    let rotated = [
        local[0] * cos - local[1] * sin,
        local[0] * sin + local[1] * cos,
        local[2],
    ];
    hemisphere_from_local(normal, axes.0, axes.1, rotated)
}

/// Cosine-weighted polar strata with a radical-inverse azimuth avoid clustered
/// finite gathers. World-space rotation still decorrelates neighbouring
/// receivers; inverse-PDF weights preserve the physical angular integral.
fn hemisphere_sequence(count: usize, pass: u8) -> Vec<[f32; 3]> {
    let sample_count = u16::try_from(count).unwrap_or(u16::MAX);
    let mut state = ray_seed(0, pass);
    let phase = next_unit(&mut state);
    (0..sample_count)
        .map(|index| {
            let azimuth = (f32::from(index.reverse_bits()) / 65_536.0 + phase).fract();
            let polar = (f32::from(index) + 0.5) / f32::from(sample_count);
            hemisphere_local(azimuth, polar.sqrt())
        })
        .collect()
}

#[expect(
    clippy::suboptimal_flops,
    reason = "Round the squared cosine before deriving the original sample radius."
)]
fn hemisphere_local(u1: f32, u2: f32) -> [f32; 3] {
    let phi = 2.0 * std::f32::consts::PI * u1;
    let cos_theta = u2.clamp(0.0, 1.0);
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    let (sin_phi, cos_phi) = phi.sin_cos();
    let x = sin_theta * cos_phi;
    let y = sin_theta * sin_phi;
    [x, y, cos_theta]
}

#[expect(
    clippy::suboptimal_flops,
    reason = "Keep the existing order and separate rounding of the tangential and normal terms."
)]
fn hemisphere_from_local(
    normal: [f32; 3],
    t1: [f32; 3],
    t2: [f32; 3],
    local: [f32; 3],
) -> [f32; 3] {
    let [x, y, cos_theta] = local;
    [
        t1[0] * x + t2[0] * y + normal[0] * cos_theta,
        t1[1] * x + t2[1] * y + normal[1] * cos_theta,
        t1[2] * x + t2[2] * y + normal[2] * cos_theta,
    ]
}
/// Builds one BVH node over `order[start..end]` and returns its index.
fn build_node(
    triangles: &[TransportTriangle],
    centroids: &[[f32; 3]],
    order: &mut [u32],
    nodes: &mut Vec<BvhNode>,
    start: usize,
    end: usize,
    depth: u32,
) -> u32 {
    let node_index = u32::try_from(nodes.len()).unwrap_or(u32::MAX);
    nodes.push(BvhNode {
        min: [0.0; 3],
        max: [0.0; 3],
        first: u32::try_from(start).unwrap_or(0),
        count: 0,
        right: 0,
    });
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut centroid_min = [f32::INFINITY; 3];
    let mut centroid_max = [f32::NEG_INFINITY; 3];
    for entry in start..end {
        let Some(index) = order.get(entry).copied() else {
            continue;
        };
        let Some(triangle) = triangles.get(usize::try_from(index).unwrap_or(usize::MAX)) else {
            continue;
        };
        for point in [triangle.p0, triangle.p1, triangle.p2] {
            for ((low, high), value) in min.iter_mut().zip(&mut max).zip(point) {
                *low = low.min(value);
                *high = high.max(value);
            }
        }
        if let Some(centroid) = centroids.get(usize::try_from(index).unwrap_or(usize::MAX)) {
            for ((low, high), value) in centroid_min.iter_mut().zip(&mut centroid_max).zip(centroid)
            {
                *low = low.min(*value);
                *high = high.max(*value);
            }
        }
    }
    if let Some(node) = nodes.get_mut(usize::try_from(node_index).unwrap_or(usize::MAX)) {
        node.min = min;
        node.max = max;
    }
    let count = end.saturating_sub(start);
    if count <= BVH_LEAF_TRIANGLES || depth >= BVH_MAX_DEPTH {
        if let Some(node) = nodes.get_mut(usize::try_from(node_index).unwrap_or(usize::MAX)) {
            node.count = u32::try_from(count).unwrap_or(u32::MAX);
        }
        return node_index;
    }
    let extent = sub(centroid_max, centroid_min);
    let axis = if extent[0] >= extent[1] && extent[0] >= extent[2] {
        0
    } else if extent[1] >= extent[2] {
        1
    } else {
        2
    };
    let mid = start.saturating_add(count / 2);
    if let Some(slice) = order.get_mut(start..end) {
        let _select_nth_unstable_by_status =
            slice.select_nth_unstable_by(mid.saturating_sub(start), |a, b| {
                let ca = centroids
                    .get(usize::try_from(*a).unwrap_or(usize::MAX))
                    .and_then(|value| value.get(axis))
                    .copied()
                    .unwrap_or(0.0);
                let cb = centroids
                    .get(usize::try_from(*b).unwrap_or(usize::MAX))
                    .and_then(|value| value.get(axis))
                    .copied()
                    .unwrap_or(0.0);
                ca.partial_cmp(&cb).unwrap_or(std::cmp::Ordering::Equal)
            });
    }
    let left = build_node(
        triangles,
        centroids,
        order,
        nodes,
        start,
        mid,
        depth.saturating_add(1),
    );
    let right = build_node(
        triangles,
        centroids,
        order,
        nodes,
        mid,
        end,
        depth.saturating_add(1),
    );
    if let Some(node) = nodes.get_mut(usize::try_from(node_index).unwrap_or(usize::MAX)) {
        node.first = left;
        node.right = right;
        node.count = 0;
    }
    node_index
}

/// The entry distance of the ray into the node's box, when it hits within
/// `max_t`.
fn slab_entry(node: &BvhNode, origin: [f32; 3], inverse: [f32; 3], max_t: f32) -> Option<f32> {
    slab_entry_rounded(node, origin, inverse, max_t, false, [false; 3])
}

/// Tight SAH bounds must round traversal intervals outward: subtraction,
/// reciprocal and multiplication each round in f32. Four machine epsilons
/// cover both endpoint errors and padding rounding. Exactly parallel axes
/// constrain only origin containment, never the distance interval. Triangle
/// acceptance and world geometry are unchanged.
fn ray_slab_entry(
    node: &BvhNode,
    origin: [f32; 3],
    inverse: [f32; 3],
    max_t: f32,
    parallel: [bool; 3],
) -> Option<f32> {
    slab_entry_rounded(node, origin, inverse, max_t, true, parallel)
}

#[expect(
    clippy::suboptimal_flops,
    reason = "Conservative slab padding retains the existing separately rounded extent and endpoint."
)]
fn slab_entry_rounded(
    node: &BvhNode,
    origin: [f32; 3],
    inverse: [f32; 3],
    max_t: f32,
    outward: bool,
    parallel: [bool; 3],
) -> Option<f32> {
    let mut t_min = 0.0_f32;
    let mut t_max = if outward && max_t.is_finite() {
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
        if outward && far.is_finite() {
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

/// Squared distance from a point to an axis-aligned box (zero inside it).
#[expect(
    clippy::suboptimal_flops,
    reason = "Keep squared offsets and their ordered sum separately rounded for the radius test."
)]
fn point_box_distance_squared(point: [f32; 3], min: [f32; 3], max: [f32; 3]) -> f32 {
    let mut sum = 0.0_f32;
    for axis in 0..3 {
        let Some(value) = point.get(axis) else {
            return f32::INFINITY;
        };
        let (Some(lower), Some(upper)) = (min.get(axis), max.get(axis)) else {
            return f32::INFINITY;
        };
        let delta = if value < lower {
            lower - value
        } else if value > upper {
            value - upper
        } else {
            0.0
        };
        sum += delta * delta;
    }
    sum
}

/// The precise finite input shared by the CPU shadow ray and hardware candidates.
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
    fn node_entry<const CONSERVATIVE: bool>(
        &self,
        node: &BvhNode,
        origin: [f32; 3],
        inverse: [f32; 3],
        limit: f32,
    ) -> Option<f32> {
        if CONSERVATIVE {
            ray_slab_entry(node, origin, inverse, limit, self.parallel)
        } else {
            slab_entry(node, origin, inverse, limit)
        }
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

// Closest-point regions (Ericson, Real-Time Collision Detection §5.1.5).
// Share the region math without changing the existing f32 evaluation order.
macro_rules! closest_triangle_distance {
    ($point:ident, $p0:ident, $p1:ident, $p2:ident, $sub:ident, $add:ident, $scale:ident, $dot:ident) => {{
        let length = |v| $dot(v, v).sqrt();
        let ab = $sub($p1, $p0);
        let ac = $sub($p2, $p0);
        let ap = $sub($point, $p0);
        let d1 = $dot(ab, ap);
        let d2 = $dot(ac, ap);
        if d1 <= 0.0 && d2 <= 0.0 {
            return length(ap);
        }
        let bp = $sub($point, $p1);
        let d3 = $dot(ab, bp);
        let d4 = $dot(ac, bp);
        if d3 >= 0.0 && d4 <= d3 {
            return length(bp);
        }
        let vc = d1.mul_add(d4, -(d3 * d2));
        if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
            let denominator = d1 - d3;
            let v = if denominator.abs() > 1.0e-12 {
                d1 / denominator
            } else {
                0.0
            };
            return length($sub($point, $add($p0, $scale(ab, v))));
        }
        let cp = $sub($point, $p2);
        let d5 = $dot(ab, cp);
        let d6 = $dot(ac, cp);
        if d6 >= 0.0 && d5 <= d6 {
            return length(cp);
        }
        let vb = d5.mul_add(d2, -(d1 * d6));
        if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
            let denominator = d2 - d6;
            let w = if denominator.abs() > 1.0e-12 {
                d2 / denominator
            } else {
                0.0
            };
            return length($sub($point, $add($p0, $scale(ac, w))));
        }
        let va = d3.mul_add(d6, -(d5 * d4));
        if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
            let denominator = (d4 - d3) + (d5 - d6);
            let w = if denominator.abs() > 1.0e-12 {
                (d4 - d3) / denominator
            } else {
                0.0
            };
            return length($sub($point, $add($p1, $scale($sub($p2, $p1), w))));
        }
        let denominator = va + vb + vc;
        if denominator.abs() <= 1.0e-12 {
            return length(ap);
        }
        let v = vb / denominator;
        let w = vc / denominator;
        let closest = $add($p0, $add($scale(ab, v), $scale(ac, w)));
        length($sub($point, closest))
    }};
}

fn point_triangle_distance(point: [f32; 3], triangle: &TransportTriangle) -> f32 {
    let [p0, p1, p2] = [triangle.p0, triangle.p1, triangle.p2];
    closest_triangle_distance!(point, p0, p1, p2, sub, add, scale, dot)
}

// Denoising taps must be within a few ULPs of the surface. On long, thin
// triangles the closest-point dot products can cancel in f32 and miss it.
fn point_triangle_distance_precise(point: [f32; 3], triangle: &TransportTriangle) -> f64 {
    let point64 = point.map(f64::from);
    let [p0, p1, p2] = [triangle.p0, triangle.p1, triangle.p2].map(|vertex| vertex.map(f64::from));
    let subtract = |[ax, ay, az]: [f64; 3], [bx, by, bz]: [f64; 3]| [ax - bx, ay - by, az - bz];
    let sum = |[ax, ay, az]: [f64; 3], [bx, by, bz]: [f64; 3]| [ax + bx, ay + by, az + bz];
    let multiply = |[x, y, z]: [f64; 3], factor: f64| [x * factor, y * factor, z * factor];
    let product =
        |[ax, ay, az]: [f64; 3], [bx, by, bz]: [f64; 3]| az.mul_add(bz, ay.mul_add(by, ax * bx));
    closest_triangle_distance!(point64, p0, p1, p2, subtract, sum, multiply, product)
}

/// The patch's outward normal, the same winding rule the historical face bake
/// used (`u = p0 -> p1`, `v = p0 -> p3`).
#[must_use]
pub fn patch_normal(patch: &LightmapPatch) -> [f32; 3] {
    let cross = cross3(patch.u_axis, patch.v_axis);
    let len = length(cross);
    if len.is_finite() && len > 1.0e-9 {
        scale(cross, 1.0 / len)
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// Local coordinate of texel `index` along one axis of `count` texels,
/// spanning the patch inclusively exactly like the historical fill.
#[must_use]
pub fn texel_axis(index: usize, count: usize) -> f32 {
    let sample_count = u16::try_from(count).unwrap_or(u16::MAX);
    if sample_count <= 1 {
        return 0.5;
    }
    let sample_index = f32::from(u16::try_from(index).unwrap_or(u16::MAX));
    let last = f32::from(sample_count.saturating_sub(1));
    (sample_index / last).clamp(0.0, 1.0)
}

/// Runs `task` over `0..count` on up to `workers` scoped threads, preserving
/// index order in the returned vector.
///
/// Every index is written by exactly one thread into its own slot, so the
/// result is bit-identical to a serial run. `task` must be pure.
fn parallel_map<T: Send>(
    count: usize,
    workers: usize,
    cancel: Option<&AtomicBool>,
    task: impl Fn(usize) -> T + Sync,
) -> Result<Vec<T>, LightmapFailure> {
    parallel_map_init(count, workers, cancel, || (), |_scratch, index| task(index))
}

/// Worker-local bounded scratch survives jobs, never receiver or scene changes.
/// The initializer also runs once in the deterministic serial reference path.
fn parallel_map_init<T: Send, S>(
    count: usize,
    workers: usize,
    cancel: Option<&AtomicBool>,
    init: impl Fn() -> S + Sync,
    task: impl Fn(&mut S, usize) -> T + Sync,
) -> Result<Vec<T>, LightmapFailure> {
    let work = crate::engine::progress::Work::current(count);
    if workers <= 1 || count <= 1 {
        let mut out = Vec::with_capacity(count);
        let mut scratch = init();
        for index in 0..count {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(LightmapFailure::FillSize);
            }
            out.push(task(&mut scratch, index));
            if index.saturating_add(1).is_multiple_of(64) {
                work.advance(64);
            }
        }
        work.advance(count % 64);
        work.finish();
        return Ok(out);
    }
    let profile = std::env::var_os("PLACES_SOLVER_PROFILE").is_some();
    let bounded_workers = workers.min(MAX_TRANSPORT_WORKERS).min(count);
    // Large, contiguous jobs balance heterogeneous scenes without scattering
    // every worker's reads across the receiver array. Keep optional slots per
    // batch, rather than per texel: millions of large accumulator copies and
    // Option tags were otherwise retained during result assembly.
    let batch = transport_batch(count, bounded_workers);
    let jobs = count.div_ceil(batch);
    let job_workers = bounded_workers.min(jobs);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut slots: Vec<Option<Vec<T>>> = (0..jobs).map(|_| None).collect();
    let mut failed = false;
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for worker in 0..job_workers {
            let worker_task = &task;
            let worker_init = &init;
            let next_job = &next;
            let worker_progress = &work;
            let handle = std::thread::Builder::new()
                .name(format!("transport-solve-{worker}"))
                .spawn_scoped(scope, move || {
                    let started = std::time::Instant::now();
                    let mut scratch = worker_init();
                    let mut completed = Vec::new();
                    loop {
                        let job = next_job.fetch_add(1, Ordering::Relaxed);
                        if job >= jobs || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                            break;
                        }
                        let start = job.saturating_mul(batch);
                        let end = start.saturating_add(batch).min(count);
                        let mut values = Vec::with_capacity(end.saturating_sub(start));
                        for index in start..end {
                            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                                break;
                            }
                            values.push(worker_task(&mut scratch, index));
                            if values.len().is_multiple_of(64) {
                                worker_progress.advance(64);
                            }
                        }
                        worker_progress.advance(values.len() % 64);
                        completed.push((job, values));
                    }
                    (completed, started.elapsed())
                });
            let Ok(worker_handle) = handle else {
                failed = true;
                break;
            };
            handles.push(worker_handle);
        }
        for handle in handles {
            match handle.join() {
                Ok((completed, elapsed)) => {
                    if profile {
                        report_worker(count, batch, &completed, elapsed);
                    }
                    for (job, values) in completed {
                        if let Some(slot) = slots.get_mut(job) {
                            *slot = Some(values);
                        } else {
                            failed = true;
                        }
                    }
                }
                Err(_) => {
                    failed = true;
                }
            }
        }
    });
    if failed {
        return Err(LightmapFailure::Worker);
    }
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Err(LightmapFailure::FillSize);
    }
    let out = collect_batches(slots, count, batch)?;
    work.finish();
    Ok(out)
}

fn report_worker<T>(
    count: usize,
    batch: usize,
    completed: &[(usize, Vec<T>)],
    elapsed: std::time::Duration,
) {
    let outputs = completed
        .iter()
        .fold(0_usize, |sum, (_, values)| sum.saturating_add(values.len()));
    crate::engine::logging::info(format_args!(
        "[transport-worker] count={count} batch={batch} jobs={} outputs={outputs} active_wall_ms={:.3}",
        completed.len(),
        elapsed.as_secs_f64() * 1_000.0_f64
    ));
}

/// The optional profiler accepts a bounded batch size for explicit scheduling
/// experiments. Ordinary compilation keeps the established contiguous jobs.
fn transport_batch(count: usize, workers: usize) -> usize {
    let default = count.div_ceil(workers.saturating_mul(8)).clamp(32, 2048);
    std::env::var("PLACES_SOLVER_PROFILE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|batch| (32..=2048).contains(batch))
        .unwrap_or(default)
}

fn collect_batches<T>(
    slots: Vec<Option<Vec<T>>>,
    count: usize,
    batch: usize,
) -> Result<Vec<T>, LightmapFailure> {
    let mut out = Vec::with_capacity(count);
    for (job, slot) in slots.into_iter().enumerate() {
        let Some(mut values) = slot else {
            return Err(LightmapFailure::Worker);
        };
        let start = job.saturating_mul(batch);
        let expected = start.saturating_add(batch).min(count).saturating_sub(start);
        if values.len() != expected {
            return Err(LightmapFailure::Worker);
        }
        out.append(&mut values);
    }
    Ok(out)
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

mod batch;
mod coverage;
pub mod diagnostics;
mod filter;

#[cfg(test)]
#[path = "../tests/transport_solver.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/transport_probes.rs"]
mod probe_tests;

#[cfg(test)]
#[path = "../tests/transport_emission.rs"]
mod emission_tests;
