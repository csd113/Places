//! Independent water locomotion inspired by the Source SDK 2013 singleplayer
//! behavior pinned in the stage 3 report. No SDK implementation is included.
//! Land acceleration, air control and stance ownership stay in `game`.
use super::super::{
    CONTACT_EPS, EXIT_PRESS_MARGIN_M, EXIT_PRESS_PROBE_M, Game, InputState, PLAYER_STEP_HEIGHT,
    STEP_EPS, Settings, WATER_EXIT_EYE_CLEARANCE_M, WATER_EXIT_STEP_M, WaterSample,
};
use super::{HorizontalMode, WaterExit};
use crate::engine::physics::{GRAVITY, ItemWorld, PlayerContext};
use crate::game::input::Control;
use glam::{Vec2, Vec3};

const WATER_FRICTION: f32 = 4.0;
const WATER_ACCELERATION: f32 = 10.0;
// Retain the existing 2.4 m/s swim cap with the new 3.75 m/s land default.
const WATER_SPEED_FACTOR: f32 = 0.64;
// Scale Source's 72-unit standing hull to Places' 1.8 m body.
const SOURCE_METRES: f32 = 1.8 / 72.0;
const IDLE_SINK_SPEED: f32 = 60.0 * SOURCE_METRES;
const JUMP_RISE_SPEED: f32 = 100.0 * SOURCE_METRES;
const EXIT_FORWARD_SPEED: f32 = 50.0 * SOURCE_METRES;

impl Game {
    /// Source-style feet/waist/eye classification using the live stance.
    #[must_use]
    pub fn water_depth_level(&self) -> u8 {
        let wet = |y| {
            self.water
                .sample(self.player_position.x, self.player_position.z, y)
                .is_some_and(|sample| sample.swimming && y >= sample.bottom_y)
        };
        if !wet(self.feet_y + SOURCE_METRES) {
            return 0;
        }
        if !wet(self.body_height().mul_add(0.5, self.feet_y)) {
            return 1;
        }
        if !wet(self.player_position.y) {
            return 2;
        }
        3
    }

    pub(in crate::game::session) fn deep_water_under(&self, sample: Option<WaterSample>) -> bool {
        sample.is_some_and(|water| {
            water.swimming
                && self.body_height().mul_add(0.5, self.feet_y) <= water.surface_y
                && self.body_height().mul_add(0.5, self.feet_y) >= water.bottom_y
        })
    }

    /// Five body-footprint samples ease currents across banks and split volumes.
    /// The same last-authored membership rule serves the object column sampler.
    pub(in crate::game) fn player_fluid_velocity(&self) -> Vec2 {
        let mut flow = Vec2::ZERO;
        for (dx, dz) in [
            (0.0, 0.0),
            (self.body_half(), 0.0),
            (-self.body_half(), 0.0),
            (0.0, self.body_half()),
            (0.0, -self.body_half()),
        ] {
            if let Some(water) = self
                .water
                .sample(
                    self.player_position.x + dx,
                    self.player_position.z + dz,
                    self.feet_y,
                )
                .filter(|water| water.swimming && self.feet_y >= water.bottom_y - CONTACT_EPS)
            {
                flow = Vec2::new(
                    water.flow[0].mul_add(0.2, flow.x),
                    water.flow[1].mul_add(0.2, flow.y),
                );
            }
        }
        flow
    }

    pub(super) fn player_immersion(&self) -> f32 {
        self.water
            .sample(self.player_position.x, self.player_position.z, self.feet_y)
            .filter(|water| water.swimming)
            .map_or(0.0, |water| {
                ((water.surface_y - self.feet_y) / self.body_height()).clamp(0.0, 1.0)
            })
    }

