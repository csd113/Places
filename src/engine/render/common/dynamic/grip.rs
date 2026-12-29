//! Hand placement follows the rendered mesh, including replica interpolation.
//! Sample one cross-section on first pickup, not on each pose or map load.
use super::{
    Aabb, DynamicId, DynamicMesh, DynamicObject, DynamicPlacement, DynamicScene, Mat4, Vec3,
};
use crate::engine::scene::{GripVolume, ReplicaPose};

// Keep the second placement only for live guest attachments. A normal
// dynamic object needs no second cache and a moving hand reuses its slot.
#[derive(Debug)]
pub(super) enum Replica {
    Physical,
    Retired,
    Carried(Box<DynamicPlacement>),
    Tool(Box<DynamicPlacement>),
}

impl DynamicScene {
    pub(in crate::engine::render) fn pose_replica(
        &mut self,
        id: DynamicId,
        slot: &mut usize,
        pose: ReplicaPose,
    ) -> bool {
        let Some(object) = Self::object_at(&mut self.objects, id, slot) else {
            return false;
        };
        match pose {
            ReplicaPose::Physical => object.replica = Replica::Physical,
            ReplicaPose::Retired => object.replica = Replica::Retired,
            ReplicaPose::Carried(matrix) | ReplicaPose::Tool(matrix) => {
                let (_, orientation, origin) = matrix.to_scale_rotation_translation();
                let Some(rotation) =
                    super::validated_pose_rotation(origin.to_array(), orientation.to_array())
                else {
                    return false;
                };
                let model = Mat4::from_scale_rotation_translation(
                    Vec3::splat(object.scale),
                    rotation,
                    origin,
                );
                let placement = object.measure_placement(model);
                match (pose, &mut object.replica) {
                    (ReplicaPose::Carried(_), Replica::Carried(old))
                    | (ReplicaPose::Tool(_), Replica::Tool(old)) => **old = placement,
                    (ReplicaPose::Tool(_), _) => {
                        object.replica = Replica::Tool(Box::new(placement));
                    }
                    _ => object.replica = Replica::Carried(Box::new(placement)),
                }
            }
        }
        true
    }
}

impl DynamicObject {
    pub(in crate::engine::render) const fn is_display_only(&self) -> bool {
        !self.receives_impacts || matches!(self.replica, Replica::Tool(_))
    }

    /// Damage and blood queries still see the original local body. A
    /// replicated tool has no such body and cannot intercept a shot.
    pub(in crate::engine::render) fn impact_geometry(&self) -> Option<(Mat4, Aabb)> {
        if !self.visible || self.is_display_only() {
            return None;
        }
        let physical = self.physical_placement();
        Some((physical.model, physical.bounds))
    }
}

#[derive(Debug)]
pub(super) struct Section {
    center: Vec3,
    half: Vec3,
    round: bool,
}

impl Section {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "finite admitted mesh bounds and checked non-horizontal edge intersections"
    )]
    fn measure(mesh: &DynamicMesh) -> Self {
        let min = Vec3::from(mesh.bounds.min);
        let max = Vec3::from(mesh.bounds.max);
        let whole = (max - min) * 0.5;
        // A thin dish is held by its widest rim. The middle section may
        // instead describe the foot or the narrow bottom of the bowl.
        if whole.y < 0.025 && whole.x.min(whole.z) > 0.068 {
            return Self {
                center: min.midpoint(max),
                half: whole,
                round: false,
            };
        }
        // Move below projecting caps and handles on tall, narrow objects.
        let height = if whole.y > 1.4 * whole.x.max(whole.z) {
            0.35
        } else {
            0.5
        };
        let band = min.lerp(max, height).y;
        let mut section = Aabb::EMPTY;
        let mut diagonals = [f32::NEG_INFINITY; 4];
        for face in mesh.indices.as_chunks::<3>().0 {
            let [Some(first), Some(next), Some(last)] = face.map(|index| {
                mesh.vertices
                    .get(usize::from(index))
                    .map(|v| Vec3::from(v.pos))
            }) else {
                continue;
            };
            for (start, end) in [(first, next), (next, last), (last, first)] {
                if (start.y < band) != (end.y < band) {
                    let contact = start.lerp(end, (band - start.y) / (end.y - start.y));
                    section.expand(contact.to_array());
                    let x = contact.x;
                    let z = contact.z;
                    for (peak, distance) in diagonals.iter_mut().zip([x + z, x - z, z - x, -x - z])
                    {
                        *peak = peak.max(distance);
                    }
                }
            }
        }
        if !section.is_empty() {
            let lo = Vec3::from(section.min);
            let hi = Vec3::from(section.max);
            let half = (hi - lo) * 0.5;
            if half.x.min(half.z) > 0.001 {
                return Self {
                    center: lo.midpoint(hi),
                    half: half.with_y(whole.y),
                    // A bevel also cuts all four corners. Keep distinct
                    // faces on broad, shallow sections as the item turns.
                    round: half.x.min(half.z) > 0.60 * half.x.max(half.z)
                        && [hi.x + hi.z, hi.x - lo.z, hi.z - lo.x, -lo.x - lo.z]
                            .into_iter()
                            .zip(diagonals)
                            .all(|(corner, peak)| corner - peak > 0.22 * half.x.min(half.z)),
                };
            }
        }
        Self {
            center: Vec3::from(mesh.centre),
            half: whole,
            round: false,
        }
    }
}

impl DynamicObject {
    #[expect(
        clippy::arithmetic_side_effects,
        reason = "uniform positive scale of the displayed prop"
    )]
    pub(in crate::engine::render) fn grip_volume(&self) -> GripVolume {
        let section = self.mesh.grip.get_or_init(|| Section::measure(&self.mesh));
        let matrix = self.transform();
        GripVolume {
            center: matrix.transform_point3(section.center),
            rotation: matrix.to_scale_rotation_translation().1,
            half: section.half * self.scale,
            round: section.round,
        }
    }
}
