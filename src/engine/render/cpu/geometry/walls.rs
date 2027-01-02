//! Group coincident walls and resolve joins, material runs and cap ownership.
//! The face emitter consumes this plan without regrouping the authored walls.

mod emit;

use super::{
    EmitContext, MaterialLookup, MaterialSlot, SurfaceKey, Vertex, WALL_COINCIDENCE_EPS,
    WallCoverage, add_quad, contact::WallTops, segment, tiled_uv,
};
use crate::engine::level::{LevelDef, LevelSurfaces, MaterialRef, WallAxis, WallDef, WallSlice};
use crate::engine::spatial::SpatialBuckets;

/// Capture adjacent sections when testing wall slab contacts.
const WALL_CONTACT_MARGIN_M: f32 = 0.25;

/// One material run of a coalesced wall group: a rectangle in the group's own
/// (length, height) space over which the visible material is constant.
///
/// A run is the intersection of the group's solid volume with one authored
/// member's solid volume, so a wall that is coincident with another only over
/// part of its height (a longer wall in the next room, an overlay that stops at
/// a skirting) still contributes exactly the material the authored surfaces
/// used to show, once. The faces are ordered like the two length faces the
/// emitter walks: the low-thickness face first (north on an X-axis wall, west
/// on a Z-axis wall), the high-thickness face second (south/east).
#[derive(Clone, Copy, Debug, PartialEq)]
struct WallMaterialRun {
    faces: [SurfaceKey; 2],
    /// Key used by sills, headers and reveals inside this run.
    pub body: SurfaceKey,
}

/// One wall the geometry builder emits.
///
/// A wall on its own is emitted exactly as authored. Several walls that
/// overlap in the same plane (same axis and thickness span, overlapping length
/// and overlapping height) are coincident geometry: a material overlay, a wall
/// continued into the next room, a second slab sharing a corner. They are
/// resolved into one synthetic wall whose solid volume is the *union* of the
/// group's solid patches and whose (length, height) cells carry the last
/// covering member's material, so every surface is emitted once and there is no
/// second coplanar mesh to fight for the same depth value.
enum WallUnit<'a> {
    Plain {
        index: usize,
        wall: &'a WallDef,
    },
    Coalesced {
        /// Every authored wall index this unit resolves.
        members: Vec<usize>,
        /// The synthetic wall, boxed: it is materialised per group and much
        /// larger than a plain unit's borrowed reference, so the enum stays
        /// small by value.
        wall: Box<WallDef>,
        /// The group's solid profile in the unit wall's local length space.
        slices: Vec<WallSlice>,
        runs: Vec<WallMaterialRun>,
    },
}

impl WallUnit<'_> {
    const fn wall(&self) -> &WallDef {
        match self {
            Self::Plain { wall, index: _ } => wall,
            Self::Coalesced {
                wall,
                members: _,
                slices: _,
                runs: _,
            } => wall,
        }
    }

    /// Every authored wall index whose volume this unit emits.
    fn members(&self) -> &[usize] {
        match self {
            Self::Plain { index, wall: _ } => std::slice::from_ref(index),
            Self::Coalesced {
                members,
                wall: _,
                slices: _,
                runs: _,
            } => members,
        }
    }

    /// The earliest authored wall index this unit emits.
    ///
    /// A coalesced group's members are collected in authored order, so this is
    /// the group's first member. It is the unit's ordering key for cross-wall
    /// cap ownership: the lower key keeps an overlap, the higher one subtracts
    /// it (see `emit_wall_caps`).
    fn first_member(&self) -> usize {
        match self {
            Self::Plain { index, wall: _ } => *index,
            Self::Coalesced {
                members,
                wall: _,
                slices: _,
                runs: _,
            } => members.first().copied().unwrap_or(0),
        }
    }

    /// The unit's solid profile, in the unit wall's local length space.
    ///
    /// A plain wall cuts its own openings; a coalesced group carries the union
    /// already resolved by [`coalesce_wall_group`].
    fn slices(&self, surfaces: &LevelSurfaces<'_>) -> Vec<WallSlice> {
        match self {
            Self::Plain { wall, index: _ } => surfaces.wall_mesh_slices(wall),
            Self::Coalesced {
                slices,
                members: _,
                wall: _,
                runs: _,
            } => slices.clone(),
        }
    }

    /// Group resolution and merging keep exactly one finish per solid
    /// slice. A shared edge cannot disambiguate which side owns the paint.
    fn material_run(&self, index: usize) -> Option<WallMaterialRun> {
        match self {
            Self::Plain { index: _, wall: _ } => None,
            Self::Coalesced {
                runs,
                members: _,
                wall: _,
                slices: _,
            } => runs.get(index).copied(),
        }
    }
}

