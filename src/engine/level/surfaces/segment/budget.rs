//! Count directed runs and their potential cuts before geometry allocation.
use super::super::WallCutRange;
use crate::engine::level::{
    LevelSurfaces, MAX_LEVEL_VERTICES, WallAxis, WallSegmentDef, wall_segments,
};
use crate::engine::spatial::Aabb;

const LIMIT: u64 = MAX_LEVEL_VERTICES / 6;

impl LevelSurfaces<'_> {
    /// Keep the existing axis-only budget untouched. Index just the new
    /// cutters and query them from both kinds of wall, charging each pair once.
    pub(in crate::engine::level) fn segment_mesh_quads(&self, segments: &[WallSegmentDef]) -> u64 {
        if segments.is_empty() {
            return 0;
        }
        let mut quads = 0_u64;
        let mut cuts = Vec::new();
        for segment in segments {
            let Some(frame) = segment.frame() else {
                return u64::MAX;
            };
            for slice in self.segment_slices(segment) {
                let mut bands = 0_u64;
                slice.roof_bands(frame, |_, _, _| bands = bands.saturating_add(1));
                // Both sides, ends and caps plus a floor and ceiling
                // partition (three strips and four junctions per band).
                let long = u64::from(wall_segments(slice.end - slice.start));
                quads = quads
                    .saturating_add(long.saturating_mul(2))
                    .saturating_add(bands.saturating_mul(4 + 14))
                    .saturating_add(2);
                if quads > LIMIT {
                    return quads;
                }
                let mut bounds = Aabb::EMPTY;
                for point in slice.corners(frame) {
                    bounds.expand([point.x, slice.bottom, point.y]);
                    bounds.expand([point.x, slice.top, point.y]);
                }
                cuts.push(bounds);
            }
        }
        let mut tree = Vec::new();
        WallCutRange::partition(&mut cuts, 0, &mut tree);
        for (index, bounds) in cuts.iter().enumerate() {
            quads = intersections(&tree, &cuts, *bounds, index.saturating_add(1), quads);
            if quads > LIMIT {
                return quads;
            }
        }
        for wall in self.walls {
            let (x, z) = wall.min_corner();
            for slice in self.wall_mesh_slices(wall) {
                let (x0, x1, z0, z1) = match wall.axis() {
                    WallAxis::X => (x + slice.start, x + slice.end, z, z + wall.thickness()),
                    WallAxis::Z => (x, x + wall.thickness(), z + slice.start, z + slice.end),
                };
                let bounds = Aabb {
                    min: [x0, slice.bottom, z0],
                    max: [x1, slice.top, z1],
                };
                quads = intersections(&tree, &cuts, bounds, 0, quads);
                if quads > LIMIT {
                    return quads;
                }
            }
        }
        quads
    }
}

fn intersections(
    tree: &[WallCutRange],
    spans: &[Aabb],
    receiver: Aabb,
    first: usize,
    mut quads: u64,
) -> u64 {
    let overlaps = |other: &Aabb| {
        receiver
            .min
            .into_iter()
            .zip(receiver.max)
            .zip(other.min.into_iter().zip(other.max))
            .all(|((low, high), (start, end))| low <= end && start <= high)
    };
    let mut cursor = 0;
    while let Some(range) = tree.get(cursor) {
        if range.spans.end <= first || !overlaps(&range.bounds) {
            cursor = range.next;
            continue;
        }
        cursor = cursor.saturating_add(1);
        if cursor == range.next {
            let window = first.max(range.spans.start)..range.spans.end;
            for span in spans.get(window).unwrap_or_default() {
                if overlaps(span) {
                    // Oblique intersections can split all six faces on
                    // both solids, plus both horizontal grid receivers.
                    quads = quads.saturating_add(14);
                    if quads > LIMIT {
                        return quads;
                    }
                }
            }
        }
    }
    quads
}
