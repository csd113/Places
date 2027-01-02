//! Collision inputs, prepared indices and installation into the playable world.

use super::{
    AppState, CollisionIndex, EYE_HEIGHT, EntityWorld, Game, GroundSurfaces, InputState, Instant,
    Ladders, LevelDef, LocomotionSnapshot, PLAYER_HEIGHT, PLAYER_RADIUS, PlayableSpace, RouteWorld,
    Stance, TWO_PI, Vec2, Vec3, WalkableCeiling, WalkableFloor, WallAabb, WaterVolumes, WorldTick,
    health, locomotion, player_model, tools, trigger_trace, zombie_horde,
};

/// The static, level-derived collision world the controller queries, plus the
/// level's whole entity runtime.
///
/// This is the reusable bundle [`Game::new`] and [`Game::reset_level`] take:
/// walls and solid props as axis-aligned boxes, the walkable floor and ceiling
/// samplers, the water volumes, the ladder volumes, and the [`EntityWorld`]
/// that owns every authored object, its components, events, timers, sequences
/// and spawn groups. Building it once per level load is what keeps the
/// per-frame query surface a fixed set of samplers rather than a mesh walk.
#[derive(Debug, Default)]
pub struct CollisionWorld {
    /// Physical material properties installed alongside collision geometry.
    pub ground_surfaces: GroundSurfaces,
    pub walls: Vec<WallAabb>,
    pub floor: WalkableFloor,
    pub water: WaterVolumes,
    pub ceiling: WalkableCeiling,
    pub ladders: Ladders,
    ladder_grips: Vec<crate::engine::scene::LadderGrip>,
    /// Every authored entity and the runtime that drives it.
    pub world: EntityWorld,
    /// The baked navigation mesh, when the source package carries one.
    ///
    /// `from_level` leaves this `None`: the player never derives navigation
    /// from geometry; the offline compiler bakes it and the loader installs
    /// the decoded record.
    pub navigation: Option<crate::engine::nav::NavMesh>,
    /// Local authored volumes used to recognise a genuine escape from a map.
    playable_space: PlayableSpace,
}

/// Move the exact wall vector and its private query stamps together.
/// No mutable view of the source walls exists between indexing and install.
pub struct PreparedCollision {
    source: CollisionWorld,
    index: CollisionIndex,
}

impl PreparedCollision {
    pub(crate) fn new(source: CollisionWorld) -> Self {
        let _work = crate::engine::perf::workload::span("game_walls", source.walls.len());
        let index = CollisionIndex::build(&source.walls);
        Self { source, index }
    }

    pub(in crate::game) const fn entities_mut(&mut self) -> &mut EntityWorld {
        &mut self.source.world
    }

    pub(crate) const fn floor(&self) -> &WalkableFloor {
        &self.source.floor
    }
}

impl Default for PreparedCollision {
    fn default() -> Self {
        Self {
            source: CollisionWorld::default(),
            index: CollisionIndex::empty(),
        }
    }
}

impl CollisionWorld {
    /// Installs material traction without changing the compiled geometry.
    #[must_use]
    pub fn with_ground_materials(
        mut self,
        level: &LevelDef,
        materials: &crate::engine::materials::MaterialTable,
    ) -> Self {
        self.ground_surfaces = GroundSurfaces::from_level(level, materials);
        self
    }

