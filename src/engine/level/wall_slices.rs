//! Resolve local openings into solid wall slices for mesh and collision consumers.

use super::opening_shape::{facet_at, interpolate};
use super::{OpeningFacet, OpeningShape, WallDef, WallOpeningDef};

/// One solid slice in local wall space.
///
/// Mesh slices can retain an angled lower edge. Collision slices use flat
/// bounds. `start`/`end` are offsets along the wall's length axis; `bottom`/`top` are absolute Y.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallSlice {
    pub start: f32,
    pub end: f32,
    pub bottom: f32,
    pub top: f32,
    pub(crate) sloped_bottom: Option<[f32; 2]>,
}

impl WallSlice {
    #[must_use]
    pub(crate) fn bottom_at(self, at: f32) -> f32 {
        self.sloped_bottom.map_or(self.bottom, |edge| {
            interpolate([self.start, self.end], edge, at)
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum WallSliceDetail {
    Collision,
    Mesh,
}

/// Tolerance used when clamping and comparing wall opening geometry, in metres.
///
/// Also the exclusive-boundary tolerance for "is this point inside a wall
/// solid", used by the loader's buried-trim checks.
pub const WALL_SLICE_EPS: f32 = 1e-4;

/// Splits a wall into solid vertical slices, with the openings removed.
///
/// The returned slices are ordered by `start` and are suitable for building
/// geometry and collision. Openings that fall outside the wall or that do not
/// overlap the wall's vertical range are ignored defensively.
///
/// `ceiling_height` is the room's clear floor-to-ceiling height, matching the
/// historical signature; the room's own `floor_y` is not involved because the
/// wall's authored `y` is already absolute world space.
#[must_use]
pub fn wall_solid_slices(wall: &WallDef, ceiling_height: f32) -> Vec<WallSlice> {
    wall_solid_slices_profiled(wall, |_| ceiling_height, &[])
}

/// Splits a wall into solid vertical slices against a *varying* ceiling.
///
/// `clear_ceiling_at` returns the room's clear floor-to-ceiling height at a
/// distance along the wall's length axis, and `breaks` lists extra length
/// positions where that value is not linear (a gable ridge crossing a wall, for
/// example). Every returned slice therefore spans a length range over which the
/// ceiling is linear, which is what lets the emitter draw the wall's top edge as
/// a straight sloped line instead of a staircase. A slice's `top` is the
/// highest ceiling over its span, so collision boxes stay conservative; the
/// emitter clips each face against the exact local ceiling.
#[must_use]
pub fn wall_solid_slices_profiled(
    wall: &WallDef,
    clear_ceiling_at: impl Fn(f32) -> f32,
    breaks: &[f32],
) -> Vec<WallSlice> {
    wall_solid_slices_with_span_maximum(
        wall,
        clear_ceiling_at,
        breaks,
        |_, _| None,
        WallSliceDetail::Collision,
    )
}

pub(super) fn wall_top_at(wall: &WallDef, clear_ceiling_at: impl FnOnce() -> f32) -> f32 {
    wall.y + wall.height.unwrap_or_else(clear_ceiling_at)
}

pub(super) fn wall_slice_base(
    wall_y: f32,
    length: f32,
    breaks: &[f32],
    top_at: &impl Fn(f32) -> f32,
) -> f32 {
    [0.0, length]
        .into_iter()
        .chain(
            breaks.iter().copied().filter(|at| {
                at.is_finite() && *at > WALL_SLICE_EPS && *at < length - WALL_SLICE_EPS
            }),
        )
        .fold(wall_y, |low, at| low.min(top_at(at)))
}

struct ResolvedWallOpening {
    cut: WallSlice,
    facets: Vec<OpeningFacet>,
}

impl ResolvedWallOpening {
    fn top_edge(&self, start: f32, end: f32) -> [f32; 2] {
        facet_at(&self.facets, f32::midpoint(start, end)).map_or([self.cut.top; 2], |facet| {
            [start, end].map(|at| self.cut.top.min(self.cut.bottom + facet.height_at(at)))
        })
    }
}

/// Shared decomposition with an optional exact maximum from a span's roof owner.
pub(super) fn wall_solid_slices_with_span_maximum(
    wall: &WallDef,
    clear_ceiling_at: impl Fn(f32) -> f32,
    breaks: &[f32],
    span_maximum: impl Fn(f32, f32) -> Option<f32>,
    detail: WallSliceDetail,
) -> Vec<WallSlice> {
    let length = wall.length();
    if !length.is_finite() || length <= WALL_SLICE_EPS {
        return Vec::new();
    }

    // A rigid arch wall has no roof edge to follow. Inserting roof breakpoints
    // would only risk creating slivers where those points meet the jambs.
    let roof_breaks =
        if wall.height.is_some() && wall.openings.iter().any(|opening| opening.shape.is_arch()) {
            &[]
        } else {
            breaks
        };
    // Top of the wall at a length offset: an explicitly authored height is
    // constant, an omitted one follows the room's ceiling profile.
    let top_at = |offset| wall_top_at(wall, || clear_ceiling_at(offset));
    let base = wall_slice_base(wall.y, length, roof_breaks, &top_at);
    if !base.is_finite() {
        return Vec::new();
    }

    // Clamp every opening to the wall footprint and the ceiling over its own
    // span. Malformed entries (non-finite, zero-sized, out of range) are
    // ignored.
    let openings: Vec<_> = wall
        .openings
        .iter()
        .filter_map(|opening| {
            Some(ResolvedWallOpening {
                cut: clamp_wall_opening(opening, length, base, &top_at)?,
                facets: match detail {
                    WallSliceDetail::Collision => {
                        opening
                            .shape
                            .collision_bands(opening.offset, opening.width, opening.height)
                    }
                    WallSliceDetail::Mesh => {
                        opening
                            .shape
                            .facets(opening.offset, opening.width, opening.height)
                    }
                },
            })
        })
        .collect();

    // Split the wall's length at every opening boundary and profile break.
    let mut cuts: Vec<f32> = Vec::with_capacity(
        openings
            .len()
            .saturating_mul(2)
            .saturating_add(roof_breaks.len())
            .saturating_add(2),
    );
    cuts.push(0.0);
    cuts.push(length);
    for opening in &openings {
        let cut = opening.cut;
        cuts.push(cut.start);
        // Keep nearby roof breakpoints in place of arch cuts to avoid thin
        // columns below the wall face emitter's coincidence tolerance.
        cuts.extend(
            opening
                .facets
                .iter()
                .map(|facet| facet.span[1])
                .filter(|&at| at > cut.start && at < cut.end),
        );
        cuts.push(cut.end);
    }
    for at in roof_breaks {
        if at.is_finite() && *at > WALL_SLICE_EPS && *at < length - WALL_SLICE_EPS {
            cuts.push(*at);
        }
    }
    cuts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    cuts.dedup_by(|a, b| (*a - *b).abs() <= WALL_SLICE_EPS);

    // Emit the vertical complement of the openings covering each segment, so
    // neighbouring solid ranges stay merged.
    solid_wall_slices(&cuts, &openings, base, &top_at, &span_maximum)
}

/// Clamps an authored opening to its wall's footprint and local ceiling.
///
/// Malformed entries (non-finite, zero-sized, outside the wall or the ceiling)
/// are dropped; every surviving opening is returned with `start`/`end` inside
/// `[0, length]`. Rectangles retain the historical endpoint ceiling clamp;
/// arch bands are clipped against their own wall spans so a low spring point
/// cannot reduce the clearance at a higher roof ridge.
pub(super) fn clamp_wall_opening(
    opening: &WallOpeningDef,
    length: f32,
    base: f32,
    top_at: &impl Fn(f32) -> f32,
) -> Option<WallSlice> {
    if !opening.offset.is_finite()
        || !opening.width.is_finite()
        || !opening.height.is_finite()
        || !opening.sill.is_finite()
        || opening.width <= 0.0
        || opening.height <= 0.0
    {
        return None;
    }
    let start = opening.offset.clamp(0.0, length);
    let end = opening.end().clamp(0.0, length);
    if end <= start + WALL_SLICE_EPS {
        return None;
    }
    // For rectangular cuts the higher end bounds the entire opening. Consumers
    // sampling one point can further clip it to the wall top at that point.
    let local_ceiling = top_at(start).max(top_at(end));
    if !local_ceiling.is_finite() {
        return None;
    }
    let low = base.min(local_ceiling);
    let sill = opening.sill.max(0.0);
    let bottom = (base + sill).clamp(low, local_ceiling);
    let authored_top = base + sill + opening.height;
    let top = match opening.shape {
        OpeningShape::Rectangle => authored_top.clamp(low, local_ceiling),
        OpeningShape::Arch | OpeningShape::FloorArch => authored_top,
    };
    (top.is_finite() && top > bottom + WALL_SLICE_EPS).then_some(WallSlice {
        start,
        end,
        bottom,
        top,
        sloped_bottom: None,
    })
}

/// Emits one solid slice per vertical span left between `openings` over every
/// length segment between consecutive `cuts`.
///
/// `cuts` must be sorted; adjacent segments separated by an opening boundary
/// produce separate slices exactly as the historical implementation did.
fn solid_wall_slices(
    cuts: &[f32],
    openings: &[ResolvedWallOpening],
    base: f32,
    top_at: &impl Fn(f32) -> f32,
    span_maximum: &impl Fn(f32, f32) -> Option<f32>,
) -> Vec<WallSlice> {
    let mut slices = Vec::new();
    for bounds in cuts.windows(2) {
        let &[start, end] = bounds else {
            continue;
        };
        if end <= start + WALL_SLICE_EPS {
            continue;
        }
        // Engine spans evaluate exact endpoints against their midpoint roof
        // owner. Generic caller profiles have no owner identity: preserve their
        // interior extrapolation rather than borrowing a neighbour's endpoint.
        let supported_top = span_maximum(start, end);
        let segment_ceiling = supported_top.unwrap_or_else(|| {
            let first = top_at((end - start).mul_add(0.25, start));
            let last = top_at((end - start).mul_add(0.75, start));
            0.5_f32.mul_add((last - first).abs(), first.max(last))
        });
        if !segment_ceiling.is_finite() || segment_ceiling <= base + WALL_SLICE_EPS {
            continue;
        }
        let mut holes: Vec<(f32, [f32; 2])> = openings
            .iter()
            .filter(|opening| {
                opening.cut.start <= start + WALL_SLICE_EPS
                    && opening.cut.end + WALL_SLICE_EPS >= end
            })
            .map(|opening| (opening.cut.bottom, opening.top_edge(start, end)))
            .collect();
        holes.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

        let mut bottom_edge = [base; 2];
        for (hole_bottom, hole_top) in holes {
            // The opening may bridge rooms with different roofs. Its sill
            // cannot add solid wall above this span's actual ceiling.
            let sill = supported_top.map_or(hole_bottom, |top| top.min(hole_bottom));
            let lowest = bottom_edge[0].min(bottom_edge[1]);
            if sill > lowest + WALL_SLICE_EPS {
                slices.push(wall_slice_with_edge(start, end, bottom_edge, sill));
            }
            bottom_edge[0] = bottom_edge[0].max(hole_top[0]);
            bottom_edge[1] = bottom_edge[1].max(hole_top[1]);
        }
        if segment_ceiling > bottom_edge[0].min(bottom_edge[1]) + WALL_SLICE_EPS {
            slices.push(wall_slice_with_edge(
                start,
                end,
                bottom_edge,
                segment_ceiling,
            ));
        }
    }
    slices
}

fn wall_slice_with_edge(start: f32, end: f32, bottom: [f32; 2], top: f32) -> WallSlice {
    WallSlice {
        start,
        end,
        bottom: bottom[0].min(bottom[1]),
        top,
        sloped_bottom: ((bottom[0] - bottom[1]).abs() > WALL_SLICE_EPS).then_some(bottom),
    }
}
