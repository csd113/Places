//! Upper-body motion layered onto the encounter mannequin's approved gait.

use glam::{EulerRot, Quat, Vec3};

/// The straightened striking arm reaches the target at this swing fraction.
pub(in crate::engine) const SMACK_CONTACT: f32 = 0.32;

pub(in crate::engine) const JOINTS: [&str; 7] = [
    "spine",
    "upper_arm.R",
    "forearm.R",
    "hand.R",
    "upper_arm.L",
    "neck",
    "head",
];

// Pitch, yaw and roll in each joint's parent space. Wind up beside the head,
// sweep the open right hand across the chest, then follow through and recover.
const SMACK_KEYS: [(f32, [Vec3; 5]); 5] = [
    (0.0, [Vec3::ZERO; 5]),
    (
        0.21,
        [
            Vec3::new(-12.0, 28.0, -8.0),  // Spine
            Vec3::new(-67.0, 25.0, -15.0), // Right shoulder
            Vec3::new(-25.0, 0.0, 0.0),    // Right elbow
            Vec3::new(-18.0, 20.0, 0.0),   // Right wrist
            Vec3::new(24.0, -12.0, 0.0),   // Left shoulder
        ],
    ),
    (
        SMACK_CONTACT,
        [
            Vec3::new(17.0, -20.0, 8.0),
            Vec3::new(-53.0, 0.0, 0.0),
            Vec3::new(53.0, 0.0, -5.0),
            Vec3::new(0.0, -10.0, -14.0),
            Vec3::new(12.0, 5.0, 0.0),
        ],
    ),
    (
        0.43,
        [
            Vec3::new(25.0, -35.0, 12.0),
            Vec3::new(-25.0, -24.0, 0.0),
            Vec3::new(42.0, 0.0, -9.0),
            Vec3::new(15.0, -22.0, -15.0),
            Vec3::new(4.0, 18.0, 0.0),
        ],
    ),
    (0.78, [Vec3::ZERO; 5]),
];

fn ease(t: f32) -> f32 {
    t * t * t.mul_add(-2.0, 3.0)
}

fn smack_angles(progress: f32) -> [Vec3; 5] {
    for keys in SMACK_KEYS.windows(2) {
        if let [(start, from), (end, to)] = keys
            && (*start..=*end).contains(&progress)
        {
            let weight = ease((progress - start) / (end - start));
            return std::array::from_fn(|index| {
                from.get(index)
                    .zip(to.get(index))
                    .map_or(Vec3::ZERO, |(a, b)| a.lerp(*b, weight))
            });
        }
    }
    [Vec3::ZERO; 5]
}

fn flinch_weight(progress: f32) -> f32 {
    const PEAK: f32 = 0.18;
    if (0.0..PEAK).contains(&progress) {
        ease(progress / PEAK).mul_add(0.65, 0.35)
    } else if (PEAK..1.0).contains(&progress) {
        ease((1.0 - progress) / (1.0 - PEAK))
    } else {
        0.0
    }
}

fn rotation(angles: Vec3) -> Quat {
    Quat::from_euler(
        EulerRot::YXZ,
        angles.y.to_radians(),
        angles.x.to_radians(),
        angles.z.to_radians(),
    )
}

/// Keep the recoil readable in the head and free shoulder during a swing.
/// While the strike extends, keep the spine and striking arm on their arc.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "finite floating-point recoil weights"
)]
pub(in crate::engine) fn joint_rotations(
    swing: Option<f32>,
    flinch: Option<f32>,
) -> Option<[Quat; JOINTS.len()]> {
    let [spine, shoulder, elbow, hand, free_shoulder] = swing.map_or([Vec3::ZERO; 5], smack_angles);
    let recoil = flinch.map_or(0.0, flinch_weight);
    if [spine, shoulder, elbow, hand, free_shoulder] == [Vec3::ZERO; 5] && recoil <= 0.0 {
        return None;
    }
    let spine_recoil = recoil * (1.0 - ease((spine.length() / 18.0).min(1.0)));
    Some([
        rotation(spine + Vec3::new(-11.0, 10.0, -10.0) * spine_recoil),
        rotation(shoulder),
        rotation(elbow),
        rotation(hand),
        rotation(free_shoulder + Vec3::new(14.0, -24.0, 12.0) * recoil),
        rotation(Vec3::new(-20.0, 16.0, -14.0) * recoil),
        rotation(Vec3::new(-14.0, 9.0, -12.0) * recoil),
    ])
}
