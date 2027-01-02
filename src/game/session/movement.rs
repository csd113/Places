//! Stance, player input and the ordered fixed-step movement commands.

use super::{
    AppState, CONTACT_EPS, CROUCH_EYE_HEIGHT, CROUCH_HEIGHT, CROUCH_TRANSITION_SECONDS, Control,
    EYE_HEIGHT, Game, GroundSurface, InputState, ItemWorld, JUMP_VELOCITY, LocomotionSnapshot,
    LocomotionState, MAX_PITCH, PLAYER_HEIGHT, PLAYER_STEP_HEIGHT, PlayerContacts, STEP_EPS,
    SURFACE_SWIM_EYE_MARGIN, SessionRole, Settings, TWO_PI, VERTICAL_SUBSTEP, Vec2, Vec3,
    WALKING_SPEED_EPSILON_M_PER_S, WaterSample, clamp_sim_delta, locomotion,
};

mod horizontal;
mod ladder;
mod support;
mod vertical;
mod water;

pub(super) use horizontal::horizontal_step_counts;
/// The player stance; hull and eye transitions have separate anchors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stance {
    #[default]
    Standing,
    Crouched,
}

impl Stance {
    /// Square hull height for this stance, in metres.
    #[must_use]
    pub const fn height(self) -> f32 {
        match self {
            Self::Standing => PLAYER_HEIGHT,
            Self::Crouched => CROUCH_HEIGHT,
        }
    }

    /// Eye offset above the feet for this stance, in metres.
    #[must_use]
    pub const fn eye_offset(self) -> f32 {
        match self {
            Self::Standing => EYE_HEIGHT,
            Self::Crouched => CROUCH_EYE_HEIGHT,
        }
    }

    /// The other stance.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Standing => Self::Crouched,
            Self::Crouched => Self::Standing,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum MovementPolicy {
    Normal,
    Round,
}

/// How one frame's horizontal move treats floors and the collision band.
#[derive(Debug, Clone, Copy, PartialEq)]
enum HorizontalMode {
    /// Feet on the walkable floor: rises stay bounded by the step rule, drops
    /// of any size are walked off and become a fall.
    Walk,
    /// Off the floor: a floor above the live feet refuses the step, while the
    /// void and any lower floor are crossed (so a jump can leave a ledge).
    Airborne,
    /// Floating: wall collision uses the band one step below the surface and
    /// any floor at or below the surface is reachable.
    Swim { surface_y: f32 },
}

/// A checked ballistic ledge exit, limited to a short forward arc.
/// Physical sweeps and the shared vertical solver own all motion and landing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct WaterExit {
    /// World Y of the validated destination floor.
    support_y: f32,
    /// World Y of the water surface the exit is measured against.
    surface_y: f32,
    direction: Vec2,
    remaining: f32,
}

impl Game {
    pub(in crate::game) fn water_exit_support(&self) -> Option<f32> {
        self.water_exit.map(|exit| exit.support_y)
    }

    /// The current stance.
    #[must_use]
    pub const fn stance(&self) -> Stance {
        self.stance
    }

    /// True while the crouched stance is active.
    #[must_use]
    pub const fn is_crouched(&self) -> bool {
        matches!(self.stance, Stance::Crouched)
    }

    /// True while the player is attached to a ladder.
    #[must_use]
    pub const fn is_climbing(&self) -> bool {
        self.climbing.is_some()
    }

    /// Square hull height for the current stance, in metres.
    ///
    /// Ground duck completes after its timed eye transition. Air duck changes
    /// the hull immediately while retaining its top and rendered eye.
    #[must_use]
    pub const fn body_height(&self) -> f32 {
        match self.player_shape {
            Some(shape) => shape.height,
            None => self.stance.height(),
        }
    }

    /// The animated eye offset above the feet, in metres.
    ///
    /// Eases toward the current stance's offset at the
    /// [`CROUCH_TRANSITION_SECONDS`] rate; equal to the stance's offset at the
    /// ends of the transition.
    #[must_use]
    pub const fn eye_offset(&self) -> f32 {
        self.eye_offset_current
    }

    /// World Y of the player's physical feet: the authoritative vertical
    /// coordinate, with the physical eye always `feet_y() + eye_offset()`.
    /// Grounded step presentation is exposed separately by `view_position`.
    #[must_use]
    pub const fn feet_y(&self) -> f32 {
        self.feet_y
    }

