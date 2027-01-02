//! Ballistic contact times, vertical integration and landing.

use super::super::{CONTACT_EPS, GRAVITY, Game, ItemWorld, JUMP_VELOCITY, Vec2, Vec3};

/// What one fixed vertical substep resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VerticalStep {
    /// Still in the air; keep integrating.
    Airborne,
    /// Landed on the support; the rest of the frame's time is on the floor.
    Landed,
    /// The head hit the ceiling and the upward velocity is spent: surface the
    /// zeroed velocity to the frame boundary and let the fall resume next
    /// frame.
    Bumped,
}

fn vertical_contact_time(velocity: f32, gravity: f32, height: f32, delta: f32) -> f32 {
    let clearance = height.max(0.0);
    let impact_velocity = velocity
        .mul_add(velocity, -2.0 * gravity * clearance)
        .max(0.0)
        .sqrt();
    (2.0 * clearance / (velocity + impact_velocity)).clamp(0.0, delta)
}

fn cap_trace_peak(
    peak: Option<(f32, f32)>,
    ceiling: Option<f32>,
    start: f32,
    height: f32,
    velocity: f32,
    gravity: f32,
    delta: f32,
) -> Option<(f32, f32)> {
    let Some(limit) = ceiling else {
        return peak;
    };
    peak.map(|(time, y)| {
        if y + height > limit - CONTACT_EPS {
            let cap = (limit - height - CONTACT_EPS).max(start);
            (
                vertical_contact_time(velocity, gravity, cap - start, delta),
                cap,
            )
        } else {
            (time, y)
        }
    })
}

impl Game {
    /// Vertical step for a grounded or airborne player: the grounded snap, a
    /// launch on a fresh Jump press, and bounded-interval gravity integration
    /// while airborne.
    pub(super) fn land_vertical(&mut self, jump_pressed: bool, items: Option<&ItemWorld>) {
        if self.grounded {
            self.refresh_command_support(items);
        }
        if self.grounded {
            self.set_feet_y(self.player_floor_y);
            self.vertical_velocity = 0.0;
            self.vertical_accumulator = 0.0;
            if !jump_pressed {
                return;
            }
            self.vertical_velocity = JUMP_VELOCITY;
            self.grounded = false;
        }

        self.vertical_accumulator = 0.0;
        let _vertical_step =
            self.integrate_vertical_motion(self.sim_delta_seconds, GRAVITY, items, false);
    }

    /// Advances the airborne player through one bounded simulation interval.
    ///
    /// The feet are the integrated coordinate; the rendered eye is always
    /// `feet + eye_offset_current`. The position uses the average of the
    /// substep's start and end velocities (the trapezoidal form), which
    /// reproduces the exact ballistic parabola at every substep boundary: the
    /// apex is therefore frame-rate independent rather than depending on where
    /// a frame boundary lands.
    ///
    /// Ceiling impact time is solved against room planes and overhead solids,
    /// consuming the incoming upward velocity and applying gravity for the
    /// remaining interval. Landing checks the highest support beneath the
    /// body footprint, including a prop edge touched by the disc.
    ///
    /// Returns what the substep resolved to: still airborne, landed, or a
    /// ceiling bump.
    pub(super) fn integrate_vertical_with_gravity(
        &mut self,
        delta: f32,
        gravity: f32,
        items: Option<&ItemWorld>,
    ) -> VerticalStep {
        self.integrate_vertical_motion(delta, gravity, items, true)
    }