    /// Friction precedes bounded acceleration in the full 3D fluid frame.
    /// Looking up amplifies forward ascent; looking down and moving dives.
    pub(super) fn water_velocity(&mut self, input: &InputState, settings: &Settings, delta: f32) {
        let axis = |positive, negative| {
            f32::from(u8::from(input.is_held(positive)))
                - f32::from(u8::from(input.is_held(negative)))
        };
        let forward_axis = axis(Control::MoveForward, Control::MoveBackward);
        let side_axis = axis(Control::StrafeRight, Control::StrafeLeft);
        let (yaw_sin, yaw_cos) = self.player_yaw.sin_cos();
        let (pitch_sin, pitch_cos) = self.player_pitch.sin_cos();
        let forward = Vec3::new(yaw_sin * pitch_cos, pitch_sin, -yaw_cos * pitch_cos);
        let right = Vec3::new(yaw_cos, 0.0, yaw_sin);
        let mut wish = Vec3::new(
            forward.x.mul_add(forward_axis, right.x * side_axis) * self.walk_speed(settings),
            forward.y * forward_axis * self.walk_speed(settings),
            forward.z.mul_add(forward_axis, right.z * side_axis) * self.walk_speed(settings),
        );
        if input.is_held(Control::Jump) {
            wish.y += self.walk_speed(settings);
            self.vertical_velocity = JUMP_RISE_SPEED;
        } else if forward_axis == 0.0 && side_axis == 0.0 {
            wish.y -= IDLE_SINK_SPEED;
        } else {
            wish.y += (forward_axis * self.walk_speed(settings) * pitch_sin * 2.0)
                .clamp(0.0, self.walk_speed(settings));
        }
        let wish_speed = wish.length().min(self.walk_speed(settings)) * WATER_SPEED_FACTOR;
        let fluid = self.player_fluid_velocity();
        let mut relative = Vec3::new(
            self.horizontal_velocity.x - fluid.x,
            self.vertical_velocity,
            self.horizontal_velocity.y - fluid.y,
        );
        relative = Vec3::from_array(
            relative
                .to_array()
                .map(|component| component * WATER_FRICTION.mul_add(-delta, 1.0).max(0.0)),
        );
        // Directional acceleration preserves authority along a bank when a
        // perpendicular current is physically blocked. Straight-line response
        // retains the reference rates; transverse pressure cannot consume the
        // swimmer's whole acceleration budget.
        let direction = wish.normalize_or_zero();
        let add = (wish_speed - relative.dot(direction)).max(0.0);
        let acceleration = add.min(WATER_ACCELERATION * wish_speed * delta);
        relative = Vec3::new(
            direction.x.mul_add(acceleration, relative.x),
            direction.y.mul_add(acceleration, relative.y),
            direction.z.mul_add(acceleration, relative.z),
        );
        self.horizontal_velocity = Vec2::new(relative.x + fluid.x, relative.z + fluid.y);
        self.vertical_velocity = relative.y;
    }

    /// Completes swimming from the accepted horizontal pose. An item sweep
    /// can keep a proposed step on the dry side of the water boundary.
    pub(super) fn finish_swim_command(
        &mut self,
        input: &InputState,
        settings: &Settings,
        delta: f32,
        items: Option<&ItemWorld>,
        origin: PlayerContext,
        move_dir: Vec3,
    ) -> Option<bool> {
        let deep_water = |game: &Self| {
            game.deep_water_under(game.water.sample(
                game.player_position.x,
                game.player_position.z,
                game.feet_y,
            ))
        };
        let mut ascent_resolved = self.swimming && self.constrain_swim_ascent(origin, items);
        if !deep_water(self) {
            return None;
        }
        if !self.swimming {
            let previous_velocity = (self.horizontal_velocity, self.vertical_velocity);
            self.swimming = true;
            self.water_velocity(input, settings, delta);
            ascent_resolved = self.constrain_swim_ascent(origin, items);
            if ascent_resolved && !deep_water(self) {
                (self.horizontal_velocity, self.vertical_velocity) = previous_velocity;
                return None;
            }
        }
        // Check the ledge before rising across the waist waterline.
        self.try_water_exit(move_dir, items);
        if self.water_exit.is_none() {
            self.advance_swimming(delta, items);
        }
        Some(ascent_resolved)
    }

