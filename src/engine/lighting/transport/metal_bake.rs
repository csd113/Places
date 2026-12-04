//! Compiler-only candidate traversal. Only a blocker proved by the existing
//! CPU predicates can substitute for scalar visibility.

use std::cell::Cell;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use crate::engine::materials::AlphaMode;

use super::{
    BvhNode, LightingBakeBackend, PreparedRay, RAY_EPS_M, ShadowSegment, TransportScene,
    ray_slab_entry, safe_inverse, slab_entry,
};

pub(super) mod device;

const MAX_TRIANGLES: usize = 131_072;
pub(super) const MISS: u32 = u32::MAX;

#[derive(Clone, Copy)]
enum DirectStatus {
    Disabled,
    Requested,
    Assisted,
}

thread_local! {
    static STATUS: Cell<DirectStatus> = const { Cell::new(DirectStatus::Disabled) };
}

/// Restores the caller's opt-in state when the compiler variant ends.
struct CompilerScope(DirectStatus);

impl Drop for CompilerScope {
    fn drop(&mut self) {
        STATUS.set(self.0);
    }
}

/// Runs one Full compiler solve and reports whether certified Metal rays contributed.
pub fn with_compiler_request<T>(run: impl FnOnce() -> T) -> (T, LightingBakeBackend) {
    let _scope = CompilerScope(STATUS.replace(DirectStatus::Requested));
    crate::engine::logging::info("[bake-metal] requested Full base direct visibility");
    let outcome = run();
    let backend = if matches!(STATUS.get(), DirectStatus::Assisted) {
        LightingBakeBackend::MetalCertified
    } else {
        LightingBakeBackend::CpuFallback
    };
    (outcome, backend)
}

pub(super) fn requested() -> bool {
    !matches!(STATUS.get(), DirectStatus::Disabled)
}

pub(super) fn record_assistance() {
    STATUS.set(DirectStatus::Assisted);
}

pub(super) fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Relaxed))
}

pub(super) fn millis(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1_000.0
}

/// Maps the opaque BLAS primitive order to the exact software shadow tree.
pub(super) struct Proof {
    primitives: Vec<usize>,
    leaves: Vec<usize>,
    parents: Vec<usize>,
}

impl Proof {
    pub(super) fn build(
        scene: &TransportScene,
        cancel: Option<&AtomicBool>,
    ) -> Result<(Self, Vec<[f32; 3]>), String> {
        if scene.ray_triangles.len() > MAX_TRIANGLES {
            return Err(format!(
                "scene exceeds the Metal triangle limit ({MAX_TRIANGLES})"
            ));
        }
        let mut primitives = Vec::new();
        let mut vertices = Vec::new();
        for (slot, triangle) in scene.ray_triangles.iter().enumerate() {
            if slot.is_multiple_of(256) && cancelled(cancel) {
                return Err("Metal base visibility cancelled".into());
            }
            if !triangle.transmissive
                && scene
                    .surface_alpha
                    .get(usize::try_from(triangle.surface).unwrap_or(usize::MAX))
                    .and_then(Option::as_ref)
                    .is_none_or(|alpha| alpha.alpha.mode == AlphaMode::Opaque)
            {
                primitives.push(slot);
                vertices.extend_from_slice(&triangle.corners);
            }
        }
        if primitives.is_empty() {
            return Err("scene has no opaque triangle candidates".into());
        }
        let mut leaves = vec![usize::MAX; scene.ray_triangles.len()];
        let mut parents = vec![usize::MAX; scene.ray_nodes.len()];
        for (index, node) in scene.ray_nodes.iter().enumerate() {
            if index.is_multiple_of(256) && cancelled(cancel) {
                return Err("Metal base visibility cancelled".into());
            }
            let first = usize::try_from(node.first).map_err(|error| error.to_string())?;
            if node.count == 0 {
                let right = usize::try_from(node.right).map_err(|error| error.to_string())?;
                for child in [first, right] {
                    *parents.get_mut(child).ok_or("invalid shadow BVH child")? = index;
                }
            } else {
                let end = first.saturating_add(usize::try_from(node.count).unwrap_or(usize::MAX));
                leaves
                    .get_mut(first..end)
                    .ok_or("invalid shadow BVH leaf")?
                    .fill(index);
            }
        }
        Ok((
            Self {
                primitives,
                leaves,
                parents,
            },
            vertices,
        ))
    }

    pub(super) const fn primitive_count(&self) -> usize {
        self.primitives.len()
    }

    pub(super) fn certifies(
        &self,
        scene: &TransportScene,
        ray: ShadowSegment,
        primitive: u32,
    ) -> bool {
        let Some(slot) = usize::try_from(primitive)
            .ok()
            .and_then(|index| self.primitives.get(index))
            .copied()
        else {
            return false;
        };
        let (Some(triangle), Some(prepared)) = (
            scene.ray_triangles.get(slot),
            PreparedRay::new(ray.origin, ray.direction),
        ) else {
            return false;
        };
        let inverse = ray.direction.map(safe_inverse);
        if prepared
            .corners(triangle.corners)
            .is_none_or(|distance| distance <= RAY_EPS_M || distance >= ray.limit)
            || scene
                .nodes
                .get(usize::try_from(triangle.canonical_leaf).unwrap_or(usize::MAX))
                .is_none_or(|leaf| slab_entry(leaf, ray.origin, inverse, ray.limit).is_none())
        {
            return false;
        }
        accepts_path(
            &scene.ray_nodes,
            &self.parents,
            self.leaves.get(slot).copied(),
            ray,
            inverse,
            prepared.parallel,
        )
    }
}

fn accepts_path(
    nodes: &[BvhNode],
    parents: &[usize],
    leaf: Option<usize>,
    ray: ShadowSegment,
    inverse: [f32; 3],
    parallel: [bool; 3],
) -> bool {
    let Some(mut node) = leaf else {
        return false;
    };
    for _ in 0_u8..64 {
        if nodes.get(node).is_none_or(|bounds| {
            ray_slab_entry(bounds, ray.origin, inverse, ray.limit, parallel).is_none()
        }) {
            return false;
        }
        if node == 0 {
            return true;
        }
        let Some(parent) = parents.get(node).copied() else {
            return false;
        };
        node = parent;
    }
    false
}

#[cfg(test)]
#[path = "../../tests/metal_direct_visibility.rs"]
mod tests;