/// Wall facts the coincidence grouping compares.
#[derive(Clone, Copy)]
struct WallSlab {
    axis: WallAxis,
    /// Thickness span across the length axis (min, max).
    thickness: (f32, f32),
    /// World base and top of the wall.
    base: f32,
    top: f32,
    /// World span along the length axis (start, end).
    length: (f32, f32),
}

/// World Y span of a wall: its authored base and its top, which follows the
/// room ceiling profile when the wall does not author an explicit height.
///
/// The top is the maximum over the wall's length (a gable-end wall reaches the
/// ridge in the middle), so collision and coalescing both see the conservative
/// extent while the emitter clips each face against the exact local ceiling.
fn wall_vertical_extent(wall: &WallDef, surfaces: &LevelSurfaces<'_>) -> (f32, f32) {
    let length = wall.length();
    let breaks = surfaces.wall_profile_breaks(wall);
    let mut base = wall.y;
    let mut top = f32::NEG_INFINITY;
    let probes = std::iter::once(0.0)
        .chain(std::iter::once(length))
        .chain(breaks.iter().copied());
    for at in probes {
        let clear = wall
            .height
            .unwrap_or_else(|| surfaces.clear_ceiling_height_along(wall, at));
        let candidate = wall.y + clear;
        base = base.min(candidate);
        top = top.max(candidate);
    }
    (base, top)
}

fn wall_slab(wall: &WallDef, surfaces: &LevelSurfaces<'_>) -> Option<WallSlab> {
    let axis = wall.axis();
    let (x0, x1) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (z0, z1) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let thickness = match axis {
        WallAxis::X => (z0, z1),
        WallAxis::Z => (x0, x1),
    };
    let length_span = match axis {
        WallAxis::X => (x0, x1),
        WallAxis::Z => (z0, z1),
    };
    let length = wall.length();
    if !length.is_finite() || length <= WALL_COINCIDENCE_EPS {
        return None;
    }
    let (base, top) = wall_vertical_extent(wall, surfaces);
    if !base.is_finite() || !top.is_finite() || top <= base + WALL_COINCIDENCE_EPS {
        return None;
    }
    Some(WallSlab {
        axis,
        thickness,
        base,
        top,
        length: length_span,
    })
}

/// The two length-face keys and the body key of one wall.
fn wall_material_keys(
    wall: &WallDef,
    default_wall: MaterialRef<'_>,
    materials: &MaterialLookup<'_>,
) -> ([SurfaceKey; 2], SurfaceKey) {
    let wall_ref = wall.resolved_body(default_wall);
    let axis = wall.axis();
    let (low_name, high_name) = match axis {
        WallAxis::X => ("north", "south"),
        WallAxis::Z => ("west", "east"),
    };
    let face = |name: &str| materials.key(MaterialSlot::Wall, wall.face_ref(name, default_wall));
    (
        [face(low_name), face(high_name)],
        materials.key(MaterialSlot::Wall, wall_ref),
    )
}

/// Root of a union-find set, with path compression.
///
/// Indices always come from the wall enumeration, so they stay in range; a
/// missing entry simply ends the walk instead of panicking.
fn find_root(parent: &mut [usize], index: usize) -> usize {
    let mut root = index;
    loop {
        let Some(&next) = parent.get(root) else {
            return root;
        };
        if next == root {
            break;
        }
        root = next;
    }
    let mut cursor = index;
    while let Some(&next) = parent.get(cursor) {
        if next == root {
            break;
        }
        if let Some(slot) = parent.get_mut(cursor) {
            *slot = root;
        }
        cursor = next;
    }
    root
}

/// One authored wall's solid patch, in world length coordinates, for the
/// group union.
#[derive(Clone, Copy, Debug)]
struct MemberSolid {
    index: usize,
    start: f32,
    end: f32,
    bottom: f32,
    top: f32,
}

/// The resolved wall emission plan for one level build.
pub(super) struct WallLayout<'a> {
    /// One emission unit per wall or coincident group, in authored order.
    units: Vec<WallUnit<'a>>,
    /// Flat sections used for early ceiling and slab clipping.
    pub(super) coverages: Vec<WallCoverage>,
}

