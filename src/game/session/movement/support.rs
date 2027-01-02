//! Clearance, walkable support and recovery from spawn overlaps.

use super::super::{
    CONTACT_EPS, CollisionIndex, Game, PLAYER_HEIGHT, PLAYER_STEP_HEIGHT, STEP_EPS, Vec2, Vec3,
    WallAabb,
};

fn player_support_top(
    index: &CollisionIndex,
    point: Vec2,
    half: f32,
    max_top: f32,
    rim_max: f32,
    walls: &[WallAabb],
) -> Option<f32> {
    let mut highest: Option<f32> = None;
    index.for_each_disc(
        point.x,
        point.y,
        half * std::f32::consts::SQRT_2,
        walls,
        |wall| {
            if wall.max_y <= max_top
                && (wall.step_up <= 0.0 || wall.max_y <= rim_max)
                && crate::engine::collision::square_overlaps_wall(point, half, wall)
            {
                highest = Some(highest.map_or(wall.max_y, |height| height.max(wall.max_y)));
            }
        },
    );
    highest
}

/// The walking support under one candidate position, relative to the surface
/// currently underfoot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::game::session) struct WalkSupport {
    /// World Y of the surface the foot lands on: the walking floor or a solid
    /// top, whichever is higher.
    pub(in crate::game::session) surface_y: f32,
    pub(in crate::game::session) escalator: Option<usize>,
    /// True when the surface is more than a walkable step below
    /// `current_surface`: the step is accepted and loses support at the end of
    /// the sweep (the existing ledge fall).
    pub(in crate::game::session) dropped: bool,
}

impl Game {
    /// The lowest overhead limit above `feet`: the room ceiling or a box
    /// underside (a door header, a window frame, a prop), whichever is lower.
    pub(super) fn head_limit(&self, feet: f32) -> Option<f32> {
        self.head_limit_at(self.player_position.x, self.player_position.z, feet)
    }

    /// Samples overhead clearance at a candidate before committing a step.
    pub(super) fn head_limit_at(&self, x: f32, z: f32, feet: f32) -> Option<f32> {
        self.head_limit_for(x, z, feet, self.body_half())
    }

    pub(in crate::game::session) fn head_limit_for(
        &self,
        x: f32,
        z: f32,
        feet: f32,
        half: f32,
    ) -> Option<f32> {
        let ceiling = self
            .ceiling
            .ceiling_above_hull(x, z, half - CONTACT_EPS, feet);
        // A tangent side wall is contact, not an overhead obstruction.
        let point = Vec2::new(x, z);
        let mut underside: Option<f32> = None;
        self.collision_index.for_each_disc(
            x,
            z,
            half * std::f32::consts::SQRT_2,
            &self.walls,
            |wall| {
                if wall.min_y > feet + CONTACT_EPS
                    && crate::engine::collision::square_overlaps_wall(
                        point,
                        half - CONTACT_EPS,
                        wall,
                    )
                {
                    underside = Some(underside.map_or(wall.min_y, |height| height.min(wall.min_y)));
                }
            },
        );
        let door_underside = self
            .world
            .door_colliders()
            .iter()
            .filter(|door| {
                door.hinge_y > feet + CONTACT_EPS
                    && crate::engine::collision::square_overlaps_door(
                        point,
                        half - CONTACT_EPS,
                        door,
                    )
            })
            .map(|door| door.hinge_y)
            .min_by(f32::total_cmp);
        // Keep the established ladder clearance reference during attachment.
        // Swimming uses the same physical feet/head clearance as walking.
        let floor_reference = if self.climbing.is_some() {
            feet.max(self.player_position.y)
        } else {
            feet
        };
        let floor_underside = self.floor.lowest_room_underside_hull(
            Vec2::new(x, z),
            half - CONTACT_EPS,
            floor_reference,
        );
        [ceiling, underside, door_underside, floor_underside]
            .into_iter()
            .flatten()
            .min_by(f32::total_cmp)
    }

    /// True when a body of `height` whose feet stand at `feet` fits under the
    /// local ceiling and overhead boxes.
    pub(super) fn head_clear_for(&self, feet: f32, height: f32) -> bool {
        self.head_limit(feet)
            .is_none_or(|limit| limit >= feet + height - CONTACT_EPS)
    }

