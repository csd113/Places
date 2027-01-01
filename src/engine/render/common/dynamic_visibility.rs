//! Model-local ray resources for the existing movable scene. Geometry and texture
//! alpha are prepared once per real mesh; movement updates inverse transforms
//! and a revision, preserving visibility for stationary receivers.

use std::collections::HashMap;
use std::sync::Arc;

use glam::{Mat4, Vec3};

use super::dynamic::{DynamicId, DynamicMesh, DynamicObject, DynamicScene};
use crate::engine::lighting::transport::TransportScene;
use crate::engine::spatial::Aabb;

struct CachedMesh {
    mesh: Arc<DynamicMesh>,
    scene: Arc<TransportScene>,
}

/// Builds only missing geometry, without touching the published residency or
/// preparation metrics until the entire membership update is valid.
struct PendingMeshes {
    new: HashMap<usize, CachedMesh>,
    preparation_millis: f64,
}

impl PendingMeshes {
    fn prepare(
        &mut self,
        resident: &HashMap<usize, CachedMesh>,
        mesh: &Arc<DynamicMesh>,
    ) -> Result<Arc<TransportScene>, String> {
        use std::collections::hash_map::Entry;

        let identity = mesh_identity(mesh);
        if let Some(cached) = resident.get(&identity) {
            return Ok(Arc::clone(&cached.scene));
        }
        let cached = match self.new.entry(identity) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let started = std::time::Instant::now();
                let scene = super::light_transport::dynamic_mesh_visibility_scene(mesh)
                    .ok_or_else(|| {
                        format!(
                            "cannot prepare movable visibility for '{}'",
                            mesh.model_path
                        )
                    })?;
                self.preparation_millis = started
                    .elapsed()
                    .as_secs_f64()
                    .mul_add(1000.0_f64, self.preparation_millis);
                entry.insert(CachedMesh {
                    mesh: Arc::clone(mesh),
                    scene: Arc::new(scene),
                })
            }
        };
        Ok(Arc::clone(&cached.scene))
    }
}

#[derive(Clone)]
struct Caster {
    id: DynamicId,
    mesh: usize,
    pose: CasterPose,
    scene: Arc<TransportScene>,
}

impl Caster {
    fn same_member(&self, id: DynamicId, mesh: usize) -> bool {
        self.id == id && self.mesh == mesh
    }

    fn same_placement(&self, other: &Self) -> bool {
        self.mesh == other.mesh && self.pose.matrix == other.pose.matrix
    }
}

#[derive(Clone, Copy)]
struct CasterPose {
    // Cosmetic tools cast drawn shadows without blocking the flashlight
    // observation sent to AI or changing the light's placement.
    display_only: bool,
    matrix: [[u32; 4]; 4],
    inverse: Mat4,
    bounds: Aabb,
    rounding_scale: f64,
    tint: [f32; 3],
}

impl CasterPose {
    fn retinted(&self, tint: [f32; 3], region: &mut Aabb) -> Option<Self> {
        if self.tint.map(f32::to_bits) == tint.map(f32::to_bits) {
            return None;
        }
        *region = region.union(&self.bounds);
        Some(Self { tint, ..*self })
    }

    fn prepare(
        object: &DynamicObject,
        transform: Mat4,
        matrix: [[u32; 4]; 4],
    ) -> Result<Self, String> {
        let invalid = || {
            format!(
                "invalid movable visibility transform for '{}'",
                object.mesh().model_path
            )
        };
        if !transform.is_finite() {
            return Err(invalid());
        }
        let inverse = transform.inverse();
        let bounds = object.world_bounds();
        if !inverse.is_finite()
            || !bounds
                .min
                .iter()
                .chain(&bounds.max)
                .all(|value| value.is_finite())
        {
            return Err(invalid());
        }
        Ok(Self {
            matrix,
            inverse,
            bounds,
            tint: object.albedo_tint(),
            display_only: object.is_display_only(),
            rounding_scale: placement_rounding_scale(transform, object.mesh().bounds),
        })
    }
}

/// Measured preparation and resident geometry counters. Triangle count is not
/// a complete allocator/RSS estimate; the cached ray resource also has BVHs.
#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct DynamicVisibilityStats {
    pub casters: usize,
    pub meshes: usize,
    pub triangles: usize,
    pub model_builds: usize,
    pub preparation_millis: f64,
}

/// Covers every object admitted by the ordinary dynamic scene's existing
/// limits. There is no second caster count or name-dependent classification.
#[derive(Default)]
pub struct DynamicVisibility {
    world_only: bool,
    meshes: HashMap<usize, CachedMesh>,
    casters: Vec<Caster>,
    pending_poses: Vec<(usize, CasterPose)>,
    revision: u64,
    changed_from: u64,
    changed_regions: Vec<Aabb>,
    albedo_revision: u64,
    retinted: Option<Aabb>,
    scene_revision: u64,
    model_builds: usize,
    preparation_millis: f64,
}

