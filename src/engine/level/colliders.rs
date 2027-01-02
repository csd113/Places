//! Build level, scenery, item and placement collision boxes from authored geometry.

use super::{
    ArchitectureBox, LevelDef, LevelSurfaces, MAX_PROP_SPAN_LENGTH_M, OPENING_GLASS_THICKNESS_M,
    PROP_FALLBACK_SIZE, PROP_SPAN_COLLISION_STEP_M, PropDef, WallAxis, WallDef, WallOpeningDef,
    construction,
};
use crate::engine::collision::WallAabb;
use crate::engine::spatial::rotated_half_extents;

impl LevelDef {
    /// Every solid architectural piece as one axis-aligned box, in authored
    /// order: half walls, columns, the piers and spandrel of every archway, and
    /// every guardrail's barrier volume.
    ///
    /// These boxes supply the architectural collision volumes. The decorative
    /// pieces (thresholds, baseboards) are deliberately absent: they are trim,
    /// not barriers.
    #[must_use]
    pub fn architecture_solids(&self) -> Vec<ArchitectureBox> {
        let surfaces = LevelSurfaces::new(self);
        let mut boxes: Vec<ArchitectureBox> = Vec::new();
        for piece in &self.half_walls {
            if let Some(boxed) = piece.solid_box(&surfaces) {
                boxes.push(boxed);
            }
        }
        for piece in &self.columns {
            if let Some(boxed) = piece.solid_box(&surfaces) {
                boxes.push(boxed);
            }
        }
        for piece in &self.arc_walls {
            boxes.extend(piece.collision_boxes(&surfaces));
        }
        for piece in &self.pillars {
            boxes.extend(piece.collision_boxes(&surfaces));
        }
        for piece in &self.archways {
            boxes.extend(piece.solid_boxes(&surfaces));
        }
        for piece in &self.guardrails {
            boxes.extend(construction::rail_collision(piece, self));
        }
        boxes.extend(
            construction::pieces(self)
                .into_iter()
                .map(|piece| piece.bounds),
        );
        boxes
    }

    /// Returns collision bounding boxes for all solid level geometry.
    ///
    /// Walls contribute one box per solid slice, so doorways and other openings
    /// are genuinely passable; `solid` props contribute their axis-aligned boxes,
    /// placed on the local walkable floor so a prop in an elevated room or a
    /// recessed region lands on the surface it was authored against. Floor
    /// regions whose height differs from the surrounding floor by more than a
    /// walkable step contribute a rim box per grid edge, so the vertical faces
    /// the mesh draws under a depression are solid to the player too.
    #[must_use]
    pub fn collision_aabbs(&self) -> Vec<WallAabb> {
        self.collision_aabbs_impl(false)
    }

    /// Item scenery collision excludes the legacy box when an explicit fixed
    /// shape supplies the actual geometry. Player boxes retain their contract.
    #[must_use]
    pub fn item_collision_aabbs(&self) -> Vec<WallAabb> {
        self.collision_aabbs_impl(true)
    }

