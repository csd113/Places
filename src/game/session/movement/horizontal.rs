//! Swept horizontal contact, step subdivision and ledge transitions.

use super::HorizontalMode;

use super::super::{
    CONTACT_EPS, EXIT_EYE_MARGIN, Game, PLAYER_STEP_HEIGHT, STEP_EPS, Vec2, Vec3, WADE_DEPTH,
    WATER_EXIT_EYE_CLEARANCE_M, WATER_EXIT_STEP_M,
};

/// What one horizontal sub-step resolved to.
#[derive(Debug, Clone, Copy, PartialEq)]
enum StepOutcome {
    /// The step is accepted onto `floor`; `dropped` marks a fall larger than a
    /// walkable step, which loses support at the end of the sweep.
    Accepted { floor: f32, dropped: bool },
    /// The step is refused.
    Refused,
    /// The step is accepted with no floor under it; walking loses support.
    Void,
}
/// Collision subdivision count and its exact floating point divisor.
///
/// The million-step ceiling preserves the existing cap, stays exactly
/// representable in f32 and fits every supported usize target. Non-finite
/// NaN displacements retain the float cast's zero-step fallback.
pub(in crate::game::session) fn horizontal_step_counts(
    distance: f32,
    max_step: f32,
) -> (usize, f32) {
    let divisor = (distance / max_step).ceil().clamp(1.0, 1_048_576.0);
    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Non-NaN counts are integral and clamped to 1..=1048576; Rust's float cast maps NaN to zero steps."
    )]
    let count = divisor as usize;
    (count, divisor)
}

