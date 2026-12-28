//! Handheld beam geometry, receiver response and CPU observation visibility.

use glam::Vec3;

use super::attached_lights::{MAX_DYNAMIC_LIGHT_INTENSITY, MAX_DYNAMIC_LIGHT_RADIUS};
use super::transport::TransportScene;
use crate::engine::spatial::Aabb;
use std::collections::HashMap;

/// A handheld spotlight sharing the attached-light material term. The beam is
/// renderer neutral; gameplay samples the same angular and distance response.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flashlight {
    pub position: Vec3,
    pub direction: Vec3,
    pub color: [f32; 3],
    pub intensity: f32,
    pub range: f32,
    pub inner_cos: f32,
    pub outer_cos: f32,
}

impl Flashlight {
    /// Shared by both depth targets, caster culling and the shader records.
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Validated finite spotlight inputs use glam floating-point vector/matrix arithmetic."
    )]
    pub(in crate::engine) fn projection(self) -> glam::Mat4 {
        let up = if self.direction.dot(Vec3::Y).abs() > 0.99 {
            Vec3::Z
        } else {
            Vec3::Y
        };
        let projection = glam::camera::rh::proj::opengl::perspective(
            2.0 * self.outer_cos.acos(),
            1.0,
            0.015,
            self.range,
        );
        let view =
            glam::camera::rh::view::look_at_mat4(self.position, self.position + self.direction, up);
        projection * view
    }

    #[must_use]
    pub fn is_well_formed(self) -> bool {
        self.position.is_finite()
            && self.direction.is_finite()
            && (self.direction.length_squared() - 1.0).abs() < 0.001
            && self
                .color
                .iter()
                .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
            && self.intensity.is_finite()
            && (0.0..=MAX_DYNAMIC_LIGHT_INTENSITY).contains(&self.intensity)
            && self.range.is_finite()
            && (0.1..=MAX_DYNAMIC_LIGHT_RADIUS).contains(&self.range)
            && self.inner_cos.is_finite()
            && self.outer_cos.is_finite()
            && (0.1..1.0).contains(&self.outer_cos)
            && self.inner_cos > self.outer_cos
            && self.inner_cos <= 1.0
    }

    /// Incident linear light before material cosine and scene visibility.
    #[must_use]
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Validated spotlight inputs use finite glam floating-point vector arithmetic."
    )]
    pub fn illumination(self, point: [f32; 3]) -> f32 {
        if !self.is_well_formed() || !point.iter().all(|value| value.is_finite()) {
            return 0.0;
        }
        let offset = Vec3::from_array(point) - self.position;
        let distance = offset.length();
        if !distance.is_finite() || distance >= self.range || distance <= 0.000_001 {
            return 0.0;
        }
        let angular = ((self.direction.dot(offset / distance) - self.outer_cos)
            / (self.inner_cos - self.outer_cos))
            .clamp(0.0, 1.0);
        let cone = angular * angular * 2.0_f32.mul_add(-angular, 3.0);
        let window = (1.0 - (distance / self.range).powi(4)).max(0.0);
        self.intensity * cone * window * window / distance.mul_add(distance, 1.0)
    }
}

/// A near-eye attachment, aimed at view centre six metres away.
/// The visibility callback keeps the source on the camera side of nearby
/// geometry, including live doors and movable furniture.
#[expect(
    clippy::arithmetic_side_effects,
    reason = "Finite camera inputs use bounded metre offsets and glam floating-point vector arithmetic."
)]
pub fn camera_attached_light(
    eye: Vec3,
    forward: Vec3,
    right: Vec3,
    mut visibility: impl FnMut(Vec3, Vec3) -> f32,
) -> Flashlight {
    // Keep a lateral baseline for cast shadows, but no camera-relative drop:
    // a low source projects close props above their visible tops onto distant
    // receivers, making the silhouette look like a floating box when looking up.
    let offset = right * 0.14 + forward * 0.06;
    let candidate = eye + offset;
    let position = if visibility(eye, candidate) >= 0.99 {
        candidate
    } else {
        let mut clear = 0.0_f32;
        let mut blocked = 1.0_f32;
        // Eight bounded queries resolve this 16 cm offset below a millimetre.
        for _ in 0_u8..8 {
            let fraction = clear.midpoint(blocked);
            if visibility(eye, eye + offset * fraction) >= 0.99 {
                clear = fraction;
            } else {
                blocked = fraction;
            }
        }
        eye + offset * (clear - 0.02 / offset.length()).max(0.0)
    };
    Flashlight {
        position,
        direction: (eye + forward * 6.0 - position).normalize_or(forward),
        color: [1.0, 0.965, 0.89],
        intensity: 12.0,
        range: 24.0,
        // Preserve the soft/core relationship while widening the projected
        // diameter by the requested 50%, followed by another 15%, rather
        // than scaling angles approximately.
        inner_cos: (6.0_f32.to_radians().tan() * 1.725).atan().cos(),
        outer_cos: (12.0_f32.to_radians().tan() * 1.725).atan().cos(),
    }
}