    /// Use the supplied collision record as authoritative for Rapier scenery.
    /// Remove only exact copies of the typed open-rail safety curtain and the
    /// player boxes of props for which the item world installs a fixed shape.
    /// Compiled-only boxes and their order are otherwise preserved.
    pub(crate) fn item_collision_aabbs_from(&self, walls: &[WallAabb]) -> Vec<WallAabb> {
        if walls.is_empty()
            || (self.guardrails.is_empty()
                && !self.props.iter().any(PropDef::has_item_scenery_shape))
        {
            return walls.to_vec();
        }
        let mut replaced: Vec<_> = self
            .guardrails
            .iter()
            .flat_map(|rail| construction::rail_collision(rail, self))
            .map(|bounds| bounds.to_wall_aabb())
            .collect();
        let surfaces = LevelSurfaces::new(self);
        for prop in self
            .props
            .iter()
            .filter(|prop| prop.has_item_scenery_shape())
        {
            prop.push_solid_colliders(&surfaces, &mut replaced);
        }

        // PCL1 has no provenance tags. Do not infer identity by proximity;
        // an unmatched box must stay solid. Normalize signed zero only.
        let key = |wall: &WallAabb| {
            [
                wall.min_x,
                wall.min_y,
                wall.min_z,
                wall.max_x,
                wall.max_y,
                wall.max_z,
                wall.step_up,
            ]
            .map(|value| {
                let bits = value.to_bits();
                if bits == (-0.0_f32).to_bits() {
                    0
                } else {
                    bits
                }
            })
        };
        let mut matches = std::collections::BTreeMap::<_, [usize; 3]>::new();
        for wall in &replaced {
            let [replacement, _, _] = matches.entry(key(wall)).or_default();
            *replacement = replacement.saturating_add(1);
        }
        for wall in walls {
            if wall.oriented.is_none()
                && let Some([_, _, supplied]) = matches.get_mut(&key(wall))
            {
                *supplied = supplied.saturating_add(1);
            }
        }
        matches.retain(|_, [_, _, supplied]| *supplied != 0);
        if matches.is_empty() {
            return walls.to_vec();
        }

        // A real wall may coincide exactly with a synthetic box. Reserve all
        // known ordinary source occurrences before removing any replacements,
        // including when a caller has already supplied a filtered wall list.
        for wall in self.collision_aabbs() {
            if wall.oriented.is_none()
                && let Some([_, source, _]) = matches.get_mut(&key(&wall))
            {
                *source = source.saturating_add(1);
            }
        }
        for [replacement, source, supplied] in matches.values_mut() {
            let reserved = source.saturating_sub(*replacement);
            *replacement = (*replacement).min(supplied.saturating_sub(reserved));
        }
        walls
            .iter()
            .copied()
            .filter(|wall| {
                if wall.oriented.is_none()
                    && let Some([remaining, _, _]) = matches.get_mut(&key(wall))
                    && *remaining > 0
                {
                    *remaining = remaining.saturating_sub(1);
                    return false;
                }
                true
            })
            .collect()
    }

    fn collision_aabbs_impl(&self, explicit_fixed_shapes: bool) -> Vec<WallAabb> {
        let surfaces = LevelSurfaces::new(self);
        let mut aabbs = Vec::new();
        self.append_wall_colliders(&surfaces, &mut aabbs);
        let lanes = crate::engine::escalator::support_lanes(self, &surfaces);
        for (room_index, room) in surfaces.rooms().iter().enumerate() {
            let belts = || {
                lanes
                    .iter()
                    .filter(move |&&(owner, lane)| lane.cuts_deck_in(room_index, owner))
                    .map(|&(_, lane)| lane)
            };
            let mut previous = None;
            for grid in surfaces.floor_bands(
                room,
                belts().map(crate::engine::escalator::Lane::floor_cuts),
            ) {
                // Rims compare the actual walking support on either side. The
                // escalator pitch line becomes flush before the authored +3 m
                // deck. Using only the room floor here leaves a phantom curb.
                grid.push_region_rims_with_support(
                    |cell, x, z| surfaces.cell_height(room, cell, x, z),
                    |x, z| belts().find_map(|lane| lane.support_height_at(x, z)),
                    previous,
                    |area| {
                        belts().next().is_none()
                            && surfaces.ramp_in_cell(area).is_none()
                            && surfaces.stair_in_cell(room, area).is_none()
                    },
                    &mut aabbs,
                );
                previous = grid.xs.last_chunk::<2>().map(|&[x, _]| x);
            }
        }

        self.append_scenery_colliders(&surfaces, &mut aabbs, explicit_fixed_shapes);
        self.append_segment_colliders(&surfaces, &mut aabbs);
        aabbs
    }

    /// Canonical passage blockers for editors. The floor rims are deliberately
    /// absent: a candidate belt determines which rims remain after placement.
    pub(crate) fn placement_collision_aabbs(&self, surfaces: &LevelSurfaces<'_>) -> Vec<WallAabb> {
        let mut aabbs = Vec::new();
        self.append_wall_colliders(surfaces, &mut aabbs);
        self.append_scenery_colliders(surfaces, &mut aabbs, false);
        self.append_segment_colliders(surfaces, &mut aabbs);
        aabbs
    }

    /// Keep the oriented suffix separate from the ordinary PCL1 stream.
    /// This order is also used when admitting the companion record.
    fn append_segment_colliders(&self, surfaces: &LevelSurfaces<'_>, solids: &mut Vec<WallAabb>) {
        for wall in &self.wall_segments {
            if let Some(frame) = wall.frame() {
                solids.extend(
                    surfaces
                        .segment_slices(wall)
                        .iter()
                        .map(|slice| WallAabb::segment(frame, slice)),
                );
            }
        }
    }

