//! A stationary placement needs support across its footprint. The walking
//! controller deliberately accepts partial overhangs and can't answer this.
use super::{FloorRect, WalkableFloor, WalkableRegion, WalkableRoom};
use crate::engine::{collision::STEP_EPS, level::WallAxis};

const fn region_bounds(region: &WalkableRegion) -> (f32, f32, f32, f32) {
    (region.x0, region.x1, region.z0, region.z1)
}

impl WalkableRoom {
    /// Same precedence as point queries. Clip later regions and flights before
    /// crediting support, even if the contact would be invisible at all corners.
    fn flat_patches(&self, area: FloorRect, y: f32, mut cover: impl FnMut(FloorRect)) {
        let ramps = self
            .ramps
            .iter()
            .filter(|r| !r.overlay)
            .map(|r| r.surface.bounds());
        let flights = ramps
            .clone()
            .chain(self.stairs.iter().map(|s| s.surface.bounds()));
        if (self.floor_y - y).abs() <= STEP_EPS {
            area.visible_prisms(
                flights
                    .clone()
                    .chain(self.regions.iter().map(region_bounds)),
                &mut cover,
            );
        }
        for (i, region) in self.regions.iter().enumerate() {
            if (region.y - y).abs() <= STEP_EPS
                && let Some(patch) = area.intersection(FloorRect::new(region_bounds(region)))
            {
                let later = self
                    .regions
                    .iter()
                    .skip(i.saturating_add(1))
                    .map(region_bounds);
                patch.visible_prisms(flights.clone().chain(later), &mut cover);
            }
        }
        self.ramp_parts(area, |ramp, part| {
            if ramp.belt.is_none()
                && let Some(patch) = area.intersection(part.area)
                && (ramp.height_at(patch.x0, patch.z0) - y).abs() <= STEP_EPS
                && (ramp.height_at(patch.x1, patch.z1) - y).abs() <= STEP_EPS
            {
                cover(patch);
            }
        });
        self.stair_parts(area, |stair, part| {
            let Some(patch) = area.intersection(part.area) else {
                return;
            };
            let (start, end) = match stair.surface.axis() {
                WallAxis::X => (patch.x0, patch.x1),
                WallAxis::Z => (patch.z0, patch.z1),
            };
            let first = stair.surface.tread_beside(start, true);
            let last = stair.surface.tread_beside(end, false);
            if first == last && (stair.tread_height(first) - y).abs() <= STEP_EPS {
                patch.visible_prisms(ramps.clone(), &mut cover);
            }
        });
    }
}

impl WalkableFloor {
    pub(crate) fn fully_supports(&self, area: FloorRect, y: f32) -> bool {
        // Authoring and spawn admission only. Reject uncertain placements
        // rather than allocate unbounded fragments for interleaved strips.
        const MAX_GAPS: usize = 1024;
        if !(area.x0 < area.x1 && area.z0 < area.z1 && y.is_finite()) {
            return false;
        }
        let mut gaps = vec![area];
        let mut next = Vec::new();
        for room in &self.rooms {
            let Some(clip) = area.intersection(room.bounds()) else {
                continue;
            };
            room.flat_patches(clip, y, |patch| {
                if gaps.is_empty() || gaps.len() > MAX_GAPS {
                    return;
                }
                while let Some(gap) = gaps.pop() {
                    gap.subtract(patch, &mut next);
                }
                std::mem::swap(&mut gaps, &mut next);
            });
            if gaps.is_empty() {
                return true;
            }
            if gaps.len() > MAX_GAPS {
                return false;
            }
        }
        false
    }
}
