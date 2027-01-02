//! Families of authored records. The level module exports their public names.
//! Defaults shared by multiple records use the same Serde hooks here.

pub(super) mod actions;
pub(super) mod atmosphere;
pub(super) mod components;
pub(super) mod decals;
pub(super) mod doors;
pub(super) mod flights;
pub(super) mod lights;
pub(super) mod presentation;
pub(super) mod props;
pub(super) mod rooms;
pub(super) mod routes;
pub(super) mod structures;
pub(super) mod walls;
pub(super) mod water;

pub(super) const fn default_true() -> bool {
    true
}

/// `skip_serializing_if` helper: a default-true flag is never written.
///
/// Takes a reference because that is serde's `skip_serializing_if` contract.
#[must_use]
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "Serde requires a reference for skip_serializing_if even though bool is Copy."
)]
pub(super) const fn bool_is_true(value: &bool) -> bool {
    *value
}
