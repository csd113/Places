//! First-person ranges in the existing skinned character index buffer.

use std::borrow::Cow;

use super::CharacterSubmeshGpu;
use crate::engine::gltf::{PropModel, PropSkin};
use crate::engine::render::common::materials::BatchPass;
use crate::engine::scene::ArmView;

/// In this order, either arm or the pair is a single contiguous draw.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Region {
    Left,
    Right,
    Body,
}

fn joint_region(skin: &PropSkin, joint: u16) -> Region {
    let mut current = skin.nodes.get(usize::from(joint));
    for _ in 0..skin.nodes.len() {
        let Some(node) = current else {
            break;
        };
        match node.name.as_str() {
            "upper_arm.L" => return Region::Left,
            "upper_arm.R" => return Region::Right,
            _ => current = node.parent.and_then(|id| skin.nodes.get(usize::from(id))),
        }
    }
    Region::Body
}

/// Exclude seams into the torso. `JOINTS_0` contains skin slots and can have
/// arbitrary padding in the lanes with zero weight.
fn vertex_region(slots: &[Region], joints: [u16; 4], weights: [f32; 4]) -> Region {
    let mut influences = joints
        .into_iter()
        .zip(weights)
        .filter(|(_, weight)| *weight > 0.0)
        .map(|(joint, _)| {
            slots
                .get(usize::from(joint))
                .copied()
                .unwrap_or(Region::Body)
        });
    let first = influences.next().unwrap_or(Region::Body);
    if influences.all(|region| region == first) {
        first
    } else {
        Region::Body
    }
}

/// Reorder only the uploaded, depth-writing triangles within each material.
/// Keep the original model (including face indices) and BLEND topology intact.
pub(super) fn pack<'a>(
    model: &'a PropModel,
    parts: &mut [CharacterSubmeshGpu],
) -> Option<Cow<'a, [u16]>> {
    let Some(skin) = model.skin.as_ref().filter(|skin| {
        skin.nodes
            .iter()
            .any(|node| matches!(node.name.as_str(), "hand.L" | "hand.R"))
    }) else {
        return Some(Cow::Borrowed(&model.indices));
    };
    let slots: Vec<_> = skin
        .joints
        .iter()
        .map(|&id| joint_region(skin, id))
        .collect();
    if slots.iter().all(|&region| region == Region::Body) {
        return Some(Cow::Borrowed(&model.indices));
    }
    let vertices: Vec<_> = model
        .joints
        .iter()
        .zip(&model.weights)
        .map(|(&joints, &weights)| vertex_region(&slots, joints, weights))
        .collect();
    let triangle_region = |face: &[u16; 3]| {
        let [a, b, c] = face.map(|index| {
            vertices
                .get(usize::from(index))
                .copied()
                .unwrap_or(Region::Body)
        });
        if a == b && b == c { a } else { Region::Body }
    };
    let mut indices = model.indices.clone();
    for part in parts
        .iter_mut()
        .filter(|part| part.pass != BatchPass::Translucent)
    {
        let start = usize::try_from(part.first_index).ok()?;
        let end = start.checked_add(usize::try_from(part.index_count).ok()?)?;
        let triangles = indices.get_mut(start..end)?.as_chunks_mut::<3>().0;
        triangles.sort_by_key(triangle_region);
        let left = triangles.partition_point(|face| triangle_region(face) == Region::Left);
        let both = triangles.partition_point(|face| triangle_region(face) != Region::Body);
        part.arm_indices = [
            u32::try_from(left).ok()?.checked_mul(3)?,
            u32::try_from(both.saturating_sub(left))
                .ok()?
                .checked_mul(3)?,
        ];
    }
    Some(Cow::Owned(indices))
}

impl CharacterSubmeshGpu {
    pub(super) const fn arm_range(&self, arms: ArmView) -> Option<(u32, u32)> {
        let [left, right] = self.arm_indices;
        match (arms.left, arms.right) {
            (true, true) if left > 0 || right > 0 => {
                Some((self.first_index, left.saturating_add(right)))
            }
            (true, false) if left > 0 => Some((self.first_index, left)),
            (false, true) if right > 0 => Some((self.first_index.saturating_add(left), right)),
            _ => None,
        }
    }
}