    /// Physical feet/head contacts remain the shared controller's contacts.
    pub(super) fn advance_swimming(&mut self, delta: f32, items: Option<&ItemWorld>) {
        let start_feet = self.feet_y;
        let rise = self.vertical_velocity * delta;
        let item_limit = (rise > 0.0)
            .then(|| self.rising_item_head_limit(items, rise))
            .flatten();
        self.set_feet_y(self.vertical_velocity.mul_add(delta, start_feet));
        self.grounded = false;
        if self.vertical_velocity <= 0.0
            && let Some(support) =
                self.support_at(self.player_position.x, self.player_position.z, start_feet)
            && self.feet_y <= support + CONTACT_EPS
        {
            self.set_feet_y(support);
            self.player_floor_y = support;
            self.vertical_velocity = 0.0;
            self.grounded = true;
        }
        if self.vertical_velocity > 0.0 {
            let static_max_feet = self
                .head_limit(start_feet)
                .map(|limit| limit - self.body_height().max(self.eye_offset() + 0.1) - CONTACT_EPS);
            let item_max_feet = item_limit.map(|limit| limit - self.body_height() - CONTACT_EPS);
            if let Some(max_feet) = static_max_feet
                .into_iter()
                .chain(item_max_feet)
                .min_by(f32::total_cmp)
                .filter(|max_feet| self.feet_y > *max_feet)
            {
                self.set_feet_y(max_feet.max(start_feet));
                self.vertical_velocity = 0.0;
                self.ceiling_contact_this_frame = true;
            }
        }
    }

    /// A real near-surface ledge, forward intent and clear destination permit
    /// one bounded water jump. Backward entry and fast plunges never trigger it.
    fn try_water_exit(&mut self, move_dir: Vec3, items: Option<&ItemWorld>) {
        if self.water_depth_level() != 2 || self.vertical_velocity < -180.0 * SOURCE_METRES {
            return;
        }
        let facing = Vec2::new(self.player_yaw.sin(), -self.player_yaw.cos());
        let intent = Vec2::new(move_dir.x, move_dir.z).normalize_or_zero();
        if intent.dot(facing) < 0.5 || self.horizontal_velocity.dot(facing) < -0.025 {
            return;
        }
        let Some(surface_y) = self
            .water
            .sample(self.player_position.x, self.player_position.z, self.feet_y)
            .map(|water| water.surface_y)
        else {
            return;
        };
        // Collision pressure can include a sideways current. Only the
        // player's forward intent may choose the water-jump ledge.
        self.pressed_exit_support = None;
        self.note_pressed_water_exit(
            Vec2::new(self.player_position.x, self.player_position.z),
            intent,
            surface_y,
        );
        // The arc covers the stance's waist depth plus the authored 0.5 m
        // exit rim and camera clearance: 1.5 m standing, 1.05 m crouched.
        let exit_rise = self
            .body_height()
            .mul_add(0.5, WATER_EXIT_STEP_M + WATER_EXIT_EYE_CLEARANCE_M);
        let Some(support_y) = self.pressed_exit_support.filter(|support| {
            *support > self.feet_y + PLAYER_STEP_HEIGHT + STEP_EPS
                && *support - self.feet_y <= exit_rise - CONTACT_EPS
                && self.water_support_reachable(*support, surface_y)
        }) else {
            return;
        };
        // At the rim, the feet need to rise to the deck before crossing it.
        // A blocking item over that footprint also rules out a retry after an impact.
        if self
            .rising_item_head_limit(items, support_y - self.feet_y)
            .is_some()
        {
            return;
        }
        self.water_exit = Some(WaterExit {
            support_y,
            surface_y,
            direction: intent,
            remaining: 2.0,
        });
        self.vertical_velocity = (2.0 * GRAVITY * exit_rise).sqrt();
        self.grounded = false;
        self.swimming = false;
        self.jump_latched = true;
    }

