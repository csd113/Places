//! Entity routes: map-authored movement and pose playback for placed
//! characters.
//!
//! A [`crate::engine::level::EntityRouteDef`] names a placed prop instance and an
//! ordered list of steps. This module resolves those definitions against the
//! level once at load and advances each route's deterministic runtime state
//! against the same collision world the player uses, so an authored route
//! cannot walk a character through a wall, off a floor or through a step it
//! could not climb.
//!
//! ```text
//! level.routes[]                resolved once at load
//!       |
//!       v
//! EntityRoutes (definitions) -> RouteState (position/yaw/step/cue)
//!       |                              |
//!       |  advance(delta, walls/floor) |
//!       v                              v
//!   EntityFrame { instance_id, transform, PoseCue, opacity, GlowCue } per frame -> renderer
//! ```
//!
//! Identity is the placed-instance id, exactly like labels and interactions,
//! so two copies of one model run independent routes. A route never mutates
//! the collision world, and a blocked step stalls in place and reports once
//! instead of teleporting or tunnelling.
//!
//! [`PoseCue`] lives here (rather than in the renderer) so the gameplay-side
//! runtime and the renderer share one pose vocabulary without a dependency
//! cycle between `game` and `render`.

use glam::{Vec2, Vec3};

use crate::engine::collision::{WallAabb, resolve_player_collision_for_body_indexed};
use crate::engine::level::{
    LevelDef, LevelSurfaces, PROP_FALLBACK_SIZE, RouteStepDef, WalkableFloor,
};
use crate::engine::logging;

/// Stable handle to one object inside a [`DynamicScene`](crate::engine::render::common::dynamic::DynamicScene).
///
/// Handles are never reused: despawning increments the scene's id counter, so a
/// stale handle resolves to `None` instead of silently addressing a new object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DynamicId(pub(in crate::engine) u32);

/// A finite local joint pose owned by authoritative gameplay.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JointPose {
    pub translation: Vec3,
    pub rotation: glam::Quat,
    pub scale: Vec3,
}
impl JointPose {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.translation.is_finite()
            && self.translation.abs().max_element() <= 100.0
            && self.rotation.is_finite()
            && (self.rotation.length_squared() - 1.0).abs() < 0.001
            && self.scale.is_finite()
            && self.scale.min_element() > 0.001
            && self.scale.max_element() <= 10.0
    }
}

/// One explicit pose request for an entity-driven character.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum PoseCue {
    /// Loop the rig's idle clip (or the first clip / procedural idle).
    Idle,
    /// Loop the walk or run clip, time-scaled so one gait cycle matches the
    /// route speed and the authored stride.
    Walk { speed_mps: f32 },
    /// Named locomotion with phase driven by measured travel / authored stride.
    Gait { name: String, speed_mps: f32 },
    /// Encounter mannequin gait with independent render-only upper-body motion.
    #[serde(skip)]
    ZombieGait {
        speed_mps: f32,
        swing_progress: Option<f32>,
        flinch_progress: Option<f32>,
    },
    /// Gameplay-timed character action with a brief visual entry blend. Unlike
    /// Sample, this must never own a moving solid's collision transform.
    Action { name: String, progress: f32 },
    /// Play a named clip; `once` holds the last pose and reports completion,
    /// `paused` freezes the current time.
    Clip {
        name: String,
        once: bool,
        paused: bool,
    },
    /// Ease a named clip's time toward a normalized position in `0..=1`
    /// instead of playing it. A lever, switch or drawer is authored as a clip
    /// whose first key is one rest position and whose last key is the other:
    /// re-targeting mid-travel reverses from the current pose with no snap and
    /// no restart at an endpoint.
    Scrub { name: String, target: f32 },
    /// Exact gameplay-owned clip fraction. No renderer clock or crossfade is
    /// permitted: moving solid nodes and their picture share this sample.
    Sample { name: String, progress: f32 },
    /// Final gameplay-owned local pose. The renderer applies no second clock,
    /// IK solver or aim calculation to these exact samples.
    Articulated {
        name: String,
        progress: f32,
        joints: Vec<JointPose>,
    },
    /// Gameplay-owned blended sample shared by collision and rendering.
    SampleBlend {
        name: String,
        progress: f32,
        from: String,
        from_progress: f32,
        weight: f32,
    },
}