    /// The highest support at `(x, z)` at or below `max_top`: the rendered
    /// floor or a solid prop/architecture top. Worlds with no floor data retain
    /// the legacy Y=0 plane; authored worlds have no off-room support.
    ///
    /// Landing resolves against the *rendered* floor (`height_at`), not the
    /// staircase pitch line: a falling player lands on the tread underfoot.
    /// The pitch line is a grounded walking surface, applied only while the
    /// player is actually walking, so an airborne player is never pulled up
    /// onto a staircase.
    ///
    /// Landing never uses the walking step allowance: a top above the start
    /// feet would pull the player up through a solid rather than catch a fall.
    pub(in crate::game::session) fn support_at(&self, x: f32, z: f32, max_top: f32) -> Option<f32> {
        // A floor above the reference is not a support: the feet would be
        // snapping *up* through it.
        let floor = self
            .floor
            .hull_support(
                Vec2::new(x, z),
                self.body_half() - CONTACT_EPS,
                max_top + CONTACT_EPS,
            )
            .map(|support| support.0);
        let ceiling_top = self.ceiling.surface_below_hull(
            Vec2::new(x, z),
            self.body_half() - CONTACT_EPS,
            max_top + CONTACT_EPS,
        );
        let support_floor = match (floor, ceiling_top) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        // The shared top query includes the walking allowance. Landing must
        // only select a surface actually crossed by the descending feet.
        let mut top = player_support_top(
            &self.collision_index,
            Vec2::new(x, z),
            self.body_half() - CONTACT_EPS,
            max_top + CONTACT_EPS,
            max_top + CONTACT_EPS,
            &self.walls,
        );
        for door in self.world.door_colliders() {
            let height = door.hinge_y + door.height;
            if height <= max_top + CONTACT_EPS
                && door.overlaps_disc(x, z, self.body_half() - CONTACT_EPS)
            {
                top = Some(top.map_or(height, |current| current.max(height)));
            }
        }
        match (support_floor, top) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => {
                if self.floor.is_empty() && max_top >= -STEP_EPS {
                    Some(0.0)
                } else {
                    None
                }
            }
        }
    }

    /// The walking support at `(x, z)` relative to the surface currently
    /// underfoot: the rendered walkable floor or a solid prop/architecture
    /// top, whichever is higher, within the walking step allowance.
    ///
    /// A support above `current_surface + PLAYER_STEP_HEIGHT + STEP_EPS` is out
    /// of reach and returns `None` (the caller refuses the step: a cliff, a
    /// wall or a table side). Anything at or below is returned; one more than
    /// a step below `current_surface` is marked `dropped`, which switches the
    /// remaining sweep to airborne collision. Outside every room with no solid
    /// top underfoot the query returns `None` (no
    /// invisible world floor appears under a walking player).
    ///
    /// The returned surface is the *walking* surface: on a staircase it is the
    /// pitch line through the nosings, everywhere else the rendered surface.
    /// A solid top always wins when it is higher, so a player on a table walks
    /// on the table, never on the room floor beneath it.
    pub(super) fn walking_support_at(
        &self,
        x: f32,
        z: f32,
        current_surface: f32,
    ) -> Option<WalkSupport> {
        self.walking_support_for(x, z, current_surface, self.body_half())
    }

    pub(in crate::game::session) fn walking_support_for(
        &self,
        x: f32,
        z: f32,
        current_surface: f32,
        half: f32,
    ) -> Option<WalkSupport> {
        let floor_ceiling = current_surface + PLAYER_STEP_HEIGHT + STEP_EPS;
        let floor = self.floor.walking_hull_support_with_belt(
            Vec2::new(x, z),
            half - CONTACT_EPS,
            floor_ceiling,
        );
        let ceiling_top =
            self.ceiling
                .surface_below_hull(Vec2::new(x, z), half - CONTACT_EPS, floor_ceiling);
        let top = player_support_top(
            &self.collision_index,
            Vec2::new(x, z),
            half - CONTACT_EPS,
            floor_ceiling,
            current_surface + CONTACT_EPS,
            &self.walls,
        );
        let cabin = crate::engine::elevator::cabin_support(
            self.world.elevators(),
            Vec2::new(x, z),
            floor_ceiling,
        );
        let solid_support = [ceiling_top, top, cabin]
            .into_iter()
            .flatten()
            .max_by(f32::total_cmp);
        let (surface_y, escalator) = match (floor, solid_support) {
            (Some((floor_y, _)), Some(solid_y)) if solid_y > floor_y => (solid_y, None),
            (Some(floor_support), _) => floor_support,
            (None, Some(solid_y)) => (solid_y, None),
            (None, None) => return None,
        };
        Some(WalkSupport {
            surface_y,
            escalator,
            dropped: surface_y < current_surface - PLAYER_STEP_HEIGHT - STEP_EPS,
        })
    }

    /// Separate placement recovery, used only at spawn/reset. Ordinary
    /// movement never searches for a distant escape position. Candidates are
    /// actual solid faces and the closest fully clear one wins deterministically.
    /// Recovery is capped at two standing heights (3.6 m), even for corrupt
    /// placements; a deeply enclosed spawn cannot become an unbounded teleport.
    pub(in crate::game::session) fn recover_spawn_overlap(&mut self) {
        let origin = Vec3::new(self.player_position.x, self.feet_y, self.player_position.z);
        if self.body_fits_at(origin) {
            return;
        }
        let mut candidates = Vec::new();
        let horizontal = crate::engine::collision::resolve_airborne_player_collision_with_doors(
            &self.collision_index,
            (Vec2::new(origin.x, origin.z), Vec2::new(origin.x, origin.z)),
            self.body_half(),
            origin.y,
            self.body_height(),
            &self.walls,
            self.world.door_colliders(),
        );
        candidates.push(Vec3::new(horizontal.x, origin.y, horizontal.y));
        for door in self.world.door_colliders() {
            if door.overlaps_body_y(origin.y, self.body_height())
                && let Some((x, z)) =
                    door.depenetrate(origin.x, origin.z, self.body_half() + CONTACT_EPS)
            {
                candidates.push(Vec3::new(x, origin.y, z));
            }
        }
        let plan = Vec2::new(origin.x, origin.z);
        for wall in self.walls.iter() {
            if wall.max_y <= origin.y + CONTACT_EPS
                || wall.min_y >= origin.y + self.body_height() - CONTACT_EPS
                || !crate::engine::collision::square_overlaps_wall(
                    plan,
                    self.body_half() - CONTACT_EPS,
                    wall,
                )
            {
                continue;
            }
            wall.square_exits(plan, self.body_half() + CONTACT_EPS, |point| {
                candidates.push(Vec3::new(point.x, origin.y, point.y));
            });
            candidates.push(Vec3::new(origin.x, wall.max_y + CONTACT_EPS, origin.z));
            candidates.push(Vec3::new(
                origin.x,
                wall.min_y - self.body_height() - CONTACT_EPS,
                origin.z,
            ));
        }
        self.spawn_surface_candidates(origin, &mut candidates);
        let limit = PLAYER_HEIGHT * 2.0;
        let recovered = candidates
            .into_iter()
            .filter(|candidate| {
                candidate.distance_squared(origin) <= limit * limit && self.body_fits_at(*candidate)
            })
            .min_by(|a, b| {
                a.distance_squared(origin)
                    .total_cmp(&b.distance_squared(origin))
            });
        if let Some(position) = recovered {
            if self.movement_debug {
                crate::engine::logging::warn(format_args!(
                    "[movement] spawn_recovery initial={origin:?} final={position:?} maximum={limit}"
                ));
            }
            self.player_position.x = position.x;
            self.player_position.z = position.z;
            self.set_feet_y(position.y);
        } else {
            crate::engine::logging::warn_once(
                "movement_invalid_spawn",
                "[movement] no clear spawn recovery within 3.6 m; correct the level spawn",
            );
        }
    }

    /// Vertical escape candidates belong only to explicit spawn recovery.
    fn spawn_surface_candidates(&self, origin: Vec3, candidates: &mut Vec<Vec3>) {
        if let Some(floor) = self
            .floor
            .hull_support(
                Vec2::new(origin.x, origin.z),
                self.body_half() - CONTACT_EPS,
                origin.y + self.body_height(),
            )
            .map(|support| support.0)
        {
            candidates.push(Vec3::new(origin.x, floor, origin.z));
        }
        if let Some(ceiling) = self.head_limit(origin.y) {
            candidates.push(Vec3::new(
                origin.x,
                ceiling - self.body_height() - CONTACT_EPS,
                origin.z,
            ));
        }
        self.ceiling.for_each_hull_contact(
            Vec2::new(origin.x, origin.z),
            self.body_half() - CONTACT_EPS,
            origin.y,
            self.body_height(),
            |[low, high]| {
                candidates.push(Vec3::new(origin.x, high + CONTACT_EPS, origin.z));
                candidates.push(Vec3::new(
                    origin.x,
                    low - self.body_height() - CONTACT_EPS,
                    origin.z,
                ));
            },
        );
    }

    fn body_fits_at(&self, feet: Vec3) -> bool {
        self.body_fits_with_height(feet, self.body_height())
    }

    pub(in crate::game::session) fn body_fits_with_height(&self, feet: Vec3, height: f32) -> bool {
        self.body_fits_for(feet, height, self.body_half())
    }

    pub(in crate::game) fn body_fits_for(&self, feet: Vec3, height: f32, half: f32) -> bool {
        let mut clear = !self.world.player_barriers().iter().any(|wall| {
            wall.max_y > feet.y + CONTACT_EPS
                && wall.min_y < feet.y + height - CONTACT_EPS
                && crate::engine::collision::square_overlaps_wall(
                    Vec2::new(feet.x, feet.z),
                    half - CONTACT_EPS,
                    wall,
                )
        });
        self.ceiling.for_each_hull_contact(
            Vec2::new(feet.x, feet.z),
            half - CONTACT_EPS,
            feet.y,
            height,
            |_| clear = false,
        );
        self.collision_index.for_each_disc(
            feet.x,
            feet.z,
            half * std::f32::consts::SQRT_2,
            &self.walls,
            |wall| {
                if wall.max_y > feet.y + CONTACT_EPS
                    && wall.min_y < feet.y + height - CONTACT_EPS
                    && crate::engine::collision::square_overlaps_wall(
                        Vec2::new(feet.x, feet.z),
                        half - CONTACT_EPS,
                        wall,
                    )
                {
                    clear = false;
                }
            },
        );
        clear
            && !self.world.door_colliders().iter().any(|door| {
                door.overlaps_body_y(feet.y, height)
                    && crate::engine::collision::square_overlaps_door(
                        Vec2::new(feet.x, feet.z),
                        half - CONTACT_EPS,
                        door,
                    )
            })
            && self
                .head_limit_for(feet.x, feet.z, feet.y, half)
                .is_none_or(|ceiling| ceiling >= feet.y + height - CONTACT_EPS)
            && self
                .floor
                .hull_support(
                    Vec2::new(feet.x, feet.z),
                    half - CONTACT_EPS,
                    feet.y + height - CONTACT_EPS,
                )
                .is_none_or(|floor| floor.0 <= feet.y + CONTACT_EPS)
    }

    /// Ground is a current supporting surface, never a cached collision flag.
    /// Only numerical contact tolerance may be corrected here; steps and spawn
    /// recovery have separate, explicitly bounded paths.
    pub(in crate::game::session) fn refresh_ground_support(&mut self) {
        let was_grounded = self.grounded;
        let x = self.player_position.x;
        let z = self.player_position.z;
        let support = self
            .walking_support_at(x, z, self.feet_y)
            .map(|support| support.surface_y)
            .filter(|height| (height - self.feet_y).abs() <= CONTACT_EPS)
            .or_else(|| {
                self.floor
                    .walk_height_below(x, z, self.feet_y + CONTACT_EPS)
                    .filter(|height| (height - self.feet_y).abs() <= CONTACT_EPS)
            })
            .or_else(|| self.support_at(x, z, self.feet_y));
        let walkable = self
            .floor
            .hull_support(
                Vec2::new(x, z),
                self.body_half() - CONTACT_EPS,
                self.feet_y + CONTACT_EPS,
            )
            .filter(|surface| (surface.0 - self.feet_y).abs() <= 0.05)
            .is_none_or(|surface| surface.1.y >= 0.7);
        self.grounded = self.vertical_velocity <= 0.0
            && walkable
            && support.is_some_and(|height| {
                self.feet_y - height >= -CONTACT_EPS && self.feet_y - height <= 0.05
            })
            && self.head_clear_for(self.feet_y, self.body_height());
        if self.movement_debug && was_grounded != self.grounded {
            crate::engine::logging::warn(format_args!(
                "[movement] grounded_transition {was_grounded}->{} support={support:?} feet={} velocity_y={}",
                self.grounded, self.feet_y, self.vertical_velocity
            ));
        }
        if self.grounded {
            if let Some(height) = support {
                self.player_floor_y = height;
                self.set_feet_y(height);
            }
            self.vertical_velocity = 0.0;
        }
    }
}