pub(super) fn wall_layout<'a>(
    level: &'a LevelDef,
    surfaces: &LevelSurfaces<'_>,
    materials: &MaterialLookup<'_>,
) -> WallLayout<'a> {
    let default_wall = level.defaults.wall_ref();
    let walls = &level.walls;
    let slabs: Vec<Option<WallSlab>> = walls.iter().map(|wall| wall_slab(wall, surfaces)).collect();
    let joins: Vec<_> = walls
        .iter()
        .zip(&slabs)
        .enumerate()
        .map(|(index, (wall, slab_option))| {
            if wall.openings.iter().any(|opening| opening.shape.is_arch()) {
                return None;
            }
            let slab = slab_option.as_ref()?;
            let height = wall.height?;
            if wall_has_cap_contacts(index, slab, &slabs) {
                return None;
            }
            Some(WallJoinKey {
                frame: [
                    wall.y.to_bits(),
                    height.to_bits(),
                    slab.thickness.0.to_bits(),
                    slab.thickness.1.to_bits(),
                ],
                room: wall_parent_room(level, wall, slab.base, slab.top),
                rooms: wall_join_rooms(level, slab)?,
                materials: wall_material_keys(wall, default_wall, materials),
            })
        })
        .collect();
    let groups = wall_groups(&slabs, Some(joins.as_slice()));

    let mut units: Vec<WallUnit<'a>> = Vec::with_capacity(groups.len());
    let mut cap_groups: Vec<_> = (0..walls.len()).collect();
    for group in groups {
        // The whole collinear group has one priority against a crossing
        // partition, even when different height frames require separate
        // emission. Otherwise pairwise precedence can form a cycle.
        if let Some(&first) = group.first() {
            for &index in &group {
                if let Some(group_id) = cap_groups.get_mut(index) {
                    *group_id = first;
                }
            }
        }
        // Only a common rigid frame can be represented by rectangular cells.
        // Other unions keep each source's own aperture, UVs and gradient.
        // The contact tree clips those faces against the other real prisms.
        let host = group.first().and_then(|&i| walls.get(i));
        let common_frame = host.is_some_and(|first| {
            first.height.is_some()
                && group.iter().all(|&index| {
                    walls.get(index).is_some_and(|wall| {
                        wall.y.to_bits() == first.y.to_bits()
                            && wall.height == first.height
                            && !wall.openings.iter().any(|opening| opening.shape.is_arch())
                    })
                })
        });
        if group.len() == 1 || !common_frame {
            units.extend(group.into_iter().filter_map(|index| {
                Some(WallUnit::Plain {
                    index,
                    wall: walls.get(index)?,
                })
            }));
            continue;
        }
        if let Some(unit) =
            coalesce_wall_group(&group, &slabs, walls, surfaces, materials, default_wall)
        {
            units.push(unit);
        }
    }
    // The unit each authored wall is emitted by, keyed by the unit's earliest
    // member: the deterministic order the cross-wall cap ownership rule uses.
    // A wall outside every unit keeps its own index, which is also its order.
    units.sort_by_key(WallUnit::first_member);
    let mut owners: Vec<usize> = (0..walls.len()).collect();
    for unit in &units {
        let first = unit.first_member();
        for &member in unit.members() {
            if let Some(owner) = owners.get_mut(member) {
                *owner = first;
            }
        }
    }
    let coverages = walls
        .iter()
        .enumerate()
        .map(|(index, wall)| {
            wall_coverage(
                owners.get(index).copied().unwrap_or(index),
                cap_groups.get(index).copied().unwrap_or(index),
                wall,
                surfaces,
            )
        })
        .collect();
    WallLayout { units, coverages }
}

// Matching parent frames preserve both texture V phase and material shade.
// Ceiling-following walls deliberately have no key: coalescing them into a
// rigid synthetic slab would discard their roof profile.
#[derive(PartialEq, Eq)]
struct WallJoinKey {
    frame: [u32; 4],
    room: Option<usize>,
    rooms: Vec<usize>,
    materials: ([SurfaceKey; 2], SurfaceKey),
}

/// A new unit inherits its earliest member's cap priority. Keep sections
/// with intersecting wall footprints separate so interleaved authored walls
/// retain the exact material ownership of every coplanar cap intersection.
fn wall_has_cap_contacts(index: usize, slab: &WallSlab, slabs: &[Option<WallSlab>]) -> bool {
    let bounds = |value: &WallSlab| match value.axis {
        WallAxis::X => (value.length, value.thickness),
        WallAxis::Z => (value.thickness, value.length),
    };
    let (x, z) = bounds(slab);
    slabs.iter().enumerate().any(|(other_index, candidate)| {
        let Some(other) = candidate else { return false };
        let (ox, oz) = bounds(other);
        index != other_index
            && x.0.max(ox.0) < x.1.min(ox.1)
            && z.0.max(oz.0) < z.1.min(oz.1)
            && slab.base <= other.top + WALL_COINCIDENCE_EPS
            && slab.top >= other.base - WALL_COINCIDENCE_EPS
    })
}