impl Game {
    /// Moves the player horizontally with the sub-stepped collision rule of the
    /// given mode, updating `player_floor_y` and (while walking) the feet line.
    ///
    /// Walking keeps the historical step rule for *rises*: a rise larger than
    /// [`PLAYER_STEP_HEIGHT`] is refused, so a cliff, a wall and a tall
    /// obstacle stay impassable. A *drop* of any size is walked off instead of
    /// refused: the player crosses the boundary, loses support and falls from
    /// the ledge. Rises and drops reason about the highest support under the
    /// candidate — the rendered floor or a solid prop top — so walking on a
    /// table stays on the table and stepping off its edge is a real fall. The
    /// height applied while still supported is the walking surface: identical
    /// to the rendered floor on ramps, regions and room floors, but the line
    /// through a staircase's nosings rather than the individual treads.
    ///
    /// The step rule runs *per sub-step* (each at most half a player radius,
    /// 0.2 m): at the loader's maximum ramp slope a sub-step rises at most
    /// 0.4 m, and the loader bounds a staircase's riser by `PLAYER_STEP_HEIGHT`
    /// and its tread by `MIN_STAIR_TREAD_M`, so every legal slope and flight is
    /// climbable at any frame rate.
    pub(super) fn move_horizontal(
        &mut self,
        move_dir: Vec3,
        speed: f32,
        delta: f32,
        mode: HorizontalMode,
    ) {
        // Bound spatial segments independently of render timing; every segment
        // still performs a continuous hull cast before accepting a contact.
        let total_delta = Vec3::from_array(
            move_dir
                .normalize()
                .to_array()
                .map(|component| component * speed * delta),
        );
        let total_dist = total_delta.length();
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] requested displacement={total_delta:?} mode={mode:?} feet={} velocity_y={}",
                self.feet_y, self.vertical_velocity
            ));
        }
        let max_step = self.body_half() * 0.5;
        let (steps, step_count) = horizontal_step_counts(total_dist, max_step);
        let step_delta = Vec3::from_array(
            total_delta
                .to_array()
                .map(|component| component / step_count),
        );
        let previous = Vec2::new(self.player_position.x, self.player_position.z);
        let mut current_pos = previous;
        let mut current_floor = self.player_floor_y;
        let mut lost_support = false;
        // The airborne wall band follows the live foot height, which does not
        // change during a horizontal sweep: vertical motion runs after it.
        let mut live_feet = self.feet_y;
        let mut sweep_mode = mode;
        // The swimmer's leading edge is what touches a raised rim before the
        // body can cross it; the pressed-exit probe follows this direction.
        let step_dir = Vec2::new(step_delta.x, step_delta.z);

        for step in 0..steps {
            let foot_y = match sweep_mode {
                HorizontalMode::Walk => current_floor,
                HorizontalMode::Airborne | HorizontalMode::Swim { surface_y: _ } => live_feet,
            };
            if let Some(surface_y) = self.waterline_for_exit(sweep_mode, current_pos, live_feet) {
                self.note_pressed_water_exit(current_pos, step_dir, surface_y);
            }
            let raw = Vec2::new(current_pos.x + step_delta.x, current_pos.y + step_delta.z);
            let (trace, candidate, step_up) =
                self.horizontal_step_candidate(current_pos, raw, foot_y, sweep_mode);
            if let Some(step_y) = step_up {
                current_floor = step_y;
                live_feet = step_y;
            }
            // A depenetration deeper than the body radius is a teleport (the
            // centre was inside a box, or several boxes pushed at once): refuse
            // the step instead of snapping the player across the opening.
            if candidate.distance(raw) > self.body_half() + CONTACT_EPS {
                break;
            }
            let outcome = match sweep_mode {
                HorizontalMode::Walk => self.walk_step(current_floor, current_pos, candidate),
                HorizontalMode::Airborne => self.airborne_step(candidate, live_feet),
                HorizontalMode::Swim { surface_y } => self.swim_step(candidate, surface_y),
            };
            let prior_xz = current_pos;
            let prior_feet = live_feet;
            match outcome {
                StepOutcome::Accepted { floor, dropped } => {
                    current_pos = candidate;
                    if sweep_mode == HorizontalMode::Walk {
                        if dropped {
                            lost_support = true;
                            live_feet = current_floor;
                            sweep_mode = HorizontalMode::Airborne;
                        } else {
                            live_feet = floor;
                        }
                    }
                    current_floor = floor;
                }
                StepOutcome::Refused => break,
                StepOutcome::Void => {
                    current_pos = candidate;
                    if sweep_mode == HorizontalMode::Walk {
                        lost_support = true;
                        live_feet = current_floor;
                        sweep_mode = HorizontalMode::Airborne;
                    }
                }
            }
            self.record_horizontal_trigger_step(
                &trace,
                step_up,
                Vec3::new(prior_xz.x, prior_feet, prior_xz.y),
                Vec3::new(current_pos.x, live_feet, current_pos.y),
                (step, step_count),
            );
        }
        self.player_floor_y = current_floor;
        self.player_position.x = current_pos.x;
        self.player_position.z = current_pos.y;
        if matches!(mode, HorizontalMode::Walk) {
            if lost_support {
                // The feet left the floor this frame: fall from the ledge at
                // the eye line they had, never snap down to the floor below.
                self.grounded = false;
                self.vertical_velocity = 0.0;
                self.vertical_accumulator = 0.0;
                self.set_feet_y(live_feet);
            } else {
                // Maintain the grounded line regardless of pitch: the feet
                // stand on the walking surface and the eye follows.
                self.set_feet_y(self.player_floor_y);
            }
        }
    }

    fn record_horizontal_trigger_step(
        &mut self,
        trace: &crate::engine::collision::PlayerHullSweep,
        step_up: Option<f32>,
        from: Vec3,
        to: Vec3,
        (step, count): (usize, f32),
    ) {
        let offset = f64::from(u32::try_from(step).unwrap_or_default());
        let at = |fraction| (offset + f64::from(fraction)) / f64::from(count);
        if let Some(step_y) = step_up {
            self.trigger_trace
                .point(Vec3::new(from.x, step_y, from.z), at(0.0));
        } else if Vec2::new(to.x, to.z) == trace.end() {
            for &(position, fraction) in trace.contact_positions() {
                self.trigger_trace
                    .point(Vec3::new(position.x, from.y, position.y), at(fraction));
            }
            self.trigger_trace.point(to, at(trace.end_fraction()));
        }
        self.trigger_trace.point(to, at(1.0));
    }

    /// Swimming and deep wading can discover a real rim contact.
    fn waterline_for_exit(&self, mode: HorizontalMode, position: Vec2, feet: f32) -> Option<f32> {
        match mode {
            HorizontalMode::Swim { surface_y } => Some(surface_y),
            HorizontalMode::Walk => self
                .water
                .sample(position.x, position.y, feet)
                .filter(|water| water.swimming && water.surface_y - feet > WADE_DEPTH)
                .map(|water| water.surface_y),
            HorizontalMode::Airborne => None,
        }
    }

    fn horizontal_step_candidate(
        &self,
        from: Vec2,
        to: Vec2,
        feet: f32,
        mode: HorizontalMode,
    ) -> (crate::engine::collision::PlayerHullSweep, Vec2, Option<f32>) {
        let trace = self.resolve_horizontal_contact(from, to, feet, mode);
        let end = trace.end();
        let step_up = (mode == HorizontalMode::Walk
            && end.distance_squared(to) > 1.0e-10
            && to.distance_squared(from) > end.distance_squared(from) + 1.0e-10)
            .then(|| self.solid_step_height(from, to, feet))
            .flatten();
        let candidate = if step_up.is_some() {
            to
        } else if matches!(mode, HorizontalMode::Swim { surface_y: _ }) {
            // Keep near-plane clearance while changing stance at a rim.
            self.clear_swim_camera(end)
        } else {
            end
        };
        (trace, candidate, step_up)
    }

    /// Every mode sweeps the upright body at its physical feet.
    fn resolve_horizontal_contact(
        &self,
        from: Vec2,
        to: Vec2,
        foot_y: f32,
        mode: HorizontalMode,
    ) -> crate::engine::collision::PlayerHullSweep {
        let mut height = if matches!(mode, HorizontalMode::Swim { surface_y: _ }) {
            // A crouch switches the body immediately while the eye eases;
            // retain camera clearance until that animation completes.
            self.body_height()
                .max(self.eye_offset() + WATER_EXIT_EYE_CLEARANCE_M)
        } else {
            self.body_height()
        };
        if let HorizontalMode::Swim { surface_y } = mode
            && let Some(support) = self.pressed_exit_support
            && self.water_support_reachable(support, surface_y)
            && (self.player_position.y >= surface_y - EXIT_EYE_MARGIN
                || support <= surface_y + STEP_EPS)
        {
            // Keep the whole disc outside the exit edge while pulling up.
            // Otherwise a head below a raised floor can slip underneath its
            // lip, where the underside correctly prevents further ascent.
            height = height.max(2.0_f32.mul_add(CONTACT_EPS, support - foot_y));
        }
        crate::engine::collision::sweep_player_hull_path(
            &self.horizontal_world(),
            (from, to),
            (foot_y, height, self.body_half()),
            mode == HorizontalMode::Walk,
            self.world.player_barriers(),
        )
    }

    pub(in crate::game::session) fn horizontal_world(
        &self,
    ) -> crate::engine::collision::HorizontalWorld<'_> {
        crate::engine::collision::HorizontalWorld {
            index: &self.collision_index,
            walls: &self.walls,
            doors: self.world.door_colliders(),
            ceiling: &self.ceiling,
            floor: &self.floor,
            debug: self.movement_debug,
        }
    }

    /// A grounded step is an up/forward clearance test, never airborne
    /// depenetration. The upward path and destination must both fit, and all
    /// intersected solids must remain within the documented maximum height.
    fn solid_step_height(&self, from: Vec2, to: Vec2, feet: f32) -> Option<f32> {
        let mut top: Option<f32> = None;
        let mut too_tall = false;
        self.collision_index.for_each_disc(
            to.x,
            to.y,
            self.body_half() * std::f32::consts::SQRT_2,
            &self.walls,
            |wall| {
                if !crate::engine::collision::square_overlaps_wall(to, self.body_half(), wall)
                    || wall.max_y <= feet + CONTACT_EPS
                    || wall.min_y >= feet + self.body_height() - CONTACT_EPS
                {
                    return;
                }
                too_tall |= wall.max_y > feet + PLAYER_STEP_HEIGHT + STEP_EPS;
                top = Some(top.map_or(wall.max_y, |height| height.max(wall.max_y)));
            },
        );
        let accepted_top = top.filter(|_| !too_tall);
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] step_attempt from={from:?} to={to:?} feet={feet} maximum={PLAYER_STEP_HEIGHT} top={accepted_top:?} rejected_tall={too_tall}"
            ));
        }
        let step_top = accepted_top?;
        if [from, to].into_iter().any(|point| {
            self.head_limit_at(point.x, point.y, feet)
                .is_some_and(|limit| limit < step_top + self.body_height() - CONTACT_EPS)
        }) {
            if self.movement_debug {
                crate::engine::logging::warn("[movement] step_rejected reason=head_clearance");
            }
            return None;
        }
        let resolved = crate::engine::collision::sweep_player_hull_path(
            &self.horizontal_world(),
            (from, to),
            (step_top, self.body_height(), self.body_half()),
            false,
            self.world.player_barriers(),
        )
        .end();
        let accepted = resolved.distance_squared(to) <= 1e-10;
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] step_result accepted={accepted} top={step_top} resolved={resolved:?}"
            ));
        }
        accepted.then_some(step_top)
    }

    /// Resolves one walking sub-step through [`Self::walking_support_at`]:
    /// rises stay bounded by the step rule (a floor, a prop top or a wall
    /// within one walkable step is stepped onto), a drop of any size is
    /// accepted and reported as lost support. Unsupported space is crossable
    /// and starts a fall from the last supported height.
    fn walk_step(&self, current_surface: f32, previous: Vec2, candidate: Vec2) -> StepOutcome {
        match self.walking_support_at(candidate.x, candidate.y, current_surface) {
            Some(support)
                if !support.dropped
                    && self
                        .head_limit_at(candidate.x, candidate.y, support.surface_y)
                        .is_some_and(|limit| {
                            limit < support.surface_y + self.body_height() - CONTACT_EPS
                        }) =>
            {
                StepOutcome::Refused
            }
            Some(support) => {
                // A stair's pitch line can sit above its real tread. At the
                // foot, compare the drop against that tread, otherwise a legal
                // maximum-height riser plus one pitch sample starts a fall.
                // Only use it when the feet follow the walking surface: a prop
                // above the floor must still lose support at its own edge.
                let point = Vec2::new(previous.x, previous.y);
                let half = self.body_half() - CONTACT_EPS;
                let dropped = support.dropped
                    && !self
                        .floor
                        .walking_hull_support(point, half, current_surface + STEP_EPS)
                        .filter(|(height, _)| (*height - current_surface).abs() <= STEP_EPS)
                        .and_then(|_| {
                            self.floor
                                .hull_support(point, half, current_surface + STEP_EPS)
                        })
                        .is_some_and(|(height, _)| {
                            support.surface_y >= height - PLAYER_STEP_HEIGHT - STEP_EPS
                        });
                StepOutcome::Accepted {
                    floor: support.surface_y,
                    dropped,
                }
            }
            None if self.floor.height_at(candidate.x, candidate.y).is_some() => {
                StepOutcome::Refused
            }
            None => StepOutcome::Void,
        }
    }

    /// Resolves one airborne sub-step: a floor above the live feet refuses the
    /// step, the void and any lower floor are crossed.
    fn airborne_step(&self, candidate: Vec2, live_feet: f32) -> StepOutcome {
        if self
            .floor
            .height_below(
                candidate.x,
                candidate.y,
                live_feet + self.body_height() - CONTACT_EPS,
            )
            .is_some_and(|top| top > live_feet + CONTACT_EPS)
        {
            return StepOutcome::Refused;
        }
        match self
            .floor
            .height_below(candidate.x, candidate.y, live_feet + CONTACT_EPS)
        {
            Some(y) if y <= live_feet + STEP_EPS => StepOutcome::Accepted {
                floor: self
                    .floor
                    .walk_height_below(candidate.x, candidate.y, live_feet + CONTACT_EPS)
                    .unwrap_or(y),
                dropped: false,
            },
            Some(_) => StepOutcome::Refused,
            None => StepOutcome::Void,
        }
    }

    /// Resolves one swimming sub-step: any real walkable floor at or below the
    /// surface is reachable, and while the eye is near the surface a floor up
    /// to [`WATER_EXIT_STEP_M`] above it is too — that is the bounded step-up
    /// onto a pool deck. A higher floor is a ledge the swimmer cannot cross,
    /// the allowance never applies deep underwater, and the void is open water.
    ///
    /// Only the walkable floor is considered: a solid prop or wall is never a
    /// water exit, and the wall pass (which real solids always block) is what
    /// keeps a barrier at the water's edge solid.
    fn swim_step(&self, candidate: Vec2, surface_y: f32) -> StepOutcome {
        let ceiling = if self.player_position.y >= surface_y - EXIT_EYE_MARGIN {
            surface_y + WATER_EXIT_STEP_M
        } else {
            surface_y
        };
        match self.floor.walk_height_at(candidate.x, candidate.y) {
            Some(y) if y <= ceiling + STEP_EPS && y <= self.feet_y + CONTACT_EPS => {
                StepOutcome::Accepted {
                    floor: y,
                    dropped: false,
                }
            }
            Some(_) => StepOutcome::Refused,
            None => StepOutcome::Void,
        }
    }
}
