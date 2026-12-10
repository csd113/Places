//! Reusable rigid bodies layered beside the established player controller.

mod activation;
mod collision;
pub mod config;
mod contact_solver;
mod contacts;
mod hold;
mod impacts;
pub mod ragdoll;
mod recovery;
mod surfaces;
mod trigger_path;
mod water;
mod world;

pub use activation::ActivationReport;
pub use config::{
    BodyMotion, CompoundPart, PhysicsDef, PrimitiveShapeDef, ShapeDef, WaterPhysicsDef,
};
pub use contacts::{ContactHistory, ContactImpulse};
pub(crate) use hold::{AimedItemAction, HeldPlayerContact, HeldPlayerSlide};
pub(crate) use impacts::ImpactAudio;
pub use impacts::{ImpactEvent, ImpactRelease, ReleaseIdentity, SurfaceMaterial};
pub use recovery::{EscapeReason, RecoveryEvent, RecoveryOutcome};
pub use trigger_path::{ItemPhysicalBody, ItemTriggerBody};
pub use world::checkpoint;
pub(crate) use world::prop_fracture;
pub use world::{
    BodySnapshot, BodyState, ItemPose, ItemWorld, PhysicsStats, PlayerContext, ResetReport,
    SimulationState,
};
pub(crate) use world::{SharedBody, SharedFixedShape, SharedPickupShape};

/// Metres per second squared, shared by player and rigid-body gravity.
pub const GRAVITY: f32 = 9.8;
/// Fixed solver interval. At most twelve intervals are consumed per frame.
pub const FIXED_STEP: f32 = 1.0 / 120.0;
/// Ordinary item limit, shared by authored and given items.
pub const MAX_BODIES: usize = crate::engine::level::MAX_LEVEL_PHYSICS_PROPS;
/// Independent budget for explicit fixed prop collision shapes.
///
/// A fixed shape is scenery with one immutable collider, not a movable slot:
/// it never consumes a solver body, a dynamic render slot or a LAN item. The
/// same bound is used by authoring validation, the loader and the solver.
pub const MAX_FIXED_PROP_SHAPES: usize = 2_048;
/// Shared transient reserve for bottle, gingerbread house and snow globe fragments.
pub(crate) const MAX_BREAK_FRAGMENTS: usize = 20;
/// Independent pool for cosmetic casings, so either effect can fill its reserve.
pub(crate) const MAX_PISTOL_CASINGS: usize = 24;
/// Maximum number of item bodies, including transient debris.
pub(crate) const MAX_ITEM_BODIES: usize = MAX_BODIES
    .saturating_add(MAX_BREAK_FRAGMENTS)
    .saturating_add(MAX_PISTOL_CASINGS);
/// Ordinary items plus the articulated budget (26 mannequin equivalents).
pub const MAX_SOLVER_BODIES: usize = MAX_BODIES + ragdoll::MAX_RAGDOLLS * 15;
/// Maximum distance to the first physical surface of a pickable body.
pub const PICKUP_REACH: f32 = 2.2;
/// Forward hand target for ordinary small bodies, in metres from the eye.
pub const HOLD_DISTANCE: f32 = 0.85;

#[cfg(test)]
#[path = "../tests/settled_interpolation.rs"]
mod settled_interpolation;

#[cfg(test)]
#[path = "../tests/ragdoll.rs"]
mod ragdoll_tests;
