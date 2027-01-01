//! Binned surface-area hierarchy for the profiled ray-query hot path.
//! The original tree is retained for point queries and nearest-hit tie identity.
use super::{BVH_LEAF_TRIANGLES, BVH_MAX_DEPTH, BvhNode, TransportTriangle};

const BINS: usize = 16;

#[derive(Clone, Copy)]
struct Bounds {
    min: [f32; 3],
    max: [f32; 3],
}

impl Bounds {
    const EMPTY: Self = Self {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    const fn include(self, other: Self) -> Self {
        Self {
            min: [
                self.min[0].min(other.min[0]),
                self.min[1].min(other.min[1]),
                self.min[2].min(other.min[2]),
            ],
            max: [
                self.max[0].max(other.max[0]),
                self.max[1].max(other.max[1]),
                self.max[2].max(other.max[2]),
            ],
        }
    }

    #[allow(
        clippy::suboptimal_flops,
        reason = "Surface-area comparisons use the existing rounding of the three ordered pairwise products."
    )]
    fn area(self) -> f64 {
        let extent = |low, high| (f64::from(high) - f64::from(low)).max(0.0);
        let x = extent(self.min[0], self.max[0]);
        let y = extent(self.min[1], self.max[1]);
        let z = extent(self.min[2], self.max[2]);
        2.0 * (x * y + x * z + y * z)
    }
}

#[derive(Clone, Copy)]
struct Bin {
    bounds: Bounds,
    /// The validated scene contains fewer than `u32::MAX` triangles.
    count: u32,
}

impl Bin {
    const EMPTY: Self = Self {
        bounds: Bounds::EMPTY,
        count: 0,
    };
    const fn include(self, other: Self) -> Self {
        Self {
            bounds: self.bounds.include(other.bounds),
            count: self.count.saturating_add(other.count),
        }
    }
}

pub(super) fn build(
    triangles: &[TransportTriangle],
    centroids: &[[f32; 3]],
) -> Option<(Vec<BvhNode>, Vec<u32>)> {
    crate::engine::progress::check_cancelled().ok()?;
    let bounds: Vec<_> = triangles
        .iter()
        .map(|triangle| {
            [triangle.p0, triangle.p1, triangle.p2].into_iter().fold(
                Bounds::EMPTY,
                |bounds, point| {
                    bounds.include(Bounds {
                        min: point,
                        max: point,
                    })
                },
            )
        })
        .collect();
    // A fully transmissive sheet contributes neither coverage nor a bounce.
    // Keep the source indices so ties, alpha and emission retain their identity.
    let mut order: Vec<_> = triangles
        .iter()
        .enumerate()
        .filter(|(_, face)| !face.transmissive)
        .map(|(index, _)| u32::try_from(index).unwrap_or(u32::MAX))
        .collect();
    let count = order.len();
    let mut nodes = Vec::with_capacity(count.saturating_mul(2));
    if !order.is_empty() {
        let _root = build_node(&bounds, centroids, &mut order, &mut nodes, 0, count, 0)?;
    }
    Some((nodes, order))
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::as_conversions,
    reason = "The fixed bin count is 16; normalization is clamped to 0..=15 before truncation, with native NaN-to-zero saturation retaining a valid bin."
)]
fn bin(value: f32, minimum: f32, extent: f32) -> usize {
    ((value - minimum) / extent * BINS as f32).clamp(0.0, (BINS - 1) as f32) as usize
}

