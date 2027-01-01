//! A uniform X/Z grid over the level's collision boxes.
//!
//! The controller, the entity routes, interaction targeting and the floating
//! labels all ask questions of the same set: "which solid boxes are near this
//! disc / point / ray?". Answering them by walking the whole `Vec<WallAabb>` is
//! fine for the shipped demo (a few hundred boxes) and becomes the dominant
//! per-frame cost on a dense level: a 20 000-box world scanned by a 12-substep
//! movement pass is a quarter of a million rectangle tests per frame before
//! support, headroom, aiming and labels are even considered.
//!
//! This index is the bounded replacement. It is built once per level load (or
//! reset) and never allocates while a query runs. Every query returns a
//! **superset** of the boxes the linear scan would consider; the existing exact
//! predicates in [`crate::engine::collision`] and [`crate::engine::interact`] still decide the
//! answer, so behaviour is identical to the linear path by construction and not
//! merely by sampling. A stamp array suppresses the duplicates a multi-cell box
//! would otherwise contribute, so a query sees each box at most once per call —
//! the same thing the linear scan sees.
//!
//! The grid deliberately mirrors [`crate::engine::spatial`]'s coarse philosophy: no
//! hierarchy, no Y subdivision, no occlusion structures, nothing a query does
//! not read. Boxes are inserted into every cell their footprint touches, and
//! the cell size is derived from the box count and the world extent so the
//! average occupancy stays near one box per cell.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use glam::Vec3;

use super::WallAabb;

/// Smallest cell edge, in metres.
///
/// A player-sized query reaches roughly a metre, so a cell smaller than this
/// buys nothing but more empty cells to visit.
const MIN_CELL_M: f32 = 4.0;
/// Largest cell edge, in metres.
///
/// Caps the boxes one query can touch on a sparse world: with the public caps
/// (20 000 walls) and this cell edge, a point query examines the boxes of one
/// 64 m column, and a 4 m ray at most a few dozen.
const MAX_CELL_M: f32 = 64.0;
/// Largest cell count the builder accepts, in cells.
///
/// `1 << 20` cells is 4 MiB of cell offsets. A level that would exceed it gets
/// a proportionally larger cell instead of a proportionally larger allocation.
const MAX_CELLS: u64 = 1 << 20;
/// Long diagonals can cover the entire grid in plan bounds. Bound the sparse
/// references independently of the number of cells (64 MiB of u32 indices).
const MAX_REFERENCES: u64 = 1 << 24;
/// Longest ray traversal the builder is willing to sample, in steps.
///
/// Past this the sawtooth would no longer be a superset, so the query falls
/// back to visiting every box, which is always correct.
const MAX_RAY_SAMPLES: f32 = 1_000_000.0;

struct CellLists {
    /// `cells + 1` offsets into [`Self::items`].
    starts: Vec<u32>,
    /// Box indices, cell-major.
    items: Vec<u32>,
}

/// A box index and the cell lists it belongs to, in compressed sparse row form.
pub struct CollisionIndex {
    cell_m: f32,
    origin_x: f32,
    origin_z: f32,
    cells_x: u32,
    cells_z: u32,
    lists: Option<Arc<CellLists>>,
    /// One stamp per box, so a query can visit each box once.
    stamps: Vec<Cell<u32>>,
    /// The current query stamp; bumped at the start of every traversal.
    stamp: Cell<u32>,
    /// Reused candidate buffer, so a traversal visits boxes in ascending index
    /// order exactly like the linear scan and allocates nothing per query.
    scratch: RefCell<Vec<u32>>,
    boxes: usize,
}

