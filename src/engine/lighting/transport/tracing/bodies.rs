//! Top-level acceleration for rigid bodies. Refit only transforms and bounds
//! on movement. A change in mesh membership repacks each distinct BLAS once.

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};

use super::{Row, TransportScene, offset};
use crate::engine::spatial::Aabb;

pub struct Instance<'a> {
    pub mesh: &'a Arc<TransportScene>,
    pub bounds: Aabb,
    pub local: Mat4,
    pub tint: [f32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Branch {
    min: [f32; 3],
    escape: u32,
    max: [f32; 3],
    mesh: u32,
    // Three rows of the affine world-to-model transform, then the
    // instance pigment. This keeps the six-vec4 RayBranch stride.
    local: [[f32; 4]; 3],
    tint: [f32; 4],
}

const INTERNAL: u32 = u32::MAX;

impl Branch {
    const fn bounds(&self) -> Aabb {
        Aabb {
            min: self.min,
            max: self.max,
        }
    }

    fn set_instance(&mut self, inverse: Mat4, [red, green, blue]: [f32; 3]) {
        let [x, y, z, _] = inverse.transpose().to_cols_array_2d();
        self.local = [x, y, z];
        self.tint = [red, green, blue, 1.0];
    }

    const fn refit(&mut self, bounds: Aabb) {
        self.min = bounds.min;
        self.max = bounds.max;
    }
}

#[derive(Default)]
pub struct Tree {
    pub has_blend: bool,
    pub branches: Vec<Branch>,
    leaves: Vec<(Weak<TransportScene>, usize)>,
    changed: Vec<bool>,
}

struct Leaf {
    index: usize,
    bounds: Aabb,
    inverse: Mat4,
    tint: [f32; 3],
    mesh: u32,
}

impl Tree {
    /// None means all resident mesh bytes are still valid. Weak identity
    /// prevents address reuse from making a new object inherit stale geometry.
    /// During a refit, report motion by leaf slot. Receiver paths store that
    /// slot, which can change owners when identical meshes are reordered.
    pub fn update<'a>(
        &mut self,
        instances: impl ExactSizeIterator<Item = Instance<'a>> + Clone,
        limit: u64,
        mut invalidate: impl FnMut(Aabb),
    ) -> Result<Option<Vec<Row>>, String> {
        if instances.len() == self.leaves.len()
            && instances
                .clone()
                .zip(&self.leaves)
                .all(|(body, (mesh, _))| std::ptr::eq(Arc::as_ptr(body.mesh), mesh.as_ptr()))
        {
            self.changed.fill(false);
            let mut moved = false;
            for (body, (_, index)) in instances.zip(&self.leaves) {
                let node = self
                    .branches
                    .get_mut(*index)
                    .ok_or("Invalid rigid ray leaf")?;
                let before = *node;
                node.refit(body.bounds);
                node.set_instance(body.local, body.tint);
                if bytemuck::bytes_of(node) != bytemuck::bytes_of(&before) {
                    *self
                        .changed
                        .get_mut(*index)
                        .ok_or("Invalid rigid ray leaf")? = true;
                    if before.bounds() != body.bounds {
                        invalidate(before.bounds());
                        invalidate(body.bounds);
                        moved = true;
                    } else if before.local != node.local {
                        // Rotation can change a path without changing the box.
                        invalidate(body.bounds);
                    }
                }
            }
            if moved {
                self.refit()?;
            }
            return Ok(None);
        }

        let nodes = instances
            .len()
            .checked_mul(2)
            .ok_or("Rigid ray node count overflow")?
            .saturating_sub(1);
        let bytes = nodes
            .checked_mul(size_of::<Branch>())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or("Rigid ray tree size overflow")?;
        if bytes > limit {
            return Err("Rigid ray tree exceeds storage limit".into());
        }
        let mut next = Self {
            has_blend: false,
            branches: Vec::with_capacity(nodes),
            leaves: Vec::with_capacity(instances.len()),
            changed: vec![true; nodes],
        };
        let mut offsets = HashMap::new();
        let mut rows = Vec::new();
        let mut leaves = Vec::with_capacity(instances.len());
        for (index, body) in instances.enumerate() {
            let entry = offsets.entry(Arc::as_ptr(body.mesh));
            let address = match entry {
                std::collections::hash_map::Entry::Occupied(slot) => *slot.get(),
                std::collections::hash_map::Entry::Vacant(slot) => {
                    let first = offset(rows.len())?;
                    let used = u64::from(first).saturating_mul(super::ROW_BYTES);
                    let mesh = body.mesh.trace_mesh(limit.saturating_sub(used))?;
                    rows.try_reserve(mesh.rows.len())
                        .map_err(|error| error.to_string())?;
                    next.has_blend |= mesh.has_blend;
                    rows.extend(mesh.rows);
                    *slot.insert(first)
                }
            };
            leaves.push(Leaf {
                index,
                bounds: body.bounds,
                inverse: body.local,
                tint: body.tint,
                mesh: address,
            });
            next.leaves.push((Arc::downgrade(body.mesh), 0));
        }
        if !leaves.is_empty() {
            next.split(&mut leaves)?;
        }
        *self = next;
        Ok(Some(rows))
    }

    /// Stable slots let a refit publish just the altered leaves and ancestors.
    pub fn changed_runs(&self, max_gap: usize) -> impl Iterator<Item = (usize, &[Branch])> {
        let mut offset = 0_usize;
        let mut dirty = self
            .changed
            .chunk_by(|a, b| a == b)
            .filter_map(move |run| {
                let start = offset;
                offset = offset.saturating_add(run.len());
                (run.first() == Some(&true)).then_some(start..offset)
            })
            .peekable();
        std::iter::from_fn(move || {
            let mut range = dirty.next()?;
            while let Some(next) =
                dirty.next_if(|next| next.start.saturating_sub(range.end) <= max_gap)
            {
                range.end = next.end;
            }
            Some((range.start, self.branches.get(range)?))
        })
    }

    fn split(&mut self, leaves: &mut [Leaf]) -> Result<(), String> {
        let bounds = leaves.iter().fold(Aabb::EMPTY, |a, b| a.union(&b.bounds));
        let index = self.branches.len();
        let mut node = Branch {
            min: bounds.min,
            max: bounds.max,
            escape: 0,
            mesh: INTERNAL,
            local: [[0.0; 4]; 3],
            tint: [1.0; 4],
        };
        if let [leaf] = leaves {
            let record = self
                .leaves
                .get_mut(leaf.index)
                .ok_or("Missing rigid ray leaf")?;
            record.1 = index;
            node.set_instance(leaf.inverse, leaf.tint);
            node.mesh = leaf.mesh;
        }
        self.branches.push(node);
        if leaves.len() > 1 {
            let [min_x, min_y, min_z] = bounds.min;
            let [max_x, max_y, max_z] = bounds.max;
            let [x, y, z] = [max_x - min_x, max_y - min_y, max_z - min_z];
            let axis = if x >= y.max(z) {
                Vec3::X
            } else if y >= z {
                Vec3::Y
            } else {
                Vec3::Z
            };
            let center = |body: &Leaf| {
                Vec3::from_array(body.bounds.min).dot(axis)
                    + Vec3::from_array(body.bounds.max).dot(axis)
            };
            let mid = leaves.len() / 2;
            let _median =
                leaves.select_nth_unstable_by(mid, |a, b| center(a).total_cmp(&center(b)));
            let (left, right) = leaves.split_at_mut(mid);
            self.split(left)?;
            self.split(right)?;
        }
        let end = offset(self.branches.len())?;
        self.branches
            .get_mut(index)
            .ok_or("Invalid rigid ray branch")?
            .escape = end;
        Ok(())
    }

    fn refit(&mut self) -> Result<(), String> {
        for index in (0..self.branches.len()).rev() {
            let Some([node, children @ ..]) = self.branches.get_mut(index..) else {
                return Err("Invalid rigid ray tree".into());
            };
            if node.mesh != INTERNAL {
                continue;
            }
            let left = children.first().ok_or("Missing left rigid ray child")?;
            let right_index = usize::try_from(left.escape)
                .map_err(|e| e.to_string())?
                .saturating_sub(index.saturating_add(1));
            let right = children
                .get(right_index)
                .ok_or("Missing right rigid ray child")?;
            let bounds = left.bounds().union(&right.bounds());
            if node.bounds() != bounds {
                node.refit(bounds);
                *self
                    .changed
                    .get_mut(index)
                    .ok_or("Invalid rigid ray branch")? = true;
            }
        }
        Ok(())
    }
}