/// A merged strip must not change the strict face-room selection made at
/// its midpoint. Require the same complete room memberships along its length;
/// partial contacts and pitched roofs remain separate rather than guessing.
fn wall_join_rooms(level: &LevelDef, slab: &WallSlab) -> Option<Vec<usize>> {
    let overlaps = |(x0, x1, z0, z1): (f32, f32, f32, f32)| {
        let (along, across) = match slab.axis {
            WallAxis::X => ((x0, x1), (z0, z1)),
            WallAxis::Z => ((z0, z1), (x0, x1)),
        };
        along.1 > slab.length.0
            && along.0 < slab.length.1
            && across.1 >= slab.thickness.0 - WALL_CONTACT_MARGIN_M
            && across.0 <= slab.thickness.1 + WALL_CONTACT_MARGIN_M
    };
    // These profiles can change strict height ownership along a face even
    // inside one room. Keep their original sections instead of inferring it.
    if level
        .floor_regions
        .iter()
        .map(crate::engine::level::FloorRegionDef::bounds)
        .chain(
            level
                .ramps
                .iter()
                .map(crate::engine::level::RampDef::bounds),
        )
        .chain(
            level
                .stairs
                .iter()
                .map(crate::engine::level::StairDef::bounds),
        )
        .any(overlaps)
    {
        return None;
    }
    let mut rooms = Vec::new();
    for (index, room) in level.room_iter().enumerate() {
        let (x0, x1, z0, z1) = room.bounds();
        let (along, across) = match slab.axis {
            WallAxis::X => ((x0, x1), (z0, z1)),
            WallAxis::Z => ((z0, z1), (x0, x1)),
        };
        if along.1 <= slab.length.0
            || along.0 >= slab.length.1
            || across.1 < slab.thickness.0 - WALL_CONTACT_MARGIN_M
            || across.0 > slab.thickness.1 + WALL_CONTACT_MARGIN_M
        {
            continue;
        }
        if along.0 > slab.length.0
            || along.1 < slab.length.1
            || matches!(
                room.ceiling,
                crate::engine::level::CeilingProfileDef::Gable {
                    ridge: _,
                    ridge_rise: _
                }
            )
        {
            return None;
        }
        rooms.push(index);
    }
    Some(rooms)
}

/// Groups coincident collinear wall slabs transitively (union-find over wall
/// indices), in first-appearance order so the emitted range order stays
/// deterministic and follows the authored wall order.
///
/// Two walls group when they share a plane and a thickness span and overlap in
/// *both* their length span and their height span. Requiring the spans to
/// overlap rather than to be equal is what lets a wall continued into the next
/// room (a different base or top) resolve into the same single surface as the
/// wall it continues from.
fn wall_groups(
    slabs: &[Option<WallSlab>],
    joins: Option<&[Option<WallJoinKey>]>,
) -> Vec<Vec<usize>> {
    let mut parent: Vec<usize> = (0..slabs.len()).collect();
    for (i, slab) in slabs.iter().enumerate() {
        let Some(a) = *slab else { continue };
        for (j, other) in slabs.iter().enumerate().skip(i.saturating_add(1)) {
            let Some(b) = *other else { continue };
            if a.axis != b.axis
                || (a.thickness.0 - b.thickness.0).abs() > WALL_COINCIDENCE_EPS
                || (a.thickness.1 - b.thickness.1).abs() > WALL_COINCIDENCE_EPS
            {
                continue;
            }
            // The two footprints must overlap for the walls to share a surface.
            let (a_start, a_end) = a.length;
            let (b_start, b_end) = b.length;
            let shared_start = a_start.max(b_start);
            let shared_end = a_end.min(b_end);
            if shared_end - shared_start <= WALL_COINCIDENCE_EPS {
                continue;
            }
            let shared_base = a.base.max(b.base);
            let shared_top = a.top.min(b.top);
            if shared_top - shared_base <= WALL_COINCIDENCE_EPS {
                continue;
            }
            let (root_a, root_b) = (find_root(&mut parent, i), find_root(&mut parent, j));
            if root_a != root_b
                && let Some(slot) = parent.get_mut(root_b)
            {
                *slot = root_a;
            }
        }
    }

    if let Some(join_keys) = joins {
        connect_wall_sections(slabs, join_keys, &mut parent);
    }

    let mut group_of: Vec<Option<usize>> = vec![None; slabs.len()];
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (i, slab) in slabs.iter().enumerate() {
        if slab.is_none() {
            continue;
        }
        let root = find_root(&mut parent, i);
        let group_index = group_of.get(root).copied().flatten().unwrap_or_else(|| {
            let index = groups.len();
            if let Some(slot) = group_of.get_mut(root) {
                *slot = Some(index);
            }
            groups.push(Vec::new());
            index
        });
        if let Some(group) = groups.get_mut(group_index) {
            group.push(i);
        }
    }
    groups
}

