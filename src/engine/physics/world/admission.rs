//! Create item worlds and admit authored, fixed and transient bodies to the solver.

#[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
use super::SolverPoolPolicy;
use super::{
    BodyEntry, FIXED_STEP, FixedPropShape, GRAVITY, ItemAccess, ItemAdmission, ItemPose, ItemWorld,
    MAX_BODIES, MAX_FIXED_PROP_SHAPES, MAX_IMPACTS, PLAYER_LOCOMOTION_GROUPS, PhysicsStats,
    Runtime, SharedFixedShape, SimulationState, loose_item_groups, prop_fracture,
    validated_item_pose,
};
use crate::engine::collision::{PLAYER_RADIUS, WallAabb};
use crate::engine::level::{LevelDef, LevelSurfaces, WalkableCeiling, WalkableFloor, WaterVolumes};
use crate::engine::materials::MaterialTable;
use crate::engine::physics::collision::{
    add, guardrail_geometry, install_guardrails, install_static, mass_properties, model_shape,
    point, pose, query_filter,
};
use crate::engine::physics::config::{BodyMotion, PhysicsDef};
use crate::engine::physics::contact_solver::ContactSolver;
use crate::engine::physics::contacts::{ContactHistory, ContactOnsets, FrameContacts};
use crate::engine::physics::impacts::{ImpactBudget, ImpactMotion};
use crate::engine::physics::recovery::{RecoverySpace, RecoveryState, RecoveryTracker};
use crate::engine::physics::surfaces::{FloorSurfaces, SurfaceMaterials};
use crate::engine::physics::trigger_path::TriggerPath;
use crate::engine::physics::water::WaterBody;
use glam::{Quat, Vec3};
use rapier3d::parry::query::contact as shape_contact;
use rapier3d::prelude::{
    ColliderBuilder, IntegrationParameters, InteractionGroups, PhysicsWorld, RigidBodyBuilder,
    SpringCoefficients, Vector,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

impl ItemWorld {
    /// Retains the existing collision descriptors; no static mesh is baked.
    #[must_use]
    pub fn from_level(level: &LevelDef, walls: &[WallAabb]) -> Self {
        Self::with_surfaces(
            level,
            walls,
            WalkableFloor::from_level(level),
            WalkableCeiling::from_level(level),
            WaterVolumes::from_level(level),
        )
    }

    /// Item contacts use the same installed samplers as the player. Derive
    /// only material coefficients and the item-specific collider selection.
    pub(crate) fn from_installed(
        level: &LevelDef,
        walls: &[WallAabb],
        floor: &WalkableFloor,
        ceiling: &WalkableCeiling,
        water: &WaterVolumes,
        materials: &MaterialTable,
    ) -> Self {
        Self {
            surfaces: FloorSurfaces::from_level(level, materials),
            ..Self::with_surfaces(level, walls, floor.clone(), ceiling.clone(), water.clone())
        }
    }

    fn with_surfaces(
        level: &LevelDef,
        walls: &[WallAabb],
        floor: WalkableFloor,
        ceiling: WalkableCeiling,
        water: WaterVolumes,
    ) -> Self {
        let mut level_surfaces = None;
        let model_stock = level
            .props
            .iter()
            .filter_map(|prop| {
                let parts = crate::engine::props::model_collision::stock(prop)?;
                let surfaces = level_surfaces.get_or_insert_with(|| LevelSurfaces::new(level));
                let fixed = SharedFixedShape::from_stock(prop, parts, surfaces);
                Some(FixedPropShape {
                    shape: fixed.shape,
                    position: fixed.pose,
                    friction: 0.7,
                    restitution: 0.02,
                })
            })
            .collect();
        Self {
            walls: level.item_collision_aabbs_from(walls),
            rails: guardrail_geometry(level),
            floor,
            surfaces: FloorSurfaces::default(),
            belt_frame_seconds: None,
            surface_materials: SurfaceMaterials::from_level(level),
            ceiling,
            water,
            model_stock,
            fixed_props: Vec::new(),
            recovery_space: RecoverySpace::from_level(level, walls),
            runtime: None,
            capture_trigger_paths: true,
            contact_history: ContactHistory::None,
            pending_player: None,
            pending_doors: Vec::new(),
            accumulator: 0.0,
            simulation: SimulationState::default(),
            stats: PhysicsStats::default(),
            #[cfg(not(target_arch = "wasm32"))]
            worker_pool: None,
        }
    }

    /// Copies resolved physical material coefficients once. No images or
    /// material tables are consulted by the solver's per-frame work.
    #[must_use]
    pub fn from_level_with_materials(
        level: &LevelDef,
        walls: &[WallAabb],
        materials: &MaterialTable,
    ) -> Self {
        Self {
            surfaces: FloorSurfaces::from_level(level, materials),
            ..Self::from_level(level, walls)
        }
    }

    /// Selects an explicit bounded pool for developer comparisons. It can be
    /// configured before the first spawn and does not reset solver history.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_worker_pool(&mut self, pool: Arc<rayon::ThreadPool>) {
        self.worker_pool = Some(Arc::clone(&pool));
        if let Some(runtime) = self.runtime.as_mut() {
            #[cfg(feature = "parallel-physics")]
            runtime.world.set_thread_pool(Some(Arc::clone(&pool)));
            runtime.worker_pool = Some(pool);
        }
    }

    pub(in crate::engine::physics) fn initialize(
        &mut self,
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        serial_solver_pool: Arc<rayon::ThreadPool>,
    ) -> &mut Runtime {
        self.runtime.get_or_insert_with(|| {
            let mut world = PhysicsWorld {
                gravity: Vector::new(0.0, -GRAVITY, 0.0),
                integration_parameters: IntegrationParameters {
                    dt: FIXED_STEP,
                    // A fast small item can meet two surfaces in one interval.
                    max_ccd_substeps: 2,
                    // Five-centimetre contact reuse and five-millimetre CCD
                    // slop are too coarse for cups and thin door leaves.
                    contact_recycling: false,
                    normalized_allowed_linear_error: 0.001,
                    // Rigid terrain needs a stiffer constraint than Rapier's
                    // human-size default: the native 5 kg / 25 g collision
                    // otherwise compresses its floor contact by centimetres.
                    static_contact_softness: SpringCoefficients::new(240.0, 1.0),
                    ..IntegrationParameters::default()
                },
                ..PhysicsWorld::default()
            };
            // Clearing a configured Rapier pool selects Rayon's global pool.
            // Always bind a bounded pool, including the one-worker reference.
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            world.set_thread_pool(Some(
                self.worker_pool
                    .clone()
                    .unwrap_or_else(|| Arc::clone(&serial_solver_pool)),
            ));
            let floor_contacts = install_static(
                &mut world,
                &self.walls,
                &self.floor,
                &self.ceiling,
                &self.surfaces,
            );
            install_guardrails(&mut world, &self.rails);
            for fixed in self.model_stock.iter().chain(&self.fixed_props) {
                fixed.install(&mut world);
            }
            let static_count = world.colliders.len();
            let (player, player_collider) = world.insert(
                RigidBodyBuilder::kinematic_position_based()
                    .translation(Vector::new(0.0, -1000.0, 0.0)),
                ColliderBuilder::cuboid(PLAYER_RADIUS, 0.9, PLAYER_RADIUS)
                    .friction(0.7)
                    .collision_groups(PLAYER_LOCOMOTION_GROUPS),
            );
            let mut initialized = Runtime {
                world,
                floor_contacts,
                pending_fracture_queries: None,
                capture_trigger_paths: self.capture_trigger_paths,
                entries: BTreeMap::new(),
                shared_releases: BTreeSet::new(),
                break_fragment_count: 0,
                ragdolls: BTreeMap::new(),
                contact_aliases: std::collections::HashMap::new(),
                held: None,
                player,
                player_collider,
                player_height: 1.8,
                player_half: PLAYER_RADIUS,
                doors: Vec::new(),
                dirty_query_colliders: Vec::new(),
                player_velocity: Vec3::ZERO,
                carry_follow_velocity: Vec3::ZERO,
                previous_player: None,
                control_player: None,
                control_remainder: 0.0,
                last_player: None,
                static_count,
                impacts: VecDeque::with_capacity(MAX_IMPACTS),
                breakables: BTreeMap::new(),
                next_break_fragment: prop_fracture::first_fragment_key(),
                pistol_casings: VecDeque::new(),
                retired_break_parts: Vec::new(),
                impact_budget: ImpactBudget::default(),
                contact_onsets: ContactOnsets::default(),
                frame_contacts: FrameContacts::default(),
                wake_sweeps: Vec::new(),
                wake_targets: Vec::new(),
                recovery: RecoveryState::default(),
                water_work: Vec::new(),
                contact_solver: ContactSolver::default(),
                #[cfg(not(target_arch = "wasm32"))]
                worker_pool: self.worker_pool.clone(),
                #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
                serial_solver_pool,
                #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
                solver_pool_policy: SolverPoolPolicy::default(),
            };
            if let Some(context) = self.pending_player {
                initialized.previous_player = Some(context.feet);
                initialized.control_player = Some(context);
                initialized.last_player = Some(context);
                initialized.update_player(context);
                initialized.update_doors(&self.pending_doors, true);
            }
            initialized.refresh_queries();
            Box::new(initialized)
        })
    }

    /// Adds a body from unscaled model bounds and an original-model-origin pose.
    ///
    /// # Errors
    /// Returns an error for invalid dimensions/parameters, duplicate keys or
    /// the ordinary item limit. Rejection leaves the world unchanged.
    pub fn spawn(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_oriented(
            key,
            def,
            bounds,
            position,
            Quat::from_rotation_y(yaw),
            scale,
        )
    }

    /// Adds a body at a full authored orientation. Validation precedes mutation.
    ///
    /// # Errors
    /// Rejects nonfinite/zero rotations and the ordinary bounded spawn errors.
    pub fn spawn_oriented(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        input_rotation: Quat,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_with_admission(
            key,
            def,
            bounds,
            ItemPose {
                position,
                rotation: input_rotation,
            },
            scale,
            ItemAdmission::Ordinary,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one body admission transaction; splitting would duplicate solver bootstrap state"
    )]
    pub(super) fn spawn_with_admission(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        input_pose: ItemPose,
        scale: f32,
        admission: ItemAdmission,
    ) -> Result<(), String> {
        def.validate()?;
        let initial = validated_item_pose(input_pose, 1.0e-6)
            .ok_or("physics position and orientation must be finite and within world bounds")?;
        let ItemPose { position, rotation } = initial;
        if let Some(runtime) = &self.runtime {
            runtime.validate_item_admission(key, admission)?;
        }
        let (shape, center, radius) = model_shape(def, bounds, scale)?;
        let physical_mass = mass_properties(&shape, def, center, scale)?;
        let npc_only = def.npc_only_movement;
        let mounted = admission == ItemAdmission::Mounted;
        let water = (def.motion == BodyMotion::Dynamic && !npc_only && !self.water.is_empty())
            .then(|| WaterBody::new(&shape, def.water.unwrap_or_default(), scale, def.mass_kg))
            .transpose()?;
        let motion = if mounted {
            BodyMotion::Fixed
        } else {
            def.motion
        };
        let builder = match motion {
            BodyMotion::Fixed => RigidBodyBuilder::fixed(),
            BodyMotion::Dynamic if npc_only => RigidBodyBuilder::fixed(),
            BodyMotion::Dynamic => RigidBodyBuilder::dynamic(),
            BodyMotion::Kinematic => RigidBodyBuilder::kinematic_position_based(),
        }
        .pose(pose(add(position, rotation.mul_vec3(center)), rotation))
        .linear_damping(def.linear_damping)
        .angular_damping(def.angular_damping)
        .ccd_enabled(def.motion == BodyMotion::Dynamic)
        .can_sleep(true);
        let groups = if motion == BodyMotion::Dynamic {
            loose_item_groups()
        } else {
            InteractionGroups::all()
        };
        let collider = ColliderBuilder::new(shape.clone())
            .collision_groups(groups)
            .mass_properties(physical_mass)
            // A small, scale-aware solver skin leaves the core shape clear of
            // resting contacts, so CCD can detect the next floor impact after
            // a heavy body strikes a light sleeper. This is Rapier's contact
            // margin; render/model transforms are never lifted independently.
            .contact_skin((shape.compute_local_aabb().extents().min_element() * 0.1).min(0.002))
            .friction(def.friction)
            .restitution(def.restitution)
            .user_data(u128::from(key).saturating_add(1));
        #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
        let serial_solver_pool = crate::engine::runtime_work::serial_pool()?;
        let runtime = self.initialize(
            #[cfg(all(feature = "parallel-physics", not(target_arch = "wasm32")))]
            serial_solver_pool,
        );
        let (body, collider_handle) = runtime.world.insert(builder, collider);
        // Collider attachment computes mass properties immediately. The body
        // pose is a reference frame, so interpolate its actual mass center for
        // compounds whose balance point differs from the model bounds center.
        let interpolation_center = runtime.world.bodies.get(body).map_or(center, |rigid_body| {
            add(center, point(rigid_body.local_center_of_mass()))
        });
        let trigger_path = TriggerPath::new(initial, center, &shape, runtime.capture_trigger_paths);
        if admission == ItemAdmission::BreakFragment {
            runtime.break_fragment_count = runtime.break_fragment_count.saturating_add(1);
        }
        let _previous = runtime.entries.insert(
            key,
            BodyEntry {
                admission,
                body,
                collider: collider_handle,
                motion,
                access: if npc_only {
                    ItemAccess::NpcOnly
                } else if admission == ItemAdmission::Ordinary && def.allows_player_pickup() {
                    ItemAccess::PlayerPickup
                } else {
                    ItemAccess::Ordinary
                },
                authored: false,
                dormant: npc_only,
                center,
                interpolation_center,
                radius,
                shape,
                authored_pose: initial,
                dormant_pose: initial,
                reset_group: def.reset_group.as_deref().map(Into::into),
                previous: initial,
                current: initial,
                replica_render: None,
                replica_target: None,
                solver_pose: None,
                trigger_path,
                impact_motion: ImpactMotion::default(),
                impact_cooldown: 0.0,
                release: crate::engine::physics::ImpactRelease::Natural,
                release_serial: 0,
                originating_release: crate::engine::physics::ImpactRelease::Natural,
                release_source: key,
                release_incident: 0,
                recovery: RecoveryTracker::new(initial),
                water,
            },
        );
        if matches!(admission, ItemAdmission::Ordinary | ItemAdmission::Mounted) {
            runtime.refresh_queries();
        } else {
            runtime.request_fracture_query_refresh();
        }
        Ok(())
    }

    /// Caches a bounded explicit fixed collider independently of movable-body
    /// capacity. Scenery remains in its static render and lighting batches.
    ///
    /// # Errors
    /// Rejects non-fixed/implicit profiles, invalid shapes or transforms and
    /// more than [`MAX_FIXED_PROP_SHAPES`] explicit fixed placements. No
    /// partial insertion occurs.
    pub fn install_fixed_shape(
        &mut self,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.install_fixed_shape_oriented(def, bounds, position, Quat::from_rotation_y(yaw), scale)
    }

    /// Installs fixed scenery at its full original-model-origin orientation.
    ///
    /// # Errors
    /// Rejects invalid rotation or the ordinary fixed-shape limits.
    pub fn install_fixed_shape_oriented(
        &mut self,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        input_rotation: Quat,
        scale: f32,
    ) -> Result<(), String> {
        def.validate()?;
        if def.motion != BodyMotion::Fixed || def.shape.is_none() {
            return Err("fixed scenery requires an explicit fixed shape".into());
        }
        if self.fixed_props.len() >= MAX_FIXED_PROP_SHAPES {
            return Err(format!(
                "explicit fixed physics shape limit reached ({MAX_FIXED_PROP_SHAPES})"
            ));
        }
        let length = input_rotation.length_squared();
        if !position.is_finite()
            || position.abs().max_element() > 100_000.0
            || !input_rotation.is_finite()
            || !length.is_finite()
            || length < 0.000_001
        {
            return Err("fixed physics pose must be finite and within world bounds".into());
        }
        let (shape, center, _) = model_shape(def, bounds, scale)?;
        let rotation = input_rotation.normalize();
        let fixed = FixedPropShape {
            shape,
            position: pose(add(position, rotation.mul_vec3(center)), rotation),
            friction: def.friction,
            restitution: def.restitution,
        };
        if let Some(runtime) = self.runtime.as_mut() {
            fixed.install(&mut runtime.world);
            runtime.static_count = runtime.static_count.saturating_add(1);
        }
        self.fixed_props.push(fixed);
        Ok(())
    }

    /// Installs the level's authored fixed rigid profiles using the same model
    /// bounds and floor-origin transforms in load and compiler validation.
    pub(crate) fn install_level_fixed_props(
        &mut self,
        level: &LevelDef,
        surfaces: &crate::engine::level::LevelSurfaces<'_>,
        catalog: &crate::engine::assets::AssetCatalog,
        assets: &mut crate::engine::props::PropAssets,
    ) -> Result<(), String> {
        for prop in level
            .props
            .iter()
            .filter(|prop| prop.has_fixed_physics_shape())
        {
            crate::engine::resources::checkpoint()?;
            let Some(definition) = &prop.physics else {
                continue;
            };
            let (min, max) =
                crate::engine::props::rigid_model_bounds(assets, catalog, &prop.model)?;
            let position = Vec3::new(
                prop.x,
                surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
                prop.z,
            );
            self.install_fixed_shape_oriented(
                definition,
                (Vec3::from_array(min), Vec3::from_array(max)),
                position,
                prop.orientation(),
                prop.scale,
            )?;
        }
        Ok(())
    }

    /// Retains an authored movable item exactly at its saved pose until pickup,
    /// a gameplay activation or an active dynamic body's meaningful impact.
    /// Fixed definitions remain permanently fixed; no map opt-in is required.
    ///
    /// # Errors
    /// Returns the same bounded validation, duplicate and capacity errors as spawn.
    pub fn spawn_authored(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_authored_oriented(
            key,
            def,
            bounds,
            position,
            Quat::from_rotation_y(yaw),
            scale,
        )
    }

    /// Preserves a saved full pose, dormant until the existing activation paths.
    ///
    /// # Errors
    /// Returns bounded pose, duplicate and capacity validation errors.
    pub fn spawn_authored_oriented(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        rotation: Quat,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn_oriented(key, def, bounds, position, rotation, scale)?;
        if let Some(runtime) = self.runtime.as_mut() {
            if let Some(entry) = runtime.entries.get_mut(&key) {
                entry.authored = true;
            }
            runtime.restore_authored_body(key);
        }
        Ok(())
    }

    /// Adds an item only when its actual physical shape has clear space. This
    /// is the bounded `/give` path; authored placements use `spawn_authored`.
    ///
    /// # Errors
    /// Returns the regular spawn errors or a blocked-placement error. An
    /// overlapping candidate is removed before returning, preserving capacity.
    pub fn spawn_if_clear(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        self.spawn(key, def, bounds, position, yaw, scale)?;
        let blocked = self.runtime.as_ref().is_some_and(|runtime| {
            let Some(entry) = runtime.entries.get(&key) else {
                return true;
            };
            let Some(body) = runtime.world.bodies.get(entry.body) else {
                return true;
            };
            let filter = query_filter().exclude_collider(entry.collider);
            runtime
                .world
                .intersect_shape(*body.position(), entry.shape.as_ref(), filter)
                .next()
                .is_some()
        });
        if blocked {
            let _removed = self.remove(key);
            return Err("physics spawn is blocked by another body or world geometry".into());
        }
        Ok(())
    }

    /// Places a dormant movable body at the player, checking its full shape
    /// against scenery, doors and other items. Only the player is excluded.
    ///
    /// # Errors
    /// Rejects fixed profiles, ordinary spawn failures and penetrating poses.
    /// A rejected candidate is removed without leaving occupied body capacity.
    pub fn spawn_dormant_if_clear(
        &mut self,
        key: u64,
        def: &PhysicsDef,
        bounds: (Vec3, Vec3),
        position: Vec3,
        yaw: f32,
        scale: f32,
    ) -> Result<(), String> {
        if !def.motion.is_movable() {
            return Err("dormant placement requires a movable physics profile".into());
        }
        self.spawn_authored(key, def, bounds, position, yaw, scale)?;
        let blocked = self.runtime.as_ref().is_none_or(|runtime| {
            let Some(entry) = runtime.entries.get(&key) else {
                return true;
            };
            let Some(body) = runtime.world.bodies.get(entry.body) else {
                return true;
            };
            let filter = query_filter()
                .exclude_collider(entry.collider)
                .exclude_rigid_body(runtime.player);
            runtime
                .world
                .intersect_shape(*body.position(), entry.shape.as_ref(), filter)
                .any(|(_, collider)| {
                    // Contact within the solver's millimetre-scale floor
                    // tolerance is allowed; actual overlap remains blocked.
                    !shape_contact(
                        body.position(),
                        entry.shape.as_ref(),
                        collider.position(),
                        collider.shape(),
                        0.0,
                    )
                    .is_ok_and(|contact| {
                        let tolerance = if collider.parent().is_none() {
                            0.002
                        } else {
                            1.0e-5
                        };
                        contact.is_none_or(|point| point.dist >= -tolerance)
                    })
                })
        });
        if blocked {
            let _removed = self.remove(key);
            return Err("dormant placement is blocked by another body or world geometry".into());
        }
        Ok(())
    }
}

