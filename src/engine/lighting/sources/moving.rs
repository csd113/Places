//! Actor keys survive insertion, reorder and removal of other actors. Retire
//! the identity when a key disappears so a later spawn cannot inherit depth.

use std::collections::BTreeMap;

use glam::{Mat4, Vec3};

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

pub struct Motion {
    pub bounds: Aabb,
    pub switched: bool,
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

    #[expect(
        clippy::arithmetic_side_effects,
        reason = "Validated finite attachment radii and world positions."
    )]
    fn influence(&self) -> Option<Aabb> {
        let (origin, radius) = match self.emitter {
            Emitter::Attachment(source) => (source.position, source.radius),
            Emitter::Spot(source) => (source.position, source.range),
            Emitter::Local(_) | Emitter::Global(_) => return None,
        };
        let extent = Vec3::splat(radius);
        Some(Aabb {
            min: (origin - extent).to_array(),
            max: (origin + extent).to_array(),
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
    ) -> Result<Option<Motion>, String> {
        let Some(mount) = self.mounts.get_mut(&index) else {
            return Ok(None);
        };
        if pose == mount.pose && present == mount.present {
            return Ok(None);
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
        let mut bounds = Aabb::EMPTY;
        for (light, (offset, angle)) in lamps.iter_mut().zip(&mount.lamps) {
            if let Some(before) = light.local_bounds() {
                bounds = bounds.union(&before);
            }
            if let Emitter::Local(local) = &mut light.emitter {
                let yaw = super::compose_attached_yaw(parent, *angle);
                local.source.position = pose.transform_point3(*offset).to_array();
                local.source.rotation_degrees = yaw;
                local.present = present;
                (local.u, local.v) =
                    super::LocalLight::axes(local.source.shape, super::EmitterYaw::attached(yaw));
            }
            if let Some(after) = light.local_bounds() {
                bounds = bounds.union(&after);
            }
        }
        let switched = mount.present != present;
        mount.pose = pose;
        mount.present = present;
        Ok(Some(Motion { bounds, switched }))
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

    /// Stage a frame, then replace only the moving portion of the source
    /// array. Global lights remain a contiguous suffix outside the clusters.
    pub fn update_attachments<'a>(
        &mut self,
        lights: impl Iterator<Item = &'a DynamicLight>,
        local: Option<Flashlight>,
        peer: Option<Flashlight>,
        capacity: usize,
    ) -> Result<Option<Motion>, String> {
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
        if previous == list.next {
            list.finish(checkpoint, true);
            return Ok(None);
        }
        let keep = |(index, item): (usize, &LiveLight), other: &[LiveLight]| {
            (other.get(index) != Some(item))
                .then(|| item.influence())
                .flatten()
        };
        let before = previous
            .iter()
            .enumerate()
            .filter_map(|entry| keep(entry, &list.next));
        let after = list
            .next
            .iter()
            .enumerate()
            .filter_map(|entry| keep(entry, previous));
        let Some(bounds) = before.chain(after).reduce(|a, b| a.union(&b)) else {
            list.finish(checkpoint, false);
            return Err("Missing source bounds".into());
        };
        list.finish(checkpoint, true);
        let switched = previous.len() != list.next.len()
            || previous
                .iter()
                .zip(&list.next)
                .any(|(a, b)| a.id != b.id || a.active() != b.active());
        list.count = list.next.len();
        drop(self.lights.splice(range, list.next.iter().copied()));
        Ok(Some(Motion { bounds, switched }))
    }
}
