//! Fixed movement command integration with the physical item world.

use glam::{Vec2, Vec3};

use super::{Game, InputState, Settings};
use crate::engine::physics::{HeldPlayerContact, HeldPlayerSlide, ItemWorld, PlayerContext};

pub enum CarriedItemTarget {
    World { index: usize, distance: f32 },
    Repair(super::zombie_horde::RepairTarget),
    Drop { key: u64 },
}

pub(super) enum PlayerContacts<'a> {
    External {
        constrain: &'a dyn Fn(&Game) -> Vec3,
        stance_clear: &'a dyn Fn(&Game) -> bool,
    },
    Items(&'a mut ItemWorld),
}

impl PlayerContacts<'_> {
    pub(super) fn stance_clear(&self, game: &Game) -> bool {
        match self {
            Self::External {
                stance_clear,
                constrain: _,
            } => stance_clear(game),
            Self::Items(world) => world.player_pose_clear(game.physical_player_context()),
        }
    }

    pub(super) const fn items(&self) -> Option<&ItemWorld> {
        match self {
            Self::Items(world) => Some(world),
            Self::External {
                constrain: _,
                stance_clear: _,
            } => None,
        }
    }

    pub(super) const fn items_mut(&mut self) -> Option<&mut ItemWorld> {
        if let Self::Items(world) = self {
            Some(world)
        } else {
            None
        }
    }

    pub(super) fn command_origin(&self, game: &Game) -> Option<PlayerContext> {
        self.items().map(|_| game.physical_player_context())
    }

    pub(super) fn resolve_command(&self, game: &mut Game, origin: Option<PlayerContext>) {
        if let (Self::Items(world), Some(command_start)) = (self, origin) {
            game.resolve_item_movement(
                world,
                command_start,
                game.physical_player_context(),
                HeldPlayerSlide::Full,
            );
        } else {
            self.apply_frame_constraint(game);
        }
    }

    pub(super) fn prepare_next_command(&mut self, game: &Game, origin: Option<PlayerContext>) {
        if let (Self::Items(world), Some(command_start)) = (self, origin)
            && world.held().is_some()
            && game.airborne_velocity().length_squared() > 0.0
        {
            world.preview_carried_translation(
                command_start,
                game.physical_player_context(),
                game.door_colliders(),
            );
        }
    }

    fn apply_frame_constraint(&self, game: &mut Game) {
        match self {
            Self::External {
                constrain,
                stance_clear: _,
            } => {
                let before = game.trigger_feet();
                game.apply_movement_constraint(constrain(game));
                if game.trigger_feet() != before {
                    game.replace_trigger_command(None, 1.0);
                }
            }
            Self::Items(_) => {}
        }
    }

    pub(super) fn finish(&mut self, game: &mut Game) {
        self.apply_frame_constraint(game);
        if let Self::Items(world) = self {
            world.publish_carried_preview();
        }
    }
}

impl Game {
    pub(crate) fn carried_item_target(&self, world: &ItemWorld) -> Option<CarriedItemTarget> {
        let key = world.held()?;
        let blocker = world.first_unheld_body_hit(
            self.player_position,
            self.view_direction(),
            crate::engine::interact::MAX_INTERACTION_REACH_M,
        );
        let world_target = self.carried_door_target(blocker.map(|(_, distance)| distance));
        let repair = self.board_repair_target(world);
        if let Some((index, distance)) = world_target
            && (repair.is_none_or(|target| distance <= target.distance)
                // Aimed elevator controls already accept clicks while carrying.
                || self
                    .interactables()
                    .get(index)
                    .is_some_and(|item| item.id.starts_with("@elevator:")))
        {
            return Some(CarriedItemTarget::World { index, distance });
        }
        Some(repair.map_or(CarriedItemTarget::Drop { key }, CarriedItemTarget::Repair))
    }