fn split(
    bounds: &[Bounds],
    centroids: &[[f32; 3]],
    order: &[u32],
    range: Bounds,
) -> Option<(usize, usize)> {
    let mut best = None;
    let mut best_cost = f64::INFINITY;
    for (axis, (low, high)) in range.min.into_iter().zip(range.max).enumerate() {
        let extent = high - low;
        if extent <= 0.0 || !extent.is_finite() {
            continue;
        }
        let mut bins = [Bin::EMPTY; BINS];
        #[allow(
            clippy::indexing_slicing,
            reason = "Order is a permutation of the validated triangle IDs, centroids match bounds, axis is below three and bin clamps to the fixed bin count."
        )]
        for index in order {
            let triangle_index = usize::try_from(*index).unwrap_or(usize::MAX);
            let slot = bin(centroids[triangle_index][axis], low, extent);
            bins[slot] = bins[slot].include(Bin {
                bounds: bounds[triangle_index],
                count: 1,
            });
        }
        let mut suffix = [Bin::EMPTY; BINS];
        let mut right = Bin::EMPTY;
        for (slot, bin) in suffix.iter_mut().zip(bins).rev() {
            right = right.include(bin);
            *slot = right;
        }
        let mut left = Bin::EMPTY;
        for (slot, (left_bin, right_bin)) in bins.iter().zip(suffix.iter().skip(1)).enumerate() {
            left = left.include(*left_bin);
            if left.count == 0 || right_bin.count == 0 {
                continue;
            }
            #[allow(
                clippy::suboptimal_flops,
                reason = "Separately rounded left and right costs preserve the winning split when costs tie."
            )]
            let cost = left.bounds.area() * f64::from(left.count)
                + right_bin.bounds.area() * f64::from(right_bin.count);
            if cost < best_cost {
                best = Some((axis, slot));
                best_cost = cost;
            }
        }
    }
    best
}

#[allow(
    clippy::indexing_slicing,
    reason = "Split selects an axis below three; order is a permutation of valid centroid IDs and left is below right, which starts at order.len()."
)]
fn partition(
    order: &mut [u32],
    centroids: &[[f32; 3]],
    range: Bounds,
    axis: usize,
    split: usize,
) -> usize {
    let low = range.min[axis];
    let extent = range.max[axis] - low;
    let mut left = 0usize;
    let mut right = order.len();
    while left < right {
        let index = usize::try_from(order[left]).unwrap_or(usize::MAX);
        if bin(centroids[index][axis], low, extent) <= split {
            left = left.saturating_add(1);
        } else {
            right = right.saturating_sub(1);
            order.swap(left, right);
        }
    }
    left
}

#[allow(
    clippy::indexing_slicing,
    reason = "Recursive split points are strictly inside the parent order range, and its permuted IDs stay valid in both geometry arrays."
)]
fn build_node(
    bounds: &[Bounds],
    centroids: &[[f32; 3]],
    order: &mut [u32],
    nodes: &mut Vec<BvhNode>,
    start: usize,
    end: usize,
    depth: u32,
) -> Option<u32> {
    // Poll sparse leaves and both sides of the most expensive partitions.
    if nodes.len().is_multiple_of(256) || end.saturating_sub(start) >= 4096 {
        crate::engine::progress::check_cancelled().ok()?;
    }
    let index = u32::try_from(nodes.len()).unwrap_or(u32::MAX);
    let mut geometry = Bounds::EMPTY;
    let mut centres = Bounds::EMPTY;
    for chunk in order[start..end].chunks(16_384) {
        if chunk.len() == 16_384 {
            crate::engine::progress::check_cancelled().ok()?;
        }
        for entry in chunk {
            let triangle_index = usize::try_from(*entry).unwrap_or(usize::MAX);
            geometry = geometry.include(bounds[triangle_index]);
            centres = centres.include(Bounds {
                min: centroids[triangle_index],
                max: centroids[triangle_index],
            });
        }
    }
    let count = end.saturating_sub(start);
    nodes.push(BvhNode {
        min: geometry.min,
        max: geometry.max,
        first: u32::try_from(start).unwrap_or(0),
        count: u32::try_from(count).unwrap_or(u32::MAX),
        right: 0,
    });
    if count <= BVH_LEAF_TRIANGLES || depth >= BVH_MAX_DEPTH {
        return Some(index);
    }
    let offset = split(bounds, centroids, &order[start..end], centres)
        .map_or(count / 2, |(axis, cut)| {
            partition(&mut order[start..end], centroids, centres, axis, cut)
        });
    if offset == 0 || offset >= count {
        return Some(index);
    }
    let mid = start.saturating_add(offset);
    let left = build_node(
        bounds,
        centroids,
        order,
        nodes,
        start,
        mid,
        depth.saturating_add(1),
    )?;
    let right = build_node(
        bounds,
        centroids,
        order,
        nodes,
        mid,
        end,
        depth.saturating_add(1),
    )?;
    if let Some(node) = nodes.get_mut(usize::try_from(index).unwrap_or(usize::MAX)) {
        node.first = left;
        node.right = right;
        node.count = 0;
    }
    Some(index)
}