/// Resident acceleration data for one character birth, built only when a
/// gameplay ray overlaps its current bounds.
struct CharacterVisibility {
    key: (usize, u64, u64, u32),
    present: bool,
    scene: Option<TransportScene>,
}

/// Current model geometry inputs; skinning and mesh conversion stay with the caller.
pub struct PosedBlocker<'a> {
    pub asset: usize,
    pub instance: Option<&'a str>,
    pub opacity: f32,
    pub revision: u64,
    pub bounds: Aabb,
    pub model: glam::Mat4,
    pub appearance: u64,
}

struct BatchBlocker<'a, T> {
    birth: u64,
    character: &'a T,
    blocker: PosedBlocker<'a>,
    inverse: Option<glam::Mat4>,
}

/// Ordered, current pose descriptions borrowed from an unchanging scene.
/// The hash index of resident meshes does not determine ray traversal order.
pub struct PosedVisibilityBatch<'a, T>(Vec<BatchBlocker<'a, T>>);

#[derive(Default)]
pub struct PosedVisibilityCache(HashMap<u64, CharacterVisibility>);

impl PosedVisibilityCache {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn batch<'a, T: 'a>(
        &mut self,
        current: impl Iterator<Item = (u64, &'a T)>,
        describe: impl Fn(&'a T) -> PosedBlocker<'a>,
    ) -> PosedVisibilityBatch<'a, T> {
        let blockers = current
            .filter_map(|(birth, character)| {
                if let Some(cached) = self.0.get_mut(&birth) {
                    cached.present = true;
                }
                let blocker = describe(character);
                if blocker.opacity <= 0.0 {
                    return None;
                }
                Some(BatchBlocker {
                    birth,
                    character,
                    blocker,
                    inverse: None,
                })
            })
            .collect();
        self.0
            .retain(|_, cached| std::mem::take(&mut cached.present));
        PosedVisibilityBatch(blockers)
    }

    pub fn transmittance<T>(
        &mut self,
        batch: &mut PosedVisibilityBatch<'_, T>,
        build_scene: impl Fn(&T) -> Option<TransportScene>,
        from: [f32; 3],
        to: [f32; 3],
        excluded: Option<&str>,
    ) -> f32 {
        let mut throughput = 1.0;
        for entry in &mut batch.0 {
            let blocker = &entry.blocker;
            if excluded.is_some_and(|id| blocker.instance == Some(id)) {
                continue;
            }
            let bounds = blocker.bounds;
            if !from
                .into_iter()
                .zip(to)
                .zip(bounds.min.into_iter().zip(bounds.max))
                .all(|((a, b), (minimum, maximum))| a.min(b) <= maximum && a.max(b) >= minimum)
            {
                continue;
            }
            let key = (
                blocker.asset,
                blocker.revision,
                blocker.appearance,
                blocker.opacity.to_bits(),
            );
            let cache = self
                .0
                .entry(entry.birth)
                .or_insert_with(|| CharacterVisibility {
                    key,
                    present: false,
                    scene: build_scene(entry.character),
                });
            if cache.key != key {
                cache.scene = build_scene(entry.character);
                cache.key = key;
            }
            let Some(scene) = cache.scene.as_ref() else {
                return 0.0;
            };
            let inverse = entry.inverse.get_or_insert_with(|| blocker.model.inverse());
            if !inverse.is_finite() {
                return 0.0;
            }
            throughput *= scene.transmittance(
                inverse.transform_point3(Vec3::from_array(from)).to_array(),
                inverse.transform_point3(Vec3::from_array(to)).to_array(),
            );
            if throughput <= 0.0 {
                return 0.0;
            }
        }
        throughput
    }
}

/// Direct incident light on five torso/head anchors. The caller owns receiver
/// identity, tick order and response hysteresis; this only samples the beam.
pub fn observe_receiver(
    position: Vec3,
    yaw_degrees: f32,
    size: [f32; 3],
    mut sample: impl FnMut(Vec3) -> f32,
) -> f32 {
    let yaw = yaw_degrees.to_radians();
    let side_x = yaw.cos() * (size[0] * 0.32);
    let side_z = -yaw.sin() * (size[0] * 0.32);
    let torso = Vec3::new(position.x, size[1].mul_add(0.62, position.y), position.z);
    let samples = [
        torso,
        Vec3::new(torso.x + side_x, torso.y, torso.z + side_z),
        Vec3::new(torso.x - side_x, torso.y, torso.z - side_z),
        Vec3::new(position.x, size[1].mul_add(0.88, position.y), position.z),
        Vec3::new(position.x, size[1].mul_add(0.36, position.y), position.z),
    ];
    samples.into_iter().fold(0.0_f32, |strongest, point| {
        let measured = sample(point);
        if measured.is_finite() {
            strongest.max(measured)
        } else {
            strongest
        }
    })
}
