//! Conservative retirement proof.
//!
//! A single real opaque wall
//! face must cover the projection of the entire current posed model AND prop
//! bound. Eight corners prove coverage of the convex bound, unlike torso rays
//! or a finite surface-sampling grid which can miss an exposed finger/prop.

use glam::{Mat4, Quat, Vec3};

use crate::engine::{collision::WallAabb, physics::ItemPose, spatial::Aabb};

pub(crate) const GRIP_ALIGNMENT_SECONDS: f32 = 0.35;

pub(crate) fn grip_alignment_weight(elapsed: f32) -> f32 {
    let fraction = (elapsed / GRIP_ALIGNMENT_SECONDS).clamp(0.0, 1.0);
    fraction.powi(2) * fraction.mul_add(-2.0, 3.0)
}

/// When the bell rolls past its side, the underside of the strap faces up.
/// At the fitted Mall scale the leather spans about 8 to 13 mm above the
/// model origin. Turn the grip about the length of that strip, keeping the
/// hands on the leather while the loose body retains its measured pose.
pub(crate) fn floor_bell_grip_target(loose: ItemPose) -> Mat4 {
    let actual = Mat4::from_rotation_translation(loose.rotation, loose.position);
    if loose.rotation.mul_vec3(Vec3::Y).y >= 0.0 {
        return actual;
    }
    let underside = Mat4::from_rotation_translation(
        Quat::from_xyzw(1.0, 0.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0205, 0.0),
    );
    actual.mul_mat4(&underside)
}

/// True only when one rectangular opaque wall face hides the entire bound.
///
/// `walls` must contain actual uncut opaque architecture, never collision-only
/// blockers, approximated prop boxes, transparent walls or doorway envelopes.
#[must_use]
#[expect(
    clippy::arithmetic_side_effects,
    reason = "finite validated metre bounds; all projections reject nonfinite results"
)]
pub fn assembly_hidden(eye: Vec3, assembly: Aabb, walls: &[WallAabb]) -> bool {
    if !eye.is_finite()
        || assembly.is_empty()
        || assembly
            .min
            .into_iter()
            .chain(assembly.max)
            .any(|v| !v.is_finite())
    {
        return false;
    }
    // Account for floating point coverage and the next submitted edge raster.
    let minimum = Vec3::from_array(assembly.min) - Vec3::splat(0.035);
    let maximum = Vec3::from_array(assembly.max) + Vec3::splat(0.035);
    walls.iter().any(|wall| {
        let (low, high) = wall.local_bounds();
        let observer = wall.local_point(eye);
        if !low.is_finite() || !high.is_finite() || (high.cmple(low)).any() {
            return false;
        }
        [(0usize, 1usize, 2usize), (2, 0, 1)]
            .into_iter()
            .any(|(axis, u, v)| {
                let from_low = observer[axis] < low[axis] - 0.01;
                let face = if from_low {
                    low[axis]
                } else if observer[axis] > high[axis] + 0.01 {
                    high[axis]
                } else {
                    return false;
                };
                (0u8..8).all(|corner| {
                    let point = wall.local_point(Vec3::new(
                        if corner & 1 == 0 {
                            minimum.x
                        } else {
                            maximum.x
                        },
                        if corner & 2 == 0 {
                            minimum.y
                        } else {
                            maximum.y
                        },
                        if corner & 4 == 0 {
                            minimum.z
                        } else {
                            maximum.z
                        },
                    ));
                    if (from_low && point[axis] <= high[axis] + 0.01)
                        || (!from_low && point[axis] >= low[axis] - 0.01)
                    {
                        return false;
                    }
                    let fraction = (face - observer[axis]) / (point[axis] - observer[axis]);
                    let crossing = observer + (point - observer) * fraction;
                    crossing.is_finite()
                        && fraction > 0.0
                        && fraction < 1.0
                        && crossing[u] > low[u] + 0.015
                        && crossing[u] < high[u] - 0.015
                        && crossing[v] > low[v] + 0.015
                        && crossing[v] < high[v] - 0.015
                })
            })
    })
}
