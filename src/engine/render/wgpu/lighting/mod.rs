//! GPU state for the installed world's live illumination. All views share
//! source and shadow data. Each view computes its own frustum-cell assignment.

mod clusters;
pub(super) mod entities;
mod plan;
pub use plan::Plan;
pub(super) mod probes;
pub(super) mod receiver_history;
pub(super) mod receivers;
mod records;
pub use probes::VIEW_BYTES;
pub use records::MIN_BYTES;
use records::{Cabin, HEADER, Header, LIGHT_BYTES, Light};
mod shadows;

use super::character::WgpuCharacters;
use super::world::WorldFrame;
use crate::engine::lighting::attached_lights::DynamicLight;
use crate::engine::lighting::clusters::Grid;
use crate::engine::lighting::flashlight::Flashlight;
use crate::engine::lighting::indirect::{Change, Field, Profile};
use crate::engine::lighting::shadows::ShadowCache;
use crate::engine::lighting::sources::{Emitter, LightId, Sources, Spotlight};
use crate::engine::render::common::character::CharacterScene;
use crate::engine::render::common::dynamic_visibility::DynamicVisibility;

/// Pipelines outlive map-sized buffers. Cloning a wgpu handle keeps the
/// native program and its inferred layout, without recompiling WGSL.
pub struct Programs {
    pub(super) tile_clear: wgpu::RenderPipeline,
    pub(super) pool_visibility: Option<super::pool_visibility::Programs>,
    clusters: wgpu::ComputePipeline,
    entities: wgpu::ComputePipeline,
    probes: probes::Programs,
    pub(super) receivers: receivers::Programs,
    pub(super) classify: wgpu::ComputePipeline,
}

impl Programs {
    pub fn new(device: &wgpu::Device) -> Self {
        Self {
            tile_clear: shadows::tile_clear(device),
            pool_visibility: receivers::metal_tuning(device)
                .then(|| super::pool_visibility::Programs::new(device)),
            clusters: super::compute::pipeline(
                device,
                "lighting-clusters",
                concat!(include_str!("lights.wgsl"), include_str!("clusters.wgsl")),
            ),
            probes: probes::Programs::new(device),
            entities: entities::pipeline(device),
            receivers: receivers::Programs::new(device),
            classify: receiver_history::pipeline(device),
        }
    }
}

/// Cloning these handles does not duplicate GPU storage. Visibility-only
/// draws use their own inert bindings so they never read the depth attachment.
#[derive(Clone)]
pub struct Bindings {
    pub lights: wgpu::Buffer,
    pub entity_lobes: wgpu::Buffer,
    pub clusters: wgpu::Buffer,
    cluster_camera: wgpu::Buffer,
    pub depth: wgpu::TextureView,
    pub volume: probes::Volume,
}

impl Bindings {
    fn new(
        device: &wgpu::Device,
        depth: &wgpu::Texture,
        light_bytes: u64,
        cluster_bytes: u64,
        volume: probes::Volume,
        entity_bytes: u64,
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
            entity_lobes: buffer("entity-lobes", entity_bytes),
            clusters: buffer("lighting-clusters", cluster_bytes),
            cluster_camera: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("lighting-cluster-camera"),
                size: 64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::UNIFORM,
                mapped_at_creation: false,
            }),
            depth: shadows::depth_array(depth),
            volume,
        }
    }

    pub fn empty(device: &wgpu::Device) -> Self {
        Self::new(
            device,
            &shadows::depth(device, 1, 1),
            MIN_BYTES,
            4,
            probes::Volume::new(device, [1, 1]),
            entities::LIGHT_BYTES,
        )
    }
}

/// Only a change within the same installed scene can share the live field.
/// Shadow prefill never writes the probe volume before publication.
#[derive(Default)]
pub struct Reuse {
    depth: Option<wgpu::Texture>,
    volume: Option<probes::Volume>,
}

/// All GPU allocations can fail while the active sources still belong to
/// their current map. Only publication transfers that mutable state.
pub struct Staged {
    entities: entities::Entities,
    bindings: Bindings,
    clusters: clusters::Clusters,
    atlas: shadows::Atlas,
    cache: ShadowCache,
    probes: Box<probes::Probes>,
    plan: Plan,
    shared_volume_bytes: u64,
}

