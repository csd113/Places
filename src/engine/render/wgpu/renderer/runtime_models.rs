//! Runtime model membership, placement, appearance and retirement.

use super::super as gpu;
use super::WgpuRenderer;
use super::diagnostics::{cpu_trace_finish, cpu_trace_start};
use crate::engine::logging;
use crate::engine::quality::TextureClass;
use crate::engine::render::cpu::dynamic::{DynamicId, DynamicObject};
use crate::engine::scene::LocomotionSnapshot;
use gpu::dynamic::{GeometryUpload, WgpuDynamic};
use std::sync::Arc;

pub(super) struct RuntimeObject {
    pub(super) id: DynamicId,
    pub(super) slot: usize,
}

/// Stages neutral membership edits for one synchronous runtime update.
/// Intermediate debris can be retired before any frame sees it.
#[derive(Clone, Copy)]
enum RuntimePlacement<'a> {
    Yaw(f32),
    Pose { rotation: [f32; 4], occludes: bool },
    Display([f32; 4]),
    Installed(crate::engine::render::RuntimeInstance<'a>),
}

pub(in crate::engine::render) struct RuntimeModelBatch<'a> {
    renderer: &'a mut WgpuRenderer,
    membership_changed: bool,
}

impl RuntimeModelBatch<'_> {
    pub(in crate::engine::render) fn spawn(
        &mut self,
        key: u64,
        path: &str,
        position: [f32; 3],
        orientation: [f32; 4],
        scale: f32,
    ) -> bool {
        let accepted = self.renderer.spawn_runtime_model_inner(
            key,
            path,
            position,
            RuntimePlacement::Pose {
                rotation: orientation,
                occludes: true,
            },
            scale,
            false,
        );
        self.membership_changed |= accepted;
        accepted
    }

    pub(in crate::engine::render) fn spawn_display(
        &mut self,
        key: u64,
        path: &str,
        position: [f32; 3],
        rotation: [f32; 4],
    ) -> bool {
        let accepted = self.renderer.spawn_runtime_model_inner(
            key,
            path,
            position,
            RuntimePlacement::Display(rotation),
            1.0,
            false,
        );
        self.membership_changed |= accepted;
        accepted
    }

    pub(in crate::engine::render) fn despawn(&mut self, keys: &[u64]) -> usize {
        let removed = self.renderer.remove_runtime_models(keys);
        self.membership_changed |= removed > 0;
        removed
    }

    pub(in crate::engine::render) fn set_visible(&mut self, key: u64, visible: bool) -> bool {
        self.renderer.set_runtime_model_visible(key, visible)
    }
}

impl WgpuRenderer {
    /// The installed catalog's reusable physics profile for a rigid prop.
    ///
    /// This cold metadata lookup clones the bounded profile without disk reads
    /// or model decoding; frame updates retain their existing item state.
    #[must_use]
    pub fn rigid_runtime_model_physics(
        &self,
        id: &str,
    ) -> Option<crate::engine::physics::config::PhysicsDef> {
        self.prop_catalog.assets().get(id)?.physics.clone()
    }

    /// Resolve a bounded rigid catalog prop through the existing asset cache.
    /// No file-path fallback, animated bind pose or morph model is accepted here.
    pub fn rigid_runtime_model_bounds(&mut self, id: &str) -> Result<([f32; 3], [f32; 3]), String> {
        crate::engine::props::rigid_model_bounds(
            &mut self.prop_assets,
            self.prop_catalog.assets(),
            id,
        )
    }

    /// Shared decoded bounds and pose capability for catalog-based visuals.
    pub fn runtime_model_info(
        &mut self,
        id: &str,
    ) -> Result<crate::engine::render::RuntimeModelInfo, String> {
        let entry = self
            .prop_catalog
            .assets()
            .get(id)
            .ok_or_else(|| format!("Unknown catalog ID `{id}`."))?;
        if !entry.is_placeable() {
            return Err(format!("`{id}` is not a placeable model."));
        }
        let path = entry
            .model
            .as_deref()
            .ok_or_else(|| format!("`{id}` has no runtime model."))?;
        let asset = self.prop_assets.resolve(path)?;
        let bounds = asset
            .model
            .bounds()
            .ok_or_else(|| "Model has no usable bounds.".to_string())?;
        let [x0, y0, z0] = bounds.0;
        let [x1, y1, z1] = bounds.1;
        let extent = glam::Vec3::new(x1 - x0, y1 - y0, z1 - z0);
        if !glam::Vec3::from(bounds.0).is_finite()
            || !glam::Vec3::from(bounds.1).is_finite()
            || !extent.is_finite()
            || extent.min_element() <= 0.0
            || extent.max_element() > 100.0
        {
            return Err(
                "Models need positive finite bounds no larger than 100 m per axis.".to_string(),
            );
        }
        let animated = asset.model.is_animatable();
        if animated && crate::engine::render::CharacterAnimator::new(&asset.model).is_none() {
            return Err(format!("`{id}` has no poseable rig."));
        }
        Ok(crate::engine::render::RuntimeModelInfo { bounds, animated })
    }