impl PoseCue {
    /// The clip name this cue plays or scrubs, when it names one.
    #[must_use]
    pub fn clip_name(&self) -> Option<&str> {
        match self {
            Self::Clip {
                name,
                once: _,
                paused: _,
            }
            | Self::Scrub { name, target: _ }
            | Self::Gait { name, speed_mps: _ }
            | Self::Action { name, progress: _ }
            | Self::Sample { name, progress: _ }
            | Self::Articulated {
                name,
                progress: _,
                joints: _,
            }
            | Self::SampleBlend {
                name,
                progress: _,
                from: _,
                from_progress: _,
                weight: _,
            } => Some(name),
            Self::ZombieGait {
                speed_mps,
                swing_progress: _,
                flinch_progress: _,
            } => Some(if *speed_mps > 0.01 {
                "run_arms_forward"
            } else {
                "pose_arms_forward"
            }),
            Self::Idle | Self::Walk { speed_mps: _ } => None,
        }
    }
}

/// Turning speed for route facing, in degrees per second.
pub const ENTITY_TURN_RATE_DEGREES_PER_SECOND: f32 = 240.0;

/// Distance at which a `move_to` step counts as arrived, in metres.
pub const ENTITY_ARRIVE_EPS_M: f32 = 0.02;

/// Facing tolerance at which a `face` step completes, in radians.
pub const ENTITY_FACE_EPS_RAD: f32 = 0.02;

/// Largest single simulation step, in seconds.
///
/// The route avoids burning an unbounded frame on many substeps after a hitch,
/// exactly as the player's vertical integrator does (the same 0.1 s clamp).
pub const ENTITY_MAX_STEP_S: f32 = 0.1;

/// Fixed movement substep, in seconds.
pub const ENTITY_SUBSTEP_S: f32 = 1.0 / 60.0;

/// Largest climb or drop one substep may follow without blocking, in metres.
pub const ENTITY_STEP_HEIGHT_M: f32 = 0.3;

/// Smallest movement-disc radius, in metres.
///
/// The route runtime and the level validator share this floor so the runtime
/// disc can never exceed the validated one: validation samples the path at
/// `max(footprint) * 0.5` clamped to this minimum, and the runtime uses
/// `min(footprint) * 0.5` clamped to the same minimum.
pub const ENTITY_MIN_RADIUS_M: f32 = 0.08;

/// Depenetration distance above which a wall counts as blocking, in metres.
pub const ENTITY_BLOCK_EPS_M: f32 = 1.0e-3;

/// One resolved route: the authored steps plus the placement facts the
/// simulation needs (spawn, footprint, body height).
#[derive(Clone, Debug, PartialEq)]
pub struct EntityRoute {
    /// Stable per-instance id of the placed prop this route drives.
    pub instance_id: String,
    /// Restart at step 0 after the last step completes.
    pub looped: bool,
    /// The authored steps, in order.
    pub steps: std::sync::Arc<[RouteStepDef]>,
    /// World position of the entity's base at spawn (floor-resolved).
    pub spawn_position: Vec3,
    /// Authored spawn yaw, in degrees.
    pub spawn_yaw_degrees: f32,
    /// Collision disc radius in metres (the narrower footprint axis).
    pub radius: f32,
    /// Collision body height in metres.
    pub body_height: f32,
    /// Largest surface rise the body walks up, in metres.
    ///
    /// An authored `nav_agent` body supplies it, so a route and the AI that
    /// drives the same actor share one movement limit; without one the
    /// historical [`ENTITY_STEP_HEIGHT_M`] applies.
    pub step_height: f32,
}

/// A spawn point supplies the same path validation inputs as a placement.
pub(crate) struct RouteOwner<'a> {
    pub position: Vec3,
    pub yaw: f32,
    pub size: [f32; 3],
    pub components: &'a [crate::engine::level::ComponentDef],
    pub solid: bool,
    pub model: &'a str,
}