impl CollisionIndex {
    /// An index that visits every box of every query.
    ///
    /// This is the linear path with the same interface: it is what an empty
    /// level and a level whose boxes are all malformed use, so a query can
    /// always be written once.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            cell_m: MIN_CELL_M,
            origin_x: 0.0,
            origin_z: 0.0,
            cells_x: 0,
            cells_z: 0,
            lists: None,
            stamps: Vec::new(),
            stamp: Cell::new(0),
            scratch: RefCell::new(Vec::new()),
            boxes: 0,
        }
    }

    /// Builds the index over `boxes`.
    #[must_use]
    pub fn build(boxes: &[WallAabb]) -> Self {
        let _work = crate::engine::perf::workload::span("collision_index", boxes.len());
        if boxes.is_empty() {
            return Self::empty();
        }
        let Some((min_x, max_x, min_z, max_z)) = finite_extent(boxes) else {
            // Every box was malformed; keep the linear behaviour rather than
            // pretending to index.
            return Self::empty();
        };
        let span_x = (max_x - min_x).max(0.0);
        let span_z = (max_z - min_z).max(0.0);
        #[expect(
            clippy::as_conversions,
            clippy::cast_precision_loss,
            reason = "Collision count only selects a clamped cell-size heuristic; rounding cannot affect query correctness."
        )]
        let count = boxes.len() as f32;
        let target = count.sqrt().max(1.0);
        let mut cell_m = (span_x.max(span_z) / target).clamp(MIN_CELL_M, MAX_CELL_M);
        let grid = loop {
            let (cells_x, cells_z) = cell_counts(span_x, span_z, cell_m);
            let candidate = GridSpec {
                cell_m,
                cells_x,
                cells_z,
                origin_x: min_x,
                origin_z: min_z,
            };
            if u64::from(cells_x).saturating_mul(u64::from(cells_z)) <= MAX_CELLS
                && candidate.fits_references(boxes)
            {
                break candidate;
            }
            if cells_x == 1 && cells_z == 1 {
                return Self::empty();
            }
            cell_m *= 2.0;
        };
        let cells_x = grid.cells_x;
        let cells_z = grid.cells_z;

        let slots = cell_count(cells_x, cells_z);
        let mut counts = vec![0_u32; slots];
        let mut ranges: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(boxes.len());
        for wall in boxes {
            let range = grid.range(wall.min_x, wall.max_x, wall.min_z, wall.max_z);
            for z in range.1..=range.3 {
                for x in range.0..=range.2 {
                    if let Some(slot) = counts.get_mut(cell_slot(x, z, cells_x)) {
                        *slot = slot.saturating_add(1);
                    }
                }
            }
            ranges.push(range);
        }

        let mut starts = Vec::with_capacity(slots.saturating_add(1));
        let mut running = 0_u32;
        starts.push(0);
        for cell_count in &counts {
            running = running.saturating_add(*cell_count);
            starts.push(running);
        }
        let mut cursors: Vec<u32> = starts.iter().take(slots).copied().collect();
        let mut items = vec![u32::MAX; usize::try_from(running).unwrap_or(usize::MAX)];
        for (box_index, range) in ranges.iter().enumerate() {
            let packed_box_index = u32::try_from(box_index).unwrap_or(u32::MAX);
            for z in range.1..=range.3 {
                for x in range.0..=range.2 {
                    let slot = cell_slot(x, z, cells_x);
                    let Some(cursor) = cursors.get_mut(slot) else {
                        continue;
                    };
                    let position = usize::try_from(*cursor).unwrap_or(usize::MAX);
                    if let Some(item) = items.get_mut(position) {
                        *item = packed_box_index;
                    }
                    *cursor = cursor.saturating_add(1);
                }
            }
        }
        let boxes_len = boxes.len();
        Self {
            cell_m,
            origin_x: min_x,
            origin_z: min_z,
            cells_x,
            cells_z,
            lists: (!items.is_empty()).then(|| Arc::new(CellLists { starts, items })),
            stamps: (0..boxes_len).map(|_| Cell::new(0)).collect(),
            stamp: Cell::new(0),
            scratch: RefCell::new(Vec::new()),
            boxes: boxes_len,
        }
    }

    /// Retains the exact immutable cell layout for a separate observation.
    /// Each reader gets its own traversal stamps and scratch.
    pub(crate) fn fork(&self) -> Self {
        Self {
            cell_m: self.cell_m,
            origin_x: self.origin_x,
            origin_z: self.origin_z,
            cells_x: self.cells_x,
            cells_z: self.cells_z,
            lists: self.lists.clone(),
            stamps: (0..self.boxes).map(|_| Cell::new(0)).collect(),
            stamp: Cell::new(0),
            scratch: RefCell::new(Vec::new()),
            boxes: self.boxes,
        }
    }

    /// The grid's fixed parameters, as a range-query helper.
    const fn grid(&self) -> GridSpec {
        GridSpec {
            cell_m: self.cell_m,
            cells_x: self.cells_x,
            cells_z: self.cells_z,
            origin_x: self.origin_x,
            origin_z: self.origin_z,
        }
    }

    /// True when the index carries no boxes; every query visits nothing.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.lists.is_none()
    }

    /// Boxes indexed.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.boxes
    }

    /// Cell edge in metres.
    #[must_use]
    pub const fn cell_metres(&self) -> f32 {
        self.cell_m
    }

    /// Cell counts for diagnostics.
    #[must_use]
    pub const fn cells(&self) -> (u32, u32) {
        (self.cells_x, self.cells_z)
    }

    /// Visits every box whose footprint touches the disc `(x, z, radius)`.
    ///
    /// A box appears at most once per call. The set is a superset of the boxes
    /// [`WallAabb::overlaps_disc`] accepts.
    pub fn for_each_disc(
        &self,
        x: f32,
        z: f32,
        radius: f32,
        boxes: &[WallAabb],
        mut visit: impl FnMut(&WallAabb),
    ) {
        if self.is_empty() {
            for wall in boxes {
                visit(wall);
            }
            return;
        }
        if !x.is_finite() || !z.is_finite() || !radius.is_finite() {
            self.visit_all(boxes, &mut visit);
            return;
        }
        let r = radius.max(0.0);
        self.visit_cells(
            self.grid().range(x - r, x + r, z - r, z + r),
            boxes,
            &mut visit,
        );
    }

    /// Conservative candidate query for the entire sweep of a horizontal disc.
    /// No samples are skipped, including thin boxes and long displacements.
    pub fn for_each_swept_disc(
        &self,
        from: glam::Vec2,
        to: glam::Vec2,
        radius: f32,
        boxes: &[WallAabb],
        mut visit: impl FnMut(&WallAabb),
    ) {
        if self.is_empty() {
            for wall in boxes {
                visit(wall);
            }
            return;
        }
        if !from.is_finite() || !to.is_finite() || !radius.is_finite() {
            self.visit_all(boxes, &mut visit);
            return;
        }
        let nonnegative_radius = radius.max(0.0);
        self.visit_cells(
            self.grid().range(
                from.x.min(to.x) - nonnegative_radius,
                from.x.max(to.x) + nonnegative_radius,
                from.y.min(to.y) - nonnegative_radius,
                from.y.max(to.y) + nonnegative_radius,
            ),
            boxes,
            &mut visit,
        );
    }

    /// Visits every box whose footprint contains `(x, z)`.
    pub fn for_each_point(
        &self,
        x: f32,
        z: f32,
        boxes: &[WallAabb],
        mut visit: impl FnMut(&WallAabb),
    ) {
        if self.is_empty() {
            for wall in boxes {
                visit(wall);
            }
            return;
        }
        if !x.is_finite() || !z.is_finite() {
            self.visit_all(boxes, &mut visit);
            return;
        }
        let range = self.grid().range(x, x, z, z);
        self.visit_cells(range, boxes, &mut visit);
    }

    /// Visits every box whose footprint lies within one cell of the 2-D
    /// segment `origin + t * direction` for `t` in `0..=max_t`.
    ///
    /// Conservative by a one-cell margin, which is what keeps it a superset of
    /// the cells the segment truly crosses at cell corners. Boxes are visited
    /// in ascending index order, like the linear scan.
    // the ray and its inputs, one each
    pub fn for_each_ray(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_t: f32,
        boxes: &[WallAabb],
        mut visit: impl FnMut(&WallAabb),
    ) {
        if self.is_empty() {
            for wall in boxes {
                visit(wall);
            }
            return;
        }
        if !origin.is_finite() || !direction.is_finite() || !max_t.is_finite() || max_t <= 0.0 {
            self.visit_all(boxes, &mut visit);
            return;
        }
        let step = (self.cell_m * 0.5).max(0.25);
        let samples = (max_t / step).ceil();
        if !samples.is_finite() || samples > MAX_RAY_SAMPLES {
            self.visit_all(boxes, &mut visit);
            return;
        }
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "The finite integral ray sample count is checked against MAX_RAY_SAMPLES (1000000) and raised to at least one."
        )]
        let sample_count = samples.max(1.0) as u32;
        let stamp = self.begin_query();
        let grid = self.grid();
        // The scratch borrow is held across `visit`, so a visitor must not
        // issue another index query from inside the callback. Every caller in
        // this crate only inspects the box it is handed.
        let mut scratch = self.scratch.borrow_mut();
        scratch.clear();
        let mut previous_range = None;
        for index in 0..=sample_count {
            #[expect(
                clippy::as_conversions,
                clippy::cast_precision_loss,
                reason = "Both interpolation indices are bounded by MAX_RAY_SAMPLES (1000000), below f32's exact integer limit."
            )]
            let t = max_t * (index as f32 / sample_count as f32);
            let point_x = direction.x.mul_add(t, origin.x);
            let point_z = direction.z.mul_add(t, origin.z);
            let range = grid.range(point_x, point_x, point_z, point_z);
            // Consecutive samples often occupy the same cell. Their candidate
            // neighbourhood is identical; the first sample already stamped it.
            if previous_range == Some(range) {
                continue;
            }
            previous_range = Some(range);
            self.collect_cells(
                (
                    range.0.saturating_sub(1),
                    range.1.saturating_sub(1),
                    range
                        .2
                        .saturating_add(1)
                        .min(self.cells_x.saturating_sub(1)),
                    range
                        .3
                        .saturating_add(1)
                        .min(self.cells_z.saturating_sub(1)),
                ),
                stamp,
                &mut scratch,
            );
        }
        scratch.sort_unstable();
        for &box_index in scratch.iter() {
            if let Some(wall) = boxes.get(usize::try_from(box_index).unwrap_or(usize::MAX)) {
                visit(wall);
            }
        }
    }

    /// Visits every indexed box once, in ascending index order.
    fn visit_all(&self, boxes: &[WallAabb], visit: &mut impl FnMut(&WallAabb)) {
        let stamp = self.begin_query();
        for (index, wall) in boxes.iter().enumerate() {
            if self.claim(index, stamp) {
                visit(wall);
            }
        }
    }

    /// Visits every box in the cell rectangle `(x0, z0)..=(x1, z1)`, in
    /// ascending box-index order (the linear scan's own order).
    fn visit_cells(
        &self,
        range: (u32, u32, u32, u32),
        boxes: &[WallAabb],
        visit: &mut impl FnMut(&WallAabb),
    ) {
        let stamp = self.begin_query();
        // Held across `visit`; see `for_each_ray`.
        let mut scratch = self.scratch.borrow_mut();
        scratch.clear();
        self.collect_cells(range, stamp, &mut scratch);
        scratch.sort_unstable();
        for &box_index in scratch.iter() {
            if let Some(wall) = boxes.get(usize::try_from(box_index).unwrap_or(usize::MAX)) {
                visit(wall);
            }
        }
    }

    /// Appends every not-yet-stamped box of the cell rectangle to `out`.
    fn collect_cells(&self, range: (u32, u32, u32, u32), stamp: u32, out: &mut Vec<u32>) {
        let Some(lists) = &self.lists else {
            return;
        };
        for z in range.1..=range.3 {
            for x in range.0..=range.2 {
                let slot = cell_slot(x, z, self.cells_x);
                let start = lists.starts.get(slot).copied().unwrap_or(0);
                let end = lists
                    .starts
                    .get(slot.saturating_add(1))
                    .copied()
                    .unwrap_or(start);
                for item in start..end {
                    let Some(&box_index) =
                        lists.items.get(usize::try_from(item).unwrap_or(usize::MAX))
                    else {
                        continue;
                    };
                    let index = usize::try_from(box_index).unwrap_or(usize::MAX);
                    if self.claim(index, stamp) {
                        out.push(box_index);
                    }
                }
            }
        }
    }

    /// Starts a traversal and returns its stamp.
    fn begin_query(&self) -> u32 {
        let next = self.stamp.get().wrapping_add(1);
        if next == 0 {
            // Wrapped after four billion queries (over two years of frames at
            // 60 Hz); clear the table so a stale stamp can never match.
            for stamp in &self.stamps {
                stamp.set(0);
            }
            self.stamp.set(1);
            return 1;
        }
        self.stamp.set(next);
        next
    }

    /// True when `index` has not been visited in this traversal yet.
    fn claim(&self, index: usize, stamp: u32) -> bool {
        let Some(slot) = self.stamps.get(index) else {
            return false;
        };
        if slot.get() == stamp {
            return false;
        }
        slot.set(stamp);
        true
    }
}