/// Connect only isolated, matching-frame sections after the legacy overlap
/// resolution. Never bridge a gap or reframe an existing overlay group.
fn connect_wall_sections(
    slabs: &[Option<WallSlab>],
    joins: &[Option<WallJoinKey>],
    parent: &mut [usize],
) {
    // Keep existing overlapping groups intact. An overlay with a different
    // height/material must not transitively drag its neighbour into a new
    // shade/UV frame merely because one member happens to match it.
    let mut sizes = vec![0_usize; slabs.len()];
    for index in 0..slabs.len() {
        let root = find_root(parent, index);
        if let Some(size) = sizes.get_mut(root) {
            *size = size.saturating_add(1);
        }
    }
    let isolated: Vec<_> = (0..slabs.len())
        .map(|index| {
            let root = find_root(parent, index);
            sizes.get(root) == Some(&1)
        })
        .collect();
    for (i, slab) in slabs.iter().enumerate() {
        let Some(a) = slab else { continue };
        let Some(Some(key)) = joins.get(i) else {
            continue;
        };
        if isolated.get(i) != Some(&true) {
            continue;
        }
        for (j, other) in slabs.iter().enumerate().skip(i.saturating_add(1)) {
            let Some(b) = other else { continue };
            let shared_start = a.length.0.max(b.length.0);
            let shared_end = a.length.1.min(b.length.1);
            if isolated.get(j) != Some(&true)
                || joins.get(j).and_then(Option::as_ref) != Some(key)
                || a.axis != b.axis
                // Never bridge even a small positive authored gap.
                || shared_end < shared_start
                || shared_end - shared_start > WALL_COINCIDENCE_EPS
            {
                continue;
            }
            let (root_a, root_b) = (find_root(parent, i), find_root(parent, j));
            if root_a != root_b
                && let Some(slot) = parent.get_mut(root_b)
            {
                *slot = root_a;
            }
        }
    }
}

/// Union length span of a group of coincident walls.
fn group_union_span(group: &[usize], slabs: &[Option<WallSlab>]) -> (f32, f32) {
    group
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), index| {
            let (start, end) = slabs
                .get(*index)
                .copied()
                .flatten()
                .map_or((0.0, 0.0), |slab| slab.length);
            (lo.min(start), hi.max(end))
        })
}

/// Resolves one authored wall's solid volume and its solid patches.
fn wall_coverage(
    owner: usize,
    cap_group: usize,
    wall: &WallDef,
    surfaces: &LevelSurfaces<'_>,
) -> WallCoverage {
    let axis = wall.axis();
    let (x0, x1) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (z0, z1) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let thickness = match axis {
        WallAxis::X => (z0, z1),
        WallAxis::Z => (x0, x1),
    };
    let (origin_x, origin_z) = wall.length_origin();
    let origin = match axis {
        WallAxis::X => origin_x,
        WallAxis::Z => origin_z,
    };
    let slices = surfaces.wall_mesh_slices(wall);
    let mut solids: Vec<(f32, f32, f32, f32)> = slices
        .iter()
        .filter(|slice| {
            slice.sloped_bottom.is_none()
                && (wall.height.is_some()
                    || surfaces
                        .wall_ceiling_room(wall, f32::midpoint(slice.start, slice.end))
                        .is_some_and(|room| {
                            room.ceiling.ridge_axis().is_none()
                                && wall.y.to_bits() == room.floor_y.to_bits()
                        }))
        })
        .map(|slice| {
            (
                origin + slice.start,
                origin + slice.end,
                slice.bottom,
                slice.top,
            )
        })
        .collect();
    solids.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    WallCoverage {
        owner,
        cap_group,
        axis,
        thickness,
        solids,
    }
}

