//! GPU state for the installed world's live illumination. All views share
//! source and shadow data. Each view computes its own frustum-cell assignment.

mod clusters;
mod plan;
pub use plan::Plan;
pub(super) mod probes;
pub(super) mod receivers;
mod records;
pub use probes::VIEW_BYTES;
pub use records::MIN_BYTES;
use records::{Cabin, HEADER, Header, LIGHT_BYTES, Light};
mod shadows;

#[cfg(test)]
#[path = "../../../tests/lighting_partition.rs"]
mod lighting_partition;

use bytemuck::Zeroable;

use super::character::WgpuCharacters;
use super::world::WorldFrame;
use crate::engine::lighting::attached_lights::DynamicLight;
use crate::engine::lighting::clusters::Grid;
use crate::engine::lighting::flashlight::Flashlight;
use crate::engine::lighting::indirect::{Change, Field};
use crate::engine::lighting::shadows::ShadowCache;
use crate::engine::lighting::sources::Sources;
use crate::engine::render::common::character::CharacterScene;
use crate::engine::render::common::dynamic_visibility::DynamicVisibility;

/// Pipelines outlive map-sized buffers. Cloning a wgpu handle keeps the
/// native program and its inferred layout, without recompiling WGSL.
pub struct Programs {
    tile_clear: wgpu::RenderPipeline,
    clusters: wgpu::ComputePipeline,
    probes: probes::Programs,
    pub(super) receivers: receivers::Programs,
}

impl Programs {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            tile_clear: shadows::tile_clear(device),
            clusters: super::compute::pipeline(
                device,
                "lighting-clusters",
                concat!(include_str!("lights.wgsl"), include_str!("clusters.wgsl")),
            ),
            probes: probes::Programs::new(device),
            receivers: receivers::Programs::new(device),
        }
    }
}

/// Cloning these handles does not duplicate GPU storage. Visibility-only
/// draws use their own inert bindings so they never read the depth attachment.
#[derive(Clone)]
pub struct Bindings {
    pub lights: wgpu::Buffer,
    pub clusters: wgpu::Buffer,
    pub depth: wgpu::TextureView,
    pub volume: probes::Volume,
}

impl Bindings {
    fn new(
        device: &wgpu::Device,
        depth: &wgpu::Texture,
        light_bytes: u64,
        cluster_bytes: u64,
        size: [u32; 2],
    ) -> Self {
        let buffer = |label, bytes| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Self {
            lights: buffer("lighting-sources", light_bytes),
            clusters: buffer("lighting-clusters", cluster_bytes),
            depth: shadows::depth_array(depth),
            volume: probes::Volume::new(device, size),
        }
    }

    pub fn empty(device: &wgpu::Device) -> Self {
        Self::new(device, &shadows::depth(device, 1, 1), MIN_BYTES, 4, [1, 1])
    }
}

/// All GPU allocations can fail while the active sources still belong to
/// their current map. Only publication transfers that mutable state.
pub struct Staged {
    bindings: Bindings,
    clusters: clusters::Clusters,
    atlas: shadows::Atlas,
    cache: ShadowCache,
    probes: probes::Probes,
    plan: Plan,
}