impl<'a> RouteOwner<'a> {
    pub fn resolve(
        level: &'a LevelDef,
        surfaces: &LevelSurfaces<'_>,
        ids: &[String],
        id: &str,
    ) -> Option<Self> {
        if let Some(prop) = ids
            .iter()
            .position(|value| value == id)
            .and_then(|i| level.props.get(i))
        {
            return Some(Self {
                position: Vec3::new(
                    prop.x,
                    surfaces.floor_y_at(prop.x, prop.z).unwrap_or(0.0) + prop.y,
                    prop.z,
                ),
                yaw: prop.rotation_degrees,
                size: prop.resolved_size(PROP_FALLBACK_SIZE),
                components: &prop.components,
                solid: prop.solid,
                model: &prop.model,
            });
        }
        let point = level.spawn_points.iter().find(|point| point.id == id)?;
        let template = level
            .spawn_templates
            .iter()
            .find(|template| template.id == point.template)?;
        Some(Self {
            position: Vec3::new(
                point.x,
                point
                    .y
                    .or_else(|| surfaces.floor_y_at(point.x, point.z))
                    .unwrap_or(0.0),
                point.z,
            ),
            yaw: point.yaw_degrees,
            size: spawn_size(&template.model, template.scale),
            components: &template.components,
            solid: false,
            model: &template.model,
        })
    }
}

pub(super) fn spawn_size(model: &str, scale: f32) -> [f32; 3] {
    crate::engine::assets::AssetCatalog::installed()
        .placeable(model)
        .and_then(|entry| entry.size)
        .unwrap_or(PROP_FALLBACK_SIZE)
        .map(|side| side * scale)
}

/// Every route resolved against a placed actor or spawn point.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntityRoutes {
    pub(super) routes: Vec<EntityRoute>,
}

impl EntityRoutes {
    /// An empty set: no entity moves.
    #[must_use]
    pub const fn new() -> Self {
        Self { routes: Vec::new() }
    }

    /// Resolves every authored route against the level's props.
    ///
    /// A route naming an unknown instance, carrying no steps or non-finite
    /// data is skipped; a loaded level has already been validated, so this is
    /// defensive exactly as the trigger and interactable resolvers are.
    #[must_use]
    pub fn from_level(level: &LevelDef) -> Self {
        let surfaces = LevelSurfaces::new(level);
        let ids = level.prop_instance_ids();
        let mut routes = Vec::new();
        for def in &level.routes {
            let id = def.id.trim();
            if id.is_empty() || def.steps.is_empty() {
                continue;
            }
            let Some(owner) = RouteOwner::resolve(level, &surfaces, &ids, id) else {
                continue;
            };
            let size = owner.size;
            if !owner.position.is_finite()
                || !owner.yaw.is_finite()
                || !size.iter().all(|value| value.is_finite() && *value > 0.0)
            {
                continue;
            }
            // The movement disc uses the narrower footprint axis: an elongated
            // body (a rat, a walking skeleton) must still fit doorways. Route
            // validation checks the whole authored path against the wider
            // extent clamped to the same minimum, so the runtime disc never
            // allows a wall overlap the map did not already clear.
            // The movement body is the authored `nav_agent` when the actor
            // has one, so a route and the AI share one profile; otherwise the
            // historical size-derived disc applies.
            let body = owner.components
                .iter()
                .find_map(|component| match component {
                    crate::engine::level::ComponentDef::NavAgent {
                        radius,
                        height,
                        step_height,
                        speed_mps: _, max_slope: _
                    } => Some((*radius, *height, *step_height)),
                    crate::engine::level::ComponentDef::Health { max_hp: _, starting_hp: _, immortal: _ }
                    | crate::engine::level::ComponentDef::Interactable { prompt: _, reach: _, enabled: _, label: _ }
                    | crate::engine::level::ComponentDef::Animation { clip: _, speed: _, looped: _, playing: _ }
                    | crate::engine::level::ComponentDef::Audio { sound: _, gain: _, looped: _, enabled: _, playing: _, time_domain: _ }
                    | crate::engine::level::ComponentDef::Light { enabled: _, switchable: _, emission_scale: _ }
                    | crate::engine::level::ComponentDef::Material { variants: _, current: _ }
                    | crate::engine::level::ComponentDef::State { name: _, value: _ }
                    | crate::engine::level::ComponentDef::Lifetime { seconds: _ }
                    | crate::engine::level::ComponentDef::Steam { enabled: _ }
                    | crate::engine::level::ComponentDef::Water { enabled: _ }
                    | crate::engine::level::ComponentDef::NavObstacle { size: _, affects_nav: _ }
                    | crate::engine::level::ComponentDef::Ai(_)
                    | crate::engine::level::ComponentDef::LightResponse(_)
                    // The render-side components never move the body.
                    | crate::engine::level::ComponentDef::Fade(_)
                    | crate::engine::level::ComponentDef::Glow(_)
                    | crate::engine::level::ComponentDef::Balloon(_)
                    | crate::engine::level::ComponentDef::Carry(_)
                    | crate::engine::level::ComponentDef::NpcPistol(_) => None,
                });
            let (radius, body_height, step_height) = body.unwrap_or_else(|| {
                (
                    (size[0].min(size[2]) * 0.5).clamp(ENTITY_MIN_RADIUS_M, 0.5),
                    size[1].clamp(0.1, 2.0),
                    ENTITY_STEP_HEIGHT_M,
                )
            });
            routes.push(EntityRoute {
                instance_id: id.to_string(),
                looped: def.looped,
                steps: def.steps.as_slice().into(),
                spawn_position: owner.position,
                spawn_yaw_degrees: owner.yaw,
                radius,
                body_height,
                step_height,
            });
        }
        Self { routes }
    }