/// Coalesces coincident rectangular sections with one shared rigid frame.
/// A solid covers an earlier aperture. Last paint wins within each cell.
fn coalesce_wall_group<'a>(
    group: &[usize],
    slabs: &[Option<WallSlab>],
    walls: &'a [WallDef],
    surfaces: &LevelSurfaces<'_>,
    materials: &MaterialLookup<'_>,
    default_wall: MaterialRef<'_>,
) -> Option<WallUnit<'a>> {
    let (lo, hi) = group_union_span(group, slabs);
    let host_index = *group.first()?;
    let host = walls.get(host_index)?;

    let solids = group_member_solids(group, walls, surfaces);

    let (mut slices, mut runs) = group_solid_cells(&solids, lo, hi, walls, materials, default_wall);
    // Folding neighbouring cells is what keeps an ordinary group down to one
    // quad per face.
    frames_merge(&mut slices, &mut runs);

    // The synthetic wall spans the group's whole union, sharing the host's
    // thickness; its solid profile and materials travel separately. Collision
    // keeps using the authored walls, so this is a rendering-only resolution.
    let (t0, t1) = match host.axis() {
        WallAxis::X => (
            host.z.min(host.z + host.depth),
            host.z.max(host.z + host.depth),
        ),
        WallAxis::Z => (
            host.x.min(host.x + host.width),
            host.x.max(host.x + host.width),
        ),
    };
    let mut wall = host.clone();
    wall.openings = Vec::new();
    match host.axis() {
        WallAxis::X => {
            wall.x = lo;
            wall.width = hi - lo;
            wall.z = t0;
            wall.depth = t1 - t0;
        }
        WallAxis::Z => {
            wall.z = lo;
            wall.depth = hi - lo;
            wall.x = t0;
            wall.width = t1 - t0;
        }
    }
    Some(WallUnit::Coalesced {
        members: group.to_vec(),
        wall: Box::new(wall),
        slices,
        runs,
    })
}

/// Every member's solid patches, in world length coordinates.
fn group_member_solids(
    group: &[usize],
    walls: &[WallDef],
    surfaces: &LevelSurfaces<'_>,
) -> Vec<MemberSolid> {
    let mut solids: Vec<MemberSolid> = Vec::new();
    for index in group {
        let Some(wall) = walls.get(*index) else {
            continue;
        };
        let (origin_x, origin_z) = wall.length_origin();
        let origin = match wall.axis() {
            WallAxis::X => origin_x,
            WallAxis::Z => origin_z,
        };
        for slice in surfaces.wall_mesh_slices(wall) {
            solids.push(MemberSolid {
                index: *index,
                start: origin + slice.start,
                end: origin + slice.end,
                bottom: slice.bottom,
                top: slice.top,
            });
        }
    }
    solids
}

/// Partitions a group's union into `(length, height)` cells, each carrying the
/// material of the last member whose solid volume covers it.
fn group_solid_cells(
    solids: &[MemberSolid],
    lo: f32,
    hi: f32,
    walls: &[WallDef],
    materials: &MaterialLookup<'_>,
    default_wall: MaterialRef<'_>,
) -> (Vec<WallSlice>, Vec<WallMaterialRun>) {
    let mut length_cuts: Vec<f32> = vec![lo, hi];
    for solid in solids {
        if solid.end <= lo + WALL_COINCIDENCE_EPS || solid.start >= hi - WALL_COINCIDENCE_EPS {
            continue;
        }
        length_cuts.push(solid.start.clamp(lo, hi));
        length_cuts.push(solid.end.clamp(lo, hi));
    }
    length_cuts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    length_cuts.dedup_by(|a, b| (*a - *b).abs() <= WALL_COINCIDENCE_EPS);

    let default_face = materials.key(MaterialSlot::Wall, default_wall);
    let mut slices: Vec<WallSlice> = Vec::new();
    let mut runs: Vec<WallMaterialRun> = Vec::new();
    for pair in length_cuts.windows(2) {
        let &[start, end] = pair else { continue };
        if end - start <= WALL_COINCIDENCE_EPS {
            continue;
        }
        // Members whose patch spans this length segment completely.
        let covering: Vec<&MemberSolid> = solids
            .iter()
            .filter(|solid| {
                solid.start <= start + WALL_COINCIDENCE_EPS
                    && solid.end >= end - WALL_COINCIDENCE_EPS
            })
            .collect();
        if covering.is_empty() {
            continue;
        }
        let mut y_cuts: Vec<f32> = Vec::new();
        for solid in &covering {
            y_cuts.push(solid.bottom);
            y_cuts.push(solid.top);
        }
        y_cuts.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        y_cuts.dedup_by(|a, b| (*a - *b).abs() <= WALL_COINCIDENCE_EPS);
        for y_pair in y_cuts.windows(2) {
            let &[bottom, top] = y_pair else { continue };
            if top - bottom <= WALL_COINCIDENCE_EPS {
                continue;
            }
            let middle = f32::midpoint(bottom, top);
            // The last covering member in authored order owns the cell.
            let mut visible: Option<usize> = None;
            for solid in &covering {
                if solid.bottom <= middle && solid.top >= middle {
                    visible = Some(solid.index);
                }
            }
            let Some(index) = visible else { continue };
            let (faces, body) = walls
                .get(index)
                .map_or(([default_face, default_face], default_face), |wall| {
                    wall_material_keys(wall, default_wall, materials)
                });
            slices.push(WallSlice {
                start: start - lo,
                end: end - lo,
                bottom,
                top,
                sloped_bottom: None,
            });
            runs.push(WallMaterialRun { faces, body });
        }
    }
    (slices, runs)
}