    fn integrate_vertical_motion(
        &mut self,
        delta: f32,
        gravity: f32,
        items: Option<&ItemWorld>,
        resolve_item_ceiling: bool,
    ) -> VerticalStep {
        let height = self.body_height();
        let start_feet = self.feet_y;
        let initial_velocity = self.vertical_velocity;
        let next_velocity = gravity.mul_add(-delta, initial_velocity);
        let rise = f32::midpoint(initial_velocity, next_velocity) * delta;
        let (peak_rise, mut peak) = if initial_velocity > 0.0 && next_velocity < 0.0 {
            let height_gain = initial_velocity * initial_velocity / (2.0 * gravity);
            (
                height_gain,
                Some((initial_velocity / gravity, start_feet + height_gain)),
            )
        } else {
            (rise.max(0.0), None)
        };
        let vertical_origin = self.trigger_feet();
        let item_ceiling = (resolve_item_ceiling && initial_velocity > 0.0)
            .then(|| self.rising_item_head_limit(items, peak_rise))
            .flatten();
        self.vertical_velocity = next_velocity;
        let mut feet = self.feet_y + rise;
        let mut bumped = false;

        // Ceiling and overhead boxes: the top of the head (`feet + height`) is
        // what bumps, and the upward velocity is consumed by the impact instead
        // of being applied again. Clamping a hair under the limit keeps the
        // horizontal pass from re-reading the same box as a wall at the
        // contact plane.
        if initial_velocity > 0.0
            && let Some(limit) = self
                .head_limit(start_feet)
                .into_iter()
                .chain(item_ceiling)
                .min_by(f32::total_cmp)
            && start_feet + height <= limit + CONTACT_EPS
            && start_feet + peak_rise + height > limit - CONTACT_EPS
        {
            let contact_feet = limit - height - CONTACT_EPS;
            let impact_time =
                vertical_contact_time(initial_velocity, gravity, contact_feet - start_feet, delta);
            let remaining = delta - impact_time;
            peak = Some((impact_time, contact_feet.max(start_feet)));
            self.vertical_velocity = -gravity * remaining;
            feet = (-0.5 * gravity * remaining).mul_add(remaining, contact_feet);
            bumped = true;
            self.ceiling_contact_this_frame = true;
            if self.movement_debug {
                crate::engine::logging::warn(format_args!(
                    "[movement] ceiling_hit limit={limit} initial_feet={start_feet} impact_time={impact_time} final_feet={feet} normal=(0,-1,0) velocity_y={}",
                    self.vertical_velocity
                ));
            }
        }
        // Land movement still resolves prop contacts after the whole
        // command. Bound only an intermediate height the later chord cannot see.
        if !resolve_item_ceiling && let Some((_, peak_y)) = peak {
            let trace_ceiling = self.rising_item_head_limit(items, (peak_y - start_feet).max(0.0));
            peak = cap_trace_peak(
                peak,
                trace_ceiling,
                start_feet,
                height,
                initial_velocity,
                gravity,
                delta,
            );
        }
        self.set_feet_y(feet);

        // Landing: only while descending, on the highest support under the
        // body that is at or below the feet at the substep's start. Only an
        // empty-floor world has a fallback Y=0 plane; an authored room's open
        // edge never acquires invisible support.
        if self.vertical_velocity <= 0.0
            && let Some(support) =
                self.support_at(self.player_position.x, self.player_position.z, start_feet)
            && feet <= support + CONTACT_EPS
        {
            self.trigger_trace
                .vertical(vertical_origin, peak, support, delta);
            return self.land_on_support(start_feet, feet, support);
        }
        self.trigger_trace
            .vertical(vertical_origin, peak, feet, delta);
        if bumped {
            VerticalStep::Bumped
        } else {
            VerticalStep::Airborne
        }
    }

    fn land_on_support(&mut self, start_feet: f32, feet: f32, support: f32) -> VerticalStep {
        self.set_feet_y(support);
        self.player_floor_y = support;
        let normal = self
            .floor
            .hull_support(
                Vec2::new(self.player_position.x, self.player_position.z),
                self.body_half() - CONTACT_EPS,
                support + CONTACT_EPS,
            )
            .filter(|surface| (surface.0 - support).abs() <= CONTACT_EPS)
            .map_or(Vec3::Y, |surface| surface.1);
        if normal.y < 0.7 {
            let velocity = Vec3::new(
                self.horizontal_velocity.x,
                self.vertical_velocity,
                self.horizontal_velocity.y,
            );
            let into = velocity.dot(normal).min(0.0);
            self.horizontal_velocity = Vec2::new(
                normal.x.mul_add(-into, velocity.x),
                normal.z.mul_add(-into, velocity.z),
            );
            self.vertical_velocity = normal.y.mul_add(-into, velocity.y);
            self.grounded = false;
            return VerticalStep::Airborne;
        }
        self.vertical_velocity = 0.0;
        self.grounded = true;
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] support_hit height={support} initial_feet={start_feet} final_feet={feet} normal=(0,1,0) classification=floor"
            ));
        }
        VerticalStep::Landed
    }
}