    /// Publishes solved transforms and observations independently of swept
    /// volume occupancy. Player and Quick Test use the same two paths.
    pub(crate) fn publish_item_observations<'a>(
        &mut self,
        physics: &mut ItemWorld,
        swept: &mut Vec<crate::engine::physics::ItemTriggerBody>,
        identity: impl Fn(u64) -> Option<(&'a str, &'a str)>,
        seed: bool,
    ) {
        swept.clear();
        if physics.captures_trigger_paths() {
            physics.for_each_trigger_body(|body| swept.push(body));
            let bodies = swept.iter().filter_map(|body| {
                let (instance, asset) = identity(body.physical.key)?;
                Some(crate::engine::entities::ResolvedTriggerBody {
                    body,
                    instance,
                    asset,
                })
            });
            self.entities_mut().observe_physical_bodies(
                bodies
                    .clone()
                    .map(crate::engine::entities::ResolvedTriggerBody::physical),
            );
            let occupants = bodies.map(crate::engine::entities::ResolvedTriggerBody::trigger_item);
            if seed {
                self.seed_volume_occupants_iter(occupants);
            } else {
                self.update_volume_occupants_iter(occupants);
            }
        } else {
            self.entities_mut()
                .observe_physical_bodies(physics.physical_bodies().filter_map(|body| {
                    let (instance, _) = identity(body.key)?;
                    Some((body, instance))
                }));
            if seed {
                self.seed_volume_occupants(&[]);
            } else {
                self.update_volume_occupants(&[]);
            }
        }
    }

    /// Run the same fixed-step player collision and look controls without
    /// advancing a second local copy of the host's match or world actions.
    pub(in crate::game) fn walk_round(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        items: &mut ItemWorld,
    ) {
        use crate::game::input::Control;
        self.ceiling_contact_this_frame = false;
        self.interact_pressed = false;
        let motion = input.take_mouse_motion();
        let mut command = *input;
        for control in [
            Control::Jump,
            Control::Crouch,
            Control::Flashlight,
            Control::Wave,
        ] {
            command.suppress(control);
        }
        input.clear_presses();
        self.configured_walk_speed = self.walk_speed(settings);
        let _origin = self.update_playing_frame_checked(
            &command,
            settings,
            motion,
            &mut PlayerContacts::Items(items),
            super::MovementPolicy::Round,
        );
    }

    pub(crate) fn update_player_movement_with_items(
        &mut self,
        input: &mut InputState,
        settings: &Settings,
        items: &mut ItemWorld,
    ) {
        self.update_player_movement_checked(input, settings, PlayerContacts::Items(items));
    }

    pub(crate) fn physical_player_context(&self) -> PlayerContext {
        PlayerContext {
            eye: self.player_position,
            feet: Vec3::new(
                self.player_position.x,
                self.feet_y(),
                self.player_position.z,
            ),
            height: self.body_height(),
            half: self.body_half(),
            view: self.view_direction(),
            yaw: self.player_yaw,
            active: !self.noclip_enabled() && !self.player_is_dead(),
        }
    }

    pub(super) fn constrain_swim_ascent(
        &mut self,
        origin: PlayerContext,
        items: Option<&ItemWorld>,
    ) -> bool {
        let Some(world) = items.filter(|_| self.vertical_velocity > 0.0) else {
            return false;
        };
        let goal = self.physical_player_context();
        // The normal controller runs horizontal motion before vertical motion.
        // Keep that order for props so a clipped approach also chooses the
        // footprint used by the head clearance checks.
        let planar_origin = PlayerContext {
            eye: Vec3::new(origin.eye.x, goal.eye.y, origin.eye.z),
            feet: Vec3::new(origin.feet.x, goal.feet.y, origin.feet.z),
            ..goal
        };
        self.resolve_item_movement(world, planar_origin, goal, HeldPlayerSlide::Planar);
        true
    }

    fn resolve_item_movement(
        &mut self,
        world: &ItemWorld,
        origin: PlayerContext,
        goal: PlayerContext,
        slide: HeldPlayerSlide,
    ) {
        let (eye, arrival, contact) = if world.held().is_some() {
            world.constrain_carried_player_eye(origin, goal, slide)
        } else {
            let (eye, arrival) = world.constrain_player_eye_from(origin, goal);
            (eye, arrival, None)
        };
        if let Some(held_contact) = contact {
            if self.apply_held_item_contact(eye, &held_contact) {
                let contact_feet = Vec3::new(eye.x, goal.feet.y + (eye.y - goal.eye.y), eye.z);
                self.replace_item_trigger_command(
                    world,
                    goal.feet.y,
                    Some((contact_feet, f64::from(arrival))),
                    f64::from(held_contact.slide_fraction),
                );
                return;
            }
        } else {
            self.apply_movement_constraint(eye);
        }
        if self.trigger_feet() != goal.feet {
            self.replace_item_trigger_command(world, goal.feet.y, None, f64::from(arrival));
        }
    }

    fn replace_item_trigger_command(
        &mut self,
        world: &ItemWorld,
        goal_y: f32,
        contact: Option<(Vec3, f64)>,
        arrival: f64,
    ) {
        let feet = self.trigger_feet();
        let keep_vertical = feet.y.to_bits() == goal_y.to_bits()
            && self
                .trigger_trace
                .vertical_range(goal_y)
                .is_some_and(|(low, high)| {
                    let lower = Vec3::new(feet.x, low, feet.z);
                    self.body_fits_with_height(lower, self.body_height() + (high - low))
                        && world
                            .vertical_player_item_travel(
                                self.trigger_item_context(lower),
                                high - low,
                                super::CONTACT_EPS,
                            )
                            .is_none()
                });
        self.trigger_trace
            .replace_command(contact, feet, arrival, keep_vertical);
    }

    fn trigger_item_context(&self, feet: Vec3) -> PlayerContext {
        PlayerContext {
            feet,
            eye: Vec3::new(feet.x, feet.y + self.eye_offset(), feet.z),
            ..self.physical_player_context()
        }
    }

    pub(super) fn rising_item_head_limit(
        &self,
        items: Option<&ItemWorld>,
        rise: f32,
    ) -> Option<f32> {
        let world = items?;
        let player = self.physical_player_context();
        let hit = world.vertical_player_item_travel(player, rise, super::CONTACT_EPS)?;
        Some(player.feet.y + player.height + hit)
    }

    pub(super) fn refresh_command_support(&mut self, items: Option<&ItemWorld>) {
        self.refresh_ground_support();
        if !self.grounded
            && self.vertical_velocity <= 0.0
            && let Some(world) = items
            // The movement sweep stands off by 6 mm. A short downward probe
            // can keep that support through the next command's jump check.
            && world
                .vertical_player_item_travel(self.physical_player_context(), -0.01, 0.7)
                .is_some()
        {
            self.grounded = true;
            self.vertical_velocity = 0.0;
            self.player_floor_y = self.feet_y;
        }
    }

    pub(crate) fn drop_carried_item(&self, world: &mut ItemWorld) -> bool {
        world.drop_with_velocity(self.last_command_velocity)
    }

    pub(crate) fn throw_carried_item(&self, world: &mut ItemWorld) -> bool {
        world.throw_with_velocity(self.view_direction(), self.last_command_velocity)
    }

    fn apply_held_item_contact(&mut self, blocked_eye: Vec3, contact: &HeldPlayerContact) -> bool {
        let accepts = |eye: Vec3| {
            self.body_fits_with_height(
                Vec3::new(eye.x, self.feet_y + (eye.y - self.player_position.y), eye.z),
                self.body_height(),
            )
        };
        let use_slide = accepts(contact.eye_after_slide);
        let eye = if use_slide {
            contact.eye_after_slide
        } else if accepts(blocked_eye) {
            blocked_eye
        } else {
            return false;
        };
        let feet = self.feet_y + (eye.y - self.player_position.y);
        self.player_position = eye;
        self.feet_y = feet;
        self.apply_item_contact_normal(contact.normal);
        if use_slide && let Some(normal) = contact.slide_normal {
            self.apply_item_contact_normal(normal);
        }
        use_slide
    }

    fn apply_item_contact_normal(&mut self, normal: Vec3) {
        let side = Vec2::new(normal.x, normal.z);
        if normal.y.abs() > side.length() {
            // A real underside stops ascent. A top contact can support a fall.
            if self.vertical_velocity * normal.y < 0.0 {
                self.vertical_velocity = 0.0;
                self.vertical_accumulator = 0.0;
                self.grounded = normal.y > 0.0;
                if self.grounded {
                    self.player_floor_y = self.feet_y;
                } else {
                    self.ceiling_contact_this_frame = true;
                }
            }
        } else {
            let side_normal = side.normalize_or_zero();
            let into = self.horizontal_velocity.dot(side_normal).min(0.0);
            self.horizontal_velocity = Vec2::new(
                side_normal.x.mul_add(-into, self.horizontal_velocity.x),
                side_normal.y.mul_add(-into, self.horizontal_velocity.y),
            );
        }
    }
}
