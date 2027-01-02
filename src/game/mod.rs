//! Shared playable sessions and the native Places application.

mod app;
pub mod bench;
pub mod console;
pub mod display;
pub mod input;
mod locomotion;
pub mod movement_probe;
mod multiplayer;
mod persistence;
pub mod presentation;
pub(crate) mod session;
pub mod settings;
mod travel;
pub mod ui;

pub use crate::engine::pickup_catalog;
pub use app::run;
pub use session::{
    AppState, CROUCH_EYE_HEIGHT, CROUCH_JUMP_APEX_M, CROUCH_TRANSITION_SECONDS, CollisionWorld,
    DispatchReport, EYE_HEIGHT, GRAVITY, Game, JUMP_APEX_M, JUMP_VELOCITY, LADDER_CLIMB_SPEED,
    LADDER_INTENT_THRESHOLD, LADDER_SIDE_SPEED_FACTOR, MAX_PITCH, MAX_SIM_DELTA, Stance, TWO_PI,
    VERTICAL_SUBSTEP, WADE_DEPTH, WATER_EXIT_EYE_CLEARANCE_M, WATER_EXIT_STEP_M,
    actions as gameplay_actions, companion_tool, player_model, player_shape, representation,
    runtime as gameplay_runtime, spawn_eye_y, spawn_position, tools, zombie_horde,
};
pub use settings::player_colour;
pub use ui::{perf_overlay, world_labels};