/// The finite bounding extent of every box, or `None` when none is finite.
fn finite_extent(boxes: &[WallAabb]) -> Option<(f32, f32, f32, f32)> {
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_z = f32::INFINITY;
    let mut max_z = f32::NEG_INFINITY;
    for wall in boxes {
        for value in [wall.min_x, wall.max_x] {
            if value.is_finite() {
                min_x = min_x.min(value);
                max_x = max_x.max(value);
            }
        }
        for value in [wall.min_z, wall.max_z] {
            if value.is_finite() {
                min_z = min_z.min(value);
                max_z = max_z.max(value);
            }
        }
    }
    (min_x.is_finite() && max_x.is_finite() && min_z.is_finite() && max_z.is_finite())
        .then_some((min_x, max_x, min_z, max_z))
}

/// The fixed parameters of one grid, bundled so a range query carries one
/// value rather than five loose numbers.
#[derive(Clone, Copy)]
struct GridSpec {
    cell_m: f32,
    cells_x: u32,
    cells_z: u32,
    origin_x: f32,
    origin_z: f32,
}

impl GridSpec {
    fn fits_references(self, boxes: &[WallAabb]) -> bool {
        let mut remaining = MAX_REFERENCES;
        for wall in boxes {
            let (left, near, right, far) =
                self.range(wall.min_x, wall.max_x, wall.min_z, wall.max_z);
            let width = u64::from(right.saturating_sub(left)).saturating_add(1);
            let depth = u64::from(far.saturating_sub(near)).saturating_add(1);
            let Some(next) = remaining.checked_sub(width.saturating_mul(depth)) else {
                return false;
            };
            remaining = next;
        }
        true
    }