impl DynamicVisibility {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Gameplay sight retains movable blockers independently of the lighting tree.
    pub(in crate::engine::render) fn world() -> Self {
        Self {
            world_only: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// Independent old/new caster regions avoid invalidating the empty space
    /// between unrelated changes. Missing history still requires full refresh.
    #[must_use]
    pub fn changed_regions_since(&self, revision: u64) -> Option<&[Aabb]> {
        if revision == self.revision {
            Some(&[])
        } else if revision == self.changed_from {
            Some(&self.changed_regions)
        } else {
            None
        }
    }

    /// Pigment changes affect traced radiance without changing visibility.
    pub const fn albedo_revision(&self) -> u64 {
        self.albedo_revision
    }

    /// A consumer that missed a publication must refresh the whole field.
    pub fn albedo_region_since(&self, revision: u64) -> Option<Aabb> {
        self.retinted
            .filter(|_| revision.wrapping_add(1) == self.albedo_revision)
    }

    fn publish_albedo(&mut self, region: Aabb) {
        if !region.is_empty() {
            self.retinted = Some(region);
            self.albedo_revision = self.albedo_revision.wrapping_add(1);
        }
    }

    pub fn ray_instances(
        &self,
    ) -> impl ExactSizeIterator<
        Item = crate::engine::lighting::transport::tracing::bodies::Instance<'_>,
    > + Clone {
        self.casters.iter().map(|caster| {
            crate::engine::lighting::transport::tracing::bodies::Instance {
                mesh: &caster.scene,
                bounds: caster.pose.bounds,
                local: caster.pose.inverse,
                tint: caster.pose.tint,
            }
        })
    }

    #[must_use]
    pub fn stats(&self) -> DynamicVisibilityStats {
        DynamicVisibilityStats {
            casters: self.casters.len(),
            meshes: self.meshes.len(),
            triangles: self
                .meshes
                .values()
                .map(|mesh| mesh.scene.triangle_count())
                .sum(),
            model_builds: self.model_builds,
            preparation_millis: self.preparation_millis,
        }
    }

    /// Call after every object transform advanced and before receiver samples.
    /// A stationary scene performs no allocation, scene construction or update.
    pub fn sync(&mut self, dynamic: &DynamicScene) -> Result<bool, String> {
        if dynamic.revision() == self.scene_revision
            && let Some(changed) = self.sync_poses(dynamic)?
        {
            return Ok(changed);
        }
        self.sync_membership(dynamic)
    }

    // A scene revision does not track suspending and restoring objects. Check
    // the visible IDs and meshes in order while staging only the changed poses.
    // Do not publish any pose or invalidate bounds until every change validates.
    fn sync_poses(&mut self, dynamic: &DynamicScene) -> Result<Option<bool>, String> {
        self.pending_poses.clear();
        let mut movement = false;
        let mut retinted = Aabb::EMPTY;
        let mut objects = dynamic.objects().iter().filter(|object| {
            object.visible() && object.occludes && (!self.world_only || !object.probe_lit())
        });
        for (slot, previous) in self.casters.iter().enumerate() {
            let Some(object) = objects.next() else {
                return Ok(None);
            };
            if !previous.same_member(object.id(), mesh_identity(object.mesh())) {
                return Ok(None);
            }
            let transform = object.transform();
            let matrix = matrix_bits(transform);
            if matrix != previous.pose.matrix
                || previous.pose.display_only != object.is_display_only()
            {
                movement = true;
                self.pending_poses
                    .push((slot, CasterPose::prepare(object, transform, matrix)?));
            } else if let Some(pose) = previous.pose.retinted(object.albedo_tint(), &mut retinted) {
                self.pending_poses.push((slot, pose));
            }
        }
        if objects.next().is_some() {
            return Ok(None);
        }
        if self.pending_poses.is_empty() {
            return Ok(Some(false));
        }
        if movement {
            self.changed_regions.clear();
        }
        for (slot, pose) in self.pending_poses.drain(..) {
            // The slots came from iterating this same slice, whose length
            // and order have not changed. No error can interrupt publication.
            #[allow(
                clippy::indexing_slicing,
                reason = "slot enumerated from the same unchanged slice"
            )]
            let caster = &mut self.casters[slot];
            if caster.pose.matrix != pose.matrix {
                self.changed_regions
                    .extend([caster.pose.bounds, pose.bounds]);
            }
            caster.pose = pose;
        }
        if movement {
            self.publish_changes(dynamic.revision());
        }
        self.publish_albedo(retinted);
        Ok(Some(movement))
    }