impl Staged {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        programs: &Programs,
        plan: Plan,
        level: &crate::engine::level::LevelDef,
        geometry: wgpu::Buffer,
        reuse: Reuse,
    ) -> Self {
        let budget = plan.shadows;
        let depth = reuse
            .depth
            .unwrap_or_else(|| shadows::depth(device, budget.edge, budget.layers()));
        let field = Field::new(plan.quality, plan.coverage, level);
        let shared_volume_bytes = if reuse.volume.is_some() {
            plan.volume_bytes
        } else {
            0
        };
        let bindings = Bindings::new(
            device,
            &depth,
            plan.light_bytes,
            plan.grid.bytes,
            reuse
                .volume
                .unwrap_or_else(|| probes::Volume::new(device, field.profile.texture_size())),
            entities::OUTPUT_BYTES,
        );
        // Keep the level's probe and motion state off the renderer's stack.
        let probes = Box::new(probes::Probes::new(
            device,
            field,
            geometry,
            &bindings,
            plan,
            &programs.probes,
        ));
        let atlas = shadows::Atlas::new(device, budget, &depth, &programs.tile_clear);
        let clusters = clusters::Clusters::new(
            device,
            plan.grid,
            plan.header.grid[3],
            &bindings,
            &programs.clusters,
        );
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
            entities: entities::Entities::new(
                device,
                &programs.entities,
                &bindings,
                &probes.masks,
                level,
            ),
            bindings,
            clusters,
            atlas,
            cache: ShadowCache::new(budget),
            probes,
            plan,
            shared_volume_bytes,
        }
    }

    pub fn publish(self, sources: Sources) -> Lighting {
        Lighting {
            entities: self.entities,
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
    pub entities: entities::Entities,
    pub plan: Plan,
    pub bindings: Bindings,
    pub clusters: clusters::Clusters,
    pub atlas: shadows::Atlas,
    pub probes: Box<probes::Probes>,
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

    pub fn reusable_targets(&self, plan: Plan) -> (Reuse, u64) {
        let depth = self.spares.lookup(plan.shadows);
        let mut shared = depth.as_ref().map_or(0, |_| plan.shadows.depth_bytes());
        let profile = Profile::new(plan.quality, plan.coverage);
        let volume = self.probes.field.profile.same_grid(profile).then(|| {
            shared = shared.saturating_add(plan.volume_bytes);
            self.bindings.volume.clone()
        });
        (Reuse { depth, volume }, shared)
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
                .saturating_sub(work.staged.shared_volume_bytes)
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
        let shared = staged.shared_volume_bytes;
        let mut next = staged.publish(std::mem::take(&mut self.sources));
        next.casters = std::mem::take(&mut self.casters);
        next.probes.inherit_live(&mut self.probes, shared != 0);
        next.spares = std::mem::take(&mut self.spares);
        *self = next;
        retained.saturating_add(shared)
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
            "camera_upload_bytes": self.atlas.last_upload
        })
    }

    pub fn invalidate_depth(&mut self) {
        let _peer_changed = self.cache.invalidate(None, &[]);
        if let Some(work) = &mut self.warmup {
            let _prefill_peer = work.staged.cache.invalidate(None, &[]);
        }
    }

    pub fn caster_published(&mut self, bounds: crate::engine::spatial::Aabb) {
        let changed = Some(std::slice::from_ref(&bounds));
        let _peer_changed = self.cache.invalidate(changed, &[]);
        if let Some(work) = &mut self.warmup {
            let _prefill_peer = work.staged.cache.invalidate(changed, &[]);
        }
        self.probes.geometry_changed(Some(bounds));
    }

    pub fn relight(&mut self, replacement: Sources) -> Result<bool, String> {
        let edited = self.sources.relight(replacement, |light| {
            self.entities.invalidate(light);
            self.probes.light_changed(light);
        })?;
        self.changed |= edited;
        Ok(edited)
    }

    pub fn inherit_controls(&mut self, previous: &Self) {
        self.sources.inherit_controls(&previous.sources);
    }

    pub fn apply_toggle(&mut self, owner: usize, enabled: bool) {
        // Lamps on one circuit can be far apart. Keep their influence
        // regions separate and invalidate the shared lists only once.
        let mut located = false;
        self.changed |= self.sources.set_enabled(owner, enabled, |light| {
            self.entities.invalidate(light);
            self.probes.light_changed(light);
            located = true;
        });
        if !located {
            // A switch may control emission alone, with no light footprint.
            self.probes.reflection_changes.invalidate(None);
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
            self.probes.reflection_changes.invalidate(None);
        }
        self.changed |= changed;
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
            self.changed |= self.sources.place_prop(index, pose, present, |light| {
                self.entities.invalidate(light);
                self.probes.light_changed(light);
            })?;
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
        // A fade can report the same powered sphere for both states,
        // or for several emitters sharing a mount. Mark its probe cells
        // once. Distinct positions, ranges and beam cones stay separate.
        let mut last_sphere = None;
        self.changed |=
            self.sources
                .update_attachments(lights, local, peer, self.capacity, |light| {
                    if let Emitter::Attachment(point) = light.emitter
                        && light.active()
                    {
                        let sphere = point.position.extend(point.radius);
                        if last_sphere.replace(sphere) == Some(sphere) {
                            return;
                        }
                    }
                    self.entities.invalidate(light);
                    self.probes.light_changed(light);
                })?;
        // A replacement can finish shadow prefill after the last membership
        // change. Its staged header may be stale even on a motionless frame.
        if self.header.sync_sources(&self.sources)? {
            // A count change can remove the last member of a word or shift
            // the stride of every cell, even if the retained prefix is identical.
            self.clusters.invalidate(self.header.grid[3]);
            self.probes.wake();
            self.probes.sync_locals(self.header.counts[0]);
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
        beam: Option<&mut super::flashlight::FlashlightShadow>,
    ) -> bool {
        let (changes, handheld_only) = self.casters.changes(
            dynamic,
            actors,
            uploaded,
            &mut self.probes.reflection_changes,
        );
        if let Some(shadow) = beam {
            if let Some(regions) = changes {
                for bounds in regions.iter().chain(handheld_only) {
                    shadow.invalidate(bounds);
                }
            } else {
                shadow.valid = false;
            }
            // The local beam has its own depth target outside the atlas.
            if !shadow.valid
                && let Some(light) = self
                    .sources
                    .lights
                    .iter()
                    .rev()
                    .find(|light| light.id == LightId::Beam(Spotlight::Local) && light.active())
            {
                self.probes
                    .reflection_changes
                    .invalidate(light.reflection_bounds());
            }
        }
        let peer_changed = self.cache.invalidate(changes, handheld_only);
        let mut prefilling = false;
        if let Some(work) = &mut self.warmup {
            let staged = &mut work.staged;
            let _prefill_peer = staged.cache.invalidate(changes, handheld_only);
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
                self.probes.field.changed(Change::Geometry(Some(bounds)));
                self.probes.reflection_changes.invalidate(Some(bounds));
            }
        } else {
            // Multiple updates between views can outlive the bounded motion history.
            self.probes.geometry_changed(None);
        }
        let peer = self.sources.peer_beam();
        let previously_resident = peer.is_some() && self.cache.has_peer_depth();
        let scheduled = self.cache.prepare(
            &self.sources.lights,
            frame.eye,
            &frame.frustum,
            self.changed,
            shadows::dirty_area,
        );
        // Probe hits sample the peer atlas, whose shadow-only actors are
        // absent from the fallback ray tree. A deferred draw changes that
        // input both when depth is withdrawn and when it becomes usable.
        if scheduled && let Some(light) = peer {
            let has_depth = self.cache.has_peer_depth();
            if previously_resident != has_depth || (has_depth && peer_changed) {
                self.probes.light_changed(light);
            }
        }
        self.atlas.prepare(queue, &self.cache);
        self.sync_shadows(queue, scheduled);
        prefilling || !self.cache.updates.is_empty()
    }

    fn sync_shadows(&mut self, queue: &wgpu::Queue, scheduled: bool) {
        let fixed = self.sources.installed_counts().0;
        let mut moving = probes::MovingLights::default();
        // The cast shadow may move outside the caster's own bounds.
        for update in &self.cache.updates {
            if let Some(light) = self.sources.lights.get(update.source) {
                self.entities.invalidate(light);
                if update.source >= fixed && matches!(light.emitter, Emitter::Attachment(_)) {
                    moving.exclude(update.source);
                }
                self.probes
                    .reflection_changes
                    .invalidate(light.reflection_bounds());
            }
        }
        self.probes.sync_depth(
            self.cache
                .updates
                .iter()
                .filter(|update| update.source < fixed)
                .map(|update| (update.source, update.mask)),
        );
        if self.changed || !self.cache.updates.is_empty() {
            self.probes.wake();
        }
        let bytes = if scheduled || self.changed {
            self.changed = false;
            self.upload_records(queue, &mut moving)
        } else {
            0
        };
        self.probes.sync_moving_lights(moving);
        #[cfg(feature = "visual-diagnostics")]
        {
            self.last_upload = bytes;
        }
        #[cfg(not(feature = "visual-diagnostics"))]
        let _ = bytes;
    }

    /// Only complete, guarded local cubes cover every architectural receiver.
    /// Clusters omit unpowered fixtures. UV and water-only sources still cast.
    pub(super) fn local_atlas_ready(&self) -> bool {
        let lights = &self.sources.lights;
        self.plan.quality != crate::engine::quality::QualityLevel::Ultra
            && !lights.is_empty()
            && self.cache.assignments.len() >= lights.len()
            && lights
                .iter()
                .zip(&self.cache.assignments)
                .all(|(light, slot)| {
                    matches!(light.emitter, Emitter::Local(_))
                        && (!light.casts() || slot.is_some_and(|resident| resident.pending == 0))
                })
    }

    fn upload_records(&mut self, queue: &wgpu::Queue, moving: &mut probes::MovingLights) -> u64 {
        let locals = self.sources.local_count();
        let fixed = self.sources.installed_counts().0;
        let words = self.header.grid[3];
        let inputs = self
            .sources
            .lights
            .iter()
            .zip(&self.cache.assignments)
            .map(|(&source, &slot)| Light::pack(source, slot));
        sync_records(
            queue,
            &self.bindings.lights,
            HEADER,
            &mut self.records,
            inputs,
            |index, previous, next| {
                self.probes.wake();
                let shadow_changed = !previous.same_shadow(next);
                if index < fixed {
                    self.probes.lamps_changed(shadow_changed);
                } else if index < locals && shadow_changed {
                    // A different resident can occupy this slot without
                    // drawing, for example after another actor departs.
                    moving.exclude(index);
                }
                if index < locals {
                    // Losing a face or an atlas slot need not issue a depth draw.
                    if shadow_changed && let Some(light) = self.sources.lights.get(index) {
                        self.entities.invalidate(light);
                    }
                    if previous.screen_bounds() != next.screen_bounds() {
                        self.clusters.invalidate(words);
                    }
                    if previous.probe_bounds() != next.probe_bounds() {
                        self.probes.invalidate_membership(index);
                    }
                }
            },
        )
    }
}