    fn append_wall_colliders(&self, surfaces: &LevelSurfaces<'_>, aabbs: &mut Vec<WallAabb>) {
        for wall in &self.walls {
            let (origin_x, origin_z) = wall.length_origin();
            let (min_x, max_x) = (
                wall.x.min(wall.x + wall.width),
                wall.x.max(wall.x + wall.width),
            );
            let (min_z, max_z) = (
                wall.z.min(wall.z + wall.depth),
                wall.z.max(wall.z + wall.depth),
            );

            for slice in surfaces.wall_solid_slices(wall) {
                let (slice_width, slice_depth) = match wall.axis() {
                    WallAxis::X => (slice.end - slice.start, max_z - min_z),
                    WallAxis::Z => (max_x - min_x, slice.end - slice.start),
                };
                let (slice_x, slice_z) = match wall.axis() {
                    WallAxis::X => (origin_x + slice.start, min_z),
                    WallAxis::Z => (min_x, origin_z + slice.start),
                };
                aabbs.push(WallAabb::with_y(
                    slice_x,
                    slice.bottom,
                    slice_z,
                    slice_width,
                    slice.top - slice.bottom,
                    slice_depth,
                ));
            }

            // A glazed opening marked `solid` blocks the player: rendering
            // transparency and collision are independent, so the pane is a
            // thin slab on the wall's centre plane. `solid` without `glass` is
            // refused by validation (an invisible barrier is a wall).
            for opening in &wall.openings {
                if let Some(pane) = opening_glass_collider(wall, opening) {
                    aabbs.push(pane);
                }
            }
        }
    }

    fn append_scenery_colliders(
        &self,
        surfaces: &LevelSurfaces<'_>,
        aabbs: &mut Vec<WallAabb>,
        explicit_fixed_shapes: bool,
    ) {
        // Architectural solids: half walls, columns, archway piers and
        // spandrels and guardrails are real barriers, so they collide exactly
        // like a wall slice. Thresholds and baseboards are deliberately absent:
        // they are trim the player walks over.
        for boxed in self.architecture_solids() {
            aabbs.push(boxed.to_wall_aabb());
        }

        // Void wall / floor boxes: a `solid` box collides as its whole
        // authored volume, exactly like a solid prop's `size` box. A box that
        // encloses a walkable space is therefore a solid block; build a hollow
        // enclosure from thin slabs, or set `solid: false` for a sight-only
        // shell the player walks through.
        for piece in &self.void_walls {
            if !piece.solid {
                continue;
            }
            if let Some(boxed) = piece.resolved_box() {
                aabbs.push(boxed.to_wall_aabb());
            }
        }

        for prop in &self.props {
            if explicit_fixed_shapes && prop.has_fixed_physics_shape() {
                continue;
            }
            prop.push_solid_colliders(surfaces, aabbs);
        }
    }
}

/// The collision slab of a glazed opening that authors `solid`, if any.
///
/// The visible pane is a zero-thickness quad on the wall's centre plane; the
/// physical slab is [`OPENING_GLASS_THICKNESS_M`] thick around it, spanning the
/// opening's rectangle. An opening without `glass`, or with `solid: false`, is
/// the bare hole.
#[must_use]
fn opening_glass_collider(wall: &WallDef, opening: &WallOpeningDef) -> Option<WallAabb> {
    if !opening.solid {
        return None;
    }
    opening_glass_bounds(wall, opening)
}

/// Shared pane geometry for collision and sound, including non-colliding glass.
pub fn opening_glass_bounds(wall: &WallDef, opening: &WallOpeningDef) -> Option<WallAabb> {
    let _material = opening.glass_material()?;
    if !opening.offset.is_finite()
        || !opening.width.is_finite()
        || !opening.height.is_finite()
        || !opening.sill.is_finite()
        || opening.width <= 0.0
        || opening.height <= 0.0
    {
        return None;
    }
    let (min_x, max_x) = (
        wall.x.min(wall.x + wall.width),
        wall.x.max(wall.x + wall.width),
    );
    let (min_z, max_z) = (
        wall.z.min(wall.z + wall.depth),
        wall.z.max(wall.z + wall.depth),
    );
    let (origin_x, origin_z) = wall.length_origin();
    let bottom = opening.bottom(wall.y);
    let half_thickness = OPENING_GLASS_THICKNESS_M * 0.5;
    let (pane_x, pane_z, pane_w, pane_d) = match wall.axis() {
        WallAxis::X => (
            origin_x + opening.offset,
            f32::midpoint(min_z, max_z) - half_thickness,
            opening.width,
            OPENING_GLASS_THICKNESS_M,
        ),
        WallAxis::Z => (
            f32::midpoint(min_x, max_x) - half_thickness,
            origin_z + opening.offset,
            OPENING_GLASS_THICKNESS_M,
            opening.width,
        ),
    };
    Some(WallAabb::with_y(
        pane_x,
        bottom,
        pane_z,
        pane_w,
        opening.height,
        pane_d,
    ))
}