    /// Spawns one runtime entity's model as a dynamic object.
    ///
    /// `key` is the engine's stable runtime token: spawning with a live key
    /// despawns the object that key held first, so a respawn replaces rather
    /// than accumulates, and the key's new object can then be moved with
    /// [`Self::set_runtime_transform`] and re-materialed with
    /// [`Self::set_runtime_emission`]. `model` is a catalogue registry id
    /// (such as `core:crate`) or a direct model path; it resolves through the
    /// same catalogue and asset cache the placed-prop and floating paths use.
    ///
    /// Returns `false` when the model cannot be resolved or the scene's object
    /// or mesh budget is exhausted. An unresolvable model is reported once per
    /// model path, exactly like the static prop fallback; this never panics.
    pub fn spawn_runtime_model(
        &mut self,
        key: u64,
        model: &str,
        position: [f32; 3],
        yaw_degrees: f32,
        scale: f32,
    ) -> bool {
        self.spawn_runtime_model_inner(
            key,
            model,
            position,
            RuntimePlacement::Yaw(yaw_degrees),
            scale,
            true,
        )
    }

    pub(in crate::engine::render) fn spawn_runtime_instance(
        &mut self,
        key: u64,
        instance: crate::engine::render::RuntimeInstance<'_>,
    ) -> bool {
        self.spawn_runtime_model_inner(
            key,
            instance.model,
            instance.position,
            RuntimePlacement::Installed(instance),
            instance.scale,
            true,
        )
    }

    fn runtime_source(
        &mut self,
        model: &str,
    ) -> Option<Arc<crate::engine::props::LoadedPropAsset>> {
        let path = self
            .prop_catalog
            .get(model)
            .model
            .filter(|path| !path.is_empty());
        let resolved = path.as_deref().unwrap_or(model);
        match self.prop_assets.resolve(resolved) {
            Ok(asset) => Some(asset),
            Err(error) => {
                self.prop_assets.report_failure(resolved, &error);
                None
            }
        }
    }