/// Mirror fixed GPU slots, writing contiguous runs and keeping unused slots
/// for later reuse. The live header or draw list determines what can be read.
fn sync_records<T: bytemuck::Pod + PartialEq>(
    queue: &wgpu::Queue,
    buffer: &wgpu::Buffer,
    base: u64,
    records: &mut Vec<T>,
    inputs: impl ExactSizeIterator<Item = T>,
    mut changed: impl FnMut(usize, &T, &T),
) -> u64 {
    let count = inputs.len();
    let mut first = None;
    let mut uploaded = 0_u64;
    let mut flush = |slots: &[T], start: usize, end: usize| {
        if let Some(run) = slots.get(start..end) {
            let offset = u64::try_from(start)
                .unwrap_or_default()
                .saturating_mul(super::buffer_element_bytes::<T>());
            queue.write_buffer(
                buffer,
                base.saturating_add(offset),
                bytemuck::cast_slice(run),
            );
            uploaded = uploaded.saturating_add(super::lighting_visibility::bytes(run));
        }
    };
    for (index, next) in inputs.enumerate() {
        if let Some(previous) = records.get_mut(index) {
            if *previous == next {
                if let Some(start) = first.take() {
                    flush(records, start, index);
                }
                continue;
            }
            changed(index, previous, &next);
            *previous = next;
        } else {
            records.push(next);
        }
        let _start = first.get_or_insert(index);
    }
    if let Some(start) = first {
        flush(records, start, count);
    }
    uploaded
}
