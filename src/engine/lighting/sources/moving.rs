//! Actor keys survive insertion, reorder and removal of other actors. Retire
//! the identity when a key disappears so a later spawn cannot inherit depth.

use std::collections::BTreeMap;

use glam::{Mat4, Vec2, Vec3};

use super::{Emitter, LightId, LiveLight, Sources};
use crate::engine::lighting::{
    attached_lights::DynamicLight, elevator::LightEnclosure, flashlight::Flashlight,
};
use crate::engine::spatial::Aabb;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attachment {
    pub position: Vec3,
    pub color: [f32; 3],
    pub intensity: f32,
    pub radius: f32,
    pub enclosure: Option<LightEnclosure>,
}

impl From<&DynamicLight> for Attachment {
    fn from(value: &DynamicLight) -> Self {
        Self {
            position: value.position,
            color: value.color,
            intensity: value.intensity,
            radius: value.radius,
            enclosure: value.enclosure,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Spotlight {
    Local,
    Peer,
}

#[derive(Default)]
pub(super) struct Attachments {
    first_free: u64,
    ids: BTreeMap<String, (u64, bool)>,
    next: Vec<LiveLight>,
    count: usize,
}

/// A placed actor's root transform moves its authored offsets. A finite
/// emitter remains horizontal under pitch, roll or the heel of a float.
pub(super) struct Mount {
    first: usize,
    pose: Mat4,
    present: bool,
    lamps: Vec<(Vec3, f32)>,
}

impl Mount {
    pub(super) fn new(first: usize, pose: Mat4, lamps: &[crate::engine::level::LightDef]) -> Self {
        Self {
            first,
            pose,
            present: true,
            lamps: lamps
                .iter()
                .map(|lamp| (Vec3::from_array(lamp.offset), lamp.rotation_degrees))
                .collect(),
        }
    }
}

/// Direct support of one live emitter at one instant. The probe grid
/// supplies its own bounce margin, independent of the source's range.
#[derive(Clone, Copy)]
pub struct Influence {
    origin: Vec3,
    range: f32,
    cone: Option<Cone>,
}

#[derive(Clone, Copy)]
struct Cone {
    axis: Vec3,
    cos: f32,
    sin: f32,
}

impl Cone {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Validated spotlight directions are finite and nearly unit length."
    )]
    fn new(beam: Flashlight) -> Self {
        // Match the shader's dot product even for a slightly non-unit axis.
        let length = beam.direction.length();
        let cos = (beam.outer_cos / length).min(1.0);
        Self {
            axis: beam.direction / length,
            cos,
            sin: cos.mul_add(-cos, 1.0).sqrt(),
        }
    }

    // Furthest projection of a unit spherical sector along a coordinate
    // axis. The extremum is on the sphere, the cone rim or the apex.
    fn support(self, component: f32) -> f32 {
        if component >= self.cos {
            return 1.0;
        }
        let lateral = component.mul_add(-component, 1.0).max(0.0).sqrt();
        component.mul_add(self.cos, lateral * self.sin).max(0.0)
    }
}

impl Influence {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Finite emitter positions and ranges bound the grid search."
    )]
    pub fn bounds(self) -> Aabb {
        let extent = |sign: f32| {
            self.cone.map_or(Vec3::ONE, |cone| {
                Vec3::from_array(cone.axis.to_array().map(|d| cone.support(sign * d)))
            }) * self.range
        };
        Aabb {
            min: (self.origin - extent(-1.0)).to_array(),
            max: (self.origin + extent(1.0)).to_array(),
        }
    }

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Bounded probe offsets and normalized cone axes use floating-point vectors."
    )]
    pub fn reaches(self, point: Vec3, margin: f32) -> bool {
        let offset = point - self.origin;
        let distance_sq = offset.length_squared();
        if distance_sq > (self.range + margin).powi(2) {
            return false;
        }
        let Some(cone) = self.cone else {
            return true;
        };
        let axial = offset.dot(cone.axis);
        if axial >= cone.cos * distance_sq.sqrt() {
            return true;
        }
        // Outside the angle, the closest point is on the finite side
        // segment in the axial plane. Clamp at both the apex and the rim.
        let planar = Vec2::new(axial, offset.cross(cone.axis).length());
        let side = Vec2::new(cone.cos, cone.sin);
        let along = planar.dot(side).clamp(0.0, self.range);
        planar.distance_squared(side * along) <= margin * margin
    }
}