/// Folds adjacent cells of one coalesced group whose solid profile and
/// material are identical into one span, horizontally and vertically.
///
/// Merging is what keeps an ordinary group down to one quad per face; it also
/// removes the interior boundary those cells would otherwise emit a pair of
/// coincident caps along.
fn frames_merge(slices: &mut Vec<WallSlice>, runs: &mut Vec<WallMaterialRun>) {
    // A horizontal merge can expose a vertical one and vice versa, so the two
    // passes alternate until neither changes anything. Each pass only removes
    // entries, so the loop is bounded by the input cell count.
    for _ in 0..slices.len() {
        let before = slices.len();
        merge_cells(slices, runs, false);
        merge_cells(slices, runs, true);
        if slices.len() == before {
            break;
        }
    }
}

/// One ordered pass of [`frames_merge`]: `vertical` folds cells that share a
/// length span, otherwise cells that share a height span.
fn merge_cells(slices: &mut Vec<WallSlice>, runs: &mut Vec<WallMaterialRun>, vertical: bool) {
    let mut merged_slices: Vec<WallSlice> = Vec::with_capacity(slices.len());
    let mut merged_runs: Vec<WallMaterialRun> = Vec::with_capacity(runs.len());
    for (slice, run) in slices.drain(..).zip(runs.drain(..)) {
        let flat = |a: f32, b: f32| (a - b).abs() <= WALL_COINCIDENCE_EPS;
        let adjacent = merged_slices.last().is_some_and(|last| {
            if vertical {
                flat(last.start, slice.start)
                    && flat(last.end, slice.end)
                    && flat(last.top, slice.bottom)
            } else {
                flat(last.end, slice.start)
                    && flat(last.bottom, slice.bottom)
                    && flat(last.top, slice.top)
            }
        });
        let same_material = merged_runs
            .last()
            .is_some_and(|last| last.faces == run.faces && last.body == run.body);
        if adjacent && same_material {
            if let Some(last) = merged_slices.last_mut() {
                last.end = last.end.max(slice.end);
                last.top = last.top.max(slice.top);
                last.bottom = last.bottom.min(slice.bottom);
            }
        } else {
            merged_slices.push(slice);
            merged_runs.push(run);
        }
    }
    *slices = merged_slices;
    *runs = merged_runs;
}

/// The walls batch, one resolved wall unit at a time.
///
/// Each length face draws with its own material: the `faces` override for its
/// direction, else the wall's own `material`, else the level default. Sills,
/// headers and reveal jambs follow the wall's material, each sampling its own
/// texture at the material's tiling.
///
/// Coincident collinear walls are first resolved into single emission units
/// (`wall_layout`), so a water-damaged wall segment authored as a duplicate
/// surface becomes a material run on the one physical wall instead of a second
/// coplanar mesh.
pub(super) fn emit_walls(
    context: &EmitContext<'_, '_>,
    layout: &WallLayout<'_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) -> WallTops {
    let mut tops = WallTops::default();
    for unit in &layout.units {
        emit::emit_wall_unit(context, buckets, scratch, unit);
        tops.add(scratch);
    }
    segment::emit(context, buckets, scratch, &mut tops);
    tops.finish();
    tops
}

/// Selects the parent from the complete wall's contact area, before openings
/// and material runs split it. A small adjoining corridor must not steal a
/// tall lintel just because its doorway happens to cross the wall midpoint.
fn wall_parent_room(level: &LevelDef, wall: &WallDef, bottom: f32, top: f32) -> Option<usize> {
    let (wx0, wx1) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (wz0, wz1) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let mut best = None;
    let mut best_area = 0.0;
    for (index, room) in level.room_iter().enumerate() {
        let (x0, x1, z0, z1) = room.bounds();
        if x0 > wx1 || x1 < wx0 || z0 > wz1 || z1 < wz0 {
            continue;
        }
        let along = match wall.axis() {
            WallAxis::X => wx1.min(x1) - wx0.max(x0),
            WallAxis::Z => wz1.min(z1) - wz0.max(z0),
        };
        let ceiling = room.ceiling_y_at(f32::midpoint(wx0, wx1), f32::midpoint(wz0, wz1));
        let height = (top.min(ceiling) - bottom.max(room.floor_y)).max(0.0);
        let area = along.max(0.0) * height;
        if area > best_area {
            best_area = area;
            best = Some(index);
        }
    }
    best
}

