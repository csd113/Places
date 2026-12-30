//! Whitelist shared by the player-form commands and script admission.
//! Prop Hunt uses its own eligibility rules over installed placements.

use glam::Vec3;

/// Position of the footprint centre on the bottom of a measured model.
/// Callers supply bounds in the frame whose axes define the footprint.
pub(crate) const fn foot_anchor(min: Vec3, max: Vec3) -> Vec3 {
    Vec3::new(
        f32::midpoint(min.x, max.x),
        min.y,
        f32::midpoint(min.z, max.z),
    )
}

/// Portable characters explicitly admitted alongside the shared pickup list.
/// Structural props and trees never enter this opt-in list.
pub const CHARACTER_MODELS: &[&str] = &[
    "spooner-man",
    "mannequin",
    "rat",
    "skeleton",
    "carved-pumpkin",
    "sheet-ghost",
    "pumpkin-skeleton",
    "sheet-ghost-cat",
    "beach:seagull",
    "beach:crab",
    "beach:fish",
    "entity:cockroach",
];

/// Portable furniture admitted as forms without granting developer pickup access.
pub const PROP_FORM_MODELS: &[&str] = &["core:chair", "core:cabinet"];

/// Friendly command names resolve to the existing catalog assets.
#[must_use]
pub fn canonical_model_id(id: &str) -> &str {
    match id {
        "party_cup" => "arcade:party_cup_confetti",
        "spooner_man" => "spooner-man",
        other => other,
    }
}

/// Shared, explicit eligibility for list/completion and actual selection.
#[must_use]
pub fn is_eligible(id: &str) -> bool {
    let canonical = canonical_model_id(id);
    super::pickup_catalog::find(canonical).is_some()
        || CHARACTER_MODELS.contains(&canonical)
        || PROP_FORM_MODELS.contains(&canonical)
}