impl LiveLight {
    fn moving(id: LightId, emitter: Emitter) -> Self {
        Self {
            id,
            emitter,
            owner: None,
            controller: None,
            focus: super::Focus::default(),
        }
    }

    pub(in crate::engine::lighting) fn influence(&self) -> Option<Influence> {
        if !self.active() {
            return None;
        }
        let (origin, range, cone) = match self.emitter {
            Emitter::Attachment(source) => (source.position, source.radius, None),
            Emitter::Spot(beam) => (beam.position, beam.range, Some(Cone::new(beam))),
            // Prop lamps are finite, non-ceiling apertures. Enclose the
            // entire aperture even when the mounting rotates in place.
            Emitter::Local(local) => (
                Vec3::from_array(local.source.position),
                local.source.range + local.extent(),
                None,
            ),
            Emitter::Global(_) => return None,
        };
        Some(Influence {
            origin,
            range,
            cone,
        })
    }
}

impl Attachments {
    fn stage<'a>(
        &mut self,
        lights: impl Iterator<Item = &'a DynamicLight>,
        local: Option<Flashlight>,
        peer: Option<Flashlight>,
        capacity: usize,
    ) -> Result<(), String> {
        self.next.clear();
        for light in lights {
            if self.next.len() >= capacity {
                return Err("Attachment count exceeds the admitted population".into());
            }
            if !light.is_well_formed() {
                return Err("Invalid live light attachment".into());
            }
            let id = if let Some((id, used)) = self.ids.get_mut(&light.key) {
                if *used {
                    return Err("Duplicate attachment identity".into());
                }
                *used = true;
                *id
            } else {
                let id = self.first_free;
                self.first_free = id.checked_add(1).ok_or("Attachment identity overflow")?;
                let _prior = self.ids.insert(light.key.clone(), (id, true));
                id
            };
            self.next.push(LiveLight::moving(
                LightId::Attachment(id),
                Emitter::Attachment(light.into()),
            ));
        }
        for (owner, beam) in [(Spotlight::Local, local), (Spotlight::Peer, peer)] {
            if let Some(source) = beam {
                if !source.is_well_formed() {
                    return Err("Invalid live spotlight".into());
                }
                self.next.push(LiveLight::moving(
                    LightId::Beam(owner),
                    Emitter::Spot(source),
                ));
            }
        }
        if self.next.len() > capacity {
            return Err("Attachment count exceeds the admitted population".into());
        }
        // Keep source order stable even if the caller enumerates actors
        // differently. IDs are unique across attachments and both beams.
        self.next.sort_unstable_by_key(|light| light.id);
        Ok(())
    }

    fn finish(&mut self, first_free: u64, accepted: bool) {
        // A rejected frame must not retire valid keys or mark a previously
        // visited key as a duplicate on the next frame.
        if accepted {
            self.ids.retain(|_, (_, used)| std::mem::take(used));
        } else {
            self.first_free = first_free;
            self.ids.retain(|_, (id, used)| {
                *used = false;
                *id < first_free
            });
            self.next.clear();
        }
    }
}

impl Sources {
    pub const fn has_prop_lights(&self) -> bool {
        !self.mounts.is_empty()
    }

