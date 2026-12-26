//! CPU eligibility and invalidation rules for current-pose lighting queries.
use crate::engine::spatial::Aabb;
use glam::Vec3;

#[derive(Clone, Copy, PartialEq)]
pub(in crate::engine) struct GeometryKey {
    pub asset: usize,
    pub actor: u64,
    pub pose: u64,
}

impl GeometryKey {
    pub const fn can_refit(&self, other: &Self) -> bool {
        self.asset == other.asset && self.actor == other.actor
    }
}

#[derive(PartialEq)]
pub(in crate::engine) struct PoseKey {
    pub identity: usize,
    pub geometry: GeometryKey,
    pub transform: [f32; 16],
    pub opacity: u32,
    pub tint: u64,
    pub image: usize,
}

pub(in crate::engine) fn materials_changed(previous: &[PoseKey], current: &[PoseKey]) -> bool {
    previous.len() != current.len()
        || previous.iter().zip(current).any(|(old, new)| {
            old.identity != new.identity
                || !old.geometry.can_refit(&new.geometry)
                || old.tint != new.tint
                || old.image != new.image
        })
}

pub(in crate::engine) fn ambient_changed(previous: &[PoseKey], current: &[PoseKey]) -> bool {
    previous.len() != current.len()
        || previous.iter().zip(current).any(|(old, new)| {
            old.identity != new.identity
                || old.geometry != new.geometry
                || old.image != new.image
                || old.opacity != new.opacity
                || old.tint != new.tint
                || old.transform[..12] != new.transform[..12]
        })
}

pub(in crate::engine) const fn ambient_needs_reset(
    pending: bool,
    changed: bool,
    previous_count: u32,
    count: u32,
) -> bool {
    pending || changed || previous_count != count
}

pub(in crate::engine) fn ambient_reach(bounds: &Aabb) -> f32 {
    Vec3::from_array(bounds.max)
        .distance(Vec3::from_array(bounds.min))
        .max(0.01)
        * 1.01
}