impl Runtime {
    fn validate_item_admission(&self, key: u64, admission: ItemAdmission) -> Result<(), String> {
        if self.entries.contains_key(&key) {
            return Err("physics key already exists".into());
        }
        match admission {
            ItemAdmission::Ordinary | ItemAdmission::Mounted
                if self
                    .entries
                    .len()
                    .saturating_sub(self.transient_item_count())
                    >= MAX_BODIES
                    || self.ordinary_solver_body_count()
                        >= crate::engine::physics::MAX_SOLVER_BODIES =>
            {
                Err(format!("physics body limit reached ({MAX_BODIES})"))
            }
            ItemAdmission::BreakFragment
                if self.break_fragment_count >= crate::engine::physics::MAX_BREAK_FRAGMENTS =>
            {
                Err("break fragment reserve exhausted".into())
            }
            ItemAdmission::PistolCasing
                if self.pistol_casings.len() >= crate::engine::physics::MAX_PISTOL_CASINGS =>
            {
                Err("pistol casing reserve exhausted".into())
            }
            ItemAdmission::Ordinary
            | ItemAdmission::Mounted
            | ItemAdmission::BreakFragment
            | ItemAdmission::PistolCasing => Ok(()),
        }
    }

    const fn transient_item_count(&self) -> usize {
        self.break_fragment_count
            .saturating_add(self.pistol_casings.len())
    }

    pub(in crate::engine::physics) fn ordinary_solver_body_count(&self) -> usize {
        self.owned_body_count()
            .saturating_sub(self.transient_item_count())
    }
}