    pub(super) fn advance_water_exit(&mut self, delta: f32, items: Option<&ItemWorld>) -> bool {
        let Some(mut exit) = self.water_exit else {
            return false;
        };
        let origin = self.physical_player_context();
        let before = Vec2::new(origin.feet.x, origin.feet.z);
        self.move_horizontal(
            Vec3::new(exit.direction.x, 0.0, exit.direction.y),
            EXIT_FORWARD_SPEED,
            delta,
            HorizontalMode::Swim {
                surface_y: exit.surface_y,
            },
        );
        let ascent_resolved = self.constrain_swim_ascent(origin, items);
        let _step = self.integrate_vertical_with_gravity(delta, GRAVITY, items);
        exit.remaining -= delta;
        if self.grounded || exit.remaining <= 0.0 || self.vertical_velocity <= 0.0 {
            self.water_exit = None;
        } else {
            self.water_exit = Some(exit);
        }
        let after = Vec2::new(self.player_position.x, self.player_position.z);
        let interval = delta.max(f32::EPSILON);
        self.horizontal_velocity = Vec2::new(
            (after.x - before.x) / interval,
            (after.y - before.y) / interval,
        );
        ascent_resolved
    }

    /// Clearance and the authored mean plane bound every eligible rim.
    pub(super) fn water_support_reachable(&self, support: f32, surface_y: f32) -> bool {
        support <= surface_y + WATER_EXIT_STEP_M + STEP_EPS
            && self.head_clear_for(support, self.body_height())
    }
}

impl Game {
    /// Records a raised water exit the swimmer is pressing into this step.
    ///
    /// The body is what touches a rim before the centre can cross it: the
    /// probe follows the leading edge and also each rim the disc is actually
    /// against (a diagonal approach into a corner touches two rims without the
    /// leading edge reaching either). A candidate floor is only an exit when
    /// the point itself is free space — a wall standing on a floor is a
    /// barrier, never a climbable pool edge. The record is only set while the
    /// movement points into that edge. Parallel travel and side-current
    /// pressure cannot claim a ledge in the player's forward direction.
    /// The physical band retains diagonal corner contacts.
    pub(super) fn note_pressed_water_exit(
        &mut self,
        position: Vec2,
        step_dir: Vec2,
        surface_y: f32,
    ) {
        // The indexed disc query collects the rim contact points; the exit
        // floor validation runs afterwards, because validating a floor asks
        // the index for the stance's head clearance and an index query is not
        // re-entrant (its scratch borrow is held across the visitor). The
        // candidate list is one leading probe plus the rims the disc touches,
        // so the buffer stays tiny.
        let mut probes = std::mem::take(&mut self.water_exit_probes);
        probes.clear();
        if step_dir.length_squared() > 0.0 {
            let probe_dir = step_dir.normalize();
            probes.push(Vec2::new(
                probe_dir.x.mul_add(EXIT_PRESS_PROBE_M, position.x),
                probe_dir.y.mul_add(EXIT_PRESS_PROBE_M, position.y),
            ));
        }
        let feet = self.feet_y;
        let head = feet + self.body_height();
        self.collision_index.for_each_disc(
            position.x,
            position.y,
            EXIT_PRESS_PROBE_M,
            &self.walls,
            |wall| {
                if wall.min_y >= head + EXIT_PRESS_MARGIN_M - CONTACT_EPS
                    || wall.max_y <= feet - EXIT_PRESS_MARGIN_M + CONTACT_EPS
                {
                    return;
                }
                if !wall.overlaps_disc(position.x, position.y, EXIT_PRESS_PROBE_M) {
                    return;
                }
                let closest = wall.closest_point(position);
                let dx = closest.x - position.x;
                let dz = closest.y - position.y;
                let length = dx.hypot(dz);
                // A near-tangent corner of a segmented bank is side contact.
                // The approach cone still admits ordinary diagonal exits.
                if length <= CONTACT_EPS
                    || dx.mul_add(step_dir.x, dz * step_dir.y) <= 0.6 * length * step_dir.length()
                {
                    return;
                }
                probes.push(Vec2::new(
                    (dx / length).mul_add(EXIT_PRESS_PROBE_M, position.x),
                    (dz / length).mul_add(EXIT_PRESS_PROBE_M, position.y),
                ));
            },
        );
        let mut best: Option<f32> = None;
        for probe in &probes {
            if let Some(floor) = self.exit_probe_floor(*probe, surface_y) {
                best = Some(best.map_or(floor, |current| current.max(floor)));
            }
        }
        if let Some(floor) = best {
            self.pressed_exit_support = Some(floor);
        }
        self.water_exit_probes = probes;
    }