    /// Resolves every collision sampler and the entity runtime against a level.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let ladders = Ladders::from_level(level);
        Self {
            ground_surfaces: GroundSurfaces::default(),
            walls: level.collision_aabbs(),
            floor: WalkableFloor::from_level(level),
            water: WaterVolumes::from_level(level),
            ceiling: WalkableCeiling::from_level(level),
            ladder_grips: player_model::ladder::grips(level, &ladders),
            ladders,
            world: EntityWorld::from_level(level),
            navigation: None,
            playable_space: PlayableSpace::from_level(level),
        }
    }

    /// [`Self::from_level`] plus a navigation mesh, for tools that
    /// bake directly from a level source.
    #[must_use]
    pub fn from_level_with_navigation(
        level: &LevelDef,
        navigation: crate::engine::nav::NavMesh,
    ) -> Self {
        let mut world = Self::from_level(level);
        world.navigation = Some(navigation);
        world
    }

    /// Builds the collision world from a compiled static record plus the
    /// level's entity runtime.
    #[must_use]
    pub fn from_compiled(
        level: &LevelDef,
        statics: crate::engine::package::collision::CompiledCollision,
        navigation: Option<crate::engine::nav::NavMesh>,
    ) -> Self {
        Self::install_compiled(level, statics, navigation, None)
    }

    fn install_compiled(
        level: &LevelDef,
        mut statics: crate::engine::package::collision::CompiledCollision,
        navigation: Option<crate::engine::nav::NavMesh>,
        actors: Option<crate::engine::entities::PosedActors>,
    ) -> Self {
        statics.floor.bind_supports(level);
        statics.water = statics.water.with_source_controls(level);
        let world = EntityWorld::from_compiled(level, &statics, actors);
        Self {
            ground_surfaces: GroundSurfaces::default(),
            walls: statics.walls,
            floor: statics.floor,
            water: statics.water,
            ceiling: statics.ceiling,
            ladder_grips: player_model::ladder::grips(level, &statics.ladders),
            ladders: statics.ladders,
            world,
            navigation,
            playable_space: PlayableSpace::from_level(level),
        }
    }

    pub(crate) fn from_compiled_playable(
        loaded: &crate::engine::loader::LoadedLevel,
        statics: crate::engine::package::collision::CompiledCollision,
        navigation: crate::engine::nav::NavMesh,
        actors: crate::engine::entities::PosedActors,
    ) -> Result<Self, String> {
        let level = &loaded.level;
        let approved =
            crate::engine::level::zombie_horde::resolve_routes(level, &statics, &navigation)?;
        let mut world = Self::install_compiled(level, statics, Some(navigation), Some(actors));
        world.world.configure_horde(level, approved)?;
        Ok(world)
    }
}

impl Game {
    #[must_use]
    pub fn new(spawn_pos: Vec3, spawn_yaw: f32, world: CollisionWorld) -> Self {
        Self::from_prepared(spawn_pos, spawn_yaw, PreparedCollision::new(world))
    }

    pub(crate) fn from_prepared(
        spawn_pos: Vec3,
        spawn_yaw: f32,
        prepared: PreparedCollision,
    ) -> Self {
        let PreparedCollision {
            source: world,
            index,
        } = prepared;
        let grounded = false;
        let mut game = Self {
            player_health: health::initial_player_health(world.world.health_settings()),
            tools: tools::PlayerTools::default(),
            gesture: None,
            playable_space: world.playable_space,
            outside_map_seconds: 0.0,
            recovery_spawn: None,
            noclip: None,
            running: true,
            app_state: AppState::MainMenu,
            last_frame_time: Instant::now(),
            delta_seconds: 0.0,
            sim_delta_seconds: 0.0,
            world_time_scale: 1.0,
            frame_count: 0,
            configured_walk_speed: world
                .world
                .mode_walk_speed()
                .unwrap_or(locomotion::WALK_SPEED),
            player_floor_y: spawn_pos.y - EYE_HEIGHT,
            player_position: spawn_pos,
            feet_y: spawn_pos.y - EYE_HEIGHT,
            eye_offset_current: EYE_HEIGHT,
            step_eye_lag: 0.0,
            player_yaw: spawn_yaw.rem_euclid(TWO_PI),
            player_pitch: 0.0,
            collision_index: index,
            walls: std::sync::Arc::new(world.walls),
            floor: world.floor,
            ceiling: world.ceiling,
            water: world.water,
            ladders: world.ladders,
            ladder_grips: world.ladder_grips,
            world: world.world,
            barricades: zombie_horde::Barricades::default(),
            local_horde_role: None,
            replica_mechanisms: false,
            guest_travel_lift: None,
            navigation: world.navigation,
            ground_surfaces: world.ground_surfaces,
            horizontal_velocity: Vec2::ZERO,
            last_command_velocity: Vec3::ZERO,
            movement_accumulator: 0.0,
            movement_input: InputState::default(),
            duck_fraction: 0.0,
            surface_friction: 1.0,
            ice_airborne: false,
            vertical_velocity: 0.0,
            grounded,
            local_elevator_trip: None,
            locomotion: LocomotionSnapshot::default(),
            swimming: false,
            water_exit: None,
            pressed_exit_support: None,
            water_exit_probes: Vec::with_capacity(8),
            stance: Stance::Standing,
            player_shape: None,
            prop_hunt_disguised: false,
            form_model: None,
            climbing: None,
            jump_latched: false,
            interact_latched: false,
            interact_pressed: false,
            spawn_position: spawn_pos,
            spawn_yaw: spawn_yaw.rem_euclid(TWO_PI),
            reset_count: 0,
            world_reset_count: 0,
            trigger_sweep_ready: false,
            trigger_trace: trigger_trace::TriggerTrace::default(),
            vertical_accumulator: 0.0,
            ceiling_contact_this_frame: false,
            movement_debug: std::env::var("PLACES_MOVEMENT_DEBUG").is_ok_and(|value| value == "1"),
            last_tick: WorldTick::default(),
            cinematic_control: None,
        };
        game.recover_spawn_overlap();
        game.refresh_ground_support();
        game.remember_recovery_spawn();
        game.world.seed_volumes(Vec3::new(
            game.player_position.x,
            game.feet_y(),
            game.player_position.z,
        ));
        let routes = RouteWorld {
            walls: &game.walls,
            floor: &game.floor,
            index: &game.collision_index,
        };
        game.world.update_entities(0.0, &routes, None);
        game
    }

