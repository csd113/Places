//! Authored entity routes, scope and steps.

use serde::{Deserialize, Serialize};

/// One authored animation route for a placed entity instance.
///
/// A route is a bounded, ordered list of steps the runtime plays through
/// against the collision world: walk to a waypoint, turn, wait, or play a
/// clip. Routes are authored by placed-instance id, exactly like interactions
/// and labels, so two copies of one model run independently.
///
/// ```json
/// { "id": "rat_1", "loop": true,
///   "steps": [
///     { "step": "move_to", "x": 18.0, "z": 6.0, "speed": 0.35 },
///     { "step": "move_to", "x": 22.0, "z": 9.0, "speed": 1.2 },
///     { "step": "wait", "seconds": 1.0 }
///   ] }
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityRouteDef {
    /// Placed actor or spawn point whose instances follow this route.
    #[serde(default)]
    pub id: String,
    /// Restart from step 0 after the last step completes.
    #[serde(default, rename = "loop")]
    pub looped: bool,
    /// The steps, in order; between 1 and [`MAX_ROUTE_STEPS`].
    pub steps: Vec<RouteStepDef>,
}

/// Assign starts at the instance's spawn. Stop holds the current step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub enum RouteControl {
    Assign { route: String },
    Start,
    Stop,
    Restart,
}

/// Bounded work per scoped action. Duplicate IDs are refused.
pub fn valid_scope(targets: &[String]) -> bool {
    (1..=64).contains(&targets.len())
        && targets.iter().enumerate().all(|(index, id)| {
            !id.is_empty()
                && id.len() <= 96
                && id.trim() == id
                && !targets.iter().take(index).any(|other| other == id)
        })
}

/// One step of an [`EntityRouteDef`].
///
/// The JSON tag is `step`, so an unknown step kind is a parse error and a
/// malformed step can never be silently skipped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum RouteStepDef {
    /// Walk in a straight line to a floor waypoint at `speed` m/s.
    MoveTo { x: f32, z: f32, speed: f32 },
    /// Turn in place to `yaw_degrees` (0 faces `+Z`, matching placements).
    Face { yaw_degrees: f32 },
    /// Stand still for `seconds`.
    Wait { seconds: f32 },
    /// Play a named clip for `seconds`; `loop` repeats it, otherwise a
    /// one-shot holds its last pose.
    Play {
        clip: String,
        seconds: f32,
        #[serde(default, rename = "loop")]
        looped: bool,
    },
}

/// Hard ceiling on the routes one level may declare.
///
/// A route drives one placed entity through a bounded step list; the runtime
/// samples them per frame, so this is an authoring bound rather than a
/// rendering budget.
pub const MAX_LEVEL_ROUTES: u64 = 256;
/// Largest number of steps one route may declare.
///
/// The bound keeps one route a short authored sequence, never an open-ended
/// script.
pub const MAX_ROUTE_STEPS: usize = 64;
/// Fastest authored route speed, in metres per second.
///
/// The character path re-skins on the CPU and the animation stride is tuned
/// for walking and running; a faster route would be a teleporting prop, not a
/// creature, so the loader refuses it.
pub const MAX_ROUTE_SPEED_MPS: f32 = 6.0;
/// Longest authored wait, in seconds.
pub const MAX_ROUTE_WAIT_SECONDS: f32 = 3600.0;
/// Longest authored clip playback, in seconds.
pub const MAX_ROUTE_PLAY_SECONDS: f32 = 3600.0;