    /// True when no route exists.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.routes.is_empty()
    }

    /// Number of routes.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.routes.len()
    }

    /// Every route, in authored order.
    #[must_use]
    pub fn routes(&self) -> &[EntityRoute] {
        &self.routes
    }

    /// The route driving `instance_id`, if any.
    #[must_use]
    pub fn get(&self, instance_id: &str) -> Option<&EntityRoute> {
        self.routes
            .iter()
            .find(|route| route.instance_id == instance_id)
    }

    /// Index of the route driving `instance_id`, if any.
    #[must_use]
    pub fn index_of(&self, instance_id: &str) -> Option<usize> {
        self.routes
            .iter()
            .position(|route| route.instance_id == instance_id)
    }
}

/// One route's deterministic runtime state.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RouteState {
    /// Current base position (feet on the resolved walkable floor).
    pub position: Vec3,
    /// Current facing, in radians (`0` faces `+Z`).
    pub yaw: f32,
    /// Index of the active step; `steps.len()` once a one-shot route finished.
    pub step: usize,
    /// Seconds spent in the active step.
    pub step_time: f32,
    /// The pose the route's own steps last requested.
    pub cue: PoseCue,
    /// True while the active step cannot make progress (wall, void or a step
    /// taller than the entity can climb). The route stalls in place.
    pub blocked: bool,
    /// Stop holds position, step and wait time until start.
    pub paused: bool,
    /// True once a non-looping route completed every step.
    pub finished: bool,
}

impl EntityRoute {
    /// Fresh state at the route's authored spawn.
    #[must_use]
    pub fn new_state(&self) -> RouteState {
        let mut state = RouteState {
            position: self.spawn_position,
            yaw: self.spawn_yaw_degrees.to_radians(),
            step: 0,
            step_time: 0.0,
            cue: PoseCue::Idle,
            blocked: false,
            paused: false,
            finished: false,
        };
        self.enter_step(&mut state, 0);
        state
    }

    /// Advances the route by `delta_seconds` in fixed substeps.
    ///
    /// A non-finite or negative delta is ignored; a large delta is clamped to
    /// [`ENTITY_MAX_STEP_S`] so a frame hitch never skips the route across a
    /// wall or a floor edge.
    pub fn advance(&self, state: &mut RouteState, delta_seconds: f32, world: &RouteWorld<'_>) {
        self.advance_with_trace(state, delta_seconds, world, |_, _| {});
    }