    /// The clamped cell rectangle covering a world-space X/Z rectangle.
    fn range(self, min_x: f32, max_x: f32, min_z: f32, max_z: f32) -> (u32, u32, u32, u32) {
        let (x0, x1) = axis_range(min_x, max_x, self.origin_x, self.cell_m, self.cells_x);
        let (z0, z1) = axis_range(min_z, max_z, self.origin_z, self.cell_m, self.cells_z);
        (x0, z0, x1, z1)
    }
}

/// One axis of [`cell_range`], clamped into `0..=last`.
fn axis_range(lo: f32, hi: f32, origin: f32, cell_m: f32, cells: u32) -> (u32, u32) {
    let last = cells.saturating_sub(1);
    if !lo.is_finite() || !hi.is_finite() || !cell_m.is_finite() || cell_m <= 0.0 {
        return (0, last);
    }
    let lo_cell = clamp_cell((lo - origin) / cell_m, last);
    let hi_cell = clamp_cell((hi - origin) / cell_m, last);
    (lo_cell.min(hi_cell), lo_cell.max(hi_cell))
}

/// `value` (a cell coordinate) clamped into `0..=last`.
fn clamp_cell(value: f32, last: u32) -> u32 {
    if value <= 0.0 {
        return 0;
    }
    let upper = f32::from(u16::try_from(last).unwrap_or(u16::MAX));
    if value >= upper {
        return last;
    }
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "The finite nonnegative floored coordinate is checked below the small u16 grid edge before conversion."
    )]
    // `value` is finite, positive and below `last`, which fits a `u32`.
    let cell_index = value as u32;
    cell_index.min(last)
}