    /// Writes the rendered eye back onto the invariant line.
    pub(super) fn sync_eye(&mut self) {
        self.player_position.y = self.feet_y + self.eye_offset_current;
    }

    /// Move physical feet and derive the eye from the live stance.
    pub(in crate::game) fn set_feet_y(&mut self, feet_y: f32) {
        self.feet_y = feet_y;
        self.sync_eye();
    }

    /// Feet anchor the stance in water as well as on land: a crouch eases the
    /// camera without moving the supporting body or fabricating a volume entry.
    fn advance_eye_offset(&mut self, _delta: f32) {
        if let Some(shape) = self.player_shape {
            self.eye_offset_current = shape.eye;
            self.sync_eye();
            return;
        }
        let blend =
            self.duck_fraction * self.duck_fraction * 2.0_f32.mul_add(-self.duck_fraction, 3.0);
        self.eye_offset_current = (CROUCH_EYE_HEIGHT - EYE_HEIGHT).mul_add(blend, EYE_HEIGHT);
        self.sync_eye();
    }

    /// Updates first-person movement, look, jumping, crouching, interaction
    /// latching, ladder climbing, swimming and area triggers for one frame.
    ///
    /// Keyboard look stays delta-time scaled; relative mouse motion is applied
    /// in pixels (no delta-time factor) at [`Settings::mouse_sensitivity`].
    /// Vertical motion integrates in fixed [`VERTICAL_SUBSTEP`] steps;
    /// horizontal collision switches between the walking step rule (drops
    /// become falls), an airborne rule (no floor above the live feet, the void
    /// is crossable) and the swimming band. Ladder attachment runs before all
    /// of them and owns the frame while attached. Area triggers sample the
    /// accepted movement path after the solver and item constraints finish.
    pub(in crate::game) fn walk_speed(&self, settings: &Settings) -> f32 {
        self.world.mode_walk_speed().unwrap_or(settings.walk_speed)
    }

    pub fn update_player_movement(&mut self, input: &mut InputState, settings: &Settings) {
        self.update_player_movement_constrained(input, settings, |game| game.player_position);
    }

    /// Applies an optional collision constraint to the resolved planar motion
    /// before triggers and recovery see it. Vertical movement, stance and the
    /// existing controller retain ownership of height and gravity.
    pub fn update_player_movement_constrained(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        constrain: impl Fn(&Self) -> Vec3,
    ) {
        self.update_player_movement_with_constraints(input, settings, constrain, |_| true);
    }

    /// Extends movement collision with a live-body stance clearance check.
    /// A blocked standing expansion retains crouch before physical sweeping.
    pub fn update_player_movement_with_constraints(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        constrain: impl Fn(&Self) -> Vec3,
        stance_clear: impl Fn(&Self) -> bool,
    ) {
        self.update_player_movement_checked(
            input,
            settings,
            PlayerContacts::External {
                constrain: &constrain,
                stance_clear: &stance_clear,
            },
        );
    }