    /// # Errors
    /// Rejects a missing destination or an obstructed cabin before moving the player.
    pub fn arrive_elevator(&mut self, id: &str) -> Result<(), String> {
        let (feet, yaw) = self.world.arrive_elevator(id)?;
        if !self.body_fits_for(feet, PLAYER_HEIGHT, PLAYER_RADIUS) {
            return Err("Arrival cabin is obstructed".into());
        }
        self.set_benchmark_player_position(
            Vec3::new(feet.x, feet.y + EYE_HEIGHT, feet.z),
            yaw,
            0.0,
        );
        self.refresh_ground_support();
        Ok(())
    }

    /// Resets player position, orientation, collision walls, walkable floor,
    /// ceilings, water, ladders and the entity runtime when loading a level.
    ///
    /// The player spawns grounded when a walkable floor exists under the spawn
    /// point; outside every room a spawn settles on the global ground plane
    /// at its own height on the first update. Vertical velocity starts at zero,
    /// the jump and crouch latches are released, and the stance returns to
    /// standing. A fresh level also starts the run's reset counter at zero and
    /// re-seeds every trigger volume from the spawn position.
    pub fn reset_level(&mut self, spawn_pos: Vec3, spawn_yaw: f32, world: CollisionWorld) {
        self.install_collision(spawn_pos, spawn_yaw, PreparedCollision::new(world));
    }

    pub(in crate::game) fn install_collision(
        &mut self,
        spawn_pos: Vec3,
        spawn_yaw: f32,
        prepared: PreparedCollision,
    ) {
        let PreparedCollision {
            source: world,
            index,
        } = prepared;
        self.ground_surfaces = world.ground_surfaces;
        self.walls = std::sync::Arc::new(world.walls);
        self.collision_index = index;
        self.floor = world.floor;
        self.water = world.water;
        self.ceiling = world.ceiling;
        self.ladders = world.ladders;
        self.ladder_grips = world.ladder_grips;
        self.world = world.world;
        self.barricades = zombie_horde::Barricades::default();
        self.local_horde_role = None;
        self.replica_mechanisms = false;
        self.guest_travel_lift = None;
        self.configured_walk_speed = self
            .world
            .mode_walk_speed()
            .unwrap_or(locomotion::WALK_SPEED);
        self.player_health = health::initial_player_health(self.world.health_settings());
        self.navigation = world.navigation;
        self.playable_space = world.playable_space;
        self.spawn_position = spawn_pos;
        self.spawn_yaw = spawn_yaw.rem_euclid(TWO_PI);
        self.reset_count = 0;
        self.world_reset_count = 0;
        self.clear_run_state(spawn_pos, self.spawn_yaw, false);
        self.remember_recovery_spawn();
        self.world
            .seed_volumes(Vec3::new(spawn_pos.x, self.feet_y(), spawn_pos.z));
        self.seed_routes_at_rest();
    }
}