/// The glass panes that fill openings.
///
/// An opening with a `glass` material keeps its wall cut and receives a pane
/// quad at the wall's mid-plane. Collision follows the opening's separate
/// authored solidity; transport follows the pane material's actual opaque,
/// cutout or blend coverage, including its texture and vertex alpha.
///
/// The pane is deliberately the opening's own rectangle at the wall's centre
/// plane, with no frame and no thickness: it is a *surface*, so every material
/// feature applies to it — tint, dirt texture, roughness, sheen, alpha mode and
/// emission. A `blend` glass draws in the translucent pass like any other
/// translucent surface, which is what lets a level put real glass in a window
/// without the renderer knowing what a window is.
///
/// A pane is emitted once per authored opening. Two coincident walls that the
/// wall emitter coalesces into one would each emit their own pane; author a
/// wall once, as everywhere else in the format.
pub(super) fn emit_glass_panes(
    context: &EmitContext<'_, '_>,
    buckets: &mut SpatialBuckets<SurfaceKey>,
    scratch: &mut Vec<Vertex>,
) {
    for wall in &context.level.walls {
        if !wall.x.is_finite()
            || !wall.z.is_finite()
            || !wall.width.is_finite()
            || !wall.depth.is_finite()
            || !wall.y.is_finite()
            || !wall.height.unwrap_or(0.0).is_finite()
        {
            continue;
        }
        for opening in &wall.openings {
            let Some(material) = opening.glass_ref() else {
                continue;
            };
            if !opening.offset.is_finite()
                || !opening.width.is_finite()
                || !opening.height.is_finite()
                || !opening.sill.is_finite()
                || opening.width <= 0.0
                || opening.height <= 0.0
            {
                continue;
            }
            let key = context.materials.key(MaterialSlot::Wall, material);
            let tile = context.materials.tile_metres(key);
            let tint = context.materials.tint(key);
            let base = wall.y;
            let bottom = opening.bottom(base);
            let top = opening.top(base);
            let near = opening.offset;
            let far = opening.end();
            let (origin_x, origin_z) = wall.length_origin();
            let (t0, t1) = {
                let z0 = wall.z.min(wall.z + wall.depth);
                let z1 = wall.z.max(wall.z + wall.depth);
                let x0 = wall.x.min(wall.x + wall.width);
                let x1 = wall.x.max(wall.x + wall.width);
                match wall.axis() {
                    WallAxis::X => (z0, z1),
                    WallAxis::Z => (x0, x1),
                }
            };
            // The pane sits in the middle of the wall's thickness: one surface,
            // drawn from both sides (nothing in the world is back-face culled,
            // and the shader flips the normal towards the viewer).
            let across = f32::midpoint(t0, t1);
            // Corners in the wall's own winding: p0 -> p1 runs along the opening
            // (u), p0 -> p3 runs up it (v).
            let (p0, p1, p2, p3) = match wall.axis() {
                WallAxis::X => (
                    [origin_x + near, bottom, across],
                    [origin_x + far, bottom, across],
                    [origin_x + far, top, across],
                    [origin_x + near, top, across],
                ),
                WallAxis::Z => (
                    [across, bottom, origin_z + near],
                    [across, bottom, origin_z + far],
                    [across, top, origin_z + far],
                    [across, top, origin_z + near],
                ),
            };
            let (u_near, u_far) = (near, far);
            let uv0 = tiled_uv(u_near, opening.sill, tile);
            let uv1 = tiled_uv(u_far, opening.sill, tile);
            let uv2 = tiled_uv(u_far, opening.sill + opening.height, tile);
            let uv3 = tiled_uv(u_near, opening.sill + opening.height, tile);
            let colours = [tint; 4];
            scratch.clear();
            add_quad(
                scratch,
                [
                    (p0, colours[0], uv0),
                    (p1, colours[1], uv1),
                    (p2, colours[2], uv2),
                    (p3, colours[3], uv3),
                ],
            );
            buckets.add_quads(key.with_frosting(opening.glass_frosting), scratch);
        }
    }
}