    /// Move all bulbs on a placement in one operation. Suspension is independent
    /// of electrical power, including switches operated while it is hidden.
    pub fn place_prop(
        &mut self,
        index: usize,
        pose: Mat4,
        present: bool,
        mut changed: impl FnMut(&LiveLight),
    ) -> Result<bool, String> {
        let Some(mount) = self.mounts.get_mut(&index) else {
            return Ok(false);
        };
        if pose == mount.pose && present == mount.present {
            return Ok(false);
        }
        let end = mount
            .first
            .checked_add(mount.lamps.len())
            .ok_or("Prop lamp table overflow")?;
        let lamps = self
            .lights
            .get_mut(mount.first..end)
            .ok_or("Missing prop lamp records")?;
        if !pose.is_finite()
            || lamps.iter().zip(&mount.lamps).any(|(light, (offset, _))| {
                !matches!(light.emitter, Emitter::Local(_))
                    || !pose.transform_point3(*offset).is_finite()
            })
        {
            return Err("Invalid prop lamp transform or membership".into());
        }
        // YXZ convention. The projected forward axis ignores roll. At the
        // pitch singularity use the projected right axis to fix the heading.
        let forward = pose.z_axis;
        let parent = if forward.x.abs() + forward.z.abs() > 1.0e-6 {
            forward.x.atan2(forward.z)
        } else {
            (-pose.x_axis.z).atan2(pose.x_axis.x)
        }
        .to_degrees();
        let mut moved = false;
        for (light, (offset, angle)) in lamps.iter_mut().zip(&mount.lamps) {
            let before = *light;
            if let Emitter::Local(local) = &mut light.emitter {
                let yaw = super::compose_attached_yaw(parent, *angle);
                local.source.position = pose.transform_point3(*offset).to_array();
                local.present = present;
                if !matches!(local.source.shape, super::LightShape::Point) {
                    local.source.rotation_degrees = yaw;
                    (local.u, local.v) = super::LocalLight::axes(
                        local.source.shape,
                        super::EmitterYaw::attached(yaw),
                    );
                }
            }
            if before != *light {
                moved = true;
                changed(&before);
                changed(light);
            }
        }
        mount.pose = pose;
        mount.present = present;
        Ok(moved)
    }

    /// Installed counts exclude frame-local attachments, which occupy a
    /// separate reservation even when the lighting preset changes mid-frame.
    pub const fn installed_counts(&self) -> (usize, usize) {
        (
            self.first_moving,
            self.lights.len().saturating_sub(self.attachments.count),
        )
    }

    pub const fn local_count(&self) -> usize {
        self.first_moving.saturating_add(self.attachments.count)
    }

    /// The sorted moving prefix ends with the peer beam when present.
    pub fn peer_beam(&self) -> Option<&LiveLight> {
        self.lights
            .get(..self.local_count())?
            .last()
            .filter(|light| light.id == LightId::Beam(Spotlight::Peer) && light.active())
    }

    /// Stage a frame, then replace only the moving portion of the source
    /// array. Global lights remain a contiguous suffix outside the clusters.
    pub fn update_attachments<'a>(
        &mut self,
        lights: impl Iterator<Item = &'a DynamicLight>,
        local: Option<Flashlight>,
        peer: Option<Flashlight>,
        capacity: usize,
        mut changed: impl FnMut(&LiveLight),
    ) -> Result<bool, String> {
        let range = self.first_moving..self.local_count();
        let list = &mut self.attachments;

        let Some(previous) = self.lights.get(range.clone()) else {
            return Err("Invalid live source partition".into());
        };
        let checkpoint = list.first_free;
        if let Err(error) = list.stage(lights, local, peer, capacity) {
            list.finish(checkpoint, false);
            return Err(error);
        }
        list.finish(checkpoint, true);
        let next = list.next.as_slice();
        if previous == next {
            return Ok(false);
        }
        // Notify only after successful staging. Match by identity, not
        // slot: removing one light can shift every subsequent source.
        for (sources, other) in [(previous, next), (next, previous)] {
            for light in sources {
                let counterpart = other
                    .binary_search_by_key(&light.id, |item| item.id)
                    .ok()
                    .and_then(|index| other.get(index));
                if counterpart != Some(light) {
                    changed(light);
                }
            }
        }
        list.count = list.next.len();
        drop(self.lights.splice(range, list.next.iter().copied()));
        Ok(true)
    }
}