    pub(crate) fn advance_with_trace(
        &self,
        state: &mut RouteState,
        delta_seconds: f32,
        world: &RouteWorld<'_>,
        mut accepted_position: impl FnMut(Vec3, f64),
    ) {
        if state.finished || state.paused {
            return;
        }
        let delta = if delta_seconds.is_finite() {
            delta_seconds.clamp(0.0, ENTITY_MAX_STEP_S)
        } else {
            0.0
        };
        if delta <= 0.0 {
            return;
        }
        // `delta <= 0.1 s` and the substep is `1/60 s`: at most six substeps.
        let substeps = f32::ceil(delta / ENTITY_SUBSTEP_S).max(1.0);
        let substep = delta / substeps;
        #[expect(
            clippy::as_conversions,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "Simulation delta is capped at 0.1 seconds; ceil produces a positive integer of at most six substeps."
        )]
        let count = substeps as u32;
        for step in 0..count {
            self.advance_substep(state, substep, world);
            accepted_position(
                state.position,
                f64::from(step.saturating_add(1)) / f64::from(count),
            );
            if state.blocked || state.finished {
                break;
            }
        }
    }

    /// One fixed substep of the active step.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "bounded pose/movement arithmetic"
    )] // bounded pose/movement arithmetic
    fn advance_substep(&self, state: &mut RouteState, delta: f32, world: &RouteWorld<'_>) {
        if state.finished {
            return;
        }
        let Some(step) = self.steps.get(state.step) else {
            self.finish(state);
            return;
        };
        state.step_time += delta;
        match step {
            RouteStepDef::MoveTo { x, z, speed } => {
                let here = Vec2::new(state.position.x, state.position.z);
                let delta_to_target = Vec2::new(*x, *z) - here;
                let distance = delta_to_target.length();
                if !distance.is_finite() {
                    self.block(state, "waypoint is not finite");
                    return;
                }
                if distance <= ENTITY_ARRIVE_EPS_M {
                    self.enter_step(state, state.step + 1);
                    return;
                }
                let direction = delta_to_target / distance;
                let target_yaw = direction.x.atan2(direction.y);
                state.yaw = turn_toward(
                    state.yaw,
                    target_yaw,
                    ENTITY_TURN_RATE_DEGREES_PER_SECOND.to_radians() * delta,
                );
                let travel = (speed * delta).min(distance);
                let candidate = here + direction * travel;
                let resolved = resolve_player_collision_for_body_indexed(
                    world.index,
                    candidate,
                    self.radius,
                    state.position.y,
                    self.body_height,
                    world.walls,
                );
                if (resolved - candidate).length() > ENTITY_BLOCK_EPS_M {
                    self.block(state, "a wall blocks the path");
                    return;
                }
                let Some(floor_y) = world.floor.walk_height_near(
                    resolved.x,
                    resolved.y,
                    state.position.y,
                    self.step_height,
                ) else {
                    self.block(state, "the path leaves every walkable floor");
                    return;
                };
                if (floor_y - state.position.y).abs()
                    > self.step_height + crate::engine::collision::STEP_EPS
                {
                    self.block(state, "the path steps further than the entity can climb");
                    return;
                }
                state.position = Vec3::new(resolved.x, floor_y, resolved.y);
                state.cue = PoseCue::Walk { speed_mps: *speed };
                state.blocked = false;
                if travel >= distance {
                    // Publish the arriving step's pose in this update. Waiting
                    // for another positive delta leaves a finished route
                    // walking in place when the world is paused at arrival.
                    self.enter_step(state, state.step + 1);
                }
            }
            RouteStepDef::Face { yaw_degrees } => {
                let target = yaw_degrees.to_radians();
                state.yaw = turn_toward(
                    state.yaw,
                    target,
                    ENTITY_TURN_RATE_DEGREES_PER_SECOND.to_radians() * delta,
                );
                if angle_difference(state.yaw, target).abs() <= ENTITY_FACE_EPS_RAD {
                    state.yaw = target;
                    self.enter_step(state, state.step + 1);
                }
            }
            RouteStepDef::Wait { seconds }
            | RouteStepDef::Play {
                seconds,
                clip: _,
                looped: _,
            } => {
                state.blocked = false;
                if state.step_time >= *seconds {
                    self.enter_step(state, state.step + 1);
                }
            }
        }
    }

    /// Moves to a step, applying the step's initial pose, or finishes the
    /// route when the end is reached.
    fn enter_step(&self, state: &mut RouteState, index: usize) {
        if self.steps.is_empty() {
            self.finish(state);
            return;
        }
        if index >= self.steps.len() {
            if self.looped {
                state.step = 0;
            } else {
                self.finish(state);
                return;
            }
        } else {
            state.step = index;
        }
        state.step_time = 0.0;
        state.blocked = false;
        state.cue = match self.steps.get(state.step) {
            Some(RouteStepDef::Play {
                clip,
                looped,
                seconds: _,
            }) if !clip.trim().is_empty() => PoseCue::Clip {
                name: clip.trim().to_string(),
                once: !looped,
                paused: false,
            },
            // A walk step starts walking immediately; the first substep then
            // keeps the same cue, so the transition never flashes an idle pose.
            Some(RouteStepDef::MoveTo { speed, x: _, z: _ }) => PoseCue::Walk { speed_mps: *speed },
            _ => PoseCue::Idle,
        };
    }

    /// Ends a non-looping route, holding its final clip pose.
    ///
    /// A finished route that ended on a `play` step keeps that clip (a seated
    /// pose stays seated); a route that ended walking or waiting settles into
    /// the idle cue rather than walking in place.
    fn finish(&self, state: &mut RouteState) {
        state.step = self.steps.len();
        state.step_time = 0.0;
        state.blocked = false;
        state.finished = true;
        if !matches!(
            state.cue,
            PoseCue::Clip {
                name: _,
                once: _,
                paused: _
            }
        ) {
            state.cue = PoseCue::Idle;
        }
    }

    /// Marks the active step blocked and reports the reason once.
    fn block(&self, state: &mut RouteState, reason: &str) {
        let was_blocked = state.blocked;
        state.blocked = true;
        // A stalled route stands still rather than walking in place.
        state.cue = PoseCue::Idle;
        if was_blocked {
            return;
        }
        logging::warn_once(
            format!("entity-route-blocked:{}", self.instance_id),
            format!(
                "[entities] route `{}` is blocked: {reason}; the entity stays put",
                self.instance_id
            ),
        );
    }
}