/// Cell counts for a span and edge, at least one cell per axis.
fn cell_counts(span_x: f32, span_z: f32, cell_m: f32) -> (u32, u32) {
    let axis = |span: f32| {
        if !span.is_finite() || !cell_m.is_finite() || cell_m <= 0.0 {
            return 1;
        }
        let count = (span / cell_m).ceil() + 1.0;
        if count <= 1.0 {
            return 1;
        }
        // Saturate rather than truncate; `build` then grows the cell until the
        // grid fits the budget.
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "Saturate rather than truncate; `build` then grows the cell until the grid fits the budget."
        )]
        let cell_count = count.min(f32::from(u16::MAX)) as u32;
        cell_count.max(1)
    };
    (axis(span_x), axis(span_z))
}

/// The flat slot index of a cell, in cell-major order.
fn cell_slot(x: u32, z: u32, cells_x: u32) -> usize {
    let row = usize::try_from(z).unwrap_or(usize::MAX);
    let column = usize::try_from(x).unwrap_or(usize::MAX);
    let stride = usize::try_from(cells_x).unwrap_or(usize::MAX);
    row.saturating_mul(stride).saturating_add(column)
}

/// The number of cells in a grid.
fn cell_count(cells_x: u32, cells_z: u32) -> usize {
    usize::try_from(cells_x)
        .unwrap_or(usize::MAX)
        .saturating_mul(usize::try_from(cells_z).unwrap_or(usize::MAX))
}