    pub(super) fn update_player_movement_checked(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        mut contacts: PlayerContacts<'_>,
    ) {
        self.ceiling_contact_this_frame = false;
        let changed = self.reconcile_cinematic_control();
        let cinematic = self.cinematic_owns_controls();
        if changed || cinematic {
            input.release_all();
        }
        // A press is consumed exactly once and never survives a non-Playing
        // frame: the interaction latch is re-derived below, and the frame loop
        // owns dispatch through [`Game::take_interact_press`].
        self.interact_pressed = false;

        // The frame's relative motion is always consumed, even while paused or
        // in a menu, so motion collected around a pause is never applied later.
        let motion = input.take_mouse_motion();
        let frame_input = if cinematic {
            InputState::cinematic_body(self.stance == Stance::Crouched)
        } else {
            *input
        };
        input.clear_presses();
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] frame_start feet={:?} body_height={} radius={} input={frame_input:?} velocity_y={} grounded={} delta={}",
                Vec3::new(self.player_position.x, self.feet_y, self.player_position.z),
                self.body_height(),
                self.body_half(),
                self.vertical_velocity,
                self.grounded,
                self.sim_delta_seconds
            ));
        }

        // While paused or in menus, do not update player movement or looking
        if self.app_state != AppState::Playing {
            self.last_command_velocity = Vec3::ZERO;
            if self.local_horde_role == Some(SessionRole::Host) {
                self.tick_player_health();
                self.tick_stationary_horde(contacts.items_mut());
            }
            return;
        }

        if !self.is_horde_guest() {
            self.tick_player_health();
        }
        if self.world.health_settings().enabled && self.player_health.is_dead() {
            let _belt_time = self.latch_escalator_time(self.sim_delta_seconds, contacts.items());
            self.last_command_velocity = Vec3::ZERO;
            input.release_all();
            if self.local_horde_role == Some(SessionRole::Host) {
                self.tick_stationary_horde(contacts.items_mut());
            } else {
                let feet = Vec3::new(
                    self.player_position.x,
                    self.feet_y(),
                    self.player_position.z,
                );
                self.update_world(feet);
            }
            return;
        }

        if self.noclip_enabled() {
            let _belt_time = self.latch_escalator_time(self.sim_delta_seconds, contacts.items());
            self.last_command_velocity = Vec3::ZERO;
            self.update_interact(&frame_input);
            self.update_noclip(&frame_input, settings, motion);
            self.finish_pending_local_elevator_departure(false);
            return;
        }

        // Non-finite positions must be restored before collision queries can
        // clamp or integrate them. Finite escapes receive the grace interval
        // after this frame's ordinary locomotion has had a chance to return.
        if !self.player_motion_is_finite() {
            self.last_command_velocity = Vec3::ZERO;
            let _recovered = self.recover_out_of_map();
            return;
        }

        self.configured_walk_speed = self.walk_speed(settings);
        let trigger_origin = self.update_playing_frame_checked(
            &frame_input,
            settings,
            motion,
            &mut contacts,
            MovementPolicy::Normal,
        );
        if self.recover_out_of_map() {
            self.last_command_velocity = Vec3::ZERO;
            self.finish_pending_local_elevator_departure(false);
            return;
        }
        self.update_world_from_motion(trigger_origin, contacts.items_mut());
        // Finish the local handoff after the source movement sweep. The cargo
        // transaction checks destination clearance before committing passengers.
        self.finish_pending_local_elevator_departure(true);
        if self.movement_debug {
            crate::engine::logging::warn(format_args!(
                "[movement] frame_end feet={:?} velocity_y={} grounded={} ceiling_contact={}",
                Vec3::new(self.player_position.x, self.feet_y, self.player_position.z),
                self.vertical_velocity,
                self.grounded,
                self.ceiling_contact_this_frame
            ));
        }
    }

    pub(super) fn apply_movement_constraint(&mut self, constrained: Vec3) {
        let correction = Vec3::new(
            constrained.x - self.player_position.x,
            constrained.y - self.player_position.y,
            constrained.z - self.player_position.z,
        );
        if constrained.is_finite()
            && correction.length_squared() > 0.0
            && self.body_fits_with_height(
                Vec3::new(constrained.x, self.feet_y + correction.y, constrained.z),
                self.body_height(),
            )
        {
            let normal = Vec2::new(correction.x, correction.z).normalize_or_zero();
            let incoming = self.horizontal_velocity.dot(normal).min(0.0);
            self.horizontal_velocity = Vec2::new(
                normal.x.mul_add(-incoming, self.horizontal_velocity.x),
                normal.y.mul_add(-incoming, self.horizontal_velocity.y),
            );
            self.player_position = constrained;
            self.feet_y += correction.y;
            if correction.y.abs() > 1.0e-5 {
                self.vertical_velocity = 0.0;
                self.vertical_accumulator = 0.0;
                self.grounded = correction.y > 0.0;
                if self.grounded {
                    self.player_floor_y = self.feet_y;
                }
            }
        }
    }

    /// One Playing frame: look, stance, interact latch, movement,
    /// water/ladder resolution and vertical integration.
    ///
    /// Returns the feet position the frame's *movement* starts from: the swept
    /// origin for area triggers, captured after the stance edge. A stance
    /// change anchors the feet in every locomotion mode.
    pub(in crate::game) fn update_playing_frame(
        &mut self,
        input: &InputState,
        settings: &Settings,
        motion: (f32, f32),
    ) -> Vec3 {
        self.update_playing_frame_checked(
            input,
            settings,
            motion,
            &mut PlayerContacts::External {
                constrain: &|game| game.player_position,
                stance_clear: &|_| true,
            },
            MovementPolicy::Normal,
        )
    }

    pub(super) fn update_playing_frame_checked(
        &mut self,
        input: &InputState,
        settings: &Settings,
        motion: (f32, f32),
        contacts: &mut PlayerContacts<'_>,
        policy: MovementPolicy,
    ) -> Vec3 {
        let delta = self.sim_delta_seconds;
        self.update_look(input, settings, motion, delta);

        // The Interact latch is an edge exactly like Jump and Crouch: one press
        // is one interaction, and a held key never repeats.
        self.update_interact(input);
        // Doors advance before the player moves, so this frame's movement reads
        // the leaf colliders at this frame's angles (the slab the player sees).
        if policy == MovementPolicy::Normal {
            self.update_doors(delta);
        }
        let trigger_origin = Vec3::new(
            self.player_position.x,
            self.feet_y(),
            self.player_position.z,
        );

        self.trigger_trace.begin_frame(trigger_origin);
        self.movement_input.merge_frame(input);
        let frame_seconds = f64::from(clamp_sim_delta(delta));
        self.movement_accumulator += frame_seconds;
        let tick = f64::from(VERTICAL_SUBSTEP);
        let belt_per_command = match policy {
            MovementPolicy::Normal => self.prepare_escalator_motion(delta, tick, contacts),
            MovementPolicy::Round => 0.0,
        };
        self.sim_delta_seconds = VERTICAL_SUBSTEP;
        let mut rig_sample = None;
        for _ in 0_u8..8 {
            if self.movement_accumulator + 1.0e-8_f64 < tick {
                break;
            }
            self.movement_accumulator = (self.movement_accumulator - tick).max(0.0);
            let command = self.movement_input;
            let command_end = if frame_seconds > 0.0_f64 {
                (1.0 - self.movement_accumulator / frame_seconds).clamp(0.0, 1.0)
            } else {
                1.0_f64
            };
            self.trigger_trace.begin_command(command_end);
            let contact_origin = contacts.command_origin(self);
            let previous_stance = self.stance;
            let previous_feet = self.feet_y;
            let previously_grounded = self.grounded;
            self.update_crouch(&command);
            if previous_stance == Stance::Crouched
                && self.stance == Stance::Standing
                && !contacts.stance_clear(self)
            {
                self.stance = Stance::Crouched;
                self.duck_fraction = 1.0;
                self.set_feet_y(previous_feet);
            }
            self.advance_eye_offset(VERTICAL_SUBSTEP);
            let start = Vec3::new(self.player_position.x, self.feet_y, self.player_position.z);
            let water_resolved = self.update_locomotion_step(
                &command,
                settings,
                VERTICAL_SUBSTEP,
                contacts.items(),
                belt_per_command,
                policy,
            );
            let proposed = self.movement_debug.then(|| {
                Vec2::new(
                    self.player_position.x - start.x,
                    self.player_position.z - start.z,
                )
            });
            rig_sample = Some((start, proposed));
            if !water_resolved {
                contacts.resolve_command(self, contact_origin);
            }
            self.trigger_trace.finish_command(self.trigger_feet());
            self.advance_step_eye(previous_feet, previously_grounded);
            if self.movement_accumulator + 1.0e-8_f64 >= tick {
                contacts.prepare_next_command(self, contact_origin);
            }
            self.movement_input.clear_presses();
        }
        self.sim_delta_seconds = delta;
        contacts.finish(self);
        self.trigger_trace.finish_frame(self.trigger_feet());
        if let Some((start, proposed)) = rig_sample {
            let travel = Vec3::new(
                self.player_position.x - start.x,
                self.feet_y - start.y,
                self.player_position.z - start.z,
            );
            self.last_command_velocity = Vec3::new(
                travel.x / VERTICAL_SUBSTEP,
                travel.y / VERTICAL_SUBSTEP,
                travel.z / VERTICAL_SUBSTEP,
            );
            let accepted = Vec2::new(travel.x, travel.z);
            self.refresh_locomotion(accepted.length(), VERTICAL_SUBSTEP);
            if let Some(proposed_xz) = proposed {
                crate::engine::logging::warn(format_args!(
                    "[movement] rig_tick proposed_xz={proposed_xz:?} accepted_xz={accepted:?} grounded={} locomotion={:?}",
                    self.grounded, self.locomotion
                ));
            }
        }
        trigger_origin
    }

    /// The belt and every passenger share this cap, even at accelerated
    /// world speed. Split it over the ordinary controller commands. A
    /// render frame with no command gets only a collision-swept support move.
    fn prepare_escalator_motion(
        &mut self,
        delta: f32,
        tick: f64,
        contacts: &PlayerContacts<'_>,
    ) -> f32 {
        if self.world.escalators().is_empty() {
            return 0.0;
        }
        let seconds = self.latch_escalator_time(delta, contacts.items());
        let commands = (1_u8..=8)
            .rev()
            .find(|count| self.movement_accumulator + 1.0e-8_f64 >= tick * f64::from(*count));
        if let Some(count) = commands {
            return seconds / f32::from(count);
        }
        if seconds > 0.0 {
            self.trigger_trace.begin_command(1.0);
            let origin = contacts.command_origin(self);
            self.move_with_escalator(seconds);
            contacts.resolve_command(self, origin);
            self.trigger_trace.finish_command(self.trigger_feet());
        }
        0.0
    }

    pub(super) fn latch_escalator_time(&mut self, delta: f32, items: Option<&ItemWorld>) -> f32 {
        let seconds = items.map_or_else(
            || self.scale_world_delta(delta),
            |physics| clamp_sim_delta(physics.scaled_delta(delta)),
        );
        self.world.begin_escalator_frame(seconds);
        seconds
    }

    pub(super) const fn trigger_feet(&self) -> Vec3 {
        Vec3::new(self.player_position.x, self.feet_y, self.player_position.z)
    }

    /// A later constraint supersedes the provisional motion for this command.
    pub(super) fn replace_trigger_command(&mut self, contact: Option<(Vec3, f64)>, arrival: f64) {
        self.trigger_trace
            .replace_command(contact, self.trigger_feet(), arrival, false);
    }

    /// Applies material traction to planar velocity, then uses the established
    /// walk/air/swim collision sweep at one fixed command interval.
    fn move_on_surface(
        &mut self,
        move_dir: Vec3,
        settings: &Settings,
        delta: f32,
        before_sample: Option<WaterSample>,
        on_ice: bool,
        policy: MovementPolicy,
    ) -> f32 {
        let previous = Vec2::new(self.player_position.x, self.player_position.z);
        let in_water = self.swimming || self.water_exit.is_some();
        let feet = self.feet_y;
        let direction = Vec2::new(move_dir.x, move_dir.z).normalize_or_zero();
        if !in_water {
            if self.grounded {
                self.surface_friction = if on_ice { 0.2 } else { 1.0 };
                self.horizontal_velocity =
                    locomotion::friction(self.horizontal_velocity, self.surface_friction);
            }
            let speed = self.walk_speed(settings)
                * if self.duck_fraction > 0.0 {
                    1.0 / 3.0
                } else {
                    1.0
                };
            self.horizontal_velocity = locomotion::accelerate(
                self.horizontal_velocity,
                direction,
                speed,
                !self.grounded,
                self.surface_friction,
            );
            if policy == MovementPolicy::Round {
                // Acceleration only caps the forward projection. Match the host's
                // total travel limit while turning, including on slick floors.
                self.horizontal_velocity = self.horizontal_velocity.clamp_length_max(speed);
            }
        }
        let drift = if policy == MovementPolicy::Normal && !in_water && before_sample.is_some() {
            {
                let flow = self.player_fluid_velocity();
                let immersion = self.player_immersion();
                Vec2::new(flow.x * immersion, flow.y * immersion)
            }
        } else {
            Vec2::ZERO
        };
        let velocity = Vec2::new(
            self.horizontal_velocity.x + drift.x,
            self.horizontal_velocity.y + drift.y,
        );
        if velocity.length_squared() > 0.0 {
            let mode = if let Some(exit) = self.water_exit {
                HorizontalMode::Swim {
                    surface_y: exit.surface_y,
                }
            } else if self.swimming && !self.grounded {
                HorizontalMode::Swim {
                    surface_y: before_sample.map_or(feet, |s| s.surface_y),
                }
            } else if self.grounded {
                HorizontalMode::Walk
            } else {
                HorizontalMode::Airborne
            };
            self.move_horizontal(
                Vec3::new(velocity.x, 0.0, velocity.y),
                velocity.length(),
                delta,
                mode,
            );
        }
        let current = Vec2::new(self.player_position.x, self.player_position.z);
        let horizontal_distance = previous.distance(current);
        if delta > 0.0 {
            let actual = Vec2::new(
                (current.x - previous.x) / delta,
                (current.y - previous.y) / delta,
            );
            let removed = Vec2::new(velocity.x - actual.x, velocity.y - actual.y);
            if removed.length_squared() > 1.0e-6 {
                let normal = removed.normalize_or_zero();
                let into = self.horizontal_velocity.dot(normal).max(0.0);
                self.horizontal_velocity = Vec2::new(
                    normal.x.mul_add(-into, self.horizontal_velocity.x),
                    normal.y.mul_add(-into, self.horizontal_velocity.y),
                );
            }
        }

        horizontal_distance
    }

    /// One short locomotion interval, with current contacts and velocity.
    /// Input edges, stance, looking and doors remain frame-owned.
    fn update_locomotion_step(
        &mut self,
        input: &InputState,
        settings: &Settings,
        delta: f32,
        items: Option<&ItemWorld>,
        belt_seconds: f32,
        policy: MovementPolicy,
    ) -> bool {
        // Rim contact is recomputed for this locomotion interval.
        self.pressed_exit_support = None;

        // Planar horizontal movement (independent of pitch). The
        // directions keep the accumulation order the movement keys have always
        // had (forward, back, left, right).
        let sin_yaw = self.player_yaw.sin();
        let cos_yaw = self.player_yaw.cos();
        let directions = [
            (Control::MoveForward, Vec3::new(sin_yaw, 0.0, -cos_yaw)),
            (Control::MoveBackward, Vec3::new(-sin_yaw, 0.0, cos_yaw)),
            (Control::StrafeLeft, Vec3::new(-cos_yaw, 0.0, -sin_yaw)),
            (Control::StrafeRight, Vec3::new(cos_yaw, 0.0, sin_yaw)),
        ];
        let move_dir: Vec3 = directions
            .iter()
            .filter(|(control, _)| input.is_held(*control) || input.was_pressed(*control))
            .map(|(_, direction)| *direction)
            .sum();

        // One press is one jump: the latch is set on the first frame Jump is
        // held and cleared only on release, so a held key never double-jumps
        // and a landing (or a stand-up out of water) while holding never
        // bounces.
        let jump_held = input.is_held(Control::Jump);
        let jump_pressed = input.was_pressed(Control::Jump) || (jump_held && !self.jump_latched);
        if !jump_held {
            self.jump_latched = false;
        } else if jump_pressed {
            self.jump_latched = true;
        }

        // A ladder owns the frame while attached (or on the frame it attaches):
        // it resolves climb motion and the top landing itself.
        if policy == MovementPolicy::Normal
            && self.update_ladder(move_dir, jump_pressed, delta, settings)
        {
            self.horizontal_velocity = Vec2::ZERO;
            self.ice_airborne = false;
            return false;
        }

        if self.water_exit.is_some() {
            return self.advance_water_exit(delta, items);
        }
        let before_sample = self.water.sample(
            self.player_position.x,
            self.player_position.z,
            self.feet_y(),
        );
        self.swimming = policy == MovementPolicy::Normal && self.deep_water_under(before_sample);
        if self.swimming {
            self.climbing = None;
            self.water_velocity(input, settings, delta);
        } else {
            self.refresh_command_support(items);
        }
        let on_ice = !self.swimming
            && self.grounded
            && self.ground_surfaces.under_hull(
                &self.floor,
                Vec2::new(self.player_position.x, self.player_position.z),
                self.body_half() - CONTACT_EPS,
                self.feet_y,
                self.feet_y + PLAYER_STEP_HEIGHT + STEP_EPS,
            ) == GroundSurface::Ice;
        if self.grounded || self.swimming {
            self.ice_airborne = on_ice;
        }
        if self.grounded && !self.swimming {
            self.surface_friction = if on_ice { 0.2 } else { 1.0 };
        }
        if !self.swimming && jump_pressed && self.grounded {
            let forward = f32::from(u8::from(input.is_held(Control::MoveForward)))
                - f32::from(u8::from(input.is_held(Control::MoveBackward)));
            self.horizontal_velocity = locomotion::jump_boost(
                self.horizontal_velocity,
                Vec2::new(sin_yaw, -cos_yaw),
                forward,
                self.walk_speed(settings),
                self.is_crouched(),
            );
            self.vertical_velocity = JUMP_VELOCITY;
            self.grounded = false;
            self.vertical_accumulator = 0.0;
        }
        self.move_with_escalator(belt_seconds);
        let swim_origin = self.physical_player_context();
        let _distance =
            self.move_on_surface(move_dir, settings, delta, before_sample, on_ice, policy);
        if policy == MovementPolicy::Normal
            && let Some(water_resolved) =
                self.finish_swim_command(input, settings, delta, items, swim_origin, move_dir)
        {
            water_resolved
        } else {
            self.swimming = false;
            self.land_vertical(false, items);
            false
        }
    }

    fn move_with_escalator(&mut self, delta: f32) {
        if delta <= 0.0 || !self.grounded || self.swimming {
            return;
        }
        let feet = self.trigger_feet();
        if let Some(escalator) = self
            .walking_support_at(feet.x, feet.z, feet.y)
            .filter(|support| {
                (support.surface_y - feet.y).abs() <= crate::engine::escalator::SUPPORT_EPS
            })
            .and_then(|support| support.escalator)
            .and_then(|slot| self.world.escalators().get(slot))
            .filter(|item| item.powered_this_frame() && item.lane.contains(feet))
        {
            let drive = escalator.lane.planar_velocity();
            self.move_horizontal(
                Vec3::new(drive.x, 0.0, drive.y),
                drive.length(),
                delta,
                HorizontalMode::Walk,
            );
        }
    }

    /// Resolved controller velocity used to follow ordinary land jumps.
    #[must_use]
    pub(crate) const fn airborne_velocity(&self) -> Vec3 {
        if self.grounded || self.swimming || self.climbing.is_some() || self.water_exit.is_some() {
            Vec3::ZERO
        } else {
            Vec3::new(
                self.horizontal_velocity.x,
                self.vertical_velocity,
                self.horizontal_velocity.y,
            )
        }
    }

    /// The locomotion pose and horizontal speed the last Playing update
    /// resolved.
    #[must_use]
    pub const fn locomotion_snapshot(&self) -> LocomotionSnapshot {
        self.locomotion
    }

    /// True while the player is in deep water, at or below the surface.
    #[must_use]
    pub const fn is_swimming(&self) -> bool {
        matches!(
            self.locomotion.state,
            LocomotionState::Swimming | LocomotionState::SurfaceSwimming
        )
    }

    /// True while the eye is below the water surface under it.
    #[must_use]
    pub fn is_underwater(&self) -> bool {
        let eye = self.player_position.y;
        self.water
            .sample(self.player_position.x, self.player_position.z, eye)
            .is_some_and(|sample| eye < sample.surface_y)
    }

    /// Applies keyboard and mouse camera rotation for one frame.
    pub(super) fn update_look(
        &mut self,
        input: &InputState,
        settings: &Settings,
        motion: (f32, f32),
        delta: f32,
    ) {
        let (horizontal, vertical) = motion;
        let look_speed_h = settings.look_speed_h.to_radians();
        let look_speed_v = settings.look_speed_v.to_radians();

        // Horizontal camera turn (yaw)
        if input.is_held(Control::LookLeft) || input.was_pressed(Control::LookLeft) {
            self.player_yaw = look_speed_h.mul_add(-delta, self.player_yaw);
        }
        if input.is_held(Control::LookRight) || input.was_pressed(Control::LookRight) {
            self.player_yaw = look_speed_h.mul_add(delta, self.player_yaw);
        }
        // Mouse yaw: `mouse_sensitivity` degrees per pixel. Pixel motion is
        // already frame-rate independent, so it is applied without `delta`.
        let mouse_yaw = (horizontal * settings.mouse_sensitivity).to_radians();
        self.player_yaw = (self.player_yaw + mouse_yaw).rem_euclid(TWO_PI);

        // Vertical camera look (pitch) with clamping to prevent camera
        // flipping. `invert_look` flips only the vertical direction; the
        // horizontal turn and every movement key are unaffected. Mouse motion
        // moves the pitch down for a downward motion, like LookDown, and
        // follows the inversion preference.
        let pitch_sign = if settings.invert_look { -1.0 } else { 1.0 };
        if input.is_held(Control::LookUp) || input.was_pressed(Control::LookUp) {
            self.player_pitch = (look_speed_v * pitch_sign).mul_add(delta, self.player_pitch);
        }
        if input.is_held(Control::LookDown) || input.was_pressed(Control::LookDown) {
            self.player_pitch = (look_speed_v * -pitch_sign).mul_add(delta, self.player_pitch);
        }
        let mouse_pitch = -(vertical * settings.mouse_sensitivity * pitch_sign).to_radians();
        self.player_pitch = (self.player_pitch + mouse_pitch).clamp(-MAX_PITCH, MAX_PITCH);
    }

    /// Hold to duck. Air duck/unduck preserve the hull top and world eye;
    /// ground transitions anchor feet. Expansion requires full-body clearance.
    /// Toggles the requested stance.
    ///
    /// The target stance owns the collision body immediately: crouching
    /// shrinks the body on the press frame (always safe), and standing is
    /// refused (and the player remains crouched) when the standing head would
    /// meet a ceiling, a frame or a prop underside at the current feet. The
    /// animated eye offset eases toward the new target afterwards (see
    /// `Game::advance_eye_offset`); nothing moves here.
    fn update_crouch(&mut self, input: &InputState) {
        if self.player_shape.is_some() {
            return;
        }
        let requested = input.is_held(Control::Crouch) || input.was_pressed(Control::Crouch);
        if requested {
            if !self.grounded && !self.swimming {
                if self.stance == Stance::Standing {
                    self.set_feet_y(self.feet_y + PLAYER_HEIGHT - CROUCH_HEIGHT);
                    self.stance = Stance::Crouched;
                }
                self.duck_fraction = 1.0;
            } else {
                self.duck_fraction =
                    (self.duck_fraction + VERTICAL_SUBSTEP / CROUCH_TRANSITION_SECONDS).min(1.0);
                if self.duck_fraction >= 1.0 {
                    self.stance = Stance::Crouched;
                }
            }
        } else {
            if self.stance == Stance::Crouched {
                let feet = self.feet_y
                    - if !self.grounded && !self.swimming {
                        PLAYER_HEIGHT - CROUCH_HEIGHT
                    } else {
                        0.0
                    };
                if !self.body_fits_with_height(
                    Vec3::new(self.player_position.x, feet, self.player_position.z),
                    PLAYER_HEIGHT,
                ) {
                    return;
                }
                self.set_feet_y(feet);
                self.stance = Stance::Standing;
                if !self.grounded && !self.swimming {
                    self.duck_fraction = 0.0;
                }
            }
            self.duck_fraction =
                (self.duck_fraction - VERTICAL_SUBSTEP / locomotion::UNDUCK_SECONDS).max(0.0);
        }
    }

    /// Publishes the rig speed and pose from accepted movement and final support.
    fn refresh_locomotion(&mut self, horizontal_distance: f32, delta: f32) {
        let speed = if delta > 0.0 {
            horizontal_distance / delta
        } else {
            0.0
        };
        let state = if self.swimming {
            let eye = self.player_position.y;
            let surface = self
                .water
                .sample(
                    self.player_position.x,
                    self.player_position.z,
                    self.feet_y(),
                )
                .map_or(eye, |sample| sample.surface_y);
            if eye >= surface - SURFACE_SWIM_EYE_MARGIN {
                LocomotionState::SurfaceSwimming
            } else {
                LocomotionState::Swimming
            }
        } else if self.is_crouched() {
            if speed > WALKING_SPEED_EPSILON_M_PER_S {
                LocomotionState::CrouchWalking
            } else {
                LocomotionState::Crouching
            }
        } else if self.grounded {
            if speed > WALKING_SPEED_EPSILON_M_PER_S {
                LocomotionState::Walking
            } else {
                LocomotionState::Idle
            }
        } else {
            LocomotionState::Airborne
        };
        self.locomotion = LocomotionSnapshot { state, speed };
    }
}