/// The collision world a route advances against.
pub struct RouteWorld<'a> {
    pub walls: &'a [WallAabb],
    pub floor: &'a WalkableFloor,
    /// The spatial index over `walls`; it narrows the candidate set only.
    pub index: &'a crate::engine::collision_index::CollisionIndex,
}

/// One attached light the renderer places at an animated socket or offset.
#[derive(Clone, Debug, PartialEq)]
pub struct GlowCue {
    /// Animated joint/node name the light attaches to; `None` uses `offset`.
    pub socket: Option<String>,
    /// Entity-local offset in metres.
    pub offset: [f32; 3],
    /// Linear colour, each channel in `0..=1`.
    pub color: [f32; 3],
    /// Intensity before any fade scaling.
    pub intensity: f32,
    /// Reach in metres.
    pub range: f32,
    /// True multiplies the intensity by [`EntityFrame::opacity`].
    pub fade_with_opacity: bool,
}

/// One entity's per-frame handoff to the renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct EntityFrame {
    /// Placed-instance id the renderer's character is keyed by.
    pub instance_id: String,
    /// Live base position and yaw in radians, when the runtime moved the
    /// entity (a route step or an AI agent).
    ///
    /// The yaw is radians with `0` facing world `+Z`, exactly like
    /// [`RouteState::yaw`] and the renderer's `Character::set_pose`. The AI
    /// layer stores degrees and converts once at its frame handoff.
    pub transform: Option<(Vec3, f32)>,
    /// Authoritative rigid root pose, overriding yaw without changing scale.
    pub rigid_transform: Option<(Vec3, glam::Quat)>,
    /// An explicit pose override (interaction wins over the route). Absent
    /// follows the actor's own supplied locomotion or frame displacement.
    pub cue: Option<PoseCue>,
    /// An opt-in gaze overlay. Never moves the character root or seat socket.
    pub head_target: Option<Vec3>,
    /// Opacity of the entity this frame, `1.0` when it has no `fade`
    /// component.
    pub opacity: f32,
    /// Suppress colour geometry while keeping flashlight shadow coverage.
    pub shadow_only: bool,
    /// The attached light this frame, `None` when the entity has no `glow`
    /// component.
    pub glow: Option<GlowCue>,
    /// Analytic fixed-anchor balloon pose; absent for other entity types.
    pub balloon: Option<crate::engine::entities::balloon::BalloonPose>,
}

/// Shortest signed angular difference `to - from`, in radians.
#[must_use]
pub fn angle_difference(from: f32, to: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (to - from + PI).rem_euclid(TAU) - PI
}

/// Turns `current` toward `target` by at most `max_step` radians.
#[must_use]
pub fn turn_toward(current: f32, target: f32, max_step: f32) -> f32 {
    let difference = angle_difference(current, target);
    if difference.abs() <= max_step {
        target
    } else {
        max_step.mul_add(difference.signum(), current)
    }
}