    fn sync_membership(&mut self, dynamic: &DynamicScene) -> Result<bool, String> {
        let previous_slots: HashMap<_, _> = self
            .casters
            .iter()
            .enumerate()
            .map(|(slot, caster)| (caster.id, slot))
            .collect();
        let mut casters = Vec::with_capacity(dynamic.objects().len());
        let mut retinted = Aabb::EMPTY;
        let mut meshes = PendingMeshes {
            new: HashMap::new(),
            preparation_millis: self.preparation_millis,
        };
        for object in dynamic.objects().iter().filter(|object| {
            object.visible() && object.occludes && (!self.world_only || !object.probe_lit())
        }) {
            let id = object.id();
            let mesh = mesh_identity(object.mesh());
            let transform = object.transform();
            let matrix = matrix_bits(transform);
            if let Some(previous) = previous_slots
                .get(&id)
                .and_then(|slot| self.casters.get(*slot))
                .filter(|caster| {
                    caster.mesh == mesh
                        && caster.pose.matrix == matrix
                        && caster.pose.display_only == object.is_display_only()
                })
            {
                let mut caster = previous.clone();
                if let Some(pose) = previous.pose.retinted(object.albedo_tint(), &mut retinted) {
                    caster.pose = pose;
                }
                casters.push(caster);
            } else {
                let pose = CasterPose::prepare(object, transform, matrix)?;
                let scene = meshes.prepare(&self.meshes, object.mesh())?;
                casters.push(Caster {
                    id,
                    mesh,
                    pose,
                    scene,
                });
            }
        }
        // All fallible preparation is complete. Commit membership, dirty
        // history and mesh accounting together.
        // A scene edit can involve only hidden or non-occluding objects.
        // Keep the last motion history until a new caster revision replaces it.
        let changed = self.casters.len() != casters.len()
            || self
                .casters
                .iter()
                .zip(&casters)
                .any(|(old, new)| old.id != new.id || !old.same_placement(new));
        if changed {
            self.changed_regions.clear();
            collect_membership_regions(&self.casters, &casters, &mut self.changed_regions);
            self.publish_changes(dynamic.revision());
        } else {
            self.scene_revision = dynamic.revision();
        }
        self.casters = casters;
        self.publish_albedo(retinted);
        self.model_builds = self.model_builds.saturating_add(meshes.new.len());
        self.preparation_millis = meshes.preparation_millis;
        self.meshes.extend(meshes.new);
        // Keep geometry for suspended objects too. Transform-only updates
        // cannot make a mesh unused and never sweep this cache.
        self.meshes.retain(|identity, cached| {
            dynamic.objects().iter().any(|object| {
                mesh_identity(object.mesh()) == *identity
                    && Arc::ptr_eq(object.mesh(), &cached.mesh)
            })
        });
        Ok(changed)
    }

    const fn publish_changes(&mut self, scene_revision: u64) {
        self.changed_from = self.revision;
        self.revision = self.revision.wrapping_add(1);
        self.scene_revision = scene_revision;
    }

    /// Gameplay visibility uses each physical mesh/UV/alpha in its current world transform.
    /// Self exclusion is an object identity, independent of shared mesh names.
    #[must_use]
    pub fn transmittance(&self, from: [f32; 3], to: [f32; 3], excluded: Option<DynamicId>) -> f32 {
        if !from.iter().chain(&to).all(|value| value.is_finite()) {
            return 0.0;
        }
        if self.casters.is_empty() {
            return 1.0;
        }
        // Small sets already reject cheaply in each model's BVH. Amortize the
        // additional world-space slabs only across a large caster set.
        if self.casters.len() < 64 {
            self.transmittance_candidates::<false>(from, to, excluded)
        } else {
            self.transmittance_candidates::<true>(from, to, excluded)
        }
    }

    fn transmittance_candidates<const REFINE: bool>(
        &self,
        from: [f32; 3],
        to: [f32; 3],
        excluded: Option<DynamicId>,
    ) -> f32 {
        let mut throughput = 1.0_f32;
        let segment = REFINE.then(|| VisibilitySegment::new(from, to));
        for caster in &self.casters {
            if caster.pose.display_only
                || excluded == Some(caster.id)
                || !segment_bounds_overlap(from, to, caster.pose.bounds)
                || segment.as_ref().is_some_and(|query| {
                    !query.overlaps(caster.pose.bounds, caster.pose.rounding_scale)
                })
            {
                continue;
            }
            let local_from = caster
                .pose
                .inverse
                .transform_point3(Vec3::from_array(from))
                .to_array();
            let local_to = caster
                .pose
                .inverse
                .transform_point3(Vec3::from_array(to))
                .to_array();
            throughput *= caster.scene.transmittance(local_from, local_to);
            if throughput <= 0.0 {
                return 0.0;
            }
        }
        throughput
    }
}