/// A same-world lift has already moved its rider when the item solver
/// checks the cargo. Retain the source pose until that transfer succeeds.
pub(in crate::game) struct LocalTrip {
    source: String,
    pub(in crate::game) target_id: String,
    target: Option<crate::engine::elevator::Checkpoint>,
    pub(in crate::game) from: crate::engine::elevator::CabinFrame,
    pub(in crate::game) to: crate::engine::elevator::CabinFrame,
    eye: Vec3,
    feet_y: f32,
    yaw: f32,
    floor_y: f32,
}

impl Game {
    pub(super) fn finish_pending_local_elevator_departure(&mut self, rider_can_transfer: bool) {
        if let Some(departure) = self.entities_mut().take_local_elevator_departure() {
            self.transfer_local_elevator(&departure, rider_can_transfer);
        }
    }

    pub(in crate::game) const fn take_local_elevator_trip(&mut self) -> Option<LocalTrip> {
        self.local_elevator_trip.take()
    }

    pub(in crate::game) fn rollback_local_elevator_trip(&mut self, trip: &LocalTrip) {
        self.player_position = trip.eye;
        self.feet_y = trip.feet_y;
        self.player_yaw = trip.yaw;
        self.player_floor_y = trip.floor_y;
        self.vertical_velocity = 0.0;
        self.horizontal_velocity = Vec2::ZERO;
        self.last_command_velocity = Vec3::ZERO;
        self.entities_mut().rollback_elevator_arrival(
            &trip.source,
            &trip.target_id,
            trip.target.as_ref(),
        );
        self.reseed_trigger_inside();
    }

    fn transfer_local_elevator(
        &mut self,
        departure: &crate::engine::elevator::LocalDeparture,
        rider_can_transfer: bool,
    ) {
        let Some(source) = self
            .world
            .elevators()
            .iter()
            .find(|elevator| elevator.matches_local_departure(departure))
        else {
            return;
        };
        let rider_feet = Vec3::new(self.player_position.x, self.feet_y, self.player_position.z);
        let margin = if departure.landing.is_some() {
            0.0
        } else {
            0.25
        };
        if !rider_can_transfer || !source.contains(rider_feet, margin) {
            self.world
                .finish_local_elevator_departure(&departure.source, None);
            return;
        }
        let pose = self
            .world
            .elevators()
            .iter()
            .find(|e| e.def.id == departure.arrival)
            .filter(|target| {
                target.settled() || (departure.landing.is_some() && source.def.id == target.def.id)
            })
            .and_then(|target| {
                let target_y = match departure.landing {
                    Some(index) => {
                        target
                            .def
                            .stops
                            .get(index)
                            .filter(|stop| stop.is_landing())?
                            .y
                    }
                    None => target.y,
                };
                let local = source.def.local(rider_feet);
                Some((
                    target
                        .def
                        .point(local.x, target_y + local.y - source.y, local.z),
                    self.player_yaw
                        - (target.def.rotation_degrees - source.def.rotation_degrees).to_radians(),
                    LocalTrip {
                        target_id: departure.arrival.clone(),
                        source: departure.source.clone(),
                        target: if departure.landing.is_some() {
                            Some(target.recovery_checkpoint())
                        } else {
                            target.checkpoint().ok()
                        },
                        from: crate::engine::elevator::CabinFrame::from_elevator(source),
                        to: crate::engine::elevator::CabinFrame {
                            origin: target.def.point(0.0, target_y, 0.0),
                            rotation_degrees: target.def.rotation_degrees,
                        },
                        eye: self.player_position,
                        feet_y: self.feet_y,
                        yaw: self.player_yaw,
                        floor_y: self.player_floor_y,
                    },
                ))
            });
        if let Some((feet, yaw, trip)) = pose
            && self.body_fits_for(feet, self.body_height(), self.body_half())
        {
            self.local_elevator_trip = Some(trip);
            self.world.finish_local_elevator_departure_at(
                &departure.source,
                Some(&departure.arrival),
                departure.landing,
            );
            self.player_position.x = feet.x;
            self.player_position.z = feet.z;
            self.player_yaw = yaw;
            self.set_feet_y(feet.y);
            self.player_floor_y = feet.y;
            self.vertical_velocity = 0.0;
            self.grounded = true;
            self.refresh_ground_support();
            self.reseed_trigger_inside();
        } else {
            self.world
                .finish_local_elevator_departure(&departure.source, None);
            crate::engine::logging::warn(
                "Elevator destination is busy or obstructed; departure reopened",
            );
        }
    }
}