    /// The standable exit floor at `probe`, if the point is free space.
    ///
    /// The walkable floor under a wall is not an exit: the point must not be
    /// inside a wall or solid prop that would block a body standing on the
    /// candidate floor. This is what keeps a pool wall from ever being pulled
    /// up as if it were a deck edge.
    fn exit_probe_floor(&self, probe: Vec2, surface_y: f32) -> Option<f32> {
        let floor = self.floor.walk_height_at(probe.x, probe.y)?;
        if !floor.is_finite() || !self.water_support_reachable(floor, surface_y) {
            return None;
        }
        let body_height = self.body_height();
        let solid = self.walls.iter().any(|wall| {
            wall.overlaps_disc(probe.x, probe.y, CONTACT_EPS)
                && (wall.blocks_body(floor, body_height)
                    || (wall.step_up <= 0.0
                        && wall.max_y >= floor - CONTACT_EPS
                        && wall.min_y < floor + body_height))
        });
        if solid {
            return None;
        }
        let door = self.world.door_colliders().iter().any(|door| {
            door.overlaps_disc(probe.x, probe.y, CONTACT_EPS)
                && door.hinge_y + CONTACT_EPS < floor + body_height
                && door.hinge_y + door.height > floor + STEP_EPS
        });
        if door {
            return None;
        }
        Some(floor)
    }

    /// Pushes the swimmer's disc out of any solid whose vertical span is
    /// within the projection near plane of the rendered eye.
    ///
    /// A raised rim is a step the swimmer may cross, but only once the camera
    /// has cleared its top by [`WATER_EXIT_EYE_CLEARANCE_M`]: while the eye is
    /// within that clearance of the rim top (below it, or less than one near
    /// plane above it) the disc keeps a body radius from the rim, so the climb
    /// can lift the eye at the rim instead of carrying the rendered camera
    /// inside the floor's own collision volume. The push is the ordinary disc
    /// depenetration; the caller still refuses a correction deeper than the
    /// body radius, like every other step.
    pub(super) fn clear_swim_camera(&self, mut position: Vec2) -> Vec2 {
        let eye = self.player_position.y;
        // The comparison carries the contact tolerance: the pull-up's hold
        // line and the clearance are computed through an eye-offset round trip,
        // so an exact equality must count as cleared, not as a hair inside.
        let vertical_clear = |min_y: f32, max_y: f32| {
            min_y >= eye + WATER_EXIT_EYE_CLEARANCE_M - CONTACT_EPS
                || max_y <= eye - WATER_EXIT_EYE_CLEARANCE_M + CONTACT_EPS
        };
        for _ in 0_i32..4_i32 {
            let mut collided = false;
            self.collision_index.for_each_disc(
                position.x,
                position.y,
                self.body_half(),
                &self.walls,
                |wall| {
                    if vertical_clear(wall.min_y, wall.max_y) {
                        return;
                    }
                    if let Some(next) =
                        crate::engine::collision::depenetrate(position, self.body_half(), wall)
                    {
                        position = next;
                        collided = true;
                    }
                },
            );
            for door in self.world.door_colliders() {
                if vertical_clear(door.hinge_y, door.hinge_y + door.height) {
                    continue;
                }
                if let Some((x, z)) = door.depenetrate(position.x, position.y, self.body_half()) {
                    position = Vec2::new(x, z);
                    collided = true;
                }
            }
            if !collided {
                break;
            }
        }
        position
    }
}