fn collect_membership_regions(previous: &[Caster], current: &[Caster], regions: &mut Vec<Aabb>) {
    let same_layout = previous.len() == current.len()
        && previous
            .iter()
            .zip(current)
            .all(|(old, new)| old.id == new.id);
    if same_layout {
        for (old, new) in previous.iter().zip(current) {
            if !old.same_placement(new) {
                regions.extend([old.pose.bounds, new.pose.bounds]);
            }
        }
    } else {
        // Admission, removal and reordering are uncommon. Retain old/new
        // ordering and match by ID so unaffected neighbours stay cached.
        for (before, after) in [(previous, current), (current, previous)] {
            for caster in before {
                if !after
                    .iter()
                    .any(|other| caster.id == other.id && caster.same_placement(other))
                {
                    regions.push(caster.pose.bounds);
                }
            }
        }
    }
}

fn mesh_identity(mesh: &Arc<DynamicMesh>) -> usize {
    std::ptr::from_ref(mesh.as_ref()).addr()
}

fn matrix_bits(matrix: Mat4) -> [[u32; 4]; 4] {
    matrix
        .to_cols_array_2d()
        .map(|column| column.map(f32::to_bits))
}

fn segment_bounds_overlap(from: [f32; 3], to: [f32; 3], bounds: Aabb) -> bool {
    from.into_iter()
        .zip(to)
        .zip(bounds.min.into_iter().zip(bounds.max))
        .all(|((a, b), (minimum, maximum))| a.min(b) <= maximum && a.max(b) >= minimum)
}

/// Bound the magnitude of placement arithmetic before cancellation. A large
/// imported pivot translated back to the origin still needs its f32 rounding
/// allowance, even when the final world bounds and ray endpoints are small.
fn placement_rounding_scale(transform: Mat4, local: Aabb) -> f64 {
    let [x, y, z] = std::array::from_fn(|axis| {
        f64::from(local.min.get(axis).copied().unwrap_or(0.0_f32).abs()).max(f64::from(
            local.max.get(axis).copied().unwrap_or(0.0_f32).abs(),
        ))
    });
    let mut rows = [0.0_f64; 3];
    for (column, extent) in transform
        .to_cols_array_2d()
        .into_iter()
        .zip([x, y, z, 1.0_f64])
    {
        for (sum, coefficient) in rows.iter_mut().zip(column) {
            *sum = f64::from(coefficient.abs()).mul_add(extent, *sum);
        }
    }
    rows.into_iter().fold(1.0_f64, f64::max)
}

/// Reject clear diagonal misses before transforming a ray into a mesh BVH.
/// Double precision and outward padding retain boundary/near-parallel cases;
/// uncertain overlaps still use the unchanged triangle/alpha query.
struct VisibilitySegment {
    origin: [f64; 3],
    inverse: [f64; 3],
    parallel: [bool; 3],
    scale: f64,
}

impl VisibilitySegment {
    fn new(from: [f32; 3], to: [f32; 3]) -> Self {
        let origin = from.map(f64::from);
        let delta: [f64; 3] = std::array::from_fn(|axis| {
            f64::from(to.get(axis).copied().unwrap_or(0.0_f32))
                - origin.get(axis).copied().unwrap_or(0.0_f64)
        });
        Self {
            origin,
            inverse: delta.map(|value| {
                if value == 0.0_f64 {
                    0.0_f64
                } else {
                    value.recip()
                }
            }),
            parallel: delta.map(|value| value == 0.0_f64),
            scale: from
                .into_iter()
                .chain(to)
                .fold(1.0_f64, |scale, value| scale.max(f64::from(value.abs()))),
        }
    }

    fn overlaps(&self, bounds: Aabb, placement_scale: f64) -> bool {
        // Covers f32 transform/triangle rounding as well as the slab division.
        // It only admits more candidates, never changes a mesh's ray answer.
        let scale = bounds
            .min
            .into_iter()
            .chain(bounds.max)
            .fold(self.scale.max(placement_scale), |scale, value| {
                scale.max(f64::from(value.abs()))
            });
        let padding = scale * f64::from(f32::EPSILON) * 16.0_f64;
        let mut entry = 0.0_f64;
        let mut exit = 1.0_f64;
        for (((origin, inverse), parallel), (minimum, maximum)) in self
            .origin
            .into_iter()
            .zip(self.inverse)
            .zip(self.parallel)
            .zip(bounds.min.into_iter().zip(bounds.max))
        {
            let low = f64::from(minimum) - padding;
            let high = f64::from(maximum) + padding;
            if parallel {
                if origin < low || origin > high {
                    return false;
                }
            } else {
                let a = (low - origin) * inverse;
                let b = (high - origin) * inverse;
                entry = entry.max(a.min(b));
                exit = exit.min(a.max(b));
                if entry > exit {
                    return false;
                }
            }
        }
        true
    }
}