impl Staged {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        programs: &Programs,
        plan: Plan,
        level: &crate::engine::level::LevelDef,
        geometry: wgpu::Buffer,
        recycled: Option<wgpu::Texture>,
    ) -> Self {
        let budget = plan.shadows;
        let depth =
            recycled.unwrap_or_else(|| shadows::depth(device, budget.edge, budget.layers()));
        let field = Field::new(plan.quality, level);
        let bindings = Bindings::new(
            device,
            &depth,
            plan.light_bytes,
            plan.grid.bytes,
            field.profile.texture_size(),
        );
        let probes =
            probes::Probes::new(device, field, geometry, &bindings, plan, &programs.probes);
        let atlas = shadows::Atlas::new(device, budget, &depth, &programs.tile_clear);
        let clusters = clusters::Clusters::new(device, plan.grid, &bindings, &programs.clusters);
        queue.write_buffer(&bindings.lights, 0, bytemuck::bytes_of(&plan.header));
        let [x, y, z, _] = plan.header.grid;
        let [locals, count, _, taps] = plan.header.counts;
        crate::engine::logging::info(format_args!(
            "[lighting] quality={} sources={count} local={locals} grid={x}x{y}x{z} words={} cluster_bytes={} source_bytes={} shadow_edge={} layers={} filter={taps} geometry={} targets={} staging={} overflow=0",
            plan.quality.name(),
            plan.grid.words,
            plan.grid.bytes,
            plan.light_bytes,
            budget.edge,
            budget.layers(),
            plan.geometry,
            plan.targets,
            plan.staging
        ));
        Self {
            bindings,
            clusters,
            atlas,
            cache: ShadowCache::new(budget),
            probes,
            plan,
        }
    }

    pub fn publish(self, sources: Sources) -> Lighting {
        Lighting {
            bindings: self.bindings,
            atlas: self.atlas,
            clusters: self.clusters,
            probes: self.probes,
            cache: self.cache,
            warmup: None,
            spares: shadows::Spares::default(),
            sources,
            capacity: self.plan.capacity,
            header: self.plan.header,
            plan: self.plan,
            casters: shadows::Casters::default(),
            records: Vec::new(),
            changed: true,
            #[cfg(feature = "visual-diagnostics")]
            last_upload: 0,
        }
    }
}

struct Warmup {
    staged: Staged,
    remaining: usize,
}

pub struct Lighting {
    pub plan: Plan,
    pub bindings: Bindings,
    pub clusters: clusters::Clusters,
    pub atlas: shadows::Atlas,
    pub probes: probes::Probes,
    cache: ShadowCache,
    casters: shadows::Casters,
    warmup: Option<Warmup>,
    spares: shadows::Spares,
    sources: Sources,
    capacity: usize,
    header: Header,
    records: Vec<Light>,
    changed: bool,
    #[cfg(feature = "visual-diagnostics")]
    last_upload: u64,
}

impl Lighting {
    pub fn plan_for(
        &self,
        limits: &wgpu::Limits,
        quality: crate::engine::quality::QualityLevel,
        level: &crate::engine::level::LevelDef,
    ) -> Result<Plan, String> {
        Plan::new(
            limits,
            quality,
            level,
            &self.sources,
            self.probes.scene.size(),
        )
    }

    pub fn reusable_depth(&self, plan: Plan) -> Option<(wgpu::Texture, u64)> {
        self.spares
            .lookup(plan.shadows)
            .map(|depth| (depth, plan.shadows.depth_bytes()))
    }

    pub fn idle_bytes(&self) -> u64 {
        self.spares.bytes()
    }

    pub fn expire_idle(&mut self) {
        self.spares.expire();
    }

    pub fn release_idle(&mut self) -> u64 {
        std::mem::take(&mut self.spares).bytes()
    }

    pub fn needs_prefill(&self) -> bool {
        // Small sets can be drawn on the first frame at comparable cost to
        // a regular refresh. Dense clusters would stall on dozens of passes.
        self.sources
            .lights
            .iter()
            .filter(|light| light.casts())
            .nth(6)
            .is_some()
    }

    pub fn prefill(&mut self, staged: Staged) {
        self.spares.claim(staged.plan.shadows);
        self.warmup = Some(Warmup {
            remaining: staged.plan.shadows.sets,
            staged,
        });
    }

    pub const fn preparing(&self) -> bool {
        self.warmup.is_some()
    }

    pub fn pending_bytes(&self) -> u64 {
        self.warmup.as_ref().map_or(0, |work| {
            work.staged
                .plan
                .targets
                .saturating_add(work.staged.plan.staging)
        })
    }

    pub fn cancel_prefill(&mut self) -> u64 {
        let bytes = self.pending_bytes();
        self.warmup = None;
        bytes
    }

    pub fn next_atlas(&self) -> Option<&shadows::Atlas> {
        self.warmup.as_ref().map(|work| &work.staged.atlas)
    }

    pub fn prefill_running(&self) -> bool {
        self.warmup.as_ref().is_some_and(|work| work.remaining != 0)
    }

    pub fn take_ready(&mut self) -> Option<Staged> {
        if self.warmup.as_ref()?.remaining == 0 {
            self.warmup.take().map(|work| work.staged)
        } else {
            None
        }
    }