    fn spawn_runtime_model_inner(
        &mut self,
        key: u64,
        model: &str,
        position: [f32; 3],
        rotation: RuntimePlacement<'_>,
        scale: f32,
        upload: bool,
    ) -> bool {
        let _work = crate::engine::perf::workload::span("spawn_model", 1);
        if self.check_device_lost() || self.prepared_install.is_some() {
            return false;
        }
        let asset = if let RuntimePlacement::Installed(instance) = rotation {
            Arc::clone(instance.asset)
        } else if let Some(asset) = self.runtime_source(model) {
            asset
        } else {
            return false;
        };
        let replacing = self.runtime_objects.get(&key).map(|current| current.id);
        let (yaw, pose, occludes) = match rotation {
            RuntimePlacement::Yaw(yaw) => (yaw, None, true),
            RuntimePlacement::Pose {
                rotation: pose,
                occludes,
            } => (0.0, Some(pose), occludes),
            RuntimePlacement::Display(pose) => (0.0, Some(pose), true),
            RuntimePlacement::Installed(instance) => {
                (0.0, Some(instance.rotation), instance.occludes)
            }
        };
        let Some(mut candidate) = self
            .dynamic
            .prepare_model_spawn(&asset, replacing, position, yaw, pose, scale)
        else {
            return false;
        };
        let meshes = self
            .dynamic
            .objects()
            .iter()
            .filter(|object| Some(object.id()) != replacing)
            .map(DynamicObject::mesh)
            .chain(std::iter::once(candidate.mesh()));
        let plan = match GeometryUpload::plan_meshes(
            meshes,
            self.world_dynamic.as_ref(),
            self.device.limits().max_buffer_size,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                logging::warn(error);
                return false;
            }
        };
        if upload {
            self.release_receiver_history();
        }
        let total = self.runtime_geometry_total(&plan);
        let limit = self.gpu_budget.limit;
        if total > limit && plan.destination_bytes() != 0 {
            let retained_draw = replacing.is_some_and(|id| {
                self.world_dynamic
                    .as_ref()
                    .is_some_and(|gpu| gpu.has_visible_draw(id))
            });
            logging::warn(format!(
                "[map-budget-dynamic] runtime spawn refused: key={key} replacing={} retained_draw={retained_draw} destination={} total={total} limit={limit}; live membership unchanged",
                replacing.is_some(),
                plan.destination_bytes(),
            ));
            return false;
        }
        let now = self
            .resident_world_charge()
            .saturating_add(self.transition_attachment_bytes(self.graphics_applied.scale))
            .saturating_add(self.pending_world_charge());
        let base = total
            .max(now)
            .saturating_sub(self.textures.runtime_extra_bytes());
        let sources =
            Self::model_texture_sources(&asset.model, self.texture_quality, &mut self.textures);
        if let Err(error) = self.prepare_runtime_sources_with_base(&sources, base) {
            self.refresh_runtime_image_admission();
            logging::warn(error);
            return false;
        }
        // No fallible membership operation remains. Keep this reservation
        // through batched calls and the upload fence so another request can't
        // spend the admitted destination bytes before the GPU sees them.
        self.reserve_runtime_geometry(plan);
        candidate.occludes = occludes;
        candidate.receives_impacts = !matches!(
            rotation,
            RuntimePlacement::Display(_) | RuntimePlacement::Installed(_)
        );
        let id = self.dynamic.commit_model_spawn(candidate, replacing);
        let slot = self.dynamic.len().saturating_sub(1);
        let _previous_value = self.runtime_objects.insert(key, RuntimeObject { id, slot });
        if let Some(orientation) = pose {
            self.effects.set_globe_pose(key, position, orientation);
        }
        if let Some(tint) = self.prop_catalog.tint(model) {
            let _tint_applied = self.dynamic.set_albedo_tint(id, tint);
        }
        if upload {
            self.upload_dynamic();
        }
        true
    }

    /// Publishes the final live set before the frame advances. The closure
    /// can validate and roll back each individual edit before this upload.
    pub(in crate::engine::render) fn with_runtime_model_batch<T>(
        &mut self,
        update: impl FnOnce(&mut RuntimeModelBatch<'_>) -> T,
    ) -> T {
        let mut batch = RuntimeModelBatch {
            renderer: self,
            membership_changed: false,
        };
        let result = update(&mut batch);
        if batch.membership_changed {
            batch.renderer.upload_dynamic();
        }
        result
    }

    /// Spawns an authored prop through the shared runtime model cache.
    ///
    /// `position` is the prop's world-space model origin, including its resolved
    /// floor height and authored vertical offset. The level's catalog resolves
    /// `prop.model`; authored yaw/pitch/roll and uniform scale are retained. Runtime keys
    /// and poses survive a graphics rebuild of the same installed level.
    pub fn spawn_runtime_prop(
        &mut self,
        key: u64,
        prop: &crate::engine::level::PropDef,
        position: [f32; 3],
    ) -> bool {
        self.spawn_runtime_model_inner(
            key,
            &prop.model,
            position,
            RuntimePlacement::Pose {
                rotation: prop.orientation().to_array(),
                occludes: prop.occludes,
            },
            prop.scale,
            true,
        )
    }

    /// Installs an authored group before publishing its dynamic GPU snapshot.
    /// A failed member still publishes earlier changes, matching individual spawns.
    pub fn spawn_runtime_props(
        &mut self,
        props: &[(u64, &crate::engine::level::PropDef, [f32; 3])],
    ) -> Result<(), usize> {
        let mut timer = crate::engine::perf::loading::StageTimer::new("runtime-props");
        let outcome = props
            .iter()
            .enumerate()
            .try_for_each(|(index, (key, prop, position))| {
                if self.spawn_runtime_model_inner(
                    *key,
                    &prop.model,
                    *position,
                    RuntimePlacement::Pose {
                        rotation: prop.orientation().to_array(),
                        occludes: prop.occludes,
                    },
                    prop.scale,
                    false,
                ) {
                    Ok(())
                } else {
                    Err(index)
                }
            });
        timer.step("neutral-spawns");
        if outcome
            .as_ref()
            .map_or_else(|index| *index > 0, |()| !props.is_empty())
        {
            self.upload_dynamic();
        }
        timer.step("gpu-upload");
        outcome
    }

    /// Despawns the runtime object a key spawned, if it is still live.
    ///
    /// Returns whether the key held a live object. The GPU side is re-uploaded
    /// without it, so the object stops drawing on the next frame. Doors and
    /// demonstration objects are not addressed by runtime keys and are never
    /// touched.
    pub fn despawn_runtime_model(&mut self, key: u64) -> bool {
        self.despawn_runtime_models(&[key]) != 0
    }

    /// Removes a group and publishes its GPU membership only once.
    pub fn despawn_runtime_models(&mut self, keys: &[u64]) -> usize {
        let removed = self.remove_runtime_models(keys);
        if removed > 0 {
            self.upload_dynamic();
        }
        removed
    }

    fn remove_runtime_models(&mut self, keys: &[u64]) -> usize {
        if self.check_device_lost() {
            return 0;
        }
        let mut removed = 0usize;
        for key in keys {
            self.effects.set_globe_visible(*key, false);
            if let Some(object) = self.runtime_objects.remove(key) {
                removed = removed.saturating_add(usize::from(self.dynamic.despawn(object.id)));
            }
        }
        removed
    }

    /// Moves a live runtime object to `position`, yawed by `yaw_degrees` about
    /// its own model axis.
    ///
    /// The object keeps the mesh, scale and material it spawned with, and the
    /// write costs no geometry work: it lands in the neutral transform and the
    /// frame's [`Self::update_dynamic`] sync publishes it through the object's
    /// environment uniform. Returns whether the key held a live object and the
    /// transform was accepted (a non-finite position or yaw is refused, like
    /// every other dynamic transform).
    pub fn set_runtime_transform(
        &mut self,
        key: u64,
        position: [f32; 3],
        yaw_degrees: f32,
    ) -> bool {
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        let Some(scale) = self.dynamic.get(id).map(DynamicObject::scale) else {
            return false;
        };
        self.dynamic.set_transform(id, position, yaw_degrees, scale)
    }

    /// Sets a live runtime model's rigid-body pose while preserving its scale.
    ///
    /// `orientation` uses quaternion `[x, y, z, w]` order and is normalized.
    /// Invalid poses or missing keys return `false` without changing the object.
    /// The next dynamic update publishes model, bounds and lighting uniforms;
    /// this call neither reloads assets nor uploads geometry.
    pub fn set_runtime_model_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        if !self.dynamic.set_pose(id, position, orientation) {
            return false;
        }
        self.effects.set_globe_pose(key, position, orientation);
        true
    }

    /// Replicated attachments use the existing mesh. Normal physics publication
    /// still updates the shot receiver beneath the displayed transform.
    pub(crate) fn pose_replica(
        &mut self,
        key: u64,
        pose: crate::engine::scene::ReplicaPose,
    ) -> bool {
        use crate::engine::scene::ReplicaPose;
        let Some(RuntimeObject { id, slot }) = self.runtime_objects.get_mut(&key) else {
            return false;
        };
        if !self.dynamic.pose_replica(*id, slot, pose) {
            return false;
        }
        match pose {
            ReplicaPose::Carried(matrix) => {
                let (_, rotation, position) = matrix.to_scale_rotation_translation();
                self.effects
                    .set_globe_pose(key, position.to_array(), rotation.to_array());
                self.effects.set_globe_visible(key, true);
            }
            ReplicaPose::Retired => self.effects.set_globe_visible(key, false),
            ReplicaPose::Physical => {
                if let Some(object) = self.dynamic.get(*id) {
                    self.effects.set_globe_pose(
                        key,
                        object.translation(),
                        object.base_rotation().to_array(),
                    );
                    self.effects.set_globe_visible(key, object.visible());
                }
            }
            ReplicaPose::Tool(_) => {}
        }
        true
    }

    /// Hides or restores a retained runtime model without reloading resources.
    ///
    /// Hidden models keep their key and scene budget, but do not draw, cast
    /// movable shadows or receive lighting updates. The next dynamic update
    /// refreshes the shared visibility resource and restored lighting.
    pub fn set_runtime_model_visible(&mut self, key: u64, visible: bool) -> bool {
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        if !self.dynamic.set_visible(id, visible) {
            return false;
        }
        self.effects.set_globe_visible(key, visible);
        if let Some(gpu) = self.world_dynamic.as_mut() {
            // During a batched edit neutral slots can be ahead of GPU slots.
            let _visibility_set = gpu.set_object_visible(id, visible);
        }
        true
    }

    /// Publishes an interpolated prop or player attachment through its cached
    /// slot. Recovery and scripted edits keep using the unconditional setters.
    pub(in crate::engine::render) fn publish_visible_model_pose(
        &mut self,
        key: u64,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        let Some(RuntimeObject { id, slot }) = self.runtime_objects.get_mut(&key) else {
            return false;
        };
        let Some(pose_accepted) =
            self.dynamic
                .publish_visible_pose(*id, slot, position, orientation)
        else {
            return false;
        };
        // Globe shell movement and its local flake transform are separate.
        // Keep forwarding accepted poses and visibility even when the shell
        // has not changed, without touching the independently animated clock.
        self.effects.set_globe_visible(key, true);
        if let Some(gpu) = self.world_dynamic.as_mut() {
            gpu.restore_object_visibility_at(*id, *slot);
        }
        if pose_accepted {
            self.effects.set_globe_pose(key, position, orientation);
        }
        pose_accepted
    }

    /// Read-only pose, sampled HDR and published uniform data for one runtime key.
    /// Allocates only on an explicit diagnostic call and performs no GPU readback.
    #[must_use]
    pub fn runtime_model_lighting_snapshot(&self, key: u64) -> Option<serde_json::Value> {
        let id = self.runtime_objects.get(&key)?.id;
        let (slot, object) = self
            .dynamic
            .objects()
            .iter()
            .enumerate()
            .find(|(_, object)| object.id() == id)?;
        let assets = self.prop_assets.stats();
        let mut snapshot = object.diagnostic_lighting_snapshot();
        let fields = snapshot.as_object_mut()?;
        let _previous_key = fields.insert("key".to_string(), serde_json::json!(key));
        let _previous_published = fields.insert(
            "published".to_string(),
            self.world_dynamic
                .as_ref()
                .and_then(|gpu| gpu.diagnostic_lighting_snapshot(slot))
                .unwrap_or(serde_json::Value::Null),
        );
        let _previous_resources = fields.insert(
            "resources".to_string(),
            serde_json::json!({
                "geometry_revision": self.dynamic.revision(),
                "gpu": self.world_dynamic.as_ref().map(WgpuDynamic::stats),
                "visibility": self.dynamic_visibility.stats(),
                "visibility_revision": self.dynamic_visibility.revision(),
                "visibility_error": self.dynamic_visibility_error,
                "models_loaded": assets.models_loaded,
                "models_failed": assets.models_failed,
                "texture_bytes": assets.texture_bytes,
            }),
        );
        Some(snapshot)
    }

    /// Selects the emission scale of a live runtime object.
    ///
    /// This is the runtime material-variant effect: the scale multiplies
    /// whichever emission each of the object's primitives resolves (its own,
    /// or the object-wide override set through the neutral scene), so `0.0`
    /// switches the object's emission off and `1.0` restores it. The GPU
    /// materials receive only a changed emission-scale uniform. Returns
    /// whether the key held a live object and the scale was
    /// accepted; a non-finite or negative scale is refused.
    pub fn set_runtime_emission(&mut self, key: u64, scale: f32) -> bool {
        if self.check_device_lost() {
            return false;
        }
        let Some(&RuntimeObject { id, slot: _ }) = self.runtime_objects.get(&key) else {
            return false;
        };
        // Selecting the variant that is already live is not a material change:
        // report success without rebuilding every dynamic material. The
        // total-order comparison keeps a NaN from looking equal.
        let unchanged = self
            .dynamic
            .get(id)
            .is_some_and(|object| object.emission_scale().total_cmp(&scale).is_eq());
        if unchanged {
            return true;
        }
        if !self.dynamic.set_emission_scale(id, scale) {
            return false;
        }
        if let Some(dynamic) = self.world_dynamic.as_mut() {
            let _updated = dynamic.set_object_emission_scale(&self.queue, id, scale);
        }
        if let Some(live) = &mut self.live
            && let Some(object) = self.dynamic.get(id).filter(|object| object.visible())
        {
            live.probes
                .reflection_changes
                .invalidate(Some(object.world_bounds()));
        }
        true
    }

    /// Number of live runtime-spawned objects: the spawn budget's used slots.
    ///
    /// Doors and the washer-drum demonstration are not runtime-spawned and are
    /// not counted.
    #[must_use]
    pub fn runtime_spawn_count(&self) -> usize {
        self.runtime_objects.len()
    }

    /// Spawns an animatable runtime actor through the character path.
    ///
    /// The actor resolves its model exactly like [`Self::spawn_runtime_model`]
    /// (a catalogue registry id or a direct model path), is lit by the
    /// current scene at its new position, and animates
    /// through the ordinary character/clip path. An
    /// [`EntityFrame`](crate::engine::entity::EntityFrame) addressed to
    /// `instance_id` drives its transform and pose cue. Spawning a live
    /// instance id replaces that actor. The GPU side is rebuilt by the next
    /// [`Self::sync_characters`], which is where a frame loop already syncs
    /// characters.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the model cannot be animated (the caller falls back
    /// to the dynamic path) or the scene refused the placement for another
    /// reason: no installed level or lighting, a non-finite position or a
    /// non-positive scale, or a full character budget.
    pub fn spawn_runtime_character(
        &mut self,
        instance_id: &str,
        model: &str,
        position: [f32; 3],
        yaw_degrees: f32,
        scale: f32,
    ) -> Result<(), String> {
        let _work = crate::engine::perf::workload::span("spawn_character", 1);
        if self.check_device_lost() {
            return Err("the GPU device is lost; no runtime character was spawned".to_string());
        }
        let path = self
            .prop_catalog
            .get(model)
            .model
            .filter(|path| !path.is_empty());
        let asset = self.prop_assets.resolve(path.as_deref().unwrap_or(model))?;
        let sources =
            Self::model_texture_sources(&asset.model, self.texture_quality, &mut self.textures);
        self.prepare_runtime_sources(&sources)?;
        let Some(level) = self.installed_level.as_ref() else {
            return Err("no level is installed; a runtime character has no placement".to_string());
        };
        // CharacterScene resolves the catalog ID once. Retain that ID here so
        // runtime Black presets keep their tint as well as the shared model.
        self.characters.spawn_runtime_character(
            level,
            &self.prop_catalog,
            &mut self.prop_assets,
            instance_id,
            model,
            glam::Vec3::from(position),
            yaw_degrees,
            scale,
        )
    }

    /// Changes an actor's linear tint without changing shared geometry or images.
    pub fn set_runtime_character_tint(&mut self, id: &str, tint: [f32; 3]) -> bool {
        self.characters.set_runtime_character_tint(id, tint)
    }

    /// Resolves a fitted appearance separately from character geometry.
    /// # Errors
    /// Rejects missing actors, invalid assets or exhausted runtime budgets.
    pub fn set_runtime_character_texture(
        &mut self,
        id: &str,
        texture: Option<&str>,
    ) -> Result<(), String> {
        let _work =
            crate::engine::perf::workload::span("spawn_appearance", usize::from(texture.is_some()));
        let image = texture
            .map(|texture_id| {
                self.prop_assets
                    .character_texture(self.prop_catalog.assets(), texture_id)
            })
            .transpose()?;
        if let Some(source) = image.as_ref() {
            let fitted = Self::fitted_texture_source(
                source,
                gpu::texture::TextureSemantic::BaseColorDisplay,
                TextureClass::Prop,
                self.texture_quality,
                &mut self.textures,
            );
            self.prepare_runtime_sources(&[fitted])?;
        }
        if !self.characters.set_runtime_character_texture(id, image) {
            return Err(format!("Unknown runtime character `{id}`"));
        }
        Ok(())
    }

    #[must_use]
    pub fn has_runtime_character(&self, instance_id: &str) -> bool {
        self.characters.runtime_character(instance_id).is_some()
    }

    #[must_use]
    pub fn admits_runtime_character_asset(&self, model: &str) -> bool {
        self.prop_catalog.get(model).model.is_some()
    }

    /// Removes a runtime actor; true when one existed.
    ///
    /// The GPU side is rebuilt by the next [`Self::sync_characters`].
    pub fn despawn_runtime_character(&mut self, instance_id: &str) -> bool {
        if self.check_device_lost() {
            return false;
        }
        self.characters.despawn_runtime_character(instance_id)
    }

    /// Moves a live runtime actor; true when one existed.
    ///
    /// The actor keeps its model, scale and playback; the write lands in the
    /// neutral scene and reaches the GPU through the next
    /// [`Self::sync_characters`] sync.
    pub fn set_runtime_character_transform(
        &mut self,
        instance_id: &str,
        position: [f32; 3],
        yaw_degrees: f32,
    ) -> bool {
        self.characters.set_runtime_character_transform(
            instance_id,
            glam::Vec3::from(position),
            yaw_degrees,
        )
    }

    /// Applies a physics/world orientation independently of the animated rig.
    pub fn set_runtime_character_pose(
        &mut self,
        instance_id: &str,
        position: [f32; 3],
        orientation: [f32; 4],
    ) -> bool {
        self.characters.set_runtime_character_pose(
            instance_id,
            glam::Vec3::from(position),
            glam::Quat::from_array(orientation),
        )
    }

    /// Retains the simulation snapshot used by one runtime character's rig.
    pub fn set_runtime_character_locomotion(
        &mut self,
        instance_id: &str,
        locomotion: LocomotionSnapshot,
    ) -> bool {
        self.characters
            .set_runtime_character_locomotion(instance_id, locomotion)
    }

    /// Supplies one actor's next pose delta independently of scaled world time.
    pub fn set_runtime_character_frame_delta(
        &mut self,
        instance_id: &str,
        delta_seconds: f32,
    ) -> bool {
        self.characters
            .set_runtime_character_frame_delta(instance_id, delta_seconds)
    }

    /// Adds or removes a runtime actor's retained socket/offset illumination.
    pub fn set_runtime_character_glow(
        &mut self,
        instance_id: &str,
        glow: Option<crate::engine::entity::GlowCue>,
    ) -> bool {
        self.characters
            .set_runtime_character_glow(instance_id, glow)
    }

    /// Retains a suspended runtime actor while hiding its complete visual.
    pub fn set_runtime_character_visible(&mut self, instance_id: &str, visible: bool) -> bool {
        self.characters
            .set_runtime_character_visible(instance_id, visible)
    }

    /// The number of live characters in the current level.
    #[must_use]
    pub const fn character_count(&self) -> usize {
        self.characters.len()
    }

    pub(crate) fn placed_character_count(&self) -> usize {
        self.characters.characters().len()
    }

    /// Activates the current posed skeleton in the shared physics world.
    ///
    /// # Errors
    /// Unsupported character or invalid/budget-exhausted handoff.
    pub fn start_ragdoll(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
        velocity: glam::Vec3,
    ) -> Result<(), String> {
        self.characters.start_ragdoll(id, world, velocity)
    }
    /// # Errors
    /// Rejects missing actors, invalid assets or exhausted runtime budgets.
    pub fn start_ragdoll_from_body(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
        velocity: glam::Vec3,
    ) -> Result<(), String> {
        self.characters.start_ragdoll_from_body(id, world, velocity)
    }

    pub fn cancel_ragdoll(&mut self, id: &str, world: &mut crate::engine::physics::ItemWorld) {
        self.characters.cancel_ragdoll(id, world);
    }
    pub fn reset_ragdoll(
        &mut self,
        id: &str,
        world: &mut crate::engine::physics::ItemWorld,
    ) -> bool {
        self.characters.reset_ragdoll(id, world)
    }
    pub fn sync_ragdolls(&mut self, world: &crate::engine::physics::ItemWorld) {
        let started = cpu_trace_start(self.animation_seconds);
        self.characters.sync_ragdolls(world);
        cpu_trace_finish("ragdoll_pose", started);
    }
    /// Exact placement and local skeleton while native physics owns a character.
    #[must_use]
    pub(crate) fn character_physical_pose(
        &self,
        id: &str,
    ) -> Option<crate::engine::render::PhysicalCharacterPose<'_>> {
        self.characters.physical_pose(id)
    }

    /// Posed socket matrix for reusable physical item attachment.
    #[must_use]
    pub fn character_socket_transform(&self, id: &str, socket: &str) -> Option<glam::Mat4> {
        let character = self.characters.character(id)?;
        Some(
            character
                .transform()
                .mul_mat4(&character.animator().node_global(socket)?),
        )
    }

    /// Verifies authored attachment clips before changing physical ownership.
    #[must_use]
    pub fn character_has_clip(&self, id: &str, clip: &str) -> bool {
        self.characters
            .character(id)
            .is_some_and(|character| character.animator().clip_index(clip).is_some())
    }

    pub(crate) fn character_clip_progress(&self, id: &str, clip: &str) -> Option<f32> {
        self.characters
            .character(id)?
            .animator()
            .active_clip_progress(clip)
    }

    pub fn character_clip_time(&self, id: &str, clip: &str) -> Option<f32> {
        self.characters
            .character(id)?
            .animator()
            .active_clip_time(clip)
    }

    pub fn fit_feltling_bell_reach(
        &mut self,
        id: &str,
        grip: glam::Mat4,
        item: glam::Mat4,
        weight: f32,
    ) -> Option<f32> {
        self.characters
            .fit_feltling_bell_reach(id, grip, item, weight)
    }

    pub fn begin_feltling_bell_lift(&mut self, id: &str) {
        self.characters.begin_feltling_bell_lift(id);
    }

    /// Exact posed bounds for whole-model visibility guards.
    #[must_use]
    pub fn character_posed_bounds(&self, id: &str) -> Option<crate::engine::spatial::Aabb> {
        self.characters
            .character(id)
            .map(crate::engine::render::cpu::character::Character::posed_bounds)
    }

    #[must_use]
    pub fn character_strike_bounds(&self, id: &str) -> Option<crate::engine::spatial::Aabb> {
        self.characters
            .character(id)
            .filter(|character| character.is_visible())
            .map(crate::engine::render::cpu::character::Character::strike_bounds)
    }

    /// Current actual rigid prop bounds, including authored scale and orientation.
    #[must_use]
    pub fn runtime_model_world_bounds(&self, key: u64) -> Option<crate::engine::spatial::Aabb> {
        let id = self.runtime_objects.get(&key)?.id;
        self.dynamic
            .objects()
            .iter()
            .find(|object| object.id() == id)
            .map(crate::engine::render::cpu::dynamic::DynamicObject::world_bounds)
    }

    pub(crate) fn set_actor_membership(&mut self, id: &str, active: bool) -> bool {
        self.characters.set_actor_membership(id, active)
    }

    /// Hides every mesh/shadow pass for an authored or spawned character.
    pub fn set_character_visible(&mut self, id: &str, visible: bool) -> bool {
        if !self.characters.set_character_visible(id, visible) {
            return false;
        }
        if let Some((index, character)) = self
            .characters
            .characters()
            .iter()
            .chain(self.characters.runtime_characters())
            .enumerate()
            .find(|(_, character)| character.instance_id() == Some(id))
            && let Some(gpu) = self.world_characters.as_mut()
        {
            gpu.set_presence(
                index,
                character.is_visible(),
                character.casts_flashlight_shadow(),
            );
        }
        true
    }

    fn prepare_runtime_sources(
        &mut self,
        sources: &[gpu::texture::TextureSource],
    ) -> Result<(), String> {
        self.release_receiver_history();
        self.refresh_runtime_image_admission();
        self.upload_runtime_sources(sources)
    }

    fn prepare_runtime_sources_with_base(
        &mut self,
        sources: &[gpu::texture::TextureSource],
        base: u64,
    ) -> Result<(), String> {
        self.textures.set_runtime_extra_limit(
            self.gpu_budget.limit.saturating_sub(base),
            self.publishing_world,
        );
        self.upload_runtime_sources(sources)
    }

    fn upload_runtime_sources(
        &mut self,
        sources: &[gpu::texture::TextureSource],
    ) -> Result<(), String> {
        let _work = crate::engine::perf::workload::span("runtime_images", sources.len());
        self.textures
            .preflight_runtime_sources(sources, self.device.limits().max_texture_dimension_2d)?;
        for source in sources {
            let _miss = (!self.textures.upload_is_cached(&source.key, source.origin)).then(|| {
                crate::engine::perf::workload::span("runtime_miss", source.image.rgba.len())
            });
            let _image = self.textures.get_or_upload_with_key(
                &self.device,
                &self.queue,
                source.key.clone(),
                &source.image,
                source.origin,
            );
        }
        Ok(())
    }
}