impl PropDef {
    /// Span barriers use small overlapping boxes following the same sheared
    /// baseline as the visible section. This closes slat gaps without leaving
    /// a full-height rectangular blocker above the low end of a ramp.
    pub(crate) fn push_solid_colliders(
        &self,
        surfaces: &LevelSurfaces<'_>,
        out: &mut Vec<WallAabb>,
    ) {
        if let Some(stock) = crate::engine::props::model_collision::stock(self) {
            let floor = surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0);
            let transform = self.placement_matrix(floor);
            out.extend(stock.iter().map(|part| part.player_box(&transform)));
            return;
        }
        let Some(span) = self.span else {
            if let Some(collider) = self.solid_collider(surfaces) {
                out.push(collider);
            }
            return;
        };
        if !self.solid || self.is_physics_movable() {
            return;
        }
        let size = self.size.unwrap_or(PROP_FALLBACK_SIZE);
        let length = span.length * self.scale;
        let rise = span.rise * self.scale;
        let depth = size[2] * self.scale;
        let height = size[1] * self.scale;
        if ![length, depth, height]
            .iter()
            .all(|value| value.is_finite() && *value > 0.0)
            || length > MAX_PROP_SPAN_LENGTH_M
            || !rise.is_finite()
        {
            return;
        }
        let base_y = surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0) + self.y;
        let (sin, cos) = self.rotation_degrees.to_radians().sin_cos();
        // A checked float-to-int conversion is unavailable in std; stepping a
        // bounded distance also avoids author-controlled allocation counts.
        let mut start = -length * 0.5;
        for _ in 0..128_u16 {
            if start >= length * 0.5 {
                break;
            }
            let end = (start + PROP_SPAN_COLLISION_STEP_M).min(length * 0.5);
            let centre = f32::midpoint(start, end);
            let bottom = base_y + (rise * start / length).min(rise * end / length) - 0.025;
            let top = base_y + (rise * start / length).max(rise * end / length) + height;
            let (half_x, half_z) = rotated_half_extents(
                (end - start).mul_add(0.5, 0.001),
                depth * 0.5,
                self.rotation_degrees,
            );
            let x = centre.mul_add(cos, self.x);
            let z = (-centre).mul_add(sin, self.z);
            out.push(WallAabb::with_y(
                x - half_x,
                bottom,
                z - half_z,
                half_x * 2.0,
                top - bottom,
                half_z * 2.0,
            ));
            start = end;
        }
    }

    /// The prop's collision box when it is solid, placed on its local floor.
    ///
    /// The axis-aligned envelope contains all eight local box corners after
    /// authored yaw, pitch, roll and scale. Negative Y remains intentional;
    /// the collider never grounds or otherwise changes the saved pose.
    #[must_use]
    fn solid_collider(&self, surfaces: &LevelSurfaces<'_>) -> Option<WallAabb> {
        if !self.solid || self.is_physics_movable() {
            return None;
        }
        self.placement_collider(surfaces)
    }

    /// The initial occupied box, independent of whether physics may move it.
    pub(crate) fn placement_collider(&self, surfaces: &LevelSurfaces<'_>) -> Option<WallAabb> {
        let size = self.resolved_size(PROP_FALLBACK_SIZE);
        if !size.iter().all(|v| v.is_finite() && *v > 0.0)
            || !self.x.is_finite()
            || !self.y.is_finite()
            || !self.z.is_finite()
        {
            return None;
        }
        let base_y = surfaces.floor_y_at(self.x, self.z).unwrap_or(0.0);
        let bounds = self.placement_bounds(base_y, self.size.unwrap_or(PROP_FALLBACK_SIZE));
        Some(WallAabb::with_y(
            bounds.min[0],
            bounds.min[1],
            bounds.min[2],
            bounds.max[0] - bounds.min[0],
            bounds.max[1] - bounds.min[1],
            bounds.max[2] - bounds.min[2],
        ))
    }

    fn has_item_scenery_shape(&self) -> bool {
        self.has_fixed_physics_shape()
            || crate::engine::props::model_collision::stock(self).is_some()
    }
}