    pub fn replace(&mut self, staged: Staged, keep_spares: bool) -> u64 {
        self.spares.claim(staged.plan.shadows);
        let retained = if keep_spares {
            self.spares.retain(self.plan.shadows, &self.bindings.depth)
        } else {
            0
        };
        let mut next = staged.publish(std::mem::take(&mut self.sources));
        next.casters = std::mem::take(&mut self.casters);
        next.probes.inherit_geometry(&mut self.probes);
        next.spares = std::mem::take(&mut self.spares);
        *self = next;
        retained
    }

    #[cfg(feature = "visual-diagnostics")]
    pub fn diagnostic(&self) -> serde_json::Value {
        let budget = self.cache.budget;
        let resident = self.cache.assignments.iter().flatten().count();
        let updates = self.cache.updates.len();
        let faces = self
            .cache
            .updates
            .iter()
            .map(|update| update.mask.count_ones())
            .sum::<u32>();
        let active = self
            .sources
            .lights
            .iter()
            .filter(|light| light.active())
            .count();
        serde_json::json!({
            "sources": self.sources.lights.len(), "active": active,
            "quality": self.plan.quality.name(), "geometry_bytes":self.plan.geometry,
            "targets_bytes":self.plan.targets,"staging_bytes":self.plan.staging,
            "shadow_filter":self.header.counts[3], "pending_bytes":self.pending_bytes(), "idle_depth_bytes":self.idle_bytes(),
            "active_probes": self.probes.field.active, "updated_probes":self.probes.field.jobs.len(),
            "rays_per_group": crate::engine::lighting::indirect::RAYS,
            "trace_groups": self.probes.trace_groups(),
            "source_bytes": self.bindings.lights.size(), "uploaded_source_bytes": self.last_upload,
            "cluster_bytes": self.bindings.clusters.size(), "shadow_edge": budget.edge,
            "shadow_bytes": budget.depth_bytes(),
            "shadow_layers": budget.layers(), "resident_sets": resident, "updated_sets": updates,
            "reused_sets": resident.saturating_sub(updates), "updated_faces": faces,
            "camera_upload_bytes": u64::from(faces).saturating_mul(super::world::CAMERA_UNIFORM_SIZE)
        })
    }

    pub fn caster_published(&mut self, bounds: crate::engine::spatial::Aabb) {
        let changed = Some(std::slice::from_ref(&bounds));
        self.cache.invalidate(changed);
        if let Some(work) = &mut self.warmup {
            work.staged.cache.invalidate(changed);
        }
        self.probes.geometry_changed(Some(bounds));
    }

    pub fn relight(&mut self, replacement: Sources) -> Result<(), String> {
        if let Some(bounds) = self.sources.relight(replacement)? {
            self.changed = true;
            self.clusters.invalidate();
            self.probes.source_changed();
            self.probes.field.changed(Some(bounds), Change::Power);
            // ShadowCache checks the projection itself. Changing colour or
            // brightness alone leaves the previous depth valid.
        }
        Ok(())
    }

    pub fn inherit_controls(&mut self, previous: &Self) {
        self.sources.inherit_controls(&previous.sources);
    }

    pub fn apply_toggles(&mut self, toggles: impl Iterator<Item = (usize, bool)>) {
        // Lamps on one circuit can be far apart. Keep their influence
        // regions separate and invalidate the shared lists only once.
        let mut switched = false;
        for (owner, enabled) in toggles {
            if let Some(bounds) = self.sources.set_enabled(owner, enabled) {
                self.probes.field.changed(Some(bounds), Change::Power);
                switched = true;
            }
        }
        if switched {
            self.changed = true;
            self.clusters.invalidate();
            self.probes.source_changed();
        }
    }

    pub fn water_lit(&self) -> bool {
        self.sources
            .lights
            .iter()
            .any(|source| source.affects_water())
    }

    pub fn set_focus(
        &mut self,
        id: &str,
        on: Option<bool>,
        intensity: Option<f32>,
        color: Option<[f32; 3]>,
    ) -> bool {
        let Some(changed) = self.sources.set_focus(id, on, intensity, color) else {
            return false;
        };
        if changed {
            self.changed = true;
            self.clusters.invalidate();
        }
        true
    }

    pub fn move_prop_lights(
        &mut self,
        actors: &CharacterScene,
        dynamic: &crate::engine::render::common::dynamic::DynamicScene,
    ) -> Result<(), String> {
        if !self.sources.has_prop_lights() {
            return Ok(());
        }
        let animated = actors
            .characters()
            .iter()
            .filter_map(|actor| Some((actor.prop_index?, actor.transform(), actor.is_visible())));
        let floating = dynamic
            .objects()
            .iter()
            .filter_map(|item| Some((item.float()?.prop_index, item.transform(), item.visible())));
        for (index, pose, present) in animated.chain(floating) {
            if let Some(motion) = self.sources.place_prop(index, pose, present)? {
                self.changed = true;
                self.clusters.invalidate();
                self.probes.source_changed();
                self.probes
                    .field
                    .changed(Some(motion.bounds), Change::emitter(motion.switched));
            }
        }
        Ok(())
    }

    pub fn update_attachments<'a>(
        &mut self,
        queue: &wgpu::Queue,
        lights: impl Iterator<Item = &'a DynamicLight>,
        local: Option<Flashlight>,
        peer: Option<Flashlight>,
    ) -> Result<(), String> {
        if let Some(motion) = self
            .sources
            .update_attachments(lights, local, peer, self.capacity)?
        {
            self.changed = true;
            self.clusters.invalidate();
            self.probes.source_changed();
            self.probes
                .field
                .changed(Some(motion.bounds), Change::emitter(motion.switched));
        }
        // A replacement can finish shadow prefill after the last membership
        // change. Its staged header may be stale even on a motionless frame.
        if self.header.sync_sources(&self.sources)? {
            queue.write_buffer(&self.bindings.lights, 0, bytemuck::bytes_of(&self.header));
        }
        Ok(())
    }

    pub fn prepare(
        &mut self,
        queue: &wgpu::Queue,
        frame: &WorldFrame,
        dynamic: &DynamicVisibility,
        actors: &CharacterScene,
        uploaded: Option<&WgpuCharacters>,
    ) -> bool {
        let changes = self.casters.changes(dynamic, actors, uploaded);
        self.cache.invalidate(changes);
        let mut prefilling = false;
        if let Some(work) = &mut self.warmup {
            let staged = &mut work.staged;
            staged.cache.invalidate(changes);
            let complete = staged
                .cache
                .prefill(&self.sources.lights, frame.eye, &frame.frustum);
            staged.atlas.prepare(queue, &staged.cache);
            prefilling = !staged.cache.updates.is_empty();
            // Under continuous movement, hand the remaining invalidated
            // regions to the normal per-frame scheduler after a bounded wait.
            work.remaining = if complete {
                0
            } else {
                work.remaining.saturating_sub(1)
            };
        }
        if let Some(regions) = changes {
            for &bounds in regions {
                self.probes.field.changed(Some(bounds), Change::Geometry);
            }
        } else {
            // Multiple updates between views can outlive the bounded motion history.
            self.probes.geometry_changed(None);
        }
        self.cache
            .prepare(&self.sources.lights, frame.eye, &frame.frustum);
        self.atlas.prepare(queue, &self.cache);
        self.records
            .resize(self.sources.lights.len(), Light::zeroed());
        for ((light, input), slot) in self
            .records
            .iter_mut()
            .zip(&self.sources.lights)
            .zip(&self.cache.assignments)
        {
            let packed = Light::pack(*input, *slot);
            if packed != *light {
                *light = packed;
                self.changed = true;
            }
        }
        #[cfg(feature = "visual-diagnostics")]
        {
            self.last_upload = if self.changed {
                u64::try_from(self.records.len())
                    .unwrap_or(0)
                    .saturating_mul(LIGHT_BYTES)
            } else {
                0
            };
        }
        if self.changed && !self.records.is_empty() {
            queue.write_buffer(
                &self.bindings.lights,
                HEADER,
                bytemuck::cast_slice(&self.records),
            );
            self.changed = false;
        }
        prefilling || !self.cache.updates.is_empty()
    }
}
